//! Explicit application-loopback capture, independent of playback endpoint identity.
//! The COM client and fixed packet buffer live on one capture thread. No recording.
use crate::{
    bridge::{Fault, Health, OutputWriter},
    config::InputMap,
    devices::{AppInfo, ProcessTarget},
};
use std::{
    collections::BTreeMap,
    sync::{Arc, atomic::{AtomicBool, Ordering}, mpsc::{self, Receiver, SyncSender}},
    thread::{self, JoinHandle},
};
use sysinfo::{ProcessRefreshKind, RefreshKind, System, UpdateKind};
use wasapi::{AudioClient, Direction, SampleType, StreamMode, WasapiError, WaveFormat};

pub(crate) const RATE: u32 = 48_000;
const FRAME_BYTES: usize = 8; // explicitly negotiated float32 stereo, little-endian on Windows

/// Register the current thread with the Windows multimedia scheduler. Windows ends the
/// registration with the thread, so the returned handle needs no explicit revert.
pub(crate) fn promote_audio_thread(health: &Health, rate: u32) {
    if audio_thread_priority::promote_current_thread_to_real_time(0, rate).is_err() {
        health.priority_denied.store(true, Ordering::Relaxed);
    }
}

struct ProcessRow {
    target: ProcessTarget,
    parent: Option<u32>,
    path: Option<String>,
}

fn ancestors(rows: &BTreeMap<u32, &ProcessRow>, mut pid: u32) -> Vec<u32> {
    let mut result = Vec::new();
    while let Some(row) = rows.get(&pid) {
        let Some(parent) = row.parent.and_then(|id| rows.get(&id)) else { break; };
        // A reused parent PID is not an ancestor. Also reject cycles in a snapshot.
        if parent.target.started > row.target.started || parent.target.pid == pid
            || result.contains(&parent.target.pid) { break; }
        pid = parent.target.pid;
        result.push(pid);
    }
    result
}

fn catalog_from_rows(rows: &[ProcessRow], own_pid: u32) -> Vec<AppInfo> {
    let indexed: BTreeMap<_, _> = rows.iter().map(|row| (row.target.pid, row)).collect();
    let mut own_tree = ancestors(&indexed, own_pid);
    own_tree.push(own_pid);
    let mut roots: BTreeMap<String, Vec<ProcessTarget>> = BTreeMap::new();
    for row in rows {
        let Some(path) = &row.path else { continue; };
        if row.target.pid == 0 || ancestors(&indexed, row.target.pid).iter()
            .any(|pid| indexed[pid].path.as_ref() == Some(path)) { continue; }
        roots.entry(path.clone()).or_default().push(row.target);
    }
    roots.into_iter().map(|(path, candidates)| {
        let target = if candidates.iter().any(|candidate| own_tree.contains(&candidate.pid)) {
            Err("this process tree contains MixLive; capture would feed its own output back".into())
        } else if let [candidate] = candidates.as_slice() {
            Ok(*candidate)
        } else {
            Err(format!("{} independent process trees use this path; leave only the intended app instance running", candidates.len()))
        };
        let parents = target.as_ref().map(|target| ancestors(&indexed, target.pid)).unwrap_or_default();
        AppInfo { path, target, ancestors: parents }
    }).collect()
}

/// Request only executable path, PID, parent and start time.
pub(crate) fn app_catalog() -> Vec<AppInfo> {
    let system = System::new_with_specifics(RefreshKind::new()
        .with_processes(ProcessRefreshKind::new().with_exe(UpdateKind::Always)));
    let rows: Vec<_> = system.processes().values().map(|process| ProcessRow {
        target: ProcessTarget { pid: process.pid().as_u32(), started: process.start_time() },
        parent: process.parent().map(|id| id.as_u32()),
        path: process.exe().filter(|path| path.is_absolute())
            .and_then(|path| path.to_str()).map(str::to_owned),
    }).collect();
    catalog_from_rows(&rows, std::process::id())
}

pub(crate) fn resolve(path: &str) -> Result<ProcessTarget, String> {
    app_catalog().into_iter().find(|app| app.path == path)
        .ok_or_else(|| format!("application is not running or its exact executable path is unavailable: {path}"))?
        .target
}

/// A prepared process client. Initialization of all app clients precedes stream start,
/// so an early app cannot fill its bounded queue while another activation is pending.
pub(crate) struct ProcessCapture {
    stop: Arc<AtomicBool>,
    start: Option<SyncSender<()>>,
    attach: Option<SyncSender<()>>,
    attached: Arc<AtomicBool>,
    ready: Receiver<Result<(), String>>,
    thread: Option<JoinHandle<()>>,
    health: Arc<Health>,
}

impl ProcessCapture {
    pub fn prepare(path: String, target: ProcessTarget, map: InputMap,
        writer: OutputWriter, health: Arc<Health>) -> Result<Self, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let (start_tx, start_rx) = mpsc::sync_channel(1);
        let (attach_tx, attach_rx) = mpsc::sync_channel(1);
        let attached = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        let thread_health = health.clone();
        let thread_attached = attached.clone();
        let thread = thread::Builder::new().name("mixlive-app-capture".into()).spawn(move || {
            let result = capture((&path, target, map), writer, &thread_stop, &thread_health, &ready_tx, &start_rx, &attach_rx);
            if let Err(error) = result {
                let _ = ready_tx.try_send(Err(error));
                if thread_attached.load(Ordering::Acquire) { thread_health.fail(Fault::Application); }
            }
        }).map_err(|error| error.to_string())?;
        let owner = Self { stop, start: Some(start_tx), attach: Some(attach_tx), attached,
            ready: ready_rx, thread: Some(thread), health };
        owner.wait_ready()?;
        Ok(owner)
    }

    fn wait_ready(&self) -> Result<(), String> {
        self.ready.recv().map_err(|_| "application capture thread exited during startup".to_owned())?
    }

    pub fn start(&mut self) -> Result<(), String> {
        self.start.take().ok_or("application capture already started")?.send(())
            .map_err(|_| "application capture thread exited before start")?;
        self.wait_ready()
    }

    /// The worker has accepted the reader/source. Only now may this capture pump
    /// packets and report failures to the running path.
    pub fn attach(&mut self) -> Result<(), String> {
        let attach = self.attach.take().ok_or("application capture already attached")?;
        self.attached.store(true, Ordering::Release);
        attach.send(()).map_err(|_| {
            self.health.fail(Fault::Application);
            "application capture thread exited before attachment".into()
        })
    }

    pub fn stop_signal(&self) -> Arc<AtomicBool> { self.stop.clone() }
}

impl Drop for ProcessCapture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        drop(self.start.take()); // also wake a prepared but unstarted client
        drop(self.attach.take()); // or a started client not yet accepted by the worker
        if let Some(thread) = self.thread.take() {
            if thread.join().is_err() && self.attached.load(Ordering::Acquire) { self.health.fail(Fault::Application); }
        }
    }
}

fn capture(binding: (&str, ProcessTarget, InputMap), mut writer: OutputWriter,
    stop: &AtomicBool, health: &Health, ready: &SyncSender<Result<(), String>>, start: &Receiver<()>, attach: &Receiver<()>) -> Result<(), String> {
    let (path, target, map) = binding;
    // Recheck the resolved identity immediately before opening the process-loopback client.
    if resolve(path)? != target { return Err("application process changed before capture started; start again".into()); }
    wasapi::initialize_mta().ok().map_err(|error| error.to_string())?;
    let result = (|| -> Result<(), String> {
        let mut client = AudioClient::new_application_loopback_client(target.pid, true)
            .map_err(|error| error.to_string())?;
        let format = WaveFormat::new(32, 32, SampleType::Float, RATE as usize, 2, None);
        client.initialize_client(&format, Direction::Capture,
            StreamMode::EventsShared { autoconvert: true, buffer_duration_hns: 0 }, None)
            .map_err(|error| error.to_string())?;
        let event = client.set_get_eventhandle().map_err(|error| error.to_string())?;
        let capture = client.get_audiocaptureclient().map_err(|error| error.to_string())?;
        // Process loopback's reported buffer size is unreliable. Allocate bounded scratch once.
        let mut packet = vec![0_u8; RATE as usize * FRAME_BYTES];
        ready.send(Ok(())).map_err(|_| "application capture preparation was cancelled")?;
        if start.recv().is_err() || stop.load(Ordering::Relaxed) || health.failed() { return Ok(()); }
        client.start_stream().map_err(|error| error.to_string())?;
        let running = (|| -> Result<(), String> {
            ready.send(Ok(())).map_err(|_| "application capture startup was cancelled")?;
            // A successfully started but unpublished source cannot overflow its
            // bridge or invalidate the existing route while the edit is prepared.
            if attach.recv().is_err() || stop.load(Ordering::Relaxed) || health.failed() { return Ok(()); }
            promote_audio_thread(health, RATE);
            let mut received_packet = false;
            while !stop.load(Ordering::Relaxed) && !health.failed() {
                let pending = capture.get_next_packet_size().map_err(|error| error.to_string())?
                    .ok_or("application capture is not a shared stream")?;
                if pending == 0 {
                    match event.wait_for_event(50) {
                        Ok(()) | Err(WasapiError::EventTimeout) => continue,
                        Err(error) => return Err(error.to_string()),
                    }
                }
                let (frames, info) = capture.read_from_device(&mut packet).map_err(|error| error.to_string())?;
                if frames == 0 { continue; }
                if received_packet && info.flags.data_discontinuity {
                    return Err("application capture data discontinuity".into());
                }
                received_packet = true;
                // The library zeroes silent packets. Only read the returned frames.
                for frame in packet[..frames as usize * FRAME_BYTES].chunks_exact(FRAME_BYTES) {
                    if stop.load(Ordering::Relaxed) { break; }
                    let [left, right] = decode_frame(frame, map);
                    writer.push([left, right, 0.0, 0.0, 0.0, 0.0]);
                    if health.failed() { break; }
                }
            }
            Ok(())
        })();
        let stopped = client.stop_stream().map_err(|error| error.to_string());
        running?;
        stopped
    })();
    // All COM-owned interfaces are dropped before uninitializing this apartment.
    wasapi::deinitialize();
    result
}

fn decode_frame(bytes: &[u8], map: InputMap) -> [f32; 2] {
    let stereo = [
        f32::from_le_bytes(bytes[..4].try_into().expect("float32 channel")),
        f32::from_le_bytes(bytes[4..8].try_into().expect("float32 channel")),
    ];
    map.read(&stereo)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_threads_get_raised_windows_scheduling_and_denial_is_not_a_fault() {
        let health = Arc::new(Health::default());
        let thread_health = health.clone();
        thread::spawn(move || promote_audio_thread(&thread_health, RATE)).join().unwrap();
        assert!(!health.priority_denied.load(Ordering::Relaxed));
        health.priority_denied.store(true, Ordering::Relaxed);
        let route = Health::default();
        health.propagate_to(&route);
        assert!(route.priority_denied.load(Ordering::Relaxed) && !route.failed());
    }

    #[test]
    fn unpublished_capture_failure_does_not_fail_the_running_route() {
        let health = Arc::new(Health::default());
        let (writer, _reader) = crate::bridge::channel(RATE, RATE, 10, 1, health.clone()).unwrap();
        let path = format!("C:\\mixlive-missing-process-{}\\never-started.exe", std::process::id());
        let error = ProcessCapture::prepare(path, ProcessTarget { pid: 0, started: 0 },
            InputMap::new(&[1, 2], 2).unwrap(), writer, health.clone()).err().unwrap();
        assert!(error.contains("not running"));
        assert!(!health.failed());
    }

    #[test]
    fn catalog_groups_children_rejects_ambiguity_and_own_tree_and_ignores_reused_parent() {
        let row = |pid, parent, started, path: &str| ProcessRow {
            target: ProcessTarget { pid, started }, parent, path: Some(path.into()),
        };
        let mut rows = vec![
            row(1, None, 1, "launcher.exe"),
            row(2, Some(1), 2, "chrome.exe"),
            row(3, Some(2), 3, "chrome.exe"),
            row(4, Some(3), 4, "chrome.exe"),
            row(5, Some(1), 5, "mixlive.exe"),
            row(6, Some(5), 1, "other.exe"),
        ];
        let apps = catalog_from_rows(&rows, 5);
        let find = |apps: &[AppInfo], path: &str| apps.iter().find(|app| app.path == path).unwrap().target.clone();
        assert_eq!(find(&apps, "chrome.exe").unwrap().pid, 2);
        let chrome = apps.iter().find(|app| app.path == "chrome.exe").unwrap();
        assert_eq!(chrome.ancestors, vec![1]);
        let sources = [crate::config::AppSource::new("chrome.exe".into()), crate::config::AppSource::new("other.exe".into())];
        assert_eq!(crate::devices::resolve_apps(&sources, &apps).unwrap().len(), 2);
        let mut overlapping = apps.clone();
        overlapping.iter_mut().find(|app| app.path == "other.exe").unwrap().ancestors.push(2);
        assert!(crate::devices::resolve_apps(&sources, &overlapping).unwrap_err().contains("overlapping"));
        assert!(find(&apps, "launcher.exe").is_err());
        assert!(find(&apps, "mixlive.exe").is_err());
        assert_eq!(find(&apps, "other.exe").unwrap().pid, 6);
        rows.push(row(7, Some(1), 7, "chrome.exe"));
        assert!(find(&catalog_from_rows(&rows, 5), "chrome.exe").is_err());
    }

    #[test]
    fn float_stereo_packets_keep_selected_order_and_mono_duplication() {
        let frame: Vec<u8> = [0.25_f32, -0.5].into_iter().flat_map(f32::to_le_bytes).collect();
        assert_eq!(decode_frame(&frame, InputMap::new(&[1, 2], 2).unwrap()), [0.25, -0.5]);
        assert_eq!(decode_frame(&frame, InputMap::new(&[2, 1], 2).unwrap()), [-0.5, 0.25]);
        assert_eq!(decode_frame(&frame, InputMap::new(&[2], 2).unwrap()), [-0.5; 2]);
    }
}

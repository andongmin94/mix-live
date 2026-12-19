use super::*;
use crate::{bridge::channel, control::LiveControls};
use mixlive_effects::{VocalChain, VocalConfig};
use std::time::Instant;

const TEST_AUX_TAG: u64 = 0x1_0100;

fn test_feeds(has_aux: bool, apps: Vec<OutputReader>, mixes: &[usize]) -> SourceFeeds {
    SourceFeeds { aux: if has_aux { AuxFeed::Shared(TEST_AUX_TAG) } else { AuxFeed::Disabled },
        aux_source: has_aux.then(|| AuxSource { input: "fixture-aux".into(), channels: vec![1, 2] }), apps,
        output_bindings: mixes.iter().enumerate().map(|(lane, &mix)| OutputBinding {
            mix: RouteMix::ALL[mix], output: "fixture-output".into(), channels: vec![(lane * 2 + 1) as u16, (lane * 2 + 2) as u16],
        }).collect() }
}

fn test_output(writer: crate::bridge::OutputWriter, mixes: Vec<usize>, health: &Arc<Health>) -> CaptureOutput {
    CaptureOutput::new(writer, mixes, health.clone(), Arc::new(AtomicBool::new(true)))
}

fn fixture(name: &str) -> EffectSpec {
    EffectSpec { plugin: std::env::var_os(name).unwrap().into(), class_id: None, state: None, bypassed: false }
}

fn wait_for(worker: &mut PluginWorker, health: &Health, frames: u64) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while health.captured_frames.load(Ordering::Acquire) < frames && !health.failed() && Instant::now() < deadline {
        worker.poll().unwrap(); thread::sleep(Duration::from_millis(1));
    }
    assert!(!health.failed(), "{:?}", health.error());
    assert_eq!(health.captured_frames.load(Ordering::Acquire), frames);
}

#[test]
fn capture_queue_rejects_overflow_and_invalid_input_without_waiting() {
    let (mut input, feed) = input_queue(2);
    input.push(&[0.1; 3], Some((TEST_AUX_TAG, &[[0.2, -0.1]; 3])));
    assert_eq!(feed.error(), Some("audio clock queue overflow; stopped instead of building unbounded latency"));
    let (mut input, feed) = input_queue(2);
    input.push(&[f32::NAN], None);
    assert!(feed.error().is_some());
}

#[test]
fn output_changes_reject_failed_preparation_and_forward_only_current_idle_faults() {
    let health = Arc::new(Health::default());
    let controls = Arc::new(LiveControls::new(0.0, [Some(0.0), None, Some(0.0)], false, 0, VocalConfig::default()).unwrap());
    let old_health = Arc::new(Health::default());
    let old_gate = Arc::new(AtomicBool::new(false));
    let (old_writer, _old_reader) = channel(48000, 48000, 10, 1, old_health.clone()).unwrap();
    let retained_health = Arc::new(Health::default());
    let retained_gate = Arc::new(AtomicBool::new(false));
    let (retained_writer, _retained_reader) = channel(48000, 48000, 10, 1, retained_health.clone()).unwrap();
    let ports = vec![CaptureOutput::new(old_writer, vec![0], old_health.clone(), old_gate.clone()),
        CaptureOutput::new(retained_writer, vec![2], retained_health, retained_gate.clone())];
    let capture = Capture::new(VocalChain::new(48000, VocalConfig::default()).unwrap(), 48000,
        ports, health.clone(), controls.clone()).unwrap();
    let mut feeds = test_feeds(false, vec![], &[0, 2]);
    feeds.output_bindings[1].output = "fixture-broadcast".into();
    feeds.output_bindings[1].channels = vec![1, 2];
    let original = feeds.output_bindings.clone();
    let (_input, mut worker) = spawn(capture, vec![], 48000, 100, health.clone(), feeds).unwrap();
    assert!(old_gate.load(Ordering::Acquire) && retained_gate.load(Ordering::Acquire));
    let mut next = original.clone();
    next[0].output = "replacement-monitor".into();
    let failed = Arc::new(Health::default());
    let failed_gate = Arc::new(AtomicBool::new(false));
    let (writer, _reader) = channel(48000, 44100, 10, 1, failed.clone()).unwrap();
    failed.fail(Fault::Device);
    let port = CaptureOutput::new(writer, vec![0], failed, failed_gate.clone());
    let error = worker.set_output_bindings(next.clone(), vec![Some(port), None], vec![(1, 1)], &controls).unwrap_err();
    assert!(error.contains("before attachment"));
    assert_eq!(worker.output_bindings(), original);
    assert!(!health.failed() && !failed_gate.load(Ordering::Acquire));
    assert!(old_gate.load(Ordering::Acquire) && retained_gate.load(Ordering::Acquire));

    let current = Arc::new(Health::default());
    let current_gate = Arc::new(AtomicBool::new(false));
    let (writer, _reader) = channel(48000, 44100, 10, 1, current.clone()).unwrap();
    let port = CaptureOutput::new(writer, vec![0], current.clone(), current_gate.clone());
    worker.set_output_bindings(next.clone(), vec![Some(port), None], vec![(1, 1)], &controls).unwrap();
    assert_eq!(worker.output_bindings(), next);
    assert_eq!(worker.output_groups, vec![vec![0], vec![2]]);
    assert!(!old_gate.load(Ordering::Acquire));
    assert!(current_gate.load(Ordering::Acquire) && retained_gate.load(Ordering::Acquire));
    old_health.fail(Fault::Overflow);
    // A subsequent acknowledged boundary establishes that the detached failure
    // is ignored, without relying on a scheduling sleep or a hardware callback.
    worker.set_output_bindings(next.clone(), vec![None, None], vec![(0, 0), (1, 1)], &controls).unwrap();
    assert!(!health.failed());
    current.fail(Fault::Resampler);
    let deadline = Instant::now() + Duration::from_secs(3);
    while !health.failed() && Instant::now() < deadline { thread::sleep(Duration::from_millis(1)); }
    assert_eq!(health.error(), Some("resampler failed"));
    assert_eq!(health.captured_frames.load(Ordering::Acquire), 0);
    assert_eq!(worker.output_bindings(), next);
    assert!(worker.finish(None).unwrap_err().contains("resampler failed"));
    assert!(!current_gate.load(Ordering::Acquire) && !retained_gate.load(Ordering::Acquire));
}

#[test]
#[ignore = "requires existing MIXLIVE_GAIN_VST3 fixture; no devices/windows"]
fn native_output_replacement_keeps_voice_aux_apps_and_delivers_to_the_new_writer() {
    let health = Arc::new(Health::default());
    let controls = Arc::new(LiveControls::new(0.0, [Some(0.0), None, Some(0.0)], true, 1, VocalConfig::default()).unwrap());
    for command in ["route aux output on", "route aux broadcast on", "route app1 output on", "route app1 broadcast on"] {
        controls.apply(command.parse().unwrap()).unwrap();
    }
    let retained_app = controls.app_controls()[0].clone();
    let monitor_health = Arc::new(Health::default());
    let monitor_gate = Arc::new(AtomicBool::new(false));
    let (monitor_writer, mut monitor) = channel(48000, 48000, 10, 1, monitor_health.clone()).unwrap();
    let old_health = Arc::new(Health::default());
    let old_gate = Arc::new(AtomicBool::new(false));
    let (old_writer, mut old_reader) = channel(48000, 48000, 10, 1, old_health.clone()).unwrap();
    let ports = vec![CaptureOutput::new(monitor_writer, vec![0], monitor_health, monitor_gate.clone()),
        CaptureOutput::new(old_writer, vec![2], old_health.clone(), old_gate.clone())];
    let mut capture = Capture::new(VocalChain::new(48000, VocalConfig::default()).unwrap(), 48000,
        ports, health.clone(), controls.clone()).unwrap();
    let pitch = PitchConfig { key: 7, scale: PitchScale::Minor, ..PitchConfig::default() };
    capture.prepare_pitch(48000, pitch).unwrap();
    let (mut app_writer, app_reader) = channel(48000, 48000, 10, 1, health.clone()).unwrap();
    let mut plugin = load_effect(&fixture("MIXLIVE_GAIN_VST3"), 48000).unwrap();
    plugin.set_parameter(0, 0.5).unwrap();
    let plugins = vec![(plugin, Arc::new(AtomicBool::new(false)))];
    let mut feeds = test_feeds(true, vec![app_reader], &[0, 2]);
    feeds.output_bindings[1].output = "fixture-broadcast".into();
    feeds.output_bindings[1].channels = vec![1, 2];
    let (mut input, mut worker) = spawn(capture, plugins, 48000, 100, health.clone(), feeds).unwrap();
    let retained_plugin = worker.slots[0].plugin.clone();
    let vocal = worker.vocal_settings();
    for _ in 0..1536 { app_writer.push([0.04, -0.08, 0.0, 0.0, 0.0, 0.0]); }
    input.push(&[0.2; 1536], Some((TEST_AUX_TAG, &[[0.02, 0.03]; 1536])));
    wait_for(&mut worker, &health, 1536);
    let mut before_peak = 0.0_f32;
    for _ in 0..1536 {
        before_peak = before_peak.max(monitor.next_frame([1.0; 3])[0].abs());
        old_reader.next_frame([1.0; 3]);
    }
    assert!(before_peak > 0.1 && retained_app.take_peak() > 0.05);

    let next_health = Arc::new(Health::default());
    let next_gate = Arc::new(AtomicBool::new(false));
    let (writer, mut replacement) = channel(48000, 48000, 10, 1, next_health.clone()).unwrap();
    let mut bindings = worker.output_bindings().to_vec();
    bindings[1].output = "new-broadcast".into();
    bindings[1].channels = vec![2, 1];
    let port = CaptureOutput::new(writer, vec![2], next_health, next_gate.clone());
    worker.set_output_bindings(bindings.clone(), vec![None, Some(port)], vec![(0, 0)], &controls).unwrap();
    assert_eq!(worker.output_bindings(), bindings);
    assert!(Arc::ptr_eq(&worker.slots[0].plugin, &retained_plugin));
    assert!(Arc::ptr_eq(&worker.app_controls()[0], &retained_app));
    assert_eq!(worker.effect_parameters(0).unwrap()[0].normalized, 0.5);
    assert_eq!(worker.pitch_config(), pitch);
    assert_eq!(worker.vocal_settings(), vocal);
    assert_eq!(worker.chain.as_ref().unwrap().compensation, 0);
    assert!(monitor_gate.load(Ordering::Acquire) && next_gate.load(Ordering::Acquire));
    assert!(!old_gate.load(Ordering::Acquire));
    old_health.fail(Fault::Device);

    for _ in 0..1536 { app_writer.push([0.04, -0.08, 0.0, 0.0, 0.0, 0.0]); }
    input.push(&[0.2; 1536], Some((TEST_AUX_TAG, &[[0.02, 0.03]; 1536])));
    wait_for(&mut worker, &health, 3072);
    for _ in 0..1024 {
        monitor.next_frame([1.0; 3]);
        replacement.next_frame([1.0; 3]);
    }
    for frame in [monitor.next_frame([1.0; 3]), replacement.next_frame([1.0; 3])] {
        // Unchanged .5 native gain affects only mic. AUX/app retain their own
        // stereo contributions; the broadcast logical slot 2 is compact lane 1.
        assert!((frame[0] - 0.16).abs() < 0.001, "{frame:?}");
        assert!((frame[1] - 0.05).abs() < 0.001, "{frame:?}");
    }
    assert!(!health.failed());
    worker.finish(None).unwrap();
    assert!(!monitor_gate.load(Ordering::Acquire) && !next_gate.load(Ordering::Acquire));
}

#[test]
fn live_aux_changes_reject_failed_feeds_and_commit_current_topology() {
    let health = Arc::new(Health::default());
    let controls = Arc::new(LiveControls::new(0.0, [Some(0.0), Some(0.0), None], false, 1, VocalConfig::default()).unwrap());
    let retained_app = controls.app_controls()[0].clone();
    let (writer, _output) = channel(48000, 48000, 10, 2, health.clone()).unwrap();
    let capture = Capture::new(VocalChain::new(48000, VocalConfig::default()).unwrap(), 48000,
        vec![test_output(writer, vec![0, 1], &health)], health.clone(), controls.clone()).unwrap();
    let (_app_writer, app_reader) = channel(48000, 48000, 10, 1, health.clone()).unwrap();
    let (_input, mut worker) = spawn(capture, vec![], 48000, 100, health.clone(), test_feeds(false, vec![app_reader], &[0, 1])).unwrap();
    let shared = AuxSource { input: "shared-input".into(), channels: vec![3, 4] };
    worker.set_aux_source(Some(shared.clone()), AuxFeed::Shared(TEST_AUX_TAG), &controls).unwrap();
    assert_eq!(worker.aux_source(), Some(&shared));
    assert!(!controls.has_aux());
    controls.publish_aux(true);
    assert!((controls.source_trim_db(crate::control::RouteSource::Aux).unwrap() + 12.0).abs() < 1e-5);
    for mix in controls.mixes() { assert!(!controls.route_state(crate::control::RouteSource::Aux, mix).unwrap().0); }
    for command in ["trim aux -6", "mute aux", "route aux send on", "level aux send -7"] {
        controls.apply(command.parse().unwrap()).unwrap();
    }
    let pitch = PitchConfig { strength: 0.7, ..PitchConfig::default() };
    worker.set_pitch_config(pitch).unwrap();
    assert_eq!(worker.chain.as_ref().unwrap().compensation, 2048);

    let independent = AuxSource { input: "independent-input".into(), channels: vec![2, 1] };
    let failed = Arc::new(Health::default());
    let (_writer, reader) = channel(44100, 48000, 10, 1, failed.clone()).unwrap();
    let rejected_gate = Arc::new(AtomicBool::new(false));
    failed.fail(Fault::Device);
    let feed = AuxFeed::Independent { reader: Box::new(reader), health: failed, enabled: rejected_gate.clone() };
    assert!(worker.set_aux_source(Some(independent.clone()), feed, &controls).unwrap_err().contains("before attachment"));
    assert!(!rejected_gate.load(Ordering::Acquire) && !health.failed());
    assert_eq!(worker.aux_source(), Some(&shared));

    let previous_health = Arc::new(Health::default());
    let (_writer, reader) = channel(44100, 48000, 10, 1, previous_health.clone()).unwrap();
    let previous_gate = Arc::new(AtomicBool::new(false));
    worker.set_aux_source(Some(independent.clone()), AuxFeed::Independent { reader: Box::new(reader),
        health: previous_health.clone(), enabled: previous_gate.clone() }, &controls).unwrap();
    assert_eq!(worker.aux_source(), Some(&independent));
    assert!(previous_gate.load(Ordering::Acquire));
    assert!(controls.is_muted(crate::control::MuteTarget::Aux));
    assert!((controls.source_trim_db(crate::control::RouteSource::Aux).unwrap() + 6.0).abs() < 1e-5);
    let (sent, level) = controls.route_state(crate::control::RouteSource::Aux, crate::control::RouteMix::Send).unwrap();
    assert!(sent && (level + 7.0).abs() < 1e-5);
    worker.set_aux_source(Some(shared.clone()), AuxFeed::Shared(TEST_AUX_TAG + (1 << 16)), &controls).unwrap();
    assert!(!previous_gate.load(Ordering::Acquire));
    previous_health.fail(Fault::Overflow); // an already retired callback cannot fail this route
    worker.set_aux_source(None, AuxFeed::Disabled, &controls).unwrap();
    assert!(worker.aux_source().is_none() && controls.has_aux());
    controls.publish_aux(false);
    worker.set_pitch_config(PitchConfig::default()).unwrap();
    assert_eq!(worker.chain.as_ref().unwrap().compensation, 0);
    assert!(Arc::ptr_eq(&worker.app_controls()[0], &retained_app));
    worker.set_aux_source(Some(shared.clone()), AuxFeed::Shared(TEST_AUX_TAG + (2 << 16)), &controls).unwrap();
    controls.publish_aux(true);
    assert!(!controls.is_muted(crate::control::MuteTarget::Aux));
    assert!((controls.source_trim_db(crate::control::RouteSource::Aux).unwrap() + 12.0).abs() < 1e-5);
    for mix in controls.mixes() { assert!(!controls.route_state(crate::control::RouteSource::Aux, mix).unwrap().0); }
    assert!(!health.failed());
    assert_eq!(health.captured_frames.load(Ordering::Acquire), 0);
    worker.finish(None).unwrap();
}

#[test]
fn current_independent_aux_failure_reaches_idle_worker_without_rebinding() {
    let health = Arc::new(Health::default());
    let controls = Arc::new(LiveControls::new(0.0, [Some(0.0), None, None], false, 0, VocalConfig::default()).unwrap());
    let (writer, _output) = channel(48000, 48000, 10, 1, health.clone()).unwrap();
    let capture = Capture::new(VocalChain::new(48000, VocalConfig::default()).unwrap(), 48000,
        vec![test_output(writer, vec![0], &health)], health.clone(), controls.clone()).unwrap();
    let (_input, mut worker) = spawn(capture, vec![], 48000, 100, health.clone(), test_feeds(false, vec![], &[0])).unwrap();
    let local = Arc::new(Health::default());
    let (_writer, reader) = channel(44100, 48000, 10, 1, local.clone()).unwrap();
    let source = AuxSource { input: "independent-input".into(), channels: vec![1, 2] };
    let enabled = Arc::new(AtomicBool::new(false));
    worker.set_aux_source(Some(source.clone()), AuxFeed::Independent { reader: Box::new(reader),
        health: local.clone(), enabled: enabled.clone() }, &controls).unwrap();
    local.fail(Fault::Resampler);
    let deadline = Instant::now() + Duration::from_secs(3);
    while !health.failed() && Instant::now() < deadline { thread::sleep(Duration::from_millis(1)); }
    assert_eq!(health.error(), Some("resampler failed"));
    assert_eq!(worker.aux_source(), Some(&source));
    assert!(worker.finish(None).unwrap_err().contains("resampler failed"));
    assert!(!enabled.load(Ordering::Acquire));
}

#[test]
#[ignore = "requires existing MIXLIVE_GAIN_VST3 fixture; no devices/windows"]
fn native_aux_boundary_discards_queued_old_pairs_and_preserves_voice_and_apps() {
    let health = Arc::new(Health::default());
    let controls = Arc::new(LiveControls::new(0.0, [Some(0.0), Some(0.0), None], true, 1, VocalConfig::default()).unwrap());
    for command in ["route aux output on", "route aux send on", "route app1 output on", "route app1 send on"] {
        controls.apply(command.parse().unwrap()).unwrap();
    }
    let retained_app = controls.app_controls()[0].clone();
    let (writer, mut output) = channel(48000, 48000, 10, 2, health.clone()).unwrap();
    let capture = Capture::new(VocalChain::new(48000, VocalConfig::default()).unwrap(), 48000,
        vec![test_output(writer, vec![0, 1], &health)], health.clone(), controls.clone()).unwrap();
    let (mut app_writer, app_reader) = channel(48000, 48000, 10, 1, health.clone()).unwrap();
    let mut plugin = load_effect(&fixture("MIXLIVE_GAIN_VST3"), 48000).unwrap();
    plugin.set_parameter(0, 0.5).unwrap();
    let plugins = vec![(plugin, Arc::new(AtomicBool::new(false)))];
    let (mut input, mut worker) = spawn(capture, plugins, 48000, 100, health.clone(), test_feeds(true, vec![app_reader], &[0, 1])).unwrap();
    let retained_plugin = worker.slots[0].plugin.clone();

    let failed = Arc::new(Health::default());
    let (_writer, reader) = channel(44100, 48000, 10, 1, failed.clone()).unwrap();
    failed.fail(Fault::Device);
    let rejected = AuxSource { input: "failed-replacement".into(), channels: vec![1, 2] };
    assert!(worker.set_aux_source(Some(rejected), AuxFeed::Independent { reader: Box::new(reader),
        health: failed, enabled: Arc::new(AtomicBool::new(false)) }, &controls).is_err());
    assert!(Arc::ptr_eq(&worker.slots[0].plugin, &retained_plugin));
    assert_eq!(worker.effect_parameters(0).unwrap()[0].normalized, 0.5);
    assert!(!health.failed());

    let capture = PreparedSourceChange::aux(&controls, &worker.app_controls(), true, 48000, 0).unwrap();
    let next_tag = TEST_AUX_TAG + (1 << 16);
    let change = AuxChange { capture: Box::new(capture), feed: AuxFeed::Shared(next_tag), applied: false };
    for _ in 0..1536 { app_writer.push([0.04, -0.08, 0.0, 0.0, 0.0, 0.0]); }
    // Hold the real processor while enqueuing old-tag frames and a replacement.
    // At most one old block can enter processing; all following queued frames
    // must be interpreted by the new source. No timing sleeps establish this order.
    let held = retained_plugin.lock().unwrap();
    let mut old_aux = [[f32::NAN; 2]; 1536];
    old_aux[..CAPTURE_BLOCK].fill([0.25, -0.15]);
    input.push(&[0.2; 1536], Some((TEST_AUX_TAG, &old_aux)));
    assert!(worker.chain.as_mut().unwrap().requests.push(ProcessingChange::Aux(change)).is_ok());
    drop(held);
    wait_for(&mut worker, &health, 1536);
    let ProcessingChange::Aux(retired) = worker.chain.as_mut().unwrap().retired.pop().expect("AUX acknowledgment") else {
        panic!("unexpected processing acknowledgment");
    };
    assert!(retired.applied);
    drop(retired);
    assert!(Arc::ptr_eq(&worker.slots[0].plugin, &retained_plugin));
    assert!(Arc::ptr_eq(&worker.app_controls()[0], &retained_app));
    assert_eq!(worker.effect_parameters(0).unwrap()[0].normalized, 0.5);
    for _ in 0..1024 { output.next_frame([1.0; 3]); }
    let frame = output.next_frame([1.0; 3]);
    // Old AUX, including its stale NaNs, is absent. The same VST processes mic
    // once, and the same independent app bypasses it on both output mixes.
    for (actual, expected) in frame.into_iter().zip([0.14, 0.02, 0.14, 0.02, 0.0, 0.0]) {
        assert!((actual - expected).abs() < 0.001, "{actual} != {expected}");
    }
    assert!(retained_app.take_peak() > 0.05);
    assert!(!health.failed());
    for _ in 0..4096 { output.next_frame([1.0; 3]); }
    let local = Arc::new(Health::default());
    let (mut aux_writer, aux_reader) = channel(48000, 48000, 10, 1, local.clone()).unwrap();
    let enabled = Arc::new(AtomicBool::new(false));
    let independent = AuxSource { input: "independent-fixture".into(), channels: vec![1, 2] };
    worker.set_aux_source(Some(independent.clone()), AuxFeed::Independent { reader: Box::new(aux_reader),
        health: local.clone(), enabled: enabled.clone() }, &controls).unwrap();
    assert_eq!(worker.aux_source(), Some(&independent));
    assert!(enabled.load(Ordering::Acquire));
    for _ in 0..1536 {
        app_writer.push([0.04, -0.08, 0.0, 0.0, 0.0, 0.0]);
        aux_writer.push([0.06, 0.12, 0.0, 0.0, 0.0, 0.0]);
    }
    input.push(&[0.2; 1536], Some((next_tag, &[[f32::NAN; 2]; 1536])));
    wait_for(&mut worker, &health, 3072);
    for _ in 0..1024 { output.next_frame([1.0; 3]); }
    for (actual, expected) in output.next_frame([1.0; 3]).into_iter().zip([0.2, 0.14, 0.2, 0.14, 0.0, 0.0]) {
        assert!((actual - expected).abs() < 0.001, "{actual} != {expected}");
    }
    assert!(Arc::ptr_eq(&worker.slots[0].plugin, &retained_plugin));
    assert_eq!(worker.effect_parameters(0).unwrap()[0].normalized, 0.5);
    assert!(!health.failed() && !local.failed());
    worker.finish(None).unwrap();
    assert!(!enabled.load(Ordering::Acquire));
}

#[test]
fn live_vocal_settings_acknowledge_before_publication_and_keep_independent_targets() {
    use mixlive_effects::{Preset, VocalParameter};
    let config = VocalConfig { preset: Preset::Warm, ..VocalConfig::default() };
    let health = Arc::new(Health::default());
    let controls = Arc::new(LiveControls::new(0.0, [Some(0.0), Some(0.0), None], true, 0, config).unwrap());
    let (writer, _reader) = channel(48000, 48000, 10, 2, health.clone()).unwrap();
    let mut capture = Capture::new(VocalChain::new(48000, config).unwrap(), 48000,
        vec![test_output(writer, vec![0, 1], &health)], health.clone(), controls.clone()).unwrap();
    let pitch = PitchConfig { strength: 0.8, ..PitchConfig::default() };
    capture.prepare_pitch(48000, pitch).unwrap();
    let (_input, mut worker) = spawn(capture, vec![], 48000, 100, health.clone(), test_feeds(true, vec![], &[0, 1])).unwrap();
    for parameter in VocalParameter::ALL {
        let range = parameter.range();
        let value = (range.start() + range.end()) * 0.5;
        controls.apply(crate::control::LiveCommand::Vocal { parameter, value }).unwrap();
    }
    let targets = VocalParameter::ALL.map(|parameter| controls.vocal_value(parameter));
    let next = VocalSettings { preset: Preset::Bright, reverb_predelay_ms: 80.0, echo_time_ms: 1000.0 };
    worker.set_vocal_settings(next, controls.vocal_config()).unwrap();
    assert_eq!(worker.vocal_settings(), next);
    assert_eq!(controls.vocal_config().settings(), config.settings());
    assert_eq!(worker.pitch_config(), pitch);
    assert_eq!(worker.chain.as_ref().unwrap().compensation, 2048);
    assert!(worker.description.contains("Vocal: bright; reverb pre-delay 80.0 ms; echo time 1000.0 ms"));
    controls.publish_vocal_settings(worker.vocal_settings());
    assert_eq!(controls.vocal_config().settings(), next);
    assert_eq!(VocalParameter::ALL.map(|parameter| controls.vocal_value(parameter)), targets);
    for invalid in [VocalSettings { reverb_predelay_ms: f32::NAN, ..next },
        VocalSettings { reverb_predelay_ms: 81.0, ..next }, VocalSettings { echo_time_ms: 9.0, ..next }] {
        assert!(worker.set_vocal_settings(invalid, controls.vocal_config()).is_err());
        assert_eq!(worker.vocal_settings(), next);
        assert_eq!(controls.vocal_config().settings(), next);
        assert_eq!(VocalParameter::ALL.map(|parameter| controls.vocal_value(parameter)), targets);
        assert!(!health.failed());
    }
    let off = VocalSettings { preset: Preset::Off, ..next };
    worker.set_vocal_settings(off, controls.vocal_config()).unwrap();
    controls.publish_vocal_settings(worker.vocal_settings());
    assert_eq!(worker.vocal_settings(), off);
    assert_eq!(controls.vocal_parameters().count(), 5);
    assert_eq!(VocalParameter::ALL.map(|parameter| controls.vocal_value(parameter)), targets);
    assert_eq!(worker.pitch_config(), pitch);
    assert_eq!(worker.chain.as_ref().unwrap().compensation, 2048);
    assert_eq!(health.captured_frames.load(Ordering::Relaxed), 0);
    worker.finish(None).unwrap();
}

#[test]
fn live_pitch_updates_commit_on_idle_boundaries_and_reject_invalid_preparation() {
    let health = Arc::new(Health::default());
    let controls = Arc::new(LiveControls::new(0.0, [Some(0.0), Some(0.0), None], true, 0, VocalConfig::default()).unwrap());
    let (writer, _reader) = channel(48000, 48000, 10, 2, health.clone()).unwrap();
    let mut capture = Capture::new(VocalChain::new(48000, VocalConfig::default()).unwrap(), 48000,
        vec![test_output(writer, vec![0, 1], &health)], health.clone(), controls).unwrap();
    let enabled = PitchConfig { key: 7, scale: PitchScale::Minor, strength: 0.8, retune_ms: 67.0 };
    capture.prepare_pitch(48000, enabled).unwrap();
    let (_input, mut worker) = spawn(capture, vec![], 48000, 100, health.clone(), test_feeds(true, vec![], &[0, 1])).unwrap();
    assert_eq!(worker.pitch_config(), enabled);
    assert_eq!(worker.chain.as_ref().unwrap().pitch_latency, 2048);
    assert_eq!(worker.chain.as_ref().unwrap().compensation, 2048);

    let disabled = PitchConfig { strength: 0.0, ..enabled };
    worker.set_pitch_config(disabled).unwrap();
    assert_eq!(worker.pitch_config(), disabled);
    assert_eq!(worker.chain.as_ref().unwrap().pitch_latency, 0);
    assert_eq!(worker.chain.as_ref().unwrap().compensation, 0);
    let reference = PitchConfig { key: 2, scale: PitchScale::Major, retune_ms: 140.0, ..disabled };
    worker.set_pitch_config(reference).unwrap();
    assert_eq!(worker.pitch_config(), reference);
    assert_eq!(worker.chain.as_ref().unwrap().pitch_latency, 0);

    // Test the runtime admission calculation with a synthetic reported latency;
    // no plugin or audio input is used, and no hardware latency is inferred.
    worker.chain.as_mut().unwrap().latency = 95_000;
    assert!(worker.set_pitch_config(enabled).unwrap_err().contains("2-second"));
    assert_eq!(worker.pitch_config(), reference);
    assert_eq!(worker.chain.as_ref().unwrap().pitch_latency, 0);
    assert_eq!(worker.chain.as_ref().unwrap().compensation, 0);
    worker.chain.as_mut().unwrap().latency = 0;

    worker.set_pitch_config(enabled).unwrap();
    let changed = PitchConfig { strength: 0.35, ..reference };
    worker.set_pitch_config(changed).unwrap();
    assert_eq!(worker.pitch_config(), changed);
    assert_eq!(worker.chain.as_ref().unwrap().pitch_latency, 2048);
    assert_eq!(worker.chain.as_ref().unwrap().compensation, 2048);
    assert!(worker.description.contains("Pitch: D major; correction 35%; retune 140.0 ms"));
    for invalid in [PitchConfig { key: 12, ..changed }, PitchConfig { strength: f32::NAN, ..changed },
        PitchConfig { retune_ms: 201.0, ..changed }] {
        assert!(worker.set_pitch_config(invalid).is_err());
        assert_eq!(worker.pitch_config(), changed);
        assert_eq!(worker.chain.as_ref().unwrap().compensation, 2048);
        assert!(!health.failed());
    }
    worker.set_pitch_config(reference).unwrap();
    assert_eq!(worker.pitch_config(), reference);
    assert_eq!(worker.chain.as_ref().unwrap().pitch_latency, 0);
    assert_eq!(worker.chain.as_ref().unwrap().compensation, 0);
    assert_eq!(health.captured_frames.load(Ordering::Relaxed), 0);
    worker.finish(None).unwrap();
}

#[test]
fn live_app_edits_keep_retained_bridge_audio_and_publish_only_after_acknowledgment() {
    let health = Arc::new(Health::default());
    let controls = Arc::new(LiveControls::new(0.0, [Some(0.0), Some(0.0), None], true, 2, VocalConfig::default()).unwrap());
    for command in ["route aux output on", "route aux send on", "route app2 output on", "route app2 send on", "trim app2 -3"] {
        controls.apply(command.parse().unwrap()).unwrap();
    }
    let retained = controls.app_controls()[1].clone();
    let (writer, mut output) = channel(48000, 48000, 10, 2, health.clone()).unwrap();
    let capture = Capture::new(VocalChain::new(48000, VocalConfig::default()).unwrap(), 48000,
        vec![test_output(writer, vec![0, 1], &health)], health.clone(), controls.clone()).unwrap();
    let (_first_writer, first_reader) = channel(48000, 48000, 10, 1, health.clone()).unwrap();
    let (mut retained_writer, retained_reader) = channel(48000, 48000, 10, 1, health.clone()).unwrap();
    let (mut input, mut worker) = spawn(capture, vec![], 48000, 100, health.clone(), test_feeds(true, vec![first_reader, retained_reader], &[0, 1])).unwrap();

    // An unedited route with the same bridge provides a sample-for-sample
    // reference for retained resampler/queue history through index compaction.
    let reference_health = Arc::new(Health::default());
    let reference_controls = Arc::new(LiveControls::new(0.0, [Some(0.0), Some(0.0), None], true, 1, VocalConfig::default()).unwrap());
    for command in ["route aux output on", "route aux send on", "route app1 output on", "route app1 send on", "trim app1 -3"] {
        reference_controls.apply(command.parse().unwrap()).unwrap();
    }
    let (reference_writer, mut reference_output) = channel(48000, 48000, 10, 2, reference_health.clone()).unwrap();
    let mut reference = Capture::new(VocalChain::new(48000, VocalConfig::default()).unwrap(), 48000,
        vec![test_output(reference_writer, vec![0, 1], &reference_health)], reference_health.clone(), reference_controls).unwrap();
    let (mut reference_source, mut reference_reader) = channel(48000, 48000, 10, 1, reference_health.clone()).unwrap();
    for frame in 0..1536 {
        let value = (frame as f32 * 0.037).sin() * 0.1;
        let sample = [value, -0.4 * value, 0.0, 0.0, 0.0, 0.0];
        retained_writer.push(sample);
        reference_source.push(sample);
    }
    let invalid_stop = Arc::new(AtomicBool::new(false));
    assert!(worker.remove_app(2, invalid_stop.clone(), &controls).is_err());
    assert!(!invalid_stop.load(Ordering::Relaxed) && !health.failed());
    let mut added_writer = None;
    let mut output_peak = 0.0_f32;
    for block in 0..6 {
        let samples: Vec<_> = (0..256).map(|_| reference_reader.next_source_frame()).collect();
        reference.push_with_effect(&[0.04; 256], Some(&[[0.02, -0.03]; 256]), &[&samples], &mut |_, _| true);
        input.push(&[0.04; 256], Some((TEST_AUX_TAG, &[[0.02, -0.03]; 256])));
        wait_for(&mut worker, &health, (block + 1) * 256);
        for _ in 0..256 {
            for (actual, expected) in output.next_frame([1.0; 3]).into_iter().zip(reference_output.next_frame([1.0; 3])) {
                assert!((actual - expected).abs() < 1e-6, "{actual} != {expected}");
                output_peak = output_peak.max(actual.abs());
            }
        }
        match block {
            0 => {
                let stopped = Arc::new(AtomicBool::new(false));
                worker.remove_app(0, stopped.clone(), &controls).unwrap();
                assert!(stopped.load(Ordering::Relaxed));
                assert_eq!(controls.app_count(), 2);
                assert_eq!(worker.app_count(), 1);
                assert!(Arc::ptr_eq(&worker.app_controls()[0], &retained));
                controls.publish_apps(worker.app_controls());
            }
            1 => {
                let (writer, reader) = channel(48000, 48000, 10, 1, health.clone()).unwrap();
                added_writer = Some(writer);
                let app = Arc::new(AppControls::new(&crate::config::AppSource::new("new-app.exe".into())).unwrap());
                worker.add_app(reader, app, &controls).unwrap();
                assert_eq!(controls.app_count(), 1);
                assert_eq!(worker.app_count(), 2);
                controls.publish_apps(worker.app_controls());
                for mix in controls.mixes() {
                    assert!(!controls.route_state(crate::control::RouteSource::App(1), mix).unwrap().0);
                }
            }
            2 => {
                worker.remove_app(1, Arc::new(AtomicBool::new(false)), &controls).unwrap();
                controls.publish_apps(worker.app_controls());
                drop(added_writer.take());
            }
            _ => {}
        }
        assert!(Arc::ptr_eq(&controls.app_controls()[0], &retained));
    }
    // Mic + AUX alone peaks at 0.06: this comparison must include actual app
    // signal, not only the identical silence emitted while the bridges prime.
    assert!(output_peak > 0.1, "app audio did not reach the compared output");
    assert!(retained.take_peak() > 0.05);
    assert!(!reference_health.failed());
    worker.remove_app(0, Arc::new(AtomicBool::new(false)), &controls).unwrap();
    controls.publish_apps(worker.app_controls());
    assert_eq!(controls.app_count(), 0);
    assert_eq!(worker.app_count(), 0);
    let mut writers = Vec::new();
    for index in 0..MAX_APPS {
        let (writer, reader) = channel(48000, 48000, 10, 1, health.clone()).unwrap();
        writers.push(writer);
        let source = crate::config::AppSource::new(format!("app-{index}.exe"));
        worker.add_app(reader, Arc::new(AppControls::new(&source).unwrap()), &controls).unwrap();
        controls.publish_apps(worker.app_controls());
    }
    let (_writer, reader) = channel(48000, 48000, 10, 1, health.clone()).unwrap();
    let source = crate::config::AppSource::new("extra-app.exe".into());
    assert!(worker.add_app(reader, Arc::new(AppControls::new(&source).unwrap()), &controls).is_err());
    assert_eq!(worker.app_count(), MAX_APPS);
    assert!(!health.failed());
    worker.finish(None).unwrap();
}

fn assert_edited_chain_output(input: &mut QueuedInput, worker: &mut PluginWorker,
    reader: &mut crate::bridge::OutputReader, app_writer: &mut crate::bridge::OutputWriter, health: &Health, voice: f32) {
    let before = health.captured_frames.load(Ordering::Relaxed);
    for _ in 0..1536 { app_writer.push([0.08, -0.04, 0.0, 0.0, 0.0, 0.0]); }
    input.push(&[0.4; 1536], Some((TEST_AUX_TAG, &[[0.1, -0.2]; 1536])));
    wait_for(worker, health, before + 1536);
    for _ in 0..1024 { reader.next_frame([1.0; 3]); }
    // Both logical outputs receive exactly one processed mic plus unchanged AUX/app.
    for (actual, expected) in reader.next_frame([1.0; 3]).into_iter()
        .zip([voice + 0.18, voice - 0.24, voice + 0.18, voice - 0.24]) {
        assert!((actual - expected).abs() < 0.001, "{actual} != {expected}");
    }
    for _ in 0..4096 { reader.next_frame([1.0; 3]); }
}

#[test]
#[ignore = "requires existing MIXLIVE_GAIN_VST3 and MIXLIVE_STATE_VST3 fixtures; no devices/windows"]
fn native_live_chain_edits_preserve_instances_outputs_and_the_empty_worker() {
    let health = Arc::new(Health::default());
    let controls = Arc::new(LiveControls::new(0.0, [Some(0.0), Some(0.0), None], true, 1, VocalConfig::default()).unwrap());
    for command in ["route aux output on", "route aux send on", "route app1 output on", "route app1 send on"] {
        controls.apply(command.parse().unwrap()).unwrap();
    }
    let (writer, mut reader) = channel(48000, 48000, 10, 2, health.clone()).unwrap();
    let capture = Capture::new(VocalChain::new(48000, VocalConfig::default()).unwrap(), 48000,
        vec![test_output(writer, vec![0, 1], &health)], health.clone(), controls.clone()).unwrap();
    let (mut app_writer, app_reader) = channel(48000, 48000, 10, 1, health.clone()).unwrap();
    let (mut input, mut worker) = spawn(capture, vec![], 48000, 100, health.clone(), test_feeds(true, vec![app_reader], &[0, 1])).unwrap();
    assert!(worker.effects().is_empty());
    let spec = fixture("MIXLIVE_GAIN_VST3");
    // No capture frames are needed for an empty-to-nonempty handoff.
    worker.edit_chain(ChainEdit::Add(spec.clone())).unwrap();
    worker.set_effect_parameter(0, 0, 0.5).unwrap();
    let first = worker.slots[0].plugin.clone();
    worker.edit_chain(ChainEdit::Add(spec.clone())).unwrap();
    worker.set_effect_parameter(1, 0, 0.25).unwrap();
    let second = worker.slots[1].plugin.clone();
    assert_eq!(health.captured_frames.load(Ordering::Relaxed), 0);
    assert_edited_chain_output(&mut input, &mut worker, &mut reader, &mut app_writer, &health, 0.05);

    worker.edit_chain(ChainEdit::Move { from: 0, to: 1 }).unwrap();
    assert!(Arc::ptr_eq(&worker.slots[0].plugin, &second));
    assert!(Arc::ptr_eq(&worker.slots[1].plugin, &first));
    assert_eq!(worker.effect_parameters(0).unwrap()[0].normalized, 0.25);
    assert_eq!(worker.effect_parameters(1).unwrap()[0].normalized, 0.5);
    controls.replace_effects(worker.effect_flags());
    controls.apply("bypass 2 on".parse().unwrap()).unwrap();
    assert!(!worker.effects()[0].bypassed && worker.effects()[1].bypassed);
    controls.apply("bypass 2 off".parse().unwrap()).unwrap();

    let missing = EffectSpec { plugin: spec.plugin.with_file_name("missing-mixlive-effect.vst3"), ..spec.clone() };
    for edit in [ChainEdit::Remove { index: 2 }, ChainEdit::Move { from: 0, to: 2 },
        ChainEdit::Add(missing), ChainEdit::Add(fixture("MIXLIVE_STATE_VST3"))] {
        assert!(worker.edit_chain(edit).is_err());
        assert!(!health.failed());
        assert_eq!(worker.slots.len(), 2);
        assert!(Arc::ptr_eq(&worker.slots[0].plugin, &second));
        assert!(Arc::ptr_eq(&worker.slots[1].plugin, &first));
    }
    assert_edited_chain_output(&mut input, &mut worker, &mut reader, &mut app_writer, &health, 0.05);
    worker.edit_chain(ChainEdit::Remove { index: 0 }).unwrap();
    assert!(Arc::ptr_eq(&worker.slots[0].plugin, &first));
    assert_edited_chain_output(&mut input, &mut worker, &mut reader, &mut app_writer, &health, 0.2);
    worker.edit_chain(ChainEdit::Remove { index: 0 }).unwrap();
    assert!(worker.effects().is_empty());
    controls.replace_effects(worker.effect_flags());
    assert!(controls.effect_bypassed(0).is_err());
    assert!(worker.description.contains("Serial chain: 0 effects"));
    assert_edited_chain_output(&mut input, &mut worker, &mut reader, &mut app_writer, &health, 0.4);
    // VST3 edits after a live enable/disable keep the currently committed pitch
    // compensation, not the startup configuration. The fixture reports zero latency;
    // while idle, synthetic cached latency makes Remove exercise PDC preparation.
    // Actual 0/71-sample audio alignment is covered by the portable capture test.
    let pitch = PitchConfig { strength: 0.7, ..PitchConfig::default() };
    worker.set_pitch_config(pitch).unwrap();
    worker.edit_chain(ChainEdit::Add(spec.clone())).unwrap();
    assert_eq!(worker.chain.as_ref().unwrap().compensation, 2048);
    let retained_vst = worker.slots[0].plugin.clone();
    worker.set_effect_parameter(0, 0, 0.375).unwrap();
    let vocal = VocalSettings { preset: mixlive_effects::Preset::Natural, reverb_predelay_ms: 55.0, echo_time_ms: 420.0 };
    worker.set_vocal_settings(vocal, controls.vocal_config()).unwrap();
    controls.publish_vocal_settings(worker.vocal_settings());
    assert!(Arc::ptr_eq(&worker.slots[0].plugin, &retained_vst));
    assert_eq!(worker.effect_parameters(0).unwrap()[0].normalized, 0.375);
    assert_eq!(worker.pitch_config(), pitch);
    assert_eq!(worker.chain.as_ref().unwrap().pitch_latency, 2048);
    assert_eq!(worker.chain.as_ref().unwrap().compensation, 2048);
    let (_new_writer, new_reader) = channel(48000, 48000, 10, 1, health.clone()).unwrap();
    let new_app = crate::config::AppSource::new("added-during-native-chain.exe".into());
    worker.add_app(new_reader, Arc::new(AppControls::new(&new_app).unwrap()), &controls).unwrap();
    controls.publish_apps(worker.app_controls());
    assert_eq!(worker.app_count(), 2);
    assert!(Arc::ptr_eq(&worker.slots[0].plugin, &retained_vst));
    assert_eq!(worker.effect_parameters(0).unwrap()[0].normalized, 0.375);
    assert_eq!(worker.vocal_settings(), vocal);
    // A subsequent latency change must prepare PDC for the new source count.
    worker.set_pitch_config(PitchConfig::default()).unwrap();
    assert_eq!(worker.chain.as_ref().unwrap().compensation, 0);
    let removed_stop = Arc::new(AtomicBool::new(false));
    worker.remove_app(1, removed_stop.clone(), &controls).unwrap();
    assert!(removed_stop.load(Ordering::Relaxed));
    controls.publish_apps(worker.app_controls());
    worker.set_pitch_config(pitch).unwrap();
    assert_eq!(worker.chain.as_ref().unwrap().compensation, 2048);
    assert!(Arc::ptr_eq(&worker.slots[0].plugin, &retained_vst));
    assert_eq!(worker.effect_parameters(0).unwrap()[0].normalized, 0.375);
    worker.slots[0].latency = 71;
    worker.chain.as_mut().unwrap().latency = 71;
    worker.edit_chain(ChainEdit::Remove { index: 0 }).unwrap();
    assert_eq!(worker.chain.as_ref().unwrap().compensation, 2048);
    worker.set_pitch_config(PitchConfig::default()).unwrap();
    worker.edit_chain(ChainEdit::Add(spec)).unwrap();
    assert_eq!(worker.chain.as_ref().unwrap().compensation, 0);
    worker.slots[0].latency = 71;
    worker.chain.as_mut().unwrap().latency = 71;
    worker.edit_chain(ChainEdit::Remove { index: 0 }).unwrap();
    assert_eq!(worker.chain.as_ref().unwrap().compensation, 0);
    assert!(worker.snapshot().unwrap().effects.is_empty());
    assert!(!health.failed());
}

#[test]
#[ignore = "requires existing MIXLIVE_GAIN_VST3 fixture; no devices/windows"]
fn native_live_chain_snapshot_keeps_the_edited_slot_order_and_bypass() {
    let health = Arc::new(Health::default());
    let controls = Arc::new(LiveControls::new(0.0, [Some(0.0), None, None], false, 0, VocalConfig::default()).unwrap());
    let (writer, _reader) = channel(48000, 48000, 10, 1, health.clone()).unwrap();
    let capture = Capture::new(VocalChain::new(48000, VocalConfig::default()).unwrap(), 48000,
        vec![test_output(writer, vec![0], &health)], health.clone(), controls).unwrap();
    let (_input, mut worker) = spawn(capture, vec![], 48000, 100, health.clone(), test_feeds(false, vec![], &[0])).unwrap();
    for (index, value) in [0.23, 0.61].into_iter().enumerate() {
        let spec = EffectSpec { bypassed: index == 0, ..fixture("MIXLIVE_GAIN_VST3") };
        worker.edit_chain(ChainEdit::Add(spec)).unwrap();
        worker.set_effect_parameter(index, 0, value).unwrap();
    }
    worker.edit_chain(ChainEdit::Move { from: 1, to: 0 }).unwrap();
    assert_eq!(worker.effect_parameters(0).unwrap()[0].normalized, 0.61);
    assert_eq!(worker.effect_parameters(1).unwrap()[0].normalized, 0.23);
    // The upstream gain fixture does not serialize parameters. Its state blob and
    // reordered metadata still exercise this path; the existing state fixture below
    // independently verifies last-edit parameter persistence and restoration.
    let snapshot = worker.snapshot().unwrap();
    assert_eq!(snapshot.effects.len(), 2);
    assert!(!snapshot.effects[0].bypassed && snapshot.effects[1].bypassed);
    for effect in &snapshot.effects {
        assert!(effect.plugin.is_absolute());
        assert!(effect.class_id.is_some());
        assert!(effect.state.is_some());
    }
    assert!(!health.failed());
}

#[test]
#[ignore = "requires existing MIXLIVE_GAIN_VST3 and MIXLIVE_STATE_VST3 fixtures; no devices/windows"]
fn native_chain_processes_voice_once_and_keeps_aux_and_instances_independent() {
    let spec = fixture("MIXLIVE_GAIN_VST3");
    let mut plugins = Vec::new();
    for value in [0.5, 0.25] {
        let mut plugin = load_effect(&spec, 48000).unwrap();
        plugin.set_parameter(0, value).unwrap();
        plugins.push((plugin, Arc::new(AtomicBool::new(false))));
    }
    let health = Arc::new(Health::default());
    let controls = Arc::new(LiveControls::new(0.0, [Some(0.0), Some(0.0), Some(0.0)], true, 2, VocalConfig::default()).unwrap());
    controls.apply("route app1 send on".parse().unwrap()).unwrap();
    controls.apply("route app2 output on".parse().unwrap()).unwrap();
    controls.apply("route app1 broadcast on".parse().unwrap()).unwrap();
    controls.apply("route app2 broadcast on".parse().unwrap()).unwrap();
    let (writer, mut reader) = channel(48000, 48000, 10, 3, health.clone()).unwrap();
    controls.apply("route aux send on".parse().unwrap()).unwrap();
    let capture = Capture::new(VocalChain::new(48000, VocalConfig::default()).unwrap(), 48000,
        vec![test_output(writer, vec![0, 1, 2], &health)], health.clone(), controls.clone()).unwrap();
    let (mut first_app, first_reader) = channel(48000, 48000, 10, 1, health.clone()).unwrap();
    let (mut second_app, second_reader) = channel(48000, 48000, 10, 1, health.clone()).unwrap();
    let (mut input, mut worker) = spawn(capture, plugins, 48000, 100, health.clone(), test_feeds(true, vec![first_reader, second_reader], &[0, 1, 2])).unwrap();
    assert!(worker.description.contains("Serial chain: 2 effects"));
    // The existing native gain fixture reports zero latency; it must not acquire an artificial delay.
    assert!(worker.description.contains("Outgoing AUX/app send compensation: 0 samples"));
    assert!(worker.set_editor_open(0, true).unwrap_err().contains("no native editor"));
    assert!(!worker.editor_is_open(0));
    assert!(worker.set_editor_open(2, true).is_err());
    assert!(!health.failed());
    let parameters = worker.effect_parameters(1).unwrap();
    let gain = parameters.iter().find(|parameter| parameter.id == 0).unwrap();
    assert_eq!(gain.normalized, 0.25);
    assert!(!gain.read_only);
    assert!(!gain.display.is_empty());
    assert!(worker.effect_parameters(2).is_err());
    assert!(worker.set_effect_parameter(1, u32::MAX, 0.75).is_err());
    for value in [f64::NAN, f64::INFINITY, -0.1, 1.1] {
        assert!(worker.set_effect_parameter(1, 0, value).is_err());
    }
    assert_eq!(worker.effect_parameters(1).unwrap().iter().find(|parameter| parameter.id == 0).unwrap().normalized, 0.25);
    // A plugin's hidden flag excludes a parameter from both display and public edits.
    worker.slots[1].parameters.as_mut().unwrap()[0].info.flags |= PARAMETER_HIDDEN;
    assert!(worker.effect_parameters(1).unwrap().is_empty());
    assert!(worker.set_effect_parameter(1, 0, 0.75).is_err());
    worker.slots[1].parameters.as_mut().unwrap()[0].info.flags &= !PARAMETER_HIDDEN;
    // Manual editing is allowed even if the plugin does not permit recorded automation.
    worker.slots[1].parameters.as_mut().unwrap()[0].info.can_automate = false;
    for _ in 0..1536 {
        first_app.push([0.1, -0.05, 0.0, 0.0, 0.0, 0.0]);
        second_app.push([0.04, 0.02, 0.0, 0.0, 0.0, 0.0]);
    }
    for count in [1, 137, 256, 219, 923] {
        input.push(&vec![0.4; count], Some((TEST_AUX_TAG, &vec![[0.1, -0.2]; count])));
    }
    wait_for(&mut worker, &health, 1536);
    for _ in 0..512 { reader.next_frame([1.0; 3]); }
    for (actual, expected) in reader.next_frame([1.0; 3]).into_iter().zip([0.09, 0.07, 0.25, -0.20, 0.19, 0.02]) {
        assert!((actual - expected).abs() < 0.001, "{actual} != {expected}");
    }
    for _ in 0..4096 { reader.next_frame([1.0; 3]); }
    // Live trim reaches the same running worker. Editing the SECOND plugin
    // instance cannot alter the first or create another copy per output.
    controls.apply("vocal trim -6".parse().unwrap()).unwrap();
    let changed = worker.set_effect_parameter(1, 0, 0.75).unwrap();
    assert_eq!(changed.iter().find(|parameter| parameter.id == 0).unwrap().normalized, 0.75);
    assert!((worker.slots[0].plugin.lock().unwrap().get_parameter(0).unwrap() - 0.5).abs() < 1e-6);
    for _ in 0..1536 {
        first_app.push([0.1, -0.05, 0.0, 0.0, 0.0, 0.0]);
        second_app.push([0.04, 0.02, 0.0, 0.0, 0.0, 0.0]);
    }
    input.push(&[0.4; 1536], Some((TEST_AUX_TAG, &[[0.1, -0.2]; 1536])));
    wait_for(&mut worker, &health, 3072);
    for _ in 0..1024 { reader.next_frame([1.0; 3]); }
    let voice = 0.15 * 10.0_f32.powf(-6.0 / 20.0);
    for (actual, expected) in reader.next_frame([1.0; 3]).into_iter().zip([
        voice + 0.04, voice + 0.02, voice + 0.20, voice - 0.25, voice + 0.14, voice - 0.03,
    ]) {
        assert!((actual - expected).abs() < 0.001, "{actual} != {expected}");
    }
    worker.finish(None).unwrap();
    assert!(!health.failed());

    let health = Arc::new(Health::default());
    let controls = Arc::new(LiveControls::new(0.0, [Some(0.0), None, None], false, 0, VocalConfig::default()).unwrap());
    let (writer, _reader) = channel(48000, 48000, 30, 1, health.clone()).unwrap();
    let capture = Capture::new(VocalChain::new(48000, VocalConfig::default()).unwrap(), 48000,
        vec![test_output(writer, vec![0], &health)], health.clone(), controls).unwrap();
    let plugins = vec![(load_effect(&spec, 48000).unwrap(), Arc::new(AtomicBool::new(false))),
        (load_effect(&fixture("MIXLIVE_STATE_VST3"), 48000).unwrap(), Arc::new(AtomicBool::new(false)))];
    let error = spawn(capture, plugins, 48000, 30, health, test_feeds(false, vec![], &[0])).err().unwrap();
    assert!(error.contains("slot 2") && error.contains("stereo"));
}

#[test]
#[ignore = "requires existing MIXLIVE_GAIN_VST3 fixture; no devices/windows"]
fn native_reactivation_keeps_the_route_state_and_aligned_latency() {
    let mut plugin = load_effect(&fixture("MIXLIVE_GAIN_VST3"), 48000).unwrap();
    plugin.set_parameter(0, 0.5).unwrap();
    let health = Arc::new(Health::default());
    let controls = Arc::new(LiveControls::new(0.0, [Some(0.0), Some(0.0), None], true, 0, VocalConfig::default()).unwrap());
    controls.apply("route aux send on".parse().unwrap()).unwrap();
    let (writer, mut reader) = channel(48000, 48000, 100, 2, health.clone()).unwrap();
    let capture = Capture::new(VocalChain::new(48000, VocalConfig::default()).unwrap(), 48000,
        vec![test_output(writer, vec![0, 1], &health)], health.clone(), controls).unwrap();
    let (mut input, mut worker) = spawn(capture, vec![(plugin, Arc::new(AtomicBool::new(false)))], 48000, 30,
        health.clone(), test_feeds(true, vec![], &[0, 1])).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let feeding = stop.clone();
    let feeder = thread::spawn(move || {
        let start = Instant::now();
        let mut outputs = Vec::new();
        let mut packets = 0_u32;
        while !feeding.load(Ordering::Relaxed) {
            input.push(&[0.4; 480], Some((TEST_AUX_TAG, &[[0.1; 2]; 480])));
            for _ in 0..480 { outputs.push(reader.next_frame([1.0; 3])[0]); }
            packets += 1;
            thread::sleep((start + Duration::from_millis(10) * packets).saturating_duration_since(Instant::now()));
        }
        outputs
    });
    let settle = || thread::sleep(Duration::from_millis(150));
    settle();
    let instance = worker.slots[0].plugin.clone();
    // Announced change with the same report: the running processor and PDC stay.
    worker.reactivate_effect(0).unwrap();
    settle();
    assert_eq!(worker.chain.as_ref().unwrap().latency, 0);
    // The fixture always reports zero. An older cached report makes it a real change,
    // which replaces the processor and the PDC bank without reloading the plugin.
    worker.slots[0].latency = 480;
    worker.chain.as_mut().unwrap().latency = 480;
    worker.chain.as_mut().unwrap().compensation = 480;
    worker.reactivate_effect(0).unwrap();
    settle();
    let chain = worker.chain.as_ref().unwrap();
    assert_eq!((chain.latency, chain.compensation, worker.slots[0].latency), (0, 0, 0));
    assert!(worker.description.contains("total reported latency 0 samples"));
    assert!(Arc::ptr_eq(&worker.slots[0].plugin, &instance));
    assert_eq!(instance.lock().unwrap().get_parameter(0).unwrap(), 0.5);
    worker.poll().unwrap();
    assert!(!health.failed(), "{:?}", health.error());
    stop.store(true, Ordering::Relaxed);
    let outputs = feeder.join().unwrap();
    // The monitor carries the 0.2 wet voice only: faded twice, never the raw 0.4 microphone.
    assert!((outputs.last().unwrap() - 0.2).abs() < 0.002);
    let silent = |sample: f32| sample.abs() < 0.002;
    let first = outputs.iter().position(|&s| (s - 0.2).abs() < 0.002).unwrap();
    let gaps = outputs[first..].windows(2).filter(|pair| silent(pair[1]) && !silent(pair[0])).count();
    assert_eq!(gaps, 2);
    assert!(outputs.iter().all(|&sample| sample < 0.25));
}

#[test]
#[ignore = "requires existing MIXLIVE_GAIN_VST3 fixture; no devices/windows"]
fn native_control_calls_silence_only_the_voice_and_never_overflow_the_route() {
    let mut plugin = load_effect(&fixture("MIXLIVE_GAIN_VST3"), 48000).unwrap();
    plugin.set_parameter(0, 0.5).unwrap();
    let health = Arc::new(Health::default());
    let controls = Arc::new(LiveControls::new(0.0, [Some(0.0), None, None], true, 0, VocalConfig::default()).unwrap());
    controls.apply("route aux output on".parse().unwrap()).unwrap();
    let (writer, mut reader) = channel(48000, 48000, 100, 1, health.clone()).unwrap();
    let capture = Capture::new(VocalChain::new(48000, VocalConfig::default()).unwrap(), 48000,
        vec![test_output(writer, vec![0], &health)], health.clone(), controls).unwrap();
    // The product's default 30 ms queue, fed in 10 ms device-sized packets on a wall clock.
    let (mut input, mut worker) = spawn(capture, vec![(plugin, Arc::new(AtomicBool::new(false)))], 48000, 30,
        health.clone(), test_feeds(true, vec![], &[0])).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let feeding = stop.clone();
    let feeder = thread::spawn(move || {
        let start = Instant::now();
        let mut outputs = Vec::new();
        let mut packets = 0_u32;
        while !feeding.load(Ordering::Relaxed) {
            input.push(&[0.4; 480], Some((TEST_AUX_TAG, &[[0.1; 2]; 480])));
            for _ in 0..480 { outputs.push(reader.next_frame([1.0; 3])[0]); }
            packets += 1;
            thread::sleep((start + Duration::from_millis(10) * packets).saturating_duration_since(Instant::now()));
        }
        outputs
    });
    let settle = || thread::sleep(Duration::from_millis(250));
    settle();
    let shared = worker.slots[0].plugin.clone();
    // Announced: the worker confirms its fade, so a long native call is not a lock stall.
    let hold = HoldRequest::begin(worker.slots[0].hold.clone(), worker.voice_running());
    assert!(worker.slots[0].hold.silent.load(Ordering::Acquire));
    let guard = shared.lock().unwrap();
    settle();
    drop(guard);
    drop(hold);
    settle();
    assert_eq!(worker.voice_interruptions(), 0);
    // Unannounced: the bounded wait expires once; the same native instance then resumes.
    let before = health.captured_frames.load(Ordering::Acquire);
    let guard = shared.lock().unwrap();
    settle();
    assert!(health.captured_frames.load(Ordering::Acquire) > before + 7200);
    drop(guard);
    settle();
    assert_eq!(worker.voice_interruptions(), 1);
    assert!(!health.failed(), "{:?}", health.error());
    worker.poll().unwrap();
    stop.store(true, Ordering::Relaxed);
    let outputs = feeder.join().unwrap();
    // Gain 0.5 voice plus AUX, or AUX alone; the raw 0.4 microphone never appears.
    let near = |sample: f32, value: f32| (sample - value).abs() < 0.002;
    let runs = outputs.iter().fold(Vec::<(bool, usize)>::new(), |mut runs, &sample| {
        if near(sample, 0.3) || near(sample, 0.1) {
            let voice = near(sample, 0.3);
            match runs.last_mut() { Some((last, count)) if *last == voice => *count += 1, _ => runs.push((voice, 1)) }
        }
        runs
    });
    let long: Vec<_> = runs.into_iter().filter(|(_, count)| *count > 4800).map(|(voice, _)| voice).collect();
    assert_eq!(long, [true, false, true, false, true], "settled samples {:?}", outputs.iter().step_by(2400).collect::<Vec<_>>());
    // Raw microphone plus AUX would be 0.5. Leave room for resampler ringing at an abrupt stall.
    let (at, peak) = outputs.iter().copied().enumerate().max_by(|a, b| a.1.total_cmp(&b.1)).unwrap();
    assert!(peak < 0.4, "peak {peak} at {at}");
}

#[test]
#[ignore = "requires existing MIXLIVE_GAIN_VST3 fixture; no devices/windows"]
fn built_in_room_reaches_the_live_native_effect_as_stereo() {
    use mixlive_effects::ReverbConfig;
    let config = VocalConfig { reverb: ReverbConfig { mix: 0.5, decay_secs: 1.2, predelay_ms: 0.0 }, ..VocalConfig::default() };
    let prepare = || {
        let health = Arc::new(Health::default());
        let controls = Arc::new(LiveControls::new(0.0, [Some(0.0), None, None], false, 0, config).unwrap());
        let (writer, reader) = channel(48000, 48000, 30, 1, health.clone()).unwrap();
        let capture = Capture::new(VocalChain::new(48000, config).unwrap(), 48000,
            vec![test_output(writer, vec![0], &health)], health.clone(), controls).unwrap();
        (capture, reader, health)
    };
    let (capture, mut reader, health) = prepare();
    let mut plugin = load_effect(&fixture("MIXLIVE_GAIN_VST3"), 48000).unwrap();
    plugin.set_parameter(0, 0.5).unwrap();
    let (mut input, mut worker) = spawn(capture, vec![(plugin, Arc::new(AtomicBool::new(false)))], 48000, 100, health.clone(), test_feeds(false, vec![], &[0])).unwrap();
    let mut mic = vec![0.0; 4096];
    mic[0] = 0.5;
    for part in mic.chunks(137) { input.push(part, None); }
    wait_for(&mut worker, &health, mic.len() as u64);
    worker.finish(None).unwrap();

    let (mut reference, mut expected_reader, reference_health) = prepare();
    reference.push_with_effect(&mic, None, &[], &mut |left, right| {
        for sample in left.iter_mut().chain(right.iter_mut()) { *sample *= 0.5; }
        true
    });
    let mut saw_stereo = false;
    for _ in 0..3500 {
        let actual = reader.next_frame([1.0; 3]);
        let expected = expected_reader.next_frame([1.0; 3]);
        assert!((actual[0] - expected[0]).abs() < 1e-5 && (actual[1] - expected[1]).abs() < 1e-5);
        saw_stereo |= (actual[0] - actual[1]).abs() > 0.001;
    }
    assert!(saw_stereo && !health.failed() && !reference_health.failed());
}

#[test]
#[ignore = "requires existing MIXLIVE_GAIN_VST3 fixture; no devices/windows"]
fn native_serial_stages_preserve_distinct_stereo_and_partial_blocks() {
    let mut processors = Vec::new();
    for gain in [0.5, 0.25] {
        let mut plugin = load_effect(&fixture("MIXLIVE_GAIN_VST3"), 44100).unwrap();
        let buffers = BusAudioBuffers::new(&plugin.audio_bus_layout().unwrap(), CAPTURE_BLOCK, 44100.0);
        plugin.set_parameter(0, gain).unwrap();
        plugin.start_processing().unwrap();
        let latency = plugin.latency_samples();
        assert_eq!(latency, 0);
        processors.push(Processor::new(Arc::new(Mutex::new(plugin)), Arc::default(), buffers, Arc::new(AtomicBool::new(false)), 44100, latency));
    }
    for frames in [1, 137, 256, 219] {
        let mut left = vec![0.8; frames];
        let mut right = vec![-0.4; frames];
        assert!(process_chain(&mut processors, &mut left, &mut right));
        assert!(left.iter().all(|value| (value - 0.1).abs() < 1e-6));
        assert!(right.iter().all(|value| (value + 0.05).abs() < 1e-6));
    }
    // Bypass only slot 1; slot 2 keeps its wet gain and both instances keep running.
    processors[0].bypassed.store(true, Ordering::Relaxed);
    let mut left = [0.8; CAPTURE_BLOCK];
    let mut right = [-0.4; CAPTURE_BLOCK];
    assert!(process_chain(&mut processors, &mut left, &mut right));
    assert!((left[0] - 0.1).abs() < 0.002);
    assert!((left[255] - 0.2).abs() < 1e-6 && (right[255] + 0.1).abs() < 1e-6);
    processors[0].bypassed.store(false, Ordering::Relaxed);
    left.fill(0.8); right.fill(-0.4);
    assert!(process_chain(&mut processors, &mut left, &mut right));
    assert!((left[255] - 0.1).abs() < 1e-6 && (right[255] + 0.05).abs() < 1e-6);
    for processor in processors { processor.plugin.lock().unwrap().stop_processing().unwrap(); }
}

#[test]
#[ignore = "requires existing MIXLIVE_STATE_VST3 editor fixture; native windows, no devices"]
fn native_editors_reopen_on_the_same_slots_and_detach_independently() {
    let health = Arc::new(Health::default());
    let spec = fixture("MIXLIVE_STATE_VST3");
    // This instrumented synth is NOT a supported stereo vocal effect. Exercise only
    // the native editor/slot lifecycle, without constructing a live capture route.
    let slots = [0.23, 0.61].into_iter().map(|gain| {
        let mut plugin = load_effect(&spec, 48000).unwrap();
        let _ = plugin.take_restart_flags();
        plugin.start_processing().unwrap();
        plugin.set_parameter(0, gain).unwrap();
        Slot::new(plugin, Arc::new(AtomicBool::new(gain > 0.5)), 0)
    }).collect();
    let mut worker = PluginWorker { thread: None, stop: Arc::new(AtomicBool::new(false)), slots,
        stopped: false, health: health.clone(), chain: None, pitch_config: PitchConfig::default(), vocal_settings: VocalConfig::default().settings(), apps: vec![], aux_source: None, output_bindings: vec![], output_groups: vec![], description: String::new() };
    // Upstream's documented Editor Attached instrumentation (read-only parameter 1000).
    let attached = |worker: &PluginWorker, index: usize| {
        worker.slots[index].plugin.lock().unwrap().get_parameter(1000).unwrap()
    };
    let displayed = |worker: &mut PluginWorker, id| {
        worker.effect_parameters(0).unwrap().iter().find(|parameter| parameter.id == id).unwrap().normalized
    };
    assert_eq!(attached(&worker, 0), 0.0);
    assert_eq!(displayed(&mut worker, 1000), 0.0);
    // A processor-only report can differ from the controller. Refresh must preserve it,
    // without replaying it into the actual plugin or losing controller-only probe updates.
    update_parameter_feedback(&mut worker.slots[0].parameters, vec![(0, 0.42)]);
    assert_eq!(displayed(&mut worker, 0), 0.42);
    assert!((worker.slots[0].plugin.lock().unwrap().get_parameter(0).unwrap() - 0.23).abs() < 1e-6);
    worker.set_editor_open(0, true).unwrap();
    worker.set_editor_open(0, true).unwrap(); // idempotent; no replacement view
    worker.set_editor_open(1, true).unwrap();
    assert!(worker.editor_is_open(0) && worker.editor_is_open(1));
    for _ in 0..5 {
        assert!(mixlive_vst3::editor::pump_editor_messages());
        assert!(!worker.poll().unwrap());
    }
    assert_eq!(attached(&worker, 0), 1.0);
    assert_eq!(attached(&worker, 1), 1.0);
    assert_eq!(displayed(&mut worker, 1000), 1.0);
    assert_eq!(displayed(&mut worker, 0), 0.42);
    worker.set_editor_open(0, false).unwrap();
    assert!(!worker.editor_is_open(0) && worker.editor_is_open(1));
    assert_eq!(attached(&worker, 0), 0.0);
    assert_eq!(attached(&worker, 1), 1.0);
    assert_eq!(displayed(&mut worker, 1000), 0.0);
    worker.set_editor_open(0, true).unwrap();
    assert!(mixlive_vst3::editor::pump_editor_messages());
    worker.poll().unwrap();
    assert!(worker.editor_is_open(0));
    assert_eq!(attached(&worker, 0), 1.0);
    // A normal stop detaches both windows, then saves every slot.
    let instances: Vec<_> = worker.slots.iter().map(|slot| slot.plugin.clone()).collect();
    let snapshot = worker.snapshot().unwrap();
    assert_eq!(snapshot.effects.len(), 2);
    assert!(!snapshot.effects[0].bypassed && snapshot.effects[1].bypassed);
    for (instance, effect, expected) in instances.iter().zip(&snapshot.effects)
        .zip([0.23, 0.61]).map(|((instance, effect), expected)| (instance, effect, expected)) {
        assert_eq!(instance.lock().unwrap().get_parameter(1000).unwrap(), 0.0);
        let restored = load_effect(effect, 48000).unwrap();
        assert!((restored.get_parameter(0).unwrap() - expected).abs() < 1e-6);
    }
    assert!(!health.failed());
}

#[test]
#[ignore = "requires existing MIXLIVE_STATE_VST3 fixture; no devices/windows"]
fn native_finish_saves_all_slot_states_or_nothing_and_preserves_existing_files() {
    let directory = tempfile::tempdir().unwrap();
    let spec = fixture("MIXLIVE_STATE_VST3");
    for case in ["save", "scene-snapshot", "fault", "snapshot-fault", "discard", "exists", "partial-failure", "snapshot-partial"] {
        let health = Arc::new(Health::default());
        let mut slots = Vec::new();
        for gain in [0.23, 0.61] {
            let mut plugin = load_effect(&spec, 48000).unwrap();
            let _ = plugin.take_restart_flags();
            plugin.start_processing().unwrap();
            slots.push(Slot::new(plugin, Arc::new(AtomicBool::new(gain > 0.5)), 0));
        }
        let mut worker = PluginWorker { thread: None, stop: Arc::new(AtomicBool::new(false)), slots,
            stopped: false, health: health.clone(), chain: None, pitch_config: PitchConfig::default(), vocal_settings: VocalConfig::default().settings(), apps: vec![], aux_source: None, output_bindings: vec![], output_groups: vec![], description: String::new() };
        // A last generic-panel edit with no subsequent audio block must survive its snapshot.
        for (index, gain) in [0.23, 0.61].into_iter().enumerate() {
            let parameters = worker.set_effect_parameter(index, 0, gain).unwrap();
            assert!((parameters.iter().find(|parameter| parameter.id == 0).unwrap().normalized - gain).abs() < 1e-6);
            if case == "save" {
                assert!(parameters.iter().find(|parameter| parameter.id == 1000).unwrap().read_only);
                assert!(worker.set_effect_parameter(index, 1000, 1.0).unwrap_err().contains("read-only"));
                // The pinned fixture's three-way waveform uses native labels, not guessed units.
                let changed = worker.set_effect_parameter(index, 1, 0.74).unwrap();
                let waveform = changed.iter().find(|parameter| parameter.id == 1).unwrap();
                assert_eq!(waveform.step_count, 2);
                assert_eq!(waveform.normalized, 0.5);
                assert_eq!(waveform.display, "Saw");
            }
        }
        if matches!(case, "partial-failure" | "snapshot-partial") { worker.slots[1].plugin.lock().unwrap().stop_processing().unwrap(); }
        let path = directory.path().join(format!("{case}.json"));
        if case == "exists" { std::fs::write(&path, b"keep").unwrap(); }
        if matches!(case, "fault" | "snapshot-fault") { health.fail(Fault::Device); }
        match case {
            "discard" => { drop(worker); assert!(!path.exists()); },
            "fault" | "partial-failure" => { assert!(worker.finish(Some(&path)).is_err()); assert!(!path.exists()); },
            "snapshot-fault" | "snapshot-partial" => { assert!(worker.snapshot().is_err()); assert!(!path.exists()); },
            "exists" => { assert!(worker.finish(Some(&path)).is_err()); assert_eq!(std::fs::read(&path).unwrap(), b"keep"); },
            _ => {
                use clap::Parser;
                use crate::{config::{Cli, Command}, plugin::PluginArgs, scene::AudioScene};
                let restored = if case == "scene-snapshot" {
                    worker.snapshot().unwrap()
                } else {
                    worker.finish(Some(&path)).unwrap();
                    ChainFile::read(&path).unwrap()
                };
                assert_eq!(restored.effects.len(), 2);
                assert!(!restored.effects[0].bypassed && restored.effects[1].bypassed);
                // Reuse the real native snapshots through the same scene/launch path as the CLI.
                let Command::Check(route) = Cli::parse_from(["audio", "check", "--input", "fake-mic", "--output", "fake-phones"]).command
                    else { panic!("expected check") };
                let scene_path = directory.path().join(format!("{case}.mixlive-scene.json"));
                AudioScene::new(route, restored.effects).unwrap().save_new(&scene_path).unwrap();
                let scene = AudioScene::read(&scene_path).unwrap();
                let setup = PluginArgs::default().resolve_scene(scene.effects).unwrap();
                for (spec, expected) in setup.effects.iter().zip([0.23, 0.61]) {
                    assert!(spec.plugin.is_absolute());
                    let plugin = load_effect(spec, 48000).unwrap();
                    assert!((plugin.get_parameter(0).unwrap() - expected).abs() < 1e-6);
                    if case == "save" { assert_eq!(plugin.get_parameter(1).unwrap(), 0.5); }
                }
                let wrong_class = EffectSpec { plugin: fixture("MIXLIVE_GAIN_VST3").plugin, ..setup.effects[0].clone() };
                assert!(load_effect(&wrong_class, 48000).is_err());
            }
        }
    }
    // Complete chain and embedded scene snapshots plus the pre-existing user file remain.
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 4);
}

#[test]
fn dry_comparison_preserves_reported_latency_and_crossfades_across_variable_blocks() {
    const LATENCY: usize = 5;
    let mut dry = DryBlend::new(8000, LATENCY, false);
    // 40-frame ramp. Wet is a synthetic plugin reporting the same latency, with a 0.5 gain.
    let mut pos = 0;
    let mut transitioned = 0_u32;
    for (count, bypassed) in [(13, false), (7, true), (11, true), (22, true), (3, true), (17, false), (23, false)] {
        let left: Vec<_> = (pos..pos + count).map(|i| (i + 1) as f32 * 0.01).collect();
        let right: Vec<_> = left.iter().map(|x| -2.0 * x).collect();
        dry.prepare(&left, &right);
        let delayed: Vec<_> = (pos..pos + count).map(|i| if i < LATENCY { 0.0 } else { (i - LATENCY + 1) as f32 * 0.01 }).collect();
        let mut wet_l: Vec<_> = delayed.iter().map(|x| 0.5 * x).collect();
        let mut wet_r: Vec<_> = delayed.iter().map(|x| -*x).collect();
        dry.mix(&mut wet_l, &mut wet_r, bypassed);
        for i in 0..count {
            if bypassed { transitioned = (transitioned + 1).min(40); }
            else { transitioned = transitioned.saturating_sub(1); }
            let blend = transitioned as f32 / 40.0;
            let expected = delayed[i] * (0.5 + 0.5 * blend);
            assert!((wet_l[i] - expected).abs() < 1e-6);
            assert!((wet_r[i] + 2.0 * expected).abs() < 1e-6);
        }
        pos += count;
    }
    let mut bypassed = DryBlend::new(48000, LATENCY, true);
    let mut l = [1.0; 8];
    let mut r = [-0.5; 8];
    bypassed.prepare(&l, &r);
    l.fill(0.0); r.fill(0.0);
    bypassed.mix(&mut l, &mut r, true);
    assert_eq!(&l[..LATENCY], &[0.0; LATENCY]);
    assert_eq!(&l[LATENCY..], &[1.0; 3]);
    assert_eq!(&r[LATENCY..], &[-0.5; 3]);
}

#[test]
fn microphone_replacement_blends_levels_and_ignores_rejected_and_retired_faults() {
    let health = Arc::new(Health::default());
    let controls = Arc::new(LiveControls::new(0.0, [Some(0.0), None, None], false, 0, VocalConfig::default()).unwrap());
    let (writer, _output) = channel(48000, 48000, 100, 1, health.clone()).unwrap();
    let capture = Capture::new(VocalChain::new(48000, VocalConfig::default()).unwrap(), 48000,
        vec![test_output(writer, vec![0], &health)], health.clone(), controls.clone()).unwrap();
    let (mut first, mut worker) = spawn(capture, vec![], 48000, 100, health.clone(), test_feeds(false, vec![], &[0])).unwrap();
    first.push(&[0.5; 128], None);
    wait_for(&mut worker, &health, 128);

    let (mut broken, feed) = worker.prepare_microphone().unwrap();
    broken.push(&[f32::NAN], None);
    assert!(worker.set_microphone(feed).unwrap_err().contains("before attachment"));
    first.push(&[0.5; 128], None);
    wait_for(&mut worker, &health, 256);

    let (mut second, feed) = worker.prepare_microphone().unwrap();
    assert!(!feed.has_audio());
    second.push(&[-0.5; 128], None);
    assert!(feed.has_audio());
    worker.set_microphone(feed).unwrap();
    wait_for(&mut worker, &health, 384);
    first.push(&[f32::NAN], None); // the retired stream can no longer stop the route
    second.push(&[-0.5; 128], None);
    wait_for(&mut worker, &health, 512);
    second.push(&[f32::NAN], None);
    let deadline = Instant::now() + Duration::from_secs(3);
    while !health.failed() && Instant::now() < deadline { thread::sleep(Duration::from_millis(1)); }
    assert!(health.failed());
    assert!(worker.finish(None).is_err());

    let (mut old, mut current) = input_queue(8);
    old.push(&[0.5], None);
    current.pop().unwrap();
    let (mut new, feed) = input_queue(INPUT_SPLICE + 1);
    new.push(&[-0.5; INPUT_SPLICE + 1], None);
    let mut change = InputChange { feed, applied: false };
    change.apply(&mut current);
    assert!(change.applied);
    let mut previous = 0.5;
    for _ in 0..INPUT_SPLICE {
        let value = current.pop().unwrap().mic;
        assert!(value < previous && previous - value < 0.005);
        previous = value;
    }
    assert_eq!(current.pop().unwrap().mic, -0.5);
}

#[test]
fn worker_adds_and_removes_an_output_mix_with_its_routing() {
    let health = Arc::new(Health::default());
    let controls = Arc::new(LiveControls::new(0.0, [Some(0.0), None, None], true, 0, VocalConfig::default()).unwrap());
    let (writer, _output) = channel(48000, 48000, 100, 1, health.clone()).unwrap();
    let capture = Capture::new(VocalChain::new(48000, VocalConfig::default()).unwrap(), 48000,
        vec![test_output(writer, vec![0], &health)], health.clone(), controls.clone()).unwrap();
    let (mut input, mut worker) = spawn(capture, vec![], 48000, 100, health.clone(), test_feeds(true, vec![], &[0])).unwrap();
    worker.set_pitch_config(PitchConfig { strength: 0.7, ..PitchConfig::default() }).unwrap();
    let monitor = worker.output_bindings().to_vec();
    let mut both = monitor.clone();
    both.push(OutputBinding { mix: RouteMix::Send, output: "call".into(), channels: vec![1, 2] });
    let (writer, _call) = channel(48000, 48000, 100, 1, health.clone()).unwrap();
    let gate = Arc::new(AtomicBool::new(false));
    let call = CaptureOutput::new(writer, vec![1], Arc::new(Health::default()), gate.clone());
    worker.set_output_bindings(both.clone(), vec![None, Some(call)], vec![(0, 0)], &controls).unwrap();
    controls.publish_mixes([true, true, false]);
    assert!(gate.load(Ordering::Acquire));
    assert_eq!(worker.output_bindings(), both);
    input.push(&[0.1; 128], Some((TEST_AUX_TAG, &[[0.0; 2]; 128])));
    wait_for(&mut worker, &health, 128);
    worker.set_output_bindings(monitor.clone(), vec![None], vec![(0, 0)], &controls).unwrap();
    controls.publish_mixes([true, false, false]);
    assert!(!gate.load(Ordering::Acquire));
    assert_eq!(worker.output_bindings(), monitor);
    // Later edits still use a delay layout that matches the current topology.
    worker.set_pitch_config(PitchConfig::default()).unwrap();
    worker.finish(None).unwrap();
}

//! What the first screen remembers: which Scene each button uses and its few everyday values.
//! Scene files themselves are never rewritten. This file holds private local paths.

use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use mixlive_audio_windows::config::RouteOptions;
use serde::{Deserialize, Serialize};

const SCHEMA: u32 = 1;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Preset {
    #[default]
    Song,
    Speech,
}

impl Preset {
    pub const ALL: [Self; 2] = [Self::Song, Self::Speech];

    pub fn name(self) -> &'static str {
        match self {
            Self::Song => "노래",
            Self::Speech => "말하기",
        }
    }
}

/// The everyday values. They override only the same startup values of the preset's Scene.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HomeValues {
    pub send: bool,
    pub listen: bool,
    pub listen_db: f32,
}

impl HomeValues {
    pub fn from_route(route: &RouteOptions) -> Self {
        Self {
            send: route.mix.mic_send_enabled,
            listen: route.mix.mic_output_enabled,
            listen_db: route.monitor_gain_db,
        }
    }

    pub fn apply_to(self, route: &mut RouteOptions) {
        route.mix.mic_send_enabled = self.send;
        route.mix.mic_output_enabled = self.listen;
        route.monitor_gain_db = self.listen_db;
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Slot {
    pub scene: Option<PathBuf>,
    pub values: Option<HomeValues>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Presets {
    schema: u32,
    pub selected: Preset,
    song: Slot,
    speech: Slot,
}

impl Default for Presets {
    fn default() -> Self {
        Self { schema: SCHEMA, selected: Preset::default(), song: Slot::default(), speech: Slot::default() }
    }
}

impl Presets {
    /// Next to the user's own Scenes, so both stay visible and can be backed up together.
    pub fn default_path() -> Option<PathBuf> {
        std::env::home_dir().map(|home| home.join("Documents").join("MixLive").join("home.json"))
    }

    /// A missing file is a first run. An unreadable one is an error, never silently replaced.
    pub fn read(path: &Path) -> Result<Self, String> {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(error.to_string()),
        };
        let presets: Self = serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
        if presets.schema != SCHEMA { return Err("unsupported MixLive home schema".into()); }
        let valid = |slot: &Slot| slot.values.is_none_or(|values| (-96.0..=0.0).contains(&values.listen_db));
        if !valid(&presets.song) || !valid(&presets.speech) { return Err("listen_db must be in -96..=0".into()); }
        Ok(presets)
    }

    /// Replace the whole file at once; a failed write keeps the previous one.
    pub fn write(&self, path: &Path) -> Result<(), String> {
        let write = || -> std::io::Result<()> {
            if let Some(parent) = path.parent() { fs::create_dir_all(parent)?; }
            let staged = path.with_extension("json.new");
            fs::write(&staged, serde_json::to_vec_pretty(self)?)?;
            fs::rename(&staged, path)
        };
        write().map_err(|error| error.to_string())
    }

    pub fn slot(&self, preset: Preset) -> &Slot {
        match preset {
            Preset::Song => &self.song,
            Preset::Speech => &self.speech,
        }
    }

    pub fn current(&self) -> &Slot { self.slot(self.selected) }

    /// Record what the current button now uses. Returns whether anything changed.
    pub fn remember(&mut self, scene: &Path, values: HomeValues) -> bool {
        let next = Slot { scene: Some(scene.to_path_buf()), values: Some(values) };
        let slot = match self.selected {
            Preset::Song => &mut self.song,
            Preset::Speech => &mut self.speech,
        };
        if *slot == next { return false; }
        *slot = next;
        true
    }

    /// Select the button that already uses this Scene, if any.
    pub fn select_scene(&mut self, scene: &Path) {
        if let Some(preset) = Preset::ALL.into_iter().find(|&preset| self.slot(preset).scene.as_deref() == Some(scene)) {
            self.selected = preset;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use mixlive_audio_windows::config::{Cli, Command};

    #[test]
    fn everyday_values_round_trip_and_touch_only_their_own_route_settings() {
        let cli = Cli::try_parse_from(["mixlive-audio", "check", "--input", "absent-mic", "--output", "absent-output"]).unwrap();
        let Command::Check(original) = cli.command else { panic!("expected route") };
        let values = HomeValues { send: false, listen: false, listen_db: -20.0 };
        let mut route = original.clone();
        values.apply_to(&mut route);
        assert_eq!(HomeValues::from_route(&route), values);
        HomeValues::from_route(&original).apply_to(&mut route);
        assert_eq!(route, original);
    }

    #[test]
    fn each_button_keeps_its_own_scene_and_values_across_restarts() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("MixLive").join("home.json");
        let mut presets = Presets::read(&path).unwrap();
        assert_eq!(presets, Presets::default());
        let song = HomeValues { send: true, listen: false, listen_db: -12.0 };
        let speech = HomeValues { send: true, listen: true, listen_db: -30.0 };
        assert!(presets.remember(Path::new("song.json"), song));
        assert!(!presets.remember(Path::new("song.json"), song));
        presets.selected = Preset::Speech;
        assert!(presets.remember(Path::new("speech.json"), speech));
        presets.write(&path).unwrap();
        presets.write(&path).unwrap();
        let mut restored = Presets::read(&path).unwrap();
        assert_eq!(restored, presets);
        restored.select_scene(Path::new("unknown.json"));
        assert_eq!(restored.selected, Preset::Speech);
        restored.select_scene(Path::new("song.json"));
        assert_eq!(restored.current().values, Some(song));
    }

    #[test]
    fn a_damaged_file_is_reported_instead_of_becoming_a_first_run() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("home.json");
        for text in ["{", r#"{"schema":2,"selected":"song","song":{"scene":null,"values":null},"speech":{"scene":null,"values":null}}"#,
            r#"{"schema":1,"selected":"song","song":{"scene":null,"values":{"send":true,"listen":true,"listen_db":6.0}},"speech":{"scene":null,"values":null}}"#] {
            fs::write(&path, text).unwrap();
            assert!(Presets::read(&path).is_err(), "{text}");
        }
    }
}

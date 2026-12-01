//! User configuration (`looper.toml`). Every field has a default, so the file is optional
//! and may contain only what differs.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use engine::looper::{INPUTS, LooperConfig};
use engine::midi::{KNOBS, KnobTarget, MidiMap, PADS, PEDAL_BUTTONS};
use serde::Deserialize;

#[derive(Debug, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub transport: TransportConfig,
    pub jack: JackConfig,
    pub midi: MidiConfig,
    pub looper: LooperSection,
    pub paths: PathsConfig,
    pub gate: GateConfig,
}

/// Noise gates at startup, per input (IN1, IN2); adjustable in the GUI.
#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GateConfig {
    pub enabled: [bool; INPUTS],
    pub threshold_db: [f32; INPUTS],
}

impl Default for GateConfig {
    fn default() -> Self {
        GateConfig {
            enabled: [false; INPUTS],
            threshold_db: [engine::gate::DEFAULT_THRESHOLD_DB; INPUTS],
        }
    }
}

/// Where sessions and pad samples live. Empty: the defaults under ~/.local/share/looper.
/// `~/` is expanded.
#[derive(Debug, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct PathsConfig {
    pub sessions: String,
    pub samples: String,
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map_or_else(|| PathBuf::from("."), PathBuf::from)
}

fn expand(path: &str) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => home().join(rest),
        None => PathBuf::from(path),
    }
}

fn xdg(var: &str, fallback: &str) -> PathBuf {
    std::env::var_os(var)
        .filter(|v| !v.is_empty())
        .map_or_else(|| home().join(fallback), PathBuf::from)
        .join("looper")
}

pub fn data_dir() -> PathBuf {
    xdg("XDG_DATA_HOME", ".local/share")
}

pub fn config_dir() -> PathBuf {
    xdg("XDG_CONFIG_HOME", ".config")
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TransportConfig {
    pub bpm: f32,
    pub beats_per_bar: u32,
    pub metronome: bool,
}

impl Default for TransportConfig {
    fn default() -> Self {
        TransportConfig {
            bpm: 120.0,
            beats_per_bar: 4,
            metronome: true,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct JackConfig {
    pub client_name: String,
    pub auto_connect: bool,
    /// Case-insensitive substring of the playback ports to use (e.g. "UMC202HD").
    /// Empty: the first two physical playback ports.
    pub playback: String,
    /// Case-insensitive substring of the capture ports to record from (e.g. "UMC202HD").
    /// Empty: the first two physical capture ports.
    pub capture: String,
    /// Case-insensitive substrings of MIDI source ports to connect (e.g. ["LPD8", "Pedal"]).
    /// Empty: all physical MIDI sources.
    pub midi_inputs: Vec<String>,
}

impl Default for JackConfig {
    fn default() -> Self {
        JackConfig {
            client_name: "looper".into(),
            auto_connect: true,
            playback: String::new(),
            capture: String::new(),
            midi_inputs: Vec::new(),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LooperSection {
    pub max_loop_seconds: f32,
    pub late_start_ms: f32,
    pub hold_ms: f32,
    pub clear_hold_ms: f32,
    pub min_loop_ms: f32,
    /// Round-trip latency to compensate; default: as reported by JACK.
    pub latency_samples: Option<u32>,
}

impl Default for LooperSection {
    fn default() -> Self {
        let d = LooperConfig::default();
        LooperSection {
            max_loop_seconds: d.max_loop_seconds,
            late_start_ms: d.late_start_ms,
            hold_ms: d.hold_ms,
            clear_hold_ms: d.clear_hold_ms,
            min_loop_ms: d.min_loop_ms,
            latency_samples: None,
        }
    }
}

impl LooperSection {
    pub fn to_engine(&self) -> LooperConfig {
        LooperConfig {
            max_loop_seconds: self.max_loop_seconds,
            late_start_ms: self.late_start_ms,
            hold_ms: self.hold_ms,
            clear_hold_ms: self.clear_hold_ms,
            min_loop_ms: self.min_loop_ms,
        }
    }
}

/// MIDI mapping as written by a human: channels 1..=16.
#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MidiConfig {
    pub drum_channel: u8,
    pub pad_notes: [u8; PADS],
    pub knob_ccs: [u8; KNOBS],
    /// What knobs K1..K8 control: "track1".."track8", "master", "drums", "metronome",
    /// "loops" or "none".
    pub knobs: [String; KNOBS],
    /// LPD8 program 2: pads select tracks, knobs set track volumes.
    pub track_channel: u8,
    pub pedal_channel: u8,
    pub pedal_notes: [u8; PEDAL_BUTTONS],
}

impl Default for MidiConfig {
    fn default() -> Self {
        let m = MidiMap::default();
        MidiConfig {
            drum_channel: m.drum_channel + 1,
            pad_notes: m.pad_notes,
            knob_ccs: m.knob_ccs,
            knobs: std::array::from_fn(|k| format!("track{}", k + 1)),
            track_channel: m.track_channel + 1,
            pedal_channel: m.pedal_channel + 1,
            pedal_notes: m.pedal_notes,
        }
    }
}

impl MidiConfig {
    pub fn to_map(&self) -> Result<MidiMap> {
        for (name, ch) in [
            ("drum_channel", self.drum_channel),
            ("track_channel", self.track_channel),
            ("pedal_channel", self.pedal_channel),
        ] {
            if !(1..=16).contains(&ch) {
                bail!("midi.{name} must be 1..=16, got {ch}");
            }
        }
        let mut knobs = [KnobTarget::None; KNOBS];
        for (k, name) in self.knobs.iter().enumerate() {
            knobs[k] = KnobTarget::parse(name).with_context(|| {
                format!(
                    "midi.knobs[{k}] = {name:?}: dozwolone track1..track8, master, drums, \
                     metronome, loops, none"
                )
            })?;
        }
        Ok(MidiMap {
            drum_channel: self.drum_channel - 1,
            knobs,
            pad_notes: self.pad_notes,
            knob_ccs: self.knob_ccs,
            track_channel: self.track_channel - 1,
            pedal_channel: self.pedal_channel - 1,
            pedal_notes: self.pedal_notes,
        })
    }
}

impl Config {
    pub fn sessions_dir(&self) -> PathBuf {
        if self.paths.sessions.is_empty() {
            data_dir().join("sessions")
        } else {
            expand(&self.paths.sessions)
        }
    }

    pub fn samples_dir(&self) -> PathBuf {
        if self.paths.samples.is_empty() {
            data_dir().join("samples")
        } else {
            expand(&self.paths.samples)
        }
    }

    /// Loads `path` if given; otherwise `looper.toml` in the current directory if it exists.
    pub fn load(path: Option<&Path>) -> Result<Config> {
        let path = match path {
            Some(p) => p,
            None if Path::new("looper.toml").exists() => Path::new("looper.toml"),
            None => return Ok(Config::default()),
        };
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("cannot read {}", path.display()))?;
        toml::from_str(&text).with_context(|| format!("invalid config {}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knobs_default_to_track_volumes_and_can_be_changed() {
        let c: Config = toml::from_str("").unwrap();
        assert_eq!(
            c.midi.to_map().unwrap().knobs[7],
            KnobTarget::TrackVolume(7)
        );
        let c: Config = toml::from_str(
            "[midi]\nknobs = [\"master\", \"drums\", \"track1\", \"track2\", \"none\", \"none\", \"none\", \"loops\"]\n",
        )
        .unwrap();
        let m = c.midi.to_map().unwrap();
        assert_eq!(m.knobs[0], KnobTarget::Param(engine::Param::MasterVolume));
        assert_eq!(m.knobs[3], KnobTarget::TrackVolume(1));
        let bad: Config =
            toml::from_str("[midi]\nknobs = [\"x\", \"\", \"\", \"\", \"\", \"\", \"\", \"\"]\n")
                .unwrap();
        assert!(bad.midi.to_map().is_err());
    }

    #[test]
    fn partial_file_keeps_defaults() {
        let c: Config = toml::from_str("[midi]\npedal_notes = [64, 65]\n").unwrap();
        let m = c.midi.to_map().unwrap();
        assert_eq!(m.pedal_notes, [64, 65]);
        assert_eq!(m.pedal_channel, 15);
        assert_eq!(c.transport.bpm, 120.0);
    }

    #[test]
    fn example_config_parses() {
        let text = include_str!("../../../looper.example.toml");
        let c: Config = toml::from_str(text).unwrap();
        c.midi.to_map().unwrap();
    }
}

/// Latency measured by calibration, remembered per sample rate and buffer size
/// in `~/.config/looper/calibration.toml`.
#[derive(Debug, Deserialize, serde::Serialize, Default)]
struct CalibrationFile {
    #[serde(default)]
    entries: Vec<CalibrationEntry>,
}

#[derive(Debug, Deserialize, serde::Serialize)]
struct CalibrationEntry {
    sample_rate: u32,
    buffer_size: u32,
    latency: u32,
}

fn calibration_path() -> PathBuf {
    config_dir().join("calibration.toml")
}

fn read_calibrations() -> CalibrationFile {
    std::fs::read_to_string(calibration_path())
        .ok()
        .and_then(|t| toml::from_str(&t).ok())
        .unwrap_or_default()
}

pub fn saved_latency(sample_rate: u32, buffer_size: u32) -> Option<u32> {
    read_calibrations()
        .entries
        .iter()
        .find(|e| e.sample_rate == sample_rate && e.buffer_size == buffer_size)
        .map(|e| e.latency)
}

pub fn save_latency(sample_rate: u32, buffer_size: u32, latency: u32) -> Result<PathBuf> {
    let mut file = read_calibrations();
    file.entries
        .retain(|e| !(e.sample_rate == sample_rate && e.buffer_size == buffer_size));
    file.entries.push(CalibrationEntry {
        sample_rate,
        buffer_size,
        latency,
    });
    let path = calibration_path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&path, toml::to_string(&file)?)?;
    Ok(path)
}

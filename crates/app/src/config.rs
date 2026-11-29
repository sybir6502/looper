//! User configuration (`looper.toml`). Every field has a default, so the file is optional
//! and may contain only what differs.

use std::path::Path;

use anyhow::{Context, Result, bail};
use engine::looper::LooperConfig;
use engine::midi::{KNOBS, MidiMap, PADS, PEDAL_BUTTONS};
use serde::Deserialize;

#[derive(Debug, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub transport: TransportConfig,
    pub jack: JackConfig,
    pub midi: MidiConfig,
    pub looper: LooperSection,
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
            pedal_channel: m.pedal_channel + 1,
            pedal_notes: m.pedal_notes,
        }
    }
}

impl MidiConfig {
    pub fn to_map(&self) -> Result<MidiMap> {
        for (name, ch) in [
            ("drum_channel", self.drum_channel),
            ("pedal_channel", self.pedal_channel),
        ] {
            if !(1..=16).contains(&ch) {
                bail!("midi.{name} must be 1..=16, got {ch}");
            }
        }
        Ok(MidiMap {
            drum_channel: self.drum_channel - 1,
            pad_notes: self.pad_notes,
            knob_ccs: self.knob_ccs,
            pedal_channel: self.pedal_channel - 1,
            pedal_notes: self.pedal_notes,
            ..MidiMap::default()
        })
    }
}

impl Config {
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

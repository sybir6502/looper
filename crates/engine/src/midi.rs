//! MIDI parsing and mapping of controller messages to engine actions.
//!
//! Channels are stored 0-based (0..=15). User-facing config uses 1-based numbers.

use crate::Param;

pub const PADS: usize = 8;
pub const KNOBS: usize = 8;
pub const PEDAL_BUTTONS: usize = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MidiMessage {
    NoteOn {
        channel: u8,
        note: u8,
        velocity: u8,
    },
    NoteOff {
        channel: u8,
        note: u8,
    },
    ControlChange {
        channel: u8,
        controller: u8,
        value: u8,
    },
    Other,
}

impl MidiMessage {
    pub fn parse(bytes: &[u8]) -> Self {
        let [status, d1, d2, ..] = *bytes else {
            return MidiMessage::Other;
        };
        let channel = status & 0x0F;
        match status & 0xF0 {
            // Note On with velocity 0 is a Note Off by convention.
            0x90 if d2 == 0 => MidiMessage::NoteOff { channel, note: d1 },
            0x90 => MidiMessage::NoteOn {
                channel,
                note: d1,
                velocity: d2,
            },
            0x80 => MidiMessage::NoteOff { channel, note: d1 },
            0xB0 => MidiMessage::ControlChange {
                channel,
                controller: d1,
                value: d2,
            },
            _ => MidiMessage::Other,
        }
    }
}

/// What a MIDI message means for the engine.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    Pad {
        pad: usize,
        velocity: u8,
    },
    PedalDown(usize),
    PedalUp(usize),
    Param(Param, f32),
    /// Track layer (LPD8 program 2): knob = track volume, pad = select track.
    TrackVolume(usize, f32),
    SelectTrack(usize),
    /// Recognised but intentionally without effect (e.g. pad release).
    Ignored,
    Unmapped,
}

/// What a knob on the drum layer controls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KnobTarget {
    None,
    Param(Param),
    /// Volume of a looper track (0-based).
    TrackVolume(usize),
}

impl KnobTarget {
    /// Parses a config name: "master", "drums", "metronome", "loops", "track1".."track8"
    /// or "none".
    pub fn parse(name: &str) -> Option<KnobTarget> {
        let name = name.trim().to_lowercase();
        Some(match name.as_str() {
            "none" | "" => KnobTarget::None,
            "master" => KnobTarget::Param(Param::MasterVolume),
            "drums" => KnobTarget::Param(Param::DrumVolume),
            "metronome" => KnobTarget::Param(Param::MetronomeVolume),
            "loops" => KnobTarget::Param(Param::LoopVolume),
            _ => {
                let n: usize = name.strip_prefix("track")?.parse().ok()?;
                if !(1..=crate::looper::TRACKS).contains(&n) {
                    return None;
                }
                KnobTarget::TrackVolume(n - 1)
            }
        })
    }
}

/// Mapping of controller messages to actions. Immutable while the engine runs;
/// replaced as a whole when it changes.
#[derive(Clone, Debug)]
pub struct MidiMap {
    /// Channel of the drum layer (LPD8 program 1).
    pub drum_channel: u8,
    pub pad_notes: [u8; PADS],
    pub knob_ccs: [u8; KNOBS],
    /// What each knob controls on the drum layer.
    pub knobs: [KnobTarget; KNOBS],
    /// Channel of the track layer (LPD8 program 2); same pad notes and knob CCs.
    pub track_channel: u8,
    pub pedal_channel: u8,
    pub pedal_notes: [u8; PEDAL_BUTTONS],
}

impl Default for MidiMap {
    /// Defaults for AKAI LPD8 MK2 program 1 (channel 1, pads 36..=43, knobs CC 70..=77)
    /// and the home-made pedal (channel 16, notes 60 and 62).
    fn default() -> Self {
        // Knobs K1..K8 set the volumes of looper tracks 1..8.
        let knobs = std::array::from_fn(KnobTarget::TrackVolume);
        MidiMap {
            drum_channel: 0,
            pad_notes: [36, 37, 38, 39, 40, 41, 42, 43],
            knob_ccs: [70, 71, 72, 73, 74, 75, 76, 77],
            knobs,
            track_channel: 1,
            pedal_channel: 15,
            pedal_notes: [60, 62],
        }
    }
}

impl MidiMap {
    pub fn map(&self, msg: MidiMessage) -> Action {
        let pedal = |channel: u8, note: u8| {
            (channel == self.pedal_channel)
                .then(|| self.pedal_notes.iter().position(|&n| n == note))
                .flatten()
        };
        let pad = |channel: u8, note: u8| {
            (channel == self.drum_channel)
                .then(|| self.pad_notes.iter().position(|&n| n == note))
                .flatten()
        };
        let track_pad = |channel: u8, note: u8| {
            (channel == self.track_channel)
                .then(|| self.pad_notes.iter().position(|&n| n == note))
                .flatten()
        };
        match msg {
            MidiMessage::NoteOn {
                channel,
                note,
                velocity,
            } => {
                if let Some(b) = pedal(channel, note) {
                    Action::PedalDown(b)
                } else if let Some(pad) = pad(channel, note) {
                    Action::Pad { pad, velocity }
                } else if let Some(track) = track_pad(channel, note) {
                    Action::SelectTrack(track)
                } else {
                    Action::Unmapped
                }
            }
            MidiMessage::NoteOff { channel, note } => {
                if let Some(b) = pedal(channel, note) {
                    Action::PedalUp(b)
                } else if pad(channel, note).is_some() || track_pad(channel, note).is_some() {
                    // Pad releases are ignored for now (one-shot drums).
                    Action::Ignored
                } else {
                    Action::Unmapped
                }
            }
            MidiMessage::ControlChange {
                channel,
                controller,
                value,
            } if channel == self.drum_channel => self
                .knob_ccs
                .iter()
                .position(|&c| c == controller)
                .map_or(Action::Unmapped, |k| {
                    let v = value as f32 / 127.0;
                    match self.knobs[k] {
                        KnobTarget::None => Action::Ignored,
                        KnobTarget::Param(p) => Action::Param(p, v),
                        KnobTarget::TrackVolume(t) => Action::TrackVolume(t, v),
                    }
                }),
            MidiMessage::ControlChange {
                channel,
                controller,
                value,
            } if channel == self.track_channel => self
                .knob_ccs
                .iter()
                .position(|&c| c == controller)
                .map_or(Action::Unmapped, |k| {
                    Action::TrackVolume(k, value as f32 / 127.0)
                }),
            _ => Action::Unmapped,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_note_on_with_zero_velocity_as_note_off() {
        assert_eq!(
            MidiMessage::parse(&[0x9F, 60, 0]),
            MidiMessage::NoteOff {
                channel: 15,
                note: 60
            }
        );
    }

    #[test]
    fn maps_track_layer() {
        let m = MidiMap::default();
        assert_eq!(
            m.map(MidiMessage::parse(&[0x91, 38, 100])),
            Action::SelectTrack(2)
        );
        assert_eq!(
            m.map(MidiMessage::parse(&[0xB1, 77, 127])),
            Action::TrackVolume(7, 1.0)
        );
    }

    #[test]
    fn maps_pedal_and_pads() {
        let m = MidiMap::default();
        assert_eq!(
            m.map(MidiMessage::parse(&[0x9F, 60, 127])),
            Action::PedalDown(0)
        );
        assert_eq!(
            m.map(MidiMessage::parse(&[0x8F, 62, 0])),
            Action::PedalUp(1)
        );
        assert_eq!(
            m.map(MidiMessage::parse(&[0x90, 38, 100])),
            Action::Pad {
                pad: 2,
                velocity: 100
            }
        );
        // Same note on an unmapped channel is not a pad.
        assert_eq!(
            m.map(MidiMessage::parse(&[0x92, 38, 100])),
            Action::Unmapped
        );
        assert_eq!(
            m.map(MidiMessage::parse(&[0xB0, 71, 127])),
            Action::TrackVolume(1, 1.0)
        );
    }

    #[test]
    fn knob_targets_are_configurable() {
        let mut m = MidiMap::default();
        m.knobs[0] = KnobTarget::parse("Master").unwrap();
        m.knobs[1] = KnobTarget::parse("none").unwrap();
        assert_eq!(
            m.map(MidiMessage::parse(&[0xB0, 70, 0])),
            Action::Param(Param::MasterVolume, 0.0)
        );
        assert_eq!(m.map(MidiMessage::parse(&[0xB0, 71, 64])), Action::Ignored);
        assert_eq!(
            KnobTarget::parse("track8"),
            Some(KnobTarget::TrackVolume(7))
        );
        assert_eq!(KnobTarget::parse("track9"), None);
        assert_eq!(KnobTarget::parse("volume"), None);
    }
}

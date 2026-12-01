//! Control-side mirror of the engine state, kept up to date from events.

use std::time::Instant;

use engine::Event;
use engine::Param;
use engine::gate::GateSettings;
use engine::looper::{INPUTS, TRACKS, TrackInfo, TrackState};
use engine::padrec::PadRecState;
use engine::transport::BeatPos;

pub struct Mirror {
    pub playing: bool,
    pub bpm: f32,
    pub metronome: bool,
    pub beat: Option<(BeatPos, Instant)>,
    pub params: [f32; Param::ALL.len()],
    pub tracks: [TrackInfo; TRACKS],
    pub selected: usize,
    /// Loop length in samples and bars, once a loop exists.
    pub loop_info: Option<(u64, u32)>,
    /// Samples since the loop start while playing.
    pub loop_pos: Option<u64>,
    pub meters: [f32; INPUTS],
    pub gates: [GateSettings; INPUTS],
    pub gate_open: [bool; INPUTS],
    pub pad_record: Option<(usize, PadRecState)>,
    pub calibrating: bool,
}

impl Mirror {
    pub fn new(bpm: f32, metronome: bool) -> Self {
        Mirror {
            playing: false,
            bpm,
            metronome,
            beat: None,
            params: Param::ALL.map(Param::default_value),
            tracks: [TrackInfo {
                state: TrackState::Empty,
                layers: 0,
                muted: false,
                input: 0,
                volume: 1.0,
                length: 1,
            }; TRACKS],
            selected: 0,
            loop_info: None,
            loop_pos: None,
            meters: [0.0; INPUTS],
            gates: [GateSettings::default(); INPUTS],
            gate_open: [true; INPUTS],
            pad_record: None,
            calibrating: false,
        }
    }

    pub fn apply(&mut self, ev: &Event) {
        match *ev {
            Event::Playing(on) => {
                self.playing = on;
                if !on {
                    self.beat = None;
                }
            }
            Event::Bpm(bpm) => self.bpm = bpm,
            Event::Metronome(on) => self.metronome = on,
            Event::Beat(b) => self.beat = Some((b, Instant::now())),
            Event::Param(p, v) => {
                if let Some(i) = Param::ALL.iter().position(|&q| q == p) {
                    self.params[i] = v;
                }
            }
            Event::Track { track, info } if track < TRACKS => self.tracks[track] = info,
            Event::Selected(track) => self.selected = track,
            Event::Loop { len, bars, .. } | Event::LoopLoaded { len, bars, .. } => {
                self.loop_info = Some((len, bars))
            }
            Event::LoopReset => self.loop_info = None,
            Event::Gate { input, settings } if input < INPUTS => self.gates[input] = settings,
            Event::Meter {
                input,
                loop_pos,
                gate_open,
            } => {
                self.loop_pos = loop_pos;
                self.gate_open = gate_open;
                for (m, v) in self.meters.iter_mut().zip(input) {
                    *m = m.max(v);
                }
            }
            Event::PadRecord { pad, state } => {
                self.pad_record = (state != PadRecState::Idle).then_some((pad, state));
            }
            Event::CalibrationStarted => self.calibrating = true,
            Event::Calibration(_) => self.calibrating = false,
            _ => {}
        }
    }

    /// Position 0..1 within a track's own length (tracks may span several base loops).
    pub fn track_phase(&self, track: usize) -> Option<f32> {
        let (len, _) = self.loop_info?;
        let len = len * self.tracks.get(track)?.length.max(1) as u64;
        Some((self.loop_pos? % len) as f32 / len as f32)
    }

    /// Meters fall back smoothly; call once per UI frame.
    pub fn decay_meters(&mut self) {
        for m in &mut self.meters {
            *m *= 0.85;
        }
    }
}

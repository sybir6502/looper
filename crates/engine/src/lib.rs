//! Real-time audio engine of the looper.
//!
//! The engine knows nothing about JACK or the UI. The host calls [`Engine::process`]
//! once per audio block; everything else talks to it through lock-free queues held by
//! [`Controller`]: [`Command`]s go in, [`Event`]s come out.
//!
//! Rules for code reachable from `process`: no allocation, no locks, no I/O, no panics
//! on bad input. Anything that needs memory is prepared outside and handed over.

pub mod drums;
pub mod kit;
pub mod midi;
pub mod transport;

use drums::DrumMachine;
use kit::Kit;
use midi::{Action, MidiMap, MidiMessage};
use rtrb::{Consumer, Producer, RingBuffer};
use transport::{BeatPos, Metronome, Transport};

const QUEUE_CAPACITY: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Param {
    MasterVolume,
    DrumVolume,
    MetronomeVolume,
}

impl Param {
    pub const ALL: [Param; 3] = [
        Param::MasterVolume,
        Param::DrumVolume,
        Param::MetronomeVolume,
    ];

    /// Knob position (0..=1) at startup.
    pub fn default_value(self) -> f32 {
        match self {
            Param::MasterVolume | Param::DrumVolume => 0.9,
            Param::MetronomeVolume => 0.6,
        }
    }
}

/// Requests from the control side to the engine.
#[derive(Debug)]
pub enum Command {
    Play,
    Stop,
    SetBpm(f32),
    SetMetronome(bool),
    /// Normalised value 0.0..=1.0, as from a knob.
    SetParam(Param, f32),
    TriggerPad {
        pad: usize,
        velocity: u8,
    },
    /// Virtual pedal (GUI, keyboard); behaves like the MIDI pedal.
    Pedal {
        button: usize,
        pressed: bool,
    },
}

/// Notifications from the engine. `clock` is the engine's running sample counter,
/// independent of the transport; it lets the control side time gestures precisely.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    Playing(bool),
    Bpm(f32),
    Beat(BeatPos),
    Pad {
        pad: usize,
        velocity: u8,
    },
    Pedal {
        button: usize,
        pressed: bool,
        clock: u64,
    },
    Param(Param, f32),
    /// A MIDI message no mapping knows about; shown so controllers are easy to set up.
    UnmappedMidi {
        bytes: [u8; 3],
        len: u8,
    },
}

pub struct EngineConfig {
    pub sample_rate: u32,
    pub bpm: f32,
    pub beats_per_bar: u32,
    pub midi_map: MidiMap,
}

/// Control-side handle: send commands, receive events.
pub struct Controller {
    commands: Producer<Command>,
    events: Consumer<Event>,
}

impl Controller {
    /// Returns the command back if the queue is full.
    pub fn send(&mut self, cmd: Command) -> Result<(), Command> {
        self.commands
            .push(cmd)
            .map_err(|rtrb::PushError::Full(c)| c)
    }

    pub fn poll(&mut self) -> Option<Event> {
        self.events.pop().ok()
    }
}

/// Parameter with one-pole smoothing to avoid zipper noise when knobs move.
struct Smoothed {
    current: f32,
    target: f32,
    coeff: f32,
}

impl Smoothed {
    fn new(value: f32, sample_rate: u32) -> Self {
        // ~10 ms time constant.
        let coeff = 1.0 - (-1.0 / (0.01 * sample_rate as f32)).exp();
        Smoothed {
            current: value,
            target: value,
            coeff,
        }
    }
    #[inline]
    fn next(&mut self) -> f32 {
        self.current += (self.target - self.current) * self.coeff;
        self.current
    }
}

/// Knob position (0..1) to linear gain with a rough audio taper.
fn knob_to_gain(v: f32) -> f32 {
    let v = v.clamp(0.0, 1.0);
    v * v
}

pub struct Engine {
    transport: Transport,
    metronome: Metronome,
    drums: DrumMachine,
    midi_map: MidiMap,
    master: Smoothed,
    drum_gain: Smoothed,
    metro_gain: Smoothed,
    clock: u64,
    commands: Consumer<Command>,
    events: Producer<Event>,
}

impl Engine {
    /// Builds the engine and its control handle. Call outside the audio thread:
    /// this is where all memory is allocated.
    pub fn new(cfg: EngineConfig) -> (Engine, Controller) {
        let (cmd_tx, cmd_rx) = RingBuffer::new(QUEUE_CAPACITY);
        let (ev_tx, ev_rx) = RingBuffer::new(QUEUE_CAPACITY);
        let sr = cfg.sample_rate;
        let engine = Engine {
            transport: Transport::new(sr, cfg.bpm, cfg.beats_per_bar),
            metronome: Metronome::new(sr),
            drums: DrumMachine::new(Kit::synthesized(sr), sr),
            midi_map: cfg.midi_map,
            master: Smoothed::new(knob_to_gain(Param::MasterVolume.default_value()), sr),
            drum_gain: Smoothed::new(knob_to_gain(Param::DrumVolume.default_value()), sr),
            metro_gain: Smoothed::new(knob_to_gain(Param::MetronomeVolume.default_value()), sr),
            clock: 0,
            commands: cmd_rx,
            events: ev_tx,
        };
        (
            engine,
            Controller {
                commands: cmd_tx,
                events: ev_rx,
            },
        )
    }

    pub fn pad_names(&self) -> [&'static str; midi::PADS] {
        self.drums.kit().names
    }

    /// Renders one block. `midi` yields `(frame_offset, bytes)` sorted by offset;
    /// offsets beyond the block are clamped to its end. Output slices must have equal length.
    pub fn process<'m>(
        &mut self,
        midi: impl Iterator<Item = (u32, &'m [u8])>,
        out_l: &mut [f32],
        out_r: &mut [f32],
    ) {
        while let Ok(cmd) = self.commands.pop() {
            self.handle_command(cmd);
        }

        let n = out_l.len().min(out_r.len());
        let mut cursor = 0;
        // Render up to each MIDI event, then apply it: sample-accurate triggering.
        for (frame, bytes) in midi {
            let frame = (frame as usize).clamp(cursor, n);
            self.render(&mut out_l[cursor..frame], &mut out_r[cursor..frame]);
            cursor = frame;
            self.handle_midi(bytes);
        }
        self.render(&mut out_l[cursor..n], &mut out_r[cursor..n]);
    }

    fn render(&mut self, out_l: &mut [f32], out_r: &mut [f32]) {
        for (l, r) in out_l.iter_mut().zip(out_r.iter_mut()) {
            if let Some(beat) = self.transport.tick() {
                self.metronome.click(beat.beat == 0);
                self.emit(Event::Beat(beat));
            }
            let s = self.drums.next_sample() * self.drum_gain.next()
                + self.metronome.next_sample() * self.metro_gain.next();
            let s = s * self.master.next();
            *l = s;
            *r = s;
            self.clock += 1;
        }
    }

    fn handle_command(&mut self, cmd: Command) {
        match cmd {
            Command::Play => {
                self.transport.play();
                self.emit(Event::Playing(true));
            }
            Command::Stop => {
                self.transport.stop();
                self.emit(Event::Playing(false));
            }
            Command::SetBpm(bpm) => {
                self.transport.set_bpm(bpm);
                self.emit(Event::Bpm(self.transport.bpm()));
            }
            Command::SetMetronome(on) => self.metronome.enabled = on,
            Command::SetParam(p, v) => self.set_param(p, v),
            Command::TriggerPad { pad, velocity } => self.trigger_pad(pad, velocity),
            Command::Pedal { button, pressed } if button < midi::PEDAL_BUTTONS => {
                self.emit(Event::Pedal {
                    button,
                    pressed,
                    clock: self.clock,
                })
            }
            Command::Pedal { .. } => {}
        }
    }

    fn handle_midi(&mut self, bytes: &[u8]) {
        match self.midi_map.map(MidiMessage::parse(bytes)) {
            Action::Pad { pad, velocity } => self.trigger_pad(pad, velocity),
            Action::PedalDown(button) => self.emit(Event::Pedal {
                button,
                pressed: true,
                clock: self.clock,
            }),
            Action::PedalUp(button) => self.emit(Event::Pedal {
                button,
                pressed: false,
                clock: self.clock,
            }),
            Action::Param(p, v) => self.set_param(p, v),
            Action::Ignored => {}
            Action::Unmapped => {
                let mut b = [0u8; 3];
                let len = bytes.len().min(3);
                b[..len].copy_from_slice(&bytes[..len]);
                self.emit(Event::UnmappedMidi {
                    bytes: b,
                    len: len as u8,
                });
            }
        }
    }

    fn trigger_pad(&mut self, pad: usize, velocity: u8) {
        if pad < midi::PADS && velocity > 0 {
            self.drums.trigger(pad, velocity);
            self.emit(Event::Pad { pad, velocity });
        }
    }

    fn set_param(&mut self, p: Param, v: f32) {
        let gain = knob_to_gain(v);
        match p {
            Param::MasterVolume => self.master.target = gain,
            Param::DrumVolume => self.drum_gain.target = gain,
            Param::MetronomeVolume => self.metro_gain.target = gain,
        }
        self.emit(Event::Param(p, v));
    }

    /// Events are best-effort: if the control side stops reading, they are dropped
    /// rather than blocking the audio thread.
    fn emit(&mut self, ev: Event) {
        let _ = self.events.push(ev);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn engine() -> (Engine, Controller) {
        Engine::new(EngineConfig {
            sample_rate: 48_000,
            bpm: 120.0,
            beats_per_bar: 4,
            midi_map: MidiMap::default(),
        })
    }

    fn first_nonzero(buf: &[f32]) -> Option<usize> {
        buf.iter().position(|s| s.abs() > 1e-6)
    }

    #[test]
    fn pad_hit_is_sample_accurate_within_block() {
        let (mut e, _c) = engine();
        let (mut l, mut r) = (vec![0.0; 256], vec![0.0; 256]);
        let hit = [0x90u8, 36, 127]; // kick on channel 1
        e.process([(100u32, &hit[..])].into_iter(), &mut l, &mut r);
        // Kick starts at phase 0 of a sine, so the first audible sample is right after.
        let first = first_nonzero(&l).unwrap();
        assert!((100..=101).contains(&first), "first sample at {first}");
        assert_eq!(l, r);
    }

    #[test]
    fn pedal_reports_exact_clock() {
        let (mut e, mut c) = engine();
        let (mut l, mut r) = (vec![0.0; 128], vec![0.0; 128]);
        e.process(std::iter::empty(), &mut l, &mut r);
        let down = [0x9Fu8, 60, 127];
        e.process([(37u32, &down[..])].into_iter(), &mut l, &mut r);
        assert_eq!(
            c.poll(),
            Some(Event::Pedal {
                button: 0,
                pressed: true,
                clock: 128 + 37
            })
        );
    }

    #[test]
    fn metronome_clicks_on_beats_after_play() {
        let (mut e, mut c) = engine();
        c.send(Command::Play).unwrap();
        let mut beats = Vec::new();
        let (mut l, mut r) = (vec![0.0; 512], vec![0.0; 512]);
        for _ in 0..(48_000 * 2 / 512 + 1) {
            e.process(std::iter::empty(), &mut l, &mut r);
            while let Some(ev) = c.poll() {
                if let Event::Beat(b) = ev {
                    beats.push(b);
                }
            }
        }
        // 2 seconds at 120 BPM: beats at 0, 0.5, 1.0, 1.5 and 2.0 s (last block runs past 2 s).
        assert_eq!(beats.len(), 5);
        assert_eq!(beats[0], BeatPos { bar: 0, beat: 0 });
        assert_eq!(beats[4], BeatPos { bar: 1, beat: 0 });
    }

    #[test]
    fn virtual_pad_and_pedal_emit_events() {
        let (mut e, mut c) = engine();
        c.send(Command::TriggerPad {
            pad: 1,
            velocity: 90,
        })
        .unwrap();
        c.send(Command::Pedal {
            button: 0,
            pressed: true,
        })
        .unwrap();
        c.send(Command::Pedal {
            button: 9,
            pressed: true,
        })
        .unwrap(); // out of range: ignored
        let (mut l, mut r) = (vec![0.0; 64], vec![0.0; 64]);
        e.process(std::iter::empty(), &mut l, &mut r);
        assert_eq!(
            c.poll(),
            Some(Event::Pad {
                pad: 1,
                velocity: 90
            })
        );
        assert_eq!(
            c.poll(),
            Some(Event::Pedal {
                button: 0,
                pressed: true,
                clock: 0
            })
        );
        assert_eq!(c.poll(), None);
        assert!(first_nonzero(&l).is_some());
    }

    #[test]
    fn closed_hihat_chokes_open_hihat() {
        let (mut e, mut c) = engine();
        c.send(Command::TriggerPad {
            pad: 3,
            velocity: 127,
        })
        .unwrap();
        let (mut l, mut r) = (vec![0.0; 64], vec![0.0; 64]);
        e.process(std::iter::empty(), &mut l, &mut r);
        assert_eq!(e.drums.active_voices(), 1);
        c.send(Command::TriggerPad {
            pad: 2,
            velocity: 127,
        })
        .unwrap();
        // Choke fade is ~5 ms (240 samples); after 512 samples only the closed hat plays.
        let (mut l, mut r) = (vec![0.0; 512], vec![0.0; 512]);
        e.process(std::iter::empty(), &mut l, &mut r);
        assert_eq!(e.drums.active_voices(), 1);
    }
}

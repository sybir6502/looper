//! Real-time audio engine of the looper.
//!
//! The engine knows nothing about JACK or the UI. The host calls [`Engine::process`]
//! once per audio block; everything else talks to it through lock-free queues held by
//! [`Controller`]: [`Command`]s go in, [`Event`]s come out.
//!
//! Rules for code reachable from `process`: no allocation, no deallocation, no locks,
//! no I/O, no panics on bad input. Anything that needs memory is prepared outside and
//! handed over; anything to be freed goes back through the garbage queue.

pub mod calibration;
pub mod drums;
pub mod gate;
pub mod kit;
pub mod looper;
pub mod midi;
pub mod padrec;
pub mod transport;

use calibration::{CalibrationResult, Calibrator};
use drums::DrumMachine;
use gate::{Gate, GateSettings};
use kit::Kit;
use looper::{
    ExportJob, INPUTS, Looper, LooperConfig, PAD_SOURCE, POOL_TARGET, Request, SOURCES,
    SessionData, TrackAction, TrackInfo,
};
use midi::{Action, MidiMap, MidiMessage};
use padrec::{PadRecState, PadRecorder};
use rtrb::{Consumer, Producer, RingBuffer};
use transport::{BeatPos, Metronome, Transport};

#[cfg(test)]
#[global_allocator]
static ALLOC: assert_no_alloc::AllocDisabler = assert_no_alloc::AllocDisabler;

const QUEUE_CAPACITY: usize = 1024;
const GARBAGE_CAPACITY: usize = 256;
/// Samples of loop audio copied per block when exporting a session.
const EXPORT_CHUNK: usize = 32_768;

/// Owned data the engine hands back to the control side.
pub enum Returned {
    /// No longer needed: free it.
    Buffer(Box<[f32]>),
    /// A finished session export.
    Export(Box<ExportJob>),
    /// The emptied session after loading: free it.
    Session(Box<SessionData>),
    /// A raw pad recording; `len` samples are valid.
    PadRecording {
        pad: usize,
        data: Box<[f32]>,
        len: usize,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Param {
    MasterVolume,
    DrumVolume,
    MetronomeVolume,
    LoopVolume,
}

impl Param {
    pub const ALL: [Param; 4] = [
        Param::MasterVolume,
        Param::DrumVolume,
        Param::MetronomeVolume,
        Param::LoopVolume,
    ];

    /// Knob position (0..=1) at startup.
    pub fn default_value(self) -> f32 {
        match self {
            Param::MasterVolume | Param::DrumVolume => 0.9,
            Param::MetronomeVolume => 0.6,
            Param::LoopVolume => 1.0,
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
    Track {
        track: usize,
        action: TrackAction,
    },
    SelectTrack(usize),
    ClearAll,
    /// Round-trip latency to compensate when recording, in samples.
    SetLatency(u32),
    /// A zeroed buffer for the looper's pool (sent by [`Controller`] automatically).
    ProvideBuffer(Box<[f32]>),
    /// Measure the round-trip latency (needs a cable from an output to an input).
    Calibrate,
    /// Copy all loop layers listed in the job; it comes back via [`Controller::take_export`].
    Export(Box<ExportJob>),
    LoadSession(Box<SessionData>),
    /// New sample data for a pad (mono, engine sample rate).
    SetPadSample {
        pad: usize,
        data: Box<[f32]>,
    },
    /// Arm recording a pad from an input (starts on sound); `None` stops/cancels.
    RecordPad(Option<(usize, u8)>),
    /// A fresh buffer for the pad recorder (sent by [`Controller`] automatically).
    ProvidePadBuffer(Box<[f32]>),
    SetGate {
        input: usize,
        settings: GateSettings,
    },
    /// Reinterpret the base loop as this many bars (changes tempo, not audio).
    SetLoopBars(u32),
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
    Track {
        track: usize,
        info: TrackInfo,
    },
    Selected(usize),
    /// The first loop was closed: its length defines the tempo.
    Loop {
        len: u64,
        bars: u32,
        bpm: f32,
    },
    /// A loop installed from a saved session.
    LoopLoaded {
        len: u64,
        bars: u32,
        bpm: f32,
    },
    /// All tracks cleared; the next recording defines a new loop.
    LoopReset,
    /// The looper took a buffer from its pool (the controller sends a replacement).
    BufferUsed {
        len: u64,
    },
    /// The looper wants `count` spare buffers of `len` samples (a longer track length).
    NeedBuffers {
        len: u64,
        count: usize,
    },
    Gate {
        input: usize,
        settings: GateSettings,
    },
    /// Input peaks since the last meter event and loop position 0..1 (-1: no loop).
    Meter {
        input: [f32; INPUTS],
        /// Samples since the loop start while playing (per-track phase = pos mod length).
        loop_pos: Option<u64>,
        /// Noise gates letting sound through right now.
        gate_open: [bool; INPUTS],
    },
    Warning(&'static str),
    Metronome(bool),
    CalibrationStarted,
    Calibration(CalibrationResult),
    PadRecord {
        pad: usize,
        state: PadRecState,
    },
    /// An export or load request could not be served.
    SessionBusy,
}

pub struct EngineConfig {
    pub sample_rate: u32,
    pub bpm: f32,
    pub beats_per_bar: u32,
    pub midi_map: MidiMap,
    pub looper: LooperConfig,
}

/// Control-side handle: send commands, receive events. Also keeps the looper supplied
/// with recording buffers and frees the ones it returns, so call [`Controller::poll`]
/// regularly (every few ms).
pub struct Controller {
    commands: Producer<Command>,
    events: Consumer<Event>,
    returned: Consumer<Returned>,
    loop_len: Option<usize>,
    export: Option<Box<ExportJob>>,
    pad_recordings: Vec<(usize, Vec<f32>)>,
}

impl Controller {
    /// Returns the command back if the queue is full.
    pub fn send(&mut self, cmd: Command) -> Result<(), Command> {
        self.commands
            .push(cmd)
            .map_err(|rtrb::PushError::Full(c)| c)
    }

    /// A finished session export, if one arrived.
    pub fn take_export(&mut self) -> Option<Box<ExportJob>> {
        self.export.take()
    }

    /// Finished pad recordings (pad, raw samples), oldest first.
    pub fn take_pad_recordings(&mut self) -> Vec<(usize, Vec<f32>)> {
        std::mem::take(&mut self.pad_recordings)
    }

    pub fn poll(&mut self) -> Option<Event> {
        // Data handed back by the engine is used or freed here, off the audio thread.
        while let Ok(item) = self.returned.pop() {
            match item {
                Returned::Buffer(_) | Returned::Session(_) => {}
                Returned::Export(job) => self.export = Some(job),
                Returned::PadRecording { pad, data, len } => {
                    self.pad_recordings
                        .push((pad, data[..len.min(data.len())].to_vec()));
                    // Reuse the buffer for the next recording.
                    let _ = self.send(Command::ProvidePadBuffer(data));
                }
            }
        }
        let ev = self.events.pop().ok()?;
        match ev {
            // Also sent when only the bar count changes: refill only for a new length.
            Event::Loop { len, .. } if self.loop_len != Some(len as usize) => {
                self.loop_len = Some(len as usize);
                for _ in 0..POOL_TARGET {
                    self.provide_buffer(len as usize);
                }
            }
            Event::LoopLoaded { len, .. } => {
                self.loop_len = Some(len as usize);
                for _ in 0..POOL_TARGET {
                    self.provide_buffer(len as usize);
                }
            }
            Event::BufferUsed { len } => self.provide_buffer(len as usize),
            Event::NeedBuffers { len, count } => {
                for _ in 0..count {
                    self.provide_buffer(len as usize);
                }
            }
            Event::LoopReset => self.loop_len = None,
            _ => {}
        }
        Some(ev)
    }

    fn provide_buffer(&mut self, len: usize) {
        if len > 0 {
            let _ = self.send(Command::ProvideBuffer(vec![0.0; len].into_boxed_slice()));
        }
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
    looper: Looper,
    calibrator: Calibrator,
    gates: [Gate; INPUTS],
    pad_recorder: PadRecorder,
    export: Option<Box<ExportJob>>,
    midi_map: MidiMap,
    gains: [Smoothed; Param::ALL.len()],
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
        let (garbage_tx, garbage_rx) = RingBuffer::new(GARBAGE_CAPACITY);
        let sr = cfg.sample_rate;
        let engine = Engine {
            transport: Transport::new(sr, cfg.bpm, cfg.beats_per_bar),
            metronome: Metronome::new(sr),
            drums: DrumMachine::new(Kit::synthesized(sr), sr),
            looper: Looper::new(sr, &cfg.looper, garbage_tx),
            calibrator: Calibrator::new(sr),
            gates: std::array::from_fn(|_| Gate::new(sr)),
            pad_recorder: PadRecorder::new(sr),
            export: None,
            midi_map: cfg.midi_map,
            gains: Param::ALL.map(|p| Smoothed::new(knob_to_gain(p.default_value()), sr)),
            clock: 0,
            commands: cmd_rx,
            events: ev_tx,
        };
        let controller = Controller {
            commands: cmd_tx,
            events: ev_rx,
            returned: garbage_rx,
            loop_len: None,
            export: None,
            pad_recordings: Vec::new(),
        };
        (engine, controller)
    }

    pub fn pad_names(&self) -> [&'static str; midi::PADS] {
        self.drums.kit().names
    }

    /// Renders one block. `midi` yields `(frame_offset, bytes)` sorted by offset;
    /// offsets beyond the block are clamped to its end. All slices should have the same
    /// length; missing input samples are treated as silence.
    pub fn process<'m>(
        &mut self,
        midi: impl Iterator<Item = (u32, &'m [u8])>,
        inputs: [&[f32]; INPUTS],
        out_l: &mut [f32],
        out_r: &mut [f32],
    ) {
        while let Ok(cmd) = self.commands.pop() {
            self.handle_command(cmd);
        }
        if self
            .looper
            .check_holds(self.clock, &mut self.transport, &mut self.events)
            == Request::ToggleTransport
        {
            self.toggle_transport();
        }
        if let Some(mut job) = self.export.take() {
            if self.looper.export_chunk(&mut job, EXPORT_CHUNK) {
                self.looper.give_back(Returned::Export(job));
            } else {
                self.export = Some(job);
            }
        }

        let n = out_l.len().min(out_r.len());
        let mut cursor = 0;
        // Render up to each MIDI event, then apply it: sample-accurate triggering.
        for (frame, bytes) in midi {
            let frame = (frame as usize).clamp(cursor, n);
            self.render(
                inputs,
                cursor,
                &mut out_l[cursor..frame],
                &mut out_r[cursor..frame],
            );
            cursor = frame;
            self.handle_midi(bytes);
        }
        self.render(inputs, cursor, &mut out_l[cursor..n], &mut out_r[cursor..n]);
    }

    fn render(
        &mut self,
        inputs: [&[f32]; INPUTS],
        offset: usize,
        out_l: &mut [f32],
        out_r: &mut [f32],
    ) {
        for (i, (l, r)) in out_l.iter_mut().zip(out_r.iter_mut()).enumerate() {
            let t = self.clock;
            let x = inputs.map(|ch| ch.get(offset + i).copied().unwrap_or(0.0));
            if let Some(beat) = self.transport.tick(t) {
                self.metronome.click(beat.beat == 0);
                self.emit(Event::Beat(beat));
            }
            // The pads are generated first so loops can record them as a source.
            let drum = {
                let gain = self.gains[1].next();
                self.drums.next_sample() * gain
            };
            // Noise gates apply to what gets recorded; calibration hears the raw input.
            let raw = x;
            let x: [f32; INPUTS] = std::array::from_fn(|k| self.gates[k].process(raw[k]));
            let mut sources = [0.0; SOURCES];
            sources[..INPUTS].copy_from_slice(&x);
            sources[PAD_SOURCE] = drum;
            self.looper.write_input(t, sources);
            let gate_open = std::array::from_fn(|k| self.gates[k].is_open());
            self.looper
                .update(t, &mut self.transport, &mut self.events, gate_open);

            let pad = self.pad_recorder.pad();
            let looper = &self.looper;
            let (rec_state, recorded) = self
                .pad_recorder
                .tick(t, x, |input, c| looper.history(input, c, t));
            if let (Some(state), Some(pad)) = (rec_state, pad) {
                self.emit(Event::PadRecord { pad, state });
            }
            if let Some(f) = recorded {
                self.looper.give_back(Returned::PadRecording {
                    pad: f.pad,
                    data: f.data,
                    len: f.len,
                });
            }

            let calibrating = self.calibrator.running();
            let (pulse, calibrated) = self.calibrator.tick(t, raw);
            if let Some(result) = calibrated {
                self.emit(Event::Calibration(result));
            }

            let [master, _, metro, loops] = &mut self.gains;
            let s = drum
                + self.metronome.next_sample() * metro.next()
                + self.looper.output(t, self.transport.playing()) * loops.next();
            let s = s * master.next();
            // While calibrating only the test pulses are heard.
            let s = if calibrating { pulse } else { s };
            *l = s;
            *r = s;
            self.clock += 1;
        }
    }

    fn play(&mut self) {
        self.transport.play(self.clock);
        self.looper.on_play(self.clock);
        self.emit(Event::Playing(true));
    }

    fn stop(&mut self) {
        self.transport.stop();
        self.looper.on_stop(self.clock, &mut self.events);
        self.emit(Event::Playing(false));
    }

    fn toggle_transport(&mut self) {
        if self.transport.playing() {
            self.stop();
        } else {
            self.play();
        }
    }

    fn handle_command(&mut self, cmd: Command) {
        match cmd {
            Command::Play => self.play(),
            Command::Stop => self.stop(),
            Command::SetBpm(_) if self.looper.has_loop() => self.emit(Event::Warning(
                "tempo wyznacza pętla - wyczyść wszystkie ścieżki, aby je zmienić",
            )),
            Command::SetBpm(bpm) => {
                self.transport.set_bpm(bpm, self.clock);
                self.emit(Event::Bpm(self.transport.bpm()));
            }
            Command::SetMetronome(on) => {
                self.metronome.enabled = on;
                self.emit(Event::Metronome(on));
            }
            Command::SetParam(p, v) => self.set_param(p, v),
            Command::TriggerPad { pad, velocity } => self.trigger_pad(pad, velocity),
            Command::Pedal { button, pressed } => self.pedal(button, pressed),
            Command::Track { track, action } => self.looper.track_action(
                track,
                action,
                self.clock,
                &mut self.transport,
                &mut self.events,
            ),
            Command::SelectTrack(track) => self.looper.select_track(track, &mut self.events),
            Command::ClearAll => self.looper.clear_all(&mut self.transport, &mut self.events),
            Command::SetLatency(samples) => self.looper.set_latency(samples),
            Command::ProvideBuffer(buf) => self.looper.provide_buffer(buf),
            Command::Calibrate => {
                if !self.calibrator.running() {
                    self.calibrator.start(self.clock);
                    self.emit(Event::CalibrationStarted);
                }
            }
            Command::Export(mut job) => {
                if self.export.is_some() {
                    job.complete = false;
                    self.looper.give_back(Returned::Export(job));
                    self.emit(Event::SessionBusy);
                } else {
                    self.export = Some(job);
                }
            }
            Command::LoadSession(data) => {
                if let Some(mut job) = self.export.take() {
                    job.complete = false;
                    self.looper.give_back(Returned::Export(job));
                }
                self.looper
                    .load(data, &mut self.transport, &mut self.events);
            }
            Command::SetPadSample { pad, data } => {
                let old = self.drums.replace_sample(pad, data);
                self.looper.give_back(Returned::Buffer(old));
            }
            Command::RecordPad(request) => {
                let previous = self.pad_recorder.pad();
                if let Some(f) = self.pad_recorder.stop() {
                    self.looper.give_back(Returned::PadRecording {
                        pad: f.pad,
                        data: f.data,
                        len: f.len,
                    });
                }
                if let Some(pad) = previous {
                    self.emit(Event::PadRecord {
                        pad,
                        state: PadRecState::Idle,
                    });
                }
                if let Some((pad, input)) = request {
                    if pad < midi::PADS && self.pad_recorder.arm(pad, input as usize) {
                        self.emit(Event::PadRecord {
                            pad,
                            state: PadRecState::Waiting,
                        });
                    } else {
                        self.emit(Event::Warning("nie można teraz nagrywać pada"));
                    }
                }
            }
            Command::SetGate { input, settings } => {
                if let Some(gate) = self.gates.get_mut(input) {
                    gate.set(settings);
                    let settings = gate.settings();
                    self.emit(Event::Gate { input, settings });
                }
            }
            Command::SetLoopBars(bars) => {
                self.looper
                    .set_loop_bars(bars, self.clock, &mut self.transport, &mut self.events)
            }
            Command::ProvidePadBuffer(buf) => {
                if let Some(rejected) = self.pad_recorder.provide_buffer(buf) {
                    self.looper.give_back(Returned::Buffer(rejected));
                }
            }
        }
    }

    fn pedal(&mut self, button: usize, pressed: bool) {
        if button >= midi::PEDAL_BUTTONS {
            return;
        }
        self.emit(Event::Pedal {
            button,
            pressed,
            clock: self.clock,
        });
        self.looper.pedal(
            button,
            pressed,
            self.clock,
            &mut self.transport,
            &mut self.events,
        );
    }

    fn handle_midi(&mut self, bytes: &[u8]) {
        match self.midi_map.map(MidiMessage::parse(bytes)) {
            Action::Pad { pad, velocity } => self.trigger_pad(pad, velocity),
            Action::PedalDown(button) => self.pedal(button, true),
            Action::PedalUp(button) => self.pedal(button, false),
            Action::Param(p, v) => self.set_param(p, v),
            Action::TrackVolume(track, v) => self.looper.track_action(
                track,
                TrackAction::SetVolume(v),
                self.clock,
                &mut self.transport,
                &mut self.events,
            ),
            Action::SelectTrack(track) => self.looper.select_track(track, &mut self.events),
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
        if let Some(i) = Param::ALL.iter().position(|&q| q == p) {
            self.gains[i].target = knob_to_gain(v);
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
mod tests;

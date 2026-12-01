//! Multitrack looper.
//!
//! Timing model: the engine clock `t` is *output time* (what the musician hears). Audio
//! captured at `t` was played by the musician at `t - latency` (round-trip compensation),
//! so recording windows ("gates") are expressed in musician time and compared against
//! `t - latency`. A gate may therefore keep writing for `latency` samples after the track
//! has already switched to playback.
//!
//! Memory: the first loop records into one large buffer allocated at startup (its length
//! is unknown in advance). Once the loop length is known, the control side keeps a pool
//! of zeroed buffers of exactly that length topped up; layers that are removed go back
//! through the garbage queue so nothing is freed on the audio thread.

use rtrb::{Producer, PushError};

use crate::midi::PEDAL_BUTTONS;
use crate::transport::Transport;
use crate::{Event, Returned};

pub const TRACKS: usize = 8;
pub const INPUTS: usize = 2;
/// Recording sources: the audio inputs plus the internal drum/pad bus.
pub const SOURCES: usize = INPUTS + 1;
/// Source index of the pads (drum machine output after its volume).
pub const PAD_SOURCE: usize = INPUTS;
pub const MAX_LAYERS: usize = 8;
/// Longest track, as a multiple of the base loop.
pub const MAX_LENGTH: u32 = 8;
/// Spare buffers kept for each longer track length in use.
pub const LONG_POOL_TARGET: usize = 2;
/// How many spare buffers the control side keeps in the engine's pool.
pub const POOL_TARGET: usize = 6;
const POOL_CAPACITY: usize = 32;
const OPEN: u64 = u64::MAX;
const HISTORY_SECONDS: f32 = 1.0;
const METER_HZ: u32 = 50;

#[derive(Clone, Debug)]
pub struct LooperConfig {
    pub max_loop_seconds: f32,
    /// A press this soon after a bar start records from that bar start.
    pub late_start_ms: f32,
    /// Pedal 1 held this long: undo; pedal 2: start/stop.
    pub hold_ms: f32,
    /// Pedal 1 held this long: clear the selected track.
    pub clear_hold_ms: f32,
    pub min_loop_ms: f32,
}

impl Default for LooperConfig {
    fn default() -> Self {
        LooperConfig {
            max_loop_seconds: 60.0,
            late_start_ms: 150.0,
            hold_ms: 800.0,
            clear_hold_ms: 2000.0,
            min_loop_ms: 300.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrackState {
    Empty,
    /// Waiting for the bar where recording starts.
    Armed,
    Recording,
    Playing,
    Overdubbing,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrackInfo {
    pub state: TrackState,
    /// Base recording plus overdubs.
    pub layers: u8,
    pub muted: bool,
    /// Recording source: 0-based input channel, or [`PAD_SOURCE`] for the pads.
    pub input: u8,
    /// Knob position 0..=1.
    pub volume: f32,
    /// Length as a multiple of the base loop (1..=MAX_LENGTH).
    pub length: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TrackAction {
    /// The main looper action: record / close / overdub on / overdub off.
    Tap,
    Undo,
    Clear,
    ToggleMute,
    SetInput(u8),
    /// Knob position 0..=1.
    SetVolume(f32),
    /// Length as a multiple of the base loop; only for empty tracks.
    SetLength(u32),
}

/// A copy of loop audio for saving a session, filled by the engine in small chunks so the
/// audio thread never copies a whole loop at once. Sent with [`crate::Command::Export`] and
/// returned through the controller when done.
#[derive(Debug)]
pub struct ExportJob {
    pub items: Vec<ExportItem>,
    /// False if a layer disappeared (e.g. undone) while copying.
    pub complete: bool,
    next: usize,
    offset: usize,
}

#[derive(Debug)]
pub struct ExportItem {
    pub track: usize,
    pub layer: usize,
    /// Pre-allocated with the loop length.
    pub data: Box<[f32]>,
}

impl ExportJob {
    pub fn new(items: Vec<ExportItem>) -> Self {
        ExportJob {
            items,
            complete: true,
            next: 0,
            offset: 0,
        }
    }
}

/// Loops of a saved session, handed to the engine as a whole.
#[derive(Debug)]
pub struct SessionData {
    pub loop_len: u64,
    pub bars: u32,
    pub samples_per_beat: f64,
    pub tracks: Vec<TrackData>,
}

#[derive(Debug)]
pub struct TrackData {
    pub input: u8,
    /// Length as a multiple of the base loop.
    pub length: u32,
    pub muted: bool,
    pub volume: f32,
    /// Each exactly `loop_len × length` samples.
    pub layers: Vec<Box<[f32]>>,
}

/// What the looper asks the engine to do on its behalf.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    None,
    ToggleTransport,
}

struct Layer {
    buf: Box<[f32]>,
    /// The large first-loop buffer; returned to its slot instead of the garbage queue.
    first: bool,
}

/// Recording window in musician time; writes into `layers[layer]`.
#[derive(Clone, Copy)]
struct Gate {
    start: u64,
    end: u64,
    layer: usize,
}

struct Track {
    state: TrackState,
    input: usize,
    muted: bool,
    volume: f32,
    /// Smoothed linear gain following `volume`.
    gain: f32,
    length: u32,
    layers: Vec<Layer>,
    /// Two slots: a new recording may start while the previous one is still finishing
    /// its latency tail.
    gates: [Option<Gate>; 2],
    /// Output-time window of a base recording (drives Armed → Recording → Playing).
    rec_start: u64,
    rec_end: u64,
}

impl Track {
    fn new() -> Self {
        Track {
            state: TrackState::Empty,
            input: 0,
            muted: false,
            volume: 1.0,
            gain: 1.0,
            length: 1,
            layers: Vec::with_capacity(MAX_LAYERS),
            gates: [None; 2],
            rec_start: 0,
            rec_end: OPEN,
        }
    }

    fn add_gate(&mut self, gate: Gate) {
        // Prefer a free slot; otherwise replace a finishing tail (bounded end).
        let slot = self
            .gates
            .iter()
            .position(Option::is_none)
            .or_else(|| {
                self.gates
                    .iter()
                    .position(|g| g.is_some_and(|g| g.end != OPEN))
            })
            .unwrap_or(0);
        self.gates[slot] = Some(gate);
    }

    fn remove_gates_for(&mut self, layer: usize) {
        for g in &mut self.gates {
            if g.is_some_and(|g| g.layer == layer) {
                *g = None;
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PressEffect {
    Nothing,
    StartedRecording { track: usize },
    StartedOverdub { track: usize },
    StoppedOverdub { track: usize },
    Selected { previous: usize },
}

#[derive(Clone, Copy)]
struct PedalState {
    down_at: Option<u64>,
    hold_done: bool,
    clear_done: bool,
    effect: PressEffect,
}

pub struct Looper {
    tracks: [Track; TRACKS],
    selected: usize,
    loop_len: Option<u64>,
    loop_origin: u64,
    first_buf: Option<Box<[f32]>>,
    /// Track recording the first loop while its length is still open.
    first_track: Option<usize>,
    pool: Vec<Box<[f32]>>,
    garbage: Producer<Returned>,
    gain_coeff: f32,
    /// Recent signal of every source, for late starts and pad pre-roll.
    history: [Box<[f32]>; SOURCES],
    sample_rate: u32,
    latency: u64,
    late_window: u64,
    hold: u64,
    clear_hold: u64,
    min_loop: u64,
    pedals: [PedalState; PEDAL_BUTTONS],
    meter_peak: [f32; INPUTS],
    meter_count: u32,
    meter_period: u32,
}

/// Hands owned data back to the control side, which frees or uses it. Freeing here would
/// deallocate on the audio thread; if the control side is not collecting, leaking is the
/// lesser evil.
pub(crate) fn give_back(queue: &mut Producer<Returned>, item: Returned) {
    if let Err(PushError::Full(item)) = queue.push(item) {
        std::mem::forget(item);
    }
}

fn push(ev: &mut Producer<Event>, e: Event) {
    let _ = ev.push(e);
}

fn ms(sample_rate: u32, ms: f32) -> u64 {
    (ms.max(0.0) * sample_rate as f32 / 1000.0) as u64
}

/// Number of bars for a freely recorded first loop: the tempo should land in a
/// comfortable range, preferring common bar counts.
pub fn guess_bars(len: u64, sample_rate: u32, beats_per_bar: u32) -> u32 {
    let bpm = |bars: u32| 60.0 * sample_rate as f64 * (bars * beats_per_bar) as f64 / len as f64;
    let distance = |bpm: f64| {
        if (70.0..=150.0).contains(&bpm) {
            (bpm - 110.0).abs()
        } else {
            1000.0 + (bpm - 110.0).abs()
        }
    };
    [1, 2, 4, 8, 16]
        .into_iter()
        .min_by(|&a, &b| distance(bpm(a)).total_cmp(&distance(bpm(b))))
        .unwrap_or(1)
}

impl Looper {
    /// Allocates everything the looper needs; call outside the audio thread.
    pub fn new(sample_rate: u32, cfg: &LooperConfig, garbage: Producer<Returned>) -> Self {
        let first_len = (cfg.max_loop_seconds.max(1.0) * sample_rate as f32) as usize;
        let history_len = (HISTORY_SECONDS * sample_rate as f32) as usize;
        Looper {
            tracks: std::array::from_fn(|_| Track::new()),
            selected: 0,
            loop_len: None,
            loop_origin: 0,
            first_buf: Some(vec![0.0; first_len].into_boxed_slice()),
            first_track: None,
            pool: Vec::with_capacity(POOL_CAPACITY),
            garbage,
            gain_coeff: 1.0 - (-1.0 / (0.01 * sample_rate as f32)).exp(),
            history: std::array::from_fn(|_| vec![0.0; history_len].into_boxed_slice()),
            sample_rate,
            latency: 0,
            late_window: ms(sample_rate, cfg.late_start_ms),
            hold: ms(sample_rate, cfg.hold_ms),
            clear_hold: ms(sample_rate, cfg.clear_hold_ms),
            min_loop: ms(sample_rate, cfg.min_loop_ms),
            pedals: [PedalState {
                down_at: None,
                hold_done: false,
                clear_done: false,
                effect: PressEffect::Nothing,
            }; PEDAL_BUTTONS],
            meter_peak: [0.0; INPUTS],
            meter_count: 0,
            meter_period: (sample_rate / METER_HZ).max(1),
        }
    }

    pub fn has_loop(&self) -> bool {
        self.loop_len.is_some()
    }

    pub fn selected(&self) -> usize {
        self.selected
    }

    pub fn info(&self, track: usize) -> TrackInfo {
        let t = &self.tracks[track];
        TrackInfo {
            state: t.state,
            layers: t.layers.len() as u8,
            muted: t.muted,
            input: t.input as u8,
            volume: t.volume,
            length: t.length,
        }
    }

    pub fn set_latency(&mut self, samples: u32) {
        // Bounded by the history length, which the late-start copy relies on.
        self.latency = (samples as u64).min(self.history[0].len() as u64 / 2);
    }

    fn emit_track(&self, track: usize, ev: &mut Producer<Event>) {
        push(
            ev,
            Event::Track {
                track,
                info: self.info(track),
            },
        );
    }

    /// Hands owned data back to the control side (shared queue for the whole engine).
    pub fn give_back(&mut self, item: Returned) {
        give_back(&mut self.garbage, item);
    }

    fn discard(&mut self, buf: Box<[f32]>) {
        give_back(&mut self.garbage, Returned::Buffer(buf));
    }

    fn release_layer(&mut self, layer: Layer) {
        if layer.first {
            self.first_buf = Some(layer.buf);
        } else {
            self.discard(layer.buf);
        }
    }

    pub fn provide_buffer(&mut self, buf: Box<[f32]>) {
        let len = buf.len() as u64;
        let fits = self.loop_len.is_some_and(|l| {
            l > 0 && len.is_multiple_of(l) && (1..=MAX_LENGTH as u64).contains(&(len / l))
        });
        if fits && self.pool.len() < POOL_CAPACITY {
            self.pool.push(buf);
        } else {
            self.discard(buf);
        }
    }

    /// A pooled buffer of exactly `len` samples; reports the use so it gets replaced.
    fn take_buffer(&mut self, len: u64, ev: &mut Producer<Event>) -> Option<Box<[f32]>> {
        let i = self.pool.iter().position(|b| b.len() as u64 == len)?;
        push(ev, Event::BufferUsed { len });
        Some(self.pool.swap_remove(i))
    }

    /// Length of a track in samples, once the base loop exists.
    fn track_len(&self, tr: usize) -> Option<u64> {
        self.loop_len.map(|l| l * self.tracks[tr].length as u64)
    }

    /// Asks the control side for buffers for every longer track length in use.
    fn request_long_buffers(&self, ev: &mut Producer<Event>) {
        let Some(base) = self.loop_len else {
            return;
        };
        let mut requested = [false; MAX_LENGTH as usize + 1];
        for t in &self.tracks {
            let m = t.length as usize;
            if m > 1 && !requested[m] {
                requested[m] = true;
                push(
                    ev,
                    Event::NeedBuffers {
                        len: base * m as u64,
                        count: LONG_POOL_TARGET,
                    },
                );
            }
        }
    }

    /// Index into a layer of track `tr` for musician time `m` of a gate started at `start`.
    fn index(&self, tr: usize, m: u64, start: u64) -> usize {
        match self.track_len(tr) {
            Some(len) => (m as i64 - self.loop_origin as i64).rem_euclid(len as i64) as usize,
            None => m.saturating_sub(start) as usize,
        }
    }

    fn select(&mut self, track: usize, ev: &mut Producer<Event>) {
        self.selected = track % TRACKS;
        push(ev, Event::Selected(self.selected));
    }

    // ---------------------------------------------------------------- per sample

    /// Round-trip latency of a source: audio inputs arrive late, the pads are internal
    /// and heard the moment they are generated.
    fn source_latency(&self, source: usize) -> u64 {
        if source == PAD_SOURCE {
            0
        } else {
            self.latency
        }
    }

    /// Stores source history and writes sources into active recording windows.
    #[inline]
    pub fn write_input(&mut self, t: u64, x: [f32; SOURCES]) {
        let h = self.history[0].len() as u64;
        for (k, &s) in x.iter().enumerate() {
            self.history[k][(t % h) as usize] = s;
        }
        for (peak, s) in self.meter_peak.iter_mut().zip(&x[..INPUTS]) {
            *peak = peak.max(s.abs());
        }
        for tr in 0..TRACKS {
            let Some(m) = t.checked_sub(self.source_latency(self.tracks[tr].input)) else {
                continue;
            };
            for g in 0..2 {
                let Some(gate) = self.tracks[tr].gates[g] else {
                    continue;
                };
                if m >= gate.end {
                    self.tracks[tr].gates[g] = None;
                    continue;
                }
                if m < gate.start {
                    continue;
                }
                let idx = self.index(tr, m, gate.start);
                let track = &mut self.tracks[tr];
                let input = x[track.input];
                if let Some(slot) = track
                    .layers
                    .get_mut(gate.layer)
                    .and_then(|l| l.buf.get_mut(idx))
                {
                    *slot = input;
                }
            }
        }
    }

    /// State transitions due at output time `t`, plus periodic metering.
    #[inline]
    pub fn update(
        &mut self,
        t: u64,
        transport: &mut Transport,
        ev: &mut Producer<Event>,
        gate_open: [bool; INPUTS],
    ) {
        for tr in 0..TRACKS {
            let track = &self.tracks[tr];
            match track.state {
                TrackState::Armed if t >= track.rec_start => {
                    self.tracks[tr].state = TrackState::Recording;
                    self.emit_track(tr, ev);
                }
                TrackState::Recording if t >= track.rec_end => self.finish_recording(tr, ev),
                TrackState::Recording if self.first_track == Some(tr) => {
                    // First-loop buffer about to overflow: close the loop here.
                    let cap = track.layers.first().map_or(0, |l| l.buf.len() as u64);
                    let lat = self.source_latency(track.input);
                    if t.saturating_sub(track.rec_start) + lat + 1 >= cap {
                        self.close_first(tr, t, transport, ev);
                    }
                }
                _ => {}
            }
        }

        self.meter_count += 1;
        if self.meter_count >= self.meter_period {
            self.meter_count = 0;
            let loop_pos = match self.loop_len {
                Some(_) if transport.playing() => t.checked_sub(self.loop_origin),
                _ => None,
            };
            push(
                ev,
                Event::Meter {
                    input: self.meter_peak,
                    loop_pos,
                    gate_open,
                },
            );
            self.meter_peak = [0.0; INPUTS];
        }
    }

    /// Mixed playback of all audible tracks at output time `t`.
    #[inline]
    pub fn output(&mut self, t: u64, playing: bool) -> f32 {
        let (Some(base), true) = (self.loop_len, playing) else {
            return 0.0;
        };
        let pos = t as i64 - self.loop_origin as i64;
        let mut out = 0.0;
        for track in &mut self.tracks {
            let len = base as i64 * track.length as i64;
            let p = pos.rem_euclid(len) as usize;
            let target = track.volume * track.volume;
            track.gain += (target - track.gain) * self.gain_coeff;
            if track.muted || !matches!(track.state, TrackState::Playing | TrackState::Overdubbing)
            {
                continue;
            }
            let mut sum = 0.0;
            for layer in &track.layers {
                sum += layer.buf.get(p).copied().unwrap_or(0.0);
            }
            out += sum * track.gain;
        }
        out
    }

    // ---------------------------------------------------------------- actions

    fn quantize_start(&self, now: u64, transport: &Transport) -> u64 {
        let prev = transport.bar_at_or_before(now);
        if now - prev <= self.late_window {
            prev
        } else {
            transport.bar_at_or_after(now)
        }
    }

    /// For a start in the past (late press), copy the already captured input.
    fn fill_from_history(&mut self, tr: usize, gate: Gate, now: u64) {
        let h = self.history[0].len() as u64;
        let input = self.tracks[tr].input;
        let lat = self.source_latency(input);
        let Some(captured_until) = now.checked_sub(lat) else {
            return;
        };
        for m in gate.start..captured_until {
            let c = m + lat;
            if now - c >= h {
                continue;
            }
            let idx = self.index(tr, m, gate.start);
            let value = self.history[input][(c % h) as usize];
            if let Some(slot) = self.tracks[tr]
                .layers
                .get_mut(gate.layer)
                .and_then(|l| l.buf.get_mut(idx))
            {
                *slot = value;
            }
        }
    }

    fn tap(
        &mut self,
        tr: usize,
        now: u64,
        transport: &mut Transport,
        ev: &mut Producer<Event>,
    ) -> PressEffect {
        match self.tracks[tr].state {
            TrackState::Empty => self.start_recording(tr, now, transport, ev),
            TrackState::Armed => {
                self.cancel_recording(tr, ev);
                PressEffect::Nothing
            }
            TrackState::Recording => {
                if self.first_track == Some(tr) && self.tracks[tr].rec_end == OPEN {
                    self.close_first(tr, now, transport, ev);
                } else {
                    push(
                        ev,
                        Event::Warning("ścieżka nagrywa jedną pętlę i skończy sama"),
                    );
                }
                PressEffect::Nothing
            }
            TrackState::Playing => self.start_overdub(tr, now, transport, ev),
            TrackState::Overdubbing => {
                self.stop_overdub(tr, now, ev);
                PressEffect::StoppedOverdub { track: tr }
            }
        }
    }

    fn start_recording(
        &mut self,
        tr: usize,
        now: u64,
        transport: &mut Transport,
        ev: &mut Producer<Event>,
    ) -> PressEffect {
        let (start, end, layer) = match self.loop_len {
            None => {
                if self.first_track.is_some() {
                    push(ev, Event::Warning("najpierw zamknij pierwszą pętlę"));
                    return PressEffect::Nothing;
                }
                let Some(buf) = self.first_buf.take() else {
                    return PressEffect::Nothing;
                };
                // Free first loop, unless the metronome already runs: then follow its bars.
                let start = if transport.playing() {
                    self.quantize_start(now, transport)
                } else {
                    now
                };
                self.first_track = Some(tr);
                if self.tracks[tr].length != 1 {
                    // The first loop is the base loop: its own length defines one unit.
                    self.tracks[tr].length = 1;
                }
                (start, OPEN, Layer { buf, first: true })
            }
            Some(_) => {
                let len = self.track_len(tr).unwrap_or(0);
                if !transport.playing() {
                    push(ev, Event::Warning("transport zatrzymany - naciśnij Start"));
                    return PressEffect::Nothing;
                }
                let Some(buf) = self.take_buffer(len, ev) else {
                    push(
                        ev,
                        Event::Warning("brak wolnego bufora - spróbuj za chwilę"),
                    );
                    return PressEffect::Nothing;
                };
                let start = self.quantize_start(now, transport);
                (start, start + len, Layer { buf, first: false })
            }
        };
        let track = &mut self.tracks[tr];
        track.layers.push(layer);
        let gate = Gate {
            start,
            end,
            layer: 0,
        };
        track.add_gate(gate);
        track.rec_start = start;
        track.rec_end = end;
        track.state = if start > now {
            TrackState::Armed
        } else {
            TrackState::Recording
        };
        self.fill_from_history(tr, gate, now);
        self.emit_track(tr, ev);
        PressEffect::StartedRecording { track: tr }
    }

    fn close_first(
        &mut self,
        tr: usize,
        now: u64,
        transport: &mut Transport,
        ev: &mut Producer<Event>,
    ) {
        let start = self.tracks[tr].rec_start;
        let cap = self.tracks[tr]
            .layers
            .first()
            .map_or(0, |l| l.buf.len() as u64);
        let quantized = transport.playing();
        let mut end = if quantized {
            let prev = transport.bar_at_or_before(now);
            if now - prev <= self.late_window && prev > start {
                prev
            } else {
                transport.bar_at_or_after(now)
            }
        } else {
            now
        };
        let lat = self.source_latency(self.tracks[tr].input);
        end = end.min(start + cap.saturating_sub(lat + 1));
        let len = end.saturating_sub(start);
        if len < self.min_loop {
            push(ev, Event::Warning("pętla za krótka - anulowano"));
            self.cancel_recording(tr, ev);
            return;
        }

        let bpb = transport.beats_per_bar();
        let bars = if quantized {
            ((len as f64 / transport.bar_len()).round() as u32).max(1)
        } else {
            guess_bars(len, self.sample_rate, bpb)
        };
        let was_playing = transport.playing();
        transport.play_grid(start, len as f64 / (bars * bpb) as f64, now);

        self.loop_len = Some(len);
        self.loop_origin = start;
        self.first_track = None;
        let track = &mut self.tracks[tr];
        track.rec_end = end;
        for g in track.gates.iter_mut().flatten() {
            if g.layer == 0 {
                g.end = end;
            }
        }

        push(
            ev,
            Event::Loop {
                len,
                bars,
                bpm: transport.bpm(),
            },
        );
        push(ev, Event::Bpm(transport.bpm()));
        self.request_long_buffers(ev);
        if !was_playing {
            push(ev, Event::Playing(true));
        }
        if end <= now {
            self.finish_recording(tr, ev);
        }
    }

    fn finish_recording(&mut self, tr: usize, ev: &mut Producer<Event>) {
        self.tracks[tr].state = TrackState::Playing;
        self.emit_track(tr, ev);
        // Auto-advance to the next empty track, ready for the next voice.
        if self.selected == tr
            && let Some(next) = (1..TRACKS)
                .map(|k| (tr + k) % TRACKS)
                .find(|&i| self.tracks[i].state == TrackState::Empty)
        {
            self.select(next, ev);
        }
    }

    fn cancel_recording(&mut self, tr: usize, ev: &mut Producer<Event>) {
        self.tracks[tr].gates = [None; 2];
        while let Some(layer) = self.tracks[tr].layers.pop() {
            self.release_layer(layer);
        }
        self.tracks[tr].state = TrackState::Empty;
        if self.first_track == Some(tr) {
            self.first_track = None;
        }
        self.emit_track(tr, ev);
    }

    fn start_overdub(
        &mut self,
        tr: usize,
        now: u64,
        transport: &Transport,
        ev: &mut Producer<Event>,
    ) -> PressEffect {
        if !transport.playing() {
            push(ev, Event::Warning("transport zatrzymany - naciśnij Start"));
            return PressEffect::Nothing;
        }
        if self.tracks[tr].layers.len() >= MAX_LAYERS {
            push(ev, Event::Warning("osiągnięto limit warstw ścieżki"));
            return PressEffect::Nothing;
        }
        let len = self.track_len(tr).unwrap_or(0);
        let Some(buf) = self.take_buffer(len, ev) else {
            push(
                ev,
                Event::Warning("brak wolnego bufora - spróbuj za chwilę"),
            );
            return PressEffect::Nothing;
        };
        let track = &mut self.tracks[tr];
        track.layers.push(Layer { buf, first: false });
        let layer = track.layers.len() - 1;
        track.add_gate(Gate {
            start: now,
            end: OPEN,
            layer,
        });
        track.state = TrackState::Overdubbing;
        self.emit_track(tr, ev);
        PressEffect::StartedOverdub { track: tr }
    }

    fn stop_overdub(&mut self, tr: usize, now: u64, ev: &mut Producer<Event>) {
        let track = &mut self.tracks[tr];
        for g in track.gates.iter_mut().flatten() {
            if g.end == OPEN {
                g.end = now;
            }
        }
        track.state = TrackState::Playing;
        self.emit_track(tr, ev);
    }

    /// Removes the newest overdub layer; the base recording stays.
    fn undo(&mut self, tr: usize, warn: bool, ev: &mut Producer<Event>) {
        let track = &mut self.tracks[tr];
        if !matches!(track.state, TrackState::Playing | TrackState::Overdubbing)
            || track.layers.len() <= 1
        {
            if warn {
                push(ev, Event::Warning("brak warstw do cofnięcia"));
            }
            return;
        }
        let last = track.layers.len() - 1;
        track.remove_gates_for(last);
        track.state = TrackState::Playing;
        if let Some(layer) = track.layers.pop() {
            self.release_layer(layer);
        }
        self.emit_track(tr, ev);
    }

    fn clear(&mut self, tr: usize, transport: &mut Transport, ev: &mut Producer<Event>) {
        self.cancel_recording(tr, ev);
        if self.loop_len.is_some() && self.tracks.iter().all(|t| t.state == TrackState::Empty) {
            self.reset(transport, ev);
        }
    }

    /// Back to the initial state: no loop, no tempo from a loop, transport stopped.
    fn reset(&mut self, transport: &mut Transport, ev: &mut Producer<Event>) {
        self.loop_len = None;
        while let Some(buf) = self.pool.pop() {
            self.discard(buf);
        }
        transport.stop();
        push(ev, Event::LoopReset);
        push(ev, Event::Playing(false));
    }

    pub fn clear_all(&mut self, transport: &mut Transport, ev: &mut Producer<Event>) {
        for tr in 0..TRACKS {
            if self.tracks[tr].state != TrackState::Empty {
                self.cancel_recording(tr, ev);
            }
        }
        if self.loop_len.is_some() {
            self.reset(transport, ev);
        }
        self.select(0, ev);
    }

    pub fn track_action(
        &mut self,
        tr: usize,
        action: TrackAction,
        now: u64,
        transport: &mut Transport,
        ev: &mut Producer<Event>,
    ) {
        if tr >= TRACKS {
            return;
        }
        match action {
            TrackAction::Tap => {
                self.select(tr, ev);
                self.tap(tr, now, transport, ev);
            }
            TrackAction::Undo => self.undo(tr, true, ev),
            TrackAction::Clear => self.clear(tr, transport, ev),
            TrackAction::ToggleMute => {
                self.tracks[tr].muted = !self.tracks[tr].muted;
                self.emit_track(tr, ev);
            }
            TrackAction::SetInput(i) if (i as usize) < SOURCES => {
                self.tracks[tr].input = i as usize;
                self.emit_track(tr, ev);
            }
            TrackAction::SetInput(_) => {}
            TrackAction::SetVolume(v) => {
                self.tracks[tr].volume = v.clamp(0.0, 1.0);
                self.emit_track(tr, ev);
            }
            TrackAction::SetLength(m) => {
                if self.tracks[tr].state != TrackState::Empty {
                    push(
                        ev,
                        Event::Warning("długość zmienisz tylko na pustej ścieżce"),
                    );
                    return;
                }
                self.tracks[tr].length = m.clamp(1, MAX_LENGTH);
                self.emit_track(tr, ev);
                self.request_long_buffers(ev);
            }
        }
    }

    /// Reinterprets the base loop as `bars` bars (e.g. ×2 / ÷2 when the guess was off):
    /// only the tempo and metronome grid change, the audio stays.
    pub fn set_loop_bars(
        &mut self,
        bars: u32,
        now: u64,
        transport: &mut Transport,
        ev: &mut Producer<Event>,
    ) {
        let Some(len) = self.loop_len else {
            push(ev, Event::Warning("najpierw nagraj pierwszą pętlę"));
            return;
        };
        let beats = bars.max(1) * transport.beats_per_bar();
        let spb = len as f64 / beats as f64;
        let bpm = 60.0 * transport.sample_rate() / spb;
        if !(crate::transport::MIN_BPM as f64..=crate::transport::MAX_BPM as f64).contains(&bpm) {
            push(ev, Event::Warning("tempo poza zakresem 20-300 BPM"));
            return;
        }
        transport.change_beat_len(spb, now);
        push(
            ev,
            Event::Loop {
                len,
                bars: bars.max(1),
                bpm: transport.bpm(),
            },
        );
        push(ev, Event::Bpm(transport.bpm()));
    }

    pub fn select_track(&mut self, tr: usize, ev: &mut Producer<Event>) {
        if tr < TRACKS {
            self.select(tr, ev);
        }
    }

    pub fn on_play(&mut self, now: u64) {
        self.loop_origin = now;
    }

    /// Transport stopped: unfinished recordings are discarded, overdubs closed.
    pub fn on_stop(&mut self, now: u64, ev: &mut Producer<Event>) {
        for tr in 0..TRACKS {
            match self.tracks[tr].state {
                TrackState::Armed | TrackState::Recording => self.cancel_recording(tr, ev),
                TrackState::Overdubbing => self.stop_overdub(tr, now, ev),
                _ => {}
            }
        }
    }

    /// Input captured at clock `t`, if still in the history (about the last second).
    pub fn history(&self, input: usize, t: u64, now: u64) -> Option<f32> {
        let h = self.history[0].len() as u64;
        (input < SOURCES && t <= now && now - t < h).then(|| self.history[input][(t % h) as usize])
    }

    // ---------------------------------------------------------------- sessions

    /// Copies up to `budget` samples of loop audio into the job. Returns true when done.
    pub fn export_chunk(&self, job: &mut ExportJob, mut budget: usize) -> bool {
        while budget > 0 && job.next < job.items.len() {
            let item = &mut job.items[job.next];
            let Some(layer) = self
                .tracks
                .get(item.track)
                .and_then(|t| t.layers.get(item.layer))
            else {
                job.complete = false;
                job.next += 1;
                job.offset = 0;
                continue;
            };
            let end = item.data.len().min(layer.buf.len());
            let n = budget.min(end.saturating_sub(job.offset));
            item.data[job.offset..job.offset + n]
                .copy_from_slice(&layer.buf[job.offset..job.offset + n]);
            job.offset += n;
            budget -= n;
            if job.offset >= end {
                job.next += 1;
                job.offset = 0;
            }
        }
        job.next >= job.items.len()
    }

    /// Replaces everything with a saved session. The transport is left stopped on the
    /// session's grid; the emptied `data` is handed back for freeing.
    pub fn load(
        &mut self,
        mut data: Box<SessionData>,
        transport: &mut Transport,
        ev: &mut Producer<Event>,
    ) {
        transport.stop();
        for tr in 0..TRACKS {
            if self.tracks[tr].state != TrackState::Empty {
                self.cancel_recording(tr, ev);
            }
        }
        while let Some(buf) = self.pool.pop() {
            self.discard(buf);
        }
        self.loop_len = (data.loop_len > 0).then_some(data.loop_len);
        self.loop_origin = 0;
        self.first_track = None;
        if self.loop_len.is_some() {
            transport.set_beat_len(data.samples_per_beat);
        }
        for (tr, saved) in data.tracks.iter_mut().enumerate() {
            if tr >= TRACKS {
                // More tracks than this build has: their buffers go back for freeing.
                for buf in saved.layers.drain(..) {
                    self.discard(buf);
                }
                continue;
            }
            let track = &mut self.tracks[tr];
            track.input = (saved.input as usize).min(SOURCES - 1);
            track.muted = saved.muted;
            track.volume = saved.volume.clamp(0.0, 1.0);
            track.gain = track.volume * track.volume;
            track.length = saved.length.clamp(1, MAX_LENGTH);
            let expected = self.loop_len.map(|l| l * track.length as u64);
            let mut extra = None;
            for buf in saved.layers.drain(..) {
                if expected == Some(buf.len() as u64) && track.layers.len() < MAX_LAYERS {
                    track.layers.push(Layer { buf, first: false });
                } else {
                    extra = Some(buf);
                    break;
                }
            }
            if let Some(buf) = extra {
                self.discard(buf);
                for buf in saved.layers.drain(..) {
                    self.discard(buf);
                }
            }
            let track = &mut self.tracks[tr];
            track.state = if track.layers.is_empty() {
                TrackState::Empty
            } else {
                TrackState::Playing
            };
            self.emit_track(tr, ev);
        }
        match self.loop_len {
            None => push(ev, Event::LoopReset),
            Some(len) => {
                push(
                    ev,
                    // Distinct from `Loop`: the pool was drained, so it is always refilled.
                    Event::LoopLoaded {
                        len,
                        bars: data.bars.max(1),
                        bpm: transport.bpm(),
                    },
                );
                push(ev, Event::Bpm(transport.bpm()));
                self.request_long_buffers(ev);
            }
        }
        push(ev, Event::Playing(false));
        let next = (0..TRACKS)
            .find(|&i| self.tracks[i].state == TrackState::Empty)
            .unwrap_or(0);
        self.select(next, ev);
        give_back(&mut self.garbage, Returned::Session(data));
    }

    // ---------------------------------------------------------------- pedal

    /// Pedal 1 press: looper action on the selected track. Pedal 2 press: next track.
    /// Actions happen on press (timing matters); holds are evaluated in `check_holds`.
    pub fn pedal(
        &mut self,
        button: usize,
        pressed: bool,
        now: u64,
        transport: &mut Transport,
        ev: &mut Producer<Event>,
    ) {
        if button >= PEDAL_BUTTONS {
            return;
        }
        if !pressed {
            self.pedals[button].down_at = None;
            return;
        }
        if self.pedals[button].down_at.is_some() {
            return; // repeated press without release
        }
        let effect = if button == 0 {
            self.tap(self.selected, now, transport, ev)
        } else {
            let previous = self.selected;
            self.select(previous + 1, ev);
            PressEffect::Selected { previous }
        };
        self.pedals[button] = PedalState {
            down_at: Some(now),
            hold_done: false,
            clear_done: false,
            effect,
        };
    }

    /// Long presses: pedal 1 undoes (and after longer clears), pedal 2 starts/stops.
    pub fn check_holds(
        &mut self,
        now: u64,
        transport: &mut Transport,
        ev: &mut Producer<Event>,
    ) -> Request {
        let mut request = Request::None;
        for b in 0..PEDAL_BUTTONS {
            let p = self.pedals[b];
            let Some(down) = p.down_at else {
                continue;
            };
            let held = now.saturating_sub(down);
            if !p.hold_done && held >= self.hold {
                self.pedals[b].hold_done = true;
                match p.effect {
                    // The press began an overdub we do not want: drop it, then undo.
                    PressEffect::StartedOverdub { track } => {
                        self.undo(track, false, ev);
                        self.undo(track, true, ev);
                    }
                    PressEffect::StoppedOverdub { track } => self.undo(track, true, ev),
                    PressEffect::StartedRecording { track }
                        if matches!(
                            self.tracks[track].state,
                            TrackState::Armed | TrackState::Recording
                        ) =>
                    {
                        self.cancel_recording(track, ev)
                    }
                    PressEffect::Selected { previous } => {
                        self.select(previous, ev);
                        request = Request::ToggleTransport;
                    }
                    _ => {}
                }
            }
            if b == 0 && !p.clear_done && held >= self.clear_hold {
                self.pedals[b].clear_done = true;
                let tr = self.selected;
                if self.tracks[tr].state != TrackState::Empty {
                    self.clear(tr, transport, ev);
                }
            }
        }
        request
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guesses_bar_count_for_comfortable_tempo() {
        // 8 s at 48 kHz in 4/4: 4 bars = 120 BPM.
        assert_eq!(guess_bars(8 * 48_000, 48_000, 4), 4);
        // 2 s: 1 bar = 120 BPM.
        assert_eq!(guess_bars(2 * 48_000, 48_000, 4), 1);
        // 3 s: 2 bars = 160 (too fast), 1 bar = 80 BPM.
        assert_eq!(guess_bars(3 * 48_000, 48_000, 4), 1);
    }
}

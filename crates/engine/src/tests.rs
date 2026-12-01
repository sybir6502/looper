//! Engine tests. Every `process` call runs inside `assert_no_alloc`, so any allocation or
//! deallocation on the audio path aborts the test run.

use super::*;
use calibration::CalibrationResult;
use gate::GateSettings;
use looper::{ExportItem, PAD_SOURCE, TrackData, TrackState};
use padrec::PadRecState;

const SR: u32 = 48_000;
const BLOCK: usize = 64;
/// Master 0.9² × loop volume 1.0: the level of a recorded full-scale impulse.
const LOOP_GAIN: f32 = 0.81;
/// One bar of 4/4 at 120 BPM, and the length of the first loop in most tests.
const BAR: u64 = 96_000;

fn silence(_: u64) -> f32 {
    0.0
}

fn impulses(at: &[u64]) -> impl Fn(u64) -> f32 + '_ {
    move |t| if at.contains(&t) { 1.0 } else { 0.0 }
}

struct Rig {
    e: Engine,
    c: Controller,
    events: Vec<Event>,
    out: Vec<f32>,
    clock: u64,
}

impl Rig {
    fn new() -> Rig {
        Rig::with_latency(0)
    }

    fn with_latency(latency: u32) -> Rig {
        let (e, mut c) = Engine::new(EngineConfig {
            sample_rate: SR,
            bpm: 120.0,
            beats_per_bar: 4,
            midi_map: MidiMap::default(),
            looper: LooperConfig::default(),
        });
        c.send(Command::SetMetronome(false)).unwrap();
        c.send(Command::SetLatency(latency)).unwrap();
        Rig {
            e,
            c,
            events: Vec::new(),
            out: Vec::new(),
            clock: 0,
        }
    }

    fn cmd(&mut self, cmd: Command) {
        self.c.send(cmd).unwrap();
    }

    fn press(&mut self, button: usize) {
        self.cmd(Command::Pedal {
            button,
            pressed: true,
        });
    }

    fn release(&mut self, button: usize) {
        self.cmd(Command::Pedal {
            button,
            pressed: false,
        });
    }

    fn tap(&mut self, button: usize) {
        self.press(button);
        self.release(button);
    }

    /// Runs whole blocks until the clock reaches `until`; `input` feeds input 1.
    /// Commands sent before the call take effect at the first block, i.e. at `self.clock`.
    fn run_until(&mut self, until: u64, input: &impl Fn(u64) -> f32) {
        while self.clock < until {
            let in1: [f32; BLOCK] = std::array::from_fn(|i| input(self.clock + i as u64));
            self.run_block(in1);
        }
    }

    /// Like `run_until`, but input 1 hears the output `delay` samples later (a cable).
    fn run_loopback(&mut self, until: u64, delay: u64) {
        assert!(delay >= BLOCK as u64);
        while self.clock < until {
            let in1: [f32; BLOCK] = std::array::from_fn(|i| {
                let t = self.clock + i as u64;
                t.checked_sub(delay)
                    .and_then(|s| self.out.get(s as usize))
                    .copied()
                    .unwrap_or(0.0)
            });
            self.run_block(in1);
        }
    }

    fn run_block(&mut self, in1: [f32; BLOCK]) {
        let in2 = [0.0; BLOCK];
        let (mut l, mut r) = ([0.0; BLOCK], [0.0; BLOCK]);
        let e = &mut self.e;
        assert_no_alloc::assert_no_alloc(|| {
            e.process(std::iter::empty(), [&in1, &in2], &mut l, &mut r)
        });
        self.out.extend_from_slice(&l);
        self.clock += BLOCK as u64;
        while let Some(ev) = self.c.poll() {
            self.events.push(ev);
        }
    }

    fn out_at(&self, t: u64) -> f32 {
        self.out[t as usize]
    }

    fn peak_in(&self, from: u64, to: u64) -> (u64, f32) {
        (from..to)
            .map(|t| (t, self.out_at(t).abs()))
            .fold((from, 0.0), |a, b| if b.1 > a.1 { b } else { a })
    }

    fn track(&self, track: usize) -> Option<TrackInfo> {
        self.events.iter().rev().find_map(|e| match *e {
            Event::Track { track: t, info } if t == track => Some(info),
            _ => None,
        })
    }

    fn selected(&self) -> Option<usize> {
        self.events.iter().rev().find_map(|e| match *e {
            Event::Selected(t) => Some(t),
            _ => None,
        })
    }

    fn has(&self, pred: impl Fn(&Event) -> bool) -> bool {
        self.events.iter().any(pred)
    }

    /// Records a free first loop of exactly one bar (2 s → 120 BPM) on track 1 with an
    /// impulse 1000 samples in. Returns the clock where the loop closed.
    fn first_loop(&mut self) -> u64 {
        let t0 = 6400;
        let t1 = t0 + BAR;
        self.run_until(t0, &silence);
        self.tap(0);
        self.run_until(t1, &impulses(&[t0 + 1000]));
        self.tap(0);
        self.run_until(t1 + BLOCK as u64, &silence);
        t1
    }
}

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-3
}

// ------------------------------------------------------------------ basics

#[test]
fn pad_hit_is_sample_accurate_within_block() {
    let (mut e, _c) = Engine::new(EngineConfig {
        sample_rate: SR,
        bpm: 120.0,
        beats_per_bar: 4,
        midi_map: MidiMap::default(),
        looper: LooperConfig::default(),
    });
    let (mut l, mut r) = (vec![0.0; 256], vec![0.0; 256]);
    let hit = [0x90u8, 36, 127]; // kick on channel 1
    e.process([(100u32, &hit[..])].into_iter(), [&[], &[]], &mut l, &mut r);
    let first = l.iter().position(|s| s.abs() > 1e-6).unwrap();
    assert!((100..=101).contains(&first), "first sample at {first}");
    assert_eq!(l, r);
}

#[test]
fn midi_pedal_reports_exact_clock() {
    let mut rig = Rig::new();
    rig.run_until(128, &silence);
    let down = [0x9Fu8, 60, 127];
    let (mut l, mut r) = ([0.0; BLOCK], [0.0; BLOCK]);
    rig.e
        .process([(37u32, &down[..])].into_iter(), [&[], &[]], &mut l, &mut r);
    let mut events = Vec::new();
    while let Some(ev) = rig.c.poll() {
        events.push(ev);
    }
    assert!(events.contains(&Event::Pedal {
        button: 0,
        pressed: true,
        clock: 128 + 37
    }));
}

#[test]
fn metronome_clicks_on_beats_after_play() {
    let mut rig = Rig::new();
    rig.cmd(Command::Play);
    rig.run_until(2 * SR as u64 + BLOCK as u64, &silence);
    let beats: Vec<BeatPos> = rig
        .events
        .iter()
        .filter_map(|e| match e {
            Event::Beat(b) => Some(*b),
            _ => None,
        })
        .collect();
    // Beats at 0, 0.5, 1.0, 1.5 and 2.0 s.
    assert_eq!(beats.len(), 5);
    assert_eq!(beats[4], BeatPos { bar: 1, beat: 0 });
}

#[test]
fn closed_hihat_chokes_open_hihat() {
    let mut rig = Rig::new();
    rig.cmd(Command::TriggerPad {
        pad: 3,
        velocity: 127,
    });
    rig.run_until(64, &silence);
    assert_eq!(rig.e.drums.active_voices(), 1);
    rig.cmd(Command::TriggerPad {
        pad: 2,
        velocity: 127,
    });
    // Choke fade is ~5 ms (240 samples); after 512 samples only the closed hat plays.
    rig.run_until(64 + 512, &silence);
    assert_eq!(rig.e.drums.active_voices(), 1);
}

// ------------------------------------------------------------------ looper

#[test]
fn free_first_loop_sets_tempo_and_plays_back() {
    let mut rig = Rig::new();
    let t1 = rig.first_loop();
    rig.run_until(t1 + BAR, &silence);

    assert!(rig.has(|e| matches!(e, Event::Loop { len: BAR, bars: 1, bpm } if close(*bpm, 120.0))));
    assert!(rig.has(|e| *e == Event::Playing(true)));
    assert_eq!(rig.track(0).unwrap().state, TrackState::Playing);
    // Auto-advance to the next empty track.
    assert_eq!(rig.selected(), Some(1));
    // Nothing is played back while the first loop is being recorded.
    assert_eq!(rig.peak_in(0, t1).1, 0.0);
    // The impulse comes back exactly one loop later.
    let (at, level) = rig.peak_in(t1, t1 + BAR);
    assert_eq!(at, t1 + 1000);
    assert!(close(level, LOOP_GAIN), "level {level}");
}

#[test]
fn recording_compensates_latency() {
    let latency = 256;
    let mut rig = Rig::with_latency(latency);
    let t0 = 6400;
    let t1 = t0 + BAR;
    rig.run_until(t0, &silence);
    rig.tap(0);
    // Played at t0 + 1000, but it reaches the input `latency` samples later.
    let input = [t0 + 1000 + latency as u64];
    rig.run_until(t1, &impulses(&input));
    rig.tap(0);
    rig.run_until(t1 + BAR, &impulses(&input));
    assert_eq!(rig.peak_in(t1, t1 + BAR).0, t1 + 1000);
}

#[test]
fn metronome_first_loop_is_quantized_to_bars() {
    let mut rig = Rig::new();
    rig.cmd(Command::Play); // bars at 0, 96000, 192000 ...
    rig.run_until(1024, &silence);
    rig.tap(0); // 1024 samples late: starts at bar 1 (late-start window)
    rig.run_until(2 * BAR + 2048, &silence);
    rig.tap(0); // slightly after bar 3: the loop ends there
    rig.run_until(2 * BAR + 4096, &silence);
    assert!(rig.has(|e| matches!(e, Event::Loop { len, bars: 2, .. } if *len == 2 * BAR)));
    assert_eq!(rig.track(0).unwrap().state, TrackState::Playing);
}

#[test]
fn next_track_waits_for_bar_then_records_one_loop() {
    let mut rig = Rig::new();
    let t1 = rig.first_loop();
    let bar = t1 + BAR; // next bar start (the loop is one bar long)

    rig.run_until(t1 + 30_016, &silence);
    rig.tap(0); // selected track 2, mid-bar: armed until the next bar
    rig.run_until(t1 + 30_080, &silence);
    assert_eq!(rig.track(1).unwrap().state, TrackState::Armed);

    rig.run_until(bar + BAR + BLOCK as u64, &impulses(&[bar + 500]));
    assert_eq!(rig.track(1).unwrap().state, TrackState::Playing);
    assert_eq!(rig.selected(), Some(2));
    // Track 2 is silent while it records...
    assert!(rig.out_at(bar + 500).abs() < 1e-6);

    rig.run_until(bar + 2 * BAR, &silence);
    // ...and plays its impulse next to track 1's one loop later.
    assert!(close(rig.out_at(bar + BAR + 500), LOOP_GAIN));
    assert!(close(rig.out_at(bar + BAR + 1000), LOOP_GAIN));
}

#[test]
fn late_press_still_records_from_the_bar_start() {
    let mut rig = Rig::new();
    let t1 = rig.first_loop();
    let bar = t1 + BAR;
    let input = [bar + 500]; // played before the pedal was pressed
    rig.run_until(bar + 2048, &impulses(&input));
    rig.tap(0); // 2048 samples (43 ms) late
    rig.run_until(bar + 2 * BAR, &impulses(&input));
    assert_eq!(rig.track(1).unwrap().state, TrackState::Playing);
    assert!(close(rig.out_at(bar + BAR + 500), LOOP_GAIN));
}

#[test]
fn overdub_adds_a_layer_and_undo_removes_it() {
    let mut rig = Rig::new();
    let t1 = rig.first_loop();
    rig.cmd(Command::SelectTrack(0));
    rig.run_until(t1 + 10_048, &silence);
    rig.tap(0);
    rig.run_until(t1 + 40_000, &impulses(&[t1 + 20_000]));
    assert_eq!(rig.track(0).unwrap().state, TrackState::Overdubbing);
    rig.tap(0);
    rig.run_until(t1 + 2 * BAR, &silence);
    assert_eq!(rig.track(0).unwrap().layers, 2);
    assert!(close(rig.out_at(t1 + BAR + 20_000), LOOP_GAIN));
    assert!(close(rig.out_at(t1 + BAR + 1000), LOOP_GAIN));

    rig.cmd(Command::Track {
        track: 0,
        action: TrackAction::Undo,
    });
    rig.run_until(t1 + 3 * BAR, &silence);
    assert_eq!(rig.track(0).unwrap().layers, 1);
    assert!(rig.out_at(t1 + 2 * BAR + 20_000).abs() < 1e-6);
    assert!(close(rig.out_at(t1 + 2 * BAR + 1000), LOOP_GAIN));
}

#[test]
fn holding_pedal_undoes_last_layer_and_longer_clears() {
    let mut rig = Rig::new();
    let t1 = rig.first_loop();
    rig.cmd(Command::SelectTrack(0));
    // Overdub once: 2 layers.
    rig.tap(0);
    rig.run_until(t1 + 9600, &silence);
    rig.tap(0);
    rig.run_until(t1 + 19_200, &silence);
    assert_eq!(rig.track(0).unwrap().layers, 2);

    // Hold 1 s: the overdub this press started is dropped and the previous one undone.
    rig.press(0);
    rig.run_until(t1 + 19_200 + SR as u64, &silence);
    rig.release(0);
    rig.run_until(t1 + 19_200 + SR as u64 + 64, &silence);
    let info = rig.track(0).unwrap();
    assert_eq!((info.state, info.layers), (TrackState::Playing, 1));

    // Hold 2.5 s: the track is cleared; it was the only one, so the loop resets.
    let now = rig.clock;
    rig.press(0);
    rig.run_until(now + 2 * SR as u64 + SR as u64 / 2, &silence);
    rig.release(0);
    rig.run_until(rig.clock + 64, &silence);
    assert_eq!(rig.track(0).unwrap().state, TrackState::Empty);
    assert!(rig.has(|e| *e == Event::LoopReset));
}

#[test]
fn clear_all_allows_a_new_free_loop() {
    let mut rig = Rig::new();
    rig.first_loop();
    rig.cmd(Command::ClearAll);
    rig.run_until(rig.clock + 64, &silence);
    assert!(rig.has(|e| *e == Event::LoopReset));
    assert_eq!(rig.selected(), Some(0));

    let t0 = rig.clock;
    rig.tap(0);
    rig.run_until(t0 + 3 * SR as u64, &silence);
    rig.tap(0);
    rig.run_until(rig.clock + 64, &silence);
    // 3 s free loop: one bar at 80 BPM.
    assert!(rig.has(|e| matches!(e, Event::Loop { len, bars: 1, .. } if *len == 3 * SR as u64)));
}

#[test]
fn stop_discards_unfinished_recording() {
    let mut rig = Rig::new();
    rig.tap(0);
    rig.run_until(4800, &silence);
    assert_eq!(rig.track(0).unwrap().state, TrackState::Recording);
    rig.cmd(Command::Stop);
    rig.run_until(4864, &silence);
    assert_eq!(rig.track(0).unwrap().state, TrackState::Empty);
    // The first-loop buffer is back: a new loop can be recorded.
    rig.tap(0);
    rig.run_until(4928, &silence);
    assert_eq!(rig.track(0).unwrap().state, TrackState::Recording);
}

#[test]
fn second_pedal_selects_next_track_and_hold_toggles_transport() {
    let mut rig = Rig::new();
    let t1 = rig.first_loop();
    assert_eq!(rig.selected(), Some(1));
    rig.tap(1);
    rig.run_until(t1 + 128, &silence);
    assert_eq!(rig.selected(), Some(2));

    rig.press(1);
    rig.run_until(t1 + 128 + SR as u64, &silence);
    rig.release(1);
    rig.run_until(rig.clock + 64, &silence);
    assert_eq!(rig.selected(), Some(2)); // hold reverts the selection
    assert_eq!(
        rig.events.iter().rev().find_map(|e| match e {
            Event::Playing(p) => Some(*p),
            _ => None,
        }),
        Some(false)
    );
}

#[test]
fn tempo_is_locked_while_a_loop_exists() {
    let mut rig = Rig::new();
    rig.first_loop();
    rig.cmd(Command::SetBpm(90.0));
    rig.run_until(rig.clock + 64, &silence);
    assert!(rig.has(|e| matches!(e, Event::Warning(_))));
    assert!(!rig.has(|e| matches!(e, Event::Bpm(b) if close(*b, 90.0))));
}

// ------------------------------------------------------------------ volume, sessions

#[test]
fn track_volume_scales_playback() {
    let mut rig = Rig::new();
    let t1 = rig.first_loop();
    rig.cmd(Command::Track {
        track: 0,
        action: TrackAction::SetVolume(0.5),
    });
    rig.run_until(t1 + 2 * BAR, &silence);
    assert_eq!(rig.track(0).unwrap().volume, 0.5);
    assert!(close(rig.out_at(t1 + BAR + 1000), LOOP_GAIN * 0.25));
}

#[test]
fn track_layer_knob_sets_volume() {
    let mut rig = Rig::new();
    rig.first_loop();
    let cc = [0xB1u8, 70, 0]; // LPD8 program 2, knob 1 to zero
    let (mut l, mut r) = ([0.0; BLOCK], [0.0; BLOCK]);
    rig.e
        .process([(0u32, &cc[..])].into_iter(), [&[], &[]], &mut l, &mut r);
    while let Some(ev) = rig.c.poll() {
        rig.events.push(ev);
    }
    assert_eq!(rig.track(0).unwrap().volume, 0.0);
}

#[test]
fn export_then_load_restores_loops() {
    let mut rig = Rig::new();
    let t1 = rig.first_loop();
    rig.cmd(Command::Export(Box::new(ExportJob::new(vec![
        ExportItem {
            track: 0,
            layer: 0,
            data: vec![0.0; BAR as usize].into_boxed_slice(),
        },
    ]))));
    // A whole loop is copied in chunks over several blocks.
    let mut job = None;
    while job.is_none() {
        rig.run_until(rig.clock + 64, &silence);
        job = rig.c.take_export();
    }
    let mut job = job.unwrap();
    assert!(job.complete);
    let data = std::mem::take(&mut job.items[0].data);
    assert_eq!(data[1000], 1.0); // raw recorded input, before any gain

    rig.cmd(Command::ClearAll);
    rig.run_until(rig.clock + 64, &silence);
    rig.cmd(Command::LoadSession(Box::new(SessionData {
        loop_len: BAR,
        bars: 1,
        samples_per_beat: BAR as f64 / 4.0,
        tracks: vec![TrackData {
            length: 1,
            input: 1,
            muted: false,
            volume: 0.5,
            layers: vec![data],
        }],
    })));
    rig.run_until(rig.clock + 64, &silence);
    let info = rig.track(0).unwrap();
    assert_eq!(
        (info.state, info.layers, info.input),
        (TrackState::Playing, 1, 1)
    );
    assert_eq!(rig.selected(), Some(1));
    assert!(
        rig.has(
            |e| matches!(e, Event::LoopLoaded { len: BAR, bars: 1, bpm } if close(*bpm, 120.0))
        )
    );

    let start = rig.clock;
    rig.cmd(Command::Play);
    rig.run_until(start + BAR, &silence);
    assert!(close(rig.out_at(start + 1000), LOOP_GAIN * 0.25));
    let _ = t1;
}

// ------------------------------------------------------------------ calibration, pads

#[test]
fn calibration_measures_loopback_delay() {
    let mut rig = Rig::new();
    rig.cmd(Command::Calibrate);
    rig.run_loopback(3 * SR as u64, 300);
    assert!(rig.has(|e| *e == Event::CalibrationStarted));
    let result = rig.events.iter().find_map(|e| match e {
        Event::Calibration(r) => Some(*r),
        _ => None,
    });
    assert!(matches!(
        result,
        Some(CalibrationResult::Measured {
            latency: 300,
            input: 0,
            ..
        })
    ));
}

#[test]
fn pad_can_be_recorded_and_replaced() {
    let mut rig = Rig::new();
    rig.cmd(Command::RecordPad(Some((5, 0))));
    let sound = |t: u64| if (2000..3000).contains(&t) { 0.5 } else { 0.0 };
    rig.run_until(2 * SR as u64, &sound);
    assert!(rig.has(|e| *e
        == Event::PadRecord {
            pad: 5,
            state: PadRecState::Recording
        }));
    assert!(rig.has(|e| *e
        == Event::PadRecord {
            pad: 5,
            state: PadRecState::Idle
        }));
    let recordings = rig.c.take_pad_recordings();
    assert_eq!(recordings.len(), 1);
    assert_eq!(recordings[0].0, 5);
    assert_eq!(recordings[0].1[480], 0.5); // after the 10 ms pre-roll

    rig.cmd(Command::SetPadSample {
        pad: 5,
        data: vec![0.5; 100].into_boxed_slice(),
    });
    rig.cmd(Command::TriggerPad {
        pad: 5,
        velocity: 127,
    });
    let at = rig.clock;
    rig.run_until(at + 64, &silence);
    // 0.5 × drum gain 0.81 × master 0.81
    assert!(close(rig.out_at(at), 0.5 * 0.81 * 0.81));
    // A second recording works too (the buffer came back).
    rig.cmd(Command::RecordPad(Some((1, 0))));
    rig.run_until(rig.clock + 64, &silence);
    assert!(rig.has(|e| *e
        == Event::PadRecord {
            pad: 1,
            state: PadRecState::Waiting
        }));
}

#[test]
fn pads_can_be_recorded_into_a_loop_without_latency_shift() {
    // With a large input latency the pad source must still land exactly in time.
    let mut rig = Rig::with_latency(512);
    rig.cmd(Command::Track {
        track: 0,
        action: TrackAction::SetInput(PAD_SOURCE as u8),
    });
    let t0 = 6400;
    let t1 = t0 + BAR;
    rig.run_until(t0, &silence);
    rig.tap(0);
    rig.run_until(t0 + 1024, &silence);
    rig.cmd(Command::TriggerPad {
        pad: 0,
        velocity: 127,
    });
    // Microphone noise on input 1 must not end up in a PAD track.
    rig.run_until(t1, &|t| if t % 97 == 0 { 0.3 } else { 0.0 });
    rig.tap(0);
    rig.run_until(t1 + BAR, &silence);
    assert_eq!(rig.track(0).unwrap().input, PAD_SOURCE as u8);
    // The loop replays the kick exactly one loop later, at the same level.
    let live = &rig.out[(t0 + 1024) as usize..(t0 + 1024 + 2000) as usize];
    let replay = &rig.out[(t1 + 1024) as usize..(t1 + 1024 + 2000) as usize];
    assert!(live.iter().any(|s| s.abs() > 0.1));
    for (a, b) in live.iter().zip(replay) {
        assert!((a - b).abs() < 1e-4, "{a} vs {b}");
    }
    // ...and nothing from the input.
    assert!(
        rig.out[(t1 + 50_000) as usize..(t1 + 90_000) as usize]
            .iter()
            .all(|s| s.abs() < 1e-6)
    );
}

// ------------------------------------------------------------------ lengths, bars, gate

#[test]
fn longer_track_records_and_repeats_over_several_base_loops() {
    let mut rig = Rig::new();
    let t1 = rig.first_loop(); // base loop: 1 bar
    rig.cmd(Command::Track {
        track: 1,
        action: TrackAction::SetLength(2),
    });
    rig.run_until(t1 + 128, &silence);
    assert_eq!(rig.track(1).unwrap().length, 2);
    assert!(rig.has(|e| *e
        == Event::NeedBuffers {
            len: 2 * BAR,
            count: looper::LONG_POOL_TARGET
        }));

    rig.run_until(t1 + 30_016, &silence);
    rig.tap(0); // selected track 2, mid-bar: waits for the next bar, then records two bars
    let bar = t1 + BAR;
    let input = [bar + 500, bar + BAR + 700];
    rig.run_until(bar + 2 * BAR + 64, &impulses(&input));
    assert_eq!(rig.track(1).unwrap().state, TrackState::Playing);
    rig.run_until(bar + 6 * BAR, &silence);
    for cycle in [2, 4] {
        let start = bar + cycle * BAR;
        assert!(close(rig.out_at(start + 500), LOOP_GAIN), "cycle {cycle}");
        assert!(close(rig.out_at(start + BAR + 700), LOOP_GAIN));
        // The phrase does not repeat every base loop.
        assert!(rig.out_at(start + BAR + 500).abs() < 1e-6);
        assert!(rig.out_at(start + 700).abs() < 1e-6);
    }
    // Track 1 (one bar) still plays every bar.
    assert!(close(rig.out_at(bar + 3 * BAR + 1000), LOOP_GAIN));
}

#[test]
fn length_can_only_change_on_an_empty_track() {
    let mut rig = Rig::new();
    rig.first_loop();
    rig.cmd(Command::Track {
        track: 0,
        action: TrackAction::SetLength(4),
    });
    rig.run_until(rig.clock + 64, &silence);
    assert_eq!(rig.track(0).unwrap().length, 1);
    assert!(rig.has(|e| matches!(e, Event::Warning(_))));
}

#[test]
fn loop_bar_count_can_be_corrected() {
    let mut rig = Rig::new();
    rig.first_loop(); // 2 s, guessed as 1 bar at 120 BPM
    rig.cmd(Command::SetLoopBars(2));
    rig.run_until(rig.clock + 64, &silence);
    assert!(rig.has(|e| matches!(e, Event::Loop { len: BAR, bars: 2, bpm } if close(*bpm, 240.0))));
    // 8 beats per loop now.
    let from = rig.events.len();
    let start = rig.clock;
    rig.run_until(start + BAR, &silence);
    let beats = rig.events[from..]
        .iter()
        .filter(|e| matches!(e, Event::Beat(_)))
        .count();
    assert_eq!(beats, 8);
}

#[test]
fn noise_gate_keeps_room_noise_out_of_recordings() {
    let mut rig = Rig::new();
    rig.cmd(Command::SetGate {
        input: 0,
        settings: GateSettings {
            enabled: true,
            threshold_db: -40.0,
        },
    });
    let t0 = 6400;
    let t1 = t0 + BAR;
    // Constant hiss at -50 dB with one loud note in the middle.
    let input = |t: u64| {
        if (t0 + 40_000..t0 + 41_000).contains(&t) {
            0.5
        } else if t.is_multiple_of(2) {
            0.003
        } else {
            -0.003
        }
    };
    rig.run_until(t0, &input);
    rig.tap(0);
    rig.run_until(t1, &input);
    rig.tap(0);
    rig.run_until(t1 + BAR, &silence);
    assert!(rig.has(|e| matches!(e, Event::Gate { input: 0, settings } if settings.enabled)));
    // The note is there...
    assert!(close(rig.out_at(t1 + 40_500), 0.5 * LOOP_GAIN));
    // ...the hiss before it is gone (the gate closes ~0.23 s after the program started,
    // i.e. ~4700 samples into this loop), and after the note's hold/release too.
    assert!(
        rig.out[(t1 + 6000) as usize..(t1 + 39_000) as usize]
            .iter()
            .all(|s| s.abs() < 1e-6)
    );
    assert!(
        rig.out[(t1 + 53_000) as usize..(t1 + 90_000) as usize]
            .iter()
            .all(|s| s.abs() < 1e-6)
    );
}

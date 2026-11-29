//! Touch-friendly GUI: looper tracks, virtual pads and pedal, transport, volumes, input
//! meters and an event log.
//!
//! Works as a virtual MIDI controller: on-screen pads (multi-touch), computer keyboard
//! and a virtual pedal send the same commands as the hardware does. Everything shown is
//! a mirror of events coming back from the engine, so hardware actions appear too.

use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use eframe::egui::{
    self, Align2, Color32, FontId, Key, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Vec2,
};
use engine::looper::{INPUTS, TRACKS, TrackAction, TrackInfo, TrackState};
use engine::midi::{PADS, PEDAL_BUTTONS};
use engine::transport::BeatPos;
use engine::{Command, Controller, Event, Param};

use crate::audio::Session;
use crate::events::{EventDescriber, state_name};

/// Pads 1-4 on the home row, 5-8 above them - the same 2×4 layout as the LPD8.
const PAD_KEYS: [Key; PADS] = [
    Key::A,
    Key::S,
    Key::D,
    Key::F,
    Key::Q,
    Key::W,
    Key::E,
    Key::R,
];
const PAD_KEY_LABELS: [&str; PADS] = ["A", "S", "D", "F", "Q", "W", "E", "R"];
const TRACK_KEYS: [Key; TRACKS] = [
    Key::Num1,
    Key::Num2,
    Key::Num3,
    Key::Num4,
    Key::Num5,
    Key::Num6,
    Key::Num7,
    Key::Num8,
];
const KEY_VELOCITY: u8 = 100;
const LOG_LINES: usize = 300;
const PAD_FLASH: Duration = Duration::from_millis(200);
const BEAT_FLASH: Duration = Duration::from_millis(150);
const PARAM_LABELS: [&str; 4] = [
    "Master (K1)",
    "Perkusja (K2)",
    "Metronom (K3)",
    "Pętle (K4)",
];

const PAD_IDLE: Color32 = Color32::from_rgb(48, 52, 60);
const PAD_HIT: Color32 = Color32::from_rgb(255, 150, 40);
const PEDAL_IDLE: Color32 = Color32::from_rgb(40, 56, 72);
const PEDAL_DOWN: Color32 = Color32::from_rgb(70, 170, 255);
const BEAT_OFF: Color32 = Color32::from_rgb(60, 60, 60);
const BEAT_ON: Color32 = Color32::from_rgb(90, 220, 120);
const DOWNBEAT_ON: Color32 = Color32::from_rgb(255, 90, 80);
const METER_OK: Color32 = Color32::from_rgb(80, 200, 110);
const METER_HOT: Color32 = Color32::from_rgb(240, 200, 60);
const METER_CLIP: Color32 = Color32::from_rgb(240, 70, 60);

fn state_color(state: TrackState) -> Color32 {
    match state {
        TrackState::Empty => Color32::from_rgb(44, 46, 52),
        TrackState::Armed => Color32::from_rgb(110, 90, 30),
        TrackState::Recording => Color32::from_rgb(170, 40, 40),
        TrackState::Playing => Color32::from_rgb(40, 110, 60),
        TrackState::Overdubbing => Color32::from_rgb(170, 90, 20),
    }
}

pub fn run(ctl: Controller, session: Session, verbose: bool) -> Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("looper")
            .with_inner_size([1180.0, 760.0])
            .with_min_inner_size([760.0, 520.0]),
        ..Default::default()
    };
    eframe::run_native(
        "looper",
        options,
        Box::new(move |_cc| Ok(Box::new(Gui::new(ctl, session, verbose)))),
    )
    .map_err(|e| anyhow!("nie udało się uruchomić GUI: {e}"))
}

#[derive(Clone, Copy)]
enum Target {
    Pad(usize),
    Pedal(usize),
}

struct Gui {
    ctl: Controller,
    session: Session,
    describer: EventDescriber,
    verbose: bool,

    // Mirror of engine state, updated from events.
    playing: bool,
    bpm: f32,
    metronome: bool,
    beat: Option<(BeatPos, Instant)>,
    pad_flash: [Option<(Instant, u8)>; PADS],
    params: [f32; Param::ALL.len()],
    pedal_down: [bool; PEDAL_BUTTONS],
    tracks: [TrackInfo; TRACKS],
    selected: usize,
    /// Loop length in samples and bars, once the first loop is closed.
    loop_info: Option<(u64, u32)>,
    loop_phase: f32,
    meters: [f32; INPUTS],
    log: VecDeque<String>,
    last_xruns: u64,
    last_xrun_log: Option<Instant>,

    // Hit-testing uses the rectangles laid out in the previous frame.
    pad_rects: [Rect; PADS],
    pedal_rects: [Rect; PEDAL_BUTTONS],
    /// Touches currently holding a pedal button (multi-touch).
    pedal_touches: Vec<(egui::TouchId, usize)>,
    mouse_pedal: Option<usize>,
    key_pedal: [bool; PEDAL_BUTTONS],
}

impl Gui {
    fn new(ctl: Controller, session: Session, verbose: bool) -> Self {
        let mut log = VecDeque::new();
        log.extend(session.connections.iter().cloned());
        log.push_back(
            "Klawiatura: A S D F / Q W E R = pady (Shift = mocniej), Enter = pedał 1, \
             N = pedał 2, 1-8 = wybór ścieżki, Backspace = cofnij, Delete = wyczyść, \
             Spacja = start/stop, M = metronom, +/- = tempo"
                .into(),
        );
        log.push_back(
            "Looper: pedał 1 nagrywa pierwszą pętlę (tap = start, tap = koniec - wyznacza tempo), \
             potem dogrywa; przytrzymanie = cofnij, długie = wyczyść. Pedał 2: następna ścieżka, \
             przytrzymanie = start/stop."
                .into(),
        );
        Gui {
            describer: EventDescriber::new(session.sample_rate, &session.pad_names),
            playing: false,
            bpm: session.bpm,
            metronome: session.metronome,
            beat: None,
            pad_flash: [None; PADS],
            params: Param::ALL.map(Param::default_value),
            pedal_down: [false; PEDAL_BUTTONS],
            tracks: [TrackInfo {
                state: TrackState::Empty,
                layers: 0,
                muted: false,
                input: 0,
            }; TRACKS],
            selected: 0,
            loop_info: None,
            loop_phase: -1.0,
            meters: [0.0; INPUTS],
            log,
            last_xruns: 0,
            last_xrun_log: None,
            pad_rects: [Rect::NOTHING; PADS],
            pedal_rects: [Rect::NOTHING; PEDAL_BUTTONS],
            pedal_touches: Vec::new(),
            mouse_pedal: None,
            key_pedal: [false; PEDAL_BUTTONS],
            ctl,
            session,
            verbose,
        }
    }

    fn send(&mut self, cmd: Command) {
        if self.ctl.send(cmd).is_err() {
            self.push_log("! kolejka poleceń pełna".into());
        }
    }

    fn track_action(&mut self, track: usize, action: TrackAction) {
        self.send(Command::Track { track, action });
    }

    fn push_log(&mut self, line: String) {
        if self.log.len() >= LOG_LINES {
            self.log.pop_front();
        }
        self.log.push_back(line);
    }

    fn poll_engine(&mut self) {
        // Meters fall back smoothly between updates.
        for m in &mut self.meters {
            *m *= 0.85;
        }
        while let Some(ev) = self.ctl.poll() {
            match ev {
                Event::Playing(on) => {
                    self.playing = on;
                    if !on {
                        self.beat = None;
                    }
                }
                Event::Bpm(bpm) => self.bpm = bpm,
                Event::Beat(b) => self.beat = Some((b, Instant::now())),
                Event::Pad { pad, velocity } if pad < PADS => {
                    self.pad_flash[pad] = Some((Instant::now(), velocity))
                }
                Event::Pedal {
                    button, pressed, ..
                } if button < PEDAL_BUTTONS => self.pedal_down[button] = pressed,
                Event::Param(p, v) => {
                    if let Some(i) = Param::ALL.iter().position(|&q| q == p) {
                        self.params[i] = v;
                    }
                }
                Event::Track { track, info } if track < TRACKS => self.tracks[track] = info,
                Event::Selected(track) => self.selected = track,
                Event::Loop { len, bars, .. } => self.loop_info = Some((len, bars)),
                Event::LoopReset => self.loop_info = None,
                Event::Meter { input, loop_phase } => {
                    self.loop_phase = loop_phase;
                    for (m, v) in self.meters.iter_mut().zip(input) {
                        *m = m.max(v);
                    }
                }
                _ => {}
            }
            if let Some(line) = self.describer.describe(&ev, self.verbose) {
                self.push_log(line);
            }
        }
        let x = self.session.xruns.load(Ordering::Relaxed);
        // Logged at most once a second; the status bar always shows the total.
        if x != self.last_xruns
            && self
                .last_xrun_log
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(1))
        {
            self.last_xruns = x;
            self.last_xrun_log = Some(Instant::now());
            self.push_log(format!("! xrun (razem {x}) - rozważ większy bufor"));
        }
    }

    fn hit(&self, pos: Pos2) -> Option<(Target, Rect)> {
        let pads = (0..PADS).map(|i| (Target::Pad(i), self.pad_rects[i]));
        let pedals = (0..PEDAL_BUTTONS).map(|i| (Target::Pedal(i), self.pedal_rects[i]));
        pads.chain(pedals).find(|(_, r)| r.contains(pos))
    }

    /// Top of a pad = loud, bottom = soft (touch screens report no pressure).
    fn velocity_at(rect: Rect, pos: Pos2) -> u8 {
        let t = ((pos.y - rect.top()) / rect.height()).clamp(0.0, 1.0);
        (127.0 - t * 87.0).round() as u8
    }

    fn press(&mut self, pos: Pos2) -> Option<usize> {
        match self.hit(pos)? {
            (Target::Pad(pad), rect) => {
                let velocity = Self::velocity_at(rect, pos);
                self.send(Command::TriggerPad { pad, velocity });
                None
            }
            (Target::Pedal(button), _) => {
                self.pedal(button, true);
                Some(button)
            }
        }
    }

    fn pedal(&mut self, button: usize, pressed: bool) {
        self.send(Command::Pedal { button, pressed });
    }

    fn toggle_play(&mut self) {
        self.send(if self.playing {
            Command::Stop
        } else {
            Command::Play
        });
    }

    fn set_metronome(&mut self, on: bool) {
        self.metronome = on;
        self.send(Command::SetMetronome(on));
    }

    fn nudge_bpm(&mut self, delta: f32) {
        self.send(Command::SetBpm((self.bpm + delta).clamp(20.0, 300.0)));
    }

    fn handle_input(&mut self, ctx: &egui::Context) {
        let events = ctx.input(|i| i.events.clone());
        // Touch screens also send emulated mouse events; use only the touch ones then.
        let had_touch = events
            .iter()
            .any(|e| matches!(e, egui::Event::Touch { .. }));
        let typing = ctx.egui_wants_keyboard_input();

        for ev in events {
            match ev {
                egui::Event::Key {
                    key,
                    pressed,
                    repeat: false,
                    modifiers,
                    ..
                } if !typing => {
                    if let Some(pad) = PAD_KEYS.iter().position(|&k| k == key) {
                        if pressed {
                            let velocity = if modifiers.shift { 127 } else { KEY_VELOCITY };
                            self.send(Command::TriggerPad { pad, velocity });
                        }
                        continue;
                    }
                    if let Some(track) = TRACK_KEYS.iter().position(|&k| k == key) {
                        if pressed {
                            self.send(Command::SelectTrack(track));
                        }
                        continue;
                    }
                    let pedal_key = match key {
                        Key::Enter => Some(0),
                        Key::N => Some(1),
                        _ => None,
                    };
                    if let Some(b) = pedal_key {
                        if pressed != self.key_pedal[b] {
                            self.key_pedal[b] = pressed;
                            self.pedal(b, pressed);
                        }
                        continue;
                    }
                    if !pressed {
                        continue;
                    }
                    match key {
                        Key::Space => self.toggle_play(),
                        Key::M => self.set_metronome(!self.metronome),
                        Key::Plus | Key::Equals => self.nudge_bpm(1.0),
                        Key::Minus => self.nudge_bpm(-1.0),
                        Key::Backspace => self.track_action(self.selected, TrackAction::Undo),
                        Key::Delete => self.track_action(self.selected, TrackAction::Clear),
                        _ => {}
                    }
                }
                egui::Event::Touch { id, phase, pos, .. } => match phase {
                    egui::TouchPhase::Start => {
                        if let Some(button) = self.press(pos) {
                            self.pedal_touches.push((id, button));
                        }
                    }
                    egui::TouchPhase::End | egui::TouchPhase::Cancel => {
                        if let Some(i) = self.pedal_touches.iter().position(|(t, _)| *t == id) {
                            let (_, button) = self.pedal_touches.remove(i);
                            self.pedal(button, false);
                        }
                    }
                    egui::TouchPhase::Move => {}
                },
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    ..
                } if !had_touch => {
                    if pressed {
                        self.mouse_pedal = self.press(pos);
                    } else if let Some(button) = self.mouse_pedal.take() {
                        self.pedal(button, false);
                    }
                }
                _ => {}
            }
        }
    }

    // ---------------------------------------------------------------- panels

    fn transport_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 14.0;
            let label = if self.playing { "Stop" } else { "Start" };
            let button = egui::Button::new(RichText::new(label).size(20.0));
            if ui.add_sized([110.0, 44.0], button).clicked() {
                self.toggle_play();
            }

            let mut bpm = self.bpm;
            let drag = egui::DragValue::new(&mut bpm)
                .range(20.0..=300.0)
                .speed(0.2)
                .fixed_decimals(1)
                .suffix(" BPM");
            // The first loop sets the tempo; it stays fixed while loops exist.
            let response = ui.add_enabled_ui(self.loop_info.is_none(), |ui| {
                ui.add_sized([110.0, 32.0], drag)
            });
            if response.inner.changed() {
                self.bpm = bpm;
                self.send(Command::SetBpm(bpm));
            }

            let mut metro = self.metronome;
            if ui.checkbox(&mut metro, "Metronom").changed() {
                self.set_metronome(metro);
            }

            self.beat_lamps(ui);

            let bar = match (self.beat, self.loop_info) {
                (Some((b, _)), Some((_, bars))) => {
                    format!("takt {}/{bars}", b.bar % bars as u64 + 1)
                }
                (Some((b, _)), None) => format!("takt {}", b.bar + 1),
                (None, _) => "takt –".into(),
            };
            ui.label(RichText::new(bar).size(20.0).monospace());

            if let Some((len, bars)) = self.loop_info {
                ui.label(
                    RichText::new(format!(
                        "pętla {bars} takt(y) · {:.2} s",
                        len as f64 / self.session.sample_rate as f64
                    ))
                    .size(16.0),
                );
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let s = &self.session;
                let ms = |samples: u32| samples as f64 * 1000.0 / s.sample_rate as f64;
                ui.label(
                    RichText::new(format!(
                        "{} Hz · bufor {} ({:.1} ms) · opóźn. {:.1} ms · xrun {}",
                        s.sample_rate,
                        s.buffer_size,
                        ms(s.buffer_size),
                        ms(s.latency),
                        s.xruns.load(Ordering::Relaxed)
                    ))
                    .weak(),
                );
            });
        });
    }

    fn beat_lamps(&self, ui: &mut egui::Ui) {
        let n = self.session.beats_per_bar.max(1);
        let d = 22.0;
        let (rect, _) = ui.allocate_exact_size(Vec2::new(n as f32 * (d + 8.0), d), Sense::hover());
        for i in 0..n {
            let center = Pos2::new(
                rect.left() + d / 2.0 + i as f32 * (d + 8.0),
                rect.center().y,
            );
            let (current, fresh) = match self.beat {
                Some((b, t)) => (b.beat == i, t.elapsed() < BEAT_FLASH),
                None => (false, false),
            };
            let on = if i == 0 { DOWNBEAT_ON } else { BEAT_ON };
            let color = match (current, fresh) {
                (true, true) => on,
                (true, false) => BEAT_OFF.lerp_to_gamma(on, 0.35),
                _ => BEAT_OFF,
            };
            ui.painter().circle_filled(center, d / 2.0, color);
        }
    }

    fn controls(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        ui.heading("Wejścia");
        for (i, level) in self.meters.iter().enumerate() {
            let (rect, _) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), 18.0), Sense::hover());
            let painter = ui.painter();
            painter.rect_filled(rect, 4.0, Color32::from_gray(35));
            // Show level in dB from -60 to 0.
            let db = 20.0 * level.max(1e-6).log10();
            let fill = ((db + 60.0) / 60.0).clamp(0.0, 1.0);
            let color = if *level >= 0.98 {
                METER_CLIP
            } else if db > -6.0 {
                METER_HOT
            } else {
                METER_OK
            };
            let mut bar = rect;
            bar.set_width(rect.width() * fill);
            painter.rect_filled(bar, 4.0, color);
            painter.text(
                rect.left_center() + Vec2::new(6.0, 0.0),
                Align2::LEFT_CENTER,
                format!("IN{}", i + 1),
                FontId::monospace(12.0),
                Color32::WHITE,
            );
            ui.add_space(4.0);
        }

        ui.add_space(10.0);
        ui.heading("Głośność");
        ui.spacing_mut().slider_width = ui.available_width();
        for (i, label) in PARAM_LABELS.iter().enumerate() {
            ui.label(*label);
            let mut v = self.params[i];
            let slider = egui::Slider::new(&mut v, 0.0..=1.0).show_value(false);
            if ui.add_sized([ui.available_width(), 24.0], slider).changed() {
                self.params[i] = v;
                self.send(Command::SetParam(Param::ALL[i], v));
            }
        }

        ui.add_space(10.0);
        ui.heading("Pedał");
        const PEDAL_LABELS: [&str; PEDAL_BUTTONS] =
            ["1  nagraj / dogrywaj  (Enter)", "2  następna ścieżka  (N)"];
        for (b, label) in PEDAL_LABELS.iter().enumerate() {
            let (rect, _) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), 64.0), Sense::hover());
            self.pedal_rects[b] = rect;
            let fill = if self.pedal_down[b] {
                PEDAL_DOWN
            } else {
                PEDAL_IDLE
            };
            let painter = ui.painter();
            painter.rect_filled(rect, 10.0, fill);
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                label,
                FontId::proportional(16.0),
                Color32::WHITE,
            );
            ui.add_space(6.0);
        }

        ui.add_space(10.0);
        if ui
            .add_sized(
                [ui.available_width(), 36.0],
                egui::Button::new("Wyczyść wszystko"),
            )
            .clicked()
        {
            self.send(Command::ClearAll);
        }
    }

    fn tracks_view(&mut self, ui: &mut egui::Ui, area: Rect) {
        let gap = 10.0;
        let cols = 4;
        let rows = TRACKS.div_ceil(cols);
        let cell = Vec2::new(
            (area.width() - (cols - 1) as f32 * gap) / cols as f32,
            (area.height() - (rows - 1) as f32 * gap) / rows as f32,
        );
        for tr in 0..TRACKS {
            let (row, col) = (tr / cols, tr % cols);
            let min =
                area.min + Vec2::new(col as f32 * (cell.x + gap), row as f32 * (cell.y + gap));
            self.track_tile(ui, tr, Rect::from_min_size(min, cell));
        }
    }

    fn track_tile(&mut self, ui: &mut egui::Ui, tr: usize, rect: Rect) {
        let info = self.tracks[tr];
        let selected = self.selected == tr;

        // Tapping the tile selects the track (buttons on top of it take precedence).
        let body = ui.interact(rect, ui.make_persistent_id(("track", tr)), Sense::click());
        if body.clicked() {
            self.send(Command::SelectTrack(tr));
        }

        let painter = ui.painter().clone();
        let mut fill = state_color(info.state);
        if info.muted {
            fill = fill.lerp_to_gamma(Color32::from_gray(30), 0.6);
        }
        painter.rect_filled(rect, 10.0, fill);
        let border = if selected {
            Stroke::new(3.0, Color32::WHITE)
        } else {
            Stroke::new(1.0, Color32::from_gray(80))
        };
        painter.rect_stroke(rect, 10.0, border, StrokeKind::Inside);

        let pad = 8.0;
        let inner = rect.shrink(pad);
        let mut title = format!("{}  {}", tr + 1, state_name(info.state));
        if info.layers > 1 {
            title.push_str(&format!("  ×{}", info.layers));
        }
        if info.muted {
            title.push_str("  (mute)");
        }
        painter.text(
            inner.left_top(),
            Align2::LEFT_TOP,
            title,
            FontId::proportional(17.0),
            Color32::WHITE,
        );

        // Input selector in the top-right corner.
        let in_rect = Rect::from_min_size(
            inner.right_top() - Vec2::new(46.0, 0.0),
            Vec2::new(46.0, 24.0),
        );
        let in_label = format!("IN{}", info.input + 1);
        if ui
            .put(
                in_rect,
                egui::Button::new(RichText::new(in_label).monospace()),
            )
            .clicked()
        {
            let next = (info.input + 1) % INPUTS as u8;
            self.track_action(tr, TrackAction::SetInput(next));
        }

        // Loop position.
        let playing = matches!(info.state, TrackState::Playing | TrackState::Overdubbing);
        let bar_rect = Rect::from_min_max(
            Pos2::new(inner.left(), inner.bottom() - 40.0),
            Pos2::new(inner.right(), inner.bottom() - 34.0),
        );
        painter.rect_filled(bar_rect, 2.0, Color32::from_black_alpha(90));
        if playing && self.loop_phase >= 0.0 {
            let mut done = bar_rect;
            done.set_width(bar_rect.width() * self.loop_phase);
            painter.rect_filled(done, 2.0, Color32::from_white_alpha(170));
        }

        // Buttons.
        let main = match info.state {
            TrackState::Empty => "Nagraj",
            TrackState::Armed => "Anuluj",
            TrackState::Recording if self.loop_info.is_none() => "Zamknij",
            TrackState::Recording => "…",
            TrackState::Playing => "Dogrywaj",
            TrackState::Overdubbing => "Koniec",
        };
        // Main action: a large button in the middle of the tile.
        let main_rect = Rect::from_min_max(
            Pos2::new(inner.left(), inner.top() + 30.0),
            Pos2::new(
                inner.right(),
                (inner.bottom() - 46.0).max(inner.top() + 50.0),
            ),
        );
        let main_enabled = info.state != TrackState::Recording || self.loop_info.is_none();
        let main_button =
            egui::Button::new(RichText::new(main).size(18.0)).fill(Color32::from_black_alpha(70));
        if ui
            .put(main_rect, |ui: &mut egui::Ui| {
                ui.add_enabled(main_enabled, main_button)
            })
            .clicked()
        {
            self.track_action(tr, TrackAction::Tap);
        }

        let buttons: [(&str, TrackAction, bool); 3] = [
            ("Cofnij", TrackAction::Undo, info.layers > 1),
            ("Czyść", TrackAction::Clear, info.state != TrackState::Empty),
            (
                if info.muted { "Włącz" } else { "Mute" },
                TrackAction::ToggleMute,
                true,
            ),
        ];
        let row = Rect::from_min_max(
            Pos2::new(inner.left(), inner.bottom() - 28.0),
            inner.right_bottom(),
        );
        let n = buttons.len() as f32;
        let w = (row.width() - (n - 1.0) * 4.0) / n;
        for (i, (label, action, enabled)) in buttons.into_iter().enumerate() {
            let r = Rect::from_min_size(
                row.min + Vec2::new(i as f32 * (w + 4.0), 0.0),
                Vec2::new(w, row.height()),
            );
            let button = egui::Button::new(label).wrap_mode(egui::TextWrapMode::Truncate);
            if ui
                .put(r, |ui: &mut egui::Ui| ui.add_enabled(enabled, button))
                .clicked()
            {
                self.track_action(tr, action);
            }
        }
    }

    fn pads_view(&mut self, ui: &mut egui::Ui, area: Rect) {
        let gap = 10.0;
        let cell = Vec2::new(
            (area.width() - 3.0 * gap) / 4.0,
            (area.height() - gap) / 2.0,
        );
        let painter = ui.painter();
        for (pad, key_label) in PAD_KEY_LABELS.iter().enumerate() {
            // Bottom row: pads 1-4, top row: pads 5-8.
            let row = if pad < 4 { 1.0 } else { 0.0 };
            let col = (pad % 4) as f32;
            let min = area.min + Vec2::new(col * (cell.x + gap), row * (cell.y + gap));
            let rect = Rect::from_min_size(min, cell);
            self.pad_rects[pad] = rect;

            let glow = self.pad_flash[pad]
                .map(|(t, vel)| {
                    let left = 1.0 - t.elapsed().as_secs_f32() / PAD_FLASH.as_secs_f32();
                    left.max(0.0) * (0.35 + 0.65 * vel as f32 / 127.0)
                })
                .unwrap_or(0.0);
            painter.rect_filled(rect, 12.0, PAD_IDLE.lerp_to_gamma(PAD_HIT, glow));
            painter.rect_stroke(
                rect,
                12.0,
                Stroke::new(1.0, Color32::from_gray(90)),
                StrokeKind::Inside,
            );
            let size = (cell.y * 0.3).clamp(16.0, 48.0);
            painter.text(
                rect.center() - Vec2::new(0.0, size * 0.35),
                Align2::CENTER_CENTER,
                format!("{}", pad + 1),
                FontId::proportional(size),
                Color32::WHITE,
            );
            painter.text(
                rect.center() + Vec2::new(0.0, size * 0.55),
                Align2::CENTER_CENTER,
                self.session.pad_names[pad],
                FontId::proportional((size * 0.45).max(13.0)),
                Color32::from_gray(210),
            );
            painter.text(
                rect.right_top() + Vec2::new(-10.0, 8.0),
                Align2::RIGHT_TOP,
                *key_label,
                FontId::monospace(14.0),
                Color32::from_gray(140),
            );
        }
    }

    fn log_view(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .stick_to_bottom(true)
            .auto_shrink(false)
            .show(ui, |ui| {
                for line in &self.log {
                    ui.monospace(line);
                }
            });
    }
}

impl eframe::App for Gui {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll_engine();
        self.handle_input(&ctx);

        egui::Panel::top("transport").show(ui, |ui| {
            ui.add_space(6.0);
            self.transport_bar(ui);
            ui.add_space(6.0);
        });
        egui::Panel::bottom("log")
            .resizable(true)
            .default_size(130.0)
            .show(ui, |ui| self.log_view(ui));
        egui::Panel::right("controls")
            .default_size(240.0)
            .show(ui, |ui| self.controls(ui));
        egui::CentralPanel::default().show(ui, |ui| {
            let area = ui.available_rect_before_wrap();
            let split = area.top() + area.height() * 0.5;
            let tracks = Rect::from_min_max(area.min, Pos2::new(area.right(), split - 6.0));
            let pads = Rect::from_min_max(Pos2::new(area.left(), split + 6.0), area.max);
            self.tracks_view(ui, tracks);
            self.pads_view(ui, pads);
            ui.allocate_rect(area, Sense::hover());
        });

        // Keep animating and draining engine events even without input.
        ctx.request_repaint_after(Duration::from_millis(16));
    }
}

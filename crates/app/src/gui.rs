//! Touch-friendly GUI: looper tracks, virtual pads and pedal, transport, volumes, input
//! meters, sessions, calibration, pad sample editing and an event log.
//!
//! Works as a virtual MIDI controller: on-screen pads (multi-touch), computer keyboard
//! and a virtual pedal send the same commands as the hardware does. Everything shown is
//! a mirror of events coming back from the engine, so hardware actions appear too.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use eframe::egui::{
    self, Align2, Color32, FontId, Key, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Vec2,
};
use engine::looper::{INPUTS, SOURCES, TRACKS, TrackAction, TrackState};
use engine::midi::{KnobTarget, PADS, PEDAL_BUTTONS};
use engine::padrec::PadRecState;
use engine::{Command, Event, Param, gate};

use crate::audiofile;
use crate::control::App;
use crate::events::{source_name, state_name};
use crate::sessions;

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
const PARAM_LABELS: [&str; 4] = ["Master", "Perkusja", "Metronom", "Pętle"];

const PAD_IDLE: Color32 = Color32::from_rgb(48, 52, 60);
const PAD_CUSTOM: Color32 = Color32::from_rgb(44, 56, 74);
const PAD_HIT: Color32 = Color32::from_rgb(255, 150, 40);
const PAD_EDIT: Color32 = Color32::from_rgb(120, 200, 255);
const PEDAL_IDLE: Color32 = Color32::from_rgb(40, 56, 72);
const PEDAL_DOWN: Color32 = Color32::from_rgb(70, 170, 255);
const BEAT_OFF: Color32 = Color32::from_rgb(60, 60, 60);
const BEAT_ON: Color32 = Color32::from_rgb(90, 220, 120);
const DOWNBEAT_ON: Color32 = Color32::from_rgb(255, 90, 80);
const METER_OK: Color32 = Color32::from_rgb(80, 200, 110);
const METER_HOT: Color32 = Color32::from_rgb(240, 200, 60);
const METER_CLIP: Color32 = Color32::from_rgb(240, 70, 60);
const METER_FLOOR_DB: f32 = -80.0;
/// Width of the right-hand control panel.
const CONTROLS_WIDTH: f32 = 250.0;
/// Track lengths offered on a tile, as multiples of the base loop.
const LENGTHS: [u32; 6] = [1, 2, 3, 4, 6, 8];

fn state_color(state: TrackState) -> Color32 {
    match state {
        TrackState::Empty => Color32::from_rgb(44, 46, 52),
        TrackState::Armed => Color32::from_rgb(110, 90, 30),
        TrackState::Recording => Color32::from_rgb(170, 40, 40),
        TrackState::Playing => Color32::from_rgb(40, 110, 60),
        TrackState::Overdubbing => Color32::from_rgb(170, 90, 20),
    }
}

pub fn run(app: App) -> Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("looper")
            .with_inner_size([1180.0, 800.0])
            .with_min_inner_size([800.0, 560.0]),
        ..Default::default()
    };
    eframe::run_native(
        "looper",
        options,
        Box::new(move |_cc| Ok(Box::new(Gui::new(app)))),
    )
    .map_err(|e| anyhow!("nie udało się uruchomić GUI: {e}"))
}

#[derive(Clone, Copy)]
enum Target {
    Pad(usize),
    Pedal(usize),
}

struct Gui {
    app: App,
    log: VecDeque<String>,
    pad_flash: [Option<(Instant, u8)>; PADS],
    pedal_down: [bool; PEDAL_BUTTONS],

    // Hit-testing uses the rectangles laid out in the previous frame.
    pad_rects: [Rect; PADS],
    pedal_rects: [Rect; PEDAL_BUTTONS],
    /// Touches currently holding a pedal button (multi-touch).
    pedal_touches: Vec<(egui::TouchId, usize)>,
    mouse_pedal: Option<usize>,
    key_pedal: [bool; PEDAL_BUTTONS],

    /// Pad edit mode: touching a pad opens its editor.
    edit_pads: bool,
    pad_editor: Option<usize>,
    sample_files: Vec<PathBuf>,
    sessions_open: bool,
    session_input: String,
    session_path: String,
    session_list: Vec<String>,
    calibration_open: bool,
}

impl Gui {
    fn new(app: App) -> Self {
        let mut gui = Gui {
            app,
            log: VecDeque::new(),
            pad_flash: [None; PADS],
            pedal_down: [false; PEDAL_BUTTONS],
            pad_rects: [Rect::NOTHING; PADS],
            pedal_rects: [Rect::NOTHING; PEDAL_BUTTONS],
            pedal_touches: Vec::new(),
            mouse_pedal: None,
            key_pedal: [false; PEDAL_BUTTONS],
            edit_pads: false,
            pad_editor: None,
            sample_files: Vec::new(),
            sessions_open: false,
            session_input: String::new(),
            session_path: String::new(),
            session_list: Vec::new(),
            calibration_open: false,
        };
        gui.push_log(
            "Klawiatura: A S D F / Q W E R = pady (Shift = mocniej), Enter = pedał 1, \
             N = pedał 2, 1-8 = wybór ścieżki, Backspace = cofnij, Delete = wyczyść, \
             Spacja = start/stop, M = metronom, +/- = tempo"
                .into(),
        );
        gui.push_log(
            "Looper: pedał 1 nagrywa pierwszą pętlę (tap = start, tap = koniec - wyznacza tempo), \
             potem dogrywa; przytrzymanie = cofnij, długie = wyczyść. Pedał 2: następna ścieżka, \
             przytrzymanie = start/stop."
                .into(),
        );
        gui
    }

    fn send(&mut self, cmd: Command) {
        self.app.send(cmd);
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
        self.app.mirror.decay_meters();
        let (flash, pedal) = (&mut self.pad_flash, &mut self.pedal_down);
        self.app.update(|ev| match *ev {
            Event::Pad { pad, velocity } if pad < PADS => {
                flash[pad] = Some((Instant::now(), velocity));
            }
            Event::Pedal {
                button, pressed, ..
            } if button < PEDAL_BUTTONS => pedal[button] = pressed,
            _ => {}
        });
        for line in self.app.take_log() {
            self.push_log(line);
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
                if self.edit_pads {
                    self.open_pad_editor(pad);
                }
                None
            }
            (Target::Pedal(button), _) => {
                self.pedal(button, true);
                Some(button)
            }
        }
    }

    fn open_pad_editor(&mut self, pad: usize) {
        if self.pad_editor.is_none() {
            self.sample_files = audiofile::list_wavs(&self.app.samples_dir);
        }
        self.pad_editor = Some(pad);
    }

    fn pedal(&mut self, button: usize, pressed: bool) {
        self.send(Command::Pedal { button, pressed });
    }

    fn toggle_play(&mut self) {
        self.send(if self.app.mirror.playing {
            Command::Stop
        } else {
            Command::Play
        });
    }

    fn set_metronome(&mut self, on: bool) {
        self.send(Command::SetMetronome(on));
    }

    fn nudge_bpm(&mut self, delta: f32) {
        let bpm = (self.app.mirror.bpm + delta).clamp(20.0, 300.0);
        self.send(Command::SetBpm(bpm));
    }

    fn handle_input(&mut self, ctx: &egui::Context) {
        let events = ctx.input(|i| i.events.clone());
        // Touch screens also send emulated mouse events; use only the touch ones then.
        let had_touch = events
            .iter()
            .any(|e| matches!(e, egui::Event::Touch { .. }));
        let typing = ctx.egui_wants_keyboard_input();
        // Pads and pedal live on the background layer; windows above them win.
        let on_background = |pos: Pos2| {
            ctx.layer_id_at(pos)
                .is_none_or(|l| l.order == egui::Order::Background)
        };

        for ev in events {
            match ev {
                egui::Event::Key {
                    key,
                    pressed,
                    repeat: false,
                    modifiers,
                    ..
                } if !typing => {
                    if modifiers.command && matches!(key, Key::S | Key::O) {
                        if pressed {
                            self.open_sessions();
                        }
                        continue;
                    }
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
                    let selected = self.app.mirror.selected;
                    match key {
                        Key::Space => self.toggle_play(),
                        Key::M => self.set_metronome(!self.app.mirror.metronome),
                        Key::Plus | Key::Equals => self.nudge_bpm(1.0),
                        Key::Minus => self.nudge_bpm(-1.0),
                        Key::Backspace => self.track_action(selected, TrackAction::Undo),
                        Key::Delete => self.track_action(selected, TrackAction::Clear),
                        _ => {}
                    }
                }
                egui::Event::Touch { id, phase, pos, .. } => match phase {
                    egui::TouchPhase::Start if on_background(pos) => {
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
                    _ => {}
                },
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    ..
                } if !had_touch => {
                    if pressed {
                        if on_background(pos) {
                            self.mouse_pedal = self.press(pos);
                        }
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
            ui.spacing_mut().item_spacing.x = 12.0;
            let m = &self.app.mirror;
            let label = if m.playing { "Stop" } else { "Start" };
            let button = egui::Button::new(RichText::new(label).size(20.0));
            if ui.add_sized([100.0, 44.0], button).clicked() {
                self.toggle_play();
            }

            let mut bpm = self.app.mirror.bpm;
            let drag = egui::DragValue::new(&mut bpm)
                .range(20.0..=300.0)
                .speed(0.2)
                .fixed_decimals(1)
                .suffix(" BPM");
            // The first loop sets the tempo; it stays fixed while loops exist.
            let response = ui.add_enabled_ui(self.app.mirror.loop_info.is_none(), |ui| {
                ui.add_sized([100.0, 32.0], drag)
            });
            if response.inner.changed() {
                self.send(Command::SetBpm(bpm));
            }

            let mut metro = self.app.mirror.metronome;
            if ui.checkbox(&mut metro, "Metronom").changed() {
                self.set_metronome(metro);
            }

            self.beat_lamps(ui);

            let m = &self.app.mirror;
            let bar = match (m.beat, m.loop_info) {
                (Some((b, _)), Some((_, bars))) => {
                    format!("takt {}/{bars}", b.bar % bars as u64 + 1)
                }
                (Some((b, _)), None) => format!("takt {}", b.bar + 1),
                (None, _) => "takt –".into(),
            };
            ui.label(RichText::new(bar).size(20.0).monospace());

            if let Some((len, bars)) = m.loop_info {
                ui.label(
                    RichText::new(format!(
                        "pętla {bars} takt(y) · {:.2} s",
                        len as f64 / self.app.audio.sample_rate as f64
                    ))
                    .size(15.0),
                );
                // Correct a wrong bar-count guess: the audio stays, tempo changes.
                if ui
                    .add_enabled(bars > 1, egui::Button::new("÷2"))
                    .on_hover_text("pętla ma o połowę mniej taktów (tempo ÷2)")
                    .clicked()
                {
                    self.send(Command::SetLoopBars(bars / 2));
                }
                if ui
                    .button("×2")
                    .on_hover_text("pętla ma dwa razy więcej taktów (tempo ×2)")
                    .clicked()
                {
                    self.send(Command::SetLoopBars(bars * 2));
                }
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let a = &self.app.audio;
                let ms = |samples: u32| samples as f64 * 1000.0 / a.sample_rate as f64;
                ui.label(
                    RichText::new(format!(
                        "{} Hz · bufor {} ({:.1} ms) · opóźn. {:.1} ms · xrun {}",
                        a.sample_rate,
                        a.buffer_size,
                        ms(a.buffer_size),
                        ms(a.latency),
                        a.xruns.load(Ordering::Relaxed)
                    ))
                    .weak(),
                );
            });
        });
    }

    fn beat_lamps(&self, ui: &mut egui::Ui) {
        let n = self.app.audio.beats_per_bar.max(1);
        let d = 22.0;
        let (rect, _) = ui.allocate_exact_size(Vec2::new(n as f32 * (d + 8.0), d), Sense::hover());
        for i in 0..n {
            let center = Pos2::new(
                rect.left() + d / 2.0 + i as f32 * (d + 8.0),
                rect.center().y,
            );
            let (current, fresh) = match self.app.mirror.beat {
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
        for i in 0..INPUTS {
            let level = self.app.mirror.meters[i];
            let gate = self.app.mirror.gates[i];
            let (rect, _) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), 18.0), Sense::hover());
            let painter = ui.painter();
            painter.rect_filled(rect, 4.0, Color32::from_gray(35));
            // Level in dB from METER_FLOOR_DB to 0.
            let to_x = |db: f32| ((db - METER_FLOOR_DB) / -METER_FLOOR_DB).clamp(0.0, 1.0);
            let db = 20.0 * level.max(1e-6).log10();
            let fill = to_x(db);
            let color = if level >= 0.98 {
                METER_CLIP
            } else if db > -6.0 {
                METER_HOT
            } else {
                METER_OK
            };
            let mut bar = rect;
            bar.set_width(rect.width() * fill);
            painter.rect_filled(bar, 4.0, color);
            if gate.enabled {
                // Gate threshold marker; greyed out bar text while the gate is closed.
                let x = rect.left() + rect.width() * to_x(gate.threshold_db);
                painter.line_segment(
                    [Pos2::new(x, rect.top()), Pos2::new(x, rect.bottom())],
                    Stroke::new(2.0, Color32::WHITE),
                );
            }
            let open = self.app.mirror.gate_open[i];
            painter.text(
                rect.left_center() + Vec2::new(6.0, 0.0),
                Align2::LEFT_CENTER,
                format!("IN{}{}", i + 1, if open { "" } else { " (bramka)" }),
                FontId::monospace(12.0),
                if open {
                    Color32::WHITE
                } else {
                    Color32::from_gray(140)
                },
            );
            ui.horizontal(|ui| {
                let mut settings = gate;
                let mut changed = ui.checkbox(&mut settings.enabled, "bramka").changed();
                // Fixed width: a width derived from the panel would make the panel grow.
                ui.spacing_mut().slider_width = CONTROLS_WIDTH - 150.0;
                changed |= ui
                    .add_enabled(
                        settings.enabled,
                        egui::Slider::new(
                            &mut settings.threshold_db,
                            gate::MIN_THRESHOLD_DB..=gate::MAX_THRESHOLD_DB,
                        )
                        .suffix(" dB")
                        .fixed_decimals(0),
                    )
                    .changed();
                if changed {
                    self.app.mirror.gates[i] = settings;
                    self.send(Command::SetGate { input: i, settings });
                }
            });
            ui.add_space(4.0);
        }

        ui.add_space(8.0);
        ui.heading("Głośność");
        ui.spacing_mut().slider_width = CONTROLS_WIDTH - 30.0;
        for (i, label) in PARAM_LABELS.iter().enumerate() {
            let knob = self.app.knob_label(KnobTarget::Param(Param::ALL[i]));
            ui.label(format!("{label}{knob}"));
            let mut v = self.app.mirror.params[i];
            let slider = egui::Slider::new(&mut v, 0.0..=1.0).show_value(false);
            if ui.add_sized([ui.available_width(), 22.0], slider).changed() {
                self.app.mirror.params[i] = v;
                self.send(Command::SetParam(Param::ALL[i], v));
            }
        }

        ui.add_space(8.0);
        ui.heading("Pedał");
        const PEDAL_LABELS: [&str; PEDAL_BUTTONS] =
            ["1  nagraj / dogrywaj  (Enter)", "2  następna ścieżka  (N)"];
        for (b, label) in PEDAL_LABELS.iter().enumerate() {
            let (rect, _) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), 56.0), Sense::hover());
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
                FontId::proportional(15.0),
                Color32::WHITE,
            );
            ui.add_space(6.0);
        }

        ui.add_space(8.0);
        let full = [ui.available_width(), 32.0];
        let edit_label = if self.edit_pads {
            "Edycja padów: WŁ"
        } else {
            "Edytuj pady…"
        };
        if ui
            .add_sized(full, egui::Button::new(edit_label).selected(self.edit_pads))
            .clicked()
        {
            self.edit_pads = !self.edit_pads;
            if !self.edit_pads {
                self.pad_editor = None;
            }
        }
        let session = self.app.session_name.as_deref().unwrap_or("bez nazwy");
        ui.label(format!("Sesja: {session}"));
        ui.horizontal(|ui| {
            let half = [(full[0] - ui.spacing().item_spacing.x) / 2.0, full[1]];
            if ui
                .add_sized(half, egui::Button::new("Zapisz sesję…"))
                .on_hover_text("Ctrl+S")
                .clicked()
            {
                self.open_sessions();
            }
            if ui
                .add_sized(half, egui::Button::new("Otwórz sesję…"))
                .on_hover_text("Ctrl+O")
                .clicked()
            {
                self.open_sessions();
            }
        });
        if ui
            .add_sized(full, egui::Button::new("Kalibracja opóźnienia…"))
            .clicked()
        {
            self.calibration_open = true;
        }
        if ui
            .add_sized(full, egui::Button::new("Wyczyść wszystko"))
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
        let info = self.app.mirror.tracks[tr];
        let selected = self.app.mirror.selected == tr;
        let has_loop = self.app.mirror.loop_info.is_some();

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

        let inner = rect.shrink(8.0);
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
            FontId::proportional(16.0),
            Color32::WHITE,
        );

        // Input selector in the top-right corner, track length left of it.
        let in_rect = Rect::from_min_size(
            inner.right_top() - Vec2::new(46.0, 0.0),
            Vec2::new(46.0, 22.0),
        );
        let len_rect = in_rect.translate(Vec2::new(-52.0, 0.0));
        let len_label = match self.app.mirror.loop_info {
            Some((_, bars)) => format!("{}t", bars * info.length),
            None => format!("×{}", info.length),
        };
        let len_button = egui::Button::new(RichText::new(len_label).monospace());
        let response = ui
            .put(len_rect, |ui: &mut egui::Ui| {
                ui.add_enabled(info.state == TrackState::Empty, len_button)
            })
            .on_hover_text("długość ścieżki w taktach (wielokrotność pętli bazowej)");
        if response.clicked() {
            let i = LENGTHS.iter().position(|&l| l == info.length).unwrap_or(0);
            let next = LENGTHS[(i + 1) % LENGTHS.len()];
            self.track_action(tr, TrackAction::SetLength(next));
        }
        // Recording source: IN1 → IN2 → PAD (the pads/drums played live).
        let in_label = source_name(info.input);
        if ui
            .put(
                in_rect,
                egui::Button::new(RichText::new(in_label).monospace()),
            )
            .clicked()
        {
            let next = (info.input + 1) % SOURCES as u8;
            self.track_action(tr, TrackAction::SetInput(next));
        }

        // Layout from the bottom: buttons, volume, loop position; main action fills the rest.
        let buttons_row = Rect::from_min_max(
            Pos2::new(inner.left(), inner.bottom() - 26.0),
            inner.right_bottom(),
        );
        let volume_row = Rect::from_min_max(
            Pos2::new(inner.left(), buttons_row.top() - 24.0),
            Pos2::new(inner.right(), buttons_row.top() - 4.0),
        );
        let phase_row = Rect::from_min_max(
            Pos2::new(inner.left(), volume_row.top() - 8.0),
            Pos2::new(inner.right(), volume_row.top() - 3.0),
        );
        let main_rect = Rect::from_min_max(
            Pos2::new(inner.left(), inner.top() + 26.0),
            Pos2::new(
                inner.right(),
                (phase_row.top() - 6.0).max(inner.top() + 50.0),
            ),
        );

        let main = match info.state {
            TrackState::Empty => "Nagraj",
            TrackState::Armed => "Anuluj",
            TrackState::Recording if !has_loop => "Zamknij pętlę",
            TrackState::Recording => "…",
            TrackState::Playing => "Dogrywaj",
            TrackState::Overdubbing => "Koniec dogrywki",
        };
        let main_enabled = info.state != TrackState::Recording || !has_loop;
        let main_button =
            egui::Button::new(RichText::new(main).size(17.0)).fill(Color32::from_black_alpha(70));
        if ui
            .put(main_rect, |ui: &mut egui::Ui| {
                ui.add_enabled(main_enabled, main_button)
            })
            .clicked()
        {
            self.track_action(tr, TrackAction::Tap);
        }

        painter.rect_filled(phase_row, 2.0, Color32::from_black_alpha(90));
        let playing = matches!(info.state, TrackState::Playing | TrackState::Overdubbing);
        if let (true, Some(phase)) = (playing, self.app.mirror.track_phase(tr)) {
            let mut done = phase_row;
            done.set_width(phase_row.width() * phase);
            painter.rect_filled(done, 2.0, Color32::from_white_alpha(170));
        }

        // Knob that controls this track's volume, shown left of the slider.
        let knob = self
            .app
            .knobs
            .iter()
            .position(|&k| k == KnobTarget::TrackVolume(tr));
        let mut slider_row = volume_row;
        if let Some(k) = knob {
            painter.text(
                volume_row.left_center(),
                Align2::LEFT_CENTER,
                format!("K{}", k + 1),
                FontId::monospace(12.0),
                Color32::from_gray(200),
            );
            slider_row.min.x += 24.0;
        }
        let mut volume = info.volume;
        let slider = egui::Slider::new(&mut volume, 0.0..=1.0)
            .show_value(false)
            .text("");
        if ui
            .put(slider_row, |ui: &mut egui::Ui| {
                ui.spacing_mut().slider_width = slider_row.width();
                ui.add(slider)
            })
            .on_hover_text("głośność ścieżki")
            .changed()
        {
            self.app.mirror.tracks[tr].volume = volume;
            self.track_action(tr, TrackAction::SetVolume(volume));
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
        let n = buttons.len() as f32;
        let w = (buttons_row.width() - (n - 1.0) * 4.0) / n;
        for (i, (label, action, enabled)) in buttons.into_iter().enumerate() {
            let r = Rect::from_min_size(
                buttons_row.min + Vec2::new(i as f32 * (w + 4.0), 0.0),
                Vec2::new(w, buttons_row.height()),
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
        let recording = self.app.mirror.pad_record;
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
            let base = if self.app.pads.custom(pad).is_some() {
                PAD_CUSTOM
            } else {
                PAD_IDLE
            };
            painter.rect_filled(rect, 12.0, base.lerp_to_gamma(PAD_HIT, glow));
            let stroke = match recording {
                Some((p, PadRecState::Recording)) if p == pad => Stroke::new(4.0, METER_CLIP),
                Some((p, _)) if p == pad => Stroke::new(4.0, METER_HOT),
                _ if self.pad_editor == Some(pad) => Stroke::new(3.0, PAD_EDIT),
                _ if self.edit_pads => Stroke::new(1.5, PAD_EDIT.gamma_multiply(0.6)),
                _ => Stroke::new(1.0, Color32::from_gray(90)),
            };
            painter.rect_stroke(rect, 12.0, stroke, StrokeKind::Inside);
            let size = (cell.y * 0.3).clamp(16.0, 46.0);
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
                self.app.pads.name(pad),
                FontId::proportional((size * 0.42).max(13.0)),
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

    // ---------------------------------------------------------------- windows

    fn open_sessions(&mut self) {
        self.session_list = self.app.sessions.list();
        if self.session_input.is_empty() {
            self.session_input = self
                .app
                .session_name
                .clone()
                .unwrap_or_else(sessions::default_name);
        }
        self.sessions_open = true;
    }

    fn sessions_window(&mut self, ctx: &egui::Context) {
        let mut open = self.sessions_open;
        egui::Window::new("Sesje: zapis i otwieranie")
            .open(&mut open)
            .collapsible(false)
            .default_width(380.0)
            .show(ctx, |ui| {
                ui.label(format!("Katalog: {}", self.app.sessions.dir().display()));
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.session_input)
                            .hint_text("nazwa sesji")
                            .desired_width(220.0),
                    );
                    let busy = self.app.sessions.busy();
                    if ui.add_enabled(!busy, egui::Button::new("Zapisz")).clicked() {
                        let name = self.session_input.clone();
                        self.app.save_session(&name);
                    }
                    if busy {
                        ui.spinner();
                    }
                });
                ui.label(
                    RichText::new(
                        "Zapisuje pętle (z warstwami), sample padów, głośności i tempo. \
                         Nagrania w toku są pomijane.",
                    )
                    .weak(),
                );
                ui.separator();
                ui.horizontal(|ui| {
                    ui.strong("Otwórz zapisaną sesję");
                    if ui.small_button("Odśwież").clicked() {
                        self.session_list = self.app.sessions.list();
                    }
                });
                egui::ScrollArea::vertical()
                    .max_height(300.0)
                    .show(ui, |ui| {
                        if self.session_list.is_empty() {
                            ui.label("brak");
                        }
                        let mut load = None;
                        for name in &self.session_list {
                            ui.horizontal(|ui| {
                                if ui.button("Wczytaj").clicked() {
                                    load = Some(name.clone());
                                }
                                ui.label(name);
                            });
                        }
                        if let Some(name) = load {
                            self.session_input = name.clone();
                            self.app.load_session(&name);
                        }
                    });
                ui.add_space(4.0);
                ui.label("…albo z innego katalogu (pełna ścieżka do katalogu sesji):");
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.session_path)
                            .hint_text("/media/pendrive/moja-sesja")
                            .desired_width(250.0),
                    );
                    if ui
                        .add_enabled(
                            !self.session_path.trim().is_empty() && !self.app.sessions.busy(),
                            egui::Button::new("Otwórz"),
                        )
                        .clicked()
                    {
                        let path = self.session_path.trim().to_string();
                        // A path is recognised by its slash; make a relative one explicit.
                        let path = if path.contains('/') {
                            path
                        } else {
                            format!("./{path}")
                        };
                        self.app.load_session(&path);
                    }
                });
            });
        self.sessions_open = open;
        // Refresh the list after a save finished.
        if self.sessions_open
            && self
                .app
                .session_name
                .as_ref()
                .is_some_and(|n| !self.session_list.contains(n))
            && !self.app.sessions.busy()
        {
            self.session_list = self.app.sessions.list();
        }
    }

    fn calibration_window(&mut self, ctx: &egui::Context) {
        let mut open = self.calibration_open;
        egui::Window::new("Kalibracja opóźnienia")
            .open(&mut open)
            .collapsible(false)
            .default_width(380.0)
            .show(ctx, |ui| {
                ui.label(
                    "Mierzy, o ile nagranie spóźnia się względem tego, co słychać, \
                     żeby pętle trafiały w rytm.",
                );
                ui.add_space(4.0);
                ui.label(
                    "1. Połącz kablem wyjście OUT L (lub słuchawkowe) z wejściem IN 1 albo IN 2.",
                );
                ui.label(
                    "2. Gałkę wejścia ustaw nisko, Direct Monitor na PLAYBACK, ścisz odsłuch.",
                );
                ui.label("3. Naciśnij Start - program wyśle 6 cichych impulsów (ok. 2,5 s).");
                ui.add_space(6.0);
                let a = &self.app.audio;
                ui.label(format!(
                    "Obecnie: {} próbek ({:.1} ms) przy {} Hz i buforze {}.",
                    a.latency,
                    a.latency as f64 * 1000.0 / a.sample_rate as f64,
                    a.sample_rate,
                    a.buffer_size
                ));
                ui.add_space(6.0);
                let calibrating = self.app.mirror.calibrating;
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(!calibrating, egui::Button::new("Start"))
                        .clicked()
                    {
                        self.app.calibrate();
                    }
                    if calibrating {
                        ui.spinner();
                        ui.label("mierzę…");
                    }
                });
                ui.label(
                    RichText::new(
                        "Wynik pojawi się w logu i zostanie zapamiętany dla tej częstotliwości \
                         i rozmiaru bufora.",
                    )
                    .weak(),
                );
            });
        self.calibration_open = open;
    }

    fn pad_editor_window(&mut self, ctx: &egui::Context) {
        let Some(pad) = self.pad_editor else {
            return;
        };
        let mut open = true;
        let title = format!("Pad {}: {}", pad + 1, self.app.pads.name(pad));
        egui::Window::new(title)
            .id(egui::Id::unique("pad-editor"))
            .open(&mut open)
            .collapsible(false)
            .default_width(380.0)
            .show(ctx, |ui| {
                ui.label("Dotknij innego pada, aby go edytować. Pad gra przy dotknięciu.");
                ui.separator();
                ui.strong("Nagraj z wejścia");
                let recording = self.app.mirror.pad_record;
                ui.horizontal(|ui| match recording {
                    Some((p, state)) if p == pad => {
                        let label = if state == PadRecState::Recording {
                            "nagrywam…"
                        } else {
                            "czekam na dźwięk…"
                        };
                        ui.spinner();
                        ui.label(label);
                        if ui.button("Stop").clicked() {
                            self.app.stop_pad_recording();
                        }
                    }
                    _ => {
                        for input in 0..INPUTS as u8 {
                            if ui.button(format!("Nagraj z IN{}", input + 1)).clicked() {
                                self.app.record_pad(pad, input);
                            }
                        }
                    }
                });
                ui.label(
                    RichText::new(
                        "Nagrywanie startuje samo, gdy pojawi się dźwięk, i kończy się po 1,5 s \
                         ciszy (maks. 10 s). Cisza na końcu jest obcinana.",
                    )
                    .weak(),
                );
                ui.separator();
                ui.horizontal(|ui| {
                    ui.strong("Plik WAV");
                    if ui.small_button("Odśwież").clicked() {
                        self.sample_files = audiofile::list_wavs(&self.app.samples_dir);
                    }
                });
                ui.label(
                    RichText::new(format!("z katalogu {}", self.app.samples_dir.display())).weak(),
                );
                let mut chosen = None;
                egui::ScrollArea::vertical()
                    .max_height(260.0)
                    .show(ui, |ui| {
                        if self.sample_files.is_empty() {
                            ui.label("brak plików - skopiuj WAV-y do katalogu sampli");
                        }
                        for path in &self.sample_files {
                            let label = path
                                .strip_prefix(&self.app.samples_dir)
                                .unwrap_or(path)
                                .display()
                                .to_string();
                            if ui
                                .add_sized([ui.available_width(), 26.0], egui::Button::new(label))
                                .clicked()
                            {
                                chosen = Some(path.clone());
                            }
                        }
                    });
                if let Some(path) = chosen {
                    self.app.load_pad_file(pad, &path);
                    self.send(Command::TriggerPad {
                        pad,
                        velocity: KEY_VELOCITY,
                    });
                }
                ui.separator();
                if ui.button("Przywróć dźwięk wbudowany").clicked() {
                    self.app.reset_pad(pad);
                }
            });
        if !open {
            self.pad_editor = None;
        }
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
            .default_size(120.0)
            .show(ui, |ui| self.log_view(ui));
        egui::Panel::right("controls")
            .resizable(false)
            .exact_size(CONTROLS_WIDTH)
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink(false)
                    .show(ui, |ui| self.controls(ui));
            });
        egui::CentralPanel::default().show(ui, |ui| {
            let area = ui.available_rect_before_wrap();
            let split = area.top() + area.height() * 0.52;
            let tracks = Rect::from_min_max(area.min, Pos2::new(area.right(), split - 6.0));
            let pads = Rect::from_min_max(Pos2::new(area.left(), split + 6.0), area.max);
            self.tracks_view(ui, tracks);
            self.pads_view(ui, pads);
            ui.allocate_rect(area, Sense::hover());
        });

        self.sessions_window(&ctx);
        self.calibration_window(&ctx);
        self.pad_editor_window(&ctx);

        // Keep animating and draining engine events even without input.
        ctx.request_repaint_after(Duration::from_millis(16));
    }
}

//! Touch-friendly GUI: virtual pads and pedal, transport, volumes and an event log.
//!
//! Works as a virtual MIDI controller: on-screen pads (multi-touch), computer keyboard
//! and a virtual pedal send the same commands as the hardware does. Hardware hits are
//! shown too, because the GUI only mirrors events coming back from the engine.

use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use eframe::egui::{
    self, Align2, Color32, FontId, Key, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Vec2,
};
use engine::midi::{PADS, PEDAL_BUTTONS};
use engine::transport::BeatPos;
use engine::{Command, Controller, Event, Param};

use crate::audio::Session;
use crate::events::EventDescriber;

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
const KEY_VELOCITY: u8 = 100;
const LOG_LINES: usize = 300;
const PAD_FLASH: Duration = Duration::from_millis(200);
const BEAT_FLASH: Duration = Duration::from_millis(150);

const PAD_IDLE: Color32 = Color32::from_rgb(48, 52, 60);
const PAD_HIT: Color32 = Color32::from_rgb(255, 150, 40);
const PEDAL_IDLE: Color32 = Color32::from_rgb(40, 56, 72);
const PEDAL_DOWN: Color32 = Color32::from_rgb(70, 170, 255);
const BEAT_OFF: Color32 = Color32::from_rgb(60, 60, 60);
const BEAT_ON: Color32 = Color32::from_rgb(90, 220, 120);
const DOWNBEAT_ON: Color32 = Color32::from_rgb(255, 90, 80);

pub fn run(ctl: Controller, session: Session, verbose: bool) -> Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("looper")
            .with_inner_size([1100.0, 700.0])
            .with_min_inner_size([640.0, 420.0]),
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
    log: VecDeque<String>,
    last_xruns: u64,

    // Hit-testing uses the rectangles laid out in the previous frame.
    pad_rects: [Rect; PADS],
    pedal_rects: [Rect; PEDAL_BUTTONS],
    /// Touches currently holding a pedal button (multi-touch).
    pedal_touches: Vec<(egui::TouchId, usize)>,
    mouse_pedal: Option<usize>,
    key_pedal: bool,
}

impl Gui {
    fn new(ctl: Controller, session: Session, verbose: bool) -> Self {
        let mut log = VecDeque::new();
        log.extend(session.connections.iter().cloned());
        log.push_back(
            "Klawiatura: A S D F / Q W E R = pady (Shift = mocniej), Spacja = start/stop, \
             M = metronom, +/- = tempo, Enter = pedał"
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
            log,
            last_xruns: 0,
            pad_rects: [Rect::NOTHING; PADS],
            pedal_rects: [Rect::NOTHING; PEDAL_BUTTONS],
            pedal_touches: Vec::new(),
            mouse_pedal: None,
            key_pedal: false,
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

    fn push_log(&mut self, line: String) {
        if self.log.len() >= LOG_LINES {
            self.log.pop_front();
        }
        self.log.push_back(line);
    }

    fn poll_engine(&mut self) {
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
                _ => {}
            }
            if let Some(line) = self.describer.describe(&ev, self.verbose) {
                self.push_log(line);
            }
        }
        let x = self.session.xruns.load(Ordering::Relaxed);
        if x != self.last_xruns {
            self.last_xruns = x;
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
                    match (key, pressed) {
                        (Key::Space, true) => self.toggle_play(),
                        (Key::M, true) => self.set_metronome(!self.metronome),
                        (Key::Plus | Key::Equals, true) => self.nudge_bpm(1.0),
                        (Key::Minus, true) => self.nudge_bpm(-1.0),
                        (Key::Enter, p) if p != self.key_pedal => {
                            self.key_pedal = p;
                            self.pedal(0, p);
                        }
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

    fn transport_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 14.0;
            let label = if self.playing { "Stop" } else { "Start" };
            let button = egui::Button::new(RichText::new(label).size(20.0));
            if ui.add_sized([120.0, 44.0], button).clicked() {
                self.toggle_play();
            }

            let mut bpm = self.bpm;
            let drag = egui::DragValue::new(&mut bpm)
                .range(20.0..=300.0)
                .speed(0.2)
                .fixed_decimals(1)
                .suffix(" BPM");
            if ui.add_sized([110.0, 32.0], drag).changed() {
                self.bpm = bpm;
                self.send(Command::SetBpm(bpm));
            }

            let mut metro = self.metronome;
            if ui.checkbox(&mut metro, "Metronom").changed() {
                self.set_metronome(metro);
            }

            self.beat_lamps(ui);

            let bar = match self.beat {
                Some((b, _)) => format!("takt {:>3}", b.bar + 1),
                None => "takt   –".into(),
            };
            ui.label(RichText::new(bar).size(20.0).monospace());

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let s = &self.session;
                ui.label(
                    RichText::new(format!(
                        "{} Hz · bufor {} ({:.1} ms) · xrun {}",
                        s.sample_rate,
                        s.buffer_size,
                        s.buffer_size as f64 * 1000.0 / s.sample_rate as f64,
                        self.last_xruns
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
        ui.heading("Głośność");
        ui.spacing_mut().slider_width = ui.available_width();
        const LABELS: [&str; 3] = ["Master (K1)", "Perkusja (K2)", "Metronom (K3)"];
        for (i, label) in LABELS.iter().enumerate() {
            ui.label(*label);
            let mut v = self.params[i];
            let slider = egui::Slider::new(&mut v, 0.0..=1.0).show_value(false);
            if ui.add_sized([ui.available_width(), 28.0], slider).changed() {
                self.params[i] = v;
                self.send(Command::SetParam(Param::ALL[i], v));
            }
        }

        ui.add_space(16.0);
        ui.heading("Pedał");
        for b in 0..PEDAL_BUTTONS {
            let (rect, _) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), 80.0), Sense::hover());
            self.pedal_rects[b] = rect;
            let fill = if self.pedal_down[b] {
                PEDAL_DOWN
            } else {
                PEDAL_IDLE
            };
            let painter = ui.painter();
            painter.rect_filled(rect, 10.0, fill);
            let label = if b == 0 { "1  (Enter)" } else { "2" };
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                label,
                FontId::proportional(22.0),
                Color32::WHITE,
            );
            ui.add_space(6.0);
        }
    }

    fn pads(&mut self, ui: &mut egui::Ui) {
        let area = ui.available_rect_before_wrap();
        let gap = 14.0;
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
            let size = (cell.y * 0.28).clamp(18.0, 56.0);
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
                FontId::proportional((size * 0.4).max(14.0)),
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
        ui.allocate_rect(area, Sense::hover());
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
            .default_size(150.0)
            .show(ui, |ui| self.log_view(ui));
        egui::Panel::right("controls")
            .default_size(230.0)
            .show(ui, |ui| self.controls(ui));
        egui::CentralPanel::default().show(ui, |ui| self.pads(ui));

        // Keep animating flashes and draining engine events even without input.
        ctx.request_repaint_after(Duration::from_millis(16));
    }
}

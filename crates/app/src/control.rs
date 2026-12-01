//! Everything both front-ends (GUI and console) share: the engine handle, the mirrored
//! engine state, pad samples, sessions, calibration and the event log.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use engine::calibration::CalibrationResult;
use engine::midi::{KNOBS, KnobTarget};
use engine::{Command, Controller, Event};

use crate::audio::AudioInfo;
use crate::config::{self, Config};
use crate::events::EventDescriber;
use crate::pads::PadBank;
use crate::sessions::{self, Outcome, Sessions};
use crate::state::Mirror;

pub struct App {
    pub ctl: Controller,
    pub audio: AudioInfo,
    pub mirror: Mirror,
    pub pads: PadBank,
    pub sessions: Sessions,
    /// Name of the session last saved or loaded.
    pub session_name: Option<String>,
    pub samples_dir: PathBuf,
    /// What the controller knobs K1..K8 control (for labels in the GUI).
    pub knobs: [KnobTarget; KNOBS],
    describer: EventDescriber,
    verbose: bool,
    log: Vec<String>,
    last_xruns: u64,
    last_xrun_log: Option<Instant>,
}

impl App {
    pub fn new(ctl: Controller, audio: AudioInfo, cfg: &Config, verbose: bool) -> Self {
        let sessions_dir = cfg.sessions_dir();
        let samples_dir = cfg.samples_dir();
        let mut log = audio.connections.clone();
        for dir in [&sessions_dir, &samples_dir] {
            if let Err(e) = std::fs::create_dir_all(dir) {
                log.push(format!("! nie można utworzyć {}: {e}", dir.display()));
            }
        }
        log.push(format!(
            "sesje: {} · sample do padów (WAV): {}",
            sessions_dir.display(),
            samples_dir.display()
        ));
        App {
            describer: EventDescriber::new(audio.sample_rate, &audio.pad_names),
            mirror: Mirror::new(audio.bpm, audio.metronome),
            pads: PadBank::new(audio.sample_rate, audio.pad_names),
            sessions: Sessions::new(sessions_dir, audio.sample_rate),
            session_name: None,
            samples_dir,
            knobs: cfg
                .midi
                .to_map()
                .map_or([KnobTarget::None; KNOBS], |m| m.knobs),
            verbose,
            log,
            last_xruns: 0,
            last_xrun_log: None,
            ctl,
            audio,
        }
    }

    /// " (K3)" if a controller knob controls `target`, else "".
    pub fn knob_label(&self, target: KnobTarget) -> String {
        self.knobs
            .iter()
            .position(|&k| k == target)
            .map_or_else(String::new, |k| format!(" (K{})", k + 1))
    }

    pub fn send(&mut self, cmd: Command) {
        if self.ctl.send(cmd).is_err() {
            self.log("! kolejka poleceń pełna".into());
        }
    }

    pub fn log(&mut self, line: String) {
        self.log.push(line);
    }

    /// Log lines produced since the last call.
    pub fn take_log(&mut self) -> Vec<String> {
        std::mem::take(&mut self.log)
    }

    /// Drains engine events and finishes background work. `on_event` sees every event
    /// (after the mirror has been updated).
    pub fn update(&mut self, mut on_event: impl FnMut(&Event)) {
        while let Some(ev) = self.ctl.poll() {
            self.mirror.apply(&ev);
            if let Event::Calibration(result) = ev {
                self.on_calibration(result);
            }
            let line = match ev {
                // Pad names change when samples are loaded; the bank knows the current one.
                Event::Pad { pad, velocity } if pad < engine::midi::PADS => Some(format!(
                    "pad {} ({}) vel {velocity}",
                    pad + 1,
                    self.pads.name(pad)
                )),
                _ => self.describer.describe(&ev, self.verbose),
            };
            if let Some(line) = line {
                self.log(line);
            }
            on_event(&ev);
        }

        for (pad, raw) in self.ctl.take_pad_recordings() {
            if raw.is_empty() {
                continue;
            }
            let seconds = self.pads.set_recorded(&mut self.ctl, pad, &raw);
            self.log(format!("pad {}: nagrano {seconds:.2} s", pad + 1));
        }

        if let Some(outcome) = self.sessions.poll(&mut self.ctl) {
            match outcome {
                Outcome::Saved { name, path } => {
                    self.log(format!("zapisano sesję „{name}” ({})", path.display()));
                    self.session_name = Some(name);
                }
                Outcome::Loaded(loaded) => {
                    let name = loaded.name.clone();
                    sessions::apply(*loaded, &mut self.ctl, &mut self.pads);
                    self.log(format!("wczytano sesję „{name}” - naciśnij Start"));
                    self.session_name = Some(name);
                }
                Outcome::Failed(msg) => self.log(format!("! {msg}")),
            }
        }

        // Logged at most once a second; the status bar always shows the total.
        let x = self.audio.xruns.load(Ordering::Relaxed);
        if x != self.last_xruns
            && self
                .last_xrun_log
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(1))
        {
            self.last_xruns = x;
            self.last_xrun_log = Some(Instant::now());
            self.log(format!("! xrun (razem {x}) - rozważ większy bufor"));
        }
    }

    fn on_calibration(&mut self, result: CalibrationResult) {
        match result {
            CalibrationResult::Measured {
                latency,
                input,
                level,
            } => {
                self.send(Command::SetLatency(latency));
                self.audio.latency = latency;
                let ms = latency as f64 * 1000.0 / self.audio.sample_rate as f64;
                let saved = match config::save_latency(
                    self.audio.sample_rate,
                    self.audio.buffer_size,
                    latency,
                ) {
                    Ok(path) => format!("zapisano w {}", path.display()),
                    Err(e) => format!("nie udało się zapisać: {e}"),
                };
                self.log(format!(
                    "kalibracja: {latency} próbek ({ms:.1} ms) na IN{}, poziom {:.0} dBFS - {saved}",
                    input + 1,
                    20.0 * level.max(1e-6).log10()
                ));
            }
            CalibrationResult::Failed(reason) => self.log(format!("! kalibracja: {reason}")),
        }
    }

    pub fn calibrate(&mut self) {
        self.log(
            "kalibracja: kabel z wyjścia (OUT L) do wejścia, monitor ściszony - 6 impulsów…".into(),
        );
        self.send(Command::Calibrate);
    }

    pub fn save_session(&mut self, name: &str) {
        let result = self.sessions.save(
            name,
            &self.mirror,
            self.audio.beats_per_bar,
            &self.pads,
            &mut self.ctl,
        );
        match result {
            Ok(()) => self.log(format!("zapisuję sesję „{}”…", name.trim())),
            Err(e) => self.log(format!("! {e}")),
        }
    }

    pub fn load_session(&mut self, name: &str) {
        match self.sessions.load(name) {
            Ok(()) => self.log(format!("wczytuję sesję „{name}”…")),
            Err(e) => self.log(format!("! {e}")),
        }
    }

    pub fn load_pad_file(&mut self, pad: usize, path: &Path) {
        match self.pads.load_file(&mut self.ctl, pad, path) {
            Ok(()) => self.log(format!("pad {}: {}", pad + 1, path.display())),
            Err(e) => self.log(format!("! pad {}: {e:#}", pad + 1)),
        }
    }

    pub fn record_pad(&mut self, pad: usize, input: u8) {
        self.send(Command::RecordPad(Some((pad, input))));
    }

    pub fn stop_pad_recording(&mut self) {
        self.send(Command::RecordPad(None));
    }

    pub fn reset_pad(&mut self, pad: usize) {
        self.pads.reset(&mut self.ctl, pad);
        self.log(format!("pad {}: dźwięk wbudowany", pad + 1));
    }
}

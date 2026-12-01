//! Turning engine events into human-readable log lines (shared by console and GUI).

use engine::Event;
use engine::looper::{PAD_SOURCE, TrackState};
use engine::midi::PEDAL_BUTTONS;
use engine::padrec::PadRecState;

/// "IN1", "IN2" or "PAD".
pub fn source_name(source: u8) -> String {
    if source as usize == PAD_SOURCE {
        "PAD".into()
    } else {
        format!("IN{}", source + 1)
    }
}

pub fn state_name(state: TrackState) -> &'static str {
    match state {
        TrackState::Empty => "pusta",
        TrackState::Armed => "czeka na takt",
        TrackState::Recording => "nagrywa",
        TrackState::Playing => "gra",
        TrackState::Overdubbing => "dogrywa",
    }
}

pub struct EventDescriber {
    sample_rate: u32,
    pad_names: Vec<&'static str>,
    pedal_down_at: [Option<u64>; PEDAL_BUTTONS],
}

impl EventDescriber {
    pub fn new(sample_rate: u32, pad_names: &[&'static str]) -> Self {
        EventDescriber {
            sample_rate,
            pad_names: pad_names.to_vec(),
            pedal_down_at: [None; PEDAL_BUTTONS],
        }
    }

    /// Log line for the event; `None` for events not worth logging (most beats).
    pub fn describe(&mut self, ev: &Event, every_beat: bool) -> Option<String> {
        Some(match *ev {
            Event::Beat(b) if every_beat || b.beat == 0 => {
                format!("takt {}.{}", b.bar + 1, b.beat + 1)
            }
            Event::Beat(_) => return None,
            Event::Pad { pad, velocity } => {
                let name = self.pad_names.get(pad).copied().unwrap_or("?");
                format!("pad {} ({name}) vel {velocity}", pad + 1)
            }
            Event::Pedal {
                button,
                pressed: true,
                clock,
            } => {
                self.pedal_down_at[button] = Some(clock);
                format!("pedał {} ▼", button + 1)
            }
            Event::Pedal {
                button,
                pressed: false,
                clock,
            } => match self.pedal_down_at[button].take() {
                Some(t) => {
                    let ms = clock.saturating_sub(t) as f64 * 1000.0 / self.sample_rate as f64;
                    format!("pedał {} ▲ (trzymany {ms:.0} ms)", button + 1)
                }
                None => format!("pedał {} ▲", button + 1),
            },
            Event::Param(p, v) => format!("{p:?} = {:.0}%", v * 100.0),
            Event::Bpm(bpm) => format!("tempo {bpm:.1} BPM"),
            Event::Playing(on) => (if on { "▶ start" } else { "■ stop" }).to_string(),
            Event::Track { track, info } => format!(
                "ścieżka {}: {} ({}, warstwy {}{}{})",
                track + 1,
                state_name(info.state),
                source_name(info.input),
                info.layers,
                if info.length > 1 {
                    format!(", długość ×{}", info.length)
                } else {
                    String::new()
                },
                if info.muted { ", wyciszona" } else { "" }
            ),
            Event::Selected(track) => format!("wybrana ścieżka {}", track + 1),
            Event::Loop { len, bars, bpm } => format!(
                "pętla: {bars} takt(y), {:.2} s → {bpm:.1} BPM",
                len as f64 / self.sample_rate as f64
            ),
            Event::LoopLoaded { len, bars, bpm } => format!(
                "pętla z sesji: {bars} takt(y), {:.2} s, {bpm:.1} BPM",
                len as f64 / self.sample_rate as f64
            ),
            Event::LoopReset => "wyczyszczono wszystko - następna pętla wyznaczy tempo".into(),
            Event::Warning(w) => format!("! {w}"),
            Event::Metronome(on) => {
                format!("metronom {}", if on { "włączony" } else { "wyłączony" })
            }
            Event::PadRecord { pad, state } => match state {
                PadRecState::Waiting => format!("pad {}: czekam na dźwięk…", pad + 1),
                PadRecState::Recording => {
                    format!("pad {}: nagrywam (stop lub cisza kończy)", pad + 1)
                }
                PadRecState::Idle => return None,
            },
            Event::SessionBusy => "! poprzedni zapis jeszcze trwa".into(),
            // Reported with more detail by the application.
            Event::CalibrationStarted | Event::Calibration(_) => return None,
            Event::Gate { input, settings } => {
                if settings.enabled {
                    format!(
                        "bramka IN{}: próg {:.0} dB",
                        input + 1,
                        settings.threshold_db
                    )
                } else {
                    format!("bramka IN{}: wyłączona", input + 1)
                }
            }
            Event::BufferUsed { .. } | Event::NeedBuffers { .. } | Event::Meter { .. } => {
                return None;
            }
            Event::UnmappedMidi { bytes, len } => {
                let b = &bytes[..len as usize];
                let ch = b.first().map(|s| (s & 0x0F) + 1).unwrap_or(0);
                format!("MIDI (nieprzypisane) kanał {ch}: {b:02X?}")
            }
        })
    }
}

//! Turning engine events into human-readable log lines (shared by console and GUI).

use engine::Event;
use engine::midi::PEDAL_BUTTONS;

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
            Event::UnmappedMidi { bytes, len } => {
                let b = &bytes[..len as usize];
                let ch = b.first().map(|s| (s & 0x0F) + 1).unwrap_or(0);
                format!("MIDI (nieprzypisane) kanał {ch}: {b:02X?}")
            }
        })
    }
}

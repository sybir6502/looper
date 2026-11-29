//! What each pad plays: the built-in synthesized sound, a WAV file or a recording.
//! The control side keeps a copy of custom samples so sessions can save them.

use std::path::Path;

use anyhow::Result;
use engine::kit::Kit;
use engine::midi::PADS;
use engine::{Command, Controller, padrec};

use crate::audiofile;

pub struct PadBank {
    sample_rate: u32,
    builtin_names: [&'static str; PADS],
    names: [String; PADS],
    /// `None`: the built-in sound.
    custom: [Option<Vec<f32>>; PADS],
}

impl PadBank {
    pub fn new(sample_rate: u32, builtin_names: [&'static str; PADS]) -> Self {
        PadBank {
            sample_rate,
            builtin_names,
            names: builtin_names.map(String::from),
            custom: std::array::from_fn(|_| None),
        }
    }

    pub fn name(&self, pad: usize) -> &str {
        &self.names[pad]
    }

    pub fn custom(&self, pad: usize) -> Option<&[f32]> {
        self.custom[pad].as_deref()
    }

    /// Installs a custom sample on a pad.
    pub fn set(&mut self, ctl: &mut Controller, pad: usize, name: String, data: Vec<f32>) {
        if pad >= PADS {
            return;
        }
        let _ = ctl.send(Command::SetPadSample {
            pad,
            data: data.clone().into_boxed_slice(),
        });
        self.names[pad] = name;
        self.custom[pad] = Some(data);
    }

    pub fn load_file(&mut self, ctl: &mut Controller, pad: usize, path: &Path) -> Result<()> {
        let data = audiofile::read_mono(path, self.sample_rate)?;
        let name = path
            .file_stem()
            .map_or_else(|| "plik".into(), |s| s.to_string_lossy().into_owned());
        self.set(ctl, pad, name, data);
        Ok(())
    }

    /// Installs a raw recording after trimming trailing silence.
    pub fn set_recorded(&mut self, ctl: &mut Controller, pad: usize, raw: &[f32]) -> f32 {
        let data = padrec::trim(raw, self.sample_rate);
        let seconds = data.len() as f32 / self.sample_rate as f32;
        self.set(ctl, pad, format!("nagranie {}", pad + 1), data);
        seconds
    }

    /// Back to the built-in sound.
    pub fn reset(&mut self, ctl: &mut Controller, pad: usize) {
        if pad >= PADS {
            return;
        }
        let kit = Kit::synthesized(self.sample_rate);
        let data = kit.samples[pad].data.clone();
        let _ = ctl.send(Command::SetPadSample { pad, data });
        self.names[pad] = self.builtin_names[pad].into();
        self.custom[pad] = None;
    }
}

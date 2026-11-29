//! Polyphonic one-shot sampler playing the drum kit.

use crate::kit::Kit;

const VOICES: usize = 32;

#[derive(Clone, Copy, Default)]
struct Voice {
    active: bool,
    pad: usize,
    pos: usize,
    gain: f32,
    /// Envelope multiplier; 1.0 while playing, ramps down when choked.
    env: f32,
    /// Per-sample decrement of `env`; 0.0 unless the voice is being choked.
    release: f32,
    /// Trigger order, used to steal the oldest voice when all are busy.
    started: u64,
}

pub struct DrumMachine {
    kit: Kit,
    voices: [Voice; VOICES],
    triggers: u64,
    /// Envelope step for a ~5 ms fade when a voice is choked.
    choke_step: f32,
}

impl DrumMachine {
    pub fn new(kit: Kit, sample_rate: u32) -> Self {
        DrumMachine {
            kit,
            voices: [Voice::default(); VOICES],
            triggers: 0,
            choke_step: 1.0 / (sample_rate as f32 * 0.005),
        }
    }

    pub fn kit(&self) -> &Kit {
        &self.kit
    }

    /// Installs new sample data on a pad and returns the old data (or the rejected new
    /// data for an invalid pad), to be freed elsewhere. Voices still playing the pad stop
    /// where the new data ends.
    pub fn replace_sample(&mut self, pad: usize, data: Box<[f32]>) -> Box<[f32]> {
        match self.kit.samples.get_mut(pad) {
            Some(sample) => std::mem::replace(&mut sample.data, data),
            None => data,
        }
    }

    pub fn trigger(&mut self, pad: usize, velocity: u8) {
        if pad >= self.kit.samples.len() || velocity == 0 {
            return;
        }
        if let Some(group) = self.kit.choke_groups[pad] {
            for v in self.voices.iter_mut().filter(|v| v.active) {
                if v.pad != pad && self.kit.choke_groups[v.pad] == Some(group) {
                    v.release = self.choke_step;
                }
            }
        }
        let slot = match self.voices.iter().position(|v| !v.active) {
            Some(i) => i,
            None => (0..VOICES)
                .min_by_key(|&i| self.voices[i].started)
                .unwrap_or(0),
        };
        // Slight curve so soft hits are noticeably quieter.
        let vel = velocity as f32 / 127.0;
        self.triggers += 1;
        self.voices[slot] = Voice {
            active: true,
            pad,
            pos: 0,
            gain: vel * vel.sqrt(),
            env: 1.0,
            release: 0.0,
            started: self.triggers,
        };
    }

    /// Next mono output sample.
    #[inline]
    pub fn next_sample(&mut self) -> f32 {
        let mut out = 0.0;
        for v in self.voices.iter_mut().filter(|v| v.active) {
            let data = &self.kit.samples[v.pad].data;
            if v.pos >= data.len() || v.env <= 0.0 {
                v.active = false;
                continue;
            }
            out += data[v.pos] * v.gain * v.env;
            v.pos += 1;
            v.env -= v.release;
        }
        out
    }

    pub fn active_voices(&self) -> usize {
        self.voices.iter().filter(|v| v.active).count()
    }
}

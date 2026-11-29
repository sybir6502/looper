//! Musical clock (tempo, bars, beats) and the metronome click.

use std::f32::consts::TAU;

/// Position on the musical grid; `bar` and `beat` are 0-based.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BeatPos {
    pub bar: u64,
    pub beat: u32,
}

pub struct Transport {
    sample_rate: f64,
    playing: bool,
    /// Samples elapsed since play started.
    pos: u64,
    samples_per_beat: f64,
    beats_per_bar: u32,
    /// Index of the next beat and the sample position where it falls.
    next_beat: u64,
    next_beat_at: f64,
}

impl Transport {
    pub fn new(sample_rate: u32, bpm: f32, beats_per_bar: u32) -> Self {
        let mut t = Transport {
            sample_rate: sample_rate as f64,
            playing: false,
            pos: 0,
            samples_per_beat: 0.0,
            beats_per_bar: beats_per_bar.max(1),
            next_beat: 0,
            next_beat_at: 0.0,
        };
        t.set_bpm(bpm);
        t
    }

    pub fn bpm(&self) -> f32 {
        (60.0 * self.sample_rate / self.samples_per_beat) as f32
    }

    pub fn set_bpm(&mut self, bpm: f32) {
        let bpm = bpm.clamp(20.0, 300.0) as f64;
        let new_spb = 60.0 * self.sample_rate / bpm;
        if self.samples_per_beat > 0.0 {
            // Keep the current phase within the beat: scale the remaining distance.
            let remaining = self.next_beat_at - self.pos as f64;
            self.next_beat_at = self.pos as f64 + remaining * new_spb / self.samples_per_beat;
        }
        self.samples_per_beat = new_spb;
    }

    pub fn playing(&self) -> bool {
        self.playing
    }

    /// Start from bar 1, beat 1.
    pub fn play(&mut self) {
        self.playing = true;
        self.pos = 0;
        self.next_beat = 0;
        self.next_beat_at = 0.0;
    }

    pub fn stop(&mut self) {
        self.playing = false;
    }

    /// Advance by one sample. Returns the beat that starts at this sample, if any.
    #[inline]
    pub fn tick(&mut self) -> Option<BeatPos> {
        if !self.playing {
            return None;
        }
        let mut hit = None;
        if self.pos as f64 >= self.next_beat_at {
            hit = Some(BeatPos {
                bar: self.next_beat / self.beats_per_bar as u64,
                beat: (self.next_beat % self.beats_per_bar as u64) as u32,
            });
            self.next_beat += 1;
            self.next_beat_at += self.samples_per_beat;
        }
        self.pos += 1;
        hit
    }
}

/// Short sine blip; higher pitch on the downbeat.
pub struct Metronome {
    sample_rate: f32,
    pub enabled: bool,
    phase: f32,
    freq: f32,
    remaining: u32,
    length: u32,
}

impl Metronome {
    pub fn new(sample_rate: u32) -> Self {
        Metronome {
            sample_rate: sample_rate as f32,
            enabled: true,
            phase: 0.0,
            freq: 1000.0,
            remaining: 0,
            length: (sample_rate as f32 * 0.03) as u32,
        }
    }

    pub fn click(&mut self, accent: bool) {
        if !self.enabled {
            return;
        }
        self.freq = if accent { 1600.0 } else { 1000.0 };
        self.phase = 0.0;
        self.remaining = self.length;
    }

    #[inline]
    pub fn next_sample(&mut self) -> f32 {
        if self.remaining == 0 {
            return 0.0;
        }
        let env = self.remaining as f32 / self.length as f32;
        self.remaining -= 1;
        self.phase = (self.phase + self.freq / self.sample_rate).fract();
        (self.phase * TAU).sin() * env * env * 0.5
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn beats_fall_on_exact_samples() {
        // 120 BPM at 48 kHz = 24000 samples per beat.
        let mut t = Transport::new(48_000, 120.0, 4);
        t.play();
        let hits: Vec<(u64, BeatPos)> = (0..100_000u64)
            .filter_map(|i| t.tick().map(|b| (i, b)))
            .collect();
        assert_eq!(hits.len(), 5);
        assert_eq!(hits[0], (0, BeatPos { bar: 0, beat: 0 }));
        assert_eq!(hits[1].0, 24_000);
        assert_eq!(hits[4], (96_000, BeatPos { bar: 1, beat: 0 }));
    }
}

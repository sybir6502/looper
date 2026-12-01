//! Musical clock (tempo, bars, beats) and the metronome click.
//!
//! All positions are in the engine clock (samples since the engine started). The grid is
//! defined by `origin` (clock of bar 1, beat 1) and the beat length in samples, which may be
//! fractional: when the first loop sets the tempo, the beat length is `loop / beats` exactly.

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
    origin: u64,
    samples_per_beat: f64,
    beats_per_bar: u32,
    /// Index of the next beat (from origin) and the clock where it falls.
    next_beat: u64,
    next_beat_at: f64,
}

pub const MIN_BPM: f32 = 20.0;
pub const MAX_BPM: f32 = 300.0;

impl Transport {
    pub fn new(sample_rate: u32, bpm: f32, beats_per_bar: u32) -> Self {
        let sample_rate = sample_rate as f64;
        Transport {
            sample_rate,
            playing: false,
            origin: 0,
            samples_per_beat: 60.0 * sample_rate / bpm.clamp(MIN_BPM, MAX_BPM) as f64,
            beats_per_bar: beats_per_bar.max(1),
            next_beat: 0,
            next_beat_at: 0.0,
        }
    }

    pub fn bpm(&self) -> f32 {
        (60.0 * self.sample_rate / self.samples_per_beat) as f32
    }

    pub fn beats_per_bar(&self) -> u32 {
        self.beats_per_bar
    }

    pub fn bar_len(&self) -> f64 {
        self.samples_per_beat * self.beats_per_bar as f64
    }

    pub fn playing(&self) -> bool {
        self.playing
    }

    pub fn origin(&self) -> u64 {
        self.origin
    }

    /// Changes tempo keeping the current position within the beat.
    pub fn set_bpm(&mut self, bpm: f32, now: u64) {
        let new_spb = 60.0 * self.sample_rate / bpm.clamp(MIN_BPM, MAX_BPM) as f64;
        if self.playing {
            let mut beats = now.saturating_sub(self.origin) as f64 / self.samples_per_beat;
            if beats * new_spb > now as f64 {
                // The grid would start before clock 0: keep only the position within the bar.
                beats %= self.beats_per_bar as f64;
            }
            self.origin = now.saturating_sub((beats * new_spb).round() as u64);
        }
        self.samples_per_beat = new_spb;
        self.resync(now);
    }

    /// Start from bar 1, beat 1 at `now`.
    pub fn play(&mut self, now: u64) {
        self.playing = true;
        self.origin = now;
        self.resync(now);
    }

    /// Start (or keep) playing on a grid given by `origin` and an exact beat length.
    pub fn play_grid(&mut self, origin: u64, samples_per_beat: f64, now: u64) {
        self.playing = true;
        self.origin = origin;
        self.samples_per_beat = samples_per_beat;
        self.resync(now);
    }

    /// Sets the beat length without starting (used when loading a session).
    pub fn set_beat_len(&mut self, samples_per_beat: f64) {
        if samples_per_beat > 0.0 {
            self.samples_per_beat = samples_per_beat;
        }
    }

    /// Changes the beat length keeping the grid origin (bar 1 stays where it was).
    pub fn change_beat_len(&mut self, samples_per_beat: f64, now: u64) {
        if samples_per_beat > 0.0 {
            self.samples_per_beat = samples_per_beat;
            self.resync(now);
        }
    }

    pub fn sample_rate(&self) -> f64 {
        self.sample_rate
    }

    pub fn stop(&mut self) {
        self.playing = false;
    }

    fn resync(&mut self, now: u64) {
        let beats = now.saturating_sub(self.origin) as f64 / self.samples_per_beat;
        // Tolerance so a beat falling exactly on `now` is not skipped by rounding error.
        self.next_beat = (beats - 1e-6).ceil().max(0.0) as u64;
        self.next_beat_at = self.origin as f64 + self.next_beat as f64 * self.samples_per_beat;
    }

    fn bar_clock(&self, bar: u64) -> u64 {
        self.origin + (bar as f64 * self.bar_len()).round() as u64
    }

    /// Last bar start at or before `t` (the origin if `t` precedes it).
    pub fn bar_at_or_before(&self, t: u64) -> u64 {
        let bars = (t.saturating_sub(self.origin) as f64 / self.bar_len() + 1e-9).floor() as u64;
        self.bar_clock(bars)
    }

    /// First bar start at or after `t`.
    pub fn bar_at_or_after(&self, t: u64) -> u64 {
        let bars = (t.saturating_sub(self.origin) as f64 / self.bar_len() - 1e-9).ceil() as u64;
        self.bar_clock(bars)
    }

    /// Call once per sample with the engine clock. Returns the beat starting at this sample.
    #[inline]
    pub fn tick(&mut self, now: u64) -> Option<BeatPos> {
        if !self.playing || (now as f64) < self.next_beat_at.round() {
            return None;
        }
        let hit = BeatPos {
            bar: self.next_beat / self.beats_per_bar as u64,
            beat: (self.next_beat % self.beats_per_bar as u64) as u32,
        };
        self.next_beat += 1;
        self.next_beat_at = self.origin as f64 + self.next_beat as f64 * self.samples_per_beat;
        Some(hit)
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
        t.play(1000);
        let hits: Vec<(u64, BeatPos)> = (1000..101_000u64)
            .filter_map(|i| t.tick(i).map(|b| (i, b)))
            .collect();
        assert_eq!(hits.len(), 5);
        assert_eq!(hits[0], (1000, BeatPos { bar: 0, beat: 0 }));
        assert_eq!(hits[1].0, 25_000);
        assert_eq!(hits[4], (97_000, BeatPos { bar: 1, beat: 0 }));
    }

    #[test]
    fn bar_quantization() {
        let mut t = Transport::new(48_000, 120.0, 4); // bar = 96000
        t.play(500);
        assert_eq!(t.bar_at_or_after(500), 500);
        assert_eq!(t.bar_at_or_after(501), 96_500);
        assert_eq!(t.bar_at_or_before(96_499), 500);
        assert_eq!(t.bar_at_or_before(96_500), 96_500);
    }

    #[test]
    fn tempo_change_keeps_beat_phase() {
        let start = 1_000_000;
        let mut t = Transport::new(48_000, 120.0, 4);
        t.play(start);
        for i in start..start + 12_000 {
            t.tick(i); // half-way through beat 1
        }
        t.set_bpm(60.0, start + 12_000); // beat now 48000 samples; half a beat left = 24000
        let next = (start + 12_000..start + 200_000)
            .find(|&i| t.tick(i).is_some())
            .unwrap();
        assert_eq!(next, start + 36_000);
    }
}

//! Built-in drum kit synthesized at startup, so the prototype needs no sample files.
//! Later the same `Sample` type will be filled from WAV files.

use std::f32::consts::TAU;

use crate::midi::PADS;

/// Mono sample data, allocated once outside the audio thread.
pub struct Sample {
    pub data: Box<[f32]>,
}

pub struct Kit {
    pub names: [&'static str; PADS],
    pub samples: [Sample; PADS],
    /// Pads in the same group cut each other off (e.g. closed hi-hat stops open hi-hat).
    pub choke_groups: [Option<u8>; PADS],
}

impl Kit {
    pub fn synthesized(sample_rate: u32) -> Kit {
        let sr = sample_rate as f32;
        Kit {
            names: [
                "kick",
                "snare",
                "hh-closed",
                "hh-open",
                "clap",
                "tom",
                "cowbell",
                "zap",
            ],
            samples: [
                kick(sr),
                snare(sr),
                hihat(sr, 0.05),
                hihat(sr, 0.45),
                clap(sr),
                tom(sr),
                cowbell(sr),
                zap(sr),
            ],
            choke_groups: [None, None, Some(1), Some(1), None, None, None, None],
        }
    }
}

/// Deterministic white noise (xorshift), so the kit sounds the same every run.
struct Noise(u32);

impl Noise {
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        (self.0 as f32 / u32::MAX as f32) * 2.0 - 1.0
    }
}

fn render(sr: f32, seconds: f32, mut f: impl FnMut(f32) -> f32) -> Sample {
    let n = (sr * seconds) as usize;
    let mut data: Vec<f32> = (0..n).map(|i| f(i as f32 / sr)).collect();
    // Short fade-out so no sample ends with a click.
    let fade = (sr * 0.003) as usize;
    for (k, s) in data.iter_mut().rev().take(fade).enumerate() {
        *s *= k as f32 / fade as f32;
    }
    Sample {
        data: data.into_boxed_slice(),
    }
}

/// Sine whose frequency glides exponentially from `f0` to `f1` with time constant `tau`.
struct Sweep {
    phase: f32,
    f0: f32,
    f1: f32,
    tau: f32,
    sr: f32,
}

impl Sweep {
    fn new(sr: f32, f0: f32, f1: f32, tau: f32) -> Self {
        Sweep {
            phase: 0.0,
            f0,
            f1,
            tau,
            sr,
        }
    }
    fn next(&mut self, t: f32) -> f32 {
        let f = self.f1 + (self.f0 - self.f1) * (-t / self.tau).exp();
        self.phase = (self.phase + f / self.sr).fract();
        (self.phase * TAU).sin()
    }
}

fn kick(sr: f32) -> Sample {
    let mut osc = Sweep::new(sr, 160.0, 45.0, 0.04);
    render(sr, 0.5, |t| osc.next(t) * (-t / 0.15).exp() * 0.95)
}

fn snare(sr: f32) -> Sample {
    let mut noise = Noise(0x1234_5678);
    let mut osc = Sweep::new(sr, 240.0, 180.0, 0.02);
    let mut prev = 0.0;
    render(sr, 0.3, |t| {
        let n = noise.next();
        let hp = n - prev; // crude high-pass for a brighter rattle
        prev = n;
        (osc.next(t) * (-t / 0.05).exp() * 0.5) + hp * (-t / 0.07).exp() * 0.45
    })
}

fn hihat(sr: f32, decay: f32) -> Sample {
    let mut noise = Noise(0x0bad_cafe);
    let (mut x1, mut x2) = (0.0, 0.0);
    render(sr, decay * 4.0, |t| {
        let n = noise.next();
        let hp = n - 2.0 * x1 + x2; // second difference = steep high-pass
        x2 = x1;
        x1 = n;
        hp * 0.25 * (-t / decay).exp()
    })
}

fn clap(sr: f32) -> Sample {
    let mut noise = Noise(0xdead_beef);
    let mut prev = 0.0;
    render(sr, 0.35, |t| {
        let n = noise.next();
        let bp = n - prev;
        prev = n;
        // Three quick bursts followed by a tail.
        let env = [0.0, 0.011, 0.022]
            .iter()
            .filter(|&&s| t >= s)
            .map(|&s| (-(t - s) / 0.006).exp())
            .fold(0.0f32, f32::max)
            .max(if t >= 0.03 {
                (-(t - 0.03) / 0.09).exp()
            } else {
                0.0
            });
        bp * env * 0.5
    })
}

fn tom(sr: f32) -> Sample {
    let mut osc = Sweep::new(sr, 220.0, 120.0, 0.08);
    render(sr, 0.5, |t| osc.next(t) * (-t / 0.18).exp() * 0.8)
}

fn cowbell(sr: f32) -> Sample {
    let (f1, f2) = (540.0, 800.0);
    render(sr, 0.4, |t| {
        let sq = |f: f32| if (t * f).fract() < 0.5 { 1.0 } else { -1.0 };
        (sq(f1) + sq(f2)) * 0.12 * (-t / 0.09).exp()
    })
}

fn zap(sr: f32) -> Sample {
    let mut osc = Sweep::new(sr, 2000.0, 80.0, 0.03);
    render(sr, 0.25, |t| osc.next(t) * (-t / 0.08).exp() * 0.5)
}

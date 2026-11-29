//! Round-trip latency measurement with a loopback cable (output → input).
//!
//! A series of single-sample impulses is played; for each one the input sample with the
//! largest magnitude within the following window marks its arrival. The impulse response
//! of the converters' linear-phase filters peaks at their delay, so the peak position is
//! the latency. All inputs are watched at once; the result uses the one that heard the
//! pulses best. Runs entirely on the fly, without buffers.

use crate::looper::INPUTS;

const PULSES: usize = 6;
const PERIOD_SECONDS: f32 = 0.4;
const AMPLITUDE: f32 = 0.3;
/// Below this the pulse was not heard (about -34 dBFS).
const MIN_LEVEL: f32 = 0.02;
/// Peaks must agree within this many samples.
const MAX_SPREAD: u32 = 4;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CalibrationResult {
    Measured { latency: u32, input: u8, level: f32 },
    Failed(&'static str),
}

struct Run {
    start: u64,
    /// Peak magnitude and its offset after the pulse, per input and pulse.
    peaks: [[(f32, u32); PULSES]; INPUTS],
}

pub struct Calibrator {
    period: u64,
    run: Option<Run>,
}

impl Calibrator {
    pub fn new(sample_rate: u32) -> Self {
        Calibrator {
            period: (PERIOD_SECONDS * sample_rate as f32) as u64,
            run: None,
        }
    }

    pub fn running(&self) -> bool {
        self.run.is_some()
    }

    pub fn start(&mut self, now: u64) {
        self.run = Some(Run {
            start: now,
            peaks: [[(0.0, 0); PULSES]; INPUTS],
        });
    }

    /// Processes one sample. Returns the output sample and, when finished, the result.
    #[inline]
    pub fn tick(&mut self, t: u64, x: [f32; INPUTS]) -> (f32, Option<CalibrationResult>) {
        let Some(run) = &mut self.run else {
            return (0.0, None);
        };
        let rel = t.saturating_sub(run.start);
        let pulse = (rel / self.period) as usize;
        if pulse >= PULSES {
            let result = evaluate(&run.peaks);
            self.run = None;
            return (0.0, Some(result));
        }
        let offset = (rel % self.period) as u32;
        for (k, &s) in x.iter().enumerate() {
            let p = &mut run.peaks[k][pulse];
            if s.abs() > p.0 {
                *p = (s.abs(), offset);
            }
        }
        (if offset == 0 { AMPLITUDE } else { 0.0 }, None)
    }
}

fn evaluate(peaks: &[[(f32, u32); PULSES]; INPUTS]) -> CalibrationResult {
    let mut best: Option<CalibrationResult> = None;
    let mut reason = "nie słychać impulsów - sprawdź kabel wyjście → wejście i poziomy";
    for (input, p) in peaks.iter().enumerate() {
        let level = p.iter().map(|x| x.0).fold(f32::MAX, f32::min);
        if level < MIN_LEVEL {
            continue;
        }
        let mut offsets = p.map(|x| x.1);
        offsets.sort_unstable();
        if offsets[PULSES - 1] - offsets[0] > MAX_SPREAD {
            reason =
                "pomiary niespójne - zakłócenia lub sprzężenie; ścisz monitor i spróbuj ponownie";
            continue;
        }
        let latency = offsets[PULSES / 2];
        let better = match best {
            Some(CalibrationResult::Measured { level: l, .. }) => level > l,
            _ => true,
        };
        if better {
            best = Some(CalibrationResult::Measured {
                latency,
                input: input as u8,
                level,
            });
        }
    }
    best.unwrap_or(CalibrationResult::Failed(reason))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(delay: u64, gain: f32, input: usize) -> CalibrationResult {
        let mut c = Calibrator::new(48_000);
        c.start(1000);
        let mut sent: Vec<f32> = Vec::new();
        for t in 1000.. {
            let mut x = [0.0; INPUTS];
            let back = (t - 1000) as usize;
            if back >= delay as usize {
                x[input] = sent[back - delay as usize] * gain;
            }
            let (out, done) = c.tick(t, x);
            sent.push(out);
            if let Some(r) = done {
                return r;
            }
        }
        unreachable!()
    }

    #[test]
    fn measures_delay_on_the_input_with_the_cable() {
        assert_eq!(
            run(300, 0.5, 1),
            CalibrationResult::Measured {
                latency: 300,
                input: 1,
                level: 0.15
            }
        );
    }

    #[test]
    fn fails_without_a_cable() {
        assert!(matches!(run(300, 0.0, 0), CalibrationResult::Failed(_)));
    }
}

//! Recording a short sample from an input for a pad.
//!
//! After arming, recording starts by itself when the input gets loud enough (with a short
//! pre-roll taken from the looper's input history, so soft attacks are kept) and stops on
//! request, after a stretch of silence, or when the buffer is full. The raw recording is
//! handed to the control side, which trims it and installs it on the pad.

use crate::looper::INPUTS;

/// About -34 dBFS.
const THRESHOLD: f32 = 0.02;
const PRE_ROLL_SECONDS: f32 = 0.01;
const SILENCE_STOP_SECONDS: f32 = 1.5;
pub const MAX_SECONDS: f32 = 10.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PadRecState {
    Waiting,
    Recording,
    Idle,
}

#[derive(Clone, Copy)]
enum State {
    Idle,
    Waiting {
        pad: usize,
        input: usize,
    },
    Recording {
        pad: usize,
        input: usize,
        len: usize,
        quiet: u64,
    },
}

pub struct PadRecorder {
    buf: Option<Box<[f32]>>,
    state: State,
    pre_roll: u64,
    silence_stop: u64,
}

/// A finished recording, to be handed to the control side.
pub struct Finished {
    pub pad: usize,
    pub data: Box<[f32]>,
    pub len: usize,
}

impl PadRecorder {
    pub fn new(sample_rate: u32) -> Self {
        PadRecorder {
            buf: Some(vec![0.0; buffer_len(sample_rate)].into_boxed_slice()),
            state: State::Idle,
            pre_roll: (PRE_ROLL_SECONDS * sample_rate as f32) as u64,
            silence_stop: (SILENCE_STOP_SECONDS * sample_rate as f32) as u64,
        }
    }

    pub fn provide_buffer(&mut self, buf: Box<[f32]>) -> Option<Box<[f32]>> {
        if self.buf.is_none() {
            self.buf = Some(buf);
            None
        } else {
            Some(buf)
        }
    }

    pub fn pad(&self) -> Option<usize> {
        match self.state {
            State::Idle => None,
            State::Waiting { pad, .. } | State::Recording { pad, .. } => Some(pad),
        }
    }

    /// Arms recording for `pad`. Returns false if no buffer is available yet.
    pub fn arm(&mut self, pad: usize, input: usize) -> bool {
        if self.buf.is_none() || input >= INPUTS {
            return false;
        }
        self.state = State::Waiting { pad, input };
        true
    }

    /// Stops: a recording in progress is finished, a waiting one cancelled.
    pub fn stop(&mut self) -> Option<Finished> {
        let state = self.state;
        self.state = State::Idle;
        match state {
            State::Recording { pad, len, .. } => self.finish(pad, len),
            _ => None,
        }
    }

    fn finish(&mut self, pad: usize, len: usize) -> Option<Finished> {
        self.state = State::Idle;
        self.buf.take().map(|data| Finished { pad, data, len })
    }

    /// Processes one input sample; `history(input, t)` reads earlier input for the pre-roll.
    /// Returns a state change and a finished recording, if any.
    #[inline]
    pub fn tick(
        &mut self,
        t: u64,
        x: [f32; INPUTS],
        history: impl Fn(usize, u64) -> Option<f32>,
    ) -> (Option<PadRecState>, Option<Finished>) {
        match self.state {
            State::Idle => (None, None),
            State::Waiting { pad, input } => {
                if x[input].abs() < THRESHOLD {
                    return (None, None);
                }
                let Some(buf) = self.buf.as_mut() else {
                    self.state = State::Idle;
                    return (Some(PadRecState::Idle), None);
                };
                let mut len = 0;
                for c in t.saturating_sub(self.pre_roll)..t {
                    if let Some(s) = history(input, c) {
                        buf[len] = s;
                        len += 1;
                    }
                }
                buf[len] = x[input];
                self.state = State::Recording {
                    pad,
                    input,
                    len: len + 1,
                    quiet: 0,
                };
                (Some(PadRecState::Recording), None)
            }
            State::Recording {
                pad,
                input,
                len,
                quiet,
            } => {
                let Some(buf) = self.buf.as_mut() else {
                    self.state = State::Idle;
                    return (Some(PadRecState::Idle), None);
                };
                let s = x[input];
                buf[len] = s;
                let len = len + 1;
                let quiet = if s.abs() < THRESHOLD { quiet + 1 } else { 0 };
                if len >= buf.len() || quiet >= self.silence_stop {
                    let done = self.finish(pad, len);
                    return (Some(PadRecState::Idle), done);
                }
                self.state = State::Recording {
                    pad,
                    input,
                    len,
                    quiet,
                };
                (None, None)
            }
        }
    }
}

pub fn buffer_len(sample_rate: u32) -> usize {
    (MAX_SECONDS * sample_rate as f32) as usize
}

/// Cuts trailing silence and fades the end (control side, after recording).
pub fn trim(data: &[f32], sample_rate: u32) -> Vec<f32> {
    let last = data.iter().rposition(|s| s.abs() >= THRESHOLD).unwrap_or(0);
    let tail = (0.05 * sample_rate as f32) as usize;
    let end = (last + tail).min(data.len());
    let mut out = data[..end].to_vec();
    let fade = ((0.005 * sample_rate as f32) as usize).min(out.len());
    let n = out.len();
    for (k, s) in out[n - fade..].iter_mut().enumerate() {
        *s *= 1.0 - k as f32 / fade as f32;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_on_sound_with_pre_roll_and_stops_after_silence() {
        let sr = 48_000;
        let mut r = PadRecorder::new(sr);
        assert!(r.arm(3, 1));
        let input = |t: u64| {
            if (1000..1100).contains(&t) {
                0.5
            } else if (900..1000).contains(&t) {
                0.01 // soft attack below the threshold
            } else {
                0.0
            }
        };
        let mut finished = None;
        for t in 0..200_000u64 {
            let (_, done) = r.tick(t, [0.0, input(t)], |_, c| Some(input(c)));
            if done.is_some() {
                finished = done;
                break;
            }
        }
        let f = finished.expect("stops after silence");
        assert_eq!(f.pad, 3);
        // 10 ms pre-roll (480 samples) includes the soft attack before the trigger.
        assert_eq!(f.data[480 - 100], 0.01);
        assert_eq!(f.data[480], 0.5);
        let trimmed = trim(&f.data[..f.len], sr);
        assert_eq!(trimmed.len(), 480 + 100 - 1 + 2400);
    }
}

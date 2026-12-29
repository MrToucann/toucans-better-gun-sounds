//! Voice sources. The tail and the distant rumble are filtered from the pack's samples while
//! they play, so scheduling a shot never copies them. Frames must be read in order, once.

use std::sync::Arc;

use super::filters::{Lp2, lp_a};

/// 10 ms swell so the tail fuses with the dry blast.
const TAIL_FADE: usize = 480;
/// 120 ms swell: the distant rumble never has an attack of its own.
const DISTANT_FADE: usize = 5_760;
/// Swapping and shifting the channels by 7 ms decorrelates the rumble from the tail.
const SKEW: usize = 336;

/// `lowpass` one sample at a time: bypassed when effectively open.
#[derive(Clone, Copy)]
struct Stream {
    lp: Lp2,
    a: f32,
}

impl Stream {
    fn new(cutoff_hz: f32) -> Self {
        Self {
            lp: Lp2::default(),
            a: lp_a(cutoff_hz),
        }
    }

    #[inline]
    fn run(&mut self, x: f32) -> f32 {
        if self.a == 0.0 {
            x
        } else {
            self.lp.run(x, self.a)
        }
    }
}

#[inline]
fn swell(x: f32, i: usize, len: usize) -> f32 {
    if i < len {
        x * (i as f32 / len as f32)
    } else {
        x
    }
}

/// The recorded tail: gain, air low-pass, swell, pan.
#[derive(Clone)]
pub(super) struct Tail {
    samples: Arc<[[f32; 2]]>,
    gain: f32,
    pan: [f32; 2],
    lp: [Stream; 2],
    /// Source frames per output frame.
    rate: f32,
}

impl Tail {
    pub(super) fn new(
        samples: &Arc<[[f32; 2]]>,
        gain: f32,
        cutoff_hz: f32,
        pan: [f32; 2],
        rate: f32,
    ) -> Self {
        Self {
            samples: Arc::clone(samples),
            gain,
            pan,
            lp: [Stream::new(cutoff_hz); 2],
            rate,
        }
    }

    fn len(&self) -> usize {
        if (self.rate - 1.0).abs() <= 1e-3 {
            self.samples.len()
        } else {
            (self.samples.len() as f32 / self.rate) as usize
        }
    }

    /// Catmull-Rom read of channel `c` at output frame `i`.
    #[inline]
    fn read(&self, c: usize, i: usize) -> f32 {
        if (self.rate - 1.0).abs() <= 1e-3 {
            return self.samples[i][c];
        }
        let pos = i as f64 * f64::from(self.rate);
        let k = pos as usize;
        let t = (pos - k as f64) as f32;
        let at = |j: usize| self.samples.get(j).map_or(0.0, |f| f[c]);
        let (p0, p1, p2, p3) = (at(k.saturating_sub(1)), at(k), at(k + 1), at(k + 2));
        p1 + 0.5
            * t
            * (p2 - p0
                + t * (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3 + t * (3.0 * (p1 - p2) + p3 - p0)))
    }

    /// Channel `c` of frame `i`.
    #[inline]
    fn sample(&mut self, c: usize, i: usize) -> f32 {
        let x = self.read(c, i);
        let x = self.lp[c].run(x * self.gain);
        swell(x, i, TAIL_FADE) * self.pan[c]
    }
}

/// One dark rumble off the horizon: the tail again, quieter and duller, channels swapped.
pub(super) struct Rumble {
    tail: Tail,
    gain: f32,
    lp: [Stream; 2],
}

impl Rumble {
    pub(super) fn new(tail: Tail, gain: f32, cutoff_hz: f32) -> Self {
        Self {
            tail,
            gain,
            lp: [Stream::new(cutoff_hz); 2],
        }
    }

    #[inline]
    fn sample(&mut self, c: usize, i: usize) -> f32 {
        let x = self.lp[c].run(self.tail.sample(c, i) * self.gain);
        swell(x, i, DISTANT_FADE)
    }

    #[inline]
    fn frame(&mut self, i: usize) -> [f32; 2] {
        let len = self.tail.len();
        let left = if i < len { self.sample(1, i) } else { 0.0 };
        let right = i
            .checked_sub(SKEW)
            .filter(|&j| j < len)
            .map_or(0.0, |j| self.sample(0, j));
        [left, right]
    }
}

pub(super) enum Source {
    Buffer(Vec<[f32; 2]>),
    /// With the `Param::Tail` level.
    Tail(Tail, f32),
    Rumble(Rumble),
}

impl Source {
    pub(super) fn len(&self) -> usize {
        match self {
            Self::Buffer(frames) => frames.len(),
            Self::Tail(tail, _) => tail.len(),
            Self::Rumble(rumble) if rumble.tail.samples.is_empty() => 0,
            Self::Rumble(rumble) => rumble.tail.len() + SKEW,
        }
    }

    /// Adds frames `from..from + out.len()` into `out`.
    pub(super) fn mix(&mut self, from: usize, out: &mut [[f32; 2]]) {
        let add = |out: &mut [f32; 2], frame: [f32; 2]| {
            out[0] += frame[0];
            out[1] += frame[1];
        };
        match self {
            Self::Buffer(frames) => {
                out.iter_mut()
                    .zip(&frames[from..])
                    .for_each(|(o, f)| add(o, *f));
            }
            Self::Tail(tail, level) => {
                for (i, o) in (from..).zip(out) {
                    add(o, [tail.sample(0, i) * *level, tail.sample(1, i) * *level]);
                }
            }
            Self::Rumble(rumble) => {
                for (i, o) in (from..).zip(out) {
                    add(o, rumble.frame(i));
                }
            }
        }
    }
}

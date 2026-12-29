//! Shared DSP primitives (spec section 0).

use std::f32::consts::TAU;

pub(crate) const FS: f32 = 48_000.0;

#[derive(Clone, Copy)]
pub struct OnePole {
    a: f32,
    z: f32,
}

impl OnePole {
    pub fn new(cutoff_hz: f32) -> Self {
        Self {
            a: 1.0 - (-TAU * cutoff_hz.min(0.45 * FS) / FS).exp(),
            z: 0.0,
        }
    }

    pub fn low(&mut self, x: f32) -> f32 {
        if !x.is_finite() {
            return self.z;
        }
        self.z += self.a * (x - self.z);
        if self.z.abs() < 1e-20 {
            self.z = 0.0;
        }
        self.z
    }
}

/// BGS's feedback coefficient; 0 (bypass) from 19 kHz up.
pub(crate) fn lp_a(fc: f32) -> f32 {
    if fc >= 19_000.0 {
        0.0
    } else {
        (-TAU * fc / FS).exp()
    }
}

/// Two cascaded one-poles. The coefficient is passed per sample so it can sweep.
#[derive(Clone, Copy, Default)]
pub(crate) struct Lp2 {
    z1: f32,
    z2: f32,
}

impl Lp2 {
    pub(crate) fn run(&mut self, x: f32, a: f32) -> f32 {
        self.z1 = x + (self.z1 - x) * a;
        self.z2 = self.z1 + (self.z2 - self.z1) * a;
        if self.z2.abs() < 1e-20 {
            self.z2 = 0.0;
        }
        self.z2
    }
}

pub(crate) fn db(value: f32) -> f32 {
    10.0_f32.powf(value / 20.0)
}

pub(crate) fn smoothstep(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// xorshift32.
pub(crate) struct Rng(pub u32);

impl Rng {
    pub(crate) fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }

    pub(crate) fn unit(&mut self) -> f32 {
        (self.next() & 0x00FF_FFFF) as f32 / 16_777_215.0
    }

    pub(crate) fn noise(&mut self) -> f32 {
        2.0 * self.unit() - 1.0
    }
}

/// Two-pole low-pass in place; skipped when effectively open.
pub(crate) fn lowpass(buf: &mut [f32], cutoff_hz: f32) {
    let a = lp_a(cutoff_hz);
    if a == 0.0 {
        return;
    }
    let mut lp = Lp2::default();
    buf.iter_mut().for_each(|x| *x = lp.run(*x, a));
}

/// [`lowpass`] over equally long buffers, four in lockstep. Each recursive filter waits on its
/// own last sample, so independent ones overlap in the CPU pipeline.
pub(crate) fn lowpass_many(bufs: &mut [(Vec<f32>, f32)]) {
    for group in bufs.chunks_mut(4) {
        match group {
            [a, b, c, d] if [a.1, b.1, c.1, d.1].iter().all(|&hz| lp_a(hz) != 0.0) => {
                let k = [a.1, b.1, c.1, d.1].map(lp_a);
                let mut lp = [Lp2::default(); 4];
                let samples = a.0.iter_mut().zip(&mut b.0).zip(&mut c.0).zip(&mut d.0);
                for (((a, b), c), d) in samples {
                    *a = lp[0].run(*a, k[0]);
                    *b = lp[1].run(*b, k[1]);
                    *c = lp[2].run(*c, k[2]);
                    *d = lp[3].run(*d, k[3]);
                }
            }
            _ => group.iter_mut().for_each(|(buf, hz)| lowpass(buf, *hz)),
        }
    }
}

pub(crate) fn high_shelf(buf: &mut [f32], cutoff_hz: f32, gain_db: f32) {
    let (mut lp, a, g) = (Lp2::default(), lp_a(cutoff_hz), db(gain_db));
    for x in buf {
        let low = lp.run(*x, a);
        *x = low + (*x - low) * g;
    }
}

/// RBJ peaking EQ with BGS's `alpha = sin(w0) / Q`.
pub(crate) fn peaking(buf: &mut [f32], hz: f32, q: f32, gain_db: f32) {
    let amp = 10.0_f32.powf(gain_db / 40.0);
    let (sin, cos) = (TAU * hz / FS).sin_cos();
    let alpha = sin / q;
    let a0 = 1.0 + alpha / amp;
    let (b0, b1, b2) = (
        (1.0 + alpha * amp) / a0,
        -2.0 * cos / a0,
        (1.0 - alpha * amp) / a0,
    );
    let a2 = (1.0 - alpha / amp) / a0;
    let (mut s1, mut s2) = (0.0, 0.0);
    for x in buf {
        let y = b0 * *x + s1;
        s1 = b1 * *x - b1 * y + s2;
        s2 = b2 * *x - a2 * y;
        *x = y;
    }
}

/// 2nd-order RBJ low-shelf at 200 Hz (`S = 1`), Direct Form I.
#[derive(Clone, Copy)]
pub(crate) struct LowShelf {
    b: [f32; 3],
    a: [f32; 2],
    x: [f32; 2],
    y: [f32; 2],
}

impl LowShelf {
    pub(crate) fn new(gain_db: f32) -> Self {
        let mut shelf = Self {
            b: [1.0, 0.0, 0.0],
            a: [0.0; 2],
            x: [0.0; 2],
            y: [0.0; 2],
        };
        shelf.set_gain(gain_db);
        shelf
    }

    /// Changes the coefficients and keeps the filter state.
    pub(crate) fn set_gain(&mut self, gain_db: f32) {
        let amp = 10.0_f64.powf(f64::from(gain_db) / 40.0);
        let (sin, cos) = (std::f64::consts::TAU * 200.0 / f64::from(FS)).sin_cos();
        let k = 2.0 * amp.sqrt() * sin * std::f64::consts::FRAC_1_SQRT_2;
        let (up, down) = (amp + 1.0, amp - 1.0);
        let a0 = up + down * cos + k;
        self.b = [
            amp * (up - down * cos + k),
            2.0 * amp * (down - up * cos),
            amp * (up - down * cos - k),
        ]
        .map(|v| (v / a0) as f32);
        self.a = [-2.0 * (down + up * cos), up + down * cos - k].map(|v| (v / a0) as f32);
    }

    pub(crate) fn clear(&mut self) {
        (self.x, self.y) = ([0.0; 2], [0.0; 2]);
    }

    pub(crate) fn process(&mut self, x: f32) -> f32 {
        let x = if x.is_finite() { x } else { 0.0 };
        let mut y = self.b[0] * x + self.b[1] * self.x[0] + self.b[2] * self.x[1]
            - self.a[0] * self.y[0]
            - self.a[1] * self.y[1];
        if !y.is_finite() || y.abs() < 1e-20 {
            y = 0.0;
        }
        self.x = [x, self.x[0]];
        self.y = [y, self.y[0]];
        y
    }
}

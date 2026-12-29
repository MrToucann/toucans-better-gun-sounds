//! HRTF + ITD, velvet-noise reflections and the 4-band reverb (spec sections 4 and 5).

use super::filters::{FS, Lp2, OnePole, Rng, lp_a, smoothstep};
use crate::acoustics::{AIR_COEFF, EnvironmentProfile};

const MAX_ITD: usize = 60;

/// BGS's 3-band head model (`0x180040b80`, `0x1800542d0`).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Hrtf {
    /// Delay of the far ear in samples.
    pub itd: usize,
    pub far: usize,
    /// `[ear][low, mid, high]`.
    pub gains: [[f32; 3]; 2],
}

impl Hrtf {
    /// `lat` is -1 (left) to 1 (right), `behind` 0..1.
    pub(crate) fn new(lat: f32, behind: f32, eff: f32) -> Self {
        let lat = if lat.is_finite() {
            lat.clamp(-1.0, 1.0)
        } else {
            0.0
        };
        let a = lat.abs();
        let itd_s = (a.sin() + a) * 0.000_255 * eff.min(1.2);
        let itd = ((itd_s * FS).round() as usize).min(MAX_ITD);
        let scale = a.powf(0.8) * eff;
        let back = behind.max(0.0) * eff.min(1.0);
        let band = |mult: f32, back_db: f32| {
            let shadow = 10.0_f32.powf(-(scale * mult).min(32.0) / 20.0);
            let near =
                (2.0 / (shadow * shadow + 1.0)).sqrt() * 10.0_f32.powf(back * back_db / 20.0);
            [near, near * shadow]
        };
        let (lo0, lo1, mid, hi) = (
            band(5.0, 0.0),
            band(8.0, -0.5),
            band(14.0, -2.0),
            band(20.0, -5.0),
        );
        let far = usize::from(lat < 0.0);
        let mut gains = [[0.0; 3]; 2];
        for (ear, g) in gains.iter_mut().enumerate() {
            let side = usize::from(ear == far);
            *g = [0.5 * (lo0[side] + lo1[side]), mid[side], hi[side]];
        }
        Self { itd, far, gains }
    }

    /// Adds `mono` into `out` from frame `at`, growing it as needed.
    pub(crate) fn mix(
        &self,
        mono: impl ExactSizeIterator<Item = f32>,
        out: &mut Vec<[f32; 2]>,
        at: usize,
    ) {
        let end = at + mono.len() + self.itd;
        if out.len() < end {
            out.resize(end, [0.0; 2]);
        }
        let (mut low, mut top) = (OnePole::new(1_000.0), OnePole::new(4_000.0));
        for (i, x) in mono.enumerate() {
            let l = low.low(x);
            let h = x - top.low(x);
            let m = x - l - h;
            for ear in 0..2 {
                let lag = if ear == self.far { self.itd } else { 0 };
                let g = self.gains[ear];
                out[at + i + lag][ear] += g[0] * l + g[1] * m + g[2] * h;
            }
        }
    }

    pub(crate) fn render(&self, mono: &[f32]) -> Vec<[f32; 2]> {
        let mut out = Vec::new();
        self.mix(mono.iter().copied(), &mut out, 0);
        out
    }
}

pub(crate) const VELVET_TAPS: usize = 14;

/// 14-tap velvet-noise diffuser (`0x180037520`), energy preserving.
pub(crate) fn velvet(input: &[f32], dur_s: f32, diffusion: f32, seed: u32) -> Vec<f32> {
    let mut rng = Rng(0x5EED_1234 ^ seed.wrapping_add(1).wrapping_mul(0x9E37_79B9));
    let taps: [(usize, f32); VELVET_TAPS] = std::array::from_fn(|t| {
        let pos = (t as f32 + rng.unit()) / VELVET_TAPS as f32;
        let sign = if rng.next() & 0x100 == 0 { 1.0 } else { -1.0 };
        ((pos * dur_s * FS) as usize, sign * (-2.5 * pos).exp())
    });
    let wet = (diffusion * 0.85).clamp(0.0, 1.0);
    let norm = (wet / taps.iter().map(|t| t.1 * t.1).sum::<f32>()).sqrt();
    let dry = (1.0 - wet).sqrt();
    let mut out = vec![0.0; input.len() + (dur_s * FS) as usize + 1];
    out.iter_mut().zip(input).for_each(|(o, x)| *o = dry * x);
    for (at, gain) in taps {
        for (o, x) in out[at..].iter_mut().zip(input) {
            *o += gain * norm * x;
        }
    }
    out
}

/// Level trim for very close walls, whose dense early copies comb-filter the blast. `path_m`
/// is shooter -> wall -> listener, so a wall 4 m away is about 8 m of path.
pub(crate) fn close_wall_damping(path_m: f32) -> f32 {
    0.55 + 0.45 * smoothstep((path_m - 2.0) / 6.0)
}

/// Reflection air/bounce cutoff.
pub(crate) fn echo_cutoff_hz(path_m: f32, bounce: u8, muffle: f32) -> f32 {
    let loss = (2.0 * (path_m.max(0.0) / 42.0).powf(1.25) + f32::from(bounce)) * muffle;
    (20_000.0 / (1.0 + loss)).clamp(250.0, 20_000.0)
}

const BAND_HZ: [f32; 4] = [125.0, 500.0, 2000.0, 6000.0];
const PULSE_EVERY: usize = 32;
const GRAINS: usize = 8;
const AZIMUTHS: usize = 8;
const MAX_IR_S: f32 = 2.0;

/// What one impulse response depends on, quantized so that bursts reuse it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct IrKey {
    /// 50 ms steps of RT60 after `reverb_length`.
    rate: u32,
    /// Per band: centre of the histogram energy (2 ms bins) and its level (3 dB steps).
    centre: [u32; 4],
    level: [i32; 4],
    onset: u32,
    dist: u32,
    cutoff: u32,
    lat: i32,
    behind: u32,
}

impl IrKey {
    /// `None` when nothing reflects.
    pub(crate) fn new(
        env: &EnvironmentProfile,
        reverb_length: f32,
        dist_m: f32,
        cutoff_hz: f32,
        lat: f32,
        behind: f32,
    ) -> Option<Self> {
        let rt60 = env.rt60_s.clamp(0.08, 8.0);
        let decay_exp = (1.0 / reverb_length.max(0.2) - 1.0) * (13.8 / rt60);
        let rt = 13.8 / (13.8 / rt60 + decay_exp);
        let mut sum = [0.0_f32; 4];
        let mut moment = [0.0_f32; 4];
        let mut onset = None;
        for (i, bin) in env.decay_bins.iter().enumerate() {
            for b in 0..4 {
                sum[b] += bin[b];
                moment[b] += bin[b] * i as f32;
            }
            if onset.is_none() && bin.iter().any(|&e| e > 0.0) {
                onset = Some(i as u32);
            }
        }
        let top = sum.iter().fold(0.0_f32, |m, &e| m.max(e));
        if top <= 0.0 || !top.is_finite() {
            return None;
        }
        Some(Self {
            rate: (rt * 20.0).round() as u32,
            centre: std::array::from_fn(|b| (moment[b] / sum[b].max(1e-12)).round() as u32),
            level: std::array::from_fn(|b| {
                // Via `ln`: `log10f` would raise the required glibc version.
                let db = 10.0 * (sum[b] / top).max(1e-6).ln() * std::f32::consts::LOG10_E;
                (db / 3.0).round() as i32
            }),
            onset: onset.unwrap_or(0),
            dist: (dist_m / 10.0).round() as u32,
            cutoff: (cutoff_hz.clamp(250.0, 20_000.0).log2() * 3.0).round() as u32,
            lat: (lat * 4.0).round() as i32,
            behind: (behind * 2.0).round() as u32,
        })
    }

    /// Per-band RT60 in seconds. Higher bands never outlast lower ones.
    fn band_rt(&self) -> [f32; 4] {
        let rt = (self.rate as f32 / 20.0).max(0.08);
        let mid = (self.centre[1] + self.centre[2]).max(1) as f32 * 0.5;
        let mut limit = MAX_IR_S * 2.0;
        std::array::from_fn(|b| {
            let ratio = (self.centre[b] as f32 / mid).clamp(0.3, 1.6);
            // Air absorption alone limits the decay time of each band.
            let air = 13.8 / (343.0 * -AIR_COEFF[b]);
            limit = limit.min(1.0 / (1.0 / (rt * ratio) + 1.0 / air));
            limit
        })
    }

    /// Stereo IR, unit energy before band weighting: sparse velvet pulses from 8 azimuths in
    /// 4 bands under an 8-grain envelope, then the `0x180050b20` blend.
    pub(crate) fn build(&self) -> Vec<[f32; 2]> {
        let rt = self.band_rt();
        let pre = (0.005 * FS) as usize + self.onset.min(100) as usize * 96;
        let len = pre + ((rt[0] * 0.9).clamp(0.05, MAX_IR_S) * FS) as usize;
        let mut rng = Rng(0x1234_ABCD);
        let grains: [f32; GRAINS + 1] = std::array::from_fn(|_| 0.6 + 0.8 * rng.unit());
        let heads: [Hrtf; AZIMUTHS] = std::array::from_fn(|k| {
            let az = std::f32::consts::TAU * (k as f32 + 0.5) / AZIMUTHS as f32;
            Hrtf::new(az.sin(), (-az.cos()).max(0.0), 1.0)
        });
        // `[band][ear]` pulse trains.
        let mut bands: [[Vec<f32>; 2]; 4] =
            std::array::from_fn(|_| std::array::from_fn(|_| vec![0.0; len]));
        for start in (pre..len).step_by(PULSE_EVERY) {
            let at = start + (rng.next() as usize % PULSE_EVERY);
            let head = heads[rng.next() as usize % AZIMUTHS];
            let sign = if rng.next() & 0x100 == 0 { 1.0 } else { -1.0 };
            let where_ = (start - pre) as f32 / (len - pre) as f32;
            let g = where_ * GRAINS as f32;
            let k = (g as usize).min(GRAINS - 1);
            let grain = grains[k] + (grains[k + 1] - grains[k]) * (g - k as f32);
            let fade = 1.0 - smoothstep((where_ - 0.8) / 0.2);
            let t = (start - pre) as f32 / FS;
            for (b, band) in bands.iter_mut().enumerate() {
                let amp = sign * grain * fade * (-6.9 * t / rt[b]).exp();
                for (ear, buf) in band.iter_mut().enumerate() {
                    let lag = if ear == head.far { head.itd } else { 0 };
                    if let Some(x) = buf.get_mut(at + lag) {
                        // Bands 0 and 1 sit below the 1 kHz crossover.
                        *x += amp * head.gains[ear][b.saturating_sub(1)];
                    }
                }
            }
        }

        let cutoff = 2.0_f32.powf(self.cutoff as f32 / 3.0);
        let dist = self.dist as f32 * 10.0;
        let weight: [f32; 4] = std::array::from_fn(|b| {
            let w = 1.0 / (1.0 + (BAND_HZ[b] / cutoff).powi(2)).powi(2);
            let level = 10.0_f32.powf(self.level[b] as f32 * 3.0 / 20.0);
            w * level * (dist * AIR_COEFF[b]).exp()
        });
        let edges = [lp_a(250.0), lp_a(1_000.0), lp_a(4_000.0)];
        let mut stereo = vec![[0.0_f32; 2]; len];
        let mut energy = 0.0_f64;
        for ear in 0..2 {
            let mut lp = [Lp2::default(); 6];
            for (i, frame) in stereo.iter_mut().enumerate() {
                let (mid, high, top) = (bands[1][ear][i], bands[2][ear][i], bands[3][ear][i]);
                let parts = [
                    lp[0].run(bands[0][ear][i], edges[0]),
                    lp[1].run(mid, edges[1]) - lp[2].run(mid, edges[0]),
                    lp[3].run(high, edges[2]) - lp[4].run(high, edges[1]),
                    top - lp[5].run(top, edges[2]),
                ];
                // Equal loudness per band before the spectral weighting.
                const NORM: [f32; 4] = [11.0, 6.0, 2.5, 1.0];
                let mut out = 0.0;
                for b in 0..4 {
                    let x = parts[b] * NORM[b];
                    energy += f64::from(x * x) * 0.125;
                    out += x * weight[b];
                }
                frame[ear] = out;
            }
        }
        let norm = (1.0 / energy.max(1e-12)).sqrt() as f32;

        // 2-pole LP, then 0.64 of the mid through the head at the shot's bearing + 0.40 direct.
        let a = lp_a(cutoff);
        let mut lp = [Lp2::default(); 2];
        stereo.iter_mut().for_each(|f| {
            *f = std::array::from_fn(|c| lp[c].run(f[c] * norm, a));
        });
        let head = Hrtf::new(self.lat as f32 / 4.0, self.behind as f32 / 2.0, 1.0);
        let mut out: Vec<[f32; 2]> = stereo.iter().map(|f| f.map(|x| 0.40 * x)).collect();
        head.mix(stereo.iter().map(|f| (f[0] + f[1]) * 0.64), &mut out, 0);
        out
    }
}

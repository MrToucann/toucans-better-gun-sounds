//! BGS dry-shot synthesis (spec sections 1 and 2).

use std::f64::consts::TAU;
use std::sync::LazyLock;

use super::filters::{FS, Lp2, OnePole, Rng, db, high_shelf, lowpass, lp_a, peaking, smoothstep};
use crate::weapons::WeaponClass;

pub(crate) struct BodyParams {
    tau_body: f32,
    tau_tail: f32,
    body_noise: f32,
    mix: f32,
    pub cat_tail_scale: f32,
    sup_tau: f32,
    sup_extra: f32,
    eq_low: f32,
    eq_hi: f32,
    snap: f32,
}

#[rustfmt::skip]
pub(crate) fn body_params(class: WeaponClass) -> BodyParams {
    let v: [f32; 10] = match class {
        WeaponClass::Pistol   => [0.045, 0.004, 0.80, 0.80, 0.75, 0.042, 1.00, 5.0, -4.0, 1.0],
        WeaponClass::Revolver => [0.060, 0.006, 1.00, 1.10, 1.10, 0.048, 1.00, 4.0,  0.0, 0.0],
        WeaponClass::Smg      => [0.040, 0.004, 0.75, 0.80, 0.70, 0.045, 1.00, 3.0, -2.0, 0.0],
        WeaponClass::Shotgun  => [0.090, 0.009, 1.00, 1.40, 2.00, 0.070, 1.15, 0.0,  0.0, 0.0],
        WeaponClass::Rifle    => [0.065, 0.006, 1.00, 1.00, 1.00, 0.058, 1.10, 0.0,  0.0, 0.0],
        WeaponClass::Sniper   => [0.090, 0.010, 1.10, 1.30, 4.50, 0.075, 1.20, 0.0,  0.0, 0.0],
        WeaponClass::Lmg      => [0.070, 0.007, 1.00, 1.15, 1.20, 0.060, 1.10, 0.0,  0.0, 0.0],
    };
    let [tau_body, tau_tail, body_noise, mix, cat_tail_scale, sup_tau, sup_extra, eq_low, eq_hi, snap] = v;
    BodyParams { tau_body, tau_tail, body_noise, mix, cat_tail_scale, sup_tau, sup_extra, eq_low, eq_hi, snap }
}

/// Settings already resolved for one weapon.
pub(crate) struct Shaping {
    pub suppressed: bool,
    pub dry_gain: f32,
    pub thump: f32,
    pub punch: f32,
    pub snap: f32,
    pub treble_db: f32,
    pub gas: f32,
    pub body: f32,
    pub warmth: f32,
}

/// 4-point Catmull-Rom read of `clip` at a fractional position.
fn cubic(clip: &[f32], pos: f32) -> f32 {
    let i = pos as usize;
    let t = pos - i as f32;
    let at = |k: usize| clip.get(k).copied().unwrap_or(0.0);
    let (p0, p1, p2, p3) = (at(i.saturating_sub(1)), at(i), at(i + 1), at(i + 2));
    p1 + 0.5
        * t
        * (p2 - p0 + t * (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3 + t * (3.0 * (p1 - p2) + p3 - p0)))
}

/// Plays `buf` at `rate` (below 1 is longer and lower); untouched at 1.
pub(crate) fn stretch(buf: Vec<f32>, rate: f32) -> Vec<f32> {
    if (rate - 1.0).abs() <= 1e-3 {
        return buf;
    }
    (0..(buf.len() as f32 / rate) as usize)
        .map(|i| cubic(&buf, i as f32 * rate))
        .collect()
}

/// `(onset s, gap to the second click s, unlock Hz, return Hz, level)`.
fn action_of(class: WeaponClass) -> (f32, f32, f32, f32, f32) {
    match class {
        WeaponClass::Pistol => (0.022, 0.013, 3_900.0, 2_700.0, 0.22),
        WeaponClass::Revolver => (0.030, 0.010, 3_300.0, 2_300.0, 0.14),
        WeaponClass::Smg => (0.019, 0.011, 4_200.0, 3_000.0, 0.09),
        WeaponClass::Shotgun => (0.032, 0.016, 2_100.0, 1_500.0, 0.28),
        WeaponClass::Rifle => (0.021, 0.012, 3_400.0, 2_300.0, 0.10),
        WeaponClass::Sniper => (0.034, 0.018, 2_800.0, 1_900.0, 0.28),
        WeaponClass::Lmg => (0.020, 0.012, 2_600.0, 1_800.0, 0.08),
    }
}

/// Full first-person balance inside this muzzle-to-camera distance, none from the second.
const NEAR_M: f32 = 0.9;
const FAR_M: f32 = 1.5;
pub(crate) const NEAR_ACTION_BOOST: f32 = 0.2;
pub(crate) const NEAR_SHELF_HZ: f32 = 4_000.0;
pub(crate) const NEAR_SHELF_DB: f32 = 1.75;

/// `1` for the player's own shot in first person, blending to `0` in third person.
pub(crate) fn first_person_weight(mine: bool, dist_m: f32) -> f32 {
    if mine && dist_m.is_finite() {
        1.0 - smoothstep((dist_m - NEAR_M) / (FAR_M - NEAR_M))
    } else {
        0.0
    }
}

/// Mixes the bolt or slide cycle behind the blast, recorded if the pack has one.
pub(crate) fn add_action(
    out: &mut Vec<f32>,
    recorded: Option<&[f32]>,
    class: WeaponClass,
    suppressed: bool,
    amount: f32,
    time_scale: f32,
) {
    let (onset, gap, unlock, ret, level) = action_of(class);
    let start = (onset / time_scale * FS) as usize;
    // Without a blast to mask it, the action is the more tactile. Loud automatics get half the
    // level and less ring, or it stacks into a metallic ping in small rooms.
    let loud_auto = !suppressed
        && matches!(
            class,
            WeaponClass::Rifle | WeaponClass::Smg | WeaponClass::Lmg
        );
    let gain = amount
        * if suppressed {
            1.6
        } else if loud_auto {
            0.5
        } else {
            1.0
        };
    let ring = if loud_auto { 0.6 } else { 1.0 };
    let clip = match recorded {
        Some(clip) => stretch(clip.to_vec(), time_scale)
            .into_iter()
            .map(|x| x * gain)
            .collect(),
        None => stretch(click_clack(gap, unlock, ret, ring), time_scale)
            .into_iter()
            .map(|x| x * gain * level)
            .collect::<Vec<f32>>(),
    };
    if out.len() < start + clip.len() {
        out.resize(start + clip.len(), 0.0);
    }
    out[start..]
        .iter_mut()
        .zip(&clip)
        .for_each(|(o, x)| *o += x);
}

/// Two ringing metallic taps. Its own noise seed leaves the engine's jitter sequence alone.
fn click_clack(gap: f32, unlock: f32, ret: f32, ring_level: f32) -> Vec<f32> {
    let mut rng = Rng(0x51DE_B017);
    let mut out = vec![0.0_f32; ((gap + 0.02) * FS) as usize];
    for (at, hz, level) in [(0.0, unlock, 0.7), (gap, ret, 1.0)] {
        let (mut lo, mut floor) = (Lp2::default(), Lp2::default());
        let (a_hi, a_lo) = (lp_a(hz * 1.6), lp_a(hz * 0.6));
        for (i, x) in out.iter_mut().skip((at * FS) as usize).enumerate() {
            let t = i as f32 / FS;
            let w = std::f32::consts::TAU * hz * t;
            let low = lo.run(rng.noise(), a_hi);
            let band = low - floor.run(low, a_lo);
            let ring = ring_level * (0.5 * w.sin() + 0.3 * (w * 1.73).sin());
            *x += (ring + 1.5 * band) * (-t / 0.0028).exp() * (t / 0.0003).min(1.0) * level;
        }
    }
    out
}

/// Grows `out` to `seconds` and returns that prefix.
fn span(out: &mut Vec<f32>, seconds: f32) -> &mut [f32] {
    let n = (seconds * FS) as usize;
    if out.len() < n {
        out.resize(n, 0.0);
    }
    &mut out[..n]
}

/// Per-sample decay factor of an f64 exponential envelope.
fn step(tau: f32) -> f64 {
    (-1.0 / (f64::from(FS) * f64::from(tau))).exp()
}

/// Sweeping body noise (`0x180010620`).
fn body_noise(out: &mut Vec<f32>, p: &BodyParams, gain: f32, rng: &mut Rng) {
    let (d_fast, d_body, d_tail) = (step(p.tau_body * 0.85), step(p.tau_body), step(p.tau_tail));
    let (mut e_fast, mut e_body, mut e_tail) = (1.0_f64, 1.0_f64, 1.0_f64);
    let hp_a = lp_a(130.0);
    let (mut lo, mut hp, mut rumble) = (Lp2::default(), Lp2::default(), Lp2::default());
    let (mut res, mut a_bp, mut a_tail) = (0.0, 0.0, 0.0);
    for (i, x) in span(out, p.tau_body * 9.0).iter_mut().enumerate() {
        let t = i as f32 / FS;
        if i % 32 == 0 {
            let fc = 260.0 + 2600.0 * (-t / (p.tau_body * 0.45)).exp();
            (res, a_bp) = ((6000.0 / fc).sqrt(), lp_a(fc));
            // The 6000 constant is read as samples: a 230 -> 70 Hz sweep.
            a_tail = lp_a(70.0 + 160.0 * (-(i as f32) / 6000.0).exp());
        }
        let n = rng.noise();
        let bp_in = lo.run(n, a_bp) * res;
        let bp = bp_in - hp.run(bp_in, hp_a);
        let tail_n = rumble.run(n, a_tail) * 7.0;
        let body = (p.mix * 0.55 * tail_n * e_body as f32 + bp * 1.7 * e_fast as f32)
            * smoothstep(t / 0.002);
        let click = (1.0 - t / p.tau_tail).max(0.0) * e_tail as f32 * smoothstep(t / 0.0004);
        *x += (body + click * p.mix * 0.5) * gain;
        (e_fast, e_body, e_tail) = (e_fast * d_fast, e_body * d_body, e_tail * d_tail);
    }
}

/// `(sine, envelope, fade-in)` of the thump. Only its level differs between shots.
static THUMP: LazyLock<Vec<[f32; 3]>> = LazyLock::new(|| {
    let (d_freq, d_amp) = (step(0.035_714_287), step(1.0 / 16.0));
    let (mut e_freq, mut e_amp, mut phase) = (1.0_f64, 1.0_f64, 0.0_f64);
    (0..(0.35 * FS) as usize)
        .map(|i| {
            phase += TAU * (48.0 + 70.0 * e_freq) / f64::from(FS);
            let wave = [
                phase.sin() as f32,
                e_amp as f32,
                smoothstep(i as f32 / FS / 0.003),
            ];
            (e_freq, e_amp) = (e_freq * d_freq, e_amp * d_amp);
            wave
        })
        .collect()
});

fn thump(out: &mut Vec<f32>, amount: f32) {
    for (x, &[sine, env, fade]) in span(out, 0.35).iter_mut().zip(THUMP.iter()) {
        *x += sine * amount * 1.2 * env * fade;
    }
}

/// Dual-band crack/snap transient (`0x180011a40`).
fn snap_transient(out: &mut Vec<f32>, amount: f32, rng: &mut Rng) {
    let (m1, m2, m3) = (step(0.0045), step(0.020), step(0.090));
    let (mut e1, mut e2, mut e3) = (1.0_f64, 1.0_f64, 1.0_f64);
    let (a9k, a1500, a350) = (lp_a(9000.0), lp_a(1500.0), lp_a(350.0));
    let [mut c1, mut c2, mut s1, mut s2] = [Lp2::default(); 4];
    let mut a_dyn = 0.0;
    for (i, x) in span(out, 0.5).iter_mut().enumerate() {
        let t = i as f32 / FS;
        if i % 32 == 0 {
            a_dyn = lp_a(900.0 + 6500.0 * (-t / 0.024).exp());
        }
        let hi = c1.run(rng.noise(), a9k);
        let crack = hi - c2.run(hi, a1500);
        let mid = s1.run(rng.noise(), a_dyn);
        let snap = mid - s2.run(mid, a350);
        let atk = (t / 0.0002).min(1.0);
        let gate = smoothstep((t - 0.002) / 0.010);
        let fade = 1.0 - smoothstep((t - 0.35) / 0.15);
        *x += (crack * 2.8 * atk * e1 as f32
            + snap * gate * fade * (0.45 * e2 as f32 + 0.75 * e3 as f32))
            * amount;
        (e1, e2, e3) = (e1 * m1, e2 * m2, e3 * m3);
    }
}

/// Suppressed gas/crack layer (`0x180011440`).
fn gas(out: &mut Vec<f32>, p: &BodyParams, amount: f32, rng: &mut Rng) {
    let tau = p.sup_tau * (0.92 + 0.16 * rng.unit());
    let amp = amount * (0.9 + 0.2 * rng.unit()) * 1.15;
    let (m1, m2) = (step(0.45 * tau), step(1.25 * tau));
    let (mut e1, mut e2) = (1.0_f64, 1.0_f64);
    let [mut top, mut floor, mut wobble, mut soft] = [Lp2::default(); 4];
    let (a700, a70, a2500) = (lp_a(700.0), lp_a(70.0), lp_a(2500.0));
    let mut a_dyn = 0.0;
    for (i, x) in span(out, tau * 8.0).iter_mut().enumerate() {
        let t = i as f32 / FS;
        if i % 32 == 0 {
            a_dyn = lp_a(2600.0 + 8500.0 * (-t / (tau * 1.1)).exp());
        }
        let low = top.run(rng.noise(), a_dyn);
        let hp = low - floor.run(low, a700);
        let flutter = (1.0 + 5.0 * wobble.run(rng.noise(), a70)).max(0.2);
        let shaped = hp - 0.55 * (hp - soft.run(hp, a2500));
        *x += shaped * amp * flutter * smoothstep(t / 0.0035) * (0.8 * e1 as f32 + 0.5 * e2 as f32);
        (e1, e2) = (e1 * m1, e2 * m2);
    }
}

/// 420 Hz warmth (`0x180037130`); `mix` is clamped to `0..=1` as in the original.
fn warmth(buf: &mut [f32], mix: f32) {
    let (mut lp, a, mix) = (Lp2::default(), lp_a(420.0), mix.min(1.0));
    for x in buf {
        let low = lp.run(*x, a);
        *x += (low * 1.3 - *x) * mix;
    }
}

/// The whole dry chain on one `levels.txt`-scaled clip.
pub(crate) fn dry_shot(clip: &[f32], class: WeaponClass, s: &Shaping, rng: &mut Rng) -> Vec<f32> {
    let p = body_params(class);
    let unsup = if s.suppressed { 0.0 } else { 1.0 };
    let sup = 1.0 - unsup;

    // Jitter: +-0.75 dB and +-1.5% pitch, with the 6..90 ms body bloom.
    let gain = db((rng.unit() - 0.5) * 1.5) * s.dry_gain;
    let rate = (rng.unit() - 0.5) * 0.03 + 1.0;
    let mut out: Vec<f32> = (0..(clip.len() as f32 / rate) as usize)
        .map(|i| {
            let pos = i as f32 * rate;
            let t_ms = pos / 48.0;
            let rise = smoothstep((t_ms - 6.0) / 39.0);
            let fall = smoothstep((t_ms - 65.0) / 25.0);
            cubic(clip, pos) * gain * (1.0 + unsup * 3.5 * rise * (1.0 - fall))
        })
        .collect();

    let noise_gain = (rng.unit() * 0.2 + 0.9) * unsup * s.dry_gain * p.body_noise;
    if noise_gain > 0.0 {
        body_noise(&mut out, &p, noise_gain, rng);
    }
    if s.thump > 0.0 {
        thump(&mut out, s.thump);
    }
    if s.punch > 0.0 {
        let drive = 1.0 + 5.0 * s.punch;
        let norm = (1.0 + 0.25 * s.punch) / drive.tanh();
        out.iter_mut().for_each(|x| *x = (*x * drive).tanh() * norm);
    }
    let snap = unsup * s.snap * p.snap;
    if snap > 0.0 {
        let (mut lp, a) = (Lp2::default(), lp_a(700.0));
        let (cut, trim) = (1.0 - db(-2.5 * snap), db(-3.0 * snap));
        out.iter_mut()
            .for_each(|x| *x = (*x - cut * lp.run(*x, a)) * trim);
        snap_transient(&mut out, s.dry_gain.min(1.5) * snap, rng);
    }
    let eq = sup * s.body;
    if eq > 0.0 && (p.eq_low != 0.0 || p.eq_hi != 0.0) {
        peaking(&mut out, 280.0, 1.6, p.eq_low * eq);
        peaking(&mut out, 2300.0, 1.8, p.eq_hi * eq);
    }
    let amount = sup * s.gas * s.dry_gain * p.sup_extra;
    if amount > 0.0 {
        gas(&mut out, &p, amount, rng);
    }
    high_shelf(&mut out, 2500.0, s.treble_db.min(12.0));
    if s.treble_db > 12.0 {
        high_shelf(&mut out, 5500.0, s.treble_db - 12.0);
    }
    if s.warmth > 0.0 {
        warmth(&mut out, s.warmth);
    }
    out
}

/// How often a strike on this material row throws a ricochet; soft surfaces never do.
pub(crate) fn ricochet_chance(material: u8) -> f32 {
    match material {
        3 => 0.22,
        4 => 0.06,
        1 | 2 | 5 | 7 | 8 => 0.0,
        _ => 0.15,
    }
}

/// A bullet entering water: a damped plunge thump, then a spray of filtered noise.
fn water_impact(rng: &mut Rng) -> Vec<f32> {
    let mut out = Vec::new();
    let (mut muffle, mut top, mut floor) = (
        OnePole::new(300.0),
        OnePole::new(4_500.0),
        OnePole::new(900.0),
    );
    let mut phase = 0.0_f32;
    for (i, x) in span(&mut out, 0.22).iter_mut().enumerate() {
        let t = i as f32 / FS;
        let noise = rng.noise();
        // The cavity closing: the pitch falls from 170 Hz towards 60 Hz.
        phase = (phase + std::f32::consts::TAU * (60.0 + 110.0 * (-t / 0.02).exp()) / FS)
            % std::f32::consts::TAU;
        let thump = (0.55 * phase.sin() + 1.5 * muffle.low(noise))
            * (t / 0.002).min(1.0)
            * (-t / 0.028).exp();
        let band = top.low(noise);
        let spray = (band - floor.low(band)) * smoothstep((t - 0.006) / 0.018) * (-t / 0.055).exp();
        let fade = 1.0 - smoothstep((t - 0.17) / 0.05);
        *x = (thump + 0.7 * spray) * fade;
    }
    out
}

/// A struck sheet-metal panel: three inharmonic modes that die within about 40 ms.
fn plate_clank(out: &mut Vec<f32>, rng: &mut Rng) {
    let at = (rng.unit() * 0.002 * FS) as usize;
    let len = ((0.035 + 0.010 * rng.unit()) * FS) as usize;
    if out.len() < at + len {
        out.resize(at + len, 0.0);
    }
    // (lowest Hz, spread Hz, decay s, level)
    for (base, spread, tau, level) in [
        (700.0, 250.0, 0.014, 0.055),
        (1_400.0, 500.0, 0.011, 0.042),
        (2_500.0, 700.0, 0.008, 0.028),
    ] {
        let hz = base + spread * rng.unit();
        for (i, x) in out[at..at + len].iter_mut().enumerate() {
            let t = i as f32 / FS;
            let env = (t / 0.0005).min(1.0) * (-t / tau).exp() * (1.0 - i as f32 / len as f32);
            *x += level * env * (std::f32::consts::TAU * hz * t).sin();
        }
    }
}

/// One bullet strike at 1 m: an 8-25 ms band-passed snap, glass tinkle, soft thud or
/// hollow-metal clank, and optionally the gritty whiz of a tumbling ricochet.
pub(crate) fn impact(material: u8, ricochet: bool, rng: &mut Rng) -> Vec<f32> {
    if material == 8 {
        return water_impact(rng);
    }
    // (seconds, band centre Hz, level, low thud level)
    let (seconds, centre, level, thud) = match material {
        1 => (0.019, 1_700.0, 0.80, 0.08), // plaster / stucco / plastic: a dry mid snap
        2 => (0.018, 900.0, 0.60, 0.25),   // wood
        3 => (0.016, 3_200.0, 0.85, 0.22), // metal
        4 => (0.022, 6_500.0, 0.75, 0.0),  // glass
        5 => (0.020, 1_200.0, 0.40, 0.15), // foliage
        6 => (0.014, 3_800.0, 0.80, 0.0),  // asphalt / stone
        7 => (0.025, 500.0, 0.45, 0.35),   // dirt
        _ => (0.014, 3_500.0, 0.80, 0.0),  // concrete
    };
    let mut out = Vec::new();
    let (mut high, mut low, mut body) = (
        OnePole::new(centre * 1.5),
        OnePole::new(centre * 0.5),
        OnePole::new(250.0),
    );
    for (i, x) in span(&mut out, seconds).iter_mut().enumerate() {
        let t = i as f32 / FS;
        let env = (t / 0.0004).min(1.0) * (-t / (seconds * 0.25)).exp() * (1.0 - t / seconds);
        let noise = rng.noise();
        *x = env * (level * (high.low(noise) - low.low(noise)) + 4.0 * thud * body.low(noise));
    }
    if material == 3 {
        plate_clank(&mut out, rng);
    }
    if material == 4 {
        // Sparse shards ringing after the crack.
        for _ in 0..4 {
            let at = (rng.unit() * 0.045 * FS) as usize;
            let hz = 4_000.0 + 4_000.0 * rng.unit();
            let ping = 720;
            if out.len() < at + ping {
                out.resize(at + ping, 0.0);
            }
            for (i, x) in out[at..at + ping].iter_mut().enumerate() {
                let t = i as f32 / FS;
                *x += 0.12 * (-t / 0.003).exp() * (std::f32::consts::TAU * hz * t).sin();
            }
        }
    }
    // Soft surfaces swallow the top end.
    if matches!(material, 2 | 5 | 7) {
        lowpass(&mut out, 1_800.0);
    }
    if ricochet {
        let metal = material == 3;
        let start = if metal {
            1_900.0 + 1_100.0 * rng.unit()
        } else {
            1_400.0 + 900.0 * rng.unit()
        };
        let end = 550.0 + 550.0 * rng.unit();
        let length = 0.09 + 0.09 * rng.unit();
        let tumble = 35.0 + 30.0 * rng.unit();
        let (amp, grit) = if metal { (0.11, 0.55) } else { (0.08, 0.70) };
        let len = (length * FS) as usize;
        let at = (0.004 * FS) as usize;
        if out.len() < at + len {
            out.resize(at + len, 0.0);
        }
        let (mut rough, mut air_top, mut air_floor) = (
            OnePole::new(900.0),
            OnePole::new(3_500.0),
            OnePole::new(1_200.0),
        );
        let mut phase = 0.0_f32;
        for (i, x) in out[at..at + len].iter_mut().enumerate() {
            let t = i as f32 / FS;
            let u = i as f32 / len as f32;
            let wobble = (std::f32::consts::TAU * tumble * t).sin();
            let hz = start * (end / start).powf(u.powf(0.65)) * (1.0 + 0.008 * wobble);
            phase = (phase + std::f32::consts::TAU * hz / FS) % std::f32::consts::TAU;
            let env = (t / 0.003).min(1.0) * (-3.5 * u).exp() * (1.0 - u);
            // The deformed bullet spins, so its loudness flutters.
            let flutter = 0.65 + 0.35 * wobble;
            // Slow noise roughens the tone and a band of air noise rides on it.
            let tone = phase.sin() * (1.0 + grit * 4.0 * rough.low(rng.noise()));
            let air = air_top.low(rng.noise());
            let whiz = air - air_floor.low(air);
            *x += amp * env * flutter * (tone + 2.5 * grit * whiz);
        }
    }
    out
}

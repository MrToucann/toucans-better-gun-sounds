//! Sidechain ducking of the title's own mix under close gunfire. The envelope runs on the
//! `bgs-audio` thread; the APU tap only reads one atomic gain.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU32, Ordering};

use crate::dsp::filters::{FS, db, smoothstep};

const UNITY_BITS: u32 = 0x3F80_0000; // 1.0_f32
/// Live gain for the APU tap. `'static`, so the callback's `user` pointer cannot dangle.
pub static DUCK_GAIN_BITS: AtomicU32 = AtomicU32::new(UNITY_BITS);

/// The slider value at which the dips below apply as written.
const NOMINAL: f32 = 0.7;
const DIP_OUTDOOR_DB: f32 = 5.0;
const DIP_INDOOR_DB: f32 = 7.5;
const RECOVERY_OUTDOOR_S: f32 = 0.18;
const RECOVERY_INDOOR_S: f32 = 0.33;
const MIN_GAIN: f32 = 0.15;
/// Below this gain the tap also takes some top end off.
const HIGH_CUT_BELOW: f32 = 0.78;
const MAX_CHANNELS: usize = 8;
const MAX_HITS: usize = 32;

#[derive(Clone, Copy)]
struct Hit {
    start: u64,
    dip_db: f32,
    recovery: f32,
}

/// Dips scheduled on the mixer clock; the deepest one wins, so full-auto fire never stacks.
#[derive(Default)]
pub struct DuckEnvelope {
    hits: Vec<Hit>,
}

impl DuckEnvelope {
    /// `loudness` is 0..=1: how close and loud the shot is at the listener.
    pub fn hit(&mut self, start: u64, loudness: f32, indoor: bool, amount: f32) {
        let (dip, recovery) = if indoor {
            (DIP_INDOOR_DB, RECOVERY_INDOOR_S)
        } else {
            (DIP_OUTDOOR_DB, RECOVERY_OUTDOOR_S)
        };
        let dip_db = dip * loudness.clamp(0.0, 1.0) * amount / NOMINAL;
        if !dip_db.is_finite() || dip_db <= 0.05 {
            return;
        }
        if self.hits.len() >= MAX_HITS {
            self.hits.remove(0);
        }
        self.hits.push(Hit { start, dip_db, recovery: recovery * FS });
    }

    pub fn clear(&mut self) {
        self.hits.clear();
    }

    /// Gain at mixer frame `now`; finished dips are dropped.
    pub fn gain_at(&mut self, now: u64) -> f32 {
        self.hits.retain(|h| (now.saturating_sub(h.start) as f32) < h.recovery);
        let deepest = self
            .hits
            .iter()
            .filter(|h| h.start <= now)
            .map(|h| h.dip_db * (1.0 - smoothstep((now - h.start) as f32 / h.recovery)))
            .fold(0.0_f32, f32::max);
        db(-deepest).clamp(MIN_GAIN, 1.0)
    }
}

/// Publishes `gain` for the tap.
pub fn publish(to: &AtomicU32, gain: f32) {
    to.store(gain.to_bits(), Ordering::Relaxed);
}

/// Scales one interleaved packet in place. State is per call, so streams cannot bleed.
pub fn apply(samples: &mut [f32], channels: usize, gain: f32) {
    let gain = if gain.is_finite() { gain.clamp(MIN_GAIN, 1.0) } else { 1.0 };
    if channels == 0 || (1.0 - gain).abs() < 1e-4 {
        return;
    }
    let clean = |x: f32| if x.is_finite() { x } else { 0.0 };
    if gain < HIGH_CUT_BELOW && channels <= MAX_CHANNELS {
        // One-pole coefficient: nearly open at the threshold, darker as the dip deepens.
        let a = 1.0 - 0.55 * ((HIGH_CUT_BELOW - gain) / 0.38).clamp(0.0, 1.0);
        let mut low = [0.0_f32; MAX_CHANNELS];
        for (state, &x) in low.iter_mut().zip(samples.iter().take(channels)) {
            *state = clean(x);
        }
        for frame in samples.chunks_mut(channels) {
            for (x, state) in frame.iter_mut().zip(low.iter_mut()) {
                *state += a * (clean(*x) - *state);
                *x = *state * gain;
            }
        }
    } else {
        samples.iter_mut().for_each(|x| *x = clean(*x) * gain);
    }
}

/// APU tap. The host passes a stream id as `rate` and a frame count as `sample_count`.
///
/// # Safety
/// `user` is zero or a `&'static AtomicU32`; `samples` is null or holds
/// `frames * channels` writable floats.
pub unsafe extern "C" fn apu_tap(
    user: usize,
    _stream_id: u32,
    channels: u16,
    samples: *mut f32,
    frames: usize,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if user == 0 || samples.is_null() || channels == 0 || frames == 0 {
            return;
        }
        // SAFETY: see above.
        let gain = f32::from_bits(unsafe { &*(user as *const AtomicU32) }.load(Ordering::Relaxed));
        let channels = usize::from(channels);
        let len = frames.saturating_mul(channels);
        if len > 1 << 24 {
            return;
        }
        // SAFETY: the host's buffer is exactly `len` floats.
        apply(unsafe { std::slice::from_raw_parts_mut(samples, len) }, channels, gain);
    }));
}

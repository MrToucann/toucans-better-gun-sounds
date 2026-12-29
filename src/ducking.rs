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
const DIP_OUTDOOR_DB: f32 = 3.5;
const DIP_INDOOR_DB: f32 = 4.8;
/// The dip glides in over a few APU packets (about 5.3 ms each) instead of stepping.
const ATTACK_S: f32 = 0.015;
const RECOVERY_OUTDOOR_S: f32 = 0.16;
const RECOVERY_INDOOR_S: f32 = 0.24;
const MIN_GAIN: f32 = 0.15;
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
        self.hits.push(Hit {
            start,
            dip_db,
            recovery: recovery * FS,
        });
    }

    /// True until every scheduled dip has recovered.
    pub fn is_active(&self) -> bool {
        !self.hits.is_empty()
    }

    pub fn clear(&mut self) {
        self.hits.clear();
    }

    /// Gain at mixer frame `now`; finished dips are dropped.
    pub fn gain_at(&mut self, now: u64) -> f32 {
        let attack = ATTACK_S * FS;
        self.hits
            .retain(|h| (now.saturating_sub(h.start) as f32) < attack + h.recovery);
        let deepest = self
            .hits
            .iter()
            .filter(|h| h.start <= now)
            .map(|h| {
                let age = (now - h.start) as f32;
                let shape = if age < attack {
                    smoothstep(age / attack)
                } else {
                    1.0 - smoothstep((age - attack) / h.recovery)
                };
                h.dip_db * shape
            })
            .fold(0.0_f32, f32::max);
        db(-deepest).clamp(MIN_GAIN, 1.0)
    }
}

/// Publishes `gain` for the tap.
pub fn publish(to: &AtomicU32, gain: f32) {
    to.store(gain.to_bits(), Ordering::Relaxed);
}

/// Scales one interleaved packet in place. Gain only, no filtering, so the game's bullet
/// impacts keep their top end.
pub fn apply(samples: &mut [f32], gain: f32) {
    let gain = if gain.is_finite() {
        gain.clamp(MIN_GAIN, 1.0)
    } else {
        1.0
    };
    if (1.0 - gain).abs() < 1e-4 {
        return;
    }
    samples
        .iter_mut()
        .for_each(|x| *x = if x.is_finite() { *x * gain } else { 0.0 });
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
        let len = frames.saturating_mul(usize::from(channels));
        if len > 1 << 24 {
            return;
        }
        // SAFETY: the host's buffer is exactly `len` floats.
        apply(
            unsafe { std::slice::from_raw_parts_mut(samples, len) },
            gain,
        );
    }));
}

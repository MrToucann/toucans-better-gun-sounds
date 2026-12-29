//! Sidechain ducking of the title's own mix under close gunfire. The envelope runs on the
//! `bgs-audio` thread; the APU tap reads one atomic gain and ramps each stream towards it.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use crate::dsp::filters::{FS, db, smoothstep};

const UNITY_BITS: u32 = 0x3F80_0000; // 1.0_f32
/// Longest gain ramp at the head of a packet.
const RAMP_FRAMES: usize = 64;
/// Streams whose last gain is remembered, by a hash of the stream id; 256 for the 8 hash bits.
const STREAM_SLOTS: usize = 256;

/// What the mixer publishes and where the tap left each stream. Lock-free.
pub struct DuckGain {
    target: AtomicU32,
    /// `stream id << 32 | gain bits`; zero is unused, as a gain never has all-zero bits.
    last: [AtomicU64; STREAM_SLOTS],
}

impl DuckGain {
    pub const fn new() -> Self {
        Self {
            target: AtomicU32::new(UNITY_BITS),
            last: [const { AtomicU64::new(0) }; STREAM_SLOTS],
        }
    }

    /// Where this packet's ramp starts and ends; the end is remembered for the stream. A stream
    /// seen for the first time has nothing to be continuous with and starts at the target.
    fn step(&self, stream_id: u32) -> (f32, f32) {
        let target = sanitize(f32::from_bits(self.target.load(Ordering::Relaxed)));
        let id = u64::from(stream_id) << 32;
        // Multiplicative hash: aligned ids would all share a slot under a plain modulo.
        let hash = stream_id.wrapping_mul(0x9E37_79B1) >> 24;
        let slot = &self.last[hash as usize & (STREAM_SLOTS - 1)];
        let last = slot.swap(id | u64::from(target.to_bits()), Ordering::Relaxed);
        let previous = if last != 0 && last >> 32 == u64::from(stream_id) {
            f32::from_bits(last as u32)
        } else {
            target
        };
        (previous, target)
    }
}

impl Default for DuckGain {
    fn default() -> Self {
        Self::new()
    }
}

/// Live gain for the APU tap. `'static`, so the callback's `user` pointer cannot dangle.
pub static DUCK_GAIN: DuckGain = DuckGain::new();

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
pub fn publish(to: &DuckGain, gain: f32) {
    to.target.store(gain.to_bits(), Ordering::Relaxed);
}

fn sanitize(gain: f32) -> f32 {
    if gain.is_finite() {
        gain.clamp(MIN_GAIN, 1.0)
    } else {
        1.0
    }
}

/// Scales one interleaved packet in place, ramping linearly from `from` to `to` over its first
/// [`RAMP_FRAMES`] frames. Gain only, no filtering, so the game's bullet impacts keep their top
/// end.
pub fn apply(samples: &mut [f32], channels: u16, from: f32, to: f32) {
    let (from, to) = (sanitize(from), sanitize(to));
    if (1.0 - from).abs() < 1e-4 && (1.0 - to).abs() < 1e-4 {
        return;
    }
    let channels = usize::from(channels.max(1));
    let ramp = (samples.len() / channels).min(RAMP_FRAMES);
    for (i, frame) in samples.chunks_mut(channels).enumerate() {
        let gain = if i < ramp {
            from + (to - from) * (i + 1) as f32 / ramp as f32
        } else {
            to
        };
        for x in frame {
            *x = if x.is_finite() { *x * gain } else { 0.0 };
        }
    }
}

/// APU tap. The host passes a stream id as `rate` and a frame count as `sample_count`.
///
/// # Safety
/// `user` is zero or a `&'static DuckGain`; `samples` is null or holds
/// `frames * channels` writable floats.
pub unsafe extern "C" fn apu_tap(
    user: usize,
    stream_id: u32,
    channels: u16,
    samples: *mut f32,
    frames: usize,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if user == 0 || samples.is_null() || channels == 0 || frames == 0 {
            return;
        }
        let len = frames.saturating_mul(usize::from(channels));
        if len > 1 << 24 {
            return;
        }
        // SAFETY: see above.
        let (from, to) = unsafe { &*(user as *const DuckGain) }.step(stream_id);
        // SAFETY: the host's buffer is exactly `len` floats.
        let samples = unsafe { std::slice::from_raw_parts_mut(samples, len) };
        apply(samples, channels, from, to);
    }));
}

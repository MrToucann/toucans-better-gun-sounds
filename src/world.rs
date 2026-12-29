//! NPC gunshots from the ped pool and live bullet flybys, title 1.0.2.1.

use std::collections::HashMap;

use pengvin_mod::hooks::Memory;
use pengvin_mod::{Host, LogLevel};

use crate::acoustics::Vec3;
use crate::dsp::BulletEvent;
use crate::hooks::{matches, supported_title};

pub const PEDS_SIG1_RVA: usize = 0x04e4_bc50;
pub const PEDS_SIG1: [u8; 24] = [
    0x48, 0x83, 0xec, 0x28, 0xe8, 0x27, 0x00, 0x00, 0x00, 0x48, 0x8b, 0x0d, 0xb8, 0xac, 0xd6, 0x05,
    0x2b, 0x41, 0x10, 0x89, 0xc1, 0xc1, 0xf9, 0x1f,
];
pub const PEDS_SIG2_RVA: usize = 0x002a_6520;
pub const PEDS_SIG2: [u8; 37] = [
    0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x38, 0xc5, 0xf8, 0x57, 0xc0, 0x48, 0x89, 0xd6,
    0x48, 0x89, 0xcf, 0xc5, 0xf8, 0x29, 0x44, 0x24, 0x20, 0x41, 0x83, 0xf8, 0x02, 0x74, 0x20, 0x41,
    0x83, 0xf8, 0x01, 0x75, 0x1e,
];
pub const PED_POOL_RVA: usize = 0x0abb_6918;

pub const BULLETS_SIG1_RVA: usize = 0x0253_d017;
pub const BULLETS_SIG1: [u8; 46] = [
    0x48, 0x63, 0x05, 0xda, 0xa4, 0x04, 0x07, 0x48, 0x85, 0xc0, 0x7e, 0x4d, 0xc5, 0xf8, 0x28, 0x39,
    0x4c, 0x89, 0xc6, 0xc5, 0xf8, 0x28, 0xf1, 0x48, 0x8d, 0x1c, 0xc5, 0xf8, 0xff, 0xff, 0xff, 0x45,
    0x31, 0xf6, 0x4c, 0x8d, 0x3d, 0x98, 0xa1, 0x04, 0x07, 0x48, 0x8d, 0x7c, 0x24, 0x20,
];
pub const BULLETS_SIG2_RVA: usize = 0x0253_cd0a;
pub const BULLETS_SIG2: [u8; 100] = [
    0x48, 0x8b, 0x51, 0x48, 0x4c, 0x39, 0xca, 0x74, 0x16, 0x48, 0x85, 0xc0, 0x41, 0x0f, 0x94, 0xc0,
    0x48, 0x39, 0xc2, 0x0f, 0x95, 0xc0, 0x44, 0x08, 0xc0, 0x0f, 0x85, 0xcf, 0x00, 0x00, 0x00, 0x48,
    0x63, 0x91, 0xf0, 0x01, 0x00, 0x00, 0x48, 0x85, 0xd2, 0x0f, 0x8e, 0xbf, 0x00, 0x00, 0x00, 0xc5,
    0xea, 0x59, 0xc2, 0xc4, 0xe2, 0x79, 0x18, 0x15, 0x92, 0xa1, 0xa8, 0x03, 0xc4, 0xe2, 0x79, 0x18,
    0x1d, 0xe5, 0xd2, 0xc1, 0x03, 0x48, 0xff, 0xca, 0x45, 0x31, 0xc0, 0xc5, 0xf0, 0x57, 0xc9, 0x4a,
    0x8b, 0x84, 0xc1, 0x70, 0x01, 0x00, 0x00, 0xc5, 0xf8, 0x28, 0x68, 0x10, 0xc5, 0xf8, 0x28, 0x20,
    0xc5, 0xd8, 0x5c, 0xe5,
];
pub const BULLET_COUNT_RVA: usize = 0x0958_74f8;
pub const BULLET_ARRAY_RVA: usize = 0x0958_71d8;

const MAX_PEDS: usize = 256;
const ENTITY_PED: u8 = 3;

/// Guarded title-memory reads; faked in tests.
pub trait Guarded {
    fn bytes(&self, addr: usize, out: &mut [u8]) -> bool;

    fn array<const N: usize>(&self, addr: usize) -> Option<[u8; N]> {
        let mut out = [0; N];
        self.bytes(addr, &mut out).then_some(out)
    }

    fn u8(&self, addr: usize) -> Option<u8> {
        self.array::<1>(addr).map(|b| b[0])
    }

    fn u32(&self, addr: usize) -> Option<u32> {
        self.array(addr).map(u32::from_le_bytes)
    }

    fn ptr(&self, addr: usize) -> Option<usize> {
        self.array(addr)
            .map(usize::from_le_bytes)
            .filter(|&p| p != 0)
    }
}

impl Guarded for Memory {
    fn bytes(&self, addr: usize, out: &mut [u8]) -> bool {
        self.read(addr, out)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PedPoolHeader {
    pub storage: usize,
    pub stride: u32,
    pub capacity: u32,
    pub count: u32,
    pub flags: usize,
    pub active_mask: u32,
}

impl PedPoolHeader {
    pub const SIZE: usize = 56;

    /// None unless every field is plausible.
    pub fn parse(raw: &[u8; Self::SIZE]) -> Option<Self> {
        let word = |at: usize| u32::from_le_bytes(std::array::from_fn(|i| raw[at + i]));
        let long = |at: usize| usize::from_le_bytes(std::array::from_fn(|i| raw[at + i]));
        let pool = Self {
            storage: long(0x00),
            stride: word(0x08),
            capacity: word(0x0c),
            count: word(0x10),
            flags: long(0x28),
            active_mask: word(0x30),
        };
        (pool.storage != 0
            && (0x40..=0x4000).contains(&pool.stride)
            && (1..=0x10000).contains(&pool.capacity)
            && pool.count <= pool.capacity
            && pool.flags != 0
            && pool.active_mask != 0)
            .then_some(pool)
    }

    pub fn is_active(&self, flag: u32) -> bool {
        flag & self.active_mask == self.active_mask
    }
}

/// Addresses of the live peds, at most [`MAX_PEDS`].
pub fn active_peds(memory: &impl Guarded, base: usize) -> Vec<usize> {
    let Some(pool) = memory
        .ptr(base + PED_POOL_RVA)
        .and_then(|at| memory.array(at))
        .and_then(|raw| PedPoolHeader::parse(&raw))
    else {
        return Vec::new();
    };
    let mut peds = Vec::new();
    let mut active_seen = 0;
    for slot in 0..pool.capacity as usize {
        // Nothing lives past the last counted entry.
        if active_seen >= pool.count || peds.len() >= MAX_PEDS {
            break;
        }
        let flag = memory.u32(pool.flags.wrapping_add(slot * 4));
        if !flag.is_some_and(|f| pool.is_active(f)) {
            continue;
        }
        active_seen += 1;
        let ped = pool.storage.wrapping_add(slot * pool.stride as usize);
        if memory.u8(ped.wrapping_add(0x30)) == Some(ENTITY_PED) {
            peds.push(ped);
        }
    }
    peds
}

pub fn valid_handle(handle: [u64; 2]) -> bool {
    handle
        .iter()
        .all(|&w| w != 0 && w as u32 != u32::MAX && (w >> 32) as u32 != u32::MAX)
}

#[derive(Default)]
struct NpcShotState {
    was_shooting: bool,
    last_shot_s: Option<f64>,
    seen_s: f64,
}

/// Turns each NPC's "is shooting" flag into one event per round.
#[derive(Default)]
pub struct NpcShotTracker {
    peds: HashMap<[u64; 2], NpcShotState>,
}

impl NpcShotTracker {
    /// Minimum spacing of two rising edges.
    const MIN_GAP_S: f64 = 0.065;
    /// Repeat rate while the flag stays up, as for the player without the hook.
    const HELD_GAP_S: f64 = 0.11;
    const FORGET_S: f64 = 1.0;

    /// True when this ped fired a round; never for the player.
    pub fn update(&mut self, ped: [u64; 2], player: [u64; 2], shooting: bool, now_s: f64) -> bool {
        if ped == player {
            return false;
        }
        let state = self.peds.entry(ped).or_default();
        let gap = if state.was_shooting {
            Self::HELD_GAP_S
        } else {
            Self::MIN_GAP_S
        };
        let fired = shooting && state.last_shot_s.is_none_or(|t| now_s - t >= gap);
        state.was_shooting = shooting;
        state.seen_s = now_s;
        if fired {
            state.last_shot_s = Some(now_s);
        }
        fired
    }

    pub fn prune(&mut self, now_s: f64) {
        self.peds.retain(|_, s| now_s - s.seen_s < Self::FORGET_S);
    }

    pub fn len(&self) -> usize {
        self.peds.len()
    }

    pub fn is_empty(&self) -> bool {
        self.peds.is_empty()
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Bullet {
    pub ptr: usize,
    pub cur: Vec3,
    pub prev: Vec3,
}

pub fn read_bullets(memory: &impl Guarded, base: usize) -> Vec<Bullet> {
    let mut bullets = Vec::new();
    let Some(count @ 0..=100) = memory.u32(base + BULLET_COUNT_RVA) else {
        return bullets;
    };
    for i in 0..count as usize {
        let Some(batch) = memory.ptr(base + BULLET_ARRAY_RVA + i * 8) else {
            continue;
        };
        let Some(n @ 0..=16) = memory.u32(batch.wrapping_add(0x1f0)) else {
            continue;
        };
        for j in 0..n as usize {
            let Some(ptr) = memory.ptr(batch.wrapping_add(0x170 + j * 8)) else {
                continue;
            };
            let Some(raw) = memory.array::<32>(ptr) else {
                continue;
            };
            let f: [f32; 8] = std::array::from_fn(|k| {
                f32::from_le_bytes(std::array::from_fn(|b| raw[k * 4 + b]))
            });
            bullets.push(Bullet {
                ptr,
                cur: Vec3::new(f[0], f[1], f[2]),
                prev: Vec3::new(f[4], f[5], f[6]),
            });
        }
    }
    bullets
}

/// What a flyby is measured against.
#[derive(Clone, Copy, Debug, Default)]
pub struct Ear {
    pub listener: Vec3,
    pub player: Vec3,
    pub player_shooting: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Flyby {
    pub event: BulletEvent,
    pub miss_m: f32,
    pub speed_mps: f32,
    pub supersonic: bool,
}

/// Closest point and miss distance, only when this tick's segment passes the listener.
pub fn closest_approach(bullet: &Bullet, ear: &Ear) -> Option<(Vec3, f32, f32)> {
    let Bullet { cur, prev, .. } = *bullet;
    if [cur.x, cur.y, cur.z, prev.x, prev.y, prev.z]
        .iter()
        .any(|v| !v.is_finite())
        || prev.distance(ear.player) < 2.5
        || (ear.player_shooting && cur.distance(ear.player) < 1.0)
    {
        return None;
    }
    let (x, y, z) = (cur.x - prev.x, cur.y - prev.y, cur.z - prev.z);
    let len_sq = x * x + y * y + z * z;
    if !len_sq.is_finite() || len_sq <= 1e-6 {
        return None;
    }
    let l = ear.listener;
    let t = ((l.x - prev.x) * x + (l.y - prev.y) * y + (l.z - prev.z) * z) / len_sq;
    if !(0.0..=1.0).contains(&t) {
        return None;
    }
    let closest = Vec3::new(prev.x + t * x, prev.y + t * y, prev.z + t * z);
    let miss = closest.distance(l);
    (0.25..=25.0)
        .contains(&miss)
        .then(|| (closest, miss, len_sq.sqrt()))
}

/// Farthest miss at which a subsonic bullet is audible.
pub const WHOOSH_RANGE_M: f32 = 15.0;

/// Farthest impact from the listener that is looked at.
pub const IMPACT_RANGE_M: f32 = 35.0;
pub const MAX_IMPACTS_PER_TICK: usize = 4;
const IMPACT_DEDUP_M: f32 = 0.5;
const IMPACT_DEDUP_S: f64 = 0.03;

/// The last segment of a bullet that has left the pool.
#[derive(Clone, Copy, Debug)]
pub struct ImpactCandidate {
    pub prev: Vec3,
    pub cur: Vec3,
    pub speed_mps: f32,
}

impl ImpactCandidate {
    /// Where to look for the surface: along the flight line, at least 3 m and up to one
    /// tick's travel past `cur`. None without a direction.
    pub fn ray(&self) -> Option<(Vec3, Vec3)> {
        let step = self.cur.distance(self.prev);
        if !step.is_finite() || step <= 1e-3 {
            return None;
        }
        let d = Vec3::new(
            self.cur.x - self.prev.x,
            self.cur.y - self.prev.y,
            self.cur.z - self.prev.z,
        );
        let reach = step.clamp(3.0, 20.0) / step;
        let end = Vec3::new(
            self.cur.x + d.x * reach,
            self.cur.y + d.y * reach,
            self.cur.z + d.z * reach,
        );
        Some((self.prev, end))
    }
}

/// Finds bullets that vanished between ticks: they struck something.
#[derive(Default)]
pub struct ImpactTracker {
    live: HashMap<usize, ImpactCandidate>,
    recent: Vec<(f64, Vec3)>,
}

impl ImpactTracker {
    /// Nearest first, deduplicated and capped.
    pub fn update(
        &mut self,
        bullets: &[Bullet],
        listener: Vec3,
        dt: f64,
        now_s: f64,
    ) -> Vec<ImpactCandidate> {
        let finite = |v: Vec3| v.x.is_finite() && v.y.is_finite() && v.z.is_finite();
        let live: HashMap<usize, ImpactCandidate> = bullets
            .iter()
            .filter(|b| finite(b.cur) && finite(b.prev))
            .map(|b| {
                let speed_mps = b.cur.distance(b.prev) / dt.max(0.004) as f32;
                (
                    b.ptr,
                    ImpactCandidate {
                        prev: b.prev,
                        cur: b.cur,
                        speed_mps,
                    },
                )
            })
            .collect();
        let mut gone: Vec<(f32, ImpactCandidate)> = self
            .live
            .iter()
            .filter(|(ptr, old)| {
                // A new segment far from where the old one ended is a reused address.
                let jump = (old.cur.distance(old.prev) * 2.0).max(FlybyTracker::RECYCLED_M);
                live.get(ptr)
                    .is_none_or(|new| new.prev.distance(old.cur) > jump)
            })
            .map(|(_, old)| (old.cur.distance(listener), *old))
            .filter(|(dist, _)| *dist <= IMPACT_RANGE_M)
            .collect();
        self.live = live;
        gone.sort_by(|a, b| a.0.total_cmp(&b.0));
        self.recent.retain(|(at, _)| now_s - *at < IMPACT_DEDUP_S);
        let mut out = Vec::new();
        for (_, candidate) in gone {
            if out.len() >= MAX_IMPACTS_PER_TICK {
                break;
            }
            if self
                .recent
                .iter()
                .any(|(_, at)| at.distance(candidate.cur) < IMPACT_DEDUP_M)
            {
                continue;
            }
            self.recent.push((now_s, candidate.cur));
            out.push(candidate);
        }
        out
    }
}

/// Decides when the game's own impact test adds an impact the bullet pool missed.
#[derive(Default)]
pub struct ImpactGate {
    was_hit: bool,
    last_s: Option<f64>,
}

impl ImpactGate {
    const COOLDOWN_S: f64 = 0.06;

    /// The pool played an impact, so the same one must not sound again.
    pub fn pool_fired(&mut self, now_s: f64) {
        self.last_s = Some(now_s);
    }

    /// True on a rising edge of `hit` outside the cooldown.
    pub fn poll(&mut self, hit: bool, now_s: f64) -> bool {
        let rising = hit && !self.was_hit;
        self.was_hit = hit;
        let fire = rising && self.last_s.is_none_or(|t| now_s - t >= Self::COOLDOWN_S);
        if fire {
            self.last_s = Some(now_s);
        }
        fire
    }
}

/// Reports each bullet's pass at most once.
#[derive(Default)]
pub struct FlybyTracker {
    /// Bullet address to (time heard, segment start then).
    heard: HashMap<usize, (f64, Vec3)>,
}

impl FlybyTracker {
    const TTL_S: f64 = 0.2;
    /// A segment start this far from the heard one means the title reused the address.
    const RECYCLED_M: f32 = 15.0;

    pub fn update(
        &mut self,
        bullets: &[Bullet],
        ear: &Ear,
        dt: f64,
        now_s: f64,
        speed_of_sound: f32,
    ) -> Vec<Flyby> {
        self.heard.retain(|_, (at, _)| now_s - *at < Self::TTL_S);
        let mut out = Vec::new();
        for bullet in bullets {
            let known = self.heard.get(&bullet.ptr);
            if known.is_some_and(|(_, prev)| bullet.prev.distance(*prev) <= Self::RECYCLED_M) {
                continue;
            }
            let Some((closest, miss_m, length)) = closest_approach(bullet, ear) else {
                continue;
            };
            self.heard.insert(bullet.ptr, (now_s, bullet.prev));
            let speed_mps = length / dt.max(0.004) as f32;
            let supersonic = speed_mps >= speed_of_sound;
            // The mixer has no whoosh past this range, so report nothing.
            if !supersonic && miss_m > WHOOSH_RANGE_M {
                continue;
            }
            // The mixer picks crack or whoosh by speed, so keep it on the decided side.
            let mixed = if supersonic {
                speed_mps.max(speed_of_sound + 1.0)
            } else {
                speed_mps.min(speed_of_sound)
            };
            // Detected as it passes: no travel time left, only closest point to ear.
            let event = BulletEvent {
                closest_point: closest,
                travel_m: 0.0,
                speed_mps: mixed,
            };
            out.push(Flyby {
                event,
                miss_m,
                speed_mps,
                supersonic,
            });
        }
        out
    }
}

/// The title writes the handle with aligned moves.
#[repr(C, align(16))]
struct Handle([u64; 2]);

/// Live world sources; each stays off unless its signatures matched.
#[derive(Default)]
pub struct World {
    /// Ped-to-handle function, zero while unverified.
    handle_fn: usize,
    bullets_ok: bool,
    pub npc: NpcShotTracker,
    pub flybys: FlybyTracker,
    pub impacts: ImpactTracker,
    pub impact_gate: ImpactGate,
    pub logged_npc: u32,
    pub logged_bullets: u32,
}

impl World {
    pub fn verify(&mut self, host: Host) {
        // `handle_fn` and `bullets_ok` stay off, so no RVA is read; `hooks::install` logs why.
        if !supported_title(host) {
            return;
        }
        let base = host.title_base();
        let check = |name: &str, signatures: [(usize, &[u8]); 2]| {
            let bad: Vec<String> = signatures
                .iter()
                .filter(|(rva, sig)| !matches(host, *rva, sig))
                .map(|(rva, _)| format!("+0x{rva:08x}"))
                .collect();
            let [a, b] = signatures.map(|s| s.0);
            let (level, line) = if bad.is_empty() {
                (
                    LogLevel::Info,
                    format!("{name} verified=+0x{a:08x}/+0x{b:08x}"),
                )
            } else {
                (
                    LogLevel::Warn,
                    format!("{name} disabled: signature mismatch at {}", bad.join(", ")),
                )
            };
            host.log(level, &line);
            bad.is_empty()
        };
        let peds = check(
            "PEDS",
            [(PEDS_SIG1_RVA, &PEDS_SIG1), (PEDS_SIG2_RVA, &PEDS_SIG2)],
        );
        self.handle_fn = if peds { base + PEDS_SIG2_RVA } else { 0 };
        self.bullets_ok = check(
            "BULLETS",
            [
                (BULLETS_SIG1_RVA, &BULLETS_SIG1),
                (BULLETS_SIG2_RVA, &BULLETS_SIG2),
            ],
        );
    }

    /// Forgets per-ped and per-bullet history.
    pub fn reset(&mut self) {
        self.npc = NpcShotTracker::default();
        self.flybys = FlybyTracker::default();
        self.impacts = ImpactTracker::default();
        self.impact_gate = ImpactGate::default();
    }

    /// Handles of the live peds. Call on the script thread only.
    pub fn ped_handles(&self, host: Host) -> Vec<[u64; 2]> {
        if self.handle_fn == 0 {
            return Vec::new();
        }
        let memory = host.memory();
        active_peds(&memory, host.title_base())
            .into_iter()
            .filter_map(|ped| {
                let mut out = Handle([0; 2]);
                let args = [ped as u64, (&raw mut out.0) as u64, 0];
                // SAFETY: the signature matched before the address was stored; an aligned out
                // buffer and mode 0. A recycled slot faults into `Err`, not into the game.
                unsafe { memory.call_win64(self.handle_fn, &args) }.ok()?;
                valid_handle(out.0).then_some(out.0)
            })
            .collect()
    }

    pub fn bullets(&self, host: Host) -> Vec<Bullet> {
        if !self.bullets_ok {
            return Vec::new();
        }
        read_bullets(&host.memory(), host.title_base())
    }
}

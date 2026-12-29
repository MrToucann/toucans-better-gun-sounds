//! Distance physics, the Fibonacci ray probe geometry and the position-cached environment solver.

use std::collections::HashMap;
use std::sync::Arc;

pub const OPEN_CUTOFF_HZ: f32 = 20_000.0;
pub const UNDERWATER_CUTOFF_HZ: f32 = 450.0;
pub const SPEED_OF_SOUND_MPS: f32 = 343.0;
const REFERENCE_M: f32 = 5.0;

pub const MIN_RAYS: u32 = 24;
pub const MAX_RAYS: u32 = 96;
pub const MAX_RAY_M: f32 = 120.0;
/// Synchronous raycasts the script thread may spend in one tick, LOS rays included.
pub const MAX_SYNC_MISSES_PER_TICK: u32 = 50;
/// The part of the tick budget NPC shots may spend; the rest is left for the player.
pub const NPC_SYNC_MISSES_PER_TICK: u32 = 25;

/// 4 bands: 125, 500, 2000, 6000 Hz. Natural-log energy loss per meter.
pub const AIR_COEFF: [f32; 4] = [-0.0001, -0.0006, -0.003, -0.014];
/// `[abs_125, abs_500, abs_2000, abs_6000, scatter]`.
pub const MATERIALS: [[f32; 5]; 9] = [
    [0.04, 0.05, 0.07, 0.11, 0.35], // concrete / default
    [0.22, 0.20, 0.20, 0.24, 0.35], // brick / stucco
    [0.18, 0.15, 0.13, 0.18, 0.45], // wood
    [0.07, 0.07, 0.09, 0.14, 0.40], // metal
    [0.22, 0.10, 0.06, 0.07, 0.15], // glass
    [0.30, 0.50, 0.70, 0.85, 0.95], // foliage / fabric
    [0.04, 0.05, 0.08, 0.14, 0.40], // asphalt / stone
    [0.15, 0.35, 0.55, 0.70, 0.85], // dirt / grass / sand
    [0.01, 0.01, 0.02, 0.03, 0.15], // water / marsh / slush
];

pub const fn joaat(name: &str) -> u32 {
    let bytes = name.as_bytes();
    let (mut hash, mut i) = (0_u32, 0);
    while i < bytes.len() {
        hash = hash.wrapping_add(bytes[i].to_ascii_lowercase() as u32);
        hash = hash.wrapping_add(hash << 10);
        hash ^= hash >> 6;
        i += 1;
    }
    hash = hash.wrapping_add(hash << 3);
    hash ^= hash >> 11;
    hash.wrapping_add(hash << 15)
}

/// `(material hash, row of [`MATERIALS`])`, sorted by hash. Hashes that belong on row 0
/// (concrete, the fallback) are left out.
///
/// From `src/engine/game_tables.h` of `Kepyyy/BGS-Better-Gun-Sounds` (MIT, see `LICENSE-BGS`),
/// build 1.0.2.1. Its fences go by what they are made of, and the metal parts it ignores on
/// vehicles and weapons count as metal here. Vehicle and weapon glass counts as glass, tyres
/// and rubber as soft, and liquids have a row of their own.
#[rustfmt::skip]
pub const MATERIAL_HASHES: &[(u32, u8)] = &[
    (0x01BD9831, 2), (0x01FBFB75, 1), (0x0204E9C3, 4), (0x03983044, 1), (0x03A8480D, 6),
    (0x060B9D93, 6), (0x06ACE0E4, 3), (0x070449D2, 7), (0x084DFE47, 2), (0x085CE858, 5),
    (0x08F80477, 3), (0x09AE2623, 3), (0x09CE299B, 3), (0x0ADD9344, 3), (0x0AF067E7, 7),
    (0x0BB120B5, 3), (0x0BE5F1E4, 3), (0x0CB1BD12, 7), (0x0D55C329, 4), (0x0D99D47D, 7), (0x0DA622A9, 7),
    (0x0FBC9F9C, 2), (0x10009370, 7), (0x107E4EA7, 7), (0x10B6FB4D, 7), (0x10C4BCF0, 7),
    (0x10DA4C15, 7), (0x10ED8F6D, 7), (0x10FA3D61, 7), (0x112BB67E, 5), (0x13C502D8, 5),
    (0x145D4058, 7), (0x14899437, 4), (0x14BAF95C, 7), (0x160D084A, 3), (0x1639FF90, 6),
    (0x177B2339, 3), (0x17C58D44, 1), (0x183CCE40, 6), (0x1866B56D, 7), (0x186FFEE3, 6),
    (0x194B68DD, 1), (0x1A7119E9, 7), (0x1AB9A384, 6), (0x1B38BFB0, 7), (0x1B9056DF, 7),
    (0x1C83D9D0, 3), (0x1DCCA2FB, 6), (0x1DEA481B, 7), (0x1F7C264F, 6), (0x2117AFD1, 7),
    (0x218E54FC, 7), (0x2213C005, 7), (0x224D9872, 7), (0x22A0F399, 7), (0x237230E5, 7),
    (0x243C5401, 3), (0x24F4E2A1, 3), (0x2553ABA7, 7), (0x259403B4, 7), (0x26FAA405, 5),
    (0x28778243, 5), (0x29C36688, 3), (0x2A5DFE52, 7), (0x2B5759EA, 7), (0x2BB16F10, 5),
    (0x2BB6ED30, 1), (0x2BBABE1A, 2), (0x2C93F04C, 7), (0x2D01666A, 7), (0x2E20C734, 7),
    (0x2E6BE4CB, 3), (0x2F1B34CC, 1), (0x2F1DF9E6, 3), (0x2F1F5026, 7), (0x2FF19E3F, 7),
    (0x3147D27C, 6), (0x32AC1732, 3), (0x33104F16, 4), (0x33D6E760, 7), (0x34A5D7A0, 3),
    (0x3542914F, 3), (0x35DB53EB, 6), (0x35FB8FEA, 2), (0x364880E5, 3), (0x367E73FA, 8), (0x37368301, 4),
    (0x37A3977D, 8), (0x37A83FB5, 7), (0x3908D05B, 2), (0x398A0B40, 6), (0x3B080FA3, 7),
    (0x3B24D1CA, 6), (0x3B2DB979, 7), (0x3BB22688, 6), (0x3BEC9BA4, 3), (0x3D1FAF1E, 7),
    (0x3F597AF6, 7), (0x3F5FEBF3, 3), (0x3FBA1FB3, 6), (0x41325E51, 7), (0x41DB6EBE, 7),
    (0x42606ADD, 3), (0x4261D5BA, 7), (0x43A9C5C4, 7), (0x43EE77D4, 7), (0x43F3E2A8, 5),
    (0x44A1FC9D, 5), (0x44E921C3, 7), (0x4534E0B0, 6), (0x4563BE50, 7), (0x45B7E160, 7),
    (0x469BF7CC, 7), (0x46A9A341, 6), (0x46C387D0, 6), (0x479DF770, 6), (0x47EFD615, 7),
    (0x480F0DE4, 3), (0x4834EBE7, 4), (0x4871E09D, 7), (0x489D9511, 7), (0x48E695C6, 7), (0x494A18A4, 5),
    (0x4A153143, 7), (0x4AABF786, 5), (0x4AB28C2E, 7), (0x4B85DFD5, 7), (0x4BE946F4, 7),
    (0x4D38420F, 3), (0x4EAD8845, 7), (0x4EC26AA0, 7), (0x4EEA6761, 3), (0x4FA1C94C, 7),
    (0x4FD1BBAD, 7), (0x4FF2B746, 7), (0x502DF724, 7), (0x5036311A, 4), (0x50735CE5, 7),
    (0x508BFF82, 7), (0x5169E94D, 7), (0x520BF466, 8), (0x5219CDFC, 6), (0x52319CC8, 2),
    (0x52F42E26, 7), (0x539ADF2F, 2), (0x54AE376A, 5), (0x54D5877E, 8), (0x5579C244, 5), (0x56CBBE24, 7),
    (0x5717DB6E, 7), (0x572BB91F, 7), (0x57F1A771, 3), (0x5801750C, 6), (0x581E2641, 1),
    (0x58C0252E, 3), (0x58F8DA94, 7), (0x594F3AE2, 3), (0x59F4A3F0, 7), (0x5BFA2ABE, 7),
    (0x5D043ECD, 3), (0x5D634112, 7), (0x5D985C6E, 3), (0x5E640B77, 7), (0x5F53FAFD, 7),
    (0x6144D554, 5), (0x62262BE9, 7), (0x62372291, 5), (0x62C39B2F, 1), (0x63780552, 7),
    (0x63E0CEAB, 3), (0x657F3A1B, 7), (0x66D49191, 3), (0x68304F09, 3), (0x68C43B9E, 5), (0x69872053, 3),
    (0x6A17C1C7, 1), (0x6A3C1CD6, 3), (0x6AFA0A2F, 7), (0x6B2C5157, 7), (0x6C567354, 7),
    (0x6C70DCA9, 7), (0x6CC1FE1F, 7), (0x6CF269CC, 3), (0x6DDB0DA6, 7), (0x6EE9F1C9, 3),
    (0x6FB8EBF5, 7), (0x70A83374, 7), (0x72DE304C, 3), (0x7399ABD6, 2), (0x7435CC01, 3),
    (0x754E75AA, 6), (0x76A6D34C, 5), (0x771F17BA, 5), (0x780614A5, 7), (0x781C4292, 7),
    (0x799844BF, 7), (0x7A184A04, 5), (0x7B6F141D, 7), (0x7B6FD43D, 3), (0x7BCCD4A3, 3), (0x7BEAE8B3, 2),
    (0x7C04B12E, 7), (0x7C6557C2, 7), (0x7EAECF6F, 1), (0x7FE26A77, 7), (0x80169A5E, 7),
    (0x80EBFFED, 4), (0x811EA70C, 5), (0x813CB7BB, 7), (0x82862010, 3), (0x82DD49D9, 1), (0x8302E32E, 4),
    (0x83A083B8, 5), (0x83F6E1FE, 7), (0x84F080FB, 2), (0x852961FE, 7), (0x8606EF57, 5),
    (0x86414CD8, 7), (0x867B8C44, 7), (0x87391D28, 6), (0x875B4288, 1), (0x88B1A710, 3),
    (0x89903E46, 7), (0x89F8247E, 3), (0x8B124E11, 7), (0x8B728809, 7), (0x8BC38D47, 2),
    (0x8BF05BD9, 7), (0x8C1150E1, 7), (0x8D733F42, 7), (0x90303896, 4), (0x907013B5, 1),
    (0x911DAC64, 7), (0x914285F3, 7), (0x915992C6, 5), (0x9201B3D3, 3), (0x927149FE, 7),
    (0x935CEDDE, 7), (0x93A0E045, 6), (0x93AA6EBD, 3), (0x93DFA85A, 7), (0x942180D9, 7),
    (0x946DCE97, 3), (0x94AE39D9, 1), (0x97FB73B0, 7), (0x981FCAAE, 1), (0x982670B6, 7),
    (0x992D4FD9, 3), (0x9950C2AF, 5), (0x99C941FC, 4), (0x9A239F90, 1), (0x9A53A7B2, 6),
    (0x9AFC2EFD, 7), (0x9B0B17C2, 4), (0x9CCA7FE9, 7), (0x9F507FDC, 7), (0xA00E8196, 3),
    (0xA1C67874, 7), (0xA2500E94, 3), (0xA3DD6F28, 1), (0xA4AC8E96, 7), (0xA50FE0B2, 6),
    (0xA51B3F77, 5), (0xA528B454, 7), (0xA52FBE3C, 1), (0xA5AAE4CF, 3), (0xA7DB8BB7, 7),
    (0xA8090702, 1), (0xA82A0954, 4), (0xA98D5CC7, 1), (0xAA391697, 7), (0xAA43D6BA, 2),
    (0xAB7B54F8, 3), (0xAB899303, 2), (0xABA0C271, 1), (0xABC64CA4, 7), (0xABED60D8, 6),
    (0xAE6A27D8, 6), (0xAE72CD8C, 7), (0xAEA44CA5, 3), (0xAF2001EA, 2), (0xAF32DD1D, 7),
    (0xAFCAD6D4, 7), (0xAFE1FA1C, 7), (0xAFE29C56, 7), (0xB03347A3, 1), (0xB1BC8493, 7),
    (0xB28B3F3D, 5), (0xB312CE26, 5), (0xB3575332, 3), (0xB408EEAE, 5), (0xB513414C, 4), (0xB5E74207, 5), (0xB685CC93, 5),
    (0xB777AD24, 3), (0xB7D54C50, 7), (0xB8DEF8CE, 6), (0xB8E492C0, 2), (0xB941D12C, 7),
    (0xB99FFEF0, 7), (0xBA00097B, 2), (0xBA604EFE, 7), (0xBBC5C182, 7), (0xBC101D98, 1),
    (0xBD6A0C22, 7), (0xBD922B3B, 3), (0xBDDEE184, 7), (0xBE999BAF, 1), (0xBEAD3BA6, 7),
    (0xC044F036, 1), (0xC0527C37, 7), (0xC092EF2A, 6), (0xC0F51DF3, 7), (0xC17E03C8, 2),
    (0xC19D5222, 7), (0xC24E8B81, 7), (0xC2870C10, 7), (0xC33E9F38, 2), (0xC38EA058, 3),
    (0xC4335D1B, 6), (0xC4BA88D4, 5), (0xC55231CE, 4), (0xC621CDA1, 5), (0xC66BE8CD, 4),
    (0xC7FD3D56, 7), (0xC88F3ED4, 7), (0xC8A10BD4, 5), (0xC8DCF9B1, 2), (0xC8E99AC8, 1), (0xCA848053, 7),
    (0xCA9A8278, 6), (0xCB4DAA4F, 3), (0xCB916649, 2), (0xCC01935D, 5), (0xCC77CB76, 2),
    (0xCD14181F, 3), (0xCD9DE7F2, 7), (0xCEC14A0B, 3), (0xCF8E004E, 7), (0xCFAFA81A, 7),
    (0xCFCB44CE, 7), (0xCFDF8AC2, 2), (0xD033C773, 7), (0xD0EEE77B, 3), (0xD4703043, 2),
    (0xD4FAC01D, 7), (0xD52F0F8F, 1), (0xD55E2B3C, 7), (0xD6858387, 7), (0xD702EA3D, 3), (0xD7472F3A, 5),
    (0xD8E51A00, 6), (0xDB264F17, 6), (0xDB2F7568, 5), (0xDB6CA18A, 3), (0xDCDBF722, 4),
    (0xDD39D1EB, 2), (0xDDBF0722, 1), (0xDF9DDEDB, 1), (0xDFA0FC3A, 6), (0xE08EBB9E, 7),
    (0xE2089FEB, 7), (0xE2FF8DF7, 4), (0xE38AECD7, 7), (0xE38C68D7, 3), (0xE54DAFBB, 2),
    (0xE5E210FE, 6), (0xE6197988, 1), (0xE691FFB8, 2), (0xE70C9C92, 6), (0xE759CF13, 7),
    (0xE790411A, 1), (0xE9335767, 8), (0xE99FC5C3, 6), (0xEAF04E70, 7), (0xED7C48F0, 7),
    (0xEE773373, 7), (0xEEB0A73B, 6), (0xEEE4F108, 7), (0xEF035B2F, 7), (0xEF77DCA6, 1),
    (0xF02D905C, 7), (0xF0A8090B, 7), (0xF1712751, 5), (0xF1F1D301, 6), (0xF224C3C7, 7),
    (0xF2D3C072, 7), (0xF35B4A28, 7), (0xF38D0C7F, 5), (0xF46DBC80, 7), (0xF4FC3EBF, 7),
    (0xF4FE8F4F, 3), (0xF6EF3AFA, 5), (0xF7288F7C, 7), (0xF7308D2D, 4), (0xF823E46A, 2), (0xF8C6A584, 7),
    (0xFA37FEE6, 2), (0xFA486781, 6), (0xFA9FDB97, 7), (0xFAB51874, 7), (0xFBCCE6B6, 7),
    (0xFBED7D6B, 2), (0xFC74642E, 7), (0xFC7A6169, 7), (0xFE2766DD, 1), (0xFE4A8C92, 7),
    (0xFF43D636, 4), (0xFF7482A1, 7),
];

/// Row of [`MATERIALS`] for a shape-test material hash.
pub fn material_index(hash: u32) -> u8 {
    MATERIAL_HASHES
        .binary_search_by_key(&hash, |&(h, _)| h)
        .map_or(0, |i| MATERIAL_HASHES[i].1)
}

/// World position or direction (GTA axes: x east, y north, z up).
#[derive(Clone, Copy, Debug, Default)]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Vec3 {
    pub const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }

    pub fn distance(self, other: Self) -> f32 {
        (self - other).length()
    }

    pub fn scale(self, s: f32) -> Self {
        Self::new(self.x * s, self.y * s, self.z * s)
    }

    pub fn dot(self, o: Self) -> f32 {
        self.x * o.x + self.y * o.y + self.z * o.z
    }

    pub fn length(self) -> f32 {
        self.dot(self).sqrt()
    }

    /// Zero stays zero.
    pub fn normalized(self) -> Self {
        let length = self.length();
        if length > 1e-6 {
            self.scale(1.0 / length)
        } else {
            Self::default()
        }
    }

    fn cell(self, size: f32) -> [i32; 3] {
        [self.x, self.y, self.z].map(|v| (v / size).floor() as i32)
    }
}

impl std::ops::Add for Vec3 {
    type Output = Self;
    fn add(self, o: Self) -> Self {
        Self::new(self.x + o.x, self.y + o.y, self.z + o.z)
    }
}

impl std::ops::Sub for Vec3 {
    type Output = Self;
    fn sub(self, o: Self) -> Self {
        Self::new(self.x - o.x, self.y - o.y, self.z - o.z)
    }
}

/// Ray `i` of an `n`-ray Fibonacci sphere (unit length).
pub fn fibonacci_dir(i: u32, n: u32) -> Vec3 {
    let z = 1.0 - 2.0 * (i as f32 + 0.5) / n as f32;
    let r = (1.0 - z * z).max(0.0).sqrt();
    let phi = i as f32 * 2.399_963_1;
    Vec3::new(phi.cos() * r, phi.sin() * r, z)
}

/// Inverse-distance rolloff from 5 m, faded to zero over the last 15% of `max_dist_m`.
pub fn distance_gain(dist_m: f32, max_dist_m: f32) -> f32 {
    distance_gain_with_rolloff(dist_m, 1.0, max_dist_m)
}

/// [`distance_gain`] with the menu's rolloff strength.
pub fn distance_gain_with_rolloff(dist_m: f32, rolloff: f32, max_dist_m: f32) -> f32 {
    let d = dist_m.max(REFERENCE_M);
    let inverse = (REFERENCE_M / (REFERENCE_M + rolloff * (d - REFERENCE_M))).powf(0.85);
    let t = ((max_dist_m - dist_m) / (0.15 * max_dist_m)).clamp(0.0, 1.0);
    inverse * t * t * (3.0 - 2.0 * t)
}

/// BGS's atmospheric low-pass: 20 kHz at the muzzle, falling smoothly with distance.
pub fn air_absorption_cutoff_hz(dist_m: f32, muffle_distance: f32) -> f32 {
    let loss = (dist_m.max(0.0) / 42.0).powf(1.25) * muffle_distance.max(0.0);
    (OPEN_CUTOFF_HZ / (loss + 1.0)).clamp(250.0, OPEN_CUTOFF_HZ)
}

/// Air, wall and water muffling combined.
pub fn combined_cutoff_hz(air_hz: f32, wall_hz: f32, underwater: bool) -> f32 {
    let cutoff = (air_hz * (wall_hz / OPEN_CUTOFF_HZ).min(1.0)).max(120.0);
    if underwater {
        cutoff.min(UNDERWATER_CUTOFF_HZ)
    } else {
        cutoff
    }
}

/// Propagation delay at 343 m/s and 48 kHz.
pub fn delay_samples(dist_m: f32) -> usize {
    delay_samples_at(dist_m, SPEED_OF_SOUND_MPS, 48_000)
}

pub fn delay_samples_at(dist_m: f32, speed_mps: f32, rate: u32) -> usize {
    (f64::from(dist_m.max(0.0)) / f64::from(speed_mps) * f64::from(rate)).round() as usize
}

#[derive(Clone, Copy, Debug)]
pub struct RayHit {
    pub point: Vec3,
    pub normal: Vec3,
    /// Row of [`MATERIALS`].
    pub material: u8,
}

#[derive(Clone, Copy, Debug)]
pub struct Ray {
    pub dir: Vec3,
    pub hit: Option<RayHit>,
}

/// The raw, cacheable result of one probe.
#[derive(Clone, Debug, Default)]
pub struct RayScene {
    /// Where the sphere rays started (the shooter's muzzle).
    pub origin: Vec3,
    /// Rays the game answered.
    pub rays: Vec<Ray>,
    /// Something stands between shooter and listener.
    pub blocked: bool,
}

impl RayScene {
    /// Nothing probed: open air.
    pub fn open(origin: Vec3) -> Self {
        Self {
            origin,
            ..Self::default()
        }
    }
}

/// A wall or facade that reflects the shot toward the listener.
#[derive(Clone, Copy, Debug)]
pub struct WallMirror {
    /// Total path shooter -> wall -> listener.
    pub dist_m: f32,
    /// World-space unit direction from the listener to the wall.
    pub dir: Vec3,
    pub normal: Vec3,
    pub bounce: u8,
    /// Amplitude relative to the direct sound, `0..=1`.
    pub gain: f32,
    pub material: u8,
    pub cutoff_hz: f32,
}

pub const MAX_MIRRORS: usize = 16;
/// Stored 2 ms histogram bins (about 1 s).
pub const DECAY_BINS: usize = 512;
const BIN_S: f32 = 0.002;
/// Bins integrated for RT60 (about 4 s).
const LATE_BINS: usize = 2_048;

#[derive(Clone, Debug)]
pub struct EnvironmentProfile {
    pub indoor: bool,
    /// Fraction of rays that hit nothing.
    pub openness: f32,
    /// Band energy escaping near the horizon.
    pub horizon: [f32; 4],
    /// Strongest first.
    pub mirrors: Vec<WallMirror>,
    /// Height of the shooter above the floor.
    pub ground_hit_m: Option<f32>,
    pub decay_bins: Vec<[f32; 4]>,
    pub rt60_s: f32,
    pub blocked: bool,
    pub wall_transmission_db: f32,
    pub wall_cutoff_hz: f32,
}

impl EnvironmentProfile {
    pub fn solve(scene: &RayScene, listener: Vec3, interior_id: i32) -> Self {
        let n = scene.rays.len();
        let weight = 1.0 / n.max(1) as f32;
        let misses = scene.rays.iter().filter(|r| r.hit.is_none()).count();
        let openness = if n == 0 { 1.0 } else { misses as f32 * weight };

        let mut horizon = [0.0; 4];
        for ray in scene.rays.iter().filter(|r| r.hit.is_none()) {
            if ray.dir.z > -0.05 && ray.dir.z < 0.40 {
                for (e, air) in horizon.iter_mut().zip(AIR_COEFF) {
                    *e += weight * (air * MAX_RAY_M).exp();
                }
            }
        }

        let direct_m = scene.origin.distance(listener).max(REFERENCE_M);
        let mut walls = Vec::new();
        let mut ground_hit_m: Option<f32> = None;
        let mut histogram = vec![[0.0_f32; 4]; LATE_BINS];
        // Energy arriving after the histogram ends.
        let mut remainder = [0.0_f32; 4];
        let mean_free_m = (scene
            .rays
            .iter()
            .filter_map(|r| r.hit)
            .map(|h| scene.origin.distance(h.point))
            .sum::<f32>()
            / (n - misses).max(1) as f32)
            .max(1.0);
        for hit in scene.rays.iter().filter_map(|r| r.hit) {
            let material = MATERIALS[usize::from(hit.material).min(MATERIALS.len() - 1)];
            let reach = scene.origin.distance(hit.point);
            if hit.normal.z > 0.7 {
                let height = scene.origin.z - hit.point.z;
                if height > 0.0 {
                    ground_hit_m = Some(ground_hit_m.map_or(height, |h| h.min(height)));
                }
            } else if hit.normal.z.abs() <= 0.7 {
                let path = reach + hit.point.distance(listener);
                let gain = (direct_m / path.max(direct_m))
                    * (1.0 - material[2]).sqrt()
                    * (1.0 - 0.5 * material[4]);
                walls.push((
                    hit.normal.dot(hit.point),
                    WallMirror {
                        dist_m: path,
                        dir: (hit.point - listener).normalized(),
                        normal: hit.normal,
                        bounce: 1,
                        gain,
                        material: hit.material,
                        cutoff_hz: air_absorption_cutoff_hz(path, 1.0)
                            .min(OPEN_CUTOFF_HZ * (1.0 - material[3])),
                    },
                ));
            }
            // No extra rays: later orders follow one mean free path apart, losing energy to
            // the surface, the air and the openings. Distant surfaces return less.
            let spread = (REFERENCE_M / reach.max(REFERENCE_M)).powi(2);
            for b in 0..4 {
                let step = (1.0 - material[b]) * (AIR_COEFF[b] * mean_free_m).exp();
                let q = step * (1.0 - openness);
                let mut energy = weight * spread * step;
                let mut path = 2.0 * reach;
                while energy > 1e-9 {
                    let bin = (path / SPEED_OF_SOUND_MPS / BIN_S) as usize;
                    let Some(slot) = histogram.get_mut(bin) else {
                        remainder[b] += energy / (1.0 - q).max(1e-3);
                        break;
                    };
                    slot[b] += energy;
                    energy *= q;
                    path += mean_free_m;
                }
            }
        }

        // One mirror per plane: the shortest path stands for the whole wall.
        walls.sort_by(|a, b| b.1.gain.total_cmp(&a.1.gain));
        let mut planes: Vec<(f32, WallMirror)> = Vec::new();
        for (offset, wall) in walls {
            if planes.len() < MAX_MIRRORS
                && !planes
                    .iter()
                    .any(|(o, m)| m.normal.dot(wall.normal) > 0.9 && (o - offset).abs() < 2.0)
            {
                planes.push((offset, wall));
            }
        }

        let rt60_s = schroeder_rt60(&histogram, remainder);
        histogram.truncate(DECAY_BINS);
        let blocked = scene.blocked;
        Self {
            indoor: interior_id != 0 || openness < 0.05,
            openness,
            horizon,
            mirrors: planes.into_iter().map(|(_, m)| m).collect(),
            ground_hit_m,
            decay_bins: histogram,
            rt60_s,
            blocked,
            wall_transmission_db: if blocked { -9.0 } else { 0.0 },
            wall_cutoff_hz: if blocked { 2_500.0 } else { OPEN_CUTOFF_HZ },
        }
    }
}

/// Backward-integrates the mid bands and extrapolates the -5 to -25 dB slope to 60 dB.
fn schroeder_rt60(histogram: &[[f32; 4]], remainder: [f32; 4]) -> f32 {
    let mid = |e: &[f32; 4]| e[1] + e[2];
    let total = histogram.iter().map(mid).sum::<f32>() + mid(&remainder);
    if total <= 0.0 {
        return 0.08;
    }
    let (mut left, mut start) = (total, None);
    for (i, bin) in histogram.iter().enumerate() {
        left -= mid(bin);
        if start.is_none() && left <= total * 0.316_227_77 {
            start = Some(i);
        }
        if left <= total * 0.003_162_277_6 {
            return (3.0 * (i - start.unwrap_or(i)) as f32 * BIN_S).clamp(0.08, 4.0);
        }
    }
    4.0
}

/// Implemented over SHAPETEST natives.
pub trait RayProbe {
    /// `ray_count` sphere rays from `shooter`, plus one line of sight to `listener`.
    fn probe(&mut self, shooter: Vec3, listener: Vec3, ray_count: u32) -> RayScene;
}

/// The menu's budget within 24..=96, halved for distant shots.
pub fn adaptive_ray_count(budget: u32, dist_m: f32) -> u32 {
    let rays = budget.clamp(MIN_RAYS, MAX_RAYS);
    if dist_m > 100.0 {
        (rays / 2).max(MIN_RAYS)
    } else {
        rays
    }
}

type Key = ([i32; 3], [i32; 3], i32);

/// Keyed on shooter cell, listener cell and interior; player and NPC shots share it.
pub struct AcousticsCache {
    cells: HashMap<Key, (f64, Arc<RayScene>)>,
    pub cell_m: f32,
    pub ttl_s: f64,
    pub misses: u64,
}

impl Default for AcousticsCache {
    fn default() -> Self {
        Self {
            cells: HashMap::new(),
            cell_m: 3.0,
            ttl_s: 2.0,
            misses: 0,
        }
    }
}

impl AcousticsCache {
    fn key(&self, shooter: Vec3, listener: Vec3, interior_id: i32) -> Key {
        (
            shooter.cell(self.cell_m),
            listener.cell(self.cell_m),
            interior_id,
        )
    }

    /// The live scene for these cells, without probing.
    pub fn cached(
        &self,
        shooter: Vec3,
        listener: Vec3,
        interior_id: i32,
        now_s: f64,
    ) -> Option<Arc<RayScene>> {
        let (at, scene) = self.cells.get(&self.key(shooter, listener, interior_id))?;
        (now_s - at <= self.ttl_s).then(|| Arc::clone(scene))
    }

    pub fn get_or_compute(
        &mut self,
        shooter: Vec3,
        listener: Vec3,
        interior_id: i32,
        now_s: f64,
        probe: impl FnOnce() -> RayScene,
    ) -> Arc<RayScene> {
        if let Some(scene) = self.cached(shooter, listener, interior_id, now_s) {
            return scene;
        }
        let key = self.key(shooter, listener, interior_id);
        let scene = Arc::new(probe());
        self.misses += 1;
        if self.cells.len() >= 256 {
            let ttl = self.ttl_s;
            self.cells.retain(|_, v| now_s - v.0 <= ttl);
            if self.cells.len() >= 256 {
                self.cells.clear();
            }
        }
        self.cells.insert(key, (now_s, Arc::clone(&scene)));
        scene
    }

    pub fn clear(&mut self) {
        self.cells.clear();
    }
}

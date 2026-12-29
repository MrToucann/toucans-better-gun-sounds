//! Script-thread native bridge. Vectors are two cells (`x | y << 32`, `z`); handles are two cells.

use pengvin_mod::hooks::Natives;
use pengvin_mod::{Host, LogLevel};

use crate::acoustics::{
    MAX_RAY_M, Ray, RayHit, RayProbe, RayScene, Vec3, fibonacci_dir, material_index,
};

const PLAYER_PED_ID: u64 = 0x6471_F11F_F69D_8A77;
const GET_ENTITY_COORDS: u64 = 0x6C66_0BB2_5792_A0F9;
const GET_ENTITY_HEADING: u64 = 0x91D0_AAF8_3DCF_226A;
const GET_GAMEPLAY_CAM_COORD: u64 = 0xF467_A691_A6AC_DFDF;
const GET_FINAL_RENDERED_CAM_COORD: u64 = 0x13D4_BE90_ACAD_1FDA;
const GET_FINAL_RENDERED_CAM_ROT: u64 = 0x7A22_D935_9FD9_7A42;
const IS_PED_SHOOTING: u64 = 0x32F8_0E5E_CB9E_97D7;
const GET_VEHICLE_PED_IS_USING: u64 = 0xE5D1_5782_9F6B_52FE;
const IS_PED_SWIMMING_UNDER_WATER: u64 = 0xAC66_D0CB_3FDB_7965;
const GET_CURRENT_PED_WEAPON: u64 = 0x465F_E2AB_C578_1BB4;
const IS_PED_CURRENT_WEAPON_SILENCED: u64 = 0x272E_FAD1_4226_3DCA;
const GET_INTERIOR_FROM_ENTITY: u64 = 0xA89B_909E_4BE8_9767;
const START_LOS_PROBE: u64 = 0xC22B_06F1_8116_0A27;
const START_SYNC_LOS_PROBE: u64 = 0x5CE1_AA79_C886_F927;
const GET_SHAPE_TEST_RESULT_MATERIAL: u64 = 0xCB8B_C037_6085_ADD5;

const GET_SCRIPT_TIME_SCALE: u64 = 0xAC6F_A543_38A2_1472;
const GET_ENTITY_MODEL: u64 = 0x6DEF_2C9A_2589_560C;
const DOES_VEHICLE_HAVE_ROOF: u64 = 0x1D78_6AA9_6BCE_2FAF;
const IS_VEHICLE_A_CONVERTIBLE: u64 = 0x4393_C2F1_8484_220C;
const GET_CONVERTIBLE_ROOF_STATE: u64 = 0xB0FD_0B99_6326_BA85;
const IS_THIS_MODEL_A_BIKE: u64 = 0xDEDA_3388_8CCE_42E0;
const IS_THIS_MODEL_A_BOAT: u64 = 0xA48B_C4EA_8663_0383;
const IS_THIS_MODEL_A_BICYCLE: u64 = 0xD7CA_5AE9_D45F_5198;
const IS_THIS_MODEL_A_QUADBIKE: u64 = 0xEAFC_EB0E_8164_EABF;
const IS_VEHICLE_WINDOW_INTACT: u64 = 0xC1FA_4ED3_F186_EF59;
const GET_VEHICLE_DOOR_ANGLE_RATIO: u64 = 0x098A_5D55_219F_EBD4;

const HAS_BULLET_IMPACTED_IN_AREA: u64 = 0x30BE_E7EB_3EAC_1A43;
const IS_PED_ARMED: u64 = 0xF5C1_568E_3496_F097;
/// `IS_PED_ARMED` type flags: 1 melee, 2 explosives and throwables, 4 firearms.
const ARMED_FIREARM: u64 = 4;

const CABIN_POLL_S: f64 = 0.25;

/// How closed a cabin is: 0 in open air, 1 with roof, glass and doors all shut.
pub fn compute_cabin_seal(
    in_vehicle: bool,
    has_roof: bool,
    is_open_model: bool,
    is_convertible: bool,
    roof_state: i32,
    windows_intact: [bool; 4],
    door_angles: [f32; 4],
) -> f32 {
    if !in_vehicle || !has_roof || is_open_model || (is_convertible && roof_state == 2) {
        return 0.0;
    }
    let roof = if is_convertible && matches!(roof_state, 1 | 3) {
        0.4
    } else {
        1.0
    };
    let broken = windows_intact.iter().filter(|&&w| !w).count() as f32;
    // A door counts fully from half open.
    let open: f32 = door_angles
        .iter()
        .filter(|a| a.is_finite())
        .map(|a| (a * 2.0).clamp(0.0, 1.0))
        .sum();
    (roof * (1.0 - 0.18 * broken - 0.3 * open)).clamp(0.0, 1.0)
}

fn flag(natives: Natives, hash: u64, args: &[u64]) -> bool {
    call::<1>(natives, hash, args).is_some_and(|r| r[0] & 0xFF != 0)
}

fn cabin_seal_of(natives: Natives, ped: [u64; 2]) -> f32 {
    let Some(veh) = call::<2>(natives, GET_VEHICLE_PED_IS_USING, &ped).filter(|v| *v != [0, 0])
    else {
        return 0.0;
    };
    let model = call::<1>(natives, GET_ENTITY_MODEL, &veh).map_or(0, |r| r[0] as u32);
    let open = [
        IS_THIS_MODEL_A_BIKE,
        IS_THIS_MODEL_A_BOAT,
        IS_THIS_MODEL_A_BICYCLE,
        IS_THIS_MODEL_A_QUADBIKE,
    ]
    .into_iter()
    .any(|hash| flag(natives, hash, &[u64::from(model)]));
    let args = |i: u64| [veh[0], veh[1], i];
    // Two arguments, `(vehicle, checkRoofExtras)`: the 2-cell handle and one flag cell.
    let convertible = flag(natives, IS_VEHICLE_A_CONVERTIBLE, &args(0));
    let roof_state = if convertible {
        call::<1>(natives, GET_CONVERTIBLE_ROOF_STATE, &veh).map_or(0, |r| r[0] as u32 as i32)
    } else {
        0
    };
    // A missing native reads as intact and shut.
    let windows = [0, 1, 2, 3].map(|i| {
        call::<1>(natives, IS_VEHICLE_WINDOW_INTACT, &args(i)).is_none_or(|r| r[0] & 0xFF != 0)
    });
    let doors = [0, 1, 2, 3].map(|i| {
        call::<1>(natives, GET_VEHICLE_DOOR_ANGLE_RATIO, &args(i))
            .map_or(0.0, |r| f32::from_bits(r[0] as u32))
    });
    let has_roof = flag(natives, DOES_VEHICLE_HAVE_ROOF, &veh);
    compute_cabin_seal(
        true,
        has_roof,
        open,
        convertible,
        roof_state,
        windows,
        doors,
    )
}

/// The player's cabin state, polled at 4 Hz and eased between polls.
#[derive(Default)]
pub struct CabinPoll {
    next_s: f64,
    target: f32,
    seal: f32,
}

impl CabinPoll {
    pub fn update(&mut self, natives: Natives, ped: [u64; 2], enabled: bool, now: f64, dt: f64) {
        if !enabled {
            *self = Self::default();
            return;
        }
        if now >= self.next_s {
            self.next_s = now + CABIN_POLL_S;
            self.target = cabin_seal_of(natives, ped);
        }
        let k = 1.0 - (-dt.max(0.0) / 0.06).exp();
        self.seal += (self.target - self.seal) * k as f32;
    }

    pub fn seal(&self) -> f32 {
        self.seal
    }
}

pub const ALL: [(&str, u64); 28] = [
    ("IS_PED_ARMED", IS_PED_ARMED),
    ("_GET_SCRIPT_TIME_SCALE", GET_SCRIPT_TIME_SCALE),
    ("GET_ENTITY_MODEL", GET_ENTITY_MODEL),
    ("DOES_VEHICLE_HAVE_ROOF", DOES_VEHICLE_HAVE_ROOF),
    ("IS_VEHICLE_A_CONVERTIBLE", IS_VEHICLE_A_CONVERTIBLE),
    ("GET_CONVERTIBLE_ROOF_STATE", GET_CONVERTIBLE_ROOF_STATE),
    ("IS_THIS_MODEL_A_BIKE", IS_THIS_MODEL_A_BIKE),
    ("IS_THIS_MODEL_A_BOAT", IS_THIS_MODEL_A_BOAT),
    ("IS_THIS_MODEL_A_BICYCLE", IS_THIS_MODEL_A_BICYCLE),
    ("IS_THIS_MODEL_A_QUADBIKE", IS_THIS_MODEL_A_QUADBIKE),
    ("IS_VEHICLE_WINDOW_INTACT", IS_VEHICLE_WINDOW_INTACT),
    ("GET_VEHICLE_DOOR_ANGLE_RATIO", GET_VEHICLE_DOOR_ANGLE_RATIO),
    ("HAS_BULLET_IMPACTED_IN_AREA", HAS_BULLET_IMPACTED_IN_AREA),
    ("PLAYER_PED_ID", PLAYER_PED_ID),
    ("GET_ENTITY_COORDS", GET_ENTITY_COORDS),
    ("GET_ENTITY_HEADING", GET_ENTITY_HEADING),
    ("GET_GAMEPLAY_CAM_COORD", GET_GAMEPLAY_CAM_COORD),
    ("GET_FINAL_RENDERED_CAM_COORD", GET_FINAL_RENDERED_CAM_COORD),
    ("GET_FINAL_RENDERED_CAM_ROT", GET_FINAL_RENDERED_CAM_ROT),
    ("IS_PED_SHOOTING", IS_PED_SHOOTING),
    ("GET_VEHICLE_PED_IS_USING", GET_VEHICLE_PED_IS_USING),
    ("IS_PED_SWIMMING_UNDER_WATER", IS_PED_SWIMMING_UNDER_WATER),
    ("GET_CURRENT_PED_WEAPON", GET_CURRENT_PED_WEAPON),
    (
        "_IS_PED_CURRENT_WEAPON_SILENCED",
        IS_PED_CURRENT_WEAPON_SILENCED,
    ),
    ("GET_INTERIOR_FROM_ENTITY", GET_INTERIOR_FROM_ENTITY),
    ("START_SHAPE_TEST_LOS_PROBE", START_LOS_PROBE),
    (
        "START_EXPENSIVE_SYNCHRONOUS_SHAPE_TEST_LOS_PROBE",
        START_SYNC_LOS_PROBE,
    ),
    (
        "GET_SHAPE_TEST_RESULT_INCLUDING_MATERIAL",
        GET_SHAPE_TEST_RESULT_MATERIAL,
    ),
];

/// What one tick sees of the player and camera.
#[derive(Clone, Copy, Debug, Default)]
pub struct Snapshot {
    pub ped: [u64; 2],
    pub listener: Vec3,
    pub yaw_rad: f32,
    pub position: Vec3,
    pub weapon_hash: u32,
    /// The game's own firearm test; None without the native.
    pub armed_with_gun: Option<bool>,
    pub shooting: bool,
    pub suppressed: bool,
    pub underwater: bool,
    pub interior: i32,
    /// Raw script time scale; 0 when the native gave no answer.
    pub time_scale: f32,
}

/// Reports missing natives once.
pub fn report(host: Host) {
    let natives = host.natives();
    let missing: Vec<&str> = ALL
        .iter()
        .filter(|(_, h)| !natives.exists(*h))
        .map(|(n, _)| *n)
        .collect();
    host.log(
        LogLevel::Info,
        &format!(
            "resolved {}/{} natives (missing: {missing:?})",
            ALL.len() - missing.len(),
            ALL.len()
        ),
    );
}

fn call<const N: usize>(natives: Natives, hash: u64, args: &[u64]) -> Option<[u64; N]> {
    if !natives.exists(hash) {
        return None;
    }
    // SAFETY: only reached from the script thread; arg cells match each handler.
    unsafe { natives.call::<N>(hash, args) }
}

fn truthy(natives: Natives, hash: u64, ped: [u64; 2]) -> bool {
    call::<1>(natives, hash, &ped).is_some_and(|r| r[0] & 0xFF != 0)
}

pub fn pack_vec(v: Vec3) -> [u64; 2] {
    [
        u64::from(v.x.to_bits()) | u64::from(v.y.to_bits()) << 32,
        u64::from(v.z.to_bits()),
    ]
}

pub fn unpack_vec(r: [u64; 2]) -> Option<Vec3> {
    let v = Vec3::new(
        f32::from_bits(r[0] as u32),
        f32::from_bits((r[0] >> 32) as u32),
        f32::from_bits(r[1] as u32),
    );
    (v.x.is_finite() && v.y.is_finite() && v.z.is_finite()).then_some(v)
}

/// For positions, where all zeros means the native gave no answer.
pub fn unpack_nonzero_vec(r: [u64; 2]) -> Option<Vec3> {
    unpack_vec(r).filter(|v| v.x != 0.0 || v.y != 0.0 || v.z != 0.0)
}

fn position_vector(natives: Natives, hash: u64, args: &[u64]) -> Option<Vec3> {
    call::<2>(natives, hash, args).and_then(unpack_nonzero_vec)
}

pub fn is_shooting(natives: Natives, ped: [u64; 2]) -> bool {
    truthy(natives, IS_PED_SHOOTING, ped)
}

pub fn is_silenced(natives: Natives, ped: [u64; 2]) -> bool {
    truthy(natives, IS_PED_CURRENT_WEAPON_SILENCED, ped)
}

pub fn position(natives: Natives, ped: [u64; 2]) -> Option<Vec3> {
    position_vector(natives, GET_ENTITY_COORDS, &[ped[0], ped[1], 1])
}

pub fn interior(natives: Natives, ped: [u64; 2]) -> i32 {
    call::<1>(natives, GET_INTERIOR_FROM_ENTITY, &ped).map_or(0, |r| r[0] as u32 as i32)
}

/// Whether any bullet struck within `radius` of `center`; false without the native.
pub fn bullet_impact_near(natives: Natives, center: Vec3, radius: f32) -> bool {
    let cell = |v: f32| u64::from(v.to_bits());
    let args = [cell(center.x), cell(center.y), cell(center.z), cell(radius)];
    args[..3]
        .iter()
        .all(|&a| f32::from_bits(a as u32).is_finite())
        && flag(natives, HAS_BULLET_IMPACTED_IN_AREA, &args)
}

/// Zero while unarmed.
pub fn weapon_hash(natives: Natives, ped: [u64; 2]) -> u32 {
    let mut weapon = 0_u64;
    let out = std::ptr::from_mut(&mut weapon) as u64;
    let armed = call::<1>(natives, GET_CURRENT_PED_WEAPON, &[ped[0], ped[1], out, 0])
        .is_some_and(|r| r[0] & 0xFF != 0);
    // SAFETY: the native wrote through `out`; read it back after the call.
    if armed {
        (unsafe { std::ptr::read_volatile(&raw const weapon) }) as u32
    } else {
        0
    }
}

/// Whether the equipped weapon is a firearm; None without the native.
pub fn is_armed_with_gun(natives: Natives, ped: [u64; 2]) -> Option<bool> {
    call::<1>(natives, IS_PED_ARMED, &[ped[0], ped[1], ARMED_FIREARM]).map(|r| r[0] & 0xFF != 0)
}

/// None while there is no player ped or position.
pub fn snapshot(natives: Natives) -> Option<Snapshot> {
    let ped = call::<2>(natives, PLAYER_PED_ID, &[]).filter(|p| *p != [0, 0])?;
    let position = position(natives, ped)?;
    let listener = position_vector(natives, GET_FINAL_RENDERED_CAM_COORD, &[])
        .or_else(|| position_vector(natives, GET_GAMEPLAY_CAM_COORD, &[]))
        .unwrap_or(position);
    // Rotation is (pitch, roll, yaw) in degrees.
    // All zeros is a real rotation: level, facing north.
    let rotation = call::<2>(natives, GET_FINAL_RENDERED_CAM_ROT, &[2]).and_then(unpack_vec);
    let yaw_deg = rotation.map(|r| r.z).or_else(|| {
        call::<1>(natives, GET_ENTITY_HEADING, &ped).map(|r| f32::from_bits(r[0] as u32))
    });
    Some(Snapshot {
        ped,
        listener,
        yaw_rad: yaw_deg
            .filter(|y| y.is_finite())
            .unwrap_or(0.0)
            .to_radians(),
        position,
        weapon_hash: weapon_hash(natives, ped),
        armed_with_gun: is_armed_with_gun(natives, ped),
        shooting: is_shooting(natives, ped),
        suppressed: is_silenced(natives, ped),
        underwater: truthy(natives, IS_PED_SWIMMING_UNDER_WATER, ped),
        interior: interior(natives, ped),
        time_scale: call::<1>(natives, GET_SCRIPT_TIME_SCALE, &[])
            .map_or(0.0, |r| f32::from_bits(r[0] as u32)),
    })
}

/// The title writes vectors with aligned moves.
#[repr(C, align(16))]
#[derive(Clone, Copy, Default)]
struct Cell([u64; 2]);

/// World, objects and glass. No vehicles, so the player's own car is not a wall.
const SOLID: u64 = 1 | 16 | 64;
/// Bullets also strike vehicles.
const IMPACTABLE: u64 = SOLID | 2;

/// A Fibonacci ray sphere around the shooter plus one shooter-to-listener ray.
pub struct NativeProbe {
    pub natives: Natives,
    pub ignore: [u64; 2],
}

impl NativeProbe {
    /// `Some(None)` for a miss; `None` when the game gave no answer.
    fn ray(&self, from: Vec3, to: Vec3, flags: u64) -> Option<Option<RayHit>> {
        let ([a, b], [c, d]) = (pack_vec(from), pack_vec(to));
        let args = [a, b, c, d, flags, self.ignore[0], self.ignore[1], 0];
        let handle = call::<1>(self.natives, START_SYNC_LOS_PROBE, &args)?[0] & 0xFFFF_FFFF;
        if handle == 0 {
            return None;
        }
        let mut out = [Cell::default(); 5];
        let [hit, end, normal, material, entity] = out.each_mut().map(|c| c.0.as_mut_ptr() as u64);
        let status = call::<1>(
            self.natives,
            GET_SHAPE_TEST_RESULT_MATERIAL,
            &[handle, hit, end, normal, material, entity],
        )?[0] as u32;
        if status != 2 {
            return None;
        }
        // SAFETY: our buffers, written by the native.
        let [hit, end, normal, material] =
            [0, 1, 2, 3].map(|i| unsafe { std::ptr::read_volatile(&out[i].0) });
        if hit[0] as u32 == 0 {
            return Some(None);
        }
        Some(Some(RayHit {
            point: unpack_vec(end)?,
            normal: unpack_vec(normal)?,
            material: material_index(material[0] as u32),
        }))
    }
}

impl NativeProbe {
    /// What a bullet travelling `from` to `to` struck; None for a miss or no answer.
    pub fn impact(&self, from: Vec3, to: Vec3) -> Option<RayHit> {
        self.ray(from, to, IMPACTABLE).flatten()
    }
}

impl RayProbe for NativeProbe {
    fn probe(&mut self, shooter: Vec3, listener: Vec3, ray_count: u32) -> RayScene {
        // `shooter` is already at muzzle height.
        let rays = (0..ray_count)
            .filter_map(|i| {
                let dir = fibonacci_dir(i, ray_count);
                let hit = self.ray(shooter, shooter + dir.scale(MAX_RAY_M), SOLID)?;
                Some(Ray { dir, hit })
            })
            .collect();
        let blocked = shooter.distance(listener) > 1.0
            && self
                .ray(shooter, listener, SOLID)
                .flatten()
                .is_some_and(|hit| hit.point.distance(listener) > 1.0);
        RayScene {
            origin: shooter,
            rays,
            blocked,
        }
    }
}

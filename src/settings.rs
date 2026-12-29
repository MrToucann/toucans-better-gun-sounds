//! Pause-menu settings, the A/B hotkey and `overrides.ini`.

use std::fs;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use pengvin_mod::Host;
use pengvin_mod::actions::{ActionId, KeyChord};
use pengvin_mod::config::ConfigId;

use crate::config::{BgsConfig, PARAMS, Param};
use crate::weapons::WeaponClass;

const VK_END: u8 = 0x23;

/// `(param, label, step)`.
const SLIDERS: [(Param, &str, f64); 19] = [
    (Param::MixDucking, "Mix ducking", 0.05),
    (Param::MechanicalAction, "Mechanical action", 0.05),
    (Param::Volume, "Volume", 0.05),
    (Param::BassDb, "Bass (dB)", 1.0),
    (Param::StereoWidth, "Stereo width", 0.1),
    (Param::DistanceRolloff, "Distance rolloff", 0.05),
    (Param::MaxDistance, "Max distance (m)", 20.0),
    (Param::MuffleDistance, "Air absorption", 0.1),
    (Param::MuffleWalls, "Wall muffling", 0.1),
    (Param::Shot, "Gunshot level", 0.05),
    (Param::SuppressedVolume, "Suppressed volume", 0.05),
    (Param::Echo, "Echoes", 0.1),
    (Param::Reverb, "Reverb", 0.1),
    (Param::ReverbLength, "Reverb length", 0.05),
    (Param::Tail, "Outdoor tail", 0.1),
    (Param::Distant, "Distant echoes", 0.1),
    (Param::Crack, "Bullet crack", 0.1),
    (Param::BulletAir, "Bullet whoosh", 0.1),
    (Param::Impacts, "Bullet impacts", 0.05),
];

const TOGGLES: [(Param, &str, &str); 6] = [
    (
        Param::VehicleAcoustics,
        "Vehicle acoustics",
        "Cabin boom and glass muffling in vehicles.",
    ),
    (
        Param::SlowMoPitch,
        "Slow-mo pitch",
        "Stretch and deepen gunshots in slow motion.",
    ),
    (
        Param::EarRinging,
        "Ear ringing",
        "A tone after close unsuppressed shots indoors.",
    ),
    (
        Param::Enabled,
        "Enabled",
        "Off restores the base game's gun audio.",
    ),
    (
        Param::NpcShots,
        "NPC shots",
        "Process gunfire from other characters.",
    ),
    (
        Param::ShowText,
        "Show status text",
        "A small status line on screen.",
    ),
];

pub const OVERRIDES_TEMPLATE: &str = "\
; BGS per-weapon overrides. Edit, then press Reload Overrides in Pause > Settings > PengVIn > Mods.
; Lines starting with ; are ignored. Weapon ids are the hex weapon hashes.
[Per weapon]
; sound_pack = mypack             ; folder under sounds/, used while the menu shows default
; shot_weapon_362C337E = 1.2      ; level of one weapon
; weapon_362C337E = pistol_B      ; sound set used by one weapon
; thump_pistol = 3                ; a whole class: pistol revolver smg shotgun rifle sniper lmg
";

/// Raised by host callbacks, consumed on the script tick.
#[derive(Default)]
pub struct Requests {
    pub reload: AtomicBool,
    pub reset: AtomicBool,
    pub toggles: AtomicU32,
}

const PISTOL_LEVEL: f64 = 2.0;
/// Indices are the values of `Param::AcousticProfile`.
const PROFILES: [&str; 2] = ["OG BGS (Faithful)", "Enhanced"];

/// The menu's current values.
#[derive(Clone, Debug, PartialEq)]
pub struct Values {
    pub params: Vec<(Param, f32)>,
    pub pistol_level: f32,
    pub pack: String,
}

pub struct SettingsIds {
    params: Vec<(Param, ConfigId, bool)>,
    pistol: ConfigId,
    pack: ConfigId,
    profile: ConfigId,
    packs: Vec<String>,
}

/// `ini` texts, then the menu: the menu wins for every global it shows (including Enabled),
/// while per-weapon and class overrides from `ini` still win over it. The sound pack is the
/// exception: a menu left on `default` defers to the pack `ini` names.
pub fn build_config(values: &Values, ini: &[String]) -> (BgsConfig, Vec<String>) {
    let mut config = BgsConfig::default();
    if values.pistol_level.is_finite() {
        config
            .overrides
            .class
            .insert((WeaponClass::Pistol, Param::Shot), values.pistol_level);
    }
    let rejected = ini.iter().flat_map(|text| config.apply_ini(text)).collect();
    for &(param, value) in &values.params {
        config.set(param, value);
    }
    if values.pack != "default" {
        config.sound_pack.clone_from(&values.pack);
    }
    (config, rejected)
}

/// Creates the commented template unless the file already exists.
pub fn ensure_overrides(dir: &Path) -> std::io::Result<()> {
    let path = dir.join("overrides.ini");
    if path.exists() {
        return Ok(());
    }
    fs::create_dir_all(dir)?;
    fs::write(path, OVERRIDES_TEMPLATE)
}

unsafe extern "C" fn on_toggle(user: usize, _id: ActionId) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `user` is the `Requests` inside the live mod.
        if let Some(r) = unsafe { (user as *const Requests).as_ref() } {
            r.toggles.fetch_add(1, Ordering::Relaxed);
        }
    }));
}

unsafe extern "C" fn on_reload(user: usize, _id: ConfigId) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: as in `on_toggle`.
        if let Some(r) = unsafe { (user as *const Requests).as_ref() } {
            r.reload.store(true, Ordering::Relaxed);
        }
    }));
}

unsafe extern "C" fn on_reset(user: usize, _id: ConfigId) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: as in `on_toggle`.
        if let Some(r) = unsafe { (user as *const Requests).as_ref() } {
            r.reset.store(true, Ordering::Relaxed);
        }
    }));
}

pub fn register(
    host: Host,
    requests: &Requests,
    packs: Vec<String>,
) -> Result<SettingsIds, String> {
    let cfg = host.config();
    let user = std::ptr::from_ref(requests) as usize;
    let fail = |key: &str| format!("failed to register '{key}'");
    let defaults = BgsConfig::default();
    let mut params = Vec::new();
    for (param, label, description) in TOGGLES {
        let key = PARAMS[param as usize].1;
        let id = cfg
            .register_bool(key, label, description, defaults.flag(param), None, 0)
            .ok_or_else(|| fail(key))?;
        params.push((param, id, true));
    }
    for (param, label, step) in SLIDERS {
        let (_, key, default, min, max) = PARAMS[param as usize];
        let id = cfg
            .register_float(
                key,
                label,
                "",
                default.into(),
                min.into(),
                max.into(),
                step,
                None,
                0,
            )
            .ok_or_else(|| fail(key))?;
        params.push((param, id, false));
    }
    let pistol = cfg
        .register_float(
            "pistol_level",
            "Pistol level",
            "Level of pistols only.",
            PISTOL_LEVEL,
            0.0,
            3.0,
            0.05,
            None,
            0,
        )
        .ok_or_else(|| fail("pistol_level"))?;
    let options: Vec<&str> = packs.iter().map(String::as_str).collect();
    let pack = cfg
        .register_choice(
            "sound_pack",
            "Sound pack",
            "A folder under sounds/.",
            &options,
            0,
            None,
            0,
        )
        .ok_or_else(|| fail("sound_pack"))?;
    let profile = cfg
        .register_choice(
            "acoustic_profile",
            "Acoustic profile",
            "Master bus: the original BGS punch, or more headroom.",
            &PROFILES,
            0,
            None,
            0,
        )
        .ok_or_else(|| fail("acoustic_profile"))?;
    cfg.register_button(
        "reload_overrides",
        "Reload Overrides",
        "Re-reads overrides.ini.",
        on_reload,
        user,
    )
    .ok_or_else(|| fail("reload_overrides"))?;
    cfg.register_button(
        "reset_defaults",
        "Reset Defaults",
        "Restores every setting.",
        on_reset,
        user,
    )
    .ok_or_else(|| fail("reset_defaults"))?;
    host.actions()
        .action("bgs_ab_toggle", "Toggle BGS / base gun audio")
        .description("A/B compare with the base game.")
        .default_key(KeyChord::key(VK_END))
        .on_trigger(on_toggle, user)
        .ok_or_else(|| fail("bgs_ab_toggle"))?;
    Ok(SettingsIds {
        params,
        pistol,
        pack,
        profile,
        packs,
    })
}

impl SettingsIds {
    pub fn read(&self, host: Host) -> Values {
        let cfg = host.config();
        let profile = (Param::AcousticProfile, cfg.get_choice(self.profile) as f32);
        let params = self
            .params
            .iter()
            .map(|&(param, id, is_bool)| {
                let value = if is_bool {
                    f32::from(u8::from(cfg.get_bool(id)))
                } else {
                    cfg.get_float(id) as f32
                };
                (param, value)
            })
            .chain([profile])
            .collect();
        let pack = self.packs.get(cfg.get_choice(self.pack) as usize);
        Values {
            params,
            pistol_level: cfg.get_float(self.pistol) as f32,
            pack: pack.map_or_else(|| "default".into(), Clone::clone),
        }
    }

    /// Flips Enabled and returns the new state.
    pub fn toggle_enabled(&self, host: Host) -> Option<bool> {
        let &(_, id, _) = self.params.iter().find(|p| p.0 == Param::Enabled)?;
        let on = !host.config().get_bool(id);
        host.config().set_bool(id, on);
        Some(on)
    }

    pub fn reset(&self, host: Host) {
        let cfg = host.config();
        for &(param, id, is_bool) in &self.params {
            let default = PARAMS[param as usize].2;
            if is_bool {
                cfg.set_bool(id, default >= 0.5);
            } else {
                cfg.set_float(id, default.into());
            }
        }
        cfg.set_float(self.pistol, PISTOL_LEVEL);
        cfg.set_choice(self.pack, 0);
        cfg.set_choice(self.profile, 0);
    }
}

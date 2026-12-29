//! Tunables and BGS-style INI overrides.
//!
//! Units: `*_db`, `treble` and `suppressed_treble` are dB; distances are metres; everything else is a multiplier (0 = off, 1 = normal). Booleans are 0/1.

use std::collections::HashMap;

use crate::weapons::WeaponClass;

macro_rules! params {
    ($($variant:ident => $name:literal, $default:expr, $min:expr, $max:expr;)*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum Param { $($variant),* }

        /// `(param, ini key, default, min, max)`; the settings menu takes its ranges from this.
        pub const PARAMS: &[(Param, &str, f32, f32, f32)] =
            &[$((Param::$variant, $name, $default, $min, $max)),*];
    };
}

params! {
    Volume => "volume", 0.35, 0.0, 3.0;
    BassDb => "bass_db", -5.0, -24.0, 12.0;
    StereoWidth => "stereo_width", 1.0, 0.0, 2.0;
    DistanceRolloff => "distance_rolloff", 1.0, 0.25, 4.0;
    MaxDistance => "max_distance", 600.0, 20.0, 1000.0;
    SpeedOfSound => "speed_of_sound_mps", 343.0, 100.0, 1000.0;
    MuffleDistance => "muffle_distance", 1.0, 0.0, 3.0;
    MuffleWalls => "muffle_walls", 1.0, 0.0, 3.0;
    MuffleEchoes => "muffle_echoes", 2.0, 0.0, 3.0;
    Shot => "shot", 2.0, 0.0, 3.0;
    Thump => "thump", 0.0, 0.0, 3.0;
    Punch => "punch", 0.5, 0.0, 4.0;
    Treble => "treble", 5.0, -18.0, 12.0;
    Snap => "snap", 0.0, 0.0, 3.0;
    SuppressedVolume => "suppressed_volume", 0.7, 0.0, 3.0;
    SuppressedThump => "suppressed_thump", 0.0, 0.0, 3.0;
    SuppressedTreble => "suppressed_treble", 12.0, -18.0, 24.0;
    SuppressedGas => "suppressed_gas", 1.0, 0.0, 3.0;
    SuppressedBody => "suppressed_body", 1.0, 0.0, 3.0;
    Echo => "echo", 1.0, 0.0, 3.0;
    Reverb => "reverb", 1.0, 0.0, 3.0;
    ReverbLength => "reverb_length", 1.0, 0.2, 3.0;
    Tail => "tail", 3.0, 0.0, 3.0;
    Distant => "distant", 1.0, 0.0, 5.0;
    DistantLength => "distant_length", 8.0, 0.25, 20.0;
    GroundEcho => "ground_echo", 0.05, 0.0, 1.0;
    Crack => "crack", 1.0, 0.0, 3.0;
    CrackBody => "crack_body", 0.1, 0.0, 3.0;
    CrackTreble => "crack_treble", 6.0, -12.0, 12.0;
    BulletAir => "bullet_air", 3.0, 0.0, 3.0;
    Enabled => "enabled", 1.0, 0.0, 1.0;
    NpcShots => "npc_shots", 1.0, 0.0, 1.0;
    EarRinging => "ear_ringing", 0.0, 0.0, 1.0;
    RaysPerShot => "rays_per_shot", 48.0, 24.0, 96.0;
    ShowText => "show_text", 0.0, 0.0, 1.0;
    // 420 Hz stage; BGS's mix value is not recovered, so it is off.
    Warmth => "warmth", 0.0, 0.0, 1.0;
    // Master bus order: 0 = OG BGS (faithful), 1 = enhanced.
    AcousticProfile => "acoustic_profile", 0.0, 0.0, 1.0;
    MixDucking => "mix_ducking", 0.7, 0.0, 1.5;
    VehicleAcoustics => "vehicle_acoustics", 1.0, 0.0, 1.0;
    MechanicalAction => "mechanical_action", 0.8, 0.0, 2.0;
    SlowMoPitch => "slow_mo_pitch", 1.0, 0.0, 1.0;
    Impacts => "impacts", 1.0, 0.0, 2.0;
}

fn spec(name: &str) -> Option<&'static (Param, &'static str, f32, f32, f32)> {
    PARAMS.iter().find(|p| p.1 == name)
}

#[derive(Clone, Debug, Default)]
pub struct WeaponOverrides {
    pub class: HashMap<(WeaponClass, Param), f32>,
    pub weapon: HashMap<(u32, Param), f32>,
    pub weapon_pack: HashMap<u32, String>,
}

#[derive(Clone, Debug)]
pub struct BgsConfig {
    values: Vec<f32>,
    pub sound_pack: String,
    pub overrides: WeaponOverrides,
}

impl Default for BgsConfig {
    fn default() -> Self {
        let mut overrides = WeaponOverrides::default();
        for (param, value) in [
            (Param::Shot, 2.0),
            (Param::Thump, 0.25),
            (Param::Punch, 0.5),
            (Param::Treble, 3.0),
            (Param::Snap, 1.0),
        ] {
            overrides.class.insert((WeaponClass::Pistol, param), value);
        }
        Self {
            values: PARAMS.iter().map(|p| p.2).collect(),
            sound_pack: "default".into(),
            overrides,
        }
    }
}

fn parse_value(text: &str) -> Option<f32> {
    match text.to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" => Some(1.0),
        "false" | "no" | "off" => Some(0.0),
        other => other.parse::<f32>().ok().filter(|v| v.is_finite()),
    }
}

/// Pack names become directory names, so path syntax is rejected.
pub(crate) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

impl BgsConfig {
    pub fn get(&self, param: Param) -> f32 {
        self.values[param as usize]
    }

    pub fn flag(&self, param: Param) -> bool {
        self.get(param) >= 0.5
    }

    pub fn set(&mut self, param: Param, value: f32) {
        if value.is_finite() {
            let (_, _, _, min, max) = PARAMS[param as usize];
            self.values[param as usize] = value.clamp(min, max);
        }
    }

    /// Weapon override, then class override, then the global value.
    pub fn value_for(&self, param: Param, class: WeaponClass, hash: u32) -> f32 {
        self.overrides
            .weapon
            .get(&(hash, param))
            .or_else(|| self.overrides.class.get(&(class, param)))
            .copied()
            .unwrap_or_else(|| self.get(param))
    }

    /// Applies one `key = value` pair. Returns false for unknown or malformed input.
    pub fn apply(&mut self, key: &str, value: &str) -> bool {
        let mut key = key.trim().to_ascii_lowercase();
        // BGS calls the shelf `bass`.
        if key == "bass" {
            key = "bass_db".into();
        }
        let value = value.trim();
        if key == "sound_pack" {
            let ok = valid_name(value);
            if ok {
                self.sound_pack = value.into();
            }
            return ok;
        }
        if let Some(hex) = key.strip_prefix("weapon_") {
            let Ok(hash) = u32::from_str_radix(hex.trim_start_matches("0x"), 16) else {
                return false;
            };
            let ok = valid_name(value);
            if ok {
                self.overrides.weapon_pack.insert(hash, value.into());
            }
            return ok;
        }
        let Some(number) = parse_value(value) else {
            return false;
        };
        if let Some(&(param, ..)) = spec(&key) {
            self.set(param, number);
            return true;
        }
        // `<param>_weapon_<hex>`
        if let Some((name, hex)) = key.split_once("_weapon_") {
            let (Some(&(param, _, _, min, max)), Ok(hash)) = (
                spec(name),
                u32::from_str_radix(hex.trim_start_matches("0x"), 16),
            ) else {
                return false;
            };
            self.overrides
                .weapon
                .insert((hash, param), number.clamp(min, max));
            return true;
        }
        // `<param>_<class>`
        let Some((name, class)) = key.rsplit_once('_') else {
            return false;
        };
        let (Some(&(param, _, _, min, max)), Some(class)) = (spec(name), WeaponClass::parse(class))
        else {
            return false;
        };
        self.overrides
            .class
            .insert((class, param), number.clamp(min, max));
        true
    }

    /// Parses INI text; returns the lines that could not be applied.
    pub fn apply_ini(&mut self, text: &str) -> Vec<String> {
        let mut rejected = Vec::new();
        for raw in text.lines() {
            let line = raw.split([';', '#']).next().unwrap_or("").trim();
            if line.is_empty() || line.starts_with('[') {
                continue;
            }
            if !line.split_once('=').is_some_and(|(k, v)| self.apply(k, v)) {
                rejected.push(line.to_string());
            }
        }
        rejected
    }
}

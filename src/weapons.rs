//! GTA VI weapon table (Phase 1 spec section 4).

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WeaponClass {
    Pistol,
    Revolver,
    Smg,
    Shotgun,
    Rifle,
    Sniper,
    Lmg,
}

impl WeaponClass {
    pub const ALL: [Self; 7] = [
        Self::Pistol,
        Self::Revolver,
        Self::Smg,
        Self::Shotgun,
        Self::Rifle,
        Self::Sniper,
        Self::Lmg,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Pistol => "pistol",
            Self::Revolver => "revolver",
            Self::Smg => "smg",
            Self::Shotgun => "shotgun",
            Self::Rifle => "rifle",
            Self::Sniper => "sniper",
            Self::Lmg => "lmg",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|c| c.name().eq_ignore_ascii_case(text.trim()))
    }

    pub const fn default_pack(self) -> &'static str {
        match self {
            Self::Pistol => "pistol_A",
            Self::Revolver => "revolver_A",
            Self::Smg => "smg_A",
            Self::Shotgun => "shotgun_A",
            Self::Rifle => "rifle_A",
            Self::Sniper => "sniper_A",
            Self::Lmg => "lmg_A",
        }
    }

    /// Typical muzzle velocity, for bullet crack vs whoosh selection.
    pub const fn muzzle_velocity_mps(self) -> f32 {
        match self {
            Self::Pistol => 370.0,
            Self::Revolver => 420.0,
            Self::Smg => 400.0,
            Self::Shotgun => 400.0,
            Self::Rifle => 880.0,
            Self::Sniper => 850.0,
            Self::Lmg => 850.0,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct WeaponInfo {
    pub weapon_hash: u32,
    pub pack_key: &'static str,
    pub class: WeaponClass,
    pub display_name: &'static str,
}

const fn w(
    weapon_hash: u32,
    pack_key: &'static str,
    class: WeaponClass,
    display_name: &'static str,
) -> WeaponInfo {
    WeaponInfo {
        weapon_hash,
        pack_key,
        class,
        display_name,
    }
}

use WeaponClass::{Lmg, Pistol, Revolver, Rifle, Shotgun, Smg, Sniper};

pub const WEAPONS: [WeaponInfo; 53] = [
    w(0x6370_1876, "pistol_A", Pistol, "Duke 1922"),
    w(0x29EB_8AE0, "revolver_A", Revolver, "Fairview Kalinga .50"),
    w(0x362C_337E, "pistol_A", Pistol, "Girardi ES9"),
    w(0xB46F_4EFE, "pistol_A", Pistol, "Girardi ES18"),
    w(0x5875_B5DC, "pistol_A", Pistol, "Klose K17"),
    w(0x58A6_DAA2, "pistol_A", Pistol, "Klose K17 MCD"),
    w(0x9FCA_D864, "pistol_A", Pistol, "Schlamm DRX"),
    w(0xA0F6_D6A7, "pistol_B", Pistol, "Scorpio Nipper .38"),
    w(0x6390_0E61, "revolver_A", Revolver, "Duke Mustang .357"),
    w(0xB094_2FB7, "revolver_A", Revolver, "Hawk & Little .38"),
    w(0x796A_1F2A, "revolver_A", Revolver, "Hawk & Little Morgan"),
    w(0xA96D_4140, "revolver_A", Revolver, "Scorpio Akulus"),
    w(0x40C2_BFB8, "revolver_A", Revolver, "Wortham WCR1"),
    w(0x78F7_8BAD, "smg_A", Smg, "AdB PD-90"),
    w(0x5EA6_E528, "smg_A", Smg, "BZI Vatra"),
    w(0x3B20_9582, "smg_A", Smg, "Deever Tech DSG"),
    w(0x42A2_194A, "smg_A", Smg, "Schlamm DW-9"),
    w(0x9B87_7501, "smg_A", Smg, "Vom Feuer VF5"),
    w(0xEDDA_1BF8, "smg_B", Smg, "Vom Feuer VF5C"),
    w(0x241C_85A2, "smg_B", Smg, "Wortham W-10"),
    w(0x817F_229B, "smg_B", Smg, "Zhang Wu Type 9"),
    w(0xD20C_3144, "rifle_B", Rifle, "AdB FRA"),
    w(0x298D_4E30, "rifle_A", Rifle, "Duke 556"),
    w(0x1CDD_313E, "rifle_B", Rifle, "Hillinger Heathen"),
    w(0x01B4_2DD9, "rifle_A", Rifle, "Kozlov Hind"),
    w(0x5DD5_E66D, "rifle_A", Rifle, "Kozlov KZ-59"),
    w(0xB371_B958, "rifle_A", Rifle, "Vom Feuer VF-G1"),
    w(0xE685_E32F, "rifle_B", Rifle, "Hawk & Little Mediator"),
    w(0xACBF_3E81, "rifle_B", Rifle, "Hillinger M306"),
    w(0xCF33_9C0D, "rifle_B", Rifle, "Hillinger M306 TMR"),
    w(0x7708_0F3E, "rifle_B", Rifle, "Wortham W-14"),
    w(0x5694_B416, "pistol_B", Pistol, "Wortham W-22"),
    w(0x73C0_E6BD, "shotgun_A", Shotgun, "Fortune & Son Gorse 425"),
    w(
        0xF238_661C,
        "shotgun_A",
        Shotgun,
        "Fortune & Son Moreland 850",
    ),
    w(0x2E40_179C, "shotgun_C", Shotgun, "Girardi AZ1200"),
    w(0xA4C5_1AAE, "shotgun_A", Shotgun, "Girardi Super400"),
    w(0x218C_BD7D, "shotgun_C", Shotgun, "Girardi Verro"),
    w(0x8A47_693C, "shotgun_A", Shotgun, "Goodwin Comshot 12"),
    w(0x6231_5124, "shotgun_C", Shotgun, "Kozlov KVGA-12"),
    w(0x6EE1_85AC, "shotgun_B", Shotgun, "Mason & Keen Longshot"),
    w(0xDD26_FA33, "shotgun_B", Shotgun, "Mason & Keen Shortstraw"),
    w(0x3A7F_4DE1, "shotgun_B", Shotgun, "Shrewsbury Drifter"),
    w(0xF6A4_9C8C, "shotgun_B", Shotgun, "Shrewsbury Hobo"),
    w(0xF6F0_83A9, "sniper_A", Sniper, "Fairview FF-50"),
    w(0x2F82_4957, "sniper_A", Sniper, "Fairview FF-SR"),
    w(0x13A8_DC79, "sniper_B", Sniper, "Fortune & Son Laird 350"),
    w(0x3DB0_3763, "sniper_B", Sniper, "Shrewsbury SM-69"),
    w(0xC4E9_D4ED, "sniper_A", Sniper, "Shrewsbury SMS-01"),
    w(0xD188_2243, "lmg_A", Lmg, "AdB M350"),
    w(0xF2FB_85F4, "lmg_B", Lmg, "Goodwin LMG 6"),
    w(
        0xA13B_CF8E,
        "rifle_A",
        Rifle,
        "Assault Rifle (Story Version)",
    ),
    w(0x7F02_43FE, "pistol_A", Pistol, "Pistol (Story Version)"),
    w(0xE33B_F980, "shotgun_A", Shotgun, "Shotgun (Story Version)"),
];

pub const FALLBACK: WeaponInfo = w(0, "pistol_A", Pistol, "Unknown weapon");

pub fn lookup(hash: u32) -> Option<&'static WeaponInfo> {
    WEAPONS.iter().find(|w| w.weapon_hash == hash)
}

/// Whether a "shooting" ped holds a gun: a listed or user-overridden weapon,
/// or one the game reports as a firearm. Throwables and melee are neither.
pub fn is_firearm(
    weapon_hash: u32,
    armed_with_gun: Option<bool>,
    has_custom_override: bool,
) -> bool {
    weapon_hash != 0
        && (lookup(weapon_hash).is_some() || has_custom_override || armed_with_gun.unwrap_or(false))
}

/// Unknown firearms sound like the fallback pistol.
pub fn resolve(hash: u32) -> &'static WeaponInfo {
    lookup(hash).unwrap_or(&FALLBACK)
}

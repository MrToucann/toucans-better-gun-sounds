use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::Core;
use crate::acoustics::*;
use crate::assets::{AssetBank, PACKS};
use crate::config::{BgsConfig, Param};
use crate::dsp::space::{Hrtf, IrKey, echo_cutoff_hz, velvet};
use crate::dsp::*;
use crate::hooks::*;
use crate::settings::{self, Values};
use crate::weapons::{self, WEAPONS, WeaponClass};
use crate::world::*;

/// The release archive's sound pack (not tracked); unpack it here before testing.
const SOUNDS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/sounds/default");
const PISTOL: u32 = 0x362C_337E;

/// `None` on a clean clone, where tests that need the sound pack return early.
fn require_sounds_dir() -> Option<PathBuf> {
    let dir = PathBuf::from(SOUNDS);
    if dir.is_dir() {
        Some(dir)
    } else {
        eprintln!("skipped: no sound pack at {SOUNDS}");
        None
    }
}

fn bank() -> &'static AssetBank {
    static BANK: OnceLock<AssetBank> = OnceLock::new();
    BANK.get_or_init(|| AssetBank::load(Path::new(SOUNDS), "default").expect("real sound pack"))
}

fn outdoor() -> EnvironmentProfile {
    solve(&RayScene::default(), 0)
}

fn solve(scene: &RayScene, interior: i32) -> EnvironmentProfile {
    EnvironmentProfile::solve(scene, Vec3::default(), interior)
}

/// An axis-aligned surface: axis, position, top height, material.
type Surface = (usize, f32, f32, u8);

/// Casts a Fibonacci sphere from the origin against infinite planes.
fn scene(n: u32, surfaces: &[Surface]) -> RayScene {
    let rays = (0..n)
        .map(|i| {
            let dir = fibonacci_dir(i, n);
            let d = [dir.x, dir.y, dir.z];
            let hit = surfaces
                .iter()
                .filter_map(|&(axis, at, top, material)| {
                    let t = at / d[axis];
                    let point = dir.scale(t);
                    let mut normal = [0.0; 3];
                    normal[axis] = -at.signum();
                    (t > 0.0 && t <= MAX_RAY_M && point.z <= top).then_some((
                        t,
                        RayHit {
                            point,
                            normal: Vec3::new(normal[0], normal[1], normal[2]),
                            material,
                        },
                    ))
                })
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .map(|(_, hit)| hit);
            Ray { dir, hit }
        })
        .collect();
    RayScene {
        rays,
        ..RayScene::default()
    }
}

fn room(half: f32) -> RayScene {
    const TOP: f32 = 1e3;
    scene(
        64,
        &[
            (0, half, TOP, 0),
            (0, -half, TOP, 0),
            (1, half, TOP, 0),
            (1, -half, TOP, 0),
            (2, 2.0, TOP, 0),
            (2, -1.5, TOP, 0),
        ],
    )
}

fn street() -> RayScene {
    scene(64, &[(2, -1.5, 0.0, 6)])
}

fn alley() -> RayScene {
    scene(
        64,
        &[(0, 3.0, 12.0, 1), (0, -3.0, 12.0, 1), (2, -1.5, 0.0, 6)],
    )
}

fn shot_at(pos: Vec3) -> ShotEvent {
    ShotEvent {
        weapon_hash: PISTOL,
        shooter: pos,
        ..ShotEvent::default()
    }
}

fn render(engine: &mut DspEngine, seconds: f32) -> Vec<[f32; 2]> {
    let mut out = vec![0.0; (seconds * 48_000.0) as usize * 2];
    // Odd block size exercises events that straddle blocks.
    out.chunks_mut(2 * 733).for_each(|c| engine.render(c));
    out.as_chunks::<2>().0.to_vec()
}

fn render_shot(cfg: &BgsConfig, shot: ShotEvent, env: &EnvironmentProfile) -> Vec<[f32; 2]> {
    let mut engine = DspEngine::default();
    let pack = bank().pack("pistol_A").unwrap();
    engine.trigger_shot(pack, cfg, &shot, &Listener::default(), env);
    render(&mut engine, 4.0)
}

fn energy(frames: &[[f32; 2]]) -> f64 {
    frames.iter().flatten().map(|&x| f64::from(x * x)).sum()
}

fn brightness(frames: &[[f32; 2]]) -> f64 {
    let mut lp = OnePole::new(2_000.0);
    let (mut low, mut high) = (0.0, 0.0);
    for f in frames {
        let x = f[0] + f[1];
        let l = lp.low(x);
        low += f64::from(l * l);
        high += f64::from((x - l) * (x - l));
    }
    high / low
}

fn onset(frames: &[[f32; 2]], channel: usize) -> usize {
    frames
        .iter()
        .position(|f| f[channel].abs() > 1e-5)
        .expect("silent")
}

#[test]
fn real_packs_load() {
    let Some(_) = require_sounds_dir() else {
        return;
    };
    let bank = bank();
    assert_eq!(bank.len(), 14);
    let mut own_tails = 0;
    for key in PACKS {
        let pack = bank.pack(key).unwrap();
        assert!(pack.shots.iter().all(|s| s.len() == 4_320), "{key}");
        // 2345 ms at 48 kHz, pitch-scaled for fallbacks.
        assert!((107_000..=119_000).contains(&pack.tail.len()), "{key}");
        let peak = pack
            .tail
            .iter()
            .flatten()
            .fold(0.0_f32, |m, x| m.max(x.abs()));
        assert!(peak > 0.002 && peak <= 1.0, "{key} tail peak {peak}");
        own_tails += usize::from(!pack.tail_is_fallback);
    }
    assert_eq!(own_tails, 11);
    for key in ["smg_B", "shotgun_C", "lmg_B"] {
        assert!(bank.pack(key).unwrap().tail_is_fallback);
    }
}

#[test]
fn distance_reduces_level_and_treble() {
    let Some(_) = require_sounds_dir() else {
        return;
    };
    let cfg = BgsConfig::default();
    let results: Vec<(f64, f64)> = [5.0, 30.0, 100.0, 300.0, 500.0]
        .map(|d| {
            let out = render_shot(&cfg, shot_at(Vec3::new(0.0, d, 0.0)), &outdoor());
            (
                10.0 * energy(&out).ln() * std::f64::consts::LOG10_E,
                brightness(&out),
            )
        })
        .to_vec();
    for pair in results.windows(2) {
        assert!(pair[1].0 < pair[0].0, "level {results:?}");
    }
    // Volume precedes the clipper, so even the 5 m shot keeps its treble.
    assert!(
        results.windows(2).all(|p| p[1].1 < p[0].1),
        "brightness {results:?}"
    );
    assert!(results[0].0 - results[3].0 >= 18.0, "{results:?}");
    assert!(air_absorption_cutoff_hz(5.0, 1.0) > 18_000.0);
    assert!(air_absorption_cutoff_hz(600.0, 1.0) < 750.0);
}

#[test]
fn sound_travels_at_343_mps() {
    let Some(_) = require_sounds_dir() else {
        return;
    };
    let cfg = BgsConfig::default();
    assert_eq!(delay_samples(171.5), 24_000);
    let out = render_shot(&cfg, shot_at(Vec3::new(0.0, 171.5, 0.0)), &outdoor());
    assert!(onset(&out, 0).abs_diff(24_000) <= 50);

    let mut engine = DspEngine::default();
    let listener = Listener::default();
    let pack = bank().pack("rifle_A").unwrap();
    engine.trigger_shot(
        pack,
        &cfg,
        &shot_at(Vec3::new(0.0, 200.0, 0.0)),
        &listener,
        &outdoor(),
    );
    let bullet = BulletEvent {
        closest_point: Vec3::new(10.0, 0.0, 0.0),
        travel_m: 100.0,
        speed_mps: 900.0,
    };
    engine.trigger_bullet(&cfg, &bullet, &listener);
    let out = render(&mut engine, 1.5);
    let blast = delay_samples(200.0);
    let peak = |range: std::ops::Range<usize>| {
        let level = |i: usize| out[i][0].abs().max(out[i][1].abs());
        range
            .max_by(|&a, &b| level(a).total_cmp(&level(b)))
            .unwrap()
    };
    let crack = peak(0..blast);
    let muzzle = peak(blast..out.len());
    assert!(muzzle - crack > 19_200, "crack {crack} muzzle {muzzle}");
}

#[test]
fn binaural_cues_follow_the_shooter() {
    let Some(_) = require_sounds_dir() else {
        return;
    };
    let cfg = BgsConfig::default();
    for (x, near, far) in [(-20.0, 0, 1), (20.0, 1, 0)] {
        let out = render_shot(&cfg, shot_at(Vec3::new(x, 0.0, 0.0)), &outdoor());
        assert!(onset(&out, near) < onset(&out, far));
        // Cross-correlation lag: 23 samples of ITD plus the head-shadow group delay.
        let correlation =
            |lag: usize| -> f32 { (0..9_600).map(|i| out[i][near] * out[i + lag][far]).sum() };
        let lag = (0..80)
            .max_by(|&a, &b| correlation(a).total_cmp(&correlation(b)))
            .unwrap();
        assert!((23..=32).contains(&lag), "lag {lag}");
        let level = |c: usize| out.iter().map(|f| f[c] * f[c]).sum::<f32>();
        assert!(level(near) > level(far));
    }
    // Facing west (+90 deg) puts a northern source on the right.
    let listener = Listener {
        yaw_rad: std::f32::consts::FRAC_PI_2,
        ..Listener::default()
    };
    assert!(listener.lateral(Vec3::new(0.0, 10.0, 0.0)) > 0.99);
}

#[test]
fn own_shots_stay_centred_over_the_shoulder() {
    let Some(_) = require_sounds_dir() else {
        return;
    };
    let mut cfg = BgsConfig::default();
    // Direct blast only.
    for param in [
        Param::Echo,
        Param::GroundEcho,
        Param::Reverb,
        Param::Tail,
        Param::Distant,
    ] {
        cfg.set(param, 0.0);
    }
    let listener = Listener {
        pos: Vec3::new(0.75, -1.6, 1.5),
        ..Listener::default()
    };
    let rms = |mine: bool| {
        let mut engine = DspEngine::default();
        let pack = bank().pack("pistol_A").unwrap();
        let shot = ShotEvent {
            mine,
            ..shot_at(Vec3::new(0.0, 0.0, 1.0))
        };
        engine.trigger_shot(pack, &cfg, &shot, &listener, &outdoor());
        let out = render(&mut engine, 1.0);
        [0, 1].map(|c| (out.iter().map(|f| f[c] * f[c]).sum::<f32>() / out.len() as f32).sqrt())
    };
    let [left, right] = rms(true);
    assert!(
        left > 0.0 && (left - right).abs() / left < 0.01,
        "own {left} {right}"
    );
    let [left, right] = rms(false);
    assert!(left > 1.5 * right, "npc {left} {right}");
}

#[test]
fn walls_muffle_and_rooms_reverberate() {
    let Some(_) = require_sounds_dir() else {
        return;
    };
    let cfg = BgsConfig::default();
    let shot = shot_at(Vec3::new(0.0, 20.0, 0.0));
    let clear = render_shot(&cfg, shot, &outdoor());
    let blocked_env = solve(
        &RayScene {
            blocked: true,
            ..RayScene::default()
        },
        0,
    );
    let blocked = render_shot(&cfg, shot, &blocked_env);
    assert!(energy(&blocked) < 0.5 * energy(&clear));
    assert!(brightness(&blocked) < brightness(&clear));

    let mine = ShotEvent {
        mine: true,
        ..shot_at(Vec3::new(0.0, 1.0, 0.0))
    };
    // Without the recorded tail, anything after the dry shot and reflections is room reverb.
    let mut dry = cfg.clone();
    dry.set(Param::Tail, 0.0);
    let late = |cfg: &BgsConfig, env: &EnvironmentProfile| {
        energy(&render_shot(cfg, mine, env)[9_600..48_000])
    };
    let room = solve(&room(5.0), 7);
    let (indoor, open) = (late(&dry, &room), late(&dry, &outdoor()));
    assert!(indoor > 0.0 && indoor > 10.0 * open, "{indoor} vs {open}");
    let mut unreverberated = cfg.clone();
    unreverberated.set(Param::Reverb, 0.0);
    assert!(late(&cfg, &room) > late(&unreverberated, &room));
}

struct Counting(u32);

impl RayProbe for Counting {
    fn probe(&mut self, shooter: Vec3, _: Vec3, rays: u32) -> RayScene {
        self.0 += 1;
        assert!((MIN_RAYS..=MAX_RAYS).contains(&rays));
        RayScene::open(shooter)
    }
}

#[test]
fn acoustics_cache_reuses_cells() {
    let Some(_) = require_sounds_dir() else {
        return;
    };
    let mut core = Core {
        assets: AssetBank::load(Path::new(SOUNDS), "default").ok(),
        ..Core::default()
    };
    let mut probe = Counting(0);
    let listener = Listener::default();
    let mut fire = |core: &mut Core, x: f32, now: f64, mine: bool| {
        let shot = ShotEvent {
            mine,
            ..shot_at(Vec3::new(x, 0.5, 0.5))
        };
        core.on_shot(&shot, &listener, 0, now, &mut probe);
        probe.0
    };
    assert_eq!(fire(&mut core, 0.5, 0.0, true), 1);
    assert_eq!(fire(&mut core, 1.5, 0.1, true), 1);
    assert_eq!(fire(&mut core, 2.5, 0.2, false), 1);
    assert_eq!(fire(&mut core, 9.0, 0.3, false), 2);
    assert_eq!(fire(&mut core, 9.0, 5.0, false), 3);
    assert!(core.engine().is_active());
}

// Pistols are not: their suppressed blast is about as loud as the unsuppressed one.
#[test]
fn suppressed_rifle_is_quieter() {
    let Some(_) = require_sounds_dir() else {
        return;
    };
    let cfg = BgsConfig::default();
    let rifle = WEAPONS
        .iter()
        .find(|w| w.pack_key == "rifle_A")
        .unwrap()
        .weapon_hash;
    let [a, b] = [false, true].map(|suppressed| {
        let mut engine = DspEngine::default();
        let shot = ShotEvent {
            weapon_hash: rifle,
            suppressed,
            ..shot_at(Vec3::new(0.0, 10.0, 0.0))
        };
        let pack = bank().pack("rifle_A").unwrap();
        engine.trigger_shot(pack, &cfg, &shot, &Listener::default(), &outdoor());
        energy(&render(&mut engine, 4.0))
    });
    assert!(b > 0.0 && b < 0.75 * a, "{b} vs {a}");
}

#[test]
fn bullets_crack_or_whoosh() {
    let cfg = BgsConfig::default();
    let run = |speed: f32| {
        let mut engine = DspEngine::default();
        let bullet = BulletEvent {
            closest_point: Vec3::new(2.0, 0.0, 0.0),
            travel_m: 80.0,
            speed_mps: speed,
        };
        engine.trigger_bullet(&cfg, &bullet, &Listener::default());
        let voices = engine.voice_count();
        (voices, energy(&render(&mut engine, 1.0)))
    };
    let (fast, fast_energy) = run(880.0);
    let (slow, slow_energy) = run(300.0);
    assert_eq!((fast, slow), (2, 1));
    assert!(slow_energy > 0.0 && fast_energy > slow_energy);
}

#[test]
fn ini_overrides_parse_and_clamp() {
    let mut cfg = BgsConfig::default();
    let rejected = cfg.apply_ini(
        "[Per weapon]\ntreble_rifle = 8 ; bright\nsuppressed_gas_pistol=1.5\nweapon_63701876 = pistol_B\n\
         volume = 99\nshot_pistol = 1.2\ncrack_treble = 3\nshot_weapon_362c337e = 2\nenabled = off\n\
         sound_pack = ../etc\nbogus = 1\nthump = nan\n",
    );
    assert_eq!(
        rejected,
        ["sound_pack = ../etc", "bogus = 1", "thump = nan"]
    );
    assert_eq!(cfg.value_for(Param::Treble, WeaponClass::Rifle, 0), 8.0);
    assert_eq!(
        cfg.value_for(Param::SuppressedGas, WeaponClass::Pistol, 0),
        1.5
    );
    assert_eq!(cfg.value_for(Param::Shot, WeaponClass::Pistol, PISTOL), 2.0);
    assert_eq!(cfg.value_for(Param::Shot, WeaponClass::Pistol, 0), 1.2);
    assert_eq!(cfg.get(Param::CrackTreble), 3.0);
    assert_eq!(cfg.get(Param::Volume), 3.0);
    assert!(!cfg.flag(Param::Enabled));
    assert_eq!(cfg.overrides.weapon_pack[&0x6370_1876], "pistol_B");
}

#[test]
fn weapon_table_is_complete() {
    let mut hashes: Vec<u32> = WEAPONS.iter().map(|w| w.weapon_hash).collect();
    hashes.sort_unstable();
    hashes.dedup();
    assert_eq!(hashes.len(), 53);
    for w in &WEAPONS {
        assert!(PACKS.contains(&w.pack_key));
        assert!(w.pack_key.starts_with(w.class.name()), "{}", w.display_name);
    }
    assert_eq!(weapons::resolve(PISTOL).display_name, "Girardi ES9");
    assert!(weapons::lookup(1).is_none());
    assert_eq!(weapons::resolve(1).pack_key, "pistol_A");
    assert_eq!(WeaponClass::parse("SMG"), Some(WeaponClass::Smg));
}

#[test]
fn limiter_survives_stress() {
    let Some(_) = require_sounds_dir() else {
        return;
    };
    let mut cfg = BgsConfig::default();
    for (key, value) in [
        ("volume", "2"),
        ("bass_db", "12"),
        ("shot", "3"),
        ("stereo_width", "2"),
        ("ear_ringing", "1"),
    ] {
        assert!(cfg.apply(key, value));
    }
    let env = solve(&room(1.0), 1);
    let mut engine = DspEngine::default();
    let pack = bank().pack("shotgun_A").unwrap();
    for _ in 0..16 {
        let shot = ShotEvent {
            mine: true,
            ..shot_at(Vec3::new(0.0, 1.0, 0.0))
        };
        engine.trigger_shot(pack, &cfg, &shot, &Listener::default(), &env);
    }
    assert!(engine.voice_count() <= MAX_VOICES);
    let out = render(&mut engine, 12.0);
    assert!(
        out.iter()
            .flatten()
            .all(|x| x.is_finite() && x.abs() <= 1.0)
    );
    assert!(energy(&out) > 0.0);
    assert!(!engine.is_active(), "engine must go idle");
}

#[test]
fn mute_signatures_are_pinned() {
    assert_eq!(
        (MUTE_HOOK_RVA, MUTE_META_RVA, AUDIO_METADATA_MGR_RVA),
        (0x04a7680, 0x04dd3550, 0x0764e3a8)
    );
    assert_eq!(MUTE_HOOK_PROLOGUE.len(), 17);
    assert_eq!(
        MUTE_HOOK_PROLOGUE[10..],
        [0x48, 0x81, 0xEC, 0xE0, 0x03, 0x00, 0x00]
    );
    assert_eq!(MUTE_META_SIGNATURE.len(), 16);
    assert_eq!(MUTE_META_SIGNATURE[13..], [0xE8, 0x2E, 0xFE]);
}

#[test]
fn mute_classification() {
    let gun = 0x0090_0000_0000_1234_u64;
    let on = Gates {
        enabled: true,
        npc: true,
        depth: 0,
    };
    let verdict = |r, g, c| classify(r, g, || c);
    assert_eq!(verdict(gun, on, Some(0xE391_E9E5)), Verdict::MutePlayer);
    assert_eq!(
        verdict(0x0090_0000_001D_D4AE, on, None),
        Verdict::MutePlayer
    );
    for category in [0x150B_2893, 0x4F48_5502, 0xA196_0D7D, 0xD19A_5391] {
        assert_eq!(verdict(gun, on, Some(category)), Verdict::MuteNpc);
        assert_eq!(
            verdict(gun, Gates { npc: false, ..on }, Some(category)),
            Verdict::Forward
        );
    }
    assert_eq!(verdict(gun, on, Some(0x1234_5678)), Verdict::Forward);
    assert_eq!(verdict(gun, on, None), Verdict::Forward);
    for (sound, gates) in [
        (0x9000_0000_001D_D4AE, on),
        (0x001D_D4AE, on),
        (
            gun,
            Gates {
                enabled: false,
                ..on
            },
        ),
        (gun, Gates { depth: 1, ..on }),
    ] {
        assert_eq!(
            classify(sound, gates, || panic!("no lookup")),
            Verdict::Forward
        );
    }
}

#[test]
fn shot_trigger_deduplicates() {
    let mut t = ShotTrigger::default();
    // Without the hook, a held trigger repeats on the cooldown.
    assert_eq!(t.update(0.0, true, 0), Some(TriggerSource::Rising));
    assert_eq!(t.update(0.05, true, 0), None);
    assert_eq!(t.update(0.12, true, 0), Some(TriggerSource::AutoHeld));
    // While the hook is reporting, the held flag alone never repeats.
    assert_eq!(t.update(0.14, true, 1), None);
    assert_eq!(t.update(0.4, true, 1), None);
    // Half a second without a pulse hands a held trigger back to the cooldown.
    assert_eq!(t.update(1.0, true, 1), Some(TriggerSource::AutoHeld));
    // A shot the flag never showed counts once, layers included.
    assert_eq!(t.update(1.1, false, 1), None);
    assert_eq!(t.update(1.5, false, 2), Some(TriggerSource::MissedPulse));
    assert_eq!(t.update(1.6, false, 3), None);
    t.reset(9);
    assert_eq!(t.update(2.0, false, 9), None);
}

#[test]
fn single_shot_never_bursts() {
    for held_frames in [1, 2] {
        let mut t = ShotTrigger::default();
        let mut shots = 0;
        for frame in 0..60 {
            // Layers at about +60, +110 and +160 ms.
            let muted = [4, 7, 10].iter().filter(|&&at| frame >= at).count() as u64;
            let now = f64::from(frame) / 60.0;
            shots += usize::from(t.update(now, frame < held_frames, muted).is_some());
        }
        assert_eq!(shots, 1);
    }
}

#[test]
fn full_auto_triggers_every_round() {
    let mut t = ShotTrigger::default();
    let mut sources = Vec::new();
    for ms in (0..800).step_by(16) {
        let muted = ms / 80 + 1;
        sources.extend(t.update(ms as f64 / 1_000.0, true, muted));
    }
    assert_eq!(sources.len(), 10);
    assert_eq!(sources[0], TriggerSource::Rising);
    assert!(sources[1..].iter().all(|&s| s == TriggerSource::AutoPulse));
}

#[test]
fn early_reflections_stay_quiet() {
    let Some(_) = require_sounds_dir() else {
        return;
    };
    let env = solve(&scene(64, &[(1, 20.0, 1e3, 0)]), 0);
    assert!(solve(&room(1.0), 0).mirrors.iter().all(|m| m.gain <= 1.0));
    assert!(!env.mirrors.is_empty());

    let mut cfg = BgsConfig::default();
    cfg.set(Param::Tail, 0.0);
    cfg.set(Param::GroundEcho, 0.0);
    cfg.set(Param::Reverb, 0.0);
    let shot = shot_at(Vec3::new(0.0, 1.0, 0.0));
    let mut bare = env.clone();
    bare.mirrors.clear();
    let direct = render_shot(&cfg, shot, &bare);
    let both = render_shot(&cfg, shot, &env);
    let peak = |frames: &mut dyn Iterator<Item = f32>| frames.fold(0.0f32, |m, x| m.max(x.abs()));
    let blast = peak(&mut direct.iter().flatten().copied());
    let echo = peak(
        &mut both
            .iter()
            .flatten()
            .zip(direct.iter().flatten())
            .map(|(a, b)| a - b),
    );
    assert!(echo > 0.0 && echo < 0.25 * blast, "{echo} vs {blast}");
}

#[test]
fn distant_echoes_survive_a_muted_tail() {
    let Some(_) = require_sounds_dir() else {
        return;
    };
    let render_with = |distant: &str| {
        let mut cfg = BgsConfig::default();
        assert!(cfg.apply("tail", "0.0") && cfg.apply("distant", distant));
        render_shot(&cfg, shot_at(Vec3::new(0.0, 5.0, 0.0)), &outdoor())
    };
    let (with, without) = (render_with("1.0"), render_with("0.0"));
    let echo: Vec<[f32; 2]> = with
        .iter()
        .zip(&without)
        .map(|(a, b)| [a[0] - b[0], a[1] - b[1]])
        .collect();
    assert!(energy(&echo) > 1e-4, "{}", energy(&echo));
}

fn window_rms(tail: &[[f32; 2]]) -> f64 {
    (energy(&tail[16_800..57_600]) / (40_800.0 * 2.0)).sqrt()
}

#[test]
fn levels_scale_shots_while_tails_are_rms_normalized() {
    let Some(_) = require_sounds_dir() else {
        return;
    };
    let root = scratch("tail-level");
    for entry in std::fs::read_dir(SOUNDS).unwrap().flatten() {
        if entry.path().is_file() {
            std::fs::copy(entry.path(), root.join(entry.file_name())).unwrap();
        }
    }
    std::fs::write(
        root.join("levels.txt"),
        "pistol_A_shot1 0.0\npistol_A_tail 0.0\n",
    )
    .unwrap();
    let assets = AssetBank::load(&root, "default").unwrap();
    let pistol = assets.pack("pistol_A").unwrap();
    assert!(pistol.shots[0].iter().all(|&x| x == 0.0));
    assert!(pistol.shots[1].iter().any(|&x| x != 0.0));
    for (key, scale) in [
        ("pistol_A", 0.75),
        ("revolver_A", 1.1),
        ("smg_B", 0.7),
        ("shotgun_C", 2.0),
        ("rifle_A", 1.0),
        ("sniper_B", 4.5),
        ("lmg_B", 1.2),
    ] {
        let rms = window_rms(&assets.pack(key).unwrap().tail);
        assert!((rms / (0.00095 * scale) - 1.0).abs() < 0.01, "{key} {rms}");
    }
    assert_eq!(
        assets.pack("sniper_A").unwrap().tail,
        assets.pack("sniper_B").unwrap().tail
    );

    // An all-zero tail stays silent instead of dividing by zero.
    let path = root.join("pistol_A_tail.wav");
    let mut wav = std::fs::read(&path).unwrap();
    let data = wav.windows(4).position(|w| w == b"data").unwrap() + 8;
    wav[data..].fill(0);
    std::fs::write(&path, wav).unwrap();
    let assets = AssetBank::load(&root, "default").unwrap();
    let tail = &assets.pack("pistol_A").unwrap().tail;
    assert!(!tail.is_empty() && tail.iter().flatten().all(|&x| x == 0.0));
    std::fs::remove_dir_all(root).unwrap();
}

fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("bgs-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn packs_enumerate_and_swap_live() {
    let Some(_) = require_sounds_dir() else {
        return;
    };
    let root = scratch("packs");
    for pack in ["default", "quiet"] {
        std::fs::create_dir(root.join(pack)).unwrap();
        for entry in std::fs::read_dir(SOUNDS).unwrap().flatten() {
            if entry.path().is_file() {
                std::fs::copy(entry.path(), root.join(pack).join(entry.file_name())).unwrap();
            }
        }
    }
    std::fs::create_dir(root.join("empty")).unwrap();
    let levels: String = PACKS
        .iter()
        .flat_map(|p| (1..=4).map(move |i| format!("{p}_shot{i} 0.0\n")))
        .collect();
    std::fs::write(root.join("quiet/levels.txt"), levels).unwrap();
    assert_eq!(
        crate::assets::list_packs(std::slice::from_ref(&root)),
        ["default", "quiet"]
    );

    let peak = |core: &Core| {
        let pack = core.assets.as_ref().unwrap().pack("pistol_A").unwrap();
        pack.shots[0].iter().fold(0.0_f32, |m, x| m.max(x.abs()))
    };
    let mut core = Core::default();
    core.load_pack(&root, "default").unwrap();
    assert!(peak(&core) > 0.0);
    core.load_pack(&root, "quiet").unwrap();
    assert_eq!(peak(&core), 0.0);
    assert!(core.load_pack(&root, "empty").is_err());
    assert_eq!(peak(&core), 0.0);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn overrides_template_and_menu_precedence() {
    let dir = scratch("ini");
    settings::ensure_overrides(&dir).unwrap();
    let path = dir.join("overrides.ini");
    assert!(
        BgsConfig::default()
            .apply_ini(&std::fs::read_to_string(&path).unwrap())
            .is_empty()
    );
    std::fs::write(&path, "shot_weapon_362C337E = 2").unwrap();
    settings::ensure_overrides(&dir).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    let values = Values {
        params: vec![(Param::Volume, 1.5)],
        pistol_level: 0.5,
        pack: "x".into(),
    };
    let (config, rejected) = settings::build_config(&values, &[text]);
    assert!(rejected.is_empty());
    assert_eq!(config.get(Param::Volume), 1.5);
    assert_eq!(
        config.value_for(Param::Shot, WeaponClass::Pistol, PISTOL),
        2.0
    );
    assert_eq!(config.value_for(Param::Shot, WeaponClass::Pistol, 1), 0.5);
    assert_eq!(config.sound_pack, "x");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn feeder_stays_near_the_target_latency() {
    let Some(_) = require_sounds_dir() else {
        return;
    };
    let mut engine = DspEngine::default();
    let queued = std::cell::Cell::new(0);
    let write = |block: &[f32]| {
        queued.set(queued.get() + block.len() / 2);
        block.len()
    };
    let mut residual = crate::feeder::Residual::default();
    crate::feeder::fill(&mut engine, &mut residual, || queued.get(), write);
    assert_eq!(queued.get(), 0, "idle engine writes nothing");
    let pack = bank().pack("pistol_A").unwrap();
    let shot = shot_at(Vec3::default());
    engine.trigger_shot(
        pack,
        &BgsConfig::default(),
        &shot,
        &Listener::default(),
        &outdoor(),
    );
    crate::feeder::fill(&mut engine, &mut residual, || queued.get(), write);
    assert_eq!(queued.get(), 1_280);
}

#[test]
fn feeder_delivers_commands_without_blocking_the_sender() {
    let Some(_) = require_sounds_dir() else {
        return;
    };
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, mpsc};
    use std::time::{Duration, Instant};

    use crate::feeder::{AudioCmd, Feeder, QUEUE_DEPTH, TARGET_FRAMES};

    fn wait(what: &str, done: impl Fn() -> bool) {
        let start = Instant::now();
        while !done() {
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "timed out: {what}"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    // The fake stream starts full, so voices stay put; `stall` wedges the audio thread.
    let full = Arc::new(AtomicBool::new(true));
    let stall = Arc::new(AtomicBool::new(false));
    let flushes = Arc::new(AtomicUsize::new(0));
    let (blocks_tx, blocks) = mpsc::channel::<f32>();
    let (stalled_tx, stalled) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    let (is_full, is_stalling, flushed) = (full.clone(), stall.clone(), flushes.clone());
    let mut feeder = Feeder::start(
        7,
        DspEngine::default(),
        move || {
            if is_stalling.swap(false, Ordering::SeqCst) {
                stalled_tx.send(()).unwrap();
                let _ = released.recv();
            }
            if is_full.load(Ordering::SeqCst) {
                TARGET_FRAMES
            } else {
                0
            }
        },
        move |block| {
            let _ = blocks_tx.send(block.iter().fold(0.0, |peak, x| x.abs().max(peak)));
            block.len()
        },
        move || {
            flushed.fetch_add(1, Ordering::SeqCst);
        },
    )
    .unwrap();
    assert_eq!(feeder.voice_count(), 0);

    let shot = || AudioCmd::Shot {
        pack: bank().pack("pistol_A").unwrap().clone(),
        config: BgsConfig::default(),
        shot: shot_at(Vec3::default()),
        listener: Listener::default(),
        env: outdoor(),
    };
    assert!(feeder.send(shot()));
    wait("shot", || feeder.voice_count() > 0);
    let after_shot = feeder.voice_count();
    let bullet = BulletEvent {
        closest_point: Vec3::new(2.0, 0.0, 0.0),
        travel_m: 50.0,
        speed_mps: 800.0,
    };
    assert!(feeder.send(AudioCmd::Bullet {
        config: BgsConfig::default(),
        bullet,
        listener: Listener::default(),
    }));
    wait("bullet", || feeder.voice_count() > after_shot);
    assert!(feeder.send(AudioCmd::Reset));
    wait("reset", || {
        feeder.voice_count() == 0 && flushes.load(Ordering::SeqCst) == 1
    });

    // A muted master must reach the mixer before the next render.
    let mut muted = BgsConfig::default();
    muted.set(Param::Volume, 0.0);
    stall.store(true, Ordering::SeqCst);
    stalled.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(feeder.send(shot()));
    assert!(feeder.send(AudioCmd::SetMaster { config: muted }));
    full.store(false, Ordering::SeqCst);
    release.send(()).unwrap();
    assert_eq!(blocks.recv_timeout(Duration::from_secs(10)).unwrap(), 0.0);

    // With the audio thread wedged, a full queue rejects instead of blocking.
    full.store(true, Ordering::SeqCst);
    stall.store(true, Ordering::SeqCst);
    stalled.recv_timeout(Duration::from_secs(10)).unwrap();
    for _ in 0..QUEUE_DEPTH {
        assert!(feeder.send(AudioCmd::Reset));
    }
    assert!(!feeder.send(AudioCmd::Reset));
    assert!(!feeder.send(shot()));
    release.send(()).unwrap();
    feeder.stop();
}

/// Sparse fake title memory; reads outside a mapped region fail.
#[derive(Default)]
struct Fake(Vec<(usize, Vec<u8>)>);

impl Guarded for Fake {
    fn bytes(&self, addr: usize, out: &mut [u8]) -> bool {
        self.0.iter().any(|(at, data)| {
            let found = addr
                .checked_sub(*at)
                .and_then(|o| data.get(o..o + out.len()));
            found.map(|f| out.copy_from_slice(f)).is_some()
        })
    }
}

fn pool_header(capacity: u32, count: u32, stride: u32) -> [u8; 56] {
    let mut raw = [0; 56];
    raw[0x00..0x08].copy_from_slice(&0x3000_u64.to_le_bytes());
    raw[0x08..0x0c].copy_from_slice(&stride.to_le_bytes());
    raw[0x0c..0x10].copy_from_slice(&capacity.to_le_bytes());
    raw[0x10..0x14].copy_from_slice(&count.to_le_bytes());
    raw[0x28..0x30].copy_from_slice(&0x2000_u64.to_le_bytes());
    raw[0x30..0x34].copy_from_slice(&0x6_u32.to_le_bytes());
    raw
}

#[test]
fn world_signatures_are_pinned() {
    assert_eq!(
        (PEDS_SIG1_RVA, PEDS_SIG2_RVA, PED_POOL_RVA),
        (0x04e4bc50, 0x002a6520, 0x0abb6918)
    );
    assert_eq!(
        (BULLETS_SIG1_RVA, BULLETS_SIG2_RVA),
        (0x0253d017, 0x0253cd0a)
    );
    assert_eq!(
        (BULLET_COUNT_RVA, BULLET_ARRAY_RVA),
        (0x095874f8, 0x095871d8)
    );
    assert_eq!(PEDS_SIG1[20..], [0xc1, 0xc1, 0xf9, 0x1f]);
    assert_eq!(PEDS_SIG2[34..], [0x01, 0x75, 0x1e]);
    assert_eq!(BULLETS_SIG1[42..], [0x8d, 0x7c, 0x24, 0x20]);
    assert_eq!(BULLETS_SIG2[96..], [0xc5, 0xd8, 0x5c, 0xe5]);
    // The RIP-relative loads must point at the globals used here.
    let target = |rva: usize, sig: &[u8], disp: usize| {
        let d = u32::from_le_bytes(std::array::from_fn(|i| sig[disp + i]));
        rva + disp + 4 + d as usize
    };
    assert_eq!(target(BULLETS_SIG1_RVA, &BULLETS_SIG1, 3), BULLET_COUNT_RVA);
    assert_eq!(
        target(BULLETS_SIG1_RVA, &BULLETS_SIG1, 37),
        BULLET_ARRAY_RVA
    );
}

#[test]
fn ped_pool_is_validated_and_masked() {
    let pool = PedPoolHeader::parse(&pool_header(4, 3, 0x40)).unwrap();
    assert!(pool.is_active(0x6) && pool.is_active(0xF));
    assert!(!pool.is_active(0x2) && !pool.is_active(0));
    for (capacity, count, stride) in [
        (0, 0, 0x40),
        (0x10001, 0, 0x40),
        (4, 5, 0x40),
        (4, 1, 0x3F),
        (4, 1, 0x4001),
    ] {
        assert_eq!(
            PedPoolHeader::parse(&pool_header(capacity, count, stride)),
            None
        );
    }
    assert_eq!(PedPoolHeader::parse(&[0; 56]), None);

    let base = 0x1000_0000;
    let flags: Vec<u8> = [6_u32, 2, 7, 6]
        .iter()
        .flat_map(|f| f.to_le_bytes())
        .collect();
    let mut peds = vec![0; 0x100];
    // Slot 2 is active but not a ped; slot 1 is a ped but inactive.
    for (slot, kind) in [3, 3, 4, 3].into_iter().enumerate() {
        peds[slot * 0x40 + 0x30] = kind;
    }
    let memory = Fake(vec![
        (base + PED_POOL_RVA, 0x1000_u64.to_le_bytes().to_vec()),
        (0x1000, pool_header(4, 3, 0x40).to_vec()),
        (0x2000, flags),
        (0x3000, peds),
    ]);
    assert_eq!(active_peds(&memory, base), [0x3000, 0x30C0]);
    assert!(active_peds(&Fake::default(), base).is_empty());

    assert!(valid_handle([1, 2]));
    for bad in [[0, 1], [1, 0], [0xFFFF_FFFF, 1], [1, 0xFFFF_FFFF_0000_0001]] {
        assert!(!valid_handle(bad));
    }
}

#[test]
fn npc_shots_deduplicate() {
    let (npc, player) = ([1, 1], [9, 9]);
    let run = |ped, frames: u32, held: &dyn Fn(u32) -> bool| {
        let mut t = NpcShotTracker::default();
        (0..frames)
            .filter(|&f| t.update(ped, player, held(f), f64::from(f) / 60.0))
            .count()
    };
    assert_eq!(run(npc, 60, &|f| f < 2), 1);
    // A flickering flag inside the cooldown is one round.
    assert_eq!(run(npc, 60, &|f| f == 0 || f == 2), 1);
    // Pulsed full-auto at 10 Hz, then a held flag at the repeat rate.
    assert_eq!(run(npc, 60, &|f| f % 6 == 0), 10);
    assert_eq!(run(npc, 60, &|_| true), 9);
    assert_eq!(run(player, 60, &|_| true), 0);

    let mut t = NpcShotTracker::default();
    assert!(t.update(npc, player, true, 0.0));
    t.prune(0.5);
    assert_eq!(t.len(), 1);
    t.prune(2.0);
    assert!(t.is_empty());
}

fn bullet(ptr: usize, prev: [f32; 3], cur: [f32; 3]) -> Bullet {
    let v = |[x, y, z]: [f32; 3]| Vec3::new(x, y, z);
    Bullet {
        ptr,
        prev: v(prev),
        cur: v(cur),
    }
}

#[test]
fn flyby_closest_approach_and_rejection() {
    let far = Ear {
        player: Vec3::new(0.0, -50.0, 0.0),
        ..Ear::default()
    };
    let pass = bullet(1, [2.0, -8.0, 0.0], [2.0, 8.0, 0.0]);
    let (closest, miss, length) = closest_approach(&pass, &far).unwrap();
    assert_eq!((closest.x, closest.y, miss, length), (2.0, 0.0, 2.0, 16.0));
    for rejected in [
        bullet(1, [2.0, 1.0, 0.0], [2.0, 8.0, 0.0]),
        bullet(1, [2.0, -8.0, 0.0], [2.0, -1.0, 0.0]),
        bullet(1, [0.1, -8.0, 0.0], [0.1, 8.0, 0.0]),
        bullet(1, [26.0, -8.0, 0.0], [26.0, 8.0, 0.0]),
        bullet(1, [2.0, 0.0, 0.0], [2.0, 0.0, 0.0]),
        bullet(1, [f32::NAN, -8.0, 0.0], [2.0, 8.0, 0.0]),
    ] {
        assert!(closest_approach(&rejected, &far).is_none(), "{rejected:?}");
    }
    let muzzle = Ear {
        player: Vec3::new(2.0, -9.0, 0.0),
        ..Ear::default()
    };
    assert!(closest_approach(&pass, &muzzle).is_none());
    let into = bullet(1, [2.0, -8.0, 0.0], [2.0, 0.5, 0.0]);
    let hit = Ear {
        player: Vec3::new(2.0, 1.0, 0.0),
        player_shooting: true,
        ..Ear::default()
    };
    assert!(closest_approach(&into, &hit).is_none());
    assert!(
        closest_approach(
            &into,
            &Ear {
                player_shooting: false,
                ..hit
            }
        )
        .is_some()
    );
}

#[test]
fn flyby_speed_and_dedup() {
    let ear = Ear {
        player: Vec3::new(0.0, -50.0, 0.0),
        ..Ear::default()
    };
    let fast = bullet(1, [2.0, -8.0, 0.0], [2.0, 8.0, 0.0]);
    let slow = bullet(2, [2.0, -1.0, 0.0], [2.0, 1.0, 0.0]);
    let mut t = FlybyTracker::default();
    let out = t.update(&[fast, slow], &ear, 1.0 / 60.0, 0.0, 343.0);
    assert_eq!(out.len(), 2);
    assert!(out[0].supersonic && out[0].event.speed_mps > 343.0);
    assert!(!out[1].supersonic && out[1].event.speed_mps <= 343.0);
    assert!(
        t.update(&[fast, slow], &ear, 1.0 / 60.0, 0.15, 343.0)
            .is_empty()
    );
    assert_eq!(t.update(&[fast], &ear, 1.0 / 60.0, 0.25, 343.0).len(), 1);
}

#[test]
fn flyby_respects_sound_speed_and_recycled_pointers() {
    let ear = Ear {
        player: Vec3::new(0.0, -50.0, 0.0),
        ..Ear::default()
    };
    // 5 m in one 30 FPS frame is 150 m/s.
    let round = bullet(1, [2.0, -2.5, 0.0], [2.0, 2.5, 0.0]);
    let heard = |speed_of_sound| {
        FlybyTracker::default().update(&[round], &ear, 1.0 / 30.0, 0.0, speed_of_sound)[0]
    };
    let slow = heard(343.0);
    assert!(!slow.supersonic && slow.event.speed_mps <= 343.0);
    let fast = heard(100.0);
    assert!(fast.supersonic && fast.event.speed_mps > 100.0);

    let mut t = FlybyTracker::default();
    assert_eq!(t.update(&[round], &ear, 1.0 / 30.0, 0.0, 343.0).len(), 1);
    let near = bullet(1, [2.0, -12.0, 0.0], [2.0, 2.5, 0.0]);
    assert!(t.update(&[near], &ear, 1.0 / 30.0, 0.05, 343.0).is_empty());
    let recycled = bullet(1, [2.0, -20.0, 0.0], [2.0, 2.5, 0.0]);
    assert_eq!(t.update(&[recycled], &ear, 1.0 / 30.0, 0.1, 343.0).len(), 1);
}

#[test]
fn ped_scan_stops_at_the_live_count() {
    let base = 0x1000_0000;
    let flags: Vec<u8> = [6_u32; 8].iter().flat_map(|f| f.to_le_bytes()).collect();
    let mut peds = vec![0; 0x200];
    (0..8).for_each(|slot| peds[slot * 0x40 + 0x30] = 3);
    let memory = Fake(vec![
        (base + PED_POOL_RVA, 0x1000_u64.to_le_bytes().to_vec()),
        (0x1000, pool_header(8, 2, 0x40).to_vec()),
        (0x2000, flags),
        (0x3000, peds),
    ]);
    // Every slot looks live, but only the counted two are scanned.
    assert_eq!(active_peds(&memory, base), [0x3000, 0x3040]);
}

#[test]
fn feeder_keeps_what_the_stream_refused() {
    let Some(_) = require_sounds_dir() else {
        return;
    };
    use std::cell::RefCell;

    use crate::feeder::{Residual, TARGET_FRAMES, fill};

    let start = || {
        let mut engine = DspEngine::default();
        let pack = bank().pack("pistol_A").unwrap();
        let shot = shot_at(Vec3::default());
        engine.trigger_shot(
            pack,
            &BgsConfig::default(),
            &shot,
            &Listener::default(),
            &outdoor(),
        );
        engine
    };
    let mut expected = vec![0.0; 4 * 512];
    let mut reference = start();
    expected.chunks_mut(512).for_each(|c| reference.render(c));

    let (mut engine, mut residual) = (start(), Residual::default());
    let taken = RefCell::new(Vec::new());
    // Nothing, part of a chunk, an odd count, then everything.
    for accept in [0, 100, 0, 301, 1, usize::MAX] {
        fill(
            &mut engine,
            &mut residual,
            || taken.borrow().len() / 2,
            |block| {
                let n = block.len().min(accept);
                // The host takes whole frames only.
                taken.borrow_mut().extend_from_slice(&block[..n & !1]);
                n
            },
        );
    }
    let taken = taken.into_inner();
    assert!(residual.is_empty() && taken.len() >= TARGET_FRAMES);
    assert!(taken.len() >= expected.len());
    assert_eq!(taken[..expected.len()], expected[..]);
}

#[test]
fn camera_rotation_may_be_all_zeros() {
    use crate::natives::{unpack_nonzero_vec, unpack_vec};

    let north = unpack_vec([0, 0]).unwrap();
    assert_eq!((north.x, north.y, north.z), (0.0, 0.0, 0.0));
    assert!(unpack_nonzero_vec([0, 0]).is_none());
}

#[test]
fn blasts_survive_voice_stealing() {
    let Some(_) = require_sounds_dir() else {
        return;
    };
    let cfg = BgsConfig::default();
    let pack = bank().pack("pistol_A").unwrap();
    // The only audible voice: a blast without tail or ground bounce.
    let mut blast = cfg.clone();
    blast.set(Param::Tail, 0.0);
    blast.set(Param::GroundEcho, 0.0);
    // Near-silent filler that still takes blast, bounce and tail slots.
    let mut filler = cfg.clone();
    // The pistol class override outranks the global level.
    assert!(filler.apply("shot_pistol", "0") && filler.apply("thump_pistol", "0"));
    filler.set(Param::Tail, 0.001);
    let near = shot_at(Vec3::new(0.0, 5.0, 0.0));
    let listener = Listener::default();
    let mut engine = DspEngine::default();
    let mut reference = DspEngine::default();
    engine.trigger_shot(pack, &blast, &near, &listener, &outdoor());
    reference.trigger_shot(pack, &blast, &near, &listener, &outdoor());
    // Echoes and tails outlast the first blast, so it was the old eviction choice.
    for _ in 0..MAX_VOICES * 2 / 3 {
        engine.trigger_shot(pack, &filler, &near, &listener, &outdoor());
    }
    assert_eq!(engine.voice_count(), MAX_VOICES);
    let expected = energy(&render(&mut reference, 0.08));
    let kept = energy(&render(&mut engine, 0.08));
    assert!(
        expected > 0.0 && kept > 0.9 * expected,
        "first blast was stolen: {kept} vs {expected}"
    );
}

#[test]
fn zeroed_echo_and_tail_take_no_voices() {
    let Some(_) = require_sounds_dir() else {
        return;
    };
    let env = solve(&room(5.0), 0);
    let mut cfg = BgsConfig::default();
    for param in [Param::Echo, Param::Tail, Param::Distant, Param::GroundEcho] {
        cfg.set(param, 0.0);
    }
    let mut engine = DspEngine::default();
    let pack = bank().pack("pistol_A").unwrap();
    let far = shot_at(Vec3::new(0.0, 150.0, 0.0));
    engine.trigger_shot(pack, &cfg, &far, &Listener::default(), &env);
    assert_eq!(engine.voice_count(), 1);
}

#[test]
fn hostile_numbers_are_harmless() {
    let mut filter = OnePole::new(1_000.0);
    let before = filter.low(1.0);
    for bad in [f32::NAN, f32::INFINITY] {
        assert_eq!(filter.low(bad), before);
    }
    assert!(filter.low(1.0).is_finite());

    let cfg = BgsConfig::default();
    let mut engine = DspEngine::default();
    render(&mut engine, 0.1);
    let point = Vec3::new(2.0, 0.0, 0.0);
    let listener = Listener::default();
    for speed_mps in [f32::INFINITY, f32::NAN] {
        let bullet = BulletEvent {
            closest_point: point,
            travel_m: 10.0,
            speed_mps,
        };
        engine.trigger_bullet(&cfg, &bullet, &listener);
    }
    assert_eq!(engine.voice_count(), 0);
    let bullet = BulletEvent {
        closest_point: point,
        travel_m: f32::MAX,
        speed_mps: 300.0,
    };
    engine.trigger_bullet(&cfg, &bullet, &listener);
    render(&mut engine, 11.0);
    assert!(!engine.is_active(), "arrival is capped at 10 s");
}

#[test]
fn reverb_hears_input_late_in_a_long_block() {
    let Some(_) = require_sounds_dir() else {
        return;
    };
    let env = solve(&room(5.0), 7);
    let mut cfg = BgsConfig::default();
    cfg.set(Param::Tail, 0.0);
    let pack = bank().pack("pistol_A").unwrap();
    // The blast arrives 1 s into a single 6 s block and must still ring out afterwards.
    let far = shot_at(Vec3::new(0.0, 343.0, 0.0));
    let run = |block: usize| {
        let mut engine = DspEngine::default();
        engine.trigger_shot(pack, &cfg, &far, &Listener::default(), &env);
        let mut out = vec![0.0; 6 * 96_000];
        out.chunks_mut(block).for_each(|c| engine.render(c));
        assert!(!engine.is_active());
        out
    };
    let (whole, small) = (run(6 * 96_000), run(512));
    assert_eq!(whole, small);
    assert!(whole[2 * 72_000..2 * 96_000].iter().any(|x| x.abs() > 1e-6));
}

#[test]
fn exhausted_ray_budget_skips_the_probe() {
    let Some(_) = require_sounds_dir() else {
        return;
    };
    let mut core = Core {
        assets: AssetBank::load(Path::new(SOUNDS), "default").ok(),
        ..Core::default()
    };
    let mut probe = Counting(0);
    let listener = Listener::default();
    let mut budget = MAX_SYNC_MISSES_PER_TICK;
    for x in [0.0, 30.0, 60.0, 90.0] {
        let shot = shot_at(Vec3::new(x, 1.0, 0.0));
        assert!(
            core.on_shot_budgeted(&shot, &listener, 0, 0.0, &mut probe, &mut budget)
                .is_some()
        );
    }
    assert_eq!((probe.0, budget, core.cache.misses), (1, 1, 1));
}

#[test]
fn ini_cannot_defeat_the_toggle() {
    let values = Values {
        params: vec![(Param::Enabled, 0.0)],
        pistol_level: f32::NAN,
        pack: "default".into(),
    };
    let ini = ["enabled = 1\nshot_pistol = 1.5".to_owned()];
    let (config, rejected) = settings::build_config(&values, &ini);
    assert!(rejected.is_empty() && !config.flag(Param::Enabled));
    assert_eq!(config.value_for(Param::Shot, WeaponClass::Pistol, 0), 1.5);
}

#[test]
fn hostile_packs_are_rejected() {
    for name in ["../escape", "", "a/b"] {
        let error = AssetBank::load(Path::new(SOUNDS), name).err().unwrap();
        assert!(error.contains("invalid pack name"), "{error}");
    }
    let wav = |channels: u16, data: &[u8]| {
        let mut out = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0".to_vec();
        out.extend(channels.to_le_bytes());
        out.extend(48_000_u32.to_le_bytes());
        out.extend([0; 6]);
        out.extend(16_u16.to_le_bytes());
        out.extend(b"data");
        out.extend((data.len() as u32).to_le_bytes());
        out.extend(data);
        crate::assets::parse_wav(&out)
    };
    assert!(wav(2, &[0; 8]).is_ok());
    assert!(wav(2, &[0; 6]).is_err());
    assert!(wav(1, &[0; 3]).is_err());
}

#[test]
fn bullet_array_is_read_defensively() {
    let base = 0x1000_0000;
    let mut batch = vec![0; 0x200];
    batch[0x170..0x178].copy_from_slice(&0x5000_u64.to_le_bytes());
    batch[0x1f0..0x1f4].copy_from_slice(&2_u32.to_le_bytes());
    let floats = [1.0_f32, 2.0, 3.0, 0.0, 4.0, 5.0, 6.0, 0.0];
    let memory = |count: u32| {
        Fake(vec![
            (base + BULLET_COUNT_RVA, count.to_le_bytes().to_vec()),
            (
                base + BULLET_ARRAY_RVA,
                [0_u64, 0x4000]
                    .iter()
                    .flat_map(|p| p.to_le_bytes())
                    .collect(),
            ),
            (0x4000, batch.clone()),
            (
                0x5000,
                floats.iter().flat_map(|f| f.to_le_bytes()).collect(),
            ),
        ])
    };
    let found = read_bullets(&memory(2), base);
    assert_eq!(found.len(), 1);
    assert_eq!(
        (found[0].ptr, found[0].cur.x, found[0].prev.z),
        (0x5000, 1.0, 6.0)
    );
    assert!(read_bullets(&memory(101), base).is_empty());
    batch[0x1f0] = 17;
    let memory = Fake(vec![
        (base + BULLET_COUNT_RVA, 1_u32.to_le_bytes().to_vec()),
        (base + BULLET_ARRAY_RVA, 0x4000_u64.to_le_bytes().to_vec()),
        (0x4000, batch),
    ]);
    assert!(read_bullets(&memory, base).is_empty());
}

#[test]
fn outdoor_shot_has_audible_tail_and_echo() {
    let Some(_) = require_sounds_dir() else {
        return;
    };
    let shot = ShotEvent {
        mine: true,
        ..shot_at(Vec3::new(0.0, 2.0, 0.0))
    };
    let out = render_shot(&BgsConfig::default(), shot, &outdoor());
    let rms = |from_ms: usize, to_ms: usize| {
        let window = &out[from_ms * 48..to_ms * 48];
        (energy(window) / (2 * window.len()) as f64).sqrt()
    };
    let (blast, after) = (rms(0, 90), rms(120, 1000));
    assert!(after >= 0.025 * blast, "tail {after} vs blast {blast}");
}

/// A rifle (no class overrides) with every shaping stage off.
fn flat_shape(extra: &[(Param, f32)]) -> Vec<f32> {
    let mut cfg = BgsConfig::default();
    for param in [Param::Thump, Param::Punch, Param::Treble, Param::Snap] {
        cfg.set(param, 0.0);
    }
    cfg.set(Param::Shot, 1.0);
    for &(param, value) in extra {
        cfg.set(param, value);
    }
    let clip = &bank().pack("rifle_A").unwrap().shots[0];
    DspEngine::default().shape(clip, &cfg, WeaponClass::Rifle, &ShotEvent::default())
}

fn rms(x: &[f32]) -> f32 {
    (x.iter().map(|x| x * x).sum::<f32>() / x.len() as f32).sqrt()
}

fn below(x: &[f32], cutoff_hz: f32) -> f32 {
    let (mut a, mut b) = (OnePole::new(cutoff_hz), OnePole::new(cutoff_hz));
    x.iter().map(|&x| b.low(a.low(x)).powi(2)).sum()
}

#[test]
fn body_envelope_lifts_the_shot() {
    let Some(_) = require_sounds_dir() else {
        return;
    };
    let clip = &bank().pack("rifle_A").unwrap().shots[0];
    let shaped = flat_shape(&[]);
    let lift = rms(&shaped[480..3_840]) / rms(&clip[480..3_840]);
    assert!(lift > 1.7, "{lift}");
}

#[test]
fn punch_thickens_and_thump_adds_bass() {
    let Some(_) = require_sounds_dir() else {
        return;
    };
    let density = |x: &[f32]| rms(x) / x.iter().fold(0.0_f32, |m, x| m.max(x.abs()));
    let (dry, punched) = (flat_shape(&[]), flat_shape(&[(Param::Punch, 0.5)]));
    assert!(rms(&punched) > 1.3 * rms(&dry) && density(&punched) > density(&dry));
    let thumped = flat_shape(&[(Param::Thump, 1.0)]);
    assert!(thumped.len() >= 16_800);
    let (with, without) = (below(&thumped, 150.0), below(&dry, 150.0));
    assert!(with > 2.0 * without);
}

#[test]
fn bass_shelf_is_second_order_at_200_hz() {
    let gain = |hz: f32| {
        let mut shelf = LowShelf::new(-5.0);
        let x: Vec<f32> = (0..48_000)
            .map(|i| (std::f32::consts::TAU * hz * i as f32 / 48_000.0).sin())
            .collect();
        let y: Vec<f32> = x.iter().map(|&x| shelf.process(x)).collect();
        20.0 * (rms(&y[24_000..]) / rms(&x[24_000..])).ln() * std::f32::consts::LOG10_E
    };
    assert!(gain(80.0) < -4.0, "{}", gain(80.0));
    assert!(gain(4_000.0).abs() < 0.1, "{}", gain(4_000.0));
    let mut shelf = LowShelf::new(-5.0);
    assert!(shelf.process(f32::NAN).is_finite() && shelf.process(0.5).is_finite());
}

#[test]
fn soft_clip_is_linear_then_bounded() {
    for frame in [[0.0, 0.0], [0.7, -0.3], [-0.69, 0.5]] {
        assert_eq!(soft_clip(frame), frame);
    }
    let [l, r] = soft_clip([50.0, -25.0]);
    assert!(l <= 1.0 && l > 0.9 && (l + 2.0 * r).abs() < 1e-6);
    assert_eq!(soft_clip([f32::NAN, f32::INFINITY]), [0.0, 0.0]);
}

#[test]
fn close_shots_are_loud_and_distance_still_counts() {
    let Some(_) = require_sounds_dir() else {
        return;
    };
    // The faithful profile attenuates after its first clipper, so these bounds are Enhanced's.
    let mut cfg = BgsConfig::default();
    cfg.set(Param::AcousticProfile, 1.0);
    let rifle = WEAPONS
        .iter()
        .find(|w| w.pack_key == "rifle_A")
        .unwrap()
        .weapon_hash;
    for (key, weapon_hash) in [("pistol_A", PISTOL), ("rifle_A", rifle)] {
        let renders = [2.0, 50.0, 200.0].map(|d| {
            let mut engine = DspEngine::default();
            let shot = ShotEvent {
                weapon_hash,
                mine: true,
                ..shot_at(Vec3::new(0.0, d, 0.0))
            };
            let pack = bank().pack(key).unwrap();
            engine.trigger_shot(pack, &cfg, &shot, &Listener::default(), &outdoor());
            render(&mut engine, 4.0)
        });
        let peaks = renders
            .each_ref()
            .map(|r| r.iter().flatten().fold(0.0_f32, |m, x| m.max(x.abs())));
        let levels = renders
            .each_ref()
            .map(|r| 10.0 * energy(r).ln() * std::f64::consts::LOG10_E);
        let tail = [(0.3, 0.8), (0.8, 1.6), (1.6, 2.4)].map(|(from, to): (f32, f32)| {
            let range = (from * 48_000.0) as usize..(to * 48_000.0) as usize;
            energy(&renders[0][range.clone()]) / range.len() as f64
        });
        println!("{key}: peaks {peaks:?} dB {levels:?} tail {tail:?}");
        // Volume precedes the clipper; a 2 m transient still reaches into the knee (about 0.994).
        assert!((0.40..1.0).contains(&peaks[0]), "{key} {peaks:?}");
        assert!(
            levels[0] > levels[1] + 3.0 && levels[1] > levels[2] + 3.0,
            "{key} {levels:?}"
        );
        assert!(
            tail[0] > tail[1] && tail[1] > tail[2] && tail[0] > 1e-6,
            "{key} {tail:?}"
        );
    }
}

#[test]
fn fibonacci_sphere_is_uniform_and_unit() {
    for n in [MIN_RAYS, 64, MAX_RAYS] {
        let dirs: Vec<Vec3> = (0..n).map(|i| fibonacci_dir(i, n)).collect();
        assert!(dirs.iter().all(|d| (d.length() - 1.0).abs() < 1e-5));
        let mean = dirs
            .iter()
            .fold(Vec3::default(), |a, &d| a + d)
            .scale(1.0 / n as f32);
        assert!(mean.length() < 0.08, "{n}: {mean:?}");
        for octant in 0..8 {
            let count = dirs
                .iter()
                .filter(|d| {
                    [d.x, d.y, d.z]
                        .iter()
                        .enumerate()
                        .all(|(a, &v)| (v > 0.0) == (octant >> a & 1 == 1))
                })
                .count();
            assert!(
                count.abs_diff(n as usize / 8) <= 3,
                "{n} octant {octant}: {count}"
            );
        }
    }
}

#[test]
fn materials_and_air_bands() {
    assert_eq!(MATERIALS[0], [0.04, 0.05, 0.07, 0.11, 0.35]);
    assert_eq!(MATERIALS[7], [0.15, 0.35, 0.55, 0.70, 0.85]);
    assert_eq!(AIR_COEFF, [-0.0001, -0.0006, -0.003, -0.014]);
    assert_eq!(joaat("adder"), 0xB779_A091);
    // Band damping shows in the histogram: highs die first.
    let bands = solve(&room(5.0), 0)
        .decay_bins
        .iter()
        .fold([0.0; 4], |a: [f32; 4], b| {
            std::array::from_fn(|i| a[i] + b[i])
        });
    assert!(bands.windows(2).all(|w| w[0] > w[1]), "{bands:?}");
}

#[test]
fn outdoor_room_and_alley_differ() {
    let (open, small, narrow) = (
        solve(&street(), 0),
        solve(&room(4.0), 0),
        solve(&alley(), 0),
    );
    assert_eq!(small.openness, 0.0);
    assert!(
        narrow.openness > 0.05 && narrow.openness < open.openness,
        "{}",
        narrow.openness
    );
    assert!((0.4..=0.65).contains(&open.openness), "{}", open.openness);
    assert!(small.indoor && !open.indoor && !narrow.indoor);
    assert_eq!(small.horizon, [0.0; 4]);
    assert!(open.horizon[0] > narrow.horizon[0] && narrow.horizon[0] > 0.0);
    assert!(open.mirrors.is_empty());
    assert_eq!(narrow.mirrors.len(), 2, "one mirror per facade");
    assert_eq!(small.mirrors.len(), 4);
    assert!(
        narrow
            .mirrors
            .iter()
            .all(|m| m.material == 1 && m.bounce == 1 && m.dist_m >= 6.0)
    );
    for env in [&open, &narrow] {
        assert!((env.ground_hit_m.unwrap() - 1.5).abs() < 1e-3);
    }
    assert!(
        small.rt60_s > narrow.rt60_s && narrow.rt60_s > open.rt60_s,
        "{} {} {}",
        small.rt60_s,
        narrow.rt60_s,
        open.rt60_s
    );
    assert!((0.08..=4.0).contains(&small.rt60_s) && small.rt60_s > 1.0);
    assert_eq!(small.decay_bins.len(), DECAY_BINS);
    let nothing = outdoor();
    assert_eq!(
        (nothing.openness, nothing.rt60_s, nothing.mirrors.len()),
        (1.0, 0.08, 0)
    );
}

#[test]
fn player_shots_probe_once_per_cell_and_ttl() {
    let Some(_) = require_sounds_dir() else {
        return;
    };
    let mut core = Core {
        assets: AssetBank::load(Path::new(SOUNDS), "default").ok(),
        ..Core::default()
    };
    let mut probe = Counting(0);
    let shot = ShotEvent {
        mine: true,
        ..shot_at(Vec3::new(0.5, 0.5, 0.5))
    };
    let mut budget = MAX_SYNC_MISSES_PER_TICK;
    for now in [0.0, 0.5, 1.0, 2.0] {
        core.on_shot_budgeted(&shot, &Listener::default(), 0, now, &mut probe, &mut budget);
    }
    assert_eq!((probe.0, core.cache.misses), (1, 1), "hits cost nothing");
    assert_eq!(budget, MAX_SYNC_MISSES_PER_TICK - 49);
    core.on_shot(&shot, &Listener::default(), 0, 2.5, &mut probe);
    assert_eq!(probe.0, 2, "expired");
}

#[test]
fn distance_helpers_are_exact() {
    assert_eq!(delay_samples(0.0), 0);
    assert_eq!(delay_samples(1.0), 140);
    assert_eq!(delay_samples(343.0), 48_000);
    assert_eq!(air_absorption_cutoff_hz(0.0, 1.0), 20_000.0);
    assert!((air_absorption_cutoff_hz(42.0, 1.0) - 10_000.0).abs() < 0.01);
    assert_eq!(air_absorption_cutoff_hz(5_000.0, 1.0), 250.0);
    assert_eq!(distance_gain(5.0, 600.0), 1.0);
    assert_eq!(distance_gain(600.0, 600.0), 0.0);
    assert_eq!(adaptive_ray_count(300, 10.0), 96);
    assert_eq!(adaptive_ray_count(64, 200.0), 32);
}

#[test]
fn defaults_match_bgs() {
    let cfg = BgsConfig::default();
    for (param, value) in [
        (Param::Volume, 0.35),
        (Param::BassDb, -5.0),
        (Param::Shot, 2.0),
        (Param::Thump, 0.0),
        (Param::Punch, 0.5),
        (Param::Treble, 5.0),
        (Param::SuppressedVolume, 0.7),
        (Param::SuppressedTreble, 12.0),
        (Param::Tail, 3.0),
        (Param::GroundEcho, 0.05),
        (Param::MuffleEchoes, 2.0),
        (Param::DistantLength, 8.0),
        (Param::RaysPerShot, 48.0),
    ] {
        assert_eq!(cfg.get(param), value, "{param:?}");
    }
    for (param, value) in [
        (Param::Thump, 0.25),
        (Param::Treble, 3.0),
        (Param::Snap, 1.0),
    ] {
        assert_eq!(cfg.value_for(param, WeaponClass::Pistol, PISTOL), value);
    }
}

fn pistol_shape(cfg: &BgsConfig, suppressed: bool) -> Vec<f32> {
    let clip = &bank().pack("pistol_A").unwrap().shots[0];
    let shot = ShotEvent {
        weapon_hash: PISTOL,
        suppressed,
        ..ShotEvent::default()
    };
    DspEngine::default().shape(clip, cfg, WeaponClass::Pistol, &shot)
}

#[test]
fn pistol_body_blooms_and_snaps() {
    let Some(_) = require_sounds_dir() else {
        return;
    };
    let cfg = BgsConfig::default();
    let clip = &bank().pack("pistol_A").unwrap().shots[0];
    let body = |x: &[f32]| rms(&x[480..4_320]);
    let (raw, loud, quiet) = (
        body(clip),
        body(&pistol_shape(&cfg, false)),
        body(&pistol_shape(&cfg, true)),
    );
    println!("pistol body rms: raw {raw} shaped {loud} suppressed {quiet}");
    // `shot` drives both; `suppressed_volume` is applied to the voice afterwards.
    assert!(loud > 4.0 * raw && quiet > 0.7 * loud);
    let mut no_snap = cfg.clone();
    assert!(no_snap.apply("snap_pistol", "0"));
    assert!(
        pistol_shape(&cfg, false).len() >= 24_000
            && pistol_shape(&no_snap, false) != pistol_shape(&cfg, false)
    );
}

#[test]
fn hrtf_is_symmetric_and_shadows_the_far_ear() {
    let centre = Hrtf::new(0.0, 0.0, 1.0);
    assert_eq!((centre.itd, centre.gains[0]), (0, centre.gains[1]));
    assert!(centre.gains[0].iter().all(|&g| (g - 1.0).abs() < 1e-6));
    let (right, left) = (Hrtf::new(1.0, 0.0, 1.0), Hrtf::new(-1.0, 0.0, 1.0));
    assert_eq!((right.itd, right.far, left.itd, left.far), (23, 0, 23, 1));
    assert_eq!(right.gains[0], left.gains[1]);
    let ratio = |band: usize| right.gains[0][band] / right.gains[1][band];
    assert!(ratio(2) < ratio(1) && ratio(1) < ratio(0) && ratio(0) < 1.0);
}

#[test]
fn velvet_scatter_is_diffuse_and_keeps_energy() {
    let mut impulse = vec![0.0; 64];
    impulse[0] = 1.0;
    let out = velvet(&impulse, 0.0045, 0.4, 3);
    let hits = out.iter().filter(|x| x.abs() > 1e-4).count();
    assert!((10..=15).contains(&hits), "{hits}");
    let total: f32 = out.iter().map(|x| x * x).sum();
    assert!((0.6..=1.4).contains(&total), "{total}");
    assert!(echo_cutoff_hz(200.0, 1, 2.0) < echo_cutoff_hz(10.0, 1, 2.0));
}

#[test]
fn reverb_damps_highs_and_follows_the_space() {
    let ir = |env: &EnvironmentProfile| {
        IrKey::new(env, 1.0, 5.0, 20_000.0, 0.0, 0.0)
            .unwrap()
            .build()
    };
    let (small, narrow) = (solve(&room(4.0), 7), solve(&alley(), 0));
    let (a, b) = (ir(&small), ir(&narrow));
    assert!(a.len() > b.len(), "{} {}", a.len(), b.len());
    // Share of energy above 4 kHz falls as the tail ages.
    let high_share = |x: &[[f32; 2]]| {
        let (mut p, mut q) = (OnePole::new(4_000.0), OnePole::new(4_000.0));
        let (mut high, mut all) = (0.0, 0.0);
        for f in x {
            let v = f[0] - q.low(p.low(f[0]));
            high += v * v;
            all += f[0] * f[0];
        }
        high / all
    };
    let (early, late) = (high_share(&a[960..9_600]), high_share(&a[24_000..33_600]));
    assert!(late < 0.6 * early, "{early} {late}");
    assert!(IrKey::new(&outdoor(), 1.0, 5.0, 20_000.0, 0.0, 0.0).is_none());
}

#[test]
fn limiter_engages_above_threshold_and_releases() {
    let mut gain = 1.0;
    assert_eq!(limit(&mut gain, 2.0), 1.0);
    assert_eq!(limit(&mut gain, 4.8), 0.5);
    let first = limit(&mut gain, 0.1);
    assert!(first > 0.5 && first < 0.501);
    (0..25_000).for_each(|_| {
        limit(&mut gain, 0.1);
    });
    assert!(gain > 0.99);
}

#[test]
fn every_pack_is_finite_under_hostile_inputs() {
    let Some(_) = require_sounds_dir() else {
        return;
    };
    let cfg = BgsConfig::default();
    let env = solve(&room(3.0), 1);
    for weapon in &WEAPONS {
        let mut engine = DspEngine::default();
        let pack = bank().pack(weapon.pack_key).unwrap();
        for (suppressed, x) in [
            (false, 1.0),
            (true, 60.0),
            (false, f32::NAN),
            (true, f32::INFINITY),
        ] {
            let shot = ShotEvent {
                weapon_hash: weapon.weapon_hash,
                suppressed,
                ..shot_at(Vec3::new(x, 1.0, 0.0))
            };
            engine.trigger_shot(pack, &cfg, &shot, &Listener::default(), &env);
        }
        let out = render(&mut engine, 2.0);
        assert!(
            out.iter()
                .flatten()
                .all(|x| x.is_finite() && x.abs() <= 1.0),
            "{}",
            weapon.display_name
        );
        assert!(energy(&out) > 0.0);
    }
}

#[test]
fn triggering_stays_real_time() {
    let Some(_) = require_sounds_dir() else {
        return;
    };
    let cfg = BgsConfig::default();
    let env = solve(&room(5.0), 7);
    for key in ["smg_A", "sniper_A"] {
        let weapon = WEAPONS
            .iter()
            .find(|w| w.pack_key == key)
            .unwrap()
            .weapon_hash;
        let mut engine = DspEngine::default();
        let mut times: Vec<f64> = (0..15)
            .map(|_| {
                let shot = ShotEvent {
                    weapon_hash: weapon,
                    ..shot_at(Vec3::new(3.0, 8.0, 0.0))
                };
                let start = std::time::Instant::now();
                engine.trigger_shot(
                    bank().pack(key).unwrap(),
                    &cfg,
                    &shot,
                    &Listener::default(),
                    &env,
                );
                start.elapsed().as_secs_f64() * 1e3
            })
            .collect();
        let first = times[0];
        times.sort_by(f64::total_cmp);
        println!("{key}: first {first:.2} ms, median {:.2} ms", times[7]);
        assert!(times[7] < 10.0, "{key} {times:?}");
    }
}

const RENDERS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/target/bgs_renders");

fn write_wav(path: &Path, frames: &[[f32; 2]]) {
    let data = (frames.len() * 4) as u32;
    let mut out = b"RIFF".to_vec();
    out.extend((36 + data).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16_u32.to_le_bytes());
    // PCM, stereo.
    out.extend([1_u16, 2].into_iter().flat_map(u16::to_le_bytes));
    out.extend([48_000_u32, 192_000].into_iter().flat_map(u32::to_le_bytes));
    out.extend([4_u16, 16].into_iter().flat_map(u16::to_le_bytes));
    out.extend(b"data");
    out.extend(data.to_le_bytes());
    out.extend(
        frames
            .iter()
            .flatten()
            .flat_map(|&x| ((x.clamp(-1.0, 1.0) * 32_767.0).round() as i16).to_le_bytes()),
    );
    std::fs::write(path, out).unwrap();
}

/// Share of energy above 2 kHz (second-order Butterworth high-pass).
fn hf_ratio(frames: &[[f32; 2]]) -> f64 {
    let w = std::f64::consts::TAU * 2_000.0 / 48_000.0;
    let (cos, alpha) = (w.cos(), w.sin() * std::f64::consts::FRAC_1_SQRT_2);
    let (b0, a0, a1, a2) = ((1.0 + cos) / 2.0, 1.0 + alpha, -2.0 * cos, 1.0 - alpha);
    let mut high = 0.0;
    for c in 0..2 {
        let (mut x1, mut x2, mut y1, mut y2) = (0.0, 0.0, 0.0, 0.0);
        for f in frames {
            let x = f64::from(f[c]);
            let y = (b0 * (x - 2.0 * x1 + x2) - a1 * y1 - a2 * y2) / a0;
            (x2, x1, y2, y1) = (x1, x, y1, y);
            high += y * y;
        }
    }
    high / energy(frames)
}

#[test]
#[ignore = "writes WAVs and times the release build"]
fn offline_acoustic_audit() {
    let Some(_) = require_sounds_dir() else {
        return;
    };
    let assets = AssetBank::load(
        Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/sounds")),
        "default",
    )
    .unwrap();
    let cfg = BgsConfig::default();
    let indoor = solve(&room(5.0), 7);
    let open = outdoor();
    let out_dir = Path::new(RENDERS);
    std::fs::create_dir_all(out_dir).unwrap();
    let hash = |key: &str| {
        WEAPONS
            .iter()
            .find(|w| w.pack_key == key)
            .unwrap()
            .weapon_hash
    };

    // Windows are relative to the direct arrival and cut off at the end of the 1.5 s render.
    println!(
        "{:<28}{:>6}{:>8}{:>8}{:>8}{:>8}{:>7}{:>7}",
        "name", "peak", "0_10", "10_90", "90_400", "400_1k2", "hf", "clip%"
    );
    for (profile, name, key, env, dist, suppressed) in [
        ("pistol_outdoor_5m", "pistol_A", &open, 5.0, false),
        ("pistol_indoor_5m", "pistol_A", &indoor, 5.0, false),
        ("pistol_outdoor_30m", "pistol_A", &open, 30.0, false),
        ("pistol_outdoor_150m", "pistol_A", &open, 150.0, false),
        ("rifle_outdoor_5m", "rifle_A", &open, 5.0, false),
        ("shotgun_outdoor_5m", "shotgun_A", &open, 5.0, false),
        ("pistol_suppressed_5m", "pistol_A", &open, 5.0, true),
    ]
    .into_iter()
    .flat_map(|row| [(0.0, row), (1.0, row)])
    .map(|(profile, (name, key, env, dist, suppressed))| {
        let suffix = if profile > 0.0 { "+enh" } else { "" };
        (
            profile,
            format!("{name}{suffix}"),
            key,
            env,
            dist,
            suppressed,
        )
    }) {
        let mut cfg = cfg.clone();
        cfg.set(Param::AcousticProfile, profile);
        let shot = ShotEvent {
            weapon_hash: hash(key),
            suppressed,
            ..shot_at(Vec3::new(0.0, dist, 0.0))
        };
        let mut engine = DspEngine::default();
        engine.trigger_shot(
            assets.pack(key).unwrap(),
            &cfg,
            &shot,
            &Listener::default(),
            env,
        );
        let out = render(&mut engine, 1.5);
        write_wav(&out_dir.join(format!("{name}.wav")), &out);
        let start = delay_samples(dist);
        let rms = |from_ms: usize, to_ms: usize| {
            let at = |ms: usize| (start + ms * 48).min(out.len());
            let window = &out[at(from_ms)..at(to_ms)];
            (energy(window) / (2 * window.len()).max(1) as f64).sqrt()
        };
        let peaks = out.iter().map(|f| f[0].abs().max(f[1].abs()));
        let peak = peaks.clone().fold(0.0_f32, f32::max);
        let clip = 100.0 * peaks.filter(|&x| x > 0.7).count() as f64 / out.len() as f64;
        println!(
            "{name:<28}{peak:>6.3}{:>8.4}{:>8.4}{:>8.4}{:>8.4}{:>7.3}{clip:>7.3}",
            rms(0, 10),
            rms(10, 90),
            rms(90, 400),
            rms(400, 1_200),
            hf_ratio(&out),
        );
    }

    // Indoors, so the reverb IR is built on the first shot and cached afterwards.
    let mut medians = Vec::new();
    for (key, place, env) in [
        ("pistol_A", "indoor", &indoor),
        ("rifle_A", "indoor", &indoor),
        ("pistol_A", "outdoor", &open),
        ("rifle_A", "outdoor", &open),
    ] {
        let pack = assets.pack(key).unwrap();
        let shot = ShotEvent {
            weapon_hash: hash(key),
            mine: true,
            ..shot_at(Vec3::new(0.0, 5.0, 0.0))
        };
        let mut engine = DspEngine::default();
        let mut time = || {
            let start = std::time::Instant::now();
            engine.trigger_shot(pack, &cfg, &shot, &Listener::default(), env);
            let us = start.elapsed().as_secs_f64() * 1e6;
            // 100 ms between rounds, outside the timed region.
            render(&mut engine, 0.1);
            us
        };
        let cold = time();
        let mut burst: Vec<f64> = (0..20).map(|_| time()).collect();
        burst.sort_by(f64::total_cmp);
        let median = (burst[9] + burst[10]) / 2.0;
        println!(
            "{key} {place}: cold {cold:.0} us, burst median {median:.0} us, max {:.0} us",
            burst[19]
        );
        medians.push(median);
    }
    assert!(
        medians.iter().all(|&m| m < 2_000.0),
        "burst medians (us) {medians:?}"
    );
}

#[test]
fn every_class_renders_suppressed_and_unsuppressed_in_both_profiles() {
    let Some(_) = require_sounds_dir() else {
        return;
    };
    for profile in [0.0, 1.0] {
        let mut cfg = BgsConfig::default();
        cfg.set(Param::AcousticProfile, profile);
        for class in WeaponClass::ALL {
            let key = class.default_pack();
            let hash = WEAPONS
                .iter()
                .find(|w| w.pack_key == key)
                .unwrap()
                .weapon_hash;
            let [loud, quiet] = [false, true].map(|suppressed| {
                let mut engine = DspEngine::default();
                let shot = ShotEvent {
                    weapon_hash: hash,
                    suppressed,
                    mine: true,
                    ..shot_at(Vec3::new(0.0, 5.0, 0.0))
                };
                let pack = bank().pack(key).unwrap();
                engine.trigger_shot(pack, &cfg, &shot, &Listener::default(), &outdoor());
                let out = render(&mut engine, 2.0);
                assert!(
                    out.iter()
                        .flatten()
                        .all(|x| x.is_finite() && x.abs() <= 1.0),
                    "{key}"
                );
                let window = |from_ms: usize, to_ms: usize| {
                    let w = &out[from_ms * 48..to_ms * 48];
                    (energy(w) / (2 * w.len()) as f64).sqrt()
                };
                [window(14, 104), window(150, 900)]
            });
            println!("profile {profile} {key}: blast/tail {loud:?} suppressed {quiet:?}");
            assert!(
                loud[0] > 0.02 && quiet[0] > 0.01,
                "{profile} {key}: {loud:?} {quiet:?}"
            );
            // The pistol's unsuppressed defaults (treble 3, snap trim) leave its suppressed
            // blast slightly above (under 2 dB); every other class is quieter.
            let ceiling = if class == WeaponClass::Pistol {
                1.26
            } else {
                1.0
            };
            assert!(
                quiet[0] < ceiling * loud[0],
                "{profile} {key}: {loud:?} {quiet:?}"
            );
            assert!(
                loud[1] > 1e-4 && quiet[1] > 1e-4,
                "{profile} {key}: {loud:?} {quiet:?}"
            );
            if class == WeaponClass::Pistol {
                assert!(quiet[0] > 0.25 * loud[0], "{profile}: {loud:?} {quiet:?}");
                assert!(quiet[1] > 0.25 * loud[1], "{profile}: {loud:?} {quiet:?}");
            }
        }
    }
}

#[test]
fn suppressed_voice_volume_scales_blast_and_tail_linearly() {
    let Some(_) = require_sounds_dir() else {
        return;
    };
    let pistol = |volume: &str, suppressed: bool| {
        let mut cfg = BgsConfig::default();
        assert!(cfg.apply("suppressed_volume", volume));
        pistol_shape(&cfg, suppressed)
    };
    // Shaping ignores it: `shot` stays the dry gain.
    assert_eq!(pistol("0.2", true), pistol("1.4", true));
    // Small enough that the master stays linear.
    let render_at = |volume: &str| {
        let mut cfg = BgsConfig::default();
        assert!(cfg.apply("suppressed_volume", volume) && cfg.apply("bass_db", "0"));
        let shot = ShotEvent {
            suppressed: true,
            ..shot_at(Vec3::new(0.0, 100.0, 0.0))
        };
        render_shot(&cfg, shot, &outdoor())
    };
    let (one, two) = (energy(&render_at("0.1")), energy(&render_at("0.2")));
    assert!((two / one - 4.0).abs() < 0.05, "{}", two / one);
}

#[test]
fn pistol_overrides_stay_on_unsuppressed_pistols() {
    let Some(_) = require_sounds_dir() else {
        return;
    };
    let mut changed = BgsConfig::default();
    for key in ["thump_pistol", "treble_pistol", "snap_pistol"] {
        assert!(changed.apply(key, "0"));
    }
    let cfg = BgsConfig::default();
    assert_eq!(pistol_shape(&cfg, true), pistol_shape(&changed, true));
    assert_ne!(pistol_shape(&cfg, false), pistol_shape(&changed, false));
    for class in WeaponClass::ALL.into_iter().skip(1) {
        for param in [Param::Thump, Param::Treble, Param::Snap] {
            assert_eq!(cfg.value_for(param, class, 0), cfg.get(param), "{class:?}");
        }
    }
}

#[test]
fn suppressed_body_only_colours_handguns_and_smgs() {
    let Some(_) = require_sounds_dir() else {
        return;
    };
    for class in WeaponClass::ALL {
        let clip = &bank().pack(class.default_pack()).unwrap().shots[0];
        let shape = |body: &str| {
            let mut cfg = BgsConfig::default();
            assert!(cfg.apply("suppressed_body", body));
            let shot = ShotEvent {
                suppressed: true,
                ..ShotEvent::default()
            };
            DspEngine::default().shape(clip, &cfg, class, &shot)
        };
        let coloured = matches!(
            class,
            WeaponClass::Pistol | WeaponClass::Revolver | WeaponClass::Smg
        );
        assert_eq!(shape("0") != shape("1"), coloured, "{class:?}");
    }
}

// Realism upgrades: ducking, vehicle cabin, slow motion and mechanical action.

fn with(params: &[(Param, f32)]) -> BgsConfig {
    let mut cfg = BgsConfig::default();
    params.iter().for_each(|&(p, v)| cfg.set(p, v));
    cfg
}

/// Ducking gain every millisecond after one shot.
fn duck_curve(cfg: &BgsConfig, shot: ShotEvent, env: &EnvironmentProfile) -> Vec<f32> {
    let mut engine = DspEngine::default();
    let pack = bank().pack("pistol_A").unwrap();
    engine.trigger_shot(pack, cfg, &shot, &Listener::default(), env);
    let mut block = [0.0; 96];
    (0..600)
        .map(|_| {
            engine.render(&mut block);
            engine.duck_gain()
        })
        .collect()
}

#[test]
fn close_shots_duck_the_mix_and_recover() {
    let Some(_) = require_sounds_dir() else {
        return;
    };
    let mine = ShotEvent {
        mine: true,
        ..shot_at(Vec3::new(0.0, 1.0, 0.0))
    };
    let indoor_env = solve(&room(3.0), 1);
    assert!(indoor_env.indoor);
    let cfg = BgsConfig::default();
    let [out, inside] = [outdoor(), indoor_env].map(|env| duck_curve(&cfg, mine, &env));
    let floor = |c: &[f32]| c.iter().copied().fold(1.0, f32::min);
    let recovered = |c: &[f32]| c.iter().rposition(|&g| g < 0.999).unwrap();
    for curve in [&out, &inside] {
        assert!((0.54..=0.69).contains(&floor(curve)), "{}", floor(curve));
        assert!(
            (140..=270).contains(&recovered(curve)),
            "{}",
            recovered(curve)
        );
    }
    assert!(floor(&inside) < floor(&out));
    assert!(recovered(&inside) > recovered(&out));
    let off = duck_curve(&with(&[(Param::MixDucking, 0.0)]), mine, &outdoor());
    assert!(off.iter().all(|&g| g == 1.0));
    let far = duck_curve(&cfg, shot_at(Vec3::new(0.0, 100.0, 0.0)), &outdoor());
    assert!(far.iter().all(|&g| g == 1.0));
}

#[test]
fn ducking_glides_in_over_the_attack_then_recovers() {
    use crate::dsp::filters::db;
    use crate::ducking::DuckEnvelope;
    for (indoor, dip_db, end_ms) in [(false, 3.5, 175), (true, 4.8, 255)] {
        let mut envelope = DuckEnvelope::default();
        envelope.hit(0, 1.0, indoor, 0.7);
        let curve: Vec<f32> = (0..=300).map(|ms| envelope.gain_at(ms * 48)).collect();
        assert!(curve[0] > 0.999, "{}", curve[0]);
        assert!((curve[15] - db(-dip_db)).abs() < 1e-3, "{}", curve[15]);
        assert!(curve[..=15].windows(2).all(|w| w[1] <= w[0]));
        assert!(curve[15..].windows(2).all(|w| w[1] >= w[0]));
        assert!(curve.windows(2).all(|w| (w[1] - w[0]).abs() < 0.05));
        assert!(curve[end_ms - 20] < 0.999 && curve[end_ms] == 1.0);
    }
}

#[test]
fn apu_tap_is_safe_and_scales_in_place() {
    use crate::ducking::{DuckGain, apu_tap, publish};
    static GAIN: DuckGain = DuckGain::new();
    let user = &raw const GAIN as usize;
    let run = |gain: f32, buf: &mut [f32], channels: u16| {
        publish(&GAIN, gain);
        // One throwaway frame, so the checked packet starts already at `gain`.
        let mut settle = [0.0_f32; 16];
        // SAFETY: a live static and one frame of at most 16 channels.
        unsafe { apu_tap(user, 7, channels, settle.as_mut_ptr(), 1) };
        let frames = buf.len() / usize::from(channels.max(1));
        // SAFETY: a live static and a buffer of `frames * channels` floats.
        unsafe { apu_tap(user, 7, channels, buf.as_mut_ptr(), frames) };
    };
    let mut buf = [0.5_f32; 64];
    run(1.0, &mut buf, 2);
    assert_eq!(buf, [0.5; 64]);
    for bad in [f32::NAN, f32::INFINITY] {
        run(bad, &mut buf, 2);
        assert_eq!(buf, [0.5; 64]);
    }
    run(0.5, &mut buf, 2);
    assert!(buf.iter().all(|&x| (x - 0.25).abs() < 1e-6));
    let mut dirty = [f32::NAN, f32::INFINITY, 0.0, 1.0];
    run(0.5, &mut dirty, 2);
    assert!(dirty.iter().all(|x| x.is_finite()));
    let mut silent = [0.0_f32; 32];
    run(0.4, &mut silent, 1);
    assert_eq!(silent, [0.0; 32]);
    // Deep ducking scales the top end by the gain alone.
    let mut hiss: [f32; 64] = std::array::from_fn(|i| if i % 2 == 0 { 1.0 } else { -1.0 });
    run(0.4, &mut hiss, 1);
    assert!((hiss[63] + 0.4).abs() < 1e-6);
    let mut wide = [1.0_f32; 24];
    run(0.5, &mut wide, 12);
    assert_eq!(wide, [0.5; 24]);
    run(0.5, &mut buf, 0);
    // SAFETY: null and empty inputs must be ignored.
    unsafe {
        apu_tap(user, 0, 2, std::ptr::null_mut(), 16);
        apu_tap(user, 0, 2, buf.as_mut_ptr(), 0);
        apu_tap(0, 0, 2, buf.as_mut_ptr(), 32);
    }
}

#[test]
fn cabin_seal_tracks_roof_glass_and_doors() {
    use crate::natives::compute_cabin_seal as seal;
    let (glass, shut) = ([true; 4], [0.0; 4]);
    assert_eq!(seal(true, true, false, false, 0, glass, shut), 1.0);
    assert_eq!(seal(false, true, false, false, 0, glass, shut), 0.0);
    assert_eq!(seal(true, false, false, false, 0, glass, shut), 0.0);
    assert_eq!(seal(true, true, true, false, 0, glass, shut), 0.0);
    assert_eq!(seal(true, true, false, true, 0, glass, shut), 1.0);
    assert_eq!(seal(true, true, false, true, 2, glass, shut), 0.0);
    for state in [1, 3] {
        let s = seal(true, true, false, true, state, glass, shut);
        assert!(s > 0.0 && s < 1.0);
    }
    let one = seal(true, true, false, false, 0, [false, true, true, true], shut);
    let all = seal(true, true, false, false, 0, [false; 4], shut);
    assert!(one < 1.0 && all < one && all >= 0.0);
    let door = seal(
        true,
        true,
        false,
        false,
        0,
        glass,
        [0.8, 0.0, 0.0, f32::NAN],
    );
    assert!(door < 1.0 && door > 0.0);
    assert_eq!(seal(true, true, false, false, 0, [false; 4], [1.0; 4]), 0.0);
}

/// Energy between about 120 and 280 Hz.
fn boom_energy(frames: &[[f32; 2]]) -> f64 {
    let (mut a, mut b) = (OnePole::new(280.0), OnePole::new(120.0));
    frames
        .iter()
        .map(|f| f64::from(a.low(f[0] + f[1]) - b.low(f[0] + f[1])).powi(2))
        .sum()
}

#[test]
fn vehicle_cabin_booms_own_shots_and_muffles_others() {
    let Some(_) = require_sounds_dir() else {
        return;
    };
    let cfg = BgsConfig::default();
    let render = |mine, cabin_seal, cfg: &BgsConfig| {
        let shot = ShotEvent {
            mine,
            cabin_seal,
            ..shot_at(Vec3::new(0.0, 6.0, 0.0))
        };
        render_shot(cfg, shot, &outdoor())[..24_000].to_vec()
    };
    let (open, inside) = (render(true, 0.0, &cfg), render(true, 1.0, &cfg));
    assert!(boom_energy(&inside) > 1.3 * boom_energy(&open));
    let [clear, half, sealed] = [0.0, 0.5, 1.0].map(|s| render(false, s, &cfg));
    assert!(energy(&sealed) < energy(&half) && energy(&half) < energy(&clear));
    assert!(brightness(&sealed) < brightness(&half) && brightness(&half) < brightness(&clear));
    let off = with(&[(Param::VehicleAcoustics, 0.0)]);
    assert_eq!(render(false, 1.0, &off), clear);
}

/// Frames until the signal stays 40 dB under its peak.
fn length_of(x: &[f32]) -> usize {
    let peak = x.iter().fold(0.0_f32, |m, v| m.max(v.abs()));
    x.iter().rposition(|v| v.abs() > 0.01 * peak).unwrap()
}

/// Mean frequency proxy: zero crossings per sample over `n` samples.
fn crossings(x: &[f32], n: usize) -> f64 {
    x[..n]
        .windows(2)
        .filter(|w| (w[0] < 0.0) != (w[1] < 0.0))
        .count() as f64
        / n as f64
}

#[test]
fn slow_motion_stretches_and_lowers_shot_and_tail() {
    let Some(_) = require_sounds_dir() else {
        return;
    };
    assert_eq!(sanitize_time_scale(f32::NAN), 1.0);
    assert_eq!(sanitize_time_scale(0.0), 1.0);
    assert_eq!(sanitize_time_scale(0.01), 0.25);
    assert_eq!(sanitize_time_scale(3.0), 1.0);
    let cfg = BgsConfig::default();
    let pack = bank().pack("pistol_A").unwrap();
    let dry = |time_scale| {
        let shot = ShotEvent {
            weapon_hash: PISTOL,
            time_scale,
            ..ShotEvent::default()
        };
        DspEngine::default().shape(&pack.shots[0], &cfg, WeaponClass::Pistol, &shot)
    };
    let (normal, slow) = (dry(1.0), dry(0.5));
    let ratio = slow.len() as f64 / normal.len() as f64;
    assert!((1.99..=2.01).contains(&ratio), "{ratio}");
    assert!((1.8..=2.2).contains(&(length_of(&slow) as f64 / length_of(&normal) as f64)));
    assert!(crossings(&slow, 9_600) < 0.75 * crossings(&normal, 4_800));
    // Tail alone.
    let only_tail = with(&[
        (Param::Shot, 0.0),
        (Param::Echo, 0.0),
        (Param::Reverb, 0.0),
        (Param::GroundEcho, 0.0),
        (Param::Distant, 0.0),
        (Param::Punch, 0.0),
        (Param::MechanicalAction, 0.0),
    ]);
    let tail = |time_scale| {
        let mut cfg = only_tail.clone();
        cfg.overrides.class.clear();
        let shot = ShotEvent {
            time_scale,
            ..shot_at(Vec3::new(0.0, 2.0, 0.0))
        };
        let mut engine = DspEngine::default();
        engine.trigger_shot(pack, &cfg, &shot, &Listener::default(), &outdoor());
        let mut frames = 0;
        let mut block = [0.0; 512];
        let mut mono = Vec::new();
        while engine.is_active() && frames < 2_000_000 {
            engine.render(&mut block);
            mono.extend(block.as_chunks::<2>().0.iter().map(|f| f[0]));
            frames += 256;
        }
        mono
    };
    let (normal, slow) = (tail(1.0), tail(0.5));
    let ratio = slow.len() as f64 / normal.len() as f64;
    assert!((1.9..=2.1).contains(&ratio), "{ratio}");
    assert!(crossings(&slow, 48_000) < 0.8 * crossings(&normal, 24_000));
}

#[test]
fn mechanical_action_follows_the_blast_and_scales() {
    let Some(_) = require_sounds_dir() else {
        return;
    };
    use crate::dsp::shape::add_action;
    for class in WeaponClass::ALL {
        let act = |suppressed, amount, ts| {
            let mut out = Vec::new();
            add_action(&mut out, None, class, suppressed, amount, ts);
            out
        };
        for ts in [1.0, 0.5] {
            let out = act(false, 0.8, ts);
            let first = out.iter().position(|x| x.abs() > 1e-4).unwrap() as f32 / 48.0 * ts;
            assert!((18.0..=40.0).contains(&first), "{class:?} {first}");
        }
        let sum = |x: Vec<f32>| x.iter().map(|v| v * v).sum::<f32>();
        let base = sum(act(false, 0.8, 1.0));
        assert!((sum(act(false, 2.0, 1.0)) / base - 6.25).abs() < 0.05);
        assert!(sum(act(true, 0.8, 1.0)) > base);
    }
    let pack = bank().pack("pistol_A").unwrap();
    assert!(pack.mech.is_none());
    for key in ["pistol_A", "shotgun_A", "sniper_A"] {
        let hash = WEAPONS
            .iter()
            .find(|w| w.pack_key == key)
            .unwrap()
            .weapon_hash;
        let render = |amount| {
            let shot = ShotEvent {
                weapon_hash: hash,
                suppressed: true,
                mine: true,
                ..shot_at(Vec3::new(0.0, 2.0, 0.0))
            };
            let mut engine = DspEngine::default();
            let cfg = with(&[(Param::MechanicalAction, amount)]);
            engine.trigger_shot(
                bank().pack(key).unwrap(),
                &cfg,
                &shot,
                &Listener::default(),
                &outdoor(),
            );
            render(&mut engine, 0.1)
        };
        let [none, normal, loud] = [0.0, 0.8, 2.0].map(render);
        let added = |x: &[[f32; 2]], from: usize, to: usize| -> f32 {
            (from * 48..to * 48)
                .map(|i| (x[i][0] - none[i][0]).powi(2))
                .sum()
        };
        assert!(added(&normal, 0, 15) < 1e-9, "{key}");
        assert!(added(&normal, 18, 60) > 1e-4, "{key}");
        assert!(added(&loud, 18, 60) > added(&normal, 18, 60), "{key}");
    }
}

#[test]
fn recorded_action_is_optional_and_overrides_the_synth() {
    use crate::dsp::shape::add_action;
    let mut out = Vec::new();
    add_action(
        &mut out,
        Some(&[0.5; 8]),
        WeaponClass::Rifle,
        false,
        1.0,
        1.0,
    );
    assert_eq!(out.len(), 1_008 + 8);
    assert!(out[..1_008].iter().all(|&x| x == 0.0) && out[1_008..].iter().all(|&x| x == 0.25));
}

fn impact_at(material: u8) -> ImpactEvent {
    ImpactEvent {
        pos: Vec3::new(0.0, 5.0, 0.0),
        material,
        speed_mps: 600.0,
        cabin_seal: 0.0,
        time_scale: 1.0,
    }
}

fn drain_engine(engine: &mut DspEngine) -> Vec<f32> {
    let mut all = Vec::new();
    let mut block = [0.0; 512];
    for _ in 0..2_000 {
        if !engine.is_active() {
            break;
        }
        engine.render(&mut block);
        all.extend_from_slice(&block);
    }
    all
}

fn render_impact(cfg: &BgsConfig, impact: ImpactEvent) -> Vec<f32> {
    let mut engine = DspEngine::default();
    engine.trigger_impact(cfg, &impact, &Listener::default());
    drain_engine(&mut engine)
}

fn power(x: &[f32]) -> f32 {
    x.iter().map(|x| x * x).sum()
}

#[test]
fn impact_metal_rings_and_dirt_thuds() {
    use crate::dsp::filters::Rng;
    use crate::dsp::shape::{impact, ricochet_chance};
    assert!(ricochet_chance(3) > ricochet_chance(0) && ricochet_chance(0) > ricochet_chance(4));
    assert!([2, 5, 7].iter().all(|&m| ricochet_chance(m) == 0.0));
    let metal = impact(3, true, &mut Rng(7));
    let dirt = impact(7, false, &mut Rng(7));
    // Sample-to-sample change relative to level is a proxy for brightness.
    let bright = |x: &[f32]| x.windows(2).map(|w| (w[1] - w[0]).powi(2)).sum::<f32>() / power(x);
    assert!(
        bright(&metal) > 4.0 * bright(&dirt),
        "{} {}",
        bright(&metal),
        bright(&dirt)
    );
    assert!(metal.len() >= 4_500 && dirt.len() <= 1_200);
    // The ricochet is still sounding after the snap and clank.
    assert!(power(&metal[2_400..]) > 5e-3);
    for material in 0..=255 {
        let x = impact(material, true, &mut Rng(u32::from(material) + 1));
        assert!(
            x.iter().all(|v| v.is_finite() && v.abs() < 2.0),
            "{material}"
        );
    }
}

#[test]
fn impact_setting_seal_slow_motion_and_hostile_input() {
    let cfg = BgsConfig::default();
    let open = render_impact(&cfg, impact_at(7));
    assert!(power(&open) > 0.0 && open.iter().all(|x| x.is_finite() && x.abs() <= 1.0));

    let mut off = cfg.clone();
    off.set(Param::Impacts, 0.0);
    let mut engine = DspEngine::default();
    engine.trigger_impact(&off, &impact_at(3), &Listener::default());
    assert!(!engine.is_active());

    let sealed = render_impact(
        &cfg,
        ImpactEvent {
            cabin_seal: 1.0,
            ..impact_at(7)
        },
    );
    assert!(power(&sealed) < 0.5 * power(&open));
    let slow = render_impact(
        &cfg,
        ImpactEvent {
            time_scale: 0.5,
            ..impact_at(7)
        },
    );
    assert!(slow.len() > open.len() && power(&slow) > 1.5 * power(&open));

    for bad in [
        ImpactEvent {
            pos: Vec3::new(f32::NAN, 0.0, 0.0),
            ..impact_at(3)
        },
        ImpactEvent {
            pos: Vec3::new(0.0, 41.0, 0.0),
            ..impact_at(3)
        },
    ] {
        assert!(render_impact(&cfg, bad).is_empty());
    }
    let odd = ImpactEvent {
        speed_mps: f32::INFINITY,
        cabin_seal: f32::NAN,
        time_scale: f32::NAN,
        ..impact_at(200)
    };
    assert!(render_impact(&cfg, odd).iter().all(|x| x.is_finite()));
}

#[test]
fn slow_motion_impact_keeps_its_cutoff() {
    let cfg = BgsConfig::default();
    // How much the cabin low-pass leaves of an impact's brightness.
    let retained = |time_scale: f32| {
        let bright = |cabin_seal: f32| {
            let out = render_impact(
                &cfg,
                ImpactEvent {
                    cabin_seal,
                    time_scale,
                    ..impact_at(6)
                },
            );
            let left: Vec<f32> = out.iter().step_by(2).copied().collect();
            let diff: Vec<f32> = left.windows(2).map(|w| w[1] - w[0]).collect();
            power(&diff) / power(&left)
        };
        bright(1.0) / bright(0.0)
    };
    // Stretched content sits lower, so a fixed cutoff takes less of it. Filtering before the
    // stretch would leave both ratios equal.
    let (normal, slow) = (retained(1.0), retained(0.25));
    assert!(slow > 1.3 * normal, "{slow} {normal}");
}

#[test]
fn aligned_stream_ids_keep_their_own_duck_gain() {
    use crate::ducking::{DuckGain, apu_tap, publish};
    static DUCK: DuckGain = DuckGain::new();
    let user = &raw const DUCK as usize;
    let first = |stream: u32| {
        let mut buf = [1.0_f32; 256];
        // SAFETY: a live static and 128 stereo frames.
        unsafe { apu_tap(user, stream, 2, buf.as_mut_ptr(), 128) };
        buf[0]
    };
    for (a, b) in [(0, 256), (64, 320), (16, 272)] {
        publish(&DUCK, 1.0);
        first(a);
        first(b);
        publish(&DUCK, 0.5);
        // Each still ramps from where it was left instead of jumping to the target.
        assert!(first(a) > 0.9 && first(b) > 0.9, "{a} {b}");
    }
}

#[test]
fn non_finite_listener_yaw_is_ignored_by_shots_and_bullets() {
    if require_sounds_dir().is_none() {
        return;
    }
    let cfg = BgsConfig::default();
    let pack = bank().pack("pistol_A").unwrap();
    let pos = Vec3::new(0.0, 5.0, 0.0);
    let bullet = BulletEvent {
        closest_point: pos,
        travel_m: 20.0,
        speed_mps: 600.0,
    };
    for yaw_rad in [f32::NAN, f32::INFINITY] {
        let listener = Listener {
            yaw_rad,
            ..Listener::default()
        };
        let mut engine = DspEngine::default();
        engine.trigger_shot(pack, &cfg, &shot_at(pos), &listener, &outdoor());
        engine.trigger_bullet(&cfg, &bullet, &listener);
        assert!(!engine.is_active());
    }
}

#[test]
fn impact_from_vanished_bullets_is_deduped_and_capped() {
    let at = |ptr, x: f32| bullet(ptr, [x, -5.0, 0.0], [x, 5.0, 0.0]);
    let mut t = ImpactTracker::default();
    let dt = 1.0 / 60.0;
    let ears = Vec3::default();
    let flying = [at(1, 2.0), at(2, 2.1), at(3, 100.0)];
    assert!(t.update(&flying, ears, dt, 0.0).is_empty());
    assert!(t.update(&flying, ears, dt, 0.016).is_empty());
    // Two pellets 10 cm apart make one impact; the distant one is ignored.
    let out = t.update(&[], ears, dt, 0.033);
    assert_eq!(out.len(), 1);
    let (from, to) = out[0].ray().unwrap();
    assert_eq!((from.y, to.y), (-5.0, 15.0));
    assert!(t.update(&[], ears, dt, 0.05).is_empty());

    let many: Vec<Bullet> = (0..12).map(|i| at(10 + i, i as f32)).collect();
    t.update(&many, ears, dt, 1.0);
    assert_eq!(t.update(&[], ears, dt, 1.016).len(), MAX_IMPACTS_PER_TICK);

    // A reused address counts as an impact of the old bullet.
    t.update(&[at(1, 3.0)], ears, dt, 2.0);
    assert_eq!(t.update(&[at(1, 200.0)], ears, dt, 2.016).len(), 1);

    let mut gate = ImpactGate::default();
    assert!(gate.poll(true, 0.0));
    assert!(!gate.poll(true, 0.1));
    assert!(!gate.poll(false, 0.2));
    gate.pool_fired(0.3);
    assert!(!gate.poll(true, 0.32));
}

#[test]
fn ducking_recovers_smoothly_after_the_audio_ends() {
    let Some(_) = require_sounds_dir() else {
        return;
    };
    let mut cfg = BgsConfig::default();
    cfg.set(Param::Reverb, 0.0);
    cfg.set(Param::Tail, 0.0);
    let mut engine = DspEngine::default();
    engine.set_master(&cfg);
    engine.trigger_shot(
        bank()
            .pack(weapons::resolve(PISTOL).pack_key)
            .expect("pack"),
        &cfg,
        &ShotEvent {
            mine: true,
            ..shot_at(Vec3::default())
        },
        &Listener::default(),
        &outdoor(),
    );
    let mut block = [0.0; 512];
    let (mut last, mut lowest) = (1.0_f32, 1.0_f32);
    for _ in 0..2_000 {
        if !engine.is_active() {
            break;
        }
        engine.render(&mut block);
        let gain = engine.duck_gain();
        assert!(gain - last < 0.08, "jumped from {last} to {gain}");
        last = gain;
        lowest = lowest.min(gain);
    }
    assert!(
        lowest < 0.9 && !engine.is_active() && (last - 1.0).abs() < 1e-3,
        "{lowest} {last}"
    );

    let mut envelope = crate::ducking::DuckEnvelope::default();
    envelope.hit(0, 1.0, false, 0.7);
    assert!(envelope.is_active());
    envelope.gain_at(48_000);
    assert!(!envelope.is_active());
}

#[test]
fn flyby_subsonic_past_whoosh_range_is_rejected() {
    let ear = Ear {
        player: Vec3::new(0.0, -50.0, 0.0),
        ..Ear::default()
    };
    let mut t = FlybyTracker::default();
    let slow = bullet(1, [20.0, -1.0, 0.0], [20.0, 1.0, 0.0]);
    let fast = bullet(2, [20.0, -8.0, 0.0], [20.0, 8.0, 0.0]);
    let out = t.update(&[slow, fast], &ear, 1.0 / 60.0, 0.0, 343.0);
    assert_eq!(out.len(), 1);
    assert!(out[0].supersonic);
}

#[test]
fn cabin_boom_does_not_inflate_exterior_sound() {
    let Some(_) = require_sounds_dir() else {
        return;
    };
    let mut cfg = BgsConfig::default();
    cfg.set(Param::Tail, 0.0);
    cfg.set(Param::Distant, 0.0);
    // Late reverb energy, well past the direct blast and its slaps.
    let late = |seal: f32| {
        let mut engine = DspEngine::default();
        engine.trigger_shot(
            bank()
                .pack(weapons::resolve(PISTOL).pack_key)
                .expect("pack"),
            &cfg,
            &ShotEvent {
                mine: true,
                cabin_seal: seal,
                ..shot_at(Vec3::default())
            },
            &Listener::default(),
            &solve(&room(4.0), 1),
        );
        let out = drain_engine(&mut engine);
        power(&out[out.len().min(48_000)..])
    };
    let (open, cabin) = (late(0.0), late(1.0));
    assert!(open > 0.0 && cabin < open, "{open} {cabin}");
}

#[test]
fn listed_firearms_need_no_native_confirmation() {
    for hash in [PISTOL, 0x298D_4E30] {
        for armed in [None, Some(false), Some(true)] {
            assert!(
                weapons::is_firearm(hash, armed, false),
                "0x{hash:08X} {armed:?}"
            );
        }
    }
}

#[test]
fn throwables_melee_and_fists_are_not_firearms() {
    for hash in [0x5595_784F, 0xDEAD_BEEF] {
        assert!(!weapons::is_firearm(hash, Some(false), false));
        assert!(!weapons::is_firearm(hash, None, false));
    }
    assert!(!weapons::is_firearm(0, Some(true), true));
}

#[test]
fn unlisted_weapons_play_when_confirmed_or_overridden() {
    assert!(weapons::is_firearm(0xDEAD_BEEF, Some(true), false));
    assert!(weapons::is_firearm(0xDEAD_BEEF, Some(false), true));
}

#[test]
fn player_muting_needs_a_firearm_but_npc_muting_does_not() {
    assert_eq!(gate_player(Verdict::MutePlayer, false), Verdict::Forward);
    assert_eq!(gate_player(Verdict::MutePlayer, true), Verdict::MutePlayer);
    assert_eq!(gate_player(Verdict::MuteNpc, false), Verdict::MuteNpc);
}

#[test]
fn material_table_is_strictly_sorted() {
    assert!(MATERIAL_HASHES.windows(2).all(|w| w[0].0 < w[1].0));
    assert!(
        MATERIAL_HASHES
            .iter()
            .all(|&(_, row)| (1..MATERIALS.len()).contains(&usize::from(row)))
    );
}

#[test]
fn glass_tyres_fibreglass_and_liquids_have_their_rows() {
    use crate::dsp::shape::ricochet_chance;
    let rows: [(u8, &[u32]); 4] = [
        (
            4,
            &[
                0xB513_414C,
                0xF730_8D2D,
                0x4834_EBE7,
                0x0D55_C329,
                0x8302_E32E,
                0x3736_8301,
                0xFF43_D636,
            ],
        ),
        (
            5,
            &[
                0x5579_C244,
                0x7A18_4A04,
                0xB685_CC93,
                0xC8A1_0BD4,
                0x68C4_3B9E,
            ],
        ),
        (1, &[0xD52F_0F8F]),
        (
            8,
            &[
                0x520B_F466,
                0x37A3_977D,
                0x367E_73FA,
                0xE933_5767,
                0x54D5_877E,
            ],
        ),
    ];
    for (row, hashes) in rows {
        for &hash in hashes {
            assert_eq!(material_index(hash), row, "0x{hash:08X}");
        }
    }
    for row in [1, 5, 8] {
        assert_eq!(ricochet_chance(row), 0.0, "row {row}");
    }
}

#[test]
fn metal_strike_punches_low_mid_and_clanks() {
    use crate::dsp::filters::{Rng, lowpass};
    use crate::dsp::shape::impact;
    for seed in 1..32 {
        let metal = impact(3, false, &mut Rng(seed));
        // No ricochet: the whole strike is over within the clank window.
        assert!((1_680..=2_256).contains(&metal.len()), "{}", metal.len());
        let mut thwack = metal[..768].to_vec();
        lowpass(&mut thwack, 600.0);
        assert!(power(&thwack) > 1e-4, "{seed}: {}", power(&thwack));
        // The plate is still ringing after the 16 ms strike has ended.
        let clank = power(&metal[770..1_440]);
        assert!(clank > 1e-5, "{seed}: {clank}");
        let ricochet = impact(3, true, &mut Rng(seed));
        assert!(ricochet.iter().all(|x| x.is_finite() && x.abs() < 2.0));
    }
}

#[test]
fn plaster_and_water_strikes_differ_from_concrete() {
    use crate::dsp::filters::Rng;
    use crate::dsp::shape::impact;
    let strike = |row: u8, ricochet: bool| {
        let mono = impact(row, ricochet, &mut Rng(11));
        assert!(mono.iter().all(|x| x.is_finite() && x.abs() < 2.0));
        assert!(mono.iter().any(|x| x.abs() > 0.1), "row {row} is silent");
        mono
    };
    let bright = |mono: &[f32]| brightness(&mono.iter().map(|&x| [x, x]).collect::<Vec<_>>());
    let (concrete, plaster, water) = (strike(0, false), strike(1, false), strike(8, false));
    assert!(bright(&plaster) < 0.8 * bright(&concrete));
    assert!(bright(&water) < bright(&concrete));
    // A plunge and a spray that outlast the dry snap, and never a whine.
    assert!(water.len() > 5 * concrete.len());
    assert!(power(&water[2_400..]) > 1e-5);
    assert_eq!(strike(8, true), water);
}

#[test]
fn first_person_weight_blends_with_camera_distance() {
    use crate::dsp::shape::first_person_weight;
    for (mine, dist, want) in [
        (true, 0.0, 1.0),
        (true, 0.89, 1.0),
        (true, 1.2, 0.5),
        (true, 1.5, 0.0),
        (true, 4.0, 0.0),
        (false, 0.0, 0.0),
        (false, 1.2, 0.0),
    ] {
        let got = first_person_weight(mine, dist);
        assert!((got - want).abs() < 1e-4, "{mine} {dist}: {got}");
    }
}

#[test]
fn only_the_players_close_shot_gains_presence() {
    let Some(_) = require_sounds_dir() else {
        return;
    };
    let mut cfg = BgsConfig::default();
    for key in ["echo", "reverb", "tail", "distant", "ground_echo"] {
        assert!(cfg.apply(key, "0"));
    }
    let play = |mine: bool, dist: f32| {
        let shot = ShotEvent {
            mine,
            ..shot_at(Vec3::new(0.0, dist, 0.0))
        };
        render_shot(&cfg, shot, &outdoor())
    };
    let [first, middle, third] = [0.5, 1.2, 2.0].map(|d| play(true, d));
    assert_eq!(third, play(true, 3.0));
    assert!(brightness(&first) > brightness(&middle));
    assert!(brightness(&middle) > brightness(&third));
    assert!(first.iter().flatten().all(|x| x.abs() <= 1.0));
    // Another shooter only arrives later from further off.
    let (close, far) = (play(false, 0.5), play(false, 1.4));
    let lag = delay_samples(1.4) - delay_samples(0.5);
    assert!(
        close[..48_000]
            .iter()
            .zip(&far[lag..])
            .all(|(a, b)| (a[0] - b[0]).abs() < 1e-5 && (a[1] - b[1]).abs() < 1e-5)
    );
}

#[test]
fn ducking_ramps_each_stream_without_a_step() {
    use crate::ducking::{DuckGain, apu_tap, publish};
    static DUCK: DuckGain = DuckGain::new();
    let user = &raw const DUCK as usize;
    let tap = |stream: u32| {
        let mut buf = [1.0_f32; 256];
        // SAFETY: a live static and 128 stereo frames.
        unsafe { apu_tap(user, stream, 2, buf.as_mut_ptr(), 128) };
        buf.as_chunks::<2>().0.to_vec()
    };
    for stream in [3, 4] {
        assert!(tap(stream).iter().all(|f| *f == [1.0; 2]));
    }
    publish(&DUCK, 0.5);
    for stream in [3, 4] {
        let out = tap(stream);
        assert!(out.iter().all(|f| f[0] == f[1]));
        let mut previous = 1.0;
        for frame in &out[..64] {
            let step = previous - frame[0];
            assert!((step - 0.5 / 64.0).abs() < 1e-5, "{stream}: {step}");
            previous = frame[0];
        }
        assert!(out[63..].iter().all(|f| *f == [0.5; 2]));
        assert!(tap(stream).iter().all(|f| *f == [0.5; 2]));
    }
    publish(&DUCK, 1.0);
    let out = tap(3);
    assert!(out[0][0] < 0.52 && out[63] == [1.0; 2]);
}

/// A complete pack of constant `level` clips.
fn write_pack(dir: &Path, level: i16) {
    std::fs::create_dir_all(dir).unwrap();
    let data: Vec<u8> = std::iter::repeat_n(level.to_le_bytes(), 64)
        .flatten()
        .collect();
    let mut wav = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0".to_vec();
    wav.extend(48_000_u32.to_le_bytes());
    wav.extend(96_000_u32.to_le_bytes());
    wav.extend(b"\x02\0\x10\0data");
    wav.extend((data.len() as u32).to_le_bytes());
    wav.extend(data);
    for pack in PACKS {
        for suffix in ["shot1", "shot2", "shot3", "shot4", "tail"] {
            std::fs::write(dir.join(format!("{pack}_{suffix}.wav")), &wav).unwrap();
        }
    }
}

#[test]
fn partial_packs_fall_back_to_the_shipped_default_and_ini_names_one() {
    use crate::assets::sound_roots;
    let base = scratch("fallback");
    let (data, shipped) = (base.join("data"), base.join("mod"));
    write_pack(&shipped.join("sounds/default"), 8_192);
    write_pack(&data.join("sounds/other"), 4_096);
    std::fs::create_dir_all(data.join("sounds/default")).unwrap();
    std::fs::write(data.join("sounds/default/pistol_A_shot1.wav"), b"").unwrap();
    let mod_dir = shipped.to_str().unwrap();
    let roots = sound_roots(data.to_str().unwrap(), mod_dir);

    let mut core = Core::default();
    let sample = |core: &Core| {
        core.assets
            .as_ref()
            .unwrap()
            .pack("pistol_A")
            .unwrap()
            .shots[0][0]
    };
    let mut errors = Vec::new();
    let mut switch = |core: &mut Core, name: &str| {
        errors.clear();
        let loaded = core.switch_pack(&roots, mod_dir, name, &mut errors);
        (loaded.unwrap(), errors.len())
    };

    // The menu on `default` defers to the name in the ini; any other choice wins.
    let pack_for = |menu: &str, ini: &str| {
        let values = Values {
            params: Vec::new(),
            pistol_level: 1.0,
            pack: menu.into(),
        };
        settings::build_config(&values, &[ini.to_owned()])
            .0
            .sound_pack
    };
    assert_eq!(pack_for("default", ""), "default");
    assert_eq!(pack_for("menu", "sound_pack = other"), "menu");
    let named = pack_for("default", "sound_pack = other");
    assert_eq!(named, "other");

    assert_eq!(switch(&mut core, &named), ("other".into(), 0));
    assert_eq!(sample(&core), 0.125);
    for partial in ["default", "missing"] {
        assert_eq!(switch(&mut core, &named), ("other".into(), 0));
        assert_eq!(switch(&mut core, partial), ("default".into(), 1));
        assert_eq!(sample(&core), 0.25);
    }
    std::fs::remove_dir_all(base).unwrap();
}

#[test]
fn build_material_hashes_map_to_their_rows() {
    for (hash, row) in [
        (0xD4FA_C01D, 7), // TERRAIN_DIRT_LOOSE
        (0x981F_CAAE, 1), // STRUCT_FIBREGLASS
        (0xAB89_9303, 2), // VEG_TREE_TRUNK
        (0x0FBC_9F9C, 2), // WOOD_LATTICE
        (0x8286_2010, 3), // METAL_SOLID_GENERIC
        (0x32AC_1732, 3), // METAL_RAILING
        (0x88B1_A710, 3), // VEH_BODY_METAL
        (0x5036_311A, 4), // GLASS_CLEAR
        (0xCC01_935D, 5), // TERRAIN_LEAVES
        (0x186F_FEE3, 6), // TERRAIN_CORAL
        (0xE4DF_46D5, 0), // DEFAULT
        (0x0000_0000, 0),
        (0xFFFF_FFFF, 0),
    ] {
        assert_eq!(material_index(hash), row, "0x{hash:08X}");
    }
}

#[test]
fn loose_dirt_thuds_where_metal_ricochets() {
    use crate::dsp::filters::Rng;
    use crate::dsp::shape::{impact, ricochet_chance};
    let (dirt, metal) = (material_index(0xD4FA_C01D), material_index(0x8286_2010));
    assert_eq!(ricochet_chance(dirt), 0.0);
    assert!(ricochet_chance(metal) > 0.15 && ricochet_chance(metal) <= 0.30);
    let dirt = impact(dirt, false, &mut Rng(7));
    let metal = impact(metal, true, &mut Rng(7));
    assert!(dirt.len() <= 1_200 && metal.len() >= 4_500);
    assert!(power(&metal[2_400..]) > 5e-3);
}

#[test]
fn data_dir_packs_override_mod_dir_packs() {
    use crate::assets::{list_packs, pack_root, sound_roots};
    let base = scratch("roots");
    let (data, shipped) = (base.join("data"), base.join("mod"));
    let roots = sound_roots(data.to_str().unwrap(), shipped.to_str().unwrap());
    assert_eq!(roots, [data.join("sounds"), shipped.join("sounds")]);
    assert_eq!(sound_roots("", "m"), [Path::new("m").join("sounds")]);
    let add = |root: &Path, file: &str| {
        let path = root.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"").unwrap();
    };
    for file in [
        "default/a.wav",
        "both/a.wav",
        "shipped/a.wav",
        "hollow/a.wav",
    ] {
        add(&roots[1], file);
    }
    // A missing data root changes nothing.
    assert_eq!(list_packs(&roots), ["default", "both", "hollow", "shipped"]);
    assert_eq!(pack_root(&roots, "default"), Some(roots[1].as_path()));

    for file in ["both/a.wav", "mine/a.wav", "hollow/readme.txt"] {
        add(&roots[0], file);
    }
    assert_eq!(
        list_packs(&roots),
        ["default", "both", "hollow", "mine", "shipped"]
    );
    for (name, root) in [
        ("both", 0),
        ("mine", 0),
        ("shipped", 1),
        ("hollow", 1),
        ("default", 1),
    ] {
        assert_eq!(
            pack_root(&roots, name),
            Some(roots[root].as_path()),
            "{name}"
        );
    }
    // Loose files are a flat `default` layout.
    add(&roots[0], "a.wav");
    assert_eq!(pack_root(&roots, "default"), Some(roots[0].as_path()));
    std::fs::remove_dir_all(base).unwrap();
}

//! 48 kHz stereo mixer. Each event is shaped once into a buffer and scheduled at a sample-exact
//! start time; the reverb bus and master section run per block.

pub(crate) mod filters;
pub(crate) mod shape;
pub(crate) mod space;
mod stream;

use std::collections::VecDeque;
use std::f32::consts::TAU;

use crate::acoustics::{self, EnvironmentProfile, Vec3};
use crate::assets::Pack;
use crate::config::{BgsConfig, Param};
use crate::ducking::DuckEnvelope;
use crate::weapons::{self, WeaponClass};
use filters::{FS, Rng, db, high_shelf, lowpass, lowpass_many, peaking, smoothstep};
use space::{Hrtf, IrKey};
use stream::{Rumble, Source, Tail};

pub(crate) use filters::LowShelf;
pub use filters::OnePole;

/// Per-class tail level from the `BodyParams` table.
pub(crate) fn cat_tail_scale(class: WeaponClass) -> f32 {
    shape::body_params(class).cat_tail_scale
}

pub const MAX_VOICES: usize = 96;
/// BGS's voice gain ahead of the limiter (`0x1800532ab`).
const OG_VOICE_GAIN: f32 = 0.6;
/// Headroom for the `Enhanced` master, so small rooms do not blast past `OG`.
const ENHANCED_VOICE_GAIN: f32 = 0.78;

#[derive(Clone, Copy, Debug, Default)]
pub struct Listener {
    pub pos: Vec3,
    /// GTA heading convention in radians: 0 faces +y, positive turns left.
    pub yaw_rad: f32,
}

impl Listener {
    /// -1 (hard left) to 1 (hard right).
    pub fn lateral(&self, source: Vec3) -> f32 {
        self.bearing(source).0
    }

    /// `(lateral, behind)`.
    pub fn bearing(&self, source: Vec3) -> (f32, f32) {
        let (x, y) = (source.x - self.pos.x, source.y - self.pos.y);
        let len = x.hypot(y);
        if len < 0.5 {
            return (0.0, 0.0);
        }
        let (sin, cos) = self.yaw_rad.sin_cos();
        let lat = ((x * cos + y * sin) / len).clamp(-1.0, 1.0);
        let front = (y * cos - x * sin) / len;
        (lat, (-front).clamp(0.0, 1.0))
    }

    fn head(&self, source: Vec3) -> Hrtf {
        let (lat, behind) = self.bearing(source);
        Hrtf::new(lat, behind, 1.0)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ShotEvent {
    pub weapon_hash: u32,
    pub shooter: Vec3,
    pub mine: bool,
    pub suppressed: bool,
    pub underwater: bool,
    /// Script time scale when fired; below 1 stretches and pitches the shot down.
    pub time_scale: f32,
    /// How closed the listener's vehicle cabin is, 0 (open air) to 1.
    pub cabin_seal: f32,
}

impl Default for ShotEvent {
    fn default() -> Self {
        Self {
            weapon_hash: 0,
            shooter: Vec3::default(),
            mine: false,
            suppressed: false,
            underwater: false,
            time_scale: 1.0,
            cabin_seal: 0.0,
        }
    }
}

pub fn sanitize_time_scale(x: f32) -> f32 {
    if x.is_finite() && x > 0.0 {
        x.clamp(0.25, 1.0)
    } else {
        1.0
    }
}

/// Exterior shots heard through a fully sealed cabin.
const CABIN_CUTOFF_HZ: f32 = 1_800.0;
const CABIN_LOSS_DB: f32 = -8.0;

/// The player's own shot inside the cabin: pressure boom and a short boxy slap.
fn cabin_boom(buf: &mut [f32], seal: f32) {
    peaking(buf, 185.0, 1.3, 9.0 * seal);
    let mut slap = buf.to_vec();
    lowpass(&mut slap, 2_600.0);
    for (delay, gain) in [(250, 0.42), (590, 0.28)] {
        for (x, s) in buf.iter_mut().skip(delay).zip(&slap) {
            *x += s * gain * seal;
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct BulletEvent {
    pub closest_point: Vec3,
    /// Muzzle to closest point.
    pub travel_m: f32,
    pub speed_mps: f32,
}

/// Farthest audible impact.
const IMPACT_MAX_M: f32 = 40.0;

/// A bullet striking a surface.
#[derive(Clone, Copy, Debug)]
pub struct ImpactEvent {
    pub pos: Vec3,
    /// Row of [`acoustics::MATERIALS`].
    pub material: u8,
    pub speed_mps: f32,
    pub cabin_seal: f32,
    pub time_scale: f32,
}

struct Voice {
    start: u64,
    source: Source,
    priority: u8,
    ringing: bool,
}

impl Voice {
    fn end(&self) -> u64 {
        self.start.saturating_add(self.source.len() as u64)
    }
}

/// Voice priorities: the last to be stolen is the highest.
const ECHO: u8 = 0;
const TAIL: u8 = 1;
const BLAST: u8 = 2;
/// Ear-ringing fade when a new shot restarts the tone.
const RING_FADE: usize = 480;
/// Dry signal that excites the reflections, and its fade-out.
const ECHO_INPUT: usize = 14_400;
const ECHO_FADE: usize = 1_440;
const IR_CACHE: usize = 8;

pub struct DspEngine {
    clock: u64,
    voices: Vec<Voice>,
    /// Reverb bus; the front is the frame at `clock`.
    wet: VecDeque<[f32; 2]>,
    irs: Vec<(IrKey, Vec<[f32; 2]>)>,
    /// Boxed to keep the engine small inside `Sink`.
    bass: Box<[LowShelf; 2]>,
    /// Peak limiter gain.
    limiter: f32,
    rng: Rng,
    round_robin: u32,
    volume: f32,
    volume_now: f32,
    /// Something has been rendered since the engine was last idle.
    sounding: bool,
    width: f32,
    /// Master order: `false` is BGS's, `true` puts the volume ahead of a single clipper.
    enhanced: bool,
    duck: DuckEnvelope,
    duck_gain: f32,
}

impl Default for DspEngine {
    fn default() -> Self {
        let cfg = BgsConfig::default();
        let volume = cfg.get(Param::Volume);
        Self {
            clock: 0,
            voices: Vec::new(),
            wet: VecDeque::new(),
            irs: Vec::new(),
            bass: Box::new([LowShelf::new(cfg.get(Param::BassDb)); 2]),
            limiter: 1.0,
            rng: Rng(0x9E37_79B9),
            round_robin: 0,
            volume,
            volume_now: volume,
            sounding: false,
            width: 1.0,
            enhanced: false,
            duck: DuckEnvelope::default(),
            duck_gain: 1.0,
        }
    }
}

impl DspEngine {
    pub fn is_active(&self) -> bool {
        !self.voices.is_empty() || !self.wet.is_empty() || self.duck.is_active()
    }

    pub fn voice_count(&self) -> usize {
        self.voices.len()
    }

    /// Drops all pending audio.
    pub fn reset(&mut self) {
        self.voices.clear();
        self.wet.clear();
        // Coefficients follow the last master settings; only the state is dropped.
        self.bass.iter_mut().for_each(LowShelf::clear);
        self.limiter = 1.0;
        self.sounding = false;
        self.volume_now = self.volume;
        self.duck.clear();
        self.duck_gain = 1.0;
    }

    /// Ducking gain for the title's mix as of the last rendered block.
    pub fn duck_gain(&self) -> f32 {
        self.duck_gain
    }

    pub fn set_master(&mut self, cfg: &BgsConfig) {
        self.volume = cfg.get(Param::Volume);
        // Nothing audible yet: no ramp is needed.
        if !self.sounding {
            self.volume_now = self.volume;
        }
        self.bass
            .iter_mut()
            .for_each(|b| b.set_gain(cfg.get(Param::BassDb)));
        self.width = cfg.get(Param::StereoWidth);
        self.enhanced = cfg.flag(Param::AcousticProfile);
        if cfg.get(Param::MixDucking) <= 0.0 {
            self.duck.clear();
            self.duck_gain = 1.0;
        }
    }

    /// False when the voice was not scheduled.
    fn push(&mut self, delay: usize, frames: Vec<[f32; 2]>, priority: u8) -> bool {
        self.schedule(delay, Source::Buffer(frames), priority)
    }

    fn schedule(&mut self, delay: usize, source: Source, priority: u8) -> bool {
        if source.len() == 0 {
            return false;
        }
        if self.voices.len() >= MAX_VOICES {
            // Steal the least important voice, closest to finishing first. A newcomer less
            // important than all of them is dropped instead.
            let victim = (0..self.voices.len())
                .min_by_key(|&i| (self.voices[i].priority, self.voices[i].end()));
            match victim {
                Some(i) if self.voices[i].priority <= priority => {
                    self.voices.swap_remove(i);
                }
                _ => return false,
            }
        }
        let start = self.clock.saturating_add(delay as u64);
        self.voices.push(Voice {
            start,
            source,
            priority,
            ringing: false,
        });
        true
    }

    /// BGS's gunshot synthesis on one clip, before any distance processing.
    pub(crate) fn shape(
        &mut self,
        clip: &[f32],
        cfg: &BgsConfig,
        class: WeaponClass,
        shot: &ShotEvent,
    ) -> Vec<f32> {
        let p = |param| cfg.value_for(param, class, shot.weapon_hash);
        let sup = shot.suppressed;
        let settings = shape::Shaping {
            suppressed: sup,
            // `shot` drives the punch stage and gas layer either way; `suppressed_volume`
            // scales the finished voice (`0x180052ce0`).
            dry_gain: p(Param::Shot),
            thump: p(if sup {
                Param::SuppressedThump
            } else {
                Param::Thump
            }),
            punch: p(Param::Punch),
            snap: p(Param::Snap),
            treble_db: p(if sup {
                Param::SuppressedTreble
            } else {
                Param::Treble
            }),
            gas: p(Param::SuppressedGas),
            body: p(Param::SuppressedBody),
            warmth: p(Param::Warmth),
        };
        let out = shape::dry_shot(clip, class, &settings, &mut self.rng);
        // Stretching the finished shot scales clip, thump and noise layers alike.
        shape::stretch(out, sanitize_time_scale(shot.time_scale))
    }

    /// Schedules muzzle blast, reflections, reverb, tail and distant rumble for one shot.
    pub fn trigger_shot(
        &mut self,
        pack: &Pack,
        cfg: &BgsConfig,
        shot: &ShotEvent,
        listener: &Listener,
        env: &EnvironmentProfile,
    ) {
        if !cfg.flag(Param::Enabled)
            || (!shot.mine && !cfg.flag(Param::NpcShots))
            || !listener.yaw_rad.is_finite()
        {
            return;
        }
        self.set_master(cfg);
        let class = weapons::resolve(shot.weapon_hash).class;
        let p = |param| cfg.value_for(param, class, shot.weapon_hash);
        let dist = shot.shooter.distance(listener.pos);
        let gain = acoustics::distance_gain_with_rolloff(
            dist,
            p(Param::DistanceRolloff),
            p(Param::MaxDistance),
        );
        if !gain.is_finite() || gain <= 0.0 {
            return;
        }
        let walls = p(Param::MuffleWalls);
        let wall_gain = db(env.wall_transmission_db * walls);
        let wall_hz = if walls > 0.0 {
            (env.wall_cutoff_hz / walls).min(acoustics::OPEN_CUTOFF_HZ)
        } else {
            acoustics::OPEN_CUTOFF_HZ
        };
        let air = acoustics::air_absorption_cutoff_hz(dist, p(Param::MuffleDistance));
        let mut cutoff = acoustics::combined_cutoff_hz(air, wall_hz, shot.underwater);
        let seal = if cfg.flag(Param::VehicleAcoustics) && shot.cabin_seal > 0.1 {
            shot.cabin_seal.min(1.0)
        } else {
            0.0
        };
        let mut cabin_gain = 1.0;
        if seal > 0.0 && !shot.mine {
            // Geometric interpolation: even steps in pitch as glass breaks.
            cutoff *= (cutoff.min(CABIN_CUTOFF_HZ) / cutoff).powf(seal);
            cabin_gain = db(CABIN_LOSS_DB * seal);
        }
        let time_scale = sanitize_time_scale(shot.time_scale);
        // The player's own muzzle is centred and instant: the third-person camera sits over the
        // right shoulder, so its offset would otherwise pan and lag every shot.
        let (delay, (lateral, behind), head) = if shot.mine {
            (0, (0.0, 0.0), Hrtf::new(0.0, 0.0, 0.0))
        } else {
            (
                acoustics::delay_samples_at(dist, p(Param::SpeedOfSound), 48_000),
                listener.bearing(shot.shooter),
                listener.head(shot.shooter),
            )
        };
        // Half the sphere looks at the ground, so a flat open field scores 0.5.
        let sky = (2.0 * env.openness).min(1.0);

        let variant =
            self.round_robin.wrapping_add(self.rng.next() % 2) as usize % pack.shots.len();
        self.round_robin = self.round_robin.wrapping_add(1);
        let mut direct = self.shape(&pack.shots[variant], cfg, class, shot);
        // The player's action sits by the ear in first person.
        let near = shape::first_person_weight(shot.mine, dist);
        let action = p(Param::MechanicalAction)
            * (p(Param::Shot) / 2.0).min(1.5)
            * (1.0 + shape::NEAR_ACTION_BOOST * near);
        if action > 0.0 {
            let recorded = pack.mech.as_deref();
            shape::add_action(
                &mut direct,
                recorded,
                class,
                shot.suppressed,
                action,
                time_scale,
            );
        }
        // Room for the filters to ring out.
        direct.resize(direct.len() + 960, 0.0);
        if near > 0.0 {
            high_shelf(
                &mut direct,
                shape::NEAR_SHELF_HZ,
                shape::NEAR_SHELF_DB * near,
            );
        }
        lowpass(&mut direct, cutoff);
        // Reflections and reverb are fed from `direct`, so they inherit this.
        let voice_scale = if shot.suppressed {
            p(Param::SuppressedVolume)
        } else {
            1.0
        };
        let level = gain * wall_gain * voice_scale * cabin_gain;
        direct.iter_mut().for_each(|x| *x *= level);
        // What leaks out to walls and reverb: the shot before the cabin colors it.
        let exterior = (seal > 0.0 && shot.mine).then(|| {
            let leak = 1.0 - 0.35 * seal;
            let outside: Vec<f32> = direct.iter().map(|x| x * leak).collect();
            cabin_boom(&mut direct, seal);
            outside
        });
        // Loud and close: full within 4 m, gone by 30 m.
        let proximity = if shot.mine {
            1.0
        } else {
            (1.0 - (dist - 4.0) / 26.0).clamp(0.0, 1.0)
        };
        let loudness =
            proximity * wall_gain.min(1.0) * cabin_gain * if shot.suppressed { 0.35 } else { 1.0 };
        let at = self.clock.saturating_add(delay as u64);
        self.duck
            .hit(at, loudness, env.indoor, cfg.get(Param::MixDucking));
        self.push(delay, head.render(&direct), BLAST);
        let exterior = exterior.unwrap_or(direct);

        self.reflect(cfg, shot, listener, env, &exterior, dist, delay);

        let reverb = p(Param::Reverb);
        if reverb > 0.0
            && let Some(key) =
                IrKey::new(env, p(Param::ReverbLength), dist, cutoff, lateral, behind)
        {
            // Openness-shaped send, capped at 2.0 indoors and 1.3 in the open.
            let t = smoothstep(sky);
            let cap = 2.0 - 0.7 * t;
            let energy = exterior.iter().map(|x| x * x).sum::<f32>().sqrt();
            self.add_reverb(key, delay, energy * reverb * 0.11 * cap * (1.0 - 0.8 * t));
        }

        // The tail falls off more slowly than the blast, so it dominates at range.
        // Without `Param::Tail`, which mutes the direct tail but not the distant rumble.
        let base_tail_gain =
            5.0 * gain.powf(0.65) * wall_gain * (0.45 + 0.55 * sky) * voice_scale * cabin_gain;
        if base_tail_gain > 1e-5 {
            // Echoes travel further than the direct sound, so they are muffled more.
            let far_cutoff = (cutoff / (1.0 + 0.3 * p(Param::MuffleEchoes))).max(120.0);
            self.push_tail(
                pack,
                cfg,
                shot,
                env,
                base_tail_gain,
                far_cutoff,
                lateral,
                dist,
                delay,
            );
        }

        if cfg.flag(Param::EarRinging) && env.indoor && dist < 6.0 && !shot.suppressed {
            self.ring();
        }
    }

    /// Wall and ground reflections: air/bounce low-pass, velvet scatter, then the head model.
    #[allow(clippy::too_many_arguments)]
    fn reflect(
        &mut self,
        cfg: &BgsConfig,
        shot: &ShotEvent,
        listener: &Listener,
        env: &EnvironmentProfile,
        direct: &[f32],
        dist: f32,
        delay: usize,
    ) {
        let class = weapons::resolve(shot.weapon_hash).class;
        let p = |param| cfg.value_for(param, class, shot.weapon_hash);
        let speed = p(Param::SpeedOfSound);
        let muffle = p(Param::MuffleEchoes);
        let mut input = direct[..direct.len().min(ECHO_INPUT)].to_vec();
        input
            .iter_mut()
            .rev()
            .take(ECHO_FADE)
            .enumerate()
            .for_each(|(i, x)| *x *= i as f32 / ECHO_FADE as f32);
        // `(gain, cutoff)` to a scaled and air-filtered copy of the input.
        let bounced = |gain: f32, path: f32, bounce: u8| {
            let x: Vec<f32> = input.iter().map(|&x| x * gain).collect();
            (x, space::echo_cutoff_hz(path, bounce, muffle))
        };
        let scatter = |x: &[f32], bounce: u8, material: u8, seed: u32| {
            let scatter =
                acoustics::MATERIALS[usize::from(material).min(acoustics::MATERIALS.len() - 1)][4];
            space::velvet(x, 0.003 + f32::from(bounce) * 0.0015, scatter, seed)
        };

        let echo = p(Param::Echo);
        let audible = env
            .mirrors
            .iter()
            .enumerate()
            .filter_map(|(index, mirror)| {
                let gain = 0.2 * mirror.gain * echo * space::close_wall_damping(mirror.dist_m);
                (!gain.is_nan() && gain > 1e-3).then_some((index, mirror, gain))
            });
        let mut filtered: Vec<(Vec<f32>, f32)> = audible
            .clone()
            .map(|(_, mirror, gain)| bounced(gain, mirror.dist_m, mirror.bounce))
            .collect();
        lowpass_many(&mut filtered);

        let mut bus = Vec::new();
        for ((index, mirror, _), (x, _)) in audible.zip(&filtered) {
            let wet = scatter(x, mirror.bounce, mirror.material, index as u32);
            let at = acoustics::delay_samples_at(mirror.dist_m - dist, speed, 48_000);
            let wall = listener.pos + mirror.dir.scale(mirror.dist_m.max(1.0));
            listener
                .head(wall)
                .mix(wet.into_iter(), &mut bus, at.min(5 * 48_000));
        }
        self.push(delay, bus, ECHO);

        // Ground bounce: source 1.5 m and ears 1.7 m above the surface.
        // `0x18001e789`: a suppressed shot's ground bounce is halved.
        let suppression = if shot.suppressed { 0.5 } else { 1.0 };
        let ground = p(Param::GroundEcho) * (2.0 * env.openness).min(1.0) * suppression;
        if ground > 0.0 {
            let height = env.ground_hit_m.unwrap_or(1.5);
            let extra = dist.hypot(height + 1.7) - dist.hypot(height - 1.7);
            let (mut x, cutoff) = bounced(ground, dist + extra, 1);
            lowpass(&mut x, cutoff);
            let wet = scatter(&x, 1, 6, 99);
            let at = delay.saturating_add(acoustics::delay_samples_at(extra, speed, 48_000));
            let head = if shot.mine {
                Hrtf::new(0.0, 0.0, 0.0)
            } else {
                listener.head(shot.shooter)
            };
            self.push(at, head.render(&wet), ECHO);
        }
    }

    /// Adds a cached impulse response to the reverb bus, building it on a miss.
    fn add_reverb(&mut self, key: IrKey, delay: usize, gain: f32) {
        // Arrivals past 10 s are beyond `max_distance`.
        let delay = delay.min(10 * 48_000);
        let found = self.irs.iter().position(|(k, _)| *k == key);
        let index = found.unwrap_or_else(|| {
            if self.irs.len() >= IR_CACHE {
                self.irs.remove(0);
            }
            self.irs.push((key, key.build()));
            self.irs.len() - 1
        });
        let ir = &self.irs[index].1;
        if self.wet.len() < delay + ir.len() {
            self.wet.resize(delay + ir.len(), [0.0; 2]);
        }
        // The ring buffer's two halves as plain slices, which the compiler can vectorize.
        let (front, back) = self.wet.as_mut_slices();
        let split = ir.len().min(front.len().saturating_sub(delay));
        let back_at = delay.saturating_sub(front.len());
        let start = delay.min(front.len());
        let front = &mut front[start..];
        for (out, ir) in [(front, &ir[..split]), (&mut back[back_at..], &ir[split..])] {
            for (o, x) in out.iter_mut().zip(ir) {
                o[0] += x[0] * gain;
                o[1] += x[1] * gain;
            }
        }
    }

    /// The recorded tail and, in the open, one dark rumble off the horizon.
    #[allow(clippy::too_many_arguments)]
    fn push_tail(
        &mut self,
        pack: &Pack,
        cfg: &BgsConfig,
        shot: &ShotEvent,
        env: &EnvironmentProfile,
        base_tail_gain: f32,
        echo_cutoff: f32,
        lateral: f32,
        dist: f32,
        delay: usize,
    ) {
        let class = weapons::resolve(shot.weapon_hash).class;
        let p = |param| cfg.value_for(param, class, shot.weapon_hash);
        let pan = [1.0 - 0.3 * lateral.max(0.0), 1.0 + 0.3 * lateral.min(0.0)];
        // Filtered while it plays: a tail is over two seconds of stereo.
        let rate = sanitize_time_scale(shot.time_scale);
        let tail = Tail::new(&pack.tail, base_tail_gain, echo_cutoff, pan, rate);

        let distant = 0.10
            * p(Param::Distant)
            * (2.0 * env.openness).min(1.0)
            * (0.5 + 0.5 * (dist / 120.0).clamp(0.0, 1.0));
        if distant > 1e-4 {
            let rumble = Rumble::new(tail.clone(), distant, (0.35 * echo_cutoff).min(900.0));
            // 400 ms at the default `distant_length` of 8.
            let at = delay.saturating_add((0.05 * p(Param::DistantLength) * FS) as usize);
            self.schedule(at, Source::Rumble(rumble), ECHO);
        }
        let direct = p(Param::Tail);
        if base_tail_gain * direct > 1e-5 {
            self.schedule(delay, Source::Tail(tail, direct), TAIL);
        }
    }

    /// Restarts rather than stacks, so full-auto fire cannot build up the tone.
    fn ring(&mut self) {
        // Fade the old tone from where it is playing; cutting it would click.
        for voice in self.voices.iter_mut().filter(|v| v.ringing) {
            let Source::Buffer(frames) = &mut voice.source else {
                continue;
            };
            let from = (self.clock.saturating_sub(voice.start) as usize).min(frames.len());
            let keep = (frames.len() - from).min(RING_FADE);
            frames.truncate(from + keep);
            for (i, frame) in frames[from..].iter_mut().enumerate() {
                let gain = (keep - i) as f32 / keep as f32;
                frame.iter_mut().for_each(|x| *x *= gain);
            }
            voice.ringing = false;
        }
        let frames = (0..72_000)
            .map(|i| {
                let t = i as f32 / FS;
                let env = (t / 0.05).min(1.0) * (-t / 0.45).exp() * (1.0 - t / 1.5);
                [0.025 * env * (TAU * 6_200.0 * t).sin(); 2]
            })
            .collect();
        if self.push(0, frames, TAIL)
            && let Some(voice) = self.voices.last_mut()
        {
            voice.ringing = true;
        }
    }

    /// Supersonic N-wave crack, or a Doppler whoosh for any bullet passing within 15 m.
    pub fn trigger_bullet(&mut self, cfg: &BgsConfig, bullet: &BulletEvent, listener: &Listener) {
        if !cfg.flag(Param::Enabled) || !listener.yaw_rad.is_finite() {
            return;
        }
        self.set_master(cfg);
        let miss = bullet.closest_point.distance(listener.pos);
        let speed = cfg.get(Param::SpeedOfSound);
        if !miss.is_finite()
            || !bullet.travel_m.is_finite()
            || !bullet.speed_mps.is_finite()
            || miss > 40.0
        {
            return;
        }
        let flight = bullet.travel_m.max(0.0) / bullet.speed_mps.max(50.0);
        let arrival = (((flight + miss / speed) * FS).round() as usize).min((10.0 * FS) as usize);
        let head = listener.head(bullet.closest_point);

        if bullet.speed_mps > speed {
            let level = 0.9 * cfg.get(Param::Crack) / (1.0 + miss / 5.0).powf(0.75);
            let wave = (0.00025 * FS * (1.0 + miss / 20.0)) as usize;
            let body = cfg.get(Param::CrackBody);
            let mut lp = OnePole::new(3_500.0);
            let mut buf: Vec<f32> = (0..wave + 1_440)
                .map(|i| {
                    let n = if i < wave {
                        1.0 - 2.0 * i as f32 / wave as f32
                    } else {
                        0.0
                    };
                    let t = i as f32 / FS;
                    n + 0.35 * body * lp.low(self.rng.noise()) * (-t / 0.006).exp()
                })
                .collect();
            high_shelf(&mut buf, 5_000.0, cfg.get(Param::CrackTreble));
            buf.iter_mut().for_each(|x| *x *= level);
            self.push(arrival, head.render(&buf), BLAST);
        }

        let air = 0.5 * cfg.get(Param::BulletAir) / (1.0 + miss);
        if miss <= 15.0 && air > 0.0 {
            let len = 7_200;
            let (mut high, mut low) = (0.0, 0.0);
            let whoosh: Vec<f32> = (0..len)
                .map(|i| {
                    let t = i as f32 / len as f32;
                    // Band centre sweeps down as the bullet passes.
                    let centre = 2_500.0 - 1_900.0 * t;
                    let noise = self.rng.noise();
                    high += (1.0 - (-TAU * centre * 1.5 / FS).exp()) * (noise - high);
                    low += (1.0 - (-TAU * centre * 0.5 / FS).exp()) * (noise - low);
                    air * (high - low) * (std::f32::consts::PI * t).sin().powi(2)
                })
                .collect();
            self.push(arrival.saturating_sub(len / 2), head.render(&whoosh), TAIL);
        }
    }

    /// Impact snap and, on hard surfaces, sometimes a ricochet.
    pub fn trigger_impact(&mut self, cfg: &BgsConfig, impact: &ImpactEvent, listener: &Listener) {
        let amount = cfg.get(Param::Impacts);
        if !cfg.flag(Param::Enabled) || amount <= 0.0 {
            return;
        }
        let dist = impact.pos.distance(listener.pos);
        let yaw = listener.yaw_rad;
        if !dist.is_finite() || !yaw.is_finite() || dist > IMPACT_MAX_M {
            return;
        }
        self.set_master(cfg);
        // Faster rounds hit harder; an unknown speed counts as a typical one.
        let speed = if impact.speed_mps.is_finite() {
            impact.speed_mps
        } else {
            400.0
        };
        let force = (speed / 400.0).clamp(0.6, 1.0);
        let mut level = amount * force * acoustics::distance_gain(dist, IMPACT_MAX_M);
        let mut cutoff = acoustics::air_absorption_cutoff_hz(dist, cfg.get(Param::MuffleDistance));
        let seal = if cfg.flag(Param::VehicleAcoustics) && impact.cabin_seal > 0.1 {
            impact.cabin_seal.min(1.0)
        } else {
            0.0
        };
        if seal > 0.0 {
            cutoff *= (cutoff.min(CABIN_CUTOFF_HZ) / cutoff).powf(seal);
            level *= db(CABIN_LOSS_DB * seal);
        }
        if level.is_nan() || level <= 1e-4 {
            return;
        }
        let ricochet = self.rng.unit() < shape::ricochet_chance(impact.material);
        let mut buf = shape::impact(impact.material, ricochet, &mut self.rng);
        buf.resize(buf.len() + 480, 0.0);
        // Filter after the stretch, so slow motion does not drag the cutoff down with it.
        let mut buf = shape::stretch(buf, sanitize_time_scale(impact.time_scale));
        lowpass(&mut buf, cutoff);
        buf.iter_mut().for_each(|x| *x *= level);
        let delay = acoustics::delay_samples_at(dist, cfg.get(Param::SpeedOfSound), 48_000);
        self.push(delay, listener.head(impact.pos).render(&buf), TAIL);
    }

    fn widen(&self, frame: [f32; 2]) -> [f32; 2] {
        let mid = 0.5 * (frame[0] + frame[1]);
        let side = 0.5 * (frame[0] - frame[1]) * self.width;
        [mid + side, mid - side]
    }

    fn shelve(&mut self, mut frame: [f32; 2]) -> [f32; 2] {
        for (x, shelf) in frame.iter_mut().zip(self.bass.iter_mut()) {
            *x = shelf.process(*x);
        }
        frame
    }

    fn limit_and_clip(&mut self, frame: [f32; 2]) -> [f32; 2] {
        let gain = limit(&mut self.limiter, frame[0].abs().max(frame[1].abs()));
        soft_clip(frame.map(|x| x * gain))
    }

    /// `0x180052600` -> `0x180047230`: 0.6 voice gain, limiter, clipper, bass shelf, volume,
    /// clipper.
    fn master_og(&mut self, frame: [f32; 2]) -> [f32; 2] {
        let voiced = self.widen(frame).map(|x| x * OG_VOICE_GAIN);
        let dense = self.limit_and_clip(voiced);
        let volume = self.volume_now;
        soft_clip(self.shelve(dense).map(|x| x * volume))
    }

    /// Volume ahead of the only clipper: more close-shot headroom and distance contrast.
    fn master_enhanced(&mut self, frame: [f32; 2]) -> [f32; 2] {
        let shelved = self.shelve(frame);
        let volume = self.volume_now;
        let scaled = self
            .widen(shelved)
            .map(|x| x * volume * ENHANCED_VOICE_GAIN);
        self.limit_and_clip(scaled)
    }

    /// Fills interleaved stereo frames.
    pub fn render(&mut self, out: &mut [f32]) {
        let frames = out.len() / 2;
        let start = self.clock;
        let end = start.saturating_add(frames as u64);
        out.fill(0.0);
        if self.is_active() {
            self.sounding = true;
        }
        for voice in &mut self.voices {
            let from = voice.start.max(start);
            let to = voice.end().min(end);
            if from >= to {
                continue;
            }
            let dst = &mut out[2 * (from - start) as usize..2 * (to - start) as usize];
            voice
                .source
                .mix((from - voice.start) as usize, dst.as_chunks_mut::<2>().0);
        }
        self.voices.retain(|v| v.end() > end);

        for frame in out.as_chunks_mut::<2>().0 {
            if let Some(wet) = self.wet.pop_front() {
                frame[0] += wet[0];
                frame[1] += wet[1];
            }
            self.volume_now += (self.volume - self.volume_now) * 0.002;
            *frame = if self.enhanced {
                self.master_enhanced(*frame)
            } else {
                self.master_og(*frame)
            };
        }
        self.clock = end;
        self.duck_gain = self.duck.gain_at(end);
        if !self.is_active() {
            self.sounding = false;
        }
    }
}

/// Instant attack, 0.0002 per sample release, threshold 2.4. Returns the gain to apply.
pub(crate) fn limit(gain: &mut f32, peak: f32) -> f32 {
    let target = if peak > 2.4 { 2.4 / peak } else { 1.0 };
    if *gain <= target {
        *gain += (1.0 - *gain) * 0.0002;
        *gain = gain.min(target);
    } else {
        *gain = target;
    }
    *gain
}

/// Stereo-linked, exact below 0.7 with a tanh knee up to 1.0; non-finite and denormal values
/// become silence.
pub(crate) fn soft_clip(frame: [f32; 2]) -> [f32; 2] {
    let [l, r] = frame.map(|x| {
        if x.is_finite() && x.abs() >= 1e-20 {
            x
        } else {
            0.0
        }
    });
    let peak = l.abs().max(r.abs());
    if peak <= 0.7 {
        return [l, r];
    }
    let gain = (0.7 + 0.3 * ((peak - 0.7) / 0.3).tanh()) / peak;
    [l * gain, r * gain]
}

//! BGS - Better Gun Sounds: native PengVIn audio engine.

pub mod acoustics;
pub mod assets;
pub mod config;
pub mod dsp;
pub mod ducking;
pub mod feeder;
pub mod hooks;
pub mod natives;
pub mod overlay;
pub mod settings;
pub mod weapons;
pub mod world;

#[cfg(test)]
mod tests;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, TryLockError};
use std::time::Instant;

use pengvin_mod::overlay::Overlay;
use pengvin_mod::{Host, LogLevel, NativeMod, declare_mod};

use acoustics::{
    AcousticsCache, EnvironmentProfile, MAX_SYNC_MISSES_PER_TICK, MIN_RAYS,
    NPC_SYNC_MISSES_PER_TICK, RayProbe, RayScene, Vec3, adaptive_ray_count,
};
use assets::AssetBank;
use config::{BgsConfig, Param};
use dsp::{BulletEvent, DspEngine, ImpactEvent, Listener, ShotEvent};
use feeder::{AudioCmd, Feeder};
use hooks::ShotTrigger;
use natives::Snapshot;
use settings::{Requests, SettingsIds, Values};
use world::{Bullet, Ear, World};

/// Host-independent mod state.
#[derive(Default)]
pub struct Core {
    pub config: BgsConfig,
    pub assets: Option<AssetBank>,
    pub cache: AcousticsCache,
    pub sink: Sink,
}

/// Where sounds go. The mixer has exactly one owner, so nothing here is locked.
pub enum Sink {
    /// No audio thread: offline use and before the stream opens.
    Inline(DspEngine),
    /// The audio thread owns the mixer.
    Threaded(Feeder),
}

impl Default for Sink {
    fn default() -> Self {
        Self::Inline(DspEngine::default())
    }
}

impl Core {
    /// The inline mixer, for offline tests.
    #[cfg(test)]
    pub fn engine(&mut self) -> &mut DspEngine {
        match &mut self.sink {
            Sink::Inline(engine) => engine,
            Sink::Threaded(_) => panic!("the audio thread owns the mixer"),
        }
    }

    pub fn voice_count(&self) -> usize {
        match &self.sink {
            Sink::Inline(engine) => engine.voice_count(),
            Sink::Threaded(feeder) => feeder.voice_count(),
        }
    }

    /// Applies the configured master volume, bass and width.
    pub fn set_master(&mut self) {
        match &mut self.sink {
            Sink::Inline(engine) => engine.set_master(&self.config),
            Sink::Threaded(feeder) => {
                feeder.send(AudioCmd::SetMaster {
                    config: self.config.clone(),
                });
            }
        }
    }

    /// Drops all pending audio; false if the audio thread could not be told.
    pub fn reset(&mut self) -> bool {
        match &mut self.sink {
            Sink::Inline(engine) => {
                engine.reset();
                true
            }
            Sink::Threaded(feeder) => feeder.send(AudioCmd::Reset),
        }
    }

    /// Swaps the sound pack; the old one stays on failure.
    pub fn load_pack(&mut self, root: &Path, name: &str) -> Result<(), String> {
        self.assets = Some(AssetBank::load(root, name)?);
        Ok(())
    }

    #[cfg(test)]
    pub fn on_shot(
        &mut self,
        shot: &ShotEvent,
        listener: &Listener,
        interior_id: i32,
        now_s: f64,
        probe: &mut dyn RayProbe,
    ) -> Option<bool> {
        let mut unlimited = u32::MAX;
        self.on_shot_budgeted(shot, listener, interior_id, now_s, probe, &mut unlimited)
    }

    /// `on_shot` that spends `budget` synchronous raycasts on a cache miss. A probe shrinks to
    /// fit; below the minimum the shot gets an open-air profile, which is not cached.
    pub fn on_shot_budgeted(
        &mut self,
        shot: &ShotEvent,
        listener: &Listener,
        interior_id: i32,
        now_s: f64,
        probe: &mut dyn RayProbe,
        budget: &mut u32,
    ) -> Option<bool> {
        let weapon = weapons::resolve(shot.weapon_hash);
        let key = self.pack_key(shot.weapon_hash);
        let bank = self.assets.as_ref()?;
        let pack = bank.pack(key).or_else(|| bank.pack(weapon.pack_key))?;
        let dist = shot.shooter.distance(listener.pos);
        let max_dist = self
            .config
            .value_for(Param::MaxDistance, weapon.class, shot.weapon_hash);
        if !self.config.flag(Param::Enabled)
            || (!shot.mine && !self.config.flag(Param::NpcShots))
            || !dist.is_finite()
            || dist > max_dist
        {
            return None;
        }
        let rays = adaptive_ray_count(self.config.get(Param::RaysPerShot) as u32, dist);
        let cached = self
            .cache
            .cached(shot.shooter, listener.pos, interior_id, now_s);
        let scene = cached.unwrap_or_else(|| {
            // One ray of the budget is the line of sight.
            let rays = rays.min(budget.saturating_sub(1));
            if rays < MIN_RAYS {
                return Arc::new(RayScene::open(shot.shooter));
            }
            *budget -= rays + 1;
            self.cache
                .get_or_compute(shot.shooter, listener.pos, interior_id, now_s, || {
                    probe.probe(shot.shooter, listener.pos, rays)
                })
        });
        let env = EnvironmentProfile::solve(&scene, listener.pos, interior_id);
        let indoor = env.indoor;
        match &mut self.sink {
            Sink::Inline(engine) => engine.trigger_shot(pack, &self.config, shot, listener, &env),
            Sink::Threaded(feeder) => {
                feeder.send(AudioCmd::Shot {
                    pack: Arc::clone(pack),
                    config: self.config.clone(),
                    shot: *shot,
                    listener: *listener,
                    env,
                });
            }
        }
        Some(indoor)
    }

    /// Loads pack `name` from `roots`; a partial or missing one falls back to the shipped
    /// `default` under `mod_dir`. Returns the loaded name, or `None` when the old pack stays.
    pub fn switch_pack(
        &mut self,
        roots: &[PathBuf],
        mod_dir: &str,
        name: &str,
        errors: &mut Vec<String>,
    ) -> Option<String> {
        let root = assets::pack_root(roots, name).unwrap_or(Path::new("sounds"));
        match self.load_pack(root, name) {
            Ok(()) => return Some(name.into()),
            Err(error) => errors.push(format!("sound pack '{name}': {error}")),
        }
        let shipped = Path::new(mod_dir).join("sounds");
        match self.load_pack(&shipped, "default") {
            Ok(()) => Some("default".into()),
            Err(error) => {
                errors.push(format!("shipped sound pack: {error}"));
                None
            }
        }
    }

    /// Sound pack entry for a weapon, honoring overrides.
    /// [`weapons::is_firearm`] with the user's `overrides.ini` applied.
    pub fn is_firearm(&self, weapon_hash: u32, armed_with_gun: Option<bool>) -> bool {
        let custom = self.config.overrides.weapon_pack.contains_key(&weapon_hash);
        weapons::is_firearm(weapon_hash, armed_with_gun, custom)
    }

    pub fn pack_key(&self, weapon_hash: u32) -> &str {
        self.config
            .overrides
            .weapon_pack
            .get(&weapon_hash)
            .map_or(weapons::resolve(weapon_hash).pack_key, String::as_str)
    }

    pub fn on_bullet(&mut self, bullet: &BulletEvent, listener: &Listener) {
        match &mut self.sink {
            Sink::Inline(engine) => engine.trigger_bullet(&self.config, bullet, listener),
            Sink::Threaded(feeder) => {
                feeder.send(AudioCmd::Bullet {
                    config: self.config.clone(),
                    bullet: *bullet,
                    listener: *listener,
                });
            }
        }
    }

    pub fn on_impact(&mut self, impact: &ImpactEvent, listener: &Listener) {
        match &mut self.sink {
            Sink::Inline(engine) => engine.trigger_impact(&self.config, impact, listener),
            Sink::Threaded(feeder) => {
                feeder.send(AudioCmd::Impact {
                    config: self.config.clone(),
                    impact: *impact,
                    listener: *listener,
                });
            }
        }
    }
}

/// Where a ped's shots come from: weapon height above the entity position.
fn muzzle_of(position: Vec3) -> Vec3 {
    Vec3::new(position.x, position.y, position.z + 0.6)
}

#[derive(Default)]
struct State {
    core: Core,
    values: Option<Values>,
    pack: String,
    /// The pack last asked for, which differs from `pack` after a fallback.
    requested: String,
    trigger: ShotTrigger,
    /// Shots written to the diagnostic log this session.
    logged_shots: u32,
    last_weapon: u32,
    /// Shots logged since the last weapon change.
    weapon_shots_logged: u32,
    probed: bool,
    hooked: bool,
    world: World,
    apu_tap: Option<u64>,
    cabin: natives::CabinPoll,
    /// Pending audio has been dropped since audio last played.
    silenced: bool,
}

pub struct BgsMod {
    host: Host,
    started: Instant,
    requests: Requests,
    ids: OnceLock<SettingsIds>,
    state: Mutex<State>,
    status: Mutex<Option<String>>,
}

impl BgsMod {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn ini_texts(&self) -> Vec<String> {
        let data = PathBuf::from(self.host.data_dir());
        let bgs = [data.clone(), PathBuf::from(self.host.mod_dir())]
            .into_iter()
            .find_map(|dir| fs::read_to_string(dir.join("bgs.ini")).ok());
        bgs.into_iter()
            .chain(fs::read_to_string(data.join("overrides.ini")).ok())
            .collect()
    }

    /// Applies the menu to the core when it changed, or when `force` asks for a re-read.
    fn apply_settings(&self, state: &mut State, force: bool) {
        let Some(ids) = self.ids.get() else { return };
        let values = ids.read(self.host);
        if !force && state.values.as_ref() == Some(&values) {
            return;
        }
        let (config, rejected) = settings::build_config(&values, &self.ini_texts());
        for line in rejected {
            self.host
                .log(LogLevel::Warn, &format!("ini: ignored '{line}'"));
        }
        state.core.config = config;
        state.core.set_master();
        let wanted = state.core.config.sound_pack.clone();
        // A fallback is retried only for a new choice or an explicit reload.
        if state.requested != wanted || (force && state.pack != wanted) {
            let roots = assets::sound_roots(self.host.data_dir(), self.host.mod_dir());
            let mut errors = Vec::new();
            let loaded = state
                .core
                .switch_pack(&roots, self.host.mod_dir(), &wanted, &mut errors);
            for line in errors {
                self.host.log(LogLevel::Error, &line);
            }
            if let Some(name) = loaded {
                state.pack = name;
            }
            state.requested = wanted;
        }
        state.values = Some(values);
    }

    fn handle_requests(&self, state: &mut State) {
        let Some(ids) = self.ids.get() else { return };
        if self.requests.reset.swap(false, Ordering::Relaxed) {
            ids.reset(self.host);
        }
        if self.requests.toggles.swap(0, Ordering::Relaxed) % 2 == 1
            && let Some(on) = ids.toggle_enabled(self.host)
        {
            let text = if on {
                "BGS gun audio: ON"
            } else {
                "BGS gun audio: OFF (base game)"
            };
            self.host.toast(text, 1_500);
            let line = format!("TOGGLE enabled={on} (total_muted={})", hooks::total_muted());
            self.host.log(LogLevel::Info, &line);
        }
        let reload = self.requests.reload.swap(false, Ordering::Relaxed);
        self.apply_settings(state, reload);
        if reload {
            self.host.toast("BGS overrides reloaded", 1_500);
        }
    }

    /// Opens the stream and moves the mixer onto the audio thread.
    fn start_audio(&self, state: &mut State) {
        if matches!(state.core.sink, Sink::Threaded(_)) {
            return;
        }
        let audio = self.host.audio();
        let Some(stream) = audio.stream_open(48_000, 2, 1.0) else {
            return;
        };
        let Sink::Inline(engine) = std::mem::take(&mut state.core.sink) else {
            return;
        };
        match Feeder::spawn(audio, stream, engine) {
            Ok(feeder) => {
                state.core.sink = Sink::Threaded(feeder);
                if state.apu_tap.is_none() {
                    let user = std::ptr::from_ref(&ducking::DUCK_GAIN) as usize;
                    state.apu_tap = audio.register_apu_tap(ducking::apu_tap, user);
                    if state.apu_tap.is_none() {
                        self.host
                            .log(LogLevel::Warn, "APU tap unavailable: no mix ducking");
                    }
                }
            }
            Err(error) => {
                audio.stream_close(stream);
                // The mixer went with the failed spawn; restore the settings on its replacement.
                state.core.set_master();
                self.host
                    .log(LogLevel::Error, &format!("audio thread: {error}"));
            }
        }
    }

    /// Drops queued and pending audio, once until audio plays again.
    fn silence(&self, state: &mut State) {
        if !state.silenced {
            // A full command queue leaves the flag clear, so the next tick retries.
            state.silenced = state.core.reset();
        }
    }

    /// What the mod sees this tick; None means it cannot replace shots, so nothing may be muted.
    fn look(&self, state: &mut State) -> Option<Snapshot> {
        let natives = self.host.natives();
        if !natives.on_script_thread() {
            return None;
        }
        if !state.probed {
            state.probed = true;
            natives::report(self.host);
        }
        natives::snapshot(natives)
    }

    fn time_scale(&self, state: &State, seen: &Snapshot) -> f32 {
        if state.core.config.flag(Param::SlowMoPitch) {
            dsp::sanitize_time_scale(seen.time_scale)
        } else {
            1.0
        }
    }

    /// Replaces the gunshots of nearby NPCs.
    fn npc_shots(
        &self,
        state: &mut State,
        seen: &Snapshot,
        listener: &Listener,
        now: f64,
        budget: &mut u32,
    ) {
        if !state.core.config.flag(Param::NpcShots) {
            return;
        }
        let natives = self.host.natives();
        for ped in state.world.ped_handles(self.host) {
            let shooting = ped != seen.ped && natives::is_shooting(natives, ped);
            if !state.world.npc.update(ped, seen.ped, shooting, now) {
                continue;
            }
            let Some(position) = natives::position(natives, ped) else {
                continue;
            };
            let muzzle = muzzle_of(position);
            let dist = muzzle.distance(listener.pos);
            let weapon_hash = natives::weapon_hash(natives, ped);
            let max_dist = state.core.config.value_for(
                Param::MaxDistance,
                weapons::resolve(weapon_hash).class,
                weapon_hash,
            );
            if !dist.is_finite() || dist > max_dist {
                continue;
            }
            // Only unlisted weapons cost the extra native call.
            let armed = weapons::lookup(weapon_hash)
                .is_none()
                .then(|| natives::is_armed_with_gun(natives, ped))
                .flatten();
            if !state.core.is_firearm(weapon_hash, armed) {
                continue;
            }
            let shot = ShotEvent {
                weapon_hash,
                shooter: muzzle,
                mine: false,
                suppressed: natives::is_silenced(natives, ped),
                underwater: false,
                time_scale: self.time_scale(state, seen),
                cabin_seal: state.cabin.seal(),
            };
            let interior = natives::interior(natives, ped);
            let mut probe = natives::NativeProbe {
                natives,
                ignore: seen.ped,
            };
            // Mute only what is actually replaced.
            let played = state
                .core
                .on_shot_budgeted(&shot, listener, interior, now, &mut probe, budget);
            if played.is_none() {
                continue;
            }
            hooks::note_npc_shot();
            if state.world.logged_npc < 15 {
                state.world.logged_npc += 1;
                let line = format!(
                    "NPC_SHOT #{} weapon=0x{weapon_hash:08X} ({}) dist={dist:.1}m suppressed={}",
                    state.world.logged_npc,
                    state.core.pack_key(weapon_hash),
                    shot.suppressed,
                );
                self.host.log(LogLevel::Info, &line);
            }
        }
        state.world.npc.prune(now);
    }

    /// Cracks and whooshes for bullets passing the camera this tick.
    fn flybys(
        &self,
        state: &mut State,
        bullets: &[Bullet],
        seen: &Snapshot,
        listener: &Listener,
        now: f64,
        dt: f64,
    ) {
        let ear = Ear {
            listener: listener.pos,
            player: seen.position,
            player_shooting: seen.shooting,
        };
        let speed_of_sound = state.core.config.get(Param::SpeedOfSound);
        for flyby in state
            .world
            .flybys
            .update(bullets, &ear, dt, now, speed_of_sound)
        {
            state.core.on_bullet(&flyby.event, listener);
            if state.world.logged_bullets < 15 {
                state.world.logged_bullets += 1;
                let line = format!(
                    "BULLET #{} miss={:.1}m speed={:.0}m/s supersonic={}",
                    state.world.logged_bullets, flyby.miss_m, flyby.speed_mps, flyby.supersonic,
                );
                self.host.log(LogLevel::Info, &line);
            }
        }
    }

    /// Snaps and ricochets: from vanished pool bullets, else from the game's impact test.
    #[allow(clippy::too_many_arguments)]
    fn impacts(
        &self,
        state: &mut State,
        bullets: &[Bullet],
        seen: &Snapshot,
        listener: &Listener,
        now: f64,
        dt: f64,
        budget: &mut u32,
    ) {
        // Tracked even when off, so re-enabling never replays stale bullets.
        let candidates = state.world.impacts.update(bullets, listener.pos, dt, now);
        if state.core.config.get(Param::Impacts) <= 0.0 {
            return;
        }
        let natives = self.host.natives();
        let probe = natives::NativeProbe {
            natives,
            ignore: seen.ped,
        };
        let event = ImpactEvent {
            pos: listener.pos,
            material: 0,
            speed_mps: 400.0,
            cabin_seal: state.cabin.seal(),
            time_scale: self.time_scale(state, seen),
        };
        for candidate in &candidates {
            let hit = candidate
                .ray()
                .filter(|_| *budget > 0)
                .and_then(|(from, to)| {
                    *budget -= 1;
                    probe.impact(from, to)
                });
            let (pos, material) = hit.map_or((candidate.cur, 0), |h| (h.point, h.material));
            let impact = ImpactEvent {
                pos,
                material,
                speed_mps: candidate.speed_mps,
                ..event
            };
            state.core.on_impact(&impact, listener);
        }
        if !candidates.is_empty() {
            state.world.impact_gate.pool_fired(now);
        }
        // Polled every tick, so the gate sees each edge.
        let hit = natives::bullet_impact_near(natives, listener.pos, 12.0);
        if state.world.impact_gate.poll(hit, now) {
            // The test gives no position: place it a few metres ahead at foot level.
            let (sin, cos) = listener.yaw_rad.sin_cos();
            let pos = Vec3::new(
                listener.pos.x - 6.0 * sin,
                listener.pos.y + 6.0 * cos,
                seen.position.z - 0.5,
            );
            state
                .core
                .on_impact(&ImpactEvent { pos, ..event }, listener);
        }
    }

    fn play(&self, state: &mut State, seen: Snapshot, dt: f64) {
        let natives = self.host.natives();
        let now = self.started.elapsed().as_secs_f64();
        if seen.weapon_hash != 0 && seen.weapon_hash != state.last_weapon {
            state.last_weapon = seen.weapon_hash;
            state.weapon_shots_logged = 0;
            let line = format!(
                "WEAPON 0x{:08X} ({}) -> pack={}",
                seen.weapon_hash,
                weapons::resolve(seen.weapon_hash).pack_key,
                state.core.pack_key(seen.weapon_hash),
            );
            self.host.log(LogLevel::Info, &line);
        }
        let listener = Listener {
            pos: seen.listener,
            yaw_rad: seen.yaw_rad,
        };
        let cabin_on = state.core.config.flag(Param::VehicleAcoustics);
        state.cabin.update(natives, seen.ped, cabin_on, now, dt);
        // Synchronous ray probes stall the script thread, so the whole tick shares one budget.
        let mut npc_budget = NPC_SYNC_MISSES_PER_TICK;
        self.npc_shots(state, &seen, &listener, now, &mut npc_budget);
        let mut budget = MAX_SYNC_MISSES_PER_TICK - (NPC_SYNC_MISSES_PER_TICK - npc_budget);
        let bullets = state.world.bullets(self.host);
        self.flybys(state, &bullets, &seen, &listener, now, dt);
        // The player's own gunshot gets first claim on the rays.
        self.player_shot(state, &seen, &listener, now, &mut budget);
        self.impacts(state, &bullets, &seen, &listener, now, dt, &mut budget);
    }

    fn player_shot(
        &self,
        state: &mut State,
        seen: &Snapshot,
        listener: &Listener,
        now: f64,
        budget: &mut u32,
    ) {
        let natives = self.host.natives();
        let before = state.trigger.seen_muted();
        let muted = hooks::player_muted();
        let Some(src) = state.trigger.update(now, seen.shooting, muted) else {
            return;
        };
        // Thrown and swung items raise the shooting flag too.
        if !state.core.is_firearm(seen.weapon_hash, seen.armed_with_gun) {
            return;
        }
        let shot = ShotEvent {
            weapon_hash: seen.weapon_hash,
            shooter: muzzle_of(seen.position),
            mine: true,
            suppressed: seen.suppressed,
            underwater: seen.underwater,
            time_scale: self.time_scale(state, seen),
            cabin_seal: state.cabin.seal(),
        };
        let mut probe = natives::NativeProbe {
            natives,
            ignore: seen.ped,
        };
        let played =
            state
                .core
                .on_shot_budgeted(&shot, listener, seen.interior, now, &mut probe, budget);
        if let Some(indoor) = played
            && state.weapon_shots_logged < 5
            && state.logged_shots < 60
        {
            state.weapon_shots_logged += 1;
            state.logged_shots += 1;
            let (calls, tag9, total) = hooks::mute_stats();
            let line = format!(
                "SHOT #{} weapon=0x{:08X} ({}) src={src:?} muted_delta={} total_muted={total} hook_calls={calls} tag9={tag9} dist={:.1}m indoor={indoor}",
                state.logged_shots,
                shot.weapon_hash,
                state.core.pack_key(shot.weapon_hash),
                muted.saturating_sub(before),
                shot.shooter.distance(listener.pos),
            );
            self.host.log(LogLevel::Info, &line);
        }
    }
}

impl NativeMod for BgsMod {
    const HAS_OVERLAY: bool = true;

    fn init(host: Host) -> Result<Self, String> {
        host.log(LogLevel::Info, "bgs-better-gun-sounds initialized");
        Ok(Self {
            host,
            started: Instant::now(),
            requests: Requests::default(),
            ids: OnceLock::new(),
            state: Mutex::new(State::default()),
            status: Mutex::new(None),
        })
    }

    fn register(&self, host: Host) -> Result<(), String> {
        let packs = assets::list_packs(&assets::sound_roots(host.data_dir(), host.mod_dir()));
        let ids = settings::register(host, &self.requests, packs)?;
        self.ids
            .set(ids)
            .map_err(|_| "settings registered twice".to_owned())?;
        if let Err(error) = settings::ensure_overrides(Path::new(host.data_dir())) {
            host.log(LogLevel::Warn, &format!("overrides.ini: {error}"));
        }
        let mut state = self.lock();
        self.apply_settings(&mut state, true);
        state.hooked = hooks::install(host);
        if !state.hooked {
            host.log(
                LogLevel::Warn,
                "hooks inactive: no replacement audio, the title's gunfire plays",
            );
        }
        state.world.verify(host);
        Ok(())
    }

    fn tick(&self, _frame: u32, dt: f64, player_ready: bool) {
        let state = &mut *self.lock();
        self.handle_requests(state);
        let enabled = state.core.config.flag(Param::Enabled);
        // Without the hooks the title's gunfire is not muted, so never play over it. No stream
        // means no snapshot below, hence no replacement audio at all.
        if player_ready && enabled && state.hooked {
            self.start_audio(state);
        }
        let seen = (player_ready
            && enabled
            && state.core.assets.is_some()
            && matches!(state.core.sink, Sink::Threaded(_)))
        .then(|| self.look(state))
        .flatten();
        // The base game keeps its own sounds for anything that is not a gun.
        let player_gun = seen
            .as_ref()
            .is_some_and(|s| state.core.is_firearm(s.weapon_hash, s.armed_with_gun));
        hooks::set_gates(
            seen.is_some(),
            player_gun,
            state.core.config.flag(Param::NpcShots),
        );
        if let Some(seen) = seen {
            state.silenced = false;
            self.play(state, seen, dt);
        } else if !player_ready || !enabled {
            // A tick without a snapshot in game keeps the queued audio and history.
            self.silence(state);
            state.trigger.reset(hooks::player_muted());
            state.world.reset();
            state.cabin = natives::CabinPoll::default();
            if !player_ready {
                state.core.cache.clear();
            }
        }
        let status = state.core.config.flag(Param::ShowText).then(|| {
            let voices = state.core.voice_count();
            overlay::status_line(enabled, &state.pack, hooks::total_muted(), voices)
        });
        *self.status.lock().unwrap_or_else(PoisonError::into_inner) = status;
    }

    fn overlay(&self, surface: &Overlay) {
        // Its own lock, so the compositor never waits on a tick's rays.
        // Never waits: a frame without the text beats a stalled render thread.
        let status = match self.status.try_lock() {
            Ok(status) => status.clone(),
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner().clone(),
            Err(TryLockError::WouldBlock) => None,
        };
        if let Some(text) = status {
            overlay::draw_status(surface, &text);
        }
    }

    fn shutdown(&self) {
        hooks::remove(self.host);
        if let Some(tap) = self.lock().apu_tap.take() {
            self.host.audio().unregister_apu_tap(tap);
        }
        let sink = std::mem::take(&mut self.lock().core.sink);
        if let Sink::Threaded(mut feeder) = sink {
            feeder.stop();
            self.host.audio().stream_close(feeder.stream);
        }
        ducking::publish(&ducking::DUCK_GAIN, 1.0);
    }
}

declare_mod!(BgsMod);

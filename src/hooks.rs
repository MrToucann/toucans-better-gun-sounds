//! Base-game gunshot muting on title 1.0.2.1 (spec sections 1 and 2) and shot-trigger dedup.

use std::cell::Cell;
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

use pengvin_mod::{Host, LogLevel};

pub const MUTE_HOOK_RVA: usize = 0x04a_7680;
pub const MUTE_HOOK_PROLOGUE: [u8; 17] = [
    0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x81, 0xEC, 0xE0, 0x03, 0x00,
    0x00,
];
pub const MUTE_META_RVA: usize = 0x04dd_3550;
pub const MUTE_META_SIGNATURE: [u8; 16] = [
    0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20, 0x44, 0x89, 0xC7, 0x48, 0x89, 0xCB, 0xE8, 0x2E, 0xFE,
];
pub const AUDIO_METADATA_MGR_RVA: usize = 0x0764_e3a8;

pub const PLAYER_SOUND: u32 = 0x001D_D4AE;
pub const PLAYER_CATEGORY: u32 = 0xE391_E9E5;
pub const NPC_CATEGORIES: [u32; 4] = [0x150B_2893, 0x4F48_5502, 0xA196_0D7D, 0xD19A_5391];
const META_KIND: u32 = 0x31;
/// NPC fire is only muted this long after the mod saw an NPC shot it can replace.
const NPC_RECENT_MS: u64 = 120;

type TriggerFn = unsafe extern "win64" fn(*mut c_void, u64, *mut c_void, *mut c_void) -> u64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Forward,
    MutePlayer,
    MuteNpc,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Gates {
    pub enabled: bool,
    /// NPC shots are enabled and a replacement is currently being played.
    pub npc: bool,
    pub depth: u32,
}

/// `category` is only queried for sounds that need the metadata lookup.
pub fn classify(sound_ref: u64, gates: Gates, category: impl FnOnce() -> Option<u32>) -> Verdict {
    if !gates.enabled || (sound_ref >> 52) != 0x9 || gates.depth > 0 {
        return Verdict::Forward;
    }
    if sound_ref as u32 == PLAYER_SOUND {
        return Verdict::MutePlayer;
    }
    match category() {
        Some(PLAYER_CATEGORY) => Verdict::MutePlayer,
        Some(c) if gates.npc && NPC_CATEGORIES.contains(&c) => Verdict::MuteNpc,
        _ => Verdict::Forward,
    }
}

static HOST: OnceLock<Host> = OnceLock::new();
static CLOCK: OnceLock<Instant> = OnceLock::new();
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static META: AtomicUsize = AtomicUsize::new(0);
static ACTIVE: AtomicBool = AtomicBool::new(false);
static NPC_ENABLED: AtomicBool = AtomicBool::new(false);
/// The player holds a firearm.
static PLAYER_ENABLED: AtomicBool = AtomicBool::new(false);
static PLAYER_MUTED: AtomicU64 = AtomicU64::new(0);
static NPC_MUTED: AtomicU64 = AtomicU64::new(0);
/// Every call into the detour, and those carrying the 0x9 sound-reference tag.
static HOOK_CALLS: AtomicU64 = AtomicU64::new(0);
static TAG9_HITS: AtomicU64 = AtomicU64::new(0);
/// Milliseconds (plus one, so zero means never) of the last replaceable NPC shot.
static LAST_NPC_MS: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static DEPTH: Cell<u32> = const { Cell::new(0) };
}

fn now_ms() -> u64 {
    CLOCK.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
}

/// Muting is on only while the mod can actually play the replacement.
pub fn set_gates(active: bool, player_gun: bool, npc_shots: bool) {
    ACTIVE.store(active, Ordering::Release);
    PLAYER_ENABLED.store(player_gun, Ordering::Release);
    NPC_ENABLED.store(npc_shots, Ordering::Release);
}

/// Opens the NPC muting window for a shot the mod is replacing.
pub fn note_npc_shot() {
    LAST_NPC_MS.store(now_ms(), Ordering::Release);
}

/// Player gunshot sounds muted so far.
pub fn player_muted() -> u64 {
    PLAYER_MUTED.load(Ordering::Acquire)
}

pub fn total_muted() -> u64 {
    player_muted() + NPC_MUTED.load(Ordering::Relaxed)
}

/// Diagnostics: (detour calls, tag-9 calls, player sounds muted).
pub fn mute_stats() -> (u64, u64, u64) {
    (
        HOOK_CALLS.load(Ordering::Relaxed),
        TAG9_HITS.load(Ordering::Relaxed),
        player_muted(),
    )
}

fn category_of(sound_ref: u64) -> Option<u32> {
    let memory = HOST.get()?.memory();
    let base = HOST.get()?.title_base();
    let meta_fn = META.load(Ordering::Acquire);
    if meta_fn == 0 {
        return None;
    }
    // SAFETY: guarded reads of plain integers.
    let mgr: usize = unsafe { memory.read_val(base + AUDIO_METADATA_MGR_RVA) }?;
    if mgr == 0 {
        return None;
    }
    // SAFETY: the signature was verified before the pointer was stored; same arguments as the title.
    // A hardware fault inside the lookup is caught by the host and leaves the sound alone.
    let args = [
        mgr as u64,
        u64::from(sound_ref as u32),
        u64::from(META_KIND),
    ];
    let meta = unsafe { memory.call_win64(meta_fn, &args) }.ok()? as usize;
    if meta == 0 {
        return None;
    }
    let index = ((sound_ref >> 32) & 0xF_FFFF) as usize;
    // SAFETY: as above.
    let count: u16 = unsafe { memory.read_val(meta + 5) }?;
    if index >= usize::from(count) {
        return None;
    }
    // SAFETY: as above.
    unsafe { memory.read_val(meta + 7 + index * 12) }
}

fn decide(sound_ref: u64) -> Verdict {
    let last_npc = LAST_NPC_MS.load(Ordering::Acquire);
    let gates = Gates {
        enabled: ACTIVE.load(Ordering::Acquire),
        npc: NPC_ENABLED.load(Ordering::Acquire)
            && last_npc != 0
            && now_ms().saturating_sub(last_npc) <= NPC_RECENT_MS,
        depth: DEPTH.with(Cell::get),
    };
    let verdict = classify(sound_ref, gates, || category_of(sound_ref));
    gate_player(verdict, PLAYER_ENABLED.load(Ordering::Acquire))
}

/// Forwards the player's sounds while no firearm is held; NPC muting is unaffected.
pub fn gate_player(verdict: Verdict, player_gun: bool) -> Verdict {
    match verdict {
        Verdict::MutePlayer if !player_gun => Verdict::Forward,
        other => other,
    }
}

unsafe extern "win64" fn mute_detour(
    rcx: *mut c_void,
    sound_ref: u64,
    r8: *mut c_void,
    r9: *mut c_void,
) -> u64 {
    HOOK_CALLS.fetch_add(1, Ordering::Relaxed);
    if (sound_ref >> 52) == 0x9 {
        TAG9_HITS.fetch_add(1, Ordering::Relaxed);
    }
    match catch_unwind(AssertUnwindSafe(|| decide(sound_ref))).unwrap_or(Verdict::Forward) {
        Verdict::MutePlayer => {
            PLAYER_MUTED.fetch_add(1, Ordering::AcqRel);
            0
        }
        Verdict::MuteNpc => {
            NPC_MUTED.fetch_add(1, Ordering::Relaxed);
            0
        }
        Verdict::Forward => {
            let original = ORIGINAL.load(Ordering::Acquire);
            if original == 0 {
                return 0;
            }
            let _ = DEPTH.try_with(|d| d.set(d.get() + 1));
            // SAFETY: the host stored the trampoline before the detour went live.
            let result = unsafe {
                std::mem::transmute::<usize, TriggerFn>(original)(rcx, sound_ref, r8, r9)
            };
            let _ = DEPTH.try_with(|d| d.set(d.get().saturating_sub(1)));
            result
        }
    }
}

pub(crate) fn matches(host: Host, rva: usize, expected: &[u8]) -> bool {
    let mut found = vec![0; expected.len()];
    host.memory().read(host.title_base() + rva, &mut found) && found == expected
}

/// Every RVA in this crate belongs to title build 1.0.2.1.
pub(crate) fn supported_title(host: Host) -> bool {
    host.title_timestamp() == 0x6AF7_83D4 && host.title_image_size() == 0x0B06_D000
}

/// Installs the muting detour. Any failure leaves the base game untouched.
pub fn install(host: Host) -> bool {
    if !supported_title(host) {
        host.log(
            LogLevel::Warn,
            "unsupported title build (needs 1.0.2.1): gunshot muting, NPC shots and bullet effects disabled",
        );
        return false;
    }
    let _ = HOST.set(host);
    let fail = |reason: &str| {
        host.log(
            LogLevel::Warn,
            &format!("gunshot muting unavailable: {reason}"),
        );
        false
    };
    if matches(host, MUTE_META_RVA, &MUTE_META_SIGNATURE) {
        META.store(host.title_base() + MUTE_META_RVA, Ordering::Release);
    } else {
        // The fast-path sound reference still works without the lookup.
        host.log(
            LogLevel::Warn,
            "MUTE_meta signature differs at +0x04dd3550; fast path only",
        );
    }
    let target = host.title_base() + MUTE_HOOK_RVA;
    if !host.memory().is_readable(target, MUTE_HOOK_PROLOGUE.len()) {
        return fail("MUTE_hook +0x04a7680 is not readable");
    }
    // SAFETY: the host verifies the prologue; the detour has the target's Win64 signature.
    let ok = unsafe {
        host.hooks().install_detour_into(
            target,
            Some(&MUTE_HOOK_PROLOGUE),
            mute_detour as *const () as usize,
            &ORIGINAL,
        )
    };
    if !ok {
        return fail("MUTE_hook +0x04a7680 refused (prologue differs or already hooked)");
    }
    let meta = if META.load(Ordering::Relaxed) != 0 {
        "verified=+0x04dd3550"
    } else {
        "unavailable"
    };
    host.log(
        LogLevel::Info,
        &format!("MUTE_hook attached=+0x04a7680, MUTE_meta {meta}"),
    );
    true
}

pub fn remove(host: Host) {
    set_gates(false, false, false);
    if ORIGINAL.load(Ordering::Acquire) != 0 {
        // SAFETY: gates are closed, so the detour only forwards while it is being removed.
        unsafe {
            host.hooks()
                .remove_detour(host.title_base() + MUTE_HOOK_RVA)
        };
    }
}

/// What made [`ShotTrigger`] report a shot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TriggerSource {
    /// The shooting flag went up.
    Rising,
    /// A muted sound while the trigger stayed down.
    AutoPulse,
    /// Trigger down and the muting hook has never reported.
    AutoHeld,
    /// A muted sound for a shot the shooting flag never showed.
    MissedPulse,
}

/// Turns "ped is shooting" plus the muted-sound counter into one event per shot.
#[derive(Default)]
pub struct ShotTrigger {
    was_shooting: bool,
    seen_muted: u64,
    last_pulse_s: Option<f64>,
    last_shot_s: Option<f64>,
    last_shooting_s: Option<f64>,
}

impl ShotTrigger {
    /// Minimum spacing of two rising edges.
    const MIN_GAP_S: f64 = 0.060;
    /// Layered sounds of one round must not repeat it.
    const PULSE_GAP_S: f64 = 0.065;
    /// Repeat rate for a held trigger when the muting hook reports nothing.
    const HELD_GAP_S: f64 = 0.11;
    /// Muted sounds this soon after a shot or the shooting flag are aftershocks.
    const QUIET_S: f64 = 0.25;
    /// How long a muted sound keeps the hook in charge of a held trigger.
    const PULSE_MEMORY_S: f64 = 0.5;

    /// Forgets history, ignoring pulses counted so far.
    pub fn reset(&mut self, muted: u64) {
        *self = Self {
            seen_muted: muted,
            ..Self::default()
        };
    }

    /// Muted sounds counted up to the last update.
    pub fn seen_muted(&self) -> u64 {
        self.seen_muted
    }

    pub fn update(&mut self, now_s: f64, shooting: bool, muted: u64) -> Option<TriggerSource> {
        let pulse = muted > self.seen_muted;
        self.seen_muted = muted;
        if pulse {
            self.last_pulse_s = Some(now_s);
        }
        let pulsed = self
            .last_pulse_s
            .is_some_and(|t| now_s - t < Self::PULSE_MEMORY_S);
        let rising = shooting && !self.was_shooting;
        self.was_shooting = shooting;
        let since = self.last_shot_s.map_or(f64::INFINITY, |t| now_s - t);
        let quiet = since >= Self::QUIET_S
            && self
                .last_shooting_s
                .is_none_or(|t| now_s - t >= Self::QUIET_S);
        if shooting {
            self.last_shooting_s = Some(now_s);
        }
        let source = if rising {
            (since >= Self::MIN_GAP_S).then_some(TriggerSource::Rising)
        } else if shooting && pulse {
            (since >= Self::PULSE_GAP_S).then_some(TriggerSource::AutoPulse)
        } else if shooting {
            (!pulsed && since >= Self::HELD_GAP_S).then_some(TriggerSource::AutoHeld)
        } else {
            (pulse && quiet).then_some(TriggerSource::MissedPulse)
        };
        if source.is_some() {
            self.last_shot_s = Some(now_s);
        }
        source
    }
}

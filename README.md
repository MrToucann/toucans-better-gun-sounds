# BGS - Better Gun Sounds (PengVIn Linux Port)

Native Linux (`.so`, PengVIn ABI v1.2+ — works on Stable & Nightly) clean-room port of **BGS - Better Gun Sounds** for GTA VI on Linux / PengVIn, faithfully implementing the original Windows `.asi`'s acoustic synthesis pipeline plus targeted physics and PengVIn improvements.

> **Credits:**
> - Original Windows **BGS - Better Gun Sounds** mod by **Kepyyy** ([github.com/Kepyyy/BGS-Better-Gun-Sounds](https://github.com/Kepyyy/BGS-Better-Gun-Sounds), [gta6-mods.fr/en/bgs-better-gun-sounds](https://gta6-mods.fr/en/bgs-better-gun-sounds/)).
> - Weapon audio clips from **The Free Firearm Sound Library** by Ben Jaszczak, Brian Nelson, Kevin Heras, and Matthew Nanney (**CC0 / Public Domain**).
> - Bullet impact & ricochet feature inspired by **GunEcho**.
> - Clean-room native Linux / PengVIn Rust implementation (MIT License) by **MrToucann**.

## Features
- **Faithful BGS Dry-Shot Synthesis:** 7 weapon classes (`pistol`, `revolver`, `smg`, `shotgun`, `rifle`, `sniper`, `lmg`), `±0.75 dB` / `±1.5%` per-shot organic jitter (4-point Catmull-Rom), unsuppressed `+13.1 dB` 6–90 ms body boost envelope, sweeping procedural body noise, `118→48 Hz` sub-bass `thump` chirp, `1 + 5*punch` tanh waveshaper, pistol `snap` shelf/transient, suppressed peaking EQ & gas layer, `2500/5500 Hz` treble shelf, and `420 Hz` warmth stage.
- **3D Fibonacci Ray-Traced Acoustics:** Budgeted, spatially cached 3D Fibonacci sphere probe (for both player and NPC shots), 8-material 4-band absorption/scatter table, 14-tap sparse velvet-noise wall reflection diffuser, 3-band `1 kHz / 4 kHz` HRTF + Woodworth ITD, and 4-band (`125 / 500 / 2000 / 6000 Hz`) air-damped reverb IR.
- **Calibrated Outdoor Tails & Master Bus:** Windowed-RMS (`0.35–1.20 s`) `_tail.wav` normalization with `sniper_A → sniper_B` sharing and sibling fallbacks, 2nd-order RBJ `200 Hz` low-shelf, peak limiter (`2.4`), and stereo-linked linear-to-`0.7` soft clipper.
- **Acoustic Profile:** `OG BGS (Faithful)` (default) uses the original master order (`0.6` voice gain, limiter, soft clip, bass shelf, volume, soft clip). `Enhanced` applies volume ahead of a single clipper for more close-shot headroom and distance contrast. Also `acoustic_profile = 0|1` in `overrides.ini` (the menu wins).
- **Linux / PengVIn Improvements:** Physically modeled inverse-distance rolloff, air-absorption LPF, sample-accurate `dist / 343 m/s` propagation delay, NPC gunshots, supersonic bullet cracks & subsonic air whooshes, swappable `sounds/<pack>/` packs in PengVIn Settings, `End` A/B live toggle, and `overrides.ini`.
- **Bullet impacts:** material-aware snaps and ricochets where nearby bullets strike (**Bullet impacts** slider, 0 turns it off).
- **Mix Ducking:** close gunfire dips the game's own audio (APU tap) with a short recovery, deeper indoors. Slider `mix_ducking`, `0` disables.
- **Vehicle Cabin Acoustics:** your own shots boom inside a closed cabin and outside shots are muffled, opening up as windows break or doors open (`vehicle_acoustics`).
- **Slow-Mo Pitch:** shots and tails stretch and deepen with the game's time scale (`slow_mo_pitch`).
- **Mechanical Action:** bolt/slide click-clack behind each blast (`mechanical_action`). A pack can replace it with a 48 kHz mono 16-bit `<pack>_mech.wav` or `mech_<class>.wav`.

## Installation
1. Download `bgs-better-gun-sounds-pengvin-linux.zip` (all-in-one: includes the compiled `.so`, `mod.toml`, and the CC0 `sounds/default/` pack) and extract `bgs-better-gun-sounds/` into `~/.local/share/PengVIn/mods/`.
2. Enable **BGS - Better Gun Sounds (Enhanced)** in PengVIn and launch Story Mode.
   - Press **`End`** in-game to A/B toggle between BGS and base-game audio.
   - Adjust sliders or switch custom `sounds/<pack>/` folders under **Pause → Settings → PengVIn → Mods**.

## Building from Source
Requires Rust (`edition = "2024"`) and the `pengvin-mod` crate from [PengVIn](https://pengvin.org):
```bash
cargo test
cargo build --release
```
Copy `target/release/libbgs_better_gun_sounds.so` and `mod.toml` into `~/.local/share/PengVIn/mods/bgs-better-gun-sounds/`.

//! 16-bit PCM WAV loading, `levels.txt` gains, pack discovery and fallback tails.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::dsp::OnePole;
use crate::weapons::WeaponClass;

pub const RATE: u32 = 48_000;

pub const PACKS: [&str; 14] = [
    "pistol_A",
    "pistol_B",
    "revolver_A",
    "smg_A",
    "smg_B",
    "shotgun_A",
    "shotgun_B",
    "shotgun_C",
    "rifle_A",
    "rifle_B",
    "sniper_A",
    "sniper_B",
    "lmg_A",
    "lmg_B",
];

pub struct Wav {
    pub rate: u32,
    pub channels: u16,
    pub samples: Vec<f32>,
}

pub fn parse_wav(data: &[u8]) -> Result<Wav, String> {
    if data.len() < 12 || &data[..4] != b"RIFF" || &data[8..12] != b"WAVE" {
        return Err("not a RIFF/WAVE file".into());
    }
    let u16_at = |b: &[u8], i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
    let u32_at = |b: &[u8], i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    let (mut format, mut pcm) = (None, None);
    let mut at = 12;
    while at + 8 <= data.len() {
        let len = u32_at(data, at + 4) as usize;
        let body = data
            .get(at + 8..(at + 8).saturating_add(len))
            .ok_or("truncated chunk")?;
        match &data[at..at + 4] {
            b"fmt " if len >= 16 => {
                format = Some((
                    u16_at(body, 0),
                    u16_at(body, 2),
                    u32_at(body, 4),
                    u16_at(body, 14),
                ));
            }
            b"data" => pcm = Some(body),
            _ => {}
        }
        at += 8 + len + (len & 1);
    }
    let (tag, channels, rate, bits) = format.ok_or("missing fmt chunk")?;
    if tag != 1 || bits != 16 || !(1..=2).contains(&channels) {
        return Err(format!(
            "unsupported format: tag {tag}, {bits} bit, {channels} ch"
        ));
    }
    let pcm = pcm.ok_or("missing data chunk")?;
    if !pcm.len().is_multiple_of(2 * usize::from(channels)) {
        return Err("data chunk ends inside a frame".into());
    }
    let samples: Vec<f32> = pcm
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&s| f32::from(i16::from_le_bytes(s)) / 32768.0)
        .collect();
    if samples.len() < usize::from(channels) {
        return Err("empty data chunk".into());
    }
    Ok(Wav {
        rate,
        channels,
        samples,
    })
}

/// 24 kHz to 48 kHz: Catmull-Rom midpoints plus a gentle anti-imaging low-pass.
fn upsample_2x(input: &[[f32; 2]]) -> Vec<[f32; 2]> {
    let at = |i: isize| input[i.clamp(0, input.len() as isize - 1) as usize];
    let mut lpf = [OnePole::new(14_000.0), OnePole::new(14_000.0)];
    let mut out = Vec::with_capacity(input.len() * 2);
    for i in 0..input.len() as isize {
        let (p0, p1, p2, p3) = (at(i - 1), at(i), at(i + 1), at(i + 2));
        let mid: [f32; 2] = std::array::from_fn(|c| (9.0 * (p1[c] + p2[c]) - p0[c] - p3[c]) / 16.0);
        for frame in [p1, mid] {
            out.push(std::array::from_fn(|c| {
                lpf[c].low(frame[c]).clamp(-1.0, 1.0)
            }));
        }
    }
    out
}

/// Sibling tail for packs shipped without one: `(source pack, pitch)`.
pub fn tail_fallback(pack: &str) -> Option<(&'static str, f32)> {
    match pack {
        "smg_B" => Some(("smg_A", 1.04)),
        "shotgun_C" => Some(("shotgun_B", 0.96)),
        "lmg_B" => Some(("lmg_A", 0.97)),
        _ => None,
    }
}

fn shape_fallback(pack: &str, tail: &[[f32; 2]], pitch: f32) -> Vec<[f32; 2]> {
    if tail.is_empty() {
        return Vec::new();
    }
    let frames = (tail.len() as f32 / pitch) as usize;
    let cutoff = if pack == "smg_B" { 3_000.0 } else { 250.0 };
    let mut lpf = [OnePole::new(cutoff), OnePole::new(cutoff)];
    (0..frames)
        .map(|i| {
            let pos = i as f32 * pitch;
            let index = (pos as usize).min(tail.len() - 1);
            let next = (index + 1).min(tail.len() - 1);
            let frac = pos.fract();
            std::array::from_fn(|c| {
                let x = tail[index][c] + (tail[next][c] - tail[index][c]) * frac;
                let low = lpf[c].low(x);
                match pack {
                    // Brighter shelf.
                    "smg_B" => x + 0.4 * (x - low),
                    // Tighter low end.
                    "shotgun_C" => x - 0.3 * low,
                    _ => x,
                }
                .clamp(-1.0, 1.0)
            })
        })
        .collect()
}

#[derive(Clone)]
pub struct Pack {
    /// Four round-robin variants, 48 kHz mono.
    pub shots: [Vec<f32>; 4],
    /// 48 kHz stereo.
    /// Shared with the voices that stream it.
    pub tail: Arc<[[f32; 2]]>,
    pub tail_is_fallback: bool,
    /// Recorded bolt or slide cycle, 48 kHz mono; synthesized when absent.
    pub mech: Option<Vec<f32>>,
}

/// `<pack>_mech`, then `mech_<class>`, then any other non-class `mech_*`. Unusable files are
/// skipped.
fn load_mech(dir: &Path, pack: &str, levels: &HashMap<String, f32>) -> Option<Vec<f32>> {
    let class = pack.split('_').next().unwrap_or(pack);
    let mut generic: Vec<String> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter_map(|n| n.strip_suffix(".wav").map(str::to_owned))
        .filter(|n| {
            n.strip_prefix("mech_")
                .is_some_and(|s| WeaponClass::parse(s).is_none())
        })
        .collect();
    generic.sort();
    [format!("{pack}_mech"), format!("mech_{class}")]
        .into_iter()
        .chain(generic)
        .filter_map(|name| load_clip(dir, &name, levels).ok())
        .find(|wav| wav.rate == RATE && wav.channels == 1)
        .map(|wav| wav.samples)
}

pub struct AssetBank {
    /// Shared with in-flight audio commands without copying samples.
    packs: HashMap<String, Arc<Pack>>,
}

fn parse_levels(text: &str) -> HashMap<String, f32> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let name = fields.next()?;
            let level: f32 = fields.next()?.parse().ok()?;
            level
                .is_finite()
                .then(|| (name.to_string(), level.clamp(0.0, 1.0)))
        })
        .collect()
}

/// `<root>/<name>`, or `<root>` itself for a flat default layout.
fn pack_dir(root: &Path, name: &str) -> PathBuf {
    let dir = root.join(name);
    if dir.is_dir() || name != "default" {
        dir
    } else {
        root.to_path_buf()
    }
}

fn load_clip(dir: &Path, name: &str, levels: &HashMap<String, f32>) -> Result<Wav, String> {
    let path = dir.join(format!("{name}.wav"));
    let data = fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut wav = parse_wav(&data).map_err(|e| format!("{name}: {e}"))?;
    // Clips are stored full scale; the factor (<= 1) restores the authored level.
    // Tails ignore `levels.txt`; `normalize_tail` sets their level.
    let gain = if name.ends_with("_tail") {
        1.0
    } else {
        levels.get(name).copied().unwrap_or(1.0)
    };
    wav.samples.iter_mut().for_each(|s| *s *= gain);
    Ok(wav)
}

/// BGS's tail level: windowed RMS over 0.35..1.20 s, scaled per weapon category.
fn normalize_tail(pack: &str, tail: &mut [[f32; 2]]) {
    let class = pack.split('_').next().and_then(WeaponClass::parse);
    let scale = crate::dsp::cat_tail_scale(class.unwrap_or(WeaponClass::Rifle));
    let mut start = (0.35 * f64::from(RATE)) as usize;
    let mut end = tail.len().min((1.20 * f64::from(RATE)) as usize);
    if tail.len() <= start {
        (start, end) = (0, tail.len());
    }
    let sum: f64 = tail[start..end]
        .iter()
        .flatten()
        .map(|&x| f64::from(x) * f64::from(x))
        .sum();
    let rms = (sum / ((end - start) * 2).max(1) as f64).sqrt();
    let gain = ((0.00095 * f64::from(scale)) / (rms + 1e-6)) as f32;
    tail.iter_mut().flatten().for_each(|x| *x *= gain);
}

fn load_tail(
    dir: &Path,
    pack: &str,
    levels: &HashMap<String, f32>,
) -> Result<Vec<[f32; 2]>, String> {
    let wav = load_clip(dir, &format!("{pack}_tail"), levels)?;
    let frames: Vec<[f32; 2]> = wav
        .samples
        .chunks_exact(usize::from(wav.channels))
        .map(|f| [f[0], f[f.len() - 1]])
        .collect();
    match wav.rate {
        48_000 => Ok(frames),
        24_000 => Ok(upsample_2x(&frames)),
        rate => Err(format!("{pack}_tail: unsupported rate {rate}")),
    }
}

fn holds_sounds(dir: &Path) -> bool {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .any(|f| f.path().extension().is_some_and(|x| x == "wav"))
}

/// The `sounds/` roots, highest priority first: the data folder's, which launcher updates keep,
/// then the mod's. An empty path means the host gave no such folder.
pub fn sound_roots(data_dir: &str, mod_dir: &str) -> Vec<PathBuf> {
    [data_dir, mod_dir]
        .into_iter()
        .filter(|dir| !dir.is_empty())
        .map(|dir| Path::new(dir).join("sounds"))
        .collect()
}

/// The first root holding sounds for `name`, else the last root, so that a failed load names it.
pub fn pack_root<'a>(roots: &'a [PathBuf], name: &str) -> Option<&'a Path> {
    roots
        .iter()
        .find(|root| holds_sounds(&pack_dir(root, name)))
        .or_else(|| roots.last())
        .map(PathBuf::as_path)
}

/// Pack choices under the `sounds/` roots: `default` first, then every other folder holding
/// sounds, each name once.
pub fn list_packs(roots: &[PathBuf]) -> Vec<String> {
    let mut names: Vec<String> = roots
        .iter()
        .flat_map(|root| fs::read_dir(root).into_iter().flatten().flatten())
        .filter(|e| holds_sounds(&e.path()))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n != "default" && crate::config::valid_name(n))
        .collect();
    names.sort();
    names.dedup();
    names.insert(0, "default".into());
    names
}

impl AssetBank {
    /// Loads all packs from the `sounds/` root. Files missing from a custom pack directory fail
    /// the load; callers fall back to `default`.
    pub fn load(root: &Path, pack_name: &str) -> Result<Self, String> {
        if !crate::config::valid_name(pack_name) {
            return Err(format!("invalid pack name '{pack_name}'"));
        }
        let dir = pack_dir(root, pack_name);
        let levels = parse_levels(&fs::read_to_string(dir.join("levels.txt")).unwrap_or_default());
        let mut packs = HashMap::new();
        for pack in PACKS {
            let mut shots: [Vec<f32>; 4] = Default::default();
            for (i, shot) in shots.iter_mut().enumerate() {
                let name = format!("{pack}_shot{}", i + 1);
                let wav = load_clip(&dir, &name, &levels)?;
                if wav.rate != RATE || wav.channels != 1 {
                    return Err(format!("{name}: shots must be 48 kHz mono"));
                }
                *shot = wav.samples;
            }
            let own = dir.join(format!("{pack}_tail.wav")).is_file();
            let (mut tail, tail_is_fallback) = match tail_fallback(pack) {
                Some((source, pitch)) if !own => {
                    let tail = load_tail(&dir, source, &levels)?;
                    (shape_fallback(pack, &tail, pitch), true)
                }
                _ => (load_tail(&dir, pack, &levels)?, false),
            };
            normalize_tail(pack, &mut tail);
            let mech = load_mech(&dir, pack, &levels);
            let loaded = Pack {
                shots,
                tail: tail.into(),
                tail_is_fallback,
                mech,
            };
            packs.insert(pack.to_string(), Arc::new(loaded));
        }
        // As in BGS, `sniper_A` plays `sniper_B`'s tail.
        let shared = packs
            .get("sniper_B")
            .map(|p| p.tail.clone())
            .filter(|t| !t.is_empty());
        if let (Some(tail), Some(pack)) = (shared, packs.get_mut("sniper_A")) {
            let pack = Arc::make_mut(pack);
            (pack.tail, pack.tail_is_fallback) = (tail, false);
        }
        Ok(Self { packs })
    }

    pub fn pack(&self, key: &str) -> Option<&Arc<Pack>> {
        self.packs.get(key)
    }

    pub fn len(&self) -> usize {
        self.packs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.packs.is_empty()
    }
}

//! Saving and loading sessions: a directory with `session.toml`, one WAV per loop layer
//! (`t<track>-l<layer>.wav`) and one per custom pad sample (`pad<n>.wav`).
//!
//! Saving is asynchronous: the engine copies the loops in chunks (see
//! [`engine::looper::ExportJob`]), then a worker thread writes the files. Loading reads the
//! files on a worker thread too, so the GUI never stalls.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use engine::gate::GateSettings;
use engine::looper::{
    ExportItem, ExportJob, MAX_LENGTH, SessionData, TRACKS, TrackData, TrackState,
};
use engine::midi::PADS;
use engine::{Command, Controller};
use serde::{Deserialize, Serialize};

use crate::audiofile;
use crate::pads::PadBank;
use crate::state::Mirror;

const FILE: &str = "session.toml";
const VERSION: u32 = 1;

#[derive(Serialize, Deserialize, Clone)]
pub struct Meta {
    pub version: u32,
    pub sample_rate: u32,
    pub beats_per_bar: u32,
    #[serde(rename = "loop")]
    pub loop_: Option<LoopMeta>,
    pub mix: MixMeta,
    #[serde(default)]
    pub tracks: Vec<TrackMeta>,
    #[serde(default)]
    pub pads: Vec<PadMeta>,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct LoopMeta {
    pub len: u64,
    pub bars: u32,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct MixMeta {
    pub params: Vec<f32>,
    pub metronome: bool,
    /// Noise gate per input.
    #[serde(default)]
    pub gates: Vec<GateMeta>,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct GateMeta {
    pub enabled: bool,
    pub threshold_db: f32,
}

fn one() -> u32 {
    1
}

#[derive(Serialize, Deserialize, Clone)]
pub struct TrackMeta {
    pub index: usize,
    pub input: u8,
    pub muted: bool,
    pub volume: f32,
    /// Length as a multiple of the base loop.
    #[serde(default = "one")]
    pub length: u32,
    pub layers: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct PadMeta {
    pub index: usize,
    pub name: String,
    pub file: String,
}

/// A session read from disk, ready to be applied.
pub struct Loaded {
    pub name: String,
    pub data: SessionData,
    pub pads: Vec<(usize, String, Vec<f32>)>,
    pub params: Vec<f32>,
    pub metronome: bool,
    pub gates: Vec<GateSettings>,
}

pub enum Outcome {
    Saved { name: String, path: PathBuf },
    Loaded(Box<Loaded>),
    Failed(String),
}

struct PendingSave {
    name: String,
    meta: Meta,
    pads: Vec<(usize, Vec<f32>)>,
}

pub struct Sessions {
    dir: PathBuf,
    sample_rate: u32,
    pending: Option<PendingSave>,
    results: Option<Receiver<Outcome>>,
}

impl Sessions {
    pub fn new(dir: PathBuf, sample_rate: u32) -> Self {
        Sessions {
            dir,
            sample_rate,
            pending: None,
            results: None,
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn busy(&self) -> bool {
        self.pending.is_some() || self.results.is_some()
    }

    /// Saved sessions, newest first.
    pub fn list(&self) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut found: Vec<(SystemTime, String)> = entries
            .flatten()
            .filter(|e| e.path().join(FILE).is_file())
            .map(|e| {
                let modified = e
                    .path()
                    .join(FILE)
                    .metadata()
                    .and_then(|m| m.modified())
                    .unwrap_or(UNIX_EPOCH);
                (modified, e.file_name().to_string_lossy().into_owned())
            })
            .collect();
        found.sort_by_key(|f| std::cmp::Reverse(f.0));
        found.into_iter().map(|(_, n)| n).collect()
    }

    /// Starts saving under `name` (a directory name).
    pub fn save(
        &mut self,
        name: &str,
        mirror: &Mirror,
        beats_per_bar: u32,
        pads: &PadBank,
        ctl: &mut Controller,
    ) -> Result<()> {
        let name = sanitize(name)?;
        if self.busy() {
            bail!("poprzedni zapis lub odczyt jeszcze trwa");
        }
        let mut meta = Meta {
            version: VERSION,
            sample_rate: self.sample_rate,
            beats_per_bar,
            loop_: mirror.loop_info.map(|(len, bars)| LoopMeta { len, bars }),
            mix: MixMeta {
                params: mirror.params.to_vec(),
                metronome: mirror.metronome,
                gates: mirror
                    .gates
                    .iter()
                    .map(|g| GateMeta {
                        enabled: g.enabled,
                        threshold_db: g.threshold_db,
                    })
                    .collect(),
            },
            tracks: Vec::new(),
            pads: Vec::new(),
        };
        let pad_data: Vec<(usize, Vec<f32>)> = (0..PADS)
            .filter_map(|p| pads.custom(p).map(|d| (p, d.to_vec())))
            .collect();
        for (pad, _) in &pad_data {
            meta.pads.push(PadMeta {
                index: *pad,
                name: pads.name(*pad).to_string(),
                file: format!("pad{}.wav", pad + 1),
            });
        }

        let mut items = Vec::new();
        if let Some((len, _)) = mirror.loop_info {
            for (tr, info) in mirror.tracks.iter().enumerate() {
                // Unfinished recordings are not saved.
                if !matches!(info.state, TrackState::Playing | TrackState::Overdubbing) {
                    continue;
                }
                let mut layers = Vec::new();
                let track_len = len as usize * info.length.max(1) as usize;
                for layer in 0..info.layers as usize {
                    items.push(ExportItem {
                        track: tr,
                        layer,
                        data: vec![0.0; track_len].into_boxed_slice(),
                    });
                    layers.push(format!("t{}-l{}.wav", tr + 1, layer + 1));
                }
                meta.tracks.push(TrackMeta {
                    index: tr,
                    input: info.input,
                    muted: info.muted,
                    volume: info.volume,
                    length: info.length,
                    layers,
                });
            }
        }

        let pending = PendingSave {
            name,
            meta,
            pads: pad_data,
        };
        if items.is_empty() {
            self.write(pending, Vec::new());
        } else {
            if ctl
                .send(Command::Export(Box::new(ExportJob::new(items))))
                .is_err()
            {
                bail!("kolejka poleceń pełna");
            }
            self.pending = Some(pending);
        }
        Ok(())
    }

    fn write(&mut self, save: PendingSave, items: Vec<ExportItem>) {
        let (tx, rx) = mpsc::channel();
        let dir = self.dir.clone();
        std::thread::spawn(move || {
            let name = save.name.clone();
            let outcome = match write_session(&dir, save, items) {
                Ok(path) => Outcome::Saved { name, path },
                Err(e) => Outcome::Failed(format!("zapis sesji nie powiódł się: {e:#}")),
            };
            let _ = tx.send(outcome);
        });
        self.results = Some(rx);
    }

    /// Starts loading a saved session: a name from the sessions directory, or a path to
    /// a session directory anywhere (e.g. a copy on a USB stick).
    pub fn load(&mut self, name: &str) -> Result<()> {
        if self.busy() {
            bail!("poprzedni zapis lub odczyt jeszcze trwa");
        }
        let (tx, rx) = mpsc::channel();
        let (dir, name) = if name.contains('/') {
            let dir = PathBuf::from(name.trim_end_matches('/'));
            let name = dir
                .file_name()
                .map_or_else(|| name.to_string(), |n| n.to_string_lossy().into_owned());
            (dir, name)
        } else {
            (self.dir.join(sanitize(name)?), name.trim().to_string())
        };
        let sample_rate = self.sample_rate;
        std::thread::spawn(move || {
            let outcome = match read_session(&dir, sample_rate) {
                Ok(mut loaded) => {
                    loaded.name = name;
                    Outcome::Loaded(Box::new(loaded))
                }
                Err(e) => Outcome::Failed(format!("wczytanie sesji nie powiodło się: {e:#}")),
            };
            let _ = tx.send(outcome);
        });
        self.results = Some(rx);
        Ok(())
    }

    /// Call regularly: finishes saves once the engine delivered the audio and reports
    /// finished work.
    pub fn poll(&mut self, ctl: &mut Controller) -> Option<Outcome> {
        if self.pending.is_some()
            && let Some(job) = ctl.take_export()
        {
            let save = self.pending.take()?;
            if !job.complete {
                return Some(Outcome::Failed(
                    "ścieżki zmieniły się podczas zapisu - spróbuj ponownie".into(),
                ));
            }
            self.write(save, job.items);
        }
        let outcome = self.results.as_ref()?.try_recv().ok()?;
        self.results = None;
        Some(outcome)
    }
}

/// Applies a loaded session: loops, pads and mix.
pub fn apply(loaded: Loaded, ctl: &mut Controller, pads: &mut PadBank) {
    let _ = ctl.send(Command::LoadSession(Box::new(loaded.data)));
    let mut custom = [false; PADS];
    for (pad, name, data) in loaded.pads {
        if pad < PADS {
            custom[pad] = true;
            pads.set(ctl, pad, name, data);
        }
    }
    for (pad, is_custom) in custom.iter().enumerate() {
        if !is_custom && pads.custom(pad).is_some() {
            pads.reset(ctl, pad);
        }
    }
    for (param, value) in engine::Param::ALL.iter().zip(loaded.params) {
        let _ = ctl.send(Command::SetParam(*param, value));
    }
    let _ = ctl.send(Command::SetMetronome(loaded.metronome));
    for (input, settings) in loaded.gates.into_iter().enumerate() {
        let _ = ctl.send(Command::SetGate { input, settings });
    }
}

fn sanitize(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty()
        || name.starts_with('.')
        || name.contains(['/', '\\'])
        || name.chars().any(char::is_control)
    {
        bail!("niepoprawna nazwa sesji: {name:?}");
    }
    Ok(name.to_string())
}

fn write_session(dir: &Path, save: PendingSave, items: Vec<ExportItem>) -> Result<PathBuf> {
    let final_dir = dir.join(&save.name);
    // Write next to the target first, so a failed save never destroys the previous one.
    let tmp = dir.join(format!(".{}.tmp", save.name));
    if tmp.exists() {
        std::fs::remove_dir_all(&tmp)?;
    }
    std::fs::create_dir_all(&tmp)
        .with_context(|| format!("nie można utworzyć {}", tmp.display()))?;
    let sr = save.meta.sample_rate;
    for item in &items {
        let file = format!("t{}-l{}.wav", item.track + 1, item.layer + 1);
        audiofile::write_mono(&tmp.join(file), &item.data, sr)?;
    }
    for (pad, data) in &save.pads {
        audiofile::write_mono(&tmp.join(format!("pad{}.wav", pad + 1)), data, sr)?;
    }
    std::fs::write(tmp.join(FILE), toml::to_string_pretty(&save.meta)?)?;
    if final_dir.exists() {
        std::fs::remove_dir_all(&final_dir)?;
    }
    std::fs::rename(&tmp, &final_dir)?;
    Ok(final_dir)
}

fn read_session(dir: &Path, sample_rate: u32) -> Result<Loaded> {
    let text = std::fs::read_to_string(dir.join(FILE))
        .with_context(|| format!("brak {}", dir.join(FILE).display()))?;
    let meta: Meta = toml::from_str(&text).context("uszkodzony session.toml")?;
    if meta.version > VERSION {
        bail!("sesja z nowszej wersji programu");
    }

    let mut data = SessionData {
        loop_len: 0,
        bars: 1,
        samples_per_beat: 0.0,
        tracks: Vec::new(),
    };
    if let Some(l) = &meta.loop_ {
        // Loops recorded at another sample rate are converted; the length follows.
        let len = (l.len as f64 * sample_rate as f64 / meta.sample_rate as f64).round() as usize;
        data.loop_len = len as u64;
        data.bars = l.bars.max(1);
        data.samples_per_beat = len as f64 / (data.bars * meta.beats_per_bar.max(1)) as f64;
        data.tracks = (0..TRACKS)
            .map(|_| TrackData {
                length: 1,
                input: 0,
                muted: false,
                volume: 1.0,
                layers: Vec::new(),
            })
            .collect();
        for t in &meta.tracks {
            let Some(track) = data.tracks.get_mut(t.index) else {
                continue;
            };
            track.input = t.input;
            track.muted = t.muted;
            track.volume = t.volume;
            track.length = t.length.clamp(1, MAX_LENGTH);
            for file in &t.layers {
                let mut audio = audiofile::read_mono(&dir.join(file), sample_rate)?;
                audio.resize(len * track.length as usize, 0.0);
                track.layers.push(audio.into_boxed_slice());
            }
        }
    }

    let mut pads = Vec::new();
    for p in &meta.pads {
        let audio = audiofile::read_mono(&dir.join(&p.file), sample_rate)?;
        pads.push((p.index, p.name.clone(), audio));
    }

    Ok(Loaded {
        name: String::new(),
        data,
        pads,
        params: meta.mix.params,
        metronome: meta.mix.metronome,
        gates: meta
            .mix
            .gates
            .iter()
            .map(|g| GateSettings {
                enabled: g.enabled,
                threshold_db: g.threshold_db,
            })
            .collect(),
    })
}

/// Default name for a new session: `sesja-YYYY-MM-DD-HHMM` (UTC).
pub fn default_name() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let (days, rem) = ((secs / 86_400) as i64, secs % 86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "sesja-{year:04}-{month:02}-{day:02}-{:02}{:02}",
        rem / 3600,
        rem % 3600 / 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_path_like_names() {
        assert!(sanitize("../x").is_err());
        assert!(sanitize(".hidden").is_err());
        assert!(sanitize("  ").is_err());
        assert_eq!(sanitize(" moja sesja ").unwrap(), "moja sesja");
    }

    #[test]
    fn default_name_looks_like_a_date() {
        let n = default_name();
        assert!(n.starts_with("sesja-20"), "{n}");
        assert_eq!(n.len(), "sesja-2026-11-29-1530".len());
    }

    #[test]
    fn writes_and_reads_back_a_session() {
        let dir = std::env::temp_dir().join(format!("looper-sessions-{}", std::process::id()));
        let meta = Meta {
            version: VERSION,
            sample_rate: 48_000,
            beats_per_bar: 4,
            loop_: Some(LoopMeta { len: 1000, bars: 1 }),
            mix: MixMeta {
                params: vec![0.9, 0.9, 0.6, 1.0],
                metronome: false,
                gates: vec![GateMeta {
                    enabled: true,
                    threshold_db: -42.0,
                }],
            },
            tracks: vec![TrackMeta {
                index: 2,
                input: 1,
                muted: true,
                volume: 0.7,
                length: 2,
                layers: vec!["t3-l1.wav".into()],
            }],
            pads: vec![PadMeta {
                index: 4,
                name: "bęben".into(),
                file: "pad5.wav".into(),
            }],
        };
        let mut layer = vec![0.0f32; 2000];
        layer[10] = 0.25;
        let save = PendingSave {
            name: "test".into(),
            meta,
            pads: vec![(4, vec![0.5; 20])],
        };
        let items = vec![ExportItem {
            track: 2,
            layer: 0,
            data: layer.clone().into_boxed_slice(),
        }];
        let path = write_session(&dir, save, items).unwrap();
        assert_eq!(path, dir.join("test"));

        let loaded = read_session(&path, 48_000).unwrap();
        assert_eq!(loaded.data.loop_len, 1000);
        assert_eq!(loaded.data.samples_per_beat, 250.0);
        let t = &loaded.data.tracks[2];
        assert_eq!((t.input, t.muted, t.volume, t.length), (1, true, 0.7, 2));
        assert!(loaded.gates[0].enabled && loaded.gates[0].threshold_db == -42.0);
        assert_eq!(&t.layers[0][..], &layer[..]);
        assert_eq!(loaded.pads, vec![(4, "bęben".to_string(), vec![0.5; 20])]);
        assert!(!loaded.metronome);

        // The same session opened at 96 kHz: loops are converted and twice as long.
        let loaded = read_session(&path, 96_000).unwrap();
        assert_eq!(loaded.data.tracks[2].layers[0].len(), 4000);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

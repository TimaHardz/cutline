//! Project files (.cutline): the timeline, canvas and media list as JSON.
//!
//! Media info is not stored; files are probed again on load, so a project
//! still opens after the media was re-encoded or moved (missing files can be
//! relinked by pointing at the folder they moved to).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::model::{bump_ids_past, Timeline};
use crate::probe::{self, MediaInfo};

pub const EXTENSION: &str = "cutline";
const FORMAT_VERSION: u32 = 1;

/// Output canvas size and frame rate.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Canvas {
    pub width: u32,
    pub height: u32,
    pub fps: f64,
}

impl Canvas {
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn short_side(&self) -> u32 {
        self.width.min(self.height)
    }
}

/// Canvas shapes offered in the project inspector. `None` = the source's own shape.
pub const ASPECTS: [(&str, Option<(u32, u32)>); 7] = [
    ("Source", None),
    ("16:9", Some((16, 9))),
    ("9:16", Some((9, 16))),
    ("1:1", Some((1, 1))),
    ("4:5", Some((4, 5))),
    ("4:3", Some((4, 3))),
    ("21:9", Some((21, 9))),
];

/// Canvas size for an aspect ratio, keeping `short` pixels on the short side.
/// Both sides are even, as encoders need.
pub fn canvas_for_aspect(aspect: (u32, u32), short: u32) -> (u32, u32) {
    let even = |v: f64| ((v.round() as u32 + 1) & !1).max(2);
    let (aw, ah) = (aspect.0.max(1) as f64, aspect.1.max(1) as f64);
    let short = short.max(2) as f64;
    if aw >= ah {
        (even(short * aw / ah), even(short))
    } else {
        (even(short), even(short * ah / aw))
    }
}

/// Short label for a canvas shape, e.g. "16:9".
pub fn aspect_label(size: (u32, u32)) -> String {
    let (w, h) = (size.0 as f64, size.1 as f64);
    for (label, ratio) in ASPECTS.iter().skip(1) {
        if let Some((aw, ah)) = ratio {
            if (w / h - *aw as f64 / *ah as f64).abs() < 0.01 {
                return label.to_string();
            }
        }
    }
    format!("{:.2}:1", w / h)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectFile {
    pub version: u32,
    pub canvas: Option<Canvas>,
    #[serde(default)]
    pub background: [u8; 3],
    /// Everything in the media bin, used or not.
    #[serde(default)]
    pub media: Vec<PathBuf>,
    pub timeline: Timeline,
    /// Autosaves only: the project file the work belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<PathBuf>,
}

impl ProjectFile {
    pub fn new(
        canvas: Option<Canvas>,
        background: [u8; 3],
        media: &[Arc<MediaInfo>],
        timeline: &Timeline,
    ) -> Self {
        Self {
            version: FORMAT_VERSION,
            canvas,
            background,
            media: media.iter().map(|m| m.path.clone()).collect(),
            timeline: timeline.clone(),
            origin: None,
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        // Write next to the target, then rename, so a crash never leaves half a file.
        let tmp = path.with_extension("cutline.tmp");
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        std::fs::write(&tmp, json).map_err(|e| format!("couldn't write {}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, path).map_err(|e| format!("couldn't save {}: {e}", path.display()))
    }

    pub fn read(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("couldn't open {}: {e}", path.display()))?;
        let file: Self = serde_json::from_str(&text)
            .map_err(|e| format!("{} isn't a Cutline project: {e}", path.display()))?;
        if file.version > FORMAT_VERSION {
            return Err(
                "This project was saved by a newer Cutline. Update the app to open it.".into(),
            );
        }
        Ok(file)
    }

    /// Every media path the project refers to, without duplicates.
    pub fn all_paths(&self) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = self.media.clone();
        for c in self.timeline.all_clips().filter(|c| !c.is_text()) {
            if !out.contains(&c.path) {
                out.push(c.path.clone());
            }
        }
        out
    }
}

/// Result of probing a project's media.
pub struct Loaded {
    pub file: ProjectFile,
    pub media: Vec<Arc<MediaInfo>>,
    pub missing: Vec<PathBuf>,
}

/// Probes every file the project uses and attaches the info to its clips.
/// Clips whose file is missing keep a placeholder until relinked.
pub fn load(file: ProjectFile) -> Loaded {
    let mut media = Vec::new();
    let mut missing = Vec::new();
    for path in file.all_paths() {
        match probe::probe(&path) {
            Ok(info) => media.push(Arc::new(info)),
            Err(_) => missing.push(path),
        }
    }
    let mut loaded = Loaded {
        file,
        media,
        missing,
    };
    attach(&mut loaded);
    loaded
}

/// Looks for missing files by name inside `dir` (and one level below).
pub fn relink(loaded: &mut Loaded, dir: &Path) -> usize {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                if let Ok(sub) = std::fs::read_dir(&p) {
                    candidates.extend(sub.flatten().map(|e| e.path()));
                }
            } else {
                candidates.push(p);
            }
        }
    }
    let mut found = 0;
    let missing = std::mem::take(&mut loaded.missing);
    for old in missing {
        let name = old.file_name();
        let hit = candidates
            .iter()
            .find(|c| c.file_name() == name)
            .and_then(|c| probe::probe(c).ok());
        match hit {
            Some(info) => {
                let new = info.path.clone();
                for c in loaded
                    .file
                    .timeline
                    .all_clips_mut()
                    .filter(|c| c.path == old)
                {
                    c.path = new.clone();
                }
                for p in loaded.file.media.iter_mut().filter(|p| **p == old) {
                    *p = new.clone();
                }
                loaded.media.push(Arc::new(info));
                found += 1;
            }
            None => loaded.missing.push(old),
        }
    }
    attach(loaded);
    found
}

fn attach(loaded: &mut Loaded) {
    let mut max_id = 0;
    for t in loaded
        .file
        .timeline
        .video
        .iter()
        .chain(&loaded.file.timeline.audio)
    {
        max_id = max_id.max(t.id);
    }
    let canvas = loaded.file.canvas.map_or((1920, 1080), |c| c.size());
    for c in loaded.file.timeline.all_clips_mut() {
        max_id = max_id.max(c.id);
        if c.is_text() {
            c.media = crate::model::text_media(canvas);
            continue;
        }
        c.media = match loaded.media.iter().find(|m| m.path == c.path) {
            Some(m) => m.clone(),
            // Placeholder: keeps the clip's length so the timeline stays intact.
            None => Arc::new(MediaInfo {
                path: c.path.clone(),
                duration_s: c.src_out,
                ..Default::default()
            }),
        };
    }
    for m in &loaded.file.timeline.markers {
        max_id = max_id.max(m.id);
    }
    bump_ids_past(max_id);
}

/// Where autosaves go: %APPDATA%\Cutline on Windows, ~/.config/cutline elsewhere.
pub fn autosave_path() -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .map(|p| p.join("Cutline"))
        .or_else(|| {
            std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config").join("cutline"))
        })?;
    Some(base.join(format!("autosave.{EXTENSION}")))
}

/// Display name for a project path ("Untitled project" before the first save).
pub fn display_name(path: Option<&Path>) -> String {
    path.and_then(|p| p.file_stem())
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Untitled project".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aspect_canvases_keep_the_short_side() {
        assert_eq!(canvas_for_aspect((16, 9), 1440), (2560, 1440));
        assert_eq!(canvas_for_aspect((9, 16), 1440), (1440, 2560));
        assert_eq!(canvas_for_aspect((1, 1), 1080), (1080, 1080));
        assert_eq!(canvas_for_aspect((4, 5), 1080), (1080, 1350));
        assert_eq!(canvas_for_aspect((21, 9), 1080), (2520, 1080));
        assert_eq!(aspect_label((1080, 1920)), "9:16");
        assert_eq!(aspect_label((2560, 1440)), "16:9");
    }

    #[test]
    fn round_trips_and_relinks() {
        let dir = std::env::temp_dir().join(format!("cutline-project-{}", std::process::id()));
        let moved = dir.join("moved");
        std::fs::create_dir_all(&moved).unwrap();
        // A tiny WAV is enough to probe.
        let wav = moved.join("beep.wav");
        write_wav(&wav);

        let gone = dir.join("old").join("beep.wav");
        let media = Arc::new(MediaInfo {
            path: gone.clone(),
            duration_s: 1.0,
            ..Default::default()
        });
        let mut timeline = Timeline::default();
        let id = timeline.append(media.clone());
        let (marker, _) = timeline.add_marker(0.5, 0.01);
        timeline.markers[0].note = "somebody laughing".into();
        let canvas = Some(Canvas {
            width: 1920,
            height: 1080,
            fps: 30.0,
        });
        let file = ProjectFile::new(canvas, [10, 20, 30], &[media], &timeline);
        let path = dir.join("test.cutline");
        file.save(&path).unwrap();

        let read = ProjectFile::read(&path).unwrap();
        assert_eq!(read.canvas, canvas);
        assert_eq!(read.background, [10, 20, 30]);
        assert_eq!(read.timeline.markers, timeline.markers);
        // Projects from before markers existed still open.
        let mut old = serde_json::to_value(&read).unwrap();
        old["timeline"].as_object_mut().unwrap().remove("markers");
        let old: ProjectFile = serde_json::from_value(old).unwrap();
        assert!(old.timeline.markers.is_empty());
        let mut loaded = load(read);
        assert_eq!(loaded.missing, vec![gone]);
        assert_eq!(relink(&mut loaded, &dir), 1);
        assert!(loaded.missing.is_empty());
        let r = loaded.file.timeline.find(id).unwrap();
        let clip = loaded.file.timeline.get(r).unwrap();
        assert_eq!(clip.path, wav);
        assert!(clip.media.audio.is_some());
        // Ids from the file are never reused.
        assert!(crate::model::new_id() > id.max(marker));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn write_wav(path: &Path) {
        let rate = 8000u32;
        let samples: Vec<i16> = (0..rate)
            .map(|i| ((i as f32 * 0.1).sin() * 8000.0) as i16)
            .collect();
        let data_len = samples.len() as u32 * 2;
        let mut b = Vec::new();
        b.extend_from_slice(b"RIFF");
        b.extend_from_slice(&(36 + data_len).to_le_bytes());
        b.extend_from_slice(b"WAVEfmt ");
        b.extend_from_slice(&16u32.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&rate.to_le_bytes());
        b.extend_from_slice(&(rate * 2).to_le_bytes());
        b.extend_from_slice(&2u16.to_le_bytes());
        b.extend_from_slice(&16u16.to_le_bytes());
        b.extend_from_slice(b"data");
        b.extend_from_slice(&data_len.to_le_bytes());
        for s in samples {
            b.extend_from_slice(&s.to_le_bytes());
        }
        std::fs::write(path, b).unwrap();
    }
}

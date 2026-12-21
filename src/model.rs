//! The project: imported media and a single magnetic track of clips.
//!
//! Clips sit back to back, so a clip's timeline position is the sum of the
//! clips before it. Splitting, trimming and deleting keep the track gap-free
//! (ripple behaviour), like the main track in CapCut.

use std::path::PathBuf;
use std::sync::Arc;

use crate::probe::MediaInfo;

/// How long an image clip lasts when first added.
pub const IMAGE_CLIP_SECONDS: f64 = 5.0;

#[derive(Debug, Clone, PartialEq)]
pub struct Clip {
    pub media: Arc<MediaInfo>,
    /// Start of the used range in the source file, seconds.
    pub src_in: f64,
    /// End of the used range in the source file, seconds.
    pub src_out: f64,
}

impl Clip {
    pub fn new(media: Arc<MediaInfo>) -> Self {
        let out = if media.is_image() {
            IMAGE_CLIP_SECONDS
        } else {
            media.duration_s
        };
        Self {
            media,
            src_in: 0.0,
            src_out: out,
        }
    }

    pub fn duration(&self) -> f64 {
        self.src_out - self.src_in
    }

    pub fn path(&self) -> &PathBuf {
        &self.media.path
    }

    /// Longest this clip can be on the right (images can stretch freely).
    fn max_src_out(&self) -> f64 {
        if self.media.is_image() {
            f64::MAX
        } else {
            self.media.duration_s
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Track {
    pub clips: Vec<Clip>,
}

/// Where a timeline time falls inside the track.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Hit {
    pub index: usize,
    /// Timeline time where this clip starts.
    pub clip_start: f64,
    /// Matching time inside the source file.
    pub src_time: f64,
}

impl Track {
    pub fn duration(&self) -> f64 {
        self.clips.iter().map(Clip::duration).sum()
    }

    pub fn clip_start(&self, index: usize) -> f64 {
        self.clips[..index].iter().map(Clip::duration).sum()
    }

    /// The clip under timeline time `t` (end-exclusive).
    pub fn hit(&self, t: f64) -> Option<Hit> {
        let mut start = 0.0;
        for (index, clip) in self.clips.iter().enumerate() {
            let end = start + clip.duration();
            if t >= start && t < end {
                return Some(Hit {
                    index,
                    clip_start: start,
                    src_time: clip.src_in + (t - start),
                });
            }
            start = end;
        }
        None
    }

    /// Splits the clip under `t` in two. Returns false if `t` is not inside a clip
    /// or is within `min_len` of a clip edge.
    pub fn split(&mut self, t: f64, min_len: f64) -> bool {
        let Some(hit) = self.hit(t) else { return false };
        let clip = &self.clips[hit.index];
        if hit.src_time - clip.src_in < min_len || clip.src_out - hit.src_time < min_len {
            return false;
        }
        let mut right = clip.clone();
        right.src_in = hit.src_time;
        self.clips[hit.index].src_out = hit.src_time;
        self.clips.insert(hit.index + 1, right);
        true
    }

    /// Moves a clip's start in the source by `delta` seconds, clamped.
    pub fn trim_start(&mut self, index: usize, new_src_in: f64, min_len: f64) {
        let clip = &mut self.clips[index];
        clip.src_in = new_src_in.clamp(0.0, clip.src_out - min_len);
    }

    pub fn trim_end(&mut self, index: usize, new_src_out: f64, min_len: f64) {
        let clip = &mut self.clips[index];
        let max = clip.max_src_out();
        clip.src_out = new_src_out.clamp(clip.src_in + min_len, max);
    }

    pub fn remove(&mut self, index: usize) {
        if index < self.clips.len() {
            self.clips.remove(index);
        }
    }
}

/// Unlimited undo/redo by snapshotting the track. Tracks are small (paths are
/// shared through `Arc`), so a snapshot per edit is cheap.
#[derive(Default)]
pub struct History {
    undo: Vec<Track>,
    redo: Vec<Track>,
}

impl History {
    /// Call before changing `track`.
    pub fn record(&mut self, track: &Track) {
        if self.undo.last() != Some(track) {
            self.undo.push(track.clone());
            self.redo.clear();
        }
    }

    pub fn undo(&mut self, track: &mut Track) -> bool {
        match self.undo.pop() {
            Some(prev) => {
                self.redo.push(std::mem::replace(track, prev));
                true
            }
            None => false,
        }
    }

    pub fn redo(&mut self, track: &mut Track) -> bool {
        match self.redo.pop() {
            Some(next) => {
                self.undo.push(std::mem::replace(track, next));
                true
            }
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe::{MediaInfo, VideoInfo};

    fn media(name: &str, dur: f64) -> Arc<MediaInfo> {
        Arc::new(MediaInfo {
            path: PathBuf::from(name),
            container: "mp4".into(),
            duration_s: dur,
            bitrate_kbps: None,
            video: Some(VideoInfo {
                codec: "h264".into(),
                width: 1920,
                height: 1080,
                fps: 30.0,
                variable_frame_rate: false,
            }),
            audio: None,
        })
    }

    fn track() -> Track {
        Track {
            clips: vec![Clip::new(media("a", 10.0)), Clip::new(media("b", 5.0))],
        }
    }

    #[test]
    fn hits_and_duration() {
        let t = track();
        assert_eq!(t.duration(), 15.0);
        assert_eq!(t.hit(0.0).unwrap().index, 0);
        let h = t.hit(12.0).unwrap();
        assert_eq!((h.index, h.clip_start, h.src_time), (1, 10.0, 2.0));
        assert!(t.hit(15.0).is_none());
    }

    #[test]
    fn split_keeps_duration() {
        let mut t = track();
        assert!(t.split(4.0, 0.01));
        assert_eq!(t.clips.len(), 3);
        assert_eq!((t.clips[0].src_in, t.clips[0].src_out), (0.0, 4.0));
        assert_eq!((t.clips[1].src_in, t.clips[1].src_out), (4.0, 10.0));
        assert_eq!(t.duration(), 15.0);
        assert!(!t.split(4.0, 0.01), "no split exactly on an edge");
    }

    #[test]
    fn trims_are_clamped() {
        let mut t = track();
        t.trim_start(0, -3.0, 0.1);
        assert_eq!(t.clips[0].src_in, 0.0);
        t.trim_start(0, 9.99, 0.1);
        assert!((t.clips[0].src_in - 9.9).abs() < 1e-9);
        t.trim_end(1, 99.0, 0.1);
        assert_eq!(t.clips[1].src_out, 5.0);
        t.trim_end(1, 2.0, 0.1);
        assert_eq!(t.clips[1].src_out, 2.0);
        assert!((t.duration() - 2.1).abs() < 1e-9);
    }

    #[test]
    fn undo_redo() {
        let mut t = track();
        let mut h = History::default();
        h.record(&t);
        t.remove(0);
        assert_eq!(t.clips.len(), 1);
        assert!(h.undo(&mut t));
        assert_eq!(t.clips.len(), 2);
        assert!(h.redo(&mut t));
        assert_eq!(t.clips.len(), 1);
        assert!(!h.redo(&mut t));
    }
}

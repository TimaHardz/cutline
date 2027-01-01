//! The project timeline: video tracks (index 0 is the main track, higher
//! indices draw on top) and audio tracks.
//!
//! The main track is magnetic like CapCut's: its clips always sit back to
//! back, so deleting or trimming closes the gap. Clips on other tracks keep
//! their own start time, so they can sit anywhere, with gaps.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::probe::MediaInfo;

/// How long an image clip lasts when first added.
pub const IMAGE_CLIP_SECONDS: f64 = 5.0;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

pub fn new_id() -> u64 {
    NEXT_ID.fetch_add(1, Ordering::Relaxed)
}

/// Ensures ids loaded from a project file are never handed out again.
pub fn bump_ids_past(id: u64) {
    NEXT_ID.fetch_max(id + 1, Ordering::Relaxed);
}

/// Placement of a clip on the canvas.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Transform {
    /// Centre offset as a fraction of canvas width/height (0 = centred).
    pub x: f32,
    pub y: f32,
    /// 1.0 = fit inside the canvas.
    pub scale: f32,
    /// Extra width and height factors, for frames resized freely by an edge.
    /// Equal values keep the source's proportions.
    pub stretch: [f32; 2],
    pub opacity: f32,
    /// Crop from each side as a fraction of the source: left, top, right, bottom.
    pub crop: [f32; 4],
    pub flip_h: bool,
    pub flip_v: bool,
}

impl Default for Transform {
    fn default() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            scale: 1.0,
            stretch: [1.0; 2],
            opacity: 1.0,
            crop: [0.0; 4],
            flip_h: false,
            flip_v: false,
        }
    }
}

/// Colour correction of a clip. Neutral values change nothing.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ColorAdjust {
    /// Added to the brightness, -0.5 to 0.5.
    pub brightness: f32,
    /// 1 = unchanged, 0.5 to 2.
    pub contrast: f32,
    /// 1 = unchanged, 0 = grey, up to 2.
    pub saturation: f32,
    /// -1 = cool (blue) to 1 = warm (orange).
    pub temperature: f32,
}

impl Default for ColorAdjust {
    fn default() -> Self {
        Self {
            brightness: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            temperature: 0.0,
        }
    }
}

impl ColorAdjust {
    pub fn is_neutral(&self) -> bool {
        *self == Self::default()
    }

    /// Red and blue gains for the temperature; green stays.
    pub fn temperature_gains(&self) -> (f32, f32) {
        let k = self.temperature.clamp(-1.0, 1.0) * 0.18;
        (1.0 + k, 1.0 - k)
    }
}

/// A text clip's content and look. It renders onto a transparent layer the
/// size of the canvas; the clip's transform moves it around.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TextStyle {
    pub content: String,
    /// Font family name; empty = the built-in font.
    pub font: String,
    /// Letter height in pixels on a 1080-pixel-tall canvas.
    pub size: f32,
    pub color: [u8; 4],
    /// Outline width in pixels on a 1080-pixel-tall canvas; 0 = none.
    pub outline: f32,
    pub outline_color: [u8; 4],
}

impl Default for TextStyle {
    fn default() -> Self {
        Self {
            content: "Your text".into(),
            font: String::new(),
            size: 96.0,
            color: [255, 255, 255, 255],
            outline: 6.0,
            outline_color: [0, 0, 0, 255],
        }
    }
}

/// Path stored for text clips; they have no file.
pub const TEXT_PATH: &str = "<text>";

/// Stand-in media for text clips: a still "image" the size of the canvas.
pub fn text_media(canvas: (u32, u32)) -> Arc<MediaInfo> {
    Arc::new(MediaInfo {
        path: PathBuf::from(TEXT_PATH),
        container: "image2".into(),
        duration_s: 0.0,
        bitrate_kbps: None,
        video: Some(crate::probe::VideoInfo {
            codec: "text".into(),
            width: canvas.0,
            height: canvas.1,
            fps: 30.0,
            variable_frame_rate: false,
        }),
        audio: None,
    })
}

/// Where a layer lands on the canvas, in canvas pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placement {
    /// Rectangle the whole (uncropped) source would cover: x, y, w, h.
    pub full: [f32; 4],
    /// Visible rectangle after cropping.
    pub visible: [f32; 4],
}

impl Transform {
    pub fn placement(&self, src: (u32, u32), canvas: (u32, u32)) -> Placement {
        let (sw, sh) = (src.0.max(1) as f32, src.1.max(1) as f32);
        let (cw, ch) = (canvas.0 as f32, canvas.1 as f32);
        let [l, t, r, b] = self.crop;
        let vis_w = sw * (1.0 - l - r).max(0.01);
        let vis_h = sh * (1.0 - t - b).max(0.01);
        // "Fit" uses the cropped size, so cropping zooms in like CapCut.
        let fit = (cw / vis_w).min(ch / vis_h) * self.scale;
        let (kx, ky) = (fit * self.stretch[0], fit * self.stretch[1]);
        let (fw, fh) = (sw * kx, sh * ky);
        let (vw, vh) = (vis_w * kx, vis_h * ky);
        let vx = cw / 2.0 + self.x * cw - vw / 2.0;
        let vy = ch / 2.0 + self.y * ch - vh / 2.0;
        // Flipping mirrors which side the crop comes from.
        let fx = vx - fw * if self.flip_h { r } else { l };
        let fy = vy - fh * if self.flip_v { b } else { t };
        Placement {
            full: [fx, fy, fw, fh],
            visible: [vx, vy, vw, vh],
        }
    }

    /// Scale that makes the clip, in its own proportions, cover the whole canvas.
    pub fn fill_scale(&self, src: (u32, u32), canvas: (u32, u32)) -> f32 {
        let [l, t, r, b] = self.crop;
        let vis_w = src.0 as f32 * (1.0 - l - r).max(0.01);
        let vis_h = src.1 as f32 * (1.0 - t - b).max(0.01);
        let fit = (canvas.0 as f32 / vis_w).min(canvas.1 as f32 / vis_h);
        let fill = (canvas.0 as f32 / vis_w).max(canvas.1 as f32 / vis_h);
        fill / fit
    }
}

/// Where to line a clip's frame up on the canvas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlignTo {
    Left,
    CenterX,
    Right,
    Top,
    CenterY,
    Bottom,
}

/// Smallest side of a frame in canvas pixels, and the largest as a multiple
/// of the canvas.
const MIN_FRAME_PX: f32 = 8.0;
const MAX_FRAME: f32 = 10.0;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Clip {
    pub id: u64,
    /// Filled in after loading; the file stores only `path`.
    #[serde(skip)]
    pub media: Arc<MediaInfo>,
    pub path: PathBuf,
    /// Timeline time where the clip starts.
    pub start: f64,
    /// Used range of the source file, seconds.
    pub src_in: f64,
    pub src_out: f64,
    #[serde(default)]
    pub transform: Transform,
    #[serde(default = "one")]
    pub volume: f32,
    #[serde(default)]
    pub fade_in: f64,
    #[serde(default)]
    pub fade_out: f64,
    /// Video clip whose audio was detached (or muted).
    #[serde(default)]
    pub audio_muted: bool,
    /// Playback speed: 2.0 plays twice as fast (and lasts half as long).
    #[serde(default = "one_f64")]
    pub speed: f64,
    #[serde(default, skip_serializing_if = "ColorAdjust::is_neutral")]
    pub color: ColorAdjust,
    /// Picture fades in and out, in seconds.
    #[serde(default)]
    pub picture_fade_in: f64,
    #[serde(default)]
    pub picture_fade_out: f64,
    /// Main track only: seconds this clip overlaps the previous one,
    /// cross-fading from it.
    #[serde(default)]
    pub xfade: f64,
    /// Set by the main track layout: how long the next clip fades over this one.
    #[serde(skip)]
    pub xfade_out: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<TextStyle>,
}

fn one_f64() -> f64 {
    1.0
}

pub const SPEED_RANGE: std::ops::RangeInclusive<f64> = 0.25..=100.0;

/// Above this speed a clip is silent: the sound would be an unrecognisable
/// chirp, and decoding it that fast would hold up playback and exports.
pub const MAX_SOUND_SPEED: f64 = 16.0;

/// Speeding a clip up never makes it shorter than this (one frame at 30 fps),
/// so it can't vanish from the timeline or the export.
const MIN_SPED_UP_S: f64 = 1.0 / 30.0;

fn one() -> f32 {
    1.0
}

impl Clip {
    pub fn new(media: Arc<MediaInfo>) -> Self {
        let out = if media.is_image() {
            IMAGE_CLIP_SECONDS
        } else {
            media.duration_s
        };
        Self {
            id: new_id(),
            path: media.path.clone(),
            media,
            start: 0.0,
            src_in: 0.0,
            src_out: out,
            transform: Transform::default(),
            volume: 1.0,
            fade_in: 0.0,
            fade_out: 0.0,
            audio_muted: false,
            speed: 1.0,
            color: ColorAdjust::default(),
            picture_fade_in: 0.0,
            picture_fade_out: 0.0,
            xfade: 0.0,
            xfade_out: 0.0,
            text: None,
        }
    }

    pub fn new_text(canvas: (u32, u32), style: TextStyle) -> Self {
        let mut c = Self::new(text_media(canvas));
        c.text = Some(style);
        c
    }

    pub fn is_text(&self) -> bool {
        self.text.is_some()
    }

    /// The clip's frame on the canvas: x, y, w, h in canvas pixels. For text
    /// this hugs the words, not the canvas-sized layer they are drawn on.
    pub fn frame(&self, canvas: (u32, u32)) -> Option<[f32; 4]> {
        let v = self.media.video.as_ref()?;
        let p = self.transform.placement((v.width, v.height), canvas);
        let Some(style) = &self.text else {
            return Some(p.visible);
        };
        let (kw, kh) = crate::text::extent(style, canvas);
        let [fx, fy, fw, fh] = p.full;
        let [vx, vy, vw, vh] = p.visible;
        let x0 = (fx + fw * (1.0 - kw) / 2.0).max(vx);
        let y0 = (fy + fh * (1.0 - kh) / 2.0).max(vy);
        let x1 = (fx + fw * (1.0 + kw) / 2.0).min(vx + vw);
        let y1 = (fy + fh * (1.0 + kh) / 2.0).min(vy + vh);
        // Cropped down to nothing: fall back to the layer itself.
        if x1 - x0 < 1.0 || y1 - y0 < 1.0 {
            return Some(p.visible);
        }
        Some([x0, y0, x1 - x0, y1 - y0])
    }

    /// Moves and resizes the clip so its frame becomes `to` (x, y, w, h).
    /// Width and height are independent; the picture stretches to fit.
    pub fn set_frame(&mut self, canvas: (u32, u32), to: [f32; 4]) {
        let Some(from) = self.frame(canvas) else {
            return;
        };
        let (cw, ch) = (canvas.0 as f32, canvas.1 as f32);
        let kx = to[2].clamp(MIN_FRAME_PX, cw * MAX_FRAME) / from[2];
        let ky = to[3].clamp(MIN_FRAME_PX, ch * MAX_FRAME) / from[3];
        let tr = &mut self.transform;
        if to[2..] == from[2..] {
            // Only moving: leave the size exactly as it is.
        } else if (kx - ky).abs() < 1e-4 {
            tr.scale *= kx;
        } else {
            tr.stretch[0] *= kx;
            tr.stretch[1] *= ky;
        }
        if let Some(now) = self.frame(canvas) {
            self.transform.x += (to[0] - now[0]) / cw;
            self.transform.y += (to[1] - now[1]) / ch;
        }
    }

    /// Moves the clip so its frame touches a side of the canvas or sits in
    /// the middle, without changing the other direction.
    pub fn align(&mut self, canvas: (u32, u32), to: AlignTo) {
        let Some([x, y, w, h]) = self.frame(canvas) else {
            return;
        };
        let (cw, ch) = (canvas.0 as f32, canvas.1 as f32);
        let tr = &mut self.transform;
        match to {
            AlignTo::Left => tr.x -= x / cw,
            AlignTo::CenterX => tr.x += ((cw - w) / 2.0 - x) / cw,
            AlignTo::Right => tr.x += (cw - w - x) / cw,
            AlignTo::Top => tr.y -= y / ch,
            AlignTo::CenterY => tr.y += ((ch - h) / 2.0 - y) / ch,
            AlignTo::Bottom => tr.y += (ch - h - y) / ch,
        }
    }

    /// Audio fades including any cross-fade with the neighbours.
    pub fn audio_fade_in(&self) -> f64 {
        self.fade_in.max(self.xfade)
    }

    pub fn audio_fade_out(&self) -> f64 {
        self.fade_out.max(self.xfade_out)
    }

    /// Picture opacity factor at timeline time `t`, from the picture fades
    /// and a cross-fade. On the main track the picture fades to the
    /// background colour (black unless changed).
    pub fn picture_at(&self, t: f64) -> f32 {
        let ramp = |x: f64, d: f64| {
            if d > 0.0 {
                (x / d).clamp(0.0, 1.0) as f32
            } else {
                1.0
            }
        };
        ramp(t - self.start, self.picture_fade_in.max(self.xfade))
            * ramp(self.end() - t, self.picture_fade_out)
    }

    /// Length on the timeline.
    pub fn duration(&self) -> f64 {
        (self.src_out - self.src_in) / self.speed
    }

    /// Length of the used part of the source file.
    pub fn src_duration(&self) -> f64 {
        self.src_out - self.src_in
    }

    pub fn end(&self) -> f64 {
        self.start + self.duration()
    }

    pub fn path(&self) -> &PathBuf {
        &self.path
    }

    pub fn contains(&self, t: f64) -> bool {
        t >= self.start && t < self.end()
    }

    pub fn src_at(&self, t: f64) -> f64 {
        self.src_in + (t - self.start) * self.speed
    }

    fn max_src_out(&self) -> f64 {
        if self.media.is_image() {
            f64::MAX
        } else {
            self.media.duration_s
        }
    }

    /// The fastest this clip can go: short clips stop at one frame long. One
    /// that was trimmed shorter than that keeps the speed it has.
    pub fn max_speed(&self) -> f64 {
        (self.src_duration() / MIN_SPED_UP_S)
            .clamp(1.0, *SPEED_RANGE.end())
            .max(self.speed)
    }

    pub fn has_audio(&self) -> bool {
        self.media.audio.is_some() && !self.audio_muted
    }

    /// Audio gain at timeline time `t`, with fades.
    pub fn gain_at(&self, t: f64) -> f32 {
        let mut g = self.volume;
        let (fi, fo) = (self.audio_fade_in(), self.audio_fade_out());
        if fi > 0.0 {
            g *= ((t - self.start) / fi).clamp(0.0, 1.0) as f32;
        }
        if fo > 0.0 {
            g *= ((self.end() - t) / fo).clamp(0.0, 1.0) as f32;
        }
        g
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TrackKind {
    Video,
    Audio,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Track {
    pub id: u64,
    pub kind: TrackKind,
    /// Sorted by start, never overlapping.
    pub clips: Vec<Clip>,
    #[serde(default)]
    pub muted: bool,
    #[serde(default)]
    pub hidden: bool,
    #[serde(default)]
    pub locked: bool,
}

impl Track {
    pub fn new(kind: TrackKind) -> Self {
        Self {
            id: new_id(),
            kind,
            clips: Vec::new(),
            muted: false,
            hidden: false,
            locked: false,
        }
    }

    pub fn end(&self) -> f64 {
        self.clips.iter().map(Clip::end).fold(0.0, f64::max)
    }

    pub fn clip_at(&self, t: f64) -> Option<usize> {
        self.clips.iter().position(|c| c.contains(t))
    }

    /// True if `[start, end)` is free, ignoring clip `except`.
    pub fn is_free(&self, start: f64, end: f64, except: Option<u64>) -> bool {
        const EPS: f64 = 1e-6;
        self.clips
            .iter()
            .filter(|c| Some(c.id) != except)
            .all(|c| end <= c.start + EPS || start >= c.end() - EPS)
    }

    fn sort(&mut self) {
        self.clips.sort_by(|a, b| a.start.total_cmp(&b.start));
    }

    /// Back-to-back layout for the magnetic main track. A cross-fade pulls
    /// a clip back over the end of the previous one.
    fn compact(&mut self) {
        let mut t = 0.0;
        let mut prev_len: f64 = 0.0;
        for (i, c) in self.clips.iter_mut().enumerate() {
            if i == 0 {
                c.xfade = 0.0;
            } else {
                c.xfade = c.xfade.clamp(0.0, prev_len.min(c.duration()));
            }
            c.start = t - c.xfade;
            t = c.end();
            prev_len = c.duration();
        }
        for i in 0..self.clips.len() {
            self.clips[i].xfade_out = self.clips.get(i + 1).map_or(0.0, |n| n.xfade);
        }
    }

    /// Clears cross-fades and stale derived values (for non-main tracks).
    fn clear_xfades(&mut self) {
        for c in &mut self.clips {
            c.xfade = 0.0;
            c.xfade_out = 0.0;
        }
    }
}

/// Address of a clip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ClipRef {
    pub kind: TrackKind,
    pub track: usize,
    pub clip: usize,
}

/// A marked moment on the timeline, with an optional note.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Marker {
    pub id: u64,
    /// Timeline time.
    pub t: f64,
    #[serde(default)]
    pub note: String,
    /// The clip the marker sits on and the source time it points at, so it
    /// stays with its moment when edits shift the clip.
    #[serde(default)]
    pub anchor: Option<(u64, f64)>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Timeline {
    /// Index 0 is the main (magnetic) track; higher tracks draw on top.
    pub video: Vec<Track>,
    pub audio: Vec<Track>,
    /// In no particular order.
    #[serde(default)]
    pub markers: Vec<Marker>,
}

impl Default for Timeline {
    fn default() -> Self {
        Self {
            video: vec![Track::new(TrackKind::Video)],
            audio: vec![Track::new(TrackKind::Audio)],
            markers: Vec::new(),
        }
    }
}

impl Timeline {
    pub fn tracks(&self, kind: TrackKind) -> &Vec<Track> {
        match kind {
            TrackKind::Video => &self.video,
            TrackKind::Audio => &self.audio,
        }
    }

    pub fn tracks_mut(&mut self, kind: TrackKind) -> &mut Vec<Track> {
        match kind {
            TrackKind::Video => &mut self.video,
            TrackKind::Audio => &mut self.audio,
        }
    }

    pub fn duration(&self) -> f64 {
        self.video
            .iter()
            .chain(&self.audio)
            .map(Track::end)
            .fold(0.0, f64::max)
    }

    pub fn is_empty(&self) -> bool {
        self.video
            .iter()
            .chain(&self.audio)
            .all(|t| t.clips.is_empty())
    }

    pub fn clip_count(&self) -> usize {
        self.video
            .iter()
            .chain(&self.audio)
            .map(|t| t.clips.len())
            .sum()
    }

    pub fn all_clips(&self) -> impl Iterator<Item = &Clip> {
        self.video.iter().chain(&self.audio).flat_map(|t| &t.clips)
    }

    pub fn all_clips_mut(&mut self) -> impl Iterator<Item = &mut Clip> {
        self.video
            .iter_mut()
            .chain(self.audio.iter_mut())
            .flat_map(|t| &mut t.clips)
    }

    pub fn get(&self, r: ClipRef) -> Option<&Clip> {
        self.tracks(r.kind).get(r.track)?.clips.get(r.clip)
    }

    pub fn get_mut(&mut self, r: ClipRef) -> Option<&mut Clip> {
        self.tracks_mut(r.kind)
            .get_mut(r.track)?
            .clips
            .get_mut(r.clip)
    }

    pub fn find(&self, id: u64) -> Option<ClipRef> {
        for kind in [TrackKind::Video, TrackKind::Audio] {
            for (ti, t) in self.tracks(kind).iter().enumerate() {
                if let Some(ci) = t.clips.iter().position(|c| c.id == id) {
                    return Some(ClipRef {
                        kind,
                        track: ti,
                        clip: ci,
                    });
                }
            }
        }
        None
    }

    pub fn is_main(kind: TrackKind, track: usize) -> bool {
        kind == TrackKind::Video && track == 0
    }

    /// Re-applies the track rules after an edit.
    pub fn normalize(&mut self) {
        if self.video.is_empty() {
            self.video.push(Track::new(TrackKind::Video));
        }
        if self.audio.is_empty() {
            self.audio.push(Track::new(TrackKind::Audio));
        }
        for t in self.video.iter_mut().chain(self.audio.iter_mut()) {
            t.sort();
        }
        for t in self.video.iter_mut().skip(1).chain(self.audio.iter_mut()) {
            t.clear_xfades();
        }
        self.video[0].compact();
        self.follow_clips();
    }

    /// Moves markers along with the clips they sit on. A marker whose moment
    /// was trimmed off waits at the clip's edge, and returns if the trim is
    /// undone by dragging back.
    fn follow_clips(&mut self) {
        let mut markers = std::mem::take(&mut self.markers);
        for m in &mut markers {
            let clip = m
                .anchor
                .and_then(|(id, src)| Some((self.get(self.find(id)?)?, src)));
            if let Some((c, src)) = clip {
                let src = src.clamp(c.src_in, c.src_out);
                m.t = c.start + (src - c.src_in) / c.speed;
            }
        }
        self.markers = markers;
    }

    /// What a marker at `t` should follow: the main track's clip there, or
    /// failing that any other clip.
    fn anchor_at(&self, t: f64) -> Option<(u64, f64)> {
        let at = |c: &&Clip| c.contains(t);
        self.all_clips()
            .find(at)
            // Clips don't contain their own end, so check that last.
            .or_else(|| self.all_clips().find(|c| (c.end() - t).abs() < 1e-6))
            .map(|c| (c.id, c.src_at(t)))
    }

    /// Adds an empty marker at `t`, or finds the one already there (within
    /// `min_gap`). Returns its id and whether it is new.
    pub fn add_marker(&mut self, t: f64, min_gap: f64) -> (u64, bool) {
        if let Some(m) = self.markers.iter().find(|m| (m.t - t).abs() < min_gap) {
            return (m.id, false);
        }
        let id = new_id();
        self.markers.push(Marker {
            id,
            t,
            note: String::new(),
            anchor: self.anchor_at(t),
        });
        (id, true)
    }

    pub fn move_marker(&mut self, id: u64, t: f64) {
        let anchor = self.anchor_at(t);
        if let Some(m) = self.markers.iter_mut().find(|m| m.id == id) {
            m.t = t;
            m.anchor = anchor;
        }
    }

    pub fn remove_marker(&mut self, id: u64) {
        self.markers.retain(|m| m.id != id);
    }

    /// Visible video layers at time `t`, bottom to top.
    pub fn video_layers_at(&self, t: f64) -> Vec<&Clip> {
        self.video
            .iter()
            .filter(|tr| !tr.hidden)
            .flat_map(|tr| tr.clips.iter().filter(move |c| c.contains(t)))
            .filter(|c| c.media.video.is_some())
            .collect()
    }

    /// Every clip that contributes sound, with its track's mute applied.
    pub fn audible_clips(&self) -> impl Iterator<Item = &Clip> {
        let video = self
            .video
            .iter()
            .filter(|t| !t.muted)
            .flat_map(|t| &t.clips);
        let audio = self
            .audio
            .iter()
            .filter(|t| !t.muted)
            .flat_map(|t| &t.clips);
        video
            .chain(audio)
            .filter(|c| c.has_audio() && c.speed <= MAX_SOUND_SPEED)
    }

    /// Adds media at the end of the main track (or the first audio track for sound files).
    pub fn append(&mut self, media: Arc<MediaInfo>) -> u64 {
        let mut clip = Clip::new(media);
        let id = clip.id;
        if clip.media.video.is_some() {
            clip.start = self.video[0].end();
            self.video[0].clips.push(clip);
        } else {
            clip.start = self.audio[0].end();
            self.audio[0].clips.push(clip);
        }
        self.normalize();
        id
    }

    /// Places media at `start` on a track. On the main track it is inserted
    /// between the clips nearest that time; elsewhere it goes into the gap,
    /// or onto a free track above if the spot is taken.
    pub fn insert(
        &mut self,
        media: Arc<MediaInfo>,
        kind: TrackKind,
        track: usize,
        start: f64,
    ) -> u64 {
        let mut clip = Clip::new(media);
        let id = clip.id;
        clip.start = start.max(0.0);
        let (kind, track) = if clip.media.video.is_none() && kind == TrackKind::Video {
            (TrackKind::Audio, 0)
        } else {
            (kind, track)
        };
        self.place(clip, kind, track);
        id
    }

    /// Puts an already-made clip on a track (the next free one if taken).
    pub fn place_clip(&mut self, clip: Clip, kind: TrackKind, track: usize) {
        self.place(clip, kind, track);
    }

    fn place(&mut self, clip: Clip, kind: TrackKind, track: usize) {
        let tracks = self.tracks_mut(kind);
        let track = track.min(tracks.len());
        if track == tracks.len() {
            tracks.push(Track::new(kind));
        }
        if Self::is_main(kind, track) {
            let main = &mut self.video[0];
            // Insert before the first clip whose middle is after the drop point.
            let pos = main
                .clips
                .iter()
                .position(|c| c.start + c.duration() / 2.0 > clip.start)
                .unwrap_or(main.clips.len());
            main.clips.insert(pos, clip);
            // Settle start times from the new order before anything sorts by them.
            main.compact();
        } else {
            let (s, e) = (clip.start, clip.end());
            let tracks = self.tracks_mut(kind);
            let first = if kind == TrackKind::Video { 1 } else { 0 };
            let target = std::iter::once(track)
                .chain(track + 1..tracks.len())
                .filter(|&i| i >= first)
                .find(|&i| tracks[i].is_free(s, e, Some(clip.id)));
            let i = target.unwrap_or_else(|| {
                tracks.push(Track::new(kind));
                tracks.len() - 1
            });
            tracks[i].clips.push(clip);
        }
        self.normalize();
    }

    /// Moves a clip to `start` on track `to_track` (same kind). Returns the new address.
    pub fn move_clip(&mut self, from: ClipRef, to_track: usize, start: f64) -> Option<ClipRef> {
        let tracks = self.tracks_mut(from.kind);
        let track = tracks.get_mut(from.track)?;
        if from.clip >= track.clips.len() {
            return None;
        }
        let mut clip = track.clips.remove(from.clip);
        let id = clip.id;
        clip.start = start.max(0.0);
        self.normalize();
        self.place(clip, from.kind, to_track);
        self.drop_empty_tracks();
        self.find(id)
    }

    /// Shifts several clips in time by the same amount, each staying on its
    /// own track. Selected main-track clips travel together as one block and
    /// are dropped back into the main track where that block lands.
    pub fn move_group(&mut self, ids: &[u64], delta: f64) {
        let refs: Vec<ClipRef> = ids.iter().filter_map(|&id| self.find(id)).collect();
        if refs.is_empty() {
            return;
        }
        // Nothing may move before 0.
        let earliest = refs
            .iter()
            .filter_map(|&r| self.get(r))
            .map(|c| c.start)
            .fold(f64::MAX, f64::min);
        let delta = delta.max(-earliest);

        // Take every moving clip out first, so they can't collide with
        // each other's old positions.
        let mut block = Vec::new();
        let mut loose = Vec::new();
        for kind in [TrackKind::Video, TrackKind::Audio] {
            for (ti, track) in self.tracks_mut(kind).iter_mut().enumerate() {
                let mut i = 0;
                while i < track.clips.len() {
                    if ids.contains(&track.clips[i].id) {
                        let c = track.clips.remove(i);
                        if Self::is_main(kind, ti) {
                            block.push(c);
                        } else {
                            loose.push((kind, ti, c));
                        }
                    } else {
                        i += 1;
                    }
                }
            }
        }
        let block_start = block.first().map(|c| c.start + delta);
        self.normalize();

        if let Some(at) = block_start {
            let main = &mut self.video[0];
            let pos = main
                .clips
                .iter()
                .position(|c| c.start + c.duration() / 2.0 > at)
                .unwrap_or(main.clips.len());
            for (k, c) in block.into_iter().enumerate() {
                main.clips.insert(pos + k, c);
            }
            main.compact();
            self.normalize();
        }

        loose.sort_by(|a, b| a.2.start.total_cmp(&b.2.start));
        for (kind, track, mut c) in loose {
            c.start = (c.start + delta).max(0.0);
            self.place(c, kind, track);
        }
        self.drop_empty_tracks();
    }

    /// Splits the clip at `t`. Returns false if `t` is within `min_len` of an edge.
    pub fn split(&mut self, r: ClipRef, t: f64, min_len: f64) -> bool {
        let Some(clip) = self.get(r) else {
            return false;
        };
        if !clip.contains(t) || t - clip.start < min_len || clip.end() - t < min_len {
            return false;
        }
        let left_id = clip.id;
        let mut right = clip.clone();
        right.id = new_id();
        right.src_in = clip.src_at(t);
        let (right_id, cut) = (right.id, right.src_in);
        right.start = t;
        right.fade_in = 0.0;
        right.picture_fade_in = 0.0;
        right.xfade = 0.0;
        let left = self.get_mut(r).unwrap();
        left.src_out = left.src_at(t);
        left.fade_out = 0.0;
        left.picture_fade_out = 0.0;
        self.tracks_mut(r.kind)[r.track]
            .clips
            .insert(r.clip + 1, right);
        for m in &mut self.markers {
            if let Some((id, src)) = &mut m.anchor {
                if *id == left_id && *src >= cut {
                    *id = right_id;
                }
            }
        }
        self.normalize();
        true
    }

    /// Sets a clip's source in point; for a still, below 0 makes it longer. Off the main track this also moves its
    /// start so the right edge stays put.
    pub fn trim_start(&mut self, r: ClipRef, new_src_in: f64, min_len: f64) {
        let main = Self::is_main(r.kind, r.track);
        let prev_end = if main || r.clip == 0 {
            0.0
        } else {
            self.tracks(r.kind)[r.track].clips[r.clip - 1].end()
        };
        let Some(c) = self.get_mut(r) else { return };
        // Stills have no beginning to run out of, so they can grow leftwards too.
        let still = c.media.is_image();
        let first = if still { f64::MIN } else { 0.0 };
        let mut src_in = new_src_in
            .min(c.src_out - min_len * c.speed)
            .max(first.min(c.src_in));
        if !main {
            // Don't grow into the previous clip (or before 0).
            let earliest = c.src_in - (c.start - prev_end) * c.speed;
            src_in = src_in.max(earliest);
            c.start += (src_in - c.src_in) / c.speed;
        }
        c.src_in = src_in;
        if src_in < 0.0 {
            c.src_out -= src_in;
            c.src_in = 0.0;
        }
        self.normalize();
    }

    pub fn trim_end(&mut self, r: ClipRef, new_src_out: f64, min_len: f64) {
        let main = Self::is_main(r.kind, r.track);
        let next_start = if main {
            f64::MAX
        } else {
            self.tracks(r.kind)[r.track]
                .clips
                .get(r.clip + 1)
                .map_or(f64::MAX, |n| n.start)
        };
        let Some(c) = self.get_mut(r) else { return };
        let out = new_src_out
            .max(c.src_in + min_len * c.speed)
            .min(c.max_src_out().max(c.src_out));
        c.src_out = out.min(c.src_in + (next_start - c.start) * c.speed);
        self.normalize();
    }

    /// Markers on the clip are kept, so no note is lost. On the main track
    /// they move to where the gap closed.
    pub fn remove(&mut self, r: ClipRef) {
        let Some(gone) = self.get(r).cloned() else {
            return;
        };
        self.tracks_mut(r.kind)[r.track].clips.remove(r.clip);
        self.normalize();
        let orphans: Vec<(u64, f64)> = self
            .markers
            .iter()
            .filter(|m| m.anchor.is_some_and(|(id, _)| id == gone.id))
            .map(|m| (m.id, m.t))
            .collect();
        for (id, t) in orphans {
            let main = Self::is_main(r.kind, r.track);
            self.move_marker(id, if main { gone.start } else { t });
        }
        self.drop_empty_tracks();
    }

    /// Puts a video clip's sound on its own audio track, muting it on the video.
    pub fn detach_audio(&mut self, r: ClipRef) -> Option<u64> {
        let clip = self.get(r)?.clone();
        if r.kind != TrackKind::Video || !clip.has_audio() {
            return None;
        }
        self.get_mut(r)?.audio_muted = true;
        let mut audio = clip;
        audio.id = new_id();
        audio.transform = Transform::default();
        let id = audio.id;
        let (s, e) = (audio.start, audio.end());
        let i = self
            .audio
            .iter()
            .position(|t| t.is_free(s, e, None))
            .unwrap_or_else(|| {
                self.audio.push(Track::new(TrackKind::Audio));
                self.audio.len() - 1
            });
        self.audio[i].clips.push(audio);
        self.normalize();
        Some(id)
    }

    /// Removes empty tracks from the top, keeping the main track and one audio track.
    pub fn drop_empty_tracks(&mut self) {
        while self.video.len() > 1 && self.video.last().is_some_and(|t| t.clips.is_empty()) {
            self.video.pop();
        }
        while self.audio.len() > 1 && self.audio.last().is_some_and(|t| t.clips.is_empty()) {
            self.audio.pop();
        }
    }

    /// The part of the timeline between `t0` and `t1`, moved to start at 0.
    /// Clips crossing the edges are trimmed.
    pub fn slice(&self, t0: f64, t1: f64) -> Timeline {
        let mut out = self.clone();
        for t in out.video.iter_mut().chain(out.audio.iter_mut()) {
            t.clips = t
                .clips
                .iter()
                .filter_map(|c| {
                    let s = c.start.max(t0);
                    let e = c.end().min(t1);
                    if e - s < 1e-3 {
                        return None;
                    }
                    let c_end = c.end();
                    let mut c = c.clone();
                    let cut_front = s - c.start;
                    c.src_in += cut_front * c.speed;
                    c.src_out = c.src_in + (e - s) * c.speed;
                    c.start = s - t0;
                    let d = c.duration();
                    c.fade_in = (c.fade_in - cut_front).max(0.0).min(d);
                    c.fade_out = c.fade_out.min(d);
                    c.picture_fade_in = (c.picture_fade_in - cut_front).max(0.0).min(d);
                    c.picture_fade_out = (c.picture_fade_out - (c_end - e)).max(0.0).min(d);
                    c.xfade = (c.xfade - cut_front).max(0.0);
                    Some(c)
                })
                .collect();
        }
        out.normalize();
        out
    }

    /// Only the given clips; the main track closes up the gaps they leave.
    pub fn only(&self, ids: &[u64]) -> Timeline {
        let mut out = self.clone();
        for t in out.video.iter_mut().chain(out.audio.iter_mut()) {
            t.clips.retain(|c| ids.contains(&c.id));
        }
        out.normalize();
        let start = out
            .all_clips()
            .map(|c| c.start)
            .fold(f64::INFINITY, f64::min);
        if start.is_finite() && start > 0.0 {
            out = out.slice(start, out.duration());
        }
        out
    }

    /// Changes a clip's speed. Off the main track, a clip that would now run
    /// into the next one is cut short at that clip.
    pub fn set_speed(&mut self, r: ClipRef, speed: f64) {
        let main = Self::is_main(r.kind, r.track);
        let next_start = if main {
            f64::MAX
        } else {
            self.tracks(r.kind)[r.track]
                .clips
                .get(r.clip + 1)
                .map_or(f64::MAX, |n| n.start)
        };
        let Some(c) = self.get_mut(r) else { return };
        let speed = speed.clamp(*SPEED_RANGE.start(), c.max_speed());
        c.speed = speed;
        if c.end() > next_start {
            c.src_out = c.src_in + (next_start - c.start) * speed;
        }
        let d = c.duration();
        c.fade_in = c.fade_in.min(d);
        c.fade_out = c.fade_out.min(d);
        self.normalize();
    }

    /// Timeline times of every clip edge, for snapping.
    pub fn edges(&self, except: Option<u64>) -> Vec<f64> {
        let mut out = vec![0.0];
        for c in self.all_clips().filter(|c| Some(c.id) != except) {
            out.push(c.start);
            out.push(c.end());
        }
        out
    }
}

/// Clips copied from the timeline. `start` counts from the earliest one.
#[derive(Debug, Clone, Default)]
pub struct Copied {
    clips: Vec<(TrackKind, usize, Clip)>,
}

impl Copied {
    pub fn is_empty(&self) -> bool {
        self.clips.is_empty()
    }
}

impl Timeline {
    pub fn copy(&self, ids: &[u64]) -> Copied {
        let mut clips = Vec::new();
        for kind in [TrackKind::Video, TrackKind::Audio] {
            for (ti, track) in self.tracks(kind).iter().enumerate() {
                for (ci, c) in track.clips.iter().enumerate() {
                    if !ids.contains(&c.id) {
                        continue;
                    }
                    let mut copy = c.clone();
                    // A cross-fade only makes sense with the clip it fades from.
                    if ci == 0 || !ids.contains(&track.clips[ci - 1].id) {
                        copy.xfade = 0.0;
                    }
                    clips.push((kind, ti, copy));
                }
            }
        }
        let origin = clips
            .iter()
            .map(|(_, _, c)| c.start)
            .fold(f64::MAX, f64::min);
        for (_, _, c) in &mut clips {
            c.start -= origin;
        }
        Copied { clips }
    }

    /// Pastes at `t` and returns the new clips' ids. Main track clips go in
    /// exactly there, splitting the clip under them and pushing the rest
    /// later. Others keep their track, or use the next free one. Locked
    /// tracks are left alone.
    pub fn paste(&mut self, copied: &Copied, t: f64, min_len: f64) -> Vec<u64> {
        let mut ids = Vec::new();
        let main_open = !self.video[0].locked;
        let (block, loose): (Vec<_>, Vec<_>) = copied
            .clips
            .iter()
            .cloned()
            .map(|(kind, track, mut c)| {
                c.id = new_id();
                ids.push(c.id);
                (kind, track, c)
            })
            .partition(|(kind, track, _)| main_open && Self::is_main(*kind, *track));

        // Timeline time of the copied clips' origin.
        let mut base = t;
        if let Some((_, _, first)) = block.first() {
            let (first_id, offset) = (first.id, first.start);
            let at = t + offset;
            let pos = match self.video[0].clip_at(at) {
                Some(clip) => {
                    let r = ClipRef {
                        kind: TrackKind::Video,
                        track: 0,
                        clip,
                    };
                    let c = &self.video[0].clips[clip];
                    let before = at - c.start < c.end() - at;
                    // Too close to an edge to split: go in at that edge.
                    if !self.split(r, at, min_len) && before {
                        clip
                    } else {
                        clip + 1
                    }
                }
                None => self.video[0].clips.len(),
            };
            self.video[0]
                .clips
                .splice(pos..pos, block.into_iter().map(|(_, _, c)| c));
            // Settle start times from the new order before anything sorts by them.
            self.video[0].compact();
            self.normalize();
            if let Some(c) = self.find(first_id).and_then(|r| self.get(r)) {
                base = c.start - offset;
            }
        }
        for (kind, track, mut c) in loose {
            c.start = (base + c.start).max(0.0);
            let (s, e) = (c.start, c.end());
            let first = if kind == TrackKind::Video { 1 } else { 0 };
            let tracks = self.tracks_mut(kind);
            let i = (track.max(first)..tracks.len())
                .find(|&i| !tracks[i].locked && tracks[i].is_free(s, e, None))
                .unwrap_or_else(|| {
                    tracks.push(Track::new(kind));
                    tracks.len() - 1
                });
            tracks[i].clips.push(c);
        }
        self.normalize();
        ids
    }
}

/// Unlimited undo/redo by snapshotting the timeline. Media is shared through
/// `Arc`, so a snapshot is small.
#[derive(Default)]
pub struct History {
    undo: Vec<Timeline>,
    redo: Vec<Timeline>,
}

impl History {
    /// Call before changing the timeline.
    pub fn record(&mut self, t: &Timeline) {
        if self.undo.last() != Some(t) {
            self.undo.push(t.clone());
            self.redo.clear();
        }
    }

    pub fn undo(&mut self, t: &mut Timeline) -> bool {
        match self.undo.pop() {
            Some(prev) => {
                self.redo.push(std::mem::replace(t, prev));
                true
            }
            None => false,
        }
    }

    pub fn redo(&mut self, t: &mut Timeline) -> bool {
        match self.redo.pop() {
            Some(next) => {
                self.undo.push(std::mem::replace(t, next));
                true
            }
            None => false,
        }
    }

    pub fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe::{AudioInfo, MediaInfo, VideoInfo};

    fn video(name: &str, dur: f64) -> Arc<MediaInfo> {
        Arc::new(MediaInfo {
            path: PathBuf::from(name),
            container: "mov,mp4".into(),
            duration_s: dur,
            bitrate_kbps: None,
            video: Some(VideoInfo {
                codec: "h264".into(),
                width: 1920,
                height: 1080,
                fps: 30.0,
                variable_frame_rate: false,
            }),
            audio: Some(AudioInfo {
                codec: "aac".into(),
                sample_rate: 48000,
                channels: 2,
            }),
        })
    }

    fn sound(name: &str, dur: f64) -> Arc<MediaInfo> {
        Arc::new(MediaInfo {
            path: PathBuf::from(name),
            container: "mp3".into(),
            duration_s: dur,
            bitrate_kbps: None,
            video: None,
            audio: Some(AudioInfo {
                codec: "mp3".into(),
                sample_rate: 44100,
                channels: 2,
            }),
        })
    }

    fn main_ref(clip: usize) -> ClipRef {
        ClipRef {
            kind: TrackKind::Video,
            track: 0,
            clip,
        }
    }

    #[test]
    fn main_track_is_magnetic() {
        let mut t = Timeline::default();
        t.append(video("a", 10.0));
        t.append(video("b", 5.0));
        assert_eq!(t.duration(), 15.0);
        assert!(t.split(main_ref(0), 4.0, 0.01));
        assert_eq!(t.video[0].clips.len(), 3);
        assert_eq!(t.video[0].clips[1].start, 4.0);
        t.remove(main_ref(1)); // removes 4..10, gap closes
        assert_eq!(t.duration(), 9.0);
        assert_eq!(t.video[0].clips[1].start, 4.0);
        t.trim_end(main_ref(0), 2.0, 0.01);
        assert_eq!(t.video[0].clips[1].start, 2.0);
    }

    #[test]
    fn video_cannot_start_before_its_file_does() {
        let mut t = Timeline::default();
        let id = t.insert(video("a", 10.0), TrackKind::Video, 1, 5.0);
        t.trim_start(t.find(id).unwrap(), 2.0, 0.01);
        t.trim_start(t.find(id).unwrap(), -3.0, 0.01);
        let c = t.get(t.find(id).unwrap()).unwrap();
        assert_eq!((c.start, c.src_in, c.end()), (5.0, 0.0, 15.0));
    }

    #[test]
    fn overlay_tracks_keep_positions_and_avoid_overlap() {
        let mut t = Timeline::default();
        t.append(video("main", 30.0));
        let a = t.insert(video("logo", 5.0), TrackKind::Video, 1, 3.0);
        assert_eq!(t.video.len(), 2);
        assert_eq!(t.video[1].clips[0].start, 3.0);
        // An overlapping drop goes to a new track above.
        t.insert(video("pip", 5.0), TrackKind::Video, 1, 4.0);
        assert_eq!(t.video.len(), 3);
        // Trimming the left edge of an overlay clip keeps its right edge.
        let r = t.find(a).unwrap();
        t.trim_start(r, 1.0, 0.01);
        let c = t.get(t.find(a).unwrap()).unwrap();
        assert_eq!((c.start, c.src_in, c.end()), (4.0, 1.0, 8.0));
        assert_eq!(t.video_layers_at(4.5).len(), 3);
        assert_eq!(t.video_layers_at(20.0).len(), 1);
    }

    #[test]
    fn moving_and_detaching() {
        let mut t = Timeline::default();
        t.append(video("a", 10.0));
        t.append(video("b", 10.0));
        // Drag clip b before a on the main track.
        let r = t.move_clip(main_ref(1), 0, 0.0).unwrap();
        assert_eq!(r.clip, 0);
        assert_eq!(t.video[0].clips[0].path, PathBuf::from("b"));
        // Move a to an overlay track at 25 s.
        let r = t.move_clip(main_ref(1), 1, 25.0).unwrap();
        assert_eq!((r.track, t.get(r).unwrap().start), (1, 25.0));
        assert_eq!(t.duration(), 35.0);

        let id = t.detach_audio(main_ref(0)).unwrap();
        assert!(t.video[0].clips[0].audio_muted);
        assert_eq!(t.get(t.find(id).unwrap()).unwrap().start, 0.0);
        assert_eq!(t.audible_clips().count(), 2); // detached + overlay clip
        t.audio[0].muted = true;
        assert_eq!(t.audible_clips().count(), 1);
    }

    #[test]
    fn sound_files_go_to_audio_tracks() {
        let mut t = Timeline::default();
        t.append(sound("music.mp3", 60.0));
        assert_eq!(t.audio[0].clips.len(), 1);
        t.insert(sound("fx.wav", 2.0), TrackKind::Video, 0, 5.0);
        assert_eq!(t.video[0].clips.len(), 0);
        assert_eq!(
            t.audio.len(),
            2,
            "overlapping sound goes to a second audio track"
        );
    }

    #[test]
    fn fades_shape_gain() {
        let mut c = Clip::new(video("a", 10.0));
        c.fade_in = 2.0;
        c.fade_out = 4.0;
        assert_eq!(c.gain_at(1.0), 0.5);
        assert_eq!(c.gain_at(5.0), 1.0);
        assert_eq!(c.gain_at(8.0), 0.5);
    }

    #[test]
    fn placement_fits_and_crops() {
        let tr = Transform::default();
        let p = tr.placement((1920, 1080), (1080, 1920));
        assert_eq!(p.visible, [0.0, 656.25, 1080.0, 607.5]);
        let tr = Transform {
            crop: [0.25, 0.0, 0.25, 0.0],
            ..Default::default()
        };
        let p = tr.placement((1920, 1080), (1080, 1920));
        assert!((p.visible[2] - 1080.0).abs() < 0.01);
        assert!((p.full[2] - 2160.0).abs() < 0.01);
        assert!((p.full[0] + 540.0).abs() < 0.01);
        assert!(
            (Transform::default().fill_scale((1920, 1080), (1080, 1920)) - 3.160_494).abs() < 1e-3
        );
    }

    fn near(a: [f32; 4], b: [f32; 4]) -> bool {
        a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.05)
    }

    #[test]
    fn frame_resizes_freely_and_aligns() {
        let canvas = (1000, 500);
        for (flip, crop) in [(false, [0.0; 4]), (true, [0.2, 0.1, 0.0, 0.3])] {
            let mut c = Clip::new(video("a.mp4", 10.0));
            c.transform.flip_h = flip;
            c.transform.crop = crop;
            // Width only, then height only, with the other edges staying put.
            c.set_frame(canvas, [100.0, 50.0, 300.0, 200.0]);
            assert!(near(c.frame(canvas).unwrap(), [100.0, 50.0, 300.0, 200.0]));
            c.set_frame(canvas, [100.0, 50.0, 450.0, 200.0]);
            assert!(near(c.frame(canvas).unwrap(), [100.0, 50.0, 450.0, 200.0]));
            // Same proportions: only the scale changes.
            let stretch = c.transform.stretch;
            c.set_frame(canvas, [100.0, 50.0, 225.0, 100.0]);
            assert_eq!(c.transform.stretch, stretch);
            assert!(near(c.frame(canvas).unwrap(), [100.0, 50.0, 225.0, 100.0]));

            for (to, x, y) in [
                (AlignTo::Left, 0.0, 50.0),
                (AlignTo::Right, 775.0, 50.0),
                (AlignTo::Top, 775.0, 0.0),
                (AlignTo::Bottom, 775.0, 400.0),
                (AlignTo::CenterX, 387.5, 400.0),
                (AlignTo::CenterY, 387.5, 200.0),
            ] {
                c.align(canvas, to);
                let f = c.frame(canvas).unwrap();
                assert!(near(f, [x, y, 225.0, 100.0]), "{to:?}: {f:?}");
            }
            // Never collapses to nothing.
            c.set_frame(canvas, [0.0, 0.0, -20.0, 100.0]);
            assert!(c.frame(canvas).unwrap()[2] >= 7.9);
        }
    }

    #[test]
    fn text_frame_hugs_the_words() {
        let canvas = (1920, 1080);
        let mut c = Clip::new_text(canvas, TextStyle::default());
        let [x, y, w, h] = c.frame(canvas).unwrap();
        assert!(w > 100.0 && w < 1000.0 && h > 60.0 && h < 300.0, "{w}x{h}");
        assert!((x + w / 2.0 - 960.0).abs() < 0.1 && (y + h / 2.0 - 540.0).abs() < 0.1);
        c.align(canvas, AlignTo::Bottom);
        assert!(near(c.frame(canvas).unwrap(), [x, 1080.0 - h, w, h]));
        c.set_frame(canvas, [100.0, 200.0, 900.0, 150.0]);
        assert!(near(c.frame(canvas).unwrap(), [100.0, 200.0, 900.0, 150.0]));
    }

    #[test]
    fn transforms_saved_without_stretch_still_load() {
        let t: Transform = serde_json::from_str(r#"{"x":0.1,"scale":2.0}"#).unwrap();
        assert_eq!((t.x, t.scale, t.stretch), (0.1, 2.0, [1.0, 1.0]));
    }

    #[test]
    fn slices_and_keeps_selected() {
        let m = video("a.mp4", 10.0);
        let mut tl = Timeline::default();
        let a = tl.append(m.clone());
        let b = tl.append(m.clone());
        // Main: a 0–10, b 10–20. Slice 5–12 keeps 5 s of a and 2 s of b.
        let s = tl.slice(5.0, 12.0);
        assert!((s.duration() - 7.0).abs() < 1e-9);
        let ca = &s.video[0].clips[0];
        assert!((ca.src_in - 5.0).abs() < 1e-9 && ca.start == 0.0);
        let cb = &s.video[0].clips[1];
        assert!((cb.start - 5.0).abs() < 1e-9 && (cb.src_out - 2.0).abs() < 1e-9);
        // Only b: it moves to the start.
        let o = tl.only(&[b]);
        assert_eq!(o.clip_count(), 1);
        assert_eq!(o.video[0].clips[0].start, 0.0);
        assert!((tl.only(&[a]).duration() - 10.0).abs() < 1e-9);
    }

    #[test]
    fn markers_stay_with_their_moment() {
        let mut t = Timeline::default();
        t.append(video("a", 100.0));
        t.append(video("b", 50.0));
        let (m, new) = t.add_marker(70.0, 0.02);
        assert!(new);
        // Pressing again on the same spot finds the same marker.
        assert_eq!(t.add_marker(70.01, 0.02), (m, false));
        let at = |t: &Timeline| t.markers.iter().find(|x| x.id == m).unwrap().t;
        // Cut out 10..30: the moment is now 20 s earlier.
        assert!(t.split(main_ref(0), 10.0, 0.01));
        assert!(t.split(main_ref(1), 30.0, 0.01));
        assert_eq!(at(&t), 70.0);
        t.remove(main_ref(1));
        assert_eq!(at(&t), 50.0);
        // Double speed on the marked clip (10..80, marker 40 s in).
        t.set_speed(main_ref(1), 2.0);
        assert_eq!(at(&t), 30.0);
        t.set_speed(main_ref(1), 1.0);
        // Trimmed off: waits at the edge, and comes back.
        t.trim_end(main_ref(1), 50.0, 0.01);
        assert_eq!(at(&t), 30.0);
        t.trim_end(main_ref(1), 100.0, 0.01);
        assert_eq!(at(&t), 50.0);
        // Reordering the clip carries the marker along.
        t.move_clip(main_ref(1), 0, 0.0).unwrap();
        assert_eq!(at(&t), 40.0);
        // Deleting the clip keeps the marker where the gap closed.
        t.remove(main_ref(0));
        assert_eq!(at(&t), 0.0);
        t.move_marker(m, 12.0);
        assert_eq!(at(&t), 12.0);
        t.remove_marker(m);
        assert!(t.markers.is_empty());
    }

    #[test]
    fn main_track_clips_land_where_they_are_dropped() {
        let build = || {
            let mut t = Timeline::default();
            let ids = ["a", "b", "c", "d"].map(|n| t.append(video(n, 10.0)));
            (t, ids)
        };
        let order = |t: &Timeline| -> Vec<u64> { t.video[0].clips.iter().map(|c| c.id).collect() };

        let (mut t, [a, b, c, d]) = build();
        let x = t.insert(video("x", 5.0), TrackKind::Video, 0, 29.0);
        assert_eq!(order(&t), [a, b, c, x, d]);

        let (mut t, [a, b, c, d]) = build();
        t.move_clip(main_ref(0), 0, 19.0);
        assert_eq!(order(&t), [b, c, a, d]);

        let (mut t, [a, b, c, d]) = build();
        t.move_group(&[a, b], 19.0);
        assert_eq!(order(&t), [c, d, a, b]);

        let (mut t, [a, b, c, d]) = build();
        t.move_group(&[c, d], -20.0);
        assert_eq!(order(&t), [c, d, a, b]);
    }

    #[test]
    fn cut_piece_pastes_in_two_spots() {
        let mut t = Timeline::default();
        t.append(video("a", 100.0));
        assert!(t.split(main_ref(0), 10.0, 0.01));
        assert!(t.split(main_ref(1), 15.0, 0.01));
        let piece = t.video[0].clips[1].id;
        let copied = t.copy(&[piece]);
        t.remove(main_ref(1));
        assert_eq!(t.duration(), 95.0);

        // In the middle of a clip, then right at the start.
        let a = t.paste(&copied, 50.0, 0.01);
        let b = t.paste(&copied, 0.0, 0.01);
        assert_eq!(t.duration(), 105.0);
        let at = |id: u64| t.get(t.find(id).unwrap()).unwrap();
        assert_eq!((at(b[0]).start, at(b[0]).src_in), (0.0, 10.0));
        assert_eq!((at(a[0]).start, at(a[0]).src_in), (55.0, 10.0));
        assert_eq!(at(a[0]).duration(), 5.0);
        // What was under the playhead carries on after the pasted piece.
        let after = &t.video[0].clips[t.find(a[0]).unwrap().clip + 1];
        assert_eq!((after.start, after.src_in), (60.0, 55.0));
        assert!(a[0] != b[0] && a[0] != piece);
    }

    #[test]
    fn paste_carries_markers_and_keeps_the_frame() {
        let canvas = (1920, 1080);
        let mut t = Timeline::default();
        let a = t.append(video("a", 100.0));
        let c = t.get_mut(main_ref(0)).unwrap();
        c.set_frame(canvas, [100.0, 50.0, 300.0, 700.0]);
        c.align(canvas, AlignTo::Bottom);
        let frame = c.frame(canvas).unwrap();
        let (early, _) = t.add_marker(20.0, 0.02);
        let (late, _) = t.add_marker(70.0, 0.02);
        // Pasted in the middle: only the moment after it moves.
        let ids = t.paste(&t.copy(&[a]), 50.0, 0.01);
        let at = |id| t.markers.iter().find(|m| m.id == id).unwrap().t;
        assert_eq!((at(early), at(late)), (20.0, 170.0));
        let pasted = t.get(t.find(ids[0]).unwrap()).unwrap();
        assert!(near(pasted.frame(canvas).unwrap(), frame));
    }

    #[test]
    fn paste_keeps_layers_together_and_skips_locked_tracks() {
        let mut t = Timeline::default();
        let m = t.append(video("main", 10.0));
        t.append(video("rest", 20.0));
        let o = t.insert(video("logo", 2.0), TrackKind::Video, 1, 3.0);
        let s = t.insert(sound("song", 4.0), TrackKind::Audio, 0, 1.0);
        let copied = t.copy(&[m, o, s]);
        let ids = t.paste(&copied, 20.0, 0.01);
        let starts: Vec<f64> = ids
            .iter()
            .map(|&i| t.get(t.find(i).unwrap()).unwrap().start)
            .collect();
        assert_eq!(starts, [20.0, 23.0, 21.0]);
        assert_eq!((t.video.len(), t.audio.len()), (2, 1));
        // The same spot again: overlay and sound move to free tracks.
        t.paste(&t.copy(&[o, s]), 1.0, 0.01);
        assert_eq!((t.video.len(), t.audio.len()), (3, 2));

        t.video[0].locked = true;
        let before = t.video[0].clone();
        let ids = t.paste(&copied, 0.0, 0.01);
        assert_eq!(t.video[0], before);
        assert_eq!(t.find(ids[0]).unwrap().kind, TrackKind::Video);
    }

    #[test]
    fn undo_redo() {
        let mut t = Timeline::default();
        let mut h = History::default();
        h.record(&t);
        t.append(video("a", 3.0));
        assert!(h.undo(&mut t));
        assert!(t.is_empty());
        assert!(h.redo(&mut t));
        assert_eq!(t.clip_count(), 1);
    }

    #[test]
    fn speed_changes_length_and_ripples() {
        let mut t = Timeline::default();
        t.append(video("a.mp4", 10.0));
        t.append(video("b.mp4", 4.0));
        t.set_speed(main_ref(0), 2.0);
        assert!((t.video[0].clips[0].duration() - 5.0).abs() < 1e-9);
        assert!((t.video[0].clips[1].start - 5.0).abs() < 1e-9);
        // Source position follows the speed.
        assert!((t.video[0].clips[0].src_at(1.0) - 2.0).abs() < 1e-9);
        t.set_speed(main_ref(1), 500.0);
        assert_eq!(t.video[0].clips[1].speed, 100.0);
        // Splitting keeps the speed on both halves.
        assert!(t.split(main_ref(0), 2.5, 0.1));
        assert_eq!(t.video[0].clips[0].speed, 2.0);
        assert_eq!(t.video[0].clips[1].speed, 2.0);
        assert!((t.video[0].clips[1].src_in - 5.0).abs() < 1e-9);
    }

    #[test]
    fn very_fast_clips_stay_usable() {
        let mut t = Timeline::default();
        t.append(video("a.mp4", 1.0));
        t.append(video("b.mp4", 60.0));
        // A short clip stops at one frame long instead of vanishing.
        t.set_speed(main_ref(0), 100.0);
        assert!((t.video[0].clips[0].speed - 30.0).abs() < 1e-6);
        // Trimming a clip shorter than the minimum length must not panic.
        t.trim_start(main_ref(0), 0.5, 0.1);
        t.trim_end(main_ref(0), 0.5, 0.1);
        let c = &t.video[0].clips[0];
        assert!(c.src_in >= 0.0 && c.src_out <= 1.0 && c.duration() > 0.0);
        // Trimmed below one frame: selecting it must not change its speed.
        let fast = &mut t.video[0].clips[0];
        fast.src_out = fast.src_in + 0.1;
        assert!(fast.max_speed() >= fast.speed);
        // Sound plays up to the limit, then goes silent.
        t.set_speed(main_ref(1), MAX_SOUND_SPEED);
        assert!(t.audible_clips().any(|c| c.id == t.video[0].clips[1].id));
        t.set_speed(main_ref(1), 20.0);
        assert!(!t.audible_clips().any(|c| c.id == t.video[0].clips[1].id));
        assert!((t.video[0].clips[1].duration() - 3.0).abs() < 1e-9);
    }

    #[test]
    fn moves_a_group_together() {
        let mut t = Timeline::default();
        t.append(video("a.mp4", 4.0));
        t.append(video("b.mp4", 4.0));
        t.append(video("c.mp4", 4.0));
        let o = t.insert(video("o.mp4", 2.0), TrackKind::Video, 1, 1.0);
        let m = t.insert(sound("m.mp3", 3.0), TrackKind::Audio, 0, 2.0);
        let a = t.video[0].clips[0].id;
        // Overlay and music shift by the same 3 s.
        t.move_group(&[o, m], 3.0);
        assert!((t.get(t.find(o).unwrap()).unwrap().start - 4.0).abs() < 1e-9);
        assert!((t.get(t.find(m).unwrap()).unwrap().start - 5.0).abs() < 1e-9);
        // Can't go before 0: the earliest clip stops there, the rest keep spacing.
        t.move_group(&[o, m], -10.0);
        assert!(t.get(t.find(o).unwrap()).unwrap().start.abs() < 1e-9);
        assert!((t.get(t.find(m).unwrap()).unwrap().start - 1.0).abs() < 1e-9);
        // The first main clip, moved past the second, lands after it.
        t.move_group(&[a, o], 5.0);
        assert_eq!(t.video[0].clips[1].id, a);
        assert!((t.get(t.find(o).unwrap()).unwrap().start - 5.0).abs() < 1e-9);
    }
}

//! Real-time preview. A video thread composites every visible layer and an
//! audio thread mixes every audible clip, both following one shared clock,
//! so decoding never blocks the UI.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::decode::{AudioReader, RgbaFrame, VideoReader};
use crate::model::{Clip, Timeline};

/// Largest preview canvas at `Quality::Auto`.
const AUTO_MAX: (u32, u32) = (1280, 720);
/// How far ahead the audio thread mixes.
const AUDIO_AHEAD_S: f64 = 0.2;
const AUDIO_BLOCK: usize = 1024;

/// How sharp the preview is. Exports are never affected.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Quality {
    /// Up to 720p, playing the light proxies of big recordings.
    #[default]
    Auto,
    P360,
    P720,
    P1080,
    /// The project's own resolution.
    Full,
}

impl Quality {
    pub const ALL: [Self; 5] = [Self::Auto, Self::P360, Self::P720, Self::P1080, Self::Full];

    /// Short side of the preview canvas, for the fixed steps.
    fn short_side(self) -> Option<u32> {
        match self {
            Self::P360 => Some(360),
            Self::P720 => Some(720),
            Self::P1080 => Some(1080),
            Self::Auto | Self::Full => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::P360 => "360p",
            Self::P720 => "720p",
            Self::P1080 => "1080p",
            Self::Full => "Full",
        }
    }

    /// What this comes down to on a canvas: a step as large as the canvas is
    /// simply full quality.
    pub fn on(self, canvas: (u32, u32)) -> Self {
        match self.short_side() {
            Some(s) if s >= canvas.0.min(canvas.1) => Self::Full,
            _ => self,
        }
    }

    /// Proxies are 540p, so anything sharper has to read the originals.
    pub fn uses_proxies(self) -> bool {
        matches!(self, Self::Auto | Self::P360)
    }

    fn file() -> Option<std::path::PathBuf> {
        crate::project::autosave_path().map(|p| p.with_file_name("preview.json"))
    }

    /// The choice from last time.
    pub fn load() -> Self {
        Self::file()
            .and_then(|f| std::fs::read(f).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(self) {
        let (Some(path), Ok(json)) = (Self::file(), serde_json::to_vec(&self)) else {
            return;
        };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(path, json);
    }
}

/// How large to draw the preview.
#[derive(Clone, Copy, PartialEq)]
struct View {
    quality: Quality,
    /// Size of the preview on screen, in physical pixels.
    screen: (u32, u32),
}

impl View {
    /// Size of the preview canvas for a project canvas. It is never larger
    /// than the preview on screen: those pixels would cost time and memory
    /// without being visible.
    fn size(&self, canvas: (u32, u32)) -> (u32, u32) {
        let (w, h) = (canvas.0.max(1) as f32, canvas.1.max(1) as f32);
        let quality = match self.quality {
            Quality::Auto => (AUTO_MAX.0 as f32 / w).min(AUTO_MAX.1 as f32 / h),
            q => q.short_side().map_or(1.0, |s| s as f32 / w.min(h)),
        };
        let screen = (self.screen.0 as f32 / w).min(self.screen.1 as f32 / h);
        let s = quality.min(screen).min(1.0);
        (
            ((w * s).round() as u32).max(2),
            ((h * s).round() as u32).max(2),
        )
    }
}

#[derive(Clone, Copy)]
struct ClockState {
    playing: bool,
    /// Timeline time at `since`.
    base: f64,
    since: Instant,
}

/// Wall-clock playhead shared by the UI, video and audio threads.
#[derive(Clone)]
pub struct Clock(Arc<Mutex<ClockState>>, Arc<std::sync::atomic::AtomicBool>);

impl Clock {
    fn new() -> Self {
        Self(
            Arc::new(Mutex::new(ClockState {
                playing: false,
                base: 0.0,
                since: Instant::now(),
            })),
            Default::default(),
        )
    }

    /// True while the playhead is being dragged.
    pub fn scrubbing(&self) -> bool {
        self.1.load(Ordering::Relaxed)
    }

    pub fn now(&self) -> f64 {
        let s = *self.0.lock().unwrap();
        if s.playing {
            s.base + s.since.elapsed().as_secs_f64()
        } else {
            s.base
        }
    }

    pub fn playing(&self) -> bool {
        self.0.lock().unwrap().playing
    }

    fn set(&self, t: f64, playing: bool) {
        *self.0.lock().unwrap() = ClockState {
            playing,
            base: t,
            since: Instant::now(),
        };
    }
}

/// What the preview needs to know about the project.
#[derive(Clone, PartialEq)]
pub struct Scene {
    pub timeline: Timeline,
    /// Original file -> lighter proxy to decode instead.
    pub proxies: std::collections::HashMap<std::path::PathBuf, std::path::PathBuf>,
    pub canvas: (u32, u32),
    pub background: [u8; 3],
}

impl Default for Scene {
    fn default() -> Self {
        Self {
            timeline: Timeline::default(),
            proxies: Default::default(),
            canvas: (1920, 1080),
            background: [0, 0, 0],
        }
    }
}

enum Cmd {
    Scene(Arc<Scene>),
    /// Something about playback changed: re-read the clock.
    Wake,
}

pub struct Frame {
    pub image: RgbaFrame,
}

pub struct Player {
    pub clock: Clock,
    video_tx: Sender<Cmd>,
    audio_tx: Sender<Cmd>,
    scene: Arc<Scene>,
    view: Arc<Mutex<View>>,
    pub frame: Arc<Mutex<Option<Frame>>>,
    /// Bumped on every seek/play/pause/edit so the audio thread re-syncs.
    generation: Arc<AtomicU64>,
}

impl Player {
    pub fn new(repaint: egui::Context) -> Self {
        let clock = Clock::new();
        let frame = Arc::new(Mutex::new(None));
        let generation = Arc::new(AtomicU64::new(0));
        let view = Arc::new(Mutex::new(View {
            quality: Quality::Auto,
            screen: AUTO_MAX,
        }));
        let (video_tx, video_rx) = channel();
        let (audio_tx, audio_rx) = channel();
        {
            let (clock, frame, view) = (clock.clone(), frame.clone(), view.clone());
            std::thread::Builder::new()
                .name("preview-video".into())
                .spawn(move || {
                    // A panic while decoding a bad frame shouldn't freeze the
                    // preview for the rest of the session: start over.
                    while std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        video_thread(
                            &video_rx,
                            clock.clone(),
                            view.clone(),
                            frame.clone(),
                            repaint.clone(),
                        )
                    }))
                    .is_err()
                    {
                        std::thread::sleep(Duration::from_millis(200));
                    }
                })
                .expect("spawn video thread");
        }
        {
            let (clock, generation) = (clock.clone(), generation.clone());
            std::thread::Builder::new()
                .name("preview-audio".into())
                .spawn(move || {
                    while std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        audio_thread(&audio_rx, clock.clone(), generation.clone())
                    }))
                    .is_err()
                    {
                        std::thread::sleep(Duration::from_millis(200));
                    }
                })
                .expect("spawn audio thread");
        }
        Self {
            clock,
            video_tx,
            audio_tx,
            scene: Arc::new(Scene::default()),
            view,
            frame,
            generation,
        }
    }

    pub fn set_scene(&mut self, scene: Scene) {
        if *self.scene == scene {
            return;
        }
        self.scene = Arc::new(scene);
        let end = self.scene.timeline.duration();
        if self.clock.now() > end {
            self.clock.set(end, false);
        }
        self.generation.fetch_add(1, Ordering::SeqCst);
        let _ = self.video_tx.send(Cmd::Scene(self.scene.clone()));
        let _ = self.audio_tx.send(Cmd::Scene(self.scene.clone()));
    }

    /// Sets how sharp the preview is and how large it is on screen. Only the
    /// picture is redrawn; the sound keeps playing undisturbed.
    pub fn set_view(&self, quality: Quality, screen: (u32, u32)) {
        let new = View { quality, screen };
        let old = std::mem::replace(&mut *self.view.lock().unwrap(), new);
        if old != new {
            let _ = self.video_tx.send(Cmd::Wake);
        }
    }

    /// While scrubbing, the preview shows the nearest frame it can decode
    /// quickly; when scrubbing stops it settles on the exact frame.
    pub fn set_scrubbing(&self, on: bool) {
        if self.clock.1.swap(on, Ordering::Relaxed) != on {
            self.wake();
        }
    }

    fn wake(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        let _ = self.video_tx.send(Cmd::Wake);
        let _ = self.audio_tx.send(Cmd::Wake);
    }

    pub fn seek(&self, t: f64) {
        let t = t.clamp(0.0, self.scene.timeline.duration());
        self.clock.set(t, self.clock.playing());
        self.wake();
    }

    pub fn toggle(&self) {
        if self.clock.playing() {
            self.pause();
        } else {
            self.play();
        }
    }

    pub fn play(&self) {
        let mut t = self.clock.now();
        if t >= self.scene.timeline.duration() - 0.01 {
            t = 0.0; // replay from the start
        }
        self.clock.set(t, true);
        self.wake();
    }

    pub fn pause(&self) {
        self.clock.set(self.clock.now(), false);
        self.wake();
    }

    pub fn time(&self) -> f64 {
        self.clock.now().min(self.scene.timeline.duration())
    }
}

struct Layer {
    reader: VideoReader,
    /// The file actually being decoded (the original or its proxy).
    opened: std::path::PathBuf,
    /// Last scaled frame: (frame time, width, height, image).
    cached: Option<(f64, u32, u32, RgbaFrame)>,
}

fn video_thread(
    rx: &Receiver<Cmd>,
    clock: Clock,
    view: Arc<Mutex<View>>,
    out: Arc<Mutex<Option<Frame>>>,
    repaint: egui::Context,
) {
    let mut scene = Arc::new(Scene::default());
    let mut layers: HashMap<u64, Layer> = HashMap::new();
    let mut texts = crate::text::Cache::default();
    let mut shown_key = None;

    loop {
        let playing = clock.playing();
        // Paused: sleep until something changes. Playing: keep rendering.
        let wait = if playing {
            Duration::from_millis(2)
        } else {
            Duration::from_secs(3600)
        };
        match rx.recv_timeout(wait) {
            Ok(Cmd::Scene(s)) => {
                scene = s;
                shown_key = None;
            }
            Ok(Cmd::Wake) | Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        while let Ok(cmd) = rx.try_recv() {
            if let Cmd::Scene(s) = cmd {
                scene = s;
                shown_key = None;
            }
        }

        let end = scene.timeline.duration();
        let mut t = clock.now();
        if playing && t >= end {
            clock.set(end, false);
            t = end;
            repaint.request_repaint();
        }
        // Parked exactly at the end: show the last frame.
        let t = if t >= end { (end - 0.001).max(0.0) } else { t };
        let active: Vec<&Clip> = scene.timeline.video_layers_at(t);
        layers.retain(|id, _| active.iter().any(|c| c.id == *id));

        let canvas = view.lock().unwrap().size(scene.canvas);
        let mut key = Vec::with_capacity(active.len());
        let mut ready = Vec::with_capacity(active.len());
        texts.retain(|id| active.iter().any(|c| c.id == id));
        for clip in &active {
            let Some(v) = &clip.media.video else { continue };
            let look = Look::of(clip, t);
            if let Some(style) = &clip.text {
                let place = clip.transform.placement(canvas, canvas);
                let size = (
                    (place.full[2].round() as u32).clamp(2, 4096),
                    (place.full[3].round() as u32).clamp(2, 4096),
                );
                let img = texts.get(clip.id, style, size, canvas);
                key.push((
                    clip.id,
                    crate::text::style_key(style, size) ^ look.key().rotate_left(7),
                ));
                ready.push((clip.id, place, look, Some(img)));
                continue;
            }
            let path = scene.proxies.get(clip.path()).unwrap_or(clip.path());
            if layers.get(&clip.id).is_some_and(|l| l.opened != *path) {
                layers.remove(&clip.id); // a proxy just became ready (or was switched off)
            }
            let layer = match layers.entry(clip.id) {
                std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                std::collections::hash_map::Entry::Vacant(e) => {
                    match VideoReader::open(path, AUTO_MAX, clip.media.is_image()) {
                        Ok(reader) => e.insert(Layer {
                            reader,
                            opened: path.clone(),
                            cached: None,
                        }),
                        Err(_) => continue,
                    }
                }
            };
            let found = if clock.scrubbing() {
                layer
                    .reader
                    .goto_fast(clip.src_at(t), Duration::from_millis(40))
            } else if playing && clip.speed > 4.0 {
                layer
                    .reader
                    .goto_ahead(clip.src_at(t), Duration::from_millis(40))
            } else {
                layer.reader.goto(clip.src_at(t))
            };
            if !found {
                continue;
            }
            let ft = layer.reader.current_time().unwrap_or(0.0);
            let place = clip.transform.placement((v.width, v.height), canvas);
            let (fw, fh) = (
                (place.full[2].round() as u32).max(2),
                (place.full[3].round() as u32).max(2),
            );
            let stale =
                !matches!(&layer.cached, Some((t0, w, h, _)) if *t0 == ft && *w == fw && *h == fh);
            if stale {
                // Very large zooms are drawn from a capped size to bound the cost.
                let big = fw.max(fh);
                let (sw, sh) = if big > 4096 {
                    let k = 4096.0 / big as f32;
                    (
                        ((fw as f32 * k) as u32).max(2),
                        ((fh as f32 * k) as u32).max(2),
                    )
                } else {
                    (fw, fh)
                };
                match layer.reader.rgba_sized(sw, sh) {
                    Some(img) => layer.cached = Some((ft, fw, fh, img)),
                    None => continue,
                }
            }
            key.push((
                clip.id,
                ft.to_bits()
                    ^ ((fw as u64) << 40)
                    ^ ((fh as u64) << 20)
                    ^ look.key().rotate_left(7),
            ));
            ready.push((clip.id, place, look, None));
        }

        let key = (canvas, key);
        if shown_key.as_ref() != Some(&key) {
            let mut canvas_px = vec![0u8; canvas.0 as usize * canvas.1 as usize * 4];
            let [r, g, b] = scene.background;
            for px in canvas_px.chunks_exact_mut(4) {
                px.copy_from_slice(&[r, g, b, 255]);
            }
            for (id, place, look, text) in &ready {
                let clip = active.iter().find(|c| c.id == *id).unwrap();
                if let Some(img) = text {
                    blit(&mut canvas_px, canvas, img, place, &clip.transform, look);
                } else if let Some((_, _, _, img)) = &layers[id].cached {
                    blit(&mut canvas_px, canvas, img, place, &clip.transform, look);
                }
            }
            *out.lock().unwrap() = Some(Frame {
                image: RgbaFrame {
                    width: canvas.0 as usize,
                    height: canvas.1 as usize,
                    pixels: canvas_px,
                },
            });
            shown_key = Some(key);
            repaint.request_repaint();
        }
        if playing {
            std::thread::sleep(Duration::from_millis(4));
        }
    }
}

/// How a layer looks at one moment, besides where it is.
#[derive(Clone, Copy, PartialEq)]
pub struct Look {
    /// Opacity factor (fades), on top of the transform's opacity.
    pub alpha: f32,
    pub color: crate::model::ColorAdjust,
}

impl Default for Look {
    fn default() -> Self {
        Self {
            alpha: 1.0,
            color: Default::default(),
        }
    }
}

impl Look {
    pub fn of(clip: &Clip, t: f64) -> Self {
        Self {
            alpha: clip.picture_at(t),
            color: clip.color,
        }
    }

    fn key(&self) -> u64 {
        let c = &self.color;
        [
            self.alpha,
            c.brightness,
            c.contrast,
            c.saturation,
            c.temperature,
        ]
        .iter()
        .fold(0u64, |h, v| h.rotate_left(11) ^ v.to_bits() as u64)
    }
}

/// Colour correction of one pixel (0–255 RGB), matching the export's
/// colorchannelmixer (temperature) then eq (brightness, contrast, saturation).
fn grade(px: [u8; 3], look: &Look, (gr, gb): (f32, f32)) -> [f32; 3] {
    let c = &look.color;
    let mut r = px[0] as f32 / 255.0 * gr;
    let mut g = px[1] as f32 / 255.0;
    let mut b = px[2] as f32 / 255.0 * gb;
    // Luma (BT.601, like eq works on Y) gets brightness and contrast; the
    // colour difference is scaled by the saturation.
    let y = 0.299 * r + 0.587 * g + 0.114 * b;
    let ny = (y - 0.5) * c.contrast + 0.5 + c.brightness;
    let s = c.saturation;
    r = ny + (r - y) * s;
    g = ny + (g - y) * s;
    b = ny + (b - y) * s;
    let l = 255.0;
    [
        (r * l).clamp(0.0, 255.0),
        (g * l).clamp(0.0, 255.0),
        (b * l).clamp(0.0, 255.0),
    ]
}

/// Draws one layer onto the canvas: crop, flip, opacity (including the
/// image's own transparency), colour and fades.
pub fn blit(
    canvas: &mut [u8],
    size: (u32, u32),
    img: &RgbaFrame,
    place: &crate::model::Placement,
    tr: &crate::model::Transform,
    look: &Look,
) {
    let (cw, ch) = (size.0 as i64, size.1 as i64);
    let [fx, fy, fw, fh] = place.full;
    let [vx, vy, vw, vh] = place.visible;
    let x0 = (vx.round() as i64).max(0);
    let y0 = (vy.round() as i64).max(0);
    let x1 = ((vx + vw).round() as i64).min(cw);
    let y1 = ((vy + vh).round() as i64).min(ch);
    if x0 >= x1 || y0 >= y1 || img.width == 0 || img.height == 0 {
        return;
    }
    // The image may be stored smaller than its on-canvas size (zoom cap).
    let sx = img.width as f32 / fw;
    let sy = img.height as f32 / fh;
    let alpha = ((tr.opacity * look.alpha).clamp(0.0, 1.0) * 256.0) as u32;
    if alpha == 0 {
        return;
    }
    let plain = look.color.is_neutral();
    let gains = look.color.temperature_gains();
    let (iw, ih) = (img.width as i64, img.height as i64);
    // Layers are normally decoded at exactly their size on the canvas. Then
    // opaque rows can be copied whole, which is most of the work at 1440p.
    let first = ((x0 as f32 + 0.5 - fx) * sx) as i64;
    let last = ((x1 as f32 - 0.5 - fx) * sx) as i64;
    let copy_rows = plain
        && alpha >= 256
        && !tr.flip_h
        && first >= 0
        && last < iw
        && last - first == x1 - 1 - x0;
    for y in y0..y1 {
        let mut iy = ((y as f32 + 0.5 - fy) * sy) as i64;
        if tr.flip_v {
            iy = ih - 1 - iy;
        }
        let iy = iy.clamp(0, ih - 1) as usize;
        let src_row = &img.pixels[iy * img.width * 4..(iy + 1) * img.width * 4];
        let dst_row = &mut canvas[(y * cw) as usize * 4..((y + 1) * cw) as usize * 4];
        if copy_rows {
            let src = &src_row[first as usize * 4..(last as usize + 1) * 4];
            if src.chunks_exact(4).fold(255, |a, px| a & px[3]) == 255 {
                dst_row[x0 as usize * 4..x1 as usize * 4].copy_from_slice(src);
                continue;
            }
        }
        for x in x0..x1 {
            let mut ix = ((x as f32 + 0.5 - fx) * sx) as i64;
            if tr.flip_h {
                ix = iw - 1 - ix;
            }
            let ix = ix.clamp(0, iw - 1) as usize * 4;
            let d = x as usize * 4;
            let a = (alpha * (src_row[ix + 3] as u32 + 1)) >> 8;
            if a == 0 {
                continue;
            }
            if plain {
                if a >= 256 {
                    dst_row[d..d + 3].copy_from_slice(&src_row[ix..ix + 3]);
                } else {
                    for c in 0..3 {
                        let s = src_row[ix + c] as u32;
                        let o = dst_row[d + c] as u32;
                        dst_row[d + c] = ((s * a + o * (256 - a)) >> 8) as u8;
                    }
                }
            } else {
                let px = grade([src_row[ix], src_row[ix + 1], src_row[ix + 2]], look, gains);
                let af = a.min(256) as f32 / 256.0;
                for c in 0..3 {
                    let o = dst_row[d + c] as f32;
                    dst_row[d + c] = (px[c] * af + o * (1.0 - af)).round() as u8;
                }
            }
        }
    }
}

type Ring = Arc<Mutex<VecDeque<f32>>>;

/// One clip's decoder, kept open while it plays.
struct Source {
    reader: AudioReader,
    /// Decoded stereo samples starting at source time `next`.
    buf: VecDeque<f32>,
    next: f64,
    stretch: Stretch,
}

/// State for changing speed without changing pitch: overlap-add of Hann
/// windowed grains read at `speed` times the rate they're written.
struct Stretch {
    out: VecDeque<f32>,
    acc: Vec<f32>,
    src: VecDeque<f32>,
    /// Source time of `src[0]`.
    src_t: f64,
    /// Source time of the next grain.
    grain_t: f64,
    /// Where the next call is expected to start, to detect seeks.
    next: f64,
}

impl Default for Stretch {
    fn default() -> Self {
        Self {
            out: VecDeque::new(),
            acc: Vec::new(),
            src: VecDeque::new(),
            src_t: 0.0,
            grain_t: 0.0,
            next: f64::NAN,
        }
    }
}

/// Grain length and output hop, in frames (about 21 ms and 10.7 ms at 48 kHz).
const GRAIN: usize = 1024;
const HOP: usize = GRAIN / 2;

impl Source {
    /// Like `take`, but plays the source `speed` times faster at the same pitch.
    fn take_stretched(&mut self, src_t: f64, frames: usize, rate: u32, speed: f64) -> Vec<f32> {
        let r = rate as f64;
        if self.stretch.next.is_nan() || (src_t - self.stretch.next).abs() > 0.05 {
            self.stretch = Stretch {
                acc: vec![0.0; GRAIN * 2],
                src_t,
                grain_t: src_t,
                ..Default::default()
            };
        }
        while self.stretch.out.len() < frames * 2 {
            let st = &mut self.stretch;
            // Drop source audio before this grain.
            let mut off = ((st.grain_t - st.src_t) * r).round().max(0.0) as usize;
            let drop = off.min(st.src.len() / 2);
            st.src.drain(..drop * 2);
            st.src_t += drop as f64 / r;
            off -= drop;
            // Read ahead enough for the grain.
            while self.stretch.src.len() / 2 < off + GRAIN {
                let t = self.stretch.src_t + (self.stretch.src.len() / 2) as f64 / r;
                let more = self.take(t, 4096, rate);
                self.stretch.src.extend(more);
            }
            let st = &mut self.stretch;
            for i in 0..GRAIN {
                let w = 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / GRAIN as f32).cos();
                st.acc[2 * i] += w * st.src[2 * (off + i)];
                st.acc[2 * i + 1] += w * st.src[2 * (off + i) + 1];
            }
            st.out.extend(st.acc.drain(..HOP * 2));
            st.acc.extend(std::iter::repeat_n(0.0, HOP * 2));
            st.grain_t += HOP as f64 * speed / r;
        }
        self.stretch.next = src_t + frames as f64 * speed / r;
        self.stretch.out.drain(..frames * 2).collect()
    }

    /// Takes `frames` stereo frames starting at source time `src_t`.
    fn take(&mut self, src_t: f64, frames: usize, rate: u32) -> Vec<f32> {
        if self.next.is_nan() || (src_t - self.next).abs() > 0.03 {
            self.reader.seek(src_t);
            self.buf.clear();
            // Decode until the chunk covering src_t, dropping earlier samples.
            while let Some((t0, samples)) = self.reader.next_chunk() {
                let len = samples.len() / 2;
                if t0 + len as f64 / rate as f64 <= src_t {
                    continue;
                }
                if t0 > src_t {
                    let pad = ((t0 - src_t) * rate as f64) as usize;
                    self.buf.extend(std::iter::repeat_n(0.0, pad * 2));
                }
                let skip = (((src_t - t0) * rate as f64).max(0.0) as usize).min(len);
                self.buf.extend(&samples[skip * 2..]);
                break;
            }
        }
        while self.buf.len() < frames * 2 {
            match self.reader.next_chunk() {
                Some((_, s)) => self.buf.extend(s),
                None => {
                    let missing = frames * 2 - self.buf.len();
                    self.buf.extend(std::iter::repeat_n(0.0, missing));
                }
            }
        }
        self.next = src_t + frames as f64 / rate as f64;
        self.buf.drain(..frames * 2).collect()
    }
}

fn audio_thread(rx: &Receiver<Cmd>, clock: Clock, generation: Arc<AtomicU64>) {
    let ring: Ring = Arc::new(Mutex::new(VecDeque::new()));
    // The output stream must live on this thread (it is not Send on every OS).
    let Some((_stream, rate)) = open_output(ring.clone()) else {
        while rx.recv().is_ok() {}
        return;
    };

    let mut scene = Arc::new(Scene::default());
    let mut seen_gen = u64::MAX;
    let mut cursor = 0.0f64; // timeline time of the next sample to mix
    let mut sources: HashMap<u64, Source> = HashMap::new();
    let block_s = AUDIO_BLOCK as f64 / rate as f64;

    loop {
        let playing = clock.playing();
        let wait = if playing {
            Duration::from_millis(5)
        } else {
            Duration::from_secs(3600)
        };
        match rx.recv_timeout(wait) {
            Ok(Cmd::Scene(s)) => scene = s,
            Ok(Cmd::Wake) | Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        while let Ok(cmd) = rx.try_recv() {
            if let Cmd::Scene(s) = cmd {
                scene = s;
            }
        }

        let gen = generation.load(Ordering::SeqCst);
        if gen != seen_gen {
            seen_gen = gen;
            ring.lock().unwrap().clear();
            cursor = clock.now();
        }
        if !clock.playing() {
            ring.lock().unwrap().clear();
            continue;
        }

        let want = (rate as f64 * 2.0 * AUDIO_AHEAD_S) as usize;
        while ring.lock().unwrap().len() < want && cursor < scene.timeline.duration() + 0.5 {
            let mix = mix_block(&scene.timeline, cursor, rate, &mut sources);
            ring.lock().unwrap().extend(mix);
            cursor += block_s;
        }
    }
}

/// Mixes one block of every audible clip starting at timeline time `t0`.
fn mix_block(
    timeline: &Timeline,
    t0: f64,
    rate: u32,
    sources: &mut HashMap<u64, Source>,
) -> Vec<f32> {
    let t1 = t0 + AUDIO_BLOCK as f64 / rate as f64;
    let mut mix = vec![0.0f32; AUDIO_BLOCK * 2];
    let mut live = Vec::new();
    for clip in timeline.audible_clips() {
        if clip.end() <= t0 || clip.start >= t1 {
            continue;
        }
        live.push(clip.id);
        // Frames of this block the clip covers.
        let first = (((clip.start - t0) * rate as f64).ceil().max(0.0) as usize).min(AUDIO_BLOCK);
        let last = (((clip.end() - t0) * rate as f64).floor() as usize).min(AUDIO_BLOCK);
        if last <= first {
            continue;
        }
        let src_t = clip.src_at(t0 + first as f64 / rate as f64);
        let src = match sources.entry(clip.id) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(e) => {
                match AudioReader::open(clip.path(), rate) {
                    Ok(reader) => e.insert(Source {
                        reader,
                        buf: VecDeque::new(),
                        next: f64::NAN,
                        stretch: Stretch::default(),
                    }),
                    Err(_) => continue,
                }
            }
        };
        let samples = if (clip.speed - 1.0).abs() < 1e-6 {
            src.take(src_t, last - first, rate)
        } else {
            src.take_stretched(src_t, last - first, rate, clip.speed)
        };
        let g0 = clip.gain_at(t0 + first as f64 / rate as f64);
        let g1 = clip.gain_at(t0 + last as f64 / rate as f64);
        let n = (last - first).max(1) as f32;
        for (i, frame) in samples.chunks_exact(2).enumerate() {
            let g = g0 + (g1 - g0) * i as f32 / n;
            mix[(first + i) * 2] += frame[0] * g;
            mix[(first + i) * 2 + 1] += frame[1] * g;
        }
    }
    sources.retain(|id, _| live.contains(id));
    for s in &mut mix {
        *s = s.clamp(-1.0, 1.0);
    }
    mix
}

/// Opens the default output device. Returns the stream and its sample rate.
fn open_output(ring: Ring) -> Option<(cpal::Stream, u32)> {
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    let device = cpal::default_host().default_output_device()?;
    let config = device.default_output_config().ok()?;
    let format = config.sample_format();
    let config: cpal::StreamConfig = config.into();
    let rate = config.sample_rate;
    let channels = config.channels as usize;

    fn fill<T: cpal::SizedSample + cpal::FromSample<f32>>(
        out: &mut [T],
        channels: usize,
        ring: &Ring,
    ) {
        let mut ring = ring.lock().unwrap();
        for frame in out.chunks_mut(channels) {
            let l = ring.pop_front().unwrap_or(0.0);
            let r = ring.pop_front().unwrap_or(0.0);
            for (i, s) in frame.iter_mut().enumerate() {
                let v = match (channels, i) {
                    (1, _) => (l + r) * 0.5,
                    (_, 0) => l,
                    (_, 1) => r,
                    _ => 0.0,
                };
                *s = T::from_sample(v);
            }
        }
    }

    let err = |e| eprintln!("audio output error: {e}");
    let stream = match format {
        cpal::SampleFormat::F32 => device.build_output_stream(
            config,
            move |out: &mut [f32], _: &cpal::OutputCallbackInfo| fill(out, channels, &ring),
            err,
            None,
        ),
        cpal::SampleFormat::I16 => device.build_output_stream(
            config,
            move |out: &mut [i16], _: &cpal::OutputCallbackInfo| fill(out, channels, &ring),
            err,
            None,
        ),
        cpal::SampleFormat::I32 => device.build_output_stream(
            config,
            move |out: &mut [i32], _: &cpal::OutputCallbackInfo| fill(out, channels, &ring),
            err,
            None,
        ),
        _ => return None,
    }
    .ok()?;
    stream.play().ok()?;
    Some((stream, rate))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Placement, Transform};

    fn solid(w: usize, h: usize, rgb: [u8; 3]) -> RgbaFrame {
        let mut pixels = Vec::with_capacity(w * h * 4);
        for _ in 0..w * h {
            pixels.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
        }
        RgbaFrame {
            width: w,
            height: h,
            pixels,
        }
    }

    fn px(canvas: &[u8], w: u32, x: u32, y: u32) -> [u8; 3] {
        let i = ((y * w + x) * 4) as usize;
        [canvas[i], canvas[i + 1], canvas[i + 2]]
    }

    #[test]
    fn blit_places_crops_and_blends() {
        let size = (40, 20);
        let mut canvas = vec![0u8; 40 * 20 * 4];
        let img = solid(10, 10, [200, 100, 0]);
        let place = Placement {
            full: [5.0, 5.0, 10.0, 10.0],
            visible: [7.0, 5.0, 8.0, 10.0],
        };
        blit(
            &mut canvas,
            size,
            &img,
            &place,
            &Transform::default(),
            &Look::default(),
        );
        assert_eq!(
            px(&canvas, 40, 6, 8),
            [0, 0, 0],
            "cropped-off column stays empty"
        );
        assert_eq!(px(&canvas, 40, 8, 8), [200, 100, 0]);
        assert_eq!(px(&canvas, 40, 16, 8), [0, 0, 0]);

        let half = Transform {
            opacity: 0.5,
            ..Default::default()
        };
        let white = solid(10, 10, [255, 255, 255]);
        let p = Placement {
            full: [30.0, 0.0, 10.0, 10.0],
            visible: [30.0, 0.0, 10.0, 10.0],
        };
        blit(&mut canvas, size, &white, &p, &half, &Look::default());
        let c = px(&canvas, 40, 35, 5);
        assert!(
            (126..=129).contains(&c[0]),
            "half opacity over black: {c:?}"
        );
    }

    /// Rows copied whole must look the same as rows blended pixel by pixel.
    #[test]
    fn copied_rows_match_blended_rows() {
        let mut img = solid(6, 4, [0, 0, 0]);
        for (i, px) in img.pixels.chunks_exact_mut(4).enumerate() {
            px[0] = i as u8 * 10;
        }
        img.pixels[6 * 4 + 3] = 0; // one see-through pixel at the start of row 1
        let place = Placement {
            full: [1.0, 1.0, 6.0, 4.0],
            visible: [2.0, 1.0, 4.0, 4.0],
        };
        let mut canvas = [7u8, 7, 7, 255].repeat(8 * 6);
        let tr = Transform::default();
        blit(&mut canvas, (8, 6), &img, &place, &tr, &Look::default());
        assert_eq!(px(&canvas, 8, 1, 1), [7, 7, 7], "cropped off");
        assert_eq!(px(&canvas, 8, 2, 1), [10, 0, 0]);
        assert_eq!(px(&canvas, 8, 5, 1), [40, 0, 0]);
        assert_eq!(px(&canvas, 8, 6, 1), [7, 7, 7], "cropped off");
        assert_eq!(px(&canvas, 8, 3, 4), [200, 0, 0]);
        // Uncropped, row 1 has a hole and still blends.
        let full = Placement {
            visible: place.full,
            ..place
        };
        blit(&mut canvas, (8, 6), &img, &full, &tr, &Look::default());
        assert_eq!(px(&canvas, 8, 1, 2)[0], 7, "see-through");
        assert_eq!(px(&canvas, 8, 2, 2), [70, 0, 0]);
        assert_eq!(px(&canvas, 8, 1, 3), [120, 0, 0]);
    }

    #[test]
    fn offscreen_layers_are_clipped() {
        let mut canvas = vec![0u8; 8 * 8 * 4];
        let img = solid(4, 4, [9, 9, 9]);
        let place = Placement {
            full: [-2.0, -2.0, 4.0, 4.0],
            visible: [-2.0, -2.0, 4.0, 4.0],
        };
        blit(
            &mut canvas,
            (8, 8),
            &img,
            &place,
            &Transform::default(),
            &Look::default(),
        );
        assert_eq!(px(&canvas, 8, 1, 1), [9, 9, 9]);
        assert_eq!(px(&canvas, 8, 2, 2), [0, 0, 0]);
    }

    #[test]
    fn preview_keeps_aspect() {
        let size = |quality, canvas| {
            let screen = (4000, 4000);
            View { quality, screen }.size(canvas)
        };
        assert_eq!(size(Quality::Auto, (2560, 1440)), (1280, 720));
        assert_eq!(size(Quality::Auto, (1080, 1920)), (405, 720));
        assert_eq!(size(Quality::Auto, (640, 360)), (640, 360));
        assert_eq!(size(Quality::P360, (2560, 1440)), (640, 360));
        assert_eq!(size(Quality::P720, (1080, 1920)), (720, 1280));
        assert_eq!(size(Quality::P1080, (2560, 1440)), (1920, 1080));
        assert_eq!(size(Quality::P1080, (640, 360)), (640, 360));
        assert_eq!(size(Quality::Full, (2560, 1440)), (2560, 1440));
    }

    /// Time per preview frame at each quality: set CUTLINE_BENCH to a video
    /// and run with `cargo test --release bench_quality -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn bench_quality() {
        let Ok(path) = std::env::var("CUTLINE_BENCH") else {
            return;
        };
        ffmpeg_next::init().unwrap();
        let source = {
            let v = crate::probe::probe(std::path::Path::new(&path)).unwrap();
            let v = v.video.as_ref().unwrap();
            (v.width, v.height)
        };
        for quality in Quality::ALL {
            let screen = (4000, 4000);
            let canvas = View { quality, screen }.size(source);
            let mut r = VideoReader::open(std::path::Path::new(&path), AUTO_MAX, false).unwrap();
            let tr = Transform::default();
            let place = tr.placement(source, canvas);
            let mut px = vec![0u8; canvas.0 as usize * canvas.1 as usize * 4];
            let mut ms = [0.0; 4];
            let n = 240;
            for i in 0..n {
                let mut at = Instant::now();
                let mut lap = |k: usize| {
                    ms[k] += at.elapsed().as_secs_f64() * 1000.0 / n as f64;
                    at = Instant::now();
                };
                assert!(r.goto(i as f64 / r.fps));
                lap(0);
                let img = r.rgba_sized(canvas.0, canvas.1).unwrap();
                lap(1);
                blit(&mut px, canvas, &img, &place, &tr, &Look::default());
                lap(2);
                let size = [canvas.0 as usize, canvas.1 as usize];
                std::hint::black_box(egui::ColorImage::from_rgba_premultiplied(size, &px));
                lap(3);
            }
            eprintln!(
                "{:>5} {canvas:?}: decode {:.1} + scale {:.1} + blend {:.1} ms, upload copy {:.1} ms",
                quality.label(),
                ms[0],
                ms[1],
                ms[2],
                ms[3]
            );
        }
    }

    #[test]
    fn preview_is_never_larger_than_on_screen() {
        let size = |quality| {
            let screen = (1000, 563);
            View { quality, screen }.size((2560, 1440))
        };
        assert_eq!(size(Quality::Full), (1000, 563));
        assert_eq!(size(Quality::P720), (1000, 563));
        assert_eq!(size(Quality::P360), (640, 360));
    }

    #[test]
    fn steps_above_the_canvas_mean_full() {
        assert_eq!(Quality::P1080.on((1920, 1080)), Quality::Full);
        assert_eq!(Quality::P720.on((1920, 1080)), Quality::P720);
        assert_eq!(Quality::Auto.on((640, 360)), Quality::Auto);
    }

    /// Mixing a real file: the clip's audio lands at its timeline position.
    /// Mixing at the top speed with sound must be far faster than real time.
    /// Set CUTLINE_BENCH and run with `-- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn bench_fast_sound() {
        let Ok(path) = std::env::var("CUTLINE_BENCH") else {
            return;
        };
        ffmpeg_next::init().unwrap();
        let mut t = Timeline::default();
        t.append(Arc::new(
            crate::probe::probe(std::path::Path::new(&path)).unwrap(),
        ));
        let r = t.find(t.video[0].clips[0].id).unwrap();
        t.set_speed(r, crate::model::MAX_SOUND_SPEED);
        let (mut sources, mut at) = (HashMap::new(), 0.0);
        let start = Instant::now();
        while at < 10.0 {
            mix_block(&t, at, 48000, &mut sources);
            at += AUDIO_BLOCK as f64 / 48000.0;
        }
        eprintln!("{:.0}x real time", at / start.elapsed().as_secs_f64());
    }

    #[test]
    fn mixes_clip_audio_at_its_start() {
        let dir = std::env::temp_dir().join(format!("cutline-mix-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("tone.wav");
        let ok = std::process::Command::new("ffmpeg")
            .args([
                "-y",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=48000",
                "-t",
                "2",
            ])
            .arg(&src)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !ok {
            return;
        }
        ffmpeg_next::init().unwrap();
        let media = Arc::new(crate::probe::probe(&src).unwrap());
        let mut tl = Timeline::default();
        let id = tl.append(media);
        let r = tl.find(id).unwrap();
        tl.get_mut(r).unwrap().start = 0.0;
        tl.audio[0].clips[0].start = 1.0; // starts at 1 s
        let mut sources = HashMap::new();
        let rate = 48000;
        let before = mix_block(&tl, 0.5, rate, &mut sources);
        assert!(before.iter().all(|s| *s == 0.0), "silent before the clip");
        let during = mix_block(&tl, 1.2, rate, &mut sources);
        let peak = during.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(peak > 0.05, "tone audible during the clip, peak {peak}");
        tl.audio[0].clips[0].volume = 0.0;
        let muted = mix_block(&tl, 1.3, rate, &mut sources);
        assert!(muted.iter().all(|s| s.abs() < 1e-6));
        std::fs::remove_dir_all(dir).ok();
    }
}

//! Thumbnails for the media bin and timeline filmstrips, made on background
//! threads and uploaded as textures as they arrive.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};

use egui::{ColorImage, TextureHandle, TextureOptions};

use crate::decode::{AudioReader, RgbaFrame, VideoReader};
use crate::probe::MediaInfo;

const THUMB_SIZE: (u32, u32) = (192, 108);
/// Filmstrip frames per file (spread evenly across its duration).
const STRIP_FRAMES: usize = 24;
const WORKERS: usize = 2;

struct Job {
    media: Arc<MediaInfo>,
}

struct Done {
    path: PathBuf,
    /// (source time, image), in time order.
    frames: Vec<(f64, RgbaFrame)>,
}

#[derive(Default)]
pub struct Strip {
    pub frames: Vec<(f64, TextureHandle)>,
}

impl Strip {
    /// The frame closest to source time `t`.
    pub fn at(&self, t: f64) -> Option<&TextureHandle> {
        self.frames
            .iter()
            .min_by(|a, b| (a.0 - t).abs().total_cmp(&(b.0 - t).abs()))
            .map(|(_, tex)| tex)
    }

    /// The cover image for the media bin: a frame about 10% in.
    pub fn cover(&self) -> Option<&TextureHandle> {
        let n = self.frames.len();
        (n > 0).then(|| &self.frames[(n / 10).min(n - 1)].1)
    }
}

pub struct Thumbnails {
    jobs: Sender<Job>,
    done: Receiver<Done>,
    pub strips: HashMap<PathBuf, Strip>,
    requested: std::collections::HashSet<PathBuf>,
    peak_jobs: Sender<Arc<MediaInfo>>,
    peak_done: Receiver<(PathBuf, Vec<u8>)>,
    peaks: HashMap<PathBuf, Vec<u8>>,
    peaks_requested: std::collections::HashSet<PathBuf>,
}

impl Thumbnails {
    pub fn new(repaint: egui::Context) -> Self {
        let (jobs, job_rx) = channel::<Job>();
        let (done_tx, done) = channel();
        let job_rx = Arc::new(Mutex::new(job_rx));
        for _ in 0..WORKERS {
            let (job_rx, done_tx, repaint) = (job_rx.clone(), done_tx.clone(), repaint.clone());
            std::thread::spawn(move || loop {
                let job = match job_rx.lock().unwrap().recv() {
                    Ok(j) => j,
                    Err(_) => return,
                };
                let frames = make_strip(&job.media);
                let _ = done_tx.send(Done {
                    path: job.media.path.clone(),
                    frames,
                });
                repaint.request_repaint();
            });
        }
        // Waveforms decode a file's whole audio track, so they get their own
        // thread and never hold up the filmstrips.
        let (peak_jobs, peak_rx) = channel::<Arc<MediaInfo>>();
        let (peak_tx, peak_done) = channel();
        std::thread::spawn(move || {
            while let Ok(media) = peak_rx.recv() {
                let peaks = make_peaks(&media.path);
                if peak_tx.send((media.path.clone(), peaks)).is_err() {
                    return;
                }
                repaint.request_repaint();
            }
        });
        Self {
            jobs,
            done,
            strips: HashMap::new(),
            requested: Default::default(),
            peak_jobs,
            peak_done,
            peaks: HashMap::new(),
            peaks_requested: Default::default(),
        }
    }

    pub fn request(&mut self, media: &Arc<MediaInfo>) {
        if media.audio.is_some() && self.peaks_requested.insert(media.path.clone()) {
            let _ = self.peak_jobs.send(media.clone());
        }
        if media.video.is_some() && self.requested.insert(media.path.clone()) {
            let _ = self.jobs.send(Job {
                media: media.clone(),
            });
        }
    }

    /// Uploads finished thumbnails. Call once per frame.
    pub fn poll(&mut self, ctx: &egui::Context) {
        while let Ok((path, peaks)) = self.peak_done.try_recv() {
            self.peaks.insert(path, peaks);
        }
        while let Ok(done) = self.done.try_recv() {
            let frames = done
                .frames
                .into_iter()
                .enumerate()
                .map(|(i, (t, img))| {
                    let image =
                        ColorImage::from_rgba_unmultiplied([img.width, img.height], &img.pixels);
                    let name = format!("thumb:{}:{i}", done.path.display());
                    (t, ctx.load_texture(name, image, TextureOptions::LINEAR))
                })
                .collect();
            self.strips.insert(done.path, Strip { frames });
        }
    }

    pub fn get(&self, path: &Path) -> Option<&Strip> {
        self.strips.get(path)
    }

    /// Audio peaks for a file, one byte (0–255) per 1/`PEAKS_PER_SECOND` s.
    pub fn peaks(&self, path: &Path) -> Option<&[u8]> {
        self.peaks.get(path).map(|v| v.as_slice())
    }
}

/// Decodes a file's audio at a low sample rate and keeps the loudest sample
/// of each slice, scaled to a byte.
pub fn make_peaks(path: &Path) -> Vec<u8> {
    const RATE: u32 = 8000;
    let per_peak = (RATE as f64 / crate::timeline::PEAKS_PER_SECOND) as usize;
    let Ok(mut reader) = AudioReader::open(path, RATE) else {
        return vec![];
    };
    let mut peaks = Vec::new();
    let mut current = 0f32;
    let mut count = 0usize;
    while let Some((_, samples)) = reader.next_chunk() {
        for frame in samples.chunks_exact(2) {
            current = current.max(frame[0].abs()).max(frame[1].abs());
            count += 1;
            if count == per_peak {
                peaks.push((current.min(1.0) * 255.0) as u8);
                current = 0.0;
                count = 0;
            }
        }
    }
    if count > 0 {
        peaks.push((current.min(1.0) * 255.0) as u8);
    }
    peaks
}

fn make_strip(media: &MediaInfo) -> Vec<(f64, RgbaFrame)> {
    let Ok(mut reader) = VideoReader::open(&media.path, THUMB_SIZE, media.is_image()) else {
        return vec![];
    };
    if media.is_image() || media.duration_s <= 0.0 {
        return reader
            .snapshot(0.0)
            .map(|f| vec![(0.0, f)])
            .unwrap_or_default();
    }
    let step = media.duration_s / STRIP_FRAMES as f64;
    (0..STRIP_FRAMES)
        .filter_map(|i| {
            let t = step * (i as f64 + 0.5);
            let frame = reader.snapshot(t)?;
            Some((reader.current_time().unwrap_or(t), frame))
        })
        .collect()
}

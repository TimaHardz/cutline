//! Real-time preview: a video thread and an audio thread follow one shared
//! clock, so decoding never blocks the UI.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::decode::{AudioReader, RgbaFrame, VideoReader};
use crate::model::Track;

/// Largest preview frame. Scaling 1440p down to this keeps conversion cheap.
const PREVIEW_MAX: (u32, u32) = (1280, 720);
/// How far ahead the audio thread decodes.
const AUDIO_AHEAD_S: f64 = 0.25;

#[derive(Clone, Copy)]
struct ClockState {
    playing: bool,
    /// Timeline time at `since`.
    base: f64,
    since: Instant,
}

/// Wall-clock playhead shared by the UI, video and audio threads.
#[derive(Clone)]
pub struct Clock(Arc<Mutex<ClockState>>);

impl Clock {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(ClockState {
            playing: false,
            base: 0.0,
            since: Instant::now(),
        })))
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

enum Cmd {
    Track(Arc<Track>),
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
    track: Arc<Track>,
    pub frame: Arc<Mutex<Option<Frame>>>,
    /// Bumped on every seek/play/pause so the audio thread drops stale samples.
    generation: Arc<AtomicU64>,
}

impl Player {
    pub fn new(repaint: egui::Context) -> Self {
        let clock = Clock::new();
        let frame = Arc::new(Mutex::new(None));
        let generation = Arc::new(AtomicU64::new(0));
        let (video_tx, video_rx) = channel();
        let (audio_tx, audio_rx) = channel();
        {
            let (clock, frame) = (clock.clone(), frame.clone());
            std::thread::Builder::new()
                .name("preview-video".into())
                .spawn(move || video_thread(video_rx, clock, frame, repaint))
                .expect("spawn video thread");
        }
        {
            let (clock, generation) = (clock.clone(), generation.clone());
            std::thread::Builder::new()
                .name("preview-audio".into())
                .spawn(move || audio_thread(audio_rx, clock, generation))
                .expect("spawn audio thread");
        }
        Self {
            clock,
            video_tx,
            audio_tx,
            track: Arc::new(Track::default()),
            frame,
            generation,
        }
    }

    pub fn set_track(&mut self, track: &Track) {
        if *self.track == *track {
            return;
        }
        self.track = Arc::new(track.clone());
        let end = self.track.duration();
        if self.clock.now() > end {
            self.clock.set(end, false);
        }
        self.generation.fetch_add(1, Ordering::SeqCst);
        let _ = self.video_tx.send(Cmd::Track(self.track.clone()));
        let _ = self.audio_tx.send(Cmd::Track(self.track.clone()));
    }

    fn wake(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        let _ = self.video_tx.send(Cmd::Wake);
        let _ = self.audio_tx.send(Cmd::Wake);
    }

    pub fn seek(&self, t: f64) {
        let t = t.clamp(0.0, self.track.duration());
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
        if t >= self.track.duration() - 0.01 {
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
        self.clock.now().min(self.track.duration())
    }
}

fn video_thread(
    rx: Receiver<Cmd>,
    clock: Clock,
    out: Arc<Mutex<Option<Frame>>>,
    repaint: egui::Context,
) {
    let mut track = Arc::new(Track::default());
    let mut reader: Option<VideoReader> = None;
    let mut shown: Option<(usize, f64)> = None; // (clip index, frame time) last published
    let mut dirty = true;

    loop {
        let playing = clock.playing();
        let wait = if playing || dirty {
            Duration::from_millis(2)
        } else {
            Duration::from_secs(3600)
        };
        match rx.recv_timeout(wait) {
            Ok(Cmd::Track(t)) => {
                track = t;
                shown = None;
                dirty = true;
            }
            Ok(Cmd::Wake) => dirty = true,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        while let Ok(cmd) = rx.try_recv() {
            if let Cmd::Track(t) = cmd {
                track = t;
                shown = None;
            }
            dirty = true;
        }

        let mut t = clock.now();
        let end = track.duration();
        if playing && t >= end {
            clock.set(end, false);
            t = end;
            repaint.request_repaint();
        }
        // Show the last frame when parked exactly at the end.
        let Some(hit) = track.hit(t).or_else(|| track.hit((end - 0.001).max(0.0))) else {
            *out.lock().unwrap() = None;
            reader = None;
            dirty = false;
            repaint.request_repaint();
            continue;
        };
        let clip = &track.clips[hit.index];
        if clip.media.video.is_none() {
            *out.lock().unwrap() = None;
            dirty = false;
            continue;
        }

        if reader.as_ref().is_none_or(|r| r.path != *clip.path()) {
            reader = VideoReader::open(clip.path(), PREVIEW_MAX, clip.media.is_image()).ok();
            shown = None;
        }
        let Some(r) = reader.as_mut() else { continue };
        if !r.goto(hit.src_time) {
            continue;
        }
        let frame_time = r.current_time().unwrap_or(0.0);
        if shown != Some((hit.index, frame_time)) {
            if let Some(image) = r.rgba() {
                *out.lock().unwrap() = Some(Frame { image });
                shown = Some((hit.index, frame_time));
                repaint.request_repaint();
            }
        }
        dirty = false;
        if playing {
            // Sleep until roughly the next frame is due.
            let next = (1.0 / r.fps).min(0.05) * 0.5;
            std::thread::sleep(Duration::from_secs_f64(next));
        }
    }
}

type Ring = Arc<Mutex<VecDeque<f32>>>;

fn audio_thread(rx: Receiver<Cmd>, clock: Clock, generation: Arc<AtomicU64>) {
    let ring: Ring = Arc::new(Mutex::new(VecDeque::new()));
    // The output stream must live on this thread (it is not Send on every OS).
    let Some((_stream, rate)) = open_output(ring.clone()) else {
        // No audio device: keep draining commands so senders never block.
        while rx.recv().is_ok() {}
        return;
    };

    let mut track = Arc::new(Track::default());
    let mut seen_gen = u64::MAX;
    // Where decoding continues: (clip index, source time), timeline time.
    let mut cursor: Option<(usize, f64)> = None;
    let mut reader: Option<(usize, AudioReader)> = None;

    loop {
        let playing = clock.playing();
        let wait = if playing {
            Duration::from_millis(10)
        } else {
            Duration::from_secs(3600)
        };
        match rx.recv_timeout(wait) {
            Ok(Cmd::Track(t)) => track = t,
            Ok(Cmd::Wake) | Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        while let Ok(cmd) = rx.try_recv() {
            if let Cmd::Track(t) = cmd {
                track = t;
            }
        }

        let gen = generation.load(Ordering::SeqCst);
        if gen != seen_gen {
            seen_gen = gen;
            ring.lock().unwrap().clear();
            reader = None;
            cursor = track.hit(clock.now()).map(|h| (h.index, h.src_time));
        }
        if !clock.playing() {
            ring.lock().unwrap().clear();
            continue;
        }

        // Keep the ring topped up.
        let want = (rate as f64 * 2.0 * AUDIO_AHEAD_S) as usize;
        while ring.lock().unwrap().len() < want {
            let Some((index, src_t)) = cursor else { break };
            let Some(clip) = track.clips.get(index) else {
                cursor = None;
                break;
            };
            let remaining = clip.src_out - src_t;
            if remaining <= 0.0 {
                cursor = Some((
                    index + 1,
                    track.clips.get(index + 1).map_or(0.0, |c| c.src_in),
                ));
                reader = None;
                continue;
            }
            let chunk: Vec<f32> = if clip.media.audio.is_some() {
                if reader.as_ref().is_none_or(|(i, _)| *i != index) {
                    reader = AudioReader::open(clip.path(), rate).ok().map(|mut r| {
                        r.seek(src_t);
                        (index, r)
                    });
                }
                match reader.as_mut().and_then(|(_, r)| r.next_chunk()) {
                    Some((t0, mut samples)) => {
                        // Drop samples before the cursor (after a seek lands early).
                        let skip =
                            (((src_t - t0) * rate as f64).max(0.0) as usize * 2).min(samples.len());
                        samples.drain(..skip);
                        samples
                    }
                    None => silence(remaining.min(0.05), rate), // file ended early
                }
            } else {
                silence(remaining.min(0.05), rate)
            };
            // Stop exactly at the clip's out point.
            let max = (remaining * rate as f64) as usize * 2;
            let take = chunk.len().min(max);
            let advanced = (take / 2) as f64 / rate as f64;
            cursor = Some((
                index,
                if take == max {
                    clip.src_out
                } else {
                    src_t + advanced.max(1e-4)
                },
            ));
            ring.lock().unwrap().extend(&chunk[..take]);
        }
    }
}

fn silence(seconds: f64, rate: u32) -> Vec<f32> {
    vec![0.0; ((seconds * rate as f64) as usize).max(1) * 2]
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

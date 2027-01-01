//! Sequential readers for one source file: video frames as RGBA, audio as
//! interleaved stereo f32. Used by the preview; the exporter uses the FFmpeg CLI.

use std::path::Path;

use ffmpeg::format::{sample::Type as SampleType, Pixel, Sample};
use ffmpeg::software::{resampling, scaling};
use ffmpeg::{ChannelLayout, Rational};
use ffmpeg_next as ffmpeg;

const AV_TIME_BASE: f64 = ffmpeg::ffi::AV_TIME_BASE as f64;

fn seconds(r: Rational) -> f64 {
    if r.denominator() == 0 {
        0.0
    } else {
        f64::from(r.numerator()) / f64::from(r.denominator())
    }
}

/// Opens `path` and returns the input plus the index, time base and start
/// offset (seconds) of its best stream of `kind`.
fn open_stream(
    path: &Path,
    kind: ffmpeg::media::Type,
) -> Result<(ffmpeg::format::context::Input, usize, f64, f64), String> {
    let input = ffmpeg::format::input(path).map_err(|e| e.to_string())?;
    let stream = input.streams().best(kind).ok_or("no stream")?;
    let tb = seconds(stream.time_base());
    let start = match stream.start_time() {
        ts if ts == ffmpeg::ffi::AV_NOPTS_VALUE => 0.0,
        ts => ts as f64 * tb,
    };
    let index = stream.index();
    let mut input = input;
    // Skip the other streams' data entirely. For a 2-hour recording this
    // means reading a few hundred MB of audio instead of the whole file.
    for i in 0..input.nb_streams() as usize {
        if i != index {
            if let Some(mut s) = input.stream_mut(i) {
                // SAFETY: plain field write on a stream owned by `input`.
                unsafe {
                    (*s.as_mut_ptr()).discard = ffmpeg::ffi::AVDiscard::AVDISCARD_ALL;
                }
            }
        }
    }
    Ok((input, index, tb, start))
}

fn decoder_for(
    input: &ffmpeg::format::context::Input,
    index: usize,
) -> Result<ffmpeg::codec::context::Context, String> {
    let stream = input.stream(index).ok_or("stream vanished")?;
    let mut ctx = ffmpeg::codec::context::Context::from_parameters(stream.parameters())
        .map_err(|e| e.to_string())?;
    // Use every core: 1440p60 H.264 needs it for smooth playback.
    #[allow(clippy::needless_update)] // older FFmpeg versions have an extra field
    ctx.set_threading(ffmpeg::codec::threading::Config {
        kind: ffmpeg::codec::threading::Type::Frame,
        count: 0,
        ..Default::default()
    });
    Ok(ctx)
}

pub struct RgbaFrame {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u8>,
}

/// Source size and format plus output size: a scaler is reused while these match.
type ScalerKey = (u32, u32, Pixel, u32, u32);

pub struct VideoReader {
    input: ffmpeg::format::context::Input,
    index: usize,
    decoder: ffmpeg::decoder::Video,
    tb: f64,
    start: f64,
    pub fps: f64,
    still: bool,
    scaler: Option<(ScalerKey, scaling::Context)>,
    out_size: (u32, u32),
    last: Option<(f64, ffmpeg::frame::Video)>,
    eof: bool,
}

impl VideoReader {
    /// `max_size` bounds the RGBA output; frames are scaled down to fit.
    pub fn open(path: &Path, max_size: (u32, u32), still: bool) -> Result<Self, String> {
        let (input, index, tb, start) = open_stream(path, ffmpeg::media::Type::Video)?;
        let stream = input.stream(index).ok_or("stream vanished")?;
        let fps = match seconds(stream.avg_frame_rate()) {
            f if f > 0.0 => f,
            _ => 30.0,
        };
        let decoder = decoder_for(&input, index)?
            .decoder()
            .video()
            .map_err(|e| e.to_string())?;
        let (w, h) = (decoder.width().max(2), decoder.height().max(2));
        let scale = (max_size.0 as f64 / w as f64)
            .min(max_size.1 as f64 / h as f64)
            .min(1.0);
        let out_size = (
            ((w as f64 * scale) as u32).max(2) & !1,
            ((h as f64 * scale) as u32).max(2) & !1,
        );
        Ok(Self {
            input,
            index,
            decoder,
            tb,
            start,
            fps,
            still,
            scaler: None,
            out_size,
            last: None,
            eof: false,
        })
    }

    fn seek(&mut self, src_t: f64) {
        let ts = ((src_t + self.start) * AV_TIME_BASE) as i64;
        let _ = self.input.seek(ts, ..ts);
        self.decoder.flush();
        self.last = None;
        self.eof = false;
    }

    /// Decodes the next frame. Returns its source time in seconds.
    fn decode_next(&mut self) -> Option<f64> {
        let mut frame = ffmpeg::frame::Video::empty();
        loop {
            if self.decoder.receive_frame(&mut frame).is_ok() {
                let pts = frame.timestamp().or(frame.pts()).unwrap_or(0);
                let t = pts as f64 * self.tb - self.start;
                self.last = Some((t, frame));
                return Some(t);
            }
            if self.eof {
                return None;
            }
            let mut got_packet = false;
            for (stream, packet) in self.input.packets() {
                if stream.index() == self.index {
                    let _ = self.decoder.send_packet(&packet);
                    got_packet = true;
                    break;
                }
            }
            if !got_packet {
                self.eof = true;
                let _ = self.decoder.send_eof();
            }
        }
    }

    /// Positions the reader on the frame showing at `src_t`. Returns false if
    /// there is no frame at all.
    pub fn goto(&mut self, src_t: f64) -> bool {
        if self.still {
            return self.last.is_some() || self.decode_next().is_some();
        }
        let half = 0.5 / self.fps;
        if let Some((t, _)) = &self.last {
            let t = *t;
            if src_t + half >= t && src_t < t + half {
                return true; // already showing it
            }
            // Backwards, or far ahead: decoding forward would be slower than seeking.
            if src_t < t || src_t > t + 3.0 {
                self.seek(src_t);
            }
        } else {
            self.seek(src_t);
        }
        loop {
            match self.decode_next() {
                Some(t) if t + half >= src_t => return true,
                Some(_) => continue,
                None => return self.last.is_some(),
            }
        }
    }

    /// Like `goto`, but for scrubbing: instead of always decoding all the way
    /// from the previous keyframe (slow with OBS's long keyframe gaps), it
    /// stops after a short time budget and shows the closest frame so far.
    pub fn goto_fast(&mut self, src_t: f64, budget: std::time::Duration) -> bool {
        if self.still {
            return self.goto(src_t);
        }
        let half = 0.5 / self.fps;
        match self.current_time() {
            Some(t) if src_t + half >= t && src_t < t + half => return true,
            // Slightly ahead: keep decoding forward from here.
            Some(t) if src_t > t && src_t <= t + 3.0 => {}
            _ => self.seek(src_t),
        }
        let started = std::time::Instant::now();
        loop {
            match self.decode_next() {
                Some(t) if t + half >= src_t => return true,
                Some(_) if started.elapsed() >= budget => return true,
                Some(_) => continue,
                None => return self.last.is_some(),
            }
        }
    }

    /// Like `goto_fast`, but for playing a sped-up clip: each step is far ahead
    /// of the last, and the picture must never jump back. It seeks only when
    /// that skips frames, i.e. when a keyframe lies between here and `src_t`.
    pub fn goto_ahead(&mut self, src_t: f64, budget: std::time::Duration) -> bool {
        let Some(t) = self.current_time() else {
            return self.goto_fast(src_t, budget);
        };
        if self.still || src_t < t {
            return self.goto_fast(src_t, budget);
        }
        let half = 0.5 / self.fps;
        if src_t < t + half {
            return true;
        }
        // Files without an index, or with one that ends too early to say: a
        // long jump seeks anyway.
        let skips = self.keyframe_before(src_t).is_some_and(|k| k > t + half);
        if skips || src_t > t + 30.0 {
            self.seek(src_t);
        }
        let started = std::time::Instant::now();
        loop {
            match self.decode_next() {
                Some(now) if now + half >= src_t => return true,
                Some(now) if now >= t && started.elapsed() >= budget => return true,
                Some(_) => continue,
                None => return self.last.is_some(),
            }
        }
    }

    /// Source time of the last indexed keyframe at or before `src_t`.
    fn keyframe_before(&self, src_t: f64) -> Option<f64> {
        let stream = self.input.stream(self.index)?;
        let ts = ((src_t + self.start) / self.tb) as i64;
        // SAFETY: the stream belongs to `input`, which outlives these calls;
        // the entry is null-checked and read before anything can change it.
        unsafe {
            let st = stream.as_ptr() as *mut ffmpeg::ffi::AVStream;
            let i =
                ffmpeg::ffi::av_index_search_timestamp(st, ts, ffmpeg::ffi::AVSEEK_FLAG_BACKWARD);
            if i < 0 {
                return None;
            }
            let entry = ffmpeg::ffi::avformat_index_get_entry(st, i);
            (!entry.is_null()).then(|| (*entry).timestamp as f64 * self.tb - self.start)
        }
    }

    /// A quick frame near `src_t` (the first one after the nearest keyframe),
    /// good enough for thumbnails and much cheaper than an exact seek.
    pub fn snapshot(&mut self, src_t: f64) -> Option<RgbaFrame> {
        if !self.still || self.last.is_none() {
            self.seek(src_t);
            self.decode_next()?;
        }
        self.rgba()
    }

    pub fn current_time(&self) -> Option<f64> {
        self.last.as_ref().map(|(t, _)| *t)
    }

    /// Converts the current frame to RGBA at the reader's preview size.
    pub fn rgba(&mut self) -> Option<RgbaFrame> {
        let (w, h) = self.out_size;
        self.rgba_sized(w, h)
    }

    /// Converts the current frame to RGBA at `w`×`h`.
    pub fn rgba_sized(&mut self, w: u32, h: u32) -> Option<RgbaFrame> {
        let (_, frame) = self.last.as_ref()?;
        let key = (
            frame.width(),
            frame.height(),
            frame.format(),
            w.max(2),
            h.max(2),
        );
        if !matches!(&self.scaler, Some((k, _)) if *k == key) {
            let ctx = scaling::Context::get(
                key.2,
                key.0,
                key.1,
                Pixel::RGBA,
                key.3,
                key.4,
                scaling::Flags::BILINEAR,
            )
            .ok()?;
            self.scaler = Some((key, ctx));
        }
        let (_, scaler) = self.scaler.as_mut()?;
        let mut out = ffmpeg::frame::Video::empty();
        scaler.run(frame, &mut out).ok()?;
        let (w, h) = (out.width() as usize, out.height() as usize);
        let stride = out.stride(0);
        let data = out.data(0);
        let mut pixels = Vec::with_capacity(w * h * 4);
        for row in 0..h {
            pixels.extend_from_slice(&data[row * stride..row * stride + w * 4]);
        }
        Some(RgbaFrame {
            width: w,
            height: h,
            pixels,
        })
    }
}

/// Audio decoded to interleaved stereo f32 at a fixed output rate.
pub struct AudioReader {
    input: ffmpeg::format::context::Input,
    index: usize,
    decoder: ffmpeg::decoder::Audio,
    tb: f64,
    start: f64,
    rate: u32,
    resampler: Option<resampling::Context>,
    eof: bool,
}

impl AudioReader {
    pub fn open(path: &Path, rate: u32) -> Result<Self, String> {
        let (input, index, tb, start) = open_stream(path, ffmpeg::media::Type::Audio)?;
        let decoder = decoder_for(&input, index)?
            .decoder()
            .audio()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            input,
            index,
            decoder,
            tb,
            start,
            rate,
            resampler: None,
            eof: false,
        })
    }

    pub fn seek(&mut self, src_t: f64) {
        let ts = ((src_t + self.start) * AV_TIME_BASE) as i64;
        let _ = self.input.seek(ts, ..ts);
        self.decoder.flush();
        self.resampler = None;
        self.eof = false;
    }

    /// Next decoded chunk: (source time of its first sample, stereo samples).
    pub fn next_chunk(&mut self) -> Option<(f64, Vec<f32>)> {
        let mut frame = ffmpeg::frame::Audio::empty();
        loop {
            if self.decoder.receive_frame(&mut frame).is_ok() {
                let pts = frame.timestamp().or(frame.pts()).unwrap_or(0);
                let t = pts as f64 * self.tb - self.start;
                if frame.channel_layout().is_empty() {
                    frame.set_channel_layout(ChannelLayout::default(frame.channels() as i32));
                }
                if self.resampler.is_none() {
                    self.resampler = frame
                        .resampler(
                            Sample::F32(SampleType::Packed),
                            ChannelLayout::STEREO,
                            self.rate,
                        )
                        .ok();
                }
                let resampler = self.resampler.as_mut()?;
                let mut out = ffmpeg::frame::Audio::empty();
                if resampler.run(&frame, &mut out).is_err() {
                    continue;
                }
                let n = out.samples() * 2;
                let bytes = &out.data(0)[..n * 4];
                let samples = bytes
                    .chunks_exact(4)
                    .map(|b| f32::from_ne_bytes([b[0], b[1], b[2], b[3]]))
                    .collect();
                return Some((t, samples));
            }
            if self.eof {
                return None;
            }
            let mut got_packet = false;
            for (stream, packet) in self.input.packets() {
                if stream.index() == self.index {
                    let _ = self.decoder.send_packet(&packet);
                    got_packet = true;
                    break;
                }
            }
            if !got_packet {
                self.eof = true;
                let _ = self.decoder.send_eof();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Playback speed check: set CUTLINE_BENCH to a video file and run with
    /// `cargo test --release bench -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn bench_playback() {
        let Ok(path) = std::env::var("CUTLINE_BENCH") else {
            return;
        };
        ffmpeg::init().unwrap();
        let mut r = VideoReader::open(Path::new(&path), (1280, 720), false).unwrap();
        let fps = r.fps;
        let frames = (fps * 8.0) as usize;
        let start = std::time::Instant::now();
        for i in 0..frames {
            assert!(r.goto(i as f64 / fps));
            r.rgba().unwrap();
        }
        let el = start.elapsed().as_secs_f64();
        eprintln!(
            "{frames} frames in {el:.2}s = {:.0} fps (needs {fps:.0})",
            frames as f64 / el
        );

        let start = std::time::Instant::now();
        for t in [7.0, 1.5, 5.25, 0.2, 9.0] {
            assert!(r.goto(t));
            let got = r.current_time().unwrap();
            assert!((got - t).abs() <= 1.0 / fps + 1e-6, "asked {t} got {got}");
        }
        eprintln!(
            "5 random seeks: {:.0} ms each",
            start.elapsed().as_secs_f64() * 200.0
        );

        let mut a = AudioReader::open(Path::new(&path), 48000).unwrap();
        a.seek(2.0);
        let (t0, s) = a.next_chunk().unwrap();
        assert!(t0 <= 2.0 + 0.05 && !s.is_empty(), "audio t0 {t0}");
    }

    /// Plays a file at high speeds in real time, like the preview does, and
    /// reports how often the picture changes and how far it lags. Set
    /// CUTLINE_BENCH and run `cargo test --release bench_fast -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn bench_fast_playback() {
        let Ok(path) = std::env::var("CUTLINE_BENCH") else {
            return;
        };
        ffmpeg::init().unwrap();
        for speed in [8.0, 16.0, 32.0, 100.0] {
            let mut r = VideoReader::open(Path::new(&path), (1280, 720), false).unwrap();
            let (mut shown, mut worst, mut last) = (0, 0.0f64, -1.0);
            let start = std::time::Instant::now();
            loop {
                let el = start.elapsed().as_secs_f64();
                if el >= 3.0 {
                    break;
                }
                let want = el * speed;
                assert!(r.goto_ahead(want, std::time::Duration::from_millis(40)));
                let got = r.current_time().unwrap();
                assert!(got >= last, "went back from {last} to {got}");
                if got > last {
                    r.rgba().unwrap();
                    shown += 1;
                    last = got;
                }
                worst = worst.max((want - got) / speed);
                std::thread::sleep(std::time::Duration::from_millis(4));
            }
            eprintln!(
                "{speed}x: {:.0} pictures/s, at most {:.2} s behind",
                shown as f64 / 3.0,
                worst
            );
        }
    }

    /// Timings for the steps that make a long recording feel slow. Set
    /// CUTLINE_LONG to a big file and run with
    /// `cargo test --release bench_long -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn bench_long() {
        let Ok(path) = std::env::var("CUTLINE_LONG") else {
            return;
        };
        let path = Path::new(&path);
        ffmpeg::init().unwrap();
        let time = |name: &str, f: &mut dyn FnMut()| {
            let s = std::time::Instant::now();
            f();
            eprintln!("{name}: {:.0} ms", s.elapsed().as_secs_f64() * 1000.0);
        };
        let mut media = None;
        time("probe", &mut || {
            media = Some(crate::probe::probe(path).unwrap())
        });
        let media = media.unwrap();
        let mut r = None;
        time("open video", &mut || {
            r = Some(VideoReader::open(path, (1280, 720), false).unwrap())
        });
        let mut r = r.unwrap();
        time("first frame", &mut || {
            r.goto(0.0);
            r.rgba().unwrap();
        });
        for t in [3600.0, 120.0, 7000.0, 3601.5] {
            time(&format!("seek to {t}"), &mut || {
                r.goto(t);
                r.rgba().unwrap();
            });
        }
        time("scrub 20 steps of 0.5 s", &mut || {
            for i in 0..20 {
                r.goto(1800.0 + i as f64 * 0.5);
                r.rgba().unwrap();
            }
        });
        let fps = r.fps;
        time("play 4 s", &mut || {
            for i in 0..(fps * 4.0) as usize {
                r.goto(500.0 + i as f64 / fps);
                r.rgba().unwrap();
            }
        });
        time("filmstrip", &mut || {
            crate::thumbs::bench_strip(&media);
        });
        time("waveform", &mut || {
            let p = crate::thumbs::make_peaks(path, media.duration_s);
            eprintln!("  {} peaks", p.len());
        });
    }
}

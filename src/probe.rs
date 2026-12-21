//! Reads basic facts about a media file with FFmpeg.

use std::path::{Path, PathBuf};

use ffmpeg_next as ffmpeg;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct MediaInfo {
    pub path: PathBuf,
    pub container: String,
    pub duration_s: f64,
    pub bitrate_kbps: Option<u64>,
    pub video: Option<VideoInfo>,
    pub audio: Option<AudioInfo>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VideoInfo {
    pub codec: String,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub variable_frame_rate: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AudioInfo {
    pub codec: String,
    pub sample_rate: u32,
    pub channels: u16,
}

impl MediaInfo {
    /// A still image (PNG, JPG, WebP…) rather than a video or audio file.
    pub fn is_image(&self) -> bool {
        self.audio.is_none() && (self.container == "image2" || self.container.ends_with("_pipe"))
    }

    /// Short format label for the UI, e.g. "MP4".
    pub fn format_label(&self) -> String {
        self.path
            .extension()
            .map(|e| e.to_string_lossy().to_uppercase())
            .unwrap_or_else(|| {
                self.container
                    .split(',')
                    .next()
                    .unwrap_or("")
                    .to_uppercase()
            })
    }

    pub fn file_name(&self) -> String {
        self.path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    }
}

pub fn probe(path: &Path) -> Result<MediaInfo, String> {
    let ctx = ffmpeg::format::input(path).map_err(|e| format!("cannot open: {e}"))?;

    let duration_s = if ctx.duration() > 0 {
        ctx.duration() as f64 / f64::from(ffmpeg::ffi::AV_TIME_BASE)
    } else {
        0.0
    };
    let bitrate_kbps = (ctx.bit_rate() > 0).then(|| ctx.bit_rate() as u64 / 1000);

    let video = ctx
        .streams()
        .best(ffmpeg::media::Type::Video)
        .and_then(|s| {
            let params = ffmpeg::codec::context::Context::from_parameters(s.parameters()).ok()?;
            let dec = params.decoder().video().ok()?;
            let avg = rational(s.avg_frame_rate());
            let real = rational(s.rate());
            Some(VideoInfo {
                codec: codec_name(dec.id()),
                width: dec.width(),
                height: dec.height(),
                fps: if avg > 0.0 { avg } else { real },
                variable_frame_rate: avg > 0.0 && real > 0.0 && (avg - real).abs() > 0.01,
            })
        });

    let audio = ctx
        .streams()
        .best(ffmpeg::media::Type::Audio)
        .and_then(|s| {
            let params = ffmpeg::codec::context::Context::from_parameters(s.parameters()).ok()?;
            let dec = params.decoder().audio().ok()?;
            Some(AudioInfo {
                codec: codec_name(dec.id()),
                sample_rate: dec.rate(),
                channels: dec.channels(),
            })
        });

    if video.is_none() && audio.is_none() {
        return Err("no video or audio stream found".into());
    }

    Ok(MediaInfo {
        path: path.to_path_buf(),
        container: ctx.format().name().to_string(),
        duration_s,
        bitrate_kbps,
        video,
        audio,
    })
}

fn rational(r: ffmpeg::Rational) -> f64 {
    if r.denominator() == 0 {
        0.0
    } else {
        f64::from(r.numerator()) / f64::from(r.denominator())
    }
}

fn codec_name(id: ffmpeg::codec::Id) -> String {
    format!("{id:?}").to_lowercase()
}

pub fn format_duration(seconds: f64) -> String {
    let total = seconds.max(0.0);
    let h = (total / 3600.0) as u64;
    let m = ((total % 3600.0) / 60.0) as u64;
    let s = total % 60.0;
    if h > 0 {
        format!("{h}:{m:02}:{s:05.2}")
    } else {
        format!("{m}:{s:05.2}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_durations() {
        assert_eq!(format_duration(5.5), "0:05.50");
        assert_eq!(format_duration(125.0), "2:05.00");
        assert_eq!(format_duration(3725.25), "1:02:05.25");
    }

    #[test]
    fn probes_generated_clip() {
        let path = std::env::temp_dir().join(format!("cutline-probe-{}.mp4", std::process::id()));
        let made = std::process::Command::new("ffmpeg")
            .args([
                "-y",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=320x240:rate=25",
            ])
            .args([
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=48000",
                "-t",
                "2",
            ])
            .args(["-c:v", "mpeg4", "-c:a", "aac", "-ac", "2"])
            .arg(&path)
            .status();
        if !made.map(|s| s.success()).unwrap_or(false) {
            eprintln!("ffmpeg CLI not available, skipping");
            return;
        }
        ffmpeg::init().unwrap();
        let info = probe(&path).unwrap();
        std::fs::remove_file(&path).ok();
        let v = info.video.unwrap();
        assert_eq!((v.width, v.height), (320, 240));
        assert!((v.fps - 25.0).abs() < 0.01);
        assert!(!v.variable_frame_rate);
        let a = info.audio.unwrap();
        assert_eq!((a.sample_rate, a.channels), (48000, 2));
        assert!(
            (info.duration_s - 2.0).abs() < 0.1,
            "duration {}",
            info.duration_s
        );
    }

    #[test]
    fn rejects_non_media() {
        let path = std::env::temp_dir().join(format!("cutline-bad-{}.mp4", std::process::id()));
        std::fs::write(&path, b"not a video").unwrap();
        ffmpeg::init().unwrap();
        assert!(probe(&path).is_err());
        std::fs::remove_file(&path).ok();
    }
}

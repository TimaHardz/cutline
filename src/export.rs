//! MP4 export through the bundled FFmpeg CLI, plus the file size formula.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

use crate::model::Track;

/// MP4 container overhead, measured at about 0.5–1%.
pub const MP4_OVERHEAD: f64 = 0.008;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoder {
    /// libx264 on the CPU: best quality per bit, supports 2-pass.
    X264,
    /// AMD AMF H.264 on the GPU: much faster.
    AmfH264,
    /// AMD AMF HEVC on the GPU: smaller files at the same quality.
    AmfHevc,
}

impl Encoder {
    pub const ALL: [Encoder; 3] = [Encoder::X264, Encoder::AmfH264, Encoder::AmfHevc];

    pub fn label(self) -> &'static str {
        match self {
            Encoder::X264 => "H.264 (CPU, best quality)",
            Encoder::AmfH264 => "H.264 (AMD GPU, fastest)",
            Encoder::AmfHevc => "H.265/HEVC (AMD GPU)",
        }
    }

    fn ffmpeg_name(self) -> &'static str {
        match self {
            Encoder::X264 => "libx264",
            Encoder::AmfH264 => "h264_amf",
            Encoder::AmfHevc => "hevc_amf",
        }
    }

    pub fn supports_two_pass(self) -> bool {
        self == Encoder::X264
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SizeMode {
    Bitrate { video_kbps: u32 },
    TargetMb(f64),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    /// Output height; width follows the canvas aspect.
    pub height: u32,
    pub fps: f64,
    pub encoder: Encoder,
    pub size: SizeMode,
    pub two_pass: bool,
    pub audio_kbps: u32,
}

/// Output size for a canvas scaled to `height`, both rounded to even numbers.
pub fn output_size(canvas: (u32, u32), height: u32) -> (u32, u32) {
    let h = height.max(2) & !1;
    let w = (canvas.0 as f64 * h as f64 / canvas.1.max(1) as f64).round() as u32;
    (((w + 1) & !1).max(2), h)
}

/// Suggested video bitrate (kbps) for a resolution and frame rate: 8 Mbps at 1080p30.
pub fn suggested_kbps(size: (u32, u32), fps: f64) -> u32 {
    let pixels = size.0 as f64 * size.1 as f64;
    let base = 8000.0 * pixels / (1920.0 * 1080.0);
    let fps_factor = if fps > 30.5 { 1.5 } else { 1.0 };
    ((base * fps_factor / 500.0).round() * 500.0).clamp(500.0, 100_000.0) as u32
}

/// Predicted file size in bytes.
pub fn estimate_bytes(video_kbps: f64, audio_kbps: f64, duration_s: f64) -> f64 {
    (video_kbps + audio_kbps) * 1000.0 * duration_s / 8.0 * (1.0 + MP4_OVERHEAD)
}

/// Video bitrate that makes the file `target_mb` (10^6 bytes) long, or None if
/// audio alone would not fit.
pub fn kbps_for_target(target_mb: f64, audio_kbps: f64, duration_s: f64) -> Option<f64> {
    if duration_s <= 0.0 {
        return None;
    }
    let total_kbps = target_mb * 1e6 * 8.0 / 1000.0 / duration_s / (1.0 + MP4_OVERHEAD);
    let video = total_kbps - audio_kbps;
    (video >= 50.0).then_some(video)
}

impl Settings {
    pub fn video_kbps(&self, duration_s: f64) -> Option<f64> {
        match self.size {
            SizeMode::Bitrate { video_kbps } => Some(video_kbps as f64),
            SizeMode::TargetMb(mb) => kbps_for_target(mb, self.audio_kbps as f64, duration_s),
        }
    }
}

#[derive(Debug)]
pub enum Progress {
    /// 0.0..=1.0 of the whole job (both passes).
    Running {
        fraction: f64,
        pass: u8,
    },
    Done {
        path: PathBuf,
        bytes: u64,
    },
    Failed(String),
    Cancelled,
}

/// Path of the bundled ffmpeg.exe, falling back to `ffmpeg` on PATH.
pub fn ffmpeg_path() -> PathBuf {
    let name = if cfg!(windows) {
        "ffmpeg.exe"
    } else {
        "ffmpeg"
    };
    std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(|d| d.join(name)))
        .filter(|p| p.exists())
        .unwrap_or_else(|| PathBuf::from("ffmpeg"))
}

fn command(program: &Path) -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Encoders this FFmpeg build has that can actually run on this machine.
pub fn available_encoders() -> Vec<Encoder> {
    Encoder::ALL
        .into_iter()
        .filter(|e| {
            if *e == Encoder::X264 {
                return true;
            }
            // A tiny test encode: the encoder exists AND the GPU/driver accepts it.
            command(&ffmpeg_path())
                .args(["-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i"])
                .args(["color=black:size=256x144:rate=30", "-frames:v", "3", "-c:v"])
                .arg(e.ffmpeg_name())
                .args(["-f", "null", "-"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
        })
        .collect()
}

/// Builds the FFmpeg arguments for one pass. `pass` is 0 for single-pass.
fn build_args(
    track: &Track,
    canvas: (u32, u32),
    s: &Settings,
    video_kbps: u32,
    output: &Path,
    pass: u8,
    passlog: &Path,
) -> Vec<String> {
    let (w, h) = output_size(canvas, s.height);
    let fps = format!("{:.3}", s.fps);
    let mut args: Vec<String> = [
        "-hide_banner",
        "-nostdin",
        "-y",
        "-loglevel",
        "error",
        "-progress",
        "pipe:1",
        "-nostats",
    ]
    .map(String::from)
    .to_vec();

    for clip in &track.clips {
        let dur = format!("{:.6}", clip.duration());
        if clip.media.is_image() {
            args.extend(["-loop", "1", "-framerate", &fps, "-t", &dur].map(String::from));
        } else {
            // Input seeking: jumps straight to the cut instead of decoding from 0.
            args.extend([
                "-ss".into(),
                format!("{:.6}", clip.src_in),
                "-t".into(),
                dur.clone(),
            ]);
        }
        args.extend(["-i".into(), clip.path().to_string_lossy().into_owned()]);
    }

    let mut graph = String::new();
    let mut concat_inputs = String::new();
    for (i, clip) in track.clips.iter().enumerate() {
        // Fit inside the canvas, centred on black, at a constant frame rate.
        graph += &format!(
            "[{i}:v:0]scale={w}:{h}:force_original_aspect_ratio=decrease:flags=bicubic,\
             pad={w}:{h}:(ow-iw)/2:(oh-ih)/2:color=black,setsar=1,fps={fps},format=yuv420p[v{i}];"
        );
        if clip.media.audio.is_some() && pass != 1 {
            graph += &format!(
                "[{i}:a:0]aresample=48000:async=1,aformat=sample_fmts=fltp:channel_layouts=stereo,\
                 apad,atrim=duration={:.6}[a{i}];",
                clip.duration()
            );
        } else if pass != 1 {
            graph += &format!(
                "anullsrc=r=48000:cl=stereo,atrim=duration={:.6}[a{i}];",
                clip.duration()
            );
        }
        concat_inputs += &if pass == 1 {
            format!("[v{i}]")
        } else {
            format!("[v{i}][a{i}]")
        };
    }
    let n = track.clips.len();
    if pass == 1 {
        graph += &format!("{concat_inputs}concat=n={n}:v=1:a=0[vout]");
    } else {
        graph += &format!("{concat_inputs}concat=n={n}:v=1:a=1[vout][aout]");
    }
    args.extend([
        "-filter_complex".into(),
        graph,
        "-map".into(),
        "[vout]".into(),
    ]);

    let k = format!("{video_kbps}k");
    let buf = format!("{}k", video_kbps * 2);
    args.extend(["-c:v".into(), s.encoder.ffmpeg_name().into()]);
    match s.encoder {
        Encoder::X264 => {
            args.extend(["-preset", "medium"].map(String::from));
            args.extend([
                "-b:v".into(),
                k.clone(),
                "-maxrate".into(),
                k,
                "-bufsize".into(),
                buf,
            ]);
            if pass > 0 {
                args.extend([
                    "-pass".into(),
                    pass.to_string(),
                    "-passlogfile".into(),
                    passlog.to_string_lossy().into_owned(),
                ]);
            }
        }
        Encoder::AmfH264 | Encoder::AmfHevc => {
            // Constant bitrate keeps the size prediction accurate.
            args.extend(["-rc", "cbr", "-quality", "balanced"].map(String::from));
            args.extend([
                "-b:v".into(),
                k.clone(),
                "-maxrate".into(),
                k,
                "-bufsize".into(),
                buf,
            ]);
        }
    }
    if s.encoder == Encoder::AmfHevc {
        args.extend(["-tag:v", "hvc1"].map(String::from)); // plays in QuickTime/iOS too
    }
    args.extend(["-pix_fmt", "yuv420p", "-r"].map(String::from));
    args.push(fps);

    if pass == 1 {
        args.extend(["-an", "-f", "null"].map(String::from));
        args.push(if cfg!(windows) {
            "NUL".into()
        } else {
            "/dev/null".into()
        });
    } else {
        args.extend(["-map", "[aout]", "-c:a", "aac", "-b:a"].map(String::from));
        args.push(format!("{}k", s.audio_kbps));
        args.extend(["-ar", "48000", "-ac", "2", "-movflags", "+faststart"].map(String::from));
        args.push(output.to_string_lossy().into_owned());
    }
    args
}

pub struct ExportJob {
    cancel: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
}

impl ExportJob {
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
        if let Some(child) = self.child.lock().unwrap().as_mut() {
            let _ = child.kill();
        }
    }
}

/// Starts an export on a background thread; progress arrives on `tx`.
pub fn start(
    track: Track,
    canvas: (u32, u32),
    settings: Settings,
    output: PathBuf,
    tx: Sender<Progress>,
    repaint: egui::Context,
) -> ExportJob {
    let cancel = Arc::new(AtomicBool::new(false));
    let child = Arc::new(Mutex::new(None));
    let job = ExportJob {
        cancel: cancel.clone(),
        child: child.clone(),
    };
    std::thread::spawn(move || {
        let result = run(
            &track, canvas, &settings, &output, &tx, &repaint, &cancel, &child,
        );
        let msg = match result {
            _ if cancel.load(Ordering::SeqCst) => {
                let _ = std::fs::remove_file(&output);
                Progress::Cancelled
            }
            Ok(()) => Progress::Done {
                bytes: std::fs::metadata(&output).map(|m| m.len()).unwrap_or(0),
                path: output,
            },
            Err(e) => Progress::Failed(e),
        };
        let _ = tx.send(msg);
        repaint.request_repaint();
    });
    job
}

#[allow(clippy::too_many_arguments)]
fn run(
    track: &Track,
    canvas: (u32, u32),
    s: &Settings,
    output: &Path,
    tx: &Sender<Progress>,
    repaint: &egui::Context,
    cancel: &AtomicBool,
    child_slot: &Mutex<Option<Child>>,
) -> Result<(), String> {
    if track.clips.is_empty() {
        return Err("The timeline is empty.".into());
    }
    let duration = track.duration();
    let video_kbps = s
        .video_kbps(duration)
        .ok_or("Target size is too small for this length. Raise it or lower the audio bitrate.")?
        .round() as u32;
    let passlog = std::env::temp_dir().join(format!("cutline-2pass-{}", std::process::id()));
    let passes: &[u8] = if s.two_pass && s.encoder.supports_two_pass() {
        &[1, 2]
    } else {
        &[0]
    };

    for (n, &pass) in passes.iter().enumerate() {
        if cancel.load(Ordering::SeqCst) {
            return Err("cancelled".into());
        }
        let args = build_args(track, canvas, s, video_kbps, output, pass, &passlog);
        let mut child = command(&ffmpeg_path())
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("Could not start FFmpeg: {e}"))?;
        let stdout = child.stdout.take().unwrap();
        let mut stderr = child.stderr.take().unwrap();
        *child_slot.lock().unwrap() = Some(child);

        let err_thread = std::thread::spawn(move || {
            let mut s = String::new();
            let _ = std::io::Read::read_to_string(&mut stderr, &mut s);
            s
        });
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Some(us) = line
                .strip_prefix("out_time_us=")
                .and_then(|v| v.parse::<f64>().ok())
            {
                let within = (us / 1e6 / duration).clamp(0.0, 1.0);
                let fraction = (n as f64 + within) / passes.len() as f64;
                let _ = tx.send(Progress::Running {
                    fraction,
                    pass: pass.max(1),
                });
                repaint.request_repaint();
            }
        }
        let status = child_slot.lock().unwrap().take().map(|mut c| c.wait());
        let stderr = err_thread.join().unwrap_or_default();
        match status {
            Some(Ok(st)) if st.success() => {}
            _ if cancel.load(Ordering::SeqCst) => return Err("cancelled".into()),
            _ => {
                let msg = stderr
                    .lines()
                    .rev()
                    .take(6)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev();
                return Err(format!(
                    "FFmpeg failed:\n{}",
                    msg.collect::<Vec<_>>().join("\n")
                ));
            }
        }
    }
    for ext in ["-0.log", "-0.log.mbtree"] {
        let _ = std::fs::remove_file(format!("{}{ext}", passlog.display()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Clip;
    use crate::probe;

    #[test]
    fn size_formula_matches_spec_example() {
        // 60 s at 8 Mbps + 192 kbps = 61.44 MB before overhead.
        let bytes = estimate_bytes(8000.0, 192.0, 60.0);
        assert!((bytes / (1.0 + MP4_OVERHEAD) - 61_440_000.0).abs() < 1.0);
    }

    #[test]
    fn target_size_round_trips() {
        let v = kbps_for_target(10.0, 128.0, 60.0).unwrap();
        let bytes = estimate_bytes(v, 128.0, 60.0);
        assert!((bytes - 10e6).abs() < 1.0);
        assert!(kbps_for_target(1.0, 128.0, 600.0).is_none());
    }

    #[test]
    fn output_sizes_are_even() {
        assert_eq!(output_size((2560, 1440), 1080), (1920, 1080));
        assert_eq!(output_size((1080, 1920), 1080), (608, 1080));
        assert_eq!(output_size((1920, 1080), 720), (1280, 720));
        assert_eq!(output_size((1920, 1080), 2160), (3840, 2160));
    }

    #[test]
    fn suggested_bitrate_is_8mbps_at_1080p30() {
        assert_eq!(suggested_kbps((1920, 1080), 30.0), 8000);
        assert_eq!(suggested_kbps((1920, 1080), 60.0), 12000);
    }

    /// Real end-to-end export with the system ffmpeg, checking the size prediction.
    #[test]
    fn exports_two_cuts_within_size_estimate() {
        let dir = std::env::temp_dir().join(format!("cutline-export-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("src.mp4");
        let made = Command::new("ffmpeg")
            .args([
                "-y",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=640x360:rate=30",
            ])
            .args([
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=48000",
                "-t",
                "12",
            ])
            .args(["-c:v", "libx264", "-preset", "ultrafast", "-c:a", "aac"])
            .arg(&src)
            .status();
        if !made.map(|s| s.success()).unwrap_or(false) {
            eprintln!("ffmpeg with libx264 not available, skipping");
            return;
        }
        ffmpeg_next::init().unwrap();
        let media = std::sync::Arc::new(probe::probe(&src).unwrap());
        let mut track = Track::default();
        let mut a = Clip::new(media.clone());
        a.src_in = 1.0;
        a.src_out = 4.0;
        let mut b = Clip::new(media);
        b.src_in = 6.0;
        b.src_out = 11.0;
        track.clips = vec![a, b];

        let settings = Settings {
            height: 360,
            fps: 30.0,
            encoder: Encoder::X264,
            size: SizeMode::Bitrate { video_kbps: 1500 },
            two_pass: true,
            audio_kbps: 128,
        };
        let out = dir.join("out.mp4");
        let (tx, rx) = std::sync::mpsc::channel();
        let cancel = AtomicBool::new(false);
        let slot = Mutex::new(None);
        run(
            &track,
            (640, 360),
            &settings,
            &out,
            &tx,
            &egui::Context::default(),
            &cancel,
            &slot,
        )
        .unwrap();
        drop(tx);
        assert!(rx.iter().any(|p| matches!(p, Progress::Running { .. })));

        let info = probe::probe(&out).unwrap();
        assert!(
            (info.duration_s - 8.0).abs() < 0.1,
            "duration {}",
            info.duration_s
        );
        let predicted = estimate_bytes(1500.0, 128.0, 8.0);
        let actual = std::fs::metadata(&out).unwrap().len() as f64;
        let err = (actual - predicted).abs() / predicted;
        eprintln!(
            "predicted {predicted:.0} actual {actual:.0} error {:.1}%",
            err * 100.0
        );
        // Very short test clips overshoot more than real footage; keep this loose.
        assert!(err < 0.10, "size off by {:.1}%", err * 100.0);
        std::fs::remove_dir_all(dir).ok();
    }
}

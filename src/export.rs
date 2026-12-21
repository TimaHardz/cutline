//! MP4 export through the bundled FFmpeg CLI, plus the file size formula.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

use crate::model::{Clip, Timeline};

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

/// Output size for a canvas at resolution `short` ("1080p" = 1080 on the
/// short side, so a 9:16 project at 1080p is 1080×1920). Both sides even.
pub fn output_size(canvas: (u32, u32), short: u32) -> (u32, u32) {
    let even = |v: f64| ((v.round() as u32 + 1) & !1).max(2);
    let (cw, ch) = (canvas.0.max(1) as f64, canvas.1.max(1) as f64);
    if cw >= ch {
        (even(cw * short as f64 / ch), even(short as f64))
    } else {
        (even(short as f64), even(ch * short as f64 / cw))
    }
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

/// What gets exported: the timeline drawn onto a canvas.
#[derive(Clone)]
pub struct Job {
    pub timeline: Timeline,
    pub canvas: (u32, u32),
    pub background: [u8; 3],
}

fn even(v: f32) -> i64 {
    ((v.round() as i64 + 1) & !1).max(2)
}

/// Builds the FFmpeg arguments for one pass. `pass` is 0 for single-pass.
///
/// Every clip is its own input (seeked with -ss, so FFmpeg jumps straight to
/// the cut). Video layers are cropped, scaled and overlaid onto a canvas at
/// their timeline position, bottom track first; audio from every audible clip
/// is delayed to its position and mixed.
fn build_args(
    job: &Job,
    s: &Settings,
    video_kbps: u32,
    output: &Path,
    pass: u8,
    passlog: &Path,
) -> Vec<String> {
    let timeline = &job.timeline;
    let duration = timeline.duration();
    let (cw, ch) = job.canvas;
    let (ow, oh) = output_size(job.canvas, s.height);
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

    // Inputs: visible video clips, then clips that only contribute audio.
    let video: Vec<&Clip> = timeline
        .video
        .iter()
        .filter(|t| !t.hidden)
        .flat_map(|t| &t.clips)
        .filter(|c| c.media.video.is_some())
        .collect();
    let audible: Vec<&Clip> = if pass == 1 {
        vec![]
    } else {
        timeline.audible_clips().collect()
    };
    let mut inputs: Vec<&Clip> = video.clone();
    for c in &audible {
        if !inputs.iter().any(|i| i.id == c.id) {
            inputs.push(c);
        }
    }
    for clip in &inputs {
        let dur = format!("{:.6}", clip.duration());
        if clip.media.is_image() {
            args.extend(["-loop", "1", "-framerate", &fps, "-t", &dur].map(String::from));
        } else {
            args.extend([
                "-ss".into(),
                format!("{:.6}", clip.src_in),
                "-t".into(),
                dur,
            ]);
        }
        args.extend(["-i".into(), clip.path().to_string_lossy().into_owned()]);
    }
    let input_of = |c: &Clip| inputs.iter().position(|i| i.id == c.id).unwrap();

    let [r, g, b] = job.background;
    let mut graph = format!("color=c=0x{r:02x}{g:02x}{b:02x}:s={cw}x{ch}:r={fps}:d={duration:.6},format=yuv420p[base0];");
    for (k, clip) in video.iter().enumerate() {
        let v = clip.media.video.as_ref().unwrap();
        let i = input_of(clip);
        let tr = &clip.transform;
        let p = tr.placement((v.width, v.height), job.canvas);
        let [l, t, rr, bb] = tr.crop;
        let (vw, vh) = (even(p.visible[2]), even(p.visible[3]));
        let mut f = format!("[{i}:v:0]");
        if tr.flip_h {
            f += "hflip,";
        }
        if tr.flip_v {
            f += "vflip,";
        }
        if tr.crop != [0.0; 4] {
            // After flipping, the crop sides swap too.
            let (cl, ct) = (
                if tr.flip_h { rr } else { l },
                if tr.flip_v { bb } else { t },
            );
            f += &format!(
                "crop=w=iw*{:.6}:h=ih*{:.6}:x=iw*{cl:.6}:y=ih*{ct:.6},",
                (1.0 - l - rr).max(0.01),
                (1.0 - t - bb).max(0.01)
            );
        }
        f += &format!("scale={vw}:{vh}:flags=bicubic,setsar=1,fps={fps},format=yuva420p,");
        if tr.opacity < 0.999 {
            f += &format!("colorchannelmixer=aa={:.4},", tr.opacity.clamp(0.0, 1.0));
        }
        f += &format!("setpts=PTS-STARTPTS+{:.6}/TB[v{k}];", clip.start);
        graph += &f;
        graph += &format!(
            "[base{k}][v{k}]overlay=x={}:y={}:eof_action=pass:enable='between(t,{:.6},{:.6})'[base{}];",
            p.visible[0].round() as i64,
            p.visible[1].round() as i64,
            clip.start,
            clip.end(),
            k + 1
        );
    }
    let last = video.len();
    graph += &format!(
        "[base{last}]scale={ow}:{oh}:flags=bicubic,setsar=1,fps={fps},format=yuv420p[vout]"
    );

    if pass != 1 {
        let mut labels = String::new();
        for (j, clip) in audible.iter().enumerate() {
            let i = input_of(clip);
            let delay = (clip.start * 1000.0).round() as i64;
            let mut f = format!(
                "[{i}:a:0]aresample=48000:async=1,aformat=sample_fmts=fltp:channel_layouts=stereo,apad,atrim=duration={:.6},volume={:.4}",
                clip.duration(),
                clip.volume
            );
            if clip.fade_in > 0.0 {
                f += &format!(",afade=t=in:st=0:d={:.4}", clip.fade_in);
            }
            if clip.fade_out > 0.0 {
                f += &format!(
                    ",afade=t=out:st={:.4}:d={:.4}",
                    (clip.duration() - clip.fade_out).max(0.0),
                    clip.fade_out
                );
            }
            f += &format!(",adelay={delay}:all=1[a{j}];");
            graph += ";";
            graph += f.trim_end_matches(';');
            labels += &format!("[a{j}]");
        }
        if audible.is_empty() {
            graph += &format!(";anullsrc=r=48000:cl=stereo,atrim=duration={duration:.6}[aout]");
        } else {
            graph += &format!(
                ";{labels}amix=inputs={}:normalize=0:duration=longest,apad,atrim=duration={duration:.6}[aout]",
                audible.len()
            );
        }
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
    args.extend(["-pix_fmt", "yuv420p", "-t"].map(String::from));
    args.push(format!("{duration:.6}"));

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
    job: Job,
    settings: Settings,
    output: PathBuf,
    tx: Sender<Progress>,
    repaint: egui::Context,
) -> ExportJob {
    let cancel = Arc::new(AtomicBool::new(false));
    let child = Arc::new(Mutex::new(None));
    let handle = ExportJob {
        cancel: cancel.clone(),
        child: child.clone(),
    };
    std::thread::spawn(move || {
        let result = run(&job, &settings, &output, &tx, &repaint, &cancel, &child);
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
    handle
}

#[allow(clippy::too_many_arguments)]
fn run(
    job: &Job,
    s: &Settings,
    output: &Path,
    tx: &Sender<Progress>,
    repaint: &egui::Context,
    cancel: &AtomicBool,
    child_slot: &Mutex<Option<Child>>,
) -> Result<(), String> {
    if job.timeline.is_empty() {
        return Err("The timeline is empty.".into());
    }
    let duration = job.timeline.duration();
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
        let args = build_args(job, s, video_kbps, output, pass, &passlog);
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
        assert_eq!(output_size((1080, 1920), 1080), (1080, 1920));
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
        // Two cuts on the main track, plus a half-size overlay of the same file
        // in the top-right corner for 2 s, to exercise layering and mixing.
        let mut timeline = Timeline::default();
        timeline.append(media.clone());
        timeline.append(media.clone());
        timeline.video[0].clips[0].src_in = 1.0;
        timeline.video[0].clips[0].src_out = 4.0;
        timeline.video[0].clips[1].src_in = 6.0;
        timeline.video[0].clips[1].src_out = 11.0;
        timeline.normalize();
        let id = timeline.insert(media, crate::model::TrackKind::Video, 1, 2.0);
        let r = timeline.find(id).unwrap();
        let pip = timeline.get_mut(r).unwrap();
        pip.src_out = 2.0;
        pip.transform.scale = 0.5;
        pip.transform.x = 0.25;
        pip.transform.y = -0.25;
        pip.transform.crop = [0.1, 0.0, 0.0, 0.0];
        pip.volume = 0.5;
        pip.fade_in = 0.5;
        let job = Job {
            timeline,
            canvas: (640, 360),
            background: [0, 0, 0],
        };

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
            &job,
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

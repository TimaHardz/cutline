//! Export through the bundled FFmpeg CLI (MP4 or GIF), the file size formula
//! and sample-based size estimates.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

#[cfg(test)]
use crate::model::ClipRef;
use crate::model::{Clip, Timeline};

/// MP4 container overhead, measured at about 0.5–1%.
pub const MP4_OVERHEAD: f64 = 0.008;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Format {
    Mp4,
    Gif,
}

impl Format {
    pub fn extension(self) -> &'static str {
        match self {
            Format::Mp4 => "mp4",
            Format::Gif => "gif",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Encoder {
    /// libx264 on the CPU: best quality per bit, supports 2-pass.
    X264,
    /// libx265 on the CPU: smaller files, slow.
    X265,
    /// AMD AMF H.264 on the GPU: much faster.
    AmfH264,
    /// AMD AMF HEVC on the GPU: smaller files at the same quality.
    AmfHevc,
}

impl Encoder {
    pub const ALL: [Encoder; 4] = [
        Encoder::X264,
        Encoder::X265,
        Encoder::AmfH264,
        Encoder::AmfHevc,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Encoder::X264 => "H.264 · CPU (most compatible)",
            Encoder::X265 => "H.265 · CPU (smallest, slow)",
            Encoder::AmfH264 => "H.264 · AMD GPU (fastest)",
            Encoder::AmfHevc => "H.265 · AMD GPU (fast, small)",
        }
    }

    fn ffmpeg_name(self) -> &'static str {
        match self {
            Encoder::X264 => "libx264",
            Encoder::X265 => "libx265",
            Encoder::AmfH264 => "h264_amf",
            Encoder::AmfHevc => "hevc_amf",
        }
    }

    pub fn is_hevc(self) -> bool {
        matches!(self, Encoder::X265 | Encoder::AmfHevc)
    }

    pub fn supports_two_pass(self) -> bool {
        matches!(self, Encoder::X264 | Encoder::X265)
    }
}

/// Encoder effort: faster encodes or better quality per megabyte.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Speed {
    Fast,
    Balanced,
    Best,
}

impl Speed {
    pub const ALL: [Speed; 3] = [Speed::Fast, Speed::Balanced, Speed::Best];

    pub fn label(self) -> &'static str {
        match self {
            Speed::Fast => "Fast",
            Speed::Balanced => "Balanced",
            Speed::Best => "Best",
        }
    }

    fn x26x_preset(self) -> &'static str {
        match self {
            Speed::Fast => "veryfast",
            Speed::Balanced => "medium",
            Speed::Best => "slow",
        }
    }

    fn amf_quality(self) -> &'static str {
        match self {
            Speed::Fast => "speed",
            Speed::Balanced => "balanced",
            Speed::Best => "quality",
        }
    }
}

/// Constant-quality levels (file size follows the content).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Quality {
    High,
    Good,
    Small,
}

impl Quality {
    pub const ALL: [Quality; 3] = [Quality::High, Quality::Good, Quality::Small];

    pub fn label(self) -> &'static str {
        match self {
            Quality::High => "High (looks like the source)",
            Quality::Good => "Good",
            Quality::Small => "Small file",
        }
    }

    /// CRF for x264/x265, QP for AMF.
    fn level(self, encoder: Encoder) -> u8 {
        let base = match self {
            Quality::High => 18,
            Quality::Good => 23,
            Quality::Small => 28,
        };
        match encoder {
            Encoder::X265 => base + 3, // x265's scale sits a few steps lower
            Encoder::X264 => base,
            Encoder::AmfH264 | Encoder::AmfHevc => base + 2,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SizeMode {
    Bitrate { video_kbps: u32 },
    TargetMb(f64),
    Quality(Quality),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub format: Format,
    /// Output resolution, on the short side.
    pub height: u32,
    pub fps: f64,
    pub encoder: Encoder,
    pub speed: Speed,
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
    /// Video bitrate for bitrate and target-size modes; None for constant
    /// quality and GIF, and when a target is too small for the length.
    pub fn video_kbps(&self, duration_s: f64) -> Option<f64> {
        if self.format == Format::Gif {
            return None;
        }
        match self.size {
            SizeMode::Bitrate { video_kbps } => Some(video_kbps as f64),
            SizeMode::TargetMb(mb) => kbps_for_target(mb, self.audio_kbps as f64, duration_s),
            SizeMode::Quality(_) => None,
        }
    }

    /// True when the size follows from the bitrate; otherwise it has to be
    /// estimated by encoding samples.
    pub fn size_is_predictable(&self) -> bool {
        self.format == Format::Mp4 && !matches!(self.size, SizeMode::Quality(_))
    }

    fn passes(&self) -> &'static [u8] {
        if self.size_is_predictable() && self.two_pass && self.encoder.supports_two_pass() {
            &[1, 2]
        } else {
            &[0]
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

/// FFmpeg processes running right now (exports, estimates, proxies), so
/// they can be stopped when Cutline closes instead of running on alone.
static RUNNING: Mutex<Vec<u32>> = Mutex::new(Vec::new());
static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);

pub(crate) fn track(pid: u32) {
    RUNNING.lock().unwrap_or_else(|e| e.into_inner()).push(pid);
}

pub(crate) fn untrack(pid: u32) {
    RUNNING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|p| *p != pid);
}

pub(crate) fn shutting_down() -> bool {
    SHUTTING_DOWN.load(Ordering::SeqCst)
}

/// Stops every FFmpeg process Cutline started. Called when the app closes.
pub fn kill_all() {
    SHUTTING_DOWN.store(true, Ordering::SeqCst);
    let pids = std::mem::take(&mut *RUNNING.lock().unwrap_or_else(|e| e.into_inner()));
    for pid in pids {
        let pid = pid.to_string();
        #[cfg(windows)]
        let _ = command(Path::new("taskkill"))
            .args(["/F", "/T", "/PID", &pid])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        #[cfg(not(windows))]
        let _ = Command::new("kill")
            .args(["-9", &pid])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

pub(crate) fn command(program: &Path) -> Command {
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

/// Where a text clip's rendered layer goes for the export.
fn text_png(clip: &Clip, canvas: (u32, u32)) -> PathBuf {
    let key = clip
        .text
        .as_ref()
        .map_or(0, |t| crate::text::style_key(t, canvas));
    std::env::temp_dir().join(format!("cutline-text-{key:016x}.png"))
}

/// Draws every text clip to a PNG the size of the canvas.
fn write_texts(job: &Job) -> Result<(), String> {
    for c in job.timeline.all_clips() {
        if let Some(style) = &c.text {
            let path = text_png(c, job.canvas);
            if !path.exists() {
                let img = crate::text::render(style, job.canvas);
                crate::text::write_png(&img, &path)
                    .map_err(|e| format!("Couldn't draw a text clip: {e}"))?;
            }
        }
    }
    Ok(())
}

fn even(v: f32) -> i64 {
    ((v.round() as i64 + 1) & !1).max(2)
}

/// `atempo` filters for a speed change (each one handles 0.5–2×), keeping pitch.
fn atempo(speed: f64) -> String {
    let mut s = speed;
    let mut out = String::new();
    if (s - 1.0).abs() < 1e-6 {
        return out;
    }
    while s > 2.0 {
        out += ",atempo=2";
        s /= 2.0;
    }
    while s < 0.5 {
        out += ",atempo=0.5";
        s /= 0.5;
    }
    out + &format!(",atempo={s:.6}")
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
    let audible: Vec<&Clip> = if pass == 1 || s.format == Format::Gif {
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
        // Images last as long as the clip; videos read their source range.
        let dur = if clip.media.is_image() {
            format!("{:.6}", clip.duration())
        } else {
            format!("{:.6}", clip.src_duration())
        };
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
        let path = if clip.is_text() {
            text_png(clip, job.canvas)
        } else {
            clip.path().clone()
        };
        // Stamp each input with its timeline position. The filters reset
        // timestamps anyway, but FFmpeg 7+'s scheduler paces inputs by them:
        // without this, clips that start later than t=0 could make an export
        // with sound hang for good (about one run in three with FFmpeg 9.1).
        args.extend([
            "-itsoffset".into(),
            format!("{:.6}", clip.start),
            "-i".into(),
            path.to_string_lossy().into_owned(),
        ]);
    }
    let input_of = |c: &Clip| inputs.iter().position(|i| i.id == c.id).unwrap();

    let [r, g, b] = job.background;
    // Layers are composed straight at the output size: placements scale
    // with the canvas, and it saves compositing big frames then shrinking them.
    let comp = (ow, oh);
    let mut graph = format!("color=c=0x{r:02x}{g:02x}{b:02x}:s={ow}x{oh}:r={fps}:d={duration:.6},format=yuv420p[base0];");
    for (k, clip) in video.iter().enumerate() {
        let v = clip.media.video.as_ref().unwrap();
        let i = input_of(clip);
        let tr = &clip.transform;
        let src = if clip.is_text() {
            job.canvas
        } else {
            (v.width, v.height)
        };
        let p = tr.placement(src, comp);
        let [l, t, rr, bb] = tr.crop;
        let (vw, vh) = (even(p.visible[2]), even(p.visible[3]));
        let mut f = format!("[{i}:v:0]");
        if !clip.media.is_image() && (clip.speed - 1.0).abs() > 1e-6 {
            f += &format!("setpts=(PTS-STARTPTS)/{:.6},", clip.speed);
            if clip.speed > 1.0 {
                // Drop the frames that won't be seen before scaling them.
                f += &format!("fps={fps},");
            }
        }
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
        // Opaque video layers skip the alpha plane, so overlay just copies them.
        let alpha = clip.media.is_image()
            || tr.opacity < 0.999
            || clip.picture_fade_in > 0.0
            || clip.picture_fade_out > 0.0
            || clip.xfade > 0.0;
        let pix = if alpha { "yuva420p" } else { "yuv420p" };
        f += &format!("scale={vw}:{vh}:flags=bicubic,setsar=1,fps={fps},format={pix},");
        // Colour: temperature as red/blue gains, then eq (works on yuva420p,
        // so text and PNG transparency survive).
        let c = &clip.color;
        if c.temperature.abs() > 1e-4 {
            let (gr, gb) = c.temperature_gains();
            f += &format!("colorchannelmixer=rr={gr:.4}:bb={gb:.4},format={pix},");
        }
        if c.brightness.abs() > 1e-4
            || (c.contrast - 1.0).abs() > 1e-4
            || (c.saturation - 1.0).abs() > 1e-4
        {
            f += &format!(
                "eq=brightness={:.4}:contrast={:.4}:saturation={:.4},",
                c.brightness, c.contrast, c.saturation
            );
        }
        if tr.opacity < 0.999 {
            f += &format!("colorchannelmixer=aa={:.4},", tr.opacity.clamp(0.0, 1.0));
        }
        f += &format!("setpts=PTS-STARTPTS+{:.6}/TB", clip.start);
        // Picture fades and cross-fades are alpha fades at timeline time.
        let fade_in = clip.picture_fade_in.max(clip.xfade);
        if fade_in > 0.0 {
            f += &format!(",fade=t=in:st={:.6}:d={fade_in:.6}:alpha=1", clip.start);
        }
        if clip.picture_fade_out > 0.0 {
            f += &format!(
                ",fade=t=out:st={:.6}:d={:.6}:alpha=1",
                clip.end() - clip.picture_fade_out,
                clip.picture_fade_out
            );
        }
        f += &format!("[v{k}];");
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
    if s.format == Format::Gif {
        // One palette for the whole clip, built from the frames that change.
        graph += &format!(
            "[base{last}]setsar=1,fps={fps},split[g0][g1];\
             [g0]palettegen=stats_mode=diff[pal];\
             [g1][pal]paletteuse=dither=sierra2_4a:diff_mode=rectangle[vout]"
        );
        args.extend([
            "-filter_complex".into(),
            graph,
            "-map".into(),
            "[vout]".into(),
        ]);
        args.extend([
            "-loop".into(),
            "0".into(),
            "-t".into(),
            format!("{duration:.6}"),
        ]);
        args.extend([
            "-f".into(),
            "gif".into(),
            output.to_string_lossy().into_owned(),
        ]);
        return args;
    }
    graph += &format!("[base{last}]setsar=1,fps={fps},format=yuv420p[vout]");

    if pass != 1 {
        let mut labels = String::new();
        for (j, clip) in audible.iter().enumerate() {
            let i = input_of(clip);
            let delay = (clip.start * 1000.0).round() as i64;
            let mut f = format!(
                "[{i}:a:0]asetpts=PTS-STARTPTS,aresample=48000:async=1,aformat=sample_fmts=fltp:channel_layouts=stereo{},apad,atrim=duration={:.6},volume={:.4}",
                atempo(clip.speed),
                clip.duration(),
                clip.volume
            );
            let (fade_in, fade_out) = (clip.audio_fade_in(), clip.audio_fade_out());
            if fade_in > 0.0 {
                f += &format!(",afade=t=in:st=0:d={fade_in:.4}");
            }
            if fade_out > 0.0 {
                f += &format!(
                    ",afade=t=out:st={:.4}:d={fade_out:.4}",
                    (clip.duration() - fade_out).max(0.0),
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
    let rate = |args: &mut Vec<String>| {
        args.extend([
            "-b:v".into(),
            k.clone(),
            "-maxrate".into(),
            k.clone(),
            "-bufsize".into(),
            buf.clone(),
        ]);
    };
    args.extend(["-c:v".into(), s.encoder.ffmpeg_name().into()]);
    match s.encoder {
        Encoder::X264 | Encoder::X265 => {
            args.extend(["-preset".into(), s.speed.x26x_preset().into()]);
            match s.size {
                SizeMode::Quality(q) => {
                    args.extend(["-crf".into(), q.level(s.encoder).to_string()]);
                }
                _ => rate(&mut args),
            }
            let log = passlog.to_string_lossy().into_owned();
            if s.encoder == Encoder::X265 {
                let mut params = "log-level=error".to_string();
                if pass > 0 {
                    params += &format!(
                        ":pass={pass}:stats={}",
                        log.replace('\\', "/").replace(':', "\\:")
                    );
                }
                args.extend(["-x265-params".into(), params]);
            } else if pass > 0 {
                args.extend([
                    "-pass:v".into(),
                    pass.to_string(),
                    "-passlogfile:v".into(),
                    log,
                ]);
            }
        }
        Encoder::AmfH264 | Encoder::AmfHevc => {
            args.extend(["-quality".into(), s.speed.amf_quality().into()]);
            match s.size {
                SizeMode::Quality(q) => {
                    let qp = q.level(s.encoder).to_string();
                    args.extend(["-rc".into(), "cqp".into()]);
                    for flag in ["-qp_i", "-qp_p", "-qp_b"] {
                        args.extend([flag.into(), qp.clone()]);
                    }
                }
                // Constant bitrate keeps the size prediction accurate.
                _ => {
                    args.extend(["-rc".into(), "cbr".into()]);
                    rate(&mut args);
                }
            }
        }
    }
    if s.encoder.is_hevc() {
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

/// Estimates the output size by encoding a few short samples spread over the
/// video with the real settings, and scaling their size up to the full length.
pub fn estimate_by_samples(job: &Job, s: &Settings, cancel: &AtomicBool) -> Result<f64, String> {
    const SAMPLE: f64 = 2.0;
    let duration = job.timeline.duration();
    if duration <= 0.0 {
        return Err("nothing to export".into());
    }
    let (starts, len): (Vec<f64>, f64) = if duration <= SAMPLE * 4.0 {
        (vec![0.0], duration)
    } else {
        (
            [0.15, 0.5, 0.85]
                .iter()
                .map(|f| (duration * f - SAMPLE / 2.0).clamp(0.0, duration - SAMPLE))
                .collect(),
            SAMPLE,
        )
    };
    let mut one_pass = s.clone();
    one_pass.two_pass = false;
    let (mut bytes, mut seconds) = (0.0, 0.0);
    for (i, t) in starts.into_iter().enumerate() {
        if cancel.load(Ordering::SeqCst) {
            return Err("cancelled".into());
        }
        let sample = Job {
            timeline: job.timeline.slice(t, t + len),
            ..job.clone()
        };
        let d = sample.timeline.duration();
        if d <= 0.0 {
            continue;
        }
        let out = std::env::temp_dir().join(format!(
            "cutline-sample-{}-{}-{i}.{}",
            std::process::id(),
            PASSLOG_SEQ.fetch_add(1, Ordering::Relaxed),
            s.format.extension()
        ));
        let (tx, _rx) = std::sync::mpsc::channel();
        let slot = Mutex::new(None);
        let r = run(
            &sample,
            &one_pass,
            &out,
            &tx,
            &egui::Context::default(),
            cancel,
            &slot,
        );
        let size = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
        let _ = std::fs::remove_file(&out);
        r?;
        bytes += size as f64;
        seconds += d;
    }
    if seconds <= 0.0 {
        return Err("no samples".into());
    }
    Ok(bytes / seconds * duration)
}

#[cfg(test)]
static LAST_ARGS: Mutex<String> = Mutex::new(String::new());

static PASSLOG_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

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
    write_texts(job)?;
    let duration = job.timeline.duration();
    let video_kbps = if s.size_is_predictable() {
        s.video_kbps(duration)
            .ok_or(
                "Target size is too small for this length. Raise it or lower the audio bitrate.",
            )?
            .round() as u32
    } else {
        0
    };
    let passlog = std::env::temp_dir().join(format!(
        "cutline-2pass-{}-{}",
        std::process::id(),
        PASSLOG_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let passes = s.passes();

    for (n, &pass) in passes.iter().enumerate() {
        // FFmpeg very occasionally stops making progress (seen on Windows
        // with layered graphs). A stalled pass is killed and run once more.
        let mut attempt = 0;
        loop {
            if cancel.load(Ordering::SeqCst) {
                return Err("cancelled".into());
            }
            match run_pass(
                job,
                s,
                video_kbps,
                output,
                pass,
                &passlog,
                n,
                passes.len(),
                tx,
                repaint,
                cancel,
                child_slot,
            )? {
                PassEnd::Done => break,
                PassEnd::Stalled if attempt == 0 => {
                    #[cfg(test)]
                    eprintln!("STALLED pass {pass}: {}", LAST_ARGS.lock().unwrap());
                    attempt += 1
                }
                PassEnd::Stalled => {
                    return Err(
                        "FFmpeg stopped making progress. Try again, or pick another encoder."
                            .into(),
                    )
                }
            }
        }
    }
    for ext in [
        "-0.log",
        "-0.log.mbtree",
        "",
        ".cutree",
        ".temp",
        ".cutree.temp",
    ] {
        let _ = std::fs::remove_file(format!("{}{ext}", passlog.display()));
    }
    Ok(())
}

enum PassEnd {
    Done,
    Stalled,
}

/// Seconds without output progress before a pass counts as stuck. GIFs build
/// their palette first and show no progress until then, so they're exempt.
const STALL_SECONDS: u64 = 90;

#[allow(clippy::too_many_arguments)]
fn run_pass(
    job: &Job,
    s: &Settings,
    video_kbps: u32,
    output: &Path,
    pass: u8,
    passlog: &Path,
    n: usize,
    pass_count: usize,
    tx: &Sender<Progress>,
    repaint: &egui::Context,
    cancel: &AtomicBool,
    child_slot: &Mutex<Option<Child>>,
) -> Result<PassEnd, String> {
    let duration = job.timeline.duration();
    let args = build_args(job, s, video_kbps, output, pass, passlog);
    #[cfg(test)]
    {
        *LAST_ARGS.lock().unwrap() = args.join(" ");
    }
    let mut child = command(&ffmpeg_path())
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Could not start FFmpeg: {e}"))?;
    let stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let pid = child.id();
    track(pid);
    *child_slot.lock().unwrap() = Some(child);

    let err_thread = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = std::io::Read::read_to_string(&mut stderr, &mut s);
        s
    });
    let last_move = Mutex::new(std::time::Instant::now());
    let finished = AtomicBool::new(false);
    let stalled = AtomicBool::new(false);
    std::thread::scope(|scope| {
        if s.format == Format::Mp4 {
            scope.spawn(|| {
                while !finished.load(Ordering::SeqCst) {
                    std::thread::sleep(std::time::Duration::from_millis(250));
                    if last_move.lock().unwrap().elapsed().as_secs() >= STALL_SECONDS {
                        stalled.store(true, Ordering::SeqCst);
                        if let Some(c) = child_slot.lock().unwrap().as_mut() {
                            let _ = c.kill();
                        }
                        return;
                    }
                }
            });
        }
        let mut last_us = -1.0;
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Some(us) = line
                .strip_prefix("out_time_us=")
                .and_then(|v| v.parse::<f64>().ok())
            {
                if us > last_us {
                    last_us = us;
                    *last_move.lock().unwrap() = std::time::Instant::now();
                }
                let within = (us / 1e6 / duration).clamp(0.0, 1.0);
                let fraction = (n as f64 + within) / pass_count as f64;
                let _ = tx.send(Progress::Running {
                    fraction,
                    pass: pass.max(1),
                });
                repaint.request_repaint();
            }
        }
        finished.store(true, Ordering::SeqCst);
    });
    let status = child_slot.lock().unwrap().take().map(|mut c| c.wait());
    untrack(pid);
    let stderr = err_thread.join().unwrap_or_default();
    match status {
        Some(Ok(st)) if st.success() => Ok(PassEnd::Done),
        _ if cancel.load(Ordering::SeqCst) => Err("cancelled".into()),
        _ if stalled.load(Ordering::SeqCst) => Ok(PassEnd::Stalled),
        _ => {
            let tail: Vec<&str> = stderr.lines().rev().take(6).collect();
            let tail: Vec<&str> = tail.into_iter().rev().collect();
            Err(format!("FFmpeg failed:\n{}", tail.join("\n")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe;

    /// `kill_all` stops every tracked FFmpeg, so its test must not overlap the
    /// tests that export: they share this lock, it takes it alone.
    static EXPORTS: std::sync::RwLock<()> = std::sync::RwLock::new(());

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
        let _shared = EXPORTS.read().unwrap_or_else(|e| e.into_inner());
        // If a stage hangs (seen on Windows CI), say which one instead of
        // stalling the whole run.
        static STAGE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        std::thread::spawn(|| {
            std::thread::sleep(std::time::Duration::from_secs(240));
            // Raw stderr: the test harness doesn't capture it.
            use std::io::Write;
            let msg = format!(
                "\nexport test stuck at stage {}, last ffmpeg args: {}\n",
                STAGE.load(Ordering::SeqCst),
                LAST_ARGS.lock().unwrap()
            );
            let _ = std::io::stderr().write_all(msg.as_bytes());
            std::process::exit(3);
        });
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
            format: Format::Mp4,
            height: 360,
            fps: 30.0,
            encoder: Encoder::X264,
            speed: Speed::Balanced,
            size: SizeMode::Bitrate { video_kbps: 1500 },
            two_pass: true,
            audio_kbps: 128,
        };
        STAGE.store(1, Ordering::SeqCst);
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

        // Constant quality with x265 (2-pass is ignored), then a GIF of the
        // first 3 s; both checked against the sample-based estimate.
        let quiet = |job: &Job, s: &Settings, out: &Path| {
            let (tx, _rx) = std::sync::mpsc::channel();
            run(
                job,
                s,
                out,
                &tx,
                &egui::Context::default(),
                &AtomicBool::new(false),
                &Mutex::new(None),
            )
        };
        let hevc = Settings {
            encoder: Encoder::X265,
            size: SizeMode::Quality(Quality::Good),
            ..settings.clone()
        };
        STAGE.store(2, Ordering::SeqCst);
        let out265 = dir.join("q.mp4");
        if quiet(&job, &hevc, &out265).is_ok() {
            let info = probe::probe(&out265).unwrap();
            assert_eq!(info.video.as_ref().unwrap().codec, "hevc");
            STAGE.store(3, Ordering::SeqCst);
            let est = estimate_by_samples(&job, &hevc, &AtomicBool::new(false)).unwrap();
            let actual = std::fs::metadata(&out265).unwrap().len() as f64;
            eprintln!("x265 estimate {est:.0} actual {actual:.0}");
            assert!(est > actual * 0.4 && est < actual * 2.5);
        } else {
            eprintln!("libx265 not available, skipping");
        }

        let gif = Settings {
            format: Format::Gif,
            height: 180,
            fps: 10.0,
            ..settings.clone()
        };
        let short = Job {
            timeline: job.timeline.slice(0.0, 3.0),
            ..job.clone()
        };
        STAGE.store(4, Ordering::SeqCst);
        let out_gif = dir.join("a.gif");
        quiet(&short, &gif, &out_gif).unwrap();
        let info = probe::probe(&out_gif).unwrap();
        let v = info.video.unwrap();
        assert_eq!((v.width, v.height), (320, 180));
        assert!(std::fs::metadata(&out_gif).unwrap().len() > 1000);

        // Speed: the 3 s first cut at 0.5× lasts 6 s and the 5 s second cut
        // at 2× lasts 2.5 s, so 8.5 s in total.
        // FFmpeg 6 can deadlock on this graph (atempo feeding adelay); the
        // app ships FFmpeg 7+, so only check speed there.
        if !modern_ffmpeg() {
            eprintln!("FFmpeg older than 7, skipping the speed export");
            std::fs::remove_dir_all(dir).ok();
            return;
        }
        let mut fast = job.clone();
        fast.timeline.video.truncate(1);
        fast.timeline.set_speed(
            ClipRef {
                kind: crate::model::TrackKind::Video,
                track: 0,
                clip: 0,
            },
            0.5,
        );
        fast.timeline.set_speed(
            ClipRef {
                kind: crate::model::TrackKind::Video,
                track: 0,
                clip: 1,
            },
            2.0,
        );
        assert!((fast.timeline.duration() - 8.5).abs() < 1e-6);
        STAGE.store(5, Ordering::SeqCst);
        let out_speed = dir.join("speed.mp4");
        let plain = Settings {
            two_pass: false,
            ..settings.clone()
        };
        quiet(&fast, &plain, &out_speed).unwrap();
        let info = probe::probe(&out_speed).unwrap();
        assert!(
            (info.duration_s - 8.5).abs() < 0.15,
            "speed duration {}",
            info.duration_s
        );
        std::fs::remove_dir_all(dir).ok();
    }

    /// 64× (silent) and 16× (with sound) exports come out at the right length.
    #[test]
    fn exports_very_fast_clips() {
        let _running = EXPORTS.read().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("cutline-fast-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("src.mp4");
        let made = Command::new("ffmpeg")
            .args(["-y", "-v", "error", "-f", "lavfi", "-i"])
            .arg("testsrc2=s=320x180:r=30:d=64")
            .args(["-f", "lavfi", "-i", "sine=440:d=64"])
            .args(["-c:v", "libx264", "-preset", "ultrafast", "-c:a", "aac"])
            .arg(&src)
            .status();
        if !made.map(|s| s.success()).unwrap_or(false) {
            eprintln!("ffmpeg with libx264 not available, skipping");
            return;
        }
        ffmpeg_next::init().unwrap();
        let media = std::sync::Arc::new(probe::probe(&src).unwrap());
        let settings = Settings {
            format: Format::Mp4,
            height: 180,
            fps: 30.0,
            encoder: Encoder::X264,
            speed: Speed::Fast,
            size: SizeMode::Bitrate { video_kbps: 800 },
            two_pass: false,
            audio_kbps: 128,
        };
        for speed in [64.0, 16.0] {
            if speed <= crate::model::MAX_SOUND_SPEED && !modern_ffmpeg() {
                eprintln!("FFmpeg older than 7, skipping {speed}x with sound");
                continue;
            }
            let mut timeline = Timeline::default();
            timeline.append(media.clone());
            let id = timeline.video[0].clips[0].id;
            let r = timeline.find(id).unwrap();
            timeline.set_speed(r, speed);
            let want = timeline.duration();
            let job = Job {
                timeline,
                canvas: (320, 180),
                background: [0, 0, 0],
            };
            let out = dir.join(format!("{speed}.mp4"));
            let (tx, _rx) = std::sync::mpsc::channel();
            run(
                &job,
                &settings,
                &out,
                &tx,
                &egui::Context::default(),
                &AtomicBool::new(false),
                &Mutex::new(None),
            )
            .unwrap();
            let got = probe::probe(&out).unwrap().duration_s;
            assert!((got - want).abs() < 0.1, "{speed}x: {got} s, want {want} s");
        }
        std::fs::remove_dir_all(dir).ok();
    }

    /// FFmpeg 7 and later read inputs in parallel; FFmpeg 6 can deadlock on
    /// graphs where clips overlap in time. The app ships a recent FFmpeg.
    fn modern_ffmpeg() -> bool {
        let version = Command::new("ffmpeg").arg("-version").output().unwrap();
        let version = String::from_utf8_lossy(&version.stdout).to_string();
        !["version 4.", "version 5.", "version 6."]
            .iter()
            .any(|v| version.contains(v))
    }

    #[cfg(unix)]
    #[test]
    fn kill_all_stops_tracked_processes() {
        let _alone = EXPORTS.write().unwrap_or_else(|e| e.into_inner());
        let mut child = Command::new("sleep").arg("30").spawn().unwrap();
        track(child.id());
        let started = std::time::Instant::now();
        kill_all();
        SHUTTING_DOWN.store(false, Ordering::SeqCst);
        let status = child.wait().unwrap();
        assert!(!status.success());
        assert!(started.elapsed().as_secs() < 5);
        assert!(RUNNING.lock().unwrap().is_empty());
    }

    #[test]
    fn atempo_chains_stay_in_range() {
        assert_eq!(atempo(1.0), "");
        assert_eq!(atempo(2.0), ",atempo=2.000000");
        assert_eq!(atempo(4.0), ",atempo=2,atempo=2.000000");
        assert_eq!(atempo(0.25), ",atempo=0.5,atempo=0.500000");
        let product: f64 = atempo(3.0)
            .split(",atempo=")
            .skip(1)
            .map(|f| f.parse::<f64>().unwrap())
            .product();
        assert!((product - 3.0).abs() < 1e-6);
    }

    /// Text, colour, a cross-fade and picture fades, end to end.
    #[test]
    fn exports_text_colour_and_crossfade() {
        let _shared = EXPORTS.read().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("cutline-look-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("src.mp4");
        let made = Command::new("ffmpeg")
            .args(["-y", "-loglevel", "error", "-f", "lavfi", "-i"])
            .arg("testsrc2=size=320x180:rate=30")
            .args(["-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000"])
            .args([
                "-t",
                "6",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-c:a",
                "aac",
            ])
            .arg(&src)
            .status();
        if !made.map(|s| s.success()).unwrap_or(false) || !modern_ffmpeg() {
            eprintln!("ffmpeg 7+ with libx264 not available, skipping");
            return;
        }
        ffmpeg_next::init().unwrap();
        let media = std::sync::Arc::new(probe::probe(&src).unwrap());
        let mut timeline = Timeline::default();
        timeline.append(media.clone());
        timeline.append(media.clone());
        for c in &mut timeline.video[0].clips {
            c.src_out = 3.0;
        }
        timeline.video[0].clips[0].color.saturation = 0.0;
        timeline.video[0].clips[1].xfade = 1.0;
        timeline.video[0].clips[1].picture_fade_out = 0.5;
        timeline.normalize();
        assert!((timeline.duration() - 5.0).abs() < 1e-9);
        let style = crate::model::TextStyle {
            content: "I".into(),
            size: 900.0,
            ..Default::default()
        };
        let mut text = Clip::new_text((320, 180), style);
        text.src_out = 2.0;
        text.picture_fade_in = 0.5;
        timeline
            .video
            .push(crate::model::Track::new(crate::model::TrackKind::Video));
        timeline.video[1].clips.push(text);
        timeline.normalize();
        let job = Job {
            timeline,
            canvas: (320, 180),
            background: [0, 0, 0],
        };
        let settings = Settings {
            format: Format::Mp4,
            height: 180,
            fps: 30.0,
            encoder: Encoder::X264,
            speed: Speed::Fast,
            size: SizeMode::Quality(Quality::High),
            two_pass: false,
            audio_kbps: 128,
        };
        let out = dir.join("look.mp4");
        let (tx, _rx) = std::sync::mpsc::channel();
        run(
            &job,
            &settings,
            &out,
            &tx,
            &egui::Context::default(),
            &AtomicBool::new(false),
            &Mutex::new(None),
        )
        .unwrap_or_else(|e| panic!("{e}\n{}", LAST_ARGS.lock().unwrap()));
        let info = probe::probe(&out).unwrap();
        assert!(
            (info.duration_s - 5.0).abs() < 0.15,
            "duration {}",
            info.duration_s
        );

        // One RGB pixel at time `t`, position (x, y).
        let pixel = |t: f64, x: u32, y: u32| -> [u8; 3] {
            let o = Command::new("ffmpeg")
                .args(["-loglevel", "error", "-ss", &format!("{t}"), "-i"])
                .arg(&out)
                .args(["-frames:v", "1", "-vf"])
                .arg(format!("crop=1:1:{x}:{y},format=rgb24"))
                .args(["-f", "rawvideo", "-"])
                .output()
                .unwrap();
            [o.stdout[0], o.stdout[1], o.stdout[2]]
        };
        // Grey (saturation 0) in the first clip, in a colour bar of testsrc2.
        let p = pixel(1.0, 20, 170);
        let spread = p.iter().max().unwrap() - p.iter().min().unwrap();
        assert!(spread < 24, "first clip should be grey: {p:?}");
        // White text in the middle while it shows; gone after 2 s.
        let mid = pixel(1.0, 160, 90);
        assert!(mid.iter().all(|&c| c > 200), "text: {mid:?}");
        // Fading out to black at the very end.
        let end = pixel(4.95, 20, 170);
        assert!(end.iter().all(|&c| c < 60), "end fade: {end:?}");
        std::fs::remove_dir_all(dir).ok();
    }

    /// A clip stretched out of proportion and aligned to the bottom right
    /// lands exactly where its frame says.
    #[test]
    fn exports_stretched_frames_in_place() {
        let _shared = EXPORTS.read().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("cutline-frame-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let white = dir.join("white.png");
        let img = crate::decode::RgbaFrame {
            width: 64,
            height: 64,
            pixels: vec![255; 64 * 64 * 4],
        };
        crate::text::write_png(&img, &white).unwrap();
        ffmpeg_next::init().unwrap();
        let media = std::sync::Arc::new(probe::probe(&white).unwrap());
        let canvas = (320, 180);
        let mut timeline = Timeline::default();
        timeline.append(media);
        let clip = &mut timeline.video[0].clips[0];
        clip.src_out = 0.5;
        clip.set_frame(canvas, [10.0, 10.0, 200.0, 40.0]);
        clip.align(canvas, crate::model::AlignTo::Right);
        clip.align(canvas, crate::model::AlignTo::Bottom);
        timeline.normalize();
        let job = Job {
            timeline,
            canvas,
            background: [0, 0, 0],
        };
        let settings = Settings {
            format: Format::Mp4,
            height: 180,
            fps: 30.0,
            encoder: Encoder::X264,
            speed: Speed::Fast,
            size: SizeMode::Quality(Quality::High),
            two_pass: false,
            audio_kbps: 128,
        };
        let out = dir.join("frame.mp4");
        let (tx, _rx) = std::sync::mpsc::channel();
        run(
            &job,
            &settings,
            &out,
            &tx,
            &egui::Context::default(),
            &AtomicBool::new(false),
            &Mutex::new(None),
        )
        .unwrap_or_else(|e| panic!("{e}\n{}", LAST_ARGS.lock().unwrap()));
        let raw = Command::new("ffmpeg")
            .args(["-loglevel", "error", "-i"])
            .arg(&out)
            .args(["-frames:v", "1", "-pix_fmt", "gray", "-f", "rawvideo", "-"])
            .output()
            .unwrap()
            .stdout;
        assert_eq!(raw.len(), 320 * 180);
        let lit = |x: usize, y: usize| raw[y * 320 + x] > 128;
        // The frame covers x 120..320 and y 140..180.
        for (x, y) in [(123, 143), (318, 143), (123, 178), (318, 178)] {
            assert!(lit(x, y), "inside at {x},{y}");
        }
        for (x, y) in [(116, 160), (220, 136), (10, 10)] {
            assert!(!lit(x, y), "outside at {x},{y}");
        }
        std::fs::remove_dir_all(dir).ok();
    }
}

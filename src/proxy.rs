//! Proxies: small 540p copies of big recordings, used only for the preview so
//! scrubbing and playback stay smooth. Export always reads the originals.
//!
//! Proxies live in %LOCALAPPDATA%\Cutline\proxies (~/.cache/cutline/proxies
//! elsewhere), named by a hash of the source path, size and modified time, so
//! they survive restarts and are rebuilt if the source changes.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

use crate::probe::MediaInfo;

/// Short side of a proxy, in pixels.
pub const PROXY_SHORT_SIDE: u32 = 540;
/// Unused proxies are deleted after this many days.
const KEEP_DAYS: u64 = 30;

/// Whether a file is heavy enough to be worth a proxy.
pub fn needs_proxy(m: &MediaInfo) -> bool {
    let Some(v) = &m.video else { return false };
    if m.is_image() {
        return false;
    }
    let short = v.width.min(v.height);
    let heavy_bitrate = m.bitrate_kbps.is_some_and(|b| b > 30_000);
    short > 1080 || (short >= 1080 && (v.fps > 31.0 || heavy_bitrate || m.duration_s > 1200.0))
}

pub fn proxy_dir() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(|p| PathBuf::from(p).join("Cutline"))
        .or_else(|| {
            std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache").join("cutline"))
        })?;
    Some(base.join("proxies"))
}

fn proxy_name(path: &Path) -> String {
    format!("{}.mp4", file_key(path))
}

/// Name for derived files of `path` that changes when the file does.
pub(crate) fn file_key(path: &Path) -> String {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    path.hash(&mut h);
    if let Ok(meta) = std::fs::metadata(path) {
        meta.len().hash(&mut h);
        if let Ok(t) = meta.modified() {
            t.hash(&mut h);
        }
    }
    format!("{:016x}", h.finish())
}

enum Msg {
    Progress(PathBuf, f32),
    Done(PathBuf, Result<PathBuf, String>),
}

pub struct Proxies {
    pub enabled: bool,
    dir: Option<PathBuf>,
    /// Original path -> finished proxy.
    ready: HashMap<PathBuf, PathBuf>,
    /// Original path -> fraction done, for files being converted.
    pub working: HashMap<PathBuf, f32>,
    pub failed: HashMap<PathBuf, String>,
    requested: HashSet<PathBuf>,
    jobs: Sender<(PathBuf, PathBuf, f64)>,
    msgs: Receiver<Msg>,
}

impl Proxies {
    pub fn new(repaint: egui::Context) -> Self {
        let dir = proxy_dir();
        if let Some(d) = &dir {
            let _ = std::fs::create_dir_all(d);
            remove_old(d);
        }
        let (jobs, job_rx) = channel::<(PathBuf, PathBuf, f64)>();
        let (tx, msgs) = channel();
        std::thread::Builder::new()
            .name("proxies".into())
            .spawn(move || {
                // One at a time: each conversion already uses every core.
                while let Ok((src, dst, duration)) = job_rx.recv() {
                    let progress = |f: f32| {
                        let _ = tx.send(Msg::Progress(src.clone(), f));
                        repaint.request_repaint();
                    };
                    let r = make_proxy(&src, &dst, duration, &progress);
                    let _ = tx.send(Msg::Done(src.clone(), r.map(|_| dst)));
                    repaint.request_repaint();
                }
            })
            .expect("spawn proxy thread");
        Self {
            enabled: true,
            dir,
            ready: HashMap::new(),
            working: HashMap::new(),
            failed: HashMap::new(),
            requested: HashSet::new(),
            jobs,
            msgs,
        }
    }

    /// Starts a proxy for `m` if it needs one (or picks up an existing one).
    pub fn request(&mut self, m: &Arc<MediaInfo>) {
        if !needs_proxy(m) || !self.requested.insert(m.path.clone()) {
            return;
        }
        let Some(dir) = &self.dir else { return };
        let dst = dir.join(proxy_name(&m.path));
        if dst.exists() {
            touch(&dst);
            self.ready.insert(m.path.clone(), dst);
        } else {
            self.working.insert(m.path.clone(), 0.0);
            let _ = self.jobs.send((m.path.clone(), dst, m.duration_s));
        }
    }

    pub fn poll(&mut self) {
        while let Ok(msg) = self.msgs.try_recv() {
            match msg {
                Msg::Progress(p, f) => {
                    self.working.insert(p, f);
                }
                Msg::Done(p, r) => {
                    self.working.remove(&p);
                    match r {
                        Ok(dst) => {
                            self.ready.insert(p, dst);
                        }
                        Err(e) => {
                            self.failed.insert(p, e);
                        }
                    }
                }
            }
        }
    }

    pub fn is_ready(&self, path: &Path) -> bool {
        self.ready.contains_key(path)
    }

    /// The map the preview uses: empty when proxies are switched off.
    pub fn active(&self) -> HashMap<PathBuf, PathBuf> {
        if self.enabled {
            self.ready.clone()
        } else {
            HashMap::new()
        }
    }

    /// Total size of all proxy files on disk.
    pub fn disk_bytes(&self) -> u64 {
        let Some(dir) = &self.dir else { return 0 };
        std::fs::read_dir(dir)
            .map(|d| {
                d.flatten()
                    .filter_map(|e| e.metadata().ok())
                    .map(|m| m.len())
                    .sum()
            })
            .unwrap_or(0)
    }

    /// Deletes every finished proxy.
    pub fn delete_all(&mut self) {
        if let Some(dir) = &self.dir {
            for p in self.ready.values() {
                let _ = std::fs::remove_file(p);
            }
            if let Ok(d) = std::fs::read_dir(dir) {
                for e in d.flatten() {
                    let path = e.path();
                    // Leave files still being written alone.
                    if path.extension().is_some_and(|x| x == "mp4") {
                        let _ = std::fs::remove_file(path);
                    }
                }
            }
        }
        // Not requested again this session; they're remade on the next launch.
        self.ready.clear();
    }
}

/// Marks a proxy as recently used, so it isn't cleaned up.
fn touch(p: &Path) {
    if let Ok(f) = std::fs::OpenOptions::new().append(true).open(p) {
        let _ = f.set_modified(std::time::SystemTime::now());
    }
}

fn remove_old(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let limit = std::time::Duration::from_secs(KEEP_DAYS * 24 * 3600);
    for e in entries.flatten() {
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > limit);
        // Unfinished files from a crash are removed too.
        let partial = e.path().extension().is_some_and(|x| x == "part");
        if old || partial {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// Converts `src` to a 540p, video-only proxy with frequent keyframes for
/// fast seeking. Tries the AMD GPU encoder first, then x264.
fn make_proxy(src: &Path, dst: &Path, duration: f64, progress: &dyn Fn(f32)) -> Result<(), String> {
    let part = dst.with_extension("part");
    let mut last_err = String::new();
    for gpu in [true, false] {
        let s = PROXY_SHORT_SIDE;
        let scale = format!("scale='if(gt(iw,ih),-2,{s})':'if(gt(iw,ih),{s},-2)',format=yuv420p");
        let mut cmd = crate::export::command(&crate::export::ffmpeg_path());
        cmd.args([
            "-hide_banner",
            "-nostdin",
            "-y",
            "-loglevel",
            "error",
            "-progress",
            "pipe:1",
            "-nostats",
        ]);
        if gpu {
            cmd.args(["-hwaccel", "auto"]);
        }
        cmd.arg("-i").arg(src);
        cmd.args([
            "-map",
            "0:v:0",
            "-an",
            "-sn",
            "-dn",
            "-vf",
            &scale,
            "-fps_mode",
            "passthrough",
            "-g",
            "15",
        ]);
        if gpu {
            cmd.args([
                "-c:v", "h264_amf", "-quality", "speed", "-rc", "cqp", "-qp_i", "26", "-qp_p", "26",
            ]);
        } else {
            cmd.args([
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-tune",
                "fastdecode",
                "-crf",
                "26",
            ]);
        }
        cmd.args(["-f", "mp4"]).arg(&part);
        let mut child = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("couldn't start FFmpeg: {e}"))?;
        let stdout = child.stdout.take().unwrap();
        let mut stderr = child.stderr.take().unwrap();
        let pid = child.id();
        crate::export::track(pid);
        let err = std::thread::spawn(move || {
            let mut s = String::new();
            let _ = std::io::Read::read_to_string(&mut stderr, &mut s);
            s
        });
        // Progress lines arrive on another thread, so a hung FFmpeg can be
        // noticed and stopped instead of blocking every later proxy.
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    return;
                }
            }
        });
        let mut last_move = std::time::Instant::now();
        let mut stalled = false;
        loop {
            match rx.recv_timeout(std::time::Duration::from_secs(1)) {
                Ok(line) => {
                    if let Some(us) = line
                        .strip_prefix("out_time_us=")
                        .and_then(|v| v.parse::<f64>().ok())
                    {
                        last_move = std::time::Instant::now();
                        progress((us / 1e6 / duration.max(0.001)).clamp(0.0, 1.0) as f32);
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    if last_move.elapsed().as_secs() >= 120 {
                        stalled = true;
                        let _ = child.kill();
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        let ok = child.wait().map(|s| s.success()).unwrap_or(false);
        crate::export::untrack(pid);
        last_err = err.join().unwrap_or_default();
        if stalled {
            last_err = "FFmpeg stopped making progress".into();
        }
        if ok {
            return std::fs::rename(&part, dst).map_err(|e| e.to_string());
        }
        let _ = std::fs::remove_file(&part);
        if crate::export::shutting_down() {
            break;
        }
    }
    Err(last_err
        .lines()
        .last()
        .unwrap_or("FFmpeg failed")
        .to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe::VideoInfo;

    fn media(w: u32, h: u32, fps: f64, dur: f64) -> MediaInfo {
        MediaInfo {
            duration_s: dur,
            video: Some(VideoInfo {
                codec: "h264".into(),
                width: w,
                height: h,
                fps,
                variable_frame_rate: false,
            }),
            ..Default::default()
        }
    }

    #[test]
    fn only_heavy_files_get_proxies() {
        assert!(needs_proxy(&media(2560, 1440, 60.0, 60.0)));
        assert!(needs_proxy(&media(1920, 1080, 60.0, 60.0)));
        assert!(!needs_proxy(&media(1920, 1080, 30.0, 60.0)));
        assert!(needs_proxy(&media(1920, 1080, 30.0, 3600.0)));
        assert!(!needs_proxy(&media(1280, 720, 60.0, 7200.0)));
    }

    #[test]
    fn makes_a_small_proxy() {
        let dir = std::env::temp_dir().join(format!("cutline-proxy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("big.mp4");
        let made = std::process::Command::new("ffmpeg")
            .args([
                "-y",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=1920x1080:rate=30",
                "-t",
                "2",
            ])
            .args(["-c:v", "libx264", "-preset", "ultrafast"])
            .arg(&src)
            .status();
        if !made.map(|s| s.success()).unwrap_or(false) {
            return;
        }
        let dst = dir.join("p.mp4");
        make_proxy(&src, &dst, 2.0, &|_| {}).unwrap();
        ffmpeg_next::init().unwrap();
        let info = crate::probe::probe(&dst).unwrap();
        let v = info.video.unwrap();
        assert_eq!(v.height, 540);
        assert!((info.duration_s - 2.0).abs() < 0.2);
        std::fs::remove_dir_all(dir).ok();
    }
}

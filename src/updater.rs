//! Automatic updates from GitHub Releases.
//!
//! Each release carries `manifest.json` (every app file with its size and
//! SHA-256) and every file as its own download. On launch the app compares
//! the manifest with the files next to the exe, downloads only the ones that
//! changed, swaps them in, deletes app files the new version no longer ships,
//! and restarts. Files in use (the exe, FFmpeg DLLs) are renamed to `*.old`
//! first, since Windows allows renaming a running file but not overwriting it;
//! leftovers are removed on the next launch.
//!
//! Only files the app itself shipped are ever deleted: names listed in the old
//! manifest, plus FFmpeg's own DLL/exe names. User files are never touched.

use std::collections::{BTreeMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use sha2::{Digest, Sha256};

/// `owner/repo`, baked in by GitHub Actions. Local builds have no updater.
pub const REPO: Option<&str> = option_env!("GITHUB_REPOSITORY");
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const MANIFEST: &str = "manifest.json";
const USER_AGENT: &str = concat!("cutline-updater/", env!("CARGO_PKG_VERSION"));

#[derive(Debug, Clone)]
pub struct Release {
    pub version: semver::Version,
    /// Download URL of every release asset, by file name.
    assets: BTreeMap<String, String>,
}

#[derive(Debug)]
pub enum CheckResult {
    UpToDate,
    Available(Release),
    Failed(String),
}

#[derive(serde::Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    assets: Vec<GhAsset>,
}

#[derive(serde::Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
}

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, PartialEq)]
pub struct Manifest {
    pub version: String,
    pub files: Vec<ManifestFile>,
}

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, PartialEq)]
pub struct ManifestFile {
    pub name: String,
    pub size: u64,
    pub sha256: String,
}

/// Live download progress, shared with the UI.
#[derive(Debug, Clone)]
pub struct Progress {
    pub done: u64,
    pub total: u64,
    pub started: Instant,
    pub stage: &'static str,
}

impl Progress {
    pub fn fraction(&self) -> f32 {
        if self.total == 0 {
            0.0
        } else {
            (self.done as f64 / self.total as f64) as f32
        }
    }

    /// Seconds left at the average speed so far.
    pub fn eta_seconds(&self) -> Option<f64> {
        let elapsed = self.started.elapsed().as_secs_f64();
        (self.done > 0 && elapsed > 0.3).then(|| {
            let speed = self.done as f64 / elapsed;
            (self.total.saturating_sub(self.done)) as f64 / speed
        })
    }
}

/// Starts a background check. Returns `None` for builds without a repo baked in.
pub fn spawn_check() -> Option<Receiver<CheckResult>> {
    let repo = REPO?;
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let _ = tx.send(check(repo).unwrap_or_else(CheckResult::Failed));
    });
    Some(rx)
}

fn get(url: &str) -> Result<ureq::http::Response<ureq::Body>, String> {
    // Time out on dead connections, but never on a slow large download.
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_connect(Some(std::time::Duration::from_secs(10)))
        .timeout_recv_response(Some(std::time::Duration::from_secs(20)))
        .build()
        .into();
    agent
        .get(url)
        .header("User-Agent", USER_AGENT)
        .call()
        .map_err(|e| e.to_string())
}

fn check(repo: &str) -> Result<CheckResult, String> {
    let url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let release: GhRelease = get(&url)
        .map_err(|e| format!("update check failed: {e}"))?
        .body_mut()
        .read_json()
        .map_err(|e| format!("bad release data: {e}"))?;

    if release.draft || release.prerelease {
        return Ok(CheckResult::UpToDate);
    }
    let latest = parse_version(&release.tag_name)
        .ok_or_else(|| format!("bad release tag {}", release.tag_name))?;
    let current = parse_version(CURRENT_VERSION).expect("crate version is semver");
    if latest <= current {
        return Ok(CheckResult::UpToDate);
    }
    let assets: BTreeMap<_, _> = release
        .assets
        .into_iter()
        .map(|a| (a.name, a.browser_download_url))
        .collect();
    if !assets.contains_key(MANIFEST) {
        // The build is still uploading its files; try again next launch.
        return Ok(CheckResult::UpToDate);
    }
    Ok(CheckResult::Available(Release {
        version: latest,
        assets,
    }))
}

pub fn parse_version(tag: &str) -> Option<semver::Version> {
    semver::Version::parse(tag.trim_start_matches('v')).ok()
}

fn app_dir() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    Ok(exe.parent().ok_or("exe has no folder")?.to_path_buf())
}

pub fn sha256_file(path: &Path) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Some(hex(&hasher.finalize()))
}

/// Files from `new` that are missing or different in `dir`.
fn changed_files<'a>(
    dir: &Path,
    new: &'a Manifest,
    old: Option<&Manifest>,
) -> Vec<&'a ManifestFile> {
    new.files
        .iter()
        .filter(|f| {
            let path = dir.join(&f.name);
            let Ok(meta) = std::fs::metadata(&path) else {
                return true;
            };
            if meta.len() != f.size {
                return true;
            }
            // Trust the old manifest's hash when the size matches: hashing 80 MB
            // of DLLs on every update would add seconds for nothing.
            match old.and_then(|o| o.files.iter().find(|of| of.name == f.name)) {
                Some(of) => of.sha256 != f.sha256,
                None => sha256_file(&path).as_deref() != Some(f.sha256.as_str()),
            }
        })
        .collect()
}

/// Is `name` a file some version of the app shipped (and may therefore be removed)?
fn is_app_owned(name: &str, old: Option<&Manifest>) -> bool {
    if old.is_some_and(|m| m.files.iter().any(|f| f.name == name)) {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    let ffmpeg_dll = [
        "avcodec-",
        "avformat-",
        "avutil-",
        "avfilter-",
        "avdevice-",
        "swscale-",
        "swresample-",
        "postproc-",
    ]
    .iter()
    .any(|p| lower.starts_with(p))
        && lower.ends_with(".dll");
    ffmpeg_dll || lower == "ffprobe.exe" || lower == "ffplay.exe"
}

/// App files in `dir` that `new` no longer ships.
fn stale_files(dir: &Path, new: &Manifest, old: Option<&Manifest>) -> Vec<PathBuf> {
    let keep: HashSet<&str> = new.files.iter().map(|f| f.name.as_str()).collect();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return vec![];
    };
    entries
        .flatten()
        .filter(|e| e.path().is_file())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| !keep.contains(name.as_str()) && name != MANIFEST && is_app_owned(name, old))
        .map(|name| dir.join(name))
        .collect()
}

fn read_manifest(dir: &Path) -> Option<Manifest> {
    serde_json::from_slice(&std::fs::read(dir.join(MANIFEST)).ok()?).ok()
}

/// Removes or, if in use, renames a file so it disappears on the next launch.
fn retire(path: &Path) {
    if std::fs::remove_file(path).is_err() {
        let old = old_name(path);
        let _ = std::fs::remove_file(&old);
        let _ = std::fs::rename(path, &old);
    }
}

/// Starts the update on a background thread. Progress is written to the
/// returned handle; on success the app restarts, otherwise the error arrives
/// on the receiver.
pub fn start_install(release: Release) -> (Arc<Mutex<Progress>>, Receiver<String>) {
    let progress = Arc::new(Mutex::new(Progress {
        done: 0,
        total: 0,
        started: Instant::now(),
        stage: "Checking files",
    }));
    let (tx, rx) = channel();
    let p = progress.clone();
    std::thread::spawn(move || {
        let err = install(&release, &p)
            .err()
            .unwrap_or_else(|| "update finished without restarting".into());
        let _ = tx.send(err);
    });
    (progress, rx)
}

fn install(release: &Release, progress: &Mutex<Progress>) -> Result<(), String> {
    apply_update(&app_dir()?, release, progress)?;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    std::process::Command::new(&exe)
        .spawn()
        .map_err(|e| format!("restart failed: {e}"))?;
    std::process::exit(0);
}

/// Downloads the changed files into `dir`, swaps them in and removes stale ones.
fn apply_update(dir: &Path, release: &Release, progress: &Mutex<Progress>) -> Result<(), String> {
    let dir = dir.to_path_buf();
    let manifest_url = release
        .assets
        .get(MANIFEST)
        .ok_or("release has no manifest")?;
    let new: Manifest = serde_json::from_reader(get(manifest_url)?.into_body().into_reader())
        .map_err(|e| format!("bad manifest: {e}"))?;
    let old = read_manifest(&dir);
    let needed = changed_files(&dir, &new, old.as_ref());
    let total: u64 = needed.iter().map(|f| f.size).sum();
    {
        let mut p = progress.lock().unwrap();
        p.total = total.max(1);
        p.started = Instant::now();
        p.stage = "Downloading";
    }

    // Download everything into a staging folder first, so a dropped
    // connection never leaves a half-updated app.
    let staging = dir.join(".update");
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging).map_err(|e| e.to_string())?;
    let mut buf = vec![0u8; 256 * 1024];
    for f in &needed {
        let url = release
            .assets
            .get(&f.name)
            .ok_or_else(|| format!("release is missing {}", f.name))?;
        let mut body = get(url)?.into_body().into_reader();
        let path = staging.join(&f.name);
        let mut out = std::fs::File::create(&path).map_err(|e| e.to_string())?;
        let mut hasher = Sha256::new();
        loop {
            let n = body
                .read(&mut buf)
                .map_err(|e| format!("download failed: {e}"))?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            std::io::Write::write_all(&mut out, &buf[..n]).map_err(|e| e.to_string())?;
            progress.lock().unwrap().done += n as u64;
        }
        if hex(&hasher.finalize()) != f.sha256 {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(format!("{} was corrupted while downloading", f.name));
        }
    }

    progress.lock().unwrap().stage = "Installing";
    for f in &needed {
        let dst = dir.join(&f.name);
        if dst.exists() {
            let old = old_name(&dst);
            let _ = std::fs::remove_file(&old);
            std::fs::rename(&dst, &old).map_err(|e| format!("cannot replace {}: {e}", f.name))?;
        }
        std::fs::rename(staging.join(&f.name), &dst)
            .map_err(|e| format!("cannot write {}: {e}", f.name))?;
    }
    for path in stale_files(&dir, &new, old.as_ref()) {
        retire(&path);
    }
    let json = serde_json::to_vec_pretty(&new).map_err(|e| e.to_string())?;
    std::fs::write(dir.join(MANIFEST), json).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_dir_all(&staging);
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn old_name(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".old");
    path.with_file_name(name)
}

/// Startup housekeeping: removes `*.old` files from a previous update, and app
/// files (old FFmpeg DLLs, ffprobe.exe…) that this version's manifest no longer lists.
pub fn cleanup_old_files() {
    let Ok(dir) = app_dir() else { return };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() && path.extension().is_some_and(|e| e == "old") {
            let _ = std::fs::remove_file(path);
        }
    }
    let _ = std::fs::remove_dir_all(dir.join(".update"));
    if let Some(current) = read_manifest(&dir) {
        for path in stale_files(&dir, &current, None) {
            retire(&path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("cutline-upd-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn entry(dir: &Path, name: &str) -> ManifestFile {
        let path = dir.join(name);
        ManifestFile {
            name: name.into(),
            size: std::fs::metadata(&path).unwrap().len(),
            sha256: sha256_file(&path).unwrap(),
        }
    }

    #[test]
    fn parses_tags() {
        assert_eq!(parse_version("v0.2.0"), Some(semver::Version::new(0, 2, 0)));
        assert_eq!(parse_version("1.0.3"), Some(semver::Version::new(1, 0, 3)));
        assert_eq!(parse_version("latest"), None);
    }

    #[test]
    fn only_changed_files_are_downloaded() {
        let dir = temp_dir("changed");
        std::fs::write(dir.join("Cutline.exe"), "new exe").unwrap();
        std::fs::write(dir.join("avcodec-63.dll"), "codec").unwrap();
        let new = Manifest {
            version: "0.3.0".into(),
            files: vec![entry(&dir, "Cutline.exe"), entry(&dir, "avcodec-63.dll")],
        };
        std::fs::write(dir.join("Cutline.exe"), "old exe").unwrap(); // same size, different content
        let changed: Vec<_> = changed_files(&dir, &new, None)
            .into_iter()
            .map(|f| f.name.clone())
            .collect();
        assert_eq!(changed, vec!["Cutline.exe"]);
        std::fs::remove_file(dir.join("avcodec-63.dll")).unwrap();
        assert_eq!(changed_files(&dir, &new, None).len(), 2);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn stale_app_files_are_found_but_user_files_kept() {
        let dir = temp_dir("stale");
        for f in [
            "Cutline.exe",
            "avcodec-63.dll",
            "avcodec-62.dll",
            "ffprobe.exe",
            "old-tool.dll",
            "my video.mp4",
            "notes.txt",
        ] {
            std::fs::write(dir.join(f), f).unwrap();
        }
        let new = Manifest {
            version: "0.3.0".into(),
            files: vec![entry(&dir, "Cutline.exe"), entry(&dir, "avcodec-63.dll")],
        };
        let old = Manifest {
            version: "0.2.0".into(),
            files: vec![entry(&dir, "old-tool.dll")],
        };
        let mut stale: Vec<_> = stale_files(&dir, &new, Some(&old))
            .into_iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        stale.sort();
        assert_eq!(stale, vec!["avcodec-62.dll", "ffprobe.exe", "old-tool.dll"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Full update against a local HTTP server standing in for GitHub.
    #[test]
    fn applies_update_from_server() {
        let server_dir = temp_dir("server");
        let app = temp_dir("app");
        // New release: changed exe, same DLL, new DLL version.
        std::fs::write(server_dir.join("Cutline.exe"), "exe v2").unwrap();
        std::fs::write(server_dir.join("avutil-61.dll"), "same dll").unwrap();
        std::fs::write(server_dir.join("avcodec-63.dll"), "codec v63").unwrap();
        let manifest = Manifest {
            version: "0.3.0".into(),
            files: ["Cutline.exe", "avutil-61.dll", "avcodec-63.dll"]
                .iter()
                .map(|n| entry(&server_dir, n))
                .collect(),
        };
        std::fs::write(
            server_dir.join(MANIFEST),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        // Installed copy: old exe, same DLL, old DLL version, ffprobe, a user file.
        std::fs::write(app.join("Cutline.exe"), "exe v1").unwrap();
        std::fs::write(app.join("avutil-61.dll"), "same dll").unwrap();
        std::fs::write(app.join("avcodec-62.dll"), "codec v62").unwrap();
        std::fs::write(app.join("ffprobe.exe"), "probe").unwrap();
        std::fs::write(app.join("my project.json"), "{}").unwrap();

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let root = server_dir.clone();
        let requested = Arc::new(Mutex::new(Vec::new()));
        let req_log = requested.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut stream = stream;
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/")
                    .trim_start_matches('/')
                    .to_string();
                req_log.lock().unwrap().push(path.clone());
                let body = std::fs::read(root.join(&path)).unwrap_or_default();
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = std::io::Write::write_all(&mut stream, head.as_bytes());
                let _ = std::io::Write::write_all(&mut stream, &body);
            }
        });
        let assets = [MANIFEST, "Cutline.exe", "avutil-61.dll", "avcodec-63.dll"]
            .iter()
            .map(|n| (n.to_string(), format!("http://127.0.0.1:{port}/{n}")))
            .collect();
        let release = Release {
            version: semver::Version::new(0, 3, 0),
            assets,
        };
        let progress = Mutex::new(Progress {
            done: 0,
            total: 0,
            started: Instant::now(),
            stage: "",
        });

        apply_update(&app, &release, &progress).unwrap();

        let read = |n: &str| std::fs::read_to_string(app.join(n)).unwrap();
        assert_eq!(read("Cutline.exe"), "exe v2");
        assert_eq!(read("avcodec-63.dll"), "codec v63");
        assert_eq!(read("my project.json"), "{}");
        assert!(!app.join("avcodec-62.dll").exists());
        assert!(!app.join("ffprobe.exe").exists());
        assert!(app.join(MANIFEST).exists());
        let mut got = requested.lock().unwrap().clone();
        got.sort();
        assert_eq!(
            got,
            vec!["Cutline.exe", "avcodec-63.dll", MANIFEST],
            "unchanged DLL must not be downloaded"
        );
        let p = progress.lock().unwrap();
        assert_eq!(p.done, p.total);
        std::fs::remove_dir_all(app).ok();
        std::fs::remove_dir_all(server_dir).ok();
    }

    #[test]
    fn eta_uses_average_speed() {
        let p = Progress {
            done: 50,
            total: 100,
            started: Instant::now() - std::time::Duration::from_secs(10),
            stage: "Downloading",
        };
        assert!((p.eta_seconds().unwrap() - 10.0).abs() < 0.5);
        assert!((p.fraction() - 0.5).abs() < 1e-6);
    }
}

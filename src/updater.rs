//! Self-update from GitHub Releases.
//!
//! On startup a background thread asks the GitHub API for the latest release.
//! If it is newer than this build, the UI offers an "Update and restart" button.
//! Installing downloads the release zip, extracts it next to the running exe,
//! renames files that are in use (the exe and FFmpeg DLLs) to `*.old`, moves the
//! new files in place and restarts. Leftover `*.old` files are removed on the
//! next launch.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};

/// `owner/repo`, baked in by GitHub Actions. Local builds have no updater.
pub const REPO: Option<&str> = option_env!("GITHUB_REPOSITORY");
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const ASSET_SUFFIX: &str = "-windows-x64.zip";
const USER_AGENT: &str = concat!("cutline-updater/", env!("CARGO_PKG_VERSION"));

#[derive(Debug, Clone)]
pub struct Release {
    pub version: semver::Version,
    pub notes: String,
    pub download_url: String,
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
    body: Option<String>,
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

/// Starts a background check. Returns `None` for builds without a repo baked in.
pub fn spawn_check() -> Option<Receiver<CheckResult>> {
    let repo = REPO?;
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let _ = tx.send(check(repo).unwrap_or_else(CheckResult::Failed));
    });
    Some(rx)
}

fn check(repo: &str) -> Result<CheckResult, String> {
    let url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let release: GhRelease = ureq::get(&url)
        .header("User-Agent", USER_AGENT)
        .header("Accept", "application/vnd.github+json")
        .call()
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
    let asset = release
        .assets
        .iter()
        .find(|a| a.name.ends_with(ASSET_SUFFIX))
        .ok_or("release has no Windows download")?;
    Ok(CheckResult::Available(Release {
        version: latest,
        notes: release.body.unwrap_or_default(),
        download_url: asset.browser_download_url.clone(),
    }))
}

pub fn parse_version(tag: &str) -> Option<semver::Version> {
    semver::Version::parse(tag.trim_start_matches('v')).ok()
}

/// Downloads and installs `release`, then restarts the app. Only returns on error.
pub fn install_and_restart(release: &Release) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let app_dir = exe.parent().ok_or("exe has no folder")?.to_path_buf();

    let mut bytes = Vec::new();
    ureq::get(&release.download_url)
        .header("User-Agent", USER_AGENT)
        .call()
        .map_err(|e| format!("download failed: {e}"))?
        .into_body()
        .into_reader()
        .read_to_end(&mut bytes)
        .map_err(|e| format!("download failed: {e}"))?;

    let staging = app_dir.join(".update");
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging).map_err(|e| e.to_string())?;
    let mut archive =
        zip::ZipArchive::new(std::io::Cursor::new(bytes)).map_err(|e| e.to_string())?;
    archive
        .extract(&staging)
        .map_err(|e| format!("unzip failed: {e}"))?;

    // Release zips hold one top-level folder; install its contents.
    let root = single_subdir(&staging).unwrap_or_else(|| staging.clone());
    install_tree(&root, &app_dir)?;
    let _ = std::fs::remove_dir_all(&staging);

    std::process::Command::new(&exe)
        .spawn()
        .map_err(|e| format!("restart failed: {e}"))?;
    std::process::exit(0);
}

fn single_subdir(dir: &Path) -> Option<PathBuf> {
    let entries: Vec<_> = std::fs::read_dir(dir).ok()?.flatten().collect();
    match entries.as_slice() {
        [only] if only.path().is_dir() => Some(only.path()),
        _ => None,
    }
}

fn install_tree(from: &Path, to: &Path) -> Result<(), String> {
    for entry in std::fs::read_dir(from)
        .map_err(|e| e.to_string())?
        .flatten()
    {
        let src = entry.path();
        let dst = to.join(entry.file_name());
        if src.is_dir() {
            std::fs::create_dir_all(&dst).map_err(|e| e.to_string())?;
            install_tree(&src, &dst)?;
            continue;
        }
        if dst.exists() {
            // Windows lets you rename a file that is in use, but not overwrite it.
            let old = old_name(&dst);
            let _ = std::fs::remove_file(&old);
            std::fs::rename(&dst, &old)
                .map_err(|e| format!("cannot replace {}: {e}", dst.display()))?;
        }
        std::fs::rename(&src, &dst)
            .or_else(|_| std::fs::copy(&src, &dst).map(|_| ()))
            .map_err(|e| format!("cannot write {}: {e}", dst.display()))?;
    }
    Ok(())
}

fn old_name(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".old");
    path.with_file_name(name)
}

/// Removes `*.old` files left by a previous update.
pub fn cleanup_old_files() {
    let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(Path::to_path_buf))
    else {
        return;
    };
    remove_old_in(&dir);
}

fn remove_old_in(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            remove_old_in(&path);
        } else if path.extension().is_some_and(|e| e == "old") {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_tags() {
        assert_eq!(parse_version("v0.2.0"), Some(semver::Version::new(0, 2, 0)));
        assert_eq!(parse_version("1.0.3"), Some(semver::Version::new(1, 0, 3)));
        assert_eq!(parse_version("latest"), None);
    }

    #[test]
    fn installs_over_existing_files() {
        let base = std::env::temp_dir().join(format!("cutline-upd-{}", std::process::id()));
        let (from, to) = (base.join("new"), base.join("app"));
        std::fs::create_dir_all(from.join("sub")).unwrap();
        std::fs::create_dir_all(&to).unwrap();
        std::fs::write(from.join("app.exe"), "new").unwrap();
        std::fs::write(from.join("sub/x.dll"), "dll").unwrap();
        std::fs::write(to.join("app.exe"), "old").unwrap();

        install_tree(&from, &to).unwrap();
        assert_eq!(std::fs::read_to_string(to.join("app.exe")).unwrap(), "new");
        assert_eq!(
            std::fs::read_to_string(to.join("app.exe.old")).unwrap(),
            "old"
        );
        assert_eq!(
            std::fs::read_to_string(to.join("sub/x.dll")).unwrap(),
            "dll"
        );

        remove_old_in(&to);
        assert!(!to.join("app.exe.old").exists());
        std::fs::remove_dir_all(base).unwrap();
    }
}

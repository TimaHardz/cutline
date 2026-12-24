// Hide the console window in release builds on Windows.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod decode;
mod export;
mod export_dialog;
mod layout;
mod model;
mod player;
mod probe;
mod project;
mod proxy;
mod shortcuts;
mod text;
mod theme;
mod thumbs;
mod timeline;
mod updater;

/// The app logo, also used for the window and taskbar icon.
pub const LOGO_PNG: &[u8] = include_bytes!("../assets/icon.png");

/// Writes panics to crash.log (next to the autosave), so a crash can be
/// reported with the place it happened.
fn log_panics() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let Some(path) = project::autosave_path().map(|p| p.with_file_name("crash.log")) {
            use std::io::Write;
            let _ = std::fs::create_dir_all(path.parent().unwrap_or(&path));
            // Keep the log small: start over once it passes 256 KB.
            let append = std::fs::metadata(&path).is_ok_and(|m| m.len() < 256 * 1024);
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(append)
                .write(true)
                .truncate(!append)
                .open(&path)
            {
                let when = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs());
                let thread = std::thread::current();
                let _ = writeln!(
                    f,
                    "[{when}] Cutline v{} thread '{}': {info}",
                    env!("CARGO_PKG_VERSION"),
                    thread.name().unwrap_or("?")
                );
            }
        }
        default(info);
    }));
}

fn main() -> eframe::Result<()> {
    log_panics();
    updater::cleanup_old_files();
    if let Err(e) = ffmpeg_next::init() {
        eprintln!("FFmpeg failed to start: {e}");
    }
    ffmpeg_next::log::set_level(ffmpeg_next::log::Level::Error);

    // Files given on the command line (or via "Open with") open on the timeline.
    let open: Vec<std::path::PathBuf> = std::env::args_os().skip(1).map(Into::into).collect();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(format!("Cutline v{}", env!("CARGO_PKG_VERSION")))
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([800.0, 500.0])
            .with_drag_and_drop(true)
            .with_icon(eframe::icon_data::from_png_bytes(LOGO_PNG).unwrap_or_default()),
        ..Default::default()
    };
    eframe::run_native(
        "Cutline",
        options,
        Box::new(move |cc| Ok(Box::new(app::CutlineApp::new(cc, open)))),
    )
}

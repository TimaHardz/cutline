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

fn main() -> eframe::Result<()> {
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

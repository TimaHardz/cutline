// Hide the console window in release builds on Windows.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod decode;
mod export;
mod model;
mod player;
mod probe;
mod theme;
mod timeline;
mod updater;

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
            .with_title("Cutline")
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([800.0, 500.0])
            .with_drag_and_drop(true),
        ..Default::default()
    };
    eframe::run_native(
        "Cutline",
        options,
        Box::new(move |cc| Ok(Box::new(app::CutlineApp::new(cc, open)))),
    )
}

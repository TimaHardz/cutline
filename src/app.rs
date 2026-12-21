use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};

use crate::probe::{self, MediaInfo};
use crate::updater::{self, CheckResult, Release};

enum UpdateState {
    Disabled,
    Checking(Receiver<CheckResult>),
    UpToDate,
    Available(Release),
    Installing,
    Failed(String),
}

struct ImportResult {
    path: PathBuf,
    result: Result<MediaInfo, String>,
}

pub struct CutlineApp {
    update: UpdateState,
    media: Vec<MediaInfo>,
    errors: Vec<String>,
    import_tx: Sender<ImportResult>,
    import_rx: Receiver<ImportResult>,
    pending_imports: usize,
    ffmpeg_version: String,
}

impl CutlineApp {
    pub fn new(_cc: &eframe::CreationContext<'_>) -> Self {
        let (import_tx, import_rx) = channel();
        let update = match updater::spawn_check() {
            Some(rx) => UpdateState::Checking(rx),
            None => UpdateState::Disabled,
        };
        Self {
            update,
            media: Vec::new(),
            errors: Vec::new(),
            import_tx,
            import_rx,
            pending_imports: 0,
            ffmpeg_version: ffmpeg_version(),
        }
    }

    /// Probes files on background threads so the UI never blocks.
    fn import(&mut self, paths: Vec<PathBuf>, ctx: &egui::Context) {
        for path in paths {
            if path.is_dir() {
                let children = std::fs::read_dir(&path)
                    .map(|d| {
                        d.flatten()
                            .map(|e| e.path())
                            .filter(|p| p.is_file())
                            .collect()
                    })
                    .unwrap_or_default();
                self.import(children, ctx);
                continue;
            }
            if self.media.iter().any(|m| m.path == path) {
                continue;
            }
            self.pending_imports += 1;
            let tx = self.import_tx.clone();
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let result = probe::probe(&path);
                let _ = tx.send(ImportResult { path, result });
                ctx.request_repaint();
            });
        }
    }

    fn poll_background(&mut self) {
        while let Ok(done) = self.import_rx.try_recv() {
            self.pending_imports -= 1;
            match done.result {
                Ok(info) => self.media.push(info),
                Err(e) => {
                    let name = done.path.file_name().unwrap_or_default().to_string_lossy();
                    self.errors.push(format!("{name}: {e}"));
                }
            }
        }
        if let UpdateState::Checking(rx) = &self.update {
            if let Ok(result) = rx.try_recv() {
                self.update = match result {
                    CheckResult::UpToDate => UpdateState::UpToDate,
                    CheckResult::Available(r) => UpdateState::Available(r),
                    CheckResult::Failed(e) => UpdateState::Failed(e),
                };
            }
        }
    }

    fn update_bar(&mut self, ui: &mut egui::Ui) {
        let mut install = None;
        match &self.update {
            UpdateState::Available(release) => {
                ui.horizontal(|ui| {
                    ui.colored_label(
                        egui::Color32::from_rgb(90, 170, 255),
                        format!("Version {} is available.", release.version),
                    )
                    .on_hover_text(&release.notes);
                    if ui.button("Update and restart").clicked() {
                        install = Some(release.clone());
                    }
                });
            }
            UpdateState::Installing => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Downloading update…");
                });
            }
            UpdateState::Failed(e) => {
                ui.weak(format!("Update check: {e}"));
            }
            _ => {}
        }
        if let Some(release) = install {
            self.update = UpdateState::Installing;
            ui.ctx().request_repaint();
            // Runs on a thread so the window keeps drawing; it exits the app on success.
            let ctx = ui.ctx().clone();
            let (tx, rx) = channel();
            std::thread::spawn(move || {
                let err = updater::install_and_restart(&release)
                    .err()
                    .unwrap_or_default();
                let _ = tx.send(CheckResult::Failed(err));
                ctx.request_repaint();
            });
            self.update = UpdateState::Checking(rx);
        }
    }
}

impl eframe::App for CutlineApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = &ui.ctx().clone();
        self.poll_background();

        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .collect()
        });
        if !dropped.is_empty() {
            self.import(dropped, ctx);
        }

        egui::Panel::top("top").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.heading("Cutline");
                ui.weak(format!("v{}", updater::CURRENT_VERSION));
                ui.separator();
                if ui.button("Import files…").clicked() {
                    if let Some(files) = rfd::FileDialog::new().pick_files() {
                        self.import(files, ctx);
                    }
                }
                if ui.button("Import folder…").clicked() {
                    if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                        self.import(vec![dir], ctx);
                    }
                }
                if self.pending_imports > 0 {
                    ui.spinner();
                }
            });
            self.update_bar(ui);
        });

        egui::Panel::bottom("status").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.weak(&self.ffmpeg_version);
                if matches!(self.update, UpdateState::UpToDate) {
                    ui.separator();
                    ui.weak("Up to date");
                }
            });
        });

        egui::CentralPanel::default().show(ui, |ui| {
            if !self.errors.is_empty() {
                ui.horizontal(|ui| {
                    ui.colored_label(egui::Color32::LIGHT_RED, "Some files could not be opened:");
                    if ui.small_button("Clear").clicked() {
                        self.errors.clear();
                    }
                });
                for e in &self.errors {
                    ui.colored_label(egui::Color32::LIGHT_RED, e);
                }
                ui.separator();
            }

            if self.media.is_empty() {
                ui.centered_and_justified(|ui| {
                    ui.label("Drop video, audio or image files here, or use Import.");
                });
                return;
            }

            egui::ScrollArea::vertical().show(ui, |ui| {
                egui::Grid::new("media")
                    .striped(true)
                    .num_columns(5)
                    .show(ui, |ui| {
                        ui.strong("File");
                        ui.strong("Duration");
                        ui.strong("Video");
                        ui.strong("Audio");
                        ui.strong("Format");
                        ui.end_row();
                        for m in &self.media {
                            ui.label(m.path.file_name().unwrap_or_default().to_string_lossy());
                            ui.label(probe::format_duration(m.duration_s));
                            ui.label(m.video.as_ref().map_or("—".into(), |v| {
                                let vfr = if v.variable_frame_rate { " VFR" } else { "" };
                                format!(
                                    "{} {}×{} {:.2} fps{vfr}",
                                    v.codec, v.width, v.height, v.fps
                                )
                            }));
                            ui.label(m.audio.as_ref().map_or("—".into(), |a| {
                                format!("{} {} Hz {}ch", a.codec, a.sample_rate, a.channels)
                            }));
                            ui.label(match m.bitrate_kbps {
                                Some(kbps) => format!("{} · {kbps} kbps", m.container),
                                None => m.container.clone(),
                            });
                            ui.end_row();
                        }
                    });
            });
        });
    }
}

fn ffmpeg_version() -> String {
    // SAFETY: av_version_info returns a static NUL-terminated string.
    let v = unsafe { std::ffi::CStr::from_ptr(ffmpeg_next::ffi::av_version_info()) };
    format!("FFmpeg {}", v.to_string_lossy())
}

use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::Instant;

use egui::{Color32, Key, Modifiers, RichText, TextureHandle, TextureOptions};

use crate::export::{self, Encoder, ExportJob, Progress, Settings, SizeMode};
use crate::model::{Clip, History, Track};
use crate::player::Player;
use crate::probe::{self, MediaInfo};
use crate::theme;
use crate::timeline::TimelineView;
use crate::updater::{self, CheckResult};

enum UpdateState {
    Disabled,
    Checking(Receiver<CheckResult>),
    UpToDate,
    /// Downloading and installing a new version; the app restarts when done.
    Installing {
        version: String,
        progress: Arc<std::sync::Mutex<updater::Progress>>,
        result: Receiver<String>,
    },
    Failed(String),
}

struct ImportResult {
    path: PathBuf,
    result: Result<MediaInfo, String>,
}

/// Output canvas: taken from the first clip added to the timeline.
#[derive(Clone, Copy)]
struct Canvas {
    width: u32,
    height: u32,
    fps: f64,
}

const RESOLUTIONS: [u32; 6] = [360, 480, 720, 1080, 1440, 2160];
const FRAME_RATES: [f64; 9] = [0.0, 23.976, 24.0, 25.0, 29.97, 30.0, 50.0, 59.94, 60.0];
const AUDIO_KBPS: [u32; 6] = [64, 96, 128, 192, 256, 320];

struct ExportDialog {
    open: bool,
    height: u32,
    /// 0.0 = same as source.
    fps: f64,
    encoder: Encoder,
    use_target: bool,
    video_mbps: f32,
    target_mb: f64,
    two_pass: bool,
    audio_kbps: u32,
    encoders: Option<Vec<Encoder>>,
    encoders_rx: Option<Receiver<Vec<Encoder>>>,
    job: Option<RunningExport>,
    last: Option<String>,
}

struct RunningExport {
    job: ExportJob,
    rx: Receiver<Progress>,
    started: Instant,
    fraction: f64,
    pass: u8,
    predicted: f64,
}

pub struct CutlineApp {
    update: UpdateState,
    media: Vec<Arc<MediaInfo>>,
    errors: Vec<String>,
    import_tx: Sender<ImportResult>,
    import_rx: Receiver<ImportResult>,
    pending_imports: usize,
    /// Files passed on the command line go straight onto the timeline.
    auto_add: Vec<PathBuf>,
    ffmpeg_version: String,

    track: Track,
    history: History,
    canvas: Option<Canvas>,
    timeline: TimelineView,
    player: Player,
    texture: Option<TextureHandle>,
    export: ExportDialog,
}

impl CutlineApp {
    pub fn new(cc: &eframe::CreationContext<'_>, open: Vec<PathBuf>) -> Self {
        let (import_tx, import_rx) = channel();
        let update = match updater::spawn_check() {
            Some(rx) => UpdateState::Checking(rx),
            None => UpdateState::Disabled,
        };
        // Probe GPU encoders in the background: a test encode takes a moment.
        let (enc_tx, enc_rx) = channel();
        std::thread::spawn(move || {
            let _ = enc_tx.send(export::available_encoders());
        });
        let mut app = Self {
            update,
            auto_add: open.clone(),
            media: Vec::new(),
            errors: Vec::new(),
            import_tx,
            import_rx,
            pending_imports: 0,
            ffmpeg_version: ffmpeg_version(),
            track: Track::default(),
            history: History::default(),
            canvas: None,
            timeline: TimelineView::default(),
            player: Player::new(cc.egui_ctx.clone()),
            texture: None,
            export: ExportDialog {
                open: false,
                height: 1080,
                fps: 0.0,
                encoder: Encoder::X264,
                use_target: false,
                video_mbps: 8.0,
                target_mb: 10.0,
                two_pass: true,
                audio_kbps: 192,
                encoders: None,
                encoders_rx: Some(enc_rx),
                job: None,
                last: None,
            },
        };
        crate::theme::apply(&cc.egui_ctx);
        app.import(open, &cc.egui_ctx);
        app
    }

    /// Probes files on background threads so the UI never blocks.
    fn import(&mut self, paths: Vec<PathBuf>, ctx: &egui::Context) {
        for path in paths {
            if path.is_dir() {
                let mut children: Vec<PathBuf> = std::fs::read_dir(&path)
                    .map(|d| {
                        d.flatten()
                            .map(|e| e.path())
                            .filter(|p| p.is_file())
                            .collect()
                    })
                    .unwrap_or_default();
                children.sort();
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
                Ok(info) => {
                    let info = Arc::new(info);
                    self.media.push(info.clone());
                    if let Some(pos) = self.auto_add.iter().position(|p| *p == info.path) {
                        self.auto_add.remove(pos);
                        self.add_to_timeline(info);
                    }
                }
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
                    // Updates install straight away, no questions asked.
                    CheckResult::Available(r) => {
                        let version = r.version.to_string();
                        let (progress, result) = updater::start_install(r);
                        UpdateState::Installing {
                            version,
                            progress,
                            result,
                        }
                    }
                    CheckResult::Failed(e) => UpdateState::Failed(e),
                };
            }
        }
        if let Some(rx) = &self.export.encoders_rx {
            if let Ok(list) = rx.try_recv() {
                // Default to the GPU encoder when there is one: it's much faster.
                if list.contains(&Encoder::AmfH264) {
                    self.export.encoder = Encoder::AmfH264;
                }
                self.export.encoders = Some(list);
                self.export.encoders_rx = None;
            }
        }
    }

    fn fps(&self) -> f64 {
        self.canvas.map_or(30.0, |c| c.fps)
    }

    fn add_to_timeline(&mut self, media: Arc<MediaInfo>) {
        if self.canvas.is_none() {
            if let Some(v) = &media.video {
                let (w, h) = (v.width.max(2), v.height.max(2));
                let fps = if media.is_image() || v.fps <= 0.0 {
                    30.0
                } else {
                    v.fps
                };
                self.canvas = Some(Canvas {
                    width: w,
                    height: h,
                    fps,
                });
                self.export.height = h.min(2160);
                self.export.video_mbps = export::suggested_kbps((w, h), fps) as f32 / 1000.0;
            }
        }
        self.history.record(&self.track);
        self.track.clips.push(Clip::new(media));
        self.timeline.selected = Some(self.track.clips.len() - 1);
    }

    fn split(&mut self) {
        let before = self.track.clone();
        if self.track.split(self.player.time(), 1.0 / self.fps()) {
            self.history.record(&before);
        }
    }

    fn delete_selected(&mut self) {
        let index = self
            .timeline
            .selected
            .or_else(|| self.track.hit(self.player.time()).map(|h| h.index));
        if let Some(i) = index {
            self.history.record(&self.track);
            self.track.remove(i);
            self.timeline.selected = None;
        }
    }

    fn handle_keys(&mut self, ctx: &egui::Context) {
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        let frame = 1.0 / self.fps();
        let t = self.player.time();
        let key = |m: Modifiers, k: Key| ctx.input_mut(|i| i.consume_key(m, k));
        let none = Modifiers::NONE;

        if key(none, Key::Space) || key(none, Key::K) {
            self.player.toggle();
        }
        if key(none, Key::L) {
            self.player.play();
        }
        if key(none, Key::J) {
            self.player.seek(t - 5.0);
        }
        if key(none, Key::S) {
            self.split();
        }
        if key(none, Key::Delete) || key(none, Key::Backspace) {
            self.delete_selected();
        }
        if key(none, Key::ArrowLeft) {
            self.player.seek(t - frame);
        }
        if key(none, Key::ArrowRight) {
            self.player.seek(t + frame);
        }
        if key(Modifiers::SHIFT, Key::ArrowLeft) {
            self.player.seek(t - 1.0);
        }
        if key(Modifiers::SHIFT, Key::ArrowRight) {
            self.player.seek(t + 1.0);
        }
        if key(none, Key::Home) {
            self.player.seek(0.0);
        }
        if key(none, Key::End) {
            self.player.seek(self.track.duration());
        }
        if key(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z) || key(Modifiers::COMMAND, Key::Y) {
            self.history.redo(&mut self.track);
        } else if key(Modifiers::COMMAND, Key::Z) {
            self.history.undo(&mut self.track);
        }
        if key(Modifiers::COMMAND, Key::E) && !self.track.clips.is_empty() {
            self.export.open = true;
        }
    }

    /// Full-window overlay while an update downloads. Blocks editing: the app
    /// restarts into the new version as soon as it finishes.
    fn update_overlay(&mut self, ctx: &egui::Context) {
        let UpdateState::Installing {
            version,
            progress,
            result,
        } = &self.update
        else {
            return;
        };
        if let Ok(err) = result.try_recv() {
            self.update =
                UpdateState::Failed(format!("couldn't update ({err}), will retry next launch"));
            return;
        }
        let p = progress.lock().unwrap().clone();
        let version = version.clone();
        let screen = ctx.content_rect();
        egui::Area::new(egui::Id::unique("update_overlay"))
            .order(egui::Order::Foreground)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (rect, _) =
                    ui.allocate_exact_size(screen.size(), egui::Sense::click_and_drag());
                ui.painter()
                    .rect_filled(rect, 0.0, theme::bg(5).gamma_multiply(0.94));
                let card = egui::Rect::from_center_size(rect.center(), egui::vec2(420.0, 150.0));
                ui.scope_builder(egui::UiBuilder::new().max_rect(card), |ui| {
                    egui::Frame::window(ui.style())
                        .inner_margin(20.0)
                        .show(ui, |ui| {
                            ui.set_width(380.0);
                            ui.label(
                                RichText::new(format!("Updating Cutline to {version}"))
                                    .size(18.0)
                                    .strong(),
                            );
                            ui.add_space(10.0);
                            let full = ui.available_width();
                            theme::progress_button(ui, "Update", Some(p.fraction()), full);
                            ui.add_space(6.0);
                            let detail = match p.stage {
                                "Downloading" => {
                                    let eta = p
                                        .eta_seconds()
                                        .map(|s| format!(" · about {} left", human_secs(s)))
                                        .unwrap_or_default();
                                    format!("{} of {}{eta}", mb(p.done as f64), mb(p.total as f64))
                                }
                                other => format!("{other}…"),
                            };
                            ui.weak(detail);
                        });
                });
            });
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
    }

    fn media_bin(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.strong("Media");
            if self.pending_imports > 0 {
                ui.spinner();
            }
        });
        if !self.errors.is_empty() {
            for e in &self.errors {
                ui.colored_label(Color32::LIGHT_RED, e);
            }
            if ui.small_button("Clear errors").clicked() {
                self.errors.clear();
            }
        }
        if self.media.is_empty() {
            ui.weak("Drop files here or use Import.");
            return;
        }
        ui.weak("Double-click to add to the timeline");
        let mut add = None;
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| {
                for m in &self.media {
                    let details = match &m.video {
                        Some(v) if m.is_image() => format!("Image · {}×{}", v.width, v.height),
                        Some(v) => format!(
                            "{} · {}×{} · {:.0} fps{}",
                            probe::format_duration(m.duration_s),
                            v.width,
                            v.height,
                            v.fps,
                            if v.variable_frame_rate { " VFR" } else { "" }
                        ),
                        None => format!("{} · audio", probe::format_duration(m.duration_s)),
                    };
                    let resp = ui
                        .add(
                            egui::Button::new(
                                RichText::new(format!("{}\n{}", m.file_name(), details)).size(12.0),
                            )
                            .wrap_mode(egui::TextWrapMode::Truncate)
                            .min_size(egui::vec2(ui.available_width(), 0.0)),
                        )
                        .on_hover_text(format!(
                            "{}\n{}{}",
                            m.path.display(),
                            m.format_label(),
                            m.bitrate_kbps
                                .map_or(String::new(), |b| format!(" · {b} kbps")),
                        ));
                    if resp.double_clicked() {
                        add = Some(m.clone());
                    }
                    resp.context_menu(|ui| {
                        if ui.button("Add to timeline").clicked() {
                            add = Some(m.clone());
                            ui.close();
                        }
                    });
                }
            });
        if let Some(m) = add {
            self.add_to_timeline(m);
        }
    }

    fn preview(&mut self, ui: &mut egui::Ui) {
        if let Some(frame) = self.player.frame.lock().unwrap().take() {
            let image = egui::ColorImage::from_rgba_unmultiplied(
                [frame.image.width, frame.image.height],
                &frame.image.pixels,
            );
            match &mut self.texture {
                Some(t) => t.set(image, TextureOptions::LINEAR),
                None => {
                    self.texture = Some(ui.ctx().load_texture(
                        "preview",
                        image,
                        TextureOptions::LINEAR,
                    ))
                }
            }
        }
        if self.track.clips.is_empty() {
            self.texture = None;
        }

        let controls_h = 36.0;
        let avail = ui.available_size() - egui::vec2(0.0, controls_h);
        let (cw, ch) = self
            .canvas
            .map_or((16.0, 9.0), |c| (c.width as f32, c.height as f32));
        let scale = (avail.x / cw).min(avail.y / ch).max(0.01);
        let canvas_size = egui::vec2(cw * scale, ch * scale);
        ui.vertical_centered(|ui| {
            let (rect, _) = ui.allocate_exact_size(canvas_size, egui::Sense::hover());
            ui.painter().rect_filled(rect, 0.0, Color32::BLACK);
            if let Some(tex) = &self.texture {
                let ts = tex.resolution_vec2();
                let s = (rect.width() / ts.x).min(rect.height() / ts.y);
                let img_rect = egui::Rect::from_center_size(rect.center(), ts * s);
                ui.painter().image(
                    tex.id(),
                    img_rect,
                    egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                    Color32::WHITE,
                );
            }
        });
        ui.horizontal(|ui| {
            let playing = self.player.clock.playing();
            if ui
                .button(if playing { "⏸ Pause" } else { "▶ Play" })
                .on_hover_text("Space")
                .clicked()
            {
                self.player.toggle();
            }
            ui.monospace(format!(
                "{} / {}",
                timecode(self.player.time(), self.fps()),
                timecode(self.track.duration(), self.fps())
            ));
        });
    }

    fn timeline_panel(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui.button("✂ Split").on_hover_text("S").clicked() {
                self.split();
            }
            if theme::hold_button(ui, "🗑 Delete", theme::danger()).changed() {
                self.delete_selected();
            }
            ui.separator();
            if ui.button("↶ Undo").on_hover_text("Ctrl+Z").clicked() {
                self.history.undo(&mut self.track);
            }
            if ui.button("↷ Redo").on_hover_text("Ctrl+Y").clicked() {
                self.history.redo(&mut self.track);
            }
            ui.separator();
            if ui
                .button("Fit")
                .on_hover_text("Zoom to fit. Ctrl+wheel zooms, wheel scrolls.")
                .clicked()
            {
                let width = ui.ctx().content_rect().width();
                self.timeline.fit(self.track.duration(), width);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let enabled = !self.track.clips.is_empty();
                if ui
                    .add_enabled(
                        enabled,
                        egui::Button::new(RichText::new("Export…").strong()),
                    )
                    .on_hover_text("Ctrl+E")
                    .clicked()
                {
                    self.export.open = true;
                }
            });
        });
        let fps = self.fps();
        let playing = self.player.clock.playing();
        let t = self.player.time();
        let out = self
            .timeline
            .show(ui, &mut self.track, &mut self.history, t, playing, fps);
        if let Some(seek) = out.seek {
            self.player.set_track(&self.track);
            self.player.seek(seek);
        }
    }

    fn poll_export(&mut self) {
        let Some(run) = &mut self.export.job else {
            return;
        };
        let mut finished = None;
        while let Ok(p) = run.rx.try_recv() {
            match p {
                Progress::Running { fraction, pass } => {
                    run.fraction = fraction;
                    run.pass = pass;
                }
                Progress::Done { path, bytes } => {
                    let diff = (bytes as f64 - run.predicted) / run.predicted.max(1.0) * 100.0;
                    finished = Some(format!(
                        "Saved {} in {:.0} s.\nActual size {}, predicted {} ({diff:+.1}%).",
                        path.display(),
                        run.started.elapsed().as_secs_f64(),
                        mb(bytes as f64),
                        mb(run.predicted),
                    ));
                    reveal(&path);
                }
                Progress::Failed(e) => finished = Some(format!("Export failed. {e}")),
                Progress::Cancelled => finished = Some("Export cancelled.".into()),
            }
        }
        if let Some(msg) = finished {
            self.export.last = Some(msg);
            self.export.job = None;
        }
    }

    fn export_window(&mut self, ctx: &egui::Context) {
        self.poll_export();
        if !self.export.open {
            return;
        }
        let canvas = self.canvas.unwrap_or(Canvas {
            width: 1920,
            height: 1080,
            fps: 30.0,
        });
        let duration = self.track.duration();
        let mut open = self.export.open;
        let mut start = false;
        let mut cancel = false;
        egui::Window::new("Export MP4")
            .open(&mut open)
            .resizable(false)
            .collapsible(false)
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(ctx.content_rect().center())
            .show(ctx, |ui| {
            let d = &mut self.export;
            let busy = d.job.is_some();
            ui.add_enabled_ui(!busy, |ui| {
                egui::Grid::new("export").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                    ui.label("Resolution");
                    egui::ComboBox::from_id_salt("res").selected_text(res_label(d.height, canvas)).show_ui(ui, |ui| {
                        for h in RESOLUTIONS {
                            ui.selectable_value(&mut d.height, h, res_label(h, canvas));
                        }
                    });
                    ui.end_row();

                    ui.label("Frame rate");
                    egui::ComboBox::from_id_salt("fps").selected_text(fps_label(d.fps, canvas.fps)).show_ui(ui, |ui| {
                        for f in FRAME_RATES {
                            ui.selectable_value(&mut d.fps, f, fps_label(f, canvas.fps));
                        }
                    });
                    ui.end_row();

                    ui.label("Encoder");
                    match &d.encoders {
                        None => {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label("Checking GPU…");
                            });
                        }
                        Some(list) => {
                            egui::ComboBox::from_id_salt("enc").selected_text(d.encoder.label()).show_ui(ui, |ui| {
                                for e in list {
                                    ui.selectable_value(&mut d.encoder, *e, e.label());
                                }
                            });
                        }
                    }
                    ui.end_row();

                    ui.label("Size");
                    theme::tabs(ui, "size_mode", &mut d.use_target, &[(false, "Bitrate"), (true, "Target file size")]);
                    ui.end_row();

                    let out_size = export::output_size((canvas.width, canvas.height), d.height);
                    let out_fps = if d.fps > 0.0 { d.fps } else { canvas.fps };
                    if d.use_target {
                        ui.label("Target");
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::DragValue::new(&mut d.target_mb).range(0.5..=50_000.0).speed(0.5).suffix(" MB"),
                            );
                            for (label, size) in [("Discord 10 MB", 10.0), ("25 MB", 25.0), ("50 MB", 50.0)] {
                                if ui.small_button(label).clicked() {
                                    d.target_mb = size;
                                }
                            }
                        });
                    } else {
                        ui.label("Video bitrate");
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::Slider::new(&mut d.video_mbps, 0.5..=100.0)
                                    .logarithmic(true)
                                    .suffix(" Mbps")
                                    .max_decimals(1),
                            );
                            let suggested = export::suggested_kbps(out_size, out_fps) as f32 / 1000.0;
                            if ui.small_button(format!("Suggested: {suggested}")).clicked() {
                                d.video_mbps = suggested;
                            }
                        });
                    }
                    ui.end_row();

                    ui.label("Audio");
                    egui::ComboBox::from_id_salt("abr").selected_text(format!("AAC {} kbps", d.audio_kbps)).show_ui(
                        ui,
                        |ui| {
                            for k in AUDIO_KBPS {
                                ui.selectable_value(&mut d.audio_kbps, k, format!("AAC {k} kbps"));
                            }
                        },
                    );
                    ui.end_row();

                    if d.encoder.supports_two_pass() {
                        ui.label("Passes");
                        ui.add(theme::toggle(&mut d.two_pass, "2-pass (accurate size, slower)"));
                        ui.end_row();
                    }
                });
            });

            ui.separator();
            let settings = d.settings(canvas.fps);
            let out_size = export::output_size((canvas.width, canvas.height), d.height);
            match settings.video_kbps(duration) {
                Some(v) => {
                    let bytes = export::estimate_bytes(v, d.audio_kbps as f64, duration);
                    let accuracy = if d.encoder.supports_two_pass() && !d.two_pass {
                        "1-pass can drift 5–10%"
                    } else {
                        "usually within 2–3%"
                    };
                    ui.label(RichText::new(format!("Estimated size: {}", mb(bytes))).strong().size(16.0));
                    ui.weak(format!(
                        "{}×{} · {:.1} Mbps video · {} long · {accuracy}",
                        out_size.0,
                        out_size.1,
                        v / 1000.0,
                        probe::format_duration(duration)
                    ));
                    let suggested = export::suggested_kbps(out_size, settings.fps) as f64;
                    if v < suggested * 0.35 {
                        ui.colored_label(
                            Color32::from_rgb(255, 190, 80),
                            "Low bitrate for this resolution. A lower resolution will look sharper.",
                        );
                    }
                }
                None => {
                    ui.colored_label(Color32::LIGHT_RED, "Target size is too small for this video's length.");
                }
            }

            ui.add_space(6.0);
            let progress = d.job.as_ref().map(|r| r.fraction as f32);
            let full = ui.available_width();
            if theme::progress_button(ui, "Export", progress, full).clicked()
                && settings.video_kbps(duration).is_some()
            {
                start = true;
            }
            if let Some(run) = &d.job {
                let elapsed = run.started.elapsed().as_secs_f64();
                let remaining = if run.fraction > 0.02 { elapsed / run.fraction - elapsed } else { f64::NAN };
                let pass = if settings.two_pass && settings.encoder.supports_two_pass() {
                    format!("Pass {} of 2 · ", run.pass)
                } else {
                    String::new()
                };
                ui.horizontal(|ui| {
                    let left = if remaining.is_finite() { format!(" · about {remaining:.0} s left") } else { String::new() };
                    ui.label(format!("{pass}{elapsed:.0} s elapsed{left}"));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if theme::hold_button(ui, "Hold to cancel", theme::danger()).changed() {
                            cancel = true;
                        }
                    });
                });
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
            }
            if let Some(msg) = &d.last {
                ui.label(msg);
            }
        });
        self.export.open = open;

        if cancel {
            if let Some(run) = &self.export.job {
                run.job.cancel();
            }
        }
        if start {
            self.start_export(ctx, canvas, duration);
        }
    }

    fn start_export(&mut self, ctx: &egui::Context, canvas: Canvas, duration: f64) {
        let first = self.track.clips.first().map(|c| c.path().clone());
        let default_name = first
            .as_ref()
            .map(|p| {
                format!(
                    "{} edit.mp4",
                    p.file_stem().unwrap_or_default().to_string_lossy()
                )
            })
            .unwrap_or_else(|| "export.mp4".into());
        let mut dialog = rfd::FileDialog::new()
            .add_filter("MP4 video", &["mp4"])
            .set_file_name(default_name);
        if let Some(dir) = first.as_ref().and_then(|p| p.parent()) {
            dialog = dialog.set_directory(dir);
        }
        let Some(mut path) = dialog.save_file() else {
            return;
        };
        if path.extension().is_none() {
            path.set_extension("mp4");
        }
        let settings = self.export.settings(canvas.fps);
        let predicted = settings.video_kbps(duration).map_or(0.0, |v| {
            export::estimate_bytes(v, settings.audio_kbps as f64, duration)
        });
        let (tx, rx) = channel();
        let job = export::start(
            self.track.clone(),
            (canvas.width, canvas.height),
            settings,
            path,
            tx,
            ctx.clone(),
        );
        self.export.last = None;
        self.export.job = Some(RunningExport {
            job,
            rx,
            started: Instant::now(),
            fraction: 0.0,
            pass: 1,
            predicted,
        });
    }
}

impl ExportDialog {
    fn settings(&self, source_fps: f64) -> Settings {
        Settings {
            height: self.height,
            fps: if self.fps > 0.0 { self.fps } else { source_fps },
            encoder: self.encoder,
            size: if self.use_target {
                SizeMode::TargetMb(self.target_mb)
            } else {
                SizeMode::Bitrate {
                    video_kbps: (self.video_mbps * 1000.0).round() as u32,
                }
            },
            two_pass: self.two_pass,
            audio_kbps: self.audio_kbps,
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
        self.handle_keys(ctx);

        egui::Panel::top("top").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.heading("Cutline");
                ui.weak(format!("v{}", updater::CURRENT_VERSION));
                ui.separator();
                let mut choice = None;
                theme::menu_button(ui, "Import ▾", |ui| {
                    if ui.button("Files…").clicked() {
                        choice = Some(false);
                    }
                    if ui.button("Whole folder…").clicked() {
                        choice = Some(true);
                    }
                    choice.is_some()
                });
                match choice {
                    Some(false) => {
                        if let Some(files) = rfd::FileDialog::new().pick_files() {
                            self.import(files, ctx);
                        }
                    }
                    Some(true) => {
                        if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                            self.import(vec![dir], ctx);
                        }
                    }
                    None => {}
                }
            });
        });

        egui::Panel::bottom("status").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.weak(&self.ffmpeg_version);
                match &self.update {
                    UpdateState::UpToDate => {
                        ui.separator();
                        ui.weak("Up to date");
                    }
                    UpdateState::Failed(e) if !e.is_empty() => {
                        ui.separator();
                        ui.weak(format!("Update: {e}"));
                    }
                    _ => {}
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.weak("Space play · S split · Del delete · ←/→ frame · Ctrl+Z undo · Ctrl+E export");
                });
            });
        });

        egui::Panel::bottom("timeline")
            .resizable(false)
            .show(ui, |ui| {
                ui.add_space(4.0);
                self.timeline_panel(ui);
            });

        egui::Panel::left("bin")
            .default_size(260.0)
            .resizable(true)
            .show(ui, |ui| {
                self.media_bin(ui);
            });

        egui::CentralPanel::default().show(ui, |ui| {
            self.preview(ui);
        });

        self.player.set_track(&self.track);
        if self
            .timeline
            .selected
            .is_some_and(|i| i >= self.track.clips.len())
        {
            self.timeline.selected = None;
        }
        self.export_window(ctx);
        self.update_overlay(ctx);
        if self.player.clock.playing() {
            ctx.request_repaint();
        }
    }
}

fn timecode(t: f64, fps: f64) -> String {
    let t = t.max(0.0);
    let frames = ((t % 1.0) * fps).floor() as u64;
    let s = t as u64;
    format!(
        "{:02}:{:02}:{:02}.{:02}",
        s / 3600,
        (s / 60) % 60,
        s % 60,
        frames
    )
}

fn res_label(h: u32, canvas: Canvas) -> String {
    let (w, hh) = export::output_size((canvas.width, canvas.height), h);
    let name = match h {
        1440 => "1440p (2K)".to_string(),
        2160 => "2160p (4K)".to_string(),
        _ => format!("{h}p"),
    };
    let source = if h == canvas.height { " · source" } else { "" };
    format!("{name} · {w}×{hh}{source}")
}

fn fps_label(f: f64, source: f64) -> String {
    if f <= 0.0 {
        format!("Source ({source:.2})")
    } else if f.fract() == 0.0 {
        format!("{f:.0}")
    } else {
        format!("{f:.3}")
    }
}

fn human_secs(s: f64) -> String {
    if s < 60.0 {
        format!("{:.0} s", s.max(1.0))
    } else {
        format!("{:.0} min {:.0} s", (s / 60.0).floor(), s % 60.0)
    }
}

fn mb(bytes: f64) -> String {
    if bytes >= 1e9 {
        format!("{:.2} GB", bytes / 1e9)
    } else {
        format!("{:.1} MB", bytes / 1e6)
    }
}

/// Opens the folder containing `path` with the file selected.
fn reveal(path: &std::path::Path) {
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("explorer")
            .arg("/select,")
            .arg(path)
            .spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = path;
    }
}

fn ffmpeg_version() -> String {
    // SAFETY: av_version_info returns a static NUL-terminated string.
    let v = unsafe { std::ffi::CStr::from_ptr(ffmpeg_next::ffi::av_version_info()) };
    format!("FFmpeg {}", v.to_string_lossy())
}

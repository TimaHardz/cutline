//! The Export window: presets, format and quality settings, range, size
//! estimate (formula or encoded samples) and progress.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{Color32, RichText};
use serde::{Deserialize, Serialize};

use crate::app::{human_secs, mb, reveal, CutlineApp};
use crate::export::{
    self, Encoder, ExportJob, Format, Job, Progress, Quality, Settings, SizeMode, Speed,
};
use crate::probe;
use crate::project::Canvas;
use crate::theme;

const RESOLUTIONS: [u32; 7] = [0, 360, 480, 720, 1080, 1440, 2160];
const GIF_RESOLUTIONS: [u32; 6] = [240, 320, 360, 480, 540, 720];
const FRAME_RATES: [f64; 9] = [0.0, 23.976, 24.0, 25.0, 29.97, 30.0, 50.0, 59.94, 60.0];
const GIF_FRAME_RATES: [f64; 6] = [10.0, 12.0, 15.0, 20.0, 25.0, 30.0];
const AUDIO_KBPS: [u32; 6] = [64, 96, 128, 192, 256, 320];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mode {
    Quality,
    Bitrate,
    Target,
}

/// Everything the user picks in the dialog; this is what presets store.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Choice {
    pub format: Format,
    /// Short side in pixels; 0 = the project's own.
    pub height: u32,
    /// 0 = the project's own.
    pub fps: f64,
    pub encoder: Encoder,
    pub speed: Speed,
    pub mode: Mode,
    pub quality: Quality,
    pub video_mbps: f32,
    pub target_mb: f64,
    pub two_pass: bool,
    pub audio_kbps: u32,
    pub gif_height: u32,
    pub gif_fps: f64,
}

impl Default for Choice {
    fn default() -> Self {
        Self {
            format: Format::Mp4,
            height: 0,
            fps: 0.0,
            encoder: Encoder::X264,
            speed: Speed::Balanced,
            mode: Mode::Quality,
            quality: Quality::High,
            video_mbps: 8.0,
            target_mb: 10.0,
            two_pass: true,
            audio_kbps: 192,
            gif_height: 480,
            gif_fps: 15.0,
        }
    }
}

impl Choice {
    pub fn settings(&self, canvas: Canvas) -> Settings {
        let short = canvas.short_side();
        match self.format {
            Format::Gif => Settings {
                format: Format::Gif,
                height: self.gif_height.min(short).max(2),
                fps: self.gif_fps.min(canvas.fps.max(1.0)),
                encoder: self.encoder,
                speed: self.speed,
                size: SizeMode::Quality(self.quality),
                two_pass: false,
                audio_kbps: 0,
            },
            Format::Mp4 => Settings {
                format: Format::Mp4,
                height: if self.height == 0 {
                    short.min(2160)
                } else {
                    self.height
                },
                fps: if self.fps > 0.0 { self.fps } else { canvas.fps },
                encoder: self.encoder,
                speed: self.speed,
                size: match self.mode {
                    Mode::Quality => SizeMode::Quality(self.quality),
                    Mode::Bitrate => SizeMode::Bitrate {
                        video_kbps: (self.video_mbps * 1000.0).round() as u32,
                    },
                    Mode::Target => SizeMode::TargetMb(self.target_mb),
                },
                two_pass: self.two_pass,
                audio_kbps: self.audio_kbps,
            },
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Preset {
    pub name: String,
    pub choice: Choice,
}

fn builtin_presets() -> Vec<Preset> {
    let base = Choice::default();
    let p = |name: &str, choice: Choice| Preset {
        name: name.into(),
        choice,
    };
    vec![
        p(
            "Discord · 10 MB",
            Choice {
                height: 720,
                fps: 30.0,
                encoder: Encoder::X264,
                mode: Mode::Target,
                target_mb: 10.0,
                two_pass: true,
                audio_kbps: 96,
                ..base.clone()
            },
        ),
        p(
            "Discord Nitro · 500 MB",
            Choice {
                height: 1080,
                encoder: Encoder::X264,
                mode: Mode::Target,
                target_mb: 500.0,
                two_pass: true,
                audio_kbps: 160,
                ..base.clone()
            },
        ),
        p(
            "YouTube · source quality",
            Choice {
                encoder: Encoder::AmfH264,
                mode: Mode::Quality,
                quality: Quality::High,
                audio_kbps: 320,
                ..base.clone()
            },
        ),
        p(
            "Shorts / TikTok · 1080p",
            Choice {
                height: 1080,
                encoder: Encoder::AmfH264,
                mode: Mode::Quality,
                quality: Quality::Good,
                audio_kbps: 192,
                ..base.clone()
            },
        ),
        p(
            "Archive · H.265 small",
            Choice {
                encoder: Encoder::AmfHevc,
                mode: Mode::Quality,
                quality: Quality::Good,
                ..base.clone()
            },
        ),
        p(
            "GIF · 480p 15 fps",
            Choice {
                format: Format::Gif,
                gif_height: 480,
                gif_fps: 15.0,
                ..base
            },
        ),
    ]
}

fn presets_path() -> Option<PathBuf> {
    crate::project::autosave_path().map(|p| p.with_file_name("presets.json"))
}

fn load_user_presets() -> Vec<Preset> {
    presets_path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn save_user_presets(list: &[Preset]) {
    if let (Some(path), Ok(json)) = (presets_path(), serde_json::to_string_pretty(list)) {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(path, json);
    }
}

/// What part of the project to export.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Range {
    All,
    Marks,
    Selection,
}

struct RunningExport {
    job: ExportJob,
    rx: Receiver<Progress>,
    started: Instant,
    fraction: f64,
    pass: u8,
    passes: u8,
    predicted: f64,
}

type EstimateRx = Receiver<Result<f64, String>>;

/// A sample-based size estimate for the current settings.
#[derive(Default)]
struct Estimate {
    key: String,
    changed: Option<Instant>,
    /// Result channel and cancel flag of the sample encode in progress.
    running: Option<(EstimateRx, Arc<AtomicBool>)>,
    result: Option<Result<f64, String>>,
}

pub struct ExportDialog {
    pub open: bool,
    pub choice: Choice,
    range: Range,
    builtin: Vec<Preset>,
    user: Vec<Preset>,
    /// Name being typed for a new preset.
    new_preset: Option<String>,
    encoders: Option<Vec<Encoder>>,
    encoders_rx: Option<Receiver<Vec<Encoder>>>,
    job: Option<RunningExport>,
    last: Option<String>,
    estimate: Estimate,
}

impl ExportDialog {
    pub fn new() -> Self {
        // Probe GPU encoders in the background: a test encode takes a moment.
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let _ = tx.send(export::available_encoders());
        });
        Self {
            open: false,
            choice: Choice::default(),
            range: Range::All,
            builtin: builtin_presets(),
            user: load_user_presets(),
            new_preset: None,
            encoders: None,
            encoders_rx: Some(rx),
            job: None,
            last: None,
            estimate: Estimate::default(),
        }
    }

    pub fn poll_encoders(&mut self) {
        if let Some(rx) = &self.encoders_rx {
            if let Ok(list) = rx.try_recv() {
                // Default to the GPU encoder when there is one: it's much faster.
                if list.contains(&Encoder::AmfH264) {
                    self.choice.encoder = Encoder::AmfH264;
                }
                self.encoders = Some(list);
                self.encoders_rx = None;
            }
        }
    }

    fn available(&self, e: Encoder) -> bool {
        self.encoders
            .as_ref()
            .map_or(e == Encoder::X264, |l| l.contains(&e))
    }

    fn apply_preset(&mut self, p: &Preset) {
        let mut c = p.choice.clone();
        if !self.available(c.encoder) {
            // GPU presets fall back to the CPU encoder of the same codec family.
            c.encoder = if c.encoder.is_hevc() && self.available(Encoder::X265) {
                Encoder::X265
            } else {
                Encoder::X264
            };
        }
        self.choice = c;
    }

    fn matching_preset(&self) -> Option<String> {
        self.builtin
            .iter()
            .chain(&self.user)
            .find(|p| {
                let mut c = p.choice.clone();
                c.encoder = self.choice.encoder; // fallbacks still count as the preset
                c == self.choice
            })
            .map(|p| p.name.clone())
    }
}

impl CutlineApp {
    /// The part of the timeline the export covers.
    fn export_timeline(&self, range: Range) -> crate::model::Timeline {
        let mut timeline = match range {
            Range::All => self.timeline.clone(),
            Range::Marks => match self.view.marks() {
                Some((a, b)) => self.timeline.slice(a, b),
                None => self.timeline.clone(),
            },
            Range::Selection => self.timeline.only(&self.view.all_selected()),
        };
        // Markers are notes for editing; they don't affect the video.
        timeline.markers.clear();
        timeline
    }

    fn export_canvas(&self) -> Canvas {
        self.canvas.unwrap_or(Canvas {
            width: 1920,
            height: 1080,
            fps: 30.0,
        })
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
                    let took = run.started.elapsed().as_secs_f64();
                    let predicted = if run.predicted > 0.0 {
                        let diff = (bytes as f64 - run.predicted) / run.predicted * 100.0;
                        format!(", predicted {} ({diff:+.1}%)", mb(run.predicted))
                    } else {
                        String::new()
                    };
                    finished = Some(format!(
                        "Saved {} in {}.\nSize {}{predicted}.",
                        path.display(),
                        human_secs(took),
                        mb(bytes as f64),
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

    /// Keeps a sample-based estimate up to date for settings whose size
    /// can't be computed from a bitrate.
    fn update_estimate(&mut self, ctx: &egui::Context, settings: &Settings, range: Range) {
        let est = &mut self.export.estimate;
        if let Some((rx, _)) = &est.running {
            if let Ok(r) = rx.try_recv() {
                est.result = Some(r);
                est.running = None;
            }
        }
        if settings.size_is_predictable() {
            return;
        }
        let timeline = self.export_timeline(range);
        let key = format!(
            "{settings:?}|{range:?}|{:?}|{}",
            self.canvas,
            serde_json::to_string(&timeline).unwrap_or_default()
        );
        let canvas = self.export_canvas().size();
        let background = self.background;
        let est = &mut self.export.estimate;
        if key != est.key {
            est.key = key;
            est.changed = Some(Instant::now());
            est.result = None;
            if let Some((_, cancel)) = est.running.take() {
                cancel.store(true, Ordering::SeqCst);
            }
        }
        // Wait for the settings to settle before encoding samples.
        if let Some(changed) = est.changed {
            if changed.elapsed() > Duration::from_millis(600) && est.running.is_none() {
                est.changed = None;
                let job = Job {
                    timeline,
                    canvas,
                    background,
                };
                let (tx, rx) = channel();
                let cancel = Arc::new(AtomicBool::new(false));
                let (s, c, ctx2) = (settings.clone(), cancel.clone(), ctx.clone());
                std::thread::spawn(move || {
                    let r = export::estimate_by_samples(&job, &s, &c);
                    let _ = tx.send(r);
                    ctx2.request_repaint();
                });
                est.running = Some((rx, cancel));
            } else {
                ctx.request_repaint_after(Duration::from_millis(200));
            }
        }
    }

    pub(crate) fn export_window(&mut self, ctx: &egui::Context) {
        self.export.poll_encoders();
        self.poll_export();
        if !self.export.open {
            if let Some((_, cancel)) = self.export.estimate.running.take() {
                cancel.store(true, Ordering::SeqCst);
            }
            self.export.estimate.key.clear();
            return;
        }
        let canvas = self.export_canvas();
        let has_marks = self.view.marks().is_some();
        let has_selection = self.view.selected.is_some();
        if (self.export.range == Range::Marks && !has_marks)
            || (self.export.range == Range::Selection && !has_selection)
        {
            self.export.range = Range::All;
        }
        let range = self.export.range;
        let duration = self.export_timeline(range).duration();
        let settings = self.export.choice.settings(canvas);
        self.update_estimate(ctx, &settings, range);

        let mut open = self.export.open;
        let mut start = false;
        let mut cancel = false;
        egui::Window::new("Export")
            .open(&mut open)
            .resizable(false)
            .collapsible(false)
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(ctx.content_rect().center())
            .show(ctx, |ui| {
                ui.set_width(460.0);
                let busy = self.export.job.is_some();
                ui.add_enabled_ui(!busy, |ui| {
                    self.export_form(ui, canvas, has_marks, has_selection)
                });

                ui.separator();
                self.estimate_line(ui, &settings, duration);

                ui.add_space(6.0);
                let d = &mut self.export;
                let progress = d.job.as_ref().map(|r| r.fraction as f32);
                let full = ui.available_width();
                let ok = duration > 0.0
                    && (!settings.size_is_predictable() || settings.video_kbps(duration).is_some());
                if theme::progress_button(ui, "Export", progress, full).clicked() && ok {
                    start = true;
                }
                if let Some(run) = &d.job {
                    let elapsed = run.started.elapsed().as_secs_f64();
                    let remaining = if run.fraction > 0.02 {
                        elapsed / run.fraction - elapsed
                    } else {
                        f64::NAN
                    };
                    let pass = if run.passes > 1 {
                        format!("Pass {} of {} · ", run.pass, run.passes)
                    } else {
                        String::new()
                    };
                    ui.horizontal(|ui| {
                        let left = if remaining.is_finite() {
                            format!(" · about {} left", human_secs(remaining))
                        } else {
                            String::new()
                        };
                        ui.label(format!("{pass}{} elapsed{left}", human_secs(elapsed)));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if theme::hold_button(ui, "Hold to cancel", theme::danger()).changed() {
                                cancel = true;
                            }
                        });
                    });
                    ui.ctx().request_repaint_after(Duration::from_millis(100));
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
            self.start_export(ctx, canvas, settings, range);
        }
    }

    fn export_form(
        &mut self,
        ui: &mut egui::Ui,
        canvas: Canvas,
        has_marks: bool,
        has_selection: bool,
    ) {
        let grid = |ui: &mut egui::Ui, id: &str, add: &mut dyn FnMut(&mut egui::Ui)| {
            egui::Grid::new(id)
                .num_columns(2)
                .spacing([12.0, 8.0])
                .min_col_width(96.0)
                .show(ui, |ui| add(ui));
        };

        // Presets.
        let current = self.export.matching_preset();
        let mut pick: Option<Preset> = None;
        let mut delete: Option<usize> = None;
        grid(ui, "export_preset", &mut |ui| {
            ui.label("Preset");
            ui.horizontal(|ui| {
                egui::ComboBox::from_id_salt("preset")
                    .width(230.0)
                    .selected_text(current.clone().unwrap_or_else(|| "Custom".into()))
                    .show_ui(ui, |ui| {
                        for p in &self.export.builtin {
                            if ui
                                .selectable_label(current.as_ref() == Some(&p.name), &p.name)
                                .clicked()
                            {
                                pick = Some(p.clone());
                            }
                        }
                        if !self.export.user.is_empty() {
                            ui.separator();
                        }
                        for (i, p) in self.export.user.iter().enumerate() {
                            ui.horizontal(|ui| {
                                if ui
                                    .selectable_label(current.as_ref() == Some(&p.name), &p.name)
                                    .clicked()
                                {
                                    pick = Some(p.clone());
                                }
                                if ui
                                    .small_button("✕")
                                    .on_hover_text("Delete preset")
                                    .clicked()
                                {
                                    delete = Some(i);
                                }
                            });
                        }
                    });
                if current.is_none()
                    && self.export.new_preset.is_none()
                    && ui.button("Save…").clicked()
                {
                    self.export.new_preset = Some(String::new());
                }
            });
            ui.end_row();
            if let Some(name) = &mut self.export.new_preset {
                ui.label("Name");
                let mut save = false;
                let mut close = false;
                ui.horizontal(|ui| {
                    let r = ui.add(
                        egui::TextEdit::singleline(name)
                            .desired_width(170.0)
                            .hint_text("My preset"),
                    );
                    r.request_focus();
                    save = (r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                        || ui.button("Save").clicked();
                    close = ui.button("Cancel").clicked();
                });
                if save && !name.trim().is_empty() {
                    let name = name.trim().to_string();
                    let choice = self.export.choice.clone();
                    self.export.user.retain(|p| p.name != name);
                    self.export.user.push(Preset { name, choice });
                    save_user_presets(&self.export.user);
                    close = true;
                }
                if close {
                    self.export.new_preset = None;
                }
                ui.end_row();
            }
        });
        if let Some(p) = pick {
            self.export.apply_preset(&p);
        }
        if let Some(i) = delete {
            self.export.user.remove(i);
            save_user_presets(&self.export.user);
        }
        ui.add_space(4.0);

        let d = &mut self.export;
        let encoders = d.encoders.clone();
        let c = &mut d.choice;
        let range = &mut d.range;
        grid(ui, "export_main", &mut |ui| {
            if has_marks || has_selection {
                ui.label("Range");
                let mut opts = vec![(Range::All, "Whole project")];
                if has_marks {
                    opts.push((Range::Marks, "In to out"));
                }
                if has_selection {
                    opts.push((Range::Selection, "Selected clips"));
                }
                theme::tabs(ui, "export_range", range, &opts);
                ui.end_row();
            }

            ui.label("Format");
            theme::tabs(
                ui,
                "export_format",
                &mut c.format,
                &[(Format::Mp4, "MP4 video"), (Format::Gif, "GIF")],
            );
            ui.end_row();

            if c.format == Format::Gif {
                ui.label("Resolution");
                egui::ComboBox::from_id_salt("gif_res")
                    .selected_text(res_label(c.gif_height, canvas))
                    .show_ui(ui, |ui| {
                        for h in GIF_RESOLUTIONS
                            .into_iter()
                            .filter(|h| *h <= canvas.short_side())
                        {
                            ui.selectable_value(&mut c.gif_height, h, res_label(h, canvas));
                        }
                    });
                ui.end_row();
                ui.label("Frame rate");
                egui::ComboBox::from_id_salt("gif_fps")
                    .selected_text(fps_label(c.gif_fps, canvas.fps))
                    .show_ui(ui, |ui| {
                        for f in GIF_FRAME_RATES {
                            ui.selectable_value(&mut c.gif_fps, f, fps_label(f, canvas.fps));
                        }
                    });
                ui.end_row();
                return;
            }

            ui.label("Resolution");
            egui::ComboBox::from_id_salt("res")
                .selected_text(res_label(c.height, canvas))
                .show_ui(ui, |ui| {
                    for h in RESOLUTIONS {
                        ui.selectable_value(&mut c.height, h, res_label(h, canvas));
                    }
                });
            ui.end_row();

            ui.label("Frame rate");
            egui::ComboBox::from_id_salt("fps")
                .selected_text(fps_label(c.fps, canvas.fps))
                .show_ui(ui, |ui| {
                    for f in FRAME_RATES {
                        ui.selectable_value(&mut c.fps, f, fps_label(f, canvas.fps));
                    }
                });
            ui.end_row();

            ui.label("Encoder");
            match &encoders {
                None => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Checking GPU…");
                    });
                }
                Some(list) => {
                    egui::ComboBox::from_id_salt("enc")
                        .width(230.0)
                        .selected_text(c.encoder.label())
                        .show_ui(ui, |ui| {
                            for e in list {
                                ui.selectable_value(&mut c.encoder, *e, e.label());
                            }
                        });
                }
            }
            ui.end_row();

            ui.label("Speed");
            let speeds: Vec<(Speed, &str)> = Speed::ALL.iter().map(|s| (*s, s.label())).collect();
            theme::tabs(ui, "export_speed", &mut c.speed, &speeds);
            ui.end_row();

            ui.label("Size");
            theme::tabs(
                ui,
                "size_mode",
                &mut c.mode,
                &[
                    (Mode::Quality, "Quality"),
                    (Mode::Bitrate, "Bitrate"),
                    (Mode::Target, "Target size"),
                ],
            );
            ui.end_row();

            let out_size = export::output_size(
                canvas.size(),
                if c.height == 0 {
                    canvas.short_side()
                } else {
                    c.height
                },
            );
            let out_fps = if c.fps > 0.0 { c.fps } else { canvas.fps };
            match c.mode {
                Mode::Quality => {
                    ui.label("Quality");
                    egui::ComboBox::from_id_salt("quality")
                        .width(230.0)
                        .selected_text(c.quality.label())
                        .show_ui(ui, |ui| {
                            for q in Quality::ALL {
                                ui.selectable_value(&mut c.quality, q, q.label());
                            }
                        });
                }
                Mode::Target => {
                    ui.label("Target");
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::DragValue::new(&mut c.target_mb)
                                .range(0.5..=50_000.0)
                                .speed(0.5)
                                .suffix(" MB"),
                        );
                        for (label, size) in [
                            ("10 MB", 10.0),
                            ("25 MB", 25.0),
                            ("50 MB", 50.0),
                            ("500 MB", 500.0),
                        ] {
                            if ui.small_button(label).clicked() {
                                c.target_mb = size;
                            }
                        }
                    });
                }
                Mode::Bitrate => {
                    ui.label("Video bitrate");
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::Slider::new(&mut c.video_mbps, 0.5..=100.0)
                                .logarithmic(true)
                                .suffix(" Mbps")
                                .max_decimals(1),
                        );
                        let suggested = export::suggested_kbps(out_size, out_fps) as f32 / 1000.0;
                        if ui.small_button(format!("Suggested: {suggested}")).clicked() {
                            c.video_mbps = suggested;
                        }
                    });
                }
            }
            ui.end_row();

            ui.label("Audio");
            egui::ComboBox::from_id_salt("abr")
                .selected_text(format!("AAC {} kbps", c.audio_kbps))
                .show_ui(ui, |ui| {
                    for k in AUDIO_KBPS {
                        ui.selectable_value(&mut c.audio_kbps, k, format!("AAC {k} kbps"));
                    }
                });
            ui.end_row();

            if c.mode != Mode::Quality && c.encoder.supports_two_pass() {
                ui.label("Passes");
                ui.add(theme::toggle(
                    &mut c.two_pass,
                    "2-pass (accurate size, slower)",
                ));
                ui.end_row();
            }
        });
    }

    fn estimate_line(&mut self, ui: &mut egui::Ui, settings: &Settings, duration: f64) {
        let canvas = self.export_canvas();
        let (ow, oh) = export::output_size(canvas.size(), settings.height);
        let shape = format!(
            "{ow}×{oh} · {} fps · {} long",
            fmt_fps(settings.fps),
            probe::format_duration(duration)
        );
        if settings.size_is_predictable() {
            match settings.video_kbps(duration) {
                Some(v) => {
                    let bytes = export::estimate_bytes(v, settings.audio_kbps as f64, duration);
                    let accuracy = if settings.encoder.supports_two_pass() && !settings.two_pass {
                        "1-pass can drift 5–10%"
                    } else {
                        "usually within 2–3%"
                    };
                    ui.label(
                        RichText::new(format!("Estimated size: {}", mb(bytes)))
                            .strong()
                            .size(16.0),
                    );
                    ui.weak(format!(
                        "{shape} · {:.1} Mbps video · {accuracy}",
                        v / 1000.0
                    ));
                    let suggested = export::suggested_kbps((ow, oh), settings.fps) as f64;
                    if v < suggested * 0.35 {
                        ui.colored_label(
                            Color32::from_rgb(255, 190, 80),
                            "Low bitrate for this resolution. A lower resolution will look sharper.",
                        );
                    }
                }
                None => {
                    ui.colored_label(
                        Color32::LIGHT_RED,
                        "Target size is too small for this length.",
                    );
                }
            }
            return;
        }
        let est = &self.export.estimate;
        match &est.result {
            Some(Ok(bytes)) => {
                ui.label(
                    RichText::new(format!("Estimated size: about {}", mb(*bytes)))
                        .strong()
                        .size(16.0),
                );
                ui.weak(format!(
                    "{shape} · measured from short test encodes of this video"
                ));
            }
            Some(Err(e)) => {
                ui.label(RichText::new("Estimated size: unknown").strong().size(16.0));
                ui.weak(format!("Couldn't encode a sample: {e}"));
            }
            None => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new("Estimating size…").strong().size(16.0));
                });
                ui.weak(format!("{shape} · encoding a few short samples"));
            }
        }
    }

    fn start_export(
        &mut self,
        ctx: &egui::Context,
        canvas: Canvas,
        settings: Settings,
        range: Range,
    ) {
        let timeline = self.export_timeline(range);
        let first = self.timeline.all_clips().next().map(|c| c.path.clone());
        let ext = settings.format.extension();
        let stem = match &self.project_path {
            Some(p) => p
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            None => first
                .as_ref()
                .map(|p| {
                    format!(
                        "{} edit",
                        p.file_stem().unwrap_or_default().to_string_lossy()
                    )
                })
                .unwrap_or_else(|| "export".into()),
        };
        let filter = match settings.format {
            Format::Mp4 => "MP4 video",
            Format::Gif => "GIF animation",
        };
        let mut dialog = rfd::FileDialog::new()
            .add_filter(filter, &[ext])
            .set_file_name(format!("{stem}.{ext}"));
        if let Some(dir) = first.as_ref().and_then(|p| p.parent()) {
            dialog = dialog.set_directory(dir);
        }
        let Some(mut path) = dialog.save_file() else {
            return;
        };
        if path.extension().is_none() {
            path.set_extension(ext);
        }
        let duration = timeline.duration();
        let predicted = match settings.video_kbps(duration) {
            Some(v) if settings.size_is_predictable() => {
                export::estimate_bytes(v, settings.audio_kbps as f64, duration)
            }
            _ => match &self.export.estimate.result {
                Some(Ok(b)) => *b,
                _ => 0.0,
            },
        };
        let passes = if settings.size_is_predictable()
            && settings.two_pass
            && settings.encoder.supports_two_pass()
        {
            2
        } else {
            1
        };
        let (tx, rx) = channel();
        let job = export::start(
            Job {
                timeline,
                canvas: canvas.size(),
                background: self.background,
            },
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
            passes,
            predicted,
        });
    }
}

fn fmt_fps(f: f64) -> String {
    if f.fract() == 0.0 {
        format!("{f:.0}")
    } else {
        format!("{f:.3}")
    }
}

fn res_label(h: u32, canvas: Canvas) -> String {
    let short = if h == 0 { canvas.short_side() } else { h };
    let (w, hh) = export::output_size(canvas.size(), short);
    let name = match short {
        1440 => "1440p (2K)".to_string(),
        2160 => "2160p (4K)".to_string(),
        _ => format!("{short}p"),
    };
    if h == 0 {
        format!("Project ({name} · {w}×{hh})")
    } else {
        format!("{name} · {w}×{hh}")
    }
}

fn fps_label(f: f64, source: f64) -> String {
    if f <= 0.0 {
        format!("Project ({})", fmt_fps(source))
    } else {
        fmt_fps(f)
    }
}

//! Window layout: top bar, media bin, preview with player controls,
//! inspector and timeline, each in its own rounded panel.

use std::path::PathBuf;
use std::sync::Arc;

use egui::{
    pos2, vec2, Align, Align2, Color32, CornerRadius, FontId, Layout, Margin, Rect, RichText,
    Sense, Stroke, StrokeKind,
};

use crate::app::CutlineApp;
use crate::probe::{self, MediaInfo};
use crate::theme;

pub const GAP: f32 = 8.0;

/// A rounded panel card.
pub fn card<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    egui::Frame::new()
        .fill(theme::bg(4))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            ui.set_min_size(ui.available_size());
            add(ui)
        })
        .inner
}

/// Panel frame: window background around the card, so cards have gaps.
pub fn gap_frame(left: f32, right: f32, top: f32, bottom: f32) -> egui::Frame {
    let m = |v: f32| v.round() as i8;
    egui::Frame::new().fill(theme::bg(5)).inner_margin(Margin {
        left: m(left),
        right: m(right),
        top: m(top),
        bottom: m(bottom),
    })
}

fn section_title(ui: &mut egui::Ui, title: &str) {
    ui.label(
        RichText::new(title)
            .size(15.0)
            .strong()
            .color(Color32::WHITE),
    );
}

/// Primary call-to-action button in the main colour.
pub fn primary_button(ui: &mut egui::Ui, label: &str, enabled: bool) -> egui::Response {
    let font = FontId::proportional(14.0);
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), font, Color32::WHITE);
    let size = galley.size() + vec2(32.0, 14.0);
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(size, sense);
    let fill = if !enabled {
        theme::bg(2)
    } else if resp.is_pointer_button_down_on() {
        theme::main_dark()
    } else if resp.hovered() {
        theme::main_light()
    } else {
        theme::main()
    };
    ui.painter().rect_filled(rect, 8.0, fill);
    let color = if enabled {
        Color32::WHITE
    } else {
        Color32::from_gray(120)
    };
    ui.painter()
        .galley(rect.center() - galley.size() / 2.0, galley, color);
    if enabled {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    }
}

/// Round icon button (used for player controls).
fn round_button(
    ui: &mut egui::Ui,
    icon: &str,
    size: f32,
    filled: bool,
    hint: &str,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(size, size), Sense::click());
    let fill = match (filled, resp.hovered()) {
        (true, true) => theme::main_light(),
        (true, false) => theme::main(),
        (false, true) => theme::bg(2),
        (false, false) => Color32::TRANSPARENT,
    };
    ui.painter().circle_filled(rect.center(), size / 2.0, fill);
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        icon,
        FontId::proportional(size * 0.42),
        if filled {
            Color32::WHITE
        } else {
            Color32::from_gray(210)
        },
    );
    resp.on_hover_text(hint)
}

impl CutlineApp {
    pub(crate) fn top_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_centered(|ui| {
            // Logo mark.
            let logo = self.logo.get_or_insert_with(|| {
                let icon = eframe::icon_data::from_png_bytes(crate::LOGO_PNG).unwrap_or_default();
                let image = egui::ColorImage::from_rgba_unmultiplied(
                    [icon.width as usize, icon.height as usize],
                    &icon.rgba,
                );
                ui.ctx()
                    .load_texture("logo", image, egui::TextureOptions::LINEAR)
            });
            ui.add(egui::Image::new((logo.id(), vec2(32.0, 32.0))));
            ui.label(
                RichText::new("Cutline")
                    .size(17.0)
                    .strong()
                    .color(Color32::WHITE),
            );
            ui.label(
                RichText::new(format!("v{}", crate::updater::CURRENT_VERSION))
                    .size(11.0)
                    .weak(),
            );

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let has_clips = !self.track.clips.is_empty();
                if primary_button(ui, "⬆  Export", has_clips)
                    .on_hover_text("Ctrl+E")
                    .clicked()
                {
                    self.export.open = true;
                }
                ui.add_space(4.0);
                let mut choice = None;
                theme::menu_button(ui, "＋ Import ▾", |ui| {
                    if ui.button("Files…").clicked() {
                        choice = Some(false);
                    }
                    if ui.button("Whole folder…").clicked() {
                        choice = Some(true);
                    }
                    choice.is_some()
                });
                self.run_import_choice(choice, ui.ctx());

                // Project title in the middle of the remaining space.
                ui.with_layout(
                    Layout::centered_and_justified(egui::Direction::LeftToRight),
                    |ui| {
                        let dur = self.track.duration();
                        let text = if has_clips {
                            format!("Untitled project  ·  {}", probe::format_duration(dur))
                        } else {
                            "Untitled project".into()
                        };
                        ui.label(
                            RichText::new(text)
                                .size(13.0)
                                .color(Color32::from_gray(190)),
                        );
                    },
                );
            });
        });
    }

    pub(crate) fn run_import_choice(&mut self, choice: Option<bool>, ctx: &egui::Context) {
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
    }

    pub(crate) fn media_bin(&mut self, ui: &mut egui::Ui) {
        for m in &self.media {
            self.thumbs.request(m);
        }
        ui.horizontal(|ui| {
            section_title(ui, "Media");
            ui.label(RichText::new(self.media.len().to_string()).weak());
            if self.pending_imports > 0 {
                ui.spinner();
            }
        });
        ui.add_space(6.0);
        if !self.media.is_empty() {
            ui.add(
                egui::TextEdit::singleline(&mut self.search)
                    .hint_text("🔍 Search")
                    .desired_width(f32::INFINITY),
            );
            ui.add_space(6.0);
        }
        if !self.errors.is_empty() {
            egui::Frame::new()
                .fill(theme::danger().gamma_multiply(0.18))
                .corner_radius(8)
                .inner_margin(8)
                .show(ui, |ui| {
                    for e in &self.errors {
                        ui.label(
                            RichText::new(e)
                                .size(12.0)
                                .color(Color32::from_rgb(255, 170, 170)),
                        );
                    }
                    if ui.small_button("Dismiss").clicked() {
                        self.errors.clear();
                    }
                });
            ui.add_space(6.0);
        }
        if self.media.is_empty() {
            self.empty_bin(ui);
            return;
        }

        let query = self.search.to_lowercase();
        let shown: Vec<Arc<MediaInfo>> = self
            .media
            .iter()
            .filter(|m| query.is_empty() || m.file_name().to_lowercase().contains(&query))
            .cloned()
            .collect();
        let mut add = None;
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| {
                let cols = if ui.available_width() > 360.0 { 3 } else { 2 };
                let w = (ui.available_width() - GAP * (cols - 1) as f32) / cols as f32;
                for row in shown.chunks(cols) {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = GAP;
                        for m in row {
                            if self.media_tile(ui, m, w) {
                                add = Some(m.clone());
                            }
                        }
                    });
                    ui.add_space(GAP);
                }
            });
        if let Some(m) = add {
            self.add_to_timeline(m);
        }
    }

    fn empty_bin(&mut self, ui: &mut egui::Ui) {
        let (rect, resp) =
            ui.allocate_exact_size(vec2(ui.available_width(), 180.0), Sense::click());
        let stroke_color = if resp.hovered() {
            theme::main()
        } else {
            theme::bg(1)
        };
        ui.painter().rect_stroke(
            rect,
            10.0,
            Stroke::new(1.5, stroke_color),
            StrokeKind::Inside,
        );
        ui.painter().text(
            rect.center() - vec2(0.0, 18.0),
            Align2::CENTER_CENTER,
            "＋",
            FontId::proportional(30.0),
            theme::main_light(),
        );
        ui.painter().text(
            rect.center() + vec2(0.0, 14.0),
            Align2::CENTER_CENTER,
            "Drop videos, audio or images",
            FontId::proportional(13.0),
            Color32::from_gray(200),
        );
        ui.painter().text(
            rect.center() + vec2(0.0, 32.0),
            Align2::CENTER_CENTER,
            "or click to browse",
            FontId::proportional(12.0),
            Color32::from_gray(130),
        );
        if resp
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
        {
            self.run_import_choice(Some(false), ui.ctx());
        }
    }

    /// One media tile. Returns true when the user asks to add it to the timeline.
    fn media_tile(&self, ui: &mut egui::Ui, m: &Arc<MediaInfo>, w: f32) -> bool {
        let thumb_h = w * 9.0 / 16.0;
        let (rect, resp) = ui.allocate_exact_size(vec2(w, thumb_h + 38.0), Sense::click());
        let thumb = Rect::from_min_size(rect.min, vec2(w, thumb_h));
        let p = ui.painter();
        p.rect_filled(thumb, 8.0, theme::bg(5));
        match self.thumbs.get(&m.path).and_then(|s| s.cover()) {
            Some(tex) => {
                let ts = tex.resolution_vec2();
                let s = (thumb.width() / ts.x).max(thumb.height() / ts.y); // cover
                let uv_w = (thumb.width() / (ts.x * s)).min(1.0);
                let uv_h = (thumb.height() / (ts.y * s)).min(1.0);
                let uv = Rect::from_center_size(pos2(0.5, 0.5), vec2(uv_w, uv_h));
                egui::Image::new((tex.id(), thumb.size()))
                    .uv(uv)
                    .corner_radius(8)
                    .paint_at(ui, thumb);
            }
            None => {
                let icon = if m.video.is_none() {
                    "🎵"
                } else if m.is_image() {
                    "🖼"
                } else {
                    "🎬"
                };
                p.text(
                    thumb.center(),
                    Align2::CENTER_CENTER,
                    icon,
                    FontId::proportional(22.0),
                    Color32::from_gray(110),
                );
            }
        }
        // Duration badge.
        if !m.is_image() {
            let text = probe::format_duration(m.duration_s);
            let text = text.split('.').next().unwrap_or("").to_string();
            let g = p.layout_no_wrap(text, FontId::proportional(11.0), Color32::WHITE);
            let badge = Rect::from_min_size(
                thumb.right_bottom() - g.size() - vec2(12.0, 10.0),
                g.size() + vec2(8.0, 4.0),
            );
            p.rect_filled(badge, 4.0, Color32::from_black_alpha(170));
            p.galley(badge.min + vec2(4.0, 2.0), g, Color32::WHITE);
        }
        let hovered = resp.hovered();
        p.rect_stroke(
            thumb,
            8.0,
            Stroke::new(
                if hovered { 2.0 } else { 1.0 },
                if hovered { theme::main() } else { theme::bg(3) },
            ),
            StrokeKind::Inside,
        );
        // "+" add button on hover.
        let mut add = resp.double_clicked();
        if hovered {
            let c = thumb.right_top() + vec2(-16.0, 16.0);
            let plus = Rect::from_center_size(c, vec2(24.0, 24.0));
            p.circle_filled(c, 12.0, theme::main());
            p.text(
                c,
                Align2::CENTER_CENTER,
                "+",
                FontId::proportional(18.0),
                Color32::WHITE,
            );
            if resp.clicked()
                && resp
                    .interact_pointer_pos()
                    .is_some_and(|pos| plus.contains(pos))
            {
                add = true;
            }
        }
        // Name and details.
        let name_rect = Rect::from_min_size(
            pos2(rect.left() + 2.0, thumb.bottom() + 4.0),
            vec2(w - 4.0, 16.0),
        );
        p.with_clip_rect(name_rect).text(
            name_rect.left_top(),
            Align2::LEFT_TOP,
            m.file_name(),
            FontId::proportional(12.0),
            Color32::from_gray(225),
        );
        let details = match &m.video {
            Some(v) if m.is_image() => format!("Image · {}×{}", v.width, v.height),
            Some(v) => format!(
                "{}p · {:.0} fps{}",
                v.height,
                v.fps,
                if v.variable_frame_rate { " · VFR" } else { "" }
            ),
            None => m.audio.as_ref().map_or("Audio".into(), |a| {
                format!("Audio · {} kHz", a.sample_rate / 1000)
            }),
        };
        p.text(
            pos2(rect.left() + 2.0, thumb.bottom() + 21.0),
            Align2::LEFT_TOP,
            details,
            FontId::proportional(11.0),
            Color32::from_gray(130),
        );
        resp.on_hover_text(format!(
            "{}\nDouble-click or + to add to the timeline",
            m.path.display()
        ));
        add
    }

    pub(crate) fn preview(&mut self, ui: &mut egui::Ui) {
        self.upload_preview_frame(ui.ctx());
        let controls_h = 56.0;
        let avail = ui.available_size() - vec2(0.0, controls_h);
        let (cw, ch) = self
            .canvas
            .map_or((16.0, 9.0), |c| (c.width as f32, c.height as f32));
        let scale = (avail.x / cw).min(avail.y / ch).max(0.01);
        let canvas_size = vec2(cw * scale, ch * scale);
        let area = Rect::from_min_size(ui.cursor().min, avail);
        let rect = Rect::from_center_size(area.center(), canvas_size);
        ui.allocate_rect(area, Sense::hover());
        let p = ui.painter();
        p.rect_filled(rect, 6.0, Color32::BLACK);
        match &self.texture {
            Some(tex) => {
                let ts = tex.resolution_vec2();
                let s = (rect.width() / ts.x).min(rect.height() / ts.y);
                let img = Rect::from_center_size(rect.center(), ts * s);
                p.image(
                    tex.id(),
                    img,
                    Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                    Color32::WHITE,
                );
            }
            None => {
                p.text(
                    rect.center(),
                    Align2::CENTER_CENTER,
                    "Preview",
                    FontId::proportional(14.0),
                    Color32::from_gray(70),
                );
            }
        }

        // Player bar.
        ui.add_space(8.0);
        let bar = ui
            .allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::hover())
            .0;
        let fps = self.fps();
        let t = self.player.time();
        let p = ui.painter();
        p.text(
            bar.left_center(),
            Align2::LEFT_CENTER,
            timecode(t, fps),
            FontId::monospace(14.0),
            theme::main_light(),
        );
        p.text(
            bar.left_center() + vec2(112.0, 0.0),
            Align2::LEFT_CENTER,
            format!("/ {}", timecode(self.track.duration(), fps)),
            FontId::monospace(12.0),
            Color32::from_gray(120),
        );
        if let Some(c) = self.canvas {
            p.text(
                bar.right_center(),
                Align2::RIGHT_CENTER,
                format!("{}×{} · {:.0} fps", c.width, c.height, c.fps),
                FontId::proportional(12.0),
                Color32::from_gray(120),
            );
        }
        let controls = Rect::from_center_size(bar.center(), vec2(5.0 * 40.0, 44.0));
        let mut seek = None;
        ui.scope_builder(
            egui::UiBuilder::new()
                .max_rect(controls)
                .layout(Layout::left_to_right(Align::Center)),
            |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if round_button(ui, "⏮", 32.0, false, "Go to start (Home)").clicked() {
                    seek = Some(0.0);
                }
                if round_button(ui, "◀", 32.0, false, "Previous frame (←)").clicked() {
                    seek = Some(t - 1.0 / fps);
                }
                let playing = self.player.clock.playing();
                if round_button(
                    ui,
                    if playing { "⏸" } else { "▶" },
                    44.0,
                    true,
                    "Play / pause (Space)",
                )
                .clicked()
                {
                    self.player.toggle();
                }
                if round_button(ui, "▶", 32.0, false, "Next frame (→)").clicked() {
                    seek = Some(t + 1.0 / fps);
                }
                if round_button(ui, "⏭", 32.0, false, "Go to end (End)").clicked() {
                    seek = Some(self.track.duration());
                }
            },
        );
        if let Some(s) = seek {
            self.player.seek(s);
        }
    }

    pub(crate) fn inspector(&mut self, ui: &mut egui::Ui) {
        let selected = self
            .timeline
            .selected
            .and_then(|i| self.track.clips.get(i).cloned());
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| {
                match selected {
                    Some(clip) => {
                        section_title(ui, "Clip");
                        ui.add_space(8.0);
                        if let Some(tex) =
                            self.thumbs.get(clip.path()).and_then(|s| s.at(clip.src_in))
                        {
                            let w = ui.available_width();
                            let ts = tex.resolution_vec2();
                            ui.add(
                                egui::Image::new((tex.id(), vec2(w, w * ts.y / ts.x)))
                                    .corner_radius(8),
                            );
                            ui.add_space(8.0);
                        }
                        ui.label(RichText::new(clip.media.file_name()).strong());
                        ui.add_space(6.0);
                        let m = &clip.media;
                        let mut rows = vec![
                            ("Duration", probe::format_duration(clip.duration())),
                            ("In", probe::format_duration(clip.src_in)),
                            ("Out", probe::format_duration(clip.src_out)),
                        ];
                        if let Some(v) = &m.video {
                            rows.push(("Size", format!("{}×{}", v.width, v.height)));
                            if !m.is_image() {
                                rows.push((
                                    "Frame rate",
                                    format!(
                                        "{:.2} fps{}",
                                        v.fps,
                                        if v.variable_frame_rate { " (VFR)" } else { "" }
                                    ),
                                ));
                                rows.push(("Video", v.codec.to_uppercase()));
                            }
                        }
                        if let Some(a) = &m.audio {
                            rows.push((
                                "Audio",
                                format!(
                                    "{} · {} Hz · {}ch",
                                    a.codec.to_uppercase(),
                                    a.sample_rate,
                                    a.channels
                                ),
                            ));
                        }
                        if let Some(b) = m.bitrate_kbps {
                            rows.push(("Bitrate", format!("{:.1} Mbps", b as f64 / 1000.0)));
                        }
                        rows.push(("Format", m.format_label()));
                        info_grid(ui, "clip_info", &rows);
                    }
                    None => {
                        section_title(ui, "Project");
                        ui.add_space(8.0);
                        let rows = match self.canvas {
                            Some(c) => vec![
                                ("Canvas", format!("{}×{}", c.width, c.height)),
                                ("Frame rate", format!("{:.2} fps", c.fps)),
                                ("Duration", probe::format_duration(self.track.duration())),
                                ("Clips", self.track.clips.len().to_string()),
                            ],
                            None => vec![("Canvas", "Set by the first clip".into())],
                        };
                        info_grid(ui, "project_info", &rows);
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new("Select a clip on the timeline to see its details.")
                                .size(12.0)
                                .weak(),
                        );
                    }
                }
                ui.add_space(16.0);
                section_title(ui, "Shortcuts");
                ui.add_space(6.0);
                for (keys, what) in [
                    ("Space", "Play / pause"),
                    ("S", "Split at playhead"),
                    ("Del", "Delete clip"),
                    ("← →", "Step one frame"),
                    ("Shift ← →", "Step one second"),
                    ("J  L", "Back 5 s / play"),
                    ("Ctrl Z / Y", "Undo / redo"),
                    ("Ctrl E", "Export"),
                    ("Ctrl wheel", "Zoom timeline"),
                ] {
                    ui.horizontal(|ui| {
                        key_chip(ui, keys);
                        ui.label(
                            RichText::new(what)
                                .size(12.0)
                                .color(Color32::from_gray(170)),
                        );
                    });
                }
                ui.add_space(16.0);
                let status = match &self.update {
                    crate::app::UpdateState::UpToDate => "Up to date".to_string(),
                    crate::app::UpdateState::Failed(e) => format!("Update: {e}"),
                    crate::app::UpdateState::Checking(_) => "Checking for updates…".into(),
                    _ => String::new(),
                };
                ui.label(
                    RichText::new(format!("{}\n{status}", self.ffmpeg_version))
                        .size(11.0)
                        .color(Color32::from_gray(100)),
                );
            });
    }

    pub(crate) fn timeline_panel(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            if ui.button("↶").on_hover_text("Undo (Ctrl+Z)").clicked() {
                self.history.undo(&mut self.track);
            }
            if ui.button("↷").on_hover_text("Redo (Ctrl+Y)").clicked() {
                self.history.redo(&mut self.track);
            }
            ui.separator();
            if ui
                .button("✂ Split")
                .on_hover_text("Split at the playhead (S)")
                .clicked()
            {
                self.split();
            }
            if theme::hold_button(ui, "🗑 Delete", theme::danger()).changed() {
                self.delete_selected();
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .button("Fit")
                    .on_hover_text("Show the whole timeline")
                    .clicked()
                {
                    let width = ui.ctx().content_rect().width() - 60.0;
                    self.timeline.fit(self.track.duration(), width);
                }
                ui.add(
                    egui::Slider::new(&mut self.timeline.zoom, 0.5..=600.0)
                        .logarithmic(true)
                        .show_value(false)
                        .trailing_fill(true),
                )
                .on_hover_text("Zoom (Ctrl+mouse wheel)");
                ui.label(RichText::new("🔍").color(Color32::from_gray(150)));
            });
        });
        ui.add_space(6.0);
        let fps = self.fps();
        let playing = self.player.clock.playing();
        let t = self.player.time();
        let out = self.timeline.show(
            ui,
            &mut self.track,
            &mut self.history,
            t,
            playing,
            fps,
            &self.thumbs,
        );
        if let Some(seek) = out.seek {
            self.player.set_track(&self.track);
            self.player.seek(seek);
        }
    }

    pub(crate) fn handle_drops(&mut self, ctx: &egui::Context) {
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
        // Highlight the window while files hover over it.
        if ctx.input(|i| !i.raw.hovered_files.is_empty()) {
            let screen = ctx.content_rect();
            let painter = ctx.layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                egui::Id::unique("drop"),
            ));
            painter.rect_filled(screen, 0.0, theme::main().gamma_multiply(0.15));
            painter.rect_stroke(
                screen.shrink(6.0),
                12.0,
                Stroke::new(3.0, theme::main()),
                StrokeKind::Inside,
            );
            painter.text(
                screen.center(),
                Align2::CENTER_CENTER,
                "Drop to import",
                FontId::proportional(24.0),
                Color32::WHITE,
            );
        }
    }
}

fn info_grid(ui: &mut egui::Ui, id: &str, rows: &[(&str, String)]) {
    egui::Grid::new(id)
        .num_columns(2)
        .spacing([12.0, 6.0])
        .show(ui, |ui| {
            for (k, v) in rows {
                ui.label(RichText::new(*k).size(12.0).color(Color32::from_gray(130)));
                ui.label(RichText::new(v).size(12.0).color(Color32::from_gray(225)));
                ui.end_row();
            }
        });
}

fn key_chip(ui: &mut egui::Ui, keys: &str) {
    let g = ui
        .painter()
        .layout_no_wrap(keys.to_string(), FontId::monospace(11.0), Color32::WHITE);
    let (rect, _) = ui.allocate_exact_size(vec2(86.0, g.size().y + 6.0), Sense::hover());
    let chip = Rect::from_min_size(rect.min, g.size() + vec2(10.0, 6.0));
    ui.painter().rect_filled(chip, 4.0, theme::bg(2));
    ui.painter()
        .galley(chip.min + vec2(5.0, 3.0), g, Color32::from_gray(220));
}

pub fn timecode(t: f64, fps: f64) -> String {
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

//! Window layout: top bar, media bin, preview with player controls,
//! inspector and timeline, each in its own rounded panel.

use std::path::PathBuf;
use std::sync::Arc;

use egui::{
    pos2, vec2, Align, Align2, Color32, CornerRadius, FontId, Layout, Margin, Rect, RichText,
    Sense, Stroke, StrokeKind,
};

use crate::app::CutlineApp;
use crate::model::{AlignTo, ClipRef, Timeline, TrackKind};
use crate::probe::{self, MediaInfo};
use crate::theme;

pub const GAP: f32 = 8.0;

/// Small pills in the gaps between panels, showing they can be dragged.
pub fn paint_grips(ctx: &egui::Context, timeline: Rect, bin: Rect, inspector: Rect) {
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Middle,
        egui::Id::unique("panel_grips"),
    ));
    let pointer = ctx.pointer_hover_pos();
    let near = |r: Rect| pointer.is_some_and(|p| r.expand(6.0).contains(p));
    let color = |r: Rect| {
        if near(r) {
            theme::main_light()
        } else {
            theme::bg(1)
        }
    };
    // Horizontal pill above the timeline, centred on the preview column.
    let mid_x = (bin.right() + inspector.left()) / 2.0;
    let top = Rect::from_center_size(pos2(mid_x, timeline.top() - GAP / 2.0), vec2(36.0, 4.0));
    painter.rect_filled(top, 2.0, color(top));
    let y = (bin.top() + timeline.top()) / 2.0;
    for x in [bin.right() + GAP / 2.0, inspector.left() - GAP / 2.0] {
        let r = Rect::from_center_size(pos2(x, y), vec2(4.0, 36.0));
        painter.rect_filled(r, 2.0, color(r));
    }
}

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

/// Player control icons, drawn as shapes so they look the same on every system.
#[derive(Clone, Copy)]
enum Icon {
    Play,
    Pause,
    StepBack,
    StepForward,
    ToStart,
    ToEnd,
    Scissors,
    Undo,
    Redo,
    Marker,
}

fn paint_icon(p: &egui::Painter, c: egui::Pos2, icon: Icon, s: f32, color: Color32) {
    use egui::epaint::PathShape;
    // Triangle pointing right (dir = 1) or left (dir = -1), centred on `at`.
    let tri = |at: egui::Pos2, w: f32, h: f32, dir: f32| {
        let pts = vec![
            pos2(at.x - dir * w / 2.0, at.y - h / 2.0),
            pos2(at.x + dir * w / 2.0, at.y),
            pos2(at.x - dir * w / 2.0, at.y + h / 2.0),
        ];
        p.add(PathShape::convex_polygon(pts, color, Stroke::NONE));
    };
    let bar = |x: f32, w: f32, h: f32| {
        p.rect_filled(Rect::from_center_size(pos2(x, c.y), vec2(w, h)), 1.0, color);
    };
    match icon {
        // Nudged right: a centred triangle looks left-heavy.
        Icon::Play => tri(c + vec2(s * 0.08, 0.0), s * 0.8, s, 1.0),
        Icon::Pause => {
            bar(c.x - s * 0.22, s * 0.26, s);
            bar(c.x + s * 0.22, s * 0.26, s);
        }
        Icon::StepBack => tri(c, s * 0.75, s, -1.0),
        Icon::StepForward => tri(c, s * 0.75, s, 1.0),
        Icon::ToStart | Icon::ToEnd => {
            let dir = if matches!(icon, Icon::ToEnd) {
                1.0
            } else {
                -1.0
            };
            let w = s * 0.5;
            tri(c + vec2(-dir * w * 0.45, 0.0), w, s * 0.8, dir);
            tri(c + vec2(dir * w * 0.45, 0.0), w, s * 0.8, dir);
            bar(c.x + dir * (w * 0.95 + s * 0.06), s * 0.12, s * 0.8);
        }
        Icon::Scissors => {
            let line = Stroke::new((s * 0.11).max(1.3), color);
            let r = s * 0.17;
            let top = c + vec2(-s * 0.32, -s * 0.26);
            let bottom = c + vec2(-s * 0.32, s * 0.26);
            p.circle_stroke(top, r, line);
            p.circle_stroke(bottom, r, line);
            // Blades cross just right of the handles.
            p.line_segment(
                [top + vec2(r * 0.8, r * 0.6), c + vec2(s * 0.5, s * 0.22)],
                line,
            );
            p.line_segment(
                [
                    bottom + vec2(r * 0.8, -r * 0.6),
                    c + vec2(s * 0.5, -s * 0.22),
                ],
                line,
            );
        }
        Icon::Marker => {
            // A flag on a pole.
            let pole = Stroke::new((s * 0.12).max(1.4), color);
            let x = c.x - s * 0.34;
            p.line_segment([pos2(x, c.y - s * 0.5), pos2(x, c.y + s * 0.5)], pole);
            let flag = vec![
                pos2(x, c.y - s * 0.48),
                pos2(c.x + s * 0.48, c.y - s * 0.16),
                pos2(x, c.y + s * 0.16),
            ];
            p.add(PathShape::convex_polygon(flag, color, Stroke::NONE));
        }
        Icon::Undo | Icon::Redo => {
            let dir = if matches!(icon, Icon::Redo) {
                -1.0
            } else {
                1.0
            };
            let line = Stroke::new((s * 0.12).max(1.4), color);
            let r = s * 0.36;
            let centre = c + vec2(0.0, s * 0.1);
            // An arc over the top, ending in an arrow head on the left (undo) or right (redo).
            let pts: Vec<egui::Pos2> = (0..=12)
                .map(|i| {
                    let a = std::f32::consts::PI * (i as f32 / 12.0);
                    pos2(centre.x - dir * r * a.cos(), centre.y - r * a.sin() * 0.9)
                })
                .collect();
            let tip = pts[0];
            p.add(egui::Shape::line(pts, line));
            let head = vec![
                tip + vec2(-dir * s * 0.2, -s * 0.05),
                tip + vec2(dir * s * 0.2, -s * 0.05),
                tip + vec2(0.0, s * 0.25),
            ];
            p.add(PathShape::convex_polygon(head, color, Stroke::NONE));
        }
    }
}

/// A drag of the selected clip's frame in the preview.
#[derive(Clone)]
struct FrameDrag {
    /// Edges being dragged: bits for left, top, right, bottom; 0 = move.
    grab: u8,
    from: egui::Pos2,
    /// The clip as it was when the drag started.
    clip: crate::model::Clip,
}

fn resize_cursor(grab: u8) -> egui::CursorIcon {
    match grab {
        0 => egui::CursorIcon::Move,
        1 | 4 => egui::CursorIcon::ResizeHorizontal,
        2 | 8 => egui::CursorIcon::ResizeVertical,
        3 | 12 => egui::CursorIcon::ResizeNwSe,
        _ => egui::CursorIcon::ResizeNeSw,
    }
}

/// Which edges of a frame the pointer is on (bits as in `FrameDrag`).
fn frame_grab(r: Rect, p: egui::Pos2) -> u8 {
    const OUT: f32 = 8.0;
    if !r.expand(OUT).contains(p) {
        return 0;
    }
    // Small frames keep room in the middle for moving them.
    let (ix, iy) = (OUT.min(r.width() / 4.0), OUT.min(r.height() / 4.0));
    let mut g = 0;
    if p.x < r.left() + ix {
        g |= 1;
    } else if p.x > r.right() - ix {
        g |= 4;
    }
    if p.y < r.top() + iy {
        g |= 2;
    } else if p.y > r.bottom() - iy {
        g |= 8;
    }
    g
}

/// The frame (x, y, w, h) after dragging the `grab` edges of `start` by `by`
/// canvas pixels. Corners keep the proportions unless `free`. Dragged edges
/// within `snap` of a canvas side or centre line stick to it.
fn drag_frame(
    start: [f32; 4],
    grab: u8,
    by: egui::Vec2,
    canvas: (u32, u32),
    snap: f32,
    free: bool,
) -> [f32; 4] {
    const MIN: f32 = 8.0;
    let size = [canvas.0 as f32, canvas.1 as f32];
    let by = [by.x, by.y];
    // How far to nudge the closest of `(position, line)` onto its line.
    let nudge = |pairs: &[(f32, f32)]| {
        pairs
            .iter()
            .map(|(at, line)| line - at)
            .filter(|d| d.abs() < snap)
            .min_by(|a, b| a.abs().total_cmp(&b.abs()))
    };
    let mut out = start;
    if grab == 0 {
        for i in 0..2 {
            let (at, len, c) = (start[i] + by[i], start[i + 2], size[i]);
            let lines = [(at, 0.0), (at + len / 2.0, c / 2.0), (at + len, c)];
            out[i] = at + nudge(&lines).unwrap_or(0.0);
        }
        return out;
    }
    // New length along each dragged axis.
    let mut len = [None; 2];
    let mut snapped = [false; 2];
    for i in 0..2 {
        let (low, high) = (grab & (1 << i) != 0, grab & (4 << i) != 0);
        if !low && !high {
            continue;
        }
        let edge = if low {
            start[i]
        } else {
            start[i] + start[i + 2]
        } + by[i];
        let stick = nudge(&[(edge, 0.0), (edge, size[i] / 2.0), (edge, size[i])]);
        snapped[i] = stick.is_some();
        let edge = edge + stick.unwrap_or(0.0);
        let l = if low {
            start[i] + start[i + 2] - edge
        } else {
            edge - start[i]
        };
        len[i] = Some(l.max(MIN));
    }
    if let ([Some(w), Some(h)], false) = (len, free) {
        let (w0, h0) = (start[2], start[3]);
        let k = match snapped {
            [true, _] => w / w0,
            [_, true] => h / h0,
            // The point on the diagonal nearest to the pointer.
            _ => (w * w0 + h * h0) / (w0 * w0 + h0 * h0),
        };
        let k = k.max(MIN / w0.min(h0).max(MIN));
        len = [Some(w0 * k), Some(h0 * k)];
    }
    for i in 0..2 {
        if let Some(l) = len[i] {
            if grab & (1 << i) != 0 {
                out[i] = start[i] + start[i + 2] - l;
            }
            out[i + 2] = l;
        }
    }
    out
}

/// Small square button that lines the clip up with a canvas side or middle.
fn align_button(ui: &mut egui::Ui, to: AlignTo) -> egui::Response {
    let (hint, across, pos) = match to {
        AlignTo::Left => ("Align left", true, -1.0),
        AlignTo::CenterX => ("Center horizontally", true, 0.0),
        AlignTo::Right => ("Align right", true, 1.0),
        AlignTo::Top => ("Align top", false, -1.0),
        AlignTo::CenterY => ("Center vertically", false, 0.0),
        AlignTo::Bottom => ("Align bottom", false, 1.0),
    };
    let (rect, resp) = ui.allocate_exact_size(vec2(26.0, 24.0), Sense::click());
    let hot = ui.is_enabled() && resp.hovered();
    let p = ui.painter();
    p.rect_filled(rect, 6.0, theme::bg(if hot { 2 } else { 3 }));
    let color = Color32::from_gray(if ui.is_enabled() { 220 } else { 110 });
    // A line for the canvas side and two bars lined up with it.
    let turn = |along: f32, side: f32| {
        rect.center()
            + if across {
                vec2(along, side)
            } else {
                vec2(side, along)
            }
    };
    let line = pos * 6.5;
    p.line_segment([turn(line, -7.0), turn(line, 7.0)], Stroke::new(1.5, color));
    for (len, side) in [(10.0, -3.0), (6.0, 3.0)] {
        let mid = line - pos * (2.0 + len / 2.0);
        let bar = Rect::from_two_pos(
            turn(mid - len / 2.0, side - 1.75),
            turn(mid + len / 2.0, side + 1.75),
        );
        p.rect_filled(bar, 1.0, color);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(hint)
}

/// Toolbar button with a drawn icon and an optional label.
fn tool_button(ui: &mut egui::Ui, icon: Icon, label: &str, hint: &str) -> egui::Response {
    let font = FontId::proportional(13.5);
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), font, Color32::from_gray(220));
    let icon_w = 14.0;
    let gap = if label.is_empty() { 0.0 } else { 6.0 };
    let size = vec2(icon_w + gap + galley.size().x + 20.0, 26.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let fill = if resp.is_pointer_button_down_on() {
        theme::bg(1)
    } else if resp.hovered() {
        theme::bg(2)
    } else {
        theme::bg(3)
    };
    ui.painter().rect_filled(rect, 6.0, fill);
    let ic = pos2(rect.left() + 10.0 + icon_w / 2.0, rect.center().y);
    paint_icon(ui.painter(), ic, icon, icon_w, Color32::from_gray(220));
    ui.painter().galley(
        pos2(
            rect.left() + 10.0 + icon_w + gap,
            rect.center().y - galley.size().y / 2.0,
        ),
        galley,
        Color32::from_gray(220),
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(hint)
}

/// Round icon button (used for player controls).
fn round_button(
    ui: &mut egui::Ui,
    icon: Icon,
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
    let (glyph, color) = if filled {
        (size * 0.36, Color32::WHITE)
    } else {
        (size * 0.34, Color32::from_gray(200))
    };
    paint_icon(ui.painter(), rect.center(), icon, glyph, color);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(hint)
}

impl CutlineApp {
    pub(crate) fn top_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_centered(|ui| {
            ui.add_space(2.0);
            #[derive(Clone, Copy, PartialEq)]
            enum Pick {
                New,
                Open,
                Save,
                SaveAs,
                Shortcuts,
            }
            let mut pick = None;
            theme::menu_button(ui, "Project ▾", |ui| {
                use crate::shortcuts::Action;
                let keys = |a: Action| self.shortcuts.text(a);
                let items = [
                    (Pick::New, "New project", String::new()),
                    (Pick::Open, "Open…", keys(Action::Open)),
                    (Pick::Save, "Save", keys(Action::Save)),
                    (Pick::SaveAs, "Save as…", keys(Action::SaveAs)),
                    (Pick::Shortcuts, "Keyboard shortcuts…", String::new()),
                ];
                for (p, label, keys) in items {
                    if p == Pick::Shortcuts {
                        ui.separator();
                    }
                    if ui
                        .add(egui::Button::new(label).shortcut_text(keys))
                        .clicked()
                    {
                        pick = Some(p);
                    }
                }
                pick.is_some()
            });
            match pick {
                Some(Pick::New) => self.new_project(),
                Some(Pick::Open) => self.open_project_dialog(ui.ctx()),
                Some(Pick::Save) => self.save(false),
                Some(Pick::SaveAs) => self.save(true),
                Some(Pick::Shortcuts) => self.shortcuts_open = true,
                None => {}
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let has_clips = !self.timeline.is_empty();
                if primary_button(ui, "Export", has_clips)
                    .on_hover_text("Ctrl+E")
                    .clicked()
                {
                    self.export.open = true;
                }

                // Project title in the middle of the remaining space.
                ui.with_layout(
                    Layout::centered_and_justified(egui::Direction::LeftToRight),
                    |ui| {
                        let mut text = self.project_title();
                        if has_clips {
                            text += &format!(
                                "  ·  {}",
                                probe::format_duration(self.timeline.duration())
                            );
                        }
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
            if self.quality.uses_proxies() {
                self.proxies.request(m);
            }
        }
        ui.horizontal(|ui| {
            section_title(ui, "Media");
            ui.label(RichText::new(self.media.len().to_string()).weak());
            if self.pending_imports > 0 {
                ui.spinner();
            }
        });
        ui.add_space(6.0);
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
        let media = self.media.clone();
        let additive = ui.input(|i| i.modifiers.ctrl || i.modifiers.shift || i.modifiers.command);
        let mut add: Vec<Arc<MediaInfo>> = Vec::new();
        let mut import = false;
        let mut add_text = false;
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| {
                let cols = if ui.available_width() > 360.0 { 3 } else { 2 };
                let w = (ui.available_width() - GAP * (cols - 1) as f32) / cols as f32;
                let tile_h = w * 9.0 / 16.0 + 38.0;
                let count = media.len() + 2; // the import and text tiles come first
                let rows = count.div_ceil(cols);
                let content = Rect::from_min_size(
                    ui.cursor().min,
                    vec2(
                        ui.available_width(),
                        (rows as f32 * (tile_h + GAP)).max(ui.available_height()),
                    ),
                );
                // Empty space behind the tiles: drag there to select a group.
                let bg = ui.interact(
                    content,
                    ui.scope_id().with("bin_bg"),
                    Sense::click_and_drag(),
                );
                let mut tiles: Vec<(std::path::PathBuf, Rect)> = Vec::new();
                // None = Import tile, Some(None) = Text tile.
                let items: Vec<Option<Option<&Arc<MediaInfo>>>> = [None, Some(None)]
                    .into_iter()
                    .chain(media.iter().map(|m| Some(Some(m))))
                    .collect();
                for row in items.chunks(cols) {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = GAP;
                        for item in row {
                            match item {
                                None => {
                                    import |= action_tile(
                                        ui,
                                        w,
                                        tile_h,
                                        "+",
                                        "Import",
                                        "Video, audio, images",
                                    )
                                    .on_hover_text("Import files")
                                    .clicked()
                                }
                                Some(None) => {
                                    add_text |= action_tile(
                                        ui,
                                        w,
                                        tile_h,
                                        "T",
                                        "Text",
                                        "Titles and captions",
                                    )
                                    .on_hover_text("Add text at the playhead")
                                    .clicked()
                                }
                                Some(Some(m)) => {
                                    let (rect, wants_add) = self.media_tile(ui, m, w, additive);
                                    tiles.push((m.path.clone(), rect));
                                    if wants_add {
                                        add = self.bin_group(m);
                                    }
                                }
                            }
                        }
                    });
                    ui.add_space(GAP);
                }
                if media.is_empty() {
                    ui.label(
                        RichText::new("Drop videos, audio or images anywhere in the window.")
                            .size(12.0)
                            .weak(),
                    );
                }

                if bg.drag_started() {
                    if let Some(p) = bg.interact_pointer_pos() {
                        let keep = if additive {
                            self.bin_selected.clone()
                        } else {
                            Vec::new()
                        };
                        self.bin_marquee = Some((p, keep));
                    }
                }
                if let (Some((from, keep)), Some(p)) =
                    (&self.bin_marquee, bg.interact_pointer_pos())
                {
                    let band = Rect::from_two_pos(*from, p);
                    let mut sel = keep.clone();
                    for (path, r) in &tiles {
                        if r.intersects(band) && !sel.contains(path) {
                            sel.push(path.clone());
                        }
                    }
                    self.bin_selected = sel;
                    ui.painter()
                        .rect_filled(band, 3.0, theme::main().gamma_multiply(0.15));
                    ui.painter().rect_stroke(
                        band,
                        3.0,
                        Stroke::new(1.0, theme::main_light()),
                        StrokeKind::Inside,
                    );
                }
                if bg.drag_stopped() || !bg.dragged() {
                    self.bin_marquee = None;
                }
                if bg.clicked() && !additive {
                    self.bin_selected.clear();
                }
            });
        if import {
            self.run_import_choice(Some(false), ui.ctx());
        }
        if add_text {
            self.add_text();
        }
        for m in add {
            self.add_to_timeline(m);
        }
    }

    /// The tile plus the rest of the selection, in bin order, if the tile is selected.
    fn bin_group(&self, m: &Arc<MediaInfo>) -> Vec<Arc<MediaInfo>> {
        if self.bin_selected.contains(&m.path) {
            self.media
                .iter()
                .filter(|x| self.bin_selected.contains(&x.path))
                .cloned()
                .collect()
        } else {
            vec![m.clone()]
        }
    }

    /// One media tile. Returns its rect and whether the user asked to add it
    /// (with the rest of the selection) to the timeline.
    fn media_tile(
        &mut self,
        ui: &mut egui::Ui,
        m: &Arc<MediaInfo>,
        w: f32,
        additive: bool,
    ) -> (Rect, bool) {
        let thumb_h = w * 9.0 / 16.0;
        let (rect, resp) = ui.allocate_exact_size(vec2(w, thumb_h + 38.0), Sense::click_and_drag());
        if resp.drag_started() && !self.bin_selected.contains(&m.path) {
            self.bin_selected = vec![m.path.clone()];
        }
        crate::timeline::set_drag_payload(&resp, self.bin_group(m));
        if resp.clicked() {
            if additive {
                match self.bin_selected.iter().position(|p| *p == m.path) {
                    Some(i) => {
                        self.bin_selected.remove(i);
                    }
                    None => self.bin_selected.push(m.path.clone()),
                }
            } else {
                self.bin_selected = vec![m.path.clone()];
            }
        }
        let is_selected = self.bin_selected.contains(&m.path);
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
        // Proxy state: a thin bar while it's being made, a badge when ready.
        if let Some(f) = self.proxies.working.get(&m.path) {
            let track = Rect::from_min_max(
                pos2(thumb.left() + 8.0, thumb.bottom() - 6.0),
                pos2(thumb.right() - 8.0, thumb.bottom() - 3.0),
            );
            p.rect_filled(track, 1.5, Color32::from_black_alpha(160));
            let mut done = track;
            done.set_right(track.left() + track.width() * f.max(0.02));
            p.rect_filled(done, 1.5, theme::accent());
            let g = p.layout_no_wrap(
                format!("Proxy {:.0}%", f * 100.0),
                FontId::proportional(10.0),
                Color32::WHITE,
            );
            let badge =
                Rect::from_min_size(thumb.left_top() + vec2(6.0, 6.0), g.size() + vec2(8.0, 4.0));
            p.rect_filled(badge, 4.0, Color32::from_black_alpha(170));
            p.galley(badge.min + vec2(4.0, 2.0), g, Color32::WHITE);
        } else if self.proxies.is_ready(&m.path)
            && self.proxies.enabled
            && self.quality.uses_proxies()
        {
            let g = p.layout_no_wrap("PROXY".into(), FontId::proportional(9.0), Color32::BLACK);
            let badge =
                Rect::from_min_size(thumb.left_top() + vec2(6.0, 6.0), g.size() + vec2(8.0, 4.0));
            p.rect_filled(badge, 4.0, theme::accent());
            p.galley(badge.min + vec2(4.0, 2.0), g, Color32::BLACK);
        }
        let hovered = resp.hovered();
        let (width, color) = match (is_selected, hovered) {
            (true, _) => (2.5, theme::accent()),
            (false, true) => (2.0, theme::main()),
            (false, false) => (1.0, theme::bg(3)),
        };
        p.rect_stroke(thumb, 8.0, Stroke::new(width, color), StrokeKind::Inside);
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
            "{}\nDouble-click or + to add at the end, or drag onto the timeline",
            m.path.display()
        ));
        (rect, add)
    }

    pub(crate) fn preview(&mut self, ui: &mut egui::Ui) {
        self.upload_preview_frame(ui.ctx());
        let controls_h = 56.0;
        let avail = ui.available_size() - vec2(0.0, controls_h);
        let canvas = self.canvas.map_or((1920, 1080), |c| c.size());
        let (cw, ch) = (canvas.0 as f32, canvas.1 as f32);
        let scale = (avail.x / cw).min(avail.y / ch).max(0.001);
        let area = Rect::from_min_size(ui.cursor().min, avail);
        let rect = Rect::from_center_size(area.center(), vec2(cw * scale, ch * scale));
        let resp = ui.allocate_rect(area, Sense::click_and_drag());
        // While a panel is being dragged the picture just stretches; it is
        // redrawn at its new size on release.
        let screen = if ui.input(|i| i.pointer.any_down()) {
            self.preview_px
        } else {
            let px = rect.size() * ui.ctx().pixels_per_point();
            (px.x.round() as u32, px.y.round() as u32)
        };
        self.preview_px = screen;
        self.player.set_view(self.quality, screen);
        let p = ui.painter();
        let [r, g, b] = self.background;
        p.rect_filled(rect, 6.0, Color32::from_rgb(r, g, b));
        match &self.texture {
            Some(tex) => {
                p.image(
                    tex.id(),
                    rect,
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
        if !self.timeline.is_empty() {
            self.preview_edit(ui, &resp, rect, scale, canvas);
        }

        // Player bar.
        ui.add_space(8.0);
        let bar = ui
            .allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::hover())
            .0;
        let fps = self.fps();
        let t = self.player.time();
        let duration = self.timeline.duration();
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
            format!("/ {}", timecode(duration, fps)),
            FontId::monospace(12.0),
            Color32::from_gray(120),
        );
        let controls = Rect::from_center_size(bar.center(), vec2(5.0 * 40.0, 44.0));
        if let Some(c) = self.canvas {
            ui.scope_builder(
                egui::UiBuilder::new()
                    .max_rect(Rect::from_min_max(controls.right_top(), bar.max))
                    .layout(Layout::right_to_left(Align::Center)),
                |ui| self.quality_picker(ui, c),
            );
        }
        let mut seek = None;
        ui.scope_builder(
            egui::UiBuilder::new()
                .max_rect(controls)
                .layout(Layout::left_to_right(Align::Center)),
            |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if round_button(ui, Icon::ToStart, 32.0, false, "Go to start (Home)").clicked() {
                    seek = Some(0.0);
                }
                if round_button(ui, Icon::StepBack, 32.0, false, "Previous frame (←)").clicked() {
                    seek = Some(t - 1.0 / fps);
                }
                let playing = self.player.clock.playing();
                if round_button(
                    ui,
                    if playing { Icon::Pause } else { Icon::Play },
                    44.0,
                    true,
                    "Play / pause (Space)",
                )
                .clicked()
                {
                    self.player.toggle();
                }
                if round_button(ui, Icon::StepForward, 32.0, false, "Next frame (→)").clicked() {
                    seek = Some(t + 1.0 / fps);
                }
                if round_button(ui, Icon::ToEnd, 32.0, false, "Go to end (End)").clicked() {
                    seek = Some(duration);
                }
            },
        );
        if let Some(s) = seek {
            self.player.seek(s);
        }
    }

    /// How sharp the preview is, at the right of the player bar.
    fn quality_picker(&mut self, ui: &mut egui::Ui, canvas: crate::project::Canvas) {
        use crate::player::Quality;
        let size = canvas.size();
        let current = self.quality.on(size);
        let mut pick = None;
        theme::menu_button(ui, &format!("{} ▾", current.label()), |ui| {
            for q in Quality::ALL.into_iter().filter(|q| q.on(size) == *q) {
                let note = match q {
                    Quality::Auto => "smoothest".to_string(),
                    Quality::Full => format!("{}×{}", size.0, size.1),
                    _ => String::new(),
                };
                let item = egui::Button::selectable(q == current, q.label()).shortcut_text(note);
                if ui.add(item).clicked() {
                    pick = Some(q);
                }
            }
            pick.is_some()
        })
        .on_hover_text(format!(
            "Preview quality. Exports always use full quality.\nProject: {} · {}×{} · {:.0} fps",
            crate::project::aspect_label(size),
            size.0,
            size.1,
            canvas.fps
        ));
        if let Some(q) = pick.filter(|q| *q != self.quality) {
            self.quality = q;
            q.save();
        }
    }

    /// Click a layer in the preview to select it, drag to move it, scroll
    /// over it to resize. Moving snaps to the canvas centre lines.
    /// Dragging an edge changes just the width or height and a corner keeps
    /// the proportions; both snap, and moving also snaps to the canvas sides.
    fn preview_edit(
        &mut self,
        ui: &mut egui::Ui,
        resp: &egui::Response,
        rect: Rect,
        scale: f32,
        canvas: (u32, u32),
    ) {
        if let Some(id) = self.crop_mode {
            self.crop_edit(ui, resp, rect, scale, canvas, id);
            return;
        }
        let t = self.player.time();
        let layers: Vec<(u64, Rect)> = self
            .timeline
            .video_layers_at(t)
            .iter()
            .filter_map(|c| {
                let [x, y, w, h] = c.frame(canvas)?;
                let min = rect.min + vec2(x, y) * scale;
                Some((c.id, Rect::from_min_size(min, vec2(w, h) * scale)))
            })
            .collect();
        let rect_of = |id: Option<u64>| {
            let (_, r) = layers.iter().find(|(i, _)| Some(*i) == id)?;
            Some(*r)
        };
        let editable = |app: &Self| {
            app.selected()
                .filter(|r| r.kind == TrackKind::Video && !app.locked_track(*r))
        };

        // Where the button went down, not where the drag was recognised.
        let press = ui
            .input(|i| i.pointer.press_origin())
            .or(resp.interact_pointer_pos());
        let mut grabbed = 0;
        if resp.clicked() || resp.drag_started() {
            if let Some(pos) = press {
                let current = rect_of(self.view.selected);
                if editable(self).is_some() {
                    grabbed = current.map_or(0, |r| frame_grab(r, pos));
                }
                // Keep the current selection when pressing inside it, so a
                // layer under another one can still be dragged.
                if grabbed == 0 && !current.is_some_and(|r| r.contains(pos)) {
                    let hit = layers
                        .iter()
                        .rev()
                        .find(|(_, r)| r.contains(pos))
                        .map(|(id, _)| *id);
                    self.view.select(hit);
                }
            }
        }
        let (Some(r), Some(sel_rect)) = (editable(self), rect_of(self.view.selected)) else {
            return;
        };
        let Some(clip) = self.timeline.get(r).cloned() else {
            return;
        };
        let before = self.timeline.clone();
        let state_id = resp.id.with("frame_drag");
        if resp.drag_started() {
            if let Some(from) = press {
                let start = FrameDrag {
                    grab: grabbed,
                    from,
                    clip: clip.clone(),
                };
                ui.data_mut(|d| d.insert_temp(state_id, start));
            }
        }
        let drag: Option<FrameDrag> = ui.data(|d| d.get_temp(state_id));
        let mut shown = sel_rect;
        let mut dragging = None;
        if let (true, Some(drag), Some(pos)) = (
            resp.dragged(),
            drag.filter(|d| d.clip.id == clip.id),
            resp.interact_pointer_pos(),
        ) {
            if let Some(start) = drag.clip.frame(canvas) {
                dragging = Some(drag.grab);
                let free = ui.input(|i| i.modifiers.shift);
                let by = (pos - drag.from) / scale;
                // Snap within 6 screen pixels.
                let to = drag_frame(start, drag.grab, by, canvas, 6.0 / scale, free);
                let mut moved = drag.clip.clone();
                moved.set_frame(canvas, to);
                if let Some([x, y, w, h]) = moved.frame(canvas) {
                    let min = rect.min + vec2(x, y) * scale;
                    shown = Rect::from_min_size(min, vec2(w, h) * scale);
                }
                if let Some(c) = self.timeline.get_mut(r) {
                    c.transform = moved.transform;
                }
                ui.ctx().set_cursor_icon(match drag.grab {
                    0 => egui::CursorIcon::Grabbing,
                    g => resize_cursor(g),
                });
            }
        } else if let Some(pos) = resp.hover_pos() {
            let grab = frame_grab(sel_rect, pos);
            if grab != 0 {
                ui.ctx().set_cursor_icon(resize_cursor(grab));
            } else if sel_rect.contains(pos) {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
            }
            let scroll = ui.input(|i| i.smooth_scroll_delta.y);
            if scroll != 0.0 && sel_rect.contains(pos) {
                if let Some(c) = self.timeline.get_mut(r) {
                    c.transform.scale =
                        (c.transform.scale * (1.0 + scroll * 0.0015)).clamp(0.05, 10.0);
                }
            }
        }
        if resp.drag_stopped() {
            ui.data_mut(|d| d.remove::<FrameDrag>(state_id));
        }
        self.track_edit(before);

        // The frame may reach past the canvas; keep its handles visible there.
        let p = ui.painter().with_clip_rect(resp.rect.expand(4.0));
        if let Some(grab) = dragging {
            // A line wherever a dragged edge touches a canvas side or centre line.
            let guide = Stroke::new(1.0, theme::accent().gamma_multiply(0.8));
            let lines = |lo: f32, hi: f32, frame: egui::Rangef, bits: u8| {
                let mid = (lo + hi) / 2.0;
                let mut out = vec![];
                let mut check = |at: f32, line: f32| {
                    if (at - line).abs() < 0.25 {
                        out.push(line);
                    }
                };
                if grab == 0 {
                    check(frame.min, lo);
                    check(frame.center(), mid);
                    check(frame.max, hi);
                }
                for (bit, at) in [(1, frame.min), (4, frame.max)] {
                    if bits & bit != 0 {
                        for line in [lo, mid, hi] {
                            check(at, line);
                        }
                    }
                }
                out
            };
            for x in lines(rect.left(), rect.right(), shown.x_range(), grab) {
                p.vline(x, rect.y_range(), guide);
            }
            for y in lines(rect.top(), rect.bottom(), shown.y_range(), grab >> 1) {
                p.hline(rect.x_range(), y, guide);
            }
        }
        let accent = theme::accent();
        p.rect_stroke(shown, 0.0, Stroke::new(1.5, accent), StrokeKind::Outside);
        for (c, size, room) in [
            (shown.center_top(), vec2(18.0, 5.0), shown.width()),
            (shown.center_bottom(), vec2(18.0, 5.0), shown.width()),
            (shown.left_center(), vec2(5.0, 18.0), shown.height()),
            (shown.right_center(), vec2(5.0, 18.0), shown.height()),
        ] {
            if room > 40.0 {
                p.rect_filled(Rect::from_center_size(c, size), 2.0, accent);
            }
        }
        for c in [
            shown.left_top(),
            shown.right_top(),
            shown.left_bottom(),
            shown.right_bottom(),
        ] {
            p.circle_filled(c, 4.0, accent);
        }
    }

    /// Crop mode (from the clip's right-click menu): the whole frame is
    /// shown, and the crop box is dragged by its edges, corners or middle.
    fn crop_edit(
        &mut self,
        ui: &mut egui::Ui,
        resp: &egui::Response,
        rect: Rect,
        scale: f32,
        canvas: (u32, u32),
        id: u64,
    ) {
        let Some(r) = self.timeline.find(id) else {
            self.crop_mode = None;
            return;
        };
        let Some(clip) = self.timeline.get(r).cloned() else {
            return;
        };
        let Some(v) = clip.media.video.as_ref() else {
            self.crop_mode = None;
            return;
        };
        let mut whole = clip.transform;
        whole.crop = [0.0; 4];
        let pl = whole.placement((v.width, v.height), canvas);
        let full = Rect::from_min_size(
            rect.min + vec2(pl.full[0], pl.full[1]) * scale,
            vec2(pl.full[2], pl.full[3]) * scale,
        );
        // Crop as seen on screen (flips swap which side is which).
        let tr = clip.transform;
        let to_screen = |c: [f32; 4]| {
            let [l, t, r, b] = c;
            [
                if tr.flip_h { r } else { l },
                if tr.flip_v { b } else { t },
                if tr.flip_h { l } else { r },
                if tr.flip_v { t } else { b },
            ]
        };
        let shown = to_screen(tr.crop); // the mapping is its own inverse
        let boxr = Rect::from_min_max(
            pos2(
                full.left() + shown[0] * full.width(),
                full.top() + shown[1] * full.height(),
            ),
            pos2(
                full.right() - shown[2] * full.width(),
                full.bottom() - shown[3] * full.height(),
            ),
        );

        // Which parts of the box the pointer grabs: bits for left, top, right, bottom; 0 = move.
        const GRAB: f32 = 10.0;
        let grab_at = |p: egui::Pos2| -> Option<u8> {
            if !boxr.expand(GRAB).contains(p) {
                return None;
            }
            let mut g = 0;
            if (p.x - boxr.left()).abs() < GRAB {
                g |= 1;
            }
            if (p.y - boxr.top()).abs() < GRAB {
                g |= 2;
            }
            if (p.x - boxr.right()).abs() < GRAB {
                g |= 4;
            }
            if (p.y - boxr.bottom()).abs() < GRAB {
                g |= 8;
            }
            Some(g)
        };
        let state_id = resp.id.with("crop_drag");
        if resp.drag_started() {
            // Where the button went down, not where the drag was recognised.
            let origin = ui
                .input(|i| i.pointer.press_origin())
                .or(resp.interact_pointer_pos());
            if let Some(g) = origin.and_then(grab_at) {
                let start = origin.unwrap_or_default();
                ui.data_mut(|d| d.insert_temp(state_id, (g, shown, start)));
            }
        }
        let before = self.timeline.clone();
        let dragging: Option<(u8, [f32; 4], egui::Pos2)> = ui.data(|d| d.get_temp(state_id));
        if let (true, Some((g, start, from)), Some(p)) =
            (resp.dragged(), dragging, resp.interact_pointer_pos())
        {
            ui.ctx().set_cursor_icon(resize_cursor(g));
            let dx = (p.x - from.x) / full.width().max(1.0);
            let dy = (p.y - from.y) / full.height().max(1.0);
            const MIN: f32 = 0.05;
            let mut c = start;
            if g == 0 {
                let dx = dx.clamp(-start[0], start[2]);
                let dy = dy.clamp(-start[1], start[3]);
                c = [start[0] + dx, start[1] + dy, start[2] - dx, start[3] - dy];
            } else {
                if g & 1 != 0 {
                    c[0] = (start[0] + dx).clamp(0.0, 1.0 - start[2] - MIN);
                }
                if g & 4 != 0 {
                    c[2] = (start[2] - dx).clamp(0.0, 1.0 - start[0] - MIN);
                }
                if g & 2 != 0 {
                    c[1] = (start[1] + dy).clamp(0.0, 1.0 - start[3] - MIN);
                }
                if g & 8 != 0 {
                    c[3] = (start[3] - dy).clamp(0.0, 1.0 - start[1] - MIN);
                }
            }
            if let Some(clip) = self.timeline.get_mut(r) {
                clip.transform.crop = to_screen(c);
            }
        } else if let Some(g) = resp.hover_pos().and_then(grab_at) {
            ui.ctx().set_cursor_icon(resize_cursor(g));
        }
        if resp.drag_stopped() {
            ui.data_mut(|d| d.remove::<(u8, [f32; 4], egui::Pos2)>(state_id));
        }
        self.track_edit(before);

        // Dim what gets cut away, then the box, thirds and handles.
        let p = ui.painter().with_clip_rect(rect);
        let shade = Color32::from_black_alpha(150);
        p.rect_filled(
            Rect::from_x_y_ranges(full.x_range(), full.top()..=boxr.top()),
            0.0,
            shade,
        );
        p.rect_filled(
            Rect::from_x_y_ranges(full.x_range(), boxr.bottom()..=full.bottom()),
            0.0,
            shade,
        );
        p.rect_filled(
            Rect::from_x_y_ranges(full.left()..=boxr.left(), boxr.y_range()),
            0.0,
            shade,
        );
        p.rect_filled(
            Rect::from_x_y_ranges(boxr.right()..=full.right(), boxr.y_range()),
            0.0,
            shade,
        );
        let thin = Stroke::new(1.0, Color32::from_white_alpha(70));
        for k in [1.0 / 3.0, 2.0 / 3.0] {
            p.vline(boxr.left() + boxr.width() * k, boxr.y_range(), thin);
            p.hline(boxr.x_range(), boxr.top() + boxr.height() * k, thin);
        }
        p.rect_stroke(
            boxr,
            0.0,
            Stroke::new(1.5, Color32::WHITE),
            StrokeKind::Inside,
        );
        let accent = theme::accent();
        for (c, horizontal) in [
            (boxr.center_top(), true),
            (boxr.center_bottom(), true),
            (boxr.left_center(), false),
            (boxr.right_center(), false),
        ] {
            let size = if horizontal {
                vec2(22.0, 5.0)
            } else {
                vec2(5.0, 22.0)
            };
            p.rect_filled(Rect::from_center_size(c, size), 2.0, accent);
        }
        for c in [
            boxr.left_top(),
            boxr.right_top(),
            boxr.left_bottom(),
            boxr.right_bottom(),
        ] {
            p.circle_filled(c, 5.0, accent);
        }

        // Toolbar along the top of the preview.
        let bar = Rect::from_center_size(rect.center_top() + vec2(0.0, 22.0), vec2(300.0, 32.0));
        let mut done = false;
        let mut reset = false;
        // A child that takes no space, so the player bar below stays put.
        let mut bar_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(bar)
                .layout(Layout::left_to_right(Align::Center)),
        );
        egui::Frame::new()
            .fill(theme::bg(4).gamma_multiply(0.95))
            .corner_radius(8)
            .inner_margin(Margin::symmetric(8, 4))
            .show(&mut bar_ui, |ui| {
                ui.label(RichText::new("Crop").strong());
                ui.add_space(6.0);
                reset = ui.button("Reset").clicked();
                done = primary_button(ui, "Done", true)
                    .on_hover_text("Enter")
                    .clicked();
            });
        if reset {
            let before = self.timeline.clone();
            if let Some(clip) = self.timeline.get_mut(r) {
                clip.transform.crop = [0.0; 4];
            }
            if before != self.timeline {
                self.history.record(&before);
            }
        }
        if done {
            self.crop_mode = None;
        }
    }

    pub(crate) fn inspector(&mut self, ui: &mut egui::Ui) {
        let before = self.timeline.clone();
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| {
                if !self.missing.is_empty() {
                    egui::Frame::new()
                        .fill(theme::danger().gamma_multiply(0.18))
                        .corner_radius(8)
                        .inner_margin(8)
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new(format!(
                                    "{} media file{} missing",
                                    self.missing.len(),
                                    if self.missing.len() == 1 {
                                        " is"
                                    } else {
                                        "s are"
                                    }
                                ))
                                .strong(),
                            );
                            for m in self.missing.iter().take(4) {
                                ui.label(
                                    RichText::new(
                                        m.file_name().unwrap_or_default().to_string_lossy(),
                                    )
                                    .size(11.0)
                                    .weak(),
                                );
                            }
                            if ui.button("Locate folder…").clicked() {
                                self.relink_missing();
                            }
                        });
                    ui.add_space(10.0);
                }
                match self.selected() {
                    Some(r) => self.clip_inspector(ui, r),
                    None => self.project_inspector(ui),
                }
                ui.add_space(16.0);
                ui.horizontal(|ui| {
                    section_title(ui, "Shortcuts");
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.small_button("Customize…").clicked() {
                            self.shortcuts_open = true;
                        }
                    });
                });
                ui.add_space(6.0);
                use crate::shortcuts::Action;
                let first = |a: Action| {
                    self.shortcuts
                        .get(a)
                        .first()
                        .map_or("—".to_string(), |c| c.display())
                };
                let pair = |a: Action, b: Action| format!("{}  {}", first(a), first(b));
                let rows = [
                    (first(Action::PlayPause), "Play / pause"),
                    (first(Action::Split), "Split at playhead"),
                    (first(Action::Delete), "Delete clip"),
                    (first(Action::Cut), "Cut clip"),
                    (first(Action::Copy), "Copy clip"),
                    (first(Action::Paste), "Paste at playhead"),
                    (first(Action::Detach), "Detach audio"),
                    (first(Action::AddText), "Add text"),
                    (first(Action::AddMarker), "Add marker"),
                    (
                        pair(Action::FrameBack, Action::FrameForward),
                        "Step one frame",
                    ),
                    (
                        pair(Action::SecondBack, Action::SecondForward),
                        "Step one second",
                    ),
                    (pair(Action::Back5, Action::Play), "Back 5 s / play"),
                    (pair(Action::Undo, Action::Redo), "Undo / redo"),
                    (pair(Action::Save, Action::Open), "Save / open project"),
                    (pair(Action::MarkIn, Action::MarkOut), "Mark in / out"),
                    (first(Action::Export), "Export"),
                    ("Ctrl wheel".to_string(), "Zoom timeline"),
                ];
                for (keys, what) in rows {
                    ui.horizontal(|ui| {
                        key_chip(ui, &keys);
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
        self.track_edit(before);
    }

    fn clip_inspector(&mut self, ui: &mut egui::Ui, r: ClipRef) {
        let Some(original) = self.timeline.get(r).cloned() else {
            return;
        };
        let mut clip = original.clone();
        let locked = self.locked_track(r);
        let canvas = self.canvas.map_or((1920, 1080), |c| c.size());
        let mut detach = false;
        let mut new_speed = None;

        ui.horizontal(|ui| {
            section_title(ui, "Clip");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.small_button("✕").on_hover_text("Deselect").clicked() {
                    self.view.select(None);
                }
            });
        });
        ui.add_space(8.0);
        if let Some(tex) = self.thumbs.get(clip.path()).and_then(|s| s.at(clip.src_in)) {
            let w = ui.available_width();
            let ts = tex.resolution_vec2();
            ui.add(egui::Image::new((tex.id(), vec2(w, w * ts.y / ts.x))).corner_radius(8));
            ui.add_space(8.0);
        }
        let name = if clip.is_text() {
            "Text".to_string()
        } else {
            clip.media.file_name()
        };
        ui.label(RichText::new(name).strong());
        ui.label(
            RichText::new(format!(
                "{} · {}",
                probe::format_duration(clip.duration()),
                match (r.kind, Timeline::is_main(r.kind, r.track)) {
                    (_, true) => "main track".to_string(),
                    (TrackKind::Video, _) => format!("overlay {}", r.track),
                    (TrackKind::Audio, _) => format!("audio {}", r.track + 1),
                }
            ))
            .size(12.0)
            .weak(),
        );
        if locked {
            ui.colored_label(theme::accent(), "🔒 This track is locked.");
        }
        ui.add_space(10.0);

        ui.add_enabled_ui(!locked, |ui| {
            if let Some(style) = &mut clip.text {
                text_section(ui, style);
                ui.add_space(10.0);
            }
            let src = clip.media.video.as_ref().map(|v| (v.width, v.height));
            if let (TrackKind::Video, Some(src)) = (r.kind, src) {
                sub_title(ui, "Transform");
                let tr = &mut clip.transform;
                ui.horizontal(|ui| {
                    if ui
                        .button("Fit")
                        .on_hover_text("Whole clip inside the canvas")
                        .clicked()
                    {
                        tr.scale = 1.0;
                        tr.stretch = [1.0; 2];
                        tr.x = 0.0;
                        tr.y = 0.0;
                    }
                    if ui
                        .button("Fill")
                        .on_hover_text("Cover the whole canvas")
                        .clicked()
                    {
                        tr.scale = tr.fill_scale(src, canvas);
                        tr.stretch = [1.0; 2];
                        tr.x = 0.0;
                        tr.y = 0.0;
                    }
                    if ui.button("Reset").clicked() {
                        *tr = Default::default();
                    }
                });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    for to in [
                        AlignTo::Left,
                        AlignTo::CenterX,
                        AlignTo::Right,
                        AlignTo::Top,
                        AlignTo::CenterY,
                        AlignTo::Bottom,
                    ] {
                        if to == AlignTo::Top {
                            ui.add_space(6.0);
                        }
                        if align_button(ui, to).clicked() {
                            clip.align(canvas, to);
                        }
                    }
                });
                ui.add_space(4.0);
                let frame = clip.frame(canvas);
                let mut resized = None;
                let tr = &mut clip.transform;
                egui::Grid::new("transform")
                    .num_columns(2)
                    .spacing([10.0, 6.0])
                    .show(ui, |ui| {
                        let (cw, ch) = (canvas.0 as f32, canvas.1 as f32);
                        field_label(ui, "Position");
                        ui.horizontal(|ui| {
                            let mut x = tr.x * cw;
                            let mut y = tr.y * ch;
                            if ui
                                .add(
                                    egui::DragValue::new(&mut x)
                                        .speed(2.0)
                                        .prefix("X ")
                                        .max_decimals(0),
                                )
                                .changed()
                            {
                                tr.x = x / cw;
                            }
                            if ui
                                .add(
                                    egui::DragValue::new(&mut y)
                                        .speed(2.0)
                                        .prefix("Y ")
                                        .max_decimals(0),
                                )
                                .changed()
                            {
                                tr.y = y / ch;
                            }
                        });
                        ui.end_row();
                        if let Some([x, y, w, h]) = frame {
                            field_label(ui, "Size");
                            ui.horizontal(|ui| {
                                let (mut nw, mut nh) = (w, h);
                                let side = |v, prefix, max| {
                                    egui::DragValue::new(v)
                                        .speed(2.0)
                                        .prefix(prefix)
                                        .max_decimals(0)
                                        .range(8.0..=max)
                                        .clamp_existing_to_range(false)
                                };
                                let a = ui.add(side(&mut nw, "W ", cw * 10.0));
                                let b = ui.add(side(&mut nh, "H ", ch * 10.0));
                                if a.changed() || b.changed() {
                                    // Grow from the middle.
                                    resized =
                                        Some([x + (w - nw) / 2.0, y + (h - nh) / 2.0, nw, nh]);
                                }
                            });
                            ui.end_row();
                        }
                        field_label(ui, "Scale");
                        percent_slider(ui, &mut tr.scale, 0.05..=4.0);
                        ui.end_row();
                        field_label(ui, "Opacity");
                        percent_slider(ui, &mut tr.opacity, 0.0..=1.0);
                        ui.end_row();
                        field_label(ui, "Flip");
                        ui.horizontal(|ui| {
                            ui.add(theme::toggle(&mut tr.flip_h, "H"));
                            ui.add(theme::toggle(&mut tr.flip_v, "V"));
                        });
                        ui.end_row();
                    });
                if let Some(to) = resized {
                    clip.set_frame(canvas, to);
                }
                ui.add_space(10.0);
            }

            if r.kind == TrackKind::Video && clip.media.video.is_some() {
                let main = Timeline::is_main(r.kind, r.track);
                let prev_len = if main && r.clip > 0 {
                    self.timeline.video[0]
                        .clips
                        .get(r.clip - 1)
                        .map(|c| c.duration())
                } else {
                    None
                };
                picture_section(ui, &mut clip, prev_len);
                ui.add_space(10.0);
                if !clip.is_text() {
                    color_section(ui, &mut clip.color);
                    ui.add_space(10.0);
                }
            }

            if !clip.media.is_image() {
                sub_title(ui, "Speed");
                let mut speed = clip.speed;
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
                    for s in [
                        0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 2.0, 3.0, 4.0, 8.0, 16.0, 32.0, 64.0,
                        100.0,
                    ] {
                        let on = (speed - s).abs() < 1e-6;
                        if ui
                            .selectable_label(on, format!("{}×", crate::timeline::fmt_speed(s)))
                            .clicked()
                        {
                            speed = s;
                        }
                    }
                });
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    field_label(ui, "Custom");
                    ui.add(
                        egui::DragValue::new(&mut speed)
                            .range(*crate::model::SPEED_RANGE.start()..=clip.max_speed())
                            // Finer steps when slow, bigger ones when fast.
                            .speed((clip.speed * 0.01).max(0.01))
                            .max_decimals(2)
                            .suffix("×"),
                    );
                });
                ui.label(
                    RichText::new(if clip.speed > crate::model::MAX_SOUND_SPEED {
                        format!(
                            "No sound above {}×.",
                            crate::timeline::fmt_speed(crate::model::MAX_SOUND_SPEED)
                        )
                    } else {
                        "Sound keeps its normal pitch.".to_owned()
                    })
                    .size(11.0)
                    .weak(),
                );
                if (speed - clip.speed).abs() > 1e-9 {
                    new_speed = Some(speed);
                }
                ui.add_space(10.0);
            }

            if clip.media.audio.is_some() {
                sub_title(ui, "Audio");
                let dur = clip.duration();
                egui::Grid::new("audio")
                    .num_columns(2)
                    .spacing([10.0, 6.0])
                    .show(ui, |ui| {
                        field_label(ui, "Volume");
                        percent_slider(ui, &mut clip.volume, 0.0..=2.0);
                        ui.end_row();
                        field_label(ui, "Fade in");
                        ui.add(
                            egui::DragValue::new(&mut clip.fade_in)
                                .range(0.0..=(dur - clip.fade_out).max(0.0))
                                .speed(0.05)
                                .max_decimals(2)
                                .suffix(" s"),
                        );
                        ui.end_row();
                        field_label(ui, "Fade out");
                        ui.add(
                            egui::DragValue::new(&mut clip.fade_out)
                                .range(0.0..=(dur - clip.fade_in).max(0.0))
                                .speed(0.05)
                                .max_decimals(2)
                                .suffix(" s"),
                        );
                        ui.end_row();
                        if r.kind == TrackKind::Video {
                            field_label(ui, "Mute");
                            ui.add(theme::toggle(&mut clip.audio_muted, ""));
                            ui.end_row();
                        }
                    });
                if r.kind == TrackKind::Video
                    && !clip.audio_muted
                    && ui
                        .button("Detach audio")
                        .on_hover_text("Move the sound to its own audio track (Ctrl+D)")
                        .clicked()
                {
                    detach = true;
                }
                ui.add_space(10.0);
            }
        });

        if clip != original {
            if let Some(c) = self.timeline.get_mut(r) {
                *c = clip.clone();
            }
            // Cross-fades and lengths move the clips after this one.
            if clip.xfade != original.xfade {
                self.timeline.normalize();
            }
        }
        if let Some(s) = new_speed {
            self.timeline.set_speed(r, s);
        }
        if detach {
            self.detach_audio(r);
        }

        if clip.is_text() {
            return;
        }
        egui::CollapsingHeader::new(RichText::new("File details").size(13.0))
            .default_open(false)
            .show(ui, |ui| {
                let m = &clip.media;
                let mut rows = vec![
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
            });
    }

    fn project_inspector(&mut self, ui: &mut egui::Ui) {
        section_title(ui, "Project");
        ui.add_space(8.0);
        let Some(mut canvas) = self.canvas else {
            ui.label(
                RichText::new("The canvas is set by the first video you add.")
                    .size(12.0)
                    .weak(),
            );
            return;
        };
        sub_title(ui, "Canvas");
        // "Source" is the shape of the first video on the timeline.
        let source = self
            .timeline
            .all_clips()
            .find_map(|c| c.media.video.as_ref().map(|v| (v.width, v.height)));
        let short = canvas.short_side();
        let current = canvas.size();
        let mut pick = None;
        let mut lit = false;
        let w = ((ui.available_width() - 2.0 * 6.0) / 3.0 - 4.0).floor();
        for row in crate::project::ASPECTS.chunks(3) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                for (label, ratio) in row {
                    let size = match ratio {
                        Some(a) => crate::project::canvas_for_aspect(*a, short),
                        None => source.map_or(current, |(sw, sh)| {
                            let s = short as f64 / sw.min(sh).max(1) as f64;
                            crate::project::canvas_for_aspect(
                                ((sw as f64 * s) as u32, (sh as f64 * s) as u32),
                                short,
                            )
                        }),
                    };
                    // Light only the first chip that matches the canvas.
                    let on = !lit && size == current;
                    lit |= on;
                    if aspect_chip(ui, label, on, w).clicked() {
                        pick = Some(size);
                    }
                }
            });
            ui.add_space(6.0);
        }
        if let Some((w, h)) = pick {
            canvas.width = w;
            canvas.height = h;
        }
        egui::Grid::new("canvas")
            .num_columns(2)
            .spacing([10.0, 6.0])
            .show(ui, |ui| {
                field_label(ui, "Size");
                ui.label(format!("{}×{}", canvas.width, canvas.height));
                ui.end_row();
                field_label(ui, "Frame rate");
                egui::ComboBox::from_id_salt("canvas_fps")
                    .selected_text(
                        format!("{:.2}", canvas.fps)
                            .trim_end_matches(".00")
                            .to_string(),
                    )
                    .show_ui(ui, |ui| {
                        for f in [23.976, 24.0, 25.0, 29.97, 30.0, 50.0, 59.94, 60.0] {
                            let label = format!("{f:.3}")
                                .trim_end_matches('0')
                                .trim_end_matches('.')
                                .to_string();
                            ui.selectable_value(&mut canvas.fps, f, label);
                        }
                    });
                ui.end_row();
                field_label(ui, "Background");
                ui.color_edit_button_srgb(&mut self.background);
                ui.end_row();
            });
        if Some(canvas) != self.canvas {
            self.canvas = Some(canvas);
        }
        ui.add_space(10.0);
        sub_title(ui, "Preview");
        ui.add_enabled(
            self.quality.uses_proxies(),
            theme::toggle(&mut self.proxies.enabled, "Use proxies"),
        )
        .on_hover_text(
            "Big recordings get a light 540p copy for smooth editing.\nExport always uses the originals.",
        )
        .on_disabled_hover_text("Proxies are only used when the preview quality is Auto or 360p.");
        let working = self.proxies.working.len();
        let note = if working > 0 {
            format!(
                "Making {working} prox{}…",
                if working == 1 { "y" } else { "ies" }
            )
        } else {
            format!(
                "Proxy files: {:.1} GB",
                self.proxies.disk_bytes() as f64 / 1e9
            )
        };
        ui.horizontal(|ui| {
            ui.label(RichText::new(note).size(11.0).weak());
            if working == 0
                && theme::hold_button(ui, "Hold to delete", theme::danger())
                    .on_hover_text("Delete all proxy files. They're made again the next time you open Cutline.")
                    .changed()
            {
                self.proxies.delete_all();
            }
        });
        ui.add_space(10.0);
        let tracks = self.timeline.video.len() + self.timeline.audio.len();
        info_grid(
            ui,
            "project_info",
            &[
                ("Duration", probe::format_duration(self.timeline.duration())),
                ("Clips", self.timeline.clip_count().to_string()),
                ("Tracks", tracks.to_string()),
            ],
        );
        ui.add_space(6.0);
        ui.label(
            RichText::new("Select a clip to move, crop or resize it.")
                .size(12.0)
                .weak(),
        );
    }

    pub(crate) fn timeline_panel(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            if tool_button(ui, Icon::Undo, "", "Undo (Ctrl+Z)").clicked() {
                self.commit_edit();
                self.history.undo(&mut self.timeline);
            }
            if tool_button(ui, Icon::Redo, "", "Redo (Ctrl+Y)").clicked() {
                self.commit_edit();
                self.history.redo(&mut self.timeline);
            }
            ui.separator();
            if tool_button(ui, Icon::Scissors, "Split", "Split at the playhead (S)").clicked() {
                self.split();
            }
            if theme::hold_button(ui, "Hold to delete", theme::danger()).changed() {
                self.delete_selected();
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                // The first clip added (often a long recording) is shown whole.
                let first_clip = self.timeline_was_empty && !self.timeline.is_empty();
                self.timeline_was_empty = self.timeline.is_empty();
                let key = self.shortcuts.text(crate::shortcuts::Action::AddMarker);
                let hint = if key.is_empty() {
                    "Mark this moment and add a note".to_string()
                } else {
                    format!("Mark this moment and add a note ({key})")
                };
                let marker = ui.add_enabled_ui(!self.timeline.is_empty(), |ui| {
                    tool_button(ui, Icon::Marker, "Marker", &hint)
                });
                if marker.inner.clicked() {
                    self.add_marker();
                }
                if ui
                    .button("Fit")
                    .on_hover_text("Show the whole timeline")
                    .clicked()
                    || first_clip
                {
                    let width = ui.ctx().content_rect().width() - 60.0;
                    self.view.fit(self.timeline.duration(), width);
                }
                ui.add(
                    egui::Slider::new(&mut self.view.zoom, crate::timeline::MIN_ZOOM..=600.0)
                        .logarithmic(true)
                        .show_value(false)
                        .trailing_fill(true),
                )
                .on_hover_text("Zoom (Ctrl+mouse wheel)");
            });
        });
        ui.add_space(6.0);
        let fps = self.fps();
        let playing = self.player.clock.playing();
        let t = self.player.time();
        for c in self.timeline.all_clips().filter(|c| !c.is_text()) {
            self.thumbs.request(&c.media);
        }
        let out = self.view.show(
            ui,
            &mut self.timeline,
            &mut self.history,
            t,
            playing,
            fps,
            &self.thumbs,
        );
        self.handle_timeline_output(ui.ctx(), out);
        self.marker_popup(ui.ctx());
    }

    /// The note of the marker being edited, in a small box above its flag.
    fn marker_popup(&mut self, ctx: &egui::Context) {
        let Some((id, at, opened)) = self.view.editing_marker() else {
            return;
        };
        let before = self.timeline.clone();
        let Some(marker) = self.timeline.markers.iter_mut().find(|m| m.id == id) else {
            return;
        };
        let mut close = false;
        let mut delete = false;
        let area = egui::Area::new(egui::Id::unique("marker_note"))
            .order(egui::Order::Foreground)
            .pivot(Align2::LEFT_BOTTOM)
            .fixed_pos(at)
            .constrain(true)
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(probe::format_duration(marker.t))
                                .strong()
                                .color(theme::marker()),
                        );
                        let note = ui.add(
                            egui::TextEdit::singleline(&mut marker.note)
                                .id_salt(("marker_note", id))
                                .desired_width(220.0)
                                .hint_text("Add a note"),
                        );
                        if opened {
                            note.request_focus();
                        }
                        // Enter and Esc both leave the text box.
                        close = note.lost_focus()
                            && ui.input(|i| {
                                i.key_pressed(egui::Key::Enter) || i.key_pressed(egui::Key::Escape)
                            });
                        delete = ui.button("🗑").on_hover_text("Delete this marker").clicked();
                    });
                });
            });
        if delete {
            self.timeline.remove_marker(id);
        }
        if delete || close || (!opened && area.response.clicked_elsewhere()) {
            self.view.close_marker();
        }
        self.track_edit(before);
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

/// The always-present "Import" and "Text" squares at the start of the media bin.
fn action_tile(
    ui: &mut egui::Ui,
    w: f32,
    h: f32,
    icon: &str,
    title: &str,
    sub: &str,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(w, h), Sense::click());
    let thumb = Rect::from_min_size(rect.min, vec2(w, w * 9.0 / 16.0));
    let hovered = resp.hovered();
    let p = ui.painter();
    p.rect_filled(
        thumb,
        8.0,
        if hovered { theme::bg(3) } else { theme::bg(5) },
    );
    p.rect_stroke(
        thumb,
        8.0,
        Stroke::new(1.5, if hovered { theme::main() } else { theme::bg(1) }),
        StrokeKind::Inside,
    );
    p.text(
        thumb.center(),
        Align2::CENTER_CENTER,
        icon,
        FontId::proportional(26.0),
        theme::main_light(),
    );
    p.text(
        pos2(rect.left() + 2.0, thumb.bottom() + 4.0),
        Align2::LEFT_TOP,
        title,
        FontId::proportional(12.0),
        Color32::from_gray(225),
    );
    p.text(
        pos2(rect.left() + 2.0, thumb.bottom() + 21.0),
        Align2::LEFT_TOP,
        sub,
        FontId::proportional(11.0),
        Color32::from_gray(130),
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Text content, font, size, colour and outline of a text clip.
fn text_section(ui: &mut egui::Ui, style: &mut crate::model::TextStyle) {
    sub_title(ui, "Text");
    ui.add(
        egui::TextEdit::multiline(&mut style.content)
            .desired_rows(2)
            .desired_width(f32::INFINITY)
            .hint_text("Type your text"),
    );
    ui.add_space(6.0);
    egui::Grid::new("text_style")
        .num_columns(2)
        .spacing([10.0, 6.0])
        .show(ui, |ui| {
            field_label(ui, "Font");
            let shown = if style.font.is_empty() {
                "Built-in"
            } else {
                style.font.as_str()
            };
            egui::ComboBox::from_id_salt("text_font")
                .selected_text(shown)
                .width(ui.available_width().min(180.0))
                .height(320.0)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut style.font, String::new(), "Built-in");
                    for f in crate::text::families() {
                        ui.selectable_value(&mut style.font, f.clone(), RichText::new(f.as_str()));
                    }
                });
            ui.end_row();
            field_label(ui, "Size");
            ui.add(
                egui::DragValue::new(&mut style.size)
                    .range(8.0..=600.0)
                    .speed(1.0)
                    .max_decimals(0)
                    .suffix(" px"),
            )
            .on_hover_text("Letter size on a 1080p canvas");
            ui.end_row();
            field_label(ui, "Colour");
            color_button(ui, &mut style.color);
            ui.end_row();
            field_label(ui, "Outline");
            ui.horizontal(|ui| {
                ui.add(
                    egui::DragValue::new(&mut style.outline)
                        .range(0.0..=40.0)
                        .speed(0.2)
                        .max_decimals(1)
                        .suffix(" px"),
                );
                color_button(ui, &mut style.outline_color);
            });
            ui.end_row();
        });
}

fn color_button(ui: &mut egui::Ui, rgba: &mut [u8; 4]) {
    let [r, g, b, a] = *rgba;
    let mut c = Color32::from_rgba_unmultiplied(r, g, b, a);
    if egui::color_picker::color_edit_button_srgba(ui, &mut c, egui::color_picker::Alpha::OnlyBlend)
        .changed()
    {
        *rgba = c.to_srgba_unmultiplied();
    }
}

/// Picture fades and, on the main track, the cross-fade from the previous clip.
fn picture_section(ui: &mut egui::Ui, clip: &mut crate::model::Clip, prev_len: Option<f64>) {
    sub_title(ui, "Picture");
    let dur = clip.duration();
    egui::Grid::new("picture")
        .num_columns(2)
        .spacing([10.0, 6.0])
        .show(ui, |ui| {
            field_label(ui, "Fade in");
            ui.add(
                egui::DragValue::new(&mut clip.picture_fade_in)
                    .range(0.0..=(dur - clip.picture_fade_out).max(0.0))
                    .speed(0.05)
                    .max_decimals(2)
                    .suffix(" s"),
            );
            ui.end_row();
            field_label(ui, "Fade out");
            ui.add(
                egui::DragValue::new(&mut clip.picture_fade_out)
                    .range(0.0..=(dur - clip.picture_fade_in).max(0.0))
                    .speed(0.05)
                    .max_decimals(2)
                    .suffix(" s"),
            );
            ui.end_row();
            if let Some(prev) = prev_len {
                field_label(ui, "Cross-fade");
                ui.add(
                    egui::DragValue::new(&mut clip.xfade)
                        .range(0.0..=(prev.min(dur) * 0.5).max(0.0))
                        .speed(0.05)
                        .max_decimals(2)
                        .suffix(" s"),
                )
                .on_hover_text("Blend in from the previous clip. The clips overlap by this much.");
                ui.end_row();
            }
        });
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
        for (label, secs) in [("0.5 s", 0.5f64), ("1 s", 1.0)] {
            if ui
                .small_button(format!("Fade both {label}"))
                .on_hover_text("Fade in and out")
                .clicked()
            {
                clip.picture_fade_in = secs.min(dur / 2.0);
                clip.picture_fade_out = secs.min(dur / 2.0);
            }
        }
    });
    ui.label(
        RichText::new(
            "On the main track, fades go to the background colour (black unless changed).",
        )
        .size(11.0)
        .weak(),
    );
}

/// Brightness, contrast, saturation and temperature.
fn color_section(ui: &mut egui::Ui, c: &mut crate::model::ColorAdjust) {
    ui.horizontal(|ui| {
        sub_title(ui, "Colour");
        if !c.is_neutral() {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.small_button("Reset").clicked() {
                    *c = Default::default();
                }
            });
        }
    });
    egui::Grid::new("colour")
        .num_columns(2)
        .spacing([10.0, 6.0])
        .show(ui, |ui| {
            // Shown as -100..100 around the neutral value.
            let row = |ui: &mut egui::Ui, name: &str, v: &mut f32, neutral: f32, span: f32| {
                field_label(ui, name);
                let mut shown = (*v - neutral) / span * 100.0;
                if ui
                    .add(egui::Slider::new(&mut shown, -100.0..=100.0).max_decimals(0))
                    .changed()
                {
                    *v = neutral + shown / 100.0 * span;
                }
                ui.end_row();
            };
            row(ui, "Brightness", &mut c.brightness, 0.0, 0.3);
            row(ui, "Contrast", &mut c.contrast, 1.0, 0.5);
            row(ui, "Saturation", &mut c.saturation, 1.0, 1.0);
            row(ui, "Temperature", &mut c.temperature, 0.0, 1.0);
        });
}

fn sub_title(ui: &mut egui::Ui, title: &str) {
    ui.label(
        RichText::new(title.to_uppercase())
            .size(11.0)
            .strong()
            .color(theme::main_light()),
    );
    ui.add_space(4.0);
}

fn field_label(ui: &mut egui::Ui, text: &str) {
    ui.label(
        RichText::new(text)
            .size(12.0)
            .color(Color32::from_gray(150)),
    );
}

/// Slider for a 0–1 style value, shown in percent.
fn percent_slider(ui: &mut egui::Ui, value: &mut f32, range: std::ops::RangeInclusive<f32>) {
    let mut pct = *value * 100.0;
    let (lo, hi) = (*range.start() * 100.0, *range.end() * 100.0);
    if ui
        .add(
            egui::Slider::new(&mut pct, lo..=hi)
                .suffix("%")
                .max_decimals(0)
                .trailing_fill(true),
        )
        .changed()
    {
        *value = pct / 100.0;
    }
}

/// Selectable chip for a canvas shape.
fn aspect_chip(ui: &mut egui::Ui, label: &str, on: bool, w: f32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 28.0), Sense::click());
    let fill = if on {
        theme::main()
    } else if resp.hovered() {
        theme::bg(2)
    } else {
        theme::bg(3)
    };
    ui.painter().rect_filled(rect, 7.0, fill);
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(12.0),
        if on {
            Color32::WHITE
        } else {
            Color32::from_gray(200)
        },
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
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

#[cfg(test)]
mod tests {
    use super::*;

    const CANVAS: (u32, u32) = (1000, 500);
    const START: [f32; 4] = [100.0, 100.0, 400.0, 200.0];

    fn drag(grab: u8, dx: f32, dy: f32, free: bool) -> [f32; 4] {
        drag_frame(START, grab, vec2(dx, dy), CANVAS, 10.0, free)
    }

    #[test]
    fn edges_change_one_side_only() {
        assert_eq!(drag(4, 50.0, 99.0, false), [100.0, 100.0, 450.0, 200.0]);
        assert_eq!(drag(1, 50.0, 99.0, false), [150.0, 100.0, 350.0, 200.0]);
        assert_eq!(drag(2, 99.0, 50.0, false), [100.0, 150.0, 400.0, 150.0]);
        assert_eq!(drag(8, 99.0, 50.0, false), [100.0, 100.0, 400.0, 250.0]);
        // Pulled past the opposite edge: stops at the smallest size.
        assert_eq!(drag(1, 900.0, 0.0, false), [492.0, 100.0, 8.0, 200.0]);
    }

    #[test]
    fn corners_keep_proportions_unless_free() {
        let f = drag(12, 100.0, 50.0, false);
        assert!((f[2] / f[3] - 2.0).abs() < 1e-3 && f[2] > 400.0, "{f:?}");
        let f = drag(3, 60.0, 30.0, false);
        assert!((f[0] + f[2] - 500.0).abs() < 1e-3 && (f[1] + f[3] - 300.0).abs() < 1e-3);
        assert_eq!(drag(12, 100.0, -30.0, true), [100.0, 100.0, 500.0, 170.0]);
    }

    #[test]
    fn moving_and_resizing_snap_to_canvas_lines() {
        // Move: left side, right side and bottom.
        assert_eq!(drag(0, -95.0, 40.0, false), [0.0, 140.0, 400.0, 200.0]);
        assert_eq!(drag(0, 493.0, 207.0, false), [600.0, 300.0, 400.0, 200.0]);
        // Centre lines, and nothing when far from every line.
        assert_eq!(drag(0, 204.0, 46.0, false), [300.0, 150.0, 400.0, 200.0]);
        assert_eq!(drag(0, 30.0, 20.0, false), [130.0, 120.0, 400.0, 200.0]);
        // Resize: right edge to the canvas side.
        assert_eq!(drag(4, 495.0, 0.0, false), [100.0, 100.0, 900.0, 200.0]);
    }

    #[test]
    fn handles_are_found_on_small_and_large_frames() {
        let r = Rect::from_min_size(pos2(100.0, 100.0), vec2(200.0, 100.0));
        assert_eq!(frame_grab(r, pos2(97.0, 150.0)), 1);
        assert_eq!(frame_grab(r, pos2(200.0, 203.0)), 8);
        assert_eq!(frame_grab(r, pos2(303.0, 98.0)), 6);
        assert_eq!(frame_grab(r, pos2(200.0, 150.0)), 0);
        assert_eq!(frame_grab(r, pos2(80.0, 150.0)), 0);
        let tiny = Rect::from_min_size(pos2(0.0, 0.0), vec2(12.0, 12.0));
        assert_eq!(frame_grab(tiny, tiny.center()), 0);
    }
}

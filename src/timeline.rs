//! The timeline widget: ruler, one track of clips, playhead.

use egui::{Align2, Color32, CursorIcon, FontId, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2};

use crate::model::{History, Track};
use crate::theme;
use crate::thumbs::Thumbnails;

const RULER_H: f32 = 24.0;
const TRACK_H: f32 = 76.0;
const EDGE_GRAB_PX: f32 = 7.0;

#[derive(Clone, Copy)]
enum Edge {
    Left,
    Right,
}

#[derive(Clone, Copy)]
enum Drag {
    Scrub,
    Trim {
        index: usize,
        edge: Edge,
        orig: f64,
        start_x: f32,
    },
}

pub struct TimelineView {
    /// Pixels per second.
    pub zoom: f32,
    /// Timeline time at the left edge.
    pub offset: f64,
    pub selected: Option<usize>,
    drag: Option<Drag>,
}

impl Default for TimelineView {
    fn default() -> Self {
        Self {
            zoom: 40.0,
            offset: 0.0,
            selected: None,
            drag: None,
        }
    }
}

pub struct Output {
    pub seek: Option<f64>,
    pub changed: bool,
}

impl TimelineView {
    /// Fits the whole track into `width` pixels.
    pub fn fit(&mut self, duration: f64, width: f32) {
        if duration > 0.0 {
            self.zoom = ((width - 40.0) / duration as f32).clamp(0.5, 2000.0);
            self.offset = 0.0;
        }
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        track: &mut Track,
        history: &mut History,
        playhead: f64,
        playing: bool,
        fps: f64,
        thumbs: &Thumbnails,
    ) -> Output {
        let mut out = Output {
            seek: None,
            changed: false,
        };
        let size = Vec2::new(ui.available_width(), RULER_H + TRACK_H + 16.0);
        let (rect, resp) = ui.allocate_exact_size(size, Sense::click_and_drag());
        let painter = ui.painter_at(rect);
        let duration = track.duration();

        // Zoom (Ctrl+wheel) around the pointer; scroll with the wheel.
        if resp.hovered() {
            let (scroll, zoom_delta, pointer) =
                ui.input(|i| (i.smooth_scroll_delta, i.zoom_delta(), i.pointer.hover_pos()));
            if zoom_delta != 1.0 {
                let px = pointer.map_or(rect.center().x, |p| p.x) - rect.left();
                let t_at = self.offset + (px / self.zoom) as f64;
                self.zoom = (self.zoom * zoom_delta).clamp(0.5, 2000.0);
                self.offset = t_at - (px / self.zoom) as f64;
            } else {
                let delta = if scroll.x != 0.0 { scroll.x } else { scroll.y };
                self.offset -= (delta / self.zoom) as f64;
            }
        }
        // Keep the playhead in view while playing.
        let visible = (rect.width() / self.zoom) as f64;
        if playing && (playhead < self.offset || playhead > self.offset + visible * 0.95) {
            self.offset = playhead - visible * 0.1;
        }
        self.offset = self.offset.clamp(0.0, (duration - visible * 0.5).max(0.0));

        let x_of = |t: f64| rect.left() + ((t - self.offset) as f32) * self.zoom;
        let t_of = |x: f32| (self.offset + ((x - rect.left()) / self.zoom) as f64).max(0.0);

        painter.rect_filled(rect, 8.0, theme::bg(5));
        self.paint_ruler(&painter, rect, x_of, duration.max(visible));

        let track_rect = Rect::from_min_size(
            Pos2::new(rect.left(), rect.top() + RULER_H + 6.0),
            Vec2::new(rect.width(), TRACK_H),
        );
        painter.rect_filled(track_rect, 6.0, theme::bg(4).gamma_multiply(0.6));

        // Clips.
        let mut start = 0.0;
        let mut hover_edge = None;
        let pointer = resp.hover_pos();
        for (i, clip) in track.clips.iter().enumerate() {
            let end = start + clip.duration();
            let r = Rect::from_x_y_ranges(x_of(start)..=x_of(end), track_rect.y_range())
                .shrink2(Vec2::new(0.5, 2.0));
            if r.right() >= rect.left() && r.left() <= rect.right() {
                self.paint_clip(&painter, r, clip, i, thumbs);
            }
            if let Some(p) = pointer {
                if track_rect.y_range().contains(p.y) {
                    if (p.x - x_of(start)).abs() < EDGE_GRAB_PX && p.x >= x_of(start) - 1.0 {
                        hover_edge = Some((i, Edge::Left));
                    } else if (p.x - x_of(end)).abs() < EDGE_GRAB_PX && hover_edge.is_none() {
                        hover_edge = Some((i, Edge::Right));
                    }
                }
            }
            start = end;
        }

        if hover_edge.is_some() || matches!(self.drag, Some(Drag::Trim { .. })) {
            ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
        }

        let min_len = 1.0 / fps.max(1.0);
        if resp.drag_started() {
            let p = resp.interact_pointer_pos().unwrap_or_default();
            self.drag = Some(match hover_edge {
                Some((index, edge)) => {
                    history.record(track);
                    self.selected = Some(index);
                    let clip = &track.clips[index];
                    let orig = match edge {
                        Edge::Left => clip.src_in,
                        Edge::Right => clip.src_out,
                    };
                    Drag::Trim {
                        index,
                        edge,
                        orig,
                        start_x: p.x,
                    }
                }
                None => Drag::Scrub,
            });
        }
        if resp.dragged() {
            if let Some(p) = resp.interact_pointer_pos() {
                match self.drag {
                    Some(Drag::Scrub) => out.seek = Some(t_of(p.x).min(duration)),
                    Some(Drag::Trim {
                        index,
                        edge,
                        orig,
                        start_x,
                    }) => {
                        let delta = ((p.x - start_x) / self.zoom) as f64;
                        match edge {
                            Edge::Left => track.trim_start(index, orig + delta, min_len),
                            Edge::Right => track.trim_end(index, orig + delta, min_len),
                        }
                        out.changed = true;
                        // Show the frame at the edge being trimmed.
                        let clip_start = track.clip_start(index);
                        out.seek = Some(match edge {
                            Edge::Left => clip_start,
                            Edge::Right => clip_start + track.clips[index].duration() - min_len,
                        });
                    }
                    None => {}
                }
            }
        }
        if resp.drag_stopped() {
            self.drag = None;
        }
        if resp.clicked() {
            if let Some(p) = resp.interact_pointer_pos() {
                let t = t_of(p.x);
                self.selected = if track_rect.contains(p) {
                    track.hit(t).map(|h| h.index)
                } else {
                    None
                };
                out.seek = Some(t.min(duration));
            }
        }

        // Playhead: a line with a rounded handle on the ruler.
        let x = x_of(playhead);
        if rect.x_range().contains(x) {
            let color = theme::accent();
            painter.line_segment(
                [Pos2::new(x, rect.top() + 4.0), Pos2::new(x, rect.bottom())],
                Stroke::new(2.0, color),
            );
            let handle =
                Rect::from_center_size(Pos2::new(x, rect.top() + 10.0), Vec2::new(12.0, 16.0));
            painter.rect_filled(handle, 4.0, color);
        }
        if track.clips.is_empty() {
            painter.text(
                track_rect.center(),
                Align2::CENTER_CENTER,
                "Double-click a file in the media bin to add it here",
                FontId::proportional(13.0),
                Color32::from_gray(130),
            );
        }
        out
    }

    fn paint_clip(
        &self,
        painter: &egui::Painter,
        r: Rect,
        clip: &crate::model::Clip,
        i: usize,
        thumbs: &Thumbnails,
    ) {
        let radius = 6.0;
        let base = if clip.media.video.is_some() {
            theme::main_dark()
        } else {
            theme::accent().gamma_multiply(0.55)
        };
        painter.rect_filled(r, radius, base);
        // Filmstrip: tile frames across the clip, each showing its source time.
        if let Some(strip) = thumbs.get(clip.path()) {
            let clipped = painter.with_clip_rect(r.shrink(1.0).intersect(painter.clip_rect()));
            let tile_w = r.height() * 16.0 / 9.0;
            let mut x = r.left();
            while x < r.right() && x < painter.clip_rect().right() {
                if x + tile_w >= painter.clip_rect().left() {
                    let t = clip.src_in + ((x - r.left()) / self.zoom) as f64;
                    if let Some(tex) = strip.at(t.min(clip.src_out)) {
                        let tile = Rect::from_min_size(
                            Pos2::new(x, r.top()),
                            Vec2::new(tile_w, r.height()),
                        );
                        clipped.image(
                            tex.id(),
                            tile,
                            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                            Color32::WHITE,
                        );
                    }
                }
                x += tile_w;
            }
        }
        // Name bar.
        let bar = Rect::from_min_max(r.left_top(), Pos2::new(r.right(), r.top() + 18.0));
        painter.with_clip_rect(r).rect_filled(
            bar,
            egui::CornerRadius {
                nw: radius as u8,
                ne: radius as u8,
                sw: 0,
                se: 0,
            },
            Color32::from_black_alpha(150),
        );
        let text_rect = bar.shrink2(Vec2::new(6.0, 0.0));
        if text_rect.width() > 16.0 {
            let label = format!(
                "{}  ·  {}",
                clip.media.file_name(),
                crate::probe::format_duration(clip.duration())
            );
            painter.with_clip_rect(text_rect).text(
                text_rect.left_center(),
                Align2::LEFT_CENTER,
                label,
                FontId::proportional(11.0),
                Color32::WHITE,
            );
        }
        let (w, c) = if self.selected == Some(i) {
            (2.0, theme::main_light())
        } else {
            (1.0, Color32::from_black_alpha(120))
        };
        painter.rect_stroke(r, radius, Stroke::new(w, c), StrokeKind::Inside);
    }

    fn paint_ruler(
        &self,
        painter: &egui::Painter,
        rect: Rect,
        x_of: impl Fn(f64) -> f32,
        until: f64,
    ) {
        // Pick a tick step that leaves ~80 px between labels.
        let steps = [
            0.1, 0.25, 0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 1800.0,
            3600.0,
        ];
        let step = steps
            .into_iter()
            .find(|s| (*s as f32) * self.zoom >= 80.0)
            .unwrap_or(3600.0);
        let first = (self.offset / step).floor() * step;
        let mut t = first;
        while t <= until + step {
            let x = x_of(t);
            if x > rect.right() {
                break;
            }
            if x >= rect.left() - 1.0 {
                painter.line_segment(
                    [
                        Pos2::new(x, rect.top() + RULER_H - 8.0),
                        Pos2::new(x, rect.top() + RULER_H),
                    ],
                    Stroke::new(1.0, Color32::from_gray(110)),
                );
                painter.text(
                    Pos2::new(x + 3.0, rect.top() + 3.0),
                    Align2::LEFT_TOP,
                    ruler_label(t, step),
                    FontId::proportional(10.5),
                    Color32::from_gray(150),
                );
            }
            t += step;
        }
    }
}

fn ruler_label(t: f64, step: f64) -> String {
    let m = (t / 60.0) as u64;
    let s = t % 60.0;
    if step < 1.0 {
        format!("{m}:{s:04.1}")
    } else {
        format!("{m}:{:02}", s.round() as u64)
    }
}

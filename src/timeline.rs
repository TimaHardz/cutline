//! The timeline widget: ruler, track headers, video and audio rows, playhead.
//!
//! Interactions: click a clip to select it; drag a clip to move it (also to
//! another track of the same kind, or above the top row for a new track);
//! drag a clip edge to trim; drag on the ruler or empty space to scrub; drop
//! files from the media bin onto a row. Edges snap to other clips and the playhead.
//! Marker flags sit under the ruler: click one to go there and edit its note,
//! drag it to move it.

use std::sync::Arc;

use egui::{Align2, Color32, CursorIcon, FontId, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2};

use crate::model::{Clip, ClipRef, History, Timeline, TrackKind};
use crate::probe::MediaInfo;
use crate::theme;
use crate::thumbs::Thumbnails;

const RULER_H: f32 = 24.0;
/// Marker flags, in the space between the ruler and the first track.
const FLAG_H: f32 = 15.0;
const FLAG_MIN_W: f32 = 10.0;
const FLAG_MAX_W: f32 = 180.0;
const VIDEO_H: f32 = 58.0;
const AUDIO_H: f32 = 40.0;
const ROW_GAP: f32 = 4.0;
pub const HEADER_W: f32 = 92.0;
const EDGE_GRAB_PX: f32 = 7.0;
const SNAP_PX: f32 = 8.0;

#[derive(Clone, Copy, PartialEq)]
enum Edge {
    Left,
    Right,
}

#[derive(Clone, Copy)]
enum Drag {
    Scrub,
    /// Rubber-band selection from this point.
    Marquee {
        from: Pos2,
        additive: bool,
    },
    Trim {
        id: u64,
        edge: Edge,
        /// Source out point (right edge) or source length (left edge) at the start.
        orig: f64,
        /// Timeline time under the pointer at the start.
        start_t: f64,
        /// Where the playhead was. It follows the edge during the drag, so
        /// snapping to where it is now would hold the edge in place.
        playhead: f64,
    },
    Move {
        id: u64,
        kind: TrackKind,
        grab: f64,
        start_pos: Pos2,
        moved: bool,
        ghost: Option<(usize, f64)>,
    },
}

#[derive(Clone, Copy)]
struct Row {
    kind: TrackKind,
    track: usize,
    rect: Rect,
}

pub struct TimelineView {
    /// Pixels per second.
    pub zoom: f32,
    /// Timeline time at the left edge of the clip area.
    pub offset: f64,
    /// Selected clip id.
    pub selected: Option<u64>,
    /// Other selected clips (multi-select), besides `selected`.
    pub group: Vec<u64>,
    /// In and out marks (I / O keys), for exporting part of the timeline.
    pub mark_in: Option<f64>,
    pub mark_out: Option<f64>,
    drag: Option<Drag>,
    context_clip: Option<u64>,
    /// Marker whose note is open for editing.
    marker_open: Option<u64>,
    /// It was opened since the note box was last drawn.
    marker_opened_now: bool,
    /// Top of its flag on screen.
    marker_pos: Option<Pos2>,
    /// Something was copied, so the menus offer Paste.
    pub can_paste: bool,
}

impl Default for TimelineView {
    fn default() -> Self {
        Self {
            zoom: 40.0,
            offset: 0.0,
            selected: None,
            group: Vec::new(),
            mark_in: None,
            mark_out: None,
            drag: None,
            context_clip: None,
            marker_open: None,
            marker_opened_now: false,
            marker_pos: None,
            can_paste: false,
        }
    }
}

#[derive(Default)]
pub struct Output {
    pub seek: Option<f64>,
    /// The playhead is being dragged.
    pub scrubbing: bool,
    /// A context-menu action the app should run on a clip.
    pub action: Option<(ClipAction, u64)>,
    /// Paste was picked from a menu.
    pub paste: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ClipAction {
    Split,
    Cut,
    Copy,
    Delete,
    DetachAudio,
    ToggleAudio,
    Crop,
}

/// Waveform resolution: peaks per second of audio (see `thumbs::make_peaks`).
pub const PEAKS_PER_SECOND: f64 = 50.0;

/// Smallest zoom (pixels per second): enough to fit many hours on screen.
pub const MIN_ZOOM: f32 = 0.02;

impl TimelineView {
    /// Selects one clip (or none), dropping any multi-selection.
    pub fn select(&mut self, id: Option<u64>) {
        self.selected = id;
        self.group.clear();
    }

    pub fn edit_marker(&mut self, id: u64) {
        self.marker_open = Some(id);
        self.marker_opened_now = true;
    }

    pub fn close_marker(&mut self) {
        self.marker_open = None;
    }

    /// The marker being edited, where its flag is, and whether it was opened
    /// just now.
    pub fn editing_marker(&mut self) -> Option<(u64, Pos2, bool)> {
        let id = self.marker_open?;
        let at = self.marker_pos?;
        Some((id, at, std::mem::take(&mut self.marker_opened_now)))
    }

    /// The marked range, if both marks are set and in order.
    pub fn marks(&self) -> Option<(f64, f64)> {
        match (self.mark_in, self.mark_out) {
            (Some(a), Some(b)) if b - a > 0.01 => Some((a, b)),
            _ => None,
        }
    }

    pub fn is_selected(&self, id: u64) -> bool {
        self.selected == Some(id) || self.group.contains(&id)
    }

    /// Every selected clip id.
    pub fn all_selected(&self) -> Vec<u64> {
        self.selected
            .iter()
            .copied()
            .chain(self.group.iter().copied())
            .collect()
    }

    /// Ctrl/Shift-click: adds or removes a clip from the selection.
    fn toggle(&mut self, id: u64) {
        if self.selected == Some(id) {
            self.selected = if self.group.is_empty() {
                None
            } else {
                Some(self.group.remove(0))
            };
        } else if let Some(i) = self.group.iter().position(|g| *g == id) {
            self.group.remove(i);
        } else if let Some(old) = self.selected.replace(id) {
            self.group.push(old);
        }
    }

    /// Forgets selected clips that no longer exist.
    pub fn prune(&mut self, timeline: &Timeline) {
        self.group.retain(|id| timeline.find(*id).is_some());
        if self.selected.is_some_and(|id| timeline.find(id).is_none()) {
            self.selected = if self.group.is_empty() {
                None
            } else {
                Some(self.group.remove(0))
            };
        }
        let open = self.marker_open;
        if open.is_some_and(|id| timeline.markers.iter().all(|m| m.id != id)) {
            self.marker_open = None;
        }
    }

    pub fn fit(&mut self, duration: f64, width: f32) {
        if duration > 0.0 {
            self.zoom = ((width - HEADER_W - 40.0) / duration as f32).clamp(MIN_ZOOM, 2000.0);
            self.offset = 0.0;
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        timeline: &mut Timeline,
        history: &mut History,
        playhead: f64,
        playing: bool,
        fps: f64,
        thumbs: &Thumbnails,
    ) -> Output {
        let mut out = Output::default();
        let width = ui.available_width();
        let height = rows_height(timeline).max(ui.available_height());
        let (rect, resp) =
            ui.allocate_exact_size(Vec2::new(width, height), Sense::click_and_drag());
        let painter = ui.painter_at(rect);
        let duration = timeline.duration();
        let area = Rect::from_min_max(Pos2::new(rect.left() + HEADER_W, rect.top()), rect.max);

        // Zoom (Ctrl+wheel) around the pointer; scroll sideways with the wheel.
        // (Not `hovered`: a marker flag under the pointer would block it.)
        if resp.contains_pointer() {
            let (scroll, zoom_delta, pointer) =
                ui.input(|i| (i.smooth_scroll_delta, i.zoom_delta(), i.pointer.hover_pos()));
            if zoom_delta != 1.0 {
                let px = pointer.map_or(area.center().x, |p| p.x) - area.left();
                let t_at = self.offset + (px / self.zoom) as f64;
                self.zoom = (self.zoom * zoom_delta).clamp(MIN_ZOOM, 2000.0);
                self.offset = t_at - (px / self.zoom) as f64;
            } else if scroll.x != 0.0 || scroll.y != 0.0 {
                let delta = if scroll.x != 0.0 { scroll.x } else { scroll.y };
                self.offset -= (delta / self.zoom) as f64;
            }
        }
        let visible = (area.width() / self.zoom) as f64;
        if playing
            && self.drag.is_none()
            && (playhead < self.offset || playhead > self.offset + visible * 0.95)
        {
            self.offset = playhead - visible * 0.1;
        }
        self.offset = self.offset.clamp(0.0, (duration - visible * 0.5).max(0.0));

        let zoom = self.zoom;
        let offset = self.offset;
        let x_of = move |t: f64| area.left() + ((t - offset) as f32) * zoom;
        let t_of = move |x: f32| (offset + ((x - area.left()) / zoom) as f64).max(0.0);

        painter.rect_filled(rect, 8.0, theme::bg(5));
        self.paint_ruler(&painter, area, x_of, duration.max(visible));

        // Row layout: video tracks top-down (highest layer first), then audio.
        let mut rows = Vec::new();
        let mut y = rect.top() + RULER_H + 18.0;
        for track in (0..timeline.video.len()).rev() {
            rows.push(Row {
                kind: TrackKind::Video,
                track,
                rect: Rect::from_min_size(Pos2::new(rect.left(), y), Vec2::new(width, VIDEO_H)),
            });
            y += VIDEO_H + ROW_GAP;
        }
        for track in 0..timeline.audio.len() {
            rows.push(Row {
                kind: TrackKind::Audio,
                track,
                rect: Rect::from_min_size(Pos2::new(rect.left(), y), Vec2::new(width, AUDIO_H)),
            });
            y += AUDIO_H + ROW_GAP;
        }

        // Track headers and row backgrounds.
        for row in &rows {
            let content = Rect::from_min_max(Pos2::new(area.left(), row.rect.top()), row.rect.max);
            let main = Timeline::is_main(row.kind, row.track);
            painter.rect_filled(
                content,
                6.0,
                if main {
                    theme::bg(4)
                } else {
                    theme::bg(4).gamma_multiply(0.7)
                },
            );
            self.track_header(ui, &painter, row, timeline, history);
        }

        // Clips.
        // A drag only counts as one after the pointer has moved a few pixels,
        // so what it grabbed is what was under the pointer at the press.
        let press = resp
            .drag_started()
            .then(|| ui.input(|i| i.pointer.press_origin()))
            .flatten();
        let pointer = press.or_else(|| resp.hover_pos());
        let mut hover_rank = u8::MAX;
        let mut hover_edge: Option<(u64, Edge)> = None;
        let mut hover_clip: Option<(u64, TrackKind)> = None;
        // Dragging one clip of a multi-selection moves the whole selection.
        let moving: Vec<u64> = match self.drag {
            Some(Drag::Move {
                id, moved: true, ..
            }) if self.is_selected(id) => self
                .all_selected()
                .into_iter()
                .filter(|&m| {
                    timeline
                        .find(m)
                        .is_some_and(|r| !timeline.tracks(r.kind)[r.track].locked)
                })
                .collect(),
            Some(Drag::Move {
                id, moved: true, ..
            }) => vec![id],
            _ => vec![],
        };
        let group_move = moving.len() > 1;
        for row in &rows {
            let track = &timeline.tracks(row.kind)[row.track];
            let lane = row.rect.shrink2(Vec2::new(0.0, 2.0));
            for clip in &track.clips {
                let r = Rect::from_x_y_ranges(x_of(clip.start)..=x_of(clip.end()), lane.y_range())
                    .shrink2(Vec2::new(0.5, 0.0));
                if r.right() < area.left() || r.left() > area.right() {
                    continue;
                }
                let dim = moving.contains(&clip.id);
                self.paint_clip(
                    &painter.with_clip_rect(area),
                    r,
                    clip,
                    row.kind,
                    thumbs,
                    dim,
                );
                if let Some(p) = pointer {
                    if lane.y_range().contains(p.y) && p.x >= area.left() && !track.locked {
                        if let Some((hit, rank)) = hit_clip(r.x_range(), p.x) {
                            if rank < hover_rank {
                                hover_rank = rank;
                                (hover_edge, hover_clip) = match hit {
                                    Hit::Edge(e) => (Some((clip.id, e)), None),
                                    Hit::Body => (None, Some((clip.id, row.kind))),
                                };
                            }
                        }
                    }
                }
            }
        }

        if hover_edge.is_some() || matches!(self.drag, Some(Drag::Trim { .. })) {
            ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
        } else if matches!(self.drag, Some(Drag::Move { moved: true, .. })) {
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        } else if hover_clip.is_some() {
            ui.ctx().set_cursor_icon(CursorIcon::Grab);
        }

        let min_len = 1.0 / fps.max(1.0);
        let additive = ui.input(|i| i.modifiers.ctrl || i.modifiers.shift || i.modifiers.command);
        // If the button was released somewhere we never heard about (outside
        // the window), end the drag instead of following the pointer forever.
        if self.drag.is_some() && !resp.dragged() && !resp.drag_started() && !resp.drag_stopped() {
            self.drag = None;
        }
        if resp.drag_started() {
            let p = press.or(resp.interact_pointer_pos()).unwrap_or_default();
            let on_ruler = p.y < rect.top() + RULER_H + 14.0;
            self.drag = Some(if on_ruler || p.x < area.left() {
                Drag::Scrub
            } else if let Some((id, edge)) = hover_edge {
                history.record(timeline);
                self.select(Some(id));
                let c = timeline.get(timeline.find(id).unwrap()).unwrap();
                let orig = if edge == Edge::Left {
                    c.src_duration()
                } else {
                    c.src_out
                };
                Drag::Trim {
                    id,
                    edge,
                    orig,
                    start_t: t_of(p.x),
                    playhead,
                }
            } else if let Some((id, kind)) = hover_clip {
                if !self.is_selected(id) {
                    self.select(Some(id));
                }
                let c = timeline.get(timeline.find(id).unwrap()).unwrap();
                Drag::Move {
                    id,
                    kind,
                    grab: t_of(p.x) - c.start,
                    start_pos: p,
                    moved: false,
                    ghost: None,
                }
            } else {
                Drag::Marquee { from: p, additive }
            });
        }

        if resp.dragged() {
            if let Some(p) = resp.interact_pointer_pos() {
                match &mut self.drag {
                    Some(Drag::Scrub) => {
                        // Past either edge, scroll at a steady pace instead of
                        // jumping to wherever the pointer is.
                        let dt = ui.input(|i| i.stable_dt).min(0.05) as f64;
                        let speed = visible * 1.5 * dt;
                        if p.x > area.right() {
                            self.offset =
                                (self.offset + speed).min((duration - visible * 0.5).max(0.0));
                        } else if p.x < area.left() && self.offset > 0.0 {
                            self.offset = (self.offset - speed).max(0.0);
                        }
                        let x = p.x.clamp(area.left(), area.right());
                        let t = self.offset + ((x - area.left()) / zoom) as f64;
                        out.seek = Some(t.clamp(0.0, duration));
                        ui.ctx().request_repaint();
                    }
                    Some(Drag::Marquee { .. }) => {}
                    Some(Drag::Trim {
                        id,
                        edge,
                        orig,
                        start_t,
                        playhead,
                    }) => {
                        // Past either side, scroll so a clip can be stretched
                        // further than what is on screen.
                        let mut x = p.x;
                        let dt = ui.input(|i| i.stable_dt).min(0.05) as f64;
                        let speed = visible * 0.5 * dt;
                        if x > area.right() {
                            x = area.right();
                            self.offset =
                                (self.offset + speed).min((duration - visible * 0.5).max(0.0));
                            ui.ctx().request_repaint();
                        } else if x < area.left() && self.offset > 0.0 {
                            x = area.left();
                            self.offset = (self.offset - speed).max(0.0);
                            ui.ctx().request_repaint();
                        }
                        let pointer_t = self.offset + ((x - area.left()) / zoom) as f64;
                        if let Some(r) = timeline.find(*id) {
                            let mut delta = pointer_t - *start_t;
                            // Snap the moving edge to other edges and the playhead.
                            let c = timeline.get(r).unwrap();
                            // Pointer movement is timeline time; trims are in source time.
                            delta *= c.speed;
                            let target = |delta: f64| match edge {
                                Edge::Left => c.src_out - (*orig - delta),
                                Edge::Right => *orig + delta,
                            };
                            let edge_t = c.start + (target(delta) - c.src_in) / c.speed;
                            if let Some(s) =
                                snap(edge_t, &trim_edges(timeline, r, *edge), *playhead, zoom)
                                    .filter(|_| {
                                        // The main track closes up, so its left edges never move.
                                        *edge == Edge::Right || !Timeline::is_main(r.kind, r.track)
                                    })
                            {
                                delta += (s - edge_t) * c.speed;
                            }
                            let to = target(delta);
                            match edge {
                                Edge::Left => timeline.trim_start(r, to, min_len),
                                Edge::Right => timeline.trim_end(r, to, min_len),
                            }
                            let c = timeline.get(timeline.find(*id).unwrap()).unwrap();
                            out.seek = Some(match edge {
                                Edge::Left => c.start,
                                Edge::Right => c.end() - min_len,
                            });
                        }
                    }
                    Some(Drag::Move {
                        id,
                        kind,
                        grab,
                        start_pos,
                        moved,
                        ghost,
                    }) => {
                        if !*moved && p.distance(*start_pos) > 4.0 {
                            *moved = true;
                        }
                        if *moved {
                            if let Some(c) = timeline.find(*id).and_then(|r| timeline.get(r)) {
                                let len = c.duration();
                                let mut start = (t_of(p.x) - *grab).max(0.0);
                                let edges: Vec<f64> = if group_move {
                                    let mut e = vec![0.0];
                                    for c in
                                        timeline.all_clips().filter(|c| !moving.contains(&c.id))
                                    {
                                        e.push(c.start);
                                        e.push(c.end());
                                    }
                                    e
                                } else {
                                    timeline.edges(Some(*id))
                                };
                                if let Some(s) = snap(start, &edges, playhead, zoom) {
                                    start = s;
                                } else if let Some(s) = snap(start + len, &edges, playhead, zoom) {
                                    start = s - len;
                                }
                                let track = row_for(&rows, *kind, p.y, timeline);
                                *ghost = Some((track, start.max(0.0)));
                            }
                        }
                    }
                    None => {}
                }
            }
        }

        // Ghost of a clip being moved.
        if let Some(Drag::Move {
            id,
            kind,
            moved: true,
            ghost: Some((track, start)),
            ..
        }) = self.drag
        {
            if let Some(c) = timeline.find(id).and_then(|r| timeline.get(r)) {
                if group_move {
                    // The whole selection, shifted in time on its own tracks.
                    let delta = start - c.start;
                    let earliest = moving
                        .iter()
                        .filter_map(|&m| timeline.find(m).and_then(|r| timeline.get(r)))
                        .map(|c| c.start)
                        .fold(f64::MAX, f64::min);
                    let delta = delta.max(-earliest);
                    for &m in &moving {
                        if let Some(r) = timeline.find(m) {
                            let g = timeline.get(r).unwrap();
                            self.paint_ghost(
                                &painter.with_clip_rect(area),
                                &rows,
                                r.kind,
                                r.track,
                                x_of(g.start + delta),
                                x_of(g.start + delta + g.duration()),
                            );
                        }
                    }
                } else {
                    self.paint_ghost(
                        &painter.with_clip_rect(area),
                        &rows,
                        kind,
                        track,
                        x_of(start),
                        x_of(start + c.duration()),
                    );
                }
            }
        }

        // Rubber-band selection: every clip the box touches.
        if let Some(Drag::Marquee { from, additive }) = self.drag {
            if let Some(p) = resp.interact_pointer_pos() {
                let band = Rect::from_two_pos(from, p);
                let mut hits = Vec::new();
                for row in &rows {
                    let lane = row.rect.shrink2(Vec2::new(0.0, 2.0));
                    for clip in &timeline.tracks(row.kind)[row.track].clips {
                        let r = Rect::from_x_y_ranges(
                            x_of(clip.start)..=x_of(clip.end()),
                            lane.y_range(),
                        );
                        if r.intersects(band) {
                            hits.push(clip.id);
                        }
                    }
                }
                if !additive {
                    self.select(None);
                }
                for id in hits {
                    if !self.is_selected(id) {
                        if self.selected.is_none() {
                            self.selected = Some(id);
                        } else {
                            self.group.push(id);
                        }
                    }
                }
                let fill = theme::main().gamma_multiply(0.15);
                painter.rect_filled(band, 3.0, fill);
                painter.rect_stroke(
                    band,
                    3.0,
                    Stroke::new(1.0, theme::main_light()),
                    StrokeKind::Inside,
                );
            }
        }

        if resp.drag_stopped() {
            if let Some(Drag::Move {
                id,
                moved: true,
                ghost: Some((track, start)),
                ..
            }) = self.drag
            {
                if group_move {
                    if let Some(c) = timeline.find(id).and_then(|r| timeline.get(r)) {
                        let delta = start - c.start;
                        history.record(timeline);
                        timeline.move_group(&moving, delta);
                    }
                } else if let Some(r) = timeline.find(id) {
                    history.record(timeline);
                    timeline.move_clip(r, track, start);
                }
            }
            self.drag = None;
        }

        if resp.clicked() {
            if let Some(p) = resp.interact_pointer_pos() {
                match hover_clip.or(hover_edge.map(|(id, _)| (id, TrackKind::Video))) {
                    Some((id, _)) if additive => self.toggle(id),
                    Some((id, _)) => self.select(Some(id)),
                    None => {
                        if !additive {
                            self.select(None);
                        }
                        if p.x >= area.left() {
                            out.seek = Some(t_of(p.x).min(duration));
                        }
                    }
                }
            }
        }
        if resp.secondary_clicked() {
            self.context_clip = hover_clip.map(|(id, _)| id);
            if let Some(id) = self.context_clip {
                if !self.is_selected(id) {
                    self.select(Some(id));
                }
            }
        }
        let can_paste = self.can_paste;
        let paste_item = |ui: &mut egui::Ui, out: &mut Output| {
            if can_paste && ui.button("📋 Paste at playhead").clicked() {
                out.paste = true;
                ui.close();
            }
        };
        if let Some(id) = self.context_clip {
            let clip = timeline.find(id).and_then(|r| timeline.get(r)).cloned();
            resp.context_menu(|ui| {
                let Some(clip) = &clip else { return };
                if ui.button("✂ Split at playhead").clicked() {
                    out.action = Some((ClipAction::Split, id));
                    ui.close();
                }
                if ui.button("✂ Cut").clicked() {
                    out.action = Some((ClipAction::Cut, id));
                    ui.close();
                }
                if ui.button("🗐 Copy").clicked() {
                    out.action = Some((ClipAction::Copy, id));
                    ui.close();
                }
                paste_item(ui, &mut out);
                let on_video = timeline
                    .find(id)
                    .is_some_and(|r| r.kind == TrackKind::Video);
                if on_video
                    && clip.media.video.is_some()
                    && !clip.is_text()
                    && ui.button("⛶ Crop").clicked()
                {
                    out.action = Some((ClipAction::Crop, id));
                    ui.close();
                }
                if clip.media.video.is_some() && clip.media.audio.is_some() {
                    let is_video_track = timeline
                        .find(id)
                        .is_some_and(|r| r.kind == TrackKind::Video);
                    if is_video_track && !clip.audio_muted && ui.button("🎵 Detach audio").clicked()
                    {
                        out.action = Some((ClipAction::DetachAudio, id));
                        ui.close();
                    }
                    let label = if clip.audio_muted {
                        "🔊 Unmute clip audio"
                    } else {
                        "🔇 Mute clip audio"
                    };
                    if ui.button(label).clicked() {
                        out.action = Some((ClipAction::ToggleAudio, id));
                        ui.close();
                    }
                }
                if ui.button("🗑 Delete").clicked() {
                    out.action = Some((ClipAction::Delete, id));
                    ui.close();
                }
            });
        } else if can_paste {
            resp.context_menu(|ui| paste_item(ui, &mut out));
        }

        // Files dragged in from the media bin (one or several).
        if let Some(files) = egui::DragAndDrop::payload::<MediaDrag>(ui.ctx()) {
            if let Some(p) = ui.ctx().pointer_hover_pos().filter(|p| rect.contains(*p)) {
                let start = t_of(p.x);
                let mut t = start;
                let mut placed = Vec::new();
                for media in &files.0 {
                    let kind = if media.video.is_some() {
                        TrackKind::Video
                    } else {
                        TrackKind::Audio
                    };
                    let track = row_for(&rows, kind, p.y, timeline);
                    let len = if media.is_image() {
                        crate::model::IMAGE_CLIP_SECONDS
                    } else {
                        media.duration_s
                    };
                    self.paint_ghost(
                        &painter.with_clip_rect(area),
                        &rows,
                        kind,
                        track,
                        x_of(t),
                        x_of(t + len),
                    );
                    placed.push((media.clone(), kind, track, t));
                    t += len;
                }
                if ui.input(|i| i.pointer.any_released())
                    && egui::DragAndDrop::take_payload::<MediaDrag>(ui.ctx()).is_some()
                {
                    history.record(timeline);
                    let mut ids = Vec::new();
                    for (media, kind, track, at) in placed {
                        // On the magnetic main track each file goes after the previous one.
                        let at = if Timeline::is_main(kind, track) {
                            ids.last()
                                .and_then(|id| timeline.find(*id))
                                .and_then(|r| timeline.get(r))
                                .map_or(at, |c| c.end() - 0.001)
                        } else {
                            at
                        };
                        ids.push(timeline.insert(media, kind, track, at));
                    }
                    self.select(ids.first().copied());
                    self.group = ids.into_iter().skip(1).collect();
                }
            }
        }

        // In/out marks: a band on the ruler and flags at each end.
        let ruler_band = |a: f64, b: f64| {
            Rect::from_x_y_ranges(
                x_of(a).max(area.left())..=x_of(b).min(area.right()),
                (rect.top() + RULER_H - 6.0)..=(rect.top() + RULER_H),
            )
        };
        let mark_color = theme::main_light();
        if let Some((a, b)) = self.marks() {
            painter.rect_filled(ruler_band(a, b), 2.0, mark_color.gamma_multiply(0.6));
            painter.rect_filled(
                Rect::from_x_y_ranges(x_of(a)..=x_of(b), (rect.top() + RULER_H)..=rect.bottom()),
                0.0,
                mark_color.gamma_multiply(0.06),
            );
        }
        for (m, label) in [(self.mark_in, "I"), (self.mark_out, "O")] {
            if let Some(t) = m {
                let x = x_of(t);
                if area.x_range().contains(x) {
                    painter.vline(
                        x,
                        (rect.top() + 2.0)..=rect.bottom(),
                        Stroke::new(1.0, mark_color),
                    );
                    painter.text(
                        Pos2::new(x + 3.0, rect.top() + 2.0),
                        Align2::LEFT_TOP,
                        label,
                        FontId::proportional(10.0),
                        mark_color,
                    );
                }
            }
        }

        if let Some(t) = self.show_markers(ui, &painter, area, timeline, history, playhead) {
            out.seek = Some(t);
        }

        // Playhead: a line with a rounded handle on the ruler.
        let x = x_of(playhead);
        if area.x_range().contains(x) {
            let color = theme::accent();
            painter.line_segment(
                [Pos2::new(x, rect.top() + 4.0), Pos2::new(x, rect.bottom())],
                Stroke::new(2.0, color),
            );
            let handle =
                Rect::from_center_size(Pos2::new(x, rect.top() + 10.0), Vec2::new(12.0, 16.0));
            painter.rect_filled(handle, 4.0, color);
        }
        if timeline.is_empty() {
            painter.text(
                rows[0].rect.center() + Vec2::new(HEADER_W / 2.0, 0.0),
                Align2::CENTER_CENTER,
                "Drag files here from the media bin, or double-click them",
                FontId::proportional(13.0),
                Color32::from_gray(130),
            );
        }
        out.scrubbing = matches!(self.drag, Some(Drag::Scrub));
        out
    }

    /// Marker flags with their notes. Returns a time to seek to when one is
    /// clicked.
    fn show_markers(
        &mut self,
        ui: &egui::Ui,
        painter: &egui::Painter,
        area: Rect,
        timeline: &mut Timeline,
        history: &mut History,
        playhead: f64,
    ) -> Option<f64> {
        let mut seek = None;
        let painter = painter.with_clip_rect(area);
        let color = theme::marker();
        let top = area.top() + RULER_H + 1.0;
        let x_of = |t: f64| area.left() + ((t - self.offset) as f32) * self.zoom;
        let mut markers = timeline.markers.clone();
        markers.sort_by(|a, b| a.t.total_cmp(&b.t));
        let mut open_pos = None;
        let mut opened = None;
        for (i, m) in markers.iter().enumerate() {
            let x = x_of(m.t);
            // The note is cut short where the next flag starts.
            let next = markers.get(i + 1).map_or(f32::INFINITY, |n| x_of(n.t));
            let room = (next - x - 1.0).clamp(FLAG_MIN_W, FLAG_MAX_W);
            if self.marker_open == Some(m.id) {
                open_pos = Some(Pos2::new(
                    x.clamp(area.left(), area.right()),
                    area.top() - 2.0,
                ));
            }
            if x > area.right() || x + room < area.left() {
                continue;
            }
            let mut flag = Rect::from_min_size(Pos2::new(x, top), Vec2::new(FLAG_MIN_W, FLAG_H));
            let mut text = None;
            if !m.note.is_empty() && room > 24.0 {
                let mut job = egui::text::LayoutJob::simple_singleline(
                    m.note.clone(),
                    FontId::proportional(10.5),
                    Color32::from_gray(20),
                );
                job.wrap = egui::text::TextWrapping::truncate_at_width(room - 10.0);
                let galley = painter.layout_job(job);
                flag.set_width(galley.size().x + 10.0);
                text = Some(galley);
            }

            let hit = flag.intersect(area);
            let resp = ui
                .interact(
                    hit,
                    ui.scope_id().with(("marker", m.id)),
                    Sense::click_and_drag(),
                )
                .on_hover_cursor(CursorIcon::PointingHand);
            if resp.drag_started() {
                history.record(timeline);
            }
            if resp.dragged() {
                if let Some(p) = resp.interact_pointer_pos() {
                    // Keep the flag under the point where it was grabbed.
                    let grab = ui
                        .input(|i| i.pointer.press_origin())
                        .map_or(0.0, |o| o.x - resp.rect.left());
                    let id = resp.id.with("grab");
                    let grab = if resp.drag_started() {
                        ui.data_mut(|d| d.insert_temp(id, grab));
                        grab
                    } else {
                        ui.data(|d| d.get_temp(id)).unwrap_or(0.0)
                    };
                    let t = self.offset + ((p.x - grab - area.left()) / self.zoom) as f64;
                    let t = snap(t, &timeline.edges(None), playhead, self.zoom).unwrap_or(t);
                    timeline.move_marker(m.id, t.clamp(0.0, timeline.duration()));
                }
            }
            if resp.clicked() {
                seek = Some(m.t);
                opened = Some(m.id);
            }

            let active = resp.hovered() || resp.dragged() || self.marker_open == Some(m.id);
            let fill = if active {
                color
            } else {
                color.gamma_multiply(0.85)
            };
            painter.vline(
                x,
                top..=area.bottom(),
                Stroke::new(1.0, color.gamma_multiply(if active { 0.9 } else { 0.45 })),
            );
            let round = egui::CornerRadius {
                nw: 0,
                ne: 4,
                sw: 0,
                se: 4,
            };
            painter.rect_filled(flag, round, fill);
            if let Some(g) = text {
                let y = flag.center().y - g.size().y / 2.0;
                painter.galley(Pos2::new(x + 5.0, y), g, Color32::from_gray(20));
            }
            if !resp.dragged() && self.marker_open != Some(m.id) {
                let time = crate::probe::format_duration(m.t);
                resp.on_hover_text(if m.note.is_empty() {
                    time
                } else {
                    format!("{time}  {}", m.note)
                });
            }
        }
        self.marker_pos = open_pos;
        if let Some(id) = opened {
            self.edit_marker(id);
            // The note box appears once the flag's place is known, next frame.
            self.marker_pos = None;
            ui.ctx().request_repaint();
        }
        seek
    }

    fn track_header(
        &self,
        ui: &egui::Ui,
        painter: &egui::Painter,
        row: &Row,
        timeline: &mut Timeline,
        history: &mut History,
    ) {
        let header =
            Rect::from_min_size(row.rect.min, Vec2::new(HEADER_W - 6.0, row.rect.height()));
        painter.rect_filled(header, 6.0, theme::bg(3));
        let name = match row.kind {
            TrackKind::Video if row.track == 0 => "Main".to_string(),
            TrackKind::Video => format!("V{}", row.track + 1),
            TrackKind::Audio => format!("A{}", row.track + 1),
        };
        painter.text(
            header.left_top() + Vec2::new(8.0, 6.0),
            Align2::LEFT_TOP,
            name,
            FontId::proportional(11.5),
            Color32::from_gray(200),
        );

        // Toggle icons along the bottom of the header.
        let track = &timeline.tracks(row.kind)[row.track];
        let mut icons: Vec<(&str, bool, u8)> = Vec::new();
        if row.kind == TrackKind::Video {
            icons.push((if track.hidden { "🚫" } else { "👁" }, track.hidden, 0));
        }
        icons.push((if track.muted { "🔇" } else { "🔊" }, track.muted, 1));
        icons.push((if track.locked { "🔒" } else { "🔓" }, track.locked, 2));
        let mut x = header.left() + 6.0;
        for (icon, active, what) in icons {
            let r =
                Rect::from_min_size(Pos2::new(x, header.bottom() - 22.0), Vec2::new(20.0, 18.0));
            let id = ui
                .scope_id()
                .with(("track_toggle", row.kind, row.track, what));
            let resp = ui.interact(r, id, Sense::click());
            if resp.hovered() {
                painter.rect_filled(r, 4.0, theme::bg(2));
            }
            let color = if active {
                theme::accent()
            } else {
                Color32::from_gray(150)
            };
            painter.text(
                r.center(),
                Align2::CENTER_CENTER,
                icon,
                FontId::proportional(11.0),
                color,
            );
            if resp.clicked() {
                history.record(timeline);
                let t = &mut timeline.tracks_mut(row.kind)[row.track];
                match what {
                    0 => t.hidden = !t.hidden,
                    1 => t.muted = !t.muted,
                    _ => t.locked = !t.locked,
                }
            }
            resp.on_hover_text(match what {
                0 => "Show / hide track",
                1 => "Mute track",
                _ => "Lock track",
            });
            x += 24.0;
        }
    }

    fn paint_ghost(
        &self,
        painter: &egui::Painter,
        rows: &[Row],
        kind: TrackKind,
        track: usize,
        x0: f32,
        x1: f32,
    ) {
        let lane = match rows.iter().find(|r| r.kind == kind && r.track == track) {
            Some(r) => r.rect.shrink2(Vec2::new(0.0, 2.0)),
            None => {
                // A new track: above the top video row, or below the last audio row.
                let edge = if kind == TrackKind::Video {
                    rows.first().map_or(0.0, |r| r.rect.top() - 16.0)
                } else {
                    rows.last().map_or(0.0, |r| r.rect.bottom() + 2.0)
                };
                Rect::from_min_size(Pos2::new(x0, edge), Vec2::new(1.0, 14.0))
            }
        };
        let r = Rect::from_x_y_ranges(x0..=x1, lane.y_range());
        painter.rect_filled(r, 6.0, theme::main().gamma_multiply(0.35));
        painter.rect_stroke(
            r,
            6.0,
            Stroke::new(2.0, theme::main_light()),
            StrokeKind::Inside,
        );
    }

    fn paint_clip(
        &self,
        painter: &egui::Painter,
        r: Rect,
        clip: &Clip,
        kind: TrackKind,
        thumbs: &Thumbnails,
        dim: bool,
    ) {
        let radius = 6.0;
        let audio_row = kind == TrackKind::Audio;
        let base = if audio_row {
            theme::accent().gamma_multiply(0.35)
        } else if clip.is_text() {
            theme::hsl(174.0, 0.15, 0.30)
        } else {
            theme::main_dark()
        };
        painter.rect_filled(r, radius, base);
        let clipped = painter.with_clip_rect(r.shrink(1.0).intersect(painter.clip_rect()));
        if let Some(style) = &clip.text {
            let line = style.content.lines().next().unwrap_or_default();
            clipped.text(
                Pos2::new(r.left() + 8.0, (r.top() + 17.0 + r.bottom()) / 2.0),
                Align2::LEFT_CENTER,
                line,
                FontId::proportional(14.0),
                Color32::WHITE,
            );
        } else if !audio_row {
            // Filmstrip: tile frames across the clip, each showing its source time.
            if let Some(strip) = thumbs.get(clip.path()) {
                let tile_w = r.height() * 16.0 / 9.0;
                let mut x = r.left();
                while x < r.right() && x < painter.clip_rect().right() {
                    if x + tile_w >= painter.clip_rect().left() {
                        let t = clip.src_in + ((x - r.left()) / self.zoom) as f64 * clip.speed;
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
        }
        if audio_row || clip.media.video.is_none() {
            if let Some(peaks) = thumbs.peaks(clip.path()) {
                let wave = Rect::from_min_max(
                    Pos2::new(r.left(), r.top() + 18.0),
                    Pos2::new(r.right(), r.bottom() - 2.0),
                );
                self.paint_wave(&clipped, wave, clip, peaks);
            }
        }
        // Name bar.
        let bar = Rect::from_min_max(r.left_top(), Pos2::new(r.right(), r.top() + 17.0));
        clipped.rect_filled(
            bar,
            egui::CornerRadius {
                nw: radius as u8,
                ne: radius as u8,
                sw: 0,
                se: 0,
            },
            Color32::from_black_alpha(140),
        );
        let text_rect = bar.shrink2(Vec2::new(6.0, 0.0));
        if text_rect.width() > 16.0 {
            let muted = if clip.audio_muted && !audio_row {
                "🔇 "
            } else {
                ""
            };
            let speed = if (clip.speed - 1.0).abs() > 1e-6 {
                format!("  ·  {}×", fmt_speed(clip.speed))
            } else {
                String::new()
            };
            let name = if clip.is_text() {
                "Text".to_string()
            } else {
                clip.media.file_name()
            };
            let label = format!(
                "{muted}{name}  ·  {}{speed}",
                crate::probe::format_duration(clip.duration())
            );
            painter
                .with_clip_rect(text_rect.intersect(painter.clip_rect()))
                .text(
                    text_rect.left_center(),
                    Align2::LEFT_CENTER,
                    label,
                    FontId::proportional(11.0),
                    Color32::WHITE,
                );
        }
        // Fade ramps.
        for (fade, left) in [(clip.fade_in, true), (clip.fade_out, false)] {
            if fade > 0.0 {
                let w = (fade as f32 * self.zoom).min(r.width());
                let (a, b) = if left {
                    (r.left_bottom(), Pos2::new(r.left() + w, r.top()))
                } else {
                    (Pos2::new(r.right() - w, r.top()), r.right_bottom())
                };
                clipped.line_segment([a, b], Stroke::new(1.5, Color32::from_white_alpha(200)));
            }
        }
        // Picture fades: a dark wedge at each end.
        for (fade, left) in [(clip.picture_fade_in, true), (clip.picture_fade_out, false)] {
            if fade > 0.0 && !audio_row {
                let w = (fade as f32 * self.zoom).min(r.width());
                let (x0, x1) = if left {
                    (r.left(), r.left() + w)
                } else {
                    (r.right(), r.right() - w)
                };
                let pts = vec![
                    Pos2::new(x0, r.top() + 17.0),
                    Pos2::new(x1, r.top() + 17.0),
                    Pos2::new(x0, r.bottom()),
                ];
                clipped.add(egui::Shape::convex_polygon(
                    pts,
                    Color32::from_black_alpha(150),
                    Stroke::NONE,
                ));
            }
        }
        // Cross-fade with the previous clip: an X over the overlap.
        if clip.xfade > 0.0 {
            let w = (clip.xfade as f32 * self.zoom).min(r.width());
            let x = Rect::from_min_max(r.left_top(), Pos2::new(r.left() + w, r.bottom()));
            painter.rect_filled(x, 4.0, Color32::from_black_alpha(110));
            let st = Stroke::new(1.5, theme::accent());
            painter.line_segment([x.left_top(), x.right_bottom()], st);
            painter.line_segment([x.left_bottom(), x.right_top()], st);
        }
        if dim {
            painter.rect_filled(r, radius, Color32::from_black_alpha(140));
        }
        let (w, c) = if self.is_selected(clip.id) {
            (2.0, theme::main_light())
        } else {
            (1.0, Color32::from_black_alpha(120))
        };
        painter.rect_stroke(r, radius, Stroke::new(w, c), StrokeKind::Inside);
    }

    fn paint_wave(&self, painter: &egui::Painter, r: Rect, clip: &Clip, peaks: &[u8]) {
        let mid = r.center().y;
        let half = r.height() / 2.0;
        let color = theme::accent().gamma_multiply(0.9);
        let x0 = r.left().max(painter.clip_rect().left());
        let x1 = r.right().min(painter.clip_rect().right());
        let mut x = x0;
        while x < x1 {
            let t0 = clip.src_in + ((x - r.left()) / self.zoom) as f64 * clip.speed;
            let t1 = clip.src_in + ((x + 2.0 - r.left()) / self.zoom) as f64 * clip.speed;
            let i0 = (t0 * PEAKS_PER_SECOND) as usize;
            let i1 = ((t1 * PEAKS_PER_SECOND) as usize)
                .max(i0 + 1)
                .min(peaks.len());
            let peak = peaks
                .get(i0..i1)
                .and_then(|s| s.iter().max())
                .copied()
                .unwrap_or(0);
            // Square root makes quiet audio visible, roughly like a loudness scale.
            let level = (peak as f32 / 255.0 * clip.volume).sqrt().min(1.0);
            let h = (level * half).max(0.5);
            painter.line_segment(
                [Pos2::new(x, mid - h), Pos2::new(x, mid + h)],
                Stroke::new(1.5, color),
            );
            x += 2.0;
        }
    }

    fn paint_ruler(
        &self,
        painter: &egui::Painter,
        area: Rect,
        x_of: impl Fn(f64) -> f32,
        until: f64,
    ) {
        // Pick a tick step that leaves ~80 px between labels.
        let steps = [
            0.1, 0.25, 0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 900.0,
            1800.0, 3600.0, 7200.0,
        ];
        let step = steps
            .into_iter()
            .find(|s| (*s as f32) * self.zoom >= 80.0)
            .unwrap_or(7200.0);
        let mut t = (self.offset / step).floor() * step;
        while t <= until + step {
            let x = x_of(t);
            if x > area.right() {
                break;
            }
            if x >= area.left() - 1.0 {
                painter.line_segment(
                    [
                        Pos2::new(x, area.top() + RULER_H - 8.0),
                        Pos2::new(x, area.top() + RULER_H),
                    ],
                    Stroke::new(1.0, Color32::from_gray(110)),
                );
                painter.text(
                    Pos2::new(x + 3.0, area.top() + 3.0),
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

/// The track of `kind` under height `y`. Above the top video row (or below
/// the last audio row) means "a new track".
fn row_for(rows: &[Row], kind: TrackKind, y: f32, timeline: &Timeline) -> usize {
    let same: Vec<&Row> = rows.iter().filter(|r| r.kind == kind).collect();
    if let Some(r) = same.iter().find(|r| {
        r.rect
            .expand2(Vec2::new(0.0, ROW_GAP))
            .y_range()
            .contains(y)
    }) {
        return r.track;
    }
    let n = timeline.tracks(kind).len();
    match kind {
        TrackKind::Video if same.first().is_some_and(|r| y < r.rect.top()) => n,
        TrackKind::Audio if same.last().is_some_and(|r| y > r.rect.bottom()) => n,
        // Pointer over the other kind's rows: nearest row of this kind.
        TrackKind::Video => 0,
        TrackKind::Audio => 0,
    }
}

enum Hit {
    Edge(Edge),
    Body,
}

/// What of a clip spanning `span` is at `x`, with a rank (lower wins) for
/// choosing between neighbours: the clip under the pointer comes first, so
/// both edges at a cut can be grabbed.
fn hit_clip(span: egui::Rangef, x: f32) -> Option<(Hit, u8)> {
    let (l, r) = ((x - span.min).abs(), (x - span.max).abs());
    let (edge, dist) = if l < r {
        (Edge::Left, l)
    } else {
        (Edge::Right, r)
    };
    if span.contains(x) {
        // Leave the middle of a short clip free for moving it.
        if dist < EDGE_GRAB_PX.min(span.span() / 3.0) {
            Some((Hit::Edge(edge), 0))
        } else {
            Some((Hit::Body, 1))
        }
    } else {
        (dist < EDGE_GRAB_PX).then(|| (Hit::Edge(edge), 2 + dist as u8))
    }
}

/// Times a trimmed edge can snap to. Later clips on the main track move
/// along with the edge, so they are left out.
fn trim_edges(timeline: &Timeline, r: ClipRef, edge: Edge) -> Vec<f64> {
    let id = timeline.get(r).map(|c| c.id);
    if edge == Edge::Left || !Timeline::is_main(r.kind, r.track) {
        return timeline.edges(id);
    }
    let later = &timeline.video[0].clips[r.clip..];
    let mut out = vec![0.0];
    for c in timeline.all_clips() {
        if !later.iter().any(|l| l.id == c.id) {
            out.extend([c.start, c.end()]);
        }
    }
    out
}

fn snap(t: f64, edges: &[f64], playhead: f64, zoom: f32) -> Option<f64> {
    let limit = (SNAP_PX / zoom) as f64;
    edges
        .iter()
        .copied()
        .chain(std::iter::once(playhead))
        .filter(|e| (e - t).abs() < limit)
        .min_by(|a, b| (a - t).abs().total_cmp(&(b - t).abs()))
}

fn ruler_label(t: f64, step: f64) -> String {
    let m = (t / 60.0) as u64;
    let s = t % 60.0;
    if t >= 3600.0 {
        format!("{}:{:02}:{:02}", m / 60, m % 60, s.round() as u64)
    } else if step < 1.0 {
        format!("{m}:{s:04.1}")
    } else {
        format!("{m}:{:02}", s.round() as u64)
    }
}

/// "2", "0.5", "1.25": a speed without trailing zeros.
pub fn fmt_speed(s: f64) -> String {
    let t = format!("{s:.2}");
    t.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// Height the timeline needs to show every track.
pub fn rows_height(timeline: &Timeline) -> f32 {
    RULER_H
        + timeline.video.len() as f32 * (VIDEO_H + ROW_GAP)
        + timeline.audio.len() as f32 * (AUDIO_H + ROW_GAP)
        + 20.0 // room to drop onto a new track
        + 8.0
}

/// Media being dragged from the bin onto the timeline.
pub struct MediaDrag(pub Vec<Arc<MediaInfo>>);

/// Media bin tiles call this to let their media be dragged onto the timeline.
pub fn set_drag_payload(resp: &egui::Response, media: Vec<Arc<MediaInfo>>) {
    resp.dnd_set_drag_payload(MediaDrag(media));
}

/// Resolves the selected clip id to its address.
pub fn selected_ref(view: &TimelineView, timeline: &Timeline) -> Option<ClipRef> {
    view.selected.and_then(|id| timeline.find(id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapping_prefers_the_closest_edge() {
        assert_eq!(snap(10.03, &[0.0, 10.0, 10.1], 50.0, 100.0), Some(10.0));
        assert_eq!(snap(10.5, &[0.0, 10.0], 50.0, 100.0), None);
        assert_eq!(snap(49.99, &[0.0], 50.0, 100.0), Some(50.0));
    }

    /// Drives the real widget with a mouse, with the playhead following
    /// seeks like it does in the app.
    struct Mouse {
        ctx: egui::Context,
        thumbs: Thumbnails,
        view: TimelineView,
        history: History,
        playhead: f64,
        time: f64,
        left: f32,
    }

    impl Mouse {
        fn new(timeline: &mut Timeline) -> Self {
            let ctx = egui::Context::default();
            let mut m = Self {
                thumbs: Thumbnails::new(ctx.clone()),
                ctx,
                view: TimelineView::default(),
                history: History::default(),
                playhead: 0.0,
                time: 0.0,
                left: 0.0,
            };
            m.frame(timeline, vec![]);
            m
        }

        fn frame(&mut self, timeline: &mut Timeline, events: Vec<egui::Event>) {
            self.time += 1.0 / 60.0;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1200.0, 300.0))),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            let ctx = self.ctx.clone();
            let mut full = ctx.run_ui(input, |ui| {
                self.left = ui.available_rect_before_wrap().left() + HEADER_W;
                let out = self.view.show(
                    ui,
                    timeline,
                    &mut self.history,
                    self.playhead,
                    false,
                    30.0,
                    &self.thumbs,
                );
                if let Some(t) = out.seek {
                    self.playhead = t;
                }
            });
            full.textures_delta.clear();
        }

        /// Presses `nudge` pixels from time `at` on the video row `row` (from the
        /// top), and moves by `dx` pixels, `step` at a time.
        fn drag(&mut self, tl: &mut Timeline, row: usize, at: f64, nudge: f32, dx: f32, step: f32) {
            let y = RULER_H + 18.0 + (VIDEO_H + ROW_GAP) * row as f32 + VIDEO_H / 2.0;
            let mut pos = Pos2::new(self.left + at as f32 * self.view.zoom + nudge, y);
            let button = |pos, pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            };
            self.frame(tl, vec![egui::Event::PointerMoved(pos)]);
            self.frame(tl, vec![button(pos, true)]);
            let n = (dx.abs() / step).round() as i32;
            for _ in 0..n {
                pos.x += dx / n as f32;
                self.frame(tl, vec![egui::Event::PointerMoved(pos)]);
            }
            // Holding still must not move the edge.
            for _ in 0..5 {
                self.frame(tl, vec![]);
            }
            self.frame(tl, vec![button(pos, false)]);
            self.frame(tl, vec![]);
        }
    }

    fn text(start: f64) -> Clip {
        let mut c = Clip::new_text((1920, 1080), Default::default());
        c.start = start;
        c
    }

    fn span(t: &Timeline, id: u64) -> (f64, f64) {
        let c = t.get(t.find(id).unwrap()).unwrap();
        ((c.start * 1e3).round() / 1e3, (c.end() * 1e3).round() / 1e3)
    }

    /// A 5 s text at 10 s on the overlay track.
    fn one_text() -> (Timeline, u64) {
        let mut t = Timeline::default();
        let c = text(10.0);
        let id = c.id;
        t.place_clip(c, TrackKind::Video, 1);
        (t, id)
    }

    // 40 pixels are one second.
    #[test]
    fn text_edges_stretch_at_any_mouse_speed() {
        for step in [1.0, 3.0, 10.0, 60.0] {
            for nudge in [-5.0, 0.0, 5.0] {
                let (mut t, id) = one_text();
                let mut m = Mouse::new(&mut t);
                m.drag(&mut t, 0, 15.0, nudge, 120.0, step);
                assert_eq!(span(&t, id), (10.0, 18.0), "right, {step} {nudge}");
                m.drag(&mut t, 0, 10.0, nudge, -120.0, step);
                assert_eq!(span(&t, id), (7.0, 18.0), "left, {step} {nudge}");
                m.drag(&mut t, 0, 18.0, nudge, -60.0, step);
                assert_eq!(span(&t, id), (7.0, 16.5), "shorter, {step} {nudge}");
                assert!(m.history.undo(&mut t));
                assert_eq!(span(&t, id), (7.0, 18.0), "one undo per drag");
            }
        }
    }

    #[test]
    fn stretching_past_the_window_scrolls() {
        let (mut t, id) = one_text();
        let mut m = Mouse::new(&mut t);
        // The window ends at about 27 s; two seconds of frames past its edge.
        m.drag(&mut t, 0, 15.0, 0.0, 720.0, 6.0);
        let (start, end) = span(&t, id);
        assert!(start == 10.0 && end > 28.0, "{start} {end}");
        assert!(m.view.offset > 0.0);
    }

    #[test]
    fn main_track_text_stretches_next_to_other_clips() {
        for step in [1.0, 60.0] {
            let mut t = Timeline::default();
            for _ in 0..3 {
                t.place_clip(text(0.0), TrackKind::Video, 0);
            }
            let ids: Vec<u64> = t.video[0].clips.iter().map(|c| c.id).collect();
            let mut m = Mouse::new(&mut t);
            // Just left of the cut is the first clip's right edge.
            m.drag(&mut t, 0, 5.0, -3.0, 50.0, step);
            assert_eq!(span(&t, ids[0]), (0.0, 6.25));
            assert_eq!(span(&t, ids[1]), (6.25, 11.25));
            // Just right of it is the second clip's left edge.
            m.drag(&mut t, 0, 6.25, 3.0, -50.0, step);
            assert_eq!(span(&t, ids[1]), (6.25, 12.5));
            m.drag(&mut t, 0, 6.25, 3.0, 50.0, step);
            assert_eq!(span(&t, ids[1]), (6.25, 11.25));
            assert_eq!(span(&t, ids[2]), (11.25, 16.25));
        }
    }

    #[test]
    fn stretching_snaps_to_the_playhead_and_stops_at_neighbours() {
        let (mut t, id) = one_text();
        t.place_clip(text(20.0), TrackKind::Video, 1);
        let mut m = Mouse::new(&mut t);
        m.playhead = 17.0;
        m.drag(&mut t, 0, 15.0, 0.0, 77.0, 1.0);
        assert_eq!(span(&t, id), (10.0, 17.0));
        m.drag(&mut t, 0, 17.0, 0.0, 400.0, 10.0);
        assert_eq!(span(&t, id), (10.0, 20.0));
        // The middle still moves the clip.
        m.drag(&mut t, 0, 15.0, 0.0, -100.0, 10.0);
        assert_eq!(span(&t, id), (7.5, 17.5));
    }
}

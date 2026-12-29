//! Colours and custom animated widgets.
//!
//! Palette: main colour #24B3A7. Darker and lighter shades divide and multiply
//! its HSL lightness by the golden ratio; the accent is the logo's gold. Backgrounds keep the main hue with saturation and
//! lightness stepped down by powers of the golden ratio.

use egui::{
    emath::TSTransform, lerp, pos2, vec2, Color32, CornerRadius, Order, Pos2, Rect, Response,
    Sense, Stroke, StrokeKind, Ui, Widget,
};

pub const PHI: f32 = 1.618_034;

/// #24B3A7 in HSL.
const MAIN_H: f32 = 174.97;
const MAIN_S: f32 = 0.665;
const MAIN_L: f32 = 0.4216;

pub fn hsl(h: f32, s: f32, l: f32) -> Color32 {
    let h = h.rem_euclid(360.0) / 360.0;
    let (s, l) = (s.clamp(0.0, 1.0), l.clamp(0.0, 1.0));
    let q = if l < 0.5 {
        l * (1.0 + s)
    } else {
        l + s - l * s
    };
    let p = 2.0 * l - q;
    let ch = |mut t: f32| {
        t = t.rem_euclid(1.0);
        let v = if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 0.5 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        };
        (v * 255.0).round() as u8
    };
    Color32::from_rgb(ch(h + 1.0 / 3.0), ch(h), ch(h - 1.0 / 3.0))
}

pub fn main() -> Color32 {
    Color32::from_rgb(0x24, 0xB3, 0xA7)
}
pub fn main_dark() -> Color32 {
    hsl(MAIN_H, MAIN_S, MAIN_L / PHI)
}
pub fn main_light() -> Color32 {
    hsl(MAIN_H, MAIN_S, MAIN_L * PHI)
}
/// Gold from the logo, used for the playhead and highlights.
pub fn accent() -> Color32 {
    Color32::from_rgb(0xF0, 0xAE, 0x36)
}
/// Background shade `n` steps down the golden ladder (higher = darker).
pub fn bg(n: i32) -> Color32 {
    hsl(MAIN_H, MAIN_S / PHI.powi(3), MAIN_L / PHI.powi(n))
}
/// Timeline markers: a violet that stands apart from clips and the playhead.
pub fn marker() -> Color32 {
    Color32::from_rgb(0xB7, 0x9C, 0xF7)
}
pub fn danger() -> Color32 {
    Color32::from_rgb(232, 86, 86)
}

pub fn apply(ctx: &egui::Context) {
    ctx.set_visuals(egui::Visuals::dark());
    ctx.global_style_mut(|style| {
        let v = &mut style.visuals;
        v.panel_fill = bg(4);
        v.window_fill = bg(3);
        v.extreme_bg_color = bg(5);
        v.faint_bg_color = bg(3);
        v.window_stroke = Stroke::new(1.0, bg(2));
        v.window_corner_radius = CornerRadius::same(10);
        v.menu_corner_radius = CornerRadius::same(8);
        v.selection.bg_fill = main_dark();
        v.selection.stroke = Stroke::new(1.0, main_light());
        v.hyperlink_color = main_light();
        v.slider_trailing_fill = true;

        let w = &mut v.widgets;
        w.noninteractive.bg_fill = bg(3);
        w.noninteractive.bg_stroke = Stroke::new(1.0, bg(2));
        w.inactive.bg_fill = bg(2);
        w.inactive.weak_bg_fill = bg(2);
        w.hovered.bg_fill = main_dark();
        w.hovered.weak_bg_fill = main_dark();
        w.hovered.bg_stroke = Stroke::new(1.0, main());
        w.active.bg_fill = main();
        w.active.weak_bg_fill = main();
        w.open.weak_bg_fill = main_dark();
        for s in [&mut w.inactive, &mut w.hovered, &mut w.active, &mut w.open] {
            s.corner_radius = CornerRadius::same(6);
        }
        style.spacing.button_padding = vec2(10.0, 4.0);
    });
}

/// Smoothstep-style easing.
fn ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

// ---------------------------------------------------------------------------
// 2. Toggle with squash: the knob stretches as it slides, then lands round.

pub struct Toggle<'a> {
    on: &'a mut bool,
    label: &'a str,
}

pub fn toggle<'a>(on: &'a mut bool, label: &'a str) -> Toggle<'a> {
    Toggle { on, label }
}

impl Widget for Toggle<'_> {
    fn ui(self, ui: &mut Ui) -> Response {
        let galley = ui.painter().layout_no_wrap(
            self.label.to_string(),
            egui::TextStyle::Body.resolve(ui.style()),
            ui.visuals().text_color(),
        );
        let track = vec2(36.0, 20.0);
        let size = vec2(
            track.x + 8.0 + galley.size().x,
            track.y.max(galley.size().y),
        );
        let (rect, mut resp) = ui.allocate_exact_size(size, Sense::click());
        if resp.clicked() {
            *self.on = !*self.on;
            resp.mark_changed();
        }
        let t = ui.ctx().animate_bool_with_time(resp.id, *self.on, 0.28);
        let track_rect =
            Rect::from_min_size(pos2(rect.left(), rect.center().y - track.y / 2.0), track);
        let p = ui.painter();
        let fill = lerp(egui::Rgba::from(bg(2))..=egui::Rgba::from(main()), t);
        p.rect_filled(track_rect, track.y / 2.0, fill);
        if resp.hovered() {
            p.rect_stroke(
                track_rect,
                track.y / 2.0,
                Stroke::new(1.0, main_light()),
                StrokeKind::Inside,
            );
        }
        // Squash: mid-slide the knob is up to 70% wider, at rest it is round.
        let r = track.y / 2.0 - 3.0;
        let stretch = (t * std::f32::consts::PI).sin() * r * 1.4;
        let travel = track.x - 2.0 * (r + 3.0);
        let cx = track_rect.left() + r + 3.0 + travel * ease(t);
        let knob = Rect::from_center_size(
            pos2(cx, track_rect.center().y),
            vec2(2.0 * r + stretch, 2.0 * r - stretch * 0.15),
        );
        p.rect_filled(knob, r, Color32::WHITE);
        p.galley(
            pos2(
                track_rect.right() + 8.0,
                rect.center().y - galley.size().y / 2.0,
            ),
            galley,
            Color32::WHITE,
        );
        resp
    }
}

// ---------------------------------------------------------------------------
// 3. Hold to confirm: fills while held; let go early and it drains back.

const HOLD_SECONDS: f32 = 0.7;

/// Returns true once, when the hold completes.
pub fn hold_button(ui: &mut Ui, label: &str, color: Color32) -> Response {
    let galley = ui.painter().layout_no_wrap(
        label.to_string(),
        egui::TextStyle::Button.resolve(ui.style()),
        Color32::WHITE,
    );
    let size = galley.size() + ui.spacing().button_padding * 2.0 + vec2(0.0, 2.0);
    let (rect, mut resp) = ui.allocate_exact_size(size, Sense::click_and_drag());
    let id = resp.id.with("hold");
    let held = resp.is_pointer_button_down_on();
    let dt = ui.input(|i| i.stable_dt).min(0.1);
    let mut progress: f32 = ui.data(|d| d.get_temp(id)).unwrap_or(0.0);
    let mut fired: bool = ui.data(|d| d.get_temp(id.with("fired"))).unwrap_or(false);
    if held && !fired {
        progress += dt / HOLD_SECONDS;
        if progress >= 1.0 {
            progress = 1.0;
            fired = true;
            resp.mark_changed();
        }
    } else {
        progress -= dt / (HOLD_SECONDS * 0.6); // drains back a bit faster
        if !held {
            fired = false;
        }
    }
    progress = progress.clamp(0.0, 1.0);
    ui.data_mut(|d| {
        d.insert_temp(id, progress);
        d.insert_temp(id.with("fired"), fired);
    });
    if progress > 0.0 {
        ui.ctx().request_repaint();
    }

    let p = ui.painter();
    let radius = 6.0;
    p.rect_filled(rect, radius, if resp.hovered() { bg(1) } else { bg(2) });
    if progress > 0.0 {
        let fill = Rect::from_min_max(
            rect.min,
            pos2(
                lerp(rect.left()..=rect.right(), ease(progress)),
                rect.bottom(),
            ),
        );
        p.with_clip_rect(fill).rect_filled(rect, radius, color);
    }
    p.rect_stroke(
        rect,
        radius,
        Stroke::new(1.0, color.gamma_multiply(0.7)),
        StrokeKind::Inside,
    );
    p.galley(rect.center() - galley.size() / 2.0, galley, Color32::WHITE);
    resp.on_hover_text("Hold to confirm")
}

// ---------------------------------------------------------------------------
// 4. Tab pill glide: the leading edge moves first, the trailing edge catches up.

pub fn tabs<T: PartialEq + Copy>(
    ui: &mut Ui,
    id: &str,
    value: &mut T,
    options: &[(T, &str)],
) -> Response {
    let id = ui.make_persistent_id(id);
    let font = egui::TextStyle::Button.resolve(ui.style());
    let galleys: Vec<_> = options
        .iter()
        .map(|(_, l)| {
            ui.painter()
                .layout_no_wrap(l.to_string(), font.clone(), Color32::WHITE)
        })
        .collect();
    let pad = vec2(14.0, 5.0);
    let widths: Vec<f32> = galleys.iter().map(|g| g.size().x + pad.x * 2.0).collect();
    let h = galleys.iter().map(|g| g.size().y).fold(0.0, f32::max) + pad.y * 2.0;
    let (rect, mut resp) = ui.allocate_exact_size(
        vec2(widths.iter().sum::<f32>() + 6.0, h + 6.0),
        Sense::click(),
    );

    let mut x = rect.left() + 3.0;
    let mut cells = Vec::new();
    for w in &widths {
        cells.push(Rect::from_min_size(pos2(x, rect.top() + 3.0), vec2(*w, h)));
        x += w;
    }
    if resp.clicked() {
        if let Some(p) = resp.interact_pointer_pos() {
            if let Some(i) = cells.iter().position(|c| c.contains(p)) {
                if options[i].0 != *value {
                    *value = options[i].0;
                    resp.mark_changed();
                }
            }
        }
    }
    let target = options.iter().position(|(v, _)| v == value).unwrap_or(0);
    let (tl, tr) = (cells[target].left(), cells[target].right());

    // Each edge chases its target; the one facing the direction of travel is faster.
    let (mut l, mut r): (f32, f32) = ui.data(|d| d.get_temp(id)).unwrap_or((tl, tr));
    let dt = ui.input(|i| i.stable_dt).min(0.05);
    let (fast, slow) = (1.0 - (-dt * 28.0).exp(), 1.0 - (-dt * 11.0).exp());
    let moving_right = tr > r + 0.5;
    let moving_left = tl < l - 0.5;
    l += (tl - l) * if moving_left { fast } else { slow };
    r += (tr - r) * if moving_right { fast } else { slow };
    if (l - tl).abs() < 0.3 && (r - tr).abs() < 0.3 {
        (l, r) = (tl, tr);
    } else {
        ui.ctx().request_repaint();
    }
    ui.data_mut(|d| d.insert_temp(id, (l, r)));

    let p = ui.painter();
    p.rect_filled(rect, rect.height() / 2.0, bg(5));
    let pill = Rect::from_min_max(pos2(l, rect.top() + 3.0), pos2(r, rect.top() + 3.0 + h));
    p.rect_filled(pill, h / 2.0, main());
    for (cell, g) in cells.iter().zip(galleys) {
        let inside = pill.intersect(*cell).width() > cell.width() * 0.5;
        let color = if inside {
            Color32::WHITE
        } else {
            Color32::from_gray(170)
        };
        p.galley_with_override_text_color(cell.center() - g.size() / 2.0, g, color);
    }
    resp
}

// ---------------------------------------------------------------------------
// 5. Button to progress: the button stretches into a bar, then turns back.

/// `progress` is `Some(0..=1)` while the job runs. Returns the button response.
pub fn progress_button(
    ui: &mut Ui,
    label: &str,
    progress: Option<f32>,
    full_width: f32,
) -> Response {
    let font = egui::TextStyle::Button.resolve(ui.style());
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), font.clone(), Color32::WHITE);
    let button_w = galley.size().x + 40.0;
    let h = 32.0;
    let id = ui.next_auto_id().with("progress_button");
    let t = ui
        .ctx()
        .animate_bool_with_time(id, progress.is_some(), 0.35);
    let width = lerp(button_w..=full_width.max(button_w), ease(t));
    let sense = if progress.is_some() {
        Sense::hover()
    } else {
        Sense::click()
    };
    let (outer, resp) = ui.allocate_exact_size(vec2(full_width.max(button_w), h), sense);
    let rect = Rect::from_min_size(outer.min, vec2(width, h));
    let p = ui.painter();
    let radius = h / 2.0;

    // Remember the last progress so the bar doesn't snap to empty while shrinking.
    let shown: f32 = match progress {
        Some(f) => {
            ui.data_mut(|d| d.insert_temp(id.with("last"), f));
            f
        }
        None => ui.data(|d| d.get_temp(id.with("last"))).unwrap_or(0.0),
    };

    if t < 0.01 {
        let fill = if resp.is_pointer_button_down_on() {
            main_dark()
        } else if resp.hovered() {
            main_light()
        } else {
            main()
        };
        p.rect_filled(rect, radius, fill);
        p.galley(rect.center() - galley.size() / 2.0, galley, Color32::WHITE);
    } else {
        p.rect_filled(rect, radius, bg(5));
        let fill_w = rect.width() * shown.clamp(0.0, 1.0);
        if fill_w > 0.5 {
            let bar = Rect::from_min_size(rect.min, vec2(fill_w.max(h), h));
            p.rect_filled(bar, radius, main());
        }
        let text = if t > 0.6 {
            format!("{:.0}%", shown * 100.0)
        } else {
            label.to_string()
        };
        let g = ui.painter().layout_no_wrap(text, font, Color32::WHITE);
        p.galley(rect.center() - g.size() / 2.0, g, Color32::WHITE);
        if t < 1.0 {
            ui.ctx().request_repaint();
        }
    }
    resp
}

// ---------------------------------------------------------------------------
// 6. Origin-aware menu: grows out of the button that opened it.

/// A button that opens a dropdown which scales up from the button itself.
pub fn menu_button(
    ui: &mut Ui,
    label: &str,
    add_contents: impl FnOnce(&mut Ui) -> bool,
) -> Response {
    let button = ui.button(label);
    let id = button.id.with("origin_menu");
    let mut open: bool = ui.data(|d| d.get_temp(id)).unwrap_or(false);
    if button.clicked() {
        open = !open;
    }
    let t = ui.ctx().animate_bool_with_time(id.with("anim"), open, 0.18);
    if t <= 0.0 {
        ui.data_mut(|d| d.insert_temp(id, open));
        return button;
    }
    let origin: Pos2 = button.rect.left_bottom() + vec2(0.0, 4.0);
    let area = egui::Area::new(id.with("area"))
        .order(Order::Foreground)
        .fixed_pos(origin)
        .interactable(open);
    let inner = area.show(ui.ctx(), |ui| {
        ui.set_opacity(ease(t));
        egui::Frame::menu(ui.style()).show(ui, |ui| {
            ui.set_min_width(button.rect.width().max(160.0));
            ui.with_layout(
                egui::Layout::top_down_justified(egui::Align::LEFT),
                add_contents,
            )
            .inner
        })
    });
    // Scale around the button's corner, from 60% to full size.
    let s = lerp(0.6..=1.0, ease(t));
    let to_origin = TSTransform::from_translation(origin.to_vec2());
    let transform =
        to_origin * TSTransform::from_scaling(s) * TSTransform::from_translation(-origin.to_vec2());
    ui.ctx()
        .set_transform_layer(inner.response.layer_id, transform);

    let chose = inner.inner.inner;
    let clicked_outside = ui.input(|i| i.pointer.any_click())
        && !button.clicked()
        && !inner
            .response
            .rect
            .contains(ui.input(|i| i.pointer.interact_pos()).unwrap_or(Pos2::ZERO));
    if chose || clicked_outside || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        open = false;
    }
    ui.data_mut(|d| d.insert_temp(id, open));
    if t < 1.0 {
        ui.ctx().request_repaint();
    }
    button
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hsl_round_trips_main_colour() {
        assert_eq!(hsl(MAIN_H, MAIN_S, MAIN_L), main());
    }

    #[test]
    fn shades_follow_golden_ratio() {
        let l = |c: Color32| {
            let (r, g, b) = (
                c.r() as f32 / 255.0,
                c.g() as f32 / 255.0,
                c.b() as f32 / 255.0,
            );
            (r.max(g).max(b) + r.min(g).min(b)) / 2.0
        };
        assert!((l(main()) / l(main_dark()) - PHI).abs() < 0.03);
        assert!((l(main_light()) / l(main()) - PHI).abs() < 0.03);
    }
}

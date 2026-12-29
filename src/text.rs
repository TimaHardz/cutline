//! Text clips: finds the fonts installed on the PC and draws text, with an
//! optional outline, onto a transparent RGBA layer. The preview and the
//! export both use this, so they look the same.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use ab_glyph::{Font, FontArc, PxScale, ScaleFont};

use crate::decode::RgbaFrame;
use crate::model::TextStyle;

struct Fonts {
    db: fontdb::Database,
    families: Vec<String>,
    loaded: Mutex<HashMap<String, Option<FontArc>>>,
}

fn fonts() -> &'static Fonts {
    static FONTS: OnceLock<Fonts> = OnceLock::new();
    FONTS.get_or_init(|| {
        let mut db = fontdb::Database::new();
        db.load_system_fonts();
        let mut families: Vec<String> = db
            .faces()
            .filter_map(|f| f.families.first().map(|(name, _)| name.clone()))
            .filter(|n| !n.starts_with('.'))
            .collect();
        families.sort_by_key(|n| n.to_lowercase());
        families.dedup();
        Fonts {
            db,
            families,
            loaded: Mutex::new(HashMap::new()),
        }
    })
}

/// Loads the font list in the background so the first text clip is quick.
pub fn warm_up() {
    std::thread::spawn(|| {
        fonts();
    });
}

/// Font families installed on this PC, sorted by name.
pub fn families() -> &'static [String] {
    &fonts().families
}

/// A good default font for new text: bold and easy to read.
pub fn default_family() -> String {
    for f in [
        "Arial Black",
        "Segoe UI Black",
        "Impact",
        "Arial",
        "Segoe UI",
        "DejaVu Sans",
    ] {
        if families().iter().any(|n| n == f) {
            return f.to_string();
        }
    }
    String::new()
}

fn builtin() -> FontArc {
    static F: OnceLock<FontArc> = OnceLock::new();
    F.get_or_init(|| FontArc::try_from_slice(epaint_default_fonts::UBUNTU_LIGHT).unwrap())
        .clone()
}

fn font(family: &str) -> FontArc {
    if family.is_empty() {
        return builtin();
    }
    let fonts = fonts();
    let mut loaded = fonts.loaded.lock().unwrap();
    loaded
        .entry(family.to_string())
        .or_insert_with(|| {
            let query = fontdb::Query {
                families: &[fontdb::Family::Name(family)],
                ..Default::default()
            };
            let id = fonts.db.query(&query)?;
            fonts
                .db
                .with_face_data(id, |data, index| {
                    ab_glyph::FontVec::try_from_vec_and_index(data.to_vec(), index).ok()
                })
                .flatten()
                .map(FontArc::new)
        })
        .clone()
        .unwrap_or_else(builtin)
}

/// Width and height of the text block, outline included, as fractions of
/// the canvas-sized layer it is centred on.
pub fn extent(style: &TextStyle, canvas: (u32, u32)) -> (f32, f32) {
    let (w, h) = (canvas.0.max(1) as f32, canvas.1.max(1) as f32);
    let k = (h / 1080.0).max(0.001);
    let font = font(&style.font);
    let scaled = font.as_scaled(PxScale::from((style.size * k).max(1.0)));
    let (mut widest, mut lines) = (0f32, 0);
    for line in style.content.lines() {
        let (mut x, mut prev) = (0.0, None);
        for ch in line.chars() {
            let id = font.glyph_id(ch);
            if let Some(p) = prev {
                x += scaled.kern(p, id);
            }
            x += scaled.h_advance(id);
            prev = Some(id);
        }
        widest = widest.max(x);
        lines += 1;
    }
    let edge = 2.0 * (style.outline * k).max(0.0);
    let block = (scaled.height() + scaled.line_gap()) * lines.max(1) as f32;
    // Empty text keeps a small box that can still be grabbed.
    let widest = widest.max(scaled.height() / 2.0);
    (
        ((widest + edge) / w).min(1.0),
        ((block + edge) / h).min(1.0),
    )
}

/// Draws `style` centred on a transparent layer of `size`, which stands for
/// the whole canvas. Sizes in the style are for a 1080-pixel-tall canvas.
pub fn render(style: &TextStyle, size: (u32, u32)) -> RgbaFrame {
    render_stretched(style, size, size)
}

/// Like `render`, but `size` may be out of the canvas's proportions; the
/// letters and their outline are drawn stretched to match, the way the export
/// stretches its image of the text.
fn render_stretched(style: &TextStyle, size: (u32, u32), canvas: (u32, u32)) -> RgbaFrame {
    let (w, h) = (size.0.max(1) as usize, size.1.max(1) as usize);
    let mut out = RgbaFrame {
        width: w,
        height: h,
        pixels: vec![0; w * h * 4],
    };
    // The layer covers the whole canvas, so sizes scale with its height.
    let k = (h as f32 / 1080.0).max(0.001);
    let font = font(&style.font);
    let aspect = canvas.0.max(1) as f32 / canvas.1.max(1) as f32;
    let wide = w as f32 / (h as f32 * aspect);
    let y = (style.size * k).max(1.0);
    let px = PxScale { x: y * wide, y };
    let scaled = font.as_scaled(px);
    let outline = (style.outline * k).max(0.0);

    // Lay out each line and measure it.
    let lines: Vec<&str> = style.content.lines().collect();
    let line_h = scaled.height() + scaled.line_gap();
    let mut glyphs: Vec<(ab_glyph::Glyph, usize)> = Vec::new();
    let mut widths = Vec::new();
    for (li, line) in lines.iter().enumerate() {
        let mut x = 0.0;
        let mut prev = None;
        for ch in line.chars() {
            let id = font.glyph_id(ch);
            if let Some(p) = prev {
                x += scaled.kern(p, id);
            }
            glyphs.push((id.with_scale_and_position(px, ab_glyph::point(x, 0.0)), li));
            x += scaled.h_advance(id);
            prev = Some(id);
        }
        widths.push(x);
    }
    let block_h = line_h * lines.len() as f32;
    let top = (h as f32 - block_h) / 2.0;

    // Coverage mask of the letters.
    let mut mask = vec![0f32; w * h];
    for (mut g, li) in glyphs {
        let line_x = (w as f32 - widths[li]) / 2.0;
        g.position.x += line_x;
        g.position.y = top + li as f32 * line_h + scaled.ascent();
        if let Some(o) = font.outline_glyph(g) {
            let b = o.px_bounds();
            o.draw(|gx, gy, c| {
                let x = b.min.x as i64 + gx as i64;
                let y = b.min.y as i64 + gy as i64;
                if x >= 0 && y >= 0 && (x as usize) < w && (y as usize) < h {
                    let m = &mut mask[y as usize * w + x as usize];
                    *m = (*m + c).min(1.0);
                }
            });
        }
    }

    // Outline: the mask grown by the outline width (a round brush).
    let ring = if outline.max(outline * wide) >= 0.5 {
        Some(dilate(&mask, w, h, (outline * wide, outline)))
    } else {
        None
    };

    let [fr, fg, fb, fa] = style.color.map(|c| c as f32 / 255.0);
    let [or, og, ob, oa] = style.outline_color.map(|c| c as f32 / 255.0);
    for i in 0..w * h {
        let fill = mask[i] * fa;
        let edge = ring.as_ref().map_or(0.0, |r| r[i] * oa);
        // Fill over outline, "over" compositing.
        let a = fill + edge * (1.0 - fill);
        if a <= 0.0 {
            continue;
        }
        let mix = |f: f32, o: f32| (f * fill + o * edge * (1.0 - fill)) / a;
        let p = &mut out.pixels[i * 4..i * 4 + 4];
        p[0] = (mix(fr, or) * 255.0).round() as u8;
        p[1] = (mix(fg, og) * 255.0).round() as u8;
        p[2] = (mix(fb, ob) * 255.0).round() as u8;
        p[3] = (a * 255.0).round() as u8;
    }
    out
}

/// Grows a coverage mask by `r` pixels (across, down) with a round or oval
/// brush, keeping soft edges.
fn dilate(mask: &[f32], w: usize, h: usize, r: (f32, f32)) -> Vec<f32> {
    let (rx, ry) = (r.0.max(0.5), r.1.max(0.5));
    let thin = rx.min(ry);
    // Offsets inside the brush, with a soft rim for anti-aliasing.
    let mut brush = Vec::new();
    for dy in -(ry.ceil() as i64)..=ry.ceil() as i64 {
        for dx in -(rx.ceil() as i64)..=rx.ceil() as i64 {
            let d = (dx as f32 / rx).hypot(dy as f32 / ry);
            let k = (thin * (1.0 - d) + 0.5).clamp(0.0, 1.0);
            if k > 0.0 {
                brush.push((dx, dy, k));
            }
        }
    }
    // Only rows/columns near letters need work.
    let mut out = vec![0f32; w * h];
    for y in 0..h as i64 {
        for x in 0..w as i64 {
            let m = mask[y as usize * w + x as usize];
            if m <= 0.0 {
                continue;
            }
            for &(dx, dy, k) in &brush {
                let (nx, ny) = (x + dx, y + dy);
                if nx < 0 || ny < 0 || nx >= w as i64 || ny >= h as i64 {
                    continue;
                }
                let o = &mut out[ny as usize * w + nx as usize];
                let v = m * k;
                if v > *o {
                    *o = v;
                }
            }
        }
    }
    out
}

/// Caches rendered layers, since text only changes when it is edited.
#[derive(Default)]
pub struct Cache {
    entries: HashMap<u64, ((u64, (u32, u32)), Arc<RgbaFrame>)>,
}

impl Cache {
    pub fn get(
        &mut self,
        id: u64,
        style: &TextStyle,
        size: (u32, u32),
        canvas: (u32, u32),
    ) -> Arc<RgbaFrame> {
        let key = (style_key(style, size), canvas);
        if let Some((k, img)) = self.entries.get(&id) {
            if *k == key {
                return img.clone();
            }
        }
        let img = Arc::new(render_stretched(style, size, canvas));
        self.entries.insert(id, (key, img.clone()));
        img
    }

    pub fn retain(&mut self, live: impl Fn(u64) -> bool) {
        self.entries.retain(|id, _| live(*id));
    }
}

pub fn style_key(style: &TextStyle, size: (u32, u32)) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    style.content.hash(&mut h);
    style.font.hash(&mut h);
    style.size.to_bits().hash(&mut h);
    style.color.hash(&mut h);
    style.outline.to_bits().hash(&mut h);
    style.outline_color.hash(&mut h);
    size.hash(&mut h);
    h.finish()
}

/// Writes an RGBA layer as a PNG (for the export).
pub fn write_png(img: &RgbaFrame, path: &std::path::Path) -> std::io::Result<()> {
    let file = std::io::BufWriter::new(std::fs::File::create(path)?);
    let mut enc = png::Encoder::new(file, img.width as u32, img.height as u32);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    let mut wr = enc.write_header().map_err(std::io::Error::other)?;
    wr.write_image_data(&img.pixels)
        .map_err(std::io::Error::other)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draws_text_with_an_outline() {
        let style = TextStyle {
            content: "Hi".into(),
            font: String::new(),
            size: 800.0,
            outline: 30.0,
            ..Default::default()
        };
        let img = render(&style, (400, 216));
        let opaque = img.pixels.chunks_exact(4).filter(|p| p[3] == 255).count();
        assert!(opaque > 500, "letters drawn: {opaque}");
        // White fill and a black outline are both there.
        assert!(img
            .pixels
            .chunks_exact(4)
            .any(|p| p[3] == 255 && p[0] > 250));
        assert!(img.pixels.chunks_exact(4).any(|p| p[3] == 255 && p[0] < 5));
        // Corners stay transparent.
        assert_eq!(img.pixels[3], 0);
        // Centred: the middle column has ink somewhere, the edges don't.
        let col_has_ink = |x: usize| (0..216).any(|y| img.pixels[(y * 400 + x) * 4 + 3] > 0);
        assert!(!col_has_ink(2) && !col_has_ink(397));
    }

    /// First and last column and row with any ink, as fractions of the layer.
    fn ink(img: &RgbaFrame) -> [f32; 4] {
        let (mut x0, mut y0, mut x1, mut y1) = (img.width, img.height, 0, 0);
        for (i, p) in img.pixels.chunks_exact(4).enumerate() {
            if p[3] > 100 {
                let (x, y) = (i % img.width, i / img.width);
                (x0, x1) = (x0.min(x), x1.max(x + 1));
                (y0, y1) = (y0.min(y), y1.max(y + 1));
            }
        }
        let (w, h) = (img.width as f32, img.height as f32);
        [x0 as f32 / w, y0 as f32 / h, x1 as f32 / w, y1 as f32 / h]
    }

    #[test]
    fn stretched_text_keeps_its_place_in_the_layer() {
        let style = TextStyle {
            content: "Hello".into(),
            size: 300.0,
            ..Default::default()
        };
        let canvas = (640, 360);
        let plain = ink(&render(&style, canvas));
        let (kw, kh) = extent(&style, canvas);
        assert!(plain[0] >= (1.0 - kw) / 2.0 - 0.01 && plain[2] <= (1.0 + kw) / 2.0 + 0.01);
        assert!(plain[1] >= (1.0 - kh) / 2.0 - 0.01 && plain[3] <= (1.0 + kh) / 2.0 + 0.01);
        // Letters stretch with the layer instead of being laid out again.
        for size in [(1280, 360), (640, 120), (200, 360)] {
            let img = render_stretched(&style, size, canvas);
            assert_eq!((img.width, img.height), (size.0 as usize, size.1 as usize));
            for (a, b) in ink(&img).iter().zip(plain) {
                assert!((a - b).abs() < 0.015, "{size:?}: {a} vs {b}");
            }
        }
    }
}

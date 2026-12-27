//! Painting helpers (the C# Draw class). Coordinates are device pixels. Shapes use anti-aliasing
//! with a half-pixel offset, so a 1 px line at x + 0.5 covers exactly one pixel column, as in the
//! design SVGs.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::Hash;
use std::rc::Rc;

use super::gdip::{Bitmap, Color, CustomPen, Graphics, PIXEL_FORMAT_32BPP_ARGB, PIXEL_FORMAT_32BPP_PARGB, Path, RectF, pt};
use super::icons::{self, IconName};
use super::text::{self, Font};
use super::theme::{self, Level, tokens};
use dm_core::drives::HealthStatus;
use dm_core::events::Tier;

/// State icons of design/icons.md: 1.5 px strokes in Text3 (the whole design set).
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum StateIcon {
    Pending,
    Skipped,
    Missing,
    Error,
}

struct Shape {
    body: Path,
    glyph: Path,
    dot: Option<Path>,
    body_stroke: f32,
}

thread_local! {
    static ROUNDED: RefCell<HashMap<(u32, u32, u32), Rc<Path>>> = RefCell::new(HashMap::new());
    static ICONS: RefCell<HashMap<(IconName, u32), Rc<(Path, Option<Path>)>>> = RefCell::new(HashMap::new());
    static SEVERITY: RefCell<HashMap<(Level, u32), Rc<Shape>>> = RefCell::new(HashMap::new());
    static STATES: RefCell<HashMap<(StateIcon, u32), Rc<(Path, Option<Path>)>>> = RefCell::new(HashMap::new());
    static SHADOWS: RefCell<HashMap<(i32, i32, i32, u32, u32), Rc<(Bitmap, i32)>>> = RefCell::new(HashMap::new());
}

/// Cached shapes at most. Bars that move, or follow the width of the window, add one for every width.
const MAX_ROUNDED: usize = 512;
const MAX_SHADOWS: usize = 16;

/// Drops cached shapes that depend on the theme (shadows carry its colour).
pub fn clear_cache() {
    SHADOWS.with(|s| s.borrow_mut().clear());
}

/// Drops all cached shapes, when nothing is left to paint.
pub fn release() {
    clear_cache();
    ROUNDED.with(|c| c.borrow_mut().clear());
    ICONS.with(|c| c.borrow_mut().clear());
    SEVERITY.with(|c| c.borrow_mut().clear());
    STATES.with(|c| c.borrow_mut().clear());
}

/// The cached value of `key`, made if it is missing. A full cache is emptied first: what is on the
/// screen is quickly there again.
fn cached<K: Eq + Hash, V>(cache: &RefCell<HashMap<K, Rc<V>>>, limit: usize, key: K, make: impl FnOnce() -> V) -> Rc<V> {
    let mut cache = cache.borrow_mut();
    if cache.len() >= limit && !cache.contains_key(&key) {
        cache.clear();
    }
    cache.entry(key).or_insert_with(|| Rc::new(make())).clone()
}

pub fn scale(dpi: u32) -> f32 {
    dpi as f32 / 96.0
}

fn rounded(width: f32, height: f32, radius: f32) -> Rc<Path> {
    ROUNDED.with(|cache| {
        cached(cache, MAX_ROUNDED, (width.to_bits(), height.to_bits(), radius.to_bits()), || {
            let path = Path::new();
            icons::add_rounded_rect(&path, 0.0, 0.0, width, height, radius);
            path
        })
    })
}

pub fn fill_rounded(g: &mut Graphics, rect: RectF, radius: f32, color: Color) {
    if color.a == 0 || rect.w <= 0.0 || rect.h <= 0.0 {
        return;
    }
    if radius <= 0.01 {
        g.fill_rect(rect, color);
        return;
    }
    let path = rounded(rect.w, rect.h, radius);
    g.translate(rect.x, rect.y);
    g.fill_path(&path, color);
    g.translate(-rect.x, -rect.y);
}

/// A border of `width` device pixels drawn inside the element's bounds.
pub fn stroke_rounded(g: &mut Graphics, rect: RectF, radius: f32, color: Color, width: f32) {
    if color.a == 0 || width <= 0.0 {
        return;
    }
    let half = width / 2.0;
    let inner = RectF::new(rect.x + half, rect.y + half, rect.w - width, rect.h - width);
    let r = (radius - half).max(0.0);
    let path = rounded(inner.w, inner.h, r);
    g.translate(inner.x, inner.y);
    g.draw_path(&path, color, width, false);
    g.translate(-inner.x, -inner.y);
}

/// The keyboard focus ring: 2 px Accent, 1 px away from the control (outer edge 3 px out).
pub fn focus_ring(g: &mut Graphics, control: RectF, control_radius: f32, dpi: u32) {
    let s = scale(dpi);
    let ring = control.inflate(3.0 * s, 3.0 * s);
    stroke_rounded(g, ring, control_radius + 3.0 * s, tokens().accent, 2.0 * s);
}

pub fn line(g: &Graphics, color: Color, width: f32, x1: f32, y1: f32, x2: f32, y2: f32) {
    g.draw_line(color, width, false, x1, y1, x2, y2);
}

pub fn circle(g: &Graphics, color: Color, cx: f32, cy: f32, r: f32) {
    g.fill_ellipse(color, cx - r, cy - r, 2.0 * r, 2.0 * r);
}

pub fn ring(g: &Graphics, color: Color, width: f32, cx: f32, cy: f32, r: f32) {
    g.draw_ellipse(color, width, cx - r, cy - r, 2.0 * r, 2.0 * r);
}

// --- text ----------------------------------------------------------------------------------------

pub fn text_width(text: &str, font: &Font) -> i32 {
    text::width(text, font)
}

/// One line of text whose vertical centre is `center_y`, starting at `x`.
pub fn text(g: &Graphics, value: &str, font: &Font, x: f32, center_y: f32, color: Color) {
    text::draw(g, value, font, x, center_y, color, None);
}

/// One line cut with an ellipsis at `max_width`.
pub fn text_max(g: &Graphics, value: &str, font: &Font, x: f32, center_y: f32, color: Color, max_width: i32) {
    text::draw(g, value, font, x, center_y, color, Some(max_width));
}

pub fn text_centered(g: &Graphics, value: &str, font: &Font, center_x: f32, center_y: f32, color: Color) {
    text::draw_centered(g, value, font, center_x, center_y, color);
}

pub fn text_right(g: &Graphics, value: &str, font: &Font, right_x: f32, center_y: f32, color: Color) {
    text::draw_right(g, value, font, right_x, center_y, color);
}

pub fn wrap(value: &str, font: &Font, width: i32) -> Vec<String> {
    text::wrap(value, font, width)
}

// --- icons ---------------------------------------------------------------------------------------

/// Stroke width of an icon on the 16 px grid, by drawn size (design/icons.md).
pub fn icon_stroke(logical_size: i32) -> f32 {
    match logical_size {
        48.. => 2.5,
        32.. => 2.2,
        20.. => 1.75,
        _ => 1.5,
    }
}

/// Draws an icon of `logical_size` pixels with its top-left at (x, y).
pub fn icon(g: &mut Graphics, icon: IconName, x: f32, y: f32, logical_size: i32, dpi: u32, color: Color) {
    let s = scale(dpi);
    let factor = logical_size as f32 * s / 16.0;
    let paths = ICONS.with(|cache| cache.borrow_mut().entry((icon, factor.to_bits())).or_insert_with(|| Rc::new(icons::build(icon, factor))).clone());
    g.translate(x, y);
    g.draw_path(&paths.0, color, icon_stroke(logical_size) * s, true);
    if let Some(fill) = &paths.1 {
        g.fill_path(fill, color);
    }
    g.translate(-x, -y);
}

/// A severity shape: filled in `color`, its glyph knocked out in `backdrop`.
pub fn severity(g: &mut Graphics, level: Level, x: f32, y: f32, logical_size: i32, dpi: u32, color: Color, backdrop: Color) {
    let factor = logical_size as f32 * scale(dpi) / 16.0;
    let shape = SEVERITY.with(|cache| cache.borrow_mut().entry((level, factor.to_bits())).or_insert_with(|| Rc::new(severity_shape(level, factor))).clone());
    g.translate(x, y);
    g.fill_path(&shape.body, color);
    if shape.body_stroke > 0.0 {
        g.draw_path(&shape.body, color, shape.body_stroke, true);
    }
    g.draw_path(&shape.glyph, backdrop, 1.7 * factor, true);
    if let Some(dot) = &shape.dot {
        g.fill_path(dot, backdrop);
    }
    g.translate(-x, -y);
}

pub fn severity_tier(g: &mut Graphics, tier: Tier, x: f32, y: f32, logical_size: i32, dpi: u32, backdrop: Color) {
    let color = tokens().tier_text(tier);
    severity(g, Level::from_tier(tier), x, y, logical_size, dpi, color, backdrop);
}

/// The health shape: OK, Medium or Critical shape, or the skipped state icon for no data.
pub fn health(g: &mut Graphics, health: HealthStatus, x: f32, y: f32, logical_size: i32, dpi: u32, backdrop: Color) {
    let t = tokens();
    if health == HealthStatus::Unknown {
        state(g, StateIcon::Skipped, x, y, logical_size, dpi, t.text3);
        return;
    }
    severity(g, Level::from_health(health), x, y, logical_size, dpi, t.health_colors(health).0, backdrop);
}

fn severity_shape(level: Level, scale: f32) -> Shape {
    let body = Path::new();
    let glyph = Path::new();
    let mut dot = None;
    let mut stroke = 0.0;
    let p = |x: f32, y: f32| pt(x * scale, y * scale);
    let make_dot = |cx: f32, cy: f32, r: f32| {
        let path = Path::new();
        path.add_ellipse((cx - r) * scale, (cy - r) * scale, 2.0 * r * scale, 2.0 * r * scale);
        Some(path)
    };
    match level {
        Level::Critical => {
            body.add_polygon(&[p(5.0, 1.5), p(11.0, 1.5), p(14.5, 5.0), p(14.5, 11.0), p(11.0, 14.5), p(5.0, 14.5), p(1.5, 11.0), p(1.5, 5.0)]);
            stroke = scale;
            glyph.add_line(5.75 * scale, 5.75 * scale, 10.25 * scale, 10.25 * scale);
            glyph.start_figure();
            glyph.add_line(10.25 * scale, 5.75 * scale, 5.75 * scale, 10.25 * scale);
        }
        Level::High => {
            body.add_polygon(&[p(8.0, 2.25), p(14.5, 13.5), p(1.5, 13.5)]);
            stroke = 1.5 * scale;
            glyph.add_line(8.0 * scale, 6.25 * scale, 8.0 * scale, 9.5 * scale);
            dot = make_dot(8.0, 11.6, 0.95);
        }
        Level::Medium => {
            body.add_polygon(&[p(8.0, 1.5), p(14.5, 8.0), p(8.0, 14.5), p(1.5, 8.0)]);
            stroke = 1.2 * scale;
            glyph.add_line(8.0 * scale, 4.9 * scale, 8.0 * scale, 8.6 * scale);
            dot = make_dot(8.0, 10.9, 0.95);
        }
        Level::Ok => {
            body.add_ellipse((8.0 - 6.75) * scale, (8.0 - 6.75) * scale, 13.5 * scale, 13.5 * scale);
            glyph.add_lines(&[p(4.9, 8.2), p(7.2, 10.4), p(11.1, 5.9)]);
        }
        Level::Low | Level::Neutral => {
            body.add_ellipse((8.0 - 6.75) * scale, (8.0 - 6.75) * scale, 13.5 * scale, 13.5 * scale);
            glyph.add_line(8.0 * scale, 7.4 * scale, 8.0 * scale, 11.2 * scale);
            dot = make_dot(8.0, 5.0, 0.95);
        }
    }
    Shape { body, glyph, dot, body_stroke: stroke }
}

fn state_source(state: StateIcon) -> &'static str {
    match state {
        StateIcon::Skipped => "C 8 8 5.75|L 5.25 8 10.75 8",
        StateIcon::Missing => "C 8 8 5.75|S M6.4 6.5 C6.4 5.5 7.1 4.9 8 4.9 C8.9 4.9 9.6 5.5 9.6 6.4 C9.6 7.5 8 7.6 8 8.9|F 8 11 0.5",
        StateIcon::Error => "R 2.5 2.5 11 11 2|L 8 5.25 8 8.75|F 8 10.9 0.5",
        StateIcon::Pending => "",
    }
}

pub fn state(g: &mut Graphics, state: StateIcon, x: f32, y: f32, logical_size: i32, dpi: u32, color: Color) {
    let factor = logical_size as f32 * scale(dpi) / 16.0;
    let width = 1.5 * factor;
    g.translate(x, y);
    if state == StateIcon::Pending {
        // SVG's round caps extend each 2.2 dash by half the stroke at both ends; GDI+ draws its round
        // dash caps inside the dash, so the visible lengths are passed instead (3.7 on, 0.8 off).
        let pen = CustomPen::new(color, width).round_caps().dashes(&[3.7 / 1.5, 0.8 / 1.5]);
        let r = 5.75 * factor;
        g.draw_ellipse_with(&pen, 8.0 * factor - r, 8.0 * factor - r, 2.0 * r, 2.0 * r);
    } else {
        let paths = STATES.with(|cache| {
            cache.borrow_mut().entry((state, factor.to_bits())).or_insert_with(|| Rc::new(icons::build_source(state_source(state), factor))).clone()
        });
        g.draw_path(&paths.0, color, width, true);
        if let Some(fill) = &paths.1 {
            g.fill_path(fill, color);
        }
    }
    g.translate(-x, -y);
}

// --- elevation -----------------------------------------------------------------------------------

/// Paints the cached shadow of a rounded rectangle (offset 6 px down, blur 10 px).
pub fn shadow(g: &Graphics, x: i32, y: i32, width: i32, height: i32, radius: i32, dpi: u32) {
    let color = tokens().shadow;
    if color.a == 0 || width <= 0 || height <= 0 {
        return;
    }
    let key = (width, height, radius, dpi, color.to_argb());
    let shadow = SHADOWS.with(|cache| {
        cached(cache, MAX_SHADOWS, key, || {
            let margin = theme::sf(dpi, 30.0).ceil() as i32;
            (render_shadow(width, height, radius, theme::sf(dpi, 10.0), margin, color), margin)
        })
    });
    g.draw_image(&shadow.0, x - shadow.1, y - shadow.1);
}

/// A progress ring: a 259° arc (72 % of the circle) from `start_degrees` (0 = 3 o'clock), clockwise.
pub fn progress_ring(g: &Graphics, cx: f32, cy: f32, radius: f32, width: f32, start_degrees: f32, color: Color) {
    g.draw_arc(color, width, true, RectF::new(cx - radius, cy - radius, 2.0 * radius, 2.0 * radius), start_degrees, 259.2);
}

/// The shadow bitmap: a Gaussian blur (sigma 10 px) of the shape in the Shadow colour, clipped to
/// the SVG filter region (-20 % to +120 % across, -20 % to +130 % down), as the C# ShadowRenderer.
fn render_shadow(width: i32, height: i32, radius: i32, sigma: f32, margin: i32, color: Color) -> Bitmap {
    let w = width + 2 * margin;
    let h = height + 2 * margin;
    let offset = sigma * 0.6;
    let mask = Bitmap::new(w, h, PIXEL_FORMAT_32BPP_ARGB);
    {
        let g = mask.graphics();
        g.prepare_shapes();
        let shape = Path::new();
        icons::add_rounded_rect(&shape, margin as f32, margin as f32 + offset, width as f32, height as f32, radius as f32);
        g.fill_path(&shape, Color::WHITE);
    }
    let alpha: Vec<f32> = mask.with_pixels(PIXEL_FORMAT_32BPP_ARGB, false, |pixels, stride| {
        let mut alpha = vec![0f32; (w * h) as usize];
        for y in 0..h as usize {
            for x in 0..w as usize {
                alpha[y * w as usize + x] = pixels[y * stride + x * 4 + 3] as f32 / 255.0;
            }
        }
        alpha
    });
    let blurred = gaussian_blur(&alpha, w as usize, h as usize, sigma);
    let left = margin as f32 - 0.2 * width as f32;
    let right = margin as f32 + 1.2 * width as f32;
    let top = margin as f32 + offset - 0.2 * height as f32;
    let bottom = margin as f32 + offset + 1.3 * height as f32;
    let result = Bitmap::new(w, h, PIXEL_FORMAT_32BPP_PARGB);
    result.with_pixels(PIXEL_FORMAT_32BPP_PARGB, true, |pixels, stride| {
        for y in 0..h as usize {
            for x in 0..w as usize {
                let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
                let inside = fx >= left && fx <= right && fy >= top && fy <= bottom;
                let a = if inside { blurred[y * w as usize + x] * color.a as f32 / 255.0 } else { 0.0 };
                let alpha_byte = ((a * 255.0).round_ties_even() as i32).clamp(0, 255) as u32;
                let at = y * stride + x * 4;
                pixels[at] = (color.b as u32 * alpha_byte / 255) as u8;
                pixels[at + 1] = (color.g as u32 * alpha_byte / 255) as u8;
                pixels[at + 2] = (color.r as u32 * alpha_byte / 255) as u8;
                pixels[at + 3] = alpha_byte as u8;
            }
        }
    });
    result
}

fn gaussian_blur(source: &[f32], w: usize, h: usize, sigma: f32) -> Vec<f32> {
    let radius = (sigma * 3.0).ceil() as i32;
    let mut kernel: Vec<f32> = (-radius..=radius).map(|i| (-((i * i) as f32) / (2.0 * sigma * sigma)).exp()).collect();
    let sum: f32 = kernel.iter().sum();
    for k in kernel.iter_mut() {
        *k /= sum;
    }
    let mut temp = vec![0f32; w * h];
    let mut result = vec![0f32; w * h];
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let mut value = 0f32;
            for k in -radius..=radius {
                let sx = x as i32 + k;
                if sx >= 0 && (sx as usize) < w {
                    value += source[row + sx as usize] * kernel[(k + radius) as usize];
                }
            }
            temp[row + x] = value;
        }
    }
    for x in 0..w {
        for y in 0..h {
            let mut value = 0f32;
            for k in -radius..=radius {
                let sy = y as i32 + k;
                if sy >= 0 && (sy as usize) < h {
                    value += temp[sy as usize * w + x] * kernel[(k + radius) as usize];
                }
            }
            result[y * w + x] = value;
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_cache_starts_over() {
        let cache = RefCell::new(HashMap::new());
        let made = std::cell::Cell::new(0);
        let get = |key: i32| *cached(&cache, 3, key, || {
            made.set(made.get() + 1);
            key * 10
        });
        assert_eq!((get(1), get(2), get(3), get(1)), (10, 20, 30, 10));
        assert_eq!((made.get(), cache.borrow().len()), (3, 3), "what is cached is not made again, full or not");
        assert_eq!(get(4), 40);
        assert_eq!((made.get(), cache.borrow().len()), (4, 1));
        assert_eq!((get(1), cache.borrow().len()), (10, 2));
    }
}

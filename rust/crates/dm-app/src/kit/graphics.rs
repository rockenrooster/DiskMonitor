//! Painters for the data graphics of subplan 02, and the animated progress ring control.
//! Coordinates are device pixels.

use std::cell::Cell;
use std::rc::Rc;

use super::control::{Kit, KitControl};
use crate::ui::draw;
use crate::ui::gdip::{Color, Graphics, Path, PointF, RectF, pt};
use crate::ui::theme::{self, FontRole};
use crate::ui::win;
use dm_core::events::Tier;

/// RectangleF.Intersect.
fn intersect(a: RectF, b: RectF) -> RectF {
    let x = a.x.max(b.x);
    let y = a.y.max(b.y);
    let right = a.right().min(b.right());
    let bottom = a.bottom().min(b.bottom());
    if right >= x && bottom >= y { RectF::new(x, y, right - x, bottom - y) } else { RectF::default() }
}

/// Progress bar: radius half the height, track Stroke, fill Accent; a non-zero value is never
/// narrower than the height. `None` is indeterminate.
pub fn progress_bar(g: &mut Graphics, r: RectF, fraction: Option<f64>, now: u64, fill: Option<Color>) {
    let t = theme::tokens();
    let radius = r.h / 2.0;
    draw::fill_rounded(g, r, radius, t.stroke);
    let color = fill.unwrap_or(t.accent);
    match fraction {
        Some(value) => {
            if value > 0.0 {
                let width = r.h.max((r.w as f64 * value.clamp(0.0, 1.0)) as f32);
                draw::fill_rounded(g, RectF::new(r.x, r.y, width, r.h), radius, color);
            }
        }
        None => {
            // Indeterminate: a segment 40 % of the track travels left to right in 1.5 s, ease-in-out.
            let phase = (now % 1500) as f32 / 1500.0;
            let eased = if phase < 0.5 { 2.0 * phase * phase } else { 1.0 - (-2.0 * phase + 2.0).powi(2) / 2.0 };
            let segment = r.w * 0.4;
            let x = r.x - segment + eased * (r.w + segment);
            let bar = intersect(RectF::new(x, r.y, segment, r.h), r);
            if bar.w > 0.0 {
                draw::fill_rounded(g, bar, radius, color);
            }
        }
    }
}

/// Progress ring of outer radius `outer_radius` (8, or 10 beside a Subtitle): a 2 px arc of 72 %
/// of the circle, rotating clockwise once per second.
pub fn ring(g: &Graphics, cx: f32, cy: f32, outer_radius: f32, dpi: u32, now: u64, color: Option<Color>) {
    let s = dpi as f32 / 96.0;
    let angle = (now % 1000) as f32 / 1000.0 * 360.0 - 60.0;
    draw::progress_ring(g, cx, cy, outer_radius - s, 2.0 * s, angle, color.unwrap_or_else(|| theme::tokens().accent));
}

/// Severity bar: one segment per tier with a count (Critical first), widths proportional with a
/// 4 px minimum, 2 px gaps, radius 2. Returns each segment's rectangle for hit-testing and tooltips.
pub fn severity_bar(g: Option<&mut Graphics>, r: RectF, counts: &[(Tier, i64)], dpi: u32) -> Vec<(Tier, RectF)> {
    let t = theme::tokens();
    let s = dpi as f32 / 96.0;
    let count_of = |tier: Tier| counts.iter().find(|(t, _)| *t == tier).map_or(0, |(_, c)| *c);
    let present: Vec<Tier> = Tier::DESCENDING.iter().copied().filter(|&tier| count_of(tier) > 0).collect();
    let mut segments = Vec::new();
    if present.is_empty() {
        return segments;
    }
    let gaps = (present.len() - 1) as f32 * 2.0 * s;
    let available = (r.w - gaps).max(0.0);
    let minimum = 4.0 * s;
    let total: i64 = present.iter().map(|&tier| count_of(tier)).sum();
    let mut widths: Vec<f32> = present.iter().map(|&tier| available * count_of(tier) as f32 / total as f32).collect();
    // Lift small segments to the minimum, taking the difference from the widest.
    for i in 0..widths.len() {
        if widths[i] < minimum {
            let lift = minimum - widths[i];
            widths[i] = minimum;
            let max = widths.iter().copied().fold(f32::MIN, f32::max);
            let widest = widths.iter().position(|&w| w == max).unwrap_or(0);
            widths[widest] = minimum.max(widths[widest] - lift);
        }
    }
    let mut g = g;
    let mut x = r.x;
    for (i, &tier) in present.iter().enumerate() {
        let segment = RectF::new(x, r.y, widths[i], r.h);
        if let Some(g) = g.as_deref_mut() {
            draw::fill_rounded(g, segment, 2.0 * s, t.tier_fill(tier));
        }
        segments.push((tier, segment));
        x += widths[i] + 2.0 * s;
    }
    segments
}

/// Donut: outer radius 40, thickness 10 (compact 22 and 6); track Stroke; value arc from 12 o'clock,
/// round ends.
pub fn donut(g: &Graphics, cx: f32, cy: f32, outer_radius: f32, thickness: f32, fraction: f64, color: Color) {
    let t = theme::tokens();
    let r = outer_radius - thickness / 2.0;
    let bx = RectF::new(cx - r, cy - r, 2.0 * r, 2.0 * r);
    g.draw_ellipse(t.stroke, thickness, bx.x, bx.y, bx.w, bx.h);
    let clamped = fraction.clamp(0.0, 1.0);
    if clamped >= 0.999 {
        g.draw_ellipse(color, thickness, bx.x, bx.y, bx.w, bx.h);
    } else if clamped > 0.0 {
        g.draw_arc(color, thickness, true, bx, -90.0, (clamped * 360.0) as f32);
    }
}

/// Sparkline: a 1.5 px Accent line, the area beneath at 14 % opacity, a dot r 2.5 on the last point.
pub fn sparkline(g: &Graphics, r: RectF, values: &[f64], dpi: u32) {
    if values.len() < 2 {
        return;
    }
    let t = theme::tokens();
    let s = dpi as f32 / 96.0;
    let max = values.iter().copied().fold(f64::MIN, f64::max).max(1e-9);
    let points: Vec<PointF> = values
        .iter()
        .enumerate()
        .map(|(i, &v)| {
            let x = r.x + r.w * i as f32 / (values.len() - 1) as f32;
            let y = r.bottom() - (v / max) as f32 * (r.h - 3.0 * s) - 0.5 * s;
            pt(x, y)
        })
        .collect();
    let area = Path::new();
    area.add_lines(&points);
    let last = points[points.len() - 1];
    area.add_line(last.x, last.y, r.right(), r.bottom());
    area.add_line(r.right(), r.bottom(), r.x, r.bottom());
    area.close_figure();
    g.fill_path(&area, t.accent.with_alpha(36));
    g.draw_lines(t.accent, 1.5 * s, true, &points);
    draw::circle(g, t.accent, last.x, last.y, 2.5 * s);
}

/// One timeline entry: a circle r 4 on a 1 px Stroke line, text Body, time Caption Text3 right-aligned.
#[allow(clippy::too_many_arguments)]
pub fn timeline_entry(g: &Graphics, line_x: f32, center_y: f32, text_x: f32, right_x: f32, text: &str, time: &str, first: bool, last: bool, pitch: f32, dpi: u32, text_color: Option<Color>) {
    let t = theme::tokens();
    let s = dpi as f32 / 96.0;
    let line = line_x.floor() + 0.5;
    if !first {
        draw::line(g, t.stroke, s, line, center_y - pitch / 2.0, line, center_y);
    }
    if !last {
        draw::line(g, t.stroke, s, line, center_y, line, center_y + pitch / 2.0);
    }
    draw::circle(g, t.surface, line, center_y, 4.0 * s);
    draw::ring(g, t.stroke_strong, 1.5 * s, line, center_y, 4.0 * s - 0.75 * s);
    let caption = theme::font(FontRole::Caption, dpi);
    let time_width = draw::text_width(time, &caption);
    draw::text_max(g, text, &theme::font(FontRole::Body, dpi), text_x, center_y, text_color.unwrap_or(t.text), (right_x - text_x - time_width as f32 - 8.0 * s) as i32);
    draw::text(g, time, &caption, right_x - time_width as f32, center_y, t.text3);
}

/// Metric tile, 128 x 52, radius 4, Bg inside a card: label CaptionStrong Text3 at +12 on y 16,
/// value BodyStrong at +12 on y 36. An out-of-range value gets the tier's 12 px shape and moves to +28.
#[allow(clippy::too_many_arguments)]
pub fn metric_tile(g: &mut Graphics, r: RectF, label: &str, value: &str, flagged: Option<Tier>, dpi: u32, hover: bool) {
    let t = theme::tokens();
    let s = dpi as f32 / 96.0;
    draw::fill_rounded(g, r, 4.0 * s, if hover { t.hover } else { t.bg });
    if t.is_high_contrast {
        draw::stroke_rounded(g, r, 4.0 * s, t.text, s);
    }
    draw::text_max(g, label, &theme::font(FontRole::CaptionStrong, dpi), r.x + 12.0 * s, r.y + 16.0 * s, t.text3, (r.w - 16.0 * s) as i32);
    let strong = theme::font(FontRole::BodyStrong, dpi);
    match flagged {
        Some(tier) => {
            draw::severity_tier(g, tier, r.x + 12.0 * s, r.y + 30.0 * s, 12, dpi, if hover { t.hover } else { t.bg });
            draw::text_max(g, value, &strong, r.x + 28.0 * s, r.y + 36.0 * s, t.tier_text(tier), (r.w - 32.0 * s) as i32);
        }
        None => draw::text_max(g, value, &strong, r.x + 12.0 * s, r.y + 36.0 * s, t.text, (r.w - 16.0 * s) as i32),
    }
}

/// Usage bar: progress-bar anatomy, track Stroke; fill StrokeStrong normally, MedFill at 90 % used
/// or more, HighFill below the low-space threshold. Free space is always written beside it.
pub fn usage_bar(g: &mut Graphics, r: RectF, used_fraction: f64, free_percent: f64, low_space_percent: i32) {
    let t = theme::tokens();
    let fill = if low_space_percent > 0 && free_percent < low_space_percent as f64 {
        t.high_fill
    } else if used_fraction >= 0.9 {
        t.med_fill
    } else {
        t.stroke_strong
    };
    progress_bar(g, r, Some(used_fraction), 0, Some(fill));
}

/// An animated progress ring control (radius 8, or 10 beside a Subtitle).
pub struct ProgressRing {
    kit: Kit,
    running: Cell<bool>,
    pub outer_radius: Cell<i32>,
}

impl ProgressRing {
    pub fn new() -> Rc<ProgressRing> {
        Rc::new(ProgressRing { kit: Kit::new(), running: Cell::new(false), outer_radius: Cell::new(8) })
    }

    fn key(&self) -> usize {
        self as *const ProgressRing as usize
    }

    pub fn set_running(&self, running: bool) {
        if self.running.replace(running) == running {
            return;
        }
        self.sync_animation();
        self.kit.invalidate();
    }

    pub fn set_visible(&self, visible: bool) {
        self.kit.set_visible(visible);
        self.sync_animation();
    }

    fn sync_animation(&self) {
        if self.running.get() && self.kit.visible() {
            let hwnd = self.kit.hwnd() as usize;
            win::animate(self.key(), move |_| win::invalidate(hwnd as _));
        } else {
            win::stop_animation(self.key());
        }
    }
}

impl KitControl for ProgressRing {
    fn kit(&self) -> &Kit {
        &self.kit
    }

    fn paint(&self, g: &mut Graphics) {
        let (w, h) = (self.kit.width() as f32, self.kit.height() as f32);
        ring(g, w / 2.0, h / 2.0, self.kit.sf(self.outer_radius.get() as f32), self.kit.dpi(), win::now_ms(), None);
    }

    fn on_destroy(&self) {
        win::stop_animation(self.key());
    }
}

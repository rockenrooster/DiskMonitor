//! Painters for badges and pills, and the filter chip (subplan 02, Badges, pills, chips).
//! Positions are device pixels.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use windows_sys::Win32::Foundation::RECT;

use super::buttons::{Handler, client_rect};
use super::control::{Kit, KitControl, preview};
use crate::ui::draw::{self, StateIcon};
use crate::ui::gdip::{Graphics, RectF};
use crate::ui::icons::IconName;
use crate::ui::theme::{self, FontRole, Level};
use dm_core::drives::HealthStatus;
use dm_core::events::Tier;
use dm_core::strings;

/// Width of a severity or health badge: 6, 12 px shape, 4, word, 8.
pub fn severity_width(word: &str, dpi: u32) -> i32 {
    let s = dpi as f32 / 96.0;
    (30.0 * s + draw::text_width(word, &theme::font(FontRole::CaptionStrong, dpi)) as f32).round_ties_even() as i32
}

/// Paints a severity badge (height 20, radius 10) with its top-left at (x, y); returns its width.
pub fn severity(g: &mut Graphics, x: f32, y: f32, level: Level, word: &str, dpi: u32) -> i32 {
    let t = theme::tokens();
    let s = dpi as f32 / 96.0;
    let (text, _, pill) = t.level_colors(level);
    let width = severity_width(word, dpi);
    let bx = RectF::new(x, y, width as f32, 20.0 * s);
    draw::fill_rounded(g, bx, 10.0 * s, pill);
    if t.is_high_contrast {
        draw::stroke_rounded(g, bx, 10.0 * s, t.text, s);
    }
    if level == Level::Neutral {
        draw::state(g, StateIcon::Skipped, x + 6.0 * s, y + 4.0 * s, 12, dpi, t.text3);
    } else {
        draw::severity(g, level, x + 6.0 * s, y + 4.0 * s, 12, dpi, text, pill);
    }
    draw::text(g, word, &theme::font(FontRole::CaptionStrong, dpi), x + 22.0 * s, y + 10.0 * s, text);
    width
}

pub fn tier(g: &mut Graphics, x: f32, y: f32, tier: Tier, dpi: u32) -> i32 {
    severity(g, x, y, Level::from_tier(tier), strings::tier_name(tier), dpi)
}

pub fn health(g: &mut Graphics, x: f32, y: f32, health: HealthStatus, dpi: u32) -> i32 {
    severity(g, x, y, Level::from_health(health), strings::health_name(health), dpi)
}

pub fn health_width(health: HealthStatus, dpi: u32) -> i32 {
    severity_width(strings::health_name(health), dpi)
}

pub fn pill_width(text: &str, dpi: u32) -> i32 {
    (16.0 * dpi as f32 / 96.0 + draw::text_width(text, &theme::font(FontRole::CaptionStrong, dpi)) as f32).round_ties_even() as i32
}

/// Paints a pill (height 20, radius 10, 8 px padding, CaptionStrong); returns its width.
pub fn pill(g: &mut Graphics, x: f32, y: f32, text: &str, level: Level, dpi: u32, centered: bool) -> i32 {
    let t = theme::tokens();
    let s = dpi as f32 / 96.0;
    let (text_color, _, fill) = t.level_colors(level);
    let width = pill_width(text, dpi);
    let bx = RectF::new(x, y, width as f32, 20.0 * s);
    draw::fill_rounded(g, bx, 10.0 * s, fill);
    if t.is_high_contrast {
        draw::stroke_rounded(g, bx, 10.0 * s, t.text, s);
    }
    let font = theme::font(FontRole::CaptionStrong, dpi);
    if centered {
        draw::text_centered(g, text, &font, x + width as f32 / 2.0, y + 10.0 * s, text_color);
    } else {
        draw::text(g, text, &font, x + 8.0 * s, y + 10.0 * s, text_color);
    }
    width
}

/// A filter chip: 28 px, radius 14, 12 px padding; an optional 14 px severity shape or 16 px icon,
/// the label (BodyStrong when on), an optional count in Text3. Toggles on click, Space and Enter.
pub struct Chip {
    kit: Kit,
    on: Cell<bool>,
    count: RefCell<Option<String>>,
    severity: Cell<Option<Level>>,
    icon: Cell<Option<IconName>>,
    text: RefCell<String>,
    /// When false a click only raises `on_toggled`; the owner decides the new state.
    pub auto_toggle: Cell<bool>,
    pub on_toggled: Handler,
}

impl Chip {
    pub fn new(text: &str) -> Rc<Chip> {
        Rc::new(Chip {
            kit: Kit::interactive(),
            on: Cell::new(false),
            count: RefCell::new(None),
            severity: Cell::new(None),
            icon: Cell::new(None),
            text: RefCell::new(text.to_string()),
            auto_toggle: Cell::new(true),
            on_toggled: Handler::default(),
        })
    }

    pub fn is_on(&self) -> bool {
        self.on.get() || self.kit.preview() & preview::SELECTED != 0
    }

    pub fn set_on(&self, value: bool) {
        if self.on.replace(value) != value {
            self.kit.invalidate();
            self.kit.request_parent_layout();
        }
    }

    pub fn set_count(&self, count: Option<&str>) {
        if self.count.borrow().as_deref() != count {
            *self.count.borrow_mut() = count.map(String::from);
            self.kit.invalidate();
            self.kit.request_parent_layout();
        }
    }

    pub fn set_severity(&self, level: Option<Level>) {
        self.severity.set(level);
        self.kit.invalidate();
    }

    pub fn set_icon(&self, icon: Option<IconName>) {
        self.icon.set(icon);
        self.kit.invalidate();
    }

    pub fn set_text(&self, text: &str) {
        if *self.text.borrow() != text {
            *self.text.borrow_mut() = text.to_string();
            self.kit.invalidate();
            self.kit.request_parent_layout();
        }
    }

    pub fn preferred_width(&self) -> i32 {
        measure(&self.text.borrow(), self.count.borrow().as_deref(), self.severity.get().is_some() || self.icon.get().is_some(), self.is_on(), self.kit.dpi())
    }
}

pub fn measure(text: &str, count: Option<&str>, has_slot: bool, on: bool, dpi: u32) -> i32 {
    let s = dpi as f32 / 96.0;
    let mut width = 24.0 * s + if has_slot { 20.0 * s } else { 0.0 } + draw::text_width(text, &theme::font(if on { FontRole::BodyStrong } else { FontRole::Body }, dpi)) as f32;
    if let Some(count) = count.filter(|c| !c.is_empty()) {
        width += 6.0 * s + draw::text_width(count, &theme::font(FontRole::Body, dpi)) as f32;
    }
    width.round_ties_even() as i32
}

#[allow(clippy::too_many_arguments)]
pub fn render_chip(g: &mut Graphics, r: RECT, text: &str, count: Option<&str>, severity: Option<Level>, icon: Option<IconName>, on: bool, hover: bool, focus: bool, disabled: bool, dpi: u32) {
    let t = theme::tokens();
    let s = dpi as f32 / 96.0;
    let bx = RectF::new(r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32);
    let radius = bx.h / 2.0;
    let fill = if on {
        t.selected
    } else if hover && !disabled {
        t.hover
    } else {
        t.surface
    };
    let border = if on {
        t.accent
    } else if hover && !disabled {
        t.stroke_strong
    } else {
        t.stroke
    };
    draw::fill_rounded(g, bx, radius, fill);
    draw::stroke_rounded(g, bx, radius, if t.is_high_contrast && hover { t.accent } else { border }, if t.is_high_contrast && hover { 2.0 * s } else { s });
    let mut x = bx.x + 12.0 * s;
    let center_y = bx.y + bx.h / 2.0;
    if let Some(level) = severity {
        let (shape, _, _) = t.level_colors(level);
        draw::severity(g, level, x, center_y - 7.0 * s, 14, dpi, if disabled { t.text_disabled } else { shape }, fill);
        x += 20.0 * s;
    } else if let Some(shown) = icon {
        draw::icon(g, shown, x - s, center_y - 8.0 * s, 16, dpi, if disabled { t.text_disabled } else { t.text2 });
        x += 20.0 * s;
    }
    let text_color = if disabled {
        t.text_disabled
    } else if on {
        t.on_selected
    } else {
        t.text
    };
    let font = theme::font(if on { FontRole::BodyStrong } else { FontRole::Body }, dpi);
    draw::text(g, text, &font, x, center_y, text_color);
    if let Some(count) = count.filter(|c| !c.is_empty()) {
        x += draw::text_width(text, &font) as f32 + 6.0 * s;
        let color = if disabled {
            t.text_disabled
        } else if on && t.is_high_contrast {
            t.on_selected
        } else {
            t.text3
        };
        draw::text(g, count, &theme::font(FontRole::Body, dpi), x, center_y, color);
    }
    if focus {
        draw::focus_ring(g, bx, radius, dpi);
    }
}

impl KitControl for Chip {
    fn kit(&self) -> &Kit {
        &self.kit
    }

    fn paint(&self, g: &mut Graphics) {
        render_chip(
            g,
            client_rect(&self.kit),
            &self.text.borrow(),
            self.count.borrow().as_deref(),
            self.severity.get(),
            self.icon.get(),
            self.is_on(),
            self.kit.show_hover(),
            false,
            self.kit.show_disabled(),
            self.kit.dpi(),
        );
    }

    fn on_click(&self) {
        if self.auto_toggle.get() {
            self.set_on(!self.is_on());
        }
        self.on_toggled.fire();
    }

    fn focus_ring_radius(&self) -> f32 {
        self.kit.height() as f32 / 2.0
    }
}

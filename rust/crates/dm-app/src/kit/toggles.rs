//! The segmented control, switch, check box and radio (subplan 02, Inputs).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_LEFT, VK_RIGHT};

use super::buttons::{Handler, client_rect};
use super::control::{Kit, KitControl};
use crate::ui::draw;
use crate::ui::gdip::{Graphics, RectF, pt};
use crate::ui::theme::{self, FontRole};
use dm_core::strings;

fn rectf(r: RECT) -> RectF {
    RectF::new(r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32)
}

/// The segmented control: container Surface (Bg when inset), Stroke, radius 4; segment width =
/// label + 28. The selected segment is a Selected rectangle inset 2 px with a 2 px Accent
/// underline; its label BodyStrong raised 1 px. Arrow keys move the selection.
pub struct Segmented {
    kit: Kit,
    items: RefCell<Vec<String>>,
    selected: Cell<usize>,
    hover: Cell<i32>,
    pub compact: Cell<bool>,
    pub inset: Cell<bool>,
    pub on_selection_changed: Handler,
}

impl Segmented {
    pub fn new() -> Rc<Segmented> {
        Rc::new(Segmented {
            kit: Kit::interactive(),
            items: RefCell::new(Vec::new()),
            selected: Cell::new(0),
            hover: Cell::new(-1),
            compact: Cell::new(false),
            inset: Cell::new(false),
            on_selection_changed: Handler::default(),
        })
    }

    pub fn selected_index(&self) -> usize {
        self.selected.get()
    }

    pub fn set_selected_index(&self, value: usize) {
        let count = self.items.borrow().len();
        let clamped = value.min(count.saturating_sub(1));
        if clamped != self.selected.get() {
            self.selected.set(clamped);
            self.kit.invalidate();
            self.kit.request_parent_layout();
        }
    }

    pub fn set_items(&self, items: Vec<String>, selected: usize) {
        let count = items.len();
        *self.items.borrow_mut() = items;
        self.selected.set(selected.min(count.saturating_sub(1)));
        self.kit.invalidate();
    }

    pub fn preferred_width(&self) -> i32 {
        widths(&self.items.borrow(), self.selected.get(), self.kit.dpi()).iter().sum()
    }

    fn select(&self, index: usize) {
        if index != self.selected.get() {
            self.set_selected_index(index);
            self.on_selection_changed.fire();
        }
    }

    fn index_at(&self, x: i32) -> i32 {
        let mut left = 0;
        for (i, w) in widths(&self.items.borrow(), self.selected.get(), self.kit.dpi()).into_iter().enumerate() {
            if x >= left && x < left + w {
                return i as i32;
            }
            left += w;
        }
        -1
    }
}

pub fn widths(items: &[String], selected: usize, dpi: u32) -> Vec<i32> {
    items
        .iter()
        .enumerate()
        .map(|(i, item)| {
            let font = theme::font(if i == selected { FontRole::BodyStrong } else { FontRole::Body }, dpi);
            (draw::text_width(item, &font) as f32 + 28.0 * dpi as f32 / 96.0).round_ties_even() as i32
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
pub fn render_segmented(g: &mut Graphics, r: RECT, items: &[String], selected: usize, hover: i32, inset: bool, focus: bool, dpi: u32) {
    let t = theme::tokens();
    let s = dpi as f32 / 96.0;
    let bx = rectf(r);
    draw::fill_rounded(g, bx, 4.0 * s, if inset { t.bg } else { t.surface });
    draw::stroke_rounded(g, bx, 4.0 * s, t.stroke, s);
    let widths = widths(items, selected, dpi);
    let mut x = bx.x;
    for (i, item) in items.iter().enumerate() {
        let w = widths[i] as f32;
        let center = x + w / 2.0;
        if i == selected {
            draw::fill_rounded(g, RectF::new(x + 2.0 * s, bx.y + 2.0 * s, w - 4.0 * s, bx.h - 4.0 * s), 3.0 * s, t.selected);
            draw::fill_rounded(g, RectF::new(x + 10.0 * s, bx.bottom() - 5.0 * s, w - 20.0 * s, 2.0 * s), s, t.accent);
            draw::text_centered(g, item, &theme::font(FontRole::BodyStrong, dpi), center, bx.y + bx.h / 2.0 - s, t.on_selected);
        } else {
            if i as i32 == hover {
                draw::fill_rounded(g, RectF::new(x + 2.0 * s, bx.y + 2.0 * s, w - 4.0 * s, bx.h - 4.0 * s), 3.0 * s, t.hover);
            }
            draw::text_centered(g, item, &theme::font(FontRole::Body, dpi), center, bx.y + bx.h / 2.0, t.text2);
        }
        if i > 0 && i - 1 != selected && i != selected {
            let line = x.floor() + 0.5;
            draw::line(g, t.stroke, s, line, bx.y + 8.0 * s, line, bx.bottom() - 8.0 * s);
        }
        x += w;
    }
    if focus {
        draw::focus_ring(g, bx, 4.0 * s, dpi);
    }
}

impl KitControl for Segmented {
    fn kit(&self) -> &Kit {
        &self.kit
    }

    fn paint(&self, g: &mut Graphics) {
        let hover = if self.kit.show_disabled() { -1 } else { self.hover.get() };
        render_segmented(g, client_rect(&self.kit), &self.items.borrow(), self.selected.get(), hover, self.inset.get(), false, self.kit.dpi());
    }

    fn activates_on_keys(&self) -> bool {
        false
    }

    fn on_key_down(&self, vk: u32) -> bool {
        let count = self.items.borrow().len();
        if (vk == VK_LEFT as u32 || vk == VK_RIGHT as u32) && count > 0 {
            let current = self.selected.get() as i64;
            let next = (current + if vk == VK_RIGHT as u32 { 1 } else { -1 }).clamp(0, count as i64 - 1);
            self.select(next as usize);
            return true;
        }
        false
    }

    fn on_mouse_move(&self, x: i32, _y: i32) {
        let index = self.index_at(x);
        if index != self.hover.get() {
            self.hover.set(index);
            self.kit.invalidate();
        }
    }

    fn on_mouse_leave(&self) {
        self.hover.set(-1);
        self.kit.invalidate();
    }

    fn on_mouse_up(&self, x: i32, _y: i32) {
        let index = self.index_at(x);
        if index >= 0 {
            self.select(index as usize);
        }
    }
}

/// The switch: 40 x 20, radius 10, knob r 6 (r 7 on hover). Space toggles.
pub struct Switch {
    kit: Kit,
    checked: Cell<bool>,
    /// Why the switch is disabled; shown as its tooltip.
    pub disabled_reason: RefCell<Option<String>>,
    pub on_checked_changed: Handler,
}

impl Switch {
    pub fn new() -> Rc<Switch> {
        Rc::new(Switch { kit: Kit::interactive(), checked: Cell::new(false), disabled_reason: RefCell::new(None), on_checked_changed: Handler::default() })
    }

    pub fn checked(&self) -> bool {
        self.checked.get()
    }

    pub fn set_checked(&self, value: bool) {
        if self.checked.replace(value) != value {
            self.kit.invalidate();
        }
    }

    pub fn accessible_state(&self) -> &'static str {
        if self.checked.get() { strings::SWITCH_ON } else { strings::SWITCH_OFF }
    }

    fn track(&self) -> RECT {
        let top = (self.kit.height() - self.kit.s(20)) / 2;
        RECT { left: 0, top, right: self.kit.s(40), bottom: top + self.kit.s(20) }
    }
}

pub fn render_switch(g: &mut Graphics, r: RECT, on: bool, hover: bool, disabled: bool, focus: bool, dpi: u32) {
    let t = theme::tokens();
    let s = dpi as f32 / 96.0;
    let radius = 10.0 * s;
    let bx = rectf(r);
    if on {
        draw::fill_rounded(g, bx, radius, if disabled { t.hover } else if hover { t.accent_hover } else { t.accent });
    } else {
        draw::fill_rounded(g, bx, radius, if disabled { t.bg } else if hover { t.hover } else { t.surface });
        draw::stroke_rounded(g, bx, radius, if disabled { t.stroke } else { t.stroke_strong }, s);
    }
    if t.is_high_contrast && hover {
        draw::stroke_rounded(g, bx, radius, t.accent, 2.0 * s);
    }
    let knob = if hover && !disabled { 7.0 } else { 6.0 } * s;
    let cx = bx.x + if on { 30.0 } else { 10.0 } * s;
    let color = if disabled {
        t.text_disabled
    } else if on {
        t.on_accent
    } else {
        t.text2
    };
    draw::circle(g, color, cx, bx.y + bx.h / 2.0, knob);
    if focus {
        draw::focus_ring(g, bx, radius, dpi);
    }
}

impl KitControl for Switch {
    fn kit(&self) -> &Kit {
        &self.kit
    }

    fn paint(&self, g: &mut Graphics) {
        render_switch(g, self.track(), self.checked.get(), self.kit.show_hover(), self.kit.show_disabled(), false, self.kit.dpi());
    }

    fn on_click(&self) {
        self.set_checked(!self.checked.get());
        self.on_checked_changed.fire();
    }

    fn hover_text(&self) -> Option<String> {
        if !self.kit.enabled()
            && let Some(reason) = self.disabled_reason.borrow().clone()
        {
            return Some(reason);
        }
        self.kit.tooltip.borrow().clone()
    }

    fn focus_ring_rect(&self) -> RectF {
        rectf(self.track())
    }

    fn focus_ring_radius(&self) -> f32 {
        self.kit.sf(10.0)
    }
}

/// The check box: 18 x 18, radius 3; label Body 10 px to the right, clickable.
pub struct CheckBox {
    kit: Kit,
    checked: Cell<bool>,
    text: RefCell<String>,
    pub on_checked_changed: Handler,
}

impl CheckBox {
    pub fn new(text: &str) -> Rc<CheckBox> {
        Rc::new(CheckBox { kit: Kit::interactive(), checked: Cell::new(false), text: RefCell::new(text.to_string()), on_checked_changed: Handler::default() })
    }

    pub fn checked(&self) -> bool {
        self.checked.get()
    }

    pub fn set_checked(&self, value: bool) {
        if self.checked.replace(value) != value {
            self.kit.invalidate();
        }
    }

    pub fn set_text(&self, text: &str) {
        *self.text.borrow_mut() = text.to_string();
        self.kit.invalidate();
    }

    pub fn preferred_width(&self) -> i32 {
        let text = self.text.borrow();
        self.kit.s(18) + if text.is_empty() { 0 } else { self.kit.s(10) + draw::text_width(&text, &self.kit.font(FontRole::Body)) }
    }

    fn box_rect(&self) -> RECT {
        let top = (self.kit.height() - self.kit.s(18)) / 2;
        RECT { left: 0, top, right: self.kit.s(18), bottom: top + self.kit.s(18) }
    }
}

pub fn render_check(g: &mut Graphics, r: RECT, on: bool, hover: bool, disabled: bool, focus: bool, dpi: u32) {
    let t = theme::tokens();
    let s = dpi as f32 / 96.0;
    let bx = rectf(r);
    if on {
        draw::fill_rounded(g, bx, 3.0 * s, if disabled { t.hover } else if hover { t.accent_hover } else { t.accent });
        let check = [pt(bx.x + 4.5 * s, bx.y + 9.5 * s), pt(bx.x + 7.75 * s, bx.y + 12.5 * s), pt(bx.x + 13.5 * s, bx.y + 5.75 * s)];
        g.draw_lines(if disabled { t.text_disabled } else { t.on_accent }, 2.0 * s, true, &check);
    } else {
        draw::fill_rounded(g, bx, 3.0 * s, if disabled { t.bg } else if hover { t.hover } else { t.surface });
        draw::stroke_rounded(g, bx, 3.0 * s, if disabled { t.stroke } else { t.stroke_strong }, s);
    }
    if focus {
        draw::focus_ring(g, bx, 3.0 * s, dpi);
    }
}

impl KitControl for CheckBox {
    fn kit(&self) -> &Kit {
        &self.kit
    }

    fn paint(&self, g: &mut Graphics) {
        let disabled = self.kit.show_disabled();
        render_check(g, self.box_rect(), self.checked.get(), self.kit.show_hover(), disabled, false, self.kit.dpi());
        let text = self.text.borrow();
        if !text.is_empty() {
            let t = self.kit.t();
            draw::text(g, &text, &self.kit.font(FontRole::Body), self.kit.s(28) as f32, self.kit.height() as f32 / 2.0, if disabled { t.text_disabled } else { t.text });
        }
    }

    fn on_click(&self) {
        self.set_checked(!self.checked.get());
        self.on_checked_changed.fire();
    }

    fn focus_ring_rect(&self) -> RectF {
        rectf(self.box_rect())
    }

    fn focus_ring_radius(&self) -> f32 {
        self.kit.sf(3.0)
    }
}

/// A radio button (18 px), as on MediaVerifier's sheets. Disk Monitor's screens do not use it.
pub fn render_radio(g: &Graphics, cx: f32, cy: f32, on: bool, hover: bool, dpi: u32) {
    let t = theme::tokens();
    let s = dpi as f32 / 96.0;
    if on {
        draw::circle(g, if hover { t.accent_hover } else { t.accent }, cx, cy, 9.0 * s);
        draw::circle(g, t.on_accent, cx, cy, 4.0 * s);
    } else {
        draw::circle(g, if hover { t.hover } else { t.surface }, cx, cy, 9.0 * s);
        draw::ring(g, t.stroke_strong, s, cx, cy, 8.5 * s);
    }
}

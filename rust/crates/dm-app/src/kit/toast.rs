//! An in-app toast: 360 x 64, fades in over 150 ms, stays 5 s (paused while hovered) and fades out
//! over 150 ms; a close button and an optional action. The shell stacks them.

use std::cell::Cell;
use std::rc::{Rc, Weak};

use windows_sys::Win32::Foundation::{HWND, RECT};

use super::buttons::{self, ButtonLook, ButtonVariant, Handler};
use super::popups::{self, Popup, PopupContent};
use super::surfaces;
use crate::ui::gdip::Graphics;
use crate::ui::icons::IconName;
use crate::ui::theme::{self, Level};
use crate::ui::win;

pub struct ToastPopup {
    popup: Popup,
    level: Option<Level>,
    title: String,
    text: Option<String>,
    action_label: Option<String>,
    action: Option<Rc<dyn Fn()>>,
    shown_at: Cell<u64>,
    fade_out_at: Cell<u64>,
    hovered: Cell<bool>,
    hover_part: Cell<i32>,
    pub on_finished: Handler,
    me: std::cell::RefCell<Weak<ToastPopup>>,
}

fn rect(x: i32, y: i32, w: i32, h: i32) -> RECT {
    RECT { left: x, top: y, right: x + w, bottom: y + h }
}

/// The close and action button rectangles of a toast surface.
fn parts(width: i32, action_label: Option<&str>, dpi: u32) -> (RECT, Option<RECT>) {
    let s = dpi as f32 / 96.0;
    let r = |v: f32| (v * s).round_ties_even() as i32;
    let close = rect(width - r(40.0), r(18.0), r(28.0), r(28.0));
    let action = action_label.filter(|l| !l.is_empty()).map(|label| {
        let w = buttons::measure_width(label, false, false, ButtonVariant::Secondary, true, dpi);
        rect(close.left - r(4.0) - w, close.top, w, close.bottom - close.top)
    });
    (close, action)
}

/// Paints a toast surface; used by the popup and the harness.
#[allow(clippy::too_many_arguments)]
pub fn paint_toast(g: &mut Graphics, bounds: RECT, level: Option<Level>, title: &str, text: Option<&str>, action_label: Option<&str>, hover_part: i32, dpi: u32) {
    let s = dpi as f32 / 96.0;
    let (close, action) = parts(bounds.right - bounds.left, action_label, dpi);
    let offset = |r: RECT| RECT { left: r.left + bounds.left, top: r.top + bounds.top, right: r.right + bounds.left, bottom: r.bottom + bounds.top };
    let close = offset(close);
    let action = action.map(offset);
    // The text ends 12 px before the action (or the close button), so a long action never covers it.
    let text_right = (bounds.right as f32 - 104.0 * s).min(action.map_or(close.left, |a| a.left) as f32 - 12.0 * s);
    surfaces::toast_content(g, bounds, level, title, text, dpi, Some(text_right));
    buttons::render(g, close, ButtonVariant::Subtle, "", Some(IconName::Close), false, ButtonLook { hover: hover_part == 1, ..Default::default() }, dpi, false, 0, None);
    if let (Some(shown), Some(label)) = (action, action_label) {
        buttons::render(g, shown, ButtonVariant::Secondary, label, None, false, ButtonLook { hover: hover_part == 0, ..Default::default() }, dpi, false, 0, None);
    }
}

impl ToastPopup {
    pub fn new(level: Option<Level>, title: &str, text: Option<&str>, action_label: Option<&str>, action: Option<Rc<dyn Fn()>>, dpi: u32) -> Rc<ToastPopup> {
        let toast = Rc::new(ToastPopup {
            popup: Popup::new(false, false),
            level,
            title: title.to_string(),
            text: text.map(String::from),
            action_label: action_label.map(String::from),
            action,
            shown_at: Cell::new(0),
            fade_out_at: Cell::new(u64::MAX),
            hovered: Cell::new(false),
            hover_part: Cell::new(-1),
            on_finished: Handler::default(),
            me: std::cell::RefCell::new(Weak::new()),
        });
        *toast.me.borrow_mut() = Rc::downgrade(&toast);
        toast.popup.dpi.set(dpi);
        toast
    }

    fn key(&self) -> usize {
        self as *const ToastPopup as usize
    }

    /// Creates the window and starts the fade-in.
    pub fn start(self: &Rc<Self>, owner: HWND) {
        popups::create_popup(self, owner);
        self.shown_at.set(win::now_ms());
        let opacity = if theme::animations_enabled() { 0 } else { 255 };
        popups::set_opacity(self.as_ref(), opacity);
        let me = self.me.borrow().clone();
        win::animate(self.key(), move |now| {
            if let Some(toast) = me.upgrade() {
                toast.tick(now);
            }
        });
    }

    /// Closes at once, without the fade or `on_finished` (the shell dropped it).
    pub fn close(&self) {
        win::stop_animation(self.key());
        win::destroy(self.popup.hwnd());
    }

    pub fn is_visible(&self) -> bool {
        self.popup.visible()
    }

    pub fn dismiss(&self) {
        if self.fade_out_at.get() == u64::MAX {
            self.fade_out_at.set(win::now_ms());
        }
    }

    fn part_at(&self, x: i32, y: i32) -> i32 {
        let (w, _) = self.surface_size();
        let (close, action) = parts(w, self.action_label.as_deref(), self.popup.dpi.get());
        let inside = |r: RECT| x >= r.left && x < r.right && y >= r.top && y < r.bottom;
        if inside(close) {
            1
        } else if action.is_some_and(inside) {
            0
        } else {
            -1
        }
    }

    fn tick(&self, now: u64) {
        let animate = theme::animations_enabled();
        if now >= self.fade_out_at.get() {
            let t = if animate { (now - self.fade_out_at.get()) as f64 / 150.0 } else { 1.0 };
            if t >= 1.0 {
                win::stop_animation(self.key());
                win::destroy(self.popup.hwnd());
                self.on_finished.fire();
                return;
            }
            popups::set_opacity(self, (255.0 * (1.0 - t)) as u8);
            return;
        }
        if self.hovered.get() {
            self.shown_at.set(now.saturating_sub(150));
        }
        let age = now.saturating_sub(self.shown_at.get()) as f64;
        if age < 150.0 && animate {
            popups::set_opacity(self, (255.0 * age / 150.0) as u8);
        } else if self.popup.opacity() != 255 {
            popups::set_opacity(self, 255);
        }
        if age >= 150.0 + 5000.0 {
            self.fade_out_at.set(now);
        }
    }

    /// Moves the toast so its surface's top-left corner is at a screen point.
    pub fn place(&self, x: i32, y: i32) {
        popups::set_surface_location(self, x, y);
        if !self.popup.visible() {
            popups::show(self);
        }
    }

    pub fn surface(&self) -> (i32, i32) {
        self.surface_size()
    }
}

impl PopupContent for ToastPopup {
    fn popup(&self) -> &Popup {
        &self.popup
    }

    fn surface_size(&self) -> (i32, i32) {
        (self.popup.s(360), self.popup.s(64))
    }

    fn paint_surface(&self, g: &mut Graphics, width: i32, height: i32) {
        paint_toast(g, RECT { left: 0, top: 0, right: width, bottom: height }, self.level, &self.title, self.text.as_deref(), self.action_label.as_deref(), self.hover_part.get(), self.popup.dpi.get());
    }

    fn on_mouse_move(&self, x: i32, y: i32) {
        self.hovered.set(true);
        let part = self.part_at(x, y);
        if part != self.hover_part.get() {
            self.hover_part.set(part);
            popups::render(self);
        }
    }

    fn on_mouse_leave(&self) {
        self.hovered.set(false);
        self.hover_part.set(-1);
        self.shown_at.set(win::now_ms().saturating_sub(150));
        popups::render(self);
    }

    fn on_mouse_up(&self, x: i32, y: i32) {
        match self.part_at(x, y) {
            1 => self.dismiss(),
            0 => {
                if let Some(action) = self.action.clone() {
                    action();
                }
                self.dismiss();
            }
            _ => {}
        }
    }

    fn on_closed(&self) {
        win::stop_animation(self.key());
    }
}

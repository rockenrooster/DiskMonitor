//! Painters for cards, info bars, dialogs, toasts, empty states and skeletons (subplan 02), and the
//! card, info bar and empty-state controls.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_ESCAPE, VK_RETURN, VK_SPACE};
use windows_sys::Win32::UI::WindowsAndMessaging::IDC_HAND;

use super::buttons::{self, Button, ButtonLook, ButtonVariant, Handler};
use super::control::{self, Kit, KitControl};
use super::graphics;
use crate::ui::draw;
use crate::ui::gdip::{Color, Graphics, RectF};
use crate::ui::icons::IconName;
use crate::ui::theme::{self, FontRole, Level};
use crate::ui::win;

fn rectf(r: RECT) -> RectF {
    RectF::new(r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32)
}

/// Card: Surface, 1 px Stroke, radius 8; title CaptionStrong Text3 at +16, centred 22 px below the top.
pub fn card(g: &mut Graphics, r: RectF, title: Option<&str>, dpi: u32, hover: bool, tile: bool) {
    let t = theme::tokens();
    let s = dpi as f32 / 96.0;
    draw::fill_rounded(g, r, 8.0 * s, if hover && tile { t.hover } else { t.surface });
    let border = if t.is_high_contrast && hover {
        t.accent
    } else if hover {
        t.stroke_strong
    } else {
        t.stroke
    };
    draw::stroke_rounded(g, r, 8.0 * s, border, if t.is_high_contrast && hover { 2.0 * s } else { s });
    if let Some(title) = title.filter(|t| !t.is_empty()) {
        draw::text_max(g, title, &theme::font(FontRole::CaptionStrong, dpi), r.x + 16.0 * s, r.y + 22.0 * s, t.text3, (r.w - 32.0 * s) as i32);
    }
}

/// Info bar: radius 4, the level's Pill fill, a 3 px Fill bar on the left, a 16 px shape at +14, text
/// Body at +40, an optional action in BodyStrong Accent with a 1 px underline, 16 px from the right.
/// Returns the action's bounds (empty when there is none).
#[allow(clippy::too_many_arguments)]
pub fn info_bar(g: &mut Graphics, r: RectF, level: Level, text: &str, action: Option<&str>, dpi: u32, action_hover: bool, right_reserve: f32) -> RectF {
    let t = theme::tokens();
    let s = dpi as f32 / 96.0;
    let shown = if level == Level::Neutral { Level::Low } else { level };
    let (shape, fill, pill) = t.level_colors(shown);
    draw::fill_rounded(g, r, 4.0 * s, pill);
    if t.is_high_contrast {
        draw::stroke_rounded(g, r, 4.0 * s, t.text, s);
    }
    draw::fill_rounded(g, RectF::new(r.x, r.y, 3.0 * s, r.h), 1.5 * s, fill);
    draw::severity(g, shown, r.x + 14.0 * s, r.y + (r.h - 16.0 * s) / 2.0, 16, dpi, shape, pill);
    let center_y = r.y + r.h / 2.0;
    let mut action_bounds = RectF::default();
    let mut text_right = r.right() - 16.0 * s - right_reserve;
    if let Some(action) = action.filter(|a| !a.is_empty()) {
        let strong = theme::font(FontRole::BodyStrong, dpi);
        let width = draw::text_width(action, &strong) as f32;
        let x = r.right() - 16.0 * s - right_reserve - width;
        let color = if action_hover { t.accent_hover } else { t.accent };
        draw::text(g, action, &strong, x, center_y, color);
        let underline = (center_y + 9.0 * s).floor() + 0.5;
        draw::line(g, color, s, x, underline, x + width, underline);
        action_bounds = RectF::new(x - 4.0 * s, r.y, width + 8.0 * s, r.h);
        text_right = x - 16.0 * s;
    }
    draw::text_max(g, text, &theme::font(FontRole::Body, dpi), r.x + 40.0 * s, center_y, t.text, (text_right - r.x - 40.0 * s).max(1.0) as i32);
    action_bounds
}

/// Dialog surface: Raised, Stroke, radius 8, shadow; title Subtitle centred 34 px below the top.
pub fn dialog_surface(g: &mut Graphics, r: RECT, title: &str, dpi: u32, shadow: bool) {
    let t = theme::tokens();
    let s = dpi as f32 / 96.0;
    if shadow {
        draw::shadow(g, r.left, r.top, r.right - r.left, r.bottom - r.top, (8.0 * s).round_ties_even() as i32, dpi);
        g.prepare_shapes();
    }
    let bx = rectf(r);
    draw::fill_rounded(g, bx, 8.0 * s, t.raised);
    draw::stroke_rounded(g, bx, 8.0 * s, t.stroke, s);
    if !title.is_empty() {
        draw::text_max(g, title, &theme::font(FontRole::Subtitle, dpi), bx.x + 24.0 * s, bx.y + 34.0 * s, t.text, (bx.w - 48.0 * s) as i32);
    }
}

/// Toast: 360 x 64, radius 8, Raised, Stroke, shadow; a 3 x 48 bar in the level's Fill; 16 px shape
/// at (16, 14); title BodyStrong at +44 on y 22; text Caption Text2 on y 43.
#[allow(clippy::too_many_arguments)]
pub fn toast_content(g: &mut Graphics, r: RECT, level: Option<Level>, title: &str, text: Option<&str>, dpi: u32, text_right: Option<f32>) {
    let t = theme::tokens();
    let s = dpi as f32 / 96.0;
    let bx = rectf(r);
    if let Some(shown) = level {
        let (shape, fill, _) = t.level_colors(shown);
        draw::fill_rounded(g, RectF::new(bx.x, bx.y + 8.0 * s, 3.0 * s, 48.0 * s), 1.5 * s, fill);
        draw::severity(g, shown, bx.x + 16.0 * s, bx.y + 14.0 * s, 16, dpi, shape, t.raised);
    }
    let x = bx.x + if level.is_none() { 16.0 } else { 44.0 } * s;
    let right = text_right.unwrap_or(bx.right() - 104.0 * s);
    draw::text_max(g, title, &theme::font(FontRole::BodyStrong, dpi), x, bx.y + 22.0 * s, t.text, (right - x) as i32);
    if let Some(text) = text.filter(|t| !t.is_empty()) {
        draw::text_max(g, text, &theme::font(FontRole::Caption, dpi), x, bx.y + 43.0 * s, t.text2, (right - x) as i32);
    }
}

/// Empty state: a centred column with a 48 px (or 32 px) icon in Text3, the headline in Subtitle and
/// one or two sentences in Body Text2. Returns the y below the text, where a button may go.
#[allow(clippy::too_many_arguments)]
pub fn empty_state(g: &mut Graphics, area: RectF, icon: IconName, icon_size: i32, headline: &str, text: Option<&str>, dpi: u32, top: Option<f32>) -> f32 {
    let t = theme::tokens();
    let s = dpi as f32 / 96.0;
    let body = theme::font(FontRole::Body, dpi);
    let lines = match text.filter(|t| !t.is_empty()) {
        Some(text) => draw::wrap(text, &body, (area.w - 32.0 * s).min(520.0 * s) as i32),
        None => Vec::new(),
    };
    let height = icon_size as f32 * s + 18.0 * s + 6.0 * s + lines.len() as f32 * 24.0 * s;
    let mut y = top.unwrap_or(area.y + (area.h - height) / 2.0);
    let cx = area.x + area.w / 2.0;
    draw::icon(g, icon, cx - icon_size as f32 * s / 2.0, y, icon_size, dpi, t.text3);
    y += icon_size as f32 * s + 18.0 * s;
    draw::text_centered(g, headline, &theme::font(FontRole::Subtitle, dpi), cx, y, t.text);
    y += 24.0 * s;
    for line in &lines {
        draw::text_centered(g, line, &body, cx, y, t.text2);
        y += 24.0 * s;
    }
    y - 12.0 * s
}

/// A skeleton row: a 16 px circle, a 10 px bar and an 8 px bar at 60 % opacity, in Hover.
pub fn skeleton_row(g: &mut Graphics, x: f32, y: f32, first_width: f32, second_width: f32, dpi: u32) {
    let t = theme::tokens();
    let s = dpi as f32 / 96.0;
    // High contrast maps Hover to the window colour, so the bars use GrayText there.
    let bar = if t.is_high_contrast { t.text_disabled } else { t.hover };
    draw::fill_rounded(g, RectF::new(x, y + 2.0 * s, 16.0 * s, 16.0 * s), 8.0 * s, bar);
    draw::fill_rounded(g, RectF::new(x + 28.0 * s, y, first_width, 10.0 * s), 4.0 * s, bar);
    draw::fill_rounded(g, RectF::new(x + 28.0 * s, y + 14.0 * s, second_width, 8.0 * s), 4.0 * s, bar.with_alpha(153));
}

/// A card container: Surface, Stroke, radius 8, 16 px padding, an upper-case title. A card that acts
/// as a button gets StrokeStrong on hover (stat tiles also the Hover fill) and is focusable.
pub struct Card {
    kit: Kit,
    pub title: RefCell<Option<String>>,
    /// Stat tiles take the Hover fill on hover, not only the border.
    pub is_tile: Cell<bool>,
    clickable: Cell<bool>,
    /// Paints the card's content over its surface.
    pub painter: RefCell<Option<Rc<dyn Fn(&Card, &mut Graphics)>>>,
    pub on_click: Handler,
}

impl Card {
    pub fn new(title: Option<&str>) -> Rc<Card> {
        let card = Rc::new(Card {
            kit: Kit::interactive(),
            title: RefCell::new(title.map(String::from)),
            is_tile: Cell::new(false),
            clickable: Cell::new(false),
            painter: RefCell::new(None),
            on_click: Handler::default(),
        });
        card.kit.set_tab_stop(false);
        card
    }

    pub fn set_painter(&self, painter: impl Fn(&Card, &mut Graphics) + 'static) {
        *self.painter.borrow_mut() = Some(Rc::new(painter));
    }

    pub fn clickable(&self) -> bool {
        self.clickable.get()
    }

    pub fn set_clickable(&self, value: bool) {
        self.clickable.set(value);
        self.kit.set_tab_stop(value);
    }

    /// Colour children should use as their backdrop.
    pub fn surface_color(&self) -> Color {
        let t = theme::tokens();
        if self.clickable.get() && self.kit.show_hover() && self.is_tile.get() { t.hover } else { t.surface }
    }
}

impl KitControl for Card {
    fn kit(&self) -> &Kit {
        &self.kit
    }

    fn paint(&self, g: &mut Graphics) {
        let dpi = self.kit.dpi();
        let hover = self.clickable.get() && self.kit.show_hover();
        card(g, self.kit.client(), self.title.borrow().as_deref(), dpi, hover, self.is_tile.get());
        let painter = self.painter.borrow().clone();
        if let Some(painter) = painter {
            painter(self, g);
        }
        if self.clickable.get() && self.kit.show_focus() {
            let sf3 = self.kit.sf(3.0);
            draw::focus_ring(g, self.kit.client().inflate(-sf3, -sf3), self.kit.sf(5.0), dpi);
        }
    }

    fn on_click(&self) {
        if self.clickable.get() {
            self.on_click.fire();
        }
    }

    fn activates_on_keys(&self) -> bool {
        self.clickable.get()
    }

    fn focus_ring_visible(&self) -> bool {
        false
    }
}

/// An info bar control: the painter above plus a clickable action that can hold keyboard focus
/// (Enter runs it) and an optional dismiss button.
pub struct InfoBar {
    kit: Kit,
    action: Cell<RectF>,
    action_hover: Cell<bool>,
    close_hover: Cell<bool>,
    level: Cell<Level>,
    text: RefCell<String>,
    action_text: RefCell<Option<String>>,
    dismissible: Cell<bool>,
    pub on_action: Handler,
    pub on_dismissed: Handler,
}

impl InfoBar {
    pub fn new() -> Rc<InfoBar> {
        let bar = Rc::new(InfoBar {
            kit: Kit::interactive(),
            action: Cell::new(RectF::default()),
            action_hover: Cell::new(false),
            close_hover: Cell::new(false),
            level: Cell::new(Level::Low),
            text: RefCell::new(String::new()),
            action_text: RefCell::new(None),
            dismissible: Cell::new(false),
            on_action: Handler::default(),
            on_dismissed: Handler::default(),
        });
        bar.kit.set_tab_stop(false);
        bar
    }

    pub fn configure(&self, level: Level, text: &str, action: Option<&str>, dismissible: bool) {
        self.level.set(level);
        *self.text.borrow_mut() = text.to_string();
        *self.action_text.borrow_mut() = action.map(String::from);
        self.dismissible.set(dismissible);
        self.kit.set_tab_stop(action.is_some());
        self.kit.invalidate();
    }

    pub fn text(&self) -> String {
        self.text.borrow().clone()
    }
}

impl KitControl for InfoBar {
    fn kit(&self) -> &Kit {
        &self.kit
    }

    fn paint(&self, g: &mut Graphics) {
        let dpi = self.kit.dpi();
        let reserve = if self.dismissible.get() { self.kit.s(36) as f32 } else { 0.0 };
        let has_action = self.action_text.borrow().is_some();
        let focus = self.kit.show_focus() && has_action;
        let action = info_bar(g, self.kit.client(), self.level.get(), &self.text.borrow(), self.action_text.borrow().as_deref(), dpi, self.action_hover.get() || focus, reserve);
        self.action.set(action);
        if self.dismissible.get() {
            let (w, h) = (self.kit.width(), self.kit.height());
            let close = RECT { left: w - self.kit.s(44), top: (h - self.kit.s(28)) / 2, right: w - self.kit.s(44) + self.kit.s(28), bottom: (h - self.kit.s(28)) / 2 + self.kit.s(28) };
            buttons::render(g, close, ButtonVariant::Subtle, "", Some(IconName::Close), false, ButtonLook { hover: self.close_hover.get(), ..Default::default() }, dpi, false, 0, None);
        }
        if focus && !action.is_empty() {
            draw::focus_ring(g, action.inflate(0.0, -self.kit.sf(8.0)), self.kit.sf(4.0), dpi);
        }
    }

    fn on_click(&self) {
        let (sx, sy) = win::cursor_pos();
        let (x, y) = win::screen_to_client(self.kit.hwnd(), sx, sy);
        let inside = self.kit.client().contains(x as f32, y as f32);
        if self.dismissible.get() && x >= self.kit.width() - self.kit.s(44) && inside {
            self.on_dismissed.fire();
            return;
        }
        if self.action_text.borrow().is_some() && (self.action.get().contains(x as f32, y as f32) || !inside) {
            self.on_action.fire();
        }
    }

    fn on_key_down(&self, vk: u32) -> bool {
        if (vk == VK_RETURN as u32 || vk == VK_SPACE as u32) && self.action_text.borrow().is_some() {
            self.on_action.fire();
            return true;
        }
        if vk == VK_ESCAPE as u32 && self.dismissible.get() {
            self.on_dismissed.fire();
            return true;
        }
        false
    }

    fn on_mouse_move(&self, x: i32, y: i32) {
        let action = self.action.get().contains(x as f32, y as f32);
        let close = self.dismissible.get() && x >= self.kit.width() - self.kit.s(44);
        if action != self.action_hover.get() || close != self.close_hover.get() {
            self.action_hover.set(action);
            self.close_hover.set(close);
            self.kit.invalidate();
        }
    }

    fn on_mouse_leave(&self) {
        self.action_hover.set(false);
        self.close_hover.set(false);
        self.kit.invalidate();
    }

    fn cursor(&self, x: i32, y: i32) -> Option<windows_sys::core::PCWSTR> {
        self.action.get().contains(x as f32, y as f32).then_some(IDC_HAND)
    }

    fn focus_ring_visible(&self) -> bool {
        false
    }
}

/// Empty state as a control, for lists and pages: the painter plus an optional primary button.
pub struct EmptyState {
    kit: Kit,
    button: Rc<Button>,
    pub icon: Cell<IconName>,
    pub icon_size: Cell<i32>,
    pub headline: RefCell<String>,
    pub message: RefCell<Option<String>>,
    /// Shows a 48 px progress ring instead of the icon (the Drives page before its first scan).
    pub loading: Cell<bool>,
    has_button: Cell<bool>,
}

impl EmptyState {
    pub fn new() -> Rc<EmptyState> {
        Rc::new(EmptyState {
            kit: Kit::new(),
            button: Button::new("", ButtonVariant::Primary),
            icon: Cell::new(IconName::Check),
            icon_size: Cell::new(48),
            headline: RefCell::new(String::new()),
            message: RefCell::new(None),
            loading: Cell::new(false),
            has_button: Cell::new(false),
        })
    }

    /// Creates the control and its button.
    pub fn create(self: &Rc<Self>, parent: windows_sys::Win32::Foundation::HWND) {
        control::create(self, parent, 0, 0, 0, 0);
        control::create_hidden(&self.button, self.kit.hwnd());
    }

    pub fn button(&self) -> &Rc<Button> {
        &self.button
    }

    pub fn set_button_text(&self, text: Option<&str>) {
        self.has_button.set(text.is_some());
        self.button.kit().set_visible(text.is_some());
        self.button.set_text(text.unwrap_or(""));
        self.on_layout();
    }

    fn message_lines(&self) -> usize {
        let s = self.kit.sc();
        match self.message.borrow().as_deref().filter(|m| !m.is_empty()) {
            Some(message) => draw::wrap(message, &self.kit.font(FontRole::Body), (self.kit.width() as f32 - 32.0 * s).min(520.0 * s) as i32).len(),
            None => 0,
        }
    }

    fn top(&self, lines: usize) -> f32 {
        let s = self.kit.sc();
        let height = self.icon_size.get() as f32 * s + 24.0 * s + lines as f32 * 24.0 * s + if self.has_button.get() { 48.0 * s } else { 0.0 };
        (self.kit.height() as f32 - height) / 2.0
    }
}

impl KitControl for EmptyState {
    fn kit(&self) -> &Kit {
        &self.kit
    }

    fn on_layout(&self) {
        if self.has_button.get() {
            self.button.size_to_content();
            let s = self.kit.sc();
            let lines = self.message_lines();
            let bottom = self.top(lines) + self.icon_size.get() as f32 * s + 18.0 * s + 24.0 * s * (lines as f32 + 1.0) - 12.0 * s;
            let width = self.button.kit().width();
            self.button.kit().set_location((self.kit.width() - width) / 2, (bottom + self.kit.s(16) as f32) as i32);
        }
    }

    fn paint(&self, g: &mut Graphics) {
        let s = self.kit.sc();
        let dpi = self.kit.dpi();
        let lines = self.message_lines();
        let top = self.top(lines);
        let icon_size = self.icon_size.get();
        if self.loading.get() {
            let w = self.kit.width() as f32;
            graphics::ring(g, w / 2.0, top + icon_size as f32 * s / 2.0, icon_size as f32 * s / 2.0, dpi, win::now_ms(), None);
            let y = top + icon_size as f32 * s + 18.0 * s;
            draw::text_centered(g, &self.headline.borrow(), &self.kit.font(FontRole::Subtitle), w / 2.0, y, self.kit.t().text);
            return;
        }
        empty_state(g, self.kit.client(), self.icon.get(), icon_size, &self.headline.borrow(), self.message.borrow().as_deref(), dpi, Some(top));
    }
}

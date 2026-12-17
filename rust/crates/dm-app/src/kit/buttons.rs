//! The kit button and the split button (subplan 02, Buttons).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_RETURN, VK_SPACE};

use super::control::{Kit, KitControl, preview};
use crate::ui::draw;
use crate::ui::gdip::{Color, Graphics, RectF};
use crate::ui::icons::IconName;
use crate::ui::theme::{self, FontRole};
use crate::ui::win;

/// A click handler slot. Handlers are cloned out before they run, so a handler may replace itself
/// or open a dialog without a borrow being held.
#[derive(Default)]
pub struct Handler(RefCell<Option<Rc<dyn Fn()>>>);

impl Handler {
    pub fn set(&self, handler: impl Fn() + 'static) {
        *self.0.borrow_mut() = Some(Rc::new(handler));
    }

    pub fn fire(&self) {
        let handler = self.0.borrow().clone();
        if let Some(handler) = handler {
            handler();
        }
    }

    pub fn is_set(&self) -> bool {
        self.0.borrow().is_some()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ButtonVariant {
    Primary,
    #[default]
    Secondary,
    Subtle,
    Danger,
}

/// How a button looks right now: the state columns of the components sheet.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct ButtonLook {
    pub hover: bool,
    pub pressed: bool,
    pub disabled: bool,
    pub focus: bool,
}

/// The kit button: 32 px (compact 28), radius 4, 12 px padding, optional 16 px icon, label,
/// optional chevron; Primary, Secondary, Subtle and Danger. Without a label it is the 32 x 32 icon
/// button, whose tooltip is mandatory.
pub struct Button {
    kit: Kit,
    variant: Cell<ButtonVariant>,
    icon: Cell<Option<IconName>>,
    icon_color: Cell<Option<Color>>,
    chevron: Cell<bool>,
    compact: Cell<bool>,
    busy: Cell<bool>,
    text: RefCell<String>,
    accessible_name: RefCell<String>,
    /// Why the button is disabled; shown as its tooltip.
    pub disabled_reason: RefCell<Option<String>>,
    pub on_click: Handler,
}

impl Button {
    pub fn new(text: &str, variant: ButtonVariant) -> Rc<Button> {
        Rc::new(Button {
            kit: Kit::interactive(),
            variant: Cell::new(variant),
            icon: Cell::new(None),
            icon_color: Cell::new(None),
            chevron: Cell::new(false),
            compact: Cell::new(false),
            busy: Cell::new(false),
            text: RefCell::new(text.to_string()),
            accessible_name: RefCell::new(text.to_string()),
            disabled_reason: RefCell::new(None),
            on_click: Handler::default(),
        })
    }

    /// An icon-only button with its tooltip.
    pub fn icon_button(icon: IconName, tooltip: &str, variant: ButtonVariant) -> Rc<Button> {
        let button = Button::new("", variant);
        button.icon.set(Some(icon));
        *button.accessible_name.borrow_mut() = tooltip.to_string();
        button
    }

    fn relayout(&self) {
        self.kit.invalidate();
        self.kit.request_parent_layout();
    }

    pub fn set_text(&self, text: &str) {
        if *self.text.borrow() == text {
            return;
        }
        *self.text.borrow_mut() = text.to_string();
        *self.accessible_name.borrow_mut() = text.to_string();
        self.kit.notify_access(false);
        self.relayout();
    }

    pub fn set_accessible_name(&self, name: &str) {
        *self.accessible_name.borrow_mut() = name.to_string();
        self.kit.notify_access(false);
    }

    pub fn set_icon(&self, icon: Option<IconName>) {
        self.icon.set(icon);
        self.relayout();
    }

    pub fn set_chevron(&self, chevron: bool) {
        self.chevron.set(chevron);
        self.relayout();
    }

    pub fn set_compact(&self, compact: bool) {
        self.compact.set(compact);
        self.relayout();
    }

    pub fn busy(&self) -> bool {
        self.busy.get()
    }

    /// Busy: disabled look, with a 16 px progress ring in place of the icon.
    pub fn set_busy(&self, busy: bool) {
        if self.busy.replace(busy) == busy {
            return;
        }
        let key = self as *const Button as usize;
        if busy {
            let hwnd = self.kit.hwnd() as usize;
            win::animate(key, move |_| win::invalidate(hwnd as _));
        } else {
            win::stop_animation(key);
        }
        self.relayout();
    }

    pub fn button_height(&self) -> i32 {
        self.kit.s(if self.compact.get() { 28 } else { 32 })
    }

    /// The width the anatomy asks for: content plus 12 px on each side, minimum 64 (32 without a label).
    pub fn preferred_width(&self) -> i32 {
        measure_width(&self.text.borrow(), self.icon.get().is_some() || self.busy.get(), self.chevron.get(), self.variant.get(), self.compact.get(), self.kit.dpi())
    }

    pub fn size_to_content(&self) {
        self.kit.set_size(self.preferred_width(), self.button_height());
    }
}

pub fn label_role(variant: ButtonVariant) -> FontRole {
    if matches!(variant, ButtonVariant::Primary | ButtonVariant::Danger) { FontRole::BodyStrong } else { FontRole::Body }
}

pub fn measure_width(text: &str, has_icon: bool, chevron: bool, variant: ButtonVariant, compact: bool, dpi: u32) -> i32 {
    if text.is_empty() {
        return theme::s(dpi, if compact { 28 } else { 32 });
    }
    let s = dpi as f32 / 96.0;
    let font = theme::font(label_role(variant), dpi);
    let content = draw::text_width(text, &font) as f32 + if has_icon { 24.0 * s } else { 0.0 } + if chevron { 20.0 * s } else { 0.0 };
    ((content + 24.0 * s).round_ties_even() as i32).max(theme::s(dpi, 64))
}

/// Paints a button in a state; used by the control and by the render harness.
#[allow(clippy::too_many_arguments)]
pub fn render(g: &mut Graphics, r: RECT, variant: ButtonVariant, text: &str, icon: Option<IconName>, chevron: bool, look: ButtonLook, dpi: u32, busy: bool, now: u64, icon_color: Option<Color>) {
    let t = theme::tokens();
    let s = dpi as f32 / 96.0;
    let radius = 4.0 * s;
    let bx = RectF::new(r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32);
    let content;
    if matches!(variant, ButtonVariant::Primary | ButtonVariant::Danger) {
        let danger = variant == ButtonVariant::Danger;
        let fill = if look.disabled {
            t.hover
        } else if look.pressed {
            if danger { t.danger_pressed } else { t.accent_pressed }
        } else if look.hover {
            if danger { t.danger_hover } else { t.accent_hover }
        } else if danger {
            t.danger_fill
        } else {
            t.accent
        };
        let on = if danger { t.on_danger } else { t.on_accent };
        draw::fill_rounded(g, bx, radius, fill);
        if !look.disabled && (look.hover || look.pressed) {
            draw::stroke_rounded(g, bx, radius, on, s);
        }
        if t.is_high_contrast && !look.disabled {
            draw::stroke_rounded(g, bx, radius, if look.hover { t.accent } else { t.text }, if look.hover { 2.0 * s } else { s });
        }
        content = if look.disabled { t.text_disabled } else { on };
    } else {
        let subtle = variant == ButtonVariant::Subtle;
        let fill = if look.disabled {
            if subtle { None } else { Some(t.bg) }
        } else if look.pressed {
            Some(t.pressed)
        } else if look.hover {
            Some(t.hover)
        } else if subtle {
            None
        } else {
            Some(t.surface)
        };
        let mut border = if look.disabled {
            if subtle { None } else { Some(t.stroke) }
        } else if look.pressed {
            Some(t.accent)
        } else if look.hover {
            Some(t.stroke_strong)
        } else if subtle {
            None
        } else {
            Some(t.stroke)
        };
        if t.is_high_contrast && look.hover && !look.disabled {
            border = Some(t.accent);
        }
        if let Some(fill) = fill {
            draw::fill_rounded(g, bx, radius, fill);
        }
        if let Some(border) = border {
            draw::stroke_rounded(g, bx, radius, border, if t.is_high_contrast && look.hover { 2.0 * s } else { s });
        }
        content = if look.disabled { t.text_disabled } else { t.text };
    }

    let dy = if look.pressed && !look.disabled { s.round_ties_even() as i32 } else { 0 } as f32;
    let font = theme::font(label_role(variant), dpi);
    let has_icon = icon.is_some() || busy;
    let text_width = if text.is_empty() { 0.0 } else { draw::text_width(text, &font) as f32 };
    let content_width = if has_icon { 16.0 * s } else { 0.0 }
        + if has_icon && !text.is_empty() { 8.0 * s } else { 0.0 }
        + text_width
        + if chevron { (if !text.is_empty() { 4.0 * s } else { 0.0 }) + 16.0 * s } else { 0.0 };
    let mut x = bx.x + (bx.w - content_width) / 2.0;
    let center_y = bx.y + bx.h / 2.0 + dy;
    if busy {
        let phase = (now % 1000) as f32 / 1000.0 * 360.0;
        draw::progress_ring(g, x + 8.0 * s, center_y, 7.0 * s, 2.0 * s, phase - 60.0, t.accent);
        x += 16.0 * s + if !text.is_empty() { 8.0 * s } else { 0.0 };
    } else if let Some(shown) = icon {
        let color = match icon_color {
            Some(custom) if !look.disabled => custom,
            _ => content,
        };
        draw::icon(g, shown, x, bx.y + (bx.h - 16.0 * s) / 2.0 + dy, 16, dpi, color);
        x += 16.0 * s + if !text.is_empty() { 8.0 * s } else { 0.0 };
    }
    if !text.is_empty() {
        draw::text(g, text, &font, x, center_y, content);
        x += text_width + 4.0 * s;
    }
    if chevron {
        draw::icon(g, IconName::ChevronDown, x, bx.y + (bx.h - 16.0 * s) / 2.0 + dy, 16, dpi, content);
    }
    if look.focus {
        draw::focus_ring(g, bx, radius, dpi);
    }
}

pub fn client_rect(kit: &Kit) -> RECT {
    let (w, h) = win::client_size(kit.hwnd());
    RECT { left: 0, top: 0, right: w, bottom: h }
}

impl KitControl for Button {
    fn accessible_role(&self) -> Option<u32> {
        Some(crate::ui::access::role::PUSH_BUTTON)
    }

    fn accessible_name(&self) -> String {
        self.accessible_name.borrow().clone()
    }

    fn kit(&self) -> &Kit {
        &self.kit
    }

    fn paint(&self, g: &mut Graphics) {
        let busy = self.busy.get();
        let look = ButtonLook { hover: self.kit.show_hover(), pressed: self.kit.show_pressed(), disabled: self.kit.show_disabled() || busy, focus: false };
        let icon = if busy { None } else { self.icon.get() };
        render(g, client_rect(&self.kit), self.variant.get(), &self.text.borrow(), icon, self.chevron.get(), look, self.kit.dpi(), busy, win::now_ms(), self.icon_color.get());
    }

    fn on_click(&self) {
        self.on_click.fire();
    }

    fn hover_text(&self) -> Option<String> {
        if !self.kit.enabled()
            && let Some(reason) = self.disabled_reason.borrow().clone()
        {
            return Some(reason);
        }
        let tooltip = self.kit.tooltip.borrow().clone();
        if self.text.borrow().is_empty() && tooltip.is_none() {
            return Some(self.accessible_name.borrow().clone());
        }
        tooltip
    }

    fn on_destroy(&self) {
        win::stop_animation(self as *const Button as usize);
    }
}

/// The split button: primary colours; the left part runs the action, the right 29 px part opens a
/// menu. A 1 px divider in OnAccent at 35 % opacity, inset 6 px top and bottom. Each part has its
/// own hover.
pub struct SplitButton {
    kit: Kit,
    hover_part: Cell<i32>,
    pressed_part: Cell<i32>,
    icon: Cell<Option<IconName>>,
    text: RefCell<String>,
    pub disabled_reason: RefCell<Option<String>>,
    pub on_click: Handler,
    /// The right part was clicked, or Down was pressed.
    pub on_menu: Handler,
}

impl SplitButton {
    pub fn new(text: &str) -> Rc<SplitButton> {
        Rc::new(SplitButton {
            kit: Kit::interactive(),
            hover_part: Cell::new(-1),
            pressed_part: Cell::new(-1),
            icon: Cell::new(Some(IconName::Play)),
            text: RefCell::new(text.to_string()),
            disabled_reason: RefCell::new(None),
            on_click: Handler::default(),
            on_menu: Handler::default(),
        })
    }

    pub fn set_text(&self, text: &str) {
        *self.text.borrow_mut() = text.to_string();
        self.kit.notify_access(false);
        self.kit.invalidate();
        self.kit.request_parent_layout();
    }

    pub fn text(&self) -> String {
        self.text.borrow().clone()
    }

    pub fn preferred_width(&self) -> i32 {
        measure_left(&self.text.borrow(), self.kit.dpi()) + self.kit.s(29)
    }

    /// Screen rectangle of the whole button, for placing its menu below it.
    pub fn screen_bounds(&self) -> RECT {
        let hwnd = self.kit.hwnd();
        let (w, h) = win::client_size(hwnd);
        let (x, y) = win::client_to_screen(hwnd, 0, 0);
        RECT { left: x, top: y, right: x + w, bottom: y + h }
    }

    fn part_at(&self, x: i32) -> i32 {
        if x >= self.kit.width() - self.kit.s(29) { 1 } else { 0 }
    }
}

pub fn measure_left(text: &str, dpi: u32) -> i32 {
    let s = dpi as f32 / 96.0;
    (12.0 * s + 16.0 * s + 8.0 * s + draw::text_width(text, &theme::font(FontRole::BodyStrong, dpi)) as f32 + 12.0 * s).round_ties_even() as i32
}

/// Paints the split button. Part 0 is the action, 1 the menu, 2 both (harness).
#[allow(clippy::too_many_arguments)]
pub fn render_split(g: &mut Graphics, r: RECT, text: &str, icon: Option<IconName>, hover_part: i32, pressed_part: i32, disabled: bool, focus: bool, dpi: u32) {
    let t = theme::tokens();
    let s = dpi as f32 / 96.0;
    let radius = 4.0 * s;
    let bx = RectF::new(r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32);
    let split = r.right as f32 - 29.0 * s;
    let fill = |part: i32| {
        if disabled {
            t.hover
        } else if pressed_part == part || pressed_part == 2 {
            t.accent_pressed
        } else if hover_part == part || hover_part == 2 {
            t.accent_hover
        } else {
            t.accent
        }
    };
    draw::fill_rounded(g, bx, radius, fill(0));
    if fill(1) != fill(0) {
        let previous = g.clip();
        g.set_clip(RectF::new(split, bx.y, bx.right() - split, bx.h));
        draw::fill_rounded(g, bx, radius, fill(1));
        match previous {
            Some(clip) => g.set_clip(clip),
            None => g.reset_clip(),
        }
    }
    let content = if disabled { t.text_disabled } else { t.on_accent };
    let dy0 = if matches!(pressed_part, 0 | 2) && !disabled { s.round_ties_even() } else { 0.0 };
    let dy1 = if matches!(pressed_part, 1 | 2) && !disabled { s.round_ties_even() } else { 0.0 };
    let x = bx.x + 12.0 * s;
    if let Some(shown) = icon {
        draw::icon(g, shown, x, bx.y + (bx.h - 16.0 * s) / 2.0 + dy0, 16, dpi, content);
    }
    draw::text(g, text, &theme::font(FontRole::BodyStrong, dpi), x + 24.0 * s, bx.y + bx.h / 2.0 + dy0, content);
    let divider = split.floor() + 0.5;
    draw::line(g, content.with_alpha(89), s, divider, bx.y + 6.0 * s, divider, bx.bottom() - 6.0 * s);
    draw::icon(g, IconName::ChevronDown, (split + 6.5 * s).round_ties_even(), bx.y + (bx.h - 16.0 * s) / 2.0 + dy1, 16, dpi, content);
    if focus {
        draw::focus_ring(g, bx, radius, dpi);
    }
}

impl KitControl for SplitButton {
    fn accessible_role(&self) -> Option<u32> {
        Some(crate::ui::access::role::SPLIT_BUTTON)
    }

    fn accessible_name(&self) -> String {
        self.text.borrow().clone()
    }

    fn kit(&self) -> &Kit {
        &self.kit
    }

    fn paint(&self, g: &mut Graphics) {
        let p = self.kit.preview();
        let forced_hover = p & preview::HOVER != 0;
        let forced_pressed = p & preview::PRESSED != 0;
        let disabled = self.kit.show_disabled();
        let hover = if forced_hover || forced_pressed {
            2
        } else if disabled {
            -1
        } else {
            self.hover_part.get()
        };
        let pressed = if forced_pressed {
            2
        } else if self.pressed_part.get() == self.hover_part.get() {
            self.pressed_part.get()
        } else {
            -1
        };
        render_split(g, client_rect(&self.kit), &self.text.borrow(), self.icon.get(), hover, pressed, disabled, false, self.kit.dpi());
    }

    fn on_mouse_move(&self, x: i32, y: i32) {
        let (w, h) = win::client_size(self.kit.hwnd());
        let part = if x < 0 || y < 0 || x >= w || y >= h { -1 } else { self.part_at(x) };
        if part != self.hover_part.get() {
            self.hover_part.set(part);
            self.kit.invalidate();
        }
    }

    fn on_mouse_leave(&self) {
        self.hover_part.set(-1);
        self.pressed_part.set(-1);
        self.kit.invalidate();
    }

    fn on_mouse_down(&self, x: i32, _y: i32) {
        if self.kit.enabled() {
            self.pressed_part.set(self.part_at(x));
            self.kit.invalidate();
        }
    }

    fn on_mouse_up(&self, x: i32, y: i32) {
        let pressed = self.pressed_part.replace(-1);
        let (w, h) = win::client_size(self.kit.hwnd());
        if self.kit.enabled() && x >= 0 && y >= 0 && x < w && y < h {
            let right = self.part_at(x) == 1;
            if pressed == 1 && right {
                self.on_menu.fire();
            } else if pressed == 0 && !right {
                self.on_click.fire();
            }
        }
        self.kit.invalidate();
    }

    /// Clicks come from `on_mouse_up` (the C# control turned the standard click off).
    fn on_click(&self) {}

    fn on_key_down(&self, vk: u32) -> bool {
        if vk == VK_DOWN as u32 && self.kit.enabled() {
            self.on_menu.fire();
            return true;
        }
        // Space and Enter run the action, as the C# control's Click did.
        if (vk == VK_SPACE as u32 || vk == VK_RETURN as u32) && self.kit.enabled() {
            self.on_click.fire();
            return true;
        }
        false
    }

    fn hover_text(&self) -> Option<String> {
        if !self.kit.enabled()
            && let Some(reason) = self.disabled_reason.borrow().clone()
        {
            return Some(reason);
        }
        self.kit.tooltip.borrow().clone()
    }
}

/// An inline link: Caption in Accent, underlined on hover and focus; Enter or a click follows it.
pub struct Link {
    kit: Kit,
    text: RefCell<String>,
    pub role: Cell<FontRole>,
    pub on_click: Handler,
}

impl Link {
    pub fn new() -> Rc<Link> {
        let link = Rc::new(Link { kit: Kit::interactive(), text: RefCell::new(String::new()), role: Cell::new(FontRole::Caption), on_click: Handler::default() });
        link.kit.set_backdrop(crate::kit::control::surface);
        link
    }

    pub fn text(&self) -> String {
        self.text.borrow().clone()
    }

    pub fn set_text(&self, text: &str) {
        *self.text.borrow_mut() = text.to_string();
        self.kit.notify_access(false);
        self.kit.invalidate();
    }
}

impl KitControl for Link {
    fn accessible_role(&self) -> Option<u32> {
        Some(crate::ui::access::role::LINK)
    }

    fn accessible_name(&self) -> String {
        self.text.borrow().clone()
    }

    fn kit(&self) -> &Kit {
        &self.kit
    }

    fn paint(&self, g: &mut Graphics) {
        let k = &self.kit;
        let t = k.t();
        let role = self.role.get();
        let font = k.font(role);
        let color = if k.show_hover() { t.accent_hover } else { t.accent };
        let text = self.text.borrow();
        let (width, height) = (k.width(), k.height());
        draw::text_max(g, &text, &font, 0.0, height as f32 / 2.0, color, width);
        if k.show_hover() || k.show_focus() {
            let y = (height as f32 / 2.0 + k.sf(if role == FontRole::Caption { 7.0 } else { 9.0 })).floor() + k.sf(0.5);
            draw::line(g, color, k.sc(), 0.0, y, (width as f32).min(draw::text_width(&text, &font) as f32), y);
        }
    }

    fn on_click(&self) {
        self.on_click.fire();
    }

    fn cursor(&self, _x: i32, _y: i32) -> Option<windows_sys::core::PCWSTR> {
        Some(windows_sys::Win32::UI::WindowsAndMessaging::IDC_HAND)
    }

    fn focus_ring_visible(&self) -> bool {
        false
    }
}

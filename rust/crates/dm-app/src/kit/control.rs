//! The base of every custom-painted control (the C# KitControl and InteractiveKitControl): optimised
//! double buffering, all painting in one pass, a backdrop the parent sets to the token behind it,
//! DPI helpers and the harness hook; for interactive controls hover, pressed, keyboard-focus and
//! disabled states, Space and Enter clicking, and focus rings drawn by the parent (a child cannot
//! paint outside its own bounds).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, TME_HOVER, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_APPS, VK_END, VK_F10, VK_HOME, VK_NEXT, VK_PRIOR, VK_RETURN, VK_SHIFT, VK_SPACE,
};
use windows_sys::Win32::UI::Controls::{WM_MOUSEHOVER, WM_MOUSELEAVE};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::ui::draw;
use crate::ui::gdip::{Canvas, Color, Graphics, RectF};
use crate::ui::text::Font;
use crate::ui::theme::{self, FontRole, Tokens};
use crate::ui::win::{self, Wnd};

/// States the render harness can force on a control, so every state can be drawn at once.
pub mod preview {
    pub const NONE: u8 = 0;
    pub const HOVER: u8 = 1;
    pub const PRESSED: u8 = 2;
    pub const FOCUS: u8 = 4;
    pub const DISABLED: u8 = 8;
    pub const SELECTED: u8 = 16;
}

pub type Backdrop = fn(&Tokens) -> Color;

pub fn bg(t: &Tokens) -> Color {
    t.bg
}

pub fn surface(t: &Tokens) -> Color {
    t.surface
}

pub fn raised(t: &Tokens) -> Color {
    t.raised
}

/// The shared state of every kit control.
pub struct Kit {
    hwnd: Cell<HWND>,
    backdrop: Cell<Backdrop>,
    preview: Cell<u8>,
    /// Text shown by the shared kit tooltip when the pointer rests on the control.
    pub tooltip: RefCell<Option<String>>,
    /// The name screen readers announce (C#'s AccessibleName).
    name: RefCell<String>,
    interactive: bool,
    tab_stop: Cell<bool>,
    focus_on_click: Cell<bool>,
    hovered: Cell<bool>,
    pressed: Cell<bool>,
    tracking: Cell<bool>,
    mouse_down: Cell<bool>,
    last_click: Cell<(u32, i32, i32)>,
    /// Where the click that is being handled happened.
    click_point: Cell<(i32, i32)>,
    /// A screen reader or another client asked about the window, so its name and role are attached.
    annotated: Cell<bool>,
    /// The disabled child under the pointer, whose tooltip this window shows.
    disabled_child: Cell<HWND>,
}

impl Kit {
    fn build(interactive: bool) -> Kit {
        Kit {
            hwnd: Cell::new(std::ptr::null_mut()),
            backdrop: Cell::new(bg),
            preview: Cell::new(preview::NONE),
            tooltip: RefCell::new(None),
            name: RefCell::new(String::new()),
            interactive,
            tab_stop: Cell::new(interactive),
            focus_on_click: Cell::new(interactive),
            hovered: Cell::new(false),
            pressed: Cell::new(false),
            tracking: Cell::new(false),
            mouse_down: Cell::new(false),
            last_click: Cell::new((0, 0, 0)),
            click_point: Cell::new((0, 0)),
            annotated: Cell::new(false),
            disabled_child: Cell::new(std::ptr::null_mut()),
        }
    }

    /// A painted control without input states (KitControl).
    pub fn new() -> Kit {
        Self::build(false)
    }

    /// A focusable, clickable control (InteractiveKitControl).
    pub fn interactive() -> Kit {
        Self::build(true)
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd.get()
    }

    pub fn is_created(&self) -> bool {
        !self.hwnd.get().is_null()
    }

    pub fn set_backdrop(&self, backdrop: Backdrop) {
        self.backdrop.set(backdrop);
        self.invalidate();
    }

    pub fn preview(&self) -> u8 {
        self.preview.get()
    }

    pub fn set_tab_stop(&self, value: bool) {
        self.tab_stop.set(value);
        self.focus_on_click.set(value);
    }

    /// Focus on a click even without being a tab stop (WinForms' Selectable style).
    pub fn set_focus_on_click(&self, value: bool) {
        self.focus_on_click.set(value);
    }

    pub fn set_accessible_name(&self, name: &str) {
        if *self.name.borrow() != name {
            *self.name.borrow_mut() = name.to_string();
            self.notify_access(false);
        }
    }

    pub fn accessible_name(&self) -> String {
        self.name.borrow().clone()
    }

    /// The control's name or state changed: annotate it again and tell screen readers.
    pub fn notify_access(&self, state: bool) {
        let hwnd = self.hwnd.get();
        if !hwnd.is_null() {
            unsafe { SendMessageW(hwnd, WM_APP_ACCESS, state as usize, 0) };
        }
    }

    pub fn set_tooltip(&self, text: Option<&str>) {
        *self.tooltip.borrow_mut() = text.map(String::from);
    }

    pub fn t(&self) -> Rc<Tokens> {
        theme::tokens()
    }

    pub fn dpi(&self) -> u32 {
        win::dpi(self.hwnd.get())
    }

    pub fn sc(&self) -> f32 {
        self.dpi() as f32 / 96.0
    }

    /// Scales a logical pixel measure to device pixels for the control's DPI.
    pub fn s(&self, value: i32) -> i32 {
        theme::s(self.dpi(), value)
    }

    pub fn sf(&self, value: f32) -> f32 {
        value * self.sc()
    }

    pub fn font(&self, role: FontRole) -> Rc<Font> {
        theme::font(role, self.dpi())
    }

    pub fn invalidate(&self) {
        win::invalidate(self.hwnd.get());
    }

    pub fn width(&self) -> i32 {
        win::client_size(self.hwnd.get()).0
    }

    pub fn height(&self) -> i32 {
        win::client_size(self.hwnd.get()).1
    }

    pub fn client(&self) -> RectF {
        let (w, h) = win::client_size(self.hwnd.get());
        RectF::new(0.0, 0.0, w as f32, h as f32)
    }

    pub fn bounds(&self) -> RECT {
        win::bounds(self.hwnd.get())
    }

    pub fn set_bounds(&self, x: i32, y: i32, width: i32, height: i32) {
        win::set_bounds(self.hwnd.get(), x, y, width, height);
    }

    pub fn left(&self) -> i32 {
        self.bounds().left
    }

    pub fn set_location(&self, x: i32, y: i32) {
        win::set_location(self.hwnd.get(), x, y);
    }

    pub fn set_size(&self, width: i32, height: i32) {
        win::set_size(self.hwnd.get(), width, height);
    }

    pub fn set_visible(&self, visible: bool) {
        win::set_visible(self.hwnd.get(), visible);
    }

    /// The control's own visible flag (Control.Visible as set).
    pub fn visible(&self) -> bool {
        win::is_visible_self(self.hwnd.get())
    }

    pub fn set_enabled(&self, enabled: bool) {
        win::set_enabled(self.hwnd.get(), enabled);
    }

    pub fn enabled(&self) -> bool {
        win::is_enabled(self.hwnd.get())
    }

    pub fn focus(&self) {
        win::focus(self.hwnd.get());
    }

    pub fn focused(&self) -> bool {
        win::has_focus(self.hwnd.get())
    }

    pub fn show_hover(&self) -> bool {
        let p = self.preview.get();
        p & preview::HOVER != 0 || (self.hovered.get() && self.enabled() && p & preview::DISABLED == 0)
    }

    pub fn show_pressed(&self) -> bool {
        self.preview.get() & preview::PRESSED != 0 || (self.pressed.get() && self.hovered.get() && self.enabled())
    }

    pub fn show_focus(&self) -> bool {
        self.preview.get() & preview::FOCUS != 0 || (self.focused() && keyboard_cues() && self.enabled())
    }

    pub fn show_disabled(&self) -> bool {
        self.preview.get() & preview::DISABLED != 0 || !self.enabled()
    }

    /// Where the mouse click that raised `on_click` happened. The pointer itself may have moved on.
    pub fn click_point(&self) -> (i32, i32) {
        self.click_point.get()
    }

    /// Invalidates the control and the parent's area around it, where its focus ring is drawn.
    pub fn invalidate_ring(&self) {
        self.invalidate();
        let hwnd = self.hwnd.get();
        let parent = win::parent(hwnd);
        if !parent.is_null() {
            let b = win::bounds(hwnd);
            let margin = self.s(4);
            win::invalidate_rect(parent, RECT { left: b.left - margin, top: b.top - margin, right: b.right + margin, bottom: b.bottom + margin });
        }
    }

    /// Re-arms the hover notification, so the tooltip can show again (ResetMouseEventArgs).
    pub fn reset_hover(&self) {
        let mut track = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE | TME_HOVER, hwndTrack: self.hwnd.get(), dwHoverTime: windows_sys::Win32::UI::Controls::HOVER_DEFAULT };
        unsafe { TrackMouseEvent(&mut track) };
        self.tracking.set(true);
    }

    /// Asks the parent to lay out again (a size that follows content changed).
    pub fn request_parent_layout(&self) {
        let parent = win::parent(self.hwnd.get());
        if !parent.is_null() {
            unsafe { SendMessageW(parent, WM_APP_LAYOUT, 0, 0) };
        }
    }
}

impl Default for Kit {
    fn default() -> Self {
        Self::new()
    }
}

/// Sent to a parent when a child's size should change (C#'s Parent.PerformLayout()).
pub const WM_APP_LAYOUT: u32 = WM_APP + 2;

/// Sent to a control whose accessible name or state changed (wParam: the state changed).
pub const WM_APP_ACCESS: u32 = WM_APP + 4;

/// A kit control: paints itself and reacts to input. Every method has a do-nothing default.
pub trait KitControl: 'static {
    fn kit(&self) -> &Kit;

    /// Paints the control. The backdrop is already filled and shape settings are applied.
    fn paint(&self, _g: &mut Graphics) {}

    fn on_mouse_move(&self, _x: i32, _y: i32) {}
    fn on_mouse_down(&self, _x: i32, _y: i32) {}
    fn on_mouse_up(&self, _x: i32, _y: i32) {}
    fn on_mouse_leave(&self) {}
    fn on_double_click(&self, _x: i32, _y: i32) {}
    fn on_right_click(&self, _x: i32, _y: i32) {}
    /// Wheel notches times 120; true when handled (otherwise the parent gets it).
    fn on_mouse_wheel(&self, _delta: i32) -> bool {
        false
    }
    fn on_click(&self) {}
    /// A key went down while focused; true when handled.
    fn on_key_down(&self, _vk: u32) -> bool {
        false
    }
    fn on_char(&self, _ch: u32) -> bool {
        false
    }
    fn on_focus_changed(&self, _focused: bool) {}
    /// The size changed (or the DPI): lay out children.
    fn on_layout(&self) {}
    /// A child asked for layout (its preferred size changed).
    fn on_child_layout(&self) {
        self.on_layout();
    }
    /// The tooltip to show after the pointer rests; defaults to the control's tooltip text.
    fn hover_text(&self) -> Option<String> {
        self.kit().tooltip.borrow().clone()
    }
    /// The keyboard moved the focus to a window inside this one (see [`Wnd::reveal`]).
    fn on_reveal(&self, _inner: HWND) {}
    /// A scrolling key that nothing inside used (see [`Wnd::scroll_key`]).
    fn on_scroll_key(&self, _vk: u32) -> bool {
        false
    }
    /// Whether Space and Enter click the control (composite controls handle keys themselves).
    fn activates_on_keys(&self) -> bool {
        true
    }
    fn focus_ring_rect(&self) -> RectF {
        self.kit().client()
    }
    fn focus_ring_radius(&self) -> f32 {
        self.kit().sf(4.0)
    }
    fn focus_ring_visible(&self) -> bool {
        self.kit().interactive && self.kit().show_focus()
    }
    /// The cursor at a point, or `None` for the arrow.
    fn cursor(&self, _x: i32, _y: i32) -> Option<windows_sys::core::PCWSTR> {
        None
    }
    /// The MSAA role screen readers see, or `None` for a plain container.
    fn accessible_role(&self) -> Option<u32> {
        None
    }
    fn accessible_name(&self) -> String {
        self.kit().accessible_name()
    }
    /// The current choice of a drop-down or segmented control.
    fn accessible_value(&self) -> Option<String> {
        None
    }
    /// For checkable controls (switches, chips): whether it is on.
    fn accessible_checked(&self) -> Option<bool> {
        None
    }
    /// Any other message.
    fn message(&self, _hwnd: HWND, _msg: u32, _wparam: WPARAM, _lparam: LPARAM) -> Option<LRESULT> {
        None
    }
    fn on_destroy(&self) {}
}

/// Creates the control's window as a child of `parent` at the given bounds.
pub fn create<T: KitControl>(control: &Rc<T>, parent: HWND, x: i32, y: i32, width: i32, height: i32) -> HWND {
    let handler: Rc<dyn Wnd> = control.clone();
    let hwnd = win::create_child(parent, handler, x, y, width, height);
    control.kit().hwnd.set(hwnd);
    hwnd
}

/// Creates the control hidden (Visible = false until shown).
pub fn create_hidden<T: KitControl>(control: &Rc<T>, parent: HWND) -> HWND {
    let handler: Rc<dyn Wnd> = control.clone();
    let hwnd = win::create(win::KIT_CLASS, 0, WS_CHILD | WS_CLIPCHILDREN | WS_CLIPSIBLINGS, parent, 0, 0, 0, 0, "", handler);
    control.kit().hwnd.set(hwnd);
    hwnd
}

/// Gives the control's window its accessible role, name and state. Not before somebody asks: attaching
/// them takes longer than everything else about creating a control.
fn annotate<T: KitControl + ?Sized>(control: &T) {
    if let Some(role) = control.accessible_role() {
        let kit = control.kit();
        crate::ui::access::annotate(kit.hwnd(), role, &control.accessible_name(), control.accessible_value().as_deref(), control.accessible_checked(), kit.focused(), kit.enabled());
    }
}

/// Paints a control's content as WM_PAINT does, into `g` (also for snapshots and the harness).
pub fn render_control<T: KitControl + ?Sized>(control: &T, g: &mut Graphics, width: i32, height: i32) {
    let kit = control.kit();
    g.set_smoothing(false);
    g.set_pixel_offset_half(false);
    g.fill_rect(RectF::new(0.0, 0.0, width as f32, height as f32), (kit.backdrop.get())(&theme::tokens()));
    g.prepare_shapes();
    control.paint(g);
    paint_child_focus_rings(kit.hwnd.get(), g, kit.dpi());
}

/// Focus rings sit 1 px outside a control, so the parent draws them.
pub fn paint_child_focus_rings(hwnd: HWND, g: &mut Graphics, dpi: u32) {
    for child in win::children(hwnd) {
        if !win::is_visible_self(child) {
            continue;
        }
        if let Some(handler) = win::handler(child)
            && let Some((rect, radius)) = handler.focus_ring()
        {
            let b = win::bounds(child);
            g.prepare_shapes();
            draw::focus_ring(g, rect.offset(b.left as f32, b.top as f32), radius, dpi);
        }
    }
}

// --- the paint buffer ------------------------------------------------------------------------------------

struct Buffer {
    canvas: Canvas,
    bitmap: HBITMAP,
}

thread_local! {
    static BUFFER: RefCell<Option<Buffer>> = const { RefCell::new(None) };
}

impl Buffer {
    fn new(width: i32, height: i32) -> Buffer {
        unsafe {
            let screen = GetDC(std::ptr::null_mut());
            let dc = CreateCompatibleDC(screen);
            let mut info: BITMAPINFO = std::mem::zeroed();
            info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            info.bmiHeader.biWidth = width;
            info.bmiHeader.biHeight = -height;
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            info.bmiHeader.biCompression = BI_RGB;
            let mut bits = std::ptr::null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
            SelectObject(dc, bitmap);
            ReleaseDC(std::ptr::null_mut(), screen);
            Buffer { canvas: Canvas { dc, bits: bits.cast(), width, height }, bitmap }
        }
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        unsafe {
            DeleteDC(self.canvas.dc);
            DeleteObject(self.bitmap);
        }
    }
}

/// Frees what painting keeps for the next time: the buffer, which is as large as the largest control
/// ever painted (33 MB after a maximized 4K window), and the cached shapes, shadows and fonts.
pub fn release_paint_memory() {
    BUFFER.set(None);
    draw::release();
    theme::release_fonts();
}

/// Runs `paint` on a canvas of at least `width` x `height` (one buffer, grown as needed).
pub fn with_buffer(width: i32, height: i32, paint: impl FnOnce(Canvas)) {
    // Taken out while it is in use: should painting ever set off another window's, that gets one of its own.
    let buffer = match BUFFER.take() {
        Some(kept) if kept.canvas.width >= width && kept.canvas.height >= height => kept,
        kept => {
            let (old_w, old_h) = kept.as_ref().map_or((1, 1), |b| (b.canvas.width, b.canvas.height));
            drop(kept);
            Buffer::new(width.max(old_w), height.max(old_h))
        }
    };
    unsafe { SelectClipRgn(buffer.canvas.dc, std::ptr::null_mut()) };
    paint(buffer.canvas);
    BUFFER.set(Some(buffer));
}

fn paint_window<T: KitControl>(control: &T, hwnd: HWND) {
    unsafe {
        let mut ps: PAINTSTRUCT = std::mem::zeroed();
        let hdc = BeginPaint(hwnd, &mut ps);
        let (width, height) = win::client_size(hwnd);
        // Only the part that changed is drawn and copied. While a scan runs, a ring and a progress line
        // move sixty times a second in windows as large as the whole app.
        let RECT { left, top, right, bottom } = ps.rcPaint;
        if width > 0 && height > 0 && right > left && bottom > top {
            with_buffer(width, height, |canvas| {
                {
                    let mut g = Graphics::on_canvas(canvas);
                    g.set_clip(RectF::new(left as f32, top as f32, (right - left) as f32, (bottom - top) as f32));
                    render_control(control, &mut g, width, height);
                }
                BitBlt(hdc, left, top, right - left, bottom - top, canvas.dc, left, top, SRCCOPY);
            });
        }
        EndPaint(hwnd, &ps);
    }
}

impl<T: KitControl> Wnd for T {
    fn message(&self, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        if let Some(result) = KitControl::message(self, hwnd, msg, wparam, lparam) {
            return Some(result);
        }
        let kit = self.kit();
        match msg {
            WM_ERASEBKGND => Some(1),
            WM_PAINT => {
                paint_window(self, hwnd);
                Some(0)
            }
            WM_SIZE => {
                self.on_layout();
                kit.invalidate();
                Some(0)
            }
            WM_DPICHANGED_AFTERPARENT => {
                self.on_layout();
                kit.invalidate();
                Some(0)
            }
            WM_APP_LAYOUT => {
                self.on_child_layout();
                Some(0)
            }
            WM_APP_ACCESS => {
                if kit.annotated.get() {
                    annotate(self);
                }
                crate::ui::access::changed(hwnd, wparam != 0);
                Some(0)
            }
            WM_GETOBJECT if self.accessible_role().is_some() => {
                if !kit.annotated.replace(true) {
                    annotate(self);
                }
                crate::ui::access::get_object(hwnd, wparam, lparam as i32)
            }
            WM_MOUSEMOVE => {
                let (x, y) = win::point_of(lparam);
                if !kit.tracking.get() {
                    let mut track = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE | TME_HOVER, hwndTrack: hwnd, dwHoverTime: windows_sys::Win32::UI::Controls::HOVER_DEFAULT };
                    unsafe { TrackMouseEvent(&mut track) };
                    kit.tracking.set(true);
                }
                let disabled = win::disabled_child_at(hwnd, x, y);
                if kit.disabled_child.replace(disabled) != disabled {
                    crate::kit::popups::hide_tooltip(hwnd);
                    kit.reset_hover();
                }
                if kit.interactive {
                    let (w, h) = win::client_size(hwnd);
                    let inside = x >= 0 && y >= 0 && x < w && y < h;
                    if inside != kit.hovered.get() {
                        kit.hovered.set(inside);
                        kit.invalidate();
                    }
                } else {
                    kit.hovered.set(true);
                }
                self.on_mouse_move(x, y);
                Some(0)
            }
            WM_MOUSELEAVE => {
                kit.tracking.set(false);
                kit.disabled_child.set(std::ptr::null_mut());
                crate::kit::popups::hide_tooltip(hwnd);
                if kit.interactive {
                    kit.hovered.set(false);
                    if !kit.mouse_down.get() {
                        kit.pressed.set(false);
                    }
                    kit.invalidate();
                } else {
                    kit.hovered.set(false);
                }
                self.on_mouse_leave();
                Some(0)
            }
            WM_MOUSEHOVER => {
                let (x, y) = win::point_of(lparam);
                let text = match win::handler(win::disabled_child_at(hwnd, x, y)) {
                    Some(child) => child.tooltip(),
                    None => self.hover_text(),
                };
                if let Some(text) = text.filter(|t| !t.is_empty()) {
                    crate::kit::popups::show_tooltip(hwnd, &text);
                }
                Some(0)
            }
            WM_LBUTTONDOWN => {
                crate::kit::popups::hide_tooltip(hwnd);
                let (x, y) = win::point_of(lparam);
                win::capture(hwnd);
                kit.mouse_down.set(true);
                if kit.interactive && kit.enabled() {
                    kit.pressed.set(true);
                    kit.invalidate();
                }
                if kit.focus_on_click.get() && kit.enabled() && !kit.focused() {
                    kit.focus();
                }
                // Double clicks arrive as a second down (the class has no CS_DBLCLKS): detect them here.
                let time = unsafe { GetMessageTime() } as u32;
                let (last_time, last_x, last_y) = kit.last_click.get();
                let (cx, cy) = unsafe { (GetSystemMetrics(SM_CXDOUBLECLK), GetSystemMetrics(SM_CYDOUBLECLK)) };
                let double = time.wrapping_sub(last_time) <= unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime() }
                    && (x - last_x).abs() <= cx / 2
                    && (y - last_y).abs() <= cy / 2;
                kit.last_click.set(if double { (0, 0, 0) } else { (time, x, y) });
                self.on_mouse_down(x, y);
                if double {
                    self.on_double_click(x, y);
                }
                Some(0)
            }
            WM_LBUTTONUP => {
                let (x, y) = win::point_of(lparam);
                let was_down = kit.mouse_down.replace(false);
                if unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetCapture() } == hwnd {
                    win::release_capture();
                }
                let (w, h) = win::client_size(hwnd);
                let inside = x >= 0 && y >= 0 && x < w && y < h;
                if was_down && inside && kit.interactive && kit.enabled() {
                    kit.click_point.set((x, y));
                    self.on_click();
                }
                if kit.pressed.replace(false) {
                    kit.invalidate();
                }
                self.on_mouse_up(x, y);
                Some(0)
            }
            WM_CAPTURECHANGED => {
                if kit.mouse_down.replace(false) && kit.pressed.replace(false) {
                    kit.invalidate();
                }
                None
            }
            WM_RBUTTONUP => {
                let (x, y) = win::point_of(lparam);
                self.on_right_click(x, y);
                Some(0)
            }
            WM_MOUSEWHEEL => {
                let delta = win::hiword(wparam);
                if self.on_mouse_wheel(delta) { Some(0) } else { None }
            }
            WM_KEYDOWN => {
                let vk = wparam as u32;
                if self.on_key_down(vk) {
                    return Some(0);
                }
                if kit.interactive && (vk == VK_SPACE as u32 || vk == VK_RETURN as u32) && kit.enabled() && self.activates_on_keys() {
                    self.on_click();
                    return Some(0);
                }
                (matches!(vk as u16, VK_PRIOR | VK_NEXT | VK_HOME | VK_END) && scroll_around(hwnd, vk)).then_some(0)
            }
            // The menu key of keyboards without one.
            WM_SYSKEYDOWN if wparam as u16 == VK_F10 && unsafe { GetKeyState(VK_SHIFT as i32) } < 0 && self.on_key_down(VK_APPS as u32) => Some(0),
            WM_CHAR => {
                if self.on_char(wparam as u32) {
                    Some(0)
                } else {
                    // Space and Enter were handled as keys; keep them from beeping.
                    Some(0)
                }
            }
            WM_SETFOCUS | WM_KILLFOCUS => {
                if kit.annotated.get() && self.accessible_checked().is_some() {
                    annotate(self);
                }
                kit.invalidate_ring();
                self.on_focus_changed(msg == WM_SETFOCUS);
                Some(0)
            }
            WM_ENABLE => {
                kit.pressed.set(false);
                kit.invalidate_ring();
                Some(0)
            }
            WM_SETCURSOR => {
                if win::loword(lparam as usize) == HTCLIENT as i32 {
                    let (sx, sy) = win::cursor_pos();
                    let (x, y) = win::screen_to_client(hwnd, sx, sy);
                    win::set_cursor(self.cursor(x, y).unwrap_or(IDC_ARROW));
                    return Some(1);
                }
                None
            }
            WM_NCDESTROY => {
                self.on_destroy();
                kit.hwnd.set(std::ptr::null_mut());
                None
            }
            _ => None,
        }
    }

    fn focus_ring(&self) -> Option<(RectF, f32)> {
        self.focus_ring_visible().then(|| (self.focus_ring_rect(), self.focus_ring_radius()))
    }

    fn clear_hover(&self) {
        let kit = self.kit();
        if kit.hovered.get() || kit.pressed.get() {
            kit.hovered.set(false);
            kit.pressed.set(false);
            kit.invalidate();
        }
    }

    fn render(&self, g: &mut Graphics, width: i32, height: i32) {
        render_control(self, g, width, height);
    }

    fn is_tab_stop(&self) -> bool {
        self.kit().tab_stop.get()
    }

    fn tooltip(&self) -> Option<String> {
        self.hover_text()
    }

    fn reveal(&self, inner: HWND) {
        self.on_reveal(inner);
    }

    fn scroll_key(&self, vk: u32) -> bool {
        self.on_scroll_key(vk)
    }
}

// --- keyboard cues and tab order --------------------------------------------------------------------------

thread_local! {
    static SHOW_FOCUS: Cell<bool> = const { Cell::new(false) };
}

/// True when the last input came from the keyboard, so focus rings show (keyboard users only).
pub fn keyboard_cues() -> bool {
    SHOW_FOCUS.with(|s| s.get())
}

fn set_keyboard_cues(value: bool) {
    if SHOW_FOCUS.with(|s| s.replace(value)) == value {
        return;
    }
    let focused = win::focused();
    if !focused.is_null() {
        win::invalidate(focused);
        win::invalidate(win::parent(focused));
    }
}

/// Watches input in the message loop (the C# KeyboardCues message filter).
pub fn observe_input(msg: &MSG) {
    match msg.message {
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
            let key = msg.wParam as u16;
            if matches!(key, VK_TAB | VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN | VK_HOME | VK_END | VK_PRIOR | VK_NEXT) {
                set_keyboard_cues(true);
            }
        }
        WM_LBUTTONDOWN | WM_RBUTTONDOWN => set_keyboard_cues(false),
        _ => {}
    }
}

/// Every focusable window under `root`, in tab order (depth first, creation order).
fn tab_stops(root: HWND, into: &mut Vec<HWND>) {
    for child in win::children(root) {
        if !win::is_visible_self(child) || !win::is_enabled(child) {
            continue;
        }
        let stop = match win::handler(child) {
            Some(handler) => handler.is_tab_stop(),
            None => (unsafe { GetWindowLongW(child, GWL_STYLE) }) as u32 & WS_TABSTOP != 0,
        };
        if stop {
            into.push(child);
        }
        tab_stops(child, into);
    }
}

/// The handlers of a window and of all windows around it, from the inside out.
fn outward(hwnd: HWND) -> impl Iterator<Item = Rc<dyn Wnd>> {
    std::iter::successors(Some(hwnd).filter(|h| !h.is_null()), |&h| Some(win::parent(h)).filter(|p| !p.is_null())).filter_map(win::handler)
}

/// Gives a scrolling key to the nearest window that scrolls by it.
fn scroll_around(hwnd: HWND, vk: u32) -> bool {
    outward(hwnd).any(|window| window.scroll_key(vk))
}

/// Where a view `height` tall on `content` scrolls to from `offset` by a key; Page Up and Page Down keep
/// a `line` of what was in view.
pub fn scroll_target(vk: u32, offset: i32, height: i32, content: i32, line: i32) -> Option<i32> {
    let page = (height - line).max(line);
    let target = match vk as u16 {
        VK_PRIOR => offset - page,
        VK_NEXT => offset + page,
        VK_HOME => 0,
        VK_END => content,
        _ => return None,
    };
    Some(target.clamp(0, (content - height).max(0)))
}

/// Where a view `height` tall scrolls to from `offset` so that what lies at `top` to `bottom` (as it is
/// shown now) is in view with `margin` to spare; its top, when it is taller than the view.
pub fn reveal_target(offset: i32, height: i32, top: i32, bottom: i32, margin: i32) -> i32 {
    let (top, bottom) = (top - margin, bottom + margin);
    if top < 0 || bottom - top > height {
        offset + top
    } else {
        offset + (bottom - height).max(0)
    }
}

/// Moves the focus to the next (or previous) tab stop in the window that has the focus.
pub fn tab(root: HWND, backwards: bool) -> bool {
    let mut stops = Vec::new();
    tab_stops(root, &mut stops);
    if stops.is_empty() {
        return false;
    }
    let focused = win::focused();
    let current = stops.iter().position(|&h| h == focused || win::parent(focused) == h);
    let next = match (current, backwards) {
        (Some(i), false) => (i + 1) % stops.len(),
        (Some(i), true) => (i + stops.len() - 1) % stops.len(),
        (None, false) => 0,
        (None, true) => stops.len() - 1,
    };
    win::focus(stops[next]);
    outward(stops[next]).for_each(|window| window.reveal(stops[next]));
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_DOWN;

    #[test]
    fn keys_scroll_a_view_within_its_content() {
        let to = |vk: u16, offset: i32| scroll_target(vk as u32, offset, 500, 1800, 40);
        assert_eq!((to(VK_NEXT, 0), to(VK_PRIOR, 460), to(VK_NEXT, 1200)), (Some(460), Some(0), Some(1300)));
        assert_eq!((to(VK_HOME, 700), to(VK_END, 0), to(VK_DOWN, 0)), (Some(0), Some(1300), None));
        assert_eq!(scroll_target(VK_END as u32, 0, 500, 300, 40), Some(0), "nothing to scroll");
    }

    #[test]
    fn the_focus_is_brought_into_view() {
        let to = |top: i32, bottom: i32| reveal_target(200, 500, top, bottom, 16);
        assert_eq!((to(100, 140), to(16, 484)), (200, 200), "in view already");
        assert_eq!((to(-30, 10), to(490, 530)), (154, 246));
        assert_eq!((to(300, 900), to(-100, 900)), (484, 84), "of something taller the top");
    }
}

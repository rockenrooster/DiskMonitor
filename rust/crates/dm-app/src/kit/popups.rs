//! Top-level windows drawn with per-pixel alpha (the C# LayeredPopup), so a floating surface (menu,
//! drop-down list, tooltip, toast) can carry the kit shadow outside its rounded rectangle. The
//! surface is rendered opaque (so ClearType text works) and composited with anti-aliased corners
//! over its shadow. Also the shared kit tooltip.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::Controls::{WM_MOUSEHOVER, WM_MOUSELEAVE};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::ui::draw;
use crate::ui::gdip::{Bitmap, Canvas, Color, Graphics, PIXEL_FORMAT_32BPP_PARGB, PIXEL_FORMAT_32BPP_RGB, Path, RectF};
use crate::ui::icons::add_rounded_rect;
use crate::ui::theme::{self, FontRole};
use crate::ui::win::{self, Wnd};

/// The shared state of a popup.
pub struct Popup {
    hwnd: Cell<HWND>,
    /// The DPI the popup is drawn at (the owner's).
    pub dpi: Cell<u32>,
    opacity: Cell<u8>,
    activates: bool,
    topmost: bool,
}

impl Popup {
    pub fn new(activates: bool, topmost: bool) -> Popup {
        Popup { hwnd: Cell::new(std::ptr::null_mut()), dpi: Cell::new(96), opacity: Cell::new(255), activates, topmost }
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd.get()
    }

    pub fn s(&self, value: i32) -> i32 {
        theme::s(self.dpi.get(), value)
    }

    pub fn shadow_margin(&self) -> i32 {
        theme::sf(self.dpi.get(), 30.0).ceil() as i32
    }

    pub fn visible(&self) -> bool {
        win::is_visible_self(self.hwnd.get())
    }

    pub fn opacity(&self) -> u8 {
        self.opacity.get()
    }
}

/// What a popup draws and how it reacts. Coordinates are on the surface (shadow excluded).
pub trait PopupContent: 'static {
    fn popup(&self) -> &Popup;
    /// Device-pixel size of the surface itself, without its shadow.
    fn surface_size(&self) -> (i32, i32);
    /// Paints the surface into an opaque bitmap whose origin is the surface's top-left corner.
    fn paint_surface(&self, g: &mut Graphics, width: i32, height: i32);
    fn corner_radius(&self) -> i32 {
        self.popup().s(8)
    }
    fn border_color(&self) -> Color {
        theme::tokens().stroke
    }
    fn on_mouse_move(&self, _x: i32, _y: i32) {}
    fn on_mouse_down(&self, _x: i32, _y: i32) {}
    fn on_mouse_up(&self, _x: i32, _y: i32) {}
    fn on_mouse_leave(&self) {}
    fn on_mouse_hover(&self, _x: i32, _y: i32) {}
    /// The wheel turned with the pointer at a point; see [`win::wheel_distance`].
    fn on_mouse_wheel(&self, _delta: i32, _x: i32, _y: i32) {}
    fn on_key_down(&self, _vk: u32) -> bool {
        false
    }
    fn on_char(&self, _ch: u32) -> bool {
        false
    }
    /// The popup lost activation (menus and lists close).
    fn on_deactivate(&self) {}
    fn on_closed(&self) {}
}

/// The window side of a popup.
pub struct PopupHost<T: PopupContent>(pub Rc<T>);

struct Tracking(Cell<bool>);

thread_local! {
    static TRACKING: Tracking = const { Tracking(Cell::new(false)) };
}

impl<T: PopupContent> Wnd for PopupHost<T> {
    fn message(&self, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        let content = &self.0;
        let popup = content.popup();
        let margin = popup.shadow_margin();
        match msg {
            WM_MOUSEACTIVATE if !popup.activates => Some(MA_NOACTIVATE as isize),
            WM_MOUSEMOVE => {
                let (x, y) = win::point_of(lparam);
                if !TRACKING.with(|t| t.0.get()) {
                    let mut track = windows_sys::Win32::UI::Input::KeyboardAndMouse::TRACKMOUSEEVENT {
                        cbSize: size_of::<windows_sys::Win32::UI::Input::KeyboardAndMouse::TRACKMOUSEEVENT>() as u32,
                        dwFlags: windows_sys::Win32::UI::Input::KeyboardAndMouse::TME_LEAVE | windows_sys::Win32::UI::Input::KeyboardAndMouse::TME_HOVER,
                        hwndTrack: hwnd,
                        dwHoverTime: windows_sys::Win32::UI::Controls::HOVER_DEFAULT,
                    };
                    unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::TrackMouseEvent(&mut track) };
                    TRACKING.with(|t| t.0.set(true));
                }
                content.on_mouse_move(x - margin, y - margin);
                Some(0)
            }
            WM_MOUSELEAVE => {
                TRACKING.with(|t| t.0.set(false));
                content.on_mouse_leave();
                Some(0)
            }
            WM_MOUSEHOVER => {
                let (x, y) = win::point_of(lparam);
                content.on_mouse_hover(x - margin, y - margin);
                Some(0)
            }
            WM_LBUTTONDOWN => {
                let (x, y) = win::point_of(lparam);
                content.on_mouse_down(x - margin, y - margin);
                Some(0)
            }
            WM_LBUTTONUP => {
                let (x, y) = win::point_of(lparam);
                content.on_mouse_up(x - margin, y - margin);
                Some(0)
            }
            WM_MOUSEWHEEL => {
                let (sx, sy) = win::point_of(lparam);
                let (x, y) = win::screen_to_client(hwnd, sx, sy);
                content.on_mouse_wheel(win::hiword(wparam), x - margin, y - margin);
                Some(0)
            }
            WM_KEYDOWN => content.on_key_down(wparam as u32).then_some(0),
            WM_CHAR => content.on_char(wparam as u32).then_some(0),
            WM_ACTIVATE => {
                if win::loword(wparam) as u32 == WA_INACTIVE {
                    content.on_deactivate();
                }
                None
            }
            WM_NCDESTROY => {
                popup.hwnd.set(std::ptr::null_mut());
                content.on_closed();
                None
            }
            _ => None,
        }
    }
}

/// Creates the popup's window (hidden). `owner` keeps it above the main window.
pub fn create_popup<T: PopupContent>(content: &Rc<T>, owner: HWND) -> HWND {
    let popup = content.popup();
    if !popup.hwnd.get().is_null() {
        return popup.hwnd.get();
    }
    let mut ex_style = WS_EX_LAYERED | WS_EX_TOOLWINDOW;
    if !popup.activates {
        ex_style |= WS_EX_NOACTIVATE;
    }
    if popup.topmost {
        ex_style |= WS_EX_TOPMOST;
    }
    let host: Rc<dyn Wnd> = Rc::new(PopupHost(content.clone()));
    let hwnd = win::create(win::POPUP_CLASS, ex_style, WS_POPUP, owner, 0, 0, 0, 0, "", host);
    popup.hwnd.set(hwnd);
    hwnd
}

/// The surface alone, painted opaque at device pixels through a real GDI surface (a DIB section),
/// as the window's own double buffer is, so ClearType text blends against the background.
pub fn render_surface<T: PopupContent + ?Sized>(content: &T) -> Option<Bitmap> {
    let (width, height) = content.surface_size();
    if width <= 0 || height <= 0 {
        return None;
    }
    unsafe {
        let screen = GetDC(std::ptr::null_mut());
        let memory = CreateCompatibleDC(screen);
        let mut info: BITMAPINFO = std::mem::zeroed();
        info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = width;
        info.bmiHeader.biHeight = -height;
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        let mut bits = std::ptr::null_mut();
        let section = CreateDIBSection(memory, &info, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
        let previous = SelectObject(memory, section);
        {
            let mut g = Graphics::on_canvas(Canvas { dc: memory, bits: bits.cast(), width, height });
            g.clear(theme::tokens().raised);
            g.prepare_shapes();
            content.paint_surface(&mut g, width, height);
        }
        GdiFlush();
        let result = Bitmap::new(width, height, PIXEL_FORMAT_32BPP_RGB);
        result.with_pixels(PIXEL_FORMAT_32BPP_RGB, true, |pixels, stride| {
            let source = std::slice::from_raw_parts(bits as *const u8, (width * height * 4) as usize);
            let row_bytes = (width * 4) as usize;
            for y in 0..height as usize {
                pixels[y * stride..y * stride + row_bytes].copy_from_slice(&source[y * row_bytes..(y + 1) * row_bytes]);
            }
        });
        SelectObject(memory, previous);
        DeleteObject(section);
        DeleteDC(memory);
        ReleaseDC(std::ptr::null_mut(), screen);
        Some(result)
    }
}

/// The whole window image: the shadow, then the surface inside its anti-aliased rounded outline
/// (premultiplied ARGB, ready for UpdateLayeredWindow).
pub fn compose<T: PopupContent + ?Sized>(content: &T) -> Option<Bitmap> {
    let surface = render_surface(content)?;
    let popup = content.popup();
    let margin = popup.shadow_margin();
    let radius = content.corner_radius();
    let layered = Bitmap::new(surface.width + 2 * margin, surface.height + 2 * margin, PIXEL_FORMAT_32BPP_PARGB);
    {
        let mut g = layered.graphics();
        g.clear(Color::TRANSPARENT.with_alpha(0));
        draw::shadow(&g, margin, margin, surface.width, surface.height, radius, popup.dpi.get());
        g.prepare_shapes();
        let shape = Path::new();
        add_rounded_rect(&shape, margin as f32, margin as f32, surface.width as f32, surface.height as f32, radius as f32);
        g.fill_path_texture(&shape, &surface, margin as f32, margin as f32);
        draw::stroke_rounded(
            &mut g,
            RectF::new(margin as f32, margin as f32, surface.width as f32, surface.height as f32),
            radius as f32,
            content.border_color(),
            theme::sf(popup.dpi.get(), 1.0),
        );
    }
    Some(layered)
}

/// Redraws the popup window from its content.
pub fn render<T: PopupContent + ?Sized>(content: &T) {
    let popup = content.popup();
    let hwnd = popup.hwnd.get();
    if hwnd.is_null() {
        return;
    }
    let Some(layered) = compose(content) else {
        return;
    };
    let (width, height) = (layered.width, layered.height);
    unsafe {
        let screen = GetDC(std::ptr::null_mut());
        let memory = CreateCompatibleDC(screen);
        let mut info: BITMAPINFO = std::mem::zeroed();
        info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = width;
        info.bmiHeader.biHeight = -height;
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        let mut bits = std::ptr::null_mut();
        let section = CreateDIBSection(memory, &info, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
        layered.with_pixels(PIXEL_FORMAT_32BPP_PARGB, false, |pixels, stride| {
            let target = std::slice::from_raw_parts_mut(bits as *mut u8, (width * height * 4) as usize);
            let row_bytes = (width * 4) as usize;
            for y in 0..height as usize {
                target[y * row_bytes..(y + 1) * row_bytes].copy_from_slice(&pixels[y * stride..y * stride + row_bytes]);
            }
        });
        let previous = SelectObject(memory, section);
        let rect = win::bounds(hwnd);
        let mut position = POINT { x: rect.left, y: rect.top };
        let mut size = SIZE { cx: width, cy: height };
        let mut source = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION { BlendOp: 0, BlendFlags: 0, SourceConstantAlpha: popup.opacity.get(), AlphaFormat: 1 };
        UpdateLayeredWindow(hwnd, screen, &mut position, &mut size, memory, &mut source, 0, &blend, ULW_ALPHA);
        SelectObject(memory, previous);
        DeleteObject(section);
        DeleteDC(memory);
        ReleaseDC(std::ptr::null_mut(), screen);
    }
}

/// Moves the popup so its surface's top-left corner is at a screen point.
pub fn set_surface_location<T: PopupContent + ?Sized>(content: &T, x: i32, y: i32) {
    let popup = content.popup();
    let margin = popup.shadow_margin();
    let (w, h) = content.surface_size();
    unsafe {
        SetWindowPos(popup.hwnd.get(), std::ptr::null_mut(), x - margin, y - margin, w + 2 * margin, h + 2 * margin, SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

pub fn surface_location<T: PopupContent + ?Sized>(content: &T) -> (i32, i32) {
    let popup = content.popup();
    let rect = win::bounds(popup.hwnd.get());
    (rect.left + popup.shadow_margin(), rect.top + popup.shadow_margin())
}

pub fn set_opacity<T: PopupContent + ?Sized>(content: &T, opacity: u8) {
    content.popup().opacity.set(opacity);
    render(content);
}

/// Shows the popup (without activating it unless it is an activating popup).
pub fn show<T: PopupContent + ?Sized>(content: &T) {
    let popup = content.popup();
    let hwnd = popup.hwnd.get();
    if hwnd.is_null() {
        return;
    }
    render(content);
    unsafe {
        ShowWindow(hwnd, if popup.activates { SW_SHOW } else { SW_SHOWNOACTIVATE });
        if popup.topmost {
            SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
    }
}

pub fn hide<T: PopupContent + ?Sized>(content: &T) {
    win::set_visible(content.popup().hwnd.get(), false);
}

/// The work area of the monitor that holds a screen point.
pub fn work_area(x: i32, y: i32) -> RECT {
    unsafe {
        let monitor = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = size_of::<MONITORINFO>() as u32;
        GetMonitorInfoW(monitor, &mut info);
        info.rcWork
    }
}

// --- the kit tooltip ---------------------------------------------------------------------------------------

/// The shared kit tooltip: 26 px high, radius 4, Raised, Stroke border, shadow, Caption text.
pub struct Tooltip {
    popup: Popup,
    text: RefCell<String>,
    owner: Cell<HWND>,
}

impl Tooltip {
    pub fn measure(text: &str, dpi: u32) -> (i32, i32) {
        (draw::text_width(text, &theme::font(FontRole::Caption, dpi)) + theme::s(dpi, 16), theme::s(dpi, 26))
    }

    /// Paints a tooltip surface; used by the popup and the harness.
    pub fn paint_tooltip(g: &Graphics, x: i32, y: i32, height: i32, text: &str, dpi: u32) {
        draw::text(g, text, &theme::font(FontRole::Caption, dpi), (x + theme::s(dpi, 8)) as f32, y as f32 + height as f32 / 2.0, theme::tokens().text);
    }
}

impl PopupContent for Tooltip {
    fn popup(&self) -> &Popup {
        &self.popup
    }

    fn surface_size(&self) -> (i32, i32) {
        Tooltip::measure(&self.text.borrow(), self.popup.dpi.get())
    }

    fn paint_surface(&self, g: &mut Graphics, _width: i32, height: i32) {
        Tooltip::paint_tooltip(g, 0, 0, height, &self.text.borrow(), self.popup.dpi.get());
    }

    fn corner_radius(&self) -> i32 {
        self.popup.s(4)
    }
}

thread_local! {
    static TOOLTIP: Rc<Tooltip> = Rc::new(Tooltip { popup: Popup::new(false, true), text: RefCell::new(String::new()), owner: Cell::new(std::ptr::null_mut()) });
}

/// Shows `text` 8 px below the pointer, over `owner`.
pub fn show_tooltip(owner: HWND, text: &str) {
    let root = win::root(owner);
    if text.trim().is_empty() || root.is_null() || !win::is_visible(root) {
        return;
    }
    TOOLTIP.with(|tooltip| {
        create_popup(tooltip, std::ptr::null_mut());
        tooltip.owner.set(owner);
        *tooltip.text.borrow_mut() = text.to_string();
        tooltip.popup.dpi.set(win::dpi(owner));
        let (cx, cy) = win::cursor_pos();
        let (w, h) = tooltip.surface_size();
        let screen = work_area(cx, cy);
        let x = cx.clamp(screen.left, (screen.right - w).max(screen.left));
        // 8 px below the pointer: the arrow cursor is about 16 px tall below its hot spot.
        let mut y = cy + tooltip.popup.s(8 + 16);
        if y + h > screen.bottom {
            y = cy - h - tooltip.popup.s(8);
        }
        set_surface_location(tooltip.as_ref(), x, y);
        show(tooltip.as_ref());
    });
}

pub fn hide_tooltip(owner: HWND) {
    TOOLTIP.with(|tooltip| {
        if tooltip.popup.visible() && (tooltip.owner.get() == owner || tooltip.owner.get().is_null()) {
            hide(tooltip.as_ref());
            tooltip.owner.set(std::ptr::null_mut());
        }
    });
}

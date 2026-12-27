//! Window plumbing: one window procedure for every window the app creates, which hands each
//! message to the Rust object stored with the window (`Rc<dyn Wnd>` in GWLP_USERDATA), plus small
//! helpers, the UI-thread queue, timers and the animation clock.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{InvalidateRect, MapWindowPoints, ScreenToClient};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetFocus, IsWindowEnabled, ReleaseCapture, SetCapture, SetFocus};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use super::gdip::{Graphics, RectF};
use dm_core::win::to_wide;

pub const KIT_CLASS: &str = "DiskMonitorKit";
pub const WINDOW_CLASS: &str = "DiskMonitorWindow";
pub const POPUP_CLASS: &str = "DiskMonitorPopup";
const MESSAGE_CLASS: &str = "DiskMonitorMessages";

/// Runs the queued closures on the UI thread.
pub const WM_APP_RUN: u32 = WM_APP + 1;

/// A window's Rust side.
pub trait Wnd {
    fn message(&self, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT>;

    /// The focus ring this child wants its parent to draw: a rectangle in its own client
    /// coordinates and the control's corner radius.
    fn focus_ring(&self) -> Option<(RectF, f32)> {
        None
    }

    /// Clears hover and pressed state (the window lost activation).
    fn clear_hover(&self) {}

    /// Paints the window's own content into `g` at the origin (snapshots and the screen harness).
    fn render(&self, _g: &mut Graphics, _width: i32, _height: i32) {}

    /// True when Tab may move focus here.
    fn is_tab_stop(&self) -> bool {
        false
    }

    /// The tooltip to show for this window now.
    fn tooltip(&self) -> Option<String> {
        None
    }

    /// The keyboard moved the focus to a window inside this one: a window that scrolls shows it.
    fn reveal(&self, _inner: HWND) {}

    /// Page Up, Page Down, Home or End that nothing inside this window used. True when it scrolls by them.
    fn scroll_key(&self, _vk: u32) -> bool {
        false
    }
}

pub fn instance() -> windows_sys::Win32::Foundation::HINSTANCE {
    unsafe { GetModuleHandleW(std::ptr::null()) }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_NCCREATE {
            let create = &*(lparam as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
        }
        let slot = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Rc<dyn Wnd>;
        if slot.is_null() {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        // A clone keeps the handler alive while it re-enters itself (dialogs, menus).
        let handler = (*slot).clone();
        if msg == WM_NCDESTROY {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let result = handler.message(hwnd, msg, wparam, lparam);
            drop(Box::from_raw(slot));
            return result.unwrap_or_else(|| DefWindowProcW(hwnd, msg, wparam, lparam));
        }
        match handler.message(hwnd, msg, wparam, lparam) {
            Some(result) => result,
            None => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

unsafe extern "system" fn message_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_APP_RUN => {
            run_queued();
            0
        }
        WM_TIMER => {
            fire_timer(wparam);
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Registers the window classes and creates the UI thread's message window. Call once, first.
pub fn init(icon: HICON, small_icon: HICON) {
    unsafe {
        let arrow = LoadCursorW(std::ptr::null_mut(), IDC_ARROW);
        let register = |name: &str, style: u32, icon: HICON, small: HICON, proc: WNDPROC| {
            let name = to_wide(name);
            let class = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style,
                lpfnWndProc: proc,
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: instance(),
                hIcon: icon,
                hCursor: arrow,
                hbrBackground: std::ptr::null_mut(),
                lpszMenuName: std::ptr::null(),
                lpszClassName: name.as_ptr(),
                hIconSm: small,
            };
            RegisterClassExW(&class);
        };
        register(KIT_CLASS, 0, std::ptr::null_mut(), std::ptr::null_mut(), Some(window_proc));
        register(WINDOW_CLASS, 0, icon, small_icon, Some(window_proc));
        register(POPUP_CLASS, 0, std::ptr::null_mut(), std::ptr::null_mut(), Some(window_proc));
        register(MESSAGE_CLASS, 0, std::ptr::null_mut(), std::ptr::null_mut(), Some(message_proc));
        let hwnd = CreateWindowExW(
            0,
            to_wide(MESSAGE_CLASS).as_ptr(),
            std::ptr::null(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            std::ptr::null_mut(),
            instance(),
            std::ptr::null(),
        );
        MESSAGE_WINDOW.store(hwnd as usize, Ordering::Release);
    }
}

/// Creates a window whose messages go to `handler`.
#[allow(clippy::too_many_arguments)]
pub fn create(class: &str, ex_style: u32, style: u32, parent: HWND, x: i32, y: i32, width: i32, height: i32, title: &str, handler: Rc<dyn Wnd>) -> HWND {
    let boxed = Box::into_raw(Box::new(handler));
    let hwnd = unsafe {
        CreateWindowExW(
            ex_style,
            to_wide(class).as_ptr(),
            to_wide(title).as_ptr(),
            style,
            x,
            y,
            width,
            height,
            parent,
            std::ptr::null_mut(),
            instance(),
            boxed as *const std::ffi::c_void,
        )
    };
    if hwnd.is_null() {
        // The window procedure never saw the handler.
        unsafe { drop(Box::from_raw(boxed)) };
    }
    hwnd
}

/// Creates a visible child of `parent` in the kit class.
pub fn create_child(parent: HWND, handler: Rc<dyn Wnd>, x: i32, y: i32, width: i32, height: i32) -> HWND {
    create(KIT_CLASS, 0, WS_CHILD | WS_VISIBLE | WS_CLIPCHILDREN | WS_CLIPSIBLINGS, parent, x, y, width, height, "", handler)
}

pub fn handler(hwnd: HWND) -> Option<Rc<dyn Wnd>> {
    if hwnd.is_null() {
        return None;
    }
    let slot = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut Rc<dyn Wnd>;
    if slot.is_null() {
        return None;
    }
    // Only our classes store handlers.
    let mut class = [0u16; 64];
    let length = unsafe { GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32) } as usize;
    let name = String::from_utf16_lossy(&class[..length]);
    if name != KIT_CLASS && name != WINDOW_CLASS && name != POPUP_CLASS {
        return None;
    }
    Some(unsafe { (*slot).clone() })
}

// --- helpers ---------------------------------------------------------------------------------------

pub fn loword(value: usize) -> i32 {
    (value & 0xFFFF) as u16 as i16 as i32
}

pub fn hiword(value: usize) -> i32 {
    ((value >> 16) & 0xFFFF) as u16 as i16 as i32
}

/// The number of lines that stands for "one screen at a time" (WHEEL_PAGESCROLL).
const WHEEL_PAGESCROLL: u32 = u32::MAX;

/// How far a wheel message scrolls, in device pixels (positive is up). A notch, 120, is as many lines as
/// the user chose in Windows, or a page; touchpads send many small parts of one.
pub fn wheel_distance(delta: i32, line: i32, page: i32) -> f32 {
    let mut lines = 3u32;
    unsafe { SystemParametersInfoW(SPI_GETWHEELSCROLLLINES, 0, (&raw mut lines).cast(), 0) };
    notches(delta, lines, line, page)
}

/// What whole pixels leave over, kept for the next wheel message: a slow touchpad scrolls too.
#[derive(Default)]
pub struct Remainder(Cell<f32>);

impl Remainder {
    pub fn take_whole(&self, distance: f32) -> i32 {
        let distance = self.0.get() + distance;
        self.0.set(distance.fract());
        distance.trunc() as i32
    }
}

fn notches(delta: i32, lines: u32, line: i32, page: i32) -> f32 {
    delta as f32 / 120.0 * if lines == WHEEL_PAGESCROLL { page as f32 } else { lines as f32 * line as f32 }
}

/// The mouse position in a mouse message's LPARAM.
pub fn point_of(lparam: LPARAM) -> (i32, i32) {
    (loword(lparam as usize), hiword(lparam as usize))
}

pub fn dpi(hwnd: HWND) -> u32 {
    if let Some(dpi) = super::theme::dpi_override() {
        return dpi;
    }
    let dpi = if hwnd.is_null() { 0 } else { unsafe { GetDpiForWindow(hwnd) } };
    if dpi == 0 { 96 } else { dpi }
}

pub fn client_size(hwnd: HWND) -> (i32, i32) {
    let mut rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    unsafe { GetClientRect(hwnd, &mut rect) };
    (rect.right - rect.left, rect.bottom - rect.top)
}

/// Position and size relative to the parent's client area (Control.Bounds).
pub fn bounds(hwnd: HWND) -> RECT {
    let mut rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    unsafe {
        GetWindowRect(hwnd, &mut rect);
        let parent = GetParent(hwnd);
        if !parent.is_null() && GetWindowLongW(hwnd, GWL_STYLE) as u32 & WS_CHILD != 0 {
            MapWindowPoints(std::ptr::null_mut(), parent, (&mut rect as *mut RECT).cast(), 2);
        }
    }
    rect
}

pub fn set_bounds(hwnd: HWND, x: i32, y: i32, width: i32, height: i32) {
    let current = bounds(hwnd);
    if current.left == x && current.top == y && current.right - current.left == width && current.bottom - current.top == height {
        return;
    }
    unsafe { SetWindowPos(hwnd, std::ptr::null_mut(), x, y, width.max(0), height.max(0), SWP_NOZORDER | SWP_NOACTIVATE) };
}

pub fn set_location(hwnd: HWND, x: i32, y: i32) {
    let b = bounds(hwnd);
    set_bounds(hwnd, x, y, b.right - b.left, b.bottom - b.top);
}

pub fn set_size(hwnd: HWND, width: i32, height: i32) {
    let b = bounds(hwnd);
    set_bounds(hwnd, b.left, b.top, width, height);
}

pub fn bring_to_front(hwnd: HWND) {
    unsafe { SetWindowPos(hwnd, HWND_TOP, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE) };
}

pub fn invalidate(hwnd: HWND) {
    if !hwnd.is_null() {
        unsafe { InvalidateRect(hwnd, std::ptr::null(), 0) };
    }
}

pub fn invalidate_rect(hwnd: HWND, rect: RECT) {
    if !hwnd.is_null() {
        unsafe { InvalidateRect(hwnd, &rect, 0) };
    }
}

pub fn set_visible(hwnd: HWND, visible: bool) {
    if hwnd.is_null() || is_visible_self(hwnd) == visible {
        return;
    }
    unsafe { ShowWindow(hwnd, if visible { SW_SHOWNA } else { SW_HIDE }) };
}

/// The window's own visible flag (not its parents').
pub fn is_visible_self(hwnd: HWND) -> bool {
    !hwnd.is_null() && unsafe { GetWindowLongW(hwnd, GWL_STYLE) } as u32 & WS_VISIBLE != 0
}

/// Visible on screen: this window and all of its parents.
pub fn is_visible(hwnd: HWND) -> bool {
    !hwnd.is_null() && unsafe { IsWindowVisible(hwnd) } != 0
}

pub fn set_enabled(hwnd: HWND, enabled: bool) {
    if !hwnd.is_null() && is_enabled(hwnd) != enabled {
        unsafe { EnableWindow(hwnd, enabled as i32) };
    }
}

pub fn is_enabled(hwnd: HWND) -> bool {
    !hwnd.is_null() && unsafe { IsWindowEnabled(hwnd) } != 0
}

pub fn focus(hwnd: HWND) {
    if !hwnd.is_null() {
        unsafe { SetFocus(hwnd) };
    }
}

pub fn focused() -> HWND {
    unsafe { GetFocus() }
}

pub fn has_focus(hwnd: HWND) -> bool {
    !hwnd.is_null() && focused() == hwnd
}

/// True when `hwnd` or a window inside it has the focus (Control.ContainsFocus).
pub fn contains_focus(hwnd: HWND) -> bool {
    let mut current = focused();
    while !current.is_null() {
        if current == hwnd {
            return true;
        }
        current = unsafe { GetParent(current) };
    }
    false
}

pub fn capture(hwnd: HWND) {
    unsafe { SetCapture(hwnd) };
}

pub fn release_capture() {
    unsafe { ReleaseCapture() };
}

pub fn cursor_pos() -> (i32, i32) {
    let mut point = POINT { x: 0, y: 0 };
    unsafe { GetCursorPos(&mut point) };
    (point.x, point.y)
}

/// Where a window inside `outer` lies in its client area.
pub fn bounds_within(inner: HWND, outer: HWND) -> RECT {
    let mut rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    unsafe {
        GetWindowRect(inner, &mut rect);
        MapWindowPoints(std::ptr::null_mut(), outer, (&raw mut rect).cast(), 2);
    }
    rect
}

pub fn screen_to_client(hwnd: HWND, x: i32, y: i32) -> (i32, i32) {
    let mut point = POINT { x, y };
    unsafe { ScreenToClient(hwnd, &mut point) };
    (point.x, point.y)
}

pub fn client_to_screen(hwnd: HWND, x: i32, y: i32) -> (i32, i32) {
    let mut point = POINT { x, y };
    unsafe { windows_sys::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut point) };
    (point.x, point.y)
}

pub fn parent(hwnd: HWND) -> HWND {
    unsafe { GetParent(hwnd) }
}

/// The disabled child at a point of the window's client area, or null. Windows hands the mouse
/// messages of a disabled window to its parent, so only the parent can show its tooltip.
pub fn disabled_child_at(hwnd: HWND, x: i32, y: i32) -> HWND {
    let child = unsafe { ChildWindowFromPointEx(hwnd, POINT { x, y }, CWP_SKIPINVISIBLE) };
    if child == hwnd || is_enabled(child) { std::ptr::null_mut() } else { child }
}

/// The top-level window that contains `hwnd`.
pub fn root(hwnd: HWND) -> HWND {
    unsafe { GetAncestor(hwnd, GA_ROOT) }
}

/// Direct children in z-order (creation order).
pub fn children(hwnd: HWND) -> Vec<HWND> {
    let mut list = Vec::new();
    let mut child = unsafe { GetWindow(hwnd, GW_CHILD) };
    while !child.is_null() {
        list.push(child);
        child = unsafe { GetWindow(child, GW_HWNDNEXT) };
    }
    list
}

pub fn destroy(hwnd: HWND) {
    if !hwnd.is_null() {
        unsafe { DestroyWindow(hwnd) };
    }
}

pub fn set_cursor(id: windows_sys::core::PCWSTR) {
    unsafe { SetCursor(LoadCursorW(std::ptr::null_mut(), id)) };
}

pub fn set_title(hwnd: HWND, title: &str) {
    unsafe { SetWindowTextW(hwnd, to_wide(title).as_ptr()) };
}

// --- the UI thread queue -----------------------------------------------------------------------------

static MESSAGE_WINDOW: AtomicUsize = AtomicUsize::new(0);
type Job = Box<dyn FnOnce() + Send>;
static QUEUE: Mutex<VecDeque<Job>> = Mutex::new(VecDeque::new());

thread_local! {
    static LOCAL_QUEUE: RefCell<VecDeque<Box<dyn FnOnce()>>> = RefCell::new(VecDeque::new());
}

fn wake() {
    let hwnd = MESSAGE_WINDOW.load(Ordering::Acquire);
    if hwnd != 0 {
        unsafe { PostMessageW(hwnd as HWND, WM_APP_RUN, 0, 0) };
    }
}

/// Runs `job` on the UI thread soon (Control.BeginInvoke). Callable from any thread.
pub fn post(job: impl FnOnce() + Send + 'static) {
    QUEUE.lock().unwrap_or_else(|e| e.into_inner()).push_back(Box::new(job));
    wake();
}

/// Runs `job` later on the UI thread, after the current message (from the UI thread only).
pub fn defer(job: impl FnOnce() + 'static) {
    LOCAL_QUEUE.with(|q| q.borrow_mut().push_back(Box::new(job)));
    wake();
}

fn run_queued() {
    loop {
        let job = QUEUE.lock().unwrap_or_else(|e| e.into_inner()).pop_front();
        match job {
            Some(job) => job(),
            None => break,
        }
    }
    loop {
        let job = LOCAL_QUEUE.with(|q| q.borrow_mut().pop_front());
        match job {
            Some(job) => job(),
            None => break,
        }
    }
}

// --- timers ------------------------------------------------------------------------------------------

struct Timer {
    callback: Rc<dyn Fn()>,
    repeat: bool,
}

thread_local! {
    static TIMERS: RefCell<HashMap<usize, Timer>> = RefCell::new(HashMap::new());
    static NEXT_TIMER: Cell<usize> = const { Cell::new(100) };
}

/// Calls `callback` after `ms` milliseconds (and every `ms` after when `repeat`). Returns its id.
pub fn set_timer(ms: u32, repeat: bool, callback: impl Fn() + 'static) -> usize {
    let id = NEXT_TIMER.with(|n| {
        let id = n.get();
        n.set(id + 1);
        id
    });
    TIMERS.with(|t| t.borrow_mut().insert(id, Timer { callback: Rc::new(callback), repeat }));
    unsafe { SetTimer(MESSAGE_WINDOW.load(Ordering::Acquire) as HWND, id, ms.max(1), None) };
    id
}

pub fn kill_timer(id: usize) {
    if id == 0 {
        return;
    }
    TIMERS.with(|t| t.borrow_mut().remove(&id));
    unsafe { KillTimer(MESSAGE_WINDOW.load(Ordering::Acquire) as HWND, id) };
}

fn fire_timer(id: usize) {
    let timer = TIMERS.with(|t| t.borrow().get(&id).map(|timer| (timer.callback.clone(), timer.repeat)));
    match timer {
        Some((callback, repeat)) => {
            if !repeat {
                kill_timer(id);
            }
            callback();
        }
        None => unsafe {
            KillTimer(MESSAGE_WINDOW.load(Ordering::Acquire) as HWND, id);
        },
    }
}

// --- the animation clock (KitAnimator) ---------------------------------------------------------------

thread_local! {
    static ANIMATIONS: RefCell<Vec<(usize, Rc<dyn Fn(u64)>)>> = const { RefCell::new(Vec::new()) };
    static ANIMATION_TIMER: Cell<usize> = const { Cell::new(0) };
    static CLOCK: Instant = Instant::now();
}

/// Milliseconds since the app started; animations derive their phase from it. It stands still while the
/// clock is pinned, so that a render comes out the same every time.
pub fn now_ms() -> u64 {
    if dm_core::time::is_pinned() { 400 } else { CLOCK.with(|c| c.elapsed().as_millis() as u64) }
}

/// Registers an animation tick under `key` (one shared 16 ms timer runs while any is registered).
pub fn animate(key: usize, tick: impl Fn(u64) + 'static) {
    ANIMATIONS.with(|a| {
        let mut list = a.borrow_mut();
        if !list.iter().any(|(k, _)| *k == key) {
            list.push((key, Rc::new(tick)));
        }
    });
    if ANIMATION_TIMER.with(|t| t.get()) == 0 {
        let id = set_timer(16, true, || {
            let now = now_ms();
            let ticks: Vec<Rc<dyn Fn(u64)>> = ANIMATIONS.with(|a| a.borrow().iter().map(|(_, f)| f.clone()).collect());
            for tick in ticks {
                tick(now);
            }
        });
        ANIMATION_TIMER.with(|t| t.set(id));
    }
}

pub fn stop_animation(key: usize) {
    let empty = ANIMATIONS.with(|a| {
        let mut list = a.borrow_mut();
        list.retain(|(k, _)| *k != key);
        list.is_empty()
    });
    if empty {
        let id = ANIMATION_TIMER.with(|t| t.replace(0));
        kill_timer(id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_notch_is_what_the_user_chose() {
        assert_eq!((notches(120, 3, 40, 700), notches(-240, 1, 44, 700)), (120.0, -88.0));
        assert_eq!(notches(-120, WHEEL_PAGESCROLL, 40, 700), -700.0);
        assert_eq!(notches(120, 0, 40, 700), 0.0);
        assert_eq!((0..24).map(|_| notches(-5, 3, 40, 700)).sum::<f32>(), -120.0, "a touchpad's small steps add up to a notch");
        let rest = Remainder::default();
        assert_eq!((0..100).map(|_| rest.take_whole(0.25)).sum::<i32>(), 25);
        assert_eq!((0..100).map(|_| rest.take_whole(-0.75)).sum::<i32>(), -75);
    }
}

//! The main window: navigation rail, header with the page's toolbar, a scrolling content area and
//! the status strip. Created when asked for and destroyed when closed; it never polls (C# MainForm).

pub mod root;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::sync::Arc;

use dm_core::chkdsk::ChkdskOutcome;
use dm_core::chkdsk::service::ChkdskResult;
use dm_core::services::AppServices;
use dm_core::settings::UNSET_POSITION;
use dm_core::strings;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint, RDW_ALLCHILDREN, RDW_ERASE, RDW_INVALIDATE, RedrawWindow};
use windows_sys::Win32::UI::HiDpi::AdjustWindowRectExForDpi;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL, VK_ESCAPE, VK_F5, VK_MENU, VK_OEM_2, VK_OEM_COMMA, VK_SHIFT};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use self::root::ShellRoot;
use crate::kit::control::KitControl;
use crate::kit::toast::ToastPopup;
use crate::pages::{self, Drawer, EventFilter, InAppToast, NavArg, Page, ScanOfferReason};
use crate::ui::theme::{self, Level};
use crate::ui::win::{self, Wnd};

pub const PAGE_ORDER: [&str; 4] = ["Overview", "Events", "Drives", "CheckDisk"];

/// Sent to every window under the main window when the theme changed.
pub const WM_APP_THEME: u32 = WM_APP + 3;

thread_local! {
    static CURRENT: RefCell<Weak<MainWindow>> = const { RefCell::new(Weak::new()) };
}

/// The main window, while it exists.
pub fn current() -> Option<Rc<MainWindow>> {
    CURRENT.with(|c| c.borrow().upgrade())
}

/// Navigation the pages ask the shell for. Every entry point only selects a view.
#[derive(Clone)]
pub struct Nav(Weak<MainWindow>);

impl Nav {
    fn with(&self, action: impl FnOnce(&Rc<MainWindow>)) {
        if let Some(window) = self.0.upgrade() {
            action(&window);
        }
    }

    pub fn show_page(&self, key: &str) {
        self.with(|w| w.show_page(key));
    }

    pub fn show_event(&self, key: &str) {
        self.with(|w| w.go("Events", NavArg::EventKey(key.to_string())));
    }

    pub fn show_events(&self, filter: EventFilter) {
        self.with(|w| w.go("Events", NavArg::Filter(filter)));
    }

    pub fn show_drive(&self, disk_number: i32) {
        self.with(|w| w.go("Drives", NavArg::Disk(disk_number)));
    }

    pub fn show_check_disk(&self, volume: Option<&str>, reason: Option<ScanOfferReason>) {
        self.with(|w| w.go("CheckDisk", NavArg::ScanOffer(volume.map(String::from), reason)));
    }

    pub fn show_settings(&self, section: Option<&str>) {
        self.with(|w| w.show_settings(section));
    }

    pub fn show_toast(&self, toast: InAppToast) {
        self.with(|w| w.show_toast(toast));
    }

    pub fn exit_for_update(&self) {
        crate::app::exit_application();
    }

    /// Registers the undo of the last action whose toast offered it (Ctrl+Z).
    pub fn set_undo(&self, undo: Option<Rc<dyn Fn()>>) {
        self.with(|w| *w.undo.borrow_mut() = undo);
    }

    /// Shows a detail drawer at the window's right edge, below the header (it slides in).
    pub fn show_drawer(&self, drawer: Rc<dyn Drawer>) {
        self.with(|w| w.root().show_drawer(drawer));
    }

    /// Closes the drawer (it slides out).
    pub fn hide_drawer(&self) {
        self.with(|w| w.root().hide_drawer(true));
    }

    /// The window that owns dialogs and menus.
    pub fn window(&self) -> HWND {
        self.0.upgrade().map_or(std::ptr::null_mut(), |w| w.hwnd())
    }

    /// The parent for a page's drawer window (the shell root).
    pub fn drawer_parent(&self) -> HWND {
        self.0.upgrade().map_or(std::ptr::null_mut(), |w| w.root().hwnd())
    }

    /// Scrolls the content so a page rectangle is visible.
    pub fn ensure_visible(&self, top: i32, bottom: i32) {
        self.with(|w| w.root().viewport().ensure_visible(top, bottom));
    }

    pub fn layout_shell(&self) {
        self.with(|w| {
            if let Some(root) = w.root.borrow().as_ref() {
                root.layout_shell();
            }
        });
    }
}

pub struct MainWindow {
    hwnd: Cell<HWND>,
    services: Arc<AppServices>,
    root: RefCell<Option<Rc<ShellRoot>>>,
    pages: RefCell<HashMap<&'static str, Rc<dyn Page>>>,
    current: RefCell<Option<Rc<dyn Page>>>,
    toasts: RefCell<Vec<Rc<ToastPopup>>>,
    maximized_before_minimize: Cell<bool>,
    normal_bounds: Cell<RECT>,
    start_maximized: Cell<bool>,
    last_focus: Cell<HWND>,
    undo: RefCell<Option<Rc<dyn Fn()>>>,
    /// Called once the window is destroyed (the tray remembers the page and may exit).
    pub on_closed: RefCell<Option<Box<dyn Fn(&'static str)>>>,
    /// Whether the window is the active one (read by the services on other threads).
    pub on_activated: RefCell<Option<Box<dyn Fn(bool)>>>,
    me: RefCell<Weak<MainWindow>>,
}

struct WindowHandler(Rc<MainWindow>);

impl MainWindow {
    /// Creates the window, hidden, on `initial_page`. Show it with [`MainWindow::show`].
    pub fn create(services: &Arc<AppServices>, initial_page: &str) -> Rc<MainWindow> {
        Self::build(services, initial_page, None)
    }

    /// A borderless window that is never shown, with a given client size (the render harness).
    pub fn create_offscreen(services: &Arc<AppServices>, initial_page: &str, width: i32, height: i32) -> Rc<MainWindow> {
        Self::build(services, initial_page, Some((width, height)))
    }

    /// Resizes the client area of an off-screen window.
    pub fn set_client_size(&self, width: i32, height: i32) {
        win::set_bounds(self.hwnd(), -30000, -30000, width, height);
        self.layout_root();
    }

    fn build(services: &Arc<AppServices>, initial_page: &str, offscreen: Option<(i32, i32)>) -> Rc<MainWindow> {
        let window = Rc::new(MainWindow {
            hwnd: Cell::new(std::ptr::null_mut()),
            services: services.clone(),
            root: RefCell::new(None),
            pages: RefCell::new(HashMap::new()),
            current: RefCell::new(None),
            toasts: RefCell::new(Vec::new()),
            maximized_before_minimize: Cell::new(false),
            normal_bounds: Cell::new(RECT { left: 0, top: 0, right: 0, bottom: 0 }),
            start_maximized: Cell::new(false),
            last_focus: Cell::new(std::ptr::null_mut()),
            undo: RefCell::new(None),
            on_closed: RefCell::new(None),
            on_activated: RefCell::new(None),
            me: RefCell::new(Weak::new()),
        });
        *window.me.borrow_mut() = Rc::downgrade(&window);
        CURRENT.with(|c| *c.borrow_mut() = Rc::downgrade(&window));
        let title = strings::window_title(&services.updates.current_version().to_string());
        let handler: Rc<dyn Wnd> = Rc::new(WindowHandler(window.clone()));
        let hwnd = match offscreen {
            Some((w, h)) => win::create(win::WINDOW_CLASS, WS_EX_TOOLWINDOW, WS_POPUP | WS_CLIPCHILDREN, std::ptr::null_mut(), -30000, -30000, w, h, &title, handler),
            None => win::create(win::WINDOW_CLASS, 0, WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN, std::ptr::null_mut(), CW_USEDEFAULT, CW_USEDEFAULT, 800, 600, &title, handler),
        };
        window.hwnd.set(hwnd);
        if offscreen.is_none() {
            theme::apply_window_chrome(hwnd);
            window.restore_window_bounds();
        }
        let root = ShellRoot::create(&window, services, hwnd);
        *window.root.borrow_mut() = Some(root);
        window.layout_root();
        crate::app::reset_pending();
        window.show_page(initial_page);
        window
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd.get()
    }

    pub fn nav(&self) -> Nav {
        Nav(self.me.borrow().clone())
    }

    pub fn root(&self) -> Rc<ShellRoot> {
        self.root.borrow().clone().expect("the shell root exists while the window does")
    }

    pub fn current_page_key(&self) -> &'static str {
        self.current.borrow().as_ref().map_or("Overview", |p| p.key())
    }

    pub fn current_page(&self) -> Option<Rc<dyn Page>> {
        self.current.borrow().clone()
    }

    fn dpi(&self) -> u32 {
        theme::dpi_override().unwrap_or_else(|| win::dpi(self.hwnd()))
    }

    fn s(&self, value: i32) -> i32 {
        theme::s(self.dpi(), value)
    }

    /// Shows and activates the window, restoring it when minimized.
    pub fn show(&self) {
        let hwnd = self.hwnd();
        unsafe {
            if IsWindowVisible(hwnd) == 0 {
                ShowWindow(hwnd, if self.start_maximized.replace(false) { SW_SHOWMAXIMIZED } else { SW_SHOW });
            }
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            }
            SetForegroundWindow(hwnd);
        }
    }

    /// Starts closing, as the close button does.
    pub fn close(&self) {
        unsafe { PostMessageW(self.hwnd(), WM_CLOSE, 0, 0) };
    }

    // --- navigation ------------------------------------------------------------------------------

    pub fn show_page(&self, key: &str) {
        let resolved = PAGE_ORDER.iter().chain(["Settings"].iter()).find(|k| k.eq_ignore_ascii_case(key)).copied().unwrap_or("Overview");
        if self.current.borrow().as_ref().is_some_and(|p| p.key() == resolved) {
            return;
        }
        if let Some(old) = self.current.borrow().clone() {
            old.deactivate();
        }
        let root = self.root();
        root.hide_drawer(false);
        let existing = self.pages.borrow().get(resolved).cloned();
        let page = match existing {
            Some(page) => page,
            None => {
                let page = pages::create(resolved, &self.services, &self.nav(), root.viewport().hwnd());
                self.pages.borrow_mut().insert(resolved, page.clone());
                page
            }
        };
        *self.current.borrow_mut() = Some(page.clone());
        root.set_page(page.clone());
        page.activate();
        page.refresh_data(pages::reason::ALL);
        root.update_rail();
    }

    pub fn go(&self, page: &str, argument: NavArg) {
        self.show_page(page);
        if let Some(current) = self.current_page() {
            current.navigate(argument);
        }
    }

    pub fn show_settings(&self, section: Option<&str>) {
        self.go("Settings", NavArg::Settings { section: section.map(String::from), start_update_check: false });
    }

    pub fn show_settings_and_check(&self) {
        self.go("Settings", NavArg::Settings { section: Some("updates".into()), start_update_check: true });
    }

    pub fn show_event(&self, key: &str) {
        self.go("Events", NavArg::EventKey(key.to_string()));
    }

    pub fn show_check_disk(&self, volume: Option<&str>, reason: Option<ScanOfferReason>) {
        self.go("CheckDisk", NavArg::ScanOffer(volume.map(String::from), reason));
    }

    pub fn show_toast(&self, toast: InAppToast) {
        let hwnd = self.hwnd();
        if hwnd.is_null() {
            return;
        }
        let popup = ToastPopup::new(toast.level, &toast.title, toast.text.as_deref(), toast.action_label.as_deref(), toast.action.clone(), self.dpi());
        {
            let me = self.me.borrow().clone();
            let weak = Rc::downgrade(&popup);
            popup.on_finished.set(move || {
                if let Some(window) = me.upgrade() {
                    window.toasts.borrow_mut().retain(|t| !std::ptr::eq(t.as_ref(), weak.as_ptr()));
                    window.place_toasts();
                }
            });
        }
        self.toasts.borrow_mut().insert(0, popup.clone());
        loop {
            let oldest = {
                let mut toasts = self.toasts.borrow_mut();
                if toasts.len() <= 3 { None } else { toasts.pop() }
            };
            match oldest {
                Some(oldest) => oldest.close(),
                None => break,
            }
        }
        popup.start(hwnd);
        self.place_toasts();
    }

    fn place_toasts(&self) {
        let hwnd = self.hwnd();
        if hwnd.is_null() || unsafe { IsIconic(hwnd) } != 0 {
            return;
        }
        let (cw, ch) = win::client_size(hwnd);
        let (left, top) = win::client_to_screen(hwnd, 0, 0);
        let (right, bottom_edge) = (left + cw, top + ch);
        let strip = self.root.borrow().as_ref().is_some_and(|r| r.strip_visible());
        let mut bottom = bottom_edge - self.s(16) - if strip { self.s(36) } else { 0 };
        for toast in self.toasts.borrow().iter() {
            toast.place(right - self.s(16) - self.s(360), bottom - self.s(64));
            bottom -= self.s(64) + self.s(8);
        }
    }

    /// The level and text of a finished run, as the Check Disk result bars word it.
    pub fn check_disk_result_text(result: &ChkdskResult) -> (Level, String) {
        match result.outcome {
            ChkdskOutcome::Clean => (Level::Ok, strings::result_clean(&result.volume)),
            ChkdskOutcome::Problems => (Level::High, strings::result_problems(&result.volume)),
            ChkdskOutcome::Fixed => (Level::Ok, strings::result_fixed(&result.volume)),
            ChkdskOutcome::Scheduled => (Level::Low, strings::result_scheduled(&result.volume)),
            ChkdskOutcome::Cancelled => (Level::Medium, strings::result_cancelled(&result.volume)),
            ChkdskOutcome::Declined => (Level::Medium, strings::ERROR_DECLINED.to_string()),
            _ => (Level::Critical, strings::result_failed(&result.volume, result.error.as_deref().unwrap_or(&result.summary))),
        }
    }

    /// A scan the user started finished while the window had the focus.
    pub fn on_watched_scan_finished(&self, result: &ChkdskResult) {
        if win::contains_focus(self.hwnd()) {
            let (level, text) = Self::check_disk_result_text(result);
            self.show_toast(InAppToast::new(Some(level), &strings::scan_finished_toast(&result.volume), Some(&text)));
        }
    }

    // --- refresh -----------------------------------------------------------------------------------

    /// Refreshes what changed (the app collects reasons and calls this 100 ms after the first).
    pub fn refresh(&self, reasons: u32) {
        if reasons == 0 {
            return;
        }
        let root = self.root();
        root.update_rail();
        root.update_strip();
        if let Some(page) = self.current_page() {
            page.refresh_data(reasons);
        }
        self.place_toasts();
    }

    /// The theme changed: native parts follow it and everything repaints.
    pub fn on_theme_changed(&self) {
        let hwnd = self.hwnd();
        theme::apply_window_chrome(hwnd);
        unsafe extern "system" fn notify(child: HWND, _: LPARAM) -> i32 {
            unsafe { SendMessageW(child, WM_APP_THEME, 0, 0) };
            1
        }
        unsafe {
            EnumChildWindows(hwnd, Some(notify), 0);
            RedrawWindow(hwnd, std::ptr::null(), std::ptr::null_mut(), RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN);
        }
        for toast in self.toasts.borrow().iter() {
            crate::kit::popups::render(toast.as_ref());
        }
    }

    // --- keys --------------------------------------------------------------------------------------

    /// The window's shortcuts, before the focused control sees the key. True when handled.
    pub fn process_key(&self, msg: &MSG) -> bool {
        if msg.message != WM_KEYDOWN && msg.message != WM_SYSKEYDOWN {
            return false;
        }
        let hwnd = self.hwnd();
        if msg.hwnd != hwnd && unsafe { IsChild(hwnd, msg.hwnd) } == 0 {
            return false;
        }
        let key = msg.wParam as u16;
        let down = |vk: u16| unsafe { GetKeyState(vk as i32) } < 0;
        let (ctrl, shift, alt) = (down(VK_CONTROL), down(VK_SHIFT), down(VK_MENU));
        if alt {
            return false;
        }
        let text_box = focused_is_edit();
        if let Some(page) = self.current_page() {
            let page_hwnd = page.base().kit.hwnd();
            let focused = win::focused();
            let inside = !focused.is_null() && (focused == page_hwnd || unsafe { IsChild(page_hwnd, focused) } != 0);
            if inside && page.process_key(key, ctrl, shift) {
                return true;
            }
        }
        match (ctrl, shift, key) {
            (true, false, k) if (0x31..=0x34).contains(&k) => {
                self.show_page(PAGE_ORDER[(k - 0x31) as usize]);
                true
            }
            (true, false, VK_OEM_COMMA) => {
                self.show_page("Settings");
                true
            }
            (false, false, VK_F5) => {
                self.services.monitor.reload();
                self.services.drives.refresh_async();
                true
            }
            (true, false, 0x46) => self.current_page().is_some_and(|p| p.focus_search()),
            (false, false, VK_OEM_2) if !text_box => self.current_page().is_some_and(|p| p.focus_search()),
            (true, false, 0x5A) if !text_box => {
                let undo = self.undo.borrow_mut().take();
                match undo {
                    Some(undo) => {
                        undo();
                        true
                    }
                    None => false,
                }
            }
            (false, false, VK_ESCAPE) => self.current_page().is_some_and(|p| p.handle_escape()),
            _ => false,
        }
    }

    // --- bounds ------------------------------------------------------------------------------------

    fn min_track_size(&self) -> (i32, i32) {
        let dpi = self.dpi();
        let mut rect = RECT { left: 0, top: 0, right: theme::s(dpi, 960), bottom: theme::s(dpi, 600) };
        unsafe { AdjustWindowRectExForDpi(&mut rect, WS_OVERLAPPEDWINDOW, 0, 0, dpi) };
        (rect.right - rect.left, rect.bottom - rect.top)
    }

    fn restore_window_bounds(&self) {
        // Saved bounds are device pixels of the whole window; the first run uses the default client size.
        let hwnd = self.hwnd();
        let (min_w, min_h) = (self.s(960), self.s(600));
        let (width, height, left, top, maximized) = {
            let s = self.services.settings();
            (s.window_width.max(min_w), s.window_height.max(min_h), s.window_left, s.window_top, s.window_maximized)
        };
        if left != UNSET_POSITION && top != UNSET_POSITION {
            let bounds = RECT { left, top, right: left + width, bottom: top + height };
            if is_title_bar_on_screen(bounds) {
                win::set_bounds(hwnd, left, top, width, height);
                self.normal_bounds.set(bounds);
                self.start_maximized.set(maximized);
                return;
            }
        }
        let dpi = self.dpi();
        let mut outer = RECT { left: 0, top: 0, right: theme::s(dpi, 1280), bottom: theme::s(dpi, 800) };
        unsafe { AdjustWindowRectExForDpi(&mut outer, WS_OVERLAPPEDWINDOW, 0, 0, dpi) };
        let area = unsafe {
            let monitor = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
            let mut info: MONITORINFO = std::mem::zeroed();
            info.cbSize = size_of::<MONITORINFO>() as u32;
            if GetMonitorInfoW(monitor, &mut info) != 0 { info.rcWork } else { RECT { left: 0, top: 0, right: 1920, bottom: 1040 } }
        };
        let (aw, ah) = (area.right - area.left, area.bottom - area.top);
        let (w, h) = ((outer.right - outer.left).min(aw), (outer.bottom - outer.top).min(ah));
        let (x, y) = (area.left + (aw - w) / 2, area.top + (ah - h) / 2);
        win::set_bounds(hwnd, x, y, w, h);
        self.normal_bounds.set(RECT { left: x, top: y, right: x + w, bottom: y + h });
    }

    fn save_window_bounds(&self) {
        let hwnd = self.hwnd();
        let (iconic, zoomed) = unsafe { (IsIconic(hwnd) != 0, IsZoomed(hwnd) != 0) };
        let bounds = if !iconic && !zoomed { window_rect(hwnd) } else { self.normal_bounds.get() };
        {
            let mut s = self.services.settings_mut();
            s.window_left = bounds.left;
            s.window_top = bounds.top;
            s.window_width = bounds.right - bounds.left;
            s.window_height = bounds.bottom - bounds.top;
            s.window_maximized = zoomed || (iconic && self.maximized_before_minimize.get());
            s.last_page = self.current_page_key().to_string();
        }
        if !self.services.demo_mode {
            self.services.settings().try_save();
        }
    }

    fn layout_root(&self) {
        if let Some(root) = self.root.borrow().as_ref() {
            let (w, h) = win::client_size(self.hwnd());
            root.kit().set_bounds(0, 0, w, h);
        }
    }

    fn on_closing(&self) {
        self.save_window_bounds();
        if let Some(page) = self.current_page() {
            page.deactivate();
        }
        for toast in self.toasts.borrow_mut().drain(..) {
            toast.close();
        }
    }
}

fn window_rect(hwnd: HWND) -> RECT {
    let mut rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    unsafe { GetWindowRect(hwnd, &mut rect) };
    rect
}

fn focused_is_edit() -> bool {
    let focused = win::focused();
    if focused.is_null() {
        return false;
    }
    let mut class = [0u16; 16];
    let length = unsafe { GetClassNameW(focused, class.as_mut_ptr(), class.len() as i32) } as usize;
    String::from_utf16_lossy(&class[..length]).eq_ignore_ascii_case("Edit")
}

/// The window is restored only if a usable part of its title bar is on some screen.
fn is_title_bar_on_screen(bounds: RECT) -> bool {
    let title_bar = RECT { left: bounds.left + 40, top: bounds.top, right: bounds.left + 40 + (bounds.right - bounds.left - 160).max(1), bottom: bounds.top + 32 };
    struct Search {
        title_bar: RECT,
        found: bool,
    }
    unsafe extern "system" fn visit(monitor: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> i32 {
        let search = unsafe { &mut *(data as *mut Search) };
        let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
        info.cbSize = size_of::<MONITORINFO>() as u32;
        if unsafe { GetMonitorInfoW(monitor, &mut info) } != 0 {
            let (a, b) = (info.rcWork, search.title_bar);
            if a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom {
                search.found = true;
                return 0;
            }
        }
        1
    }
    let mut search = Search { title_bar, found: false };
    unsafe { EnumDisplayMonitors(std::ptr::null_mut(), std::ptr::null(), Some(visit), &mut search as *mut Search as LPARAM) };
    search.found
}

impl Wnd for WindowHandler {
    fn message(&self, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        let window = &self.0;
        match msg {
            WM_ERASEBKGND => Some(1),
            WM_SIZE => {
                let state = wparam as u32;
                if state == SIZE_RESTORED || state == SIZE_MAXIMIZED {
                    window.maximized_before_minimize.set(state == SIZE_MAXIMIZED);
                }
                if state == SIZE_RESTORED && unsafe { IsZoomed(hwnd) } == 0 {
                    window.normal_bounds.set(window_rect(hwnd));
                }
                if state != SIZE_MINIMIZED {
                    window.layout_root();
                    window.place_toasts();
                }
                Some(0)
            }
            WM_MOVE => {
                if unsafe { IsZoomed(hwnd) == 0 && IsIconic(hwnd) == 0 } {
                    window.normal_bounds.set(window_rect(hwnd));
                }
                window.place_toasts();
                Some(0)
            }
            WM_GETMINMAXINFO => {
                if !window.hwnd().is_null() {
                    let info = unsafe { &mut *(lparam as *mut MINMAXINFO) };
                    let (w, h) = window.min_track_size();
                    info.ptMinTrackSize = POINT { x: w, y: h };
                }
                Some(0)
            }
            WM_DPICHANGED => {
                let suggested = unsafe { &*(lparam as *const RECT) };
                win::set_bounds(hwnd, suggested.left, suggested.top, suggested.right - suggested.left, suggested.bottom - suggested.top);
                window.layout_root();
                if let Some(root) = window.root.borrow().as_ref() {
                    root.layout_shell();
                }
                Some(0)
            }
            WM_ACTIVATE => {
                let active = win::loword(wparam) != WA_INACTIVE as i32;
                if let Some(callback) = window.on_activated.borrow().as_ref() {
                    callback(active);
                }
                if !active {
                    let focused = win::focused();
                    if !focused.is_null() && unsafe { IsChild(hwnd, focused) } != 0 {
                        window.last_focus.set(focused);
                    }
                    // Hover belongs to the active window only.
                    for child in win::children(hwnd) {
                        if let Some(handler) = win::handler(child) {
                            handler.clear_hover();
                        }
                    }
                }
                None
            }
            WM_SETFOCUS => {
                // Focus goes back to the control that had it when the window was deactivated.
                let last = window.last_focus.replace(std::ptr::null_mut());
                if !last.is_null() && unsafe { IsWindow(last) != 0 && IsChild(hwnd, last) != 0 } && win::is_visible(last) {
                    win::focus(last);
                }
                Some(0)
            }
            WM_CLOSE => {
                window.on_closing();
                win::destroy(hwnd);
                Some(0)
            }
            WM_DESTROY => {
                let page = window.current_page_key();
                for page in window.pages.borrow().values() {
                    page.deactivate();
                }
                if let Some(callback) = window.on_activated.borrow().as_ref() {
                    callback(false);
                }
                CURRENT.with(|c| *c.borrow_mut() = Weak::new());
                let closed = window.on_closed.borrow_mut().take();
                if let Some(closed) = closed {
                    win::defer(move || closed(page));
                }
                Some(0)
            }
            WM_NCDESTROY => {
                // Break the cycles: the pages and the root hold the window weakly, the window them strongly.
                window.pages.borrow_mut().clear();
                *window.current.borrow_mut() = None;
                *window.root.borrow_mut() = None;
                *window.undo.borrow_mut() = None;
                None
            }
            _ => None,
        }
    }
}

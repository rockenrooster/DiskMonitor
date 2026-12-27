//! Normal mode: single instance, the tray application and the message loop (C# Program.cs and
//! TrayApp.cs). The process is a tray application that sometimes has a window; the window is
//! created when asked for and destroyed when closed, so the idle process holds only the services.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use dm_core::events::Tier;
use dm_core::notify::links::{self, LinkTarget};
use dm_core::notify::shell as shell_registration;
use dm_core::services::AppServices;
use dm_core::win::strip_prefix_ignore_case;
use dm_core::{cli, errlog, ipc, paths, priority, startup, strings, time};
use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM, LRESULT, POINT, SetLastError, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromPoint};
use windows_sys::Win32::System::Ioctl::GUID_DEVINTERFACE_DISK;
use windows_sys::Win32::System::Shutdown::{ShutdownBlockReasonCreate, ShutdownBlockReasonDestroy};
use windows_sys::Win32::System::Threading::{CreateMutexW, OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_SHIFT, VK_TAB};
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::kit::control::{self, observe_input};
use crate::kit::menu::{KitMenu, MenuEntry};
use crate::pages::{ScanOfferReason, reason};
use crate::shell::{self, MainWindow};
use crate::ui::icon_art::{self, TrayBadge};
use crate::ui::icons::IconName;
use crate::ui::{theme, win};

const MUTEX_NAME: &str = "Local\\DiskMonitor.SingleInstance";
const FIRST_UPDATE_CHECK_MS: u32 = 30_000;
const UPDATE_INTERVAL_MS: u32 = 24 * 60 * 60 * 1000;
/// After a check that did not get through: at sign-in the network is often not there yet.
const UPDATE_RETRY_MS: u32 = 60 * 60 * 1000;
/// Windows announces one drive in several steps, and a new one needs a moment before it answers.
const DEVICES_SETTLE_MS: u32 = 3_000;
/// The taskbar may not be there yet: at sign-in, or while Explorer starts again.
const TRAY_RETRY_MS: u32 = 2_000;
const TRAY_RETRIES: u32 = 30;
const WM_APP_TRAY: u32 = WM_APP + 20;
const TRAY_ID: u32 = 1;

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// The command to deliver: a diskmonitor: link, exit, simulate, tray, or show.
pub fn command_for(args: &[String]) -> String {
    let prefix = format!("{}:", paths::PROTOCOL_SCHEME);
    if let Some(link) = args.iter().find(|a| strip_prefix_ignore_case(a, &prefix).is_some()) {
        return link.clone();
    }
    if cli::has(args, "--exit") {
        return "exit".into();
    }
    if let Some(kind) = cli::value(args, "--simulate") {
        return format!("simulate {kind}");
    }
    if cli::has(args, startup::TRAY_SWITCH) { "tray".into() } else { "show".into() }
}

/// Runs the app: hands the command to a running instance, or becomes the instance.
pub fn run(args: &[String]) -> i32 {
    let command = command_for(args);
    let name = wide(&format!("{MUTEX_NAME}{}", paths::instance_suffix()));
    unsafe { SetLastError(0) };
    let mutex: HANDLE = unsafe { CreateMutexW(std::ptr::null(), 1, name.as_ptr()) };
    let error = unsafe { GetLastError() };
    // An elevated instance owns it when access is denied (no handle): that counts as already running.
    let owned = !mutex.is_null() && error != ERROR_ALREADY_EXISTS;
    if !owned {
        unsafe { AllowSetForegroundWindow(ASFW_ANY) };
        if !mutex.is_null() {
            unsafe { CloseHandle(mutex) };
        }
        let sent = ipc::send(&command, 3000);
        if command == "exit"
            && let Some(process_id) = sent.filter(|&id| id != 0)
        {
            // The uninstaller deletes the program right after this: return once the instance is gone.
            unsafe {
                let process = OpenProcess(PROCESS_SYNCHRONIZE, 0, process_id);
                if !process.is_null() {
                    WaitForSingleObject(process, 15_000);
                    CloseHandle(process);
                }
            }
        }
        return if sent.is_some() { 0 } else { 1 };
    }
    if command == "exit" {
        unsafe { CloseHandle(mutex) };
        return 0;
    }
    init_ui();
    let app = TrayApp::new(cli::has(args, "--dev"));
    APP.with(|a| *a.borrow_mut() = Some(app.clone()));
    app.handle_command(&command);
    message_loop();
    APP.with(|a| *a.borrow_mut() = None);
    unsafe { CloseHandle(mutex) };
    0
}

/// GDI+, the window classes (with the exe's icon) and the UI thread's message window.
pub fn init_ui() {
    crate::ui::gdip::startup();
    let load = |metric| unsafe {
        let size = GetSystemMetrics(metric);
        LoadImageW(win::instance(), 1 as windows_sys::core::PCWSTR, IMAGE_ICON, size, size, LR_DEFAULTCOLOR) as HICON
    };
    win::init(load(SM_CXICON), load(SM_CXSMICON));
}

/// The UI thread's message loop: keyboard cues, the window's shortcuts and Tab.
pub fn message_loop() {
    let mut msg: MSG = unsafe { std::mem::zeroed() };
    while unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) } > 0 {
        observe_input(&msg);
        if let Some(main) = shell::current() {
            if main.process_key(&msg) {
                continue;
            }
            if msg.message == WM_KEYDOWN && msg.wParam as u16 == VK_TAB {
                let hwnd = main.hwnd();
                if msg.hwnd == hwnd || unsafe { IsChild(hwnd, msg.hwnd) } != 0 {
                    control::tab(hwnd, unsafe { GetKeyState(VK_SHIFT as i32) } < 0);
                    continue;
                }
            }
        }
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

// --- change notifications ------------------------------------------------------------------------------

static PENDING: AtomicU32 = AtomicU32::new(0);
static TRAY_DIRTY: AtomicBool = AtomicBool::new(false);
const TRAY_REASONS: u32 = reason::EVENTS | reason::DRIVES | reason::MONITOR | reason::SNOOZE | reason::UPDATES;

/// Something the UI shows changed (any thread). The window refreshes 100 ms after the first change,
/// the tray icon 250 ms after; both take every change that arrived in between.
pub fn changed(reasons: u32) {
    if PENDING.fetch_or(reasons, Ordering::AcqRel) == 0 {
        win::post(|| {
            win::set_timer(100, false, || {
                let reasons = PENDING.swap(0, Ordering::AcqRel);
                if let Some(main) = shell::current() {
                    main.refresh(reasons);
                }
            });
        });
    }
    if reasons & TRAY_REASONS != 0 && !TRAY_DIRTY.swap(true, Ordering::AcqRel) {
        win::post(|| {
            win::set_timer(250, false, || {
                TRAY_DIRTY.store(false, Ordering::Release);
                with_app(|app| app.update_tray());
            });
        });
    }
}

/// A new window refreshes everything itself.
pub fn reset_pending() {
    PENDING.store(0, Ordering::Release);
}

/// Hooks the services' change notifications to the UI.
pub fn wire(services: &Arc<AppServices>) {
    services.events.on_changed(|| changed(reason::EVENTS));
    services.drives.on_updated(|| changed(reason::DRIVES));
    services.monitor.on_status_changed(|| changed(reason::MONITOR));
    services.chkdsk.on_changed(|| changed(reason::CHKDSK));
    services.chkdsk.on_completed(|_| {
        changed(reason::CHKDSK);
        win::post(|| with_app(|app| app.release_shutdown()));
    });
    services.updates.set_status_callback(|| changed(reason::UPDATES));
    services.notifier.on_snooze_changed(|| changed(reason::SNOOZE));
    services.on_settings_changed(|| changed(reason::SETTINGS));
    services.on_watched_scan_finished(|result| {
        if let Some(main) = shell::current() {
            main.on_watched_scan_finished(&result);
        }
    });
}

/// The theme changed (Windows or the Settings page): everything follows it.
pub fn theme_changed() {
    if let Some(main) = shell::current() {
        main.on_theme_changed();
    }
}

thread_local! {
    static APP: RefCell<Option<Rc<TrayApp>>> = const { RefCell::new(None) };
}

fn with_app(action: impl FnOnce(&Rc<TrayApp>)) {
    let app = APP.with(|a| a.borrow().clone());
    if let Some(app) = app {
        action(&app);
    }
}

/// Exits the app (the tray menu, or before an update installs).
pub fn exit_application() {
    with_app(|app| app.exit_application());
}

/// Shows the main window (creating it), then runs `then` on it.
pub fn show_main_window(then: impl FnOnce(&Rc<MainWindow>) + 'static) {
    with_app(|app| app.show_main_window(then));
}

// --- the tray app --------------------------------------------------------------------------------------

pub struct TrayApp {
    services: Arc<AppServices>,
    sink: Cell<HWND>,
    dev: bool,
    logged_verbs: RefCell<HashSet<String>>,
    update_timer: Cell<usize>,
    /// Fires when the current snooze runs out: nothing else happens at that moment.
    snooze_timer: Cell<usize>,
    ipc: RefCell<Option<ipc::Listener>>,
    last_page: RefCell<String>,
    window_active: Arc<AtomicBool>,
    exiting: Cell<bool>,
    /// Windows was given a reason not to shut down (a repair at work).
    holds_shutdown: Cell<bool>,
    /// The registration that has Windows announce disks to the sink window.
    disk_notices: Cell<HDEVNOTIFY>,
    /// Runs since a disk or volume came or went last; its end reads the drives again.
    devices_timer: Cell<usize>,
    /// Runs until the next attempt to add the tray icon, and how many there were.
    tray_timer: Cell<usize>,
    tray_tries: Cell<u32>,
    tray_icon: Cell<HICON>,
    shown_badge: Cell<Option<TrayBadge>>,
    tray_text: RefCell<String>,
    balloon_opens_events: Cell<bool>,
    taskbar_created: u32,
}

struct SinkHandler;

impl TrayApp {
    fn new(dev: bool) -> Rc<TrayApp> {
        let services = AppServices::new(Arc::new(|job| win::post(job)), false);
        theme::apply(&services.settings().theme);
        wire(&services);
        let app = Rc::new(TrayApp {
            services: services.clone(),
            sink: Cell::new(std::ptr::null_mut()),
            dev,
            logged_verbs: RefCell::new(HashSet::new()),
            update_timer: Cell::new(0),
            snooze_timer: Cell::new(0),
            ipc: RefCell::new(None),
            last_page: RefCell::new(services.settings().last_page.clone()),
            window_active: Arc::new(AtomicBool::new(false)),
            exiting: Cell::new(false),
            holds_shutdown: Cell::new(false),
            disk_notices: Cell::new(std::ptr::null_mut()),
            devices_timer: Cell::new(0),
            tray_timer: Cell::new(0),
            tray_tries: Cell::new(0),
            tray_icon: Cell::new(std::ptr::null_mut()),
            shown_badge: Cell::new(None),
            tray_text: RefCell::new(String::new()),
            balloon_opens_events: Cell::new(false),
            taskbar_created: unsafe { RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()) },
        });
        // A window that is never shown: a top-level window for the tray icon and session messages,
        // so sign-out and the installer can close the app.
        let sink = win::create(win::WINDOW_CLASS, WS_EX_TOOLWINDOW, WS_POPUP, std::ptr::null_mut(), -32000, -32000, 1, 1, "Disk Monitor", Rc::new(SinkHandler));
        app.sink.set(sink);
        app.disk_notices.set(register_disk_notices(sink));
        shell_registration::ensure(&|path| icon_art::save_png(path, 256));
        startup::refresh(services.settings().start_minimized);
        app.add_tray_icon();
        services.notifier.set_balloon_fallback(|title, body, tier| {
            let mut shown = false;
            with_app(|app| shown = app.show_balloon(title, body, tier));
            shown
        });
        {
            let active = app.window_active.clone();
            services.set_window_active_probe(move || active.load(Ordering::Relaxed));
        }
        *app.ipc.borrow_mut() = Some(ipc::listen(|message| {
            win::post(move || with_app(|app| app.handle_command(&message)));
        }));
        services.start();
        let first = win::set_timer(FIRST_UPDATE_CHECK_MS, false, || {
            with_app(|app| {
                let services = app.services.clone();
                std::thread::spawn(move || services.updates.clean_folder());
                app.on_update_timer();
            });
        });
        app.update_timer.set(first);
        app
    }

    pub fn show_main_window(&self, then: impl FnOnce(&Rc<MainWindow>) + 'static) {
        if self.exiting.get() {
            return;
        }
        let main = match shell::current() {
            Some(main) => main,
            None => {
                priority::window_open(true);
                let main = MainWindow::create(&self.services, &self.last_page.borrow());
                let active = self.window_active.clone();
                *main.on_activated.borrow_mut() = Some(Box::new(move |value| active.store(value, Ordering::Relaxed)));
                *main.on_closed.borrow_mut() = Some(Box::new(|page| with_app(|app| app.on_main_closed(page))));
                main
            }
        };
        main.show();
        then(&main);
    }

    pub fn exit_application(&self) {
        if self.exiting.replace(true) {
            return;
        }
        if let Some(main) = shell::current() {
            unsafe { SendMessageW(main.hwnd(), WM_CLOSE, 0, 0) };
        }
        self.delete_tray_icon();
        let icon = self.tray_icon.replace(std::ptr::null_mut());
        if !icon.is_null() {
            unsafe { DestroyIcon(icon) };
        }
        self.ipc.borrow_mut().take();
        win::kill_timer(self.update_timer.replace(0));
        win::kill_timer(self.snooze_timer.replace(0));
        win::kill_timer(self.devices_timer.replace(0));
        win::kill_timer(self.tray_timer.replace(0));
        unsafe { UnregisterDeviceNotification(self.disk_notices.replace(std::ptr::null_mut())) };
        self.services.shutdown();
        win::destroy(self.sink.get());
        unsafe { PostQuitMessage(0) };
    }

    /// A disk or volume came or went: the drives are read again once it has been quiet for a moment.
    fn on_devices_changed(&self) {
        if self.exiting.get() {
            return;
        }
        let timer = win::set_timer(DEVICES_SETTLE_MS, false, || with_app(|app| app.services.drives.refresh_async()));
        win::kill_timer(self.devices_timer.replace(timer));
    }

    /// While a repair changes a volume, asks Windows to wait and tells the user why. True when it must.
    fn hold_shutdown(&self) -> bool {
        let Some(volume) = self.services.chkdsk.repairing_volume() else {
            return false;
        };
        unsafe { ShutdownBlockReasonCreate(self.sink.get(), wide(&strings::shutdown_blocked(&volume)).as_ptr()) };
        self.holds_shutdown.set(true);
        true
    }

    /// A run ended: nothing stands in the way of a shutdown any more.
    fn release_shutdown(&self) {
        if self.holds_shutdown.replace(false) {
            unsafe { ShutdownBlockReasonDestroy(self.sink.get()) };
        }
    }

    /// Handles a command from the first launch, a second launch or a toast. Never panics outward.
    pub fn handle_command(&self, raw: &str) {
        let command = raw.trim();
        if command.eq_ignore_ascii_case("exit") {
            self.exit_application();
            return;
        }
        if command.eq_ignore_ascii_case("tray") {
            return;
        }
        if let Some(kind) = strip_prefix_ignore_case(command, "simulate ") {
            if self.dev {
                self.services.inject_test_event(kind.trim());
            }
            return;
        }
        if strip_prefix_ignore_case(command, &format!("{}:", paths::PROTOCOL_SCHEME)).is_none() {
            if !command.is_empty() && !command.eq_ignore_ascii_case("show") {
                self.log_unknown(command);
            }
            self.show_main_window(|_| {});
            return;
        }
        match links::resolve(Some(command)) {
            LinkTarget::Page(page) => self.show_main_window(move |w| w.show_page(page)),
            LinkTarget::Event(key) => self.show_main_window(move |w| w.show_event(&key)),
            LinkTarget::ScanOffer(volume) => {
                let drives = self.services.drives.current();
                // When the link starts the app, the drives are not read yet: Check Disk waits for them.
                if drives.taken_utc.is_min() || drives.find_volume(Some(&volume)).is_some() {
                    let reason = ScanOfferReason { reported_utc: self.latest_scan_reason(&volume) };
                    self.show_main_window(move |w| w.show_check_disk(Some(&volume), Some(reason)));
                } else {
                    self.show_main_window(|w| w.show_page("CheckDisk"));
                }
            }
            LinkTarget::Show => {
                if let Some(parsed) = links::try_parse(Some(command))
                    && !parsed.verb.eq_ignore_ascii_case("show")
                {
                    self.log_unknown(&parsed.verb);
                }
                self.show_main_window(|_| {});
            }
        }
    }

    fn latest_scan_reason(&self, volume: &str) -> Option<time::UtcTime> {
        self.services.events.snapshot().iter().find(|e| e.suggest_scan && e.volume.as_deref().is_some_and(|v| v.eq_ignore_ascii_case(volume))).map(|e| e.time_utc)
    }

    fn log_unknown(&self, verb: &str) {
        let key: String = verb.chars().take(40).collect();
        let mut logged = self.logged_verbs.borrow_mut();
        if logged.len() < 50 && logged.insert(key.to_ascii_lowercase()) {
            errlog::write("Command", &format!("Unknown command: {key}"));
        }
    }

    fn on_main_closed(&self, page: &'static str) {
        *self.last_page.borrow_mut() = page.to_string();
        self.window_active.store(false, Ordering::Relaxed);
        if self.exiting.get() {
            return;
        }
        if shell::current().is_none() {
            // Unless it was opened again meanwhile.
            control::release_paint_memory();
            priority::window_open(false);
        }
        if !self.services.settings().close_to_tray {
            self.exit_application();
            return;
        }
        if !self.services.state.read(|s| s.tray_hint_shown) {
            self.balloon_opens_events.set(false);
            self.balloon(strings::TRAY_HINT_TITLE, strings::TRAY_HINT_TEXT, NIIF_INFO);
            self.services.state.update(|s| s.tray_hint_shown = true);
        }
    }

    // --- tray icon -------------------------------------------------------------------------------------

    fn icon_data(&self) -> NOTIFYICONDATAW {
        let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        data.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        data.hWnd = self.sink.get();
        data.uID = TRAY_ID;
        data
    }

    /// Adds the icon: at the start, and when Explorer has started again.
    fn add_tray_icon(&self) {
        self.tray_tries.set(0);
        self.try_add_tray_icon();
        self.update_tray();
    }

    /// False when the taskbar did not take the icon; another attempt is planned then.
    fn try_add_tray_icon(&self) -> bool {
        win::kill_timer(self.tray_timer.replace(0));
        let mut data = self.icon_data();
        data.uFlags = NIF_MESSAGE;
        data.uCallbackMessage = WM_APP_TRAY;
        // An attempt that timed out can have worked after all: then the icon is there to be changed.
        let added = unsafe { Shell_NotifyIconW(NIM_ADD, &data) != 0 || Shell_NotifyIconW(NIM_MODIFY, &data) != 0 };
        if added {
            self.tray_tries.set(0);
            self.shown_badge.set(None);
            self.tray_text.borrow_mut().clear();
        } else {
            self.retry_tray_icon();
        }
        added
    }

    fn retry_tray_icon(&self) {
        let tries = self.tray_tries.get();
        if tries >= TRAY_RETRIES || self.tray_timer.get() != 0 {
            return;
        }
        self.tray_tries.set(tries + 1);
        self.tray_timer.set(win::set_timer(TRAY_RETRY_MS, false, || {
            with_app(|app| {
                if app.try_add_tray_icon() {
                    app.update_tray();
                }
            });
        }));
    }

    fn delete_tray_icon(&self) {
        let data = self.icon_data();
        unsafe { Shell_NotifyIconW(NIM_DELETE, &data) };
    }

    pub fn update_tray(&self) {
        if self.exiting.get() {
            return;
        }
        self.arm_snooze_timer();
        let (badge, tooltip) = self.tray_state();
        let text: String = tooltip.chars().take(127).collect();
        let mut data = self.icon_data();
        if *self.tray_text.borrow() != text {
            let units: Vec<u16> = text.encode_utf16().take(127).collect();
            data.szTip[..units.len()].copy_from_slice(&units);
            data.uFlags |= NIF_TIP | NIF_SHOWTIP;
            *self.tray_text.borrow_mut() = text;
        }
        let mut previous = None;
        if self.shown_badge.get() != Some(badge) || self.tray_icon.get().is_null() {
            let size = unsafe { GetSystemMetrics(SM_CXSMICON) };
            let next = icon_art::tray_icon(size, badge);
            previous = Some(self.tray_icon.replace(next));
            data.hIcon = next;
            data.uFlags |= NIF_ICON;
            self.shown_badge.set(Some(badge));
        }
        if data.uFlags != 0 && unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) } == 0 {
            self.retry_tray_icon(); // the icon is gone, or was never there
        }
        if let Some(previous) = previous.filter(|p| !p.is_null()) {
            unsafe { DestroyIcon(previous) };
        }
    }

    /// Refreshes the icon and the window half a second after the current snooze ends.
    fn arm_snooze_timer(&self) {
        win::kill_timer(self.snooze_timer.replace(0));
        let left = self.services.notifier.snooze_until_utc().seconds_since(time::now());
        if left > 0.0 {
            // The longest a timer runs; one that ends early arms the next.
            let ms = ((left + 0.5) * 1000.0).min(0x7FFF_FFFF as f64) as u32;
            self.snooze_timer.set(win::set_timer(ms, false, || changed(reason::SNOOZE)));
        }
    }

    /// The first matching row of the tray table.
    fn tray_state(&self) -> (TrayBadge, String) {
        let services = &self.services;
        if services.notifier.is_snoozed() {
            return (TrayBadge::Snoozed, strings::tray_snoozed(services.notifier.snooze_until_utc()));
        }
        let unread = services.events.unread();
        if let Some(highest) = unread.highest() {
            let badge = match highest {
                Tier::Critical => TrayBadge::Critical,
                Tier::High => TrayBadge::High,
                Tier::Medium => TrayBadge::Medium,
                Tier::Low => TrayBadge::Low,
            };
            return (badge, strings::tray_unread(unread.total(), unread.critical));
        }
        let drives = services.drives.current();
        let worst = drives.disks.iter().map(|d| d.health).max().unwrap_or_default();
        match worst {
            dm_core::drives::HealthStatus::Bad => return (TrayBadge::Critical, strings::TRAY_FAILING.into()),
            dm_core::drives::HealthStatus::Caution => return (TrayBadge::Medium, strings::TRAY_ATTENTION.into()),
            _ => {}
        }
        if services.monitor.last_error().is_some() {
            return (TrayBadge::High, strings::TRAY_LIMITED.into());
        }
        (TrayBadge::Ok, strings::TRAY_ALL_CLEAR.into())
    }

    fn show_tray_menu(&self) {
        let services = self.services.clone();
        let unread = services.events.unread();
        let snoozed = services.notifier.is_snoozed();
        let update = services.updates.last_result();
        let tomorrow = time::now().to_local().date().add_days(1).add_ticks(8 * 3_600 * 10_000_000).to_utc();
        let s1 = services.clone();
        let s2 = services.clone();
        let s3 = services.clone();
        let s4 = services.clone();
        let s5 = services.clone();
        let mut entries = vec![
            MenuEntry::item(strings::MENU_OPEN, || show_main_window(|_| {})).icon(IconName::Dashboard).strong(true),
            MenuEntry::separator(),
            MenuEntry::item(&if unread.total() > 0 { strings::menu_unread(unread.total(), unread.critical) } else { strings::MENU_NO_UNREAD.to_string() }, || {}).enabled(false),
            MenuEntry::item(strings::MENU_MARK_ALL_READ, move || s1.events.mark_all_read()).icon(IconName::Check).enabled(unread.total() > 0),
            MenuEntry::separator(),
            MenuEntry::item(strings::MENU_SNOOZE, || {}).icon(IconName::BellOff).submenu(vec![
                MenuEntry::item(strings::SNOOZE_HOUR, move || s2.notifier.snooze(Some(3600.0))),
                MenuEntry::item(strings::SNOOZE_FOUR_HOURS, move || s3.notifier.snooze(Some(4.0 * 3600.0))),
                MenuEntry::item(strings::SNOOZE_TOMORROW, move || s4.notifier.snooze_until(tomorrow)),
                MenuEntry::separator(),
                MenuEntry::item(strings::MENU_RESUME, move || s5.notifier.snooze(None)).enabled(snoozed),
            ]),
            MenuEntry::item(strings::MENU_CHECK_DISK, || show_main_window(|w| w.show_page("CheckDisk"))).icon(IconName::Scans),
            MenuEntry::separator(),
        ];
        match update.filter(|u| u.can_download) {
            Some(update) => {
                let version = update.latest_version_text.trim_start_matches(['v', 'V']).to_string();
                entries.push(MenuEntry::item(&strings::menu_install(&version), || show_main_window(|w| w.show_settings(Some("updates")))).icon(IconName::Download));
            }
            None => entries.push(MenuEntry::item(strings::MENU_CHECK_UPDATES, || show_main_window(|w| w.show_settings_and_check())).icon(IconName::Update)),
        }
        entries.push(MenuEntry::separator());
        entries.push(MenuEntry::item(strings::MENU_EXIT, exit_application).icon(IconName::Close));
        let (x, y) = win::cursor_pos();
        KitMenu::show_at(entries, x, y, dpi_at(x, y), std::ptr::null_mut(), true);
    }

    fn balloon(&self, title: &str, body: &str, flags: u32) {
        let mut data = self.icon_data();
        data.uFlags = NIF_INFO;
        let title: Vec<u16> = title.encode_utf16().take(63).collect();
        data.szInfoTitle[..title.len()].copy_from_slice(&title);
        let body: Vec<u16> = if body.is_empty() { vec![b' ' as u16] } else { body.encode_utf16().take(255).collect() };
        data.szInfo[..body.len()].copy_from_slice(&body);
        data.Anonymous.uTimeout = 8000;
        data.dwInfoFlags = flags;
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
    }

    fn show_balloon(&self, title: &str, body: &str, tier: Option<Tier>) -> bool {
        if self.exiting.get() {
            return false;
        }
        self.balloon_opens_events.set(true);
        let flags = match tier {
            Some(Tier::Critical | Tier::High) => NIIF_ERROR,
            Some(Tier::Medium) => NIIF_WARNING,
            _ => NIIF_INFO,
        };
        self.balloon(title, body, flags);
        true
    }

    fn on_tray_message(&self, event: u32) {
        match event {
            WM_LBUTTONUP | WM_LBUTTONDBLCLK => self.show_main_window(|_| {}),
            WM_RBUTTONUP => self.show_tray_menu(),
            NIN_BALLOONUSERCLICK => {
                if self.balloon_opens_events.get() {
                    self.show_main_window(|w| w.show_page("Events"));
                }
            }
            _ => {}
        }
    }

    // --- updates -----------------------------------------------------------------------------------------

    fn on_update_timer(&self) {
        if self.exiting.get() {
            return;
        }
        self.plan_update_check(UPDATE_INTERVAL_MS); // unless the check below fails
        if !self.services.settings().auto_check_updates {
            return;
        }
        let services = self.services.clone();
        std::thread::Builder::new()
            .name("update-check".into())
            .spawn(move || {
                let Some(result) = services.updates.check(true) else {
                    return;
                };
                if result.failed {
                    win::post(|| with_app(|app| app.plan_update_check(UPDATE_RETRY_MS)));
                }
                let version = result.latest_version_text.clone();
                if result.can_download && services.state.read(|s| s.update_notice_version.clone()).as_deref() != Some(version.as_str()) {
                    services.state.update(|s| s.update_notice_version = Some(version.clone()));
                    services.notifier.notify_update_available(version.trim_start_matches(['v', 'V']));
                }
            })
            .ok();
    }

    fn plan_update_check(&self, ms: u32) {
        if !self.exiting.get() {
            let timer = win::set_timer(ms, false, || with_app(|app| app.on_update_timer()));
            win::kill_timer(self.update_timer.replace(timer));
        }
    }
}

/// Asks Windows to tell a window about every disk that comes or goes. It announces volumes unasked.
fn register_disk_notices(window: HWND) -> HDEVNOTIFY {
    let filter = DEV_BROADCAST_DEVICEINTERFACE_W {
        dbcc_size: size_of::<DEV_BROADCAST_DEVICEINTERFACE_W>() as u32,
        dbcc_devicetype: DBT_DEVTYP_DEVICEINTERFACE,
        dbcc_classguid: GUID_DEVINTERFACE_DISK,
        ..Default::default()
    };
    unsafe { RegisterDeviceNotificationW(window, (&raw const filter).cast(), DEVICE_NOTIFY_WINDOW_HANDLE) }
}

/// Whether a WM_DEVICECHANGE says that a disk or a volume came or went.
fn is_drive_change(wparam: WPARAM, lparam: LPARAM) -> bool {
    matches!(wparam as u32, DBT_DEVICEARRIVAL | DBT_DEVICEREMOVECOMPLETE)
        && lparam != 0
        && matches!(unsafe { (*(lparam as *const DEV_BROADCAST_HDR)).dbch_devicetype }, DBT_DEVTYP_DEVICEINTERFACE | DBT_DEVTYP_VOLUME)
}

fn dpi_at(x: i32, y: i32) -> u32 {
    let monitor = unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST) };
    let (mut dx, mut dy) = (96u32, 96u32);
    if unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) } == 0 { dx } else { 96 }
}

impl win::Wnd for SinkHandler {
    fn message(&self, _hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_APP_TRAY => {
                with_app(|app| app.on_tray_message(win::loword(lparam as usize) as u32));
                Some(0)
            }
            WM_QUERYENDSESSION => {
                let mut holds = false;
                with_app(|app| holds = app.hold_shutdown());
                Some(if holds { 0 } else { 1 })
            }
            WM_ENDSESSION => {
                if wparam != 0 {
                    exit_application();
                }
                Some(0)
            }
            WM_POWERBROADCAST => {
                if wparam as u32 == PBT_APMRESUMEAUTOMATIC {
                    with_app(|app| app.services.on_resume());
                    // Timers do not count the time asleep, so the snooze may have run out meanwhile:
                    // this updates the window and the tray, which arms its timer again.
                    changed(reason::SNOOZE);
                }
                Some(1)
            }
            WM_DEVICECHANGE => {
                if is_drive_change(wparam, lparam) {
                    with_app(|app| app.on_devices_changed());
                }
                None
            }
            WM_SETTINGCHANGE | WM_SYSCOLORCHANGE | WM_THEMECHANGED => {
                if theme::refresh_from_system() {
                    theme_changed();
                }
                None
            }
            WM_DISPLAYCHANGE | WM_DPICHANGED => {
                with_app(|app| {
                    app.shown_badge.set(None);
                    app.update_tray();
                });
                Some(0)
            }
            WM_CLOSE => Some(0),
            _ => {
                let created = APP.with(|a| a.borrow().as_ref().map(|app| app.taskbar_created));
                if created == Some(msg) && msg != 0 {
                    with_app(|app| app.add_tray_icon());
                    return Some(0);
                }
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_drives_that_come_or_go_count() {
        let change = |event: u32, device_type: u32| {
            let header = DEV_BROADCAST_HDR { dbch_size: size_of::<DEV_BROADCAST_HDR>() as u32, dbch_devicetype: device_type, dbch_reserved: 0 };
            is_drive_change(event as WPARAM, &raw const header as LPARAM)
        };
        assert!(change(DBT_DEVICEARRIVAL, DBT_DEVTYP_DEVICEINTERFACE) && change(DBT_DEVICEREMOVECOMPLETE, DBT_DEVTYP_DEVICEINTERFACE));
        assert!(change(DBT_DEVICEARRIVAL, DBT_DEVTYP_VOLUME) && change(DBT_DEVICEREMOVECOMPLETE, DBT_DEVTYP_VOLUME));
        assert!(!change(DBT_DEVICEARRIVAL, DBT_DEVTYP_PORT) && !change(DBT_DEVICEQUERYREMOVE, DBT_DEVTYP_VOLUME));
        assert!(!is_drive_change(DBT_DEVNODES_CHANGED as WPARAM, 0) && !is_drive_change(DBT_DEVICEARRIVAL as WPARAM, 0));
    }

    #[test]
    fn commands_from_any_command_line() {
        let command = |args: &[&str]| command_for(&args.iter().map(|a| a.to_string()).collect::<Vec<_>>());
        assert_eq!(command(&["DiskMonitor:open?page=Events"]), "DiskMonitor:open?page=Events");
        assert_eq!(command(&["--exit"]), "exit");
        assert_eq!(command(&["--simulate", "critical"]), "simulate critical");
        assert_eq!(command(&["--tray"]), "tray");
        // Text whose bytes 9 and 12 lie inside a character.
        assert_eq!(command(&["ab山田太郎", "C:\\Users\\山田太郎\\メモ.txt"]), "show");
    }
}

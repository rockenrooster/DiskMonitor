//! Pages and what they share: refresh reasons, navigation arguments, the page base, the detail
//! drawer and the target card (C# PageBase.cs and PageParts.cs).

pub mod check_disk;
pub mod drives;
pub mod event_drawer;
pub mod events;
pub mod overview;
pub mod settings;

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

use dm_core::events::Tier;
use dm_core::services::AppServices;
use dm_core::settings::{MAX_DRAWER_WIDTH, MIN_DRAWER_WIDTH};
use dm_core::strings;
use dm_core::time::UtcTime;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_LEFT, VK_RETURN, VK_RIGHT, VK_SPACE, VK_UP};
use windows_sys::Win32::UI::WindowsAndMessaging::IDC_SIZEWE;

use crate::kit::buttons::{Button, Handler};
use crate::kit::control::{self, Kit, KitControl, keyboard_cues};
use crate::kit::popups;
use crate::kit::surfaces;
use crate::shell::Nav;
use crate::ui::draw;
use crate::ui::gdip::{Graphics, RectF};
use crate::ui::theme::{FontRole, Level};
use crate::ui::win;

/// What changed since a page last refreshed. Pages rebuild only what the bits name.
pub mod reason {
    pub const EVENTS: u32 = 1;
    pub const DRIVES: u32 = 2;
    pub const MONITOR: u32 = 4;
    pub const CHKDSK: u32 = 8;
    pub const UPDATES: u32 = 16;
    pub const SETTINGS: u32 = 32;
    pub const SNOOZE: u32 = 64;
    pub const ALL: u32 = 127;
}

/// Filters the Events page can be opened with.
#[derive(Clone, Default)]
pub struct EventFilter {
    pub tiers: Option<HashSet<Tier>>,
    pub disk_number: Option<i32>,
    pub unread_only: bool,
}

/// An in-app toast: a result of something the user did while watching.
#[derive(Clone)]
pub struct InAppToast {
    pub level: Option<Level>,
    pub title: String,
    pub text: Option<String>,
    pub action_label: Option<String>,
    pub action: Option<Rc<dyn Fn()>>,
}

impl InAppToast {
    pub fn new(level: Option<Level>, title: &str, text: Option<&str>) -> InAppToast {
        InAppToast { level, title: title.to_string(), text: text.map(String::from), action_label: None, action: None }
    }

    pub fn with_action(mut self, label: &str, action: impl Fn() + 'static) -> InAppToast {
        self.action_label = Some(label.to_string());
        self.action = Some(Rc::new(action));
        self
    }
}

/// Why Check Disk was opened with a volume: the time Windows reported damage on it, when known.
#[derive(Clone, Copy, Default)]
pub struct ScanOfferReason {
    pub reported_utc: Option<UtcTime>,
}

/// Navigation arguments handed to [`Page::navigate`].
#[derive(Clone)]
pub enum NavArg {
    EventKey(String),
    Filter(EventFilter),
    Disk(i32),
    ScanOffer(Option<String>, Option<ScanOfferReason>),
    Settings { section: Option<String>, start_update_check: bool },
}

/// What every page holds: the services, the navigator and the viewport's scroll offset.
pub struct PageBase {
    pub kit: Kit,
    pub services: Arc<AppServices>,
    pub nav: Nav,
    /// The scroll offset the viewport shows; pages that keep an element in view use it.
    pub viewport_scroll: Cell<i32>,
}

impl PageBase {
    pub fn new(services: &Arc<AppServices>, nav: &Nav) -> PageBase {
        PageBase { kit: Kit::new(), services: services.clone(), nav: nav.clone(), viewport_scroll: Cell::new(0) }
    }

    /// Asks the shell to lay the page out again (its height changed).
    pub fn request_layout(&self) {
        self.nav.layout_shell();
    }
}

/// A page: created on first visit, kept until the window closes. The shell gives it the content
/// area and places its toolbar in the header. Painting never reads services; `refresh_data` does.
pub trait Page {
    fn base(&self) -> &PageBase;
    fn key(&self) -> &'static str;
    fn title(&self) -> String;
    /// Buttons for the shell header, right to left in reading order.
    fn toolbar(&self) -> Vec<Rc<Button>> {
        Vec::new()
    }
    /// Lays children out within the content area; returns the content height.
    fn arrange(&self, width: i32, viewport_height: i32) -> i32;
    fn activate(&self) {}
    /// The page is hidden: stop every timer.
    fn deactivate(&self) {}
    fn refresh_data(&self, _reasons: u32) {}
    /// Focuses the page's search or filter box (Ctrl+F or /); false when it has none.
    fn focus_search(&self) -> bool {
        false
    }
    /// Handles Esc at page level.
    fn handle_escape(&self) -> bool {
        false
    }
    /// Applies a navigation argument after the page is shown.
    fn navigate(&self, _argument: NavArg) {}
    /// The page's own shortcuts, while the focus is inside it (before the window's). True when handled.
    fn process_key(&self, _vk: u16, _ctrl: bool, _shift: bool) -> bool {
        false
    }
}

pub fn title_for(key: &str) -> &'static str {
    match key {
        "Events" => strings::PAGE_EVENTS,
        "Drives" => strings::PAGE_DRIVES,
        "CheckDisk" => strings::PAGE_CHECK_DISK,
        "Settings" => strings::PAGE_SETTINGS,
        _ => strings::PAGE_OVERVIEW,
    }
}

/// Creates a page's window (hidden) under `parent`, the shell's viewport.
pub fn create(key: &'static str, services: &Arc<AppServices>, nav: &Nav, parent: HWND) -> Rc<dyn Page> {
    match key {
        "Overview" => overview::OverviewPage::create(services, nav, parent),
        "Drives" => drives::DrivesPage::create(services, nav, parent),
        "Events" => events::EventsPage::create(services, nav, parent),
        "CheckDisk" => check_disk::CheckDiskPage::create(services, nav, parent),
        "Settings" => settings::SettingsPage::create(services, nav, parent),
        _ => PlaceholderPage::create(services, nav, key, parent),
    }
}

/// Opens a link, setting or folder through the shell, at normal priority (the user sees it).
pub fn open(target: &str) {
    try_open(target);
}

/// Like [`open`]; false when nothing opened.
pub fn try_open(target: &str) -> bool {
    let result = dm_core::priority::normal(|| dm_core::win::shell::shell_execute(target, None, None));
    if let Err(error) = &result {
        dm_core::errlog::write("Open", &error.to_string());
    }
    result.is_ok()
}

/// Repaints a window and everything inside it (C#'s Invalidate(true)).
pub fn invalidate_all(hwnd: HWND) {
    use windows_sys::Win32::Graphics::Gdi::{RDW_ALLCHILDREN, RDW_INVALIDATE, RedrawWindow};
    if !hwnd.is_null() {
        unsafe { RedrawWindow(hwnd, std::ptr::null(), std::ptr::null_mut(), RDW_INVALIDATE | RDW_ALLCHILDREN) };
    }
}

/// A page that is not built yet: shows its title and a line saying so.
pub struct PlaceholderPage {
    base: PageBase,
    key: &'static str,
}

impl PlaceholderPage {
    pub fn create(services: &Arc<AppServices>, nav: &Nav, key: &'static str, parent: HWND) -> Rc<dyn Page> {
        let page = Rc::new(PlaceholderPage { base: PageBase::new(services, nav), key });
        control::create_hidden(&page, parent);
        page
    }
}

impl KitControl for PlaceholderPage {
    fn kit(&self) -> &Kit {
        &self.base.kit
    }

    fn paint(&self, g: &mut Graphics) {
        let k = &self.base.kit;
        draw::text(g, strings::PLACEHOLDER_PAGE, &k.font(FontRole::Body), 0.0, k.sf(16.0), k.t().text2);
    }

    fn on_child_layout(&self) {
        self.base.request_layout();
    }
}

impl Page for PlaceholderPage {
    fn base(&self) -> &PageBase {
        &self.base
    }

    fn key(&self) -> &'static str {
        self.key
    }

    fn title(&self) -> String {
        title_for(self.key).to_string()
    }

    fn arrange(&self, _width: i32, viewport_height: i32) -> i32 {
        viewport_height
    }
}

// --- the detail drawer -------------------------------------------------------------------------------

/// A detail drawer: Surface, a 1 px Stroke line on its left and top edges, resizable by dragging
/// its left edge between 360 and 640 px (the width is remembered by its owner).
pub struct DrawerBase {
    pub kit: Kit,
    /// Logical width (360 to 640).
    pub logical_width: Cell<i32>,
    resizing: Cell<bool>,
    resize_start_x: Cell<i32>,
    resize_start_width: Cell<i32>,
    /// When a resize drag ends, with the new logical width.
    pub on_width_committed: RefCell<Option<Rc<dyn Fn(i32)>>>,
    /// During a resize drag, so the shell lays out again.
    pub on_width_changing: Handler,
}

impl DrawerBase {
    pub fn new() -> DrawerBase {
        let kit = Kit::new();
        kit.set_backdrop(control::surface);
        DrawerBase {
            kit,
            logical_width: Cell::new(440),
            resizing: Cell::new(false),
            resize_start_x: Cell::new(0),
            resize_start_width: Cell::new(0),
            on_width_committed: RefCell::new(None),
            on_width_changing: Handler::default(),
        }
    }

    /// The two edge lines; the drawer paints its content after.
    pub fn paint_frame(&self, g: &mut Graphics) {
        let k = &self.kit;
        let t = k.t();
        let line = k.sf(0.5);
        draw::line(g, t.stroke, k.sc(), line, 0.0, line, k.height() as f32);
        draw::line(g, t.stroke, k.sc(), 0.0, line, k.width() as f32, line);
    }

    /// True while a resize drag is under way (the drawer ignores the move otherwise).
    pub fn mouse_move(&self) -> bool {
        if !self.resizing.get() {
            return false;
        }
        let (x, _) = win::cursor_pos();
        let delta = (self.resize_start_x.get() - x) * 96 / (self.kit.dpi() as i32).max(96);
        let next = (self.resize_start_width.get() + delta).clamp(MIN_DRAWER_WIDTH, MAX_DRAWER_WIDTH);
        if next != self.logical_width.get() {
            self.logical_width.set(next);
            self.on_width_changing.fire();
        }
        true
    }

    pub fn mouse_down(&self, x: i32) -> bool {
        if x < self.kit.s(5) {
            self.resizing.set(true);
            self.resize_start_x.set(win::cursor_pos().0);
            self.resize_start_width.set(self.logical_width.get());
            return true;
        }
        false
    }

    pub fn mouse_up(&self) {
        if self.resizing.replace(false) {
            let callback = self.on_width_committed.borrow().clone();
            if let Some(callback) = callback {
                callback(self.logical_width.get());
            }
        }
    }

    pub fn cursor(&self, x: i32) -> Option<windows_sys::core::PCWSTR> {
        (x < self.kit.s(5) || self.resizing.get()).then_some(IDC_SIZEWE)
    }
}

impl Default for DrawerBase {
    fn default() -> Self {
        Self::new()
    }
}

/// A drawer the shell can show.
pub trait Drawer {
    fn drawer(&self) -> &DrawerBase;
}

// --- the target card ---------------------------------------------------------------------------------

/// A clickable region inside a painted card: bounds, what it does, and its tooltip and name.
#[derive(Clone)]
pub struct CardTarget {
    pub bounds: RectF,
    pub run: Rc<dyn Fn()>,
    pub name: String,
    pub tooltip: Option<String>,
    pub row: bool,
}

impl CardTarget {
    pub fn new(bounds: RectF, name: &str, run: impl Fn() + 'static) -> CardTarget {
        CardTarget { bounds, run: Rc::new(run), name: name.to_string(), tooltip: None, row: true }
    }

    pub fn tooltip(mut self, tooltip: Option<&str>) -> CardTarget {
        self.tooltip = tooltip.map(String::from);
        self
    }

    pub fn not_row(mut self) -> CardTarget {
        self.row = false;
        self
    }
}

type CardPainter = Rc<dyn Fn(&mut Graphics, &TargetCard)>;

/// A card whose content is painted by its page and whose clickable parts are targets registered
/// while painting. The pointer highlights a row target; arrow keys move between targets and Enter
/// runs one. A card with a whole-card action acts as one button (hover: StrokeStrong; tiles also Hover).
pub struct TargetCard {
    kit: Kit,
    pub title: RefCell<Option<String>>,
    /// Stat tiles take the Hover fill on hover, not only the border.
    pub is_tile: Cell<bool>,
    targets: RefCell<Vec<CardTarget>>,
    hover: Cell<i32>,
    focus: Cell<i32>,
    pointer: Cell<Option<(i32, i32)>>,
    painter: RefCell<Option<CardPainter>>,
    whole: RefCell<Option<Rc<dyn Fn()>>>,
    /// Handles a key before the card's own target navigation; returns true when it handled it.
    pub key_override: RefCell<Option<Rc<dyn Fn(u32) -> bool>>>,
}

impl TargetCard {
    pub fn new() -> Rc<TargetCard> {
        let card = Rc::new(TargetCard {
            kit: Kit::interactive(),
            title: RefCell::new(None),
            is_tile: Cell::new(false),
            targets: RefCell::new(Vec::new()),
            hover: Cell::new(-1),
            focus: Cell::new(-1),
            pointer: Cell::new(None),
            painter: RefCell::new(None),
            whole: RefCell::new(None),
            key_override: RefCell::new(None),
        });
        card.kit.set_tab_stop(false);
        card
    }

    /// Paints the card's content; call [`TargetCard::add_target`] for each clickable part.
    pub fn set_painter(&self, painter: impl Fn(&mut Graphics, &TargetCard) + 'static) {
        *self.painter.borrow_mut() = Some(Rc::new(painter));
    }

    /// When set, the whole card is one button.
    pub fn set_whole_card_action(&self, action: Option<Rc<dyn Fn()>>) {
        let clickable = action.is_some();
        *self.whole.borrow_mut() = action;
        self.kit.set_tab_stop(clickable);
    }

    pub fn has_whole_card_action(&self) -> bool {
        self.whole.borrow().is_some()
    }

    pub fn set_title(&self, title: Option<&str>) {
        *self.title.borrow_mut() = title.map(String::from);
        self.kit.invalidate();
    }

    /// The colour behind the card's content (tiles take the Hover fill on hover).
    pub fn surface_color(&self) -> crate::ui::gdip::Color {
        let t = self.kit.t();
        if self.has_whole_card_action() && self.kit.show_hover() && self.is_tile.get() { t.hover } else { t.surface }
    }

    /// Where the pointer is over the card, or `None`; painters use it for row hover.
    pub fn pointer_location(&self) -> Option<(i32, i32)> {
        self.pointer.get()
    }

    pub fn focus_target(&self) -> i32 {
        if self.kit.focused() && keyboard_cues() { self.focus.get() } else { -1 }
    }

    pub fn add_target(&self, target: CardTarget) {
        self.targets.borrow_mut().push(target);
    }

    /// Puts the keyboard focus on a target.
    pub fn set_focus_target(&self, index: i32) {
        self.focus.set(index);
    }

    pub fn set_keyboard_targets(&self, enabled: bool) {
        self.kit.set_tab_stop(enabled || self.has_whole_card_action());
    }

    pub fn target_count(&self) -> usize {
        self.targets.borrow().len()
    }

    pub fn kit_ref(&self) -> &Kit {
        &self.kit
    }

    fn index_at(&self, x: i32, y: i32) -> i32 {
        let targets = self.targets.borrow();
        for i in (0..targets.len()).rev() {
            if targets[i].bounds.contains(x as f32, y as f32) {
                return i as i32;
            }
        }
        -1
    }

    fn run(&self, index: i32) {
        let run = self.targets.borrow().get(index as usize).map(|t| t.run.clone());
        if let Some(run) = run {
            run();
        }
    }
}

impl KitControl for TargetCard {
    fn accessible_role(&self) -> Option<u32> {
        Some(if self.has_whole_card_action() { crate::ui::access::role::PUSH_BUTTON } else { crate::ui::access::role::GROUPING })
    }

    fn accessible_name(&self) -> String {
        let name = self.kit.accessible_name();
        if name.is_empty() { self.title.borrow().clone().unwrap_or_default() } else { name }
    }

    fn accessible_value(&self) -> Option<String> {
        let focus = self.focus.get();
        if focus < 0 {
            return None;
        }
        self.targets.borrow().get(focus as usize).map(|t| t.name.clone())
    }

    fn kit(&self) -> &Kit {
        &self.kit
    }

    fn paint(&self, g: &mut Graphics) {
        let dpi = self.kit.dpi();
        let whole = self.has_whole_card_action();
        surfaces::card(g, self.kit.client(), self.title.borrow().as_deref(), dpi, whole && self.kit.show_hover(), self.is_tile.get());
        self.targets.borrow_mut().clear();
        let painter = self.painter.borrow().clone();
        if let Some(painter) = painter {
            painter(g, self);
        }
        let focus = self.focus_target();
        if !whole && focus >= 0 {
            let bounds = self.targets.borrow().get(focus as usize).map(|t| t.bounds);
            if let Some(bounds) = bounds {
                let sf3 = self.kit.sf(3.0);
                g.prepare_shapes();
                draw::focus_ring(g, bounds.inflate(-sf3, -sf3), self.kit.sf(4.0), dpi);
            }
        }
        if whole && self.kit.show_focus() {
            let sf3 = self.kit.sf(3.0);
            draw::focus_ring(g, self.kit.client().inflate(-sf3, -sf3), self.kit.sf(5.0), dpi);
        }
    }

    fn on_click(&self) {
        let whole = self.whole.borrow().clone();
        if let Some(whole) = whole {
            whole();
            return;
        }
        let (x, y) = self.kit.click_point();
        let index = self.index_at(x, y);
        if index >= 0 {
            self.run(index);
        }
    }

    fn on_mouse_move(&self, x: i32, y: i32) {
        self.pointer.set(Some((x, y)));
        let index = self.index_at(x, y);
        if index != self.hover.get() {
            self.hover.set(index);
            popups::hide_tooltip(self.kit.hwnd());
            self.kit.reset_hover();
            self.kit.invalidate();
        }
    }

    fn on_mouse_leave(&self) {
        self.hover.set(-1);
        self.pointer.set(None);
        self.kit.invalidate();
    }

    fn hover_text(&self) -> Option<String> {
        let hover = self.hover.get();
        if hover < 0 {
            return None;
        }
        self.targets.borrow().get(hover as usize).and_then(|t| t.tooltip.clone())
    }

    fn on_key_down(&self, vk: u32) -> bool {
        let key_override = self.key_override.borrow().clone();
        if key_override.is_some_and(|f| f(vk)) {
            return true;
        }
        let count = self.targets.borrow().len() as i32;
        if self.has_whole_card_action() || count == 0 {
            return false;
        }
        let vk = vk as u16;
        if vk == VK_UP || vk == VK_LEFT {
            self.focus.set((self.focus.get() - 1).max(0));
            self.kit.invalidate();
            self.kit.notify_access(false);
            true
        } else if vk == VK_DOWN || vk == VK_RIGHT {
            self.focus.set((self.focus.get() + 1).min(count - 1));
            self.kit.invalidate();
            self.kit.notify_access(false);
            true
        } else if (vk == VK_RETURN || vk == VK_SPACE) && self.focus.get() >= 0 && self.focus.get() < count {
            self.run(self.focus.get());
            true
        } else {
            false
        }
    }

    fn on_focus_changed(&self, focused: bool) {
        if focused && self.focus.get() < 0 && !self.targets.borrow().is_empty() {
            self.focus.set(0);
        }
    }

    fn activates_on_keys(&self) -> bool {
        self.has_whole_card_action()
    }

    fn focus_ring_visible(&self) -> bool {
        false
    }
}

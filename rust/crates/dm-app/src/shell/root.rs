//! The window's client area: the navigation rail, the header with the page title and toolbar, the
//! scrolling content area and the status strip (C# ShellRoot.cs).

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::Arc;

use dm_core::chkdsk::service::ChkdskService;
use dm_core::events::Tier;
use dm_core::services::AppServices;
use dm_core::{format, strings};
use windows_sys::Win32::Foundation::{HWND, RECT};

use super::MainWindow;
use crate::kit::buttons::{Button, ButtonVariant, Handler};
use crate::kit::control::{self, Kit, KitControl};
use crate::kit::dialog::{DialogButton, KitDialog};
use crate::kit::{badges, graphics, lists};
use crate::pages::{Drawer, Page};
use crate::ui::gdip::{Graphics, RectF};
use crate::ui::icons::IconName;
use crate::ui::theme::{self, FontRole, Level};
use crate::ui::{draw, icon_art, win};

pub struct ShellRoot {
    kit: Kit,
    window: Weak<MainWindow>,
    services: Arc<AppServices>,
    nav: Vec<Rc<NavItem>>,
    update: Rc<NavItem>,
    settings: Rc<NavItem>,
    viewport: Rc<PageViewport>,
    stop: Rc<Button>,
    toolbar: RefCell<Vec<Rc<Button>>>,
    page: RefCell<Option<Rc<dyn Page>>>,
    drawer: RefCell<Option<Rc<dyn Drawer>>>,
    drawer_shown: Cell<f32>,
    drawer_animation_start: Cell<u64>,
    drawer_opening: Cell<bool>,
    strip_visible: Cell<bool>,
    animating: Cell<bool>,
    strip_text: RefCell<String>,
    strip_percent: Cell<Option<i32>>,
    strip_opens_check_disk: Cell<bool>,
    me: RefCell<Weak<ShellRoot>>,
}

impl ShellRoot {
    pub fn create(window: &Rc<MainWindow>, services: &Arc<AppServices>, parent: HWND) -> Rc<ShellRoot> {
        let stop = Button::new(strings::BUTTON_STOP, ButtonVariant::Subtle);
        stop.set_compact(true);
        let root = Rc::new(ShellRoot {
            kit: Kit::new(),
            window: Rc::downgrade(window),
            services: services.clone(),
            nav: vec![
                NavItem::new("Overview", strings::PAGE_OVERVIEW, IconName::Dashboard, false),
                NavItem::new("Events", strings::PAGE_EVENTS, IconName::Issues, false),
                NavItem::new("Drives", strings::PAGE_DRIVES, IconName::Drive, false),
                NavItem::new("CheckDisk", strings::PAGE_CHECK_DISK, IconName::Scans, false),
            ],
            update: NavItem::new("Update", strings::NAV_UPDATE_AVAILABLE, IconName::Update, true),
            settings: NavItem::new("Settings", strings::PAGE_SETTINGS, IconName::Settings, false),
            viewport: PageViewport::new(),
            stop,
            toolbar: RefCell::new(Vec::new()),
            page: RefCell::new(None),
            drawer: RefCell::new(None),
            drawer_shown: Cell::new(0.0),
            drawer_animation_start: Cell::new(0),
            drawer_opening: Cell::new(false),
            strip_visible: Cell::new(false),
            animating: Cell::new(false),
            strip_text: RefCell::new(String::new()),
            strip_percent: Cell::new(None),
            strip_opens_check_disk: Cell::new(false),
            me: RefCell::new(Weak::new()),
        });
        *root.me.borrow_mut() = Rc::downgrade(&root);
        let (w, h) = win::client_size(parent);
        let hwnd = control::create(&root, parent, 0, 0, w, h);
        for item in root.nav.iter().chain([&root.update, &root.settings]) {
            control::create(item, hwnd, 0, 0, 0, 0);
            let window = root.window.clone();
            let key = item.key;
            item.on_click.set(move || {
                if let Some(window) = window.upgrade() {
                    if key == "Update" {
                        window.show_settings(Some("updates"));
                    } else {
                        window.show_page(key);
                    }
                }
            });
        }
        root.update.kit.set_visible(false);
        control::create(&root.viewport, hwnd, 0, 0, 0, 0);
        root.stop.kit().set_backdrop(control::surface);
        control::create_hidden(&root.stop, hwnd);
        {
            let window = root.window.clone();
            let services = services.clone();
            root.stop.on_click.set(move || {
                if let Some(window) = window.upgrade() {
                    confirm_stop(window.hwnd(), &services.chkdsk);
                }
            });
        }
        root
    }

    pub fn hwnd(&self) -> HWND {
        self.kit.hwnd()
    }

    pub fn viewport(&self) -> &Rc<PageViewport> {
        &self.viewport
    }

    pub fn strip_visible(&self) -> bool {
        self.strip_visible.get()
    }

    fn collapsed(&self) -> bool {
        self.kit.width() < self.kit.s(1100)
    }

    fn rail_width(&self) -> i32 {
        self.kit.s(if self.collapsed() { 56 } else { 200 })
    }

    fn key(&self) -> usize {
        self as *const ShellRoot as usize
    }

    pub fn set_page(&self, page: Rc<dyn Page>) {
        for old in self.toolbar.borrow_mut().drain(..) {
            old.kit().set_visible(false);
        }
        let toolbar = page.toolbar();
        for button in &toolbar {
            button.kit().set_backdrop(control::bg);
            if button.kit().is_created() {
                button.kit().set_visible(true);
            } else {
                control::create(button, self.hwnd(), 0, 0, 0, 0);
            }
        }
        *self.toolbar.borrow_mut() = toolbar;
        *self.page.borrow_mut() = Some(page.clone());
        self.viewport.set_page(page);
        self.layout_shell();
    }

    pub fn layout_shell(&self) {
        self.on_layout();
        self.kit.invalidate();
    }

    /// Shows a drawer at the right edge; it slides in over 120 ms (ease-out cubic).
    pub fn show_drawer(&self, drawer: Rc<dyn Drawer>) {
        let same = self.drawer.borrow().as_ref().is_some_and(|d| Rc::ptr_eq(d, &drawer));
        if !same {
            if let Some(old) = self.drawer.borrow().as_ref() {
                old.drawer().kit.set_visible(false);
            }
            let me = self.me.borrow().clone();
            drawer.drawer().on_width_changing.set(move || {
                if let Some(root) = me.upgrade() {
                    root.on_layout();
                }
            });
            win::bring_to_front(drawer.drawer().kit.hwnd());
            *self.drawer.borrow_mut() = Some(drawer.clone());
            self.drawer_shown.set(0.0);
        }
        drawer.drawer().kit.set_visible(true);
        self.start_drawer_animation(true);
    }

    /// Closes the drawer; it slides out over 100 ms.
    pub fn hide_drawer(&self, animate: bool) {
        let visible = self.drawer.borrow().as_ref().is_some_and(|d| d.drawer().kit.visible());
        if !visible {
            return;
        }
        if !animate || !theme::animations_enabled() {
            self.finish_hide();
            return;
        }
        self.start_drawer_animation(false);
    }

    fn start_drawer_animation(&self, opening: bool) {
        self.drawer_opening.set(opening);
        if !theme::animations_enabled() {
            self.drawer_shown.set(if opening { 1.0 } else { 0.0 });
            if !opening {
                self.finish_hide();
            }
            self.on_layout();
            return;
        }
        self.drawer_animation_start.set(win::now_ms());
        let me = self.me.borrow().clone();
        win::animate(self.key() + 1, move |now| {
            if let Some(root) = me.upgrade() {
                root.on_drawer_tick(now);
            }
        });
    }

    fn on_drawer_tick(&self, now: u64) {
        let duration = if self.drawer_opening.get() { 120.0 } else { 100.0 };
        let t = (now.saturating_sub(self.drawer_animation_start.get()) as f32 / duration).clamp(0.0, 1.0);
        let eased = 1.0 - (1.0 - t).powi(3);
        self.drawer_shown.set(if self.drawer_opening.get() { eased } else { 1.0 - eased });
        if t >= 1.0 {
            win::stop_animation(self.key() + 1);
            if !self.drawer_opening.get() {
                self.finish_hide();
                return;
            }
        }
        self.on_layout();
    }

    fn finish_hide(&self) {
        win::stop_animation(self.key() + 1);
        if let Some(drawer) = self.drawer.borrow().as_ref() {
            drawer.drawer().kit.set_visible(false);
            self.drawer_shown.set(0.0);
        }
        self.on_layout();
        self.kit.invalidate();
    }

    /// Badges, the scan indicator and the update item, from current state.
    pub fn update_rail(&self) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let current = window.current_page_key();
        for item in self.nav.iter().chain([&self.settings]) {
            item.set_selected(item.key == current);
        }
        let unread = self.services.events.unread();
        let count = unread.critical + unread.high + unread.medium;
        let worst = if unread.critical > 0 {
            Some(Tier::Critical)
        } else if unread.high > 0 {
            Some(Tier::High)
        } else if unread.medium > 0 {
            Some(Tier::Medium)
        } else {
            None
        };
        let badge = match count {
            0 => None,
            c if c > 999 => Some(strings::BADGE_OVERFLOW.to_string()),
            c => Some(format::number(c)),
        };
        self.nav[1].set_badge(badge, worst);
        self.nav[3].set_busy(self.services.chkdsk.is_running());
        let update = self.services.updates.last_result().is_some_and(|r| r.can_download);
        if self.update.kit.visible() != update {
            self.update.kit.set_visible(update);
            self.on_layout();
        }
        win::invalidate_rect(self.hwnd(), RECT { left: 0, top: 0, right: self.rail_width(), bottom: self.kit.height() });
    }

    /// The status strip: shown only while a CHKDSK run is active or history is loading.
    pub fn update_strip(&self) {
        let narrow = self.collapsed();
        let chkdsk = &self.services.chkdsk;
        let mut stop = false;
        self.strip_percent.set(None);
        self.strip_opens_check_disk.set(false);
        let running_volume = if chkdsk.is_running() { chkdsk.running_volume() } else { None };
        let visible = if let Some(volume) = running_volume {
            self.strip_opens_check_disk.set(true);
            if chkdsk.is_waiting_for_approval() {
                *self.strip_text.borrow_mut() = strings::strip_waiting(&volume);
            } else {
                let percent = chkdsk.progress_percent();
                self.strip_percent.set(percent);
                let repair = !chkdsk.running_mode().is_read_only();
                *self.strip_text.borrow_mut() = strings::strip_scanning(&volume, percent, chkdsk.time_left_seconds(), repair, narrow);
                stop = !repair;
            }
            true
        } else if self.services.monitor.is_loading() {
            *self.strip_text.borrow_mut() = strings::STRIP_READING.to_string();
            true
        } else {
            self.strip_text.borrow_mut().clear();
            false
        };
        self.stop.kit().set_visible(visible && stop);
        if visible != self.strip_visible.get() {
            self.strip_visible.set(visible);
            self.on_layout();
        }
        self.set_animating(visible);
        self.kit.invalidate();
    }

    fn set_animating(&self, value: bool) {
        if value == self.animating.get() {
            return;
        }
        self.animating.set(value);
        if value {
            let me = self.me.borrow().clone();
            win::animate(self.key() + 2, move |_| {
                if let Some(root) = me.upgrade()
                    && root.strip_visible.get()
                {
                    let k = &root.kit;
                    let rail = root.rail_width();
                    win::invalidate_rect(k.hwnd(), RECT { left: rail, top: k.height() - k.s(36), right: k.width(), bottom: k.height() });
                }
            });
        } else {
            win::stop_animation(self.key() + 2);
        }
    }

    fn paint_strip(&self, g: &mut Graphics, rail: i32) {
        let k = &self.kit;
        let t = k.t();
        let (width, height) = (k.width() as f32, k.height() as f32);
        let rail_f = rail as f32;
        let top = height - k.sf(36.0);
        g.fill_rect(RectF::new(rail_f, top, width - rail_f, k.sf(36.0)), t.surface);
        let y = top.floor() + k.sf(0.5);
        draw::line(g, t.stroke, k.sc(), rail_f, y, width, y);
        let now = win::now_ms();
        let progress = RectF::new(rail_f, top, width - rail_f, k.sf(2.0));
        if let Some(percent) = self.strip_percent.get() {
            g.fill_rect(RectF::new(progress.x, progress.y, progress.w * percent.clamp(0, 100) as f32 / 100.0, progress.h), t.accent);
        } else {
            let phase = (now % 1500) as f32 / 1500.0;
            let eased = if phase < 0.5 { 2.0 * phase * phase } else { 1.0 - (-2.0 * phase + 2.0).powi(2) / 2.0 };
            let segment = progress.w * 0.4;
            let x = progress.x - segment + eased * (progress.w + segment);
            let left = x.max(progress.x);
            let right = (x + segment).min(progress.right());
            if right > left {
                g.fill_rect(RectF::new(left, progress.y, right - left, progress.h), t.accent);
            }
        }
        graphics::ring(g, rail_f + k.sf(32.0), top + k.sf(18.0), k.sf(8.0), k.dpi(), now, None);
        let right = if self.stop.kit().visible() { self.stop.kit().left() - k.s(16) } else { k.width() - k.s(16) };
        draw::text_max(g, &self.strip_text.borrow(), &k.font(FontRole::Body), rail_f + k.sf(48.0), top + k.sf(18.0), t.text, (right - rail - k.s(48)).max(1));
    }
}

impl KitControl for ShellRoot {
    fn kit(&self) -> &Kit {
        &self.kit
    }

    /// With the focus on the navigation or the toolbar it is the page that scrolls.
    fn on_scroll_key(&self, vk: u32) -> bool {
        self.viewport.on_scroll_key(vk)
    }

    fn on_layout(&self) {
        let k = &self.kit;
        let (width, height) = (k.width(), k.height());
        if width <= 0 || height <= 0 {
            return;
        }
        let collapsed = self.collapsed();
        let rail = self.rail_width();
        let item_width = k.s(if collapsed { 40 } else { 184 });
        for (i, item) in self.nav.iter().enumerate() {
            item.set_collapsed(collapsed);
            item.kit.set_bounds(k.s(8), k.s(64) + i as i32 * k.s(44), item_width, k.s(40));
        }
        self.settings.set_collapsed(collapsed);
        self.settings.kit.set_bounds(k.s(8), height - k.s(8) - k.s(40), item_width, k.s(40));
        self.update.set_collapsed(collapsed);
        self.update.kit.set_bounds(k.s(8), height - k.s(8) - k.s(40) - k.s(44), item_width, k.s(40));

        let mut x = width - k.s(24);
        for button in self.toolbar.borrow().iter() {
            button.size_to_content();
            let w = button.kit().width();
            button.kit().set_bounds(x - w, k.s(12), w, k.s(32));
            x -= w + k.s(8);
        }

        let strip_top = height - k.s(36);
        let strip_visible = self.strip_visible.get();
        let content_left = rail + k.s(24);
        let content_bottom = if strip_visible { strip_top - k.s(16) } else { height - k.s(24) };
        let mut content_right = width - k.s(24);
        if let Some(drawer) = self.drawer.borrow().as_ref()
            && drawer.drawer().kit.visible()
        {
            let base = drawer.drawer();
            let drawer_width = k.s(base.logical_width.get());
            let drawer_left = width - (drawer_width as f32 * self.drawer_shown.get()).round_ties_even() as i32;
            base.kit.set_bounds(drawer_left, k.s(56), drawer_width, ((if strip_visible { strip_top } else { height }) - k.s(56)).max(1));
            // A content area of 900 px or more narrows; a smaller one is overlaid.
            if content_right - content_left >= k.s(900) {
                content_right = content_right.min(drawer_left - k.s(16));
            }
        }
        let viewport_width = (width - content_left - (width - k.s(24) - content_right)).max(1);
        self.viewport.kit.set_bounds(content_left, k.s(72), viewport_width, (content_bottom - k.s(72)).max(1));
        self.viewport.content_width.set((content_right - content_left).max(1));
        self.viewport.arrange_page();
        self.stop.size_to_content();
        let (sw, sh) = (self.stop.kit().width(), self.stop.kit().height());
        self.stop.kit().set_location(width - k.s(16) - sw, strip_top + (k.s(36) - sh) / 2);
    }

    fn paint(&self, g: &mut Graphics) {
        let k = &self.kit;
        let t = k.t();
        let rail = self.rail_width();
        let line = rail as f32 - k.sf(0.5);
        draw::line(g, t.stroke, k.sc(), line, 0.0, line, k.height() as f32);
        if self.collapsed() {
            icon_art::paint(g, k.sf(16.0), k.sf(16.0), k.sf(24.0));
        } else {
            icon_art::paint(g, k.sf(18.0), k.sf(16.0), k.sf(24.0));
            draw::text(g, strings::APP_NAME, &k.font(FontRole::BodyStrong), k.sf(50.0), k.sf(28.0), t.text);
        }
        g.prepare_shapes();
        if let Some(page) = self.page.borrow().as_ref() {
            let toolbar = self.toolbar.borrow();
            let toolbar_left = if toolbar.is_empty() { k.width() - k.s(24) } else { toolbar.iter().map(|b| b.kit().left()).min().unwrap_or(0) - k.s(16) };
            draw::text_max(g, &page.title(), &k.font(FontRole::Title), rail as f32 + k.sf(24.0), k.sf(28.0), t.text, (toolbar_left - rail - k.s(24)).max(1));
        }
        if self.strip_visible.get() {
            self.paint_strip(g, rail);
        }
    }

    fn on_mouse_up(&self, x: i32, y: i32) {
        let k = &self.kit;
        if self.strip_visible.get() && self.strip_opens_check_disk.get() && y >= k.height() - k.s(36) && x >= self.rail_width()
            && let Some(window) = self.window.upgrade()
        {
            window.show_page("CheckDisk");
        }
    }

    fn on_destroy(&self) {
        win::stop_animation(self.key() + 1);
        win::stop_animation(self.key() + 2);
    }
}

/// Asks before stopping a read-only scan; used by the status strip and the Check Disk page.
pub fn confirm_stop(owner: HWND, chkdsk: &Arc<ChkdskService>) {
    let dialog = KitDialog::new(strings::STOP_DIALOG_TITLE, 480, 0)
        .paragraph(strings::STOP_DIALOG_TEXT, FontRole::Body, false)
        .button(DialogButton::new(strings::STOP_DIALOG_CANCEL, ButtonVariant::Secondary, 0))
        .button(DialogButton::new(strings::STOP_DIALOG_CONFIRM, ButtonVariant::Primary, 1).focused());
    if dialog.show_over(owner) == 1 {
        chkdsk.cancel();
    }
}

/// A navigation item: 40 px, radius 4; icon at +14 and label at +42, or the icon alone when the
/// rail is collapsed (the label becomes the tooltip). Optional badge pill, or a progress ring while busy.
pub struct NavItem {
    kit: Kit,
    pub key: &'static str,
    label: &'static str,
    icon: IconName,
    accent_icon: bool,
    badge: RefCell<Option<String>>,
    badge_tier: Cell<Option<Tier>>,
    selected: Cell<bool>,
    busy: Cell<bool>,
    collapsed: Cell<bool>,
    pub on_click: Handler,
    me: RefCell<Weak<NavItem>>,
}

impl NavItem {
    fn new(key: &'static str, label: &'static str, icon: IconName, accent_icon: bool) -> Rc<NavItem> {
        let item = Rc::new(NavItem {
            kit: Kit::interactive(),
            key,
            label,
            icon,
            accent_icon,
            badge: RefCell::new(None),
            badge_tier: Cell::new(None),
            selected: Cell::new(false),
            busy: Cell::new(false),
            collapsed: Cell::new(false),
            on_click: Handler::default(),
            me: RefCell::new(Weak::new()),
        });
        *item.me.borrow_mut() = Rc::downgrade(&item);
        item
    }

    fn anim_key(&self) -> usize {
        self as *const NavItem as usize
    }

    pub fn set_selected(&self, value: bool) {
        if self.selected.replace(value) != value {
            self.kit.invalidate();
        }
    }

    pub fn set_collapsed(&self, value: bool) {
        if self.collapsed.replace(value) != value {
            self.kit.set_tooltip(if value { Some(self.label) } else { None });
            self.kit.invalidate();
        }
    }

    pub fn set_busy(&self, value: bool) {
        if self.busy.replace(value) == value {
            return;
        }
        if value {
            let me = self.me.borrow().clone();
            win::animate(self.anim_key(), move |_| {
                if let Some(item) = me.upgrade() {
                    item.kit.invalidate();
                }
            });
        } else {
            win::stop_animation(self.anim_key());
        }
        self.kit.invalidate();
    }

    pub fn set_badge(&self, text: Option<String>, tier: Option<Tier>) {
        if *self.badge.borrow() != text || self.badge_tier.get() != tier {
            *self.badge.borrow_mut() = text;
            self.badge_tier.set(tier);
            self.kit.notify_access(false);
            self.kit.invalidate();
        }
    }
}

impl KitControl for NavItem {
    fn accessible_role(&self) -> Option<u32> {
        Some(crate::ui::access::role::PAGE_TAB)
    }

    fn accessible_name(&self) -> String {
        self.label.to_string()
    }

    fn accessible_value(&self) -> Option<String> {
        self.badge.borrow().clone()
    }

    fn kit(&self) -> &Kit {
        &self.kit
    }

    fn paint(&self, g: &mut Graphics) {
        let k = &self.kit;
        let t = k.t();
        let r = k.client();
        let dpi = k.dpi();
        let collapsed = self.collapsed.get();
        let selected = self.selected.get();
        let hover = k.show_hover();
        lists::nav_item(g, r, self.icon, if collapsed { None } else { Some(self.label) }, hover && !selected, selected, false, dpi, self.accent_icon.then_some(t.accent));
        let behind = if selected {
            t.selected
        } else if hover {
            t.hover
        } else {
            t.bg
        };
        if self.busy.get() {
            let now = win::now_ms();
            if collapsed {
                graphics::ring(g, r.w / 2.0 + k.sf(8.0), k.sf(12.0), k.sf(5.0), dpi, now, None);
            } else {
                graphics::ring(g, r.right() - k.sf(10.0) - k.sf(8.0), r.h / 2.0, k.sf(8.0), dpi, now, None);
            }
        } else if let (Some(badge), Some(tier)) = (self.badge.borrow().as_ref(), self.badge_tier.get()) {
            if collapsed {
                let (cx, cy) = (r.w / 2.0 + k.sf(8.0), k.sf(12.0));
                draw::circle(g, behind, cx, cy, k.sf(4.5 + 1.5));
                draw::circle(g, t.tier_fill(tier), cx, cy, k.sf(4.5));
            } else {
                let width = badges::pill_width(badge, dpi);
                badges::pill(g, r.right() - k.sf(10.0) - width as f32, (r.h - k.sf(20.0)) / 2.0, badge, Level::from_tier(tier), dpi, true);
            }
        }
    }

    fn on_click(&self) {
        self.on_click.fire();
    }

    fn on_destroy(&self) {
        win::stop_animation(self.anim_key());
    }
}

/// Hosts the current page within the content area and scrolls it vertically when it is taller;
/// the scrollbar sits in the 24 px margin to the right of the content.
pub struct PageViewport {
    kit: Kit,
    page: RefCell<Option<Rc<dyn Page>>>,
    scroll: Cell<i32>,
    content_height: Cell<i32>,
    bar_hover: Cell<bool>,
    dragging: Cell<bool>,
    drag_start: Cell<i32>,
    drag_scroll: Cell<i32>,
    wheel: win::Remainder,
    pub content_width: Cell<i32>,
}

impl PageViewport {
    fn new() -> Rc<PageViewport> {
        Rc::new(PageViewport {
            kit: Kit::new(),
            page: RefCell::new(None),
            scroll: Cell::new(0),
            content_height: Cell::new(0),
            bar_hover: Cell::new(false),
            dragging: Cell::new(false),
            drag_start: Cell::new(0),
            drag_scroll: Cell::new(0),
            wheel: win::Remainder::default(),
            content_width: Cell::new(0),
        })
    }

    pub fn hwnd(&self) -> HWND {
        self.kit.hwnd()
    }

    pub fn set_page(&self, page: Rc<dyn Page>) {
        if let Some(old) = self.page.borrow().as_ref()
            && !Rc::ptr_eq(old, &page)
        {
            old.base().kit.set_visible(false);
        }
        page.base().kit.set_visible(true);
        *self.page.borrow_mut() = Some(page);
        self.scroll.set(0);
        self.arrange_page();
    }

    pub fn arrange_page(&self) {
        let Some(page) = self.page.borrow().clone() else {
            return;
        };
        let content_width = self.content_width.get();
        if content_width <= 0 {
            return;
        }
        let height = self.kit.height();
        self.content_height.set(height.max(page.arrange(content_width, height)));
        self.scroll.set(self.scroll.get().clamp(0, (self.content_height.get() - height).max(0)));
        page.base().viewport_scroll.set(self.scroll.get());
        page.base().kit.set_bounds(0, -self.scroll.get(), content_width, self.content_height.get());
        self.kit.invalidate();
    }

    pub fn scroll_by(&self, delta: i32) {
        let height = self.kit.height();
        let next = (self.scroll.get() + delta).clamp(0, (self.content_height.get() - height).max(0));
        if next != self.scroll.get() {
            self.scroll.set(next);
            if let Some(page) = self.page.borrow().as_ref() {
                page.base().viewport_scroll.set(next);
                page.base().kit.set_location(0, -next);
            }
            self.kit.invalidate();
        }
    }

    /// Scrolls so that a rectangle of the page (page coordinates) is visible.
    pub fn ensure_visible(&self, top: i32, bottom: i32) {
        let scroll = self.scroll.get();
        let height = self.kit.height();
        if top < scroll {
            self.scroll_by(top - scroll);
        } else if bottom > scroll + height {
            self.scroll_by(bottom - scroll - height);
        }
    }
}

impl KitControl for PageViewport {
    fn kit(&self) -> &Kit {
        &self.kit
    }

    fn on_reveal(&self, inner: HWND) {
        let k = &self.kit;
        let b = win::bounds_within(inner, k.hwnd());
        self.scroll_by(control::reveal_target(self.scroll.get(), k.height(), b.top, b.bottom, k.s(16)) - self.scroll.get());
    }

    fn on_scroll_key(&self, vk: u32) -> bool {
        let k = &self.kit;
        let target = control::scroll_target(vk, self.scroll.get(), k.height(), self.content_height.get(), k.s(40));
        if let Some(target) = target {
            self.scroll_by(target - self.scroll.get());
        }
        target.is_some()
    }

    fn on_mouse_wheel(&self, delta: i32) -> bool {
        self.scroll_by(self.wheel.take_whole(-win::wheel_distance(delta, self.kit.s(40), self.kit.height())));
        true
    }

    fn on_mouse_move(&self, x: i32, y: i32) {
        let k = &self.kit;
        let height = k.height();
        if self.dragging.get() {
            let usable = height - k.s(8);
            let content = self.content_height.get();
            let thumb = (k.s(32) as f32).max(usable as f32 * height as f32 / content.max(1) as f32);
            let range = usable as f32 - thumb;
            if range > 0.0 {
                let target = self.drag_scroll.get() + ((y - self.drag_start.get()) as f32 * (content - height) as f32 / range) as i32;
                self.scroll_by(target - self.scroll.get());
            }
            return;
        }
        let hover = x >= self.content_width.get();
        if hover != self.bar_hover.get() {
            self.bar_hover.set(hover);
            k.invalidate();
        }
    }

    fn on_mouse_leave(&self) {
        self.bar_hover.set(false);
        self.kit.invalidate();
    }

    fn on_mouse_down(&self, x: i32, y: i32) {
        if x >= self.content_width.get() && self.content_height.get() > self.kit.height() {
            self.dragging.set(true);
            self.drag_start.set(y);
            self.drag_scroll.set(self.scroll.get());
        }
    }

    fn on_mouse_up(&self, _x: i32, _y: i32) {
        self.dragging.set(false);
    }

    fn paint(&self, g: &mut Graphics) {
        let k = &self.kit;
        let (w, h) = (k.width() as f32, k.height() as f32);
        lists::scrollbar(g, RectF::new(0.0, 0.0, w, h), h, self.content_height.get() as f32, self.scroll.get() as f32, self.bar_hover.get() || self.dragging.get(), k.dpi());
    }

    fn on_child_layout(&self) {}
}

//! Settings: every option on one page, each explained in a line and applied the moment it changes.
//! There is no Save button; changes that are expensive or hard to undo confirm first
//! (C# SettingsPage.cs and SettingsRows.cs).

pub mod rules;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::sync::Arc;

use dm_core::events::Tier;
use dm_core::notify::toast::ToastSetting;
use dm_core::services::AppServices;
use dm_core::settings::{COALESCE_MINUTE_CHOICES, HEALTH_INTERVAL_CHOICES, HISTORY_DAY_CHOICES, LOW_SPACE_CHOICES, TEMPERATURE_CHOICES, THEME_CHOICES};
use dm_core::update::{RELEASES_URL, REPOSITORY_URL};
use dm_core::{elevation, errlog, format, paths, startup, strings, time};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_END, VK_HOME, VK_UP};
use windows_sys::Win32::UI::WindowsAndMessaging::{SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos};

use super::{InAppToast, NavArg, Page, PageBase, reason};
use crate::kit::buttons::{Button, ButtonVariant, Link};
use crate::kit::control::{self, Kit, KitControl};
use crate::kit::dialog::{DialogButton, KitDialog};
use crate::kit::inputs::{DropDown, TextView};
use crate::kit::surfaces;
use crate::kit::toggles::{Segmented, Switch};
use crate::kit::{badges, graphics};
use crate::shell::Nav;
use crate::ui::draw::{self, StateIcon};
use crate::ui::gdip::{Graphics, RectF};
use crate::ui::icons::IconName;
use crate::ui::theme::{self, FontRole, Level};
use crate::ui::{clipboard, icon_art, win};

pub const SECTION_KEYS: [&str; 8] = ["general", "alerts", "notifications", "monitoring", "rules", "updates", "advanced", "about"];

pub fn section_title(key: &str) -> &'static str {
    match key {
        "general" => strings::SECTION_GENERAL,
        "alerts" => strings::SECTION_ALERTS,
        "notifications" => strings::SECTION_NOTIFICATIONS,
        "monitoring" => strings::SECTION_MONITORING,
        "rules" => strings::SECTION_RULES,
        "updates" => strings::SECTION_UPDATES,
        "advanced" => strings::SECTION_ADVANCED,
        _ => strings::SECTION_ABOUT,
    }
}

thread_local! {
    static PAGE: RefCell<Weak<SettingsPage>> = const { RefCell::new(Weak::new()) };
}

/// Runs `action` on the Settings page, if it exists (posted work and the render harness).
pub fn with_page(action: impl FnOnce(&Rc<SettingsPage>)) {
    let page = PAGE.with(|p| p.borrow().upgrade());
    if let Some(page) = page {
        action(&page);
    }
}

// --- sections --------------------------------------------------------------------------------------------

/// One settings section: its name in Subtitle, an intro line in Body Text2, then its content.
pub trait SectionView {
    fn base(&self) -> &SectionBase;
    /// Reads every value into its control.
    fn reload(&self);
    /// Called when the section is shown, and when the page is activated.
    fn activate(&self) {
        self.reload();
    }
    /// Responds to a shell refresh; a settings change reloads the values.
    fn on_refresh(&self, reasons: u32) {
        if reasons & reason::SETTINGS != 0 {
            self.reload();
        }
    }
    fn arrange_content(&self, width: i32, top: i32) -> i32;
    fn start_check(&self) {}
    fn focus_filter(&self) -> bool {
        false
    }
    fn preview_info(&self, _rule: &str, _info: &str, _filter: Option<&str>) {}
}

pub struct SectionBase {
    pub kit: Kit,
    pub page: Weak<SettingsPage>,
    pub key: &'static str,
    pub title: &'static str,
    pub intro: Option<&'static str>,
    /// True while values are read into the controls, so their change handlers do nothing.
    pub loading: Rc<Cell<bool>>,
}

impl SectionBase {
    fn new(page: &Rc<SettingsPage>, key: &'static str, intro: Option<&'static str>) -> SectionBase {
        let kit = Kit::new();
        kit.set_backdrop(control::bg);
        SectionBase { kit, page: Rc::downgrade(page), key, title: section_title(key), intro, loading: Rc::new(Cell::new(false)) }
    }

    pub fn services(&self) -> Arc<AppServices> {
        self.page.upgrade().map(|p| p.base.services.clone()).expect("the page outlives its sections")
    }

    pub fn nav(&self) -> Nav {
        self.page.upgrade().map(|p| p.base.nav.clone()).expect("the page outlives its sections")
    }

    pub fn relayout(&self) {
        if let Some(page) = self.page.upgrade() {
            page.base.request_layout();
        }
    }

    fn intro_lines(&self, width: i32) -> Vec<String> {
        match self.intro {
            Some(intro) => draw::wrap(intro, &self.kit.font(FontRole::Body), self.kit.s(40).max(width)),
            None => Vec::new(),
        }
    }

    /// Where the content starts: 64 px down after a one-line intro, 40 without one.
    pub fn content_top(&self, width: i32) -> i32 {
        match self.intro_lines(width).len() as i32 {
            0 => self.kit.s(40),
            lines => self.kit.s(64) + (lines - 1) * self.kit.s(20),
        }
    }

    pub fn paint(&self, g: &mut Graphics) {
        let k = &self.kit;
        let t = k.t();
        let s = k.sc();
        draw::text_max(g, self.title, &k.font(FontRole::Subtitle), 0.0, 15.0 * s, t.text, k.width());
        for (i, line) in self.intro_lines(k.width()).iter().enumerate() {
            draw::text_max(g, line, &k.font(FontRole::Body), 0.0, (41.0 + 20.0 * i as f32) * s, t.text2, k.width());
        }
    }

    pub fn load(&self, read: impl FnOnce()) {
        self.loading.set(true);
        read();
        self.loading.set(false);
        super::invalidate_all(self.kit.hwnd());
    }
}

// --- rows ---------------------------------------------------------------------------------------------------

type Painter = Rc<dyn Fn(Option<&mut Graphics>, f32, f32, u32) -> f32>;

/// A control in a settings row.
#[derive(Clone)]
pub enum RowControl {
    Switch(Rc<Switch>),
    Drop(Rc<DropDown>),
    Segmented(Rc<Segmented>),
    Button(Rc<Button>),
}

impl RowControl {
    fn kit(&self) -> &Kit {
        match self {
            RowControl::Switch(c) => c.kit(),
            RowControl::Drop(c) => c.kit(),
            RowControl::Segmented(c) => c.kit(),
            RowControl::Button(c) => c.kit(),
        }
    }

    fn create(&self, parent: HWND) {
        match self {
            RowControl::Switch(c) => control::create(c, parent, 0, 0, 0, 0),
            RowControl::Drop(c) => control::create(c, parent, 0, 0, 0, 0),
            RowControl::Segmented(c) => control::create(c, parent, 0, 0, 0, 0),
            RowControl::Button(c) => control::create(c, parent, 0, 0, 0, 0),
        };
    }
}

/// A part at the right of a settings row: a control, or painted content that measures itself.
#[derive(Clone, Default)]
pub struct RowItem {
    pub control: Option<RowControl>,
    /// Paints at (x, centre y) and returns its width; called without graphics to measure.
    pub painter: Option<Painter>,
    /// When set, the control is centred on this x (a function of the card width) instead of flowing.
    pub center_x: Option<Rc<dyn Fn(i32) -> i32>>,
    pub shown: Option<Rc<dyn Fn() -> bool>>,
}

impl RowItem {
    fn control(control: RowControl) -> RowItem {
        RowItem { control: Some(control), ..Default::default() }
    }

    fn is_shown(&self) -> bool {
        self.shown.as_ref().is_none_or(|f| f())
    }
}

/// One settings row: label in Body, an optional helper in Caption Text3 beneath it, and its
/// controls right-aligned 16 px from the card edge, 8 apart.
pub struct SettingRow {
    pub label: String,
    pub helper: Option<Rc<dyn Fn() -> Option<String>>>,
    /// True when the helper reports a problem (drawn in HighText).
    pub helper_warns: Option<Rc<dyn Fn() -> bool>>,
    pub shown: Option<Rc<dyn Fn() -> bool>>,
    pub items: Vec<RowItem>,
    /// Paints in place of the label, at (x, centre y): the Alerts tier badge.
    pub paint_label: Option<Rc<dyn Fn(&mut Graphics, f32, f32, u32)>>,
    /// Paints the whole row instead of a label and helper: the Alerts column captions.
    pub paint_row: Option<Rc<dyn Fn(&mut Graphics, RectF, u32)>>,
    pub min_height: i32,
}

impl SettingRow {
    fn new(label: &str, items: Vec<RowItem>) -> SettingRow {
        SettingRow { label: label.to_string(), helper: None, helper_warns: None, shown: None, items, paint_label: None, paint_row: None, min_height: 56 }
    }

    fn help(mut self, text: &'static str) -> SettingRow {
        self.helper = Some(Rc::new(move || Some(text.to_string())));
        self
    }

    fn is_shown(&self) -> bool {
        self.shown.as_ref().is_none_or(|f| f())
    }
}

/// A card of settings rows separated by 1 px Stroke lines.
pub struct RowsCard {
    kit: Kit,
    rows: Vec<SettingRow>,
}

impl RowsCard {
    fn create(rows: Vec<SettingRow>, parent: HWND) -> Rc<RowsCard> {
        let card = Rc::new(RowsCard { kit: Kit::interactive(), rows });
        card.kit.set_tab_stop(false);
        card.kit.set_backdrop(control::bg);
        let hwnd = control::create(&card, parent, 0, 0, 0, 0);
        for row in &card.rows {
            for item in &row.items {
                if let Some(control) = &item.control {
                    control.kit().set_backdrop(control::surface);
                    if control.kit().accessible_name().is_empty() && !row.label.is_empty() {
                        control.kit().set_accessible_name(&row.label);
                    }
                    if let RowControl::Drop(drop) = control {
                        drop.mark_changed.set(false);
                    }
                    control.create(hwnd);
                }
            }
        }
        card
    }

    fn measure(&self, width: i32) -> i32 {
        let height: i32 = self.rows.iter().filter(|r| r.is_shown()).map(|r| self.row_height(r, width)).sum();
        height.max(self.kit.s(1))
    }

    /// The size a control takes in a row (switches 40 x 20; drop-downs as wide as their widest item).
    fn control_size(&self, control: &RowControl) -> (i32, i32) {
        let k = &self.kit;
        match control {
            RowControl::Switch(_) => (k.s(40), k.s(20)),
            RowControl::Drop(drop) => (drop_width(k, drop), k.s(32)),
            RowControl::Segmented(segmented) => (segmented.preferred_width(), k.s(32)),
            RowControl::Button(button) => (button.preferred_width(), button.button_height()),
        }
    }

    fn item_width(&self, item: &RowItem) -> f32 {
        match (&item.control, &item.painter) {
            (Some(control), _) => self.control_size(control).0 as f32,
            (None, Some(painter)) => painter(None, 0.0, 0.0, self.kit.dpi()),
            _ => 0.0,
        }
    }

    /// Left edge of the row's right-hand parts: the label and helper end 16 px before it.
    fn items_left(&self, row: &SettingRow, width: i32) -> f32 {
        let k = &self.kit;
        let mut left = (width - k.s(16)) as f32;
        let mut any = false;
        for item in row.items.iter().filter(|i| i.is_shown()) {
            if let Some(center) = &item.center_x {
                let w = item.control.as_ref().map_or(0, |c| self.control_size(c).0) as f32;
                left = left.min(center(width) as f32 - w / 2.0);
                continue;
            }
            left -= self.item_width(item) + if any { k.s(8) as f32 } else { 0.0 };
            any = true;
        }
        left
    }

    fn text_width(&self, row: &SettingRow, width: i32) -> i32 {
        let k = &self.kit;
        k.s(40).max((self.items_left(row, width) - k.s(16) as f32 - k.s(16) as f32) as i32)
    }

    fn helper_lines(&self, row: &SettingRow, width: i32) -> Vec<String> {
        match row.helper.as_ref().and_then(|h| h()).filter(|h| !h.is_empty()) {
            Some(helper) => draw::wrap(&helper, &self.kit.font(FontRole::Caption), self.text_width(row, width)),
            None => Vec::new(),
        }
    }

    fn row_height(&self, row: &SettingRow, width: i32) -> i32 {
        let k = &self.kit;
        if row.paint_row.is_some() {
            k.s(row.min_height)
        } else {
            k.s(row.min_height).max(k.s(20) + self.helper_lines(row, width).len() as i32 * k.s(16) + k.s(20))
        }
    }
}

fn drop_width(k: &Kit, drop: &DropDown) -> i32 {
    let body = k.font(FontRole::Body);
    let format = drop.label_format.borrow().clone();
    let widest = drop.items().iter().map(|item| draw::text_width(&format.as_ref().map_or_else(|| item.clone(), |f| f(item)), &body)).max();
    widest.unwrap_or(k.s(40)) + k.s(12 + 8 + 26)
}

impl KitControl for RowsCard {
    fn kit(&self) -> &Kit {
        &self.kit
    }

    fn on_layout(&self) {
        let k = &self.kit;
        let width = k.width();
        let mut y = 0;
        for row in &self.rows {
            let shown = row.is_shown();
            for item in &row.items {
                if let Some(control) = &item.control {
                    control.kit().set_visible(shown && item.is_shown());
                }
            }
            if !shown {
                continue;
            }
            let height = self.row_height(row, width);
            let mut x = (width - k.s(16)) as f32;
            for item in row.items.iter().rev() {
                if !item.is_shown() {
                    continue;
                }
                if let Some(center) = &item.center_x {
                    if let Some(control) = &item.control {
                        let (w, h) = self.control_size(control);
                        control.kit().set_bounds(center(width) - w / 2, y + (height - h) / 2, w, h);
                    }
                    continue;
                }
                x -= self.item_width(item);
                if let Some(control) = &item.control {
                    let (w, h) = self.control_size(control);
                    control.kit().set_bounds(x as i32, y + (height - h) / 2, w, h);
                }
                x -= k.s(8) as f32;
            }
            y += height;
        }
    }

    fn paint(&self, g: &mut Graphics) {
        let k = &self.kit;
        let t = k.t();
        let s = k.sc();
        let dpi = k.dpi();
        let width = k.width();
        surfaces::card(g, k.client(), None, dpi, false, false);
        let body = k.font(FontRole::Body);
        let caption = k.font(FontRole::Caption);
        let mut y = 0;
        let mut first = true;
        for row in self.rows.iter().filter(|r| r.is_shown()) {
            let height = self.row_height(row, width);
            if !first {
                let line = (y as f32).floor() + 0.5;
                draw::line(g, t.stroke, s, 16.0 * s, line, width as f32 - 16.0 * s, line);
            }
            first = false;
            if let Some(paint_row) = &row.paint_row {
                paint_row(g, RectF::new(0.0, y as f32, width as f32, height as f32), dpi);
            } else {
                let text_width = self.text_width(row, width);
                let help = self.helper_lines(row, width);
                let top = y as f32 + (height - (k.s(20) + help.len() as i32 * k.s(16))) as f32 / 2.0;
                match &row.paint_label {
                    Some(paint_label) => paint_label(g, 16.0 * s, top + 10.0 * s, dpi),
                    None => draw::text_max(g, &row.label, &body, 16.0 * s, top + 10.0 * s, t.text, text_width),
                }
                let help_color = if row.helper_warns.as_ref().is_some_and(|f| f()) { t.high_text } else { t.text3 };
                for (i, line) in help.iter().enumerate() {
                    draw::text_max(g, line, &caption, 16.0 * s, top + (28.0 + 16.0 * i as f32) * s, help_color, text_width);
                }
            }
            let mut x = width as f32 - 16.0 * s;
            let cy = y as f32 + height as f32 / 2.0;
            for item in row.items.iter().rev() {
                if !item.is_shown() || item.center_x.is_some() {
                    continue;
                }
                x -= self.item_width(item);
                if let Some(painter) = &item.painter {
                    painter(Some(g), x, cy, dpi);
                }
                x -= 8.0 * s;
            }
            y += height;
        }
    }

    fn activates_on_keys(&self) -> bool {
        false
    }

    fn focus_ring_visible(&self) -> bool {
        false
    }
}

/// Painted text before a control (the quiet-hours "From" and "To").
fn caption_item(text: &'static str, enabled: impl Fn() -> bool + 'static) -> RowItem {
    RowItem {
        painter: Some(Rc::new(move |g, x, cy, dpi| {
            let body = theme::font(FontRole::Body, dpi);
            if let Some(g) = g {
                let t = theme::tokens();
                draw::text(g, text, &body, x, cy, if enabled() { t.text2 } else { t.text_disabled });
            }
            draw::text_width(text, &body) as f32
        })),
        ..Default::default()
    }
}

/// A section whose content is one card of rows.
pub struct RowsSection {
    base: SectionBase,
    card: RefCell<Option<Rc<RowsCard>>>,
    reload: RefCell<Option<Box<dyn Fn(&RowsSection)>>>,
    before_activate: RefCell<Option<Box<dyn Fn(&RowsSection)>>>,
    refresh_mask: Cell<u32>,
}

impl RowsSection {
    fn create(page: &Rc<SettingsPage>, key: &'static str, intro: &'static str) -> Rc<RowsSection> {
        let section = Rc::new(RowsSection { base: SectionBase::new(page, key, Some(intro)), card: RefCell::new(None), reload: RefCell::new(None), before_activate: RefCell::new(None), refresh_mask: Cell::new(reason::SETTINGS) });
        control::create_hidden(&section, page.base.kit.hwnd());
        section
    }

    fn set_rows(&self, rows: Vec<SettingRow>) -> Rc<RowsCard> {
        let card = RowsCard::create(rows, self.base.kit.hwnd());
        *self.card.borrow_mut() = Some(card.clone());
        card
    }

    fn set_reload(&self, reload: impl Fn(&RowsSection) + 'static) {
        *self.reload.borrow_mut() = Some(Box::new(reload));
    }

    fn loading(&self) -> bool {
        self.base.loading.get()
    }

    /// Persists settings (which tells the UI) and lays the card out again.
    fn save(&self) {
        self.base.services().save_settings();
        if let Some(card) = self.card.borrow().as_ref() {
            card.on_layout();
            super::invalidate_all(card.kit.hwnd());
        }
    }
}

impl SectionView for RowsSection {
    fn base(&self) -> &SectionBase {
        &self.base
    }

    fn reload(&self) {
        self.base.loading.set(true);
        if let Some(reload) = self.reload.borrow().as_ref() {
            reload(self);
        }
        self.base.loading.set(false);
        super::invalidate_all(self.base.kit.hwnd());
    }

    fn activate(&self) {
        if let Some(before) = self.before_activate.borrow().as_ref() {
            before(self);
        }
        self.reload();
    }

    fn on_refresh(&self, reasons: u32) {
        if reasons & self.refresh_mask.get() != 0 {
            self.reload();
        }
    }

    fn arrange_content(&self, width: i32, top: i32) -> i32 {
        let Some(card) = self.card.borrow().clone() else {
            return top;
        };
        let height = card.measure(width);
        card.kit.set_bounds(0, top, width, height);
        card.on_layout();
        card.kit.invalidate();
        top + height
    }
}

impl KitControl for RowsSection {
    fn kit(&self) -> &Kit {
        &self.base.kit
    }

    fn paint(&self, g: &mut Graphics) {
        self.base.paint(g);
    }

    fn on_child_layout(&self) {
        self.base.relayout();
    }
}

/// Runs `action` with the section, from a control's handler; nothing happens while values load.
fn handler(section: &Rc<RowsSection>, action: impl Fn(&RowsSection) + 'static) -> impl Fn() + 'static {
    let weak = Rc::downgrade(section);
    move || {
        if let Some(section) = weak.upgrade()
            && !section.loading()
        {
            action(&section);
        }
    }
}

fn switch() -> Rc<Switch> {
    Switch::new()
}

fn drop_down(items: Vec<String>) -> Rc<DropDown> {
    let drop = DropDown::new();
    drop.set_items(items, 0);
    drop
}

fn general(page: &Rc<SettingsPage>) -> Rc<RowsSection> {
    let section = RowsSection::create(page, "general", strings::INTRO_GENERAL);
    let theme_control = Segmented::new();
    theme_control.set_items(vec![strings::THEME_SYSTEM.into(), strings::THEME_LIGHT.into(), strings::THEME_DARK.into()], 0);
    let startup_switch = switch();
    let tray = switch();
    let close = switch();
    section.set_rows(vec![
        SettingRow::new(strings::SETTING_THEME, vec![RowItem::control(RowControl::Segmented(theme_control.clone()))]),
        SettingRow::new(strings::SETTING_STARTUP, vec![RowItem::control(RowControl::Switch(startup_switch.clone()))]).help(strings::SETTING_STARTUP_HELP),
        SettingRow::new(strings::SETTING_START_TRAY, vec![RowItem::control(RowControl::Switch(tray.clone()))]).help(strings::SETTING_START_TRAY_HELP),
        SettingRow::new(strings::SETTING_CLOSE_TO_TRAY, vec![RowItem::control(RowControl::Switch(close.clone()))]),
    ]);
    {
        let control = theme_control.clone();
        theme_control.on_selection_changed.set(handler(&section, move |s| {
            let choice = THEME_CHOICES[control.selected_index().min(THEME_CHOICES.len() - 1)].to_string();
            s.base.services().settings_mut().theme = choice.clone();
            s.save();
            if theme::apply(&choice) {
                crate::app::theme_changed();
            }
        }));
    }
    {
        let control = startup_switch.clone();
        startup_switch.on_checked_changed.set(handler(&section, move |s| {
            let on = control.checked();
            let services = s.base.services();
            if services.demo_mode {
                s.reload();
                return;
            }
            let minimized = services.settings().start_minimized;
            if !startup::set_enabled(on, minimized) {
                s.base.load(|| control.set_checked(!on));
                s.base.nav().show_toast(InAppToast::new(Some(Level::Critical), strings::SETTING_FAILED, Some(strings::SETTING_FAILED_REASON)));
                return;
            }
            s.save();
        }));
    }
    {
        let control = tray.clone();
        tray.on_checked_changed.set(handler(&section, move |s| {
            let services = s.base.services();
            services.settings_mut().start_minimized = control.checked();
            s.save();
            if !services.demo_mode {
                startup::refresh(control.checked());
            }
        }));
    }
    {
        let control = close.clone();
        close.on_checked_changed.set(handler(&section, move |s| {
            s.base.services().settings_mut().close_to_tray = control.checked();
            s.save();
        }));
    }
    section.set_reload(move |s| {
        let services = s.base.services();
        let settings = services.settings().clone();
        theme_control.set_selected_index(THEME_CHOICES.iter().position(|c| *c == settings.theme).unwrap_or(0));
        startup_switch.set_checked(services.demo_mode || startup::is_enabled());
        tray.set_checked(settings.start_minimized);
        close.set_checked(settings.close_to_tray);
    });
    section
}

const ALERT_COLUMNS: [&str; 3] = [strings::COLUMN_NOTIFY, strings::COLUMN_SOUND, strings::COLUMN_STICKY];

/// Centre of a 96 px column; the three columns end 112 px from the card's right edge.
fn column_center(dpi: u32, width: i32, column: usize) -> i32 {
    width - theme::s(dpi, 112) - theme::s(dpi, 96) * (ALERT_COLUMNS.len() - column) as i32 + theme::s(dpi, 48)
}

fn alerts(page: &Rc<SettingsPage>) -> Rc<RowsSection> {
    let section = RowsSection::create(page, "alerts", strings::INTRO_ALERTS);
    let mut rows = vec![SettingRow {
        min_height: 32,
        paint_row: Some(Rc::new(|g, row, dpi| {
            let font = theme::font(FontRole::CaptionStrong, dpi);
            for (i, column) in ALERT_COLUMNS.iter().enumerate() {
                draw::text_centered(g, column, &font, column_center(dpi, row.w as i32, i) as f32, row.y + row.h / 2.0, theme::tokens().text3);
            }
        })),
        ..SettingRow::new("", Vec::new())
    }];
    let mut all: Vec<(Tier, [Rc<Switch>; 3])> = Vec::new();
    for tier in Tier::DESCENDING {
        let switches = [switch(), switch(), switch()];
        for (column, switch) in switches.iter().enumerate() {
            switch.kit().set_accessible_name(&strings::alert_switch_name(tier, ALERT_COLUMNS[column]));
        }
        *switches[1].disabled_reason.borrow_mut() = Some(strings::NOTIFY_FIRST.into());
        *switches[2].disabled_reason.borrow_mut() = Some(strings::NOTIFY_FIRST.into());
        let test = Button::new(strings::SEND_TEST, ButtonVariant::Subtle);
        test.set_compact(true);
        test.set_accessible_name(&strings::alert_switch_name(tier, strings::SEND_TEST));
        {
            let weak = Rc::downgrade(&section);
            test.on_click.set(move || {
                if let Some(s) = weak.upgrade() {
                    let services = s.base.services();
                    if !services.demo_mode {
                        services.notifier.send_test(tier);
                    }
                }
            });
        }
        for column in 0..3 {
            let switches = switches.clone();
            switches[column].clone().on_checked_changed.set(handler(&section, move |s| {
                let services = s.base.services();
                {
                    let mut settings = services.settings_mut();
                    let options = settings.options_for_mut(tier);
                    match column {
                        0 => {
                            options.toast = switches[0].checked();
                            switches[1].kit().set_enabled(options.toast);
                            switches[2].kit().set_enabled(options.toast);
                        }
                        1 => options.sound = switches[1].checked(),
                        _ => options.sticky = switches[2].checked(),
                    }
                }
                s.save();
            }));
        }
        let center = |column: usize| -> Rc<dyn Fn(i32) -> i32> {
            let weak = Rc::downgrade(&section);
            Rc::new(move |width| column_center(weak.upgrade().map_or(96, |s| s.base.kit.dpi()), width, column))
        };
        let items = vec![
            RowItem { control: Some(RowControl::Switch(switches[0].clone())), center_x: Some(center(0)), ..Default::default() },
            RowItem { control: Some(RowControl::Switch(switches[1].clone())), center_x: Some(center(1)), ..Default::default() },
            RowItem { control: Some(RowControl::Switch(switches[2].clone())), center_x: Some(center(2)), ..Default::default() },
            RowItem::control(RowControl::Button(test)),
        ];
        rows.push(SettingRow {
            helper: Some(Rc::new(move || Some(strings::tier_help(tier).to_string()))),
            paint_label: Some(Rc::new(move |g, x, cy, dpi| {
                badges::tier(g, x, cy - 10.0 * dpi as f32 / 96.0, tier, dpi);
            })),
            ..SettingRow::new(strings::tier_name(tier), items)
        });
        all.push((tier, switches));
    }
    section.set_rows(rows);
    section.set_reload(move |s| {
        let settings = s.base.services().settings().clone();
        for (tier, switches) in &all {
            let options = settings.options_for(*tier);
            switches[0].set_checked(options.toast);
            switches[1].set_checked(options.sound);
            switches[2].set_checked(options.sticky);
            switches[1].kit().set_enabled(options.toast);
            switches[2].kit().set_enabled(options.toast);
        }
    });
    section
}

fn notifications(page: &Rc<SettingsPage>) -> Rc<RowsSection> {
    let section = RowsSection::create(page, "notifications", strings::INTRO_NOTIFICATIONS);
    section.refresh_mask.set(reason::SETTINGS | reason::SNOOZE);
    let half_hours: Rc<Vec<i32>> = Rc::new((0..48).map(|i| i * 30).collect());
    let open_settings = Button::new(strings::OPEN_WINDOWS_SETTINGS, ButtonVariant::Secondary);
    open_settings.set_compact(true);
    let snooze = drop_down(vec![strings::NOT_SNOOZED.into(), strings::SNOOZE_HOUR.into(), strings::SNOOZE_FOUR_HOURS.into(), strings::SNOOZE_TOMORROW.into()]);
    let quiet = switch();
    let from = drop_down(half_hours.iter().map(|&m| format::clock_time(m)).collect());
    let to = drop_down(half_hours.iter().map(|&m| format::clock_time(m)).collect());
    from.kit().set_accessible_name(strings::QUIET_FROM);
    to.kit().set_accessible_name(strings::QUIET_TO);
    let critical = switch();
    let combine = drop_down(COALESCE_MINUTE_CHOICES.iter().map(|&m| strings::minutes_choice(m)).collect());
    let status: Rc<Cell<ToastSetting>> = Rc::new(Cell::new(ToastSetting::Unknown));
    let snooze_choice: Rc<Cell<usize>> = Rc::new(Cell::new(0));
    let services = page.base.services.clone();
    let blocked = {
        let status = status.clone();
        move || matches!(status.get(), ToastSetting::DisabledForApplication | ToastSetting::DisabledForUser | ToastSetting::DisabledByGroupPolicy)
    };
    let paint_status: Painter = {
        let status = status.clone();
        Rc::new(move |g, x, cy, dpi| {
            let (text, level) = match status.get() {
                ToastSetting::Enabled => (strings::NOTIFICATIONS_ALLOWED, Some(Level::Ok)),
                ToastSetting::DisabledForApplication => (strings::NOTIFICATIONS_OFF_FOR_APP, Some(Level::Medium)),
                ToastSetting::DisabledForUser => (strings::NOTIFICATIONS_OFF_FOR_USER, Some(Level::Medium)),
                ToastSetting::DisabledByGroupPolicy => (strings::NOTIFICATIONS_OFF_BY_POLICY, Some(Level::Medium)),
                _ => (strings::NOTIFICATIONS_UNKNOWN, None),
            };
            let body = theme::font(FontRole::Body, dpi);
            let s = dpi as f32 / 96.0;
            if let Some(g) = g {
                let t = theme::tokens();
                match level {
                    Some(shape) => draw::severity(g, shape, x, cy - 8.0 * s, 16, dpi, t.level_colors(shape).0, t.surface),
                    None => draw::state(g, StateIcon::Skipped, x, cy - 8.0 * s, 16, dpi, t.text3),
                }
                draw::text(g, text, &body, x + 24.0 * s, cy, t.text2);
            }
            24.0 * s + draw::text_width(text, &body) as f32
        })
    };
    let quiet_on = {
        let quiet = quiet.clone();
        move || quiet.checked()
    };
    let notifier = services.notifier.clone();
    let notifier2 = services.notifier.clone();
    let notifier3 = services.notifier.clone();
    let rows = vec![
        SettingRow {
            helper: Some(Rc::new(move || notifier.last_error().map(|e| strings::last_notification_failed(&e)))),
            helper_warns: Some(Rc::new(move || notifier2.last_error().is_some())),
            ..SettingRow::new(
                strings::SETTING_WINDOWS_NOTIFICATIONS,
                vec![RowItem { painter: Some(paint_status), ..Default::default() }, RowItem { control: Some(RowControl::Button(open_settings.clone())), shown: Some(Rc::new(blocked)), ..Default::default() }],
            )
        },
        SettingRow {
            helper: Some(Rc::new(move || Some(if notifier3.is_snoozed() { strings::snoozed_until(notifier3.snooze_until_utc()) } else { strings::SETTING_SNOOZE_HELP.to_string() }))),
            ..SettingRow::new(strings::SETTING_SNOOZE, vec![RowItem::control(RowControl::Drop(snooze.clone()))])
        },
        SettingRow::new(
            strings::SETTING_QUIET_HOURS,
            vec![
                caption_item(strings::QUIET_FROM, quiet_on.clone()),
                RowItem::control(RowControl::Drop(from.clone())),
                caption_item(strings::QUIET_TO, quiet_on),
                RowItem::control(RowControl::Drop(to.clone())),
                RowItem::control(RowControl::Switch(quiet.clone())),
            ],
        )
        .help(strings::SETTING_QUIET_HOURS_HELP),
        SettingRow::new(strings::SETTING_QUIET_CRITICAL, vec![RowItem::control(RowControl::Switch(critical.clone()))]).help(strings::SETTING_QUIET_CRITICAL_HELP),
        SettingRow::new(strings::SETTING_COMBINE, vec![RowItem::control(RowControl::Drop(combine.clone()))]).help(strings::SETTING_COMBINE_HELP),
    ];
    section.set_rows(rows);
    // Reading order: the switch comes before the times it enables.
    unsafe { SetWindowPos(quiet.kit().hwnd(), snooze.kit().hwnd(), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE) };

    open_settings.on_click.set(|| super::open("ms-settings:notifications"));
    let set_quiet_enabled = {
        let (from, to, critical, quiet) = (from.clone(), to.clone(), critical.clone(), quiet.clone());
        Rc::new(move || {
            let on = quiet.checked();
            from.kit().set_enabled(on);
            to.kit().set_enabled(on);
            critical.kit().set_enabled(on);
        })
    };
    {
        let (snooze_control, choice) = (snooze.clone(), snooze_choice.clone());
        snooze.on_selection_changed.set(handler(&section, move |s| {
            choice.set(snooze_control.selected_index());
            let notifier = s.base.services().notifier.clone();
            match choice.get() {
                1 => notifier.snooze(Some(3600.0)),
                2 => notifier.snooze(Some(4.0 * 3600.0)),
                3 => notifier.snooze_until(time::now().to_local().date().add_days(1).add_ticks(8 * time::TICKS_PER_HOUR).to_utc()),
                _ => notifier.snooze(None),
            }
            s.save();
        }));
    }
    {
        let (control, set_quiet_enabled) = (quiet.clone(), set_quiet_enabled.clone());
        quiet.on_checked_changed.set(handler(&section, move |s| {
            s.base.services().settings_mut().quiet_hours_enabled = control.checked();
            set_quiet_enabled();
            s.save();
        }));
    }
    {
        let (control, hours) = (from.clone(), half_hours.clone());
        from.on_selection_changed.set(handler(&section, move |s| {
            s.base.services().settings_mut().quiet_hours_start = hours[control.selected_index()];
            s.save();
        }));
    }
    {
        let (control, hours) = (to.clone(), half_hours.clone());
        to.on_selection_changed.set(handler(&section, move |s| {
            s.base.services().settings_mut().quiet_hours_end = hours[control.selected_index()];
            s.save();
        }));
    }
    {
        let control = critical.clone();
        critical.on_checked_changed.set(handler(&section, move |s| {
            s.base.services().settings_mut().quiet_hours_allow_critical = control.checked();
            s.save();
        }));
    }
    {
        let control = combine.clone();
        combine.on_selection_changed.set(handler(&section, move |s| {
            s.base.services().settings_mut().coalesce_minutes = COALESCE_MINUTE_CHOICES[control.selected_index().min(COALESCE_MINUTE_CHOICES.len() - 1)];
            s.save();
        }));
    }
    {
        let status = status.clone();
        *section.before_activate.borrow_mut() = Some(Box::new(move |s| {
            // The Windows setting is read on the UI thread when the section is shown.
            let services = s.base.services();
            status.set(if services.demo_mode { ToastSetting::Enabled } else { services.notifier.query_windows_setting() });
        }));
    }
    section.set_reload(move |s| {
        let services = s.base.services();
        let settings = services.settings().clone();
        let notifier = &services.notifier;
        if !notifier.is_snoozed() {
            snooze_choice.set(0);
        }
        let index = if !notifier.is_snoozed() {
            0
        } else if snooze_choice.get() > 0 {
            snooze_choice.get()
        } else {
            let left = notifier.snooze_until_utc().seconds_since(time::now());
            if left <= 3600.0 {
                1
            } else if left <= 4.0 * 3600.0 {
                2
            } else {
                3
            }
        };
        snooze.set_selected_index(index);
        quiet.set_checked(settings.quiet_hours_enabled);
        from.set_selected_index(half_hours.iter().position(|&m| m == settings.quiet_hours_start).unwrap_or(0));
        to.set_selected_index(half_hours.iter().position(|&m| m == settings.quiet_hours_end).unwrap_or(0));
        critical.set_checked(settings.quiet_hours_allow_critical);
        combine.set_selected_index(COALESCE_MINUTE_CHOICES.iter().position(|&m| m == settings.coalesce_minutes).unwrap_or(0));
        set_quiet_enabled();
    });
    section
}

fn monitoring(page: &Rc<SettingsPage>) -> Rc<RowsSection> {
    let section = RowsSection::create(page, "monitoring", strings::INTRO_MONITORING);
    let history = drop_down(HISTORY_DAY_CHOICES.iter().map(|&d| strings::days_choice(d)).collect());
    let chkdsk = switch();
    let removable = switch();
    let interval = drop_down(HEALTH_INTERVAL_CHOICES.iter().map(|&m| strings::minutes_choice(m)).collect());
    let temperature = drop_down(TEMPERATURE_CHOICES.iter().map(|&c| format::temperature(c as f64)).collect());
    let low_space = drop_down(LOW_SPACE_CHOICES.iter().map(|&p| strings::percent_choice(p)).collect());
    section.set_rows(vec![
        SettingRow::new(strings::SETTING_HISTORY, vec![RowItem::control(RowControl::Drop(history.clone()))]).help(strings::SETTING_HISTORY_HELP),
        SettingRow::new(strings::SETTING_INCLUDE_CHKDSK, vec![RowItem::control(RowControl::Switch(chkdsk.clone()))]).help(strings::SETTING_INCLUDE_CHKDSK_HELP),
        SettingRow::new(strings::SETTING_REMOVABLE, vec![RowItem::control(RowControl::Switch(removable.clone()))]).help(strings::SETTING_REMOVABLE_HELP),
        SettingRow::new(strings::SETTING_HEALTH_INTERVAL, vec![RowItem::control(RowControl::Drop(interval.clone()))]).help(strings::SETTING_HEALTH_INTERVAL_HELP),
        SettingRow::new(strings::SETTING_TEMPERATURE, vec![RowItem::control(RowControl::Drop(temperature.clone()))]).help(strings::SETTING_TEMPERATURE_HELP),
        SettingRow::new(strings::SETTING_LOW_SPACE, vec![RowItem::control(RowControl::Drop(low_space.clone()))]).help(strings::SETTING_LOW_SPACE_HELP),
    ]);
    fn pick(choices: &[i32], drop: &DropDown) -> i32 {
        choices[drop.selected_index().min(choices.len() - 1)]
    }
    /// Applies a change, then reloads history (what counts as an event changed) or re-evaluates drives.
    fn apply(s: &RowsSection, events: bool) {
        let services = s.base.services();
        if events { services.save_and_reload_events() } else { services.save_and_refresh_drives() }
    }
    {
        let c = history.clone();
        history.on_selection_changed.set(handler(&section, move |s| {
            s.base.services().settings_mut().history_days = pick(&HISTORY_DAY_CHOICES, &c);
            apply(s, true);
        }));
    }
    {
        let c = chkdsk.clone();
        chkdsk.on_checked_changed.set(handler(&section, move |s| {
            s.base.services().settings_mut().include_chkdsk_events = c.checked();
            apply(s, true);
        }));
    }
    {
        let c = removable.clone();
        removable.on_checked_changed.set(handler(&section, move |s| {
            s.base.services().settings_mut().reduce_removable_severity = c.checked();
            apply(s, true);
        }));
    }
    {
        let c = interval.clone();
        interval.on_selection_changed.set(handler(&section, move |s| {
            s.base.services().settings_mut().health_interval_minutes = pick(&HEALTH_INTERVAL_CHOICES, &c);
            apply(s, false);
        }));
    }
    {
        let c = temperature.clone();
        temperature.on_selection_changed.set(handler(&section, move |s| {
            s.base.services().settings_mut().temperature_warning_c = pick(&TEMPERATURE_CHOICES, &c);
            apply(s, false);
        }));
    }
    {
        let c = low_space.clone();
        low_space.on_selection_changed.set(handler(&section, move |s| {
            s.base.services().settings_mut().low_space_percent = pick(&LOW_SPACE_CHOICES, &c);
            apply(s, false);
        }));
    }
    section.set_reload(move |s| {
        let settings = s.base.services().settings().clone();
        let index = |choices: &[i32], value: i32| choices.iter().position(|&c| c == value).unwrap_or(0);
        history.set_selected_index(index(&HISTORY_DAY_CHOICES, settings.history_days));
        chkdsk.set_checked(settings.include_chkdsk_events);
        removable.set_checked(settings.reduce_removable_severity);
        interval.set_selected_index(index(&HEALTH_INTERVAL_CHOICES, settings.health_interval_minutes));
        temperature.set_selected_index(index(&TEMPERATURE_CHOICES, settings.temperature_warning_c));
        low_space.set_selected_index(index(&LOW_SPACE_CHOICES, settings.low_space_percent));
    });
    section
}

/// "Microsoft Windows NT 10.0.26100.0", as .NET's Environment.OSVersion.VersionString.
fn windows_version() -> String {
    #[repr(C)]
    struct OsVersionInfo {
        size: u32,
        major: u32,
        minor: u32,
        build: u32,
        platform: u32,
        service_pack: [u16; 128],
    }
    #[link(name = "ntdll", kind = "raw-dylib")]
    unsafe extern "system" {
        fn RtlGetVersion(info: *mut OsVersionInfo) -> i32;
    }
    let mut info = OsVersionInfo { size: size_of::<OsVersionInfo>() as u32, major: 0, minor: 0, build: 0, platform: 0, service_pack: [0; 128] };
    unsafe { RtlGetVersion(&mut info) };
    format!("Microsoft Windows NT {}.{}.{}.0", info.major, info.minor, info.build)
}

/// Runs `--self-check` in a child process (its output in a temporary file) and returns the output.
fn capture_self_check() -> String {
    use std::os::windows::process::CommandExt;
    let file = std::env::temp_dir().join(format!("diskmonitor-selfcheck-{}-{}.txt", std::process::id(), time::UtcTime::now().ticks()));
    let result = std::process::Command::new(paths::exe_path()).arg("--self-check").arg("--output").arg(&file).creation_flags(0x0800_0000).spawn();
    let output = match result {
        Ok(mut child) => {
            let started = std::time::Instant::now();
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) if started.elapsed() < std::time::Duration::from_secs(120) => std::thread::sleep(std::time::Duration::from_millis(100)),
                    _ => {
                        let _ = child.kill();
                        break;
                    }
                }
            }
            std::fs::read_to_string(&file).unwrap_or_default()
        }
        Err(error) => {
            errlog::write("Self-check", &error.to_string());
            error.to_string()
        }
    };
    let _ = std::fs::remove_file(&file);
    output
}

fn advanced(page: &Rc<SettingsPage>) -> Rc<RowsSection> {
    let section = RowsSection::create(page, "advanced", strings::INTRO_ADVANCED);
    let logs = Button::new(strings::OPEN_LOGS, ButtonVariant::Secondary);
    let data = Button::new(strings::OPEN_DATA, ButtonVariant::Secondary);
    let self_check = Button::new(strings::RUN_SELF_CHECK, ButtonVariant::Secondary);
    let report = Button::new(strings::COPY_SYSTEM_REPORT, ButtonVariant::Secondary);
    section.set_rows(vec![
        SettingRow::new(strings::SETTING_LOGS, vec![RowItem::control(RowControl::Button(logs.clone()))]).help(strings::SETTING_LOGS_HELP),
        SettingRow::new(strings::SETTING_DATA, vec![RowItem::control(RowControl::Button(data.clone()))]).help(strings::SETTING_DATA_HELP),
        SettingRow::new(strings::SETTING_DIAGNOSTICS, vec![RowItem::control(RowControl::Button(self_check.clone())), RowItem::control(RowControl::Button(report.clone()))]).help(strings::SETTING_DIAGNOSTICS_HELP),
    ]);
    fn open_folder(path: &std::path::Path) {
        if let Err(error) = std::fs::create_dir_all(path) {
            errlog::write("Open folder", &error.to_string());
            return;
        }
        super::open(&path.to_string_lossy());
    }
    logs.on_click.set(|| open_folder(&paths::log_dir()));
    data.on_click.set(|| open_folder(paths::data_dir()));
    let run = |report_mode: bool| {
        let (check_button, report_button) = (self_check.clone(), report.clone());
        move || {
            if check_button.busy() || report_button.busy() {
                return;
            }
            let button = if report_mode { report_button.clone() } else { check_button.clone() };
            button.set_busy(true);
            std::thread::spawn(move || {
                let output = capture_self_check();
                win::post(move || {
                    with_page(|page| page.self_check_finished(report_mode, output));
                });
            });
        }
    };
    self_check.on_click.set(run(false));
    report.on_click.set(run(true));
    section.set_reload(|_| {});
    *page.advanced_buttons.borrow_mut() = Some((self_check, report));
    section
}

// --- updates ----------------------------------------------------------------------------------------------

pub struct UpdatesSection {
    base: SectionBase,
    card: Rc<UpdateCard>,
}

impl UpdatesSection {
    fn create(page: &Rc<SettingsPage>) -> Rc<UpdatesSection> {
        let section = Rc::new_cyclic(|me: &Weak<UpdatesSection>| UpdatesSection { base: SectionBase::new(page, "updates", Some(strings::INTRO_UPDATES)), card: UpdateCard::new(me.clone()) });
        let hwnd = control::create_hidden(&section, page.base.kit.hwnd());
        section.card.build(hwnd);
        section
    }
}

impl SectionView for UpdatesSection {
    fn base(&self) -> &SectionBase {
        &self.base
    }

    fn reload(&self) {
        self.base.load(|| self.card.reload());
    }

    fn activate(&self) {
        self.reload();
        let updates = &self.base.services().updates;
        if updates.last_result().is_none() && !updates.is_checking() {
            self.card.start_check();
        }
    }

    fn on_refresh(&self, reasons: u32) {
        // A run holds updates back: its start and end matter here, its progress does not.
        let run_changed = reasons & reason::CHKDSK != 0 && self.card.chkdsk_running.get() != self.base.services().chkdsk.is_running();
        if reasons & (reason::SETTINGS | reason::UPDATES) != 0 || run_changed {
            self.reload();
        }
    }

    fn arrange_content(&self, width: i32, top: i32) -> i32 {
        let height = self.card.measure();
        self.card.kit.set_bounds(0, top, width, height);
        self.card.on_layout();
        top + height
    }

    fn start_check(&self) {
        self.card.start_check();
    }
}

impl KitControl for UpdatesSection {
    fn kit(&self) -> &Kit {
        &self.base.kit
    }

    fn paint(&self, g: &mut Graphics) {
        self.base.paint(g);
    }

    fn on_child_layout(&self) {
        self.base.relayout();
    }
}

/// The update card: version, status line, progress, actions, then the automatic-check row.
pub struct UpdateCard {
    kit: Kit,
    section: Weak<UpdatesSection>,
    check: Rc<Button>,
    download: Rc<Button>,
    install: Rc<Button>,
    notes: Rc<Link>,
    auto: Rc<Switch>,
    failure: RefCell<Option<String>>,
    working: Cell<bool>,
    /// Whether a scan or repair was running at the last reload.
    chkdsk_running: Cell<bool>,
}

impl UpdateCard {
    fn new(section: Weak<UpdatesSection>) -> Rc<UpdateCard> {
        let check = Button::new(strings::CHECK_NOW, ButtonVariant::Secondary);
        check.set_icon(Some(IconName::Refresh));
        let download = Button::new(strings::DOWNLOAD_INSTALL, ButtonVariant::Primary);
        download.set_icon(Some(IconName::Download));
        let install = Button::new(strings::INSTALL_APP, ButtonVariant::Secondary);
        let notes = Link::new();
        notes.set_text(strings::RELEASE_NOTES);
        notes.role.set(FontRole::Body);
        let card = Rc::new(UpdateCard { kit: Kit::interactive(), section, check, download, install, notes, auto: Switch::new(), failure: RefCell::new(None), working: Cell::new(false), chkdsk_running: Cell::new(false) });
        card.kit.set_tab_stop(false);
        card.kit.set_backdrop(control::bg);
        card
    }

    fn build(self: &Rc<Self>, parent: HWND) {
        let hwnd = control::create(self, parent, 0, 0, 0, 0);
        for button in [&self.check, &self.download, &self.install] {
            button.kit().set_backdrop(control::surface);
            control::create(button, hwnd, 0, 0, 0, 0);
        }
        control::create(&self.notes, hwnd, 0, 0, 0, 0);
        self.auto.kit().set_backdrop(control::surface);
        control::create(&self.auto, hwnd, 0, 0, 0, 0);
        let on = |action: fn(&UpdateCard)| {
            let weak = Rc::downgrade(self);
            move || {
                if let Some(card) = weak.upgrade() {
                    action(&card);
                }
            }
        };
        self.check.on_click.set(on(|c| c.start_check()));
        self.download.on_click.set(on(|c| c.install(false)));
        self.install.on_click.set(on(|c| c.confirm_install()));
        self.notes.on_click.set(on(|c| {
            let url = c.services().updates.last_result().and_then(|r| r.release_url.clone()).unwrap_or_else(|| RELEASES_URL.to_string());
            super::open(&url);
        }));
        self.auto.on_checked_changed.set(on(|c| {
            if let Some(section) = c.section.upgrade()
                && !section.base.loading.get()
            {
                let services = c.services();
                services.settings_mut().auto_check_updates = c.auto.checked();
                services.save_settings();
            }
        }));
    }

    fn services(&self) -> Arc<AppServices> {
        self.section.upgrade().map(|s| s.base.services()).expect("the section outlives its card")
    }

    fn downloading(&self) -> bool {
        self.services().updates.is_downloading()
    }

    fn buttons_top(&self) -> i32 {
        self.kit.s(if self.downloading() { 90 } else { 72 })
    }

    fn block_bottom(&self) -> i32 {
        self.buttons_top() + self.kit.s(32) + self.kit.s(16)
    }

    fn measure(&self) -> i32 {
        self.block_bottom() + self.kit.s(56)
    }

    fn reload(&self) {
        let services = self.services();
        let updates = &services.updates;
        let result = updates.last_result();
        let working = self.working.get();
        // Installing ends the app, and CHKDSK with it: not during a scan or a repair.
        let scanning = services.chkdsk.is_running();
        self.chkdsk_running.set(scanning);
        for button in [&self.download, &self.install] {
            *button.disabled_reason.borrow_mut() = scanning.then(|| strings::UPDATE_WAITS_FOR_SCAN.to_string());
        }
        self.check.set_busy(updates.is_checking());
        self.check.kit().set_enabled(!working && !updates.is_downloading());
        self.download.kit().set_visible(result.as_ref().is_some_and(|r| r.can_download));
        self.download.kit().set_enabled(!working && !updates.is_checking() && !scanning);
        self.install.kit().set_visible(!paths::is_installed_build() && result.as_ref().is_some_and(|r| r.can_install));
        self.install.kit().set_enabled(!working && !updates.is_checking() && !scanning);
        self.auto.set_checked(services.settings().auto_check_updates);
        if let Some(section) = self.section.upgrade() {
            section.base.relayout();
        }
        self.on_layout();
        self.kit.invalidate();
    }

    fn start_check(&self) {
        let services = self.services();
        if services.demo_mode || services.updates.is_checking() || self.working.get() {
            return;
        }
        *self.failure.borrow_mut() = None;
        std::thread::spawn(move || {
            services.updates.check(false);
            win::post(|| with_page(|page| page.reload_updates()));
        });
    }

    fn confirm_install(&self) {
        let Some(section) = self.section.upgrade() else {
            return;
        };
        let dialog = KitDialog::new(strings::INSTALL_TITLE, 480, 0)
            .paragraph(strings::INSTALL_TEXT, FontRole::Body, false)
            .button(DialogButton::new(strings::CANCEL, ButtonVariant::Secondary, 0).focused())
            .button(DialogButton::new(strings::INSTALL_CONFIRM, ButtonVariant::Primary, 1));
        if dialog.show_over(section.base.nav().window()) == 1 {
            self.install(true);
        }
    }

    /// Downloads the signed update (or installer), has it verified and started, then exits for it.
    fn install(&self, installer: bool) {
        let services = self.services();
        if self.working.get() || services.demo_mode || services.chkdsk.is_running() {
            return;
        }
        self.working.set(true);
        *self.failure.borrow_mut() = None;
        self.reload();
        std::thread::spawn(move || {
            let updates = &services.updates;
            let downloaded = if installer { updates.download_installer() } else { updates.download_latest() };
            let result = downloaded.and_then(|path| {
                // One may have started during the download.
                if services.chkdsk.is_running() { Err(dm_core::Error::msg(strings::UPDATE_WAITS_FOR_SCAN)) } else { updates.install_downloaded_update(&path) }
            });
            let outcome = result.map_err(|e| e.to_string());
            win::post(move || {
                with_page(|page| page.update_installed(outcome));
            });
        });
    }

    fn finished(&self, outcome: Result<(), String>) {
        self.working.set(false);
        match outcome {
            Ok(()) => {
                if let Some(section) = self.section.upgrade() {
                    section.base.nav().exit_for_update();
                }
            }
            Err(error) => {
                errlog::write("Update install", &error);
                *self.failure.borrow_mut() = Some(error);
                self.reload();
            }
        }
    }

    fn status(&self) -> String {
        let services = self.services();
        let updates = &services.updates;
        if updates.is_downloading() {
            return strings::update_downloading(updates.download_progress());
        }
        if updates.is_checking() {
            return strings::UPDATE_CHECKING.to_string();
        }
        if let Some(failure) = self.failure.borrow().as_ref() {
            return failure.clone();
        }
        updates.last_result().map_or_else(|| strings::UPDATE_NEVER_CHECKED.to_string(), |r| r.message.clone())
    }
}

impl KitControl for UpdateCard {
    fn kit(&self) -> &Kit {
        &self.kit
    }

    fn on_layout(&self) {
        let k = &self.kit;
        let mut x = k.s(16);
        let top = self.buttons_top();
        for button in [&self.check, &self.download, &self.install] {
            if !button.kit().visible() {
                continue;
            }
            button.size_to_content();
            button.kit().set_location(x, top);
            x += button.kit().width() + k.s(8);
        }
        let link_width = draw::text_width(&self.notes.text(), &k.font(FontRole::Body)) + k.s(4);
        self.notes.kit().set_bounds(x + k.s(8), top + k.s(6), link_width, k.s(20));
        self.auto.kit().set_bounds(k.width() - k.s(16) - k.s(40), self.block_bottom() + (k.s(56) - k.s(20)) / 2, k.s(40), k.s(20));
    }

    fn paint(&self, g: &mut Graphics) {
        let k = &self.kit;
        let t = k.t();
        let s = k.sc();
        let dpi = k.dpi();
        let width = k.width();
        surfaces::card(g, k.client(), None, dpi, false, false);
        let services = self.services();
        let updates = &services.updates;
        draw::text_max(g, &strings::version_line(&updates.current_version().to_string()), &k.font(FontRole::BodyStrong), 16.0 * s, 28.0 * s, t.text, width - k.s(32));
        draw::text_max(g, &self.status(), &k.font(FontRole::Body), 16.0 * s, 50.0 * s, t.text2, width - k.s(32));
        if updates.is_downloading() {
            graphics::progress_bar(g, RectF::new(16.0 * s, 66.0 * s, width as f32 - 32.0 * s, 8.0 * s), Some(updates.download_progress() / 100.0), win::now_ms(), None);
        }
        let block_bottom = self.block_bottom();
        let line = (block_bottom as f32).floor() + 0.5;
        draw::line(g, t.stroke, s, 16.0 * s, line, width as f32 - 16.0 * s, line);
        let content = 20.0 * s + 16.0 * s;
        let top = block_bottom as f32 + (56.0 * s - content) / 2.0;
        let text_width = width - k.s(16 + 16 + 40 + 16);
        draw::text_max(g, strings::SETTING_AUTO_UPDATE, &k.font(FontRole::Body), 16.0 * s, top + 10.0 * s, t.text, text_width);
        draw::text_max(g, strings::SETTING_AUTO_UPDATE_HELP, &k.font(FontRole::Caption), 16.0 * s, top + 28.0 * s, t.text3, text_width);
    }

    fn activates_on_keys(&self) -> bool {
        false
    }

    fn focus_ring_visible(&self) -> bool {
        false
    }
}

// --- about --------------------------------------------------------------------------------------------------

pub struct AboutSection {
    base: SectionBase,
    card: Rc<AboutCard>,
}

impl AboutSection {
    fn create(page: &Rc<SettingsPage>) -> Rc<AboutSection> {
        let section = Rc::new_cyclic(|me: &Weak<AboutSection>| AboutSection { base: SectionBase::new(page, "about", None), card: AboutCard::new(me.clone()) });
        let hwnd = control::create_hidden(&section, page.base.kit.hwnd());
        section.card.build(hwnd);
        section
    }
}

impl SectionView for AboutSection {
    fn base(&self) -> &SectionBase {
        &self.base
    }

    fn reload(&self) {
        self.card.kit.invalidate();
    }

    fn arrange_content(&self, width: i32, top: i32) -> i32 {
        let height = self.card.measure(width);
        self.card.kit.set_bounds(0, top, width, height);
        self.card.on_layout();
        top + height
    }
}

impl KitControl for AboutSection {
    fn kit(&self) -> &Kit {
        &self.base.kit
    }

    fn paint(&self, g: &mut Graphics) {
        self.base.paint(g);
    }
}

pub struct AboutCard {
    kit: Kit,
    section: Weak<AboutSection>,
    links: [Rc<Link>; 3],
}

impl AboutCard {
    fn new(section: Weak<AboutSection>) -> Rc<AboutCard> {
        let link = |text: &str| {
            let link = Link::new();
            link.set_text(text);
            link.role.set(FontRole::Body);
            link
        };
        let card = Rc::new(AboutCard { kit: Kit::interactive(), section, links: [link(strings::LINK_WEBSITE), link(strings::RELEASE_NOTES), link(strings::LINK_LICENCES)] });
        card.kit.set_tab_stop(false);
        card.kit.set_backdrop(control::bg);
        card
    }

    fn build(self: &Rc<Self>, parent: HWND) {
        let hwnd = control::create(self, parent, 0, 0, 0, 0);
        for link in &self.links {
            control::create(link, hwnd, 0, 0, 0, 0);
        }
        self.links[0].on_click.set(|| super::open(REPOSITORY_URL));
        self.links[1].on_click.set(|| super::open(RELEASES_URL));
        self.links[2].on_click.set(|| {
            // A portable copy has no such file, and a PC may have no program for it.
            let notices = paths::exe_path().with_file_name("THIRD-PARTY-NOTICES.md");
            if !(notices.is_file() && super::try_open(&notices.to_string_lossy())) {
                super::open(&format!("{REPOSITORY_URL}/blob/main/installer/THIRD-PARTY-NOTICES.md"));
            }
        });
    }

    fn privacy_lines(&self, width: i32) -> Vec<String> {
        draw::wrap(strings::ABOUT_PRIVACY, &self.kit.font(FontRole::Caption), self.kit.s(40).max(width - self.kit.s(32)))
    }

    fn measure(&self, width: i32) -> i32 {
        self.kit.s(128) + self.privacy_lines(width).len() as i32 * self.kit.s(16) + self.kit.s(16)
    }
}

impl KitControl for AboutCard {
    fn kit(&self) -> &Kit {
        &self.kit
    }

    fn on_layout(&self) {
        let k = &self.kit;
        let mut x = k.s(16);
        for link in &self.links {
            let width = draw::text_width(&link.text(), &k.font(FontRole::Body)) + k.s(4);
            link.kit().set_bounds(x, k.s(88), width, k.s(20));
            x += width + k.s(16);
        }
    }

    fn paint(&self, g: &mut Graphics) {
        let k = &self.kit;
        let t = k.t();
        let s = k.sc();
        let width = k.width();
        surfaces::card(g, k.client(), None, k.dpi(), false, false);
        icon_art::paint(g, 16.0 * s, 16.0 * s, 48.0 * s);
        draw::text_max(g, strings::APP_NAME, &k.font(FontRole::Subtitle), 80.0 * s, 28.0 * s, t.text, width - k.s(96));
        let version = self.section.upgrade().map(|sec| sec.base.services().updates.current_version().to_string()).unwrap_or_default();
        draw::text_max(g, &strings::version_line(&version), &k.font(FontRole::Body), 80.0 * s, 52.0 * s, t.text2, width - k.s(96));
        let kind = format!(
            "{}{}{}",
            if paths::is_installed_build() { strings::ABOUT_INSTALLED } else { strings::ABOUT_PORTABLE },
            strings::SEPARATOR,
            if elevation::is_elevated() { strings::ABOUT_ADMIN } else { strings::ABOUT_STANDARD }
        );
        draw::text_max(g, &kind, &k.font(FontRole::Caption), 80.0 * s, 72.0 * s, t.text3, width - k.s(96));
        for (i, line) in self.privacy_lines(width).iter().enumerate() {
            draw::text(g, line, &k.font(FontRole::Caption), 16.0 * s, (128.0 + 8.0 + 16.0 * i as f32) * s, t.text2);
        }
    }

    fn activates_on_keys(&self) -> bool {
        false
    }

    fn focus_ring_visible(&self) -> bool {
        false
    }
}

// --- the section list and the page ------------------------------------------------------------------------

/// The section list: 168 px wide, one 36 px item per section.
pub struct SectionList {
    kit: Kit,
    page: Weak<SettingsPage>,
    hover: Cell<i32>,
}

impl SectionList {
    fn new(page: Weak<SettingsPage>) -> Rc<SectionList> {
        Rc::new(SectionList { kit: Kit::interactive(), page, hover: Cell::new(-1) })
    }
}

impl KitControl for SectionList {
    fn accessible_role(&self) -> Option<u32> {
        Some(crate::ui::access::role::LIST)
    }

    fn accessible_name(&self) -> String {
        strings::PAGE_SETTINGS.to_string()
    }

    fn accessible_value(&self) -> Option<String> {
        self.page.upgrade().map(|p| section_title(p.current_section()).to_string())
    }

    fn kit(&self) -> &Kit {
        &self.kit
    }

    fn on_key_down(&self, vk: u32) -> bool {
        let Some(page) = self.page.upgrade() else {
            return false;
        };
        let count = SECTION_KEYS.len() as i32;
        let index = SECTION_KEYS.iter().position(|k| *k == page.current_section()).map_or(0, |i| i as i32);
        let next = match vk as u16 {
            VK_UP => (index - 1).max(0),
            VK_DOWN => (index + 1).min(count - 1),
            VK_HOME => 0,
            VK_END => count - 1,
            _ => return false,
        };
        page.show_section(SECTION_KEYS[next as usize]);
        true
    }

    fn on_mouse_move(&self, _x: i32, y: i32) {
        let index = y / self.kit.s(36);
        let index = if index >= 0 && (index as usize) < SECTION_KEYS.len() { index } else { -1 };
        if index != self.hover.get() {
            self.hover.set(index);
            self.kit.invalidate();
        }
    }

    fn on_mouse_leave(&self) {
        self.hover.set(-1);
        self.kit.invalidate();
    }

    fn on_click(&self) {
        let (_, y) = self.kit.click_point();
        let index = y / self.kit.s(36);
        if index >= 0
            && (index as usize) < SECTION_KEYS.len()
            && let Some(page) = self.page.upgrade()
        {
            page.show_section(SECTION_KEYS[index as usize]);
        }
    }

    fn activates_on_keys(&self) -> bool {
        false
    }

    fn focus_ring_visible(&self) -> bool {
        false
    }

    fn paint(&self, g: &mut Graphics) {
        let Some(page) = self.page.upgrade() else {
            return;
        };
        let k = &self.kit;
        let t = k.t();
        let s = k.sc();
        let dpi = k.dpi();
        let current = page.current_section();
        let update_ready = page.base.services.updates.last_result().is_some_and(|r| r.can_download);
        for (i, key) in SECTION_KEYS.iter().enumerate() {
            let r = RectF::new(0.0, i as f32 * 36.0 * s, k.width() as f32, 36.0 * s);
            let selected = *key == current;
            if selected {
                draw::fill_rounded(g, r, 4.0 * s, t.selected);
                draw::fill_rounded(g, RectF::new(r.x, r.y + 10.0 * s, 3.0 * s, 16.0 * s), 1.5 * s, t.accent);
            } else if i as i32 == self.hover.get() {
                draw::fill_rounded(g, r, 4.0 * s, t.hover);
                draw::fill_rounded(g, RectF::new(r.x, r.y + 10.0 * s, 3.0 * s, 16.0 * s), 1.5 * s, if t.is_high_contrast { t.accent } else { t.stroke_strong });
            }
            let label = section_title(key);
            let font = k.font(if selected { FontRole::BodyStrong } else { FontRole::Body });
            draw::text_max(g, label, &font, 16.0 * s, r.y + 18.0 * s, if selected { t.on_selected } else { t.text }, (r.w - 32.0 * s) as i32);
            if *key == "updates" && update_ready {
                draw::circle(g, if selected && t.is_high_contrast { t.on_selected } else { t.accent }, 16.0 * s + draw::text_width(label, &font) as f32 + 8.0 * s, r.y + 18.0 * s, 3.0 * s);
            }
            if selected && k.show_focus() {
                draw::focus_ring(g, r, 4.0 * s, dpi);
            }
        }
    }
}

pub struct SettingsPage {
    base: PageBase,
    list: Rc<SectionList>,
    views: RefCell<HashMap<&'static str, Rc<dyn SectionView>>>,
    view: RefCell<Option<Rc<dyn SectionView>>>,
    advanced_buttons: RefCell<Option<(Rc<Button>, Rc<Button>)>>,
    updates: RefCell<Option<Rc<UpdatesSection>>>,
    me: Weak<SettingsPage>,
}

impl SettingsPage {
    pub fn create(services: &Arc<AppServices>, nav: &Nav, parent: HWND) -> Rc<dyn Page> {
        let page = Rc::new_cyclic(|me: &Weak<SettingsPage>| SettingsPage {
            base: PageBase::new(services, nav),
            list: SectionList::new(me.clone()),
            views: RefCell::new(HashMap::new()),
            view: RefCell::new(None),
            advanced_buttons: RefCell::new(None),
            updates: RefCell::new(None),
            me: me.clone(),
        });
        PAGE.with(|p| *p.borrow_mut() = Rc::downgrade(&page));
        let hwnd = control::create_hidden(&page, parent);
        control::create(&page.list, hwnd, 0, 0, 0, 0);
        let first = page.view_for(SECTION_KEYS[0]);
        first.base().kit.set_visible(true);
        *page.view.borrow_mut() = Some(first);
        page
    }

    fn current(&self) -> Rc<dyn SectionView> {
        self.view.borrow().clone().expect("a section is always shown")
    }

    pub fn current_section(&self) -> &'static str {
        self.view.borrow().as_ref().map_or("general", |v| v.base().key)
    }

    fn view_for(&self, key: &'static str) -> Rc<dyn SectionView> {
        if let Some(view) = self.views.borrow().get(key) {
            return view.clone();
        }
        let page = self.me.upgrade().expect("the page exists while it builds sections");
        let view: Rc<dyn SectionView> = match key {
            "general" => general(&page),
            "alerts" => alerts(&page),
            "notifications" => notifications(&page),
            "monitoring" => monitoring(&page),
            "rules" => rules::RulesSection::create(&page),
            "updates" => {
                let updates = UpdatesSection::create(&page);
                *self.updates.borrow_mut() = Some(updates.clone());
                updates
            }
            "advanced" => advanced(&page),
            _ => AboutSection::create(&page),
        };
        view.base().kit.set_visible(false);
        view.reload();
        self.views.borrow_mut().insert(key, view.clone());
        view
    }

    /// Shows a section (the list, a link, or Up and Down in the list).
    pub fn show_section(&self, key: &str) {
        let wanted = SECTION_KEYS.iter().find(|k| k.eq_ignore_ascii_case(key)).copied().unwrap_or(SECTION_KEYS[0]);
        if wanted == self.current_section() {
            return;
        }
        self.current().base().kit.set_visible(false);
        let view = self.view_for(wanted);
        *self.view.borrow_mut() = Some(view.clone());
        view.activate();
        view.base().kit.set_visible(true);
        self.list.kit.invalidate();
        self.list.kit.notify_access(false);
        self.base.request_layout();
        self.base.nav.ensure_visible(0, 1);
    }

    /// Harness hook: shows a section and, for Rules, the info bar under a rule.
    pub fn preview_section(&self, key: &str, rule_id: Option<&str>, info: Option<&str>, filter: Option<&str>) {
        self.show_section(key);
        if let (Some(rule), Some(info)) = (rule_id, info) {
            self.current().preview_info(rule, info, filter);
        }
    }

    fn reload_updates(&self) {
        if let Some(updates) = self.updates.borrow().as_ref() {
            updates.reload();
        }
    }

    fn update_installed(&self, outcome: Result<(), String>) {
        if let Some(updates) = self.updates.borrow().clone() {
            updates.card.finished(outcome);
        }
    }

    fn self_check_finished(&self, report: bool, output: String) {
        if let Some((check, copy)) = self.advanced_buttons.borrow().clone() {
            check.set_busy(false);
            copy.set_busy(false);
        }
        if report {
            let header = strings::system_report_header(&self.base.services.updates.current_version().to_string(), &windows_version());
            self.copy_text(&format!("{header}\r\n\r\n{output}"));
            return;
        }
        let text = output.replace("\r\n", "\n").replace('\n', "\r\n");
        let view = TextView::new(control::raised);
        let dialog = KitDialog::new(strings::SELF_CHECK_TITLE, 560, 0)
            .content(360, move |parent| view.create(parent, &text))
            .button(DialogButton::new(strings::COPY, ButtonVariant::Secondary, 1))
            .button(DialogButton::new(strings::BUTTON_CLOSE, ButtonVariant::Primary, 0).focused());
        if dialog.show_over(self.base.nav.window()) == 1 {
            self.copy_text(&output);
        }
    }

    fn copy_text(&self, text: &str) {
        if text.is_empty() {
            return;
        }
        if clipboard::set_text(self.base.kit.hwnd(), text) {
            self.base.nav.show_toast(InAppToast::new(None, strings::TOAST_COPIED, None));
        } else {
            errlog::write("Copy system report", "The clipboard is in use by another program.");
        }
    }
}

impl KitControl for SettingsPage {
    fn kit(&self) -> &Kit {
        &self.base.kit
    }

    fn on_child_layout(&self) {
        self.base.request_layout();
    }
}

impl Page for SettingsPage {
    fn base(&self) -> &PageBase {
        &self.base
    }

    fn key(&self) -> &'static str {
        "Settings"
    }

    fn title(&self) -> String {
        strings::PAGE_SETTINGS.to_string()
    }

    fn navigate(&self, argument: NavArg) {
        let NavArg::Settings { section, start_update_check } = argument else {
            return;
        };
        if let Some(section) = section {
            self.show_section(&section);
        }
        if start_update_check && self.current_section() == "updates" {
            self.current().start_check();
        }
    }

    fn activate(&self) {
        self.current().activate();
    }

    fn refresh_data(&self, reasons: u32) {
        self.list.kit.invalidate();
        self.current().on_refresh(reasons);
        self.base.request_layout();
    }

    fn focus_search(&self) -> bool {
        self.current().focus_filter()
    }

    fn arrange(&self, width: i32, _viewport_height: i32) -> i32 {
        let k = &self.base.kit;
        self.list.kit.set_bounds(0, 0, k.s(168), SECTION_KEYS.len() as i32 * k.s(36));
        let x = k.s(192);
        let section_width = k.s(240).max(width - x);
        let view = self.current();
        let height = view.arrange_content(section_width, view.base().content_top(section_width));
        view.base().kit.set_bounds(x, 0, section_width, height);
        height.max(self.list.kit.height())
    }
}

//! Drives: "How healthy is each drive, by its own account?" One card per physical drive: its
//! self-reported health, the few numbers that matter, its volumes, and nothing that needs a manual
//! (C# DrivesPage.cs).

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::{Rc, Weak};
use std::sync::Arc;

use dm_core::drives::{HealthStatus, PhysicalDisk};
use dm_core::events::Tier;
use dm_core::services::AppServices;
use dm_core::settings::AppSettings;
use dm_core::time::UtcTime;
use dm_core::{format, strings};
use windows_sys::Win32::Foundation::HWND;

use super::{EventFilter, Page, PageBase, reason};
use crate::kit::buttons::{Button, ButtonVariant, Link};
use crate::kit::control::{self, Kit, KitControl};
use crate::kit::popups;
use crate::kit::surfaces::{self, EmptyState};
use crate::kit::{badges, graphics, lists};
use crate::shell::Nav;
use crate::ui::draw;
use crate::ui::gdip::{Graphics, RectF};
use crate::ui::icons::IconName;
use crate::ui::theme::{FontRole, Level};

/// One tile of readings: label, value, out-of-range tier, tooltip.
#[derive(Clone)]
pub struct Tile {
    pub label: &'static str,
    pub value: String,
    pub flag: Option<Tier>,
    pub tip: &'static str,
}

/// The metric tiles of a disk: only readings it reports, in the table's order.
pub fn build_tiles(d: &PhysicalDisk, warning: i32) -> Vec<Tile> {
    let mut tiles = Vec::new();
    let mut add = |label, value: String, flag, tip| tiles.push(Tile { label, value, flag, tip });
    if let Some(temperature) = d.temperature_c {
        add(strings::TILE_TEMPERATURE, format::temperature(temperature), (temperature >= warning as f64).then_some(Tier::Medium), strings::TIP_TEMPERATURE);
    }
    if let Some(life) = d.life_remaining_percent {
        add(strings::TILE_LIFE, format::percent(life as f64), (life <= 10).then_some(Tier::Medium), strings::TIP_LIFE);
    }
    if let Some(hours) = d.power_on_hours {
        add(strings::TILE_POWER_ON, format::drive_age(hours), None, strings::TIP_POWER_ON);
    }
    if let Some(cycles) = d.power_cycles {
        add(strings::TILE_CYCLES, format::number(cycles), None, strings::TIP_CYCLES);
    }
    if let Some(written) = d.bytes_written {
        add(strings::TILE_WRITTEN, format::size(written), None, strings::TIP_WRITTEN);
    }
    if let Some(read) = d.bytes_read {
        add(strings::TILE_READ, format::size(read), None, strings::TIP_READ);
    }
    let counters = [
        (d.reallocated, strings::TILE_REALLOCATED, strings::TIP_REALLOCATED, true),
        (d.pending, strings::TILE_PENDING, strings::TIP_PENDING, true),
        (d.uncorrectable, strings::TILE_UNCORRECTABLE, strings::TIP_UNCORRECTABLE, true),
        (d.crc_errors, strings::TILE_CRC, strings::TIP_CRC, false),
        (d.media_errors, strings::TILE_MEDIA, strings::TIP_MEDIA, true),
        (d.unsafe_shutdowns, strings::TILE_UNSAFE, strings::TIP_UNSAFE, false),
    ];
    for (value, label, tip, flag) in counters {
        if let Some(v) = value {
            add(label, format::number(v), (flag && v > 0).then_some(Tier::Medium), tip);
        }
    }
    if let Some(spare) = d.available_spare_percent {
        let low = d.spare_threshold_percent.is_some_and(|threshold| spare < threshold);
        add(strings::TILE_SPARE, format::percent(spare as f64), low.then_some(Tier::Critical), strings::TIP_SPARE);
    }
    tiles
}

pub struct DrivesPage {
    base: PageBase,
    check: Rc<Button>,
    cards: RefCell<BTreeMap<i32, Rc<DriveCard>>>,
    looking: Rc<EmptyState>,
    pending_disk: Cell<Option<i32>>,
}

impl DrivesPage {
    pub fn create(services: &Arc<AppServices>, nav: &Nav, parent: HWND) -> Rc<dyn Page> {
        let check = Button::new(strings::CHECK_NOW, ButtonVariant::Secondary);
        check.set_icon(Some(IconName::Refresh));
        let looking = EmptyState::new();
        *looking.headline.borrow_mut() = strings::LOOKING_FOR_DRIVES.to_string();
        looking.loading.set(true);
        looking.icon_size.set(48);
        let page = Rc::new(DrivesPage { base: PageBase::new(services, nav), check, cards: RefCell::new(BTreeMap::new()), looking, pending_disk: Cell::new(None) });
        let hwnd = control::create_hidden(&page, parent);
        {
            let services = services.clone();
            page.check.on_click.set(move || services.drives.refresh_async());
        }
        page.looking.create(hwnd);
        page.looking.kit().set_visible(false);
        page
    }

    fn scroll_to_pending(&self) {
        let Some(disk) = self.pending_disk.get() else {
            return;
        };
        let card = self.cards.borrow().get(&disk).cloned();
        if let Some(card) = card {
            self.pending_disk.set(None);
            self.base.request_layout();
            let bounds = card.kit.bounds();
            self.base.nav.ensure_visible(bounds.top, bounds.bottom);
            card.kit.focus();
        }
    }
}

impl KitControl for DrivesPage {
    fn kit(&self) -> &Kit {
        &self.base.kit
    }

    fn on_child_layout(&self) {
        self.base.request_layout();
    }
}

impl Page for DrivesPage {
    fn base(&self) -> &PageBase {
        &self.base
    }

    fn key(&self) -> &'static str {
        "Drives"
    }

    fn title(&self) -> String {
        strings::PAGE_DRIVES.to_string()
    }

    fn toolbar(&self) -> Vec<Rc<Button>> {
        vec![self.check.clone()]
    }

    fn navigate(&self, argument: super::NavArg) {
        if let super::NavArg::Disk(disk) = argument {
            self.pending_disk.set(Some(disk));
            self.scroll_to_pending();
        }
    }

    fn refresh_data(&self, reasons: u32) {
        if reasons & (reason::DRIVES | reason::EVENTS | reason::SETTINGS) == 0 {
            return;
        }
        let services = &self.base.services;
        self.check.set_busy(services.drives.is_refreshing());
        let snapshot = services.drives.current();
        let none = snapshot.taken_utc.is_min() && snapshot.disks.is_empty();
        self.looking.kit().set_visible(none);
        let mut counts: HashMap<i32, i64> = HashMap::new();
        for item in services.events.snapshot().iter() {
            if let Some(disk) = item.disk_number {
                *counts.entry(disk).or_insert(0) += 1;
            }
        }
        let settings = services.settings().clone();
        let mut present = HashSet::new();
        let mut disks: Vec<&PhysicalDisk> = snapshot.disks.iter().collect();
        disks.sort_by_key(|d| d.number);
        for disk in disks {
            present.insert(disk.number);
            let existing = self.cards.borrow().get(&disk.number).cloned();
            let card = match existing {
                Some(card) => card,
                None => {
                    let card = DriveCard::create(&self.base.nav, self.base.kit.hwnd());
                    self.cards.borrow_mut().insert(disk.number, card.clone());
                    card
                }
            };
            card.update(disk, counts.get(&disk.number).copied().unwrap_or(0), &settings);
        }
        let gone: Vec<i32> = self.cards.borrow().keys().filter(|k| !present.contains(k)).copied().collect();
        for key in gone {
            if let Some(card) = self.cards.borrow_mut().remove(&key) {
                crate::ui::win::destroy(card.kit.hwnd());
            }
        }
        self.base.request_layout();
        self.scroll_to_pending();
    }

    fn arrange(&self, width: i32, viewport_height: i32) -> i32 {
        let k = &self.base.kit;
        if self.looking.kit().visible() {
            self.looking.kit().set_bounds(0, 0, width, viewport_height);
            return viewport_height;
        }
        let mut y = 0;
        for card in self.cards.borrow().values() {
            let height = card.measure(width);
            card.kit.set_bounds(0, y, width, height);
            y += height + k.s(12);
        }
        viewport_height.max(y - k.s(12))
    }
}

/// A drive card.
struct DriveCard {
    kit: Kit,
    nav: Nav,
    scan_buttons: RefCell<Vec<(String, Rc<Button>)>>,
    events_link: Rc<Link>,
    disk: RefCell<Option<PhysicalDisk>>,
    checked_utc: Cell<UtcTime>,
    event_count: Cell<i64>,
    history_days: Cell<i32>,
    low_space: Cell<i32>,
    tiles: RefCell<Vec<Tile>>,
    tile_rects: RefCell<Vec<RectF>>,
    hover_tile: Cell<i32>,
    me: Weak<DriveCard>,
}

impl DriveCard {
    fn create(nav: &Nav, parent: HWND) -> Rc<DriveCard> {
        let card = Rc::new_cyclic(|me| DriveCard {
            kit: Kit::interactive(),
            nav: nav.clone(),
            scan_buttons: RefCell::new(Vec::new()),
            events_link: Link::new(),
            disk: RefCell::new(None),
            checked_utc: Cell::new(UtcTime::MIN),
            event_count: Cell::new(0),
            history_days: Cell::new(30),
            low_space: Cell::new(0),
            tiles: RefCell::new(Vec::new()),
            tile_rects: RefCell::new(Vec::new()),
            hover_tile: Cell::new(-1),
            me: me.clone(),
        });
        card.kit.set_backdrop(control::bg);
        let hwnd = control::create(&card, parent, 0, 0, 0, 0);
        {
            let me = card.me.clone();
            card.events_link.on_click.set(move || {
                if let Some(card) = me.upgrade()
                    && let Some(number) = card.disk.borrow().as_ref().map(|d| d.number)
                {
                    card.nav.show_events(EventFilter { disk_number: Some(number), ..Default::default() });
                }
            });
        }
        control::create(&card.events_link, hwnd, 0, 0, 0, 0);
        card
    }

    fn update(&self, disk: &PhysicalDisk, events: i64, settings: &AppSettings) {
        *self.disk.borrow_mut() = Some(disk.clone());
        self.checked_utc.set(disk.health_read_utc);
        self.event_count.set(events);
        self.history_days.set(settings.history_days);
        self.low_space.set(settings.low_space_percent);
        *self.tiles.borrow_mut() = build_tiles(disk, settings.temperature_warning_c);

        let letters: HashSet<String> = disk.volumes.iter().filter(|v| v.supports_chkdsk()).map(|v| v.letter.clone()).collect();
        for volume in disk.volumes.iter().filter(|v| v.supports_chkdsk()) {
            let exists = self.scan_buttons.borrow().iter().any(|(l, _)| *l == volume.letter);
            if !exists {
                let letter = volume.letter.clone();
                let button = Button::new(strings::SCAN_ELLIPSIS, ButtonVariant::Subtle);
                button.set_compact(true);
                button.kit().set_backdrop(control::surface);
                button.set_accessible_name(&strings::action_scan_volume(&letter));
                let nav = self.nav.clone();
                let target = letter.clone();
                button.on_click.set(move || nav.show_check_disk(Some(&target), None));
                control::create(&button, self.kit.hwnd(), 0, 0, 0, 0);
                self.scan_buttons.borrow_mut().push((letter, button));
            }
        }
        self.scan_buttons.borrow_mut().retain(|(letter, button)| {
            let keep = letters.contains(letter);
            if !keep {
                crate::ui::win::destroy(button.kit().hwnd());
            }
            keep
        });
        self.events_link.set_text(&strings::events_in_last_days(events, settings.history_days));
        self.events_link.kit().set_visible(events > 0);
        self.kit.notify_access(false);
        self.on_layout();
        super::invalidate_all(self.kit.hwnd());
    }

    fn narrow(&self) -> bool {
        self.kit.width() < self.kit.s(760)
    }

    /// Tiles 128 x 52, 8 apart, wrapping. A tile whose label or value would be cut grows to fit it,
    /// so no reading needs its tooltip to be understood.
    fn layout_tiles(&self, width: i32, top: f32) -> Vec<RectF> {
        let k = &self.kit;
        let s = k.sc();
        let label = k.font(FontRole::CaptionStrong);
        let value = k.font(FontRole::BodyStrong);
        let tiles = self.tiles.borrow();
        let mut rects = Vec::with_capacity(tiles.len());
        let mut x = 16.0 * s;
        let mut row_top = top;
        for tile in tiles.iter() {
            let value_width = draw::text_width(&tile.value, &value) as f32 + if tile.flag.is_none() { 0.0 } else { 16.0 * s };
            let w = (128.0 * s).max(((draw::text_width(tile.label, &label) as f32).max(value_width) + 24.0 * s).ceil());
            if x + w > width as f32 - 16.0 * s + 0.5 && x > 16.0 * s {
                x = 16.0 * s;
                row_top += 60.0 * s;
            }
            rects.push(RectF::new(x, row_top, w, 52.0 * s));
            x += w + 8.0 * s;
        }
        rects
    }

    /// Card height for a width: heading, facts, notes or info bars, tiles, volumes, footer.
    fn measure(&self, width: i32) -> i32 {
        let k = &self.kit;
        let disk = self.disk.borrow();
        let Some(disk) = disk.as_ref() else {
            return k.s(100);
        };
        let mut y = k.s(16) + k.s(28) + k.s(20) + k.s(8);
        if !disk.health_supported {
            y += k.s(40) + k.s(12);
        } else {
            y += disk.health_notes.len() as i32 * k.s(24);
            if !disk.health_notes.is_empty() {
                y += k.s(8);
            }
            if disk.asleep {
                y += k.s(40) + k.s(12);
            }
            if !self.tiles.borrow().is_empty() {
                let tiles = self.layout_tiles(width, 0.0);
                y += tiles.last().map_or(0.0, |r| r.bottom()).ceil() as i32 + k.s(16);
            }
        }
        if !disk.volumes.is_empty() {
            y += k.s(32) + disk.volumes.len() as i32 * k.s(36) + k.s(12);
        }
        y + k.s(20) + k.s(16)
    }
}

impl KitControl for DriveCard {
    fn accessible_role(&self) -> Option<u32> {
        Some(crate::ui::access::role::GROUPING)
    }

    fn accessible_name(&self) -> String {
        self.disk.borrow().as_ref().map(|d| d.display_name()).unwrap_or_default()
    }

    fn accessible_value(&self) -> Option<String> {
        self.disk.borrow().as_ref().map(|d| strings::health_name(d.health).to_string())
    }

    fn kit(&self) -> &Kit {
        &self.kit
    }

    fn on_layout(&self) {
        let k = &self.kit;
        let disk = self.disk.borrow();
        let Some(disk) = disk.as_ref() else {
            return;
        };
        let height = k.height();
        let width = k.width();
        let volumes_top = height - k.s(16) - k.s(20) - k.s(12) - disk.volumes.len() as i32 * k.s(36);
        let buttons = self.scan_buttons.borrow();
        for (i, volume) in disk.volumes.iter().enumerate() {
            if let Some((_, button)) = buttons.iter().find(|(l, _)| *l == volume.letter) {
                button.size_to_content();
                let (bw, bh) = (button.kit().width(), button.kit().height());
                button.kit().set_location(width - k.s(16) - bw, volumes_top + i as i32 * k.s(36) + (k.s(36) - bh) / 2);
            }
        }
        let s = k.sc();
        let checked_text = strings::health_checked(self.checked_utc.get());
        let caption = k.font(FontRole::Caption);
        let x = (16.0 * s + draw::text_width(&format!("{checked_text}{}", strings::SEPARATOR), &caption) as f32) as i32;
        let link_width = (draw::text_width(&self.events_link.text(), &caption) + k.s(4)).max(1);
        self.events_link.kit().set_bounds(x, height - k.s(16) - k.s(20), link_width, k.s(20));
    }

    fn paint(&self, g: &mut Graphics) {
        let k = &self.kit;
        let dpi = k.dpi();
        surfaces::card(g, k.client(), None, dpi, false, false);
        let disk = self.disk.borrow();
        let Some(disk) = disk.as_ref() else {
            return;
        };
        let t = k.t();
        let s = k.sc();
        let (width, height) = (k.width() as f32, k.height() as f32);
        let mut y = 16.0 * s;
        draw::icon(g, IconName::Drive, 16.0 * s, y + 4.0 * s, 20, dpi, t.text2);
        let badge = badges::health_width(disk.health, dpi);
        let badge_x = width - 16.0 * s - badge as f32;
        draw::text_max(g, &disk.display_name(), &k.font(FontRole::Subtitle), 48.0 * s, y + 14.0 * s, t.text, (badge_x - 56.0 * s) as i32);
        badges::health(g, badge_x, y + 4.0 * s, disk.health, dpi);
        y += 28.0 * s;

        let facts = [
            strings::disk_name(disk.number),
            disk.bus_label().to_string(),
            disk.media_label().to_string(),
            if disk.size_bytes > 0 { format::size(disk.size_bytes as f64) } else { String::new() },
            if disk.firmware.is_empty() { String::new() } else { strings::fact_firmware(&disk.firmware) },
            if disk.serial.is_empty() { String::new() } else { strings::fact_serial(&disk.serial) },
        ];
        let facts: Vec<&str> = facts.iter().map(String::as_str).filter(|f| !f.is_empty()).collect();
        draw::text_max(g, &facts.join(strings::SEPARATOR), &k.font(FontRole::Body), 16.0 * s, y + 10.0 * s, t.text2, (width - 32.0 * s) as i32);
        y += 20.0 * s + 8.0 * s;

        if !disk.health_supported {
            let why = if self.checked_utc.get().is_min() { strings::ASLEEP_NOT_READ } else { strings::NO_HEALTH_DATA };
            surfaces::info_bar(g, RectF::new(16.0 * s, y, width - 32.0 * s, 40.0 * s), Level::Low, why, None, dpi, false, 0.0);
            y += 40.0 * s + 12.0 * s;
        } else {
            let text = t.health_colors(disk.health).0;
            for note in &disk.health_notes {
                draw::health(g, disk.health, 16.0 * s, y + 6.0 * s, 12, dpi, t.surface);
                draw::text_max(g, note, &k.font(FontRole::Body), 36.0 * s, y + 12.0 * s, text, (width - 52.0 * s) as i32);
                y += 24.0 * s;
            }
            if !disk.health_notes.is_empty() {
                y += 8.0 * s;
            }
            if disk.asleep {
                surfaces::info_bar(g, RectF::new(16.0 * s, y, width - 32.0 * s, 40.0 * s), Level::Low, &strings::asleep(self.checked_utc.get()), None, dpi, false, 0.0);
                y += 40.0 * s + 12.0 * s;
            }
            let rects = if self.tiles.borrow().is_empty() { Vec::new() } else { self.layout_tiles(k.width(), y) };
            {
                let tiles = self.tiles.borrow();
                for (i, (tile, rect)) in tiles.iter().zip(rects.iter()).enumerate() {
                    graphics::metric_tile(g, *rect, tile.label, &tile.value, tile.flag, dpi, i as i32 == self.hover_tile.get());
                }
            }
            if let Some(last) = rects.last() {
                y = last.bottom() + 16.0 * s;
            }
            *self.tile_rects.borrow_mut() = rects;
        }

        if !disk.volumes.is_empty() {
            let narrow = self.narrow();
            let header = RectF::new(s, y, width - 2.0 * s, 32.0 * s);
            lists::table_header(
                g,
                header,
                &[
                    (strings::COLUMN_VOLUME, 16.0 * s, false),
                    (strings::COLUMN_FILE_SYSTEM, (16.0 + 220.0) * s, false),
                    (if narrow { strings::COLUMN_FREE } else { strings::COLUMN_SPACE }, (16.0 + 320.0) * s, false),
                    (if narrow { "" } else { strings::COLUMN_FREE }, (16.0 + 540.0) * s, false),
                ],
                dpi,
            );
            y += 32.0 * s;
            let strong = k.font(FontRole::BodyStrong);
            let body = k.font(FontRole::Body);
            for volume in &disk.volumes {
                let cy = y + 18.0 * s;
                draw::text(g, &volume.letter, &strong, 16.0 * s, cy, t.text);
                let label_x = 16.0 * s + draw::text_width(&volume.letter, &strong) as f32 + 8.0 * s;
                draw::text_max(g, &volume.label, &body, label_x, cy, t.text2, (200.0 * s - label_x + 16.0 * s) as i32);
                if volume.dirty == Some(true) {
                    badges::pill(g, label_x + draw::text_width(&volume.label, &body) as f32 + 8.0 * s, cy - 10.0 * s, strings::NEEDS_CHECK, Level::Medium, dpi, false);
                }
                draw::text(g, &volume.file_system, &body, (16.0 + 220.0) * s, cy, t.text2);
                let free_x = if narrow { (16.0 + 320.0) * s } else { (16.0 + 540.0) * s };
                if !narrow {
                    graphics::usage_bar(g, RectF::new((16.0 + 320.0) * s, cy - 2.0 * s, 200.0 * s, 4.0 * s), volume.used_fraction(), volume.free_percent(), self.low_space.get());
                }
                draw::text(g, &strings::free_of(volume.free_bytes, volume.total_bytes), &body, free_x, cy, t.text2);
                lists::divider(g, 16.0 * s, width - 16.0 * s, y + 36.0 * s, dpi);
                y += 36.0 * s;
            }
        }

        let footer = height - 16.0 * s - 10.0 * s;
        let checked = strings::health_checked(self.checked_utc.get());
        let checked_text = if self.event_count.get() > 0 { format!("{checked}{}", strings::SEPARATOR) } else { checked };
        draw::text(g, &checked_text, &k.font(FontRole::Caption), 16.0 * s, footer, t.text2);

        // Last, or the header of the volumes would cover a part of it.
        if matches!(disk.health, HealthStatus::Caution | HealthStatus::Bad) {
            draw::fill_rounded(g, RectF::new(0.0, 12.0 * s, 3.0 * s, height - 24.0 * s), 1.5 * s, t.health_colors(disk.health).1);
        }
    }

    fn on_mouse_move(&self, x: i32, y: i32) {
        let hover = self.tile_rects.borrow().iter().position(|r| r.contains(x as f32, y as f32)).map_or(-1, |i| i as i32);
        if hover != self.hover_tile.get() {
            self.hover_tile.set(hover);
            popups::hide_tooltip(self.kit.hwnd());
            self.kit.reset_hover();
            self.kit.invalidate();
        }
    }

    fn on_mouse_leave(&self) {
        self.hover_tile.set(-1);
        self.kit.invalidate();
    }

    fn hover_text(&self) -> Option<String> {
        let hover = self.hover_tile.get();
        if hover < 0 {
            return None;
        }
        self.tiles.borrow().get(hover as usize).map(|t| t.tip.to_string())
    }

    fn activates_on_keys(&self) -> bool {
        false
    }

    fn focus_ring_visible(&self) -> bool {
        false
    }
}

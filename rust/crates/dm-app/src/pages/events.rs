//! Events: "What went wrong, and how bad is it?" — the full history, fast to narrow down, with a
//! plain-language account of every event and the next step beside it (C# EventsPage.cs).

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::{Rc, Weak};
use std::sync::Arc;

use dm_core::drives::DriveSnapshot;
use dm_core::events::store::{EventRef, ReadState};
use dm_core::events::{DiskEvent, ErrorKind, Tier, rules};
use dm_core::services::AppServices;
use dm_core::settings::EVENTS_GROUP_BY_CHOICES;
use dm_core::time::{self, TICKS_PER_MINUTE, UtcTime};
use dm_core::win::{contains_folded, fold_case};
use dm_core::{format, strings};
use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_RETURN};

use super::event_drawer::{EventDrawer, open_event_viewer, primary_label};
use super::{Drawer, EventFilter, InAppToast, NavArg, Page, PageBase, ScanOfferReason};
use crate::kit::badges::{self, Chip};
use crate::kit::buttons::{self, Button, ButtonLook, ButtonVariant};
use crate::kit::control::{self, Kit, KitControl};
use crate::kit::inputs::{self, DropDown, TextBox};
use crate::kit::lists::{self, ListRow, Row, RowState, VirtualList};
use crate::kit::menu::{KitMenu, MenuEntry};
use crate::kit::surfaces::EmptyState;
use crate::kit::toggles::Segmented;
use crate::shell::Nav;
use crate::ui::gdip::{Graphics, RectF};
use crate::ui::icons::IconName;
use crate::ui::theme::{FontRole, Level};
use crate::ui::{clipboard, draw, file_dialog, win};

// --- rows ------------------------------------------------------------------------------------------------

/// One row of the Events list: a single event, or a recurring problem (one group key) combined.
pub struct EventGroup {
    /// The key the combined events share; a single event goes by its own.
    combined: Option<String>,
    pub events: Vec<EventRef>,
    pub unread_count: i64,
}

impl EventGroup {
    pub fn group_id(&self) -> &str {
        self.combined.as_deref().unwrap_or(&self.events[0].key)
    }

    pub fn latest(&self) -> &DiskEvent {
        &self.events[0]
    }

    pub fn count(&self) -> usize {
        self.events.len()
    }

    pub fn first_utc(&self) -> UtcTime {
        self.events.last().map_or(UtcTime::MIN, |e| e.time_utc)
    }
}

impl ListRow for EventGroup {
    fn key(&self) -> &str {
        self.group_id()
    }

    fn logical_height(&self) -> i32 {
        44
    }

    fn accessible_name(&self) -> String {
        let latest = self.latest();
        format!("{}, {}, {}, {}", strings::tier_name(latest.tier), latest.title, latest.device_text, format::recent_date(latest.time_utc, false, None))
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

struct GroupHeaderRow {
    /// "group:" and the id of the group.
    key: String,
    label: String,
    count: i64,
    tier: Option<Tier>,
    drive_group: bool,
    collapsed: bool,
}

impl GroupHeaderRow {
    fn id(&self) -> &str {
        self.key.strip_prefix("group:").unwrap_or(&self.key)
    }
}

impl ListRow for GroupHeaderRow {
    fn key(&self) -> &str {
        &self.key
    }

    fn logical_height(&self) -> i32 {
        32
    }

    fn selectable(&self) -> bool {
        false
    }

    fn accessible_name(&self) -> String {
        format!("{} {}", self.label, self.count)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

struct SummaryRow {
    shown: i64,
    total: i64,
}

impl ListRow for SummaryRow {
    fn key(&self) -> &str {
        "summary"
    }

    fn logical_height(&self) -> i32 {
        32
    }

    fn selectable(&self) -> bool {
        false
    }

    fn accessible_name(&self) -> String {
        strings::showing_of(self.shown, self.total)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

fn as_group(row: &Row) -> Option<&EventGroup> {
    row.as_any().downcast_ref::<EventGroup>()
}

/// What the user searches for, prepared once for all events.
struct Search {
    folded: String,
    /// An event id is found only as a whole.
    event_id: Option<i32>,
}

impl Search {
    fn new(text: &str) -> Search {
        Search { folded: fold_case(text), event_id: text.parse().ok().filter(|id: &i32| id.to_string() == text) }
    }

    fn matches(&self, item: &DiskEvent) -> bool {
        self.event_id == Some(item.event_id)
            || [&item.title, &item.message, &item.device_text, &item.provider, &item.rule_id].into_iter().any(|text| contains_folded(text, &self.folded))
    }
}

thread_local! {
    // Work finished on another thread finds the page through this (posted jobs must be Send).
    static PAGE: RefCell<Weak<EventsPage>> = const { RefCell::new(Weak::new()) };
}

/// Runs `action` on the Events page, if it exists (the render harness and posted work).
pub fn with_page(action: impl FnOnce(&Rc<EventsPage>)) {
    let page = PAGE.with(|p| p.borrow().upgrade());
    if let Some(page) = page {
        action(&page);
    }
}

// --- the page --------------------------------------------------------------------------------------------

pub struct EventsPage {
    base: PageBase,
    refresh: Rc<Button>,
    find: Rc<Button>,
    export: Rc<Button>,
    mark_all: Rc<Button>,
    all: Rc<Chip>,
    tier_chips: Vec<Rc<Chip>>,
    kind_chips: Vec<Rc<Chip>>,
    drive: Rc<DropDown>,
    show: Rc<DropDown>,
    range: Rc<DropDown>,
    repeats: Rc<DropDown>,
    kind_drop: Rc<DropDown>,
    group_drop: Rc<DropDown>,
    group: Rc<Segmented>,
    frame: Rc<ListFrame>,
    list: Rc<VirtualList>,
    search: Rc<TextBox>,
    empty: Rc<EmptyState>,
    selection: Rc<SelectionBar>,
    drawer: Rc<EventDrawer>,
    tiers: RefCell<HashSet<Tier>>,
    kinds: RefCell<HashSet<ErrorKind>>,
    collapsed: RefCell<HashSet<String>>,
    drive_numbers: RefCell<Vec<Option<i32>>>,
    rows: RefCell<Vec<Row>>,
    groups: RefCell<Vec<Rc<EventGroup>>>,
    total: Cell<i64>,
    unread_only: Cell<bool>,
    disk: Cell<Option<i32>>,
    search_text: RefCell<String>,
    pending_rows: RefCell<Option<Vec<Row>>>,
    /// The event a notification asked for before the history was read. It opens when it arrives.
    wanted: RefCell<Option<String>>,
    narrow: Cell<bool>,
    me: Weak<EventsPage>,
}

fn compact_drop() -> Rc<DropDown> {
    let drop = DropDown::new();
    drop.compact.set(true);
    drop
}

impl EventsPage {
    pub fn create(services: &Arc<AppServices>, nav: &Nav, parent: HWND) -> Rc<dyn Page> {
        let refresh = Button::icon_button(IconName::Refresh, strings::EVENTS_REFRESH_TIP, ButtonVariant::Subtle);
        refresh.kit().set_tooltip(Some(strings::EVENTS_REFRESH_TIP));
        let find = Button::icon_button(IconName::Search, strings::EVENTS_SEARCH_TIP, ButtonVariant::Subtle);
        find.kit().set_tooltip(Some(strings::EVENTS_SEARCH_TIP));
        let export = Button::new(strings::EVENTS_EXPORT, ButtonVariant::Secondary);
        export.set_icon(Some(IconName::Report));
        let mark_all = Button::new(strings::EVENTS_MARK_ALL_READ, ButtonVariant::Secondary);
        mark_all.set_icon(Some(IconName::Check));
        *mark_all.disabled_reason.borrow_mut() = Some(strings::EVENTS_NOTHING_UNREAD.into());
        let chip = |text: &str, level: Option<Level>| {
            let chip = Chip::new(text);
            chip.auto_toggle.set(false);
            chip.set_severity(level);
            chip
        };
        let search = TextBox::new(true);
        search.set_placeholder(strings::SEARCH_EVENTS);
        let empty = EmptyState::new();
        let drawer = EventDrawer::create(nav.drawer_parent());
        let page = Rc::new_cyclic(|me: &Weak<EventsPage>| EventsPage {
            base: PageBase::new(services, nav),
            refresh,
            find,
            export,
            mark_all,
            all: chip(strings::CHIP_ALL, None),
            tier_chips: Tier::DESCENDING.iter().map(|&tier| chip(strings::tier_name(tier), Some(Level::from_tier(tier)))).collect(),
            kind_chips: ErrorKind::ALL.iter().map(|&kind| chip(strings::kind_name(kind), None)).collect(),
            drive: compact_drop(),
            show: compact_drop(),
            range: compact_drop(),
            repeats: compact_drop(),
            kind_drop: compact_drop(),
            group_drop: compact_drop(),
            group: Segmented::new(),
            frame: ListFrame::new(me.clone()),
            list: VirtualList::new(),
            search,
            empty,
            selection: SelectionBar::new(me.clone()),
            drawer,
            tiers: RefCell::new(HashSet::new()),
            kinds: RefCell::new(HashSet::new()),
            collapsed: RefCell::new(HashSet::new()),
            drive_numbers: RefCell::new(vec![None]),
            rows: RefCell::new(Vec::new()),
            groups: RefCell::default(),
            total: Cell::new(0),
            unread_only: Cell::new(false),
            disk: Cell::new(None),
            search_text: RefCell::new(String::new()),
            pending_rows: RefCell::new(None),
            wanted: RefCell::new(None),
            narrow: Cell::new(false),
            me: me.clone(),
        });
        PAGE.with(|p| *p.borrow_mut() = Rc::downgrade(&page));
        page.build(parent);
        page
    }

    fn build(self: &Rc<Self>, parent: HWND) {
        let services = self.base.services.clone();
        let hwnd = control::create_hidden(self, parent);
        let me = self.me.clone();
        let on = move |action: fn(&EventsPage)| {
            let me = me.clone();
            move || {
                if let Some(page) = me.upgrade() {
                    action(&page);
                }
            }
        };
        {
            let services = services.clone();
            self.refresh.on_click.set(move || services.monitor.reload());
        }
        self.find.on_click.set(on(|p| {
            p.focus_search();
        }));
        self.export.on_click.set(on(|p| p.export(p.filtered_events())));
        self.mark_all.on_click.set(on(|p| p.mark_all_read()));
        self.all.on_toggled.set(on(|p| {
            p.tiers.borrow_mut().clear();
            p.apply(false);
        }));
        for (i, chip) in self.tier_chips.iter().enumerate() {
            let me = self.me.clone();
            let tier = Tier::DESCENDING[i];
            chip.on_toggled.set(move || {
                if let Some(page) = me.upgrade() {
                    {
                        let mut tiers = page.tiers.borrow_mut();
                        if !tiers.remove(&tier) {
                            tiers.insert(tier);
                        }
                    }
                    page.apply(false);
                }
            });
        }
        for (i, chip) in self.kind_chips.iter().enumerate() {
            let me = self.me.clone();
            let kind = ErrorKind::ALL[i];
            chip.on_toggled.set(move || {
                if let Some(page) = me.upgrade() {
                    {
                        let mut kinds = page.kinds.borrow_mut();
                        if !kinds.remove(&kind) {
                            kinds.insert(kind);
                        }
                    }
                    page.apply(false);
                }
            });
        }
        let (group_similar, group_by) = {
            let s = services.settings();
            (s.group_similar, s.events_group_by.clone())
        };
        let group_index = EVENTS_GROUP_BY_CHOICES.iter().position(|c| *c == group_by).unwrap_or(0);
        for (drop, name) in [(&self.drive, strings::DROP_DRIVE), (&self.show, strings::DROP_SHOW), (&self.range, strings::DROP_RANGE), (&self.repeats, strings::DROP_REPEATS), (&self.kind_drop, strings::DROP_KIND), (&self.group_drop, strings::GROUP_BY)] {
            drop.kit().set_accessible_name(name);
        }
        self.group.kit().set_accessible_name(strings::GROUP_BY);
        self.search.kit().set_accessible_name(strings::SEARCH_EVENTS);
        self.list.kit().set_accessible_name(strings::PAGE_EVENTS);
        self.drive.set_items(vec![strings::DROP_ALL_DRIVES.into()], 0);
        self.show.set_items(vec![strings::SHOW_ALL.into(), strings::SHOW_UNREAD.into()], 0);
        self.range.set_items(vec![strings::RANGE24.into(), strings::RANGE7.into(), strings::RANGE30.into(), strings::RANGE_ALL.into()], 3);
        self.range.default_index.set(3);
        self.repeats.set_items(vec![strings::REPEATS_COMBINE.into(), strings::REPEATS_EACH.into()], if group_similar { 0 } else { 1 });
        let group_items: Vec<String> = vec![strings::GROUP_TIER.into(), strings::GROUP_DRIVE.into(), strings::GROUP_NONE.into()];
        self.group.compact.set(true);
        self.group.set_items(group_items.clone(), group_index);
        self.group_drop.set_items(group_items, group_index);
        *self.group_drop.label_format.borrow_mut() = Some(Rc::new(|value: &str| strings::group_label(value)));
        let mut kind_items = vec![strings::KIND_ALL.to_string()];
        kind_items.extend(ErrorKind::ALL.iter().map(|&k| strings::kind_name(k).to_string()));
        self.kind_drop.set_items(kind_items, 0);
        self.drive.on_selection_changed.set(on(|p| {
            let numbers = p.drive_numbers.borrow().clone();
            p.disk.set(numbers[p.drive.selected_index().min(numbers.len() - 1)]);
            p.apply(false);
        }));
        self.show.on_selection_changed.set(on(|p| {
            p.unread_only.set(p.show.selected_index() == 1);
            p.apply(false);
        }));
        self.range.on_selection_changed.set(on(|p| p.apply(false)));
        self.repeats.on_selection_changed.set(on(|p| {
            p.base.services.settings_mut().group_similar = p.repeats.selected_index() == 0;
            p.base.services.save_settings();
        }));
        self.group.on_selection_changed.set(on(|p| p.set_grouping(p.group.selected_index())));
        self.group_drop.on_selection_changed.set(on(|p| p.set_grouping(p.group_drop.selected_index())));
        self.kind_drop.on_selection_changed.set(on(|p| {
            {
                let mut kinds = p.kinds.borrow_mut();
                kinds.clear();
                let index = p.kind_drop.selected_index();
                if index > 0 {
                    kinds.insert(ErrorKind::ALL[index - 1]);
                }
            }
            p.apply(false);
        }));

        let me = self.me.clone();
        *self.list.row_painter.borrow_mut() = Some(Rc::new(move |g, row, r, state| {
            if let Some(page) = me.upgrade() {
                page.paint_row(g, row, r, state);
            }
        }));
        let me = self.me.clone();
        *self.list.row_hit_test.borrow_mut() = Some(Rc::new(move |row, x, y, bounds| me.upgrade().and_then(|page| page.hit_test_row(row, x, y, bounds))));
        let me = self.me.clone();
        *self.list.on_row_activated.borrow_mut() = Some(Rc::new(move |row| {
            if let Some(page) = me.upgrade() {
                page.activate_row(row);
            }
        }));
        let me = self.me.clone();
        *self.list.on_row_action.borrow_mut() = Some(Rc::new(move |row, action| {
            if let Some(page) = me.upgrade() {
                page.on_row_action(row, action);
            }
        }));
        self.list.on_selection_changed.set(on(|p| p.selection.refresh(p.list.selected_count())));
        let me = self.me.clone();
        *self.list.on_context_menu.borrow_mut() = Some(Rc::new(move |row, x, y| {
            if let Some(page) = me.upgrade()
                && let Some(group) = row.and_then(|r| page.group_of(r))
            {
                page.show_menu(&group, POINT { x, y });
            }
        }));
        self.list.on_escape.set(on(|p| {
            p.handle_escape();
        }));
        self.list.on_focus_moved.set(on(|p| {
            if p.drawer.visible()
                && let Some(group) = p.list.focused_row().and_then(|r| p.group_of(&r))
            {
                p.open_drawer(&group);
            }
        }));
        self.list.on_mouse_left.set(on(|p| p.apply_pending_if_free()));
        self.search.on_search_changed.set(on(|p| {
            *p.search_text.borrow_mut() = p.search.text().trim().to_string();
            p.apply(false);
        }));
        self.search.on_dismissed.set(on(|p| p.close_search()));
        self.empty.button().on_click.set(on(|p| p.clear_filters(true)));

        let drawer = &self.drawer;
        drawer.drawer().logical_width.set(services.settings().drawer_width);
        {
            let services = services.clone();
            *drawer.drawer().on_width_committed.borrow_mut() = Some(Rc::new(move |width| {
                services.settings_mut().drawer_width = width;
                services.save_settings();
            }));
        }
        drawer.on_close.set(on(|p| p.close_drawer(true)));
        let me = self.me.clone();
        *drawer.on_primary.borrow_mut() = Some(Rc::new(move |group| {
            if let Some(page) = me.upgrade() {
                page.run_primary(group);
            }
        }));
        let me = self.me.clone();
        *drawer.on_more.borrow_mut() = Some(Rc::new(move |group, point| {
            if let Some(page) = me.upgrade() {
                page.show_menu(group, point);
            }
        }));
        let me = self.me.clone();
        *drawer.on_copy.borrow_mut() = Some(Rc::new(move |group| {
            if let Some(page) = me.upgrade() {
                page.copy_groups(std::slice::from_ref(group));
            }
        }));
        let me = self.me.clone();
        *drawer.on_ignore.borrow_mut() = Some(Rc::new(move |group| {
            if let Some(page) = me.upgrade() {
                page.ignore(group);
            }
        }));
        let me = self.me.clone();
        *drawer.on_tier_menu.borrow_mut() = Some(Rc::new(move |group, point| {
            if let Some(page) = me.upgrade() {
                KitMenu::show_at(page.tier_menu(group), point.x, point.y, page.base.kit.dpi(), page.base.nav.window(), false);
            }
        }));
        let nav = self.base.nav.clone();
        *drawer.on_drive.borrow_mut() = Some(Rc::new(move |disk| nav.show_drive(disk)));

        for chip in [&self.all].into_iter().chain(self.tier_chips.iter()).chain(self.kind_chips.iter()) {
            control::create(chip, hwnd, 0, 0, 0, 0);
        }
        for drop in [&self.drive, &self.show, &self.range, &self.repeats] {
            control::create(drop, hwnd, 0, 0, 0, 0);
        }
        control::create_hidden(&self.kind_drop, hwnd);
        control::create(&self.group, hwnd, 0, 0, 0, 0);
        control::create_hidden(&self.group_drop, hwnd);
        let frame = control::create(&self.frame, hwnd, 0, 0, 0, 0);
        control::create(&self.list, frame, 0, 0, 0, 0);
        self.search.kit().set_backdrop(control::surface);
        inputs::create_text_box(&self.search, frame, 0, 0, 0, 0);
        self.search.set_inset(true);
        self.search.kit().set_visible(false);
        self.empty.kit().set_backdrop(control::surface);
        self.empty.create(frame);
        self.empty.kit().set_visible(false);
        self.selection.build(frame);
    }

    fn k(&self) -> &Kit {
        &self.base.kit
    }

    fn services(&self) -> &Arc<AppServices> {
        &self.base.services
    }

    fn group_of(&self, row: &Row) -> Option<Rc<EventGroup>> {
        let id = as_group(row)?.group_id();
        self.groups.borrow().iter().find(|g| g.group_id() == id).cloned()
    }

    fn selected_groups(&self) -> Vec<Rc<EventGroup>> {
        let groups = self.groups.borrow();
        let by_id: HashMap<&str, &Rc<EventGroup>> = groups.iter().map(|g| (g.group_id(), g)).collect();
        self.list.selected_rows().iter().filter_map(|r| by_id.get(as_group(r)?.group_id()).map(|g| Rc::clone(g))).collect()
    }

    fn set_grouping(&self, index: usize) {
        self.group.set_selected_index(index);
        self.group_drop.set_selected_index(index);
        self.services().settings_mut().events_group_by = EVENTS_GROUP_BY_CHOICES[index.min(2)].to_string();
        self.services().save_settings();
        self.apply(false);
    }

    fn matches(&self, item: &DiskEvent, now: UtcTime, search: &Search, read: &ReadState) -> bool {
        let window = match self.range.selected_index() {
            0 => Some(24.0 * 3600.0),
            1 => Some(7.0 * 86400.0),
            2 => Some(30.0 * 86400.0),
            _ => None,
        };
        if window.is_some_and(|w| now.seconds_since(item.time_utc) > w) {
            return false;
        }
        if let Some(disk) = self.disk.get()
            && item.disk_number != Some(disk)
        {
            return false;
        }
        {
            let kinds = self.kinds.borrow();
            if !kinds.is_empty() && !kinds.contains(&item.kind) {
                return false;
            }
        }
        if self.unread_only.get() && !read.is_unread(item) {
            return false;
        }
        search.matches(item)
    }

    /// Events that pass every filter (range, drive, kind, show, search, tiers).
    fn filtered_events(&self) -> Vec<EventRef> {
        let now = time::now();
        let search = Search::new(&self.search_text.borrow());
        let read = self.services().events.read_view();
        let tiers = self.tiers.borrow().clone();
        self.services().events.snapshot().iter().filter(|item| self.matches(item, now, &search, &read) && (tiers.is_empty() || tiers.contains(&item.tier))).cloned().collect()
    }

    fn apply(&self, from_data: bool) {
        let services = self.services().clone();
        let all = services.events.snapshot();
        let now = time::now();
        self.total.set(all.len() as i64);
        self.update_drive_choices(&all);

        // The other filters, counts per tier from the same predicate, then the tier chips.
        let search = Search::new(&self.search_text.borrow());
        let read = services.events.read_view();
        let tiers = self.tiers.borrow().clone();
        let mut tier_counts: HashMap<Tier, i64> = Tier::DESCENDING.iter().map(|&t| (t, 0)).collect();
        let mut passing: Vec<EventRef> = Vec::new();
        let mut base_count = 0;
        for item in all.iter() {
            if !self.matches(item, now, &search, &read) {
                continue;
            }
            base_count += 1;
            *tier_counts.entry(item.tier).or_insert(0) += 1;
            if tiers.is_empty() || tiers.contains(&item.tier) {
                passing.push(item.clone());
            }
        }
        self.all.set_on(tiers.is_empty());
        self.all.set_count(Some(&format::number(base_count)));
        for (i, chip) in self.tier_chips.iter().enumerate() {
            let tier = Tier::DESCENDING[i];
            chip.set_on(tiers.contains(&tier));
            chip.set_count(Some(&format::number(tier_counts[&tier])));
        }
        {
            let kinds = self.kinds.borrow();
            for (i, chip) in self.kind_chips.iter().enumerate() {
                chip.set_on(kinds.contains(&ErrorKind::ALL[i]));
            }
        }

        // Combine repeats.
        let mut groups: Vec<Rc<EventGroup>> = Vec::new();
        if services.settings().group_similar {
            let mut by_key: HashMap<String, usize> = HashMap::new();
            let mut lists: Vec<Vec<EventRef>> = Vec::new();
            for item in &passing {
                let index = *by_key.entry(item.group_key()).or_insert_with(|| {
                    lists.push(Vec::new());
                    lists.len() - 1
                });
                lists[index].push(item.clone());
            }
            for list in lists {
                let unread = list.iter().filter(|e| read.is_unread(e)).count() as i64;
                groups.push(Rc::new(EventGroup { combined: Some(list[0].group_key()), events: list, unread_count: unread }));
            }
        } else {
            for item in &passing {
                groups.push(Rc::new(EventGroup { combined: None, events: vec![item.clone()], unread_count: read.is_unread(item) as i64 }));
            }
        }

        // Group by tier, drive, or none.
        let mut rows: Vec<Row> = Vec::new();
        let filtered = !tiers.is_empty() || !self.kinds.borrow().is_empty() || self.disk.get().is_some() || self.unread_only.get() || self.range.selected_index() != 3 || !search.folded.is_empty();
        if filtered && !self.search.kit().visible() {
            rows.push(Rc::new(SummaryRow { shown: passing.len() as i64, total: self.total.get() }));
        }
        let grouping = services.settings().events_group_by.clone();
        if grouping == "Tier" {
            for &tier in Tier::DESCENDING.iter() {
                let members: Vec<Rc<EventGroup>> = groups.iter().filter(|g| g.latest().tier == tier).cloned().collect();
                self.add_section(&mut rows, &format!("tier:{}", tier.name()), strings::tier_name(tier), members, Some(tier), false);
            }
        } else if grouping == "Drive" {
            let drives = services.drives.current();
            let mut keys: Vec<Option<i32>> = Vec::new();
            for g in &groups {
                if !keys.contains(&g.latest().disk_number) {
                    keys.push(g.latest().disk_number);
                }
            }
            keys.sort_by_key(|k| k.unwrap_or(i32::MAX));
            for key in keys {
                let members: Vec<Rc<EventGroup>> = groups.iter().filter(|g| g.latest().disk_number == key).cloned().collect();
                let label = match key {
                    Some(number) => drive_label(number, &drives),
                    None => strings::NO_DRIVE.to_string(),
                };
                let id = format!("disk:{}", key.map_or_else(|| "none".to_string(), |n| n.to_string()));
                self.add_section(&mut rows, &id, &label, members, None, true);
            }
        } else {
            rows.extend(groups.iter().map(|g| g.clone() as Row));
        }

        *self.groups.borrow_mut() = groups;
        let list_hover = {
            let (sx, sy) = win::cursor_pos();
            let (x, y) = win::screen_to_client(self.list.kit().hwnd(), sx, sy);
            x >= 0 && y >= 0 && x < self.list.kit().width() && y < self.list.kit().height()
        };
        let frozen = from_data && !self.rows.borrow().is_empty() && ((list_hover && self.list.kit().visible()) || self.drawer.visible() || self.list.focus_index() > 0);
        if frozen {
            let pending = {
                let shown = self.rows.borrow();
                let shown: HashSet<&str> = shown.iter().map(|r| r.key()).collect();
                rows.iter().filter(|r| as_group(r).is_some() && !shown.contains(r.key())).count() as i64
            };
            if pending > 0 {
                *self.pending_rows.borrow_mut() = Some(rows);
                self.frame.set_pending_count(pending);
                self.update_chrome();
                return;
            }
        }
        *self.pending_rows.borrow_mut() = None;
        self.frame.set_pending_count(0);
        *self.rows.borrow_mut() = rows.clone();
        self.list.set_rows(rows);
        self.update_chrome();

        if self.drawer.visible()
            && let Some(open) = self.drawer.group()
        {
            let updated = self.groups.borrow().iter().find(|g| g.group_id() == open.group_id()).cloned();
            match updated {
                None => self.close_drawer(true),
                Some(updated) => self.drawer.show(updated, services.drives.current()),
            }
        }
    }

    fn add_section(&self, rows: &mut Vec<Row>, id: &str, label: &str, members: Vec<Rc<EventGroup>>, tier: Option<Tier>, drive: bool) {
        if members.is_empty() {
            return;
        }
        let collapsed = self.collapsed.borrow().contains(id);
        let count = members.iter().map(|m| m.count() as i64).sum();
        rows.push(Rc::new(GroupHeaderRow { key: format!("group:{id}"), label: label.to_string(), count, tier, drive_group: drive, collapsed }));
        if !collapsed {
            rows.extend(members.into_iter().map(|m| m as Row));
        }
    }

    fn update_drive_choices(&self, all: &[EventRef]) {
        let numbers: BTreeSet<i32> = all.iter().filter_map(|e| e.disk_number).collect();
        let mut wanted: Vec<Option<i32>> = vec![None];
        wanted.extend(numbers.iter().map(|&n| Some(n)));
        if wanted == *self.drive_numbers.borrow() {
            return;
        }
        *self.drive_numbers.borrow_mut() = wanted.clone();
        let drives = self.services().drives.current();
        let mut items = vec![strings::DROP_ALL_DRIVES.to_string()];
        items.extend(numbers.iter().map(|&n| drive_label(n, &drives)));
        let index = wanted.iter().position(|n| *n == self.disk.get()).unwrap_or(0);
        self.drive.set_items(items, index);
    }

    fn update_chrome(&self) {
        let services = self.services();
        self.mark_all.kit().set_enabled(services.events.unread().total() > 0);
        let empty = self.rows.borrow().iter().all(|r| r.as_any().downcast_ref::<SummaryRow>().is_some());
        let loading = !services.history_loaded() && self.total.get() == 0;
        self.list.loading.set(loading);
        self.empty.kit().set_visible(empty && !loading);
        if empty && !loading {
            let filtered = self.total.get() > 0;
            self.empty.icon.set(if filtered { IconName::Filter } else { IconName::Check });
            *self.empty.headline.borrow_mut() = if filtered { strings::EMPTY_FILTERED_TITLE } else { strings::EMPTY_NO_EVENTS_TITLE }.to_string();
            *self.empty.message.borrow_mut() = if filtered { None } else { Some(strings::empty_no_events_text(services.settings().history_days)) };
            self.empty.set_button_text(if filtered { Some(strings::CLEAR_FILTERS) } else { None });
            self.empty.kit().invalidate();
        }
        self.frame.on_layout();
        self.frame.kit.invalidate();
        self.k().invalidate();
    }

    fn apply_pending_if_free(&self) {
        if self.pending_rows.borrow().is_some() && !self.drawer.visible() && self.list.focus_index() <= 0 {
            self.apply_pending();
        }
    }

    fn apply_pending(&self) {
        let Some(rows) = self.pending_rows.borrow_mut().take() else {
            return;
        };
        *self.rows.borrow_mut() = rows.clone();
        self.frame.set_pending_count(0);
        self.list.set_rows(rows);
        self.update_chrome();
    }

    fn clear_filters(&self, apply: bool) {
        self.tiers.borrow_mut().clear();
        self.kinds.borrow_mut().clear();
        self.disk.set(None);
        self.unread_only.set(false);
        self.drive.set_selected_index(0);
        self.show.set_selected_index(0);
        self.range.set_selected_index(3);
        self.kind_drop.set_selected_index(0);
        self.search_text.borrow_mut().clear();
        if self.search.kit().visible() {
            self.search.set_text("");
        }
        if apply {
            self.apply(false);
        }
    }

    fn close_search(&self) {
        self.search.kit().set_visible(false);
        self.search_text.borrow_mut().clear();
        self.apply(false);
        self.list.kit().focus();
    }

    // --- rows ----------------------------------------------------------------------------------------

    fn paint_row(&self, g: &mut Graphics, row: &Row, r: RECT, state: RowState) {
        let k = self.k();
        let t = k.t();
        let s = k.sc();
        let dpi = k.dpi();
        let rf = RectF::new(r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32);
        if let Some(summary) = row.as_any().downcast_ref::<SummaryRow>() {
            let body = k.font(FontRole::Body);
            let strong = k.font(FontRole::BodyStrong);
            let text = strings::showing_of(summary.shown, summary.total);
            let cy = rf.y + rf.h / 2.0;
            draw::text(g, &text, &body, rf.x + 16.0 * s, cy, t.text2);
            let link_x = rf.x + 16.0 * s + draw::text_width(&text, &body) as f32 + 12.0 * s;
            draw::text(g, strings::CLEAR_FILTERS, &strong, link_x, cy, t.accent);
            let underline = (cy + 9.0 * s).floor() + 0.5;
            draw::line(g, t.accent, s, link_x, underline, link_x + draw::text_width(strings::CLEAR_FILTERS, &strong) as f32, underline);
            lists::divider(g, rf.x, rf.right(), rf.bottom(), dpi);
        } else if let Some(header) = row.as_any().downcast_ref::<GroupHeaderRow>() {
            lists::group_header(g, rf, header.collapsed, header.tier.map(Level::from_tier), header.drive_group.then_some(IconName::Drive), &header.label, &format::number(header.count), dpi, state.focus);
        } else if let Some(group) = as_group(row) {
            self.paint_event_row(g, group, r, rf, state);
        }
    }

    fn paint_event_row(&self, g: &mut Graphics, group: &EventGroup, r: RECT, rf: RectF, state: RowState) {
        let k = self.k();
        let t = k.t();
        let s = k.sc();
        let dpi = k.dpi();
        let item = group.latest();
        let open = self.drawer.visible() && self.drawer.group().is_some_and(|g| g.group_id() == group.group_id());
        let selected = state.selected || open;
        lists::row_background(g, rf, state.hover, selected, 32.0 * s, dpi);
        let behind = if selected {
            t.selected
        } else if state.hover {
            t.hover
        } else {
            t.surface
        };
        let contrast_selected = selected && t.is_high_contrast;
        let text = if contrast_selected { t.on_selected } else { t.text };
        let text2 = if contrast_selected { t.on_selected } else { t.text2 };
        if group.unread_count > 0 {
            draw::circle(g, if contrast_selected { t.on_selected } else { t.accent }, rf.x + 6.0 * s, rf.y + 22.0 * s, 3.0 * s);
        }
        draw::severity(g, Level::from_tier(item.tier), rf.x + 16.0 * s, rf.y + 14.0 * s, 16, dpi, if contrast_selected { t.on_selected } else { t.tier_text(item.tier) }, behind);
        let actions = state.hover || state.focus;
        let mut right = rf.right() - 16.0 * s;
        let body = k.font(FontRole::Body);
        if actions {
            let (button, more, label) = self.action_rects(group, r);
            buttons::render(g, button, ButtonVariant::Secondary, &label, None, false, ButtonLook::default(), dpi, false, 0, None);
            buttons::render(g, more, ButtonVariant::Subtle, "", Some(IconName::More), false, ButtonLook::default(), dpi, false, 0, None);
            right = button.left as f32 - 8.0 * s;
        } else {
            let time = format::recent_date(item.time_utc, false, None);
            draw::text_right(g, &time, &body, right, rf.y + 22.0 * s, text2);
            right -= draw::text_width(&time, &body) as f32 + 12.0 * s;
        }
        if group.count() > 1 {
            // 100 px from the right (132 more while the actions show), or left of a longer time.
            let count_right = (rf.right() - (if actions { 132.0 + 100.0 } else { 100.0 }) * s).min(right);
            let count = strings::row_count(group.count() as i64);
            draw::text_right(g, &count, &body, count_right, rf.y + 22.0 * s, if contrast_selected { t.on_selected } else { t.text3 });
            right = right.min(count_right - draw::text_width(&count, &body) as f32 - 12.0 * s);
        }
        let width = (right - rf.x - 44.0 * s - 8.0 * s).max(1.0) as i32;
        draw::text_max(g, &item.title, &k.font(FontRole::BodyStrong), rf.x + 44.0 * s, rf.y + 13.0 * s, text, width);
        draw::text_max(g, &second_line(item), &body, rf.x + 44.0 * s, rf.y + 31.0 * s, text2, width);
        lists::divider(g, rf.x + 44.0 * s, rf.right(), rf.bottom(), dpi);
    }

    fn action_rects(&self, group: &EventGroup, r: RECT) -> (RECT, RECT, String) {
        let k = self.k();
        let item = group.latest();
        let label = match (&item.volume, item.suggest_scan) {
            (Some(volume), true) => strings::action_scan_volume(volume),
            _ => strings::ROW_DETAILS.to_string(),
        };
        let width = buttons::measure_width(&label, false, false, ButtonVariant::Secondary, true, k.dpi());
        let more = RECT { left: r.right - k.s(16) - k.s(28), top: r.top + k.s(8), right: r.right - k.s(16), bottom: r.top + k.s(8) + k.s(28) };
        let button = RECT { left: more.left - k.s(4) - width, top: r.top + k.s(8), right: more.left - k.s(4), bottom: r.top + k.s(8) + k.s(28) };
        (button, more, label)
    }

    fn hit_test_row(&self, row: &Row, x: i32, y: i32, bounds: RECT) -> Option<String> {
        if row.as_any().downcast_ref::<SummaryRow>().is_some() {
            return Some("clear".into());
        }
        if row.as_any().downcast_ref::<GroupHeaderRow>().is_some() {
            return Some("toggle".into());
        }
        let group = as_group(row)?;
        let local = RECT { left: 0, top: 0, right: bounds.right - bounds.left, bottom: bounds.bottom - bounds.top };
        let (button, more, _) = self.action_rects(group, local);
        let inside = |r: RECT| x >= r.left && x < r.right && y >= r.top && y < r.bottom;
        if inside(button) {
            Some("primary".into())
        } else if inside(more) {
            Some("more".into())
        } else {
            None
        }
    }

    fn on_row_action(&self, row: &Row, action: &str) {
        if row.as_any().downcast_ref::<SummaryRow>().is_some() && action == "clear" {
            self.clear_filters(true);
        } else if let Some(header) = row.as_any().downcast_ref::<GroupHeaderRow>() {
            if action == "toggle" {
                {
                    let mut collapsed = self.collapsed.borrow_mut();
                    if !collapsed.remove(header.id()) {
                        collapsed.insert(header.id().to_string());
                    }
                }
                self.apply(false);
            }
        } else if let Some(group) = self.group_of(row) {
            if action == "primary" {
                let item = group.latest();
                match (&item.volume, item.suggest_scan) {
                    (Some(volume), true) => self.base.nav.show_check_disk(Some(volume), Some(ScanOfferReason { reported_utc: Some(item.time_utc) })),
                    _ => self.open_drawer(&group),
                }
            } else if action == "more" {
                let bounds = self.list.row_bounds(self.list.index_of_key(group.group_id()));
                let (_, more, _) = self.action_rects(&group, bounds);
                let (x, y) = win::client_to_screen(self.list.kit().hwnd(), more.left, more.bottom);
                self.show_menu(&group, POINT { x, y });
            }
        }
    }

    fn activate_row(&self, row: &Row) {
        if let Some(group) = self.group_of(row) {
            self.open_drawer(&group);
        } else if row.as_any().downcast_ref::<GroupHeaderRow>().is_some() {
            self.on_row_action(row, "toggle");
        } else if row.as_any().downcast_ref::<SummaryRow>().is_some() {
            self.on_row_action(row, "clear");
        }
    }

    // --- drawer, read state ------------------------------------------------------------------------

    fn show_event(&self, key: &str) {
        self.clear_filters(false);
        self.collapsed.borrow_mut().clear();
        self.apply(false);
        let group = self.groups.borrow().iter().find(|g| g.events.iter().any(|e| e.key == key)).cloned();
        let Some(group) = group else {
            self.list.clear_selection();
            self.close_drawer(true);
            if self.services().history_loaded() {
                self.base.nav.show_toast(InAppToast::new(Some(Level::Low), strings::TOAST_EVENT_GONE, None));
            } else {
                *self.wanted.borrow_mut() = Some(key.to_string());
            }
            return;
        };
        let index = self.list.index_of_key(group.group_id());
        self.list.select_only(index);
        self.open_drawer(&group);
    }

    /// Opens the wanted event once it is there, or says so once it cannot come any more.
    fn show_wanted(&self) {
        let ready = self.wanted.borrow().as_ref().is_some_and(|key| self.services().history_loaded() || self.services().events.snapshot().iter().any(|e| e.key == *key));
        if ready && let Some(key) = self.wanted.take() {
            self.show_event(&key);
        }
    }

    fn open_drawer(&self, group: &Rc<EventGroup>) {
        self.wanted.take(); // the user went on to another event
        self.services().events.mark_read(group.events.iter().map(|e| e.as_ref()));
        self.drawer.show(group.clone(), self.services().drives.current());
        self.base.nav.show_drawer(self.drawer.clone() as Rc<dyn Drawer>);
        self.list.kit().invalidate();
    }

    fn close_drawer(&self, animate: bool) {
        if self.drawer.visible() {
            if animate {
                self.base.nav.hide_drawer();
            } else {
                self.drawer.kit().set_visible(false);
            }
            self.list.kit().invalidate();
            self.apply_pending_if_free();
        }
    }

    fn run_primary(&self, group: &EventGroup) {
        let item = group.latest();
        let label = primary_label(item, &self.services().drives.current());
        if label.as_deref() == Some(strings::REC_OPEN_DRIVE)
            && let Some(disk) = item.disk_number
        {
            self.base.nav.show_drive(disk);
        } else if let Some(volume) = &item.volume {
            self.base.nav.show_check_disk(Some(volume), Some(ScanOfferReason { reported_utc: Some(item.time_utc) }));
        }
    }

    fn mark_all_read(&self) {
        let services = self.services().clone();
        let count = services.events.unread().total();
        let before = services.events.read_view();
        services.events.mark_all_read();
        let undo: Rc<dyn Fn()> = Rc::new(move || services.events.restore_read_state(before.clone()));
        let action = undo.clone();
        self.base.nav.show_toast(InAppToast::new(Some(Level::Ok), &strings::toast_marked_read(count), None).with_action(strings::UNDO, move || action()));
        self.base.nav.set_undo(Some(undo));
    }

    // --- menus, rules, copy, export ------------------------------------------------------------------

    fn show_menu(&self, group: &Rc<EventGroup>, screen: POINT) {
        let item = group.latest().clone();
        let primary = primary_label(&item, &self.services().drives.current());
        let page = |action: Box<dyn Fn(&EventsPage)>| {
            let me = self.me.clone();
            move || {
                if let Some(page) = me.upgrade() {
                    action(&page);
                }
            }
        };
        let g1 = group.clone();
        let mut entries = vec![MenuEntry::item(
            strings::ROW_DETAILS,
            page(Box::new(move |p| {
                p.list.select_only(p.list.index_of_key(g1.group_id()));
                p.open_drawer(&g1);
            })),
        )
        .icon(IconName::Info)
        .shortcut(strings::SHORTCUT_ENTER)];
        if let Some(primary) = &primary {
            let g2 = group.clone();
            let icon = if primary == strings::REC_OPEN_DRIVE { IconName::Drive } else { IconName::Play };
            entries.push(MenuEntry::item(primary, page(Box::new(move |p| p.run_primary(&g2)))).icon(icon).shortcut(strings::SHORTCUT_CTRL_ENTER));
        }
        entries.push(MenuEntry::separator());
        let g3 = group.clone();
        entries.push(
            MenuEntry::item(strings::MARK_AS_READ, page(Box::new(move |p| p.services().events.mark_read(g3.events.iter().map(|e| e.as_ref())))))
                .icon(IconName::Check)
                .enabled(group.unread_count > 0),
        );
        let g4 = group.clone();
        entries.push(MenuEntry::item(strings::IGNORE_THIS_KIND, page(Box::new(move |p| p.ignore(&g4)))).icon(IconName::Ignore).shortcut(strings::SHORTCUT_CTRL_I));
        entries.push(MenuEntry::item(strings::CHANGE_TIER, || {}).submenu(self.tier_menu(group)));
        entries.push(MenuEntry::separator());
        if let Some(disk) = item.disk_number {
            entries.push(MenuEntry::item(strings::SHOW_ONLY_THIS_DRIVE, page(Box::new(move |p| p.navigate(NavArg::Filter(EventFilter { disk_number: Some(disk), ..Default::default() }))))).icon(IconName::Filter));
        }
        let g5 = group.clone();
        entries.push(MenuEntry::item(strings::COPY_DETAILS, page(Box::new(move |p| p.copy_groups(std::slice::from_ref(&g5))))).icon(IconName::Copy).shortcut(strings::SHORTCUT_CTRL_C));
        if !item.synthetic {
            let viewer_item = item.clone();
            entries.push(MenuEntry::item(strings::OPEN_IN_EVENT_VIEWER, move || open_event_viewer(&viewer_item)).icon(IconName::Open));
        }
        KitMenu::show_at(entries, screen.x, screen.y, self.k().dpi(), self.base.nav.window(), false);
    }

    fn tier_menu(&self, group: &Rc<EventGroup>) -> Vec<MenuEntry> {
        let item = group.latest();
        let default_tier = rules::find(&item.rule_id).map_or(item.tier, |r| r.tier);
        let mut entries = Vec::new();
        for &tier in Tier::DESCENDING.iter() {
            let me = self.me.clone();
            let g = group.clone();
            entries.push(
                MenuEntry::item(strings::tier_name(tier), move || {
                    if let Some(page) = me.upgrade() {
                        page.change_tier(&g, Some(tier));
                    }
                })
                .checked(item.tier == tier),
            );
        }
        entries.push(MenuEntry::separator());
        let me = self.me.clone();
        let g = group.clone();
        entries.push(MenuEntry::item(&strings::use_default_tier(default_tier), move || {
            if let Some(page) = me.upgrade() {
                page.change_tier(&g, None);
            }
        }));
        entries
    }

    fn rule_override_undo(&self, rule: String) -> Rc<dyn Fn()> {
        let previous = self.services().settings().rule_overrides.get(&rule).cloned();
        let services = self.services().clone();
        Rc::new(move || services.set_rule_override(&rule, previous.as_deref()))
    }

    fn ignore(&self, group: &EventGroup) {
        let rule = group.latest().rule_id.clone();
        let hidden = self.services().events.snapshot().iter().filter(|e| e.rule_id.eq_ignore_ascii_case(&rule)).count() as i64;
        let undo = self.rule_override_undo(rule.clone());
        self.services().set_rule_override(&rule, Some(rules::IGNORE_VALUE));
        self.close_drawer(true);
        let action = undo.clone();
        self.base.nav.show_toast(InAppToast::new(Some(Level::Ok), &strings::toast_ignored(&group.latest().title), Some(&strings::toast_ignored_text(hidden))).with_action(strings::UNDO, move || action()));
        self.base.nav.set_undo(Some(undo));
    }

    fn change_tier(&self, group: &EventGroup, tier: Option<Tier>) {
        let rule = group.latest().rule_id.clone();
        let changed = self.services().events.snapshot().iter().filter(|e| e.rule_id.eq_ignore_ascii_case(&rule)).count() as i64;
        let undo = self.rule_override_undo(rule.clone());
        let catalog = rules::find(&rule);
        let value = match tier {
            None => None,
            Some(t) if catalog.is_some_and(|c| c.tier == t && !c.ignore) => None,
            Some(t) => Some(t.name()),
        };
        self.services().set_rule_override(&rule, value);
        let title = match tier {
            Some(shown) => strings::toast_moved(&group.latest().title, shown),
            None => strings::toast_moved_default(&group.latest().title),
        };
        let action = undo.clone();
        self.base.nav.show_toast(InAppToast::new(Some(Level::Ok), &title, Some(&strings::toast_moved_text(changed))).with_action(strings::UNDO, move || action()));
        self.base.nav.set_undo(Some(undo));
    }

    fn copy_groups(&self, groups: &[Rc<EventGroup>]) {
        let text = groups.iter().map(|g| copy_text(g)).collect::<Vec<_>>().join("\r\n\r\n");
        if clipboard::set_text(self.k().hwnd(), &text) {
            self.base.nav.show_toast(InAppToast::new(None, strings::TOAST_COPIED, None));
        } else {
            dm_core::errlog::write("Copy", "The clipboard is in use by another program.");
        }
    }

    fn export(&self, events: Vec<EventRef>) {
        let local = time::now().to_local();
        let Some(path) = file_dialog::save(self.base.nav.window(), strings::EXPORT_FILTER, &strings::export_file_name(local), "csv") else {
            return;
        };
        std::thread::spawn(move || {
            let count = events.len() as i64;
            let result = write_csv(&path, &events);
            win::post(move || {
                with_page(|page| match result {
                    Ok(()) => {
                        let folder = std::path::Path::new(&path).parent().map_or_else(|| path.clone(), |p| p.to_string_lossy().into_owned());
                        page.base.nav.show_toast(InAppToast::new(Some(Level::Ok), &strings::toast_exported(count), None).with_action(strings::OPEN_FOLDER, move || super::open(&folder)));
                    }
                    Err(error) => {
                        dm_core::errlog::write("Export", &error);
                        page.base.nav.show_toast(InAppToast::new(Some(Level::Critical), strings::TOAST_EXPORT_FAILED, Some(&strings::toast_export_failed_text(&error))));
                    }
                });
            });
        });
    }

    fn selected_events(&self) -> Vec<EventRef> {
        self.selected_groups().iter().flat_map(|g| g.events.iter().cloned()).collect()
    }

    fn mark_selected_read(&self) {
        let services = self.services().clone();
        let before = services.events.read_view();
        let events: Vec<EventRef> = self.selected_events().into_iter().filter(|e| before.is_unread(e)).collect();
        if events.is_empty() {
            return;
        }
        services.events.mark_read(events.iter().map(|e| e.as_ref()));
        let undo: Rc<dyn Fn()> = Rc::new(move || services.events.restore_read_state(before.clone()));
        let action = undo.clone();
        self.base.nav.show_toast(InAppToast::new(Some(Level::Ok), &strings::toast_marked_read(events.len() as i64), None).with_action(strings::UNDO, move || action()));
        self.base.nav.set_undo(Some(undo));
    }

    /// Render harness: opens the drawer on the first event row.
    pub fn preview_drawer(&self) {
        let rows = self.rows.borrow().clone();
        if let Some(index) = rows.iter().position(|r| as_group(r).is_some())
            && let Some(group) = self.group_of(&rows[index])
        {
            self.list.select_only(index as i32);
            self.open_drawer(&group);
        }
    }

    /// Render harness: selects the first event rows.
    pub fn preview_selection(&self, count: usize) {
        let indexes: Vec<i32> = self.rows.borrow().iter().enumerate().filter(|(_, r)| as_group(r).is_some()).map(|(i, _)| i as i32).take(count).collect();
        let Some(&first) = indexes.first() else {
            return;
        };
        self.list.select_only(first);
        for &index in &indexes[1..] {
            self.list.toggle_selection(index);
        }
    }

    /// Render harness: filters that match nothing.
    pub fn preview_no_match(&self) {
        self.tiers.borrow_mut().insert(Tier::Low);
        self.kinds.borrow_mut().insert(ErrorKind::Capacity);
        self.apply(false);
    }

    fn focused_group(&self) -> Option<Rc<EventGroup>> {
        if self.drawer.visible() { self.drawer.group() } else { self.list.focused_row().and_then(|r| self.group_of(&r)) }
    }
}

fn drive_label(number: i32, drives: &DriveSnapshot) -> String {
    match drives.find_disk(number) {
        Some(disk) => strings::drop_disk(number, &disk.display_name()),
        None => strings::device_disk_missing(number),
    }
}

fn second_line(item: &DiskEvent) -> String {
    if item.synthetic {
        return strings::row_health_check(&item.device_text);
    }
    let first = if item.device_text.is_empty() { strings::kind_name(item.kind).to_string() } else { item.device_text.clone() };
    strings::row_device(&first, &item.provider, item.event_id)
}

/// The text "Copy details" puts on the clipboard.
pub fn copy_text(group: &EventGroup) -> String {
    let item = group.latest();
    let mut lines = vec![
        strings::copy_header(item.tier, &item.title),
        format::exact_time(item.time_utc),
        strings::copy_device(if item.device_text.is_empty() { strings::kind_name(item.kind) } else { item.device_text.as_str() }),
        strings::copy_source(&item.provider, item.event_id, &item.log),
    ];
    if group.count() > 1 {
        lines.push(strings::copy_occurrences(group.count() as i64));
    }
    lines.push(String::new());
    lines.push(strings::copy_labelled(strings::WHAT_THIS_MEANS, &item.explanation));
    lines.push(strings::copy_labelled(strings::WHY_IT_MATTERS_LABEL, &item.why_it_matters));
    lines.push(strings::copy_labelled(strings::WHAT_YOU_CAN_DO, &item.advice));
    lines.push(String::new());
    let mut text = lines.join("\r\n");
    text.push_str("\r\n");
    text.push_str(&item.message);
    text
}

/// CSV export: every field quoted, UTF-8 with a byte-order mark.
fn write_csv(path: &str, events: &[EventRef]) -> Result<(), String> {
    let mut csv = String::from("\u{feff}");
    csv.push_str(&strings::CSV_COLUMNS.iter().map(|c| quote(c)).collect::<Vec<_>>().join(","));
    csv.push_str("\r\n");
    for item in events {
        let local = item.time_local();
        let p = local.parts();
        let offset = (local.0 - item.time_utc.0) / TICKS_PER_MINUTE;
        let sign = if offset < 0 { '-' } else { '+' };
        let time = format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}{sign}{:02}:{:02}", p.year, p.month, p.day, p.hour, p.minute, p.second, offset.abs() / 60, offset.abs() % 60);
        let fields = [
            time,
            strings::tier_name(item.tier).to_string(),
            strings::kind_name(item.kind).to_string(),
            item.title.clone(),
            item.device_text.clone(),
            item.volume.clone().unwrap_or_default(),
            item.disk_number.map(|n| n.to_string()).unwrap_or_default(),
            item.log.clone(),
            item.provider.clone(),
            item.event_id.to_string(),
            item.record_id.to_string(),
            item.rule_id.clone(),
            item.message.clone(),
        ];
        csv.push_str(&fields.iter().map(|f| quote(f)).collect::<Vec<_>>().join(","));
        csv.push_str("\r\n");
    }
    std::fs::write(path, csv).map_err(|e| e.to_string())
}

fn quote(field: &str) -> String {
    format!("\"{}\"", field.replace('"', "\"\"").replace("\r\n", " ").replace(['\n', '\r'], " "))
}

impl KitControl for EventsPage {
    fn kit(&self) -> &Kit {
        &self.base.kit
    }

    /// Paints the gap the frame leaves for the "Group by" caption and the chip divider.
    fn paint(&self, g: &mut Graphics) {
        let k = self.k();
        let t = k.t();
        if !self.narrow.get() && self.group.kit().visible() {
            let b = self.group.kit().bounds();
            draw::text_right(g, strings::GROUP_BY, &k.font(FontRole::Body), b.left as f32 - k.sf(8.0), b.top as f32 + (b.bottom - b.top) as f32 / 2.0, t.text2);
        }
        let divider = self.frame.divider_x.get();
        if divider > 0 {
            let x = (divider as f32 + k.sf(8.0)).floor() + k.sf(0.5);
            draw::line(g, t.stroke, k.sc(), x, k.sf(4.0), x, k.sf(24.0));
        }
    }

    fn on_child_layout(&self) {
        self.base.request_layout();
    }
}

impl Page for EventsPage {
    fn base(&self) -> &PageBase {
        &self.base
    }

    fn key(&self) -> &'static str {
        "Events"
    }

    fn title(&self) -> String {
        strings::PAGE_EVENTS.to_string()
    }

    fn toolbar(&self) -> Vec<Rc<Button>> {
        vec![self.refresh.clone(), self.find.clone(), self.export.clone(), self.mark_all.clone()]
    }

    fn refresh_data(&self, reasons: u32) {
        use super::reason;
        if reasons & (reason::EVENTS | reason::SETTINGS | reason::DRIVES | reason::MONITOR) != 0 {
            self.apply(true);
            self.show_wanted();
        }
    }

    fn focus_search(&self) -> bool {
        self.search.kit().set_visible(true);
        self.frame.on_layout();
        self.search.focus();
        true
    }

    fn handle_escape(&self) -> bool {
        if self.drawer.visible() {
            self.close_drawer(true);
            return true;
        }
        if self.list.selected_count() > 0 {
            self.list.clear_selection();
            return true;
        }
        false
    }

    fn navigate(&self, argument: NavArg) {
        match argument {
            NavArg::EventKey(key) => self.show_event(&key),
            NavArg::Filter(filter) => {
                self.wanted.take();
                self.clear_filters(false);
                if let Some(tiers) = filter.tiers {
                    self.tiers.borrow_mut().extend(tiers);
                }
                self.disk.set(filter.disk_number);
                self.unread_only.set(filter.unread_only);
                self.show.set_selected_index(if filter.unread_only { 1 } else { 0 });
                self.close_drawer(true);
                self.apply(false);
                let index = self.drive_numbers.borrow().iter().position(|n| *n == self.disk.get()).unwrap_or(0);
                self.drive.set_selected_index(index);
            }
            _ => {}
        }
    }

    fn deactivate(&self) {
        self.wanted.take();
        self.close_drawer(false);
    }

    fn arrange(&self, width: i32, viewport_height: i32) -> i32 {
        let k = self.k();
        let s28 = k.s(28);
        // The kinds as chips and the grouping as buttons, if both rows have the room.
        let gap = k.s(8);
        let chips: i32 = [&self.all].into_iter().chain(&self.tier_chips).chain(&self.kind_chips).map(|chip| chip.preferred_width() + gap).sum();
        let drops: i32 = [&self.drive, &self.show, &self.range, &self.repeats].into_iter().map(|drop| drop.preferred_width(k.s(96)) + gap).sum();
        let grouping = draw::text_width(strings::GROUP_BY, &k.font(FontRole::Body)) + gap + self.group.preferred_width();
        let narrow = width < k.s(760) || chips + k.s(9) + k.s(8) - gap > width || drops + grouping > width;
        self.narrow.set(narrow);
        let mut x = 0;
        for chip in [&self.all].into_iter().chain(self.tier_chips.iter()) {
            let w = chip.preferred_width();
            chip.kit().set_bounds(x, 0, w, s28);
            x += w + k.s(8);
        }
        let chips_end = x;
        self.frame.divider_x.set(if narrow { -1 } else { x });
        x += k.s(9) + k.s(8);
        for chip in &self.kind_chips {
            chip.kit().set_visible(!narrow);
            let w = chip.preferred_width();
            chip.kit().set_bounds(x, 0, w, s28);
            x += w + k.s(8);
        }
        let mut y = k.s(40);
        x = 0;
        self.kind_drop.kit().set_visible(narrow);
        let mut drops = vec![&self.drive, &self.show, &self.range, &self.repeats];
        if narrow {
            drops.push(&self.kind_drop);
        }
        for drop in drops {
            let w = drop.preferred_width(k.s(96));
            if x > 0 && x + w > width {
                x = 0;
                y += k.s(40);
            }
            drop.kit().set_bounds(x, y, w, s28);
            x += w + k.s(8);
        }
        self.group.kit().set_visible(!narrow);
        self.group_drop.kit().set_visible(narrow);
        if narrow {
            // When the drop-downs fill their row, the grouping drop-down moves to the right end of the
            // first row, which the kind chips have left. If the tiers fill that, it gets a row of its own.
            let w = self.group_drop.preferred_width(k.s(96));
            let (group_x, group_y) = if x + w <= width {
                (width - w, y)
            } else if chips_end + w <= width {
                (width - w, 0)
            } else {
                y += k.s(40);
                (0, y)
            };
            self.group_drop.kit().set_bounds(group_x, group_y, w, s28);
        } else {
            let w = self.group.preferred_width();
            self.group.kit().set_bounds(width - w, y, w, s28);
        }
        let list_top = y + k.s(40);
        self.frame.kit.set_bounds(0, list_top, width, k.s(200).max(viewport_height - list_top));
        self.frame.on_layout();
        viewport_height.max(list_top + k.s(200))
    }

    fn process_key(&self, vk: u16, ctrl: bool, _shift: bool) -> bool {
        if !ctrl {
            return false;
        }
        match vk {
            0x49 => {
                if let Some(group) = self.focused_group() {
                    self.ignore(&group);
                    return true;
                }
                false
            }
            0x43 if !win::has_focus(self.search.edit()) => {
                let mut groups = self.selected_groups();
                if groups.is_empty()
                    && let Some(focused) = self.focused_group()
                {
                    groups.push(focused);
                }
                if groups.is_empty() {
                    return false;
                }
                self.copy_groups(&groups);
                true
            }
            VK_RETURN => {
                if let Some(group) = self.focused_group() {
                    self.run_primary(&group);
                    return true;
                }
                false
            }
            _ => false,
        }
    }
}

// --- inner controls ----------------------------------------------------------------------------------------

/// The list card: frame, optional search row, the list, its empty state, the pill and the selection bar.
struct ListFrame {
    kit: Kit,
    page: Weak<EventsPage>,
    pill: Cell<RectF>,
    pending: Cell<i64>,
    divider_x: Cell<i32>,
}

impl ListFrame {
    fn new(page: Weak<EventsPage>) -> Rc<ListFrame> {
        Rc::new(ListFrame { kit: Kit::new(), page, pill: Cell::new(RectF::default()), pending: Cell::new(0), divider_x: Cell::new(-1) })
    }

    fn set_pending_count(&self, value: i64) {
        self.pending.set(value);
        if let Some(page) = self.page.upgrade() {
            page.list.set_top_padding(if value > 0 { self.kit.s(40) } else { 0 });
        }
        self.kit.invalidate();
    }
}

impl KitControl for ListFrame {
    fn kit(&self) -> &Kit {
        &self.kit
    }

    fn on_layout(&self) {
        let Some(page) = self.page.upgrade() else {
            return;
        };
        let k = &self.kit;
        let (width, height) = (k.width(), k.height());
        let inset = k.s(1);
        let mut top = inset;
        if page.search.kit().visible() {
            page.search.kit().set_bounds(k.s(12), k.s(6), k.s(280).min(width - k.s(24)), k.s(32) - k.s(4));
            top = k.s(40);
        }
        let selection = page.selection.kit.visible();
        page.list.set_bottom_padding(if selection { k.s(64) } else { 0 });
        if page.empty.kit().visible() {
            // Nothing to list: the list keeps only its filter summary row; the empty state fills the rest.
            let summary = !page.rows.borrow().is_empty();
            let list_height = if summary { k.s(32) } else { 0 };
            page.list.kit().set_visible(summary);
            page.list.kit().set_bounds(inset, top, width - 2 * inset, list_height.max(1));
            page.empty.kit().set_bounds(inset, top + list_height, width - 2 * inset, height - top - list_height - inset);
        } else {
            page.list.kit().set_visible(true);
            page.list.kit().set_bounds(inset, top, width - 2 * inset, height - top - inset);
        }
        win::bring_to_front(page.empty.kit().hwnd());
        let bar_width = k.s(560).min(width - k.s(32));
        page.selection.kit.set_bounds((width - bar_width) / 2, height - k.s(12) - k.s(48), bar_width, k.s(48));
        win::bring_to_front(page.selection.kit.hwnd());
    }

    fn paint(&self, g: &mut Graphics) {
        let k = &self.kit;
        let t = k.t();
        let r = k.client();
        draw::fill_rounded(g, r, k.sf(8.0), t.surface);
        draw::stroke_rounded(g, r, k.sf(8.0), t.stroke, k.sc());
        if let Some(page) = self.page.upgrade()
            && page.selection.kit.visible()
        {
            let b = page.selection.kit.bounds();
            draw::shadow(g, b.left, b.top, b.right - b.left, b.bottom - b.top, k.s(8), k.dpi());
        }
        let pending = self.pending.get();
        if pending > 0 {
            g.prepare_shapes();
            let text = strings::new_events_pill(pending);
            let width = badges::pill_width(&text, k.dpi()) + k.s(8);
            let pill = RectF::new((k.width() - width) as f32 / 2.0, k.s(10) as f32, width as f32, k.s(24) as f32);
            self.pill.set(pill);
            draw::fill_rounded(g, pill, pill.h / 2.0, t.accent);
            draw::text_centered(g, &text, &k.font(FontRole::CaptionStrong), pill.x + pill.w / 2.0, pill.y + pill.h / 2.0, t.on_accent);
        }
    }

    fn on_mouse_up(&self, x: i32, y: i32) {
        if self.pending.get() > 0
            && self.pill.get().contains(x as f32, y as f32)
            && let Some(page) = self.page.upgrade()
        {
            page.apply_pending();
        }
    }
}

/// The selection bar: count, Mark as read, Copy, Export, and a close button.
struct SelectionBar {
    kit: Kit,
    page: Weak<EventsPage>,
    read: Rc<Button>,
    copy: Rc<Button>,
    export: Rc<Button>,
    close: Rc<Button>,
    count: Cell<usize>,
}

impl SelectionBar {
    fn new(page: Weak<EventsPage>) -> Rc<SelectionBar> {
        let compact = |text: &str| {
            let button = Button::new(text, ButtonVariant::Secondary);
            button.set_compact(true);
            button
        };
        let close = Button::icon_button(IconName::Close, strings::BUTTON_CLOSE, ButtonVariant::Subtle);
        close.set_compact(true);
        close.kit().set_tooltip(Some(strings::BUTTON_CLOSE));
        let bar = Rc::new(SelectionBar { kit: Kit::new(), page, read: compact(strings::MARK_AS_READ), copy: compact(strings::COPY), export: compact(strings::EVENTS_EXPORT), close, count: Cell::new(0) });
        bar.kit.set_backdrop(control::surface);
        bar
    }

    fn build(self: &Rc<Self>, parent: HWND) {
        let hwnd = control::create_hidden(self, parent);
        for button in [&self.read, &self.copy, &self.export, &self.close] {
            button.kit().set_backdrop(control::raised);
            control::create(button, hwnd, 0, 0, 0, 0);
        }
        let on = |action: fn(&EventsPage)| {
            let page = self.page.clone();
            move || {
                if let Some(page) = page.upgrade() {
                    action(&page);
                }
            }
        };
        self.read.on_click.set(on(|p| p.mark_selected_read()));
        self.copy.on_click.set(on(|p| p.copy_groups(&p.selected_groups())));
        self.export.on_click.set(on(|p| p.export(p.selected_events())));
        self.close.on_click.set(on(|p| p.list.clear_selection()));
    }

    fn refresh(&self, selected: usize) {
        self.count.set(selected);
        let show = selected >= 2;
        if show != self.kit.visible() {
            self.kit.set_visible(show);
            if let Some(page) = self.page.upgrade() {
                page.frame.on_layout();
                page.frame.kit.invalidate();
            }
        }
        self.kit.invalidate();
    }
}

impl KitControl for SelectionBar {
    fn kit(&self) -> &Kit {
        &self.kit
    }

    fn on_layout(&self) {
        let k = &self.kit;
        let mut x = k.s(104);
        for button in [&self.read, &self.copy, &self.export] {
            button.size_to_content();
            let (w, h) = (button.kit().width(), button.kit().height());
            button.kit().set_location(x, (k.height() - h) / 2);
            x += w + k.s(8);
        }
        self.close.kit().set_bounds(k.width() - k.s(10) - k.s(28), (k.height() - k.s(28)) / 2, k.s(28), k.s(28));
    }

    fn paint(&self, g: &mut Graphics) {
        let k = &self.kit;
        let t = k.t();
        let r = k.client();
        draw::fill_rounded(g, r, k.sf(8.0), t.raised);
        draw::stroke_rounded(g, r, k.sf(8.0), t.stroke_strong, k.sc());
        draw::text(g, &strings::selected_count(self.count.get() as i64), &k.font(FontRole::BodyStrong), k.sf(16.0), k.height() as f32 / 2.0, t.text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(title: &str, message: &str, event_id: i32) -> DiskEvent {
        DiskEvent {
            key: format!("System|{event_id}|1"),
            title: title.into(),
            message: message.into(),
            device_text: "C: · Samsung SSD 980 (Disk 0)".into(),
            provider: "storahci".into(),
            rule_id: "storahci:129".into(),
            event_id,
            ..Default::default()
        }
    }

    #[test]
    fn searching_finds_what_it_always_found() {
        // Every text lowercased for every event, as the page did it.
        let before = |item: &DiskEvent, search: &str| {
            let needle = search.to_lowercase();
            let contains = |text: &str| text.to_lowercase().contains(&needle);
            contains(&item.title) || contains(&item.message) || contains(&item.device_text) || contains(&item.provider) || contains(&item.rule_id) || item.event_id.to_string() == search
        };
        let events = [
            event("Bad block on disk", r"The device, \Device\Harddisk0\DR0, has a bad block.", 7),
            event("Größe überschritten", "ÉCHEC du contrôleur — réinitialisé", 129),
            event("不良ブロック", "デバイス \\Device\\Harddisk1\\DR1 に不良ブロックがあります。", 1129),
        ];
        let mut found = 0;
        for search in ["bad", "BLOCK", "harddisk0\\dr0", "samsung ssd", "· S", "STORAHCI:129", "7", "07", "129", "29", "größe", "GRÖSSE", "échec DU", "ブロック", "デバイス \\device", "nothing", "-1", "é"] {
            for item in &events {
                let expected = before(item, search);
                found += expected as i32;
                assert_eq!(Search::new(search).matches(item), expected, "{search} in {}", item.title);
            }
        }
        assert!(found > 20);
        assert!(events.iter().all(|item| Search::new("").matches(item)));
    }
}

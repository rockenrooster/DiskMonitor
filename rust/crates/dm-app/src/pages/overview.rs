//! Overview: "Are my drives OK, and what should I do next?" in one glance. Every element is
//! clickable and lands on a pre-filtered view. One view model is rebuilt per refresh; painting reads
//! only it (C# OverviewPage.cs).

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::{Rc, Weak};
use std::sync::Arc;

use dm_core::drives::HealthStatus;
use dm_core::events::Tier;
use dm_core::events::store::EventRef;
use dm_core::notify::toast::ToastSetting;
use dm_core::services::AppServices;
use dm_core::state::ScanRecord;
use dm_core::time::{self, UtcTime};
use dm_core::{format, startup, strings};
use windows_sys::Win32::Foundation::HWND;

use super::{CardTarget, EventFilter, InAppToast, Page, PageBase, ScanOfferReason, TargetCard, reason};
use crate::kit::buttons::{Button, ButtonVariant};
use crate::kit::control::{self, Kit, KitControl};
use crate::kit::surfaces::InfoBar;
use crate::kit::{badges, graphics, lists};
use crate::shell::Nav;
use crate::ui::draw;
use crate::ui::gdip::{Graphics, RectF};
use crate::ui::icons::IconName;
use crate::ui::theme::{FontRole, Level};

#[derive(Clone, Copy, PartialEq)]
enum StepKind {
    OpenDrive,
    ReviewCritical,
    Scan,
    ReviewHigh,
    NotificationSettings,
    TurnOnStartup,
    CheckDisk,
}

#[derive(Clone)]
struct Step {
    tier: Tier,
    count: i64,
    order: usize,
    kind: StepKind,
    title: String,
    detail: String,
    button: String,
    disk: Option<i32>,
    volume: Option<String>,
    reported_utc: Option<UtcTime>,
}

struct DriveRow {
    number: i32,
    name: String,
    health: HealthStatus,
    counts: Vec<(Tier, i64)>,
    total: i64,
}

struct ViewModel {
    loading: bool,
    monitor_error: Option<String>,
    snoozed_until: Option<UtcTime>,
    healthy: i64,
    reporting: i64,
    attention: i64,
    no_data: i64,
    unread_attention: i64,
    latest: Option<EventRef>,
    total_events: i64,
    last_scan: Option<String>,
    next_scan: Option<String>,
    unread_by_tier: HashMap<Tier, i64>,
    last24_by_tier: HashMap<Tier, i64>,
    drives: Vec<DriveRow>,
    steps: Vec<Step>,
    recent: Vec<EventRef>,
    per_day: Vec<f64>,
}

impl ViewModel {
    fn empty() -> ViewModel {
        ViewModel {
            loading: true,
            monitor_error: None,
            snoozed_until: None,
            healthy: 0,
            reporting: 0,
            attention: 0,
            no_data: 0,
            unread_attention: 0,
            latest: None,
            total_events: 0,
            last_scan: None,
            next_scan: None,
            unread_by_tier: HashMap::new(),
            last24_by_tier: HashMap::new(),
            drives: Vec::new(),
            steps: Vec::new(),
            recent: Vec::new(),
            per_day: Vec::new(),
        }
    }

    fn build(services: &AppServices, startup_enabled: bool, toast_setting: ToastSetting) -> ViewModel {
        let now = time::now();
        let events = services.events.snapshot();
        let unread = services.events.unread();
        let drives = services.drives.current();
        let loading = !services.history_loaded();
        let days = services.settings().history_days;

        let count = |f: &dyn Fn(HealthStatus) -> bool| drives.disks.iter().filter(|d| f(d.health)).count() as i64;
        let healthy = count(&|h| h == HealthStatus::Good);
        let reporting = count(&|h| h != HealthStatus::Unknown);
        let attention = count(&|h| matches!(h, HealthStatus::Caution | HealthStatus::Bad));
        // A drive that has been asleep since the start may well report health data once it wakes.
        let no_data = drives.disks.iter().filter(|d| d.health == HealthStatus::Unknown && !d.health_read_utc.is_min()).count() as i64;

        let unread_by_tier: HashMap<Tier, i64> = Tier::DESCENDING.iter().map(|&tier| (tier, unread.for_tier(tier))).collect();
        let mut last24: HashMap<Tier, i64> = Tier::DESCENDING.iter().map(|&tier| (tier, 0)).collect();
        let mut per_disk: HashMap<i32, HashMap<Tier, i64>> = HashMap::new();
        let mut per_day = vec![0.0; days.min(90).max(0) as usize];
        let day_starts = time::day_starts(now.to_local(), per_day.len());
        for item in events.iter() {
            if now.seconds_since(item.time_utc) <= 24.0 * 3600.0 {
                *last24.entry(item.tier).or_insert(0) += 1;
            }
            if let Some(disk) = item.disk_number {
                *per_disk.entry(disk).or_default().entry(item.tier).or_insert(0) += 1;
            }
            // 0 is before the first day shown, the highest after today.
            let day = day_starts.partition_point(|start| *start <= item.time_utc);
            if (1..day_starts.len()).contains(&day) {
                per_day[day - 1] += 1.0;
            }
        }

        let mut disks: Vec<_> = drives.disks.iter().collect();
        disks.sort_by_key(|d| d.number);
        let drive_rows = disks
            .iter()
            .map(|d| {
                let counts: Vec<(Tier, i64)> = per_disk.get(&d.number).map(|m| m.iter().map(|(&t, &c)| (t, c)).collect()).unwrap_or_default();
                let total = counts.iter().map(|(_, c)| c).sum();
                DriveRow { number: d.number, name: strings::drive_row_name(&d.display_name(), &d.volume_letters()), health: d.health, counts, total }
            })
            .collect();

        let scans: Vec<(String, ScanRecord)> = services.state.read(|s| s.scans.iter().map(|(k, v)| (k.to_string(), v.clone())).collect());
        let mut last_scan: Option<&(String, ScanRecord)> = None;
        for scan in &scans {
            if last_scan.is_none_or(|l| scan.1.time_utc > l.1.time_utc) {
                last_scan = Some(scan);
            }
        }
        let last_text = last_scan.map(|(volume, record)| strings::check_disk_last_value(volume, record.outcome(), record.time_utc));
        let next_text = services.proactive.next_routine_utc().map(strings::check_disk_next_value);

        let mut recent = Vec::new();
        let mut groups = HashSet::new();
        for item in events.iter() {
            if groups.insert(item.group_key()) {
                recent.push(item.clone());
                if recent.len() == 4 {
                    break;
                }
            }
        }

        let steps = if loading { Vec::new() } else { build_steps(services, &events, &drives, &scans, &unread, startup_enabled, toast_setting, now) };
        ViewModel {
            loading,
            monitor_error: services.monitor.last_error(),
            snoozed_until: services.notifier.is_snoozed().then(|| services.notifier.snooze_until_utc()),
            healthy,
            reporting,
            attention,
            no_data,
            unread_attention: unread.critical + unread.high + unread.medium,
            latest: events.first().cloned(),
            total_events: events.len() as i64,
            last_scan: last_text,
            next_scan: next_text,
            unread_by_tier,
            last24_by_tier: last24,
            drives: drive_rows,
            steps,
            recent,
            per_day,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn build_steps(
    services: &AppServices,
    events: &[EventRef],
    drives: &dm_core::drives::DriveSnapshot,
    scans: &[(String, ScanRecord)],
    unread: &dm_core::events::store::UnreadSummary,
    startup_enabled: bool,
    toast_setting: ToastSetting,
    now: UtcTime,
) -> Vec<Step> {
    let mut steps = Vec::new();
    let mut order = 0;
    let mut push = |steps: &mut Vec<Step>, tier, count, kind, title: String, detail: &str, button: String, disk, volume, reported| {
        steps.push(Step { tier, count, order, kind, title, detail: detail.to_string(), button, disk, volume, reported_utc: reported });
        order += 1;
    };
    for disk in drives.disks.iter().filter(|d| d.health == HealthStatus::Bad) {
        push(&mut steps, Tier::Critical, 1, StepKind::OpenDrive, strings::rec_failing_title(&disk.display_name()), strings::REC_FAILING_DETAIL, strings::REC_OPEN_DRIVE.into(), Some(disk.number), None, None);
    }
    let read = services.events.read_view();
    let first_unread = |tier: Tier| events.iter().find(|e| e.tier == tier && read.is_unread(e));
    if unread.critical > 0
        && let Some(critical) = first_unread(Tier::Critical)
    {
        push(&mut steps, Tier::Critical, unread.critical, StepKind::ReviewCritical, strings::rec_critical_title(unread.critical), &strings::rec_latest(&critical.title, &critical.device_text), strings::REC_REVIEW.into(), None, None, None);
    }
    let scan_of = |volume: &str| scans.iter().find(|(k, _)| k.eq_ignore_ascii_case(volume)).map(|(_, r)| r);
    let mut offered: HashSet<String> = HashSet::new();
    for item in events {
        let Some(volume) = item.volume.as_deref().filter(|_| item.suggest_scan) else {
            continue;
        };
        if !offered.insert(volume.to_ascii_lowercase()) {
            continue;
        }
        let older = scan_of(volume).is_none_or(|record| !record.checked() || record.time_utc < item.time_utc);
        if older && drives.find_volume(Some(volume)).is_some_and(|v| v.supports_chkdsk()) {
            let count = events.iter().filter(|e| e.suggest_scan && e.volume.as_deref().is_some_and(|v| v.eq_ignore_ascii_case(volume))).count() as i64;
            push(&mut steps, Tier::High, count, StepKind::Scan, strings::rec_damage_title(volume), strings::REC_DAMAGE_DETAIL, strings::rec_scan_button(volume), None, Some(volume.to_string()), Some(item.time_utc));
        }
    }
    if unread.high > 0
        && let Some(high) = first_unread(Tier::High)
    {
        push(&mut steps, Tier::High, unread.high, StepKind::ReviewHigh, strings::rec_high_title(unread.high), &strings::rec_latest(&high.title, &high.device_text), strings::REC_REVIEW.into(), None, None, None);
    }
    for disk in drives.disks.iter().filter(|d| d.health == HealthStatus::Caution) {
        let note = disk.health_notes.first().cloned().unwrap_or_else(|| strings::health_name(disk.health).to_string());
        push(&mut steps, Tier::Medium, 1, StepKind::OpenDrive, strings::rec_caution_title(&disk.display_name(), &note), strings::REC_CAUTION_DETAIL, strings::REC_OPEN_DRIVE.into(), Some(disk.number), None, None);
    }
    if matches!(toast_setting, ToastSetting::DisabledForApplication | ToastSetting::DisabledForUser | ToastSetting::DisabledByGroupPolicy) {
        push(&mut steps, Tier::Medium, 1, StepKind::NotificationSettings, strings::REC_BLOCKED_TITLE.into(), strings::REC_BLOCKED_DETAIL, strings::REC_OPEN_SETTINGS.into(), None, None, None);
    }
    if !startup_enabled {
        push(&mut steps, Tier::Low, 1, StepKind::TurnOnStartup, strings::REC_STARTUP_TITLE.into(), strings::REC_STARTUP_DETAIL, strings::REC_TURN_ON.into(), None, None, None);
    }
    let recent_scan = scans.iter().any(|(_, r)| r.checked() && now.seconds_since(r.time_utc) <= 30.0 * 86400.0);
    if !recent_scan && services.settings().routine_scan == "Off" {
        push(&mut steps, Tier::Low, 1, StepKind::CheckDisk, strings::REC_NO_SCAN_TITLE.into(), strings::REC_NO_SCAN_DETAIL, strings::REC_CHECK_DISK.into(), None, None, None);
    }
    // By tier, then by how many events or drives a row covers, then by table order; at most four.
    steps.sort_by(|a, b| b.tier.cmp(&a.tier).then(b.count.cmp(&a.count)).then(a.order.cmp(&b.order)));
    steps.truncate(4);
    steps
}

pub struct OverviewPage {
    base: PageBase,
    refresh: Rc<Button>,
    info_bars: RefCell<Vec<Rc<InfoBar>>>,
    drives_card: Rc<TargetCard>,
    events_card: Rc<TargetCard>,
    check_card: Rc<TargetCard>,
    tiles: Vec<Rc<TargetCard>>,
    by_drive: Rc<TargetCard>,
    steps: Rc<TargetCard>,
    recent: Rc<TargetCard>,
    step_buttons: RefCell<Vec<Rc<Button>>>,
    model: RefCell<Rc<ViewModel>>,
    startup_enabled: Cell<bool>,
    toast_setting: Cell<ToastSetting>,
    /// The CHKDSK run the model knows of.
    run_mark: Cell<(u64, bool)>,
    me: Weak<OverviewPage>,
}

fn card(title: &str) -> Rc<TargetCard> {
    let card = TargetCard::new();
    card.set_title(Some(title));
    card.kit_ref().set_backdrop(control::bg);
    card
}

impl OverviewPage {
    pub fn create(services: &Arc<AppServices>, nav: &Nav, parent: HWND) -> Rc<dyn Page> {
        let page = Rc::new_cyclic(|me: &Weak<OverviewPage>| OverviewPage {
            base: PageBase::new(services, nav),
            refresh: Button::icon_button(IconName::Refresh, strings::OVERVIEW_REFRESH_TIP, ButtonVariant::Subtle),
            info_bars: RefCell::new(Vec::new()),
            drives_card: card(strings::CARD_DRIVES),
            events_card: card(strings::CARD_EVENTS),
            check_card: card(strings::CARD_CHECK_DISK),
            tiles: (0..4)
                .map(|_| {
                    let tile = TargetCard::new();
                    tile.is_tile.set(true);
                    tile.kit_ref().set_backdrop(control::bg);
                    tile
                })
                .collect(),
            by_drive: card(strings::CARD_BY_DRIVE),
            steps: card(strings::CARD_NEXT_STEPS),
            recent: card(strings::CARD_RECENT_EVENTS),
            step_buttons: RefCell::new(Vec::new()),
            model: RefCell::new(Rc::new(ViewModel::empty())),
            startup_enabled: Cell::new(true),
            toast_setting: Cell::new(ToastSetting::Enabled),
            run_mark: Cell::new((0, false)),
            me: me.clone(),
        });
        let hwnd = control::create_hidden(&page, parent);
        {
            let services = services.clone();
            page.refresh.on_click.set(move || {
                services.monitor.reload();
                services.drives.refresh_async();
            });
        }
        let nav1 = nav.clone();
        page.drives_card.set_whole_card_action(Some(Rc::new(move || nav1.show_page("Drives"))));
        let nav2 = nav.clone();
        page.events_card.set_whole_card_action(Some(Rc::new(move || nav2.show_events(EventFilter { unread_only: true, ..Default::default() }))));
        let nav3 = nav.clone();
        page.check_card.set_whole_card_action(Some(Rc::new(move || nav3.show_page("CheckDisk"))));
        page.painter(&page.drives_card, Self::paint_drives_card);
        page.painter(&page.events_card, Self::paint_events_card);
        page.painter(&page.check_card, Self::paint_check_card);
        for (i, tile) in page.tiles.iter().enumerate() {
            let tier = Tier::DESCENDING[i];
            tile.kit_ref().set_accessible_name(strings::tier_name(tier));
            let nav = nav.clone();
            tile.set_whole_card_action(Some(Rc::new(move || nav.show_events(EventFilter { tiers: Some(HashSet::from([tier])), ..Default::default() }))));
            let me = page.me.clone();
            tile.set_painter(move |g, card| {
                if let Some(page) = me.upgrade() {
                    page.paint_tile(g, card, tier);
                }
            });
        }
        page.painter(&page.by_drive, Self::paint_by_drive);
        page.by_drive.set_keyboard_targets(true);
        page.painter(&page.steps, Self::paint_steps);
        page.painter(&page.recent, Self::paint_recent);
        page.recent.set_keyboard_targets(true);
        for card in [&page.drives_card, &page.events_card, &page.check_card].into_iter().chain(page.tiles.iter()).chain([&page.by_drive, &page.steps, &page.recent]) {
            control::create(card, hwnd, 0, 0, 0, 0);
        }
        page
    }

    fn painter(&self, card: &Rc<TargetCard>, paint: fn(&OverviewPage, &mut Graphics, &TargetCard)) {
        let me = self.me.clone();
        card.set_painter(move |g, card| {
            if let Some(page) = me.upgrade() {
                paint(&page, g, card);
            }
        });
    }

    fn k(&self) -> &Kit {
        &self.base.kit
    }

    fn model(&self) -> Rc<ViewModel> {
        self.model.borrow().clone()
    }

    fn sync_info_bars(&self) {
        let model = self.model();
        let mut wanted: Vec<(Level, String, Option<&str>)> = Vec::new();
        if let Some(error) = &model.monitor_error {
            wanted.push((Level::High, strings::info_limited(error), None));
        }
        if let Some(until) = model.snoozed_until {
            wanted.push((Level::Low, strings::info_snoozed(until), Some(strings::INFO_RESUME)));
        }
        if model.loading {
            wanted.push((Level::Low, strings::info_reading_history(self.base.services.settings().history_days), None));
        }
        let mut bars = self.info_bars.borrow_mut();
        while bars.len() > wanted.len() {
            if let Some(last) = bars.pop() {
                crate::ui::win::destroy(last.kit().hwnd());
            }
        }
        while bars.len() < wanted.len() {
            let bar = InfoBar::new();
            bar.kit().set_backdrop(control::bg);
            let services = self.base.services.clone();
            bar.on_action.set(move || services.notifier.snooze(None));
            control::create(&bar, self.k().hwnd(), 0, 0, 0, 0);
            bars.push(bar);
        }
        for (bar, (level, text, action)) in bars.iter().zip(wanted.iter()) {
            bar.configure(*level, text, *action, false);
        }
    }

    /// One button per step. They stay when the steps are worked out again, which happens at every
    /// event and drive check: a new button would take the keyboard focus from the user.
    fn sync_step_buttons(&self) {
        let model = self.model();
        let extra: Vec<Rc<Button>> = {
            let mut buttons = self.step_buttons.borrow_mut();
            let keep = buttons.len().min(model.steps.len());
            buttons.split_off(keep)
        };
        for button in extra {
            crate::ui::win::destroy(button.kit().hwnd());
        }
        for (i, step) in model.steps.iter().enumerate() {
            let existing = self.step_buttons.borrow().get(i).cloned();
            if let Some(button) = existing {
                button.set_text(&step.button);
                continue;
            }
            let button = Button::new(&step.button, if i == 0 { ButtonVariant::Primary } else { ButtonVariant::Secondary });
            button.set_compact(true);
            button.kit().set_backdrop(control::surface);
            let me = self.me.clone();
            button.on_click.set(move || {
                if let Some(page) = me.upgrade()
                    && let Some(step) = page.model().steps.get(i)
                {
                    page.run_step(step);
                }
            });
            control::create(&button, self.steps.kit_ref().hwnd(), 0, 0, 0, 0);
            self.step_buttons.borrow_mut().push(button);
        }
    }

    /// Screen readers hear what the cards and tiles show, not only what they are called.
    fn sync_names(&self) {
        let model = self.model();
        if model.loading {
            return;
        }
        self.drives_card.kit_ref().set_accessible_name(&strings::drives_card_name(model.healthy, model.reporting));
        self.events_card.kit_ref().set_accessible_name(&strings::events_card_name(model.unread_attention));
        self.check_card.kit_ref().set_accessible_name(&strings::check_disk_card_name(model.last_scan.as_deref()));
        for (tile, tier) in self.tiles.iter().zip(Tier::DESCENDING) {
            let count = |counts: &HashMap<Tier, i64>| counts.get(&tier).copied().unwrap_or(0);
            tile.kit_ref().set_accessible_name(&strings::tile_name(tier, count(&model.unread_by_tier), count(&model.last24_by_tier)));
        }
    }

    fn layout_step_buttons(&self) {
        let k = self.k();
        let width = self.steps.kit_ref().width();
        for (i, button) in self.step_buttons.borrow().iter().enumerate() {
            button.size_to_content();
            let row_top = k.s(38) + i as i32 * k.s(52);
            let (bw, bh) = (button.kit().width(), button.kit().height());
            button.kit().set_location(width - k.s(16) - bw, row_top + (k.s(52) - bh) / 2);
        }
    }

    fn run_step(&self, step: &Step) {
        let nav = &self.base.nav;
        match step.kind {
            StepKind::OpenDrive => nav.show_drive(step.disk.unwrap_or(0)),
            StepKind::ReviewCritical => nav.show_events(EventFilter { tiers: Some(HashSet::from([Tier::Critical])), unread_only: true, ..Default::default() }),
            StepKind::ReviewHigh => nav.show_events(EventFilter { tiers: Some(HashSet::from([Tier::High])), unread_only: true, ..Default::default() }),
            StepKind::Scan => nav.show_check_disk(step.volume.as_deref(), Some(ScanOfferReason { reported_utc: step.reported_utc })),
            StepKind::NotificationSettings => super::open("ms-settings:notifications"),
            StepKind::TurnOnStartup => {
                let minimized = self.base.services.settings().start_minimized;
                if startup::set_enabled(true, minimized) {
                    self.startup_enabled.set(true);
                    let me = self.me.clone();
                    let undo = move || {
                        if let Some(page) = me.upgrade() {
                            let minimized = page.base.services.settings().start_minimized;
                            startup::set_enabled(false, minimized);
                            page.startup_enabled.set(false);
                            page.refresh_data(reason::SETTINGS);
                        }
                    };
                    let undo: Rc<dyn Fn()> = Rc::new(undo);
                    let action = undo.clone();
                    nav.show_toast(InAppToast::new(Some(Level::Ok), strings::REC_STARTUP_TOAST, None).with_action(strings::UNDO, move || action()));
                    nav.set_undo(Some(undo));
                    self.refresh_data(reason::SETTINGS);
                }
            }
            StepKind::CheckDisk => nav.show_page("CheckDisk"),
        }
    }

    // --- painting ------------------------------------------------------------------------------------

    fn paint_drives_card(&self, g: &mut Graphics, card: &TargetCard) {
        let k = self.k();
        let t = k.t();
        let s = k.sc();
        let model = self.model();
        let fill = card.surface_color();
        // In high contrast the track has the colour of OkFill.
        let value_color = if t.is_high_contrast { t.accent } else { t.ok_fill };
        if model.loading || model.reporting == 0 {
            graphics::donut(g, 64.0 * s, 80.0 * s, 40.0 * s, 10.0 * s, 0.0, value_color);
            draw::text(g, strings::DASH, &k.font(FontRole::Metric), 124.0 * s, 62.0 * s, t.text);
            if !model.loading {
                draw::text_max(g, strings::DRIVES_NONE_REPORT, &k.font(FontRole::Caption), 124.0 * s, 92.0 * s, t.text2, (card.kit_ref().width() as f32 - 140.0 * s) as i32);
            }
            return;
        }
        graphics::donut(g, 64.0 * s, 80.0 * s, 40.0 * s, 10.0 * s, model.healthy as f64 / model.reporting as f64, value_color);
        draw::severity(g, Level::Ok, 54.0 * s, 70.0 * s, 20, k.dpi(), t.ok_text, fill);
        let metric = k.font(FontRole::Metric);
        let number = strings::drives_of_healthy(model.healthy, model.reporting);
        draw::text(g, &number, &metric, 124.0 * s, 62.0 * s, t.text);
        draw::text(g, strings::DRIVES_HEALTHY_SUFFIX, &k.font(FontRole::Body), 124.0 * s + draw::text_width(&number, &metric) as f32, 68.0 * s, t.text2);
        let mut captions = Vec::new();
        if model.attention > 0 {
            captions.push(strings::drives_need_attention(model.attention));
        }
        if model.no_data > 0 {
            captions.push(strings::drives_no_health_data(model.no_data));
        }
        self.paint_captions(g, card, &captions, 124.0 * s);
    }

    fn paint_events_card(&self, g: &mut Graphics, card: &TargetCard) {
        let k = self.k();
        let t = k.t();
        let s = k.sc();
        let model = self.model();
        if model.loading {
            draw::text(g, strings::DASH, &k.font(FontRole::Metric), 16.0 * s, 62.0 * s, t.text);
            return;
        }
        let metric = k.font(FontRole::Metric);
        let number = format::number(model.unread_attention);
        draw::text(g, &number, &metric, 16.0 * s, 62.0 * s, t.text);
        draw::text(g, strings::EVENTS_UNREAD_SUFFIX, &k.font(FontRole::Body), 16.0 * s + draw::text_width(&number, &metric) as f32, 68.0 * s, t.text2);
        let mut captions = Vec::new();
        if model.unread_attention == 0 {
            captions.push(strings::EVENTS_NO_NEW_PROBLEMS.to_string());
        } else if let Some(latest) = &model.latest {
            captions.push(strings::events_latest(&latest.title, latest.time_utc));
        }
        captions.push(strings::events_in_days(model.total_events, self.base.services.settings().history_days));
        self.paint_captions(g, card, &captions, 16.0 * s);
    }

    /// In a top card narrower than 320 px the first caption wraps to two lines and the second is hidden.
    fn paint_captions(&self, g: &mut Graphics, card: &TargetCard, captions: &[String], x: f32) {
        let k = self.k();
        let s = k.sc();
        let caption = k.font(FontRole::Caption);
        let card_width = card.kit_ref().width() as f32;
        let width = (card_width - x - 16.0 * s) as i32;
        let text2 = k.t().text2;
        if card_width < 320.0 * s && !captions.is_empty() {
            let lines = draw::wrap(&captions[0], &caption, width);
            for (i, line) in lines.iter().take(2).enumerate() {
                draw::text_max(g, line, &caption, x, (92.0 + 18.0 * i as f32) * s, text2, width);
            }
            return;
        }
        for (i, text) in captions.iter().take(2).enumerate() {
            draw::text_max(g, text, &caption, x, (92.0 + 18.0 * i as f32) * s, text2, width);
        }
    }

    fn paint_check_card(&self, g: &mut Graphics, card: &TargetCard) {
        let k = self.k();
        let t = k.t();
        let s = k.sc();
        let model = self.model();
        let label = k.font(FontRole::Caption);
        let body = k.font(FontRole::Body);
        let card_width = card.kit_ref().width() as f32;
        let width = (card_width - 80.0 * s) as i32;
        // A card narrower than 320 px has the second part of each value on a line of its own.
        let narrow = card_width < 320.0 * s;
        let (last_y, line_y, next_y) = if narrow { (48.0, 82.0, 100.0) } else { (52.0, 86.0, 112.0) };
        let value = |g: &mut Graphics, text: &str, y: f32| match text.split_once(strings::SEPARATOR).filter(|_| narrow) {
            Some((first, second)) => {
                draw::text_max(g, first, &body, 64.0 * s, y * s, t.text, width);
                draw::text_max(g, second, &label, 64.0 * s, (y + 17.0) * s, t.text2, width);
            }
            None => draw::text_max(g, text, &body, 64.0 * s, y * s, t.text, width),
        };
        draw::text(g, strings::CHECK_DISK_LAST, &label, 16.0 * s, last_y * s, t.text3);
        value(g, model.last_scan.as_deref().unwrap_or(strings::CHECK_DISK_NEVER_SCANNED), last_y);
        let line = (line_y * s).floor() + 0.5;
        draw::line(g, t.stroke, s, 16.0 * s, line, card_width - 16.0 * s, line);
        draw::text(g, strings::CHECK_DISK_NEXT, &label, 16.0 * s, next_y * s, t.text3);
        value(g, model.next_scan.as_deref().unwrap_or(strings::CHECK_DISK_NO_ROUTINE), next_y);
    }

    fn paint_tile(&self, g: &mut Graphics, card: &TargetCard, tier: Tier) {
        let k = self.k();
        let t = k.t();
        let s = k.sc();
        let model = self.model();
        let fill = card.surface_color();
        draw::severity_tier(g, tier, 16.0 * s, 16.0 * s, 16, k.dpi(), fill);
        draw::text(g, strings::tier_name(tier), &k.font(FontRole::Body), 40.0 * s, 24.0 * s, t.text2);
        let count = if model.loading { strings::DASH.to_string() } else { format::number(model.unread_by_tier.get(&tier).copied().unwrap_or(0)) };
        draw::text(g, &count, &k.font(FontRole::Metric), 16.0 * s, 60.0 * s, t.text);
        if !model.loading {
            let plus = strings::tile_plus24(model.last24_by_tier.get(&tier).copied().unwrap_or(0));
            draw::text_right(g, &plus, &k.font(FontRole::Caption), card.kit_ref().width() as f32 - 16.0 * s, 66.0 * s, t.text2);
        }
    }

    fn paint_by_drive(&self, g: &mut Graphics, card: &TargetCard) {
        let k = self.k();
        let t = k.t();
        let s = k.sc();
        let dpi = k.dpi();
        let model = self.model();
        let card_width = card.kit_ref().width() as f32;
        let bar_left = (card_width * 0.35).max(300.0 * s);
        let bar_right = card_width - 152.0 * s;
        for (i, row) in model.drives.iter().enumerate() {
            let bounds = RectF::new(s, (36.0 + 36.0 * i as f32) * s, card_width - 2.0 * s, 36.0 * s);
            let hover = card.pointer_location().is_some_and(|(x, y)| bounds.contains(x as f32, y as f32));
            if hover {
                lists::row_background(g, bounds, true, false, 24.0 * s, dpi);
            }
            let cy = bounds.y + 18.0 * s;
            draw::icon(g, IconName::Drive, 16.0 * s, cy - 8.0 * s, 16, dpi, t.text2);
            let badge_width = badges::health_width(row.health, dpi);
            let badge_x = bar_left - 12.0 * s - badge_width as f32;
            draw::text_max(g, &row.name, &k.font(FontRole::BodyStrong), 44.0 * s, cy, t.text, (badge_x - 52.0 * s).max(1.0) as i32);
            badges::health(g, badge_x, cy - 10.0 * s, row.health, dpi);
            let bar = RectF::new(bar_left, cy - 4.0 * s, (bar_right - bar_left).max(0.0), 8.0 * s);
            let segments = graphics::severity_bar(Some(g), bar, &row.counts, dpi);
            if segments.is_empty() && t.is_high_contrast {
                draw::stroke_rounded(g, bar, 2.0 * s, t.stroke, s); // filled, it would look like a drive full of events
            } else if segments.is_empty() {
                draw::fill_rounded(g, bar, 2.0 * s, t.stroke);
            }
            draw::text_right(g, &strings::drive_row_count(row.total), &k.font(FontRole::Body), card_width - 16.0 * s, cy, t.text2);
            let disk = row.number;
            let nav = self.base.nav.clone();
            card.add_target(CardTarget::new(bounds, &row.name, move || nav.show_drive(disk)));
            for (tier, segment) in segments {
                let count = row.counts.iter().find(|(t, _)| *t == tier).map_or(0, |(_, c)| *c);
                let hit = segment.inflate(0.0, 6.0 * s);
                let tip = strings::segment_tip(tier, count);
                let nav = self.base.nav.clone();
                card.add_target(CardTarget::new(hit, &tip, move || nav.show_events(EventFilter { tiers: Some(HashSet::from([tier])), disk_number: Some(disk), ..Default::default() })).tooltip(Some(&tip)).not_row());
            }
            if i + 1 < model.drives.len() {
                lists::divider(g, 44.0 * s, card_width - s, bounds.bottom(), dpi);
            }
        }
    }

    fn paint_steps(&self, g: &mut Graphics, card: &TargetCard) {
        let k = self.k();
        let t = k.t();
        let s = k.sc();
        let dpi = k.dpi();
        let model = self.model();
        let (card_width, card_height) = (card.kit_ref().width() as f32, card.kit_ref().height() as f32);
        if model.steps.is_empty() {
            if !model.loading {
                draw::text_centered(g, strings::NOTHING_TO_DO, &k.font(FontRole::Body), card_width / 2.0, card_height / 2.0, t.text2);
            }
            return;
        }
        let buttons = self.step_buttons.borrow();
        for (i, step) in model.steps.iter().enumerate() {
            let top = (38.0 + 52.0 * i as f32) * s;
            draw::severity_tier(g, step.tier, 16.0 * s, top + 18.0 * s, 16, dpi, t.surface);
            let button_width = buttons.get(i).map_or(0, |b| b.kit().width()) as f32;
            let right = card_width - 16.0 * s - button_width - 16.0 * s;
            draw::text_max(g, &step.title, &k.font(FontRole::BodyStrong), 44.0 * s, top + 18.0 * s, t.text, (right - 44.0 * s) as i32);
            draw::text_max(g, &step.detail, &k.font(FontRole::Caption), 44.0 * s, top + 36.0 * s, t.text2, (right - 44.0 * s) as i32);
            if i + 1 < model.steps.len() {
                let line = (top + 52.0 * s).floor() + 0.5;
                draw::line(g, t.stroke, s, 16.0 * s, line, card_width - 16.0 * s, line);
            }
        }
    }

    fn paint_recent(&self, g: &mut Graphics, card: &TargetCard) {
        let k = self.k();
        let t = k.t();
        let s = k.sc();
        let dpi = k.dpi();
        let model = self.model();
        let days = self.base.services.settings().history_days;
        let (card_width, card_height) = (card.kit_ref().width() as f32, card.kit_ref().height() as f32);
        if model.recent.is_empty() {
            if !model.loading {
                draw::text_centered(g, &strings::recent_none(days), &k.font(FontRole::Body), card_width / 2.0, card_height / 2.0, t.text2);
            }
            return;
        }
        let pitch = 30.0 * s;
        let count = model.recent.len();
        for (i, item) in model.recent.iter().enumerate() {
            let cy = 48.0 * s + i as f32 * pitch;
            let hover = card.pointer_location().is_some_and(|(_, y)| (y as f32 - cy).abs() < pitch / 2.0);
            graphics::timeline_entry(g, 23.5 * s, cy, 40.0 * s, card_width - 16.0 * s, &item.title, &format::recent_date(item.time_utc, false, None), i == 0, i == count - 1, pitch, dpi, hover.then_some(t.accent));
            let key = item.key.clone();
            let nav = self.base.nav.clone();
            card.add_target(CardTarget::new(RectF::new(8.0 * s, cy - pitch / 2.0, card_width - 16.0 * s, pitch), &item.title, move || nav.show_event(&key)));
        }
        let caption_y = 48.0 * s + count as f32 * pitch + 8.0 * s;
        draw::text(g, &strings::recent_per_day(days), &k.font(FontRole::Caption), 16.0 * s, caption_y, t.text3);
        let spark = RectF::new(16.0 * s, caption_y + 14.0 * s, card_width - 32.0 * s, 56.0 * s);
        if spark.bottom() <= card_height - 8.0 * s {
            graphics::sparkline(g, spark, &model.per_day, dpi);
        }
    }
}

impl KitControl for OverviewPage {
    fn kit(&self) -> &Kit {
        &self.base.kit
    }

    fn on_child_layout(&self) {
        self.base.request_layout();
    }
}

impl Page for OverviewPage {
    fn base(&self) -> &PageBase {
        &self.base
    }

    fn key(&self) -> &'static str {
        "Overview"
    }

    fn title(&self) -> String {
        strings::PAGE_OVERVIEW.to_string()
    }

    fn toolbar(&self) -> Vec<Rc<Button>> {
        vec![self.refresh.clone()]
    }

    fn activate(&self) {
        // Process and registry queries run here, never in painting. Demo mode shows a machine with no extras.
        let services = &self.base.services;
        self.startup_enabled.set(services.demo_mode || startup::is_enabled());
        self.toast_setting.set(if services.demo_mode { ToastSetting::Enabled } else { services.notifier.query_windows_setting() });
    }

    fn refresh_data(&self, reasons: u32) {
        let services = &self.base.services;
        // Of a CHKDSK run only its start and its end show here, not its progress.
        let run = services.chkdsk.run_mark();
        let run_changed = self.run_mark.replace(run) != run;
        if reasons & (reason::EVENTS | reason::DRIVES | reason::MONITOR | reason::SNOOZE | reason::SETTINGS) == 0 && !run_changed {
            return;
        }
        *self.model.borrow_mut() = Rc::new(ViewModel::build(services, self.startup_enabled.get(), self.toast_setting.get()));
        self.sync_info_bars();
        self.sync_step_buttons();
        self.sync_names();
        self.base.request_layout();
        super::invalidate_all(self.k().hwnd());
    }

    fn arrange(&self, width: i32, viewport_height: i32) -> i32 {
        let k = self.k();
        let mut y = 0;
        for bar in self.info_bars.borrow().iter() {
            bar.kit().set_bounds(0, y, width, k.s(40));
            y += k.s(40) + k.s(12);
        }
        let gap = k.s(12);
        let card_width = (width - 2 * gap) / 3;
        self.drives_card.kit_ref().set_bounds(0, y, card_width, k.s(136));
        self.events_card.kit_ref().set_bounds(card_width + gap, y, card_width, k.s(136));
        self.check_card.kit_ref().set_bounds(2 * (card_width + gap), y, width - 2 * (card_width + gap), k.s(136));
        y += k.s(136) + gap;
        let tile_width = (width - 3 * gap) / 4;
        for (i, tile) in self.tiles.iter().enumerate() {
            let x = i as i32 * (tile_width + gap);
            tile.kit_ref().set_bounds(x, y, if i == 3 { width - x } else { tile_width }, k.s(88));
        }
        y += k.s(88) + gap;
        let model = self.model();
        let by_drive_height = k.s(48) + k.s(36) * (model.drives.len() as i32).max(1);
        self.by_drive.kit_ref().set_bounds(0, y, width, by_drive_height);
        y += by_drive_height + gap;
        let recent_width = k.s(340);
        let bottom_height = k.s(264).max(viewport_height - y);
        self.steps.kit_ref().set_bounds(0, y, width - recent_width - gap, bottom_height);
        self.recent.kit_ref().set_bounds(width - recent_width, y, recent_width, bottom_height);
        self.layout_step_buttons();
        y + bottom_height
    }
}

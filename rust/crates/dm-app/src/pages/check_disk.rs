//! Check Disk: "Is the file system intact, and can it be repaired?" Run CHKDSK without a command
//! prompt, watch it work, and let Disk Monitor check on its own. Nothing here starts a scan except
//! the user's click, or a proactive option the user turned on (C# CheckDiskPage.cs).

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::Arc;

use dm_core::chkdsk::service::{ChkdskService, OutputMark};
use dm_core::chkdsk::{ChkdskMode, ChkdskOutcome, ScanTrigger, runner, task};
use dm_core::drives::VolumeInfo;
use dm_core::services::AppServices;
use dm_core::settings::ROUTINE_SCAN_CHOICES;
use dm_core::state::ScanRecord;
use dm_core::{elevation, format, paths, strings, time};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{CreateSolidBrush, DeleteObject, HBRUSH, HDC, SetBkColor, SetTextColor};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_LEFT, VK_RIGHT, VK_UP};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use super::{CardTarget, InAppToast, NavArg, Page, PageBase, ScanOfferReason, TargetCard, reason};
use crate::kit::buttons::{Button, ButtonVariant, SplitButton};
use crate::kit::control::{self, Kit, KitControl};
use crate::kit::dialog::{DialogButton, KitDialog};
use crate::kit::inputs::DropDown;
use crate::kit::menu::{KitMenu, MenuEntry};
use crate::kit::surfaces::{self, EmptyState, InfoBar};
use crate::kit::toggles::Switch;
use crate::kit::{badges, graphics, lists};
use crate::shell::Nav;
use crate::shell::root::confirm_stop;
use crate::ui::draw::{self, StateIcon};
use crate::ui::gdip::{Graphics, RectF};
use crate::ui::icons::IconName;
use crate::ui::text::Font;
use crate::ui::theme::{FontRole, Level};
use crate::ui::{clipboard, native, win};

// Volumes card geometry (logical px, relative to the card).
const TABLE_TOP: i32 = 40;
const HEADER_HEIGHT: i32 = 32;
const ROW_HEIGHT: i32 = 36;

thread_local! {
    // Work finished on another thread finds the page through this (posted jobs must be Send).
    static PAGE: RefCell<Weak<CheckDiskPage>> = const { RefCell::new(Weak::new()) };
}

fn with_page(action: impl FnOnce(&Rc<CheckDiskPage>)) {
    let page = PAGE.with(|p| p.borrow().upgrade());
    if let Some(page) = page {
        action(&page);
    }
}

pub struct CheckDiskPage {
    base: PageBase,
    scan_all: Rc<Button>,
    offer: Rc<InfoBar>,
    volumes: Rc<TargetCard>,
    split: Rc<SplitButton>,
    scan: Rc<ScanCard>,
    proactive: Rc<ProactiveCard>,
    list: RefCell<Vec<VolumeInfo>>,
    records: RefCell<Vec<(String, ScanRecord)>>,
    selected: RefCell<Option<String>>,
    offer_volume: RefCell<Option<String>>,
    /// What a link asked for before the drives were read for the first time.
    asked_early: RefCell<Option<(String, Option<ScanOfferReason>)>>,
    hint: Cell<&'static str>,
    registered: Cell<bool>,
    focus_offer: Cell<bool>,
    ring_animating: Cell<bool>,
    /// The CHKDSK run of the last refresh.
    run_mark: Cell<(u64, bool)>,
    me: Weak<CheckDiskPage>,
}

impl CheckDiskPage {
    pub fn create(services: &Arc<AppServices>, nav: &Nav, parent: HWND) -> Rc<dyn Page> {
        let page = Rc::new_cyclic(|me: &Weak<CheckDiskPage>| {
            let scan_all = Button::new(strings::SCAN_ALL, ButtonVariant::Secondary);
            scan_all.set_icon(Some(IconName::Play));
            *scan_all.disabled_reason.borrow_mut() = Some(strings::SCAN_ALREADY_RUNNING.into());
            let volumes = TargetCard::new();
            volumes.set_title(Some(strings::CARD_VOLUMES));
            volumes.kit_ref().set_accessible_name(strings::CARD_VOLUMES);
            volumes.kit_ref().set_backdrop(control::bg);
            let split = SplitButton::new("");
            *split.disabled_reason.borrow_mut() = Some(strings::SCAN_ALREADY_RUNNING.into());
            split.kit().set_backdrop(control::surface);
            CheckDiskPage {
                base: PageBase::new(services, nav),
                scan_all,
                offer: InfoBar::new(),
                volumes,
                split,
                scan: ScanCard::new(me.clone()),
                proactive: ProactiveCard::new(me.clone()),
                list: RefCell::new(Vec::new()),
                records: RefCell::new(Vec::new()),
                selected: RefCell::new(None),
                offer_volume: RefCell::new(None),
                asked_early: RefCell::new(None),
                hint: Cell::new(strings::HINT_PROMPT),
                registered: Cell::new(false),
                focus_offer: Cell::new(false),
                ring_animating: Cell::new(false),
                run_mark: Cell::new((0, false)),
                me: me.clone(),
            }
        });
        PAGE.with(|p| *p.borrow_mut() = Rc::downgrade(&page));
        let hwnd = control::create_hidden(&page, parent);
        page.offer.kit().set_backdrop(control::bg);
        control::create_hidden(&page.offer, hwnd);
        control::create(&page.volumes, hwnd, 0, 0, 0, 0);
        control::create(&page.split, page.volumes.kit_ref().hwnd(), 0, 0, 0, 0);
        page.scan.build(hwnd);
        page.proactive.build(hwnd);

        let me = page.me.clone();
        page.scan_all.on_click.set(move || {
            if let Some(page) = me.upgrade() {
                page.scan_all();
            }
        });
        let me = page.me.clone();
        page.offer.on_action.set(move || {
            if let Some(page) = me.upgrade() {
                page.on_offer_action();
            }
        });
        let me = page.me.clone();
        page.offer.on_dismissed.set(move || {
            if let Some(page) = me.upgrade() {
                page.hide_offer();
            }
        });
        let me = page.me.clone();
        page.volumes.set_painter(move |g, card| {
            if let Some(page) = me.upgrade() {
                page.paint_volumes(g, card);
            }
        });
        page.volumes.set_keyboard_targets(true);
        let me = page.me.clone();
        *page.volumes.key_override.borrow_mut() = Some(Rc::new(move |vk| me.upgrade().is_some_and(|page| page.on_volumes_key(vk))));
        let me = page.me.clone();
        page.split.on_click.set(move || {
            if let Some(page) = me.upgrade() {
                let selected = page.selected.borrow().clone();
                if let Some(volume) = selected {
                    page.start_scan(&volume, ChkdskMode::Scan);
                }
            }
        });
        let me = page.me.clone();
        page.split.on_menu.set(move || {
            if let Some(page) = me.upgrade() {
                page.show_scan_menu();
            }
        });
        page
    }

    fn k(&self) -> &Kit {
        &self.base.kit
    }

    fn services(&self) -> &Arc<AppServices> {
        &self.base.services
    }

    fn selected(&self) -> Option<String> {
        self.selected.borrow().clone()
    }

    fn record(&self, volume: &str) -> Option<ScanRecord> {
        self.records.borrow().iter().find(|(k, _)| k.eq_ignore_ascii_case(volume)).map(|(_, r)| r.clone())
    }

    /// The most recent scan record of any volume, for the scan card's empty state.
    fn last_record(&self) -> Option<ScanRecord> {
        let records = self.records.borrow();
        let mut last: Option<&ScanRecord> = None;
        for (_, record) in records.iter() {
            if last.is_none_or(|l| record.time_utc > l.time_utc) {
                last = Some(record);
            }
        }
        last.cloned()
    }

    /// Selects a volume; a reason shows the offer bar. Nothing starts until the user acts.
    pub fn select_volume(&self, letter: &str, reason: Option<ScanOfferReason>) {
        let Some(volume) = runner::normalize_volume(Some(letter)) else {
            return;
        };
        let drives = self.services().drives.current();
        if drives.taken_utc.is_min() {
            // The link started the app. The first reading of the drives tells whether the volume can be scanned.
            *self.asked_early.borrow_mut() = Some((volume, reason));
            return;
        }
        *self.selected.borrow_mut() = Some(volume.clone());
        let can_scan = drives.find_volume(Some(&volume)).is_some_and(|v| v.supports_chkdsk());
        if reason.is_some() && !can_scan {
            self.hide_offer(); // an earlier one for another volume would read as the answer to this one
        } else if let Some(reason) = reason {
            *self.offer_volume.borrow_mut() = Some(volume.clone());
            let text = match reason.reported_utc {
                Some(reported) => strings::offer_damage(&volume, reported),
                None => strings::offer_ask(&volume),
            };
            self.offer.configure(Level::High, &text, Some(&strings::offer_action(&volume)), true);
            self.offer.kit().set_visible(true);
            self.focus_offer.set(true);
        }
        self.refresh_data(reason::ALL);
        self.focus_offer_when_ready();
    }

    /// Works out the approval hint on another thread: a process query never runs in layout,
    /// painting or a click.
    fn update_hint(&self) {
        if elevation::is_elevated() {
            self.set_registered(self.registered.get());
            return;
        }
        let demo = self.services().demo_mode;
        std::thread::spawn(move || {
            let registered = !demo && task::is_registered(false);
            win::post(move || with_page(|page| page.set_registered(registered)));
        });
    }

    fn set_registered(&self, registered: bool) {
        self.registered.set(registered);
        self.hint.set(if elevation::is_elevated() {
            strings::HINT_ADMIN
        } else if registered {
            strings::HINT_TASK
        } else {
            strings::HINT_PROMPT
        });
        self.proactive.refresh();
        self.volumes.kit_ref().invalidate();
    }

    fn ring_key(&self) -> usize {
        self as *const CheckDiskPage as usize
    }

    /// The scanning row's progress ring turns with the shared animation clock, but the table
    /// repaints only when its data changes; while a run is going its ring area repaints every tick.
    fn set_ring_animating(&self, on: bool) {
        if on == self.ring_animating.get() {
            return;
        }
        self.ring_animating.set(on);
        if on {
            let me = self.me.clone();
            win::animate(self.ring_key(), move |_| {
                if let Some(page) = me.upgrade()
                    && let Some(ring) = page.running_row_ring()
                {
                    win::invalidate_rect(page.volumes.kit_ref().hwnd(), ring);
                }
            });
        } else {
            win::stop_animation(self.ring_key());
        }
    }

    /// The running volume's row in the volumes card, or `None` when no listed volume is running.
    fn running_row(&self) -> Option<RECT> {
        let running = self.services().chkdsk.running_volume()?;
        let index = self.list.borrow().iter().position(|v| v.letter.eq_ignore_ascii_case(&running))?;
        let s = self.k().sc();
        let top = (TABLE_TOP + HEADER_HEIGHT + index as i32 * ROW_HEIGHT) as f32 * s;
        Some(RECT { left: 0, top: top.floor() as i32, right: self.volumes.kit_ref().width(), bottom: (top + ROW_HEIGHT as f32 * s).ceil() as i32 })
    }

    /// The progress ring in that row.
    fn running_row_ring(&self) -> Option<RECT> {
        let s = self.k().sc();
        self.running_row().map(|row| RECT { left: (458.0 * s).floor() as i32, right: (478.0 * s).ceil() as i32, ..row })
    }

    fn focus_offer_when_ready(&self) {
        if self.focus_offer.get() && self.offer.kit().visible() && win::is_visible(self.offer.kit().hwnd()) {
            self.focus_offer.set(false);
            self.offer.kit().focus();
        }
    }

    fn on_offer_action(&self) {
        let volume = self.offer_volume.borrow().clone();
        self.hide_offer();
        if let Some(volume) = volume {
            self.start_scan(&volume, ChkdskMode::Scan);
        }
    }

    fn hide_offer(&self) {
        self.offer.kit().set_visible(false);
        *self.offer_volume.borrow_mut() = None;
        self.focus_offer.set(false);
        self.base.request_layout();
    }

    fn scan_all(&self) {
        let services = self.services();
        if !services.chkdsk.is_running() && !services.demo_mode {
            services.proactive.run_routine_async(false);
        }
    }

    fn layout_split(&self) {
        let k = self.k();
        let count = self.list.borrow().len().max(1) as i32;
        let top = k.s(TABLE_TOP + HEADER_HEIGHT) + count * k.s(ROW_HEIGHT) + k.s(12);
        self.split.kit().set_bounds(k.s(16), top, self.split.preferred_width(), k.s(32));
    }

    fn select(&self, letter: &str) {
        *self.selected.borrow_mut() = Some(letter.to_string());
        self.refresh_data(0);
    }

    /// Up and Down move the single selection; Left and Right do nothing in this table.
    fn on_volumes_key(&self, vk: u32) -> bool {
        let vk = vk as u16;
        if vk == VK_LEFT || vk == VK_RIGHT {
            return true;
        }
        if vk != VK_UP && vk != VK_DOWN {
            return false;
        }
        let selectable: Vec<String> = self.list.borrow().iter().filter(|v| v.supports_chkdsk()).map(|v| v.letter.clone()).collect();
        if !selectable.is_empty() {
            let selected = self.selected();
            let index = selectable.iter().position(|l| selected.as_deref().is_some_and(|s| l.eq_ignore_ascii_case(s))).map_or(-1, |i| i as i32);
            let next = (index + if vk == VK_DOWN { 1 } else { -1 }).clamp(0, selectable.len() as i32 - 1);
            self.select(&selectable[next as usize]);
        }
        true
    }

    fn paint_volumes(&self, g: &mut Graphics, card: &TargetCard) {
        let k = self.k();
        let t = k.t();
        let s = k.sc();
        let dpi = k.dpi();
        let body = k.font(FontRole::Body);
        let strong = k.font(FontRole::BodyStrong);
        let card_width = card.kit_ref().width() as f32;
        lists::table_header(
            g,
            RectF::new(s, TABLE_TOP as f32 * s, card_width - 2.0 * s, HEADER_HEIGHT as f32 * s),
            &[(strings::COLUMN_VOLUME, 16.0 * s, false), (strings::COLUMN_FILE_SYSTEM, 260.0 * s, false), (strings::COLUMN_SIZE, 440.0 * s, true), (strings::COLUMN_LAST_SCAN, 460.0 * s, false)],
            dpi,
        );
        let mut y = (TABLE_TOP + HEADER_HEIGHT) as f32 * s;
        let mut focus = -1;
        let selected = self.selected();
        let list = self.list.borrow().clone();
        for volume in &list {
            let row = RectF::new(s, y, card_width - 2.0 * s, ROW_HEIGHT as f32 * s);
            let selectable = volume.supports_chkdsk();
            let is_selected = selectable && selected.as_deref().is_some_and(|v| volume.letter.eq_ignore_ascii_case(v));
            if selectable {
                if is_selected {
                    focus = card.target_count() as i32;
                }
                let letter = volume.letter.clone();
                let me = self.me.clone();
                card.add_target(CardTarget::new(row, &strings::volume_name(&volume.letter, &volume.label), move || {
                    if let Some(page) = me.upgrade() {
                        page.select(&letter);
                    }
                }));
            }
            y = row.bottom();
            // While a scan runs only its ring is painted again; a row reaches as far as its dividing line.
            if !g.shows(row.inflate(0.0, 2.0 * s)) {
                continue;
            }
            let hover = selectable && !is_selected && card.pointer_location().is_some_and(|(x, y)| row.contains(x as f32, y as f32));
            lists::row_background(g, row, hover, is_selected, 24.0 * s, dpi);
            let on_selected = is_selected && t.is_high_contrast;
            let text = if !selectable {
                t.text_disabled
            } else if on_selected {
                t.on_selected
            } else {
                t.text
            };
            let text2 = if !selectable {
                t.text_disabled
            } else if on_selected {
                t.on_selected
            } else {
                t.text2
            };
            let cy = row.y + ROW_HEIGHT as f32 * s / 2.0;
            draw::text(g, &volume.letter, &strong, 16.0 * s, cy, text);
            let label = if !volume.is_system {
                volume.label.clone()
            } else if volume.label.trim().is_empty() {
                strings::WINDOWS_VOLUME_UNLABELLED.to_string()
            } else if volume.label.eq_ignore_ascii_case(strings::WINDOWS_VOLUME_UNLABELLED) {
                volume.label.clone()
            } else {
                format!("{}{}", volume.label, strings::WINDOWS_SUFFIX)
            };
            let label_x = 16.0 * s + draw::text_width(&volume.letter, &strong) as f32 + 6.0 * s;
            draw::text_max(g, &label, &body, label_x, cy, text2, (244.0 * s - label_x) as i32);
            draw::text_max(g, &volume.file_system, &body, 260.0 * s, cy, text2, (80.0 * s) as i32);
            draw::text_right(g, &format::size(volume.total_bytes as f64), &body, 440.0 * s, cy, text);
            self.paint_last_scan(g, volume, 460.0 * s, cy, selectable, on_selected);
            lists::divider(g, 16.0 * s, card_width - 16.0 * s, row.bottom(), dpi);
        }
        card.set_focus_target(focus);

        // The approval hint, to the right of the split button.
        let hint_y = (TABLE_TOP + HEADER_HEIGHT) as f32 * s + list.len().max(1) as f32 * ROW_HEIGHT as f32 * s + 12.0 * s + 16.0 * s;
        let hint_x = 16.0 * s + self.split.kit().width() as f32 + 16.0 * s;
        draw::icon(g, IconName::Shield, hint_x, hint_y - 8.0 * s, 16, dpi, t.text2);
        draw::text_max(g, self.hint.get(), &k.font(FontRole::Caption), hint_x + 24.0 * s, hint_y, t.text2, (card_width - hint_x - 40.0 * s) as i32);
    }

    fn paint_last_scan(&self, g: &mut Graphics, volume: &VolumeInfo, x: f32, cy: f32, selectable: bool, on_selected: bool) {
        let k = self.k();
        let t = k.t();
        let s = k.sc();
        let dpi = k.dpi();
        let body = k.font(FontRole::Body);
        if !selectable {
            let why = if volume.foreign_driver { strings::POOL_OR_VIRTUAL } else { strings::REFS_REPAIRS_ITSELF };
            draw::text(g, why, &body, x, cy, t.text_disabled);
            return;
        }
        let chkdsk = &self.services().chkdsk;
        if chkdsk.is_running() && chkdsk.running_volume().is_some_and(|v| volume.letter.eq_ignore_ascii_case(&v)) {
            graphics::ring(g, x + 8.0 * s, cy, 8.0 * s, dpi, win::now_ms(), None);
            let percent = if chkdsk.is_waiting_for_approval() { None } else { chkdsk.progress_percent() };
            draw::text(g, &strings::scanning_percent(percent), &body, x + 24.0 * s, cy, if on_selected { t.on_selected } else { t.text });
            return;
        }
        if volume.dirty == Some(true) {
            badges::pill(g, x, cy - 10.0 * s, strings::NEEDS_CHECK, Level::Medium, dpi, false);
            return;
        }
        let Some(record) = self.record(&volume.letter) else {
            let color = if on_selected { t.on_selected } else { t.text3 };
            draw::state(g, StateIcon::Pending, x, cy - 8.0 * s, 16, dpi, color);
            draw::text(g, strings::NEVER_SCANNED, &body, x + 24.0 * s, cy, color);
            return;
        };
        let (word, level) = match record.outcome() {
            ChkdskOutcome::Failed => (strings::PILL_COULD_NOT_RUN, Level::Critical),
            ChkdskOutcome::Scheduled if time::last_start().is_some_and(|start| record.time_utc < start) => {
                draw::text(g, strings::WAS_DUE_AT_RESTART, &body, x, cy, if on_selected { t.on_selected } else { t.text2 });
                return;
            }
            ChkdskOutcome::Scheduled => (strings::PILL_SCHEDULED, Level::Low),
            _ if record.clean => (strings::PILL_CLEAN, Level::Ok),
            _ => (strings::PILL_PROBLEMS, Level::High),
        };
        let width = badges::pill(g, x, cy - 10.0 * s, word, level, dpi, false);
        draw::text(g, &format::recent_date(record.time_utc, false, None), &body, x + width as f32 + 8.0 * s, cy, if on_selected { t.on_selected } else { t.text2 });
    }

    fn show_scan_menu(&self) {
        let Some(volume) = self.selected() else {
            return;
        };
        if self.services().chkdsk.is_running() {
            return;
        }
        let ntfs = self.services().drives.current().find_volume(Some(&volume)).is_some_and(|v| v.supports_online_scan());
        let action = |mode: ChkdskMode, confirm: bool| {
            let me = self.me.clone();
            let volume = volume.clone();
            move || {
                if let Some(page) = me.upgrade() {
                    if confirm {
                        page.confirm_repair(&volume, mode);
                    } else {
                        page.start_scan(&volume, mode);
                    }
                }
            }
        };
        let entries = vec![
            MenuEntry::item(strings::MENU_SCAN_READ_ONLY, action(ChkdskMode::Scan, false)).icon(IconName::Play),
            MenuEntry::separator(),
            {
                let entry = MenuEntry::item(strings::MENU_SPOT_FIX, action(ChkdskMode::SpotFix, true)).icon(IconName::Tools).enabled(ntfs);
                if ntfs { entry } else { entry.tooltip(strings::SPOT_FIX_NEEDS_NTFS) }
            },
            MenuEntry::item(strings::MENU_REPAIR, action(ChkdskMode::Fix, true)).icon(IconName::Tools),
            MenuEntry::item(strings::MENU_REPAIR_RECOVER, action(ChkdskMode::FixAndRecover, true)).icon(IconName::Tools),
        ];
        let bounds = self.split.screen_bounds();
        KitMenu::show_at(entries, bounds.left, bounds.bottom + self.k().s(4), self.k().dpi(), self.base.nav.window(), false);
    }

    /// The repair confirmation: Cancel holds the focus because a repair changes the disk.
    fn confirm_repair(&self, volume: &str, mode: ChkdskMode) {
        if self.services().chkdsk.is_running() {
            return;
        }
        let system = self.services().drives.current().find_volume(Some(volume)).is_some_and(|v| v.is_system);
        let first = match mode {
            ChkdskMode::SpotFix => strings::REPAIR_SPOT_FIX_TEXT,
            ChkdskMode::Fix => strings::REPAIR_FIX_TEXT,
            _ => strings::REPAIR_RECOVER_TEXT,
        };
        let second = if system { strings::repair_windows_text(volume) } else { strings::REPAIR_OTHER_TEXT.to_string() };
        let confirm = if system { strings::REPAIR_SCHEDULE.to_string() } else { strings::repair_confirm(volume) };
        let dialog = KitDialog::new(&strings::repair_title(volume), 480, 0)
            .paragraph(first, FontRole::Body, false)
            .paragraph(&second, FontRole::Body, false)
            .fact(IconName::Shield, strings::REPAIR_APPROVAL)
            .button(DialogButton::new(strings::CANCEL, ButtonVariant::Secondary, 0).focused())
            .button(DialogButton::new(&confirm, ButtonVariant::Primary, 1));
        if dialog.show_over(self.base.nav.window()) == 1 {
            self.start_scan(volume, mode);
        }
    }

    fn start_scan(&self, volume: &str, mode: ChkdskMode) {
        let services = self.services();
        if services.chkdsk.is_running() || services.demo_mode {
            return;
        }
        services.chkdsk.run_async(volume, mode, false, ScanTrigger::User);
        self.refresh_data(reason::CHKDSK);
    }
}

impl KitControl for CheckDiskPage {
    fn kit(&self) -> &Kit {
        &self.base.kit
    }

    fn on_child_layout(&self) {
        self.base.request_layout();
    }

    fn on_destroy(&self) {
        win::stop_animation(self.ring_key());
    }
}

impl Page for CheckDiskPage {
    fn base(&self) -> &PageBase {
        &self.base
    }

    fn key(&self) -> &'static str {
        "CheckDisk"
    }

    fn title(&self) -> String {
        strings::PAGE_CHECK_DISK.to_string()
    }

    fn toolbar(&self) -> Vec<Rc<Button>> {
        vec![self.scan_all.clone()]
    }

    fn navigate(&self, argument: NavArg) {
        if let NavArg::ScanOffer(Some(volume), reason) = argument {
            self.select_volume(&volume, reason);
        }
    }

    fn activate(&self) {
        self.update_hint();
        self.focus_offer_when_ready();
    }

    fn deactivate(&self) {}

    fn refresh_data(&self, reasons: u32) {
        let services = self.services().clone();
        if !services.drives.current().taken_utc.is_min()
            && let Some((volume, reason)) = self.asked_early.take()
        {
            self.select_volume(&volume, reason); // and refreshes everything
            return;
        }
        let run = services.chkdsk.run_mark();
        if self.run_mark.replace(run) == run && reasons == reason::CHKDSK {
            // The same run, a little further.
            self.scan.refresh();
            if let Some(row) = self.running_row() {
                win::invalidate_rect(self.volumes.kit_ref().hwnd(), row);
            }
            return;
        }
        let mut list = services.drives.current().volumes.clone();
        list.sort_by_key(|v| v.letter.to_ascii_lowercase());
        let selectable = |letter: &str| list.iter().any(|v| v.supports_chkdsk() && v.letter.eq_ignore_ascii_case(letter));
        let current = self.selected();
        if current.as_deref().is_none_or(|s| !selectable(s)) {
            let pick = list.iter().find(|v| v.is_system && v.supports_chkdsk()).or_else(|| list.iter().find(|v| v.supports_chkdsk())).map(|v| v.letter.clone());
            *self.selected.borrow_mut() = pick;
        }
        *self.list.borrow_mut() = list;
        *self.records.borrow_mut() = services.state.read(|s| s.scans.iter().map(|(k, v)| (k.to_string(), v.clone())).collect());
        let running = services.chkdsk.is_running();
        self.set_ring_animating(running);
        self.scan_all.kit().set_enabled(!running);
        self.split.kit().set_enabled(!running && self.selected.borrow().is_some());
        let label = strings::offer_action(self.selected().as_deref().unwrap_or(""));
        if self.split.text() != label {
            self.split.set_text(&label);
        }
        self.scan.refresh();
        self.proactive.refresh();
        self.base.request_layout();
        self.volumes.kit_ref().invalidate();
    }

    fn arrange(&self, width: i32, viewport_height: i32) -> i32 {
        let k = self.k();
        let mut y = 0;
        if self.offer.kit().visible() {
            self.offer.kit().set_bounds(0, 0, width, k.s(40));
            y = k.s(40) + k.s(12);
        }
        let rows = self.list.borrow().len().max(1) as i32;
        let volumes_height = k.s(TABLE_TOP + HEADER_HEIGHT) + rows * k.s(ROW_HEIGHT) + k.s(12 + 32 + 16);
        if width >= k.s(900) {
            let right = k.s(340);
            let left = width - right - k.s(12);
            let proactive_height = self.proactive.measure(right);
            self.volumes.kit_ref().set_bounds(0, y, left, volumes_height);
            let scan_top = y + volumes_height + k.s(12);
            let bottom = viewport_height.max((scan_top + k.s(220)).max(y + proactive_height));
            self.scan.kit.set_bounds(0, scan_top, left, bottom - scan_top);
            self.proactive.kit.set_bounds(left + k.s(12), y, right, bottom - y);
            self.layout_split();
            return bottom;
        }
        self.volumes.kit_ref().set_bounds(0, y, width, volumes_height);
        y += volumes_height + k.s(12);
        self.scan.kit.set_bounds(0, y, width, k.s(300));
        y += k.s(300) + k.s(12);
        let height = self.proactive.measure(width);
        self.proactive.kit.set_bounds(0, y, width, height);
        self.layout_split();
        y + height
    }
}

// --- the scan card -----------------------------------------------------------------------------------

const HEADING_Y: i32 = 56;
const SUBLINE_Y: i32 = 80;
const PROGRESS_Y: i32 = 120;
const RESULT_TOP: i32 = 100;
const CONSOLE_TOP: i32 = 152;

/// The scan card: the empty state until something runs this session, then the run's heading,
/// progress or result, and CHKDSK's console output.
struct ScanCard {
    kit: Kit,
    page: Weak<CheckDiskPage>,
    empty: Rc<EmptyState>,
    result: Rc<InfoBar>,
    console: Cell<HWND>,
    console_font: RefCell<Option<Rc<Font>>>,
    brush: Cell<HBRUSH>,
    copy: Rc<Button>,
    stop: Rc<Button>,
    /// The output the console shows: up to where, and how many lines.
    mark: Cell<OutputMark>,
    lines: Cell<usize>,
    animating: Cell<bool>,
}

impl ScanCard {
    fn new(page: Weak<CheckDiskPage>) -> Rc<ScanCard> {
        let empty = EmptyState::new();
        empty.icon.set(IconName::Scans);
        empty.icon_size.set(32);
        *empty.headline.borrow_mut() = strings::NO_SCAN_RUNNING.to_string();
        empty.kit().set_backdrop(control::surface);
        let copy = Button::icon_button(IconName::Copy, strings::COPY_OUTPUT, ButtonVariant::Subtle);
        copy.set_compact(true);
        copy.kit().set_tooltip(Some(strings::COPY_OUTPUT));
        copy.kit().set_backdrop(control::bg);
        let stop = Button::new(strings::BUTTON_STOP, ButtonVariant::Secondary);
        stop.kit().set_backdrop(control::surface);
        let card = Rc::new(ScanCard {
            kit: Kit::interactive(),
            page,
            empty,
            result: InfoBar::new(),
            console: Cell::new(std::ptr::null_mut()),
            console_font: RefCell::new(None),
            brush: Cell::new(std::ptr::null_mut()),
            copy,
            stop,
            mark: Cell::new(OutputMark::default()),
            lines: Cell::new(0),
            animating: Cell::new(false),
        });
        card.kit.set_tab_stop(false);
        card.kit.set_backdrop(control::bg);
        card
    }

    fn build(self: &Rc<Self>, parent: HWND) {
        let hwnd = control::create(self, parent, 0, 0, 0, 0);
        self.empty.create(hwnd);
        self.result.kit().set_backdrop(control::surface);
        control::create_hidden(&self.result, hwnd);
        let console = unsafe {
            CreateWindowExW(
                0,
                dm_core::win::to_wide("EDIT").as_ptr(),
                std::ptr::null(),
                WS_CHILD | WS_VSCROLL | (ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32,
                0,
                0,
                0,
                0,
                hwnd,
                std::ptr::null_mut(),
                win::instance(),
                std::ptr::null(),
            )
        };
        self.console.set(console);
        // An EDIT takes 32,767 characters unless told otherwise; a scan of a large volume prints more.
        unsafe { SendMessageW(console, windows_sys::Win32::UI::Controls::EM_SETLIMITTEXT, 0x7FFF_FFFE, 0) };
        control::create_hidden(&self.copy, hwnd);
        control::create_hidden(&self.stop, hwnd);
        self.apply_font();
        self.apply_theme();

        let page = self.page.clone();
        self.empty.button().on_click.set(move || {
            if let Some(page) = page.upgrade()
                && let Some(volume) = page.selected()
            {
                page.start_scan(&volume, ChkdskMode::Scan);
            }
        });
        let page = self.page.clone();
        self.result.on_action.set(move || {
            if let Some(page) = page.upgrade()
                && let Some(last) = page.services().chkdsk.last_result()
                && last.outcome == ChkdskOutcome::Problems
            {
                page.confirm_repair(&last.volume, ChkdskMode::Fix);
            }
        });
        let page = self.page.clone();
        self.copy.on_click.set(move || {
            if let Some(page) = page.upgrade() {
                page.scan.copy_output();
            }
        });
        let page = self.page.clone();
        self.stop.on_click.set(move || {
            if let Some(page) = page.upgrade() {
                confirm_stop(page.base.nav.window(), &page.services().chkdsk);
            }
        });
    }

    fn apply_font(&self) {
        let font = self.kit.font(FontRole::Mono);
        unsafe { SendMessageW(self.console.get(), WM_SETFONT, font.hfont as usize, 1) };
        *self.console_font.borrow_mut() = Some(font);
    }

    /// The console's colours and native leftovers (its scroll bar) follow the theme.
    fn apply_theme(&self) {
        let old = self.brush.replace(unsafe { CreateSolidBrush(self.kit.t().bg.colorref()) });
        if !old.is_null() {
            unsafe { DeleteObject(old) };
        }
        native::apply_native_theme(self.console.get(), self.kit.t().is_dark);
        win::invalidate(self.console.get());
    }

    fn chkdsk(&self) -> Option<Arc<ChkdskService>> {
        self.page.upgrade().map(|p| p.services().chkdsk.clone())
    }

    fn shows_run(&self) -> bool {
        self.chkdsk().is_some_and(|c| c.is_running() || c.last_result().is_some())
    }

    fn console_inset(&self) -> RECT {
        let k = &self.kit;
        let (x, y) = (k.s(16), k.s(CONSOLE_TOP));
        let w = (k.width() - k.s(32)).max(0);
        let h = k.s(40).max(k.height() - k.s(CONSOLE_TOP) - k.s(16));
        RECT { left: x, top: y, right: x + w, bottom: y + h }
    }

    /// Feeds the console with the new lines only (or all that are left, after another run started or
    /// the oldest were dropped) and updates the state.
    fn refresh(&self) {
        let Some(page) = self.page.upgrade() else {
            return;
        };
        let chkdsk = page.services().chkdsk.clone();
        let console = self.console.get();
        let (mark, replace, new) = chkdsk.output_after(self.mark.get());
        self.mark.set(mark);
        if replace {
            win::set_title(console, "");
            self.lines.set(0);
        }
        if !new.is_empty() {
            let text = format!("{}{}", if self.lines.get() > 0 { "\r\n" } else { "" }, new.join("\r\n"));
            unsafe {
                let length = GetWindowTextLengthW(console) as usize;
                SendMessageW(console, windows_sys::Win32::UI::Controls::EM_SETSEL, length, length as isize);
                let wide = dm_core::win::to_wide(&text);
                SendMessageW(console, windows_sys::Win32::UI::Controls::EM_REPLACESEL, 0, wide.as_ptr() as isize);
            }
            self.lines.set(self.lines.get() + new.len());
        }
        let has_output = self.lines.get() > 0;
        let shows = self.shows_run();
        let running = chkdsk.is_running();
        self.empty.kit().set_visible(!shows);
        if !shows {
            *self.empty.message.borrow_mut() = Some(match page.last_record() {
                Some(last) => strings::last_scan_sentence(last.time_utc),
                None => strings::NO_VOLUME_SCANNED.to_string(),
            });
            self.empty.set_button_text(Some(&strings::offer_action(page.selected().as_deref().unwrap_or(""))));
            self.empty.kit().invalidate();
        }
        win::set_visible(console, shows && has_output);
        self.copy.kit().set_visible(shows && has_output);
        self.stop.kit().set_visible(running && !chkdsk.is_waiting_for_approval() && chkdsk.running_mode().is_read_only());
        let result = if running { None } else { chkdsk.last_result() };
        self.result.kit().set_visible(result.is_some());
        if let Some(result) = &result {
            let (level, text) = crate::shell::MainWindow::check_disk_result_text(result);
            self.result.configure(level, &text, (result.outcome == ChkdskOutcome::Problems).then_some(strings::MENU_REPAIR), false);
        }
        self.set_animating(running);
        self.on_layout();
        self.kit.invalidate();
    }

    fn key(&self) -> usize {
        self as *const ScanCard as usize
    }

    fn set_animating(&self, on: bool) {
        if on == self.animating.get() {
            return;
        }
        self.animating.set(on);
        if on {
            let page = self.page.clone();
            win::animate(self.key(), move |_| {
                if let Some(page) = page.upgrade() {
                    // What moves: the ring beside the heading while the prompt is open, then the progress line.
                    let k = &page.scan.kit;
                    let line = if page.services().chkdsk.is_waiting_for_approval() { HEADING_Y } else { PROGRESS_Y };
                    win::invalidate_rect(k.hwnd(), RECT { left: 0, top: k.s(line - 16), right: k.width(), bottom: k.s(line + 16) });
                }
            });
        } else {
            win::stop_animation(self.key());
        }
    }

    fn copy_output(&self) {
        let output = self.chkdsk().map(|c| c.output().join("\r\n")).unwrap_or_default();
        if output.is_empty() {
            return;
        }
        if clipboard::set_text(self.kit.hwnd(), &output) {
            if let Some(page) = self.page.upgrade() {
                page.base.nav.show_toast(InAppToast::new(None, strings::TOAST_COPIED, None));
            }
        } else {
            dm_core::errlog::write("Copy output", "The clipboard is in use by another program.");
        }
    }

    /// Progress bar (8 high) with the percentage beside it, then "Time left" at the right.
    fn paint_progress(&self, g: &mut Graphics, chkdsk: &ChkdskService) {
        let k = &self.kit;
        let t = k.t();
        let s = k.sc();
        let caption = k.font(FontRole::Caption);
        let body = k.font(FontRole::Body);
        let cy = PROGRESS_Y as f32 * s;
        let left = chkdsk.time_left_seconds().map_or_else(|| strings::ESTIMATING.to_string(), |seconds| format::duration(seconds, true));
        let value_width = draw::text_width(&left, &body) as f32;
        let label_width = draw::text_width(strings::TIME_LEFT, &caption) as f32;
        let group_x = k.width() as f32 - 16.0 * s - value_width - 8.0 * s - label_width;
        draw::text(g, strings::TIME_LEFT, &caption, group_x, cy, t.text3);
        draw::text(g, &left, &body, group_x + label_width + 8.0 * s, cy, t.text);
        let percent = chkdsk.progress_percent();
        let bar_right = group_x - 24.0 * s - draw::text_width(&format::percent(100.0), &body) as f32 - 12.0 * s;
        graphics::progress_bar(g, RectF::new(16.0 * s, cy - 4.0 * s, (bar_right - 16.0 * s).max(0.0), 8.0 * s), percent.map(|p| p as f64 / 100.0), win::now_ms(), None);
        if let Some(p) = percent {
            draw::text(g, &format::percent(p as f64), &body, bar_right + 12.0 * s, cy, t.text);
        }
    }
}

impl KitControl for ScanCard {
    fn kit(&self) -> &Kit {
        &self.kit
    }

    fn on_layout(&self) {
        let k = &self.kit;
        let (width, height) = (k.width(), k.height());
        self.empty.kit().set_bounds(k.s(1), k.s(40), (width - k.s(2)).max(0), (height - k.s(41)).max(0));
        self.result.kit().set_bounds(k.s(16), k.s(RESULT_TOP), (width - k.s(32)).max(0), k.s(40));
        let inset = self.console_inset();
        let (iw, ih) = (inset.right - inset.left, inset.bottom - inset.top);
        win::set_bounds(self.console.get(), inset.left + k.s(8), inset.top + k.s(8), (iw - k.s(16) - k.s(32)).max(0), (ih - k.s(16)).max(0));
        self.copy.kit().set_bounds(inset.right - k.s(4) - k.s(28), inset.top + k.s(4), k.s(28), k.s(28));
        self.stop.size_to_content();
        let (sw, sh) = (self.stop.kit().width(), self.stop.kit().height());
        self.stop.kit().set_location(width - k.s(16) - sw, k.s(HEADING_Y) - sh / 2);
    }

    fn paint(&self, g: &mut Graphics) {
        let k = &self.kit;
        let dpi = k.dpi();
        surfaces::card(g, k.client(), Some(strings::CARD_SCAN), dpi, false, false);
        if !self.shows_run() {
            return;
        }
        let Some(chkdsk) = self.chkdsk() else {
            return;
        };
        let t = k.t();
        let s = k.sc();
        let subtitle = k.font(FontRole::Subtitle);
        let caption = k.font(FontRole::Caption);
        let text_width = k.width() - k.s(32) - if self.stop.kit().visible() { self.stop.kit().width() + k.s(12) } else { 0 };
        if chkdsk.is_running() && chkdsk.is_waiting_for_approval() {
            graphics::ring(g, 26.0 * s, HEADING_Y as f32 * s, 10.0 * s, dpi, win::now_ms(), None);
            draw::text_max(g, strings::WAITING_APPROVAL_HEADING, &subtitle, 44.0 * s, HEADING_Y as f32 * s, t.text, text_width - k.s(28));
        } else if chkdsk.is_running()
            && let Some(volume) = chkdsk.running_volume()
        {
            let mode = chkdsk.running_mode();
            draw::text_max(g, &strings::run_heading(&volume, !mode.is_read_only()), &subtitle, 16.0 * s, HEADING_Y as f32 * s, t.text, text_width);
            draw::text_max(g, &strings::run_subline(mode, chkdsk.run_started_utc(), chkdsk.running_trigger()), &caption, 16.0 * s, SUBLINE_Y as f32 * s, t.text2, text_width);
            self.paint_progress(g, &chkdsk);
        } else if let Some(result) = chkdsk.last_result() {
            draw::text_max(g, &strings::finished_heading(&result.volume, !result.mode.is_read_only()), &subtitle, 16.0 * s, HEADING_Y as f32 * s, t.text, text_width);
            draw::text_max(g, &strings::run_subline(result.mode, result.started_utc, result.trigger), &caption, 16.0 * s, SUBLINE_Y as f32 * s, t.text2, text_width);
        }
        let inset = self.console_inset();
        let rect = RectF::new(inset.left as f32, inset.top as f32, (inset.right - inset.left) as f32, (inset.bottom - inset.top) as f32);
        draw::fill_rounded(g, rect, 4.0 * s, t.bg);
        if t.is_high_contrast {
            draw::stroke_rounded(g, rect, 4.0 * s, t.stroke, s);
        }
        if self.lines.get() == 0 {
            draw::text_centered(g, strings::CONSOLE_EMPTY, &k.font(FontRole::Body), rect.x + rect.w / 2.0, rect.y + rect.h / 2.0, t.text2);
        }
    }

    fn message(&self, _hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT if lparam as HWND == self.console.get() => {
                let t = self.kit.t();
                let dc = wparam as HDC;
                unsafe {
                    SetTextColor(dc, t.text.colorref());
                    SetBkColor(dc, t.bg.colorref());
                }
                Some(self.brush.get() as LRESULT)
            }
            crate::shell::WM_APP_THEME => {
                self.apply_theme();
                None
            }
            WM_DPICHANGED_AFTERPARENT => {
                self.apply_font();
                None
            }
            _ => None,
        }
    }

    fn activates_on_keys(&self) -> bool {
        false
    }

    fn focus_ring_visible(&self) -> bool {
        false
    }

    fn on_destroy(&self) {
        win::stop_animation(self.key());
        let brush = self.brush.replace(std::ptr::null_mut());
        if !brush.is_null() {
            unsafe { DeleteObject(brush) };
        }
    }
}

// --- the proactive protection card -----------------------------------------------------------------------

const ROW_MINIMUM: i32 = 56;
const TASK_ROW: usize = 4;

struct RowLayout {
    label: &'static str,
    help: Vec<String>,
    top: i32,
    height: i32,
}

/// The proactive protection card. Every change applies and saves at once. A helper that does not
/// fit beside its control wraps, and its row grows.
struct ProactiveCard {
    kit: Kit,
    page: Weak<CheckDiskPage>,
    auto: Rc<Switch>,
    routine: Rc<DropDown>,
    clean: Rc<Switch>,
    perf: Rc<Switch>,
    task: Rc<Switch>,
    asks: Rc<InfoBar>,
    busy: Cell<bool>,
    animating: Cell<bool>,
}

impl ProactiveCard {
    fn new(page: Weak<CheckDiskPage>) -> Rc<ProactiveCard> {
        let routine = DropDown::new();
        routine.mark_changed.set(false);
        routine.set_items(vec![strings::ROUTINE_OFF.into(), strings::ROUTINE_WEEKLY.into(), strings::ROUTINE_MONTHLY.into()], 0);
        let card = Rc::new(ProactiveCard {
            kit: Kit::interactive(),
            page,
            auto: Switch::new(),
            routine,
            clean: Switch::new(),
            perf: Switch::new(),
            task: Switch::new(),
            asks: InfoBar::new(),
            busy: Cell::new(false),
            animating: Cell::new(false),
        });
        card.kit.set_tab_stop(false);
        card.kit.set_backdrop(control::bg);
        card.auto.kit().set_accessible_name(strings::PROACTIVE_AUTO_LABEL);
        card.routine.kit().set_accessible_name(strings::PROACTIVE_ROUTINE_LABEL);
        card.clean.kit().set_accessible_name(strings::PROACTIVE_CLEAN_LABEL);
        card.perf.kit().set_accessible_name(strings::PROACTIVE_PERF_LABEL);
        card.task.kit().set_accessible_name(strings::PROACTIVE_TASK_LABEL);
        card
    }

    fn build(self: &Rc<Self>, parent: HWND) {
        let hwnd = control::create(self, parent, 0, 0, 0, 0);
        self.asks.kit().set_backdrop(control::surface);
        control::create_hidden(&self.asks, hwnd);
        for switch in [&self.auto, &self.clean, &self.perf, &self.task] {
            switch.kit().set_backdrop(control::surface);
        }
        self.routine.kit().set_backdrop(control::surface);
        control::create(&self.auto, hwnd, 0, 0, 0, 0);
        control::create(&self.routine, hwnd, 0, 0, 0, 0);
        control::create(&self.clean, hwnd, 0, 0, 0, 0);
        control::create(&self.perf, hwnd, 0, 0, 0, 0);
        control::create(&self.task, hwnd, 0, 0, 0, 0);

        let save = |change: fn(&ProactiveCard, &mut dm_core::settings::AppSettings)| {
            let page = self.page.clone();
            move || {
                if let Some(page) = page.upgrade() {
                    let card = page.proactive.clone();
                    change(&card, &mut page.services().settings_mut());
                    page.services().save_settings();
                    card.refresh();
                }
            }
        };
        self.auto.on_checked_changed.set(save(|card, s| s.auto_scan_on_error = card.auto.checked()));
        self.routine.on_selection_changed.set(save(|card, s| {
            s.routine_scan = ROUTINE_SCAN_CHOICES[card.routine.selected_index().min(ROUTINE_SCAN_CHOICES.len() - 1)].to_string();
        }));
        self.clean.on_checked_changed.set(save(|card, s| s.notify_clean_scan = card.clean.checked()));
        self.perf.on_checked_changed.set(save(|card, s| s.scan_with_more_resources = card.perf.checked()));
        let page = self.page.clone();
        self.task.on_checked_changed.set(move || {
            if let Some(page) = page.upgrade() {
                let on = page.proactive.task.checked();
                page.proactive.toggle_task(on);
            }
        });
        let page = self.page.clone();
        self.asks.on_action.set(move || {
            if let Some(page) = page.upgrade() {
                let card = &page.proactive;
                if !card.task.checked() && card.task.kit().enabled() {
                    card.task.set_checked(true);
                    card.toggle_task(true);
                }
            }
        });
    }

    fn measure(&self, width: i32) -> i32 {
        let rows = self.rows(width);
        let last = rows.last().expect("five rows");
        last.top + last.height + self.kit.s(8)
    }

    fn refresh(&self) {
        let Some(page) = self.page.upgrade() else {
            return;
        };
        let services = page.services();
        let (auto, routine, clean, perf) = {
            let s = services.settings();
            (s.auto_scan_on_error, s.routine_scan.clone(), s.notify_clean_scan, s.scan_with_more_resources)
        };
        self.auto.set_checked(auto);
        self.routine.set_selected_index(ROUTINE_SCAN_CHOICES.iter().position(|c| *c == routine).unwrap_or(0));
        self.clean.set_checked(clean);
        self.perf.set_checked(perf);
        let elevated = elevation::is_elevated();
        let installed = paths::is_installed_build();
        let busy = self.busy.get();
        if !busy {
            self.task.set_checked(page.registered.get());
        }
        self.task.kit().set_enabled(installed && !elevated && !busy);
        *self.task.disabled_reason.borrow_mut() = if busy {
            None
        } else if elevated {
            Some(strings::PROACTIVE_TASK_ELEVATED.into())
        } else {
            Some(strings::PROACTIVE_TASK_PORTABLE.into())
        };
        let automatic = auto || routine != ROUTINE_SCAN_CHOICES[0];
        let asks = automatic && !elevated && !page.registered.get();
        self.asks.configure(Level::Low, strings::PROACTIVE_ASKS, (installed && !busy).then_some(strings::PROACTIVE_TASK_LABEL), false);
        if asks != self.asks.kit().visible() {
            self.asks.kit().set_visible(asks);
            page.base.request_layout();
        }
        self.set_animating(busy);
        self.on_layout();
        super::invalidate_all(self.kit.hwnd());
    }

    /// Registers or removes the scan task on another thread (one UAC prompt); the switch is busy
    /// meanwhile and then takes its value from the task itself.
    fn toggle_task(&self, on: bool) {
        if self.busy.get() {
            return;
        }
        let Some(page) = self.page.upgrade() else {
            return;
        };
        if page.services().demo_mode {
            self.task.set_checked(page.registered.get());
            return;
        }
        self.busy.set(true);
        self.refresh();
        std::thread::spawn(move || {
            let ok = if on { task::request_register() } else { task::request_unregister() };
            let registered = task::is_registered(true);
            win::post(move || {
                with_page(|page| {
                    page.proactive.busy.set(false);
                    page.set_registered(registered);
                    if !ok && registered != on {
                        page.base.nav.show_toast(InAppToast::new(Some(Level::Medium), strings::NOTHING_CHANGED, Some(strings::APPROVAL_DECLINED)));
                    }
                });
            });
        });
    }

    fn key(&self) -> usize {
        self as *const ProactiveCard as usize
    }

    fn set_animating(&self, on: bool) {
        if on == self.animating.get() {
            return;
        }
        self.animating.set(on);
        if on {
            let page = self.page.clone();
            win::animate(self.key(), move |_| {
                if let Some(page) = page.upgrade() {
                    page.proactive.kit.invalidate();
                }
            });
        } else {
            win::stop_animation(self.key());
        }
    }

    fn drop_width(&self) -> i32 {
        let body = self.kit.font(FontRole::Body);
        self.routine.items().iter().map(|item| draw::text_width(item, &body)).max().unwrap_or(0) + self.kit.s(12 + 8 + 26)
    }

    fn control_width(&self, row: usize) -> i32 {
        if row == 1 { self.drop_width() } else { self.kit.s(40) }
    }

    /// Width left for a row's label and helper: the busy ring takes room beside the task switch.
    fn text_width(&self, width: i32, row: usize) -> i32 {
        width - self.kit.s(32) - self.control_width(row) - self.kit.s(12) - if row == TASK_ROW && self.busy.get() { self.kit.s(24) } else { 0 }
    }

    fn intro_lines(&self, width: i32) -> Vec<String> {
        draw::wrap(strings::PROACTIVE_INTRO, &self.kit.font(FontRole::Body), self.kit.s(40).max(width - self.kit.s(32)))
    }

    fn asks_top(&self, width: i32) -> i32 {
        self.kit.s(40) + self.intro_lines(width).len() as i32 * self.kit.s(20) + self.kit.s(12)
    }

    fn rows(&self, width: i32) -> Vec<RowLayout> {
        let k = &self.kit;
        let page = self.page.upgrade();
        let task_help = if elevation::is_elevated() {
            strings::PROACTIVE_TASK_ELEVATED
        } else if paths::is_installed_build() {
            strings::PROACTIVE_TASK_INSTALLED
        } else {
            strings::PROACTIVE_TASK_PORTABLE
        };
        let next = page.as_ref().and_then(|page| {
            let routine = page.services().settings().routine_scan.clone();
            (routine != ROUTINE_SCAN_CHOICES[0]).then(|| strings::proactive_next(page.services().proactive.next_routine_utc()))
        });
        let source: [(&'static str, &'static str, Option<String>); 5] = [
            (strings::PROACTIVE_AUTO_LABEL, strings::PROACTIVE_AUTO_HELP, None),
            (strings::PROACTIVE_ROUTINE_LABEL, strings::PROACTIVE_ROUTINE_HELP, next),
            (strings::PROACTIVE_CLEAN_LABEL, strings::PROACTIVE_CLEAN_HELP, None),
            (strings::PROACTIVE_PERF_LABEL, strings::PROACTIVE_PERF_HELP, None),
            (strings::PROACTIVE_TASK_LABEL, task_help, None),
        ];
        let caption = k.font(FontRole::Caption);
        let mut top = self.asks_top(width) + if self.asks.kit().visible() { k.s(40) + k.s(12) } else { 0 };
        let mut rows = Vec::with_capacity(source.len());
        for (i, (label, help, extra)) in source.into_iter().enumerate() {
            let mut lines = draw::wrap(help, &caption, k.s(40).max(self.text_width(width, i)));
            if let Some(extra) = extra {
                lines.push(extra);
            }
            let height = k.s(ROW_MINIMUM).max(k.s(20) + lines.len() as i32 * k.s(16) + k.s(16));
            rows.push(RowLayout { label, help: lines, top, height });
            top += height;
        }
        rows
    }
}

impl KitControl for ProactiveCard {
    fn kit(&self) -> &Kit {
        &self.kit
    }

    fn on_layout(&self) {
        let k = &self.kit;
        let width = k.width();
        if width <= 0 {
            return;
        }
        self.asks.kit().set_bounds(k.s(16), self.asks_top(width), (width - k.s(32)).max(0), k.s(40));
        let rows = self.rows(width);
        let controls: [&Kit; 5] = [self.auto.kit(), self.routine.kit(), self.clean.kit(), self.perf.kit(), self.task.kit()];
        for (i, control) in controls.iter().enumerate() {
            let w = self.control_width(i);
            let h = if i == 1 { k.s(32) } else { k.s(20) };
            control.set_bounds(width - k.s(16) - w, rows[i].top + (rows[i].height - h) / 2, w, h);
        }
    }

    fn paint(&self, g: &mut Graphics) {
        let k = &self.kit;
        let dpi = k.dpi();
        surfaces::card(g, k.client(), Some(strings::CARD_PROACTIVE), dpi, false, false);
        let t = k.t();
        let s = k.sc();
        let body = k.font(FontRole::Body);
        let caption = k.font(FontRole::Caption);
        let width = k.width();
        for (i, line) in self.intro_lines(width).iter().enumerate() {
            draw::text(g, line, &body, 16.0 * s, (50.0 + 20.0 * i as f32) * s, t.text2);
        }
        let rows = self.rows(width);
        let count = rows.len();
        for (i, row) in rows.iter().enumerate() {
            let text_width = self.text_width(width, i);
            let top = row.top as f32 + (row.height - (k.s(20) + row.help.len() as i32 * k.s(16))) as f32 / 2.0;
            draw::text_max(g, row.label, &body, 16.0 * s, top + 10.0 * s, t.text, text_width);
            for (j, help) in row.help.iter().enumerate() {
                draw::text_max(g, help, &caption, 16.0 * s, top + (28.0 + 16.0 * j as f32) * s, t.text3, text_width);
            }
            if i == TASK_ROW && self.busy.get() {
                graphics::ring(g, width as f32 - (16.0 + 40.0 + 16.0) * s, row.top as f32 + row.height as f32 / 2.0, 8.0 * s, dpi, win::now_ms(), None);
            }
            if i + 1 < count {
                lists::divider(g, 16.0 * s, width as f32 - 16.0 * s, (row.top + row.height) as f32, dpi);
            }
        }
    }

    fn activates_on_keys(&self) -> bool {
        false
    }

    fn focus_ring_visible(&self) -> bool {
        false
    }

    fn on_destroy(&self) {
        win::stop_animation(self.key());
    }
}

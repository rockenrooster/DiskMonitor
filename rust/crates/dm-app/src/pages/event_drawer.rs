//! The event drawer: what happened, what it means, why it matters, what to do, the Windows text,
//! the history of a combined row, technical details, and the rule actions. It opens at once;
//! nothing in it needs I/O (C# EventDrawer.cs).

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use dm_core::drives::DriveSnapshot;
use dm_core::events::store::EventRef;
use dm_core::events::{DiskEvent, ErrorKind};
use dm_core::{format, priority, strings};
use windows_sys::Win32::Foundation::{HWND, POINT};
use windows_sys::Win32::UI::WindowsAndMessaging::IDC_HAND;

use super::events::EventGroup;
use super::{Drawer, DrawerBase};
use crate::kit::buttons::{Button, ButtonVariant, Handler};
use crate::kit::control::{self, Kit, KitControl};
use crate::kit::{badges, graphics, lists};
use crate::ui::draw;
use crate::ui::gdip::{Graphics, RectF};
use crate::ui::icons::IconName;
use crate::ui::theme::{FontRole, Level};
use crate::ui::win;

type GroupHandler = RefCell<Option<Rc<dyn Fn(&Rc<EventGroup>)>>>;
type PointHandler = RefCell<Option<Rc<dyn Fn(&Rc<EventGroup>, POINT)>>>;

/// The recommended action's label: Scan V… for a scannable volume, Open drive for a connected
/// disk, or none.
pub fn primary_label(item: &DiskEvent, drives: &DriveSnapshot) -> Option<String> {
    if let Some(volume) = item.volume.as_deref()
        && drives.find_volume(Some(volume)).is_some_and(|v| v.supports_chkdsk())
        && (item.suggest_scan || item.kind == ErrorKind::Logical)
    {
        return Some(strings::action_scan_volume(volume));
    }
    item.disk_number.filter(|&disk| drives.find_disk(disk).is_some()).map(|_| strings::REC_OPEN_DRIVE.to_string())
}

/// Opens Event Viewer on an event's log (it must be started through the shell).
pub fn open_event_viewer(item: &DiskEvent) {
    let arguments = format!("/c:\"{}\" /f:\"*[System[EventRecordID={}]]\"", item.log, item.record_id);
    if let Err(error) = priority::normal(|| dm_core::win::shell::shell_execute("eventvwr.exe", Some(&arguments), None)) {
        dm_core::errlog::write("Event Viewer", &error.to_string());
    }
}

/// The texts of the open event, broken into lines. A long message takes a while to break, so it is done
/// once and not at every step of scrolling.
struct Wrapped {
    event: EventRef,
    width: i32,
    dpi: u32,
    title: Vec<String>,
    blocks: Vec<Block>,
}

struct Block {
    label: &'static str,
    lines: Vec<String>,
    mono: bool,
}

impl Block {
    fn is_message(&self) -> bool {
        self.label == strings::EVENT_MESSAGE
    }
}

pub struct EventDrawer {
    base: DrawerBase,
    close: Rc<Button>,
    primary: Rc<Button>,
    viewer: Rc<Button>,
    more: Rc<Button>,
    copy: Rc<Button>,
    ignore: Rc<Button>,
    tier: Rc<Button>,
    history: Rc<Expander>,
    technical: Rc<Expander>,
    group: RefCell<Option<Rc<EventGroup>>>,
    drives: RefCell<std::sync::Arc<DriveSnapshot>>,
    scroll: Cell<i32>,
    wheel: win::Remainder,
    content_height: Cell<i32>,
    device_link: Cell<RectF>,
    device_hover: Cell<bool>,
    wrapped: RefCell<Option<Rc<Wrapped>>>,
    /// Where each block of the texts starts, from the top of the content.
    block_tops: RefCell<Vec<f32>>,
    pub on_close: Handler,
    pub on_primary: GroupHandler,
    pub on_more: PointHandler,
    pub on_copy: GroupHandler,
    pub on_ignore: GroupHandler,
    pub on_tier_menu: PointHandler,
    pub on_drive: RefCell<Option<Rc<dyn Fn(i32)>>>,
    me: Weak<EventDrawer>,
}

impl Drawer for EventDrawer {
    fn drawer(&self) -> &DrawerBase {
        &self.base
    }
}

fn button(text: &str, variant: ButtonVariant, icon: Option<IconName>, compact: bool) -> Rc<Button> {
    let button = Button::new(text, variant);
    button.set_icon(icon);
    button.set_compact(compact);
    button
}

impl EventDrawer {
    /// Creates the drawer, hidden, as a child of `parent` (the shell root).
    pub fn create(parent: HWND) -> Rc<EventDrawer> {
        let close = button("", ButtonVariant::Subtle, Some(IconName::Close), true);
        close.kit().set_tooltip(Some(strings::DRAWER_CLOSE));
        close.set_accessible_name(strings::DRAWER_CLOSE);
        let more = button("", ButtonVariant::Subtle, Some(IconName::More), false);
        more.kit().set_tooltip(Some(strings::MORE_ACTIONS));
        more.set_accessible_name(strings::MORE_ACTIONS);
        let tier = button(strings::CHANGE_TIER, ButtonVariant::Subtle, None, false);
        tier.set_chevron(true);
        let drawer = Rc::new_cyclic(|me| EventDrawer {
            base: DrawerBase::new(),
            close,
            primary: button("", ButtonVariant::Primary, None, false),
            viewer: button(strings::OPEN_IN_EVENT_VIEWER, ButtonVariant::Secondary, Some(IconName::Open), false),
            more,
            copy: button(strings::COPY_DETAILS, ButtonVariant::Secondary, Some(IconName::Copy), true),
            ignore: button(strings::IGNORE, ButtonVariant::Subtle, Some(IconName::Ignore), false),
            tier,
            history: Expander::new(""),
            technical: Expander::new(strings::TECHNICAL_DETAILS),
            group: RefCell::new(None),
            drives: RefCell::new(std::sync::Arc::new(DriveSnapshot::default())),
            scroll: Cell::new(0),
            wheel: win::Remainder::default(),
            content_height: Cell::new(0),
            device_link: Cell::new(RectF::default()),
            device_hover: Cell::new(false),
            wrapped: RefCell::new(None),
            block_tops: RefCell::new(Vec::new()),
            on_close: Handler::default(),
            on_primary: RefCell::new(None),
            on_more: RefCell::new(None),
            on_copy: RefCell::new(None),
            on_ignore: RefCell::new(None),
            on_tier_menu: RefCell::new(None),
            on_drive: RefCell::new(None),
            me: me.clone(),
        });
        let hwnd = control::create_hidden(&drawer, parent);
        for kit in [drawer.close.kit(), drawer.primary.kit(), drawer.viewer.kit(), drawer.more.kit(), drawer.copy.kit(), drawer.ignore.kit(), drawer.tier.kit(), drawer.history.kit(), drawer.technical.kit()] {
            kit.set_backdrop(control::surface);
        }
        for b in [&drawer.close, &drawer.primary, &drawer.viewer, &drawer.more, &drawer.copy, &drawer.ignore, &drawer.tier] {
            control::create(b, hwnd, 0, 0, 0, 0);
        }
        control::create(&drawer.history, hwnd, 0, 0, 0, 0);
        control::create(&drawer.technical, hwnd, 0, 0, 0, 0);

        let me = drawer.me.clone();
        drawer.close.on_click.set(move || {
            if let Some(d) = me.upgrade() {
                d.on_close.fire();
            }
        });
        let fire_group = |slot: fn(&EventDrawer) -> &GroupHandler| {
            let me = drawer.me.clone();
            move || {
                if let Some(d) = me.upgrade() {
                    let group = d.group.borrow().clone();
                    let handler = slot(&d).borrow().clone();
                    if let (Some(group), Some(handler)) = (group, handler) {
                        handler(&group);
                    }
                }
            }
        };
        drawer.primary.on_click.set(fire_group(|d| &d.on_primary));
        drawer.copy.on_click.set(fire_group(|d| &d.on_copy));
        drawer.ignore.on_click.set(fire_group(|d| &d.on_ignore));
        let me = drawer.me.clone();
        drawer.viewer.on_click.set(move || {
            if let Some(d) = me.upgrade()
                && let Some(group) = d.group.borrow().clone()
            {
                open_event_viewer(group.latest());
            }
        });
        let fire_point = |slot: fn(&EventDrawer) -> &PointHandler, anchor: fn(&EventDrawer) -> &Rc<Button>| {
            let me = drawer.me.clone();
            move || {
                if let Some(d) = me.upgrade() {
                    let group = d.group.borrow().clone();
                    let handler = slot(&d).borrow().clone();
                    if let (Some(group), Some(handler)) = (group, handler) {
                        let b = anchor(&d);
                        let (x, y) = win::client_to_screen(b.kit().hwnd(), 0, b.kit().height());
                        handler(&group, POINT { x, y });
                    }
                }
            }
        };
        drawer.more.on_click.set(fire_point(|d| &d.on_more, |d| &d.more));
        drawer.tier.on_click.set(fire_point(|d| &d.on_tier_menu, |d| &d.tier));
        for expander in [&drawer.history, &drawer.technical] {
            let me = drawer.me.clone();
            let target = Rc::downgrade(expander);
            expander.on_click.set(move || {
                if let (Some(d), Some(expander)) = (me.upgrade(), target.upgrade()) {
                    expander.expanded.set(!expander.expanded.get());
                    expander.kit.invalidate();
                    d.on_layout();
                    d.base.kit.invalidate();
                }
            });
        }
        drawer
    }

    pub fn kit(&self) -> &Kit {
        &self.base.kit
    }

    pub fn visible(&self) -> bool {
        self.base.kit.visible()
    }

    pub fn group(&self) -> Option<Rc<EventGroup>> {
        self.group.borrow().clone()
    }

    pub fn show(&self, group: Rc<EventGroup>, drives: std::sync::Arc<DriveSnapshot>) {
        let same = self.group.borrow().as_ref().is_some_and(|g| g.group_id() == group.group_id());
        let item = group.latest().clone();
        let count = group.count();
        let first = group.first_utc();
        *self.group.borrow_mut() = Some(group);
        if !same {
            self.scroll.set(0);
            self.history.expanded.set(false);
            self.technical.expanded.set(false);
        }
        let primary = primary_label(&item, &drives);
        *self.drives.borrow_mut() = drives;
        self.primary.kit().set_visible(primary.is_some());
        self.primary.set_text(primary.as_deref().unwrap_or(""));
        self.viewer.kit().set_visible(!item.synthetic && (item.log == "System" || item.log == "Application"));
        self.history.kit.set_visible(count > 1);
        self.history.set_text(&strings::history_row(count as i64, first));
        self.on_layout();
        super::invalidate_all(self.base.kit.hwnd());
    }

    fn scroll_to(&self, value: i32) {
        let next = value.clamp(0, (self.content_height.get() - self.base.kit.height()).max(0));
        if next != self.scroll.get() {
            self.scroll.set(next);
            self.on_layout();
            super::invalidate_all(self.base.kit.hwnd());
        }
    }

    fn mono(item: &DiskEvent) -> bool {
        matches!(item.provider.as_str(), "Chkdsk" | "Microsoft-Windows-Chkdsk" | "Wininit" | "Microsoft-Windows-Wininit")
    }

    /// The texts of `event` for a content `width`.
    fn wrapped(&self, event: &EventRef, width: i32) -> Rc<Wrapped> {
        let k = &self.base.kit;
        let dpi = k.dpi();
        if let Some(known) = self.wrapped.borrow().as_ref().filter(|w| std::sync::Arc::ptr_eq(&w.event, event) && w.width == width && w.dpi == dpi) {
            return known.clone();
        }
        let body = k.font(FontRole::Body);
        let mut blocks: Vec<Block> = [(strings::WHAT_THIS_MEANS, &event.explanation), (strings::WHY_IT_MATTERS_LABEL, &event.why_it_matters), (strings::WHAT_YOU_CAN_DO, &event.advice)]
            .into_iter()
            .filter(|(_, text)| !text.is_empty())
            .map(|(label, text)| Block { label, lines: draw::wrap(text, &body, width), mono: false })
            .collect();
        let mono = Self::mono(event);
        let message_font = k.font(if mono { FontRole::Mono } else { FontRole::Body });
        blocks.push(Block { label: strings::EVENT_MESSAGE, lines: draw::wrap(&event.message, &message_font, width - k.s(16)), mono });
        let title = draw::wrap(&event.title, &k.font(FontRole::Subtitle), width - k.s(36));
        let wrapped = Rc::new(Wrapped { event: event.clone(), width, dpi, title, blocks });
        *self.wrapped.borrow_mut() = Some(wrapped.clone());
        wrapped
    }
}

impl KitControl for EventDrawer {
    fn kit(&self) -> &Kit {
        &self.base.kit
    }

    fn on_layout(&self) {
        let k = &self.base.kit;
        let width_all = k.width();
        let Some(group) = self.group.borrow().clone() else {
            return;
        };
        if width_all <= 0 {
            return;
        }
        let pad = k.s(20);
        let width = width_all - 2 * pad;
        let scroll = self.scroll.get();
        let mut y = pad - scroll;
        self.close.kit().set_bounds(width_all - pad - k.s(28), y - k.s(4), k.s(28), k.s(28));
        let wrapped = self.wrapped(&group.events[0], width);
        y += wrapped.title.len().min(2) as i32 * k.s(24) + k.s(4);
        y += k.s(18) + k.s(18) + k.s(16);

        let mut x = pad;
        if self.primary.kit().visible() {
            self.primary.size_to_content();
            self.primary.kit().set_location(x, y);
            x += self.primary.kit().width() + k.s(8);
        }
        if self.viewer.kit().visible() {
            self.viewer.size_to_content();
            self.viewer.kit().set_location(x, y);
            x += self.viewer.kit().width() + k.s(8);
        }
        self.more.kit().set_bounds(x, y, k.s(32), k.s(32));
        y += k.s(32) + k.s(20);
        y += k.s(20) + k.s(20);

        let mut tops = Vec::with_capacity(wrapped.blocks.len());
        for block in &wrapped.blocks {
            tops.push((y + scroll) as f32);
            let inset = if block.is_message() { k.s(16) } else { 0 };
            y += k.s(16) + k.s(4) + inset + block.lines.len() as i32 * k.s(if block.mono { 16 } else { 20 }) + k.s(16);
        }
        *self.block_tops.borrow_mut() = tops;

        if self.history.kit.visible() {
            self.history.kit.set_bounds(pad, y, width, k.s(36));
            y += k.s(36);
            if self.history.expanded.get() {
                y += group.events.len().min(50) as i32 * k.s(28) + k.s(8);
            }
        }
        self.technical.kit.set_bounds(pad, y, width, k.s(36));
        y += k.s(36);
        self.copy.kit().set_visible(self.technical.expanded.get());
        if self.technical.expanded.get() {
            y += 6 * k.s(24) + k.s(8);
            self.copy.size_to_content();
            self.copy.kit().set_location(pad, y);
            y += self.copy.kit().height() + k.s(12);
        }
        y += k.s(16);
        self.ignore.size_to_content();
        self.ignore.kit().set_location(pad, y);
        self.tier.size_to_content();
        self.tier.kit().set_location(pad + self.ignore.kit().width() + k.s(8), y);
        y += k.s(32) + pad;
        self.content_height.set(y + scroll);
    }

    fn paint(&self, g: &mut Graphics) {
        self.base.paint_frame(g);
        let Some(group) = self.group.borrow().clone() else {
            return;
        };
        let k = &self.base.kit;
        let t = k.t();
        let dpi = k.dpi();
        let item = group.latest();
        let s = k.sc();
        let pad = k.s(20);
        let (width_all, height_all) = (k.width(), k.height());
        let width = width_all - 2 * pad;
        let scroll = self.scroll.get();
        let padf = pad as f32;
        let mut y = (pad - scroll) as f32;
        let subtitle = k.font(FontRole::Subtitle);
        let wrapped = self.wrapped(&group.events[0], width);
        for (i, line) in wrapped.title.iter().take(2).enumerate() {
            draw::text_max(g, line, &subtitle, padf, y + 12.0 * s + i as f32 * 24.0 * s, t.text, width - k.s(36));
        }
        y += wrapped.title.len().min(2) as f32 * 24.0 * s + 4.0 * s;
        let caption = k.font(FontRole::Caption);
        let device = if item.device_text.is_empty() { strings::kind_name(item.kind).to_string() } else { item.device_text.clone() };
        let link = item.disk_number.is_some_and(|disk| self.drives.borrow().find_disk(disk).is_some());
        let hover = self.device_hover.get();
        let device_color = if link {
            if hover { t.accent_hover } else { t.accent }
        } else {
            t.text2
        };
        draw::text_max(g, &device, &caption, padf, y + 9.0 * s, device_color, width);
        let device_width = width.min(draw::text_width(&device, &caption));
        self.device_link.set(if link { RectF::new(padf, y, device_width as f32, 18.0 * s) } else { RectF::default() });
        if link && hover {
            let underline = (y + 16.0 * s).floor() + 0.5;
            draw::line(g, device_color, s, padf, underline, padf + device_width as f32, underline);
        }
        y += 18.0 * s;
        draw::text_max(g, &format::exact_time(item.time_utc), &caption, padf, y + 9.0 * s, t.text2, width);
        y += 18.0 * s + 16.0 * s + 32.0 * s + 20.0 * s;

        let mut x = padf;
        x += badges::tier(g, x, y, item.tier, dpi) as f32 + 8.0 * s;
        badges::pill(g, x, y, strings::kind_name(item.kind), Level::Neutral, dpi, false);

        let body = k.font(FontRole::Body);
        for (block, top) in wrapped.blocks.iter().zip(self.block_tops.borrow().iter()) {
            let by = top - scroll as f32;
            draw::text(g, block.label, &caption, padf, by + 8.0 * s, t.text2);
            if block.is_message() {
                let font = k.font(if block.mono { FontRole::Mono } else { FontRole::Body });
                let line_height = k.s(if block.mono { 16 } else { 20 });
                let inset = RectF::new(padf, by + 20.0 * s, width as f32, (block.lines.len() as i32 * line_height) as f32 + 16.0 * s);
                draw::fill_rounded(g, inset, 4.0 * s, t.bg);
                for (i, line) in block.lines.iter().enumerate() {
                    draw::text_max(g, line, &font, padf + 8.0 * s, inset.y + 8.0 * s + (i as i32 * line_height) as f32 + line_height as f32 / 2.0, t.text, width - k.s(16));
                }
            } else {
                for (i, line) in block.lines.iter().enumerate() {
                    draw::text_max(g, line, &body, padf, by + 20.0 * s + i as f32 * 20.0 * s + 10.0 * s, t.text, width);
                }
            }
        }

        if self.history.kit.visible() && self.history.expanded.get() {
            let top = self.history.kit.bounds().bottom as f32;
            let latest: Vec<_> = group.events.iter().take(50).collect();
            let count = latest.len();
            for (i, event) in latest.iter().enumerate() {
                let cy = top + 14.0 * s + i as f32 * 28.0 * s;
                let text = if event.device_text.is_empty() { strings::kind_name(event.kind).to_string() } else { event.device_text.clone() };
                graphics::timeline_entry(g, padf + 8.0 * s, cy, padf + 24.0 * s, (width_all - pad) as f32, &text, &format::recent_date(event.time_utc, false, None), i == 0, i + 1 == count, 28.0 * s, dpi, None);
            }
        }

        if self.technical.expanded.get() {
            let top = self.technical.kit.bounds().bottom as f32 + 4.0 * s;
            let synthetic = item.synthetic;
            let rows: [(&str, String); 6] = [
                (strings::TECH_SOURCE, item.provider.clone()),
                (strings::TECH_EVENT_ID, if synthetic { strings::DASH.into() } else { item.event_id.to_string() }),
                (strings::TECH_LOG, item.log.clone()),
                (strings::TECH_LEVEL, if synthetic { strings::DASH.into() } else { strings::level_name(item.level).into() }),
                (strings::TECH_RECORD_ID, if synthetic { strings::DASH.into() } else { item.record_id.to_string() }),
                (strings::TECH_RULE, item.rule_id.clone()),
            ];
            for (i, (label, value)) in rows.iter().enumerate() {
                let cy = top + 12.0 * s + i as f32 * 24.0 * s;
                draw::text(g, label, &caption, padf, cy, t.text3);
                draw::text_max(g, value, &body, padf + 96.0 * s, cy, t.text, width - k.s(96));
            }
        }

        lists::scrollbar(g, RectF::new(0.0, 0.0, width_all as f32, height_all as f32), height_all as f32, self.content_height.get() as f32, scroll as f32, false, dpi);
    }

    fn on_reveal(&self, inner: HWND) {
        let k = &self.base.kit;
        let b = win::bounds_within(inner, k.hwnd());
        self.scroll_to(control::reveal_target(self.scroll.get(), k.height(), b.top, b.bottom, k.s(16)));
    }

    fn on_scroll_key(&self, vk: u32) -> bool {
        let k = &self.base.kit;
        let target = control::scroll_target(vk, self.scroll.get(), k.height(), self.content_height.get(), k.s(40));
        if let Some(target) = target {
            self.scroll_to(target);
        }
        target.is_some()
    }

    fn on_mouse_wheel(&self, delta: i32) -> bool {
        let k = &self.base.kit;
        self.scroll_to(self.scroll.get() + self.wheel.take_whole(-win::wheel_distance(delta, k.s(40), k.height())));
        true
    }

    fn on_mouse_move(&self, x: i32, y: i32) {
        if self.base.mouse_move() {
            return;
        }
        let hover = self.device_link.get().contains(x as f32, y as f32);
        if hover != self.device_hover.get() {
            self.device_hover.set(hover);
            self.base.kit.invalidate();
        }
    }

    fn on_mouse_down(&self, x: i32, _y: i32) {
        self.base.mouse_down(x);
    }

    fn on_mouse_up(&self, x: i32, y: i32) {
        self.base.mouse_up();
        if self.device_link.get().contains(x as f32, y as f32)
            && let Some(disk) = self.group.borrow().as_ref().and_then(|g| g.latest().disk_number)
        {
            let handler = self.on_drive.borrow().clone();
            if let Some(handler) = handler {
                handler(disk);
            }
        }
    }

    fn cursor(&self, x: i32, y: i32) -> Option<windows_sys::core::PCWSTR> {
        if let Some(cursor) = self.base.cursor(x) {
            return Some(cursor);
        }
        if self.device_hover.get() && self.device_link.get().contains(x as f32, y as f32) { Some(IDC_HAND) } else { None }
    }

    fn on_child_layout(&self) {
        self.on_layout();
        self.base.kit.invalidate();
    }
}

/// A collapsible row: chevron, label; Enter or a click toggles it.
pub struct Expander {
    kit: Kit,
    text: RefCell<String>,
    pub expanded: Cell<bool>,
    pub on_click: Handler,
}

impl Expander {
    fn new(text: &str) -> Rc<Expander> {
        Rc::new(Expander { kit: Kit::interactive(), text: RefCell::new(text.to_string()), expanded: Cell::new(false), on_click: Handler::default() })
    }

    fn set_text(&self, text: &str) {
        *self.text.borrow_mut() = text.to_string();
        self.kit.invalidate();
    }
}

impl KitControl for Expander {
    fn accessible_role(&self) -> Option<u32> {
        Some(crate::ui::access::role::OUTLINE_BUTTON)
    }

    fn accessible_name(&self) -> String {
        self.text.borrow().clone()
    }

    fn kit(&self) -> &Kit {
        &self.kit
    }

    fn paint(&self, g: &mut Graphics) {
        let k = &self.kit;
        let t = k.t();
        let r = k.client();
        if k.show_hover() {
            draw::fill_rounded(g, r, k.sf(4.0), t.hover);
        }
        let line = k.sf(0.5);
        draw::line(g, t.stroke, k.sc(), 0.0, line, k.width() as f32, line);
        let icon = if self.expanded.get() { IconName::ChevronDown } else { IconName::ChevronRight };
        draw::icon(g, icon, 0.0, (k.height() - k.s(16)) as f32 / 2.0, 16, k.dpi(), t.text2);
        draw::text_max(g, &self.text.borrow(), &k.font(FontRole::BodyStrong), k.s(24) as f32, k.height() as f32 / 2.0, t.text, k.width() - k.s(24));
    }

    fn on_click(&self) {
        self.on_click.fire();
    }
}

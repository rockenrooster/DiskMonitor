//! Settings, Rules: change how serious each kind of event is, or turn it off. Changes go through
//! `AppServices::set_rule_override` and apply at once to the whole history (C# SettingsRules.cs).

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::{Rc, Weak};

use dm_core::events::{ErrorKind, Tier, rules};
use dm_core::strings;
use windows_sys::Win32::Foundation::HWND;

use super::{SectionBase, SectionView, SettingsPage};
use crate::kit::badges::Chip;
use crate::kit::buttons::{Button, ButtonVariant};
use crate::kit::control::{self, Kit, KitControl};
use crate::kit::dialog::{DialogButton, KitDialog};
use crate::kit::inputs::{self, DropDown, TextBox};
use crate::kit::surfaces;
use crate::kit::toggles::Switch;
use crate::pages::reason;
use crate::ui::draw;
use crate::ui::gdip::{Graphics, RectF};
use crate::ui::theme::{FontRole, Level};

const ROW_HEIGHT: i32 = 64;
const INFO_HEIGHT: i32 = 40 + 12;

/// One rule: the catalog's, or an override for an id the catalog no longer has.
struct RuleRow {
    id: String,
    title: String,
    kind: ErrorKind,
    source: String,
    default_on: bool,
    default_tier: Tier,
    switch: Rc<Switch>,
    tier_drop: Rc<DropDown>,
    reset: Rc<Button>,
    on: Cell<bool>,
    current: Cell<Tier>,
}

impl RuleRow {
    fn changed(&self) -> bool {
        self.on.get() != self.default_on || (self.on.get() && self.current.get() != self.default_tier)
    }

    fn value_for(&self, on: bool, tier: Tier) -> Option<&'static str> {
        override_for(self.default_on, self.default_tier, on, tier)
    }
}

/// The settings value for a rule's switch and tier: `None` when both equal the rule's default.
pub fn override_for(default_on: bool, default_tier: Tier, on: bool, tier: Tier) -> Option<&'static str> {
    if !on {
        return if default_on { Some(rules::IGNORE_VALUE) } else { None };
    }
    if default_on && tier == default_tier { None } else { Some(tier.name()) }
}

/// The switch and tier a rule shows for its override (an unknown value shows the default).
pub fn state_for(default_on: bool, default_tier: Tier, value: Option<&str>) -> (bool, Tier) {
    if let Some(value) = value {
        if value.eq_ignore_ascii_case(rules::IGNORE_VALUE) {
            return (false, default_tier);
        }
        if let Some(chosen) = Tier::from_name(value) {
            return (true, chosen);
        }
    }
    (default_on, default_tier)
}

pub struct RulesSection {
    base: SectionBase,
    filter: Rc<TextBox>,
    all: Rc<Chip>,
    kind_chips: Vec<Rc<Chip>>,
    reset_all: Rc<Button>,
    card: Rc<RulesCard>,
    rows: RefCell<Vec<Rc<RuleRow>>>,
    kind: Cell<Option<ErrorKind>>,
    info_rule: RefCell<Option<String>>,
    info_text: RefCell<String>,
    pending_back: RefCell<Option<String>>,
    me: Weak<RulesSection>,
}

impl RulesSection {
    pub fn create(page: &Rc<SettingsPage>) -> Rc<RulesSection> {
        let filter = TextBox::new(true);
        filter.set_placeholder(strings::FILTER_RULES);
        filter.kit().set_accessible_name(strings::FILTER_RULES);
        let chip = |text: &str| {
            let chip = Chip::new(text);
            chip.auto_toggle.set(false);
            chip
        };
        let all = chip(strings::CHIP_ALL);
        all.set_on(true);
        let reset_all = Button::new(strings::RESET_ALL, ButtonVariant::Subtle);
        reset_all.set_compact(true);
        *reset_all.disabled_reason.borrow_mut() = Some(strings::NOTHING_CHANGED_YET.into());
        let section = Rc::new_cyclic(|me: &Weak<RulesSection>| RulesSection {
            base: SectionBase::new(page, "rules", Some(strings::INTRO_RULES)),
            filter,
            all,
            kind_chips: ErrorKind::ALL.iter().map(|&k| chip(strings::kind_name(k))).collect(),
            reset_all,
            card: RulesCard::new(me.clone()),
            rows: RefCell::new(Vec::new()),
            kind: Cell::new(None),
            info_rule: RefCell::new(None),
            info_text: RefCell::new(String::new()),
            pending_back: RefCell::new(None),
            me: me.clone(),
        });
        let hwnd = control::create_hidden(&section, page.base.kit.hwnd());
        section.filter.kit().set_backdrop(control::bg);
        inputs::create_text_box(&section.filter, hwnd, 0, 0, 0, 0);
        for chip in [&section.all].into_iter().chain(section.kind_chips.iter()) {
            chip.kit().set_backdrop(control::bg);
            control::create(chip, hwnd, 0, 0, 0, 0);
        }
        section.reset_all.kit().set_backdrop(control::bg);
        control::create(&section.reset_all, hwnd, 0, 0, 0, 0);
        section.card.kit.set_backdrop(control::bg);
        control::create(&section.card, hwnd, 0, 0, 0, 0);

        let on = |action: fn(&RulesSection)| {
            let me = section.me.clone();
            move || {
                if let Some(section) = me.upgrade() {
                    action(&section);
                }
            }
        };
        section.filter.on_search_changed.set(on(|s| s.base.relayout()));
        section.filter.on_dismissed.set(on(|s| s.card.kit.focus()));
        section.all.on_toggled.set(on(|s| s.set_kind(None)));
        for (i, chip) in section.kind_chips.iter().enumerate() {
            let me = section.me.clone();
            let kind = ErrorKind::ALL[i];
            chip.on_toggled.set(move || {
                if let Some(section) = me.upgrade() {
                    let next = if section.kind.get() == Some(kind) { None } else { Some(kind) };
                    section.set_kind(next);
                }
            });
        }
        section.reset_all.on_click.set(on(|s| s.confirm_reset_all()));
        section
    }

    fn count_events(&self, id: &str) -> i64 {
        self.base.services().events.snapshot().iter().filter(|e| e.rule_id.eq_ignore_ascii_case(id)).count() as i64
    }

    fn create_row(&self, id: &str, title: &str, kind: ErrorKind, source: &str, default_on: bool, default_tier: Tier) -> Rc<RuleRow> {
        let tier_drop = DropDown::new();
        tier_drop.mark_changed.set(false);
        tier_drop.set_items(Tier::DESCENDING.iter().map(|&t| strings::tier_name(t).to_string()).collect(), 0);
        let reset = Button::new(strings::RESET, ButtonVariant::Subtle);
        reset.set_compact(true);
        reset.set_accessible_name(&format!("{title}{}{}", strings::SEPARATOR, strings::RESET));
        let row = Rc::new(RuleRow {
            id: id.to_string(),
            title: title.to_string(),
            kind,
            source: source.to_string(),
            default_on,
            default_tier,
            switch: Switch::new(),
            tier_drop,
            reset,
            on: Cell::new(default_on),
            current: Cell::new(default_tier),
        });
        row.switch.kit().set_accessible_name(title);
        row.tier_drop.kit().set_accessible_name(title);
        let card_hwnd: HWND = self.card.kit.hwnd();
        for kit in [row.switch.kit(), row.tier_drop.kit(), row.reset.kit()] {
            kit.set_backdrop(control::surface);
        }
        control::create(&row.switch, card_hwnd, 0, 0, 0, 0);
        control::create(&row.tier_drop, card_hwnd, 0, 0, 0, 0);
        control::create_hidden(&row.reset, card_hwnd);
        let weak_row = Rc::downgrade(&row);
        let me = self.me.clone();
        row.switch.on_checked_changed.set(move || {
            if let (Some(section), Some(row)) = (me.upgrade(), weak_row.upgrade())
                && !section.base.loading.get()
            {
                section.apply(&row, row.switch.checked(), row.current.get());
            }
        });
        let weak_row = Rc::downgrade(&row);
        let me = self.me.clone();
        row.tier_drop.on_selection_changed.set(move || {
            if let (Some(section), Some(row)) = (me.upgrade(), weak_row.upgrade())
                && !section.base.loading.get()
            {
                let tier = Tier::DESCENDING[row.tier_drop.selected_index().min(3)];
                section.apply(&row, row.on.get(), tier);
            }
        });
        let weak_row = Rc::downgrade(&row);
        let me = self.me.clone();
        row.reset.on_click.set(move || {
            if let (Some(section), Some(row)) = (me.upgrade(), weak_row.upgrade()) {
                section.apply(&row, row.default_on, row.default_tier);
            }
        });
        row
    }

    /// Applies a switch and tier to a rule, then says under the row how many events it moved.
    fn apply(&self, row: &Rc<RuleRow>, on: bool, tier: Tier) {
        let (was_on, was_tier) = (row.on.get(), row.current.get());
        if was_on == on && (!on || was_tier == tier) {
            return;
        }
        let services = self.base.services();
        let before = self.count_events(&row.id);
        *self.pending_back.borrow_mut() = None;
        services.set_rule_override(&row.id, row.value_for(on, tier));
        if !on {
            self.set_info(Some(&row.id), &strings::rule_hidden(before));
        } else if !was_on {
            if services.demo_mode {
                self.set_info(Some(&row.id), &strings::rule_back(0));
            } else {
                // Shown when the reloaded history arrives (on_refresh).
                *self.pending_back.borrow_mut() = Some(row.id.clone());
                self.set_info(None, "");
            }
        } else {
            self.set_info(Some(&row.id), &strings::rule_changed_tier(before));
        }
        self.reload();
        self.base.relayout();
    }

    fn set_info(&self, id: Option<&str>, text: &str) {
        *self.info_rule.borrow_mut() = id.map(String::from);
        *self.info_text.borrow_mut() = text.to_string();
        self.base.relayout();
        self.card.kit.invalidate();
    }

    fn set_kind(&self, kind: Option<ErrorKind>) {
        self.kind.set(kind);
        self.all.set_on(kind.is_none());
        for (i, chip) in self.kind_chips.iter().enumerate() {
            chip.set_on(kind == Some(ErrorKind::ALL[i]));
        }
        self.base.relayout();
    }

    fn confirm_reset_all(&self) {
        let services = self.base.services();
        let count = services.settings().rule_overrides.len() as i64;
        let dialog = KitDialog::new(strings::RESET_ALL_TITLE, 480, 0)
            .paragraph(&strings::reset_all_text(count), FontRole::Body, false)
            .button(DialogButton::new(strings::CANCEL, ButtonVariant::Secondary, 0).focused())
            .button(DialogButton::new(strings::RESET_RULES, ButtonVariant::Primary, 1));
        if dialog.show_over(self.base.nav().window()) != 1 {
            return;
        }
        services.settings_mut().rule_overrides.clear();
        services.save_and_reload_events();
        *self.pending_back.borrow_mut() = None;
        self.set_info(None, "");
        self.reload();
    }

    fn matches(&self, row: &RuleRow) -> bool {
        if let Some(kind) = self.kind.get()
            && row.kind != kind
        {
            return false;
        }
        let query = self.filter.text().trim().to_lowercase();
        query.is_empty() || row.title.to_lowercase().contains(&query) || row.id.to_lowercase().contains(&query) || row.source.to_lowercase().contains(&query)
    }

    fn visible_rows(&self) -> Vec<Rc<RuleRow>> {
        self.rows.borrow().iter().filter(|r| self.matches(r)).cloned().collect()
    }
}

impl SectionView for RulesSection {
    fn base(&self) -> &SectionBase {
        &self.base
    }

    fn reload(&self) {
        self.base.loading.set(true);
        let services = self.base.services();
        let overrides = services.settings().rule_overrides.clone();
        let mut wanted: HashSet<String> = rules::all().iter().map(|r| r.id.to_ascii_lowercase()).collect();
        wanted.extend(overrides.iter().map(|(k, _)| k.to_ascii_lowercase()));
        self.rows.borrow_mut().retain(|row| {
            let keep = wanted.contains(&row.id.to_ascii_lowercase());
            if !keep {
                for kit in [row.switch.kit(), row.tier_drop.kit(), row.reset.kit()] {
                    crate::ui::win::destroy(kit.hwnd());
                }
            }
            keep
        });
        for rule in rules::all() {
            let exists = self.rows.borrow().iter().any(|r| r.id.eq_ignore_ascii_case(&rule.id));
            if !exists {
                let row = self.create_row(&rule.id, &rule.title, rule.kind, &rule.source, !rule.ignore, rule.tier);
                self.rows.borrow_mut().push(row);
            }
        }
        for (id, _) in overrides.iter() {
            let exists = self.rows.borrow().iter().any(|r| r.id.eq_ignore_ascii_case(id));
            if !exists {
                let row = self.create_row(id, &strings::unrecognised_rule(id), ErrorKind::Other, "", false, Tier::Low);
                self.rows.borrow_mut().push(row);
            }
        }
        self.rows.borrow_mut().sort_by(|a, b| a.kind.cmp(&b.kind).then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase())));
        for row in self.rows.borrow().iter() {
            let (on, current) = state_for(row.default_on, row.default_tier, overrides.get(&row.id).map(String::as_str));
            row.on.set(on);
            row.current.set(current);
            row.switch.set_checked(on);
            row.tier_drop.set_selected_index(Tier::DESCENDING.iter().position(|&t| t == current).unwrap_or(0));
            row.tier_drop.kit().set_enabled(on);
            row.reset.kit().set_visible(row.changed());
        }
        self.reset_all.kit().set_enabled(!overrides.is_empty());
        self.all.set_on(self.kind.get().is_none());
        for (i, chip) in self.kind_chips.iter().enumerate() {
            chip.set_on(self.kind.get() == Some(ErrorKind::ALL[i]));
        }
        self.base.loading.set(false);
        crate::pages::invalidate_all(self.base.kit.hwnd());
    }

    fn on_refresh(&self, reasons: u32) {
        if reasons & reason::SETTINGS != 0 {
            self.reload();
        }
        // "n events are back" is only known once the history has been read again.
        let pending = self.pending_back.borrow().clone();
        if let Some(id) = pending
            && reasons & (reason::EVENTS | reason::MONITOR) != 0
            && !self.base.services().monitor.is_loading()
        {
            *self.pending_back.borrow_mut() = None;
            self.set_info(Some(&id), &strings::rule_back(self.count_events(&id)));
        }
    }

    fn arrange_content(&self, width: i32, top: i32) -> i32 {
        let k = &self.base.kit;
        // Toolbar: the search box, the kind chips (wrapping under it when they do not fit), Reset all at the right.
        self.reset_all.size_to_content();
        let (rw, rh) = (self.reset_all.kit().width(), self.reset_all.kit().height());
        self.reset_all.kit().set_location(width - rw, top + (k.s(32) - rh) / 2);
        // The filter box narrows (down to 200 px) before a chip has to wrap under it.
        let chips: Vec<&Rc<Chip>> = [&self.all].into_iter().chain(self.kind_chips.iter()).collect();
        let chips_width: i32 = chips.iter().map(|c| c.preferred_width()).sum::<i32>() + (chips.len() as i32 - 1) * k.s(8);
        let room = width - rw - k.s(16) - k.s(16) - chips_width;
        let search_width = room.clamp(k.s(200), k.s(320)).min(width - rw - k.s(16));
        self.filter.kit().set_bounds(0, top, search_width, k.s(32));
        let mut x = search_width + k.s(16);
        let mut line_top = top;
        let mut limit = width - rw - k.s(16);
        for chip in chips {
            let chip_width = chip.preferred_width();
            if x + chip_width > limit && x > 0 {
                x = 0;
                line_top += k.s(32) + k.s(8);
                limit = width;
            }
            chip.kit().set_bounds(x, line_top + k.s(2), chip_width, k.s(28));
            x += chip_width + k.s(8);
        }
        let card_top = line_top + k.s(32) + k.s(16);
        let height = self.card.measure();
        self.card.kit.set_bounds(0, card_top, width, height);
        self.card.on_layout();
        self.card.kit.invalidate();
        card_top + height
    }

    fn focus_filter(&self) -> bool {
        self.filter.focus();
        true
    }

    fn preview_info(&self, rule: &str, info: &str, filter: Option<&str>) {
        if let Some(filter) = filter {
            self.filter.set_text(filter);
        }
        self.set_info(Some(rule), info);
    }
}

impl KitControl for RulesSection {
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

/// The rule rows: 64 px each, plus the Low info bar under the row last changed.
struct RulesCard {
    kit: Kit,
    section: Weak<RulesSection>,
}

impl RulesCard {
    fn new(section: Weak<RulesSection>) -> Rc<RulesCard> {
        let card = Rc::new(RulesCard { kit: Kit::interactive(), section });
        card.kit.set_tab_stop(false);
        card
    }

    fn row_height_of(&self, section: &RulesSection, row: &RuleRow) -> i32 {
        let info = section.info_rule.borrow().as_deref() == Some(row.id.as_str()) && !section.info_text.borrow().is_empty();
        self.kit.s(ROW_HEIGHT) + if info { self.kit.s(INFO_HEIGHT) } else { 0 }
    }

    fn measure(&self) -> i32 {
        let Some(section) = self.section.upgrade() else {
            return self.kit.s(ROW_HEIGHT);
        };
        let total: i32 = section.visible_rows().iter().map(|r| self.row_height_of(&section, r)).sum();
        total.max(self.kit.s(ROW_HEIGHT))
    }

    fn drop_width(&self, drop: &DropDown) -> i32 {
        let body = self.kit.font(FontRole::Body);
        drop.items().iter().map(|item| draw::text_width(item, &body)).max().unwrap_or(0) + self.kit.s(12 + 8 + 26)
    }

    fn controls_left(&self, row: &RuleRow) -> i32 {
        let k = &self.kit;
        let mut x = k.width() - k.s(16) - self.drop_width(&row.tier_drop);
        if row.changed() {
            let text = strings::default_is(if row.default_on { Some(row.default_tier) } else { None });
            x -= k.s(8) + row.reset.preferred_width() + k.s(8) + draw::text_width(&text, &k.font(FontRole::Caption));
        }
        x
    }
}

impl KitControl for RulesCard {
    fn kit(&self) -> &Kit {
        &self.kit
    }

    fn on_layout(&self) {
        let Some(section) = self.section.upgrade() else {
            return;
        };
        let k = &self.kit;
        let shown: HashSet<String> = section.visible_rows().iter().map(|r| r.id.clone()).collect();
        let mut y = 0;
        for row in section.rows.borrow().iter() {
            let visible = shown.contains(&row.id);
            row.switch.kit().set_visible(visible);
            row.tier_drop.kit().set_visible(visible);
            row.reset.kit().set_visible(visible && row.changed());
            if !visible {
                continue;
            }
            let centre = y + k.s(ROW_HEIGHT) / 2;
            row.switch.kit().set_bounds(k.s(16), centre - k.s(10), k.s(40), k.s(20));
            let drop_width = self.drop_width(&row.tier_drop);
            row.tier_drop.kit().set_bounds(k.width() - k.s(16) - drop_width, centre - k.s(16), drop_width, k.s(32));
            if row.changed() {
                row.reset.size_to_content();
                let (w, h) = (row.reset.kit().width(), row.reset.kit().height());
                row.reset.kit().set_location(row.tier_drop.kit().left() - k.s(8) - w, centre - h / 2);
            }
            y += self.row_height_of(&section, row);
        }
    }

    fn paint(&self, g: &mut Graphics) {
        let k = &self.kit;
        let dpi = k.dpi();
        surfaces::card(g, k.client(), None, dpi, false, false);
        let Some(section) = self.section.upgrade() else {
            return;
        };
        let t = k.t();
        let s = k.sc();
        let width = k.width();
        let strong = k.font(FontRole::BodyStrong);
        let caption = k.font(FontRole::Caption);
        let mut y = 0;
        let mut first = true;
        let info_rule = section.info_rule.borrow().clone();
        let info_text = section.info_text.borrow().clone();
        for row in section.visible_rows() {
            if !first {
                let line = (y as f32).floor() + 0.5;
                draw::line(g, t.stroke, s, 16.0 * s, line, width as f32 - 16.0 * s, line);
            }
            first = false;
            let text_width = self.controls_left(&row) - k.s(68) - k.s(16);
            draw::text_max(g, &row.title, &strong, 68.0 * s, y as f32 + 23.0 * s, if row.on.get() { t.text } else { t.text2 }, text_width);
            draw::text_max(g, &strings::rule_meta(&row.id, row.kind, &row.source), &caption, 68.0 * s, y as f32 + 43.0 * s, t.text3, text_width);
            if row.changed() {
                let text = strings::default_is(if row.default_on { Some(row.default_tier) } else { None });
                draw::text_right(g, &text, &caption, row.reset.kit().left() as f32 - 8.0 * s, y as f32 + 32.0 * s, t.text3);
            }
            if info_rule.as_deref() == Some(row.id.as_str()) && !info_text.is_empty() {
                surfaces::info_bar(g, RectF::new(16.0 * s, y as f32 + ROW_HEIGHT as f32 * s, width as f32 - 32.0 * s, 40.0 * s), Level::Low, &info_text, None, dpi, false, 0.0);
            }
            y += self.row_height_of(&section, &row);
        }
        if first {
            draw::text_centered(g, strings::EMPTY_FILTERED_TITLE, &k.font(FontRole::Body), width as f32 / 2.0, ROW_HEIGHT as f32 * s / 2.0, t.text2);
        }
    }

    fn activates_on_keys(&self) -> bool {
        false
    }

    fn focus_ring_visible(&self) -> bool {
        false
    }
}

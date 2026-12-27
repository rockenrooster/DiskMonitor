//! Row painters for lists and tables, and the virtual list (subplan 02, Lists and tables).
//! Coordinates are device pixels.

use std::any::Any;
use std::borrow::Borrow;
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;

use super::buttons::Handler;
use super::control::{Kit, KitControl, keyboard_cues, surface};
use super::surfaces;
use crate::ui::draw;
use crate::ui::gdip::{Color, Graphics, RectF};
use crate::ui::icons::IconName;
use crate::ui::theme::{self, FontRole, Level};
use crate::ui::win;

fn blend(top: Color, bottom: Color, alpha: u32) -> Color {
    let mix = |a: u8, b: u8| ((a as u32 * alpha + b as u32 * (255 - alpha)) / 255) as u8;
    Color::argb(255, mix(top.r, bottom.r), mix(top.g, bottom.g), mix(top.b, bottom.b))
}

/// Row background for rest, hover and selected states, with the 3 px leading bar.
pub fn row_background(g: &mut Graphics, r: RectF, hover: bool, selected: bool, bar_height: f32, dpi: u32) {
    let t = theme::tokens();
    let s = dpi as f32 / 96.0;
    let bar = RectF::new(r.x, r.y + (r.h - bar_height) / 2.0, 3.0 * s, bar_height);
    if selected {
        g.fill_rect(r, t.selected);
        draw::fill_rounded(g, bar, 1.5 * s, t.accent);
    } else if hover {
        g.fill_rect(r, t.hover);
        draw::fill_rounded(g, bar, 1.5 * s, if t.is_high_contrast { t.accent } else { t.stroke_strong });
    }
}

/// A 1 px Stroke divider at 60 % opacity along the bottom of a row.
pub fn divider(g: &Graphics, left: f32, right: f32, bottom: f32, dpi: u32) {
    let s = dpi as f32 / 96.0;
    let y = (bottom - s).floor() + 0.5;
    draw::line(g, theme::tokens().stroke.with_alpha(153), s, left, y, right, y);
}

/// Group header: 32 px, Bg at 55 % opacity, chevron at +14, optional shape at +38, label at +62,
/// count 8 px after.
#[allow(clippy::too_many_arguments)]
pub fn group_header(g: &mut Graphics, r: RectF, collapsed: bool, level: Option<Level>, icon: Option<IconName>, label: &str, count: &str, dpi: u32, focus: bool) {
    let t = theme::tokens();
    let s = dpi as f32 / 96.0;
    g.fill_rect(r, t.bg.with_alpha(140));
    draw::icon(g, if collapsed { IconName::ChevronRight } else { IconName::ChevronDown }, r.x + 14.0 * s, r.y + 8.0 * s, 16, dpi, t.text2);
    let mut x = r.x + 38.0 * s;
    let behind = blend(t.bg, t.surface, 140);
    if let Some(shown) = level {
        let (shape, _, _) = t.level_colors(shown);
        draw::severity(g, shown, x, r.y + 8.0 * s, 16, dpi, shape, behind);
        x += 24.0 * s;
    } else if let Some(glyph) = icon {
        draw::icon(g, glyph, x, r.y + 8.0 * s, 16, dpi, t.text2);
        x += 24.0 * s;
    }
    let strong = theme::font(FontRole::BodyStrong, dpi);
    draw::text(g, label, &strong, x, r.y + 16.0 * s, t.text);
    draw::text(g, count, &theme::font(FontRole::Body, dpi), x + draw::text_width(label, &strong) as f32 + 8.0 * s, r.y + 16.0 * s, t.text3);
    if focus {
        draw::focus_ring(g, r.inflate(-3.0 * s, -3.0 * s), 4.0 * s, dpi);
    }
}

/// Table header: 32 px, Bg at 55 % opacity, CaptionStrong Text3 labels, 1 px Stroke below.
pub fn table_header(g: &mut Graphics, r: RectF, columns: &[(&str, f32, bool)], dpi: u32) {
    let t = theme::tokens();
    let s = dpi as f32 / 96.0;
    g.fill_rect(r, t.bg.with_alpha(140));
    let font = theme::font(FontRole::CaptionStrong, dpi);
    for &(label, x, right) in columns {
        if right {
            draw::text_right(g, label, &font, x, r.y + 16.0 * s, t.text3);
        } else {
            draw::text(g, label, &font, x, r.y + 16.0 * s, t.text3);
        }
    }
    let line = (r.bottom() - s).floor() + 0.5;
    draw::line(g, t.stroke, s, r.x, line, r.right(), line);
}

/// Navigation item: 40 px, radius 4; icon 16 px at +14, label Body at +42 (BodyStrong when
/// selected); hover and selected states with the 3 x 16 bar.
#[allow(clippy::too_many_arguments)]
pub fn nav_item(g: &mut Graphics, r: RectF, icon: IconName, label: Option<&str>, hover: bool, selected: bool, focus: bool, dpi: u32, icon_color: Option<Color>) {
    let t = theme::tokens();
    let s = dpi as f32 / 96.0;
    if selected {
        draw::fill_rounded(g, r, 4.0 * s, t.selected);
        draw::fill_rounded(g, RectF::new(r.x, r.y + 12.0 * s, 3.0 * s, 16.0 * s), 1.5 * s, t.accent);
    } else if hover {
        draw::fill_rounded(g, r, 4.0 * s, t.hover);
        draw::fill_rounded(g, RectF::new(r.x, r.y + 12.0 * s, 3.0 * s, 16.0 * s), 1.5 * s, if t.is_high_contrast { t.accent } else { t.stroke_strong });
    }
    let icon_x = if label.is_none() { r.x + (r.w - 16.0 * s) / 2.0 } else { r.x + 14.0 * s };
    draw::icon(g, icon, icon_x, r.y + 12.0 * s, 16, dpi, icon_color.unwrap_or(if selected { t.on_selected } else { t.text }));
    if let Some(label) = label {
        let font = theme::font(if selected { FontRole::BodyStrong } else { FontRole::Body }, dpi);
        draw::text_max(g, label, &font, r.x + 42.0 * s, r.y + 20.0 * s, if selected { t.on_selected } else { t.text }, (r.w - 50.0 * s) as i32);
    }
    if focus {
        draw::focus_ring(g, r, 4.0 * s, dpi);
    }
}

/// Scrollbar thumb: 6 px, radius 3, StrokeStrong at 60 %, 3 px from the right; 10 px at full opacity
/// on hover.
pub fn scrollbar(g: &mut Graphics, track: RectF, viewport: f32, content: f32, offset: f32, hover: bool, dpi: u32) {
    if content <= viewport || viewport <= 0.0 {
        return;
    }
    let s = dpi as f32 / 96.0;
    let width = if hover { 10.0 } else { 6.0 } * s;
    let usable = track.h - 8.0 * s;
    let length = (32.0 * s).max(usable * viewport / content);
    let top = track.y + 4.0 * s + (usable - length) * (offset / (content - viewport)).clamp(0.0, 1.0);
    let thumb = RectF::new(track.right() - 3.0 * s - width, top, width, length);
    let color = theme::tokens().stroke_strong;
    draw::fill_rounded(g, thumb, width / 2.0, if hover { color } else { color.with_alpha(153) });
}

/// The thumb's rectangle, for hit-testing a drag.
pub fn scroll_thumb(track: RectF, viewport: f32, content: f32, offset: f32, hover: bool, dpi: u32) -> RectF {
    let s = dpi as f32 / 96.0;
    let width = if hover { 10.0 } else { 6.0 } * s;
    let usable = track.h - 8.0 * s;
    let length = (32.0 * s).max(usable * viewport / content.max(1.0));
    let top = track.y + 4.0 * s + (usable - length) * (offset / (content - viewport).max(1.0)).clamp(0.0, 1.0);
    RectF::new(track.right() - 3.0 * s - width, top, width, length)
}

/// A row of a virtual list. Concrete rows carry their data; the owner paints them.
pub trait ListRow: Any {
    /// Identity used to keep the selection, focus and scroll position across refreshes.
    fn key(&self) -> &str;
    /// Logical height: 32 (group header, summary), 36 (one-line) or 44 (two-line).
    fn logical_height(&self) -> i32;
    /// Whether the row can be selected (group headers and summaries cannot).
    fn selectable(&self) -> bool {
        true
    }
    fn accessible_name(&self) -> String;
    fn as_any(&self) -> &dyn Any;
}

pub type Row = Rc<dyn ListRow>;

/// A selected row, found by its key. Holding the rows, not copies of their keys, keeps selecting and
/// clearing 50,000 of them quick.
struct Selected(Row);

impl Borrow<str> for Selected {
    fn borrow(&self) -> &str {
        self.0.key()
    }
}

impl Hash for Selected {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.key().hash(state);
    }
}

impl PartialEq for Selected {
    fn eq(&self, other: &Selected) -> bool {
        self.0.key() == other.0.key()
    }
}

impl Eq for Selected {}

/// Per-row paint state handed to the owner's painter.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct RowState {
    pub hover: bool,
    pub selected: bool,
    pub focus: bool,
    pub pressed: bool,
}

type RowPainter = Rc<dyn Fn(&mut Graphics, &Row, RECT, RowState)>;
type RowHitTest = Rc<dyn Fn(&Row, i32, i32, RECT) -> Option<String>>;
type RowHandler = Rc<dyn Fn(&Row)>;
type RowActionHandler = Rc<dyn Fn(&Row, &str)>;
type ContextHandler = Rc<dyn Fn(Option<&Row>, i32, i32)>;

/// A virtual list: only visible rows are drawn, row heights come from a fixed set, and scrolling
/// allocates nothing. Multi-select with Ctrl and Shift, Ctrl+A, Space; Enter activates; arrows,
/// PgUp, PgDn, Home and End move. The owner paints rows and answers hit tests for hover actions.
pub struct VirtualList {
    kit: Kit,
    rows: RefCell<Vec<Row>>,
    offsets: RefCell<Vec<i32>>,
    selected: RefCell<HashSet<Selected>>,
    focus: Cell<i32>,
    anchor: Cell<i32>,
    hover: Cell<i32>,
    scroll: Cell<f32>,
    scroll_hover: Cell<bool>,
    dragging: Cell<bool>,
    drag_start: Cell<f32>,
    drag_scroll: Cell<f32>,
    bottom_padding: Cell<i32>,
    top_padding: Cell<i32>,
    /// When true, the list shows skeleton rows instead of its (empty) content.
    pub loading: Cell<bool>,
    pub row_painter: RefCell<Option<RowPainter>>,
    pub row_hit_test: RefCell<Option<RowHitTest>>,
    pub on_selection_changed: Handler,
    pub on_row_activated: RefCell<Option<RowHandler>>,
    pub on_row_action: RefCell<Option<RowActionHandler>>,
    pub on_context_menu: RefCell<Option<ContextHandler>>,
    /// Esc with nothing selected, so the owner can close what is open.
    pub on_escape: Handler,
    /// The visible range or the scroll position changed.
    pub on_scrolled: Handler,
    /// The keyboard focus moved without changing the selection.
    pub on_focus_moved: Handler,
    /// The pointer left the list.
    pub on_mouse_left: Handler,
}

impl VirtualList {
    pub fn new() -> Rc<VirtualList> {
        let list = Rc::new(VirtualList {
            kit: Kit::new(),
            rows: RefCell::new(Vec::new()),
            offsets: RefCell::new(vec![0]),
            selected: RefCell::new(HashSet::new()),
            focus: Cell::new(-1),
            anchor: Cell::new(-1),
            hover: Cell::new(-1),
            scroll: Cell::new(0.0),
            scroll_hover: Cell::new(false),
            dragging: Cell::new(false),
            drag_start: Cell::new(0.0),
            drag_scroll: Cell::new(0.0),
            bottom_padding: Cell::new(0),
            top_padding: Cell::new(0),
            loading: Cell::new(false),
            row_painter: RefCell::new(None),
            row_hit_test: RefCell::new(None),
            on_selection_changed: Handler::default(),
            on_row_activated: RefCell::new(None),
            on_row_action: RefCell::new(None),
            on_context_menu: RefCell::new(None),
            on_escape: Handler::default(),
            on_scrolled: Handler::default(),
            on_focus_moved: Handler::default(),
            on_mouse_left: Handler::default(),
        });
        list.kit.set_tab_stop(true);
        list.kit.set_backdrop(surface);
        list
    }

    pub fn row_count(&self) -> usize {
        self.rows.borrow().len()
    }

    pub fn focus_index(&self) -> i32 {
        self.focus.get()
    }

    /// Content height in device pixels.
    pub fn content_height(&self) -> i32 {
        self.offsets.borrow().last().copied().unwrap_or(0) + self.top_padding.get() + self.bottom_padding.get()
    }

    /// Extra space at the bottom (64 px while the selection bar shows).
    pub fn set_bottom_padding(&self, value: i32) {
        self.bottom_padding.set(value);
        self.clamp_scroll();
        self.kit.invalidate();
    }

    /// Space reserved at the top (the new-events pill).
    pub fn set_top_padding(&self, value: i32) {
        self.top_padding.set(value);
        self.clamp_scroll();
        self.kit.invalidate();
    }

    pub fn selected_count(&self) -> usize {
        self.selected.borrow().len()
    }

    pub fn selected_rows(&self) -> Vec<Row> {
        let selected = self.selected.borrow();
        self.rows.borrow().iter().filter(|row| selected.contains(row.key())).cloned().collect()
    }

    pub fn focused_row(&self) -> Option<Row> {
        let focus = self.focus.get();
        let rows = self.rows.borrow();
        (focus >= 0 && (focus as usize) < rows.len()).then(|| rows[focus as usize].clone())
    }

    fn selection_changed(&self) {
        self.on_selection_changed.fire();
    }

    /// Replaces the rows, keeping the selection, focus and scroll position by identity.
    pub fn set_rows(&self, rows: Vec<Row>) {
        let key_of = |index: i32| self.row(index).map(|r| r.key().to_string());
        let focus_key = key_of(self.focus.get());
        let anchor_key = key_of(self.anchor.get());
        let top = self.index_at(self.scroll.get());
        let top_key = key_of(top);
        let top_delta = if top >= 0 { self.scroll.get() - self.offsets.borrow()[top as usize] as f32 } else { 0.0 };
        let dpi = self.kit.dpi();
        let mut offsets = Vec::with_capacity(rows.len() + 1);
        offsets.push(0);
        for row in &rows {
            let last = *offsets.last().unwrap_or(&0);
            offsets.push(last + theme::s(dpi, row.logical_height()));
        }
        let selection_changed = {
            let mut selected = self.selected.borrow_mut();
            let before = selected.len();
            if before > 0 {
                let still_there: HashSet<Selected> = rows.iter().filter(|r| selected.contains(r.key())).map(|r| Selected(r.clone())).collect();
                *selected = still_there;
            }
            selected.len() != before
        };
        *self.rows.borrow_mut() = rows;
        *self.offsets.borrow_mut() = offsets;
        self.focus.set(focus_key.map_or(-1, |k| self.index_of_key(&k)));
        self.anchor.set(anchor_key.map_or(-1, |k| self.index_of_key(&k)));
        if let Some(key) = top_key {
            let index = self.index_of_key(&key);
            if index >= 0 {
                self.scroll.set(self.offsets.borrow()[index as usize] as f32 + top_delta);
            }
        }
        self.hover.set(-1);
        self.clamp_scroll();
        self.kit.invalidate();
        if selection_changed {
            self.selection_changed();
        }
    }

    pub fn index_of_key(&self, key: &str) -> i32 {
        self.rows.borrow().iter().position(|r| r.key() == key).map_or(-1, |i| i as i32)
    }

    pub fn clear_selection(&self) {
        let had = !self.selected.borrow().is_empty();
        if had {
            self.selected.borrow_mut().clear();
            self.kit.invalidate();
            self.selection_changed();
        }
    }

    /// Selects one row only, focuses it and scrolls it into view.
    pub fn select_only(&self, index: i32) {
        let Some(row) = self.row(index) else {
            return;
        };
        {
            let mut selected = self.selected.borrow_mut();
            selected.clear();
            if row.selectable() {
                selected.insert(Selected(row));
            }
        }
        self.focus.set(index);
        self.anchor.set(index);
        self.ensure_visible(index);
        self.kit.invalidate();
        self.selection_changed();
    }

    pub fn is_selected(&self, row: &Row) -> bool {
        self.selected.borrow().contains(row.key())
    }

    /// Adds or removes one row from the selection, as Ctrl+click does.
    pub fn toggle_selection(&self, index: i32) {
        let Some(row) = self.row(index).filter(|r| r.selectable()) else {
            return;
        };
        self.toggle(&row);
        self.kit.invalidate();
        self.selection_changed();
    }

    fn toggle(&self, row: &Row) {
        let mut selected = self.selected.borrow_mut();
        if !selected.remove(row.key()) {
            selected.insert(Selected(row.clone()));
        }
    }

    fn row(&self, index: i32) -> Option<Row> {
        let rows = self.rows.borrow();
        (index >= 0 && (index as usize) < rows.len()).then(|| rows[index as usize].clone())
    }

    pub fn scroll_to(&self, offset: f32) {
        let previous = self.scroll.get();
        self.scroll.set(offset);
        self.clamp_scroll();
        if previous != self.scroll.get() {
            self.kit.invalidate();
            self.on_scrolled.fire();
        }
    }

    pub fn scroll_by(&self, delta: f32) {
        self.scroll_to(self.scroll.get() + delta);
    }

    pub fn ensure_visible(&self, index: i32) {
        let (top, bottom) = {
            let offsets = self.offsets.borrow();
            if index < 0 || index as usize + 1 >= offsets.len() {
                return;
            }
            (
                (offsets[index as usize] + self.top_padding.get()) as f32,
                (offsets[index as usize + 1] + self.top_padding.get()) as f32,
            )
        };
        let height = self.kit.height() as f32;
        if top < self.scroll.get() {
            self.scroll_to(top);
        } else if bottom > self.scroll.get() + height {
            self.scroll_to(bottom - height);
        }
    }

    /// Index of the row at a content offset (binary search); -1 when there is none.
    pub fn index_at(&self, content_y: f32) -> i32 {
        let y = content_y - self.top_padding.get() as f32;
        let offsets = self.offsets.borrow();
        let count = offsets.len() - 1;
        if count == 0 || y < 0.0 || y >= offsets[count] as f32 {
            return -1;
        }
        let (mut low, mut high) = (0usize, count - 1);
        while low < high {
            let mid = (low + high + 1) >> 1;
            if offsets[mid] as f32 <= y {
                low = mid;
            } else {
                high = mid - 1;
            }
        }
        low as i32
    }

    /// The row's bounds in client coordinates.
    pub fn row_bounds(&self, index: i32) -> RECT {
        let offsets = self.offsets.borrow();
        let i = index as usize;
        let top = (offsets[i] + self.top_padding.get()) as f32 - self.scroll.get();
        let top = top as i32;
        RECT { left: 0, top, right: self.kit.width(), bottom: top + offsets[i + 1] - offsets[i] }
    }

    fn clamp_scroll(&self) {
        let max = (self.content_height() - self.kit.height()).max(0) as f32;
        self.scroll.set(self.scroll.get().clamp(0.0, max));
    }

    fn select_range(&self, from: i32, to: i32) {
        let rows = self.rows.borrow();
        let mut selected = self.selected.borrow_mut();
        selected.clear();
        for i in from.min(to)..=from.max(to) {
            if let Some(row) = rows.get(i as usize)
                && row.selectable()
            {
                selected.insert(Selected(row.clone()));
            }
        }
    }

    fn update_hover(&self, y: i32) {
        let index = if self.scroll_hover.get() { -1 } else { self.index_at(y as f32 + self.scroll.get()) };
        if index != self.hover.get() {
            self.hover.set(index);
            self.kit.invalidate();
        }
    }

    fn track(&self) -> RectF {
        self.kit.client()
    }

    fn fire_activated(&self, row: &Row) {
        let handler = self.on_row_activated.borrow().clone();
        if let Some(handler) = handler {
            handler(row);
        }
    }

    fn fire_context(&self, row: Option<&Row>, x: i32, y: i32) {
        let handler = self.on_context_menu.borrow().clone();
        if let Some(handler) = handler {
            handler(row, x, y);
        }
    }
}

fn shift_down() -> bool {
    unsafe { GetKeyState(VK_SHIFT as i32) < 0 }
}

fn control_down() -> bool {
    unsafe { GetKeyState(VK_CONTROL as i32) < 0 }
}

impl KitControl for VirtualList {
    fn accessible_role(&self) -> Option<u32> {
        Some(crate::ui::access::role::LIST)
    }

    fn accessible_value(&self) -> Option<String> {
        self.focused_row().map(|row| row.accessible_name())
    }

    fn kit(&self) -> &Kit {
        &self.kit
    }

    fn on_layout(&self) {
        self.clamp_scroll();
    }

    fn paint(&self, g: &mut Graphics) {
        let dpi = self.kit.dpi();
        let height = self.kit.height();
        if self.loading.get() && self.rows.borrow().is_empty() {
            let mut y = self.kit.sf(14.0);
            let mut i = 0;
            while y < height as f32 {
                surfaces::skeleton_row(g, self.kit.sf(16.0), y, self.kit.sf((150 + (i * 37 % 90)) as f32), self.kit.sf((220 + (i * 53 % 120)) as f32), dpi);
                y += self.kit.sf(44.0);
                i += 1;
            }
            return;
        }
        let first = self.index_at(self.scroll.get()).max(0);
        let painter = self.row_painter.borrow().clone();
        let focused = self.kit.focused() && keyboard_cues();
        for i in first.. {
            // One row at a time: the painter is the owner's code, so nothing stays borrowed for it.
            let Some(row) = self.row(i) else {
                break;
            };
            let bounds = self.row_bounds(i);
            if bounds.top >= height {
                break;
            }
            let state = RowState { hover: i == self.hover.get(), selected: self.is_selected(&row), focus: focused && i == self.focus.get(), pressed: false };
            if let Some(painter) = &painter {
                painter(g, &row, bounds, state);
            }
        }
        scrollbar(g, self.track(), height as f32, self.content_height() as f32, self.scroll.get(), self.scroll_hover.get() || self.dragging.get(), dpi);
    }

    fn on_mouse_wheel(&self, delta: i32) -> bool {
        self.scroll_by(-win::wheel_distance(delta, self.kit.s(44), self.kit.height()));
        let (sx, sy) = win::cursor_pos();
        let (_, y) = win::screen_to_client(self.kit.hwnd(), sx, sy);
        self.update_hover(y);
        true
    }

    fn on_mouse_move(&self, x: i32, y: i32) {
        let height = self.kit.height() as f32;
        if self.dragging.get() {
            let usable = height - self.kit.sf(8.0);
            let thumb = scroll_thumb(self.track(), height, self.content_height() as f32, self.scroll.get(), true, self.kit.dpi());
            let scrollable = self.content_height() as f32 - height;
            let range = usable - thumb.h;
            if range > 0.0 {
                self.scroll_to(self.drag_scroll.get() + (y as f32 - self.drag_start.get()) * scrollable / range);
            }
            return;
        }
        let over_bar = x >= self.kit.width() - self.kit.s(16) && self.content_height() > self.kit.height();
        if over_bar != self.scroll_hover.get() {
            self.scroll_hover.set(over_bar);
            self.kit.invalidate();
        }
        self.update_hover(y);
    }

    fn on_mouse_leave(&self) {
        self.scroll_hover.set(false);
        if self.hover.get() != -1 {
            self.hover.set(-1);
            self.kit.invalidate();
        }
        self.on_mouse_left.fire();
    }

    fn on_mouse_down(&self, x: i32, y: i32) {
        self.kit.focus();
        let height = self.kit.height() as f32;
        if self.scroll_hover.get() {
            let thumb = scroll_thumb(self.track(), height, self.content_height() as f32, self.scroll.get(), true, self.kit.dpi());
            if thumb.contains(x as f32, y as f32) {
                self.dragging.set(true);
                self.drag_start.set(y as f32);
                self.drag_scroll.set(self.scroll.get());
            } else {
                self.scroll_by(if (y as f32) < thumb.y { -height } else { height });
            }
            return;
        }
        let index = self.index_at(y as f32 + self.scroll.get());
        let Some(row) = self.row(index) else {
            if !control_down() && !shift_down() {
                self.clear_selection();
            }
            return;
        };
        let bounds = self.row_bounds(index);
        let hit = self.row_hit_test.borrow().clone();
        let action = hit.and_then(|hit| hit(&row, x - bounds.left, y - bounds.top, bounds));
        if let Some(action) = action {
            self.focus.set(index);
            let handler = self.on_row_action.borrow().clone();
            if let Some(handler) = handler {
                handler(&row, &action);
            }
            return;
        }
        if !row.selectable() {
            self.focus.set(index);
            self.fire_activated(&row);
            self.kit.invalidate();
            return;
        }
        if control_down() {
            self.toggle(&row);
            self.focus.set(index);
            self.anchor.set(index);
        } else if shift_down() && self.anchor.get() >= 0 {
            self.select_range(self.anchor.get(), index);
            self.focus.set(index);
        } else {
            {
                let mut selected = self.selected.borrow_mut();
                selected.clear();
                selected.insert(Selected(row));
            }
            self.focus.set(index);
            self.anchor.set(index);
        }
        self.kit.invalidate();
        self.selection_changed();
    }

    fn on_right_click(&self, x: i32, y: i32) {
        let index = self.index_at(y as f32 + self.scroll.get());
        let Some(row) = self.row(index) else {
            return;
        };
        if !self.is_selected(&row) {
            self.select_only(index);
        }
        let (sx, sy) = win::client_to_screen(self.kit.hwnd(), x, y);
        self.fire_context(Some(&row), sx, sy);
    }

    fn on_mouse_up(&self, _x: i32, _y: i32) {
        self.dragging.set(false);
    }

    fn on_double_click(&self, _x: i32, y: i32) {
        let index = self.index_at(y as f32 + self.scroll.get());
        if let Some(row) = self.row(index).filter(|r| r.selectable()) {
            self.fire_activated(&row);
        }
    }

    fn on_key_down(&self, vk: u32) -> bool {
        let count = self.row_count() as i32;
        if count == 0 {
            if vk == VK_ESCAPE as u32 {
                self.on_escape.fire();
                return true;
            }
            return false;
        }
        let page = (self.kit.height() / self.kit.s(44)).max(1);
        let focus = self.focus.get();
        let target = match vk as u16 {
            VK_UP => Some(focus - 1),
            VK_DOWN => Some(focus + 1),
            VK_PRIOR => Some(focus - page),
            VK_NEXT => Some(focus + page),
            VK_HOME => Some(0),
            VK_END => Some(count - 1),
            _ => None,
        };
        if let Some(target) = target {
            let target = target.clamp(0, count - 1);
            if shift_down() {
                if self.anchor.get() < 0 {
                    self.anchor.set(focus.max(0));
                }
                self.select_range(self.anchor.get(), target);
                self.focus.set(target);
                self.ensure_visible(target);
                self.kit.invalidate();
                self.selection_changed();
            } else {
                self.focus.set(target);
                self.anchor.set(target);
                self.ensure_visible(target);
                self.kit.invalidate();
                self.kit.notify_access(false);
                self.on_focus_moved.fire();
            }
            return true;
        }
        match vk as u16 {
            VK_SPACE => {
                let Some(row) = self.focused_row() else {
                    return false;
                };
                if !row.selectable() {
                    self.fire_activated(&row);
                    return true;
                }
                self.toggle(&row);
                self.anchor.set(self.focus.get());
                self.kit.invalidate();
                self.selection_changed();
                true
            }
            VK_RETURN => {
                let Some(row) = self.focused_row() else {
                    return false;
                };
                self.fire_activated(&row);
                true
            }
            0x41 if control_down() => {
                {
                    let rows = self.rows.borrow();
                    let mut selected = self.selected.borrow_mut();
                    selected.clear();
                    selected.extend(rows.iter().filter(|r| r.selectable()).cloned().map(Selected));
                }
                self.kit.invalidate();
                self.selection_changed();
                true
            }
            VK_ESCAPE => {
                self.on_escape.fire();
                true
            }
            VK_APPS => {
                if let Some(row) = self.focused_row() {
                    let bounds = self.row_bounds(self.focus.get());
                    let (sx, sy) = win::client_to_screen(self.kit.hwnd(), bounds.left + self.kit.s(44), bounds.bottom);
                    self.fire_context(Some(&row), sx, sy);
                }
                true
            }
            _ => false,
        }
    }

    fn on_focus_changed(&self, focused: bool) {
        if focused && self.focus.get() < 0 && self.row_count() > 0 {
            let top = self.index_at(self.scroll.get());
            self.focus.set(if top >= 0 { top } else { 0 });
        }
        self.kit.invalidate();
    }

    fn activates_on_keys(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Line(String, bool);

    impl ListRow for Line {
        fn key(&self) -> &str {
            &self.0
        }
        fn logical_height(&self) -> i32 {
            44
        }
        fn selectable(&self) -> bool {
            self.1
        }
        fn accessible_name(&self) -> String {
            self.0.clone()
        }
        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    fn rows(keys: &[&str]) -> Vec<Row> {
        keys.iter().map(|key| Rc::new(Line(key.to_string(), !key.starts_with("group"))) as Row).collect()
    }

    #[test]
    fn the_selection_follows_the_rows_by_their_keys() {
        theme::set_dpi_override(Some(96));
        let list = VirtualList::new();
        let changes = Rc::new(Cell::new(0));
        let count = changes.clone();
        list.on_selection_changed.set(move || count.set(count.get() + 1));
        let selected = || list.selected_rows().iter().map(|r| r.key().to_string()).collect::<Vec<_>>();

        list.set_rows(rows(&["group:a", "1", "2", "group:b", "3"]));
        list.select_range(0, 4);
        assert_eq!((selected(), list.selected_count()), (vec!["1".into(), "2".into(), "3".into()], 3), "headers are not selected");
        // A refresh brings new rows for the same events, in another order, and one is gone.
        list.set_rows(rows(&["group:a", "4", "3", "1"]));
        assert_eq!((selected(), list.selected_count(), changes.get()), (vec!["3".into(), "1".into()], 2, 1));
        list.set_rows(rows(&["1", "3", "5"]));
        assert_eq!(changes.get(), 1, "all of them are still there");
        list.toggle_selection(0);
        list.toggle_selection(2);
        assert_eq!(selected(), ["3", "5"]);
        list.select_only(0);
        assert!(selected() == ["1"] && list.is_selected(&rows(&["1"])[0]));
        list.clear_selection();
        assert_eq!((list.selected_count(), changes.get()), (0, 5));
    }
}

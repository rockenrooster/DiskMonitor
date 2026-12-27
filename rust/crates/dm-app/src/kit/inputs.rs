//! Text box and search box, drop-down and its list (subplan 02, Inputs).

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{CreateSolidBrush, DeleteObject, HBRUSH, SetBkColor, SetTextColor};
use windows_sys::Win32::UI::Controls::{WM_MOUSELEAVE};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use super::buttons::{Handler, client_rect};
use super::control::{self, Kit, KitControl, preview};
use super::lists;
use super::popups::{self, Popup, PopupContent};
use crate::ui::draw;
use crate::ui::gdip::{Graphics, RectF};
use crate::ui::icons::IconName;
use crate::ui::native;
use crate::ui::theme::{self, FontRole};
use crate::ui::win;
use dm_core::win::to_wide;

fn rectf(r: RECT) -> RectF {
    RectF::new(r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32)
}

// --- text box -----------------------------------------------------------------------------------------

/// A text box: 32 px, radius 4, a borderless native EDIT inside a painted frame. Hover shows a
/// StrokeStrong border, focus a 2 px Accent border. The placeholder (Text3) is painted by the frame.
/// The search variant adds the search icon at +10, text at +34 and, while it has text, a clear icon
/// 10 px from the right; it filters after 200 ms without typing, and Esc clears.
pub struct TextBox {
    kit: Kit,
    edit: Cell<HWND>,
    search: bool,
    hovered: Cell<bool>,
    inset: Cell<bool>,
    placeholder: RefCell<String>,
    /// A screen reader asked about the EDIT, so its name is attached.
    annotated: Cell<bool>,
    brush: Cell<(HBRUSH, u32)>,
    debounce: Cell<usize>,
    /// Raised on every change of the text.
    pub on_text_changed: Handler,
    /// Search boxes: raised 200 ms after the last keystroke, and at once when cleared.
    pub on_search_changed: Handler,
    /// Search boxes: Esc on an empty box (the owner may close it).
    pub on_dismissed: Handler,
    /// Enter in the box.
    pub on_enter: Handler,
}

impl TextBox {
    pub fn new(search: bool) -> Rc<TextBox> {
        let text_box = Rc::new(TextBox {
            kit: Kit::new(),
            edit: Cell::new(std::ptr::null_mut()),
            search,
            hovered: Cell::new(false),
            inset: Cell::new(false),
            placeholder: RefCell::new(String::new()),
            annotated: Cell::new(false),
            brush: Cell::new((std::ptr::null_mut(), 0)),
            debounce: Cell::new(0),
            on_text_changed: Handler::default(),
            on_search_changed: Handler::default(),
            on_dismissed: Handler::default(),
            on_enter: Handler::default(),
        });
        text_box.kit.set_focus_on_click(true);
        text_box
    }

    /// Creates the frame and its native EDIT.
    pub fn create(self: &Rc<Self>, parent: HWND, x: i32, y: i32, width: i32, height: i32) {
        control::create(self, parent, x, y, width, height);
        let edit = unsafe {
            CreateWindowExW(
                0,
                to_wide("EDIT").as_ptr(),
                std::ptr::null(),
                WS_CHILD | WS_TABSTOP | ES_AUTOHSCROLL as u32,
                0,
                0,
                0,
                0,
                self.kit.hwnd(),
                std::ptr::null_mut(),
                win::instance(),
                std::ptr::null(),
            )
        };
        self.edit.set(edit);
        let weak = Box::into_raw(Box::new(Rc::downgrade(self)));
        unsafe { SetWindowSubclass(edit, Some(edit_proc), 1, weak as usize) };
        self.apply_font();
        self.apply_theme();
        self.on_layout();
        self.sync_edit_visibility();
    }

    pub fn edit(&self) -> HWND {
        self.edit.get()
    }

    pub fn text(&self) -> String {
        let edit = self.edit.get();
        if edit.is_null() {
            return String::new();
        }
        let length = unsafe { GetWindowTextLengthW(edit) };
        let mut buffer = vec![0u16; length as usize + 1];
        unsafe { GetWindowTextW(edit, buffer.as_mut_ptr(), buffer.len() as i32) };
        String::from_utf16_lossy(&buffer[..length as usize])
    }

    pub fn text_length(&self) -> i32 {
        unsafe { GetWindowTextLengthW(self.edit.get()) }
    }

    pub fn set_text(&self, text: &str) {
        unsafe { SetWindowTextW(self.edit.get(), to_wide(text).as_ptr()) };
        self.sync_edit_visibility();
    }

    pub fn set_placeholder(&self, text: &str) {
        *self.placeholder.borrow_mut() = text.to_string();
        self.annotate_edit();
        self.kit.invalidate();
    }

    /// Screen readers name the edit by the box's accessible name, or its placeholder.
    fn annotate_edit(&self) {
        if !self.annotated.get() {
            return;
        }
        let name = self.kit.accessible_name();
        let name = if name.is_empty() { self.placeholder.borrow().clone() } else { name };
        crate::ui::access::annotate(self.edit.get(), crate::ui::access::role::TEXT, &name, None, None, false, true);
    }

    /// Inside a card or dialog the box is filled with Bg instead of Surface.
    pub fn set_inset(&self, inset: bool) {
        self.inset.set(inset);
        self.apply_theme();
    }

    fn text_inset(&self) -> i32 {
        self.kit.s(if self.search { 34 } else { 10 })
    }

    fn trailing_space(&self) -> i32 {
        self.kit.s(if self.search { 36 } else { 10 })
    }

    fn has_focus(&self) -> bool {
        win::has_focus(self.edit.get()) || self.kit.preview() & preview::FOCUS != 0
    }

    fn fill(&self) -> crate::ui::gdip::Color {
        let t = self.kit.t();
        if self.inset.get() { t.bg } else { t.surface }
    }

    /// Native leftovers (the EDIT's colours and scroll internals) follow the theme.
    pub fn apply_theme(&self) {
        let fill = self.fill();
        let (old, _) = self.brush.get();
        if !old.is_null() {
            unsafe { DeleteObject(old) };
        }
        self.brush.set((unsafe { CreateSolidBrush(fill.colorref()) }, fill.colorref()));
        let edit = self.edit.get();
        if !edit.is_null() {
            native::apply_native_theme(edit, self.kit.t().is_dark);
            win::invalidate(edit);
        }
        self.kit.invalidate();
    }

    fn apply_font(&self) {
        let font = self.kit.font(FontRole::Body);
        unsafe {
            SendMessageW(self.edit.get(), WM_SETFONT, font.hfont as usize, 1);
            // No inner margins: the frame's inset places the text (as the C# box had).
            SendMessageW(self.edit.get(), windows_sys::Win32::UI::Controls::EM_SETMARGINS, (EC_LEFTMARGIN | EC_RIGHTMARGIN) as usize, 0);
        }
    }

    pub fn focus(&self) {
        win::set_visible(self.edit.get(), true);
        win::focus(self.edit.get());
    }

    pub fn clear(&self) {
        self.set_text("");
        if self.debounce.get() != 0 {
            win::kill_timer(self.debounce.replace(0));
        }
        self.on_search_changed.fire();
    }

    /// The EDIT hides while the placeholder shows, so the frame's painted placeholder is visible.
    fn sync_edit_visibility(&self) {
        let edit = self.edit.get();
        let show_placeholder = self.text_length() == 0 && !win::has_focus(edit) && !self.placeholder.borrow().is_empty();
        win::set_visible(edit, !show_placeholder || self.kit.preview() != preview::NONE);
        // Tab does not reach a hidden EDIT: the frame stands in for it, and passes the focus on.
        self.kit.set_tab_stop(show_placeholder);
        self.kit.invalidate();
    }

    fn set_hover(&self, value: bool) {
        if self.hovered.replace(value) != value {
            self.kit.invalidate();
        }
    }

    fn on_inner_text_changed(self: &Rc<Self>) {
        self.kit.invalidate();
        self.on_text_changed.fire();
        if self.search {
            if self.debounce.get() != 0 {
                win::kill_timer(self.debounce.get());
            }
            let weak = Rc::downgrade(self);
            self.debounce.set(win::set_timer(200, false, move || {
                if let Some(text_box) = weak.upgrade() {
                    text_box.debounce.set(0);
                    text_box.on_search_changed.fire();
                }
            }));
        }
    }

    /// Keys the EDIT received; true when handled here.
    fn on_inner_key_down(&self, vk: u32) -> bool {
        if vk == VK_RETURN as u32 && self.on_enter.is_set() {
            self.on_enter.fire();
            return true;
        }
        if self.search && vk == VK_ESCAPE as u32 {
            if self.text_length() > 0 {
                self.clear();
            } else {
                self.on_dismissed.fire();
            }
            return true;
        }
        false
    }

    /// Paints the frame of a text box.
    pub fn paint_frame(g: &mut Graphics, r: RECT, focus: bool, hover: bool, disabled: bool, inset: bool, dpi: u32) {
        let t = theme::tokens();
        let s = dpi as f32 / 96.0;
        let bx = rectf(r);
        draw::fill_rounded(g, bx, 4.0 * s, if inset { t.bg } else { t.surface });
        if focus && !disabled {
            draw::stroke_rounded(g, bx, 4.0 * s, t.accent, 2.0 * s);
        } else {
            let color = if t.is_high_contrast && hover {
                t.accent
            } else if hover && !disabled {
                t.stroke_strong
            } else {
                t.stroke
            };
            draw::stroke_rounded(g, bx, 4.0 * s, color, if t.is_high_contrast && hover { 2.0 * s } else { s });
        }
    }
}

unsafe extern "system" fn edit_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM, _id: usize, data: usize) -> LRESULT {
    let weak = unsafe { &*(data as *const Weak<TextBox>) };
    let owner = weak.upgrade();
    match msg {
        WM_KEYDOWN => {
            if let Some(owner) = &owner
                && owner.on_inner_key_down(wparam as u32)
            {
                return 0;
            }
        }
        WM_GETOBJECT => {
            if let Some(owner) = &owner
                && !owner.annotated.replace(true)
            {
                owner.annotate_edit();
            }
        }
        WM_CHAR if wparam == 0x1B || (wparam == 0x0D && owner.as_ref().is_some_and(|o| o.on_enter.is_set())) => return 0,
        WM_SETFOCUS | WM_KILLFOCUS => {
            let result = unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
            if let Some(owner) = &owner {
                owner.sync_edit_visibility();
                owner.kit.invalidate_ring();
            }
            return result;
        }
        WM_MOUSEMOVE => {
            if let Some(owner) = &owner {
                owner.set_hover(true);
                let mut track = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                unsafe { TrackMouseEvent(&mut track) };
            }
        }
        WM_MOUSELEAVE => {
            if let Some(owner) = &owner {
                let (sx, sy) = win::cursor_pos();
                let (x, y) = win::screen_to_client(owner.kit.hwnd(), sx, sy);
                owner.set_hover(owner.kit.client().contains(x as f32, y as f32));
            }
        }
        WM_NCDESTROY => unsafe {
            RemoveWindowSubclass(hwnd, Some(edit_proc), 1);
            drop(Box::from_raw(data as *mut Weak<TextBox>));
        },
        _ => {}
    }
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

impl KitControl for TextBox {
    fn kit(&self) -> &Kit {
        &self.kit
    }

    fn message(&self, _hwnd: HWND, msg: u32, wparam: WPARAM, _lparam: LPARAM) -> Option<LRESULT> {
        match msg {
            crate::shell::WM_APP_THEME => {
                self.apply_theme();
                None
            }
            super::control::WM_APP_ACCESS => {
                self.annotate_edit();
                None
            }
            WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC => {
                let t = self.kit.t();
                let dc = wparam as windows_sys::Win32::Graphics::Gdi::HDC;
                let color = if self.kit.enabled() { t.text } else { t.text_disabled };
                unsafe {
                    SetTextColor(dc, color.colorref());
                    SetBkColor(dc, self.fill().colorref());
                }
                Some(self.brush.get().0 as LRESULT)
            }
            _ => None,
        }
    }

    fn on_layout(&self) {
        let edit = self.edit.get();
        if edit.is_null() {
            return;
        }
        let left = self.text_inset();
        let height = self.kit.font(FontRole::Body).height;
        let (w, h) = (self.kit.width(), self.kit.height());
        win::set_bounds(edit, left, (h - height) / 2, (w - left - self.trailing_space()).max(1), height);
    }

    fn on_focus_changed(&self, focused: bool) {
        if focused {
            self.focus();
        }
    }

    fn on_mouse_move(&self, x: i32, _y: i32) {
        self.set_hover(true);
        let _ = x;
    }

    fn on_mouse_leave(&self) {
        let (sx, sy) = win::cursor_pos();
        let (x, y) = win::screen_to_client(self.kit.hwnd(), sx, sy);
        let b = win::bounds(self.edit.get());
        let over_edit = x >= b.left && x < b.right && y >= b.top && y < b.bottom;
        self.set_hover(self.kit.client().contains(x as f32, y as f32) && over_edit);
    }

    fn on_mouse_down(&self, _x: i32, _y: i32) {
        self.focus();
    }

    fn on_mouse_up(&self, x: i32, _y: i32) {
        if self.search && self.text_length() > 0 && x >= self.kit.width() - self.kit.s(36) {
            self.clear();
            self.focus();
        }
    }

    fn cursor(&self, x: i32, _y: i32) -> Option<windows_sys::core::PCWSTR> {
        if self.search && self.text_length() > 0 && x >= self.kit.width() - self.kit.s(36) { None } else { Some(IDC_IBEAM) }
    }

    fn paint(&self, g: &mut Graphics) {
        let focus = self.has_focus();
        let p = self.kit.preview();
        let hover = (self.hovered.get() || p & preview::HOVER != 0) && self.kit.enabled();
        let disabled = !self.kit.enabled() || p & preview::DISABLED != 0;
        let dpi = self.kit.dpi();
        TextBox::paint_frame(g, client_rect(&self.kit), focus, hover, disabled, self.inset.get(), dpi);
        let show_placeholder = self.text_length() == 0 && !win::has_focus(self.edit.get()) && !self.placeholder.borrow().is_empty();
        if show_placeholder {
            let inset = self.text_inset();
            draw::text_max(g, &self.placeholder.borrow(), &self.kit.font(FontRole::Body), inset as f32, self.kit.height() as f32 / 2.0, self.kit.t().text3, self.kit.width() - inset - self.trailing_space());
        }
        if self.search {
            let t = self.kit.t();
            let (w, h) = (self.kit.width() as f32, self.kit.height() as f32);
            draw::icon(g, IconName::Search, self.kit.s(10) as f32, (h - self.kit.s(16) as f32) / 2.0, 16, dpi, if disabled { t.text_disabled } else { t.text3 });
            if self.text_length() > 0 || p & preview::FOCUS != 0 {
                draw::icon(g, IconName::Close, w - self.kit.s(26) as f32, (h - self.kit.s(16) as f32) / 2.0, 16, dpi, t.text2);
            }
        }
    }

    fn on_destroy(&self) {
        let (brush, _) = self.brush.replace((std::ptr::null_mut(), 0));
        if !brush.is_null() {
            unsafe { DeleteObject(brush) };
        }
        if self.debounce.get() != 0 {
            win::kill_timer(self.debounce.replace(0));
        }
    }
}

/// Text changes arrive as EN_CHANGE at the frame; this hook gives them the box's own Rc.
pub fn wire_text_changes(text_box: &Rc<TextBox>) {
    let weak = Rc::downgrade(text_box);
    let frame = text_box.kit.hwnd();
    unsafe { SetWindowSubclass(frame, Some(frame_proc), 2, Box::into_raw(Box::new(weak)) as usize) };
}

unsafe extern "system" fn frame_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM, _id: usize, data: usize) -> LRESULT {
    if msg == WM_COMMAND && (wparam >> 16) as u32 == EN_CHANGE {
        let weak = unsafe { &*(data as *const Weak<TextBox>) };
        if let Some(owner) = weak.upgrade() {
            owner.on_inner_text_changed();
        }
        return 0;
    }
    if msg == WM_NCDESTROY {
        unsafe {
            RemoveWindowSubclass(hwnd, Some(frame_proc), 2);
            drop(Box::from_raw(data as *mut Weak<TextBox>));
        }
    }
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

/// Creates a text box (or search box) with all of its wiring.
pub fn create_text_box(text_box: &Rc<TextBox>, parent: HWND, x: i32, y: i32, width: i32, height: i32) {
    text_box.create(parent, x, y, width, height);
    wire_text_changes(text_box);
}

// --- drop-down ----------------------------------------------------------------------------------------

/// The drop-down: 32 px (compact 28), padding 12, Body label, a 16 px chevron whose left edge is
/// 26 px from the right; coloured as a secondary button. A value other than the default shows an
/// Accent border.
pub struct DropDown {
    kit: Kit,
    items: RefCell<Vec<String>>,
    selected: Cell<usize>,
    open: Cell<bool>,
    pub default_index: Cell<usize>,
    /// Accent border while the selection differs from the default (filters); settings turn it off.
    pub mark_changed: Cell<bool>,
    /// Formats the label from the selected item, for example "Group: {value}".
    pub label_format: RefCell<Option<Rc<dyn Fn(&str) -> String>>>,
    pub compact: Cell<bool>,
    pub inset: Cell<bool>,
    pub on_selection_changed: Handler,
    weak_self: RefCell<Weak<DropDown>>,
}

impl DropDown {
    pub fn new() -> Rc<DropDown> {
        let drop_down = Rc::new(DropDown {
            kit: Kit::interactive(),
            items: RefCell::new(Vec::new()),
            selected: Cell::new(0),
            open: Cell::new(false),
            default_index: Cell::new(0),
            mark_changed: Cell::new(true),
            label_format: RefCell::new(None),
            compact: Cell::new(false),
            inset: Cell::new(false),
            on_selection_changed: Handler::default(),
            weak_self: RefCell::new(Weak::new()),
        });
        *drop_down.weak_self.borrow_mut() = Rc::downgrade(&drop_down);
        drop_down
    }

    pub fn items(&self) -> Vec<String> {
        self.items.borrow().clone()
    }

    pub fn selected_index(&self) -> usize {
        self.selected.get()
    }

    pub fn set_selected_index(&self, value: usize) {
        let count = self.items.borrow().len();
        let clamped = if count == 0 { 0 } else { value.min(count - 1) };
        if clamped != self.selected.get() {
            self.selected.set(clamped);
            self.kit.notify_access(false);
            self.kit.invalidate();
            // The width follows the label.
            self.kit.request_parent_layout();
        }
    }

    pub fn label(&self) -> String {
        let items = self.items.borrow();
        if items.is_empty() {
            return String::new();
        }
        let item = &items[self.selected.get().min(items.len() - 1)];
        match self.label_format.borrow().as_ref() {
            Some(format) => format(item),
            None => item.clone(),
        }
    }

    pub fn set_items(&self, items: Vec<String>, selected: usize) {
        let count = items.len();
        *self.items.borrow_mut() = items;
        self.selected.set(selected.min(count.saturating_sub(1)));
        self.kit.invalidate();
        self.kit.request_parent_layout();
    }

    pub fn preferred_width(&self, minimum: i32) -> i32 {
        minimum.max(draw::text_width(&self.label(), &self.kit.font(FontRole::Body)) + self.kit.s(12 + 8 + 26))
    }

    fn choose(&self, index: usize) {
        if index != self.selected.get() {
            self.set_selected_index(index);
            self.on_selection_changed.fire();
        }
    }

    pub fn open_list(&self) {
        let items = self.items.borrow().clone();
        if items.is_empty() || self.open.get() {
            return;
        }
        self.open.set(true);
        self.kit.invalidate();
        let dpi = win::dpi(self.kit.hwnd());
        let width = self.kit.width().max(self.kit.s(120));
        let list = DropDownList::new(items, self.selected.get(), width, dpi);
        let owner = self.weak_self.borrow().clone();
        {
            let owner = owner.clone();
            *list.chosen.borrow_mut() = Some(Rc::new(move |index| {
                if let Some(owner) = owner.upgrade() {
                    owner.choose(index);
                }
            }));
        }
        *list.closed.borrow_mut() = Some(Rc::new(move || {
            if let Some(owner) = owner.upgrade() {
                owner.open.set(false);
                owner.kit.invalidate();
                owner.kit.focus();
            }
        }));
        let (x, y) = win::client_to_screen(self.kit.hwnd(), 0, self.kit.height() + self.kit.s(4));
        let (_, top) = win::client_to_screen(self.kit.hwnd(), 0, 0);
        list.open(x, y, top, win::root(self.kit.hwnd()));
    }
}

#[allow(clippy::too_many_arguments)]
pub fn render_drop_down(g: &mut Graphics, r: RECT, label: &str, hover: bool, open: bool, disabled: bool, focus: bool, changed: bool, inset: bool, dpi: u32) {
    let t = theme::tokens();
    let s = dpi as f32 / 96.0;
    let bx = rectf(r);
    let fill = if disabled {
        t.bg
    } else if open {
        t.pressed
    } else if hover {
        t.hover
    } else if inset {
        t.bg
    } else {
        t.surface
    };
    let border = if disabled {
        t.stroke
    } else if open || changed {
        t.accent
    } else if hover {
        t.stroke_strong
    } else {
        t.stroke
    };
    draw::fill_rounded(g, bx, 4.0 * s, fill);
    draw::stroke_rounded(g, bx, 4.0 * s, border, if t.is_high_contrast && hover { 2.0 * s } else { s });
    let text = if disabled { t.text_disabled } else { t.text };
    draw::text_max(g, label, &theme::font(FontRole::Body, dpi), bx.x + 12.0 * s, bx.y + bx.h / 2.0, text, (bx.w - 12.0 * s - 30.0 * s) as i32);
    draw::icon(g, IconName::ChevronDown, bx.right() - 26.0 * s, bx.y + (bx.h - 16.0 * s) / 2.0, 16, dpi, if disabled { t.text_disabled } else { t.text2 });
    if focus {
        draw::focus_ring(g, bx, 4.0 * s, dpi);
    }
}

impl KitControl for DropDown {
    fn accessible_role(&self) -> Option<u32> {
        Some(crate::ui::access::role::COMBO_BOX)
    }

    fn accessible_value(&self) -> Option<String> {
        Some(self.label())
    }

    fn kit(&self) -> &Kit {
        &self.kit
    }

    fn paint(&self, g: &mut Graphics) {
        let changed = self.mark_changed.get() && self.selected.get() != self.default_index.get();
        render_drop_down(
            g,
            client_rect(&self.kit),
            &self.label(),
            self.kit.show_hover(),
            self.open.get() || self.kit.show_pressed(),
            self.kit.show_disabled(),
            false,
            changed,
            self.inset.get(),
            self.kit.dpi(),
        );
    }

    fn on_click(&self) {
        self.open_list();
    }

    fn on_key_down(&self, vk: u32) -> bool {
        let alt = unsafe { GetKeyState(VK_MENU as i32) } < 0;
        if vk == VK_DOWN as u32 && alt {
            self.open_list();
            return true;
        }
        let count = self.items.borrow().len();
        if (vk == VK_UP as u32 || vk == VK_DOWN as u32) && count > 0 {
            let current = self.selected.get() as i64;
            let next = (current + if vk == VK_DOWN as u32 { 1 } else { -1 }).clamp(0, count as i64 - 1);
            self.choose(next as usize);
            return true;
        }
        false
    }
}

/// The rows of a drop-down list that show at a time: at most ten, the others by scrolling. In device
/// pixels.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Rows {
    count: usize,
    shown: usize,
    height: f32,
}

impl Rows {
    const MOST: usize = 10;
    const FEWEST: usize = 3;

    /// As many of `count` rows as fit below the box, or above it when more fit there (then `true`). The
    /// room is what the rows can take of the screen.
    fn fitting(count: usize, below: i32, above: i32, height: f32) -> (Rows, bool) {
        let wanted = count.min(Self::MOST);
        let fit = |room: i32| (room.max(0) as f32 / height) as usize;
        let up = fit(below) < wanted && fit(above) > fit(below);
        let shown = wanted.min(fit(if up { above } else { below }).max(Self::FEWEST));
        (Rows { count, shown, height }, up)
    }

    fn viewport(&self) -> f32 {
        self.shown as f32 * self.height
    }

    fn content(&self) -> f32 {
        self.count as f32 * self.height
    }

    fn scroll(&self) -> bool {
        self.count > self.shown
    }

    fn clamp(&self, offset: f32) -> f32 {
        offset.clamp(0.0, self.content() - self.viewport())
    }

    /// The offset that shows a row in the middle.
    fn centred(&self, index: usize) -> f32 {
        self.clamp((index as f32 - (self.shown / 2) as f32) * self.height)
    }

    /// The offset nearest to `offset` that shows the whole row.
    fn revealing(&self, index: usize, offset: f32) -> f32 {
        let top = index as f32 * self.height;
        self.clamp(offset.min(top).max(top + self.height - self.viewport()))
    }
}

/// The drop-down list: opens 4 px below, Raised, Stroke, radius 8, shadow, 4 px padding, 32 px
/// items. The current item is Selected with an Accent bar, BodyStrong and a check. Type-ahead selects.
pub struct DropDownList {
    popup: Popup,
    items: Vec<String>,
    width: i32,
    current: Cell<usize>,
    /// The highlighted item, by the pointer or the keyboard.
    hover: Cell<i32>,
    rows: Cell<Rows>,
    scroll: Cell<f32>,
    bar_hover: Cell<bool>,
    /// Where the thumb was grabbed: the pointer's y and the scroll offset then.
    drag: Cell<Option<(i32, f32)>>,
    typed: RefCell<String>,
    typed_at: Cell<u64>,
    closing: Cell<bool>,
    pub chosen: RefCell<Option<Rc<dyn Fn(usize)>>>,
    pub closed: RefCell<Option<Rc<dyn Fn()>>>,
}

impl DropDownList {
    pub fn new(items: Vec<String>, current: usize, width: i32, dpi: u32) -> Rc<DropDownList> {
        let height = theme::sf(dpi, 32.0);
        let list = Rc::new(DropDownList {
            popup: Popup::new(true, false),
            rows: Cell::new(Rows { count: items.len(), shown: items.len().min(Rows::MOST), height }),
            items,
            width,
            current: Cell::new(current),
            hover: Cell::new(-1),
            scroll: Cell::new(0.0),
            bar_hover: Cell::new(false),
            drag: Cell::new(None),
            typed: RefCell::new(String::new()),
            typed_at: Cell::new(0),
            closing: Cell::new(false),
            chosen: RefCell::new(None),
            closed: RefCell::new(None),
        });
        list.popup.dpi.set(dpi);
        list
    }

    /// Opens below the owner, or above it when more rows fit there; `owner_top` is the owner's top edge.
    pub fn open(self: &Rc<Self>, x: i32, y: i32, owner_top: i32, owner: HWND) {
        popups::create_popup(self, owner);
        let screen = popups::work_area(x, y);
        let padding = self.popup.s(8);
        let above = owner_top - self.popup.s(4);
        let (rows, up) = Rows::fitting(self.items.len(), screen.bottom - y - padding, above - screen.top - padding, self.rows.get().height);
        self.rows.set(rows);
        self.scroll.set(rows.centred(self.current.get()));
        let y = if up { above - self.surface_size().1 } else { y };
        popups::set_surface_location(self.as_ref(), x, y);
        popups::show(self.as_ref());
        unsafe { SetForegroundWindow(self.popup.hwnd()) };
        win::focus(self.popup.hwnd());
    }

    fn scale(&self) -> f32 {
        self.popup.dpi.get() as f32 / 96.0
    }

    /// The strip at the right edge that belongs to the scroll bar.
    fn on_bar(&self, x: i32) -> bool {
        self.rows.get().scroll() && x >= self.width - self.popup.s(16)
    }

    fn index_at(&self, x: i32, y: i32) -> i32 {
        let rows = self.rows.get();
        let y = y as f32 - 4.0 * self.scale();
        if x < 0 || x >= self.width || self.on_bar(x) || y < 0.0 || y >= rows.viewport() {
            return -1;
        }
        let index = ((y + self.scroll.get()) / rows.height) as usize;
        if index < rows.count { index as i32 } else { -1 }
    }

    /// Highlights an item and brings it into view.
    fn highlight(&self, index: i32) {
        self.hover.set(index);
        self.scroll.set(self.rows.get().revealing(index.max(0) as usize, self.scroll.get()));
        self.rerender();
    }

    fn close(&self) {
        if self.closing.replace(true) {
            return;
        }
        let hwnd = self.popup.hwnd();
        let closed = self.closed.borrow().clone();
        if let Some(closed) = closed {
            closed();
        }
        win::destroy(hwnd);
    }

    fn choose(&self, index: usize) {
        self.current.set(index);
        let chosen = self.chosen.borrow().clone();
        if let Some(chosen) = chosen {
            chosen(index);
        }
        self.close();
    }

    fn rerender(&self) {
        popups::render(self);
    }
}

impl PopupContent for DropDownList {
    fn popup(&self) -> &Popup {
        &self.popup
    }

    fn surface_size(&self) -> (i32, i32) {
        (self.width, self.popup.s(8) + self.rows.get().shown as i32 * self.popup.s(32))
    }

    fn paint_surface(&self, g: &mut Graphics, width: i32, height: i32) {
        let t = theme::tokens();
        let dpi = self.popup.dpi.get();
        let s = self.scale();
        let rows = self.rows.get();
        let offset = self.scroll.get().round();
        let (w, h) = (width as f32, height as f32);
        if rows.scroll() {
            g.set_clip(RectF::new(0.0, 4.0 * s, w, h - 8.0 * s));
        }
        for (i, label) in self.items.iter().enumerate() {
            let item = RectF::new(4.0 * s, 4.0 * s + i as f32 * rows.height - offset, w - 8.0 * s, rows.height);
            if !g.shows(item) {
                continue;
            }
            let selected = i == self.current.get();
            if selected {
                draw::fill_rounded(g, item, 4.0 * s, t.selected);
                draw::fill_rounded(g, RectF::new(item.x, item.y + 8.0 * s, 3.0 * s, 16.0 * s), 1.5 * s, t.accent);
                draw::icon(g, IconName::Check, w - 30.0 * s, item.y + 8.0 * s, 16, dpi, t.on_selected);
            } else if i as i32 == self.hover.get() {
                draw::fill_rounded(g, item, 4.0 * s, t.hover);
                draw::fill_rounded(g, RectF::new(item.x, item.y + 8.0 * s, 3.0 * s, 16.0 * s), 1.5 * s, t.stroke_strong);
            }
            let font = theme::font(if selected { FontRole::BodyStrong } else { FontRole::Body }, dpi);
            draw::text_max(g, label, &font, item.x + 12.0 * s, item.y + 16.0 * s, if selected { t.on_selected } else { t.text }, (item.w - 46.0 * s) as i32);
        }
        if rows.scroll() {
            g.reset_clip();
            let wide = self.bar_hover.get() || self.drag.get().is_some();
            lists::scrollbar(g, RectF::new(0.0, 0.0, w, h), rows.viewport(), rows.content(), offset, wide, dpi);
        }
    }

    fn on_mouse_move(&self, x: i32, y: i32) {
        let rows = self.rows.get();
        if let Some((from, offset)) = self.drag.get() {
            let track = RectF::new(0.0, 0.0, self.width as f32, self.surface_size().1 as f32);
            let thumb = lists::scroll_thumb(track, rows.viewport(), rows.content(), offset, true, self.popup.dpi.get());
            let way = track.h - 8.0 * self.scale() - thumb.h;
            let moved = if way > 0.0 { (y - from) as f32 * (rows.content() - rows.viewport()) / way } else { 0.0 };
            if self.scroll.replace(rows.clamp(offset + moved)) != self.scroll.get() {
                self.rerender();
            }
            return;
        }
        let index = self.index_at(x, y);
        let bar = self.on_bar(x);
        if (self.hover.replace(index), self.bar_hover.replace(bar)) != (index, bar) {
            self.rerender();
        }
    }

    fn on_mouse_down(&self, x: i32, y: i32) {
        if self.on_bar(x) {
            win::capture(self.popup.hwnd());
            self.drag.set(Some((y, self.scroll.get())));
        }
    }

    fn on_mouse_up(&self, x: i32, y: i32) {
        if self.drag.take().is_some() {
            win::release_capture();
            self.on_mouse_move(x, y);
            self.rerender();
            return;
        }
        let index = self.index_at(x, y);
        if index >= 0 {
            self.choose(index as usize);
        }
    }

    fn on_mouse_leave(&self) {
        if self.bar_hover.replace(false) {
            self.rerender();
        }
    }

    fn on_mouse_wheel(&self, delta: i32, x: i32, y: i32) {
        let rows = self.rows.get();
        if rows.scroll() && self.drag.get().is_none() {
            let line = rows.height as i32;
            self.scroll.set(rows.clamp(self.scroll.get() - win::wheel_distance(delta, line, rows.viewport() as i32)));
            self.hover.set(self.index_at(x, y));
            self.rerender();
        }
    }

    fn on_deactivate(&self) {
        // Closing during deactivation re-enters window management: do it right after.
        let hwnd = self.popup.hwnd() as usize;
        let closed = self.closed.borrow().clone();
        if self.closing.replace(true) {
            return;
        }
        win::defer(move || {
            if let Some(closed) = closed {
                closed();
            }
            win::destroy(hwnd as HWND);
        });
    }

    fn on_key_down(&self, vk: u32) -> bool {
        let last = self.items.len() as i32 - 1;
        let page = self.rows.get().shown as i32;
        let base = if self.hover.get() >= 0 { self.hover.get() } else { self.current.get() as i32 };
        match vk as u16 {
            VK_ESCAPE => self.close(),
            VK_RETURN | VK_SPACE => self.choose(base.max(0) as usize),
            VK_UP => self.highlight((base - 1).max(0)),
            VK_DOWN => self.highlight((base + 1).min(last)),
            VK_PRIOR => self.highlight((base - page).max(0)),
            VK_NEXT => self.highlight((base + page).min(last)),
            VK_HOME => self.highlight(0),
            VK_END => self.highlight(last),
            _ => return false,
        }
        true
    }

    fn on_char(&self, ch: u32) -> bool {
        let Some(c) = char::from_u32(ch).filter(|c| !c.is_control()) else {
            return false;
        };
        let now = win::now_ms();
        if now - self.typed_at.get() > 1000 {
            *self.typed.borrow_mut() = c.to_string();
        } else {
            self.typed.borrow_mut().push(c);
        }
        self.typed_at.set(now);
        let typed = self.typed.borrow().to_lowercase();
        if let Some(index) = self.items.iter().position(|item| item.to_lowercase().starts_with(&typed)) {
            self.highlight(index as i32);
        }
        true
    }
}

/// A read-only multi-line text view: a native EDIT on a kit control that gives it the theme's
/// colours (the self-check output). Lines do not wrap; both scroll bars show.
pub struct TextView {
    kit: Kit,
    edit: Cell<HWND>,
    brush: Cell<HBRUSH>,
    font: RefCell<Option<Rc<crate::ui::text::Font>>>,
    background: Cell<super::control::Backdrop>,
}

impl TextView {
    pub fn new(background: super::control::Backdrop) -> Rc<TextView> {
        Rc::new(TextView { kit: Kit::new(), edit: Cell::new(std::ptr::null_mut()), brush: Cell::new(std::ptr::null_mut()), font: RefCell::new(None), background: Cell::new(background) })
    }

    /// Creates the view under `parent` with its text, and returns the view's window.
    pub fn create(self: &Rc<Self>, parent: HWND, text: &str) -> HWND {
        self.kit.set_backdrop(self.background.get());
        let hwnd = control::create(self, parent, 0, 0, 0, 0);
        let style = WS_CHILD | WS_VISIBLE | WS_VSCROLL | WS_HSCROLL | (ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL | ES_AUTOHSCROLL) as u32;
        let edit = unsafe { CreateWindowExW(0, to_wide("EDIT").as_ptr(), std::ptr::null(), style, 0, 0, 0, 0, hwnd, std::ptr::null_mut(), win::instance(), std::ptr::null()) };
        self.edit.set(edit);
        let font = self.kit.font(FontRole::Mono);
        unsafe { SendMessageW(edit, WM_SETFONT, font.hfont as usize, 1) };
        *self.font.borrow_mut() = Some(font);
        self.apply_theme();
        win::set_title(edit, text);
        hwnd
    }

    fn apply_theme(&self) {
        let color = (self.background.get())(&self.kit.t());
        let old = self.brush.replace(unsafe { CreateSolidBrush(color.colorref()) });
        if !old.is_null() {
            unsafe { DeleteObject(old) };
        }
        native::apply_native_theme(self.edit.get(), self.kit.t().is_dark);
        win::invalidate(self.edit.get());
    }
}

impl KitControl for TextView {
    fn kit(&self) -> &Kit {
        &self.kit
    }

    fn on_layout(&self) {
        let (w, h) = (self.kit.width(), self.kit.height());
        win::set_bounds(self.edit.get(), 0, 0, w, h);
    }

    fn message(&self, _hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC if lparam as HWND == self.edit.get() => {
                let t = self.kit.t();
                let dc = wparam as windows_sys::Win32::Graphics::Gdi::HDC;
                unsafe {
                    SetTextColor(dc, t.text.colorref());
                    SetBkColor(dc, (self.background.get())(&t).colorref());
                }
                Some(self.brush.get() as LRESULT)
            }
            crate::shell::WM_APP_THEME => {
                self.apply_theme();
                None
            }
            _ => None,
        }
    }

    fn on_destroy(&self) {
        let brush = self.brush.replace(std::ptr::null_mut());
        if !brush.is_null() {
            unsafe { DeleteObject(brush) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_list_shows_the_rows_that_fit() {
        let fitting = |count: usize, below: i32, above: i32| {
            let (rows, up) = Rows::fitting(count, below, above, 32.0);
            (rows.shown, up)
        };
        assert_eq!(fitting(48, 1000, 400), (10, false));
        assert_eq!((fitting(4, 128, 900), fitting(4, 127, 900)), ((4, false), (4, true)), "above when it does not fit below");
        assert_eq!((fitting(48, 200, 330), fitting(48, 200, 150)), ((10, true), (6, false)), "where more rows fit");
        assert_eq!((fitting(48, -40, 60), fitting(2, 0, 0)), ((3, true), (2, false)), "never fewer than three, if there are so many");
    }

    #[test]
    fn scrolling_keeps_the_highlighted_row_in_view() {
        let rows = Rows { count: 48, shown: 10, height: 32.0 };
        let first = |offset: f32| offset / 32.0;
        assert_eq!((first(rows.centred(20)), first(rows.centred(2)), first(rows.centred(47))), (15.0, 0.0, 38.0));
        assert_eq!((first(rows.revealing(20, 480.0)), first(rows.revealing(25, 480.0)), first(rows.revealing(14, 480.0))), (15.0, 16.0, 14.0));
        assert_eq!(first(rows.revealing(47, 0.0)), 38.0);
        assert_eq!(rows.revealing(15, 490.0), 480.0, "a row that is cut off counts as out of view");
        let short = Rows { count: 4, shown: 4, height: 32.0 };
        assert!(!short.scroll() && short.centred(3) == 0.0 && short.revealing(3, 0.0) == 0.0 && short.clamp(50.0) == 0.0);
    }
}

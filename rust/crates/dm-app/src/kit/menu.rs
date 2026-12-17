//! The kit menu: Raised, Stroke, radius 8, shadow, 4 px padding, 280 px wide; 32 px items with the
//! icon at +16, the label at +44 and the shortcut in Caption Text3 16 px from the right; 9 px
//! separators. Submenus open to the right.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, SetForegroundWindow};

use super::popups::{self, Popup, PopupContent};
use crate::ui::draw;
use crate::ui::gdip::{Graphics, RectF};
use crate::ui::icons::IconName;
use crate::ui::theme::{self, FontRole};
use crate::ui::win;

/// One menu entry. A `None` text is a separator.
#[derive(Clone, Default)]
pub struct MenuEntry {
    pub text: Option<String>,
    pub icon: Option<IconName>,
    pub shortcut: Option<String>,
    pub run: Option<Rc<dyn Fn()>>,
    pub enabled: bool,
    pub checked: bool,
    pub strong: bool,
    pub submenu: Option<Vec<MenuEntry>>,
    /// Shown when the pointer rests on the item (for example why a disabled item is disabled).
    pub tooltip: Option<String>,
}

impl MenuEntry {
    pub fn item(text: &str, run: impl Fn() + 'static) -> MenuEntry {
        MenuEntry { text: Some(text.to_string()), run: Some(Rc::new(run)), enabled: true, ..Default::default() }
    }

    pub fn separator() -> MenuEntry {
        MenuEntry { enabled: true, ..Default::default() }
    }

    pub fn is_separator(&self) -> bool {
        self.text.is_none()
    }

    pub fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn shortcut(mut self, shortcut: &str) -> Self {
        self.shortcut = Some(shortcut.to_string());
        self
    }

    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    pub fn checked(mut self, checked: bool) -> Self {
        self.checked = checked;
        self
    }

    pub fn strong(mut self, strong: bool) -> Self {
        self.strong = strong;
        self
    }

    pub fn submenu(mut self, entries: Vec<MenuEntry>) -> Self {
        self.submenu = Some(entries);
        self
    }

    pub fn tooltip(mut self, tooltip: &str) -> Self {
        self.tooltip = Some(tooltip.to_string());
        self
    }
}

pub fn measure(entries: &[MenuEntry], dpi: u32) -> (i32, i32) {
    let s = dpi as f32 / 96.0;
    let height = 8.0 * s + entries.iter().map(|e| if e.is_separator() { 9.0 * s } else { 32.0 * s }).sum::<f32>();
    ((280.0 * s).round_ties_even() as i32, height.round_ties_even() as i32)
}

/// Paints a menu surface; used by the popup and the harness.
pub fn paint_menu(g: &mut Graphics, bounds: RECT, entries: &[MenuEntry], hover: i32, dpi: u32) {
    let t = theme::tokens();
    let s = dpi as f32 / 96.0;
    let (left, right_edge) = (bounds.left as f32, bounds.right as f32);
    let mut y = bounds.top as f32 + 4.0 * s;
    let body = theme::font(FontRole::Body, dpi);
    let strong = theme::font(FontRole::BodyStrong, dpi);
    let caption = theme::font(FontRole::Caption, dpi);
    for (i, entry) in entries.iter().enumerate() {
        let Some(label) = &entry.text else {
            let line = (y + 4.0 * s).floor() + 0.5;
            draw::line(g, t.stroke, s, left + 12.0 * s, line, right_edge - 12.0 * s, line);
            y += 9.0 * s;
            continue;
        };
        let item = RectF::new(left + 4.0 * s, y, right_edge - left - 8.0 * s, 32.0 * s);
        if i as i32 == hover && entry.enabled {
            draw::fill_rounded(g, item, 4.0 * s, t.hover);
            draw::fill_rounded(g, RectF::new(item.x, item.y + 8.0 * s, 3.0 * s, 16.0 * s), 1.5 * s, if t.is_high_contrast { t.accent } else { t.stroke_strong });
        }
        let text = if entry.enabled { t.text } else { t.text_disabled };
        let center_y = y + 16.0 * s;
        if entry.checked {
            draw::icon(g, IconName::Check, left + 16.0 * s, center_y - 8.0 * s, 16, dpi, text);
        } else if let Some(icon) = entry.icon {
            draw::icon(g, icon, left + 16.0 * s, center_y - 8.0 * s, 16, dpi, if entry.enabled { t.text2 } else { t.text_disabled });
        }
        let mut right = right_edge - 16.0 * s;
        if entry.submenu.is_some() {
            draw::icon(g, IconName::ChevronRight, right - 16.0 * s, center_y - 8.0 * s, 16, dpi, text);
            right -= 24.0 * s;
        } else if let Some(shortcut) = entry.shortcut.as_deref().filter(|s| !s.is_empty()) {
            let width = draw::text_width(shortcut, &caption) as f32;
            draw::text(g, shortcut, &caption, right - width, center_y, if entry.enabled { t.text3 } else { t.text_disabled });
            right -= width + 12.0 * s;
        }
        draw::text_max(g, label, if entry.strong { &strong } else { &body }, left + 44.0 * s, center_y, text, (right - left - 44.0 * s) as i32);
        y += 32.0 * s;
    }
}

pub struct KitMenu {
    popup: Popup,
    entries: Vec<MenuEntry>,
    parent: Option<Weak<KitMenu>>,
    owner: Cell<HWND>,
    hover: Cell<i32>,
    child: RefCell<Option<Rc<KitMenu>>>,
    closing_all: Cell<bool>,
    me: RefCell<Weak<KitMenu>>,
}

thread_local! {
    // Open menus stay alive until closed.
    static OPEN: RefCell<Vec<Rc<KitMenu>>> = const { RefCell::new(Vec::new()) };
}

impl KitMenu {
    fn new(entries: Vec<MenuEntry>, dpi: u32, parent: Option<Weak<KitMenu>>) -> Rc<KitMenu> {
        let menu = Rc::new(KitMenu {
            popup: Popup::new(true, true),
            entries,
            parent,
            owner: Cell::new(std::ptr::null_mut()),
            hover: Cell::new(-1),
            child: RefCell::new(None),
            closing_all: Cell::new(false),
            me: RefCell::new(Weak::new()),
        });
        *menu.me.borrow_mut() = Rc::downgrade(&menu);
        menu.popup.dpi.set(dpi);
        menu
    }

    /// A menu that is never shown, for composing its image (the render harness).
    pub fn preview(entries: Vec<MenuEntry>, dpi: u32) -> Rc<KitMenu> {
        KitMenu::new(entries, dpi, None)
    }

    /// Shows a menu at a screen point (its top-left), kept on screen.
    pub fn show_at(entries: Vec<MenuEntry>, x: i32, y: i32, dpi: u32, owner: HWND, above: bool) -> Rc<KitMenu> {
        let menu = KitMenu::new(entries, dpi, None);
        menu.owner.set(owner);
        popups::create_popup(&menu, owner);
        menu.place(x, y, above);
        OPEN.with(|open| open.borrow_mut().push(menu.clone()));
        popups::show(menu.as_ref());
        unsafe { SetForegroundWindow(menu.popup.hwnd()) };
        win::focus(menu.popup.hwnd());
        menu
    }

    fn place(&self, x: i32, y: i32, above: bool) {
        let (w, h) = self.surface_size();
        let area = popups::work_area(x, y);
        let x = x.clamp(area.left, (area.right - w).max(area.left));
        let mut top = if above { y - h } else { y };
        if top + h > area.bottom {
            top = area.top.max(y - h);
        }
        popups::set_surface_location(self, x, area.top.max(top));
    }

    fn index_at(&self, x: i32, y: i32) -> i32 {
        let s = self.popup.dpi.get() as f32 / 96.0;
        let (w, _) = self.surface_size();
        if x < 0 || x >= w {
            return -1;
        }
        let mut top = 4.0 * s;
        for (i, entry) in self.entries.iter().enumerate() {
            let height = if entry.is_separator() { 9.0 * s } else { 32.0 * s };
            if y as f32 >= top && (y as f32) < top + height {
                return if entry.is_separator() { -1 } else { i as i32 };
            }
            top += height;
        }
        -1
    }

    fn close(&self) {
        let hwnd = self.popup.hwnd();
        popups::hide_tooltip(hwnd);
        if let Some(child) = self.child.borrow_mut().take() {
            child.close();
        }
        win::destroy(hwnd);
        let me = self.me.borrow().clone();
        OPEN.with(|open| open.borrow_mut().retain(|m| !Weak::ptr_eq(&Rc::downgrade(m), &me)));
    }

    fn close_all(&self) {
        if self.closing_all.replace(true) {
            return;
        }
        self.close();
        if let Some(parent) = self.parent.as_ref().and_then(Weak::upgrade) {
            parent.close_all();
        }
    }

    fn invoke(&self, index: usize) {
        let entry = self.entries[index].clone();
        if !entry.enabled || entry.is_separator() {
            return;
        }
        if entry.submenu.is_some() {
            self.open_submenu(index);
            if let Some(child) = self.child.borrow().as_ref() {
                win::focus(child.popup.hwnd());
            }
            return;
        }
        self.close_all();
        if let Some(run) = entry.run {
            run();
        }
    }

    fn open_submenu(&self, index: usize) {
        if let Some(child) = self.child.borrow_mut().take() {
            child.close();
        }
        let Some(entries) = self.entries[index].submenu.clone() else {
            return;
        };
        let s = self.popup.dpi.get() as f32 / 96.0;
        let mut y = 4.0 * s;
        for entry in &self.entries[..index] {
            y += if entry.is_separator() { 9.0 * s } else { 32.0 * s };
        }
        let child = KitMenu::new(entries, self.popup.dpi.get(), Some(self.me.borrow().clone()));
        child.owner.set(self.owner.get());
        popups::create_popup(&child, self.owner.get());
        let (sx, sy) = popups::surface_location(self);
        let (w, _) = self.surface_size();
        child.place(sx + w - (4.0 * s) as i32, sy + (y - 4.0 * s) as i32, false);
        OPEN.with(|open| open.borrow_mut().push(child.clone()));
        popups::show(child.as_ref());
        *self.child.borrow_mut() = Some(child);
    }

    fn move_hover(&self, direction: i32) {
        let count = self.entries.len() as i32;
        if count == 0 {
            return;
        }
        let mut index = self.hover.get();
        for _ in 0..count {
            index = (index + direction + count) % count;
            let entry = &self.entries[index as usize];
            if !entry.is_separator() && entry.enabled {
                break;
            }
        }
        self.hover.set(index);
        popups::render(self);
    }

    fn contains_active_menu(&self) -> bool {
        let active = unsafe { GetForegroundWindow() };
        let mut menu = self.child.borrow().clone();
        while let Some(current) = menu {
            if current.popup.hwnd() == active {
                return true;
            }
            menu = current.child.borrow().clone();
        }
        active == self.popup.hwnd()
    }
}

impl PopupContent for KitMenu {
    fn popup(&self) -> &Popup {
        &self.popup
    }

    fn surface_size(&self) -> (i32, i32) {
        measure(&self.entries, self.popup.dpi.get())
    }

    fn paint_surface(&self, g: &mut Graphics, width: i32, height: i32) {
        paint_menu(g, RECT { left: 0, top: 0, right: width, bottom: height }, &self.entries, self.hover.get(), self.popup.dpi.get());
    }

    fn on_mouse_move(&self, x: i32, y: i32) {
        let index = self.index_at(x, y);
        if index != self.hover.get() {
            self.hover.set(index);
            popups::hide_tooltip(self.popup.hwnd());
            popups::render(self);
            if index >= 0 && self.entries[index as usize].submenu.is_some() {
                self.open_submenu(index as usize);
            }
        }
    }

    fn on_mouse_hover(&self, _x: i32, _y: i32) {
        let hover = self.hover.get();
        if hover >= 0
            && let Some(tooltip) = &self.entries[hover as usize].tooltip
        {
            popups::show_tooltip(self.popup.hwnd(), tooltip);
        }
    }

    fn on_mouse_leave(&self) {
        popups::hide_tooltip(self.popup.hwnd());
    }

    fn on_mouse_up(&self, x: i32, y: i32) {
        let index = self.index_at(x, y);
        if index >= 0 {
            self.invoke(index as usize);
        }
    }

    fn on_deactivate(&self) {
        // A submenu taking activation must not close its parent.
        let me = self.me.borrow().clone();
        win::defer(move || {
            if let Some(menu) = me.upgrade()
                && !menu.popup.hwnd().is_null()
                && !menu.contains_active_menu()
                && menu.parent.as_ref().and_then(Weak::upgrade).is_none_or(|p| !p.contains_active_menu())
            {
                menu.close_all();
            }
        });
    }

    fn on_key_down(&self, vk: u32) -> bool {
        let parent = self.parent.as_ref().and_then(Weak::upgrade);
        match vk as u16 {
            VK_ESCAPE => match parent {
                Some(parent) => {
                    self.close();
                    win::focus(parent.popup.hwnd());
                }
                None => self.close_all(),
            },
            VK_LEFT if parent.is_some() => {
                self.close();
                if let Some(parent) = parent {
                    win::focus(parent.popup.hwnd());
                }
            }
            VK_UP => self.move_hover(-1),
            VK_DOWN => self.move_hover(1),
            VK_RIGHT => {
                let hover = self.hover.get();
                if hover >= 0 && self.entries[hover as usize].submenu.is_some() {
                    self.open_submenu(hover as usize);
                    if let Some(child) = self.child.borrow().as_ref() {
                        win::focus(child.popup.hwnd());
                    }
                }
            }
            VK_RETURN | VK_SPACE => {
                if self.hover.get() >= 0 {
                    self.invoke(self.hover.get() as usize);
                }
            }
            _ => return false,
        }
        true
    }

    fn on_closed(&self) {}
}

/// Where a menu opens below a control: its bottom-left in screen coordinates.
pub fn below(hwnd: HWND, offset: i32) -> POINT {
    let (w, h) = win::client_size(hwnd);
    let _ = w;
    let (x, y) = win::client_to_screen(hwnd, 0, h + offset);
    POINT { x, y }
}

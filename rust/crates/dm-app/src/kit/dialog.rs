//! A modal kit dialog over a scrim: Raised, Stroke, radius 8, shadow, centred in the owner window;
//! padding 24, title Subtitle centred 34 px below the top, body from 60 px, blocks 10 px apart,
//! buttons at the bottom right 8 px apart with the primary on the right. Widths 400, 480 or 560.
//! Esc cancels, Enter triggers the focused button, Tab stays inside, and focus returns to the invoker.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, VK_ESCAPE, VK_SHIFT, VK_TAB, GetKeyState};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use super::buttons::{Button, ButtonVariant};
use super::control::{self, KitControl, keyboard_cues, observe_input, raised};
use super::surfaces;
use crate::ui::draw;
use crate::ui::gdip::Graphics;
use crate::ui::icons::IconName;
use crate::ui::theme::{self, FontRole};
use crate::ui::win::{self, Wnd};

const BLOCK_GAP: i32 = 10;

/// A dialog button: its label, variant, and the result it returns.
#[derive(Clone)]
pub struct DialogButton {
    pub text: String,
    pub variant: ButtonVariant,
    pub result: i32,
    pub initial_focus: bool,
}

impl DialogButton {
    pub fn new(text: &str, variant: ButtonVariant, result: i32) -> DialogButton {
        DialogButton { text: text.to_string(), variant, result, initial_focus: false }
    }

    pub fn focused(mut self) -> DialogButton {
        self.initial_focus = true;
        self
    }
}

type CreateContent = Rc<dyn Fn(HWND) -> HWND>;

enum Block {
    Paragraph { text: String, role: FontRole, secondary: bool },
    Fact { icon: IconName, text: String },
    Content { create: CreateContent, logical_height: i32, hwnd: Cell<HWND> },
}

pub struct KitDialog {
    title: String,
    logical_width: i32,
    cancel_result: i32,
    result: Cell<i32>,
    closed: Cell<bool>,
    hwnd: Cell<HWND>,
    blocks: RefCell<Vec<Block>>,
    buttons: RefCell<Vec<(DialogButton, Rc<Button>)>>,
    backdrop: Cell<(HDC, HBITMAP, i32, i32)>,
    surface: Cell<RECT>,
}

impl KitDialog {
    pub fn new(title: &str, logical_width: i32, cancel_result: i32) -> Rc<KitDialog> {
        Rc::new(KitDialog {
            title: title.to_string(),
            logical_width,
            cancel_result,
            result: Cell::new(cancel_result),
            closed: Cell::new(false),
            hwnd: Cell::new(std::ptr::null_mut()),
            blocks: RefCell::new(Vec::new()),
            buttons: RefCell::new(Vec::new()),
            backdrop: Cell::new((std::ptr::null_mut(), std::ptr::null_mut(), 0, 0)),
            surface: Cell::new(RECT { left: 0, top: 0, right: 0, bottom: 0 }),
        })
    }

    /// A wrapped paragraph (Body, or Caption for small print).
    pub fn paragraph(self: &Rc<Self>, text: &str, role: FontRole, secondary: bool) -> Rc<Self> {
        self.blocks.borrow_mut().push(Block::Paragraph { text: text.to_string(), role, secondary });
        self.clone()
    }

    /// A fact line: a 16 px icon in Text2 and Body text 28 px further right.
    pub fn fact(self: &Rc<Self>, icon: IconName, text: &str) -> Rc<Self> {
        self.blocks.borrow_mut().push(Block::Fact { icon, text: text.to_string() });
        self.clone()
    }

    /// A control in the body, full width, at its logical height. `create` makes it as a child of
    /// the dialog window and returns its window.
    pub fn content(self: &Rc<Self>, logical_height: i32, create: impl Fn(HWND) -> HWND + 'static) -> Rc<Self> {
        self.blocks.borrow_mut().push(Block::Content { create: Rc::new(create), logical_height, hwnd: Cell::new(std::ptr::null_mut()) });
        self.clone()
    }

    pub fn button(self: &Rc<Self>, spec: DialogButton) -> Rc<Self> {
        let button = Button::new(&spec.text, spec.variant);
        button.kit().set_backdrop(raised);
        let me = Rc::downgrade(self);
        let result = spec.result;
        button.on_click.set(move || {
            if let Some(dialog) = me.upgrade() {
                dialog.result.set(result);
                dialog.close();
            }
        });
        self.buttons.borrow_mut().push((spec, button));
        self.clone()
    }

    pub fn close(&self) {
        self.closed.set(true);
    }

    fn dpi(&self) -> u32 {
        theme::dpi_override().unwrap_or_else(|| win::dpi(self.hwnd.get()))
    }

    fn s(&self, value: i32) -> i32 {
        theme::s(self.dpi(), value)
    }

    fn content_width(&self) -> i32 {
        self.s(self.logical_width) - self.s(48)
    }

    fn block_height(&self, block: &Block) -> i32 {
        match block {
            Block::Paragraph { text, role, .. } => {
                let lines = draw::wrap(text, &theme::font(*role, self.dpi()), self.content_width()).len() as i32;
                lines * self.s(if *role == FontRole::Caption { 16 } else { 20 })
            }
            Block::Fact { .. } => self.s(28),
            Block::Content { logical_height, .. } => self.s(*logical_height),
        }
    }

    fn measure_height(&self) -> i32 {
        let blocks = self.blocks.borrow();
        let mut y = self.s(60);
        for block in blocks.iter() {
            y += self.block_height(block) + self.s(BLOCK_GAP);
        }
        if !blocks.is_empty() {
            y -= self.s(BLOCK_GAP);
        }
        y + self.s(32) + self.s(32) + self.s(24)
    }

    fn layout(&self) {
        let (cw, ch) = win::client_size(self.hwnd.get());
        let width = self.s(self.logical_width);
        let height = self.measure_height();
        let surface = RECT { left: (cw - width) / 2, top: (ch - height) / 2, right: (cw - width) / 2 + width, bottom: (ch - height) / 2 + height };
        self.surface.set(surface);
        let mut y = surface.top + self.s(60);
        for block in self.blocks.borrow().iter() {
            let block_height = self.block_height(block);
            if let Block::Content { hwnd, .. } = block {
                win::set_bounds(hwnd.get(), surface.left + self.s(24), y, self.content_width(), block_height);
            }
            y += block_height + self.s(BLOCK_GAP);
        }
        let mut x = surface.right - self.s(24);
        for (_, button) in self.buttons.borrow().iter().rev() {
            button.size_to_content();
            let (w, h) = win::client_size(button.kit().hwnd());
            x -= w;
            button.kit().set_location(x, surface.bottom - self.s(24) - h);
            x -= self.s(8);
        }
    }

    /// Measures and paints the dialog at a point without a window (the render harness).
    pub fn paint_into(&self, g: &mut Graphics, x: i32, y: i32, dpi: u32) -> RECT {
        theme::set_dpi_override(Some(dpi));
        let surface = RECT { left: x, top: y, right: x + self.s(self.logical_width), bottom: y + self.measure_height() };
        self.surface.set(surface);
        self.paint_surface(g);
        surface
    }

    fn paint_surface(&self, g: &mut Graphics) {
        let t = theme::tokens();
        let dpi = self.dpi();
        g.prepare_shapes();
        let surface = self.surface.get();
        surfaces::dialog_surface(g, surface, &self.title, dpi, true);
        let mut y = surface.top + self.s(60);
        let x = surface.left + self.s(24);
        for block in self.blocks.borrow().iter() {
            let height = self.block_height(block);
            match block {
                Block::Paragraph { text, role, secondary } => {
                    let font = theme::font(*role, dpi);
                    let line_height = self.s(if *role == FontRole::Caption { 16 } else { 20 });
                    for (i, line) in draw::wrap(text, &font, self.content_width()).iter().enumerate() {
                        draw::text(g, line, &font, x as f32, (y + i as i32 * line_height) as f32 + line_height as f32 / 2.0, if *secondary { t.text3 } else { t.text });
                    }
                }
                Block::Fact { icon, text } => {
                    draw::icon(g, *icon, x as f32, (y + self.s(6)) as f32, 16, dpi, t.text2);
                    draw::text_max(g, text, &theme::font(FontRole::Body, dpi), (x + self.s(28)) as f32, (y + self.s(14)) as f32, t.text, self.content_width() - self.s(28));
                }
                Block::Content { .. } => {}
            }
            y += height + self.s(BLOCK_GAP);
        }
    }

    /// Shows the dialog over `owner` and returns the chosen result.
    pub fn show_over(self: &Rc<Self>, owner: HWND) -> i32 {
        let invoker = win::focused();
        let (cw, ch) = win::client_size(owner);
        let (sx, sy) = win::client_to_screen(owner, 0, 0);
        self.snapshot(owner, cw, ch);
        let handler: Rc<dyn Wnd> = Rc::new(DialogHost(self.clone()));
        let hwnd = win::create(win::WINDOW_CLASS, WS_EX_TOOLWINDOW, WS_POPUP | WS_CLIPCHILDREN, owner, sx, sy, cw, ch, &self.title, handler);
        self.hwnd.set(hwnd);
        for block in self.blocks.borrow().iter() {
            if let Block::Content { create, hwnd: slot, .. } = block {
                slot.set(create(hwnd));
            }
        }
        for (_, button) in self.buttons.borrow().iter() {
            control::create(button, hwnd, 0, 0, 0, 0);
        }
        self.layout();
        unsafe {
            EnableWindow(owner, 0);
            ShowWindow(hwnd, SW_SHOW);
            SetForegroundWindow(hwnd);
        }
        let focus = {
            let buttons = self.buttons.borrow();
            buttons.iter().find(|(spec, _)| spec.initial_focus).or(buttons.last()).map(|(_, b)| b.kit().hwnd())
        };
        if let Some(focus) = focus {
            win::focus(focus);
        }
        // The modal loop.
        let mut msg: MSG = unsafe { std::mem::zeroed() };
        while !self.closed.get() && unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) } > 0 {
            observe_input(&msg);
            if msg.message == WM_KEYDOWN && (msg.hwnd == hwnd || unsafe { IsChild(hwnd, msg.hwnd) } != 0) {
                let key = msg.wParam as u16;
                if key == VK_ESCAPE {
                    self.result.set(self.cancel_result);
                    self.close();
                    continue;
                }
                if key == VK_TAB {
                    control::tab(hwnd, unsafe { GetKeyState(VK_SHIFT as i32) } < 0);
                    win::invalidate(hwnd);
                    continue;
                }
            }
            unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if msg.message == WM_QUIT {
            unsafe { PostQuitMessage(msg.wParam as i32) };
        }
        unsafe {
            EnableWindow(owner, 1);
            SetForegroundWindow(owner);
        }
        win::destroy(hwnd);
        self.release_backdrop();
        if !invoker.is_null() && unsafe { IsWindow(invoker) } != 0 && win::is_visible(invoker) {
            win::focus(invoker);
        }
        let _ = keyboard_cues();
        self.result.get()
    }

    /// The owner's client area as it looks now, painted behind the scrim.
    fn snapshot(&self, owner: HWND, width: i32, height: i32) {
        unsafe {
            let screen = GetDC(std::ptr::null_mut());
            let dc = CreateCompatibleDC(screen);
            let bitmap = CreateCompatibleBitmap(screen, width.max(1), height.max(1));
            SelectObject(dc, bitmap);
            ReleaseDC(std::ptr::null_mut(), screen);
            // PW_CLIENTONLY | PW_RENDERFULLCONTENT
            PrintWindow(owner, dc, 1 | 2 as PRINT_WINDOW_FLAGS);
            self.backdrop.set((dc, bitmap, width, height));
        }
    }

    fn release_backdrop(&self) {
        let (dc, bitmap, _, _) = self.backdrop.replace((std::ptr::null_mut(), std::ptr::null_mut(), 0, 0));
        if !dc.is_null() {
            unsafe {
                DeleteDC(dc);
                DeleteObject(bitmap);
            }
        }
    }
}

struct DialogHost(Rc<KitDialog>);

impl Wnd for DialogHost {
    fn message(&self, hwnd: HWND, msg: u32, _wparam: WPARAM, _lparam: LPARAM) -> Option<LRESULT> {
        let dialog = &self.0;
        match msg {
            WM_ERASEBKGND => Some(1),
            WM_PAINT => {
                unsafe {
                    let mut ps: PAINTSTRUCT = std::mem::zeroed();
                    let hdc = BeginPaint(hwnd, &mut ps);
                    let (w, h) = win::client_size(hwnd);
                    control::with_buffer(w, h, |memory| {
                        let (dc, _, bw, bh) = dialog.backdrop.get();
                        if !dc.is_null() {
                            BitBlt(memory, 0, 0, bw, bh, dc, 0, 0, SRCCOPY);
                        }
                        {
                            let mut g = Graphics::from_hdc(memory);
                            if dc.is_null() {
                                g.clear(theme::tokens().bg);
                            }
                            g.fill_rect(crate::ui::gdip::RectF::new(0.0, 0.0, w as f32, h as f32), theme::tokens().scrim);
                            dialog.paint_surface(&mut g);
                            control::paint_child_focus_rings(hwnd, &mut g, dialog.dpi());
                        }
                        BitBlt(hdc, 0, 0, w, h, memory, 0, 0, SRCCOPY);
                    });
                    EndPaint(hwnd, &ps);
                }
                Some(0)
            }
            WM_CLOSE => {
                dialog.close();
                Some(0)
            }
            control::WM_APP_LAYOUT => {
                dialog.layout();
                Some(0)
            }
            _ => None,
        }
    }
}

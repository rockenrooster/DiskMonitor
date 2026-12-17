//! Colour tokens (design/tokens.md, the C# ThemeTokens), the type tokens, theme resolution (System,
//! Light, Dark; high contrast wins) and cached resources per DPI.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
use windows_sys::Win32::Graphics::Gdi::{COLOR_GRAYTEXT, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_WINDOW, COLOR_WINDOWTEXT, GetSysColor};
use windows_sys::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows_sys::Win32::UI::WindowsAndMessaging::{SPI_GETCLIENTAREAANIMATION, SPI_GETHIGHCONTRAST, SystemParametersInfoW};

use super::gdip::{self, Color};
use super::text::Font;
use dm_core::drives::HealthStatus;
use dm_core::events::Tier;
use dm_core::win::registry::{Hive, RegKey, View};

/// Severity of a non-event element (info bar, badge, toast): a tier, OK, or neutral.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Level {
    Neutral,
    Low,
    Medium,
    High,
    Critical,
    Ok,
}

impl Level {
    pub fn from_tier(tier: Tier) -> Level {
        match tier {
            Tier::Critical => Level::Critical,
            Tier::High => Level::High,
            Tier::Medium => Level::Medium,
            Tier::Low => Level::Low,
        }
    }

    pub fn from_health(health: HealthStatus) -> Level {
        match health {
            HealthStatus::Good => Level::Ok,
            HealthStatus::Caution => Level::Medium,
            HealthStatus::Bad => Level::Critical,
            HealthStatus::Unknown => Level::Neutral,
        }
    }
}

/// Colour tokens of one theme.
#[derive(Clone, PartialEq, Debug)]
pub struct Tokens {
    pub name: &'static str,
    pub is_dark: bool,
    pub is_high_contrast: bool,
    pub bg: Color,
    pub surface: Color,
    pub raised: Color,
    pub hover: Color,
    pub pressed: Color,
    pub selected: Color,
    pub stroke: Color,
    pub stroke_strong: Color,
    pub text: Color,
    pub text2: Color,
    pub text3: Color,
    pub text_disabled: Color,
    pub accent: Color,
    pub accent_hover: Color,
    pub accent_pressed: Color,
    pub on_accent: Color,
    pub danger_fill: Color,
    pub danger_hover: Color,
    pub danger_pressed: Color,
    pub on_danger: Color,
    pub crit_text: Color,
    pub crit_fill: Color,
    pub crit_pill: Color,
    pub high_text: Color,
    pub high_fill: Color,
    pub high_pill: Color,
    pub med_text: Color,
    pub med_fill: Color,
    pub med_pill: Color,
    pub low_text: Color,
    pub low_fill: Color,
    pub low_pill: Color,
    pub ok_text: Color,
    pub ok_fill: Color,
    pub ok_pill: Color,
    pub neutral_pill: Color,
    pub scrim: Color,
    pub shadow: Color,
    /// Text on a selected item; differs from `text` only in high contrast.
    pub on_selected: Color,
}

const fn hex(rgb: u32) -> Color {
    Color::hex(rgb)
}

impl Tokens {
    pub fn tier_text(&self, tier: Tier) -> Color {
        match tier {
            Tier::Critical => self.crit_text,
            Tier::High => self.high_text,
            Tier::Medium => self.med_text,
            Tier::Low => self.low_text,
        }
    }

    pub fn tier_fill(&self, tier: Tier) -> Color {
        match tier {
            Tier::Critical => self.crit_fill,
            Tier::High => self.high_fill,
            Tier::Medium => self.med_fill,
            Tier::Low => self.low_fill,
        }
    }

    pub fn tier_pill(&self, tier: Tier) -> Color {
        match tier {
            Tier::Critical => self.crit_pill,
            Tier::High => self.high_pill,
            Tier::Medium => self.med_pill,
            Tier::Low => self.low_pill,
        }
    }

    /// Drive health reuses the severity tokens: (text, fill, pill).
    pub fn health_colors(&self, health: HealthStatus) -> (Color, Color, Color) {
        match health {
            HealthStatus::Good => (self.ok_text, self.ok_fill, self.ok_pill),
            HealthStatus::Caution => (self.med_text, self.med_fill, self.med_pill),
            HealthStatus::Bad => (self.crit_text, self.crit_fill, self.crit_pill),
            HealthStatus::Unknown => (self.text2, self.text3, self.neutral_pill),
        }
    }

    /// (text, fill, pill) of a level.
    pub fn level_colors(&self, level: Level) -> (Color, Color, Color) {
        match level {
            Level::Critical => (self.crit_text, self.crit_fill, self.crit_pill),
            Level::High => (self.high_text, self.high_fill, self.high_pill),
            Level::Medium => (self.med_text, self.med_fill, self.med_pill),
            Level::Low => (self.low_text, self.low_fill, self.low_pill),
            Level::Ok => (self.ok_text, self.ok_fill, self.ok_pill),
            Level::Neutral => (self.text2, self.text3, self.neutral_pill),
        }
    }

    pub fn dark() -> Tokens {
        Tokens {
            name: "Dark",
            is_dark: true,
            is_high_contrast: false,
            bg: hex(0x1F1F1F),
            surface: hex(0x2A2A2A),
            raised: hex(0x333333),
            hover: hex(0x3A3A3A),
            pressed: hex(0x474747),
            selected: hex(0x243C4D),
            stroke: hex(0x454545),
            stroke_strong: hex(0x8F8F8F),
            text: hex(0xF5F5F5),
            text2: hex(0xCECECE),
            text3: hex(0xB0B0B0),
            text_disabled: hex(0x7A7A7A),
            accent: hex(0x60CDFF),
            accent_hover: hex(0x8AD9FF),
            accent_pressed: hex(0x3FB4E8),
            on_accent: hex(0x00131F),
            danger_fill: hex(0xC93237),
            danger_hover: hex(0xD13C41),
            danger_pressed: hex(0xA8262B),
            on_danger: hex(0xFFFFFF),
            crit_text: hex(0xFF8585),
            crit_fill: hex(0xE5484D),
            crit_pill: hex(0x4C2F30),
            high_text: hex(0xFFA657),
            high_fill: hex(0xF76B15),
            high_pill: hex(0x4F3626),
            med_text: hex(0xFFD23F),
            med_fill: hex(0xFFB224),
            med_pill: hex(0x504229),
            low_text: hex(0x85BDFF),
            low_fill: hex(0x3E8BFF),
            low_pill: hex(0x2E3B50),
            ok_text: hex(0x5AD694),
            ok_fill: hex(0x30A46C),
            ok_pill: hex(0x2B4036),
            neutral_pill: hex(0x3A3A3A),
            scrim: Color::argb(128, 0, 0, 0),
            shadow: Color::argb(128, 0, 0, 0),
            on_selected: hex(0xF5F5F5),
        }
    }

    pub fn light() -> Tokens {
        Tokens {
            name: "Light",
            is_dark: false,
            is_high_contrast: false,
            bg: hex(0xF6F6F6),
            surface: hex(0xFFFFFF),
            raised: hex(0xFFFFFF),
            hover: hex(0xEBEBEB),
            pressed: hex(0xDCDCDC),
            selected: hex(0xD6E8F8),
            stroke: hex(0xD0D0D0),
            stroke_strong: hex(0x6E6E6E),
            text: hex(0x1A1A1A),
            text2: hex(0x404040),
            text3: hex(0x595959),
            text_disabled: hex(0x9A9A9A),
            accent: hex(0x005FB8),
            accent_hover: hex(0x0A70CF),
            accent_pressed: hex(0x004A91),
            on_accent: hex(0xFFFFFF),
            danger_fill: hex(0xC4252B),
            danger_hover: hex(0xD13438),
            danger_pressed: hex(0xA61D22),
            on_danger: hex(0xFFFFFF),
            crit_text: hex(0xB91C22),
            crit_fill: hex(0xD13438),
            crit_pill: hex(0xF9E7E7),
            high_text: hex(0xA54300),
            high_fill: hex(0xD45A00),
            high_pill: hex(0xFAEBE0),
            med_text: hex(0x735400),
            med_fill: hex(0xA37A00),
            med_pill: hex(0xF6F1E0),
            low_text: hex(0x1A56B0),
            low_fill: hex(0x2B6FD6),
            low_pill: hex(0xE6EEFA),
            ok_text: hex(0x146C3E),
            ok_fill: hex(0x1F8A52),
            ok_pill: hex(0xE4F1EA),
            neutral_pill: hex(0xEBEBEB),
            scrim: Color::argb(77, 0, 0, 0),
            shadow: Color::argb(56, 0, 0, 0),
            on_selected: hex(0x1A1A1A),
        }
    }

    /// High contrast follows the Windows contrast theme: surfaces are Window, text and lines
    /// WindowText, accent and selection Highlight.
    pub fn high_contrast() -> Tokens {
        let sys = |index| {
            let value = unsafe { GetSysColor(index) };
            Color::argb(255, value as u8, (value >> 8) as u8, (value >> 16) as u8)
        };
        let (window, text, highlight, on_highlight, gray) =
            (sys(COLOR_WINDOW), sys(COLOR_WINDOWTEXT), sys(COLOR_HIGHLIGHT), sys(COLOR_HIGHLIGHTTEXT), sys(COLOR_GRAYTEXT));
        Tokens {
            name: "HighContrast",
            is_dark: window.brightness() < 0.5,
            is_high_contrast: true,
            bg: window,
            surface: window,
            raised: window,
            hover: window,
            pressed: window,
            selected: highlight,
            stroke: text,
            stroke_strong: text,
            text,
            text2: text,
            text3: text,
            text_disabled: gray,
            accent: highlight,
            accent_hover: highlight,
            accent_pressed: highlight,
            on_accent: on_highlight,
            danger_fill: highlight,
            danger_hover: highlight,
            danger_pressed: highlight,
            on_danger: on_highlight,
            crit_text: text,
            crit_fill: text,
            crit_pill: window,
            high_text: text,
            high_fill: text,
            high_pill: window,
            med_text: text,
            med_fill: text,
            med_pill: window,
            low_text: text,
            low_fill: text,
            low_pill: window,
            ok_text: text,
            ok_fill: text,
            ok_pill: window,
            neutral_pill: window,
            scrim: Color::argb(128, 0, 0, 0),
            shadow: Color::TRANSPARENT.with_alpha(0),
            on_selected: on_highlight,
        }
    }
}

/// The type tokens of subplan 02. No other sizes or weights exist.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum FontRole {
    Caption,
    CaptionStrong,
    Body,
    BodyStrong,
    Subtitle,
    Title,
    Metric,
    Mono,
}

/// Font family and pixel size of a type token.
pub fn font_spec(role: FontRole) -> (&'static str, f32) {
    match role {
        FontRole::Caption => ("Segoe UI", 11.0),
        FontRole::CaptionStrong => ("Segoe UI Semibold", 11.0),
        FontRole::Body => ("Segoe UI", 13.0),
        FontRole::BodyStrong => ("Segoe UI Semibold", 13.0),
        FontRole::Subtitle => ("Segoe UI Semibold", 16.0),
        FontRole::Title => ("Segoe UI Semibold", 20.0),
        FontRole::Metric => ("Segoe UI Semibold", 28.0),
        FontRole::Mono => ("Consolas", 12.0),
    }
}

thread_local! {
    static TOKENS: RefCell<Rc<Tokens>> = RefCell::new(Rc::new(Tokens::dark()));
    static SETTING: RefCell<String> = RefCell::new("System".into());
    static FONTS: RefCell<HashMap<(FontRole, u32), Rc<Font>>> = RefCell::new(HashMap::new());
    static DPI_OVERRIDE: Cell<Option<u32>> = const { Cell::new(None) };
    static FORCE_NO_ANIMATION: Cell<bool> = const { Cell::new(false) };
}

/// The current token set.
pub fn tokens() -> Rc<Tokens> {
    TOKENS.with(|t| t.borrow().clone())
}

/// A font of a type token, in pixels for the DPI (cached).
pub fn font(role: FontRole, dpi: u32) -> Rc<Font> {
    FONTS.with(|fonts| {
        fonts
            .borrow_mut()
            .entry((role, dpi))
            .or_insert_with(|| {
                let (family, pixels) = font_spec(role);
                Rc::new(Font::new(family, pixels * dpi as f32 / 96.0))
            })
            .clone()
    })
}

/// Forces a DPI for every control (the render harness and the DPI override only).
pub fn set_dpi_override(dpi: Option<u32>) {
    DPI_OVERRIDE.with(|d| d.set(dpi));
}

pub fn dpi_override() -> Option<u32> {
    DPI_OVERRIDE.with(|d| d.get())
}

pub fn set_force_no_animation(value: bool) {
    FORCE_NO_ANIMATION.with(|f| f.set(value));
}

/// False when Windows' "Animation effects" is off: the drawer and toasts then appear at once.
pub fn animations_enabled() -> bool {
    if FORCE_NO_ANIMATION.with(|f| f.get()) {
        return false;
    }
    let mut enabled = 1i32;
    let ok = unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&mut enabled as *mut i32).cast(), 0) } != 0;
    !ok || enabled != 0
}

/// Scales a logical measure for a DPI, rounding half away from zero (ThemeService.S).
pub fn s(dpi: u32, value: i32) -> i32 {
    let scaled = value as f64 * dpi as f64 / 96.0;
    (scaled.signum() * (scaled.abs() + 0.5).floor()) as i32
}

pub fn sf(dpi: u32, value: f32) -> f32 {
    value * dpi as f32 / 96.0
}

pub fn system_prefers_dark() -> bool {
    RegKey::open(Hive::CurrentUser, r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize", View::Default, false)
        .and_then(|key| key.get_u32("AppsUseLightTheme"))
        .is_some_and(|light| light == 0)
}

pub fn high_contrast_on() -> bool {
    let mut info: HIGHCONTRASTW = unsafe { std::mem::zeroed() };
    info.cbSize = size_of::<HIGHCONTRASTW>() as u32;
    let ok = unsafe { SystemParametersInfoW(SPI_GETHIGHCONTRAST, info.cbSize, (&mut info as *mut HIGHCONTRASTW).cast(), 0) } != 0;
    ok && info.dwFlags & HCF_HIGHCONTRASTON != 0
}

pub fn resolve(setting: &str) -> Tokens {
    if high_contrast_on() {
        return Tokens::high_contrast();
    }
    match setting {
        "Light" => Tokens::light(),
        "Dark" => Tokens::dark(),
        _ => {
            if system_prefers_dark() {
                Tokens::dark()
            } else {
                Tokens::light()
            }
        }
    }
}

/// Applies "System", "Light" or "Dark". True when the resolved tokens changed.
pub fn apply(setting: &str) -> bool {
    SETTING.with(|s| *s.borrow_mut() = setting.to_string());
    set(resolve(setting))
}

/// Re-resolves after Windows' colour or contrast settings changed. True when the tokens changed.
pub fn refresh_from_system() -> bool {
    let setting = SETTING.with(|s| s.borrow().clone());
    set(resolve(&setting))
}

/// Applies a token set directly (the render harness). True when it differs from the current one.
pub fn set(tokens: Tokens) -> bool {
    let changed = TOKENS.with(|t| *t.borrow().as_ref() != tokens);
    if changed {
        TOKENS.with(|t| *t.borrow_mut() = Rc::new(tokens));
        gdip::clear_cache();
        super::draw::clear_cache();
    }
    super::native::set_app_dark_mode(self::tokens().is_dark);
    changed
}

/// DWM attribute 20: a dark or light caption to match the theme.
pub fn apply_window_chrome(hwnd: windows_sys::Win32::Foundation::HWND) {
    if hwnd.is_null() {
        return;
    }
    let dark: i32 = if tokens().is_dark { 1 } else { 0 };
    unsafe { DwmSetWindowAttribute(hwnd, 20, (&dark as *const i32).cast(), 4) };
}

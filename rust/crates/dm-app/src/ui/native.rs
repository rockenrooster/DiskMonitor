//! Dark mode for the few native pieces (text-box internals, scroll bars, menus), as WinForms'
//! SetColorMode and SetWindowTheme gave the C# app. The uxtheme ordinals are semi-documented, so
//! every call is optional: missing exports leave the light look.

use std::sync::OnceLock;

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::UI::Controls::SetWindowTheme;

use dm_core::win::to_wide;

type SetPreferredAppMode = unsafe extern "system" fn(i32) -> i32;
type AllowDarkModeForWindow = unsafe extern "system" fn(HWND, i32) -> i32;
type FlushMenuThemes = unsafe extern "system" fn();

struct UxTheme {
    set_preferred_app_mode: Option<SetPreferredAppMode>,
    allow_dark_mode_for_window: Option<AllowDarkModeForWindow>,
    flush_menu_themes: Option<FlushMenuThemes>,
}

fn uxtheme() -> &'static UxTheme {
    static UX: OnceLock<UxTheme> = OnceLock::new();
    UX.get_or_init(|| unsafe {
        let module = LoadLibraryW(to_wide("uxtheme.dll").as_ptr());
        if module.is_null() {
            return UxTheme { set_preferred_app_mode: None, allow_dark_mode_for_window: None, flush_menu_themes: None };
        }
        let ordinal = |n: usize| GetProcAddress(module, n as *const u8);
        UxTheme {
            set_preferred_app_mode: ordinal(135).map(|f| std::mem::transmute::<_, SetPreferredAppMode>(f)),
            allow_dark_mode_for_window: ordinal(133).map(|f| std::mem::transmute::<_, AllowDarkModeForWindow>(f)),
            flush_menu_themes: ordinal(136).map(|f| std::mem::transmute::<_, FlushMenuThemes>(f)),
        }
    })
}

/// Lets native menus and controls follow the app's theme (ForceDark or ForceLight).
pub fn set_app_dark_mode(dark: bool) {
    let ux = uxtheme();
    unsafe {
        if let Some(set) = ux.set_preferred_app_mode {
            set(if dark { 2 } else { 3 });
        }
        if let Some(flush) = ux.flush_menu_themes {
            flush();
        }
    }
}

/// Themes a native child (an EDIT, a scroll bar) for the current theme.
pub fn apply_native_theme(hwnd: HWND, dark: bool) {
    unsafe {
        if let Some(allow) = uxtheme().allow_dark_mode_for_window {
            allow(hwnd, dark as i32);
        }
        let name = to_wide(if dark { "DarkMode_Explorer" } else { "Explorer" });
        SetWindowTheme(hwnd, name.as_ptr(), std::ptr::null());
    }
}

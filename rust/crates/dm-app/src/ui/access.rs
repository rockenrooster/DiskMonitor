//! Accessibility: every kit window gets a name and a role through MSAA dynamic annotation, as the C#
//! controls had AccessibleName and AccessibleRole. Windows' standard proxy supplies the rest (focus,
//! visibility, disabled, position); checkable controls also annotate their checked state.

use std::cell::Cell;
use std::ffi::c_void;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows_sys::Win32::Foundation::{LRESULT, WPARAM};
use windows_sys::Win32::UI::Accessibility::{AccessibleObjectFromWindow, CLSID_AccPropServices, LresultFromObject, NotifyWinEvent, PROPID_ACC_NAME, PROPID_ACC_ROLE, PROPID_ACC_STATE, PROPID_ACC_VALUE};
use windows_sys::Win32::UI::WindowsAndMessaging::{CHILDID_SELF, EVENT_OBJECT_NAMECHANGE, EVENT_OBJECT_STATECHANGE, OBJID_CLIENT, STATE_SYSTEM_CHECKED};
use windows_sys::core::{GUID, HRESULT};

/// MSAA roles used by the kit (ROLE_SYSTEM_*).
pub mod role {
    pub const GROUPING: u32 = 20;
    pub const LINK: u32 = 30;
    pub const LIST: u32 = 33;
    pub const PAGE_TAB: u32 = 37;
    pub const STATIC_TEXT: u32 = 41;
    pub const TEXT: u32 = 42;
    pub const PUSH_BUTTON: u32 = 43;
    pub const CHECK_BUTTON: u32 = 44;
    pub const COMBO_BOX: u32 = 46;
    pub const PAGE_TAB_LIST: u32 = 60;
    pub const SPLIT_BUTTON: u32 = 62;
    pub const OUTLINE_BUTTON: u32 = 64;
}

const IID_IACCPROPSERVICES: GUID = GUID::from_u128(0x6e26e776_04f0_495d_80e4_3330352e3169);
const STATE_SYSTEM_FOCUSABLE: u32 = 0x0010_0000;
const STATE_SYSTEM_FOCUSED: u32 = 0x0000_0004;
const STATE_SYSTEM_UNAVAILABLE: u32 = 0x0000_0001;

/// VARIANT as the COM ABI lays it out (24 bytes on x64).
#[repr(C)]
struct Variant {
    vt: u16,
    reserved: [u16; 3],
    value: [u64; 2],
}

fn int_variant(value: i32) -> Variant {
    // VT_I4
    Variant { vt: 3, reserved: [0; 3], value: [value as u32 as u64, 0] }
}

#[repr(C)]
struct Vtbl {
    query_interface: usize,
    add_ref: usize,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    set_prop_value: usize,
    set_prop_server: usize,
    clear_props: usize,
    set_hwnd_prop: unsafe extern "system" fn(*mut c_void, HWND, u32, u32, GUID, Variant) -> HRESULT,
    set_hwnd_prop_str: unsafe extern "system" fn(*mut c_void, HWND, u32, u32, GUID, *const u16) -> HRESULT,
}

const IID_IACCESSIBLE: GUID = GUID::from_u128(0x618736e0_3c3d_11cf_810c_00aa00389b71);

thread_local! {
    static SERVICES: Cell<*mut c_void> = const { Cell::new(null_mut()) };
    static ANSWERING: Cell<bool> = const { Cell::new(false) };
}

/// Answers WM_GETOBJECT for the client object with the annotated standard object, so UI Automation
/// (Narrator) reads the names and roles too: a window that answers nothing gets UIA's own proxy,
/// which ignores annotations. `None` lets the default handling run (and builds that object).
pub fn get_object(hwnd: HWND, wparam: WPARAM, object_id: i32) -> Option<LRESULT> {
    if object_id != OBJID_CLIENT || ANSWERING.with(|a| a.get()) {
        return None;
    }
    ANSWERING.with(|a| a.set(true));
    let mut object = null_mut();
    let hr = unsafe { AccessibleObjectFromWindow(hwnd, OBJID_CLIENT as u32, &IID_IACCESSIBLE, &mut object) };
    ANSWERING.with(|a| a.set(false));
    if hr < 0 || object.is_null() {
        return None;
    }
    let result = unsafe { LresultFromObject(&IID_IACCESSIBLE, wparam, object as _) };
    // LresultFromObject keeps its own reference.
    unsafe {
        let release: unsafe extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(*(*(object as *const *const usize)).add(2));
        release(object);
    }
    (result > 0).then_some(result)
}

fn services() -> *mut c_void {
    SERVICES.with(|cell| {
        if cell.get().is_null() {
            dm_core::win::shell::ensure_com();
            let mut object = null_mut();
            let hr = unsafe { CoCreateInstance(&CLSID_AccPropServices, null_mut(), CLSCTX_INPROC_SERVER, &IID_IACCPROPSERVICES, &mut object) };
            if hr >= 0 {
                cell.set(object);
            }
        }
        cell.get()
    })
}

/// Annotates a window: its role, its name, its value (a drop-down's choice), and for checkable
/// controls its state.
pub fn annotate(hwnd: HWND, role: u32, name: &str, value: Option<&str>, checked: Option<bool>, focused: bool, enabled: bool) {
    let services = services();
    if hwnd.is_null() || services.is_null() {
        return;
    }
    let vtbl = unsafe { &**(services as *const *const Vtbl) };
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        (vtbl.set_hwnd_prop)(services, hwnd, OBJID_CLIENT as u32, CHILDID_SELF, PROPID_ACC_ROLE, int_variant(role as i32));
        (vtbl.set_hwnd_prop_str)(services, hwnd, OBJID_CLIENT as u32, CHILDID_SELF, PROPID_ACC_NAME, wide.as_ptr());
        if let Some(value) = value {
            let wide: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
            (vtbl.set_hwnd_prop_str)(services, hwnd, OBJID_CLIENT as u32, CHILDID_SELF, PROPID_ACC_VALUE, wide.as_ptr());
        }
        if let Some(checked) = checked {
            let mut state = STATE_SYSTEM_FOCUSABLE;
            if checked {
                state |= STATE_SYSTEM_CHECKED;
            }
            if focused {
                state |= STATE_SYSTEM_FOCUSED;
            }
            if !enabled {
                state |= STATE_SYSTEM_UNAVAILABLE;
            }
            (vtbl.set_hwnd_prop)(services, hwnd, OBJID_CLIENT as u32, CHILDID_SELF, PROPID_ACC_STATE, int_variant(state as i32));
        }
    }
}

/// Tells screen readers that a window's name or state changed.
pub fn changed(hwnd: HWND, state: bool) {
    if hwnd.is_null() {
        return;
    }
    unsafe {
        NotifyWinEvent(EVENT_OBJECT_NAMECHANGE, hwnd, OBJID_CLIENT, CHILDID_SELF as i32);
        if state {
            NotifyWinEvent(EVENT_OBJECT_STATECHANGE, hwnd, OBJID_CLIENT, CHILDID_SELF as i32);
        }
    }
}

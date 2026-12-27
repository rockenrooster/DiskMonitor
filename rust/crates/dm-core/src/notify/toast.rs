//! Shows Windows toast notifications by calling the WinRT notification interfaces through their COM
//! vtables, as the C# app did, so no WinRT projection is needed for a handful of calls. Every
//! function returns an HRESULT; negative means failure. Call from the UI thread; the first call
//! initializes COM there (the app usually runs without a window, so nothing else has done it).

use std::cell::RefCell;
use std::ffi::c_void;
use std::ptr::null_mut;

use windows_sys::core::{GUID, HRESULT};

/// What Windows says about this app's permission to show toasts.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ToastSetting {
    Enabled = 0,
    DisabledForApplication = 1,
    DisabledForUser = 2,
    DisabledByGroupPolicy = 3,
    DisabledByManifest = 4,
    Unknown = -1,
}

// Vtable slots: 0-2 IUnknown, 3-5 IInspectable, interface methods from 6.
const SLOT_FIRST: usize = 6;
const SLOT_CREATE_TOAST_NOTIFIER_WITH_ID: usize = 7; // IToastNotificationManagerStatics
const SLOT_NOTIFIER_SETTING: usize = 8; // IToastNotifier.get_Setting
const SLOT_PUT_TAG: usize = 6; // IToastNotification2
const SLOT_PUT_GROUP: usize = 8; // IToastNotification2
const SLOT_PUT_SUPPRESS_POPUP: usize = 10; // IToastNotification2 (windows.ui.notifications.h, SDK 10.0.22621)

const TOAST_MANAGER_STATICS_ID: GUID = GUID::from_u128(0x50AC103F_D235_4598_BBEF_98FE4D1A3AD4);
const TOAST_FACTORY_ID: GUID = GUID::from_u128(0x04124B20_82C6_4229_B109_FD9ED4662B53);
const TOAST_NOTIFICATION2_ID: GUID = GUID::from_u128(0x9DFB9FD1_143A_490E_90BF_B9FBA7132DE7);
const XML_DOCUMENT_ID: GUID = GUID::from_u128(0xF7F3A506_1E87_42D6_BCFB_B8C809FA5494);
const XML_DOCUMENT_IO_ID: GUID = GUID::from_u128(0x6CD0E74E_EE65_4489_9EBF_CA43E87BA637);

type HString = *mut c_void;

#[link(name = "combase", kind = "raw-dylib")]
unsafe extern "system" {
    fn RoGetActivationFactory(class_id: HString, iid: *const GUID, factory: *mut *mut c_void) -> HRESULT;
    fn RoActivateInstance(class_id: HString, instance: *mut *mut c_void) -> HRESULT;
    fn WindowsCreateString(source: *const u16, length: u32, string: *mut HString) -> HRESULT;
    fn WindowsDeleteString(string: HString) -> HRESULT;
}

/// An owned COM pointer, released on drop.
struct Com(*mut c_void);

impl Com {
    unsafe fn slot(&self, index: usize) -> *const c_void {
        unsafe { *(*(self.0 as *const *const *const c_void)).add(index) }
    }

    fn query(&self, iid: &GUID) -> Result<Com, HRESULT> {
        let mut out = null_mut();
        let hr = unsafe {
            let query: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT = std::mem::transmute(self.slot(0));
            query(self.0, iid, &mut out)
        };
        if hr < 0 { Err(hr) } else { Ok(Com(out)) }
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let release: unsafe extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(self.slot(2));
                release(self.0);
            }
        }
    }
}

/// An owned HSTRING.
struct Text(HString);

impl Text {
    fn new(value: &str) -> Result<Text, HRESULT> {
        let wide: Vec<u16> = value.encode_utf16().collect();
        let mut handle = null_mut();
        let hr = unsafe { WindowsCreateString(wide.as_ptr(), wide.len() as u32, &mut handle) };
        if hr < 0 { Err(hr) } else { Ok(Text(handle)) }
    }
}

impl Drop for Text {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { WindowsDeleteString(self.0) };
        }
    }
}

fn check(hr: HRESULT) -> Result<(), HRESULT> {
    if hr < 0 { Err(hr) } else { Ok(()) }
}

fn factory(class_name: &str, iid: &GUID) -> Result<Com, HRESULT> {
    crate::win::shell::ensure_com();
    let class_id = Text::new(class_name)?;
    let mut out = null_mut();
    check(unsafe { RoGetActivationFactory(class_id.0, iid, &mut out) })?;
    Ok(Com(out))
}

fn activate(class_name: &str) -> Result<Com, HRESULT> {
    crate::win::shell::ensure_com();
    let class_id = Text::new(class_name)?;
    let mut out = null_mut();
    check(unsafe { RoActivateInstance(class_id.0, &mut out) })?;
    Ok(Com(out))
}

/// Calls a method whose only argument is an HSTRING, such as LoadXml or put_Tag.
fn call_with_string(instance: &Com, slot: usize, value: &str) -> Result<(), HRESULT> {
    let text = Text::new(value)?;
    check(unsafe {
        let method: unsafe extern "system" fn(*mut c_void, HString) -> HRESULT = std::mem::transmute(instance.slot(slot));
        method(instance.0, text.0)
    })
}

struct Notifier {
    app_id: String,
    notifier: Com,
    toast_factory: Com,
}

thread_local! {
    // The notifier and factory are created once per thread and kept.
    static NOTIFIER: RefCell<Option<Notifier>> = const { RefCell::new(None) };
}

fn with_notifier<T>(app_id: &str, action: impl FnOnce(&Notifier) -> Result<T, HRESULT>) -> Result<T, HRESULT> {
    NOTIFIER.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.as_ref().is_none_or(|n| n.app_id != app_id) {
            let statics = factory("Windows.UI.Notifications.ToastNotificationManager", &TOAST_MANAGER_STATICS_ID)?;
            let id = Text::new(app_id)?;
            let mut notifier = null_mut();
            check(unsafe {
                let create: unsafe extern "system" fn(*mut c_void, HString, *mut *mut c_void) -> HRESULT =
                    std::mem::transmute(statics.slot(SLOT_CREATE_TOAST_NOTIFIER_WITH_ID));
                create(statics.0, id.0, &mut notifier)
            })?;
            let notifier = Com(notifier);
            let toast_factory = factory("Windows.UI.Notifications.ToastNotification", &TOAST_FACTORY_ID)?;
            *slot = Some(Notifier { app_id: app_id.to_string(), notifier, toast_factory });
        }
        action(slot.as_ref().expect("notifier"))
    })
}

/// Shows a toast built from `xml`. A toast with the same tag and group replaces the earlier one.
/// With `suppress_popup` the toast goes straight to the notification centre (quiet hours).
pub fn show(app_id: &str, xml: &str, tag: Option<&str>, group: Option<&str>, suppress_popup: bool) -> HRESULT {
    let result = with_notifier(app_id, |n| {
        let document = activate("Windows.Data.Xml.Dom.XmlDocument")?;
        let document_io = document.query(&XML_DOCUMENT_IO_ID)?;
        call_with_string(&document_io, SLOT_FIRST, xml)?; // IXmlDocumentIO.LoadXml
        let xml_document = document.query(&XML_DOCUMENT_ID)?;
        // IToastNotificationFactory.CreateToastNotification(IXmlDocument*, IToastNotification**)
        let mut created = null_mut();
        check(unsafe {
            let create: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> HRESULT = std::mem::transmute(n.toast_factory.slot(SLOT_FIRST));
            create(n.toast_factory.0, xml_document.0, &mut created)
        })?;
        let toast = Com(created);
        if (tag.is_some() || group.is_some() || suppress_popup)
            && let Ok(toast2) = toast.query(&TOAST_NOTIFICATION2_ID)
        {
            if let Some(tag) = tag {
                let _ = call_with_string(&toast2, SLOT_PUT_TAG, tag);
            }
            if let Some(group) = group {
                let _ = call_with_string(&toast2, SLOT_PUT_GROUP, group);
            }
            if suppress_popup {
                // put_SuppressPopup(boolean); a WinRT boolean is one byte.
                unsafe {
                    let put: unsafe extern "system" fn(*mut c_void, u8) -> HRESULT = std::mem::transmute(toast2.slot(SLOT_PUT_SUPPRESS_POPUP));
                    put(toast2.0, 1);
                }
            }
        }
        // IToastNotifier.Show(IToastNotification*)
        check(unsafe {
            let show: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT = std::mem::transmute(n.notifier.slot(SLOT_FIRST));
            show(n.notifier.0, toast.0)
        })
    });
    match result {
        Ok(()) => 0,
        Err(hr) => hr,
    }
}

/// Asks Windows whether this app may currently show toasts.
pub fn query_setting(app_id: &str) -> ToastSetting {
    let setting = with_notifier(app_id, |n| {
        let mut value = 0i32;
        check(unsafe {
            let get: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT = std::mem::transmute(n.notifier.slot(SLOT_NOTIFIER_SETTING));
            get(n.notifier.0, &mut value)
        })?;
        Ok(value)
    });
    match setting {
        Ok(0) => ToastSetting::Enabled,
        Ok(1) => ToastSetting::DisabledForApplication,
        Ok(2) => ToastSetting::DisabledForUser,
        Ok(3) => ToastSetting::DisabledByGroupPolicy,
        Ok(4) => ToastSetting::DisabledByManifest,
        _ => ToastSetting::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_thread_that_never_used_com_can_activate() {
        // The tray app shows toasts from a UI thread that may never have created a control.
        let activated = std::thread::spawn(|| activate("Windows.Data.Xml.Dom.XmlDocument").map(|_| ())).join().unwrap();
        assert_eq!(activated, Ok(()));
        let found = std::thread::spawn(|| factory("Windows.UI.Notifications.ToastNotification", &TOAST_FACTORY_ID).map(|_| ())).join().unwrap();
        assert_eq!(found, Ok(()));
    }
}

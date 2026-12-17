//! The Save As dialog (C#'s SaveFileDialog with a filter, a file name and the overwrite prompt).

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::Controls::Dialogs::{GetSaveFileNameW, OFN_EXPLORER, OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW};

/// Asks where to save; `filter` uses WinForms' "Name|*.ext" form. `None` when the user cancels.
pub fn save(owner: HWND, filter: &str, file_name: &str, default_extension: &str) -> Option<String> {
    let mut filter_units: Vec<u16> = filter.replace('|', "\0").encode_utf16().collect();
    filter_units.extend([0, 0]);
    let mut buffer = vec![0u16; 1024];
    for (slot, unit) in buffer.iter_mut().zip(file_name.encode_utf16().take(1023)) {
        *slot = unit;
    }
    let extension: Vec<u16> = default_extension.encode_utf16().chain(std::iter::once(0)).collect();
    let mut dialog: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    dialog.lStructSize = size_of::<OPENFILENAMEW>() as u32;
    dialog.hwndOwner = owner;
    dialog.lpstrFilter = filter_units.as_ptr();
    dialog.nFilterIndex = 1;
    dialog.lpstrFile = buffer.as_mut_ptr();
    dialog.nMaxFile = buffer.len() as u32;
    dialog.lpstrDefExt = extension.as_ptr();
    dialog.Flags = OFN_EXPLORER | OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;
    if unsafe { GetSaveFileNameW(&mut dialog) } == 0 {
        return None;
    }
    let length = buffer.iter().position(|&u| u == 0).unwrap_or(buffer.len());
    Some(String::from_utf16_lossy(&buffer[..length]))
}

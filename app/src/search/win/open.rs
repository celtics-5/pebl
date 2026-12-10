//! Opening a result and showing it in Explorer, each on a short-lived thread (the shell can block).

use std::{os::windows::ffi::OsStrExt, path::PathBuf};
use windows::{
    Win32::{
        System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoTaskMemFree, CoUninitialize},
        UI::{
            Shell::{SHOpenFolderAndSelectItems, SHParseDisplayName, ShellExecuteW},
            WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow, SW_SHOWNORMAL},
        },
    },
    core::PCWSTR,
};

fn run(path: PathBuf, action: fn(PCWSTR, PCWSTR) -> bool) {
    // Called on the input that asked for it, so whatever opens may come to the front.
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
    let _ = std::thread::Builder::new().name("pebl-open".into()).spawn(move || {
        let wide = |p: &std::path::Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<u16>>();
        let file = wide(&path);
        let folder = path.parent().map(wide).unwrap_or_else(|| vec![0]);
        unsafe {
            if CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).is_ok() {
                // Nothing opened (the file is gone, or no app for it): focus goes back where it was.
                if !action(PCWSTR(file.as_ptr()), PCWSTR(folder.as_ptr())) {
                    crate::clipboard::restore_foreground();
                }
                CoUninitialize();
            }
        }
    });
}

/// Opens a file, app or folder the way Explorer would. A file that is gone does nothing.
pub fn open(path: PathBuf) {
    run(path, |file, folder| unsafe {
        // The default verb, as a double click in Explorer; values up to 32 are errors.
        ShellExecuteW(None, PCWSTR::null(), file, PCWSTR::null(), folder, SW_SHOWNORMAL).0 as usize > 32
    });
}

/// Explorer on the item's folder with the item selected.
pub fn reveal(path: PathBuf) {
    run(path, |file, _| unsafe {
        let mut item = std::ptr::null_mut();
        if SHParseDisplayName(file, None, &mut item, 0, None).is_err() {
            return false;
        }
        let shown = SHOpenFolderAndSelectItems(item, None, 0).is_ok();
        CoTaskMemFree(Some(item as *const _));
        shown
    });
}

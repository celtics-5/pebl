//! Dragging a clipboard entry out of its panel into another app. The shell builds the data object, so copied files
//! and a saved image drag as real files (with Explorer's own drag image), and every format a paste would get rides
//! along (`clipboard::win::entry_formats`). Esc or the right button cancels (the island never has the keyboard, so
//! Esc is read directly), and so does letting go over where the drag began (the Clipboard square or panel), which
//! shows the no-drop cursor. Nothing exists or runs outside a drag.

use std::{mem::ManuallyDrop, os::windows::ffi::OsStrExt, path::{Path, PathBuf}};
use windows::{
    Win32::{
        Foundation::{DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, GlobalFree, HGLOBAL, HWND, POINT, RECT},
        System::{
            Com::{CoTaskMemFree, DVASPECT_CONTENT, FORMATETC, IDataObject, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL},
            Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock},
            Ole::{DROPEFFECT, DROPEFFECT_COPY, IDropSource, IDropSource_Impl, OleInitialize},
            SystemServices::{MK_LBUTTON, MK_RBUTTON, MODIFIERKEYS_FLAGS},
        },
        UI::{
            Input::KeyboardAndMouse::{GetAsyncKeyState, ReleaseCapture, VK_ESCAPE},
            Shell::{Common::ITEMIDLIST, ILFindLastID, SHCreateDataObject, SHDoDragDrop, SHParseDisplayName},
            WindowsAndMessaging::{GetCursorPos, IDC_NO, LoadCursorW, SetCursor},
        },
    },
    core::{BOOL, HRESULT, PCWSTR, implement},
};

/// The drag's source: drops on release, cancels on Esc, the right button, or a release over `home` (where the drag
/// began, screen pixels).
#[implement(IDropSource)]
struct Source {
    home: RECT,
}

impl Source {
    fn over_home(&self) -> bool {
        let mut p = POINT::default();
        // SAFETY: p is a live output.
        unsafe { GetCursorPos(&mut p) }.is_ok() && p.x >= self.home.left && p.x < self.home.right && p.y >= self.home.top && p.y < self.home.bottom
    }
}

impl IDropSource_Impl for Source_Impl {
    fn QueryContinueDrag(&self, escape: BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
        // SAFETY: a plain key-state read.
        let esc = escape.as_bool() || unsafe { GetAsyncKeyState(VK_ESCAPE.0 as i32) } < 0;
        if esc || keys.0 & MK_RBUTTON.0 != 0 {
            DRAGDROP_S_CANCEL
        } else if keys.0 & MK_LBUTTON.0 == 0 {
            if self.over_home() { DRAGDROP_S_CANCEL } else { DRAGDROP_S_DROP }
        } else {
            HRESULT(0)
        }
    }

    fn GiveFeedback(&self, _: DROPEFFECT) -> HRESULT {
        if self.over_home() {
            // Back where it came from: nothing will happen here.
            // SAFETY: a system cursor; shared, never freed.
            unsafe { SetCursor(LoadCursorW(None, IDC_NO).ok()) };
            return HRESULT(0);
        }
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

const CF_HDROP: u32 = 15;

/// Runs a drag of these formats and files from the island's window until the drop or a cancel; `home` (screen pixels)
/// is where it began. False if it could not start. Blocks: Windows runs the drag's own message loop.
pub fn run(hwnd: HWND, formats: Vec<(u32, Vec<u8>)>, files: Vec<PathBuf>, home: RECT) -> bool {
    // OLE on the island's thread, once (nothing else on it uses COM).
    thread_local!(static OLE: bool = unsafe { OleInitialize(None).is_ok() });
    if !OLE.with(|ok| *ok) {
        return false;
    }
    // SAFETY: the item lists live until the data object has copied them; the data object owns each HGLOBAL it takes.
    unsafe {
        let (data, from_items) = match items_object(&files) {
            Some(data) => (data, true),
            None => match SHCreateDataObject::<_, IDataObject>(None, None, None::<&IDataObject>) {
                Ok(data) => (data, false),
                Err(_) => return false,
            },
        };
        for (format, bytes) in formats {
            // Shell items already carry the file list.
            if !(from_items && format == CF_HDROP) {
                set(&data, format, &bytes);
            }
        }
        let _ = ReleaseCapture();
        let source: IDropSource = Source { home }.into();
        SHDoDragDrop(Some(hwnd), &data, &source, DROPEFFECT_COPY).is_ok()
    }
}

/// The shell's data object for files in one folder (what Explorer itself drags); None for none, or for several folders
/// (then the plain file list does).
unsafe fn items_object(files: &[PathBuf]) -> Option<IDataObject> {
    let parent = files.first()?.parent()?;
    if files.iter().any(|f| f.parent() != Some(parent)) {
        return None;
    }
    struct Pidl(*mut ITEMIDLIST);
    impl Drop for Pidl {
        fn drop(&mut self) {
            unsafe { CoTaskMemFree(Some(self.0 as *const _)) };
        }
    }
    let parse = |path: &Path| -> Option<Pidl> {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut pidl = std::ptr::null_mut();
        unsafe { SHParseDisplayName(PCWSTR(wide.as_ptr()), None, &mut pidl, 0, None) }.ok()?;
        Some(Pidl(pidl))
    };
    let folder = parse(parent)?;
    let items: Vec<Pidl> = files.iter().map(|f| parse(f)).collect::<Option<_>>()?;
    let children: Vec<*const ITEMIDLIST> = items.iter().map(|p| unsafe { ILFindLastID(p.0) } as *const ITEMIDLIST).collect();
    unsafe { SHCreateDataObject(Some(folder.0 as *const ITEMIDLIST), Some(&children), None::<&IDataObject>) }.ok()
}

/// Adds one format, its bytes copied into memory the data object then owns.
unsafe fn set(data: &IDataObject, format: u32, bytes: &[u8]) {
    unsafe {
        let Ok(memory) = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1)) else { return };
        let target = GlobalLock(memory) as *mut u8;
        if target.is_null() {
            let _ = GlobalFree(Some(memory));
            return;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), target, bytes.len());
        let _ = GlobalUnlock(memory);
        let format_etc = FORMATETC { cfFormat: format as u16, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 };
        let medium = STGMEDIUM { tymed: TYMED_HGLOBAL.0 as u32, u: STGMEDIUM_0 { hGlobal: HGLOBAL(memory.0) }, pUnkForRelease: ManuallyDrop::new(None) };
        if data.SetData(&format_etc, &medium, true).is_err() {
            let _ = GlobalFree(Some(memory));
        }
    }
}

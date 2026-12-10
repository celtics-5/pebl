//! Opens the same Snipping Tool overlay as Win+Shift+S. The plain URI reports no completion, so a foreground
//! WinEvent hook (no polling) ends the capture when the overlay loses the foreground.
use std::cell::Cell;
use windows::{Foundation::Uri, System::Launcher,
    Win32::{Foundation::{CloseHandle, HWND}, System::{Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED},
        Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION}},
        UI::{Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK}, WindowsAndMessaging::*}},
    core::{HSTRING, PWSTR}};

pub const CAPTURE_URI: &str = "ms-screenclip:";

pub fn open(completed: impl FnOnce(Result<(), String>) + Send + 'static) {
    let done = std::sync::Arc::new(std::sync::Mutex::new(Some(completed)));
    let worker_done = done.clone();
    let spawned = std::thread::Builder::new().name("pebl-snipping".into()).spawn(move || {
        let result = capture().map_err(|error| error.to_string());
        if let Some(done) = worker_done.lock().unwrap_or_else(|e| e.into_inner()).take() { done(result); }
    });
    if let Err(error) = spawned && let Some(done) = done.lock().unwrap_or_else(|e| e.into_inner()).take() { done(Err(error.to_string())); }
}

thread_local! {
    /// The overlay window once it has taken the foreground.
    static OVERLAY: Cell<Option<isize>> = const { Cell::new(None) };
    /// Hide/destroy hook on the overlay's process: cancelling (X, Esc) can close it without any new foreground window.
    static CLOSED: Cell<Option<HWINEVENTHOOK>> = const { Cell::new(None) };
}

fn watch(overlay: HWND) {
    OVERLAY.set(Some(overlay.0 as isize));
    let mut pid = 0;
    // SAFETY: an out-of-context hook on this worker's thread, unhooked in `capture`.
    unsafe {
        GetWindowThreadProcessId(overlay, Some(&mut pid));
        CLOSED.set(Some(SetWinEventHook(EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE, None, Some(closed), pid, 0, WINEVENT_OUTOFCONTEXT)));
    }
}

unsafe extern "system" fn closed(_: HWINEVENTHOOK, event: u32, hwnd: HWND, object: i32, _: i32, _: u32, _: u32) {
    if event != EVENT_OBJECT_SHOW && object == OBJID_WINDOW.0 && OVERLAY.get() == Some(hwnd.0 as isize) {
        unsafe { PostQuitMessage(0) }
    }
}

fn is_snipping(hwnd: HWND) -> bool {
    let name = process_name(hwnd);
    name.ends_with("\\screenclippinghost.exe") || name.ends_with("\\snippingtool.exe")
}

fn process_name(hwnd: HWND) -> String {
    let mut pid = 0;
    // SAFETY: plain queries on a foreign window/process; the handle is closed below.
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return String::new() };
        let mut buf = [0u16; 260]; let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(process);
        if ok { String::from_utf16_lossy(&buf[..len as usize]).to_ascii_lowercase() } else { String::new() }
    }
}

unsafe extern "system" fn foreground(_: HWINEVENTHOOK, _: u32, hwnd: HWND, _: i32, _: i32, _: u32, _: u32) {
    match OVERLAY.get() {
        None if is_snipping(hwnd) => watch(hwnd),
        // Anything else in front (another app, or Snipping Tool's editor window) means the overlay has closed.
        Some(overlay) if overlay != hwnd.0 as isize => unsafe { PostQuitMessage(0) },
        _ => {}
    }
}

fn capture() -> windows::core::Result<()> {
    // SAFETY: this new worker owns its COM apartment, hook and timer; nothing crosses threads.
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()?; }
    struct Apartment;
    impl Drop for Apartment { fn drop(&mut self) { unsafe { CoUninitialize(); } } }
    let _apartment = Apartment;
    unsafe {
        let hook = SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, None, Some(foreground), 0, 0, WINEVENT_OUTOFCONTEXT);
        let launched = Launcher::LaunchUriAsync(&Uri::CreateUri(&HSTRING::from(CAPTURE_URI))?).and_then(|op| op.join());
        if !matches!(launched, Ok(true)) {
            let _ = UnhookWinEvent(hook);
            return Err(launched.err().unwrap_or_else(|| windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL)));
        }
        let foreground_now = GetForegroundWindow();
        if is_snipping(foreground_now) { watch(foreground_now); }
        // One-shot guard: if the overlay never takes the foreground within 5 s, give the island back.
        let timer = SetTimer(None, 0, 5000, None);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_TIMER {
                let _ = KillTimer(None, timer);
                if OVERLAY.get().is_none() { break; }
            }
            DispatchMessageW(&msg);
        }
        let _ = KillTimer(None, timer);
        let _ = UnhookWinEvent(hook);
        if let Some(closed) = CLOSED.take() { let _ = UnhookWinEvent(closed); }
    }
    Ok(())
}

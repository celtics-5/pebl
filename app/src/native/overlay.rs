//! Click-through except over the island, hover detection, and hiding for fullscreen on the island's monitor.
//! Nothing polls while the island is closed:
//! - an invisible sensor window (no content, so DWM draws nothing) lies over the idle island and gets the mouse; the
//!   thread sleeps in `GetMessageW` until the pointer reaches it. Open, the island window itself is input-opaque and
//!   pokes this thread on each pointer move; a slow poll only catches a flick straight out of the window.
//! - fullscreen: the sensor is an appbar (no reserved space) for explorer's ABN_FULLSCREENAPP, plus foreground changes;
//!   each one re-checks fullscreen a few times as it settles.
//! - a locked session or a display that is off hides the island too (no waveform/marquee frames, no weather fetch).

use super::{Event, monitor};
use std::{
    cell::Cell,
    sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering::Relaxed},
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::{
            Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute},
            Gdi::{GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow},
        },
        System::{
            LibraryLoader::GetModuleHandleW,
            Power::{POWERBROADCAST_SETTING, RegisterPowerSettingNotification},
            RemoteDesktop::{NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification},
        },
        UI::{
            Accessibility::{HWINEVENTHOOK, SetWinEventHook},
            Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent},
            Shell::{ABM_NEW, ABM_REMOVE, ABN_FULLSCREENAPP, APPBARDATA, QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN, SHAppBarMessage, SHQueryUserNotificationState},
            WindowsAndMessaging::*,
        },
    },
    core::{GUID, w},
};

/// Half-width (DIPs, with a little slack) of the collapsed island, which changes with the weather layout.
static IDLE_HALF_WIDTH: AtomicU32 = AtomicU32::new(98);
/// The sensor window (0 until created); other threads post to it.
static SENSOR: AtomicIsize = AtomicIsize::new(0);
/// A poke is queued (pointer moves arrive far faster than they need checking).
static POKED: AtomicBool = AtomicBool::new(false);
/// Explorer's "TaskbarCreated" broadcast (explorer restarted: the appbar must be registered again).
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
/// The Lens results hold the island open wherever the pointer is (no hover check, no poll).
static CAPTURING: AtomicBool = AtomicBool::new(false);
static PINNED: AtomicBool = AtomicBool::new(false);
static MANUAL_PIN: AtomicBool = AtomicBool::new(false);

const WM_PLACE: u32 = WM_APP + 1;
const WM_POKE: u32 = WM_APP + 2;
const WM_APPBAR: u32 = WM_APP + 3;
/// Ends the `GetMessageW` wait after work done inside it (sent messages, the foreground event), which do not return.
const WM_WAKE: u32 = WM_APP + 4;
const WM_MOVED: u32 = WM_APP + 5;
const WM_PIN: u32 = WM_APP + 6;
const WM_CAPTURE: u32 = WM_APP + 7;
const TIMER_POLL: usize = 1;
const TIMER_SCREEN: usize = 2;
const TIMER_HOVER: usize = 3;
/// Re-stacks the island so DWM rebuilds its backdrop (see `restack`).
const TIMER_BACKDROP: usize = 4;
static ISLAND: AtomicIsize = AtomicIsize::new(0);
const OPEN_DELAY_MS: u32 = 80;
const CLOSE_DELAY_MS: u32 = 250;
/// Open: fallback poll for a pointer that left the window without a move inside it.
const POLL_MS: u32 = 50;
/// Check immediately, then at about 300 and 1200 ms after the event.
const SCREEN_RECHECK_MS: [u32; 2] = [300, 900];

// Island rects in DIPs, centered horizontally, from the window top (idle covers both modes; expanded = open card).
const IDLE_HEIGHT: f64 = 50.0;
/// What still holds the island open around the open card: half-width from the centre, and room below it (the pill's top
/// gap included).
const EXPANDED: (f64, f64) = (304.0, 12.0);
/// The open view's height (the home card and the clipboard panel differ).
static OPEN_HEIGHT: AtomicU32 = AtomicU32::new(0);

const ENTER: u8 = 1;
const CHECK: u8 = 2;
const SCREEN: u8 = 4;
const PLACE: u8 = 8;
const SCREEN_TIMER: u8 = 16;
const LEAVE: u8 = 32;
const HOVER_TIMER: u8 = 64;
const CAPTURE_CHANGE: u8 = 128;
thread_local! {
    /// What the messages since the last pass asked for.
    static FLAGS: Cell<u8> = const { Cell::new(0) };
    /// The session is locked / the console display is off (nobody can see the island).
    static LOCKED: Cell<bool> = const { Cell::new(false) };
    static DISPLAY_OFF: Cell<bool> = const { Cell::new(false) };
}

/// GUID_CONSOLE_DISPLAY_STATE (winnt.h): 0 off, 1 on, 2 dimmed.
const CONSOLE_DISPLAY_STATE: GUID = GUID::from_u128(0x6fe69556_704a_47a0_8f24_c28d936fda47);
const WTS_SESSION_LOCK: usize = 7;
const WTS_SESSION_UNLOCK: usize = 8;
fn flag(f: u8) {
    FLAGS.with(|c| c.set(c.get() | f));
}

fn post(msg: u32) {
    let sensor = SENSOR.load(Relaxed);
    if sensor != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(sensor as *mut _)), msg, WPARAM(0), LPARAM(0));
        }
    }
}

pub fn set_open_height(height: f32) {
    OPEN_HEIGHT.store(height as u32, Relaxed);
}

pub fn set_idle_width(width: f32) {
    let half = (width / 2.0 + 8.0) as u32;
    if IDLE_HALF_WIDTH.swap(half, Relaxed) != half {
        post(WM_PLACE);
    }
}

/// The island window saw the pointer (it only gets input while open): check hover now.
pub fn poke() {
    if !POKED.swap(true, Relaxed) {
        post(WM_POKE);
    }
}

/// Holds the island open (as if hovered) until unpinned; then the pointer decides again.
pub fn pin(on: bool) {
    if PINNED.swap(on, Relaxed) != on {
        post(WM_PIN);
    }
}

/// Whether something holds the island open (`pin`).
pub fn pinned() -> bool {
    PINNED.load(Relaxed)
}

pub fn set_capture(on: bool) {
    CAPTURING.store(on, Relaxed);
    post(WM_CAPTURE);
}

pub fn set_manual_pin(on: bool) {
    if MANUAL_PIN.swap(on, Relaxed) != on {
        post(WM_PIN);
    }
}

/// The app closed the island on its own (image results ended away from the card): forget the open state at once and
/// re-arm the hover sensor, instead of waiting for the pointer to leave a card that is no longer there.
pub fn reset_hover() {
    RESET_HOVER.store(true, Relaxed);
    post(WM_WAKE);
}
static RESET_HOVER: AtomicBool = AtomicBool::new(false);

pub fn manually_pinned() -> bool {
    MANUAL_PIN.load(Relaxed)
}

/// Whether the pointer is on the normal open card (the area that holds an unpinned island open).
pub fn pointer_over_card(hwnd: HWND) -> bool {
    let mut point = POINT::default();
    match (unsafe { GetCursorPos(&mut point) }, place(hwnd)) {
        (Ok(()), Some(geometry)) => over_card(point, geometry),
        _ => false,
    }
}

fn over_card(point: POINT, (rect, scale): (RECT, f64)) -> bool {
    let width = (rect.right - rect.left) as f64;
    let x = (point.x - rect.left) as f64 / scale - width / scale / 2.0;
    let y = (point.y - rect.top) as f64 / scale;
    x.abs() <= EXPANDED.0 && (0.0..=f64::from(OPEN_HEIGHT.load(Relaxed)) + EXPANDED.1).contains(&y)
}

/// The UI thread placed the island and published its monitor and scale.
pub fn moved() {
    post(WM_MOVED);
}

/// Unregisters the appbar (explorer would otherwise keep a dead entry until it notices).
pub fn shutdown() {
    let sensor = SENSOR.swap(0, Relaxed);
    if sensor != 0 {
        appbar(HWND(sensor as *mut _), ABM_REMOVE);
    }
}

fn appbar(sensor: HWND, message: u32) {
    let mut data = APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, hWnd: sensor, uCallbackMessage: WM_APPBAR, ..Default::default() };
    unsafe { SHAppBarMessage(message, &mut data) };
}

fn fullscreen_app_active() -> bool {
    // Our own region overlay covers the whole desktop and reads as "busy": hiding for it made the island pop back in up
    // to 500 ms after the overlay closed instead of fading in (it is invisible while the overlay is up anyway).
    // SAFETY: These queries don't retain the PID output or dereference either opaque handle.
    unsafe {
        let foreground = GetForegroundWindow();
        if foreground.is_invalid() {
            return false;
        }
        let mut pid = 0;
        GetWindowThreadProcessId(foreground, Some(&mut pid));
        let island_monitor = monitor::island_monitor();
        pid != 0 && pid != std::process::id() && !island_monitor.is_invalid()
            && MonitorFromWindow(foreground, MONITOR_DEFAULTTONEAREST) == island_monitor
            // The shell can report normal notification state for fullscreen on a secondary monitor.
            && (SHQueryUserNotificationState().is_ok_and(|state| {
                state == QUNS_BUSY || state == QUNS_RUNNING_D3D_FULL_SCREEN || state == QUNS_PRESENTATION_MODE
            }) || covers_monitor(foreground, island_monitor))
    }
}

fn covers_monitor(hwnd: HWND, monitor: HMONITOR) -> bool {
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    let mut frame = RECT::default();
    // SAFETY: The handles are opaque. Each output buffer is writable and sized for its query.
    // The wide literals have static, NUL-terminated storage.
    unsafe {
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return false;
        }
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut frame as *mut RECT).cast(),
            size_of::<RECT>() as u32,
        ).is_err() && GetWindowRect(hwnd, &mut frame).is_err() {
            return false;
        }
        let style = WINDOW_STYLE(GetWindowLongW(hwnd, GWL_STYLE) as u32);
        if !fullscreen_frame(frame, info.rcMonitor, style) {
            return false;
        }
        let mut class = [0u16; 256];
        let len = GetClassNameW(hwnd, &mut class) as usize;
        let class = &class[..len];
        len != 0
            && class != w!("Progman").as_wide()
            && class != w!("WorkerW").as_wide()
            && class != w!("Shell_TrayWnd").as_wide()
            && class != w!("Shell_SecondaryTrayWnd").as_wide()
    }
}

fn fullscreen_frame(frame: RECT, monitor: RECT, style: WINDOW_STYLE) -> bool {
    // A full caption disqualifies both maximized and restored windows.
    style & WS_CAPTION != WS_CAPTION
        && frame.left <= monitor.left && frame.top <= monitor.top
        && frame.right >= monitor.right && frame.bottom >= monitor.bottom
}

/// Read the window rect and scale chosen by the UI thread.
fn place(hwnd: HWND) -> Option<(RECT, f64)> {
    let mut rect = RECT::default();
    // SAFETY: rect is writable for the duration of the query.
    unsafe { GetWindowRect(hwnd, &mut rect) }.ok()?;
    Some((rect, f64::from(monitor::island_scale_now())))
}

fn set_click_through(hwnd: HWND, on: bool) {
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let wanted = if on { style | WS_EX_TRANSPARENT.0 as isize } else { style & !(WS_EX_TRANSPARENT.0 as isize) };
        if wanted != style {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, wanted);
        }
    }
}

/// Shows the sensor over the idle island's hit area, or hides it.
fn show_sensor(sensor: HWND, geometry: Option<(RECT, f64)>, show: bool) {
    unsafe {
        match geometry {
            Some((rect, scale)) if show => {
                let half = (IDLE_HALF_WIDTH.load(Relaxed) as f64 * scale).round() as i32;
                let center = rect.left + (rect.right - rect.left) / 2;
                let height = (IDLE_HEIGHT * scale).round() as i32 + 1;
                let _ = SetWindowPos(sensor, Some(HWND_TOPMOST), center - half, rect.top, 2 * half + 1, height, SWP_NOACTIVATE | SWP_SHOWWINDOW);
            }
            _ => {
                let _ = ShowWindow(sensor, SW_HIDE);
            }
        }
    }
}

unsafe extern "system" fn sensor_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEMOVE => flag(ENTER),
        super::MOUSE_LEAVE => flag(LEAVE),
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_POKE => {
            POKED.store(false, Relaxed);
            flag(CHECK);
        }
        WM_TIMER if wparam.0 == TIMER_POLL => flag(CHECK),
        WM_TIMER if wparam.0 == TIMER_SCREEN => flag(SCREEN_TIMER),
        WM_TIMER if wparam.0 == TIMER_HOVER => flag(HOVER_TIMER),
        WM_TIMER if wparam.0 == TIMER_BACKDROP => unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_BACKDROP);
            BACKDROP_PENDING.with(|p| p.set(false));
            restack(island_hwnd());
        },
        // The appbar callback: a fullscreen app opened or closed on this monitor.
        WM_APPBAR if wparam.0 as u32 == ABN_FULLSCREENAPP => flag(SCREEN),
        WM_MOVED => flag(PLACE | SCREEN | CHECK),
        WM_PLACE => flag(PLACE),
        WM_PIN => flag(CHECK),
        WM_CAPTURE => flag(SCREEN | CHECK | CAPTURE_CHANGE),
        WM_WTSSESSION_CHANGE if matches!(wparam.0, WTS_SESSION_LOCK | WTS_SESSION_UNLOCK) => {
            LOCKED.with(|c| c.set(wparam.0 == WTS_SESSION_LOCK));
            flag(SCREEN);
        }
        WM_POWERBROADCAST => {
            let setting = lparam.0 as *const POWERBROADCAST_SETTING;
            if wparam.0 as u32 == PBT_POWERSETTINGCHANGE && !setting.is_null() {
                let setting = unsafe { &*setting };
                if setting.PowerSetting == CONSOLE_DISPLAY_STATE && setting.DataLength >= 1 {
                    DISPLAY_OFF.with(|c| c.set(setting.Data[0] == 0));
                    flag(SCREEN);
                }
            }
            if unsafe { InSendMessage() }.as_bool() {
                post(WM_WAKE);
            }
            return LRESULT(1);
        }
        m if m != 0 && m == TASKBAR_CREATED.load(Relaxed) => {
            appbar(hwnd, ABM_NEW);
            flag(SCREEN | PLACE);
        }
        WM_WAKE => {}
        _ => return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
    if unsafe { InSendMessage() }.as_bool() {
        post(WM_WAKE);
    }
    LRESULT(0)
}

thread_local! {
    /// Window-movement hook, installed only while some window is being dragged or resized.
    static DRAG_HOOK: Cell<Option<HWINEVENTHOOK>> = const { Cell::new(None) };
    static BACKDROP_PENDING: Cell<bool> = const { Cell::new(false) };
    /// The island's rect for this drag, and whether the dragged window overlapped it at its last report.
    static DRAG: Cell<(RECT, bool)> = const { Cell::new((RECT { left: 0, top: 0, right: 0, bottom: 0 }, false)) };
}

fn sensor_hwnd() -> HWND { HWND(SENSOR.load(Relaxed) as *mut _) }
fn island_hwnd() -> HWND { HWND(ISLAND.load(Relaxed) as *mut _) }

/// Only a see-through, visible island can show stale backdrop pixels.
fn backdrop_matters() -> bool {
    super::glass::VISIBLE.load(Relaxed) && unsafe { IsWindowVisible(island_hwnd()).as_bool() }
}

fn overlaps(hwnd: HWND, island: RECT) -> bool {
    let mut r = RECT::default();
    let ok = unsafe { GetWindowRect(hwnd, &mut r).is_ok() };
    ok && r.left < island.right && island.left < r.right && r.top < island.bottom && island.top < r.bottom
}

/// Schedules one re-stack after `ms`; requests while one is pending collapse into it (about once per frame
/// during drags, so stale pixels last at most a frame or two).
fn backdrop_soon(ms: u32) {
    if BACKDROP_PENDING.with(|p| p.replace(true)) { return; }
    unsafe { SetTimer(Some(sensor_hwnd()), TIMER_BACKDROP, ms, None); }
}

unsafe extern "system" fn on_move_start(_: HWINEVENTHOOK, _: u32, hwnd: HWND, _: i32, _: i32, _: u32, _: u32) {
    if !backdrop_matters() { return; }
    let mut island = RECT::default();
    if unsafe { GetWindowRect(island_hwnd(), &mut island) }.is_err() { return; }
    DRAG.with(|d| d.set((island, overlaps(hwnd, island))));
    if DRAG_HOOK.with(Cell::get).is_none() {
        let hook = unsafe { SetWinEventHook(EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE, None, Some(on_location), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS) };
        if !hook.is_invalid() { DRAG_HOOK.with(|h| h.set(Some(hook))); }
    }
}

unsafe extern "system" fn on_location(_: HWINEVENTHOOK, _: u32, hwnd: HWND, object: i32, child: i32, _: u32, _: u32) {
    // Windows only (the cursor and carets report location changes too).
    if object != OBJID_WINDOW.0 || child != 0 { return; }
    let (island, was) = DRAG.with(Cell::get);
    let now = overlaps(hwnd, island);
    if now != was { DRAG.with(|d| d.set((island, now))); }
    // Over the island, or just left it: the only moves that can leave stale pixels behind the glass.
    if now || was { backdrop_soon(16); }
}

unsafe extern "system" fn on_move_end(_: HWINEVENTHOOK, _: u32, hwnd: HWND, _: i32, _: i32, _: u32, _: u32) {
    if let Some(hook) = DRAG_HOOK.with(|h| h.take()) { let _ = unsafe { windows::Win32::UI::Accessibility::UnhookWinEvent(hook) }; }
    let (island, was) = DRAG.with(|d| d.replace((RECT::default(), false)));
    if !backdrop_matters() || !(was || overlaps(hwnd, island)) { return; }
    // Clear at once on release, then once more after the compositor has settled the final position.
    restack(island_hwnd());
    unsafe { let _ = KillTimer(Some(sensor_hwnd()), TIMER_BACKDROP); }
    BACKDROP_PENDING.with(|p| p.set(false));
    backdrop_soon(100);
}

unsafe extern "system" fn on_foreground(_: HWINEVENTHOOK, _: u32, _: HWND, _: i32, _: i32, _: u32, _: u32) {
    flag(SCREEN);
    post(WM_WAKE);
}

/// DWM's host backdrop can keep stale pixels behind the glass after a window is moved quickly underneath it
/// (a compositor caching bug: neither repaints nor brush changes clear it). Re-inserting the island into the
/// topmost band makes DWM rebuild what lies beneath, with no visible change. Runs once per finished move/resize.
fn restack(island: HWND) {
    unsafe {
        if !backdrop_matters() { return; }
        let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER;
        let _ = SetWindowPos(island, Some(HWND_NOTOPMOST), 0, 0, 0, 0, flags);
        let _ = SetWindowPos(island, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
    }
}

fn create_sensor() -> windows::core::Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = w!("PeblSensor");
        let wc = WNDCLASSW { lpfnWndProc: Some(sensor_proc), hInstance: instance.into(), lpszClassName: class, hCursor: LoadCursorW(None, IDC_ARROW)?, ..Default::default() };
        RegisterClassW(&wc);
        // Not layered: hit-tested by its rect although it draws nothing (no redirection bitmap, no visuals).
        let ex = WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        CreateWindowExW(ex, class, w!("pebl sensor"), WS_POPUP, 0, 0, 1, 1, None, None, Some(instance.into()), None)
    }
}

pub fn start(hwnd: HWND, send: impl Fn(Event) + Send + 'static) {
    let raw = hwnd.0 as isize;
    let _ = std::thread::Builder::new().name("pebl-overlay".into()).spawn(move || {
        if let Err(error) = run(HWND(raw as *mut _), send) {
            eprintln!("pebl overlay: {error}");
        }
    });
}

fn run(hwnd: HWND, send: impl Fn(Event)) -> windows::core::Result<()> {
    let sensor = create_sensor()?;
    ISLAND.store(hwnd.0 as isize, Relaxed);
    SENSOR.store(sensor.0 as isize, Relaxed);
    unsafe {
        TASKBAR_CREATED.store(RegisterWindowMessageW(w!("TaskbarCreated")), Relaxed);
        let _ = SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, None, Some(on_foreground), 0, 0, WINEVENT_OUTOFCONTEXT);
        // Fires once per finished drag/resize, never while idle.
        let _ = SetWinEventHook(EVENT_SYSTEM_MOVESIZESTART, EVENT_SYSTEM_MOVESIZESTART, None, Some(on_move_start), 0, 0, WINEVENT_OUTOFCONTEXT);
        let _ = SetWinEventHook(EVENT_SYSTEM_MOVESIZEEND, EVENT_SYSTEM_MOVESIZEEND, None, Some(on_move_end), 0, 0, WINEVENT_OUTOFCONTEXT);
    }
    appbar(sensor, ABM_NEW);
    unsafe {
        // Both report their current state right away (sent messages, handled before the first wait ends).
        let _ = WTSRegisterSessionNotification(sensor, NOTIFY_FOR_THIS_SESSION);
        let _ = RegisterPowerSettingNotification(HANDLE(sensor.0), &CONSOLE_DISPLAY_STATE, DEVICE_NOTIFY_WINDOW_HANDLE);
    }
    let (mut hovered, mut hidden, mut polling) = (false, false, false);
    let mut hover_deadline = None;
    set_click_through(hwnd, true);
    let mut geometry = place(hwnd);
    show_sensor(sensor, geometry, true);
    let mut rechecks = 0;
    flag(SCREEN);
    let mut msg = MSG::default();
    loop {
        let flags = FLAGS.with(|c| c.replace(0));
        if flags & PLACE != 0 {
            geometry = place(hwnd).or(geometry);
            if !hovered && !hidden {
                show_sensor(sensor, geometry, true);
            }
        }
        if flags & (SCREEN | SCREEN_TIMER) != 0 {
            if flags & SCREEN != 0 {
                rechecks = 0;
            }
            match SCREEN_RECHECK_MS.get(rechecks) {
                Some(&ms) => unsafe {
                    SetTimer(Some(sensor), TIMER_SCREEN, ms, None);
                },
                None => unsafe {
                    let _ = KillTimer(Some(sensor), TIMER_SCREEN);
                },
            }
            rechecks += 1;
            let unseen = CAPTURING.load(Relaxed) || LOCKED.with(Cell::get) || DISPLAY_OFF.with(Cell::get) || fullscreen_app_active();
            if unseen != hidden || flags & CAPTURE_CHANGE != 0 {
                hidden = unseen;
                // Never activate the island: showing it must not take focus from the app the user is in.
                unsafe {
                    let _ = ShowWindow(hwnd, if hidden { SW_HIDE } else { SW_SHOWNOACTIVATE });
                }
                show_sensor(sensor, geometry, !hidden && !hovered);
                send(Event::Hidden(hidden));
            }
        }

        if RESET_HOVER.swap(false, Relaxed) && hovered && !(PINNED.load(Relaxed) || manually_pinned()) {
            hovered = false;
            if hover_deadline.take().is_some() {
                unsafe { let _ = KillTimer(Some(sensor), TIMER_HOVER); }
            }
            set_click_through(hwnd, true);
            show_sensor(sensor, geometry, !hidden);
        }
        // A leave ends the current dwell, even if another enter follows before the deadline.
        if !hovered && flags & LEAVE != 0 && hover_deadline.take().is_some() {
            unsafe { let _ = KillTimer(Some(sensor), TIMER_HOVER); }
        }
        // Closed: the sensor saw the pointer. Open: check the pointer against the open card.
        let pinned = PINNED.load(Relaxed) || manually_pinned();
        let over = if hidden {
            false
        } else if pinned {
            true
        } else if !hovered {
            let pending = hover_deadline.is_some();
            if (pending && flags & HOVER_TIMER != 0) || (!pending && flags & ENTER != 0) {
                let mut point = POINT::default();
                unsafe { GetCursorPos(&mut point).is_ok() && WindowFromPoint(point) == sensor }
            } else {
                pending
            }
        } else if flags & (CHECK | HOVER_TIMER) != 0 || hover_deadline.is_some() {
            let mut point = POINT::default();
            match (unsafe { GetCursorPos(&mut point) }, geometry) {
                (Ok(()), Some(geometry)) => over_card(point, geometry),
                _ => true,
            }
        } else {
            true
        };
        let transition = if over == hovered || hidden || pinned {
            over != hovered
        } else if let Some(deadline) = hover_deadline {
            Instant::now() >= deadline
        } else {
            if !hovered {
                let mut track = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: sensor,
                    dwHoverTime: 0,
                };
                unsafe { let _ = TrackMouseEvent(&mut track); }
            }
            let delay = if hovered { CLOSE_DELAY_MS } else { OPEN_DELAY_MS };
            hover_deadline = Some(Instant::now() + Duration::from_millis(u64::from(delay)));
            unsafe { SetTimer(Some(sensor), TIMER_HOVER, delay, None) == 0 }
        };
        if (transition || over == hovered) && hover_deadline.take().is_some() {
            unsafe { let _ = KillTimer(Some(sensor), TIMER_HOVER); }
        }
        if transition {
            hovered = over;
            if hovered && !pinned {
                // The app the user was in, for the clipboard panel to hand focus back to.
                crate::clipboard::note_foreground();
            }
            // Open: the island window takes the pointer and the sensor steps aside; closed, the reverse.
            set_click_through(hwnd, !hovered);
            show_sensor(sensor, geometry, !hovered && !hidden);
            send(Event::Hover(hovered));
        }
        // Pinned open needs no pointer checks.
        let poll = hovered && !pinned;
        if poll != polling {
            polling = poll;
            unsafe {
                if poll {
                    SetTimer(Some(sensor), TIMER_POLL, POLL_MS, None);
                } else {
                    let _ = KillTimer(Some(sensor), TIMER_POLL);
                }
            }
        }

        // Sleep until the next message (sensor, poke, timer, appbar, foreground event).
        unsafe {
            if GetMessageW(&mut msg, None, 0, 0).0 <= 0 {
                return Ok(());
            }
            DispatchMessageW(&msg);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MONITOR: RECT = RECT { left: 0, top: 0, right: 2560, bottom: 1440 };

    #[test]
    fn accepts_frame_containing_monitor() {
        let frame = RECT { left: -8, top: -8, right: 2568, bottom: 1448 };
        assert!(fullscreen_frame(frame, MONITOR, WS_POPUP));
    }

    #[test]
    fn rejects_partial_cover() {
        let frame = RECT { bottom: 1439, ..MONITOR };
        assert!(!fullscreen_frame(frame, MONITOR, WS_POPUP));
    }

    #[test]
    fn rejects_caption_with_or_without_maximize() {
        assert!(!fullscreen_frame(MONITOR, MONITOR, WS_MAXIMIZE | WS_CAPTION));
        assert!(!fullscreen_frame(MONITOR, MONITOR, WS_CAPTION));
    }

    #[test]
    fn accepts_borderless_window_filling_monitor() {
        assert!(fullscreen_frame(MONITOR, MONITOR, WS_POPUP));
        assert!(fullscreen_frame(MONITOR, MONITOR, WS_POPUP | WS_MAXIMIZE));
    }

    #[test]
    fn caption_requires_both_style_bits() {
        assert!(fullscreen_frame(MONITOR, MONITOR, WS_BORDER));
        assert!(fullscreen_frame(MONITOR, MONITOR, WS_DLGFRAME));
    }

    #[test]
    fn accepts_monitor_with_negative_origin() {
        let monitor = RECT { left: -1920, top: -1080, right: 0, bottom: 0 };
        assert!(fullscreen_frame(monitor, monitor, WS_POPUP));
    }
}

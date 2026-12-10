//! Native (DirectComposition + Direct2D + DirectWrite) island.
//!
//! One UI thread owns the window, the island state and all drawing. Worker threads (media, weather, wallpaper, cursor)
//! send `Event`s and wake it with a posted message. The UI thread renders at the compositor clock only while something
//! moves; otherwise it sleeps until the next message or timer.

pub mod accent;
pub mod anim;
pub mod calc;
pub mod card;
pub mod clip;
mod clip_tile;
pub mod countdown;
#[cfg(target_os = "windows")]
mod drag;
pub mod find;
pub mod gfx;
pub mod glass;
pub mod island;
mod layer;
mod media_app;
pub mod lenshost;
pub mod monitor;
pub mod overlay;
pub mod panel;
mod lyrics;
mod performance;
mod pin_region;
mod soft_blur;
pub mod prefs;
pub mod settings;
pub mod settings_search;
pub mod shot;
mod snipping;
pub mod weather;

use island::{Island, Timer, WIN_H, WIN_W};
use std::{
    io::Write,
    sync::mpsc::{Receiver, Sender, channel},
    time::Instant,
};
use windows::{
    Win32::{
        Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::{
            Dwm::{DWM_TIMING_INFO, DwmFlush, DwmGetCompositionTimingInfo},
            Gdi::ScreenToClient,
        },
        System::{
            LibraryLoader::GetModuleHandleW,
            Threading::{CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateMutexW, CreateWaitableTimerExW, GetCurrentProcess, INFINITE, SetProcessWorkingSetSize, SetWaitableTimer, TIMER_ALL_ACCESS},
        },
        UI::{
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext},
            Input::KeyboardAndMouse::{GetFocus, GetKeyState, ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent},
            WindowsAndMessaging::*,
        },
    },
    core::{PCWSTR, w},
};

/// What worker threads tell the UI thread.
pub enum Event {
    Media(crate::media::MediaState),
    Weather(weather::Update),
    WallAccent(String),
    Hover(bool),
    Hidden(bool),
    /// Test hook (only with PEBL_TRACE): an accent color.
    Accent(String),
    Volume(f32),
    Muted(bool),
    Perf(crate::perf::Sample),
    /// A media control finished: Ok(player accepted) or the error.
    Control(Result<bool, String>),
    ClipNotice(crate::clipboard::Notice),
    ClipCopied(u64, bool),
    /// The region overlay closed; for an image search, the region's JPEG or why it could not be taken (None: cancelled).
    SnipEnded(Result<(), String>),
    ShotEnded(Option<Result<Vec<u8>, String>>),
    /// A reply from Lens helper number .0.
    Lens(u32, crate::lens::Reply),
    Setting(settings::Change),
    /// A calculator result reached the clipboard, or could not.
    CalcCopied(bool),
    Search(crate::search::win::hub::Event),
    Icon(crate::search::win::icons::Icon),
    /// LRCLIB's answer for a track (by its key).
    Lyrics(String, Result<Option<lyrics::Lyrics>, String>),
}

/// Pointer input, queued by the window procedure for the UI loop (DIPs of the window).
enum Input {
    Move(f32, f32),
    Down(f32, f32),
    Up(f32, f32),
    Leave,
    Key(u16, bool),
    Char(u16),
    Wheel(i16, f32, f32),
    Focus(bool),
    /// The mouse capture ended without a release (another window took the pointer).
    Cancel,
    /// A right-click (on release).
    Context(f32, f32),
}

/// The history, for a synchronous write when the session ends.
static FLUSH: std::sync::OnceLock<crate::clipboard::Clipboard> = std::sync::OnceLock::new();

const WM_WAKE: u32 = WM_APP + 1;
/// WM_MOUSELEAVE (winuser.h; not exported by the windows crate's WindowsAndMessaging module).
const MOUSE_LEAVE: u32 = 0x02A3;

/// The UI thread's clock in ms.
struct Clock(Instant);
impl Clock {
    fn now(&self) -> f64 {
        self.0.elapsed().as_secs_f64() * 1000.0
    }
}


fn hand(kind: u8) {
    HAND.with(|h| h.set(kind));
}

fn queue(input: Input) {
    INPUT.with(|q| q.borrow_mut().push(input));
}

/// The client point packed in a mouse message's lparam, in DIPs.
fn client_dips(lparam: LPARAM) -> (f32, f32) {
    let (scale, (x, y)) = (monitor::island_scale_now(), shot::point(lparam));
    (x as f32 / scale, y as f32 / scale)
}

/// Whole wheel notches in what has accumulated (`acc` keeps the remainder).
fn notches(acc: &mut i32, delta: i16) -> i32 {
    *acc += i32::from(delta);
    let steps = *acc / 120;
    *acc %= 120;
    steps
}

thread_local! {
    /// The display layout, a monitor or its DPI changed: place the island again.
    static DPI_CHANGED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static INPUT: std::cell::RefCell<Vec<Input>> = const { std::cell::RefCell::new(Vec::new()) };
    /// The pointer is over something clickable (CSS cursor: pointer).
    static HAND: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
    static PINNED_BOUNDS: std::cell::Cell<Option<gfx::Rect>> = const { std::cell::Cell::new(None) };}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            // The suggested rect is ignored: `place_window` sizes the island from its target monitor.
            WM_DPICHANGED | WM_DISPLAYCHANGE => {
                DPI_CHANGED.with(|c| c.set(true));
                LRESULT(0)
            }
            // Clicks never activate the island (the app the user is in keeps focus).
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_NCHITTEST => {
                let mut rect = RECT::default();
                if GetWindowRect(hwnd, &mut rect).is_ok() {
                    let (scale, (px, py)) = (monitor::island_scale_now(), shot::point(lparam));
                    let (x, y) = ((px - rect.left) as f32 / scale, (py - rect.top) as f32 / scale);
                    if PINNED_BOUNDS.with(|bounds| bounds.get().is_some_and(|r| !r.contains(x, y))) {
                        return LRESULT(HTTRANSPARENT as isize);
                    }
                }
                LRESULT(HTCLIENT as isize)
            }
            WM_RBUTTONUP => {
                let (x, y) = client_dips(lparam);
                queue(Input::Context(x, y));
                LRESULT(0)
            }
            WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP => {
                overlay::poke();
                let (x, y) = client_dips(lparam);
                let input = match msg {
                    WM_MOUSEMOVE => {
                        let mut track = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                        let _ = TrackMouseEvent(&mut track);
                        Input::Move(x, y)
                    }
                    WM_LBUTTONDOWN => {
                        SetCapture(hwnd);
                        Input::Down(x, y)
                    }
                    _ => Input::Up(x, y),
                };
                queue(input);
                // After the release is queued: letting go of the capture reports a lost one at once.
                if msg == WM_LBUTTONUP {
                    let _ = ReleaseCapture();
                }
                LRESULT(0)
            }
            WM_KEYDOWN => {
                let ctrl = GetKeyState(0x11) < 0;
                queue(Input::Key(wparam.0 as u16, ctrl));
                LRESULT(0)
            }
            WM_CHAR => {
                queue(Input::Char(wparam.0 as u16));
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                let (x, y) = shot::point(lparam);
                let mut point = POINT { x, y };
                let _ = ScreenToClient(hwnd, &mut point);
                let scale = monitor::island_scale_now();
                queue(Input::Wheel(((wparam.0 >> 16) & 0xffff) as u16 as i16, point.x as f32 / scale, point.y as f32 / scale));
                LRESULT(0)
            }
            WM_CAPTURECHANGED => {
                queue(Input::Cancel);
                LRESULT(0)
            }
            WM_SETFOCUS | WM_KILLFOCUS => {
                queue(Input::Focus(msg == WM_SETFOCUS));
                LRESULT(0)
            }
            MOUSE_LEAVE => {
                overlay::poke();
                queue(Input::Leave);
                LRESULT(0)
            }
            WM_SETCURSOR => {
                let cursor = match HAND.with(|h| h.get()) {
                    1 => IDC_HAND,
                    2 => IDC_IBEAM,
                    _ => IDC_ARROW,
                };
                let _ = SetCursor(LoadCursorW(None, cursor).ok());
                LRESULT(1)
            }
            // Logoff / shutdown: the process may end right after this returns, so the history is written now.
            WM_ENDSESSION if wparam.0 != 0 => {
                overlay::shutdown();
                if let Some(clip) = FLUSH.get() {
                    clip.flush();
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

/// A press has moved past Windows' drag distance (DIPs at the island's scale).
fn dragged(dx: f32, dy: f32) -> bool {
    let s = monitor::island_scale_now();
    // SAFETY: plain metric reads.
    let (tx, ty) = unsafe { (GetSystemMetrics(SM_CXDRAG) as f32 / s, GetSystemMetrics(SM_CYDRAG) as f32 / s) };
    dx.abs() > tx || dy.abs() > ty
}

/// Drags a clipboard entry out of the island (blocks until the drop or cancel). `home` (window units) is where it
/// began: letting go there again cancels.
#[cfg(target_os = "windows")]
fn drag_out(hwnd: HWND, clip: &crate::clipboard::Clipboard, id: u64, home: gfx::Rect) {
    if let Ok((formats, files)) = clip.drag_payload(id) {
        drag_items(hwnd, formats, files, home);
    }
}

/// Drags formats and files out of the island; see `drag_out`.
#[cfg(target_os = "windows")]
fn drag_items(hwnd: HWND, formats: Vec<(u32, Vec<u8>)>, files: Vec<std::path::PathBuf>, home: gfx::Rect) {
    hand(0);
    let mut window = RECT::default();
    // SAFETY: window is a live output for the island's own window.
    let _ = unsafe { GetWindowRect(hwnd, &mut window) };
    let s = monitor::island_scale_now();
    let px = |v: f32| v * s;
    let home = RECT {
        left: window.left + px(home.x) as i32,
        top: window.top + px(home.y) as i32,
        right: window.left + px(home.x + home.w).ceil() as i32,
        bottom: window.top + px(home.y + home.h).ceil() as i32,
    };
    // Held open while the drag is out (the sensor would see the pointer leave); after it, the pointer decides:
    // brought back and cancelled over the island, it stays open; dropped elsewhere, it closes as usual.
    let held = overlay::pinned();
    overlay::pin(true);
    drag::run(hwnd, formats, files, home);
    overlay::pin(held);
}

fn create_window() -> windows::core::Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = w!("PeblNative");
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: instance.into(), lpszClassName: class, hCursor: LoadCursorW(None, IDC_ARROW)?, ..Default::default() };
        RegisterClassW(&wc);
        // Click-through from the start (layered + transparent).
        let ex = WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT;
        let hwnd = CreateWindowExW(ex, class, w!("pebl"), WS_POPUP, 0, 0, WIN_W as i32, WIN_H as i32, None, None, Some(instance.into()), None)?;
        // A layered window is only shown once it has attributes; full opacity, DirectComposition draws the content.
        SetLayeredWindowAttributes(hwnd, windows::Win32::Foundation::COLORREF(0), 255, LWA_ALPHA)?;
        Ok(hwnd)
    }
}

/// The Lens view's rect (window DIPs) in screen pixels.
fn lens_rect(hwnd: HWND, r: gfx::Rect) -> (i32, i32, i32, i32) {
    let mut win = RECT::default();
    unsafe {
        let _ = GetWindowRect(hwnd, &mut win);
    }
    let s = monitor::island_scale_now();
    let px = |v: f32| (v * s).round() as i32;
    (win.left + px(r.x), win.top + px(r.y), px(r.x + r.w) - px(r.x), px(r.y + r.h) - px(r.y))
}

/// `size` DIPs (600 x 280, bigger during an image search) centered at the top of the chosen monitor (the primary if it
/// is not connected), at that monitor's DPI (shrunk to fit a monitor narrower than the normal window). The only code
/// that moves the island. Returns pixels and scale.
fn place_window(hwnd: HWND, saved: Option<&str>, size: (f32, f32)) -> ((u32, u32), f32) {
    let target = monitor::resolve(saved);
    let scale = monitor::island_scale(target.dpi, target.rect.right - target.rect.left);
    let r = monitor::island_rect(target.rect, scale, size);
    unsafe {
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOACTIVATE);
    }
    monitor::set_island(target.handle, scale);
    overlay::moved();
    (((r.right - r.left) as u32, (r.bottom - r.top) as u32), scale)
}

/// Ends the image search, file search and calculator (`hard`: also when pinned open) before a monitor change or hide.
fn close_popups(island: &mut Island, hard: bool, now: f64) {
    if island.lens_open() {
        island.close_lens(now);
    }
    island.close_find(hard, now);
    island.close_calc(hard, now);
}

/// Runs a paint or surface call; when the device was lost, rebuilds the graphics and the island's device objects and runs it
/// once more. A failed rebuild is left for the next paint to try again (nothing polls).
fn survive(hwnd: HWND, gfx: &mut gfx::Gfx, island: &mut Island, mut call: impl FnMut(&mut gfx::Gfx, &mut Island) -> windows::core::Result<()>) -> windows::core::Result<()> {
    let Err(e) = call(gfx, island) else { return Ok(()) };
    if !gfx::is_lost(&e) {
        return Err(e);
    }
    if gfx.recover(hwnd).is_ok() && island.reset_device(gfx).is_ok() {
        let _ = call(gfx, island);
    }
    Ok(())
}

/// Moves and resizes the window to what the island shows, and its surface with it; the caller paints right after.
/// Flushing first gives the move and the repaint a whole refresh to reach the same composition.
fn fit_window(hwnd: HWND, gfx: &mut gfx::Gfx, island: &mut Island, saved: Option<&str>) -> windows::core::Result<()> {
    unsafe {
        let _ = DwmFlush();
    }
    let (px, scale) = place_window(hwnd, saved, island.window_size());
    survive(hwnd, gfx, island, |gfx, _| gfx.resize(px, scale))?;
    island.set_window((px.0 as f32 / scale, px.1 as f32 / scale));
    Ok(())
}

/// The theme follows the wallpaper: only then the wallpaper is checked.
static WALLPAPER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Checks the wallpaper every 30 s while the theme follows it (a file stat unless it changed) and reports a new
/// accent. A message on the returned channel checks at once and re-reports even an unchanged wallpaper.
fn start_wallpaper(send: impl Fn(Event) + Send + 'static) -> Sender<()> {
    let (kick, kicked) = channel::<()>();
    let _ = std::thread::Builder::new().name("pebl-wallpaper".into()).spawn(move || {
        crate::eco_thread();
        let mut known = String::new();
        loop {
            if WALLPAPER.load(std::sync::atomic::Ordering::Relaxed)
                && let Ok(Some(wall)) = crate::theme::wallpaper_raw(&known)
            {
                let accent = match &wall.color {
                    Some(color) => accent::from_hex(color),
                    None => Some(accent::from_pixels(&wall.rgba)),
                };
                known = wall.key;
                if let Some(accent) = accent {
                    send(Event::WallAccent(accent));
                }
            }
            // Custom theme: sleep until the theme change kicks us instead of waking every 30 s.
            if !WALLPAPER.load(std::sync::atomic::Ordering::Relaxed) {
                if kicked.recv().is_err() {
                    return;
                }
                known.clear();
                continue;
            }
            match kicked.recv_timeout(std::time::Duration::from_secs(30)) {
                Ok(()) => known.clear(),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(_) => return,
            }
        }
    });
    kick
}

/// What the settings window shows. `monitors` is read once per settings open / display change, not per preference.
fn search_view(search: &crate::search::win::hub::Hub) -> settings_search::View {
    settings_search::View { status: search.status(), mode: search.mode(), notice: search.notice() }
}

/// Shows what changed in file search. Returns true if the settings window should hear of it.
fn search_update(update: crate::search::win::hub::Update, search: &crate::search::win::hub::Hub, island: &mut Island, icons: Option<&crate::search::win::icons::Icons>, prefs: &mut prefs::Prefs, now: f64) -> bool {
    if let Some(drive) = update.save_drive {
        prefs.search.scope = if drive { "drive" } else { "user" }.into();
        let _ = prefs.save();
    }
    if update.mode {
        island.find.set_mode(search.mode());
    }
    if update.status {
        island.find.set_status(search.status(), now);
    }
    if let Some((generation, rows)) = update.results {
        let wanted = island.find.set_rows(generation, rows, now);
        if let Some(icons) = icons
            && !wanted.is_empty()
        {
            icons.want(wanted, (find::ICON_DIPS * monitor::island_scale_now()).round() as u32);
        }
    }
    island.dirty_all |= island.find_open();
    update.mode || update.status
}

fn settings_state(prefs: &prefs::Prefs, clip: &crate::clipboard::Clipboard, monitors: &[monitor::Monitor], search: &settings_search::View) -> settings::State {
    let clip_settings = clip.settings();
    let shown = if prefs.theme == "wallpaper" { prefs.wall_accent.clone().unwrap_or_else(|| prefs::DEFAULT_ACCENT.into()) } else { prefs.accent.clone() };
    settings::State {
        theme: prefs.theme.clone(),
        custom_accent: prefs.accent.clone(),
        shown_accent: shown,
        glass: prefs.glass,
        pill_glass: prefs.pill_glass,
        glass_linked: prefs.glass_linked,
        units: prefs.units.clone(),
        clip_paused: clip_settings.paused,
        clip_limit: clip_settings.limit,
        clip_skip_private: clip_settings.skip_private,
        monitor: prefs.monitor.clone(),
        monitors: monitors.to_vec(),
        search: settings_search::State { folders: prefs.search.folders.clone(), excluded: prefs.search.excluded.clone(), view: search.clone() },
    }
}

/// Refreshes the settings window if it is open (the monitor list is only read then).
fn update_settings(prefs: &prefs::Prefs, clip: &crate::clipboard::Clipboard, monitors: &[monitor::Monitor], search: &settings_search::View) {
    if settings::is_open() {
        settings::update(settings_state(prefs, clip, monitors, search));
    }
}

/// Plain text on the Windows clipboard (for Ctrl+V into the search box).
fn clipboard_text() -> Option<String> {
    use windows::Win32::System::{DataExchange::*, Memory::*};
    unsafe {
        OpenClipboard(None).ok()?;
        let text = (|| {
            let handle = GetClipboardData(13).ok()?; // CF_UNICODETEXT
            let global = windows::Win32::Foundation::HGLOBAL(handle.0);
            let ptr = GlobalLock(global) as *const u16;
            if ptr.is_null() {
                return None;
            }
            let mut len = 0;
            while *ptr.add(len) != 0 && len < 4096 {
                len += 1;
            }
            let text = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
            let _ = GlobalUnlock(global);
            Some(text)
        })();
        let _ = CloseClipboard();
        text
    }
}

/// Milliseconds until the next display refresh (DWM's vblank clock) and the refresh period, so animation frames are
/// paced to the display.
pub(super) fn next_vblank_ms() -> (f64, f64) {
    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    const FALLBACK: (f64, f64) = (1000.0 / 60.0, 1000.0 / 60.0);
    let mut info = DWM_TIMING_INFO { cbSize: size_of::<DWM_TIMING_INFO>() as u32, ..Default::default() };
    let (mut now, mut freq) = (0i64, 0i64);
    unsafe {
        if DwmGetCompositionTimingInfo(HWND::default(), &mut info).is_err() || QueryPerformanceCounter(&mut now).is_err() || QueryPerformanceFrequency(&mut freq).is_err() {
            return FALLBACK;
        }
    }
    let period = info.qpcRefreshPeriod as i64;
    if period <= 0 || freq <= 0 {
        return FALLBACK;
    }
    let vblank = info.qpcVBlank as i64;
    let next = vblank + ((now - vblank).div_euclid(period) + 1) * period;
    let ms = 1000.0 / freq as f64;
    ((next - now) as f64 * ms, period as f64 * ms)
}

/// Frame interval while only a marquee (<= ~40 px/s; its layer filters bilinearly): a 60 fps step is about a pixel, and each skipped frame is a repaint and a DWM composition saved.
const SLOW_FRAME_MS: f64 = 1000.0 / 60.0;
#[derive(Clone, Copy)]
enum VolumeCmd {
    Read,
    Rebind,
    Adjust(f32),
    /// To this level (and unmuted): the lyrics panel's slider.
    Set(f32),
    ToggleMute,
}

pub fn run() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let guard = CreateMutexW(None, false, w!("Local\\PeblSingleInstance"));
        if guard.is_ok() && GetLastError() == ERROR_ALREADY_EXISTS {
            return;
        }
        std::mem::forget(guard); // held until the process exits
    }
    if let Err(error) = run_ui() {
        eprintln!("pebl-native: {error}");
    }
}

fn run_ui() -> windows::core::Result<()> {
    let mut prefs = prefs::Prefs::load();
    // The monitor list the settings window shows (read when it opens and on display changes).
    let mut monitors: Vec<monitor::Monitor> = Vec::new();
    let hwnd = create_window()?;
    let (px, scale) = place_window(hwnd, prefs.monitor.as_deref(), (WIN_W, WIN_H));
    let mut gfx = gfx::Gfx::new(hwnd)?;
    gfx.resize(px, scale)?;

    if let Err(error) = gfx.enable_glass(hwnd) { eprintln!("Live glass unavailable; using dark fallback: {error}"); }

    let clock = Clock(Instant::now());
    let wallpaper = prefs.theme == "wallpaper";
    let accent = if wallpaper { prefs.wall_accent.clone().unwrap_or_else(|| prefs::DEFAULT_ACCENT.into()) } else { prefs.accent.clone() };
    // The cached temperature is shown at once if it is recent (main.js: under an hour).
    let temp = prefs.temp.filter(|t| island::now_wall_ms() - t.at < 3600e3).map(|t| t.c);
    let mut island = Island::new(&gfx, &accent, temp, prefs.units == "f")?;
    island.glass_open = prefs.glass as f32 / 100.0;
    island.glass_idle = prefs.pill_glass as f32 / 100.0;
    island.style(clock.now());

    let (tx, rx): (Sender<Event>, Receiver<Event>) = channel();
    let raw = hwnd.0 as isize;
    let sender = move || {
        let tx = tx.clone();
        move |event: Event| {
            if tx.send(event).is_ok() {
                unsafe {
                    let _ = PostMessageW(Some(HWND(raw as *mut _)), WM_WAKE, WPARAM(0), LPARAM(0));
                }
            }
        }
    };
    let media_send = sender();
    let media = crate::media::spawn(std::sync::Arc::new(move |state: &crate::media::MediaState| media_send(Event::Media(state.clone()))), Box::new(|| {})).ok();
    let weather_kick = weather::start(prefs.geo, {
        let send = sender();
        move |update| send(Event::Weather(update))
    });
    WALLPAPER.store(wallpaper, std::sync::atomic::Ordering::Relaxed);
    let wall_kick = start_wallpaper(sender());
    // Clipboard history.
    let clip = crate::clipboard::Clipboard::load(prefs::data_dir().unwrap_or_else(std::env::temp_dir));
    let _ = FLUSH.set(clip.clone());
    island.set_recent(&clip.recent(clip_tile::SHOWN), 0.0);
    crate::clipboard::start_with(clip.clone(), {
        let send = sender();
        move |notice| send(Event::ClipNotice(notice))
    });
    let shot_sender = sender();
    let setting_sender = sender();
    let copy_sender = sender();
    overlay::start(hwnd, sender());
    // Volume reads/writes off the UI thread; coalesce rapid wheel adjustments.
    let volume = {
        let send = sender();
        let (volume_tx, volume_rx) = channel::<VolumeCmd>();
        let changed = volume_tx.clone();
        let device_changed = volume_tx.clone();
        let _ = std::thread::Builder::new().name("pebl-volume".into()).spawn(move || {
            let mut monitor = crate::volume::Monitor::new(
                move || { let _ = changed.send(VolumeCmd::Read); },
                move || { let _ = device_changed.send(VolumeCmd::Rebind); },
            ).map_err(|error| eprintln!("Volume notifications: {error}")).ok();
            while let Ok(mut request) = volume_rx.recv() {
                loop {
                    let next = volume_rx.try_recv().ok();
                    if let (VolumeCmd::Adjust(steps), Some(VolumeCmd::Adjust(more))) = (&mut request, &next)
                        && steps.signum() == more.signum() {
                        *steps += more;
                        continue;
                    }
                    if matches!((request, next), (VolumeCmd::Read, Some(VolumeCmd::Read)) | (VolumeCmd::Rebind, Some(VolumeCmd::Rebind))) { continue; }
                    // A drag sends many levels: only the newest matters.
                    if let (VolumeCmd::Set(_), Some(VolumeCmd::Set(level))) = (&request, &next) { request = VolumeCmd::Set(*level); continue; }
                    match request {
                        VolumeCmd::Adjust(steps) => {
                            if let Ok(level) = crate::volume::adjust(steps) {
                                send(Event::Volume(level));
                                send(Event::Muted(false));
                            }
                        }
                        VolumeCmd::Set(level) => {
                            if crate::volume::set(level).is_ok() {
                                send(Event::Volume(level));
                                send(Event::Muted(false));
                            }
                        }
                        VolumeCmd::ToggleMute => {
                            if let Ok(muted) = crate::volume::toggle_mute() { send(Event::Muted(muted)); }
                        }
                        VolumeCmd::Read | VolumeCmd::Rebind => {
                            if matches!(request, VolumeCmd::Rebind) {
                                crate::volume::forget();
                                if let Some(monitor) = monitor.as_mut() { let _ = monitor.rebind(); }
                            }
                            if let Ok(level) = crate::volume::get() {
                                send(Event::Volume(level));
                            }
                            if let Ok(muted) = crate::volume::muted() {
                                send(Event::Muted(muted));
                            }
                        }
                    }
                    let Some(next) = next else { break };
                    request = next;
                }
            }
        });
        volume_tx
    };
    let perf_sender = sender();
    let lyrics_sender = sender();
    let lens_sender = sender();
    // The image search in flight: its helper (from the region overlay opening to the results closing), its number (so a
    // late reply from an earlier helper is ignored) and an error it reported before the results opened.
    let mut lens: Option<crate::lens::Session> = None;
    let mut lens_id = 0u32;
    let mut lens_error: Option<String> = None;
    let control_sender = sender();
    // A control waits for the player's answer on a thread of its own.
    let send_control = |control: crate::media::MediaControl| {
        if let Some(media) = media.clone() {
            let send = control_sender.clone();
            let _ = std::thread::Builder::new().name("pebl-control".into()).spawn(move || {
                send(Event::Control(crate::media::control_blocking(&media, control)));
            });
        }
    };
    // The progress bar is held.
    let mut scrubbing = false;
    let mut pressed: Option<card::Hit> = None;
    let mut pressed_panel: Option<clip::Hot> = None;
    // A clipboard row held down: its id and where the press began (a drag starts past Windows' drag distance).
    let mut drag_from: Option<(u64, f32, f32)> = None;
    let mut pressed_find: Option<find::Hot> = None;
    // A search result held down: its row and where the press began.
    let mut find_drag: Option<(usize, f32, f32)> = None;
    let mut pressed_perf: Option<performance::Hot> = None;
    let mut pressed_lyrics: Option<lyrics::Hot> = None;
    // The lyrics panel's volume slider is held (the island stays pinned open until the release).
    let mut vol_dragging = false;
    let mut pressed_calc: Option<calc::Hot> = None;
    let mut pressed_countdown: Option<countdown::Hot> = None;
    // The countdown's clock counts through sleep: GetTickCount64 against the app's, as of now.
    let tick_base = unsafe { windows::Win32::System::SystemInformation::GetTickCount64() } as f64 - clock.now();
    let mut was_panel = false;
    // File search: indexing starts now, on the engine's own threads. Icons have a thread while the panel is open. A
    // saved Full Drive choice waits for the user: no prompt at start.
    let search_sender = sender();
    let search_send = std::sync::Mutex::new(search_sender);
    let search_settings = crate::search::win::hub::Settings { folders: prefs.search.folders.clone(), excluded: prefs.search.excluded.clone(), drive: prefs.search.scope == "drive" };
    let mut search = crate::search::win::hub::Hub::new(search_settings, hwnd.0 as isize, move |event| {
        if let Ok(send) = search_send.lock() {
            send(Event::Search(event));
        }
    });
    island.find.set_mode(search.mode());
    let icon_sender = sender();
    let mut icons: Option<crate::search::win::icons::Icons> = None;
    // The latest from file search, for the settings window.
    let mut search_state = search_view(&search);
    // Something was opened from the panel: focus is its to take, not the previous app's.
    let mut launched = false;
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }

    // Per-frame recording for the comparison/overlap checks (PEBL_TRACE=<file.jsonl>).
    let mut trace = std::env::var_os("PEBL_TRACE").and_then(|p| std::fs::OpenOptions::new().create(true).append(true).open(p).ok()).map(std::io::BufWriter::new);
    let mut record_until = 0.0f64;
    if trace.is_some() {
        // Test hook for the scenario scripts: one command per write to %TEMP%\pebl-native.cmd.
        let send = sender();
        let _ = std::thread::Builder::new().name("pebl-testhook".into()).spawn(move || {
            let file = std::env::temp_dir().join("pebl-native.cmd");
            loop {
                std::thread::sleep(std::time::Duration::from_millis(150));
                if let Ok(cmd) = std::fs::read_to_string(&file) {
                    let _ = std::fs::remove_file(&file);
                    match cmd.trim() {
                        other if other.starts_with("accent #") => send(Event::Accent(other[7..].to_owned())),
                        other if other.starts_with("temp ") => {
                            if let Ok(c) = other[5..].trim().parse() {
                                send(Event::Weather(weather::Update::Temp(prefs::Temp { c, at: 0.0 })));
                            }
                        }
                        _ => {}
                    }
                }
            }
        });
    }

    let timer = unsafe { CreateWaitableTimerExW(None, PCWSTR::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0)? };
    let mut timers: Vec<(Timer, f64)> = Vec::new();
    // Working-set trim: once the app has settled after startup, and a few seconds after the island closes (most of the
    // ~80 MB resident is the D3D driver and caches the closed island never touches; they fault back in cheaply).
    let mut trim_at = Some(clock.now() + 15_000.0);
    let (mut was_animating, mut was_scrolling, mut was_partial) = (true, false, None::<gfx::Rect>);
    let mut wanted_artwork = false;
    let mut last_frame = 0.0f64;
    let mut previous_paint_height = WIN_H;
    let mut perf_active = false;
    let mut volume_wheel = 0i32;
    let mut timer_wheel = 0i32;
    let mut inputs = Vec::new(); // reused: no allocation per batch of input

    loop {
        // Window messages.
        let mut msg = MSG::default();
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            if msg.message == WM_QUIT {
                overlay::shutdown();
                clip.flush();
                unsafe { CloseHandle(timer)? };
                return Ok(());
            }
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        let mut now = clock.now();
        // After a sleep the countdown's clock is ahead (the power messages wake this loop). Also while its panel is open,
        // so a new countdown starts from the right time; before any input or timer is handled.
        if island.counting() || island.countdown_open() {
            let ticks = unsafe { windows::Win32::System::SystemInformation::GetTickCount64() } as f64;
            island.set_slept(ticks - clock.now() - tick_base, now);
        }
        if DPI_CHANGED.with(|c| c.replace(false)) {
            close_popups(&mut island, false, now);
            fit_window(hwnd, &mut gfx, &mut island, prefs.monitor.as_deref())?;
            if settings::is_open() {
                monitors = monitor::list();
                update_settings(&prefs, &clip, &monitors, &search_state);
            }
        }

        // Worker events.
        let mut changed = false;
        while let Ok(event) = rx.try_recv() {
            changed = true;
            match event {
                Event::Media(state) => island.set_media(&gfx, state, now),
                Event::Weather(weather::Update::Geo(geo)) => {
                    prefs.geo = Some(geo);
                    let _ = prefs.save();
                }
                Event::Weather(weather::Update::Temp(temp)) => {
                    prefs.temp = Some(temp);
                    let _ = prefs.save();
                    island.set_temperature(&gfx, temp.c, now);
                }
                Event::WallAccent(hex) => {
                    if prefs.wall_accent.as_deref() != Some(&hex) {
                        prefs.wall_accent = Some(hex.clone());
                        let _ = prefs.save();
                    }
                    if prefs.theme == "wallpaper" {
                        island.set_accent(&hex, now);
                    }
                    update_settings(&prefs, &clip, &monitors, &search_state);
                }
                Event::Hover(hover) => {
                    if hover != island.hover {
                        island.set_hover(&gfx, hover, now);
                        if hover {
                            let _ = volume.send(VolumeCmd::Read);
                        } else {
                            pressed = None;
                            hand(0);
                        }
                        trim_at = (!hover).then_some(now + 3000.0);
                    }
                }
                Event::Volume(level) => island.set_volume(level, now),
                Event::Muted(muted) => island.set_muted(muted, now),
                Event::Perf(sample) => island.set_gauges(&gfx, sample, now),
                Event::Lyrics(key, lyrics) => island.set_lyrics(&gfx, &key, lyrics, now),
                Event::Control(result) => {
                    // A refusal or failure takes back what the click showed, with a short message under the title.
                    let message = match result {
                        Ok(true) => None,
                        Ok(false) => Some("This app declined the control"),
                        Err(_) => Some("Media control unavailable"),
                    };
                    if let Some(message) = message {
                        island.unask();
                        island.control_feedback(&gfx, message, now);
                    }
                }
                Event::Hidden(hidden) => {
                    if hidden && std::mem::take(&mut scrubbing) {
                        island.cancel_seek(&gfx, now);
                        overlay::pin(false);
                    }
                    if hidden {
                        close_popups(&mut island, true, now);
                    }
                    if !hidden {
                        let (px, scale) = (gfx.px, gfx.scale);
                        survive(hwnd, &mut gfx, &mut island, |gfx, _| gfx.resize(px, scale))?;
                    }
                    island.set_hidden(hidden, now);
                    if hidden {
                        gfx.release();
                        island.drop_gpu();
                    }
                    weather::set_hidden(hidden);
                    if !hidden {
                        let _ = weather_kick.send(());
                    }
                }
                Event::ClipNotice(crate::clipboard::Notice::Changed) => {
                    island.set_recent(&clip.recent(clip_tile::SHOWN), now);
                    if island.panel_open() {
                        island.relist_soon();
                    }
                }
                Event::ClipNotice(crate::clipboard::Notice::Settings) => {
                    island.set_clip_settings(clip.settings(), now);
                    update_settings(&prefs, &clip, &monitors, &search_state);
                }
                Event::ClipCopied(id, ok) => island.clip_flash(id, ok, now),
                Event::CalcCopied(ok) => island.calc_copied(ok, now),
                Event::SnipEnded(result) => {
                    island.end_away(now);
                    overlay::set_capture(false);
                    if let Err(error) = result { eprintln!("Snipping Tool response: {error}"); }
                    trim_at = Some(now + 3000.0);
                }
                Event::ShotEnded(outcome) => {
                    island.end_away(now);
                    trim_at = Some(now + 3000.0);
                    // Hidden meanwhile (locked, fullscreen): the search is dropped before anything is shown or sent.
                    let outcome = if island.hidden { None } else { outcome };
                    if outcome.is_some() {
                        // Results or an error: both show in the big card, still invisible here (the island was away).
                        island.open_lens(&gfx, monitor::work_dips().unwrap_or_default(), now);
                        fit_window(hwnd, &mut gfx, &mut island, prefs.monitor.as_deref())?;
                    }
                    match outcome {
                        Some(Ok(jpeg)) => {
                            match (&lens, lens_error.take()) {
                                (Some(session), None) => {
                                    let rect = lens_rect(hwnd, island.lens_rect());
                                    // The release was our input: the helper may take focus when its window appears.
                                    unsafe {
                                        let _ = AllowSetForegroundWindow(session.pid());
                                    }
                                    let back = crate::clipboard::noted_foreground();
                                    if overlay::manually_pinned() {
                                        session.send(crate::lens::Cmd::SetPinned(true));
                                    }
                                    session.send(crate::lens::Cmd::Image { jpeg, rect, scale: monitor::island_scale_now(), radius: island.lens_radius(), back });
                                }
                                (_, error) => {
                                    lens = None;
                                    island.lens_error(&gfx, &error.unwrap_or_else(|| "Google Lens couldn't start".into()), now);
                                }
                            }
                        }
                        Some(Err(error)) => {
                            lens = None;
                            island.lens_error(&gfx, &format!("Couldn't capture the region: {error}"), now);
                        }
                        None => lens = None, // cancelled: the helper exits at once
                    }
                }
                Event::Lens(id, _) if id != lens_id => {}
                Event::Lens(_, reply) => {
                    use crate::lens::Reply;
                    if let Some(out) = trace.as_mut() {
                        let what = match &reply {
                            Reply::Shown => "shown",
                            Reply::Closed => "closed",
                            Reply::Error(_) => "error",
                            Reply::Gone => "gone",
                        };
                        let _ = writeln!(out, "{{\"lens\":\"{what}\",\"wall\":{:.0}}}", island::now_wall_ms());
                        let _ = out.flush();
                    }
                    match reply {
                        Reply::Shown => island.lens_shown(now),
                        Reply::Closed => {
                            lens = None; // it exits on its own once its fade is done
                            island.close_lens(now);
                        }
                        Reply::Error(message) => {
                            lens = None;
                            if island.lens_open() {
                                island.lens_error(&gfx, &message, now);
                            } else {
                                lens_error = Some(message); // the region is still being chosen
                            }
                        }
                        Reply::Gone => {
                            if lens.take().is_some() && island.lens_open() && !island.lens_failed() {
                                island.lens_error(&gfx, "Google Lens stopped", now);
                            }
                        }
                    }
                }
                Event::Setting(change) => {
                    use settings::Change;
                    match change {
                        Change::Theme(theme) => {
                            let wall = theme == "wallpaper";
                            prefs.theme = theme;
                            WALLPAPER.store(wall, std::sync::atomic::Ordering::Relaxed);
                            if wall {
                                let _ = wall_kick.send(());
                                island.set_accent(prefs.wall_accent.as_deref().unwrap_or(prefs::DEFAULT_ACCENT), now);
                            } else {
                                island.set_accent(&prefs.accent, now);
                            }
                        }
                        Change::Accent(hex) => {
                            prefs.accent = hex;
                            if prefs.theme != "wallpaper" {
                                island.set_accent(&prefs.accent, now);
                            }
                        }
                        Change::Glass { pill, expanded, linked } => {
                            prefs.glass = expanded.clamp(20, 100); prefs.pill_glass = pill.clamp(20, 100); prefs.glass_linked = linked;
                            if linked { prefs.pill_glass = prefs.glass; }
                            island.glass_open = prefs.glass as f32 / 100.0;
                            island.glass_idle = prefs.pill_glass as f32 / 100.0;
                            island.style(now);
                        }
                        Change::Units(units) => {
                            island.set_units(&gfx, units == "f", now);
                            prefs.units = units;
                        }
                        Change::ClipPaused(paused) => clip.set_paused(paused),
                        Change::ClipSkipPrivate(skip) => clip.set_skip_private(skip),
                        Change::ClipLimit(limit) => {
                            let _ = clip.set_limit(limit);
                        }
                        Change::SearchFolders(folders) => {
                            prefs.search.folders = folders;
                            search.configure(prefs.search.folders.clone(), prefs.search.excluded.clone());
                        }
                        Change::SearchExcluded(excluded) => {
                            prefs.search.excluded = excluded;
                            search.configure(prefs.search.folders.clone(), prefs.search.excluded.clone());
                        }
                        Change::SearchRebuild => search.rebuild(),
                        Change::SearchScope(drive) => {
                            let update = search.set_drive(drive);
                            search_update(update, &search, &mut island, icons.as_ref(), &mut prefs, now);
                            search_state = search_view(&search);
                        }
                        // About > Quit: closed as on logoff (WM_CLOSE saves the history on the way out).
                        Change::Quit => {
                            let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
                        }
                        Change::Monitor(id) => {
                            close_popups(&mut island, false, now);
                            prefs.monitor = id;
                            fit_window(hwnd, &mut gfx, &mut island, prefs.monitor.as_deref())?;
                        }
                    }
                    let _ = prefs.save();
                    update_settings(&prefs, &clip, &monitors, &search_state);
                }
                Event::Accent(hex) => island.set_accent(&hex, now),
                Event::Search(event) => {
                    let update = search.on(event);
                    if search_update(update, &search, &mut island, icons.as_ref(), &mut prefs, now) {
                        search_state = search_view(&search);
                        if settings::is_open() {
                            update_settings(&prefs, &clip, &monitors, &search_state);
                        }
                    }
                }
                Event::Icon(icon) => {
                    if island.find_open() {
                        island.find.set_icon(icon);
                        island.dirty_all = true;
                    } else {
                        island.panel.set_icon(icon);
                        island.dirty_all |= island.panel_open();
                    }
                }
            }
        }

        // Pointer and keyboard input (pointer input only arrives while the island is open: the window is click-through
        // otherwise; keys only while the clipboard panel has focused the island).
        INPUT.with(|q| inputs.append(&mut q.borrow_mut()));
        for input in inputs.drain(..) {
            changed = true;
            if let Input::Focus(focused) = input {
                island.set_window_focus(focused, now);
                // Typing keeps the search and calculator panels open wherever the pointer is; focus gone elsewhere
                // closes them.
                if island.find_open() || island.calc_open() {
                    if focused {
                        overlay::pin(true);
                    } else if overlay::manually_pinned() {
                        overlay::pin(false);
                    } else {
                        island.close_find(false, now);
                        island.close_calc(false, now);
                    }
                }
                continue;
            }
            if scrubbing && matches!(input, Input::Move(..) | Input::Up(..) | Input::Cancel) {
                match input {
                    Input::Move(x, y) => {
                        island.pointer = Some((x, y));
                        // (Not once the drag was dropped, e.g. by a new track: it would take hold of that one.)
                        if island.seeking() {
                            island.seek_drag(&gfx, x, now);
                        }
                    }
                    _ => {
                        scrubbing = false;
                        overlay::pin(false);
                        let hit = match input {
                            Input::Up(x, y) => {
                                if let Some(secs) = island.end_seek(&gfx, x, now) {
                                    send_control(crate::media::MediaControl::Seek(secs));
                                }
                                if island.lyrics_open() {
                                    // The panel's knob settles; nothing of the hidden home card lights up.
                                    let hot = island.lyrics_hit(x, y, now);
                                    island.lyrics.set_pointer(hot, None, false, false, now);
                                    pressed_lyrics = None;
                                    hand(u8::from(hot.is_some()));
                                    island.dirty_all = true;
                                    continue;
                                }
                                island.card_hit(x, y, now)
                            }
                            _ => {
                                island.cancel_seek(&gfx, now);
                                None
                            }
                        };
                        pressed = None;
                        hand(u8::from(hit.is_some()));
                        island.set_pointer(hit, None, now);
                    }
                }
                continue;
            }
            if let Input::Context(x, y) = input {
                // A right-click on empty island space (nothing clickable under the pointer) pins it open, or lets it go.
                // Over image results, the margin around them (the helper's web view takes its own clicks).
                if !island.is_away() && island.contains(x, y, now) && HAND.with(|h| h.get()) == 0 {
                    let pinned = !overlay::manually_pinned();
                    PINNED_BOUNDS.with(|bounds| bounds.set(pinned.then(|| island.island_rect(now))));
                    overlay::set_manual_pin(pinned);
                    island.show_manual_pin(pinned, now);
                    if let Some(session) = &lens {
                        session.send(crate::lens::Cmd::SetPinned(pinned));
                    }
                }
                continue;
            }
            if (island.is_away() || island.lens_open()) && !matches!(input, Input::Leave) {
                // The screenshot overlay and Lens helper handle the rest.
                hand(0);
                continue;
            }
            match input {
                Input::Move(x, y) | Input::Down(x, y) | Input::Up(x, y) => island.pointer = Some((x, y)),
                Input::Leave => island.pointer = None,
                _ => {}
            }
            let panel = island.panel_open();
            let (left, zoom) = (island.island_left(now), island.zoom_now(now));
            let finding = island.find_open();
            let calculating = island.calc_open();
            let timing = island.countdown_open();
            let perfing = island.perf_open();
            let lyricing = island.lyrics_open();
            if overlay::manually_pinned() && matches!(input, Input::Down(x, y) if island.contains(x, y, now))
                && (panel || finding || calculating)
                && unsafe { GetForegroundWindow() } != hwnd
            {
                // A pinned panel may have lost focus to another app. A click lets typing resume.
                unsafe { shot::focus(hwnd) };
            }
            match input {
                Input::Move(x, y) if perfing => {
                    let hot = island.perf_hit(x, y, now);
                    hand(u8::from(hot.is_some()));
                    island.performance.set_pointer(hot, pressed_perf, now);
                }
                Input::Down(x, y) if perfing && !overlay::manually_pinned() && !island.contains(x, y, now) => island.close_perf(false, now),
                Input::Down(x, y) if perfing => {
                    let hot = island.perf_hit(x, y, now);
                    pressed_perf = hot;
                    island.performance.set_pointer(hot, pressed_perf, now);
                }
                Input::Up(x, y) if perfing => {
                    let hot = island.perf_hit(x, y, now);
                    let clicked = hot.filter(|h| Some(*h) == pressed_perf);
                    pressed_perf = None;
                    island.performance.set_pointer(hot, None, now);
                    match clicked {
                        Some(performance::Hot::Back) => island.close_perf(false, now),
                        Some(performance::Hot::Row(i)) => island.performance.select(&gfx, i),
                        None => {}
                    }
                    island.dirty_all = true;
                }
                Input::Key(0x1b, _) if perfing => island.close_perf(false, now),
                Input::Cancel if vol_dragging => {
                    vol_dragging = false;
                    overlay::pin(false);
                }
                Input::Move(x, y) if lyricing => {
                    let hot = island.lyrics_hit(x, y, now);
                    hand(u8::from(hot.is_some()));
                    if vol_dragging {
                        let level = island.lyrics_volume_at(x, y, now);
                        let _ = volume.send(VolumeCmd::Set(level));
                    }
                    island.lyrics.set_pointer(hot, pressed_lyrics, false, vol_dragging, now);
                }
                Input::Down(x, y) if lyricing && !overlay::manually_pinned() && !island.contains(x, y, now) => island.close_lyrics(false, now),
                Input::Down(x, y) if lyricing => {
                    let hot = island.lyrics_hit(x, y, now);
                    pressed_lyrics = hot;
                    match hot {
                        // As on the media square: the bar follows the pointer, the seek goes on release.
                        Some(lyrics::Hot::Seek) => {
                            scrubbing = true;
                            overlay::pin(true);
                            island.seek_drag(&gfx, x, now);
                        }
                        Some(lyrics::Hot::Volume) => {
                            vol_dragging = true;
                            overlay::pin(true);
                            let level = island.lyrics_volume_at(x, y, now);
                            let _ = volume.send(VolumeCmd::Set(level));
                        }
                        _ => {}
                    }
                    island.lyrics.set_pointer(hot, pressed_lyrics, island.seeking(), vol_dragging, now);
                }
                Input::Up(x, y) if lyricing => {
                    if vol_dragging {
                        vol_dragging = false;
                        overlay::pin(false);
                    }
                    let hot = island.lyrics_hit(x, y, now);
                    let clicked = hot.filter(|h| Some(*h) == pressed_lyrics);
                    pressed_lyrics = None;
                    island.lyrics.set_pointer(hot, None, false, false, now);
                    match clicked {
                        Some(lyrics::Hot::Back) => island.close_lyrics(false, now),
                        Some(lyrics::Hot::Prev) => send_control(crate::media::MediaControl::Previous),
                        Some(lyrics::Hot::Next) => send_control(crate::media::MediaControl::Next),
                        Some(lyrics::Hot::Toggle) => {
                            island.ask_toggle(&gfx, now);
                            send_control(crate::media::MediaControl::TogglePlayPause);
                        }
                        Some(lyrics::Hot::Speaker) => {
                            let _ = volume.send(VolumeCmd::ToggleMute);
                        }
                        Some(lyrics::Hot::Title) => {
                            if let Some(source) = island.media_source() {
                                media_app::activate(source);
                            }
                        }
                        _ => {}
                    }
                    island.dirty_all = true;
                }
                Input::Key(0x1b, _) if lyricing => island.close_lyrics(false, now),
                Input::Wheel(delta, x, y) if lyricing => {
                    if island.lyrics_over_volume(x, y, now) {
                        let steps = notches(&mut volume_wheel, delta);
                        if steps != 0 {
                            let _ = volume.send(VolumeCmd::Adjust(steps as f32));
                        }
                    } else {
                        volume_wheel = 0;
                        island.lyrics_wheel(delta, now);
                    }
                }
                Input::Move(x, y) if timing => {
                    let hot = island.countdown_hit(x, y, now);
                    hand(u8::from(hot.is_some()));
                    island.countdown_panel.set_pointer(hot, pressed_countdown, now);
                }
                // Pinned open for its end, the whole window takes clicks: one beside the card dismisses.
                Input::Down(x, y) if timing && island.ringing() && !overlay::manually_pinned() && !island.contains(x, y, now) => island.countdown_action(countdown::Action::Dismiss, now),
                Input::Down(x, y) if timing => {
                    let hot = island.countdown_hit(x, y, now);
                    pressed_countdown = hot;
                    island.countdown_panel.set_pointer(hot, pressed_countdown, now);
                }
                Input::Up(x, y) if timing => {
                    let hot = island.countdown_hit(x, y, now);
                    let clicked = hot.filter(|h| Some(*h) == pressed_countdown);
                    pressed_countdown = None;
                    island.countdown_panel.set_pointer(hot, None, now);
                    if let Some(h) = clicked {
                        island.countdown_action(island.countdown_panel.click(h), now);
                    }
                    island.dirty_all = true;
                }
                Input::Move(x, y) if calculating => {
                    let hot = island.calc_hit(x, y, now);
                    hand(u8::from(hot.is_some()));
                    island.calc.set_pointer(hot, pressed_calc, now);
                }
                Input::Down(x, y) if calculating && !overlay::manually_pinned() && !island.contains(x, y, now) => island.close_calc(false, now),
                Input::Down(x, y) if calculating => {
                    let hot = island.calc_hit(x, y, now);
                    pressed_calc = hot;
                    island.calc.set_pointer(hot, pressed_calc, now);
                    island.dirty_all = true;
                }
                Input::Up(x, y) if calculating => {
                    let hot = island.calc_hit(x, y, now);
                    let clicked = hot.filter(|h| Some(*h) == pressed_calc);
                    pressed_calc = None;
                    island.calc.set_pointer(hot, None, now);
                    if let Some(h) = clicked
                        && let Some(action) = island.calc.click(h, now)
                    {
                        island.calc_action(action, now);
                    }
                    island.after_panel_input(now);
                }
                Input::Key(vk, ctrl) if calculating => {
                    if ctrl && vk == 0x56 {
                        if let Some(text) = clipboard_text() {
                            island.calc.paste(&text, now);
                        }
                    } else if let Some(action) = island.calc.key(vk, ctrl, now) {
                        island.calc_action(action, now);
                    }
                    island.after_panel_input(now);
                }
                Input::Char(unit) if calculating => {
                    if let Some(c) = char::from_u32(unit as u32) {
                        island.calc.type_char(c, now);
                    }
                    island.after_panel_input(now);
                }
                // Scrollbar drag: the list follows the pointer until release; the island stays open meanwhile.
                Input::Move(_, y) if (finding && island.find.scroll.dragging()) || (panel && island.panel.scroll.dragging()) => {
                    if finding { island.find_bar_drag(y, now) } else { island.panel_bar_drag(y, now) }
                }
                Input::Up(..) | Input::Cancel if (finding && island.find.scroll.dragging()) || (panel && island.panel.scroll.dragging()) => {
                    if finding { island.find.scroll.release() } else { island.panel.scroll.release() }
                    overlay::pin(false);
                    island.dirty_all = true;
                }
                #[cfg(target_os = "windows")]
                Input::Move(x, y) if finding && find_drag.is_some_and(|(i, x0, y0)| pressed_find == Some(find::Hot::Row(i)) && dragged(x - x0, y - y0)) => {
                    let Some((i, ..)) = find_drag.take() else { continue };
                    pressed_find = None;
                    island.find.set_pointer(None, None, now);
                    if let Some(path) = island.find.row_path(i) {
                        drag_items(hwnd, Vec::new(), vec![path], island.content_rect(now));
                    }
                    island.dirty_all = true;
                }
                Input::Move(x, y) if finding => {
                    let hot = island.find_hit(x, y, now);
                    hand(match hot {
                        Some(find::Hot::Search) => 2,
                        Some(_) => 1,
                        None => 0,
                    });
                    island.find.set_pointer(hot, pressed_find, now);
                }
                // Pinned open, the whole window takes clicks: one beside the card closes the panel.
                Input::Down(x, y) if finding && !overlay::manually_pinned() && !island.contains(x, y, now) => island.close_find(false, now),
                Input::Down(x, y) if finding && island.find_bar_grab(x, y, now) => overlay::pin(true),
                Input::Down(x, y) if finding => {
                    let hot = island.find_hit(x, y, now);
                    pressed_find = hot;
                    find_drag = match hot { Some(find::Hot::Row(i)) => Some((i, x, y)), _ => None };
                    island.find.set_pointer(hot, pressed_find, now);
                    if hot == Some(find::Hot::Search) {
                        let _ = island.find.click(find::Hot::Search, (x - left) / zoom);
                        island.after_panel_input(now);
                    }
                }
                Input::Up(x, y) if finding => {
                    let hot = island.find_hit(x, y, now);
                    let clicked = hot.filter(|h| Some(*h) == pressed_find && *h != find::Hot::Search);
                    pressed_find = None;
                    find_drag = None;
                    island.find.set_pointer(hot, None, now);
                    if let Some(h) = clicked
                        && let Some(action) = island.find.click(h, (x - left) / zoom)
                    {
                        island.find_action(action, now);
                    }
                    island.after_panel_input(now);
                }
                Input::Key(vk, ctrl) if finding => {
                    let action = if ctrl && vk == 0x56 {
                        clipboard_text().and_then(|text| island.find.paste(&text, now))
                    } else if ctrl && vk == 0x43 && let Some(path) = island.find.selected_path() {
                        // Ctrl+C: the selected result's full path.
                        let _ = clip.copy_text(&path.to_string_lossy());
                        None
                    } else {
                        island.find.key(vk, ctrl, now)
                    };
                    if let Some(action) = action {
                        island.find_action(action, now);
                    }
                    island.after_panel_input(now);
                }
                Input::Char(unit) if finding => {
                    if let Some(c) = char::from_u32(unit as u32)
                        && let Some(action) = island.find.type_char(c, now)
                    {
                        island.find_action(action, now);
                    }
                    island.after_panel_input(now);
                }
                Input::Wheel(delta, ..) if finding => {
                    island.find_wheel(delta, now);
                    island.dirty_all = true;
                }
                // A row pulled past Windows' drag distance leaves as a drag (into Explorer, a chat, an editor...).
                #[cfg(target_os = "windows")]
                Input::Move(x, y) if panel && drag_from.is_some_and(|(id, x0, y0)| pressed_panel == Some(clip::Hot::Row(id)) && dragged(x - x0, y - y0)) => {
                    let Some((id, ..)) = drag_from.take() else { continue };
                    pressed_panel = None;
                    island.panel.set_pointer(None, None, now);
                    // From the panel: anywhere on it takes it back.
                    drag_out(hwnd, &clip, id, island.content_rect(now));
                    island.dirty_all = true;
                }
                Input::Move(x, y) if panel => {
                    let hot = island.panel_hit(x, y, now);
                    hand(match hot {
                        Some(clip::Hot::Search) => 2,
                        Some(_) => 1,
                        None => 0,
                    });
                    island.panel.set_pointer(hot, pressed_panel, now);
                }
                Input::Down(x, y) if panel && island.panel_bar_grab(x, y, now) => overlay::pin(true),
                Input::Down(x, y) if panel => {
                    let hot = island.panel_hit(x, y, now);
                    pressed_panel = hot;
                    drag_from = match hot { Some(clip::Hot::Row(id)) => Some((id, x, y)), _ => None };
                    island.panel.set_pointer(hot, pressed_panel, now);
                    if hot == Some(clip::Hot::Search) {
                        let _ = island.panel.click(clip::Hot::Search, (x - left) / zoom, now);
                        island.after_panel_input(now);
                    }
                }
                Input::Up(x, y) if panel => {
                    let hot = island.panel_hit(x, y, now);
                    if let Some(h) = hot.filter(|h| Some(*h) == pressed_panel && *h != clip::Hot::Search)
                        && let Some(action) = island.panel.click(h, (x - left) / zoom, now)
                    {
                        island.panel_action(action, now);
                    }
                    island.after_panel_input(now);
                    pressed_panel = None;
                    drag_from = None;
                    island.panel.set_pointer(hot, None, now);
                }
                Input::Key(vk, ctrl) if panel => {
                    let action = if ctrl && vk == 0x56 {
                        clipboard_text().and_then(|text| island.panel.paste(&text, now))
                    } else {
                        island.panel.key(vk, ctrl, now)
                    };
                    if let Some(action) = action {
                        island.panel_action(action, now);
                    }
                    island.after_panel_input(now);
                }
                Input::Char(unit) if panel => {
                    if let Some(c) = char::from_u32(unit as u32)
                        && let Some(action) = island.panel.type_char(c, now)
                    {
                        island.panel_action(action, now);
                    }
                    island.after_panel_input(now);
                }
                Input::Wheel(delta, ..) if panel => island.panel_wheel(delta, now),
                Input::Wheel(delta, x, y) => {
                    if island.over_timer_tile(x, y, now) {
                        volume_wheel = 0;
                        island.tile_scroll(notches(&mut timer_wheel, delta), now);
                        continue;
                    }
                    timer_wheel = 0;
                    if matches!(island.card_hit(x, y, now), Some(card::Hit::VolumeDown | card::Hit::VolumeUp | card::Hit::Speaker)) {
                        let steps = notches(&mut volume_wheel, delta);
                        if steps != 0 {
                            let _ = volume.send(VolumeCmd::Adjust(steps as f32));
                        }
                    } else { volume_wheel = 0; }
                }
                Input::Key(..) | Input::Char(_) | Input::Focus(_) => {}
                Input::Cancel => drag_from = None,
                // The Clipboard square's recent copies drag out too.
                #[cfg(target_os = "windows")]
                Input::Move(x, y) if drag_from.is_some_and(|(id, x0, y0)| pressed == Some(card::Hit::ClipRow(id)) && dragged(x - x0, y - y0)) => {
                    let Some((id, ..)) = drag_from.take() else { continue };
                    pressed = None;
                    island.set_pointer(None, None, now);
                    drag_out(hwnd, &clip, id, island.clip_square_rect(now));
                    island.dirty_all = true;
                }
                Input::Move(x, y) => {
                    let hot = island.card_hit(x, y, now);
                    if !island.over_timer_tile(x, y, now) { timer_wheel = 0; }
                    if !matches!(hot, Some(card::Hit::VolumeDown | card::Hit::VolumeUp)) { volume_wheel = 0; }
                    hand(u8::from(hot.is_some()));
                    island.set_pointer(hot, pressed, now);
                }
                Input::Down(x, y) => {
                    let hit = island.card_hit(x, y, now);
                    pressed = hit;
                    drag_from = match hit { Some(card::Hit::ClipRow(id)) => Some((id, x, y)), _ => None };
                    timer_wheel = 0;
                    island.set_pointer(hit, pressed, now);
                    if hit == Some(card::Hit::Seek) {
                        // Pinned: the island stays open wherever the drag wanders, until the release.
                        scrubbing = true;
                        overlay::pin(true);
                        island.seek_drag(&gfx, x, now);
                    }
                }
                Input::Up(x, y) => {
                    drag_from = None;
                    let hit = island.card_hit(x, y, now);
                    if hit.is_some() && hit == pressed {
                        let control = match hit {
                            Some(card::Hit::Prev) => Some(crate::media::MediaControl::Previous),
                            Some(card::Hit::Toggle) => Some(crate::media::MediaControl::TogglePlayPause),
                            Some(card::Hit::Next) => Some(crate::media::MediaControl::Next),
                            _ => None,
                        };
                        if let Some(control) = control {
                            if matches!(control, crate::media::MediaControl::TogglePlayPause) {
                                island.ask_toggle(&gfx, now);
                            }
                            send_control(control);
                        }
                        match hit {
                            Some(card::Hit::MediaTitle) => {
                                if let Some(source) = island.media_source() {
                                    media_app::activate(source);
                                }
                            }
                            Some(card::Hit::VolumeDown | card::Hit::VolumeUp) => {
                                let steps = if hit == Some(card::Hit::VolumeUp) { 1.0 } else { -1.0 };
                                let _ = volume.send(VolumeCmd::Adjust(steps));
                            }
                            Some(card::Hit::Speaker) => {
                                let _ = volume.send(VolumeCmd::ToggleMute);
                            }
                            Some(card::Hit::Performance) => island.toggle_performance(now),
                            Some(card::Hit::Media) => {
                                island.open_lyrics(&gfx, now);
                                hand(0);
                            }
                            Some(card::Hit::ClipRow(id)) => island.copy_recent(id),
                            Some(card::Hit::Shot) => island.start_away(false, now),
                            Some(card::Hit::Lens) => island.start_away(true, now),
                            Some(card::Hit::Clip) => {
                                island.open_panel(now);
                                // The search box needs keyboard focus (allowed: this click was the last input).
                                unsafe {
                                    shot::focus(hwnd);
                                }
                                hand(0);
                            }
                            Some(card::Hit::Find | card::Hit::Calc) => {
                                if hit == Some(card::Hit::Find) { island.open_find(now) } else { island.open_calc(now) }
                                // As for the clipboard: the click was the last input, so focus may be taken.
                                unsafe {
                                    shot::focus(hwnd);
                                    if GetFocus() == hwnd {
                                        overlay::pin(true);
                                        island.set_window_focus(true, now);
                                    }
                                }
                                hand(0);
                            }
                            // Set, start and cancel in place; its empty space opens the panel.
                            Some(card::Hit::Timer(spot)) => island.tile_click(spot, now),
                            Some(card::Hit::Gear) => {
                                let send = setting_sender.clone();
                                monitors = monitor::list();
                                search.report();
                                settings::open(settings_state(&prefs, &clip, &monitors, &search_state), move |change| send(Event::Setting(change)));
                            }
                            _ => {}
                        }
                    }
                    pressed = None;
                    if !island.panel_open() && !island.find_open() && !island.calc_open() && !island.countdown_open() && !island.perf_open() && !island.lyrics_open() {
                        island.set_pointer(hit, None, now);
                    }
                }
                Input::Leave => {
                    island.clear_hot_tile(now);
                    volume_wheel = 0;
                    pressed = None;
                    pressed_panel = None;
                    pressed_lyrics = None;
                    pressed_find = None;
                    pressed_calc = None;
                    pressed_countdown = None;
                    hand(0);
                    island.countdown_panel.set_pointer(None, None, now);
                    island.set_pointer(None, None, now);
                    island.panel.set_pointer(None, None, now);
                    island.find.set_pointer(None, None, now);
                    island.calc.set_pointer(None, None, now);
                }
                Input::Context(..) => {}
            }
        }
        // Timers (a handler may queue more, including zero-delay ones).
        loop {
            for (kind, delay) in island.timers.drain(..) {
                timers.retain(|(k, _)| *k != kind);
                if let Some(delay) = delay {
                    timers.push((kind, now + delay));
                }
            }
            let Some(index) = timers.iter().position(|(_, at)| *at <= now) else { break };
            let (kind, _) = timers.remove(index);
            if !matches!(kind, Timer::Wave | Timer::Clock) {
                changed = true;
            }
            island.on_timer(&gfx, kind, now);
            now = clock.now();
        }
        // Work the island asked for.
        for request in std::mem::take(&mut island.requests) {
            match request {
                island::Request::ClipList(query) => {
                    island.set_clip_list(clip.list(&query), now);
                    island.set_clip_settings(clip.settings(), now);
                }
                island::Request::Clip(action) => match action {
                    clip::Action::Copy(id) => {
                        let (send, clip) = (copy_sender.clone(), clip.clone());
                        let _ = std::thread::Builder::new().name("pebl-clipcopy".into()).spawn(move || send(Event::ClipCopied(id, clip.copy(id).is_ok())));
                    }
                    clip::Action::Pin(id, pinned) => clip.pin(id, pinned),
                    clip::Action::Delete(id) => clip.delete(id),
                    clip::Action::Clear => clip.clear(),
                    clip::Action::SetPaused(paused) => clip.set_paused(paused),
                    clip::Action::DismissSkip => clip.dismiss_skip(),
                    clip::Action::Close | clip::Action::Query(_) => {}
                },
                island::Request::OpenShot(search) => {
                    if !search {
                        // The fade has completed. Hide the HWND too, so no frame can leak into native capture.
                        overlay::set_capture(true);
                        unsafe { let _ = ShowWindow(hwnd, SW_HIDE); }
                        let send = shot_sender.clone();
                        snipping::open(move |result| send(Event::SnipEnded(result)));
                        continue;
                    }
                    // The helper warms up (WebView2, the profile) while the region is dragged.
                    lens_id += 1;
                    lens_error = None;
                    let (send, id) = (lens_sender.clone(), lens_id);
                    lens = match crate::lens::Session::start(hwnd.0 as isize, move |reply| send(Event::Lens(id, reply))) {
                        Ok(session) => Some(session),
                        Err(error) => {
                            lens_error = Some(format!("Google Lens couldn't start: {error}"));
                            None
                        }
                    };
                    let send = shot_sender.clone();
                    shot::open(hwnd, move |outcome| send(Event::ShotEnded(outcome)));
                }
                island::Request::LensPin(on) => {
                    overlay::pin(on);
                    if !on {
                        island.unpinned(&gfx, overlay::manually_pinned() || overlay::pointer_over_card(hwnd), now);
                        if !island.hover {
                            overlay::reset_hover();
                            // Closed here: the overlay's own report of it changes nothing any more.
                            pressed = None;
                            hand(0);
                            trim_at = Some(now + 3000.0);
                        }
                    }
                }
                island::Request::Resize => fit_window(hwnd, &mut gfx, &mut island, prefs.monitor.as_deref())?,
                island::Request::Lyrics(key, title, artist, duration) => {
                    let send = lyrics_sender.clone();
                    let _ = std::thread::Builder::new().name("pebl-lyrics".into()).spawn(move || {
                        let lyrics = lyrics::fetch(&title, &artist, duration);
                        send(Event::Lyrics(key, lyrics));
                    });
                }
                island::Request::MediaResync => {
                    if let Some(media) = &media {
                        let _ = media.send(crate::media::MonitorMessage::Resync);
                    }
                }
                island::Request::FindOpen(open) => {
                    search.set_open(open);
                    if open {
                        island.find.generation = search.query(String::new());
                    }
                    icons = open.then(|| {
                        let send = icon_sender.clone();
                        crate::search::win::icons::Icons::start(move |icon| send(Event::Icon(icon)))
                    }).flatten();
                    if !open {
                        pressed_find = None;
                        hand(0);
                        overlay::pin(false);
                        trim_at = Some(now + 3000.0);
                    }
                }
                island::Request::Find(action) => match action {
                    find::Action::Query(text) => island.find.generation = search.query(text),
                    find::Action::EnableDrive => {
                        let update = search.set_drive(true);
                        search_update(update, &search, &mut island, icons.as_ref(), &mut prefs, now);
                        search_state = search_view(&search);
                    }
                    find::Action::Open(path) => {
                        launched = true;
                        crate::search::win::open::open(path);
                    }
                    find::Action::Reveal(path) => {
                        launched = true;
                        crate::search::win::open::reveal(path);
                    }
                    find::Action::Close => {}
                },
                island::Request::CountdownOpen(open) => {
                    if !open {
                        pressed_countdown = None;
                        hand(0);
                        trim_at = Some(now + 3000.0);
                    }
                }
                // The system's own sound, from its sound scheme; returns at once.
                island::Request::Chime => unsafe {
                    let _ = windows::Win32::System::Diagnostics::Debug::MessageBeep(windows::Win32::UI::WindowsAndMessaging::MB_ICONASTERISK);
                },
                island::Request::CalcOpen(open) => {
                    if !open {
                        pressed_calc = None;
                        hand(0);
                        overlay::pin(false);
                        trim_at = Some(now + 3000.0);
                    }
                }
                // Off the UI thread, as the history's copies are: a busy clipboard is waited for.
                island::Request::CalcCopy(text) => {
                    let (send, clip) = (copy_sender.clone(), clip.clone());
                    let spawned = std::thread::Builder::new().name("pebl-clipcopy".into()).spawn(move || send(Event::CalcCopied(clip.copy_text(&text).is_ok())));
                    if spawned.is_err() {
                        island.calc_copied(false, now);
                    }
                }
                island::Request::LensClose => {
                    if let Some(session) = lens.take() {
                        session.send(crate::lens::Cmd::Close);
                    }
                }
            }
        }
        // The results card has settled: the helper may show the page.
        if island.lens_wants_show(now)
            && let Some(session) = &lens
        {
            session.send(crate::lens::Cmd::Show);
        }
        // The panel had keyboard focus: give it back to the app the user was in once the panel is gone.
        let panel_now = island.panel_open() || island.find_open() || island.calc_open();
        if was_panel && !panel_now {
            if !std::mem::take(&mut launched) && unsafe { GetForegroundWindow() } == hwnd {
                crate::clipboard::restore_foreground();
            }
        }
        was_panel = panel_now;
        if changed {
            record_until = now + 1600.0;
        }
        island.sync_region(&gfx, hwnd, overlay::manually_pinned(), now)?;
        // The extra backing area stays click-through whenever no visible popover occupies it.
        PINNED_BOUNDS.with(|bounds| bounds.set(Some(island.island_rect(now))));
        let active = island.performance_active();
        if active != perf_active {
            perf_active = active;
            let send = perf_sender.clone();
            crate::perf::set_active_with(active, move || Box::new(move |sample| send(Event::Perf(sample))));
        }
        // Paint what changed.
        let artwork = island.wants_artwork(now);
        if artwork != wanted_artwork {
            wanted_artwork = artwork;
            if let Some(media) = &media {
                let _ = media.send(crate::media::MonitorMessage::Artwork(artwork));
            }
        }
        // Shell icons for copied files: the icons thread lives while the clipboard panel shows (file search starts and
        // stops its own).
        if island.panel_open() {
            if icons.is_none() {
                let send = icon_sender.clone();
                icons = crate::search::win::icons::Icons::start(move |icon| send(Event::Icon(icon)));
            }
            if let Some(icons) = &icons {
                let wanted = island.panel.wanted_icons();
                if !wanted.is_empty() {
                    icons.want(wanted, (find::ICON_DIPS * monitor::island_scale_now()).round() as u32);
                }
            }
        } else if icons.is_some() && !island.find_open() {
            icons = None;
        }
        let recording = trace.is_some() && now < record_until;
        let description_ready = if island.hover && let Some((x, y)) = island.pointer {
            island.hover_tile(x, y, now)
        } else {
            island.clear_hot_tile(now);
            None
        };
        let animating = island.animating(now);
        let scrolling = island.scrolling(now);
        let full = island.dirty_all || animating || was_animating;
        let partial = island.partial_motion(now);
        let (win_w, win_h) = island.window();
        let paint_height = island.paint_height();
        // Clear the previous popover/Lens area once after its exit, then keep normal animation damage small.
        let damage_height = paint_height.max(previous_paint_height).min(win_h);
        let mut dirty = if full { gfx::Rect::new(0.0, 0.0, win_w, damage_height) } else { island.dirty };
        // A partial motion repaints its area every frame, plus once more after it settles.
        for r in [partial, was_partial].into_iter().flatten() {
            if !full {
                dirty = dirty.union(r);
            }
        }
        if !island.hidden {
            // The title layer moves with every repaint (it follows the same transitions); the draw commits both at once.
            let layers = full || partial.is_some() || was_partial.is_some() || island.layer_dirty || scrolling || was_scrolling;
            survive(hwnd, &mut gfx, &mut island, |gfx, island| {
                // A rebuilt device (`reset_device`) draws everything again.
                let (dirty, layers) = if island.dirty_all { (gfx::Rect::new(0.0, 0.0, win_w, damage_height), true) } else { (dirty, layers) };
                let paint = dirty.w > 0.0 && dirty.h > 0.0;
                if layers {
                    island.sync_layers(gfx, now)?;
                }
                if paint {
                    gfx.draw(dirty, |dc| island.paint(gfx, dc, dirty, now))?;
                    previous_paint_height = paint_height;
                } else if layers {
                    gfx.commit()?;
                }
                if paint || layers {
                    last_frame = now;
                }
                Ok(())
            })?;
        }
        if recording && let Some(out) = trace.as_mut() {
            let _ = writeln!(out, "{}", island.record(now));
        } else if let Some(out) = trace.as_mut() {
            let _ = out.flush();
        }
        island.dirty_all = false;
        island.dirty = gfx::Rect::default();
        was_animating = animating;
        was_scrolling = scrolling;
        was_partial = partial;

        // Wait until the next display refresh while something moves, otherwise until the next timer; any message (input,
        // a worker event) wakes the loop at once either way.
        let moving = (animating || scrolling || recording || partial.is_some()) && !island.hidden;
        if let Some(at) = trim_at
            && now >= at
        {
            trim_at = if island.hover || animating {
                Some(now + 1000.0)
            } else {
                unsafe {
                    let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
                }
                None
            };
        }
        let next_timer = timers.iter().map(|(_, at)| *at).chain(trim_at).chain(description_ready).map(|at| at - clock.now()).reduce(f64::min);
        let wait = match (moving, next_timer) {
            (true, t) => {
                let (mut ms, period) = next_vblank_ms();
                // Transitions draw every vblank (the display's own refresh rate). Only a marquee moves (slow, small): skip
                // vblanks until ~SLOW_FRAME_MS after the last frame.
                if !(animating || recording || partial.is_some()) {
                    let elapsed = clock.now() - last_frame;
                    while elapsed + ms < SLOW_FRAME_MS - period / 2.0 {
                        ms += period;
                    }
                }
                Some(ms.min(t.unwrap_or(f64::MAX)))
            }
            (false, t) => t,
        };
        let handles: &[HANDLE] = match wait {
            Some(ms) => {
                let due = -((ms.max(0.0)) * 10_000.0) as i64; // relative, in 100 ns
                unsafe { SetWaitableTimer(timer, &due, 0, None, None, false)? };
                std::slice::from_ref(&timer)
            }
            None => &[],
        };
        unsafe {
            MsgWaitForMultipleObjectsEx(Some(handles), INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        }
    }
}

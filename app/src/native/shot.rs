//! Region overlay for Google image search, drawn with the island's own DirectComposition/Direct2D
//! stack. It runs on its own thread (window + message loop). All selection math is in physical pixels of the
//! overlay's client area, which is also screen pixels minus the overlay's real origin, so per-monitor DPI never
//! enters the capture rectangle; only drawing converts to DIPs.

use super::gfx::{Font, Gfx, Rect, Text, rgb, rounded};
use crate::screenshot::virtual_screen;
use std::{cell::RefCell, io::Write};
use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::{
            Direct2D::Common::D2D_RECT_F,
            Gdi::{ClientToScreen, GetMonitorInfoW, HMONITOR, InvalidateRect, MONITOR_DEFAULTTONEAREST,
                MONITORINFO, MonitorFromPoint, ValidateRect},
        },
        System::{
            LibraryLoader::GetModuleHandleW,
            Threading::{
                AttachThreadInput, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, GetCurrentThreadId, INFINITE, SetWaitableTimer,
                TIMER_ALL_ACCESS, WaitForSingleObject,
            },
        },
        UI::{
            HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI},
            Input::KeyboardAndMouse::{SetCapture, ReleaseCapture, SetFocus},
            WindowsAndMessaging::*,
        },
    },
    core::{PCWSTR, w},
};

type PxRect = (i32, i32, i32, i32);

/// Normalised rectangle (x, y, w, h) spanned by two points, clamped to a `bounds` sized client area.
fn sel_rect(a: (i32, i32), b: (i32, i32), bounds: (i32, i32)) -> PxRect {
    let c = |v: i32, max: i32| v.clamp(0, max);
    let (x0, x1) = (c(a.0.min(b.0), bounds.0), c(a.0.max(b.0), bounds.0));
    let (y0, y1) = (c(a.1.min(b.1), bounds.1), c(a.1.max(b.1), bounds.1));
    (x0, y0, x1 - x0, y1 - y0)
}

/// The same rectangle in screen pixels, given the client origin on the virtual desktop (may be negative).
fn to_screen(origin: (i32, i32), r: PxRect) -> PxRect {
    (origin.0 + r.0, origin.1 + r.1, r.2, r.3)
}

fn label_text(w: i32, h: i32, buf: &mut [u8; 24]) -> &str {
    let mut rest = &mut buf[..];
    let _ = write!(&mut rest, "{w} × {h}");
    let used = 24 - rest.len();
    std::str::from_utf8(&buf[..used]).unwrap_or_default()
}

/// Smaller than this (DIPs) in either direction is a click, not a selection.
const MIN_DRAG: f32 = 3.0;

fn drag_is_large_enough(rect: PxRect, scale: f32) -> bool {
    let min = (MIN_DRAG * scale).round().max(2.0) as i32;
    rect.2 >= min && rect.3 >= min
}

fn cursor_monitor(point: POINT) -> HMONITOR {
    // SAFETY: The point is in virtual-desktop screen coordinates.
    unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST) }
}

fn monitor_scale(monitor: HMONITOR) -> f32 {
    let (mut x, mut y) = (0, 0);
    // SAFETY: Both DPI outputs are writable, and the monitor came from MonitorFromPoint.
    if unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y) }.is_ok() && x > 0 {
        x as f32 / 96.0
    } else {
        1.0
    }
}

fn monitor_rect(monitor: HMONITOR, fallback: PxRect) -> RECT {
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    // SAFETY: cbSize identifies the writable MONITORINFO structure.
    if unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        info.rcMonitor
    } else {
        let (x, y, w, h) = fallback;
        RECT { left: x, top: y, right: x + w, bottom: y + h }
    }
}

struct Drag {
    start: (i32, i32),
    cur: (i32, i32),
    scale: f32,
}

struct Ui {
    gfx: Gfx,
    hwnd: HWND,
    island: HWND,
    px: (i32, i32),
    origin: POINT,
    pointer_monitor: HMONITOR,
    scale: f32,
    hint_monitor: RECT,
    hint: Text,
    label_glyphs: Vec<Text>,
    drag: Option<Drag>,
    /// What the last paint covered (DIPs), so the next one also clears it.
    last: Rect,
    /// Times the wait to the next display refresh (high resolution: an ordinary sleep can last 15 ms).
    frame_timer: HANDLE,
    full_paint: bool,
    paint_pending: bool,
}

impl Drop for Ui {
    fn drop(&mut self) {
        // SAFETY: The timer belongs to this overlay alone.
        let _ = unsafe { CloseHandle(self.frame_timer) };
    }
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
    /// The grabbed region (a DIB), or why it failed, reported once the overlay is gone.
    static RESULT: RefCell<Option<Result<Vec<u8>, String>>> = const { RefCell::new(None) };
}

fn with_ui<R>(f: impl FnOnce(&mut Ui) -> R) -> Option<R> {
    UI.with(|u| u.try_borrow_mut().ok().and_then(|mut u| u.as_mut().map(f)))
}

impl Ui {
    fn sel(&self) -> Option<PxRect> {
        self.drag.as_ref().map(|d| sel_rect(d.start, d.cur, self.px))
    }

    fn update_pointer_monitor(&mut self, (x, y): (i32, i32)) -> bool {
        let monitor = cursor_monitor(POINT { x: self.origin.x + x, y: self.origin.y + y });
        if self.pointer_monitor == monitor {
            return false;
        }
        self.pointer_monitor = monitor;
        let scale = monitor_scale(monitor);
        let changed = self.scale != scale;
        self.scale = scale;
        changed
    }

    fn redraw(&mut self, full: bool) {
        // Keep a full repaint pending through coalescing, including scale-only resizes.
        self.full_paint |= full;
        if !self.paint_pending {
            // SAFETY: hwnd belongs to this thread. WM_PAINT coalesces pending drag updates.
            self.paint_pending = unsafe { InvalidateRect(Some(self.hwnd), None, false) }.as_bool();
        }
    }

    /// Repaints the old and new selection areas, or the entire surface after a layout change.
    fn paint(&mut self) {
        let full = self.full_paint;
        if full && self.gfx.resize((self.px.0 as u32, self.px.1 as u32), self.scale).is_err() {
            return;
        }
        let s = self.scale;
        let whole = Rect::new(0.0, 0.0, self.px.0 as f32 / s, self.px.1 as f32 / s);
        let mut label_buf = [0; 24];
        let sel = if let Some((x, y, w, h)) = self.sel() {
            let r = Rect::new(x as f32 / s, y as f32 / s, w as f32 / s, h as f32 / s);
            Some((r, label_text(w, h, &mut label_buf)))
        } else {
            None
        };
        let label = sel.as_ref().and_then(|(r, text)| {
            let (w, h) = text.split_once(" × ")?;
            let digit = |byte| &self.label_glyphs[(byte - b'0') as usize];
            let glyphs = w.bytes().map(digit).chain([&self.label_glyphs[10]]).chain(h.bytes().map(digit));
            let width: f32 = glyphs.clone().map(|glyph| glyph.width).sum();
            let rect = Rect::new(r.x, r.y - 6.0 - 21.0, width + 16.0, 21.0);
            Some((glyphs, rect))
        });
        let now = match (&sel, &label) {
            (Some((r, _)), Some((_, l))) => r.inflate(3.0).union(l.inflate(1.0)),
            (Some((r, _)), None) => r.inflate(3.0),
            _ => Rect::default(),
        };
        let dirty = if full { whole } else { self.last.union(now) };
        let hint = &self.hint;
        let gfx = &self.gfx;
        let result = gfx.draw(dirty, |dc| unsafe {
            let Some(brush) = gfx.solid(dc) else { return };
            let fill = |r: Rect, c| {
                if r.w > 0.0 && r.h > 0.0 {
                    brush.SetColor(&c);
                    dc.FillRectangle(&D2D_RECT_F { left: r.x, top: r.y, right: r.x + r.w, bottom: r.y + r.h }, &brush);
                }
            };
            match &sel {
                None => {
                    fill(whole, rgb(0, 0.3));
                    // Hint pill: 7px 14px padding, 1px border, fully rounded.
                    let (w, h) = (hint.width + 28.0 + 2.0, 17.0 + 14.0 + 2.0);
                    let center = ((self.hint_monitor.left - self.origin.x) as f32
                        + (self.hint_monitor.right - self.hint_monitor.left) as f32 / 2.0) / s;
                    let x = (center - w / 2.0).round();
                    let y = (self.hint_monitor.top - self.origin.y) as f32 / s + 18.0;
                    brush.SetColor(&rgb(0x141414, 0.85));
                    dc.FillRoundedRectangle(&rounded(x, y, w, h, h / 2.0, h / 2.0), &brush);
                    brush.SetColor(&rgb(0xffffff, 0.14));
                    dc.DrawRoundedRectangle(&rounded(x + 0.5, y + 0.5, w - 1.0, h - 1.0, h / 2.0 - 0.5, h / 2.0 - 0.5), &brush, 1.0, None);
                    brush.SetColor(&rgb(0xf4f4f4, 1.0));
                    hint.draw(dc, &brush, x + 15.0, y + 8.0);
                }
                Some((r, _)) => {
                    // Everything but the selection is dimmed.
                    let dim = rgb(0, 0.4);
                    fill(Rect::new(0.0, 0.0, whole.w, r.y), dim);
                    fill(Rect::new(0.0, r.y + r.h, whole.w, whole.h - r.y - r.h), dim);
                    fill(Rect::new(0.0, r.y, r.x, r.h), dim);
                    fill(Rect::new(r.x + r.w, r.y, whole.w - r.x - r.w, r.h), dim);
                    // 2px white border and 1px dark ring both outside the selected rect (content-box `.sel`).
                    brush.SetColor(&rgb(0, 0.45));
                    let o = r.inflate(2.5);
                    dc.DrawRectangle(&D2D_RECT_F { left: o.x, top: o.y, right: o.x + o.w, bottom: o.y + o.h }, &brush, 1.0, None);
                    brush.SetColor(&rgb(0xffffff, 1.0));
                    let i = r.inflate(1.0);
                    dc.DrawRectangle(&D2D_RECT_F { left: i.x, top: i.y, right: i.x + i.w, bottom: i.y + i.h }, &brush, 2.0, None);
                    if let Some((glyphs, l)) = &label {
                        brush.SetColor(&rgb(0x141414, 0.9));
                        dc.FillRoundedRectangle(&rounded(l.x, l.y, l.w, l.h, 6.0, 6.0), &brush);
                        brush.SetColor(&rgb(0xf4f4f4, 1.0));
                        let mut x = l.x + 8.0;
                        for glyph in glyphs.clone() {
                            glyph.draw(dc, &brush, x, l.y + 3.0);
                            x += glyph.width;
                        }
                    }
                }
            }
        });
        if result.is_ok() {
            self.last = now;
            self.full_paint = false;
        } else if result.is_err_and(|e| super::gfx::is_lost(&e)) && self.gfx.recover(self.hwnd).is_ok() {
            self.full_paint = true;
            // SAFETY: hwnd belongs to this thread; WM_PAINT repaints on the new device.
            unsafe { let _ = InvalidateRect(Some(self.hwnd), None, false); }
        }
    }
}

fn place_virtual_screen(hwnd: HWND, (x, y, w, h): PxRect) -> bool {
    // SAFETY: This thread owns hwnd. Skip an unchanged rect so a synchronous DPI notification
    // from SetWindowPos cannot cause a second placement.
    unsafe {
        let mut rect = RECT::default();
        let already_placed = GetWindowRect(hwnd, &mut rect).is_ok()
            && (rect.left, rect.top, rect.right - rect.left, rect.bottom - rect.top) == (x, y, w, h);
        already_placed || SetWindowPos(hwnd, None, x, y, w, h, SWP_NOACTIVATE | SWP_NOZORDER).is_ok()
    }
}

fn client_geometry(hwnd: HWND) -> Option<(POINT, (i32, i32))> {
    let mut rect = RECT::default();
    let mut origin = POINT::default();
    // SAFETY: Both outputs are writable and owned by this call.
    unsafe {
        GetClientRect(hwnd, &mut rect).ok()?;
        ClientToScreen(hwnd, &mut origin).as_bool().then_some((origin, (rect.right, rect.bottom)))
    }
}

/// Opens the region overlay on its own thread (own message loop + window). `island` is excluded from the capture.
/// `on_end` runs once with an in-memory JPEG or capture error, or None when cancelled.
pub fn open(island: HWND, on_end: impl FnOnce(Option<Result<Vec<u8>, String>>) + Send + 'static) {
    let island = island.0 as isize;
    let _ = std::thread::Builder::new().name("pebl-shot".into()).spawn(move || {
        on_end(run(HWND(island as *mut _)).map(|grabbed| grabbed.and_then(|dib| crate::lens::encode(&dib))));
    });
}

/// Runs the Lens selector to its end and returns its captured DIB (None: cancelled).
fn run(island: HWND) -> Option<Result<Vec<u8>, String>> {
    unsafe {
        let instance = GetModuleHandleW(None).ok()?;
        let class = w!("PeblShot");
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: instance.into(), lpszClassName: class, hCursor: LoadCursorW(None, IDC_CROSS).ok()?, ..Default::default() };
        RegisterClassW(&wc); // already registered the second time: fine
        let bounds @ (x, y, w, h) = virtual_screen();
        let ex = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP;
        let hwnd = CreateWindowExW(ex, class, w!("pebl Image Search"), WS_POPUP, x, y, w, h, None, None, Some(instance.into()), None).ok()?;
        let Some((origin, px)) = place_virtual_screen(hwnd, bounds).then(|| client_geometry(hwnd)).flatten() else {
            let _ = DestroyWindow(hwnd);
            return None;
        };
        let mut cursor = origin;
        let _ = GetCursorPos(&mut cursor);
        let pointer_monitor = cursor_monitor(cursor);
        let hint_monitor = monitor_rect(pointer_monitor, bounds);
        let scale = monitor_scale(pointer_monitor);
        let ui = (|| -> windows::core::Result<Ui> {
            let gfx = Gfx::new(hwnd)?;
            let hint_text = "Drag to search a region on Google · Esc to cancel";
            let hint = Font::new(&gfx.dwrite, 13.0, 400.0, 17.0, false, 0.0)?.layout(&gfx.dwrite, hint_text)?;
            let label_font = Font::new(&gfx.dwrite, 11.0, 400.0, 15.0, true, 0.0)?;
            let label_glyphs = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9", " × "]
                .into_iter().map(|glyph| label_font.layout(&gfx.dwrite, glyph)).collect::<windows::core::Result<_>>()?;
            // Last: nothing below can fail and leave it open.
            let frame_timer = CreateWaitableTimerExW(None, PCWSTR::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0)?;
            Ok(Ui { gfx, hwnd, island, px, origin, pointer_monitor, scale, hint_monitor,
                hint, label_glyphs, drag: None, last: Rect::default(), frame_timer, full_paint: true, paint_pending: false })
        })();
        let Ok(mut ui) = ui else {
            let _ = DestroyWindow(hwnd);
            return None;
        };
        ui.paint();
        if ui.full_paint {
            let _ = DestroyWindow(hwnd);
            return None;
        }
        UI.with(|u| *u.borrow_mut() = Some(ui));
        let _ = ShowWindow(hwnd, SW_SHOW);
        focus(hwnd);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if IsWindow(Some(hwnd)).as_bool() {
            let _ = DestroyWindow(hwnd);
        }
        UI.with(|u| u.borrow_mut().take());
        RESULT.with(|r| r.borrow_mut().take())
    }
}

/// Takes keyboard focus so Esc works; borrows the foreground thread's input state if Windows refuses.
pub(crate) unsafe fn focus(hwnd: HWND) {
    unsafe {
        if SetForegroundWindow(hwnd).as_bool() {
            let _ = SetFocus(Some(hwnd));
            return;
        }
        let foreground = GetWindowThreadProcessId(GetForegroundWindow(), None);
        let me = GetCurrentThreadId();
        let attached = foreground != 0 && foreground != me && AttachThreadInput(me, foreground, true).as_bool();
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
        if attached {
            let _ = AttachThreadInput(me, foreground, false);
        }
    }
}

pub(super) fn point(lp: LPARAM) -> (i32, i32) {
    (lp.0 as i16 as i32, (lp.0 >> 16) as i16 as i32)
}

/// A drag ended: capture it, or reset when it was too small.
fn finish(hwnd: HWND) {
    let Some((island, rect)) = with_ui(|ui| {
        let drag = ui.drag.take()?;
        let rect = sel_rect(drag.start, drag.cur, ui.px);
        if !drag_is_large_enough(rect, drag.scale) {
            ui.redraw(true);
            return None;
        }
        ui.paint_pending = false;
        Some((ui.island, to_screen((ui.origin.x, ui.origin.y), rect)))
    })
    .flatten() else {
        return;
    };
    let (x, y, w, h) = rect;
    let windows = [hwnd, island];
    let excluded = if island.0.is_null() { &windows[..1] } else { &windows[..] };
    let captured = crate::screenshot::capture_region(excluded, x, y, w, h);
    // SAFETY: A synchronous display notification during capture can have cancelled our window.
    if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        return;
    }
    RESULT.with(|r| *r.borrow_mut() = Some(captured));
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
}

fn cancel(hwnd: HWND) {
    // SAFETY: The overlay belongs to the current thread, as does its mouse capture.
    unsafe {
        let _ = ReleaseCapture();
        let _ = DestroyWindow(hwnd);
    }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_LBUTTONDOWN => {
                let p = point(lp);
                with_ui(|ui| {
                    ui.update_pointer_monitor(p);
                    ui.drag = Some(Drag { start: p, cur: p, scale: ui.scale });
                    ui.redraw(true);
                });
                SetCapture(hwnd);
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let p = point(lp);
                with_ui(|ui| {
                    let scale_changed = ui.update_pointer_monitor(p);
                    let moved = ui.drag.as_mut().is_some_and(|drag| {
                        std::mem::replace(&mut drag.cur, p) != p
                    });
                    if scale_changed || moved {
                        ui.redraw(scale_changed);
                    }
                });
                LRESULT(0)
            }
            WM_PAINT => {
                // DirectComposition draws to its own surface. Clear the Win32 update region first.
                let _ = ValidateRect(Some(hwnd), None);
                let painted = with_ui(|ui| {
                    let due = std::mem::take(&mut ui.paint_pending);
                    if due {
                        ui.paint();
                    }
                    due.then_some(ui.frame_timer)
                });
                if let Some(Some(timer)) = painted {
                    // One frame per display refresh, however often the mouse reports: the moves that arrive until the
                    // next one are all in the next frame.
                    let due = -((super::next_vblank_ms().0.max(0.0)) * 10_000.0) as i64; // relative, in 100 ns
                    if SetWaitableTimer(timer, &due, 0, None, None, false).is_ok() {
                        WaitForSingleObject(timer, INFINITE);
                    }
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let _ = ReleaseCapture();
                let p = point(lp);
                with_ui(|ui| {
                    let scale_changed = ui.update_pointer_monitor(p);
                    if let Some(d) = ui.drag.as_mut() {
                        d.cur = p;
                    }
                    if scale_changed {
                        ui.redraw(true);
                    }
                });
                finish(hwnd);
                LRESULT(0)
            }
            // Any other button cancels (screenshot.js). The overlay closes on the release, so it never reaches the app
            // underneath (a right-button release there opened its context menu, which then ate the next click).
            WM_RBUTTONDOWN | WM_MBUTTONDOWN => {
                SetCapture(hwnd);
                LRESULT(0)
            }
            WM_RBUTTONUP | WM_MBUTTONUP => {
                cancel(hwnd);
                LRESULT(0)
            }
            WM_KEYDOWN if wp.0 == 0x1B => {
                cancel(hwnd);
                LRESULT(0)
            }
            WM_DISPLAYCHANGE => {
                cancel(hwnd);
                LRESULT(0)
            }
            WM_DPICHANGED => {
                let placed = place_virtual_screen(hwnd, virtual_screen());
                if let Some((origin, px)) = placed.then(|| client_geometry(hwnd)).flatten() {
                    with_ui(|ui| {
                        ui.origin = origin;
                        ui.px = px;
                        ui.redraw(true);
                    });
                } else {
                    cancel(hwnd);
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rect_is_normalised_and_clamped() {
        assert_eq!(sel_rect((50, 40), (10, 90), (100, 100)), (10, 40, 40, 50));
        assert_eq!(sel_rect((-20, 10), (120, 300), (100, 100)), (0, 10, 100, 90));
    }

    #[test]
    fn maps_to_screen_with_negative_origin() {
        // Left monitor at x = -1920, overlay spans both; selection 100,50 .. 400,250 of the overlay.
        let r = sel_rect((100, 50), (400, 250), (3840, 1080));
        assert_eq!(to_screen((-1920, -200), r), (-1820, -150, 300, 200));
    }

    #[test]
    fn label_is_w_by_h() {
        let mut buf = [0; 24];
        assert_eq!(label_text(300, 200, &mut buf), "300 × 200");
        assert_eq!(label_text(i32::MAX, i32::MAX, &mut buf), "2147483647 × 2147483647");
    }

    #[test]
    fn drag_minimum_tracks_scale_at_drag_start() {
        // Threshold is round(3 DIPs * scale), with a 2 px floor.
        for (scale, threshold) in [(0.5, 2), (1.0, 3), (1.25, 4), (1.5, 5), (2.0, 6)] {
            assert!(!drag_is_large_enough((20, 20, threshold - 1, threshold), scale));
            assert!(!drag_is_large_enough((20, 20, threshold, threshold - 1), scale));
            assert!(drag_is_large_enough((20, 20, threshold, threshold), scale));
        }
    }

    #[test]
    fn selection_clamps_to_client_edges() {
        assert_eq!(sel_rect((-20, -10), (15, 25), (100, 80)), (0, 0, 15, 25));
        assert_eq!(sel_rect((90, 70), (120, 100), (100, 80)), (90, 70, 10, 10));
    }
}

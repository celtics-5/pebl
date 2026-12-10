//! Native settings window (replaces settings.html): a normal top-level window on its own thread, drawn with the same
//! Direct2D stack as the island. Values are DIPs of a 720x440 client: a menu on the left (as in
//! Windows 11 Settings), one category's page on the right, scrolled only if it is taller than that. Transitions use the CSS timings (`anim`). Nothing is painted while nothing changes.
//! Follows Windows' light or dark app mode; Tab, arrows, Space and Enter reach every control (focus ring as in Windows).

use super::{
    anim::{Ease, Prop, t},
    gfx::{Font, Gfx, Matrix3x2, Pt, Rect, Text, d2d, mul, rgb, rounded, scale_at, svg_path, translate},
    monitor::{self, Monitor, Orientation},
    settings_search::{self as search, Button, List, Section},
};
use std::{
    cell::RefCell,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicUsize, Ordering},
    },
    time::Instant,
};
use windows::{
    Win32::{
        Foundation::{COLORREF, HANDLE, HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::{
            Direct2D::{Common::*, *},
            DirectWrite::{DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER, IDWriteInlineObject},
            Dwm::DwmSetWindowAttribute,
            Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect, MonitorFromWindow},
        },
        System::{
            LibraryLoader::GetModuleHandleW,
            Threading::{CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, INFINITE, SetWaitableTimer, TIMER_ALL_ACCESS},
        },
        UI::{
            Controls::Dialogs::{CC_FULLOPEN, CC_RGBINIT, CHOOSECOLORW, ChooseColorW},
            HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow},
            Input::KeyboardAndMouse::{GetKeyState, ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP},
            WindowsAndMessaging::*,
        },
    },
    core::{PCWSTR, w},
};

#[derive(Clone, Debug, PartialEq)]
pub struct State {
    pub theme: String,
    pub custom_accent: String,
    /// The live accent (the wallpaper's when `theme == "wallpaper"`).
    pub shown_accent: String,
    pub glass: u32,
    pub pill_glass: u32,
    pub glass_linked: bool,
    pub units: String,
    pub clip_paused: bool,
    pub clip_limit: usize,
    pub clip_skip_private: bool,
    pub monitor: Option<String>,
    pub monitors: Vec<Monitor>,
    pub search: search::State,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    Theme(String),
    Accent(String),
    Glass { pill: u32, expanded: u32, linked: bool },
    Units(String),
    ClipPaused(bool),
    ClipLimit(usize),
    ClipSkipPrivate(bool),
    Monitor(Option<String>),
    SearchFolders(Vec<String>),
    SearchExcluded(Vec<String>),
    SearchRebuild,
    /// true: Full Drive.
    SearchScope(bool),
    /// Close the island (About > Quit).
    Quit,
}

const W: f32 = 720.0;
const H: f32 = 440.0;
/// The menu's width; the page starts right of it.
const SIDE: f32 = 180.0;
/// The page's cards: left edge and width.
pub const CX: f32 = 204.0;
pub const CW: f32 = 492.0;
/// Page content scrolls under this line (the page title stays above it); the first card starts at `FIRST`.
const TOP: f32 = 64.0;
pub const FIRST: f32 = 72.0;
const DISPLAY_ROW_H: f32 = 44.0;
/// Close only: a fixed-size window would otherwise show a greyed-out maximize button.
const SETTINGS_STYLE: WINDOW_STYLE = WINDOW_STYLE(WS_OVERLAPPED.0 | WS_CAPTION.0 | WS_SYSMENU.0);
const SETTINGS_EX: WINDOW_EX_STYLE = WS_EX_NOREDIRECTIONBITMAP;
const WM_STATE: u32 = WM_APP + 2;
const MOUSE_LEAVE: u32 = 0x02A3;
const SLIDER_W: f32 = 150.0;
/// The text greys, shared with the island.
use super::gfx::{T1, T2, T3};

static LIVE: AtomicBool = AtomicBool::new(false);
static HWND_RAW: AtomicIsize = AtomicIsize::new(0);
static PENDING: Mutex<Option<State>> = Mutex::new(None);
/// The page last shown, reopened next time (for as long as the app runs).
static LAST_PAGE: AtomicUsize = AtomicUsize::new(0);
/// Windows' Accessibility > Text size, in percent (read when the window opens).
static TEXT_SCALE: AtomicU32 = AtomicU32::new(100);
/// The drag strip along the top: the content runs under the caption buttons (Mica title bar).
const CAPTION_H: f32 = 40.0;
/// Windows' app mode (Personalization > Colors): read on open and whenever it changes.
static LIGHT: AtomicBool = AtomicBool::new(false);
/// False where DWM has no Mica (Windows 10, early Windows 11): a solid background is painted instead.
static MICA: AtomicBool = AtomicBool::new(true);

/// A per-user registry DWORD, if present.
fn reg_dword(key: PCWSTR, name: PCWSTR) -> Option<u32> {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    let (mut value, mut size) = (0u32, 4u32);
    // SAFETY: value and size are live stack outputs of the declared size.
    unsafe { RegGetValueW(HKEY_CURRENT_USER, key, name, RRF_RT_REG_DWORD, None, Some(&mut value as *mut u32 as *mut _), Some(&mut size)) }.is_ok().then_some(value)
}

fn read_light() -> bool {
    reg_dword(w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"), w!("AppsUseLightTheme")) == Some(1)
}

/// Dark or light title bar to match the app mode.
fn set_dark_caption(hwnd: HWND) {
    let dark = i32::from(!light());
    // SAFETY: a live 4-byte attribute value.
    let _ = unsafe { DwmSetWindowAttribute(hwnd, windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE(20), &dark as *const i32 as *const _, 4) };
}

fn light() -> bool {
    LIGHT.load(Ordering::Relaxed)
}

/// The island's text greys (T1/T2/T3) on dark; Windows 11's light-mode text greys on light.
pub(crate) fn fg(c: u32, a: f32) -> D2D1_COLOR_F {
    if !light() {
        return rgb(c, a);
    }
    rgb(if c == T1 { 0x1a1a1a } else if c == T2 { 0x5d5d5d } else { 0x8b8b8b }, a)
}

/// Hover and selection washes: white over dark Mica, black over light.
fn wash(a: f32) -> D2D1_COLOR_F {
    if light() { rgb(0, a) } else { rgb(0xffffff, a) }
}

/// Hairline edges of raised things (cards, buttons, thumbs).
fn edge(a: f32) -> D2D1_COLOR_F {
    if light() { rgb(0, 0.07) } else { rgb(0xffffff, a) }
}

/// Raised fills (buttons, segment and slider thumbs): a faint white layer on dark, near-solid white on light.
fn raised(a: f32) -> D2D1_COLOR_F {
    if light() { rgb(0xffffff, 0.75) } else { rgb(0xffffff, a) }
}

/// Sunken fills (segment tracks) and dividers.
fn well(a: f32) -> D2D1_COLOR_F {
    if light() { rgb(0, a * 0.25) } else { rgb(0, a) }
}

/// Black or white, whichever reads on the accent.
fn on_accent(acc: [f32; 3], a: f32) -> D2D1_COLOR_F {
    if 0.2126 * acc[0] + 0.7152 * acc[1] + 0.0722 * acc[2] > 0.5 { rgb(0x000000, 0.9 * a) } else { rgb(0xffffff, a) }
}

fn blend(a: D2D1_COLOR_F, b: D2D1_COLOR_F, k: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: lerp(a.r, b.r, k), g: lerp(a.g, b.g, k), b: lerp(a.b, b.b, k), a: lerp(a.a, b.a, k) }
}

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_NAME: PCWSTR = w!("pebl");

/// Starts with Windows (the per-user Run entry exists).
fn autostart() -> bool {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
    // SAFETY: a presence check; no buffers.
    unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_NAME, RRF_RT_REG_SZ, None, None, None) }.is_ok()
}

/// Adds or removes the Run entry for this exe; false if Windows refused.
fn set_autostart(on: bool) -> bool {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegDeleteKeyValueW, RegSetKeyValueW};
    // SAFETY: the value is a live NUL-terminated UTF-16 buffer of the byte length passed.
    unsafe {
        if !on {
            return RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_NAME).is_ok();
        }
        let Ok(exe) = std::env::current_exe() else { return false };
        let value: Vec<u16> = format!("\"{}\"", exe.display()).encode_utf16().chain([0]).collect();
        RegSetKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_NAME, REG_SZ.0, Some(value.as_ptr().cast()), (value.len() * 2) as u32).is_ok()
    }
}

fn read_text_scale() -> u32 {
    reg_dword(w!("Software\\Microsoft\\Accessibility"), w!("TextScaleFactor")).map_or(100, |v| v.clamp(100, 225))
}

/// DIPs to pixels: the monitor's DPI times Windows' text size (the whole window grows, so its layout holds).
fn ui_scale(dpi: u32) -> f32 {
    dpi.max(96) as f32 / 96.0 * TEXT_SCALE.load(Ordering::Relaxed) as f32 / 100.0
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

/// Opens the window (or focuses it if already open). Runs on its own thread with its own message loop.
pub fn open(state: State, on_change: impl Fn(Change) + Send + 'static) {
    if LIVE.swap(true, Ordering::SeqCst) {
        let raw = HWND_RAW.load(Ordering::SeqCst);
        if raw != 0 {
            unsafe {
                let hwnd = HWND(raw as *mut _);
                if IsIconic(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                }
                let _ = SetForegroundWindow(hwnd);
            }
        }
        return;
    }
    let spawned = std::thread::Builder::new().name("pebl-settings".into()).spawn(move || {
        if let Err(error) = run(state, Box::new(on_change)) {
            eprintln!("settings window: {error}");
        }
        closed();
    });
    if spawned.is_err() {
        closed();
    }
}

fn closed() {
    let mut pending = PENDING.lock().unwrap();
    *pending = None;
    HWND_RAW.store(0, Ordering::SeqCst);
    LIVE.store(false, Ordering::SeqCst);
}

/// True while the window exists.
pub fn is_open() -> bool {
    LIVE.load(Ordering::SeqCst)
}

/// Pushes new state into the open window (no-op when closed).
pub fn update(state: State) {
    let raw = {
        let mut pending = PENDING.lock().unwrap();
        if !LIVE.load(Ordering::SeqCst) {
            return;
        }
        *pending = Some(state);
        HWND_RAW.load(Ordering::SeqCst)
    };
    if raw == 0 {
        return;
    }
    unsafe {
        let _ = PostMessageW(Some(HWND(raw as *mut _)), WM_STATE, WPARAM(0), LPARAM(0));
    }
}

// ---------------------------------------------------------------- model

#[derive(Clone, Copy, PartialEq, Debug)]
enum Hit {
    None,
    Btn(usize),
    Monitor(usize),
    /// The accent circle: the color picker.
    Custom,
    Slider(usize),
    Toggle(usize),
    Search(Button),
    Nav(usize),
    Reset,
    Quit,
    /// The scrollbar along the right edge.
    Scroll,
}

/// What the keyboard focus is on (Tab order follows the page, top to bottom).
#[derive(Clone, Copy, PartialEq, Debug)]
enum Focus {
    Nav(usize),
    /// A segmented control, by group: Left and Right choose.
    Seg(usize),
    Toggle(usize),
    Slider(usize),
    Custom,
    Monitor(usize),
    Search(Button),
    Reset,
    Quit,
}

const P_GENERAL: usize = 0;
const P_APPEARANCE: usize = 1;
const P_CLIPBOARD: usize = 2;
const P_SEARCH: usize = 3;
const P_ABOUT: usize = 4;

/// The menu: name and 24-unit icon, one per page. About sits apart, at the bottom.
const PAGES: [(&str, &str); 5] = [
    ("General", "M5 4h14a2 2 0 0 1 2 2v9a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2zM8.5 21h7M12 17v4"),
    ("Appearance", "M12 3a9 9 0 1 0 0 18a9 9 0 1 0 0-18zM12 3v18M12 7.5h6.2M12 12h9M12 16.5h6.2"),
    ("Clipboard", super::clip_tile::ICON_CLIP),
    ("File search", "M10.5 4a6.5 6.5 0 1 0 0 13a6.5 6.5 0 1 0 0-13zM15.3 15.3L20 20"),
    ("About", "M12 3a9 9 0 1 0 0 18a9 9 0 1 0 0-18zM12 11v5.5M12 7.5v.01"),
];

fn nav_rect(i: usize) -> Rect {
    let y = if i == P_ABOUT { H - 16.0 - 34.0 } else { FIRST + 38.0 * i as f32 };
    Rect::new(12.0, y, SIDE - 24.0, 34.0)
}

/// The General page's monitor list sits under its own title, below the first card (two rows).
const DISPLAY_TOP: f32 = FIRST + 118.0 + 20.0 + 28.0;
/// Radio rows: the circle's centre from the row's left, and how far the text moves right for it.
const RADIO_X: f32 = 20.0;
pub const RADIO_INSET: f32 = 31.0;

/// A modal dialog a click asks for (opened with no borrow of the app held).
enum Dialog {
    Color(String),
    Folder(List),
}

const G_THEME: usize = 1;
const G_UNITS: usize = 2;
const G_HISTORY: usize = 3;
const G_LIMIT: usize = 4;
const G_PRIVATE: usize = 5;
const G_AUTOSTART: usize = 6;
/// A row with nothing to change (About).
const G_INFO: usize = 7;
const G_RESET: usize = 8;
const G_QUIT: usize = 10;

const G_PILL: usize = usize::MAX;
const G_EXPANDED: usize = usize::MAX - 1;
const G_LINK: usize = usize::MAX - 2;
const TOGGLES: [usize; 4] = [G_AUTOSTART, G_LINK, G_HISTORY, G_PRIVATE];

/// A Windows 11 toggle switch with its On/Off word.
struct Toggle {
    page: usize,
    group: usize,
    rect: Rect,
    mix: Prop,
    hov: Prop,
}

struct Btn {
    page: usize,
    group: usize,
    value: &'static str,
    rect: Rect,
    label: Text,
    sel: Prop,
    hov: Prop,
    scale: Prop,
}

struct Label {
    text: Text,
    x: f32,
    y: f32,
    color: u32,
}

pub struct Fonts {
    pub btn: Font,
    out: Font,
    pub name: Font,
    pub hint: Font,
    /// Group titles over cards.
    pub group: Font,
    /// Ellipsis signs for `name` and `hint`.
    ellipsis: [IDWriteInlineObject; 2],
}

impl Fonts {
    /// A name over its hint, both trimmed with an ellipsis at `width`.
    pub fn row(&self, gfx: &Gfx, name: &str, hint: &str, width: f32) -> windows::core::Result<(Text, Text)> {
        let trim = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, ..Default::default() };
        let (name, hint) = (self.name.layout(&gfx.dwrite, name)?, self.hint.layout(&gfx.dwrite, hint)?);
        // SAFETY: each layout and its trimming sign come from the same factory.
        unsafe {
            for (t, e) in [(&name, &self.ellipsis[0]), (&hint, &self.ellipsis[1])] {
                t.layout.SetMaxWidth(width)?;
                t.layout.SetTrimming(&trim, e)?;
            }
        }
        Ok((name, hint))
    }
}

/// A button as wide as its label plus padding, at least 72.
pub fn button_w(label: &Text) -> f32 {
    (label.width + 24.0).max(72.0)
}

struct MonitorRow {
    rect: Rect,
    name: Text,
    hint: Text,
}

struct Nav {
    label: Text,
    icon: ID2D1PathGeometry1,
    hov: Prop,
}

/// What a page holds besides its buttons (the display card and the search section lay themselves out).
#[derive(Default)]
struct Page {
    labels: Vec<Label>,
    cards: Vec<Rect>,
    dividers: Vec<Rect>,
    /// Segmented controls and their groups.
    segs: Vec<(Rect, usize)>,
}

struct DisplayCard {
    card: Rect,
    rows: Vec<MonitorRow>,
    selected: usize,
}

impl DisplayCard {
    fn new(gfx: &Gfx, fonts: &Fonts, top: f32, st: &State) -> windows::core::Result<Self> {
        let count = st.monitors.len();
        let selected = monitor::pick(&st.monitors, st.monitor.as_deref()).filter(|&i| {
            st.monitor.as_deref().is_some_and(|id| st.monitors[i].id.eq_ignore_ascii_case(id))
        });
        let primary_name = st.monitors.iter().find(|m| m.primary).map_or("No primary monitor found", |m| m.name.as_str());
        let disconnected = st.monitor.is_some() && selected.is_none();
        let card = Rect::new(CX, top, CW, 8.0 + DISPLAY_ROW_H * (count + 1) as f32);
        let mut rows = Vec::with_capacity(count + 1);
        let mut add = |label: &str, hint: &str| -> windows::core::Result<()> {
            let rect = Rect::new(CX + 6.0, top + 4.0 + rows.len() as f32 * DISPLAY_ROW_H, CW - 12.0, DISPLAY_ROW_H);
            let (name, hint) = fonts.row(gfx, label, hint, rect.w - 20.0 - RADIO_INSET)?;
            rows.push(MonitorRow { rect, name, hint });
            Ok(())
        };
        let primary_hint = if disconnected { format!("Your monitor is disconnected \u{b7} using {primary_name}") } else { format!("Follows Windows \u{b7} {primary_name}") };
        add("Primary monitor", &primary_hint)?;
        for m in &st.monitors {
            let (w, h) = (m.rect.right - m.rect.left, m.rect.bottom - m.rect.top);
            let dpi = (m.dpi as f64 * 100.0 / 96.0).round() as u32;
            // Only the unusual is worth a word.
            let turned = match m.orientation {
                Orientation::Landscape => "",
                Orientation::Portrait => " \u{b7} portrait",
                Orientation::LandscapeFlipped => " \u{b7} upside down",
                Orientation::PortraitFlipped => " \u{b7} portrait, flipped",
            };
            add(&m.name, &format!("{w} \u{d7} {h} \u{b7} {dpi} %{turned}"))?;
        }
        Ok(Self { card, rows, selected: selected.map_or(0, |i| i + 1) })
    }
}

struct App {
    hwnd: HWND,
    gfx: Gfx,
    fonts: Fonts,
    cb: Box<dyn Fn(Change) + Send>,
    st: State,
    clock: Instant,
    btns: Vec<Btn>,
    toggles: Vec<Toggle>,
    /// "On" and "Off", beside the toggles.
    on_off: [Text; 2],
    /// The small window title in the caption strip.
    title: Text,
    autostart: bool,
    reset: Rect,
    /// "Reset" and, once pressed, "Reset all?" (a second press resets).
    reset_label: [Text; 2],
    quit: Rect,
    quit_label: Text,
    quit_hov: Prop,
    /// The accent circle beside Theme (opens the color picker).
    custom: Rect,
    custom_hov: Prop,
    reset_armed: bool,
    reset_hov: Prop,
    /// The scrollbar: widens under the pointer (as in Windows 11); a drag holds the pointer's y and the scroll it began at.
    scroll_hov: Prop,
    scroll_drag: Option<(f32, f32)>,
    focus: Option<Focus>,
    /// The ring shows only after keyboard use (as in Windows).
    focus_visible: bool,
    nav: Vec<Nav>,
    pages: [Page; 5],
    titles: Vec<Text>,
    page: usize,
    /// The menu's selection (its top), and the entrance of the page just chosen.
    nav_y: Prop,
    enter_y: Prop,
    enter_op: Prop,
    hint_custom: Text,
    hint_wall: Text,
    hint_x: f32,
    hint_y: f32,
    out: [Text; 2],
    out_right: f32,
    out_y: [f32; 2],
    track: [Rect; 2],
    last_glass: usize,
    display: DisplayCard,
    search: Section,
    view_h: f32,
    scroll: f32,
    surface_dirty: bool,
    hover: Hit,
    pressed: Hit,
    slider_scale: [Prop; 4],
    acc_from: [f32; 3],
    acc_to: [f32; 3],
    acc_mix: Prop,
    dirty: bool,
    was_anim: bool,
    tracking: bool,
}

pub(crate) fn hex_rgb(s: &str) -> [f32; 3] {
    let v = u32::from_str_radix(s.trim_start_matches('#'), 16).unwrap_or(0xa8c7fa);
    [((v >> 16) & 255) as f32 / 255.0, ((v >> 8) & 255) as f32 / 255.0, (v & 255) as f32 / 255.0]
}

fn lerp(a: f32, b: f32, k: f32) -> f32 {
    a + (b - a) * k
}

fn col(c: [f32; 3], a: f32) -> D2D1_COLOR_F {
    crate::native::gfx::color(c[0], c[1], c[2], a)
}

/// A settings card: Windows 11's layer fill with a hairline edge (8 DIP corners, the container level).
pub(crate) fn card(dc: &ID2D1DeviceContext, brush: &ID2D1SolidColorBrush, r: Rect) {
    unsafe {
        brush.SetColor(&if light() { rgb(0xffffff, 0.7) } else { rgb(0xffffff, 0.045) });
        dc.FillRoundedRectangle(&rounded(r.x, r.y, r.w, r.h, 8.0, 8.0), brush);
        brush.SetColor(&if light() { rgb(0, 0.06) } else { rgb(0xffffff, 0.07) });
        dc.DrawRoundedRectangle(&rounded(r.x + 0.5, r.y + 0.5, r.w - 1.0, r.h - 1.0, 7.5, 7.5), brush, 1.0, None);
    }
}

/// A radio choice row (monitor, search scope): a wash on hover and the Windows 11 radio button at its left. Chosen:
/// the accent disc with a contrasting dot; otherwise an outlined ring.
pub(crate) fn radio_row(dc: &ID2D1DeviceContext, brush: &ID2D1SolidColorBrush, r: Rect, hover: f32, selected: bool, acc: [f32; 3]) {
    let disc = |rad: f32| D2D1_ELLIPSE { point: d2d(Pt { x: r.x + RADIO_X, y: r.y + r.h / 2.0 }), radiusX: rad, radiusY: rad };
    unsafe {
        if hover > 0.0 {
            brush.SetColor(&wash(0.04 * hover));
            dc.FillRoundedRectangle(&rounded(r.x, r.y + 2.0, r.w, r.h - 4.0, 6.0, 6.0), brush);
        }
        if selected {
            brush.SetColor(&col(acc, 1.0));
            dc.FillEllipse(&disc(10.0), brush);
            brush.SetColor(&on_accent(acc, 1.0));
            dc.FillEllipse(&disc(4.0 + hover), brush);
        } else {
            brush.SetColor(&wash(0.05));
            dc.FillEllipse(&disc(10.0), brush);
            brush.SetColor(&fg(T2, 1.0));
            dc.DrawEllipse(&disc(9.5), brush, 1.0, None);
        }
    }
}

/// Windows 11's standard button (`accent`: the filled one, for a confirmation).
pub(crate) fn button(dc: &ID2D1DeviceContext, brush: &ID2D1SolidColorBrush, b: Rect, label: &Text, hover: f32, op: f32, accent: Option<[f32; 3]>) {
    unsafe {
        let shape = rounded(b.x, b.y, b.w, b.h, 4.0, 4.0);
        match accent {
            Some(acc) => {
                brush.SetColor(&col(acc, op * (1.0 - 0.1 * hover)));
                dc.FillRoundedRectangle(&shape, brush);
                brush.SetColor(&on_accent(acc, op));
            }
            None => {
                let fill = raised(0.06);
                brush.SetColor(&D2D1_COLOR_F { a: fill.a * op, ..fill });
                dc.FillRoundedRectangle(&shape, brush);
                brush.SetColor(&wash(0.03 * hover * op));
                dc.FillRoundedRectangle(&shape, brush);
                let e = edge(0.07);
                brush.SetColor(&D2D1_COLOR_F { a: e.a * op, ..e });
                dc.DrawRoundedRectangle(&rounded(b.x + 0.5, b.y + 0.5, b.w - 1.0, b.h - 1.0, 3.5, 3.5), brush, 1.0, None);
                brush.SetColor(&fg(T1, op));
            }
        }
        label.draw(dc, brush, b.x + (b.w - label.width) / 2.0, b.y + 5.5);
    }
}

/// Windows' keyboard focus ring: two pixels outside the control, with a thin inner contrast line.
fn focus_ring(dc: &ID2D1DeviceContext, brush: &ID2D1SolidColorBrush, r: Rect, radius: f32) {
    let (outer, inner) = if light() { (rgb(0, 0.9), rgb(0xffffff, 0.9)) } else { (rgb(0xffffff, 1.0), rgb(0, 0.7)) };
    unsafe {
        brush.SetColor(&outer);
        dc.DrawRoundedRectangle(&rounded(r.x - 3.0, r.y - 3.0, r.w + 6.0, r.h + 6.0, radius + 3.0, radius + 3.0), brush, 2.0, None);
        brush.SetColor(&inner);
        dc.DrawRoundedRectangle(&rounded(r.x - 1.5, r.y - 1.5, r.w + 3.0, r.h + 3.0, radius + 1.5, radius + 1.5), brush, 1.0, None);
    }
}

/// Slider value (`min`..=100) for a pointer x inside the track (the thumb center travels 7..143 of the 150 px).
pub(crate) fn slider_value(x_in_track: f32, min: u32) -> u32 {
    (min as f32 + (((x_in_track - 7.0) / (SLIDER_W - 14.0)).clamp(0.0, 1.0) * (100.0 - min as f32))).round() as u32
}

fn snap(v: f32) -> f32 {
    v.round()
}

impl App {
    /// Re-lays out the glass percentage label; a failed layout keeps the old one.
    fn set_glass_label(&mut self, index: usize, value: u32) {
        if let Ok(out) = self.fonts.out.layout(&self.gfx.dwrite, &format!("{value}%")) {
            self.out[index] = out;
        }
    }

    fn new(hwnd: HWND, st: State, cb: Box<dyn Fn(Change) + Send>) -> windows::core::Result<App> {
        let gfx = Gfx::new(hwnd)?;
        let dw = gfx.dwrite.clone();
        let f = |size, weight, line, tab, spacing| Font::new(&dw, size, weight, line, tab, spacing);
        let (h1, name, hint) = (f(28.0, 600.0, 36.0, false, 0.0)?, f(14.0, 400.0, 19.0, false, 0.0)?, f(12.0, 400.0, 16.0, false, 0.0)?);
        // SAFETY: both fonts come from this factory.
        let ellipsis = unsafe { [dw.CreateEllipsisTrimmingSign(&name.format)?, dw.CreateEllipsisTrimmingSign(&hint.format)?] };
        let fonts = Fonts { btn: f(13.0, 400.0, 17.0, false, 0.0)?, out: f(13.0, 400.0, 17.0, true, 0.0)?, name, hint, group: f(14.0, 600.0, 19.0, false, 0.0)?, ellipsis };
        let title = fonts.hint.layout(&dw, "pebl Settings")?;
        let mut nav = Vec::new();
        let mut titles = Vec::new();
        for (label, icon) in PAGES {
            nav.push(Nav { label: fonts.name.layout(&dw, label)?, icon: svg_path(&gfx.factory, icon)?, hov: Prop::new(0.0) });
            titles.push(h1.layout(&dw, label)?);
        }

        let (left, right) = (CX, CX + CW - 15.0);
        let text_x = left + 15.0;
        let mut app_btns: Vec<Btn> = Vec::new();
        let mut toggles: Vec<Toggle> = Vec::new();
        let mut pages: [Page; 5] = Default::default();
        let (mut track, mut out_y, mut hint_y) = ([Rect::default(); 2], [0.0; 2], 0.0);
        let (mut reset, mut quit, mut custom) = (Rect::default(), Rect::default(), Rect::default());
        let reset_label = [fonts.btn.layout(&dw, "Reset")?, fonts.btn.layout(&dw, "Reset all?")?];
        let quit_label = fonts.btn.layout(&dw, "Quit")?;
        let out_right = right;
        let version = format!("Version {}", env!("CARGO_PKG_VERSION"));

        type Opt = (&'static str, &'static str);
        let cards: &[(usize, &[(&str, &str, usize, &[Opt], f32, f32)])] = &[
            (
                P_GENERAL,
                &[
                    ("Start with Windows", "Opens the island when you sign in", G_AUTOSTART, &[], 0.0, 0.0),
                    ("Temperature unit", "Beside the clock on the closed island", G_UNITS, &[("\u{b0}C", "c"), ("\u{b0}F", "f")], 60.0, 13.0),
                ],
            ),
            (
                P_APPEARANCE,
                &[
                    ("Theme", "", G_THEME, &[("Custom", "custom"), ("Wallpaper", "wallpaper")], 0.0, 11.0),
                    ("Closed island tint", "The bar at the top of the screen", G_PILL, &[], 0.0, 0.0),
                    ("Open island tint", "Cards and panels", G_EXPANDED, &[], 0.0, 0.0),
                    ("Same tint for both", "Moving one slider moves both", G_LINK, &[], 0.0, 0.0),
                ],
            ),
            (
                P_CLIPBOARD,
                &[
                    ("Save history", "When off, new copies aren\u{2019}t kept", G_HISTORY, &[], 0.0, 0.0),
                    ("History size", "Pinned entries don\u{2019}t count", G_LIMIT, &[("25", "25"), ("50", "50"), ("100", "100"), ("200", "200")], 44.0, 13.0),
                    ("Skip private copies", "From password managers and private windows", G_PRIVATE, &[], 0.0, 0.0),
                ],
            ),
            (
                P_ABOUT,
                &[
                    ("pebl", &version, G_INFO, &[], 0.0, 0.0),
                    ("Privacy", "Clipboard history and the file index never leave this PC", G_INFO, &[], 0.0, 0.0),
                    ("Credits", "Lyrics from LRCLIB \u{b7} weather from Open-Meteo", G_INFO, &[], 0.0, 0.0),
                    ("Reset settings", "Search folders and clipboard history are kept", G_RESET, &[], 0.0, 0.0),
                    ("Quit pebl", "Closes the island until you open it again", G_QUIT, &[], 0.0, 0.0),
                ],
            ),
        ];
        for &(page, rows) in cards {
            let p = &mut pages[page];
            let top = FIRST;
            p.cards.push(Rect::new(left, top, CW, 2.0 + 58.0 * rows.len() as f32));
            for (i, &(rname, rhint, group, opts, min, pad)) in rows.iter().enumerate() {
                let row_top = top + 1.0 + 58.0 * i as f32;
                let cy = if i == 0 { row_top + 29.0 } else { row_top + 29.5 };
                if i > 0 {
                    p.dividers.push(Rect::new(left + 1.0, row_top, CW - 2.0, 1.0));
                }
                // A name alone is centred in its row.
                let alone = rhint.is_empty() && group != G_THEME;
                let ny = snap(cy - if alone { 9.5 } else { 18.0 });
                p.labels.push(Label { text: fonts.name.layout(&dw, rname)?, x: text_x, y: ny, color: T1 });
                if group == G_THEME {
                    hint_y = ny + 20.0;
                } else if !alone {
                    p.labels.push(Label { text: fonts.hint.layout(&dw, rhint)?, x: text_x, y: ny + 20.0, color: T3 });
                }
                let mut seg_right = right;
                if group == G_THEME {
                    custom = Rect::new(right - 28.0, (cy - 14.0).floor(), 28.0, 28.0);
                    seg_right = right - 28.0 - 10.0;
                }
                if group == G_QUIT {
                    let w = button_w(&quit_label);
                    quit = Rect::new(right - w, snap(cy - 14.0), w, 28.0);
                    continue;
                }
                if TOGGLES.contains(&group) {
                    toggles.push(Toggle { page, group, rect: Rect::new(right - 40.0, snap(cy - 10.0), 40.0, 20.0), mix: Prop::new(0.0), hov: Prop::new(0.0) });
                    continue;
                }
                if group == G_RESET {
                    let w = button_w(&reset_label[1]);
                    reset = Rect::new(right - w, snap(cy - 14.0), w, 28.0);
                    continue;
                }
                if group == G_INFO {
                    continue;
                }
                if let Some(index) = match group {
                    G_PILL => Some(0), G_EXPANDED => Some(1), _ => None,
                } {
                    track[index] = Rect::new(right - 38.0 - 12.0 - SLIDER_W, snap(cy - 2.0), SLIDER_W, 4.0);
                    out_y[index] = snap(cy - 8.0);
                    continue;
                }
                let texts: Vec<Text> = opts.iter().map(|(l, _)| fonts.btn.layout(&dw, l)).collect::<Result<_, _>>()?;
                let widths: Vec<f32> = texts.iter().map(|t| (t.width + 2.0 * pad).max(min)).collect();
                let total = widths.iter().sum::<f32>() + 6.0;
                let outer = Rect::new(seg_right - total, snap(cy - 16.0), total, 32.0);
                p.segs.push((outer, group));
                let mut x = outer.x + 3.0;
                for ((text, (_, value)), bw) in texts.into_iter().zip(opts).zip(widths) {
                    app_btns.push(Btn { page, group, value, rect: Rect::new(x, outer.y + 3.0, bw, 26.0), label: text, sel: Prop::new(0.0), hov: Prop::new(0.0), scale: Prop::new(1.0) });
                    x += bw;
                }
            }
        }
        // The monitor list's group title.
        pages[P_GENERAL].labels.push(Label { text: fonts.group.layout(&dw, "Show the island on")?, x: CX + 2.0, y: DISPLAY_TOP - 26.0, color: T1 });
        let display = DisplayCard::new(&gfx, &fonts, DISPLAY_TOP, &st)?;
        let hint_custom = fonts.hint.layout(&dw, "Click the circle to pick a color")?;
        let hint_wall = fonts.hint.layout(&dw, "Follows your wallpaper")?;
        let out = [
            fonts.out.layout(&dw, &format!("{}%", st.pill_glass))?,
            fonts.out.layout(&dw, &format!("{}%", st.glass))?,
        ];
        let on_off = [fonts.btn.layout(&dw, "On")?, fonts.btn.layout(&dw, "Off")?];
        let search = Section::new(&gfx, &fonts, FIRST, &st.search, None)?;
        let acc = hex_rgb(&st.shown_accent);
        let page = LAST_PAGE.load(Ordering::Relaxed).min(PAGES.len() - 1);
        let mut app = App {
            hwnd,
            gfx,
            fonts,
            cb,
            st,
            clock: Instant::now(),
            btns: app_btns,
            toggles,
            on_off,
            title,
            autostart: autostart(),
            reset,
            reset_label,
            quit,
            quit_label,
            quit_hov: Prop::new(0.0),
            custom,
            custom_hov: Prop::new(0.0),
            reset_armed: false,
            reset_hov: Prop::new(0.0),
            scroll_hov: Prop::new(0.0),
            scroll_drag: None,
            focus: None,
            focus_visible: false,
            nav,
            pages,
            titles,
            page,
            nav_y: Prop::new(nav_rect(page).y),
            enter_y: Prop::new(0.0),
            enter_op: Prop::new(1.0),
            hint_custom,
            hint_wall,
            hint_x: text_x,
            hint_y,
            out,
            out_right,
            out_y,
            track,
            last_glass: 1,
            display,
            search,
            view_h: 0.0,
            scroll: 0.0,
            surface_dirty: true,
            hover: Hit::None,
            pressed: Hit::None,
            slider_scale: [Prop::new(1.0); 4],
            acc_from: acc,
            acc_to: acc,
            acc_mix: Prop::new(1.0),
            dirty: true,
            was_anim: false,
            tracking: false,
        };
        for t in &mut app.toggles {
            t.mix.snap(0.0);
        }
        let now = app.now();
        app.retarget(now, true);
        Ok(app)
    }

    fn now(&self) -> f64 {
        self.clock.elapsed().as_secs_f64() * 1000.0
    }

    fn scroll_limit(&self) -> f32 {
        let card = |r: &Rect| r.y + r.h;
        let bottom = match self.page {
            P_GENERAL => card(&self.display.card),
            P_SEARCH => self.search.bottom,
            p => self.pages[p].cards.last().map_or(0.0, card),
        };
        let extra = bottom + 24.0 - self.view_h;
        if extra < 1.0 { 0.0 } else { extra }
    }

    /// Switches to a menu page, which appears in place from just below.
    fn show(&mut self, page: usize, now: f64) {
        if page == self.page || page >= PAGES.len() {
            return;
        }
        self.page = page;
        LAST_PAGE.store(page, Ordering::Relaxed);
        self.scroll = 0.0;
        // A tool window: quick ease-outs, no bounce (the island keeps the spring).
        self.nav_y.set(nav_rect(page).y, t(250.0, Ease::EaseOut), now);
        self.enter_y.snap(8.0);
        self.enter_y.set(0.0, t(250.0, Ease::EaseOut), now);
        self.enter_op.snap(0.0);
        self.enter_op.set(1.0, t(150.0, Ease::Ease), now);
        self.retarget(now, false);
    }

    /// The scrollbar thumb's top and height (window coordinates), when the page scrolls.
    fn thumb(&self) -> Option<(f32, f32)> {
        let limit = self.scroll_limit();
        (limit > 0.0).then(|| {
            let track = self.view_h - TOP - 8.0;
            let h = (track * track / (track + limit)).max(24.0);
            (TOP + (track - h) * self.scroll / limit, h)
        })
    }

    /// Scrolls so the thumb follows a drag (or centres on a click in the track).
    fn drag_scroll(&mut self, y: f32) {
        let (Some((_, h)), Some((from, start))) = (self.thumb(), self.scroll_drag) else { return };
        let track = self.view_h - TOP - 8.0;
        let to = (start + (y - from) * self.scroll_limit() / (track - h).max(1.0)).clamp(0.0, self.scroll_limit());
        if to != self.scroll {
            self.scroll = to;
            self.dirty = true;
        }
    }

    fn scroll_by(&mut self, delta: f32) {
        if self.pressed == Hit::None {
            let scroll = (self.scroll + delta).clamp(0.0, self.scroll_limit());
            if scroll != self.scroll {
                self.scroll = scroll;
                self.hover = Hit::None;
                self.retarget(self.now(), false);
            }
        }
    }

    fn selected(&self, group: usize, value: &str) -> bool {
        match group {
            G_THEME => self.st.theme == value,
            G_UNITS => self.st.units == value,
            _ => value.parse::<usize>() == Ok(self.st.clip_limit),
        }
    }

    fn toggle_on(&self, group: usize) -> bool {
        match group {
            G_AUTOSTART => self.autostart,
            G_LINK => self.st.glass_linked,
            G_HISTORY => !self.st.clip_paused,
            _ => self.st.clip_skip_private,
        }
    }

    /// Recomputes every transition target from the state, hover and press (idempotent). `jump` skips the transitions.
    fn retarget(&mut self, now: f64, jump: bool) {
        let fade = t(200.0, Ease::Ease);
        let spring = t(167.0, Ease::EaseOut);
        for i in 0..self.btns.len() {
            let sel = if self.selected(self.btns[i].group, self.btns[i].value) { 1.0 } else { 0.0 };
            let hov = if self.hover == Hit::Btn(i) { 1.0 } else { 0.0 };
            let scale = if self.pressed == Hit::Btn(i) { 0.97 } else { 1.0 };
            let b = &mut self.btns[i];
            if jump {
                b.sel.snap(sel);
            } else {
                b.sel.set(sel, fade, now);
            }
            b.hov.set(hov, super::anim::CONTROL_HOVER, now);
            b.scale.set(scale, spring, now);
        }
        for i in 0..4 {
            let sl = if self.pressed == Hit::Slider(i) { 0.92 } else if self.hover == Hit::Slider(i) { 1.15 } else { 1.0 };
            self.slider_scale[i].set(sl, spring, now);
        }
        for i in 0..self.toggles.len() {
            let on = if self.toggle_on(self.toggles[i].group) { 1.0 } else { 0.0 };
            let hov = if self.hover == Hit::Toggle(i) { 1.0 } else { 0.0 };
            let t = &mut self.toggles[i];
            if jump { t.mix.snap(on) } else { t.mix.set(on, fade, now) }
            t.hov.set(hov, super::anim::CONTROL_HOVER, now);
        }
        // A reset waiting for its second press gives up once the pointer and the focus have left it.
        if self.hover != Hit::Reset && !(self.focus_visible && self.focus == Some(Focus::Reset)) {
            self.reset_armed = false;
        }
        self.reset_hov.set(if self.hover == Hit::Reset { 1.0 } else { 0.0 }, super::anim::CONTROL_HOVER, now);
        let bar = self.hover == Hit::Scroll || self.pressed == Hit::Scroll;
        self.scroll_hov.set(if bar { 1.0 } else { 0.0 }, super::anim::CONTROL_HOVER, now);
        self.quit_hov.set(if self.hover == Hit::Quit { 1.0 } else { 0.0 }, super::anim::CONTROL_HOVER, now);
        self.custom_hov.set(if self.hover == Hit::Custom { 1.0 } else { 0.0 }, super::anim::CONTROL_HOVER, now);
        for (i, n) in self.nav.iter_mut().enumerate() {
            n.hov.set(if self.hover == Hit::Nav(i) { 1.0 } else { 0.0 }, fade, now);
        }
        let button = |h: Hit| if let Hit::Search(b) = h { Some(b) } else { None };
        self.search.retarget(button(self.hover), button(self.pressed), now);
        self.dirty = true;
    }

    fn accent(&self, now: f64) -> [f32; 3] {
        let k = self.acc_mix.get(now);
        [0, 1, 2].map(|i| lerp(self.acc_from[i], self.acc_to[i], k))
    }

    fn set_accent(&mut self, hex: &str, now: f64) {
        let to = hex_rgb(hex);
        if to == self.acc_to {
            return;
        }
        self.acc_from = self.accent(now);
        self.acc_to = to;
        self.acc_mix.snap(0.0);
        self.acc_mix.set(1.0, t(420.0, Ease::Ease), now);
        self.dirty = true;
    }

    /// Lays the search section out again.
    fn relayout_search(&mut self, state: &search::State) {
        if let Ok(section) = Section::new(&self.gfx, &self.fonts, FIRST, state, Some(&self.search)) {
            self.search = section;
            self.dirty = true;
        }
    }

    fn apply(&mut self, mut st: State) {
        let now = self.now();
        let monitors_changed = st.monitors != self.st.monitors;
        if monitors_changed || st.monitor != self.st.monitor {
            match DisplayCard::new(&self.gfx, &self.fonts, self.display.card.y, &st) {
                Ok(display) => {
                    self.display = display;
                    if monitors_changed {
                        if matches!(self.hover, Hit::Monitor(_)) {
                            self.hover = Hit::None;
                        }
                        if matches!(self.pressed, Hit::Monitor(_)) {
                            self.pressed = Hit::None;
                        }
                    }
                }
                Err(_) => {
                    st.monitors = std::mem::take(&mut self.st.monitors);
                    st.monitor = self.st.monitor.take();
                }
            }
        }
        if matches!(self.pressed, Hit::Slider(_)) {
            st.glass = self.st.glass; st.pill_glass = self.st.pill_glass; st.glass_linked = self.st.glass_linked;        }
        if st.glass != self.st.glass { self.set_glass_label(1, st.glass); }
        if st.pill_glass != self.st.pill_glass { self.set_glass_label(0, st.pill_glass); }
        self.set_accent(&st.shown_accent, now);
        if st.search != self.st.search {
            self.relayout_search(&st.search);
        }
        self.st = st;
        self.scroll = self.scroll.min(self.scroll_limit());
        self.retarget(now, false);
    }

    fn animating(&self, now: f64) -> bool {
        self.btns.iter().any(|b| b.sel.moving(now) || b.hov.moving(now) || b.scale.moving(now))
            || self.slider_scale.iter().any(|p| p.moving(now))
            || self.toggles.iter().any(|t| t.mix.moving(now) || t.hov.moving(now))
            || self.reset_hov.moving(now)
            || self.scroll_hov.moving(now)
            || self.quit_hov.moving(now)
            || self.custom_hov.moving(now)
            || self.acc_mix.moving(now)
            || self.search.animating(now)
            || self.nav.iter().any(|n| n.hov.moving(now))
            || self.nav_y.moving(now)
            || self.enter_y.moving(now)
            || self.enter_op.moving(now)
    }

    /// Paints if needed; true while something is still moving.
    fn frame(&mut self) -> bool {
        if self.surface_dirty {
            let mut r = RECT::default();
            // SAFETY: r is a writable output and hwnd is the live settings window.
            if unsafe { GetClientRect(self.hwnd, &mut r) }.is_err() || r.right <= 0 || r.bottom <= 0 {
                return false;
            }
            let scale = ui_scale(unsafe { GetDpiForWindow(self.hwnd) });
            if self.gfx.resize((r.right as u32, r.bottom as u32), scale).is_err() {
                return false;
            }
            self.view_h = r.bottom as f32 / scale;
            self.scroll = self.scroll.min(self.scroll_limit());
            self.surface_dirty = false;
            self.dirty = true;
        }
        let now = self.now();
        let anim = self.animating(now);
        if self.dirty || anim || self.was_anim {
            if self.paint(now).is_err_and(|e| super::gfx::is_lost(&e)) {
                return self.gfx.recover(self.hwnd).is_ok(); // painted again next frame
            }
            self.dirty = false;
        }
        self.was_anim = anim;
        anim
    }

    // ------------------------------------------------------------ input

    fn hit(&self, x: f32, y: f32) -> Hit {
        if !(0.0..self.view_h).contains(&y) {
            return Hit::None;
        }
        if x < SIDE {
            return (0..PAGES.len()).find(|&i| nav_rect(i).contains(x, y)).map_or(Hit::None, Hit::Nav);
        }
        if y < TOP {
            return Hit::None;
        }
        if x >= W - 14.0 && self.scroll_limit() > 0.0 {
            return Hit::Scroll;
        }
        let y = y + self.scroll;
        // The On/Off word to its left counts as the toggle, as in Windows.
        if let Some(i) = self.toggles.iter().position(|t| t.page == self.page && Rect::new(t.rect.x - 44.0, t.rect.y - 4.0, t.rect.w + 48.0, t.rect.h + 8.0).contains(x, y)) {
            return Hit::Toggle(i);
        }
        match self.page {
            P_SEARCH => return self.search.hit(x, y).map_or(Hit::None, Hit::Search),
            P_GENERAL => {
                if let Some(i) = self.display.rows.iter().position(|row| row.rect.contains(x, y)) {
                    return Hit::Monitor(i);
                }
            }
            P_ABOUT if self.reset.contains(x, y) => return Hit::Reset,
            P_ABOUT if self.quit.contains(x, y) => return Hit::Quit,
            P_APPEARANCE => {
                let c = self.custom;
                if (x - (c.x + 14.0)).powi(2) + (y - (c.y + 14.0)).powi(2) <= 196.0 {
                    return Hit::Custom;
                }
                for (i, k) in self.track.iter().enumerate() {
                    if x >= k.x && x <= k.x + k.w && (y - (k.y + 2.0)).abs() <= 10.0 { return Hit::Slider(i); }
                }
            }
            _ => {}
        }
        self.btns.iter().position(|b| b.page == self.page && b.rect.contains(x, y)).map_or(Hit::None, Hit::Btn)
    }

    fn publish_glass(&mut self) {
        self.set_glass_label(0, self.st.pill_glass); self.set_glass_label(1, self.st.glass);
        self.dirty = true;
        (self.cb)(Change::Glass { pill: self.st.pill_glass, expanded: self.st.glass, linked: self.st.glass_linked });
    }

    fn drag_slider(&mut self, index: usize, x: f32) {
        self.set_glass(index, slider_value(x - self.track[index].x, 20));
    }

    fn set_glass(&mut self, index: usize, value: u32) {
        self.last_glass = index;
        let value = value.clamp(20, 100);
        let old = (self.st.pill_glass, self.st.glass);
        if index == 0 { self.st.pill_glass = value; } else { self.st.glass = value; }
        if self.st.glass_linked { self.st.pill_glass = value; self.st.glass = value; }
        if old != (self.st.pill_glass, self.st.glass) { self.publish_glass(); }
    }

    fn moved(&mut self, x: f32, y: f32) {
        let now = self.now();
        if let Hit::Slider(i) = self.pressed {
            self.drag_slider(i, x);
            return;
        }
        if self.pressed == Hit::Scroll {
            self.drag_scroll(y);
            return;
        }
        let h = self.hit(x, y);
        if h != self.hover {
            self.hover = h;
            self.retarget(now, false);
        }
    }

    fn down(&mut self, x: f32, y: f32) {
        let now = self.now();
        let h = self.hit(x, y);
        self.hover = h;
        self.focus_visible = false;
        self.pressed = h;
        if let Hit::Slider(i) = h {
            self.drag_slider(i, x);
        }
        if h == Hit::Scroll
            && let Some((top, th)) = self.thumb()
        {
            // On the thumb it is picked up where it was; elsewhere in the track it jumps there first.
            if !(top..top + th).contains(&y) {
                self.scroll_drag = Some((top + th / 2.0, self.scroll));
                self.drag_scroll(y);
            }
            self.scroll_drag = Some((y, self.scroll));
        }
        self.retarget(now, false);
    }

    /// Mouse released: activates what was pressed. Returns the dialog to open, if any.
    fn up(&mut self, x: f32, y: f32) -> Option<Dialog> {
        let now = self.now();
        let (pressed, h) = (self.pressed, self.hit(x, y));
        self.pressed = Hit::None;
        self.scroll_drag = None;
        self.hover = h;
        let dialog = if pressed == h { self.activate(h, now) } else { None };
        self.retarget(now, false);
        dialog
    }

    /// What a click (or Space/Enter on the focused control) does. Returns the dialog to open, if any.
    fn activate(&mut self, h: Hit, now: f64) -> Option<Dialog> {
        let mut dialog = None;
        {
            match h {
                Hit::Toggle(i) => match self.toggles[i].group {
                    G_LINK => {
                        self.st.glass_linked = !self.st.glass_linked;
                        if self.st.glass_linked {
                            let value = if self.last_glass == 0 { self.st.pill_glass } else { self.st.glass };
                            self.st.pill_glass = value; self.st.glass = value;
                        }
                        self.publish_glass();
                    }
                    G_AUTOSTART => {
                        set_autostart(!self.autostart);
                        self.autostart = autostart();
                    }
                    G_HISTORY => {
                        self.st.clip_paused = !self.st.clip_paused;
                        (self.cb)(Change::ClipPaused(self.st.clip_paused));
                    }
                    _ => {
                        self.st.clip_skip_private = !self.st.clip_skip_private;
                        (self.cb)(Change::ClipSkipPrivate(self.st.clip_skip_private));
                    }
                },
                Hit::Reset if !self.reset_armed => self.reset_armed = true,
                Hit::Reset => {
                    self.reset_armed = false;
                    self.reset_defaults();
                }
                Hit::Nav(i) => self.show(i, now),
                Hit::Btn(i) => {
                    let (group, value) = (self.btns[i].group, self.btns[i].value);
                    let change = match group {
                        G_THEME => {
                            self.st.theme = value.into();
                            if value == "custom" {
                                self.st.shown_accent = self.st.custom_accent.clone();
                                let a = self.st.custom_accent.clone();
                                self.set_accent(&a, now);
                            }
                            Change::Theme(value.into())
                        }
                        G_UNITS => {
                            self.st.units = value.into();
                            Change::Units(value.into())
                        }
                        _ => {
                            self.st.clip_limit = value.parse().unwrap_or(50);
                            Change::ClipLimit(self.st.clip_limit)
                        }
                    };
                    (self.cb)(change);
                }
                Hit::Monitor(i) => {
                    let monitor = i.checked_sub(1).map(|i| self.st.monitors[i].id.clone());
                    if self.st.monitor != monitor {
                        self.st.monitor = monitor.clone();
                        self.display.selected = i;
                        (self.cb)(Change::Monitor(monitor));
                    }
                }
                Hit::Custom => dialog = Some(Dialog::Color(self.st.custom_accent.clone())),
                Hit::Quit => {
                    (self.cb)(Change::Quit);
                    // SAFETY: posted to this thread's own live window.
                    unsafe { let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)); }
                }
                Hit::Search(Button::Add(list)) => dialog = Some(Dialog::Folder(list)),
                Hit::Search(Button::Remove(list, i)) => self.edit_folders(list, |folders| {
                    if i < folders.len() {
                        folders.remove(i);
                    }
                }),
                Hit::Search(Button::Rebuild) => (self.cb)(Change::SearchRebuild),
                Hit::Search(Button::Scope(drive)) => (self.cb)(Change::SearchScope(drive)),
                _ => {}
            }
        }
        self.retarget(now, false);
        dialog
    }

    /// Everything but the search folders, the clipboard's contents and the startup entry, back to how it shipped.
    fn reset_defaults(&mut self) {
        let d = super::prefs::Prefs::default();
        let mut st = self.st.clone();
        (st.theme, st.custom_accent, st.shown_accent) = (d.theme.clone(), d.accent.clone(), d.accent.clone());
        (st.glass, st.pill_glass, st.glass_linked, st.units, st.monitor) = (d.glass, d.pill_glass, d.glass_linked, d.units.clone(), d.monitor.clone());
        // The clipboard store's own defaults (clipboard.rs).
        (st.clip_paused, st.clip_limit, st.clip_skip_private) = (false, 50, false);
        for change in [
            Change::Theme(st.theme.clone()),
            Change::Accent(st.custom_accent.clone()),
            Change::Glass { pill: st.pill_glass, expanded: st.glass, linked: st.glass_linked },
            Change::Units(st.units.clone()),
            Change::ClipPaused(false),
            Change::ClipLimit(50),
            Change::ClipSkipPrivate(false),
            Change::Monitor(None),
        ] {
            (self.cb)(change);
        }
        self.apply(st);
    }

    // ------------------------------------------------------------ keyboard

    /// Tab stops on this page in order (window coordinates) with their corner radii: the menu's current item, then
    /// the page's controls top to bottom.
    fn focusables(&self) -> Vec<(Focus, Rect, f32)> {
        let mut out = vec![(Focus::Nav(self.page), nav_rect(self.page), 6.0)];
        let mut page: Vec<(Focus, Rect, f32)> = Vec::new();
        for &(r, group) in &self.pages[self.page].segs {
            page.push((Focus::Seg(group), r, 7.0));
        }
        for (i, t) in self.toggles.iter().enumerate().filter(|(_, t)| t.page == self.page) {
            page.push((Focus::Toggle(i), t.rect, 10.0));
        }
        match self.page {
            P_APPEARANCE => {
                page.push((Focus::Custom, self.custom, 14.0));
                for (i, k) in self.track.iter().enumerate() {
                    page.push((Focus::Slider(i), Rect::new(k.x - 4.0, k.y - 9.0, k.w + 8.0, 22.0), 4.0));
                }
            }
            P_GENERAL => {
                for (i, row) in self.display.rows.iter().enumerate() {
                    page.push((Focus::Monitor(i), Rect::new(row.rect.x, row.rect.y + 2.0, row.rect.w, row.rect.h - 4.0), 6.0));
                }
            }
            P_SEARCH => page.extend(self.search.focusables().into_iter().map(|(b, r)| (Focus::Search(b), r, 4.0))),
            P_ABOUT => page.extend([(Focus::Reset, self.reset, 4.0), (Focus::Quit, self.quit, 4.0)]),
            _ => {}
        }
        page.sort_by(|a, b| (a.1.y.round(), a.1.x).partial_cmp(&(b.1.y.round(), b.1.x)).unwrap_or(std::cmp::Ordering::Equal));
        out.extend(page.into_iter().map(|(f, r, rad)| (f, Rect::new(r.x, r.y - self.scroll, r.w, r.h), rad)));
        out
    }

    /// Scrolls a focused control (window coordinates) into view.
    fn reveal(&mut self, r: Rect) {
        if r.x < SIDE {
            return;
        }
        if r.y < TOP + 8.0 {
            self.scroll_by(r.y - TOP - 8.0);
        } else if r.y + r.h > self.view_h - 8.0 {
            self.scroll_by(r.y + r.h - self.view_h + 8.0);
        }
    }

    /// A key press. Returns the dialog to open, if any.
    fn key(&mut self, vk: u16, shift: bool) -> Option<Dialog> {
        let now = self.now();
        let items = self.focusables();
        let at = self.focus.and_then(|f| items.iter().position(|(g, _, _)| *g == f));
        let mut dialog = None;
        match vk {
            k if k == VK_TAB.0 => {
                let n = items.len();
                let next = match (at, self.focus_visible) {
                    (Some(p), true) => if shift { (p + n - 1) % n } else { (p + 1) % n },
                    (Some(p), false) => p,
                    (None, _) => if shift { n - 1 } else { 0 },
                };
                self.focus = Some(items[next].0);
                self.focus_visible = true;
                self.reveal(items[next].1);
            }
            k if k == VK_UP.0 || k == VK_DOWN.0 => {
                let up = k == VK_UP.0;
                match self.focus.filter(|_| self.focus_visible) {
                    Some(Focus::Monitor(i)) => {
                        let j = if up { i.saturating_sub(1) } else { (i + 1).min(self.display.rows.len() - 1) };
                        self.focus = Some(Focus::Monitor(j));
                        self.activate(Hit::Monitor(j), now);
                    }
                    None | Some(Focus::Nav(_)) => {
                        let page = if up { self.page.saturating_sub(1) } else { (self.page + 1).min(PAGES.len() - 1) };
                        if self.pressed == Hit::None {
                            self.hover = Hit::None;
                            self.show(page, now);
                            if self.focus_visible {
                                self.focus = Some(Focus::Nav(page));
                            }
                        }
                    }
                    _ => return None,
                }
            }
            k if [VK_LEFT.0, VK_RIGHT.0, VK_HOME.0, VK_END.0].contains(&k) && self.focus_visible => match self.focus {
                Some(Focus::Slider(i)) => {
                    let value = if i == 0 { self.st.pill_glass } else { self.st.glass } as i32;
                    let step = if shift { 10 } else { 1 };
                    let to = match k {
                        k if k == VK_LEFT.0 => value - step,
                        k if k == VK_RIGHT.0 => value + step,
                        k if k == VK_HOME.0 => 20,
                        _ => 100,
                    };
                    self.set_glass(i, to.clamp(20, 100) as u32);
                }
                Some(Focus::Seg(group)) => {
                    let options: Vec<usize> = (0..self.btns.len()).filter(|&i| self.btns[i].page == self.page && self.btns[i].group == group).collect();
                    let current = options.iter().position(|&i| self.selected(group, self.btns[i].value)).unwrap_or(0);
                    let next = match k {
                        k if k == VK_LEFT.0 => current.saturating_sub(1),
                        k if k == VK_RIGHT.0 => (current + 1).min(options.len() - 1),
                        k if k == VK_HOME.0 => 0,
                        _ => options.len() - 1,
                    };
                    if next != current {
                        self.activate(Hit::Btn(options[next]), now);
                    }
                }
                _ => return None,
            },
            k if (k == VK_SPACE.0 || k == VK_RETURN.0) && self.focus_visible => {
                let hit = match self.focus {
                    Some(Focus::Nav(i)) => Hit::Nav(i),
                    Some(Focus::Toggle(i)) => Hit::Toggle(i),
                    Some(Focus::Custom) => Hit::Custom,
                    Some(Focus::Quit) => Hit::Quit,
                    Some(Focus::Monitor(i)) => Hit::Monitor(i),
                    Some(Focus::Search(b)) => Hit::Search(b),
                    Some(Focus::Reset) => Hit::Reset,
                    _ => return None,
                };
                dialog = self.activate(hit, now);
            }
            _ => return None,
        }
        self.retarget(now, false);
        dialog
    }

    /// Changes one of the folder lists, shows it and tells the app.
    fn edit_folders(&mut self, list: List, edit: impl FnOnce(&mut Vec<String>)) {
        let mut state = self.st.search.clone();
        let folders = match list {
            List::Folders => &mut state.folders,
            List::Excluded => &mut state.excluded,
        };
        let before = folders.clone();
        edit(folders);
        if *folders == before {
            return;
        }
        let change = match list {
            List::Folders => Change::SearchFolders(folders.clone()),
            List::Excluded => Change::SearchExcluded(folders.clone()),
        };
        // The button under the pointer is gone or has moved.
        self.hover = Hit::None;
        self.relayout_search(&state);
        self.st.search = state;
        (self.cb)(change);
    }

    fn folder_picked(&mut self, list: List, path: String) {
        self.edit_folders(list, |folders| {
            if !folders.iter().any(|f| f.eq_ignore_ascii_case(&path)) {
                folders.push(path);
            }
        });
        let now = self.now();
        self.retarget(now, false);
    }

    /// A color from the picker: it becomes the accent, and Theme becomes Custom.
    fn accent_picked(&mut self, hex: String) {
        let now = self.now();
        if self.st.theme != "custom" {
            self.st.theme = "custom".into();
            (self.cb)(Change::Theme("custom".into()));
        }
        self.st.custom_accent = hex.clone();
        self.st.shown_accent = hex.clone();
        self.set_accent(&hex, now);
        (self.cb)(Change::Accent(hex));
    }

    fn leave(&mut self) {
        self.tracking = false;
        if self.pressed == Hit::None && self.hover != Hit::None {
            self.hover = Hit::None;
            let now = self.now();
            self.retarget(now, false);
        }
    }

    // ------------------------------------------------------------ painting

    fn paint(&self, now: f64) -> windows::core::Result<()> {
        // Light mode uses a deeper shade of the accent on controls, as Windows does, so pale accents still read.
        let acc = self.accent(now).map(|c| if light() { c * 0.72 } else { c });
        let wall = self.st.theme == "wallpaper";
        self.gfx.draw(Rect::new(0.0, 0.0, W, self.view_h), |dc| unsafe {
            let base = Gfx::base(dc);
            let Some(brush) = self.gfx.solid(dc) else { return };
            let set = |c: D2D1_COLOR_F| brush.SetColor(&c);
            let with = |m: Matrix3x2| dc.SetTransform(&d2d(mul(m, base)));
            let ellipse = |x: f32, y: f32, r: f32| D2D1_ELLIPSE { point: d2d(Pt { x, y }), radiusX: r, radiusY: r };

            // Mica shows through the cleared surface; without it, Windows' own solid window colours.
            if !MICA.load(Ordering::Relaxed) {
                let v = if LIGHT.load(Ordering::Relaxed) { 0.953 } else { 0.125 };
                set(D2D1_COLOR_F { r: v, g: v, b: v, a: 1.0 });
                dc.FillRectangle(&windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F { left: 0.0, top: 0.0, right: W, bottom: self.view_h }, &brush);
            }
            // The window's name in the caption strip, as Windows 11 apps carry it.
            set(fg(T2, 1.0));
            self.title.draw(dc, &brush, 16.0, 12.0);
            // menu
            for (i, n) in self.nav.iter().enumerate() {
                let r = nav_rect(i);
                set(wash(0.04 * n.hov.get(now)));
                dc.FillRoundedRectangle(&rounded(r.x, r.y, r.w, r.h, 6.0, 6.0), &brush);
            }
            // The selection slides, with its accent mark.
            let ny = self.nav_y.get(now);
            set(wash(0.06));
            dc.FillRoundedRectangle(&rounded(12.0, ny, SIDE - 24.0, 34.0, 6.0, 6.0), &brush);
            set(col(acc, 1.0));
            dc.FillRoundedRectangle(&rounded(12.0, ny + 10.0, 3.0, 14.0, 1.5, 1.5), &brush);
            for (i, n) in self.nav.iter().enumerate() {
                let r = nav_rect(i);
                set(if i == self.page { fg(T1, 1.0) } else { blend(fg(T2, 1.0), fg(T1, 1.0), n.hov.get(now)) });
                with(mul(scale_at(16.0 / 24.0, 16.0 / 24.0, 0.0, 0.0), translate(r.x + 14.0, r.y + 9.0)));
                dc.DrawGeometry(&n.icon, &brush, super::gfx::icon_stroke(16.0) * 24.0 / 16.0, &self.gfx.round);
                dc.SetTransform(&d2d(base));
                n.label.draw(dc, &brush, r.x + 42.0, r.y + 7.5);
            }

            // the page: its title stays, the rest scrolls under it; both enter together
            let dy = self.enter_y.get(now);
            let k = 1.0 - 0.002 * dy;
            let enter = mul(scale_at(k, k, CX + CW / 2.0, H / 2.0), translate(0.0, dy));
            let opacity = self.enter_op.get(now);
            let screen = base;
            if opacity < 1.0 {
                let layer = D2D1_LAYER_PARAMETERS1 {
                    contentBounds: D2D_RECT_F { left: 0.0, top: 0.0, right: W, bottom: self.view_h },
                    maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                    maskTransform: d2d(translate(0.0, 0.0)),
                    opacity,
                    ..Default::default()
                };
                dc.PushLayer(&layer, None);
            }
            dc.SetTransform(&d2d(mul(enter, screen)));
            set(fg(T1, 1.0));
            self.titles[self.page].draw(dc, &brush, CX, 26.0);
            dc.SetTransform(&d2d(screen));
            dc.PushAxisAlignedClip(&D2D_RECT_F { left: SIDE + 1.0, top: TOP, right: W, bottom: self.view_h }, D2D1_ANTIALIAS_MODE_ALIASED);
            let base = mul(mul(translate(0.0, -self.scroll), enter), screen);
            let with = |m: Matrix3x2| dc.SetTransform(&d2d(mul(m, base)));
            dc.SetTransform(&d2d(base));

            let page = &self.pages[self.page];
            for r in page.cards.iter().chain((self.page == P_GENERAL).then_some(&self.display.card)) {
                card(dc, &brush, *r);
            }
            set(well(0.22));
            for d in &page.dividers {
                dc.FillRectangle(&D2D_RECT_F { left: d.x, top: d.y, right: d.x + d.w, bottom: d.y + d.h }, &brush);
            }

            // texts
            for l in &page.labels {
                set(fg(l.color, 1.0));
                l.text.draw(dc, &brush, l.x, l.y);
            }

            let rows: &[MonitorRow] = if self.page == P_GENERAL { &self.display.rows } else { &[] };
            for (i, row) in rows.iter().enumerate() {
                let r = row.rect;
                if r.y + r.h <= self.scroll || r.y >= self.scroll + self.view_h {
                    continue;
                }
                let hover = if self.hover == Hit::Monitor(i) { 1.0 } else { 0.0 };
                radio_row(dc, &brush, r, hover, self.display.selected == i, acc);
                set(fg(T1, 1.0));
                row.name.draw(dc, &brush, r.x + 9.0 + RADIO_INSET, r.y + 4.5);
                set(fg(T3, 1.0));
                row.hint.draw(dc, &brush, r.x + 9.0 + RADIO_INSET, r.y + 23.5);
            }

            // segmented controls
            for (s, _) in &page.segs {
                set(well(0.22));
                dc.FillRoundedRectangle(&rounded(s.x, s.y, s.w, s.h, 7.0, 7.0), &brush);
                set(edge(0.06));
                dc.DrawRoundedRectangle(&rounded(s.x + 0.5, s.y + 0.5, s.w - 1.0, s.h - 1.0, 6.5, 6.5), &brush, 1.0, None);
                // One thumb per control, slid between options as their selections cross-fade.
                let (mut x, mut w, mut total) = (0.0, 0.0, 0.0);
                for b in self.btns.iter().filter(|b| b.page == self.page && b.rect.y == s.y + 3.0 && b.rect.x >= s.x && b.rect.x < s.x + s.w) {
                    let k = b.sel.get(now);
                    x += k * b.rect.x;
                    w += k * b.rect.w;
                    total += k;
                }
                if total > 0.01 {
                    let (x, w) = (x / total, w / total);
                    let (fill, line) = (raised(0.10), edge(0.07));
                    set(D2D1_COLOR_F { a: fill.a * total.min(1.0), ..fill });
                    dc.FillRoundedRectangle(&rounded(x, s.y + 3.0, w, 26.0, 4.0, 4.0), &brush);
                    set(D2D1_COLOR_F { a: line.a * total.min(1.0), ..line });
                    dc.DrawRoundedRectangle(&rounded(x + 0.5, s.y + 3.5, w - 1.0, 25.0, 3.5, 3.5), &brush, 1.0, None);
                }
            }
            for b in self.btns.iter().filter(|b| b.page == self.page) {
                let (r, sel, hov) = (b.rect, b.sel.get(now), b.hov.get(now));
                with(scale_at(b.scale.get(now), b.scale.get(now), r.x + r.w / 2.0, r.y + r.h / 2.0));
                set(blend(fg(T3, 1.0), fg(T1, 1.0), sel.max(hov)));
                b.label.draw(dc, &brush, r.x + (r.w - b.label.width) / 2.0, r.y + 4.5);
                with(Matrix3x2 { M11: 1.0, M22: 1.0, ..Default::default() });
            }

            // Windows 11 toggles: an outlined track and a small knob off; the accent with a contrasting knob on. The
            // On/Off word sits to the left, as in Windows Settings.
            for tg in self.toggles.iter().filter(|t| t.page == self.page) {
                let (r, mix, hov) = (tg.rect, tg.mix.get(now), tg.hov.get(now));
                let word = &self.on_off[if self.toggle_on(tg.group) { 0 } else { 1 }];
                set(fg(T1, 1.0));
                word.draw(dc, &brush, r.x - 12.0 - word.width, r.y + 1.5);
                let pill = rounded(r.x, r.y, r.w, r.h, 10.0, 10.0);
                set(wash((0.03 + 0.04 * hov) * (1.0 - mix)));
                dc.FillRoundedRectangle(&pill, &brush);
                let line = fg(T2, 1.0 - mix);
                set(line);
                dc.DrawRoundedRectangle(&rounded(r.x + 0.5, r.y + 0.5, r.w - 1.0, r.h - 1.0, 9.5, 9.5), &brush, 1.0, None);
                set(col(acc, mix));
                dc.FillRoundedRectangle(&pill, &brush);
                set(blend(fg(T2, 1.0), on_accent(acc, 1.0), mix));
                // The knob grows a little under the pointer.
                dc.FillEllipse(&ellipse(r.x + 10.0 + 20.0 * mix, r.y + 10.0, 5.0 + mix + 0.7 * hov), &brush);
            }

            if self.page == P_SEARCH {
                self.search.paint(dc, &brush, base, acc, now);
            }
            if self.page == P_ABOUT {
                let label = &self.reset_label[usize::from(self.reset_armed)];
                button(dc, &brush, self.reset, label, self.reset_hov.get(now), 1.0, self.reset_armed.then_some(acc));
                button(dc, &brush, self.quit, &self.quit_label, self.quit_hov.get(now), 1.0, None);
            }
            if self.page == P_APPEARANCE {
                set(fg(T3, 1.0));
                (if wall { &self.hint_wall } else { &self.hint_custom }).draw(dc, &brush, self.hint_x, self.hint_y);
                set(fg(T2, 1.0));
                for i in 0..2 { self.out[i].draw(dc, &brush, self.out_right - self.out[i].width, self.out_y[i]); }

                // The accent circle: a ring comes up around it under the pointer (it opens the color picker).
                let (c, ring) = (self.custom, self.custom_hov.get(now));
                let (cx, cy) = (c.x + 14.0, c.y + 14.0);
                if ring > 0.0 {
                    set(fg(T2, 0.8 * ring));
                    dc.DrawEllipse(&ellipse(cx, cy, 17.5), &brush, 1.5, None);
                }
                set(col(acc, 1.0));
                dc.FillEllipse(&ellipse(cx, cy, 14.0), &brush);
                set(edge(0.16));
                dc.DrawEllipse(&ellipse(cx, cy, 13.5), &brush, 1.0, None);

                for i in 0..2 {
                    let fill = ((if i == 0 { self.st.pill_glass } else { self.st.glass }) as f32 - 20.0) / 80.0;
                    let (tr, fill) = (self.track[i], fill.clamp(0.0, 1.0));
                    let split = tr.x + tr.w * fill;
                    let rr = rounded(tr.x, tr.y, tr.w, tr.h, 2.0, 2.0);
                    dc.PushAxisAlignedClip(&D2D_RECT_F { left: tr.x, top: tr.y - 1.0, right: split, bottom: tr.y + tr.h + 1.0 }, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                    set(col(acc, 1.0));
                    dc.FillRoundedRectangle(&rr, &brush);
                    dc.PopAxisAlignedClip();
                    dc.PushAxisAlignedClip(&D2D_RECT_F { left: split, top: tr.y - 1.0, right: tr.x + tr.w + 1.0, bottom: tr.y + tr.h + 1.0 }, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                    set(if light() { rgb(0, 0.45) } else { rgb(0xffffff, 0.2) });
                    dc.FillRoundedRectangle(&rr, &brush);
                    dc.PopAxisAlignedClip();
                    // Windows 11 thumb: a raised disc with the accent dot, which grows on hover and shrinks when held.
                    let (tx, ty, k) = (tr.x + 7.0 + fill * (tr.w - 14.0), tr.y + 2.0, self.slider_scale[i].get(now));
                    set(if light() { rgb(0xffffff, 1.0) } else { rgb(0x454545, 1.0) });
                    dc.FillEllipse(&ellipse(tx, ty, 9.0), &brush);
                    set(if light() { rgb(0, 0.1) } else { rgb(0xffffff, 0.09) });
                    dc.DrawEllipse(&ellipse(tx, ty, 8.5), &brush, 1.0, None);
                    set(col(acc, 1.0));
                    dc.FillEllipse(&ellipse(tx, ty, 5.0 * k), &brush);
                }
            }
            dc.SetTransform(&d2d(screen));
            dc.PopAxisAlignedClip();
            if opacity < 1.0 {
                dc.PopLayer();
            }
            // Where a long page is: Windows 11's scrollbar, a thin line that widens under the pointer.
            if let Some((top, h)) = self.thumb() {
                let k = self.scroll_hov.get(now);
                let w = lerp(3.0, 6.0, k);
                set(fg(T2, lerp(0.45, 0.75, k)));
                dc.FillRoundedRectangle(&rounded(W - 5.0 - w, top, w, h, w / 2.0, w / 2.0), &brush);
            }
            // The keyboard focus, over everything (content controls stay inside the page's clip).
            if self.focus_visible
                && let Some((_, r, radius)) = self.focusables().into_iter().find(|(f, _, _)| Some(*f) == self.focus)
            {
                let content = r.x >= SIDE;
                if content {
                    dc.PushAxisAlignedClip(&D2D_RECT_F { left: SIDE + 1.0, top: TOP - 4.0, right: W, bottom: self.view_h }, D2D1_ANTIALIAS_MODE_ALIASED);
                }
                focus_ring(dc, &brush, r, radius);
                if content {
                    dc.PopAxisAlignedClip();
                }
            }
        })
    }
}

// ---------------------------------------------------------------- window

fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| a.try_borrow_mut().ok().and_then(|mut a| a.as_mut().map(f)))
}

/// Runs a modal dialog a click or key asked for; no borrow of the app is held across its message loop.
fn run_dialog(hwnd: HWND, dialog: Option<Dialog>) {
    match dialog {
        Some(Dialog::Color(current)) => {
            if let Some(hex) = choose_color(hwnd, &current) {
                with_app(|a| a.accent_picked(hex));
            }
        }
        Some(Dialog::Folder(list)) => {
            if let Some(path) = search::pick_folder(hwnd) {
                with_app(|a| a.folder_picked(list, path));
            }
        }
        None => {}
    }
}

fn choose_color(owner: HWND, hex: &str) -> Option<String> {
    let c = hex_rgb(hex).map(|v| (v * 255.0).round() as u32);
    thread_local!(static CUSTOM: std::cell::RefCell<[COLORREF; 16]> = const { std::cell::RefCell::new([COLORREF(0x00ff_ffff); 16]) });
    let mut custom = CUSTOM.with(|c| *c.borrow());
    let mut cc = CHOOSECOLORW {
        lStructSize: size_of::<CHOOSECOLORW>() as u32,
        hwndOwner: owner,
        rgbResult: COLORREF(c[0] | c[1] << 8 | c[2] << 16),
        lpCustColors: custom.as_mut_ptr(),
        Flags: CC_FULLOPEN | CC_RGBINIT,
        ..Default::default()
    };
    let ok = unsafe { ChooseColorW(&mut cc) }.as_bool();
    CUSTOM.with(|c| *c.borrow_mut() = custom);
    if ok {
        let v = cc.rgbResult.0;
        Some(format!("#{:02x}{:02x}{:02x}", v & 255, (v >> 8) & 255, (v >> 16) & 255))
    } else {
        None
    }
}

/// Sizes the window for its fixed client (shorter, and scrolling, only on a very short work area).
fn size_window(hwnd: HWND, dpi: u32, position: Option<RECT>) {
    let dpi = dpi.max(96);
    let scale = ui_scale(dpi);
    let mut r = RECT { left: 0, top: 0, right: (W * scale).round() as i32, bottom: (H * scale).round() as i32 };
    // SAFETY: Both RECT pointers used by these queries point to live stack values. This function
    // runs on the settings thread and applies the result to its own window.
    unsafe {
        let _ = AdjustWindowRectExForDpi(&mut r, SETTINGS_STYLE, false, SETTINGS_EX, dpi);
        let monitor = match &position {
            Some(rect) => MonitorFromRect(rect, MONITOR_DEFAULTTONEAREST),
            None => MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST),
        };
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let work = if GetMonitorInfoW(monitor, &mut info).as_bool() {
            info.rcWork
        } else {
            RECT { right: GetSystemMetrics(SM_CXSCREEN), bottom: GetSystemMetrics(SM_CYSCREEN), ..RECT::default() }
        };
        let w = r.right - r.left;
        // The client takes the caption's place (WM_NCCALCSIZE): only the bottom border is added to its height.
        let border = (w - (W * scale).round() as i32) / 2;
        let h = ((H * scale).round() as i32 + border).min((work.bottom - work.top).max(1));
        let (x, y) = position.map_or_else(
            || (work.left + (work.right - work.left - w) / 2, work.top + (work.bottom - work.top - h) / 2),
            |rect| (rect.left, rect.top),
        );
        let x = x.clamp(work.left, (work.right - w).max(work.left));
        let y = y.clamp(work.top, (work.bottom - h).max(work.top));
        let _ = SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        let pos = |lparam: LPARAM| {
            let s = ui_scale(GetDpiForWindow(hwnd));
            ((lparam.0 & 0xffff) as i16 as f32 / s, ((lparam.0 >> 16) & 0xffff) as i16 as f32 / s)
        };
        // The caption buttons DWM draws over the client.
        let mut dwm = LRESULT(0);
        if windows::Win32::Graphics::Dwm::DwmDefWindowProc(hwnd, msg, wparam, lparam, &mut dwm).as_bool() {
            return dwm;
        }
        match msg {
            WM_ERASEBKGND => LRESULT(1),
            WM_NCCALCSIZE if wparam.0 != 0 => {
                // Keep the side and bottom borders; the client starts at the window's top, under the Mica caption.
                let params = &mut *(lparam.0 as *mut NCCALCSIZE_PARAMS);
                let top = params.rgrc[0].top;
                let result = DefWindowProcW(hwnd, msg, wparam, lparam);
                params.rgrc[0].top = top;
                result
            }
            WM_NCHITTEST => {
                let hit = DefWindowProcW(hwnd, msg, wparam, lparam);
                if hit.0 as u32 != HTCLIENT {
                    return hit;
                }
                let mut p = windows::Win32::Foundation::POINT { x: (lparam.0 & 0xffff) as i16 as i32, y: ((lparam.0 >> 16) & 0xffff) as i16 as i32 };
                let _ = windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut p);
                let s = ui_scale(GetDpiForWindow(hwnd));
                let (x, y) = (p.x as f32 / s, p.y as f32 / s);
                let free = with_app(|a| a.hit(x, y) == Hit::None).unwrap_or(true);
                LRESULT(if y < CAPTION_H && free { HTCAPTION } else { HTCLIENT } as isize)
            }
            WM_DPICHANGED => {
                let r = *(lparam.0 as *const RECT);
                with_app(|a| a.surface_dirty = true);
                size_window(hwnd, (wparam.0 & 0xffff) as u32, Some(r));
                LRESULT(0)
            }
            WM_SIZE => {
                with_app(|a| a.surface_dirty = true);
                LRESULT(0)
            }
            WM_STATE => {
                let state = PENDING.lock().unwrap().take();
                if let Some(st) = state {
                    with_app(|a| a.apply(st));
                }
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                let delta = ((wparam.0 >> 16) as i16) as f32 / WHEEL_DELTA as f32;
                with_app(|a| a.scroll_by(-3.0 * DISPLAY_ROW_H * delta));
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let (x, y) = pos(lparam);
                with_app(|a| {
                    if !a.tracking {
                        a.tracking = true;
                        let mut track = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                        let _ = TrackMouseEvent(&mut track);
                    }
                    a.moved(x, y)
                });
                LRESULT(0)
            }
            MOUSE_LEAVE => {
                with_app(|a| a.leave());
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let (x, y) = pos(lparam);
                SetCapture(hwnd);
                with_app(|a| a.down(x, y));
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let (x, y) = pos(lparam);
                let _ = ReleaseCapture();
                run_dialog(hwnd, with_app(|a| a.up(x, y)).flatten());
                LRESULT(0)
            }
            WM_SETCURSOR if (lparam.0 & 0xffff) as u32 == HTCLIENT => {
                let hand = with_app(|a| match a.hover {
                    Hit::None | Hit::Scroll => false,
                    _ => true,
                })
                .unwrap_or(false);
                let _ = SetCursor(LoadCursorW(None, if hand { IDC_HAND } else { IDC_ARROW }).ok());
                LRESULT(1)
            }
            WM_KEYDOWN if wparam.0 as u16 == VK_ESCAPE.0 => {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_SETTINGCHANGE => {
                // Light or dark app mode switched in Windows Settings.
                let light = read_light();
                if light != LIGHT.swap(light, Ordering::Relaxed) {
                    set_dark_caption(hwnd);
                    with_app(|a| a.dirty = true);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_KEYDOWN if wparam.0 as u16 != VK_PRIOR.0 && wparam.0 as u16 != VK_NEXT.0 => {
                let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
                let dialog = with_app(|a| a.key(wparam.0 as u16, shift)).flatten();
                run_dialog(hwnd, dialog);
                LRESULT(0)
            }
            WM_KEYDOWN if matches!(wparam.0 as u16, key if key == VK_PRIOR.0 || key == VK_NEXT.0) => {
                let direction = if wparam.0 as u16 == VK_PRIOR.0 { -1.0 } else { 1.0 };
                with_app(|a| a.scroll_by(direction * (a.view_h - TOP - DISPLAY_ROW_H).max(DISPLAY_ROW_H)));
                LRESULT(0)
            }
            WM_DESTROY => {
                HWND_RAW.store(0, Ordering::SeqCst);
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

fn run(state: State, cb: Box<dyn Fn(Change) + Send>) -> windows::core::Result<()> {
    unsafe {
        // The folder picker needs a single-threaded apartment (the thread ends with the window).
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        let instance = GetModuleHandleW(None)?;
        let class = w!("PeblSettingsNative");
        let icon = LoadIconW(Some(instance.into()), PCWSTR(32512 as *const u16)).unwrap_or_default();
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: instance.into(), lpszClassName: class, hCursor: LoadCursorW(None, IDC_ARROW)?, hIcon: icon, ..Default::default() };
        RegisterClassW(&wc);
        TEXT_SCALE.store(read_text_scale(), Ordering::Relaxed);
        let hwnd = CreateWindowExW(SETTINGS_EX, class, w!("pebl Settings"), SETTINGS_STYLE, 0, 0, 100, 100, None, None, Some(instance.into()), None)?;
        // PEBL_SETTINGS_LIGHT=1/0 forces the mode (screenshots).
        LIGHT.store(std::env::var_os("PEBL_SETTINGS_LIGHT").map_or_else(read_light, |v| v == "1"), Ordering::Relaxed);
        set_dark_caption(hwnd);
        // Mica behind the whole client (DWMWA_SYSTEMBACKDROP_TYPE = main window); the surface is cleared transparent.
        let mica = 2i32;
        MICA.store(DwmSetWindowAttribute(hwnd, windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE(38), &mica as *const i32 as *const _, 4).is_ok(), Ordering::Relaxed);
        let _ = windows::Win32::Graphics::Dwm::DwmExtendFrameIntoClientArea(hwnd, &windows::Win32::UI::Controls::MARGINS { cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1 });
        let app = App::new(hwnd, state, cb)?;
        size_window(hwnd, GetDpiForWindow(hwnd), None);
        APP.with(|a| *a.borrow_mut() = Some(app));
        with_app(|a| a.frame());
        HWND_RAW.store(hwnd.0 as isize, Ordering::SeqCst);
        let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED);
        // The content rises into place as the window appears.
        with_app(|a| {
            let now = a.now();
            a.enter_y.snap(12.0);
            a.enter_y.set(0.0, t(320.0, Ease::EaseOut), now);
            a.enter_op.snap(0.0);
            a.enter_op.set(1.0, t(200.0, Ease::Ease), now);
        });
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        // An update pushed before the window existed.
        if PENDING.lock().unwrap().is_some() {
            let _ = PostMessageW(Some(hwnd), WM_STATE, WPARAM(0), LPARAM(0));
        }

        let timer = CreateWaitableTimerExW(None, PCWSTR::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0)?;
        loop {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    APP.with(|a| a.borrow_mut().take());
                    let _ = windows::Win32::Foundation::CloseHandle(timer);
                    return Ok(());
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            let moving = with_app(|a| a.frame()).unwrap_or(false);
            let mut handles = [HANDLE::default(); 1];
            let wait: &[HANDLE] = if moving {
                let due = -((super::next_vblank_ms().0.max(0.0)) * 10_000.0) as i64;
                SetWaitableTimer(timer, &due, 0, None, None, false)?;
                handles[0] = timer;
                &handles
            } else {
                &[]
            };
            MsgWaitForMultipleObjectsEx(Some(wait), INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slider_maps_thumb_travel() {
        assert_eq!(slider_value(-20.0, 0), 0);
        assert_eq!(slider_value(7.0, 0), 0);
        assert_eq!(slider_value(75.0, 0), 50);
        assert_eq!(slider_value(143.0, 0), 100);
        assert_eq!(slider_value(500.0, 0), 100);
        assert_eq!(slider_value(7.0, 50), 50);
        assert_eq!(slider_value(75.0, 50), 75);
        assert_eq!(slider_value(143.0, 50), 100);
    }

    /// Opens the window with synthetic state and screenshots every page into PEBL_SHOT_DIR (tools: scratch shot.ps1 in PEBL_SHOT_PS).
    #[test]
    #[ignore]
    fn preview_sweep() {
        let state = State { theme: "custom".into(), custom_accent: "#8ab4f8".into(), shown_accent: "#8ab4f8".into(),
            glass: 60, pill_glass: 100, glass_linked: false, units: "c".into(), clip_paused: false, clip_limit: 50, clip_skip_private: false,
            monitor: None, monitors: monitor::list(), search: Default::default() };
        open(state, |_| {});
        let (dir, ps) = (std::env::var("PEBL_SHOT_DIR").unwrap(), std::env::var("PEBL_SHOT_PS").unwrap());
        let shot = |name: &str| {
            std::thread::sleep(std::time::Duration::from_millis(900));
            let out = std::process::Command::new("powershell").args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", &ps, &HWND_RAW.load(Ordering::SeqCst).to_string(), &format!("{dir}\\{name}.png")]).output().unwrap();
            println!("{name}: {}", String::from_utf8_lossy(&out.stdout).trim());
        };
        while HWND_RAW.load(Ordering::SeqCst) == 0 { std::thread::sleep(std::time::Duration::from_millis(20)); }
        let hwnd = HWND(HWND_RAW.load(Ordering::SeqCst) as *mut _);
        unsafe { let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE); }
        // The Mica title bar: DWM's close button top right, a drag strip beside it, content below.
        std::thread::sleep(std::time::Duration::from_millis(400));
        let mut r = RECT::default();
        unsafe { let _ = GetWindowRect(hwnd, &mut r); }
        let at = |x: i32, y: i32| unsafe { SendMessageW(hwnd, WM_NCHITTEST, None, Some(LPARAM(((y as isize) << 16) | (x as isize & 0xffff)))).0 as u32 };
        assert_eq!(at(r.right - 20, r.top + 12), HTCLOSE, "close button");
        assert_eq!(at(r.left + 400, r.top + 12), HTCAPTION, "drag strip");
        assert_eq!(at(r.left + 400, r.top + 200), HTCLIENT, "content");
        for page in 0..PAGES.len() {
            shot(&format!("page{page}"));
            unsafe { let _ = PostMessageW(Some(hwnd), WM_KEYDOWN, WPARAM(VK_DOWN.0 as usize), LPARAM(0)); }
        }
        // The keyboard focus ring, on the last page's first control.
        for _ in 0..2 {
            unsafe { let _ = PostMessageW(Some(hwnd), WM_KEYDOWN, WPARAM(VK_TAB.0 as usize), LPARAM(0)); }
        }
        shot("focus");
        unsafe { let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)); }
        std::thread::sleep(std::time::Duration::from_millis(300));
    }

    #[test]
    fn parses_hex() {
        assert_eq!(hex_rgb("#ff0000"), [1.0, 0.0, 0.0]);
        assert_eq!(hex_rgb("garbage"), hex_rgb("#a8c7fa"));
    }
}

#[cfg(test)]
pub(super) fn check_glass_controls() {
    use std::sync::{Arc, Mutex};
    let hwnd = unsafe { CreateWindowExW(WS_EX_NOREDIRECTIONBITMAP, w!("STATIC"), w!("PEBL-TEST appearance"), WS_POPUP, 0, 0, W as i32, H as i32, None, None, None, None).unwrap() };
    let changes = Arc::new(Mutex::new(Vec::new())); let sink = changes.clone();
    let state = State { theme: "custom".into(), custom_accent: "#8ab4f8".into(), shown_accent: "#8ab4f8".into(),
        glass: 60, pill_glass: 100, glass_linked: false, units: "c".into(), clip_paused: false, clip_limit: 50, clip_skip_private: false,
        monitor: None, monitors: Vec::new(), search: Default::default() };
    let mut app = App::new(hwnd, state, Box::new(move |change| sink.lock().unwrap().push(change))).unwrap();
    app.page = P_APPEARANCE;
    app.frame();
    assert_eq!((slider_value(7.0, 20), slider_value(143.0, 20)), (20, 100));
    let track = app.track[0]; app.down(track.x + 7.0, track.y + 2.0); app.up(track.x + 7.0, track.y + 2.0);
    assert_eq!((app.st.pill_glass, app.st.glass), (20, 60));
    let r = app.toggles.iter().find(|t| t.group == G_LINK).unwrap().rect; app.down(r.x + 10.0, r.y + 10.0); app.up(r.x + 10.0, r.y + 10.0);
    assert_eq!((app.st.pill_glass, app.st.glass, app.st.glass_linked), (20, 20, true));
    let track = app.track[1]; app.down(track.x + 143.0, track.y + 2.0);
    let mut lagging = app.st.clone(); lagging.glass = 60; lagging.pill_glass = 25;
    app.apply(lagging);
    assert_eq!((app.st.pill_glass, app.st.glass), (100, 100), "lagging refresh undid linked drag");
    app.up(track.x + 143.0, track.y + 2.0);
    app.down(r.x + 10.0, r.y + 10.0); app.up(r.x + 10.0, r.y + 10.0);
    app.drag_slider(0, app.track[0].x + 7.0);
    assert_eq!((app.st.pill_glass, app.st.glass, app.st.glass_linked), (20, 100, false));
    assert!(matches!(changes.lock().unwrap().last(), Some(Change::Glass { pill: 20, expanded: 100, linked: false })));
    // Keyboard: Tab starts at the menu, then walks the page top to bottom; arrows step a focused slider.
    app.focus = None;
    app.key(VK_TAB.0, false);
    assert_eq!(app.focus, Some(Focus::Nav(P_APPEARANCE)));
    app.key(VK_TAB.0, false);
    assert_eq!(app.focus, Some(Focus::Seg(G_THEME)));
    app.focus = Some(Focus::Slider(0));
    app.key(VK_RIGHT.0, false);
    assert_eq!(app.st.pill_glass, 21);
    app.key(VK_END.0, false);
    assert_eq!(app.st.pill_glass, 100);
    app.key(VK_HOME.0, false);
    assert_eq!(app.st.pill_glass, 20);
    // The scrollbar: a click low in the track jumps there and dragging follows the pointer.
    app.page = P_SEARCH;
    app.scroll = 0.0;
    if app.scroll_limit() > 0.0 {
        app.down(W - 6.0, app.view_h - 12.0);
        assert!(app.scroll > 0.0, "a click in the track scrolls");
        app.moved(W - 6.0, TOP);
        app.up(W - 6.0, TOP);
        assert_eq!(app.scroll, 0.0, "dragging to the top scrolls back");
    }
    // Reset asks twice.
    app.page = P_ABOUT;
    app.focus = Some(Focus::Reset);
    app.focus_visible = true;
    app.key(VK_RETURN.0, false);
    assert!(app.reset_armed && app.st.glass == 100);
    app.key(VK_RETURN.0, false);
    assert!(!app.reset_armed && (app.st.pill_glass, app.st.glass) == (100, 60));
    app.frame();
    unsafe { let _ = DestroyWindow(hwnd); }
}

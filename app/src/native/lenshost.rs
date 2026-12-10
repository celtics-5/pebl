//! `pebl.exe --lens <owner>`: Google Lens inside the island. The only code that loads WebView2, in its own process
//! for one search: it warms up while the region is dragged, posts the JPEG it gets over stdin straight to Lens's upload
//! endpoint, and shows the results in a borderless window over the island's open card. That window is owned by the
//! island (so it stays above it) and composites the WebView2 visual itself (Windows.UI.Composition), with the island's
//! entrance (opacity, translateY, scale on the spring, driven at vblank), the card's rounded clip and an antialiased
//! hairline over its edge (the clip itself is not antialiased). Esc, a click outside the card (seen with or without focus), a link
//! (opened in the default browser) or the island closing it fade it out; it then releases WebView2 and exits once the
//! browser process has.
//!
//! The persistent profile (`%LOCALAPPDATA%\pebl\lens`) keeps Google's consent, so it is answered once.

use super::anim::{Ease, Prop, Spec, island_t, t};
use super::gfx::{Pt, d2d};
use super::island::LENS_INSET;
use crate::lens::{CLOSE_FADE_MS, Cmd, Reply, read_cmd, write_reply};
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    rc::Rc,
    sync::Mutex,
    time::Instant,
};
use webview2_com::{Microsoft::Web::WebView2::Win32::*, *};
use std::result::Result;
use windows::{
    System::DispatcherQueueController,
    UI::{
        Color,
        Composition::{CompositionRoundedRectangleGeometry, Compositor, ContainerVisual, Desktop::DesktopWindowTarget, ShapeVisual},
    },
    Win32::{
        Foundation::{HANDLE, HANDLE_FLAG_INHERIT, HANDLE_FLAGS, HWND, LPARAM, LRESULT, POINT, RECT, SetHandleInformation, WPARAM},
        System::{
            Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
            LibraryLoader::GetModuleHandleW,
            WinRT::{Composition::ICompositorDesktopInterop, CreateDispatcherQueueController, DQTAT_COM_NONE, DQTYPE_THREAD_CURRENT, DispatcherQueueOptions},
            Threading::{CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, INFINITE, SetWaitableTimer, TIMER_ALL_ACCESS},
        },
        UI::{
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext},
            Input::{
                GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RID_INPUT, RIDEV_INPUTSINK, RIDEV_REMOVE, RIM_TYPEMOUSE, RegisterRawInputDevices,
                KeyboardAndMouse::{ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_ESCAPE},
            },
            Shell::{SHCreateMemStream, ShellExecuteW},
            WindowsAndMessaging::*,
        },
    },
    core::{BOOL, HSTRING, IUnknown, Interface, PCWSTR, PWSTR, w},
};

/// Room around the view (DIPs) for the entrance spring's overshoot.
const MARGIN: f32 = 4.0;
/// Google's pages at their own size: comfortable to read in the big card.
const ZOOM: f64 = 1.0;
/// Google's dark page colour (read from the results page), behind the page until it paints (no white flash).
const BACKGROUND: COREWEBVIEW2_COLOR = COREWEBVIEW2_COLOR { A: 255, R: 0x22, G: 0x24, B: 0x2a };
/// The hairline over the view's edge: width in physical pixels (the clip's staircase is physical) and colour (the
/// house's white 8 % over the card, opaque so it covers the staircase).
const HAIRLINE_PX: f32 = 2.0;
const HAIRLINE: Color = Color { A: 255, R: 0x33, G: 0x33, B: 0x33 };
const WM_CMD: u32 = WM_APP + 1;
const EXIT_TIMER: usize = 1;
/// Once WebView2 is released, the browser process normally exits within a second; never wait longer than this.
const EXIT_WAIT_MS: u32 = 4000;
/// The page is shown once a frame of it is on screen (two animation frames after its DOM is ready), in every frame
/// that is the top document.
const PAINTED_SCRIPT: &str = "if(window===window.top){const p=()=>requestAnimationFrame(()=>requestAnimationFrame(()=>chrome.webview.postMessage('painted')));if(document.readyState==='loading')addEventListener('DOMContentLoaded',p,{once:true});else p();}";
/// Requests the results never need (analytics, tag managers, ads, logging beacons, the account widget).
const BLOCKED: [&str; 13] = [
    "*://*.doubleclick.net/*",
    "*://*.googlesyndication.com/*",
    "*://*.googleadservices.com/*",
    "*://adservice.google.com/*",
    "*://*.googletagmanager.com/*",
    "*://*.google-analytics.com/*",
    "*://*.google.com/gen_204*",
    "*://*.google.com/client_204*",
    "*://*.google.com/log?*",
    "*://play.google.com/log*",
    "*://ogs.google.com/*",
    "*://csp.withgoogle.com/*",
    "*://*.google.com/xjs/_/js/*k=xjs.qs.*",
];
/// Measured on the noise search, 3 s after the page shows (private bytes of the helper and its WebView2 processes):
/// defaults 9 processes / 734 MB; without the GPU 483 MB; one renderer (no site isolation: every page here is Google's)
/// 438 MB; network and audio in the browser process 385 MB; the GPU thread there too: 5 processes / 366 MB.
const ARGS: &str = "--disable-extensions --disable-background-networking --disable-component-update --disable-sync \
    --no-first-run --disable-default-apps --renderer-process-limit=1 --disk-cache-size=33554432 \
    --autoplay-policy=user-gesture-required --mute-audio --disable-gpu --in-process-gpu --disable-site-isolation-trials \
    --enable-features=NetworkServiceInProcess2 --disable-features=Translate,msEdgeTranslate,msSmartScreenProtection,\
AutofillServerCommunication,MediaRouter,msWebOOUI,msPdfOOUI,IsolateOrigins,site-per-process,AudioServiceOutOfProcess";

// ---------------------------------------------------------------- navigation rules (pure, tested)

#[derive(Debug, PartialEq, Eq)]
enum Route {
    /// Stays in the view (Lens, Google's results and consent pages).
    InView,
    /// Lens's upload URL reached without our image (after the consent page): post the image again.
    Repost,
    /// A link: the default browser opens it (only http/https) and the view closes.
    External,
    /// Not followed and not opened (other schemes).
    Blocked,
}

/// Splits `scheme://host/path` (host lower-cased, path without query).
fn parts(uri: &str) -> Option<(&str, String, &str)> {
    let (scheme, rest) = uri.split_once("://")?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let host = rest[..end].rsplit('@').next()?.split(':').next()?.to_ascii_lowercase();
    let path = &rest[end..];
    let path = &path[..path.find(['?', '#']).unwrap_or(path.len())];
    Some((scheme, host, path))
}

/// The subdomain of a Google host (`""` for the bare domain): google.com and Google's country domains only (google.ro,
/// google.co.uk, google.com.au), so no other registrable domain can pass for Google in the borderless view.
fn google_sub(host: &str) -> Option<&str> {
    let labels: Vec<&str> = host.split('.').collect();
    let at = labels.iter().position(|l| *l == "google")?;
    let cc = |l: &str| l.len() == 2 && l.bytes().all(|b| b.is_ascii_lowercase());
    let tld_ok = match &labels[at + 1..] {
        ["com"] => true,
        [c] => cc(c),
        ["co" | "com", c] => cc(c),
        _ => false,
    };
    (tld_ok && at <= 1).then(|| if at == 0 { "" } else { labels[0] })
}

fn route(uri: &str, ours: bool) -> Route {
    if uri.starts_with("about:") {
        return Route::InView;
    }
    let Some((scheme, host, path)) = parts(uri) else { return Route::Blocked };
    if scheme != "https" && scheme != "http" {
        return Route::Blocked;
    }
    if scheme != "https" {
        return Route::External;
    }
    match google_sub(&host) {
        Some("lens") if path.starts_with("/v3/upload") && !ours => Route::Repost,
        Some("lens" | "consent") => Route::InView,
        // Google's "unusual traffic" check stays in view so the user can pass it (its cookie then lets later searches
        // through); refusing it outright made every search fail until Google relented.
        Some("www" | "") if path.starts_with("/sorry") => Route::InView,
        Some("www" | "") if path == "/search" => Route::InView,
        _ => Route::External,
    }
}

/// The multipart body Lens's upload form sends.
fn multipart(jpeg: &[u8], boundary: &str) -> Vec<u8> {
    let head = format!("--{boundary}\r\nContent-Disposition: form-data; name=\"encoded_image\"; filename=\"region.jpg\"\r\nContent-Type: image/jpeg\r\n\r\n");
    let tail = format!("\r\n--{boundary}--\r\n");
    let mut body = Vec::with_capacity(head.len() + jpeg.len() + tail.len());
    body.extend_from_slice(head.as_bytes());
    body.extend_from_slice(jpeg);
    body.extend_from_slice(tail.as_bytes());
    body
}

// ---------------------------------------------------------------- the host

#[derive(Clone, Copy, PartialEq, Eq)]
enum Why {
    /// Esc, a click outside, a link: the island is told once the fade is done.
    User,
    /// The island asked (or went away): it already knows.
    Island,
    /// Failed: the island got the error.
    Error,
}

struct Web {
    comp: ICoreWebView2CompositionController,
    ctl: ICoreWebView2Controller,
    view: ICoreWebView2,
}

struct Host {
    hwnd: HWND,
    _target: DesktopWindowTarget,
    /// Carries the margin's offset.
    root: ContainerVisual,
    /// The entrance and the closing fade: opacity and transform of the view and its hairline.
    entrance: ContainerVisual,
    /// The view's rounded clip.
    clip: CompositionRoundedRectangleGeometry,
    ring: ShapeVisual,
    ring_geometry: CompositionRoundedRectangleGeometry,
    web_visual: ContainerVisual,
    /// The compositor commits through this thread's dispatcher queue (the message loop runs it).
    _queue: DispatcherQueueController,
    clock: Instant,
    env: RefCell<Option<ICoreWebView2Environment>>,
    web: RefCell<Option<Web>>,
    image: RefCell<Option<Vec<u8>>>,
    rect: Cell<(i32, i32, i32, i32)>,
    scale: Cell<f32>,
    /// The view's corner radius (DIPs), from the island: concentric with the card's.
    radius: Cell<f32>,
    back: Cell<isize>,
    /// Our upload's navigation (0 until it starts) and whether the next navigation start is it.
    nav: Cell<u64>,
    expect_nav: Cell<bool>,
    reposted: Cell<bool>,
    retried: Cell<bool>,
    painted: Cell<bool>,
    show: Cell<bool>,
    pinned: Cell<bool>,
    entered: Cell<bool>,
    closing: Cell<Option<Why>>,
    torn_down: Cell<bool>,
    op: Cell<Prop>,
    ty: Cell<Prop>,
    sc: Cell<Prop>,
    cursor: Cell<HCURSOR>,
    tracking: Cell<bool>,
    /// The entrance or the closing fade is running (frames at vblank).
    animating: Cell<bool>,
}

/// Commands from the stdin reader for the UI thread (`None` = the island closed the pipe).
static QUEUE: Mutex<VecDeque<Option<Cmd>>> = Mutex::new(VecDeque::new());

thread_local! {
    static HOST: RefCell<Option<Rc<Host>>> = const { RefCell::new(None) };
}

fn host() -> Option<Rc<Host>> {
    HOST.with(|h| h.borrow().clone())
}

fn reply(r: &Reply) {
    let _ = write_reply(&mut std::io::stdout().lock(), r);
}

fn now(h: &Host) -> f64 {
    h.clock.elapsed().as_secs_f64() * 1000.0
}

fn profile_dir() -> Option<std::path::PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|d| std::path::PathBuf::from(d).join("pebl").join("lens"))
}

/// Runs the helper; returns the process exit code.
pub fn run(owner: isize) -> i32 {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        if CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_err() {
            return 1;
        }
        // WebView2's processes must not inherit the pipes, or the island would only see EOF once they exit too.
        use std::os::windows::io::AsRawHandle;
        for raw in [std::io::stdin().as_raw_handle(), std::io::stdout().as_raw_handle()] {
            let _ = SetHandleInformation(HANDLE(raw), HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0));
        }
    }
    let code = match start(HWND(owner as *mut _)) {
        Ok(()) => {
            pump();
            0
        }
        Err(error) => {
            reply(&Reply::Error(error));
            2
        }
    };
    HOST.with(|h| h.borrow_mut().take());
    unsafe { CoUninitialize() };
    code
}

fn start(owner: HWND) -> Result<(), String> {
    let e = |e: windows::core::Error| e.message();
    let host = unsafe {
        let instance = GetModuleHandleW(None).map_err(e)?;
        let class = w!("PeblLens");
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: instance.into(), lpszClassName: class, hCursor: LoadCursorW(None, IDC_ARROW).map_err(e)?, ..Default::default() };
        RegisterClassW(&wc);
        let ex = WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOPMOST | WS_EX_TOOLWINDOW;
        let owner = (!owner.0.is_null()).then_some(owner);
        if let Some(owner) = owner {
            let mut pid = 0u32;
            GetWindowThreadProcessId(owner, Some(&mut pid));
            ISLAND_PID.store(pid, std::sync::atomic::Ordering::Relaxed);
        }
        let hwnd = CreateWindowExW(ex, class, w!("pebl Lens"), WS_POPUP, 0, 0, 1, 1, owner, None, Some(instance.into()), None).map_err(e)?;
        let options = DispatcherQueueOptions { dwSize: size_of::<DispatcherQueueOptions>() as u32, threadType: DQTYPE_THREAD_CURRENT, apartmentType: DQTAT_COM_NONE };
        let queue = CreateDispatcherQueueController(options).map_err(e)?;
        let compositor = Compositor::new().map_err(e)?;
        let target = compositor.cast::<ICompositorDesktopInterop>().and_then(|c| c.CreateDesktopWindowTarget(hwnd, true)).map_err(e)?;
        let root = compositor.CreateContainerVisual().map_err(e)?;
        let entrance = compositor.CreateContainerVisual().map_err(e)?;
        let content = compositor.CreateContainerVisual().map_err(e)?;
        let web_visual = compositor.CreateContainerVisual().map_err(e)?;
        let clip = compositor.CreateRoundedRectangleGeometry().map_err(e)?;
        content.SetClip(&compositor.CreateGeometricClipWithGeometry(&clip).map_err(e)?).map_err(e)?;
        // The hairline: a stroke centred on the clip's edge, above the view and outside its clip.
        let ring = compositor.CreateShapeVisual().map_err(e)?;
        let ring_geometry = compositor.CreateRoundedRectangleGeometry().map_err(e)?;
        let stroke = compositor.CreateSpriteShapeWithGeometry(&ring_geometry).map_err(e)?;
        stroke.SetStrokeBrush(&compositor.CreateColorBrushWithColor(HAIRLINE).map_err(e)?).map_err(e)?;
        stroke.SetStrokeThickness(HAIRLINE_PX).map_err(e)?;
        stroke.SetOffset(d2d(Pt { x: HAIRLINE_PX, y: HAIRLINE_PX })).map_err(e)?;
        ring.Shapes().and_then(|s| s.Append(&stroke)).map_err(e)?;
        ring.SetOffset(d2d([-HAIRLINE_PX, -HAIRLINE_PX, 0.0])).map_err(e)?;
        entrance.SetOpacity(0.0).map_err(e)?;
        content.Children().and_then(|c| c.InsertAtTop(&web_visual)).map_err(e)?;
        entrance.Children().and_then(|c| c.InsertAtTop(&content).and_then(|()| c.InsertAtTop(&ring))).map_err(e)?;
        root.Children().and_then(|c| c.InsertAtTop(&entrance)).map_err(e)?;
        target.SetRoot(&root).map_err(e)?;
        Rc::new(Host {
            hwnd,
            _target: target,
            root,
            entrance,
            clip,
            ring,
            ring_geometry,
            web_visual,
            _queue: queue,
            clock: Instant::now(),
            env: RefCell::new(None),
            web: RefCell::new(None),
            image: RefCell::new(None),
            rect: Cell::new((0, 0, 0, 0)),
            scale: Cell::new(1.0),
            radius: Cell::new(0.0),
            back: Cell::new(0),
            nav: Cell::new(0),
            expect_nav: Cell::new(false),
            reposted: Cell::new(false),
            retried: Cell::new(false),
            painted: Cell::new(false),
            show: Cell::new(false),
            pinned: Cell::new(false),
            entered: Cell::new(false),
            closing: Cell::new(None),
            torn_down: Cell::new(false),
            op: Cell::new(Prop::new(0.0)),
            ty: Cell::new(Prop::new(10.0)),
            sc: Cell::new(Prop::new(0.96)),
            cursor: Cell::new(HCURSOR::default()),
            tracking: Cell::new(false),
            animating: Cell::new(false),
        })
    };
    HOST.with(|h| *h.borrow_mut() = Some(host.clone()));
    spawn_reader(host.hwnd)?;
    create_environment()
}

/// Reads commands off stdin and wakes the UI thread for each.
fn spawn_reader(hwnd: HWND) -> Result<(), String> {
    let raw = hwnd.0 as isize;
    std::thread::Builder::new().name("pebl-lens-cmd".into()).spawn(move || {
        let mut input = std::io::stdin().lock();
        loop {
            let cmd = read_cmd(&mut input).ok().flatten();
            let end = cmd.is_none();
            if let Ok(mut queue) = QUEUE.lock() {
                queue.push_back(cmd);
            }
            unsafe {
                let _ = PostMessageW(Some(HWND(raw as *mut _)), WM_CMD, WPARAM(0), LPARAM(0));
            }
            if end {
                break;
            }
        }
    }).map(drop).map_err(|e| e.to_string())
}

fn create_environment() -> Result<(), String> {
    let dir = profile_dir().ok_or("No profile folder")?;
    let options = CoreWebView2EnvironmentOptions::default();
    unsafe {
        options.set_additional_browser_arguments(ARGS.to_owned());
        options.set_are_browser_extensions_enabled(false);
        options.set_enable_tracking_prevention(true);
        options.set_scroll_bar_style(COREWEBVIEW2_SCROLLBAR_STYLE_FLUENT_OVERLAY);
    }
    let options: ICoreWebView2EnvironmentOptions = options.into();
    let handler = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(|result, env| {
        let Some(h) = host() else { return Ok(()) };
        match (result, env) {
            (Ok(()), Some(env)) => {
                if h.closing.get().is_some() {
                    return Ok(());
                }
                *h.env.borrow_mut() = Some(env.clone());
                if let Err(error) = create_view(&h, &env) {
                    fail(&h, &error.message());
                }
            }
            (result, _) => fail(&h, &runtime_message(result.err())),
        }
        Ok(())
    }));
    // Microsoft's static loader: linked into the exe but only ever run here (measured: the island's idle private bytes are
    // unchanged, and no WebView2 module is ever loaded into it).
    unsafe { CreateCoreWebView2EnvironmentWithOptions(PCWSTR::null(), &HSTRING::from(dir.as_os_str()), &options, &handler) }
        .map_err(|e| runtime_message(Some(e)))
}

fn runtime_message(error: Option<windows::core::Error>) -> String {
    // HRESULT_FROM_WIN32(ERROR_FILE_NOT_FOUND): no WebView2 Runtime installed.
    match error {
        Some(e) if e.code().0 as u32 == 0x8007_0002 => "Google Lens needs the WebView2 Runtime".into(),
        _ => "Google Lens couldn't start".into(),
    }
}

fn create_view(h: &Rc<Host>, env: &ICoreWebView2Environment) -> windows::core::Result<()> {
    let env3: ICoreWebView2Environment3 = env.cast()?;
    let handler = CreateCoreWebView2CompositionControllerCompletedHandler::create(Box::new(|result, comp| {
        let Some(h) = host() else { return Ok(()) };
        match (result, comp) {
            (Ok(()), Some(comp)) if h.closing.get().is_none() => {
                if let Err(error) = setup_view(&h, comp) {
                    fail(&h, &error.message());
                }
            }
            (Ok(()), Some(comp)) => unsafe {
                // Closed while it was being created.
                let _ = comp.cast::<ICoreWebView2Controller>().and_then(|c| c.Close());
            },
            _ => fail(&h, "Google Lens couldn't start"),
        }
        Ok(())
    }));
    unsafe { env3.CreateCoreWebView2CompositionController(h.hwnd, &handler) }
}

fn setup_view(h: &Rc<Host>, comp: ICoreWebView2CompositionController) -> windows::core::Result<()> {
    unsafe {
        let ctl: ICoreWebView2Controller = comp.cast()?;
        let view = ctl.CoreWebView2()?;
        comp.SetRootVisualTarget(&h.web_visual.cast::<IUnknown>()?)?;
        ctl.cast::<ICoreWebView2Controller2>()?.SetDefaultBackgroundColor(BACKGROUND)?;
        let ctl3: ICoreWebView2Controller3 = ctl.cast()?;
        ctl3.SetShouldDetectMonitorScaleChanges(false)?;
        ctl.SetZoomFactor(ZOOM)?;
        ctl.SetIsVisible(true)?;

        let settings = view.Settings()?;
        settings.SetAreDevToolsEnabled(false)?;
        settings.SetAreDefaultContextMenusEnabled(false)?;
        settings.SetIsStatusBarEnabled(false)?;
        settings.SetIsZoomControlEnabled(false)?;
        settings.SetAreHostObjectsAllowed(false)?;
        settings.SetIsBuiltInErrorPageEnabled(false)?;
        if let Ok(s) = settings.cast::<ICoreWebView2Settings3>() {
            s.SetAreBrowserAcceleratorKeysEnabled(false)?;
        }
        if let Ok(s) = settings.cast::<ICoreWebView2Settings4>() {
            s.SetIsPasswordAutosaveEnabled(false)?;
            s.SetIsGeneralAutofillEnabled(false)?;
        }
        if let Ok(s) = settings.cast::<ICoreWebView2Settings5>() {
            s.SetIsPinchZoomEnabled(false)?;
        }
        if let Ok(s) = settings.cast::<ICoreWebView2Settings6>() {
            s.SetIsSwipeNavigationEnabled(false)?;
        }
        if let Ok(v) = view.cast::<ICoreWebView2_13>() {
            v.Profile()?.SetPreferredColorScheme(COREWEBVIEW2_PREFERRED_COLOR_SCHEME_DARK)?;
        }
        // Measured: Low keeps ~7 MB less private and ~17 MB less working set with the results up.
        if let Ok(v) = view.cast::<ICoreWebView2_19>() {
            v.SetMemoryUsageTargetLevel(COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW)?;
        }

        let mut token = 0i64;
        // Measured: blocking saves ~35 MB private with the results up; they render the same.
        for filter in BLOCKED {
            view.AddWebResourceRequestedFilter(&HSTRING::from(filter), COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL)?;
        }
        view.AddWebResourceRequestedFilter(w!("*"), COREWEBVIEW2_WEB_RESOURCE_CONTEXT_MEDIA)?;
        // The handler reaches the environment through the view: a reference held here would keep the browser process
        // alive after the view closes.
        view.add_WebResourceRequested(
            &WebResourceRequestedEventHandler::create(Box::new(|view, args| {
                if let (Some(view), Some(args)) = (view, args)
                    && let Ok(env) = view.cast::<ICoreWebView2_2>().and_then(|v| v.Environment())
                    && let Ok(response) = env.CreateWebResourceResponse(None::<&windows::Win32::System::Com::IStream>, 403, w!("Blocked"), w!(""))
                {
                    args.SetResponse(&response)?;
                }
                Ok(())
            })),
            &mut token,
        )?;
        view.AddScriptToExecuteOnDocumentCreated(&HSTRING::from(PAINTED_SCRIPT), None)?;
        view.add_WebMessageReceived(
            &WebMessageReceivedEventHandler::create(Box::new(|_, args| {
                if let (Some(h), Some(args)) = (host(), args) {
                    let mut text = PWSTR::null();
                    if args.TryGetWebMessageAsString(&mut text).is_ok() && take_pwstr(text) == "painted" {
                        h.painted.set(true);
                        maybe_enter(&h);
                    }
                }
                Ok(())
            })),
            &mut token,
        )?;
        view.add_NavigationStarting(&NavigationStartingEventHandler::create(Box::new(on_navigation_starting)), &mut token)?;
        view.add_NavigationCompleted(&NavigationCompletedEventHandler::create(Box::new(on_navigation_completed)), &mut token)?;
        view.add_NewWindowRequested(
            &NewWindowRequestedEventHandler::create(Box::new(|_, args| {
                if let (Some(h), Some(args)) = (host(), args) {
                    // Never a new window; a link the user clicked opens in the browser, a page's own popup nowhere.
                    args.SetHandled(true)?;
                    let (mut uri, mut user) = (PWSTR::null(), BOOL(0));
                    args.Uri(&mut uri)?;
                    args.IsUserInitiated(&mut user)?;
                    let uri = take_pwstr(uri);
                    if user.as_bool() {
                        open_link(&h, &uri);
                    }
                }
                Ok(())
            })),
            &mut token,
        )?;
        view.add_ProcessFailed(
            &ProcessFailedEventHandler::create(Box::new(|_, _| {
                if let Some(h) = host() {
                    fail(&h, "Google Lens stopped");
                }
                Ok(())
            })),
            &mut token,
        )?;
        ctl.add_AcceleratorKeyPressed(
            &AcceleratorKeyPressedEventHandler::create(Box::new(|_, args| {
                if let (Some(h), Some(args)) = (host(), args) {
                    let (mut kind, mut key) = (COREWEBVIEW2_KEY_EVENT_KIND::default(), 0u32);
                    args.KeyEventKind(&mut kind)?;
                    args.VirtualKey(&mut key)?;
                    if key == VK_ESCAPE.0 as u32 && kind == COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN {
                        args.SetHandled(true)?;
                        close(&h, Why::User);
                    }
                }
                Ok(())
            })),
            &mut token,
        )?;
        comp.add_CursorChanged(
            &CursorChangedEventHandler::create(Box::new(|comp, _| {
                if let (Some(h), Some(comp)) = (host(), comp) {
                    let mut cursor = HCURSOR::default();
                    if comp.Cursor(&mut cursor).is_ok() {
                        h.cursor.set(cursor);
                        SetCursor(Some(cursor));
                    }
                }
                Ok(())
            })),
            &mut token,
        )?;
        *h.web.borrow_mut() = Some(Web { comp, ctl, view });
    }
    place(h);
    if h.image.borrow().is_some() {
        navigate(h);
    }
    Ok(())
}

fn on_navigation_starting(_: Option<ICoreWebView2>, args: Option<ICoreWebView2NavigationStartingEventArgs>) -> windows::core::Result<()> {
    let (Some(h), Some(args)) = (host(), args) else { return Ok(()) };
    unsafe {
        let (mut uri, mut id, mut user) = (PWSTR::null(), 0u64, BOOL(0));
        args.Uri(&mut uri)?;
        args.NavigationId(&mut id)?;
        args.IsUserInitiated(&mut user)?;
        let uri = take_pwstr(uri);
        if h.expect_nav.replace(false) {
            h.nav.set(id);
        }
        match route(&uri, id == h.nav.get()) {
            Route::InView => {}
            Route::Repost => {
                args.SetCancel(true)?;
                if h.reposted.replace(true) {
                    fail(&h, "Google Lens didn't get the image");
                } else {
                    navigate(&h);
                }
            }
            Route::External | Route::Blocked => {
                args.SetCancel(true)?;
                if !h.entered.get() {
                    // Before any page showed, a jump away from Google means the upload went wrong.
                    fail(&h, "Google Lens didn't return results");
                } else if user.as_bool() {
                    open_link(&h, &uri);
                }
                // A page navigating away on its own is just stopped.
            }
        }
    }
    Ok(())
}

fn on_navigation_completed(_: Option<ICoreWebView2>, args: Option<ICoreWebView2NavigationCompletedEventArgs>) -> windows::core::Result<()> {
    let (Some(h), Some(args)) = (host(), args) else { return Ok(()) };
    unsafe {
        let (mut ok, mut status, mut id) = (BOOL(0), COREWEBVIEW2_WEB_ERROR_STATUS::default(), 0u64);
        args.IsSuccess(&mut ok)?;
        args.WebErrorStatus(&mut status)?;
        args.NavigationId(&mut id)?;
        if ok.as_bool() && h.closing.get().is_none() {
            // Loaded: it has painted by now even if the page's own message never came.
            h.painted.set(true);
            maybe_enter(&h);
        }
        let mut http = 0i32;
        if let Ok(a2) = args.cast::<ICoreWebView2NavigationCompletedEventArgs2>() {
            let _ = a2.HttpStatusCode(&mut http);
        }
        if ok.as_bool() || status == COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED || h.closing.get().is_some() {
            return Ok(());
        }
        // Google's "unusual traffic" check (google.com/sorry) arrives as HTTP 429. It is a page for the user to answer,
        // not a failed load: show it; once answered, Google goes on to the results (and remembers it).
        if http == 429 {
            h.painted.set(true);
            maybe_enter(&h);
            return Ok(());
        }
        let offline = [
            COREWEBVIEW2_WEB_ERROR_STATUS_DISCONNECTED,
            COREWEBVIEW2_WEB_ERROR_STATUS_CANNOT_CONNECT,
            COREWEBVIEW2_WEB_ERROR_STATUS_HOST_NAME_NOT_RESOLVED,
            COREWEBVIEW2_WEB_ERROR_STATUS_TIMEOUT,
            COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_ABORTED,
            COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_RESET,
        ]
        .contains(&status);
        if id == h.nav.get() && !h.entered.get() && !h.retried.replace(true) {
            navigate(&h); // the one retry
        } else if offline {
            fail(&h, "Can't reach Google, check the connection");
        } else {
            fail(&h, "Google Lens couldn't load the results");
        }
    }
    Ok(())
}

/// Posts the image to Lens (the first navigation; again once after the consent page or a failed load).
fn navigate(h: &Rc<Host>) {
    let (Some(view), Some(env)) = (h.web.borrow().as_ref().map(|w| w.view.clone()), h.env.borrow().clone()) else { return };
    let (_, _, w, rect_h) = h.rect.get();
    let css = |px: i32| (px as f64 / (h.scale.get() as f64 * ZOOM)).round() as i32;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    let uri = format!("https://lens.google.com/v3/upload?ep=gsbubb&re=df&st={stamp}&vpw={}&vph={}", css(w), css(rect_h));
    let boundary = format!("----Pebl{stamp:x}");
    let Some(body) = h.image.borrow().as_deref().map(|jpeg| multipart(jpeg, &boundary)) else { return };
    let headers = format!("Content-Type: multipart/form-data; boundary={boundary}");
    let result = unsafe {
        let stream = SHCreateMemStream(Some(&body));
        drop(body);
        env.cast::<ICoreWebView2Environment2>()
            .and_then(|env| env.CreateWebResourceRequest(&HSTRING::from(uri), w!("POST"), stream.as_ref(), &HSTRING::from(headers)))
            .and_then(|request| {
                h.expect_nav.set(true);
                view.cast::<ICoreWebView2_2>()?.NavigateWithWebResourceRequest(&request)
            })
    };
    if let Err(error) = result {
        fail(h, &error.message());
    }
}

/// Sizes the window and the view to the card (in pixels) once both the rect and the view exist.
fn place(h: &Host) {
    let (x, y, w, ht) = h.rect.get();
    if w <= 0 || ht <= 0 {
        return;
    }
    let scale = h.scale.get();
    let m = margin(h);
    unsafe {
        let _ = SetWindowPos(h.hwnd, Some(HWND_TOPMOST), x - m, y - m, w + 2 * m, ht + 2 * m, SWP_NOACTIVATE);
        let _ = h.root.SetOffset(d2d([m as f32, m as f32, 0.0]));
        let size = Pt { x: w as f32, y: ht as f32 };
        let _ = h.web_visual.SetSize(d2d(size));
        let _ = h.clip.SetSize(d2d(size));
        let _ = h.ring_geometry.SetSize(d2d(size));
        // A shape visual clips to its size: room for the stroke's outer half.
        let _ = h.ring.SetSize(d2d(Pt { x: size.x + 2.0 * HAIRLINE_PX, y: size.y + 2.0 * HAIRLINE_PX }));
        // The entrance scales about the view's top centre, so the overshoot stays in the margin.
        let _ = h.entrance.SetCenterPoint(d2d([size.x / 2.0, 0.0, 0.0]));
        set_radius(h, h.radius.get() * scale);
        if let Some(web) = h.web.borrow().as_ref() {
            if let Ok(c3) = web.ctl.cast::<ICoreWebView2Controller3>() {
                let _ = c3.SetRasterizationScale(scale as f64);
            }
            let _ = web.ctl.SetBounds(RECT { left: 0, top: 0, right: w, bottom: ht });
        }
    }
}

/// `MARGIN` in the window's pixels.
fn margin(h: &Host) -> i32 {
    (MARGIN * h.scale.get()).ceil() as i32
}

/// The corner radius (px) of the clip and of the hairline on it.
fn set_radius(h: &Host, r: f32) {
    let r = d2d(Pt { x: r, y: r });
    let _ = h.clip.SetCornerRadius(r);
    let _ = h.ring_geometry.SetCornerRadius(r);
}

/// The card has settled: the window goes over it (still empty) and takes focus, so Esc and a click outside work
/// while the island says "Searching…".
fn on_show(h: &Rc<Host>) {
    if h.show.replace(true) || h.closing.get().is_some() {
        return;
    }
    unsafe {
        let _ = ShowWindow(h.hwnd, SW_SHOWNOACTIVATE);
        // Allowed by the island (the release was the last input); refused if the user has moved on to another app since,
        // which is then left alone.
        let _ = SetForegroundWindow(h.hwnd);
    }
    maybe_enter(h);
}

/// The card has settled and a page has painted: the view enters.
fn maybe_enter(h: &Rc<Host>) {
    if !h.show.get() || !h.painted.get() || h.entered.get() || h.closing.get().is_some() {
        return;
    }
    h.entered.set(true);
    let now = now(h);
    go(&h.op, 1.0, island_t(220.0, Ease::Ease), now);
    go(&h.ty, 0.0, island_t(704.0, Ease::Bounce), now);
    go(&h.sc, 1.0, island_t(704.0, Ease::Bounce), now);
    if let Some(web) = h.web.borrow().as_ref() {
        let _ = unsafe { web.ctl.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC) };
    }
    h.animating.set(frame(h));
    reply(&Reply::Shown);
}

fn go(cell: &Cell<Prop>, to: f32, spec: Spec, now: f64) {
    let mut p = cell.get();
    p.set(to, spec, now);
    cell.set(p);
}

/// Applies this frame's opacity and transform (about the view's top centre, so the overshoot stays in the margin).
fn frame(h: &Host) -> bool {
    let now = now(h);
    let scale = h.scale.get();
    let s = h.sc.get().get(now);
    let _ = h.entrance.SetScale(d2d([s, s, 1.0]));
    let _ = h.entrance.SetOffset(d2d([0.0, h.ty.get().get(now) * scale, 0.0]));
    // The clip scales with the view: divided out, the corners stay the card's while it springs in.
    set_radius(h, h.radius.get() * scale / s);
    let _ = h.entrance.SetOpacity(h.op.get().get(now).clamp(0.0, 1.0));
    let still = h.op.get().moving(now) || h.ty.get().moving(now) || h.sc.get().moving(now);
    if !still && h.closing.get().is_some() {
        finish_close(h);
    }
    still
}

fn open_link(h: &Rc<Host>, uri: &str) {
    if h.entered.get() && h.closing.get().is_none() && route(uri, false) == Route::External {
        unsafe {
            let _ = ShellExecuteW(None, w!("open"), &HSTRING::from(uri), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
        }
        // The browser takes focus; nothing to give back.
        h.back.set(0);
        close(h, Why::User);
    }
}

fn fail(h: &Rc<Host>, message: &str) {
    if h.closing.get().is_none() {
        reply(&Reply::Error(message.to_owned()));
        close(h, Why::Error);
    }
}

/// Fades the view out (if it is showing), then hides it and lets WebView2 go. The island hears of a user's close as
/// the fade starts and closes behind it once it is over.
fn close(h: &Rc<Host>, why: Why) {
    if h.closing.get().is_some() {
        return;
    }
    h.closing.set(Some(why));
    if why == Why::User {
        reply(&Reply::Closed);
    }
    if h.entered.get() {
        let now = now(h);
        // Fades while settling back a little, like the island's own views.
        for (cell, to) in [(&h.op, 0.0), (&h.sc, 0.98)] {
            go(cell, to, t(CLOSE_FADE_MS as f32, Ease::Ease), now);
        }
        h.animating.set(frame(h));
    } else {
        finish_close(h);
    }
}

/// Mouse input from anywhere while the card is up. Losing focus alone is not enough: if Windows refused it (the user
/// clicked or typed elsewhere during "Searching…"), a window that never had it can't lose it, and nothing closed.
// shortcut: Windows sends none while an elevated window is in front; there only losing focus closes the search.
fn watch_clicks(h: &Host, on: bool) {
    watch_foreground(on);
    let (flags, target) = if on { (RIDEV_INPUTSINK, h.hwnd) } else { (RIDEV_REMOVE, HWND::default()) };
    // Usage page 1, usage 2: the mouse.
    let mouse = RAWINPUTDEVICE { usUsagePage: 1, usUsage: 2, dwFlags: flags, hwndTarget: target };
    let _ = unsafe { RegisterRawInputDevices(&[mouse], size_of::<RAWINPUTDEVICE>() as u32) };
}

thread_local! {
    static FOREGROUND_HOOK: Cell<Option<windows::Win32::UI::Accessibility::HWINEVENTHOOK>> = const { Cell::new(None) };
}
/// The island's process: its windows coming forward never close the search.
static ISLAND_PID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Another app coming to the front closes the search at once. Windows reports this for every window, elevated ones
/// included, so it also covers clicks on an Administrator window (which raw input never sees) and the case where the
/// search never got focus to lose.
fn watch_foreground(on: bool) {
    use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent};
    let current = FOREGROUND_HOOK.with(Cell::get);
    match (on, current) {
        (true, None) => {
            let hook = unsafe { SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, None, Some(on_foreground), 0, 0, WINEVENT_OUTOFCONTEXT) };
            if !hook.is_invalid() {
                FOREGROUND_HOOK.with(|c| c.set(Some(hook)));
            }
        }
        (false, Some(hook)) => {
            let _ = unsafe { UnhookWinEvent(hook) };
            FOREGROUND_HOOK.with(|c| c.set(None));
        }
        _ => {}
    }
}

unsafe extern "system" fn on_foreground(_: windows::Win32::UI::Accessibility::HWINEVENTHOOK, _: u32, window: HWND, _: i32, _: i32, _: u32, _: u32) {
    let Some(h) = host() else { return };
    if window.is_invalid() || h.pinned.get() || h.closing.get().is_some() || owned_by(window, h.hwnd) {
        return;
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
    if pid == std::process::id() || pid == ISLAND_PID.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    h.back.set(0); // the user chose where focus went
    close(&h, Why::User);
}

/// Whether a raw input message is a mouse button going down.
fn button_down(input: LPARAM) -> bool {
    let mut raw = RAWINPUT::default();
    let mut size = size_of::<RAWINPUT>() as u32;
    let read = unsafe { GetRawInputData(HRAWINPUT(input.0 as *mut _), RID_INPUT, Some((&mut raw as *mut RAWINPUT).cast()), &mut size, size_of::<RAWINPUTHEADER>() as u32) };
    if read == u32::MAX || raw.header.dwType != RIM_TYPEMOUSE.0 {
        return false;
    }
    // Left, right, middle, X1, X2 "down" (RI_MOUSE_BUTTON_*_DOWN).
    unsafe { raw.data.mouse.Anonymous.Anonymous.usButtonFlags & 0x0155 != 0 }
}

/// Whether `p` (screen px) is off the island's card, which is the view's rect (x, y, w, h) plus the even inset around it.
fn off_card(p: (i32, i32), view: (i32, i32, i32, i32), scale: f32) -> bool {
    let (x, y, w, h) = view;
    let i = (LENS_INSET * scale).round() as i32;
    p.0 < x - i || p.0 >= x + w + i || p.1 < y - i || p.1 >= y + h + i
}

/// Whether `window` is the view's or a popup it owns (a menu or list reaching past the card).
fn owned_by(window: HWND, view: HWND) -> bool {
    let mut w = unsafe { GetAncestor(window, GA_ROOT) };
    while !w.is_invalid() {
        if w == view {
            return true;
        }
        w = unsafe { GetWindow(w, GW_OWNER) }.unwrap_or_default();
    }
    false
}

fn on_click_anywhere(h: &Rc<Host>) {
    let mut p = POINT::default();
    if !h.pinned.get() && h.closing.get().is_none()
        && unsafe { GetCursorPos(&mut p) }.is_ok()
        && off_card((p.x, p.y), h.rect.get(), h.scale.get())
        && !owned_by(unsafe { WindowFromPoint(p) }, h.hwnd)
    {
        h.back.set(0); // the click chose where focus goes
        close(h, Why::User);
    }
}

fn finish_close(h: &Host) {
    if h.torn_down.replace(true) {
        return;
    }
    watch_clicks(h, false);
    unsafe {
        // Hand focus back before hiding, or Windows activates whatever window is next.
        let back = HWND(h.back.get() as *mut _);
        if GetForegroundWindow() == h.hwnd && !back.0.is_null() && IsWindow(Some(back)).as_bool() {
            let _ = SetForegroundWindow(back);
        }
        let _ = ShowWindow(h.hwnd, SW_HIDE);
    }
    h.image.borrow_mut().take();
    // Release order: the controller (closes the view), then our references; the environment last, once its browser
    // process has exited (the profile is flushed by then).
    let web = h.web.borrow_mut().take();
    let env = h.env.borrow().clone();
    if let Some(web) = web {
        unsafe {
            let _ = web.comp.SetRootVisualTarget(None::<&IUnknown>);
            let _ = web.ctl.Close();
        }
        drop(web);
    }
    let _ = h.root.Children().and_then(|c| c.RemoveAll());
    match env.and_then(|env| env.cast::<ICoreWebView2Environment5>().ok()) {
        Some(env5) => unsafe {
            let mut token = 0i64;
            let waiting = env5
                .add_BrowserProcessExited(
                    &BrowserProcessExitedEventHandler::create(Box::new(|_, _| {
                        PostQuitMessage(0);
                        Ok(())
                    })),
                    &mut token,
                )
                .is_ok();
            // The environment stays referenced (h.env) until the event: releasing it drops the subscription too.
            drop(env5);
            if waiting {
                SetTimer(Some(h.hwnd), EXIT_TIMER, EXIT_WAIT_MS, None);
            } else {
                PostQuitMessage(0);
            }
        },
        None => unsafe { PostQuitMessage(0) },
    }
}

fn on_cmd(h: &Rc<Host>, cmd: Option<Cmd>) {
    match cmd {
        Some(Cmd::Image { jpeg, rect, scale, radius, back }) => {
            h.rect.set(rect);
            h.scale.set(scale);
            h.radius.set(radius);
            h.back.set(back);
            *h.image.borrow_mut() = Some(jpeg);
            place(h);
            // The card is opening: from here a click outside it closes the search.
            watch_clicks(h, !h.pinned.get());
            if h.web.borrow().is_some() {
                navigate(h);
            }
        }
        Some(Cmd::Show) => on_show(h),
        Some(Cmd::SetPinned(pinned)) => {
            h.pinned.set(pinned);
            if h.rect.get().2 > 0 && h.closing.get().is_none() {
                watch_clicks(h, !pinned);
            }
        }
        Some(Cmd::Close) | None => close(h, Why::Island),
    }
}

/// The message loop: sleeps in `MsgWaitForMultipleObjectsEx`, waking at the next vblank only while the view moves.
fn pump() {
    let Ok(timer) = (unsafe { CreateWaitableTimerExW(None, PCWSTR::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0) }) else { return };
    let mut msg = MSG::default();
    loop {
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            if msg.message == WM_QUIT {
                unsafe {
                    let _ = windows::Win32::Foundation::CloseHandle(timer);
                }
                return;
            }
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        let animating = host().is_some_and(|h| {
            let still = h.animating.get() && !h.torn_down.get() && frame(&h);
            h.animating.set(still);
            still
        });
        let handles: &[HANDLE] = if animating {
            let (ms, _) = super::next_vblank_ms();
            let due = -((ms.max(0.0)) * 10_000.0) as i64;
            if unsafe { SetWaitableTimer(timer, &due, 0, None, None, false) }.is_ok() { std::slice::from_ref(&timer) } else { &[] }
        } else {
            &[]
        };
        unsafe {
            MsgWaitForMultipleObjectsEx(Some(handles), INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        }
    }
}

/// A window point in the view's coordinates.
fn point(h: &Host, lp: LPARAM) -> POINT {
    let m = margin(h);
    POINT { x: (lp.0 as i16) as i32 - m, y: ((lp.0 >> 16) as i16) as i32 - m }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(h) = host() else { return unsafe { DefWindowProcW(hwnd, msg, wp, lp) } };
    let send = |kind: u32, data: u32, p: POINT| {
        // Cloned out: WebView2 may re-enter this window synchronously, and a held borrow would then panic.
        let comp = h.web.borrow().as_ref().map(|w| w.comp.clone());
        if let Some(comp) = comp {
            let keys = COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS((wp.0 & 0xffff) as i32);
            let _ = unsafe { comp.SendMouseInput(COREWEBVIEW2_MOUSE_EVENT_KIND(kind as i32), keys, data, p) };
        }
    };
    match msg {
        WM_CMD => {
            while let Some(cmd) = QUEUE.lock().ok().and_then(|mut q| q.pop_front()) {
                on_cmd(&h, cmd);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if !h.tracking.replace(true) {
                let mut track = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                let _ = unsafe { TrackMouseEvent(&mut track) };
            }
            send(msg, 0, point(&h, lp));
            LRESULT(0)
        }
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_LBUTTONDBLCLK | WM_RBUTTONDBLCLK | WM_MBUTTONDBLCLK => {
            unsafe { SetCapture(hwnd) };
            send(msg, 0, point(&h, lp));
            LRESULT(0)
        }
        WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP => {
            let _ = unsafe { ReleaseCapture() };
            send(msg, 0, point(&h, lp));
            LRESULT(0)
        }
        WM_XBUTTONDOWN | WM_XBUTTONUP | WM_XBUTTONDBLCLK => {
            send(msg, ((wp.0 >> 16) & 0xffff) as u32, point(&h, lp));
            LRESULT(1)
        }
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
            // Wheel points are in screen coordinates.
            let mut p = POINT { x: (lp.0 as i16) as i32, y: ((lp.0 >> 16) as i16) as i32 };
            let _ = unsafe { windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut p) };
            let m = margin(&h);
            send(msg, ((wp.0 >> 16) & 0xffff) as i16 as i32 as u32, POINT { x: p.x - m, y: p.y - m });
            LRESULT(0)
        }
        0x02A3 => {
            // WM_MOUSELEAVE
            h.tracking.set(false);
            send(msg, 0, POINT::default());
            LRESULT(0)
        }
        WM_SETCURSOR if (lp.0 & 0xffff) as u32 == HTCLIENT => {
            let cursor = h.cursor.get();
            if !cursor.is_invalid() {
                unsafe { SetCursor(Some(cursor)) };
                return LRESULT(1);
            }
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        WM_INPUT => {
            if button_down(lp) {
                on_click_anywhere(&h);
            }
            // The system frees the input there.
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        WM_KEYDOWN if wp.0 as u16 == VK_ESCAPE.0 => {
            close(&h, Why::User);
            LRESULT(0)
        }
        WM_ACTIVATE if (wp.0 & 0xffff) as u32 == WA_INACTIVE => {
            // A click outside (or another app taking focus): the island's closing motion follows.
            if h.show.get() && !h.pinned.get() {
                h.back.set(0);
                close(&h, Why::User);
            }
            LRESULT(0)
        }
        WM_TIMER if wp.0 == EXIT_TIMER => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_clicks_off_the_card_close_it() {
        // At 150 %, the even rim around the results is LENS_INSET (EDGE × ZOOM) on every side.
        let view = (100, 50, 400, 300);
        let i = (LENS_INSET * 1.5).round() as i32;
        for inside in [(100, 50), (100 - i, 50 - i), (499 + i, 349 + i)] {
            assert!(!off_card(inside, view, 1.5), "{inside:?}");
        }
        for outside in [(99 - i, 100), (100, 49 - i), (500 + i, 100), (100, 350 + i), (-900, 10)] {
            assert!(off_card(outside, view, 1.5), "{outside:?}");
        }
    }

    #[test]
    fn lens_results_and_consent_stay_in_the_view() {
        assert_eq!(route("https://www.google.com/search?vsrid=abc&udm=26&lns_mode=un", false), Route::InView);
        assert_eq!(route("https://www.google.ro/search?q=x", false), Route::InView);
        assert_eq!(route("https://consent.google.com/m?continue=https://lens.google.com/v3/upload", false), Route::InView);
        assert_eq!(route("https://consent.google.com/save", false), Route::InView);
        assert_eq!(route("https://lens.google.com/search?p=1", false), Route::InView);
        assert_eq!(route("about:blank", false), Route::InView);
    }

    #[test]
    fn our_upload_stays_and_a_bare_upload_is_reposted() {
        assert_eq!(route("https://lens.google.com/v3/upload?ep=gsbubb&st=1", true), Route::InView);
        assert_eq!(route("https://lens.google.com/v3/upload?hl=en&re=df", false), Route::Repost);
    }

    #[test]
    fn unusual_traffic_check_stays_in_view() {
        assert_eq!(route("https://www.google.com/sorry/index?continue=x", false), Route::InView);
    }

    #[test]
    fn links_open_outside() {
        assert_eq!(route("https://example.com/product?id=1", false), Route::External);
        assert_eq!(route("https://www.google.com/url?q=https://example.com", false), Route::External);
        assert_eq!(route("https://www.google.com/imgres?imgurl=x", false), Route::External);
        assert_eq!(route("https://accounts.google.com/ServiceLogin", false), Route::External);
        assert_eq!(route("https://policies.google.com/privacy", false), Route::External);
        assert_eq!(route("http://google.com.evil.example/search", false), Route::External);
        assert_eq!(route("https://www.google.evil.com/search", false), Route::External);
        assert_eq!(route("https://user@www.google.com.evil.io/search", false), Route::External);
        assert_eq!(route("https://www.google.abc.com/search?q=x", false), Route::External);
        assert_eq!(route("https://www.google.co.evil.com/search", false), Route::External);
        assert_eq!(route("http://www.google.com/search?q=x", false), Route::External);
    }

    #[test]
    fn other_schemes_are_never_opened() {
        assert_eq!(route("ms-settings:privacy", false), Route::Blocked);
        assert_eq!(route("file:///C:/Windows/notepad.exe", false), Route::Blocked);
        assert_eq!(route("javascript:alert(1)", false), Route::Blocked);
        assert_eq!(route("intent://x#Intent;end", false), Route::Blocked);
    }

    #[test]
    fn google_hosts_cover_country_domains_only() {
        assert_eq!(google_sub("www.google.co.uk"), Some("www"));
        assert_eq!(google_sub("google.com"), Some(""));
        assert_eq!(google_sub("lens.google.com"), Some("lens"));
        assert_eq!(google_sub("google.example.org"), None);
        assert_eq!(google_sub("a.b.google.com"), None);
        assert_eq!(google_sub("notgoogle.com"), None);
        assert_eq!(google_sub("www.google.com.au"), Some("www"));
        assert_eq!(google_sub("www.google.abc.com"), None);
        assert_eq!(google_sub("www.google.c0.uk"), None);
    }

    #[test]
    fn multipart_wraps_the_image_in_one_encoded_image_part() {
        let body = multipart(&[0xff, 0xd8, 0xff, 0xd9], "B");
        let text = String::from_utf8_lossy(&body);
        assert!(text.starts_with("--B\r\nContent-Disposition: form-data; name=\"encoded_image\"; filename=\"region.jpg\"\r\nContent-Type: image/jpeg\r\n\r\n"));
        assert!(body.ends_with(b"\xff\xd8\xff\xd9\r\n--B--\r\n"));
    }
}

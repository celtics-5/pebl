//! Drawing: one DirectComposition surface the size of the window, painted with Direct2D. Only the rectangles that changed
//! are repainted (DComp keeps the rest), and nothing is painted while nothing moves.

use windows::{
    Win32::{
        Foundation::{HMODULE, HWND, POINT, RECT},
        Graphics::{
            Direct2D::{Common::*, *},
            Direct3D::D3D_DRIVER_TYPE_HARDWARE,
            Direct3D::D3D_DRIVER_TYPE_WARP,
            Direct3D11::{D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_PREVENT_INTERNAL_THREADING_OPTIMIZATIONS, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device, ID3D11Multithread},
            DirectComposition::*,
            DirectWrite::*,
            Dxgi::{Common::*, DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET, IDXGIDevice, IDXGIDevice3},
        },
    },
    core::{Interface, Result, w},
};

// Scoped foreground treatment; settings and other windows retain their original rendering.
thread_local! { static READABILITY: std::cell::Cell<(f32, f32)> = const { std::cell::Cell::new((0.0, 1.0)) }; }
pub struct Readability((f32, f32));
impl Readability {
    pub fn new(tint: f32, scale: f32) -> Self {
        Self(READABILITY.with(|slot| slot.replace((readability_strength(tint), 1.0 / scale.max(0.1)))))
    }
}
impl Drop for Readability { fn drop(&mut self) { READABILITY.with(|slot| slot.set(self.0)); } }
pub fn readability_strength(tint: f32) -> f32 { (1.0 - tint.clamp(0.0, 1.0)).powi(2) }
pub fn foreground_pixel() -> f32 { READABILITY.with(|slot| slot.get().1) }

/// A glyph-only shadow, with the exact original brush/transform restored. No extra surface or blur pass.
pub fn foreground(dc: &ID2D1DeviceContext, brush: &ID2D1SolidColorBrush, mut draw: impl FnMut()) {
    let (strength, pixel) = READABILITY.with(|slot| slot.get());
    if strength < 0.01 { draw(); return; }
    // SAFETY: context and brush are live on this rendering thread; the callback only draws foreground ink.
    unsafe {
        let color = brush.GetColor();
        if color.a <= 0.0 { return; }
        let transform = Gfx::base(dc);
        let mut shadow = transform; shadow.M31 += 0.25 * pixel; shadow.M32 += 0.9 * pixel;
        dc.SetTransform(&d2d(shadow)); brush.SetColor(&rgb(0, color.a * 0.55 * strength)); draw();
        dc.SetTransform(&d2d(transform));
        let mut ink = color;
        // Lift secondary neutral text gently, preserving accents and disabled-state alpha.
        if (color.r - color.g).abs() < 0.01 && (color.g - color.b).abs() < 0.01 && color.r >= 0.35 {
            let lift = (0.9 - color.r).max(0.0) * 0.65 * strength;
            ink.r += lift; ink.g += lift; ink.b += lift;
        }
        brush.SetColor(&ink); draw(); brush.SetColor(&color);
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Rect { x, y, w, h }
    }
    pub fn union(self, o: Rect) -> Rect {
        if self.w <= 0.0 || self.h <= 0.0 {
            return o;
        }
        if o.w <= 0.0 || o.h <= 0.0 {
            return self;
        }
        let (x0, y0) = (self.x.min(o.x), self.y.min(o.y));
        let (x1, y1) = ((self.x + self.w).max(o.x + o.w), (self.y + self.h).max(o.y + o.h));
        Rect::new(x0, y0, x1 - x0, y1 - y0)
    }
    pub fn inflate(self, d: f32) -> Rect {
        Rect::new(self.x - d, self.y - d, self.w + 2.0 * d, self.h + 2.0 * d)
    }
    pub fn contains(self, x: f32, y: f32) -> bool {
        x >= self.x && x <= self.x + self.w && y >= self.y && y <= self.y + self.h
    }
    pub fn intersects(self, o: Rect) -> bool {
        self.x < o.x + o.w && o.x < self.x + self.w && self.y < o.y + o.h && o.y < self.y + self.h
    }
}

pub fn color(r: f32, g: f32, b: f32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r, g, b, a }
}
/// `#rrggbb` (0-255 channels) with alpha.
pub fn rgb(hex: u32, a: f32) -> D2D1_COLOR_F {
    color(((hex >> 16) & 255) as f32 / 255.0, ((hex >> 8) & 255) as f32 / 255.0, (hex & 255) as f32 / 255.0, a)
}

/// The device-level objects, created once per process and shared by every window (island, settings, screenshot
/// overlay): a new D3D device per window cost ~30 MB of driver memory and ~14 threads, and they were never given back.
struct Shared {
    factory: ID2D1Factory1,
    dwrite: IDWriteFactory6,
    /// Replaced after a device loss (everything else here is device-independent and survives it).
    dev: std::sync::Mutex<(ID3D11Device, ID2D1Device)>,
    round: ID2D1StrokeStyle,
    text_params: Option<IDWriteRenderingParams>,
}

// SAFETY: the D2D factory is multi-threaded (it serializes every call, including its use of the D3D device), the D3D
// device is multithread-protected (DComp's own copies are serialized too), and DirectWrite's shared factory is free-threaded.
unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}

static SHARED: std::sync::OnceLock<Shared> = std::sync::OnceLock::new();

impl Shared {
    fn get() -> Result<&'static Shared> {
        if let Some(shared) = SHARED.get() {
            return Ok(shared);
        }
        let shared = Shared::new()?; // two windows racing on the first use: one copy is dropped
        Ok(SHARED.get_or_init(|| shared))
    }

    fn reset(&self) -> Result<()> {
        *self.dev.lock().unwrap() = device(&self.factory)?;
        GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }

    fn new() -> Result<Shared> {
        unsafe {
            let factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_MULTI_THREADED, Some(&D2D1_FACTORY_OPTIONS::default()))?;
            let dev = device(&factory)?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let round = factory.CreateStrokeStyle(
                &D2D1_STROKE_STYLE_PROPERTIES1 {
                    startCap: D2D1_CAP_STYLE_ROUND,
                    endCap: D2D1_CAP_STYLE_ROUND,
                    dashCap: D2D1_CAP_STYLE_ROUND,
                    lineJoin: D2D1_LINE_JOIN_ROUND,
                    miterLimit: 10.0,
                    dashStyle: D2D1_DASH_STYLE_SOLID,
                    dashOffset: 0.0,
                    transformType: D2D1_STROKE_TRANSFORM_TYPE_NORMAL,
                },
                None,
            )?;
            Ok(Shared { text_params: text_params(&dwrite), dwrite: dwrite.cast()?, dev: dev.into(), round: round.cast()?, factory })
        }
    }
}

/// Bumped whenever the shared device is replaced; a window built on an older one rebuilds itself.
static GEN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// The device was removed or reset (driver update, TDR, RDP switch): the device-bound objects must be recreated.
pub fn is_lost(e: &windows::core::Error) -> bool {
    // (D2DERR_RECREATE_TARGET is the last one.)
    [DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET, DXGI_ERROR_DEVICE_HUNG, windows::core::HRESULT(0x8899000Cu32 as i32)].contains(&e.code())
}

fn device(factory: &ID2D1Factory1) -> Result<(ID3D11Device, ID2D1Device)> {
    unsafe {
        let mut d3d = None;
        // No driver worker threads: this tiny workload gains nothing from them (measured: ~3-7 MB less private memory).
        let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_PREVENT_INTERNAL_THREADING_OPTIMIZATIONS;
        if D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, HMODULE::default(), flags, None, D3D11_SDK_VERSION, Some(&mut d3d), None, None).is_err() {
            D3D11CreateDevice(None, D3D_DRIVER_TYPE_WARP, HMODULE::default(), flags, None, D3D11_SDK_VERSION, Some(&mut d3d), None, None)?;
        }
        let d3d: ID3D11Device = d3d.unwrap();
        let _ = d3d.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
        let d2d = factory.CreateDevice(&d3d.cast::<IDXGIDevice>()?)?;
        Ok((d3d, d2d))
    }
}

/// One window's drawing: its own DComp device and visuals on top of the shared device.
pub struct Gfx {
    pub factory: ID2D1Factory1,
    pub dwrite: IDWriteFactory6,
    pub dcomp: IDCompositionDesktopDevice,
    _target: Option<IDCompositionTarget>,
    /// The shared device this window was built on (see `GEN`).
    epoch: u32,
    visual: IDCompositionVisual3,
    /// The last `set_root` arguments, to skip DComp calls when unchanged.
    root: std::cell::Cell<[f32; 8]>,
    /// Child of the root visual scaled to DIPs; layers above the main surface (the title) live under it.
    pub dip: IDCompositionVisual2,
    surface: Option<IDCompositionSurface>,
    /// A new surface's first `BeginDraw` must cover all of it (DComp rejects a partial one with E_INVALIDARG).
    fresh: std::cell::Cell<bool>,
    /// Surface size in physical pixels, and DIPs-to-pixels scale.
    pub px: (u32, u32),
    pub scale: f32,
    pub round: ID2D1StrokeStyle,
    pub glass: std::cell::RefCell<Option<super::glass::LiveGlass>>,
    pub region: std::cell::RefCell<super::pin_region::Region>,
    /// One solid-colour brush reused by every paint (callers SetColor).
    brush: std::cell::RefCell<Option<ID2D1SolidColorBrush>>,
    /// Text gamma/contrast tuned to Chromium's (Skia) grayscale text.
    pub text_params: Option<IDWriteRenderingParams>,
}

/// Detaches the content and commits before the window's objects go: the surface's memory (a full-screen one for the
/// screenshot overlay) belongs to the shared device and is only given back once DComp stops referencing it.
impl Drop for Gfx {
    fn drop(&mut self) {
        self.detach();
        self.surface = None;
    }
}

impl Gfx {
    pub fn new(hwnd: HWND) -> Result<Gfx> {
        let shared = Shared::get()?;
        unsafe {
            let d2d = shared.dev.lock().unwrap().1.clone();
            let dcomp: IDCompositionDesktopDevice = DCompositionCreateDevice2(&d2d)?;
            let target = dcomp.CreateTargetForHwnd(hwnd, true)?;
            let visual: IDCompositionVisual3 = dcomp.CreateVisual()?.cast()?;
            target.SetRoot(&visual)?;
            let dip = dcomp.CreateVisual()?;
            visual.AddVisual(&dip, true, None)?;
            Ok(Gfx {
                factory: shared.factory.clone(),
                dwrite: shared.dwrite.clone(),
                dcomp,
                _target: Some(target),
                epoch: GEN.load(std::sync::atomic::Ordering::Relaxed),
                visual,
                root: std::cell::Cell::new([f32::NAN; 8]),
                dip,
                surface: None,
                fresh: std::cell::Cell::new(false),
                px: (0, 0),
                scale: 1.0,
                round: shared.round.clone(),
                brush: Default::default(),
                glass: Default::default(),
                region: Default::default(),
                text_params: shared.text_params.clone(),
            })
        }
    }

    fn detach(&mut self) {
        unsafe {
            let _ = self.visual.SetContent(None);
            if let Some(target) = self._target.take() {
                let _ = target.SetRoot(None);
            }
            let _ = self.dcomp.Commit();
            let _ = self.dcomp.WaitForCommitCompletion();
        }
    }

    /// After a device loss: rebuilds this window on a new device (replacing the shared one if nobody has yet), keeping its
    /// glass and region and its surface size. The caller recreates whatever it built on the old one.
    pub fn recover(&mut self, hwnd: HWND) -> Result<()> {
        if self.epoch == GEN.load(std::sync::atomic::Ordering::Relaxed) {
            Shared::get()?.reset()?;
        }
        self.detach(); // the window takes one target
        let mut new = Gfx::new(hwnd)?;
        new.glass = std::mem::take(&mut self.glass);
        new.region = std::mem::take(&mut self.region);
        new.resize(self.px, self.scale)?;
        *self = new;
        Ok(())
    }

    /// While hidden: gives back the surface and the driver's spare memory (`resize` makes the surface again).
    pub fn release(&mut self) {
        unsafe {
            let _ = self.visual.SetContent(None);
            let _ = self.dcomp.Commit();
            let _ = self.dcomp.WaitForCommitCompletion();
        }
        self.surface = None;
        *self.brush.borrow_mut() = None;
        if let Ok(d) = Shared::get().and_then(|s| s.dev.lock().unwrap().0.cast::<IDXGIDevice3>()) {
            unsafe { d.Trim() };
        }
    }

    pub fn enable_glass(&self, hwnd: HWND) -> Result<()> {
        *self.glass.borrow_mut() = Some(super::glass::LiveGlass::new(hwnd)?);
        Ok(())
    }

    pub fn has_glass(&self) -> bool { self.glass.borrow().is_some() }

    /// (Re)creates the surface for a new window size or DPI. The next draw must cover everything.
    pub fn resize(&mut self, px: (u32, u32), scale: f32) -> Result<()> {
        if self.surface.is_some() && self.px == px {
            // Same pixels, new scale (a full-desktop overlay crossing monitors): keep the surface, only rescale.
            if self.scale != scale {
                unsafe { self.dip.SetTransform2(&d2d(scale_at(scale, scale, 0.0, 0.0)))? };
                self.scale = scale;
            }
            return Ok(());
        }
        unsafe {
            let surface = self.dcomp.CreateSurface(px.0.max(1), px.1.max(1), DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_ALPHA_MODE_PREMULTIPLIED)?;
            self.visual.SetContent(&surface)?;
            self.dip.SetTransform2(&d2d(scale_at(scale, scale, 0.0, 0.0)))?;
            self.surface = Some(surface);
            self.fresh.set(true);
        }
        self.px = px;
        self.scale = scale;
        Ok(())
    }

    /// Repaints `dirty` (DIPs): clears it and calls `paint` with a context whose coordinates are DIPs of the window.
    pub fn draw(&self, dirty: Rect, paint: impl FnOnce(&ID2D1DeviceContext)) -> Result<()> {
        let Some(surface) = &self.surface else { return Ok(()) };
        let s = self.scale;
        // Whole pixels, inside the surface.
        let left = ((dirty.x * s).floor() as i32).clamp(0, self.px.0 as i32);
        let top = ((dirty.y * s).floor() as i32).clamp(0, self.px.1 as i32);
        let right = (((dirty.x + dirty.w) * s).ceil() as i32).clamp(0, self.px.0 as i32);
        let bottom = (((dirty.y + dirty.h) * s).ceil() as i32).clamp(0, self.px.1 as i32);
        if right <= left || bottom <= top {
            return Ok(());
        }
        let (left, top, right, bottom) = if self.fresh.replace(false) { (0, 0, self.px.0 as i32, self.px.1 as i32) } else { (left, top, right, bottom) };
        let rect = RECT { left, top, right, bottom };
        unsafe {
            let mut offset = POINT::default();
            let dc: ID2D1DeviceContext = surface.BeginDraw(Some(&rect), &mut offset)?;
            dc.SetDpi(96.0 * s, 96.0 * s);
            dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            if let Some(params) = &self.text_params {
                dc.SetTextRenderingParams(params);
            }
            dc.SetTransform(&d2d(translate((offset.x - left) as f32 / s, (offset.y - top) as f32 / s)));
            let clip = D2D_RECT_F { left: left as f32 / s, top: top as f32 / s, right: right as f32 / s, bottom: bottom as f32 / s };
            dc.PushAxisAlignedClip(&clip, D2D1_ANTIALIAS_MODE_ALIASED);
            dc.Clear(Some(&color(0.0, 0.0, 0.0, 0.0)));
            paint(&dc);
            dc.PopAxisAlignedClip();
            surface.EndDraw()?;
            self.dcomp.Commit()?;
        }
        Ok(())
    }

    /// The shared solid brush (created on first use; its colour is whatever the last caller set).
    pub fn solid(&self, dc: &ID2D1DeviceContext) -> Option<ID2D1SolidColorBrush> {
        let mut slot = self.brush.borrow_mut();
        if slot.is_none() {
            *slot = unsafe { dc.CreateSolidColorBrush(&color(0.0, 0.0, 0.0, 1.0), None) }.ok();
        }
        slot.clone()
    }

    /// Opacity and transform (window DIPs) of everything drawn in the window (the island's `data-away` drift).
    pub fn set_root(&self, opacity: f32, m: Matrix3x2) -> Result<()> {
        let s = self.scale;
        if self.root.replace([opacity, m.M11, m.M12, m.M21, m.M22, m.M31, m.M32, s]) == [opacity, m.M11, m.M12, m.M21, m.M22, m.M31, m.M32, s] {
            return Ok(());
        }
        let px = mul(mul(scale_at(1.0 / s, 1.0 / s, 0.0, 0.0), m), scale_at(s, s, 0.0, 0.0));
        unsafe {
            // (Visual3's own SetTransform2 takes a 4x4 matrix; the 2D one lives on the base interface.)
            let base: &IDCompositionVisual2 = &self.visual;
            base.SetTransform2(&d2d(px))?;
            self.visual.SetOpacity2(opacity.clamp(0.0, 1.0))
        }
    }

    pub fn commit(&self) -> Result<()> {
        unsafe { self.dcomp.Commit() }
    }

    /// The translation the current draw started with (paint code composes its own transforms on top of it).
    pub fn base(dc: &ID2D1DeviceContext) -> Matrix3x2 {
        let mut m = Default::default();
        unsafe { dc.GetTransform(&mut m) };
        from_d2d(&m)
    }
}

/// Rendering parameters for text. Calibrated against the reference screenshots: Skia boosts light-on-dark text, and
/// DirectWrite's maximum gamma (2.2, natural symmetric) matches its 15 px text exactly and its 11 px text within ~8 % ink.
/// (gamma 2.2, contrast 0.5, grayscale contrast 1.0, rendering mode 5 = natural symmetric.)
fn text_params(dwrite: &IDWriteFactory) -> Option<IDWriteRenderingParams> {
    let f1: IDWriteFactory1 = dwrite.cast().ok()?;
    unsafe { f1.CreateCustomRenderingParams(2.2, 0.5, 1.0, 0.0, DWRITE_PIXEL_GEOMETRY_FLAT, DWRITE_RENDERING_MODE(5)) }.ok().and_then(|p| p.cast().ok())
}
pub fn mul(a: Matrix3x2, b: Matrix3x2) -> Matrix3x2 {
    // Row-vector convention (D2D): apply `a` first, then `b`.
    Matrix3x2 {
        M11: a.M11 * b.M11 + a.M12 * b.M21,
        M12: a.M11 * b.M12 + a.M12 * b.M22,
        M21: a.M21 * b.M11 + a.M22 * b.M21,
        M22: a.M21 * b.M12 + a.M22 * b.M22,
        M31: a.M31 * b.M11 + a.M32 * b.M21 + b.M31,
        M32: a.M31 * b.M12 + a.M32 * b.M22 + b.M32,
    }
}
pub fn translate(x: f32, y: f32) -> Matrix3x2 {
    Matrix3x2 { M11: 1.0, M12: 0.0, M21: 0.0, M22: 1.0, M31: x, M32: y }
}

/// Direct2D's matrix and point types live in windows-numerics, which this crate does not depend on directly (no new
/// crates), so they cannot be named here. These mirror their layout; d2d converts to whatever the call expects.
#[repr(C)]
#[allow(non_snake_case)] // same field names as the Direct2D type
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Matrix3x2 {
    pub M11: f32,
    pub M12: f32,
    pub M21: f32,
    pub M22: f32,
    pub M31: f32,
    pub M32: f32,
}
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Pt {
    pub x: f32,
    pub y: f32,
}
/// Bit copy into the same-layout windows-numerics type the API takes (sizes checked; both are plain f32 structs).
pub fn d2d<S: Copy, T>(value: S) -> T {
    assert_eq!(size_of::<S>(), size_of::<T>());
    unsafe { std::mem::transmute_copy(&value) }
}
fn from_d2d<S, T: Copy>(value: &S) -> T {
    assert_eq!(size_of::<S>(), size_of::<T>());
    unsafe { std::mem::transmute_copy(value) }
}
pub fn scale_at(sx: f32, sy: f32, cx: f32, cy: f32) -> Matrix3x2 {
    Matrix3x2 { M11: sx, M12: 0.0, M21: 0.0, M22: sy, M31: cx - sx * cx, M32: cy - sy * cy }
}

// ---------------------------------------------------------------- text

/// The text greys, shared by the island and the settings window: primary, secondary, tertiary.
pub const T1: u32 = 0xf3f3f3;
pub const T2: u32 = 0xc8c8c8;
pub const T3: u32 = 0x9e9e9e;

/// Every outline icon's stroke as drawn, in DIPs: one weight for small icons, one for large.
pub fn icon_stroke(size: f32) -> f32 {
    if size <= 16.0 { 1.25 } else { 1.5 }
}

/// A text style: Segoe UI at a size/weight, with the line box and baseline placed the way Blink does.
pub struct Font {
    pub format: IDWriteTextFormat,
    pub size: f32,
    pub line: f32,
    pub tabular: bool,
    /// CSS letter-spacing in px.
    pub spacing: f32,
    /// How far below the top of the line box capitals (and flat-topped digits) start.
    pub cap_top: f32,
    /// Height of capitals (and flat-topped digits).
    pub cap_h: f32,
}

/// Ascent, descent and cap height of Segoe UI per em, from DirectWrite.
fn font_metrics(dwrite: &IDWriteFactory6) -> (f32, f32, f32) {
    static METRICS: std::sync::OnceLock<(f32, f32, f32)> = std::sync::OnceLock::new();
    *METRICS.get_or_init(|| unsafe {
        let mut collection = None;
        if dwrite.cast::<IDWriteFactory>().is_ok_and(|f| f.GetSystemFontCollection(&mut collection, false).is_ok())
            && let Some(collection) = collection
        {
            let (mut index, mut exists) = (0u32, windows::core::BOOL(0));
            if collection.FindFamilyName(w!("Segoe UI"), &mut index, &mut exists).is_ok()
                && exists.as_bool()
                && let Ok(family) = collection.GetFontFamily(index)
                && let Ok(font) = family.GetFirstMatchingFont(DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL)
            {
                let mut m = DWRITE_FONT_METRICS::default();
                font.GetMetrics(&mut m);
                let em = m.designUnitsPerEm as f32;
                return (m.ascent as f32 / em, m.descent as f32 / em, m.capHeight as f32 / em);
            }
        }
        (1.0, 0.25, 0.7)
    })
}

impl Font {
    pub fn new(dwrite: &IDWriteFactory6, size: f32, weight: f32, line: f32, tabular: bool, spacing: f32) -> Result<Font> {
        let (ascent, descent, cap) = font_metrics(dwrite);
        unsafe {
            // Windows 11's Segoe UI Variable at its optical size: Display cut for large text, Text cut below (same vertical
            // metrics as Segoe UI; missing on Windows 10, where DirectWrite falls back to Segoe UI). Weights go to
            // DirectWrite's own matching.
            let family = if size >= 20.0 { w!("Segoe UI Variable Display") } else { w!("Segoe UI Variable Text") };
            let format = dwrite.cast::<IDWriteFactory>()?.CreateTextFormat(family, None, DWRITE_FONT_WEIGHT(weight as i32), DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!("en-us"))?;
            format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            // The exact weight, on the variable font's weight axis: matching alone has no Medium and draws 500 as Semibold.
            // Windows 10's Segoe UI has no axis and keeps the matched weight.
            if let Ok(f) = format.cast::<IDWriteTextFormat3>() {
                f.SetFontAxisValues(&[DWRITE_FONT_AXIS_VALUE { axisTag: DWRITE_FONT_AXIS_TAG_WEIGHT, value: weight }])?;
            }
            // Blink: ascent and descent rounded to whole pixels, the leading split evenly above and below.
            let (asc, desc) = ((ascent * size).round(), (descent * size).round());
            let baseline = (line - (asc + desc)) / 2.0 + asc;
            format.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, line, baseline)?;
            Ok(Font { format, size, line, tabular, spacing, cap_top: baseline - cap * size, cap_h: cap * size })
        }
    }

    /// Lays `t` out again only when its text changed; true if it did.
    pub fn relayout(&self, dwrite: &IDWriteFactory6, t: &mut Text, text: &str) -> bool {
        if t.text != text && let Ok(next) = self.layout(dwrite, text) { *t = next; return true; }
        false
    }

    pub fn layout(&self, dwrite: &IDWriteFactory6, text: &str) -> Result<Text> {
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let layout = dwrite.CreateTextLayout(&wide, &self.format, 100_000.0, self.line)?;
            let range = DWRITE_TEXT_RANGE { startPosition: 0, length: wide.len() as u32 };
            if self.tabular {
                let typography = dwrite.CreateTypography()?;
                typography.AddFontFeature(DWRITE_FONT_FEATURE { nameTag: DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES, parameter: 1 })?;
                layout.SetTypography(&typography, range)?;
            }
            if self.spacing != 0.0 {
                layout.cast::<IDWriteTextLayout1>()?.SetCharacterSpacing(0.0, self.spacing, 0.0, range)?;
            }
            let mut metrics = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut metrics)?;
            Ok(Text { layout, width: metrics.widthIncludingTrailingWhitespace, text: text.to_owned(), baseline: self.cap_top + self.cap_h })
        }
    }
}

/// A laid-out single line of text.
pub struct Text {
    pub layout: IDWriteTextLayout,
    pub width: f32,
    pub text: String,
    /// From the layout's top to its baseline (DIPs): the line Direct2D snaps to device pixels.
    pub baseline: f32,
}

impl Text {
    /// X offset of the end of character `index` (for aligning to a digit).
    pub fn caret_x(&self, index: u32) -> f32 {
        let (mut x, mut y) = (0.0f32, 0.0f32);
        let mut m = DWRITE_HIT_TEST_METRICS::default();
        unsafe {
            let _ = self.layout.HitTestTextPosition(index, true, &mut x, &mut y, &mut m);
        }
        x
    }

    /// Snapped by us (baseline on a device pixel); Direct2D's own snapping is off, because under the zoomed DPI it
    /// rounded differently as DComp's atlas offset changed, so text shimmered a pixel between frames.
    pub fn draw(&self, dc: &ID2D1DeviceContext, brush: &ID2D1SolidColorBrush, x: f32, y: f32) {
        let (x, y) = snap_to_pixel(dc, x, y, self.baseline);
        foreground(dc, brush, || unsafe { dc.DrawTextLayout(d2d(Pt { x, y }), &self.layout, brush, D2D1_DRAW_TEXT_OPTIONS_NO_SNAP) });
    }
}

/// Moves a text origin so it lands on a whole device pixel under the current (scale + translate) transform. Under the
/// enlarged card's zoom, origins otherwise fall between pixels and glyph edges smear across two of them.
/// `baseline`: snapped instead of the layout's top, since Direct2D rounds the baseline itself; aligned to a whole pixel
/// that rounding has nothing left to decide.
fn snap_to_pixel(dc: &ID2D1DeviceContext, x: f32, y: f32, baseline: f32) -> (f32, f32) {
    unsafe {
        let m = Gfx::base(dc);
        if m.M12 != 0.0 || m.M21 != 0.0 || m.M11 == 0.0 || m.M22 == 0.0 {
            return (x, y);
        }
        let (mut dx, mut dy) = (96.0f32, 96.0f32);
        dc.GetDpi(&mut dx, &mut dy);
        let (kx, ky) = (dx / 96.0, dy / 96.0);
        // In f64 with a tiny bias: an origin that lands exactly between two pixels must round the same way every frame.
        // (The surface's place in DComp's atlas, part of the translation, changes from frame to frame; in f32 its
        // rounding error flipped such origins up and down a pixel on alternate frames, a constant shimmer.)
        let snap = |v: f32, scale: f32, offset: f32, k: f32| -> f32 {
            let device = (v as f64 * scale as f64 + offset as f64) * k as f64;
            // A hair past the pixel boundary: the glyph rasterizer quantizes positions, and DComp's atlas offset reaches it
            // through the raised DPI as a fraction (offset / zoom) that is off by ~1e-5 either way, which at an exact boundary
            // drew the text a pixel apart on alternate frames.
            let whole = ((device + 1e-3).round() + 0.02) / k as f64;
            ((whole - offset as f64) / scale as f64) as f32
        };
        (snap(x, m.M11, m.M31, kx), snap(y + baseline, m.M22, m.M32, ky) - baseline)
    }
}

// ---------------------------------------------------------------- SVG paths

/// Builds a D2D geometry from SVG path data (M L H V C S Q T A Z, absolute and relative), as used by the icons.
pub fn svg_path(factory: &ID2D1Factory1, d: &str) -> Result<ID2D1PathGeometry1> {
    unsafe {
        let geometry = factory.CreatePathGeometry()?;
        let sink = geometry.Open()?;
        sink.SetFillMode(D2D1_FILL_MODE_WINDING);
        let mut p = Parser { s: d.as_bytes(), i: 0 };
        let (mut cx, mut cy, mut sx, mut sy) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
        let (mut lcx, mut lcy) = (0.0f32, 0.0f32); // last control point (for S/T)
        let mut open = false;
        let mut cmd = b'M';
        let mut prev = b' ';
        let pt = |x: f32, y: f32| d2d(Pt { x, y });
        while let Some(c) = p.next_cmd(cmd) {
            cmd = c;
            let rel = c.is_ascii_lowercase();
            let (ox, oy) = if rel { (cx, cy) } else { (0.0, 0.0) };
            // A drawing command right after Z starts a new subpath at the closed one's start point.
            if !open && !matches!(c.to_ascii_uppercase(), b'M' | b'Z') {
                sink.BeginFigure(pt(cx, cy), D2D1_FIGURE_BEGIN_FILLED);
                open = true;
            }
            match c.to_ascii_uppercase() {
                b'M' => {
                    if open {
                        sink.EndFigure(D2D1_FIGURE_END_OPEN);
                    }
                    let (x, y) = (p.num() + ox, p.num() + oy);
                    sink.BeginFigure(pt(x, y), D2D1_FIGURE_BEGIN_FILLED);
                    open = true;
                    (cx, cy, sx, sy) = (x, y, x, y);
                    // Further pairs after M are implicit L.
                    cmd = if rel { b'l' } else { b'L' };
                }
                b'L' => {
                    let (x, y) = (p.num() + ox, p.num() + oy);
                    sink.AddLine(pt(x, y));
                    (cx, cy) = (x, y);
                }
                b'H' => {
                    let x = p.num() + ox;
                    sink.AddLine(pt(x, cy));
                    cx = x;
                }
                b'V' => {
                    let y = p.num() + oy;
                    sink.AddLine(pt(cx, y));
                    cy = y;
                }
                b'C' | b'S' => {
                    let (x1, y1) = if c.eq_ignore_ascii_case(&b'C') {
                        (p.num() + ox, p.num() + oy)
                    } else if matches!(prev.to_ascii_uppercase(), b'C' | b'S') {
                        (2.0 * cx - lcx, 2.0 * cy - lcy)
                    } else {
                        (cx, cy)
                    };
                    let (x2, y2, x, y) = (p.num() + ox, p.num() + oy, p.num() + ox, p.num() + oy);
                    sink.AddBezier(&D2D1_BEZIER_SEGMENT { point1: pt(x1, y1), point2: pt(x2, y2), point3: pt(x, y) });
                    (lcx, lcy, cx, cy) = (x2, y2, x, y);
                }
                b'Q' | b'T' => {
                    let (x1, y1) = if c.eq_ignore_ascii_case(&b'Q') {
                        (p.num() + ox, p.num() + oy)
                    } else if matches!(prev.to_ascii_uppercase(), b'Q' | b'T') {
                        (2.0 * cx - lcx, 2.0 * cy - lcy)
                    } else {
                        (cx, cy)
                    };
                    let (x, y) = (p.num() + ox, p.num() + oy);
                    sink.AddQuadraticBezier(&D2D1_QUADRATIC_BEZIER_SEGMENT { point1: pt(x1, y1), point2: pt(x, y) });
                    (lcx, lcy, cx, cy) = (x1, y1, x, y);
                }
                b'A' => {
                    let (rx, ry, rot) = (p.num(), p.num(), p.num());
                    let (large, sweep) = (p.flag(), p.flag());
                    let (x, y) = (p.num() + ox, p.num() + oy);
                    sink.AddArc(&D2D1_ARC_SEGMENT {
                        point: pt(x, y),
                        size: D2D_SIZE_F { width: rx.abs(), height: ry.abs() },
                        rotationAngle: rot,
                        sweepDirection: if sweep { D2D1_SWEEP_DIRECTION_CLOCKWISE } else { D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE },
                        arcSize: if large { D2D1_ARC_SIZE_LARGE } else { D2D1_ARC_SIZE_SMALL },
                    });
                    (cx, cy) = (x, y);
                }
                b'Z' => {
                    if open {
                        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                        open = false;
                    }
                    (cx, cy) = (sx, sy);
                }
                _ => break,
            }
            prev = c;
        }
        if open {
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
        }
        sink.Close()?;
        Ok(geometry)
    }
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
}

impl Parser<'_> {
    fn skip(&mut self) {
        while self.i < self.s.len() && (self.s[self.i].is_ascii_whitespace() || self.s[self.i] == b',') {
            self.i += 1;
        }
    }
    /// The next command letter, or a repeat of `last` when more numbers follow.
    fn next_cmd(&mut self, last: u8) -> Option<u8> {
        self.skip();
        let c = *self.s.get(self.i)?;
        if c.is_ascii_alphabetic() {
            self.i += 1;
            Some(c)
        } else if !last.eq_ignore_ascii_case(&b'Z') {
            Some(last)
        } else {
            None
        }
    }
    fn flag(&mut self) -> bool {
        self.skip();
        let c = self.s.get(self.i).copied().unwrap_or(b'0');
        self.i += 1;
        c == b'1'
    }
    fn num(&mut self) -> f32 {
        self.skip();
        let start = self.i;
        let s = self.s;
        if self.i < s.len() && (s[self.i] == b'-' || s[self.i] == b'+') {
            self.i += 1;
        }
        let mut dot = false;
        while self.i < s.len() {
            let c = s[self.i];
            if c.is_ascii_digit() {
                self.i += 1;
            } else if c == b'.' && !dot {
                dot = true;
                self.i += 1;
            } else if (c == b'e' || c == b'E') && self.i + 1 < s.len() {
                self.i += 1;
                if s[self.i] == b'-' || s[self.i] == b'+' {
                    self.i += 1;
                }
            } else {
                break;
            }
        }
        std::str::from_utf8(&s[start..self.i]).ok().and_then(|t| t.parse().ok()).unwrap_or(0.0)
    }
}

/// A filled rounded rectangle.
pub fn rounded(x: f32, y: f32, w: f32, h: f32, rx: f32, ry: f32) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h }, radiusX: rx, radiusY: ry }
}

// ---------------------------------------------------------------- shared rounded corners (cached geometry)

/// Corner shape shared by the shell and the tiles: a circular arc of radius `r` (clamped to the rect), drawn as one
/// cubic per corner. Returns where the corner leaves each edge, and its control points' distance from the corner.
pub fn smooth_corner(r: f32, w: f32, h: f32) -> (f32, f32) {
    let a = r.min(w.min(h) / 2.0).max(0.0);
    (a, a * 0.4477)
}

thread_local! {
    /// Built once per distinct rect (tiles, rims and glow rings sit at fixed card positions). Two generations: shapes
    /// of an animating size (the rim width follows the zoom) age out without evicting the stable ones, which get promoted on use.
    static SMOOTH: std::cell::RefCell<[std::collections::HashMap<[u32; 5], ID2D1PathGeometry>; 2]> = Default::default();
}

/// A rounded rectangle with the shared corners, in the coordinates it is drawn at.
pub fn smooth_rect(dc: &ID2D1DeviceContext, x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<ID2D1PathGeometry> {
    let key = [x, y, w, h, r].map(f32::to_bits);
    let hit = SMOOTH.with(|c| {
        let c = &mut *c.borrow_mut();
        let g = c[0].get(&key).cloned().or_else(|| c[1].get(&key).cloned())?;
        c[0].insert(key, g.clone());
        Some(g)
    });
    if hit.is_some() {
        return hit;
    }
    let (a, k) = smooth_corner(r, w, h);
    let (rt, bt) = (x + w, y + h);
    let p = |x: f32, y: f32| d2d(Pt { x, y });
    let bez = |point1, point2, point3| D2D1_BEZIER_SEGMENT { point1, point2, point3 };
    let geometry = unsafe {
        let g = dc.GetFactory().ok()?.CreatePathGeometry().ok()?;
        let sink = g.Open().ok()?;
        sink.BeginFigure(p(x + a, y), D2D1_FIGURE_BEGIN_FILLED);
        sink.AddLine(p(rt - a, y));
        sink.AddBezier(&bez(p(rt - k, y), p(rt, y + k), p(rt, y + a)));
        sink.AddLine(p(rt, bt - a));
        sink.AddBezier(&bez(p(rt, bt - k), p(rt - k, bt), p(rt - a, bt)));
        sink.AddLine(p(x + a, bt));
        sink.AddBezier(&bez(p(x + k, bt), p(x, bt - k), p(x, bt - a)));
        sink.AddLine(p(x, y + a));
        sink.AddBezier(&bez(p(x, y + k), p(x + k, y), p(x + a, y)));
        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
        sink.Close().ok()?;
        g
    };
    SMOOTH.with(|c| {
        let c = &mut *c.borrow_mut();
        if c[0].len() > 256 {
            c.swap(0, 1);
            c[0].clear();
        }
        c[0].insert(key, geometry.clone());
    });
    Some(geometry)
}

pub fn fill_smooth<'a>(dc: &ID2D1DeviceContext, x: f32, y: f32, w: f32, h: f32, r: f32, brush: impl windows::core::Param<ID2D1Brush>) {
    if let Some(g) = smooth_rect(dc, x, y, w, h, r) {
        unsafe { dc.FillGeometry(&g, brush, None) };
    }
}

pub fn draw_smooth(dc: &ID2D1DeviceContext, x: f32, y: f32, w: f32, h: f32, r: f32, brush: impl windows::core::Param<ID2D1Brush>, width: f32) {
    if let Some(g) = smooth_rect(dc, x, y, w, h, r) {
        unsafe { dc.DrawGeometry(&g, brush, width, None) };
    }
}

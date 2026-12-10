//! Live, compositor-owned backdrop. No desktop capture, timer, or application frame loop.
use super::gfx::{self, Matrix3x2, Rect};
use std::cell::RefCell;
use windows::{
    Graphics::{IGeometrySource2D, IGeometrySource2D_Impl},
    System::DispatcherQueueController,
    UI::Composition::{Compositor, CompositionEffectSourceParameter, CompositionPath, CompositionPathGeometry, ContainerVisual, SpriteVisual, Desktop::DesktopWindowTarget},
    Win32::{Foundation::HWND, Graphics::{Direct2D::{ID2D1Factory, ID2D1Factory1, ID2D1Geometry}, Dwm::{DwmSetWindowAttribute, DWMWA_USE_HOSTBACKDROPBRUSH}},
        System::WinRT::{Composition::ICompositorDesktopInterop, CreateDispatcherQueueController, DispatcherQueueOptions, DQTYPE_THREAD_CURRENT, DQTAT_COM_STA,
            Graphics::Direct2D::{IGeometrySource2DInterop, IGeometrySource2DInterop_Impl}}},
    core::{implement, Interface, Ref, Result, HSTRING},
};

#[implement(IGeometrySource2D, IGeometrySource2DInterop)]
struct GeometrySource(ID2D1Geometry);
impl IGeometrySource2D_Impl for GeometrySource_Impl {}
impl IGeometrySource2DInterop_Impl for GeometrySource_Impl {
    fn GetGeometry(&self) -> Result<ID2D1Geometry> { Ok(self.0.clone()) }
    fn TryGetGeometryUsingFactory(&self, _: Ref<'_, ID2D1Factory>) -> Result<ID2D1Geometry> { Err(windows::core::Error::from(windows::Win32::Foundation::E_NOTIMPL)) }
}
fn path(geometry: ID2D1Geometry) -> Result<CompositionPath> {
    let source: IGeometrySource2D = GeometrySource(geometry).into();
    CompositionPath::Create(&source)
}

/// The live backdrop is currently visible somewhere (translucent shell or popover); read by the overlay thread
/// to skip backdrop refreshes when nothing would show them.
pub static VISIBLE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

thread_local! {
    // Exactly one dispatcher/compositor on the UI thread, shared by its window targets.
    static COMPOSITOR: RefCell<Option<(DispatcherQueueController, Compositor)>> = const { RefCell::new(None) };
}

#[derive(Clone, Copy, PartialEq)]
pub struct Scene {
    pub outline: [f32; 34], pub origin: (f32, f32), pub size: (f32, f32),
    pub root: Matrix3x2, pub opacity: f32, pub scale: f32, pub glass: f32,
    pub popup: (Rect, Matrix3x2, f32),
}

pub struct LiveGlass {
    _target: DesktopWindowTarget, root: ContainerVisual,
    main: SpriteVisual, main_clip: CompositionPathGeometry, main_mask: windows::UI::Composition::CompositionGeometricClip,
    popup: SpriteVisual, popup_clip: CompositionPathGeometry,
    previous: Option<Scene>,
}

fn matrix(m: Matrix3x2) -> [f32; 16] {
    [m.M11, m.M12, 0.0, 0.0, m.M21, m.M22, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, m.M31, m.M32, 0.0, 1.0]
}

impl LiveGlass {
    pub fn new(hwnd: HWND) -> Result<Self> {
        let compositor = COMPOSITOR.with(|slot| -> Result<Compositor> {
            let mut slot = slot.borrow_mut();
            if slot.is_none() {
                let options = DispatcherQueueOptions { dwSize: size_of::<DispatcherQueueOptions>() as u32, threadType: DQTYPE_THREAD_CURRENT, apartmentType: DQTAT_COM_STA };
                // SAFETY: initializes this UI thread's queue, retained for the compositor's lifetime.
                *slot = Some((unsafe { CreateDispatcherQueueController(options)? }, Compositor::new()?));
            }
            Ok(slot.as_ref().unwrap().1.clone())
        })?;
        // SAFETY: hwnd belongs to this UI thread; the BOOL input is correctly sized and lives through the call.
        unsafe { DwmSetWindowAttribute(hwnd, DWMWA_USE_HOSTBACKDROPBRUSH, &1i32 as *const _ as _, size_of::<i32>() as u32)?; }
        // The native DirectComposition target is topmost=true; the backdrop occupies the bottom slot.
        let target = unsafe { compositor.cast::<ICompositorDesktopInterop>()?.CreateDesktopWindowTarget(hwnd, false)? };
        let root = compositor.CreateContainerVisual()?;
        target.SetRoot(&root)?;
        let host = compositor.CreateHostBackdropBrush()?;
        let backdrop = HSTRING::from("Backdrop");
        let source = CompositionEffectSourceParameter::Create(&backdrop)?;
        let effect: windows::Graphics::Effects::IGraphicsEffect = super::soft_blur::SoftBlur { source, name: std::sync::Mutex::new(HSTRING::from("Frost")) }.into();
        let brush = compositor.CreateEffectFactory(&effect)?.CreateBrush()?;
        brush.SetSourceParameter(&backdrop, &host)?;
        let main = compositor.CreateSpriteVisual()?;
        let popup = compositor.CreateSpriteVisual()?;
        main.SetBrush(&brush)?;
        popup.SetBrush(&brush)?;
        let main_clip = compositor.CreatePathGeometry()?;
        let popup_clip = compositor.CreatePathGeometry()?;
        let main_mask = compositor.CreateGeometricClipWithGeometry(&main_clip)?;
        main.SetClip(&main_mask)?;
        popup.SetClip(&compositor.CreateGeometricClipWithGeometry(&popup_clip)?)?;
        root.Children()?.InsertAtTop(&main)?;
        root.Children()?.InsertAtTop(&popup)?;
        root.SetOpacity(0.0)?;
        Ok(Self { _target: target, root, main, main_clip, main_mask, popup, popup_clip, previous: None })
    }

    pub fn sync(&mut self, factory: &ID2D1Factory1, geometry: &ID2D1Geometry, s: Scene) -> Result<()> {
        if self.previous == Some(s) { return Ok(()); }
        if self.previous.is_none_or(|old| old.outline != s.outline) {
            self.main_clip.SetPath(&path(geometry.clone())?)?;
        }
        let (r, transform, opacity) = s.popup;
        if self.previous.is_none_or(|old| (old.popup.0.w, old.popup.0.h) != (r.w, r.h)) {
            // SAFETY: rounded rectangle input is finite, owned, and only borrowed for this call.
            let g = unsafe { factory.CreateRoundedRectangleGeometry(&gfx::rounded(0.0, 0.0, r.w, r.h, 16.0, 16.0))? };
            self.popup_clip.SetPath(&path(g.cast()?)?)?;
        }
        self.root.SetTransformMatrix(gfx::d2d(matrix(gfx::mul(s.root, gfx::scale_at(s.scale, s.scale, 0.0, 0.0)))))?;
        self.root.SetOpacity(s.opacity)?;
        // The frost covers the whole window from its left edge; only the clip is shifted to the outline's origin, so a
        // card wider than the normal window (image search) is frosted edge to edge.
        self.main.SetOffset(gfx::d2d([0.0, s.origin.1, 0.0]))?;
        self.main.SetSize(gfx::d2d(gfx::Pt { x: s.size.0, y: s.size.1 }))?;
        self.main_mask.SetOffset(gfx::d2d(gfx::Pt { x: s.origin.0, y: 0.0 }))?;
        self.main.SetOpacity(s.glass)?;
        if self.previous.is_none_or(|old| old.popup != s.popup) {
            self.popup.SetOffset(gfx::d2d([r.x * transform.M11 + transform.M31, r.y * transform.M22 + transform.M32, 0.0]))?;
            self.popup.SetScale(gfx::d2d([transform.M11, transform.M22, 1.0]))?;
            self.popup.SetSize(gfx::d2d(gfx::Pt { x: r.w, y: r.h }))?;
            self.popup.SetOpacity(opacity)?;
        }
        VISIBLE.store(s.opacity > 0.0 && (s.glass > 0.0 || opacity > 0.0), std::sync::atomic::Ordering::Relaxed);
        self.previous = Some(s);
        Ok(())
    }
}

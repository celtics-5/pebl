//! The song title and artist as their own DirectComposition visuals, so a marquee frame only moves a visual (no
//! repaint). Visual tree (all in DIPs under a DPI-scale visual):
//! `clip` (track box clip, opacity) > `scale` (CSS `scale` about the title's left-center) > `text` (the rasterized title;
//! its OffsetX is the marquee position, its OffsetY the no-session drop).

use super::gfx::{self, Gfx, Matrix3x2, Text, d2d, mul, scale_at, translate};
use windows::{
    Win32::Graphics::{
        Direct2D::{Common::D2D_RECT_F, D2D1_ANTIALIAS_MODE_ALIASED, ID2D1DeviceContext},
        DirectComposition::*,
        Dxgi::Common::{DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM},
    },
    core::{Interface, Result},
};
use windows::Win32::Foundation::POINT;

pub struct TitleLayer {
    clip: IDCompositionVisual3,
    scale: IDCompositionVisual2,
    text: IDCompositionVisual2,
    shadow: Option<IDCompositionVisual3>,
    /// Softens the text while it fades in or out; attached only then, so a settled title costs nothing.
    blur: Option<IDCompositionGaussianBlurEffect>,
    blurring: std::cell::Cell<bool>,
    surface: Option<IDCompositionSurface>,
    size: (u32, u32),
    /// Rasterized text and gray level, to skip redundant redraws.
    drawn: (String, f32, f32),
    /// The last `place` arguments, to skip DComp calls when unchanged.
    placed: std::cell::Cell<[f32; 28]>,
}

impl TitleLayer {
    pub fn new(gfx: &Gfx) -> Result<TitleLayer> {
        unsafe {
            let clip: IDCompositionVisual3 = gfx.dcomp.CreateVisual()?.cast()?;
            let scale = gfx.dcomp.CreateVisual()?;
            let text = gfx.dcomp.CreateVisual()?;
            text.SetBitmapInterpolationMode(DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR)?;
            // Reuse the text surface: a cached alpha-only color effect supplies a shadow without rerasterizing.
            let shadow = (|| -> Result<IDCompositionVisual3> {
                let effect = gfx.dcomp.cast::<IDCompositionDevice3>()?.CreateColorMatrixEffect()?;
                let mut matrix = windows::Win32::Graphics::Direct2D::Common::D2D_MATRIX_5X4_F::default();
                matrix.Anonymous.m[15] = 1.0;
                effect.SetMatrix(&matrix)?;
                let visual: IDCompositionVisual3 = gfx.dcomp.CreateVisual()?.cast()?; visual.SetEffect(&effect)?;
                visual.SetBitmapInterpolationMode(DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR)?;
                scale.AddVisual(&visual, false, None)?; Ok(visual)
            })().ok();
            scale.AddVisual(&text, true, None)?;
            clip.AddVisual(&scale, false, None)?;
            // Each new layer goes below the ones created before it (the title is created first and stays on top).
            gfx.dip.AddVisual(&clip, false, None)?;
            let blur = gfx.dcomp.cast::<IDCompositionDevice3>().and_then(|d| d.CreateGaussianBlurEffect()).ok();
            Ok(TitleLayer { clip, scale, text, shadow, blur, blurring: std::cell::Cell::new(false), surface: None, size: (0, 0), drawn: (String::new(), -1.0, 0.0), placed: std::cell::Cell::new([f32::NAN; 28]) })
        }
    }

    /// Rasterizes the title (at the device scale) when its text, gray level or the DPI changed.
    /// `raster`: how much larger than its DIP size the text is shown (the island's content zoom), so it is drawn at the
    /// pixels it ends up on instead of being stretched.
    pub fn draw_text(&mut self, gfx: &Gfx, text: &Text, gray: f32, raster: f32) -> Result<()> {
        let s = gfx.scale * raster;
        if self.drawn.0 == text.text && self.drawn.1 == gray && self.drawn.2 == s {
            return Ok(());
        }
        let (w, h) = (((text.width + 2.0) * s).ceil().max(1.0) as u32, (18.0 * s).ceil() as u32);
        unsafe {
            // Same pixel size (the per-frame gray fade, same-width text): redraw into the existing surface.
            let reuse = self.size == (w, h);
            let surface = match &self.surface {
                Some(s) if reuse => s.clone(),
                _ => gfx.dcomp.CreateSurface(w, h, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_ALPHA_MODE_PREMULTIPLIED)?,
            };
            let mut offset = POINT::default();
            let dc: ID2D1DeviceContext = surface.BeginDraw(None, &mut offset)?;
            dc.SetDpi(96.0 * s, 96.0 * s);
            dc.SetTextAntialiasMode(windows::Win32::Graphics::Direct2D::D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            if let Some(params) = &gfx.text_params {
                dc.SetTextRenderingParams(params);
            }
            dc.SetTransform(&d2d(translate(offset.x as f32 / s, offset.y as f32 / s)));
            let all = D2D_RECT_F { left: 0.0, top: 0.0, right: w as f32 / s, bottom: h as f32 / s };
            dc.PushAxisAlignedClip(&all, D2D1_ANTIALIAS_MODE_ALIASED);
            dc.Clear(Some(&gfx::color(0.0, 0.0, 0.0, 0.0)));
            let g = gray / 255.0;
            let brush = gfx.solid(&dc).ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_FAIL))?;
            brush.SetColor(&gfx::color(g, g, g, 1.0));
            text.draw(&dc, &brush, 0.0, 0.0);
            dc.PopAxisAlignedClip();
            surface.EndDraw()?;
            if !reuse {
                self.text.SetContent(&surface)?;
                if let Some(shadow) = &self.shadow { shadow.SetContent(&surface)?; }
                self.surface = Some(surface);
                self.size = (w, h);
            }
        }
        self.drawn.0.clone_from(&text.text);
        self.drawn.1 = gray;
        self.drawn.2 = s;
        Ok(())
    }

    /// Places the title for this frame. `scale_m` maps title-box DIPs to window DIPs; `offset_x` is the marquee position.
    /// `outer` maps the clip's coordinates to window DIPs (identity for the title; the media square's entrance transform
    /// for the artist); `inner` is the text's own transform before the marquee offset.
    #[allow(clippy::too_many_arguments)]
    pub fn place(&self, gfx: &Gfx, clip: gfx::Rect, opacity: f32, shadow_strength: f32, outer: Matrix3x2, scale_m: Matrix3x2, inner: Matrix3x2, offset_x: f32, offset_y: f32) -> Result<()> {
        let m = |m: Matrix3x2| [m.M11, m.M12, m.M21, m.M22, m.M31, m.M32];
        let (o, s, i) = (m(outer), m(scale_m), m(inner));
        let mut key = [0.0; 28];
        key[..10].copy_from_slice(&[clip.x, clip.y, clip.w, clip.h, opacity, shadow_strength, offset_x, offset_y, self.drawn.2, gfx.scale]);
        key[10..16].copy_from_slice(&o);
        key[16..22].copy_from_slice(&s);
        key[22..28].copy_from_slice(&i);
        if self.placed.replace(key) == key {
            return Ok(());
        }
        unsafe {
            // Visual3's SetTransform2 takes a 4x4 matrix; the 2D one lives on the base interface.
            let base: &IDCompositionVisual2 = &self.clip;
            base.SetTransform2(&d2d(outer))?;
            self.clip.SetClip2(&D2D_RECT_F { left: clip.x, top: clip.y, right: clip.x + clip.w, bottom: clip.y + clip.h })?;
            self.clip.SetOpacity2(opacity.clamp(0.0, 1.0))?;
            // Faded text is out of focus: up to 3 DIPs of blur, gone as it becomes opaque.
            if let Some(blur) = &self.blur {
                let soft = opacity > 0.01 && opacity < 0.99;
                if soft {
                    blur.SetStandardDeviation2(3.0 * (1.0 - opacity))?;
                }
                if soft != self.blurring.get() {
                    let effect: IDCompositionEffect = blur.cast()?;
                    self.clip.SetEffect(if soft { Some(&effect) } else { None })?;
                    self.blurring.set(soft);
                }
            }
            self.scale.SetTransform2(&d2d(scale_m))?;
            // The surface is in pixels: back to DIPs, then the text's own transform.
            let px = 1.0 / if self.drawn.2 > 0.0 { self.drawn.2 } else { gfx.scale };
            let upright = d2d(mul(scale_at(px, px, 0.0, 0.0), inner));
            self.text.SetTransform2(&upright)?;
            self.text.SetOffsetX2(offset_x)?;
            self.text.SetOffsetY2(offset_y)?;
            if let Some(shadow) = &self.shadow {
                let base: &IDCompositionVisual2 = shadow;
                base.SetTransform2(&upright)?;
                shadow.SetOffsetX2(offset_x + 0.25 * px)?; shadow.SetOffsetY2(offset_y + 0.9 * px)?;
                shadow.SetOpacity2(0.55 * shadow_strength.clamp(0.0, 1.0))?;
            }
        }
        Ok(())
    }
}

//! A pinned island owns only its visible lobes, never the invisible backing rectangle above other apps.
use super::{gfx::{Matrix3x2, Rect}, glass::Scene};
use windows::{Win32::{Foundation::{HWND, POINT}, Graphics::Gdi::{CreatePolyPolygonRgn, DeleteObject, SetWindowRgn, WINDING}}, core::Result};

#[derive(Default)]
pub struct Region {
    #[cfg(test)]
    pub updates: usize,
    points: Vec<POINT>, previous: Vec<POINT>, counts: [i32; 4], previous_counts: [i32; 4], active: bool,
}
fn center(x: f32, y: f32, matrix: Matrix3x2, scale: f32) -> (f32, f32) {
    ((x * matrix.M11 + y * matrix.M21 + matrix.M31) * scale, (x * matrix.M12 + y * matrix.M22 + matrix.M32) * scale)
}
fn point(x: f32, y: f32, matrix: Matrix3x2, scale: f32, center: (f32, f32)) -> POINT {
    let (x, y) = self::center(x, y, matrix, scale);
    POINT { x: x.round() as i32 + if x < center.0 { -1 } else { 1 }, y: y.round() as i32 + if y < center.1 { -1 } else { 1 } }
}
impl Region {
    pub fn clear(&mut self, hwnd: HWND) -> Result<()> {
        if self.active {
            // SAFETY: null clears the region and releases its system-owned previous handle.
            if unsafe { SetWindowRgn(hwnd, None, true) } == 0 { return Err(windows::core::Error::from_thread()); }
            self.active = false; self.previous.clear();
        }
        Ok(())
    }

    pub fn update(&mut self, hwnd: HWND, scene: Scene, extra: [Option<Rect>; 2]) -> Result<()> {
        self.points.clear(); self.points.reserve(120); self.counts = [0; 4];
        let path = scene.outline; let root = scene.root; let scale = scene.scale;
        let low = path.iter().skip(1).step_by(2).copied().fold(f32::MAX, f32::min);
        let high = path.iter().skip(1).step_by(2).copied().fold(f32::MIN, f32::max);
        let center = center(scene.origin.0 + (path[0] + path[2]) / 2.0, scene.origin.1 + (low + high) / 2.0, root, scale);
        let mut add = |x: f32, y: f32| self.points.push(point(x + scene.origin.0, y + scene.origin.1, root, scale, center));
        let mut last = (path[0], path[1]); add(last.0, last.1);
        let mut k = 2;
        for segment in 0..8 {
            if segment % 2 == 0 { last = (path[k], path[k + 1]); add(last.0, last.1); k += 2; }
            else {
                for step in 1..=8 {
                    let t = step as f32 / 8.0; let a = 1.0 - t;
                    add(a*a*a*last.0 + 3.0*a*a*t*path[k] + 3.0*a*t*t*path[k+2] + t*t*t*path[k+4],
                        a*a*a*last.1 + 3.0*a*a*t*path[k+1] + 3.0*a*t*t*path[k+3] + t*t*t*path[k+5]);
                }
                last = (path[k + 4], path[k + 5]); k += 6;
            }
        }
        self.counts[0] = self.points.len() as i32;
        let (r, transform, alpha) = scene.popup;
        if alpha > 0.001 {
            let m = super::gfx::mul(transform, root);
            let center = self::center(r.x + r.w / 2.0, r.y + r.h / 2.0, m, scale);
            for corner in 0..4 {
                let cx = r.x + if corner < 2 { r.w - 16.0 } else { 16.0 };
                let cy = r.y + if corner == 1 || corner == 2 { r.h - 16.0 } else { 16.0 };
                for step in 0..=8 {
                    let angle = (-90.0 + corner as f32 * 90.0 + step as f32 * 90.0 / 8.0).to_radians();
                    self.points.push(point(cx + 16.0 * angle.cos(), cy + 16.0 * angle.sin(), m, scale, center));
                }
            }
            self.counts[1] = self.points.len() as i32 - self.counts[0];
        }
        for (i, r) in extra.into_iter().enumerate() {
            if let Some(r) = r {
                let center = self::center(r.x + r.w/2.0, r.y+r.h/2.0, root, scale);
                for (x,y) in [(r.x,r.y),(r.x+r.w,r.y),(r.x+r.w,r.y+r.h),(r.x,r.y+r.h)] { self.points.push(point(x,y,root,scale,center)); }
                self.counts[i+2] = 4;
            }
        }
        if self.active && self.counts == self.previous_counts && self.points == self.previous { return Ok(()); }
        // SAFETY: counts cover the complete owned point buffer; all polygons wind clockwise and therefore union.
        let mut counts = [0; 4]; let mut count = 0;
        for n in self.counts { if n > 0 { counts[count] = n; count += 1; } }
        let region = unsafe { CreatePolyPolygonRgn(self.points.as_ptr(), &counts[..count], WINDING) };
        if region.is_invalid() { return Err(windows::core::Error::from_thread()); }
        // Ownership passes to Windows only after success; on failure this method must release the handle itself.
        if unsafe { SetWindowRgn(hwnd, Some(region), true) } == 0 {
            unsafe { let _ = DeleteObject(region.into()); }
            return Err(windows::core::Error::from_thread());
        }
        #[cfg(test)] { self.updates += 1; }
        self.active = true; self.previous_counts = self.counts;
        std::mem::swap(&mut self.points, &mut self.previous);
        Ok(())
    }
}

//! The Clipboard square on the home card: its header (the name opens the full history) and the last three copies, each copied
//! again with one click. The card draws the square's background; this draws what is on it (like countdown.rs's tile).

use super::anim::{Ease, Prop, t, td};
use super::gfx::{self, Font, Gfx, Matrix3x2, Rect, Text, mul, rgb, translate};
use super::panel::{self, Painter, blend, mix, white};
use crate::clipboard::{Kind, View};
use windows::Win32::Graphics::{Direct2D::ID2D1PathGeometry1, DirectWrite::{IDWriteFactory6, IDWriteInlineObject}};

/// How many recent copies the square shows.
pub const SHOWN: usize = 3;
pub const ICON_CLIP: &str = "M8 5h8a2 2 0 0 1 2 2v12a2 2 0 0 1-2 2H8a2 2 0 0 1-2-2V7a2 2 0 0 1 2-2ZM9 5.5V5a2 2 0 0 1 2-2h2a2 2 0 0 1 2 2v.5M9.5 11h5M9.5 14.5h5";

/// The square's inside, in its own coordinates (116 x 120 DIPs).
const W: f32 = 116.0;
/// The header's name: where it starts.
const HEAD: (f32, f32) = (29.0, 5.5);
/// One-line rows under the header: 6 DIPs in from the sides and the bottom, radius concentric with the tile's 12. They
/// only show as rows on hover; at rest it is a quiet list.
const ROW_X: f32 = 6.0;
const ROW_TOP: f32 = 32.0;
const ROW_H: f32 = 26.0;
const ROW_STEP: f32 = 28.0;
const ROW_R: f32 = 6.0;
/// Row text: 8 DIPs inside the highlight, on both sides.
const TEXT_X: f32 = ROW_X + 8.0;
const TEXT_W: f32 = W - 2.0 * TEXT_X;
/// Line height of the 10 px row text.
const LINE: f32 = 13.0;

struct Row {
    id: u64,
    kind: Kind,
    text: Text,
    /// Slot index (fractional while it moves), opacity, hover, press (like the panels' rows), and the "Copied" swap.
    slot: Prop,
    op: Prop,
    hover: Prop,
    press: Prop,
    flash: Prop,
    failed: bool,
    gone: bool,
}

pub struct ClipTile {
    rows: Vec<Row>,
    font: Font,
    label: Text,
    empty: Text,
    copied: Text,
    failed: Text,
    ellipsis: Option<IDWriteInlineObject>,
    icon: ID2D1PathGeometry1,
    dwrite: IDWriteFactory6,
}

impl ClipTile {
    pub fn new(gfx: &Gfx) -> windows::core::Result<ClipTile> {
        let dw = &gfx.dwrite;
        let path = |d: &str| gfx::svg_path(&gfx.factory, d);
        // Rows are quieter than the header: smaller, and secondary grey until hovered.
        let font = Font::new(dw, 10.0, 400.0, LINE, false, 0.0)?;
        let head = Font::new(dw, 11.0, 600.0, 15.0, false, 0.0)?;
        Ok(ClipTile {
            rows: Vec::new(),
            label: head.layout(dw, "Clipboard")?,
            empty: font.layout(dw, "Nothing copied yet")?,
            copied: font.layout(dw, "Copied")?,
            failed: font.layout(dw, "Couldn't copy")?,
            ellipsis: unsafe { dw.CreateEllipsisTrimmingSign(&font.format) }.ok(),
            font,
            icon: path(ICON_CLIP)?,
            dwrite: dw.clone(),
        })
    }

    /// The newest copies, newest first. Rows that stay glide to their new places; new ones drop in from above; the
    /// rest fade where they go.
    pub fn set(&mut self, list: &[View], now: f64) {
        let spring = t(520.0, Ease::Bounce);
        self.rows.retain(|r| !r.gone || r.op.moving(now));
        for row in &mut self.rows {
            if !list.iter().take(SHOWN).any(|v| v.id == row.id) && !row.gone {
                row.gone = true;
                row.op.set(0.0, t(140.0, Ease::Ease), now);
            }
        }
        for (i, view) in list.iter().take(SHOWN).enumerate() {
            let label = if view.kind == Kind::Image { "Image" } else { view.preview.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("") };
            match self.rows.iter_mut().find(|r| r.id == view.id && !r.gone) {
                Some(row) => {
                    if row.text.text != label && let Ok(text) = self.font.layout(&self.dwrite, label) {
                        panel::trim(&text, TEXT_W, self.ellipsis.as_ref());
                        row.text = text;
                    }
                    row.kind = view.kind;
                    row.slot.set(i as f32, spring, now);
                }
                None => {
                    let Ok(text) = self.font.layout(&self.dwrite, label) else { continue };
                    panel::trim(&text, TEXT_W, self.ellipsis.as_ref());
                    let mut row = Row {
                        id: view.id, kind: view.kind, text,
                        slot: Prop::new(i as f32 - 0.5), op: Prop::new(0.0), hover: Prop::new(0.0), press: Prop::new(1.0),
                        flash: Prop::new(0.0), failed: false, gone: false,
                    };
                    row.slot.set(i as f32, spring, now);
                    row.op.set(1.0, td(200.0, Ease::Ease, 60.0), now);
                    self.rows.push(row);
                }
            }
        }
    }

    /// Fresh rows without motion (startup, or the card is not on screen).
    pub fn settle(&mut self) {
        self.rows.retain(|r| !r.gone);
        for row in &mut self.rows {
            row.slot.snap(row.slot.target());
            row.op.snap(row.op.target());
        }
    }

    /// A copy from the square finished: the row says so for a moment.
    pub fn flash(&mut self, id: u64, ok: bool, now: f64) {
        if let Some(row) = self.rows.iter_mut().find(|r| r.id == id && !r.gone) {
            row.failed = !ok;
            row.flash.snap(1.0);
            row.flash.set(0.0, td(220.0, Ease::Ease, 1000.0), now);
        }
    }

    fn row_rect(slot: f32) -> Rect {
        Rect::new(ROW_X, ROW_TOP + slot * ROW_STEP, W - 2.0 * ROW_X, ROW_H)
    }

    /// The history id of the copy under (x, y), square coordinates (anywhere else opens the full clipboard).
    pub fn hit(&self, x: f32, y: f32) -> Option<u64> {
        self.rows.iter().filter(|r| !r.gone)
            .find(|r| ClipTile::row_rect(r.slot.target()).contains(x, y))
            .map(|r| r.id)
    }

    pub fn set_pointer(&mut self, hot: Option<u64>, pressed: Option<u64>, now: f64) {
        for row in &mut self.rows {
            let on = hot == Some(row.id);
            let down = on && pressed == hot;
            row.hover.set(if on { 1.0 } else { 0.0 }, t(160.0, Ease::Ease), now);
            row.press.set(if down { 0.985 } else { 1.0 }, super::anim::control_scale(down), now);
        }
    }

    pub fn moving(&self, now: f64) -> bool {
        self.rows.iter().any(|r| r.slot.moving(now) || r.op.moving(now) || r.hover.moving(now) || r.press.moving(now) || r.flash.moving(now))
    }

    /// `p`: the square's painter; `m` and `op`: its entrance (and press).
    pub fn paint(&self, p: &Painter, m: Matrix3x2, op: f32, accent: [f32; 3], now: f64) {
        // Header: the icon and name at the top left.
        p.icon(&self.icon, 8.0, 5.0, 16.0, m, rgb(gfx::T1, op), false);
        let (x, y) = HEAD;
        p.with(m);
        p.set(rgb(gfx::T1, op));
        self.label.draw(p.dc, p.brush, x, y);

        if !self.rows.iter().any(|r| !r.gone) {
            p.with(m);
            p.set(rgb(gfx::T3, op));
            self.empty.draw(p.dc, p.brush, (W - self.empty.width) / 2.0, ROW_TOP + (2.0 * ROW_STEP + ROW_H - LINE) / 2.0);
            return;
        }
        for row in &self.rows {
            let a = op * row.op.get(now).clamp(0.0, 1.0);
            if a <= 0.0 {
                continue;
            }
            let r = ClipTile::row_rect(row.slot.get(now));
            // Like the panels' rows: a highlight concentric with the tile on hover, a slight press; no growing.
            let k = row.press.get(now);
            let rm = mul(gfx::scale_at(k, k, r.x + r.w / 2.0, r.y + r.h / 2.0), m);
            let hover = row.hover.get(now);
            if hover > 0.0 {
                p.with(mul(translate(r.x, r.y), rm));
                p.set(white(0.07 * hover * a));
                gfx::fill_smooth(p.dc, 0.0, 0.0, r.w, r.h, ROW_R, p.brush);
            }
            let f = row.flash.get(now).clamp(0.0, 1.0);
            let ty = r.y + (ROW_H - LINE) / 2.0;
            p.with(rm);
            if f < 1.0 {
                // A calm hierarchy: the newest in the secondary grey, older ones fainter; any row brightens on hover.
                let rest = rgb(if row.slot.target() < 0.5 { gfx::T2 } else { gfx::T3 }, 1.0);
                p.set(blend(rest, rgb(gfx::T1, 1.0), hover, a * (1.0 - f)));
                row.text.draw(p.dc, p.brush, TEXT_X, ty);
            }
            if f > 0.0 {
                let (text, color) = if row.failed { (&self.failed, rgb(gfx::T2, a * f)) } else { (&self.copied, mix(accent, a * f)) };
                p.set(color);
                text.draw(p.dc, p.brush, TEXT_X, ty);
            }
        }
    }
}

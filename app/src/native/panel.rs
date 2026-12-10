//! What the island's panel views share (clipboard, file search, calculator, timer, lyrics, performance): layout and
//! color tokens, the painter, the header buttons, the search field, row chrome, the list scroller, the empty state, the
//! two-step Clear and the entrances. Change a value here and every panel follows.

use windows::{Win32::Graphics::Direct2D::ID2D1LinearGradientBrush, core::Interface};
use super::anim::{Ease, Prop, t, td};
use super::gfx::{self, Font, Gfx, Matrix3x2, Rect, Text, d2d, mul, rgb, scale_at, translate};
use windows::Win32::Graphics::{
    Direct2D::{Common::*, *},
    DirectWrite::*,
};

pub const ROW_H: f32 = 40.0;
pub const ROW_GAP: f32 = 4.0;
/// The header row (30 DIPs, its 28 DIP buttons 1 in), so the buttons start where the home card's tiles do.
pub const HEAD_Y: f32 = super::card::PLAYER_TOP - 1.0;
/// Content ends this far above a panel's bottom: the home card's margin, so every view has the same even gap.
pub const BOTTOM: f32 = super::card::PLAYER_TOP;
/// Panels' left and right content margin (and the home card's tile padding): the tiles' own 12 DIP gap. The chrome band
/// plus the content's top margin make the same inset above and below, so the content sits the same distance from every
/// edge of the open shell.
pub const EDGE: f32 = 12.0;
/// The search field's text starts this far inside it (padding 11, 13 px icon, gap 7).
const FIELD_PAD: f32 = 11.0 + 13.0 + 7.0;

pub const ICON_BACK: &str = "M15 5l-7 7 7 7";
pub const ICON_SEARCH: &str = "M17.5 11a6.5 6.5 0 1 1-13 0a6.5 6.5 0 1 1 13 0ZM16 16l4.5 4.5";

pub fn white(a: f32) -> D2D1_COLOR_F {
    rgb(0xffffff, a)
}

pub fn mix(accent: [f32; 3], a: f32) -> D2D1_COLOR_F {
    gfx::color(accent[0], accent[1], accent[2], a)
}

/// Linear mix of two colors (`p` = how much of `b`), times `alpha`.
pub fn blend(a: D2D1_COLOR_F, b: D2D1_COLOR_F, p: f32, alpha: f32) -> D2D1_COLOR_F {
    let p = p.clamp(0.0, 1.0);
    gfx::color(a.r + (b.r - a.r) * p, a.g + (b.g - a.g) * p, a.b + (b.b - a.b) * p, (a.a + (b.a - a.a) * p) * alpha)
}

/// text-overflow: ellipsis at `width`.
pub fn trim(text: &Text, width: f32, ellipsis: Option<&IDWriteInlineObject>) {
    unsafe {
        let _ = text.layout.SetMaxWidth(width);
        let trimming = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, delimiter: 0, delimiterCount: 0 };
        let _ = text.layout.SetTrimming(&trimming, ellipsis);
    }
}

/// A paint pass over one panel: coordinates are island-relative.
pub struct Painter<'a> {
    pub dc: &'a ID2D1DeviceContext,
    pub brush: &'a ID2D1SolidColorBrush,
    pub round: &'a ID2D1StrokeStyle,
    /// The island's position in the window, and the surface's own offset.
    pub origin: Matrix3x2,
    pub base: Matrix3x2,
    /// Accent for the hover glow on standalone buttons; None inside feature tiles (their small steppers stay plain).
    pub accent: Option<[f32; 3]>,
}

impl Painter<'_> {
    pub fn set(&self, c: D2D1_COLOR_F) {
        unsafe { self.brush.SetColor(&c) };
    }
    pub fn with(&self, m: Matrix3x2) {
        unsafe { self.dc.SetTransform(&d2d(mul(mul(m, self.origin), self.base))) };
    }
    /// Back to window coordinates.
    pub fn reset(&self) {
        self.with(Matrix3x2 { M11: 1.0, M22: 1.0, ..Default::default() });
    }
    /// A 24-unit icon path drawn `size` wide at (x, y).
    #[allow(clippy::too_many_arguments)]
    pub fn icon(&self, g: &ID2D1PathGeometry1, x: f32, y: f32, size: f32, m: Matrix3x2, color: D2D1_COLOR_F, fill: bool) {
        let s = size / 24.0;
        let width = gfx::icon_stroke(size) / s;
        self.with(mul(mul(scale_at(s, s, 0.0, 0.0), translate(x, y)), m));
        self.set(color);
        gfx::foreground(self.dc, self.brush, || unsafe {
            if fill { self.dc.FillGeometry(g, self.brush, None); }
            self.dc.DrawGeometry(g, self.brush, width, self.round);
        });
    }
    /// A fill with the tiles' smooth corners, under the current transform. Drawn at the origin and moved into place, so
    /// a moving rect (a scrolling row) reuses one cached shape per size.
    pub fn smooth(&self, r: Rect, radius: f32, fill: D2D1_COLOR_F) {
        if fill.a <= 0.0 {
            return;
        }
        let m = Gfx::base(self.dc);
        unsafe { self.dc.SetTransform(&d2d(mul(translate(r.x, r.y), m))) };
        self.set(fill);
        gfx::fill_smooth(self.dc, 0.0, 0.0, r.w, r.h, radius, self.brush);
        unsafe { self.dc.SetTransform(&d2d(m)) };
    }
    /// A fill and its 1 px inset border (none if transparent), under the current transform.
    pub fn rounded(&self, r: Rect, radius: f32, fill: D2D1_COLOR_F, border: D2D1_COLOR_F) {
        unsafe {
            self.set(fill);
            self.dc.FillRoundedRectangle(&gfx::rounded(r.x, r.y, r.w, r.h, radius, radius), self.brush);
            if border.a > 0.0 {
                self.set(border);
                self.dc.DrawRoundedRectangle(&gfx::rounded(r.x + 0.5, r.y + 0.5, r.w - 1.0, r.h - 1.0, radius - 0.5, radius - 0.5), self.brush, 1.0, None);
            }
        }
    }
    pub fn push_clip(&self, r: Rect, mode: D2D1_ANTIALIAS_MODE) {
        unsafe { self.dc.PushAxisAlignedClip(&D2D_RECT_F { left: r.x, top: r.y, right: r.x + r.w, bottom: r.y + r.h }, mode) };
    }
    pub fn pop_clip(&self) {
        unsafe { self.dc.PopAxisAlignedClip() };
    }
}

// ---------------------------------------------------------------- entrances

/// One part of a panel (header, list, toast): opacity, translateY and scale, then the translateY and scale it rests at
/// while away (and leaves to).
pub struct Part(pub Prop, pub Prop, pub Prop, f32, f32);

pub fn part(ty: f32, s: f32) -> Part {
    Part(Prop::new(0.0), Prop::new(ty), Prop::new(s), ty, s)
}

pub fn part_in(p: &mut Part, delay: f32, now: f64) {
    use super::anim::island_td as td;
    p.0.set(1.0, td(220.0, Ease::Ease, delay), now);
    p.1.set(0.0, td(704.0, Ease::Bounce, delay), now);
    p.2.set(1.0, td(704.0, Ease::Bounce, delay), now);
}

/// Leaves toward the pose it started from.
pub fn part_out(p: &mut Part, now: f64) {
    part_leave(p, p.3, p.4, now);
}

pub fn part_leave(p: &mut Part, ty: f32, s: f32, now: f64) {
    use super::anim::island_t as t;
    p.0.set(0.0, t(90.0, Ease::Ease), now);
    // Leaving never overshoots.
    p.1.set(ty, t(400.0, Ease::Close), now);
    p.2.set(s, t(400.0, Ease::Close), now);
}

pub fn part_moving(p: &Part, now: f64) -> bool {
    p.0.moving(now) || p.1.moving(now) || p.2.moving(now)
}

/// Scale about the box's centre, then translateY.
pub fn part_matrix(p: &Part, r: Rect, now: f64) -> Matrix3x2 {
    let s = p.2.get(now);
    mul(scale_at(s, s, r.x + r.w / 2.0, r.y + r.h / 2.0), translate(0.0, p.1.get(now)))
}

// ---------------------------------------------------------------- header buttons

/// A hairline `w` x `h` with its top-left at (x, y): strongest on the left, fading out like the song title's underline.
#[allow(clippy::too_many_arguments)]
pub fn link_underline(dc: &ID2D1DeviceContext, slot: &std::cell::RefCell<Option<ID2D1LinearGradientBrush>>, x: f32, y: f32, w: f32, h: f32, opacity: f32) {
    let mut slot = slot.borrow_mut();
    if slot.is_none() {
        *slot = super::island::divider_brush(dc, 0xf3f3f3, 1.0).ok();
    }
    if let Some(line) = slot.as_ref() {
        unsafe {
            line.SetStartPoint(d2d(gfx::Pt { x, y }));
            line.SetEndPoint(d2d(gfx::Pt { x: x + w, y }));
            line.SetOpacity(opacity);
            dc.FillRectangle(&D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h }, line);
        }
    }
}

/// The header row of a panel `w` wide.
pub fn head_box(w: f32) -> Rect {
    Rect::new(EDGE, HEAD_Y, w - 2.0 * EDGE, 30.0)
}

/// The back button of a panel header: 28 px at the panel's edge, level with the header's first row.
pub fn back_rect() -> Rect {
    Rect::new(EDGE, HEAD_Y + 1.0, 28.0, 28.0)
}

thread_local! { static BACK: std::cell::OnceCell<ID2D1PathGeometry1> = Default::default(); }

/// A header's back button with its chevron (one geometry for every panel).
pub fn paint_back(p: &Painter, button: &HeadButton, r: Rect, hm: Matrix3x2, hop: f32, now: f64) {
    let m = button.paint(p, r, hm, hop, white(0.0), now);
    // A failed build is retried on the next paint rather than cached.
    let icon = BACK.with(|b| b.get().cloned().or_else(|| {
        let g = gfx::svg_path(&unsafe { p.dc.GetFactory() }.ok()?.cast().ok()?, ICON_BACK).ok()?;
        Some(b.get_or_init(|| g).clone())
    }));
    if let Some(icon) = icon {
        p.icon(&icon, r.x + 7.0, r.y + 7.0, 14.0, m, rgb(gfx::T2, hop), false);
    }
}

/// en-US digit grouping.
pub fn grouped(n: usize) -> String {
    let d = n.to_string();
    d.char_indices().fold(String::new(), |mut s, (i, c)| {
        if i > 0 && (d.len() - i) % 3 == 0 { s.push(','); }
        s.push(c);
        s
    })
}

/// The two-step Clear pill (clipboard, calculator history): red with its label while `label` runs 0 -> 1.
#[allow(clippy::too_many_arguments)]
pub fn paint_clear(p: &Painter, key: &HeadButton, r: Rect, hm: Matrix3x2, op: f32, label: f32, icon: &ID2D1PathGeometry1, text: &Text, now: f64) {
    let fill = if label > 0.0 { blend(white(super::card::FILL_REST + 0.1 * key.hover(now)), gfx::color(1.0, 90.0 / 255.0, 90.0 / 255.0, 0.2), label, op) } else { white(0.0) };
    let m = key.paint(p, r, hm, op, fill, now);
    let color = blend(rgb(gfx::T2, 1.0), rgb(0xffb4b4, 1.0), label, op);
    // Content centered: icon (14) + label (max-width 0 -> 60, margin 0 -> 6).
    let cx = r.x + (r.w - 14.0 - (6.0 + text.width.min(60.0) * label) * label.min(1.0)) / 2.0;
    p.with(m);
    p.push_clip(r, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
    p.icon(icon, cx, r.y + 7.0, 14.0, m, color, false);
    if label > 0.0 {
        p.with(m);
        p.set(gfx::color(color.r, color.g, color.b, color.a * label));
        text.draw(p.dc, p.brush, cx + 14.0 + 6.0 * label, r.y + (28.0 - 15.0) / 2.0);
    }
    p.pop_clip();
}

/// The state of that Clear: its width and label while armed, and when it gives up (2.8 s after the first press).
pub struct ClearArm {
    pub w: Prop,
    pub label: Prop,
    pub due: Option<f64>,
}

impl ClearArm {
    pub fn new() -> ClearArm {
        ClearArm { w: Prop::new(28.0), label: Prop::new(0.0), due: None }
    }
    pub fn arm(&mut self, now: f64) {
        self.due = Some(now + 2800.0);
        self.w.set(92.0, t(300.0, Ease::EaseOut), now);
        self.label.set(1.0, t(160.0, Ease::Ease), now);
    }
    pub fn disarm(&mut self, now: f64) {
        self.due = None;
        self.w.set(28.0, t(300.0, Ease::EaseOut), now);
        self.label.set(0.0, t(160.0, Ease::Ease), now);
    }
    /// Gives up when its time is up; true if it did.
    pub fn tick(&mut self, now: f64) -> bool {
        let due = self.due.is_some_and(|due| now >= due);
        if due {
            self.disarm(now);
        }
        due
    }
    pub fn moving(&self, now: f64) -> bool {
        self.w.moving(now) || self.label.moving(now)
    }
}

/// How far every pressed control shrinks (the home tiles' press).
pub const PRESS: f32 = 0.96;

/// Every panel button behaves like the home tiles: hovered, it rises one whole pixel and its glow and rim fade in;
/// pressed, it shrinks a little and glides back. It never grows.
pub struct HeadButton {
    bg: Prop,
    lift: Prop,
    scale: Prop,
}

impl HeadButton {
    pub fn new() -> HeadButton {
        HeadButton { bg: Prop::new(0.0), lift: Prop::new(0.0), scale: Prop::new(1.0) }
    }
    pub fn pointer(&mut self, hovered: bool, pressed: bool, now: f64) {
        self.bg.set(if hovered { 1.0 } else { 0.0 }, super::anim::CONTROL_HOVER, now);
        self.lift.set(if hovered { 1.0 } else { 0.0 }, super::card::TILE_HOVER, now);
        self.scale.set_shell(if pressed { PRESS } else { 1.0 }, super::anim::control_scale(pressed), now);
    }
    /// `pointer` for the button of `me`, given where the pointer is and what is held.
    pub fn aim<H: PartialEq + Copy>(&mut self, me: H, hot: Option<H>, pressed: Option<H>, now: f64) {
        let over = hot == Some(me);
        self.pointer(over, over && pressed == hot, now);
    }
    pub fn moving(&self, now: f64) -> bool {
        self.bg.moving(now) || self.lift.moving(now) || self.scale.moving(now)
    }
    /// Pressed from the keyboard: down at once, then the usual glide back.
    pub fn pulse(&mut self, now: f64) {
        self.scale.snap(PRESS);
        self.scale.set(1.0, super::anim::control_scale(false), now);
    }
    pub fn hover(&self, now: f64) -> f32 {
        self.bg.get(now)
    }
    pub fn scale(&self, now: f64) -> f32 {
        self.scale.get(now)
    }
    /// The pill, borderless inside the feature cards (a transparent `fill` means the usual one); returns the transform for its content.
    #[allow(clippy::too_many_arguments)]
    pub fn paint(&self, p: &Painter, r: Rect, head: Matrix3x2, op: f32, fill: D2D1_COLOR_F, now: f64) -> Matrix3x2 {
        let s = self.scale.get(now);
        let rise = self.lift.get(now).round() * gfx::foreground_pixel();
        let m = mul(mul(scale_at(s, s, r.x + r.w / 2.0, r.y + r.h / 2.0), translate(0.0, -rise)), head);
        let fill = if fill.a > 0.0 { fill } else { white((super::card::FILL_REST + 0.015 + 0.1 * self.bg.get(now)) * op) };
        let glow = self.bg.get(now) * op * 0.35;
        if let Some(a) = p.accent && glow > 0.0 {
            // The feature cards' soft falloff, drawn with the shared brush (no blur surface).
            p.with(m);
            for (i, alpha) in [0.13, 0.08, 0.046, 0.023, 0.010, 0.004].into_iter().enumerate() {
                let o = 1.0 + 2.0 * i as f32; let e = r.inflate(o);
                p.set(gfx::color(a[0], a[1], a[2], alpha * glow));
                unsafe { p.dc.DrawRoundedRectangle(&gfx::rounded(e.x, e.y, e.w, e.h, e.h / 2.0, e.h / 2.0), p.brush, 2.0, None); }
            }
        }
        p.with(m);
        p.rounded(r, r.h / 2.0, fill, white(0.0));
        if p.accent.is_some() {
            // The feature cards' inset rim, brightening with the same hover fade.
            let (w, k) = (gfx::foreground_pixel(), self.bg.get(now));
            let e = r.inflate(-w * 0.5);
            p.set(white((super::card::RIM_REST + (super::card::RIM_HOVER - super::card::RIM_REST) * k) * op));
            unsafe { p.dc.DrawRoundedRectangle(&gfx::rounded(e.x, e.y, e.w, e.h, e.h / 2.0, e.h / 2.0), p.brush, w, None); }
        }
        m
    }
}

// ---------------------------------------------------------------- search field

/// A one-line text box: typing, caret movement, select all and paste.
pub struct SearchField {
    pub query: String,
    caret: usize,
    select_all: bool,
    pub focused: bool,
    /// The island window has keyboard focus (an unfocused input shows no caret).
    pub window_focused: bool,
    /// When the caret last became solid (its blink phase starts here).
    pub epoch: f64,
    focus_look: Prop,
    placeholder: Text,
    text: Text,
    font: Font,
    dwrite: IDWriteFactory6,
}

impl SearchField {
    pub fn new(gfx: &Gfx, placeholder: &str) -> windows::core::Result<SearchField> {
        let dw = &gfx.dwrite;
        let font = Font::new(dw, 12.0, 500.0, 15.0, false, 0.0)?;
        Ok(SearchField {
            query: String::new(),
            caret: 0,
            select_all: false,
            focused: false,
            window_focused: false,
            epoch: 0.0,
            focus_look: Prop::new(0.0),
            placeholder: font.layout(dw, placeholder)?,
            text: font.layout(dw, "")?,
            font,
            dwrite: dw.clone(),
        })
    }

    pub fn focus(&mut self, now: f64) {
        self.focused = true;
        self.epoch = now;
        self.focus_look.set(1.0, t(200.0, Ease::Ease), now);
    }

    pub fn blur(&mut self, now: f64) {
        self.focused = false;
        self.focus_look.set(0.0, t(200.0, Ease::Ease), now);
    }

    /// Empties the text; the focus look is left as it is.
    pub fn reset(&mut self) {
        self.clear();
        self.select_all = false;
        self.focused = false;
    }

    pub fn clear(&mut self) {
        self.query.clear();
        self.caret = 0;
        self.relayout();
    }

    /// A press inside the box at `x`.
    pub fn click(&mut self, x: f32, r: Rect) {
        self.select_all = false;
        let local = x - (r.x + FIELD_PAD);
        let mut best = (0usize, f32::MAX);
        for i in 0..=self.query.chars().count() {
            let d = (if i == 0 { 0.0 } else { self.text.caret_x(i as u32).max(0.0) } - local).abs();
            if d < best.1 {
                best = (i, d);
            }
        }
        self.caret = best.0;
    }

    fn relayout(&mut self) {
        if let Ok(text) = self.font.layout(&self.dwrite, &self.query) {
            self.text = text;
        }
    }

    /// Runs `f` on the text (a select-all is replaced first); true if the query changed.
    fn edit(&mut self, f: impl FnOnce(&mut Vec<char>, &mut usize) -> bool) -> bool {
        let mut chars: Vec<char> = self.query.chars().collect();
        let mut caret = self.caret.min(chars.len());
        let all = std::mem::take(&mut self.select_all);
        if all {
            chars.clear();
            caret = 0;
        }
        if !f(&mut chars, &mut caret) && !all {
            return false;
        }
        self.query = chars.into_iter().collect();
        self.caret = caret;
        self.relayout();
        true
    }

    /// Typed text (WM_CHAR) while focused; true if the query changed.
    pub fn type_char(&mut self, c: char, now: f64) -> bool {
        if !self.focused || c.is_control() {
            return false;
        }
        self.epoch = now;
        self.edit(|chars, caret| {
            chars.insert(*caret, c);
            *caret += 1;
            true
        })
    }

    pub fn paste(&mut self, text: &str, now: f64) -> bool {
        if !self.focused {
            return false;
        }
        self.epoch = now;
        let clean: Vec<char> = text.chars().filter(|c| !c.is_control()).collect();
        self.edit(move |chars, caret| {
            chars.splice(*caret..*caret, clean.iter().copied());
            *caret += clean.len();
            true
        })
    }

    /// Editing keys (only while focused); true if the query changed.
    pub fn key(&mut self, vk: u16, ctrl: bool) -> bool {
        use windows::Win32::UI::Input::KeyboardAndMouse::*;
        if !self.focused {
            return false;
        }
        match VIRTUAL_KEY(vk) {
            VK_BACK | VK_DELETE => {
                let back = vk == VK_BACK.0;
                return self.edit(move |chars, caret| {
                    if back {
                        if *caret == 0 {
                            return false;
                        }
                        *caret -= 1;
                    } else if *caret >= chars.len() {
                        return false;
                    }
                    chars.remove(*caret);
                    true
                });
            }
            VK_LEFT => self.move_to(self.caret.saturating_sub(1)),
            VK_RIGHT => self.move_to((self.caret + 1).min(self.query.chars().count())),
            VK_HOME => self.move_to(0),
            VK_END => self.move_to(self.query.chars().count()),
            VK_A if ctrl => self.select_all = !self.query.is_empty(),
            _ => {}
        }
        false
    }

    fn move_to(&mut self, caret: usize) {
        self.select_all = false;
        self.caret = caret;
    }

    pub fn moving(&self, now: f64) -> bool {
        self.focus_look.moving(now)
    }

    /// When the caret next toggles.
    pub fn caret_due(&self, now: f64, blink: f64) -> Option<f64> {
        (self.focused && self.window_focused).then(|| {
            let k = ((now - self.epoch) / blink).floor() + 1.0;
            self.epoch + k * blink
        })
    }

    /// The 28 DIP tall box at `r`; `search` is the magnifier icon, `reserve` room kept free at the right end.
    #[allow(clippy::too_many_arguments)]
    pub fn paint(&self, p: &Painter, r: Rect, m: Matrix3x2, op: f32, accent: [f32; 3], search: &ID2D1PathGeometry1, reserve: f32, now: f64, blink: f64) {
        let f = self.focus_look.get(now);
        p.with(m);
        // rgba(0,0,0,.34) -> .5 when focused, border accent 55 % when focused.
        let border = blend(white(0.04), mix(accent, 0.55), f, op);
        p.rounded(r, 14.0, gfx::color(0.0, 0.0, 0.0, (0.34 + 0.16 * f) * op), border);
        p.icon(search, r.x + 11.0, r.y + 7.5, 13.0, m, rgb(gfx::T3, op), false);
        let tx = r.x + FIELD_PAD;
        let tw = r.w - FIELD_PAD - 11.0 - reserve;
        p.with(m);
        p.push_clip(Rect::new(tx, r.y, tw, r.h), D2D1_ANTIALIAS_MODE_ALIASED);
        let ty = r.y + (28.0 - 15.0) / 2.0;
        if self.query.is_empty() {
            p.set(rgb(gfx::T3, op));
            self.placeholder.draw(p.dc, p.brush, tx, ty);
        } else {
            if self.select_all && self.focused {
                p.set(mix(accent, 0.45 * op));
                unsafe { p.dc.FillRectangle(&D2D_RECT_F { left: tx, top: ty, right: tx + self.text.width, bottom: ty + 15.0 }, p.brush) };
            }
            p.set(rgb(gfx::T1, op));
            self.text.draw(p.dc, p.brush, tx, ty);
        }
        if self.focused && self.window_focused && ((now - self.epoch) / blink).floor() as i64 % 2 == 0 {
            let cx = tx + if self.caret == 0 { 0.0 } else { self.text.caret_x(self.caret as u32) };
            p.set(rgb(gfx::T1, op));
            unsafe { p.dc.FillRectangle(&D2D_RECT_F { left: cx.round(), top: ty + 1.0, right: cx.round() + 1.0, bottom: ty + 14.0 }, p.brush) };
        }
        p.pop_clip();
    }
}

// ---------------------------------------------------------------- rows and list

/// A row's entrance: 640 ms spring, staggered 35 ms (first 9), after 120 ms.
pub fn row_enter(index: usize, now: f64) -> Prop {
    let delay = index.min(8) as f32 * 35.0 + 120.0;
    let mut enter = Prop::new(0.0);
    enter.set(1.0, td(640.0, Ease::Bounce, delay), now);
    enter
}

/// A row's transform inside the list's: pressed and entering scale about its centre, then the entrance slide.
pub fn row_matrix(r: Rect, press: f32, enter: f32, list: Matrix3x2) -> Matrix3x2 {
    let s = press * (0.96 + 0.04 * enter);
    mul(mul(scale_at(s, s, r.x + r.w / 2.0, r.y + r.h / 2.0), translate(0.0, 10.0 * (1.0 - enter))), list)
}

/// The usual row fill: the cards' resting fill, 4 % more hovered.
pub fn row_fill(hover: f32, op: f32) -> D2D1_COLOR_F {
    white((super::card::FILL_REST + 0.04 * hover) * op)
}

/// A row's background (radius 12) and its 26 DIP leading box; returns the box.
pub fn row_chrome(p: &Painter, r: Rect, fill: D2D1_COLOR_F) -> Rect {
    p.smooth(r, super::card::RADIUS, fill);
    lead_rect(r)
}

/// A row's leading box (icon or thumbnail): 26 x 26 at padding-left 7 (+ border).
pub fn lead_rect(r: Rect) -> Rect {
    Rect::new(r.x + 8.0, r.y + 7.0, 26.0, 26.0)
}

/// The leading box's own background.
pub fn lead_box(p: &Painter, lead: Rect, op: f32) {
    p.set(white(0.085 * op));
    unsafe { p.dc.FillRoundedRectangle(&gfx::rounded(lead.x, lead.y, lead.w, lead.h, 5.0, 5.0), p.brush) };
}

/// Title (15) over an optional detail line (12), centred in the row, after the leading box.
pub fn row_body(p: &Painter, r: Rect, lead: Rect, title: &Text, sub: Option<&Text>, op: f32) {
    let bx = lead.x + 26.0 + 10.0;
    let body_h = if sub.is_some() { 15.0 + 1.0 + 12.0 } else { 15.0 };
    let by = r.y + (r.h - body_h) / 2.0;
    p.set(rgb(gfx::T1, op));
    title.draw(p.dc, p.brush, bx, by);
    if let Some(sub) = sub {
        p.set(rgb(gfx::T3, op));
        sub.draw(p.dc, p.brush, bx, by + 16.0);
    }
}

/// The fonts of a list's rows (name 12, detail 10) and the ellipsis their text is trimmed with.
pub struct RowFonts {
    pub name: Font,
    pub sub: Font,
    pub ellipsis: Option<IDWriteInlineObject>,
}

impl RowFonts {
    pub fn new(dw: &IDWriteFactory6) -> windows::core::Result<RowFonts> {
        let name = Font::new(dw, 12.0, 500.0, 15.0, false, 0.0)?;
        let ellipsis = unsafe { dw.CreateEllipsisTrimmingSign(&name.format) }.ok();
        Ok(RowFonts { name, sub: Font::new(dw, 10.0, 400.0, 12.0, false, 0.0)?, ellipsis })
    }
    pub fn trim(&self, text: &Text, width: f32) {
        trim(text, width, self.ellipsis.as_ref());
    }
}

/// Room a scrolling list leaves for its bar: the 6 px bar plus a 6 px gap before the rows.
pub const BAR_SPACE: f32 = 12.0;

/// The list box under the header, for a panel `size` big.
pub fn list_rect((w, h): (f32, f32)) -> Rect {
    Rect::new(EDGE, 47.0, (w - 2.0 * EDGE).max(0.0), (h - 47.0 - BOTTOM).max(0.0))
}

/// Smooth scrolling of a list: the scroll offset, and the grab offset inside the thumb while its bar is dragged. Every
/// method that needs the scroll's end takes the `list` box and the `total` height of what it holds.
pub struct Scroll(pub Prop, Option<f32>);

impl Scroll {
    pub fn new() -> Scroll {
        Scroll(Prop::new(0.0), None)
    }
    fn max(list: Rect, total: f32) -> f32 {
        (total - list.h).max(0.0)
    }
    fn go(&mut self, target: f32, list: Rect, total: f32, now: f64) {
        self.0.set(target.clamp(0.0, Self::max(list, total)), t(160.0, Ease::EaseOut), now);
    }
    /// Pulls the offset back in when the content got shorter.
    pub fn clamp(&mut self, list: Rect, total: f32) {
        let max = Self::max(list, total);
        if self.0.target() > max {
            self.0.snap(max);
        }
    }
    /// 100 px per wheel notch.
    pub fn wheel(&mut self, delta: i16, list: Rect, total: f32, now: f64) {
        self.go(self.0.target() - delta as f32 / 120.0 * 100.0, list, total, now);
    }
    /// Brings the row at `index` into a view `view_h` tall.
    pub fn show_row(&mut self, index: usize, view_h: f32, list: Rect, total: f32, now: f64) {
        let top = index as f32 * (ROW_H + ROW_GAP);
        let s = self.0.target();
        let target = if top < s { top } else if top + ROW_H > s + view_h { top + ROW_H - view_h } else { s };
        self.go(target, list, total, now);
    }
    /// The 6 px thumb inside `list`, for content `total` tall.
    fn thumb(&self, list: Rect, total: f32, now: f64) -> Rect {
        let h = (list.h * list.h / total).max(18.0);
        Rect::new(list.x + list.w - 6.0, list.y + (list.h - h) * (self.0.get(now) / Self::max(list, total).max(1.0)), 6.0, h)
    }
    /// A press on the bar's track (a little wider than the bar): grabs the thumb where it was pressed, or centres it
    /// under the pointer when pressed beside it. Returns whether the bar took the press.
    pub fn grab(&mut self, list: Rect, total: f32, x: f32, y: f32, now: f64) -> bool {
        let t = self.thumb(list, total, now);
        if total <= list.h || !Rect::new(t.x - 4.0, list.y, t.w + 6.0, list.h).contains(x, y) {
            return false;
        }
        self.1 = Some(if (t.y..t.y + t.h).contains(&y) { y - t.y } else { t.h / 2.0 });
        self.drag(list, total, y);
        true
    }
    /// The pointer moved while the thumb is held: the list follows it directly.
    pub fn drag(&mut self, list: Rect, total: f32, y: f32) {
        if let Some(grab) = self.1 {
            let h = (list.h * list.h / total).max(18.0);
            let k = ((y - grab - list.y) / (list.h - h).max(1.0)).clamp(0.0, 1.0);
            self.0.snap(k * Self::max(list, total));
        }
    }
    pub fn release(&mut self) {
        self.1 = None;
    }
    pub fn dragging(&self) -> bool {
        self.1.is_some()
    }
    /// The 6 px scrollbar inside `list`, for content `total` tall.
    pub fn paint_bar(&self, p: &Painter, list: Rect, total: f32, m: Matrix3x2, op: f32, now: f64) {
        let t = self.thumb(list, total, now);
        p.with(m);
        p.set(white(if self.dragging() { 0.28 } else { 0.18 } * op));
        unsafe { p.dc.FillRoundedRectangle(&gfx::rounded(t.x, t.y, t.w, t.h, 3.0, 3.0), p.brush) };
    }
}

// ---------------------------------------------------------------- empty state

/// Icon, title and a wrapped line, centred in the list.
pub struct Empty {
    pub op: Prop,
    pub scale: Prop,
    /// Title, the wrapped line and its height.
    text: Option<(Text, Text, f32)>,
    title_font: Font,
    sub_font: Font,
}

impl Empty {
    pub fn new(gfx: &Gfx) -> windows::core::Result<Empty> {
        let dw = &gfx.dwrite;
        Ok(Empty { op: Prop::new(0.0), scale: Prop::new(0.94), text: None, title_font: Font::new(dw, 13.0, 600.0, 17.0, false, 0.0)?, sub_font: Font::new(dw, 11.0, 400.0, 15.0, false, 0.0)? })
    }

    pub fn show(&mut self, dwrite: &IDWriteFactory6, title: &str, sub: &str, now: f64) {
        if let (Ok(a), Ok(b)) = (self.title_font.layout(dwrite, title), self.sub_font.layout(dwrite, sub)) {
            let mut metrics = DWRITE_TEXT_METRICS::default();
            unsafe {
                // max-width 280, wrapped and centered.
                let _ = b.layout.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP);
                let _ = b.layout.SetMaxWidth(280.0);
                let _ = b.layout.SetMaxHeight(200.0);
                let _ = b.layout.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
                let _ = b.layout.GetMetrics(&mut metrics);
            }
            self.text = Some((a, b, metrics.height));
        }
        self.op.set(1.0, td(220.0, Ease::Ease, 260.0), now);
        self.scale.set(1.0, td(704.0, Ease::Bounce, 260.0), now);
    }

    /// Shown while `on`, else hidden.
    pub fn set(&mut self, on: bool, dwrite: &IDWriteFactory6, title: &str, sub: &str, now: f64) {
        if on { self.show(dwrite, title, sub, now) } else { self.hide(now) }
    }

    pub fn hide(&mut self, now: f64) {
        self.op.set(0.0, t(90.0, Ease::Ease), now);
        self.scale.set(0.94, t(400.0, Ease::Close), now);
    }

    pub fn moving(&self, now: f64) -> bool {
        self.op.moving(now) || self.scale.moving(now)
    }

    pub fn matrix(&self, list: Rect, now: f64) -> Matrix3x2 {
        let s = self.scale.get(now);
        scale_at(s, s, list.x + list.w / 2.0, list.y + list.h / 2.0)
    }

    pub fn paint(&self, p: &Painter, list: Rect, icon: &ID2D1PathGeometry1, now: f64) {
        let op = self.op.get(now);
        let (Some((title, sub, height)), true) = (&self.text, op > 0.0) else { return };
        let total = 30.0 + 4.0 + 5.0 + 17.0 + 5.0 + height;
        let top = list.y + (list.h - total) / 2.0;
        let m = self.matrix(list, now);
        p.icon(icon, list.x + (list.w - 30.0) / 2.0, top, 30.0, m, rgb(gfx::T3, op), false);
        p.with(m);
        p.set(rgb(gfx::T1, op));
        title.draw(p.dc, p.brush, list.x + (list.w - title.width) / 2.0, top + 39.0);
        p.set(rgb(gfx::T3, op));
        sub.draw(p.dc, p.brush, list.x + (list.w - 280.0) / 2.0, top + 39.0 + 17.0 + 5.0);
    }
}

// ---------------------------------------------------------------- shell icons

/// Properties of a premultiplied BGRA bitmap at 96 dpi.
pub fn bitmap_props(options: D2D1_BITMAP_OPTIONS) -> D2D1_BITMAP_PROPERTIES1 {
    let format = windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
    D2D1_BITMAP_PROPERTIES1 { pixelFormat: D2D1_PIXEL_FORMAT { format, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED }, dpiX: 96.0, dpiY: 96.0, bitmapOptions: options, ..Default::default() }
}

/// A bitmap brush's sampling: clamped, linear.
pub fn sampling() -> D2D1_BITMAP_BRUSH_PROPERTIES1 {
    D2D1_BITMAP_BRUSH_PROPERTIES1 { extendModeX: D2D1_EXTEND_MODE_CLAMP, extendModeY: D2D1_EXTEND_MODE_CLAMP, interpolationMode: D2D1_INTERPOLATION_MODE_LINEAR }
}

/// A device bitmap from premultiplied BGRA pixels.
pub fn make_bitmap(dc: &ID2D1DeviceContext, w: u32, h: u32, bgra: &[u8]) -> Option<ID2D1Bitmap1> {
    unsafe { dc.CreateBitmap(D2D_SIZE_U { width: w, height: h }, Some(bgra.as_ptr().cast()), w * 4, &bitmap_props(D2D1_BITMAP_OPTIONS_NONE)) }.ok()
}

/// Shell icons are drawn this wide, centred in a row's leading box.
pub const SHELL_ICON_DIPS: f32 = 20.0;
/// Icons kept (more than one list of rows).
const SHELL_ICON_CACHE: usize = 64;

struct ShellIcon {
    key: String,
    size: u32,
    /// Kept so the bitmap can be made again on a new device.
    pixels: Vec<u8>,
    bitmap: std::cell::RefCell<Option<ID2D1Bitmap1>>,
}

/// The shell's own icons for file rows (file search, copied files), fetched on the icons thread (`search::win::icons`)
/// and kept by key (an extension, or a path for programs and folders).
#[derive(Default)]
pub struct ShellIcons {
    list: std::collections::VecDeque<ShellIcon>,
}

impl ShellIcons {
    pub fn has(&self, key: &str) -> bool {
        self.list.iter().any(|s| s.key == key)
    }

    /// The (key, path) of `rows` this still lacks and `asked` has not asked for, each key once.
    pub fn wanted<'a>(&self, rows: impl Iterator<Item = (&'a String, &'a std::path::Path)>, asked: &[String]) -> Vec<(String, std::path::PathBuf)> {
        let mut wanted: Vec<(String, std::path::PathBuf)> = Vec::new();
        for (key, path) in rows {
            if !self.has(key) && !asked.contains(key) && !wanted.iter().any(|w| &w.0 == key) {
                wanted.push((key.clone(), path.to_path_buf()));
            }
        }
        wanted
    }

    pub fn insert(&mut self, icon: crate::search::win::icons::Icon) {
        if self.has(&icon.key) {
            return;
        }
        if self.list.len() == SHELL_ICON_CACHE {
            self.list.pop_front();
        }
        self.list.push_back(ShellIcon { key: icon.key, size: icon.size, pixels: icon.bgra, bitmap: std::cell::RefCell::new(None) });
    }

    pub fn clear(&mut self) {
        self.list.clear();
    }

    pub fn drop_gpu(&self) {
        self.list.iter().for_each(|s| drop(s.bitmap.take()));
    }

    /// Draws `key`'s icon centred in `lead` (under the painter's current transform); false until it has arrived.
    pub fn paint(&self, p: &Painter, key: &str, lead: Rect, op: f32) -> bool {
        let Some(shell) = self.list.iter().find(|s| s.key == key) else { return false };
        let mut bitmap = shell.bitmap.borrow_mut();
        if bitmap.is_none() && !shell.pixels.is_empty() {
            *bitmap = make_bitmap(p.dc, shell.size, shell.size, &shell.pixels);
        }
        let Some(bitmap) = &*bitmap else { return false };
        let inset = (lead.w - SHELL_ICON_DIPS) / 2.0;
        let to = D2D_RECT_F { left: lead.x + inset, top: lead.y + inset, right: lead.x + inset + SHELL_ICON_DIPS, bottom: lead.y + inset + SHELL_ICON_DIPS };
        unsafe { p.dc.DrawBitmap(bitmap, Some(&to), op, D2D1_INTERPOLATION_MODE_LINEAR, None, None) };
        true
    }
}

/// A trace field (`PEBL_TRACE`): `r` through `m` on the island at `island`, as its bounding box and opacity.
pub fn trace_field(name: &str, r: Rect, m: Matrix3x2, island: Rect, op: f32) -> String {
    let m = mul(m, translate(island.x, island.y));
    let pts = [r.x, r.x + r.w].map(|x| [r.y, r.y + r.h].map(|y| (x * m.M11 + y * m.M21 + m.M31, x * m.M12 + y * m.M22 + m.M32))).concat();
    let (x0, x1) = pts.iter().fold((f32::MAX, f32::MIN), |a, p| (a.0.min(p.0), a.1.max(p.0)));
    let (y0, y1) = pts.iter().fold((f32::MAX, f32::MIN), |a, p| (a.0.min(p.1), a.1.max(p.1)));
    format!("\"{name}\":[{x0:.2},{y0:.2},{:.2},{:.2},{op:.3}]", x1 - x0, y1 - y0)
}

//! Home tiles: layout, motion, painting and pointer controls.

use super::anim::{Ease, Prop, Spec, t};
use super::gfx::{self, Font, Gfx, Matrix3x2, Rect, Text, d2d, mul, rgb, scale_at, translate};
use windows::Win32::Graphics::Direct2D::{
    Common::D2D1_COLOR_F,
    ID2D1DeviceContext, ID2D1PathGeometry1, ID2D1SolidColorBrush, ID2D1StrokeStyle,
};

pub const PLAYER_SIZE: f32 = 116.0;
/// The tile grid's side padding inside the home card: the panels' content margin, so every view lines up.
pub const PLAYER_LEFT: f32 = super::panel::EDGE;
/// Three 116 DIP columns and the 54 DIP utility column, 12 DIP apart, inside the padding.
pub const HOME_W: f32 = 2.0 * PLAYER_LEFT + 3.0 * PLAYER_SIZE + 3.0 * 12.0 + 54.0;
pub const PLAYER_TOP: f32 = 8.0;
/// The shape of every wide button: a square's width and radius, a 20 px icon and the label in a row.
const FEATURE_H: f32 = 54.0;
/// Between the squares and the buttons below them, and between the two buttons that take a square's place.
const ROW_GAP: f32 = 12.0;
/// The squares are as tall as two buttons and the gap between them, so every edge is shared.
const PLAYER_H: f32 = 2.0 * FEATURE_H + ROW_GAP;
/// The open card's height: the buttons end as far above its bottom edge as the squares start below its top.
pub const CARD_H: f32 = PLAYER_TOP + PLAYER_H + ROW_GAP + FEATURE_H + PLAYER_TOP;
/// Tile corner radius (the original soft corners).
/// Concentric with the shell: its 28 radius less the 16 side margin.
pub(super) const RADIUS: f32 = 12.0;
/// The round knob at the end of the volume and progress fills.
pub const KNOB_R: f32 = 4.5;

/// The progress row of the media square (the lyrics player draws the same): the bar from the left, the elapsed time
/// right-aligned to `right` just above it, the knob coming up while scrubbing. `with` sets a transform.
#[allow(clippy::too_many_arguments)]
pub fn paint_progress(dc: &ID2D1DeviceContext, brush: &ID2D1SolidColorBrush, with: &dyn Fn(Matrix3x2), m: Matrix3x2, bar: Rect, right: f32, frac: f32, knob: f32, elapsed: &Text, op: f32) {
    let set = |c: D2D1_COLOR_F| unsafe { brush.SetColor(&c) };
    with(m);
    set(rgb(super::gfx::T2, op));
    elapsed.draw(dc, brush, right - elapsed.width, bar.y - 4.0);
    let (y, h, r) = (bar.y, bar.h, bar.h / 2.0);
    unsafe {
        set(super::panel::white(0.14 * op));
        dc.FillRoundedRectangle(&gfx::rounded(bar.x, y, bar.w, h, r, r), brush);
        let f = frac.clamp(0.0, 1.0);
        if f > 0.0 {
            // scaleX of a rounded fill, clipped by the bar's rounded box (overflow hidden + inherited radius).
            with(mul(scale_at(f, 1.0, bar.x, y), m));
            set(rgb(super::gfx::T1, op));
            dc.FillRoundedRectangle(&gfx::rounded(bar.x, y, bar.w, h, r / f.max(0.01), r), brush);
        }
        let k = knob.max(0.0);
        if k > 0.0 {
            with(m);
            let r = KNOB_R * k;
            set(rgb(super::gfx::T1, op * k.min(1.0)));
            dc.FillEllipse(&ellipse(bar.x + bar.w * f, bar.y + bar.h / 2.0, r, r), brush);
        }
    }
}
/// The media square's cover thumbnail: its side and its inset from the square's edges, the content edge (border 1 +
/// padding 8; also its corner radius's share).
pub const COVER: f32 = 28.0;
pub const COVER_INSET: f32 = 9.0;
/// The one-pixel hover rise: an ease-out, no overshoot (a bounce on a pixel reads as jitter).
pub(super) const TILE_HOVER: Spec = t(180.0, Ease::EaseOut);
/// Feature-card and standalone-button rim alpha (1 physical px, inset), at rest and hovered.
pub const RIM_REST: f32 = 0.025 * 1.17 * 1.15 * 1.1 * 1.1 * 1.2 * 1.1;
pub const RIM_HOVER: f32 = 0.055 * 1.17 * 1.15 * 1.1 * 1.1 * 1.2 * 1.1;
const TILE_GLOW: Spec = super::anim::CONTROL_HOVER;

pub const ICON_PREV: &str = "M6 5v14M19 6v12L8 12z";
pub const ICON_PLAY: &str = "M8 5v14l11-7z";
pub const ICON_PAUSE: &str = "M7 5h4v14H7zM15 5h4v14h-4z";
pub const ICON_NEXT: &str = "M18 5v14M5 6v12l11-6z";
const ICON_SHOT: &str = "M4 9V5a1 1 0 0 1 1-1h4M15 4h4a1 1 0 0 1 1 1v4M20 15v4a1 1 0 0 1-1 1h-4M9 20H5a1 1 0 0 1-1-1v-4M9.7 8.5h4.6a1.2 1.2 0 0 1 1.2 1.2v4.6a1.2 1.2 0 0 1-1.2 1.2H9.7a1.2 1.2 0 0 1-1.2-1.2V9.7a1.2 1.2 0 0 1 1.2-1.2Z";
const ICON_LENS: &str = "M4 9V5a1 1 0 0 1 1-1h4M15 4h4a1 1 0 0 1 1 1v4M20 15v4a1 1 0 0 1-1 1h-4M9 20H5a1 1 0 0 1-1-1v-4M14.4 11.2a3.2 3.2 0 1 1-6.4 0a3.2 3.2 0 1 1 6.4 0ZM13.6 13.6l2.4 2.4";
const ICON_GEAR: &str = "M19.14 12.94c.04-.31.06-.62.06-.94s-.02-.63-.07-.94l2.03-1.58a.5.5 0 0 0 .12-.64l-1.92-3.32a.5.5 0 0 0-.61-.22l-2.39.96a7.2 7.2 0 0 0-1.63-.94l-.36-2.54A.49.49 0 0 0 13.88 2h-3.76a.49.49 0 0 0-.49.42l-.36 2.54c-.59.23-1.14.55-1.63.94l-2.39-.96a.49.49 0 0 0-.61.22l-1.92 3.32a.49.49 0 0 0 .12.64l2.03 1.58c-.05.31-.08.63-.08.95s.03.64.08.95l-2.03 1.58a.49.49 0 0 0-.12.64l1.92 3.32c.12.2.37.29.61.22l2.39-.96c.49.39 1.04.71 1.63.94l.36 2.54c.04.24.24.42.49.42h3.76c.25 0 .45-.18.49-.42l.36-2.54c.59-.23 1.14-.55 1.63-.94l2.39.96c.24.09.49-.02.61-.22l1.92-3.32a.5.5 0 0 0-.12-.64l-2.02-1.58zM12 15.5a3.5 3.5 0 1 1 0-7 3.5 3.5 0 0 1 0 7z";
pub const ICON_SPEAKER: &str = "M3 9v6h4l5 4V5L7 9z";
pub const ICON_ARC: [&str; 3] = ["M15 9.5a3.5 3.5 0 0 1 0 5", "M17.5 7a7 7 0 0 1 0 10", "M20 4.5a10.5 10.5 0 0 1 0 15"];

/// What the pointer can hit in the open island.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    MediaTitle,
    Prev,
    Toggle,
    Next,
    Shot,
    Clip,
    /// A recent copy in the Clipboard square, by its history id (clip_tile.rs).
    ClipRow(u64),
    Lens,
    VolumeDown,
    VolumeUp,
    Speaker,
    Performance,
    Gear,
    Find,
    Calc,
    /// A control of the Timer tile (countdown.rs, which draws and hit-tests it).
    Timer(super::countdown::Spot),
    /// The progress bar.
    Seek,
    /// Empty space in the media square: opens the lyrics panel.
    Media,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tile {
    Media, Shot, Clip, Find, Timer, Lens, Calc, Gear, Volume, Performance,
}

impl Tile {
    const ALL: [Self; 10] = [Self::Media, Self::Shot, Self::Clip, Self::Find, Self::Timer, Self::Lens, Self::Calc, Self::Gear, Self::Volume, Self::Performance];

    pub fn at(x: f32, y: f32) -> Option<Self> {
        Self::ALL.into_iter().find(|tile| tile.rect().contains(x, y))
    }

    fn rect(self) -> Rect {
        match self {
            Self::Media => Card::media_box(),
            Self::Shot => Card::clip_box(),
            Self::Clip => Card::clip_square(),
            Self::Find => Card::find_box(),
            Self::Timer => Card::timer_box(),
            Self::Lens => Card::lens_box(),
            Self::Calc => Card::calc_box(),
            Self::Gear => Card::utility_box(2),
            Self::Volume => Card::utility_box(1),
            Self::Performance => Card::utility_box(0),
        }
    }
}

/// Opacity + translateY + scale of one entering element (transform-origin = its center unless noted).
struct Enter {
    op: Prop,
    ty: Prop,
    s: Prop,
    /// The closed (translateY, scale).
    rest: (f32, f32),
}

impl Enter {
    fn new(ty: f32, s: f32) -> Enter {
        Enter { op: Prop::new(0.0), ty: Prop::new(ty), s: Prop::new(s), rest: (ty, s) }
    }
    /// Closed: (0, rest) with `closed` timings; open: (1, 0, 1) with `open` timings.
    fn set(&mut self, open: bool, closed: (Spec, Spec), opened: (Spec, Spec), now: f64) {
        let (o, tf) = if open { opened } else { closed };
        self.op.set(if open { 1.0 } else { 0.0 }, o, now);
        self.ty.set(if open { 0.0 } else { self.rest.0 }, tf, now);
        self.s.set(if open { 1.0 } else { self.rest.1 }, tf, now);
    }
    fn moving(&self, now: f64) -> bool {
        self.op.moving(now) || self.ty.moving(now) || self.s.moving(now)
    }
    /// Matrix for a box (x, y, w, h): translateY then scale about the box center.
    fn matrix(&self, b: Rect, now: f64) -> Matrix3x2 {
        let s = self.s.get(now);
        mul(scale_at(s, s, b.x + b.w / 2.0, b.y + b.h / 2.0), translate(0.0, self.ty.get(now)))
    }
}

struct Button {
    hover_bg: Prop,
    press: Prop,
}
impl Button {
    fn new() -> Button {
        Button { hover_bg: Prop::new(0.0), press: Prop::new(1.0) }
    }
}

pub struct Card {
    /// Each tile's entrance, by `Tile as usize`; the media square's inner parts have their own.
    enter: [Enter; Tile::ALL.len()],
    progress: Enter,
    details: Enter,
    controls: Enter,
    buttons: [Button; 13],
    hot_tile: Option<Tile>,
    tile_hover: [Prop; Tile::ALL.len()],
    tile_glow: [Prop; Tile::ALL.len()],
    /// Previous, play/pause, next (shared with the lyrics panel).
    transport: Transport,
    speaker: Speaker,
    pub muted: bool,
    volume_hover: Prop,
    pub volume: f32,
    /// The progress bar is held, at this fraction of the track.
    pub seeking: Option<f32>,
    /// The player takes a new position (and the track has a length).
    pub seekable: bool,
    /// The progress bar's knob, shown under the pointer.
    scrub: Prop,
    /// The media and Clipboard squares' presses (empty space in them opens the lyrics / the full clipboard).
    media_press: Prop,
    clip_press: Prop,
    timer_press: Prop,
    pub hot: Option<Hit>,
    pub pressed: Option<Hit>,
    // text
    small: Font,
    artist_font: Font,
    elapsed: Text,
    audio_level: Text,
    shown_secs: i64,
    shown_volume: i32,
    artist: Text,
    shot_text: Text,
    clip_text: Text,
    lens_text: Text,
    find_text: Text,
    calc_text: Text,
    // icons
    icons: Icons,
    pub progress_frac: f32,
    pub session: bool,
    pub playing: bool,
    pub artist_visible: bool,
    pub error: bool,
    pub can: [bool; 3],
    /// One device pixel in card units (1 / (DPI scale x zoom)), set by the island each frame, for the hover rise.
    pub pixel: std::cell::Cell<f32>,
}

struct Icons {
    prev: ID2D1PathGeometry1,
    play: ID2D1PathGeometry1,
    pause: ID2D1PathGeometry1,
    next: ID2D1PathGeometry1,
    shot: ID2D1PathGeometry1,
    clip: ID2D1PathGeometry1,
    lens: ID2D1PathGeometry1,
    find: ID2D1PathGeometry1,
    calc: ID2D1PathGeometry1,
    gear: ID2D1PathGeometry1,
    speaker: ID2D1PathGeometry1,
    performance: ID2D1PathGeometry1,
    arcs: [ID2D1PathGeometry1; 3],
}

impl Card {
    pub fn new(gfx: &Gfx) -> windows::core::Result<Card> {
        let dw = &gfx.dwrite;
        let path = |d: &str| gfx::svg_path(&gfx.factory, d);
        let card_font = Font::new(dw, 11.0, 600.0, 15.0, false, 0.0)?;
        let small = Font::new(dw, 9.0, 400.0, 12.0, true, 0.0)?;
        let artist_font = Font::new(dw, 10.0, 400.0, 11.0, false, 0.0)?;
        Ok(Card {
            enter: std::array::from_fn(|_| Enter::new(8.0, 0.94)),
            progress: Enter::new(6.0, 0.96),
            details: Enter::new(8.0, 1.0),
            controls: Enter::new(10.0, 0.9),
            buttons: std::array::from_fn(|_| Button::new()),
            hot_tile: None,
            tile_hover: [Prop::new(0.0); Tile::ALL.len()],
            tile_glow: [Prop::new(0.0); Tile::ALL.len()],
            transport: Transport::new(),
            speaker: Speaker::new(),
            muted: false,
            volume_hover: Prop::new(0.0),
            volume: 0.5,
            seeking: None,
            seekable: false,
            scrub: Prop::new(0.0),
            media_press: Prop::new(1.0),
            clip_press: Prop::new(1.0),
            timer_press: Prop::new(1.0),
            hot: None,
            pressed: None,
            elapsed: small.layout(dw, "0:00")?,
            audio_level: small.layout(dw, "50%")?,
            shown_secs: 0,
            shown_volume: 50,
            artist: artist_font.layout(dw, "")?,
            shot_text: card_font.layout(dw, "Screenshot")?,
            clip_text: card_font.layout(dw, "Clipboard")?,
            lens_text: card_font.layout(dw, "Search image")?,
            find_text: card_font.layout(dw, "Search files")?,
            calc_text: card_font.layout(dw, "Calculator")?,
            small,
            artist_font,
            icons: Icons {
                prev: path(ICON_PREV)?,
                play: path(ICON_PLAY)?,
                pause: path(ICON_PAUSE)?,
                next: path(ICON_NEXT)?,
                shot: path(ICON_SHOT)?,
                clip: path(super::clip_tile::ICON_CLIP)?,
                lens: path(ICON_LENS)?,
                find: path(super::panel::ICON_SEARCH)?,
                calc: path(super::calc::ICON_CALC)?,
                gear: path(ICON_GEAR)?,
                speaker: path(ICON_SPEAKER)?,
                performance: path("M4 20V4M4 20h17M8 16v-5M13 16V7M18 16V4")?,
                arcs: [path(ICON_ARC[0])?, path(ICON_ARC[1])?, path(ICON_ARC[2])?],
            },
            progress_frac: 0.0,
            session: false,
            playing: false,
            artist_visible: false,
            error: false,
            can: [false; 3],
            pixel: std::cell::Cell::new(1.0),
        })
    }

    /// styles.css for the open card's elements.
    pub fn style(&mut self, open: bool, view: bool, now: f64) {
        use super::anim::{island_t as t, island_td as td};
        let sp = Ease::spring(open);
        let e = Ease::Ease;
        let closed = |op: f32, tf: f32| (t(op, e), t(tf, sp));
        let opened = |d: f32, tf: f32| (td(220.0, e, d), td(tf, sp, d));
        // The squares enter once the growing glass reaches under them; the media square's own parts follow it.
        self.enter[Tile::Media as usize].set(
            open,
            (t(180.0, Ease::EaseInOut), t(768.0, sp)),
            (td(280.0, Ease::EaseInOut, 100.0), td(768.0, sp, 100.0)),
            now,
        );
        self.progress.set(open, closed(160.0, 500.0), opened(210.0, 640.0), now);
        self.details.set(open, closed(160.0, 500.0), opened(150.0, 640.0), now);
        self.controls.set(open, closed(160.0, 512.0), opened(170.0, 704.0), now);
        self.enter[Tile::Clip as usize].set(open, closed(160.0, 768.0), opened(140.0, 768.0), now);
        // Upper-row actions enter together and leave before the glass reaches them. Whatever reaches low in the card enters
        // once the glass has grown past it, and leaves before the glass shrinks onto it. The two side columns mirror each
        // other: same motion, and they leave together.
        for (tile, delay) in [(Tile::Shot, 280.0), (Tile::Performance, 280.0), (Tile::Lens, 300.0), (Tile::Find, 300.0), (Tile::Calc, 300.0), (Tile::Timer, 300.0), (Tile::Volume, 300.0), (Tile::Gear, 300.0)] {
            self.enter[tile as usize].set(open, closed(60.0, 768.0), opened(delay, 768.0), now);
        }
        if view {
            // A panel view takes over: the home tiles fade and shrink away (110 / 260 ms).
            let away = (t(110.0, e), t(260.0, Ease::EaseOut));
            for el in &mut self.enter {
                el.op.set(0.0, away.0, now);
                el.ty.set(0.0, away.1, now);
                el.s.set(0.94, away.1, now);
            }
        }
        if !open {
            self.hot = None;
            self.pressed = None;
            self.seeking = None;
        }
        self.style_buttons(now);
    }

    fn style_buttons(&mut self, now: f64) {
        for (i, b) in self.buttons.iter_mut().enumerate() {
            let hit = HITS[i];
            let enabled = i > 2 || self.session && self.can[i]; // only the transport (first three) can be disabled
            let hot = enabled && self.hot == Some(hit);
            let pressed = enabled && self.pressed == Some(hit) && hot;
            b.hover_bg.set(if hot { 1.0 } else { 0.0 }, super::anim::CONTROL_HOVER, now);
            // The Clipboard square presses as a whole (clip_press).
            b.press.set_shell(if pressed && hit != Hit::Clip { super::panel::PRESS } else { 1.0 }, super::anim::control_scale(pressed), now);
        }
        let index = |h: Option<Hit>| match h { Some(Hit::Prev) => Some(0), Some(Hit::Toggle) => Some(1), Some(Hit::Next) => Some(2), _ => None };
        let can = self.can.map(|c| self.session && c);
        self.transport.style(can, index(self.hot), index(self.pressed), now);
        let audio = matches!(self.hot, Some(Hit::VolumeDown | Hit::VolumeUp | Hit::Speaker));
        self.volume_hover.set(if audio { 1.0 } else { 0.0 }, t(180.0, Ease::EaseInOut), now);
        let down = self.session && self.hot == Some(Hit::Media) && self.pressed == Some(Hit::Media);
        self.media_press.set_shell(if down { super::panel::PRESS } else { 1.0 }, super::anim::control_scale(down), now);
        let down = self.hot == Some(Hit::Clip) && self.pressed == Some(Hit::Clip);
        self.clip_press.set_shell(if down { super::panel::PRESS } else { 1.0 }, super::anim::control_scale(down), now);
        // The Timer tile's empty space presses the whole tile, as the Clipboard square's does.
        let down = self.hot == Some(Hit::Timer(super::countdown::Spot::Expand)) && self.pressed == self.hot;
        self.timer_press.set_shell(if down { super::panel::PRESS } else { 1.0 }, super::anim::control_scale(down), now);
        let held = self.seeking.is_some() || (self.seekable && self.hot == Some(Hit::Seek));
        let knob = if self.seeking.is_some() { 1.2 } else if held { 1.0 } else { 0.0 };
        self.scrub.set(knob, t(200.0, Ease::EaseOut), now);
    }

    #[cfg(test)]
    pub fn shown_secs(&self) -> i64 {
        self.shown_secs
    }

    pub fn set_seeking(&mut self, at: Option<f32>, now: f64) {
        self.seeking = at;
        self.style_buttons(now);
    }

    /// The progress bar, island-relative.
    pub(super) fn seek_bar() -> Rect {
        let m = Card::media_box();
        Rect::new(m.x + 9.0, m.y + 80.0, 68.0, 4.0)
    }

    /// The fraction of the track under a pointer at island-relative x.
    pub fn seek_at(x: f32) -> f32 {
        let bar = Card::seek_bar();
        ((x - bar.x) / bar.w).clamp(0.0, 1.0)
    }

    pub fn set_pointer(&mut self, hot: Option<Hit>, pressed: Option<Hit>, now: f64) {
        if hot != self.hot || pressed != self.pressed {
            self.hot = hot;
            self.pressed = pressed;
            self.style_buttons(now);
        }
    }

    pub fn set_hot_tile(&mut self, tile: Option<Tile>, now: f64) {
        if self.hot_tile != tile {
            if let Some(old) = self.hot_tile {
                self.tile_hover[old as usize].set(0.0, TILE_HOVER, now);
                self.tile_glow[old as usize].set(0.0, TILE_GLOW, now);
            }
            if let Some(new) = tile {
                self.tile_hover[new as usize].set(1.0, TILE_HOVER, now);
                self.tile_glow[new as usize].set(1.0, TILE_GLOW, now);
            }
            self.hot_tile = tile;
        }
    }

    /// The hover rise: one whole device pixel, so the tile's backing, icon and (pixel-snapped) text move as one, in one
    /// step, instead of drifting apart for a moment.
    pub fn tile_matrix(&self, tile: Tile, now: f64) -> Matrix3x2 {
        translate(0.0, -self.tile_hover[tile as usize].get(now).round() * self.pixel.get())
    }

    fn enter(&self, tile: Tile) -> &Enter {
        &self.enter[tile as usize]
    }

    fn tile_transform(&self, tile: Tile, now: f64) -> Matrix3x2 {
        let m = mul(self.tile_matrix(tile, now), self.enter(tile).matrix(tile.rect(), now));
        let s = match tile { Tile::Media => self.media_press.get(now), Tile::Clip => self.clip_press.get(now), Tile::Timer => self.timer_press.get(now), _ => return m };
        let r = tile.rect();
        mul(scale_at(s, s, r.x + r.w / 2.0, r.y + r.h / 2.0), m)
    }

    pub fn set_volume(&mut self, dw: &windows::Win32::Graphics::DirectWrite::IDWriteFactory6, level: f32, now: f64) {
        self.volume = level.clamp(0.0, 1.0);
        // One, two or three waves by thirds; silent keeps one, crossed by the mute line.
        let v = (self.volume * 100.0).round() as i32;
        if v != self.shown_volume && let Ok(text) = self.small.layout(dw, &format!("{v}%")) {
            self.audio_level = text;
            self.shown_volume = v;
        }
        self.speaker.set(self.volume, self.muted, now);
    }

    pub fn settle_volume(&mut self) {
        self.speaker.settle();
    }

    pub fn set_muted(&mut self, muted: bool, now: f64) {
        self.muted = muted;
        self.speaker.set(self.volume, muted, now);
    }

    pub fn set_media(&mut self, gfx: &Gfx, session: bool, playing: bool, artist: Option<&str>, can: [bool; 3], now: f64) {
        self.session = session;
        self.playing = playing;
        self.can = can;
        let empty = artist.map_or(self.artist.text.is_empty(), str::is_empty);
        if let Some(a) = artist
            && a != self.artist.text
            && let Ok(text) = self.artist_font.layout(&gfx.dwrite, a)
        {
            self.artist = text;
        }
        self.artist_visible = session && !empty;
        self.style_buttons(now);
    }

    pub fn set_artist_text(&mut self, gfx: &Gfx, text: &str) {
        if text != self.artist.text
            && let Ok(t) = self.artist_font.layout(&gfx.dwrite, text)
        {
            self.artist = t;
        }
    }

    /// Progress: elapsed seconds and the fraction; returns true when the text changed.
    pub fn set_progress(&mut self, gfx: &Gfx, now_secs: f64, duration: f64) -> bool {
        self.progress_frac = if duration > 0.0 { (now_secs / duration) as f32 } else { 0.0 };
        let secs = now_secs.floor() as i64;
        if secs != self.shown_secs || self.elapsed.text.is_empty() {
            self.shown_secs = secs;
            if let Ok(text) = self.small.layout(&gfx.dwrite, &format!("{}:{:02}", secs / 60, secs % 60)) {
                self.elapsed = text;
            }
            return true;
        }
        false
    }

    pub fn animating(&self, now: f64) -> bool {
        self.enter.iter().chain([&self.progress, &self.details, &self.controls]).any(|e| e.moving(now))
    }

    /// Hover, press and control motion that stays inside its tile: the moving tiles' boxes (island-relative), repainted alone.
    pub fn local_motion(&self, now: f64) -> Rect {
        let b = |i: usize| self.buttons[i].hover_bg.moving(now) || self.buttons[i].press.moving(now);
        let extra = [
            (Tile::Media, self.transport.moving(now) || self.scrub.moving(now) || self.media_press.moving(now) || b(0) || b(1) || b(2)),
            (Tile::Shot, b(3)), (Tile::Clip, b(4) || self.clip_press.moving(now)), (Tile::Find, b(8)), (Tile::Timer, self.timer_press.moving(now)),
            (Tile::Lens, b(5)), (Tile::Calc, b(9)), (Tile::Gear, b(7)), (Tile::Performance, b(11)),
            (Tile::Volume, self.speaker.moving(now) || self.volume_hover.moving(now) || b(6) || b(10) || b(12)),
        ];
        extra.iter().filter(|(t, e)| *e || self.tile_hover[*t as usize].moving(now) || self.tile_glow[*t as usize].moving(now)).fold(Rect::default(), |r, (t, _)| r.union(t.rect()))
    }

    /// True once every element is fully closed (nothing of the card to paint).
    fn hidden(&self, now: f64) -> bool {
        self.enter.iter().all(|e| e.op.get(now) <= 0.0)
    }

    // ---------------------------------------------------------------- geometry (island-relative, untransformed)

    pub fn media_box() -> Rect {
        Card::card_box(0)
    }
    /// The cover: a thumbnail in the media square's top-right corner, the waveform's mirror at the other end of its row
    /// (same height, same margin); its right edge is the elapsed time's, its corners concentric with the square's.
    pub fn cover_box() -> Rect {
        let m = Card::media_box();
        Rect::new(m.x + m.w - COVER_INSET - COVER, m.y + COVER_INSET, COVER, COVER)
    }
    /// The square of column `i` (media, Clipboard; the third column holds two buttons instead).
    fn card_box(i: usize) -> Rect {
        Rect::new(PLAYER_LEFT + i as f32 * (PLAYER_SIZE + 12.0), PLAYER_TOP, PLAYER_SIZE, PLAYER_H)
    }
    /// A wide button: column 0-2, row 0-1 beside the squares, row 2 below them.
    fn feature_box(column: usize, row: usize) -> Rect {
        Rect { y: PLAYER_TOP + row as f32 * (FEATURE_H + ROW_GAP), h: FEATURE_H, ..Card::card_box(column) }
    }
    /// The Screenshot button (top of the third column).
    pub fn clip_box() -> Rect {
        Card::feature_box(2, 0)
    }
    /// The Clipboard square, beside the media square.
    pub fn clip_square() -> Rect {
        Card::card_box(1)
    }
    /// Under the Clipboard square.
    pub fn find_box() -> Rect {
        Card::feature_box(1, 2)
    }
    /// Under the media square.
    pub fn timer_box() -> Rect {
        Card::feature_box(0, 2)
    }
    pub fn lens_box() -> Rect {
        Card::feature_box(2, 1)
    }
    /// Under Search image.
    pub fn calc_box() -> Rect {
        Card::feature_box(2, 2)
    }
    /// The controls row: centered at the bottom of the media square (padding box = card inset by its 1 px border).
    fn controls_box() -> Rect {
        let m = Card::media_box();
        Rect::new(m.x + 1.0 + 57.0 - 36.0, m.y + m.h - 1.0 - 2.0 - 24.0, 72.0, 24.0)
    }
    fn control_rect(i: usize) -> Rect {
        let c = Card::controls_box();
        Transport::rect(i, c.x, c.y)
    }
    /// Quarter-size utility tiles share their neighbours' rows and the common 12 DIP gap.
    pub fn utility_box(row: usize) -> Rect {
        let b = Card::feature_box(2, row);
        Rect::new(b.x + b.w + ROW_GAP, b.y, FEATURE_H, FEATURE_H)
    }
    /// Artist clip box (`.player-artist`), island-relative.
    pub fn artist_box() -> Rect {
        let m = Card::media_box();
        Rect::new(m.x + 1.0 + 8.0, m.y + 1.0 + 58.0, 98.0, 11.0)
    }

    /// The element under (x, y), island-relative, open layout.
    pub fn hit(&self, x: f32, y: f32) -> Option<Hit> {
        // The bar's target is far taller than its 4 DIPs, and a little past its ends: easy to catch.
        let bar = Card::seek_bar();
        let spots = [
            (Card::control_rect(0), Hit::Prev), (Card::control_rect(1), Hit::Toggle), (Card::control_rect(2), Hit::Next),
            (Rect::new(bar.x - 6.0, bar.y - 8.0, bar.w + 12.0, 20.0), Hit::Seek),
            (Card::clip_square(), Hit::Clip), (Card::clip_box(), Hit::Shot), (Card::lens_box(), Hit::Lens), (Card::find_box(), Hit::Find),
            (Card::calc_box(), Hit::Calc), (Card::media_box(), Hit::Media), (Card::utility_box(0), Hit::Performance), (Card::utility_box(2), Hit::Gear),
        ];
        if let Some((_, hit)) = spots.into_iter().find(|(r, _)| r.contains(x, y)) {
            return Some(hit);
        }
        let audio = Card::utility_box(1);
        if audio.contains(x, y) {
            return Some(if x < audio.x + 18.0 { Hit::VolumeDown } else if x < audio.x + 36.0 { Hit::Speaker } else { Hit::VolumeUp });
        }
        None
    }

    pub fn enabled(&self, hit: Hit) -> bool {
        match hit {
            Hit::Prev => self.session && self.can[0],
            Hit::Toggle => self.session && self.can[1],
            Hit::Next => self.session && self.can[2],
            Hit::Seek => self.session && self.seekable,
            Hit::Media => self.session,
            _ => true,
        }
    }

    /// Rectangles that change when the progress text/bar or the gauges update (island-relative).
    pub fn progress_rect() -> Rect {
        let m = Card::media_box();
        Rect::new(m.x, m.y + 72.0, m.w, 20.0)
    }
    // ---------------------------------------------------------------- painting

    pub fn paint(&self, dc: &ID2D1DeviceContext, brush: &ID2D1SolidColorBrush, round: &ID2D1StrokeStyle, base: Matrix3x2, island: Rect, open: bool, dirty: Rect, accent: [f32; 3], now: f64, paint_artwork: impl FnOnce(Rect, f32, f32)) {
        if !open && self.hidden(now) {
            return;
        }
        // Only what touches the repainted rectangle (entrance transforms move things by a few px: generous margin).
        let touches = |r: Rect| dirty.intersects(Rect::new(island.x + r.x, island.y + r.y, r.w, r.h).inflate(16.0));
        let o = translate(island.x, island.y);
        let set = |c: D2D1_COLOR_F| unsafe { brush.SetColor(&c) };
        let with = |m: Matrix3x2| unsafe { dc.SetTransform(&d2d(mul(mul(m, o), base))) };
        let white = |a: f32| rgb(0xffffff, a);
        let rim = |tile: Tile, r: Rect, op: f32| {
            let width = gfx::foreground_pixel(); let inset = width * 0.5;
            let hover = self.tile_glow[tile as usize].get(now).clamp(0.0, 1.0);
            set(white((RIM_REST + (RIM_HOVER - RIM_REST) * hover) * op));
            gfx::draw_smooth(dc, r.x + inset, r.y + inset, r.w - width, r.h - width, RADIUS - inset, brush, width);
        };
        let card_bg = |tile: Tile, r: Rect, op: f32| {
            let glow = self.tile_glow[tile as usize].get(now) * op * 0.35;
            if glow > 0.0 {
                // Sample the soft falloff outside the tile using the existing brush, with no blur surface.
                for (i, alpha) in [0.13, 0.08, 0.046, 0.023, 0.010, 0.004].into_iter().enumerate() {
                    let offset = 1.0 + 2.0 * i as f32;
                    let edge = r.inflate(offset);
                    let radius = RADIUS + offset;
                    set(gfx::color(accent[0], accent[1], accent[2], alpha * glow));
                    gfx::draw_smooth(dc, edge.x, edge.y, edge.w, edge.h, radius, brush, 2.0);
                }
            }
            set(white((0.03 + 0.04 * self.tile_glow[tile as usize].get(now)) * op));
            gfx::fill_smooth(dc, r.x, r.y, r.w, r.h, RADIUS, brush);
            if tile != Tile::Media { rim(tile, r, op); }
        };
        let icon = |g: &ID2D1PathGeometry1, m: Matrix3x2, color: u32, op: f32, stroke: Option<f32>| unsafe {
            with(m);
            set(rgb(color, op));
            gfx::foreground(dc, brush, || match stroke {
                Some(w) => dc.DrawGeometry(g, brush, w, round),
                None => dc.FillGeometry(g, brush, None),
            });
        };

        // Media square (z-index 1) with its progress, artist and controls.
        let m = Card::media_box();
        let mm = self.tile_transform(Tile::Media, now);
        let mop = self.enter(Tile::Media).op.get(now);
        if mop > 0.0 && touches(m) {
            with(mm);
            card_bg(Tile::Media, m, mop);
            let k = Card::cover_box();
            paint_artwork(k, mop, island.y + (k.y + k.h) * mm.M22 + mm.M32);
            with(mm); rim(Tile::Media, m, mop);
            // Progress (hidden without a session).
            let pop = mop * self.progress.op.get(now);
            if self.session && pop > 0.0 {
                let row = Rect::new(m.x + 9.0, m.y + 76.0, 98.0, 12.0);
                let pm = mul(self.progress.matrix(row, now), mm);
                paint_progress(dc, brush, &with, pm, Card::seek_bar(), row.x + row.w, self.progress_frac, self.scrub.get(now), &self.elapsed, pop);
            }
            // Artist is a compositor layer (island.rs); controls here.
            let cop = mop * self.controls.op.get(now);
            if cop > 0.0 {
                let cm = mul(self.controls.matrix(Card::controls_box(), now), mm);
                let c = Card::controls_box();
                self.transport.paint(dc, brush, round, [&self.icons.prev, &self.icons.play, &self.icons.pause, &self.icons.next], self.playing, (c.x, c.y), cop, self.pixel.get(), |m| mul(mul(mul(m, cm), o), base), now);
            }
        }

        // The Screenshot square, then the wide buttons.
        for (tile, text, g, hit) in [
            (Tile::Shot, &self.shot_text, &self.icons.shot, 3usize),
            (Tile::Clip, &self.clip_text, &self.icons.clip, 4),
            (Tile::Lens, &self.lens_text, &self.icons.lens, 5),
            (Tile::Find, &self.find_text, &self.icons.find, 8),
            (Tile::Calc, &self.calc_text, &self.icons.calc, 9),
        ]
        {
            let b = tile.rect();
            let op = self.enter(tile).op.get(now);
            if op <= 0.0 || !touches(b) {
                continue;
            }
            let button = &self.buttons[hit];
            let s = button.press.get(now);
            // :active scale inside the entrance transform (both about the card's center).
            let cm = mul(scale_at(s, s, b.x + b.w / 2.0, b.y + b.h / 2.0), self.tile_transform(tile, now));
            with(cm);
            card_bg(tile, b, op);
            let (inner_x, inner_y, inner_w, inner_h) = (b.x + 1.0, b.y + 1.0, b.w - 2.0, b.h - 2.0);
            // (The Clipboard square's contents are painted over it, clip_tile.rs.)
            if tile != Tile::Clip {
                // Row: 20 px icon, 8 px gap, text.
                let row_w = 20.0 + 8.0 + text.width;
                let x = inner_x + (inner_w - row_w) / 2.0;
                icon(g, mul(mul(scale_at(20.0 / 24.0, 20.0 / 24.0, 0.0, 0.0), translate(x, inner_y + (inner_h - 20.0) / 2.0)), cm), 0xf3f3f3, op, Some(gfx::icon_stroke(20.0) * 24.0 / 20.0));
                with(cm);
                set(rgb(super::gfx::T1, op));
                text.draw(dc, brush, x + 28.0, inner_y + (inner_h - 15.0) / 2.0);
            }
        }

        // The Timer tile's background; its contents are painted over it (countdown.rs).
        let (tb, op) = (Card::timer_box(), self.enter(Tile::Timer).op.get(now));
        if op > 0.0 && touches(tb) {
            with(self.tile_transform(Tile::Timer, now));
            card_bg(Tile::Timer, tb, op);
        }

        for (tile, index, geometry) in [
            (Tile::Performance, 11, &self.icons.performance),
            (Tile::Gear, 7, &self.icons.gear),
            (Tile::Volume, 6, &self.icons.speaker),
        ] {
            let b = tile.rect();
            let op = self.enter(tile).op.get(now);
            if op <= 0.0 || !touches(b) { continue; }
            let s = if tile == Tile::Volume { 1.0 } else { self.buttons[index].press.get(now) };
            let cm = mul(scale_at(s, s, b.x + b.w / 2.0, b.y + b.h / 2.0), self.tile_transform(tile, now));
            with(cm);
            card_bg(tile, b, op);
            let hover = if tile == Tile::Volume { self.volume_hover.get(now).clamp(0.0, 1.0) } else { 0.0 };
            let size = 20.0 - 8.0 * hover;
            let k = if tile == Tile::Volume { self.buttons[12].press.get(now) } else { 1.0 };
            let center_y = b.y + 27.0 - 4.0 * hover;
            let im = mul(mul(mul(scale_at(size / 24.0, size / 24.0, 0.0, 0.0), translate(b.x + 27.0 - size / 2.0, center_y - size / 2.0)), scale_at(k, k, b.x + 27.0, center_y)), cm);
            let alpha = op;
            if tile == Tile::Volume {
                self.speaker.paint(dc, brush, round, &self.icons.speaker, &self.icons.arcs, mul(mul(im, o), base), 20.0, rgb(0xf3f3f3, alpha), now);
            } else {
                icon(geometry, im, 0xf3f3f3, alpha, if tile == Tile::Gear { None } else { Some(gfx::icon_stroke(20.0) * 24.0 / 20.0) });
            }
            if tile == Tile::Volume {
                if hover > 0.0 {
                    with(cm);
                    set(rgb(super::gfx::T2, op * hover));
                    self.audio_level.draw(dc, brush, b.x + (b.w - self.audio_level.width) / 2.0, b.y + 38.0);
                    for (half, index) in [(0, 6), (1, 10)] {
                        let cx = b.x + 9.0 + half as f32 * 36.0;
                        let k = self.buttons[index].press.get(now);
                        let lift = translate(0.0, -self.buttons[index].hover_bg.get(now).round() * self.pixel.get());
                        with(mul(mul(scale_at(k, k, cx, b.y + 23.0), lift), cm));
                        set(white(op * hover * (0.65 + 0.35 * self.buttons[index].hover_bg.get(now))));
                        gfx::foreground(dc, brush, || unsafe {
                            dc.DrawLine(d2d(gfx::Pt { x: cx - 4.0, y: b.y + 23.0 }), d2d(gfx::Pt { x: cx + 4.0, y: b.y + 23.0 }), brush, 1.5, round);
                            if half == 1 { dc.DrawLine(d2d(gfx::Pt { x: cx, y: b.y + 19.0 }), d2d(gfx::Pt { x: cx, y: b.y + 27.0 }), brush, 1.5, round); }
                        });
                    }
                }
            }
        }
        with(translate(0.0, 0.0));
    }

    /// Trace fields (`"name":[x,y,w,h,opacity]`, window DIPs, transformed bounds, effective opacity) like the probe's.
    pub fn record(&self, island: Rect, now: f64) -> String {
        let o = translate(island.x, island.y);
        let bounds = |r: Rect, m: Matrix3x2| {
            let m = mul(m, o);
            let pts = [(r.x, r.y), (r.x + r.w, r.y), (r.x, r.y + r.h), (r.x + r.w, r.y + r.h)].map(|(x, y)| (x * m.M11 + y * m.M21 + m.M31, x * m.M12 + y * m.M22 + m.M32));
            let (x0, x1) = (pts.iter().map(|p| p.0).fold(f32::MAX, f32::min), pts.iter().map(|p| p.0).fold(f32::MIN, f32::max));
            let (y0, y1) = (pts.iter().map(|p| p.1).fold(f32::MAX, f32::min), pts.iter().map(|p| p.1).fold(f32::MIN, f32::max));
            (x0, y0, x1 - x0, y1 - y0)
        };
        let field = |name: &str, r: Rect, m: Matrix3x2, op: f32| {
            let (x, y, w, h) = bounds(r, m);
            format!("\"{name}\":[{x:.2},{y:.2},{w:.2},{h:.2},{op:.3}]")
        };
        let mm = self.tile_transform(Tile::Media, now);
        let mop = self.enter(Tile::Media).op.get(now);
        let m = Card::media_box();
        let row = Rect::new(m.x + 9.0, m.y + 76.0, 98.0, 12.0);
        let mut out = vec![
            field("media", m, mm, mop),
            field("progress", row, mul(self.progress.matrix(row, now), mm), if self.session { mop * self.progress.op.get(now) } else { 0.0 }),
            field("details", Card::artist_box(), mul(self.details.matrix(Card::artist_box(), now), mm), if self.artist_visible { mop * self.details.op.get(now) } else { 0.0 }),
            field("controls", Card::controls_box(), mul(self.controls.matrix(Card::controls_box(), now), mm), mop * self.controls.op.get(now)),
        ];
        for (name, tile) in [("shot", Tile::Shot), ("clipcard", Tile::Clip), ("lens", Tile::Lens), ("findcard", Tile::Find), ("calccard", Tile::Calc), ("timercard", Tile::Timer), ("volume", Tile::Volume), ("performance", Tile::Performance), ("gear", Tile::Gear)] {
            out.push(field(name, tile.rect(), self.tile_transform(tile, now), self.enter(tile).op.get(now)));
        }
        out.join(",")
    }

    /// The Clipboard square's transform and opacity (its contents follow it).
    pub fn clip_transform(&self, now: f64) -> (Matrix3x2, f32) {
        (self.tile_transform(Tile::Clip, now), self.enter(Tile::Clip).op.get(now))
    }

    /// The Timer tile's transform and opacity (its contents follow it).
    pub fn timer_transform(&self, now: f64) -> (Matrix3x2, f32) {
        (self.tile_transform(Tile::Timer, now), self.enter(Tile::Timer).op.get(now))
    }

    pub fn media_opacity(&self, now: f64) -> f32 {
        self.enter(Tile::Media).op.get(now)
    }

    /// The media square's transform and opacity (the artist layer follows it).
    pub fn media_transform(&self, now: f64) -> (Matrix3x2, f32) {
        let mm = self.tile_transform(Tile::Media, now);
        let details = self.details.matrix(Card::artist_box(), now);
        (mul(details, mm), self.enter(Tile::Media).op.get(now) * self.details.op.get(now))
    }

    pub fn artist(&self) -> &Text {
        &self.artist
    }

    /// `.player-artist` color: about 50 % white, or #d0d0d0 while a control error is shown.
    pub fn artist_gray(&self) -> f32 {
        // T3 (the error reads brighter).
        if self.error { 208.0 } else { (gfx::T3 & 0xff) as f32 }
    }
}

/// Previous, play/pause and next, as both players draw them (the media square, the lyrics panel's header): 20 / 24 / 20
/// circles 4 apart in a 72 x 24 box, filled and outlined icons, a whole-pixel rise and a glow on hover, a press, and
/// a fade to 28 % when the player can't.
pub struct Transport {
    hover: [Prop; 3],
    press: [Prop; 3],
    enabled: [Prop; 3],
}

impl Transport {
    pub const W: f32 = 72.0;
    pub const H: f32 = 24.0;

    pub fn new() -> Transport {
        Transport { hover: std::array::from_fn(|_| Prop::new(0.0)), press: std::array::from_fn(|_| Prop::new(1.0)), enabled: std::array::from_fn(|_| Prop::new(0.28)) }
    }

    /// Button `i` of the box whose top-left is (x, y).
    pub fn rect(i: usize, x: f32, y: f32) -> Rect {
        match i {
            0 => Rect::new(x, y + 2.0, 20.0, 20.0),
            1 => Rect::new(x + 24.0, y, 24.0, 24.0),
            _ => Rect::new(x + 52.0, y + 2.0, 20.0, 20.0),
        }
    }

    /// What the player allows, and the pointer (button indices; a disabled one never lights).
    pub fn style(&mut self, can: [bool; 3], hot: Option<usize>, pressed: Option<usize>, now: f64) {
        for i in 0..3 {
            let over = can[i] && hot == Some(i);
            let down = over && pressed == Some(i);
            self.hover[i].set(if over { 1.0 } else { 0.0 }, super::anim::CONTROL_HOVER, now);
            self.press[i].set_shell(if down { super::panel::PRESS } else { 1.0 }, super::anim::control_scale(down), now);
            self.enabled[i].set(if can[i] { 1.0 } else { 0.28 }, t(160.0, Ease::Ease), now);
        }
    }

    /// Straight to where it is going (nothing on screen to animate).
    pub fn settle(&mut self) {
        for p in self.hover.iter_mut().chain(&mut self.press).chain(&mut self.enabled) {
            p.snap(p.target());
        }
    }

    pub fn moving(&self, now: f64) -> bool {
        self.hover.iter().chain(&self.press).chain(&self.enabled).any(|p| p.moving(now))
    }

    /// `icons`: previous, play, pause, next; `at`: the box's top-left; `pixel`: one device pixel (the rise);
    /// `place`: the box's local transform to the target's.
    #[allow(clippy::too_many_arguments)]
    pub fn paint(&self, dc: &ID2D1DeviceContext, brush: &ID2D1SolidColorBrush, round: &ID2D1StrokeStyle, icons: [&ID2D1PathGeometry1; 4], playing: bool, at: (f32, f32), op: f32, pixel: f32, place: impl Fn(Matrix3x2) -> Matrix3x2, now: f64) {
        for i in 0..3 {
            let r = Transport::rect(i, at.0, at.1);
            let s = self.press[i].get(now);
            let hover = self.hover[i].get(now);
            let lift = translate(0.0, -hover.round() * pixel);
            let bm = mul(scale_at(s, s, r.x + r.w / 2.0, r.y + r.h / 2.0), lift);
            let op = op * self.enabled[i].get(now);
            unsafe {
                dc.SetTransform(&d2d(place(bm)));
                brush.SetColor(&rgb(0xffffff, (0.04 + 0.1 * hover) * op));
                dc.FillEllipse(&ellipse(r.x + r.w / 2.0, r.y + r.h / 2.0, r.w / 2.0, r.h / 2.0), brush);
            }
            // Content box: border 1 + padding 4 (5 for play/pause).
            let pad = if i == 1 { 6.0 } else { 5.0 };
            let size = r.w - 2.0 * pad;
            let g = match i { 0 => icons[0], 1 if playing => icons[2], 1 => icons[1], _ => icons[3] };
            let im = mul(mul(scale_at(size / 24.0, size / 24.0, 0.0, 0.0), translate(r.x + pad, r.y + pad)), bm);
            unsafe {
                dc.SetTransform(&d2d(place(im)));
                brush.SetColor(&rgb(0xf3f3f3, op));
                gfx::foreground(dc, brush, || {
                    dc.FillGeometry(g, brush, None);
                    dc.DrawGeometry(g, brush, gfx::icon_stroke(size) * 24.0 / size, round);
                });
            }
        }
    }
}

/// The speaker glyph of both volume controls (the home Volume tile, the lyrics panel), so they look and move alike: one,
/// two or three waves by thirds of the level, fading; muted or at zero, a line that draws itself across, cut out of the
/// speaker so it reads on any surface.
pub struct Speaker {
    arcs: [Prop; 3],
    slash: Prop,
}

impl Speaker {
    pub fn new() -> Speaker {
        Speaker { arcs: std::array::from_fn(|i| Prop::new(if i < 2 { 1.0 } else { 0.0 })), slash: Prop::new(0.0) }
    }

    pub fn set(&mut self, level: f32, muted: bool, now: f64) {
        let v = (level.clamp(0.0, 1.0) * 100.0).round();
        let shown = if v <= 33.0 { 1 } else if v <= 66.0 { 2 } else { 3 };
        for (i, a) in self.arcs.iter_mut().enumerate() {
            a.set(if shown > i { 1.0 } else { 0.0 }, t(250.0, Ease::Ease), now);
        }
        self.slash.set(if muted || v == 0.0 { 1.0 } else { 0.0 }, t(250.0, Ease::EaseOut), now);
    }

    /// Straight to where it is going (nothing on screen to animate).
    pub fn settle(&mut self) {
        for arc in &mut self.arcs { arc.snap(arc.target()); }
        self.slash.snap(self.slash.target());
    }

    pub fn moving(&self, now: f64) -> bool {
        self.arcs.iter().any(|a| a.moving(now)) || self.slash.moving(now)
    }

    /// `m`: the 24-unit icon box to the target (complete); `size`: its nominal drawn size, for the stroke.
    #[allow(clippy::too_many_arguments)]
    pub fn paint(&self, dc: &ID2D1DeviceContext, brush: &ID2D1SolidColorBrush, round: &ID2D1StrokeStyle, speaker: &ID2D1PathGeometry1, arcs: &[ID2D1PathGeometry1; 3], m: Matrix3x2, size: f32, color: D2D1_COLOR_F, now: f64) {
        use windows::Win32::Graphics::Direct2D::{D2D1_LAYER_PARAMETERS1, D2D1_PRIMITIVE_BLEND_COPY, Common::D2D_RECT_F};
        let stroke = gfx::icon_stroke(size) * 24.0 / size;
        let d = self.slash.get(now).clamp(0.0, 1.0);
        let set = |a: f32| unsafe { brush.SetColor(&D2D1_COLOR_F { a: color.a * a, ..color }) };
        unsafe {
            dc.SetTransform(&d2d(m));
            if d > 0.0 {
                let layer = D2D1_LAYER_PARAMETERS1 { contentBounds: D2D_RECT_F { left: -2.0, top: -2.0, right: 26.0, bottom: 26.0 }, opacity: 1.0, ..Default::default() };
                dc.PushLayer(&layer, None);
            }
            set(1.0);
            gfx::foreground(dc, brush, || dc.FillGeometry(speaker, brush, None));
            for (arc, a) in arcs.iter().zip(&self.arcs) {
                set(a.get(now));
                gfx::foreground(dc, brush, || dc.DrawGeometry(arc, brush, stroke, round));
            }
            if d > 0.0 {
                let (from, to) = (d2d(gfx::Pt { x: 3.0, y: 3.0 }), d2d(gfx::Pt { x: 3.0 + 18.0 * d, y: 3.0 + 18.0 * d }));
                // The gap: cleared out of the layer, then the line in it.
                let blend = dc.GetPrimitiveBlend();
                dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_COPY);
                brush.SetColor(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 });
                dc.DrawLine(from, to, brush, 4.0, round);
                dc.SetPrimitiveBlend(blend);
                set(1.0);
                dc.DrawLine(from, to, brush, 1.5, round);
                dc.PopLayer();
            }
        }
    }
}

/// In the order of `buttons`.
const HITS: [Hit; 13] = [Hit::Prev, Hit::Toggle, Hit::Next, Hit::Shot, Hit::Clip, Hit::Lens, Hit::VolumeDown, Hit::Gear, Hit::Find, Hit::Calc, Hit::VolumeUp, Hit::Performance, Hit::Speaker];


fn ellipse(x: f32, y: f32, rx: f32, ry: f32) -> windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE {
    windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE { point: d2d(gfx::Pt { x, y }), radiusX: rx, radiusY: ry }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buttons_share_every_edge_with_the_squares() {
        let (square, below) = (Card::media_box(), Card::find_box());
        // Two buttons fill a square's height; the row below keeps the same gap and the same margin as above.
        assert_eq!((Card::clip_box().y, Card::lens_box().y + Card::lens_box().h), (square.y, square.y + square.h));
        assert_eq!(Card::lens_box().y - (Card::clip_box().y + Card::clip_box().h), below.y - (square.y + square.h));
        assert_eq!([Card::timer_box().x, below.x, Card::calc_box().x], [square.x, Card::card_box(1).x, Card::clip_box().x]);
        assert_eq!((below.w, below.h), (square.w, Card::clip_box().h));
        assert_eq!(CARD_H - (below.y + below.h), square.y);
    }
}

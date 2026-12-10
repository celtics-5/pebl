//! Lyrics panel: the cover and the playing song's lyrics on a card tinted with the cover's colours. Opens from empty
//! space in the media square. Lyrics come from LRCLIB (synced when it has them), only while the panel is open, and
//! live in memory for the current track only: never on disk, never traced.
use super::anim::{Ease, Prop, t};
use super::card::Transport;
use super::gfx::{self, Font, Gfx, Matrix3x2, Rect, Text, rgb, translate};
use super::panel::{self, EDGE, HEAD_Y, HeadButton, Painter, Part, white};
use std::cell::{Cell, RefCell};
use windows::Win32::Graphics::Direct2D::{
    Common::{D2D_RECT_F, D2D1_GRADIENT_STOP}, D2D1_ANTIALIAS_MODE_ALIASED, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_LAYER_PARAMETERS1, ID2D1BitmapBrush1, ID2D1DeviceContext, ID2D1LinearGradientBrush, ID2D1PathGeometry1,
    ID2D1SolidColorBrush, ID2D1StrokeStyle,
};
use windows::Win32::Graphics::DirectWrite::{DWRITE_TEXT_METRICS, DWRITE_WORD_WRAPPING_WRAP};

/// What LRCLIB has for a track.
#[derive(Clone, Debug, PartialEq)]
pub enum Lyrics {
    /// Lines with their start (seconds), in order.
    Synced(Vec<(f64, String)>),
    Plain(Vec<String>),
    Instrumental,
}

/// `[mm:ss.xx] text` lines; one line may carry several stamps. Tags ([ar:...]) and untimed lines are skipped.
pub fn parse_lrc(lrc: &str) -> Vec<(f64, String)> {
    let mut out = Vec::new();
    for line in lrc.lines() {
        let (mut rest, mut stamps) = (line.trim(), Vec::new());
        while let Some(after) = rest.strip_prefix('[')
            && let Some((tag, tail)) = after.split_once(']')
            && let Some((m, s)) = tag.split_once(':')
            && let (Ok(m), Ok(s)) = (m.trim().parse::<f64>(), s.trim().parse::<f64>())
        {
            stamps.push(m * 60.0 + s);
            rest = tail;
        }
        out.extend(stamps.into_iter().map(|at| (at, rest.trim().to_owned())));
    }
    out.sort_by(|a, b| a.0.total_cmp(&b.0));
    out
}

/// LRCLIB's /api/get reply.
pub fn parse_reply(body: &str) -> Option<Lyrics> {
    parse_record(&serde_json::from_str(body).ok()?)
}

/// One LRCLIB record (an /api/get reply or an /api/search item).
fn parse_record(v: &serde_json::Value) -> Option<Lyrics> {
    if v["instrumental"].as_bool() == Some(true) {
        return Some(Lyrics::Instrumental);
    }
    let synced = v["syncedLyrics"].as_str().map(parse_lrc).unwrap_or_default();
    if !synced.is_empty() {
        return Some(Lyrics::Synced(synced));
    }
    let plain: Vec<String> = v["plainLyrics"].as_str()?.lines().map(|l| l.trim().to_owned()).collect();
    plain.iter().any(|l| !l.is_empty()).then_some(Lyrics::Plain(plain))
}

fn encode(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

/// The best /api/search item: synced over plain, then the closest length; one more than 5 s off is another recording.
pub fn pick(body: &str, duration: Option<f64>) -> Option<Lyrics> {
    let items: Vec<serde_json::Value> = serde_json::from_str(body).ok()?;
    items.iter()
        .filter_map(|v| {
            let off = match (duration, v["duration"].as_f64()) { (Some(d), Some(l)) => (d - l).abs(), _ => 0.0 };
            if off > 5.0 { return None; }
            let lyrics = parse_record(v)?;
            Some((!matches!(lyrics, Lyrics::Synced(_)), off, lyrics))
        })
        .min_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)))
        .map(|(_, _, l)| l)
}

/// Strips what players add to names but LRCLIB doesn't have: "(feat. X)", "[Official Video]", "- Remastered 2011",
/// " - Topic" channels, extra artists; and splits YouTube's "Artist - Title" when the artist is missing or repeated.
pub fn clean(title: &str, artist: &str) -> (String, String) {
    const NOISE: &[&str] = &["feat", "ft.", "official", "video", "audio", "lyric", "visuali", "remaster", "mono", "stereo", "explicit", "version", "live", "edit", "hd", "4k", "mv", "bonus", "deluxe", "single"];
    let noisy = |s: &str| { let s = s.to_ascii_lowercase(); NOISE.iter().any(|n| s.split(|c: char| !c.is_ascii_alphanumeric() && c != '.').any(|w| w.starts_with(n))) };
    let mut artist = artist.trim().trim_end_matches(" - Topic").to_owned();
    let mut title = title.trim().to_owned();
    if let Some((a, t)) = title.split_once(" - ") && (artist.is_empty() || a.eq_ignore_ascii_case(&artist)) {
        (artist, title) = (a.trim().to_owned(), t.trim().to_owned());
    }
    // Bracketed noise, anywhere.
    let mut out = String::new();
    let mut rest = title.as_str();
    while let Some(i) = rest.find(['(', '[']) {
        let close = if rest.as_bytes()[i] == b'(' { ')' } else { ']' };
        let Some(j) = rest[i..].find(close).map(|j| i + j) else { break };
        out.push_str(&rest[..i]);
        if !noisy(&rest[i + 1..j]) { out.push_str(&rest[i..=j]); }
        rest = &rest[j + 1..];
    }
    out.push_str(rest);
    // " - Remastered 2011" style tails, and unbracketed "feat. X".
    if let Some((head, tail)) = out.rsplit_once(" - ") && noisy(tail) { out = head.to_owned(); }
    for cut in [" feat. ", " ft. ", " featuring "] {
        if let Some(i) = out.to_ascii_lowercase().find(cut) { out.truncate(i); }
    }
    for cut in [", ", "; ", " feat. ", " ft. ", " featuring ", " x "] {
        if let Some(i) = artist.to_ascii_lowercase().find(cut) { artist.truncate(i); }
    }
    let squash = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    (squash(&out), squash(&artist))
}

/// Blocking. Ok(None): LRCLIB has nothing; Err: couldn't ask (offline, rate limited), worth asking again later.
/// Exact match (with the length, then without: players and LRCLIB can disagree by more than its 2 s), then a search
/// with cleaned names, then a free-text search.
pub fn fetch(title: &str, artist: &str, duration: Option<f64>) -> Result<Option<Lyrics>, String> {
    let get = |url: String| match super::weather::http_get(&url) {
        Ok(body) => Ok(Some(body)),
        Err(e) if e == "HTTP 404" => Ok(None),
        Err(e) => Err(e),
    };
    let duration = duration.filter(|d| *d > 0.0);
    let base = format!("https://lrclib.net/api/get?track_name={}&artist_name={}", encode(title), encode(artist));
    if let Some(d) = duration && let Some(l) = get(format!("{base}&duration={}", d.round()))?.and_then(|b| parse_reply(&b)) {
        return Ok(Some(l));
    }
    if let Some(l) = get(base)?.and_then(|b| parse_reply(&b)) {
        return Ok(Some(l));
    }
    let (t, a) = clean(title, artist);
    let search = "https://lrclib.net/api/search";
    let by_name = if a.is_empty() { format!("{search}?track_name={}", encode(&t)) } else { format!("{search}?track_name={}&artist_name={}", encode(&t), encode(&a)) };
    if let Some(l) = get(by_name)?.and_then(|b| pick(&b, duration)) {
        return Ok(Some(l));
    }
    Ok(get(format!("{search}?q={}", encode(format!("{t} {a}").trim())))?.and_then(|b| pick(&b, duration)))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Hot {
    Back,
    Prev,
    Toggle,
    Next,
    Speaker,
    /// The volume slider.
    Volume,
    /// The progress bar.
    Seek,
    /// The song title: opens the player, as on the media square.
    Title,
}

/// The panel (island content) size at rest.
const W: f32 = 480.0 + 2.0 * EDGE;
const H: f32 = 222.0;
/// The tiles' own inner padding.
const PAD: f32 = 8.0;
const TEXT_GAP: f32 = 16.0;
const LINE_GAP: f32 = 8.0;
/// The player on the left, in the media square's order: cover, title, artist, progress, controls; as wide as the cover.
const LEFT_W: f32 = 100.0;
/// Room for the elapsed time right of the bar (the media square's proportions: 68 of 98).
const TIME_W: f32 = 30.0;
/// The header (back, title, controls, volume) at the top of the lyrics column.
const HEAD_H: f32 = 28.0;
/// Lines fade over this much toward the column's top and bottom.
const FADE: f32 = 28.0;
const VOLUME_W: f32 = 60.0;
/// The backdrop: this many cover pixels across (of ARTWORK_PX) are blown up to the card, blurred by BLUR at BG_W wide.
/// The blur is ~9 cover px: shapes are only just made out (the part of the cover is guessable), letters don't read.
const ZOOM_PX: f32 = 160.0;
const BG_W: u32 = 240;
const BLUR: f32 = 14.0;
/// No cover: a quiet grey.
const NEUTRAL: [[f32; 3]; 2] = [[0.24, 0.24, 0.25], [0.12, 0.12, 0.13]];

/// The card at rest; while the shell moves it follows the shell (`card_in`) and clips what it holds.
fn card_rect() -> Rect {
    card_in(W, H)
}
fn card_in(w: f32, h: f32) -> Rect {
    let top = HEAD_Y + 1.0;
    Rect::new(EDGE, top, w - 2.0 * EDGE, h - top - panel::BOTTOM)
}
fn left() -> Rect {
    let c = card_rect();
    Rect::new(c.x + PAD, c.y + PAD, LEFT_W, c.h - 2.0 * PAD)
}
fn cover_rect() -> Rect {
    let l = left();
    Rect::new(l.x, l.y, LEFT_W, LEFT_W)
}
/// Under the cover: the title's top (the artist follows).
fn title_y() -> f32 {
    let k = cover_rect();
    k.y + k.h + 8.0
}
/// The progress row under the artist: the bar, the elapsed time at its right, as on the media square.
fn row_cy() -> f32 {
    title_y() + 45.0
}
fn bar_rect() -> Rect {
    let l = left();
    Rect::new(l.x, row_cy() - 2.0, l.w - TIME_W, 4.0)
}
/// The lyrics start this far right of the player: the gap alone separates them.
fn column_x() -> f32 {
    left().x + LEFT_W + 2.0 * TEXT_GAP
}
fn column_right() -> f32 {
    let c = card_rect();
    c.x + c.w - TEXT_GAP
}
/// Where the lines scroll (clipped): right of the player, under the header.
fn column() -> Rect {
    let l = left();
    let (x, top) = (column_x(), l.y + HEAD_H + PAD);
    Rect::new(x, top, column_right() - x, l.y + l.h - top)
}
fn head_cy() -> f32 {
    left().y + HEAD_H / 2.0
}
/// The volume slider, at the header's right end.
fn volume_rect() -> Rect {
    Rect::new(column_right() - VOLUME_W, head_cy() - 2.0, VOLUME_W, 4.0)
}
/// The speaker button, left of the slider.
fn speaker_rect() -> Rect {
    Rect::new(volume_rect().x - 6.0 - 24.0, head_cy() - 12.0, 24.0, 24.0)
}
/// The transport's box (card::Transport): centred along the bottom of the player, as on the media square.
fn transport_at() -> (f32, f32) {
    let l = left();
    (l.x + (l.w - Transport::W) / 2.0, l.y + l.h - Transport::H)
}

/// The transport button a hot spot is, if any.
fn slot(h: Option<Hot>) -> Option<usize> {
    [Hot::Prev, Hot::Toggle, Hot::Next].iter().position(|&b| Some(b) == h)
}

fn clock(secs: i64) -> String {
    format!("{}:{:02}", secs / 60, secs % 60)
}

/// The backdrop bitmap's height: the card's shape at BG_W wide.
fn bg_height() -> u32 {
    let card = card_rect();
    (BG_W as f32 * card.h / card.w).round() as u32
}

/// The card's backdrop for a cover: a close-up of its most colourful part, blurred soft (still recognisably the cover)
/// and dimmed by its brightness so white text reads. Made once per cover, on a context of its own.
fn backdrop(dc: &ID2D1DeviceContext, pixels: &[u8]) -> Option<ID2D1BitmapBrush1> {
    use windows::Win32::Graphics::Direct2D::*;
    use windows::Win32::Graphics::Direct2D::Common::*;
    let side = crate::media::ARTWORK_PX;
    let card = card_rect();
    let bg_h = bg_height();
    let (cw, ch) = (ZOOM_PX, ZOOM_PX * card.h / card.w);
    let (fx, fy, light) = super::accent::focus(pixels, side as usize, cw as usize, ch as usize);
    let full = D2D_RECT_F { left: 0.0, top: 0.0, right: BG_W as f32, bottom: bg_h as f32 };
    unsafe {
        let ctx = dc.GetDevice().ok()?.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE).ok()?;
        let src = ctx.CreateBitmap(D2D_SIZE_U { width: side, height: side }, Some(pixels.as_ptr().cast()), side * 4, &panel::bitmap_props(D2D1_BITMAP_OPTIONS_NONE)).ok()?;
        let size = D2D_SIZE_U { width: BG_W, height: bg_h };
        let mid = ctx.CreateBitmap(size, None, 0, &panel::bitmap_props(D2D1_BITMAP_OPTIONS_TARGET)).ok()?;
        let out = ctx.CreateBitmap(size, None, 0, &panel::bitmap_props(D2D1_BITMAP_OPTIONS_TARGET)).ok()?;
        ctx.SetTarget(&mid);
        ctx.BeginDraw();
        let crop = D2D_RECT_F { left: fx as f32, top: fy as f32, right: fx as f32 + cw, bottom: fy as f32 + ch };
        ctx.DrawBitmap(&src, Some(&full), 1.0, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, Some(&crop), None);
        ctx.EndDraw(None, None).ok()?;
        let blur = ctx.CreateEffect(&CLSID_D2D1GaussianBlur).ok()?;
        blur.SetInput(0, &mid, true);
        blur.SetValue(D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32, D2D1_PROPERTY_TYPE_FLOAT, &BLUR.to_le_bytes()).ok()?;
        blur.SetValue(D2D1_GAUSSIANBLUR_PROP_BORDER_MODE.0 as u32, D2D1_PROPERTY_TYPE_ENUM, &(D2D1_BORDER_MODE_HARD.0 as u32).to_le_bytes()).ok()?;
        ctx.SetTarget(&out);
        ctx.BeginDraw();
        ctx.DrawImage(&blur.GetOutput().ok()?, None, None, D2D1_INTERPOLATION_MODE_LINEAR, D2D1_COMPOSITE_MODE_SOURCE_OVER);
        // Brighter covers are dimmed more: white text over a pale sky still reads, a dark cover keeps its depth.
        let dim = ctx.CreateSolidColorBrush(&gfx::color(0.0, 0.0, 0.0, 0.2 + 0.5 * light), None).ok()?;
        ctx.FillRectangle(&full, &dim);
        ctx.EndDraw(None, None).ok()?;
        ctx.SetTarget(None);
        dc.CreateBitmapBrush(&out, Some(&panel::sampling()), None).ok()
    }
}

struct Line {
    /// Start in seconds (synced only).
    at: f64,
    text: Text,
    top: f32,
    h: f32,
}

/// A title or artist too wide for the column: glides to its end and back with holds between, as everywhere else.
struct Marquee {
    offset: Prop,
    end: f32,
    cycle: f64,
    forward: bool,
}

impl Default for Marquee {
    fn default() -> Self {
        Marquee { offset: Prop::new(0.0), end: 0.0, cycle: 0.0, forward: false }
    }
}

pub struct LyricsPanel {
    pub open: bool,
    pub size: Cell<(f32, f32)>,
    head: Part,
    body: Part,
    title: Text,
    /// "No lyrics" / "Instrumental", or None while asking.
    note: Option<Text>,
    font: Font,
    small: Font,
    // The player.
    name_font: Font,
    meta_font: Font,
    time_font: Font,
    track: Text,
    artist: Text,
    marquee: [Marquee; 2],
    /// The title is a link to the player (when there is one to open): it rises, underlines and presses like the media square's.
    openable: bool,
    title_hover: Prop,
    title_press: Prop,
    underline: RefCell<Option<ID2D1LinearGradientBrush>>,
    elapsed: Text,
    shown_secs: i64,
    frac: f32,
    playing: bool,
    /// Previous, play/pause, next.
    can: [bool; 3],
    seekable: bool,
    /// The bar's knob (1 on hover, 1.2 while dragged), as on the media square.
    scrub: Prop,
    seeking: bool,
    volume: f32,
    muted: bool,
    speaker: super::card::Speaker,
    vol_knob: Prop,
    vol_drag: bool,
    /// Back, speaker.
    buttons: [HeadButton; 2],
    /// Previous, play/pause, next: the media square's own.
    transport: Transport,
    hot: Option<Hot>,
    /// Previous, play, pause, next.
    icons: [ID2D1PathGeometry1; 4],
    speaker_icon: ID2D1PathGeometry1,
    waves: [ID2D1PathGeometry1; 3],
    /// The track the lines are for (or being fetched for): a late reply for another one is dropped.
    pub key: Option<String>,
    /// The last ask got no answer.
    pub failed: bool,
    synced: bool,
    lines: Vec<Line>,
    total: f32,
    current: Option<usize>,
    scroll: Prop,
    lines_op: Prop,
    /// The cover (made into the backdrop at the next paint), the backdrop, the one it fades from, and how far.
    cover: Option<std::sync::Arc<[u8]>>,
    backdrop: RefCell<Option<ID2D1BitmapBrush1>>,
    /// Whether the backdrop was made (or failed) for this cover: a failure is not retried every frame.
    backdrop_tried: Cell<bool>,
    old: RefCell<Option<ID2D1BitmapBrush1>>,
    neutral: RefCell<Option<ID2D1LinearGradientBrush>>,
    mix: Prop,
    cover_op: Prop,
    /// The backdrop's own opacity: it comes and goes with the panel but dissolves slowly, under the returning home card.
    wash: Prop,
}

impl LyricsPanel {
    pub fn new(gfx: &Gfx) -> windows::core::Result<Self> {
        let dw = &gfx.dwrite;
        let heading = Font::new(dw, 13.0, 600.0, 17.0, false, 0.0)?;
        let name_font = Font::new(dw, 13.0, 600.0, 16.0, false, 0.0)?;
        let meta_font = Font::new(dw, 12.0, 400.0, 15.0, false, 0.0)?;
        // The media square's time font.
        let time_font = Font::new(dw, 9.0, 400.0, 12.0, true, 0.0)?;
        let path = |d: &str| gfx::svg_path(&gfx.factory, d);
        use super::card::{ICON_ARC, ICON_NEXT, ICON_PAUSE, ICON_PLAY, ICON_PREV, ICON_SPEAKER};
        Ok(Self {
            open: false,
            size: Cell::new((0.0, 0.0)),
            head: panel::part(-8.0, 0.97),
            body: panel::part(10.0, 0.98),
            title: heading.layout(dw, "Lyrics")?,
            note: None,
            font: Font::new(dw, 15.0, 600.0, 21.0, false, 0.0)?,
            small: Font::new(dw, 13.0, 400.0, 17.0, false, 0.0)?,
            track: name_font.layout(dw, "")?,
            artist: meta_font.layout(dw, "")?,
            marquee: Default::default(),
            openable: false,
            title_hover: Prop::new(0.0),
            title_press: Prop::new(1.0),
            underline: RefCell::new(None),
            elapsed: time_font.layout(dw, "")?,
            shown_secs: -1,
            frac: 0.0,
            playing: false,
            can: [false; 3],
            seekable: false,
            scrub: Prop::new(0.0),
            seeking: false,
            volume: 0.0,
            muted: false,
            speaker: super::card::Speaker::new(),
            vol_knob: Prop::new(0.0),
            vol_drag: false,
            buttons: std::array::from_fn(|_| HeadButton::new()),
            transport: Transport::new(),
            hot: None,
            icons: [path(ICON_PREV)?, path(ICON_PLAY)?, path(ICON_PAUSE)?, path(ICON_NEXT)?],
            speaker_icon: path(ICON_SPEAKER)?,
            waves: [path(ICON_ARC[0])?, path(ICON_ARC[1])?, path(ICON_ARC[2])?],
            name_font,
            meta_font,
            time_font,
            key: None,
            failed: false,
            synced: false,
            lines: Vec::new(),
            total: 0.0,
            current: None,
            scroll: Prop::new(0.0),
            lines_op: Prop::new(0.0),
            cover: None,
            backdrop: RefCell::new(None),
            backdrop_tried: Cell::new(false),
            old: RefCell::new(None),
            neutral: RefCell::new(None),
            mix: Prop::new(1.0),
            cover_op: Prop::new(1.0),
            wash: Prop::new(0.0),
        })
    }

    pub fn show(&mut self, now: f64) {
        self.open = true;
        panel::part_in(&mut self.head, 150.0, now);
        panel::part_in(&mut self.body, 60.0, now);
        self.wash.set(1.0, super::anim::island_td(220.0, Ease::Ease, 60.0), now);
    }

    /// Leaves like every other panel (panel::part_out); the card fades as one layer (paint).
    pub fn hide(&mut self, now: f64) {
        self.open = false;
        self.hot = None;
        panel::part_out(&mut self.head, now);
        panel::part_out(&mut self.body, now);
        // Most of the colour goes early, then a short tail: soft, but out of the returning card's way.
        self.wash.set(0.0, t(260.0, Ease::Bezier(0.2, 0.8, 0.2, 1.0)), now);
    }

    pub fn visible(&self, now: f64) -> bool {
        self.head.0.get(now) > 0.0 || self.body.0.get(now) > 0.0 || self.wash.get(now) > 0.0
    }

    pub fn animating(&self, now: f64) -> bool {
        panel::part_moving(&self.head, now) || panel::part_moving(&self.body, now)
            || self.buttons.iter().any(|b| b.moving(now)) || self.speaker.moving(now) || self.transport.moving(now)
            || (self.visible(now) && [&self.scroll, &self.lines_op, &self.mix, &self.cover_op, &self.scrub, &self.vol_knob, &self.marquee[0].offset, &self.marquee[1].offset, &self.title_hover, &self.title_press, &self.wash].iter().any(|p| p.moving(now)))
    }

    /// What plays and what the player allows. Returns which of title and artist changed (their marquees restart).
    pub fn set_track(&mut self, gfx: &Gfx, title: &str, artist: &str, playing: bool, can: [bool; 3], seekable: bool, openable: bool, now: f64) -> [bool; 2] {
        self.openable = openable;
        self.transport.style(can, slot(self.hot), None, now);
        let mut changed = [false; 2];
        if self.track.text != title && let Ok(text) = self.name_font.layout(&gfx.dwrite, title) {
            self.track = text;
            changed[0] = true;
        }
        if self.artist.text != artist && let Ok(text) = self.meta_font.layout(&gfx.dwrite, artist) {
            self.artist = text;
            changed[1] = true;
        }
        (self.playing, self.can, self.seekable) = (playing, can, seekable);
        changed
    }

    /// Opening: the transport shows what the player allows at once.
    pub fn settle_transport(&mut self) {
        self.transport.settle();
    }

    /// Where the track is (the times change once a second).
    pub fn set_progress(&mut self, gfx: &Gfx, secs: f64, duration: f64) {
        self.frac = if duration > 0.0 { (secs / duration).clamp(0.0, 1.0) as f32 } else { 0.0 };
        let whole = secs.floor() as i64;
        if whole != self.shown_secs {
            self.shown_secs = whole;
            if let Ok(t) = self.time_font.layout(&gfx.dwrite, &clock(whole)) { self.elapsed = t; }
        }
    }

    /// The level and mute; the speaker animates to them like the home Volume tile's (`settle`: straight there).
    pub fn set_volume(&mut self, level: f32, muted: bool, settle: bool, now: f64) {
        (self.volume, self.muted) = (level.clamp(0.0, 1.0), muted);
        self.speaker.set(self.volume, muted, now);
        if settle {
            self.speaker.settle();
        }
    }

    /// The fraction of the track under panel x.
    pub fn seek_frac(&self, x: f32) -> f32 {
        let bar = bar_rect();
        ((x - bar.x) / bar.w).clamp(0.0, 1.0)
    }

    /// The volume under panel x.
    pub fn volume_at(&self, x: f32) -> f32 {
        let r = volume_rect();
        ((x - r.x) / r.w).clamp(0.0, 1.0)
    }

    // ---- marquees (0 = title, 1 = artist), stepped by the island's timers

    /// Back to rest; returns when to start gliding, if the text overflows.
    pub fn marquee_start(&mut self, k: usize) -> Option<f64> {
        let width = if k == 0 { self.track.width } else { self.artist.width };
        let overflow = width - LEFT_W;
        self.marquee[k] = Marquee::default();
        if overflow <= 1.0 {
            return None;
        }
        let m = &mut self.marquee[k];
        m.cycle = ((overflow / 14.0 + 3.0) as f64 * 1000.0).max(4000.0);
        m.end = -(overflow + 4.0);
        Some(m.cycle * 0.18)
    }

    /// A glide to the end (or back), then a hold: returns the next step and its delay.
    pub fn marquee_step(&mut self, k: usize, phase: super::island::Phase, now: f64) -> Option<(super::island::Phase, f64)> {
        use super::island::Phase;
        let m = &mut self.marquee[k];
        if m.cycle <= 0.0 {
            return None;
        }
        match phase {
            Phase::Forward | Phase::Back => {
                m.forward = phase == Phase::Forward;
                let dur = (m.cycle * 0.64).max(600.0);
                m.offset.set(if m.forward { m.end } else { 0.0 }, t(dur as f32, Ease::EaseInOut), now);
                Some((Phase::Glided, dur))
            }
            Phase::Glided => Some((if m.forward { Phase::Back } else { Phase::Forward }, m.cycle * 0.36)),
            Phase::Start => None,
        }
    }

    /// A new track (or none): its lines go until its reply arrives.
    pub fn ask(&mut self, key: Option<String>) {
        self.key = key;
        self.failed = false;
        self.lines.clear();
        self.note = None;
        self.current = None;
        self.lines_op = Prop::new(0.0);
    }

    /// The reply for `key` (Ok(None): LRCLIB has nothing; Err: no answer, asked again when the panel next opens).
    pub fn set(&mut self, gfx: &Gfx, key: &str, lyrics: Result<Option<Lyrics>, String>, now: f64) {
        if self.key.as_deref() != Some(key) {
            return;
        }
        self.failed = lyrics.is_err();
        let lyrics = lyrics.unwrap_or(None);
        let dw = &gfx.dwrite;
        let (width, mut top) = (column().w, 0.0);
        let wrap = |s: &str| -> Option<(Text, f32)> {
            let text = self.font.layout(dw, if s.is_empty() { "\u{266A}" } else { s }).ok()?;
            let mut m = DWRITE_TEXT_METRICS::default();
            unsafe {
                text.layout.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP).ok()?;
                text.layout.SetMaxWidth(width).ok()?;
                text.layout.GetMetrics(&mut m).ok()?;
            }
            Some((text, m.height))
        };
        let instrumental = matches!(lyrics, Some(Lyrics::Instrumental));
        self.synced = matches!(lyrics, Some(Lyrics::Synced(_)));
        let rows: Vec<(f64, String)> = match lyrics {
            Some(Lyrics::Synced(lines)) => lines,
            Some(Lyrics::Plain(lines)) => lines.into_iter().map(|l| (0.0, l)).collect(),
            _ => Vec::new(),
        };
        self.lines = rows.iter().filter_map(|(at, s)| {
            let (text, h) = wrap(s)?;
            let line = Line { at: *at, text, top, h };
            top += h + LINE_GAP;
            Some(line)
        }).collect();
        self.total = (top - LINE_GAP).max(0.0);
        self.note = if self.lines.is_empty() { self.small.layout(dw, if self.failed { "Couldn't load lyrics" } else if instrumental { "Instrumental" } else { "No lyrics" }).ok() } else { None };
        self.current = None;
        self.scroll = Prop::new(if self.synced { self.centre(0) } else { 0.0 });
        self.lines_op = Prop::new(0.0);
        self.lines_op.set(1.0, t(260.0, Ease::EaseOut), now);
    }

    /// The scroll that puts line `i` in the middle of the column.
    fn centre(&self, i: usize) -> f32 {
        self.lines.get(i).map_or(0.0, |l| l.top + l.h / 2.0 - column().h / 2.0)
    }

    /// The track is at `secs`: light its line. Returns whether the lit line changed, and when the next one starts
    /// (synced lyrics only).
    pub fn at(&mut self, secs: f64, now: f64) -> (bool, Option<f64>) {
        if !self.synced || self.lines.is_empty() {
            return (false, None);
        }
        let current = self.lines.iter().rposition(|l| l.at <= secs);
        let changed = current != self.current;
        if changed {
            self.current = current;
            self.scroll.set(self.centre(current.unwrap_or(0)), t(420.0, Ease::EaseOut), now);
        }
        (changed, self.lines.get(current.map_or(0, |i| i + 1)).map(|l| l.at))
    }

    /// Plain lyrics scroll by the wheel (synced ones follow the song).
    pub fn wheel(&mut self, delta: i16, now: f64) {
        if self.synced || self.lines.is_empty() {
            return;
        }
        let max = (self.total - column().h).max(0.0);
        let to = (self.scroll.target() - f32::from(delta) / 120.0 * 48.0).clamp(0.0, max);
        self.scroll.set(to, t(220.0, Ease::EaseOut), now);
    }

    /// A new cover (None: none): its backdrop is made at the next paint and fades in over the old one.
    pub fn set_cover(&mut self, cover: Option<std::sync::Arc<[u8]>>, animate: bool, now: f64) {
        let same = match (&self.cover, &cover) { (Some(a), Some(b)) => std::sync::Arc::ptr_eq(a, b), (None, None) => true, _ => false };
        if same && self.backdrop.borrow().is_some() == self.cover.is_some() {
            return;
        }
        *self.old.get_mut() = if animate { self.backdrop.get_mut().take() } else { None };
        *self.backdrop.get_mut() = None;
        self.backdrop_tried.set(false);
        self.cover = cover;
        self.mix = Prop::new(0.0);
        self.cover_op = Prop::new(0.0);
        if animate {
            self.mix.set(1.0, t(400.0, Ease::EaseOut), now);
            self.cover_op.set(1.0, t(260.0, Ease::EaseOut), now);
        } else {
            self.mix.snap(1.0);
            self.cover_op.snap(1.0);
        }
    }

    /// Top of the lyrics column, level with the cover's top.
    fn back_rect() -> Rect {
        Rect::new(column_x() - 6.0, left().y, HEAD_H, HEAD_H)
    }

    /// Panel-relative hit test.
    pub fn hit(&self, x: f32, y: f32) -> Option<Hot> {
        if !self.open {
            return None;
        }
        if Self::back_rect().inflate(4.0).contains(x, y) {
            return Some(Hot::Back);
        }
        let (tx, ty) = transport_at();
        for (i, hot) in [Hot::Prev, Hot::Toggle, Hot::Next].into_iter().enumerate() {
            if self.can[i] && Transport::rect(i, tx, ty).inflate(2.0).contains(x, y) {
                return Some(hot);
            }
        }
        if speaker_rect().inflate(2.0).contains(x, y) {
            return Some(Hot::Speaker);
        }
        let v = volume_rect();
        if Rect::new(v.x - 6.0, v.y - 10.0, v.w + 12.0, 24.0).contains(x, y) {
            return Some(Hot::Volume);
        }
        if self.openable && self.title_rect().contains(x, y) {
            return Some(Hot::Title);
        }
        let bar = bar_rect();
        (self.seekable && Rect::new(bar.x - 6.0, bar.y - 8.0, bar.w + 12.0, 20.0).contains(x, y)).then_some(Hot::Seek)
    }

    /// The title's visible text (a little taller, easy to catch).
    fn title_rect(&self) -> Rect {
        Rect::new(left().x, title_y() - 2.0, self.track.width.min(LEFT_W), self.name_font.line + 2.0)
    }

    /// Whether (panel x, y) is over the volume controls (the wheel there changes the volume).
    pub fn over_volume(&self, x: f32, y: f32) -> bool {
        matches!(self.hit(x, y), Some(Hot::Speaker | Hot::Volume))
    }

    /// The pointer, and what is held: the bar (`seeking`) or the slider (`vol_drag`) keep their knobs up wherever it goes.
    pub fn set_pointer(&mut self, hot: Option<Hot>, pressed: Option<Hot>, seeking: bool, vol_drag: bool, now: f64) {
        self.hot = hot;
        (self.seeking, self.vol_drag) = (seeking, vol_drag);
        for (b, h) in self.buttons.iter_mut().zip([Hot::Back, Hot::Speaker]) {
            b.aim(h, hot, pressed, now);
        }
        self.transport.style(self.can, slot(hot), slot(pressed), now);
        let (over, down) = (hot == Some(Hot::Title), hot == Some(Hot::Title) && pressed == Some(Hot::Title));
        self.title_hover.set(if over { 1.0 } else { 0.0 }, super::card::TILE_HOVER, now);
        self.title_press.set(if down { panel::PRESS } else { 1.0 }, super::anim::control_scale(down), now);
        let knob = |held: bool, over: bool| if held { 1.2 } else if over { 1.0 } else { 0.0 };
        self.scrub.set(knob(seeking, self.seekable && hot == Some(Hot::Seek)), t(200.0, Ease::EaseOut), now);
        self.vol_knob.set(knob(vol_drag, hot == Some(Hot::Volume)), t(200.0, Ease::EaseOut), now);
    }

    /// Releases the device brushes (the backdrop is made again from the cover).
    pub fn drop_gpu(&self) {
        self.underline.take();
        self.backdrop.take();
        self.backdrop_tried.set(false);
        self.old.take();
        self.neutral.take();
    }

    /// The neutral card (no cover).
    fn neutral(&self, dc: &ID2D1DeviceContext) -> Option<ID2D1LinearGradientBrush> {
        let mut slot = self.neutral.borrow_mut();
        if slot.is_none() {
            let stop = |position: f32, c: [f32; 3]| D2D1_GRADIENT_STOP { position, color: gfx::color(c[0], c[1], c[2], 1.0) };
            *slot = super::island::linear_brush(dc, &[stop(0.0, NEUTRAL[0]), stop(1.0, NEUTRAL[1])]).ok();
        }
        slot.clone()
    }

    /// The coloured card under everything (painted before the home card, so returning tiles come back over it).
    pub fn paint_backdrop(&self, dc: &ID2D1DeviceContext, brush: &ID2D1SolidColorBrush, base: Matrix3x2, island: Rect, round: &ID2D1StrokeStyle, now: f64) {
        let wash = self.wash.get(now).clamp(0.0, 1.0);
        if wash <= 0.0 {
            return;
        }
        let p = Painter { dc, brush, round, origin: translate(island.x, island.y), base, accent: None };
        let c = card_in(island.w, island.h);
        p.with(panel::part_matrix(&self.body, c, now));
        // The card: the cover's blurred close-up (the new one fading in over the old), or a quiet grey.
        let r = super::card::RADIUS;
        if !self.backdrop_tried.replace(true) && let Some(cover) = &self.cover {
            *self.backdrop.borrow_mut() = backdrop(dc, cover);
        }
        let mix = self.mix.get(now).clamp(0.0, 1.0);
        let (sx, sy) = (c.w / BG_W as f32, c.h / bg_height() as f32);
        let fill = |b: &ID2D1BitmapBrush1, op: f32| unsafe {
            let op = op * wash;
            b.SetOpacity(op);
            b.SetTransform(&gfx::d2d(gfx::mul(gfx::scale_at(sx, sy, 0.0, 0.0), translate(c.x, c.y))));
            gfx::fill_smooth(dc, c.x, c.y, c.w, c.h, r, b);
        };
        match (self.old.borrow().as_ref(), self.backdrop.borrow().as_ref()) {
            (old, Some(new)) => {
                if let Some(old) = old.filter(|_| mix < 1.0) { fill(old, 1.0); }
                fill(new, mix);
            }
            (Some(old), None) => fill(old, 1.0),
            (None, None) => if let Some(g) = self.neutral(dc) {
                unsafe {
                    g.SetStartPoint(gfx::d2d(gfx::Pt { x: c.x, y: c.y }));
                    g.SetEndPoint(gfx::d2d(gfx::Pt { x: c.x + c.w, y: c.y + c.h }));
                    g.SetOpacity(wash);
                }
                gfx::fill_smooth(dc, c.x, c.y, c.w, c.h, r, &g);
            },
        }
        let px = gfx::foreground_pixel();
        p.set(white(super::card::RIM_REST * wash));
        gfx::draw_smooth(dc, c.x + px / 2.0, c.y + px / 2.0, c.w - px, c.h - px, r - px / 2.0, brush, px);

        p.reset();
    }

    #[allow(clippy::too_many_arguments)]
    pub fn paint(&self, dc: &ID2D1DeviceContext, brush: &ID2D1SolidColorBrush, base: Matrix3x2, island: Rect, round: &ID2D1StrokeStyle, art: Option<ID2D1BitmapBrush1>, now: f64) {
        self.size.set((island.w, island.h));
        let fade = self.body.0.get(now);
        if !self.visible(now) || fade <= 0.0 {
            return;
        }
        let p = Painter { dc, brush, round, origin: translate(island.x, island.y), base, accent: None };
        // The card follows the shell; what it holds stays laid out for the open size and is clipped to it.
        let c = card_in(island.w, island.h);
        let bm = panel::part_matrix(&self.body, c, now);
        p.with(bm);
        // Fading or squeezed, the whole card goes through one layer: one opacity, nothing showing through anything.
        let layered = fade < 0.999 || c.h < card_rect().h - 0.5 || c.w < card_rect().w - 0.5;
        if layered {
            let layer = D2D1_LAYER_PARAMETERS1 {
                contentBounds: D2D_RECT_F { left: c.x, top: c.y, right: c.x + c.w, bottom: c.y + c.h },
                maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                maskTransform: gfx::d2d(translate(0.0, 0.0)),
                opacity: fade,
                ..Default::default()
            };
            unsafe { dc.PushLayer(&layer, None) };
        }

        // The cover, its corners concentric with the card's (as the media square's thumbnail is with its tile).
        let k = cover_rect();
        let cover_r = super::card::RADIUS - PAD;
        match art {
            Some(art) => unsafe {
                let s = k.h / crate::media::ARTWORK_PX as f32;
                art.SetOpacity(self.cover_op.get(now));
                art.SetTransform(&gfx::d2d(gfx::mul(gfx::scale_at(s, s, 0.0, 0.0), translate(k.x + (k.w - k.h) / 2.0, k.y))));
                gfx::fill_smooth(dc, k.x, k.y, k.w, k.h, cover_r, &art);
            },
            None => {
                p.set(white(0.06));
                gfx::fill_smooth(dc, k.x, k.y, k.w, k.h, cover_r, brush);
            }
        }

        // Title and artist under the cover, scrolling when too wide; the bar and the times under them.
        let l = left();
        // The title: a link to the player, rising a whole pixel with a fading underline and pressing in, as on the media square.
        let hover = self.title_hover.get(now).clamp(0.0, 1.0);
        let k = self.title_press.get(now);
        let tr = self.title_rect();
        let tm = gfx::mul(gfx::mul(gfx::scale_at(k, k, tr.x + tr.w / 2.0, tr.y + tr.h / 2.0), translate(0.0, -hover.round() * gfx::foreground_pixel())), bm);
        for (i, text, y, tone, m) in [(0, &self.track, title_y(), gfx::T1, tm), (1, &self.artist, title_y() + self.name_font.line, gfx::T2, bm)] {
            p.with(m);
            p.push_clip(Rect::new(l.x, y - 2.0, l.w, 20.0), D2D1_ANTIALIAS_MODE_ALIASED);
            p.set(rgb(tone, 1.0));
            text.draw(dc, brush, l.x + self.marquee[i].offset.get(now), y);
            p.pop_clip();
        }
        if hover > 0.0 {
            p.with(tm);
            panel::link_underline(dc, &self.underline, tr.x, title_y() + self.name_font.cap_top + self.name_font.cap_h + 3.0, tr.w, 0.75 * gfx::foreground_pixel(), hover);
        }
        p.with(bm);
        super::card::paint_progress(dc, brush, &|m| p.with(m), bm, bar_rect(), l.x + l.w, self.frac, self.scrub.get(now), &self.elapsed, 1.0);

        let (base, origin) = (p.base, p.origin);
        self.transport.paint(dc, brush, round, [&self.icons[0], &self.icons[1], &self.icons[2], &self.icons[3]], self.playing, transport_at(), 1.0, gfx::foreground_pixel(), |m| gfx::mul(gfx::mul(gfx::mul(m, bm), origin), base), now);

        // Header over the lyrics: back and title on the left, volume on the right.
        // (Inside the layer the card's fade is already applied.)
        let hop = if layered { (self.head.0.get(now) / fade).min(1.0) } else { self.head.0.get(now) };
        if hop > 0.0 {
            let hm = gfx::mul(panel::part_matrix(&self.head, Rect::new(column_x(), left().y, column().w, HEAD_H), now), bm);
            let back = Self::back_rect();
            panel::paint_back(&p, &self.buttons[0], back, hm, hop, now);
            p.with(hm);
            p.set(rgb(gfx::T1, hop));
            self.title.draw(dc, brush, back.x + back.w + 8.0, back.y + 5.5);
            // Speaker: the home Volume tile's glyph and motion (card::Speaker).
            let b = speaker_rect();
            let m = self.buttons[1].paint(&p, b, hm, hop, white(0.0), now);
            let size = 14.0;
            let im = gfx::mul(gfx::mul(gfx::scale_at(size / 24.0, size / 24.0, 0.0, 0.0), translate(b.x + (b.w - size) / 2.0, b.y + (b.h - size) / 2.0)), m);
            self.speaker.paint(dc, brush, round, &self.speaker_icon, &self.waves, gfx::mul(gfx::mul(im, p.origin), p.base), size, rgb(gfx::T1, hop), now);
            p.with(hm);
            self.slider(&p, volume_rect(), if self.muted { 0.0 } else { self.volume }, self.vol_knob.get(now), hop);
            p.with(bm);
        }

        // The lines: the sung one bright, the rest quiet, fading out toward the column's ends.
        let col = column();
        if let Some(note) = &self.note {
            p.set(rgb(gfx::T3, 1.0));
            note.draw(dc, brush, col.x, col.y + (col.h - self.small.line) / 2.0);
        }
        let lop = self.lines_op.get(now);
        if lop > 0.0 && !self.lines.is_empty() {
            let scroll = self.scroll.get(now);
            p.push_clip(col, D2D1_ANTIALIAS_MODE_ALIASED);
            for (i, line) in self.lines.iter().enumerate() {
                let y = col.y + line.top - scroll;
                if y + line.h < col.y || y > col.y + col.h {
                    continue;
                }
                let mid = y + line.h / 2.0;
                // Synced lines fade toward the ends; plain ones (which rest at the top) only as they leave.
                let edge = if self.synced { (mid - col.y).min(col.y + col.h - mid) / FADE } else { (y + line.h - col.y).min(col.y + col.h - y) / line.h };
                let edge = edge.clamp(0.0, 1.0);
                let tone = if !self.synced { gfx::T2 } else if Some(i) == self.current { gfx::T1 } else { gfx::T3 };
                p.set(rgb(tone, lop * edge));
                line.text.draw(dc, brush, col.x, y);
            }
            p.pop_clip();
        }
        if layered {
            unsafe { dc.PopLayer() };
        }
        p.reset();
    }

    /// A bar as the media square draws it: a faint track, the filled part in T1, and a knob that comes up on hover.
    fn slider(&self, p: &Painter, bar: Rect, frac: f32, knob: f32, op: f32) {
        let (dc, brush) = (p.dc, p.brush);
        let r = bar.h / 2.0;
        unsafe {
            p.set(white(0.2 * op));
            dc.FillRoundedRectangle(&gfx::rounded(bar.x, bar.y, bar.w, bar.h, r, r), brush);
            if frac > 0.0 {
                p.set(rgb(gfx::T1, op));
                dc.FillRoundedRectangle(&gfx::rounded(bar.x, bar.y, (bar.w * frac).max(bar.h), bar.h, r, r), brush);
            }
            if knob > 0.0 {
                let kr = super::card::KNOB_R * knob;
                p.set(rgb(gfx::T1, op * knob.min(1.0)));
                dc.FillEllipse(&windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE { point: gfx::d2d(gfx::Pt { x: bar.x + bar.w * frac, y: bar.y + r }), radiusX: kr, radiusY: kr }, brush);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse() {
        let lrc = "[ar:Someone]\n[00:01.50] First\n\n[00:10.00][01:02.25]Twice\n[00:05.00]\nno stamp\n[bad]x";
        assert_eq!(parse_lrc(lrc), vec![(1.5, "First".into()), (5.0, String::new()), (10.0, "Twice".into()), (62.25, "Twice".into())]);
        let reply = r#"{"instrumental":false,"syncedLyrics":"[00:02.00]Hi","plainLyrics":"Hi"}"#;
        assert_eq!(parse_reply(reply), Some(Lyrics::Synced(vec![(2.0, "Hi".into())])));
        let plain = r#"{"instrumental":false,"syncedLyrics":null,"plainLyrics":"A\n\nB"}"#;
        assert_eq!(parse_reply(plain), Some(Lyrics::Plain(vec!["A".into(), String::new(), "B".into()])));
        assert_eq!(parse_reply(r#"{"instrumental":true}"#), Some(Lyrics::Instrumental));
        assert_eq!(parse_reply(r#"{"syncedLyrics":null,"plainLyrics":null}"#), None);
        assert_eq!(encode("AC/DC & Co é"), "AC%2FDC%20%26%20Co%20%C3%A9");
    }

    #[test]
    fn clean_names() {
        let c = clean;
        let p = |t: &str, a: &str| (t.to_owned(), a.to_owned());
        assert_eq!(c("Here Comes the Sun - Remastered 2009", "The Beatles"), p("Here Comes the Sun", "The Beatles"));
        assert_eq!(c("Stay (feat. Justin Bieber)", "The Kid LAROI, Justin Bieber"), p("Stay", "The Kid LAROI"));
        assert_eq!(c("Daft Punk - Get Lucky (Official Video) [HD]", "DaftPunkVEVO"), p("Daft Punk - Get Lucky", "DaftPunkVEVO"));
        assert_eq!(c("Daft Punk - Get Lucky (Official Video)", ""), p("Get Lucky", "Daft Punk"));
        assert_eq!(c("Adele - Hello", "Adele"), p("Hello", "Adele"));
        assert_eq!(c("Bohemian Rhapsody", "Queen - Topic"), p("Bohemian Rhapsody", "Queen"));
        assert_eq!(c("Lose Yourself ft. Someone", "Eminem feat. X"), p("Lose Yourself", "Eminem"));
        // Meaningful brackets and dashes stay.
        assert_eq!(c("Smells Like Teen Spirit (Butch Vig Mix)", "Nirvana"), p("Smells Like Teen Spirit (Butch Vig Mix)", "Nirvana"));
        assert_eq!(c("Simon & Garfunkel - The Boxer", "Simon & Garfunkel"), p("The Boxer", "Simon & Garfunkel"));
        assert_eq!(c("Hey Jude - Live", "The Beatles"), p("Hey Jude", "The Beatles"));
        assert_eq!(c("Señorita (Official Lyric Video)", "Shawn Mendes; Camila Cabello"), p("Señorita", "Shawn Mendes"));
    }

    #[test]
    fn pick_best() {
        let body = r#"[
            {"duration":300,"syncedLyrics":"[00:01.00]Far","plainLyrics":"Far"},
            {"duration":201,"syncedLyrics":null,"plainLyrics":"Plain"},
            {"duration":203,"syncedLyrics":"[00:01.00]Near","plainLyrics":"Near"},
            {"duration":200,"syncedLyrics":"[00:01.00]Nearest","plainLyrics":"Nearest"}]"#;
        assert_eq!(pick(body, Some(200.4)), Some(Lyrics::Synced(vec![(1.0, "Nearest".into())])));
        assert_eq!(pick(body, Some(500.0)), None);
        assert_eq!(pick(r#"[{"duration":201,"plainLyrics":"Plain"}]"#, Some(200.0)), Some(Lyrics::Plain(vec!["Plain".into()])));
        assert_eq!(pick("[]", None), None);
    }
}

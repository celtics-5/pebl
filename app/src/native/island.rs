//! The island: state flags, style rules (targets and transitions per state), media, weather, wide/snap, marquee,
//! waveform, clock and painting.

use super::anim::{Ease, Glide, JUMP, Prop, Spec, t};
use super::gfx::{self, Font, Gfx, Matrix3x2, Rect, Text, d2d, mul, rgb, scale_at, translate};
use super::card::{Card, Hit, Tile};
use super::layer::TitleLayer;
use std::cell::RefCell;
use crate::lens::CLOSE_FADE_MS;
use crate::media::MediaState;
use windows::Win32::Graphics::DirectWrite::IDWriteFactory6;
use windows::Win32::Graphics::Direct2D::{Common::D2D1_COLOR_F, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_LAYER_PARAMETERS1, D2D1_PRIMITIVE_BLEND_COPY, ID2D1BitmapBrush1, ID2D1DeviceContext, ID2D1Geometry, ID2D1PathGeometry1};
use windows::Win32::Graphics::Direct2D::Common::{D2D1_BEZIER_SEGMENT, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_CLOSED};

/// Backing window in DIPs, with room for the performance popover. Lens may grow it further.
pub const WIN_W: f32 = 680.0;
pub const WIN_H: f32 = 432.0;
/// Panels' width: their content (480) plus the even margin on both sides.
const EXP_W: f32 = 480.0 + 2.0 * super::panel::EDGE;
/// The open card's height follows its content; the clipboard panel keeps a taller one for its list.
const EXP_H: f32 = CARD_H;
/// Panels: their content (206 DIPs, the calculator's keypad) with the card's 8 DIP margin above and below.
const CLIP_H: f32 = 222.0;
/// The expanded home card and panels are drawn this much larger than their layout (image results stay 1:1); `zoom`
/// animates 1 <-> ZOOM with the shell.
pub(super) const ZOOM: f32 = 1.27;
/// Between the shell and the content's own 8 DIP padding, above and below: the rest of the even margin.
pub const CHROME_BAND: f32 = (super::panel::EDGE - PLAYER_TOP) * ZOOM;
/// A tile reacts to the pointer only once the card has settled.
const HOT_DELAY_MS: f64 = 2.0;
/// Open, the waveform sits at the left of the cover's row, centred on it and shorter than the cover.
const PLAYER_WAVE_HEIGHT: f32 = 23.0;
const PLAYER_WAVE_TOP: f32 = PLAYER_TOP + super::card::COVER_INSET + (super::card::COVER - PLAYER_WAVE_HEIGHT) / 2.0;
const ARTWORK_SLIDE_MS: f64 = 220.0;
use super::card::{CARD_H, PLAYER_LEFT, PLAYER_TOP, RADIUS as TILE_RADIUS};
use super::countdown::{CountdownPanel, CountdownTile, LONGEST, SHORTEST, State};
use super::panel::Painter;
use windows::Win32::Graphics::Direct2D::{Common::{D2D_RECT_F, D2D1_GRADIENT_STOP}, D2D1_EXTEND_MODE_CLAMP, D2D1_GAMMA_2_2, ID2D1LinearGradientBrush, ID2D1RenderTarget};
use windows::core::Interface;

// The image-search card: this big, or what fits the monitor's work area with a margin around it.
const LENS_W: f32 = 1100.0;
const LENS_H: f32 = 668.0;
const LENS_MARGIN: f32 = 16.0;
/// The smallest image-search card (on a tiny work area).
const LENS_MIN: (f32, f32) = (520.0, 230.0);
/// Around the image results, on every side: the same even margin (and corners) as the home card's.
pub const LENS_INSET: f32 = super::panel::EDGE * ZOOM;
const LENS_RESULT_RADIUS: f32 = TILE_RADIUS * ZOOM;
/// The open shell's corner: concentric with the tiles (their radius plus the even margin).
const OPEN_RADIUS: f32 = (super::panel::EDGE + TILE_RADIUS) * ZOOM;
use super::anim::OPEN_OVERSHOOT as OVERSHOOT;
/// Idle height and narrowest idle width: where the card's growth starts.
const IDLE: (f32, f32) = (180.0, 36.0);
/// The dormant island is drawn this much smaller than its layout (natively: fonts and content DPI, never stretched).
const IDLE_ZOOM: f32 = 0.9;
/// The dormant island on screen.
const PILL: (f32, f32) = (IDLE.0 * IDLE_ZOOM, IDLE.1 * IDLE_ZOOM);
/// Dormant music info fades out over this long when media ends.
const FADE_OUT_MS: f64 = 360.0;

/// The idle row with media (the `*_WIDE` paths are drawn 240 wide).
const IDLE_WAVE_WIDTH: f32 = waveform_width(2.0, 0.5);
const IDLE_WIDE: f32 = 218.0 - (22.0 - IDLE_WAVE_WIDTH);
const SHELL_MS: f32 = 896.0;
const CLOSE_FADE_LEAD_MS: f32 = 55.0;
/// Clip paths are drawn centred on this x (the middle of the normal 548-wide glass box), and that x sits at the
/// window's centre whatever its width. A wider card's path reaches past 0..548 on both sides.
const PATH_CX: f32 = 274.0;

type Path = [f32; 34];
// M L C L C L C L C Z. Soft squircle ends: each a cubic reaching 22 in and half the height down, its handles 0.783 of the way.
const PILL_IDLE: Path = [206., 0., 342., 0., 359.23, 0., 364., 3.91, 364., 18., 364., 18., 364., 32.09, 359.23, 36., 342., 36., 206., 36., 188.77, 36., 184., 32.09, 184., 18., 184., 18., 184., 3.91, 188.77, 0., 206., 0.];
const PILL_WIDE: Path = [176., 0., 372., 0., 389.23, 0., 394., 3.91, 394., 18., 394., 18., 394., 32.09, 389.23, 36., 372., 36., 176., 36., 158.77, 36., 154., 32.09, 154., 18., 154., 18., 154., 3.91, 158.77, 0., 176., 0.];

/// The open card's clip path for any size.
fn open_path(w: f32, h: f32, radius: f32) -> Path {
    let (l, r) = (PATH_CX - w / 2.0, PATH_CX + w / 2.0);
    // c: where each corner leaves the straight edge; k: its control points' distance from the corner.
    let (c, k) = gfx::smooth_corner(radius, w, h);
    [l + c, 0., r - c, 0., r - k, 0., r, k, r, c, r, h - c, r, h - k, r - k, h, r - c, h, l + c, h, l + k, h, l, h - k, l, h - c, l, c, l, k, l + k, 0., l + c, 0.]
}

/// A square ARTWORK_PX cover (premultiplied BGRA) as a bitmap brush.
fn bitmap_brush(dc: &ID2D1DeviceContext, pixels: &[u8]) -> Option<ID2D1BitmapBrush1> {
    use windows::Win32::Graphics::{Direct2D::{D2D1_BITMAP_PROPERTIES1, D2D1_BITMAP_BRUSH_PROPERTIES1, D2D1_EXTEND_MODE_CLAMP, D2D1_INTERPOLATION_MODE_LINEAR, Common::{
        D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT,
    }}, Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM};
    let side = crate::media::ARTWORK_PX;
    let props = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
        dpiX: 96.0,
        dpiY: 96.0,
        ..Default::default()
    };
    let sampling = D2D1_BITMAP_BRUSH_PROPERTIES1 { extendModeX: D2D1_EXTEND_MODE_CLAMP, extendModeY: D2D1_EXTEND_MODE_CLAMP, interpolationMode: D2D1_INTERPOLATION_MODE_LINEAR };
    unsafe {
        let bitmap = dc.CreateBitmap(D2D_SIZE_U { width: side, height: side }, Some(pixels.as_ptr().cast()), side * 4, &props).ok()?;
        dc.CreateBitmapBrush(&bitmap, Some(&sampling), None).ok()
    }
}

pub(super) fn linear_brush(dc: &ID2D1DeviceContext, stops: &[D2D1_GRADIENT_STOP]) -> windows::core::Result<ID2D1LinearGradientBrush> {
    unsafe {
        let target: ID2D1RenderTarget = dc.cast()?;
        let stops = target.CreateGradientStopCollection(stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
        target.CreateLinearGradientBrush(&Default::default(), None, &stops)
    }
}

/// White that comes in from nothing at both ends.
pub(super) fn divider_brush(dc: &ID2D1DeviceContext, color: u32, alpha: f32) -> windows::core::Result<ID2D1LinearGradientBrush> {
    let stop = |position: f32, a: f32| D2D1_GRADIENT_STOP { position, color: rgb(color, a) };
    linear_brush(dc, &[stop(0.0, 0.0), stop(0.3, alpha), stop(0.7, alpha), stop(1.0, 0.0)])
}

/// An idle clip path at its on-screen size (IDLE_ZOOM about the centre line and the top).
fn pill(path: Path) -> Path {
    let mut p = path;
    for (n, v) in p.iter_mut().enumerate() {
        *v = if n % 2 == 0 { PATH_CX + (*v - PATH_CX) * IDLE_ZOOM } else { *v * IDLE_ZOOM };
    }
    p
}

/// An idle clip path made `extra` wider, each half moved out by half of it.
fn widen(mut path: Path, extra: f32) -> Path {
    for x in path.iter_mut().step_by(2) {
        *x += if *x < PATH_CX { -extra / 2.0 } else { extra / 2.0 };
    }
    path
}

/// The image-search card for a work area (DIPs) with the island `top` below its upper edge: it rests with a margin
/// around it, and the open spring's overshoot stays inside too. Never smaller than the normal card.
fn lens_card(work: (f32, f32), top: f32) -> (f32, f32) {
    // The largest size whose overshoot from `from` still ends at `room`.
    let fit = |room: f32, from: f32| (room + OVERSHOOT * from) / (1.0 + OVERSHOOT);
    let w = LENS_W.min(work.0 - 2.0 * LENS_MARGIN).min(fit(work.0 - 28.0, PILL.0));
    let h = LENS_H.min(work.1 - top - LENS_MARGIN).min(fit(work.1 - top, PILL.1));
    (w.max(LENS_MIN.0).floor(), h.max(LENS_MIN.1).floor())
}

/// The window that holds an image-search card: the card, the overshoot, plus 8 to spare.
fn lens_window(card: (f32, f32), top: f32) -> (f32, f32) {
    let over = |size: f32, from: f32| OVERSHOOT * (size - from);
    ((card.0 + 28.0 + over(card.0, PILL.0) + 16.0).ceil().max(WIN_W), (top + card.1 + over(card.1, PILL.1) + 8.0).ceil().max(WIN_H))
}

/// The live frost behind the tint: it fades in over the last tenth of the way from a solid tint (hidden under it) to
/// glass, so a change of tint never pops it in or cuts it out.
fn frost_opacity(tint: f32) -> f32 {
    ((1.0 - tint.clamp(0.0, 1.0)) / 0.1).clamp(0.0, 1.0)
}

/// The island hangs this far below the screen's top edge (pill and open card alike): close, but clearly floating.
const ISLAND_TOP: f32 = 6.0;

/// Between the idle time left and the clock, the divider in its middle.
const LEFT_GAP: f32 = 19.0 * IDLE_ZOOM;
pub(super) const DIVIDER_ALPHA: f32 = 0.22;
pub(super) const DIVIDER_W: f32 = 2.0;

// Waveform: bars follow keyframes (amplitude x shape at 0/25/50/75/100 %, ease-in-out per step, staggered
// 0.23 s); `live` glides 0 <-> 1 over 1.4 s on pause/play.
const WAVE_FPS: f64 = 24.0;
/// Each bar's own wander: smooth random knots this far apart (ms), a little different per bar so they never sync.
const WAVE_KNOT_MS: [f64; 6] = [131.0, 117.0, 109.0, 113.0, 123.0, 137.0];
/// Beats: a random-strength kick per slot (ms) that decays quickly and ripples out from the middle bars.
const WAVE_BEAT_MS: f64 = 410.0;
const WAVE_BEAT_DECAY_MS: f64 = 160.0;
const WAVE_RIPPLE_MS: f64 = 22.0;
/// A bar chases its target fast going up and eases back going down (ms), like a level meter: a pulse, not a float.
const WAVE_RISE_MS: f64 = 70.0;
const WAVE_FALL_MS: f64 = 120.0;
/// The lowest a playing bar goes (of its ceiling).
const WAVE_FLOOR: f32 = 0.12;

/// 0-1 from a seed (splitmix64): random-looking, yet the same for the same seed.
fn wave_hash(seed: u64) -> f32 {
    let mut z = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    ((z ^ (z >> 31)) >> 40) as f32 / (1u64 << 24) as f32
}

/// Bar `i`'s target (0-1) at wall-clock `ms`: a smooth random wander scaled by the current beat, so the bars jump
/// together on a kick and flicker apart between them, like a level meter on music. No state: the wall clock alone
/// decides, so a paused, resumed or reopened island agrees.
fn wave_shape(i: usize, ms: f64) -> f32 {
    let knot = ms / WAVE_KNOT_MS[i];
    let (k, f) = (knot.floor() as u64, knot.fract() as f32);
    let f = f * f * (3.0 - 2.0 * f);
    let seed = (i as u64 + 1) << 40;
    let wander = wave_hash(seed + k) + (wave_hash(seed + k + 1) - wave_hash(seed + k)) * f;
    let t = ms - (i as f64 - 2.5).abs() * WAVE_RIPPLE_MS;
    let slot = (t / WAVE_BEAT_MS).floor();
    let beat = (0.35 + 0.65 * wave_hash(slot as u64)) * (-(t - slot * WAVE_BEAT_MS) / WAVE_BEAT_DECAY_MS).exp() as f32;
    // Mostly the beat: bars sit low-to-mid between kicks and only strong ones reach the top.
    ((wander * (0.2 + 0.8 * beat)).powf(1.1) * 2.0).clamp(0.0, 1.0)
}
/// Each bar's ceiling: symmetric and gentle, so every bar can peak high and the outer ones stay a touch quieter.
const WAVE_AMPS: [f32; 6] = [0.85, 0.95, 1.0, 1.0, 0.95, 0.85];

const fn waveform_width(bar: f32, gap: f32) -> f32 {
    WAVE_AMPS.len() as f32 * bar + (WAVE_AMPS.len() - 1) as f32 * gap
}

const fn island_ms(ms: f64) -> f64 {
    ms * super::anim::ISLAND_TIME_SCALE as f64
}
const LIVE_GLIDE: f64 = 1400.0;

/// Things that happen later. Setting one replaces the pending one of the same kind.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Timer {
    ArtworkSlide,
    SetWide(bool),
    SnapEnd,
    TitleText,
    ClosingEnd,
    Clock,
    Wave,
    /// Marquee step (0 = title, 1 = artist).
    Scroll(usize, Phase),
    /// The open island's progress bar/time (once a second while playing).
    Progress,
    /// End of the control-error message under the title.
    Feedback,
    /// What was asked of the player has had its time: take its word again.
    Resync,
    /// Clipboard panel steps (clipboard.js): leaving -> returning fades, row drop, quiet reset, focus, ages, search.
    LeaveEnd,
    ReturnEnd,
    DropRows,
    PanelReset,
    FocusSearch,
    Ages,
    Query,
    ClipTick,
    Caret,
    /// The island has faded for the region overlay (380 ms): open it (true = image search).
    OpenShot(bool),
    /// The Lens error notice has been read: close the results card.
    LensNotice,
    /// The search panel has faded: its rows and icons go.
    DropFind,
    /// The calculator has faded: its rows go.
    DropCalc,
    /// A calculator copy has said "Copied" long enough.
    CalcCopied,
    /// The countdown's next second, or (unseen) its end.
    Countdown,
    /// The calculator's armed Clear gives up.
    CalcDisarm,
    /// The Lens view has faded out: the island closes behind it.
    LensCloseEnd,
    /// The big card has shrunk away: the window goes back to its normal size.
    LensShrink,
    /// The next lyric line starts.
    LyricLine,
    /// A lyrics-panel marquee step (0 = title, 1 = artist).
    LyricsMarquee(usize, Phase),
}

/// What the island needs the app to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    /// Re-read the clipboard list with this query (and its settings).
    ClipList(String),
    Clip(super::clip::Action),
    OpenShot(bool),
    /// Hold the island open for the Lens results or a timer that ended (or let the pointer decide again).
    LensPin(bool),
    /// Fade the Lens view out and let its helper go.
    LensClose,
    /// `window_size` changed: move and resize the window and its surface.
    Resize,
    /// The search panel opened or closed.
    FindOpen(bool),
    /// A search panel action (the app owns the engine, opening and focus).
    Find(super::find::Action),
    /// The calculator opened or closed.
    CalcOpen(bool),
    /// Put a calculator result on the clipboard.
    CalcCopy(String),
    /// The timer panel opened or closed.
    CountdownOpen(bool),
    /// The countdown ended: play the system sound.
    Chime,
    /// Ask the media monitor to publish what the player says now.
    MediaResync,
    /// Fetch the lyrics for (key, title, artist, length in seconds).
    Lyrics(String, String, String, Option<f64>),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Phase {
    Start,
    Forward,
    Back,
    /// A glide finished.
    Glided,
}

/// A marquee: finite glides with timer holds, never an endless animation.
#[derive(Default)]
struct Scroller {
    /// Where the text rests while no glide runs: its start, or the spot a flight froze it at.
    at: f32,
    /// Frozen for a flight: it goes on from `at` shortly after landing.
    carried: bool,
    glide: Option<Glide>,
    /// The glide/dip back to rest after a stop (never continues).
    returning: bool,
    /// The dip (fade out, jump home, fade in) used when a far-scrolled title has to return while the island moves.
    dip: Option<(f32, f64)>,
    forward: bool,
    passes: u32,
    cycle: f32,
    end: f32,
}

const SCROLL_PASSES: u32 = 2;
/// How long a clicked play/pause or seek is shown against older reports, and how near a reported position must be to
/// count as the player having done it (seconds).
const ASKED_MS: f64 = 2000.0;
const ASKED_DRIFT: f64 = 2.0;
/// The title's flight is over; it holds a moment longer, then scrolls on.
const LANDED_MS: f64 = 950.0;
const LANDED_HOLD_MS: f64 = 350.0;
const DIP_MS: f64 = 320.0;

fn dip_ease(now: f64, start: f64) -> f32 {
    Ease::Ease.apply(((now - start) / DIP_MS) as f32)
}

pub struct Island {
    // ---- state (the data-* attributes)
    pub hover: bool,
    playing: bool,
    session: bool,
    wide: bool,
    snap: bool,
    closing: bool,
    view_clip: bool,
    view_find: bool,
    pub find: super::find::FindPanel,
    view_calc: bool,
    view_perf: bool,
    view_lyrics: bool,
    pub lyrics: super::lyrics::LyricsPanel,
    pub calc: super::calc::CalcPanel,
    view_countdown: bool,
    pub performance: super::performance::Performance,
    pub countdown_panel: CountdownPanel,
    /// The timer on the open card.
    pub tile: CountdownTile,
    /// The Clipboard square's contents: the last copies (clip_tile.rs).
    clip_tile: super::clip_tile::ClipTile,
    countdown: State,
    /// The time set up for the next start, and the one the countdown under way started from (seconds).
    setup: u32,
    total: u32,
    /// The fading line between the idle time left and the clock (its brush is made once).
    divider: RefCell<Option<ID2D1LinearGradientBrush>>,
    /// The shell's rim: brightest along the top, still there down the sides and bottom.
    rim: RefCell<Option<ID2D1LinearGradientBrush>>,
    title_underline: RefCell<Option<ID2D1LinearGradientBrush>>,
    /// The end has been shown: the island is pinned open until dismissed.
    rung: bool,
    /// What the countdown's clock is ahead of the app's, after the PC slept.
    slept: f64,
    /// The time left on the idle row, left of the clock (it rides the shell's edge with it): its text and opacity.
    left_text: Option<Text>,
    left_op: Prop,
    /// Room it takes there with under an hour left, and with more.
    left_room: [f32; 2],
    dwrite: IDWriteFactory6,
    /// The Lens results card (the helper's web view lies over it once the card has settled).
    view_lens: bool,
    lens_failed: bool,
    lens_show_sent: bool,
    lens_font: Font,
    /// "Searching…" or the error notice, centred in the card.
    lens_text: Text,
    lens_op: Prop,
    lens_ty: Prop,
    lens_s: Prop,
    /// The clock fades out while the results (transparent page) are over it.
    clock_op: Prop,
    /// The image-search card's size while its window is the big one.
    lens_card: Option<(f32, f32)>,
    /// That card is shrinking away (its content on the close spring, which doesn't bounce).
    shrinking: bool,
    /// The window's size (DIPs), as the app made it.
    win: (f32, f32),
    leaving: bool,
    returning: bool,
    pub hidden: bool,
    away: bool,
    isl_op: Prop,
    away_k: Prop,
    pub panel: super::clip::ClipPanel,
    /// Last pointer position in the window (DIPs) while it is over the island.
    pub pointer: Option<(f32, f32)>,
    /// Work for the app (it owns the clipboard store, the overlay and the settings window).
    pub requests: Vec<Request>,

    // ---- island + glass
    isl_w: Prop,
    isl_h: Prop,
    isl_top: Prop,
    band: Prop,
    /// Content scale: ZOOM while the home card or a panel is open, else 1.
    zoom: Prop,
    /// The dormant row's clock and temperature: hidden while the island is open.
    row_op: Prop,
    /// Pinned open (right-click): a short line fades in at the top middle.
    pin_fill: Prop,
    pin_brush: RefCell<Option<ID2D1LinearGradientBrush>>,
    clip: [Prop; 34],
    tint: Prop,
    accent: [Prop; 3],
    // ---- idle row
    /// The clock's and temperature's line box below the island's top.
    top_y: Prop,
    /// The clock's right edge, in from the island's.
    clock_inset: Prop,
    weather_left: Prop,
    weather_op: Prop,
    weather_scale: Prop,
    wave_op: Prop,
    wave_left: Prop,
    wave_top: Prop,
    wave_w: Prop,
    wave_h: Prop,
    wave_gap: Prop,
    wave_scale: Prop,
    bar_w: Prop,
    track_op: Prop,
    track_left: Prop,
    track_top: Prop,
    /// The title window's width: it glides from one state's to the other's, never past either.
    track_w: Prop,
    /// A flying title shows no more of its text than it did (`title_slice`, in text DIPs); 0 -> 1 after landing opens
    /// the rest of the window.
    title_slice: f32,
    title_reveal: Prop,
    track_h: Prop,
    title_scale: Prop,
    title_gray: Prop,
    title_ty: Prop,
    title_s2: Prop,
    /// arcTitle: (start, duration, the sideways offset it started from).
    arc: Option<(f64, f64, f32)>,
    wave_arc: Option<(f64, f64, f32)>,

    // ---- state
    media: MediaState,
    artwork: Option<std::sync::Arc<[u8]>>,
    artwork_brush: RefCell<Option<ID2D1BitmapBrush1>>,
    /// A new cover fading in over the old one (since, old brush).
    artwork_slide: Option<(f64, ID2D1BitmapBrush1)>,
    artwork_op: Prop,
    title_hover: Prop,
    /// The title pressed (like every button: a little smaller, springing back).
    title_press: Prop,
    /// When `media`'s position was true.
    media_at: f64,
    /// Until then the player is expected to catch up with a click (see `hold`).
    asked_until: f64,
    media_primed: bool,
    last_real_title: String,
    title_text: String,
    pending_title: String,
    title_layout_key: (String, bool),
    pub temp_c: Option<f64>,
    pub fahrenheit: bool,
    want_wide: Option<bool>,
    temp_inset: f32,
    wave_live: f32,
    wave_from: f32,
    wave_target: f32,
    wave_at: f64,
    wave_running: bool,
    bars: [f32; WAVE_AMPS.len()],
    /// Where each bar is in its chase of `wave_shape` (0-1), and when it last moved.
    wave_raw: [f32; WAVE_AMPS.len()],
    wave_last: f64,
    scrollers: [Scroller; 2],
    card: Card,
    glass_cache: RefCell<Option<([f32; 34], ID2D1PathGeometry1)>>,
    /// Recent `glass_contains` answers (rect, inside) for the cached path, replaced round-robin (open, the waveform,
    /// gauge and progress repaints alternate).
    glass_inner: std::cell::Cell<([Option<(Rect, bool)>; 8], usize)>,
    /// Expanded tint opacity, 0–1.
    pub glass_open: f32,
    pub glass_idle: f32,
    progress: (f64, f64, f64, bool),

    // ---- resources
    clock_font: Font,
    title_font: Font,
    clock_text: Text,
    weather_text: Text,
    title: Text,
    layers: [TitleLayer; 2],
    /// The title layer needs placing/committing even if nothing else is painted.
    pub layer_dirty: bool,

    /// Timers requested by the last call (the app owns the clock and the timer list).
    pub timers: Vec<(Timer, Option<f64>)>,
    /// Something changed that needs a full repaint.
    pub dirty_all: bool,
    /// Left with a panel open: it is painted as it was then (time, open size), shrinking with the glass as it fades.
    gone: Option<(f64, f32, f32)>,
    gone_op: Prop,
    /// 1 while closing: the home tiles shrink with the glass (centred, never sliced); eases back to 0 on reopening.
    fit: Prop,
    /// Partial repaint (waveform tick, marquee).
    pub dirty: Rect,
}

/// The system caret blink period (ms), like Chromium's text caret.
fn caret_blink() -> f64 {
    let ms = unsafe { windows::Win32::UI::WindowsAndMessaging::GetCaretBlinkTime() };
    if ms == 0 || ms == u32::MAX { 530.0 } else { ms as f64 }
}

pub(super) fn now_wall_ms() -> f64 {
    if cfg!(test) { return 1.7e12; } // fixed, so the waveform in screenshots is the same every run
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64() * 1000.0).unwrap_or(0.0)
}

/// JS Math.round.
fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

/// A report that arrives just after a click, before the player has acted on it, must not undo what the click showed
/// (`shown`, now at `position`): while it is the same track, its status and position are set aside. True once the report
/// agrees, or is about something else: the player's word counts again.
fn hold(report: &mut MediaState, shown: &MediaState, position: f64) -> bool {
    if !report.has_session || report.title != shown.title {
        return true;
    }
    if report.playback_status == shown.playback_status && report.position_secs.is_none_or(|p| (p - position).abs() < ASKED_DRIFT) {
        return true;
    }
    report.playback_status = shown.playback_status.clone();
    report.position_secs = Some(position);
    false
}

fn local_clock() -> String {
    use windows::Win32::System::SystemInformation::GetLocalTime;
    let time = unsafe { GetLocalTime() };
    format!("{:02}:{:02}", time.wHour, time.wMinute)
}

fn hex_rgb(hex: &str) -> [f32; 3] {
    let v = u32::from_str_radix(hex.trim_start_matches('#'), 16).unwrap_or(0xa8c7fa);
    [((v >> 16) & 255) as f32 / 255.0, ((v >> 8) & 255) as f32 / 255.0, (v & 255) as f32 / 255.0]
}

impl Island {
    pub fn new(gfx: &Gfx, accent: &str, temp_c: Option<f64>, fahrenheit: bool) -> windows::core::Result<Island> {
        // The dormant row's own size: laid out natively at IDLE_ZOOM, drawn at the normal DPI.
        let clock_font = Font::new(&gfx.dwrite, 15.0 * IDLE_ZOOM, 600.0, 18.0 * IDLE_ZOOM, true, 0.3 * IDLE_ZOOM)?;
        let title_font = Font::new(&gfx.dwrite, 12.0, 500.0, 18.0, false, 0.0)?;
        let clock_text = clock_font.layout(&gfx.dwrite, &local_clock())?;
        let weather_text = clock_font.layout(&gfx.dwrite, "")?;
        let title = title_font.layout(&gfx.dwrite, "")?;
        let lens_font = Font::new(&gfx.dwrite, 13.0, 400.0, 18.0, false, 0.0)?;
        let lens_text = lens_font.layout(&gfx.dwrite, "")?;
        let layers = [TitleLayer::new(gfx)?, TitleLayer::new(gfx)?];
        let a = hex_rgb(accent);
        let mut island = Island {
            hover: false,
            playing: false,
            session: false,
            wide: false,
            snap: false,
            closing: false,
            view_clip: false,
            view_find: false,
            find: super::find::FindPanel::new(gfx)?,
            view_calc: false,
            view_perf: false,
            view_lyrics: false,
            lyrics: super::lyrics::LyricsPanel::new(gfx)?,
            calc: super::calc::CalcPanel::new(gfx)?,
            view_countdown: false,
            performance: super::performance::Performance::new(gfx)?,
            countdown_panel: CountdownPanel::new(gfx)?,
            countdown: State::Idle,
            tile: CountdownTile::new(gfx, 300)?,
            clip_tile: super::clip_tile::ClipTile::new(gfx)?,
            setup: 300,
            total: 300,
            divider: RefCell::new(None),
            rim: RefCell::new(None),
            title_underline: RefCell::new(None),
            rung: false,
            slept: 0.0,
            left_text: None,
            left_op: Prop::new(0.0),
            left_room: [(clock_font.layout(&gfx.dwrite, "00:00")?.width + LEFT_GAP).ceil(), (clock_font.layout(&gfx.dwrite, "0:00:00")?.width + LEFT_GAP).ceil()],
            dwrite: gfx.dwrite.clone(),
            view_lens: false,
            lens_failed: false,
            lens_show_sent: false,
            lens_font,
            lens_text,
            lens_op: Prop::new(0.0),
            lens_ty: Prop::new(10.0),
            lens_s: Prop::new(0.96),
            clock_op: Prop::new(1.0),
            lens_card: None,
            shrinking: false,
            win: (WIN_W, WIN_H),
            leaving: false,
            returning: false,
            hidden: false,
            away: false,
            isl_op: Prop::new(1.0),
            away_k: Prop::new(0.0),
            panel: super::clip::ClipPanel::new(gfx)?,
            pointer: None,
            requests: Vec::new(),
            isl_w: Prop::new(PILL.0),
            isl_h: Prop::new(PILL.1),
            isl_top: Prop::new(0.0),
            band: Prop::new(0.0),
            zoom: Prop::new(IDLE_ZOOM),
            row_op: Prop::new(1.0),
            pin_fill: Prop::new(0.0),
            pin_brush: Default::default(),
            clip: pill(PILL_IDLE).map(Prop::new),
            tint: Prop::new(1.0),
            accent: a.map(Prop::new),
            top_y: Prop::new(8.0 * IDLE_ZOOM),
            clock_inset: Prop::new(15.0 * IDLE_ZOOM),
            weather_left: Prop::new(15.0 * IDLE_ZOOM),
            weather_op: Prop::new(0.0),
            weather_scale: Prop::new(0.6),
            wave_op: Prop::new(0.0),
            wave_left: Prop::new(38.0),
            wave_top: Prop::new(11.0),
            wave_w: Prop::new(IDLE_WAVE_WIDTH),
            wave_h: Prop::new(14.0),
            wave_gap: Prop::new(0.5),
            wave_scale: Prop::new(0.6),
            bar_w: Prop::new(2.0),
            track_op: Prop::new(0.0),
            track_left: Prop::new(38.0 + IDLE_WAVE_WIDTH + 2.0),
            track_top: Prop::new(9.0),
            track_w: Prop::new(50.0),
            title_slice: 0.0,
            title_reveal: Prop::new(1.0),
            track_h: Prop::new(18.0),
            title_scale: Prop::new(1.0),
            title_gray: Prop::new(184.0),
            title_ty: Prop::new(8.0),
            title_s2: Prop::new(0.94),
            arc: None,
            wave_arc: None,
            media: MediaState::default(),
            artwork: None,
            artwork_brush: RefCell::new(None),
            artwork_slide: None,
            artwork_op: Prop::new(0.0),
            title_hover: Prop::new(0.0),
            title_press: Prop::new(1.0),
            media_at: 0.0,
            asked_until: 0.0,
            media_primed: false,
            last_real_title: String::new(),
            title_text: String::new(),
            pending_title: String::new(),
            title_layout_key: (String::new(), false),
            temp_c,
            fahrenheit,
            want_wide: None,
            temp_inset: 16.0,
            wave_live: 0.0,
            wave_from: 0.0,
            wave_target: 0.0,
            wave_at: 0.0,
            wave_running: false,
            bars: [0.2; WAVE_AMPS.len()],
            wave_raw: [0.5; WAVE_AMPS.len()],
            wave_last: 0.0,
            scrollers: Default::default(),
            card: Card::new(gfx)?,
            glass_inner: std::cell::Cell::new(([None; 8], 0)),
            glass_cache: RefCell::new(None),
            glass_open: 0.60,
            glass_idle: 1.0,
            progress: (0.0, 0.0, 0.0, false),
            clock_font,
            title_font,
            clock_text,
            weather_text,
            title,
            layers,
            layer_dirty: true,
            timers: Vec::new(),
            dirty_all: true,
            gone: None,
            gone_op: Prop::new(0.0),
            fit: Prop::new(0.0),
            dirty: Rect::default(),
        };
        island.render_weather(gfx, 0.0);
        island.set_media(gfx, MediaState::default(), 0.0);
        // First style: no transitions (like a page's first layout).
        island.style(-1e9);
        island.schedule_clock();
        Ok(island)
    }

    fn timer(&mut self, timer: Timer, delay_ms: f64) {
        self.timers.push((timer, Some(delay_ms)));
    }
    fn clear_timer(&mut self, timer: Timer) {
        self.timers.push((timer, None));
    }

    // ---- style

    /// Applies the current flags; changed targets start their transitions.
    pub fn style(&mut self, now: f64) {
        use super::anim::{island_t as t, island_td as td};
        let h = self.hover;
        // The performance panel leaves with the island (quietly, like a closing panel).
        if (!h || self.away || self.hidden) && self.view_perf { self.view_perf = false; self.performance.hide(now); }
        if (!h || self.away || self.hidden) && self.view_lyrics { self.view_lyrics = false; self.lyrics.hide(now); self.clear_timer(Timer::LyricLine); }
        let sp = Ease::spring(h);
        let ease = Ease::Ease;
        let sess = self.session;
        let note_left = if self.wide { 51.0 } else { 15.0 };
        // !important view rules (most specific first), shared by the title, note and waveform.
        let hidden_by_view = (self.view() || self.leaving) && h;
        let unseen = self.fliers_unseen(now) == [true; 2];
        let view_op: Option<Spec> = if self.returning && h {
            Some(t(200.0, ease))
        } else if hidden_by_view {
            Some(t(110.0, ease))
        } else if self.shrinking && !h && unseen {
            // Late enough for the big card to be nearly gone; they fade in where they belong.
            Some(td(300.0, ease, 220.0))
        } else if self.view() && !h && unseen {
            // (Left while they could still be seen, they fly like from any other view.)
            Some(td(220.0, ease, 120.0))
        } else if self.snap {
            Some(td(360.0, ease, 100.0))
        } else {
            None
        };
        let hold = td(0.0, Ease::Linear, 400.0);
        // A countdown's end opens a panel straight from the idle row: the title and waveform fade out where they are
        // and take their card places only once unseen, never ahead of the growing glass.
        let held = if self.view_countdown && h && self.isl_h.get(now) < EXP_H - 1.0 { hold } else { JUMP };

        // .island
        // The image search has a bigger open card.
        let big = self.lens_card.filter(|_| self.view_lens);
        let normal_h = if self.view() && !self.view_lens { CLIP_H } else { EXP_H };
        let z = if !h { IDLE_ZOOM } else if self.view_lens { 1.0 } else { ZOOM };
        super::overlay::set_open_height(normal_h * ZOOM + 2.0 * CHROME_BAND);
        let home_w = if self.view() { EXP_W } else { super::card::HOME_W };
        let (open_w, open_h) = big.unwrap_or((home_w * z, normal_h * z + 2.0 * CHROME_BAND));
        self.row_op.set(if h { 0.0 } else { 1.0 }, if h { t(100.0, ease) } else { td(200.0, ease, 220.0) }, now);
        if !h || self.view() || self.away {
            self.clear_hot_tile(now);
        }
        // Content never bounces while shrinking, also from one open view to a shorter one.
        let size_sp = if self.shrinking || (h && open_h < self.isl_h.target()) { Ease::Close } else { sp };
        let extra = self.idle_extra();
        let w = if h { open_w } else { self.idle_width() };
        let to_h = if h { open_h } else { PILL.1 };
        // Let content start fading before a settled card shrinks. A moving shell turns immediately.
        let lead = if !h && self.closing && !self.isl_h.moving(now) && self.isl_h.get(now) > to_h {
            CLOSE_FADE_LEAD_MS
        } else {
            0.0
        };
        let shell = |ease| Spec { delay: lead, ..t(SHELL_MS, ease) };
        self.band.set_shell(if h { CHROME_BAND } else { 0.0 }, shell(Ease::Close), now);
        // Every shrink settles without overshoot: the bounce belongs to opening.
        let shrink = !h || self.shrinking || open_h < self.isl_h.target();
        let shell_sp = if shrink { Ease::Close } else { sp };
        self.isl_w.set_shell(w, shell(shell_sp), now);
        self.isl_h.set_shell(to_h, shell(shell_sp), now);
        // The top moves with the outline; the pill's top line fades in once it has left the edge, and out before it returns.
        self.isl_top.set_shell(ISLAND_TOP, shell(shell_sp), now);
        // Content grows with the shell (same spring), so the card enlarges as one piece.
        self.zoom.set_shell(z, shell(shell_sp), now);
        // .glass
        let path = match (h, self.wide) {
            // The enlarged card keeps its proportions: corners grow with the zoom (image results stay 1:1).
            // Concentric with the tiles and the image results: their radius plus the even gap around the content.
            (true, _) => open_path(open_w, open_h, OPEN_RADIUS),
            (false, false) => widen(pill(PILL_IDLE), extra),
            (false, true) => widen(pill(PILL_WIDE), extra + (IDLE_WIDE - 240.0) * IDLE_ZOOM),
        };
        for (prop, &v) in self.clip.iter_mut().zip(path.iter()) {
            prop.set_shell(v, shell(shell_sp), now);
        }
        // Opening, the island turns to glass early, as it lifts off; closing, it stays glassy until it lands.
        let tint_ease = if h { Ease::EaseOut } else { Ease::Bezier(0.42, 0.0, 1.0, 1.0) };
        self.tint.set_shell(if h { self.glass_open } else { self.glass_idle }, shell(tint_ease), now);
        self.card.style(h, self.view(), now);
        if !h || self.view() {
            self.title_hover.set(0.0, super::card::TILE_HOVER, now);
        }
        if h && self.artwork.is_some() && self.artwork_op.target() == 0.0 {
            self.artwork_op.snap(1.0);
        }
        // Screenshot mode: the island drifts up and fades out (opacity 360 ms ease, transform 500 ms spring).
        self.isl_op.set(if self.away { 0.0 } else { 1.0 }, t(360.0, ease), now);
        self.away_k.set(if self.away { 1.0 } else { 0.0 }, t(500.0, sp), now);

        // Clock and temperature live on the dormant row only (faded out while open, `row_op`).
        // Digits have no descenders: their row sits 1 above the 18-tall box's centre to look centred.
        let (top_row, edge) = (8.0 * IDLE_ZOOM, 15.0 * IDLE_ZOOM);
        // Leaving the image search they are faded out: they take their place at once and fade in there.
        // They stay visible and glide with the shell, including the image-search card shrinking to the pill.
        let place = t(SHELL_MS, size_sp);
        self.top_y.set(top_row, place, now);
        self.clock_inset.set(edge, place, now);

        // .weather
        let (wo, ws) = if self.view() && h {
            (t(110.0, ease), JUMP)
        } else if self.shrinking && !h {
            (td(300.0, ease, 220.0), JUMP)
        } else {
            (t(200.0, ease), t(640.0, sp))
        };
        self.weather_left.set(edge, place, now);
        // Shown whenever the clock is (it is drawn at weather × clock opacity), panels included.
        self.weather_op.set(if self.temp_c.is_some() { 1.0 } else { 0.0 }, wo, now);
        self.weather_scale.set(if self.temp_c.is_some() { 1.0 } else { 0.6 }, ws, now);

        // The countdown's time left: on the idle row only. It appears in place once the island has made room, and moves
        // with the clock while it can be seen.
        // Music coming or going resizes the island: the time and its divider stay and glide with the clock.
        let counting = !h && self.countdown.active();
        self.left_op.set(if counting { 1.0 } else { 0.0 }, if counting { td(220.0, ease, 220.0) } else { t(110.0, ease) }, now);

        // .waveform: there whenever there is media; paused, its bars settle (wave_tick).
        // The waveform clears the title early in the close, as in the original flight.
        let wave_close = Spec { delay: lead, ..t(460.0, sp) };
        let (mut wo, mut wp, mut wsc) = if sess && h {
            (t(180.0, ease), td(832.0, sp, 100.0), JUMP)
        } else if sess {
            (td(360.0, ease, 280.0), wave_close, JUMP)
        } else {
            (t(360.0, ease), hold, hold)
        };
        if let Some(v) = view_op {
            (wo, wp, wsc) = (v, held, held);
        }
        self.wave_op.set(if hidden_by_view || !sess { 0.0 } else { 1.0 }, wo, now);
        let (top, left, wh, bar, gap) = if h { (PLAYER_WAVE_TOP, Card::seek_bar().x, PLAYER_WAVE_HEIGHT, 3.0, 2.0) } else { (11.0, note_left, 14.0, 2.0, 0.5) };
        self.wave_top.set(top, wp, now);
        self.wave_left.set(left, wp, now);
        self.wave_w.set(waveform_width(bar, gap), wp, now);
        self.wave_h.set(wh, wp, now);
        self.wave_gap.set(gap, wp, now);
        self.wave_scale.set(if sess { 1.0 } else { 0.6 }, wsc, now);
        let bar_motion = if !sess { JUMP } else if view_op.is_some() || (!h && self.closing) { wp } else { t(832.0, sp) };
        self.bar_w.set(bar, bar_motion, now);

        // .track
        // Every state has its own rule (the base `.track` transition is always overridden).
        let (mut to, mut tl, mut tt, mut tw, mut th) = if !sess && h {
            (td(220.0, ease, 170.0), JUMP, JUMP, JUMP, JUMP)
        } else if !sess {
            (t(360.0, ease), hold, hold, hold, hold)
        } else if h {
            (t(180.0, ease), td(832.0, sp, 90.0), t(560.0, sp), t(200.0, Ease::Bezier(0.2, 0.8, 0.2, 1.0)), t(560.0, sp))
        } else if self.closing {
            // Recover the original single, continuous rise with a quicker horizontal settle.
            let across = Spec { delay: lead, ..t(340.0, sp) };
            let rise = Spec { delay: lead, ..t(832.0, sp) };
            (td(360.0, ease, 100.0), across, rise, across, rise)
        } else {
            // The width never overshoots.
            (td(360.0, ease, 100.0), t(832.0, Ease::Bounce), t(832.0, sp), t(832.0, Ease::Close), t(832.0, sp))
        };
        if let Some(v) = view_op {
            (to, tl, tt, tw, th) = (v, held, held, held, held);
        }
        // Past the waveform.
        let track_left = note_left + IDLE_WAVE_WIDTH + 2.0;
        self.track_op.set(if hidden_by_view || (!sess && !h) { 0.0 } else { 1.0 }, to, now);
        // At rest the width is the island's less the track's left and right margins.
        let (left, top, w, ht) = if h {
            (PLAYER_LEFT + 8.0, PLAYER_TOP + 44.0, 100.0, 14.0)
        } else {
            (track_left, 9.0, self.dormant_track_w(note_left, track_left), 18.0)
        };
        self.track_left.set(left, tl, now);
        self.track_top.set(top, tt, now);
        self.track_w.set(w, tw, now);
        self.track_h.set(ht, th, now);

        // .track-title
        let (mut ts, mut tf) = (Spec { delay: lead, ..t(832.0, sp) }, JUMP);
        if !sess && h {
            (ts, tf) = (JUMP, td(640.0, sp, 170.0));
        } else if !sess {
            (ts, tf) = (hold, hold);
        }
        self.title_scale.set(if h { 11.0 / 12.0 } else { 1.0 }, ts, now);
        self.title_gray.set(if h { (gfx::T1 & 0xff) as f32 } else { (gfx::T2 & 0xff) as f32 }, t(300.0, ease), now);
        let (ty, s2) = if !sess && !h { (8.0, 0.94) } else { (0.0, 1.0) };
        self.title_ty.set(ty, tf, now);
        self.title_s2.set(s2, tf, now);
        self.countdown_rhythm(now);
        self.dirty_all = true;
    }

    pub fn set_accent(&mut self, hex: &str, now: f64) {
        for (prop, v) in self.accent.iter_mut().zip(hex_rgb(hex)) {
            prop.set(v, t(420.0, Ease::Ease), now);
        }
        self.dirty_all = true;
    }

    // ---- state updates

    pub fn set_units(&mut self, gfx: &Gfx, fahrenheit: bool, now: f64) {
        self.fahrenheit = fahrenheit;
        self.render_weather(gfx, now);
    }

    pub fn set_temperature(&mut self, gfx: &Gfx, c: f64, now: f64) {
        if self.temp_c == Some(c) {
            return; // unchanged: no re-render
        }
        self.temp_c = Some(c);
        self.render_weather(gfx, now);
    }

    fn render_weather(&mut self, gfx: &Gfx, now: f64) {
        let text = match self.temp_c {
            None => String::new(),
            Some(c) => format!("{}°", js_round(if self.fahrenheit { c * 9.0 / 5.0 + 32.0 } else { c }) as i64),
        };
        self.clock_font.relayout(&gfx.dwrite, &mut self.weather_text, &text);
        self.update_glyphs(now);
        self.align_open_temp();
        self.dirty_all = true;
        // The title area keeps its gap to the new width.
        self.style(now);
    }

    /// The temperature sits as far in from the left edge as the clock's first minute digit is from the right edge.
    fn align_open_temp(&mut self) {
        if self.clock_text.text.len() < 4 {
            return;
        }
        self.temp_inset = 16.0 + self.clock_text.width - self.clock_text.caret_x(3);
    }

    fn update_glyphs(&mut self, now: f64) {
        let session = self.media.has_session;
        let ready = self.temp_c.is_some();
        let wide = session && ready;
        self.style(now);
        if Some(wide) == self.want_wide {
            return;
        }
        let first = self.want_wide.is_none();
        self.want_wide = Some(wide);
        // Lengthen at once so the music elements fade in as the island grows; when music ends, let them fade out first.
        if wide || first {
            self.timer(Timer::SetWide(wide), 0.0);
        } else {
            self.timer(Timer::SetWide(false), island_ms(FADE_OUT_MS + 100.0));
        }
    }

    fn set_wide(&mut self, wide: bool, now: f64) {
        // data-snap makes the note/waveform/title jump to their new idle positions instead of sliding across each other.
        self.snap = true;
        self.wide = wide;
        super::overlay::set_idle_width(self.idle_width());
        self.style(now);
        self.timer(Timer::SnapEnd, 80.0);
    }

    pub fn set_media(&mut self, gfx: &Gfx, mut state: MediaState, now: f64) {
        self.update_artwork(&state.artwork, now);
        if now < self.asked_until && hold(&mut state, &self.media, self.progress_now(now)) {
            self.asked_until = 0.0;
        }
        // A dragged position belongs to the track it was dragged on.
        if state.title != self.media.title {
            self.card.seeking = None;
        }
        // Players resend the same state with only a new position; then nothing on the idle row changes.
        let same = self.media_primed && {
            let (a, b) = (&self.media, &state);
            a.has_session == b.has_session
                && a.title == b.title
                && a.artist == b.artist
                && a.playback_status == b.playback_status
                && a.can_toggle_play_pause == b.can_toggle_play_pause
                && a.can_skip_next == b.can_skip_next
                && a.can_skip_previous == b.can_skip_previous
                && a.can_seek == b.can_seek
                && a.duration_secs == b.duration_secs
        };
        self.media = state;
        self.media_at = now;
        if same {
            let position = self.media.position_secs;
            self.set_position(gfx, position, now);
            return;
        }
        self.media_primed = true;
        self.apply_media(gfx, now);
    }

    fn apply_media(&mut self, gfx: &Gfx, now: f64) {
        let st = &self.media;
        let session = st.has_session;
        let playing = st.playback_status.as_deref() == Some("Playing");
        let title = st.title.clone().filter(|t| !t.is_empty());
        if !session {
            self.last_real_title.clear();
        } else if let Some(title) = &title {
            self.last_real_title.clone_from(title);
        }
        let wanted = if session {
            title.unwrap_or_else(|| if self.last_real_title.is_empty() { "Unknown track".into() } else { self.last_real_title.clone() })
        } else {
            "No media playing".into()
        };
        self.session = session;
        self.playing = playing;
        // When media ends while closed, the old title stays until it has faded out.
        self.clear_timer(Timer::TitleText);
        if session || self.hover {
            self.set_title_text(gfx, &wanted);
        } else {
            self.pending_title = wanted;
            self.timer(Timer::TitleText, island_ms(FADE_OUT_MS + 40.0));
        }
        if self.title_layout_key.0 != self.title_text || self.title_layout_key.1 != self.wide {
            self.title_layout_key = (self.title_text.clone(), self.wide);
            self.restart_scroll(0, 900.0, now);
        }
        let st = &self.media;
        let can = [st.can_skip_previous, st.can_toggle_play_pause, st.can_skip_next];
        let (position, duration) = (st.position_secs.unwrap_or(0.0), st.duration_secs.unwrap_or(0.0));
        // While the control-feedback message is shown the artist line keeps its text (None).
        let artist = if self.card.error { None } else { Some(st.artist.as_deref().unwrap_or("")) };
        let artist_changed = artist.is_some_and(|a| a != self.card.artist().text);
        self.card.seekable = st.can_seek && duration > 0.0;
        self.card.set_media(gfx, session, playing, artist, can, now);
        if artist_changed {
            self.restart_scroll(1, 400.0, now);
        }
        // The position as of when it was reported: re-applying an old state must not take the bar back.
        self.progress = (position, duration, self.media_at, playing);
        self.draw_progress(gfx, now);
        self.kick_progress(now);
        self.kick_wave(now);
        self.update_glyphs(now);
        self.layer_dirty = true;
        if self.view_lyrics {
            if self.session { self.lyrics_track(gfx, now); self.ask_lyrics(); self.lyrics_sync(now); } else { self.close_lyrics(false, now); }
        }
    }

    /// Players resend the same state with only a new position: only the progress baseline changes.
    pub fn set_position(&mut self, gfx: &Gfx, position: Option<f64>, now: f64) {
        self.progress.0 = position.unwrap_or(0.0);
        self.progress.2 = now;
        if self.hover {
            self.draw_progress(gfx, now);
            self.kick_progress(now);
        }
        self.lyrics_sync(now);
    }

    fn progress_now(&self, now: f64) -> f64 {
        let (position, duration, at, playing) = self.progress;
        if playing { (position + (now - at) / 1000.0).min(if duration > 0.0 { duration } else { f64::MAX }) } else { position }
    }

    fn draw_progress(&mut self, gfx: &Gfx, now: f64) {
        // While the bar is held, it and the time show where the pointer is.
        let secs = self.card.seeking.map_or_else(|| self.progress_now(now), |at| f64::from(at) * self.progress.1);
        self.card.set_progress(gfx, secs, self.progress.1);
        if self.view_lyrics {
            self.lyrics.set_progress(gfx, secs, self.progress.1);
            self.dirty_all = true;
        }
        let i = self.content_rect(now);
        let r = Card::progress_rect();
        self.dirty = self.dirty.union(self.to_window(Rect::new(i.x + r.x, i.y + r.y, r.w, r.h), now).inflate(2.0));
    }

    /// Once a second of the track, only while open and playing.
    fn kick_progress(&mut self, now: f64) {
        self.clear_timer(Timer::Progress);
        if !self.hover || !self.progress.3 || self.view_lens {
            return;
        }
        let secs = self.progress_now(now);
        self.timer(Timer::Progress, (1.0 - secs.fract()) * 1000.0 + 15.0);
    }

    // ---- play/pause and seeking: shown at once, the player's word follows

    fn ask(&mut self, now: f64) {
        self.asked_until = now + ASKED_MS;
        self.timer(Timer::Resync, ASKED_MS);
    }

    /// The player declined or failed: show what it says.
    pub fn unask(&mut self) {
        self.asked_until = 0.0;
        self.requests.push(Request::MediaResync);
    }

    pub fn ask_toggle(&mut self, gfx: &Gfx, now: f64) {
        self.media.position_secs = Some(self.progress_now(now));
        self.media_at = now;
        self.media.playback_status = Some(if self.playing { "Paused" } else { "Playing" }.into());
        self.ask(now);
        self.apply_media(gfx, now);
    }

    /// The progress bar is held with the pointer at window x. Only the bar and the time change; nothing is sent yet.
    pub fn seek_drag(&mut self, gfx: &Gfx, x: f32, now: f64) {
        let at = self.seek_at(x, now);
        if self.card.seeking != Some(at) {
            self.card.set_seeking(Some(at), now);
            self.draw_progress(gfx, now);
        }
    }

    /// The fraction of the track under window x: on the lyrics panel's bar while it is open, else the media square's.
    fn seek_at(&self, x: f32, now: f64) -> f32 {
        let px = self.to_content(x, 0.0, now).0 - self.content_rect(now).x;
        if self.view_lyrics { self.lyrics.seek_frac(px) } else { Card::seek_at(px) }
    }

    /// Let go at window x: the seconds to seek to (none if the drag was dropped, e.g. the track changed).
    pub fn end_seek(&mut self, gfx: &Gfx, x: f32, now: f64) -> Option<f64> {
        self.card.seeking?;
        let secs = f64::from(self.seek_at(x, now)) * self.progress.1;
        self.card.set_seeking(None, now);
        (self.media.position_secs, self.media_at) = (Some(secs), now);
        (self.progress.0, self.progress.2) = (secs, now);
        self.ask(now);
        self.draw_progress(gfx, now);
        self.kick_progress(now);
        Some(secs)
    }

    pub fn cancel_seek(&mut self, gfx: &Gfx, now: f64) {
        if self.card.seeking.is_some() {
            self.card.set_seeking(None, now);
            self.draw_progress(gfx, now);
        }
    }

    pub fn seeking(&self) -> bool {
        self.card.seeking.is_some()
    }

    /// showControlFeedback: the message replaces the artist line for 2.2 s.
    pub fn control_feedback(&mut self, gfx: &Gfx, message: &str, now: f64) {
        self.card.error = true;
        self.card.set_artist_text(gfx, message);
        self.card.artist_visible = true;
        self.restart_scroll(1, 400.0, now);
        self.timer(Timer::Feedback, 2200.0);
        self.layer_dirty = true;
        self.dirty_all = true;
    }

    /// Light the tile under the pointer; returns the time to check again if the card is still settling.
    pub fn hover_tile(&mut self, x: f32, y: f32, now: f64) -> Option<f64> {
        if !self.card_shown() || !self.island_rect(now).contains(x, y) {
            self.clear_hot_tile(now);
            return None;
        }
        let ready_at = self.isl_w.end_time().max(self.isl_h.end_time())
            .max(self.isl_top.end_time()).max(self.band.end_time()).max(self.away_k.end_time()) + HOT_DELAY_MS;
        if now < ready_at {
            self.clear_hot_tile(now);
            return Some(ready_at);
        }
        let i = self.content_rect(now);
        let (x, y) = self.to_content(x, y, now);
        self.card.set_hot_tile(Tile::at(x - i.x, y - i.y), now);
        None
    }

    pub fn clear_hot_tile(&mut self, now: f64) {
        self.card.set_hot_tile(None, now);
    }

    pub fn show_manual_pin(&mut self, pinned: bool, now: f64) {
        self.pin_fill.set(f32::from(u8::from(pinned)), t(140.0, Ease::Ease), now);
    }

    /// The pinned line: short, centred in the shell's top margin.
    fn pin_line_rect(&self, island: Rect, thickness: f32) -> Rect {
        const W: f32 = 40.0;
        // The top margin is the same in every view (the card's, the panels', the image results').
        let middle = super::panel::EDGE * ZOOM / 2.0;
        Rect::new(island.x + (island.w - W) / 2.0, island.y + middle - thickness / 2.0, W, thickness)
    }

    pub fn card_hit(&self, x: f32, y: f32, now: f64) -> Option<Hit> {
        if !self.hover {
            return None;
        }
        let i = self.content_rect(now);
        let (x, y) = self.to_content(x, y, now);
        if !self.view() && !self.leaving && self.media_source().is_some()
            && !self.track_top.moving(now) && self.track_op.get(now) > 0.5
        {
            let title = self.title_box(now);
            let width = title.w.min(self.title.width * self.title_scale.get(now));
            if Rect::new(title.x, title.y - 2.0, width, title.h + 2.0).contains(x, y) {
                return Some(Hit::MediaTitle);
            }
        }
        let (x, y) = (x - i.x, y - i.y);
        let tile = Card::timer_box();
        if tile.contains(x, y) {
            return self.tile.hit(x - tile.x, y - tile.y).map(Hit::Timer);
        }
        let square = Card::clip_square();
        if square.contains(x, y) {
            // A recent copy copies it; anywhere else opens the full clipboard.
            return Some(self.clip_tile.hit(x - square.x, y - square.y).map_or(Hit::Clip, Hit::ClipRow));
        }
        self.card.hit(x, y).filter(|h| self.card.enabled(*h))
    }

    pub fn set_pointer(&mut self, hot: Option<Hit>, pressed: Option<Hit>, now: f64) {
        self.title_hover.set(if hot == Some(Hit::MediaTitle) { 1.0 } else { 0.0 }, super::card::TILE_HOVER, now);
        let down = hot == Some(Hit::MediaTitle) && pressed == hot;
        self.title_press.set(if down { super::panel::PRESS } else { 1.0 }, super::anim::control_scale(down), now);
        let spot = |h: Option<Hit>| match h {
            Some(Hit::Timer(spot)) => Some(spot),
            _ => None,
        };
        self.tile.set_pointer(spot(hot), spot(pressed), now);
        let clip_row = |h: Option<Hit>| if let Some(Hit::ClipRow(id)) = h { Some(id) } else { None };
        self.clip_tile.set_pointer(clip_row(hot), clip_row(pressed), now);
        self.card.set_pointer(hot, pressed, now);
    }

    /// A view opens: the fade timers of the one before it are void.
    fn enter_view(&mut self) {
        for t in [Timer::LeaveEnd, Timer::ReturnEnd, Timer::DropRows] {
            self.clear_timer(t);
        }
        (self.leaving, self.returning) = (false, false);
    }

    /// A panel opens over any other view.
    fn begin_view(&mut self, now: f64) {
        self.close_perf(true, now);
        self.close_lyrics(true, now);
        self.enter_view();
    }

    /// A view closes: unless the island itself is, the card's content fades back in after a moment.
    fn leave_view(&mut self, quiet: bool) {
        if !quiet {
            self.leaving = true;
            self.timer(Timer::LeaveEnd, island_ms(140.0));
        }
    }

    /// Restyles after a view opened or closed; the title and artist marquees restart `delay` ms on.
    fn refresh_view(&mut self, delay: f64, now: f64) {
        self.style(now);
        self.kick_wave(now);
        self.restart_scroll(0, delay, now);
        self.restart_scroll(1, delay, now);
    }

    // ---- lyrics panel (lyrics.rs)

    pub fn open_lyrics(&mut self, gfx: &Gfx, now: f64) {
        if !self.session {
            return;
        }
        self.close_perf(true, now);
        self.enter_view();
        self.view_lyrics = true;
        self.lyrics.show(now);
        self.lyrics.set_cover(self.artwork.clone(), false, now);
        self.lyrics.set_volume(self.card.volume, self.card.muted, true, now);
        self.lyrics_track(gfx, now);
        self.lyrics.settle_transport();
        for k in 0..2 {
            self.lyrics_marquee(k, 900.0);
        }
        if self.lyrics.failed {
            self.lyrics.key = None; // no answer last time: ask again
        }
        self.ask_lyrics();
        self.lyrics_sync(now);
        self.refresh_view(0.0, now);
    }

    /// `quiet`: the island itself is closing, so nothing fades back in.
    pub fn close_lyrics(&mut self, quiet: bool, now: f64) {
        if !self.view_lyrics {
            return;
        }
        self.leave_view(quiet);
        self.view_lyrics = false;
        self.lyrics.hide(now);
        self.clear_timer(Timer::LyricLine);
        (0..2).for_each(|k| self.clear_lyrics_marquee(k));
        self.refresh_view(1000.0, now);
    }

    pub fn lyrics_open(&self) -> bool {
        self.view_lyrics
    }

    pub fn lyrics_hit(&self, x: f32, y: f32, now: f64) -> Option<super::lyrics::Hot> {
        let (x, y, _) = self.in_content(x, y, now);
        self.lyrics.hit(x, y)
    }

    /// The volume under the pointer on the panel's slider; shown at once, the endpoint follows.
    pub fn lyrics_volume_at(&mut self, x: f32, y: f32, now: f64) -> f32 {
        let level = self.lyrics.volume_at(self.in_content(x, y, now).0);
        self.lyrics.set_volume(level, false, false, now);
        self.dirty_all = true;
        level
    }

    pub fn lyrics_over_volume(&self, x: f32, y: f32, now: f64) -> bool {
        let (x, y, _) = self.in_content(x, y, now);
        self.lyrics.over_volume(x, y)
    }

    /// (Re)starts a lyrics marquee (0 = title, 1 = artist) `delay` ms from now, if its text overflows.
    fn lyrics_marquee(&mut self, k: usize, delay: f64) {
        self.clear_lyrics_marquee(k);
        if let Some(wait) = self.lyrics.marquee_start(k) {
            self.timer(Timer::LyricsMarquee(k, Phase::Forward), delay + wait);
        }
        self.dirty_all = true;
    }

    fn clear_lyrics_marquee(&mut self, k: usize) {
        for phase in [Phase::Start, Phase::Forward, Phase::Back, Phase::Glided] {
            self.clear_timer(Timer::LyricsMarquee(k, phase));
        }
    }

    pub fn lyrics_wheel(&mut self, delta: i16, now: f64) {
        self.lyrics.wheel(delta, now);
    }

    /// The lyrics panel's player: what plays, what the player allows, and where it is.
    fn lyrics_track(&mut self, gfx: &Gfx, now: f64) {
        let st = &self.media;
        let title = st.title.clone().filter(|t| !t.is_empty()).unwrap_or_else(|| self.last_real_title.clone());
        let can = [st.can_skip_previous, st.can_toggle_play_pause, st.can_skip_next];
        let seekable = st.can_seek && self.progress.1 > 0.0;
        let artist = st.artist.clone().unwrap_or_default();
        let openable = st.source_app.is_some();
        let changed = self.lyrics.set_track(gfx, &title, &artist, self.playing, can, seekable, openable, now);
        for k in (0..2).filter(|k| changed[*k]) {
            self.lyrics_marquee(k, 900.0);
        }
        let secs = self.progress_now(now);
        self.lyrics.set_progress(gfx, secs, self.progress.1);
    }

    /// Asks for the playing track's lyrics, unless they are here or on their way.
    fn ask_lyrics(&mut self) {
        let title = self.media.title.clone().filter(|t| !t.is_empty());
        let artist = self.media.artist.clone().unwrap_or_default();
        let key = title.as_ref().map(|t| format!("{t}\u{1f}{artist}"));
        if key == self.lyrics.key {
            return;
        }
        self.lyrics.ask(key.clone());
        if let (Some(key), Some(title)) = (key, title) {
            self.requests.push(Request::Lyrics(key, title, artist, self.media.duration_secs));
        }
    }

    /// LRCLIB answered, or couldn't be reached.
    pub fn set_lyrics(&mut self, gfx: &Gfx, key: &str, lyrics: Result<Option<super::lyrics::Lyrics>, String>, now: f64) {
        self.lyrics.set(gfx, key, lyrics, now);
        self.lyrics_sync(now);
        self.dirty_all = true;
    }

    /// Lights the line being sung and wakes for the next one: a timer per line, nothing in between.
    fn lyrics_sync(&mut self, now: f64) {
        if !self.view_lyrics {
            return self.clear_timer(Timer::LyricLine);
        }
        let secs = self.progress_now(now);
        let (changed, next) = self.lyrics.at(secs, now);
        if changed {
            self.dirty_all = true;
        }
        match next {
            Some(next) if self.progress.3 => self.timer(Timer::LyricLine, ((next - secs) * 1000.0).max(0.0) + 15.0),
            _ => self.clear_timer(Timer::LyricLine),
        }
    }

    // ---- performance panel (performance.rs)

    pub fn toggle_performance(&mut self, now: f64) {
        if self.view_perf { self.close_perf(false, now) } else { self.open_perf(now) }
    }

    pub fn open_perf(&mut self, now: f64) {
        self.close_lyrics(true, now);
        self.enter_view();
        self.view_perf = true;
        self.performance.show(now);
        self.refresh_view(0.0, now);
    }

    /// `quiet`: the island itself is closing, so nothing fades back in.
    pub fn close_perf(&mut self, quiet: bool, now: f64) {
        if !self.view_perf {
            return;
        }
        self.leave_view(quiet);
        self.view_perf = false;
        self.performance.hide(now);
        self.refresh_view(1000.0, now);
    }

    pub fn perf_open(&self) -> bool {
        self.view_perf
    }

    pub fn perf_hit(&self, x: f32, y: f32, now: f64) -> Option<super::performance::Hot> {
        let (x, y, _) = self.in_content(x, y, now);
        self.performance.hit(x, y)
    }

    pub fn performance_active(&self) -> bool {
        self.view_perf && self.hover && !self.hidden && !self.away
    }

    /// Keep ordinary hover redraws at the original footprint; the popover and Lens use the full surface.
    pub fn paint_height(&self) -> f32 {
        if self.lens_card.is_some() { self.win.1 } else { 340.0 }
    }

    pub fn muted(&self) -> bool {
        self.card.muted
    }

    /// The home card is on screen.
    fn card_shown(&self) -> bool {
        self.hover && !self.view() && !self.away && !self.hidden
    }

    /// A volume or mute change repaints the card if it is on screen, else lands at once.
    fn volume_shown(&mut self) {
        if self.card_shown() { self.dirty_all = true; } else { self.card.settle_volume(); }
    }

    pub fn set_muted(&mut self, muted: bool, now: f64) {
        if self.view_lyrics {
            self.lyrics.set_volume(self.card.volume, muted, false, now);
            self.dirty_all = true;
        }
        if muted != self.card.muted {
            self.card.set_muted(muted, now);
            self.volume_shown();
        }
    }

    pub fn set_volume(&mut self, level: f32, now: f64) {
        if self.view_lyrics {
            self.lyrics.set_volume(level, self.card.muted, false, now);
            self.dirty_all = true;
        }
        if self.card.volume == level { return; }
        self.card.set_volume(&self.dwrite, level, now);
        self.volume_shown();
    }

    // ---- clipboard panel (clipboard.js openPanel / closePanel)

    pub fn open_panel(&mut self, now: f64) {
        self.begin_view(now);
        self.view_clip = true;
        self.panel.show(now);
        self.style(now);
        self.kick_wave(now);
        self.requests.push(Request::ClipList(String::new()));
        self.timer(Timer::FocusSearch, 380.0);
        self.timer(Timer::Ages, 30000.0);
    }

    pub fn close_panel(&mut self, quiet: bool, now: f64) {
        self.leave_view(quiet);
        self.view_clip = false;
        self.panel.hide(now);
        self.clear_timer(Timer::Ages);
        self.clear_timer(Timer::Caret);
        self.style(now);
        self.kick_wave(now);
        // Drop the rows once the panel has faded so the next open replays the entrance.
        self.timer(Timer::DropRows, 700.0);
    }

    pub fn island_left(&self, now: f64) -> f32 {
        self.content_rect(now).x
    }

    pub fn panel_open(&self) -> bool {
        self.panel.open
    }

    pub fn panel_wheel(&mut self, delta: i16, now: f64) {
        if let Some((x, y)) = self.pointer {
            let (x, y, size) = self.in_content(x, y, now);
            self.panel.size.set(size);
            self.panel.wheel(x, y, delta, now);
        }
    }

    /// Re-list soon (a capture/notice; the reference debounces these by 60 ms).
    pub fn relist_soon(&mut self) {
        self.timer(Timer::Query, 60.0);
    }

    /// Scrollbar drag in the clipboard panel (island coordinates).
    pub fn panel_bar_grab(&mut self, x: f32, y: f32, now: f64) -> bool {
        let (x, y, size) = self.in_content(x, y, now);
        self.panel.size.set(size);
        let took = self.panel.bar_grab(x, y, now);
        self.dirty_all |= took;
        took
    }
    pub fn panel_bar_drag(&mut self, y: f32, now: f64) {
        self.panel.bar_drag(self.in_content(0.0, y, now).1);
        self.dirty_all = true;
    }

    pub fn panel_hit(&self, x: f32, y: f32, now: f64) -> Option<super::clip::Hot> {
        let (x, y, size) = self.in_content(x, y, now);
        self.panel.size.set(size);
        self.panel.hit(x, y, now)
    }

    /// Runs a panel action: UI-only ones here, the rest go to the app.
    pub fn panel_action(&mut self, action: super::clip::Action, now: f64) {
        use super::clip::Action;
        match action {
            Action::Close => self.close_panel(false, now),
            Action::Query(delay) => self.timer(Timer::Query, delay),
            other => self.requests.push(Request::Clip(other)),
        }
        self.after_panel_input(now);
    }

    /// Re-arms the panel's own timers after any input (clear confirm, flashes, caret).
    pub fn after_panel_input(&mut self, now: f64) {
        if let Some(due) = self.panel.clear_timer_due() {
            self.timer(Timer::ClipTick, (due - now).max(0.0));
        }
        if self.view_calc {
            // An armed Clear gives up on a timer; nothing stays pending once it is not.
            match self.calc.disarm_due() {
                Some(due) => self.timer(Timer::CalcDisarm, (due - now).max(0.0)),
                None => self.clear_timer(Timer::CalcDisarm),
            }
        }
        self.schedule_caret(now);
        self.dirty_all = true;
    }

    pub fn set_window_focus(&mut self, focused: bool, now: f64) {
        for field in [&mut self.panel.field, &mut self.find.field] {
            field.window_focused = focused;
            field.epoch = now;
        }
        self.schedule_caret(now);
        self.dirty_all = true;
    }

    fn schedule_caret(&mut self, now: f64) {
        // The calculator has no caret.
        let due = if self.view_calc {
            None
        } else if self.view_find {
            self.find.field.caret_due(now, caret_blink())
        } else {
            self.panel.caret_due(now, caret_blink())
        };
        match due {
            Some(due) => self.timer(Timer::Caret, (due - now).max(1.0)),
            None => self.clear_timer(Timer::Caret),
        }
    }

    pub fn set_clip_list(&mut self, list: Vec<crate::clipboard::View>, now: f64) {
        self.panel.set_list(list, now);
        self.dirty_all = true;
    }

    pub fn set_clip_settings(&mut self, settings: crate::clipboard::Settings, now: f64) {
        self.panel.apply_settings(settings, now);
        self.dirty_all = true;
    }

    /// The newest copies for the Clipboard square; they move into place only while it is on screen.
    pub fn set_recent(&mut self, list: &[crate::clipboard::View], now: f64) {
        self.clip_tile.set(list, now);
        if !self.hover || self.view() || self.hidden {
            self.clip_tile.settle();
        }
        self.dirty_all = true;
    }

    /// A recent copy clicked in the Clipboard square.
    pub fn copy_recent(&mut self, id: u64) {
        self.requests.push(Request::Clip(super::clip::Action::Copy(id)));
    }

    pub fn clip_flash(&mut self, id: u64, ok: bool, now: f64) {
        self.clip_tile.flash(id, ok, now);
        self.panel.flash(id, ok, now);
        self.after_panel_input(now);
    }

    /// Screenshot / image search: the island drifts up and fades, and the capture UI opens after the fade completes.
    pub fn start_away(&mut self, lens: bool, now: f64) {
        self.away = true;
        self.style(now);
        self.timer(Timer::OpenShot(lens), island_ms(420.0));
    }

    pub fn end_away(&mut self, now: f64) {
        self.away = false;
        self.style(now);
        self.countdown_tick(now);
    }

    pub fn is_away(&self) -> bool {
        self.away
    }

    // ---- Google Lens results (lens.rs, lenshost.rs)

    /// A panel view (clipboard, file search, calculator or Lens) replaces the open card's content.
    fn view(&self) -> bool {
        self.view_clip || self.view_find || self.view_calc || self.view_countdown || self.view_perf || self.view_lyrics || self.view_lens
    }

    // ---- countdown timer (countdown.rs)

    /// What the time left adds to the idle island.
    fn idle_extra(&self) -> f32 {
        if !self.countdown.active() {
            return 0.0;
        }
        self.left_room[usize::from(self.left_text.as_ref().is_some_and(|t| t.text.len() > 5))]
    }

    /// The dormant title area (layout units): it ends as far before the clock, or the countdown beside it, as the
    /// waveform starts after the temperature.
    fn dormant_track_w(&self, note_left: f32, track_left: f32) -> f32 {
        let width = (if self.wide { IDLE_WIDE } else { IDLE.0 }) + self.idle_extra() / IDLE_ZOOM;
        if self.temp_c.is_none() {
            return width - self.idle_extra() / IDLE_ZOOM - track_left - 67.0;
        }
        // The row's clock, temperature and countdown are drawn at IDLE_ZOOM in window DIPs.
        let gap = note_left - (15.0 + self.weather_text.width / IDLE_ZOOM);
        let countdown = self.left_text.as_ref().filter(|_| self.idle_extra() > 0.0).map_or(0.0, |t| LEFT_GAP + t.width);
        width - (15.0 * IDLE_ZOOM + self.clock_text.width + countdown) / IDLE_ZOOM - gap - track_left
    }

    fn idle_width(&self) -> f32 {
        (if self.wide { IDLE_WIDE } else { IDLE.0 }) * IDLE_ZOOM + self.idle_extra()
    }

    /// A countdown is running (its clock must be kept up to date).
    pub fn counting(&self) -> bool {
        matches!(self.countdown, State::Running(_))
    }

    /// The clock that counts through sleep, against the app's.
    pub fn set_slept(&mut self, slept: f64, now: f64) {
        if (slept - self.slept).abs() > 500.0 {
            self.slept = slept;
            self.countdown_tick(now);
        }
    }

    pub fn open_countdown(&mut self, now: f64) {
        self.show_countdown(now);
        self.countdown_tick(now);
    }

    fn show_countdown(&mut self, now: f64) {
        self.begin_view(now);
        self.view_countdown = true;
        // Ringing over a closed island: its hover brings the panel.
        if self.hover {
            self.countdown_arrive(now);
        }
        self.requests.push(Request::CountdownOpen(true));
        self.refresh_view(0.0, now);
    }

    /// The panel enters; later over an island still growing from idle, once the glass is under its low buttons.
    fn countdown_arrive(&mut self, now: f64) {
        let late = if self.isl_h.get(now) < EXP_H - 1.0 { 120.0 } else { 0.0 };
        self.countdown_panel.show(self.countdown, self.countdown.left(now + self.slept), self.setup, now + late);
    }

    /// `quiet`: the island itself is closing, so nothing fades back in.
    pub fn close_countdown(&mut self, quiet: bool, now: f64) {
        if !self.view_countdown {
            return;
        }
        self.leave_view(quiet);
        self.view_countdown = false;
        self.countdown_panel.hide(now);
        self.requests.push(Request::CountdownOpen(false));
        self.refresh_view(1000.0, now);
    }

    pub fn countdown_open(&self) -> bool {
        self.view_countdown
    }

    /// The end is on show, pinned open.
    pub fn ringing(&self) -> bool {
        self.rung && self.countdown == State::Done
    }

    pub fn countdown_hit(&self, x: f32, y: f32, now: f64) -> Option<super::countdown::Hot> {
        let (x, y, _) = self.in_content(x, y, now);
        self.countdown_panel.hit(x, y)
    }

    /// A click on one of the tile's controls.
    pub fn over_timer_tile(&self, x: f32, y: f32, now: f64) -> bool {
        let c = self.content_rect(now);
        let (x, y) = self.to_content(x, y, now);
        self.hover && !self.view() && !self.away && Card::timer_box().contains(x - c.x, y - c.y)
    }

    pub fn tile_scroll(&mut self, steps: i32, now: f64) {
        if let Some(action) = self.tile.scroll(steps) { self.countdown_action(action, now); }
    }

    pub fn tile_click(&mut self, spot: super::countdown::Spot, now: f64) {
        if let Some(action) = self.tile.click(spot) {
            self.countdown_action(action, now);
        }
        self.dirty_all = true;
    }

    pub fn countdown_action(&mut self, action: super::countdown::Action, now: f64) {
        use super::countdown::Action;
        let t = now + self.slept;
        let left = self.countdown.left(t);
        let run = |seconds: u32| State::Running(t + f64::from(seconds) * 1000.0);
        match action {
            Action::Expand => return self.open_countdown(now),
            Action::Adjust(by) => self.setup = self.setup.saturating_add_signed(by).clamp(SHORTEST, LONGEST),
            Action::Set(seconds) => self.setup = seconds.clamp(SHORTEST, LONGEST),
            Action::Start => (self.total, self.countdown) = (self.setup, run(self.setup)),
            Action::Pause if self.counting() => self.countdown = State::Paused(left),
            Action::Resume if matches!(self.countdown, State::Paused(_)) => self.countdown = State::Running(t + left),
            Action::Add(seconds) => {
                // No further than the longest that can be set.
                let more = (f64::from(seconds) * 1000.0).min(f64::from(LONGEST) * 1000.0 - left).max(0.0);
                self.countdown = match self.countdown {
                    State::Running(end) => State::Running(end + more),
                    State::Paused(left) => State::Paused(left + more),
                    other => other,
                };
            }
            Action::Restart => {
                let ended = self.countdown == State::Done;
                self.countdown = run(self.total);
                if ended {
                    self.release(now);
                }
            }
            Action::Cancel => self.countdown = State::Idle,
            Action::Close if self.countdown != State::Done => return self.close_countdown(false, now),
            Action::Close | Action::Dismiss => {
                self.countdown = State::Idle;
                self.release(now);
            }
            Action::Pause | Action::Resume => {}
        }
        self.countdown_changed(now);
    }

    /// The end has been seen to: the pinned panel goes, and the pointer decides whether the island stays open
    /// (`unpinned`). Nothing to do if it was not pinned (the tile's button).
    fn release(&mut self, now: f64) {
        if std::mem::take(&mut self.rung) {
            self.view_countdown = false;
            self.countdown_panel.hide(now);
            self.requests.push(Request::LensPin(false));
        }
    }

    fn countdown_changed(&mut self, now: f64) {
        let t = now + self.slept;
        let left = self.countdown.left(t);
        self.countdown_panel.set_state(self.countdown, left, self.setup, now);
        self.tile.set_state(self.countdown, left, self.setup, now);
        self.set_left_text(left);
        // The restyle sets the new rhythm (none while paused or without a countdown).
        self.clear_timer(Timer::Countdown);
        super::overlay::set_idle_width(self.idle_width());
        self.style(now);
        self.dirty_all = true;
    }

    /// Lays the idle row's time out when it reads differently. True if it did.
    fn set_left_text(&mut self, left: f64) -> bool {
        if !self.countdown.active() {
            return false;
        }
        let text = super::countdown::label(left);
        if self.left_text.as_ref().is_some_and(|t| t.text == text) {
            return false;
        }
        self.left_text = self.clock_font.layout(&self.dwrite, &text).ok();
        true
    }

    /// Ends the countdown when its time has come, else keeps what shows it up to date.
    fn countdown_tick(&mut self, now: f64) {
        if self.countdown == State::Idle {
            return;
        }
        self.clear_timer(Timer::Countdown);
        if matches!(self.countdown, State::Running(end) if now + self.slept >= end) {
            self.countdown = State::Done;
            self.rung = false;
            self.requests.push(Request::Chime);
            self.countdown_panel.set_state(self.countdown, 0.0, self.setup, now);
            self.tile.set_state(self.countdown, 0.0, self.setup, now);
            super::overlay::set_idle_width(self.idle_width());
            self.style(now);
        }
        if self.countdown == State::Done {
            if !self.rung {
                // The screenshot overlay and image search results come first.
                if self.view_lens || self.away {
                    self.timer(Timer::Countdown, 1000.0);
                } else {
                    self.ring(now);
                }
            }
            return;
        }
        self.countdown_rhythm(now);
    }

    /// While running: lays out what can be seen of the time left (the idle row, the card's tile, the panel), only when it
    /// reads differently, and sets the one timer: the next second while it can be seen, else the end. Run again whenever
    /// what shows changes. Nothing otherwise.
    fn countdown_rhythm(&mut self, now: f64) {
        let State::Running(end) = self.countdown else { return };
        let left = (end - now - self.slept).max(0.0);
        let card = self.hover && !self.view();
        let seen = !self.hidden && (!self.hover || card || self.view_countdown);
        if !self.hidden {
            let wider = self.idle_extra();
            if !self.hover && self.set_left_text(left) {
                if self.idle_extra() != wider {
                    super::overlay::set_idle_width(self.idle_width());
                    // (Sets the rhythm itself.)
                    return self.style(now);
                }
                // All its room: a narrower reading ("9:59" after "10:00") must clear the old one.
                let r = self.left_rect(now);
                self.dirty = self.dirty.union(Rect::new(r.x + r.w - wider, r.y, wider, r.h).inflate(4.0));
            }
            if card && self.tile.set_time(left) {
                let (i, b) = (self.content_rect(now), Card::timer_box());
                self.dirty = self.dirty.union(self.to_window(Rect::new(i.x + b.x, i.y + b.y, b.w, 26.0), now).inflate(2.0));
            }
            if self.view_countdown && self.countdown_panel.set_time(left) {
                let r = CountdownPanel::time_rect(self.content_rect(now));
                self.dirty = self.dirty.union(self.to_window(r, now));
            }
        }
        // A little past the boundary, so the new second is there.
        self.timer(Timer::Countdown, if seen { super::countdown::next_second(left) } else { left } + 5.0);
    }

    /// The island springs open on "Time's up" and stays until dismissed (hidden now: when it returns).
    fn ring(&mut self, now: f64) {
        self.rung = true;
        if self.panel.open {
            self.close_panel(true, now);
        }
        self.close_find(true, now);
        self.close_calc(true, now);
        // Already being watched: its buttons have changed in place.
        if !(self.view_countdown && self.countdown_panel.open) {
            self.show_countdown(now);
        }
        // After the panels' own unpinning.
        self.requests.push(Request::LensPin(true));
    }

    /// A thin line three quarters of the idle island's height, midway between the time left and the clock, fading out
    /// at both ends.
    fn paint_divider(&self, dc: &ID2D1DeviceContext, base: Matrix3x2, op: f32, middle: f32, island: Rect, now: f64) {
        let mut slot = self.divider.borrow_mut();
        if slot.is_none() {
            *slot = divider_brush(dc, 0xffffff, DIVIDER_ALPHA).ok();
        }
        let Some(brush) = &*slot else { return };
        // Whole pixels once the island rests; free while it moves.
        let x = middle - DIVIDER_W / 2.0;
        let x = if self.isl_w.moving(now) { x } else { x.round() };
        let (top, bottom) = (island.y + PILL.1 / 8.0, island.y + PILL.1 * 7.0 / 8.0);
        unsafe {
            dc.SetTransform(&d2d(base));
            brush.SetStartPoint(d2d(gfx::Pt { x, y: top }));
            brush.SetEndPoint(d2d(gfx::Pt { x, y: bottom }));
            brush.SetOpacity(op);
            dc.FillRectangle(&D2D_RECT_F { left: x, top, right: x + DIVIDER_W, bottom }, brush);
        }
    }

    fn left_rect(&self, now: f64) -> Rect {
        // Beside the clock, which rides the shell's right edge.
        let c = self.content_rect(now);
        let right = c.x + c.w * self.zoom.get(now) - self.clock_inset.get(now) - self.clock_text.width - LEFT_GAP;
        let width = self.left_text.as_ref().map_or(0.0, |t| t.width);
        Rect::new(right - width, self.island_rect(now).y + self.top_y.get(now), width, 18.0 * IDLE_ZOOM)
    }

    // ---- calculator panel (calc.rs)

    pub fn open_calc(&mut self, now: f64) {
        self.begin_view(now);
        for t in [Timer::DropCalc, Timer::CalcCopied, Timer::CalcDisarm] {
            self.clear_timer(t);
        }
        self.view_calc = true;
        self.calc.show(now);
        self.requests.push(Request::CalcOpen(true));
        self.refresh_view(0.0, now);
        self.after_panel_input(now);
    }

    /// `quiet`: the island itself is closing, so nothing fades back in.
    pub fn close_calc(&mut self, quiet: bool, now: f64) {
        if !self.view_calc {
            return;
        }
        self.leave_view(quiet);
        self.view_calc = false;
        self.calc.hide(now);
        self.clear_timer(Timer::Caret);
        self.clear_timer(Timer::CalcCopied);
        self.clear_timer(Timer::CalcDisarm);
        self.requests.push(Request::CalcOpen(false));
        self.refresh_view(1000.0, now);
        // Drop the rows once the panel has faded.
        self.timer(Timer::DropCalc, 700.0);
    }

    pub fn calc_open(&self) -> bool {
        self.view_calc
    }

    pub fn calc_hit(&self, x: f32, y: f32, now: f64) -> Option<super::calc::Hot> {
        let (x, y, size) = self.in_content(x, y, now);
        self.calc.size.set(size);
        self.calc.hit(x, y, now)
    }

    /// Closing is done here; the copy goes to the app.
    pub fn calc_action(&mut self, action: super::calc::Action, now: f64) {
        use super::calc::Action;
        match action {
            Action::Close => self.close_calc(false, now),
            Action::Copy(text) => self.requests.push(Request::CalcCopy(text)),
        }
        self.after_panel_input(now);
    }

    /// The clipboard answered a calculator copy.
    pub fn calc_copied(&mut self, ok: bool, now: f64) {
        if self.calc.copied(ok, now) {
            self.timer(Timer::CalcCopied, super::calc::COPIED_MS);
            self.dirty_all = true;
        }
    }

    // ---- file search panel (find.rs)

    pub fn open_find(&mut self, now: f64) {
        self.begin_view(now);
        self.clear_timer(Timer::DropFind);
        self.view_find = true;
        self.find.show(now);
        self.requests.push(Request::FindOpen(true));
        self.refresh_view(0.0, now);
        self.after_panel_input(now);
    }

    /// `quiet`: the island itself is closing, so nothing fades back in.
    pub fn close_find(&mut self, quiet: bool, now: f64) {
        if !self.view_find {
            return;
        }
        self.leave_view(quiet);
        self.view_find = false;
        self.find.hide(now);
        self.clear_timer(Timer::Caret);
        self.requests.push(Request::FindOpen(false));
        self.refresh_view(1000.0, now);
        // Drop the rows once the panel has faded.
        self.timer(Timer::DropFind, 700.0);
    }

    /// The Clipboard square on the open card, in window units (where a drag from it began).
    pub fn clip_square_rect(&self, now: f64) -> Rect {
        let (c, z, s) = (self.content_rect(now), self.zoom.get(now), Card::clip_square());
        Rect::new(c.x + s.x * z, c.y + s.y * z, s.w * z, s.h * z)
    }

    pub fn find_open(&self) -> bool {
        self.view_find
    }

    /// Whether (x, y) is on the island.
    pub fn contains(&self, x: f32, y: f32, now: f64) -> bool {
        self.island_rect(now).contains(x, y)
    }

    /// Scrollbar drag in the file search panel (island coordinates).
    pub fn find_bar_grab(&mut self, x: f32, y: f32, now: f64) -> bool {
        let (x, y, size) = self.in_content(x, y, now);
        self.find.size.set(size);
        let took = self.find.bar_grab(x, y, now);
        self.dirty_all |= took;
        took
    }
    pub fn find_bar_drag(&mut self, y: f32, now: f64) {
        self.find.bar_drag(self.in_content(0.0, y, now).1);
        self.dirty_all = true;
    }

    pub fn find_hit(&self, x: f32, y: f32, now: f64) -> Option<super::find::Hot> {
        let (x, y, size) = self.in_content(x, y, now);
        self.find.size.set(size);
        self.find.hit(x, y, now)
    }

    pub fn find_wheel(&mut self, delta: i16, now: f64) {
        if let Some((x, y)) = self.pointer {
            let (x, y, size) = self.in_content(x, y, now);
            self.find.size.set(size);
            self.find.wheel(x, y, delta, now);
        }
    }

    /// Closing is done here; the rest goes to the app. Opening something closes the panel too.
    pub fn find_action(&mut self, action: super::find::Action, now: f64) {
        use super::find::Action;
        match action {
            Action::Close => self.close_find(false, now),
            Action::Query(text) => self.requests.push(Request::Find(Action::Query(text))),
            // The prompt takes focus, which closes the panel by itself.
            Action::EnableDrive => self.requests.push(Request::Find(Action::EnableDrive)),
            launch => {
                self.requests.push(Request::Find(launch));
                self.close_find(false, now);
            }
        }
        self.after_panel_input(now);
    }

    /// The region was released: the island springs open to the results card (pinned open), saying "Searching…" until
    /// the helper's page has painted over it. `work` is the monitor's work area (DIPs); the app must resize the
    /// window to `window_size` before painting.
    pub fn open_lens(&mut self, gfx: &Gfx, work: (f32, f32), now: f64) {
        use super::anim::island_td as td;
        if self.view_lens {
            return;
        }
        self.lens_card = Some(lens_card(work, ISLAND_TOP));
        self.shrinking = false;
        self.clear_timer(Timer::LensShrink);
        self.view_lens = true;
        self.lens_failed = false;
        self.lens_show_sent = false;
        self.leaving = false;
        self.returning = false;
        self.set_lens_text(gfx, "Searching…");
        let sp = Ease::Bounce;
        self.lens_op.set(1.0, td(220.0, Ease::Ease, 150.0), now);
        self.lens_ty.set(0.0, td(704.0, sp, 150.0), now);
        self.lens_s.set(1.0, td(704.0, sp, 150.0), now);
        self.requests.push(Request::LensPin(true));
        self.style(now);
        self.kick_wave(now);
        self.kick_progress(now);
        self.restart_scroll(0, 0.0, now);
        self.restart_scroll(1, 0.0, now);
        self.dirty_all = true;
    }

    fn set_lens_text(&mut self, gfx: &Gfx, text: &str) {
        if let Ok(layout) = self.lens_font.layout(&gfx.dwrite, text) {
            self.lens_text = layout;
        }
    }

    pub fn lens_open(&self) -> bool {
        self.view_lens
    }

    pub fn lens_failed(&self) -> bool {
        self.lens_failed
    }

    /// The web view's rect in window DIPs: the image-search card's, inset.
    pub fn lens_rect(&self) -> Rect {
        let (w, h) = self.lens_card.unwrap_or(LENS_MIN);
        Rect::new(self.win.0 / 2.0 - w / 2.0, ISLAND_TOP, w, h).inflate(-LENS_INSET)
    }

    /// The web view's corner radius (DIPs): concentric with the card's, like the tiles'.
    pub fn lens_radius(&self) -> f32 {
        LENS_RESULT_RADIUS
    }

    /// The size (DIPs) the window should have.
    pub fn window_size(&self) -> (f32, f32) {
        self.lens_card.map_or((WIN_W, WIN_H), |card| lens_window(card, ISLAND_TOP))
    }

    /// The window's size (DIPs) once the app has set it.
    pub fn window(&self) -> (f32, f32) {
        self.win
    }

    pub fn set_window(&mut self, size: (f32, f32)) {
        self.win = size;
        self.dirty_all = true;
        self.layer_dirty = true;
    }

    /// True once, when the open motion has settled (the view must not meet the spring's overshoot).
    pub fn lens_wants_show(&mut self, now: f64) -> bool {
        let ready = self.view_lens && !self.lens_failed && !self.lens_show_sent && self.hover && !self.animating(now);
        self.lens_show_sent |= ready;
        ready
    }

    /// The page is entering over the card: the label steps aside.
    pub fn lens_shown(&mut self, now: f64) {
        use super::anim::island_t as t;
        if !self.view_lens {
            return;
        }
        self.lens_op.set(0.0, t(110.0, Ease::Ease), now);
        self.dirty_all = true;
    }

    /// The search failed: the card says why for a moment, then closes.
    pub fn lens_error(&mut self, gfx: &Gfx, message: &str, now: f64) {
        if !self.view_lens || self.lens_failed {
            return;
        }
        self.lens_failed = true;
        self.clock_op.set(1.0, t(160.0, Ease::Ease), now);
        self.set_lens_text(gfx, message);
        self.lens_op.set(1.0, t(160.0, Ease::Ease), now);
        self.timer(Timer::LensNotice, 2600.0);
        self.dirty_all = true;
    }

    /// Closes the results: the view (if it is up) and the label fade first, then the card closes; the clock and
    /// temperature stay and glide to their dormant places.
    pub fn close_lens(&mut self, now: f64) {
        use super::anim::island_t as t;
        if !self.view_lens {
            return;
        }
        self.requests.push(Request::LensClose);
        self.lens_op.set(0.0, t(110.0, Ease::Ease), now);
        let view_up = self.lens_show_sent && !self.lens_failed;
        self.timer(Timer::LensCloseEnd, if view_up { CLOSE_FADE_MS } else { island_ms(110.0) });
        self.dirty_all = true;
    }

    fn finish_lens(&mut self) {
        if !self.view_lens {
            return;
        }
        self.clear_timer(Timer::LensNotice);
        self.clear_timer(Timer::LensCloseEnd);
        self.view_lens = false;
        self.shrinking = true;
        // The close spring is done by then.
        self.timer(Timer::LensShrink, island_ms(960.0) + f64::from(CLOSE_FADE_LEAD_MS));
        // No restyle yet: the app unpins, then says where the pointer is (`unpinned`), so the card has one target.
        self.requests.push(Request::LensPin(false));
        self.dirty_all = true;
    }

    /// The results are gone and the pointer decides again: over the normal card, the island stays open (the card's
    /// content comes back like after the clipboard panel); otherwise it closes.
    pub fn unpinned(&mut self, gfx: &Gfx, over: bool, now: f64) {
        use super::anim::{island_t as t, island_td as td};
        // The clock fades back in with the temperature: at once on a card that stays open, late on one that closes.
        let fade = if over && self.hover { t(200.0, Ease::Ease) } else { td(300.0, Ease::Ease, 220.0) };
        self.clock_op.set(1.0, fade, now);
        if !over && self.hover {
            self.set_hover(gfx, false, now);
            return;
        }
        self.leave_view(!self.hover);
        self.style(now);
        self.kick_wave(now);
        self.kick_progress(now);
        self.restart_scroll(0, 1000.0, now);
        self.restart_scroll(1, 1000.0, now);
    }

    /// Opacity and transform of the whole island (`data-away`), applied to the root visual.
    pub fn root_transform(&self, now: f64) -> (f32, Matrix3x2) {
        let k = self.away_k.get(now);
        let top = self.isl_top.get(now);
        let s = 1.0 - 0.04 * k;
        (self.isl_op.get(now), mul(scale_at(s, s, self.win.0 / 2.0, top), translate(0.0, -14.0 * k)))
    }

    pub fn media_source(&self) -> Option<&str> { self.media.source_app.as_deref() }

    pub fn wants_artwork(&self, now: f64) -> bool {
        !self.hidden && self.session
            // The lyrics panel shows the cover too, until it has faded away.
            && ((self.hover && ((!self.view() && !self.leaving) || self.view_lyrics || self.lyrics.visible(now)))
                || ((self.artwork.is_some() || self.media.artwork.is_some()) && self.card.media_opacity(now) > 0.0))
    }

    pub fn set_gauges(&mut self, gfx: &Gfx, sample: crate::perf::Sample) {
        if self.performance_active() {
            self.performance.sample(gfx, sample);
            self.dirty_all = true;
        }
    }

    fn set_title_text(&mut self, gfx: &Gfx, text: &str) {
        if text != self.title_text && let Ok(layout) = self.title_font.layout(&gfx.dwrite, text) {
            self.title_text = text.to_owned();
            self.title = layout;
            self.dirty_all = true;
        }
    }

    pub fn set_hover(&mut self, gfx: &Gfx, hover: bool, now: f64) {
        if hover == self.hover {
            return;
        }
        // What is invisible now must not travel from where it was: it appears where it belongs.
        let unseen = self.fliers_unseen(now);
        // The title as it is right now, before anything below moves it: its scroll, and how much of its text shows.
        let spot = self.scroll_value(0, now);
        let slice = self.title_box(now).w / self.title_scale.get(now);
        let dipping = self.scrollers[0].dip.is_some();
        if !hover && self.view() && !self.view_lens {
            let c = self.content_rect(now);
            self.gone = Some((now, c.w, c.h));
            self.gone_op.snap(1.0);
            self.gone_op.set(0.0, super::anim::island_t(300.0, Ease::Ease), now);
        }
        if hover {
            self.fit.set(0.0, super::anim::island_t(200.0, Ease::Ease), now);
        } else {
            self.fit.snap(1.0);
        }
        self.hover = hover;
        // "Content returning to a card that stays open" ends when the pointer moves on; left set, it made elements jump.
        (self.leaving, self.returning) = (false, false);
        self.clear_timer(Timer::LeaveEnd);
        self.clear_timer(Timer::ReturnEnd);
        // Likewise the idle row's snap to a new width, which would make the title jump instead of fly.
        self.snap = false;
        self.clear_timer(Timer::SnapEnd);
        // A normal open bounces again once nothing wider than the normal card is left of the image search's.
        if hover && self.isl_w.get(now) <= LENS_MIN.0 {
            self.shrinking = false;
        }
        // Marks the collapse so it keeps its own fast title slide.
        self.clear_timer(Timer::ClosingEnd);
        self.closing = !hover;
        if !hover {
            self.timer(Timer::ClosingEnd, island_ms(900.0) + f64::from(CLOSE_FADE_LEAD_MS));
        }
        self.clear_timer(Timer::PanelReset);
        // The search panel holds the island open while it has focus; if it could not take it, leaving closes it.
        self.close_find(true, now);
        self.close_calc(true, now);
        // A countdown's end stays until dismissed, whatever hides or shows the island.
        if !self.ringing() {
            self.close_countdown(true, now);
        } else if hover {
            self.countdown_arrive(now);
        } else {
            self.countdown_panel.hide(now);
        }
        if hover && self.panel.open {
            // Coming back from the panel is a normal open.
            self.close_panel(true, now);
        } else if !hover && self.panel.open {
            self.panel.fade_out(now);
            self.timer(Timer::PanelReset, island_ms(700.0));
        }
        self.style(now);
        self.kick_wave(now);
        self.kick_progress(now);
        if unseen[0] {
            self.title_reveal.snap(1.0);
            self.restart_scroll(0, island_ms(1000.0), now);
        } else {
            self.carry_title(spot, slice, dipping);
        }
        self.restart_scroll(1, island_ms(1000.0), now);
        self.appear_in_place(unseen, now);
        if hover {
            self.draw_progress(gfx, now);
        } else {
            self.tile.set_pointer(None, None, now);
        }
        self.countdown_tick(now);
        // The title's flight bows slightly to the right.
        // Every flight of a title that can be seen bows, one turned back mid-way too: the new bow starts where the old
        // one is, so nothing jerks sideways.
        if self.session && !unseen[0] && !(hover && self.view())
            && (self.track_left.moving(now) || self.track_top.moving(now))
        {
            let start = now + self.track_top.start_delay();
            let remaining = self.track_left.end_time().max(self.track_top.end_time()) - start;
            self.arc = Some((start, island_ms(if hover { 560.0 } else { 640.0 }).min(remaining).max(1.0), self.arc_x(now)));
        }
        if self.session && !unseen[1] && !(hover && self.view()) && self.wave_left.moving(now) {
            let start = now + self.wave_left.start_delay();
            self.wave_arc = Some((start, (self.wave_left.end_time() - start).max(1.0), self.wave_arc_x(now)));
        }
    }

    /// A title that can be seen flies as one piece: its scroll stays where it is and no further text comes into view;
    /// after landing it holds, then scrolls on from there.
    fn carry_title(&mut self, spot: f32, slice: f32, dipping: bool) {
        for phase in [Phase::Start, Phase::Forward, Phase::Back] {
            self.clear_timer(Timer::Scroll(0, phase));
        }
        // A dip already under way (the title just changed) finishes: cutting it would flash the text.
        if !dipping {
            self.clear_timer(Timer::Scroll(0, Phase::Glided));
            self.scrollers[0] = Scroller { at: spot, carried: true, ..Scroller::default() };
        }
        self.title_slice = slice;
        self.title_reveal.snap(0.0);
        self.timer(Timer::Scroll(0, Phase::Start), island_ms(LANDED_MS));
        self.layer_dirty = true;
    }

    /// Which of the title and waveform can't be seen right now.
    fn fliers_unseen(&self, now: f64) -> [bool; 2] {
        [&self.track_op, &self.wave_op].map(|p| p.get(now) < 0.05)
    }

    /// The title and waveform that were invisible (`unseen`) skip their flight: they fade in where they belong
    /// and settle with a slight bounce.
    fn appear_in_place(&mut self, unseen: [bool; 2], now: f64) {
        use super::anim::island_td as td;
        if self.shrinking && !self.hover && unseen == [true; 2] {
            return; // leaving the image search has its own, later fade in place
        }
        // Late enough for the growing glass to be under them, or the shrinking one to be clear.
        let delay = if self.hover { 170.0 } else { 120.0 };
        let pop = td(700.0, Ease::Bounce, delay);
        let show = |p: &mut Prop| {
            let to = p.target();
            p.snap(p.get(now));
            p.set(to, td(220.0, Ease::Ease, delay), now);
        };
        let place = |props: &mut [&mut Prop]| props.iter_mut().for_each(|p| p.snap(p.target()));
        let grow = |p: &mut Prop, from: f32| {
            let to = p.target();
            p.snap(from);
            p.set(to, pop, now);
        };
        if unseen[0] && self.track_op.target() > 0.0 {
            show(&mut self.track_op);
            place(&mut [&mut self.track_left, &mut self.track_top, &mut self.track_w, &mut self.track_h, &mut self.title_scale]);
            self.arc = None;
            // A marquee left part-way would hide the entrance below: start it at rest.
            self.scrollers[0] = Scroller::default();
            self.clear_timer(Timer::Scroll(0, Phase::Glided));
            self.layer_dirty = true;
            // Scale only: a rise would move the text inside its own clip and cut it in half.
            self.title_ty.snap(self.title_ty.target());
            grow(&mut self.title_s2, 0.94);
        }
        if unseen[1] && self.wave_op.target() > 0.0 {
            self.wave_arc = None;
            show(&mut self.wave_op);
            place(&mut [&mut self.wave_left, &mut self.wave_top, &mut self.wave_w, &mut self.wave_h, &mut self.wave_gap, &mut self.bar_w]);
            grow(&mut self.wave_scale, 0.6);
        }
    }

    /// Releases every device resource (brushes, bitmaps); each is made again from its pixels when next painted.
    pub fn drop_gpu(&mut self) {
        self.divider.take();
        self.rim.take();
        self.title_underline.take();
        self.pin_brush.take();
        self.artwork_brush.take();
        self.artwork_slide = None;
        self.calc.drop_gpu();
        self.tile.drop_gpu();
        self.find.drop_gpu();
        self.lyrics.drop_gpu();
        self.panel.drop_gpu();
    }

    /// After a device loss: also the title layers (visuals and surfaces of the old DComp device), then everything repaints.
    pub fn reset_device(&mut self, gfx: &Gfx) -> windows::core::Result<()> {
        self.drop_gpu();
        self.layers = [TitleLayer::new(gfx)?, TitleLayer::new(gfx)?];
        self.dirty_all = true;
        Ok(())
    }

    pub fn set_hidden(&mut self, hidden: bool, now: f64) {
        self.hidden = hidden;
        if hidden {
            self.close_perf(true, now);
            self.close_lyrics(true, now);
        }
        self.kick_wave(now);
        self.countdown_tick(now);
        if !hidden {
            self.dirty_all = true;
            self.timer(Timer::Clock, 0.0);
        }
    }

    pub fn on_timer(&mut self, gfx: &Gfx, timer: Timer, now: f64) {
        match timer {
            Timer::ArtworkSlide => {
                self.artwork_slide = None;
                let latest = self.media.artwork.clone();
                self.update_artwork(&latest, now);
                self.dirty_artwork(now);
            }
            Timer::SetWide(wide) => self.set_wide(wide, now),
            Timer::LyricLine => self.lyrics_sync(now),
            Timer::LyricsMarquee(k, phase) => {
                if self.view_lyrics && let Some((next, wait)) = self.lyrics.marquee_step(k, phase, now) {
                    self.timer(Timer::LyricsMarquee(k, next), wait);
                }
            }
            Timer::SnapEnd => {
                self.snap = false;
                self.style(now);
                self.restart_scroll(0, 900.0, now);
            }
            Timer::TitleText => {
                let text = std::mem::take(&mut self.pending_title);
                self.set_title_text(gfx, &text);
            }
            Timer::ClosingEnd => {
                self.closing = false;
                self.style(now);
            }
            Timer::Clock => {
                let text = local_clock();
                if self.clock_font.relayout(&gfx.dwrite, &mut self.clock_text, &text) {
                    self.dirty_all = true;
                    self.style(now);
                }
                self.schedule_clock();
            }
            Timer::Wave => self.wave_tick(now),
            Timer::Scroll(k, phase) => {
                // Landed: the rest of the window opens.
                if k == 0 && phase == Phase::Start {
                    // Eased only if some text is actually held back: otherwise no frames are spent on it.
                    let rest = self.track_width(now).min((self.title.width + self.scroll_value(0, now)) * self.title_scale.get(now));
                    if self.title_window(now) + 0.5 < rest {
                        self.title_reveal.set(1.0, t(300.0, Ease::Ease), now);
                        self.dirty_all = true;
                    } else {
                        self.title_reveal.snap(1.0);
                    }
                }
                self.scroll_step(k, phase, now)
            }
            Timer::Progress => {
                self.draw_progress(gfx, now);
                self.kick_progress(now);
            }
            Timer::LeaveEnd => {
                self.leaving = false;
                self.returning = true; // same fade-in for every playback state
                self.style(now);
                self.timer(Timer::ReturnEnd, island_ms(450.0));
            }
            Timer::ReturnEnd => {
                self.returning = false;
                self.style(now);
            }
            Timer::DropRows => self.panel.drop_rows(),
            Timer::DropFind => {
                if !self.find.open {
                    self.find.drop_rows();
                }
            }
            Timer::DropCalc => {
                if !self.calc.open {
                    self.calc.drop_rows();
                }
            }
            Timer::Countdown => self.countdown_tick(now),
            Timer::CalcCopied => {
                self.calc.end_flash(now);
                self.dirty_all = true;
            }
            Timer::CalcDisarm => {
                self.calc.tick(now);
                self.dirty_all = true;
            }
            Timer::PanelReset => {
                if !self.hover && self.panel.open {
                    self.close_panel(true, now);
                }
            }
            Timer::FocusSearch => {
                self.panel.focus_search(now);
                self.schedule_caret(now);
                self.dirty_all = true;
            }
            Timer::Ages => {
                if self.panel.open {
                    if self.panel.refresh_ages() {
                        self.dirty_all = true;
                    }
                    self.timer(Timer::Ages, 30000.0);
                }
            }
            Timer::Query => self.requests.push(Request::ClipList(self.panel.field.query.trim().to_owned())),
            Timer::ClipTick => {
                if self.panel.tick(now) {
                    self.after_panel_input(now);
                } else if let Some(due) = self.panel.clear_timer_due() {
                    self.timer(Timer::ClipTick, (due - now).max(0.0)); // not due yet: re-arm without a repaint
                }
            }
            Timer::Caret => {
                let i = self.content_rect(now);
                let r = if self.view_find { self.find.search_rect(i) } else { self.panel.search_rect(i, now) };
                self.dirty = self.dirty.union(self.to_window(r, now).inflate(2.0));
                self.schedule_caret(now);
            }
            Timer::OpenShot(lens) => self.requests.push(Request::OpenShot(lens)),
            Timer::LensNotice => self.close_lens(now),
            Timer::LensCloseEnd => self.finish_lens(),
            // The window only shrinks under an island at rest.
            Timer::LensShrink if self.isl_w.moving(now) || self.isl_h.moving(now) => self.timer(Timer::LensShrink, 100.0),
            Timer::LensShrink => {
                self.shrinking = false;
                self.lens_card = None;
                self.requests.push(Request::Resize);
                self.style(now);
            }
            Timer::Resync => self.unask(),
            Timer::Feedback => {
                self.card.error = false;
                self.apply_media(gfx, now);
                self.layer_dirty = true;
            }
        }
    }

    fn schedule_clock(&mut self) {
        let ms = now_wall_ms();
        self.timer(Timer::Clock, 60000.0 - ms % 60000.0);
    }

    // ---- waveform

    fn wave_moving(&self) -> bool {
        self.playing && !self.hidden && !(self.hover && self.view())
    }

    fn kick_wave(&mut self, now: f64) {
        let target = if self.playing { 1.0 } else { 0.0 };
        if target != self.wave_target {
            self.wave_from = self.wave_live;
            self.wave_target = target;
            self.wave_at = now;
        }
        if !self.wave_running {
            self.wave_tick(now);
        }
    }

    fn wave_tick(&mut self, now: f64) {
        self.wave_running = false;
        let glide = ((now - self.wave_at) / LIVE_GLIDE).min(1.0) as f32;
        self.wave_live = self.wave_from + (self.wave_target - self.wave_from) * Ease::EaseInOut.apply(glide);
        let clock = now_wall_ms();
        // (A long gap, e.g. after a pause, just catches up.)
        let dt = (now - self.wave_last).clamp(0.0, 100.0);
        self.wave_last = now;
        for (i, (bar, raw)) in self.bars.iter_mut().zip(&mut self.wave_raw).enumerate() {
            let target = wave_shape(i, clock);
            let tau = if target > *raw { WAVE_RISE_MS } else { WAVE_FALL_MS };
            *raw += (target - *raw) * (1.0 - (-dt / tau).exp()) as f32;
            let shape = WAVE_FLOOR + (1.0 - WAVE_FLOOR) * *raw;
            *bar = 0.2 + (WAVE_AMPS[i] * shape - 0.2) * self.wave_live;
        }
        self.dirty = self.dirty.union(self.to_window(self.wave_bounds(now), now).inflate(2.0));
        if glide < 1.0 || self.wave_moving() {
            self.wave_running = true;
            self.timer(Timer::Wave, 1000.0 / WAVE_FPS);
        }
    }

    // ---- marquees (main.js makeScroller): 0 = title, 1 = artist

    pub fn restart_scroll(&mut self, k: usize, delay: f64, now: f64) {
        self.scroll_stop(k, now);
        self.timer(Timer::Scroll(k, Phase::Start), delay);
    }

    fn scroll_value(&self, k: usize, now: f64) -> f32 {
        let s = &self.scrollers[k];
        if let Some((from, start)) = s.dip {
            let e = dip_ease(now, start);
            return if e < 0.45 { from } else if e < 0.55 { from * (1.0 - (e - 0.45) / 0.1) } else { 0.0 };
        }
        s.glide.map_or(s.at, |g| g.value(now))
    }

    fn scroll_opacity(&self, k: usize, now: f64) -> f32 {
        match self.scrollers[k].dip {
            Some((_, start)) => {
                let e = dip_ease(now, start);
                if e < 0.45 { 1.0 - e / 0.45 } else if e < 0.55 { 0.0 } else { (e - 0.55) / 0.45 }
            }
            None => 1.0,
        }
    }

    fn scroll_stop(&mut self, k: usize, now: f64) {
        for phase in [Phase::Start, Phase::Forward, Phase::Back, Phase::Glided] {
            self.clear_timer(Timer::Scroll(k, phase));
        }
        let s = &self.scrollers[k];
        if s.glide.is_none() && s.dip.is_none() && s.at == 0.0 {
            return;
        }
        let current = self.scroll_value(k, now);
        self.layer_dirty = true;
        let s = &mut self.scrollers[k];
        *s = Scroller::default();
        if current == 0.0 {
            return;
        }
        s.returning = true;
        // A long way back would roll the text across the box while the island moves: dip it out instead.
        if current.abs() > 24.0 {
            s.dip = Some((current, now));
            self.timer(Timer::Scroll(k, Phase::Glided), DIP_MS);
        } else {
            s.glide = Some(Glide { from: current, to: 0.0, start: now, dur: 450.0, ease: Ease::Bezier(0.2, 0.8, 0.2, 1.0) });
            self.timer(Timer::Scroll(k, Phase::Glided), 450.0);
        }
    }

    fn track_width(&self, now: f64) -> f32 {
        self.track_w.get(now).max(0.0)
    }

    /// The part of the title's window that shows text: all of it, except around a flight (see `carry_title`).
    fn title_window(&self, now: f64) -> f32 {
        let (w, k) = (self.track_width(now), self.title_reveal.get(now));
        let slice = (self.title_slice * self.title_scale.get(now)).min(w);
        if k >= 1.0 { w } else { slice + (w - slice) * k }
    }

    fn scroll_step(&mut self, k: usize, phase: Phase, now: f64) {
        match phase {
            Phase::Start => {
                // Visual scale, text width, clip width and whether this marquee may run.
                let home = self.session && !(self.view_lens || self.view_find || self.view_calc || self.view_countdown || self.view_perf || self.view_lyrics);
                let (scale, width, clip, enabled) = if k == 0 {
                    (self.title_scale.get(now) * self.title_s2.get(now), self.title.width, self.track_width(now), home)
                } else {
                    (1.0, self.card.artist().width, Card::artist_box().w, home && self.hover && self.card.artist_visible)
                };
                let overflow = width * scale - clip;
                if !enabled {
                    return;
                }
                let Scroller { at, carried, .. } = self.scrollers[k];
                if overflow <= 1.0 {
                    // It all fits here: a text carried over scrolled only has to go home.
                    if at != 0.0 {
                        self.scrollers[k] = Scroller { at, end: at, cycle: 1000.0, returning: true, ..Scroller::default() };
                        self.timer(Timer::Scroll(k, Phase::Back), LANDED_HOLD_MS);
                    }
                    return;
                }
                let cycle = ((overflow / 14.0 + 3.0) * 1000.0).max(4000.0);
                self.scrollers[k] = Scroller { at, cycle, end: -(overflow + 4.0) / scale, ..Scroller::default() };
                self.timer(Timer::Scroll(k, Phase::Forward), if carried { LANDED_HOLD_MS } else { cycle as f64 * 0.18 });
            }
            Phase::Forward | Phase::Back => {
                let s = &mut self.scrollers[k];
                let forward = phase == Phase::Forward;
                // The first way out starts where a flight left the text (past this state's end, even), at the usual pace.
                let (from, to) = if forward { (std::mem::take(&mut s.at), s.end) } else { (s.end, 0.0) };
                s.forward = forward;
                let share = ((to - from) / s.end).abs().min(1.0);
                let dur = (s.cycle * 0.64 * share).max(600.0);
                s.glide = Some(Glide { from, to, start: now, dur, ease: Ease::EaseInOut });
                self.layer_dirty = true;
                self.timer(Timer::Scroll(k, Phase::Glided), dur as f64);
            }
            Phase::Glided => {
                let hover = self.hover;
                let s = &mut self.scrollers[k];
                if s.returning {
                    *s = Scroller::default(); // back at rest; a return never continues
                    self.layer_dirty = true;
                    return;
                }
                let hold = s.cycle as f64 * 0.36;
                if s.forward {
                    self.timer(Timer::Scroll(k, Phase::Back), hold);
                } else {
                    s.passes += 1;
                    // Closed, the marquee rests at its start after SCROLL_PASSES round trips; open, it keeps going.
                    if s.passes >= SCROLL_PASSES && !hover {
                        *s = Scroller::default();
                        self.layer_dirty = true;
                        return;
                    }
                    self.timer(Timer::Scroll(k, Phase::Forward), hold);
                }
            }
        }
    }
    // ------------------------------------------------------------ frames

    /// True while anything changes every display frame (transitions, marquee glides, the arc).
    pub fn animating(&self, now: f64) -> bool {
        let props = [
            &self.isl_w, &self.isl_h, &self.isl_top, &self.tint, &self.top_y, &self.clock_inset, &self.weather_left, &self.weather_op, &self.weather_scale,
            &self.wave_op, &self.wave_left, &self.wave_top, &self.wave_w,
            &self.wave_h, &self.wave_gap, &self.wave_scale, &self.bar_w, &self.track_op, &self.track_left, &self.track_top, &self.track_w,
            &self.title_reveal, &self.track_h, &self.title_scale, &self.title_gray, &self.title_ty, &self.title_s2, &self.title_hover, &self.title_press,
            &self.gone_op, &self.fit,
        ];
        props.iter().any(|p| p.moving(now))
            || self.clip.iter().any(|p| p.moving(now))
            || self.accent.iter().any(|p| p.moving(now))
            || self.arc.is_some_and(|(start, dur, _)| now < start + dur)
            || self.wave_arc.is_some_and(|(start, dur, _)| now < start + dur)
            || self.card.animating(now)
            || self.performance.animating(now)
            || self.lyrics.animating(now)
            || self.panel.animating(now)
            || self.find.animating(now)
            || self.calc.animating(now)
            || self.countdown_panel.animating(now)
            || self.tile.moving(now)
            || self.clip_tile.moving(now)
            || self.left_op.moving(now)
            || self.isl_op.moving(now)
            || self.away_k.moving(now)
            || self.lens_op.moving(now)
            || self.lens_ty.moving(now)
            || self.lens_s.moving(now)
            || self.clock_op.moving(now)
            || self.band.moving(now)
            || self.zoom.moving(now)
            || self.row_op.moving(now)
    }

    /// These motions only need a repaint of their own geometry.
    pub fn partial_motion(&self, now: f64) -> Option<Rect> {
        let mut dirty = Rect::default();
        if self.pin_fill.moving(now) {
            dirty = dirty.union(self.pin_line_rect(self.island_rect(now), 1.0).inflate(2.0));
        }
        if self.artwork_op.moving(now) || self.artwork_slide.is_some() {
            dirty = dirty.union(self.to_window(Self::artwork_rect(self.content_rect(now)), now).inflate(16.0));
        }
        let r = self.card.local_motion(now);
        if r.w > 0.0 {
            let c = self.content_rect(now);
            dirty = dirty.union(self.to_window(Rect::new(c.x + r.x, c.y + r.y, r.w, r.h), now).inflate(16.0 * self.zoom.get(now)));
        }
        (dirty.w > 0.0 && dirty.h > 0.0).then_some(dirty)
    }

    fn artwork_rect(content: Rect) -> Rect {
        let tile = Card::cover_box();
        Rect::new(content.x + tile.x, content.y + tile.y, tile.w, tile.h)
    }

    /// A marquee moves (a glide, a return glide or a dip). Only the title layers move, so the app paces these frames
    /// (~60 fps) instead of a DComp animation, which makes DWM recompose at the full refresh rate.
    pub fn scrolling(&self, now: f64) -> bool {
        self.scrollers.iter().any(|s| s.dip.is_some_and(|(_, start)| now < start + DIP_MS) || s.glide.is_some_and(|g| !g.done(now)))
    }

    pub(super) fn island_rect(&self, now: f64) -> Rect {
        let w = self.isl_w.get(now);
        Rect::new(self.win.0 / 2.0 - w / 2.0, self.isl_top.get(now), w, self.isl_h.get(now))
    }

    /// Where the island's content sits: the island itself, except while the image-search card shrinks away. Then it is
    /// the size being shrunk to, so content fades in where it ends up instead of riding the far edge in.
    pub(super) fn content_rect(&self, now: f64) -> Rect {
        let mut i = self.island_rect(now);
        let band = self.band.get(now);
        i.y += band;
        i.h -= 2.0 * band;
        let to = self.isl_w.target();
        if self.shrinking && i.w > to {
            i.x += (i.w - to) / 2.0;
            i.w = to;
        }
        // Layout units: the content is drawn `zoom` times larger about its top-left.
        let z = self.zoom.get(now);
        i.w /= z;
        i.h /= z;
        i
    }

    pub fn zoom_now(&self, now: f64) -> f32 {
        self.zoom.get(now)
    }

    /// Content layout -> window: scale by `zoom` about the content's top-left.
    fn zoom_m(&self, now: f64) -> Matrix3x2 {
        let (c, z) = (self.content_rect(now), self.zoom.get(now));
        scale_at(z, z, c.x, c.y)
    }

    /// A window point in content layout units.
    fn to_content(&self, x: f32, y: f32, now: f64) -> (f32, f32) {
        let (c, z) = (self.content_rect(now), self.zoom.get(now));
        (c.x + (x - c.x) / z, c.y + (y - c.y) / z)
    }

    /// A window point relative to the content's top-left, in layout units, and the content's size.
    fn in_content(&self, x: f32, y: f32, now: f64) -> (f32, f32, (f32, f32)) {
        let i = self.content_rect(now);
        let (x, y) = self.to_content(x, y, now);
        (x - i.x, y - i.y, (i.w, i.h))
    }

    /// A content-layout rect in window coordinates (for repaint areas).
    fn to_window(&self, r: Rect, now: f64) -> Rect {
        let (c, z) = (self.content_rect(now), self.zoom.get(now));
        Rect::new(c.x + (r.x - c.x) * z, c.y + (r.y - c.y) * z, r.w * z, r.h * z)
    }

    fn wave_bounds(&self, now: f64) -> Rect {
        let i = self.content_rect(now);
        let (x, y, w, h) = (i.x + self.wave_x(now), i.y + self.wave_top.get(now), self.wave_w.get(now), self.wave_h.get(now));
        let lift = self.card.tile_matrix(Tile::Media, now).M32;
        let w = w.max(waveform_width(self.bar_w.get(now), self.wave_gap.get(now)));
        Rect::new(x, y + lift, w, h)
    }

    pub fn title_box(&self, now: f64) -> Rect {
        let i = self.content_rect(now);
        Rect::new(i.x + self.track_left.get(now) + self.arc_x(now), i.y + self.track_top.get(now), self.title_window(now), self.track_h.get(now))
    }

    fn arc_x(&self, now: f64) -> f32 {
        Self::flight_bow(self.arc, 6.0, now)
    }

    fn wave_arc_x(&self, now: f64) -> f32 {
        Self::flight_bow(self.wave_arc, -3.0, now)
    }

    fn wave_x(&self, now: f64) -> f32 {
        self.wave_left.get(now) + self.wave_arc_x(now)
    }

    fn flight_bow(arc: Option<(f64, f64, f32)>, peak: f32, now: f64) -> f32 {
        let Some((start, duration, from)) = arc else { return 0.0 };
        let p = (((now - start) / duration) as f32).clamp(0.0, 1.0);
        let k = 4.0 * p * (1.0 - p);
        let carry = (1.0 - p) * (1.0 - p) * (1.0 + 2.0 * p);
        from * carry + (peak - from * 0.5) * k * k
    }

    /// Paints the whole island. `dc` already maps window DIPs to the surface.
    pub fn paint(&self, gfx: &Gfx, dc: &ID2D1DeviceContext, dirty: Rect, now: f64) {
        let tint = if gfx.has_glass() { self.tint.get(now) } else { 1.0 };
        let _readability = gfx::Readability::new(tint, gfx.scale);
        let base = Gfx::base(dc);
        let Some(brush) = gfx.solid(dc) else { return };
        let set = |c: D2D1_COLOR_F| unsafe { brush.SetColor(&c) };
        let with = |m: Matrix3x2| unsafe { dc.SetTransform(&d2d(mul(m, base))) };
        let i = self.island_rect(now);
        let c = self.content_rect(now);
        let zoom = self.zoom.get(now);
        self.card.pixel.set(1.0 / (gfx.scale * zoom));
        // Content (card, panels, waveform) is drawn natively larger, not stretched: the device context's DPI goes up by
        // `zoom` while it draws (DirectWrite then lays out and rasterizes text at the bigger size, hinted to the pixel
        // grid), and a plain translation keeps the content's top-left where it is. The dormant row's clock and
        // temperature are drawn at the normal DPI.
        // (A 1 px rim stays one physical pixel at the higher DPI: the readability guard carries the pixel size.)
        let content_dpi = |on: bool| -> Option<gfx::Readability> {
            let d = 96.0 * gfx.scale * if on { zoom } else { 1.0 };
            unsafe { dc.SetDpi(d, d) };
            on.then(|| gfx::Readability::new(tint, gfx.scale * zoom))
        };
        let base_c = translate(c.x / zoom - c.x + base.M31 / zoom, c.y / zoom - c.y + base.M32 / zoom);
        let with_c = |m: Matrix3x2| unsafe { dc.SetTransform(&d2d(mul(m, base_c))) };
        let dirty_c = Rect::new(c.x + (dirty.x - c.x) / zoom, c.y + (dirty.y - c.y) / zoom, dirty.w / zoom, dirty.h / zoom);
        let glass_x = self.win.0 / 2.0 - PATH_CX;

        // Glass: the interpolated clip path, filled with the blurred desktop (fixed to the window) and the tint.
        if let Ok(path) = self.glass_path(gfx, now) {
            // A small repaint wholly inside the glass (waveform tick, gauge ease, caret) fills a plain rectangle instead:
            // the same interior pixels without tessellating the curved path every frame.
            let local = Rect::new(dirty.x - glass_x, dirty.y - i.y, dirty.w, dirty.h).inflate(2.0);
            let inside = dirty.w < self.win.0 && self.glass_contains(&path, local);
            let rect = D2D_RECT_F { left: local.x, top: local.y, right: local.x + local.w, bottom: local.y + local.h };
            macro_rules! fill {
                ($b:expr) => {
                    unsafe {
                        if inside {
                            dc.FillRectangle(&rect, $b);
                        } else {
                            dc.FillGeometry(&path, $b, None);
                        }
                    }
                };
            }
            with(translate(glass_x, i.y));
            set(rgb(0x040504, tint.clamp(0.0, 1.0)));
            fill!(&brush);
            if !inside {
                // The shell outline: a faint top inset highlight and a 2px rim, masked to the glass path.
                let mask: &ID2D1Geometry = &path;
                let layer = D2D1_LAYER_PARAMETERS1 {
                    contentBounds: rect,
                    geometricMask: std::mem::ManuallyDrop::new(Some(mask.clone())),
                    maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                    maskTransform: d2d(translate(0.0, 0.0)),
                    opacity: 1.0,
                    ..Default::default()
                };
                unsafe {
                    dc.PushLayer(&layer, None);
                    // Subtract the silhouette shifted down one DIP to leave the top-facing inset highlight.
                    // First, as it clears the layer.
                    set(rgb(0xffffff, 24.4 / 255.0));
                    dc.FillRectangle(&rect, &brush);
                    let blend = dc.GetPrimitiveBlend();
                    dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_COPY);
                    with(translate(glass_x, i.y + 1.0));
                    set(rgb(0, 0.0));
                    dc.FillGeometry(&path, &brush, None);
                    with(translate(glass_x, i.y));
                    dc.SetPrimitiveBlend(blend);
                    let mut rim = self.rim.borrow_mut();
                    if rim.is_none() {
                        let stop = |position: f32, a: f32| D2D1_GRADIENT_STOP { position, color: rgb(0xffffff, a) };
                        // Fixed in DIPs (over the pill's height), not stretched with the shell: a growing card would sweep the
                        // bright band down its sides.
                        *rim = linear_brush(dc, &[stop(0.0, 0.14), stop(0.35, 0.095), stop(1.0, 0.085)]).ok();
                        if let Some(rim) = &*rim {
                            rim.SetEndPoint(d2d(gfx::Pt { x: 0.0, y: PILL.1 }));
                        }
                    }
                    if let Some(rim) = &*rim {
                        dc.DrawGeometry(&path, rim, 2.0, None);
                    }
                    dc.PopLayer();
                }
                drop(std::mem::ManuallyDrop::into_inner(layer.geometricMask));
            }
        }


        // Clock (z-index 1), anchored to the right edge. Like the note and temperature, skipped when the repaint is
        // elsewhere (the clip would discard it anyway).
        // Anchored to the shell itself (not the shrink target), so it rides the edge while the image-search card shrinks.
        // Anchored to the shell's edge: closing, they glide in with it (at their dormant height) as they fade in.
        let clock_x = i.x + i.w - self.clock_inset.get(now) - self.clock_text.width;
        with(translate(0.0, 0.0));
        let op = self.clock_op.get(now) * self.row_op.get(now);
        let clock_y = i.y + self.top_y.get(now);
        if op > 0.0 && dirty.intersects(Rect::new(clock_x, clock_y, self.clock_text.width, 18.0).inflate(4.0)) {
            set(rgb(super::gfx::T1, op));
            self.clock_text.draw(dc, &brush, clock_x, clock_y);
        }

        let accent = self.accent.each_ref().map(|p| p.get(now));
        // The countdown's time left, in the accent (fainter while paused).
        let op = self.left_op.get(now);
        if op > 0.0
            && let Some(text) = &self.left_text
        {
            let r = self.left_rect(now);
            // With the divider beside it.
            if dirty.intersects(Rect::new(r.x, i.y, r.w + LEFT_GAP, PILL.1).inflate(4.0)) {
                let dim = if matches!(self.countdown, State::Paused(_)) { 0.5 } else { 1.0 };
                set(gfx::color(accent[0], accent[1], accent[2], op * dim));
                text.draw(dc, &brush, r.x, r.y);
            }
            self.paint_divider(dc, base, op, (r.x + r.w + clock_x) / 2.0, i, now);
        }

        // Open card (z-index 1-2), under the flying title/note/waveform (z-index 3).
        let content = content_dpi(true);
        let gone = self.gone.filter(|_| self.gone_op.get(now) > 0.0).map(|(at, w, h)| {
            let k = (c.w / w).min(c.h / h).min(1.0);
            (at, Rect::new(c.x + (c.w - w) / 2.0, c.y, w, h), mul(scale_at(k, k, c.x + c.w / 2.0, c.y), base_c))
        });
        // Closing, only the shrinking picture of the panel shows; reopened meanwhile, it fades over the live island.
        let live = self.hover || gone.is_none();
        if live {
            self.lyrics.paint_backdrop(dc, &brush, base_c, c, &gfx.round, now);
        }
        // The home card, laid out from the content's top-left, scaled to fit the closing glass and centred in it.
        let fit = self.fit.get(now);
        let k = 1.0 - fit * (1.0 - (c.w / super::card::HOME_W).min(c.h / EXP_H).min(1.0));
        let base_h = mul(mul(scale_at(k, k, c.x, c.y), translate(fit * (c.w - k * super::card::HOME_W) / 2.0, 0.0)), base_c);
        self.card.paint(dc, &brush, &gfx.round, base_h, c, self.hover, dirty_c, accent, now, |tile, op, bottom| {
            let room = ((c.y + c.h + CHROME_BAND / zoom - bottom - 4.0) / 20.0).clamp(0.0, 1.0);
            // Let the tile drive the fade. Shell clearance and a late cover only cap its opacity.
            let opacity = op.min(Ease::EaseInOut.apply(room)).min(self.artwork_op.get(now));
            self.paint_artwork(dc, tile, opacity, now);
        });
        // The Timer tile and the Clipboard square: the card's transform is in card coordinates.
        let place = |b: Rect, tm: Matrix3x2, op: f32| {
            (op > 0.0 && dirty_c.intersects(Rect::new(c.x + b.x, c.y + b.y, b.w, b.h).inflate(16.0))).then(|| {
                let p = Painter { dc, brush: &brush, round: &gfx.round, origin: translate(c.x + b.x, c.y + b.y), base: base_h, accent: None };
                (p, mul(mul(translate(b.x, b.y), tm), translate(-b.x, -b.y)))
            })
        };
        let (tm, top) = self.card.timer_transform(now);
        if let Some((p, m)) = place(Card::timer_box(), tm, top) {
            self.tile.paint(&p, m, top, accent, now);
        }
        let (cm, cop) = self.card.clip_transform(now);
        if let Some((p, m)) = place(Card::clip_square(), cm, cop) {
            self.clip_tile.paint(&p, m, cop, accent, now);
        }

        let media_hover = self.card.tile_matrix(Tile::Media, now);
        let underline_op = self.title_hover.get(now).clamp(0.0, 1.0) * self.track_op.get(now);
        if underline_op > 0.0 {
            let line = self.title_underline_rect(gfx, now);
            if line.w > 0.0 && dirty_c.intersects(line.inflate(1.0)) {
                with_c(self.title_press_matrix(now));
                super::panel::link_underline(dc, &self.title_underline, line.x, line.y, line.w, line.h, underline_op);
            }
        }
        drop(content);
        content_dpi(false);
        // Temperature: visible whenever the clock is.
        let op = self.weather_op.get(now) * self.clock_op.get(now) * self.row_op.get(now);
        let (x, y) = (i.x + self.weather_left.get(now), i.y + self.top_y.get(now));
        let s = self.weather_scale.get(now);
        if op > 0.0 && dirty.intersects(Rect::new(x, y, self.weather_text.width * s.max(1.0), 18.0 * s.max(1.0)).inflate(6.0)) {
            with(scale_at(s, s, x, y + 9.0 * IDLE_ZOOM));
            set(rgb(super::gfx::T1, op));
            self.weather_text.draw(dc, &brush, x, y);
        }

        // Waveform.
        let op = self.wave_op.get(now);
        if op > 0.0 {
            let content = content_dpi(true);
            let (x, y, h) = (c.x + self.wave_x(now), c.y + self.wave_top.get(now), self.wave_h.get(now));
            let (bw, gap, s) = (self.bar_w.get(now), self.wave_gap.get(now), self.wave_scale.get(now));
            with_c(mul(scale_at(s, s, x, y + h / 2.0), media_hover));
            set(gfx::color(accent[0], accent[1], accent[2], op));
            let r = bw.min(h) / 2.0;
            gfx::foreground(dc, &brush, || {
                for (n, &sy) in self.bars.iter().enumerate() {
                    let bx = x + n as f32 * (bw + gap);
                    let bh = h * sy;
                    unsafe { dc.FillRoundedRectangle(&gfx::rounded(bx, y + (h - bh) / 2.0, bw, bh, r, r * sy), &brush) };
                }
            });
            drop(content);
            content_dpi(false);
        }

        // Lens results: "Searching…" or the error, centred in the card under the helper's web view.
        let op = self.lens_op.get(now);
        if op > 0.0 {
            let (w, s) = (self.lens_text.width, self.lens_s.get(now));
            // Fading out over a closing card, the label stays where it was.
            let card_h = self.lens_card.filter(|_| self.shrinking).map_or(i.h, |card| card.1);
            let (x, y) = (i.x + (i.w - w) / 2.0, i.y + card_h / 2.0 - 9.0 + self.lens_ty.get(now));
            if dirty.intersects(Rect::new(x, y, w, 18.0).inflate(12.0)) {
                with(scale_at(s, s, x + w / 2.0, y + 9.0));
                set(rgb(if self.lens_failed { 0xf3f3f3 } else { 0xb8b8b8 }, op));
                self.lens_text.draw(dc, &brush, x, y);
            }
        }

        // Clipboard panel (z-index 4).
        let content = content_dpi(true);
        let panels = |base_c: Matrix3x2, c: Rect, now: f64| {
            self.panel.paint(dc, &brush, base_c, c, accent, &gfx.round, now, caret_blink());
            self.find.paint(dc, &brush, base_c, c, accent, &gfx.round, now, caret_blink());
            self.calc.paint(dc, &brush, base_c, c, accent, &gfx.round, now);
            self.countdown_panel.paint(dc, &brush, base_c, c, accent, &gfx.round, now);
            self.performance.paint(dc, &brush, base_c, c, accent, &gfx.round, now);
            self.lyrics.paint(dc, &brush, base_c, c, &gfx.round, self.lyrics.visible(now).then(|| self.album_brush(dc)).flatten(), now);
        };
        if live {
            panels(base_c, c, now);
        }
        if let Some((at, g, m)) = gone {
            let all = D2D_RECT_F { left: -f32::MAX, top: -f32::MAX, right: f32::MAX, bottom: f32::MAX };
            let layer = D2D1_LAYER_PARAMETERS1 { contentBounds: all, opacity: self.gone_op.get(now), ..Default::default() };
            unsafe { dc.PushLayer(&layer, None) };
            self.lyrics.paint_backdrop(dc, &brush, m, g, &gfx.round, at);
            panels(m, g, at);
            unsafe { dc.PopLayer() };
        }
        drop(content);
        content_dpi(false);

        // Pinned: the line fades in where the shell is open (the dormant row hides it).
        let op = self.pin_fill.get(now) * (1.0 - self.row_op.get(now));
        let line = self.pin_line_rect(i, 0.75 / gfx.scale);
        if op > 0.0 && dirty.intersects(line.inflate(1.0)) {
            with(translate(0.0, 0.0));
            super::panel::link_underline(dc, &self.pin_brush, line.x, line.y, line.w, line.h, op);
        }

        with(translate(0.0, 0.0));
    }

    fn dirty_artwork(&mut self, now: f64) {
        self.dirty = self.dirty.union(self.to_window(Self::artwork_rect(self.content_rect(now)), now).inflate(16.0));
    }

    fn update_artwork(&mut self, latest: &Option<std::sync::Arc<[u8]>>, now: f64) {
        let visible = !self.hidden && self.card.media_opacity(now) > 0.0;
        if self.artwork_slide.is_some() {
            // MediaState keeps only the newest pending cover while the two current covers finish their motion.
            if visible {
                return;
            }
            self.artwork_slide = None;
            self.clear_timer(Timer::ArtworkSlide);
        }
        if &self.artwork == latest {
            return;
        }
        let old = self.artwork_brush.get_mut().take();
        self.artwork = latest.clone();
        if self.view_lyrics {
            self.lyrics.set_cover(latest.clone(), true, now);
        }
        if visible && self.hover && !self.view() && latest.is_some()
            && let Some(old) = old
        {
            self.artwork_slide = Some((now, old));
            self.timer(Timer::ArtworkSlide, ARTWORK_SLIDE_MS);
        } else {
            self.artwork_op = Prop::new(0.0);
            if self.hover && latest.is_some() {
                if visible {
                    self.artwork_op.set(1.0, t(260.0, Ease::EaseInOut), now);
                } else {
                    self.artwork_op.snap(1.0);
                }
            }
        }
        self.dirty_artwork(now);
    }

    /// The media square's cover thumbnail (`tile`: its box), a new one fading in over the old.
    fn paint_artwork(&self, dc: &ID2D1DeviceContext, tile: Rect, op: f32, now: f64) {
        if op <= 0.0 {
            return;
        }
        let radius = TILE_RADIUS - super::card::COVER_INSET;
        let fill = |brush: &ID2D1BitmapBrush1, opacity: f32| unsafe {
            let s = tile.h / crate::media::ARTWORK_PX as f32;
            brush.SetOpacity(opacity);
            brush.SetTransform(&d2d(mul(scale_at(s, s, 0.0, 0.0), translate(tile.x + (tile.w - tile.h) / 2.0, tile.y))));
            gfx::fill_smooth(dc, tile.x, tile.y, tile.w, tile.h, radius, brush);
        };
        let art = self.album_brush(dc);
        if let Some((start, old)) = &self.artwork_slide {
            let p = Ease::EaseInOut.apply(((now - start) / ARTWORK_SLIDE_MS).clamp(0.0, 1.0) as f32);
            fill(old, op);
            if let Some(art) = &art { fill(art, op * p); }
        } else if let Some(art) = &art {
            fill(art, op);
        }
    }

    /// The cover, made once per cover (the media square and the lyrics panel share it).
    fn album_brush(&self, dc: &ID2D1DeviceContext) -> Option<ID2D1BitmapBrush1> {
        let mut slot = self.artwork_brush.borrow_mut();
        if slot.is_none() {
            *slot = bitmap_brush(dc, self.artwork.as_ref()?);
        }
        slot.clone()
    }

    fn glass_scene(&self, scale: f32, now: f64) -> super::glass::Scene {
        let i = self.island_rect(now); let (op, root) = self.root_transform(now);
        super::glass::Scene {
            outline: self.clip.each_ref().map(|p| p.get(now)), origin: (self.win.0 / 2.0 - PATH_CX, i.y), size: self.win,
            root, opacity: if self.hidden { 0.0 } else { op }, scale, glass: frost_opacity(self.tint.get(now)),
            popup: (Rect::default(), translate(0.0, 0.0), 0.0),
        }
    }

    pub fn sync_region(&self, gfx: &Gfx, hwnd: windows::Win32::Foundation::HWND, pinned: bool, now: f64) -> windows::core::Result<()> {
        if !pinned { return gfx.region.borrow_mut().clear(hwnd); }
        let scene = self.glass_scene(gfx.scale, now);
        gfx.region.borrow_mut().update(hwnd, scene, [
            (self.track_op.get(now) > 0.01).then(|| self.to_window(self.title_box(now), now)),
            (self.wave_op.get(now) > 0.01).then(|| self.to_window(self.wave_bounds(now), now)),
        ])
    }

    /// Places the title and artist layers for this frame (re-rasterizing them when their text or color changed).
    pub fn sync_layers(&mut self, gfx: &Gfx, now: f64) -> windows::core::Result<()> {
        self.layer_dirty = false;
        self.panel.reap(now);
        let (op, m) = self.root_transform(now);
        gfx.set_root(op, m)?;
        if let Some(glass) = gfx.glass.borrow_mut().as_mut() {
            let g = self.glass_path(gfx, now)?;
            glass.sync(&gfx.factory, &g.cast()?, self.glass_scene(gfx.scale, now))?;
        }
        let id = translate(0.0, 0.0);
        let raster = self.zoom.target();
        self.card.pixel.set(1.0 / (gfx.scale * self.zoom.get(now)));
        self.layers[0].draw_text(gfx, &self.title, self.title_gray.get(now).round(), raster)?;
        let b = self.title_box(now);
        let (ox, oy, s2, ty) = self.title_pose(now);
        let s = self.title_scale.get(now);
        let opacity = if self.title_text.is_empty() { 0.0 } else { self.track_op.get(now) * self.scroll_opacity(0, now) };
        let offset_x = self.scroll_value(0, now);
        let inner = mul(translate(0.0, -9.0), scale_at(s2, s2, 0.0, 0.0));
        let i = self.content_rect(now);
        let shadow = if gfx.has_glass() { gfx::readability_strength(self.tint.get(now)) } else { 0.0 };
        let zm = self.zoom_m(now);
        self.layers[0].place(gfx, b, opacity, shadow, mul(self.title_hover_matrix(gfx, now), zm), mul(scale_at(s, s, 0.0, 0.0), translate(ox, oy)), inner, offset_x, ty)?;

        // Artist: inside the media square (its entrance transform), clipped to `.player-artist`.
        self.layers[1].draw_text(gfx, self.card.artist(), self.card.artist_gray(), raster)?;
        let (m, op) = self.card.media_transform(now);
        let a = Card::artist_box();
        let visible = self.card.artist_visible && op > 0.0;
        let opacity = if visible { op * self.scroll_opacity(1, now) } else { 0.0 };
        let offset_x = self.scroll_value(1, now);
        self.layers[1].place(gfx, a, opacity, shadow, mul(mul(m, translate(i.x, i.y)), zm), translate(a.x, a.y), id, offset_x, 0.0)
    }

    /// Hovered, the title rises a pixel (with the media square's own hover); pressed, it shrinks about its middle.
    fn title_hover_matrix(&self, gfx: &Gfx, now: f64) -> Matrix3x2 {
        mul(self.title_press_matrix(now), self.title_lift(gfx, now))
    }

    fn title_lift(&self, gfx: &Gfx, now: f64) -> Matrix3x2 {
        mul(self.card.tile_matrix(Tile::Media, now), translate(0.0, -self.title_hover.get(now).round() / gfx.scale))
    }

    fn title_press_matrix(&self, now: f64) -> Matrix3x2 {
        let k = self.title_press.get(now);
        let b = self.title_box(now);
        let w = b.w.min(self.title.width * self.title_scale.get(now));
        scale_at(k, k, b.x + w / 2.0, b.y + b.h / 2.0)
    }

    fn title_underline_rect(&self, gfx: &Gfx, now: f64) -> Rect {
        let title = self.title_box(now);
        let width = title.w.min(self.title.width * self.title_scale.get(now));
        let y = title.y + title.h + self.title_lift(gfx, now).M32;
        Rect::new(title.x, y, width, 0.75 / gfx.scale)
    }

    /// The title's origin (left centre) and its own scale and rise: none while a marquee owns it.
    fn title_pose(&self, now: f64) -> (f32, f32, f32, f32) {
        let b = self.title_box(now);
        let owned = self.scrollers[0].dip.is_some() || self.scrollers[0].glide.is_some();
        let (s2, ty) = if owned { (1.0, 0.0) } else { (self.title_s2.get(now), self.title_ty.get(now)) };
        (b.x, b.y + (b.h - 18.0) / 2.0 + 9.0, s2, ty)
    }

    /// Title text coordinates -> window: CSS order T(origin) . scale . transform . T(-origin), origin = left center.
    fn title_matrix(&self, now: f64) -> Matrix3x2 {
        let (ox, oy, s2, ty) = self.title_pose(now);
        let scroll = self.scroll_value(0, now);
        let s = self.title_scale.get(now);
        // text origin (0,0) is the title box's top-left
        let m = translate(0.0, -9.0);
        let m = mul(m, scale_at(s2, s2, 0.0, 0.0));
        let m = mul(m, translate(scroll, ty));
        let m = mul(m, scale_at(s, s, 0.0, 0.0));
        mul(mul(m, translate(ox, oy)), self.card.tile_matrix(Tile::Media, now))
    }

    /// Whether `r` (glass path coordinates) lies inside the glass: points every <= 4 DIPs along its edges are inside (the
    /// path's corners are far rounder than that). Remembered per rect until the path changes.
    fn glass_contains(&self, path: &ID2D1PathGeometry1, r: Rect) -> bool {
        let (mut known, next) = self.glass_inner.get();
        if let Some((_, inside)) = known.iter().flatten().find(|(key, _)| *key == r) {
            return *inside;
        }
        let (nx, ny) = ((r.w / 4.0).ceil().max(1.0) as usize, (r.h / 4.0).ceil().max(1.0) as usize);
        let at = |x: f32, y: f32| unsafe { path.FillContainsPoint(d2d(gfx::Pt { x, y }), None, 0.25) }.is_ok_and(|b| b.as_bool());
        let inside = (0..=nx).all(|k| {
            let x = r.x + r.w * k as f32 / nx as f32;
            at(x, r.y) && at(x, r.y + r.h)
        }) && (0..=ny).all(|k| {
            let y = r.y + r.h * k as f32 / ny as f32;
            at(r.x, y) && at(r.x + r.w, y)
        });
        known[next] = Some((r, inside));
        self.glass_inner.set((known, (next + 1) % known.len()));
        inside
    }

    fn glass_path(&self, gfx: &Gfx, now: f64) -> windows::core::Result<ID2D1PathGeometry1> {
        let mut v = [0.0f32; 34];
        for (x, p) in v.iter_mut().zip(&self.clip) {
            *x = p.get(now);
        }
        if let Some((key, g)) = &*self.glass_cache.borrow()
            && *key == v
        {
            return Ok(g.clone());
        }
        let pt =|k: usize| d2d::<gfx::Pt, _>(gfx::Pt { x: v[k], y: v[k + 1] });
        unsafe {
            let geometry = gfx.factory.CreatePathGeometry()?;
            let sink = geometry.Open()?;
            sink.BeginFigure(pt(0), D2D1_FIGURE_BEGIN_FILLED);
            let mut k = 2;
            for c in 0..8 {
                if c % 2 == 0 {
                    sink.AddLine(pt(k));
                    k += 2;
                } else {
                    sink.AddBezier(&D2D1_BEZIER_SEGMENT { point1: pt(k), point2: pt(k + 2), point3: pt(k + 4) });
                    k += 6;
                }
            }
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            sink.Close()?;
            *self.glass_cache.borrow_mut() = Some((v, geometry.clone()));
            self.glass_inner.set(([None; 8], 0));
            Ok(geometry)
        }
    }

    /// One recording frame: rects `[x, y, w, h, opacity]` of the elements.
    pub fn record(&self, now: f64) -> String {
        let i = self.island_rect(now);
        let c = self.content_rect(now);
        let r = |x: f32, y: f32, w: f32, h: f32, o: f32| format!("[{:.2},{:.2},{:.2},{:.2},{:.3}]", x, y, w, h, o);
        let ws = self.weather_scale.get(now);
        let row = i;
        let weather = r(row.x + self.weather_left.get(now), row.y + self.top_y.get(now) + 9.0 * (1.0 - ws), self.weather_text.width * ws, 18.0 * ws, self.weather_op.get(now) * self.clock_op.get(now) * self.row_op.get(now));
        let (wx, wy, wh) = (c.x + self.wave_x(now), c.y + self.wave_top.get(now), self.wave_h.get(now));
        let wsc = self.wave_scale.get(now);
        let wave = r(wx, wy + wh / 2.0 * (1.0 - wsc), self.wave_w.get(now) * wsc, wh * wsc, self.wave_op.get(now));
        let b = self.title_box(now);
        let track = r(b.x, b.y, b.w, b.h, self.track_op.get(now));
        let m = self.title_matrix(now);
        let tw = self.title.width;
        let (x0, y0) = (m.M31, m.M32);
        let title = r(x0, y0, tw * m.M11, 18.0 * m.M22, self.track_op.get(now) * self.scroll_opacity(0, now));
        // `data-away` (root visual): like the probe, rects include the transform and opacities the root opacity.
        let (rop, rm) = self.root_transform(now);
        let rooted = |x: f32, y: f32, w: f32, h: f32, o: f32| {
            let (x0, y0) = (x * rm.M11 + y * rm.M21 + rm.M31, x * rm.M12 + y * rm.M22 + rm.M32);
            r(x0, y0, w * rm.M11, h * rm.M22, o)
        };
        let clock = rooted(row.x + row.w - self.clock_inset.get(now) - self.clock_text.width, row.y + self.top_y.get(now), self.clock_text.width, 18.0, rop * self.clock_op.get(now) * self.row_op.get(now));
        let clip: Vec<String> = self.clip.iter().map(|p| format!("{:.2}", p.get(now))).collect();
        format!(
            "{{\"t\":{:.1},\"w\":{:.0},\"win\":[{:.0},{:.0}],\"s\":\"hover={},playing={},session={},wide={},snap={},closing={}\",\"clip\":[{}],\"text\":{:?},\"island\":{},\"weather\":{},\"wave\":{},\"track\":{},\"title\":{},\"clock\":{},{}}}",
            now,
            now_wall_ms(),
            self.win.0,
            self.win.1,
            self.hover,
            self.playing,
            self.session,
            self.wide,
            self.snap,
            self.closing,
            clip.join(","),
            self.title_text,
            rooted(i.x, i.y, i.w, i.h, 1.0),
            weather,
            wave,
            track,
            title,
            clock,
            self.card.record(c, now) + "," + &self.panel.record(c, now) + "," + &self.find.record(c, now) + "," + &self.calc.record(c, now)
        )
    }
}

/// Hover timing sweep (needs a GPU and a window, so it is run by hand).
#[cfg(test)]
#[path = "island_sweep.rs"]
mod sweep;

/// Per-frame CPU cost of the animations (by hand).
#[cfg(test)]
#[path = "bench_sweep.rs"]
mod bench;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_click_holds_against_old_reports_until_the_player_agrees() {
        let report = |title: &str, status: &str, at: f64| MediaState { has_session: true, title: Some(title.into()), playback_status: Some(status.into()), position_secs: Some(at), ..Default::default() };
        // Paused by a click at 60 s.
        let shown = report("A", "Paused", 60.0);
        for mut old in [report("A", "Playing", 60.5), report("A", "Paused", 12.0)] {
            assert!(!hold(&mut old, &shown, 60.0));
            assert_eq!((old.playback_status.as_deref(), old.position_secs), (Some("Paused"), Some(60.0)));
        }
        let mut done = report("A", "Paused", 60.8);
        assert!(hold(&mut done, &shown, 60.0));
        assert_eq!(done.position_secs, Some(60.8));
        let mut next = report("B", "Playing", 0.0);
        assert!(hold(&mut next, &shown, 60.0));
        assert_eq!(next, report("B", "Playing", 0.0));
    }

    #[test]
    fn the_progress_bar_maps_the_pointer_onto_the_track() {
        let bar = PLAYER_LEFT + 9.0;
        assert_eq!([bar - 20.0, bar, bar + 17.0, bar + 68.0, bar + 90.0].map(Card::seek_at), [0.0, 0.0, 0.25, 1.0, 1.0]);
    }

    #[test]
    fn waveform_bars_move_independently() {
        // In range, and neighbours don't move in lockstep.
        let mut together = 0;
        for step in 0..2000 {
            let ms = step as f64 * 41.7;
            let h: Vec<f32> = (0..6).map(|i| wave_shape(i, ms)).collect();
            assert!(h.iter().all(|v| (0.0..=1.0).contains(v)), "{h:?}");
            if (h[0] - h[1]).abs() < 0.02 { together += 1; }
        }
        assert!(together < 200, "{together}");
    }

    #[test]
    fn open_path_draws_the_stylesheet_card() {
        // The open card at 520 x 232, centred on PATH_CX: rounded corners of OPEN_RADIUS.
        let (l, r, h) = (14.0, 534.0, 232.0);
        let (c, k) = gfx::smooth_corner(OPEN_RADIUS, 520.0, 232.0);
        let pill: Path = [l + c, 0., r - c, 0., r - k, 0., r, k, r, c, r, h - c, r, h - k, r - k, h, r - c, h, l + c, h, l + k, h, l, h - k, l, h - c, l, c, l, k, l + k, 0., l + c, 0.];
        let made = open_path(520.0, 232.0, OPEN_RADIUS);
        assert!(made.iter().zip(&pill).all(|(a, b)| (a - b).abs() < 0.001), "{made:?}");
    }

    #[test]
    fn lens_card_fits_the_work_area_with_room_for_the_overshoot() {
        // (work area in DIPs, expected card): 2560x1440 and 1920x1080 @100 %, 1920x1080 @150 % (48 DIP taskbar).
        for (work, expected) in [((2560.0, 1392.0), (LENS_W, LENS_H)), ((1920.0, 1032.0), (LENS_W, LENS_H)), ((1280.0, 672.0), (LENS_W, 650.0))] {
            for top in [0.0, 8.0] {
                let card = lens_card(work, top);
                assert!(card.0 == expected.0 && (card.1 - expected.1).abs() <= 8.0, "{work:?} top {top}: {card:?}");
                assert!(card.0 + 2.0 * LENS_MARGIN <= work.0 && top + card.1 + LENS_MARGIN <= work.1);
                // At the peak of the bounce from the idle island.
                let (w, h) = (card.0 + OVERSHOOT * (card.0 - PILL.0), card.1 + OVERSHOOT * (card.1 - PILL.1));
                assert!(w + 28.0 <= work.0 + 0.5 && top + h <= work.1 + 0.5);
                let win = lens_window(card, top);
                assert!(win.0 >= w + 28.0 && win.1 >= top + h);
            }
        }
        // A work area too small for anything keeps the normal card.
        assert_eq!(lens_card((300.0, 200.0), 8.0), LENS_MIN);
    }
}

//! The countdown timer: its state (times in ms of a clock that counts through sleep), the tile on the open card and
//! the full panel, a view inside the open island. Mouse only: it never takes focus.
//!
//! Tile: the time over three small round controls (like the media square's above it), and empty space that opens the panel (like the Clipboard square).
//! Setting up: minus, Start, plus, in steps of a minute, or of 15 s after a click on the seconds. Running: Pause /
//! Resume and Cancel.
//!
//! Panel: setting up, presets beside Back and hours, minutes and seconds between plus and minus (the seconds by 15);
//! running, the time with +15s / +1m / +5m, Pause / Resume, Restart and Cancel; at the end, Repeat or Dismiss.

use super::anim::{Ease, Prop, t};
use super::gfx::{self, Font, Gfx, Matrix3x2, Rect, Text, rgb, translate};
use super::card::{ICON_PAUSE, ICON_PLAY};
use super::panel::{self, HEAD_Y, HeadButton, Painter, Part, blend, mix, white};
use windows::Win32::Graphics::{Direct2D::*, DirectWrite::*};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum State {
    #[default]
    Idle,
    /// Ends at this time.
    Running(f64),
    /// This much is left.
    Paused(f64),
    /// Rang, and not yet dismissed.
    Done,
}

impl State {
    /// Counting or held: the time left is worth showing.
    pub fn active(self) -> bool {
        matches!(self, State::Running(_) | State::Paused(_))
    }
    pub fn left(self, now: f64) -> f64 {
        match self {
            State::Running(end) => (end - now).max(0.0),
            State::Paused(left) => left,
            _ => 0.0,
        }
    }
}

/// "4:59", "1:00:00": whole seconds, rounded up (it reads 0:00 only when over).
pub fn label(ms: f64) -> String {
    let s = (ms / 1000.0).ceil() as u64;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

/// Until `label` next reads differently.
pub fn next_second(left: f64) -> f64 {
    left - ((left / 1000.0).ceil() - 1.0) * 1000.0
}

/// The shortest and longest time that can be set (seconds): 15 s to 599 min.
pub const SHORTEST: u32 = 15;
pub const LONGEST: u32 = 599 * 60;
const PRESETS: [u32; 6] = [1, 5, 10, 15, 25, 60];
/// What the plus and minus of the panel's hours, minutes and seconds change.
const COLUMNS: [i32; 3] = [3600, 60, 15];
/// What can be added to a countdown under way.
const ADDS: [u32; 3] = [15, 60, 300];

const ICON_LESS: &str = "M6 12h12";
const ICON_MORE: &str = "M12 6v12M6 12h12";
const ICON_STOP: &str = "M7 7l10 10M17 7L7 17";

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    /// Back.
    Close,
    /// The tile's empty space: open the panel.
    Expand,
    /// Change the time being set up by this many seconds.
    Adjust(i32),
    /// Set it to this many.
    Set(u32),
    Start,
    Pause,
    Resume,
    /// More seconds for the countdown under way.
    Add(u32),
    /// From the full time again (also after the end).
    Restart,
    Cancel,
    Dismiss,
}

// ---------------------------------------------------------------- the card's tile

/// The tile's controls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Spot {
    Expand,
    /// The two parts of the time being set up: a click picks what minus and plus change.
    Minutes,
    Seconds,
    Less,
    More,
    /// Start, Pause or Resume.
    Main,
    /// Cancel, or Dismiss at the end.
    Stop,
}

/// The Timer tile (the card paints its background). Coordinates are the tile's own.
pub struct CountdownTile {
    state: State,
    /// The time being set up (seconds).
    setup: u32,
    /// Minus and plus change the seconds, not the minutes.
    pub fine: bool,
    /// 0 setting up, 1 under way: the two sets of controls cross-fade in place.
    going: Prop,
    /// 1 while paused: the middle control shows play, the time is dimmed.
    paused: Prop,
    keys: [HeadButton; 4],
    /// Minutes and seconds are links like the song title: hover lifts one and fades a hairline in under it, a press
    /// shrinks it.
    part_hover: [Prop; 2],
    part_press: [Prop; 2],
    underline: std::cell::RefCell<Option<ID2D1LinearGradientBrush>>,
    /// Minutes, colon, seconds while setting up; else the time left.
    parts: [Option<Text>; 3],
    left: Option<Text>,
    font: Font,
    play: ID2D1PathGeometry1,
    pause: ID2D1PathGeometry1,
    less: ID2D1PathGeometry1,
    more: ID2D1PathGeometry1,
    stop: ID2D1PathGeometry1,
    dwrite: IDWriteFactory6,
}

impl CountdownTile {
    pub fn drop_gpu(&self) {
        self.underline.take();
    }

    pub fn new(gfx: &Gfx, setup: u32) -> windows::core::Result<CountdownTile> {
        let path = |d: &str| gfx::svg_path(&gfx.factory, d);
        let mut tile = CountdownTile {
            state: State::Idle,
            setup,
            fine: false,
            going: Prop::new(0.0),
            paused: Prop::new(0.0),
            keys: std::array::from_fn(|_| HeadButton::new()),
            part_hover: [Prop::new(0.0); 2],
            part_press: [Prop::new(1.0); 2],
            underline: Default::default(),
            parts: [None, None, None],
            left: None,
            // The clock's type, as the time left on the idle row has.
            font: Font::new(&gfx.dwrite, 15.0, 600.0, 18.0, true, 0.3)?,
            play: path(ICON_PLAY)?,
            pause: path(ICON_PAUSE)?,
            less: path(ICON_LESS)?,
            more: path(ICON_MORE)?,
            stop: path(ICON_STOP)?,
            dwrite: gfx.dwrite.clone(),
        };
        tile.lay_setup();
        Ok(tile)
    }

    pub fn set_state(&mut self, state: State, left: f64, setup: u32, now: f64) {
        self.going.set(if state == State::Idle { 0.0 } else { 1.0 }, t(160.0, Ease::Ease), now);
        self.paused.set(if matches!(state, State::Paused(_)) { 1.0 } else { 0.0 }, t(160.0, Ease::Ease), now);
        self.state = state;
        if setup != self.setup {
            self.setup = setup;
            self.lay_setup();
        }
        // Setting up, the last time left stays as it was and fades out with its controls.
        if state != State::Idle {
            self.set_time(left);
        }
    }

    fn lay_setup(&mut self) {
        let texts = [(self.setup / 60).to_string(), ":".into(), format!("{:02}", self.setup % 60)];
        for (slot, text) in self.parts.iter_mut().zip(texts) {
            *slot = self.font.layout(&self.dwrite, &text).ok();
        }
    }

    /// Lays the time left out when it reads differently. True if it did.
    pub fn set_time(&mut self, left: f64) -> bool {
        let text = label(left);
        if self.left.as_ref().is_some_and(|t| t.text == text) {
            return false;
        }
        self.left = self.font.layout(&self.dwrite, &text).ok();
        true
    }

    #[cfg(test)]
    pub fn shown(&self) -> String {
        if self.state == State::Idle { self.parts.iter().flatten().map(|t| t.text.as_str()).collect() } else { self.left.as_ref().map_or_else(String::new, |t| t.text.clone()) }
    }

    /// Where the minutes, colon and seconds start, and where they end.
    fn time_x(&self) -> [f32; 4] {
        let w = self.parts.each_ref().map(|t| t.as_ref().map_or(0.0, |t| t.width));
        let x = 58.0 - (w[0] + w[1] + w[2]) / 2.0;
        [x, x + w[0], x + w[0] + w[1], x + w[0] + w[1] + w[2]]
    }

    pub fn rect_of(&self, spot: Spot) -> Rect {
        let x = self.time_x();
        // Setting up: minus, Start and plus laid out like the media square's controls. Under way: two, centred.
        let main = if self.state == State::Idle { Rect::new(46.0, 25.0, 24.0, 24.0) } else { Rect::new(30.0, 25.0, 24.0, 24.0) };
        let stop = if self.state == State::Done { Rect::new(46.0, 25.0, 24.0, 24.0) } else { Rect::new(62.0, 25.0, 24.0, 24.0) };
        match spot {
            // Everything that is not a control.
            Spot::Expand => { let b = super::card::Card::timer_box(); Rect::new(0.0, 0.0, b.w, b.h) }
            Spot::Minutes => Rect::new(x[0] - 6.0, 3.0, x[1] - x[0] + 8.0, 21.0),
            Spot::Seconds => Rect::new(x[2] - 2.0, 3.0, x[3] - x[2] + 8.0, 21.0),
            Spot::Less => Rect::new(22.0, 27.0, 20.0, 20.0),
            Spot::More => Rect::new(74.0, 27.0, 20.0, 20.0),
            Spot::Main => main,
            Spot::Stop => stop,
        }
    }

    pub fn hit(&self, x: f32, y: f32) -> Option<Spot> {
        let spots: &[Spot] = match self.state {
            State::Idle => &[Spot::Minutes, Spot::Seconds, Spot::Less, Spot::Main, Spot::More],
            State::Done => &[Spot::Stop],
            _ => &[Spot::Main, Spot::Stop],
        };
        // A control, else the tile's empty space.
        spots.iter().copied().find(|&s| self.rect_of(s).contains(x, y)).or(self.rect_of(Spot::Expand).contains(x, y).then_some(Spot::Expand))
    }

    pub fn set_pointer(&mut self, hot: Option<Spot>, pressed: Option<Spot>, now: f64) {
        for (button, spot) in self.keys.iter_mut().zip([Spot::Less, Spot::Main, Spot::More, Spot::Stop]) {
            button.pointer(hot == Some(spot), hot == Some(spot) && pressed == hot, now);
        }
        for (i, spot) in [Spot::Minutes, Spot::Seconds].into_iter().enumerate() {
            let (over, down) = (hot == Some(spot), hot == Some(spot) && pressed == hot);
            self.part_hover[i].set(if over { 1.0 } else { 0.0 }, super::card::TILE_HOVER, now);
            self.part_press[i].set(if down { panel::PRESS } else { 1.0 }, super::anim::control_scale(down), now);
        }
    }

    pub fn click(&mut self, spot: Spot) -> Option<Action> {
        let step = if self.fine { 15 } else { 60 };
        Some(match spot {
            Spot::Expand => Action::Expand,
            Spot::Minutes | Spot::Seconds => {
                self.fine = spot == Spot::Seconds;
                return None;
            }
            Spot::Less => Action::Adjust(-step),
            Spot::More => Action::Adjust(step),
            Spot::Main => match self.state {
                State::Running(_) => Action::Pause,
                State::Paused(_) => Action::Resume,
                _ => Action::Start,
            },
            Spot::Stop if self.state == State::Done => Action::Dismiss,
            Spot::Stop => Action::Cancel,
        })
    }

    pub fn scroll(&self, steps: i32) -> Option<Action> {
        (self.state == State::Idle && steps != 0).then(|| Action::Adjust(steps.saturating_mul(if self.fine { 15 } else { 60 })))
    }

    pub fn moving(&self, now: f64) -> bool {
        self.going.moving(now) || self.paused.moving(now) || self.keys.iter().any(|b| b.moving(now))
            || self.part_hover.iter().chain(&self.part_press).any(|p| p.moving(now))
    }

    /// `p`: the tile's painter; `m` and `op`: its entrance.
    pub fn paint(&self, p: &Painter, m: Matrix3x2, op: f32, accent: [f32; 3], now: f64) {
        let going = self.going.get(now);
        let idle = (1.0 - going) * op;
        let busy = going * op;
        let paused = self.paused.get(now);
        if idle > 0.0 {
            let x = self.time_x();
            let px = gfx::foreground_pixel();
            for (i, text) in self.parts.iter().enumerate() {
                if let Some(text) = text {
                    // Minutes (0) and seconds (2) behave like the song title; the colon stays put.
                    let link = match i { 0 => Some(0), 2 => Some(1), _ => None };
                    let (hover, k) = link.map_or((0.0, 1.0), |j| (self.part_hover[j].get(now).clamp(0.0, 1.0), self.part_press[j].get(now)));
                    let (cx, cy) = (x[i] + text.width / 2.0, 4.0 + 9.0);
                    let pm = gfx::mul(gfx::mul(gfx::scale_at(k, k, cx, cy), translate(0.0, -hover.round() * px)), m);
                    p.with(pm);
                    // What minus and plus change is in the accent.
                    let picked = (i == 0 && !self.fine) || (i == 2 && self.fine);
                    p.set(if picked { mix(accent, idle) } else { rgb(gfx::T1, idle) });
                    text.draw(p.dc, p.brush, x[i], 4.0);
                    if hover * idle > 0.0 {
                        let y = 4.0 + self.font.cap_top + self.font.cap_h + 3.0;
                        panel::link_underline(p.dc, &self.underline, x[i], y, text.width, 0.75 * gfx::foreground_pixel(), hover * idle);
                    }
                }
            }
        }
        if busy > 0.0
            && let Some(text) = &self.left
        {
            p.with(m);
            p.set(if self.state == State::Done { mix(accent, busy) } else { blend(rgb(gfx::T1, 1.0), rgb(gfx::T2, 1.0), paused, busy) });
            text.draw(p.dc, p.brush, 58.0 - text.width / 2.0, 4.0);
        }
        // A round control like the media square's, with filled or stroked icons.
        let key = |button: &HeadButton, r: Rect, op: f32, icons: &[(&ID2D1PathGeometry1, f32, bool)]| {
            if op <= 0.0 {
                return;
            }
            let bm = button.paint(p, r, m, op, white(0.0), now);
            let size = r.w - 12.0;
            for &(icon, a, fill) in icons {
                if a > 0.0 {
                    p.icon(icon, r.x + 6.0, r.y + 6.0, size, bm, rgb(gfx::T1, op * a), fill);
                }
            }
        };
        let [less, main, more, stop] = &self.keys;
        key(less, self.rect_of(Spot::Less), idle, &[(&self.less, 1.0, false)]);
        key(more, self.rect_of(Spot::More), idle, &[(&self.more, 1.0, false)]);
        key(main, Rect::new(46.0, 25.0, 24.0, 24.0), idle, &[(&self.play, 1.0, true)]);
        if self.state != State::Done {
            key(main, Rect::new(30.0, 25.0, 24.0, 24.0), busy, &[(&self.pause, 1.0 - paused, true), (&self.play, paused, true)]);
        }
        key(stop, self.rect_of(Spot::Stop), busy, &[(&self.stop, 1.0, false)]);
    }
}

// ---------------------------------------------------------------- the panel

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hot {
    Back,
    Preset(usize),
    /// Hours, minutes, seconds.
    Plus(usize),
    Minus(usize),
    /// +15s, +1m, +5m.
    Add(usize),
    /// Start, or Pause / Resume.
    Primary,
    Restart,
    Cancel,
    Repeat,
    Dismiss,
}

pub struct CountdownPanel {
    pub open: bool,
    head: Part,
    body: Part,
    /// What each state adds: setting up, under way, done.
    setup: Part,
    running: Part,
    done: Part,
    state: State,
    /// The time being set up (seconds).
    seconds: u32,
    /// 1 while paused: the label reads Resume and the time is dimmed.
    paused: Prop,
    back: HeadButton,
    presets: [HeadButton; 6],
    plus: [HeadButton; 3],
    minus: [HeadButton; 3],
    adds: [HeadButton; 3],
    start: HeadButton,
    pause: HeadButton,
    restart: HeadButton,
    cancel: HeadButton,
    repeat: HeadButton,
    dismiss: HeadButton,
    time: Option<Text>,
    /// Hours, minutes, seconds being set up.
    digits: [Option<Text>; 3],
    units: [Text; 3],
    preset_text: [Text; 6],
    plus_text: [Text; 3],
    minus_text: [Text; 3],
    add_text: [Text; 3],
    /// Start, Pause, Resume, Restart, Cancel, Repeat, Dismiss, Time's up.
    words: [Text; 8],
    time_font: Font,
    /// "Timer", beside Back as every titled panel has it.
    heading: Text,
    dwrite: IDWriteFactory6,
}

impl CountdownPanel {
    pub fn new(gfx: &Gfx) -> windows::core::Result<CountdownPanel> {
        let dw = &gfx.dwrite;
        let button = Font::new(dw, 12.0, 600.0, 16.0, true, 0.0)?;
        let title = Font::new(dw, 13.0, 600.0, 17.0, false, 0.0)?;
        let unit = Font::new(dw, 13.0, 400.0, 17.0, false, 0.0)?;
        let text = |s: &str| button.layout(dw, s);
        let part = || panel::part(8.0, 0.96);
        let buttons = || std::array::from_fn(|_| HeadButton::new());
        Ok(CountdownPanel {
            open: false,
            head: panel::part(-8.0, 0.97),
            body: panel::part(10.0, 0.98),
            setup: part(),
            running: part(),
            done: part(),
            state: State::Idle,
            seconds: 300,
            paused: Prop::new(0.0),
            back: HeadButton::new(),
            presets: std::array::from_fn(|_| HeadButton::new()),
            plus: buttons(),
            minus: std::array::from_fn(|_| HeadButton::new()),
            adds: std::array::from_fn(|_| HeadButton::new()),
            start: HeadButton::new(),
            pause: HeadButton::new(),
            restart: HeadButton::new(),
            cancel: HeadButton::new(),
            repeat: HeadButton::new(),
            dismiss: HeadButton::new(),
            time: None,
            digits: [None, None, None],
            units: [unit.layout(dw, "h")?, unit.layout(dw, "m")?, unit.layout(dw, "s")?],
            preset_text: [text("1m")?, text("5m")?, text("10m")?, text("15m")?, text("25m")?, text("60m")?],
            plus_text: [text("+1h")?, text("+1m")?, text("+15s")?],
            minus_text: [text("\u{2212}1h")?, text("\u{2212}1m")?, text("\u{2212}15s")?],
            add_text: [text("+15s")?, text("+1m")?, text("+5m")?],
            words: [text("Start")?, text("Pause")?, text("Resume")?, text("Restart")?, text("Cancel")?, text("Repeat")?, text("Dismiss")?, title.layout(dw, "Time\u{2019}s up")?],
            // The calculator's number: the thing being worked with.
            time_font: Font::new(dw, 34.0, 400.0, 44.0, true, 0.0)?,
            heading: title.layout(dw, "Timer")?,
            dwrite: dw.clone(),
        })
    }

    // ---------------------------------------------------------------- state

    pub fn show(&mut self, state: State, left: f64, setup: u32, now: f64) {
        self.open = true;
        self.head = panel::part(-8.0, 0.97);
        self.body = panel::part(10.0, 0.98);
        for part in [&mut self.setup, &mut self.running, &mut self.done] {
            *part = panel::part(8.0, 0.96);
        }
        self.state = state;
        self.seconds = setup;
        self.digits = [None, None, None];
        self.lay_setup();
        self.paused.snap(if matches!(state, State::Paused(_)) { 1.0 } else { 0.0 });
        panel::part_in(&mut self.head, 150.0, now);
        // A wave like the calculator: header, then the time, then its controls.
        panel::part_in(&mut self.body, 180.0, now);
        panel::part_in(self.group(state), 250.0, now);
        self.set_time(left);
    }

    pub fn hide(&mut self, now: f64) {
        self.open = false;
        // The buttons reach low: gone before the shrinking glass gets to them (set first, so this fade stands).
        for part in [&mut self.head, &mut self.body, &mut self.setup, &mut self.running, &mut self.done] {
            part.0.set(0.0, t(60.0, Ease::Ease), now);
            panel::part_out(part, 8.0, 0.96, now);
        }
    }

    fn group(&mut self, state: State) -> &mut Part {
        match state {
            State::Idle => &mut self.setup,
            State::Done => &mut self.done,
            _ => &mut self.running,
        }
    }

    /// The timer changed: what it no longer offers leaves, what it now does arrives.
    pub fn set_state(&mut self, state: State, left: f64, setup: u32, now: f64) {
        // Closed, what it shows fades out as it was; `show` brings the new state.
        if !self.open {
            return;
        }
        let kind = std::mem::discriminant;
        let same_group = kind(&self.state) == kind(&state) || (self.state.active() && state.active());
        if !same_group {
            panel::part_out(self.group(self.state), 8.0, 0.96, now);
            panel::part_in(self.group(state), 90.0, now);
        }
        self.paused.set(if matches!(state, State::Paused(_)) { 1.0 } else { 0.0 }, t(160.0, Ease::Ease), now);
        self.state = state;
        if setup != self.seconds {
            self.seconds = setup;
            self.lay_setup();
        }
        if state != State::Idle {
            self.set_time(left);
        }
    }

    fn lay_setup(&mut self) {
        let s = self.seconds;
        let texts = [(s / 3600).to_string(), format!("{:02}", s / 60 % 60), format!("{:02}", s % 60)];
        for (slot, text) in self.digits.iter_mut().zip(texts) {
            if slot.as_ref().is_none_or(|t| t.text != text) {
                *slot = self.time_font.layout(&self.dwrite, &text).ok();
            }
        }
    }

    /// Lays the time left out when it reads differently. True if it did.
    pub fn set_time(&mut self, left: f64) -> bool {
        let text = label(left);
        if self.time.as_ref().is_some_and(|t| t.text == text) {
            return false;
        }
        self.time = self.time_font.layout(&self.dwrite, &text).ok();
        true
    }

    /// The time on show: what is being set up as h:mm:ss, or the time left.
    #[cfg(test)]
    pub fn shown(&self) -> String {
        if self.state == State::Idle {
            self.digits.iter().flatten().map(|t| t.text.as_str()).collect::<Vec<_>>().join(":")
        } else {
            self.time.as_ref().map_or_else(String::new, |t| t.text.clone())
        }
    }

    // ---------------------------------------------------------------- geometry (a 520 x 222 card, centred on x 260; content 8 to 214)

    pub fn rect_of(hot: Hot) -> Rect {
        let column = |i: usize, y: f32| Rect::new(132.0 + i as f32 * 100.0, y, 56.0, 28.0);
        match hot {
            Hot::Back => panel::back_rect(),
            // Level with Back and the title, centred on the card.
            Hot::Preset(i) => Rect::new(101.0 + i as f32 * 54.0, HEAD_Y + 1.0, 48.0, 28.0),
            Hot::Plus(i) => column(i, 49.0),
            Hot::Minus(i) => column(i, 135.0),
            Hot::Add(i) => Rect::new(156.0 + i as f32 * 72.0, 133.0, 64.0, 28.0),
            Hot::Primary => Rect::new(92.0, 178.0, 104.0, 36.0),
            Hot::Restart => Rect::new(208.0, 178.0, 104.0, 36.0),
            Hot::Cancel => Rect::new(324.0, 178.0, 104.0, 36.0),
            Hot::Repeat => Rect::new(150.0, 178.0, 104.0, 36.0),
            Hot::Dismiss => Rect::new(266.0, 178.0, 104.0, 36.0),
        }
    }
    /// Start stands alone in the middle.
    fn start_rect() -> Rect {
        Rect::new(200.0, 178.0, 120.0, 36.0)
    }
    /// Where an element is in this state.
    pub fn place(&self, hot: Hot) -> Rect {
        if hot == Hot::Primary && self.state == State::Idle { Self::start_rect() } else { Self::rect_of(hot) }
    }
    /// Where the time left is, for the once-a-second repaint.
    pub fn time_rect(island: Rect) -> Rect {
        Rect::new(island.x + 164.0, island.y + 71.0, 192.0, 52.0)
    }

    // ---------------------------------------------------------------- input

    pub fn hit(&self, x: f32, y: f32) -> Option<Hot> {
        if !self.open {
            return None;
        }
        let offered = |h: &Hot| match h {
            Hot::Back => true,
            Hot::Preset(_) | Hot::Plus(_) | Hot::Minus(_) => self.state == State::Idle,
            Hot::Primary => self.state != State::Done,
            Hot::Add(_) | Hot::Restart | Hot::Cancel => self.state.active(),
            Hot::Repeat | Hot::Dismiss => self.state == State::Done,
        };
        let columns = (0..3).flat_map(|i| [Hot::Plus(i), Hot::Minus(i), Hot::Add(i)]);
        [Hot::Back, Hot::Primary, Hot::Restart, Hot::Cancel, Hot::Repeat, Hot::Dismiss]
            .into_iter()
            .chain((0..6).map(Hot::Preset))
            .chain(columns)
            .find(|h| offered(h) && self.place(*h).contains(x, y))
    }

    pub fn set_pointer(&mut self, hot: Option<Hot>, pressed: Option<Hot>, now: f64) {
        let primary = if self.state == State::Idle { &mut self.start } else { &mut self.pause };
        let fixed = [(&mut self.back, Hot::Back), (primary, Hot::Primary), (&mut self.restart, Hot::Restart), (&mut self.cancel, Hot::Cancel), (&mut self.repeat, Hot::Repeat), (&mut self.dismiss, Hot::Dismiss)];
        let presets = self.presets.iter_mut().enumerate().map(|(i, b)| (b, Hot::Preset(i)));
        let plus = self.plus.iter_mut().enumerate().map(|(i, b)| (b, Hot::Plus(i)));
        let minus = self.minus.iter_mut().enumerate().map(|(i, b)| (b, Hot::Minus(i)));
        let adds = self.adds.iter_mut().enumerate().map(|(i, b)| (b, Hot::Add(i)));
        for (button, h) in fixed.into_iter().chain(presets).chain(plus).chain(minus).chain(adds) {
            button.pointer(hot == Some(h), hot == Some(h) && pressed == hot, now);
        }
    }

    /// A click that went down and up on the same element.
    pub fn click(&self, hot: Hot) -> Action {
        match hot {
            Hot::Back => Action::Close,
            Hot::Preset(i) => Action::Set(PRESETS[i] * 60),
            Hot::Plus(i) => Action::Adjust(COLUMNS[i]),
            Hot::Minus(i) => Action::Adjust(-COLUMNS[i]),
            Hot::Add(i) => Action::Add(ADDS[i]),
            Hot::Primary => match self.state {
                State::Running(_) => Action::Pause,
                State::Paused(_) => Action::Resume,
                _ => Action::Start,
            },
            Hot::Restart | Hot::Repeat => Action::Restart,
            Hot::Cancel => Action::Cancel,
            Hot::Dismiss => Action::Dismiss,
        }
    }

    // ---------------------------------------------------------------- frames

    pub fn animating(&self, now: f64) -> bool {
        [&self.head, &self.body, &self.setup, &self.running, &self.done].iter().any(|p| panel::part_moving(p, now))
            || self.paused.moving(now)
            || [&self.back, &self.start, &self.pause, &self.restart, &self.cancel, &self.repeat, &self.dismiss].into_iter().chain(&self.presets).chain(&self.plus).chain(&self.minus).chain(&self.adds).any(|b| b.moving(now))
    }

    fn visible(&self, now: f64) -> bool {
        self.open || self.head.0.get(now) > 0.0 || self.body.0.get(now) > 0.0
    }

    #[allow(clippy::too_many_arguments)]
    pub fn paint(&self, dc: &ID2D1DeviceContext, brush: &ID2D1SolidColorBrush, base: Matrix3x2, island: Rect, accent: [f32; 3], round: &ID2D1StrokeStyle, now: f64) {
        if !self.visible(now) {
            return;
        }
        let p = Painter { dc, brush, round, origin: translate(island.x, island.y), base, accent: Some(accent) };
        // A pill with its label: plain, or in the accent (`lit`: 0 -> 1).
        let pill = |button: &HeadButton, r: Rect, m: Matrix3x2, op: f32, lit: f32, words: &[(&Text, f32)]| {
            let hover = button.hover(now);
            let fill = blend(white(0.025 + 0.1 * hover), mix(accent, 0.22 + 0.12 * hover), lit, op);
            let m = button.paint(&p, r, m, op, fill, now);
            p.with(m);
            for &(text, a) in words {
                p.set(rgb(gfx::T1, op * a));
                text.draw(dc, brush, r.x + (r.w - text.width) / 2.0, r.y + (r.h - 16.0) / 2.0);
            }
        };
        let whole = Rect::new(84.0, 49.0, 352.0, 165.0);
        let hop = self.head.0.get(now);
        if hop > 0.0 {
            let back = Self::rect_of(Hot::Back);
            panel::paint_back(&p, &self.back, back, panel::part_matrix(&self.head, back, now), hop, now);
            p.with(panel::part_matrix(&self.head, Rect::new(panel::EDGE, HEAD_Y, 200.0, 30.0), now));
            p.set(rgb(gfx::T1, hop));
            self.heading.draw(dc, brush, back.x + back.w + 10.0, HEAD_Y + 6.5);
        }
        let bop = self.body.0.get(now);
        if bop <= 0.0 {
            return p.reset();
        }
        let group = |part: &Part| {
            let bm = panel::part_matrix(&self.body, whole, now);
            (bop * part.0.get(now), gfx::mul(panel::part_matrix(part, whole, now), bm))
        };
        let paused = self.paused.get(now);
        let (op, m) = group(&self.setup);
        if op > 0.0 {
            for (i, text) in self.preset_text.iter().enumerate() {
                let lit = if self.seconds == PRESETS[i] * 60 { 1.0 } else { 0.0 };
                pill(&self.presets[i], Self::rect_of(Hot::Preset(i)), m, op, lit, &[(text, 1.0)]);
            }
            for i in 0..3 {
                pill(&self.plus[i], Self::rect_of(Hot::Plus(i)), m, op, 0.0, &[(&self.plus_text[i], 1.0)]);
                pill(&self.minus[i], Self::rect_of(Hot::Minus(i)), m, op, 0.0, &[(&self.minus_text[i], 1.0)]);
                if let Some(digits) = &self.digits[i] {
                    // The number and its unit, centred in the column.
                    let unit = &self.units[i];
                    let x = 160.0 + i as f32 * 100.0 - (digits.width + 3.0 + unit.width) / 2.0;
                    p.with(m);
                    p.set(rgb(gfx::T1, op));
                    digits.draw(dc, brush, x, 84.0);
                    p.set(rgb(gfx::T3, op));
                    // On the number's baseline.
                    unit.draw(dc, brush, x + digits.width + 3.0, 84.0 + 22.0);
                }
            }
            pill(&self.start, Self::start_rect(), m, op, 1.0, &[(&self.words[0], 1.0)]);
        }
        let time = |m: Matrix3x2, y: f32, color| {
            if let Some(time) = &self.time {
                p.with(m);
                p.set(color);
                time.draw(dc, brush, 260.0 - time.width / 2.0, y);
            }
        };
        let (op, m) = group(&self.running);
        if op > 0.0 {
            time(m, 75.0, blend(rgb(gfx::T1, 1.0), rgb(gfx::T2, 1.0), paused, op));
            for (i, text) in self.add_text.iter().enumerate() {
                pill(&self.adds[i], Self::rect_of(Hot::Add(i)), m, op, 0.0, &[(text, 1.0)]);
            }
            pill(&self.pause, Self::rect_of(Hot::Primary), m, op, 1.0, &[(&self.words[1], 1.0 - paused), (&self.words[2], paused)]);
            pill(&self.restart, Self::rect_of(Hot::Restart), m, op, 0.0, &[(&self.words[3], 1.0)]);
            pill(&self.cancel, Self::rect_of(Hot::Cancel), m, op, 0.0, &[(&self.words[4], 1.0)]);
        }
        let (op, m) = group(&self.done);
        if op > 0.0 {
            p.with(m);
            p.set(rgb(gfx::T1, op));
            self.words[7].draw(dc, brush, 260.0 - self.words[7].width / 2.0, 53.0);
            time(m, 93.0, mix(accent, op));
            pill(&self.repeat, Self::rect_of(Hot::Repeat), m, op, 0.0, &[(&self.words[5], 1.0)]);
            pill(&self.dismiss, Self::rect_of(Hot::Dismiss), m, op, 1.0, &[(&self.words[6], 1.0)]);
        }
        p.reset();
    }
}

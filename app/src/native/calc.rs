//! The calculator panel: a view inside the open island. A rail on the left holds back (top) and history (bottom); then
//! the keypad (a quiet column for brackets, root, power and unit conversion beside iPhone's four); on the right the
//! display, or the unit picker, or the history with its two-step Clear. The keys and the keyboard edit one expression,
//! which `crate::calc` evaluates as it changes.
//!
//! "=" keeps the result in the history (memory only, never written or traced). Copying: a click on the result or a
//! history row, Ctrl+C, or Enter (which does "=" first). Up/Down open the history and select a row, Ctrl+Enter puts it
//! back, Backspace takes a character, Delete clears, Esc closes.

use super::anim::{Ease, Prop, t, td};
use super::gfx::{self, Font, Gfx, Matrix3x2, Rect, Text, mul, rgb, scale_at, translate};
use super::panel::{self, Empty, HEAD_Y, HeadButton, Painter, Part, ROW_GAP, ROW_H, blend, mix, white};
use crate::calc;
use windows::Win32::Graphics::{Direct2D::*, DirectWrite::*};

pub const ICON_CALC: &str = "M7 3h10a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2ZM8.5 7.5h7M8.5 12h.01M12 12h.01M15.5 12h.01M8.5 16.5h.01M12 16.5h.01M15.5 16.5h.01";
const ICON_ERASE: &str = "M9 5h10a2 2 0 0 1 2 2v10a2 2 0 0 1-2 2H9l-6-7ZM11.5 9.5l5 5M16.5 9.5l-5 5";
const ICON_CONVERT: &str = "M8 4 4 8l4 4M4 8h14M16 20l4-4-4-4M20 16H6";
const ICON_HISTORY: &str = "M4.5 12a7.5 7.5 0 1 0 2.2-5.3M4.5 4.5v3.2h3.2M12 8v4.2l3 1.8";
/// The clipboard's Clear.

/// History rows: what fits under the header.
const TAPE: usize = 4;
/// What the expression takes.
const MAX_INPUT: usize = 48;
/// "Copied" stays as long as on a clipboard row.
pub const COPIED_MS: f64 = 1100.0;

/// Keys are circles this wide and this far apart, as far from the card's top as from its bottom.
const KEY: f32 = 34.0;
const KEY_GAP: f32 = 9.0;
const PAD: f32 = panel::BOTTOM;
/// The keypad starts past the rail; its extra column stands a little apart. The same gap goes between rail, column,
/// keypad and right side.
const PAD_X: f32 = panel::EDGE + 28.0 + SPLIT;
const SPLIT: f32 = 14.0;
const PAD_W: f32 = 5.0 * KEY + 3.0 * KEY_GAP + SPLIT;
const PAD_H: f32 = 5.0 * KEY + 4.0 * KEY_GAP;
/// The right side ends under the clock's right edge.
const RIGHT_X: f32 = PAD_X + PAD_W + SPLIT;
const RIGHT_INSET: f32 = panel::EDGE;
const BIG_H: f32 = 52.0;
/// The history rows start here: four end where the keypad does.
const ROWS_Y: f32 = 42.0;

#[derive(Clone, Copy, PartialEq)]
enum Press {
    Put(&'static str),
    Erase,
    Clear,
    Negate,
    Equals,
    Convert,
}

#[derive(Clone, Copy, PartialEq)]
enum Look {
    Digit,
    /// Erase, clear, percent.
    Util,
    /// The extra column.
    Extra,
    Operator,
}

/// Row by row. An empty label is an icon.
const KEYS: [(&str, Press, Look); 25] = {
    use Look::*;
    use Press::*;
    [
        ("(", Put("("), Extra), ("", Erase, Util), ("AC", Clear, Util), ("%", Put("%"), Util), ("\u{f7}", Put("/"), Operator),
        (")", Put(")"), Extra), ("7", Put("7"), Digit), ("8", Put("8"), Digit), ("9", Put("9"), Digit), ("\u{d7}", Put("*"), Operator),
        ("\u{221a}", Put("sqrt("), Extra), ("4", Put("4"), Digit), ("5", Put("5"), Digit), ("6", Put("6"), Digit), ("\u{2212}", Put("-"), Operator),
        ("x\u{02b8}", Put("^"), Extra), ("1", Put("1"), Digit), ("2", Put("2"), Digit), ("3", Put("3"), Digit), ("+", Put("+"), Operator),
        ("", Convert, Extra), ("\u{b1}", Negate, Digit), ("0", Put("0"), Digit), (".", Put("."), Digit), ("=", Equals, Operator),
    ]
};

/// A kind of unit: its name, each unit as the evaluator reads it and as shown, and the pair it starts with.
struct Group {
    name: &'static str,
    units: &'static [(&'static str, &'static str)],
    start: (usize, usize),
}

const GROUPS: [Group; 6] = [
    Group { name: "Length", units: &[("mm", "mm"), ("cm", "cm"), ("m", "m"), ("km", "km"), ("in", "in"), ("ft", "ft"), ("yd", "yd"), ("mi", "mi")], start: (1, 5) },
    Group { name: "Temp", units: &[("c", "\u{b0}C"), ("f", "\u{b0}F"), ("k", "K")], start: (0, 1) },
    Group { name: "Mass", units: &[("g", "g"), ("kg", "kg"), ("oz", "oz"), ("lb", "lb")], start: (1, 3) },
    Group { name: "Data", units: &[("bit", "bit"), ("b", "B"), ("kb", "kB"), ("mb", "MB"), ("gb", "GB"), ("tb", "TB"), ("kib", "KiB"), ("mib", "MiB"), ("gib", "GiB"), ("tib", "TiB")], start: (4, 8) },
    Group { name: "Speed", units: &[("kmh", "km/h"), ("mph", "mph")], start: (0, 1) },
    Group { name: "Volume", units: &[("ml", "mL"), ("l", "L"), ("gal", "gal"), ("floz", "fl oz")], start: (1, 2) },
];
/// The most units a group has.
const UNITS: usize = 10;

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Close,
    /// Put this on the clipboard.
    Copy(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hot {
    Back,
    /// Shows or leaves the history.
    History,
    /// The history's two-step Clear.
    Clear,
    /// A keypad key, row by row.
    Key(usize),
    /// The display: copies the result.
    Result,
    /// A history row, newest first.
    Row(usize),
    /// The unit pills: from (false) and to (true).
    Side(bool),
    Group(usize),
    Unit(usize),
}

struct Entry {
    expr: String,
    result: String,
}

struct Row {
    result: Text,
    expr: Text,
    enter: Prop,
    hover_bg: Prop,
    press: Prop,
}

/// What was typed, as shown: the calculator's signs.
fn pretty(s: &str) -> String {
    s.replace("km/h", "\u{1}").replace("sqrt", "\u{221a}").replace('*', "\u{d7}").replace('/', "\u{f7}").replace('-', "\u{2212}").replace('\u{1}', "km/h")
}

fn operator(c: char) -> bool {
    matches!(c, '+' | '-' | '*' | '/' | '^')
}

/// "\u{b1}": changes the sign of the last number (a sum or difference just swaps its sign).
fn negate(expr: &mut String) {
    let start = expr.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.' || c == '%').len();
    let mut before = expr[..start].chars().rev();
    let (last, earlier) = (before.next(), before.next());
    let unary = earlier.is_none_or(|c| c == '(' || operator(c));
    match last {
        Some('-') if unary => drop(expr.remove(start - 1)),
        Some('-') => expr.replace_range(start - 1..start, "+"),
        Some('+') if !unary => expr.replace_range(start - 1..start, "-"),
        // After a bracket's end there is no number to turn.
        Some(')') if start == expr.len() => {}
        _ => expr.insert(start, '-'),
    }
}

/// A keypad key's text added to the expression: a second operator replaces the first, a number gets one point.
fn append(expr: &mut String, s: &str) {
    let mut chars = s.chars();
    let first = chars.next().unwrap_or(' ');
    if operator(first) {
        // A minus may follow \u{d7} \u{f7} ^ (a negative number); anything else takes the place of what is there.
        if !(first == '-' && expr.ends_with(['*', '/', '^'])) {
            expr.truncate(expr.trim_end_matches(operator).len());
        }
        if first != '-' && (expr.is_empty() || expr.ends_with('(')) {
            return;
        }
    }
    if s == "." {
        let number = &expr[expr.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.').len()..];
        if number.contains('.') {
            return;
        }
        if number.is_empty() {
            expr.push('0');
        }
    }
    if expr.len() + s.len() <= MAX_INPUT {
        expr.push_str(s);
    }
}

pub struct CalcPanel {
    pub open: bool,
    pad: Part,
    side: Part,
    pills: Part,
    picker: Part,
    keys: [HeadButton; 25],
    entering: [Prop; 25],
    pill: [HeadButton; 2],
    group_keys: [HeadButton; 6],
    unit_keys: [HeadButton; UNITS],

    expr: String,
    /// "=" was just pressed: the display shows the result, with what it came from above.
    answered: bool,
    /// An operator now carries on from what is shown (else it starts afresh, like a digit).
    carries: bool,
    /// The last result there was, as shown and copied; empty before the first.
    result: String,
    /// The display computes, and `result` is what it says.
    valid: bool,
    /// What `result` was computed from.
    source: String,
    converting: bool,
    group: usize,
    from: usize,
    to: usize,
    /// The unit picker is up, for the pill in `to_side` (from: false, to: true), which it keeps while it fades.
    picking: bool,
    to_side: bool,
    /// The display's opacity: out of the way before the picker or the history arrives.
    under: Prop,
    head: Part,
    back: HeadButton,
    history_key: HeadButton,
    /// The history is showing.
    history: bool,
    hist: Part,
    empty: Empty,
    clear_key: HeadButton,
    clear_w: Prop,
    clear_label: Prop,
    /// Clear was pressed once: a second press before this time deletes.
    confirm: Option<f64>,
    /// The rows' opacity: they fade where they are when cleared.
    kept: Prop,

    /// Newest first.
    tape: Vec<Entry>,
    /// The history rows, in its order, made when the history is shown.
    rows: Vec<Row>,
    selected: Option<usize>,
    hot: Option<Hot>,
    /// The result is a link like the song title (a click copies it): hover lifts it a pixel and fades in a hairline
    /// under it, faded at both ends.
    result_hover: Prop,
    result_press: Prop,
    underline: std::cell::RefCell<Option<ID2D1LinearGradientBrush>>,
    /// The result arriving after "=".
    answer: Prop,
    /// The live island size.
    pub size: std::cell::Cell<(f32, f32)>,
    /// A copy is on its way (a held Enter copies once), and the history line it came from.
    copying: Option<Option<usize>>,
    /// "Copied" or "Failed": the label, whether it failed, the line it is about, and its fade.
    note: Option<(Text, bool, Option<usize>)>,
    flash: Prop,

    big: Option<Text>,
    line: Option<Text>,
    key_text: [Option<Text>; 25],
    group_text: [Text; 6],
    unit_text: Vec<Vec<Text>>,
    arrow: Text,
    big_font: Font,
    line_font: Font,
    row_font: Font,
    result_font: Font,
    title: Text,
    clear_text: Text,
    history_icon: ID2D1PathGeometry1,
    clear_icon: ID2D1PathGeometry1,
    erase_icon: ID2D1PathGeometry1,
    convert_icon: ID2D1PathGeometry1,
    ellipsis: Option<IDWriteInlineObject>,
    dwrite: IDWriteFactory6,
}

impl CalcPanel {
    pub fn drop_gpu(&self) {
        self.underline.take();
    }

    pub fn new(gfx: &Gfx) -> windows::core::Result<CalcPanel> {
        let dw = &gfx.dwrite;
        let path = |d: &str| gfx::svg_path(&gfx.factory, d);
        // Every label is laid out once.
        let digit = Font::new(dw, 16.0, 500.0, 22.0, true, 0.0)?;
        let sign = Font::new(dw, 19.0, 400.0, 24.0, false, 0.0)?;
        let small = Font::new(dw, 13.0, 600.0, 17.0, false, 0.0)?;
        let chip = Font::new(dw, 11.0, 600.0, 15.0, false, 0.0)?;
        let mut key_text: [Option<Text>; 25] = std::array::from_fn(|_| None);
        for (slot, &(label, _, look)) in key_text.iter_mut().zip(&KEYS) {
            if !label.is_empty() {
                let font = match look {
                    Look::Digit => &digit,
                    Look::Operator => &sign,
                    Look::Util | Look::Extra => &small,
                };
                *slot = Some(font.layout(dw, label)?);
            }
        }
        let mut group_text = Vec::new();
        let mut unit_text = Vec::new();
        for group in &GROUPS {
            group_text.push(chip.layout(dw, group.name)?);
            unit_text.push(group.units.iter().map(|u| chip.layout(dw, u.1)).collect::<windows::core::Result<Vec<_>>>()?);
        }
        let row_font = Font::new(dw, 10.0, 400.0, 12.0, true, 0.0)?;
        let result_font = Font::new(dw, 12.0, 500.0, 15.0, true, 0.0)?;
        let ellipsis = unsafe { dw.CreateEllipsisTrimmingSign(&row_font.format) }.ok();
        let Ok(group_text) = <[Text; 6]>::try_from(group_text) else { unreachable!("one label per group") };
        Ok(CalcPanel {
            open: false,
            pad: panel::part(10.0, 0.98),
            side: panel::part(10.0, 0.98),
            pills: panel::part(-8.0, 0.97),
            picker: panel::part(8.0, 0.96),
            keys: std::array::from_fn(|_| HeadButton::new()),
            entering: [Prop::new(0.0); 25],
            pill: std::array::from_fn(|_| HeadButton::new()),
            group_keys: std::array::from_fn(|_| HeadButton::new()),
            unit_keys: std::array::from_fn(|_| HeadButton::new()),
            expr: String::new(),
            answered: false,
            carries: false,
            result: String::new(),
            valid: false,
            source: String::new(),
            converting: false,
            group: 0,
            from: GROUPS[0].start.0,
            to: GROUPS[0].start.1,
            picking: false,
            to_side: false,
            under: Prop::new(1.0),
            head: panel::part(-8.0, 0.97),
            back: HeadButton::new(),
            history_key: HeadButton::new(),
            history: false,
            hist: panel::part(10.0, 0.98),
            empty: Empty::new(gfx)?,
            clear_key: HeadButton::new(),
            clear_w: Prop::new(28.0),
            clear_label: Prop::new(0.0),
            confirm: None,
            kept: Prop::new(1.0),
            tape: Vec::new(),
            rows: Vec::new(),
            selected: None,
            hot: None,
            result_hover: Prop::new(0.0),
            result_press: Prop::new(1.0),
            underline: Default::default(),
            answer: Prop::new(1.0),
            size: std::cell::Cell::new((520.0, 232.0)),
            copying: None,
            note: None,
            flash: Prop::new(0.0),
            big: None,
            line: None,
            key_text,
            group_text,
            unit_text,
            arrow: small.layout(dw, "\u{2192}")?,
            // The one place for type larger than the island's: the number being worked on.
            big_font: Font::new(dw, 40.0, 400.0, BIG_H, true, 0.0)?,
            line_font: Font::new(dw, 13.0, 400.0, 17.0, true, 0.0)?,
            title: Font::new(dw, 13.0, 600.0, 17.0, false, 0.0)?.layout(dw, "History")?,
            clear_text: chip.layout(dw, "Clear all?")?,
            result_font,
            row_font,
            history_icon: path(ICON_HISTORY)?,
            clear_icon: path(super::clip::ICON_CLEAR)?,
            erase_icon: path(ICON_ERASE)?,
            convert_icon: path(ICON_CONVERT)?,
            ellipsis,
            dwrite: dw.clone(),
        })
    }

    // ---------------------------------------------------------------- open / close

    /// Opens on zero; the keys arrive diagonally.
    pub fn show(&mut self, now: f64) {
        self.open = true;
        self.drop_rows();
        for (i, e) in self.entering.iter_mut().enumerate() {
            *e = panel::row_enter(i / 5 + i % 5, now);
        }
        panel::part_in(&mut self.head, 150.0, now);
        panel::part_in(&mut self.pad, 120.0, now);
        panel::part_in(&mut self.side, 210.0, now);
        self.refresh();
    }

    pub fn hide(&mut self, now: f64) {
        self.open = false;
        self.hot = None;
        // The keys and rows reach low: all gone before the shrinking glass gets to them (set first, so this fade stands).
        for part in [&mut self.head, &mut self.pad, &mut self.side, &mut self.picker, &mut self.hist] {
            part.0.set(0.0, t(60.0, Ease::Ease), now);
        }
        panel::part_out(&mut self.head, -8.0, 0.97, now);
        panel::part_out(&mut self.pad, 10.0, 0.98, now);
        panel::part_out(&mut self.side, 10.0, 0.98, now);
        panel::part_out(&mut self.pills, -8.0, 0.97, now);
        panel::part_out(&mut self.picker, 8.0, 0.96, now);
        panel::part_out(&mut self.hist, 10.0, 0.98, now);
        self.empty.hide(now);
        self.confirm = None;
    }

    /// Once faded out: everything but the history's text goes.
    pub fn drop_rows(&mut self) {
        self.rows = Vec::new();
        self.selected = None;
        self.copying = None;
        self.note = None;
        self.flash.snap(0.0);
        self.answer.snap(1.0);
        self.expr = String::new();
        self.result = String::new();
        self.source = String::new();
        (self.valid, self.answered, self.carries) = (false, false, false);
        (self.big, self.line) = (None, None);
        if !self.open {
            return;
        }
        // A new opening starts on the keypad, without a conversion.
        (self.converting, self.picking, self.history) = (false, false, false);
        self.pills = panel::part(-8.0, 0.97);
        self.picker = panel::part(8.0, 0.96);
        self.hist = panel::part(10.0, 0.98);
        self.under.snap(1.0);
        self.kept.snap(1.0);
        self.empty.op.snap(0.0);
        self.confirm = None;
        self.clear_w.snap(28.0);
        self.clear_label.snap(0.0);
    }

    fn make_row(&self, entry: &Entry, enter: Prop) -> Option<Row> {
        let result = self.result_font.layout(&self.dwrite, &pretty(&entry.result)).ok()?;
        let expr = self.row_font.layout(&self.dwrite, &pretty(&entry.expr)).ok()?;
        // Room kept for "Copied" at the right end.
        let width = self.right_w() - 24.0 - 48.0;
        panel::trim(&result, width, self.ellipsis.as_ref());
        panel::trim(&expr, width, self.ellipsis.as_ref());
        Some(Row { result, expr, enter, hover_bg: Prop::new(0.0), press: Prop::new(1.0) })
    }

    // ---------------------------------------------------------------- history

    /// Shows the history in the display's place, or goes back to it.
    fn show_history(&mut self, on: bool, now: f64) {
        if on == self.history {
            return;
        }
        self.end_flash(now);
        self.disarm(now);
        self.selected = None;
        if on {
            self.pick(None, now);
            self.rows = (0..self.tape.len()).filter_map(|i| self.make_row(&self.tape[i], panel::row_enter(i, now))).collect();
            self.kept.snap(if self.tape.is_empty() { 0.0 } else { 1.0 });
            self.under.set(0.0, t(90.0, Ease::Ease), now);
            panel::part_in(&mut self.hist, 90.0, now);
            if self.tape.is_empty() {
                self.show_empty(now);
            }
            if self.converting {
                panel::part_out(&mut self.pills, -8.0, 0.97, now);
            }
        } else {
            panel::part_out(&mut self.hist, 10.0, 0.98, now);
            self.empty.hide(now);
            self.under.set(1.0, td(220.0, Ease::Ease, 90.0), now);
            if self.converting {
                panel::part_in(&mut self.pills, 90.0, now);
            }
        }
        self.history = on;
    }

    fn show_empty(&mut self, now: f64) {
        self.empty.show(&self.dwrite, "No history yet", "Results kept with = show here.", now);
    }

    fn disarm(&mut self, now: f64) {
        if self.confirm.take().is_some() {
            self.clear_w.set(28.0, t(300.0, Ease::EaseOut), now);
            self.clear_label.set(0.0, t(160.0, Ease::Ease), now);
        }
    }

    /// When an armed Clear gives up (the caller's timer).
    pub fn disarm_due(&self) -> Option<f64> {
        self.confirm
    }

    pub fn tick(&mut self, now: f64) {
        if self.confirm.is_some_and(|due| now >= due) {
            self.disarm(now);
        }
    }

    /// Clear, in two steps like the clipboard's: arm, then delete the history.
    fn clear_history(&mut self, now: f64) {
        if self.tape.is_empty() {
            return;
        }
        if self.confirm.is_none() {
            self.confirm = Some(now + 2800.0);
            self.clear_w.set(92.0, t(300.0, Ease::EaseOut), now);
            self.clear_label.set(1.0, t(160.0, Ease::Ease), now);
            return;
        }
        self.disarm(now);
        self.end_flash(now);
        self.tape.clear();
        self.selected = None;
        self.kept.set(0.0, t(160.0, Ease::Ease), now);
        self.show_empty(now);
    }

    // ---------------------------------------------------------------- the expression

    /// What is evaluated: the expression, with the pills' units while converting (unless it names its own).
    fn input(&self) -> String {
        if !self.converting || self.expr.trim().is_empty() || calc::evaluate(&self.expr).is_some_and(|v| v.unit.is_some()) {
            return self.expr.clone();
        }
        let units = GROUPS[self.group].units;
        format!("{} {} to {}", self.expr, units[self.from].0, units[self.to].0)
    }

    /// Evaluates and lays the display out again. What can't be computed leaves the last result, dimmed.
    fn refresh(&mut self) {
        let input = self.input();
        let value = calc::evaluate(&input);
        self.valid = value.is_some();
        if !self.answered {
            if let Some(value) = value {
                self.result = calc::format(value);
                self.source = input;
            } else if self.expr.trim().is_empty() {
                self.result.clear();
            }
        }
        let (big, line) = if self.answered {
            (pretty(&self.result), pretty(&self.source))
        } else {
            let big = if self.expr.is_empty() { "0".into() } else { pretty(&self.expr) };
            // A bare number needs no "= itself" above it.
            let line = if self.result.is_empty() || (self.valid && self.result == self.expr) { String::new() } else { format!("= {}", pretty(&self.result)) };
            (big, line)
        };
        let dw = &self.dwrite;
        if self.big.as_ref().is_none_or(|t| t.text != big) {
            self.big = self.big_font.layout(dw, &big).ok();
        }
        if self.line.as_ref().is_none_or(|t| t.text != line) {
            self.line = self.line_font.layout(dw, &line).ok();
        }
    }

    /// Before typing: after "=", `s` either carries on from the result or starts a new calculation.
    fn begin(&mut self, s: &str) {
        self.selected = None;
        if std::mem::take(&mut self.answered) {
            let continues = s.starts_with(|c| operator(c) || c == '%');
            if !(continues && self.carries) {
                self.expr.clear();
                self.result.clear();
            } else if s == "^" && self.expr.starts_with('-') {
                self.expr = format!("({})", self.expr);
            }
            self.answer.snap(1.0);
        }
    }

    /// Editing the shown number itself (erase, sign) after "=".
    fn resume(&mut self) {
        self.selected = None;
        if std::mem::take(&mut self.answered) {
            if !self.carries {
                self.expr.clear();
                self.result.clear();
            }
            self.answer.snap(1.0);
        }
    }

    /// "=": the result takes the display and joins the history. False if there was nothing to work out.
    fn equals(&mut self, now: f64) -> bool {
        if self.answered || !self.valid {
            return false;
        }
        if self.result == self.source {
            return false; // a bare number
        }
        let converted = calc::evaluate(&self.source).is_some_and(|v| v.unit.is_some());
        self.push(Entry { expr: self.source.clone(), result: self.result.clone() });
        self.answered = true;
        // A plain result carries on; a converted one leaves the number it came from (while the pills hold the units).
        if !converted && !self.result.contains('e') {
            self.expr = self.result.clone();
            self.carries = true;
        } else {
            self.carries = self.converting && self.source.len() != self.expr.len();
        }
        self.answer.snap(0.0);
        self.answer.set(1.0, t(360.0, Ease::EaseOut), now);
        self.refresh();
        true
    }

    /// A new entry on top of the history (not showing while "=" is pressed).
    fn push(&mut self, entry: Entry) {
        if self.tape.first().is_some_and(|e| e.expr == entry.expr && e.result == entry.result) {
            return;
        }
        self.tape.insert(0, entry);
        self.tape.truncate(TAPE);
    }

    /// An edit is coming: "Copied" was about what is about to change, and the history and picker go.
    fn leave(&mut self, now: f64) {
        self.end_flash(now);
        self.show_history(false, now);
        self.pick(None, now);
    }

    /// The expression changed: the display is worked out again.
    fn changed(&mut self, now: f64) {
        self.refresh();
        self.restyle(now);
    }

    fn press(&mut self, press: Press, now: f64) {
        self.leave(now);
        match press {
            Press::Put(s) => {
                self.begin(s);
                append(&mut self.expr, s);
            }
            Press::Erase => {
                self.resume();
                if self.expr.ends_with("sqrt(") {
                    self.expr.truncate(self.expr.len() - 5);
                } else {
                    self.expr.pop();
                    self.expr.truncate(self.expr.trim_end().len());
                }
            }
            Press::Clear => {
                self.answered = false;
                self.selected = None;
                self.expr.clear();
                self.result.clear();
                self.answer.snap(1.0);
            }
            Press::Negate => {
                self.resume();
                if self.expr.len() < MAX_INPUT {
                    negate(&mut self.expr);
                }
            }
            Press::Equals => {
                self.equals(now);
            }
            Press::Convert => {
                // What is shown is what gets converted.
                self.resume();
                self.converting = !self.converting;
                if self.converting {
                    panel::part_in(&mut self.pills, 0.0, now);
                } else {
                    panel::part_out(&mut self.pills, -8.0, 0.97, now);
                }
            }
        }
        self.changed(now);
    }

    /// Shows the unit picker for a side, or puts it away.
    fn pick(&mut self, side: Option<bool>, now: f64) {
        match (self.picking, side) {
            (false, Some(_)) => {
                self.under.set(0.0, t(90.0, Ease::Ease), now);
                panel::part_in(&mut self.picker, 90.0, now);
            }
            (true, None) => {
                panel::part_out(&mut self.picker, 8.0, 0.96, now);
                self.under.set(1.0, td(220.0, Ease::Ease, 90.0), now);
            }
            _ => {}
        }
        self.picking = side.is_some();
        self.to_side = side.unwrap_or(self.to_side);
    }

    /// The units changed: a shown result is worked out afresh.
    fn units_changed(&mut self, now: f64) {
        self.resume();
        self.changed(now);
    }

    // ---------------------------------------------------------------- the clipboard

    fn copy(&mut self, text: String, row: Option<usize>) -> Option<Action> {
        if self.copying.is_some() || text.is_empty() {
            return None;
        }
        self.copying = Some(row);
        Some(Action::Copy(text))
    }

    fn copy_result(&mut self) -> Option<Action> {
        let text = if self.valid || self.answered { self.result.clone() } else { String::new() };
        self.copy(text, None)
    }

    fn copy_row(&mut self, index: usize) -> Option<Action> {
        let text = self.tape.get(index)?.result.clone();
        self.copy(text, Some(index))
    }

    /// The copy finished. True if the display now says so (the caller times it out).
    pub fn copied(&mut self, ok: bool, now: f64) -> bool {
        let Some(row) = self.copying.take().filter(|_| self.open) else { return false };
        let Ok(label) = self.line_font.layout(&self.dwrite, if ok { "Copied" } else { "Failed" }) else { return false };
        self.note = Some((label, !ok, row));
        // From nothing, also while an earlier copy still says it.
        self.flash.snap(0.0);
        self.flash.set(1.0, t(160.0, Ease::Ease), now);
        true
    }

    pub fn end_flash(&mut self, now: f64) {
        self.flash.set(0.0, t(220.0, Ease::Ease), now);
    }

    // ---------------------------------------------------------------- geometry

    fn key_rect(i: usize) -> Rect {
        let (column, row) = ((i % 5) as f32, (i / 5) as f32);
        let apart = if column > 0.0 { SPLIT - KEY_GAP } else { 0.0 };
        Rect::new(PAD_X + column * (KEY + KEY_GAP) + apart, PAD + row * (KEY + KEY_GAP), KEY, KEY)
    }
    fn right_w(&self) -> f32 {
        (self.size.get().0 - RIGHT_X - RIGHT_INSET).max(0.0)
    }
    /// Back's mirror at the foot of the rail.
    fn history_rect(&self) -> Rect {
        Rect::new(panel::EDGE, self.size.get().1 - PAD - 28.0, 28.0, 28.0)
    }
    /// Ends at the right margin, where the clipboard's Clear does, and widens to the left.
    fn clear_rect(&self, now: f64) -> Rect {
        let w = self.clear_w.get(now);
        Rect::new(self.size.get().0 - RIGHT_INSET - w, HEAD_Y + 1.0, w, 28.0)
    }
    /// The big number's line: its digits stand level with the keypad's foot.
    fn big_rect(&self) -> Rect {
        Rect::new(RIGHT_X, self.size.get().1 - PAD - BIG_H + 10.0, self.right_w(), BIG_H)
    }
    fn line_rect(&self) -> Rect {
        let big = self.big_rect();
        Rect::new(big.x, big.y - 17.0, big.w, 17.0)
    }
    /// The result itself (a click copies it): the number as drawn, with a button's padding around it.
    fn result_rect(&self) -> Rect {
        let big = self.big_rect();
        let w = self.big.as_ref().map_or(0.0, |t| t.width.min(big.w));
        Rect::new(big.x + big.w - w - 12.0, big.y - 2.0, w + 24.0, BIG_H - 4.0)
    }
    fn copyable(&self) -> bool {
        (self.valid || self.answered) && !self.result.is_empty()
    }
    fn rows_rect(&self) -> Rect {
        Rect::new(RIGHT_X, ROWS_Y, self.right_w(), (self.size.get().1 - PAD - ROWS_Y).max(0.0))
    }
    fn row_rect(&self, index: usize) -> Rect {
        Rect::new(RIGHT_X, ROWS_Y + index as f32 * (ROW_H + ROW_GAP), self.right_w(), ROW_H)
    }
    /// Level with the back button.
    fn pill_rect(side: bool) -> Rect {
        Rect::new(RIGHT_X + if side { 68.0 } else { 0.0 }, HEAD_Y + 4.0, 50.0, 22.0)
    }
    fn group_rect(&self, i: usize) -> Rect {
        let w = (self.right_w() - 2.0 * 6.0) / 3.0;
        Rect::new(RIGHT_X + (i % 3) as f32 * (w + 6.0), 65.0 + (i / 3) as f32 * 32.0, w, 26.0)
    }
    fn unit_rect(&self, i: usize) -> Rect {
        let w = (self.right_w() - 4.0 * 6.0) / 5.0;
        Rect::new(RIGHT_X + (i % 5) as f32 * (w + 6.0), 137.0 + (i / 5) as f32 * 32.0, w, 26.0)
    }
    fn rect_of(&self, hot: Hot, now: f64) -> Rect {
        match hot {
            Hot::Back => panel::back_rect(),
            Hot::History => self.history_rect(),
            Hot::Clear => self.clear_rect(now),
            Hot::Key(i) => Self::key_rect(i),
            Hot::Result => self.result_rect(),
            Hot::Row(i) => self.row_rect(i),
            Hot::Side(side) => Self::pill_rect(side),
            Hot::Group(i) => self.group_rect(i),
            Hot::Unit(i) => self.unit_rect(i),
        }
    }

    // ---------------------------------------------------------------- input

    pub fn hit(&self, x: f32, y: f32, now: f64) -> Option<Hot> {
        if !self.open {
            return None;
        }
        let on = |hot: &Hot| self.rect_of(*hot, now).contains(x, y);
        if let Some(hot) = [Hot::Back, Hot::History].into_iter().chain((0..KEYS.len()).map(Hot::Key)).find(on) {
            return Some(hot);
        }
        if self.history {
            let clear = (!self.tape.is_empty()).then_some(Hot::Clear);
            return clear.into_iter().chain((0..self.tape.len().min(self.rows.len())).map(Hot::Row)).find(on);
        }
        if self.converting
            && let Some(pill) = [Hot::Side(false), Hot::Side(true)].into_iter().find(on)
        {
            return Some(pill);
        }
        if self.picking {
            return (0..GROUPS.len()).map(Hot::Group).chain((0..GROUPS[self.group].units.len()).map(Hot::Unit)).find(on);
        }
        Some(Hot::Result).filter(|h| self.copyable() && on(h))
    }

    pub fn set_pointer(&mut self, hot: Option<Hot>, pressed: Option<Hot>, now: f64) {
        self.hot = hot;
        let state = |h: Hot| (hot == Some(h), hot == Some(h) && pressed == hot);
        let fixed = [(&mut self.back, Hot::Back), (&mut self.history_key, Hot::History), (&mut self.clear_key, Hot::Clear)];
        let keys = self.keys.iter_mut().enumerate().map(|(i, b)| (b, Hot::Key(i)));
        let pills = self.pill.iter_mut().enumerate().map(|(i, b)| (b, Hot::Side(i == 1)));
        let groups = self.group_keys.iter_mut().enumerate().map(|(i, b)| (b, Hot::Group(i)));
        let units = self.unit_keys.iter_mut().enumerate().map(|(i, b)| (b, Hot::Unit(i)));
        // Rows press like the clipboard's and the search's.
        for (i, row) in self.rows.iter_mut().enumerate() {
            let down = hot == Some(Hot::Row(i)) && pressed == hot;
            row.press.set(if down { 0.985 } else { 1.0 }, super::anim::control_scale(down), now);
        }
        let down = hot == Some(Hot::Result) && pressed == hot;
        self.result_press.set(if down { panel::PRESS } else { 1.0 }, super::anim::control_scale(down), now);
        for (button, h) in fixed.into_iter().chain(keys).chain(pills).chain(groups).chain(units) {
            let (over, down) = state(h);
            button.pointer(over, down, now);
        }
        self.restyle(now);
    }

    /// Hover and selection looks of the history and the display.
    fn restyle(&mut self, now: f64) {
        for (i, row) in self.rows.iter_mut().enumerate() {
            let lit = self.selected == Some(i) || self.hot == Some(Hot::Row(i));
            row.hover_bg.set(if lit { 1.0 } else { 0.0 }, t(160.0, Ease::Ease), now);
        }
        self.result_hover.set(if self.hot == Some(Hot::Result) { 1.0 } else { 0.0 }, super::card::TILE_HOVER, now);
    }

    /// A click that went down and up on the same element.
    pub fn click(&mut self, hot: Hot, now: f64) -> Option<Action> {
        match hot {
            Hot::Back => return Some(Action::Close),
            Hot::History => self.show_history(!self.history, now),
            Hot::Clear => self.clear_history(now),
            Hot::Key(i) => self.press(KEYS.get(i)?.1, now),
            Hot::Result => return self.copy_result(),
            Hot::Row(i) => return self.copy_row(i),
            Hot::Side(side) => {
                self.pick((!self.picking || self.to_side != side).then_some(side), now);
            }
            Hot::Group(i) => {
                let start = GROUPS.get(i)?.start;
                if i != self.group {
                    (self.group, self.from, self.to) = (i, start.0, start.1);
                    self.units_changed(now);
                }
            }
            Hot::Unit(i) => {
                let side = self.to_side;
                if self.picking && i < GROUPS[self.group].units.len() {
                    // Picking the other side's unit swaps them.
                    let (this, other) = if side { (&mut self.to, &mut self.from) } else { (&mut self.from, &mut self.to) };
                    if *other == i {
                        *other = *this;
                    }
                    *this = i;
                    self.pick(None, now);
                    self.units_changed(now);
                }
            }
        }
        self.restyle(now);
        None
    }

    /// The key that does this, to show it going down.
    fn pulse(&mut self, press: Press, now: f64) {
        if let Some(i) = KEYS.iter().position(|k| k.1 == press) {
            self.keys[i].pulse(now);
        }
    }

    /// Typed text goes in as it is.
    pub fn type_char(&mut self, c: char, now: f64) {
        if c == '=' {
            self.pulse(Press::Equals, now);
            return self.press(Press::Equals, now);
        }
        if !(c.is_ascii_graphic() || c == ' ') || (c == ' ' && self.expr.is_empty()) {
            return;
        }
        let mut buffer = [0u8; 4];
        let s: &str = c.encode_utf8(&mut buffer);
        if let Some(key) = KEYS.iter().find(|k| matches!(k.1, Press::Put(p) if p == s)) {
            self.pulse(key.1, now);
        }
        self.leave(now);
        self.begin(s);
        if self.expr.len() < MAX_INPUT {
            self.expr.push(c);
        }
        self.changed(now);
    }

    /// Pasted text, all of it or (too long, or not plain text) none.
    pub fn paste(&mut self, text: &str, now: f64) {
        let text = text.trim();
        if text.is_empty() || !text.chars().all(|c| c.is_ascii_graphic() || c == ' ') {
            return;
        }
        self.leave(now);
        self.begin(text);
        if self.expr.len() + text.len() <= MAX_INPUT {
            self.expr.push_str(text);
        }
        self.changed(now);
    }

    pub fn key(&mut self, vk: u16, ctrl: bool, now: f64) -> Option<Action> {
        use windows::Win32::UI::Input::KeyboardAndMouse::*;
        match VIRTUAL_KEY(vk) {
            VK_ESCAPE => return Some(Action::Close),
            VK_BACK | VK_DELETE => {
                let press = if vk == VK_BACK.0 { Press::Erase } else { Press::Clear };
                self.pulse(press, now);
                self.press(press, now);
            }
            // The history opens on the first arrow, newest on top.
            VK_UP | VK_DOWN => {
                let last = self.tape.len().checked_sub(1)?;
                self.show_history(true, now);
                self.selected = if vk == VK_DOWN.0 { Some(self.selected.map_or(0, |i| (i + 1).min(last))) } else { self.selected.and_then(|i| i.checked_sub(1)) };
                self.restyle(now);
            }
            VK_C if ctrl => return self.copy_result(),
            VK_RETURN if ctrl => {
                let expr = self.tape.get(self.selected?)?.expr.clone();
                self.press(Press::Clear, now);
                if self.converting {
                    self.press(Press::Convert, now);
                }
                self.expr = expr;
                self.changed(now);
            }
            VK_RETURN => {
                if let Some(i) = self.selected {
                    return self.copy_row(i);
                }
                self.pulse(Press::Equals, now);
                self.show_history(false, now);
                self.pick(None, now);
                self.equals(now);
                self.restyle(now);
                return self.copy_result();
            }
            _ => {}
        }
        None
    }

    // ---------------------------------------------------------------- frames

    /// Where an element is (its middle, card coordinates).
    #[cfg(test)]
    pub fn center(&self, hot: Hot, now: f64) -> (f32, f32) {
        let r = self.rect_of(hot, now);
        (r.x + r.w / 2.0, r.y + r.h / 2.0)
    }

    /// The keypad key a test names: its text, or < erase, A clear, c convert, n sign, r root.
    #[cfg(test)]
    pub fn key_for(c: char) -> Hot {
        let press = |p: Press| match c {
            '<' => p == Press::Erase,
            'A' => p == Press::Clear,
            'c' => p == Press::Convert,
            'n' => p == Press::Negate,
            'r' => p == Press::Put("sqrt("),
            '=' => p == Press::Equals,
            _ => matches!(p, Press::Put(s) if s.chars().eq([c])),
        };
        Hot::Key(KEYS.iter().position(|k| press(k.1)).expect("a key"))
    }

    /// The line above the display's number, and the number.
    #[cfg(test)]
    pub fn shown(&self) -> [&str; 2] {
        [&self.line, &self.big].map(|t| t.as_ref().map_or("", |t| t.text.as_str()))
    }

    pub fn animating(&self, now: f64) -> bool {
        [&self.head, &self.pad, &self.side, &self.pills, &self.picker, &self.hist].iter().any(|p| panel::part_moving(p, now))
            || [&self.back, &self.history_key, &self.clear_key].into_iter().chain(&self.keys).chain(&self.pill).chain(&self.group_keys).chain(&self.unit_keys).any(|b| b.moving(now))
            || self.entering.iter().any(|e| e.moving(now))
            || [&self.under, &self.result_hover, &self.result_press, &self.answer, &self.flash, &self.clear_w, &self.clear_label, &self.kept].iter().any(|p| p.moving(now))
            || self.empty.moving(now)
            || self.rows.iter().any(|r| r.enter.moving(now) || r.hover_bg.moving(now) || r.press.moving(now))
    }

    pub fn visible(&self, now: f64) -> bool {
        self.open || [&self.head, &self.pad, &self.side, &self.pills, &self.picker, &self.hist].iter().any(|p| p.0.get(now) > 0.0) || self.empty.op.get(now) > 0.0
    }

    /// Trace fields (window DIPs): kback, kpad, kside, khist, kpick and one `k<n>` per history row; states. Never text.
    pub fn record(&self, island: Rect, now: f64) -> String {
        self.size.set((island.w, island.h));
        let field = |name: &str, r: Rect, m: Matrix3x2, op: f32| {
            let m = mul(m, translate(island.x, island.y));
            let (x, y) = (r.x * m.M11 + m.M31, r.y * m.M22 + m.M32);
            format!("\"{name}\":[{x:.2},{y:.2},{:.2},{:.2},{op:.3}]", r.w * m.M11, r.h * m.M22)
        };
        let part = |name: &str, p: &Part, r: Rect| field(name, r, panel::part_matrix(p, r, now), p.0.get(now));
        let pad = Rect::new(PAD_X, PAD, PAD_W, PAD_H);
        let side = Rect::new(RIGHT_X, PAD, self.right_w(), island.h - 2.0 * PAD);
        let mut out = vec![
            part("kback", &self.head, panel::back_rect()),
            part("kpad", &self.pad, pad),
            part("kside", &self.side, side),
            part("khist", &self.hist, self.rows_rect()),
            part("kpick", &self.picker, side),
            format!(
                "\"ksel\":{},\"kn\":{},\"kvalid\":{},\"kans\":{},\"kconv\":{},\"khistory\":{},\"karmed\":{},\"kflash\":{:.3}",
                self.selected.map_or(-1, |i| i as i32),
                self.tape.len(),
                u8::from(self.valid),
                u8::from(self.answered),
                u8::from(self.converting),
                u8::from(self.history),
                u8::from(self.confirm.is_some()),
                self.flash.get(now)
            ),
        ];
        let hm = panel::part_matrix(&self.hist, self.rows_rect(), now);
        for (i, row) in self.rows.iter().enumerate() {
            let r = self.row_rect(i);
            let e = row.enter.get(now);
            let op = self.hist.0.get(now) * self.kept.get(now) * e.clamp(0.0, 1.0);
            out.push(field(&format!("k{i}"), r, panel::row_matrix(r, row.press.get(now), e, hm), op));
        }
        out.join(",")
    }

    #[allow(clippy::too_many_arguments)]
    pub fn paint(&self, dc: &ID2D1DeviceContext, brush: &ID2D1SolidColorBrush, base: Matrix3x2, island: Rect, accent: [f32; 3], round: &ID2D1StrokeStyle, now: f64) {
        self.size.set((island.w, island.h));
        if !self.visible(now) {
            return;
        }
        let p = Painter { dc, brush, round, origin: translate(island.x, island.y), base, accent: Some(accent) };
        self.paint_pad(&p, accent, now);
        // The picker and the history take the display's place.
        let sop = self.side.0.get(now) * self.under.get(now);
        if sop > 0.0 {
            let side = Rect::new(RIGHT_X, PAD, self.right_w(), island.h - 2.0 * PAD);
            self.paint_display(&p, panel::part_matrix(&self.side, side, now), sop, accent, now);
        }
        self.paint_pills(&p, accent, now);
        let picker = self.picker.0.get(now);
        if picker > 0.0 {
            self.paint_picker(&p, picker, accent, now);
        }
        self.paint_history(&p, accent, now);
        self.paint_head(&p, accent, now);
        p.reset();
    }

    /// Back, history, and (with the history showing) its title and Clear.
    fn paint_head(&self, p: &Painter, accent: [f32; 3], now: f64) {
        let hop = self.head.0.get(now);
        if hop > 0.0 {
            let back = panel::back_rect();
            panel::paint_back(p, &self.back, back, panel::part_matrix(&self.head, back, now), hop, now);
            // Lit in the accent while the history shows, like the clipboard's pause.
            let r = self.history_rect();
            let on = self.hist.0.get(now).clamp(0.0, 1.0);
            let hover = self.history_key.hover(now);
            let fill = blend(white(0.025 + 0.1 * hover), mix(accent, 0.16), on, hop);
            let m = self.history_key.paint(p, r, panel::part_matrix(&self.head, r, now), hop, fill, now);
            p.icon(&self.history_icon, r.x + 7.0, r.y + 7.0, 14.0, m, blend(rgb(super::gfx::T2, 1.0), mix(accent, 1.0), on, hop), false);
        }
        let op = self.hist.0.get(now);
        if op <= 0.0 {
            return;
        }
        let head = Rect::new(RIGHT_X, HEAD_Y, self.size.get().0 - RIGHT_X - RIGHT_INSET, 30.0);
        let hm = panel::part_matrix(&self.hist, head, now);
        p.with(hm);
        p.set(rgb(super::gfx::T1, op));
        self.title.draw(p.dc, p.brush, RIGHT_X, HEAD_Y + 6.5);
        // Nothing to clear: faint, and it takes no clicks.
        panel::paint_clear(p, &self.clear_key, self.clear_rect(now), hm, op * (0.4 + 0.6 * self.kept.get(now)), self.clear_label.get(now), &self.clear_icon, &self.clear_text, now);
    }

    fn paint_history(&self, p: &Painter, accent: [f32; 3], now: f64) {
        let list = self.rows_rect();
        let hop = self.hist.0.get(now);
        let kept = hop * self.kept.get(now);
        if kept > 0.0 {
            let hm = panel::part_matrix(&self.hist, list, now);
            for (i, row) in self.rows.iter().enumerate() {
                let e = row.enter.get(now);
                let op = kept * e.clamp(0.0, 1.0);
                if op <= 0.0 {
                    continue;
                }
                let r = self.row_rect(i);
                p.with(panel::row_matrix(r, row.press.get(now), e, hm));
                let note = self.note.as_ref().filter(|n| n.2 == Some(i));
                let flash = if note.is_some() { self.flash.get(now) } else { 0.0 };
                let failed = note.is_some_and(|n| n.1);
                let lit = if failed { gfx::color(1.0, 90.0 / 255.0, 90.0 / 255.0, 0.16) } else { mix(accent, 0.16) };
                let fill = blend(panel::row_fill(row.hover_bg.get(now), 1.0), lit, flash, op);
                panel::row_chrome(p, r, fill);
                // No leading box here: the text starts where it would.
                let lead = Rect::new(r.x - 24.0, r.y, 0.0, 0.0);
                panel::row_body(p, r, lead, &row.result, Some(&row.expr), op);
                if let Some((label, ..)) = note {
                    p.set(if failed { rgb(super::gfx::T3, op * flash) } else { mix(accent, op * flash) });
                    label.draw(p.dc, p.brush, r.x + r.w - 12.0 - label.width, r.y + (r.h - 17.0) / 2.0);
                }
            }
        }
        self.empty.paint(p, list, &self.history_icon, now);
    }

    fn paint_pad(&self, p: &Painter, accent: [f32; 3], now: f64) {
        let pop = self.pad.0.get(now);
        if pop <= 0.0 {
            return;
        }
        let whole = Rect::new(PAD_X, PAD, PAD_W, PAD_H);
        let pm = panel::part_matrix(&self.pad, whole, now);
        for (i, &(_, press, look)) in KEYS.iter().enumerate() {
            let e = self.entering[i].get(now);
            let op = pop * e.clamp(0.0, 1.0);
            if op <= 0.0 {
                continue;
            }
            let r = Self::key_rect(i);
            let button = &self.keys[i];
            let hover = button.hover(now);
            // The operator waiting for its number, and the conversion while on, stand out.
            let lit = match press {
                Press::Convert => self.converting,
                Press::Put(s) => look == Look::Operator && !self.answered && self.expr.ends_with(s),
                _ => false,
            };
            let accented = lit || look == Look::Operator;
            // The extra column has no fill until the pointer is on it (an alpha of nothing would get the header button's default).
            let fill = if accented {
                mix(accent, (if lit { 0.55 } else { 0.18 } + 0.14 * hover) * op)
            } else {
                let base = match look {
                    Look::Util => 0.15,
                    Look::Extra => 0.0001,
                    _ => 0.07,
                };
                white((base + 0.09 * hover) * op)
            };
            let m = button.paint(p, r, panel::row_matrix(r, 1.0, e, pm), op, fill, now);
            let color = if lit {
                rgb(0xffffff, op)
            } else if accented {
                mix(accent, op)
            } else if look == Look::Extra {
                blend(rgb(super::gfx::T3, 1.0), rgb(super::gfx::T1, 1.0), hover, op)
            } else {
                rgb(super::gfx::T1, op)
            };
            match &self.key_text[i] {
                Some(text) => {
                    let line = match look {
                        Look::Digit => 22.0,
                        Look::Operator => 24.0,
                        _ => 17.0,
                    };
                    p.with(m);
                    p.set(color);
                    text.draw(p.dc, p.brush, r.x + (r.w - text.width) / 2.0, r.y + (r.h - line) / 2.0);
                }
                None => {
                    let icon = if press == Press::Erase { &self.erase_icon } else { &self.convert_icon };
                    p.icon(icon, r.x + (r.w - 16.0) / 2.0, r.y + (r.h - 16.0) / 2.0, 16.0, m, color, false);
                }
            }
        }
    }

    fn paint_display(&self, p: &Painter, side: Matrix3x2, op: f32, accent: [f32; 3], now: f64) {
        // The number behaves like the song title: hovered, up one pixel and a hairline fading in under it; pressed, a
        // little smaller about its middle.
        let hover = self.result_hover.get(now).clamp(0.0, 1.0);
        let px = gfx::foreground_pixel();
        let (k, r) = (self.result_press.get(now), self.result_rect());
        let bm = mul(mul(scale_at(k, k, r.x + r.w / 2.0, r.y + r.h / 2.0), translate(0.0, -hover.round() * px)), side);
        let a = self.answer.get(now);
        let shown = a.clamp(0.0, 1.0);
        // A history row says so itself.
        let note = self.note.as_ref().filter(|n| n.2.is_none());
        let flash = if note.is_some() { self.flash.get(now) } else { 0.0 };
        let line = self.line_rect();
        if let Some(text) = &self.line {
            // After "=" the expression rises from the number's place to its own.
            let dim = if self.valid || self.answered { 0xb8b8b8 } else { 0x777777 };
            p.set(rgb(dim, op * shown * (1.0 - flash)));
            let s = (line.w / text.width.max(1.0)).min(1.0);
            p.with(mul(mul(scale_at(s, s, line.x + line.w, line.y + 13.0), translate(0.0, 22.0 * (1.0 - a))), side));
            text.draw(p.dc, p.brush, line.x + line.w - text.width, line.y);
        }
        if let Some((label, failed, _)) = note
            && flash > 0.0
        {
            p.with(side);
            p.set(if *failed { rgb(super::gfx::T3, op * flash) } else { mix(accent, op * flash) });
            label.draw(p.dc, p.brush, line.x + line.w - label.width, line.y);
        }
        let big = self.big_rect();
        if let Some(text) = &self.big {
            // A long one shrinks to fit, about its right end.
            let s = (big.w / text.width.max(1.0)).min(1.0) * (0.96 + 0.04 * a);
            p.with(mul(mul(scale_at(s, s, big.x + big.w, big.y + big.h * 0.75), translate(0.0, 12.0 * (1.0 - a))), bm));
            p.set(rgb(super::gfx::T1, op * shown));
            let x = big.x + big.w - text.width;
            text.draw(p.dc, p.brush, x, big.y);
            let line_op = hover * op * shown;
            if line_op > 0.0 {
                panel::link_underline(p.dc, &self.underline, x, big.y + self.big_font.cap_top + self.big_font.cap_h + 5.0, text.width, 0.75 * px / s, line_op);
            }
        }
    }

    fn paint_pills(&self, p: &Painter, accent: [f32; 3], now: f64) {
        let op = self.pills.0.get(now);
        if op <= 0.0 {
            return;
        }
        let whole = Rect::new(RIGHT_X, HEAD_Y + 4.0, 118.0, 22.0);
        let m = panel::part_matrix(&self.pills, whole, now);
        for (i, side) in [false, true].into_iter().enumerate() {
            let r = Self::pill_rect(side);
            let on = self.picking && self.to_side == side;
            let hover = self.pill[i].hover(now);
            let fill = if on { mix(accent, 0.22 * op) } else { white((0.07 + 0.09 * hover) * op) };
            let bm = self.pill[i].paint(p, r, m, op, fill, now);
            let text = &self.unit_text[self.group][if side { self.to } else { self.from }];
            p.with(bm);
            p.set(rgb(super::gfx::T1, op));
            text.draw(p.dc, p.brush, r.x + (r.w - text.width) / 2.0, r.y + 3.5);
        }
        p.with(m);
        p.set(rgb(super::gfx::T3, op));
        self.arrow.draw(p.dc, p.brush, RIGHT_X + 59.0 - self.arrow.width / 2.0, HEAD_Y + 6.5);
    }

    fn paint_picker(&self, p: &Painter, op: f32, accent: [f32; 3], now: f64) {
        let whole = Rect::new(RIGHT_X, 65.0, self.right_w(), 130.0);
        let m = panel::part_matrix(&self.picker, whole, now);
        // `rest`: the fill when neither chosen nor under the pointer (the categories have none).
        let chip = |button: &HeadButton, r: Rect, text: &Text, on: bool, rest: f32| {
            let hover = button.hover(now);
            let fill = if on { mix(accent, (0.22 + 0.1 * hover) * op) } else { white((rest + 0.09 * hover) * op) };
            let bm = button.paint(p, r, m, op, fill, now);
            p.with(bm);
            p.set(rgb(if on || rest > 0.01 { 0xf3f3f3 } else { 0xb8b8b8 }, op));
            text.draw(p.dc, p.brush, r.x + (r.w - text.width) / 2.0, r.y + (r.h - 15.0) / 2.0);
        };
        for (i, text) in self.group_text.iter().enumerate() {
            chip(&self.group_keys[i], self.group_rect(i), text, i == self.group, 0.0001);
        }
        let chosen = if self.to_side { self.to } else { self.from };
        for (i, text) in self.unit_text[self.group].iter().enumerate() {
            chip(&self.unit_keys[i], self.unit_rect(i), text, i == chosen, 0.07);
        }
    }
}

//! Clipboard history panel (port of clipboard.js + the clip-* rules of styles.css). A view inside the open island:
//! header (back, search, pause, clear), the list (rows with hover actions, FLIP moves, staggered entrances, removed
//! rows fading in place), the "Not saved" toast and the empty states. All data comes from `crate::clipboard`.

use super::anim::{Ease, Prop, t};
use super::gfx::{self, Font, Gfx, Matrix3x2, Rect, Text, d2d, mul, rgb, scale_at, translate};
use super::panel::{self, Empty, HEAD_Y, HeadButton, ICON_SEARCH, Painter, Part, ROW_GAP, ROW_H, Scroll, SearchField, blend, mix, white};
use crate::clipboard::{Clipboard, Kind, Settings, View};
use crate::search::win::icons;
use std::{cell::RefCell, collections::{HashMap, HashSet}};
use windows::Win32::Graphics::{Direct2D::*, DirectWrite::*};

const ICON_PAUSE: &str = "M8.5 5.5v13M15.5 5.5v13";
pub(super) const ICON_CLEAR: &str = "M5 7h14M10 7V5h4v2M7 7l1 12h8l1-12M10.5 11v5M13.5 11v5";
const ICON_TEXT: &str = "M5 7h14M5 12h14M5 17h9";
const ICON_PIN: &str = "M9 4h6l-1 6 3 3H7l3-3zM12 13v7";
const ICON_DEL: &str = "M6 6l12 12M18 6L6 18";
const ICON_FILE: &str = "M7 3h7l5 5v13H7zM14 3v5h5";

/// Island-relative layout (CSS px): list box top 52, left/right 20, bottom 14 of the 520 x 232 island.
const SKIP_TEXT: [(&str, &str); 3] = [
    ("unsupported", "Not saved: that app\u{2019}s format can\u{2019}t be stored."),
    ("private", "Not saved: the app marked that copy as private."),
    ("too-large", "Not saved: that copy is too large to store."),
];

/// What the panel asks the app to do (the app owns the clipboard store and focus).
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Copy(u64),
    Pin(u64, bool),
    Delete(u64),
    Clear,
    SetPaused(bool),
    DismissSkip,
    /// Back button / Esc: leave the panel (not quiet).
    Close,
    /// The search changed: re-list with the current query after this many ms (110 ms debounce while typing, 0 on Esc).
    Query(f64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hot {
    Back,
    Search,
    Pause,
    Clear,
    Row(u64),
    Pin(u64),
    Del(u64),
    ToastX,
}

struct Row {
    view: View,
    text: Text,
    sub: Option<Text>,
    meta: Text,
    /// Index position (target) in the list.
    index: usize,
    /// FLIP offset gliding to 0.
    shift: Prop,
    /// Entrance (0 -> 1) with its stagger delay.
    enter: Prop,
    hover_bg: Prop,
    press: Prop,
    actions: Prop,
    /// Copied/failed flash: (failed, until).
    flash: Option<(bool, f64)>,
    pin_hover: Prop,
    del_hover: Prop,
    /// Copied files: the first one's shell icon key (`icons::key`).
    icon: Option<String>,
}

/// A row on its way out: drawn at its old spot under the others, fading and shrinking.
struct Gone {
    row: Row,
    y: f32,
    start: f64,
}

pub struct ClipPanel {
    pub open: bool,
    head: Part,
    list: Part,
    empty: Empty,
    toast: Part,
    rows: Vec<Row>,
    gone: Vec<Gone>,
    pub field: SearchField,
    /// Copied files' shell icons (as in file search), the keys already asked for, and whether rows changed since.
    shell: panel::ShellIcons,
    icons_asked: Vec<String>,
    icons_stale: bool,
    /// The live island size (the panel is `inset:0` in it, so its boxes ride the springing edges).
    pub size: std::cell::Cell<(f32, f32)>,
    /// Content height before rows left: a leaving row (absolute, at its old spot) keeps the list scrollable until it is gone.
    gone_h: f32,
    /// Open and hovered: the parts are (fading) in.
    shown: bool,
    focused_row: Option<u64>,
    pub scroll: Scroll,
    pub settings: Option<Settings>,
    confirm_clear: bool,
    confirm_until: f64,
    clear_w: Prop,
    clear_label: Prop,
    /// 1 while there is something to clear: Clear is faint and takes no clicks otherwise.
    clearable: Prop,
    paused_look: Prop,
    /// Back, pause, clear.
    buttons: [HeadButton; 3],
    toast_x_hover: Prop,
    toast_x_press: Prop,
    pub hot: Option<Hot>,
    pub pressed: Option<Hot>,
    toast_text: Option<Text>,
    // resources
    row_font: Font,
    sub_font: Font,
    meta_font: Font,
    toast_font: Font,
    clear_text: Text,
    icons: HashMap<&'static str, ID2D1PathGeometry1>,
    thumbs: RefCell<HashMap<u64, (Option<(u32, u32, Vec<u8>)>, Option<(ID2D1Bitmap1, ID2D1BitmapBrush1)>)>>,
    /// The hovered image row's larger preview: its id and bitmap (loaded on first paint), and its fade.
    preview: RefCell<Option<(u64, Option<ID2D1Bitmap1>)>>,
    preview_op: Prop,
    /// The image row whose thumbnail is under the pointer (set by `hit`): only that shows the preview.
    thumb_hot: std::cell::Cell<Option<u64>>,
    ellipsis: Option<IDWriteInlineObject>,
    dwrite: IDWriteFactory6,
}

/// Re-lays the row's "ago" label when it reads differently; true if it did.
fn relabel(font: &Font, dwrite: &IDWriteFactory6, row: &mut Row) -> bool {
    let label = ago(row.view.ts);
    if label == row.meta.text {
        return false;
    }
    font.layout(dwrite, &label).map(|meta| row.meta = meta).is_ok()
}

fn ago(ts: u64) -> String {
    let now = crate::clipboard::now_ms();
    ago_at(ts, now, local_offset_ms())
}

/// Minutes, hours and days for the last week; after that the date ("Mar 4", with the year when it is not this one).
fn ago_at(ts: u64, now: u64, offset_ms: i64) -> String {
    let seconds = now.saturating_sub(ts) as f64 / 1000.0;
    if seconds >= 7.0 * 86400.0 {
        let day = |ms: u64| (ms as i64 + offset_ms).div_euclid(86_400_000);
        let ((y, m, d), (this_year, _, _)) = (civil(day(ts)), civil(day(now)));
        let month = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"][m as usize - 1];
        return if y == this_year { format!("{month} {d}") } else { format!("{month} {d}, {y}") };
    }
    if seconds < 45.0 {
        "now".into()
    } else if seconds < 3600.0 {
        format!("{}m", (seconds / 60.0).round())
    } else if seconds < 86400.0 {
        format!("{}h", (seconds / 3600.0).round())
    } else {
        format!("{}d", (seconds / 86400.0).round())
    }
}

/// Year, month and day of a day count since 1970-01-01 (Howard Hinnant's civil_from_days).
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// Local time minus UTC, in ms (the clock's own zone).
fn local_offset_ms() -> i64 {
    use windows::Win32::System::SystemInformation::{GetLocalTime, GetSystemTime};
    // SAFETY: plain reads of the clock.
    let (l, u) = unsafe { (GetLocalTime(), GetSystemTime()) };
    let minutes = |t: &windows::Win32::Foundation::SYSTEMTIME| {
        // Days from the civil date (inverse of `civil`), then minutes.
        let (y, m, d) = (i64::from(t.wYear), i64::from(t.wMonth), i64::from(t.wDay));
        let y = if m <= 2 { y - 1 } else { y };
        let era = y.div_euclid(400);
        let yoe = y - era * 400;
        let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
        let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
        days * 1440 + i64::from(t.wHour) * 60 + i64::from(t.wMinute)
    };
    (minutes(&l) - minutes(&u)) * 60_000
}

/// `n.toLocaleString() + " " + word(s)` (en-US grouping).
fn plural(n: usize, word: &str) -> String {
    format!("{} {word}{}", panel::grouped(n), if n == 1 { "" } else { "s" })
}

fn describe(v: &View) -> String {
    let mut parts = Vec::new();
    if v.kind == Kind::Image {
        parts.push(format!("{} \u{d7} {}", v.width, v.height));
    } else if v.kind == Kind::Files {
        parts.push(plural(v.lines, "file"));
    }
    if v.kind == Kind::Text && v.lines > 1 {
        parts.push(plural(v.lines, "line"));
    }
    if v.kind == Kind::Text && (v.chars > 80 || v.lines > 1) {
        parts.push(plural(v.chars, "char"));
    }
    if v.kind == Kind::Text && v.rich {
        parts.push("rich".into());
    }
    // Where it came from, last: "3 lines · Google Chrome".
    if let Some(source) = &v.source {
        parts.push(source.to_string());
    }
    parts.join(" \u{b7} ")
}

/// RGBA pixels as a premultiplied BGRA Direct2D bitmap.
fn bitmap(dc: &ID2D1DeviceContext, w: u32, h: u32, mut bgra: Vec<u8>) -> Option<ID2D1Bitmap1> {
    for p in bgra.chunks_exact_mut(4) {
        let a = p[3] as u32;
        let (r, g, b) = (p[0] as u32, p[1] as u32, p[2] as u32);
        p[0] = (b * a / 255) as u8;
        p[1] = (g * a / 255) as u8;
        p[2] = (r * a / 255) as u8;
    }
    panel::make_bitmap(dc, w, h, &bgra)
}

impl ClipPanel {
    pub fn new(gfx: &Gfx) -> windows::core::Result<ClipPanel> {
        let dw = &gfx.dwrite;
        let mut icons = HashMap::new();
        for (k, d) in [("search", ICON_SEARCH), ("pause", ICON_PAUSE), ("play", super::card::ICON_PLAY), ("clear", ICON_CLEAR), ("text", ICON_TEXT), ("pin", ICON_PIN), ("del", ICON_DEL), ("clip", super::clip_tile::ICON_CLIP), ("file", ICON_FILE)] {
            icons.insert(k, gfx::svg_path(&gfx.factory, d)?);
        }
        let row_font = Font::new(dw, 12.0, 500.0, 15.0, false, 0.0)?;
        let clear_font = Font::new(dw, 11.0, 600.0, 15.0, false, 0.0)?;
        let ellipsis = unsafe { dw.CreateEllipsisTrimmingSign(&row_font.format) }.ok();
        Ok(ClipPanel {
            open: false,
            head: panel::part(-8.0, 0.97),
            list: panel::part(10.0, 0.98),
            empty: Empty::new(gfx)?,
            toast: panel::part(12.0, 0.96),
            rows: Vec::new(),
            gone: Vec::new(),
            field: SearchField::new(gfx, "Search clipboard")?,
            shell: panel::ShellIcons::default(),
            icons_asked: Vec::new(),
            icons_stale: true,
            size: std::cell::Cell::new((520.0, 232.0)),
            gone_h: 0.0,
            shown: false,
            focused_row: None,
            scroll: Scroll::new(),
            settings: None,
            confirm_clear: false,
            confirm_until: 0.0,
            clear_w: Prop::new(28.0),
            clear_label: Prop::new(0.0),
            clearable: Prop::new(0.0),
            paused_look: Prop::new(0.0),
            buttons: std::array::from_fn(|_| HeadButton::new()),
            toast_x_hover: Prop::new(0.0),
            toast_x_press: Prop::new(1.0),
            hot: None,
            pressed: None,
            toast_text: None,
            sub_font: Font::new(dw, 10.0, 400.0, 12.0, false, 0.0)?,
            meta_font: Font::new(dw, 10.0, 400.0, 12.0, true, 0.0)?,
            toast_font: Font::new(dw, 11.0, 400.0, 14.0, false, 0.0)?,
            clear_text: clear_font.layout(dw, "Clear all?")?,
            row_font,
            icons,
            thumbs: RefCell::new(HashMap::new()),
            preview: RefCell::new(None),
            preview_op: Prop::new(0.0),
            thumb_hot: std::cell::Cell::new(None),
            ellipsis,
            dwrite: gfx.dwrite.clone(),
        })
    }

    // ---------------------------------------------------------------- open / close (clipboard.js openPanel/closePanel)

    /// Shell icons the rows still need (each asked for once per opening); empty unless the rows changed.
    pub fn wanted_icons(&mut self) -> Vec<(String, std::path::PathBuf)> {
        if !std::mem::take(&mut self.icons_stale) {
            return Vec::new();
        }
        let mut wanted: Vec<(String, std::path::PathBuf)> = Vec::new();
        for row in &self.rows {
            if let (Some(key), Some(path)) = (&row.icon, &row.view.path)
                && !self.shell.has(key)
                && !self.icons_asked.contains(key)
                && !wanted.iter().any(|w| &w.0 == key)
            {
                wanted.push((key.clone(), std::path::PathBuf::from(&**path)));
            }
        }
        self.icons_asked.extend(wanted.iter().map(|w| w.0.clone()));
        wanted
    }

    pub fn set_icon(&mut self, icon: icons::Icon) {
        self.shell.insert(icon);
    }

    pub fn show(&mut self, now: f64) {
        // A new icons thread: ask again for whatever had not arrived.
        self.icons_asked.clear();
        self.icons_stale = true;
        self.open = true;
        self.shown = true;
        panel::part_in(&mut self.head, 150.0, now);
        panel::part_in(&mut self.list, 210.0, now);
        self.scroll.0.snap(0.0);
    }

    /// Hover left while the panel is open: its parts fade out at once (`[data-view=clip]:not([data-hover])`); the panel
    /// itself stays open until the 700 ms reset or the next hover.
    pub fn fade_out(&mut self, now: f64) {
        self.shown = false;
        panel::part_out(&mut self.head, -8.0, 0.97, now);
        panel::part_out(&mut self.list, 10.0, 0.98, now);
        self.empty.hide(now);
        panel::part_out(&mut self.toast, 12.0, 0.96, now);
    }

    /// Hides the panel. Rows are dropped later (`drop_rows`), so the next open replays the entrance.
    pub fn hide(&mut self, now: f64) {
        self.open = false;
        self.fade_out(now);
        self.field.reset();
        self.focused_row = None;
        self.disarm_clear(now);
        self.hot = None;
        self.pressed = None;
    }

    /// Releases the device bitmaps; thumbnails are read again from disk, the preview and icons are made again at paint.
    pub fn drop_gpu(&self) {
        if let Some(p) = self.preview.borrow_mut().as_mut() {
            p.1 = None;
        }
        for (id, slot) in self.thumbs.borrow_mut().iter_mut() {
            if slot.1.take().is_some() {
                slot.0 = Clipboard::thumb_rgba(*id);
            }
        }
        self.shell.drop_gpu();
    }

    pub fn drop_rows(&mut self) {
        if !self.open {
            self.rows.clear();
            self.gone.clear();
            self.thumbs.borrow_mut().clear();
        }
    }

    pub fn focus_search(&mut self, now: f64) {
        if self.open {
            self.focused_row = None;
            self.field.focus(now);
        }
    }

    fn disarm_clear(&mut self, now: f64) {
        self.confirm_clear = false;
        self.clear_w.set(28.0, t(300.0, Ease::EaseOut), now);
        self.clear_label.set(0.0, t(160.0, Ease::Ease), now);
    }

    /// Clear's two-step confirm expires after 2.8 s (main loop calls this when its timer fires).
    pub fn tick(&mut self, now: f64) -> bool {
        let mut changed = false;
        if self.confirm_clear && now >= self.confirm_until {
            self.disarm_clear(now);
            changed = true;
        }
        for row in &mut self.rows {
            if row.flash.is_some_and(|f| now >= f.1) {
                row.flash = None;
                relabel(&self.meta_font, &self.dwrite, row);
                changed = true;
            }
        }
        changed
    }

    /// Re-renders the "ago" labels (every 30 s while open).
    pub fn refresh_ages(&mut self) -> bool {
        let mut changed = false;
        for row in &mut self.rows {
            changed |= row.flash.is_none() && relabel(&self.meta_font, &self.dwrite, row);
        }
        changed
    }

    pub fn apply_settings(&mut self, settings: Settings, now: f64) {
        self.paused_look.set(if settings.paused { 1.0 } else { 0.0 }, t(160.0, Ease::Ease), now);
        self.clearable.set(if settings.empty { 0.0 } else { 1.0 }, t(160.0, Ease::Ease), now);
        // The last entry may go while Clear is armed (deleted by itself).
        if settings.empty && self.confirm_clear {
            self.disarm_clear(now);
        }
        self.settings = Some(settings);
        self.show_toast(now);
        self.update_empty(now);
    }

    fn show_toast(&mut self, now: f64) {
        let now_ms = crate::clipboard::now_ms();
        let text = self.settings.as_ref().and_then(|s| s.last_skip.as_ref()).filter(|skip| now_ms.saturating_sub(skip.ts) < 15 * 60 * 1000)
            .and_then(|skip| SKIP_TEXT.iter().find(|(k, _)| *k == skip.reason)).map(|(_, t)| *t);
        if let Some(text) = text
            && self.open
        {
            self.toast_text = self.toast_font.layout(&self.dwrite, text).ok();
        }
        if self.shown && text.is_some() {
            panel::part_in(&mut self.toast, 300.0, now);
        } else {
            panel::part_out(&mut self.toast, 12.0, 0.96, now);
        }
    }

    fn toast_shown(&self) -> bool {
        self.toast.0.target() > 0.0
    }

    // ---------------------------------------------------------------- list rendering (clipboard.js render)

    pub fn set_list(&mut self, list: Vec<View>, now: f64) {
        if self.gone.is_empty() {
            self.gone_h = 0.0;
        }
        self.gone_h = self.gone_h.max(self.content_h());
        let hovered_before = self.hovered_index();
        let before: HashMap<u64, f32> = self.rows.iter().map(|r| (r.view.id, self.row_y(r.index, now) + r.shift.get(now))).collect();
        let wanted: HashSet<u64> = list.iter().map(|v| v.id).collect();
        // Removed rows: pinned at their old spot, fading out under the others.
        let mut kept: HashMap<u64, Row> = HashMap::new();
        for row in self.rows.drain(..) {
            if wanted.contains(&row.view.id) {
                kept.insert(row.view.id, row);
            } else {
                let y = before.get(&row.view.id).copied().unwrap_or(0.0);
                self.gone.push(Gone { row, y, start: now });
            }
        }
        let mut enter_index = 0usize;
        let mut rows = Vec::with_capacity(list.len());
        for (index, view) in list.into_iter().enumerate() {
            let (mut row, fresh) = match kept.remove(&view.id) {
                Some(row) => (row, false),
                None => match self.make_row(&view) {
                    Some(row) => (row, true),
                    None => continue,
                },
            };
            self.update_row(&mut row, view);
            row.index = index;
            if fresh {
                row.enter = panel::row_enter(enter_index, now);
                enter_index += 1;
            } else if !row.enter.moving(now) && let Some(&old) = before.get(&row.view.id) {
                // FLIP: glide from the old spot (not while the row is still entering, like the `enter` class).
                let new_y = self.row_y(index, now) + row.shift.get(now); // measured with the running glide, like getBoundingClientRect
                let delta = old - new_y;
                if delta.abs() > 1.0 {
                    row.shift = Prop::new(delta);
                    row.shift.set(0.0, t(640.0, Ease::Bounce), now);
                }
            }
            rows.push(row);
        }
        self.rows = rows;
        self.icons_stale = true;
        let max = self.max_scroll();
        if self.scroll.0.target() > max {
            self.scroll.0.snap(max);
        }
        self.update_empty(now);
        // A row the list re-inserts loses :hover until the pointer moves again (as in Chromium).
        if hovered_before.is_some() && self.hovered_index() != hovered_before {
            self.set_pointer(None, self.pressed, now);
        }
    }

    fn hovered_index(&self) -> Option<usize> {
        match self.hot {
            Some(Hot::Row(id) | Hot::Pin(id) | Hot::Del(id)) => self.rows.iter().position(|r| r.view.id == id),
            _ => None,
        }
    }

    fn make_row(&self, view: &View) -> Option<Row> {
        let meta = self.meta_font.layout(&self.dwrite, &ago(view.ts)).ok()?;
        let text = self.row_text(view)?;
        Some(Row {
            view: view.clone(),
            text,
            sub: None,
            meta,
            index: 0,
            shift: Prop::new(0.0),
            enter: Prop::new(1.0),
            hover_bg: Prop::new(0.0),
            press: Prop::new(1.0),
            actions: Prop::new(0.0),
            flash: None,
            pin_hover: Prop::new(0.0),
            del_hover: Prop::new(0.0),
            icon: view.path.as_deref().map(|p| icons::key(std::path::Path::new(p), false)),
        })
    }

    fn row_text(&self, view: &View) -> Option<Text> {
        let label = if view.kind == Kind::Image { "Image".to_owned() } else { view.preview.clone() };
        let text = self.row_font.layout(&self.dwrite, &label).ok()?;
        panel::trim(&text, self.body_width(), self.ellipsis.as_ref());
        Some(text)
    }

    fn update_row(&mut self, row: &mut Row, view: View) {
        if view.preview != row.view.preview || view.kind != row.view.kind || row.sub.is_none() {
            if let Some(text) = self.row_text(&view) {
                row.text = text;
            }
            let sub = describe(&view);
            row.sub = if sub.is_empty() {
                None
            } else {
                self.sub_font.layout(&self.dwrite, &sub).ok().inspect(|t| panel::trim(t, self.body_width(), self.ellipsis.as_ref()))
            };
        }
        if view.kind == Kind::Image && !self.thumbs.borrow().contains_key(&view.id) {
            self.thumbs.borrow_mut().insert(view.id, (Clipboard::thumb_rgba(view.id), None));
        }
        row.view = view;
        if row.flash.is_none() {
            relabel(&self.meta_font, &self.dwrite, row);
        }
    }

    fn update_empty(&mut self, now: f64) {
        let empty = self.shown && self.rows.is_empty();
        let (title, sub): (&str, String) = if !self.field.query.is_empty() {
            ("No matches", format!("Nothing in your history matches \u{201c}{}\u{201d}.", self.field.query))
        } else if self.settings.as_ref().is_some_and(|s| s.paused) {
            ("Monitoring is paused", "Resume to start collecting what you copy.".into())
        } else {
            ("Nothing copied yet", "Text and images you copy will show up here.".into())
        };
        if empty {
            self.empty.show(&self.dwrite, title, &sub, now);
        } else {
            self.empty.hide(now);
        }
    }

    pub fn flash(&mut self, id: u64, ok: bool, now: f64) {
        if let Some(row) = self.rows.iter_mut().find(|r| r.view.id == id) {
            row.flash = Some((!ok, now + 1100.0));
            if let Ok(meta) = self.meta_font.layout(&self.dwrite, if ok { "Copied" } else { "Failed" }) {
                row.meta = meta;
            }
        }
    }

    // ---------------------------------------------------------------- geometry

    /// Room the toast takes under the list.
    fn toast_h(&self) -> f32 {
        if self.toast_shown() { 44.0 } else { 0.0 }
    }
    fn list_inner_h(&self) -> f32 {
        self.list().h - self.toast_h()
    }
    fn content_h(&self) -> f32 {
        let n = self.rows.len() as f32;
        let h = if n == 0.0 { 0.0 } else { n * ROW_H + (n - 1.0) * ROW_GAP };
        if self.gone.is_empty() { h } else { h.max(self.gone_h) }
    }
    fn list(&self) -> Rect {
        let (w, h) = self.size.get();
        Rect::new(panel::EDGE, 47.0, (w - 2.0 * panel::EDGE).max(0.0), (h - 47.0 - panel::BOTTOM).max(0.0))
    }
    fn max_scroll(&self) -> f32 {
        (self.bar_total() - self.list().h).max(0.0)
    }
    fn overflows(&self) -> bool {
        self.bar_total() > self.list().h
    }
    /// The classic 6 px scrollbar takes layout width when the list overflows.
    fn row_w(&self) -> f32 {
        self.list().w - if self.overflows() { panel::BAR_SPACE } else { 0.0 }
    }
    fn body_width(&self) -> f32 {
        // border 1 + padding 7 + lead 26 + gap 10 ... gap 10 + meta 46 + padding 8 + border 1
        (self.row_w() - 1.0 - 7.0 - 26.0 - 10.0 - 10.0 - 46.0 - 8.0 - 1.0).max(10.0)
    }
    fn row_y(&self, index: usize, now: f64) -> f32 {
        self.list().y + index as f32 * (ROW_H + ROW_GAP) - self.scroll.0.get(now)
    }
    fn head_layout(&self, now: f64) -> [Rect; 4] {
        let cw = self.clear_w.get(now);
        let total = self.size.get().0 - 2.0 * panel::EDGE;
        let search_w = total - 28.0 - 8.0 - 8.0 - 28.0 - 8.0 - cw;
        let x = panel::EDGE;
        let y = HEAD_Y + 1.0;
        [
            Rect::new(x, y, 28.0, 28.0),
            Rect::new(x + 36.0, y, search_w, 28.0),
            Rect::new(x + 36.0 + search_w + 8.0, y, 28.0, 28.0),
            Rect::new(x + 36.0 + search_w + 44.0, y, cw, 28.0),
        ]
    }
    fn row_rect(&self, row: &Row, now: f64) -> Rect {
        Rect::new(self.list().x, self.row_y(row.index, now) + row.shift.get(now), self.row_w(), ROW_H)
    }
    fn action_rects(r: Rect) -> (Rect, Rect) {
        let y = r.y + (r.h - 24.0) / 2.0;
        (Rect::new(r.x + r.w - 6.0 - 24.0 - 3.0 - 24.0, y, 24.0, 24.0), Rect::new(r.x + r.w - 6.0 - 24.0, y, 24.0, 24.0))
    }
    /// Trace fields (window DIPs, transformed bounds, effective opacity): chead, clist, cempty,
    /// ctoast and one `r<id>` per row (leaving rows included).
    pub fn record(&self, island: Rect, now: f64) -> String {
        self.size.set((island.w, island.h));
        let o = translate(island.x, island.y);
        let field = |name: &str, r: Rect, m: Matrix3x2, op: f32| {
            let m = mul(m, o);
            let xs = [r.x, r.x + r.w].map(|x| [r.y, r.y + r.h].map(|y| (x * m.M11 + y * m.M21 + m.M31, x * m.M12 + y * m.M22 + m.M32)));
            let pts = xs.concat();
            let (x0, x1) = pts.iter().fold((f32::MAX, f32::MIN), |a, p| (a.0.min(p.0), a.1.max(p.0)));
            let (y0, y1) = pts.iter().fold((f32::MAX, f32::MIN), |a, p| (a.0.min(p.1), a.1.max(p.1)));
            format!("\"{name}\":[{x0:.2},{y0:.2},{:.2},{:.2},{op:.3}]", x1 - x0, y1 - y0)
        };
        let head_box = panel::head_box(self.size.get().0);
        let hm = panel::part_matrix(&self.head, head_box, now);
        let lm = panel::part_matrix(&self.list, self.list(), now);
        let lop = self.list.0.get(now);
        let tr = self.toast_rect();
        let tm = panel::part_matrix(&self.toast, tr, now);
        let mut out = vec![
            field("chead", head_box, hm, self.head.0.get(now)),
            field("clist", self.list(), lm, lop),
            field("cempty", self.list(), self.empty.matrix(self.list(), now), self.empty.op.get(now)),
            field("ctoast", tr, tm, self.toast.0.get(now)),
        ];
        for g in &self.gone {
            let e = Ease::EaseOut.apply(((now - g.start) / 200.0).clamp(0.0, 1.0) as f32);
            let r = Rect::new(self.list().x, g.y, self.row_w(), ROW_H);
            out.push(field(&format!("r{}", g.row.view.id), r, mul(scale_at(1.0 - 0.04 * e, 1.0 - 0.04 * e, r.x + r.w / 2.0, r.y + r.h / 2.0), lm), lop * (1.0 - e)));
        }
        for row in &self.rows {
            let r = self.row_rect(row, now);
            let e = row.enter.get(now);
            let m = panel::row_matrix(r, row.press.get(now), e, lm);
            out.push(field(&format!("r{}", row.view.id), r, m, lop * e.clamp(0.0, 1.0)));
        }
        out.join(",")
    }

    fn toast_rect(&self) -> Rect {
        // padding 6 + max(text line 14, close button 22) + 6, plus the 1 px borders; level with the list's bottom.
        let h = 36.0;
        let (w, ih) = self.size.get();
        Rect::new(panel::EDGE, ih - panel::BOTTOM - h, w - 2.0 * panel::EDGE, h)
    }

    /// The panel's element under (x, y), island-relative.
    pub fn hit(&self, x: f32, y: f32, now: f64) -> Option<Hot> {
        self.thumb_hot.set(None);
        if !self.open {
            return None;
        }
        let [back, search, pause, clear] = self.head_layout(now);
        if back.contains(x, y) {
            return Some(Hot::Back);
        }
        if search.contains(x, y) {
            return Some(Hot::Search);
        }
        if pause.contains(x, y) {
            return Some(Hot::Pause);
        }
        if clear.contains(x, y) && self.settings.as_ref().is_some_and(|s| !s.empty) {
            return Some(Hot::Clear);
        }
        if self.toast_shown() {
            let t = self.toast_rect();
            if t.contains(x, y) {
                let xr = Rect::new(t.x + t.w - 6.0 - 22.0, t.y + (t.h - 22.0) / 2.0, 22.0, 22.0);
                return xr.contains(x, y).then_some(Hot::ToastX);
            }
        }
        if !Rect::new(self.list().x, self.list().y, self.list().w, self.list_inner_h()).contains(x, y) {
            return None;
        }
        for row in &self.rows {
            let r = self.row_rect(row, now);
            if r.contains(x, y) {
                let (pin, del) = ClipPanel::action_rects(r);
                if pin.contains(x, y) {
                    return Some(Hot::Pin(row.view.id));
                }
                if del.contains(x, y) {
                    return Some(Hot::Del(row.view.id));
                }
                if row.view.kind == Kind::Image && panel::lead_rect(r).contains(x, y) {
                    self.thumb_hot.set(Some(row.view.id));
                }
                return Some(Hot::Row(row.view.id));
            }
        }
        None
    }

    pub fn set_pointer(&mut self, hot: Option<Hot>, pressed: Option<Hot>, now: f64) {
        self.hot = hot;
        self.pressed = pressed;
        for (button, me) in self.buttons.iter_mut().zip([Hot::Back, Hot::Pause, Hot::Clear]) {
            let h = hot == Some(me);
            button.pointer(h, h && pressed == Some(me), now);
        }
        self.toast_x_hover.set(if hot == Some(Hot::ToastX) { 1.0 } else { 0.0 }, t(160.0, Ease::Ease), now);
        let down = hot == Some(Hot::ToastX) && pressed == hot;
        self.toast_x_press.set(if down { panel::PRESS } else { 1.0 }, super::anim::control_scale(down), now);
        // Hovering an image's thumbnail (not the rest of its row) shows it larger; another thumbnail swaps it in place.
        let image = match hot {
            Some(Hot::Row(id)) if self.thumb_hot.get() == Some(id) => Some(id),
            _ => None,
        };
        if let Some(id) = image {
            if self.preview.borrow().as_ref().map(|p| p.0) != Some(id) {
                *self.preview.borrow_mut() = Some((id, None));
            }
            self.preview_op.set(1.0, t(160.0, Ease::Ease), now);
        } else {
            self.preview_op.set(0.0, t(120.0, Ease::Ease), now);
        }
        let focused = self.focused_row;
        for row in &mut self.rows {
            let id = row.view.id;
            let over = matches!(hot, Some(Hot::Row(i) | Hot::Pin(i) | Hot::Del(i)) if i == id);
            let shown = over || focused == Some(id);
            row.hover_bg.set(if shown { 1.0 } else { 0.0 }, t(160.0, Ease::Ease), now);
            let down = over && matches!(pressed, Some(Hot::Row(i) | Hot::Pin(i) | Hot::Del(i)) if i == id);
            row.press.set(if down { 0.985 } else { 1.0 }, super::anim::control_scale(down), now);
            row.actions.set(if shown { 1.0 } else { 0.0 }, t(140.0, Ease::Ease), now);
            row.pin_hover.set(if hot == Some(Hot::Pin(id)) { 1.0 } else { 0.0 }, t(160.0, Ease::Ease), now);
            row.del_hover.set(if hot == Some(Hot::Del(id)) { 1.0 } else { 0.0 }, t(160.0, Ease::Ease), now);
        }
    }

    // ---------------------------------------------------------------- input

    /// A click that went down and up on the same element.
    pub fn click(&mut self, hot: Hot, x: f32, now: f64) -> Option<Action> {
        match hot {
            Hot::Back => Some(Action::Close),
            Hot::Search => {
                self.focus_search(now);
                let [_, search, _, _] = self.head_layout(now);
                self.field.click(x, search);
                None
            }
            Hot::Pause => {
                let paused = self.settings.as_ref().is_some_and(|s| s.paused);
                Some(Action::SetPaused(!paused))
            }
            Hot::Clear => {
                if !self.confirm_clear {
                    self.confirm_clear = true;
                    self.confirm_until = now + 2800.0;
                    self.clear_w.set(92.0, t(300.0, Ease::EaseOut), now);
                    self.clear_label.set(1.0, t(160.0, Ease::Ease), now);
                    None
                } else {
                    self.disarm_clear(now);
                    Some(Action::Clear)
                }
            }
            Hot::ToastX => Some(Action::DismissSkip),
            Hot::Row(id) => Some(Action::Copy(id)),
            Hot::Pin(id) => self.rows.iter().find(|r| r.view.id == id).map(|r| Action::Pin(id, !r.view.pinned)),
            Hot::Del(id) => Some(Action::Delete(id)),
        }
    }

    /// The next clear-confirm or "Copied" flash deadline.
    pub fn clear_timer_due(&self) -> Option<f64> {
        let flashes = self.rows.iter().filter_map(|r| r.flash.map(|f| f.1));
        self.confirm_clear.then_some(self.confirm_until).into_iter().chain(flashes).reduce(f64::min)
    }

    /// Typed text (WM_CHAR) while the search box is focused.
    pub fn type_char(&mut self, c: char, now: f64) -> Option<Action> {
        self.field.type_char(c, now).then_some(Action::Query(110.0))
    }

    pub fn paste(&mut self, text: &str, now: f64) -> Option<Action> {
        self.field.paste(text, now).then_some(Action::Query(110.0))
    }

    /// Keys (clipboard.js keydown + text editing). Returns an action for the app.
    pub fn key(&mut self, vk: u16, ctrl: bool, now: f64) -> Option<Action> {
        use windows::Win32::UI::Input::KeyboardAndMouse::*;
        let ids: Vec<u64> = self.rows.iter().map(|r| r.view.id).collect();
        self.field.epoch = now;
        match VIRTUAL_KEY(vk) {
            VK_ESCAPE => {
                if !self.field.query.is_empty() {
                    self.field.clear();
                    return Some(Action::Query(0.0));
                }
                Some(Action::Close)
            }
            VK_DOWN => {
                let next = match self.focused_row {
                    Some(id) => ids.iter().position(|&i| i == id).and_then(|p| ids.get(p + 1)).copied().or(Some(id)),
                    None => ids.first().copied(),
                };
                if next.is_some() {
                    self.focused_row = next;
                    self.field.blur(now);
                    self.scroll_into_view(now);
                }
                self.set_pointer(self.hot, self.pressed, now);
                None
            }
            VK_UP => {
                match self.focused_row.and_then(|id| ids.iter().position(|&i| i == id)) {
                    Some(0) | None => {
                        self.focused_row = None;
                        self.focus_search(now);
                    }
                    Some(p) => {
                        self.focused_row = Some(ids[p - 1]);
                        self.scroll_into_view(now);
                    }
                }
                self.set_pointer(self.hot, self.pressed, now);
                None
            }
            VK_RETURN => self.focused_row.map(Action::Copy),
            VK_DELETE if self.focused_row.is_some() => {
                let id = self.focused_row?;
                let p = ids.iter().position(|&i| i == id)?;
                self.focused_row = ids.get(p + 1).or_else(|| p.checked_sub(1).and_then(|q| ids.get(q))).copied();
                Some(Action::Delete(id))
            }
            _ => self.field.key(vk, ctrl).then_some(Action::Query(110.0)),
        }
    }

    fn scroll_into_view(&mut self, now: f64) {
        let Some(index) = self.focused_row.and_then(|id| self.rows.iter().find(|r| r.view.id == id)).map(|r| r.index) else { return };
        let (view_h, max) = (self.list_inner_h(), self.max_scroll());
        self.scroll.show_row(index, view_h, max, now);
    }

    fn bar_total(&self) -> f32 {
        self.content_h() + self.toast_h()
    }
    /// A press on the scrollbar: takes it and starts dragging.
    pub fn bar_grab(&mut self, x: f32, y: f32, now: f64) -> bool {
        let (list, total, max) = (self.list(), self.bar_total(), self.max_scroll());
        self.overflows() && self.scroll.grab(list, total, max, x, y, now)
    }
    pub fn bar_drag(&mut self, y: f32) {
        let (list, total, max) = (self.list(), self.bar_total(), self.max_scroll());
        self.scroll.drag(list, total, max, y);
    }

    /// Mouse wheel over the list only (`.clip-list` is the scroller).
    pub fn wheel(&mut self, x: f32, y: f32, delta: i16, now: f64) {
        if !self.list().contains(x, y) {
            return;
        }
        let max = self.max_scroll();
        self.scroll.wheel(delta, max, now);
    }

    // ---------------------------------------------------------------- frames

    pub fn animating(&self, now: f64) -> bool {
        [&self.head, &self.list, &self.toast].iter().any(|p| panel::part_moving(p, now))
            || self.empty.moving(now)
            || self.scroll.0.moving(now)
            || self.clear_w.moving(now)
            || self.clear_label.moving(now)
            || self.clearable.moving(now)
            || self.paused_look.moving(now)
            || self.field.moving(now)
            || self.toast_x_hover.moving(now)
            || self.toast_x_press.moving(now)
            || self.preview_op.moving(now)
            || self.buttons.iter().any(|b| b.moving(now))
            || self.rows.iter().any(|r| {
                r.shift.moving(now) || r.enter.moving(now) || r.hover_bg.moving(now) || r.press.moving(now) || r.actions.moving(now) || r.pin_hover.moving(now) || r.del_hover.moving(now)
            })
            || self.gone.iter().any(|g| now < g.start + 200.0)
    }

    /// The caret blinks (Windows caret blink time) while the search box has focus; returns when it next toggles.
    pub fn caret_due(&self, now: f64, blink: f64) -> Option<f64> {
        self.field.caret_due(now, blink).filter(|_| self.open)
    }

    pub fn search_rect(&self, island: Rect, now: f64) -> Rect {
        self.size.set((island.w, island.h));
        let [_, s, _, _] = self.head_layout(now);
        Rect::new(island.x + s.x, island.y + s.y, s.w, s.h)
    }

    pub fn visible(&self, now: f64) -> bool {
        self.open || self.head.0.get(now) > 0.0 || self.list.0.get(now) > 0.0 || self.empty.op.get(now) > 0.0 || self.toast.0.get(now) > 0.0
    }

    pub fn reap(&mut self, now: f64) {
        let before = self.gone.len();
        self.gone.retain(|g| now < g.start + 200.0);
        if self.gone.len() != before {
            // Drop thumbnails (RGBA + GPU bitmap) of reaped rows that did not come back.
            let live: HashSet<u64> = self.rows.iter().map(|r| r.view.id).chain(self.gone.iter().map(|g| g.row.view.id)).collect();
            self.thumbs.borrow_mut().retain(|id, _| live.contains(id));
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn paint(&self, dc: &ID2D1DeviceContext, brush: &ID2D1SolidColorBrush, base: Matrix3x2, island: Rect, accent: [f32; 3], round: &ID2D1StrokeStyle, now: f64, blink: f64) {
        self.size.set((island.w, island.h));
        if !self.visible(now) {
            return;
        }
        let p = Painter { dc, brush, round, origin: translate(island.x, island.y), base, accent: Some(accent) };

        // Header.
        let hop = self.head.0.get(now);
        if hop > 0.0 {
            let [back, search, pause, clear] = self.head_layout(now);
            let head_box = panel::head_box(self.size.get().0);
            let hm = panel::part_matrix(&self.head, head_box, now);
            let [back_button, pause_button, clear_button] = &self.buttons;
            panel::paint_back(&p, back_button, back, hm, hop, now);
            self.field.paint(&p, search, hm, hop, accent, &self.icons["search"], 0.0, now, blink);
            // Pause / resume: accent look while paused.
            let paused = self.paused_look.get(now);
            let pfill = if paused > 0.0 { blend(white(0.025 + 0.1 * pause_button.hover(now)), mix(accent, 0.16), paused, hop) } else { white(0.0) };
            let m = pause_button.paint(&p, pause, hm, hop, pfill, now);
            let color = blend(rgb(gfx::T2, 1.0), mix(accent, 1.0), paused, hop);
            let glyph = if paused < 0.5 { "pause" } else { "play" };
            p.icon(&self.icons[glyph], pause.x + 7.0, pause.y + 7.0, 14.0, m, color, false);
            // Clear (two-step), faint with nothing to clear (as in the calculator's history).
            let cl = self.clear_label.get(now);
            let cop = hop * (0.4 + 0.6 * self.clearable.get(now));
            panel::paint_clear(&p, clear_button, clear, hm, cop, cl, &self.icons["clear"], &self.clear_text, now);
        }

        // List.
        let lop = self.list.0.get(now);
        if lop > 0.0 && (!self.rows.is_empty() || !self.gone.is_empty()) {
            let lm = panel::part_matrix(&self.list, self.list(), now);
            p.with(lm);
            p.push_clip(self.list(), D2D1_ANTIALIAS_MODE_ALIASED);
            // Leaving rows first (under the others).
            for g in &self.gone {
                let k = ((now - g.start) / 200.0).clamp(0.0, 1.0) as f32;
                let e = Ease::EaseOut.apply(k);
                let r = Rect::new(self.list().x, g.y, self.row_w(), ROW_H);
                self.paint_row(&p, &g.row, r, mul(scale_at(1.0 - 0.04 * e, 1.0 - 0.04 * e, r.x + r.w / 2.0, r.y + r.h / 2.0), lm), lop * (1.0 - e), accent, now);
            }
            for row in &self.rows {
                let r = self.row_rect(row, now);
                if r.y > self.list().y + self.list().h || r.y + r.h < self.list().y {
                    continue;
                }
                let e = row.enter.get(now);
                let m = panel::row_matrix(r, row.press.get(now), e, lm);
                self.paint_row(&p, row, r, m, lop * e.clamp(0.0, 1.0), accent, now);
            }
            // Scrollbar (6 px, thumb rgba(255,255,255,.18) radius 3).
            if self.overflows() {
                self.scroll.paint_bar(&p, self.list(), self.bar_total(), self.max_scroll(), lm, lop, now);
            }
            p.with(lm);
            p.pop_clip();
            self.paint_preview(&p, lm, lop, now);
        }

        // Empty state.
        self.empty.paint(&p, self.list(), &self.icons["clip"], now);

        // Toast.
        let top = self.toast.0.get(now);
        if top > 0.0
            && let Some(text) = &self.toast_text
        {
            let r = self.toast_rect();
            let tm = panel::part_matrix(&self.toast, r, now);
            p.with(tm);
            p.smooth(r, super::card::RADIUS, gfx::color(22.0 / 255.0, 22.0 / 255.0, 26.0 / 255.0, 0.96 * top));
            p.set(rgb(gfx::T2, top));
            text.draw(dc, brush, r.x + 12.0, r.y + (r.h - 14.0) / 2.0);
            let x = Rect::new(r.x + r.w - 6.0 - 22.0, r.y + (r.h - 22.0) / 2.0, 22.0, 22.0);
            let hv = self.toast_x_hover.get(now);
            let k = self.toast_x_press.get(now);
            let xm = mul(mul(scale_at(k, k, x.x + 11.0, x.y + 11.0), translate(0.0, -hv.round() * gfx::foreground_pixel())), tm);
            if hv > 0.0 {
                p.with(xm);
                p.set(white(0.14 * hv * top));
                let e = D2D1_ELLIPSE { point: d2d(gfx::Pt { x: x.x + 11.0, y: x.y + 11.0 }), radiusX: 11.0, radiusY: 11.0 };
                unsafe { dc.FillEllipse(&e, brush) };
            }
            p.icon(&self.icons["del"], x.x + 5.5, x.y + 5.5, 11.0, xm, rgb(gfx::T2, top), false);
        }
        p.reset();
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_row(&self, p: &Painter, row: &Row, r: Rect, m: Matrix3x2, op: f32, accent: [f32; 3], now: f64) {
        if op <= 0.0 {
            return;
        }
        let (dc, brush) = (p.dc, p.brush);
        let hover = row.hover_bg.get(now);
        let copied = row.flash.is_some_and(|f| !f.0);
        let failed = row.flash.is_some_and(|f| f.0);
        unsafe {
            p.with(m);
            let fill = if copied {
                mix(accent, 0.16 * op)
            } else if failed {
                gfx::color(1.0, 90.0 / 255.0, 90.0 / 255.0, 0.16 * op)
            } else {
                panel::row_fill(hover, op)
            };
            let lead = panel::row_chrome(p, r, fill);
            if row.view.pinned {
                p.set(mix(accent, op));
                dc.FillRoundedRectangle(&gfx::rounded(r.x, r.y + 11.0, 2.0, r.h - 22.0, 1.0, 1.0), brush);
            }
            panel::lead_box(p, lead, op);
            if row.view.kind == Kind::Image {
                if let Some((bitmap, bb)) = self.thumb(dc, row.view.id) {
                    let size = bitmap.GetPixelSize();
                    // object-fit: cover inside the rounded lead.
                    let s = (26.0 / size.width as f32).max(26.0 / size.height as f32);
                    let (w, h) = (size.width as f32 * s, size.height as f32 * s);
                    bb.SetOpacity(op);
                    bb.SetTransform(&d2d(mul(scale_at(s, s, 0.0, 0.0), translate(lead.x + (26.0 - w) / 2.0, lead.y + (26.0 - h) / 2.0))));
                    dc.FillRoundedRectangle(&gfx::rounded(lead.x, lead.y, lead.w, lead.h, 5.0, 5.0), &bb);
                }
            } else if row.icon.as_deref().is_some_and(|key| {
                p.with(m);
                self.shell.paint(p, key, lead, op)
            }) {
                // Copied files: the shell's icon, as in file search.
            } else {
                let s = 14.0 / 24.0;
                p.with(mul(mul(scale_at(s, s, 0.0, 0.0), translate(lead.x + 6.0, lead.y + 6.0)), m));
                p.set(rgb(gfx::T2, op));
                dc.DrawGeometry(&self.icons[if row.view.kind == Kind::Files { "file" } else { "text" }], brush, if row.view.kind == Kind::Files { 1.5 } else { 2.0 }, p.round);
                p.with(m);
            }
            panel::row_body(p, r, lead, &row.text, row.sub.as_ref(), op);
            // Meta (fades out on hover, accent when copied).
            let actions = row.actions.get(now);
            let mop = op * (1.0 - actions);
            if mop > 0.0 {
                let color = if copied { mix(accent, mop) } else { rgb(gfx::T3, mop) };
                p.set(color);
                row.meta.draw(dc, brush, r.x + r.w - 1.0 - 8.0 - row.meta.width, r.y + (r.h - 12.0) / 2.0);
            }
            // Hover actions: pin + delete.
            if actions > 0.0 {
                let (pin, del) = ClipPanel::action_rects(r);
                let s = 0.85 + 0.15 * actions;
                let am = mul(scale_at(s, s, (pin.x + del.x + del.w) / 2.0, pin.y + 12.0), m);
                // Like every round button: hovered, up one whole pixel; pressed, the shared press (riding the row's own
                // press, so it needs no state of its own). Never bigger.
                let px = gfx::foreground_pixel();
                let down = |hot: Hot| self.pressed == Some(hot) && self.hot == Some(hot);
                let k = 1.0 - (1.0 - row.press.get(now)) / 0.015 * (1.0 - panel::PRESS);
                for (b, which, hv, hot) in [(pin, "pin", row.pin_hover.get(now), Hot::Pin(row.view.id)), (del, "del", row.del_hover.get(now), Hot::Del(row.view.id))] {
                    let sc = if down(hot) { k } else { 1.0 };
                    let bm = mul(mul(scale_at(sc, sc, b.x + 12.0, b.y + 12.0), translate(0.0, -hv.round() * px)), am);
                    p.with(bm);
                    let fill = if which == "del" { blend(white(0.1), gfx::color(1.0, 90.0 / 255.0, 90.0 / 255.0, 0.28), hv, 1.0) } else { white(0.1 + 0.12 * hv) };
                    p.set(gfx::color(fill.r, fill.g, fill.b, fill.a * op * actions));
                    let e = D2D1_ELLIPSE { point: d2d(gfx::Pt { x: b.x + 12.0, y: b.y + 12.0 }), radiusX: 12.0, radiusY: 12.0 };
                    dc.FillEllipse(&e, brush);
                    let color = if which == "pin" && row.view.pinned { mix(accent, 1.0) } else if which == "del" { blend(rgb(gfx::T2, 1.0), rgb(0xffb4b4, 1.0), hv, 1.0) } else { rgb(gfx::T2, 1.0) };
                    let s = 12.0 / 24.0;
                    p.with(mul(mul(scale_at(s, s, 0.0, 0.0), translate(b.x + 6.0, b.y + 6.0)), bm));
                    p.set(gfx::color(color.r, color.g, color.b, op * actions));
                    let g = &self.icons[which];
                    if which == "pin" && row.view.pinned {
                        dc.FillGeometry(g, brush, None);
                    }
                    dc.DrawGeometry(g, brush, 2.0, p.round);
                }
            }
        }
    }

    /// A thumbnail and its brush, made once.
    fn thumb(&self, dc: &ID2D1DeviceContext, id: u64) -> Option<(ID2D1Bitmap1, ID2D1BitmapBrush1)> {
        let mut thumbs = self.thumbs.borrow_mut();
        let slot = thumbs.get_mut(&id)?;
        if slot.1.is_none()
            && let Some((w, h, rgba)) = slot.0.take()
        {
            slot.1 = bitmap(dc, w, h, rgba).and_then(|b| unsafe { dc.CreateBitmapBrush(&b, Some(&panel::sampling()), None) }.ok().map(|brush| (b, brush)));
        }
        slot.1.clone()
    }

    /// The hovered image, larger, floating beside its row (above it in the list's lower half), fitted in 200 x 130.
    fn paint_preview(&self, p: &Painter, lm: Matrix3x2, lop: f32, now: f64) {
        let op = self.preview_op.get(now) * lop;
        let Some(id) = self.preview.borrow().as_ref().map(|s| s.0) else { return };
        let Some(row) = self.rows.iter().find(|r| r.view.id == id) else { return };
        if op <= 0.0 {
            return;
        }
        let image = {
            let mut slot = self.preview.borrow_mut();
            let slot = slot.as_mut().unwrap();
            if slot.1.is_none() {
                slot.1 = Clipboard::preview_rgba(id).and_then(|(w, h, rgba)| bitmap(p.dc, w, h, rgba));
            }
            slot.1.clone()
        };
        let Some(image) = image else { return };
        let size = unsafe { image.GetPixelSize() };
        let s = (200.0 / size.width as f32).min(130.0 / size.height as f32).min(1.0);
        let (w, h) = (size.width as f32 * s, size.height as f32 * s);
        let (list, r) = (self.list(), self.row_rect(row, now));
        let below = r.y + r.h / 2.0 < list.y + list.h / 2.0;
        let y = if below { r.y + r.h + 6.0 } else { r.y - 6.0 - h };
        let y = y.clamp(list.y - 40.0, list.y + list.h + 8.0 - h);
        let x = r.x + 44.0;
        let card = Rect::new(x - 5.0, y - 5.0, w + 10.0, h + 10.0);
        p.with(lm);
        // A small dark mat with the cards' rim, so the image reads against any row behind it.
        p.rounded(card, 10.0, rgb(0x0e0e10, 0.94 * op), white(super::card::RIM_HOVER * op));
        let bp = D2D1_BRUSH_PROPERTIES { opacity: op, transform: d2d(mul(scale_at(s, s, 0.0, 0.0), translate(x, y))) };
        unsafe {
            if let Ok(bb) = p.dc.CreateBitmapBrush(&image, Some(&panel::sampling()), Some(&bp)) {
                p.dc.FillRoundedRectangle(&gfx::rounded(x, y, w, h, 6.0, 6.0), &bb);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ages_turn_into_dates() {
        let day = 86_400_000u64;
        // 2025-03-04 12:00 UTC as "now".
        let now = 1_741_089_600_000u64;
        assert_eq!(ago_at(now - 30_000, now, 0), "now");
        assert_eq!(ago_at(now - 3 * day, now, 0), "3d");
        assert_eq!(ago_at(now - 10 * day, now, 0), "Feb 22");
        assert_eq!(ago_at(now - 70 * day, now, 0), "Dec 24, 2024");
        assert_eq!(ago_at(0, now, 0), "Jan 1, 1970");
        // The local day, not UTC's: 23:30 UTC on Feb 21 is already Feb 22 at UTC+1.
        assert_eq!(ago_at(1_740_180_600_000, now, 3_600_000), "Feb 22");
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(19_000), (2022, 1, 08));
    }

    #[test]
    fn labels() {
        assert_eq!(plural(1, "line"), "1 line");
        assert_eq!(plural(1234, "char"), "1,234 chars");
        assert_eq!(plural(1234567, "char"), "1,234,567 chars");
        let v = View { id: 1, kind: Kind::Text, preview: "x".into(), chars: 120, lines: 3, pinned: false, ts: 0, width: 0, height: 0, rich: true, source: None, path: None };
        assert_eq!(describe(&v), "3 lines \u{b7} 120 chars \u{b7} rich");
        let img = View { kind: Kind::Image, width: 64, height: 32, ..v };
        assert_eq!(describe(&img), "64 \u{d7} 32");
    }
}

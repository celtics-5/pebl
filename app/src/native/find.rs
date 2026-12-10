//! The file search panel: a view inside the open island, built from the shared panel pieces. A header (back, search box,
//! the indexing count while the first pass runs), up to 25 rows (icon, name, folder) and the empty states. Keys: Up/Down
//! select, Enter opens, Ctrl+Enter shows it in Explorer, Esc closes. Everything shown comes from the search engine.

use super::anim::{Ease, Prop, t};
use super::gfx::{self, Font, Gfx, Matrix3x2, Rect, Text, mul, rgb, translate};
use super::panel::{self, Empty, HEAD_Y, HeadButton, ICON_SEARCH, Painter, Part, ROW_GAP, ROW_H, Scroll, SearchField, mix};
use crate::search::{Row as Match, Status, mode::Mode, win::icons};
use std::path::PathBuf;
use windows::Win32::Graphics::{
    Direct2D::*,
    DirectWrite::*,
};

const ICON_FILE: &str = "M7 3h7l5 5v12a1 1 0 0 1-1 1H7a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1ZM14 3v5h5";
const ICON_FOLDER: &str = "M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2Z";
/// Shell icons are drawn this wide (`panel::ShellIcons`).
pub const ICON_DIPS: f32 = panel::SHELL_ICON_DIPS;

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Close,
    /// The text changed.
    Query(String),
    Open(PathBuf),
    Reveal(PathBuf),
    /// "Turn on" Full Drive (saved as the choice, not yet allowed this session).
    EnableDrive,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hot {
    Back,
    Search,
    /// The "Turn on" note in the search box.
    Drive,
    Row(usize),
}

struct Row {
    hit: Match,
    icon: String,
    name: Text,
    folder: Text,
    enter: Prop,
    hover_bg: Prop,
    press: Prop,
}

pub struct FindPanel {
    pub open: bool,
    head: Part,
    list: Part,
    empty: Empty,
    pub field: SearchField,
    back: HeadButton,
    rows: Vec<Row>,
    selected: usize,
    pub scroll: Scroll,
    hot: Option<Hot>,
    /// The live island size.
    pub size: std::cell::Cell<(f32, f32)>,
    /// Results older than this query are ignored.
    pub generation: u64,
    status: Status,
    mode: Mode,
    /// A note at the right end of the search box: the indexing count, or where Full Drive stands.
    note: Option<Text>,
    /// Nothing is listed yet: the next results enter staggered.
    fresh: bool,
    /// The query the rows shown answer.
    answered: u64,
    shell: panel::ShellIcons,
    row_font: Font,
    sub_font: Font,
    search_icon: ID2D1PathGeometry1,
    file_icon: ID2D1PathGeometry1,
    folder_icon: ID2D1PathGeometry1,
    ellipsis: Option<IDWriteInlineObject>,
    dwrite: IDWriteFactory6,
}

impl FindPanel {
    pub fn drop_gpu(&self) {
        self.shell.drop_gpu();
    }

    pub fn new(gfx: &Gfx) -> windows::core::Result<FindPanel> {
        let dw = &gfx.dwrite;
        let path = |d: &str| gfx::svg_path(&gfx.factory, d);
        let row_font = Font::new(dw, 12.0, 500.0, 15.0, false, 0.0)?;
        let ellipsis = unsafe { dw.CreateEllipsisTrimmingSign(&row_font.format) }.ok();
        Ok(FindPanel {
            open: false,
            head: panel::part(-8.0, 0.97),
            list: panel::part(10.0, 0.98),
            empty: Empty::new(gfx)?,
            field: SearchField::new(gfx, "Search files and apps")?,
            back: HeadButton::new(),
            rows: Vec::new(),
            selected: 0,
            scroll: Scroll::new(),
            hot: None,
            size: std::cell::Cell::new((520.0, 232.0)),
            generation: 0,
            status: Status::default(),
            mode: Mode::Scoped,
            note: None,
            fresh: true,
            answered: 0,
            shell: panel::ShellIcons::default(),
            sub_font: Font::new(dw, 10.0, 400.0, 12.0, false, 0.0)?,
            row_font,
            search_icon: path(ICON_SEARCH)?,
            file_icon: path(ICON_FILE)?,
            folder_icon: path(ICON_FOLDER)?,
            ellipsis,
            dwrite: dw.clone(),
        })
    }

    // ---------------------------------------------------------------- open / close

    /// Opens with the box focused, so the first key typed already counts.
    pub fn show(&mut self, now: f64) {
        self.open = true;
        self.fresh = true;
        self.drop_rows();
        panel::part_in(&mut self.head, 150.0, now);
        panel::part_in(&mut self.list, 210.0, now);
        self.field.reset();
        self.field.focus(now);
        self.update_empty(now);
    }

    pub fn hide(&mut self, now: f64) {
        self.open = false;
        self.hot = None;
        self.field.blur(now);
        self.field.focused = false;
        panel::part_out(&mut self.head, -8.0, 0.97, now);
        panel::part_out(&mut self.list, 10.0, 0.98, now);
        self.empty.hide(now);
    }

    /// Once faded out: the rows, their icons and the query go.
    pub fn drop_rows(&mut self) {
        self.rows = Vec::new();
        self.shell.clear();
        self.selected = 0;
        self.scroll.0.snap(0.0);
        if !self.open {
            self.field.reset();
        }
    }

    // ---------------------------------------------------------------- from the engine

    pub fn set_status(&mut self, status: Status, now: f64) {
        let was = self.status.indexing;
        self.status = status;
        self.update_note();
        if self.open && was != status.indexing && self.rows.is_empty() {
            self.update_empty(now);
        }
    }

    pub fn set_mode(&mut self, mode: Mode) {
        self.mode = mode;
        self.update_note();
    }

    fn update_note(&mut self) {
        let label = match self.mode {
            _ if self.status.indexing => Some(format!("Indexing {}", panel::grouped(self.status.scanned))),
            Mode::NeedsPermission => Some("Full Drive: turn on".into()),
            Mode::Starting => Some("Starting Full Drive\u{2026}".into()),
            _ => None,
        };
        if label.as_deref() != self.note.as_ref().map(|t| t.text.as_str()) {
            self.note = label.and_then(|l| self.sub_font.layout(&self.dwrite, &l).ok());
        }
    }

    /// The results of query number `generation`. Returns the icons still needed.
    pub fn set_rows(&mut self, generation: u64, hits: Vec<Match>, now: f64) -> Vec<(String, PathBuf)> {
        if !self.open || generation < self.generation {
            return Vec::new();
        }
        // The same query answered again (files changed) keeps the selection on its item; a new one selects the best.
        let keep = self.rows.get(self.selected).map(|r| r.hit.path.clone()).filter(|_| generation == self.answered && self.selected > 0);
        self.answered = generation;
        let mut old = std::mem::take(&mut self.rows);
        let width = self.body_width(hits.len());
        let fresh = self.fresh && !hits.is_empty();
        // The empty reply to opening the panel does not count.
        self.fresh &= self.field.query.trim().is_empty();
        for (i, hit) in hits.into_iter().enumerate() {
            let mut row = match old.iter().position(|r| r.hit.path == hit.path) {
                Some(at) => old.swap_remove(at),
                None => {
                    let (Ok(name), Ok(folder)) = (self.row_font.layout(&self.dwrite, &hit.name), self.sub_font.layout(&self.dwrite, &hit.parent)) else { continue };
                    let icon = icons::key(&hit.path, hit.dir);
                    Row { hit, icon, name, folder, enter: Prop::new(1.0), hover_bg: Prop::new(0.0), press: Prop::new(1.0) }
                }
            };
            panel::trim(&row.name, width, self.ellipsis.as_ref());
            panel::trim(&row.folder, width, self.ellipsis.as_ref());
            // A long path is cut in the middle: the folder the item is in stays readable.
            let keep_last = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, delimiter: '\\' as u32, delimiterCount: 1 };
            unsafe {
                let _ = row.folder.layout.SetTrimming(&keep_last, self.ellipsis.as_ref());
            }
            // Only the first list after opening enters; while typing, results are simply there.
            if fresh {
                row.enter = panel::row_enter(i, now);
            }
            self.rows.push(row);
        }
        self.selected = keep.and_then(|p| self.rows.iter().position(|r| r.hit.path == p)).unwrap_or(0);
        if self.selected == 0 {
            self.scroll.0.snap(0.0);
        }
        let max = self.max_scroll();
        if self.scroll.0.target() > max {
            self.scroll.0.snap(max);
        }
        self.restyle(now);
        self.update_empty(now);
        let mut wanted: Vec<(String, PathBuf)> = Vec::new();
        for row in &self.rows {
            if !self.shell.has(&row.icon) && !wanted.iter().any(|w| w.0 == row.icon) {
                wanted.push((row.icon.clone(), row.hit.path.clone()));
            }
        }
        wanted
    }

    pub fn set_icon(&mut self, icon: icons::Icon) {
        if self.open {
            self.shell.insert(icon);
        }
    }

    fn update_empty(&mut self, now: f64) {
        if !self.open || !self.rows.is_empty() {
            return self.empty.hide(now);
        }
        let query = self.field.query.trim();
        // While a query is being answered the list stays blank: no "No matches" flashes before the results.
        if !query.is_empty() && self.fresh {
            return self.empty.hide(now);
        }
        let (title, sub): (&str, String) = if query.is_empty() {
            ("Search your files", "Type to find files, folders and apps.".into())
        } else if self.status.indexing {
            ("No matches yet", "Still indexing your files.".into())
        } else {
            ("No matches", format!("Nothing found for \u{201c}{query}\u{201d}."))
        };
        self.empty.show(&self.dwrite, title, &sub, now);
    }

    // ---------------------------------------------------------------- geometry

    fn list(&self) -> Rect {
        let (w, h) = self.size.get();
        Rect::new(panel::EDGE, 47.0, (w - 2.0 * panel::EDGE).max(0.0), (h - 47.0 - panel::BOTTOM).max(0.0))
    }
    fn content_h(&self) -> f32 {
        let n = self.rows.len() as f32;
        if n == 0.0 { 0.0 } else { n * ROW_H + (n - 1.0) * ROW_GAP }
    }
    fn max_scroll(&self) -> f32 {
        (self.content_h() - self.list().h).max(0.0)
    }
    fn row_w(&self) -> f32 {
        self.list().w - if self.content_h() > self.list().h { panel::BAR_SPACE } else { 0.0 }
    }
    /// Text width in a list of `count` rows: border 1 + padding 7 + lead 26 + gap 10 ... padding 8 + border 1.
    fn body_width(&self, count: usize) -> f32 {
        let scrolls = count as f32 * (ROW_H + ROW_GAP) - ROW_GAP > self.list().h;
        (self.list().w - if scrolls { 6.0 } else { 0.0 } - 53.0).max(10.0)
    }
    fn row_rect(&self, index: usize, now: f64) -> Rect {
        Rect::new(self.list().x, self.list().y + index as f32 * (ROW_H + ROW_GAP) - self.scroll.0.get(now), self.row_w(), ROW_H)
    }
    /// Back button and search box, spanning the panel within its side margins (the clock sits in the band above).
    fn head_layout(&self) -> [Rect; 2] {
        let y = HEAD_Y + 1.0;
        let search_x = panel::EDGE + 36.0;
        [Rect::new(panel::EDGE, y, 28.0, 28.0), Rect::new(search_x, y, self.size.get().0 - search_x - panel::EDGE, 28.0)]
    }
    fn head_box(&self) -> Rect {
        panel::head_box(self.size.get().0)
    }
    /// The clickable note, inside the search box's right end.
    fn note_rect(&self) -> Option<Rect> {
        let search = self.head_layout()[1];
        let note = self.note.as_ref().filter(|_| self.mode == Mode::NeedsPermission && !self.status.indexing)?;
        Some(Rect::new(search.x + search.w - 11.0 - note.width - 4.0, search.y + 4.0, note.width + 8.0, 20.0))
    }
    pub fn search_rect(&self, island: Rect) -> Rect {
        self.size.set((island.w, island.h));
        let s = self.head_layout()[1];
        Rect::new(island.x + s.x, island.y + s.y, s.w, s.h)
    }

    // ---------------------------------------------------------------- input

    pub fn hit(&self, x: f32, y: f32, now: f64) -> Option<Hot> {
        if !self.open {
            return None;
        }
        let [back, search] = self.head_layout();
        if back.contains(x, y) {
            return Some(Hot::Back);
        }
        if self.note_rect().is_some_and(|r| r.contains(x, y)) {
            return Some(Hot::Drive);
        }
        if search.contains(x, y) {
            return Some(Hot::Search);
        }
        if !self.list().contains(x, y) {
            return None;
        }
        (0..self.rows.len()).find(|&i| self.row_rect(i, now).contains(x, y)).map(Hot::Row)
    }

    pub fn set_pointer(&mut self, hot: Option<Hot>, pressed: Option<Hot>, now: f64) {
        self.hot = hot;
        let over = hot == Some(Hot::Back);
        self.back.pointer(over, over && pressed == hot, now);
        self.restyle(now);
        if let Some(Hot::Row(i)) = hot
            && pressed == hot
            && let Some(row) = self.rows.get_mut(i)
        {
            row.press.set(0.985, super::anim::control_scale(true), now);
        }
    }

    /// Hover and selection looks.
    fn restyle(&mut self, now: f64) {
        for (i, row) in self.rows.iter_mut().enumerate() {
            let lit = i == self.selected || self.hot == Some(Hot::Row(i));
            row.hover_bg.set(if lit { 1.0 } else { 0.0 }, t(160.0, Ease::Ease), now);
            row.press.set(1.0, super::anim::control_scale(false), now);
        }
    }

    /// The file behind a row, for dragging out or copying its path.
    pub fn row_path(&self, i: usize) -> Option<PathBuf> {
        self.rows.get(i).map(|r| r.hit.path.clone())
    }

    pub fn selected_path(&self) -> Option<PathBuf> {
        self.row_path(self.selected)
    }

    /// A click that went down and up on the same element.
    pub fn click(&mut self, hot: Hot, x: f32) -> Option<Action> {
        match hot {
            Hot::Back => Some(Action::Close),
            Hot::Search => {
                let search = self.head_layout()[1];
                self.field.click(x, search);
                None
            }
            Hot::Drive => Some(Action::EnableDrive),
            Hot::Row(i) => self.rows.get(i).map(|r| Action::Open(r.hit.path.clone())),
        }
    }

    pub fn type_char(&mut self, c: char, now: f64) -> Option<Action> {
        self.field.type_char(c, now).then(|| self.changed(now))
    }

    pub fn paste(&mut self, text: &str, now: f64) -> Option<Action> {
        self.field.paste(text, now).then(|| self.changed(now))
    }

    fn changed(&mut self, now: f64) -> Action {
        if self.field.query.trim().is_empty() {
            self.rows.clear();
            self.update_empty(now);
        } else if self.rows.is_empty() {
            self.fresh = true;
            self.update_empty(now);
        }
        Action::Query(self.field.query.trim().to_owned())
    }

    pub fn key(&mut self, vk: u16, ctrl: bool, now: f64) -> Option<Action> {
        use windows::Win32::UI::Input::KeyboardAndMouse::*;
        self.field.epoch = now;
        match VIRTUAL_KEY(vk) {
            VK_ESCAPE => Some(Action::Close),
            VK_UP | VK_DOWN => {
                let last = self.rows.len().saturating_sub(1);
                self.selected = if vk == VK_UP.0 { self.selected.saturating_sub(1) } else { (self.selected + 1).min(last) };
                if !self.rows.is_empty() {
                    let (view, max) = (self.list().h, self.max_scroll());
                    self.scroll.show_row(self.selected, view, max, now);
                }
                self.restyle(now);
                None
            }
            VK_RETURN => self.rows.get(self.selected).map(|r| if ctrl { Action::Reveal(r.hit.path.clone()) } else { Action::Open(r.hit.path.clone()) }),
            _ => self.field.key(vk, ctrl).then(|| self.changed(now)),
        }
    }

    /// A press on the scrollbar: takes it and starts dragging.
    pub fn bar_grab(&mut self, x: f32, y: f32, now: f64) -> bool {
        let (list, total, max) = (self.list(), self.content_h(), self.max_scroll());
        self.scroll.grab(list, total, max, x, y, now)
    }
    pub fn bar_drag(&mut self, y: f32) {
        let (list, total, max) = (self.list(), self.content_h(), self.max_scroll());
        self.scroll.drag(list, total, max, y);
    }

    pub fn wheel(&mut self, x: f32, y: f32, delta: i16, now: f64) {
        if self.list().contains(x, y) {
            let max = self.max_scroll();
            self.scroll.wheel(delta, max, now);
        }
    }

    // ---------------------------------------------------------------- frames

    pub fn animating(&self, now: f64) -> bool {
        panel::part_moving(&self.head, now)
            || panel::part_moving(&self.list, now)
            || self.empty.moving(now)
            || self.scroll.0.moving(now)
            || self.field.moving(now)
            || self.back.moving(now)
            || self.rows.iter().any(|r| r.enter.moving(now) || r.hover_bg.moving(now) || r.press.moving(now))
    }

    pub fn visible(&self, now: f64) -> bool {
        self.open || self.head.0.get(now) > 0.0 || self.list.0.get(now) > 0.0 || self.empty.op.get(now) > 0.0
    }

    /// Trace fields (window DIPs): fhead, flist, fempty and one `f<n>` per row. Never names.
    pub fn record(&self, island: Rect, now: f64) -> String {
        self.size.set((island.w, island.h));
        let field = |name: &str, r: Rect, m: Matrix3x2, op: f32| {
            let m = mul(m, translate(island.x, island.y));
            let (x, y) = (r.x * m.M11 + m.M31, r.y * m.M22 + m.M32);
            format!("\"{name}\":[{x:.2},{y:.2},{:.2},{:.2},{op:.3}]", r.w * m.M11, r.h * m.M22)
        };
        let lm = panel::part_matrix(&self.list, self.list(), now);
        let lop = self.list.0.get(now);
        let mut out = vec![
            field("fhead", self.head_box(), panel::part_matrix(&self.head, self.head_box(), now), self.head.0.get(now)),
            field("flist", self.list(), lm, lop),
            field("fempty", self.list(), self.empty.matrix(self.list(), now), self.empty.op.get(now)),
            format!("\"fsel\":{},\"fn\":{}", self.selected, self.rows.len()),
        ];
        for (i, row) in self.rows.iter().enumerate() {
            let r = self.row_rect(i, now);
            let e = row.enter.get(now);
            out.push(field(&format!("f{i}"), r, panel::row_matrix(r, row.press.get(now), e, lm), lop * e.clamp(0.0, 1.0)));
        }
        out.join(",")
    }

    #[allow(clippy::too_many_arguments)]
    pub fn paint(&self, dc: &ID2D1DeviceContext, brush: &ID2D1SolidColorBrush, base: Matrix3x2, island: Rect, accent: [f32; 3], round: &ID2D1StrokeStyle, now: f64, blink: f64) {
        self.size.set((island.w, island.h));
        if !self.visible(now) {
            return;
        }
        let p = Painter { dc, brush, round, origin: translate(island.x, island.y), base, accent: Some(accent) };
        let hop = self.head.0.get(now);
        if hop > 0.0 {
            let [back, search] = self.head_layout();
            let hm = panel::part_matrix(&self.head, self.head_box(), now);
            panel::paint_back(&p, &self.back, back, hm, hop, now);
            let reserve = self.note.as_ref().map_or(0.0, |t| t.width + 8.0);
            self.field.paint(&p, search, hm, hop, accent, &self.search_icon, reserve, now, blink);
            if let Some(note) = &self.note {
                p.with(hm);
                // Accent when it can be clicked, brighter under the pointer.
                p.set(match self.note_rect() {
                    Some(_) => mix(accent, if self.hot == Some(Hot::Drive) { hop } else { 0.85 * hop }),
                    None => rgb(gfx::T3, hop),
                });
                note.draw(dc, brush, search.x + search.w - 11.0 - note.width, search.y + 8.0);
            }
        }
        let lop = self.list.0.get(now);
        if lop > 0.0 && !self.rows.is_empty() {
            let list = self.list();
            let lm = panel::part_matrix(&self.list, list, now);
            p.with(lm);
            p.push_clip(list, D2D1_ANTIALIAS_MODE_ALIASED);
            for (i, row) in self.rows.iter().enumerate() {
                let r = self.row_rect(i, now);
                if r.y > list.y + list.h || r.y + r.h < list.y {
                    continue;
                }
                let e = row.enter.get(now);
                let op = lop * e.clamp(0.0, 1.0);
                if op <= 0.0 {
                    continue;
                }
                let m = panel::row_matrix(r, row.press.get(now), e, lm);
                p.with(m);
                let lead = panel::row_chrome(&p, r, panel::row_fill(row.hover_bg.get(now), op));
                panel::lead_box(&p, lead, op);
                self.paint_icon(&p, row, lead, m, op);
                p.with(m);
                panel::row_body(&p, r, lead, &row.name, Some(&row.folder), op);
            }
            if self.content_h() > list.h {
                self.scroll.paint_bar(&p, list, self.content_h(), self.max_scroll(), lm, lop, now);
            }
            p.with(lm);
            p.pop_clip();
        }
        self.empty.paint(&p, self.list(), &self.search_icon, now);
        p.reset();
    }

    /// The shell's icon, or an outline until it arrives.
    fn paint_icon(&self, p: &Painter, row: &Row, lead: Rect, m: Matrix3x2, op: f32) {
        if self.shell.paint(p, &row.icon, lead, op) {
            return;
        }
        let glyph = if row.hit.dir { &self.folder_icon } else { &self.file_icon };
        p.icon(glyph, lead.x + 6.0, lead.y + 6.0, 14.0, m, rgb(gfx::T2, op), false);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn counts_are_grouped() {
        assert_eq!(super::panel::grouped(7), "7");
        assert_eq!(super::panel::grouped(105_095), "105,095");
    }
}

//! The settings window's "File search" page, one titled card per group: the scope (two radio choices, like the
//! monitor list), a quiet line when Full Drive could not be had, the added and the excluded folders (rows with a
//! button; used for user files only), and the index status with "Rebuild".

use super::{
    anim::{Ease, Prop, t},
    gfx::{Gfx, Matrix3x2, Rect, Text, d2d, mul, scale_at},
    prefs::MAX_FOLDERS,
    settings::{CW, CX, Fonts, RADIO_INSET, button_w},
};
use crate::search::{Status, mode::Mode};
use windows::{
    Win32::{
        Graphics::{
            Direct2D::{ID2D1DeviceContext, ID2D1SolidColorBrush},
            DirectWrite::DWRITE_WORD_WRAPPING_WRAP,
        },
        System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree},
        UI::Shell::{FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH},
    },
    core::Result,
};

const ROW_H: f32 = 44.0;
/// From one card to the next group's title, and from a title to its card.
const GAP: f32 = 20.0;
const HEADER_H: f32 = 28.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum List {
    Folders,
    Excluded,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    /// Choose the scope (true: Full Drive).
    Scope(bool),
    Add(List),
    Remove(List, usize),
    Rebuild,
}

/// What the search engine reports.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct View {
    pub status: Status,
    pub mode: Mode,
    pub notice: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct State {
    pub folders: Vec<String>,
    pub excluded: Vec<String>,
    pub view: View,
}

struct Row {
    rect: Rect,
    name: Text,
    hint: Text,
    button: Option<(Button, Rect, Text)>,
    /// A scope choice: the whole row is clickable; `true` if it is the one chosen.
    choice: Option<(Button, bool)>,
    /// Greyed out and not clickable.
    off: bool,
    hover: Prop,
    scale: Prop,
}

impl Row {
    /// What a click on this row's button or on the choice does, and where.
    fn target(&self) -> Option<(Button, Rect)> {
        if self.off {
            return None;
        }
        self.button.as_ref().map(|b| (b.0, b.1)).or_else(|| self.choice.map(|c| (c.0, self.rect)))
    }
}

pub struct Section {
    pub cards: Vec<Rect>,
    /// Group titles and their tops.
    headers: Vec<(Text, f32)>,
    rows: Vec<Row>,
    notice: Option<(Text, f32)>,
    pub bottom: f32,
}

fn status_line(s: Status, mode: Mode) -> String {
    let number = |n: usize| {
        let digits = n.to_string();
        let mut out = String::new();
        for (i, c) in digits.chars().enumerate() {
            if i > 0 && (digits.len() - i) % 3 == 0 {
                out.push(',');
            }
            out.push(c);
        }
        out
    };
    if s.indexing {
        return format!("Indexing \u{2026} {} found so far", number(s.scanned));
    }
    let what = if mode == Mode::Drive { "drive" } else { "folder" };
    let health = match (s.offline, s.frozen) {
        (0, 0) => "up to date".to_owned(),
        (0, 1) => "1 drive without live updates".into(),
        (0, n) => format!("{n} drives without live updates"),
        (1, _) => format!("1 {what} unavailable"),
        (n, _) => format!("{n} {what}s unavailable"),
    };
    let size = if s.bytes < 100_000 { format!("{} KB", s.bytes.div_ceil(1000)) } else { format!("{:.1} MB", s.bytes as f64 / 1e6) };
    format!("{} files and folders \u{b7} {size} \u{b7} {health}", number(s.files))
}

/// One row before layout.
struct Spec<'a> {
    name: &'a str,
    hint: &'a str,
    button: Option<(Button, &'a str)>,
    choice: Option<(Button, bool)>,
    off: bool,
}

impl Section {
    /// Lays the page out from `top`. Rows that stay keep their hover and press motion from `old`.
    pub fn new(gfx: &Gfx, fonts: &Fonts, top: f32, state: &State, old: Option<&Section>) -> Result<Section> {
        let dw = &gfx.dwrite;
        let mut rows: Vec<Row> = Vec::new();
        let mut cards = Vec::new();
        let mut headers = Vec::new();
        let mut y = top;
        let mut header = |y: &mut f32, title: &str| -> Result<()> {
            headers.push((fonts.group.layout(dw, title)?, *y));
            *y += HEADER_H;
            Ok(())
        };
        let add = |rows: &mut Vec<Row>, y: f32, spec: Spec| -> Result<()> {
            let rect = Rect::new(CX + 6.0, y, CW - 12.0, ROW_H);
            let button = match spec.button {
                Some((id, label)) => {
                    let label = fonts.btn.layout(dw, label)?;
                    let w = button_w(&label);
                    Some((id, Rect::new(rect.x + rect.w - 8.0 - w, y + 8.0, w, 28.0), label))
                }
                None => None,
            };
            let text_w = rect.w - 20.0 - button.as_ref().map_or(0.0, |b| b.1.w + 12.0) - if spec.choice.is_some() { RADIO_INSET } else { 0.0 };
            let (name, hint) = fonts.row(gfx, spec.name, spec.hint, text_w)?;
            let id = button.as_ref().map(|b| b.0).or(spec.choice.map(|c| c.0));
            let kept = old.and_then(|o| o.rows.iter().find(|r| id.is_some() && r.target().map(|t| t.0) == id));
            let (hover, scale) = kept.map_or((Prop::new(0.0), Prop::new(1.0)), |r| (r.hover, r.scale));
            rows.push(Row { rect, name, hint, button, choice: spec.choice, off: spec.off, hover, scale });
            Ok(())
        };
        // Scope.
        let mode = state.view.mode;
        let full = mode != Mode::Scoped;
        let drive_hint = match mode {
            Mode::Scoped => "All NTFS drives \u{b7} asks for permission",
            Mode::NeedsPermission => "Needs permission",
            Mode::Starting => "Starting \u{2026}",
            Mode::Drive => "All NTFS drives",
        };
        header(&mut y, "Search in")?;
        let card_top = y;
        add(&mut rows, y + 4.0, Spec { name: "User files and apps", hint: "Recommended \u{b7} no administrator rights", button: None, choice: Some((Button::Scope(false), !full)), off: false })?;
        let turn_on = (mode == Mode::NeedsPermission).then_some((Button::Scope(true), "Turn on"));
        add(&mut rows, y + 4.0 + ROW_H, Spec { name: "Full Drive", hint: drive_hint, button: turn_on, choice: Some((Button::Scope(true), full)), off: false })?;
        y += 8.0 + 2.0 * ROW_H;
        cards.push(Rect::new(CX, card_top, CW, y - card_top));
        // Why Full Drive is not on: a quiet line under the choices.
        let mut notice = None;
        if let Some(message) = &state.view.notice {
            let text = fonts.hint.layout(dw, message)?;
            // SAFETY: a live layout.
            unsafe {
                text.layout.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP)?;
                text.layout.SetMaxWidth(CW - 20.0)?;
            }
            notice = Some((text, y + 6.0));
            y += 34.0;
        }
        y += GAP;
        // The folder lists apply to user files only.
        let off = mode == Mode::Drive;
        for (list, items, title, add_name, add_hint) in [
            (List::Folders, &state.folders, "Included folders", "Add a search folder", "Searched along with your own folders"),
            (List::Excluded, &state.excluded, "Excluded folders", "Exclude a folder", "Skipped, with everything inside it"),
        ] {
            header(&mut y, title)?;
            let card_top = y;
            y += 4.0;
            for (i, path) in items.iter().enumerate() {
                let leaf = std::path::Path::new(path).file_name().map_or_else(|| path.clone(), |n| n.to_string_lossy().into_owned());
                add(&mut rows, y, Spec { name: &leaf, hint: path, button: Some((Button::Remove(list, i), "Remove")), choice: None, off })?;
                y += ROW_H;
            }
            let button = (items.len() < MAX_FOLDERS).then_some((Button::Add(list), "Add\u{2026}"));
            let hint = if off { "Not used with Full Drive" } else { add_hint };
            add(&mut rows, y, Spec { name: add_name, hint, button, choice: None, off })?;
            y += ROW_H + 4.0;
            cards.push(Rect::new(CX, card_top, CW, y - card_top));
            y += GAP;
        }
        header(&mut y, "Index")?;
        let card_top = y;
        add(&mut rows, y + 4.0, Spec { name: "Index", hint: &status_line(state.view.status, mode), button: Some((Button::Rebuild, "Rebuild")), choice: None, off: false })?;
        y += ROW_H + 8.0;
        cards.push(Rect::new(CX, card_top, CW, y - card_top));
        Ok(Section { cards, headers, rows, notice, bottom: y })
    }

    /// The button at (x, y) (content coordinates).
    pub fn hit(&self, x: f32, y: f32) -> Option<Button> {
        // A row's button comes before the row itself.
        let buttons = self.rows.iter().filter(|r| !r.off).filter_map(|r| r.button.as_ref()).find(|b| b.1.contains(x, y)).map(|b| b.0);
        buttons.or_else(|| self.rows.iter().find(|r| r.choice.is_some() && r.rect.contains(x, y)).and_then(|r| r.choice).map(|c| c.0))
    }

    pub fn retarget(&mut self, hover: Option<Button>, pressed: Option<Button>, now: f64) {
        for row in &mut self.rows {
            let Some((id, _)) = row.target() else { continue };
            row.hover.set(if hover == Some(id) { 1.0 } else { 0.0 }, t(200.0, Ease::Ease), now);
            row.scale.set(if pressed == Some(id) { 0.97 } else { 1.0 }, t(167.0, Ease::EaseOut), now);
        }
    }

    /// What Tab stops at, in order: each choice and each button, with its outline.
    pub fn focusables(&self) -> Vec<(Button, Rect)> {
        self.rows.iter().filter(|r| !r.off).flat_map(|r| {
            let choice = r.choice.map(|c| (c.0, Rect::new(r.rect.x, r.rect.y + 2.0, r.rect.w, r.rect.h - 4.0)));
            let button = r.button.as_ref().map(|b| (b.0, b.1)).filter(|b| Some(b.0) != choice.map(|c| c.0));
            choice.into_iter().chain(button)
        }).collect()
    }

    pub fn animating(&self, now: f64) -> bool {
        self.rows.iter().any(|r| r.hover.moving(now) || r.scale.moving(now))
    }

    /// Draws under `base` (content coordinates); the caller has painted nothing of this section yet.
    pub fn paint(&self, dc: &ID2D1DeviceContext, brush: &ID2D1SolidColorBrush, base: Matrix3x2, accent: [f32; 3], now: f64) {
        use super::settings::fg;
        let set = |c| unsafe { brush.SetColor(&c) };
        unsafe { dc.SetTransform(&d2d(base)) };
        for r in &self.cards {
            super::settings::card(dc, brush, *r);
        }
        set(fg(super::gfx::T1, 1.0));
        for (text, y) in &self.headers {
            text.draw(dc, brush, CX + 2.0, *y + 2.0);
        }
        if let Some((text, y)) = &self.notice {
            set(fg(super::gfx::T3, 1.0));
            text.draw(dc, brush, CX + 15.0, *y);
        }
        for row in &self.rows {
            let r = row.rect;
            let op = if row.off { 0.4 } else { 1.0 };
            let mut x = r.x + 9.0;
            if let Some((_, selected)) = row.choice {
                // The monitor list's radio rows.
                super::settings::radio_row(dc, brush, r, row.hover.get(now), selected, accent);
                x += RADIO_INSET;
            }
            set(fg(super::gfx::T1, op));
            row.name.draw(dc, brush, x, r.y + 4.5);
            set(fg(super::gfx::T3, op));
            row.hint.draw(dc, brush, x, r.y + 23.5);
            if let Some((_, b, label)) = &row.button {
                // In a choice row the row carries the hover.
                let s = if row.choice.is_some() { 1.0 } else { row.scale.get(now) };
                unsafe { dc.SetTransform(&d2d(mul(scale_at(s, s, b.x + b.w / 2.0, b.y + b.h / 2.0), base))) };
                let hover = if row.choice.is_some() { 0.0 } else { row.hover.get(now) };
                super::settings::button(dc, brush, *b, label, hover, op, None);
                unsafe { dc.SetTransform(&d2d(base)) };
            }
        }
    }
}

/// The system folder picker (modal; the calling thread has COM initialised). `None` if cancelled.
pub fn pick_folder(owner: windows::Win32::Foundation::HWND) -> Option<String> {
    // SAFETY: plain COM calls; the returned string is ours to free.
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        dialog.SetOptions(dialog.GetOptions().ok()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM).ok()?;
        dialog.Show(Some(owner)).ok()?;
        let path = dialog.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let out = path.to_string().ok();
        CoTaskMemFree(Some(path.0 as *const _));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_reads_plainly() {
        let s = Status { files: 105_095, bytes: 3_665_336, ..Status::default() };
        assert_eq!(status_line(s, Mode::Scoped), "105,095 files and folders \u{b7} 3.7 MB \u{b7} up to date");
        assert!(status_line(Status { offline: 2, ..s }, Mode::Scoped).ends_with("2 folders unavailable"));
        assert!(status_line(Status { offline: 1, ..s }, Mode::Drive).ends_with("1 drive unavailable"));
        assert!(status_line(Status { frozen: 1, ..s }, Mode::Drive).ends_with("1 drive without live updates"));
        assert!(status_line(Status { files: 40, bytes: 1500, ..s }, Mode::Scoped).contains("2 KB"));
        assert!(status_line(Status { indexing: true, scanned: 1200, ..s }, Mode::Scoped).contains("1,200"));
    }
}

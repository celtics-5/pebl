//! Performance panel, Task Manager style: CPU, GPU and memory rows (value + last minute) on the left; the selected one
//! as a big graph with its details on the right; uptime in the header. Opens in place of the home card like the other
//! panels and samples only while it shows (perf.rs). History is memory only; a reopen leaves a gap in the line.
use super::gfx::{self, Font, Gfx, Matrix3x2, Pt, Rect, Text, rgb, translate};
use super::panel::{self, EDGE, HEAD_Y, HeadButton, Painter, Part, white};
use std::cell::{Cell, RefCell};
use windows::Win32::Graphics::Direct2D::{Common::*, *};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Hot {
    Back,
    Row(usize),
}

const BODY_Y: f32 = 47.0;
const GAP: f32 = 12.0;
const LIST_W: f32 = 132.0;
const ROW_GAP: f32 = 8.0;
/// Seconds of history (one sample a second).
const SPAN: usize = 60;
const NAMES: [&str; 3] = ["CPU", "GPU", "Memory"];

pub struct Performance {
    pub open: bool,
    pub size: Cell<(f32, f32)>,
    head: Part,
    /// The row list, then the graph card: they enter in a wave.
    body: [Part; 2],
    back: HeadButton,
    rows: [HeadButton; 3],
    selected: usize,
    title: Text,
    names: [Text; 3],
    values: [Text; 3],
    heading: [Text; 2],
    /// The selected metric's details: (label, value).
    details: Vec<(Text, Text)>,
    uptime: Text,
    font: [Font; 3],
    last: crate::perf::Sample,
    /// Load 0-1 per metric, a ring of SPAN (NaN = no reading / gap), newest at `next - 1`.
    history: [[f32; SPAN]; 3],
    next: usize,
    len: usize,
    /// Line geometries (3 row sparklines, the big line, its fill), rebuilt only when a sample or the selection changes.
    shapes: RefCell<(u64, [Option<ID2D1PathGeometry>; 5])>,
    version: u64,
}

/// The last `len` readings as a line (or an area down to the bottom of `r`), right-aligned, broken at gaps.
fn graph(dc: &ID2D1DeviceContext, values: &[f32; SPAN], head: usize, len: usize, r: Rect, area: bool) -> Option<ID2D1PathGeometry> {
    let at = |x: f32, y: f32| gfx::d2d(Pt { x, y });
    let bottom = r.y + r.h;
    unsafe {
        let g = dc.GetFactory().ok()?.CreatePathGeometry().ok()?;
        let sink = g.Open().ok()?;
        let close = |last: f32| if area { sink.AddLine(at(last, bottom)); sink.EndFigure(D2D1_FIGURE_END_CLOSED) } else { sink.EndFigure(D2D1_FIGURE_END_OPEN) };
        let (mut drawing, mut last) = (false, 0.0);
        for k in 0..len {
            let v = values[(head + SPAN - len + k) % SPAN];
            let x = r.x + r.w * (SPAN - len + k) as f32 / (SPAN - 1) as f32;
            if v.is_nan() {
                if std::mem::take(&mut drawing) { close(last); }
                continue;
            }
            let y = bottom - r.h * v.clamp(0.0, 1.0);
            if drawing {
                sink.AddLine(at(x, y));
            } else if area {
                sink.BeginFigure(at(x, bottom), D2D1_FIGURE_BEGIN_FILLED);
                sink.AddLine(at(x, y));
            } else {
                sink.BeginFigure(at(x, y), D2D1_FIGURE_BEGIN_HOLLOW);
            }
            (drawing, last) = (true, x);
        }
        if drawing { close(last); }
        sink.Close().ok()?;
        Some(g)
    }
}

fn gb(bytes: u64) -> f64 {
    bytes as f64 / (1u64 << 30) as f64
}

fn count(n: u32) -> String {
    if n >= 10_000 { format!("{}k", n / 1000) } else { n.to_string() }
}

impl Performance {
    pub fn new(gfx: &Gfx) -> windows::core::Result<Self> {
        let dw = &gfx.dwrite;
        let small = Font::new(dw, 11.0, 400.0, 15.0, false, 0.0)?;
        let label = Font::new(dw, 12.0, 500.0, 16.0, false, 0.0)?;
        let heading = Font::new(dw, 13.0, 600.0, 17.0, false, 0.0)?;
        let dash = || label.layout(dw, "\u{2013}");
        Ok(Self {
            open: false,
            size: Cell::new((0.0, 0.0)),
            head: panel::part(-8.0, 0.97),
            body: std::array::from_fn(|_| panel::part(10.0, 0.98)),
            back: HeadButton::new(),
            rows: std::array::from_fn(|_| HeadButton::new()),
            selected: 0,
            title: heading.layout(dw, "Performance")?,
            names: [label.layout(dw, NAMES[0])?, label.layout(dw, NAMES[1])?, label.layout(dw, NAMES[2])?],
            values: [dash()?, dash()?, dash()?],
            heading: [heading.layout(dw, NAMES[0])?, small.layout(dw, "")?],
            details: Vec::new(),
            uptime: small.layout(dw, "")?,
            font: [small, label, heading],
            last: Default::default(),
            history: [[f32::NAN; SPAN]; 3],
            next: 0,
            len: 0,
            shapes: RefCell::new((u64::MAX, Default::default())),
            version: 0,
        })
    }

    fn push(&mut self, load: [Option<f64>; 3]) {
        for (values, v) in self.history.iter_mut().zip(load) {
            values[self.next] = v.map_or(f32::NAN, |v| (v / 100.0) as f32);
        }
        self.next = (self.next + 1) % SPAN;
        self.len = (self.len + 1).min(SPAN);
        self.version += 1;
    }

    pub fn show(&mut self, now: f64) {
        self.open = true;
        // The time closed wasn't sampled: a gap, not a line across it.
        if self.len > 0 { self.push([None; 3]); }
        panel::part_in(&mut self.head, 150.0, now);
        for (i, b) in self.body.iter_mut().enumerate() { panel::part_in(b, 120.0 + 45.0 * i as f32, now); }
    }

    pub fn hide(&mut self, now: f64) {
        self.open = false;
        panel::part_out(&mut self.head, now);
        for b in &mut self.body { panel::part_out(b, now); }
    }

    pub fn visible(&self, now: f64) -> bool {
        self.head.0.get(now) > 0.0 || self.body.iter().any(|b| b.0.get(now) > 0.0)
    }

    pub fn animating(&self, now: f64) -> bool {
        panel::part_moving(&self.head, now) || self.body.iter().any(|b| panel::part_moving(b, now)) || self.back.moving(now)
            || self.rows.iter().any(|r| r.moving(now))
    }

    pub fn sample(&mut self, gfx: &Gfx, sample: crate::perf::Sample) {
        self.push(sample.load);
        self.last = sample;
        let dw = &gfx.dwrite;
        for (text, value) in self.values.iter_mut().zip(sample.load) {
            self.font[1].relayout(dw, text, &value.map_or_else(|| "\u{2013}".into(), |v| format!("{:.0}%", v.clamp(0.0, 100.0))));
        }
        self.font[0].relayout(dw, &mut self.uptime, &format!("Up {}h {:02}m", sample.uptime_secs / 3600, sample.uptime_secs / 60 % 60));
        self.describe(gfx);
    }

    /// The selected metric's heading and details from the last sample.
    fn describe(&mut self, gfx: &Gfx) {
        let s = &self.last;
        let unavailable = || "\u{2013}".to_string();
        let (sub, items): (String, Vec<(&str, String)>) = match self.selected {
            0 => (format!("{} logical processors", std::thread::available_parallelism().map_or(1, usize::from)), vec![
                ("Speed", s.ghz.map_or_else(unavailable, |g| format!("{g:.2} GHz"))),
                ("Processes", s.counts.map_or_else(unavailable, |c| count(c.0))),
                ("Threads", s.counts.map_or_else(unavailable, |c| count(c.1))),
                ("Handles", s.counts.map_or_else(unavailable, |c| count(c.2))),
            ]),
            1 => {
                let adapter = crate::perf::gpu_adapter();
                (adapter.map_or_else(String::new, |a| a.0.clone()), vec![
                    ("Dedicated", s.gpu_memory.map_or_else(unavailable, |m| match adapter {
                        Some(a) if a.1 > 0 => format!("{:.1} / {:.0} GB", gb(m.0), gb(a.1)),
                        _ => format!("{:.1} GB", gb(m.0)),
                    })),
                    ("Shared", s.gpu_memory.map_or_else(unavailable, |m| format!("{:.1} GB", gb(m.1)))),
                ])
            }
            _ => (s.memory.map_or_else(String::new, |m| format!("{:.0} GB", gb(m.1))), vec![
                ("In use", s.memory.map_or_else(unavailable, |m| format!("{:.1} GB", gb(m.0)))),
                ("Available", s.memory.map_or_else(unavailable, |m| format!("{:.1} GB", gb(m.1 - m.0)))),
                ("Committed", s.commit.map_or_else(unavailable, |c| format!("{:.0} / {:.0} GB", gb(c.0), gb(c.1)))),
                ("Cached", if s.cached > 0 { format!("{:.1} GB", gb(s.cached)) } else { unavailable() }),
            ]),
        };
        let dw = &gfx.dwrite;
        self.font[2].relayout(dw, &mut self.heading[0], NAMES[self.selected]);
        self.font[0].relayout(dw, &mut self.heading[1], &sub);
        if self.details.len() == items.len() {
            for ((k, v), (tk, tv)) in items.iter().zip(&mut self.details) {
                self.font[0].relayout(dw, tk, k);
                self.font[1].relayout(dw, tv, v);
            }
            return;
        }
        self.details = items.into_iter().filter_map(|(k, v)| Some((self.font[0].layout(dw, k).ok()?, self.font[1].layout(dw, &v).ok()?))).collect();
    }

    pub fn select(&mut self, gfx: &Gfx, i: usize) {
        if i != self.selected {
            self.selected = i;
            self.version += 1;
            self.describe(gfx);
        }
    }

    /// The left column's rows and the graph card, panel-relative.
    fn layout(&self) -> ([Rect; 3], Rect) {
        let (w, h) = self.size.get();
        let body_h = h - BODY_Y - panel::BOTTOM;
        let row_h = (body_h - 2.0 * ROW_GAP) / 3.0;
        let rows = std::array::from_fn(|i| Rect::new(EDGE, BODY_Y + i as f32 * (row_h + ROW_GAP), LIST_W, row_h));
        let x = EDGE + LIST_W + GAP;
        (rows, Rect::new(x, BODY_Y, w - EDGE - x, body_h))
    }

    /// Panel-relative hit test.
    pub fn hit(&self, x: f32, y: f32) -> Option<Hot> {
        if !self.open { return None; }
        if panel::back_rect().inflate(4.0).contains(x, y) { return Some(Hot::Back); }
        self.layout().0.iter().position(|r| r.contains(x, y)).map(Hot::Row)
    }

    pub fn set_pointer(&mut self, hot: Option<Hot>, pressed: Option<Hot>, now: f64) {
        self.back.aim(Hot::Back, hot, pressed, now);
        for (i, row) in self.rows.iter_mut().enumerate() {
            row.aim(Hot::Row(i), hot, pressed, now);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn paint(&self, dc: &ID2D1DeviceContext, brush: &ID2D1SolidColorBrush, base: Matrix3x2, island: Rect, accent: [f32; 3], round: &ID2D1StrokeStyle, now: f64) {
        self.size.set((island.w, island.h));
        if !self.visible(now) {
            // Gone: its line geometries are not kept.
            *self.shapes.borrow_mut() = (u64::MAX, Default::default());
            return;
        }
        let p = Painter { dc, brush, round, origin: translate(island.x, island.y), base, accent: Some(accent) };
        let w = island.w;
        let color = |a: f32| gfx::color(accent[0], accent[1], accent[2], a);

        // Header: back, title, uptime on the right.
        let hop = self.head.0.get(now);
        if hop > 0.0 {
            let back = panel::back_rect();
            let hm = panel::part_matrix(&self.head, panel::head_box(w), now);
            panel::paint_back(&p, &self.back, back, hm, hop, now);
            p.with(hm);
            p.set(rgb(gfx::T1, hop));
            self.title.draw(dc, brush, back.x + back.w + 10.0, HEAD_Y + 6.5);
            p.set(rgb(gfx::T3, hop));
            self.uptime.draw(dc, brush, w - EDGE - self.uptime.width, HEAD_Y + 7.5);
        }

        let (rows, card) = self.layout();
        let mut shapes = self.shapes.borrow_mut();
        if shapes.0 != self.version {
            *shapes = (self.version, Default::default());
        }
        let mut shape = |slot: usize, metric: usize, r: Rect, area: bool| -> Option<ID2D1PathGeometry> {
            if shapes.1[slot].is_none() { shapes.1[slot] = graph(dc, &self.history[metric], self.next, self.len, r, area); }
            shapes.1[slot].clone()
        };
        let px = gfx::foreground_pixel();
        let tile = |r: Rect, fill: f32, op: f32| {
            p.set(white(fill * op));
            gfx::fill_smooth(dc, r.x, r.y, r.w, r.h, super::card::RADIUS, brush);
            p.set(white(super::card::RIM_REST * op));
            gfx::draw_smooth(dc, r.x + px / 2.0, r.y + px / 2.0, r.w - px, r.h - px, super::card::RADIUS - px / 2.0, brush, px);
        };

        // Rows: name and value over the last minute; the selected one lit like a hovered row.
        let lop = self.body[0].0.get(now);
        if lop > 0.0 {
            let lm = panel::part_matrix(&self.body[0], Rect::new(rows[0].x, rows[0].y, LIST_W, rows[2].y + rows[2].h - rows[0].y), now);
            for (i, r) in rows.iter().enumerate() {
                let on = i == self.selected;
                p.with(panel::row_matrix(*r, self.rows[i].scale(now), 1.0, lm));
                tile(*r, if on { 0.105 } else { super::card::FILL_REST + 0.04 * self.rows[i].hover(now) }, lop);
                p.set(rgb(if on { gfx::T1 } else { gfx::T2 }, lop));
                self.names[i].draw(dc, brush, r.x + 12.0, r.y + 8.0);
                p.set(rgb(if self.values[i].text == "\u{2013}" { gfx::T3 } else { gfx::T1 }, lop));
                self.values[i].draw(dc, brush, r.x + r.w - 12.0 - self.values[i].width, r.y + 8.0);
                if let Some(g) = shape(i, i, Rect::new(r.x + 12.0, r.y + r.h - 22.0, r.w - 24.0, 13.0), false) {
                    p.set(if on { color(lop) } else { rgb(gfx::T3, lop) });
                    unsafe { dc.DrawGeometry(&g, brush, 1.25, round) };
                }
            }
        }

        // The graph card: heading, the last minute as an area, details along the bottom.
        let cop = self.body[1].0.get(now);
        if cop > 0.0 {
            p.with(panel::part_matrix(&self.body[1], card, now));
            tile(card, super::card::FILL_REST, cop);
            let (x, w) = (card.x + 14.0, card.w - 28.0);
            p.set(rgb(gfx::T1, cop));
            self.heading[0].draw(dc, brush, x, card.y + 11.0);
            p.set(rgb(gfx::T3, cop));
            self.heading[1].draw(dc, brush, x + w - self.heading[1].width, card.y + 12.5);
            let r = Rect::new(x, card.y + 38.0, w, card.h - 38.0 - 52.0);
            p.set(white(0.08 * cop));
            unsafe { dc.FillRectangle(&D2D_RECT_F { left: r.x, top: r.y + r.h, right: r.x + r.w, bottom: r.y + r.h + px }, brush) };
            if let Some(g) = shape(4, self.selected, r, true) {
                p.set(color(0.16 * cop));
                unsafe { dc.FillGeometry(&g, brush, None) };
            }
            if let Some(g) = shape(3, self.selected, r, false) {
                p.set(color(cop));
                unsafe { dc.DrawGeometry(&g, brush, 1.5, round) };
            }
            let column = w / 4.0;
            for (i, (label, value)) in self.details.iter().enumerate() {
                let cx = x + i as f32 * column;
                p.set(rgb(gfx::T3, cop));
                label.draw(dc, brush, cx, card.y + card.h - 44.0);
                p.set(rgb(gfx::T1, cop));
                value.draw(dc, brush, cx, card.y + card.h - 28.0);
            }
        }
        p.reset();
    }
}

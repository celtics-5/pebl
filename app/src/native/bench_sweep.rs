//! Per-frame CPU cost of the island's animations, driven through the main loop's per-frame calls at 240 Hz.
//! Run each alone (peak memory is per process): cargo test --release --lib -- --ignored --nocapture bench_
use super::*;
use std::time::Instant;
use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentThread, GetThreadTimes};
use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, WS_EX_NOREDIRECTIONBITMAP, WS_POPUP};
use windows::core::w;

const STEP: f64 = 1000.0 / 240.0;
const SCALE: f32 = 1.5;
const RUNS: usize = 21;

#[repr(C)]
#[derive(Default)]
struct Mem { cb: u32, faults: u32, peak_ws: usize, ws: usize, a: usize, b: usize, c: usize, d: usize, pagefile: usize, peak_pagefile: usize, private: usize }
#[link(name = "kernel32")]
unsafe extern "system" { fn K32GetProcessMemoryInfo(p: *mut core::ffi::c_void, m: *mut Mem, cb: u32) -> i32; }
fn mem() -> Mem {
    let mut m = Mem { cb: size_of::<Mem>() as u32, ..Default::default() };
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess().0, &mut m, m.cb) };
    m
}
fn cpu_ms() -> f64 {
    let (mut c, mut e, mut k, mut u) = Default::default();
    unsafe { GetThreadTimes(GetCurrentThread(), &mut c, &mut e, &mut k, &mut u).unwrap() };
    let t = |f: windows::Win32::Foundation::FILETIME| (u64::from(f.dwHighDateTime) << 32 | u64::from(f.dwLowDateTime)) as f64 / 1e4;
    t(k) + t(u)
}
fn ms(d: std::time::Duration) -> f64 { d.as_secs_f64() * 1e3 }

struct Sim { gfx: Gfx, island: Island, hwnd: windows::Win32::Foundation::HWND, timers: Vec<(Timer, f64)>, now: f64, was: (bool, bool, Option<Rect>), prev_h: f32 }
#[derive(Default)]
struct Stats { frames: Vec<f64>, draw: f64, layers: f64, cpu: f64, wall: f64, painted: u32 }

impl Sim {
    fn pump(&mut self) {
        loop {
            for (k, d) in self.island.timers.drain(..) {
                self.timers.retain(|(t, _)| *t != k);
                if let Some(d) = d { self.timers.push((k, self.now + d)); }
            }
            let Some(i) = self.timers.iter().position(|(_, at)| *at <= self.now) else { break };
            let (k, _) = self.timers.remove(i);
            self.island.on_timer(&self.gfx, k, self.now);
        }
        self.island.requests.clear();
    }
    fn run(&mut self, ms: f64) { let end = self.now + ms; while self.now < end { self.now += 4.0; self.pump(); } }
    fn hover(&mut self, h: bool) { self.island.set_hover(&self.gfx, h, self.now); self.pump(); }
    fn busy(&self) -> bool {
        let (i, n) = (&self.island, self.now);
        i.dirty_all || i.animating(n) || i.scrolling(n) || i.partial_motion(n).is_some() || self.was.0 || self.was.1 || self.was.2.is_some() || i.layer_dirty || i.dirty.w > 0.0
    }
    /// One pass of the main loop's per-frame work (timers, region, hot tile, damage, layers, draw).
    fn frame(&mut self, st: &mut Stats) {
        let t0 = Instant::now();
        self.now += STEP;
        let now = self.now;
        self.pump();
        let hwnd = self.hwnd;
        self.island.sync_region(&self.gfx, hwnd, false, now).unwrap();
        if self.island.hover && let Some((x, y)) = self.island.pointer { self.island.hover_tile(x, y, now); } else { self.island.clear_hot_tile(now); }
        let island = &mut self.island;
        let (animating, scrolling) = (island.animating(now), island.scrolling(now));
        let full = island.dirty_all || animating || self.was.0;
        let partial = island.partial_motion(now);
        let (win_w, win_h) = island.window();
        let paint_height = island.paint_height(/*NOW*/);
        let damage_height = paint_height.max(self.prev_h).min(win_h);
        let mut dirty = if full { Rect::new(0.0, 0.0, win_w, damage_height) } else { island.dirty };
        for r in [partial, self.was.2].into_iter().flatten() {
            if !full { dirty = dirty.union(r); }
        }
        let paint = dirty.w > 0.0 && dirty.h > 0.0;
        let layers = paint || island.layer_dirty || scrolling || self.was.1;
        let t1 = Instant::now();
        if layers { island.sync_layers(&self.gfx, now).unwrap(); }
        let t2 = Instant::now();
        if paint {
            self.gfx.draw(dirty, |dc| island.paint(&self.gfx, dc, dirty, now)).unwrap();
            self.prev_h = paint_height;
            st.painted += 1;
        } else if layers { self.gfx.commit().unwrap(); }
        let t3 = Instant::now();
        island.dirty_all = false;
        island.dirty = Rect::default();
        self.was = (animating, scrolling, partial);
        st.layers += ms(t2 - t1);
        st.draw += ms(t3 - t2);
        st.frames.push(ms(t3 - t0));
    }
    /// Frames until nothing moves (at least two, at most 2 s).
    fn measure(&mut self, st: &mut Stats) {
        let (c0, w0, start) = (cpu_ms(), Instant::now(), self.now);
        let n = st.frames.len();
        loop {
            self.frame(st);
            if (st.frames.len() - n >= 2 && !self.busy()) || self.now - start > 2000.0 { break; }
        }
        st.cpu += cpu_ms() - c0;
        st.wall += ms(w0.elapsed());
    }
}

fn median(v: &mut Vec<f64>) -> f64 { v.sort_by(|a, b| a.total_cmp(b)); v[v.len() / 2] }
fn p95(v: &[f64]) -> f64 { let mut v = v.to_vec(); v.sort_by(|a, b| a.total_cmp(b)); v[(v.len() * 95 / 100).min(v.len() - 1)] }

/// `setup` brings an idle island to the state before the measured part, `go` runs it (calling `measure`).
fn bench(name: &str, go: impl Fn(&mut Sim, &mut Stats)) {
    let window = unsafe { CreateWindowExW(WS_EX_NOREDIRECTIONBITMAP, w!("STATIC"), w!("sim"), WS_POPUP, 0, 0, 1020, 648, None, None, None, None).unwrap() };
    let mut gfx = Gfx::new(window).unwrap();
    gfx.resize(((WIN_W * SCALE) as u32, (WIN_H * SCALE) as u32), SCALE).unwrap();
    let base = mem();
    let (mut frames, mut mean, mut p, mut draw, mut layers, mut cpu, mut wall) = (vec![], vec![], vec![], vec![], vec![], vec![], vec![]);
    let (mut peak, mut ws, mut private) = (0, 0, 0);
    for run in 0..RUNS {
        let island = Island::new(&gfx, "#8ab4f8", Some(20.0), false).unwrap();
        let mut s = Sim { gfx, island, hwnd: window, timers: Vec::new(), now: 10000.0, was: (false, false, None), prev_h: WIN_H };
        s.island.set_window((WIN_W, WIN_H));
        s.island.sync_layers(&s.gfx, s.now).unwrap();
        s.run(3000.0);
        let mut st = Stats::default();
        go(&mut s, &mut st);
        if run > 0 {
            let n = st.frames.len() as f64;
            frames.push(n);
            mean.push(st.frames.iter().sum::<f64>() / n);
            p.push(p95(&st.frames));
            draw.push(st.draw / n);
            layers.push(st.layers / n);
            cpu.push(st.cpu);
            wall.push(st.wall);
            assert!(st.painted > 0 && st.draw > 0.0, "nothing was painted");
        }
        let m = mem();
        (peak, ws, private) = (m.peak_ws, m.ws, m.private);
        gfx = s.gfx;
    }
    let mb = |b: usize| b as f64 / 1048576.0;
    println!(
        "RESULT {name} frames {:.0} cpu_ms {:.1} wall_ms {:.1} mean_ms {:.3} p95_ms {:.3} draw_ms {:.3} layers_ms {:.3} | base ws {:.1} MB | peak ws {:.1} end ws {:.1} private {:.1} MB",
        median(&mut frames), median(&mut cpu), median(&mut wall), median(&mut mean), median(&mut p), median(&mut draw), median(&mut layers), mb(base.ws), mb(peak), mb(ws), mb(private)
    );
}

fn over_edge(s: &Sim) -> (f32, f32) { let r = s.island.island_rect(s.now); (r.x + r.w / 2.0, r.y + 2.0) }
fn opened(s: &mut Sim) { s.island.pointer = Some(over_edge(s)); s.hover(true); s.run(2000.0); }

#[test]
#[ignore]
fn bench_open() {
    bench("open", |s, st| { s.island.pointer = Some(over_edge(s)); s.hover(true); s.measure(st); });
}

#[test]
#[ignore]
fn bench_close() {
    bench("close", |s, st| { opened(s); s.island.pointer = None; s.hover(false); s.measure(st); });
}

#[test]
#[ignore]
fn bench_tile() {
    bench("tile", |s, st| {
        opened(s);
        let (c, b) = (s.island.content_rect(s.now), super::super::card::Card::clip_box());
        let z = s.island.zoom_now(s.now);
        let at = (c.x + (b.x + b.w / 2.0) * z, c.y + (b.y + b.h / 2.0) * z);
        let hit = s.island.card_hit(at.0, at.1, s.now);
        assert!(hit.is_some());
        s.island.pointer = Some(at);
        s.island.set_pointer(hit, None, s.now);
        s.measure(st);
        s.island.pointer = Some(over_edge(s));
        s.island.set_pointer(None, None, s.now);
        s.measure(st);
    });
}

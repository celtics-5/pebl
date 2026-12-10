//! Replays hover-out/hover-in sequences on a simulated clock and checks the title and waveform: nothing invisible
//! travels, nothing jumps, pops or is cut off, and the title never crosses the waveform.
//! `cargo test --release --lib -- --ignored --nocapture _sweep`

use super::*;
use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, WS_EX_NOREDIRECTIONBITMAP, WS_POPUP};
use windows::core::w;

struct Sim { gfx: Gfx, island: Island, timers: Vec<(Timer, f64)>, now: f64 }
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
}

/// Samples every 8 ms after the pointer returns, over many return times: nothing invisible travels, nothing jumps,
/// and the visible title and waveform never overlap.
#[test]
#[ignore]
fn hover_sweep() {
    let window = || unsafe { CreateWindowExW(WS_EX_NOREDIRECTIONBITMAP, w!("STATIC"), w!("sim"), WS_POPUP, 0, 0, WIN_W as i32, WIN_H as i32, None, None, None, None).unwrap() };
    let gfx = Gfx::new(window()).unwrap();
    let mut bad = Faults::new();
    let mut overhang = 0.0f32;
    let long = "A very long song title that goes on and on, far past twice the width of the whole open card, then some more";
    for (status, title) in [("Paused", "A fairly long song title"), ("Playing", "A fairly long song title"), ("Paused", long), ("Playing", long), ("None", "")] {
        let name = format!("{status}{}", if title == long { " long" } else { "" });
        for flow in ["plain", "clip", "find", "findq", "clipx", "esc", "lens", "calc", "calcq", "calcesc"] {
            let mut back = 4.0;
            while back <= 1800.0 {
                let island = Island::new(&gfx, "#8ab4f8", Some(20.0), false).unwrap();
                let mut s = Sim { gfx: Gfx::new(window()).unwrap(), island, timers: Vec::new(), now: 10000.0 };
                if status != "None" {
                    let media = MediaState { has_session: true, title: Some(title.into()), artist: Some("Artist".into()), playback_status: Some(status.into()), ..Default::default() };
                    s.island.set_media(&s.gfx, media, s.now);
                }
                s.run(3000.0);
                s.hover(true);
                s.run(1500.0);
                match flow {
                    "clip" => { s.island.open_panel(s.now); s.run(1500.0); }
                    "clipx" => { s.island.open_panel(s.now); s.run(1500.0); s.island.close_panel(false, s.now); s.pump(); s.run(200.0); }
                    "findq" => { s.island.open_find(s.now); s.run(1500.0); }
                    "calcq" => { s.island.open_calc(s.now); s.run(1500.0); }
                    "calc" => { s.island.open_calc(s.now); s.run(1500.0); s.island.close_calc(false, s.now); s.pump(); s.run(8.0); }
                    "calcesc" => { s.island.open_calc(s.now); s.run(1500.0); s.island.close_calc(false, s.now); s.pump(); s.run(200.0); }
                    "find" => { s.island.open_find(s.now); s.run(1500.0); s.island.close_find(false, s.now); s.pump(); s.run(8.0); }
                    "esc" => { s.island.open_find(s.now); s.run(1500.0); s.island.close_find(false, s.now); s.pump(); s.run(200.0); }
                    "lens" => { s.island.open_lens(&s.gfx, (2560.0, 1400.0), s.now); s.pump(); s.run(1500.0); s.island.close_lens(s.now); s.pump(); s.run(300.0); }
                    _ => {}
                }
                // Out, back in after `back`, and out again after the same time.
                for (step, hover, length) in [("out", false, back), ("in", true, back), ("out again", false, 1100.0)] {
                    let label = format!("{name} {flow} {step}");
                    let lens = flow == "lens" && step == "out";
                    overhang = overhang.max(watch(&mut s, hover, lens, length, &label, back, &mut bad));
                }
                back += 12.0;
            }
        }
    }
    for (k, (n, first)) in &bad { println!("{k}: {n} frames; first {first}"); }
    println!("widest title past the media square while visible on the open card: {overhang:.1} DIPs");
    assert!(bad.is_empty(), "{} kinds of fault", bad.len());
}

/// Every way of shrinking lands on its target without passing it (closing has no bounce).
#[test]
#[ignore]
fn close_sweep() {
    let window = || unsafe { CreateWindowExW(WS_EX_NOREDIRECTIONBITMAP, w!("STATIC"), w!("sim"), WS_POPUP, 0, 0, WIN_W as i32, WIN_H as i32, None, None, None, None).unwrap() };
    let gfx = Gfx::new(window()).unwrap();
    for flow in ["card", "clip", "find", "calc", "lens", "lens to card", "clip to card"] {
        let island = Island::new(&gfx, "#8ab4f8", Some(20.0), false).unwrap();
        let mut s = Sim { gfx: Gfx::new(window()).unwrap(), island, timers: Vec::new(), now: 10000.0 };
        s.run(1000.0);
        s.hover(true);
        let (end, w) = (s.island.isl_w.end_time(), &s.island.isl_w);
        assert!(w.moving(end - 1.0) && !w.moving(end) && w.get((s.now + end) / 2.0) > w.target(), "open spring");
        s.run(1500.0);
        match flow {
            "clip" | "clip to card" => s.island.open_panel(s.now),
            "find" => s.island.open_find(s.now),
            "calc" => s.island.open_calc(s.now),
            "lens" | "lens to card" => {
                s.island.open_lens(&s.gfx, (2560.0, 1400.0), s.now);
                let (end, w) = (s.island.isl_w.end_time(), &s.island.isl_w);
                assert!(w.moving(end - 1.0) && !w.moving(end) && w.get((s.now + end) / 2.0) > w.target(), "open spring");
            }
            _ => {}
        }
        s.pump();
        s.run(1500.0);
        match flow {
            "lens" | "lens to card" => {
                s.island.close_lens(s.now);
                s.pump();
                s.run(300.0);
                s.island.unpinned(&s.gfx, flow == "lens to card", s.now);
                s.pump();
            }
            "clip to card" => { s.island.close_panel(false, s.now); s.pump(); }
            _ => s.hover(false),
        }
        let to = (s.island.isl_w.target(), s.island.isl_h.target());
        let lead = if to.1 == IDLE.1 { f64::from(CLOSE_FADE_LEAD_MS) } else { 0.0 };
        assert!(!s.island.isl_h.moving(s.now + lead + 753.0), "{flow}");
        if flow == "card" {
            let during_fade = s.now + lead - 1.0;
            assert_eq!(s.island.isl_h.get(during_fade), s.island.isl_h.get(s.now));
            assert!((0.0..1.0).contains(&s.island.card.media_opacity(during_fade)));
            assert!(s.island.isl_h.get(s.now + lead + 20.0) < s.island.isl_h.get(s.now));
        }
        let mut low = (f32::MAX, f32::MAX);
        for _ in 0..300 {
            s.run(4.0);
            low = (low.0.min(s.island.isl_w.get(s.now)), low.1.min(s.island.isl_h.get(s.now)));
        }
        let past = (to.0 - low.0, to.1 - low.1);
        println!("{flow}: to {to:?}, passed it by {past:?}");
        // Leaving never overshoots (Ease::Close has no bounce).
        assert!(past.0 > -0.01 && past.0 < 0.01 && past.1 > -0.01 && past.1 < 0.01, "{flow}");
        assert_eq!((s.island.isl_w.get(s.now), s.island.isl_h.get(s.now)), to, "{flow}");
        if flow == "card" {
            let check_turn = |s: &mut Sim, open| {
                let current = s.island.isl_w.get(s.now);
                let before = current - s.island.isl_w.get(s.now - 1.0);
                s.hover(open);
                let after = s.island.isl_w.get(s.now + 1.0) - current;
                assert_eq!(s.island.isl_w.get(s.now), current);
                assert!(before.abs() > 0.1 && (before - after).abs() < 0.1, "{before} -> {after}");
            };
            s.hover(true);
            s.run(120.0);
            check_turn(&mut s, false);
            s.run(120.0);
            check_turn(&mut s, true);
            s.run(1000.0);
            assert!((s.island.isl_w.get(s.now) - super::super::card::HOME_W * s.island.zoom_now(s.now)).abs() < 0.01);
        }
    }
}

#[test]
#[ignore]
fn waveform_geometry_sweep() {
        let hwnd = unsafe { CreateWindowExW(WS_EX_NOREDIRECTIONBITMAP, w!("STATIC"), w!("sim"), WS_POPUP, 0, 0, WIN_W as i32, WIN_H as i32, None, None, None, None).unwrap() };
        let gfx = Gfx::new(hwnd).unwrap();
        let island = Island::new(&gfx, "#8ab4f8", Some(20.0), false).unwrap();
        let mut s = Sim { gfx, island, timers: Vec::new(), now: 10000.0 };
        s.island.set_media(&s.gfx, MediaState {
            has_session: true, title: Some("Waveform check".into()), playback_status: Some("Playing".into()),
            ..Default::default()
        }, s.now);
        s.run(1500.0);
        let wave = s.island.wave_bounds(s.now);
        assert_eq!(s.island.bars.len(), 6);
        assert_eq!(WAVE_AMPS, [0.85, 0.95, 1.0, 1.0, 0.95, 0.85]);
        assert_eq!(s.island.island_rect(s.now).w, 210.5);
        assert_eq!(wave.w, 14.5);
        assert_eq!(s.island.title_box(s.now).x - wave.x - wave.w, 2.0);
        s.hover(true);
        s.run(1500.0);
        assert_eq!(s.island.wave_bounds(s.now).w, 28.0);
        let start = s.island.wave_left.get(s.now);
        s.hover(false);
        let lead = f64::from(CLOSE_FADE_LEAD_MS);
        assert_eq!(s.island.wave_left.get(s.now + lead), start);
        assert_eq!(s.island.bar_w.get(s.now + lead), 3.0);
        let during = s.now + lead + 100.0;
        assert!(s.island.wave_left.get(during) > start); // it slides right to the dormant pill
        assert!(s.island.wave_left.get(during) < s.island.wave_left.target());
        assert!(s.island.wave_left.end_time() < s.island.isl_w.end_time());
        let mut previous = s.island.title_box(s.now).y;
        let mut velocity = 0.0f32;
        let mut peak = (0.0f32, 0);
        for ms in (4..=900).step_by(4) {
            let y = s.island.title_box(s.now + f64::from(ms)).y;
            let next = y - previous;
            if (next - velocity).abs() > peak.0 {
                peak = ((next - velocity).abs(), ms);
            }
            (previous, velocity) = (y, next);
        }
        println!("biggest vertical step change {peak:?} (DIPs per 4 ms frame, ms)");
        assert!(peak.0 < 0.4, "title visibly changes speed during close: {peak:?}");
        s.run(1000.0);
        assert_eq!(s.island.wave_bounds(s.now).w, 14.5);
        assert_eq!(s.island.island_rect(s.now).w, 210.5);
}

/// A drag along the progress bar on the open card: the time follows each move, old reports can't pull it back.
#[test]
#[ignore]
fn drag_sweep() {
    let window = || unsafe { CreateWindowExW(WS_EX_NOREDIRECTIONBITMAP, w!("STATIC"), w!("sim"), WS_POPUP, 0, 0, WIN_W as i32, WIN_H as i32, None, None, None, None).unwrap() };
    let gfx = Gfx::new(window()).unwrap();
    let island = Island::new(&gfx, "#8ab4f8", Some(20.0), false).unwrap();
    let mut s = Sim { gfx: Gfx::new(window()).unwrap(), island, timers: Vec::new(), now: 10000.0 };
    let media = MediaState { has_session: true, title: Some("Song".into()), playback_status: Some("Playing".into()), can_toggle_play_pause: true, can_seek: true, position_secs: Some(10.0), duration_secs: Some(200.0), ..Default::default() };
    s.island.set_media(&s.gfx, media.clone(), s.now);
    s.hover(true);
    s.run(1500.0);
    // The bar's left end, in window coordinates, and a point on its row.
    let left = s.island.content_rect(s.now).x + super::PLAYER_LEFT + 9.0;
    let y = s.island.content_rect(s.now).y + 8.0 + 82.0;
    assert_eq!(s.island.card_hit(left + 34.0, y, s.now), Some(super::super::card::Hit::Seek));
    assert_eq!(s.island.card_hit(left + 34.0, y - 7.0, s.now), Some(super::super::card::Hit::Seek), "easy to catch");
    s.island.dirty = Default::default();
    for (x, secs) in [(0.0, 0), (17.0, 50), (34.0, 100), (90.0, 200), (-40.0, 0), (51.0, 150)] {
        s.island.seek_drag(&s.gfx, left + x, s.now);
        assert_eq!(s.island.card.shown_secs(), secs, "at {x}");
        assert!(s.island.dirty.w > 0.0 && s.island.dirty.w < 200.0, "only the bar's row repaints");
        s.island.dirty = Default::default();
    }
    // Held: playing on and fresh reports don't move it.
    s.run(2500.0);
    s.island.set_media(&s.gfx, MediaState { position_secs: Some(14.0), ..media.clone() }, s.now);
    assert_eq!(s.island.card.shown_secs(), 150);
    assert_eq!(s.island.end_seek(&s.gfx, left + 51.0, s.now), Some(150.0));
    assert!(!s.island.seeking());
    // The player's old position arrives late: ignored; then it catches up and counts on.
    s.island.set_media(&s.gfx, MediaState { position_secs: Some(15.0), ..media.clone() }, s.now + 100.0);
    assert_eq!(s.island.card.shown_secs(), 150);
    s.run(1200.0);
    s.island.set_media(&s.gfx, MediaState { position_secs: Some(151.2), ..media.clone() }, s.now);
    s.run(1000.0);
    assert!((152..=153).contains(&s.island.card.shown_secs()), "{}", s.island.card.shown_secs());
    // A click on pause freezes at once, whatever an old report says; resuming goes on from there.
    s.island.ask_toggle(&s.gfx, s.now);
    let frozen = s.island.card.shown_secs();
    s.island.set_media(&s.gfx, MediaState { position_secs: Some(20.0), ..media.clone() }, s.now + 50.0);
    s.run(1500.0);
    assert_eq!(s.island.card.shown_secs(), frozen);
    s.island.ask_toggle(&s.gfx, s.now);
    s.run(1100.0);
    assert!((frozen + 1..=frozen + 2).contains(&s.island.card.shown_secs()));
    // A new track drops the drag.
    s.island.seek_drag(&s.gfx, left + 10.0, s.now);
    s.island.set_media(&s.gfx, MediaState { title: Some("Next".into()), position_secs: Some(0.0), ..media }, s.now);
    assert_eq!(s.island.end_seek(&s.gfx, left + 10.0, s.now), None);
}

/// The calculator by its buttons, mouse and keyboard: back returns to the card, the display follows the keys, "=" fills
/// the history without copying, copies happen once and say so, units are picked by clicking, Clear takes two presses and
/// gives up by itself, nothing is left pending once closed, the history survives closing and the trace never holds its
/// text.
#[test]
#[ignore]
fn calc_sweep() {
    use super::super::calc::{CalcPanel, Hot};
    const ENTER: u16 = 0x0D;
    const ESC: u16 = 0x1B;
    const UP: u16 = 0x26;
    const DOWN: u16 = 0x28;
    fn requests(s: &mut Sim) -> Vec<Request> {
        let r = std::mem::take(&mut s.island.requests);
        s.pump();
        r
    }
    /// A click in the middle of an element.
    #[track_caller]
    fn click(s: &mut Sim, hot: Hot) -> Vec<Request> {
        let i = s.island.content_rect(s.now);
        // (calc_hit sets this too; the middle depends on it.)
        s.island.calc.size.set((i.w, i.h));
        let (x, y) = s.island.calc.center(hot, s.now);
        assert_eq!(s.island.calc_hit(i.x + x, i.y + y, s.now), Some(hot), "at {x},{y}");
        if let Some(action) = s.island.calc.click(hot, s.now) {
            s.island.calc_action(action, s.now);
        }
        s.island.after_panel_input(s.now);
        requests(s)
    }
    #[track_caller]
    fn tap(s: &mut Sim, keys: &str) {
        for c in keys.chars() {
            assert_eq!(click(s, CalcPanel::key_for(c)), vec![], "keys never copy");
            s.run(40.0);
        }
    }
    fn key(s: &mut Sim, vk: u16, ctrl: bool) -> Vec<Request> {
        if let Some(action) = s.island.calc.key(vk, ctrl, s.now) {
            s.island.calc_action(action, s.now);
        }
        requests(s)
    }
    fn typed(s: &mut Sim, text: &str) {
        key(s, 0x2E, false);
        for c in text.chars() {
            s.island.calc.type_char(c, s.now);
        }
    }
    fn trace(s: &Sim) -> String {
        s.island.calc.record(s.island.content_rect(s.now), s.now)
    }
    #[track_caller]
    fn has(s: &Sim, field: &str) {
        assert!(trace(s).contains(field), "{field} not in {}", trace(s));
    }
    #[track_caller]
    fn shows(s: &Sim, line: &str, big: &str) {
        assert_eq!(s.island.calc.shown(), [line, big]);
    }
    fn pending(s: &Sim) -> bool {
        s.timers.iter().any(|(t, _)| matches!(t, Timer::DropCalc | Timer::CalcCopied | Timer::CalcDisarm | Timer::Caret))
    }
    let copy = |text: &str| vec![Request::CalcCopy(text.into())];
    let window = || unsafe { CreateWindowExW(WS_EX_NOREDIRECTIONBITMAP, w!("STATIC"), w!("sim"), WS_POPUP, 0, 0, WIN_W as i32, WIN_H as i32, None, None, None, None).unwrap() };
    let gfx = Gfx::new(window()).unwrap();
    let island = Island::new(&gfx, "#8ab4f8", Some(20.0), false).unwrap();
    let mut s = Sim { gfx: Gfx::new(window()).unwrap(), island, timers: Vec::new(), now: 10000.0 };
    s.run(1000.0);
    s.hover(true);
    s.run(1500.0);
    // The button under the media square.
    let c = s.island.content_rect(s.now);
    assert_eq!(s.island.card_hit(c.x + 342.0, c.y + 167.0, s.now), Some(super::super::card::Hit::Calc));
    s.island.open_calc(s.now);
    assert!(requests(&mut s).contains(&Request::CalcOpen(true)));
    s.run(200.0);
    s.run(1300.0);
    assert_eq!(s.island.content_rect(s.now).h, CLIP_H);
    shows(&s, "", "0");

    // Back, where every panel has it, returns to the open card.
    assert_eq!(s.island.calc.center(Hot::Back, s.now), (34.0, 27.0));
    assert!(click(&mut s, Hot::Back).contains(&Request::CalcOpen(false)));
    assert!(!s.island.calc_open() && s.island.hover);
    s.run(40.0);
    s.run(260.0);
    s.run(1200.0);
    assert_eq!(s.island.content_rect(s.now).h, EXP_H);
    s.island.open_calc(s.now);
    s.pump();
    s.run(1500.0);

    // The history before there is any.
    click(&mut s, Hot::History);
    s.run(1200.0);
    has(&s, "\"kn\":0,");
    has(&s, "\"khistory\":1,\"karmed\":0");
    assert_eq!(key(&mut s, DOWN, false), vec![]);
    click(&mut s, Hot::History);
    s.run(600.0);
    has(&s, "\"khistory\":0");

    tap(&mut s, "1+2");
    shows(&s, "= 3", "1+2");
    tap(&mut s, "=");
    shows(&s, "1+2", "3");
    has(&s, "\"kn\":1,\"kvalid\":1,\"kans\":1");
    tap(&mut s, "*");
    s.run(500.0);
    tap(&mut s, "4");
    shows(&s, "= 12", "3\u{d7}4");
    assert_eq!(key(&mut s, ENTER, false), copy("12"), "Enter works it out and copies");
    assert_eq!(key(&mut s, ENTER, false), vec![], "one copy at a time");
    s.island.calc_copied(true, s.now);
    s.run(600.0);
    has(&s, "\"kflash\":1.000");
    s.run(1200.0);
    has(&s, "\"kflash\":0.000");
    tap(&mut s, "80+15%");
    shows(&s, "= 92", "80+15%");
    assert_eq!(click(&mut s, Hot::Result), copy("92"));
    s.island.calc_copied(false, s.now);
    tap(&mut s, "A");
    shows(&s, "", "0");
    for (keys, line, big) in [
        ("(2+3)^2", "= 25", "(2+3)^2"),
        ("A5+*2", "= 10", "5\u{d7}2"),
        ("A6*-2", "= \u{2212}12", "6\u{d7}\u{2212}2"),
        ("A7n", "", "\u{2212}7"),
        ("n", "", "7"),
        ("A9-4n", "= 13", "9+4"),
        ("A.5.2", "", "0.52"),
        ("Ar16)", "= 4", "\u{221a}(16)"),
        ("Ar<", "", "0"),
        ("A12+", "= 12", "12+"),
    ] {
        tap(&mut s, keys);
        shows(&s, line, big);
    }
    has(&s, "\"kn\":2,\"kvalid\":0");
    tap(&mut s, "=A1/0");
    has(&s, "\"kn\":2,\"kvalid\":0");

    // Units by clicking.
    tap(&mut s, "A180c");
    shows(&s, "= 5.90551181102 ft", "180");
    s.run(900.0);
    tap(&mut s, "=");
    shows(&s, "180 cm to ft", "5.90551181102 ft");
    click(&mut s, Hot::Side(false));
    s.run(60.0);
    s.run(900.0);
    click(&mut s, Hot::Group(1));
    s.run(300.0);
    click(&mut s, Hot::Unit(1));
    shows(&s, "= 82.2222222222 C", "180");
    click(&mut s, Hot::Side(true));
    s.run(900.0);
    click(&mut s, Hot::Unit(0));
    s.run(900.0);
    click(&mut s, Hot::Side(false));
    s.run(900.0);
    click(&mut s, Hot::Group(4));
    click(&mut s, Hot::Unit(0));
    shows(&s, "= 111.846814603 mph", "180");
    tap(&mut s, "c");
    has(&s, "\"kconv\":0");

    // The keyboard.
    typed(&mut s, "180 cm to feet");
    shows(&s, "= 5.90551181102 ft", "180 cm to feet");
    s.island.calc.type_char('=', s.now);
    typed(&mut s, "20% of 450");
    s.island.calc.type_char('=', s.now);
    typed(&mut s, "1234567.891*987654.321");
    s.run(400.0);
    s.island.calc.type_char('=', s.now);
    has(&s, "\"kn\":4,");

    // The history: the arrows open it, newest on top.
    for (vk, selected) in [(DOWN, 0), (DOWN, 1), (DOWN, 2), (DOWN, 3), (DOWN, 3), (UP, 2), (UP, 1), (UP, 0), (UP, -1), (UP, -1), (DOWN, 0), (DOWN, 1)] {
        key(&mut s, vk, false);
        has(&s, &format!("\"ksel\":{selected},"));
        s.run(20.0);
    }
    s.run(900.0);
    // The second row is the second newest.
    assert_eq!(key(&mut s, ENTER, false), copy("90"));
    s.island.calc_copied(true, s.now);
    s.run(600.0);
    key(&mut s, ENTER, true);
    has(&s, "\"khistory\":0");
    shows(&s, "= 90", "20% of 450");
    s.run(900.0);
    click(&mut s, Hot::History);
    s.run(100.0);
    s.run(900.0);
    assert_eq!(click(&mut s, Hot::Row(2)), copy("5.90551181102 ft"));
    s.island.calc_copied(true, s.now);
    // A key leaves the history.
    tap(&mut s, "A");
    has(&s, "\"khistory\":0");

    // Clear: armed, gives up by itself; pressed twice, deletes.
    s.run(900.0);
    click(&mut s, Hot::History);
    s.run(900.0);
    click(&mut s, Hot::Clear);
    s.run(500.0);
    has(&s, "\"kn\":4,");
    has(&s, "\"karmed\":1");
    s.run(2600.0);
    has(&s, "\"karmed\":0");
    has(&s, "\"kn\":4,");
    s.run(900.0);
    click(&mut s, Hot::Clear);
    s.run(600.0);
    click(&mut s, Hot::Clear);
    has(&s, "\"kn\":0,");
    has(&s, "\"karmed\":0");
    s.run(70.0);
    s.run(1200.0);
    assert!(!pending(&s), "{:?}", s.timers);
    let i = s.island.content_rect(s.now);
    s.island.calc.size.set((i.w, i.h));
    let (x, y) = s.island.calc.center(Hot::Clear, s.now);
    assert_eq!(s.island.calc_hit(i.x + x, i.y + y, s.now), None, "nothing to clear");
    click(&mut s, Hot::History);

    // 48 characters, and a longer paste not at all.
    typed(&mut s, &"1".repeat(60));
    assert_eq!(s.island.calc.shown()[1].len(), 48);
    typed(&mut s, "");
    s.island.calc.paste(&"2".repeat(49), s.now);
    shows(&s, "", "0");
    typed(&mut s, "180 cm to feet");
    s.island.calc.type_char('=', s.now);
    click(&mut s, Hot::History);
    s.run(900.0);
    for secret in ["90551", "feet", " ft"] {
        assert!(!trace(&s).contains(secret), "{secret}");
    }
    // Closed with Clear armed and the history up: nothing stays pending.
    click(&mut s, Hot::Clear);
    s.run(600.0);
    assert!(key(&mut s, ESC, false).contains(&Request::CalcOpen(false)));
    s.run(32.0);
    s.run(1500.0);
    assert!(!pending(&s), "{:?}", s.timers);
    assert!(!s.island.animating(s.now));
    // A copy answered after closing says nothing.
    s.island.calc_copied(true, s.now);
    s.pump();
    assert!(!pending(&s));
    // The history is still there; leaving with the pointer closes the panel.
    s.island.open_calc(s.now);
    s.pump();
    s.run(1500.0);
    has(&s, "\"kn\":1,");
    has(&s, "\"khistory\":0,\"karmed\":0");
    shows(&s, "", "0");
    s.hover(false);
    assert!(!s.island.calc_open());
    s.run(1500.0);
    assert!(!s.island.animating(s.now));
}

/// The clipboard panel's Clear: inert and faint with nothing to delete, two-step otherwise, disarmed if the history
/// empties under it.
#[test]
#[ignore]
fn clip_sweep() {
    use super::super::clip::{Action, Hot};
    let window = || unsafe { CreateWindowExW(WS_EX_NOREDIRECTIONBITMAP, w!("STATIC"), w!("sim"), WS_POPUP, 0, 0, WIN_W as i32, WIN_H as i32, None, None, None, None).unwrap() };
    let gfx = Gfx::new(window()).unwrap();
    let island = Island::new(&gfx, "#8ab4f8", Some(20.0), false).unwrap();
    let mut s = Sim { gfx: Gfx::new(window()).unwrap(), island, timers: Vec::new(), now: 10000.0 };
    let history = |empty| crate::clipboard::Settings { paused: false, skip_private: false, limit: 50, last_skip: None, empty };
    s.run(1000.0);
    s.hover(true);
    s.run(1500.0);
    s.island.open_panel(s.now);
    s.pump();
    // The button's middle: it ends 68 short of the card's right edge.
    let clear = |s: &Sim| s.island.panel.hit(520.0 - 68.0 - 14.0, 27.0, s.now);
    assert_eq!(clear(&s), None, "nothing known yet");
    s.island.set_clip_settings(history(true), s.now);
    s.run(1500.0);
    assert_eq!(clear(&s), None);
    s.island.set_clip_settings(history(false), s.now);
    s.run(600.0);
    assert_eq!(clear(&s), Some(Hot::Clear));
    assert_eq!(s.island.panel.click(Hot::Clear, 0.0, s.now), None, "armed");
    assert!(s.island.panel.clear_timer_due().is_some());
    assert_eq!(s.island.panel.click(Hot::Clear, 0.0, s.now), Some(Action::Clear));
    // Armed, then the last entry is deleted by itself.
    s.island.panel.click(Hot::Clear, 0.0, s.now);
    s.island.set_clip_settings(history(true), s.now);
    assert!(s.island.panel.clear_timer_due().is_none());
    assert_eq!(clear(&s), None);
    s.run(1500.0);
    assert!(!s.island.animating(s.now));
}

/// The open card's buttons in their places, and the countdown timer: set, started, paused and cancelled on the card's
/// tile, with more on the panel behind its corner (one shared time, steps down to 15 s); on the idle row clear of
/// everything with its divider, with and without music; one wake a second while it can be seen and only the end
/// otherwise; right after a sleep; its end pinned open until dismissed, whatever hides or shows the island; nothing
/// pending without one.
#[test]
#[ignore]
fn timer_sweep() {
    use super::super::card::Hit;
    use super::super::countdown::{Hot, Spot, State, label};
    /// Runs the clock, collecting what the island asks for and counting the countdown's wakes.
    fn go(s: &mut Sim, ms: f64) -> (Vec<Request>, u32) {
        let (mut asked, mut wakes, end) = (Vec::new(), 0, s.now + ms);
        loop {
            for (k, d) in s.island.timers.drain(..) {
                s.timers.retain(|(t, _)| *t != k);
                if let Some(d) = d { s.timers.push((k, s.now + d)); }
            }
            asked.append(&mut s.island.requests);
            if let Some(i) = s.timers.iter().position(|(_, at)| *at <= s.now) {
                let (k, _) = s.timers.remove(i);
                wakes += u32::from(k == Timer::Countdown);
                s.island.on_timer(&s.gfx, k, s.now);
                continue;
            }
            if s.now >= end { return (asked, wakes); }
            s.now += 4.0;
        }
    }
    /// When the countdown's timer is due.
    fn due(s: &mut Sim) -> Option<f64> {
        let _ = go(s, 0.0);
        s.timers.iter().find(|(t, _)| *t == Timer::Countdown).map(|(_, at)| at - s.now)
    }
    #[track_caller]
    fn click(s: &mut Sim, hot: Hot) -> Vec<Request> {
        let r = s.island.countdown_panel.place(hot);
        let (i, z) = (s.island.content_rect(s.now), s.island.zoom_now(s.now));
        assert_eq!(s.island.countdown_hit(i.x + (r.x + r.w / 2.0) * z, i.y + (r.y + r.h / 2.0) * z, s.now), Some(hot));
        let action = s.island.countdown_panel.click(hot);
        s.island.countdown_action(action, s.now);
        go(s, 0.0).0
    }
    /// A click on one of the card tile's controls, found where it is drawn.
    #[track_caller]
    fn tile(s: &mut Sim, spot: Spot) -> Vec<Request> {
        let (c, b, r) = (s.island.content_rect(s.now), super::super::card::Card::timer_box(), s.island.tile.rect_of(spot));
        // A control's centre; the empty space by a corner. The open card is drawn `zoom` times larger.
        let (px, py) = if spot == Spot::Expand { (4.0, 4.0) } else { (r.x + r.w / 2.0, r.y + r.h / 2.0) };
        let z = s.island.zoom_now(s.now);
        let (x, y) = (c.x + (b.x + px) * z, c.y + (b.y + py) * z);
        assert_eq!(s.island.card_hit(x, y, s.now), Some(Hit::Timer(spot)), "at {x},{y}");
        s.island.set_pointer(Some(Hit::Timer(spot)), None, s.now);
        s.island.tile_click(spot, s.now);
        go(s, 0.0).0
    }
    fn left(s: &Sim) -> f64 {
        s.island.countdown.left(s.now + s.island.slept)
    }
    /// The idle row now: the time left is clear of the title and the temperature, and keeps its place beside the clock.
    #[track_caller]
    fn clear_of_everything(s: &Sim) {
        let (i, n) = (&s.island, s.now);
        if i.hover || i.left_op.get(n) < 0.05 {
            return;
        }
        let (c, t) = (i.content_rect(n), i.left_rect(n));
        let clock = c.x + c.w - i.clock_inset.get(n) - i.clock_text.width;
        // It waits in its place while the clock comes in to it (and bounces a few DIPs past); at rest 12 apart.
        let gap = clock - (t.x + t.w);
        assert!(gap >= 10.0, "the clock reaches it: {gap} at {n}");
        if !i.isl_w.moving(n) {
            assert!((17.0..21.0).contains(&gap), "beside the clock: {gap} at {n}");
        }
        let title = i.title_box(n);
        if i.track_op.get(n) > 0.15 && title.y < t.y + t.h - 2.0 {
            assert!(title.x + title.w <= t.x - 4.0, "title {} time {} at {n}", title.x + title.w, t.x);
        }
        if i.weather_op.get(n) > 0.15 {
            assert!(c.x + i.weather_left.get(n) + i.weather_text.width <= t.x - 4.0, "temperature at {n}");
        }
        assert!(t.x >= c.x + 8.0 && t.x + t.w <= c.x + c.w);
        // The divider stands midway, three quarters of the idle height, centred on it.
        if !i.isl_w.moving(n) {
            let middle = (t.x + t.w + clock) / 2.0;
            assert!(middle - (t.x + t.w) >= 7.0 && clock - middle >= 7.0);
            assert_eq!((IDLE.1 * 7.0 / 8.0 - IDLE.1 / 8.0, (IDLE.1 * 7.0 / 8.0 + IDLE.1 / 8.0) / 2.0), (27.0, IDLE.1 / 2.0));
        }
    }
    fn watch_idle(s: &mut Sim, ms: f64) {
        let end = s.now + ms;
        while s.now < end {
            let _ = go(s, 8.0);
            clear_of_everything(s);
        }
    }
    let window = || unsafe { CreateWindowExW(WS_EX_NOREDIRECTIONBITMAP, w!("STATIC"), w!("sim"), WS_POPUP, 0, 0, WIN_W as i32, WIN_H as i32, None, None, None, None).unwrap() };
    let gfx = Gfx::new(window()).unwrap();
    let island = Island::new(&gfx, "#8ab4f8", Some(20.0), false).unwrap();
    let mut s = Sim { gfx: Gfx::new(window()).unwrap(), island, timers: Vec::new(), now: 10000.0 };
    let music = MediaState { has_session: true, title: Some("A very long song title that fills all the room it is given and more".into()), artist: Some("Artist".into()), playback_status: Some("Paused".into()), can_toggle_play_pause: true, ..Default::default() };
    s.island.set_media(&s.gfx, music.clone(), s.now);
    s.run(3000.0);
    assert_eq!(due(&mut s), None, "no countdown, no wakes");
    assert_eq!(s.island.isl_w.get(s.now), IDLE_WIDE * IDLE_ZOOM);

    // The card: Clipboard, Search files and Calculator down the right; Timer under the media square.
    s.hover(true);
    s.run(1500.0);
    assert!((s.island.content_rect(s.now).h - CARD_H).abs() < 0.01);
    // The Timer tile: the time's two parts and its controls hit as themselves; anywhere else on it opens the panel.
    let (c, tb) = (s.island.content_rect(s.now), crate::native::card::Card::timer_box());
    // Content layout to window: the open card is drawn `zoom` times larger about its top-left.
    let at = |s: &mut Sim, x: f32, y: f32| { let z = s.island.zoom_now(s.now); s.island.card_hit(c.x + (tb.x + x) * z, c.y + (tb.y + y) * z, s.now) };
    for spot in [Spot::Minutes, Spot::Seconds, Spot::Less, Spot::Main, Spot::More] {
        let r = s.island.tile.rect_of(spot);
        assert_eq!(at(&mut s, r.x + r.w / 2.0, r.y + r.h / 2.0), Some(Hit::Timer(spot)), "{spot:?}");
    }
    for (x, y) in [(4.0, 4.0), (tb.w - 4.0, 4.0), (4.0, tb.h - 4.0), (tb.w - 4.0, tb.h - 4.0)] {
        assert_eq!(at(&mut s, x, y), Some(Hit::Timer(Spot::Expand)), "at {x},{y}");
    }

    // Set on the tile: minutes by default, 15 s after a click on the seconds; never under 15 s.
    assert_eq!(s.island.tile.shown(), "5:00");
    for (spot, shown) in [
        (Spot::More, "6:00"), (Spot::Less, "5:00"), (Spot::Seconds, "5:00"), (Spot::More, "5:15"), (Spot::More, "5:30"), (Spot::Less, "5:15"),
        (Spot::Minutes, "5:15"), (Spot::Less, "4:15"), (Spot::Less, "3:15"), (Spot::Less, "2:15"), (Spot::Less, "1:15"), (Spot::Less, "0:15"), (Spot::Less, "0:15"),
        (Spot::More, "1:15"), (Spot::More, "2:15"),
    ] {
        tile(&mut s, spot);
        assert_eq!(s.island.tile.shown(), shown);
    }
    assert_eq!(due(&mut s), None, "setting up costs nothing");
    // Start, pause and cancel, all on the card: once a second while it shows, nothing while paused.
    tile(&mut s, Spot::Main);
    assert!(s.island.counting() && !s.island.countdown_open());
    let wakes = go(&mut s, 10_050.0).1;
    assert!((9..=11).contains(&wakes), "{wakes} wakes in 10 s on the card");
    assert_eq!(s.island.tile.shown(), "2:05");
    tile(&mut s, Spot::Main);
    s.run(600.0);
    assert_eq!((go(&mut s, 5000.0).1, due(&mut s)), (0, None), "paused: no wakes");
    tile(&mut s, Spot::Main);
    assert!(due(&mut s).unwrap() <= 1005.0);
    // Under another panel only the end is waited for; back on the card, every second again.
    s.island.open_find(s.now);
    assert!(due(&mut s).unwrap() > 100_000.0);
    assert_eq!(go(&mut s, 3000.0).1, 0);
    s.island.close_find(false, s.now);
    assert!(due(&mut s).unwrap() <= 1005.0);
    s.run(1500.0);
    tile(&mut s, Spot::Stop);
    assert_eq!((s.island.countdown, due(&mut s)), (State::Idle, None));
    s.run(600.0);
    tile(&mut s, Spot::Seconds);
    s.island.set_pointer(Some(Hit::Timer(Spot::More)), None, s.now);
    s.run(400.0);
    s.island.set_pointer(None, None, s.now);

    // Empty space opens the panel, showing the same time.
    assert!(tile(&mut s, Spot::Expand).contains(&Request::CountdownOpen(true)));
    assert!(s.island.countdown_open());
    s.run(1500.0);
    assert_eq!(s.island.countdown_panel.shown(), "0:02:15");
    for (hot, shown) in [
        (Hot::Preset(2), "0:10:00"), (Hot::Plus(2), "0:10:15"), (Hot::Plus(2), "0:10:30"), (Hot::Minus(2), "0:10:15"), (Hot::Plus(0), "1:10:15"),
        (Hot::Plus(1), "1:11:15"), (Hot::Minus(1), "1:10:15"), (Hot::Minus(0), "0:10:15"), (Hot::Minus(0), "0:00:15"), (Hot::Preset(5), "1:00:00"), (Hot::Preset(1), "0:05:00"),
        (Hot::Plus(2), "0:05:15"),
    ] {
        click(&mut s, hot);
        assert_eq!(s.island.countdown_panel.shown(), shown);
    }
    assert_eq!(s.island.tile.shown(), "5:15", "one time for both");
    click(&mut s, Hot::Primary);
    assert!(s.island.counting());
    let wakes = go(&mut s, 10_050.0).1;
    assert!((9..=11).contains(&wakes), "{wakes} wakes in 10 s on the panel");
    assert_eq!(s.island.countdown_panel.shown(), "5:05");
    // More time, and from the full time again.
    click(&mut s, Hot::Add(2));
    assert_eq!(label(left(&s)), "10:05");
    click(&mut s, Hot::Add(1));
    click(&mut s, Hot::Add(0));
    assert_eq!(label(left(&s)), "11:20");
    s.run(1200.0);
    click(&mut s, Hot::Restart);
    assert_eq!(label(left(&s)), "5:15");
    click(&mut s, Hot::Primary);
    let held = left(&s);
    assert_eq!((go(&mut s, 3000.0).1, due(&mut s)), (0, None));
    click(&mut s, Hot::Add(0));
    assert_eq!(left(&s), held + 15_000.0);
    click(&mut s, Hot::Primary);
    // Back to the card: its tile has the time.
    click(&mut s, Hot::Back);
    assert!(!s.island.countdown_open() && s.island.hover);
    assert!(due(&mut s).unwrap() <= 1005.0);
    assert_eq!(s.island.tile.shown(), label(left(&s)));
    s.run(1500.0);

    // The idle row, with music: wider by the time's room, clear of everything all the way, also turned back mid-way.
    s.hover(false);
    watch_idle(&mut s, 1500.0);
    assert_eq!(s.island.isl_w.get(s.now), IDLE_WIDE * IDLE_ZOOM + s.island.left_room[0]);
    assert_eq!(s.island.left_op.get(s.now), 1.0);
    for back in [60.0, 150.0, 300.0, 600.0] {
        s.hover(true);
        watch_idle(&mut s, back);
        s.hover(false);
        watch_idle(&mut s, back);
    }
    watch_idle(&mut s, 1500.0);
    let wakes = go(&mut s, 10_000.0).1;
    assert!((9..=11).contains(&wakes), "{wakes} wakes in 10 s on the idle row");
    assert_eq!(s.island.left_text.as_ref().unwrap().text, label(left(&s) + 4.0));
    // Without music, and with it back: the time and its divider never leave, they glide with the clock.
    s.island.set_media(&s.gfx, MediaState::default(), s.now);
    for _ in 0..250 {
        let _ = go(&mut s, 8.0);
        assert_eq!(s.island.left_op.get(s.now), 1.0, "the time stays while the island shrinks");
        clear_of_everything(&s);
    }
    assert_eq!(s.island.isl_w.get(s.now), 180.0 + s.island.left_room[0]);
    clear_of_everything(&s);
    s.island.set_media(&s.gfx, music.clone(), s.now);
    for _ in 0..250 {
        let _ = go(&mut s, 8.0);
        assert_eq!(s.island.left_op.get(s.now), 1.0, "the time stays while the island grows");
        clear_of_everything(&s);
    }

    // Hidden: one timer, for the end. A sleep moves the countdown on at once.
    s.island.set_hidden(true, s.now);
    assert!((due(&mut s).unwrap() - left(&s) - 5.0).abs() < 1.0);
    assert_eq!(go(&mut s, 20_000.0).1, 0);
    s.island.set_hidden(false, s.now);
    assert!(due(&mut s).unwrap() <= 1005.0);
    let before = left(&s);
    s.island.set_slept(60_000.0, s.now);
    assert_eq!(before - left(&s), 60_000.0);
    assert_eq!(s.island.left_text.as_ref().unwrap().text, label(left(&s)));

    // The end comes in a sleep while hidden: one chime, and the island shows it, pinned, when it returns.
    s.island.set_hidden(true, s.now);
    let _ = go(&mut s, 0.0);
    s.island.set_slept(3_600_000.0, s.now);
    let asked = go(&mut s, 100.0).0;
    assert_eq!(asked.iter().filter(|r| **r == Request::Chime).count(), 1);
    assert!(asked.contains(&Request::LensPin(true)));
    assert!(s.island.ringing() && s.island.countdown_open());
    s.island.set_hidden(false, s.now);
    // What the overlay says of a pinned island: open, and closed while something hides it.
    for hover in [true, false, true] {
        s.hover(hover);
        assert!(!go(&mut s, 1500.0).0.contains(&Request::Chime));
        assert!(s.island.ringing() && s.island.countdown_open());
    }
    assert!(s.island.countdown_panel.open);
    assert_eq!((s.island.countdown_panel.shown(), s.island.content_rect(s.now).h), ("0:00".to_string(), CLIP_H));
    assert_eq!(due(&mut s), None);
    // Repeat: the same time again, the panel let go.
    assert!(click(&mut s, Hot::Repeat).contains(&Request::LensPin(false)));
    s.island.unpinned(&s.gfx, true, s.now);
    assert!(s.island.counting() && !s.island.countdown_open());
    assert_eq!(label(left(&s)), "5:15");
    s.run(1500.0);
    s.island.set_hidden(true, s.now);
    let _ = go(&mut s, 0.0);
    s.island.set_slept(7_200_000.0, s.now);
    assert!(go(&mut s, 100.0).0.contains(&Request::Chime));
    s.island.set_hidden(false, s.now);
    s.hover(true);
    s.run(1500.0);
    // Dismiss: unpinned, back to the card (the pointer is on it), then idle at its usual width.
    assert!(click(&mut s, Hot::Dismiss).contains(&Request::LensPin(false)));
    s.island.unpinned(&s.gfx, true, s.now);
    assert!(!s.island.countdown_open() && s.island.countdown == State::Idle);
    s.run(1500.0);
    assert!((s.island.content_rect(s.now).h - CARD_H).abs() < 0.01);
    s.hover(false);
    s.run(2000.0);
    assert_eq!((s.island.isl_w.get(s.now), s.island.left_op.get(s.now)), (IDLE_WIDE * IDLE_ZOOM, 0.0));
    assert_eq!(due(&mut s), None);

    // The end while idle, seen all along; Back dismisses it too. One minute, from the panel.
    s.hover(true);
    s.island.open_countdown(s.now);
    s.run(1000.0);
    click(&mut s, Hot::Preset(0));
    assert_eq!(s.island.countdown_panel.shown(), "0:01:00");
    click(&mut s, Hot::Primary);
    s.hover(false);
    let (asked, wakes) = go(&mut s, 61_000.0);
    assert_eq!(asked.iter().filter(|r| **r == Request::Chime).count(), 1);
    assert!((58..=62).contains(&wakes), "{wakes} wakes in a minute");
    assert!(s.island.ringing());
    s.hover(true);
    s.run(1500.0);
    click(&mut s, Hot::Back);
    s.island.unpinned(&s.gfx, false, s.now);
    s.run(2000.0);
    assert!(!s.island.hover && !s.island.countdown_open() && s.island.countdown == State::Idle);

    // Ending under the screenshot overlay: the sound at once, the island after it.
    s.hover(true);
    s.run(500.0);
    tile(&mut s, Spot::Main);
    s.hover(false);
    s.island.start_away(false, s.now);
    let asked = go(&mut s, 400_000.0).0;
    assert!(asked.contains(&Request::Chime) && !asked.contains(&Request::LensPin(true)));
    s.island.end_away(s.now);
    assert!(go(&mut s, 1100.0).0.contains(&Request::LensPin(true)));
    s.hover(true);
    s.run(1500.0);
    click(&mut s, Hot::Dismiss);
    s.island.unpinned(&s.gfx, true, s.now);
    s.run(1500.0);

    // Cancel leaves nothing behind.
    s.island.open_countdown(s.now);
    s.run(1000.0);
    click(&mut s, Hot::Primary);
    s.run(1000.0);
    click(&mut s, Hot::Cancel);
    assert_eq!((s.island.countdown, due(&mut s)), (State::Idle, None));
    s.hover(false);
    s.run(2000.0);
    assert_eq!(s.island.isl_w.get(s.now), IDLE_WIDE * IDLE_ZOOM);
    assert_eq!((go(&mut s, 5000.0).1, due(&mut s)), (0, None));
    assert!(!s.island.animating(s.now));
}

type Faults = std::collections::BTreeMap<String, (u32, String)>;

/// Title and waveform as (x, y, w, h, opacity) from the content's corner.
fn sample(s: &Sim) -> [(f32, f32, f32, f32, f32); 2] {
    let (n, i) = (s.now, &s.island);
    let r = i.content_rect(n);
    let t = i.title_box(n);
    let tw = (i.title.width * i.title_scale.get(n) * i.title_s2.get(n)).min(t.w);
    [
        (t.x - r.x, t.y - r.y + (t.h - 14.0) / 2.0, tw, 14.0, i.track_op.get(n)),
        (i.wave_x(n), i.wave_top.get(n), waveform_width(i.bar_w.get(n), i.wave_gap.get(n)) * i.wave_scale.get(n), i.wave_h.get(n), i.wave_op.get(n)),
    ]
}

/// Moves the pointer (or, `lens`, ends the image search away from it) and checks every 8 ms for `length`. Returns how far
/// the visible title reached past the media square.
fn watch(s: &mut Sim, hover: bool, lens: bool, length: f64, label: &str, back: f64, bad: &mut Faults) -> f32 {
    let mut last = sample(s);
    let hidden = last.map(|e| e.4 < 0.05);
    if lens {
        s.island.unpinned(&s.gfx, false, s.now);
        s.pump();
    } else {
        s.hover(hover);
    }
    let i = &s.island;
    // Where each is heading.
    let goal = [
        (i.track_left.target(), i.track_top.target() + (i.track_h.target() - 14.0) / 2.0),
        (i.wave_left.target(), i.wave_top.target()),
    ];
    let names = ["title", "wave"];
    let (mut at, mut overhang) = (0.0, 0.0f32);
    while at < length {
        let now = sample(s);
        let mut fail = |what: String| {
            let e = bad.entry(format!("{label} {what}")).or_insert((0, format!("back {back} +{at}: {:?}", now)));
            e.0 += 1;
        };
        for k in 0..2 {
            let (x, y, _, _, o) = now[k];
            let step = if at == 0.0 { 0.5 } else { 8.0 };
            if o > 0.05 && last[k].4 > 0.05 && ((x - last[k].0).abs() > step || (y - last[k].1).abs() > step * 1.5) { fail(format!("{} jumps", names[k])); }
            if o - last[k].4 > if at == 0.0 { 0.05 } else { 0.25 } { fail(format!("{} pops", names[k])); }
            // 6 x 9: the small entrance settle and the title's bow.
            if hidden[k] && o > 0.05 && ((x - goal[k].0).abs() > 6.0 || (y - goal[k].1).abs() > 9.0) { fail(format!("{} was hidden but travels", names[k])); }
        }
        let (t, w) = (now[0], now[1]);
        // More than a DIP both ways: the ordinary close grazes the two by a fraction.
        if t.4 > 0.15 && w.4 > 0.15 && t.0 + 1.0 < w.0 + w.2 && w.0 + 1.0 < t.0 + t.2 && t.1 + 1.0 < w.1 + w.3 && w.1 + 1.0 < t.1 + t.3 { fail("title over wave".into()); }
        // A very long title narrows by up to ~35 DIPs a step as it glides; a clamp took it all at once.
        if t.4 > 0.05 && s.island.title_ty.get(s.now) > 1.0 { fail("title cut in half".into()); }
        if hover && at > 0.0 && last[0].2 - t.2 > 48.0 && t.4 > 0.05 { fail("title cut".into()); }
        // Only once the title has reached the square's rows.
        if hover && t.4 > 0.15 && t.1 > 44.0 { overhang = overhang.max(t.0 + t.2 - (super::PLAYER_LEFT + 116.0)); }
        last = now;
        s.run(8.0);
        at += 8.0;
    }
    overhang
}

#[test]
#[ignore]
fn margins_sweep() {
    let hwnd = unsafe { CreateWindowExW(WS_EX_NOREDIRECTIONBITMAP, w!("STATIC"), w!("sim"), WS_POPUP, 0, 0, WIN_W as i32, WIN_H as i32, None, None, None, None).unwrap() };
    let mut gfx = Gfx::new(hwnd).unwrap();
    gfx.resize((WIN_W as u32, WIN_H as u32), 1.0).unwrap();
    let island = Island::new(&gfx, "#8ab4f8", Some(20.0), false).unwrap();
    let mut s = Sim { gfx, island, timers: Vec::new(), now: 10000.0 };
    // The content sits the same distance from every edge of the open shell; no clock or temperature while open.
    let even = |s: &Sim| {
        let shell = s.island.island_rect(s.now);
        let content = s.island.content_rect(s.now);
        let margin = super::super::panel::EDGE * ZOOM;
        let top = content.y - shell.y + super::super::card::PLAYER_TOP * ZOOM;
        // (The content rect is in layout units; it is drawn ZOOM times larger from its top-left.)
        let bottom = shell.y + shell.h - content.y - content.h * ZOOM + super::super::card::PLAYER_TOP * ZOOM;
        assert!((top - margin).abs() < 0.01 && (bottom - margin).abs() < 0.01, "top {top}, bottom {bottom}, sides {margin}");
        assert_eq!(s.island.row_op.get(s.now), 0.0);
        assert!(shell.x >= 0.0 && shell.x + shell.w <= s.island.window_size().0);
        assert!(shell.y + shell.h <= s.island.window_size().1);
    };

    let tile = Card::calc_box();
    let hover_calc = |s: &mut Sim| {
        let c = s.island.content_rect(s.now);
        s.island.hover_tile(c.x + (tile.x + tile.w / 2.0) * ZOOM, c.y + (tile.y + tile.h / 2.0) * ZOOM, s.now)
    };
    s.hover(true);
    s.run(1500.0);
    even(&s);
    s.island.sync_layers(&s.gfx, s.now).unwrap();
    assert_eq!(hover_calc(&mut s), None);
    s.run(180.0);
    // One device pixel (scale 1), in the zoomed content's units.
    assert_eq!(s.island.card.tile_matrix(Tile::Calc, s.now).M32, -1.0 / ZOOM);

    s.island.open_calc(s.now);
    s.pump();
    s.run(1500.0);
    even(&s);

    // The image search keeps its size.
    s.island.close_calc(false, s.now);
    s.pump();
    s.island.open_lens(&s.gfx, (1280.0, 672.0), s.now);
    s.pump();
    let win = s.island.window_size();
    s.island.set_window(win);
    s.run(1500.0);
    let lens = s.island.lens_rect();
    let shell = s.island.island_rect(s.now);
    assert_eq!((shell.w, shell.h), lens_card((1280.0, 672.0), shell.y));
    assert_eq!(lens.y - shell.y, LENS_INSET);
    // Same margin and corners as the home card.
    assert_eq!(LENS_INSET, super::super::panel::EDGE * ZOOM);
    assert_eq!(s.island.lens_radius(), super::super::card::RADIUS * ZOOM);
}

#[test]
#[ignore]
fn glass_lighting_sweep() {
    use windows::Win32::Graphics::{
        Direct2D::{Common::{D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT, D2D_SIZE_U}, D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_CPU_READ, D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1, D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_MAP_OPTIONS_READ},
        Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
    };

    let size = D2D_SIZE_U { width: WIN_W as u32, height: WIN_H as u32 };
    let hwnd = unsafe { CreateWindowExW(WS_EX_NOREDIRECTIONBITMAP, w!("STATIC"), w!("sim"), WS_POPUP, 0, 0, size.width as i32, size.height as i32, None, None, None, None).unwrap() };
    let mut gfx = Gfx::new(hwnd).unwrap();
    gfx.resize((size.width, size.height), 1.0).unwrap();
    let bounds = Rect::new(0.0, 0.0, WIN_W, WIN_H);
    let mut context = None;
    gfx.draw(bounds, |dc| unsafe {
        context = Some(dc.GetDevice().unwrap().CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE).unwrap());
    }).unwrap();
    let dc = context.unwrap();
    let mut props = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
        dpiX: 96.0, dpiY: 96.0, bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET, ..Default::default()
    };
    let bitmap = unsafe { dc.CreateBitmap(size, None, 0, &props).unwrap() };
    props.bitmapOptions = D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW;
    let staging = unsafe { dc.CreateBitmap(size, None, 0, &props).unwrap() };

        let mut island = Island::new(&gfx, "#8ab4f8", Some(20.0), false).unwrap();
        for (open, now) in [(false, 10000.0), (true, 12000.0)] {
            island.set_hover(&gfx, open, now - 1500.0);
            island.tint.snap(0.5);
            let shell = island.island_rect(now);
            let top = shell.y.round() as usize;
            let bottom = (shell.y + shell.h).round() as usize;
            let samples = unsafe {
                dc.SetTarget(&bitmap);
                dc.BeginDraw();
                dc.Clear(Some(&rgb(0x606060, 1.0)));
                island.paint(&gfx, &dc, bounds, now);
                dc.EndDraw(None, None).unwrap();
                staging.CopyFromBitmap(None, &bitmap, None).unwrap();
                let map = staging.Map(D2D1_MAP_OPTIONS_READ).unwrap();
                let sample = |row: usize| *map.bits.add(row * map.pitch as usize + (size.width as usize / 2) * 4);
                let samples = [sample(top), sample(top + 1), sample(top + 4), sample(bottom - 4), sample(bottom - 1), sample(bottom + 1)];
                staging.Unmap().unwrap();
                samples
            };
            eprintln!("open={open}: {samples:?}");
            let [top_edge, just_below, upper_glass, lower_glass, bottom_edge, outside] = samples;
            assert_eq!(outside, 0x60);
            assert!((10..=24).contains(&(i16::from(upper_glass) - i16::from(lower_glass))));
            // Both shapes use the same smooth lighting, with no added outline/highlight.
            assert!(top_edge.abs_diff(just_below) <= 3);
            assert!(bottom_edge.abs_diff(lower_glass) <= 3);
            if open {
                let side = crate::media::ARTWORK_PX as usize;
                let media = MediaState {
                    has_session: true,
                    source_app: Some("TestPlayer.exe".into()),
                    title: Some("A long title that scrolls across the media tile".into()),
                    artwork: Some([0u8, 0, 255, 255].repeat(side * side).into()),
                    ..Default::default()
                };
                island.set_media(&gfx, media.clone(), now);
                let now = now + 2200.0;
                let sample_pixel = |island: &Island, now, x: usize, y: usize| unsafe {
                    dc.SetTarget(&bitmap);
                    dc.BeginDraw();
                    dc.Clear(Some(&rgb(0x606060, 1.0)));
                    island.paint(&gfx, &dc, bounds, now);
                    dc.EndDraw(None, None).unwrap();
                    staging.CopyFromBitmap(None, &bitmap, None).unwrap();
                    let map = staging.Map(D2D1_MAP_OPTIONS_READ).unwrap();
                    let pixel = *map.bits.add(y * map.pitch as usize + x * 4).cast::<[u8; 4]>();
                    staging.Unmap().unwrap();
                    pixel
                };
                let sample_at = |island: &Island, now, fraction| {
                    let cover = Island::artwork_rect(island.content_rect(now));
                    sample_pixel(island, now, (cover.x + cover.w * fraction) as usize, (cover.y + 15.0) as usize)
                };
                let sample_cover = |island: &Island, now| sample_at(island, now, 0.5);
                assert!(sample_cover(&island, now)[2] > 150);
                let title = island.title_box(now);
                let hit = |island: &Island, at| island.card_hit(title.x + 5.0, title.y + 5.0, at);
                assert_eq!(hit(&island, now), Some(Hit::MediaTitle));
                island.set_pointer(Some(Hit::MediaTitle), None, now);
                assert_eq!(island.title_hover_matrix(&gfx, now + 180.0).M32, -1.0);
                assert_eq!(hit(&island, now + 180.0), Some(Hit::MediaTitle));
                let line = island.title_underline_rect(&gfx, now + 180.0);
                let green_at = |fraction| {
                    let x = (line.x + line.w * fraction) as usize;
                    let y = line.y as usize;
                    sample_pixel(&island, now + 180.0, x, y)[1].max(sample_pixel(&island, now + 180.0, x, y + 1)[1])
                };
                assert!(line.h < super::DIVIDER_W && green_at(0.5) > 60);
                assert!(green_at(0.02) < green_at(0.5) && green_at(0.98) < green_at(0.5));
                island.set_pointer(None, None, now + 180.0);
                assert_eq!(island.title_hover_matrix(&gfx, now + 360.0).M32, 0.0);
                let now = now + 360.0;
                let red = |island: &Island, at| {
                    let [b, _, r, _] = sample_cover(island, at);
                    r.saturating_sub(b)
                };
                island.set_hover(&gfx, false, now);
                let closing = [0., 32., 80., 120., 200., 900.].map(|dt| red(&island, now + dt));
                assert!(closing[0] > 200 && closing[2] > 0 && closing[2] < closing[0], "{closing:?}");
                assert!(closing.windows(2).all(|p| p[1] <= p[0].saturating_add(2)) && closing[5] < 5, "{closing:?}");
                let now = now + 1000.0;
                island.set_hover(&gfx, true, now);
                let opening = [0., 100., 200., 280., 380., 1200.].map(|dt| red(&island, now + dt));
                assert!(opening[0] < 5 && opening[3] > 0 && opening[3] < opening[5], "{opening:?}");
                assert!(opening.windows(2).all(|p| p[0] <= p[1].saturating_add(2)) && opening[5] > 200, "{opening:?}");
                let now = now + 1200.0;
                let blue = MediaState { artwork: Some([255u8, 0, 0, 255].repeat(side * side).into()), ..media.clone() };
                island.set_media(&gfx, blue.clone(), now);
                assert_eq!(sample_cover(&island, now), [0, 0, 255, 255]);
                island.set_media(&gfx, blue, now + 50.0);
                let green = MediaState { artwork: Some([0u8, 255, 0, 255].repeat(side * side).into()), ..media.clone() };
                island.set_media(&gfx, green, now + 90.0);
                let mid = now + 110.0;
                assert_eq!(sample_at(&island, mid, 0.25), [0, 0, 255, 255]);
                assert_eq!(sample_at(&island, mid, 0.75), [255, 0, 0, 255]);
                island.on_timer(&gfx, Timer::ArtworkSlide, now + 220.0);
                assert_eq!(sample_cover(&island, now + 220.0), [255, 0, 0, 255]);
                assert_eq!(sample_at(&island, now + 330.0, 0.25), [0, 255, 0, 255]);
                assert_eq!(sample_at(&island, now + 330.0, 0.75), [255, 0, 0, 255]);
                assert_eq!(sample_cover(&island, now + 440.0), [0, 255, 0, 255]);
                island.on_timer(&gfx, Timer::ArtworkSlide, now + 440.0);
                island.set_media(&gfx, MediaState { artwork: None, ..media }, now + 440.0);
                assert!(sample_cover(&island, now + 440.0)[1] < 100);
            }
        }
}

/// One focused integration test: home geometry, utility input, popup lifecycle, reversals and real GPU rendering.
#[test]
#[ignore]
fn appearance_sweep() {
    super::super::settings::check_glass_controls();
    let old = super::super::prefs::Prefs::from_json(&serde_json::json!({"glass": 73}));
    assert_eq!((old.pill_glass, old.glass, old.glass_linked), (100, 73, false));
    let linked = super::super::prefs::Prefs::from_json(&serde_json::json!({"glass": 40, "pillGlass": 100, "glassLinked": true}));
    let saved = super::super::prefs::Prefs::from_json(&linked.to_json());
    assert_eq!((saved.pill_glass, saved.glass, saved.glass_linked), (40, 40, true));
        let migrated = super::super::prefs::Prefs::from_json(&serde_json::json!({"glass": 60, "pillGlass": 100, "glassMode": true}));
        assert_eq!((migrated.glass, migrated.pill_glass), (25, 25));
    assert_eq!(super::super::prefs::Prefs::from_json(&migrated.to_json()), migrated);
    assert!(migrated.to_json().get("glassMode").is_none());
    live_backdrop_check();
    assert_eq!(super::super::prefs::Prefs::default().glass, 60);
    assert_eq!(super::super::snipping::CAPTURE_URI, "ms-screenclip:");
    use super::super::card::Hit;
    use windows::Win32::Graphics::{Direct2D::*, Direct2D::Common::*, Dxgi::Common::*};
    let started = std::time::Instant::now();
    for scale in [1.0, 1.5] {
            let hwnd = unsafe { CreateWindowExW(WS_EX_NOREDIRECTIONBITMAP, w!("STATIC"), w!("PEBL-TEST utilities"), WS_POPUP, 0, 0, WIN_W as i32, WIN_H as i32, None, None, None, None).unwrap() };
            let mut gfx = Gfx::new(hwnd).unwrap();
            let size = D2D_SIZE_U { width: (WIN_W * scale) as u32, height: (WIN_H * scale) as u32 };
            gfx.resize((size.width, size.height), scale).unwrap();
            gfx.enable_glass(hwnd).unwrap();
            let mut context = None;
            gfx.draw(Rect::new(0.0, 0.0, WIN_W, WIN_H), |dc| unsafe {
                context = Some(dc.GetDevice().unwrap().CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE).unwrap());
            }).unwrap();
            let dc = context.unwrap();
            unsafe { dc.SetDpi(96.0 * scale, 96.0 * scale); }
            let mut props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: 96.0 * scale, dpiY: 96.0 * scale, bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET, ..Default::default()
            };
            let bitmap = unsafe { dc.CreateBitmap(size, None, 0, &props).unwrap() };
            props.bitmapOptions = D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW;
            let staging = unsafe { dc.CreateBitmap(size, None, 0, &props).unwrap() };
            let bounds = Rect::new(0.0, 0.0, WIN_W, WIN_H);
            let background = unsafe { dc.CreateBitmap(size, None, 0, &D2D1_BITMAP_PROPERTIES1 { bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET, ..props }).unwrap() };
            unsafe {
                dc.SetTarget(&background); dc.BeginDraw(); dc.Clear(Some(&rgb(0x718493, 1.0)));
                let brush = dc.CreateSolidColorBrush(&rgb(0, 1.0), None).unwrap();
                for y in 0..10 { for x in 0..14 {
                    brush.SetColor(&rgb([0x566e7b, 0x9b8676, 0x657a69, 0x8b9baf][(x + y * 3) % 4], 1.0));
                    dc.FillRectangle(&D2D_RECT_F { left: x as f32 * 48.0, top: y as f32 * 48.0, right: x as f32 * 48.0 + 46.0, bottom: y as f32 * 48.0 + 46.0 }, &brush);
                    brush.SetColor(&rgb(0xe4e7df, 0.65));
                    dc.FillRectangle(&D2D_RECT_F { left: x as f32 * 48.0 + 8.0, top: y as f32 * 48.0 + 10.0, right: x as f32 * 48.0 + 37.0, bottom: y as f32 * 48.0 + 12.0 }, &brush);
                }} dc.EndDraw(None, None).unwrap();
            }
            let blur = unsafe { dc.CreateEffect(&CLSID_D2D1GaussianBlur).unwrap() };
            unsafe {
                blur.SetInput(0, &background, true);
                blur.SetValue(D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32, D2D1_PROPERTY_TYPE_FLOAT, &5.0f32.to_ne_bytes()).unwrap();
                blur.SetValue(D2D1_GAUSSIANBLUR_PROP_BORDER_MODE.0 as u32, D2D1_PROPERTY_TYPE_ENUM, &1u32.to_ne_bytes()).unwrap();
            }
            let render = |s: &mut Sim, name: &str| unsafe {
                s.island.sync_layers(&s.gfx, s.now).unwrap();
                dc.SetTarget(&bitmap);
                dc.BeginDraw();
                dc.Clear(Some(&rgb(0x282828, 1.0)));
                dc.DrawBitmap(&background, None, 1.0, D2D1_INTERPOLATION_MODE_LINEAR, None, None);
                let i = s.island.island_rect(s.now);
                let mut layer = D2D1_LAYER_PARAMETERS1 {
                    contentBounds: D2D_RECT_F { left: 0.0, top: 0.0, right: WIN_W, bottom: WIN_H },
                    geometricMask: std::mem::ManuallyDrop::new(Some(s.island.glass_path(&s.gfx, s.now).unwrap().cast().unwrap())),
                    maskTransform: d2d(translate(WIN_W / 2.0 - PATH_CX, i.y)), opacity: 1.0, ..Default::default()
                };
                dc.PushLayer(&layer, None); dc.DrawImage(&blur.GetOutput().unwrap(), None, None, D2D1_INTERPOLATION_MODE_LINEAR, D2D1_COMPOSITE_MODE_SOURCE_OVER); dc.PopLayer();
                std::mem::ManuallyDrop::drop(&mut layer.geometricMask);
                s.island.paint(&s.gfx, &dc, bounds, s.now);
                dc.EndDraw(None, None).unwrap();
                staging.CopyFromBitmap(None, &bitmap, None).unwrap();
                if let Ok(folder) = std::env::var("PEBL_TEST_CAPTURE") {
                    let map = staging.Map(D2D1_MAP_OPTIONS_READ).unwrap();
                    let mut pixels = Vec::with_capacity((size.width * size.height * 4) as usize);
                    for y in 0..size.height as usize {
                        for x in 0..size.width as usize {
                            let p = map.bits.add(y * map.pitch as usize + x * 4);
                            pixels.extend_from_slice(&[*p.add(2), *p.add(1), *p, *p.add(3)]);
                        }
                    }
                    staging.Unmap().unwrap();
                    std::fs::write(format!("{folder}/utilities-{scale}-{name}.png"), crate::clipboard::encode_png(size.width, size.height, &pixels).unwrap()).unwrap();
                }
            };
            let island = Island::new(&gfx, "#8ab4f8", Some(20.0), false).unwrap();
            let mut s = Sim { gfx, island, timers: Vec::new(), now: 10000.0 };
            s.island.set_media(&s.gfx, MediaState { has_session: true, title: Some("PEBL-TEST track".into()), artist: Some("Test artist".into()), playback_status: Some("Paused".into()), ..Default::default() }, s.now);
            s.run(1500.0);
            let dormant = s.island.island_rect(s.now).y + s.island.top_y.get(s.now);
            s.hover(true);
            for _ in 0..200 {
                s.run(8.0);
                assert!((s.island.island_rect(s.now).y + s.island.top_y.get(s.now) - dormant).abs() < 0.001, "header moved vertically");
            }
            assert!(!s.island.animating(s.now), "home must settle");
            for (row, neighbour, hit) in [(0, Card::clip_box(), Hit::Performance), (1, Card::lens_box(), Hit::VolumeDown), (2, Card::calc_box(), Hit::Gear)] {
                let r = Card::utility_box(row);
                assert_eq!((r.w, r.h, r.y), (54.0, 54.0, neighbour.y));
                assert_eq!(r.x - neighbour.x - neighbour.w, 12.0);
                assert_eq!(super::super::card::HOME_W - r.x - r.w, Card::media_box().x);
                let (c, z) = (s.island.content_rect(s.now), s.island.zoom_now(s.now));
                assert_eq!(s.island.card_hit(c.x + (r.x + 8.0) * z, c.y + (r.y + r.h / 2.0) * z, s.now), Some(hit));
                assert_eq!(s.island.card_hit(c.x + (neighbour.x + neighbour.w + 6.0) * z, c.y + (r.y + r.h / 2.0) * z, s.now), None);
            }
            let (c, z) = (s.island.content_rect(s.now), s.island.zoom_now(s.now));
            let timer = Card::timer_box();
            assert!(s.island.over_timer_tile(c.x + (timer.x + 2.0) * z, c.y + (timer.y + 2.0) * z, s.now));
            s.island.tile_click(super::super::countdown::Spot::Minutes, s.now);
            s.island.tile_scroll(1, s.now); assert_eq!(s.island.setup, 360);
            s.island.tile_scroll(-1, s.now); assert_eq!(s.island.setup, 300);
            s.island.tile_click(super::super::countdown::Spot::Seconds, s.now);
            s.island.tile_scroll(1, s.now); assert_eq!(s.island.setup, 315);
            s.island.tile_scroll(-1, s.now); assert_eq!(s.island.setup, 300);
            s.island.tile_scroll(-10000, s.now); assert_eq!(s.island.setup, 15);
            s.island.tile_scroll(10000, s.now); assert_eq!(s.island.setup, 599 * 60);
            s.island.countdown_action(super::super::countdown::Action::Set(300), s.now);
            s.island.set_volume(0.5, s.now);
            assert!((crate::volume::stepped(0.5, 1.0) - 0.55).abs() < 0.00001);
            assert_eq!(crate::volume::stepped(0.5, 100.0), 1.0);
            assert_eq!(crate::volume::stepped(0.5, -100.0), 0.0);
            s.run(500.0);
            for (idle, expanded) in [(0.0, 1.0), (1.0, 0.0), (0.0, 0.0), (1.0, 1.0), (0.2, 0.6)] {
                let style = if expanded == 0.0 { "untinted" } else { "tinted" };
                s.island.glass_idle = idle; s.island.glass_open = expanded;
                s.hover(false); s.run(1400.0);
                assert!((s.island.tint.get(s.now) - idle).abs() < 0.0001);
                s.hover(true); s.run(1400.0);
                assert!((s.island.tint.get(s.now) - expanded).abs() < 0.0001);
                assert_eq!(s.island.glass_scene(scale, s.now).glass > 0.0, expanded < 1.0);
                render(&mut s, &format!("{style}-opacity-{idle}-{expanded}"));
                s.hover(false); s.run(1400.0);
                render(&mut s, &format!("{style}-dormant-{idle}-{expanded}"));
                s.hover(true); s.run(1400.0);
                s.hover(false); s.run(200.0);
                let before = s.island.tint.get(s.now); s.hover(true);
                assert_eq!(s.island.tint.get(s.now), before, "opacity jumped on reversal");
                s.run(1400.0);
            }
            s.island.glass_idle = 1.0; s.island.glass_open = 0.6; s.island.style(s.now); s.run(1400.0);
            render(&mut s, "home");
            let (c, z) = (s.island.content_rect(s.now), s.island.zoom_now(s.now));
            let r = Card::utility_box(1);
            assert_eq!(s.island.card_hit(c.x + (r.x + r.w - 8.0) * z, c.y + (r.y + 27.0) * z, s.now), Some(Hit::VolumeUp));
            assert_eq!(s.island.card_hit(c.x + (r.x + 27.0) * z, c.y + (r.y + 23.0) * z, s.now), Some(Hit::Speaker));
            s.island.set_pointer(Some(Hit::Speaker), None, s.now);
            s.run(90.0);
            render(&mut s, "audio-fade");
            s.run(500.0);
            render(&mut s, "audio");
            s.island.set_muted(true, s.now); s.run(400.0); render(&mut s, "muted");
            s.island.set_muted(false, s.now); s.run(400.0);
            assert!(!s.island.animating(s.now));
            for _ in 0..3 {
                s.island.set_pointer(None, None, s.now); s.run(64.0);
                s.island.set_pointer(Some(Hit::VolumeDown), Some(Hit::VolumeDown), s.now); s.run(64.0);
            }
            s.island.set_pointer(None, None, s.now); s.run(1000.0);
            s.island.start_away(false, s.now);
            s.run(400.0);
            assert_eq!(s.island.root_transform(s.now).0, 0.0, "island visible at native snipping launch");
            assert!(s.island.is_away());
            s.island.end_away(s.now); s.run(1000.0);
            s.run(400.0);
            // Performance opens as a panel in the card's place, samples while shown, and closes back to the home card.
            s.island.toggle_performance(s.now);
            assert!(s.island.performance_active() && s.island.perf_open());
            s.run(1000.0);
            s.island.set_gauges(&s.gfx, crate::perf::Sample { load: [Some(18.0), None, Some(92.0)], memory: Some((16 << 30, 32 << 30)), uptime_secs: 12345, ..Default::default() });
            s.run(1000.0);
            render(&mut s, "performance");
            assert!(!s.island.animating(s.now), "panel must sleep between samples");
            s.island.toggle_performance(s.now);
            assert!(!s.island.performance_active() && !s.island.perf_open());
            s.run(1300.0);
            assert!(!s.island.animating(s.now));
            for interrupt in [32.0, 160.0, 400.0, 720.0] {
                s.hover(true); s.run(1400.0);
                for hover in [false, true, false] {
                    let before = s.island.island_rect(s.now);
                    s.hover(hover);
                    assert_eq!(s.island.island_rect(s.now), before, "shell jumped on reversal");
                    s.run(interrupt);
                }
                s.run(1400.0);
                assert!(!s.island.animating(s.now));
            }
            for view in ["clip", "find", "calc", "timer", "away", "hidden"] {
                s.hover(true); s.run(1400.0);
                s.island.toggle_performance(s.now); s.run(1000.0);
                match view {
                    "clip" => s.island.open_panel(s.now),
                    "find" => s.island.open_find(s.now),
                    "calc" => s.island.open_calc(s.now),
                    "timer" => s.island.open_countdown(s.now),
                    "away" => s.island.start_away(false, s.now),
                    _ => s.island.set_hidden(true, s.now),
                }
                assert!(!s.island.performance_active(), "sampling behind {view}");
                assert!(!s.island.perf_open(), "performance panel survived {view}");
                s.run(1600.0);
                render(&mut s, view);
                s.hover(false); s.run(1400.0);
                s.island.away = false;
                s.island.set_hidden(false, s.now);
                s.island.style(s.now);
            }
            unsafe { windows::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd).unwrap(); }
    }
    eprintln!("utility layouts, transitions and offscreen GPU renders: {:?}", started.elapsed());
}

fn live_backdrop_check() {
    use windows::Win32::{Foundation::*, Graphics::{Dwm::DwmFlush, Gdi::*}, System::LibraryLoader::GetModuleHandleW, UI::WindowsAndMessaging::*};
    unsafe extern "system" fn procedure(hwnd: HWND, message: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        match message {
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => { unsafe { let _ = ValidateRect(Some(hwnd), None); } LRESULT(0) },
            _ => unsafe { DefWindowProcW(hwnd, message, wp, lp) },
        }
    }
    struct Windows(HWND, HWND);
    impl Drop for Windows { fn drop(&mut self) { unsafe { let _ = DestroyWindow(self.1); let _ = DestroyWindow(self.0); } } }
    let wait = || {
        let end = std::time::Instant::now() + std::time::Duration::from_millis(100);
        while std::time::Instant::now() < end {
            let mut message = MSG::default();
            unsafe { while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() { let _ = TranslateMessage(&message); DispatchMessageW(&message); } }
            std::thread::sleep(std::time::Duration::from_millis(4));
        }
        unsafe { DwmFlush().unwrap(); }
    };
    // Both surfaces are ours; no input is driven and no user content or clipboard is captured.
    let (background, hwnd) = unsafe {
        let instance = GetModuleHandleW(None).unwrap();
        let class = w!("PEBL-TEST live glass");
        RegisterClassW(&WNDCLASSW { hInstance: instance.into(), lpszClassName: class, lpfnWndProc: Some(procedure), ..Default::default() });
        let background = CreateWindowExW(WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW, class, w!("PEBL-TEST backdrop"), WS_POPUP, 24, 80, 600, 432, None, None, Some(instance.into()), None).unwrap();
        let hwnd = CreateWindowExW(WS_EX_LAYERED | WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW, class, w!("PEBL-TEST glass"), WS_POPUP, 24, 80, 600, 432, None, None, Some(instance.into()), None).unwrap();
        (background, hwnd)
    };
    unsafe { SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA).unwrap(); }
    let _windows = Windows(background, hwnd);
    let mut gfx = Gfx::new(hwnd).unwrap();
    gfx.resize((600, 432), 1.0).unwrap();
    gfx.enable_glass(hwnd).expect("compositor live backdrop must initialize");
    let mut island = Island::new(&gfx, "#8ab4f8", Some(20.0), false).unwrap();
    island.set_hover(&gfx, true, 1000.0);
    island.sync_layers(&gfx, 4000.0).unwrap();
    gfx.draw(Rect::new(0.0, 0.0, WIN_W, WIN_H), |dc| island.paint(&gfx, dc, Rect::new(0.0, 0.0, WIN_W, WIN_H), 4000.0)).unwrap();
    unsafe { let _ = ShowWindow(background, SW_SHOWNOACTIVATE); let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE); }
    let fill = |color| unsafe {
        let dc = GetDC(Some(background));
        let brush = CreateSolidBrush(COLORREF(color));
        let _ = FillRect(dc, &RECT { left: 0, top: 0, right: 600, bottom: 432 }, brush);
        let _ = DeleteObject(brush.into());
        ReleaseDC(Some(background), dc);
    };
    let sample = || unsafe {
        let dc = GetDC(None);
        let main = GetPixel(dc, 24 + 300, 80 + 232).0;
        ReleaseDC(None, dc);
        [main]
    };
    for tint in [0.6, 0.0] {
    let style = if tint == 0.0 { "untinted" } else { "tinted" };
    island.tint.snap(tint); island.sync_layers(&gfx, 4000.0).unwrap();
    gfx.draw(Rect::new(0.0, 0.0, WIN_W, WIN_H), |dc| island.paint(&gfx, dc, Rect::new(0.0, 0.0, WIN_W, WIN_H), 4000.0)).unwrap();
    fill(0x003030d0); wait();
    let first = sample();
    // No island repaint/animation occurs here: DWM alone must update both backgrounds.
    fill(0x00d03030); wait();
    let second = sample();
    for (name, (a, b)) in ["shell"].into_iter().zip(first.into_iter().zip(second)) {
        let difference: i32 = [0, 8, 16].into_iter().map(|shift| (((a >> shift) & 255) as i32 - ((b >> shift) & 255) as i32).abs()).sum();
        assert!(difference > 16, "{name} backdrop froze: {a:06x} -> {b:06x}");
    }
    eprintln!("{style} live compositor pixels, without app repaint: {first:x?} -> {second:x?}");
    }
    // At zero tint the patterned background remains visibly frosted, not a clear hole or a dark layer.
    unsafe {
        let dc = GetDC(Some(background));
        let dark = CreateSolidBrush(COLORREF(0x303030)); let light = CreateSolidBrush(COLORREF(0xd0d0d0));
        for x in (0..600).step_by(2) { let _ = FillRect(dc, &RECT { left: x, top: 0, right: x + 2, bottom: 432 }, if x % 4 == 0 { dark } else { light }); }
        let _ = DeleteObject(dark.into()); let _ = DeleteObject(light.into()); ReleaseDC(Some(background), dc);
    }
    wait(); let frosted = sample()[0] & 255;
    assert!((70..=190).contains(&frosted), "zero-tint frosting lost background detail averaging: {frosted}");
    unsafe { let _ = ShowWindow(background, SW_HIDE); } // the topmost backdrop would cover the fixture
    use std::os::windows::process::CommandExt;
    struct Child(std::process::Child);
    impl Drop for Child { fn drop(&mut self) { let _ = self.0.kill(); let _ = self.0.wait(); } }
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tools/noise-window.ps1");
    let child = Child(std::process::Command::new("powershell.exe").args(["-NoProfile", "-STA", "-ExecutionPolicy", "Bypass", "-File"]).arg(script)
        .args(["-X", "24", "-Y", "80", "-W", "16", "-H", "16", "-FormW", "600", "-FormH", "432", "-TitleBar", "-Title", "PEBL-TEST pin caption"])
        .creation_flags(0x08000000).spawn().unwrap());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
    let foreign = loop {
        if let Ok(window) = unsafe { FindWindowW(None, w!("PEBL-TEST pin caption")) } { break window; }
        assert!(std::time::Instant::now() < deadline, "caption fixture did not open"); wait();
    };
    let mut pid = 0; unsafe { GetWindowThreadProcessId(foreign, Some(&mut pid)); }
    assert_eq!(pid, child.0.id(), "fixture must be a separate process");
    island.sync_region(&gfx, hwnd, true, 4000.0).unwrap();
    unsafe { SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE).unwrap(); }
    wait();
    let point = POINT { x: 64, y: 92 };
    let region = unsafe { CreateRectRgn(0, 0, 0, 0) };
    assert!(unsafe { GetWindowRgn(hwnd, region) }.0 > 0);
    assert!(!unsafe { PtInRegion(region, point.x - 24, point.y - 80) }.as_bool(), "native region includes invisible backing");
    unsafe { let _ = DeleteObject(region.into()); }
    // Other apps may sit over the fixture on a real desktop: only our windows must not take the point.
    let hit = unsafe { GetAncestor(WindowFromPoint(point), GA_ROOT) };
    assert!(hit != hwnd && hit != background, "pinned backing stole a foreign title bar");
    let position = LPARAM(((point.y as u32) << 16 | point.x as u32) as isize);
    assert_eq!(unsafe { SendMessageW(foreign, WM_NCHITTEST, None, Some(position)) }.0, HTCAPTION as isize);
    let updates = gfx.region.borrow().updates; let began = std::time::Instant::now();
    for _ in 0..1000 { island.sync_region(&gfx, hwnd, true, 4000.0).unwrap(); }
    assert_eq!(gfx.region.borrow().updates, updates, "stationary region was rebuilt");
    eprintln!("1000 cached region syncs: {:?}, no native region updates", began.elapsed());
    island.sync_region(&gfx, hwnd, false, 4000.0).unwrap();
}

/// Renders the home card with synthetic recent copies (one hovered, one just copied) to PEBL_SHOT_DIR.
#[test]
#[ignore]
fn clip_tile_shot_sweep() {
    use windows::Win32::Graphics::{Direct2D::*, Direct2D::Common::*, Dxgi::Common::*};
    use crate::clipboard::{Kind, View};
    let dir = std::env::var("PEBL_SHOT_DIR").expect("PEBL_SHOT_DIR");
    let hwnd = unsafe { CreateWindowExW(WS_EX_NOREDIRECTIONBITMAP, w!("STATIC"), w!("sim"), WS_POPUP, 0, 0, WIN_W as i32, WIN_H as i32, None, None, None, None).unwrap() };
    let gfx = Gfx::new(hwnd).unwrap();
    let island = Island::new(&gfx, "#8ab4f8", Some(20.0), false).unwrap();
    let mut s = Sim { gfx, island, timers: Vec::new(), now: 10000.0 };
    let size = D2D_SIZE_U { width: WIN_W as u32, height: WIN_H as u32 };
    s.gfx.resize((size.width, size.height), 1.0).unwrap();
    let mut context = None;
    s.gfx.draw(Rect::new(0.0, 0.0, WIN_W, WIN_H), |dc| context = Some(unsafe { dc.GetDevice().unwrap().CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE).unwrap() })).unwrap();
    let dc = context.unwrap();
    let mut props = D2D1_BITMAP_PROPERTIES1 { pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED }, dpiX: 96.0, dpiY: 96.0, bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET, ..Default::default() };
    let bitmap = unsafe { dc.CreateBitmap(size, None, 0, &props).unwrap() };
    props.bitmapOptions = D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW;
    let staging = unsafe { dc.CreateBitmap(size, None, 0, &props).unwrap() };
    let shot = |s: &Sim, name: &str| unsafe {
        dc.SetTarget(&bitmap);
        dc.BeginDraw();
        dc.Clear(Some(&rgb(0x5a6a80, 1.0)));
        s.island.paint(&s.gfx, &dc, Rect::new(0.0, 0.0, WIN_W, WIN_H), s.now);
        dc.EndDraw(None, None).unwrap();
        staging.CopyFromBitmap(None, &bitmap, None).unwrap();
        let map = staging.Map(D2D1_MAP_OPTIONS_READ).unwrap();
        let (w, h) = (size.width as usize, size.height as usize);
        let mut rgba = vec![0u8; w * h * 4];
        for y in 0..h { for x in 0..w {
            let p = map.bits.add(y * map.pitch as usize + x * 4);
            let o = (y * w + x) * 4;
            rgba[o] = *p.add(2); rgba[o + 1] = *p.add(1); rgba[o + 2] = *p; rgba[o + 3] = 255;
        } }
        staging.Unmap().unwrap();
        std::fs::write(format!("{dir}/{name}.png"), crate::clipboard::encode_png(size.width, size.height, &rgba).unwrap()).unwrap();
    };
    let view = |id: u64, kind: Kind, preview: &str| View { id, kind, preview: preview.into(), chars: preview.len(), lines: 1, pinned: false, ts: 0, width: 0, height: 0, rich: false, source: None, path: None };
    let mut list = [view(3, Kind::Text, "Meeting moved to 4:30 tomorrow"), view(2, Kind::Image, ""), view(1, Kind::Files, "report-final.pdf")];
    (list[0].source, list[1].width, list[1].height) = (Some("Outlook".into()), 1920, 1080);
    s.island.set_recent(&list, s.now);
    s.run(1500.0);
    s.hover(true);
    s.run(1500.0);
    shot(&s, "tile_rest");
    s.island.show_manual_pin(true, s.now);
    s.run(300.0);
    shot(&s, "tile_pinned");
    s.island.show_manual_pin(false, s.now);
    s.run(300.0);
    s.island.set_pointer(Some(Hit::Clip), None, s.now);
    s.run(300.0);
    shot(&s, "tile_title_hover");
    s.island.set_pointer(Some(Hit::Timer(super::super::countdown::Spot::Minutes)), None, s.now);
    s.run(300.0);
    shot(&s, "timer_minutes_hover");
    s.island.set_pointer(Some(Hit::ClipRow(2)), None, s.now);
    s.island.clip_flash(1, true, s.now);
    s.run(400.0);
    shot(&s, "tile_hover_copied");
    // A new copy arrives: the rows glide down and the newest drops in.
    let next = [view(4, Kind::Text, "https://example.com/a/very/long/link/that/trims"), list[0].clone(), list[1].clone()];
    s.island.set_recent(&next, s.now);
    s.run(120.0);
    shot(&s, "tile_arriving");
    s.run(1500.0);
    shot(&s, "tile_after");
    assert_eq!(s.island.card_hit(0.0, 0.0, s.now), None);
    s.island.open_calc(s.now);
    s.run(1500.0);
    shot(&s, "tile_panel");
}

/// Renders every panel (synthetic content) to PEBL_SHOT_DIR, to check margins and corners against the shell.
#[test]
#[ignore]
fn panels_shot_sweep() {
    use windows::Win32::Graphics::{Direct2D::*, Direct2D::Common::*, Dxgi::Common::*};
    let dir = std::env::var("PEBL_SHOT_DIR").expect("PEBL_SHOT_DIR");
    let hwnd = unsafe { CreateWindowExW(WS_EX_NOREDIRECTIONBITMAP, w!("STATIC"), w!("sim"), WS_POPUP, 0, 0, WIN_W as i32, WIN_H as i32, None, None, None, None).unwrap() };
    let gfx = Gfx::new(hwnd).unwrap();
    let island = Island::new(&gfx, "#8ab4f8", Some(20.0), false).unwrap();
    let mut s = Sim { gfx, island, timers: Vec::new(), now: 10000.0 };
    let size = D2D_SIZE_U { width: WIN_W as u32, height: WIN_H as u32 };
    s.gfx.resize((size.width, size.height), 1.0).unwrap();
    let mut context = None;
    s.gfx.draw(Rect::new(0.0, 0.0, WIN_W, WIN_H), |dc| context = Some(unsafe { dc.GetDevice().unwrap().CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE).unwrap() })).unwrap();
    let dc = context.unwrap();
    let mut props = D2D1_BITMAP_PROPERTIES1 { pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED }, dpiX: 96.0, dpiY: 96.0, bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET, ..Default::default() };
    let bitmap = unsafe { dc.CreateBitmap(size, None, 0, &props).unwrap() };
    props.bitmapOptions = D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW;
    let staging = unsafe { dc.CreateBitmap(size, None, 0, &props).unwrap() };
    let shot = |s: &Sim, name: &str| unsafe {
        dc.SetTarget(&bitmap);
        dc.BeginDraw();
        dc.Clear(Some(&rgb(0x5a6a80, 1.0)));
        s.island.paint(&s.gfx, &dc, Rect::new(0.0, 0.0, WIN_W, WIN_H), s.now);
        dc.EndDraw(None, None).unwrap();
        staging.CopyFromBitmap(None, &bitmap, None).unwrap();
        let map = staging.Map(D2D1_MAP_OPTIONS_READ).unwrap();
        let (w, h) = (size.width as usize, size.height as usize);
        let mut rgba = vec![0u8; w * h * 4];
        for y in 0..h { for x in 0..w {
            let p = map.bits.add(y * map.pitch as usize + x * 4);
            let o = (y * w + x) * 4;
            rgba[o] = *p.add(2); rgba[o + 1] = *p.add(1); rgba[o + 2] = *p; rgba[o + 3] = 255;
        } }
        staging.Unmap().unwrap();
        std::fs::write(format!("{dir}/{name}.png"), crate::clipboard::encode_png(size.width, size.height, &rgba).unwrap()).unwrap();
    };
    s.run(1500.0);
    s.hover(true);
    s.run(1500.0);
    // Closing: the home tiles shrink with the glass and fade together.
    s.hover(false);
    for (step, at) in [(40.0, 40), (60.0, 100), (80.0, 180)] {
        s.run(step);
        shot(&s, &format!("close_home_{at}"));
    }
    s.run(1500.0);
    s.hover(true);
    s.run(1500.0);
    for name in ["clip", "find", "calc", "timer", "perf"] {
        match name {
            "clip" => s.island.open_panel(s.now),
            "find" => s.island.open_find(s.now),
            "calc" => s.island.open_calc(s.now),
            "timer" => s.island.open_countdown(s.now),
            _ => s.island.open_perf(s.now),
        }
        s.pump();
        s.run(1500.0);
        if name == "timer" {
            s.island.countdown_panel.set_pointer(Some(super::super::countdown::Hot::Preset(1)), None, s.now);
            s.run(400.0);
        }
        shot(&s, &format!("panel_{name}"));
        if name == "calc" {
            // Leaving with a panel open: it shrinks with the glass and fades out.
            s.hover(false);
            for (step, at) in [(40.0, 40), (60.0, 100), (80.0, 180), (100.0, 280)] {
                s.run(step);
                shot(&s, &format!("leave_calc_{at}"));
            }
            s.run(1500.0);
            s.hover(true);
            s.run(1500.0);
            continue;
        }
        match name {
            "clip" => s.island.close_panel(false, s.now),
            "find" => s.island.close_find(false, s.now),
            "calc" => s.island.close_calc(false, s.now),
            "timer" => s.island.close_countdown(false, s.now),
            _ => s.island.close_perf(false, s.now),
        }
        s.pump();
        s.run(1500.0);
    }
}

/// The lyrics panel over synthetic covers (two colours, grey, near white) and synthetic lyrics: synced (a long line
/// wraps), plain, and none. PNGs to PEBL_SHOT_DIR.
#[test]
#[ignore]
fn lyrics_panel_shot_sweep() {
    use windows::Win32::Graphics::{Direct2D::*, Direct2D::Common::*, Dxgi::Common::*};
    use super::super::lyrics::Lyrics;
    let dir = std::env::var("PEBL_SHOT_DIR").expect("PEBL_SHOT_DIR");
    let hwnd = unsafe { CreateWindowExW(WS_EX_NOREDIRECTIONBITMAP, w!("STATIC"), w!("sim"), WS_POPUP, 0, 0, WIN_W as i32, WIN_H as i32, None, None, None, None).unwrap() };
    let gfx = Gfx::new(hwnd).unwrap();
    let island = Island::new(&gfx, "#8ab4f8", Some(20.0), false).unwrap();
    let mut s = Sim { gfx, island, timers: Vec::new(), now: 10000.0 };
    let size = D2D_SIZE_U { width: WIN_W as u32, height: WIN_H as u32 };
    s.gfx.resize((size.width, size.height), 1.0).unwrap();
    let mut context = None;
    s.gfx.draw(Rect::new(0.0, 0.0, WIN_W, WIN_H), |dc| context = Some(unsafe { dc.GetDevice().unwrap().CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE).unwrap() })).unwrap();
    let dc = context.unwrap();
    let mut props = D2D1_BITMAP_PROPERTIES1 { pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED }, dpiX: 96.0, dpiY: 96.0, bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET, ..Default::default() };
    let bitmap = unsafe { dc.CreateBitmap(size, None, 0, &props).unwrap() };
    props.bitmapOptions = D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW;
    let staging = unsafe { dc.CreateBitmap(size, None, 0, &props).unwrap() };
    let shot = |s: &Sim, name: &str| unsafe {
        dc.SetTarget(&bitmap);
        dc.BeginDraw();
        dc.Clear(Some(&rgb(0x5a6a80, 1.0)));
        s.island.paint(&s.gfx, &dc, Rect::new(0.0, 0.0, WIN_W, WIN_H), s.now);
        dc.EndDraw(None, None).unwrap();
        staging.CopyFromBitmap(None, &bitmap, None).unwrap();
        let map = staging.Map(D2D1_MAP_OPTIONS_READ).unwrap();
        let (w, h) = (size.width as usize, size.height as usize);
        let mut rgba = vec![0u8; w * h * 4];
        for y in 0..h { for x in 0..w {
            let p = map.bits.add(y * map.pitch as usize + x * 4);
            let o = (y * w + x) * 4;
            rgba[o] = *p.add(2); rgba[o + 1] = *p.add(1); rgba[o + 2] = *p; rgba[o + 3] = 255;
        } }
        staging.Unmap().unwrap();
        std::fs::write(format!("{dir}/{name}.png"), crate::clipboard::encode_png(size.width, size.height, &rgba).unwrap()).unwrap();
    };
    let cover = |f: &dyn Fn(usize, usize) -> [u8; 3]| -> std::sync::Arc<[u8]> {
        (0..256 * 256).flat_map(|i| { let [r, g, b] = f(i % 256, i / 256); [b, g, r, 255] }).collect::<Vec<u8>>().into()
    };
    let synced = Lyrics::Synced(vec![
        (1.0, "First line of the song".into()), (4.0, "Second line, a little longer".into()), (8.0, String::new()),
        (12.0, "A very long line that has to wrap onto a second row inside the column".into()), (16.0, "Fifth".into()),
        (20.0, "Sixth line".into()), (24.0, "Seventh".into()),
    ]);
    let plain = Lyrics::Plain((1..=14).map(|i| format!("Plain line number {i}")).collect());
    let covers: [(&str, &dyn Fn(usize, usize) -> [u8; 3]); 3] = [
        ("duo", &|x, y| {
            // Soft blobs of colour over a dark ground, like a photo.
            let blob = |cx: f32, cy: f32, r: f32| (-(((x as f32 - cx).powi(2) + (y as f32 - cy).powi(2)) / (r * r))).exp();
            let (a, b, c) = (blob(70.0, 80.0, 60.0), blob(190.0, 120.0, 70.0), blob(120.0, 210.0, 50.0));
            [0, 1, 2].map(|i| (20.0 + [230.0, 60.0, 40.0][i] * a + [40.0, 90.0, 220.0][i] * b + [240.0, 180.0, 40.0][i] * c).min(255.0) as u8)
        }),
        ("grey", &|x, y| { let v = (90 + (x / 8) as usize + ((x * 7 + y * 13) % 23)) as u8; [v, v, v] }),
        ("white", &|x, y| {
            // Mostly white and black, colour only in one corner.
            let blob = |cx: f32, cy: f32, r: f32| (-(((x as f32 - cx).powi(2) + (y as f32 - cy).powi(2)) / (r * r))).exp();
            let (a, b) = (blob(200.0, 200.0, 40.0), blob(230.0, 160.0, 35.0));
            if y < 120 { [245, 243, 238] } else { [0, 1, 2].map(|i| (10.0 + [240.0, 40.0, 120.0][i] * a + [60.0, 140.0, 240.0][i] * b).min(255.0) as u8) }
        }),
    ];
    let mut arts: Vec<(&str, std::sync::Arc<[u8]>)> = covers.into_iter().map(|(n, f)| (n, cover(f))).collect();
    // PEBL_LIVE_COVER=1: also the cover playing right now (from the media session), saved as live_cover.png.
    if std::env::var("PEBL_LIVE_COVER").is_ok() {
        let got = std::sync::Arc::new(std::sync::Mutex::new(None::<std::sync::Arc<[u8]>>));
        let g = got.clone();
        let _monitor = crate::media::spawn(std::sync::Arc::new(move |m: &MediaState| if let Some(a) = &m.artwork { *g.lock().unwrap() = Some(a.clone()); }), Box::new(|| ())).unwrap();
        _monitor.send(crate::media::MonitorMessage::Artwork(true)).unwrap();
        _monitor.send(crate::media::MonitorMessage::Refresh).unwrap();
        for _ in 0..40 { if got.lock().unwrap().is_some() { break; } std::thread::sleep(std::time::Duration::from_millis(100)); }
        let art = got.lock().unwrap().clone().expect("no cover playing");
        let rgba: Vec<u8> = art.chunks(4).flat_map(|p| [p[2], p[1], p[0], 255]).collect();
        std::fs::write(format!("{dir}/live_cover.png"), crate::clipboard::encode_png(256, 256, &rgba).unwrap()).unwrap();
        arts.push(("live", art));
    }
    s.run(1500.0);
    for (i, (name, art)) in arts.into_iter().enumerate() {
        let title = if i == 1 { "A rather long song title that has to scroll".to_string() } else { format!("Song {name}") };
        let media = MediaState { has_session: true, title: Some(title), artist: Some("Artist".into()), playback_status: Some("Playing".into()), source_app: Some("app".into()),
            artwork: Some(art), position_secs: Some(12.5), duration_secs: Some(200.0),
            can_toggle_play_pause: true, can_skip_next: true, can_skip_previous: true, can_seek: true, ..Default::default() };
        s.island.set_media(&s.gfx, media, s.now);
        s.run(500.0);
        if i == 0 { s.hover(true); s.run(1500.0); }
        if i == 2 {
            s.island.set_volume(0.5, s.now);
            s.island.set_muted(true, s.now);
            s.run(400.0);
        }
        s.island.open_lyrics(&s.gfx, s.now);
        s.pump();
        let key = s.island.lyrics.key.clone().unwrap();
        let lyrics = match i { 0 => Some(synced.clone()), 1 => Some(plain.clone()), _ => None };
        s.island.set_lyrics(&s.gfx, &key, Ok(lyrics), s.now);
        s.run(1500.0);
        shot(&s, &format!("lyrics_{name}"));
        if i == 0 {
            s.island.lyrics.set_pointer(Some(super::super::lyrics::Hot::Title), None, false, false, s.now);
            s.run(400.0);
            shot(&s, "lyrics_title_hover");
            s.island.lyrics.set_pointer(None, None, false, false, s.now);
            s.run(400.0);
        }
        if i == 1 {
            // The pointer leaves with the panel open: it shrinks with the glass and fades, never sliced.
            s.hover(false);
            for (step, at) in [(40.0, 40), (60.0, 100), (80.0, 180), (100.0, 280)] {
                s.run(step);
                shot(&s, &format!("lyrics_leave_{at}"));
            }
            s.run(1500.0);
            s.hover(true);
            s.run(1500.0);
            continue;
        }
        s.island.close_lyrics(false, s.now);
        s.pump();
        if i == 0 {
            for step in [60.0, 80.0, 100.0] {
                s.run(step);
                shot(&s, &format!("lyrics_close_{}", step as u32));
            }
            s.run(1500.0);
            shot(&s, "lyrics_home");
        }
        s.run(1500.0);
    }
    shot(&s, "lyrics_home_muted");
}

/// Paints the open card twice under different whole-pixel translations (as DComp's atlas offsets differ between frames)
/// and checks the label pixels come out identical once shifted back.
#[test]
#[ignore]
fn text_is_stable_across_offsets_sweep() {
    use windows::Win32::Graphics::{Direct2D::*, Direct2D::Common::*, Dxgi::Common::*};
    let hwnd = unsafe { CreateWindowExW(WS_EX_NOREDIRECTIONBITMAP, w!("STATIC"), w!("sim"), WS_POPUP, 0, 0, WIN_W as i32, WIN_H as i32, None, None, None, None).unwrap() };
    let gfx = Gfx::new(hwnd).unwrap();
    let island = Island::new(&gfx, "#8ab4f8", Some(20.0), false).unwrap();
    let mut s = Sim { gfx, island, timers: Vec::new(), now: 10000.0 };
    let size = D2D_SIZE_U { width: WIN_W as u32 + 200, height: WIN_H as u32 + 200 };
    s.gfx.resize((WIN_W as u32, WIN_H as u32), 1.0).unwrap();
    let mut context = None;
    s.gfx.draw(Rect::new(0.0, 0.0, WIN_W, WIN_H), |dc| context = Some(unsafe { dc.GetDevice().unwrap().CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE).unwrap() })).unwrap();
    let dc = context.unwrap();
    let mut props = D2D1_BITMAP_PROPERTIES1 { pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED }, dpiX: 96.0, dpiY: 96.0, bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET, ..Default::default() };
    let bitmap = unsafe { dc.CreateBitmap(size, None, 0, &props).unwrap() };
    props.bitmapOptions = D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW;
    let staging = unsafe { dc.CreateBitmap(size, None, 0, &props).unwrap() };
    s.run(1500.0);
    s.hover(true);
    s.run(2500.0);
    let grab = |s: &Sim, dx: f32, dy: f32| -> Vec<u8> {
        unsafe {
            dc.SetTarget(&bitmap);
            dc.BeginDraw();
            dc.Clear(Some(&rgb(0x101018, 1.0)));
            dc.SetTransform(&d2d(translate(dx, dy)));
            s.island.paint(&s.gfx, &dc, Rect::new(0.0, 0.0, WIN_W, WIN_H), s.now);
            dc.EndDraw(None, None).unwrap();
            staging.CopyFromBitmap(None, &bitmap, None).unwrap();
            let map = staging.Map(D2D1_MAP_OPTIONS_READ).unwrap();
            let mut out = Vec::new();
            for y in 0..WIN_H as usize { for x in 0..WIN_W as usize { out.push(*map.bits.add((y + dy as usize) * map.pitch as usize + (x + dx as usize) * 4 + 1)); } }
            staging.Unmap().unwrap();
            out
        }
    };
    let base = grab(&s, 0.0, 0.0);
    for (dx, dy) in [(1.0, 1.0), (37.0, 11.0), (100.0, 151.0), (7.0, 64.0)] {
        let other = grab(&s, dx, dy);
        let differ = base.iter().zip(&other).filter(|(a, b)| a.abs_diff(**b) > 8).count();
        println!("offset ({dx}, {dy}): {differ} pixels differ");
        let (w, h) = (WIN_W as i32, WIN_H as i32);
        for (sx, sy) in [(0, -1), (0, 1), (-1, 0), (1, 0)] {
            let n = (1..h - 1).flat_map(|y| (1..w - 1).map(move |x| (x, y))).filter(|&(x, y)| base[(y * w + x) as usize].abs_diff(other[((y + sy) * w + x + sx) as usize]) > 8).count();
            println!("   vs base moved ({sx},{sy}): {n}");
        }
        assert_eq!(differ, 0, "text must render the same at every whole-pixel offset");
    }
}

/// The clipboard panel with synthetic rows: a hovered row, a hovered pin, a pressed delete (PEBL_SHOT_DIR).
#[test]
#[ignore]
fn clip_panel_shot_sweep() {
    use windows::Win32::Graphics::{Direct2D::*, Direct2D::Common::*, Dxgi::Common::*};
    use crate::clipboard::{Kind, View};
    use super::super::clip::Hot;
    let dir = std::env::var("PEBL_SHOT_DIR").expect("PEBL_SHOT_DIR");
    let hwnd = unsafe { CreateWindowExW(WS_EX_NOREDIRECTIONBITMAP, w!("STATIC"), w!("sim"), WS_POPUP, 0, 0, WIN_W as i32, WIN_H as i32, None, None, None, None).unwrap() };
    let gfx = Gfx::new(hwnd).unwrap();
    let island = Island::new(&gfx, "#8ab4f8", Some(20.0), false).unwrap();
    let mut s = Sim { gfx, island, timers: Vec::new(), now: 10000.0 };
    let size = D2D_SIZE_U { width: WIN_W as u32, height: WIN_H as u32 };
    s.gfx.resize((size.width, size.height), 1.0).unwrap();
    let mut context = None;
    s.gfx.draw(Rect::new(0.0, 0.0, WIN_W, WIN_H), |dc| context = Some(unsafe { dc.GetDevice().unwrap().CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE).unwrap() })).unwrap();
    let dc = context.unwrap();
    let mut props = D2D1_BITMAP_PROPERTIES1 { pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED }, dpiX: 96.0, dpiY: 96.0, bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET, ..Default::default() };
    let bitmap = unsafe { dc.CreateBitmap(size, None, 0, &props).unwrap() };
    props.bitmapOptions = D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW;
    let staging = unsafe { dc.CreateBitmap(size, None, 0, &props).unwrap() };
    let shot = |s: &Sim, name: &str| unsafe {
        dc.SetTarget(&bitmap);
        dc.BeginDraw();
        dc.Clear(Some(&rgb(0x5a6a80, 1.0)));
        s.island.paint(&s.gfx, &dc, Rect::new(0.0, 0.0, WIN_W, WIN_H), s.now);
        dc.EndDraw(None, None).unwrap();
        staging.CopyFromBitmap(None, &bitmap, None).unwrap();
        let map = staging.Map(D2D1_MAP_OPTIONS_READ).unwrap();
        let (w, h) = (size.width as usize, size.height as usize);
        let mut rgba = vec![0u8; w * h * 4];
        for y in 0..h { for x in 0..w {
            let p = map.bits.add(y * map.pitch as usize + x * 4);
            let o = (y * w + x) * 4;
            rgba[o] = *p.add(2); rgba[o + 1] = *p.add(1); rgba[o + 2] = *p; rgba[o + 3] = 255;
        } }
        staging.Unmap().unwrap();
        std::fs::write(format!("{dir}/{name}.png"), crate::clipboard::encode_png(size.width, size.height, &rgba).unwrap()).unwrap();
    };
    let view = |id: u64, kind: Kind, preview: &str, lines: usize| View { id, kind, preview: preview.into(), chars: preview.len(), lines, pinned: id == 2, ts: 0, width: 640, height: 480, rich: false, source: Some("Notepad".into()), path: (kind == Kind::Files).then(|| std::sync::Arc::from(preview)) };
    s.run(1500.0);
    s.hover(true);
    s.run(1500.0);
    s.island.open_panel(s.now);
    s.pump();
    let list = vec![view(4, Kind::Text, "Meeting moved to 4:30 tomorrow, same room", 1), view(3, Kind::Files, "C:\\Docs\\report-final.pdf", 1), view(2, Kind::Text, "npm run build && npm run deploy", 1), view(1, Kind::Text, "Line one\nLine two\nLine three", 3)];
    s.island.set_clip_list(list, s.now);
    // Copied files ask for their shell icon once (by extension); a synthetic one stands in for the shell's.
    assert_eq!(s.island.panel.wanted_icons(), vec![(".pdf".to_string(), std::path::PathBuf::from("C:\\Docs\\report-final.pdf"))]);
    assert!(s.island.panel.wanted_icons().is_empty());
    let size = 20;
    let bgra = (0..size * size).flat_map(|i| if (i / size + i % size) % 6 < 3 { [40u8, 40, 220, 255] } else { [30, 30, 160, 255] }).collect();
    s.island.panel.set_icon(crate::search::win::icons::Icon { key: ".pdf".into(), size, bgra });
    s.run(1500.0);
    shot(&s, "clip_rest");
    s.island.panel.set_pointer(Some(Hot::Row(4)), None, s.now);
    s.run(400.0);
    shot(&s, "clip_row_hover");
    s.island.panel.set_pointer(Some(Hot::Pin(4)), None, s.now);
    s.run(400.0);
    shot(&s, "clip_pin_hover");
    s.island.panel.set_pointer(Some(Hot::Del(4)), Some(Hot::Del(4)), s.now);
    s.run(400.0);
    shot(&s, "clip_del_press");
}

/// A device loss rebuilds the graphics: the frame after the rebuild (and after a hide/show release) is pixel-identical.
#[test]
#[ignore = "needs a GPU; PEBL_SHOT_DIR"]
fn device_recovery_sweep() {
    use windows::Win32::Graphics::{Direct2D::*, Direct2D::Common::*, Dxgi::Common::*};
    let dir = std::env::var("PEBL_SHOT_DIR").expect("PEBL_SHOT_DIR");
    let hwnd = unsafe { CreateWindowExW(WS_EX_NOREDIRECTIONBITMAP, w!("STATIC"), w!("sim"), WS_POPUP, 0, 0, WIN_W as i32, WIN_H as i32, None, None, None, None).unwrap() };
    let gfx = Gfx::new(hwnd).unwrap();
    let island = Island::new(&gfx, "#8ab4f8", Some(20.0), false).unwrap();
    let mut s = Sim { gfx, island, timers: Vec::new(), now: 10000.0 };
    let size = D2D_SIZE_U { width: WIN_W as u32, height: WIN_H as u32 };
    s.gfx.resize((size.width, size.height), 1.0).unwrap();
    s.hover(true);
    s.run(1500.0);
    let render = |s: &Sim, name: &str| unsafe {
        let mut context = None;
        s.gfx.draw(Rect::new(0.0, 0.0, WIN_W, WIN_H), |dc| context = Some(dc.GetDevice().unwrap().CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE).unwrap())).unwrap();
        let dc = context.unwrap();
        let mut props = D2D1_BITMAP_PROPERTIES1 { pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED }, dpiX: 96.0, dpiY: 96.0, bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET, ..Default::default() };
        let bitmap = dc.CreateBitmap(size, None, 0, &props).unwrap();
        props.bitmapOptions = D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW;
        let staging = dc.CreateBitmap(size, None, 0, &props).unwrap();
        dc.SetTarget(&bitmap);
        dc.BeginDraw();
        dc.Clear(Some(&rgb(0x5a6a80, 1.0)));
        s.island.paint(&s.gfx, &dc, Rect::new(0.0, 0.0, WIN_W, WIN_H), s.now);
        dc.EndDraw(None, None).unwrap();
        staging.CopyFromBitmap(None, &bitmap, None).unwrap();
        let map = staging.Map(D2D1_MAP_OPTIONS_READ).unwrap();
        let (w, h) = (size.width as usize, size.height as usize);
        let mut rgba = vec![0u8; w * h * 4];
        for y in 0..h { for x in 0..w {
            let p = map.bits.add(y * map.pitch as usize + x * 4);
            let o = (y * w + x) * 4;
            rgba[o] = *p.add(2); rgba[o + 1] = *p.add(1); rgba[o + 2] = *p; rgba[o + 3] = 255;
        } }
        staging.Unmap().unwrap();
        std::fs::write(format!("{dir}/{name}.png"), crate::clipboard::encode_png(size.width, size.height, &rgba).unwrap()).unwrap();
        rgba
    };
    let before = render(&s, "device_before");
    let start = std::time::Instant::now();
    s.gfx.recover(hwnd).unwrap();
    s.island.reset_device(&s.gfx).unwrap();
    println!("recover: {:?}", start.elapsed());
    assert!(s.island.dirty_all);
    assert!(before == render(&s, "device_recovered"), "frame differs after device recovery");
    // Hidden: the surface and caches go; showing makes the surface again.
    s.gfx.release();
    s.island.drop_gpu();
    s.gfx.resize((size.width, size.height), 1.0).unwrap();
    assert!(before == render(&s, "device_released"), "frame differs after release");
}

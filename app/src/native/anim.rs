//! Transition engine: easing curves (two sampled springs, exact cubic Beziers) and start / retarget / reverse rules
//! following css-transitions-1, so values behave correctly when the cursor leaves mid-animation.

/// Apple's spring model (SwiftUI `spring(duration:bounce:)`): damping ratio 1 - bounce. Opening uses `bounce` 0.25
/// (between Apple's `.snappy` and `.bouncy`, ~2.8 % overshoot); closing the overshoot-free `.smooth`.
const OPEN_BOUNCE: f64 = 0.25;
/// How far `Ease::Bounce` runs past its target, as a fraction of the distance (asserted in the tests).
pub const OPEN_OVERSHOOT: f32 = 0.029;

/// Step response of the spring at progress `x` through its settling time (within 0.1 % of the target).
fn spring(bounce: f64, x: f32) -> f32 {
    if x >= 1.0 {
        return 1.0;
    }
    let z = 1.0 - bounce;
    // ω·t at the settle point: (1 + u)e^-u = 0.001 when critically damped; the decay envelope e^-zu / ωd otherwise.
    let wd = (1.0 - z * z).max(0.0).sqrt();
    let settle = if wd < 1e-6 { 9.233 } else { (1000f64.ln() - wd.ln()) / z };
    let u = x as f64 * settle;
    let v = if wd < 1e-6 { 1.0 - (-u).exp() * (1.0 + u) } else { 1.0 - (-z * u).exp() * ((wd * u).cos() + z / wd * (wd * u).sin()) };
    v as f32
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Ease {
    Linear,
    /// CSS `ease`.
    Ease,
    EaseInOut,
    EaseOut,
    Bezier(f32, f32, f32, f32),
    /// Apple-style spring with a restrained bounce.
    Bounce,
    /// Apple-style spring without overshoot (`.smooth`).
    Close,
}

impl Ease {
    /// `--spring` as the island resolves it: bouncy while open (hovered), overshoot-free while closed.
    pub fn spring(open: bool) -> Ease {
        if open { Ease::Bounce } else { Ease::Close }
    }

    pub fn apply(self, x: f32) -> f32 {
        let x = x.clamp(0.0, 1.0);
        match self {
            Ease::Linear => x,
            Ease::Ease => bezier(0.25, 0.1, 0.25, 1.0, x),
            Ease::EaseInOut => bezier(0.42, 0.0, 0.58, 1.0, x),
            Ease::EaseOut => bezier(0.0, 0.0, 0.58, 1.0, x),
            Ease::Bezier(a, b, c, d) => bezier(a, b, c, d, x),
            Ease::Bounce => spring(OPEN_BOUNCE, x),
            Ease::Close => spring(0.0, x),
        }
    }
}

/// `cubic-bezier(x1, y1, x2, y2)` at input progress `x` (Newton, then bisection as a fallback, like browsers).
fn bezier(x1: f32, y1: f32, x2: f32, y2: f32, x: f32) -> f32 {
    let (x1, y1, x2, y2, x) = (x1 as f64, y1 as f64, x2 as f64, y2 as f64, x as f64);
    let curve = |a: f64, b: f64, t: f64| 3.0 * a * t * (1.0 - t) * (1.0 - t) + 3.0 * b * t * t * (1.0 - t) + t * t * t;
    let slope = |a: f64, b: f64, t: f64| 3.0 * a * (1.0 - t) * (1.0 - t) + 6.0 * (b - a) * t * (1.0 - t) + 3.0 * (1.0 - b) * t * t;
    let mut t = x;
    for _ in 0..8 {
        let error = curve(x1, x2, t) - x;
        if error.abs() < 1e-7 {
            return curve(y1, y2, t) as f32;
        }
        let d = slope(x1, x2, t);
        if d.abs() < 1e-6 {
            break;
        }
        t -= error / d;
    }
    let (mut lo, mut hi) = (0.0, 1.0);
    t = x;
    for _ in 0..40 {
        if curve(x1, x2, t) < x { lo = t } else { hi = t }
        t = (lo + hi) / 2.0;
    }
    curve(y1, y2, t) as f32
}

/// One entry of a `transition` list: duration and delay in ms.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spec {
    pub dur: f32,
    pub delay: f32,
    pub ease: Ease,
}

/// Not in the transition list: the value jumps.
pub const JUMP: Spec = Spec { dur: 0.0, delay: 0.0, ease: Ease::Linear };

pub const fn t(dur: f32, ease: Ease) -> Spec {
    Spec { dur, delay: 0.0, ease }
}
pub const fn td(dur: f32, ease: Ease, delay: f32) -> Spec {
    Spec { dur, delay, ease }
}

pub const ISLAND_TIME_SCALE: f32 = 0.784;

pub const fn island_t(dur: f32, ease: Ease) -> Spec {
    t(dur * ISLAND_TIME_SCALE, ease)
}

pub const fn island_td(dur: f32, ease: Ease, delay: f32) -> Spec {
    td(dur * ISLAND_TIME_SCALE, ease, delay * ISLAND_TIME_SCALE)
}

/// Shared direct-manipulation feedback; entrances and shell choreography use their own timings.
pub const CONTROL_HOVER: Spec = t(160.0, Ease::Ease);
pub const fn control_scale(pressed: bool) -> Spec {
    // Small moves glide, both ways: a spring on a pixel or two only reads as jitter.
    if pressed { t(100.0, Ease::EaseOut) } else { t(200.0, Ease::EaseOut) }
}

/// A transitionable number. Time is in ms on the app clock.
#[derive(Clone, Copy, Debug)]
pub struct Prop {
    from: f32,
    to: f32,
    start: f64,
    dur: f32,
    delay: f32,
    ease: Ease,
    running: bool,
    carry_speed: f32,
    /// css-transitions-1 "reversing-adjusted start value" and "reversing shortening factor".
    reverse_from: f32,
    shortening: f32,
}

impl Prop {
    pub const fn new(value: f32) -> Self {
        Prop { from: value, to: value, start: 0.0, dur: 0.0, delay: 0.0, ease: Ease::Linear, running: false, carry_speed: 0.0, reverse_from: value, shortening: 1.0 }
    }

    fn progress(&self, now: f64) -> f32 {
        if self.dur <= 0.0 {
            return if now >= self.start + self.delay as f64 { 1.0 } else { 0.0 };
        }
        (((now - self.start - self.delay as f64) / self.dur as f64) as f32).clamp(0.0, 1.0)
    }

    pub fn get(&self, now: f64) -> f32 {
        if !self.running {
            return self.to;
        }
        let p = self.progress(now);
        if p >= 1.0 {
            return self.to;
        }
        let value = self.from + (self.to - self.from) * self.ease.apply(p);
        if self.carry_speed == 0.0 {
            return value;
        }
        // Match the incoming velocity at the splice, then blend back to the original curve
        // with zero correction and zero slope before the bounce.
        let elapsed = p * self.dur;
        let blend = (1.0 - elapsed / (self.dur * 0.4).min(90.0)).max(0.0);
        value + self.carry_speed * elapsed * blend * blend
    }

    /// The value it is heading to (the after-change style).
    pub fn target(&self) -> f32 {
        self.to
    }

    /// True while the value can still change.
    pub fn moving(&self, now: f64) -> bool {
        self.running && now < self.end_time()
    }

    pub fn end_time(&self) -> f64 {
        self.start + (self.delay + self.dur) as f64
    }

    pub fn start_delay(&self) -> f64 {
        f64::from(self.delay.max(0.0))
    }

    /// A style change: the property's after-change value is `target`, with the transition `spec` from the new style.
    pub fn set(&mut self, target: f32, spec: Spec, now: f64) {
        let running = self.moving(now);
        if running && self.to == target {
            return; // already heading there
        }
        let current = self.get(now);
        let combined = spec.dur.max(0.0) + spec.delay;
        if !running && current == target {
            return;
        }
        if combined <= 0.0 || (running && current == target) {
            *self = Prop::new(target);
            return;
        }
        if running && target == self.reverse_from {
            // Reversing a transition part-way: the way back takes proportionally less time.
            let eased = self.ease.apply(self.progress(now));
            let factor = (eased * self.shortening + 1.0 - self.shortening).abs().clamp(0.0, 1.0);
            *self = Prop {
                from: current,
                to: target,
                start: now,
                dur: spec.dur * factor,
                delay: if spec.delay < 0.0 { spec.delay * factor } else { spec.delay },
                ease: spec.ease,
                running: true,
                carry_speed: 0.0,
                reverse_from: self.to,
                shortening: factor,
            };
            return;
        }
        *self = Prop { from: current, to: target, start: now, dur: spec.dur, delay: spec.delay, ease: spec.ease, running: true, carry_speed: 0.0, reverse_from: current, shortening: 1.0 };
    }

    /// Retarget a moving shell without a sudden change in speed. At rest, use the normal transition.
    pub fn set_shell(&mut self, target: f32, spec: Spec, now: f64) {
        if !self.moving(now) || self.to == target || spec.dur <= 0.0 {
            self.set(target, spec, now);
            return;
        }
        let sample = 0.25;
        let current = self.get(now);
        let velocity = (current - self.get(now - sample)) / sample as f32;
        let spec = Spec { delay: 0.0, ..spec };
        self.set(target, spec, now);
        if !self.running && velocity != 0.0 {
            self.start = now;
            self.dur = spec.dur;
            self.running = true;
        }
        if self.dur > 0.0 {
            let launch_speed = (self.get(now + sample) - current) / sample as f32;
            self.carry_speed = velocity - launch_speed;
        }
    }

    /// Jump straight to `value` (no transition), cancelling any running one.
    pub fn snap(&mut self, value: f32) {
        *self = Prop::new(value);
    }
}

/// `ease-in-out` keyframe glide helper for script-driven (WAAPI-style) animations.
#[derive(Clone, Copy, Debug)]
pub struct Glide {
    pub from: f32,
    pub to: f32,
    pub start: f64,
    pub dur: f32,
    pub ease: Ease,
}

impl Glide {
    pub fn progress(&self, now: f64) -> f32 {
        if self.dur <= 0.0 { 1.0 } else { (((now - self.start) / self.dur as f64) as f32).clamp(0.0, 1.0) }
    }
    pub fn value(&self, now: f64) -> f32 {
        self.from + (self.to - self.from) * self.ease.apply(self.progress(now))
    }
    pub fn done(&self, now: f64) -> bool {
        now >= self.start + self.dur as f64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn easings() {
        assert_eq!(Ease::Bounce.apply(0.0), 0.0);
        assert_eq!(Ease::Bounce.apply(1.0), 1.0);
        // Overshoot of damping ratio 0.75: e^(-pi z / sqrt(1 - z^2)) = 2.8 %; the smooth spring never passes 1.
        let peak = (0..=1000).map(|i| Ease::Bounce.apply(i as f32 / 1000.0)).fold(0.0, f32::max);
        assert!((peak - 1.028).abs() < 2e-3 && peak - 1.0 <= OPEN_OVERSHOOT, "{peak}");
        assert!((0..=1000).all(|i| Ease::Close.apply(i as f32 / 1000.0) <= 1.0));
        assert!((Ease::Close.apply(0.999) - 1.0).abs() < 2e-3);
        assert!((Ease::EaseInOut.apply(0.5) - 0.5).abs() < 1e-4);
        assert!((Ease::Ease.apply(0.25) - 0.4094).abs() < 2e-3); // known value of `ease` at 25 %
    }

    #[test]
    fn presses_and_hover_rises_never_overshoot() {
        // A press (1 -> 0.96) released at any moment, the way buttons and tiles retarget (set_shell), and a hover rise.
        for release in [0.0, 20.0, 50.0, 80.0, 150.0] {
            let mut p = Prop::new(1.0);
            p.set_shell(0.96, control_scale(true), 0.0);
            p.set_shell(1.0, control_scale(false), release);
            let mut last = f32::MIN;
            for i in 0..=600 {
                let now = release + i as f64;
                let v = p.get(now);
                assert!(v <= 1.0 + 1e-4 && v >= 0.96 - 0.004, "release at {release}: {v} at {now}");
                // Once the release has turned it round, it only grows: no wobble.
                if i > 100 { assert!(v >= last - 1e-5, "release at {release}: dips at {now}"); }
                last = v;
            }
        }
        let mut rise = Prop::new(0.0);
        rise.set(1.0, t(180.0, Ease::EaseOut), 0.0);
        assert!((0..=400).all(|i| rise.get(i as f64) <= 1.0));
    }

    #[test]
    fn transitions_follow_css() {
        let mut p = Prop::new(0.0);
        p.set(100.0, t(1000.0, Ease::Linear), 0.0);
        assert_eq!(p.get(500.0), 50.0);
        // Reversing at 50 % takes half the time back.
        p.set(0.0, t(1000.0, Ease::Linear), 500.0);
        assert_eq!(p.get(750.0), 25.0);
        assert!(!p.moving(1000.0));
        // A delayed zero-length transition holds, then jumps.
        let mut q = Prop::new(1.0);
        q.set(0.0, td(0.0, Ease::Linear, 400.0), 0.0);
        assert_eq!(q.get(399.0), 1.0);
        assert_eq!(q.get(400.0), 0.0);
        // Not transitioned: jumps at once.
        q.set(5.0, JUMP, 500.0);
        assert_eq!(q.get(500.0), 5.0);
    }
}


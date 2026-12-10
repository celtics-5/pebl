//! Accent colours (`soften`, `hsl`, `from_pixels`), ported from the original JS. Float math mirrors JS:
//! `%` is fmod (keeps the sign) and `Math.round` rounds half up, so results match byte for byte.

fn round(x: f64) -> f64 {
    (x + 0.5).floor()
}

fn hue(r: f64, g: f64, b: f64, max: f64, d: f64) -> f64 {
    if max == r { ((g - b) / d) % 6.0 } else if max == g { (b - r) / d + 2.0 } else { (r - g) / d + 4.0 }
}

/// Hue in degrees (any range), saturation and lightness in 0..1 to "#rrggbb".
pub fn hsl(h: f64, s: f64, l: f64) -> String {
    let k = |n: f64| (n + h / 30.0) % 12.0;
    let a = s * l.min(1.0 - l);
    let f = |n: f64| round(255.0 * (l - a * (-1.0f64).max((k(n) - 3.0).min(9.0 - k(n)).min(1.0)))) as i64;
    format!("#{:02x}{:02x}{:02x}", f(0.0), f(8.0), f(4.0))
}

/// Keeps the hue, fixes lightness/saturation so any color gives a soft accent that reads on dark glass.
pub fn soften(r: f64, g: f64, b: f64) -> String {
    let (r, g, b) = (r / 255.0, g / 255.0, b / 255.0);
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let d = max - min;
    let h = if d != 0.0 { hue(r, g, b, max, d) } else { 0.0 };
    let l = (max + min) / 2.0;
    let s = if d != 0.0 { d / (1.0 - (2.0 * l - 1.0).abs()) } else { 0.0 };
    hsl(h * 60.0, if d < 0.06 { 0.12 } else { s.max(0.5).min(0.9) }, 0.8)
}

/// Vivid pixels by hue (24 bins of 15°: weight and weighted r, g, b), plus the plain average and pixel count. The
/// weight favours saturated, bright pixels; near-black and grey ones only count toward the average.
struct Hues {
    bins: [[f64; 4]; 24],
    avg: (f64, f64, f64),
    n: f64,
    total: f64,
}

impl Hues {
    /// How much a pixel counts: saturated and bright most; near-black and grey not at all.
    fn weight(r: f64, g: f64, b: f64) -> f64 {
        let (max, min) = (r.max(g).max(b), r.min(g).min(b));
        if max < 40.0 || max - min < 24.0 {
            return 0.0;
        }
        let d = max - min;
        (d / max) * (d / max) * (max / 255.0)
    }

    fn of(pixels: impl Iterator<Item = (f64, f64, f64)>) -> Hues {
        let mut bins = [[0.0f64; 4]; 24]; // w, r, g, b
        let (mut ar, mut ag, mut ab, mut n, mut total) = (0.0, 0.0, 0.0, 0.0, 0.0);
        for (r, g, b) in pixels {
            ar += r;
            ag += g;
            ab += b;
            n += 1.0;
            let w = Hues::weight(r, g, b);
            if w == 0.0 {
                continue;
            }
            let (max, min) = (r.max(g).max(b), r.min(g).min(b));
            let d = max - min;
            let h = (hue(r, g, b, max, d) * 60.0 + 360.0) % 360.0;
            let bin = &mut bins[(h / 15.0).floor() as usize % 24];
            bin[0] += w;
            bin[1] += r * w;
            bin[2] += g * w;
            bin[3] += b * w;
            total += w;
        }
        Hues { bins, avg: (ar / n, ag / n, ab / n), n, total }
    }

    /// Too little colour to pick a hue from.
    fn grey(&self) -> bool {
        self.total < self.n * 0.02
    }

    /// A bin with half of each neighbour.
    fn score(&self, i: usize) -> f64 {
        self.bins[(i + 23) % 24][0] * 0.5 + self.bins[i][0] + self.bins[(i + 1) % 24][0] * 0.5
    }

    /// The best-scoring bin (the first on a tie).
    fn best(&self) -> usize {
        let (mut best, mut best_score) = (0, -1.0);
        for i in 0..24 {
            if self.score(i) > best_score {
                (best, best_score) = (i, self.score(i));
            }
        }
        best
    }

    /// The bin's weighted average colour.
    fn color(&self, i: usize) -> (f64, f64, f64) {
        let p = self.bins[i];
        (p[1] / p[0], p[2] / p[0], p[3] / p[0])
    }
}

/// Most prominent vivid hue in an RGBA thumbnail (gray images fall back to their average).
pub fn from_pixels(rgba: &[u8]) -> String {
    let hues = Hues::of(rgba.chunks_exact(4).map(|p| (p[0] as f64, p[1] as f64, p[2] as f64)));
    if hues.grey() {
        return soften(hues.avg.0, hues.avg.1, hues.avg.2);
    }
    let (r, g, b) = hues.color(hues.best());
    soften(r, g, b)
}

/// Where a cover makes the best backdrop: the top-left (in its pixels) of the `w` x `h` window with the most vivid colour
/// (weighted as `Hues` weighs it) and the most variety of hue (several colours blur into a gradient, one into a flat
/// fill). Whites, blacks and greys count for nothing either way: black next to white is contrast, not colour. The centre on
/// a grey cover. Also that window's mean brightness (0-1). `bgra`: the
/// decoded cover, `side` pixels square.
pub fn focus(bgra: &[u8], side: usize, w: usize, h: usize) -> (usize, usize, f32) {
    const CELL: usize = 8;
    const EDGE_COST: f64 = 2.0;
    /// Mean in-cell contrast that costs nothing: a patch's outline is fine, only dense detail (lettering) is busy.
    const EDGE_FREE: f64 = 0.05;
    let n = side / CELL;
    if n == 0 || bgra.len() < side * side * 4 {
        return (0, 0, 0.5);
    }
    // Four samples per 8 px cell.
    let (mut vivid, mut light, mut rgb, mut plain, mut edge, mut avg) = (vec![0.0f64; n * n], vec![0.0f64; n * n], vec![[0.0f64; 3]; n * n], vec![0.0f64; n * n], vec![0.0f64; n * n], vec![[0.0f64; 3]; n * n]);
    let dist = |a: [f64; 3], b: [f64; 3]| (0..3).map(|c| (a[c] - b[c]).powi(2)).sum::<f64>().sqrt() / 441.7;
    for cy in 0..n {
        for cx in 0..n {
            let mut px = [[0.0f64; 3]; 4];
            for (s, (dx, dy)) in [(2, 2), (6, 2), (2, 6), (6, 6)].into_iter().enumerate() {
                let i = ((cy * CELL + dy) * side + cx * CELL + dx) * 4;
                let (r, g, b) = (bgra[i + 2] as f64, bgra[i + 1] as f64, bgra[i] as f64);
                let w = Hues::weight(r, g, b);
                vivid[cy * n + cx] += w;
                // White, grey or black: what should stay out of the close-up.
                if w == 0.0 {
                    plain[cy * n + cx] += 0.25;
                }
                px[s] = [r, g, b];
                light[cy * n + cx] += (0.2126 * r + 0.7152 * g + 0.0722 * b) / 255.0 / 4.0;
                // Colour without its lightness (and without greys), so only hue and saturation make variety.
                let (w, mid) = (Hues::weight(r, g, b).sqrt(), (r + g + b) / 3.0);
                for (c, v) in rgb[cy * n + cx].iter_mut().zip([r, g, b]) {
                    *c += w * (v - mid) / 255.0 / 4.0;
                }
            }
            // Contrast inside the cell (samples 4 px apart): text, logos and fine detail, which blow up into odd shapes.
            // Colour distance, not brightness: red lettering on blue is barely a step in lightness.
            edge[cy * n + cx] = [(0, 1), (2, 3), (0, 2), (1, 3)].iter().map(|&(a, b)| dist(px[a], px[b])).sum::<f64>() / 4.0;
            avg[cy * n + cx] = [0, 1, 2].map(|c| px.iter().map(|p| p[c]).sum::<f64>() / 4.0);
        }
    }
    // And between neighbouring cells: bolder strokes (8-20 px) are edges at this scale.
    for cy in 0..n {
        for cx in 0..n {
            let i = cy * n + cx;
            let right = if cx + 1 < n { dist(avg[i], avg[i + 1]) } else { 0.0 };
            let down = if cy + 1 < n { dist(avg[i], avg[i + n]) } else { 0.0 };
            edge[i] += (right + down) / 2.0;
        }
    }
    let (wc, hc) = ((w / CELL).clamp(1, n), (h / CELL).clamp(1, n));
    let cells_at = |x: usize, y: usize| (y..y + hc).flat_map(move |cy| (x..x + wc).map(move |cx| cy * n + cx));
    let sum = |v: &[f64], x: usize, y: usize| cells_at(x, y).map(|i| v[i]).sum::<f64>();
    let centre = ((n - wc) / 2, (n - hc) / 2);
    // Detail is judged against the calmest window of this cover: busy covers are busy everywhere.
    let calm = (0..=n - hc).flat_map(|y| (0..=n - wc).map(move |x| (x, y))).map(|(x, y)| sum(&edge, x, y)).fold(f64::MAX, f64::min) / (wc * hc) as f64;
    let (mut best, mut best_score) = (centre, 0.0);
    for y in 0..=n - hc {
        for x in 0..=n - wc {
            // Ties go to the window nearest the middle.
            let off = (x as f64 - centre.0 as f64).abs() + (y as f64 - centre.1 as f64).abs();
            let cells = (wc * hc) as f64;
            let mean = [0, 1, 2].map(|c| cells_at(x, y).map(|i| rgb[i][c]).sum::<f64>() / cells);
            let spread = (cells_at(x, y).map(|i| (0..3).map(|c| (rgb[i][c] - mean[c]).powi(2)).sum::<f64>()).sum::<f64>() / cells).sqrt();
            // Every white, grey or black cell in the window costs: the close-up should be colour, edge to edge.
            // Busy detail costs too: a close-up of lettering reads as smeared shapes, a smooth area as colour.
            let score = sum(&vivid, x, y) / cells / 4.0 + spread - 0.6 * sum(&plain, x, y) / cells - EDGE_COST * (sum(&edge, x, y) / cells - calm - EDGE_FREE).max(0.0) - off * 1e-6;
            if score > best_score {
                (best, best_score) = ((x, y), score);
            }
        }
    }
    (best.0 * CELL, best.1 * CELL, (sum(&light, best.0, best.1) / (wc * hc) as f64) as f32)
}

/// `soften` of a "#rrggbb" solid color (a solid-color desktop).
pub fn from_hex(hex: &str) -> Option<String> {
    let h = hex.strip_prefix('#').filter(|h| h.len() == 6 && h.is_ascii())?;
    let c = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok().map(f64::from);
    Some(soften(c(0)?, c(2)?, c(4)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Same generators as the JS reference script (64x36 thumbnails).
    fn mk(f: impl Fn(u32, u32) -> [u32; 3]) -> Vec<u8> {
        let mut v = Vec::new();
        for y in 0..36 {
            for x in 0..64 {
                let c = f(x, y);
                v.extend([c[0].min(255) as u8, c[1].min(255) as u8, c[2].min(255) as u8, 255]);
            }
        }
        v
    }

    #[test]
    fn thumbnails_match_js() {
        assert_eq!(from_pixels(&mk(|x, y| [x * 4, y * 7, (x * y) % 256])), "#f4a9a4");
        let gray = |x: u32, y: u32| {
            let v = 100 + (x + y) % 20;
            if (x * 7 + y * 3) % 50 == 0 { [200, 60, 30] } else { [v, v, v] }
        };
        assert_eq!(from_pixels(&mk(gray)), "#d2c8c6");
        assert_eq!(from_pixels(&mk(|x, y| if x < 40 { [20 + x % 8, 100 + y % 16, 200 + (x + y) % 32] } else { [230, 90 + y % 10, 40] })), "#a3c6f5");
        assert_eq!(from_pixels(&mk(|_, _| [0, 0, 0])), "#d2c6c6");
    }

    #[test]
    fn focus_finds_the_colour() {
        let bgra = |f: &dyn Fn(usize, usize) -> [u8; 3]| (0..256 * 256).flat_map(|i| { let [r, g, b] = f(i % 256, i / 256); [b, g, r, 255] }).collect::<Vec<u8>>();
        // Navy with an orange patch top right: the window holds the patch.
        let (x, y, light) = focus(&bgra(&|x, y| if (190..230).contains(&x) && (20..50).contains(&y) { [240, 120, 30] } else { [20, 24, 60] }), 256, 120, 52);
        // (It may trim a few px off the patch's edge: an outline counts as a little detail.)
        assert!(x <= 190 && x + 120 >= 230 && y <= 24 && y + 52 >= 50, "{x},{y}");
        assert!(light < 0.5);
        // Grey: the middle; white: bright.
        let (x, y, _) = focus(&bgra(&|_, _| [128, 128, 128]), 256, 120, 52);
        assert_eq!((x, y), (64, 104));
        // Red and blue halves: the window takes some of each.
        let (x, _, _) = focus(&bgra(&|x, _| if x < 128 { [220, 40, 30] } else { [30, 60, 210] }), 256, 120, 52);
        assert!(x < 128 && x + 120 > 128, "{x}");
        // Black and white stripes with a colourful patch bottom left: the patch, not the stripes.
        let cover = bgra(&|x, y| if x < 110 && y > 180 { if (x / 20) % 2 == 0 { [230, 60, 120] } else { [60, 120, 230] } } else if (x / 16) % 2 == 0 { [255, 255, 255] } else { [0, 0, 0] });
        let (x, y, _) = focus(&cover, 256, 120, 52);
        assert!(x <= 16 && y >= 150, "{x},{y}");
        // Mostly white with a coloured band at the bottom: the window sits in the band, not over the white.
        let (_, y, _) = focus(&bgra(&|x, y| if y >= 190 { [40 + (x as u8) / 2, 90, 200] } else { [250, 250, 248] }), 256, 100, 43);
        assert!(y >= 190, "{y}");
        assert!(focus(&bgra(&|_, _| [250, 250, 250]), 256, 120, 52).2 > 0.9);
        // Red lettering (thin strokes on dark blue) top, a smooth orange-to-pink glow bottom: off the letters.
        let cover = bgra(&|x, y| if y < 100 { if x % 10 < 4 && y % 12 < 8 { [230, 30, 40] } else { [10, 30, 90] } }
            else if y > 150 { let t = x as f32 / 255.0; [(240.0 * (1.0 - t) + 220.0 * t) as u8, (110.0 * (1.0 - t) + 40.0 * t) as u8, (30.0 * (1.0 - t) + 140.0 * t) as u8] }
            else { [10, 30, 90] });
        let (_, y, _) = focus(&cover, 256, 160, 69);
        assert!(y >= 100, "{y}");
    }

    #[test]
    fn solids_match_js() {
        for (hex, want) in [
            ("#808080", "#d2c6c6"), ("#ff0000", "#fa9e9e"), ("#123456", "#abcced"), ("#ffffff", "#d2c6c6"), ("#000000", "#d2c6c6"),
            ("#a8c7fa", "#9fc1f9"), ("#00ff80", "#9efacc"), ("#c80a96", "#fa9ee2"), ("#0ac81e", "#9efaa8"),
        ] {
            assert_eq!(from_hex(hex).as_deref(), Some(want), "{hex}");
        }
        assert_eq!(from_hex("nope"), None);
    }
}

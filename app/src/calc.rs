//! The calculator's evaluator: arithmetic, percentages and unit conversions. Pure (no UI, no OS), no allocation while
//! evaluating. Anything incomplete or impossible (division by zero, overflow, NaN, units of different kinds) is just
//! `None`.
//!
//! ```text
//! input   = expr [ unit [ "to" | "in" ] unit ]
//! expr    = term { ("+" | "-") term }
//! term    = unary { ("*" | "/") unary | "of" unary }
//! unary   = "-" unary | power
//! power   = primary [ "%" ] [ "^" unary ]
//! primary = number | "(" expr ")" | "sqrt" "(" expr ")"
//! ```
//!
//! Percentages: `p%` alone is p/100. `a + p%` and `a - p%` take p% of `a` when the whole right-hand term is a
//! percentage (`80 + 15%` = 92; `1 + 2 * 10%` adds 0.2). `of` needs a percentage on its left. Parentheses around a
//! percentage make it a plain number.
//!
//! The `in` rule: the first unit after the number is always the source (so `in` there means inches). After it comes
//! `to` or `in` as the keyword, then the target. The keyword may be left out only after the source `in`: `5 in cm` is
//! 5 inches in cm.
//!
//! Output: 12 significant digits, trailing zeros trimmed; exponent form below 1e-6 and from 1e15 up.

/// Longer input is not evaluated.
pub const MAX_LEN: usize = 128;
/// Nested parentheses, minus signs and exponents.
const MAX_DEPTH: u32 = 32;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Value {
    pub number: f64,
    /// The target unit's symbol, for a conversion.
    pub unit: Option<&'static str>,
}

#[derive(Clone, Copy, PartialEq)]
enum Dim {
    Length,
    Temperature,
    Mass,
    Data,
    Speed,
    Volume,
}

#[derive(Clone, Copy)]
struct Unit {
    dim: Dim,
    /// In the dimension's base unit (m, g, bit, km/h, litre); unused for temperatures.
    size: f64,
    symbol: &'static str,
}

const fn unit(dim: Dim, size: f64, symbol: &'static str) -> Unit {
    Unit { dim, size, symbol }
}

const OZ: Unit = unit(Dim::Mass, 28.349523125, "oz");
const FL_OZ: Unit = unit(Dim::Volume, 3.785411784 / 128.0, "fl oz");

/// A unit as written: `oz` is a mass or a fluid ounce, whichever the other side is.
#[derive(Clone, Copy)]
enum Named {
    One(Unit),
    Ounce,
}

fn named(lower: &[u8]) -> Option<Named> {
    use Dim::*;
    const KIB: f64 = 8.0 * 1024.0;
    Some(Named::One(match lower {
        b"mm" => unit(Length, 0.001, "mm"),
        b"cm" => unit(Length, 0.01, "cm"),
        b"m" => unit(Length, 1.0, "m"),
        b"km" => unit(Length, 1000.0, "km"),
        b"in" | b"inch" | b"inches" => unit(Length, 0.0254, "in"),
        b"ft" | b"feet" => unit(Length, 0.3048, "ft"),
        b"yd" => unit(Length, 0.9144, "yd"),
        b"mi" | b"mile" | b"miles" => unit(Length, 1609.344, "mi"),
        b"c" | b"celsius" => unit(Temperature, 1.0, "C"),
        b"f" | b"fahrenheit" => unit(Temperature, 1.0, "F"),
        b"k" | b"kelvin" => unit(Temperature, 1.0, "K"),
        b"g" => unit(Mass, 1.0, "g"),
        b"kg" => unit(Mass, 1000.0, "kg"),
        b"lb" | b"lbs" => unit(Mass, 453.59237, "lb"),
        b"oz" => return Some(Named::Ounce),
        b"bit" | b"bits" => unit(Data, 1.0, "bit"),
        b"b" => unit(Data, 8.0, "B"),
        b"kb" => unit(Data, 8e3, "kB"),
        b"mb" => unit(Data, 8e6, "MB"),
        b"gb" => unit(Data, 8e9, "GB"),
        b"tb" => unit(Data, 8e12, "TB"),
        b"kib" => unit(Data, KIB, "KiB"),
        b"mib" => unit(Data, KIB * 1024.0, "MiB"),
        b"gib" => unit(Data, KIB * 1024.0 * 1024.0, "GiB"),
        b"tib" => unit(Data, KIB * 1024.0 * 1024.0 * 1024.0, "TiB"),
        b"kmh" => unit(Speed, 1.0, "km/h"),
        b"mph" => unit(Speed, 1.609344, "mph"),
        b"ml" => unit(Volume, 0.001, "mL"),
        b"l" => unit(Volume, 1.0, "L"),
        b"gal" => unit(Volume, 3.785411784, "gal"),
        b"floz" => FL_OZ,
        _ => return None,
    }))
}

/// `None` for anything but a finite number.
fn finite(v: f64) -> Option<f64> {
    v.is_finite().then_some(v)
}

/// A sum that is only rounding noise next to its parts (0.1 + 0.2 - 0.3) is zero.
fn add(a: f64, b: f64) -> Option<f64> {
    let sum = a + b;
    finite(if sum.abs() <= a.abs().max(b.abs()) * 4.0 * f64::EPSILON { 0.0 } else { sum })
}

fn convert(v: f64, from: Unit, to: Unit) -> Option<f64> {
    if from.dim != to.dim {
        return None;
    }
    if from.dim != Dim::Temperature {
        return finite(v * from.size / to.size);
    }
    // Affine: by way of Celsius.
    let celsius = match from.symbol {
        "F" => add(v, -32.0)? * 5.0 / 9.0,
        "K" => add(v, -273.15)?,
        _ => v,
    };
    match to.symbol {
        "F" => add(celsius * 9.0 / 5.0, 32.0),
        "K" => add(celsius, 273.15),
        _ => finite(celsius),
    }
}

#[derive(Clone, Copy)]
struct Term {
    v: f64,
    /// Written as a percentage (`v` is already divided by 100).
    percent: bool,
}

fn plain(v: f64) -> Option<Term> {
    finite(v).map(|v| Term { v, percent: false })
}

struct Parser<'a> {
    s: &'a [u8],
    at: usize,
    depth: u32,
}

impl<'a> Parser<'a> {
    fn space(&mut self) {
        while self.s.get(self.at).is_some_and(u8::is_ascii_whitespace) {
            self.at += 1;
        }
    }

    fn eat(&mut self, c: u8) -> bool {
        self.space();
        let found = self.s.get(self.at) == Some(&c);
        self.at += usize::from(found);
        found
    }

    /// The letters next in line (not consumed).
    fn word(&mut self) -> &'a [u8] {
        self.space();
        let rest = &self.s[self.at..];
        &rest[..rest.iter().position(|c| !c.is_ascii_alphabetic()).unwrap_or(rest.len())]
    }

    fn keyword(&mut self, k: &str) -> bool {
        let w = self.word();
        let found = w.eq_ignore_ascii_case(k.as_bytes());
        if found {
            self.at += w.len();
        }
        found
    }

    fn expr(&mut self) -> Option<Term> {
        let mut a = self.term()?;
        loop {
            let sign = if self.eat(b'+') {
                1.0
            } else if self.eat(b'-') {
                -1.0
            } else {
                return Some(a);
            };
            let b = self.term()?;
            let step = if b.percent { a.v * b.v } else { b.v };
            a = plain(add(a.v, sign * step)?)?;
        }
    }

    fn term(&mut self) -> Option<Term> {
        let mut a = self.unary()?;
        loop {
            if self.eat(b'*') {
                a = plain(a.v * self.unary()?.v)?;
            } else if self.eat(b'/') {
                // x / 0 is not finite.
                a = plain(a.v / self.unary()?.v)?;
            } else if self.keyword("of") {
                if !a.percent {
                    return None;
                }
                a = plain(a.v * self.unary()?.v)?;
            } else {
                return Some(a);
            }
        }
    }

    /// Every recursion passes through here, so this is where its depth is capped.
    fn unary(&mut self) -> Option<Term> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return None;
        }
        let term = if self.eat(b'-') {
            let t = self.unary()?;
            Term { v: -t.v, ..t }
        } else {
            self.power()?
        };
        self.depth -= 1;
        Some(term)
    }

    fn power(&mut self) -> Option<Term> {
        let mut base = Term { v: self.primary()?, percent: false };
        if self.eat(b'%') {
            base = Term { v: base.v / 100.0, percent: true };
        }
        if self.eat(b'^') {
            let exponent = self.unary()?.v;
            return plain(base.v.powf(exponent));
        }
        Some(base)
    }

    fn primary(&mut self) -> Option<f64> {
        if self.eat(b'(') {
            let inner = self.expr()?.v;
            return self.eat(b')').then_some(inner);
        }
        if self.keyword("sqrt") {
            if !self.eat(b'(') {
                return None;
            }
            let inner = self.expr()?.v;
            return if self.eat(b')') { finite(inner.sqrt()) } else { None };
        }
        let rest = &self.s[self.at..];
        let len = rest.iter().position(|c| !c.is_ascii_digit() && *c != b'.').unwrap_or(rest.len());
        let number = std::str::from_utf8(&rest[..len]).ok()?.parse().ok()?;
        self.at += len;
        finite(number)
    }

    fn unit(&mut self) -> Option<Named> {
        let w = self.word();
        self.at += w.len();
        // "km/h" is one unit, not a division.
        if w.eq_ignore_ascii_case(b"km") && self.s[self.at..].get(..2).is_some_and(|r| r.eq_ignore_ascii_case(b"/h")) && !self.s.get(self.at + 2).is_some_and(u8::is_ascii_alphabetic) {
            self.at += 2;
            return named(b"kmh");
        }
        if w.eq_ignore_ascii_case(b"fl") || w.eq_ignore_ascii_case(b"fluid") {
            return self.keyword("oz").then_some(Named::One(FL_OZ));
        }
        let mut lower = [0u8; 10]; // "fahrenheit"
        let lower = lower.get_mut(..w.len())?;
        lower.copy_from_slice(w);
        lower.make_ascii_lowercase();
        named(lower)
    }

    fn input(&mut self) -> Option<Value> {
        let number = self.expr()?.v;
        self.space();
        if self.at == self.s.len() {
            return Some(Value { number, unit: None });
        }
        let bare_in = self.word().eq_ignore_ascii_case(b"in");
        let from = self.unit()?;
        if !(self.keyword("to") || self.keyword("in") || bare_in) {
            return None;
        }
        let to = self.unit()?;
        self.space();
        if self.at != self.s.len() {
            return None;
        }
        let (from, to) = match (from, to) {
            (Named::One(a), Named::One(b)) => (a, b),
            (Named::One(a), Named::Ounce) => (a, if a.dim == Dim::Volume { FL_OZ } else { OZ }),
            (Named::Ounce, Named::One(b)) => (if b.dim == Dim::Volume { FL_OZ } else { OZ }, b),
            (Named::Ounce, Named::Ounce) => (OZ, OZ),
        };
        Some(Value { number: convert(number, from, to)?, unit: Some(to.symbol) })
    }
}

pub fn evaluate(input: &str) -> Option<Value> {
    if input.len() > MAX_LEN {
        return None;
    }
    Parser { s: input.as_bytes(), at: 0, depth: 0 }.input()
}

/// The clean result: the number, and the target unit after a conversion.
pub fn format(value: Value) -> String {
    let number = digits(value.number);
    match value.unit {
        Some(unit) => format!("{number} {unit}"),
        None => number,
    }
}

fn digits(v: f64) -> String {
    if v == 0.0 {
        return "0".into(); // also -0
    }
    // Rounded to 12 significant digits first: the exponent is the rounded number's.
    let scientific = format!("{v:.11e}");
    let Some((mantissa, exponent)) = scientific.split_once('e') else { return scientific };
    let trimmed = |s: &str| if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_owned() } else { s.to_owned() };
    match exponent.parse::<i32>() {
        Ok(e) if (-6..15).contains(&e) => trimmed(&format!("{v:.*}", (11 - e).max(0) as usize)),
        _ => format!("{}e{exponent}", trimmed(mantissa)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(input: &str) -> Option<String> {
        evaluate(input).map(format)
    }

    #[track_caller]
    fn check(table: &[(&str, &str)]) {
        for (input, want) in table {
            assert_eq!(shown(input).as_deref(), Some(*want), "{input}");
        }
    }

    #[track_caller]
    fn refused(table: &[&str]) {
        for input in table {
            assert_eq!(shown(input), None, "{input}");
        }
    }

    #[test]
    fn arithmetic() {
        check(&[
            ("2+3*4", "14"),
            ("(2+3)*4", "20"),
            ("10 - 4 - 3", "3"),
            ("100/8/5", "2.5"),
            ("2^3^2", "512"),
            ("-2^2", "-4"),
            ("(-2)^2", "4"),
            ("2^-1", "0.5"),
            ("--3", "3"),
            ("sqrt(16) + 2", "6"),
            ("SQRT ( 2 ) ^ 2", "2"),
            ("0.1 + 0.2", "0.3"),
            ("0.1 + 0.2 - 0.3", "0"),
            ("-0", "0"),
            (".5 + 5.", "5.5"),
            ("1/3", "0.333333333333"),
            ("2/3", "0.666666666667"),
            ("1000000000000000 - 999999999999999", "1"),
            ("123456*1000000", "123456000000"),
            ("10^15", "1e15"),
            ("10^14", "100000000000000"),
            ("1/1000000", "0.000001"),
            ("1/10000000", "1e-7"),
            ("-1.5*10^20", "-1.5e20"),
        ]);
    }

    #[test]
    fn percentages() {
        check(&[
            ("1500 - 19%", "1215"),
            ("20% of 450", "90"),
            ("80 + 15%", "92"),
            ("200 * 15%", "30"),
            ("30 / 15%", "200"),
            ("50%", "0.5"),
            ("-50%", "-0.5"),
            ("100 + -5%", "95"),
            ("100 + 10% + 10%", "121"),
            ("20% of 450 + 10", "100"),
            ("10 + 20% of 50", "20"),
            ("1 + 2 * 10%", "1.2"),
            ("(10 + 5)% of 200", "30"),
            ("100 + (15%)", "100.15"),
        ]);
        refused(&["20 of 450", "50%%", "%", "20% of"]);
    }

    #[test]
    fn conversions() {
        check(&[
            ("180 cm to feet", "5.90551181102 ft"),
            ("180 cm in feet", "5.90551181102 ft"),
            ("65 f in c", "18.3333333333 C"),
            ("0 c to k", "273.15 K"),
            ("32 f to c", "0 C"),
            ("-40 c to f", "-40 F"),
            ("-459.67 f to k", "0 K"),
            ("100 celsius to fahrenheit", "212 F"),
            ("273.15 kelvin in c", "0 C"),
            ("1 mi to km", "1.609344 km"),
            ("2 miles to yd", "3520 yd"),
            ("1 lb to kg", "0.45359237 kg"),
            ("2 lbs in g", "907.18474 g"),
            ("1 oz to g", "28.349523125 g"),
            ("453.59237 g to oz", "16 oz"),
            ("1 gal to l", "3.785411784 L"),
            ("1 l to oz", "33.8140227018 fl oz"),
            ("128 fl oz to gal", "1 gal"),
            ("128 fluid oz to gal", "1 gal"),
            ("128 floz to oz", "128 fl oz"),
            ("16 oz to lb", "1 lb"),
            ("8 oz to ml", "236.5882365 mL"),
            ("100 kmh to mph", "62.1371192237 mph"),
            ("10 km/h to mph", "6.21371192237 mph"),
            ("10 mph to KM/H", "16.09344 km/h"),
            ("1 gb to mb", "1000 MB"),
            ("1 gib to mib", "1024 MiB"),
            ("1 kb to b", "1000 B"),
            ("1 KiB to bits", "8192 bit"),
            ("8 bit in b", "1 B"),
            ("1 tb to gib", "931.322574615 GiB"),
            ("5 in to cm", "12.7 cm"),
            ("5 in cm", "12.7 cm"),
            ("5 in in cm", "12.7 cm"),
            ("5in cm", "12.7 cm"),
            ("5 inches to cm", "12.7 cm"),
            ("12.7 cm in in", "5 in"),
            ("1 ft to inch", "12 in"),
            ("1500 mm to m", "1.5 m"),
            ("(2 + 3) * 2 km to m", "10000 m"),
            ("180CM TO FT", "5.90551181102 ft"),
        ]);
    }

    #[test]
    fn incomplete_or_impossible_is_nothing() {
        refused(&[
            "", "   ", "12 +", "12 *", "(", "(1+2", "1+2)", "sqrt", "sqrt(", "sqrt 4", "sqrt(-1)", "1..2", ".", "1 2",
            "100 cm t", "100 cm to", "100 cm", "100 to cm", "5 in", "5 in to", "5 ft in", "5 inch cm", "5 inches cm",
            "5 cm ft", "5 kg to cm", "1 c to m", "5 cm to ft x", "5 xx to cm", "10 km/hr to mph", "5 fl to ml",
            "1/0", "0/0", "1/(1/0)", "5 / 0%", "0^-1", "10^400", "1/0 cm to m", "(-8)^(1/3)", "abc", "1,5", "2(3)",
            "1e5", "12 °c to f", "٣ + 1", "5 fahrenheitz to c",
        ]);
    }

    #[test]
    fn caps_hold_and_nothing_panics() {
        let deep = |n: usize| format!("{}1{}", "(".repeat(n), ")".repeat(n));
        assert_eq!(shown(&deep(30)).as_deref(), Some("1"));
        assert_eq!(shown(&deep(40)), None);
        assert_eq!(shown(&format!("{}1", "-".repeat(127))), None);
        assert_eq!(shown(&format!("{}1", "2^".repeat(63))), None);
        assert_eq!(shown(&"(".repeat(100_000)), None);
        assert_eq!(shown(&format!("1{}", "+1".repeat(63))).as_deref(), Some("64"));
        assert_eq!(shown(&format!("1{}", " ".repeat(MAX_LEN))), None);
        assert_eq!(shown(&"9".repeat(MAX_LEN)).as_deref(), Some("1e128"));
        // Every prefix and every short soup of the language's pieces.
        let pieces = ["1", "0", ".", "+", "-", "*", "/", "^", "(", ")", "%", " ", "of", "to", "in", "cm", "oz", "km", "/h", "fl", "sqrt", "é"];
        let mut state = 1u64;
        for _ in 0..200_000 {
            let mut text = String::new();
            for _ in 0..12 {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
                text += pieces[(state >> 33) as usize % pieces.len()];
            }
            if let Some(value) = evaluate(&text) {
                assert!(value.number.is_finite(), "{text}");
                format(value);
            }
        }
    }

    /// Typed on the UI thread: far under a millisecond even for the longest inputs.
    #[test]
    fn evaluation_takes_microseconds() {
        let inputs = [format!("1{}", "+1".repeat(63)), "(1500 - 19%) * sqrt(2) ^ 2 km/h to mph".into(), format!("{}1{}", "(".repeat(30), ")".repeat(30))];
        let start = std::time::Instant::now();
        for _ in 0..10_000 {
            for input in &inputs {
                std::hint::black_box(evaluate(std::hint::black_box(input)));
            }
        }
        let each = start.elapsed().as_secs_f64() * 1e6 / 30_000.0;
        println!("evaluate: {each:.3} us on average");
        assert!(each < 100.0, "{each} us");
    }
}

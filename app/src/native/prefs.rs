//! Preferences of the native build, kept in `prefs.json` in the app data folder (next to the clipboard history).

/// Cached IP location (coordinates already rounded to 0.1 degree). `at` is Unix time in ms.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Geo {
    pub lat: f64,
    pub lon: f64,
    pub at: f64,
}

/// Last outside temperature in Celsius. `at` is Unix time in ms.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Temp {
    pub c: f64,
    pub at: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Prefs {
    /// "custom" | "wallpaper"
    pub theme: String,
    /// "#rrggbb", lowercase.
    pub accent: String,
    /// Last accent picked from the wallpaper, "#rrggbb".
    pub wall_accent: Option<String>,
    /// "c" | "f"
    pub units: String,
    /// Strength of the open island's black tint in percent, 0..=100.
    pub glass: u32,
    pub pill_glass: u32,
    pub glass_linked: bool,
    /// Saved monitor device interface path, or None to follow the primary monitor.
    pub monitor: Option<String>,
    pub geo: Option<Geo>,
    pub temp: Option<Temp>,
    pub search: Search,
}

/// File search settings. The folder lists are the user's own choices: the only paths ever saved.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Search {
    /// "user" | "drive" (empty reads as "user").
    pub scope: String,
    /// Folders added to the default ones.
    pub folders: Vec<String>,
    pub excluded: Vec<String>,
}

pub const MAX_FOLDERS: usize = 32;
const MAX_PATH_CHARS: usize = 1024;

impl Search {
    fn from_json(v: &Value) -> Search {
        let list = |key: &str| -> Vec<String> {
            let items = v.get(key).and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
            items.iter().filter_map(Value::as_str).filter(|s| !s.is_empty() && s.chars().nth(MAX_PATH_CHARS).is_none()).take(MAX_FOLDERS).map(str::to_owned).collect()
        };
        let scope = if v.get("scope").and_then(Value::as_str) == Some("drive") { "drive" } else { "user" };
        Search { scope: scope.into(), folders: list("folders"), excluded: list("excluded") }
    }
}

pub const DEFAULT_ACCENT: &str = "#a8c7fa";

impl Default for Prefs {
    fn default() -> Self {
        Prefs {
            theme: "custom".into(),
            accent: DEFAULT_ACCENT.into(),
            wall_accent: None,
            units: "c".into(),
            glass: 60,
            pill_glass: 100,
            glass_linked: false,
            monitor: None,
            geo: None,
            temp: None,
            search: Search { scope: "user".into(), ..Search::default() },
        }
    }
}

use serde_json::{Value, json};
use std::path::PathBuf;

/// `%APPDATA%\pebl`
pub fn data_dir() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("APPDATA")?).join("pebl"))
}

fn hex_color(s: &str) -> Option<String> {
    let b = s.as_bytes();
    (b.len() == 7 && b[0] == b'#' && b[1..].iter().all(u8::is_ascii_hexdigit)).then(|| s.to_ascii_lowercase())
}

fn clamp_glass(v: f64) -> u32 {
    // The minimum is a saved value, not a missing/default sentinel.
    let v = if v.is_nan() { 60.0 } else { v };
    v.clamp(20.0, 100.0) as u32
}

impl Prefs {
    /// The accent in use: the wallpaper's while the theme follows it.
    pub fn shown_accent(&self) -> &str {
        if self.theme == "wallpaper" { self.wall_accent.as_deref().unwrap_or(DEFAULT_ACCENT) } else { &self.accent }
    }

    /// Apply one user-choice value (string as the old JS stored it) with the old JS validation.
    fn set(&mut self, key: &str, v: &str) {
        match key {
            "theme" => self.theme = if v == "wallpaper" { "wallpaper" } else { "custom" }.into(),
            "accent" => self.accent = hex_color(v).unwrap_or_else(|| DEFAULT_ACCENT.into()),
            "wallAccent" => self.wall_accent = hex_color(v),
            "units" => self.units = if v == "f" { "f" } else { "c" }.into(),
            "glass" => self.glass = clamp_glass(v.trim().parse().unwrap_or(f64::NAN)),
            _ => {}
        }
    }

    pub(crate) fn from_json(v: &Value) -> Prefs {
        let mut p = Prefs::default();
        for k in ["theme", "accent", "wallAccent", "units"] {
            if let Some(s) = v.get(k).and_then(Value::as_str) {
                p.set(k, s);
            }
        }
        if let Some(g) = v.get("glass").and_then(Value::as_f64) {
            p.glass = clamp_glass(g);
        }
        p.pill_glass = v.get("pillGlass").and_then(Value::as_f64).map(clamp_glass).unwrap_or(100);
        p.glass_linked = v.get("glassLinked").and_then(Value::as_bool).unwrap_or(false);
        if p.glass_linked { p.pill_glass = p.glass; }
        // Preserve the most transparent appearance of the retired toggle with slider values.
        if v.get("glassMode").and_then(Value::as_bool) == Some(true) { p.glass = 25; p.pill_glass = 25; }
        p.monitor = v.get("monitor").and_then(Value::as_str)
            .filter(|s| !s.is_empty() && s.chars().nth(512).is_none())
            .map(str::to_owned);
        p.geo = v.get("geo").and_then(|g| Some(Geo { lat: g.get("lat")?.as_f64()?, lon: g.get("lon")?.as_f64()?, at: g.get("at")?.as_f64()? }));
        p.temp = v.get("temp").and_then(|t| Some(Temp { c: t.get("c")?.as_f64()?, at: t.get("at")?.as_f64()? }));
        if let Some(search) = v.get("search") {
            p.search = Search::from_json(search);
        }
        p
    }

    pub(crate) fn to_json(&self) -> Value {
        json!({
            "theme": self.theme, "accent": self.accent, "wallAccent": self.wall_accent,
            "units": self.units, "glass": self.glass, "pillGlass": self.pill_glass, "glassLinked": self.glass_linked, "monitor": self.monitor,
            "geo": self.geo.map(|g| json!({"lat": g.lat, "lon": g.lon, "at": g.at})),
            "temp": self.temp.map(|t| json!({"c": t.c, "at": t.at})),
            "search": {"scope": self.search.scope, "folders": self.search.folders, "excluded": self.search.excluded},
        })
    }

    pub fn load() -> Prefs {
        let Some(dir) = data_dir() else { return Prefs::default() };
        let saved = std::fs::read(dir.join("prefs.json")).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok());
        saved.map(|v| Prefs::from_json(&v)).unwrap_or_default()
    }

    pub fn save(&self) -> std::io::Result<()> {
        let dir = data_dir().ok_or_else(|| std::io::Error::other("no APPDATA"))?;
        self.save_in(&dir)
    }

    fn save_in(&self, dir: &std::path::Path) -> std::io::Result<()> {
        std::fs::create_dir_all(dir)?;
        let tmp = dir.join("prefs.json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(&self.to_json())?)?;
        std::fs::rename(&tmp, dir.join("prefs.json")) // replaces an existing file on Windows
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validation() {
        let mut p = Prefs::default();
        for (k, v) in [("theme", "wallpaper"), ("accent", "#A8C7FB"), ("wallAccent", "#00FF00"), ("units", "f"), ("glass", "90")] {
            p.set(k, v);
        }
        assert_eq!((p.theme.as_str(), p.accent.as_str(), p.units.as_str(), p.glass), ("wallpaper", "#a8c7fb", "f", 90));
        assert_eq!(p.wall_accent.as_deref(), Some("#00ff00"));
        for (k, v) in [("theme", "x"), ("accent", "red"), ("wallAccent", "#12345"), ("units", "k")] {
            p.set(k, v);
        }
        assert_eq!((p.theme.as_str(), p.accent.as_str(), p.units.as_str()), ("custom", DEFAULT_ACCENT, "c"));
        assert_eq!(p.wall_accent, None);
        for (v, want) in [("", 60), ("abc", 60), ("0", 20), ("10", 20), ("25", 25), ("500", 100), (" 60 ", 60)] {
            p.set("glass", v);
            assert_eq!(p.glass, want, "{v}");
        }
    }

    #[test]
    fn legacy_preferences_load_without_monitor() {
        let value = json!({
            "theme": "wallpaper",
            "accent": "#123abc",
            "wallAccent": "#abcdef",
            "units": "f",
            "glass": 83,
            "geo": {"lat": 12.3, "lon": -45.6, "at": 789.0},
            "temp": {"c": 21.5, "at": 987.0}
        });

        let p = Prefs::from_json(&value);

        assert_eq!(p.theme, "wallpaper");
        assert_eq!(p.accent, "#123abc");
        assert_eq!(p.wall_accent.as_deref(), Some("#abcdef"));
        assert_eq!(p.units, "f");
        assert_eq!(p.glass, 83);
        assert_eq!(p.monitor, None);
        assert_eq!(p.geo, Some(Geo { lat: 12.3, lon: -45.6, at: 789.0 }));
        assert_eq!(p.temp, Some(Temp { c: 21.5, at: 987.0 }));
    }

    #[test]
    fn monitor_round_trip_preserves_device_interface_path() {
        let monitor = r"\\?\DISPLAY#ACME&0#{4d36e96e-e325-11ce-bfc1-08002be10318}";
        let p = Prefs { monitor: Some(monitor.into()), ..Prefs::default() };

        let json = serde_json::to_string(&p.to_json()).unwrap();
        let encoded: Value = serde_json::from_str(&json).unwrap();
        assert_eq!(encoded["monitor"], monitor);
        let back = Prefs::from_json(&encoded);
        assert_eq!(back.monitor.as_deref(), Some(monitor));
        assert_eq!(back, p);
    }

    #[test]
    fn monitor_input_validation_and_unicode_length_boundary() {
        let non_ascii = char::from_u32(0x00E9).unwrap().to_string();
        for value in [
            json!({}),
            json!({"monitor": null}),
            json!({"monitor": 17}),
            json!({"monitor": []}),
            json!({"monitor": ""}),
            json!({"monitor": non_ascii.repeat(513)}),
        ] {
            assert_eq!(Prefs::from_json(&value).monitor, None, "{value}");
        }

        let max_length = non_ascii.repeat(512);
        let accepted = Prefs::from_json(&json!({"monitor": max_length}));
        let expected = non_ascii.repeat(512);
        assert_eq!(accepted.monitor.as_deref(), Some(expected.as_str()));

        let encoded_none = Prefs::default().to_json();
        assert!(encoded_none["monitor"].is_null());
    }

    #[test]
    fn search_settings_default_validate_and_round_trip() {
        // A file from before File Search loads with the defaults.
        let old = Prefs::from_json(&json!({"glass": 83}));
        assert_eq!((old.search.scope.as_str(), old.search.folders.len(), old.search.excluded.len()), ("user", 0, 0));
        for bad in [json!(null), json!(7), json!({"scope": "x", "folders": "no", "excluded": [1, "", "a".repeat(1025)]})] {
            assert_eq!(Prefs::from_json(&json!({"search": bad})).search, Prefs::default().search, "{bad}");
        }
        let many: Vec<String> = (0..40).map(|n| format!("D:\\\\wi{n}")).collect();
        let p = Prefs::from_json(&json!({"search": {"scope": "drive", "folders": many, "excluded": ["D:\\\\x"]}}));
        assert_eq!((p.search.scope.as_str(), p.search.folders.len(), p.search.excluded.len()), ("drive", MAX_FOLDERS, 1));
        assert_eq!(Prefs::from_json(&p.to_json()), p);
    }

    #[test]
    fn round_trip_and_newer_cache() {
        let dir = std::env::temp_dir().join(format!("pebl-prefs-test-{}", std::process::id()));
        let mut p = Prefs { glass: 61, wall_accent: Some("#112233".into()), ..Prefs::default() };
        p.geo = Some(Geo { lat: 1.5, lon: 2.5, at: 100.0 });
        p.temp = Some(Temp { c: 3.0, at: 100.0 });
        p.save_in(&dir).unwrap();
        p.save_in(&dir).unwrap(); // overwrite path
        let back = Prefs::from_json(&serde_json::from_slice(&std::fs::read(dir.join("prefs.json")).unwrap()).unwrap());
        assert_eq!(back, p);
        std::fs::remove_dir_all(&dir).ok();
    }
}

//! Weather for the idle row: IP location (rounded to 0.1 degree) then the current temperature, over WinHTTP.
//! Port of `locate`/`refreshWeather` in src/main.js. Only the rounded coordinates are sent to open-meteo.

use super::prefs::{Geo, Temp};
use serde_json::Value;
use std::{
    sync::{
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc::{RecvTimeoutError, Sender, channel},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub enum Update {
    Geo(Geo),
    Temp(Temp),
}

const GEO_TTL_MS: f64 = 6.0 * 3600e3;
const REFRESH: Duration = Duration::from_secs(15 * 60);
/// First retry after a failed fetch (offline at launch); doubles up to REFRESH.
const RETRY: Duration = Duration::from_secs(60);

fn now_ms() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_millis() as f64)
}

/// The island is hidden (a fullscreen app): a due refresh waits until it shows again.
static HIDDEN: AtomicBool = AtomicBool::new(false);

/// Refreshes now and every 15 minutes on its own thread; failures are silent. Send `()` on the returned channel after
/// `set_hidden(false)` so a refresh that came due while hidden runs at once.
pub fn start(cached_geo: Option<Geo>, sink: impl Fn(Update) + Send + 'static) -> Sender<()> {
    let (kick, kicked) = channel::<()>();
    let _ = std::thread::Builder::new().name("pebl-weather".into()).spawn(move || {
        crate::eco_thread();
        let mut geo = cached_geo;
        let mut retry = RETRY;
        loop {
            let fetched = locate(&mut geo, &sink).and_then(|g| temperature(&g));
            let wait = match fetched {
                Some(t) => {
                    sink(Update::Temp(t));
                    retry = RETRY;
                    REFRESH
                }
                None => {
                    let wait = retry;
                    retry = (retry * 2).min(REFRESH);
                    wait
                }
            };
            let due = Instant::now() + wait;
            loop {
                let left = due.saturating_duration_since(Instant::now());
                // Due but hidden: block until the island shows again (no wake-ups meanwhile).
                let woke = if left.is_zero() { kicked.recv().is_ok() } else { !matches!(kicked.recv_timeout(left), Err(RecvTimeoutError::Disconnected)) };
                if !woke {
                    return;
                }
                if Instant::now() >= due && !HIDDEN.load(Relaxed) {
                    break;
                }
            }
        }
    });
    kick
}

pub fn set_hidden(hidden: bool) {
    HIDDEN.store(hidden, Relaxed);
}

fn locate(cache: &mut Option<Geo>, sink: &impl Fn(Update)) -> Option<Geo> {
    if let Some(g) = cache.filter(|g| now_ms() - g.at < GEO_TTL_MS) {
        return Some(g);
    }
    let found = fetch_geo()?;
    *cache = Some(found);
    sink(Update::Geo(found));
    Some(found)
}

fn fetch_geo() -> Option<Geo> {
    let v: Value = serde_json::from_str(&http_get("https://get.geojs.io/v1/ip/geo.json").ok()?).ok()?;
    let num = |k: &str| {
        let x = match &v[k] {
            Value::String(s) => s.trim().parse::<f64>().ok()?,
            Value::Number(n) => n.as_f64()?,
            _ => return None,
        };
        x.is_finite().then(|| (x * 10.0 + 0.5).floor() / 10.0)
    };
    Some(Geo { lat: num("latitude")?, lon: num("longitude")?, at: now_ms() })
}

fn temperature(g: &Geo) -> Option<Temp> {
    // f64 Display is the shortest round-trip form, like JS number printing (44.4).
    let url = format!("https://api.open-meteo.com/v1/forecast?current=temperature_2m&latitude={}&longitude={}", g.lat, g.lon);
    let v: Value = serde_json::from_str(&http_get(&url).ok()?).ok()?;
    Some(Temp { c: v["current"]["temperature_2m"].as_f64()?, at: now_ms() })
}

#[cfg(windows)]
pub(crate) fn http_get(url: &str) -> Result<String, String> {
    use windows::{
        Win32::Networking::WinHttp::*,
        core::{HSTRING, PCWSTR},
    };
    struct H(*mut core::ffi::c_void);
    impl Drop for H {
        fn drop(&mut self) {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
    let e = |e: windows::core::Error| e.to_string();
    let rest = url.strip_prefix("https://").ok_or("https only")?;
    let (host, path) = rest.split_once('/').ok_or("no path")?;
    unsafe {
        let ses = H(WinHttpOpen(&HSTRING::from("pebl"), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0));
        if ses.0.is_null() {
            return Err("open".into());
        }
        WinHttpSetTimeouts(ses.0, 10_000, 10_000, 10_000, 10_000).map_err(e)?;
        let con = H(WinHttpConnect(ses.0, &HSTRING::from(host), INTERNET_DEFAULT_HTTPS_PORT, 0));
        if con.0.is_null() {
            return Err("connect".into());
        }
        let req = H(WinHttpOpenRequest(con.0, &HSTRING::from("GET"), &HSTRING::from(format!("/{path}")), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), WINHTTP_FLAG_SECURE));
        if req.0.is_null() {
            return Err("request".into());
        }
        WinHttpSendRequest(req.0, None, None, 0, 0, 0).map_err(e)?;
        WinHttpReceiveResponse(req.0, std::ptr::null_mut()).map_err(e)?;
        let mut status = 0u32;
        let mut len = 4u32;
        WinHttpQueryHeaders(req.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, PCWSTR::null(), Some(&mut status as *mut u32 as *mut _), &mut len, std::ptr::null_mut()).map_err(e)?;
        if status != 200 {
            return Err(format!("HTTP {status}"));
        }
        let mut body = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            let mut got = 0u32;
            WinHttpReadData(req.0, buf.as_mut_ptr().cast(), buf.len() as u32, &mut got).map_err(e)?;
            if got == 0 {
                break;
            }
            body.extend_from_slice(&buf[..got as usize]);
            if body.len() > 1 << 20 {
                return Err("too large".into());
            }
        }
        String::from_utf8(body).map_err(|e| e.to_string())
    }
}

#[cfg(not(windows))]
pub(crate) fn http_get(_: &str) -> Result<String, String> {
    Err("windows only".into())
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore]
    fn live_fetch() {
        let geo = super::fetch_geo();
        println!("locate ok: {}", geo.is_some());
        let t = geo.and_then(|g| super::temperature(&g));
        println!("temperature ok: {} {:?}", t.is_some(), t.map(|t| t.c));
    }
}

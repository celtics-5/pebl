//! Active monitor identity and physical placement for the island.

use std::sync::atomic::{AtomicPtr, AtomicU32, Ordering};
use windows::{
    Win32::{
        Devices::Display::{
            DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME, DISPLAYCONFIG_DEVICE_INFO_HEADER,
            DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_TARGET_DEVICE_NAME,
            DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS,
            QueryDisplayConfig,
        },
        Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, LPARAM, POINT, RECT},
        Graphics::Gdi::{
            DEVMODEW, DISPLAY_DEVICE_MIRRORING_DRIVER, DISPLAY_DEVICEW, DM_DISPLAYORIENTATION, DMDO_90, DMDO_180, DMDO_270,
            DMDO_DEFAULT, ENUM_CURRENT_SETTINGS, EnumDisplayDevicesW, EnumDisplayMonitors,
            EnumDisplaySettingsExW, GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTOPRIMARY,
            MONITORINFO, MONITORINFOEXW, MonitorFromPoint,
        },
        UI::{
            HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI},
            WindowsAndMessaging::{
                EDD_GET_DEVICE_INTERFACE_NAME, GetSystemMetrics, MONITORINFOF_PRIMARY,
                SM_CXSCREEN, SM_CYSCREEN,
            },
        },
    },
    core::{BOOL, PCWSTR},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Orientation {
    Landscape,
    Portrait,
    LandscapeFlipped,
    PortraitFlipped,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Monitor {
    /// Device interface path, or the GDI display name if unavailable.
    pub id: String,
    /// EDID friendly name, driver description, or numbered display label.
    pub name: String,
    /// Physical pixels in virtual desktop coordinates.
    pub rect: RECT,
    pub orientation: Orientation,
    pub dpi: u32,
    pub primary: bool,
    /// Valid only until the next display change.
    pub handle: HMONITOR,
}

// SAFETY: HMONITOR is an opaque system identifier usable across threads, with no borrowed
// memory or thread-owned resource. Moving it with the settings snapshot does not extend its validity.
unsafe impl Send for Monitor {}

pub struct Target {
    pub handle: HMONITOR,
    pub rect: RECT,
    pub dpi: u32,
}

static ISLAND_HANDLE: AtomicPtr<std::ffi::c_void> = AtomicPtr::new(std::ptr::null_mut());
static ISLAND_SCALE: AtomicU32 = AtomicU32::new(1.0f32.to_bits());

pub fn set_island(handle: HMONITOR, scale: f32) {
    ISLAND_SCALE.store(scale.to_bits(), Ordering::Release);
    ISLAND_HANDLE.store(handle.0, Ordering::Release);
}

pub fn island_scale_now() -> f32 {
    f32::from_bits(ISLAND_SCALE.load(Ordering::Acquire))
}

pub fn island_monitor() -> HMONITOR {
    HMONITOR(ISLAND_HANDLE.load(Ordering::Acquire))
}

pub fn island_scale(dpi: u32, monitor_width_px: i32) -> f32 {
    (dpi.max(96) as f32 / 96.0).min(monitor_width_px as f32 / 600.0).max(0.5)
}

/// The window for `size` (DIPs), top-center. Its pixel width keeps the parity of the normal 600 DIP window, so the
/// island's centre lands on the same pixel whatever the window's size.
pub fn island_rect(monitor: RECT, scale: f32, size: (f32, f32)) -> RECT {
    let (mut width, height) = ((size.0 * scale).round() as i32, (size.1 * scale).round() as i32);
    width += (width - (600.0 * scale).round() as i32) & 1;
    let left = monitor.left + (monitor.right - monitor.left - width) / 2;
    RECT { left, top: monitor.top, right: left + width, bottom: monitor.top + height }
}

/// The island monitor's work area (what the taskbar leaves) in DIPs; None if the monitor is gone.
pub fn work_dips() -> Option<(f32, f32)> {
    let work = monitor_info(island_monitor())?.monitorInfo.rcWork;
    let scale = island_scale_now();
    Some(((work.right - work.left) as f32 / scale, (work.bottom - work.top) as f32 / scale))
}

pub fn pick(monitors: &[Monitor], saved: Option<&str>) -> Option<usize> {
    saved.and_then(|id| monitors.iter().position(|m| m.id.eq_ignore_ascii_case(id)))
        .or_else(|| monitors.iter().position(|m| m.primary))
}

fn wide_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

fn monitor_info(handle: HMONITOR) -> Option<MONITORINFOEXW> {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    // SAFETY: The pointer starts a writable MONITORINFOEXW and cbSize declares that full size.
    let ok = unsafe { GetMonitorInfoW(handle, (&mut info as *mut MONITORINFOEXW).cast()) };
    ok.as_bool().then_some(info)
}

fn enumerate<F: FnMut(HMONITOR, MONITORINFOEXW) -> bool>(visit: F) {
    unsafe extern "system" fn callback<F: FnMut(HMONITOR, MONITORINFOEXW) -> bool>(
        handle: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM,
    ) -> BOOL {
        // SAFETY: EnumDisplayMonitors passes the live, exclusively borrowed callback state
        // back synchronously and does not retain the pointer.
        let (mirrors, visit) = unsafe { &mut *(data.0 as *mut (Vec<[u16; 32]>, F)) };
        BOOL::from(monitor_info(handle).is_none_or(|info| {
            mirrors.contains(&info.szDevice) || visit(handle, info)
        }))
    }

    // EnumDisplayMonitors also reports the invisible pseudo-monitors of legacy mirror drivers.
    let mut mirrors = Vec::new();
    for adapter_index in 0.. {
        let mut adapter = DISPLAY_DEVICEW { cb: size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
        // SAFETY: A null parent selects the adapter list, and adapter is a sized writable output.
        if !unsafe { EnumDisplayDevicesW(PCWSTR::null(), adapter_index, &mut adapter, 0) }.as_bool() {
            break;
        }
        if adapter.StateFlags.contains(DISPLAY_DEVICE_MIRRORING_DRIVER) {
            mirrors.push(adapter.DeviceName);
        }
    }
    let mut state = (mirrors, visit);
    // SAFETY: callback uses the same type as this state pointer and returns before state drops.
    let _ = unsafe { EnumDisplayMonitors(None, None, Some(callback::<F>), LPARAM(&mut state as *mut _ as isize)) };
}

fn monitor_dpi(handle: HMONITOR) -> u32 {
    let (mut x, mut y) = (0, 0);
    // SAFETY: The API writes the two independent DPI outputs and validates the monitor handle.
    match unsafe { GetDpiForMonitor(handle, MDT_EFFECTIVE_DPI, &mut x, &mut y) } {
        Ok(()) if x != 0 => x,
        _ => 96,
    }
}

fn device_info(gdi: &[u16; 32]) -> (String, DISPLAY_DEVICEW) {
    let mut device = DISPLAY_DEVICEW { cb: size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
    // SAFETY: GetMonitorInfoW supplies the terminated GDI name, and device is sized for the output.
    let found = unsafe { EnumDisplayDevicesW(PCWSTR(gdi.as_ptr()), 0, &mut device, EDD_GET_DEVICE_INTERFACE_NAME) };
    if !found.as_bool() {
        device = DISPLAY_DEVICEW::default();
    }
    let id = if device.DeviceID[0] == 0 { wide_string(gdi) } else { wide_string(&device.DeviceID) };
    (id, device)
}

fn orientation(info: &MONITORINFOEXW) -> Orientation {
    let mut mode = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
    // SAFETY: The GDI name is terminated and mode has dmSize set with no trailing driver-private data.
    let ok = unsafe { EnumDisplaySettingsExW(PCWSTR(info.szDevice.as_ptr()), ENUM_CURRENT_SETTINGS, &mut mode, Default::default()) };
    if ok.as_bool() && mode.dmFields.contains(DM_DISPLAYORIENTATION) {
        // SAFETY: dmFields reports a display orientation, which selects the display arm of the union.
        match unsafe { mode.Anonymous1.Anonymous2.dmDisplayOrientation } {
            DMDO_DEFAULT => return Orientation::Landscape,
            DMDO_90 => return Orientation::Portrait,
            DMDO_180 => return Orientation::LandscapeFlipped,
            DMDO_270 => return Orientation::PortraitFlipped,
            _ => {}
        }
    }
    let r = info.monitorInfo.rcMonitor;
    if r.bottom - r.top > r.right - r.left { Orientation::Portrait } else { Orientation::Landscape }
}

fn friendly_names() -> Vec<(String, String)> {
    // Topology can change between the size query and the read. Retry only that race.
    for _ in 0..3 {
        let (mut path_count, mut mode_count) = (0, 0);
        // SAFETY: The counts are independent writable outputs.
        if unsafe { GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count) } != ERROR_SUCCESS
            || path_count == 0 || mode_count == 0
        {
            break;
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
        // SAFETY: Each initialized array has the declared number of elements. Active-path queries
        // require a null topology-ID pointer.
        match unsafe {
            QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut path_count, paths.as_mut_ptr(), &mut mode_count, modes.as_mut_ptr(), None)
        } {
            ERROR_SUCCESS => {
                paths.truncate(path_count as usize);
                return paths.iter().filter_map(|path| {
                    let mut name = DISPLAYCONFIG_TARGET_DEVICE_NAME {
                        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
                            size: size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32,
                            adapterId: path.targetInfo.adapterId,
                            id: path.targetInfo.id,
                        },
                        ..Default::default()
                    };
                    // SAFETY: The header is the first field of this C-layout packet, and its
                    // type and size describe the full writable allocation.
                    let result = unsafe {
                        DisplayConfigGetDeviceInfo((&mut name as *mut DISPLAYCONFIG_TARGET_DEVICE_NAME).cast())
                    };
                    (result == ERROR_SUCCESS.0 as i32 && name.monitorDevicePath[0] != 0 && name.monitorFriendlyDeviceName[0] != 0)
                        .then(|| (wide_string(&name.monitorDevicePath), wide_string(&name.monitorFriendlyDeviceName)))
                }).collect();
            }
            ERROR_INSUFFICIENT_BUFFER => continue,
            _ => break,
        }
    }
    Vec::new()
}

/// Active monitors, primary first and then by physical left/top coordinates.
pub fn list() -> Vec<Monitor> {
    let friendly = friendly_names();
    let mut monitors = Vec::new();
    enumerate(|handle, info| {
        let (id, device) = device_info(&info.szDevice);
        let name = friendly.iter().find(|(path, _)| path.eq_ignore_ascii_case(&id))
            .map_or_else(|| wide_string(&device.DeviceString), |(_, name)| name.clone());
        monitors.push(Monitor {
            id,
            name,
            rect: info.monitorInfo.rcMonitor,
            orientation: orientation(&info),
            dpi: monitor_dpi(handle),
            primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
            handle,
        });
        true
    });
    monitors.sort_by_key(|m| (!m.primary, m.rect.left, m.rect.top));
    for (i, m) in monitors.iter_mut().enumerate() {
        if m.name.is_empty() {
            m.name = format!("Display {}", i + 1);
        }
    }
    monitors
}

/// Resolve a saved interface path without building the settings list.
pub fn resolve(saved: Option<&str>) -> Target {
    if let Some(saved) = saved {
        let mut found = None;
        enumerate(|handle, info| {
            if device_info(&info.szDevice).0.eq_ignore_ascii_case(saved) {
                found = Some(Target { handle, rect: info.monitorInfo.rcMonitor, dpi: monitor_dpi(handle) });
            }
            found.is_none()
        });
        if let Some(target) = found {
            return target;
        }
    }

    // SAFETY: The point and flag are passed by value. The primary monitor starts at (0, 0).
    let handle = unsafe { MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY) };
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    // SAFETY: The output structure is writable and cbSize matches its allocation.
    let rect = if unsafe { GetMonitorInfoW(handle, &mut info) }.as_bool() {
        info.rcMonitor
    } else {
        // SAFETY: These metrics take only well-defined indexes, for the primary display in pixels.
        unsafe { RECT { right: GetSystemMetrics(SM_CXSCREEN), bottom: GetSystemMetrics(SM_CYSCREEN), ..RECT::default() } }
    };
    Target { handle, rect, dpi: monitor_dpi(handle) }
}

#[cfg(test)]
mod tests {
    use super::{island_rect, island_scale, pick, Monitor, Orientation};
    use windows::Win32::{Foundation::RECT, Graphics::Gdi::HMONITOR};

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT { left, top, right, bottom }
    }

    const NORMAL: (f32, f32) = (600.0, 280.0);

    fn assert_rect(actual: RECT, expected: RECT) {
        assert_eq!(
            (actual.left, actual.top, actual.right, actual.bottom),
            (expected.left, expected.top, expected.right, expected.bottom),
        );
    }

    fn monitor(id: &str, primary: bool) -> Monitor {
        Monitor {
            id: id.to_owned(),
            name: id.to_owned(),
            rect: rect(0, 0, 1920, 1080),
            orientation: Orientation::Landscape,
            dpi: 96,
            primary,
            handle: HMONITOR::default(),
        }
    }

    #[test]
    fn island_scale_tracks_dpi_percentages() {
        for (dpi, expected) in [
            (96, 1.0),
            (120, 1.25),
            (144, 1.5),
            (192, 2.0),
            (216, 2.25),
        ] {
            let actual = island_scale(dpi, 2560);
            assert!((actual - expected).abs() < 0.0001, "dpi={dpi}: {actual}");
        }
    }

    #[test]
    fn island_scale_fits_a_1080_pixel_wide_portrait_monitor() {
        for (dpi, expected) in [(120, 1.25), (144, 1.5), (192, 1.8)] {
            let actual = island_scale(dpi, 1080);
            assert!((actual - expected).abs() < 0.0001, "dpi={dpi}: {actual}");
        }
    }

    #[test]
    fn island_scale_clamps_dpi_and_minimum_window_size() {
        assert_eq!(island_scale(72, 1920), 1.0);
        assert_eq!(island_scale(192, 240), 0.5);
    }

    #[test]
    fn island_rect_is_centered_on_monitors_left_of_or_above_primary() {
        assert_rect(
            island_rect(rect(-1920, 0, 0, 1080), 1.0, NORMAL),
            rect(-1260, 0, -660, 280),
        );
        assert_rect(
            island_rect(rect(0, -1440, 2560, 0), 1.25, NORMAL),
            rect(905, -1440, 1655, -1090),
        );
    }

    #[test]
    fn island_rect_uses_scaled_physical_size_for_portrait_and_rotated_bounds() {
        // Portrait monitor: its usable width constrains scaling, while its height remains irrelevant.
        assert_rect(
            island_rect(rect(0, 0, 1080, 1920), 1.25, NORMAL),
            rect(165, 0, 915, 350),
        );
        // Rotated landscape monitor in a negative virtual-desktop position.
        assert_rect(
            island_rect(rect(-1920, 0, 0, 1080), 1.5, NORMAL),
            rect(-1410, 0, -510, 420),
        );
    }

    #[test]
    fn island_rect_keeps_the_center_pixel_when_the_window_grows() {
        for scale in [1.0, 1.25, 1.5, 1.75] {
            let screen = rect(0, 0, 2560, 1440);
            let normal = island_rect(screen, scale, NORMAL);
            for width in [1205.0, 1206.0, 1207.0, 1208.3] {
                let big = island_rect(screen, scale, (width, 700.0));
                assert_eq!(big.left + big.right, normal.left + normal.right, "scale {scale} width {width}");
            }
        }
    }

    #[test]
    fn pick_matches_saved_id_case_insensitively_before_primary() {
        let monitors = [monitor("DISPLAY-A", true), monitor("display-b", false)];
        assert_eq!(pick(&monitors, Some("Display-B")), Some(1));
        assert_eq!(pick(&monitors, Some("display-a")), Some(0));
    }

    #[test]
    fn pick_falls_back_to_primary_when_saved_id_is_unplugged() {
        let monitors = [monitor("DISPLAY-A", false), monitor("DISPLAY-B", true)];
        assert_eq!(pick(&monitors, Some("unplugged")), Some(1));
        assert_eq!(pick(&monitors, None), Some(1));
    }

    #[test]
    fn pick_returns_none_for_empty_or_non_primary_lists() {
        assert_eq!(pick(&[], Some("saved")), None);
        assert_eq!(pick(&[monitor("DISPLAY-A", false)], None), None);
    }
}

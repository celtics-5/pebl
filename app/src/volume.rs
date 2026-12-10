//! System master volume (0.0-1.0) through the default render endpoint.
#[cfg(target_os = "windows")]
#[path = "volume_notify.rs"]
mod notify;
#[cfg(target_os = "windows")]
pub use notify::Monitor;

#[cfg(target_os = "windows")]
thread_local!(static ENDPOINT: std::cell::RefCell<Option<windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume>> = const { std::cell::RefCell::new(None) });

/// Drops the cached endpoint (the default device changed): the next call looks it up again.
pub fn forget() {
    #[cfg(target_os = "windows")]
    ENDPOINT.take();
}

/// The default endpoint of the volume worker, looked up once (a slider drag calls this on every step).
#[cfg(target_os = "windows")]
fn endpoint() -> windows::core::Result<windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume> {
    use windows::Win32::{
        Media::Audio::{Endpoints::IAudioEndpointVolume, IMMDeviceEnumerator, MMDeviceEnumerator, eConsole, eRender},
        System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx},
    };
    if let Some(endpoint) = ENDPOINT.with_borrow(Clone::clone) {
        return Ok(endpoint);
    }
    unsafe {
        // Fails harmlessly when the thread already has COM initialized.
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let endpoint: IAudioEndpointVolume = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?.Activate(CLSCTX_ALL, None)?;
        ENDPOINT.set(Some(endpoint.clone()));
        Ok(endpoint)
    }
}

/// Runs `f` on the endpoint; a stale one (audio service restart, device reset) is looked up again once.
#[cfg(target_os = "windows")]
fn with<T>(f: impl Fn(&windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume) -> windows::core::Result<T>) -> Result<T, String> {
    endpoint().and_then(|v| f(&v)).or_else(|_| {
        forget();
        endpoint().and_then(|v| f(&v))
    }).map_err(|error| error.to_string())
}

/// Master volume, 0.0-1.0.
pub fn get() -> Result<f32, String> {
    #[cfg(target_os = "windows")]
    return with(|volume| unsafe { volume.GetMasterVolumeLevelScalar() });
    #[cfg(not(target_os = "windows"))]
    Err("Volume control is Windows-only".into())
}

/// Whether the output is muted (the level is kept meanwhile).
pub fn muted() -> Result<bool, String> {
    #[cfg(target_os = "windows")]
    return with(|volume| unsafe { volume.GetMute() }).map(|muted| muted.as_bool());
    #[cfg(not(target_os = "windows"))]
    Err("Volume control is Windows-only".into())
}

/// Sets the level, and unmutes: moving the slider means wanting to hear it.
pub fn set(level: f32) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    return with(|volume| unsafe {
        volume.SetMasterVolumeLevelScalar(level.clamp(0.0, 1.0), std::ptr::null())?;
        volume.SetMute(false, std::ptr::null())
    });
    #[cfg(not(target_os = "windows"))]
    {
        let _ = level;
        Err("Volume control is Windows-only".into())
    }
}

/// A click or wheel detent changes volume by five percentage points.
pub fn stepped(level: f32, steps: f32) -> f32 { (level + steps * 0.05).clamp(0.0, 1.0) }

/// Read and adjust the same current endpoint, so hardware keys/device changes cannot cause a jump.
pub fn adjust(steps: f32) -> Result<f32, String> {
    #[cfg(target_os = "windows")]
    return with(|volume| unsafe {
        let level = stepped(volume.GetMasterVolumeLevelScalar()?, steps);
        volume.SetMasterVolumeLevelScalar(level, std::ptr::null())?;
        volume.SetMute(false, std::ptr::null())?;
        Ok(level)
    });
    #[cfg(not(target_os = "windows"))]
    { let _ = steps; Err("Volume control is Windows-only".into()) }
}

/// Toggle mute on the current endpoint, preserving its stored level.
pub fn toggle_mute() -> Result<bool, String> {
    #[cfg(target_os = "windows")]
    return with(|volume| unsafe {
        let muted = !volume.GetMute()?.as_bool();
        volume.SetMute(muted, std::ptr::null())?;
        Ok(muted)
    });
    #[cfg(not(target_os = "windows"))]
    Err("Volume control is Windows-only".into())
}

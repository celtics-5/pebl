// The implement macro names windows_core directly; reuse the existing windows re-export without another dependency.
#[cfg(target_os = "windows")]
extern crate self as windows_core;
#[cfg(target_os = "windows")]
pub use windows::core::*;

/// Marks the calling worker thread as background work for Windows (EcoQoS): it runs at efficient clocks/cores. Only for
/// threads whose timing nobody sees (indexing, disk writes, network fetches); never the UI, input, media or audio.
pub(crate) fn eco_thread() {
    #[cfg(target_os = "windows")]
    unsafe {
        use windows::Win32::System::Threading::*;
        let state = THREAD_POWER_THROTTLING_STATE {
            Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
            StateMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
        };
        let _ = SetThreadInformation(GetCurrentThread(), ThreadPowerThrottling, (&raw const state).cast(), size_of::<THREAD_POWER_THROTTLING_STATE>() as u32);
    }
}

pub mod calc;
mod clipboard;
mod lens;
mod media;
#[cfg(target_os = "windows")]
pub mod native;
mod perf;
mod screenshot;
pub mod search;
mod theme;
mod volume;

/// UTF-16 units from little-endian bytes.
pub(crate) fn utf16_le(bytes: &[u8]) -> impl Iterator<Item = u16> + '_ {
    bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]]))
}

/// A thread's COM apartment, left again on drop.
#[cfg(target_os = "windows")]
pub(crate) struct Com;
#[cfg(target_os = "windows")]
impl Com {
    pub(crate) fn init(mode: windows::Win32::System::Com::COINIT) -> windows::core::Result<Com> {
        unsafe { windows::Win32::System::Com::CoInitializeEx(None, mode) }.ok().map(|()| Com)
    }
}
#[cfg(target_os = "windows")]
impl Drop for Com {
    fn drop(&mut self) {
        unsafe { windows::Win32::System::Com::CoUninitialize() }
    }
}

/// The executable a process runs.
#[cfg(target_os = "windows")]
pub(crate) fn image_path(process: windows::Win32::Foundation::HANDLE) -> Option<std::path::PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows::Win32::System::Threading::{PROCESS_NAME_WIN32, QueryFullProcessImageNameW};
    let mut buffer = vec![0u16; 32768];
    let mut length = buffer.len() as u32;
    unsafe { QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, windows::core::PWSTR(buffer.as_mut_ptr()), &mut length) }.ok()?;
    Some(std::ffi::OsString::from_wide(&buffer[..length as usize]).into())
}

/// `image_path` of a process id; the limited query right is all it asks for.
#[cfg(target_os = "windows")]
pub(crate) fn process_path(pid: u32) -> Option<std::path::PathBuf> {
    use windows::Win32::{Foundation::CloseHandle, System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION}};
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let path = image_path(process);
        let _ = CloseHandle(process);
        path
    }
}

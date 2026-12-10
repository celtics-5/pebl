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

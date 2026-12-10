//! Resolve a media session's application only when its title is clicked.

use windows::{
    Win32::{
        Foundation::{CloseHandle, HWND, LPARAM},
        Storage::Packaging::Appx::{GetApplicationUserModelId, GetPackageFamilyName},
        System::{
            Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize, StructuredStorage::{PropVariantClear, PropVariantToString}},
            Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW},
        },
        UI::{
            Shell::{PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow}, ShellExecuteW},
            WindowsAndMessaging::{EnumWindows, GetWindowThreadProcessId, IsIconic, IsWindowVisible, SW_RESTORE, SW_SHOWNORMAL, ShowWindowAsync},
        },
    },
    core::{BOOL, GUID, HSTRING, PCWSTR, PWSTR},
};

const SPOTIFY_FAMILY: &str = "SpotifyAB.SpotifyMusic_zpdnekdrzrea0";

fn find_window(source: &str) -> HWND {
    struct Search<'a> {
        source: &'a str,
        window: HWND,
    }

    unsafe extern "system" fn visit(window: HWND, param: LPARAM) -> BOOL {
        let search = unsafe { &mut *(param.0 as *mut Search<'_>) };
        if unsafe { IsWindowVisible(window).as_bool() } && matches_source(window, search.source) {
            search.window = window;
            return false.into();
        }
        true.into()
    }

    let mut search = Search { source, window: HWND::default() };
    let _ = unsafe { EnumWindows(Some(visit), LPARAM((&mut search as *mut Search<'_>) as isize)) };
    search.window
}

pub(super) fn activate(source: &str) {
    unsafe {
        let initialized = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let window = find_window(source);
        if !window.0.is_null() {
            if IsIconic(window).as_bool() {
                let _ = ShowWindowAsync(window, SW_RESTORE);
            }
            super::shot::focus(window);
        } else if !source.split_once('!').is_some_and(|(family, _)| family.eq_ignore_ascii_case(SPOTIFY_FAMILY))
            && !source.eq_ignore_ascii_case("Spotify.exe") && !source.contains(['\\', '/', ':', '\0'])
        {
            // Only request a launch when there is no window to restore or activate.
            let target = HSTRING::from(format!("shell:AppsFolder\\{source}"));
            let _ = ShellExecuteW(None, PCWSTR::null(), &target, PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
        }
        if initialized {
            CoUninitialize();
        }
    }
}

fn matches_source(window: HWND, source: &str) -> bool {
    unsafe {
        if let Ok(store) = SHGetPropertyStoreForWindow::<IPropertyStore>(window)
            && let Ok(mut value) = store.GetValue(&windows::Win32::Foundation::PROPERTYKEY {
                fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3),
                pid: 5, // PKEY_AppUserModel_ID
            })
        {
            let mut id = [0u16; 256];
            let converted = PropVariantToString(&value, &mut id).is_ok();
            let _ = PropVariantClear(&mut value);
            if converted {
                let end = id.iter().position(|&c| c == 0).unwrap_or(id.len());
                if String::from_utf16_lossy(&id[..end]).eq_ignore_ascii_case(source) {
                    return true;
                }
            }
        }

        let package = source.split_once('!');
        let exe = source.get(source.len().saturating_sub(4)..).is_some_and(|ext| ext.eq_ignore_ascii_case(".exe"));
        if package.is_none() && !exe {
            return false;
        }
        let mut pid = 0;
        GetWindowThreadProcessId(window, Some(&mut pid));
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return false };
        if let Some((family, _)) = package {
            let mut id = [0u16; 256];
            let mut len = id.len() as u32;
            let result = GetApplicationUserModelId(process, &mut len, Some(PWSTR(id.as_mut_ptr())));
            let matched = if result.0 == 0 {
                String::from_utf16_lossy(&id[..len.saturating_sub(1) as usize]).eq_ignore_ascii_case(source)
            } else if family.eq_ignore_ascii_case(SPOTIFY_FAMILY) {
                len = id.len() as u32;
                GetPackageFamilyName(process, &mut len, Some(PWSTR(id.as_mut_ptr()))).0 == 0
                    && String::from_utf16_lossy(&id[..len.saturating_sub(1) as usize]).eq_ignore_ascii_case(family)
            } else {
                false
            };
            let _ = CloseHandle(process);
            return matched;
        }
        let mut path = [0u16; 1024];
        let mut len = path.len() as u32;
        let result = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(path.as_mut_ptr()), &mut len);
        let _ = CloseHandle(process);
        if result.is_err() {
            return false;
        }
        let path = String::from_utf16_lossy(&path[..len as usize]);
        if source.contains(['\\', '/']) {
            path.eq_ignore_ascii_case(source)
        } else {
            path.rsplit('\\').next().is_some_and(|name| name.eq_ignore_ascii_case(source))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires the Microsoft Store Spotify window to be open or minimized"]
    fn finds_running_store_spotify() {
        let source = format!("{SPOTIFY_FAMILY}!Spotify");
        let window = find_window(&source);
        assert!(!window.0.is_null(), "the running Spotify window must resolve without launching the app");
    }
}

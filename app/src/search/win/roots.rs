//! The folders to index, resolved at run time (Known Folders follow redirection, OneDrive's included).

use std::{ffi::OsString, os::windows::ffi::OsStringExt, path::PathBuf};
use windows::{
    Win32::{
        Foundation::HANDLE,
        Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW},
        System::Com::CoTaskMemFree,
        UI::Shell::{FOLDERID_CommonStartMenu, FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Pictures, FOLDERID_Profile, FOLDERID_StartMenu, FOLDERID_Videos, KF_FLAG_DEFAULT, SHGetKnownFolderPath},
    },
    core::{GUID, PCWSTR},
};

/// GetDriveTypeW (winbase.h).
const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;

#[derive(Clone, Debug, PartialEq)]
pub struct Root {
    pub path: PathBuf,
    /// A Start Menu folder: its shortcuts rank higher.
    pub app: bool,
    /// Only the files right in it, watched without subfolders (the profile: its folders are roots of their own).
    pub shallow: bool,
}

fn known(id: &GUID) -> Option<PathBuf> {
    folder(id, None)
}

fn folder(id: &GUID, token: Option<HANDLE>) -> Option<PathBuf> {
    // SAFETY: the returned string is NUL terminated and ours to free.
    unsafe {
        let path = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, token).ok()?;
        let out = PathBuf::from(OsString::from_wide(path.as_wide()));
        CoTaskMemFree(Some(path.0 as *const _));
        Some(out)
    }
}

/// The user's profile folder (cut from the parent paths shown).
pub fn home() -> Option<PathBuf> {
    known(&FOLDERID_Profile)
}

/// The profile folder of the user a token stands for.
pub fn profile_of(token: &super::pipe::Handle) -> Option<PathBuf> {
    folder(&FOLDERID_Profile, Some(token.0))
}

fn lower(path: &std::path::Path) -> PathBuf {
    PathBuf::from(path.to_string_lossy().to_lowercase())
}

/// Drops roots that lie inside another one or inside a folder the user excluded.
fn settle(all: Vec<Root>, excluded: &[String]) -> Vec<Root> {
    let excluded: Vec<PathBuf> = excluded.iter().map(|p| lower(p.as_ref())).collect();
    let keys: Vec<(PathBuf, bool)> = all.iter().map(|r| (lower(&r.path), r.shallow)).collect();
    all.into_iter()
        .enumerate()
        .filter(|(i, _)| {
            let me = &keys[*i].0;
            // A shallow root holds no folders, so roots inside it stay.
            !excluded.iter().any(|e| me.starts_with(e))
                && !keys.iter().enumerate().any(|(j, (other, shallow))| j != *i && me.starts_with(other) && (me != other && !shallow || me == other && j < *i))
        })
        .map(|(_, r)| r)
        .collect()
}

/// Start Menu first (apps are wanted soonest), then the user's folders, then the added ones.
///
/// Tests set `PEBL_SEARCH_ROOTS` (`;`-separated) to replace the Windows folders; a traced run without it, and any unit
/// test, uses none of them, so a test never reads real folders.
pub fn roots(folders: &[String], excluded: &[String]) -> Vec<Root> {
    let menu = |path: PathBuf| Root { app: true, shallow: false, path };
    let plain = |path: PathBuf| Root { app: false, shallow: false, path };
    let mut all: Vec<Root> = Vec::new();
    if let Some(test) = std::env::var_os("PEBL_SEARCH_ROOTS") {
        all.extend(std::env::split_paths(&test).map(|path| Root { app: path.file_name().is_some_and(|n| n.eq_ignore_ascii_case("Start Menu")), shallow: false, path }));
    } else if std::env::var_os("PEBL_TRACE").is_none() && !cfg!(test) {
        all.extend([FOLDERID_StartMenu, FOLDERID_CommonStartMenu].iter().filter_map(known).map(menu));
        all.extend([FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Pictures, FOLDERID_Videos].iter().filter_map(known).map(plain));
        // Every other folder in the profile (.lmstudio, source, ...). AppData stays out: it is huge and churns all day.
        let extra = home().and_then(|h| std::fs::read_dir(h).ok()).into_iter().flatten().flatten().filter(|e| {
            let name = e.file_name();
            e.file_type().is_ok_and(|t| t.is_dir())
                && !name.eq_ignore_ascii_case("AppData")
                && !crate::search::exclude::Exclusions::name(&name)
                && e.metadata().is_ok_and(|m| !crate::search::walk::skipped(&m))
        });
        all.extend(extra.map(|e| plain(e.path())));
        all.extend(home().map(|path| Root { app: false, shallow: true, path }));
    }
    all.extend(folders.iter().map(PathBuf::from).filter(|p| p.is_absolute()).map(plain));
    // One kind of separator, none trailing.
    all.iter_mut().for_each(|r| r.path = r.path.components().collect());
    settle(all, excluded)
}

/// Whole drives, as roots.
pub fn drives(paths: &[PathBuf], excluded: &[String]) -> Vec<Root> {
    settle(paths.iter().map(|p| Root { app: false, shallow: false, path: p.clone() }).collect(), excluded)
}

/// Fixed drives split by file system: (NTFS letters, others). Removable, network and optical drives are in neither.
pub fn fixed_drives() -> (Vec<char>, Vec<PathBuf>) {
    let (mut ntfs, mut other) = (Vec::new(), Vec::new());
    let mask = unsafe { GetLogicalDrives() };
    for letter in (b'A'..=b'Z').enumerate().filter(|(i, _)| mask & (1 << i) != 0).map(|(_, l)| char::from(l)) {
        let root: Vec<u16> = format!("{letter}:\\\0").encode_utf16().collect();
        let mut system = [0u16; 32];
        unsafe {
            if GetDriveTypeW(PCWSTR(root.as_ptr())) != DRIVE_FIXED || GetVolumeInformationW(PCWSTR(root.as_ptr()), None, None, None, None, Some(&mut system)).is_err() {
                continue;
            }
        }
        if String::from_utf16_lossy(&system).trim_end_matches('\0') == "NTFS" {
            ntfs.push(letter);
        } else {
            other.push(PathBuf::from(format!("{letter}:\\")));
        }
    }
    (ntfs, other)
}

/// A watch holds the folder open, which would block ejecting a removable drive.
pub fn watchable(path: &std::path::Path) -> bool {
    let Some(std::path::Component::Prefix(prefix)) = path.components().next() else { return true };
    let mut drive: Vec<u16> = std::os::windows::ffi::OsStrExt::encode_wide(prefix.as_os_str()).collect();
    drive.extend([b'\\' as u16, 0]);
    unsafe { GetDriveTypeW(PCWSTR(drive.as_ptr())) != DRIVE_REMOVABLE }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_repeated_and_excluded_roots_are_dropped() {
        let root = |p: &str| Root { path: p.into(), app: false, shallow: false };
        let all = vec![root(r"C:\u\Documents"), root(r"c:\U\documents"), root(r"C:\u\Documents\work"), root(r"C:\u\Documents2"), root(r"D:\skip\me")];
        let got: Vec<_> = settle(all, &[r"d:\SKIP".into()]).into_iter().map(|r| r.path).collect();
        assert_eq!(got, [PathBuf::from(r"C:\u\Documents"), PathBuf::from(r"C:\u\Documents2")]);
    }

    #[test]
    fn roots_inside_a_shallow_root_stay() {
        let all = vec![Root { path: r"C:\u\.tool".into(), app: false, shallow: false }, Root { path: r"C:\u".into(), app: false, shallow: true }];
        assert_eq!(settle(all, &[]).len(), 2);
    }
}

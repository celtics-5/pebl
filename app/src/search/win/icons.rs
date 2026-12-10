//! Shell icons on their own thread, which lives while the search panel is open.

use std::{
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::mpsc::{Sender, channel},
};
use windows::{
    Win32::{
        Foundation::SIZE,
        Graphics::Gdi::{BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits, GetObjectW, ReleaseDC},
        System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize},
        UI::Shell::{IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_ICONONLY},
    },
    core::PCWSTR,
};

/// A square icon as premultiplied BGRA, top row first.
pub struct Icon {
    pub key: String,
    pub size: u32,
    /// Empty if the shell had none.
    pub bgra: Vec<u8>,
}

/// What shares an icon: files by extension; programs, shortcuts, icon files and folders each have their own.
pub fn key(path: &Path, dir: bool) -> String {
    let extension = path.extension().map(|e| e.to_string_lossy().to_lowercase());
    match extension {
        Some(e) if !dir && !matches!(e.as_str(), "exe" | "lnk" | "url" | "ico") => format!(".{e}"),
        _ => path.to_string_lossy().into_owned(),
    }
}

pub struct Icons(Sender<(Vec<(String, PathBuf)>, u32)>);

impl Icons {
    pub fn start(send: impl Fn(Icon) + Send + 'static) -> Option<Icons> {
        let (tx, rx) = channel::<(Vec<(String, PathBuf)>, u32)>();
        std::thread::Builder::new()
            .name("pebl-icons".into())
            .spawn(move || unsafe {
                if CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).is_err() {
                    return;
                }
                'ask: while let Ok(mut request) = rx.recv() {
                    // Only the newest list matters: older rows are gone.
                    loop {
                        while let Ok(newer) = rx.try_recv() {
                            request = newer;
                        }
                        let (wanted, size) = &mut request;
                        let Some((key, path)) = wanted.pop() else { continue 'ask };
                        let bgra = fetch(&path, *size).unwrap_or_default();
                        send(Icon { key, size: *size, bgra });
                    }
                }
                CoUninitialize();
            })
            .ok()?;
        Some(Icons(tx))
    }

    /// Fetches these (the last first) in place of whatever was still waiting.
    pub fn want(&self, mut list: Vec<(String, PathBuf)>, size: u32) {
        list.reverse();
        let _ = self.0.send((list, size));
    }
}

unsafe fn fetch(path: &Path, size: u32) -> Option<Vec<u8>> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    unsafe {
        let item: IShellItemImageFactory = SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None).ok()?;
        // The icon only: a thumbnail would read the file (and download a cloud placeholder).
        let bitmap = item.GetImage(SIZE { cx: size as i32, cy: size as i32 }, SIIGBF_ICONONLY).ok()?;
        let mut shape = BITMAP::default();
        let mut pixels = None;
        if GetObjectW(bitmap.into(), size_of::<BITMAP>() as i32, Some((&mut shape as *mut BITMAP).cast())) != 0 && shape.bmWidth == size as i32 && shape.bmHeight.unsigned_abs() == size {
            let mut info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: size as i32, biHeight: -(size as i32), biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() },
                ..Default::default()
            };
            let mut out = vec![0u8; (size * size * 4) as usize];
            let screen = GetDC(None);
            if GetDIBits(screen, bitmap, 0, size, Some(out.as_mut_ptr().cast()), &mut info, DIB_RGB_COLORS) == size as i32 {
                // An icon with no alpha channel at all is opaque.
                if out.chunks_exact(4).all(|p| p[3] == 0) {
                    out.chunks_exact_mut(4).for_each(|p| p[3] = 255);
                }
                pixels = Some(out);
            }
            ReleaseDC(None, screen);
        }
        let _ = DeleteObject(bitmap.into());
        pixels
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_share_icons_by_extension_and_programs_do_not() {
        assert_eq!(key(Path::new(r"C:\a\x.TXT"), false), ".txt");
        assert_eq!(key(Path::new(r"C:\a\x.exe"), false), r"C:\a\x.exe");
        assert_eq!(key(Path::new(r"C:\a\my.folder"), true), r"C:\a\my.folder");
        assert_eq!(key(Path::new(r"C:\a\README"), false), r"C:\a\README");
    }
}

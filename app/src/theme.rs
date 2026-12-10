//! Wallpaper source for the "match wallpaper" theme. Windows' own image decoder (WIC) shrinks the wallpaper to a
//! small thumbnail here; the accent is picked from those pixels.

/// Size of the thumbnail the accent is picked from.
const THUMB: (u32, u32) = (64, 36);

/// The thumbnail as raw RGBA (THUMB-sized; empty for a solid-color desktop, then `color` is set).
pub struct RawWallpaper {
    pub key: String,
    pub rgba: Vec<u8>,
    pub color: Option<String>,
}

/// Returns the current wallpaper, or None when it has not changed since `known`.
pub fn wallpaper_raw(known: &str) -> Result<Option<RawWallpaper>, String> {
    imp::wallpaper(known)
}

#[cfg(target_os = "windows")]
mod imp {
    use super::{RawWallpaper, THUMB};
    use std::path::{Path, PathBuf};
    use windows::{
        Win32::{
            Foundation::GENERIC_READ,
            Graphics::{
                Gdi::{COLOR_BACKGROUND, GetSysColor},
                Imaging::{
                    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppRGBA, IWICImagingFactory, WICBitmapDitherTypeNone,
                    WICBitmapInterpolationModeFant, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
                },
            },
            System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx},
            UI::WindowsAndMessaging::{SPI_GETDESKWALLPAPER, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW},
        },
        core::HSTRING,
    };

    fn current_path() -> Option<PathBuf> {
        let mut buf = [0u16; 1024];
        let ok = unsafe {
            SystemParametersInfoW(SPI_GETDESKWALLPAPER, buf.len() as u32, Some(buf.as_mut_ptr().cast()), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0))
        };
        let len = buf.iter().position(|&c| c == 0).unwrap_or(0);
        let path = PathBuf::from(String::from_utf16_lossy(&buf[..len]));
        if ok.is_ok() && len > 0 && path.is_file() {
            return Some(path);
        }
        // Spotlight / slideshow wallpapers may not report a usable path; Windows keeps the active image here.
        let fallback = PathBuf::from(std::env::var_os("APPDATA")?).join("Microsoft\\Windows\\Themes\\TranscodedWallpaper");
        fallback.is_file().then_some(fallback)
    }

    /// The image decoded and scaled down to THUMB as RGBA, without ever holding the full image in memory
    /// (WIC's scaler pulls the source a few rows at a time).
    fn thumbnail(path: &Path) -> windows::core::Result<Vec<u8>> {
        unsafe {
            // Fails harmlessly when the thread already has COM initialized.
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let factory: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let decoder = factory.CreateDecoderFromFilename(&HSTRING::from(path.as_os_str()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand)?;
            let scaler = factory.CreateBitmapScaler()?;
            scaler.Initialize(&decoder.GetFrame(0)?, THUMB.0, THUMB.1, WICBitmapInterpolationModeFant)?;
            let converter = factory.CreateFormatConverter()?;
            converter.Initialize(&scaler, &GUID_WICPixelFormat32bppRGBA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
            let mut pixels = vec![0u8; (THUMB.0 * THUMB.1 * 4) as usize];
            converter.CopyPixels(std::ptr::null(), THUMB.0 * 4, &mut pixels)?;
            Ok(pixels)
        }
    }

    pub fn wallpaper(known: &str) -> Result<Option<RawWallpaper>, String> {
        let Some(path) = current_path() else {
            let bgr = unsafe { GetSysColor(COLOR_BACKGROUND) };
            let color = format!("#{:02x}{:02x}{:02x}", bgr & 0xff, (bgr >> 8) & 0xff, (bgr >> 16) & 0xff);
            let key = format!("solid:{color}");
            return Ok((key != known).then(|| RawWallpaper { key, rgba: Vec::new(), color: Some(color) }));
        };
        let meta = std::fs::metadata(&path).map_err(|e| e.to_string())?;
        let modified = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
        let key = format!("{}|{}|{}", path.display(), meta.len(), modified);
        if key == known {
            return Ok(None);
        }
        let pixels = thumbnail(&path).map_err(|e| e.to_string())?;
        Ok(Some(RawWallpaper { key, rgba: pixels, color: None }))
    }
}

#[cfg(not(target_os = "windows"))]
mod imp {
    pub fn wallpaper(_: &str) -> Result<Option<super::RawWallpaper>, String> {
        Ok(None)
    }
}

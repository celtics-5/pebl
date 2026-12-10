//! Lens region capture: GDI pixels and in-memory JPEG encoding for the native selector.
//! Nothing touches disk.

#[cfg(target_os = "windows")]
pub use windows_shot::capture_region;

#[cfg(any(target_os = "windows", test))]
type PxRect = (i32, i32, i32, i32);

/// Target size for a `w` x `h` image whose long side must not exceed `max_long` (no upscaling, rounding to nearest, min 1).
#[cfg(any(target_os = "windows", test))]
fn fit_long_side(w: u32, h: u32, max_long: u32) -> (u32, u32) {
    let long = w.max(h);
    if w == 0 || h == 0 || max_long == 0 || long <= max_long {
        return (w.max(1), h.max(1));
    }
    let long = u64::from(long);
    let fit = |side: u32| ((u64::from(side) * u64::from(max_long) + long / 2) / long).max(1) as u32;
    (fit(w), fit(h))
}

/// Downscales a CF_DIB from `capture_region` to a long side of at most `max_long` pixels.
/// Returns a baseline JPEG at quality 0.85 and its dimensions, entirely in memory.
#[cfg(target_os = "windows")]
pub fn encode_jpeg(dib: &[u8], max_long: u32) -> Result<(Vec<u8>, u32, u32), String> {
    use windows::Win32::Graphics::Gdi::{BI_RGB, BITMAPINFOHEADER};

    let (header, pixels) = dib.split_at_checked(size_of::<BITMAPINFOHEADER>()).ok_or("Missing DIB header")?;
    // SAFETY: The entire integer-only header is present; the byte slice may be unaligned.
    let hdr = unsafe { header.as_ptr().cast::<BITMAPINFOHEADER>().read_unaligned() };
    if hdr.biSize as usize != header.len() || hdr.biWidth <= 0 || hdr.biHeight <= 0
        || hdr.biPlanes != 1 || hdr.biBitCount != 32 || hdr.biCompression != BI_RGB.0 || hdr.biClrUsed != 0
    {
        return Err("Expected a bottom-up 32-bit RGB capture DIB".into());
    }
    let (w, h) = (hdr.biWidth as u32, hdr.biHeight as u32);
    // At 32 bpp even an odd-width row is DWORD-aligned. WIC takes a u32 buffer length.
    let len = w.checked_mul(4).and_then(|stride| stride.checked_mul(h)).ok_or("DIB is too large")?;
    let pixels = pixels.get(..len as usize).ok_or("Truncated DIB pixels")?;
    let size = fit_long_side(w, h, max_long);
    let bytes = windows_shot::jpeg_pixels(pixels, w, h, size).map_err(|error| error.to_string())?;
    Ok((bytes, size.0, size.1))
}

/// Intersects physical (x, y, width, height) rectangles on the virtual desktop.
#[cfg(any(target_os = "windows", test))]
fn clamp_to_screen(region: PxRect, bounds: PxRect) -> Option<PxRect> {
    let (x, y, w, h) = region;
    let (bx, by, bw, bh) = bounds;
    if w <= 0 || h <= 0 || bw <= 0 || bh <= 0 {
        return None;
    }
    let (left, top) = (x.max(bx), y.max(by));
    let right = x.saturating_add(w).min(bx.saturating_add(bw));
    let bottom = y.saturating_add(h).min(by.saturating_add(bh));
    (right > left && bottom > top).then(|| (left, top, right - left, bottom - top))
}

#[cfg(target_os = "windows")]
pub(crate) fn virtual_screen() -> PxRect {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    };
    // SAFETY: These metrics take no pointers and the process is PerMonitorV2.
    unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    }
}

#[cfg(target_os = "windows")]
mod windows_shot {
    use super::{clamp_to_screen, virtual_screen};
    use std::{ffi::c_void, time::Duration};
    use windows::Win32::{
        Foundation::HWND,
        Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleBitmap, CreateCompatibleDC,
            DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC, SRCCOPY, SelectObject,
        },
        UI::WindowsAndMessaging::{SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE, WDA_NONE},
    };

    /// Serialises the moments when the island window is excluded from screen capture (backdrop grab, region
    /// screenshot): the exclusion is a toggle, so two overlapping captures could switch it off under each other.
    static CAPTURE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Copies a screen rect (physical px) into `out` (width*height*4 bytes) as 32-bit BGRA rows, top-down or
    /// bottom-up; callers hold `CAPTURE_LOCK`.
    fn grab_bgra(x: i32, y: i32, width: i32, height: i32, top_down: bool, out: &mut [u8]) -> Result<(), String> {
        unsafe {
            let screen = GetDC(None);
            let memory = CreateCompatibleDC(Some(screen));
            let bitmap = CreateCompatibleBitmap(screen, width, height);
            let previous = SelectObject(memory, bitmap.into());
            let copied = BitBlt(memory, 0, 0, width, height, Some(screen), x, y, SRCCOPY | CAPTUREBLT);
            let mut info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    biHeight: if top_down { -height } else { height }, // positive = bottom-up, what clipboard consumers expect
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let rows = GetDIBits(
                memory,
                bitmap,
                0,
                height as u32,
                Some(out.as_mut_ptr() as *mut c_void),
                &mut info,
                DIB_RGB_COLORS,
            );
            SelectObject(memory, previous);
            let _ = DeleteObject(bitmap.into());
            let _ = DeleteDC(memory);
            ReleaseDC(None, screen);
            if copied.is_err() || rows == 0 {
                return Err("Could not capture the screen".into());
            }
        }
        Ok(())
    }

    const HEADER: usize = 40; // BITMAPINFOHEADER

    /// Grabs a screen rectangle (physical pixels of the virtual desktop) with `exclude` hidden from the capture.
    /// Also used by the native overlay (`native/shot.rs`).
    pub fn capture_region(exclude: &[HWND], x: i32, y: i32, w: i32, h: i32) -> Result<Vec<u8>, String> {
        let _exclusive = CAPTURE_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let (x, y, w, h) = clamp_to_screen((x, y, w, h), virtual_screen())
            .ok_or("Empty region")?;
        for window in exclude {
            unsafe { let _ = SetWindowDisplayAffinity(*window, WDA_EXCLUDEFROMCAPTURE); }
        }
        std::thread::sleep(Duration::from_millis(60)); // let DWM apply the exclusion
        let dib = grab(x, y, w, h);
        for window in exclude {
            unsafe { let _ = SetWindowDisplayAffinity(*window, WDA_NONE); }
        }
        dib
    }

    /// Screen pixels as a bottom-up 32-bit DIB (header + pixels), ready for CF_DIB.
    fn grab(x: i32, y: i32, width: i32, height: i32) -> Result<Vec<u8>, String> {
        let size = (width as usize).checked_mul(height as usize)
            .and_then(|pixels| pixels.checked_mul(4))
            .and_then(|bytes| bytes.checked_add(HEADER))
            .ok_or("Capture region is too large")?;
        let mut dib = Vec::new();
        dib.try_reserve_exact(size).map_err(|_| "Capture region is too large")?;
        dib.resize(size, 0);
        grab_bgra(x, y, width, height, false, &mut dib[HEADER..])?;
        dib[..HEADER].copy_from_slice(&{
            let mut header = [0u8; HEADER];
            header[0..4].copy_from_slice(&(HEADER as u32).to_le_bytes());
            header[4..8].copy_from_slice(&width.to_le_bytes());
            header[8..12].copy_from_slice(&height.to_le_bytes());
            header[12..14].copy_from_slice(&1u16.to_le_bytes());
            header[14..16].copy_from_slice(&32u16.to_le_bytes());
            header
        });
        // GDI leaves the alpha byte at 0, which some apps paste as fully transparent.
        for pixel in dib[HEADER..].chunks_exact_mut(4) {
            pixel[3] = 255;
        }
        Ok(dib)
    }

    pub(super) fn jpeg_pixels(pixels: &[u8], w: u32, h: u32, size: (u32, u32)) -> windows::core::Result<Vec<u8>> {
        use windows::{
            Win32::{
                Foundation::{E_OUTOFMEMORY, E_UNEXPECTED, RPC_E_CHANGED_MODE, STG_E_READFAULT, S_FALSE, S_OK},
                Graphics::Imaging::*,
                System::{
                    Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
                        STREAM_SEEK_END, STREAM_SEEK_SET, StructuredStorage::{CreateStreamOnHGlobal, PROPBAG2}},
                    Variant::VARIANT,
                },
            },
            core::{PWSTR, w},
        };

        struct Apartment;
        impl Drop for Apartment {
            fn drop(&mut self) {
                // SAFETY: Only S_OK and S_FALSE acquire a COM reference on this thread.
                unsafe { CoUninitialize() };
            }
        }
        // SAFETY: The checked pixel slice and COM apartment outlive every WIC object.
        unsafe {
            let _apartment = match CoInitializeEx(None, COINIT_MULTITHREADED) {
                S_OK | S_FALSE => Some(Apartment),
                RPC_E_CHANGED_MODE => None,
                hr => return Err(hr.into()),
            };
            let factory: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let bitmap = factory.CreateBitmapFromMemory(w, h, &GUID_WICPixelFormat32bppBGR, w * 4, pixels)?;
            let scaler;
            let source: &IWICBitmapSource = if size == (w, h) {
                &bitmap
            } else {
                scaler = factory.CreateBitmapScaler()?;
                scaler.Initialize(&bitmap, size.0, size.1, WICBitmapInterpolationModeHighQualityCubic)?;
                &scaler
            };
            // Flip at the output size so WIC has fewer rows to reorder when shrinking.
            let flip = factory.CreateBitmapFlipRotator()?;
            flip.Initialize(source, WICBitmapTransformFlipVertical)?;
            let bgr = factory.CreateFormatConverter()?;
            bgr.Initialize(&flip, &GUID_WICPixelFormat24bppBGR, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;

            let stream = CreateStreamOnHGlobal(Default::default(), true)?;
            let encoder = factory.CreateEncoder(&GUID_ContainerFormatJpeg, &GUID_VendorMicrosoft)?;
            encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
            let (mut frame, mut options) = (None, None);
            encoder.CreateNewFrame(&mut frame, &mut options)?;
            let frame = frame.ok_or(E_UNEXPECTED)?;
            let options = options.ok_or(E_UNEXPECTED)?;
            let quality = PROPBAG2 { pstrName: PWSTR(w!("ImageQuality").as_ptr().cast_mut()), ..Default::default() };
            options.Write(1, &quality, &VARIANT::from(0.85f32))?;
            frame.Initialize(&options)?;
            frame.WriteSource(&bgr, std::ptr::null())?;
            frame.Commit()?;
            drop(frame);
            encoder.Commit()?;
            drop(encoder);

            // Read the logical stream length. The backing HGLOBAL may have spare capacity.
            let mut len = 0;
            stream.Seek(0, STREAM_SEEK_END, Some(&mut len))?;
            let len = u32::try_from(len).map_err(|_| E_OUTOFMEMORY)?;
            stream.Seek(0, STREAM_SEEK_SET, None)?;
            let mut bytes = Vec::<u8>::new();
            bytes.try_reserve_exact(len as usize).map_err(|_| E_OUTOFMEMORY)?;
            let mut read = 0;
            stream.Read(bytes.as_mut_ptr().cast(), len, Some(&mut read)).ok()?;
            if read != len {
                return Err(STG_E_READFAULT.into());
            }
            // SAFETY: Read initialized exactly this many bytes in the reserved allocation.
            bytes.set_len(read as usize);
            Ok(bytes)
        }
    }

}

#[cfg(test)]
mod tests {
    use super::{clamp_to_screen, fit_long_side};

    #[test]
    fn clamp_keeps_regions_inside_negative_origin_bounds() {
        let bounds = (-100, -80, 300, 200);
        assert_eq!(clamp_to_screen((-90, -70, 20, 10), bounds), Some((-90, -70, 20, 10)));
        assert_eq!(clamp_to_screen((-120, -70, 10, 10), bounds), None);
    }

    #[test]
    fn clamp_intersects_partial_overlap() {
        let bounds = (-100, 20, 200, 100);
        assert_eq!(clamp_to_screen((-110, 30, 30, 50), bounds), Some((-100, 30, 20, 50)));
        assert_eq!(clamp_to_screen((50, 100, 100, 50), bounds), Some((50, 100, 50, 20)));
    }

    #[test]
    fn clamp_rejects_disjoint_or_zero_sized_rectangles() {
        let bounds = (0, 0, 100, 100);
        assert_eq!(clamp_to_screen((-20, 0, 10, 10), bounds), None);
        assert_eq!(clamp_to_screen((0, 0, 0, 10), bounds), None);
        assert_eq!(clamp_to_screen((0, 0, 10, 0), bounds), None);
        assert_eq!(clamp_to_screen((0, 0, 10, 10), (0, 0, 0, 100)), None);
        assert_eq!(clamp_to_screen((0, 0, 10, 10), (0, 0, 100, 0)), None);
    }

    #[test]
    fn clamp_saturates_rectangle_edges() {
        assert_eq!(
            clamp_to_screen((i32::MAX - 5, 0, i32::MAX, 10), (i32::MAX - 10, 0, i32::MAX, 10)),
            Some((i32::MAX - 5, 0, 5, 10)),
        );
    }

    #[test]
    fn fit_long_side_scales_landscape_and_portrait() {
        assert_eq!(fit_long_side(1920, 1080, 1600), (1600, 900));
        assert_eq!(fit_long_side(1000, 3000, 1600), (533, 1600));
    }

    #[test]
    fn fit_long_side_keeps_small_dimensions_and_one_pixel_axis() {
        assert_eq!(fit_long_side(800, 600, 1600), (800, 600));
        assert_eq!(fit_long_side(5000, 1, 1600), (1600, 1));
    }

    #[test]
    fn fit_long_side_clamps_zero_inputs_to_one() {
        assert_eq!(fit_long_side(0, 23, 16), (1, 23));
        assert_eq!(fit_long_side(37, 0, 16), (37, 1));
        assert_eq!(fit_long_side(37, 23, 0), (37, 23));
        assert_eq!(fit_long_side(0, 0, 16), (1, 1));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn jpeg_is_valid_scaled_and_keeps_top_to_bottom_orientation() {
        use windows::{
            Win32::{
                Graphics::Imaging::{
                    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppRGBA,
                    IWICImagingFactory, WICBitmapDitherTypeNone,
                    WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
                },
                System::Com::{
                    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance,
                    CoInitializeEx, CoUninitialize,
                },
            },
        };

        struct ComGuard;
        impl Drop for ComGuard {
            fn drop(&mut self) {
                unsafe { CoUninitialize() };
            }
        }

        let init = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        assert!(init.is_ok(), "COM initialization failed: {init:?}");
        let _com = ComGuard;

        let dib = test_vertical_gradient_dib(37, 23);
        let (jpeg, width, height) = super::encode_jpeg(&dib, 16).expect("JPEG encoding");
        assert_eq!((width, height), (16, 10));
        assert!(jpeg.starts_with(&[0xff, 0xd8]), "missing JPEG SOI marker");
        assert!(jpeg.ends_with(&[0xff, 0xd9]), "missing JPEG EOI marker");
        assert!(jpeg.windows(2).any(|pair| pair == [0xff, 0xc0]), "missing baseline SOF0 marker");

        let (decoded_width, decoded_height, pixels) = unsafe {
            let factory: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                    .expect("WIC imaging factory");
            let stream = factory.CreateStream().expect("WIC stream");
            stream.InitializeFromMemory(&jpeg).expect("initialize WIC stream from JPEG bytes");
            let decoder = factory
                .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
                .expect("WIC JPEG decoder");
            let frame = decoder.GetFrame(0).expect("WIC JPEG frame");
            let (mut decoded_width, mut decoded_height) = (0, 0);
            frame
                .GetSize(&mut decoded_width, &mut decoded_height)
                .expect("WIC JPEG dimensions");
            let converter = factory.CreateFormatConverter().expect("WIC format converter");
            converter
                .Initialize(
                    &frame,
                    &GUID_WICPixelFormat32bppRGBA,
                    WICBitmapDitherTypeNone,
                    None,
                    0.0,
                    WICBitmapPaletteTypeCustom,
                )
                .expect("initialize WIC format converter");
            let mut pixels = vec![0; (decoded_width * decoded_height * 4) as usize];
            converter
                .CopyPixels(std::ptr::null(), decoded_width * 4, &mut pixels)
                .expect("decode JPEG pixels");
            (decoded_width, decoded_height, pixels)
        };
        assert_eq!((decoded_width, decoded_height), (16, 10));

        let top = pixels[0];
        let bottom = pixels[((decoded_height - 1) * decoded_width * 4) as usize];
        assert!(top < 80, "top row should remain dark, got {top}");
        assert!(bottom > 150, "bottom row should remain light, got {bottom}");
        assert!(top < bottom, "vertical gradient was flipped: top={top}, bottom={bottom}");
    }

    #[cfg(target_os = "windows")]
    fn test_vertical_gradient_dib(width: u32, height: u32) -> Vec<u8> {
        const HEADER: usize = 40;
        let mut dib = vec![0; HEADER + width as usize * height as usize * 4];
        dib[0..4].copy_from_slice(&(HEADER as u32).to_le_bytes());
        dib[4..8].copy_from_slice(&(width as i32).to_le_bytes());
        dib[8..12].copy_from_slice(&(height as i32).to_le_bytes());
        dib[12..14].copy_from_slice(&1u16.to_le_bytes());
        dib[14..16].copy_from_slice(&32u16.to_le_bytes());

        for y in 0..height {
            let value = (16 + y * 220 / (height - 1)) as u8;
            let bottom_up_y = height - 1 - y;
            for x in 0..width {
                let offset = HEADER + ((bottom_up_y * width + x) * 4) as usize;
                dib[offset..offset + 4].copy_from_slice(&[value, value, value, 255]);
            }
        }
        dib
    }
}

//! Windows thumbnail extraction through the same registered providers Explorer uses.

use std::{
    ffi::OsString,
    fs, io,
    mem::size_of,
    os::windows::ffi::OsStrExt,
    path::{Component, Path, PathBuf, Prefix},
};

use cloudwind_shelf_core::thumbs::{decode_thumbnail, fit_thumbnail, Thumbnail};
use windows::{
    core::{Error, Interface, GUID, PCWSTR},
    Win32::{
        Foundation::{GetLastError, PROPERTYKEY, RPC_E_CHANGED_MODE, SIZE},
        Graphics::Gdi::{
            CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, GetObjectW, BITMAP, BITMAPINFO,
            BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC,
        },
        System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, IBindCtx, COINIT_APARTMENTTHREADED},
        UI::Shell::{
            IShellItem, IShellItem2, IShellItemImageFactory, SHCreateItemFromParsingName, SIGDN_NORMALDISPLAY, SIIGBF, SIIGBF_BIGGERSIZEOK,
            SIIGBF_ICONONLY, SIIGBF_THUMBNAILONLY,
        },
    },
};

use crate::{Image, PlatformError, Result};

// BIGGERSIZEOK permits cached bitmaps larger than requested. Bound the intermediate allocation
// independently of the requested output size.
const MAX_BITMAP_SIDE: i32 = 4_096;

pub(super) fn shell_thumbnail(path: &Path, max: u32) -> Result<Image> {
    if !fs::metadata(path)?.is_file() {
        return Err(PlatformError::InvalidArgument(
            "expected a regular file for thumbnailing".into(),
        ));
    }
    if let Ok(image) = ShellItem::open(path).and_then(|shell| shell.image(max, SIIGBF_THUMBNAILONLY)) {
        return Ok(image);
    }
    // Never Explorer's file-type icon: it belongs to whichever app opens the file, and the
    // interface draws its own.
    Ok(decode_thumbnail(path, max)?.into())
}

/// Video frame size and duration from the Shell property store (no decode, no MF pipeline).
pub(super) fn media_info(path: &Path) -> Option<crate::MediaInfo> {
    // System.Video.FrameWidth / FrameHeight (FMTID_VideoSummaryInformation, pid 3 / 4) and
    // System.Media.Duration (FMTID_MediaFileSummaryInformation, pid 3, in 100 ns units).
    const VIDEO: GUID = GUID::from_u128(0x64440491_4c8b_11d1_8b70_080036b11a03);
    const MEDIA: GUID = GUID::from_u128(0x64440490_4c8b_11d1_8b70_080036b11a03);
    let key = |fmtid: GUID, pid: u32| PROPERTYKEY { fmtid, pid };
    let shell = ShellItem::open(path).ok()?;
    let item = shell.factory.cast::<IShellItem2>().ok()?;
    // SAFETY: COM is initialized by `shell` and the keys outlive the calls.
    let width = unsafe { item.GetUInt32(&key(VIDEO, 3)) }.unwrap_or(0);
    let height = unsafe { item.GetUInt32(&key(VIDEO, 4)) }.unwrap_or(0);
    let duration = unsafe { item.GetUInt64(&key(MEDIA, 3)) }.unwrap_or(0);
    let info = crate::MediaInfo {
        width,
        height,
        duration_ms: duration / 10_000,
    };
    (info != crate::MediaInfo::default()).then_some(info)
}

/// Resolve a crisp app icon from an executable or a registered AppsFolder entry.
/// Extracts at native 48×48 (a standard PE icon resource size) so Win32 `PrivateExtractIconsW`
/// never GDI-stretches a 32×32 icon to an awkward 24×24 intermediate before premultiplied resampling.
pub(super) fn source_artwork(path: &Path, aumid: Option<&str>) -> (Option<String>, Option<Image>) {
    const SIZE: u32 = 48;
    if let Some(id) = aumid {
        let name = format!(r"shell:AppsFolder\{id}");
        if let Ok(package) = ShellItem::open_name(name.as_ref()) {
            let display = package.display_name();
            let icon = package
                .image(SIZE, SIIGBF_ICONONLY)
                .ok()
                .or_else(|| extract_exe_icon(path, SIZE));
            return (display, icon);
        }
    }
    // Extract icons from ordinary Win32 executables via user32 without initializing COM or
    // loading the Windows Shell/imaging stack (+2.4 MiB permanent commit, 14+ DLLs, 2-3 threads).
    if let Some(icon) = extract_exe_icon(path, SIZE) {
        return (None, Some(icon));
    }
    let icon = ShellItem::open(path)
        .ok()
        .and_then(|shell| shell.image(SIZE, SIIGBF_ICONONLY).ok());
    (None, icon)
}

/// Extract a small icon directly from a PE executable's resources via `user32::PrivateExtractIconsW`
/// (already loaded at startup; avoids COM and the Shell/WindowsCodecs/thumbcache DLL stack).
fn extract_exe_icon(path: &Path, size: u32) -> Option<Image> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DestroyIcon, GetIconInfo, PrivateExtractIconsW, HICON, ICONINFO,
    };

    struct OwnedIcon(HICON);
    impl Drop for OwnedIcon {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { DestroyIcon(self.0) };
            }
        }
    }

    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    if wide.is_empty() || wide.contains(&0) {
        return None;
    }
    wide.push(0);

    let mut raw_icon: HICON = std::ptr::null_mut();
    let mut icon_id: u32 = 0;
    let count = unsafe {
        PrivateExtractIconsW(
            wide.as_ptr(),
            0,
            size as i32,
            size as i32,
            &mut raw_icon,
            &mut icon_id,
            1,
            0,
        )
    };
    if count == 0 || count == u32::MAX || raw_icon.is_null() {
        return None;
    }
    let icon = OwnedIcon(raw_icon);

    let mut info: ICONINFO = unsafe { std::mem::zeroed() };
    if unsafe { GetIconInfo(icon.0, &mut info) } == 0 {
        return None;
    }
    let color = (!info.hbmColor.is_null()).then(|| Bitmap(HBITMAP(info.hbmColor)));
    let mask = (!info.hbmMask.is_null()).then(|| Bitmap(HBITMAP(info.hbmMask)));
    let color = color?;

    let (w, h, mut pixels, bits_pixel) = color.read_bgra_top_down().ok()?;
    let has_alpha = bits_pixel >= 32 && pixels.chunks_exact(4).any(|px| px[3] != 0);
    if !has_alpha {
        let mask_pixels = mask
            .as_ref()
            .and_then(|m| m.read_bgra_top_down().ok())
            .filter(|(mw, mh, _, _)| *mw == w && *mh == h)
            .map(|(_, _, p, _)| p);
        if let Some(mask_px) = mask_pixels {
            for (px, m) in pixels.chunks_exact_mut(4).zip(mask_px.chunks_exact(4)) {
                px[3] = if m[0] == 0 { 255 } else { 0 };
            }
        } else {
            for px in pixels.chunks_exact_mut(4) {
                px[3] = 255;
            }
        }
    }
    for px in pixels.chunks_exact_mut(4) {
        if px[3] == 0 {
            px.fill(0);
        } else {
            px.swap(0, 2);
        }
    }
    let thumb = Thumbnail::from_raw(w, h, pixels)?;
    fit_thumbnail(thumb, size).ok().map(Into::into)
}

struct ComApartment(bool);

impl ComApartment {
    fn initialize() -> Result<Self> {
        // SAFETY: Initialize COM on the calling thread, with the reserved argument null.
        let status = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if status == RPC_E_CHANGED_MODE {
            // The caller already has an apartment of another type. Leave it initialized.
            return Ok(Self(false));
        }
        status
            .ok()
            .map_err(|error| os_error("CoInitializeEx", error))?;
        // Both S_OK and S_FALSE require a matching CoUninitialize.
        Ok(Self(true))
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: The guard is dropped on the same thread as its successful initialization.
            unsafe { CoUninitialize() };
        }
    }
}

struct ShellItem {
    factory: IShellItemImageFactory,
    // Fields drop in declaration order. Release the interface before uninitializing COM.
    _apartment: ComApartment,
}

impl ShellItem {
    fn open(path: &Path) -> Result<Self> {
        let path = shell_parsing_path(path)?;
        Self::open_name(path.as_os_str())
    }

    fn open_name(name: &std::ffi::OsStr) -> Result<Self> {
        let mut wide: Vec<u16> = name.encode_wide().collect();
        if wide.contains(&0) {
            return Err(PlatformError::InvalidArgument(
                "file path contains a NUL".into(),
            ));
        }
        wide.push(0);
        let apartment = ComApartment::initialize()?;
        // SAFETY: The absolute parsing name is NUL-terminated and COM is initialized on this thread.
        let factory =
            unsafe { SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None::<&IBindCtx>) }
                .map_err(|error| os_error("SHCreateItemFromParsingName", error))?;
        Ok(Self {
            factory,
            _apartment: apartment,
        })
    }

    fn display_name(&self) -> Option<String> {
        let item = self.factory.cast::<IShellItem>().ok()?;
        let value = unsafe { item.GetDisplayName(SIGDN_NORMALDISPLAY) }.ok()?;
        let name = unsafe { value.to_string() }.ok();
        unsafe { CoTaskMemFree(Some(value.0.cast())) };
        name.filter(|name| !name.trim().is_empty())
    }

    fn image(&self, max: u32, flags: SIIGBF) -> Result<Image> {
        let side = max.min(MAX_BITMAP_SIDE as u32) as i32;
        let size = SIZE { cx: side, cy: side };
        // SAFETY: The apartment and factory are alive; the returned bitmap is caller-owned.
        let bitmap = unsafe { self.factory.GetImage(size, SIIGBF_BIGGERSIZEOK | flags) }
            .map(Bitmap)
            .map_err(|error| os_error("IShellItemImageFactory::GetImage", error))?;
        let rgba = bitmap.read_rgba()?;
        Ok(fit_thumbnail(rgba, max)?.into())
    }
}

fn shell_parsing_path(path: &Path) -> io::Result<PathBuf> {
    let path = std::path::absolute(path)?;
    let mut components = path.components();
    let Some(Component::Prefix(prefix)) = components.next() else {
        return Ok(path);
    };
    // The Shell rejects the verbatim prefix used by std::fs::canonicalize on ordinary files.
    let mut conventional = match prefix.kind() {
        Prefix::VerbatimDisk(drive) => PathBuf::from(format!("{}:", char::from(drive))),
        Prefix::VerbatimUNC(server, share) => {
            let mut root = OsString::from(r"\\");
            root.push(server);
            root.push(r"\");
            root.push(share);
            PathBuf::from(root)
        }
        _ => return Ok(path),
    };
    conventional.push(components.as_path());

    // Removing the prefix can change the meaning of a path (e.g. a trailing period).
    let same_file = fs::canonicalize(&conventional)
        .ok()
        .zip(fs::canonicalize(&path).ok())
        .is_some_and(|(conventional, original)| conventional == original);
    Ok(if same_file { conventional } else { path })
}

struct Bitmap(HBITMAP);

impl Bitmap {
    fn read_bgra_top_down(&self) -> Result<(u32, u32, Vec<u8>, u16)> {
        let mut bitmap = BITMAP::default();
        // SAFETY: The owned handle is live and the output points at a full BITMAP structure.
        let bytes = unsafe {
            GetObjectW(
                self.0.into(),
                size_of::<BITMAP>() as i32,
                Some((&mut bitmap as *mut BITMAP).cast()),
            )
        };
        if bytes != size_of::<BITMAP>() as i32 {
            return Err(gdi_error("GetObjectW"));
        }
        let width = bitmap.bmWidth;
        let height = bitmap.bmHeight;
        if !(1..=MAX_BITMAP_SIDE).contains(&width) || !(1..=MAX_BITMAP_SIDE).contains(&height) {
            return Err(PlatformError::InvalidArgument(
                "invalid Shell thumbnail dimensions".into(),
            ));
        }
        // A negative biHeight requests top-down BGRA so rows are already in top-to-bottom order.
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let row_bytes = width as usize * 4;
        let mut pixels = vec![0u8; row_bytes * height as usize];
        let dc = MemoryDc::new()?;
        let rows = unsafe {
            GetDIBits(
                dc.0,
                self.0,
                0,
                height as u32,
                Some(pixels.as_mut_ptr().cast()),
                &mut info,
                DIB_RGB_COLORS,
            )
        };
        if rows != height {
            return Err(gdi_error("GetDIBits"));
        }
        Ok((width as u32, height as u32, pixels, bitmap.bmBitsPixel))
    }

    fn read_rgba(&self) -> Result<Thumbnail> {
        let mut bitmap = BITMAP::default();
        // SAFETY: The owned handle is live and the output points at a full BITMAP structure.
        let bytes = unsafe {
            GetObjectW(
                self.0.into(),
                size_of::<BITMAP>() as i32,
                Some((&mut bitmap as *mut BITMAP).cast()),
            )
        };
        if bytes != size_of::<BITMAP>() as i32 {
            return Err(gdi_error("GetObjectW"));
        }
        let width = bitmap.bmWidth;
        let height = bitmap.bmHeight;
        if !(1..=MAX_BITMAP_SIDE).contains(&width) || !(1..=MAX_BITMAP_SIDE).contains(&height) {
            return Err(PlatformError::InvalidArgument(
                "invalid Shell thumbnail dimensions".into(),
            ));
        }

        // A positive biHeight requests bottom-up BGRA. A 32-bit pixel needs no row padding.
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let row_bytes = width as usize * 4;
        let mut pixels = vec![0u8; row_bytes * height as usize];
        let dc = MemoryDc::new()?;
        // SAFETY: All handles and the bitmap info are live, the bitmap is not selected into the
        // DC, and pixels has room for every requested scanline at the declared bit depth.
        let rows = unsafe {
            GetDIBits(
                dc.0,
                self.0,
                0,
                height as u32,
                Some(pixels.as_mut_ptr().cast()),
                &mut info,
                DIB_RGB_COLORS,
            )
        };
        if rows != height {
            return Err(gdi_error("GetDIBits"));
        }

        // GDI gives 24-bit sources a zero padding byte. Some providers also return 32-bit BGRX.
        // Nonzero color with an entirely zero alpha plane cannot be premultiplied BGRA.
        let opaque = bitmap.bmBitsPixel < 32
            || (pixels.chunks_exact(4).all(|pixel| pixel[3] == 0)
                && pixels.chunks_exact(4).any(|pixel| pixel[..3] != [0; 3]));
        bgra_to_straight_rgba(&mut pixels, row_bytes, info.bmiHeader.biHeight > 0, opaque);
        Thumbnail::from_raw(width as u32, height as u32, pixels)
            .ok_or_else(|| PlatformError::InvalidArgument("invalid Shell thumbnail buffer".into()))
    }
}

impl Drop for Bitmap {
    fn drop(&mut self) {
        // SAFETY: This handle is caller-owned and was never selected into a DC.
        let _ = unsafe { DeleteObject(self.0.into()) };
    }
}

struct MemoryDc(HDC);

impl MemoryDc {
    fn new() -> Result<Self> {
        // SAFETY: A null source DC creates a memory DC compatible with the current display.
        let dc = unsafe { CreateCompatibleDC(None) };
        if dc.is_invalid() {
            return Err(gdi_error("CreateCompatibleDC"));
        }
        Ok(Self(dc))
    }
}

impl Drop for MemoryDc {
    fn drop(&mut self) {
        // SAFETY: This DC came from CreateCompatibleDC and is still owned by the guard.
        let _ = unsafe { DeleteDC(self.0) };
    }
}

fn os_error(op: &'static str, error: Error) -> PlatformError {
    PlatformError::Os {
        op,
        code: i64::from(error.code().0 as u32),
    }
}

fn gdi_error(op: &'static str) -> PlatformError {
    // SAFETY: Reads the calling thread's error value.
    PlatformError::Os {
        op,
        code: i64::from(unsafe { GetLastError() }.0),
    }
}

fn bgra_to_straight_rgba(pixels: &mut [u8], row_bytes: usize, bottom_up: bool, opaque: bool) {
    if bottom_up {
        let half = (pixels.len() / row_bytes / 2) * row_bytes;
        let (top, bottom) = pixels.split_at_mut(half);
        for (first, last) in top
            .chunks_exact_mut(row_bytes)
            .zip(bottom.rchunks_exact_mut(row_bytes))
        {
            first.swap_with_slice(last);
        }
    }
    for pixel in pixels.chunks_exact_mut(4) {
        if opaque {
            pixel[3] = 255;
        }
        let alpha = u16::from(pixel[3]);
        if alpha == 0 {
            pixel.fill(0);
        } else if alpha < 255 {
            for color in &mut pixel[..3] {
                *color = ((u16::from(*color) * 255 + alpha / 2) / alpha).min(255) as u8;
            }
        }
        pixel.swap(0, 2);
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use windows::Win32::System::Com::COINIT_MULTITHREADED;

    #[test]
    fn unpremultiplies_and_swaps_red_and_blue() {
        let mut pixels = [25, 50, 100, 128, 4, 5, 6, 255, 1, 2, 3, 0];
        bgra_to_straight_rgba(&mut pixels, 12, false, false);
        assert_eq!(pixels, [199, 100, 50, 128, 6, 5, 4, 255, 0, 0, 0, 0]);
    }

    #[test]
    fn flips_bottom_up_rows_and_fills_opaque_alpha() {
        let mut pixels = [1, 2, 3, 0, 4, 5, 6, 0, 7, 8, 9, 0];
        bgra_to_straight_rgba(&mut pixels, 4, true, true);
        assert_eq!(pixels, [9, 8, 7, 255, 6, 5, 4, 255, 3, 2, 1, 255]);
    }

    #[test]
    fn shell_extracts_real_png_within_the_size_limit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shelf - aperçu.png");
        Thumbnail::from_raw(320, 160, [24, 80, 220, 128].repeat(320 * 160))
            .unwrap()
            .save(&path)
            .unwrap();

        let plain = path.with_extension("json");
        fs::write(&plain, "{}").unwrap();
        assert!(
            crate::shell_thumbnail(&plain, 63).is_err(),
            "a file without a picture must not get Explorer's type icon"
        );

        // Exercise the native factory directly so the portable decoder cannot mask a failure.
        // A test machine can have thumbnails disabled, so also accept the Shell file icon.
        let canonical = fs::canonicalize(&path).unwrap();
        let shell = ShellItem::open(&canonical).unwrap();
        let image = shell
            .image(63, SIIGBF_THUMBNAILONLY)
            .or_else(|_| shell.image(63, SIIGBF_ICONONLY))
            .unwrap();
        assert!((1..=63).contains(&image.width) && (1..=63).contains(&image.height));

        let image = crate::shell_thumbnail(&path, 63).unwrap();
        assert!((1..=63).contains(&image.width) && (1..=63).contains(&image.height));
    }

    #[test]
    fn accepts_existing_mta_without_uninitializing_it() {
        let thread = std::thread::spawn(|| {
            // SAFETY: This new thread owns the successful initialization and balances it below.
            unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
                .ok()
                .unwrap();
            let _mta = ComApartment(true);
            let guard = ComApartment::initialize().unwrap();
            assert!(!guard.0);
            drop(guard);
            // STA is still incompatible because the original MTA remains initialized.
            assert!(!ComApartment::initialize().unwrap().0);
        });
        thread.join().unwrap();
    }

    #[test]
    fn extract_exe_icon_reads_system_executable() {
        let explorer = Path::new(r"C:\Windows\explorer.exe");
        if !explorer.is_file() {
            return;
        }
        let icon = extract_exe_icon(explorer, 24).expect("explorer.exe has an embedded icon");
        assert!((1..=24).contains(&icon.width) && (1..=24).contains(&icon.height));
        assert!(icon.rgba.chunks_exact(4).any(|px| px[3] != 0));
    }
}

#[test]
#[ignore = "requires the installed Windows Calculator package"]
fn packaged_app_uses_apps_folder_artwork() {
    let item = ShellItem::open_name(
        std::ffi::OsStr::new(r"shell:AppsFolder\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"),
    ).expect("resolve the Calculator AppsFolder item");
    assert!(item.display_name().is_some());
    let icon = item.image(24, SIIGBF_ICONONLY).expect("resolve package artwork");
    assert!(icon.rgba.chunks_exact(4).any(|pixel| pixel[3] != 0));
}

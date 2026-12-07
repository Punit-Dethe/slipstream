use std::{
    fs::File,
    io::{BufWriter, Write},
    mem, ptr, slice,
    sync::OnceLock,
    thread,
    time::{Duration, Instant},
};

use windows_sys::Win32::{
    Foundation::{HANDLE, HWND, POINT, RECT, SIZE},
    Graphics::{
        Dwm::{DwmFlush, DwmGetCompositionTimingInfo, DWM_TIMING_INFO},
        Gdi::{
            CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject,
            AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION,
            DIB_RGB_COLORS, HDC, HGDIOBJ,
        },
    },
    System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32},
    UI::WindowsAndMessaging::{
        SystemParametersInfoW, UpdateLayeredWindowIndirect, SPI_GETCLIENTAREAANIMATION, ULW_ALPHA,
        UPDATELAYEREDWINDOWINFO,
    },
};

use super::{hwnd, last_error, window::apply_layered_style};
use crate::{PlatformError, Rect, Result, ShelfWindowHandle, Size};

pub fn client_area_animations() -> bool {
    let mut enabled = 1i32;
    unsafe {
        SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&raw mut enabled).cast(), 0);
    }
    enabled != 0
}

/// Decide whether the `DwmFlush`/software fallback needs an extra sleep to stay paced to `period`.
///
/// When `DwmFlush` succeeds and actually blocked for at least 1 ms, we are already aligned to
/// vblank — sleeping `period - elapsed` would push us past the next vblank and incur Windows'
/// 15.6 ms timer quantization. Only sleep when `DwmFlush` did not run, failed, or returned
/// immediately (< 1 ms, indicating composition unavailable / RDP) to avoid busy-spinning.
pub(crate) fn fallback_sleep_duration(
    dwm_flushed_ok: bool,
    elapsed: Duration,
    period: Duration,
) -> Option<Duration> {
    if dwm_flushed_ok && elapsed >= Duration::from_millis(1) {
        return None;
    }
    period.checked_sub(elapsed)
}

/// Wait for a compositor heartbeat off the UI thread. Resolve the Windows 11 API at runtime
/// so the agent can still launch on older systems.
pub fn wait_for_compositor_frame() -> Instant {
    type Wait = unsafe extern "system" fn(u32, *const HANDLE, u32) -> u32;
    static WAIT: OnceLock<Option<Wait>> = OnceLock::new();
    let wait = WAIT.get_or_init(|| unsafe {
        // Keep the system module loaded for the life of the process.
        let dcomp = LoadLibraryExW(
            windows_sys::w!("dcomp.dll"),
            ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        );
        if dcomp.is_null() {
            return None;
        }
        GetProcAddress(dcomp, c"DCompositionWaitForCompositorClock".as_ptr().cast())
            .map(|proc| mem::transmute::<unsafe extern "system" fn() -> isize, Wait>(proc))
    });
    let start = Instant::now();
    if wait.is_some_and(|wait| unsafe { wait(0, ptr::null(), 50) } == 0) {
        return Instant::now();
    }

    // DwmFlush can return immediately when composition is unavailable. Keep that
    // path bounded to the reported refresh interval (60 Hz when DWM has no timing).
    let mut timing = DWM_TIMING_INFO {
        cbSize: mem::size_of::<DWM_TIMING_INFO>() as u32,
        ..Default::default()
    };
    let has_timing = unsafe { DwmGetCompositionTimingInfo(ptr::null_mut(), &mut timing) } >= 0
        && timing.rateRefresh.uiNumerator != 0
        && timing.rateRefresh.uiDenominator != 0;
    let period = if has_timing {
        Duration::from_secs_f64(
            f64::from(timing.rateRefresh.uiDenominator) / f64::from(timing.rateRefresh.uiNumerator),
        )
        .clamp(Duration::from_millis(1), Duration::from_millis(50))
    } else {
        Duration::from_secs_f64(1.0 / 60.0)
    };
    let dwm_flushed_ok = wait.is_none() && has_timing && unsafe { DwmFlush() } >= 0;
    if let Some(remaining) = fallback_sleep_duration(dwm_flushed_ok, start.elapsed(), period) {
        thread::sleep(remaining);
    }
    Instant::now()
}

/// A top-down DIB for per-pixel alpha. The HWND remains owned by the caller.
/// Use this surface only on the HWND's owning thread and release it before destroying the HWND.
pub struct LayeredSurface {
    hwnd: HWND,
    dib: Option<Dib>,
    trace: Option<FrameTrace>,
}

impl LayeredSurface {
    pub fn new(window: &ShelfWindowHandle) -> Result<Self> {
        let hwnd = hwnd(window)?;
        apply_layered_style(window)?;
        Ok(Self {
            hwnd,
            dib: None,
            trace: FrameTrace::open(),
        })
    }

    pub fn release_buffer(&mut self) {
        self.dib = None;
        if let Some(trace) = &mut self.trace {
            let _ = trace.file.flush();
        }
    }

    pub fn present_rgba(&mut self, size: Size, rgba: &[u8]) -> Result<()> {
        let len = (size.width as usize)
            .checked_mul(size.height as usize)
            .and_then(|pixels| pixels.checked_mul(4))
            .filter(|len| *len == rgba.len() && *len > 0 && *len <= isize::MAX as usize);
        if len.is_none() {
            return Err(PlatformError::InvalidArgument(
                "invalid layered window frame".into(),
            ));
        }
        self.present_premultiplied_bgra_with(size, |pixels, _| {
            for (src, dst) in rgba.chunks_exact(4).zip(pixels.chunks_exact_mut(4)) {
                let [red, green, blue, alpha] = [src[0], src[1], src[2], src[3]];
                if alpha == 255 {
                    dst.copy_from_slice(&[blue, green, red, alpha]);
                } else {
                    let premultiply =
                        |c: u8| ((u16::from(c) * u16::from(alpha) + 127) / 255) as u8;
                    dst.copy_from_slice(&[
                        premultiply(blue),
                        premultiply(green),
                        premultiply(red),
                        alpha,
                    ]);
                }
            }
            Rect::new(0, 0, size.width, size.height)
        })
    }

    /// Render directly into the persistent premultiplied BGRA8 DIB. On a fresh
    /// allocation the renderer must draw the entire frame. Otherwise it returns
    /// the bounds changed since the last submission.
    pub fn present_premultiplied_bgra_with(
        &mut self,
        size: Size,
        draw: impl FnOnce(&mut [u8], bool) -> Rect,
    ) -> Result<()> {
        self.present_premultiplied_bgra_at(None, size, draw)
    }

    /// Like [`present_premultiplied_bgra_with`](Self::present_premultiplied_bgra_with), and when
    /// `origin` (physical screen px) is given, move the window there in the same
    /// `UpdateLayeredWindowIndirect` call. Moving, resizing and the new frame then reach the
    /// compositor together, so a canvas that grows away from a bottom or right edge never shows
    /// its old frame at the new position.
    pub fn present_premultiplied_bgra_at(
        &mut self,
        origin: Option<crate::Point>,
        size: Size,
        draw: impl FnOnce(&mut [u8], bool) -> Rect,
    ) -> Result<()> {
        let len = (size.width as usize)
            .checked_mul(size.height as usize)
            .and_then(|pixels| pixels.checked_mul(4))
            .filter(|len| *len > 0 && *len <= isize::MAX as usize);
        let (Some(len), Ok(width), Ok(height)) =
            (len, i32::try_from(size.width), i32::try_from(size.height))
        else {
            return Err(PlatformError::InvalidArgument(
                "invalid layered window frame".into(),
            ));
        };
        let fresh = self.dib.as_ref().is_none_or(|dib| dib.size != size);
        if fresh {
            self.dib = Some(Dib::new(size, width, height)?);
        }
        let dib = self.dib.as_mut().expect("frame size allocated");
        let pixels = unsafe { slice::from_raw_parts_mut(dib.pixels, len) };
        let drawing = self.trace.as_ref().map(|_| Instant::now());
        let changed = draw(pixels, fresh);
        let render_ns = drawing.map_or(0, |start| start.elapsed().as_nanos());
        let dirty = if fresh || origin.is_some() {
            RECT { left: 0, top: 0, right: width, bottom: height }
        } else {
            RECT {
                left: changed.x.clamp(0, width),
                top: changed.y.clamp(0, height),
                right: changed.right().clamp(0, i64::from(width)) as i32,
                bottom: changed.bottom().clamp(0, i64::from(height)) as i32,
            }
        };
        if dirty.right <= dirty.left || dirty.bottom <= dirty.top {
            return Ok(());
        }
        let physical = SIZE {
            cx: width,
            cy: height,
        };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        // Passing no destination point keeps the HWND's origin. Windows uses the DIB's
        // alpha channel for native hit testing, including against other processes.
        let source = POINT::default();
        let destination = origin.map(|p| POINT { x: p.x, y: p.y });
        let info = UPDATELAYEREDWINDOWINFO {
            cbSize: mem::size_of::<UPDATELAYEREDWINDOWINFO>() as u32,
            pptDst: destination.as_ref().map_or(ptr::null(), |p| p as *const POINT),
            psize: &physical,
            hdcSrc: dib.dc,
            pptSrc: &source,
            pblend: &blend,
            dwFlags: ULW_ALPHA,
            prcDirty: &dirty,
            ..Default::default()
        };
        let submitted = self
            .trace
            .as_ref()
            .map(|trace| (trace.start.elapsed(), Instant::now()));
        let input_trace = crate::input_trace::timestamp();
        if unsafe { UpdateLayeredWindowIndirect(self.hwnd, &info) } == 0 {
            self.dib = None;
            return Err(last_error("UpdateLayeredWindowIndirect"));
        }
        crate::input_trace::record(input_trace, "present", self.hwnd as usize);
        if let (Some(trace), Some((submitted, start))) = (&mut self.trace, submitted) {
            let dirty_px =
                i64::from(dirty.right - dirty.left) * i64::from(dirty.bottom - dirty.top);
            let _ = writeln!(
                trace.file,
                "{},{},{},{},{}",
                submitted.as_nanos(),
                render_ns,
                start.elapsed().as_nanos(),
                dirty_px,
                i64::from(width) * i64::from(height),
            );
        }
        Ok(())
    }
}

struct FrameTrace {
    start: Instant,
    file: BufWriter<File>,
}

impl FrameTrace {
    fn open() -> Option<Self> {
        let path = std::env::var_os("CLOUDWIND_SHELF_FRAME_TRACE")?;
        let mut file = BufWriter::new(File::create(path).ok()?);
        let _ = writeln!(file, "present_qpc_elapsed_ns,render_ns,ulw_ns,dirty_px,frame_px");
        Some(Self {
            // Windows Instant uses QueryPerformanceCounter.
            start: Instant::now(),
            file,
        })
    }
}

struct Dib {
    size: Size,
    dc: HDC,
    bitmap: HGDIOBJ,
    previous: HGDIOBJ,
    pixels: *mut u8,
}

impl Dib {
    fn new(size: Size, width: i32, height: i32) -> Result<Self> {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            },
            ..Default::default()
        };
        let dc = unsafe { CreateCompatibleDC(ptr::null_mut()) };
        if dc.is_null() {
            return Err(last_error("CreateCompatibleDC"));
        }
        let mut pixels = ptr::null_mut();
        let bitmap =
            unsafe { CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut pixels, ptr::null_mut(), 0) };
        if bitmap.is_null() {
            let error = last_error("CreateDIBSection");
            unsafe { DeleteDC(dc) };
            return Err(error);
        }
        let previous = unsafe { SelectObject(dc, bitmap) };
        if previous.is_null() {
            let error = last_error("SelectObject");
            unsafe {
                DeleteObject(bitmap);
                DeleteDC(dc);
            }
            return Err(error);
        }
        Ok(Self {
            size,
            dc,
            bitmap,
            previous,
            pixels: pixels.cast(),
        })
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.previous);
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dwm_flush_fallback_does_not_double_sleep_after_real_vblank_wait() {
        // 120 Hz period (~8.33 ms): DwmFlush waited 2 ms to hit vblank -> return immediately!
        let p120 = Duration::from_micros(8_333);
        assert_eq!(
            fallback_sleep_duration(true, Duration::from_millis(2), p120),
            None
        );
        // 240 Hz period (~4.17 ms): DwmFlush waited 1.5 ms -> return immediately!
        let p240 = Duration::from_micros(4_167);
        assert_eq!(
            fallback_sleep_duration(true, Duration::from_micros(1_500), p240),
            None
        );
        // DwmFlush returned immediately (< 1 ms, composition disabled/RDP) -> sleep remaining period.
        assert_eq!(
            fallback_sleep_duration(true, Duration::from_micros(100), p120),
            Some(Duration::from_micros(8_233))
        );
        // DwmFlush not used or failed -> sleep remaining period.
        assert_eq!(
            fallback_sleep_duration(false, Duration::from_millis(2), p120),
            Some(Duration::from_micros(6_333))
        );
    }
}


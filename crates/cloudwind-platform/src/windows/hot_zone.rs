use std::{
    cell::{Cell, RefCell},
    mem::size_of,
    sync::OnceLock,
    time::{Duration, Instant},
};

use windows::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::{
            Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS},
            Gdi::{MonitorFromPoint, MonitorFromWindow, HMONITOR, MONITOR_DEFAULTTONULL},
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK},
            HiDpi::{
                SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT,
                DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
            },
            Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON},
            Shell::{SHQueryUserNotificationState, QUNS_RUNNING_D3D_FULL_SCREEN},
            WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DestroyWindow, GetDesktopWindow,
                GetForegroundWindow, GetPhysicalCursorPos, GetShellWindow, GetWindowLongPtrW,
                GetWindowRect, IsIconic, IsZoomed, KillTimer, RegisterClassW,
                SetLayeredWindowAttributes, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow,
                EVENT_SYSTEM_CAPTURESTART, GWLP_USERDATA, HWND_TOPMOST, LWA_ALPHA, SWP_NOACTIVATE,
                SWP_SHOWWINDOW, SW_HIDE, WINEVENT_OUTOFCONTEXT, WM_TIMER, WNDCLASSW, WS_EX_LAYERED,
                WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
            },
        },
    },
};

use crate::{
    drag::{drag_strip, foreground_is_fullscreen},
    Edge, MonitorMetrics, PlatformError, Point, Rect, Result, ShelfWindowHandle,
};

use super::{
    drop_target::{register_hot_zone, DropGuardInner},
    ole::{ffi, last_error, os_error},
};

const CLASS_NAME: PCWSTR = w!("CloudwindShelfOleHotZone");
const REFRESH_TIMER: usize = 1;
/// While a mouse button is held (a drag may be under way) the strip follows the cursor's monitor.
const HELD_MS: u32 = 32;
/// Fallback poll while no button is held. Drags are normally noticed at once through
/// `EVENT_SYSTEM_CAPTURESTART` (drag sources and `DoDragDrop` capture the mouse), so this only
/// covers a missed event.
const IDLE_MS: u32 = 500;
/// Reuse monitor work-area metrics (which query `SHAppBarMessage` × 4) across clicks and 32 ms
/// drag ticks on the same monitor.
const MONITOR_CACHE_TTL: Duration = Duration::from_secs(15);
/// Reuse fullscreen suppression checks while the foreground HWND and monitor are unchanged.
const FULLSCREEN_CACHE_TTL: Duration = Duration::from_millis(500);

/// Timer interval after a refresh that saw `button_held`.
fn refresh_interval(button_held: bool) -> u32 {
    if button_held {
        HELD_MS
    } else {
        IDLE_MS
    }
}

thread_local! {
    /// Capture-start hooks installed on this thread and the strip window each one refreshes.
    static CAPTURE_HOOKS: RefCell<Vec<(HWINEVENTHOOK, HWND)>> = const { RefCell::new(Vec::new()) };
}

pub(crate) struct HotZoneInner {
    // Drop order matters: revoke the OLE registration before destroying the native window.
    _target: DropGuardInner,
    window: StripWindow,
}

impl HotZoneInner {
    pub(crate) fn set_below(&self, window: Option<&ShelfWindowHandle>) -> Result<()> {
        let position = &self.window.position;
        let below = match window {
            Some(window) => HWND(super::hwnd(window)?),
            None => HWND_TOPMOST,
        };
        if position.below.replace(below) != below {
            position.refresh(self.window.hwnd)?;
        }
        Ok(())
    }

    pub(crate) fn contains(&self, point: Point) -> bool {
        self.window
            .position
            .shown
            .get()
            .is_some_and(|rect| rect.contains(point))
    }
}

struct StripWindow {
    hwnd: HWND,
    position: Box<Position>,
}

impl Drop for StripWindow {
    fn drop(&mut self) {
        self.position.watch_captures(self.hwnd, false);
        unsafe {
            let _ = KillTimer(Some(self.hwnd), REFRESH_TIMER);
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

struct Position {
    edge: Edge,
    thickness: u32,
    shown: Cell<Option<Rect>>,
    below: Cell<HWND>,
    placed_below: Cell<HWND>,
    interval_ms: Cell<u32>,
    capture_hook: Cell<Option<HWINEVENTHOOK>>,
    cached_monitor: Cell<Option<(HMONITOR, MonitorMetrics, Instant, u64)>>,
    cached_fullscreen: Cell<Option<(HWND, HMONITOR, bool, Instant)>>,
}

impl Position {
    /// Refresh the strip and poll fast only while a mouse button is held.
    fn tick(&self, hwnd: HWND) {
        #[cfg(test)]
        TICKS.with(|ticks| ticks.set(ticks.get() + 1));
        let held = self.refresh(hwnd).unwrap_or(false);
        let interval = refresh_interval(held);
        if self.interval_ms.replace(interval) != interval {
            unsafe { SetTimer(Some(hwnd), REFRESH_TIMER, interval, None) };
        }
    }

    /// Listen for `EVENT_SYSTEM_CAPTURESTART` only while idle: it exists to notice the start of
    /// a press or drag, and some apps re-capture on every mouse move while a button is held.
    /// Without the hook the strip still arms, only up to [`IDLE_MS`] later.
    fn watch_captures(&self, hwnd: HWND, on: bool) {
        match (self.capture_hook.get(), on) {
            (None, true) => {
                // Out-of-context: delivered through this thread's message queue, no DLL injection.
                let hook = unsafe {
                    SetWinEventHook(
                        EVENT_SYSTEM_CAPTURESTART,
                        EVENT_SYSTEM_CAPTURESTART,
                        None,
                        Some(capture_started),
                        0,
                        0,
                        WINEVENT_OUTOFCONTEXT,
                    )
                };
                if hook.is_invalid() {
                    if trace_enabled() {
                        eprintln!("Shelf hot-zone: SetWinEventHook failed; polling only");
                    }
                    return;
                }
                CAPTURE_HOOKS.with_borrow_mut(|hooks| hooks.push((hook, hwnd)));
                self.capture_hook.set(Some(hook));
            }
            (Some(hook), false) => {
                CAPTURE_HOOKS.with_borrow_mut(|hooks| hooks.retain(|(h, _)| *h != hook));
                let _ = unsafe { UnhookWinEvent(hook) };
                self.capture_hook.set(None);
            }
            _ => {}
        }
    }

    /// Returns whether a mouse button is held.
    fn refresh(&self, hwnd: HWND) -> Result<bool> {
        // Arm the window during a potential drag so an ordinary click at the
        // screen edge still reaches the app underneath. Only OLE can open the shelf.
        let held = [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON]
            .into_iter()
            .any(|key| unsafe { GetAsyncKeyState(i32::from(key.0)) } < 0);
        let desired = if held {
            let mut cursor = POINT::default();
            unsafe { GetPhysicalCursorPos(&mut cursor) }
                .map_err(os_error("GetPhysicalCursorPos"))?;
            let monitor = unsafe { MonitorFromPoint(cursor, MONITOR_DEFAULTTONULL) };
            self.strip_on_cached(monitor)
        } else {
            None
        };
        let below = self.below.get();
        if desired == self.shown.get() && (desired.is_none() || below == self.placed_below.get()) {
            return Ok(held);
        }
        if trace_enabled() && desired != self.shown.get() {
            eprintln!("Shelf hot-zone strip: {desired:?}");
        }
        if let Some(rect) = desired {
            unsafe {
                SetWindowPos(
                    hwnd,
                    Some(below),
                    rect.x,
                    rect.y,
                    rect.width as i32,
                    rect.height as i32,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                )
            }
            .map_err(os_error("SetWindowPos(hot zone)"))?;
            self.placed_below.set(below);
        } else {
            let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
        }
        self.shown.set(desired);
        if desired.is_some() {
            crate::input_trace::mark("drag-strip-armed", hwnd.0 as usize);
        }
        Ok(held)
    }

    fn strip_on_cached(&self, monitor: HMONITOR) -> Option<Rect> {
        if monitor.is_invalid() {
            return None;
        }
        let now = Instant::now();
        let epoch = super::display_epoch();
        let metrics = match self.cached_monitor.get() {
            Some((cached_mon, cached_metrics, at, cached_epoch))
                if cached_mon == monitor
                    && cached_epoch == epoch
                    && now.saturating_duration_since(at) < MONITOR_CACHE_TTL =>
            {
                cached_metrics
            }
            _ => {
                let fresh = super::monitor_metrics(monitor.0).ok()?;
                self.cached_monitor.set(Some((monitor, fresh, now, epoch)));
                fresh
            }
        };
        let foreground = unsafe { GetForegroundWindow() };
        let fullscreen = match self.cached_fullscreen.get() {
            Some((cached_fg, cached_mon, cached_fs, at))
                if cached_fg == foreground
                    && cached_mon == monitor
                    && now.saturating_duration_since(at) < FULLSCREEN_CACHE_TTL =>
            {
                cached_fs
            }
            _ => {
                let fs = fullscreen_on(monitor, metrics.monitor);
                self.cached_fullscreen
                    .set(Some((foreground, monitor, fs, now)));
                fs
            }
        };
        if fullscreen {
            return None;
        }
        drag_strip(
            metrics.monitor,
            metrics.work,
            self.edge,
            self.thickness,
            metrics.scale,
        )
    }
}

pub(crate) fn create_hot_zone(
    edge: Edge,
    thickness_px: u32,
    callback: Box<dyn Fn() + Send>,
) -> Result<HotZoneInner> {
    let _dpi = DpiContext::physical()?;
    let instance = HINSTANCE(
        unsafe { GetModuleHandleW(None) }
            .map_err(os_error("GetModuleHandleW"))?
            .0,
    );
    register_class(instance)?;
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
            CLASS_NAME,
            CLASS_NAME,
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(instance),
            None,
        )
    }
    .map_err(os_error("CreateWindowExW(hot zone)"))?;
    let window = StripWindow {
        hwnd,
        position: Box::new(Position {
            edge,
            thickness: thickness_px,
            shown: Cell::new(None),
            below: Cell::new(HWND_TOPMOST),
            placed_below: Cell::new(HWND_TOPMOST),
            interval_ms: Cell::new(0),
            capture_hook: Cell::new(None),
            cached_monitor: Cell::new(None),
            cached_fullscreen: Cell::new(None),
        }),
    };
    unsafe { SetLayeredWindowAttributes(hwnd, COLORREF(0), 1, LWA_ALPHA) }
        .map_err(os_error("SetLayeredWindowAttributes(hot zone)"))?;
    let target = register_hot_zone(
        hwnd,
        Box::new(move |point| {
            // Recheck at entry in case the fullscreen window or monitor changed before the timer ran.
            let cursor = POINT {
                x: point.x,
                y: point.y,
            };
            let monitor = unsafe { MonitorFromPoint(cursor, MONITOR_DEFAULTTONULL) };
            let accepted =
                strip_on(monitor, edge, thickness_px).is_some_and(|rect| rect.contains(point));
            if trace_enabled() {
                eprintln!("Shelf hot-zone DragEnter at {point:?}: accepted={accepted}");
            }
            if accepted {
                callback();
            }
        }),
    )?;
    let ptr = std::ptr::from_ref(window.position.as_ref()) as isize;
    unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr) };
    if unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } != ptr {
        return Err(last_error("SetWindowLongPtrW(hot zone)"));
    }
    let held = window.position.refresh(hwnd)?;
    let interval = refresh_interval(held);
    window.position.interval_ms.set(interval);
    if unsafe { SetTimer(Some(hwnd), REFRESH_TIMER, interval, None) } == 0 {
        return Err(last_error("SetTimer(hot zone)"));
    }
    window.position.watch_captures(hwnd, !held);
    Ok(HotZoneInner {
        _target: target,
        window,
    })
}

fn register_class(instance: HINSTANCE) -> Result<()> {
    static REGISTERED: OnceLock<std::result::Result<(), u32>> = OnceLock::new();
    let result = REGISTERED.get_or_init(|| unsafe {
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            return Err(windows::Win32::Foundation::GetLastError().0);
        }
        Ok(())
    });
    result.map_err(|code| PlatformError::Os {
        op: "RegisterClassW(hot zone)",
        code: i64::from(code),
    })
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_TIMER && wp.0 == REFRESH_TIMER {
        return ffi(
            || LRESULT(0),
            || {
                if let Some(position) = position(hwnd) {
                    position.tick(hwnd);
                    // Switch the hook here, not inside its own callback.
                    position.watch_captures(hwnd, position.interval_ms.get() == IDLE_MS);
                }
                LRESULT(0)
            },
        );
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

/// Some window captured the mouse: a click or a drag is starting, so refresh at once.
unsafe extern "system" fn capture_started(
    hook: HWINEVENTHOOK,
    _event: u32,
    _hwnd: HWND,
    _object: i32,
    _child: i32,
    _thread: u32,
    _time: u32,
) {
    ffi(
        || (),
        || {
            let strip = CAPTURE_HOOKS
                .with_borrow(|hooks| hooks.iter().find(|(h, _)| *h == hook).map(|&(_, w)| w));
            if let Some((hwnd, position)) = strip.and_then(|hwnd| Some((hwnd, position(hwnd)?))) {
                crate::input_trace::mark("mouse-capture", hwnd.0 as usize);
                position.tick(hwnd);
            }
        },
    );
}

/// The strip state behind `hwnd`. The guard owns this allocation and clears GWLP_USERDATA
/// before destroying it, on this same thread.
fn position<'a>(hwnd: HWND) -> Option<&'a Position> {
    unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Position).as_ref() }
}

fn trace_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("CLOUDWIND_SHELF_DRAG_TRACE").is_some())
}

/// The drag strip on `monitor` for a shelf on `edge`: against the effective work area, so a
/// taskbar on that edge (docked or auto-hide) keeps its own drag targets. `None` without a
/// monitor or while a fullscreen window covers it.
fn strip_on(monitor: HMONITOR, edge: Edge, thickness_px: u32) -> Option<Rect> {
    if monitor.is_invalid() {
        return None;
    }
    let metrics = super::monitor_metrics(monitor.0).ok()?;
    if fullscreen_on(monitor, metrics.monitor) {
        return None;
    }
    drag_strip(
        metrics.monitor,
        metrics.work,
        edge,
        thickness_px,
        metrics.scale,
    )
}

fn fullscreen_on(monitor: HMONITOR, bounds: Rect) -> bool {
    let foreground = unsafe { GetForegroundWindow() };
    if foreground.is_invalid()
        || unsafe {
            foreground == GetDesktopWindow()
                || foreground == GetShellWindow()
                || IsIconic(foreground).as_bool()
                || MonitorFromWindow(foreground, MONITOR_DEFAULTTONULL) != monitor
        }
    {
        return false;
    }
    let exclusive = unsafe { SHQueryUserNotificationState() }
        .is_ok_and(|state| state == QUNS_RUNNING_D3D_FULL_SCREEN);
    let mut frame = RECT::default();
    let frame_result = unsafe {
        DwmGetWindowAttribute(
            foreground,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            std::ptr::from_mut(&mut frame).cast(),
            size_of::<RECT>() as u32,
        )
    };
    if frame_result.is_err() && unsafe { GetWindowRect(foreground, &mut frame) }.is_err() {
        return exclusive;
    }
    foreground_is_fullscreen(
        bounds,
        rect(frame),
        unsafe { IsZoomed(foreground) }.as_bool(),
        exclusive,
    )
}

fn rect(raw: RECT) -> Rect {
    Rect::new(
        raw.left,
        raw.top,
        u32::try_from(i64::from(raw.right) - i64::from(raw.left)).unwrap_or(0),
        u32::try_from(i64::from(raw.bottom) - i64::from(raw.top)).unwrap_or(0),
    )
}

struct DpiContext(DPI_AWARENESS_CONTEXT);

impl DpiContext {
    fn physical() -> Result<Self> {
        let old =
            unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        if old.is_invalid() {
            return Err(last_error("SetThreadDpiAwarenessContext"));
        }
        Ok(Self(old))
    }
}

impl Drop for DpiContext {
    fn drop(&mut self) {
        unsafe { SetThreadDpiAwarenessContext(self.0) };
    }
}

#[cfg(test)]
thread_local! {
    static TICKS: Cell<usize> = const { Cell::new(0) };
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use windows::Win32::UI::{
        Input::KeyboardAndMouse::{ReleaseCapture, SetCapture},
        WindowsAndMessaging::{DispatchMessageW, PeekMessageW, MSG, PM_REMOVE},
    };

    use super::*;

    // While a button is held the strip must follow the cursor's monitor within ~50 ms; idle
    // polling must stay cheap.
    const _: () = assert!(HELD_MS <= 50 && IDLE_MS >= 250);

    #[test]
    fn polls_fast_only_while_a_button_is_held() {
        assert_eq!(refresh_interval(true), HELD_MS);
        assert_eq!(refresh_interval(false), IDLE_MS);
    }

    fn pump_until(deadline: Instant, done: impl Fn() -> bool) -> bool {
        while Instant::now() < deadline {
            let mut msg = MSG::default();
            while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                unsafe { DispatchMessageW(&msg) };
            }
            if done() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        done()
    }

    fn button_held() -> bool {
        [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON]
            .into_iter()
            .any(|key| unsafe { GetAsyncKeyState(i32::from(key.0)) } < 0)
    }

    #[test]
    fn mouse_capture_refreshes_the_strip_without_waiting_for_the_idle_timer() {
        if button_held() {
            eprintln!("skipped: a mouse button is held on this desktop");
            return;
        }
        let zone = create_hot_zone(Edge::Top, 16, Box::new(|| {})).expect("hot zone");
        let hwnd = zone.window.hwnd;
        let position = &zone.window.position;
        // No button is held, so the timer is on the slow interval and the hook is installed.
        assert_eq!(position.interval_ms.get(), IDLE_MS);
        assert!(
            position.capture_hook.get().is_some(),
            "capture hook installed"
        );

        // The hook goes away while a button is held (fast polling) and comes back when idle.
        position.watch_captures(hwnd, false);
        assert!(position.capture_hook.get().is_none());
        assert!(CAPTURE_HOOKS.with_borrow(Vec::is_empty));
        position.watch_captures(hwnd, true);
        position.watch_captures(hwnd, true);
        assert_eq!(CAPTURE_HOOKS.with_borrow(Vec::len), 1);

        let start = Instant::now();
        let before = TICKS.with(Cell::get);
        unsafe {
            SetCapture(hwnd);
            let _ = ReleaseCapture();
        }
        let refreshed = pump_until(start + Duration::from_millis(250), || {
            TICKS.with(Cell::get) > before
        });
        assert!(
            refreshed,
            "EVENT_SYSTEM_CAPTURESTART did not refresh the strip"
        );
        assert!(start.elapsed() < Duration::from_millis(IDLE_MS.into()));

        drop(zone);
        assert!(
            CAPTURE_HOOKS.with_borrow(Vec::is_empty),
            "hook removed on drop"
        );
    }
}

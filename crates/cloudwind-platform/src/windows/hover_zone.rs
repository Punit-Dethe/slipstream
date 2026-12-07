//! Windows edge hover trigger (the center of the shelf's edge) and hover auto-close monitor.
//!
//! Uses a single lightweight background thread with adaptive `GetPhysicalCursorPos` polling:
//! - Idle far from the top edge: 150 ms (~6.6 wakes/s, 1 syscall/wake, ~0% CPU).
//! - Moving far from the top edge: 80 ms (~12.5 wakes/s).
//! - Inside the top 120-logical-px approach zone, dwelling, or tracking an open hover shelf:
//!   16 ms (~60 Hz) for crisp dwell latency and smooth auto-close timing.
//!
//! No window is created at the screen edge, so top-edge clicks are 100% click-through and cannot
//! interfere with maximized browser tabs or Aero Snap. Fullscreen and workstation-lock checks run
//! only when the pointer is actually in the top-center activation band.

use std::{
    mem::size_of,
    sync::{Arc, Condvar, Mutex},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use windows_sys::Win32::{
    Foundation::{HWND, POINT, RECT},
    Graphics::{
        Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS},
        Gdi::{
            GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, HMONITOR, MONITORINFO,
            MONITOR_DEFAULTTONULL,
        },
    },
    UI::{
        HiDpi::{
            GetDpiForMonitor, SetThreadDpiAwarenessContext,
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, MDT_EFFECTIVE_DPI,
        },
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON, VK_XBUTTON1, VK_XBUTTON2,
        },
        Shell::{
            SHQueryUserNotificationState, QUNS_BUSY, QUNS_NOT_PRESENT, QUNS_PRESENTATION_MODE,
            QUNS_RUNNING_D3D_FULL_SCREEN,
        },
        WindowsAndMessaging::{
            GetDesktopWindow, GetForegroundWindow, GetPhysicalCursorPos, GetShellWindow,
            GetWindowRect, IsIconic, IsWindowVisible, IsZoomed,
        },
    },
};

use crate::{
    hover::{
        cap_poll_at_deadline, choose_poll_interval, hover_activation_band_on,
        hover_approach_band_on, hover_deadline, hover_exit_band_on, should_suppress_hover,
        AutoCloseAction, AutoCloseSample, AutoCloseState, HoverAction, HoverAutoCloseMachine,
        HoverSample, HoverState, HoverTriggerMachine, SuppressContext, POLL_IDLE_FAR,
    },
    anchored_rect, Edge, HoverZoneConfig, HoverZoneHost, Point, Rect, Result, Size,
};

const MONITOR_CACHE_TTL: Duration = Duration::from_secs(15);
const MOUSE_BUTTONS: [u16; 5] = [
    VK_LBUTTON,
    VK_RBUTTON,
    VK_MBUTTON,
    VK_XBUTTON1,
    VK_XBUTTON2,
];

struct SharedControl {
    stop: bool,
    open_delay: Duration,
    close_delay: Duration,
}

pub(crate) struct HoverZoneInner {
    control: Arc<(Mutex<SharedControl>, Condvar)>,
    worker: Option<JoinHandle<()>>,
}

impl HoverZoneInner {
    pub(crate) fn set_open_delay(&self, delay: Duration) {
        let (lock, cvar) = &*self.control;
        if let Ok(mut ctrl) = lock.lock() {
            if ctrl.open_delay != delay {
                ctrl.open_delay = delay;
                cvar.notify_one();
            }
        }
    }
}

impl Drop for HoverZoneInner {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.control;
        if let Ok(mut ctrl) = lock.lock() {
            ctrl.stop = true;
            cvar.notify_one();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

pub(crate) fn create_hover_zone(
    config: HoverZoneConfig,
    host: Arc<dyn HoverZoneHost>,
) -> Result<HoverZoneInner> {
    let control = Arc::new((
        Mutex::new(SharedControl {
            stop: false,
            open_delay: config.open_delay,
            close_delay: config.close_delay,
        }),
        Condvar::new(),
    ));
    let worker_ctrl = control.clone();
    let worker = thread::Builder::new()
        .name("shelf-hover-zone".into())
        .stack_size(128 * 1024)
        .spawn(move || run_loop(config, host, worker_ctrl))?;
    Ok(HoverZoneInner {
        control,
        worker: Some(worker),
    })
}

#[derive(Clone, Copy)]
struct CachedMonitor {
    handle: HMONITOR,
    bounds: Rect,
    /// Effective work area (taskbars excluded, auto-hide included).
    work: Rect,
    scale: f32,
    refreshed_at: Duration,
    epoch: u64,
}

fn run_loop(
    config: HoverZoneConfig,
    host: Arc<dyn HoverZoneHost>,
    control: Arc<(Mutex<SharedControl>, Condvar)>,
) {
    unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let started = Instant::now();
    let mut trigger = HoverTriggerMachine::new(config.band);
    let mut auto_close = HoverAutoCloseMachine::new(config.band.close_margin_logical);
    let mut cached_monitor: Option<CachedMonitor> = None;
    let mut last_cursor: Option<Point> = None;
    let mut last_cursor_move = Duration::ZERO;

    loop {
        let (stop, open_delay, close_delay) = {
            let guard = control.0.lock().unwrap_or_else(|e| e.into_inner());
            (guard.stop, guard.open_delay, guard.close_delay)
        };
        if stop {
            break;
        }

        let now = started.elapsed();
        let window_state = host.window_state();

        let Some(cursor) = physical_cursor_pos() else {
            // GetPhysicalCursorPos fails on the lock screen / secure desktop (UAC).
            trigger.reset();
            wait_or_stop(&control, POLL_IDLE_FAR);
            continue;
        };

        if last_cursor != Some(cursor) {
            last_cursor = Some(cursor);
            last_cursor_move = now;
        }

        let monitor = resolve_monitor(cursor, now, &mut cached_monitor);

        // Auto-close tracking for hover-opened sessions.
        let hover_open = window_state.visible && window_state.opened_by_hover;
        if hover_open {
            let (shelf_rect, shelf_monitor, shelf_scale) = window_state
                .hwnd
                .map(|raw| {
                    shelf_bounds_and_monitor(
                        raw as HWND,
                        window_state.notch_size,
                        window_state.edge,
                        cached_monitor,
                    )
                })
                .unwrap_or((None, None, monitor.map_or(1.0, |m| m.scale)));
            if auto_close.step(
                AutoCloseSample {
                    cursor,
                    shelf_visible: true,
                    opened_by_hover: true,
                    engaged: window_state.engaged,
                    shelf_rect,
                    monitor_rect: shelf_monitor,
                    edge: window_state.edge,
                    scale: shelf_scale,
                },
                now,
                close_delay,
            ) == AutoCloseAction::Close
            {
                crate::input_trace::mark("hover-close", 0);
                host.on_hover_close();
            }
        } else {
            auto_close.step(
                AutoCloseSample {
                    cursor,
                    shelf_visible: false,
                    opened_by_hover: false,
                    engaged: false,
                    shelf_rect: None,
                    monitor_rect: None,
                    edge: window_state.edge,
                    scale: 1.0,
                },
                now,
                close_delay,
            );
        }

        // Edge-center hover trigger tracking.
        let edge = window_state.edge;
        let mut in_approach = false;
        let mut suppressed = false;
        if let Some(mon) = monitor {
            let approach = hover_approach_band_on(mon.bounds, mon.work, edge, mon.scale, config.band);
            let band = hover_activation_band_on(mon.bounds, mon.work, edge, mon.scale, config.band);
            let exit = hover_exit_band_on(mon.bounds, mon.work, edge, mon.scale, config.band);
            in_approach = approach.contains(cursor);
            let in_band = band.contains(cursor);
            let in_exit = exit.contains(cursor);
            let was_dwelling = trigger.is_dwelling();

            if window_state.visible {
                trigger.step(
                    HoverSample {
                        cursor,
                        monitor: mon.bounds,
                        work: mon.work,
                        edge,
                        scale: mon.scale,
                        button_active: false,
                        suppressed: false,
                        shelf_visible: true,
                    },
                    now,
                    open_delay,
                );
            } else if in_band || in_exit || was_dwelling {
                // Only pay for button + fullscreen/lock checks when pointer is at the top center.
                let button_active = if was_dwelling {
                    any_mouse_button_down_or_clicked()
                } else {
                    any_mouse_button_currently_down()
                };
                suppressed = !button_active && (in_band || was_dwelling)
                    && query_suppression(mon.handle, mon.bounds);
                if let HoverAction::Trigger { point } = trigger.step(
                    HoverSample {
                        cursor,
                        monitor: mon.bounds,
                        work: mon.work,
                        edge,
                        scale: mon.scale,
                        button_active,
                        suppressed,
                        shelf_visible: false,
                    },
                    now,
                    open_delay,
                ) {
                    crate::input_trace::mark("hover-open", 0);
                    host.on_hover_open(point);
                }
            } else if trigger.state() != HoverState::Idle {
                // Pointer cleanly exited the hysteresis band: re-arm without extra syscalls.
                trigger.step(
                    HoverSample {
                        cursor,
                        monitor: mon.bounds,
                        work: mon.work,
                        edge,
                        scale: mon.scale,
                        button_active: false,
                        suppressed: false,
                        shelf_visible: false,
                    },
                    now,
                    open_delay,
                );
            }
        }

        let sleep_for = choose_poll_interval(
            in_approach || trigger.is_dwelling(),
            hover_open,
            suppressed,
            last_cursor_move,
            now,
        );
        match (trigger.state(), auto_close.state()) {
            (HoverState::Dwelling { entered_at, .. }, _) if entered_at == now => {
                crate::input_trace::mark("hover-entry-sampled", 0);
            }
            (HoverState::Dwelling { .. }, _) => {}
            (_, AutoCloseState::Leaving { left_at }) if left_at == now => {
                crate::input_trace::mark("hover-exit-sampled", 0);
            }
            _ => {}
        }
        // Still sample movement and clicks throughout the dwell. End the last wait at
        // the deadline so it cannot add another full poll interval.
        let deadline = hover_deadline(trigger.state(), auto_close.state(), open_delay, close_delay);
        let sleep_for = cap_poll_at_deadline(sleep_for, deadline, started.elapsed());
        wait_or_stop(&control, sleep_for);
    }
}

fn wait_or_stop(control: &(Mutex<SharedControl>, Condvar), duration: Duration) {
    let (lock, cvar) = control;
    let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    if !guard.stop {
        let _ = cvar.wait_timeout(guard, duration);
    }
}

fn physical_cursor_pos() -> Option<Point> {
    let mut pt = POINT::default();
    if unsafe { GetPhysicalCursorPos(&mut pt) } == 0 {
        return None;
    }
    Some(Point { x: pt.x, y: pt.y })
}

fn resolve_monitor(
    cursor: Point,
    now: Duration,
    cache: &mut Option<CachedMonitor>,
) -> Option<CachedMonitor> {
    let epoch = super::display_epoch();
    if let Some(cached) = *cache {
        if cached.epoch == epoch
            && cached.bounds.contains(cursor)
            && now.saturating_sub(cached.refreshed_at) < MONITOR_CACHE_TTL
        {
            return Some(cached);
        }
    }
    let handle = unsafe {
        MonitorFromPoint(
            POINT {
                x: cursor.x,
                y: cursor.y,
            },
            MONITOR_DEFAULTTONULL,
        )
    };
    if handle.is_null() {
        return None;
    }
    let metrics = super::monitor_metrics(handle).ok()?;
    let entry = CachedMonitor {
        handle,
        bounds: metrics.monitor,
        work: metrics.work,
        scale: metrics.scale,
        refreshed_at: now,
        epoch,
    };
    *cache = Some(entry);
    Some(entry)
}

fn monitor_info(handle: HMONITOR) -> Option<(Rect, f32)> {
    if handle.is_null() {
        return None;
    }
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(handle, &mut info) } == 0 {
        return None;
    }
    let mut x_dpi = 0u32;
    let mut y_dpi = 0u32;
    let scale = if unsafe { GetDpiForMonitor(handle, MDT_EFFECTIVE_DPI, &mut x_dpi, &mut y_dpi) }
        >= 0
        && x_dpi > 0
    {
        x_dpi as f32 / 96.0
    } else {
        1.0
    };
    Some((rect_from_win32(info.rcMonitor), scale))
}

fn shelf_bounds_and_monitor(
    hwnd: HWND,
    notch_size: Option<Size>,
    edge: Edge,
    cached_cursor_monitor: Option<CachedMonitor>,
) -> (Option<Rect>, Option<Rect>, f32) {
    if hwnd.is_null() || unsafe { IsWindowVisible(hwnd) } == 0 {
        return (None, None, cached_cursor_monitor.map_or(1.0, |m| m.scale));
    }
    let shelf_rect = extended_or_window_rect(hwnd)
        .map(|canvas| notch_size.map_or(canvas, |size| anchored_rect(canvas, size, edge)));
    let hmon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL) };
    if let Some(cached) = cached_cursor_monitor {
        if cached.handle == hmon {
            return (shelf_rect, Some(cached.bounds), cached.scale);
        }
    }
    if let Some((bounds, scale)) = monitor_info(hmon) {
        (shelf_rect, Some(bounds), scale)
    } else {
        (shelf_rect, None, cached_cursor_monitor.map_or(1.0, |m| m.scale))
    }
}

fn extended_or_window_rect(hwnd: HWND) -> Option<Rect> {
    let mut raw = RECT::default();
    let dwm = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS as u32,
            std::ptr::from_mut(&mut raw).cast(),
            size_of::<RECT>() as u32,
        )
    };
    if dwm >= 0 {
        return Some(rect_from_win32(raw));
    }
    if unsafe { GetWindowRect(hwnd, &mut raw) } != 0 {
        return Some(rect_from_win32(raw));
    }
    None
}

/// Checks whether any mouse button is currently down (bit 15). Also primes/clears the per-call
/// "pressed since last call" bit (bit 0) before entering dwell.
fn any_mouse_button_currently_down() -> bool {
    let mut down = false;
    for vk in MOUSE_BUTTONS {
        if unsafe { GetAsyncKeyState(i32::from(vk)) } < 0 {
            down = true;
        }
    }
    down
}

/// While dwelling, treat either a currently-held button (bit 15) OR a brief click between ticks
/// (bit 0) as button activity so quick tab clicks at y=0 cancel the dwell.
fn any_mouse_button_down_or_clicked() -> bool {
    let mut active = false;
    for vk in MOUSE_BUTTONS {
        let state = unsafe { GetAsyncKeyState(i32::from(vk)) };
        if (state as u16) & 0x8001 != 0 {
            active = true;
        }
    }
    active
}

fn query_suppression(monitor: HMONITOR, monitor_rect: Rect) -> bool {
    let mut state = 0;
    let quns_ok = unsafe { SHQueryUserNotificationState(&mut state) } >= 0;
    let workstation_locked = quns_ok && state == QUNS_NOT_PRESENT;
    let exclusive_fullscreen =
        quns_ok && matches!(state, QUNS_RUNNING_D3D_FULL_SCREEN | QUNS_PRESENTATION_MODE);
    let shell_busy_fullscreen = quns_ok && state == QUNS_BUSY;

    let fg = unsafe { GetForegroundWindow() };
    let foreground_is_desktop_or_shell =
        fg.is_null() || unsafe { fg == GetDesktopWindow() || fg == GetShellWindow() };
    let foreground_minimized = !fg.is_null() && unsafe { IsIconic(fg) } != 0;
    let foreground_on_same_monitor =
        !fg.is_null() && unsafe { MonitorFromWindow(fg, MONITOR_DEFAULTTONULL) } == monitor;
    let foreground_maximized = !fg.is_null() && unsafe { IsZoomed(fg) } != 0;
    let foreground_rect = if !fg.is_null()
        && foreground_on_same_monitor
        && !foreground_is_desktop_or_shell
        && !foreground_minimized
    {
        extended_or_window_rect(fg)
    } else {
        None
    };

    should_suppress_hover(SuppressContext {
        workstation_locked,
        exclusive_fullscreen,
        shell_busy_fullscreen,
        foreground_on_same_monitor,
        foreground_rect,
        monitor_rect,
        foreground_maximized,
        foreground_is_desktop_or_shell,
        foreground_minimized,
    })
}

fn rect_from_win32(raw: RECT) -> Rect {
    Rect::new(
        raw.left,
        raw.top,
        u32::try_from(i64::from(raw.right) - i64::from(raw.left)).unwrap_or(0),
        u32::try_from(i64::from(raw.bottom) - i64::from(raw.top)).unwrap_or(0),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    };
    use windows_sys::Win32::{
        Foundation::FILETIME,
        System::Threading::{GetCurrentProcess, GetProcessTimes},
        UI::WindowsAndMessaging::SetCursorPos,
    };

    use crate::HoverWindowState;

    struct TestHost {
        polls: AtomicUsize,
        visible: AtomicBool,
        opened_by_hover: AtomicBool,
        engaged: AtomicBool,
        open_tx: Mutex<mpsc::Sender<Point>>,
        close_tx: Mutex<mpsc::Sender<()>>,
    }

    impl HoverZoneHost for TestHost {
        fn window_state(&self) -> HoverWindowState {
            self.polls.fetch_add(1, Ordering::Relaxed);
            HoverWindowState {
                visible: self.visible.load(Ordering::Relaxed),
                opened_by_hover: self.opened_by_hover.load(Ordering::Relaxed),
                engaged: self.engaged.load(Ordering::Relaxed),
                hwnd: None,
                notch_size: None,
                edge: Edge::Top,
            }
        }

        fn on_hover_open(&self, point: Point) {
            let _ = self.open_tx.lock().unwrap().send(point);
        }

        fn on_hover_close(&self) {
            let _ = self.close_tx.lock().unwrap().send(());
        }
    }

    fn filetime_to_100ns(ft: FILETIME) -> u64 {
        ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
    }

    fn process_cpu_100ns() -> u64 {
        let mut creation = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut exit = creation;
        let mut kernel = creation;
        let mut user = creation;
        let ok = unsafe {
            GetProcessTimes(
                GetCurrentProcess(),
                &mut creation,
                &mut exit,
                &mut kernel,
                &mut user,
            )
        };
        assert_ne!(ok, 0);
        filetime_to_100ns(kernel) + filetime_to_100ns(user)
    }

    #[test]
    #[ignore = "samples real Windows process CPU and hover-zone wakeups over 5 seconds"]
    fn live_hover_zone_idle_cost() {
        let (open_tx, _open_rx) = mpsc::channel();
        let (close_tx, _close_rx) = mpsc::channel();
        let host = Arc::new(TestHost {
            polls: AtomicUsize::new(0),
            visible: AtomicBool::new(false),
            opened_by_hover: AtomicBool::new(false),
            engaged: AtomicBool::new(false),
            open_tx: Mutex::new(open_tx),
            close_tx: Mutex::new(close_tx),
        });
        let cursor_ok = physical_cursor_pos().is_some();
        let zone = create_hover_zone(HoverZoneConfig::default(), host.clone())
            .expect("hover zone started");

        // Wait past idle backoff (2s), then sample 3s of steady-state polling and CPU time.
        thread::sleep(Duration::from_millis(2300));
        let polls_before = host.polls.load(Ordering::Relaxed);
        let cpu_before = process_cpu_100ns();
        let wall_before = Instant::now();
        thread::sleep(Duration::from_secs(3));
        let wall_elapsed = wall_before.elapsed();
        let polls_idle = host.polls.load(Ordering::Relaxed) - polls_before;
        let cpu_delta_100ns = process_cpu_100ns().saturating_sub(cpu_before);
        let wakeups_per_sec = polls_idle as f64 / wall_elapsed.as_secs_f64();
        let cpu_pct = (cpu_delta_100ns as f64 / 10_000_000.0) / wall_elapsed.as_secs_f64() * 100.0;
        eprintln!(
            "HOVER_IDLE_METRIC cursor_accessible={cursor_ok} wakeups_per_sec={wakeups_per_sec:.2} polls={polls_idle} cpu_pct={cpu_pct:.4}%"
        );
        assert!(
            wakeups_per_sec < 12.0,
            "expected idle backoff < 12 wakes/s, got {wakeups_per_sec:.2}"
        );
        zone.set_open_delay(Duration::from_millis(250));
        drop(zone);
    }

    #[test]
    #[ignore = "moves the live Windows cursor on an unlocked desktop to verify fast-pass and dwell"]
    fn live_hover_zone_cursor_dwell_and_fast_pass() {
        let original = physical_cursor_pos().expect(
            "interactive desktop cursor unavailable (workstation appears locked or on secure desktop)",
        );
        let monitor = resolve_monitor(original, Duration::ZERO, &mut None).expect("monitor");
        let center_x = monitor.bounds.x + (monitor.bounds.width as i32) / 2;
        let mid_y = monitor.bounds.y + (monitor.bounds.height as i32) / 2;

        // Place pointer far from top edge before starting.
        unsafe { SetCursorPos(center_x, mid_y) };
        thread::sleep(Duration::from_millis(50));

        let (open_tx, open_rx) = mpsc::channel();
        let (close_tx, _close_rx) = mpsc::channel();
        let host = Arc::new(TestHost {
            polls: AtomicUsize::new(0),
            visible: AtomicBool::new(false),
            opened_by_hover: AtomicBool::new(false),
            engaged: AtomicBool::new(false),
            open_tx: Mutex::new(open_tx),
            close_tx: Mutex::new(close_tx),
        });
        let zone = create_hover_zone(
            HoverZoneConfig {
                open_delay: Duration::from_millis(180),
                ..HoverZoneConfig::default()
            },
            host.clone(),
        )
        .expect("hover zone started");

        // Fast pass at top center (< 180ms) must NOT trigger.
        unsafe { SetCursorPos(center_x, monitor.bounds.y) };
        thread::sleep(Duration::from_millis(70));
        unsafe { SetCursorPos(center_x, mid_y) };
        assert!(
            open_rx.recv_timeout(Duration::from_millis(200)).is_err(),
            "fast pass should not trigger hover open"
        );

        // Deliberate dwell at top center (>= 180ms) MUST trigger.
        let dwell_start = Instant::now();
        unsafe { SetCursorPos(center_x, monitor.bounds.y) };
        let triggered = open_rx
            .recv_timeout(Duration::from_millis(700))
            .expect("deliberate top-center dwell should trigger");
        let latency_ms = dwell_start.elapsed().as_millis();
        eprintln!("HOVER_TRIGGER_METRIC point={triggered:?} total_ms={latency_ms}");
        assert_eq!(triggered.y, monitor.bounds.y);

        drop(zone);
        unsafe { SetCursorPos(original.x, original.y) };
    }
}

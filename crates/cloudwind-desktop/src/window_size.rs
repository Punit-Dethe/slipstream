//! How large the window opens: modest, and never more than a good part of a small screen.

use std::cell::{Cell, RefCell};

use cloudwind_platform::{clamp_window_size_logical, Size};
use slint::{
    winit_030::{winit, CustomApplicationHandler, EventResult, WinitWindowAccessor},
    ComponentHandle, LogicalSize, PhysicalPosition, PhysicalSize, Weak,
};
use winit::{event_loop::ActiveEventLoop, monitor::MonitorHandle};

use crate::{welcome, MainWindow};

/// The usual size, the smallest one, and how much of the screen it may take.
fn wishes(setup: bool) -> (Size, Size, f32) {
    let size = |width, height| Size { width, height };
    if setup {
        (size(460, 700), size(400, 440), 0.94)
    } else {
        (size(960, 640), size(720, 500), 0.85)
    }
}

/// The size on a screen with `work` left beside the taskbar, and the smallest it may get there.
fn fitting(setup: bool, work: Size) -> (Size, Size) {
    let (usual, least, share) = wishes(setup);
    let part = |usual: u32, least: u32, work: u32| usual.min(((work as f32 * share) as u32).max(least));
    let size = Size {
        width: part(usual.width, least.width, work.width),
        height: part(usual.height, least.height, work.height),
    };
    // The smallest size must fit too, or the window reaches past the screen (1280x720 at 200 %).
    let smallest = Size { width: least.width.min(work.width), height: least.height.min(work.height) };
    (clamp_window_size_logical(size, least, work), smallest)
}

thread_local! {
    static SETUP: Cell<Option<bool>> = const { Cell::new(None) };
    static FIRST: RefCell<Option<Weak<MainWindow>>> = const { RefCell::new(None) };
    static NORMAL: Cell<Option<Bounds>> = const { Cell::new(None) };
    static BEFORE: Cell<Option<(Option<Bounds>, bool)>> = const { Cell::new(None) };
    #[cfg(target_os = "linux")]
    static LAST_RESIZE: Cell<Option<PhysicalSize>> = const { Cell::new(None) };
}

#[derive(Clone, Copy)]
struct Bounds {
    size: PhysicalSize,
    position: Option<PhysicalPosition>,
}

fn set_least(window: &MainWindow, least: Size) {
    window.set_least_width(least.width as f32);
    window.set_least_height(least.height as f32);
}

/// Before the window is there.
pub fn first(window: &MainWindow, page: &str) {
    let setup = page == welcome::PAGE;
    let (usual, least, _) = wishes(setup);
    window.set_start_width(usual.width as f32);
    window.set_start_height(usual.height as f32);
    set_least(window, least);
    SETUP.set(Some(setup));
    FIRST.replace(Some(window.as_weak()));
}

/// Slint creates its native window after this callback. Set its first size and position here.
pub struct Startup;

impl CustomApplicationHandler for Startup {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) -> EventResult {
        if let Some(window) = FIRST.take().and_then(|weak| weak.upgrade()) {
            if let Some(monitor) = start_monitor(event_loop) {
                let setup = SETUP.get() == Some(true);
                apply(&window, setup, &monitor, setup, None);
            }
        }
        EventResult::Propagate
    }
}

pub fn remember_normal(window: &MainWindow) {
    if SETUP.get() != Some(false) {
        return;
    }
    window.window().with_winit_window(|native| {
        let size = native.inner_size();
        if !native.is_maximized() && native.is_minimized() != Some(true)
            && size.width > 0 && size.height > 0 {
            NORMAL.set(Some(Bounds {
                size: PhysicalSize::new(size.width, size.height),
                position: native.outer_position().ok().map(|p| PhysicalPosition::new(p.x, p.y)),
            }));
        }
    });
}

/// Shrink the existing window for setup and restore its previous bounds on leaving.
pub fn page_shown(window: &MainWindow, page: &str) {
    let setup = page == welcome::PAGE;
    if SETUP.get().is_none_or(|was| was == setup) {
        return;
    }
    let native = window.window();
    let screen = native.with_winit_window(screen).flatten();
    if setup {
        remember_normal(window);
        let maximized = native.with_winit_window(|w| w.is_maximized()).unwrap_or_default();
        BEFORE.set(Some((NORMAL.get(), maximized)));
    }
    SETUP.set(Some(setup));
    #[cfg(target_os = "linux")]
    LAST_RESIZE.set(None);
    native.set_minimized(false);
    native.set_maximized(false);
    let (before, maximized) = if setup { (None, false) } else { BEFORE.take().unwrap_or_default() };
    if let Some(monitor) = screen {
        apply(window, setup, &monitor, true, before);
    } else {
        let (size, least, _) = wishes(setup);
        set_least(window, least);
        if let Some(before) = before {
            native.set_size(before.size);
        } else {
            native.set_size(LogicalSize::new(size.width as f32, size.height as f32));
        }
    }
    native.set_maximized(maximized);
    window.global::<crate::TitleBarState>().set_maximized(maximized);
    if cfg!(unix) {
        native.with_winit_window(|w| {
            use winit::window::Theme;
            w.set_theme(Some(if setup { Theme::Light } else { Theme::Dark }));
        });
    }
}

#[cfg(target_os = "linux")]
pub fn last_resize() -> Option<PhysicalSize> {
    LAST_RESIZE.get()
}

fn apply(window: &MainWindow, setup: bool, monitor: &MonitorHandle, centre: bool, before: Option<Bounds>) {
    let scale = std::env::var("SLINT_SCALE_FACTOR").ok()
        .and_then(|value| value.parse::<f32>().ok())
        .filter(|scale| scale.is_finite() && *scale > 0.0)
        .unwrap_or(monitor.scale_factor() as f32);
    let (position, room) = work_area(monitor);
    let logical = |pixels: u32| (pixels as f32 / scale) as u32;
    let (size, least) = fitting(setup, Size { width: logical(room.width), height: logical(room.height) });
    let mut size = before.map_or_else(
        || LogicalSize::new(size.width as f32, size.height as f32).to_physical(scale),
        |bounds| bounds.size,
    );
    size.width = size.width.min(room.width);
    size.height = size.height.min(room.height);
    set_least(window, least);
    #[cfg(target_os = "macos")]
    window.window().set_size(size.to_logical(scale));
    #[cfg(not(target_os = "macos"))]
    window.window().set_size(size);
    #[cfg(target_os = "linux")]
    LAST_RESIZE.set(Some(size));
    let middle = centred(position, room, size);
    let position = before.and_then(|b| b.position).filter(|p| {
        i64::from(p.x) >= i64::from(position.x) && i64::from(p.y) >= i64::from(position.y)
            && i64::from(p.x) + i64::from(size.width) <= i64::from(position.x) + i64::from(room.width)
            && i64::from(p.y) + i64::from(size.height) <= i64::from(position.y) + i64::from(room.height)
    }).or(centre.then_some(middle));
    if let Some(position) = position {
        #[cfg(target_os = "macos")]
        window.window().set_position(position.to_logical(scale));
        #[cfg(not(target_os = "macos"))]
        window.window().set_position(position);
    }
    if !setup {
        NORMAL.set(Some(Bounds { size, position }));
    }
}

fn centred(origin: PhysicalPosition, room: PhysicalSize, size: PhysicalSize) -> PhysicalPosition {
    PhysicalPosition::new(
        origin.x + (room.width.saturating_sub(size.width) / 2) as i32,
        origin.y + (room.height.saturating_sub(size.height) / 2) as i32,
    )
}

fn screen(window: &winit::window::Window) -> Option<MonitorHandle> {
    window
        .current_monitor()
        .or_else(|| window.primary_monitor())
        .or_else(|| window.available_monitors().next())
}

fn start_monitor(event_loop: &ActiveEventLoop) -> Option<MonitorHandle> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::{Foundation::POINT, UI::WindowsAndMessaging::GetCursorPos};
        let mut cursor = POINT { x: 0, y: 0 };
        if unsafe { GetCursorPos(&mut cursor) } != 0 {
            if let Some(monitor) = event_loop.available_monitors()
                .find(|monitor| contains_point(monitor, cursor.x, cursor.y)) {
                return Some(monitor);
            }
        }
    }
    #[cfg(target_os = "linux")]
    if !cloudwind_platform::linux::wayland_windows() {
        if let Ok(sample) = cloudwind_platform::linux::sample_pointer() {
            if let Some(monitor) = event_loop.available_monitors()
                .find(|monitor| contains_point(monitor, sample.point.x, sample.point.y)) {
                return Some(monitor);
            }
        }
    }
    #[cfg(target_os = "macos")]
    if let Some(main_thread) = objc2::MainThreadMarker::new() {
        use cloudwind_platform::macos;
        let pointer = macos::pointer();
        let logical_y = pointer.y - macos::primary_top(main_thread);
        if let Some(monitor) = event_loop.available_monitors().find(|monitor| {
            let scale = monitor.scale_factor();
            contains_point(monitor, (f64::from(pointer.x) * scale) as i32,
                           (f64::from(logical_y) * scale) as i32)
        }) {
            return Some(monitor);
        }
    }
    event_loop.primary_monitor().or_else(|| event_loop.available_monitors().next())
}

fn contains_point(monitor: &MonitorHandle, x: i32, y: i32) -> bool {
    let (p, s) = (monitor.position(), monitor.size());
    x >= p.x && y >= p.y && x < p.x + s.width as i32 && y < p.y + s.height as i32
}

fn work_area(monitor: &MonitorHandle) -> (PhysicalPosition, PhysicalSize) {
    let (p, s) = (monitor.position(), monitor.size());
    #[cfg(windows)]
    {
        use windows_sys::Win32::{
            Foundation::POINT,
            Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST},
        };
        let point = POINT { x: p.x + s.width as i32 / 2, y: p.y + s.height as i32 / 2 };
        let mut info = MONITORINFO::default();
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if unsafe { GetMonitorInfoW(MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST), &mut info) } != 0 {
            let r = info.rcWork;
            return (PhysicalPosition::new(r.left, r.top),
                    PhysicalSize::new((r.right - r.left) as u32, (r.bottom - r.top) as u32));
        }
    }
    #[cfg(target_os = "macos")]
    if let Some(main_thread) = objc2::MainThreadMarker::new() {
        use cloudwind_platform::{macos, Point};
        let scale = monitor.scale_factor();
        let top = macos::primary_top(main_thread);
        let center = Point {
            x: ((f64::from(p.x) + f64::from(s.width) / 2.0) / scale) as i32,
            y: ((f64::from(p.y) + f64::from(s.height) / 2.0) / scale) as i32 + top,
        };
        if let Some(screen) = macos::screen(main_thread, center) {
            let r = screen.work;
            let origin = slint::LogicalPosition::new(r.x as f32, (r.y - top) as f32);
            let room = LogicalSize::new(r.width as f32, r.height as f32);
            return (origin.to_physical(scale as f32), room.to_physical(scale as f32));
        }
    }
    #[cfg(target_os = "linux")]
    if !cloudwind_platform::linux::wayland_windows() {
        if let Ok(sample) = cloudwind_platform::linux::sample_pointer() {
            if contains_point(monitor, sample.point.x, sample.point.y) {
                let r = sample.work;
                return (PhysicalPosition::new(r.x, r.y), PhysicalSize::new(r.width, r.height));
            }
        }
    }
    let inset = (48.0 * monitor.scale_factor()) as u32;
    (PhysicalPosition::new(p.x, p.y), PhysicalSize::new(s.width, s.height.saturating_sub(inset).max(1)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opens(setup: bool, width: u32, height: u32) -> (u32, u32) {
        let (size, least) = fitting(setup, Size { width, height });
        assert!(size.width <= width && size.height <= height, "{size:?} reaches past {width}x{height}");
        assert!(least.width <= size.width && least.height <= size.height);
        (size.width, size.height)
    }

    #[test]
    fn it_opens_small_and_leaves_room_on_small_screens() {
        assert_eq!(opens(false, 1920, 1032), (960, 640));
        assert_eq!(opens(false, 2560, 1552), (960, 640));
        // A laptop with 1366x768, and one with 1920x1080 at 150 %.
        assert_eq!(opens(false, 1366, 720), (960, 612));
        assert_eq!(opens(false, 1280, 672), (960, 571));
        // 1280x720 at 200 %.
        opens(false, 640, 312);

        assert_eq!(opens(true, 1920, 1032), (460, 700));
        assert_eq!(opens(true, 1280, 672), (460, 631));
        opens(true, 640, 312);
        opens(true, 390, 280);
    }

    #[test]
    fn centres_in_the_chosen_screen_even_left_of_the_primary() {
        let position = centred(PhysicalPosition::new(-1440, 32), PhysicalSize::new(1440, 868),
                                PhysicalSize::new(460, 700));
        assert_eq!(position, PhysicalPosition::new(-950, 116));
    }
}

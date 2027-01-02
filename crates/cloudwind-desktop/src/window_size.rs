//! How large the window opens: modest, and never more than a good part of a small screen.
//! During the first setup the shelf itself is open, so the window leaves it its edge.

use std::{cell::{Cell, RefCell}, time::{Duration, Instant}};

use cloudwind_platform::{clamp_window_size_logical, Size};
use slint::{
    winit_030::{winit, CustomApplicationHandler, EventResult, WinitWindowAccessor},
    ComponentHandle, LogicalSize, PhysicalPosition, PhysicalSize, Timer, TimerMode, Weak,
};
use winit::{event_loop::ActiveEventLoop, monitor::MonitorHandle};

use crate::{update, welcome, MainWindow};

/// The pages with Perch have a small window of their own.
pub fn is_small(page: &str) -> bool {
    page == welcome::PAGE || page == update::PAGE
}

/// The usual size, the smallest one, and how much of the screen it may take.
fn wishes(setup: bool) -> (Size, Size, f32) {
    let size = |width, height| Size { width, height };
    if setup {
        // Smaller than either layout: the right one is set once the screen is known.
        (size(440, 600), size(380, 340), 0.94)
    } else {
        (size(960, 640), size(720, 500), 0.85)
    }
}

/// What the open shelf takes of a side, with some air between it and the window.
pub const SHELF: f32 = 284.0;
const AIR: f32 = 16.0;
/// Our own title bar lies where the one of Windows would be, so a window gets this much taller
/// than it was asked to be.
const TITLE: u32 = if cfg!(windows) { 31 } else { 0 };

/// The window of the setup, and whether the shelf can stay open beside it at every edge. Upright
/// where there is room, and lying down on a low screen. Where a program cannot place its window it
/// opens in the middle, so both sides have to stay free.
fn setup_fitting(work: Size, placed: bool, title: u32) -> (Size, Size, bool) {
    let work = Size { height: work.height.saturating_sub(title).max(1), ..work };
    let strip = (SHELF + AIR) as u32;
    let upright = (Size { width: 440, height: 600 }, Size { width: 380, height: 460 });
    let lying = (Size { width: 660, height: 400 }, Size { width: 600, height: 340 });
    let side = if placed { strip } else { 2 * strip };
    let free = work.height.saturating_sub(side);
    for (usual, least) in [upright, lying] {
        if free >= least.height && work.width >= usual.width + side {
            return (Size { width: usual.width, height: usual.height.min(free) }, least, true);
        }
    }
    // No room for both: the shelf only looks in after every choice.
    let (usual, least) = if work.height >= upright.1.height + 20 { upright } else { lying };
    let size = Size { width: usual.width.min(work.width), height: usual.height.min(work.height * 94 / 100).max(least.height).min(work.height) };
    (size, Size { width: least.width.min(size.width), height: least.height.min(size.height) }, false)
}

/// The size on a screen with `work` left beside the taskbar, and the smallest it may get there.
fn fitting(setup: bool, work: Size) -> (Size, Size) {
    if setup {
        let (size, least, beside) = setup_fitting(work, can_be_placed(), TITLE);
        BESIDE.set(beside);
        return (size, least);
    }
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

fn can_be_placed() -> bool {
    #[cfg(target_os = "linux")]
    return !cloudwind_platform::linux::wayland_windows();
    #[cfg(not(target_os = "linux"))]
    true
}

/// Whether the shelf can stay open during the setup.
pub fn beside_the_shelf() -> bool {
    BESIDE.get()
}

/// Glides out of the way of the shelf, which reaches `depth` into the screen, and no further.
pub fn make_room(window: &MainWindow, edge: &str, depth: f32, still: bool) {
    if !BESIDE.get() || !can_be_placed() || SETUP.get() != Some(true) {
        return;
    }
    let native = window.window();
    let found = native.with_winit_window(|w| {
        let (at, size) = (w.outer_position().ok()?, w.outer_size());
        let (origin, room) = work_area(&screen(w)?);
        Some(((at.x, at.y), (size.width as i32, size.height as i32),
              (origin.x, origin.y, room.width as i32, room.height as i32)))
    }).flatten();
    let Some((at, size, work)) = found else { return };
    let taken = ((depth + AIR) * native.scale_factor()) as i32;
    let to = clear_of(edge, taken, at, size, work);
    if GLIDE.with_borrow(|glide| if glide.0.running() { glide.1 == to } else { at == to }) {
        return;
    }
    let place = {
        let weak = window.as_weak();
        move |x: i32, y: i32| if let Some(window) = weak.upgrade() {
            let position = PhysicalPosition::new(x, y);
            #[cfg(target_os = "macos")]
            window.window().set_position(position.to_logical(window.window().scale_factor()));
            #[cfg(not(target_os = "macos"))]
            window.window().set_position(position);
        }
    };
    if still {
        place(to.0, to.1);
        return;
    }
    let began = Instant::now();
    GLIDE.with_borrow_mut(|glide| {
        glide.1 = to;
        glide.0.start(TimerMode::Repeated, Duration::from_millis(12), move || {
            let t = (began.elapsed().as_secs_f32() / 0.36).min(1.0);
            let by = 1.0 - (1.0 - t).powi(4);
            let way = |from: i32, to: i32| from + ((to - from) as f32 * by).round() as i32;
            place(way(at.0, to.0), way(at.1, to.1));
            if t >= 1.0 {
                GLIDE.with_borrow(|glide| glide.0.stop());
            }
        });
    });
}

/// The nearest place for the window outside of what the shelf takes at its edge.
fn clear_of(edge: &str, taken: i32, at: (i32, i32), size: (i32, i32), work: (i32, i32, i32, i32)) -> (i32, i32) {
    let (x, y, w, h) = work;
    let (right, bottom) = (x + w - size.0, y + h - size.1);
    match edge {
        "left" => (at.0.max((x + taken).min(right)), at.1),
        "right" => (at.0.min((right - taken).max(x)), at.1),
        "bottom" => (at.0, at.1.min((bottom - taken).max(y))),
        _ => (at.0, at.1.max((y + taken).min(bottom))),
    }
}

thread_local! {
    static BESIDE: Cell<bool> = const { Cell::new(true) };
    static GLIDE: RefCell<(Timer, (i32, i32))> = RefCell::default();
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
    let setup = is_small(page);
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
    let setup = is_small(page);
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
    // Slint passes the smallest size on later, and until then the old one would hold.
    window.window().with_winit_window(|native| {
        let least = LogicalSize::new(least.width as f32, least.height as f32).to_physical(scale);
        native.set_min_inner_size(Some(winit::dpi::PhysicalSize::new(least.width, least.height)));
    });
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

        opens(true, 640, 312);
        opens(true, 390, 280);
    }

    #[test]
    fn the_setup_leaves_the_open_shelf_its_edge() {
        let fits = |width, height, placed| {
            let (size, least, beside) = setup_fitting(Size { width, height }, placed, 0);
            assert!(size.width <= width && size.height <= height && least.width <= size.width && least.height <= size.height);
            (size.width, size.height, beside)
        };
        assert_eq!(fits(1920, 1032, true), (440, 600, true));
        // 1920x1080 at 125 % and at 150 %, and 1366x768.
        assert_eq!(fits(1536, 816, true), (440, 516, true));
        assert_eq!(fits(1280, 672, true), (660, 372, true));
        assert_eq!(fits(1366, 720, true), (660, 400, true));
        // In the middle of the screen, as on Wayland.
        assert_eq!(fits(1920, 1032, false), (660, 400, true));
        assert_eq!(fits(1366, 720, false), (440, 600, false));
        // 1280x720 at 200 %.
        assert_eq!(fits(640, 312, true), (640, 312, false));
        for (width, height) in [(1920, 1032), (1536, 816), (1366, 720), (1280, 672), (2560, 1392)] {
            let (size, _, beside) = setup_fitting(Size { width, height }, true, 31);
            assert!(beside);
            let (size, work) = ((size.width as i32, size.height as i32 + 31), (100, 40, width as i32, height as i32));
            let middle = (100 + (width as i32 - size.0) / 2, 40 + (height as i32 - size.1) / 2);
            for edge in ["top", "bottom", "left", "right"] {
                let (x, y) = clear_of(edge, 300, middle, size, work);
                let gap = match edge {
                    "top" => y - 40,
                    "bottom" => 40 + work.3 - y - size.1,
                    "left" => x - 100,
                    _ => 100 + work.2 - x - size.0,
                };
                assert!(gap >= 300, "{edge} on {width}x{height}: {gap}");
                assert!(x >= 100 && y >= 40 && x + size.0 <= 100 + work.2 && y + size.1 <= 40 + work.3);
            }
        }
        assert_eq!(clear_of("left", 300, (740, 200), (440, 600), (0, 0, 1920, 1032)), (740, 200), "it stays where it is not in the way");
    }

    #[test]
    fn centres_in_the_chosen_screen_even_left_of_the_primary() {
        let position = centred(PhysicalPosition::new(-1440, 32), PhysicalSize::new(1440, 868),
                                PhysicalSize::new(460, 700));
        assert_eq!(position, PhysicalPosition::new(-950, 116));
    }
}

//! How large the window opens: modest, and never more than a good part of a small screen.

use std::{cell::Cell, time::Duration};

use cloudwind_platform::{clamp_window_size_logical, Size};
use slint::{winit_030::{winit, WinitWindowAccessor}, ComponentHandle, LogicalSize, PhysicalSize, Timer};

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
    let smallest = Size { width: least.width.min(work.width.max(400)), height: least.height.min(work.height.max(300)) };
    (clamp_window_size_logical(size, least, work), smallest)
}

thread_local! {
    static SETUP: Cell<Option<bool>> = const { Cell::new(None) };
    /// The size before the setup was opened again from Settings.
    static BEFORE: Cell<Option<PhysicalSize>> = const { Cell::new(None) };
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
    fit(window, setup, setup, None);
}

/// The setup is smaller than the other pages.
pub fn page_shown(window: &MainWindow, page: &str) {
    let setup = page == welcome::PAGE;
    if SETUP.get().is_none_or(|was| was == setup) {
        return;
    }
    SETUP.set(Some(setup));
    if setup {
        BEFORE.set(Some(window.window().size()));
        window.window().set_maximized(false);
    }
    fit(window, setup, true, if setup { None } else { BEFORE.take() });
}

fn fit(window: &MainWindow, setup: bool, centre: bool, before: Option<PhysicalSize>) {
    let window = window.clone_strong();
    let _ = slint::spawn_local(async move {
        let Ok(winit) = window.window().winit_window().await else { return };
        let Some(monitor) = screen(&winit) else { return };
        let scale = winit.scale_factor().max(0.25) as f32;
        let logical = |px: u32| (px as f32 / scale).floor() as u32;
        let work = Size {
            width: logical(monitor.size().width),
            height: logical(monitor.size().height).saturating_sub(48),
        };
        let (size, least) = fitting(setup, work);
        set_least(&window, least);
        let size = before.unwrap_or_else(|| LogicalSize::new(size.width as f32, size.height as f32).to_physical(scale));
        // The window has to hear about its new smallest size first.
        let weak = window.as_weak();
        let change = move || {
            let Some(window) = weak.upgrade() else { return };
            if window.window().size() != size {
                window.window().set_size(size);
            }
            if centre {
                let (place, room) = (monitor.position(), monitor.size());
                let middle = |place: i32, room: u32, size: u32| place + (room as i32 - size as i32) / 2;
                window.window().with_winit_window(|w| {
                    w.set_outer_position(winit::dpi::PhysicalPosition::new(
                        middle(place.x, room.width, size.width),
                        middle(place.y, room.height.saturating_sub((48.0 * scale) as u32), size.height).max(place.y),
                    ));
                });
            }
        };
        if window.window().size() == size && !centre {
            return;
        }
        Timer::single_shot(Duration::from_millis(40), change);
    });
}

fn screen(window: &winit::window::Window) -> Option<winit::monitor::MonitorHandle> {
    window
        .current_monitor()
        .or_else(|| window.primary_monitor())
        .or_else(|| window.available_monitors().next())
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
    }
}

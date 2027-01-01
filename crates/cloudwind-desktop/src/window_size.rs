//! How large the window opens: modest, and never more than a good part of a small screen.

use cloudwind_platform::{clamp_window_size_logical, Size};
use slint::{winit_030::WinitWindowAccessor, ComponentHandle, LogicalSize};

use crate::MainWindow;

const USUAL: Size = Size { width: 960, height: 640 };
const LEAST: Size = Size { width: 720, height: 500 };
/// How much of the screen it may take.
const SHARE: f32 = 0.85;

/// The size on a screen with `work` left beside the taskbar, and the smallest it may get there.
fn fitting(work: Size) -> (Size, Size) {
    let part = |usual: u32, least: u32, work: u32| usual.min(((work as f32 * SHARE) as u32).max(least));
    let size = Size {
        width: part(USUAL.width, LEAST.width, work.width),
        height: part(USUAL.height, LEAST.height, work.height),
    };
    // The smallest size must fit too, or the window reaches past the screen (1280x720 at 200 %).
    let least = Size { width: LEAST.width.min(work.width.max(400)), height: LEAST.height.min(work.height.max(300)) };
    (clamp_window_size_logical(size, LEAST, work), least)
}

/// Once the window knows its screen.
pub fn attach(window: &MainWindow) {
    let window = window.clone_strong();
    let _ = slint::spawn_local(async move {
        let Ok(winit) = window.window().winit_window().await else { return };
        let monitor = winit
            .current_monitor()
            .or_else(|| winit.primary_monitor())
            .or_else(|| winit.available_monitors().next());
        let Some(monitor) = monitor else { return };
        let scale = winit.scale_factor().max(0.25) as f32;
        let logical = |px: u32| (px as f32 / scale).floor() as u32;
        let (size, least) = fitting(Size {
            width: logical(monitor.size().width),
            height: logical(monitor.size().height).saturating_sub(48),
        });
        window.set_least_width(least.width as f32);
        window.set_least_height(least.height as f32);
        if size != USUAL {
            window.window().set_size(LogicalSize::new(size.width as f32, size.height as f32));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opens(width: u32, height: u32) -> (u32, u32) {
        let (size, least) = fitting(Size { width, height });
        assert!(size.width <= width && size.height <= height, "{size:?} reaches past {width}x{height}");
        assert!(least.width <= size.width && least.height <= size.height);
        (size.width, size.height)
    }

    #[test]
    fn it_opens_small_and_leaves_room_on_small_screens() {
        assert_eq!(opens(1920, 1032), (960, 640));
        assert_eq!(opens(2560, 1552), (960, 640));
        // A laptop with 1366x768, and one with 1920x1080 at 150 %.
        assert_eq!(opens(1366, 720), (960, 612));
        assert_eq!(opens(1280, 672), (960, 571));
        // 1280x720 at 200 %.
        opens(640, 312);
    }
}

//! The "Received from" / "Sent to" status notch on the native Win32 platform: its own layered,
//! no-activate tool window that drops down without taking focus, reports clicks and hover, and
//! is gone (HWND destroyed) once the component is dropped.

#![cfg(windows)]

use std::{cell::Cell, rc::Rc, time::Duration};

use cloudwind_platform::ShelfWindowHandle;
use cloudwind_shelf_core::ShelfEdge;
use cloudwind_shelf_ui::{
    configure_status_notch,
    slint::{self, ComponentHandle, LogicalSize, Timer, TimerMode},
    windows::select_notch_backend,
    StatusNotch, StatusNotchMotion, StatusNotice,
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM},
    UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowLongPtrW, IsWindow, IsWindowVisible, SendMessageW,
        GWL_EXSTYLE, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WS_EX_LAYERED, WS_EX_NOACTIVATE,
        WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    },
};

fn run_for(ms: u64) {
    let quit = Timer::default();
    quit.start(TimerMode::SingleShot, Duration::from_millis(ms), || {
        let _ = slint::quit_event_loop();
    });
    slint::run_event_loop_until_quit().expect("run Win32 event loop");
}

fn pack_coords(x: i32, y: i32) -> LPARAM {
    ((x as u16 as usize) | ((y as u16 as usize) << 16)) as LPARAM
}

#[test]
fn status_notch_drops_without_focus_reports_clicks_and_frees_its_window() {
    select_notch_backend().expect("install Win32 platform");

    let notch = StatusNotch::new().expect("create StatusNotch");
    configure_status_notch(&notch, StatusNotice::Received, "Pixel 8", ShelfEdge::Top, false);
    assert_eq!(notch.get_lead().as_str(), "Received from");
    assert_eq!(notch.get_device().as_str(), "Pixel 8");
    let (w, h) = (notch.get_canvas_width(), notch.get_canvas_height());
    assert!(w <= 400.0 && h <= 60.0, "a small canvas: {w}x{h}");
    notch.window().set_size(LogicalSize::new(w, h));

    let native = ShelfWindowHandle::from_window(&notch.window().window_handle())
        .expect("Win32 window handle");
    let hwnd = native.hwnd().expect("HWND") as HWND;
    let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
    assert_ne!(ex & WS_EX_LAYERED, 0);
    assert_ne!(ex & WS_EX_TOOLWINDOW, 0, "no taskbar button or Alt+Tab entry");
    assert_ne!(ex & WS_EX_TOPMOST, 0);
    assert_ne!(ex & WS_EX_NOACTIVATE, 0, "never activated, even when clicked");

    let clicks = Rc::new(Cell::new(0));
    {
        let clicks = clicks.clone();
        notch.on_clicked(move || clicks.set(clicks.get() + 1));
    }

    let closed_calls = Rc::new(Cell::new(0));
    let motion = {
        let closed_calls = closed_calls.clone();
        StatusNotchMotion::new(&notch, move || closed_calls.set(closed_calls.get() + 1))
    };

    let foreground = unsafe { GetForegroundWindow() };
    motion.open(false);
    assert_eq!(
        notch.get_progress(),
        0.0,
        "starts invisible at progress 0 so frame 0 never pops in"
    );
    notch.show().expect("show notch");
    run_for(450);
    assert_ne!(unsafe { IsWindowVisible(hwnd) }, 0);
    assert!(
        (notch.get_progress() - 1.0).abs() < 0.001,
        "compositor-clocked open must settle at 1.0 within 450 ms, got {}",
        notch.get_progress()
    );
    assert_eq!(
        unsafe { GetForegroundWindow() },
        foreground,
        "showing the notch must not take the foreground"
    );

    // Hover and click the middle of the body (top edge: centred, hanging from y = 0).
    let scale = notch.window().scale_factor();
    let (x, y) = ((w / 2.0 * scale) as i32, (16.0 * scale) as i32);
    unsafe {
        SendMessageW(hwnd, WM_MOUSEMOVE, 0, pack_coords(x, y));
    }
    assert!(notch.get_hovered(), "the pointer over the body holds the notch down");
    unsafe {
        SendMessageW(hwnd, WM_LBUTTONDOWN, 1, pack_coords(x, y));
        SendMessageW(hwnd, WM_LBUTTONUP, 0, pack_coords(x, y));
    }
    assert_eq!(clicks.get(), 1, "a click on the body opens the shelf");
    assert_eq!(unsafe { GetForegroundWindow() }, foreground, "clicking does not activate it");

    // Retarget to a "Sent to" notch and retract it smoothly via StatusNotchMotion.
    configure_status_notch(&notch, StatusNotice::Sent, "Pixel 8", ShelfEdge::Top, false);
    assert_eq!(notch.get_lead().as_str(), "Sent to");
    motion.close();
    run_for(350);
    assert_eq!(notch.get_progress(), 0.0, "close must settle cleanly at 0.0");
    assert_eq!(
        closed_calls.get(),
        1,
        "on_closed callback fires once the close animation finishes"
    );

    notch.hide().expect("hide notch");
    drop(motion);
    drop(notch);
    assert_eq!(unsafe { IsWindow(hwnd) }, 0, "dropping the notch destroys its window");
}

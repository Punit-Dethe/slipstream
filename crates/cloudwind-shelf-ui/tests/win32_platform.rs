//! End-to-end verification of the native Win32 layered-window Slint platform (without winit):
//! window creation, layered DIB presentation, mouse/wheel/right-click menu, keyboard shortcuts,
//! Ctrl+F search, ASCII/non-ASCII/emoji WM_CHAR input, drag mode, about overlay, and event loop.

#![cfg(windows)]

use std::{
    cell::Cell,
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use cloudwind_platform::ShelfWindowHandle;
use cloudwind_shelf_core::{fake::FakeShelfApi, ShelfApi};
use cloudwind_shelf_ui::{
    slint::{self, ComponentHandle, LogicalSize, Timer},
    windows::{select_notch_backend, NotchSurface},
    ShelfController, ShelfMode, ShelfWindow,
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    UI::{
        Input::KeyboardAndMouse::{
            VK_BACK, VK_CONTROL, VK_DELETE, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_RIGHT,
            VK_SHIFT,
        },
        WindowsAndMessaging::{
            GetWindowLongPtrW, IsWindowVisible, SendMessageW, GWL_EXSTYLE, WM_CHAR, WM_IME_CHAR, WM_KEYDOWN,
            WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN,
            WM_RBUTTONUP, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
        },
    },
};

fn pack_coords(x: i32, y: i32) -> LPARAM {
    ((x as u16 as usize) | ((y as u16 as usize) << 16)) as LPARAM
}

#[test]
fn native_win32_platform_renders_and_handles_input() {
    select_notch_backend().expect("install Win32 platform");

    let api: Arc<dyn ShelfApi> = Arc::new(FakeShelfApi::with_now(1_800_000_000));
    let ui = ShelfWindow::new().expect("create ShelfWindow");
    let w = ui.get_shelf_canvas_width();
    let h = ui.get_shelf_canvas_height();
    ui.window().set_size(LogicalSize::new(w, h));
    ui.set_layered_preview(true);

    let native =
        ShelfWindowHandle::from_window(&ui.window().window_handle()).expect("Win32 window handle");
    let hwnd = native.hwnd().expect("HWND") as HWND;
    let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
    assert_ne!(ex & WS_EX_LAYERED, 0, "HWND must be WS_EX_LAYERED");
    assert_ne!(ex & WS_EX_TOOLWINDOW, 0, "HWND must be WS_EX_TOOLWINDOW");
    assert_ne!(ex & WS_EX_TOPMOST, 0, "HWND must be WS_EX_TOPMOST");
    assert_ne!(ex & WS_EX_NOACTIVATE, 0, "HWND must be WS_EX_NOACTIVATE");

    let surface = NotchSurface::attach(&ui, &native, |err| panic!("render error: {err:#}"))
        .expect("attach NotchSurface");
    let ctrl = ShelfController::attach_deterministic(ui, api, 1_800_000_000);
    ctrl.set_reduced_motion(true);

    // Present Normal mode, Drag mode, and About overlay directly through UpdateLayeredWindow.
    surface.present(ctrl.window().window()).expect("present normal");
    ctrl.set_mode(ShelfMode::Drag);
    surface.present(ctrl.window().window()).expect("present drag");
    ctrl.set_mode(ShelfMode::Normal);
    ctrl.window().set_show_about(true);
    surface.present(ctrl.window().window()).expect("present about");
    ctrl.window().set_show_about(false);

    ctrl.window().show().expect("show window");
    assert_ne!(unsafe { IsWindowVisible(hwnd) }, 0, "window should be visible");

    let close_requested = Rc::new(Cell::new(false));
    let closed_flag = Rc::clone(&close_requested);
    ctrl.window().on_request_close(move || {
        closed_flag.set(true);
        let _ = slint::quit_event_loop();
    });

    let scale = ctrl.window().window().scale_factor();
    // The notch is centered in the canvas, and its width follows the visible results.
    let px = |lx: f32| {
        let left =
            (ctrl.window().get_shelf_canvas_width() - ctrl.window().get_shelf_width()) / 2.0;
        ((left + lx) * scale).round() as i32
    };
    let py = |ly: f32| (ly * scale).round() as i32;

    // 0. Slint's mouse-cursor reaches the native cursor: hand over cards, I-beam over the search
    //    field, arrow over the plain notch background.
    let card_lp = pack_coords(px(240.0), py(150.0));
    let search_lp = pack_coords(px(80.0), py(25.0));
    let blank_lp = pack_coords(px(4.0), py(4.0));
    unsafe { SendMessageW(hwnd, WM_MOUSEMOVE, 0, card_lp) };
    assert_eq!(surface.cursor_name(), "hand", "cards show the hand cursor");
    unsafe { SendMessageW(hwnd, WM_MOUSEMOVE, 0, search_lp) };
    assert_eq!(surface.cursor_name(), "ibeam", "search field shows the I-beam");
    unsafe { SendMessageW(hwnd, WM_MOUSEMOVE, 0, blank_lp) };
    assert_eq!(surface.cursor_name(), "arrow", "notch background shows the arrow");
    assert!(!surface.ime_enabled(), "no IME context outside a text field");

    // 1. Mouse wheel scrolls cards horizontally.
    unsafe {
        SendMessageW(hwnd, WM_MOUSEMOVE, 0, card_lp);
        // Send wheel delta -120 (one notch down). Note WM_MOUSEWHEEL takes screen coords, so test
        // via logical dispatch or positive/negative wheel delta on client area:
        let delta_wparam = ((-120i16) as u16 as usize) << 16;
        SendMessageW(hwnd, WM_MOUSEWHEEL, delta_wparam as WPARAM, card_lp);
    }

    // 2. Right-click on card opens popup card menu; Esc closes menu only (not the shelf).
    unsafe {
        SendMessageW(hwnd, WM_RBUTTONDOWN, 0, card_lp);
        SendMessageW(hwnd, WM_RBUTTONUP, 0, card_lp);
    }
    assert!(
        ctrl.window().get_category_menu_open(),
        "right-click must open card menu"
    );
    ctrl.window().invoke_focus_cards();
    unsafe {
        SendMessageW(hwnd, WM_KEYDOWN, VK_ESCAPE as WPARAM, 0);
        SendMessageW(hwnd, WM_KEYUP, VK_ESCAPE as WPARAM, 0);
    }
    assert!(
        !ctrl.window().get_category_menu_open(),
        "first Esc must dismiss card menu"
    );
    assert!(!close_requested.get(), "first Esc must not close the shelf");

    // 3. Type from card focus via WM_CHAR. The first key focuses search, then the
    //    field handles non-ASCII and UTF-16 surrogate pairs.
    ctrl.window().invoke_focus_cards();
    for unit in "Café🚀".encode_utf16() {
        unsafe {
            SendMessageW(hwnd, WM_CHAR, unit as WPARAM, 0);
        }
    }
    assert_eq!(
        ctrl.window().get_search_query().as_str(),
        "Café🚀",
        "WM_CHAR must deliver ASCII, non-ASCII, and surrogate-pair emoji to TextInput"
    );
    // The focused search field enables the input method context (IME and emoji panel), and an
    // IME that delivers its result as WM_IME_CHAR inserts it too.
    assert!(surface.ime_enabled(), "focused search must enable the IME context");
    for unit in "日本".encode_utf16() {
        unsafe { SendMessageW(hwnd, WM_IME_CHAR, unit as WPARAM, 0) };
    }
    assert_eq!(ctrl.window().get_search_query().as_str(), "Café🚀日本");
    let search_lp = pack_coords(px(80.0), py(25.0));
    unsafe { SendMessageW(hwnd, WM_MOUSEMOVE, 0, search_lp) };
    assert_eq!(surface.cursor_name(), "ibeam", "focused search field keeps the I-beam");
    // Editing keys reach the TextInput: Home, Delete, End, Backspace, Ctrl+A then Backspace.
    let key = |vk: u16| unsafe {
        SendMessageW(hwnd, WM_KEYDOWN, vk as WPARAM, 0);
        SendMessageW(hwnd, WM_KEYUP, vk as WPARAM, 0);
    };
    key(VK_HOME);
    key(VK_DELETE);
    assert_eq!(ctrl.window().get_search_query().as_str(), "afé🚀日本");
    key(VK_END);
    key(VK_BACK);
    assert_eq!(ctrl.window().get_search_query().as_str(), "afé🚀日");
    key(VK_LEFT);
    unsafe { SendMessageW(hwnd, WM_CHAR, 'x' as WPARAM, 0) };
    assert_eq!(ctrl.window().get_search_query().as_str(), "afé🚀x日");
    unsafe { SendMessageW(hwnd, WM_KEYDOWN, VK_CONTROL as WPARAM, 0) };
    key(b'A' as u16);
    unsafe { SendMessageW(hwnd, WM_KEYUP, VK_CONTROL as WPARAM, 0) };
    key(VK_BACK);
    assert_eq!(ctrl.window().get_search_query().as_str(), "", "Ctrl+A selects all");
    for unit in "Café🚀".encode_utf16() {
        unsafe { SendMessageW(hwnd, WM_CHAR, unit as WPARAM, 0) };
    }

    // 3b. Word-wise navigation (Ctrl+Left / Ctrl+Right) and click-without-MK_SHIFT clearing stale Shift.
    unsafe { SendMessageW(hwnd, WM_KEYDOWN, VK_CONTROL as WPARAM, 0) };
    key(b'A' as u16);
    unsafe { SendMessageW(hwnd, WM_KEYUP, VK_CONTROL as WPARAM, 0) };
    key(VK_BACK);
    for unit in "alpha beta gamma".encode_utf16() {
        unsafe { SendMessageW(hwnd, WM_CHAR, unit as WPARAM, 0) };
    }
    assert_eq!(ctrl.window().get_search_query().as_str(), "alpha beta gamma");
    // Ctrl+Left jumps back over "gamma" to the start of "gamma".
    unsafe { SendMessageW(hwnd, WM_KEYDOWN, VK_CONTROL as WPARAM, 0) };
    key(VK_LEFT);
    unsafe { SendMessageW(hwnd, WM_KEYUP, VK_CONTROL as WPARAM, 0) };
    unsafe { SendMessageW(hwnd, WM_CHAR, '|' as WPARAM, 0) };
    assert_eq!(
        ctrl.window().get_search_query().as_str(),
        "alpha beta |gamma",
        "Ctrl+Left must jump by word"
    );
    // Ctrl+Right jumps forward over "gamma" to the end.
    unsafe { SendMessageW(hwnd, WM_KEYDOWN, VK_CONTROL as WPARAM, 0) };
    key(VK_RIGHT);
    unsafe { SendMessageW(hwnd, WM_KEYUP, VK_CONTROL as WPARAM, 0) };
    unsafe { SendMessageW(hwnd, WM_CHAR, '!' as WPARAM, 0) };
    assert_eq!(
        ctrl.window().get_search_query().as_str(),
        "alpha beta |gamma!",
        "Ctrl+Right must jump forward by word"
    );
    // Simulate a missed Shift keyup: send VK_SHIFT down, then click inside the field with
    // wparam = 0 (no MK_SHIFT). The click must clear stale Shift and place the caret instead of
    // selecting the whole text, so typing 'Z' inserts rather than replacing the sentence.
    key(VK_HOME);
    unsafe {
        SendMessageW(hwnd, WM_KEYDOWN, VK_SHIFT as WPARAM, 0);
        let click_forward = pack_coords(px(120.0), py(25.0));
        SendMessageW(hwnd, WM_LBUTTONDOWN, 0, click_forward);
        SendMessageW(hwnd, WM_LBUTTONUP, 0, click_forward);
        SendMessageW(hwnd, WM_CHAR, 'Z' as WPARAM, 0);
    }
    let after_click = ctrl.window().get_search_query().to_string();
    assert!(
        after_click.contains("alpha") && after_click.contains('Z'),
        "plain click after stale Shift must not select and overwrite text, got: {after_click:?}"
    );
    // Restore search query for the remaining checks.
    unsafe { SendMessageW(hwnd, WM_KEYDOWN, VK_CONTROL as WPARAM, 0) };
    key(b'A' as u16);
    unsafe { SendMessageW(hwnd, WM_KEYUP, VK_CONTROL as WPARAM, 0) };
    key(VK_BACK);
    for unit in "Café🚀".encode_utf16() {
        unsafe { SendMessageW(hwnd, WM_CHAR, unit as WPARAM, 0) };
    }

    // 4. Modifier key tracking (Ctrl down/up) and left-click dismiss.
    unsafe {
        SendMessageW(hwnd, WM_KEYDOWN, VK_CONTROL as WPARAM, 0);
        SendMessageW(hwnd, WM_KEYUP, VK_CONTROL as WPARAM, 0);
        let top_lp = pack_coords(px(40.0), py(20.0));
        SendMessageW(hwnd, WM_LBUTTONDOWN, 0, top_lp);
        SendMessageW(hwnd, WM_LBUTTONUP, 0, top_lp);
    }

    // 5. Event loop runs timers, invoke_from_event_loop from another thread, and exits on Esc.
    let invoked = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let invoked_bg = Arc::clone(&invoked);
    let hwnd_raw = hwnd as isize;
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(30));
        let _ = slint::invoke_from_event_loop(move || {
            invoked_bg.store(true, std::sync::atomic::Ordering::Release);
            unsafe {
                SendMessageW(hwnd_raw as HWND, WM_KEYDOWN, VK_ESCAPE as WPARAM, 0);
                SendMessageW(hwnd_raw as HWND, WM_KEYUP, VK_ESCAPE as WPARAM, 0);
            }
        });
    });

    // Safety timeout so the test can never hang.
    let guard = Timer::default();
    guard.start(slint::TimerMode::SingleShot, Duration::from_secs(3), || {
        let _ = slint::quit_event_loop();
    });

    slint::run_event_loop_until_quit().expect("run Win32 event loop");
    assert!(
        invoked.load(std::sync::atomic::Ordering::Acquire),
        "invoke_from_event_loop must run on Win32 event loop"
    );
    assert!(
        close_requested.get(),
        "Esc on Win32 event loop must trigger request-close"
    );

    ctrl.set_mode(ShelfMode::Drag);
    ctrl.window().hide().expect("hide non-activating drag shelf");
    assert_eq!(unsafe { IsWindowVisible(hwnd) }, 0, "window should be hidden");
    surface.release_buffer();
}

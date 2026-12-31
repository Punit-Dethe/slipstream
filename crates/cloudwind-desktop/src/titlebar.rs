//! Custom frameless Windows title bar controller for `cloudwind-desktop`.
//!
//! Keeps the native `WS_OVERLAPPEDWINDOW` window styles and subclasses the HWND so Windows
//! preserves Aero Snap, native edge/corner resizing, drop shadows, Windows 11 rounded corners,
//! Windows 11 Snap Layouts (`HTMAXBUTTON`), DPI scaling, and the Alt+Space / caption system menu,
//! while `WM_NCCALCSIZE` removes the native top title bar chrome.

use slint::ComponentHandle;

use crate::{MainWindow, TitleBarState};

/// Must match `CustomTitleBar.height` in `ui/titlebar.slint`.
pub const TITLEBAR_HEIGHT_LOGICAL: f32 = 36.0;
/// Must match `CaptionButton.width` in `ui/titlebar.slint`.
pub const CAPTION_BUTTON_WIDTH_LOGICAL: f32 = 46.0;
/// Top resize grip thickness (logical px) when the window is not maximized.
pub const TOP_RESIZE_BORDER_LOGICAL: f32 = 5.0;
/// Corner resize grip width (logical px) along the top edge when not maximized.
pub const CORNER_WIDTH_LOGICAL: f32 = 10.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitZone {
    Client,
    Caption,
    Top,
    TopLeft,
    TopRight,
    MinButton,
    MaxButton,
    CloseButton,
}

/// Pure hit-test geometry in client physical pixels for the top title bar band.
///
/// Left, right, and bottom non-client resize borders are handled natively by `DefSubclassProc`
/// before this function is called.
pub fn hit_test_client(
    x: i32,
    y: i32,
    client_w: i32,
    _client_h: i32,
    scale: f32,
    maximized: bool,
) -> HitZone {
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let titlebar_h = (TITLEBAR_HEIGHT_LOGICAL * scale).round() as i32;
    // Compute each right-edge button boundary from the cumulative logical width so fractional
    // scales (125%, 175%) don't accumulate 1-2 px rounding drift across the three buttons.
    let close_x = client_w - (CAPTION_BUTTON_WIDTH_LOGICAL * scale).round() as i32;
    let max_x = client_w - (2.0 * CAPTION_BUTTON_WIDTH_LOGICAL * scale).round() as i32;
    let min_x = client_w - (3.0 * CAPTION_BUTTON_WIDTH_LOGICAL * scale).round() as i32;

    if y < 0 || y >= titlebar_h || x < 0 || x >= client_w {
        return HitZone::Client;
    }

    if !maximized {
        let top_resize = (TOP_RESIZE_BORDER_LOGICAL * scale).round().max(4.0) as i32;
        let corner_w = (CORNER_WIDTH_LOGICAL * scale).round().max(8.0) as i32;
        if y < top_resize {
            if x < corner_w {
                return HitZone::TopLeft;
            }
            if x >= client_w - corner_w {
                return HitZone::TopRight;
            }
            return HitZone::Top;
        }
    }

    if x >= close_x {
        return HitZone::CloseButton;
    }
    if x >= max_x {
        return HitZone::MaxButton;
    }
    if x >= min_x {
        return HitZone::MinButton;
    }

    HitZone::Caption
}

/// Compute the adjusted client `rgrc[0].top` for `WM_NCCALCSIZE` after `DefSubclassProc` has
/// inset the left, right, and bottom non-client borders.
///
/// - When normal: restoring `original_top` removes the native caption while keeping the native
///   invisible left/right/bottom resize borders intact.
/// - When maximized: Windows positions the window off-screen by the frame thickness (`frame_y`),
///   so `original_top + frame_y` aligns the top of our custom title bar flush with the monitor
///   work area with zero clipping.
pub fn adjust_nccalcsize_top(original_top: i32, frame_y: i32, maximized: bool) -> i32 {
    if maximized {
        original_top + frame_y
    } else {
        original_top
    }
}

/// Map Slint resize-border handle tags (`"n"`, `"ne"`, …) to winit's `ResizeDirection`.
pub fn parse_resize_direction(dir: &str) -> Option<slint::winit_030::winit::window::ResizeDirection> {
    use slint::winit_030::winit::window::ResizeDirection;
    match dir {
        "n" => Some(ResizeDirection::North),
        "s" => Some(ResizeDirection::South),
        "e" => Some(ResizeDirection::East),
        "w" => Some(ResizeDirection::West),
        "nw" => Some(ResizeDirection::NorthWest),
        "ne" => Some(ResizeDirection::NorthEast),
        "sw" => Some(ResizeDirection::SouthWest),
        "se" => Some(ResizeDirection::SouthEast),
        _ => None,
    }
}

/// Attach platform-appropriate titlebar state and callbacks.
///
/// - Windows: custom 36px frameless chrome with right-aligned caption buttons (driven by Win32
///   HWND subclassing once installed).
/// - macOS: native traffic lights over a transparent, full-size-content dark titlebar; custom
///   caption buttons are hidden and the 36px strip reserves space for traffic lights and dragging.
/// - Linux: frameless dark window matching Windows (custom 36px dark titlebar with min/max/close,
///   winit `drag_window`, double-click maximize/restore, and invisible 8-direction resize handles
///   using winit `drag_resize_window`).
pub fn attach(window: &MainWindow) {
    let weak = window.as_weak();
    let state = window.global::<TitleBarState>();

    #[cfg(target_os = "macos")]
    {
        state.set_show_caption_buttons(false);
        state.set_bar_height(TITLEBAR_HEIGHT_LOGICAL);
        state.set_show_resize_handles(false);
    }

    #[cfg(target_os = "linux")]
    {
        state.set_no_frame(true);
        state.set_show_caption_buttons(true);
        state.set_bar_height(TITLEBAR_HEIGHT_LOGICAL);
        state.set_show_resize_handles(true);
        window.global::<crate::DesktopTheme>().set_own_frame(true);
    }

    {
        let weak = weak.clone();
        state.on_minimize(move || {
            #[cfg(windows)]
            if win::minimize_active_hwnd() {
                return;
            }
            if let Some(w) = weak.upgrade() {
                w.window().set_minimized(true);
            }
        });
    }

    {
        let weak = weak.clone();
        state.on_toggle_maximize(move || {
            #[cfg(windows)]
            if win::toggle_maximize_active_hwnd() {
                return;
            }
            if let Some(w) = weak.upgrade() {
                let next = !w.window().is_maximized();
                w.window().set_maximized(next);
                w.global::<TitleBarState>().set_maximized(next);
            }
        });
    }

    {
        let weak = weak.clone();
        state.on_close(move || {
            #[cfg(windows)]
            if win::close_active_hwnd() {
                return;
            }
            if let Some(w) = weak.upgrade() {
                let _ = w.hide();
                #[cfg(target_os = "linux")]
                let _ = slint::quit_event_loop();
            }
        });
    }

    {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        let weak = weak.clone();
        state.on_start_drag(move || {
            // On Windows, WM_NCHITTEST returns HTCAPTION so native dragging works without this.
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            if let Some(w) = weak.upgrade() {
                use slint::winit_030::WinitWindowAccessor;
                w.window().with_winit_window(|ww| {
                    let _ = ww.drag_window();
                });
                #[cfg(target_os = "linux")]
                end_press(&w);
            }
        });
    }

    {
        #[cfg(target_os = "linux")]
        let weak = weak.clone();
        state.on_start_resize(move |dir| {
            #[cfg(not(target_os = "linux"))]
            let _ = dir;
            #[cfg(target_os = "linux")]
            if let Some(direction) = parse_resize_direction(dir.as_str()) {
                if let Some(w) = weak.upgrade() {
                    use slint::winit_030::WinitWindowAccessor;
                    w.window().with_winit_window(|ww| {
                        let _ = ww.drag_resize_window(direction);
                    });
                    end_press(&w);
                }
            }
        });
    }
}

/// The desktop moves or resizes the window from here on and keeps the release of the button to
/// itself. Without one the strip that was pressed would get every later press too.
#[cfg(target_os = "linux")]
fn end_press(window: &MainWindow) {
    use slint::platform::{PointerEventButton, WindowEvent};
    let weak = window.as_weak();
    // Not from inside the press itself.
    slint::Timer::single_shot(std::time::Duration::ZERO, move || {
        if let Some(window) = weak.upgrade() {
            window.window().dispatch_event(WindowEvent::PointerReleased {
                position: slint::LogicalPosition::new(-1.0, -1.0),
                button: PointerEventButton::Left,
            });
            window.window().dispatch_event(WindowEvent::PointerExited);
        }
    });
}

#[cfg(target_os = "macos")]
pub fn install_macos_chrome(window: &slint::winit_030::winit::window::Window) {
    macos::install(window);
}

#[cfg(target_os = "macos")]
pub fn raise_macos_window(window: &slint::winit_030::winit::window::Window) {
    macos::raise(window);
}

#[cfg(target_os = "macos")]
mod macos {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{
        NSAppearance, NSAppearanceCustomization, NSAppearanceNameDarkAqua, NSApplication,
        NSApplicationActivationPolicy, NSColor, NSView, NSWindowStyleMask,
        NSWindowTitleVisibility,
    };
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    fn ns_window(
        winit_window: &slint::winit_030::winit::window::Window,
    ) -> Option<(MainThreadMarker, objc2::rc::Retained<objc2_app_kit::NSWindow>)> {
        let mtm = MainThreadMarker::new()?;
        let handle = winit_window.window_handle().ok()?;
        let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
            return None;
        };
        // Safety: winit owns the live NSView on the main AppKit thread.
        let view = unsafe { appkit.ns_view.cast::<NSView>().as_ref() };
        Some((mtm, view.window()?))
    }

    pub fn install(winit_window: &slint::winit_030::winit::window::Window) {
        let Some((mtm, ns_window)) = ns_window(winit_window) else {
            return;
        };
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
        if let Some(dark) = NSAppearance::appearanceNamed(unsafe { NSAppearanceNameDarkAqua }) {
            app.setAppearance(Some(&dark));
            ns_window.setAppearance(Some(&dark));
        }
        ns_window.setTitlebarAppearsTransparent(true);
        ns_window.setTitleVisibility(NSWindowTitleVisibility::Hidden);
        ns_window.setStyleMask(ns_window.styleMask() | NSWindowStyleMask::FullSizeContentView);
        ns_window.setBackgroundColor(Some(&NSColor::blackColor()));
    }

    pub fn raise(winit_window: &slint::winit_030::winit::window::Window) {
        let Some((mtm, ns_window)) = ns_window(winit_window) else {
            return;
        };
        #[allow(deprecated)]
        NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
        ns_window.deminiaturize(None);
        ns_window.makeKeyAndOrderFront(None);
    }
}

#[cfg(windows)]
pub fn install_hwnd_hook(hwnd: isize, window: &MainWindow) {
    win::install(hwnd, window);
}

#[cfg(windows)]
mod win {
    use std::{
        mem,
        sync::atomic::{AtomicBool, AtomicIsize, Ordering},
        sync::OnceLock,
    };

    use slint::{ComponentHandle, Weak};
    use windows_sys::Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::{
            Dwm::{
                DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE,
                DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
            },
            Gdi::{ClientToScreen, ScreenToClient},
        },
        UI::{
            Controls::MARGINS,
            HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi},
            Input::KeyboardAndMouse::{
                TrackMouseEvent, TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT,
            },
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::{
                EnableMenuItem, GetClientRect, GetSystemMenu, IsZoomed, PostMessageW,
                SetWindowPos, ShowWindow, TrackPopupMenu, HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT,
                HTCAPTION, HTCLIENT, HTLEFT, HTMAXBUTTON, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT,
                MF_BYCOMMAND, MF_ENABLED, MF_GRAYED, NCCALCSIZE_PARAMS, SC_CLOSE, SC_KEYMENU,
                SC_MAXIMIZE, SC_MINIMIZE, SC_MOVE, SC_RESTORE, SC_SIZE, SIZE_MAXIMIZED,
                SIZE_RESTORED, SM_CXPADDEDBORDER, SM_CYFRAME, SWP_FRAMECHANGED, SWP_NOACTIVATE,
                SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE,
                TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON, TPM_TOPALIGN, WA_INACTIVE,
                WM_ACTIVATE, WM_CLOSE, WM_MOUSEMOVE, WM_NCCALCSIZE, WM_NCDESTROY, WM_NCHITTEST,
                WM_NCLBUTTONDOWN, WM_NCLBUTTONDBLCLK, WM_NCLBUTTONUP, WM_NCMOUSELEAVE, WM_NCMOUSEMOVE,
                WM_NCRBUTTONUP, WM_SIZE, WM_SYSCOMMAND,
            },
        },
    };

    use super::{adjust_nccalcsize_top, hit_test_client, HitZone, TITLEBAR_HEIGHT_LOGICAL};
    use crate::{MainWindow, TitleBarState};

    const SUBCLASS_ID: usize = 0x5353_5442; // "SSTB"

    static ACTIVE_HWND: AtomicIsize = AtomicIsize::new(0);
    static WINDOW_WEAK: OnceLock<Weak<MainWindow>> = OnceLock::new();
    static MAX_HOVERED: AtomicBool = AtomicBool::new(false);
    static MAX_PRESSED: AtomicBool = AtomicBool::new(false);

    pub fn minimize_active_hwnd() -> bool {
        let raw = ACTIVE_HWND.load(Ordering::Relaxed);
        if raw == 0 {
            return false;
        }
        unsafe { ShowWindow(raw as HWND, SW_MINIMIZE) };
        true
    }

    pub fn toggle_maximize_active_hwnd() -> bool {
        let raw = ACTIVE_HWND.load(Ordering::Relaxed);
        if raw == 0 {
            return false;
        }
        let hwnd = raw as HWND;
        unsafe {
            let cmd = if IsZoomed(hwnd) != 0 { SW_RESTORE } else { SW_MAXIMIZE };
            ShowWindow(hwnd, cmd);
        }
        true
    }

    pub fn close_active_hwnd() -> bool {
        let raw = ACTIVE_HWND.load(Ordering::Relaxed);
        if raw == 0 {
            return false;
        }
        unsafe {
            let _ = PostMessageW(raw as HWND, WM_CLOSE, 0, 0);
        }
        true
    }

    pub fn install(hwnd_raw: isize, window: &MainWindow) {
        ACTIVE_HWND.store(hwnd_raw, Ordering::Relaxed);
        let _ = WINDOW_WEAK.set(window.as_weak());
        let hwnd = hwnd_raw as HWND;

        unsafe {
            // Enable dark mode frame and rounded corners on Windows 11 (best-effort on Win10).
            let dark: i32 = 1;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
                (&raw const dark).cast(),
                mem::size_of_val(&dark) as u32,
            );
            let round = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE as u32,
                (&raw const round).cast(),
                mem::size_of_val(&round) as u32,
            );
            // Extend 1px at the bottom so DWM keeps its drop shadow and rounded corners
            // without introducing a light stripe along the top edge on Windows 10.
            let margins = MARGINS {
                cxLeftWidth: 0,
                cxRightWidth: 0,
                cyTopHeight: 0,
                cyBottomHeight: 1,
            };
            let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);

            let _ = SetWindowSubclass(hwnd, Some(titlebar_subclass_proc), SUBCLASS_ID, 0);

            // Force Windows to re-run WM_NCCALCSIZE immediately.
            let _ = SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }

        let zoomed = unsafe { IsZoomed(hwnd) } != 0;
        window.global::<TitleBarState>().set_maximized(zoomed);
    }

    fn set_max_button_visual(hovered: bool, pressed: bool) {
        let prev_h = MAX_HOVERED.swap(hovered, Ordering::Relaxed);
        let prev_p = MAX_PRESSED.swap(pressed, Ordering::Relaxed);
        if prev_h == hovered && prev_p == pressed {
            return;
        }
        if let Some(weak) = WINDOW_WEAK.get() {
            let weak = weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(w) = weak.upgrade() {
                    let s = w.global::<TitleBarState>();
                    s.set_max_hovered(hovered);
                    s.set_max_pressed(pressed);
                }
            });
        }
    }

    fn sync_maximized(maximized: bool) {
        if let Some(weak) = WINDOW_WEAK.get() {
            let weak = weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(w) = weak.upgrade() {
                    w.global::<TitleBarState>().set_maximized(maximized);
                }
            });
        }
    }

    fn sync_active(active: bool) {
        if let Some(weak) = WINDOW_WEAK.get() {
            let weak = weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(w) = weak.upgrade() {
                    w.global::<TitleBarState>().set_window_active(active);
                }
            });
        }
    }

    fn scale_for_hwnd(hwnd: HWND) -> f32 {
        let dpi = unsafe { GetDpiForWindow(hwnd) };
        if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 }
    }

    unsafe fn show_system_menu(hwnd: HWND, screen_x: i32, screen_y: i32) {
        let hmenu = GetSystemMenu(hwnd, 0);
        if hmenu.is_null() {
            return;
        }
        let zoomed = IsZoomed(hwnd) != 0;
        let set_item = |cmd: u32, enabled: bool| {
            EnableMenuItem(
                hmenu,
                cmd,
                MF_BYCOMMAND | if enabled { MF_ENABLED } else { MF_GRAYED },
            );
        };
        set_item(SC_RESTORE, zoomed);
        set_item(SC_MOVE, !zoomed);
        set_item(SC_SIZE, !zoomed);
        set_item(SC_MINIMIZE, true);
        set_item(SC_MAXIMIZE, !zoomed);
        set_item(SC_CLOSE, true);

        let cmd = TrackPopupMenu(
            hmenu,
            TPM_LEFTALIGN | TPM_TOPALIGN | TPM_RETURNCMD | TPM_RIGHTBUTTON,
            screen_x,
            screen_y,
            0,
            hwnd,
            std::ptr::null(),
        );
        if cmd != 0 {
            let _ = PostMessageW(hwnd, WM_SYSCOMMAND, cmd as WPARAM, 0);
        }
    }

    unsafe extern "system" fn titlebar_subclass_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        subclass_id: usize,
        _ref_data: usize,
    ) -> LRESULT {
        match msg {
            WM_NCCALCSIZE if wparam != 0 => {
                let params = &mut *(lparam as *mut NCCALCSIZE_PARAMS);
                let original_top = params.rgrc[0].top;
                let res = DefSubclassProc(hwnd, msg, wparam, lparam);
                if res != 0 {
                    return res;
                }
                let maximized = IsZoomed(hwnd) != 0;
                let dpi = GetDpiForWindow(hwnd).max(96);
                let frame_y =
                    GetSystemMetricsForDpi(SM_CYFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
                params.rgrc[0].top = adjust_nccalcsize_top(original_top, frame_y, maximized);
                return 0;
            }

            WM_NCHITTEST => {
                let default_hit = DefSubclassProc(hwnd, msg, wparam, lparam);

                // Multi-monitor coordinates can be negative: extract signed i16 values.
                let mut pt = POINT {
                    x: (lparam as i16) as i32,
                    y: ((lparam >> 16) as i16) as i32,
                };
                if ScreenToClient(hwnd, &mut pt) == 0 {
                    return default_hit;
                }
                let mut rect: RECT = mem::zeroed();
                if GetClientRect(hwnd, &mut rect) == 0 {
                    return default_hit;
                }
                let scale = scale_for_hwnd(hwnd);
                let maximized = IsZoomed(hwnd) != 0;

                // Preserve native left/right/bottom resize borders computed by Windows,
                // upgrading left/right near the top edge to diagonal top corners when normal.
                let corner_h = (super::CORNER_WIDTH_LOGICAL * scale).round().max(8.0) as i32;
                match default_hit as u32 {
                    HTLEFT => {
                        if !maximized && pt.y < corner_h {
                            return HTTOPLEFT as LRESULT;
                        }
                        return default_hit;
                    }
                    HTRIGHT => {
                        if !maximized && pt.y < corner_h {
                            return HTTOPRIGHT as LRESULT;
                        }
                        return default_hit;
                    }
                    HTBOTTOM | HTBOTTOMLEFT | HTBOTTOMRIGHT => {
                        return default_hit;
                    }
                    _ => {}
                }

                return match hit_test_client(pt.x, pt.y, rect.right, rect.bottom, scale, maximized) {
                    HitZone::TopLeft => HTTOPLEFT as LRESULT,
                    HitZone::TopRight => HTTOPRIGHT as LRESULT,
                    HitZone::Top => HTTOP as LRESULT,
                    HitZone::Caption => HTCAPTION as LRESULT,
                    // Return HTMAXBUTTON so Windows 11 shows the native Snap Layouts flyout.
                    HitZone::MaxButton => HTMAXBUTTON as LRESULT,
                    // Return HTCLIENT for Minimize and Close so Slint TouchArea handles hover/click.
                    HitZone::MinButton | HitZone::CloseButton | HitZone::Client => {
                        HTCLIENT as LRESULT
                    }
                };
            }

            WM_NCMOUSEMOVE => {
                if wparam as u32 == HTMAXBUTTON {
                    set_max_button_visual(true, MAX_PRESSED.load(Ordering::Relaxed));
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_NONCLIENT | TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut tme);
                    return 0;
                }
                set_max_button_visual(false, false);
            }

            WM_NCMOUSELEAVE => {
                set_max_button_visual(false, false);
            }

            WM_MOUSEMOVE => {
                if MAX_HOVERED.load(Ordering::Relaxed) || MAX_PRESSED.load(Ordering::Relaxed) {
                    set_max_button_visual(false, false);
                }
            }

            WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if wparam as u32 == HTMAXBUTTON => {
                set_max_button_visual(true, true);
                // Swallow so DefWindowProc does not paint classic Win32 caption chrome.
                return 0;
            }

            WM_NCLBUTTONUP if wparam as u32 == HTMAXBUTTON => {
                let was_pressed = MAX_PRESSED.load(Ordering::Relaxed);
                set_max_button_visual(true, false);
                if was_pressed {
                    let cmd = if IsZoomed(hwnd) != 0 { SW_RESTORE } else { SW_MAXIMIZE };
                    ShowWindow(hwnd, cmd);
                }
                return 0;
            }

            WM_NCRBUTTONUP if wparam as u32 == HTCAPTION => {
                let screen_x = (lparam as i16) as i32;
                let screen_y = ((lparam >> 16) as i16) as i32;
                show_system_menu(hwnd, screen_x, screen_y);
                return 0;
            }

            WM_SYSCOMMAND if (wparam & 0xFFF0) == SC_KEYMENU as usize && lparam == 0x20 => {
                let scale = scale_for_hwnd(hwnd);
                let mut pt = POINT {
                    x: 0,
                    y: (TITLEBAR_HEIGHT_LOGICAL * scale).round() as i32,
                };
                let _ = ClientToScreen(hwnd, &mut pt);
                show_system_menu(hwnd, pt.x, pt.y);
                return 0;
            }

            WM_SIZE => {
                let kind = wparam as u32;
                if kind == SIZE_MAXIMIZED || kind == SIZE_RESTORED {
                    sync_maximized(kind == SIZE_MAXIMIZED);
                }
            }

            WM_ACTIVATE => {
                let active = (wparam & 0xFFFF) as u32 != WA_INACTIVE;
                sync_active(active);
                if !active {
                    set_max_button_visual(false, false);
                }
            }

            WM_NCDESTROY => {
                ACTIVE_HWND.store(0, Ordering::Relaxed);
                let _ = RemoveWindowSubclass(hwnd, Some(titlebar_subclass_proc), subclass_id);
            }

            _ => {}
        }

        DefSubclassProc(hwnd, msg, wparam, lparam)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hit_test_identifies_caption_buttons_and_drag_region_at_1x() {
        let (w, h) = (1100, 720);
        // Drag region across sidebar & top bar
        assert_eq!(hit_test_client(20, 18, w, h, 1.0, false), HitZone::Caption);
        assert_eq!(hit_test_client(500, 18, w, h, 1.0, false), HitZone::Caption);
        assert_eq!(hit_test_client(w - 139, 18, w, h, 1.0, false), HitZone::Caption);

        // Right-hand 46px caption buttons: Minimize, Maximize, Close
        assert_eq!(hit_test_client(w - 138, 18, w, h, 1.0, false), HitZone::MinButton);
        assert_eq!(hit_test_client(w - 93, 18, w, h, 1.0, false), HitZone::MinButton);
        assert_eq!(hit_test_client(w - 92, 18, w, h, 1.0, false), HitZone::MaxButton);
        assert_eq!(hit_test_client(w - 47, 18, w, h, 1.0, false), HitZone::MaxButton);
        assert_eq!(hit_test_client(w - 46, 18, w, h, 1.0, false), HitZone::CloseButton);
        assert_eq!(hit_test_client(w - 1, 18, w, h, 1.0, false), HitZone::CloseButton);

        // Below title bar is normal client area
        assert_eq!(hit_test_client(500, 36, w, h, 1.0, false), HitZone::Client);
    }

    #[test]
    fn hit_test_handles_top_resize_edges_when_normal_and_fitts_law_when_maximized() {
        let (w, h) = (1100, 720);
        // Normal: top edge & corners are resize grips
        assert_eq!(hit_test_client(2, 2, w, h, 1.0, false), HitZone::TopLeft);
        assert_eq!(hit_test_client(500, 2, w, h, 1.0, false), HitZone::Top);
        assert_eq!(hit_test_client(w - 2, 2, w, h, 1.0, false), HitZone::TopRight);

        // Maximized: y=0 hits buttons & caption directly (Fitts's law, no resize strip)
        assert_eq!(hit_test_client(2, 0, w, h, 1.0, true), HitZone::Caption);
        assert_eq!(hit_test_client(w - 1, 0, w, h, 1.0, true), HitZone::CloseButton);
        assert_eq!(hit_test_client(w - 60, 0, w, h, 1.0, true), HitZone::MaxButton);
    }

    #[test]
    fn hit_test_scales_with_dpi() {
        for scale in [1.0f32, 1.25, 1.5, 1.75, 2.0, 2.5] {
            let w = (1100.0 * scale).round() as i32;
            let h = (720.0 * scale).round() as i32;
            let bar_h = (TITLEBAR_HEIGHT_LOGICAL * scale).round() as i32;
            let mid_y = bar_h / 2;
            assert_eq!(hit_test_client(400, bar_h - 1, w, h, scale, false), HitZone::Caption, "scale {scale}");
            assert_eq!(hit_test_client(400, bar_h, w, h, scale, false), HitZone::Client, "scale {scale}");
            let c1 = (CAPTION_BUTTON_WIDTH_LOGICAL * scale).round() as i32;
            let c2 = (2.0 * CAPTION_BUTTON_WIDTH_LOGICAL * scale).round() as i32;
            let c3 = (3.0 * CAPTION_BUTTON_WIDTH_LOGICAL * scale).round() as i32;
            assert_eq!(hit_test_client(w - 1, mid_y, w, h, scale, false), HitZone::CloseButton, "scale {scale}");
            assert_eq!(hit_test_client(w - c1, mid_y, w, h, scale, false), HitZone::CloseButton, "scale {scale}");
            assert_eq!(hit_test_client(w - c1 - 1, mid_y, w, h, scale, false), HitZone::MaxButton, "scale {scale}");
            assert_eq!(hit_test_client(w - c2, mid_y, w, h, scale, false), HitZone::MaxButton, "scale {scale}");
            assert_eq!(hit_test_client(w - c2 - 1, mid_y, w, h, scale, false), HitZone::MinButton, "scale {scale}");
            assert_eq!(hit_test_client(w - c3, mid_y, w, h, scale, false), HitZone::MinButton, "scale {scale}");
            assert_eq!(hit_test_client(w - c3 - 1, mid_y, w, h, scale, false), HitZone::Caption, "scale {scale}");
        }
    }

    #[test]
    fn nccalcsize_top_removes_caption_and_preserves_maximized_inset() {
        assert_eq!(adjust_nccalcsize_top(100, 8, false), 100);
        assert_eq!(adjust_nccalcsize_top(-8, 8, true), 0);
        assert_eq!(adjust_nccalcsize_top(-12, 12, true), 0);
    }

    #[test]
    fn resize_direction_parser_maps_all_eight_edges_and_corners() {
        use slint::winit_030::winit::window::ResizeDirection;
        assert_eq!(parse_resize_direction("n"), Some(ResizeDirection::North));
        assert_eq!(parse_resize_direction("s"), Some(ResizeDirection::South));
        assert_eq!(parse_resize_direction("e"), Some(ResizeDirection::East));
        assert_eq!(parse_resize_direction("w"), Some(ResizeDirection::West));
        assert_eq!(parse_resize_direction("nw"), Some(ResizeDirection::NorthWest));
        assert_eq!(parse_resize_direction("ne"), Some(ResizeDirection::NorthEast));
        assert_eq!(parse_resize_direction("sw"), Some(ResizeDirection::SouthWest));
        assert_eq!(parse_resize_direction("se"), Some(ResizeDirection::SouthEast));
        assert_eq!(parse_resize_direction(""), None);
        assert_eq!(parse_resize_direction("center"), None);
    }
}

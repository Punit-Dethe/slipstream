//! Native system tray icon (Windows). Degrades cleanly on non-Windows platforms.

use std::sync::Arc;

use anyhow::Result;

use crate::runtime::Runtime;

#[cfg(windows)]
pub fn run(runtime: Arc<Runtime>, has_ui: bool) -> Result<()> {
    use tray_icon::{
        menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem},
        Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent,
    };
    use windows_sys::Win32::{
        System::Threading::GetCurrentThreadId,
        UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi},
        UI::WindowsAndMessaging::{
            DispatchMessageW, FindWindowW, GetMessageW, PostQuitMessage, TranslateMessage, MSG,
            SM_CXSMICON, SM_CYSMICON,
        },
    };

    use crate::desktop_launch::open_desktop;

    let menu = Menu::new();
    let item_open = MenuItem::new("Open Slipstream", has_ui, None);
    #[cfg(feature = "shelf")]
    let item_shelf = MenuItem::new("Open shelf", runtime.shelf_ui.get().is_some(), None);
    let item_send = MenuItem::new("Send…", has_ui, None);
    let item_quit = MenuItem::new("Quit", true, None);

    menu.append(&item_open)?;
    #[cfg(feature = "shelf")]
    menu.append(&item_shelf)?;
    menu.append(&item_send)?;
    menu.append(&PredefinedMenuItem::separator())?;
    menu.append(&item_quit)?;

    let id_open = item_open.id().clone();
    #[cfg(feature = "shelf")]
    let id_shelf = item_shelf.id().clone();
    let id_send = item_send.id().clone();
    let id_quit = item_quit.id().clone();

    runtime.register_tray_thread(unsafe { GetCurrentThreadId() });

    // Match the taskbar's small-icon metrics and let Windows select the ICO frame.
    let size = unsafe {
        let taskbar = FindWindowW(windows_sys::w!("Shell_TrayWnd"), std::ptr::null());
        let dpi = GetDpiForWindow(taskbar);
        (dpi != 0).then(|| {
            (
                GetSystemMetricsForDpi(SM_CXSMICON, dpi) as u32,
                GetSystemMetricsForDpi(SM_CYSMICON, dpi) as u32,
            )
        })
    };
    // winresource assigns ID 1 to the application's icon group.
    let icon = Icon::from_resource(1, size)?;

    let _tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("Slipstream")
        .with_icon(icon)
        .build()?;

    let rt_menu = runtime.clone();
    #[cfg(feature = "shelf")]
    let slint_loop = runtime.shelf_ui.get().is_some();
    MenuEvent::set_event_handler(Some(Arc::new(move |ev: MenuEvent| {
        #[cfg(feature = "shelf")]
        if ev.id == id_shelf {
            if rt_menu.with_shelf_settings(|s| s.enabled) {
                if let Some(ui) = rt_menu.shelf_ui.get() {
                    ui.toggle();
                }
            }
            return;
        }
        if ev.id == id_open {
            if has_ui {
                open_desktop(&rt_menu.ui_url, Some("library"));
            }
        } else if ev.id == id_send {
            if has_ui {
                open_desktop(&rt_menu.ui_url, Some("send"));
            }
        } else if ev.id == id_quit {
            rt_menu.request_shutdown();
            #[cfg(feature = "shelf")]
            if slint_loop {
                let _ = cloudwind_shelf_ui::slint::quit_event_loop();
                return;
            }
            unsafe { PostQuitMessage(0) };
        }
    })));

    let rt_click = runtime.clone();
    TrayIconEvent::set_event_handler(Some(move |ev: TrayIconEvent| {
        if let TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } = ev
        {
            if has_ui {
                open_desktop(&rt_click.ui_url, Some("library"));
            }
        }
    }));

    #[cfg(feature = "shelf")]
    if slint_loop {
        use cloudwind_shelf_ui::slint;

        // Quit when shutdown is requested from another thread (local API, Ctrl+C). The watcher
        // stays registered until the process exits; quitting twice is harmless.
        let watched = Arc::downgrade(&runtime);
        runtime.watch_settings(move || {
            let Some(runtime) = watched.upgrade() else {
                return false;
            };
            if runtime.is_shutdown() {
                let _ = slint::quit_event_loop();
            }
            true
        });
        // Catch a request made before the loop started (starting the loop clears a quit).
        let early = runtime.clone();
        slint::Timer::single_shot(std::time::Duration::ZERO, move || {
            if early.is_shutdown() {
                let _ = slint::quit_event_loop();
            }
        });
        return Ok(slint::run_event_loop_until_quit()?);
    }

    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
            let _ = runtime.take_tray_autostart_dirty();
            if runtime.is_shutdown() {
                break;
            }
        }
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn run(runtime: Arc<Runtime>, _has_ui: bool) -> Result<()> {
    // Non-Windows platforms run headless until terminated.
    while !runtime.is_shutdown() {
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    Ok(())
}

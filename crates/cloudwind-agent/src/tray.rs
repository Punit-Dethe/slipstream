//! System tray and desktop event loop.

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
        .with_menu_on_left_click(false)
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
                open_desktop(&rt_menu, Some("library"));
            }
        } else if ev.id == id_send {
            if has_ui {
                open_desktop(&rt_menu, Some("send"));
            }
        } else if ev.id == id_quit {
            crate::desktop_launch::close_desktop(&rt_menu);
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
                open_desktop(&rt_click, Some("library"));
            }
        }
    }));

    #[cfg(feature = "shelf")]
    if slint_loop {
        return run_shelf_loop(&runtime);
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
    #[cfg(all(target_os = "linux", feature = "shelf"))]
    if runtime.shelf_ui.get().is_some() {
        let _tray = crate::linux_tray::LinuxTray::start(runtime.clone(), _has_ui);
        crate::linux_remote::serve(&runtime, _has_ui);
        return run_shelf_loop(&runtime);
    }
    #[cfg(all(target_os = "macos", feature = "shelf"))]
    if runtime.shelf_ui.get().is_some() {
        use std::{cell::RefCell, rc::Rc, time::Duration};

        let status = Rc::new(RefCell::new(None));
        let status_slot = status.clone();
        let tray_runtime = runtime.clone();
        cloudwind_shelf_ui::slint::Timer::single_shot(Duration::ZERO, move || {
            match macos_tray(tray_runtime.clone(), _has_ui) {
                Ok(tray) => *status_slot.borrow_mut() = Some(tray),
                Err(error) => {
                    tray_runtime.record_error(format!("Status menu unavailable: {error:#}"))
                }
            }
        });
        return run_shelf_loop(&runtime);
    }

    while !runtime.is_shutdown() {
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    Ok(())
}

#[cfg(all(feature = "shelf", any(windows, target_os = "macos", target_os = "linux")))]
fn run_shelf_loop(runtime: &Arc<Runtime>) -> Result<()> {
    use cloudwind_shelf_ui::slint;

    // Quit when shutdown is requested from another thread (local API, Ctrl+C). The watcher
    // stays registered until the process exits; quitting twice is harmless.
    let watched = Arc::downgrade(runtime);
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
    Ok(slint::run_event_loop_until_quit()?)
}

#[cfg(all(target_os = "macos", feature = "shelf"))]
fn macos_tray(runtime: Arc<Runtime>, has_ui: bool) -> Result<tray_icon::TrayIcon> {
    use crate::desktop_launch::open_desktop;
    use objc2_app_kit::{NSEvent, NSEventModifierFlags};
    use tray_icon::{
        menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem},
        Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent,
    };

    let tray = objc2::rc::autoreleasepool(|_| -> Result<tray_icon::TrayIcon> {
        let menu = Menu::new();
        let desktop = MenuItem::new("Open Slipstream", has_ui, None);
        let shelf = MenuItem::new("Open shelf", true, None);
        let send = MenuItem::new("Send…", has_ui, None);
        let quit = MenuItem::new("Quit", true, None);
        menu.append_items(&[&desktop, &shelf, &send, &PredefinedMenuItem::separator(), &quit])?;
        let desktop_id = desktop.id().clone();
        let shelf_id = shelf.id().clone();
        let send_id = send.id().clone();
        let quit_id = quit.id().clone();
        let logo = image::load_from_memory(include_bytes!(
            "../../../assets/brand/slipstream-icon-64.png"
        ))?
        .resize_exact(36, 36, image::imageops::FilterType::Triangle)
        .into_rgba8();
        let icon = Icon::from_rgba(logo.into_raw(), 36, 36)?;
        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .with_tooltip("Slipstream")
            .with_icon(icon)
            .build()?;
        let rt_menu = runtime.clone();
        MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
            if event.id == desktop_id {
                if has_ui {
                    open_desktop(&rt_menu, Some("library"));
                }
            } else if event.id == shelf_id {
                if rt_menu.with_shelf_settings(|s| s.enabled) {
                    if let Some(ui) = rt_menu.shelf_ui.get() {
                        ui.toggle();
                    }
                }
            } else if event.id == send_id {
                if has_ui {
                    open_desktop(&rt_menu, Some("send"));
                }
            } else if event.id == quit_id {
                crate::desktop_launch::close_desktop(&rt_menu);
                rt_menu.request_shutdown();
                let _ = cloudwind_shelf_ui::slint::quit_event_loop();
            }
        })));
        let rt_click = runtime.clone();
        TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
            if has_ui
                && matches!(event, TrayIconEvent::Click {
                    button: MouseButton::Left, button_state: MouseButtonState::Down, ..
                })
                && !NSEvent::modifierFlags_class().contains(NSEventModifierFlags::Control)
            {
                open_desktop(&rt_click, Some("library"));
            }
        }));
        Ok(tray)
    })?;
    runtime.note_background_activity();
    Ok(tray)
}

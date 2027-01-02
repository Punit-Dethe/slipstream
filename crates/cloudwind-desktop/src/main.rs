//! Cloudwind desktop app. Usage: `cloudwind-desktop [--api http://127.0.0.1:PORT] [--page library|send|settings|shortcuts|welcome|update]`
//! The agent launches it (tray "Open Cloudwind") with `--api` pointing at its local API.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod api;
mod brand;
mod computers;
mod devices;
mod pixels;
mod library;
mod notifications;
mod prefs;
mod send;
mod settings;
mod setup;
mod cloud_backup;
mod copy_dialog;
mod single_instance;
mod titlebar;
mod update;
mod welcome;
mod window_size;
#[cfg(test)]
mod accessibility_tests;

use std::time::Duration;
use slint::{Timer, TimerMode};

slint::include_modules!();

const DEFAULT_API: &str = "http://127.0.0.1:47616";

fn main() -> anyhow::Result<()> {
    #[cfg(target_os = "linux")]
    cloudwind_platform::linux::init_x11_scale_env();

    let mut api_base = DEFAULT_API.to_string();
    let mut page = String::from("library");
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--api" => api_base = args.next().unwrap_or(api_base),
            "--page" => page = args.next().unwrap_or(page),
            "--token-file" => {
                if let Some(path) = args.next() {
                    api::set_token_file(path.into());
                }
            }
            _ => {}
        }
    }
    let page = single_instance::normalize_page(&page).to_string();
    #[cfg(unix)]
    let first_is_small = window_size::is_small(&page);
    let api = api::Api::new(api_base.clone());

    #[allow(unused_mut)]
    let Some(mut _single_guard) = single_instance::try_acquire_or_activate(&page) else {
        if page != single_instance::QUIT {
            cloud_backup::opened(&api);
        }
        return Ok(());
    };
    if page == single_instance::QUIT {
        return Ok(());
    }
    let opened_api = api.clone();
    std::thread::spawn(move || cloud_backup::opened(&opened_api));

    #[cfg(windows)]
    {
        use slint::winit_030::winit::platform::windows::WindowAttributesExtWindows;
        // Disable winit's built-in file-only drop target so cloudwind-platform's full OLE
        // drop target (files, text, links, and images) owns the window.
        slint::BackendSelector::new()
            .backend_name("winit".into())
            .with_winit_custom_application_handler(window_size::Startup)
            .with_winit_window_attributes_hook(|attrs| attrs.with_drag_and_drop(false))
            .select()?;
    }

    #[cfg(target_os = "macos")]
    {
        use slint::winit_030::winit::{
            event_loop::EventLoop,
            platform::macos::{
                ActivationPolicy, EventLoopBuilderExtMacOS, WindowAttributesExtMacOS,
            },
            window::Theme,
        };
        // The background agent runs as an LSUIElement menu-bar app, while the on-demand desktop
        // window runs as a Regular app so it appears in the Dock only while open.
        let mut builder = EventLoop::<slint::winit_030::SlintEvent>::with_user_event();
        builder
            .with_activation_policy(ActivationPolicy::Regular)
            .with_default_menu(true)
            .with_activate_ignoring_other_apps(true);
        slint::BackendSelector::new()
            .backend_name("winit".into())
            .with_winit_event_loop_builder(builder)
            .with_winit_custom_application_handler(window_size::Startup)
            .with_winit_window_attributes_hook(move |attrs| {
                attrs
                    .with_theme(Some(if first_is_small { Theme::Light } else { Theme::Dark }))
                    .with_titlebar_transparent(true)
                    .with_fullsize_content_view(true)
                    .with_title_hidden(true)
            })
            .select()?;
    }

    #[cfg(target_os = "linux")]
    {
        use slint::winit_030::winit::{
            event_loop::EventLoop,
            platform::{wayland::WindowAttributesExtWayland, x11::EventLoopBuilderExtX11},
            window::Theme,
        };
        let mut builder = EventLoop::<slint::winit_030::SlintEvent>::with_user_event();
        if cloudwind_platform::linux::drops_need_x11() {
            builder.with_x11();
        }
        slint::BackendSelector::new()
            .backend_name("winit".into())
            .with_winit_event_loop_builder(builder)
            .with_winit_custom_application_handler(window_size::Startup)
            .with_winit_window_attributes_hook(move |attrs| {
                attrs
                    .with_decorations(false)
                    .with_resizable(true)
                    .with_title("Perch")
                    .with_name("app.slipstream.agent", "slipstream")
                    .with_theme(Some(if first_is_small { Theme::Light } else { Theme::Dark }))
            })
            .select()?;
        // The hook above is for the first window only (see `raise_wayland_window`).
        slint::set_xdg_app_id("app.slipstream.agent")?;
    }

    let library_backend = std::sync::Arc::new(library::HttpBackend::new(&api_base));
    let window = MainWindow::new()?;
    brand::attach(&window);
    window.set_agent_offline(!api.is_agent_reachable());
    {
        let weak = window.as_weak();
        window.on_start_agent(move || {
            if let Some(window) = weak.upgrade() {
                let started = start_agent();
                if let Err(err) = &started {
                    eprintln!("could not start Perch: {err:#}");
                }
                window.set_agent_message(
                    if started.is_ok() { "Starting…" } else { AGENT_NOT_STARTED }.into(),
                );
                let weak = window.as_weak();
                Timer::single_shot(Duration::from_secs(20), move || {
                    if let Some(window) = weak.upgrade().filter(|w| w.get_agent_offline()) {
                        window.set_agent_message(AGENT_NOT_STARTED.into());
                    }
                });
            }
        });
    }
    window_size::first(&window, &page);
    notifications::attach(&window);
    apply_motion_preference(&window);
    prefs::attach(&window);
    show_page(&window, &page);

    let library_controller = std::rc::Rc::new(std::cell::OnceCell::new());

    titlebar::attach(&window);
    send::attach(&window, api.clone());
    devices::attach(&window, api.clone());
    computers::attach(&window, api.clone());
    settings::attach(&window, api.clone());
    cloud_backup::attach(&window, api.clone());

    {
        let weak = window.as_weak();
        let in_setup = std::cell::Cell::new(false);
        let library_controller = library_controller.clone();
        let api = api.clone();
        window.on_page_changed(move |next| {
            let Some(w) = weak.upgrade() else { return };
            let setup = next == welcome::PAGE;
            let card = next == update::PAGE;
            #[cfg(any(windows, target_os = "linux"))]
            setup::drops::set_welcome(setup || card);
            let was_setup = in_setup.replace(setup);
            if setup && !was_setup {
                settings::setup_entering(&w);
                welcome::enter(&w, api.clone());
            } else if was_setup && !setup {
                computers::close_add();
                welcome::leave(&w);
                settings::setup_left();
            }
            if card {
                update::enter(&w, api.clone());
            } else {
                update::leave(&w);
            }
            if !setup && !card {
                library_controller.get_or_init(|| {
                    library::install(&w, library_backend.clone(), library::event_loop_poster())
                });
            }
            window_size::page_shown(&w, &next);
            let state = w.global::<SettingsState>();
            if state.get_recording() {
                state.invoke_set_recording(false);
            }
            let online = !w.get_agent_offline();
            computers::set_visible(online && (next == "send" || (setup && welcome::on_devices(&w))));
            if next != "library" {
                library::leaving();
            }
            if !online { return; }
            update::refresh(&w, &api);
            match next.as_str() {
                "send" => {
                    send::refresh(&w);
                    settings::refresh(&w);
                    devices::refresh(&w);
                    cloud_backup::refresh(&w);
                    library::refresh_sync();
                }
                "settings" | welcome::PAGE => settings::refresh(&w),
                update::PAGE => {}
                _ => {
                    library::entering();
                    cloud_backup::refresh(&w);
                }
            }
        });
    }

    // Where the card of a new version was opened. Otherwise it was all that was asked for.
    let before = std::rc::Rc::new(std::cell::RefCell::new(String::new()));
    let back = before.clone();
    update::attach(&window, api.clone(), move |window| {
        let back = back.take();
        if back.is_empty() {
            close_window(window);
        } else {
            go_to(window, &back);
        }
    });
    {
        let weak = window.as_weak();
        window.global::<UpdateState>().on_open(move || {
            if let Some(window) = weak.upgrade() {
                before.replace(window.get_page().into());
                go_to(&window, update::PAGE);
            }
        });
    }

    // Opened again from Settings: that is where it ends, too.
    let again = std::rc::Rc::new(std::cell::Cell::new(false));
    let from_settings = again.clone();
    welcome::attach(&window, move |window, library| {
        if window.get_page() == welcome::PAGE {
            let again = from_settings.take();
            if library || again {
                go_to(window, if library { "library" } else { "settings" });
            } else {
                close_window(window);
            }
        }
    });
    {
        let weak = window.as_weak();
        window.global::<SettingsState>().on_run_setup(move || {
            if let Some(window) = weak.upgrade() {
                again.set(true);
                go_to(&window, welcome::PAGE);
            }
        });
    }
    {
        let weak = window.as_weak();
        window.global::<SettingsState>().on_cloud_review_switch(move || {
            if let Some(w) = weak.upgrade().filter(|w| w.get_page() == welcome::PAGE
                && w.global::<SettingsState>().get_cloud_switching()) {
                w.global::<SyncState>().set_drive_panel("more".into());
                go_to(&w, "send");
            }
        });
    }

    // Trigger initial data load if launched directly on Send or Settings.
    window.invoke_page_changed(window.get_page());

    let poll_timer = Timer::default();
    let beats = std::cell::Cell::new(0u32);
    {
        let api = api.clone();
        let weak = window.as_weak();
        poll_timer.start(TimerMode::Repeated, Duration::from_secs(2), move || {
            let Some(w) = weak.upgrade() else { return };
            if w.get_agent_offline() {
                let api = api.clone();
                let weak = weak.clone();
                std::thread::spawn(move || {
                    if api.is_agent_reachable() {
                        let _ = weak.upgrade_in_event_loop(|w| {
                            w.set_agent_offline(false);
                            library::refresh_after_reconnect();
                            w.invoke_page_changed(w.get_page());
                        });
                    }
                });
                return;
            }
            if api::seems_stopped() {
                let api = api.clone();
                let weak = weak.clone();
                std::thread::spawn(move || {
                    if !api.is_agent_reachable() {
                        let _ = weak.upgrade_in_event_loop(|w| {
                            w.set_agent_message("Start it again to manage your devices and settings.".into());
                            w.set_agent_offline(true);
                            if w.get_page() == welcome::PAGE {
                                w.global::<SettingsState>().set_settings_loaded(false);
                            }
                            computers::set_visible(false);
                        });
                    }
                });
                return;
            }
            match w.get_page().as_str() {
                "send" => {
                    send::refresh(&w);
                    devices::refresh(&w);
                    cloud_backup::refresh(&w);
                }
                "settings" => {
                    settings::refresh_activity(&w, api.clone());
                    update::refresh(&w, &api);
                }
                update::PAGE => {}
                welcome::PAGE => {
                    if !w.global::<SettingsState>().get_settings_loaded() {
                        settings::refresh(&w);
                    }
                    if welcome::on_devices(&w) {
                        devices::refresh(&w);
                        cloud_backup::refresh(&w);
                    }
                }
                _ => {
                    // The cards follow by themselves; this is only the state of the devices.
                    beats.set(beats.get().wrapping_add(1));
                    if beats.get() % 5 == 0 {
                        library::refresh_status();
                        cloud_backup::refresh(&w);
                        update::refresh(&w, &api);
                    }
                }
            }
        });
    }

    // winit only knows file drops on X11 and none on Wayland: take text, links and pictures too.
    #[cfg(target_os = "linux")]
    {
        cloudwind_platform::linux::set_ui_runner(|work| {
            let _ = slint::invoke_from_event_loop(work);
        });
        let sink = setup::drops::Guarded(send::create_drop_sink(&window, api.clone()));
        DROP_SINK.set(Some(std::sync::Arc::new(sink)));
        register_drops(&window);
    }

    #[cfg(windows)]
    let _drop_guard_slot = {
        use std::{cell::RefCell, rc::Rc};
        use slint::winit_030::WinitWindowAccessor;

        let slot: Rc<RefCell<Option<cloudwind_platform::DropGuard>>> = Rc::new(RefCell::new(None));
        let slot_bg = slot.clone();
        let win_bg = window.clone_strong();
        let api_bg = api.clone();
        let _ = slint::spawn_local(async move {
            if let Ok(winit) = win_bg.window().winit_window().await {
                if let Ok(handle) = cloudwind_platform::ShelfWindowHandle::from_window(winit.as_ref()) {
                    if let Some(hwnd) = handle.hwnd() {
                        titlebar::install_hwnd_hook(hwnd, &win_bg);
                        let weak_act = win_bg.as_weak();
                        single_instance::install_activate_hook(hwnd, move |target_page| {
                            let weak = weak_act.clone();
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(w) = weak.upgrade() {
                                    go_to(&w, target_page);
                                }
                            });
                        });
                    }
                    let sink = setup::drops::Guarded(send::create_drop_sink(&win_bg, api_bg));
                    let sink = std::sync::Arc::new(sink);
                    if let Ok(guard) = cloudwind_platform::register_drop_target(&handle, sink) {
                        *slot_bg.borrow_mut() = Some(guard);
                    }
                }
            }
        });
        slot
    };

    #[cfg(target_os = "macos")]
    {
        use slint::winit_030::WinitWindowAccessor;

        let win_bg = window.clone_strong();
        let _ = slint::spawn_local(async move {
            if let Ok(winit) = win_bg.window().winit_window().await {
                titlebar::install_macos_chrome(winit.as_ref());
            }
        });
    }

    {
        use slint::winit_030::{EventResult, WinitWindowAccessor};

        // Unix (Linux & macOS): a second launch raises this window over the single-instance socket.
        #[cfg(unix)]
        {
            let weak_act = window.as_weak();
            _single_guard.install_activate_hook(move |target_page, _token| {
                let weak = weak_act.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(w) = weak.upgrade() {
                        w.window().set_minimized(false);
                        #[cfg(target_os = "linux")]
                        let setup_changed = window_size::is_small(&w.get_page()) != window_size::is_small(target_page);
                        go_to(&w, target_page);
                        w.window().with_winit_window(|ww| {
                            #[cfg(target_os = "macos")]
                            titlebar::raise_macos_window(ww);
                            ww.focus_window();
                        });
                        #[cfg(target_os = "linux")]
                        raise_wayland_window(&w, _token, setup_changed);
                    }
                });
            });
        }

        let weak = window.as_weak();
        let lib_for_events = library_controller.clone();
        let modifiers = std::cell::Cell::new(Default::default());
        window.window().on_winit_window_event(move |_, event| {

            if let Some(w) = weak.upgrade() {
                use slint::winit_030::winit::event::WindowEvent;
                if let WindowEvent::ScaleFactorChanged { scale_factor, .. } = event {
                    if let Some(library) = lib_for_events.get() {
                        library.set_scale(*scale_factor as f32);
                    }
                }
                if matches!(event, WindowEvent::Resized(_) | WindowEvent::Moved(_)) {
                    window_size::remember_normal(&w);
                }
                if let WindowEvent::CursorMoved { position, .. } = event {
                    let at = position.to_logical::<f32>(w.window().scale_factor().into());
                    match w.get_page().as_str() {
                        welcome::PAGE => welcome::pointer(at.x, at.y),
                        update::PAGE => update::pointer(at.x, at.y),
                        _ => {}
                    }
                }
                let mut current = modifiers.get();
                let captured = settings::handle_shortcut_event(&w, event, &mut current);
                modifiers.set(current);
                if captured {
                    return EventResult::PreventDefault;
                }
                #[cfg(target_os = "macos")]
                if w.get_page() == "send" {
                    use slint::winit_030::winit::event::WindowEvent;
                    let send = w.global::<SendState>();
                    match event {
                        WindowEvent::HoveredFile(_) => send.set_drag_active(true),
                        WindowEvent::HoveredFileCancelled => send.set_drag_active(false),
                        WindowEvent::DroppedFile(path) => {
                            send.set_drag_active(false);
                            send.invoke_send_file(path.to_string_lossy().as_ref().into());
                        }
                        _ => {}
                    }
                }
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                match event {
                    #[cfg(target_os = "linux")]
                    slint::winit_030::winit::event::WindowEvent::Resized(size) => {
                        // Slint's own answer is one event behind.
                        let maximized = w.window().with_winit_window(|w| w.is_maximized());
                        let maximized = maximized.unwrap_or_default();
                        if !maximized && size.width > 0 && size.height > 0 {
                            NORMAL_SIZE.set(Some(slint::PhysicalSize::new(size.width, size.height)));
                        }
                        w.global::<TitleBarState>().set_maximized(maximized);
                    }
                    slint::winit_030::winit::event::WindowEvent::Focused(active) => {
                        w.global::<TitleBarState>().set_window_active(*active);
                    }
                    _ => {}
                }
            }
            EventResult::Propagate
        });
    }

    {
        let weak = window.as_weak();
        window.window().on_close_requested(move || {
            if let Some(w) = weak.upgrade() {
                prepare_close(&w);
            }
            // Wayland can briefly hide the window to raise it again.
            #[cfg(target_os = "linux")]
            let _ = slint::quit_event_loop();
            slint::CloseRequestResponse::HideWindow
        });
    }
    #[cfg(not(target_os = "linux"))]
    window.run()?;
    #[cfg(target_os = "linux")]
    {
        window.show()?;
        slint::run_event_loop_until_quit()?;
    }
    prepare_close(&window);
    library::finish();
    computers::finish();
    settings::finish();
    welcome::finish();
    Ok(())
}

fn go_to(window: &MainWindow, page: &str) {
    show_page(window, page);
    window.invoke_page_changed(window.get_page());
}

fn prepare_close(window: &MainWindow) {
    if window.get_page() == welcome::PAGE {
        welcome::leave(window);
        settings::setup_left();
    }
    update::leave(window);
    computers::set_visible(false);
    if window.global::<SettingsState>().get_recording() {
        window.global::<SettingsState>().invoke_set_recording(false);
    }
}

fn close_window(window: &MainWindow) {
    prepare_close(window);
    let _ = window.hide();
    let _ = slint::quit_event_loop();
}

#[cfg(target_os = "linux")]
thread_local! {
    /// The size of the window while it is not maximised.
    static NORMAL_SIZE: std::cell::Cell<Option<slint::PhysicalSize>> =
        const { std::cell::Cell::new(None) };
    static DROP_SINK: std::cell::RefCell<Option<std::sync::Arc<dyn cloudwind_platform::DropSink>>> =
        const { std::cell::RefCell::new(None) };
    static DROP_GUARD: std::cell::RefCell<Option<cloudwind_platform::DropGuard>> =
        const { std::cell::RefCell::new(None) };
}

/// winit cannot bring a Wayland window to the front. A window that is opened comes to the front,
/// so ours is closed and opened again, with everything in it as it was.
#[cfg(target_os = "linux")]
fn raise_wayland_window(window: &MainWindow, token: Option<String>, setup_changed: bool) {
    use slint::winit_030::WinitWindowAccessor;
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let behind = window.window().with_winit_window(|w| {
        !w.has_focus()
            && matches!(w.window_handle().map(|handle| handle.as_raw()), Ok(RawWindowHandle::Wayland(_)))
    });
    if behind == Some(true) {
        let maximized = window.window().is_maximized();
        DROP_GUARD.take();
        let _ = window.hide();
        // The new window would start with the first size again.
        let size = if setup_changed { window_size::last_resize() } else { NORMAL_SIZE.get() };
        if let Some(size) = size {
            window.window().set_size(size);
        }
        if maximized {
            // Slint hands only a change on to the new window.
            window.window().set_maximized(false);
            window.window().set_maximized(true);
        }
        if let Some(token) = token {
            // Slint reads it when it makes the window, and removes it.
            std::env::set_var("XDG_ACTIVATION_TOKEN", token);
        }
        let _ = window.show();
        register_drops(window);
    }
}

/// Take drops with the window that is there now, or the next one.
#[cfg(target_os = "linux")]
fn register_drops(window: &MainWindow) {
    use slint::winit_030::WinitWindowAccessor;
    let window = window.clone_strong();
    let _ = slint::spawn_local(async move {
        let Ok(winit) = window.window().winit_window().await else {
            return;
        };
        cloudwind_platform::linux::attach_display(winit.as_ref());
        let handle = cloudwind_platform::ShelfWindowHandle::from_window(winit.as_ref());
        if let (Ok(handle), Some(sink)) = (handle, DROP_SINK.with_borrow(Clone::clone)) {
            match cloudwind_platform::register_drop_target(&handle, sink) {
                Ok(guard) => DROP_GUARD.set(Some(guard)),
                Err(error) => eprintln!("Drops on the Send page: {error}"),
            }
        }
    });
}

fn apply_motion_preference(window: &MainWindow) {
    use slint::ComponentHandle;
    #[cfg(windows)]
    window.global::<Theme>().set_reduced_motion(!cloudwind_platform::client_area_animations());
    #[cfg(target_os = "macos")]
    window.global::<Theme>().set_reduced_motion(
        objc2_app_kit::NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion(),
    );
    #[cfg(target_os = "linux")]
    {
        let weak = window.as_weak();
        std::thread::spawn(move || {
            let reduced = std::process::Command::new("gsettings")
                .args(["get", "org.gnome.desktop.interface", "enable-animations"])
                .output().is_ok_and(|result| result.status.success()
                    && String::from_utf8_lossy(&result.stdout).trim() == "false");
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(window) = weak.upgrade() {
                    window.global::<Theme>().set_reduced_motion(reduced);
                }
            });
        });
    }
}

const AGENT_NOT_STARTED: &str =
    "Perch didn't start. Try again, or restart the computer if it happens again.";

fn start_agent() -> anyhow::Result<()> {
    let mut exe = std::env::current_exe()?;
    exe.set_file_name(if cfg!(windows) { "cloudwind-app.exe" } else { "cloudwind-app" });
    let child = std::process::Command::new(exe).spawn()?;
    #[cfg(unix)]
    std::thread::spawn(move || {
        let mut child = child;
        let _ = child.wait();
    });
    #[cfg(not(unix))]
    drop(child);
    Ok(())
}

/// Switch to `page`; `shortcuts` is Settings opened on its Shortcuts category.
fn show_page(window: &MainWindow, page: &str) {
    if page == "shortcuts" {
        window.global::<SettingsState>().set_category("Shortcuts".into());
        window.set_page("settings".into());
    } else if page == "devices" || page == "send" {
        window.set_page("send".into());
    } else if page == "settings" || window_size::is_small(page) {
        window.set_page(page.into());
    } else {
        window.set_page("library".into());
    }
}

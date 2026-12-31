//! Lightweight Linux system tray / status indicator via D-Bus
//! `org.kde.StatusNotifierItem` + `com.canonical.dbusmenu`.
//!
//! Avoids GTK3 / Qt / `libayatana-appindicator3` (zero extra shared libraries and zero
//! idle threads when no D-Bus session bus is present). On Ubuntu 24.04 GNOME Desktop,
//! works natively through the default Ubuntu AppIndicators extension; on KDE Plasma,
//! XFCE, Waybar, and Sway, works through their StatusNotifierHost implementations.
//! On vanilla GNOME without an AppIndicator extension (or headless / openbox sessions),
//! probes `org.kde.StatusNotifierWatcher` once (plus one short retry for login autostart
//! races) and exits cleanly so zero tray or `zbus::Connection` threads stay resident.

#[cfg(all(target_os = "linux", feature = "shelf"))]
mod imp {
    use std::{
        collections::HashMap,
        sync::{Arc, Condvar, Mutex, OnceLock},
        thread::{self, JoinHandle},
        time::Duration,
    };

    use anyhow::Result;
    use futures_lite::{future, StreamExt};
    use zbus::{
        zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, StructureBuilder, Value},
        Connection, Proxy,
    };

    use crate::{desktop_launch::open_desktop, runtime::Runtime};

    const WATCHER_BUS: &str = "org.kde.StatusNotifierWatcher";
    const WATCHER_PATH: &str = "/StatusNotifierWatcher";
    const WATCHER_IFACE: &str = "org.kde.StatusNotifierWatcher";
    const ITEM_PATH: &str = "/StatusNotifierItem";
    const MENU_PATH: &str = "/MenuBar";

    const ID_ROOT: i32 = 0;
    const ID_OPEN: i32 = 1;
    const ID_SHELF: i32 = 2;
    const ID_SEND: i32 = 3;
    const ID_SEP: i32 = 4;
    const ID_QUIT: i32 = 5;

    pub(crate) struct LinuxTray {
        stop: async_channel::Sender<()>,
        stop_wait: Arc<(Mutex<bool>, Condvar)>,
        thread: Option<JoinHandle<()>>,
    }

    impl LinuxTray {
        pub(crate) fn start(runtime: Arc<Runtime>, has_ui: bool) -> Option<Self> {
            // Fast check: do not initialize zbus / async-io in headless sessions without a bus.
            if !crate::xdg::has_session_bus() {
                return None;
            }
            let (stop, stopped) = async_channel::bounded(1);
            let stop_wait = Arc::new((Mutex::new(false), Condvar::new()));
            let stop_wait_thread = Arc::clone(&stop_wait);
            let thread = thread::Builder::new()
                .name("shelf-linux-tray".into())
                .stack_size(256 * 1024)
                .spawn(move || {
                    run_tray_thread(runtime, has_ui, stopped, stop_wait_thread);
                })
                .ok()?;
            Some(Self {
                stop,
                stop_wait,
                thread: Some(thread),
            })
        }
    }

    impl Drop for LinuxTray {
        fn drop(&mut self) {
            self.stop.close();
            {
                let (lock, cv) = &*self.stop_wait;
                if let Ok(mut done) = lock.lock() {
                    *done = true;
                    cv.notify_all();
                }
            }
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    struct StatusNotifierItem {
        runtime: Arc<Runtime>,
        has_ui: bool,
        pixmap: OnceLock<Vec<(i32, i32, Vec<u8>)>>,
    }

    impl StatusNotifierItem {
        fn new(runtime: Arc<Runtime>, has_ui: bool) -> Self {
            Self {
                runtime,
                has_ui,
                pixmap: OnceLock::new(),
            }
        }

        fn icon_pixmaps(&self) -> Vec<(i32, i32, Vec<u8>)> {
            self.pixmap
                .get_or_init(|| decode_tray_icon_argb32().into_iter().collect())
                .clone()
        }
    }

    #[zbus::interface(name = "org.kde.StatusNotifierItem")]
    impl StatusNotifierItem {
        #[zbus(property)]
        fn category(&self) -> &str {
            "ApplicationStatus"
        }

        #[zbus(property)]
        fn id(&self) -> &str {
            "app.slipstream.agent"
        }

        #[zbus(property)]
        fn title(&self) -> &str {
            "Slipstream"
        }

        #[zbus(property)]
        fn status(&self) -> &str {
            "Active"
        }

        #[zbus(property)]
        fn window_id(&self) -> u32 {
            0
        }

        #[zbus(property)]
        fn icon_name(&self) -> &str {
            "app.slipstream.agent"
        }

        #[zbus(property)]
        fn icon_theme_path(&self) -> &str {
            ""
        }

        #[zbus(property)]
        fn icon_pixmap(&self) -> Vec<(i32, i32, Vec<u8>)> {
            self.icon_pixmaps()
        }

        #[zbus(property)]
        fn overlay_icon_name(&self) -> &str {
            ""
        }

        #[zbus(property)]
        fn overlay_icon_pixmap(&self) -> Vec<(i32, i32, Vec<u8>)> {
            Vec::new()
        }

        #[zbus(property)]
        fn attention_icon_name(&self) -> &str {
            ""
        }

        #[zbus(property)]
        fn attention_icon_pixmap(&self) -> Vec<(i32, i32, Vec<u8>)> {
            Vec::new()
        }

        #[zbus(property)]
        fn attention_movie_name(&self) -> &str {
            ""
        }

        #[zbus(property)]
        fn tool_tip(&self) -> (String, Vec<(i32, i32, Vec<u8>)>, String, String) {
            (
                String::new(),
                Vec::new(),
                "Slipstream".to_owned(),
                "Clipboard shelf and LAN transfer".to_owned(),
            )
        }

        #[zbus(property)]
        fn item_is_menu(&self) -> bool {
            false
        }

        #[zbus(property)]
        fn menu(&self) -> OwnedObjectPath {
            ObjectPath::from_static_str_unchecked(MENU_PATH).into()
        }

        fn activate(&self, _x: i32, _y: i32) {
            if self.has_ui {
                open_desktop(&self.runtime, Some("library"));
            }
        }

        fn secondary_activate(&self, _x: i32, _y: i32) {
            if self.runtime.with_shelf_settings(|s| s.enabled) {
                if let Some(ui) = self.runtime.shelf_ui.get() {
                    ui.toggle();
                }
            }
        }

        fn context_menu(&self, _x: i32, _y: i32) {}

        fn scroll(&self, _delta: i32, _orientation: &str) {}
    }

    struct DBusMenu {
        runtime: Arc<Runtime>,
        has_ui: bool,
    }

    impl DBusMenu {
        fn item_props(&self, id: i32) -> HashMap<String, OwnedValue> {
            let mut m = HashMap::new();
            let put_str = |m: &mut HashMap<String, OwnedValue>, k: &str, v: &str| {
                if let Ok(val) = OwnedValue::try_from(Value::from(v)) {
                    m.insert(k.to_owned(), val);
                }
            };
            let put_bool = |m: &mut HashMap<String, OwnedValue>, k: &str, v: bool| {
                if let Ok(val) = OwnedValue::try_from(Value::from(v)) {
                    m.insert(k.to_owned(), val);
                }
            };
            match id {
                ID_ROOT => {
                    put_str(&mut m, "children-display", "submenu");
                }
                ID_OPEN => {
                    put_str(&mut m, "label", "Open Slipstream");
                    put_bool(&mut m, "enabled", self.has_ui);
                    put_bool(&mut m, "visible", true);
                }
                ID_SHELF => {
                    put_str(&mut m, "label", "Open shelf");
                    let enabled = self.runtime.shelf_ui.get().is_some()
                        && self.runtime.with_shelf_settings(|s| s.enabled);
                    put_bool(&mut m, "enabled", enabled);
                    put_bool(&mut m, "visible", true);
                }
                ID_SEND => {
                    put_str(&mut m, "label", "Send…");
                    put_bool(&mut m, "enabled", self.has_ui);
                    put_bool(&mut m, "visible", true);
                }
                ID_SEP => {
                    put_str(&mut m, "type", "separator");
                    put_bool(&mut m, "visible", true);
                }
                ID_QUIT => {
                    put_str(&mut m, "label", "Quit");
                    put_bool(&mut m, "enabled", true);
                    put_bool(&mut m, "visible", true);
                }
                _ => {}
            }
            m
        }

        fn child_node(&self, id: i32) -> Option<OwnedValue> {
            let props = self.item_props(id);
            let empty_children: Vec<OwnedValue> = Vec::new();
            let s = StructureBuilder::new()
                .add_field(id)
                .add_field(props)
                .add_field(empty_children)
                .build()
                .ok()?;
            OwnedValue::try_from(Value::from(s)).ok()
        }

        fn dispatch_click(&self, id: i32) {
            match id {
                ID_OPEN => {
                    if self.has_ui {
                        open_desktop(&self.runtime, Some("library"));
                    }
                }
                ID_SHELF => {
                    if self.runtime.with_shelf_settings(|s| s.enabled) {
                        if let Some(ui) = self.runtime.shelf_ui.get() {
                            ui.toggle();
                        }
                    }
                }
                ID_SEND => {
                    if self.has_ui {
                        open_desktop(&self.runtime, Some("send"));
                    }
                }
                ID_QUIT => {
                    crate::desktop_launch::close_desktop(&self.runtime);
                    self.runtime.request_shutdown();
                }
                _ => {}
            }
        }
    }

    type MenuLayout = (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>);

    #[zbus::interface(name = "com.canonical.dbusmenu")]
    impl DBusMenu {
        #[zbus(property)]
        fn version(&self) -> u32 {
            3
        }

        #[zbus(property)]
        fn text_direction(&self) -> &str {
            "ltr"
        }

        #[zbus(property)]
        fn status(&self) -> &str {
            "normal"
        }

        #[zbus(property)]
        fn icon_theme_path(&self) -> Vec<String> {
            Vec::new()
        }

        fn get_layout(
            &self,
            parent_id: i32,
            recursion_depth: i32,
            _property_names: Vec<String>,
        ) -> (u32, MenuLayout) {
            let children = if parent_id == ID_ROOT && recursion_depth != 0 {
                [ID_OPEN, ID_SHELF, ID_SEND, ID_SEP, ID_QUIT]
                    .into_iter()
                    .filter_map(|id| self.child_node(id))
                    .collect()
            } else {
                Vec::new()
            };
            (1, (parent_id, self.item_props(parent_id), children))
        }

        fn get_group_properties(
            &self,
            ids: Vec<i32>,
            _property_names: Vec<String>,
        ) -> Vec<(i32, HashMap<String, OwnedValue>)> {
            ids.into_iter().map(|id| (id, self.item_props(id))).collect()
        }

        fn get_property(&self, id: i32, name: &str) -> zbus::fdo::Result<OwnedValue> {
            self.item_props(id)
                .remove(name)
                .ok_or_else(|| zbus::fdo::Error::Failed(format!("unknown property {name}")))
        }

        fn event(&self, id: i32, event_id: &str, _data: OwnedValue, _timestamp: u32) {
            if event_id == "clicked" {
                self.dispatch_click(id);
            }
        }

        fn event_group(&self, events: Vec<(i32, String, OwnedValue, u32)>) -> Vec<i32> {
            for (id, event_id, _, _) in events {
                if event_id == "clicked" {
                    self.dispatch_click(id);
                }
            }
            Vec::new()
        }

        fn about_to_show(&self, _id: i32) -> bool {
            false
        }

        fn about_to_show_group(&self, _ids: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
            (Vec::new(), Vec::new())
        }
    }

    fn wait_or_stopped(stop_wait: &(Mutex<bool>, Condvar), dur: Duration) -> bool {
        let (lock, cv) = stop_wait;
        let guard = match lock.lock() {
            Ok(g) => g,
            Err(_) => return true,
        };
        if *guard {
            return true;
        }
        match cv.wait_timeout(guard, dur) {
            Ok((guard, _)) => *guard,
            Err(_) => true,
        }
    }

    async fn probe_watcher() -> Result<Option<Connection>> {
        let conn = zbus::connection::Builder::session()?
            .method_timeout(Duration::from_secs(2))
            .build()
            .await?;
        let dbus = Proxy::new(
            &conn,
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
        )
        .await?;
        let has_owner: bool = dbus.call("NameHasOwner", &(WATCHER_BUS,)).await?;
        if has_owner {
            Ok(Some(conn))
        } else {
            drop(dbus);
            drop(conn);
            Ok(None)
        }
    }

    fn run_tray_thread(
        runtime: Arc<Runtime>,
        has_ui: bool,
        stopped: async_channel::Receiver<()>,
        stop_wait: Arc<(Mutex<bool>, Condvar)>,
    ) {
        // Probe once; if no StatusNotifierWatcher owns the bus name yet, wait briefly (1.5 s)
        // in case an autostart session beat the desktop shell's tray extension, then probe once
        // more. If still absent, drop the D-Bus connection and exit cleanly so zero tray or
        // zbus::Connection threads remain resident.
        let mut active_conn = None;
        for attempt in 0..2 {
            let probe = future::block_on(future::race(probe_watcher(), async {
                let _ = stopped.recv().await;
                Ok(None)
            }));
            match probe {
                Ok(Some(conn)) => {
                    active_conn = Some(conn);
                    break;
                }
                Ok(None) => {
                    if stopped.is_closed() || attempt == 1 {
                        break;
                    }
                    if wait_or_stopped(&stop_wait, Duration::from_millis(1500)) {
                        return;
                    }
                }
                Err(_) => break,
            }
        }

        let Some(conn) = active_conn else {
            if !stopped.is_closed() {
                runtime.record_info(
                    "System tray host not active (GNOME needs the AppIndicator extension); running in background".into(),
                );
                runtime.note_background_activity();
            }
            return;
        };

        let _ = future::block_on(future::race(
            serve_tray(conn, runtime, has_ui),
            async {
                let _ = stopped.recv().await;
                Ok(())
            },
        ));
    }

    async fn serve_tray(conn: Connection, runtime: Arc<Runtime>, has_ui: bool) -> Result<()> {
        let service_name = format!("org.kde.StatusNotifierItem-{}-1", std::process::id());
        conn.object_server()
            .at(ITEM_PATH, StatusNotifierItem::new(runtime.clone(), has_ui))
            .await?;
        conn.object_server()
            .at(
                MENU_PATH,
                DBusMenu {
                    runtime: runtime.clone(),
                    has_ui,
                },
            )
            .await?;
        conn.request_name(service_name.as_str()).await?;

        let dbus = Proxy::new(
            &conn,
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
        )
        .await?;
        let mut owner_changes = dbus
            .receive_signal_with_args("NameOwnerChanged", &[(0, WATCHER_BUS)])
            .await?;

        let _ = register_with_watcher(&conn, &service_name).await;

        // Wait passively (0 wakeups while idle) to re-register if the shell/panel restarts.
        while let Some(signal) = owner_changes.next().await {
            if let Ok((_name, _old_owner, new_owner)) =
                signal.body().deserialize::<(String, String, String)>()
            {
                if !new_owner.is_empty() {
                    let _ = register_with_watcher(&conn, &service_name).await;
                }
            }
        }
        Ok(())
    }

    async fn register_with_watcher(conn: &Connection, service_name: &str) -> Result<()> {
        let watcher = Proxy::new(conn, WATCHER_BUS, WATCHER_PATH, WATCHER_IFACE).await?;
        let _: () = watcher
            .call("RegisterStatusNotifierItem", &(service_name,))
            .await?;
        Ok(())
    }

    fn decode_tray_icon_argb32() -> Option<(i32, i32, Vec<u8>)> {
        let rgba = image::load_from_memory(include_bytes!(
            "../../../assets/brand/slipstream-icon-64.png"
        ))
        .ok()?
        .resize_exact(32, 32, image::imageops::FilterType::Triangle)
        .into_rgba8();
        let (w, h) = rgba.dimensions();
        let argb = super::rgba_to_argb_network_order(rgba.as_raw());
        Some((w as i32, h as i32, argb))
    }
}

#[cfg(all(target_os = "linux", feature = "shelf"))]
pub(crate) use imp::LinuxTray;

/// Convert tightly packed RGBA8 pixels into StatusNotifierItem ARGB32 network-byte-order bytes.
#[cfg(any(all(target_os = "linux", feature = "shelf"), test))]
pub(crate) fn rgba_to_argb_network_order(rgba: &[u8]) -> Vec<u8> {
    let mut argb = Vec::with_capacity(rgba.len());
    for px in rgba.chunks_exact(4) {
        argb.extend_from_slice(&[px[3], px[0], px[1], px[2]]);
    }
    argb
}

#[cfg(test)]
mod tests {
    use super::rgba_to_argb_network_order;

    #[test]
    fn converts_rgba_to_sni_argb32_network_order() {
        let rgba = [0x11, 0x22, 0x33, 0xFF, 0xAA, 0xBB, 0xCC, 0x80];
        assert_eq!(
            rgba_to_argb_network_order(&rgba),
            vec![0xFF, 0x11, 0x22, 0x33, 0x80, 0xAA, 0xBB, 0xCC]
        );
    }
}

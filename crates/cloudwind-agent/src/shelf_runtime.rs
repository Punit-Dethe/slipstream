//! Shelf lifetime and native input registration. The UI handle can queue work on any UI loop.

#[cfg(windows)]
use std::sync::atomic::{AtomicIsize, AtomicU64, AtomicU8};
use std::{
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Weak,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use anyhow::Result;
use cloudwind_shelf_core::{
    sqlite::SqliteStore, ItemId, ItemStore, Lane, ShelfEvent, StorageHealth,
};

use crate::{
    drops::DropStore,
    runtime::{BackgroundWorkGuard, Runtime},
    shelf_api::AgentShelfApi,
    shelf_bridge::ShelfBridge,
    wake::Wake,
};

const RETENTION_INTERVAL: Duration = Duration::from_secs(60);
/// When the store is clean (no edits since the last maintenance pass) and no item expires sooner,
/// back off idle SQLite maintenance up to one hour (matching `GC_GRACE`) so closed idle memory
/// does not spike every minute.
const CLEAN_IDLE_INTERVAL: Duration = Duration::from_secs(3600);
const RETENTION_DEBOUNCE: Duration = Duration::from_millis(500);
const RETENTION_MAX_DELAY: Duration = Duration::from_secs(5);

const PHONE_POLL: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ShowReason {
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    Hotkey,
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    Hover(cloudwind_platform::Point),
    Arrival(ItemId),
    /// Open on All (`None`) or a specific collection (`Some`).
    Collection(Option<cloudwind_shelf_core::CategoryId>),
    /// Open directly on Drop (Quick Send).
    Drop,
    /// Stays open beside the settings that change it. The keyboard stays with them.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    Settings,
}

/// Result of a capture or screenshot shortcut, shown in the status notch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CaptureFeedback {
    /// Destination collection (`None` = All).
    pub(crate) target: Option<cloudwind_shelf_core::CategoryId>,
    /// Display name of the destination (`All` or the collection name).
    pub(crate) target_name: String,
    pub(crate) result: CaptureResult,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CaptureResult {
    Saved {
        count: u32,
        screenshot: bool,
    },
    /// Nothing selected and nothing usable on the clipboard.
    Nothing,
    /// A password manager or a privacy marker: deliberately not saved.
    Private,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BatchTransferUpdate {
    Progress {
        batch_id: String,
        device: String,
        direction: cloudwind_shelf_ui::TransferDirection,
        done: u32,
        total: u32,
        bytes_done: u64,
        bytes_total: u64,
    },
    Complete {
        batch_id: String,
        device: String,
        direction: cloudwind_shelf_ui::TransferDirection,
        succeeded: u32,
        total: u32,
        failed: u32,
    },
}

/// These calls may come from the registration thread or the tray. Implementations should
/// queue work and return promptly.
pub(crate) trait ShelfUiHandle: Send + Sync {
    fn show(&self, reason: ShowReason);
    fn hide(&self);
    #[cfg_attr(not(windows), allow(dead_code))]
    fn toggle(&self);
    #[cfg_attr(not(windows), allow(dead_code))]
    fn enter_drag_mode(&self);
    /// Progress or completion update for a multi-item LAN transfer notch.
    fn batch_update(&self, _update: BatchTransferUpdate) {}
    /// Show the result of a capture / screenshot shortcut (status notch).
    fn capture_feedback(&self, _feedback: CaptureFeedback) {}
    /// A device joined your devices.
    fn device_joined(&self, _name: String) {}
    /// A new version of Perch is there.
    fn update_ready(&self, _version: String) {}
    /// The Paste Stack shortcut: stack the shelf selection when the shelf is open, otherwise
    /// start or stop collect mode.
    fn toggle_paste_stack(&self) {}
    /// Pin the shelf open (suppressing focus-loss/outside-click dismiss) for live appearance
    /// customization in Settings, or release it.
    fn set_keep_open(&self, _enabled: bool) {}
    /// Temporarily suspend (or resume) global shortcuts while Settings is recording a chord.
    fn set_shortcuts_suspended(&self, _suspended: bool) {}
    /// Do what this shortcut stands for (`cloudwind shortcut`, for desktops that run a command
    /// for a key): the keys as in Settings, or `open`.
    #[cfg(target_os = "linux")]
    fn run_shortcut(&self, _keys: String) {}
    /// Snapshot of window visibility, hover-open origin, engagement and native HWND for the
    /// hover auto-close monitor. Safe to call from any thread.
    #[cfg_attr(not(windows), allow(dead_code))]
    fn hover_window_state(&self) -> cloudwind_platform::HoverWindowState {
        cloudwind_platform::HoverWindowState::default()
    }
}

/// Lock-free state cell published by the UI host on the UI thread and read by the hover watcher.
#[cfg(windows)]
pub(crate) struct HoverStateSnapshot {
    visible: AtomicBool,
    opened_by_hover: AtomicBool,
    engaged: AtomicBool,
    hwnd: AtomicIsize,
    notch_size: AtomicU64,
    /// `ShelfEdge` as 0..=3 (top, bottom, left, right); valid while hidden too, since the hover
    /// watcher needs the edge to find its band.
    edge: AtomicU8,
}

#[cfg(windows)]
impl HoverStateSnapshot {
    pub(crate) const fn new() -> Self {
        Self {
            visible: AtomicBool::new(false),
            opened_by_hover: AtomicBool::new(false),
            engaged: AtomicBool::new(false),
            hwnd: AtomicIsize::new(0),
            notch_size: AtomicU64::new(0),
            edge: AtomicU8::new(0),
        }
    }

    pub(crate) fn set_hwnd(&self, hwnd: Option<isize>) {
        self.hwnd.store(hwnd.unwrap_or(0), Ordering::Release);
    }

    pub(crate) fn set_open(&self, visible: bool, opened_by_hover: bool) {
        self.opened_by_hover
            .store(opened_by_hover, Ordering::Release);
        self.visible.store(visible, Ordering::Release);
        if !visible {
            self.engaged.store(false, Ordering::Release);
        }
    }

    pub(crate) fn set_engaged(&self, engaged: bool) {
        self.engaged.store(engaged, Ordering::Release);
    }

    pub(crate) fn set_notch_size(&self, size: cloudwind_platform::Size) {
        let packed = (u64::from(size.width) << 32) | u64::from(size.height);
        self.notch_size.store(packed, Ordering::Release);
    }

    pub(crate) fn set_edge(&self, edge: cloudwind_shelf_core::ShelfEdge) {
        use cloudwind_shelf_core::ShelfEdge;
        let raw = match edge {
            ShelfEdge::Top => 0,
            ShelfEdge::Bottom => 1,
            ShelfEdge::Left => 2,
            ShelfEdge::Right => 3,
        };
        self.edge.store(raw, Ordering::Release);
    }

    pub(crate) fn read(&self) -> cloudwind_platform::HoverWindowState {
        use cloudwind_platform::Edge;
        let visible = self.visible.load(Ordering::Acquire);
        let raw_hwnd = self.hwnd.load(Ordering::Acquire);
        let packed = self.notch_size.load(Ordering::Acquire);
        cloudwind_platform::HoverWindowState {
            visible,
            opened_by_hover: self.opened_by_hover.load(Ordering::Acquire),
            engaged: self.engaged.load(Ordering::Acquire),
            hwnd: (raw_hwnd != 0).then_some(raw_hwnd),
            notch_size: (packed != 0).then_some(cloudwind_platform::Size {
                width: (packed >> 32) as u32,
                height: packed as u32,
            }),
            edge: match self.edge.load(Ordering::Acquire) {
                1 => Edge::Bottom,
                2 => Edge::Left,
                3 => Edge::Right,
                _ => Edge::Top,
            },
        }
    }
}

pub(crate) struct LogShelfUi(Weak<Runtime>);

impl LogShelfUi {
    pub(crate) fn new(runtime: &Arc<Runtime>) -> Self {
        Self(Arc::downgrade(runtime))
    }

    fn log(&self, message: String) {
        if let Some(runtime) = self.0.upgrade() {
            runtime.record_info(message);
        }
    }
}

impl ShelfUiHandle for LogShelfUi {
    fn show(&self, reason: ShowReason) {
        self.log(format!("Shelf preview: show ({reason:?})"));
    }

    fn hide(&self) {
        self.log("Shelf preview: hide".into());
    }

    fn toggle(&self) {
        self.log("Shelf preview: toggle".into());
    }

    fn enter_drag_mode(&self) {
        self.log("Shelf preview: enter drag mode".into());
    }
}

pub(crate) struct ShelfRuntime {
    api: Arc<AgentShelfApi>,
    sync: Arc<crate::shelf_sync::ShelfSync>,
    stop: Arc<AtomicBool>,
    wake: Arc<Wake>,
    worker: Option<JoinHandle<()>>,
}

impl ShelfRuntime {
    pub(crate) fn start(
        state_dir: &Path,
        runtime: Arc<Runtime>,
        drops: Arc<DropStore>,
        ui: Arc<dyn ShelfUiHandle>,
    ) -> Result<Self> {
        let store = match SqliteStore::open_in_state_dir(state_dir) {
            Ok(store) => Arc::new(store.with_sealer(cloudwind_platform::secret_sealer())),
            Err(err) => {
                runtime.set_shelf_health(StorageHealth::from_shelf_error(&err));
                return Err(err.into());
            }
        };
        if runtime.cert_fingerprint.len() == 64 {
            store.library_set_device(&runtime.cert_fingerprint)?;
        }
        if store.prune_startup_recovery_sets(state_dir).is_err() {
            eprintln!("warning: shelf recovery cleanup deferred");
        }
        let initial_health = store.health();
        runtime.set_shelf_health(initial_health.clone());
        if let Some(notice) = initial_health.banner_text() {
            runtime.record_error(notice);
        }
        store.set_keep_grain_out_of_all(runtime.with_shelf_settings(|s| s.keep_grain_out_of_all));
        // Left behind only if the first setup was cut short.
        crate::web_shelf::remove_examples(&store);
        let bridge = Arc::new(ShelfBridge::new(store, runtime.quick_send_ttl_secs()));
        bridge.import_drops_json(state_dir)?;
        bridge.recover_protected_drops(&drops, &runtime.receive_dir())?;
        bridge.reconcile(&drops)?;
        bridge.set_quick_ttl(runtime.quick_send_ttl_secs())?;

        let api = Arc::new(AgentShelfApi::new(
            runtime.clone(),
            drops.clone(),
            bridge.clone(),
        ));
        let sync = crate::shelf_sync::ShelfSync::new(api.clone(), bridge.store().clone());
        let store = bridge.store().clone();
        let wake = api.runtime_wake.clone();
        let events = bridge.store().subscribe_with_wake({
            let hook = wake.hook();
            move || {
                hook();
            }
        });
        runtime.watch_settings(wake.hook());
        let worker_wake = wake.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let worker_rt = runtime.clone();
        let worker_ui = ui.clone();
        let worker_api = api.clone();
        let worker_bridge = bridge.clone();
        let worker_drops = drops.clone();
        drops.set_observer(bridge.clone());
        // WP-M2b: clipboard capture, thumbnails, link previews; stopped with this worker.
        let services =
            crate::shelf_services::ShelfServices::start(runtime.clone(), bridge.store().clone());
        let mut startup_guard = Some(runtime.begin_background_work());
        let worker = thread::Builder::new()
            .name("shelf-runtime".into())
            .stack_size(512 * 1024)
            .spawn(move || {
                let _services = services;
                let mut phone_presence: Vec<(String, bool)> = Vec::new();
                let mut idle_sweep = Instant::now();
                let mut idle_sweep_wall = cloudwind_shelf_core::now_secs();
                let mut idle_dirty = true;
                let mut burst_start = None;
                let mut burst_guard: Option<BackgroundWorkGuard> = None;
                let mut quiet_until = Instant::now();
                let mut retention = worker_rt.with_shelf_settings(|s| s.retention);
                let _ = store.set_all_retention_age(retention.clipboard_max_age_secs);
                let mut was_enabled = worker_rt.with_shelf_settings(|s| s.enabled);
                let mut last_health = store.health();
                let mut tending = crate::shelf_api::Tending::default();
                let mut changed = true;
                while !worker_stop.load(Ordering::Relaxed) && !worker_rt.is_shutdown() {
                    let current_health = store.health();
                    if current_health != last_health {
                        if current_health.banner_text() != last_health.banner_text() {
                            if let Some(notice) = current_health.banner_text() {
                                worker_rt.record_error(notice);
                            } else if !last_health.is_ok() && current_health.is_ok() {
                                worker_rt.record_info("Shelf storage recovered".into());
                            }
                        }
                        last_health = current_health.clone();
                    }
                    let enabled = worker_rt.with_shelf_settings(|s| s.enabled);
                    if was_enabled && !enabled {
                        worker_ui.hide();
                    }
                    was_enabled = enabled;
                    // Only poll phone online/offline presence while something is subscribed
                    // (i.e. while the shelf UI is open). When closed, avoid 500 ms wakeups and
                    // per-tick Vec/String allocations even with paired phones connected.
                    let watching_devices = worker_api.has_device_subscribers();
                    let has_registry = worker_rt.paired_devices().is_some();
                    if watching_devices {
                        let current_presence = worker_api.phone_presence_signature();
                        let phone_changed = current_presence != phone_presence;
                        phone_presence = current_presence;
                        if phone_changed {
                            worker_api.notify_devices();
                        }
                    }

                    for event in events.try_iter() {
                        idle_dirty = true;
                        changed = true;
                        // Ensure a pending post-change idle maintenance pass runs promptly instead
                        // of waiting for a long clean-idle deadline.
                        idle_sweep = idle_sweep.min(Instant::now() + RETENTION_INTERVAL);
                        if matches!(event, ShelfEvent::Added(_) | ShelfEvent::Changed(_)) {
                            burst_start.get_or_insert_with(Instant::now);
                            burst_guard.get_or_insert_with(|| worker_rt.begin_background_work());
                            quiet_until = Instant::now() + RETENTION_DEBOUNCE;
                        }
                        let ShelfEvent::Added(id) = event else {
                            continue;
                        };
                        let item = store.get(&id);
                        let is_batched = item.as_ref().is_some_and(|it| {
                            worker_rt.incoming_batches.consume_batched_arrival(
                                it,
                                store.external_id_of(&id).as_deref(),
                                Instant::now(),
                            )
                        });
                        if !is_batched
                            && worker_rt.with_shelf_settings(|s| s.enabled && s.auto_reveal)
                            && item.is_some_and(|item| item.lane == Lane::QuickSend)
                            && !arrival_suppressed()
                        {
                            worker_ui.show(ShowReason::Arrival(id));
                        }
                    }
                    worker_api.tend_locked(&mut tending, std::mem::take(&mut changed));
                    if worker_rt.incoming_batches.has_active() {
                        let stale = worker_rt.incoming_batches.sweep_stale(
                            Instant::now(),
                            crate::incoming_batch::INCOMING_BATCH_STALE_AFTER,
                        );
                        if !stale.is_empty()
                            && worker_rt.with_shelf_settings(|s| s.enabled && s.auto_reveal)
                            && !arrival_suppressed()
                        {
                            for update in stale {
                                worker_ui.batch_update(update);
                            }
                        }
                    }
                    let now = Instant::now();
                    let now_wall = cloudwind_shelf_core::now_secs();
                    let policy = worker_rt.with_shelf_settings(|s| s.retention);
                    // Check wall clock too: on Linux `Instant` (`CLOCK_MONOTONIC`) pauses during
                    // suspend, so a laptop resuming after hours must not stall expiry for an hour.
                    let idle_due =
                        (now >= idle_sweep || now_wall >= idle_sweep_wall) && now >= quiet_until;
                    if idle_due
                        || policy != retention
                        || burst_start.is_some_and(|start| {
                            now >= quiet_until || now.duration_since(start) >= RETENTION_MAX_DELAY
                        })
                    {
                        let _sweep_guard = worker_rt.begin_background_work();
                        let mut clean_ok = false;
                        if store.health().is_ok() {
                            let now_s = cloudwind_shelf_core::now_secs();
                            store.sweep(now_s, &policy);
                            if idle_due {
                                let recovery =
                                    worker_drops.retry_pending_move().and_then(|recovered| {
                                        if !store.health().is_ok() {
                                            return Ok(());
                                        }
                                        if recovered {
                                            worker_bridge.reconcile(&worker_drops)
                                        } else {
                                            worker_bridge.retry_observer(&worker_drops)
                                        }
                                    });
                                let recovery_ok = match recovery {
                                    Ok(()) => true,
                                    Err(err) => {
                                        eprintln!(
                                            "warning: shelf drop reconciliation deferred: {err}"
                                        );
                                        false
                                    }
                                };
                                let maint_ok = if store.health().is_ok() {
                                    match store.maintain_idle(policy.preview_max_bytes) {
                                        Ok(()) => true,
                                        Err(err) => {
                                            eprintln!(
                                                "warning: shelf idle maintenance deferred: {err}"
                                            );
                                            false
                                        }
                                    }
                                } else {
                                    false
                                };
                                clean_ok = recovery_ok && maint_ok && store.health().is_ok();
                                let delay = if clean_ok {
                                    idle_dirty = false;
                                    match store.next_expiry_at(&policy) {
                                        Some(exp) => Duration::from_secs(exp.saturating_sub(now_s))
                                            .clamp(RETENTION_INTERVAL, CLEAN_IDLE_INTERVAL),
                                        None => CLEAN_IDLE_INTERVAL,
                                    }
                                } else {
                                    RETENTION_INTERVAL
                                };
                                idle_sweep = Instant::now() + delay;
                                idle_sweep_wall = now_s.saturating_add(delay.as_secs());
                            } else if policy != retention {
                                idle_dirty = true;
                                idle_sweep = idle_sweep.min(Instant::now() + RETENTION_INTERVAL);
                                idle_sweep_wall = idle_sweep_wall
                                    .min(now_s.saturating_add(RETENTION_INTERVAL.as_secs()));
                            }
                        } else if idle_due {
                            idle_sweep = Instant::now() + RETENTION_INTERVAL;
                            idle_sweep_wall = now_wall.saturating_add(RETENTION_INTERVAL.as_secs());
                        }
                        let _ = (clean_ok, idle_dirty);
                        if policy.clipboard_max_age_secs != retention.clipboard_max_age_secs {
                            let _ = store.set_all_retention_age(policy.clipboard_max_age_secs);
                        }
                        retention = policy;
                        burst_start = None;
                        burst_guard = None;
                        startup_guard.take();
                    }
                    if !worker_stop.load(Ordering::Relaxed) {
                        let mut next_check = idle_sweep.max(quiet_until);
                        if let Some(start) = burst_start {
                            next_check =
                                next_check.min(quiet_until.min(start + RETENTION_MAX_DELAY));
                        }
                        let mut timeout = next_check.saturating_duration_since(Instant::now());
                        // Poll phone presence at 500 ms only while a subscriber (open shelf) is
                        // listening; when closed, sleep until the next maintenance deadline.
                        if watching_devices && (!has_registry || !phone_presence.is_empty()) {
                            timeout = timeout.min(PHONE_POLL);
                        }
                        if let Some(wait) = tending.wait() {
                            timeout = timeout.min(wait);
                        }
                        if worker_rt.incoming_batches.has_active() {
                            timeout = timeout.min(Duration::from_secs(2));
                        }
                        worker_wake.wait(timeout);
                    }
                }
            })
            .inspect_err(|_| drops.clear_observer())?;
        let _ = runtime.shelf_bridge.set(bridge);
        let _ = runtime.shelf_api.set(Arc::downgrade(&api));
        Ok(Self {
            api,
            sync,
            stop,
            wake,
            worker: Some(worker),
        })
    }

    pub(crate) fn api(&self) -> Arc<AgentShelfApi> {
        self.api.clone()
    }

    /// The phone-facing shared-category sync service (`/lan/v1/shelf/*`).
    pub(crate) fn sync(&self) -> Arc<crate::shelf_sync::ShelfSync> {
        self.sync.clone()
    }
}

impl Drop for ShelfRuntime {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.wake.wake();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(windows)]
pub(crate) use windows::arrival_suppressed;
#[cfg(windows)]
pub(crate) use windows::NativeInputs;

#[cfg(not(windows))]
pub(crate) fn arrival_suppressed() -> bool {
    false
}

#[cfg(windows)]
mod windows {
    use std::{sync::Arc, time::Duration};

    use cloudwind_platform::{
        create_hot_zone, create_hover_zone, Edge, HotZone, HoverWindowState, HoverZone,
        HoverZoneConfig, HoverZoneHost, Point, ShelfWindowHandle,
    };
    use cloudwind_shelf_core::{clamp_hover_open_delay_ms, ShelfEdge};
    use windows_sys::Win32::{
        Foundation::RECT,
        Graphics::{
            Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS},
            Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONULL},
        },
        UI::{
            Shell::{SHQueryUserNotificationState, QUNS_NOT_PRESENT, QUNS_RUNNING_D3D_FULL_SCREEN},
            WindowsAndMessaging::{
                GetDesktopWindow, GetForegroundWindow, GetShellWindow, GetWindowRect, IsIconic,
                IsZoomed,
            },
        },
    };

    use super::{Runtime, ShelfUiHandle, ShowReason};

    struct RuntimeHoverHost {
        runtime: Arc<Runtime>,
        ui: Arc<dyn ShelfUiHandle>,
    }

    impl HoverZoneHost for RuntimeHoverHost {
        fn window_state(&self) -> HoverWindowState {
            self.ui.hover_window_state()
        }

        fn on_hover_open(&self, point: Point) {
            if self
                .runtime
                .with_shelf_settings(|s| s.enabled && s.hover_open_enabled)
            {
                self.ui.show(ShowReason::Hover(point));
            }
        }

        fn on_hover_close(&self) {
            let state = self.ui.hover_window_state();
            if state.opened_by_hover && !state.engaged {
                self.ui.hide();
            }
        }
    }

    #[derive(Default)]
    pub(crate) struct NativeInputs {
        pub(crate) hotkey: crate::shortcuts::ShelfShortcuts,
        hot_zone_edge: Option<ShelfEdge>,
        hot_zone: Option<HotZone>,
        hover_open_enabled: bool,
        hover_open_delay_ms: u32,
        hover_zone: Option<HoverZone>,
    }

    impl NativeInputs {
        pub(crate) fn refresh(
            &mut self,
            runtime: &Arc<Runtime>,
            ui: &Arc<dyn ShelfUiHandle>,
            notch: Option<&ShelfWindowHandle>,
        ) {
            let (hotkey_change, edge, hover_enabled, hover_delay_ms) =
                runtime.with_shelf_settings(|s| {
                    let hotkey_change = self.hotkey.change(runtime, s);
                    // The drag strip follows the shelf's position (live: a change rebuilds it).
                    let edge = (s.enabled && s.hot_zone_enabled).then_some(s.position);
                    let hover_enabled = s.enabled && s.hover_open_enabled;
                    let hover_delay_ms = clamp_hover_open_delay_ms(s.hover_open_delay_ms);
                    (hotkey_change, edge, hover_enabled, hover_delay_ms)
                });
            self.hotkey.apply(hotkey_change, runtime, ui);
            if edge != self.hot_zone_edge {
                self.hot_zone.take();
                self.hot_zone_edge = edge;
                if let Some(edge) = edge {
                    let edge = match edge {
                        ShelfEdge::Top => Edge::Top,
                        ShelfEdge::Bottom => Edge::Bottom,
                        ShelfEdge::Left => Edge::Left,
                        ShelfEdge::Right => Edge::Right,
                    };
                    let ui = ui.clone();
                    let rt = runtime.clone();
                    match create_hot_zone(
                        edge,
                        16,
                        Box::new(move || {
                            if rt.with_shelf_settings(|s| s.enabled && s.hot_zone_enabled) {
                                ui.enter_drag_mode();
                            }
                        }),
                    ) {
                        Ok(guard) => self.hot_zone = Some(guard),
                        Err(err) => {
                            runtime.record_error(format!("Shelf hot zone unavailable: {err}"))
                        }
                    }
                }
            }
            if let Some(zone) = &self.hot_zone {
                if let Err(err) = zone.set_below(notch) {
                    runtime.record_error(format!("Shelf hot zone placement failed: {err}"));
                }
            }
            if hover_enabled != self.hover_open_enabled {
                self.hover_zone.take();
                self.hover_open_enabled = hover_enabled;
                self.hover_open_delay_ms = hover_delay_ms;
                if hover_enabled {
                    let config = HoverZoneConfig {
                        open_delay: Duration::from_millis(u64::from(hover_delay_ms)),
                        ..HoverZoneConfig::default()
                    };
                    let host = Arc::new(RuntimeHoverHost {
                        runtime: runtime.clone(),
                        ui: ui.clone(),
                    });
                    match create_hover_zone(config, host) {
                        Ok(guard) => self.hover_zone = Some(guard),
                        Err(err) => {
                            runtime.record_error(format!("Shelf hover trigger unavailable: {err}"))
                        }
                    }
                }
            } else if hover_enabled && hover_delay_ms != self.hover_open_delay_ms {
                self.hover_open_delay_ms = hover_delay_ms;
                if let Some(zone) = &self.hover_zone {
                    zone.set_open_delay(Duration::from_millis(u64::from(hover_delay_ms)));
                }
            }
        }

        pub(crate) fn drag_zone_contains(&self, point: Point) -> bool {
            self.hot_zone
                .as_ref()
                .is_some_and(|zone| zone.contains(point))
        }
    }

    /// Fullscreen video, a game or presentation mode: no shelf reveals and no status notch.
    pub(crate) fn arrival_suppressed() -> bool {
        // Tests must not depend on a locked screen or a playing video.
        if cfg!(test) {
            return false;
        }
        unsafe {
            let mut state = 0;
            if SHQueryUserNotificationState(&mut state) >= 0
                && matches!(state, QUNS_NOT_PRESENT | QUNS_RUNNING_D3D_FULL_SCREEN)
            {
                return true;
            }
            let window = GetForegroundWindow();
            if window.is_null()
                || window == GetDesktopWindow()
                || window == GetShellWindow()
                || IsIconic(window) != 0
                || IsZoomed(window) != 0
            {
                return false;
            }
            let monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONULL);
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(monitor, &mut info) == 0 {
                return false;
            }
            let mut frame = RECT::default();
            let result = DwmGetWindowAttribute(
                window,
                DWMWA_EXTENDED_FRAME_BOUNDS as u32,
                std::ptr::from_mut(&mut frame).cast(),
                size_of::<RECT>() as u32,
            );
            if result < 0 && GetWindowRect(window, &mut frame) == 0 {
                return false;
            }
            let bounds = info.rcMonitor;
            frame.left <= bounds.left
                && frame.top <= bounds.top
                && frame.right >= bounds.right
                && frame.bottom >= bounds.bottom
        }
    }

    #[cfg(test)]
    mod tests {
        use std::sync::Mutex;

        use cloudwind_shelf_core::ShelfSettings;

        use super::*;
        use crate::shelf_runtime::HoverStateSnapshot;

        struct RecordingUi {
            state: HoverStateSnapshot,
            shows: Mutex<Vec<ShowReason>>,
            hides: Mutex<usize>,
        }

        impl RecordingUi {
            fn new() -> Self {
                Self {
                    state: HoverStateSnapshot::new(),
                    shows: Mutex::new(Vec::new()),
                    hides: Mutex::new(0),
                }
            }
        }

        impl ShelfUiHandle for RecordingUi {
            fn show(&self, reason: ShowReason) {
                self.shows.lock().unwrap().push(reason);
            }

            fn hide(&self) {
                *self.hides.lock().unwrap() += 1;
            }

            fn toggle(&self) {}
            fn enter_drag_mode(&self) {}

            fn hover_window_state(&self) -> HoverWindowState {
                self.state.read()
            }
        }

        fn test_runtime(settings: ShelfSettings) -> Arc<Runtime> {
            let dir = std::env::temp_dir();
            let rt = Arc::new(Runtime::new(
                None,
                dir,
                3600,
                0,
                0,
                String::new(),
                None,
                String::new(),
            ));
            rt.load_shelf_settings(settings);
            rt
        }

        #[test]
        fn hover_host_respects_settings_and_open_origin() {
            let ui = Arc::new(RecordingUi::new());
            let mut settings = ShelfSettings::default();
            settings.hover_open_enabled = false;
            let rt = test_runtime(settings);
            let host = RuntimeHoverHost {
                runtime: rt.clone(),
                ui: ui.clone(),
            };

            // Disabled setting suppresses hover open.
            host.on_hover_open(Point { x: 960, y: 0 });
            assert!(ui.shows.lock().unwrap().is_empty());

            // Enable hover open -> forwards ShowReason::Hover with point.
            rt.load_shelf_settings(ShelfSettings::default());
            host.on_hover_open(Point { x: 960, y: 0 });
            assert_eq!(
                *ui.shows.lock().unwrap(),
                vec![ShowReason::Hover(Point { x: 960, y: 0 })]
            );

            // Auto-close ignores hotkey-opened sessions and closes hover-opened sessions.
            ui.state.set_hwnd(Some(1234));
            ui.state.set_open(true, false);
            assert_eq!(host.window_state().hwnd, Some(1234));
            host.on_hover_close();
            assert_eq!(*ui.hides.lock().unwrap(), 0);

            ui.state.set_open(true, true);
            host.on_hover_close();
            assert_eq!(*ui.hides.lock().unwrap(), 1);

            // Closing clears engaged bit as well.
            ui.state.set_engaged(true);
            assert!(host.window_state().engaged);
            ui.state.set_open(false, false);
            assert!(!host.window_state().visible);
            assert!(!host.window_state().engaged);
        }
    }
}

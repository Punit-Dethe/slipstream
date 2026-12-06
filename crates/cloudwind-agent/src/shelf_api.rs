//! In-process Shelf actions and Quick Send transfer routing.

use std::{
    path::PathBuf,
    sync::{mpsc, Arc, Mutex},
};

use cloudwind_shelf_core::{
    detect_kind, CategoryId, Device, DeviceId, DeviceType, EventWake, ItemId, ItemStore, Kind, Lane, Payload,
    Result, SendHandle, SendProgress, SendState, ShelfApi, ShelfError, ShelfSettings,
};

use crate::{
    drops::DropStore,
    outbox::{self, Outgoing, ALL_PHONES_ID, LEGACY_TARGET_ID},
    paired_devices::LEGACY_DEVICE_ID,
    runtime::{open_target, reveal_in_folder, Runtime},
    shelf_bridge::ShelfBridge,
    wake::Wake,
};

const OUTBOX_HANDLE: &str = "outbox:";

pub(crate) struct AgentShelfApi {
    runtime: Arc<Runtime>,
    drops: Arc<DropStore>,
    bridge: Arc<ShelfBridge>,
    device_subscribers: Mutex<Vec<(mpsc::SyncSender<()>, EventWake)>>,
    pub(crate) runtime_wake: Arc<Wake>,
}

impl AgentShelfApi {
    pub(crate) fn new(
        runtime: Arc<Runtime>,
        drops: Arc<DropStore>,
        bridge: Arc<ShelfBridge>,
    ) -> Self {
        Self {
            runtime,
            drops,
            bridge,
            device_subscribers: Mutex::default(),
            runtime_wake: Wake::new(),
        }
    }

    pub(crate) fn has_device_subscribers(&self) -> bool {
        !self
            .device_subscribers
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .is_empty()
    }

    /// Drop any device subscribers whose receivers were already dropped (e.g. after the shelf
    /// hides and suspends its open-shelf subscriptions) so `shelf-runtime` stops 500 ms polling.
    #[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
    pub(crate) fn prune_device_subscribers(&self) {
        self.device_subscribers
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .retain(|(tx, _)| !matches!(tx.try_send(()), Err(mpsc::TrySendError::Disconnected(()))));
    }

    pub(crate) fn notify_devices(&self) {
        self.device_subscribers
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .retain(|(tx, wake)| {
                match tx.try_send(()) {
                    Ok(()) => wake(),
                    Err(mpsc::TrySendError::Full(())) => {},
                    Err(mpsc::TrySendError::Disconnected(())) => return false,
                }
                true
            });
    }

    fn resolve_target_devices(&self, dev: &DeviceId) -> Result<Vec<String>> {
        if let Some(pd) = self.runtime.paired_devices() {
            let records = pd.list();
            if records.is_empty() {
                return Err(ShelfError::DeviceNotFound(dev.0.clone()));
            }
            if dev.0 == ALL_PHONES_ID {
                return Ok(records.into_iter().map(|d| d.id).collect());
            }
            if dev.0 == LEGACY_TARGET_ID && records.len() == 1 {
                return Ok(vec![records[0].id.clone()]);
            }
            if records.iter().any(|d| d.id == dev.0) {
                return Ok(vec![dev.0.clone()]);
            }
            return Err(ShelfError::DeviceNotFound(dev.0.clone()));
        }
        let has_phone = self
            .runtime
            .outbox
            .get()
            .is_some_and(|outbox| outbox.phone_at(outbox::now_secs()).is_some());
        if has_phone
            && (dev.0 == LEGACY_DEVICE_ID || dev.0 == LEGACY_TARGET_ID || dev.0 == ALL_PHONES_ID)
        {
            return Ok(vec![LEGACY_DEVICE_ID.to_string()]);
        }
        Err(ShelfError::DeviceNotFound(dev.0.clone()))
    }

    pub(crate) fn send_items(
        &self,
        dev: &DeviceId,
        items: Vec<Outgoing>,
    ) -> Result<SendHandle> {
        if items.is_empty() {
            return Err(ShelfError::InvalidInput("Nothing to send".into()));
        }
        let targets = self.resolve_target_devices(dev)?;
        let outbox = self
            .runtime
            .outbox
            .get()
            .ok_or_else(|| ShelfError::DeviceNotFound(dev.0.clone()))?;
        let id = outbox.enqueue_for(&targets, items)?;
        Ok(SendHandle(format!("{OUTBOX_HANDLE}{id}")))
    }

    pub(crate) fn phone_presence_signature(&self) -> Vec<(String, bool)> {
        let now = outbox::now_secs();
        if let Some(pd) = self.runtime.paired_devices() {
            return pd
                .list()
                .into_iter()
                .map(|d| (d.id.clone(), d.is_online(now)))
                .collect();
        }
        self.runtime
            .outbox
            .get()
            .and_then(|o| o.phone_at(now))
            .map(|online| vec![(LEGACY_DEVICE_ID.to_string(), online)])
            .unwrap_or_default()
    }

    /// Where a file item's bytes are now (Quick Send files move when saved). `None` for text items.
    pub(crate) fn item_file_path(&self, id: &ItemId) -> Option<PathBuf> {
        match self.store().get(id)?.payload {
            Payload::File { path, .. } => self.file_path(id, path),
            _ => None,
        }
    }

    pub(crate) fn file_path(&self, id: &ItemId, path: PathBuf) -> Option<PathBuf> {
        let item = self.store().get(id)?;
        if item
            .effective_expires_at()
            .is_some_and(|at| at <= cloudwind_shelf_core::now_secs())
        {
            return None;
        }
        let path = match self.bridge.drop_id_for(id) {
            Some(drop_id) => self.drops.existing_path(&drop_id).ok()?,
            None => path,
        };
        path.exists().then_some(path)
    }
    pub(crate) fn file_provenance(
        &self,
        id: &ItemId,
        path: &std::path::Path,
    ) -> cloudwind_shelf_core::FileProvenance {
        if self.bridge.drop_id_for(id).is_some() {
            cloudwind_shelf_core::FileProvenance::Owned
        } else {
            self.bridge.store().file_provenance(path)
        }
    }
    /// Commit payload protection before changing the corresponding Shelf flags.
    fn protect_received(&self, drop_id: &str, favorite: bool) -> Result<()> {
        if self.drops.retry_pending_move()? {
            self.bridge.reconcile(&self.drops)?;
        }
        let receive_dir = self.runtime.receive_dir();
        let saved = if favorite {
            self.drops.promote_for_favorite(drop_id, &receive_dir)?
        } else {
            self.drops.promote(drop_id, &receive_dir)?
        };
        self.bridge.upsert(&saved)?;
        Ok(())
    }

    fn promote_quick_send(&self, id: &ItemId) -> Result<()> {
        if let Some(drop_id) = self.bridge.drop_id_for(id) {
            return self.protect_received(&drop_id, false);
        }
        let store = self.bridge.store();
        let item = store
            .get(id)
            .ok_or_else(|| ShelfError::ItemNotFound(id.0.clone()))?;
        if item.lane != Lane::QuickSend {
            return Err(ShelfError::InvalidInput(
                "only Quick Send items can be saved".into(),
            ));
        }
        if item.expires_at.is_some() {
            store.set_expires_at(id, None)?;
        }
        Ok(())
    }

    fn categorize(&self, id: &ItemId, category: Option<CategoryId>) -> Result<()> {
        let store = self.bridge.store();
        if let Some(category) = &category {
            if !store.categories().iter().any(|entry| &entry.id == category) {
                return Err(ShelfError::CategoryNotFound(category.0.clone()));
            }
            if let Some(drop_id) = self.bridge.drop_id_for(id) {
                self.protect_received(&drop_id, false)?;
            } else if store
                .get(id)
                .is_some_and(|item| item.lane == Lane::QuickSend && item.expires_at.is_some())
            {
                self.promote_quick_send(id)?;
            }
        }
        store.set_category(id, category)
    }

    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    pub(crate) fn save_drop(
        &self,
        input: &cloudwind_shelf_core::capture::CaptureInput,
        category: Option<CategoryId>,
    ) -> Result<()> {
        use cloudwind_shelf_core::capture::{
            execute_capture_in_category, CaptureOutcome, CapturePolicy,
        };

        let _settings = self.runtime.lock_settings();
        let store = self.bridge.store().as_ref();
        if let Some(category) = &category {
            if !store.categories().iter().any(|entry| &entry.id == category) {
                return Err(ShelfError::CategoryNotFound(category.0.clone()));
            }
        }
        let policy = CapturePolicy {
            enabled: true,
            ..Default::default()
        };
        match execute_capture_in_category(
            store,
            store,
            input,
            &policy,
            cloudwind_shelf_core::now_secs(),
            category,
        )? {
            CaptureOutcome::Stored(_) => {}
            CaptureOutcome::Partial { failed_files, .. } => {
                return Err(ShelfError::Other(anyhow::anyhow!(
                    "Could not save {failed_files} file(s)"
                )));
            }
            CaptureOutcome::Skipped(_) => {
                return Err(ShelfError::InvalidInput(
                    "Drop a file, image, link or text".into(),
                ));
            }
        }
        Ok(())
    }
}

impl ShelfApi for AgentShelfApi {
    fn store(&self) -> Arc<dyn ItemStore> {
        self.bridge.store().clone()
    }

    fn delete(&self, id: &ItemId) -> Result<()> {
        let _settings = self.runtime.lock_settings();
        if let Some(drop_id) = self.bridge.drop_id_for(id) {
            self.drops.delete_from_shelf(&drop_id)?;
            self.bridge.remove(&drop_id)?;
            Ok(())
        } else {
            self.bridge.store().delete(id)
        }
    }

    fn promote(&self, id: &ItemId) -> Result<()> {
        let _settings = self.runtime.lock_settings();
        self.promote_quick_send(id)
    }

    fn can_save(&self, item: &cloudwind_shelf_core::Item) -> bool {
        if item.lane != Lane::QuickSend {
            return false;
        }
        if item.expires_at.is_some() {
            return true;
        }
        !item.favorite
            && item.category.is_none()
            && item.origin.device != cloudwind_shelf_core::Origin::THIS_PC
            && self
                .bridge
                .drop_id_for(&item.id)
                .is_some_and(|id| self.drops.was_saved_only_for_favorite(&id))
    }

    fn set_favorite(&self, id: &ItemId, favorite: bool) -> Result<()> {
        let _settings = self.runtime.lock_settings();
        let drop_id = self.bridge.drop_id_for(id);
        if let Some(drop_id) = drop_id.as_deref().filter(|_| favorite) {
            self.protect_received(drop_id, true)?;
        }
        self.bridge.store().set_favorite(id, favorite)?;
        if let Some(drop_id) = drop_id.as_deref().filter(|_| !favorite) {
            self.drops.release_favorite(drop_id)?;
        }
        Ok(())
    }

    fn set_category(&self, id: &ItemId, category: Option<CategoryId>) -> Result<()> {
        let _settings = self.runtime.lock_settings();
        self.categorize(id, category)
    }

    fn category_shared(&self, id: &CategoryId) -> Option<bool> {
        self.bridge.store().category_shared(id)
    }

    fn set_category_shared(&self, id: &CategoryId, shared: bool) -> Result<()> {
        self.bridge.store().set_category_shared(id, shared)
    }

    fn set_category_color(&self, id: &CategoryId, color: Option<String>) -> Result<()> {
        self.bridge
            .store()
            .set_category_color(id, color.as_deref())
    }

    fn delete_category(&self, id: &CategoryId) -> Result<()> {
        let _settings = self.runtime.lock_settings();
        match self.bridge.store().delete_category(id)? {
            true => Ok(()),
            false => Err(ShelfError::CategoryNotFound(id.0.clone())),
        }
    }

    fn devices(&self) -> Vec<Device> {
        let now = outbox::now_secs();
        let mut devices = Vec::new();
        if let Some(pd) = self.runtime.paired_devices() {
            let records = pd.list();
            for rec in &records {
                devices.push(Device {
                    id: DeviceId(rec.id.clone()),
                    alias: rec.display_name(),
                    device_type: DeviceType::Mobile,
                    online: rec.is_online(now),
                    queues_offline: true,
                });
            }
            if records.len() >= 2 {
                devices.push(Device {
                    id: DeviceId(ALL_PHONES_ID.into()),
                    alias: "All paired phones".into(),
                    device_type: DeviceType::Mobile,
                    online: records.iter().any(|r| r.is_online(now)),
                    queues_offline: true,
                });
            }
            return devices;
        }
        if let Some(online) = self
            .runtime
            .outbox
            .get()
            .and_then(|outbox| outbox.phone_at(now))
        {
            let alias = self
                .bridge
                .store()
                .meta(crate::shelf_sync::DEVICE_NAME_META)
                .unwrap_or_else(|| "Your phone (Slipstream)".into());
            devices.push(Device {
                id: DeviceId(LEGACY_DEVICE_ID.into()),
                alias,
                device_type: DeviceType::Mobile,
                online,
                queues_offline: true,
            });
        }
        devices
    }

    fn subscribe_devices_with_wake(&self, wake: EventWake) -> mpsc::Receiver<()> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.device_subscribers
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .push((tx, wake));
        self.runtime_wake.wake();
        rx
    }

    fn send_to_device(&self, dev: &DeviceId, items: &[ItemId]) -> Result<SendHandle> {
        let store = self.store();
        let items = items
            .iter()
            .map(|id| {
                let item = store
                    .get(id)
                    .ok_or_else(|| ShelfError::ItemNotFound(id.0.clone()))?;
                Ok(match item.payload {
                    Payload::File {
                        path, name, mime, ..
                    } => Outgoing::File {
                        path: self
                            .file_path(id, path)
                            .ok_or_else(|| ShelfError::ItemNotFound(id.0.clone()))?,
                        name,
                        mime,
                    },
                    Payload::Url(url) => Outgoing::Link(url),
                    Payload::Text(text) | Payload::Hex(text) => Outgoing::Text(text),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        self.send_items(dev, items)
    }

    fn send_progress(&self, handle: &SendHandle) -> SendProgress {
        if let Some(id) = handle.0.strip_prefix(OUTBOX_HANDLE) {
            if let Some(progress) = self
                .runtime
                .outbox
                .get()
                .and_then(|outbox| outbox.progress(id))
            {
                return progress;
            }
        }
        SendProgress {
            state: SendState::Failed("The transfer is no longer available".into()),
            bytes_sent: 0,
            bytes_total: 0,
            items_done: 0,
            items_total: 0,
        }
    }

    fn cancel_send(&self, handle: &SendHandle) -> Result<()> {
        if let Some(id) = handle.0.strip_prefix(OUTBOX_HANDLE) {
            if let Some(outbox) = self.runtime.outbox.get() {
                if outbox.cancel_batch(id)? {
                    return Ok(());
                }
            }
        }
        Err(ShelfError::InvalidInput("No active transfer".into()))
    }

    fn settings(&self) -> ShelfSettings {
        self.runtime.shelf_settings()
    }

    fn open(&self, id: &ItemId) {
        if let Some(item) = self.store().get(id) {
            match item.payload {
                Payload::File { path, .. } => {
                    if let Some(path) = self.file_path(id, path) {
                        open_target(&path.to_string_lossy());
                    }
                }
                Payload::Url(url) if detect_kind(&url) == Kind::Link => open_target(url.trim()),
                _ => {}
            }
        }
    }

    fn reveal(&self, id: &ItemId) {
        if let Some(Payload::File { path, .. }) = self.store().get(id).map(|item| item.payload) {
            if let Some(path) = self.file_path(id, path) {
                reveal_in_folder(&path);
            }
        }
    }

    fn copy_to_clipboard(&self, id: &ItemId) -> Result<()> {
        let item = self
            .store()
            .get(id)
            .ok_or_else(|| ShelfError::ItemNotFound(id.0.clone()))?;
        if item
            .effective_expires_at()
            .is_some_and(|at| at <= cloudwind_shelf_core::now_secs())
        {
            return Err(ShelfError::Other(anyhow::anyhow!("Item has expired")));
        }
        let result = match item.payload {
            Payload::File { path, .. } => {
                let path = self
                    .file_path(id, path)
                    .ok_or_else(|| ShelfError::Other(anyhow::anyhow!("File is unavailable")))?;
                cloudwind_platform::set_clipboard_files(&[path])
            }
            Payload::Text(text) | Payload::Url(text) | Payload::Hex(text) => {
                cloudwind_platform::set_clipboard_text(&text)
            }
        };
        result.map_err(clipboard_error)
    }

    fn copy_items_to_clipboard(&self, ids: &[ItemId]) -> Result<()> {
        if let [id] = ids {
            return self.copy_to_clipboard(id);
        }
        let store = self.store();
        let items: Vec<_> = ids.iter().filter_map(|id| store.get(id)).collect();
        let clip = cloudwind_shelf_core::combine_for_clipboard(
            &items,
            cloudwind_shelf_core::now_secs(),
            |id, path| self.file_path(id, path.to_path_buf()),
        )?;
        cloudwind_platform::set_clipboard_mixed(clip.text.as_deref(), &clip.files)
            .map_err(clipboard_error)
    }
}

fn clipboard_error(err: cloudwind_platform::PlatformError) -> ShelfError {
    let message = match err {
        cloudwind_platform::PlatformError::Os {
            op: "OpenClipboard",
            ..
        } => "Clipboard is busy",
        _ => "Could not copy to clipboard",
    };
    ShelfError::Other(anyhow::anyhow!(message))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drops::DropMode;
    use cloudwind_shelf_core::{now_secs, sqlite::SqliteStore, NewItem, Origin};

    #[test]
    fn actions_route_file_changes_through_drop_store_and_text_changes_through_sqlite() {
        let dir = tempfile::tempdir().unwrap();
        let recv = dir.path().join("received");
        let runtime = Arc::new(Runtime::new(
            None,
            recv.clone(),
            3600,
            0,
            0,
            String::new(),
            None,
            String::new(),
        ));
        let store = Arc::new(SqliteStore::open_in_state_dir(dir.path()).unwrap());
        let drops = Arc::new(DropStore::load(dir.path()).unwrap());
        let bridge = Arc::new(ShelfBridge::new(store, 3600));
        drops.set_observer(bridge.clone());
        let api = AgentShelfApi::new(runtime, drops.clone(), bridge.clone());
        let mut files = ["delete.txt", "save.txt"].map(|name| {
            let source = dir.path().join(name);
            std::fs::write(&source, name).unwrap();
            let drop = drops
                .place(&recv, &source, name, DropMode::Quick, "direct", None, "")
                .unwrap();
            let item = bridge.item_for_drop(&drop.id).unwrap();
            (drop, item)
        });
        let [(deleted, deleted_item), (saved, saved_item)] = &mut files;
        api.delete(&deleted_item.id).unwrap();
        assert!(!deleted.path.exists());
        assert!(api.store().get(&deleted_item.id).is_none());
        assert!(drops.existing_path(&deleted.id).is_err());
        api.promote(&saved_item.id).unwrap();
        assert!(!saved.path.exists());
        assert_eq!(
            drops.existing_path(&saved.id).unwrap(),
            recv.join("save.txt")
        );
        assert_eq!(api.store().get(&saved_item.id).unwrap().expires_at, None);
        api.delete(&saved_item.id).unwrap();
        assert!(api.store().get(&saved_item.id).is_none());
        bridge.reconcile(&drops).unwrap();
        assert!(api.store().get(&saved_item.id).is_none());
        assert!(recv.join("save.txt").is_file());

        let source = dir.path().join("star-source");
        std::fs::write(&source, b"starred").unwrap();
        let starred = drops
            .place_at(
                &recv,
                &source,
                "star.txt",
                DropMode::Quick,
                "direct",
                None,
                "",
                10,
            )
            .unwrap();
        let id = bridge.item_for_drop(&starred.id).unwrap().id;
        api.set_favorite(&id, true).unwrap();
        assert_eq!(drops.sweep_expired(3600, 4000), 0);
        let item = api.store().get(&id).unwrap();
        assert!(item.favorite);
        assert_eq!(item.expires_at, None);
        assert_eq!(std::fs::read(recv.join("star.txt")).unwrap(), b"starred");
        assert!(!api.can_save(&item));
        api.set_favorite(&id, false).unwrap();
        let item = api.store().get(&id).unwrap();
        assert!(!item.favorite);
        assert!(api.can_save(&item));
        api.promote(&id).unwrap();
        assert!(!api.can_save(&api.store().get(&id).unwrap()));

        // An explicit save remains in effect after another star/unstar cycle.
        api.set_favorite(&id, true).unwrap();
        api.set_favorite(&id, false).unwrap();
        assert!(!api.can_save(&api.store().get(&id).unwrap()));

        std::fs::write(&source, b"gone").unwrap();
        let gone = drops
            .place(
                &recv,
                &source,
                "gone.txt",
                DropMode::Quick,
                "direct",
                None,
                "",
            )
            .unwrap();
        let gone_id = bridge.item_for_drop(&gone.id).unwrap().id;
        std::fs::remove_file(&gone.path).unwrap();
        assert!(api.set_favorite(&gone_id, true).is_err());
        assert!(api.store().get(&gone_id).is_none());

        std::fs::write(&source, b"race").unwrap();
        let raced = drops
            .place_at(
                &recv,
                &source,
                "race.txt",
                DropMode::Quick,
                "direct",
                None,
                "",
                10,
            )
            .unwrap();
        let raced_id = bridge.item_for_drop(&raced.id).unwrap().id;
        let favorite_result = std::thread::scope(|scope| {
            let star = scope.spawn(|| api.set_favorite(&raced_id, true));
            drops.sweep_expired(3600, 4000);
            star.join().unwrap()
        });
        if favorite_result.is_ok() {
            assert!(api.store().get(&raced_id).unwrap().favorite);
            assert_eq!(std::fs::read(recv.join("race.txt")).unwrap(), b"race");
        } else {
            assert!(api.store().get(&raced_id).is_none());
        }

        let now = now_secs();
        let missing = api
            .store()
            .insert(NewItem::from_file(
                Lane::Clipboard,
                dir.path().join("missing.txt"),
                1,
                "text/plain",
                None,
                Origin::pc(None),
                now,
            ))
            .unwrap();
        assert!(api.item_file_path(&missing.id).is_none());
        assert_eq!(
            api.copy_to_clipboard(&missing.id).unwrap_err().to_string(),
            "File is unavailable"
        );
        let expired = api
            .store()
            .insert(
                NewItem::from_text(Lane::QuickSend, "expired", Origin::pc(None), now)
                    .expiring_at(Some(now.saturating_sub(1))),
            )
            .unwrap();
        assert_eq!(
            api.copy_to_clipboard(&expired.id).unwrap_err().to_string(),
            "Item has expired"
        );

        let text = api
            .store()
            .insert(
                NewItem::from_text(Lane::QuickSend, "#abc", Origin::device("Phone"), now)
                    .expiring_at(Some(now + api.settings().retention.quick_send_ttl_secs)),
            )
            .unwrap();
        api.promote(&text.id).unwrap();
        assert_eq!(api.store().get(&text.id).unwrap().expires_at, None);
        api.delete(&text.id).unwrap();
        assert!(api.store().get(&text.id).is_none());
        assert!(api.devices().is_empty());
        assert!(matches!(
            api.send_to_device(&DeviceId("test".into()), &[]),
            Err(ShelfError::InvalidInput(_))
        ));
        assert!(matches!(
            api.send_items(
                &DeviceId("test".into()),
                vec![Outgoing::Text("hello".into())]
            ),
            Err(ShelfError::DeviceNotFound(id)) if id == "test"
        ));
    }
}

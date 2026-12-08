//! In-process Shelf actions and Quick Send transfer routing.

use std::{
    path::PathBuf,
    sync::{mpsc, Arc, Mutex},
};

use cloudwind_shelf_core::{
    detect_kind, CategoryId, Device, DeviceId, DeviceType, EventWake, ItemId, ItemStore, Kind,
    Lane, Payload, Result, SendHandle, SendProgress, SendState, ShelfApi, ShelfError,
    ShelfSettings, TransformKind,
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

    /// Where a file item's bytes are now. `None` for text items.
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
    fn categorize(&self, id: &ItemId, category: Option<CategoryId>) -> Result<()> {
        let store = self.bridge.store();
        if category.is_some() && self.is_temporary_quick_send(id)? {
            return store.save_quick_send(id, category, cloudwind_shelf_core::now_secs());
        }
        store.set_category(id, category)
    }

    fn is_temporary_quick_send(&self, id: &ItemId) -> Result<bool> {
        Ok(self.bridge.store().try_get_item(id)?
            .is_some_and(|item| item.lane == Lane::QuickSend && item.expires_at.is_some()))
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
        let policy = self.runtime.with_shelf_settings(|s| CapturePolicy {
            enabled: true,
            detect_secrets: s.detect_secrets,
            secret_auto_expire_secs: s.secret_auto_expire_secs,
            ..Default::default()
        });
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
        self.bridge.store().save_quick_send(id, None, cloudwind_shelf_core::now_secs())
    }

    fn has_library_copy(&self, item: &cloudwind_shelf_core::Item) -> bool {
        self.bridge.store().has_library_copy(item)
    }

    fn was_exported(&self, id: &ItemId) -> bool {
        match self.bridge.drop_id_for(id) {
            Some(drop_id) => self.drops.was_exported(&drop_id),
            None => self.bridge.store().was_exported(id),
        }
    }

    fn save_to_device(&self, id: &ItemId) -> Result<()> {
        let item = self.bridge.store().try_get_item(id)?
            .ok_or_else(|| ShelfError::ItemNotFound(id.0.clone()))?;
        if !self.can_save(&item) || item.expires_at.is_some_and(|at| at <= cloudwind_shelf_core::now_secs()) {
            return Err(ShelfError::InvalidInput("Temporary file is unavailable".into()));
        }
        let receive_dir = self.runtime.receive_dir();
        if let Some(drop_id) = self.bridge.drop_id_for(id) {
            self.drops.export_quick(&drop_id, &receive_dir, self.runtime.quick_send_ttl_secs())?;
        } else if let Payload::File { path, name, .. } = item.payload {
            self.drops.with_export(&format!("shelf:{}", id.0), || -> Result<()> {
                let store = self.bridge.store();
                if store.was_exported(id) {
                    return Ok(());
                }
                let mut source = std::fs::File::open(path)?;
                let output = self.drops.export_shelf_file(&mut source, &receive_dir, &name)?;
                if let Err(err) = store.mark_exported(id) {
                    let _ = std::fs::remove_file(output);
                    return Err(err);
                }
                Ok(())
            })?;
        }
        Ok(())
    }

    fn set_category(&self, id: &ItemId, category: Option<CategoryId>) -> Result<()> {
        let _settings = self.runtime.lock_settings();
        self.categorize(id, category)
    }

    fn update_item(
        &self,
        id: &ItemId,
        text: Option<String>,
        custom_title: Option<Option<String>>,
    ) -> Result<cloudwind_shelf_core::Item> {
        let _settings = self.runtime.lock_settings();
        self.bridge.store().update_item(id, text, custom_title)
    }

    fn create_text_clip(
        &self,
        text: String,
        custom_title: Option<String>,
        category: Option<CategoryId>,
    ) -> Result<cloudwind_shelf_core::Item> {
        let _settings = self.runtime.lock_settings();
        if text.trim().is_empty() {
            return Err(ShelfError::InvalidInput("Clip text cannot be empty".into()));
        }
        let item = cloudwind_shelf_core::NewItem::from_text(
            Lane::Clipboard,
            text,
            cloudwind_shelf_core::Origin::pc(None),
            cloudwind_shelf_core::now_secs(),
        )
        .in_category(category)
        .with_custom_title(custom_title);
        self.bridge.store().insert(item)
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
        let deleted = {
            let _settings = self.runtime.lock_settings();
            self.bridge.store().delete_category(id)?
        };
        if !deleted {
            return Err(ShelfError::CategoryNotFound(id.0.clone()));
        }
        self.runtime.prune_collection_shortcuts();
        Ok(())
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
                if item.secret_concealed {
                    return Err(ShelfError::InvalidInput(
                        "Concealed secrets stay on this PC and cannot be sent".into(),
                    ));
                }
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
            if item.secret_concealed {
                return;
            }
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
        if item.secret_concealed {
            let secret = self.reveal_secret(id)?;
            return cloudwind_platform::set_clipboard_secret_text(&secret)
                .map_err(clipboard_error);
        }
        let result = match item.payload {
            Payload::File { path, .. } => {
                let path = self
                    .file_path(id, path)
                    .ok_or_else(|| ShelfError::Other(anyhow::anyhow!("File is unavailable")))?;
                cloudwind_platform::set_clipboard_files(&[path])
            }
            Payload::Text(text) | Payload::Url(text) => {
                if item.has_rich {
                    let rich = self.store().get_rich_formats(id)?;
                    if !rich.is_empty() {
                        cloudwind_platform::write_rich_text(
                            &text,
                            rich.html.as_deref(),
                            rich.rtf.as_deref(),
                        )
                    } else {
                        cloudwind_platform::set_clipboard_text(&text)
                    }
                } else {
                    cloudwind_platform::set_clipboard_text(&text)
                }
            }
            Payload::Hex(text) => cloudwind_platform::set_clipboard_text(&text),
        };
        result.map_err(clipboard_error)
    }

    fn copy_as_plain_text(&self, id: &ItemId) -> Result<()> {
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
        if item.secret_concealed {
            let secret = self.reveal_secret(id)?;
            return cloudwind_platform::set_clipboard_secret_text(&secret)
                .map_err(clipboard_error);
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

    fn copy_transformed(&self, id: &ItemId, transform: TransformKind) -> Result<()> {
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
        if item.secret_concealed {
            return Err(ShelfError::InvalidInput(
                "Secret items cannot be transformed".into(),
            ));
        }
        let text = item
            .payload
            .as_text()
            .ok_or_else(|| ShelfError::InvalidInput("Item cannot be transformed".into()))?;
        let transformed = transform
            .apply(text)
            .ok_or_else(|| ShelfError::InvalidInput("Transform not applicable".into()))?;
        cloudwind_platform::set_clipboard_text(&transformed).map_err(clipboard_error)
    }

    fn reveal_secret(&self, id: &ItemId) -> Result<String> {
        let item = self
            .store()
            .get(id)
            .ok_or_else(|| ShelfError::ItemNotFound(id.0.clone()))?;
        if item
            .effective_expires_at()
            .is_some_and(|at| at <= cloudwind_shelf_core::now_secs())
        {
            return Err(ShelfError::Other(anyhow::anyhow!("Secret has expired")));
        }
        if !item.secret_concealed {
            return Ok(item.payload.as_text().unwrap_or_default().to_owned());
        }
        let require_auth = self
            .runtime
            .with_shelf_settings(|s| s.require_auth_for_secrets);
        if require_auth {
            let label = item
                .secret_kind
                .map(|k| k.label())
                .unwrap_or("concealed secret");
            let reason = format!("Verify your identity to access this {label}");
            match cloudwind_platform::authenticate_secret_access(&reason) {
                Ok(true) => {}
                Ok(false) => {
                    return Err(ShelfError::InvalidInput(
                        "Authentication cancelled".into(),
                    ));
                }
                Err(err) => {
                    return Err(ShelfError::Other(anyhow::anyhow!(
                        "Authentication unavailable: {err}"
                    )));
                }
            }
        }
        self.store()
            .unseal_secret(id)?
            .ok_or_else(|| ShelfError::ItemNotFound(id.0.clone()))
    }

    fn set_secret_kept(&self, id: &ItemId, keep: bool) -> Result<()> {
        let _settings = self.runtime.lock_settings();
        let item = self
            .bridge
            .store()
            .try_get_item(id)?
            .ok_or_else(|| ShelfError::ItemNotFound(id.0.clone()))?;
        if !item.secret_concealed {
            return Err(ShelfError::InvalidInput(
                "Only secret items can toggle Keep".into(),
            ));
        }
        let expires_at = if keep {
            None
        } else {
            let secs = self
                .runtime
                .with_shelf_settings(|s| s.secret_auto_expire_secs)
                .or(cloudwind_shelf_core::secrets::DEFAULT_SECRET_AUTO_EXPIRE_SECS)
                .unwrap_or(3600);
            Some(cloudwind_shelf_core::now_secs().saturating_add(secs))
        };
        self.bridge.store().set_expires_at(id, expires_at)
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
    fn quick_send_saved_copy_survives_expiry_without_duplicates() {
        for target in [None, Some("inbox")] {
            let dir = tempfile::tempdir().unwrap();
            let recv = dir.path().join("received");
            let runtime = Arc::new(Runtime::new(
                None, recv.clone(), 3600, 0, 0, String::new(), None, String::new(),
            ));
            let store = Arc::new(SqliteStore::open_in_state_dir(dir.path()).unwrap());
            let drops = Arc::new(DropStore::load(dir.path()).unwrap());
            let bridge = Arc::new(ShelfBridge::new(store.clone(), 3600));
            drops.set_observer(bridge.clone());
            let api = AgentShelfApi::new(runtime, drops.clone(), bridge.clone());
            let category = target.map(CategoryId::from);
            if let Some(id) = &category {
                store.upsert_category(cloudwind_shelf_core::Category {
                    id: id.clone(), name: "Inbox".into(), position: 0, color: None,
                }).unwrap();
            }

            let source = dir.path().join("incoming");
            std::fs::write(&source, b"file data").unwrap();
            let drop = drops.place(&recv, &source, "file.txt", DropMode::Quick, "direct", None, "").unwrap();
            let original = bridge.item_for_drop(&drop.id).unwrap();
            std::fs::write(&drop.path, b"short").unwrap();
            assert!(api.promote(&original.id).is_err(), "failed copy must leave the original intact");
            assert_eq!(store.get(&original.id).unwrap(), original);
            assert!(std::fs::read_dir(store.shelf_dir()).unwrap().all(|entry| {
                entry.unwrap().file_name() == "thumbs"
            }));
            std::fs::write(&drop.path, b"file data").unwrap();

            for _ in 0..2 {
                if category.is_some() {
                    api.set_category(&original.id, category.clone()).unwrap();
                } else {
                    api.promote(&original.id).unwrap();
                }
            }
            let query = cloudwind_shelf_core::Query::Lane(Lane::Clipboard);
            let history = store.list(&query, 10, 0);
            assert_eq!(history.len(), 1);
            let saved = &history[0];
            assert_ne!(original.id, saved.id);
            assert_eq!(saved.category, category);
            assert_eq!(store.get(&original.id).unwrap(), original);
            assert!(api.can_save(&original));
            assert!(api.has_library_copy(&original));
            let path = api.item_file_path(&saved.id).unwrap();
            assert!(path.starts_with(store.shelf_dir()));
            assert!(drop.path.exists());
            assert_eq!(drops.sweep_expired(3600, now_secs() + 3600), 1);
            assert!(!drop.path.exists());
            assert!(store.get(&original.id).is_none());
            assert_eq!(std::fs::read(&path).unwrap(), b"file data");

            if let Some(id) = &category {
                api.delete_category(id).unwrap();
            }
            let policy = cloudwind_shelf_core::RetentionPolicy {
                clipboard_max_bytes: 0,
                ..Default::default()
            };
            assert_eq!(store.try_sweep(now_secs() + 90 * 86400, &policy).unwrap(), 0);
            api.delete(&saved.id).unwrap();
            assert!(!path.exists());
        }
    }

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
        assert!(saved.path.exists());
        assert!(api.can_save(saved_item));

        let source = dir.path().join("star-source");
        std::fs::write(&source, b"starred").unwrap();
        let starred = drops
            .place(&recv, &source, "star.txt", DropMode::Quick, "direct", None, "")
            .unwrap();
        let id = bridge.item_for_drop(&starred.id).unwrap().id;
        assert!(api.set_favorite(&id, true).is_err());
        std::fs::write(recv.join("save.txt"), b"existing").unwrap();
        api.save_to_device(&saved_item.id).unwrap();
        assert!(api.was_exported(&saved_item.id));
        api.save_to_device(&saved_item.id).unwrap();
        assert_eq!(api.store().get(&saved_item.id).unwrap().expires_at, saved_item.expires_at);
        assert!(!api.has_library_copy(saved_item));
        assert_eq!(std::fs::read(recv.join("save.txt")).unwrap(), b"existing");
        assert_eq!(std::fs::read(recv.join("save (1).txt")).unwrap(), b"save.txt");
        assert!(!recv.join("save (2).txt").exists());
        assert!(DropStore::load(dir.path()).unwrap().was_exported(&saved.id));
        assert_eq!(drops.sweep_expired(3600, now_secs() + 3600), 2);
        assert!(!saved.path.exists());
        assert!(api.store().get(&id).is_none());
        let favorite = api.store().list(&cloudwind_shelf_core::Query::Favorites, 10, 0);
        assert!(favorite.is_empty());
        assert!(recv.join("save.txt").exists());
        assert!(recv.join("save (1).txt").exists());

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
        assert_eq!(
            api.copy_as_plain_text(&expired.id).unwrap_err().to_string(),
            "Item has expired"
        );
        assert_eq!(
            api.copy_transformed(&expired.id, TransformKind::Uppercase)
                .unwrap_err()
                .to_string(),
            "Item has expired"
        );
        assert!(matches!(
            api.copy_transformed(&missing.id, TransformKind::Uppercase),
            Err(ShelfError::InvalidInput(_))
        ));

        let text = api
            .store()
            .insert(
                NewItem::from_text(Lane::QuickSend, "#abc", Origin::device("Phone"), now)
                    .expiring_at(Some(now + api.settings().retention.quick_send_ttl_secs)),
            )
            .unwrap();
        let history = api.store().insert(
            NewItem::from_text(Lane::Clipboard, "#abc", Origin::device("Phone"), now),
        ).unwrap();
        api.promote(&text.id).unwrap();
        let matches = api.store().list(&cloudwind_shelf_core::Query::Lane(Lane::Clipboard), 20, 0);
        assert_eq!(matches.iter().filter(|item| item.payload == text.payload).count(), 1);
        assert!(api.store().get(&history.id).is_some());
        assert_eq!(api.store().get(&text.id).unwrap().expires_at, text.expires_at);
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

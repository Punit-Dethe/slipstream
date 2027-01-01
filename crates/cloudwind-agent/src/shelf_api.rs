//! In-process Shelf actions and Quick Send transfer routing.

#[cfg(test)]
use std::sync::atomic::{AtomicBool, Ordering};
use std::{
    collections::HashSet,
    io::Read,
    path::{Path, PathBuf},
    sync::{mpsc, Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};

use cloudwind_shelf_core::{
    detect_kind, secrets::SecretKind, sqlite::LockedShelf, CategoryId, CollectionLock, Device, DeviceId, DeviceType, DownloadState,
    EventWake, FileDownload, Item, ItemAction, ItemId, ItemStore, Kind, Lane, Payload,
    ProtectedType, Result, SecretSessions, SendHandle, SendProgress, SendState, ShelfApi,
    ShelfError, ShelfSettings, TransformKind,
};
use zeroize::{Zeroize, Zeroizing};

use crate::{
    drops::DropStore,
    outbox::{self, Outgoing, ALL_PHONES_ID, LEGACY_TARGET_ID},
    paired_devices::LEGACY_DEVICE_ID,
    runtime::{open_target, reveal_in_folder, Runtime},
    shelf_bridge::ShelfBridge,
    wake::Wake,
};

mod locked;
pub(crate) use locked::Tending;

fn file_gone() -> ShelfError {
    ShelfError::InvalidInput("This file was moved or deleted".into())
}

fn file_not_here() -> ShelfError {
    ShelfError::InvalidInput("File is on your other devices".into())
}

const OUTBOX_HANDLE: &str = "outbox:";

/// Folder (next to `shelf.db`) for short-lived plaintext copies of protected files that are
/// being opened, copied or dragged.
const UNSEALED_DIR_NAME: &str = "unsealed";
/// Plaintext copies older than this are shredded and deleted (the app that received the paste
/// or drop has read the file by then). Anything left is wiped on the next start.
const UNSEALED_TTL: Duration = Duration::from_secs(5 * 60);

/// OS user verification (Windows Hello / Touch ID / polkit). Tests inject a fake.
type Authenticator = Box<dyn Fn(&str) -> std::result::Result<bool, String> + Send + Sync>;

type PlatformResult = std::result::Result<(), cloudwind_platform::PlatformError>;
type SecretClipboardWrite = Box<dyn FnOnce() -> Result<()> + Send>;

/// Clock, clipboard writes, and OS open/reveal hooks (tests swap in fakes so they never touch
/// the real clipboard, launch real apps/Explorer, or wait 60 s).
struct SecretIo {
    clock: fn() -> Instant,
    secret_text: fn(&str) -> PlatformResult,
    files: fn(&[PathBuf]) -> PlatformResult,
    mixed: fn(Option<&str>, &[PathBuf]) -> PlatformResult,
    open: fn(&str),
    reveal: fn(&Path),
}

impl Default for SecretIo {
    fn default() -> Self {
        Self {
            clock: Instant::now,
            secret_text: cloudwind_platform::set_clipboard_secret_text,
            files: |paths| cloudwind_platform::set_clipboard_secret_mixed(None, paths),
            mixed: cloudwind_platform::set_clipboard_secret_mixed,
            open: open_target,
            reveal: reveal_in_folder,
        }
    }
}

pub(crate) struct AgentShelfApi {
    runtime: Arc<Runtime>,
    drops: Arc<DropStore>,
    bridge: Arc<ShelfBridge>,
    device_subscribers: Mutex<Vec<(mpsc::SyncSender<()>, EventWake)>>,
    pub(crate) runtime_wake: Arc<Wake>,
    /// Per-item "authenticated until" markers (no plaintext).
    secret_sessions: SecretSessions,
    authenticator: Authenticator,
    io: SecretIo,
    unsealed_cleanup_armed: Arc<Mutex<bool>>,
    shared_thumbnails: Arc<Mutex<HashSet<ItemId>>>,
    /// What the shelf reads: the store, with locked collections while they are open.
    locked: Arc<LockedShelf>,
    locked_copies: Mutex<locked::Copies>,
}

impl AgentShelfApi {
    pub(crate) fn new(
        runtime: Arc<Runtime>,
        drops: Arc<DropStore>,
        bridge: Arc<ShelfBridge>,
    ) -> Self {
        let locked = Arc::new(LockedShelf::new(bridge.store().clone()));
        let api = Self {
            runtime,
            drops,
            bridge,
            device_subscribers: Mutex::default(),
            runtime_wake: Wake::new(),
            secret_sessions: SecretSessions::default(),
            authenticator: Box::new(|reason| {
                cloudwind_platform::authenticate_secret_access(reason).map_err(|e| e.to_string())
            }),
            io: SecretIo::default(),
            unsealed_cleanup_armed: Arc::default(),
            shared_thumbnails: Arc::default(),
            locked,
            locked_copies: Mutex::default(),
        };
        // Plaintext copies left by a crash or a quit inside the TTL: wipe them now.
        cleanup_unsealed_dir(&api.unsealed_dir(), None);
        api
    }

    /// Restamp collections whose sync was turned back on, once the wait for a re-read is over.
    pub(crate) fn finish_reshare(&self) {
        let _ = self.bridge.store().library_finish_reshare();
    }

    #[cfg(test)]
    fn with_fakes(mut self, auth: Authenticator, io: SecretIo) -> Self {
        self.authenticator = auth;
        self.io = io;
        self
    }

    fn begin_shared_thumbnail(
        &self,
        id: &ItemId,
    ) -> Option<impl FnOnce() -> Option<PathBuf> + Send + 'static> {
        let store = Arc::clone(self.bridge.store());
        let files = self.runtime.item_files.read().ok()?.clone()?;
        let id = id.clone();
        let active = Arc::clone(&self.shared_thumbnails);
        {
            let mut requests = active.lock().ok()?;
            if requests.len() >= 2 || !requests.insert(id.clone()) {
                return None;
            }
        }
        Some(move || {
            let result = (|| {
                let item = store.try_get_item(&id).ok()??;
                if let Some(path) = item.thumb.filter(|path| path.is_file()) {
                    return Some(path);
                }
                let Payload::PendingFile { sha256, .. } = item.payload else {
                    return None;
                };
                let uid = store.cloud_item_uid(&id).ok()??;
                let bytes = files.thumbnail(&uid).ok()??;
                if bytes.len() > 30 * 1024 {
                    return None;
                }
                let path = store.write_owned_file("preview.png", &bytes, true).ok()?;
                if store
                    .set_pending_thumbnail(&id, &sha256, &path)
                    .unwrap_or(false)
                {
                    Some(path)
                } else {
                    store.discard_blob(&path);
                    None
                }
            })();
            active.lock().unwrap().remove(&id);
            result
        })
    }

    /// Where the copy of an item in Google Drive stands: `backed_up`, `waiting`, `over_limit` or
    /// `error`. `None` when it does not go there.
    pub(crate) fn drive_state(&self, id: &ItemId) -> Option<&'static str> {
        use crate::cloud::BackupState;
        let files = self.runtime.item_files.read().ok()?.clone()?;
        let store = self.bridge.store();
        let item = store.try_get_item(id).ok()??;
        let goes_there = |id: &CategoryId| {
            store.category_shared(id) == Some(true) && store.category_cloud(id) == Some(true)
        };
        if !(item.all_categories().iter().any(goes_there)
            || (!item.hidden_from_history && goes_there(&CategoryId("all".into()))))
        {
            return None;
        }
        let uid = store.cloud_item_uid(id).ok()??;
        files.backup_state(&uid).map(|state| match state {
            BackupState::BackedUp => "backed_up",
            BackupState::Waiting => "waiting",
            BackupState::OverLimit => "over_limit",
            BackupState::Error => "error",
        })
    }

    pub(crate) fn shared_thumbnail(&self, id: &ItemId) -> Option<PathBuf> {
        self.begin_shared_thumbnail(id)?()
    }

    fn unsealed_dir(&self) -> PathBuf {
        let shelf = self.bridge.store().shelf_dir();
        shelf.parent().unwrap_or(shelf).join(UNSEALED_DIR_NAME)
    }

    /// Prompt once (unless auth is off or every concealed item is inside its 60 s window) and
    /// unlock all concealed items of this action together.
    fn authorize_secrets(&self, items: &[&Item]) -> Result<()> {
        let concealed: Vec<&Item> = items
            .iter()
            .copied()
            .filter(|i| i.secret_concealed)
            .collect();
        if concealed.is_empty() {
            return Ok(());
        }
        let ids: Vec<ItemId> = concealed.iter().map(|i| i.id.clone()).collect();
        let require = self
            .runtime
            .with_shelf_settings(|s| s.require_auth_for_secrets);
        let reason = match concealed.as_slice() {
            [one] => format!(
                "Verify your identity to access this {}",
                one.secret_kind
                    .map(|k| k.label())
                    .unwrap_or("concealed secret")
            ),
            many => format!("Verify your identity to access {} secrets", many.len()),
        };
        self.secret_sessions
            .authorize(&ids, require, self.io.clock, || {
                (self.authenticator)(&reason)
            })
    }

    /// Enforce the backend lock state for an action without prompting.
    fn require_unlocked(&self, item: &Item, action: ItemAction) -> Result<()> {
        if self.protection_state(item).allows(action) {
            return Ok(());
        }
        let msg = match action {
            ItemAction::Delete => "Unlock this secret before deleting it",
            ItemAction::Send => "Unlock this secret before sending it",
            ItemAction::DragExternal => "Unlock the protected file before dragging it",
            ItemAction::EditValue => "Unlock this secret before editing it",
            _ => "Unlock this secret first",
        };
        Err(ShelfError::InvalidInput(msg.into()))
    }

    fn live_item(&self, id: &ItemId) -> Result<Item> {
        let item = self
            .store()
            .get(id)
            .ok_or_else(|| ShelfError::ItemNotFound(id.0.clone()))?;
        if item
            .effective_expires_at()
            .is_some_and(|at| at <= cloudwind_shelf_core::now_secs())
        {
            return Err(ShelfError::Other(anyhow::anyhow!("This item has expired")));
        }
        Ok(item)
    }

    /// Decrypt a protected file into the app's `unsealed` folder (caller already authorized)
    /// and arm the TTL cleanup.
    fn unsealed_copy(&self, id: &ItemId) -> Result<PathBuf> {
        self.arm_unsealed_cleanup();
        self.store().decrypt_protected_file(id, &self.unsealed_dir())
    }

    /// Remove old plaintext copies now, and the one about to be made after its time.
    fn arm_unsealed_cleanup(&self) {
        let dir = self.unsealed_dir();
        let mut cleaning = self
            .unsealed_cleanup_armed
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        cleanup_unsealed_dir(&dir, Some(UNSEALED_TTL));
        if !*cleaning {
            let armed = Arc::clone(&self.unsealed_cleanup_armed);
            let spawned = std::thread::Builder::new()
                .name("unsealed-cleanup".into())
                .stack_size(64 * 1024)
                .spawn(move || loop {
                    std::thread::sleep(UNSEALED_TTL + Duration::from_secs(5));
                    let mut cleaning = armed.lock().unwrap_or_else(|e| e.into_inner());
                    if cleanup_unsealed_dir(&dir, Some(UNSEALED_TTL)) == 0 {
                        *cleaning = false;
                        break;
                    }
                });
            *cleaning = spawned.is_ok();
        }
    }

    /// Authorize and prepare a clipboard write that can be discarded if the stack changes
    /// while authentication or decryption is in progress.
    pub(crate) fn prepare_concealed_copy(&self, item: &Item) -> Result<SecretClipboardWrite> {
        if self.is_locked_item(&item.id) {
            return self.prepare_locked_copy(&item.id);
        }
        self.authorize_secrets(&[item])?;
        if item.secret_kind == Some(SecretKind::ProtectedFile) {
            let path = self.unsealed_copy(&item.id)?;
            let write = self.io.files;
            return Ok(Box::new(move || write(&[path]).map_err(clipboard_error)));
        }
        let secret = self
            .store()
            .unseal_secret(&item.id)?
            .ok_or_else(|| ShelfError::ItemNotFound(item.id.0.clone()))?;
        let secret = Zeroizing::new(secret);
        let write = self.io.secret_text;
        Ok(Box::new(move || write(&secret).map_err(clipboard_error)))
    }

    fn copy_concealed(&self, item: &Item) -> Result<()> {
        self.prepare_concealed_copy(item)?()
    }

    /// Open a protected file (temp copy) or protected link after authorization.
    fn open_concealed(&self, item: &Item) -> Result<()> {
        match item.secret_kind {
            Some(SecretKind::ProtectedFile) => {
                self.authorize_secrets(&[item])?;
                let path = self.unsealed_copy(&item.id)?;
                (self.io.open)(&path.to_string_lossy());
                Ok(())
            }
            Some(SecretKind::ProtectedLink) | Some(SecretKind::SignInLink) => {
                self.authorize_secrets(&[item])?;
                let mut url = self
                    .store()
                    .unseal_secret(&item.id)?
                    .ok_or_else(|| ShelfError::ItemNotFound(item.id.0.clone()))?;
                if detect_kind(&url) == Kind::Link {
                    (self.io.open)(url.trim());
                }
                url.zeroize();
                Ok(())
            }
            _ => Err(ShelfError::InvalidInput(
                "This secret has nothing to open".into(),
            )),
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
            .retain(|(tx, _)| {
                !matches!(tx.try_send(()), Err(mpsc::TrySendError::Disconnected(())))
            });
    }

    pub(crate) fn notify_devices(&self) {
        self.device_subscribers
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .retain(|(tx, wake)| {
                match tx.try_send(()) {
                    Ok(()) => wake(),
                    Err(mpsc::TrySendError::Full(())) => {}
                    Err(mpsc::TrySendError::Disconnected(())) => return false,
                }
                true
            });
    }

    fn resolve_target_devices(&self, dev: &DeviceId) -> Result<Vec<String>> {
        if dev.0.starts_with("peer:") {
            return self
                .runtime
                .peers
                .get()
                .filter(|peers| peers.quick_target(&dev.0))
                .map(|_| vec![dev.0.clone()])
                .ok_or_else(|| ShelfError::DeviceNotFound(dev.0.clone()));
        }
        if self.runtime.paired_devices().is_some() || self.runtime.peers.get().is_some() {
            let records = self.runtime.paired_phone_ids();
            if records.is_empty() {
                return Err(ShelfError::DeviceNotFound(dev.0.clone()));
            }
            if dev.0 == ALL_PHONES_ID {
                return Ok(records);
            }
            if dev.0 == LEGACY_TARGET_ID && records.len() == 1 {
                return Ok(vec![records[0].clone()]);
            }
            if records.contains(&dev.0) {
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

    pub(crate) fn send_items(&self, dev: &DeviceId, items: Vec<Outgoing>) -> Result<SendHandle> {
        #[cfg(feature = "pretend-devices")]
        if let Some(sent) = crate::pretend_devices::send(dev, items.len()) {
            return sent;
        }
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
        let mut sig: Vec<(String, bool)> = self
            .runtime
            .peers
            .get()
            .map(|peers| {
                peers
                    .quick_targets()
                    .into_iter()
                    .map(|d| (d.id.0, d.online))
                    .collect()
            })
            .unwrap_or_default();
        if let Some(pd) = self.runtime.paired_devices() {
            sig.extend(
                pd.list()
                    .into_iter()
                    .map(|d| (d.id.clone(), d.is_online(now))),
            );
            return sig;
        }
        if let Some(online) = self.runtime.outbox.get().and_then(|o| o.phone_at(now)) {
            sig.push((LEGACY_DEVICE_ID.to_string(), online));
        }
        sig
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
        if item.secret_concealed
            || item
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
    /// The user-visible file "Show in folder" selects: a received drop (receive folder or its
    /// Temp) or a referenced file the user copied in place. `None` for concealed/expired items,
    /// missing files and files held in Slipstream's own storage (pasted images, screenshots):
    /// revealing an internal blob folder would mislead, so the entry is hidden there.
    fn reveal_path(&self, item: &cloudwind_shelf_core::Item) -> Option<PathBuf> {
        let Payload::File { path, .. } = &item.payload else {
            return None;
        };
        let is_drop = self.bridge.drop_id_for(&item.id).is_some();
        let path = self.file_path(&item.id, path.clone())?;
        if !is_drop
            && self.bridge.store().file_provenance(&path)
                == cloudwind_shelf_core::FileProvenance::Owned
        {
            return None;
        }
        Some(path)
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
        self.require_open(id)?;
        let store = self.bridge.store();
        if category.is_some() && self.is_temporary_quick_send(id)? {
            return store.save_quick_send(id, category, cloudwind_shelf_core::now_secs());
        }
        store.set_category(id, category)
    }

    fn is_temporary_quick_send(&self, id: &ItemId) -> Result<bool> {
        Ok(self
            .bridge
            .store()
            .try_get_item(id)?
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
                    "{failed_files} {} couldn't be saved",
                    if failed_files == 1 { "file" } else { "files" }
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
    fn download_files(&self, ids: &[ItemId]) -> Option<FileDownload> {
        use crate::cloud::FileState;
        let files = self.runtime.item_files.read().ok()?.clone()?;
        let uids = ids
            .iter()
            .map(|id| self.bridge.store().cloud_item_uid(id).ok().flatten())
            .collect::<Vec<_>>();
        let requested: Vec<_> = uids.iter().map(Option::is_some).collect();
        let ticket = files.fetch(uids.into_iter().flatten().collect());
        let files = Arc::downgrade(&files);
        let runtime = Arc::downgrade(&self.runtime);
        let count = ids.len();
        Some(Box::new(move || {
            let current = runtime
                .upgrade()
                .and_then(|rt| rt.item_files.read().ok()?.clone());
            if !current.is_some_and(|current| files.ptr_eq(&Arc::downgrade(&current))) {
                return vec![DownloadState::Unavailable; count];
            }
            let mut progress = ticket.progress().into_iter();
            requested
                .iter()
                .map(|requested| {
                    let Some(progress) = requested.then(|| progress.next()).flatten() else {
                        return DownloadState::Unavailable;
                    };
                    match progress.state {
                        FileState::Waiting => DownloadState::Waiting,
                        FileState::Transferring => DownloadState::Transferring(
                            (progress.bytes.saturating_mul(1000) / progress.total.max(1)).min(1000)
                                as u16,
                        ),
                        FileState::Here => DownloadState::Here,
                        FileState::Unavailable => DownloadState::Unavailable,
                        FileState::Error => DownloadState::Error,
                    }
                })
                .collect()
        }))
    }

    fn prioritize_collection_files(&self, category: &CategoryId) {
        let Some(files) = self
            .runtime
            .item_files
            .read()
            .ok()
            .and_then(|slot| slot.clone())
        else {
            return;
        };
        let limit = files.automatic_download_bytes().min(
            self.runtime
                .with_shelf_settings(|s| s.device_sync.max_file_bytes()),
        );
        if limit == 0 {
            return;
        }
        let store = Arc::clone(self.bridge.store());
        let category = category.clone();
        std::thread::spawn(move || {
            if let Ok(uids) = store.pending_collection_uids(&category, limit) {
                if !uids.is_empty() {
                    files.prefetch(uids);
                }
            }
        });
    }

    fn request_shared_thumbnail(&self, id: &ItemId, wake: EventWake) -> bool {
        let Some(job) = self.begin_shared_thumbnail(id) else {
            return false;
        };
        std::thread::spawn(move || {
            job();
            wake();
        });
        true
    }

    fn store(&self) -> Arc<dyn ItemStore> {
        self.locked.clone()
    }

    fn delete(&self, id: &ItemId) -> Result<()> {
        self.require_open(id)?;
        if let Some(item) = self.store().get(id) {
            self.require_unlocked(&item, ItemAction::Delete)?;
        }
        let _settings = self.runtime.lock_settings();
        self.secret_sessions.forget(id);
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
        self.bridge
            .store()
            .save_quick_send(id, None, cloudwind_shelf_core::now_secs())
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
        if self.was_exported(id) {
            return Ok(());
        }
        let item = self
            .bridge
            .store()
            .try_get_item(id)?
            .ok_or_else(|| ShelfError::ItemNotFound(id.0.clone()))?;
        if !self.can_save(&item)
            || item
                .expires_at
                .is_some_and(|at| at <= cloudwind_shelf_core::now_secs())
        {
            return Err(ShelfError::InvalidInput(
                "This file was moved or deleted".into(),
            ));
        }
        let receive_dir = self.runtime.receive_dir();
        if let Some(drop_id) = self.bridge.drop_id_for(id) {
            self.drops
                .export_quick(&drop_id, &receive_dir, self.runtime.quick_send_ttl_secs())?;
        } else if let Payload::File { path, name, .. } = item.payload {
            self.drops
                .with_export(&format!("shelf:{}", id.0), || -> Result<()> {
                    let store = self.bridge.store();
                    if store.was_exported(id) {
                        return Ok(());
                    }
                    let mut source = std::fs::File::open(&path)?;
                    let output = self
                        .drops
                        .export_shelf_file(&mut source, &receive_dir, &name)?;
                    cloudwind_core::origin::copy_mark(&path, &output);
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

    fn add_category(&self, id: &ItemId, category: &CategoryId) -> Result<()> {
        self.require_open(id)?;
        let _settings = self.runtime.lock_settings();
        let store = self.bridge.store();
        if self.is_temporary_quick_send(id)? {
            return store.save_quick_send(
                id,
                Some(category.clone()),
                cloudwind_shelf_core::now_secs(),
            );
        }
        store.add_category(id, category)
    }

    fn remove_category(&self, id: &ItemId, category: &CategoryId) -> Result<()> {
        self.require_open(id)?;
        let _settings = self.runtime.lock_settings();
        self.bridge.store().remove_category(id, category)
    }

    fn update_item(
        &self,
        id: &ItemId,
        text: Option<String>,
        custom_title: Option<Option<String>>,
    ) -> Result<cloudwind_shelf_core::Item> {
        let _settings = self.runtime.lock_settings();
        self.locked.update_item(id, text, custom_title)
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
        let hidden = category.as_ref().is_some_and(|cid| {
            self.runtime
                .with_shelf_settings(|s| s.collection_keeps_out_of_all(cid))
        });
        let item = cloudwind_shelf_core::NewItem::from_text(
            Lane::Clipboard,
            text,
            cloudwind_shelf_core::Origin::pc(None),
            cloudwind_shelf_core::now_secs(),
        )
        .in_category(category)
        .with_custom_title(custom_title);
        self.bridge
            .store()
            .insert_for_capture(item, hidden, false)
            .map(|(item, _)| item)
    }

    fn category_cloud(&self, id: &CategoryId) -> Option<bool> {
        self.bridge.store().category_cloud(id)
    }

    fn set_category_cloud(&self, id: &CategoryId, cloud: bool) -> Result<()> {
        self.bridge.store().set_category_cloud(id, cloud)
    }

    fn turn_off_category_backup(&self, id: &CategoryId, remove_from_drive: bool) -> Result<()> {
        self.bridge
            .store()
            .set_category_backup(id, false, remove_from_drive)
    }

    fn category_shared(&self, id: &CategoryId) -> Option<bool> {
        self.bridge.store().category_shared(id)
    }

    fn set_category_shared(&self, id: &CategoryId, shared: bool) -> Result<()> {
        self.bridge.store().set_category_shared(id, shared)
    }

    fn set_category_color(&self, id: &CategoryId, color: Option<String>) -> Result<()> {
        self.bridge.store().set_category_color(id, color.as_deref())
    }

    fn delete_category(&self, id: &CategoryId) -> Result<()> {
        let deleted = if self.bridge.store().category_locked(id) {
            self.delete_locked(id)?
        } else {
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
        let mut devices = self
            .runtime
            .peers
            .get()
            .map(|peers| peers.quick_targets())
            .unwrap_or_default();
        #[cfg(feature = "pretend-devices")]
        devices.extend(crate::pretend_devices::devices());
        if let Some(pd) = self.runtime.paired_devices() {
            let records = pd.list();
            for rec in records.iter().filter(|record| {
                self.runtime
                    .peers
                    .get()
                    .is_none_or(|peers| peers.upgraded_phone(&record.id).is_none())
            }) {
                devices.push(Device {
                    id: DeviceId(rec.id.clone()),
                    alias: rec.display_name(),
                    device_type: DeviceType::Mobile,
                    online: rec.is_online(now),
                    queues_offline: true,
                });
            }
            if devices
                .iter()
                .filter(|device| device.device_type == DeviceType::Mobile)
                .count()
                >= 2
            {
                devices.push(Device {
                    id: DeviceId(ALL_PHONES_ID.into()),
                    alias: "All paired phones".into(),
                    device_type: DeviceType::Mobile,
                    online: devices
                        .iter()
                        .any(|device| device.device_type == DeviceType::Mobile && device.online),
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
                .unwrap_or_else(|| "Your phone (Perch)".into());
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
        #[cfg(feature = "pretend-devices")]
        if let Some(sent) = crate::pretend_devices::send(dev, items.len()) {
            return sent;
        }
        let store = self.store();
        let items = items
            .iter()
            .map(|id| {
                let item = store
                    .get(id)
                    .ok_or_else(|| ShelfError::ItemNotFound(id.0.clone()))?;
                if item.is_private() {
                    return Err(ShelfError::InvalidInput(
                        "Concealed secrets stay on this device and cannot be sent".into(),
                    ));
                }
                Ok(match item.payload {
                    Payload::PendingFile { .. } => return Err(file_not_here()),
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

    fn send_unlocked_to_device(&self, dev: &DeviceId, items: &[ItemId]) -> Result<SendHandle> {
        #[cfg(feature = "pretend-devices")]
        if let Some(sent) = crate::pretend_devices::send(dev, items.len()) {
            return sent;
        }
        if items.is_empty() {
            return Err(ShelfError::InvalidInput("Nothing to send".into()));
        }
        // Validate the target device and outbox BEFORE unsealing any secret payload or creating
        // a short-lived unsealed file copy.
        let targets = self.resolve_target_devices(dev)?;
        let outbox = self
            .runtime
            .outbox
            .get()
            .ok_or_else(|| ShelfError::DeviceNotFound(dev.0.clone()))?;
        let store = self.store();
        let live_items: Vec<Item> = items
            .iter()
            .map(|id| self.live_item(id))
            .collect::<Result<Vec<_>>>()?;
        let private = |item: &Item| item.is_private();
        if !live_items.iter().any(private) {
            return self.send_to_device(dev, items);
        }
        // Reject if ANY concealed item lacks an active unlock grant before unsealing anything.
        for item in &live_items {
            self.require_unlocked(item, ItemAction::Send)?;
        }
        let mut outgoing = Vec::with_capacity(live_items.len());
        let mut remaining = outbox::MAX_PRIVATE_SEND_BYTES;
        let too_large = || {
            ShelfError::InvalidInput(
                "Protected Quick Send is limited to 64 MiB per selection".into(),
            )
        };
        for item in live_items {
            let (bytes, file, link) = if item.secret_concealed {
                let mut payload = store
                    .unseal_protected(&item.id)?
                    .ok_or_else(|| ShelfError::ItemNotFound(item.id.0.clone()))?;
                if payload.is_file() {
                    if payload.size > remaining {
                        return Err(too_large());
                    }
                    let (_, size, mut from) = self.bridge.store().open_protected_file(&item.id)?;
                    let mut bytes = Zeroizing::new(vec![0; payload.size as usize]);
                    from.read_exact(&mut bytes)?;
                    if size != payload.size {
                        return Err(ShelfError::InvalidInput(
                            "Protected file size changed".into(),
                        ));
                    }
                    let file = Some((
                        std::mem::take(&mut payload.file_name),
                        std::mem::take(&mut payload.mime),
                    ));
                    (bytes, file, false)
                } else {
                    let text = std::mem::take(&mut payload.text);
                    let link =
                        payload.ptype == ProtectedType::Url || detect_kind(&text) == Kind::Link;
                    (Zeroizing::new(text.into_bytes()), None, link)
                }
            } else {
                match item.payload {
                    Payload::PendingFile { .. } => return Err(file_not_here()),
                    Payload::File {
                        path, name, mime, ..
                    } => {
                        let path = if item.lane == Lane::Locked {
                            self.arm_unsealed_cleanup();
                            Some(self.locked.file(&item.id, &self.unsealed_dir())?)
                        } else {
                            self.file_path(&item.id, path)
                        }
                        .ok_or_else(|| ShelfError::ItemNotFound(item.id.0.clone()))?;
                        let mut bytes = Zeroizing::new(Vec::new());
                        std::fs::File::open(path)?
                            .take(remaining + 1)
                            .read_to_end(&mut bytes)?;
                        (bytes, Some((name, mime)), false)
                    }
                    Payload::Url(url) => (Zeroizing::new(url.into_bytes()), None, true),
                    Payload::Text(text) | Payload::Hex(text) => {
                        (Zeroizing::new(text.into_bytes()), None, false)
                    }
                }
            };
            remaining = remaining
                .checked_sub(bytes.len() as u64)
                .ok_or_else(too_large)?;
            outgoing.push(Outgoing::Private { bytes, file, link });
        }
        let id = outbox.enqueue_for(&targets, outgoing)?;
        Ok(SendHandle(format!("{OUTBOX_HANDLE}{id}")))
    }

    fn send_progress(&self, handle: &SendHandle) -> SendProgress {
        #[cfg(feature = "pretend-devices")]
        if let Some(progress) = crate::pretend_devices::progress(handle) {
            return progress;
        }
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

    fn turn_on_clipboard_history(&self) -> Result<()> {
        self.runtime
            .update_settings(crate::runtime::SettingsPatch::clipboard_history(true))
            .map(|_| ())
            .map_err(ShelfError::Other)
    }

    fn open(&self, id: &ItemId) -> Result<()> {
        let item = self.live_item(id)?;
        if item.secret_concealed {
            return self.open_concealed(&item);
        }
        if item.lane == Lane::Locked {
            return self.open_locked_item(id).map(|_| ());
        }
        match item.payload {
            Payload::PendingFile { .. } => return Err(file_not_here()),
            Payload::File { path, .. } => {
                let path = self.file_path(id, path).ok_or_else(file_gone)?;
                (self.io.open)(&path.to_string_lossy());
            }
            Payload::Url(url) if detect_kind(&url) == Kind::Link => (self.io.open)(url.trim()),
            _ => {}
        }
        Ok(())
    }

    fn reveal(&self, id: &ItemId) {
        if let Some(path) = self
            .store()
            .get(id)
            .and_then(|item| self.reveal_path(&item))
        {
            (self.io.reveal)(&path);
        }
    }

    fn can_reveal(&self, item: &cloudwind_shelf_core::Item) -> bool {
        self.reveal_path(item).is_some()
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
            return Err(ShelfError::Other(anyhow::anyhow!("This item has expired")));
        }
        if item.is_private() {
            return self.copy_concealed(&item);
        }
        let result = match item.payload {
            Payload::PendingFile { .. } => return Err(file_not_here()),
            Payload::File { path, .. } => {
                let path = self
                    .file_path(id, path)
                    .ok_or_else(file_gone)?;
                cloudwind_platform::set_clipboard_files(&[path])
            }
            Payload::Text(text) => {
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
            Payload::Url(url) => cloudwind_platform::set_clipboard_text(&url),
            Payload::Hex(text) => cloudwind_platform::set_clipboard_text(&text),
        };
        result.map_err(clipboard_error)?;
        let _ = self
            .store()
            .touch_used(id, cloudwind_shelf_core::now_secs());
        Ok(())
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
            return Err(ShelfError::Other(anyhow::anyhow!("This item has expired")));
        }
        if item.is_private() {
            return self.copy_concealed(&item);
        }
        let result = match item.payload {
            Payload::PendingFile { .. } => return Err(file_not_here()),
            Payload::File { path, .. } => {
                let path = self
                    .file_path(id, path)
                    .ok_or_else(file_gone)?;
                cloudwind_platform::set_clipboard_files(&[path])
            }
            Payload::Text(text) | Payload::Url(text) | Payload::Hex(text) => {
                cloudwind_platform::set_clipboard_text(&text)
            }
        };
        result.map_err(clipboard_error)?;
        let _ = self
            .store()
            .touch_used(id, cloudwind_shelf_core::now_secs());
        Ok(())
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
            return Err(ShelfError::Other(anyhow::anyhow!("This item has expired")));
        }
        if item.secret_concealed {
            return Err(ShelfError::InvalidInput(
                "Reveal this item before changing its text".into(),
            ));
        }
        let text = item
            .payload
            .as_text()
            .ok_or_else(|| ShelfError::InvalidInput("Only text can be changed this way".into()))?;
        let transformed = transform
            .apply(text)
            .ok_or_else(|| ShelfError::InvalidInput("This doesn't work on this text".into()))?;
        cloudwind_platform::set_clipboard_text(&transformed).map_err(clipboard_error)
    }

    fn reveal_secret(&self, id: &ItemId) -> Result<String> {
        let item = self
            .live_item(id)
            .map_err(|_| ShelfError::Other(anyhow::anyhow!("Secret has expired or was removed")))?;
        if !item.secret_concealed {
            return Ok(item.payload.as_text().unwrap_or_default().to_owned());
        }
        if item.secret_kind == Some(SecretKind::ProtectedFile) {
            return Err(ShelfError::InvalidInput(
                "Protected files open or copy as files".into(),
            ));
        }
        self.authorize_secrets(&[&item])?;
        self.store()
            .unseal_secret(id)?
            .ok_or_else(|| ShelfError::ItemNotFound(id.0.clone()))
    }

    fn open_protected(&self, id: &ItemId) -> Result<()> {
        let item = self.live_item(id)?;
        self.open_concealed(&item)
    }

    fn authorize_protected_drag(&self, ids: &[ItemId]) -> Result<()> {
        let items = ids
            .iter()
            .map(|id| self.live_item(id))
            .collect::<Result<Vec<_>>>()?;
        let items: Vec<_> = items.iter().collect();
        self.authorize_secrets(&items)
    }

    fn protected_drag_path(&self, id: &ItemId) -> Result<PathBuf> {
        let item = self.live_item(id)?;
        if item.lane == Lane::Locked {
            // Not the preview's copy: whoever it is dropped on may read it after the shelf closed.
            self.arm_unsealed_cleanup();
            return self.locked.file(id, &self.unsealed_dir());
        }
        if item.secret_kind != Some(SecretKind::ProtectedFile) {
            return Err(ShelfError::InvalidInput(
                "Unlock the protected file before dragging it".into(),
            ));
        }
        self.require_unlocked(&item, ItemAction::DragExternal)?;
        self.unsealed_copy(id)
    }

    fn protect_item(&self, id: &ItemId) -> Result<Item> {
        // Encrypting reveals nothing, so it never prompts.
        let _settings = self.runtime.lock_settings();
        if self.bridge.drop_id_for(id).is_some() || self.is_temporary_quick_send(id)? {
            return Err(ShelfError::InvalidInput(
                "Save this Quick Send item to your shelf before protecting it".into(),
            ));
        }
        self.bridge.store().protect_item(id)
    }

    fn unprotect_item(&self, id: &ItemId) -> Result<Item> {
        let item = self.live_item(id)?;
        if !item.secret_concealed {
            return Err(ShelfError::InvalidInput(
                "This item is not protected".into(),
            ));
        }
        self.authorize_secrets(&[&item])?;
        let _settings = self.runtime.lock_settings();
        let plain = self.bridge.store().unprotect_item(id)?;
        self.secret_sessions.forget(id);
        Ok(plain)
    }

    fn update_secret(&self, id: &ItemId, value: String) -> Result<Item> {
        let item = self.live_item(id)?;
        self.require_unlocked(&item, ItemAction::EditValue)?;
        let _settings = self.runtime.lock_settings();
        self.bridge.store().update_secret_value(id, value)
    }

    fn secret_unlocked(&self, id: &ItemId) -> bool {
        !self
            .runtime
            .with_shelf_settings(|s| s.require_auth_for_secrets)
            || self.secret_sessions.is_unlocked(id, (self.io.clock)())
    }

    fn secret_unlock_remaining(&self, id: &ItemId) -> Option<Duration> {
        if !self
            .runtime
            .with_shelf_settings(|s| s.require_auth_for_secrets)
        {
            return None;
        }
        self.secret_sessions.remaining(id, (self.io.clock)())
    }

    fn has_unlocked_secrets(&self) -> bool {
        self.runtime
            .with_shelf_settings(|s| s.require_auth_for_secrets)
            && self.secret_sessions.has_active((self.io.clock)())
    }

    fn unlock_secrets(&self, ids: &[ItemId]) -> Result<()> {
        let items = ids
            .iter()
            .map(|id| self.live_item(id))
            .collect::<Result<Vec<_>>>()?;
        let refs: Vec<&Item> = items.iter().collect();
        self.authorize_secrets(&refs)
    }

    fn lock_secret(&self, id: &ItemId) {
        self.secret_sessions.lock(id);
    }

    fn collection_lock(&self, id: &CategoryId) -> CollectionLock {
        self.lock_state(id)
    }

    fn lock_collection(&self, id: &CategoryId) -> Result<()> {
        self.lock(id)
    }

    fn remove_collection_lock(&self, id: &CategoryId) -> Result<()> {
        self.remove_lock(id)
    }

    fn open_locked_collections(&self) -> Result<()> {
        self.open_all_locked()
    }

    fn close_locked_collections(&self) {
        self.close_locked();
    }

    fn with_readable_file(&self, item: Item) -> Item {
        self.preview_copy(item)
    }

    fn end_secret_sessions(&self) {
        self.secret_sessions.end_all();
    }

    fn reconcile_drops(&self) {
        let _ = self.drops.prune_missing();
    }

    fn copy_items_to_clipboard(&self, ids: &[ItemId]) -> Result<()> {
        if let [id] = ids {
            return self.copy_to_clipboard(id);
        }
        let store = self.store();
        let now = cloudwind_shelf_core::now_secs();
        let items: Vec<_> = ids
            .iter()
            .filter_map(|id| store.get(id))
            .filter(|it| !it.effective_expires_at().is_some_and(|at| at <= now))
            .collect();
        if items.iter().any(|it| it.payload.is_pending()) {
            return Err(file_not_here());
        }
        if !items
            .iter()
            .any(|it| it.is_private())
        {
            let clip = cloudwind_shelf_core::combine_for_clipboard(&items, now, |id, path| {
                self.file_path(id, path.to_path_buf())
            })?;
            cloudwind_platform::set_clipboard_mixed(clip.text.as_deref(), &clip.files)
                .map_err(clipboard_error)?;
            for item in &items {
                let _ = store.touch_used(&item.id, now);
            }
            return Ok(());
        }
        // One prompt unlocks every concealed card of this multi-selection.
        let refs: Vec<&Item> = items.iter().collect();
        self.authorize_secrets(&refs)?;
        let mut texts: Vec<String> = Vec::new();
        let mut files = Vec::new();
        let mut result = Ok(());
        for item in &items {
            if item.lane == Lane::Locked {
                match self.locked_payload(&item.id) {
                    Ok(Payload::File { path, .. }) => files.push(path),
                    Ok(payload) => texts.extend(payload.as_text().map(str::to_owned)),
                    Err(err) => result = Err(err),
                }
                continue;
            }
            if item.secret_concealed {
                if item.secret_kind == Some(SecretKind::ProtectedFile) {
                    match self.unsealed_copy(&item.id) {
                        Ok(path) => files.push(path),
                        Err(err) => result = Err(err),
                    }
                } else {
                    match store.unseal_secret(&item.id) {
                        Ok(Some(text)) => texts.push(text),
                        Ok(None) => {}
                        Err(err) => result = Err(err),
                    }
                }
                continue;
            }
            match &item.payload {
                Payload::PendingFile { .. } => return Err(file_not_here()),
                Payload::File { path, .. } => files.extend(self.file_path(&item.id, path.clone())),
                Payload::Text(t) | Payload::Url(t) | Payload::Hex(t) => texts.push(t.clone()),
            }
        }
        if result.is_ok() {
            let mut text = texts.join(cloudwind_shelf_core::MULTI_COPY_SEPARATOR);
            result = if text.len() > cloudwind_shelf_core::MAX_MULTI_COPY_TEXT_BYTES {
                Err(ShelfError::Other(anyhow::anyhow!(
                    "Too much text to copy at once"
                )))
            } else if files.is_empty() {
                // Secret markers keep clipboard history / cloud clipboard from keeping it.
                (self.io.secret_text)(&text).map_err(clipboard_error)
            } else {
                (self.io.mixed)((!text.is_empty()).then_some(text.as_str()), &files)
                    .map_err(clipboard_error)
            };
            text.zeroize();
        }
        for t in &mut texts {
            t.zeroize();
        }
        result
    }
}

/// Shred and delete plaintext copies in `dir` older than `max_age` (`None` = all of them).
/// Returns how many copies are still there (too new, or held open by another app).
fn cleanup_unsealed_dir(dir: &Path, max_age: Option<Duration>) -> usize {
    let Some(parent) = dir.parent().and_then(|path| path.canonicalize().ok()) else {
        return 0;
    };
    let Ok(dir) = dir.canonicalize() else {
        return 0;
    };
    if dir.parent() != Some(parent.as_path())
        || dir.file_name() != Some(std::ffi::OsStr::new(UNSEALED_DIR_NAME))
    {
        return 0;
    }
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return 0;
    };
    let now = SystemTime::now();
    let mut left = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        // Clean only directories made by the decryptor. A symlink or junction can point out of storage.
        if !entry.file_name().to_string_lossy().starts_with("open-")
            || !entry.file_type().is_ok_and(|kind| kind.is_dir())
            || !path.canonicalize().is_ok_and(|real| real == path)
        {
            continue;
        }
        let due = max_age.is_none_or(|age| {
            entry
                .metadata()
                .and_then(|m| m.modified())
                .map(|t| now.duration_since(t).unwrap_or_default() >= age)
                .unwrap_or(true)
        });
        if !due {
            left += 1;
            continue;
        }
        if let Ok(files) = std::fs::read_dir(&path) {
            for file in files.flatten() {
                let file_path = file.path();
                if file.file_type().is_ok_and(|kind| kind.is_file())
                    && file_path.canonicalize().is_ok_and(|real| real == file_path)
                {
                    cloudwind_shelf_core::sqlite::shred_file(&file_path);
                    let _ = std::fs::remove_file(file_path);
                }
            }
        }
        let _ = std::fs::remove_dir(&path);
        if path.exists() {
            left += 1;
        }
    }
    left
}

fn clipboard_error(err: cloudwind_platform::PlatformError) -> ShelfError {
    let message = match err {
        cloudwind_platform::PlatformError::Os {
            op: "OpenClipboard",
            ..
        } => "Another app is using the clipboard. Try again",
        _ => "Couldn't copy this. Try again",
    };
    ShelfError::Other(anyhow::anyhow!(message))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drops::DropMode;
    use cloudwind_shelf_core::{now_secs, sqlite::SqliteStore, NewItem, Origin};

    #[test]
    fn folder_actions_keep_other_places_and_protect_starred_search_results() {
        use cloudwind_shelf_core::{LibraryFilter, LibraryTab, Query};

        let dir = tempfile::tempdir().unwrap();
        let runtime = Arc::new(Runtime::new(
            None,
            dir.path().join("received"),
            3600,
            0,
            0,
            String::new(),
            None,
            String::new(),
        ));
        let store = Arc::new(SqliteStore::open_in_state_dir(dir.path()).unwrap());
        let drops = Arc::new(DropStore::load(dir.path()).unwrap());
        let bridge = Arc::new(ShelfBridge::new(store.clone(), 3600));
        let api = AgentShelfApi::new(runtime, drops, bridge);
        let folder = |name: &str| {
            store
                .sync_create_category(name, name, None)
                .unwrap()
                .category
                .id
        };
        let work = folder("Work");
        let ideas = folder("Ideas");
        let item = store
            .insert(
                NewItem::from_text(
                    Lane::Clipboard,
                    "important note",
                    Origin::pc(None),
                    now_secs(),
                )
                .in_category(Some(work.clone())),
            )
            .unwrap();
        api.add_category(&item.id, &ideas).unwrap();

        api.delete_from_place(&item.id, Some(work.as_str()))
            .unwrap();
        assert!(!store.get(&item.id).unwrap().has_category(&work));
        assert!(store.get(&item.id).unwrap().has_category(&ideas));
        assert_eq!(store.list(&Query::Lane(Lane::Clipboard), 10, 0).len(), 1);

        let search = LibraryFilter {
            tab: LibraryTab::History,
            search: "important".into(),
            ..LibraryFilter::default()
        };
        assert_eq!(store.try_list_cards(&search).unwrap().len(), 1);
        api.delete_from_place(&item.id, Some("all")).unwrap();
        assert!(store.list(&Query::Lane(Lane::Clipboard), 10, 0).is_empty());
        // Global search from All still finds the copy in Ideas.
        assert_eq!(store.try_list_cards(&search).unwrap().len(), 1);
        assert!(store.get(&item.id).unwrap().has_category(&ideas));
        api.delete_from_place(&item.id, Some(ideas.as_str()))
            .unwrap();
        assert!(store.get(&item.id).is_none());
        assert!(store.try_list_cards(&search).unwrap().is_empty());

        let left_in_all = store
            .insert(
                NewItem::from_text(
                    Lane::Clipboard,
                    "still in All",
                    Origin::pc(None),
                    now_secs(),
                )
                .in_category(Some(work.clone())),
            )
            .unwrap();
        api.delete_from_place(&left_in_all.id, Some(work.as_str()))
            .unwrap();
        assert!(!store.get(&left_in_all.id).unwrap().hidden_from_history);

        let item = store
            .insert(
                NewItem::from_text(
                    Lane::Clipboard,
                    "starred note",
                    Origin::pc(None),
                    now_secs(),
                )
                .in_category(Some(work.clone())),
            )
            .unwrap();
        api.add_category(&item.id, &ideas).unwrap();
        api.set_favorite(&item.id, true).unwrap();
        assert_eq!(store.list(&Query::Favorites, 10, 0).len(), 1);
        assert!(api.delete_from_place(&item.id, None).is_err());
        assert!(api.delete_from_place(&item.id, Some("all")).is_err());
        assert!(api
            .delete_from_place(&item.id, Some(ideas.as_str()))
            .is_err());
        api.set_favorite(&item.id, false).unwrap();
        api.delete_from_place(&item.id, None).unwrap();
        assert!(store.get(&item.id).is_none());

        // Clearing a collection: starred items stay, what is also elsewhere stays there.
        let add = |text: &str| {
            let origin = Origin::pc(None);
            let item = NewItem::from_text(Lane::Clipboard, text, origin, now_secs());
            store.insert(item.in_category(Some(work.clone()))).unwrap().id
        };
        let (starred, in_both, only_here) = (add("one"), add("two"), add("three"));
        api.set_favorite(&starred, true).unwrap();
        api.add_category(&in_both, &ideas).unwrap();
        api.delete_from_place(&only_here, Some("all")).unwrap();
        assert_eq!(api.clear_category(&work, false).unwrap(), 1);
        let inside = store.list(&Query::Category(work.clone()), 10, 0);
        assert_eq!(inside.iter().map(|item| &item.id).collect::<Vec<_>>(), [&starred]);
        assert!(store.get(&in_both).unwrap().has_category(&ideas));
        assert!(!store.get(&in_both).unwrap().hidden_from_history);
        assert!(store.get(&only_here).is_none());
        assert_eq!(api.clear_category(&ideas, false).unwrap(), 0);
        assert!(store.get(&in_both).is_some(), "still in All");
        api.add_category(&in_both, &work).unwrap();
        assert_eq!(api.clear_category(&work, true).unwrap(), 1);
        assert!(store.get(&in_both).is_none() && store.get(&starred).is_some());
    }

    #[test]
    fn quick_send_saved_copy_survives_expiry_without_duplicates() {
        for target in [None, Some("inbox")] {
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
            let bridge = Arc::new(ShelfBridge::new(store.clone(), 3600));
            drops.set_observer(bridge.clone());
            let api = AgentShelfApi::new(runtime, drops.clone(), bridge.clone());
            let category = target.map(CategoryId::from);
            if let Some(id) = &category {
                store
                    .upsert_category(cloudwind_shelf_core::Category {
                        id: id.clone(),
                        name: "Inbox".into(),
                        position: 0,
                        color: None,
                    })
                    .unwrap();
            }

            let source = dir.path().join("incoming");
            std::fs::write(&source, b"file data").unwrap();
            let drop = drops
                .place(
                    &recv,
                    &source,
                    "file.txt",
                    DropMode::Quick,
                    "direct",
                    None,
                    "",
                )
                .unwrap();
            let original = bridge.item_for_drop(&drop.id).unwrap();
            std::fs::write(&drop.path, b"short").unwrap();
            assert!(
                api.promote(&original.id).is_err(),
                "failed copy must leave the original intact"
            );
            assert_eq!(store.get(&original.id).unwrap(), original);
            assert!(std::fs::read_dir(store.shelf_dir())
                .unwrap()
                .all(|entry| { entry.unwrap().file_name() == "thumbs" }));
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
            assert_eq!(
                store.try_sweep(now_secs() + 90 * 86400, &policy).unwrap(),
                0
            );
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
            .place(
                &recv,
                &source,
                "star.txt",
                DropMode::Quick,
                "direct",
                None,
                "",
            )
            .unwrap();
        let id = bridge.item_for_drop(&starred.id).unwrap().id;
        assert!(api.set_favorite(&id, true).is_err());
        api.save_to_device(&saved_item.id).unwrap();
        assert!(api.was_exported(&saved_item.id));
        api.save_to_device(&saved_item.id).unwrap();
        // Unified folder: saving/keeping clears expiry in place without creating a duplicate file.
        assert_eq!(api.store().get(&saved_item.id).unwrap().expires_at, None);
        assert!(!api.has_library_copy(saved_item));
        assert_eq!(std::fs::read(&saved.path).unwrap(), b"save.txt");
        assert!(!recv.join("save (1).txt").exists());
        assert!(DropStore::load(dir.path()).unwrap().was_exported(&saved.id));
        // Only the un-kept `star.txt` expires; `save.txt` remains untouched in the same folder.
        assert_eq!(drops.sweep_expired(3600, now_secs() + 3600), 1);
        assert!(saved.path.exists());
        assert!(api.store().get(&id).is_none());
        let favorite = api
            .store()
            .list(&cloudwind_shelf_core::Query::Favorites, 10, 0);
        assert!(favorite.is_empty());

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
            api.copy_to_clipboard(&missing.id).unwrap_err().user_message(),
            "This file was moved or deleted"
        );
        assert_eq!(
            api.open(&missing.id).unwrap_err().user_message(),
            "This file was moved or deleted"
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
            "This item has expired"
        );
        assert_eq!(
            api.copy_as_plain_text(&expired.id).unwrap_err().to_string(),
            "This item has expired"
        );
        assert_eq!(
            api.copy_transformed(&expired.id, TransformKind::Uppercase)
                .unwrap_err()
                .to_string(),
            "This item has expired"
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
        let history = api
            .store()
            .insert(NewItem::from_text(
                Lane::Clipboard,
                "#abc",
                Origin::device("Phone"),
                now,
            ))
            .unwrap();
        api.promote(&text.id).unwrap();
        let matches = api
            .store()
            .list(&cloudwind_shelf_core::Query::Lane(Lane::Clipboard), 20, 0);
        assert_eq!(
            matches
                .iter()
                .filter(|item| item.payload == text.payload)
                .count(),
            1
        );
        assert!(api.store().get(&history.id).is_some());
        assert_eq!(
            api.store().get(&text.id).unwrap().expires_at,
            text.expires_at
        );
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

    mod secret_sessions {
        use super::*;
        use std::{
            cell::{Cell, RefCell},
            sync::atomic::AtomicUsize,
        };

        thread_local! {
            static OFFSET: Cell<Duration> = const { Cell::new(Duration::ZERO) };
            static CLIPBOARD: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
            static OPENED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
            static REVEALED: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
        }

        fn clock() -> Instant {
            Instant::now() + OFFSET.with(Cell::get)
        }
        fn fake_text(text: &str) -> PlatformResult {
            CLIPBOARD.with(|c| c.borrow_mut().push(text.to_owned()));
            Ok(())
        }
        fn fake_files(paths: &[PathBuf]) -> PlatformResult {
            CLIPBOARD.with(|c| c.borrow_mut().push(format!("files:{}", paths.len())));
            Ok(())
        }
        fn fake_mixed(text: Option<&str>, paths: &[PathBuf]) -> PlatformResult {
            CLIPBOARD.with(|c| {
                c.borrow_mut().push(format!(
                    "mixed:{}:{}",
                    text.unwrap_or_default(),
                    paths.len()
                ))
            });
            Ok(())
        }
        fn fake_open(target: &str) {
            OPENED.with(|o| o.borrow_mut().push(target.to_owned()));
        }
        fn fake_reveal(path: &Path) {
            REVEALED.with(|r| r.borrow_mut().push(path.to_path_buf()));
        }
        fn fake_io() -> SecretIo {
            SecretIo {
                clock,
                secret_text: fake_text,
                files: fake_files,
                mixed: fake_mixed,
                open: fake_open,
                reveal: fake_reveal,
            }
        }
        fn last_clip() -> String {
            CLIPBOARD.with(|c| c.borrow().last().cloned().unwrap_or_default())
        }

        /// One fake OS prompt unlocks an item (or a whole multi-selection) for 60 s: copy,
        /// edit (open + save), multi-copy and delete never re-prompt; the window expires after
        /// 60 s and ends when the shelf closes. No real Windows Hello prompt or clipboard.
        #[test]
        fn one_auth_unlocks_copy_edit_delete_for_60_seconds() {
            let dir = tempfile::tempdir().unwrap();
            let recv = dir.path().join("received");
            let runtime = Arc::new(Runtime::new(
                None,
                recv,
                3600,
                0,
                0,
                String::new(),
                None,
                String::new(),
            ));
            assert!(runtime.with_shelf_settings(|s| s.require_auth_for_secrets));
            let store = Arc::new(
                SqliteStore::open_in_state_dir(dir.path())
                    .unwrap()
                    .with_sealer(Arc::new(cloudwind_shelf_core::TestSealer::default())),
            );
            let drops = Arc::new(DropStore::load(dir.path()).unwrap());
            let bridge = Arc::new(ShelfBridge::new(store.clone(), 3600));
            let prompts = Arc::new(AtomicUsize::new(0));
            let allow = Arc::new(AtomicBool::new(true));
            let api = AgentShelfApi::new(runtime, drops, bridge).with_fakes(
                {
                    let (prompts, allow) = (prompts.clone(), allow.clone());
                    Box::new(move |_reason| {
                        prompts.fetch_add(1, Ordering::SeqCst);
                        Ok(allow.load(Ordering::SeqCst))
                    })
                },
                fake_io(),
            );
            let count = || prompts.load(Ordering::SeqCst);
            let now = now_secs();

            let mut detected = NewItem::from_text(
                Lane::Clipboard,
                "sk-test-XXXXdetected0001",
                Origin::pc(None),
                now,
            );
            detected.secret_kind = Some(SecretKind::ApiKey);
            detected.secret_concealed = true;
            let key = store.insert(detected).unwrap().id;

            api.copy_to_clipboard(&key).unwrap();
            assert_eq!(
                (count(), last_clip()),
                (1, "sk-test-XXXXdetected0001".to_owned())
            );
            // Edit: opening the editor reveals (no prompt), saving re-seals (no prompt).
            assert_eq!(api.reveal_secret(&key).unwrap(), "sk-test-XXXXdetected0001");
            api.update_secret(&key, "sk-test-XXXXrotated0002".into())
                .unwrap();
            api.copy_as_plain_text(&key).unwrap();
            assert_eq!(
                (count(), last_clip()),
                (1, "sk-test-XXXXrotated0002".to_owned())
            );
            assert!(api.secret_unlocked(&key));

            // Protect a note and a file; one prompt for the multi-selection unlocks both.
            let note = store
                .insert(NewItem::from_text(
                    Lane::Clipboard,
                    "wifi: sk-test-XXXXnote",
                    Origin::pc(None),
                    now,
                ))
                .unwrap()
                .id;
            let pdf = store
                .write_owned_file("plan.pdf", b"%PDF sk-test-XXXX", false)
                .unwrap();
            let file = store
                .insert(NewItem::from_file(
                    Lane::Clipboard,
                    &pdf,
                    17,
                    "application/pdf",
                    None,
                    Origin::pc(None),
                    now,
                ))
                .unwrap()
                .id;
            api.protect_item(&note).unwrap();
            api.protect_item(&file).unwrap();
            assert_eq!(count(), 1, "protecting never prompts");
            api.copy_items_to_clipboard(&[note.clone(), file.clone()])
                .unwrap();
            assert_eq!(
                (count(), last_clip()),
                (2, "mixed:wifi: sk-test-XXXXnote:1".to_owned())
            );
            api.copy_to_clipboard(&file).unwrap();
            api.copy_to_clipboard(&note).unwrap();
            assert_eq!(count(), 2);
            let unsealed = api.unsealed_dir();
            assert_eq!(
                cleanup_unsealed_dir(&unsealed, Some(UNSEALED_TTL)),
                2,
                "fresh copies stay"
            );

            // Delete never prompts.
            api.delete(&note).unwrap();
            assert_eq!(count(), 2);

            // The window ends after 60 s.
            OFFSET.with(|o| o.set(Duration::from_secs(61)));
            assert!(!api.secret_unlocked(&key));
            api.copy_to_clipboard(&key).unwrap();
            assert_eq!(count(), 3);
            // Closing the shelf ends it too; a cancelled prompt copies nothing.
            api.end_secret_sessions();
            allow.store(false, Ordering::SeqCst);
            CLIPBOARD.with(|c| c.borrow_mut().clear());
            assert!(api.copy_to_clipboard(&key).is_err());
            assert!(api.unprotect_item(&file).is_err());
            assert_eq!((count(), last_clip()), (5, String::new()));
            allow.store(true, Ordering::SeqCst);
            let plain = api.unprotect_item(&file).unwrap();
            assert!(!plain.secret_concealed);
            assert_eq!(count(), 6);

            // Plaintext copies are shredded and removed.
            assert_eq!(cleanup_unsealed_dir(&unsealed, None), 0);
            assert_eq!(std::fs::read_dir(&unsealed).unwrap().count(), 0);
        }

        #[test]
        fn reveal_then_copy_prompts_once_and_unlocked_send_respects_boundaries() {
            OFFSET.with(|o| o.set(Duration::ZERO));
            CLIPBOARD.with(|c| c.borrow_mut().clear());

            let dir = tempfile::tempdir().unwrap();
            let recv = dir.path().join("received");
            let runtime = Arc::new(Runtime::new(
                None,
                recv,
                3600,
                0,
                0,
                String::new(),
                None,
                String::new(),
            ));
            let outbox = Arc::new(crate::outbox::Outbox::open(dir.path()).unwrap());
            assert!(runtime.outbox.set(outbox).is_ok());
            let paired =
                Arc::new(crate::paired_devices::PairedDevices::load(dir.path(), None).unwrap());
            let now = now_secs();
            let (dev_record, _) = paired.insert_device(Some("Fake Pixel"), now).unwrap();
            let dev_id = DeviceId(dev_record.id);
            runtime.set_paired_devices(paired);

            let store = Arc::new(
                SqliteStore::open_in_state_dir(dir.path())
                    .unwrap()
                    .with_sealer(Arc::new(cloudwind_shelf_core::TestSealer::default())),
            );
            store
                .upsert_category(cloudwind_shelf_core::Category {
                    id: CategoryId("vault".into()),
                    name: "Vault".into(),
                    position: 0,
                    color: None,
                })
                .unwrap();
            let drops = Arc::new(DropStore::load(dir.path()).unwrap());
            let bridge = Arc::new(ShelfBridge::new(store.clone(), 3600));
            let prompts = Arc::new(AtomicUsize::new(0));
            let api = AgentShelfApi::new(runtime, drops, bridge).with_fakes(
                {
                    let prompts = prompts.clone();
                    Box::new(move |_reason| {
                        prompts.fetch_add(1, Ordering::SeqCst);
                        Ok(true)
                    })
                },
                fake_io(),
            );
            let count = || prompts.load(Ordering::SeqCst);

            let mut secret_text = NewItem::from_text(
                Lane::Clipboard,
                "sk-test-XXXX-reveal-copy-0001",
                Origin::pc(None),
                now,
            );
            secret_text.secret_kind = Some(SecretKind::ApiKey);
            secret_text.secret_concealed = true;
            let key = store.insert(secret_text).unwrap().id;

            let mut second_secret = NewItem::from_text(
                Lane::Clipboard,
                "ghp_test_XXXX_other_secret_0002",
                Origin::pc(None),
                now,
            );
            second_secret.secret_kind = Some(SecretKind::AuthToken);
            second_secret.secret_concealed = true;
            let other = store.insert(second_secret).unwrap().id;

            let url_item = store
                .insert(NewItem::from_text(
                    Lane::Clipboard,
                    "https://example.test/secret-token?k=fake",
                    Origin::pc(None),
                    now,
                ))
                .unwrap()
                .id;
            api.protect_item(&url_item).unwrap();

            let pdf = store
                .write_owned_file("secret-plan.pdf", b"%PDF fake-secret-file", false)
                .unwrap();
            let file_item = store
                .insert(NewItem::from_file(
                    Lane::Clipboard,
                    &pdf,
                    21,
                    "application/pdf",
                    None,
                    Origin::pc(None),
                    now,
                ))
                .unwrap()
                .id;
            api.protect_item(&file_item).unwrap();

            // 1. Reveal -> double-click copy (`copy_items_to_clipboard(&[key])`) prompts once.
            assert_eq!(
                api.reveal_secret(&key).unwrap(),
                "sk-test-XXXX-reveal-copy-0001"
            );
            assert_eq!(count(), 1);
            assert!(api.secret_unlocked(&key));
            assert!(!api.secret_unlocked(&other), "unlock is scoped per item");
            api.copy_items_to_clipboard(&[key.clone()]).unwrap();
            assert_eq!(
                (count(), last_clip()),
                (1, "sk-test-XXXX-reveal-copy-0001".to_owned())
            );

            // 2. Category move keeps the secret sealed and requires only its ID (0 prompts).
            api.set_category(&other, Some(CategoryId("vault".into())))
                .unwrap();
            assert_eq!(count(), 1);
            let moved = store.get(&other).unwrap();
            assert_eq!(moved.category, Some(CategoryId("vault".into())));
            assert!(moved.secret_concealed);
            assert_eq!(moved.payload, Payload::Text(String::new()));

            // 3. Locked secrets (including protected files) cannot be sent via Quick Send drop,
            //    and validation fails before prompting or creating unsealed files.
            assert!(api
                .send_unlocked_to_device(&dev_id, &[other.clone()])
                .is_err());
            assert!(api
                .send_unlocked_to_device(&dev_id, &[file_item.clone()])
                .is_err());
            assert_eq!(
                count(),
                1,
                "send_unlocked_to_device never prompts on its own"
            );
            let unsealed = api.unsealed_dir();
            assert_eq!(
                std::fs::read_dir(&unsealed).map(|d| d.count()).unwrap_or(0),
                0,
                "locked send must not create unsealed copies"
            );

            // 4. Unknown device rejects before unsealing even for an unlocked secret.
            assert!(matches!(
                api.send_unlocked_to_device(&DeviceId("missing-phone".into()), &[key.clone()]),
                Err(ShelfError::DeviceNotFound(_))
            ));

            // 5. Generic `send_to_device` (used by LAN/HTTP APIs) MUST keep rejecting even
            //    unlocked secrets.
            assert!(
                api.send_to_device(&dev_id, &[key.clone()]).is_err(),
                "send_to_device must refuse concealed secrets even when unlocked"
            );

            // 6. Unlocked text, link, and protected file secrets send through the explicit
            //    Quick Send drop path.
            let text_handle = api
                .send_unlocked_to_device(&dev_id, &[key.clone()])
                .unwrap();
            assert!(text_handle.0.starts_with(OUTBOX_HANDLE));

            assert!(api.reveal_secret(&url_item).is_ok());
            assert_eq!(count(), 2);
            let link_handle = api
                .send_unlocked_to_device(&dev_id, &[url_item.clone()])
                .unwrap();
            assert!(link_handle.0.starts_with(OUTBOX_HANDLE));

            api.authorize_protected_drag(&[file_item.clone()]).unwrap();
            assert_eq!(count(), 3);
            let file_handle = api
                .send_unlocked_to_device(&dev_id, &[file_item.clone()])
                .unwrap();
            assert!(file_handle.0.starts_with(OUTBOX_HANDLE));

            let outbox = api.runtime.outbox.get().unwrap();
            outbox.wait_staging_idle();
            let listing =
                serde_json::to_value(outbox.list(&dev_id.0, Duration::ZERO).unwrap()).unwrap();
            let queued = listing["items"].as_array().unwrap();
            assert_eq!(queued.len(), 3);
            assert!(queued
                .iter()
                .any(|entry| entry["text"] == "sk-test-XXXX-reveal-copy-0001"));
            let file_id = queued
                .iter()
                .find(|entry| entry["name"] == "secret-plan.pdf")
                .unwrap()["id"]
                .as_str()
                .unwrap();
            let crate::outbox::Download::Body { mut body, .. } =
                outbox.download(&dev_id.0, file_id, None).unwrap()
            else {
                panic!("authorized recipient should be able to read the protected file");
            };
            let mut received = Vec::new();
            body.read_to_end(&mut received).unwrap();
            assert_eq!(received, b"%PDF fake-secret-file");
            let durable = dir.path().join("outbox");
            assert_eq!(std::fs::read(durable.join("queue.json")).unwrap(), b"[]");
            assert_eq!(std::fs::read_dir(durable).unwrap().count(), 1);
            assert!(
                !unsealed.exists(),
                "Quick Send must never stage a plaintext file on disk"
            );

            // 7. Expired grants and ended sessions block Quick Send drop again.
            OFFSET.with(|o| o.set(Duration::from_secs(61)));
            assert!(!api.secret_unlocked(&key));
            assert!(api
                .send_unlocked_to_device(&dev_id, &[key.clone()])
                .is_err());

            assert!(api.reveal_secret(&key).is_ok());
            assert_eq!(count(), 4);
            api.end_secret_sessions();
            assert!(!api.secret_unlocked(&key));
            assert!(api
                .send_unlocked_to_device(&dev_id, &[key.clone()])
                .is_err());

            assert_eq!(cleanup_unsealed_dir(&unsealed, None), 0);
        }

        #[test]
        fn move_secrets_and_protected_files_to_collection_without_auth_and_record_open_reveal() {
            OFFSET.with(|o| o.set(Duration::ZERO));
            CLIPBOARD.with(|c| c.borrow_mut().clear());
            OPENED.with(|o| o.borrow_mut().clear());
            REVEALED.with(|r| r.borrow_mut().clear());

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
            let store = Arc::new(
                SqliteStore::open_in_state_dir(dir.path())
                    .unwrap()
                    .with_sealer(Arc::new(cloudwind_shelf_core::TestSealer::default())),
            );
            store
                .upsert_category(cloudwind_shelf_core::Category {
                    id: CategoryId("vault".into()),
                    name: "Vault".into(),
                    position: 0,
                    color: None,
                })
                .unwrap();
            let drops = Arc::new(DropStore::load(dir.path()).unwrap());
            let bridge = Arc::new(ShelfBridge::new(store.clone(), 3600));
            drops.set_observer(bridge.clone());

            let prompts = Arc::new(AtomicUsize::new(0));
            let allow = Arc::new(AtomicBool::new(false));
            let api = AgentShelfApi::new(runtime, drops.clone(), bridge.clone()).with_fakes(
                {
                    let (prompts, allow) = (prompts.clone(), allow.clone());
                    Box::new(move |_reason| {
                        prompts.fetch_add(1, Ordering::SeqCst);
                        Ok(allow.load(Ordering::SeqCst))
                    })
                },
                fake_io(),
            );
            let count = || prompts.load(Ordering::SeqCst);
            let now = now_secs();

            // Concealed API key + protected file both move into a collection with 0 auth prompts
            // and remain sealed & unreadable in the collection view.
            let mut api_key = NewItem::from_text(
                Lane::Clipboard,
                "sk-test-XXXX-move-without-auth",
                Origin::pc(None),
                now,
            );
            api_key.secret_kind = Some(SecretKind::ApiKey);
            api_key.secret_concealed = true;
            let key_id = store.insert(api_key).unwrap().id;

            let doc_owned = store
                .write_owned_file("secret-contract.pdf", b"%PDF secret-contract", false)
                .unwrap();
            let protected_file_id = store
                .insert(NewItem::from_file(
                    Lane::Clipboard,
                    &doc_owned,
                    20,
                    "application/pdf",
                    None,
                    Origin::pc(None),
                    now,
                ))
                .unwrap()
                .id;
            api.protect_item(&protected_file_id).unwrap();

            api.set_category(&key_id, Some(CategoryId("vault".into())))
                .unwrap();
            api.set_category(&protected_file_id, Some(CategoryId("vault".into())))
                .unwrap();
            assert_eq!(
                count(),
                0,
                "moving secrets and protected files must never invoke auth"
            );

            let vault_items = store.list(
                &cloudwind_shelf_core::Query::Category(CategoryId("vault".into())),
                10,
                0,
            );
            assert_eq!(vault_items.len(), 2);
            for item in &vault_items {
                assert!(item.secret_concealed);
                assert!(!api.secret_unlocked(&item.id));
                assert_ne!(
                    item.payload.as_text(),
                    Some("sk-test-XXXX-move-without-auth"),
                    "secret plaintext must never be loaded into collection listing"
                );
            }
            assert!(api.item_file_path(&protected_file_id).is_none());
            // Reveal on a protected file MUST NEVER expose any path or invoke OS reveal.
            api.reveal(&protected_file_id);
            assert!(REVEALED.with(|r| r.borrow().is_empty()));
            assert_eq!(count(), 0);
            // Open on a protected file is still auth-gated (currently allow=false).
            assert!(api.open_protected(&protected_file_id).is_err());
            assert_eq!(count(), 1);
            assert!(OPENED.with(|o| o.borrow().is_empty()));

            // Non-secret items: link, owned image, referenced video, audio, and Quick Send file.
            let link_id = store
                .insert(NewItem::from_text(
                    Lane::Clipboard,
                    "https://example.org/docs/guide",
                    Origin::pc(None),
                    now,
                ))
                .unwrap()
                .id;
            // Pasted image and voice note held in Slipstream's own storage: Open works, Show in
            // folder is hidden (an internal blob folder would mislead).
            let owned_img = store
                .write_owned_file("clip-1.png", b"\x89PNG\r\n\x1a\n", false)
                .unwrap();
            let owned_audio = store
                .write_owned_file("voice note.mp3", b"ID3", false)
                .unwrap();
            let insert_file = |path: &Path, mime: &str| {
                store
                    .insert(NewItem::from_file(
                        Lane::Clipboard,
                        path,
                        3,
                        mime,
                        None,
                        Origin::pc(None),
                        now,
                    ))
                    .unwrap()
                    .id
            };
            let owned_img_id = insert_file(&owned_img, "image/png");
            let owned_audio_id = insert_file(&owned_audio, "audio/mpeg");
            // Files the user copied in place (referenced where they live) reveal with selection.
            let user_dir = dir.path().join("My Files");
            std::fs::create_dir_all(&user_dir).unwrap();
            let ref_img = user_dir.join("holiday photo.png");
            let ref_video = user_dir.join("demo, take (1).mp4");
            let ref_audio = user_dir.join("song & more.mp3");
            let ref_file = user_dir.join("report 100%.pdf");
            for path in [&ref_img, &ref_video, &ref_audio, &ref_file] {
                std::fs::write(path, b"bytes").unwrap();
            }
            let ref_img_id = insert_file(&ref_img, "image/png");
            let ref_video_id = insert_file(&ref_video, "video/mp4");
            let ref_audio_id = insert_file(&ref_audio, "audio/mpeg");
            let ref_file_id = insert_file(&ref_file, "application/pdf");
            // A file received from the phone lives in the receive folder: real, user-visible.
            let qs_src = dir.path().join("from-phone.jpg");
            std::fs::write(&qs_src, b"jpg").unwrap();
            let qs_drop = drops
                .place(
                    &recv,
                    &qs_src,
                    "from-phone.jpg",
                    DropMode::Quick,
                    "direct",
                    None,
                    "",
                )
                .unwrap();
            let qs_id = bridge.item_for_drop(&qs_drop.id).unwrap().id;
            let missing_id = insert_file(&dir.path().join("gone.mp4"), "video/mp4");

            let can_reveal = |id: &ItemId| api.can_reveal(&store.get(id).unwrap());
            assert!(!can_reveal(&link_id));
            assert!(!can_reveal(&owned_img_id));
            assert!(!can_reveal(&owned_audio_id));
            assert!(!can_reveal(&missing_id));
            assert!(!can_reveal(&protected_file_id));
            assert!(!can_reveal(&key_id));
            for id in [
                &ref_img_id,
                &ref_video_id,
                &ref_audio_id,
                &ref_file_id,
                &qs_id,
            ] {
                assert!(can_reveal(id), "{id:?} should offer Show in folder");
            }

            for id in [
                &link_id,
                &owned_img_id,
                &owned_audio_id,
                &ref_img_id,
                &ref_video_id,
                &ref_audio_id,
                &ref_file_id,
                &qs_id,
                &missing_id,
            ] {
                let _ = api.open(id);
                api.reveal(id);
            }

            let opened = OPENED.with(|o| o.borrow().clone());
            assert_eq!(
                opened,
                vec![
                    "https://example.org/docs/guide".to_string(),
                    owned_img.to_string_lossy().into_owned(),
                    owned_audio.to_string_lossy().into_owned(),
                    ref_img.to_string_lossy().into_owned(),
                    ref_video.to_string_lossy().into_owned(),
                    ref_audio.to_string_lossy().into_owned(),
                    ref_file.to_string_lossy().into_owned(),
                    qs_drop.path.to_string_lossy().into_owned(),
                ]
            );

            let revealed = REVEALED.with(|r| r.borrow().clone());
            assert_eq!(
                revealed,
                vec![
                    ref_img.clone(),
                    ref_video.clone(),
                    ref_audio.clone(),
                    ref_file.clone(),
                    qs_drop.path.clone(),
                ]
            );
            // The exact OS call each reveal makes: on Windows SHOpenFolderAndSelectItems on the
            // canonical backslash path, with `explorer.exe /select,"<path>"` as the fallback.
            #[cfg(windows)]
            for path in &revealed {
                let canonical = std::fs::canonicalize(path).unwrap();
                let expected = canonical
                    .to_string_lossy()
                    .trim_start_matches(r"\\?\")
                    .to_string();
                assert_eq!(
                    crate::runtime::reveal_call(path),
                    Some(crate::runtime::OsCall::ShellSelect {
                        explorer_arg: format!("/select,\"{expected}\""),
                        path: expected,
                    })
                );
            }
            #[cfg(unix)]
            for path in &revealed {
                assert!(crate::runtime::reveal_call(path).is_some());
            }
        }

        #[test]
        fn locked_state_blocks_delete_allows_star_and_category_and_shares_one_backend_timer() {
            let dir = tempfile::tempdir().unwrap();
            let recv = dir.path().join("Slipstream");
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
            let store = Arc::new(
                SqliteStore::open_in_state_dir(dir.path())
                    .unwrap()
                    .with_sealer(cloudwind_platform::secret_sealer()),
            );
            store
                .upsert_category(cloudwind_shelf_core::Category {
                    id: CategoryId("vault".into()),
                    name: "Vault".into(),
                    position: 0,
                    color: None,
                })
                .unwrap();
            let drops = Arc::new(DropStore::load(dir.path()).unwrap());
            let bridge = Arc::new(ShelfBridge::new(store.clone(), 3600));
            drops.set_observer(bridge.clone());

            let prompts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let prompts_auth = Arc::clone(&prompts);
            let t0 = Instant::now();
            static CLOCK_OFFSET_SECS: std::sync::atomic::AtomicU64 =
                std::sync::atomic::AtomicU64::new(0);
            CLOCK_OFFSET_SECS.store(0, Ordering::SeqCst);
            static BASE: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
            let _ = BASE.set(t0);
            let fake_io = SecretIo {
                clock: || {
                    *BASE.get().unwrap()
                        + Duration::from_secs(CLOCK_OFFSET_SECS.load(Ordering::SeqCst))
                },
                secret_text: |_| Ok(()),
                files: |_| Ok(()),
                mixed: |_, _| Ok(()),
                open: |_| {},
                reveal: |_| {},
            };
            let api = AgentShelfApi::new(runtime, drops.clone(), bridge.clone()).with_fakes(
                Box::new(move |_| {
                    prompts_auth.fetch_add(1, Ordering::SeqCst);
                    Ok(true)
                }),
                fake_io,
            );

            let mut secret = NewItem::from_text(
                Lane::Clipboard,
                "sk-test-XXXX-locked-state-check",
                Origin::pc(None),
                now_secs(),
            );
            secret.secret_kind = Some(SecretKind::ApiKey);
            secret.secret_concealed = true;
            let key = store.insert(secret).unwrap().id;

            // Locked state: starring and categorizing work with 0 prompts, while delete & edit fail.
            assert!(!api.secret_unlocked(&key));
            assert!(api.secret_unlock_remaining(&key).is_none());
            api.set_favorite(&key, true).unwrap();
            api.add_category(&key, &CategoryId("vault".into())).unwrap();
            assert_eq!(prompts.load(Ordering::SeqCst), 0);
            assert!(
                api.delete(&key).is_err(),
                "locked secret must refuse delete"
            );
            assert!(
                api.update_secret(&key, "sk-test-new".into()).is_err(),
                "locked secret must refuse edit"
            );
            assert!(store.get(&key).is_some());

            // Unlock once -> backend timer starts; reveal, copy, edit, and delete all succeed with 0 extra prompts.
            api.unlock_secrets(std::slice::from_ref(&key)).unwrap();
            assert_eq!(prompts.load(Ordering::SeqCst), 1);
            assert!(api.secret_unlocked(&key));
            assert!(api.has_unlocked_secrets());
            let rem0 = api.secret_unlock_remaining(&key).unwrap();
            assert!(rem0 <= Duration::from_secs(60) && rem0 >= Duration::from_secs(59));

            CLOCK_OFFSET_SECS.store(25, Ordering::SeqCst);
            assert_eq!(
                api.reveal_secret(&key).unwrap(),
                "sk-test-XXXX-locked-state-check"
            );
            api.copy_to_clipboard(&key).unwrap();
            assert_eq!(
                prompts.load(Ordering::SeqCst),
                1,
                "already unlocked: 0 extra prompts"
            );
            let rem25 = api.secret_unlock_remaining(&key).unwrap();
            assert!(
                rem25 <= Duration::from_secs(36),
                "re-accessing must never reset backend 60s timer (got {rem25:?})"
            );

            // Explicit lock immediately returns item to Locked state and blocks delete again.
            api.lock_secret(&key);
            assert!(!api.secret_unlocked(&key));
            assert!(api.delete(&key).is_err());

            // Unlock again -> unstar & delete succeeds.
            api.unlock_secrets(std::slice::from_ref(&key)).unwrap();
            assert_eq!(prompts.load(Ordering::SeqCst), 2);
            api.set_favorite(&key, false).unwrap();
            api.delete(&key).unwrap();
            assert!(store.get(&key).is_none());

            // External drop deletion reconciliation removes BOTH temporary and kept drops from shelf.db.
            let q_src = dir.path().join("q.png");
            let s_src = dir.path().join("s.png");
            std::fs::write(&q_src, b"temp-img").unwrap();
            std::fs::write(&s_src, b"kept-img").unwrap();
            let q_drop = drops
                .place(
                    &recv,
                    &q_src,
                    "q.png",
                    DropMode::Quick,
                    "direct",
                    None,
                    "q1",
                )
                .unwrap();
            let s_drop = drops
                .place(&recv, &s_src, "s.png", DropMode::Save, "direct", None, "s1")
                .unwrap();
            let q_id = bridge.item_for_drop(&q_drop.id).unwrap().id;
            let s_id = bridge.item_for_drop(&s_drop.id).unwrap().id;
            std::fs::remove_file(&q_drop.path).unwrap();
            std::fs::remove_file(&s_drop.path).unwrap();
            api.reconcile_drops();
            assert!(
                store.get(&q_id).is_none(),
                "deleted temporary drop must vanish from shelf"
            );
            assert!(
                store.get(&s_id).is_none(),
                "deleted kept drop must vanish from shelf"
            );
        }
    }
}

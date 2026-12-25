//! Locked collections on this computer: who may open them, the unlock itself, and what leaves
//! them on purpose (docs/LOCKED_COLLECTIONS.md).

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use cloudwind_core::base64::{engine::general_purpose::STANDARD, Engine as _};
use cloudwind_shelf_core::{CollectionLock, Lane};

use super::*;
use crate::peer::Members;

/// How long another device gets to seal what it added before this one does it.
const STRAGGLER_WAIT: Duration = Duration::from_secs(60);
/// The one unlock that covers all locked collections, among the unlocks of single secrets.
const SESSION: &str = "locked collections";

/// What [`AgentShelfApi::tend_locked`] remembers between calls.
#[derive(Default)]
pub(crate) struct Tending {
    waiting: BTreeMap<ItemId, i64>,
    keys: Option<(u64, String)>,
    due: Option<Instant>,
}

impl Tending {
    pub(crate) fn wait(&self) -> Option<Duration> {
        Some(self.due?.saturating_duration_since(Instant::now()))
    }
}

fn not_open() -> ShelfError {
    ShelfError::InvalidInput("Unlock your locked collections first".into())
}

fn box_text(id: &str, public: &str) -> String {
    format!("slipstream-box-key/1\n{id}\n{public}")
}

/// Members with a key to receive the vault that they signed themselves, as id, name and key.
fn trusted(members: &Members, boxes: Vec<(String, String)>) -> Vec<(String, String, Vec<u8>)> {
    boxes
        .into_iter()
        .filter_map(|(id, value)| {
            let member = members.get(&id)?;
            let (public, signature) = value.split_once('.')?;
            let sound = member.live()
                && !members.set_aside(&id)
                && member.verify(box_text(&id, public).as_bytes(), signature);
            sound
                .then(|| STANDARD.decode(public).ok())
                .flatten()
                .map(|key| (id, member.name.v, key))
        })
        .collect()
}

impl AgentShelfApi {
    pub(super) fn is_locked_item(&self, id: &ItemId) -> bool {
        self.locked.is_locked(id)
    }

    /// Moving, changing and deleting something in a locked collection needs it open.
    pub(super) fn require_open(&self, id: &ItemId) -> Result<()> {
        if self.is_locked_item(id) && !self.locked.is_open() {
            return Err(not_open());
        }
        Ok(())
    }

    /// An item for the paste stack. One from a locked collection comes without its content.
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    pub(crate) fn stackable(&self, id: &ItemId) -> Option<Item> {
        self.bridge.store().get(id)
    }

    fn ask_to_unlock(&self, reason: &str) -> Result<()> {
        // Always asked, also where single secrets are set to open without it.
        self.secret_sessions
            .authorize(&[SESSION.into()], true, self.io.clock, || {
                (self.authenticator)(reason)
            })
    }

    /// Read one item of a locked collection: from the open ones, or after an unlock for it alone.
    fn read_locked(&self, id: &ItemId) -> Result<Item> {
        if !self.locked.is_open() {
            self.ask_to_unlock("Unlock your locked collections to use this item")?;
        }
        self.arm_unsealed_cleanup();
        self.locked.read_one(id, &self.unsealed_dir())
    }

    /// Like a protected item: our own history and the cloud clipboard don't keep it.
    pub(super) fn prepare_locked_copy(&self, id: &ItemId) -> Result<SecretClipboardWrite> {
        Ok(match self.read_locked(id)?.payload {
            Payload::PendingFile { .. } => return Err(file_not_here()),
            Payload::File { path, .. } => {
                let write = self.io.files;
                Box::new(move || write(&[path]).map_err(clipboard_error))
            }
            Payload::Text(text) | Payload::Url(text) | Payload::Hex(text) => {
                let text = Zeroizing::new(text);
                let write = self.io.secret_text;
                Box::new(move || write(&text).map_err(clipboard_error))
            }
        })
    }

    pub(super) fn open_locked_item(&self, id: &ItemId) -> Result<()> {
        match self.read_locked(id)?.payload {
            Payload::PendingFile { .. } => return Err(file_not_here()),
            Payload::File { path, .. } => (self.io.open)(&path.to_string_lossy()),
            Payload::Url(url) if detect_kind(&url) == Kind::Link => (self.io.open)(url.trim()),
            _ => {}
        }
        Ok(())
    }

    /// The readable text or file of a locked item, for a selection with other items.
    pub(super) fn locked_payload(&self, id: &ItemId) -> Result<Payload> {
        match self.read_locked(id)?.payload {
            Payload::PendingFile { .. } => Err(file_not_here()),
            payload => Ok(payload),
        }
    }

    /// The preview's copy of a file. It is kept until the collections close, so that stepping
    /// through a collection does not decrypt the same file again.
    pub(super) fn preview_copy(&self, mut item: Item) -> Item {
        if item.lane != Lane::Locked {
            return item;
        }
        let Payload::File { path, .. } = &mut item.payload else {
            return item;
        };
        let mut copies = self.locked_copies.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(copy) = copies.get(&item.id).filter(|copy| copy.is_file()) {
            *path = copy.clone();
        } else {
            self.arm_unsealed_cleanup();
            if let Ok(copy) = self.locked.file(&item.id, &self.unsealed_dir()) {
                if copy.starts_with(self.unsealed_dir()) {
                    copies.insert(item.id.clone(), copy.clone());
                }
                *path = copy;
            }
        }
        item
    }

    pub(super) fn close_locked(&self) {
        self.locked.close();
        self.secret_sessions.lock(&SESSION.into());
        let copies =
            std::mem::take(&mut *self.locked_copies.lock().unwrap_or_else(|e| e.into_inner()));
        if copies.is_empty() {
            return;
        }
        // Off the UI thread: a preview may just be letting go of its file, and wiping takes time.
        let _ = std::thread::Builder::new()
            .name("locked-cleanup".into())
            .stack_size(64 * 1024)
            .spawn(move || copies.into_values().for_each(|copy| remove_copy(&copy)));
    }

    pub(super) fn lock_state(&self, id: &CategoryId) -> CollectionLock {
        let store = self.bridge.store();
        if !store.category_locked(id) {
            CollectionLock::None
        } else if self.locked.is_open() {
            CollectionLock::Open
        } else if store.vault_status().is_ok_and(|status| status.has_key) {
            CollectionLock::Closed
        } else {
            CollectionLock::NotAllowed
        }
    }

    pub(super) fn lock(&self, id: &CategoryId) -> Result<Option<String>> {
        let store = self.bridge.store();
        let status = store.vault_status()?;
        let mut code = None;
        if !status.has_key {
            // Asked once at the start, so that nobody locks what this computer can't unlock.
            self.ask_to_unlock("Confirm it's you to lock a collection")?;
            let members = self.runtime.peers.get().map(|peers| {
                trusted(&peers.members, store.vault_boxes().unwrap_or_default())
                    .into_iter()
                    .map(|(id, _, key)| (id, key))
                    .collect::<Vec<_>>()
            });
            code = store
                .vault_create(&members.unwrap_or_default())?
                .map(|code| code.to_string());
        }
        store.set_category_locked(id, true)?;
        self.settle_in_background(id);
        Ok(code)
    }

    /// Its items are hidden or shown at once; encrypting files can take a while. If the app
    /// quits meanwhile, [`Self::tend_locked`] goes on after the next start.
    fn settle_in_background(&self, id: &CategoryId) {
        let (store, id) = (self.bridge.store().clone(), id.clone());
        let work = self.runtime.begin_background_work();
        let _ = std::thread::Builder::new()
            .name("locked-settle".into())
            .spawn(move || {
                let _work = work;
                if let Err(err) = store.settle_collection(&id) {
                    eprintln!("warning: locked collection not settled: {err}");
                }
            });
    }

    pub(super) fn remove_lock(&self, id: &CategoryId) -> Result<()> {
        if !self.locked.is_open() {
            self.ask_to_unlock("Confirm it's you to remove this lock")?;
        }
        self.bridge.store().set_category_locked(id, false)?;
        self.settle_in_background(id);
        Ok(())
    }

    pub(super) fn open_all_locked(&self) -> Result<()> {
        if self.locked.is_open() {
            return Ok(());
        }
        self.ask_to_unlock("Unlock your locked collections")?;
        self.locked.open().map(|_| ())
    }

    fn waiting(&self) -> Vec<(String, String, Vec<u8>)> {
        let store = self.bridge.store();
        let (Some(peers), Ok(status)) = (self.runtime.peers.get(), store.vault_status()) else {
            return Vec::new();
        };
        trusted(&peers.members, status.waiting)
    }

    pub(super) fn waiting_devices(&self) -> Vec<(String, String)> {
        if !self.locked.is_open() {
            return Vec::new();
        }
        self.waiting()
            .into_iter()
            .map(|(id, name, _)| (id, name))
            .collect()
    }

    pub(super) fn allow(&self, ids: &[String]) -> Result<()> {
        if !self.locked.is_open() {
            return Err(not_open());
        }
        let members: Vec<_> = self
            .waiting()
            .into_iter()
            .filter(|(id, ..)| ids.contains(id))
            .map(|(id, _, key)| (id, key))
            .collect();
        self.bridge.store().vault_allow(&members)
    }

    pub(super) fn make_new_code(&self) -> Result<String> {
        self.ask_to_unlock("Confirm it's you to make a new recovery code")?;
        Ok(self.bridge.store().vault_new_code()?.to_string())
    }

    pub(super) fn recover(&self, code: &str) -> Result<bool> {
        let store = self.bridge.store();
        let me = self.runtime.peers.get().and_then(|peers| {
            let id = peers.members.own().id;
            trusted(&peers.members, store.vault_boxes().ok()?)
                .into_iter()
                .find(|(member, ..)| *member == id)
                .map(|(id, _, key)| (id, key))
        });
        store.vault_recover(code, me)
    }

    pub(super) fn delete_locked(&self, id: &CategoryId) -> Result<bool> {
        if !self.locked.is_open() {
            return Err(not_open());
        }
        self.bridge.store().delete_locked_category(id)
    }

    /// Take keys that arrived, and finish what other devices left. Called by the shelf's worker
    /// when the store changed or [`Tending::wait`] is over.
    pub(crate) fn tend_locked(&self, state: &mut Tending, changed: bool) {
        let now = Instant::now();
        if !changed && state.due.is_none_or(|due| now < due) {
            return;
        }
        let store = self.bridge.store();
        if !store.health().is_ok() {
            return;
        }
        if let Err(err) = self.take_keys(state) {
            eprintln!("warning: keys of locked collections not updated: {err}");
        }
        let wait = STRAGGLER_WAIT.as_millis() as i64;
        let wall = cloudwind_shelf_core::now_secs() as i64 * 1_000;
        let left = store
            .settle_stragglers(&mut state.waiting, wall, wait)
            .unwrap_or_else(|err| {
                eprintln!("warning: locked items not settled: {err}");
                1
            });
        state.due = (left > 0).then(|| now + STRAGGLER_WAIT + Duration::from_secs(1));
    }

    fn take_keys(&self, state: &mut Tending) -> Result<()> {
        let store = self.bridge.store();
        let Some(peers) = self.runtime.peers.get() else {
            return Ok(());
        };
        let seen = store.vault_version()?;
        if state.keys.as_ref() == Some(&seen) {
            return Ok(());
        }
        let me = peers.members.own().id;
        store.vault_join(&me, |text| {
            peers.members.sign_text(text).map_err(ShelfError::Other)
        })?;
        // This device itself needs nobody's permission to keep what it has.
        let own: Vec<_> = self
            .waiting()
            .into_iter()
            .filter(|(id, ..)| *id == me)
            .map(|(id, _, key)| (id, key))
            .collect();
        if !own.is_empty() {
            store.vault_allow(&own)?;
        }
        state.keys = Some(store.vault_version()?);
        Ok(())
    }
}

/// Wipe a readable copy made by the store, with the folder made for it.
fn remove_copy(copy: &Path) {
    for wait in [0, 200, 1_000] {
        std::thread::sleep(Duration::from_millis(wait));
        cloudwind_shelf_core::sqlite::shred_file(copy);
        let _ = std::fs::remove_file(copy);
        if !copy.exists() {
            break;
        }
    }
    if let Some(folder) = copy.parent() {
        let _ = std::fs::remove_dir(folder);
    }
}

pub(super) type Copies = std::collections::HashMap<ItemId, PathBuf>;

#[cfg(test)]
#[path = "locked_tests.rs"]
mod tests;

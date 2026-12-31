//! Send-to-PC ("Save to PC" + "Quick Send") storage, keep-in-place promotion, and auto-expiry.
//!
//! All received files live in one unified Received folder (default `<Downloads>/Slipstream`, or
//! any folder the user selects in Settings):
//!   - **Quick Send** (`DropMode::Quick`) sits directly in `<receive_dir>` and auto-deletes after
//!     the configured TTL unless kept.
//!   - **Save / Keep** (`DropMode::Save`) sits in the exact same `<receive_dir>` without expiring.
//!     Clicking Save/Keep simply removes the expiry timer in place — no duplicate copy or move.

use std::{
    collections::HashSet,
    fs::{self, File},
    io::{self, BufWriter, Read, Write},
    path::{Path, PathBuf},
    sync::{atomic::{AtomicBool, Ordering}, Arc, Condvar, Mutex, RwLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::{
    files::{export_file, recover_exports, move_file, random_id, safe_name, unique_path},
};

pub const DEFAULT_QUICK_TTL_SECS: u64 = 24 * 3600;
pub const MIN_QUICK_TTL_SECS: u64 = 300;
pub const MAX_QUICK_TTL_SECS: u64 = 30 * 86_400;
pub const DEFAULT_FOLDER_NAME: &str = "Slipstream";
const MAX_SAVED_HISTORY: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DropMode {
    Save,
    Quick,
}

impl DropMode {
    pub fn parse(s: Option<&str>) -> Option<Self> {
        match s.map(str::trim) {
            Some("save") => Some(Self::Save),
            Some("quick") => Some(Self::Quick),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Save => "save",
            Self::Quick => "quick",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DropItem {
    pub id: String,
    pub name: String,
    pub path: PathBuf,
    pub size: u64,
    pub sha256: String,
    pub mode: DropMode,
    /// Transfer source, including historical sources in existing manifests.
    pub source: String,
    pub received_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_at: Option<u64>,
    #[serde(default)]
    kept: Option<bool>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    favorite_keep: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    favorite_only_save: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    exported_to: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    delivery_key: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct PendingMove {
    #[serde(flatten)]
    entry: DropItem,
    #[serde(default)]
    move_source: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DropView {
    pub id: String,
    pub name: String,
    pub path: String,
    pub size: u64,
    pub mode: DropMode,
    pub source: String,
    pub received_at: u64,
    pub saved_at: Option<u64>,
    pub expires_at: Option<u64>,
    pub remaining_secs: Option<u64>,
    pub exported: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct DropsSnapshot {
    pub now: u64,
    pub receive_dir: String,
    pub temp_dir: String,
    pub quick_send_ttl_secs: u64,
    pub quick: Vec<DropView>,
    pub saved: Vec<DropView>,
}

/// Default received-files directory: `<Downloads>/Slipstream` across Windows, macOS, and Linux.
pub fn default_receive_dir() -> PathBuf {
    #[cfg(target_os = "linux")]
    {
        crate::xdg::default_receive_dir()
    }
    #[cfg(target_os = "macos")]
    {
        crate::macos_paths::default_receive_dir()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        if let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
            return PathBuf::from(home).join("Downloads").join(DEFAULT_FOLDER_NAME);
        }
        PathBuf::from(DEFAULT_FOLDER_NAME)
    }
}

/// Remove a file, retrying once after clearing a read-only attribute if removal is denied.
fn remove_file_forcing_writable(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
            if let Ok(meta) = fs::metadata(path) {
                let mut perms = meta.permissions();
                if perms.readonly() {
                    perms.set_readonly(false);
                    let _ = fs::set_permissions(path, perms);
                    return fs::remove_file(path);
                }
            }
            Err(err)
        }
        Err(err) => Err(err),
    }
}

/// Unified drop directory: temporary and kept drops both live directly in `receive_dir`.
pub fn temp_dir_for(receive_dir: &Path) -> PathBuf {
    receive_dir.to_path_buf()
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Only ever delete a tracked `DropMode::Quick` regular file (never symlinks, junctions, or dirs).
fn is_removable_regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file())
}

/// Notified after `DropStore` changes its index (SHELF_PLAN 4.3). The shelf bridge
/// (`shelf_bridge.rs`, `shelf` feature) implements this to mirror drops into `shelf.db`.
///
/// Calls happen **after** the store's lock is released and only after the change was applied, so
/// observers can read the index. Mutations and notifications are serialized; observers
/// must not mutate the DropStore during a callback.
pub trait DropObserver: Send + Sync {
    /// A new file was placed (Save or Quick).
    fn placed(&self, item: &DropItem);
    /// A Quick Send file was promoted to Save (new path and name, `mode == Save`).
    fn promoted(&self, item: &DropItem);
    fn exported(&self, _id: &str) {}
    /// An item left the index: deleted, expired, found missing on disk, or pruned from the
    /// saved history (the file itself may still exist in that last case).
    fn removed(&self, id: &str);
}

/// Changes collected while the items lock is held, delivered afterwards.
enum DropEvent {
    Placed(DropItem),
    Promoted(DropItem),
    Exported(String),
    Removed(String),
}

#[cfg(any(feature = "shelf", test))]
struct ExportSource<'a> {
    file: &'a mut File,
    cancelled: &'a AtomicBool,
}

#[cfg(any(feature = "shelf", test))]
impl Read for ExportSource<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err(io::Error::other("File export cancelled during shutdown"));
        }
        self.file.read(buffer)
    }
}

pub struct DropStore {
    manifest_path: PathBuf,
    items: Mutex<Vec<DropItem>>,
    mutation: Mutex<()>,
    observer: RwLock<Option<Arc<dyn DropObserver>>>,
    exporting: Mutex<HashSet<String>>,
    export_done: Condvar,
    export_cancelled: AtomicBool,
    export_journal: PathBuf,
}

impl DropStore {
    pub fn load(state_dir: &Path) -> Result<Self> {
        fs::create_dir_all(state_dir)?;
        let manifest_path = state_dir.join("drops.json");
        let mut items: Vec<DropItem> = read_json(&manifest_path)?.unwrap_or_default();
        let pending_path = manifest_path.with_extension("pending");
        Self::recover_move(&manifest_path, &pending_path, &mut items)?;
        let export_journal = state_dir.join("exports-in-progress");
        if let Err(err) = recover_exports(&export_journal) {
            eprintln!("warning: could not clean up an interrupted file export: {err:#}");
        }
        Ok(Self {
            manifest_path,
            items: Mutex::new(items),
            mutation: Mutex::new(()),
            observer: RwLock::new(None),
            exporting: Mutex::default(),
            export_done: Condvar::new(),
            export_cancelled: AtomicBool::new(false),
            export_journal,
        })
    }

    /// Install the observer notified on place / promote / delete / sweep (replaces any previous).
    #[allow(dead_code)] // used by shelf_bridge; WP-M wires it into daemon()
    pub fn set_observer(&self, observer: Arc<dyn DropObserver>) {
        *self.observer.write().unwrap_or_else(|e| e.into_inner()) = Some(observer);
    }

    /// Remove the observer.
    #[allow(dead_code)] // used by shelf_bridge; WP-M wires it into daemon()
    pub fn clear_observer(&self) {
        *self.observer.write().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// A copy of every tracked item (newest first), e.g. to reconcile the shelf index on startup.
    #[allow(dead_code)] // used by shelf_bridge; WP-M wires it into daemon()
    pub fn items(&self) -> Vec<DropItem> {
        self.items.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Deliver collected events. Must be called without holding the items lock.
    fn notify(&self, events: Vec<DropEvent>) {
        if events.is_empty() {
            return;
        }
        let Some(obs) = self
            .observer
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        else {
            return;
        };
        for ev in events {
            match ev {
                DropEvent::Placed(it) => obs.placed(&it),
                DropEvent::Promoted(it) => obs.promoted(&it),
                DropEvent::Exported(id) => obs.exported(&id),
                DropEvent::Removed(id) => obs.removed(&id),
            }
        }
    }

    fn persist(manifest_path: &Path, items: &[DropItem]) -> Result<()> {
        write_json(manifest_path, items)
    }

    fn recover_move(manifest: &Path, pending: &Path, items: &mut Vec<DropItem>) -> Result<bool> {
        let Some(PendingMove { entry, move_source }) = read_json(pending)? else {
            return Ok(false);
        };
        if entry.path.try_exists()? {
            if let Some(source) = move_source.filter(|source| *source != entry.path) {
                match fs::remove_file(source) {
                    Ok(()) => {}
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(err) => return Err(err.into()),
                }
            }
            let mut next = items.clone();
            Self::apply_move(&mut next, entry);
            Self::persist(manifest, &next)?;
            *items = next;
        } else {
            let staging = entry
                .path
                .with_file_name(format!(".cloudwind-incoming-{}.tmp", entry.id));
            if staging.try_exists()? {
                fs::remove_file(staging)?;
            }
        }
        fs::remove_file(pending)?;
        Ok(true)
    }

    #[cfg(feature = "shelf")]
    pub fn retry_pending_move(&self) -> Result<bool> {
        let _mutation = self.mutation.lock().unwrap_or_else(|e| e.into_inner());
        let mut items = self.items.lock().unwrap_or_else(|e| e.into_inner());
        Self::recover_move(
            &self.manifest_path,
            &self.manifest_path.with_extension("pending"),
            &mut items,
        )
    }

    fn require_no_pending(&self) -> Result<()> {
        if self.manifest_path.with_extension("pending").try_exists()? {
            bail!("a drop move needs recovery before further changes");
        }
        Ok(())
    }

    fn apply_move(items: &mut Vec<DropItem>, entry: DropItem) -> Vec<String> {
        items.retain(|item| item.id != entry.id);
        items.insert(0, entry);
        prune_saved_history(items)
    }

    fn commit_move(
        &self,
        items: &mut Vec<DropItem>,
        source: &Path,
        entry: &DropItem,
        modified: Option<u64>,
    ) -> Result<Vec<String>> {
        let pending_path = self.manifest_path.with_extension("pending");
        write_json(&pending_path, &PendingMove {
            entry: entry.clone(),
            move_source: Some(source.to_path_buf()),
        })?;
        if let Err(err) = move_file(source, &entry.path, &entry.id) {
            // Keep the intent if staging cleanup or the state read fails.
            if !entry.path.try_exists()? {
                Self::recover_move(&self.manifest_path, &pending_path, items)?;
            }
            return Err(err);
        }
        if let Some(t) = modified {
            if let Ok(f) = File::options().write(true).open(&entry.path) {
                let _ = f.set_modified(UNIX_EPOCH + Duration::from_secs(t));
            }
        }
        let mut next = items.clone();
        let pruned = Self::apply_move(&mut next, entry.clone());
        Self::persist(&self.manifest_path, &next)?;
        *items = next;
        if let Err(err) = fs::remove_file(&pending_path) {
            eprintln!("warning: could not clear committed drop move: {err}");
        }
        Ok(pruned)
    }

    /// Place a verified temporary file into `<receive_dir>` (Save) or `<receive_dir>/Temp` (Quick).
    pub fn place(
        &self,
        receive_dir: &Path,
        tmp: &Path,
        name: &str,
        mode: DropMode,
        source: &str,
        modified: Option<u64>,
        sha256: &str,
    ) -> Result<DropItem> {
        self.place_at(
            receive_dir,
            tmp,
            name,
            mode,
            source,
            modified,
            sha256,
            now_secs(),
        )
    }

    pub fn place_at(
        &self,
        receive_dir: &Path,
        tmp: &Path,
        name: &str,
        mode: DropMode,
        source: &str,
        modified: Option<u64>,
        sha256: &str,
        at: u64,
    ) -> Result<DropItem> {
        self.place_received(
            receive_dir, tmp, name, mode, source, modified, sha256, at, None,
        )
    }

    pub(crate) fn placed_delivery(&self, key: &str, now: u64, ttl: u64) -> Option<String> {
        self.items
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|entry| {
                entry.delivery_key.as_deref() == Some(key)
                    && now < entry.received_at.saturating_add(ttl)
            })
            .map(|entry| entry.id.clone())
    }

    pub(crate) fn place_received(
        &self,
        receive_dir: &Path,
        tmp: &Path,
        name: &str,
        mode: DropMode,
        source: &str,
        modified: Option<u64>,
        sha256: &str,
        at: u64,
        delivery_key: Option<String>,
    ) -> Result<DropItem> {
        let _mutation = self.mutation.lock().unwrap_or_else(|e| e.into_inner());
        let mut events = Vec::new();
        let r = self.place_locked(
            receive_dir,
            tmp,
            name,
            mode,
            source,
            modified,
            sha256,
            at,
            delivery_key,
            &mut events,
        );
        self.notify(events);
        r
    }

    #[allow(clippy::too_many_arguments)]
    fn place_locked(
        &self,
        receive_dir: &Path,
        tmp: &Path,
        name: &str,
        mode: DropMode,
        source: &str,
        modified: Option<u64>,
        sha256: &str,
        at: u64,
        delivery_key: Option<String>,
        events: &mut Vec<DropEvent>,
    ) -> Result<DropItem> {
        let mut items = self.items.lock().unwrap_or_else(|e| e.into_inner());
        self.require_no_pending()?;
        let target_dir = receive_dir.to_path_buf();
        fs::create_dir_all(&target_dir)?;

        let clean = safe_name(name);
        let dest = unique_path(&target_dir, &clean);
        let size = fs::metadata(tmp)?.len();
        let final_name = dest
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or(clean);

        let entry = DropItem {
            id: random_id(),
            name: final_name,
            path: dest,
            size,
            sha256: sha256.to_string(),
            mode,
            source: source.to_string(),
            received_at: at,
            saved_at: if mode == DropMode::Save {
                Some(at)
            } else {
                None
            },
            kept: Some(false),
            favorite_keep: false,
            favorite_only_save: false,
            exported_to: None,
            delivery_key,
        };
        cloudwind_core::origin::mark_received(tmp);
        let pruned = self.commit_move(&mut items, tmp, &entry, modified)?;
        events.push(DropEvent::Placed(entry.clone()));
        events.extend(pruned.into_iter().map(DropEvent::Removed));
        Ok(entry)
    }

    /// Promote a Quick Send file out of `Temp` into the permanent `receive_dir`.
    pub fn was_exported(&self, id: &str) -> bool {
        self.items.lock().unwrap_or_else(|e| e.into_inner()).iter()
            .any(|item| item.id == id && item.exported_to.is_some())
    }

    /// Serialize exports of the same source across desktop and Shelf callers.
    pub fn with_export<T, E>(
        &self, key: &str, export: impl FnOnce() -> std::result::Result<T, E>,
    ) -> std::result::Result<T, E>
    where
        E: From<io::Error>,
    {
        let active = self.exporting.lock().unwrap_or_else(|e| e.into_inner());
        let mut active = self.export_done.wait_while(active, |active| {
            active.contains(key) && !self.export_cancelled.load(Ordering::Acquire)
        })
            .unwrap_or_else(|e| e.into_inner());
        if self.export_cancelled.load(Ordering::Acquire) {
            return Err(io::Error::other("File export cancelled during shutdown").into());
        }
        active.insert(key.to_owned());
        drop(active);
        let result = export();
        self.exporting.lock().unwrap_or_else(|e| e.into_inner()).remove(key);
        self.export_done.notify_all();
        result
    }

    fn export_copy(
        &self, source: &mut File, dir: &Path, name: &str,
        copy: impl FnOnce(&mut File, &mut File) -> io::Result<()>,
    ) -> Result<PathBuf> {
        export_file(dir, name, &self.export_journal, |dest| copy(source, dest))
    }

    #[cfg(any(feature = "shelf", test))]
    pub fn copy_export_bytes(&self, source: &mut File, dest: &mut File) -> io::Result<()> {
        let mut source = ExportSource { file: source, cancelled: &self.export_cancelled };
        io::copy(&mut source, dest).map(|_| ())
    }

    #[cfg(feature = "shelf")]
    pub fn export_shelf_file(&self, source: &mut File, dir: &Path, name: &str) -> Result<PathBuf> {
        self.export_copy(source, dir, name, |from, to| self.copy_export_bytes(from, to))
    }

    /// Cancel open exports and let their temporary files be released before process exit.
    pub fn close_exports(&self) {
        let mut active = self.exporting.lock().unwrap_or_else(|e| e.into_inner());
        self.export_cancelled.store(true, Ordering::Release);
        self.export_done.notify_all();
        while !active.is_empty() {
            active = self.export_done.wait(active).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Keep a temporary drop permanently in the unified `receive_dir` (no duplicate copy).
    /// Legacy pre-upgrade drops that still live in `<receive_dir>/Temp` are moved into
    /// `receive_dir`; unified drops already in `receive_dir` are kept in place.
    pub fn export_quick(&self, id: &str, receive_dir: &Path, ttl_secs: u64) -> Result<PathBuf> {
        self.with_export(id, || {
            {
                let items = self.items.lock().unwrap_or_else(|e| e.into_inner());
                let item = items
                    .iter()
                    .find(|item| item.id == id)
                    .context("This file was moved or deleted")?;
                if item.mode == DropMode::Save {
                    if !item.path.try_exists()? {
                        bail!("This file was moved or deleted");
                    }
                    return Ok(item.path.clone());
                }
                if now_secs() >= item.received_at.saturating_add(ttl_secs) {
                    bail!("This file was moved or deleted");
                }
            }
            let promoted = self.promote(id, receive_dir)?;
            Ok(promoted.path)
        })
    }

    #[cfg(test)]
    fn export_quick_with(
        &self, id: &str, receive_dir: &Path, ttl_secs: u64,
        copy: impl FnOnce(&mut File, &mut File) -> io::Result<()>,
    ) -> Result<PathBuf> {
        self.with_export(id, || {
            let (source, name) = {
                let items = self.items.lock().unwrap_or_else(|e| e.into_inner());
                let item = items.iter().find(|item| item.id == id
                    && item.mode == DropMode::Quick
                    && now_secs() < item.received_at.saturating_add(ttl_secs))
                    .context("This file was moved or deleted")?;
                if let Some(path) = &item.exported_to {
                    return Ok(path.clone());
                }
                (item.path.clone(), item.name.clone())
            };
            // An open handle keeps the bytes available if the original expires mid-copy.
            let mut source = File::open(source)?;
            let path = self.export_copy(&mut source, receive_dir, &name, copy)?;
            let _mutation = self.mutation.lock().unwrap_or_else(|e| e.into_inner());
            let mut items = self.items.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(idx) = items.iter().position(|item| item.id == id) {
                let mut next = items.clone();
                next[idx].exported_to = Some(path.clone());
                if let Err(err) = Self::persist(&self.manifest_path, &next) {
                    let _ = fs::remove_file(&path);
                    return Err(err);
                }
                *items = next;
                drop(items);
                drop(_mutation);
                self.notify(vec![DropEvent::Exported(id.to_owned())]);
            }
            Ok(path)
        })
    }

    pub fn promote(&self, id: &str, receive_dir: &Path) -> Result<DropItem> {
        self.promote_at(id, receive_dir, now_secs())
    }

    pub fn promote_at(&self, id: &str, receive_dir: &Path, at: u64) -> Result<DropItem> {
        self.promote_with_reason(id, receive_dir, at, false)
    }

    #[cfg(feature = "shelf")]
    pub fn promote_for_favorite(&self, id: &str, receive_dir: &Path) -> Result<DropItem> {
        self.promote_with_reason(id, receive_dir, now_secs(), true)
    }

    fn promote_with_reason(
        &self,
        id: &str,
        receive_dir: &Path,
        at: u64,
        favorite: bool,
    ) -> Result<DropItem> {
        let _mutation = self.mutation.lock().unwrap_or_else(|e| e.into_inner());
        let mut events = Vec::new();
        let r = self.promote_locked(id, receive_dir, at, favorite, &mut events);
        self.notify(events);
        r
    }

    fn promote_locked(
        &self,
        id: &str,
        receive_dir: &Path,
        at: u64,
        favorite: bool,
        events: &mut Vec<DropEvent>,
    ) -> Result<DropItem> {
        let mut items = self.items.lock().unwrap_or_else(|e| e.into_inner());
        let idx = items
            .iter()
            .position(|it| it.id == id)
            .context("This file was moved or deleted")?;
        self.require_no_pending()?;
        let src = items[idx].path.clone();
        if !src.try_exists()? {
            let mut next = items.clone();
            next.remove(idx);
            Self::persist(&self.manifest_path, &next)?;
            *items = next;
            events.push(DropEvent::Removed(id.to_owned()));
            bail!("This file was moved or deleted");
        }
        if !src.is_file() {
            bail!("This is a folder, not a file");
        }
        if items[idx].mode == DropMode::Save {
            let mut next = items.clone();
            if favorite {
                next[idx].favorite_keep = true;
            } else {
                next[idx].kept = Some(true);
                next[idx].favorite_only_save = false;
            }
            if next[idx] != items[idx] {
                Self::persist(&self.manifest_path, &next)?;
                *items = next;
            }
            return Ok(items[idx].clone());
        }
        // Unified folder: if the file already sits in `receive_dir`, keep it in place (no copy/move).
        let already_in_place = src.parent() == Some(receive_dir);
        let mut promoted = items[idx].clone();
        promoted.mode = DropMode::Save;
        promoted.saved_at = Some(at);
        promoted.kept = Some(!favorite);
        promoted.favorite_keep = favorite;
        promoted.favorite_only_save = favorite;
        if already_in_place {
            promoted.exported_to = Some(src.clone());
            let mut next = items.clone();
            let pruned = Self::apply_move(&mut next, promoted.clone());
            Self::persist(&self.manifest_path, &next)?;
            *items = next;
            events.push(DropEvent::Promoted(promoted.clone()));
            events.push(DropEvent::Exported(promoted.id.clone()));
            events.extend(pruned.into_iter().map(DropEvent::Removed));
            return Ok(promoted);
        }
        fs::create_dir_all(receive_dir)?;
        let dest = unique_path(receive_dir, &safe_name(&items[idx].name));
        let final_name = dest
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| items[idx].name.clone());
        promoted.path = dest.clone();
        promoted.name = final_name;
        promoted.exported_to = Some(dest);

        let pruned = self.commit_move(&mut items, &src, &promoted, None)?;
        events.push(DropEvent::Promoted(promoted.clone()));
        events.push(DropEvent::Exported(promoted.id.clone()));
        events.extend(pruned.into_iter().map(DropEvent::Removed));
        Ok(promoted)
    }

    #[cfg(feature = "shelf")]
    #[cfg(test)]
    pub fn release_favorite(&self, id: &str) -> Result<()> {
        let _mutation = self.mutation.lock().unwrap_or_else(|e| e.into_inner());
        let mut items = self.items.lock().unwrap_or_else(|e| e.into_inner());
        self.require_no_pending()?;
        let Some(idx) = items.iter().position(|it| it.id == id && it.favorite_keep) else {
            return Ok(());
        };
        let mut next = items.clone();
        next[idx].favorite_keep = false;
        let pruned = prune_saved_history(&mut next);
        Self::persist(&self.manifest_path, &next)?;
        *items = next;
        drop(items);
        self.notify(pruned.into_iter().map(DropEvent::Removed).collect());
        Ok(())
    }

    #[cfg(feature = "shelf")]
    pub fn with_verified_items<T>(
        &self,
        reconcile: impl FnOnce(&[DropItem]) -> Result<T>,
    ) -> Result<T> {
        let _mutation = self.mutation.lock().unwrap_or_else(|e| e.into_inner());
        self.require_no_pending()?;
        reconcile(&self.items.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Immediately delete a Quick Send file from `Temp` and remove its tracking record.
    pub fn delete_quick(&self, id: &str) -> Result<bool> {
        let _mutation = self.mutation.lock().unwrap_or_else(|e| e.into_inner());
        let mut events = Vec::new();
        let r = self.delete_locked(id, false, &mut events);
        self.notify(events);
        r
    }

    /// Remove any drop from the Shelf, retaining the user's saved copy.
    #[cfg(feature = "shelf")]
    pub fn delete_from_shelf(&self, id: &str) -> Result<bool> {
        let _mutation = self.mutation.lock().unwrap_or_else(|e| e.into_inner());
        let mut events = Vec::new();
        let result = self.delete_locked(id, true, &mut events);
        self.notify(events);
        result
    }

    fn delete_locked(
        &self,
        id: &str,
        allow_saved: bool,
        events: &mut Vec<DropEvent>,
    ) -> Result<bool> {
        let mut items = self.items.lock().unwrap_or_else(|e| e.into_inner());
        self.require_no_pending()?;
        let Some(idx) = items.iter().position(|it| it.id == id) else {
            return Ok(false);
        };
        if !allow_saved && items[idx].mode != DropMode::Quick {
            bail!("Slipstream only deletes files it has not saved yet");
        }
        let path = items[idx].path.clone();
        if items[idx].mode == DropMode::Quick && is_removable_regular_file(&path) {
            remove_file_forcing_writable(&path)?;
        }
        let mut next = items.clone();
        next.remove(idx);
        Self::persist(&self.manifest_path, &next)?;
        *items = next;
        events.push(DropEvent::Removed(id.to_string()));
        Ok(true)
    }

    /// Look up the verified on-disk path for a tracked item (for Open / Show in Folder).
    pub fn existing_path(&self, id: &str) -> Result<PathBuf> {
        let _mutation = self.mutation.lock().unwrap_or_else(|e| e.into_inner());
        let mut events = Vec::new();
        let r = self.existing_path_locked(id, &mut events);
        self.notify(events);
        r
    }

    fn existing_path_locked(&self, id: &str, events: &mut Vec<DropEvent>) -> Result<PathBuf> {
        let mut items = self.items.lock().unwrap_or_else(|e| e.into_inner());
        let idx = items
            .iter()
            .position(|it| it.id == id)
            .context("This file was moved or deleted")?;
        let path = items[idx].path.clone();
        if !path.try_exists()? {
            self.require_no_pending()?;
            let mut next = items.clone();
            next.remove(idx);
            Self::persist(&self.manifest_path, &next)?;
            *items = next;
            events.push(DropEvent::Removed(id.to_string()));
            bail!("This file was moved or deleted");
        }
        Ok(path)
    }

    /// Reconcile tracked drop entries (both temporary and kept) against disk without touching
    /// any file or running expiry. Zero allocations when all tracked files still exist.
    /// Returns how many missing entries were removed.
    #[cfg_attr(not(feature = "shelf"), allow(dead_code))]
    pub fn prune_missing(&self) -> usize {
        // Fast path: check under items lock without allocating or acquiring mutation lock.
        {
            let items = self.items.lock().unwrap_or_else(|e| e.into_inner());
            if !items
                .iter()
                .any(|it| matches!(it.path.try_exists(), Ok(false)))
            {
                return 0;
            }
        }
        let _mutation = self.mutation.lock().unwrap_or_else(|e| e.into_inner());
        let mut removed: Vec<String> = Vec::new();
        {
            let mut items = self.items.lock().unwrap_or_else(|e| e.into_inner());
            if self.require_no_pending().is_err() {
                return 0;
            }
            let mut next = Vec::with_capacity(items.len());
            for it in items.iter() {
                if matches!(it.path.try_exists(), Ok(false)) {
                    removed.push(it.id.clone());
                } else {
                    next.push(it.clone());
                }
            }
            if !removed.is_empty() {
                if let Err(err) = Self::persist(&self.manifest_path, &next) {
                    eprintln!("warning: could not commit missing-file reconciliation: {err:#}");
                    return 0;
                }
                *items = next;
            }
        }
        let count = removed.len();
        self.notify(removed.into_iter().map(DropEvent::Removed).collect());
        count
    }

    /// Delete expired Quick Send files and reconcile externally deleted files (both temporary
    /// and kept) from disk. Never deletes `DropMode::Save` items or untracked user files.
    /// Returns the number of expired files deleted from disk.
    pub fn sweep_expired(&self, ttl_secs: u64, now: u64) -> usize {
        let _mutation = self.mutation.lock().unwrap_or_else(|e| e.into_inner());
        let mut removed: Vec<String> = Vec::new();
        let deleted = {
            let mut items = self.items.lock().unwrap_or_else(|e| e.into_inner());
            if self.require_no_pending().is_err() {
                return 0;
            }
            let mut deleted = 0usize;
            let mut next = items.clone();
            next.retain(|it| {
                if matches!(it.path.try_exists(), Ok(false)) {
                    removed.push(it.id.clone());
                    return false;
                }
                if it.mode == DropMode::Quick && now >= it.received_at.saturating_add(ttl_secs) {
                    if is_removable_regular_file(&it.path) {
                        match remove_file_forcing_writable(&it.path) {
                            Ok(()) => {
                                deleted += 1;
                                removed.push(it.id.clone());
                                return false;
                            }
                            Err(_) => {
                                // Keep entry so we retry next tick (e.g. file currently open in a viewer on Windows).
                                return true;
                            }
                        }
                    }
                    removed.push(it.id.clone());
                    return false;
                }
                true
            });

            if !removed.is_empty() {
                if let Err(err) = Self::persist(&self.manifest_path, &next) {
                    eprintln!("warning: could not commit received-file sweep: {err:#}");
                    return deleted;
                }
                *items = next;
            }
            deleted
        };
        self.notify(removed.into_iter().map(DropEvent::Removed).collect());
        deleted
    }

    /// Fast count of active Quick Send files. Avoids disk `stat()` calls on every `/api/status`
    /// poll unless at least one Quick Send item has actually reached its expiry timestamp.
    pub fn quick_count(&self, ttl_secs: u64) -> usize {
        let now = now_secs();
        let needs_sweep = {
            let items = self.items.lock().unwrap_or_else(|e| e.into_inner());
            items.iter().any(|it| {
                it.mode == DropMode::Quick && now >= it.received_at.saturating_add(ttl_secs)
            })
        };
        if needs_sweep {
            self.sweep_expired(ttl_secs, now);
        }
        let items = self.items.lock().unwrap_or_else(|e| e.into_inner());
        items.iter().filter(|it| it.mode == DropMode::Quick).count()
    }

    pub fn snapshot(&self, receive_dir: &Path, ttl_secs: u64) -> DropsSnapshot {
        self.snapshot_at(receive_dir, ttl_secs, now_secs())
    }

    pub fn snapshot_at(&self, receive_dir: &Path, ttl_secs: u64, now: u64) -> DropsSnapshot {
        self.sweep_expired(ttl_secs, now);
        let items = self.items.lock().unwrap_or_else(|e| e.into_inner());
        let mut quick = Vec::new();
        let mut saved = Vec::new();

        for it in items.iter() {
            match it.mode {
                DropMode::Quick => {
                    let expires_at = it.received_at.saturating_add(ttl_secs);
                    let remaining_secs = expires_at.saturating_sub(now);
                    quick.push(DropView {
                        id: it.id.clone(),
                        name: it.name.clone(),
                        path: it.path.display().to_string(),
                        size: it.size,
                        mode: it.mode,
                        source: it.source.clone(),
                        received_at: it.received_at,
                        saved_at: it.saved_at,
                        expires_at: Some(expires_at),
                        remaining_secs: Some(remaining_secs),
                        exported: it.exported_to.is_some(),
                    });
                }
                DropMode::Save => {
                    saved.push(DropView {
                        id: it.id.clone(),
                        name: it.name.clone(),
                        path: it.path.display().to_string(),
                        size: it.size,
                        mode: it.mode,
                        source: it.source.clone(),
                        received_at: it.received_at,
                        saved_at: it.saved_at,
                        expires_at: None,
                        remaining_secs: None,
                        exported: false,
                    });
                }
            }
        }

        DropsSnapshot {
            now,
            receive_dir: receive_dir.display().to_string(),
            temp_dir: temp_dir_for(receive_dir).display().to_string(),
            quick_send_ttl_secs: ttl_secs,
            quick,
            saved,
        }
    }
}

/// A missing index is an empty store. Preserve unreadable or malformed indexes in place
/// and fail closed so startup cannot reconcile the Shelf against an unverified index.
pub(crate) fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .with_context(|| format!("invalid drop index {}", path.display())),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err).with_context(|| format!("reading drop index {}", path.display())),
    }
}

fn write_json(path: &Path, value: &(impl Serialize + ?Sized)) -> Result<()> {
    // Always the same name: writes hold the lock of the items, and what a killed program left is
    // written over.
    let tmp = path.with_extension("tmp");
    let mut file = BufWriter::new(File::create(&tmp)?);
    let result = (|| {
        serde_json::to_writer_pretty(&mut file, value)?;
        file.flush()?;
        file.get_ref().sync_all()?;
        drop(file);
        fs::rename(&tmp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Drop saved entries beyond the history limit (the files stay on disk). Returns the pruned ids.
fn prune_saved_history(items: &mut Vec<DropItem>) -> Vec<String> {
    let mut saved_seen = 0usize;
    let mut pruned = Vec::new();
    items.retain(|it| {
        let kept = it.kept.unwrap_or(it.saved_at != Some(it.received_at));
        if it.mode == DropMode::Save && !kept && !it.favorite_keep {
            saved_seen += 1;
            let keep = saved_seen <= MAX_SAVED_HISTORY;
            if !keep {
                pruned.push(it.id.clone());
            }
            keep
        } else {
            true
        }
    });
    pruned
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_is_atomic_even_if_quick_send_expires_during_the_copy() {
        let scratch = tempfile::tempdir().unwrap();
        let store = DropStore::load(scratch.path()).unwrap();
        let recv = scratch.path().join("received");
        let export_dir = scratch.path().join("exported");
        fs::create_dir_all(&export_dir).unwrap();
        let source = scratch.path().join("source");
        fs::write(&source, b"transfer").unwrap();
        let item = store.place(&recv, &source, "video.mp4", DropMode::Quick, "direct", None, "").unwrap();
        fs::write(export_dir.join("video.mp4"), b"existing").unwrap();

        let output = store.export_quick_with(&item.id, &export_dir, 3600, |source, dest| {
            dest.write_all(b"prefix ")?;
            assert!(!export_dir.join("video (1).mp4").exists());
            assert_eq!(store.sweep_expired(3600, item.received_at + 3600), 1);
            assert!(!item.path.exists());
            io::copy(source, dest)?;
            Ok(())
        }).unwrap();
        assert_eq!(output, export_dir.join("video (1).mp4"));
        assert_eq!(fs::read(output).unwrap(), b"prefix transfer");
        assert_eq!(fs::read(export_dir.join("video.mp4")).unwrap(), b"existing");
        assert_eq!(fs::read_dir(&store.export_journal).unwrap().count(), 0);
    }

    #[test]
    fn startup_removes_staging_file_from_an_interrupted_export() {
        let scratch = tempfile::tempdir().unwrap();
        let journal = scratch.path().join("exports-in-progress");
        fs::create_dir_all(&journal).unwrap();
        let staging = scratch.path().join(".slipstream-export-interrupted");
        fs::write(&staging, b"partial").unwrap();
        fs::write(journal.join("interrupted"), serde_json::to_vec(&staging).unwrap()).unwrap();

        DropStore::load(scratch.path()).unwrap();
        assert!(!staging.exists());
        assert_eq!(fs::read_dir(journal).unwrap().count(), 0);
    }

    #[test]
    fn failed_export_cleans_up_and_can_be_retried() {
        let scratch = tempfile::tempdir().unwrap();
        let store = DropStore::load(scratch.path()).unwrap();
        let recv = scratch.path().join("received");
        let source = scratch.path().join("source");
        fs::write(&source, b"transfer").unwrap();
        let item = store.place(&recv, &source, "video.mp4", DropMode::Quick, "direct", None, "").unwrap();

        let failure = store.export_quick_with(&item.id, &recv, 3600, |_, dest| {
            dest.write_all(b"incomplete")?;
            Err(io::Error::other("disk full"))
        });
        assert!(failure.is_err());
        assert!(!store.was_exported(&item.id));
        assert_eq!(fs::read_dir(&recv).unwrap().count(), 1); // Temp only
        assert_eq!(fs::read_dir(&store.export_journal).unwrap().count(), 0);
        let saved = store.export_quick(&item.id, &recv, 3600).unwrap();
        assert_eq!(store.export_quick(&item.id, &recv, 3600).unwrap(), saved);
        assert_eq!(fs::read(saved).unwrap(), b"transfer");
    }


    fn write_tmp(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
        let p = dir.join(name);
        fs::write(&p, bytes).unwrap();
        p
    }

    #[test]
    fn malformed_manifest_is_preserved_and_load_fails() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = dir.path().join("drops.json");
        fs::write(&manifest, b"{truncated").unwrap();
        assert!(DropStore::load(dir.path()).is_err());
        assert_eq!(fs::read(&manifest).unwrap(), b"{truncated");
    }

    #[test]
    fn what_a_killed_program_was_writing_does_not_stay() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        let store = DropStore::load(&state).unwrap();
        fs::write(state.join("drops.tmp"), "[half of a longer list than the next one".repeat(99)).unwrap();
        let tmp = write_tmp(dir.path(), "part", b"payload");
        store.place(dir.path(), &tmp, "a.bin", DropMode::Save, "direct", None, "").unwrap();
        let names: Vec<_> = fs::read_dir(&state).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, ["drops.json"]);
        assert_eq!(DropStore::load(&state).unwrap().items().len(), 1);
    }

    #[test]
    fn promotion_recovers_after_manifest_commit_failure() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        let legacy_temp = dir.path().join("recv").join("Temp");
        let recv = dir.path().join("recv");
        let store = DropStore::load(&state).unwrap();
        let tmp = write_tmp(dir.path(), "part", b"payload");
        // Place into a separate legacy Temp folder so promote exercises cross-dir `commit_move`.
        let item = store.place_at(&legacy_temp, &tmp, "keep.bin", DropMode::Quick, "direct",
            None, "", 10).unwrap();
        let manifest = state.join("drops.json");
        let backup = state.join("backup.json");
        fs::rename(&manifest, &backup).unwrap();
        fs::create_dir(&manifest).unwrap();
        let observer = Arc::new(Recorder(Mutex::new(Vec::new())));
        store.set_observer(observer.clone());
        assert!(store.promote_at(&item.id, &recv, 20).is_err());
        assert!(observer.0.lock().unwrap().is_empty());
        assert_eq!(store.items(), vec![item.clone()]);
        fs::remove_dir(&manifest).unwrap();
        fs::rename(&backup, &manifest).unwrap();

        let recovered = DropStore::load(&state).unwrap();
        let saved = &recovered.items()[0];
        assert_eq!(saved.id, item.id);
        assert_eq!(saved.mode, DropMode::Save);
        assert_eq!(saved.kept, Some(true));
        assert_eq!(fs::read(&saved.path).unwrap(), b"payload");
        assert!(!state.join("drops.pending").exists());
    }

    #[test]
    fn restart_removes_source_left_after_cross_volume_publish() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        let legacy_temp = dir.path().join("recv").join("Temp");
        let recv = dir.path().join("recv");
        let store = DropStore::load(&state).unwrap();
        let incoming = write_tmp(dir.path(), "source", b"payload");
        let mut saved = store.place_at(&legacy_temp, &incoming, "file.bin", DropMode::Quick,
            "direct", None, "", 10).unwrap();
        let temp_path = saved.path.clone();
        // Crash after the destination was published but before the original was unlinked.
        saved.path = recv.join("file.bin");
        saved.mode = DropMode::Save;
        fs::copy(&temp_path, &saved.path).unwrap();
        let mut journal = serde_json::to_value(&saved).unwrap();
        journal["move_source"] = serde_json::to_value(&temp_path).unwrap();
        write_json(&state.join("drops.pending"), &journal).unwrap();

        let recovered = DropStore::load(&state).unwrap();
        assert_eq!(recovered.items(), vec![saved.clone()]);
        assert_eq!(fs::read(saved.path).unwrap(), b"payload");
        assert!(!temp_path.exists());
    }

    #[cfg(feature = "shelf")]
    #[test]
    fn kept_mirrors_survive_activity_pruning_and_unstar_releases_only_favorite_keep() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        let recv = dir.path().join("recv");
        let store = DropStore::load(&state).unwrap();
        let place = |name: &str| {
            let tmp = write_tmp(dir.path(), "part", name.as_bytes());
            store
                .place_at(
                    &recv,
                    &tmp,
                    name,
                    DropMode::Quick,
                    "direct",
                    None,
                    "",
                    10,
                )
                .unwrap()
        };
        let explicit = store.promote_at(&place("explicit").id, &recv, 10).unwrap();
        let starred = store
            .promote_for_favorite(&place("starred").id, &recv)
            .unwrap();
        {
            let mut items = store.items.lock().unwrap();
            let mut ordinary = explicit.clone();
            ordinary.kept = Some(false);
            for i in 0..=MAX_SAVED_HISTORY {
                ordinary.id = format!("ordinary-{i}");
                items.insert(0, ordinary.clone());
            }
            let pruned = prune_saved_history(&mut items);
            assert_eq!(pruned, ["ordinary-0"]);
            assert!(items.iter().any(|item| item.id == explicit.id));
            assert!(items.iter().any(|item| item.id == starred.id));
        }
        store.release_favorite(&starred.id).unwrap();
        assert!(!store.items().iter().any(|item| item.id == starred.id));
        assert!(store.items().iter().any(|item| item.id == explicit.id));
        assert!(starred.path.is_file());
    }

    #[test]
    fn places_save_and_quick_in_same_unified_folder() {
        let d = tempfile::tempdir().unwrap();
        let recv = d.path().join("Slipstream");
        let store = DropStore::load(&d.path().join("state")).unwrap();

        let t1 = write_tmp(d.path(), "t1", b"permanent doc");
        let saved = store
            .place_at(&recv, &t1, "report.pdf", DropMode::Save, "direct", Some(1_700_000_000), "aa", 1000)
            .unwrap();
        assert_eq!(saved.path, recv.join("report.pdf"));
        assert_eq!(fs::read(&saved.path).unwrap(), b"permanent doc");

        let t2 = write_tmp(d.path(), "t2", b"quick pic");
        let quick = store
            .place_at(&recv, &t2, "receipt.jpg", DropMode::Quick, "cloud", None, "bb", 1010)
            .unwrap();
        assert_eq!(quick.path, recv.join("receipt.jpg"));
        assert!(!recv.join("Temp").exists(), "unified folder must not create Temp subdir");
        assert_eq!(fs::read(&quick.path).unwrap(), b"quick pic");

        // Reloading persists both.
        let reloaded = DropStore::load(&d.path().join("state")).unwrap();
        let snap = reloaded.snapshot_at(&recv, 3600, 1100);
        assert_eq!(snap.quick.len(), 1);
        assert_eq!(snap.saved.len(), 1);
        assert_eq!(snap.quick[0].expires_at, Some(1010 + 3600));
        assert_eq!(snap.quick[0].remaining_secs, Some(1010 + 3600 - 1100));
    }

    #[test]
    fn promote_keeps_unified_file_in_place_without_duplicating() {
        let d = tempfile::tempdir().unwrap();
        let recv = d.path().join("Slipstream");
        let store = DropStore::load(&d.path().join("state")).unwrap();

        // Pre-existing file with same name in folder triggers collision-safe rename on place.
        fs::create_dir_all(&recv).unwrap();
        fs::write(recv.join("notes.txt"), b"older").unwrap();

        let tmp = write_tmp(d.path(), "t", b"new notes");
        let quick = store
            .place_at(&recv, &tmp, "notes.txt", DropMode::Quick, "direct", None, "cc", 2000)
            .unwrap();
        assert_eq!(quick.path, recv.join("notes (1).txt"));
        // A newer saved file arrives after the quick send.
        let tmp_newer = write_tmp(d.path(), "tnew", b"newer saved");
        store
            .place_at(&recv, &tmp_newer, "other.pdf", DropMode::Save, "direct", None, "c2", 2200)
            .unwrap();

        let promoted = store.promote_at(&quick.id, &recv, 2500).unwrap();
        assert_eq!(promoted.mode, DropMode::Save);
        // Kept in place: same path, no duplicate file created.
        assert_eq!(promoted.path, quick.path);
        assert!(!recv.join("notes (2).txt").exists());
        assert_eq!(fs::read(&promoted.path).unwrap(), b"new notes");

        // Newly promoted file appears first in Saved.
        let snap = store.snapshot_at(&recv, 3600, 2600);
        assert_eq!(snap.saved[0].id, promoted.id);

        // Sweeping far in the future never touches the promoted file.
        assert_eq!(store.sweep_expired(3600, 999_999), 0);
        assert!(promoted.path.exists());
    }

    #[test]
    fn sweep_deletes_only_expired_tracked_quick_files_and_leaves_manual_and_saved_intact() {
        let d = tempfile::tempdir().unwrap();
        let recv = d.path().join("Slipstream");
        let store = DropStore::load(&d.path().join("state")).unwrap();

        let t1 = write_tmp(d.path(), "t1", b"expires soon");
        let q1 = store
            .place_at(&recv, &t1, "a.png", DropMode::Quick, "direct", None, "d1", 1000)
            .unwrap();

        let t2 = write_tmp(d.path(), "t2", b"newer");
        let q2 = store
            .place_at(&recv, &t2, "b.png", DropMode::Quick, "direct", None, "d2", 5000)
            .unwrap();

        // Manual file placed by the user directly in the unified folder must NEVER be auto-deleted.
        let manual = recv.join("my-manual-file.txt");
        fs::write(&manual, b"keep me").unwrap();

        // At t=4000 with 12h TTL (43200s): nothing expires.
        assert_eq!(store.sweep_expired(12 * 3600, 4000), 0);
        assert!(q1.path.exists() && q2.path.exists());

        // User shortens TTL to 1h (3600s): at t=5000, q1 (received 1000 -> expires 4600) is deleted, q2 stays.
        assert_eq!(store.sweep_expired(3600, 5000), 1);
        assert!(!q1.path.exists());
        assert!(q2.path.exists());
        assert!(manual.exists(), "untracked manual file in unified folder must remain untouched");
    }

    #[test]
    fn prune_missing_removes_externally_deleted_quick_and_saved_drops_and_notifies_observer() {
        let d = tempfile::tempdir().unwrap();
        let recv = d.path().join("Slipstream");
        let store = DropStore::load(&d.path().join("state")).unwrap();
        let obs = Arc::new(Recorder::default());
        store.set_observer(obs.clone());

        let q = store
            .place_at(&recv, &write_tmp(d.path(), "q", b"q"), "temp.png", DropMode::Quick, "direct", None, "1", 1000)
            .unwrap();
        let s = store
            .place_at(&recv, &write_tmp(d.path(), "s", b"s"), "kept.png", DropMode::Save, "direct", None, "2", 1000)
            .unwrap();
        let stay = store
            .place_at(&recv, &write_tmp(d.path(), "k", b"k"), "stay.png", DropMode::Save, "direct", None, "3", 1000)
            .unwrap();
        obs.take();

        // Nothing deleted yet -> zero work, zero events.
        assert_eq!(store.prune_missing(), 0);
        assert!(obs.take().is_empty());

        // User deletes BOTH a temporary image and a kept image directly from File Explorer.
        fs::remove_file(&q.path).unwrap();
        fs::remove_file(&s.path).unwrap();

        assert_eq!(store.prune_missing(), 2);
        let events = obs.take();
        assert!(events.contains(&format!("removed {}", q.id)));
        assert!(events.contains(&format!("removed {}", s.id)));
        assert_eq!(store.items().len(), 1);
        assert_eq!(store.items()[0].id, stay.id);
    }

    #[test]
    fn delete_quick_removes_temp_file_but_refuses_saved_file() {
        let d = tempfile::tempdir().unwrap();
        let recv = d.path().join("Cloudwind");
        let store = DropStore::load(&d.path().join("state")).unwrap();

        let tq = write_tmp(d.path(), "tq", b"temp");
        let q = store
            .place_at(&recv, &tq, "tmp.pdf", DropMode::Quick, "direct", None, "e1", 1000)
            .unwrap();
        let ts = write_tmp(d.path(), "ts", b"perm");
        let s = store
            .place_at(&recv, &ts, "perm.pdf", DropMode::Save, "direct", None, "e2", 1000)
            .unwrap();

        assert!(store.delete_quick(&q.id).unwrap());
        assert!(!q.path.exists());
        assert!(store.delete_quick(&s.id).is_err());
        assert!(s.path.exists());
    }

    #[derive(Default)]
    struct Recorder(Mutex<Vec<String>>);

    impl DropObserver for Recorder {
        fn placed(&self, item: &DropItem) {
            self.0.lock().unwrap().push(format!("placed {} {}", item.name, item.mode.as_str()));
        }
        fn promoted(&self, item: &DropItem) {
            self.0.lock().unwrap().push(format!("promoted {} {}", item.name, item.mode.as_str()));
        }
        fn removed(&self, id: &str) {
            self.0.lock().unwrap().push(format!("removed {id}"));
        }
    }

    impl Recorder {
        fn take(&self) -> Vec<String> {
            std::mem::take(&mut *self.0.lock().unwrap())
        }
    }

    #[test]
    fn observer_sees_place_promote_delete_sweep_and_prune() {
        let d = tempfile::tempdir().unwrap();
        let recv = d.path().join("Cloudwind");
        let store = DropStore::load(&d.path().join("state")).unwrap();
        let rec = Arc::new(Recorder::default());
        store.set_observer(rec.clone());

        let q = store
            .place_at(&recv, &write_tmp(d.path(), "a", b"a"), "a.png", DropMode::Quick, "direct", None, "s1", 1000)
            .unwrap();
        assert_eq!(rec.take(), ["placed a.png quick"]);

        let p = store.promote_at(&q.id, &recv, 1100).unwrap();
        assert_eq!(rec.take(), ["promoted a.png save"]);
        store.promote_at(&p.id, &recv, 1200).unwrap(); // already saved: no event
        assert!(rec.take().is_empty());

        let q2 = store
            .place_at(&recv, &write_tmp(d.path(), "b", b"b"), "b.png", DropMode::Quick, "direct", None, "s2", 1000)
            .unwrap();
        let q3 = store
            .place_at(&recv, &write_tmp(d.path(), "c", b"c"), "c.png", DropMode::Quick, "direct", None, "s3", 5000)
            .unwrap();
        rec.take();
        assert!(store.delete_quick(&q2.id).unwrap());
        assert!(!store.delete_quick(&q2.id).unwrap());
        assert_eq!(rec.take(), [format!("removed {}", q2.id)]);

        // Expiry and a file that vanished from disk both notify.
        fs::remove_file(&p.path).unwrap();
        assert_eq!(store.sweep_expired(3600, 9000), 1);
        let mut got = rec.take();
        got.sort();
        let mut want = vec![format!("removed {}", p.id), format!("removed {}", q3.id)];
        want.sort();
        assert_eq!(got, want);
        assert_eq!(store.sweep_expired(3600, 9000), 0);
        assert!(rec.take().is_empty());

        // Missing file found by existing_path / promote.
        let q4 = store
            .place_at(&recv, &write_tmp(d.path(), "d", b"d"), "d.png", DropMode::Quick, "direct", None, "s4", 9000)
            .unwrap();
        fs::remove_file(&q4.path).unwrap();
        assert!(store.promote_at(&q4.id, &recv, 9001).is_err());
        let q5 = store
            .place_at(&recv, &write_tmp(d.path(), "e", b"e"), "e.png", DropMode::Save, "direct", None, "s5", 9000)
            .unwrap();
        fs::remove_file(&q5.path).unwrap();
        assert!(store.existing_path(&q5.id).is_err());
        assert_eq!(
            rec.take(),
            [
                "placed d.png quick".to_string(),
                format!("removed {}", q4.id),
                "placed e.png save".to_string(),
                format!("removed {}", q5.id),
            ]
        );

        // Saved-history pruning notifies for the entry that falls off (its file stays).
        let first = store
            .place_at(&recv, &write_tmp(d.path(), "s0", b"0"), "s0.txt", DropMode::Save, "direct", None, "h0", 10_000)
            .unwrap();
        for i in 1..MAX_SAVED_HISTORY {
            let t = write_tmp(d.path(), &format!("s{i}"), b"x");
            store
                .place_at(&recv, &t, &format!("s{i}.txt"), DropMode::Save, "direct", None, "h", 10_000 + i as u64)
                .unwrap();
        }
        rec.take();
        store
            .place_at(&recv, &write_tmp(d.path(), "last", b"x"), "last.txt", DropMode::Save, "direct", None, "h", 20_000)
            .unwrap();
        assert_eq!(rec.take(), ["placed last.txt save".to_string(), format!("removed {}", first.id)]);
        assert!(first.path.exists());

        store.clear_observer();
        store
            .place_at(&recv, &write_tmp(d.path(), "z", b"z"), "z.png", DropMode::Quick, "direct", None, "z", 1)
            .unwrap();
        assert!(rec.take().is_empty());
        assert!(store.items().iter().any(|it| it.name == "z.png"));
    }
}

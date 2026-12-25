//! "Protect", "Unprotect" and secret value edits for [`SqliteStore`] (see [`crate::protected`]).
//!
//! A protected item is sealed like what is in a locked collection ([`super::locked`]), so that it
//! syncs and every device of the person can open it, but it stays where it is. No plaintext
//! remains in `items` (text, file and link columns, `search_body`, `dedupe_key`), `item_formats`
//! or the FTS index. The write runs with `secure_delete` on, the FTS index is merged
//! (`optimize`) so old segments holding trigrams are freed, and the WAL is truncated, so freed
//! pages are zeroed rather than left on disk.
//!
//! The original copy of a file is overwritten with zeros and deleted **only** when it is inside
//! Slipstream's shelf folder and no other item references it; files elsewhere (the user's own
//! files) are never touched. Thumbnails and link preview images owned by the shelf are shredded
//! the same way.
//!
//! Before secrets synced they were sealed by the system alone: the payload in `item_secrets`, a
//! file as `<shelf>/sealed/<hash(id)>.cws`. Such items are still read, and sealed again in the
//! shared form by [`SqliteStore::settle_stragglers`] or their first use.

use std::{
    fs,
    io::{self, BufReader, BufWriter, Write},
    path::{Path, PathBuf},
};

use rusqlite::{Connection, OptionalExtension};
use sha2::{Digest, Sha256};
use zeroize::Zeroize;

use super::{
    clean_file_name, locked::elsewhere, query_one, remove_blob, DbResult, SqliteStore,
};
use crate::{
    error::{Result, ShelfError},
    model::{Item, ItemId, Lane, Payload},
    protected::{ProtectedPayload, ProtectedType},
};

/// Folder (inside the shelf folder) holding sealed blobs of protected files.
pub const SEALED_DIR_NAME: &str = "sealed";
const SEALED_EXT: &str = "cws";
const SHRED_CHUNK: usize = 64 * 1024;

fn crypto_err(err: cloudwind_core::Error) -> ShelfError {
    match err {
        cloudwind_core::Error::Io(io) => ShelfError::from(io),
        other => ShelfError::Other(anyhow::anyhow!("protected file: {other}")),
    }
}

/// Overwrite a file's bytes with zeros (best effort) before it is deleted.
pub fn shred_file(path: &Path) {
    let Ok(len) = fs::metadata(path).map(|m| m.len()) else {
        return;
    };
    let Ok(mut file) = fs::OpenOptions::new().write(true).open(path) else {
        return;
    };
    let zeros = vec![0u8; SHRED_CHUNK.min(len as usize).max(1)];
    let mut left = len;
    while left > 0 {
        let n = (left as usize).min(zeros.len());
        if file.write_all(&zeros[..n]).is_err() {
            return;
        }
        left -= n as u64;
    }
    let _ = file.sync_all();
}

impl SqliteStore {
    /// Where sealed blobs of protected files live (`<shelf>/sealed/`).
    pub fn sealed_dir(&self) -> PathBuf {
        self.shelf_dir.join(SEALED_DIR_NAME)
    }

    fn sealed_blob_name(id: &ItemId) -> String {
        let digest = Sha256::digest(id.0.as_bytes());
        let hex: String = digest[..16].iter().map(|b| format!("{b:02x}")).collect();
        format!("{hex}.{SEALED_EXT}")
    }

    /// The sealed blob of a protected file (exists only for `SecretKind::ProtectedFile`).
    pub fn sealed_blob_path(&self, id: &ItemId) -> PathBuf {
        self.sealed_dir().join(Self::sealed_blob_name(id))
    }

    /// Remove a deleted item's sealed blob, if any (ciphertext only: no shredding needed).
    pub(super) fn remove_sealed_blob(&self, id: &ItemId) {
        let _ = fs::remove_file(self.sealed_blob_path(id));
    }

    /// Delete sealed blobs (and stale `.part` files) that no protected item references.
    pub(super) fn collect_orphan_sealed(&self) -> Result<()> {
        let dir = self.sealed_dir();
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(err.into()),
        };
        let live: std::collections::HashSet<String> = {
            let conn = self.lock();
            let mut stmt = conn
                .prepare("SELECT id FROM items WHERE secret_kind = 'protected_file' AND sealed = 0")
                .db()?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))
                .db()?
                .filter_map(|r| r.ok())
                .map(|id| Self::sealed_blob_name(&ItemId(id)))
                .collect();
            rows
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !live.contains(&name) {
                let _ = fs::remove_file(entry.path());
            }
        }
        Ok(())
    }

    pub(super) fn read_sealed_row(&self, id: &ItemId) -> Result<Option<Vec<u8>>> {
        let conn = self.lock();
        let row: Option<(Vec<u8>, bool)> = conn
            .query_row(
                "SELECT s.sealed, i.secret_concealed
                 FROM item_secrets s
                 JOIN items i ON i.id = s.item_id
                 WHERE s.item_id = ?1",
                [&id.0],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .db()?;
        Ok(row
            .filter(|(_, concealed)| *concealed)
            .map(|(sealed, _)| sealed))
    }

    /// Decrypt a concealed item's sealed payload (never cached; zeroized on drop).
    pub fn unseal_protected_payload(&self, id: &ItemId) -> Result<Option<ProtectedPayload>> {
        let Some(sealed) = self.read_sealed_row(id)? else {
            return self.open_secret(id);
        };
        let sealer = self.current_sealer()?;
        ProtectedPayload::decode(sealer.unseal(&sealed)?).map(Some)
    }

    /// Shred and delete owned plaintext copies no other item references.
    pub(super) fn shred_owned_paths(&self, conn: &Connection, paths: &[PathBuf]) {
        for p in paths {
            let Some(s) = p.to_str() else { continue };
            let still_used = conn
                .query_row(
                    "SELECT 1 FROM items WHERE file_path = ?1 OR thumb = ?1 OR link_image = ?1
                        OR link_favicon = ?1 LIMIT 1",
                    [s],
                    |_| Ok(()),
                )
                .optional()
                .map(|o| o.is_some())
                .unwrap_or(true);
            if !still_used {
                if let Some(canon) = self.owned_file(p) {
                    shred_file(&canon);
                    remove_blob(&canon);
                }
            }
        }
    }

    /// Seal `env` and write the row under `secure_delete`, then merge the FTS index and
    /// truncate the WAL so freed pages holding plaintext are zeroed.
    pub(super) fn with_secure_delete<T>(
        &self,
        write: impl FnOnce(&mut Connection) -> Result<T>,
    ) -> Result<(T, super::MutexGuard<'_, Connection>)> {
        let mut conn = self.lock();
        conn.pragma_update(None, "secure_delete", true).db()?;
        let res = write(&mut *conn);
        self.forget_freed(&conn, res.is_ok());
        res.map(|v| (v, conn))
    }

    /// After a write with `secure_delete`: leave nothing readable in freed pages and the log.
    pub(super) fn forget_freed(&self, conn: &Connection, written: bool) {
        if written && self.fts {
            let _ = conn.execute_batch("INSERT INTO items_fts(items_fts) VALUES('optimize');");
        }
        let _ = conn.pragma_update(None, "secure_delete", false);
        let _ = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
    }

    /// See [`crate::ItemStore::protect_item`].
    pub fn protect_existing_item(&self, id: &ItemId) -> Result<Item> {
        let res = (|| -> Result<Item> {
            let (item, external): (Item, Option<String>) = {
                let conn = self.lock();
                let item = query_one(&conn, "WHERE id = ?1", &[&id.0])?
                    .ok_or_else(|| ShelfError::ItemNotFound(id.0.clone()))?;
                let external = conn
                    .query_row(
                        "SELECT external_id FROM items WHERE id = ?1",
                        [&id.0],
                        |r| r.get(0),
                    )
                    .db()?;
                (item, external)
            };
            if item.secret_concealed {
                return Err(ShelfError::InvalidInput("This item is already protected".into()));
            }
            if item.lane == Lane::Locked {
                return Err(ShelfError::InvalidInput(
                    "Everything in a locked collection is protected already".into(),
                ));
            }
            if external.as_deref().is_some_and(|e| e.starts_with("drop:"))
                || (item.lane == Lane::QuickSend && item.expires_at.is_some())
            {
                return Err(ShelfError::InvalidInput(
                    "Save this Quick Send item to your shelf before protecting it".into(),
                ));
            }
            match &item.payload {
                Payload::PendingFile { .. } => return Err(elsewhere()),
                Payload::File { path, .. } if !path.is_file() => {
                    return Err(ShelfError::InvalidInput("The file is unavailable".into()));
                }
                _ => {}
            }
            if !self.seal_in_place(id)? {
                return Err(ShelfError::InvalidInput(
                    "This item just changed. Try again.".into(),
                ));
            }
            self.secret_item(id)
        })();
        self.observe(res, true)
    }

    /// See [`crate::ItemStore::unprotect_item`].
    pub fn unprotect_existing_item(&self, id: &ItemId) -> Result<Item> {
        let res = (|| -> Result<Item> {
            self.share_secret(id)?;
            if !self.secret_item(id)?.secret_concealed {
                return Err(ShelfError::ItemNotFound(id.0.clone()));
            }
            if !self.unseal_item(id, None)? {
                return Err(elsewhere());
            }
            self.secret_item(id)
        })();
        self.observe(res, true)
    }

    fn secret_item(&self, id: &ItemId) -> Result<Item> {
        query_one(&self.lock(), "WHERE id = ?1", &[&id.0])?
            .ok_or_else(|| ShelfError::ItemNotFound(id.0.clone()))
    }

    /// Seal a secret from before they synced in the shared form, if it is one.
    fn share_secret(&self, id: &ItemId) -> Result<()> {
        if self.read_sealed_row(id)?.is_some() {
            self.settle_item(id)?;
        }
        Ok(())
    }

    /// See [`crate::ItemStore::update_secret_value`].
    pub fn update_concealed_value(&self, id: &ItemId, value: String) -> Result<Item> {
        let mut value = value;
        let res = (|| -> Result<Item> {
            if value.trim().is_empty() {
                return Err(ShelfError::InvalidInput("The secret value cannot be empty".into()));
            }
            self.share_secret(id)?;
            let kind = self
                .unseal_protected_payload(id)?
                .ok_or_else(|| ShelfError::ItemNotFound(id.0.clone()))?
                .ptype;
            let text = match kind {
                ProtectedType::File => {
                    return Err(ShelfError::InvalidInput(
                        "Protected files can be renamed but not edited".into(),
                    ))
                }
                ProtectedType::Url => value.trim().to_owned(),
                _ => std::mem::take(&mut value),
            };
            self.update_locked(id, Some(text), None)?;
            let item = self.secret_item(id)?;
            Ok(item)
        })();
        value.zeroize();
        self.observe(res, true)
    }

    /// See [`crate::ItemStore::decrypt_protected_file`].
    pub fn decrypt_protected_file_to(&self, id: &ItemId, dst_dir: &Path) -> Result<PathBuf> {
        let (name, _, mut from) = self.open_protected_file(id)?;
        readable_copy(dst_dir, &name, |out| {
            let mut out = BufWriter::new(out);
            io::copy(&mut from, &mut out).map_err(super::locked::crypto_io)?;
            out.flush()?;
            Ok(())
        })
    }

    /// A readable copy of a protected file from before they synced, to seal it again.
    pub(super) fn decrypt_old_file(
        &self,
        id: &ItemId,
        payload: &ProtectedPayload,
    ) -> Result<PathBuf> {
        let key = cloudwind_core::LibraryKey::from_base64(
            payload.file_key.as_deref().unwrap_or_default(),
        )
        .map_err(crypto_err)?;
        readable_copy(&self.shelf_dir, &payload.file_name, |out| {
            let src = BufReader::new(fs::File::open(self.sealed_blob_path(id))?);
            let mut out = BufWriter::new(out);
            cloudwind_core::decrypt(&key, src, &mut out).map_err(crypto_err)?;
            out.flush()?;
            Ok(())
        })
    }

    /// Name, size and readable content of a protected file.
    pub fn open_protected_file(&self, id: &ItemId) -> Result<(String, u64, impl io::Read)> {
        self.share_secret(id)?;
        let envelope = self
            .open_locked(id)?
            .ok_or_else(|| ShelfError::ItemNotFound(id.0.clone()))?;
        let name = envelope.name.clone().ok_or_else(|| {
            ShelfError::InvalidInput("This item is not a protected file".into())
        })?;
        let file = self.locked_file(id, &envelope)?;
        Ok((name, file.size(), file))
    }
}

/// Write a readable copy called `name` in a new folder of its own in `dst_dir`.
pub(super) fn readable_copy(
    dst_dir: &Path,
    name: &str,
    write: impl FnOnce(fs::File) -> Result<()>,
) -> Result<PathBuf> {
    fs::create_dir_all(dst_dir)?;
    let mut builder = tempfile::Builder::new();
    builder.prefix("open-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let dir = builder.tempdir_in(dst_dir)?;
    let path = dir.path().join(clean_file_name(name));
    let out = fs::OpenOptions::new().write(true).create_new(true).open(&path)?;
    if let Err(err) = write(out) {
        shred_file(&path);
        return Err(err);
    }
    let _ = dir.keep();
    Ok(path)
}

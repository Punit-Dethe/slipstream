//! "Protect", "Unprotect" and secret value edits for [`SqliteStore`] (see [`crate::protected`]).
//!
//! Protecting an item seals its payload (and rich formats) with the OS sealer and rewrites the
//! row so no plaintext remains in `items` (text, file and link columns, `search_body`,
//! `dedupe_key`), `item_formats` or the FTS index. The write runs with `secure_delete` on, the
//! FTS index is merged (`optimize`) so old segments holding trigrams are freed, and the WAL is
//! truncated, so freed pages are zeroed rather than left on disk.
//!
//! Protected files are stream-encrypted (XChaCha20-Poly1305, `cloudwind-core` format, 1 MiB
//! chunks, so memory stays flat for any size) into `<shelf>/sealed/<hash(id)>.cws`. The random
//! per-file key lives only inside the OS-sealed envelope. The original copy is overwritten with
//! zeros and deleted **only** when it is inside Slipstream's shelf folder and no other item
//! references it; files elsewhere (the user's own files) are never touched. Thumbnails and link
//! preview images owned by the shelf are shredded the same way.

use std::{
    fs,
    io::{BufReader, BufWriter, Write},
    path::{Path, PathBuf},
};

use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};
use zeroize::Zeroize;

use super::{
    clean_file_name, dedupe_key, library, query_one, remove_blob, search_body, Cols, DbResult,
    SqliteStore,
};
use crate::{
    error::{Result, ShelfError},
    model::{Item, ItemId, Kind, Lane, NewItem, Origin, Payload},
    protected::{ProtectedPayload, ProtectedType},
    secrets::SecretKind,
    store::ShelfEvent,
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
                .prepare("SELECT id FROM items WHERE secret_kind = 'protected_file'")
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
            return Ok(None);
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

    /// Encrypt a file into the sealed folder. Returns its key and its size.
    pub(super) fn protect_stream<R: std::io::Read>(
        &self,
        id: &ItemId,
        name: &str,
        open: impl FnMut() -> std::io::Result<R>,
    ) -> Result<(String, u64)> {
        let key = cloudwind_core::LibraryKey::generate();
        fs::create_dir_all(self.sealed_dir())?;
        let dst = self.sealed_blob_path(id);
        let part = dst.with_extension(format!("{SEALED_EXT}.part"));
        let written = (|| -> Result<cloudwind_core::Meta> {
            let mut w = BufWriter::new(fs::File::create(&part)?);
            let meta = cloudwind_core::encrypt(&key, name, None, open, &mut w).map_err(crypto_err)?;
            let out = w.into_inner().map_err(|e| ShelfError::from(e.into_error()))?;
            out.sync_all()?;
            drop(out);
            fs::rename(&part, &dst)?;
            Ok(meta)
        })();
        match written {
            Ok(meta) => Ok((key.to_base64(), meta.size)),
            Err(err) => {
                let _ = fs::remove_file(&part);
                Err(err)
            }
        }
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
            let mut blob: Option<PathBuf> = None;
            let (mut payload, secret_kind) = match &item.payload {
                Payload::PendingFile { .. } => {
                    return Err(crate::ShelfError::InvalidInput(
                        "File is on your other devices".into(),
                    ))
                }
                Payload::Text(t) => (
                    ProtectedPayload::text(ProtectedType::Text, item.kind, t.clone()),
                    SecretKind::ProtectedNote,
                ),
                Payload::Hex(h) => (
                    ProtectedPayload::text(ProtectedType::Hex, item.kind, h.clone()),
                    SecretKind::ProtectedNote,
                ),
                Payload::Url(u) => (
                    ProtectedPayload::text(ProtectedType::Url, item.kind, u.clone()),
                    SecretKind::ProtectedLink,
                ),
                Payload::File { path, name, mime, .. } => {
                    if !path.is_file() {
                        return Err(ShelfError::InvalidInput("The file is unavailable".into()));
                    }
                    let (key, size) = self.protect_stream(id, name, || {
                        fs::File::open(path).map(BufReader::new)
                    })?;
                    blob = Some(self.sealed_blob_path(id));
                    let mut p = ProtectedPayload::text(ProtectedType::File, item.kind, String::new());
                    p.file_name = name.clone();
                    p.mime = mime.clone();
                    p.size = size;
                    p.file_key = Some(key);
                    (p, SecretKind::ProtectedFile)
                }
            };
            let cleanup_blob = |blob: &Option<PathBuf>| {
                if let Some(b) = blob {
                    let _ = fs::remove_file(b);
                }
            };
            if item.has_rich {
                match crate::ItemStore::get_rich_formats(self, id) {
                    Ok(rich) => {
                        payload.html = rich.html;
                        payload.rtf = rich.rtf;
                    }
                    Err(err) => {
                        cleanup_blob(&blob);
                        return Err(err);
                    }
                }
            }
            let sealed = match self.current_sealer().and_then(|s| s.seal(&payload.encode())) {
                Ok(sealed) => sealed,
                Err(err) => {
                    cleanup_blob(&blob);
                    return Err(err);
                }
            };
            drop(payload);

            let mut updated = item.clone();
            updated.kind = Kind::Text;
            updated.payload = Payload::Text(String::new());
            updated.has_rich = false;
            updated.thumb = None;
            updated.link_meta = None;
            updated.secret_kind = Some(secret_kind);
            updated.secret_concealed = true;
            updated.expires_at = None;
            let body = search_body(&updated);
            let written = self.with_secure_delete(|conn| {
                let tx = conn.transaction().db()?;
                let n = tx
                    .execute(
                        "UPDATE items
                            SET kind = 'text', ptype = 'text', text = '', file_path = NULL,
                                file_name = NULL, file_size = NULL, mime = NULL, sha256 = NULL,
                                thumb = NULL, thumb_bytes = NULL, link_present = 0,
                                link_title = NULL, link_image = NULL, link_fetched_at = NULL,
                                link_description = NULL, link_image_kind = 0,
                                link_favicon = NULL,
                                link_image_bytes = NULL, dedupe_key = NULL, is_code = 0,
                                has_rich = 0, search_body = ?2, secret_kind = ?3,
                                secret_concealed = 1, expires_at = NULL
                          WHERE id = ?1 AND secret_concealed = 0",
                        params![id.0, body, secret_kind.as_str()],
                    )
                    .db()?;
                if n == 0 {
                    return Err(ShelfError::ItemNotFound(id.0.clone()));
                }
                tx.execute("DELETE FROM item_formats WHERE item_id = ?1", [&id.0])
                    .db()?;
                tx.execute(
                    "INSERT OR REPLACE INTO item_secrets (item_id, sealed) VALUES (?1, ?2)",
                    params![id.0, sealed],
                )
                .db()?;
                tx.commit().db()
            });
            let conn = match written {
                Ok(((), conn)) => conn,
                Err(err) => {
                    cleanup_blob(&blob);
                    return Err(err);
                }
            };
            let mut stale: Vec<PathBuf> = Vec::with_capacity(3);
            if let Payload::File { path, .. } = &item.payload {
                stale.push(path.clone());
            }
            stale.extend(item.thumb.clone());
            stale.extend(item.link_meta.as_ref().and_then(|m| m.image.clone()));
            self.shred_owned_paths(&conn, &stale);
            self.emit([ShelfEvent::Changed(id.clone()), ShelfEvent::CountsChanged]);
            Ok(updated)
        })();
        self.observe(res, true)
    }

    /// See [`crate::ItemStore::unprotect_item`].
    pub fn unprotect_existing_item(&self, id: &ItemId) -> Result<Item> {
        let res = (|| -> Result<Item> {
            let mut payload = self
                .unseal_protected_payload(id)?
                .ok_or_else(|| ShelfError::ItemNotFound(id.0.clone()))?;
            let item = {
                let conn = self.lock();
                query_one(&conn, "WHERE id = ?1", &[&id.0])?
                    .ok_or_else(|| ShelfError::ItemNotFound(id.0.clone()))?
            };
            let mut restored = item.clone();
            restored.secret_kind = None;
            restored.secret_concealed = false;
            if item.lane == Lane::Clipboard {
                restored.expires_at = None;
            }
            let mut new_file: Option<PathBuf> = None;
            if payload.is_file() {
                let key = cloudwind_core::LibraryKey::from_base64(
                    payload.file_key.as_deref().unwrap_or_default(),
                )
                .map_err(crypto_err)?;
                let blob = self.sealed_blob_path(id);
                let (path, meta) = self.publish_blob(&self.shelf_dir, &payload.file_name, |file| {
                    let src = BufReader::new(fs::File::open(&blob)?);
                    let mut w = BufWriter::new(file);
                    let meta = cloudwind_core::decrypt(&key, src, &mut w).map_err(crypto_err)?;
                    w.flush()?;
                    Ok(meta)
                })?;
                new_file = Some(path.clone());
                restored.kind = payload.kind;
                restored.payload = Payload::File {
                    path,
                    name: meta.name,
                    size: meta.size,
                    mime: std::mem::take(&mut payload.mime),
                    sha256: Some(meta.sha256),
                };
            } else {
                let text = std::mem::take(&mut payload.text);
                if payload.enveloped {
                    restored.kind = payload.kind;
                    restored.payload = match payload.ptype {
                        ProtectedType::Url => Payload::Url(text),
                        ProtectedType::Hex => Payload::Hex(text),
                        _ => Payload::Text(text),
                    };
                } else {
                    let fresh = NewItem::from_text(Lane::Clipboard, text, Origin::pc(None), 0);
                    restored.kind = fresh.kind;
                    restored.payload = fresh.payload;
                }
            }
            let html = payload.html.take();
            let rtf = payload.rtf.take();
            drop(payload);
            restored.has_rich = html.is_some() || rtf.is_some();
            let c = Cols::of(&restored)?;
            let written = (|| -> Result<()> {
                let mut conn = self.lock();
                let tx = conn.transaction().db()?;
                tx.execute(
                    "UPDATE items
                        SET kind = ?2, ptype = ?3, text = ?4, file_path = ?5, file_name = ?6,
                            file_size = ?7, mime = ?8, sha256 = ?9, dedupe_key = ?10,
                            search_body = ?11, is_code = ?12, has_rich = ?13,
                            secret_kind = NULL, secret_concealed = 0, expires_at = ?14
                      WHERE id = ?1 AND secret_concealed = 1",
                    params![
                        id.0,
                        restored.kind.as_str(),
                        c.ptype,
                        c.text,
                        c.file_path,
                        c.file_name,
                        c.file_size,
                        c.mime,
                        c.sha256,
                        dedupe_key(&restored.payload),
                        search_body(&restored),
                        library::payload_is_code(&restored.payload),
                        i64::from(restored.has_rich),
                        restored.expires_at.map(super::to_db),
                    ],
                )
                .db()?;
                tx.execute("DELETE FROM item_secrets WHERE item_id = ?1", [&id.0])
                    .db()?;
                for (format, data) in [("html", &html), ("rtf", &rtf)] {
                    if let Some(bytes) = data {
                        tx.execute(
                            "INSERT INTO item_formats (item_id, format, data) VALUES (?1, ?2, ?3)",
                            params![id.0, format, bytes],
                        )
                        .db()?;
                    }
                }
                tx.commit().db()?;
                self.emit([ShelfEvent::Changed(id.clone()), ShelfEvent::CountsChanged]);
                Ok(())
            })();
            for mut bytes in [html, rtf].into_iter().flatten() {
                bytes.zeroize();
            }
            if let Err(err) = written {
                if let Some(path) = new_file {
                    shred_file(&path);
                    remove_blob(&path);
                }
                return Err(err);
            }
            self.remove_sealed_blob(id);
            Ok(restored)
        })();
        self.observe(res, true)
    }

    /// See [`crate::ItemStore::update_secret_value`].
    pub fn update_concealed_value(&self, id: &ItemId, value: String) -> Result<Item> {
        let mut value = value;
        let res = (|| -> Result<Item> {
            if value.trim().is_empty() {
                return Err(ShelfError::InvalidInput("The secret value cannot be empty".into()));
            }
            let mut payload = self
                .unseal_protected_payload(id)?
                .ok_or_else(|| ShelfError::ItemNotFound(id.0.clone()))?;
            if payload.is_file() {
                return Err(ShelfError::InvalidInput(
                    "Protected files can be renamed but not edited".into(),
                ));
            }
            payload.text.zeroize();
            payload.text = if payload.ptype == ProtectedType::Url {
                value.trim().to_owned()
            } else {
                std::mem::take(&mut value)
            };
            if let Some(mut b) = payload.html.take() {
                b.zeroize();
            }
            if let Some(mut b) = payload.rtf.take() {
                b.zeroize();
            }
            let sealed = self.current_sealer()?.seal(&payload.encode())?;
            drop(payload);
            let conn = self.lock();
            let n = conn
                .execute(
                    "UPDATE item_secrets SET sealed = ?2 WHERE item_id = ?1",
                    params![id.0, sealed],
                )
                .db()?;
            if n == 0 {
                return Err(ShelfError::ItemNotFound(id.0.clone()));
            }
            let item = query_one(&conn, "WHERE id = ?1", &[&id.0])?
                .ok_or_else(|| ShelfError::ItemNotFound(id.0.clone()))?;
            self.emit([ShelfEvent::Changed(id.clone())]);
            Ok(item)
        })();
        value.zeroize();
        self.observe(res, true)
    }

    /// See [`crate::ItemStore::decrypt_protected_file`].
    pub fn decrypt_protected_file_to(&self, id: &ItemId, dst_dir: &Path) -> Result<PathBuf> {
        let payload = self
            .unseal_protected_payload(id)?
            .ok_or_else(|| ShelfError::ItemNotFound(id.0.clone()))?;
        if !payload.is_file() {
            return Err(ShelfError::InvalidInput("This item is not a protected file".into()));
        }
        let key = cloudwind_core::LibraryKey::from_base64(payload.file_key.as_deref().unwrap_or_default())
            .map_err(crypto_err)?;
        let name = payload.file_name.clone();
        drop(payload);
        readable_copy(dst_dir, &name, |out| {
            let src = BufReader::new(fs::File::open(self.sealed_blob_path(id))?);
            let mut w = BufWriter::new(out);
            cloudwind_core::decrypt(&key, src, &mut w).map_err(crypto_err)?;
            w.flush()?;
            Ok(())
        })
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

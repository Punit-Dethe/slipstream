//! Locked collections in the store (docs/LOCKED_COLLECTIONS.md).
//!
//! An item in a locked collection is in [`Lane::Locked`], which no list, count or search shows.
//! Triggers move it there as soon as the membership or the lock arrives, so it is hidden before
//! it is sealed. `items.sealed` tells whether the row holds only ciphertext: the box in
//! `item_formats` and, for files, an encrypted file. An item that is protected by itself is
//! sealed the same way, but it is shown where it is (`secret_concealed`), with its title. [`SqliteStore::settle_collection`]
//! and [`SqliteStore::settle_stragglers`] bring every row to the state its collections ask for
//! and can stop and go on at any point.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{BufReader, BufWriter, Read, Write},
    path::PathBuf,
    sync::atomic::Ordering,
};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use rusqlite::{params, Connection, OptionalExtension, Transaction};

use super::{
    dedupe_key, library, library_sync_schema as schema, query_one, search_body, Cols, DbResult,
    LibraryCollection, SqliteStore, COLS,
};
use crate::{
    error::{Result, ShelfError},
    model::{CategoryId, Item, ItemId, Kind, Lane, NewItem, Payload, SourceApp},
    protected::{ProtectedPayload, ProtectedType},
    secrets::SecretKind,
    store::{ItemStore, ShelfEvent},
    vault::{self, Envelope, EnvelopeLink, FileKey, FileReader, KeyPair, MAX_ENVELOPE},
};

/// The pseudo collection that carries the keys.
pub(super) const VAULT: &str = "vault";
pub(super) const FIELD: &str = "vault:";
/// Format name of the box in `item_formats`.
pub(super) const SEALED: &str = "sealed";
const KEY_META: &str = "vault.key:";
/// What `library_fields` holds for a key: only that it exists. The key itself is in `meta`,
/// encrypted by the system.
pub(super) const HERE: &str = "\"\"";
const MAX_THUMB: usize = 32 * 1024;
const MAX_ICON: usize = 32 * 1024;

pub(super) const LOCKED_CATEGORY: &str = "EXISTS (SELECT 1 FROM library_fields lf
    JOIN categories lc ON lc.sync_uid = lf.uid WHERE lf.kind = 0 AND lf.field = 'locked' AND lf.value = 'true' AND lc.id = ";

fn in_locked(item: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM item_categories lm JOIN categories lc ON lc.id = lm.category_id
            JOIN library_fields lf ON lf.kind = 0 AND lf.uid = lc.sync_uid AND lf.field = 'locked' AND lf.value = 'true'
            WHERE lm.item_id = {item})"
    )
}

pub(super) fn migrate(tx: &Transaction<'_>) -> Result<()> {
    let hide = |which: &str| {
        format!(
            "UPDATE items SET lane = 'locked', sync_touch = sync_touch + 1
             WHERE lane != 'locked' AND {which} AND {};",
            in_locked("items.id")
        )
    };
    let show = |which: &str| {
        format!(
            "UPDATE items SET lane = 'clipboard', sync_touch = sync_touch + 1
             WHERE lane = 'locked' AND (sealed = 0 OR secret_concealed != 0) AND {which} AND NOT {};",
            in_locked("items.id")
        )
    };
    let members = "id IN (SELECT ic.item_id FROM item_categories ic JOIN categories c ON c.id = ic.category_id
                          WHERE c.sync_uid = new.uid)";
    schema::ensure_sealed(tx)?;
    tx.execute_batch(&format!(
        "CREATE INDEX items_locked ON items(sealed) WHERE lane = 'locked';
         CREATE INDEX items_old_secrets ON items(id) WHERE secret_concealed = 1 AND sealed = 0;
         CREATE TRIGGER locked_member_ai AFTER INSERT ON item_categories BEGIN {} END;
         CREATE TRIGGER locked_member_ad AFTER DELETE ON item_categories BEGIN {} END;
         CREATE TRIGGER locked_field_ai AFTER INSERT ON library_fields
             WHEN new.kind = 0 AND new.field = 'locked' BEGIN {} {} END;
         CREATE TRIGGER locked_field_au AFTER UPDATE ON library_fields
             WHEN new.kind = 0 AND new.field = 'locked' AND old.value IS NOT new.value BEGIN {} {} END;",
        hide("id = new.item_id"),
        show("id = old.item_id"),
        hide(members),
        show(members),
        hide(members),
        show(members),
    ))
    .db()?;
    // The content of a sealed row goes out as kind 'locked'.
    schema::migrate_clock(tx)
}

/// An item in a locked collection. Without an envelope it is not sealed yet.
pub struct LockedItem {
    pub item: Item,
    pub envelope: Option<zeroize::Zeroizing<Envelope>>,
}

/// The file of an item did not arrive here yet.
pub(super) fn elsewhere() -> ShelfError {
    ShelfError::InvalidInput("This file is still on your other devices".into())
}

fn no_key() -> ShelfError {
    ShelfError::InvalidInput(
        "The key of your locked collections isn't on this device yet. It comes with the next sync."
            .into(),
    )
}

pub(super) fn crypto_io(err: std::io::Error) -> ShelfError {
    if err.kind() == std::io::ErrorKind::InvalidData {
        ShelfError::InvalidInput("This file can't be read. It may be damaged.".into())
    } else {
        err.into()
    }
}

fn collection_uid(conn: &Connection, id: &CategoryId) -> Result<String> {
    conn.query_row(
        "SELECT sync_uid FROM categories WHERE id = ?1",
        [&id.0],
        |r| r.get(0),
    )
    .optional()
    .db()?
    .ok_or_else(|| ShelfError::CategoryNotFound(id.0.clone()))
}

pub(super) fn is_locked(conn: &Connection, category: &str) -> Result<bool> {
    conn.prepare_cached(&format!("SELECT {LOCKED_CATEGORY}?1)"))
        .db()?
        .query_row([category], |r| r.get(0))
        .db()
}

/// Whether a row must not leave this device yet: this device will seal its content or its title.
pub(super) fn withheld(conn: &Connection, uid: &str) -> Result<bool> {
    conn.prepare_cached(
        "SELECT EXISTS (SELECT 1 FROM items WHERE sync_uid = ?1 AND lane = 'locked'
                    AND (sealed = 0 OR secret_concealed != 0))
            AND EXISTS (SELECT 1 FROM meta WHERE substr(key, 1, 10) = 'vault.key:')",
    )
    .db()?
    .query_row([uid], |r| r.get(0))
    .db()
}

impl SqliteStore {
    /// The keys of locked collections this device has, smallest id first.
    pub fn vaults(&self) -> Result<Vec<KeyPair>> {
        let stored: Vec<String> = {
            let conn = self.lock();
            let mut query = conn
                .prepare_cached(
                    "SELECT value FROM meta WHERE substr(key, 1, 10) = 'vault.key:' ORDER BY key",
                )
                .db()?;
            let rows = query.query_map([], |r| r.get(0)).db()?;
            rows.collect::<rusqlite::Result<_>>().db()?
        };
        stored
            .iter()
            .map(|sealed| self.unwrap_key(sealed))
            .collect()
    }

    fn unwrap_key(&self, sealed: &str) -> Result<KeyPair> {
        let sealed = STANDARD
            .decode(sealed)
            .map_err(|err| ShelfError::Other(err.into()))?;
        KeyPair::from_secret(&zeroize::Zeroizing::new(
            self.current_sealer()?.unseal(&sealed)?,
        ))
    }

    fn keep_key(&self, conn: &Connection, key: &KeyPair) -> Result<()> {
        let sealed = STANDARD.encode(self.current_sealer()?.seal(&key.secret())?);
        super::schema::set_meta(conn, &format!("{KEY_META}{}", key.id()), &sealed).db()
    }

    /// Before the first lock: make the key if this device has none.
    pub fn make_vault(&self) -> Result<()> {
        if self.has_vault()? {
            return Ok(());
        }
        let vault = KeyPair::generate();
        let mut conn = self.lock();
        let tx = conn.transaction().db()?;
        self.keep_key(&tx, &vault)?;
        schema::stamp_category_field(&tx, VAULT, &format!("{FIELD}key:{}", vault.id()), HERE)?;
        tx.commit().db()
    }

    /// Put the keys into a record that leaves for the other devices.
    pub(super) fn add_keys(&self, conn: &Connection, record: &mut LibraryCollection) {
        if record.uid != VAULT {
            return;
        }
        record.vault.retain(|name, value| {
            let stored = name.strip_prefix("key:").and_then(|id| {
                conn.query_row(
                    "SELECT value FROM meta WHERE key = ?1",
                    [format!("{KEY_META}{id}")],
                    |r| r.get::<_, String>(0),
                )
                .ok()
            });
            match stored.map(|sealed| self.unwrap_key(&sealed)) {
                Some(Ok(key)) => {
                    value.v = STANDARD.encode(key.secret());
                    true
                }
                Some(Err(err)) => {
                    eprintln!("warning: key of locked collections not readable: {err}");
                    false
                }
                None => false,
            }
        });
    }

    /// Keep the keys that came with a record. Returns the fields to forget again, because their key
    /// could not be stored.
    pub(super) fn take_keys(
        &self,
        conn: &Connection,
        record: &LibraryCollection,
    ) -> Result<Vec<String>> {
        let mut failed = Vec::new();
        for (name, value) in &record.vault {
            let Some(key) = vault_key(name, &value.v) else {
                continue;
            };
            let here: bool = conn
                .query_row(
                    "SELECT EXISTS (SELECT 1 FROM meta WHERE key = ?1)",
                    [format!("{KEY_META}{}", key.id())],
                    |r| r.get(0),
                )
                .db()?;
            if !here {
                if let Err(err) = self.keep_key(conn, &key) {
                    eprintln!("warning: key of locked collections not stored: {err}");
                    failed.push(format!("{FIELD}{name}"));
                }
            }
        }
        Ok(failed)
    }

    /// This device has a key, so it can lock and open collections.
    pub fn has_vault(&self) -> Result<bool> {
        self.lock()
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM meta WHERE substr(key, 1, 10) = 'vault.key:')",
                [],
                |r| r.get(0),
            )
            .db()
    }

    pub fn category_locked(&self, id: &CategoryId) -> bool {
        is_locked(&self.lock(), &id.0).unwrap_or(false)
    }

    pub fn has_locked_categories(&self) -> bool {
        self.lock()
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM library_fields f JOIN categories c ON c.sync_uid = f.uid
                 WHERE f.kind = 0 AND f.field = 'locked' AND f.value = 'true')",
                [],
                |r| r.get(0),
            )
            .unwrap_or(false)
    }

    /// Lock a collection, or remove its lock. Call [`Self::settle_collection`] afterwards: what is in
    /// it is hidden at once and sealed there.
    pub fn set_category_locked(&self, id: &CategoryId, locked: bool) -> Result<()> {
        if !self.has_vault()? {
            return Err(no_key());
        }
        self.write_lock(id, locked)
    }

    fn write_lock(&self, id: &CategoryId, locked: bool) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction().db()?;
        let uid = collection_uid(&tx, id)?;
        let shared: bool = tx
            .query_row(
                "SELECT shared FROM categories WHERE id = ?1",
                [&id.0],
                |r| r.get(0),
            )
            .db()?;
        if locked && !shared {
            return Err(ShelfError::InvalidInput(
                "Turn on \"Sync with your devices\" for this collection before you lock it".into(),
            ));
        }
        if is_locked(&tx, &id.0)? == locked {
            return Ok(());
        }
        let value = if locked { "true" } else { "false" };
        schema::stamp_category_field(&tx, &uid, "locked", value)?;
        tx.commit().db()?;
        drop(conn);
        self.emit([ShelfEvent::CountsChanged]);
        Ok(())
    }

    /// Delete a locked collection together with everything in it, on every device. What was locked
    /// never comes back into All by this. Works without the keys, so that a collection nobody can open
    /// any more does not stay forever.
    pub fn delete_locked_category(&self, id: &CategoryId) -> Result<bool> {
        if !self.category_locked(id) {
            return self.delete_category(id);
        }
        loop {
            let items: Vec<String> = {
                let conn = self.lock();
                let mut query = conn
                    .prepare_cached(
                        "SELECT id FROM items WHERE lane = 'locked' AND id IN
                             (SELECT item_id FROM item_categories WHERE category_id = ?1) LIMIT 100",
                    )
                    .db()?;
                let rows = query.query_map([&id.0], |r| r.get(0)).db()?;
                rows.collect::<rusqlite::Result<_>>().db()?
            };
            if items.is_empty() {
                break;
            }
            for item in items {
                ItemStore::delete(self, &ItemId(item))?;
            }
        }
        self.write_lock(id, false)?;
        self.delete_category(id)
    }

    /// Bring a collection to its new state after its lock was set or removed here. Items whose
    /// file is on another device stay for later. Returns how many are left.
    pub fn settle_collection(&self, category: &CategoryId) -> Result<usize> {
        let left = self.settle(
            "id IN (SELECT item_id FROM item_categories WHERE category_id = ?1)",
            &category.0,
            |_| true,
        );
        self.purge();
        left
    }

    /// Do for other devices what they have not done for `wait_ms` after this one saw it: seal what
    /// is still readable in a locked collection, and open what is sealed in none. `seen` keeps
    /// the waiting items between calls. Returns how many wait.
    pub fn settle_stragglers(
        &self,
        seen: &mut BTreeMap<ItemId, i64>,
        now_ms: i64,
        wait_ms: i64,
    ) -> Result<usize> {
        self.share_secrets()?;
        let mut waiting = BTreeMap::new();
        let left = self.settle("?1 = ''", "", |id| {
            let since = seen.get(id).copied().unwrap_or(now_ms).min(now_ms);
            waiting.insert(id.clone(), since);
            now_ms - since >= wait_ms
        })?;
        *seen = waiting;
        self.purge();
        Ok(left)
    }

    fn settle(
        &self,
        filter: &str,
        arg: &str,
        mut due: impl FnMut(&ItemId) -> bool,
    ) -> Result<usize> {
        if !self.has_vault()? {
            return Ok(0);
        }
        let rows: Vec<ItemId> = {
            let conn = self.lock();
            // What waits for its encrypted file is sealed already, just not here.
            let mut query = conn
                .prepare_cached(&format!(
                    "SELECT id FROM items WHERE lane = 'locked' AND {filter}
                       AND NOT EXISTS (SELECT 1 FROM library_pending WHERE uid = items.sync_uid)
                       AND CASE WHEN sealed = 0 OR secret_concealed != 0 THEN {locked} ELSE NOT {locked} AND (hidden_from_history = 0
                           OR EXISTS (SELECT 1 FROM item_categories WHERE item_id = items.id)) END
                     ORDER BY file_size IS NOT NULL, file_size",
                    locked = in_locked("items.id")
                ))
                .db()?;
            let rows = query.query_map([arg], |r| Ok(ItemId(r.get(0)?))).db()?;
            rows.collect::<rusqlite::Result<_>>().db()?
        };
        let mut left = 0;
        for id in rows {
            if !due(&id) {
                left += 1;
                continue;
            }
            match self.settle_item(&id) {
                Ok(true) => {}
                Err(err) if err.storage_kind().is_some() => return Err(err),
                Ok(false) | Err(_) => left += 1,
            }
        }
        Ok(left)
    }

    /// Bring secrets from before they synced into the form that all devices can open.
    fn share_secrets(&self) -> Result<()> {
        if !self.old_secrets.swap(false, Ordering::Relaxed) {
            return Ok(());
        }
        let old: Vec<ItemId> = {
            let conn = self.lock();
            let mut query = conn
                .prepare_cached("SELECT id FROM items WHERE secret_concealed = 1 AND sealed = 0")
                .db()?;
            let rows = query.query_map([], |r| Ok(ItemId(r.get(0)?))).db()?;
            rows.collect::<rusqlite::Result<_>>().db()?
        };
        for id in old {
            if let Err(err) = self.settle_item(&id) {
                if err.storage_kind().is_some() {
                    self.old_secrets.store(true, Ordering::Relaxed);
                    return Err(err);
                }
                eprintln!("warning: a protected item stays on this device only: {err}");
            }
        }
        Ok(())
    }

    /// Earlier versions of rows stay in unused parts of pages and in the search index until both
    /// are rewritten.
    fn purge(&self) {
        if self.purge_due.swap(false, Ordering::Relaxed) {
            let conn = self.lock();
            if self.fts {
                let _ = conn.execute_batch("INSERT INTO items_fts(items_fts) VALUES('optimize');");
            }
            if conn.execute_batch("VACUUM").is_err() {
                self.purge_due.store(true, Ordering::Relaxed);
            }
            let _ = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
        }
    }

    /// Seal what was just put into a locked collection here. A big file is hidden now and sealed
    /// by [`Self::settle_stragglers`], so that nobody waits for it.
    pub(super) fn settle_added(&self, id: &ItemId) -> Result<()> {
        let small: bool = self
            .lock()
            .query_row(
                "SELECT COALESCE(file_size, 0) <= 16777216 FROM items WHERE id = ?1",
                [&id.0],
                |r| r.get(0),
            )
            .optional()
            .db()?
            .unwrap_or(false);
        if small {
            self.settle_item(id)?;
        }
        Ok(())
    }

    /// Bring one item to the state its collections ask for. `false` if that has to wait.
    pub(super) fn settle_item(&self, id: &ItemId) -> Result<bool> {
        let state: Option<(bool, bool, bool)> = self
            .lock()
            .query_row(
                &format!(
                    "SELECT sealed, secret_concealed, {} FROM items WHERE id = ?1",
                    in_locked("items.id")
                ),
                [&id.0],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .db()?;
        let Some((sealed, secret, locked)) = state else {
            return Ok(true);
        };
        match (sealed, secret, locked) {
            (false, false, false) | (true, true, false) | (true, false, true) => Ok(true),
            (false, true, false) => {
                self.make_vault()?;
                self.seal_item(id, false)
            }
            _ if !self.has_vault()? => Ok(false),
            (false, _, true) => self.seal_item(id, false),
            (true, true, true) => self.hide_secret(id),
            (true, false, false) => self.unseal_item(id, None),
        }
    }

    /// Before an item goes to another place: a locked item that leaves its locked collections is
    /// opened in the same step. Returns whether that was all there is to do.
    pub(super) fn move_out_of_lock(&self, id: &ItemId, to: Option<&CategoryId>) -> Result<bool> {
        if let Some(category) = to {
            self.check_can_lock(category)?;
            if self.category_locked(category) {
                return Ok(false);
            }
        }
        if self.locked_box(id)?.is_some() {
            if self.unseal_item(id, Some(to))? {
                return Ok(true);
            }
            return Err(ShelfError::InvalidInput(
                "This file is still on your other devices".into(),
            ));
        }
        self.lock()
            .execute(
                &format!(
                    "DELETE FROM item_categories WHERE item_id = ?1 AND {LOCKED_CATEGORY}item_categories.category_id)"
                ),
                [&id.0],
            )
            .db()?;
        Ok(false)
    }

    /// The box of an item in a locked collection.
    pub(super) fn locked_box(&self, id: &ItemId) -> Result<Option<Vec<u8>>> {
        self.sealed_box(id, "i.secret_concealed = 0")
    }

    fn sealed_box(&self, id: &ItemId, which: &str) -> Result<Option<Vec<u8>>> {
        self.lock()
            .prepare_cached(&format!(
                "SELECT f.data FROM item_formats f JOIN items i ON i.id = f.item_id
                 WHERE f.item_id = ?1 AND f.format = 'sealed' AND i.sealed = 1 AND {which}"
            ))
            .db()?
            .query_row([&id.0], |r| r.get(0))
            .optional()
            .db()
    }

    /// The box of a new secret, before it is stored.
    pub(super) fn seal_new_secret(&self, item: &NewItem) -> Result<Vec<u8>> {
        self.make_vault()?;
        let text = item.payload.as_text().unwrap_or_default();
        let envelope = zeroize::Zeroizing::new(Envelope {
            v: 1,
            kind: wire_kind(crate::detect_kind(text)),
            text: Some(text.to_owned()),
            secret: Some(
                item.secret_kind
                    .unwrap_or(SecretKind::ProtectedNote)
                    .as_str()
                    .into(),
            ),
            ..Envelope::default()
        });
        envelope.seal(self.vaults()?.first().ok_or_else(no_key)?)
    }

    /// "Protect": seal an item where it is.
    pub(super) fn seal_in_place(&self, id: &ItemId) -> Result<bool> {
        self.make_vault()?;
        self.seal_item(id, true)
    }

    /// Fail before anything is put into a locked collection that this device cannot encrypt for.
    pub(super) fn check_can_lock(&self, category: &CategoryId) -> Result<()> {
        if self.category_locked(category) && !self.has_vault()? {
            return Err(no_key());
        }
        Ok(())
    }

    /// Seal a readable item, or a secret from before they synced. Outside a locked collection it
    /// has to be such a secret already or become one with `protect`.
    fn seal_item(&self, id: &ItemId, protect: bool) -> Result<bool> {
        let vaults = self.vaults()?;
        let vault = vaults.first().ok_or_else(no_key)?;
        let Some(item) = self.try_get_item(id)? else {
            return Ok(true);
        };
        if item.payload.is_pending() {
            return Ok(false);
        }
        let protected_row = self.read_sealed_row(id)?;
        let mut protected = self.unseal_protected_payload(id)?;
        if item.secret_concealed != protected.is_some() {
            return Ok(false);
        }
        let locked: bool = self
            .lock()
            .query_row(
                &format!("SELECT {} FROM items WHERE id = ?1", in_locked("items.id")),
                [&id.0],
                |r| r.get(0),
            )
            .db()?;
        let secret = if item.secret_concealed {
            Some(item.secret_kind.unwrap_or(SecretKind::ProtectedNote))
        } else {
            protect.then_some(match &item.payload {
                Payload::File { .. } => SecretKind::ProtectedFile,
                Payload::Url(_) => SecretKind::ProtectedLink,
                _ => SecretKind::ProtectedNote,
            })
        };
        if !locked && secret.is_none() {
            return Ok(true);
        }
        let thumb = item
            .thumb
            .as_ref()
            .and_then(|path| small_picture(path))
            .map(|bytes| STANDARD.encode(bytes));
        let mut envelope = zeroize::Zeroizing::new(Envelope {
            v: 1,
            kind: wire_kind(item.kind),
            thumb,
            link: item.link_meta.as_ref().map(|link| EnvelopeLink {
                title: link.title.clone(),
                description: link.description.clone(),
            }),
            secret: secret.map(|kind| kind.as_str().to_owned()),
            ..Envelope::default()
        });
        if locked {
            self.pack_place(&item, &mut envelope)?;
        }
        let rich = if let Some(plain) = &mut protected {
            envelope.kind = wire_kind(if plain.enveloped {
                plain.kind
            } else {
                crate::detect_kind(&plain.text)
            });
            [("html", plain.html.take()), ("rtf", plain.rtf.take())]
        } else {
            let rich = ItemStore::get_rich_formats(self, id)?;
            [("html", rich.html), ("rtf", rich.rtf)]
        };
        for (name, data) in rich {
            if let Some(data) = data.map(zeroize::Zeroizing::new) {
                envelope
                    .formats
                    .insert(name.into(), STANDARD.encode(&*data));
            }
        }
        // A decrypted copy of a protected file, removed when it was encrypted again.
        let mut copy = None;
        let mut source: Option<PathBuf> = None;
        match (&protected, &item.payload) {
            (Some(plain), _) if plain.is_file() => {
                envelope.name = Some(plain.file_name.clone());
                envelope.mime = Some(plain.mime.clone());
                let path = self.decrypt_old_file(id, plain)?;
                copy = Some(Shredded(path.clone()));
                source = Some(path);
            }
            (Some(plain), _) => envelope.text = Some(plain.text.clone()),
            (None, Payload::Text(text) | Payload::Url(text) | Payload::Hex(text)) => {
                envelope.text = Some(text.clone());
            }
            (
                None,
                Payload::File {
                    path, name, mime, ..
                },
            ) => {
                if !path.is_file() {
                    return Ok(false);
                }
                envelope.name = Some(name.clone());
                envelope.mime = Some(mime.clone());
                source = Some(path.clone());
            }
            (None, Payload::PendingFile { .. }) => return Ok(false),
        }
        drop(protected);
        if envelope.encode()?.len() > MAX_ENVELOPE {
            envelope.formats.clear();
        }
        let moved_text = if envelope.encode()?.len() > MAX_ENVELOPE {
            envelope.text.take().map(zeroize::Zeroizing::new)
        } else {
            None
        };
        let mut file = None;
        if source.is_some() || moved_text.is_some() {
            let key = FileKey::generate();
            let (path, (plain, sealed, sha256)) =
                self.publish_blob(&self.shelf_dir, "locked.bin", |out| {
                    let mut out = BufWriter::new(out);
                    let from: Box<dyn Read + '_> = match (&source, &moved_text) {
                        (Some(path), _) => Box::new(fs::File::open(path)?),
                        (_, Some(text)) => Box::new(text.as_bytes()),
                        _ => unreachable!("one of them is there"),
                    };
                    let done = key.encrypt(from, &mut out)?;
                    out.flush()?;
                    Ok(done)
                })?;
            envelope.size = source.is_some().then_some(plain);
            envelope.key = Some(key.to_base64());
            file = Some((path, sealed, sha256));
        }
        drop(copy);
        let sealed = envelope.seal(vault)?;
        drop(envelope);
        let path = file.as_ref().map(|(path, ..)| path.to_string_lossy());
        let old = Cols::of(&item)?;
        let mut shown = item.clone();
        shown.secret_kind = secret.filter(|_| !locked);
        shown.secret_concealed = true;
        let rest = if locked {
            format!("hidden_from_history = 1, {CLEARED}")
        } else {
            BARE.to_owned()
        };
        let written = self.with_secure_delete(|conn| {
            let tx = conn.transaction().db()?;
            let changed = tx
                .execute(
                    &format!(
                        "UPDATE items SET sealed = 1, kind = ?2, ptype = iif(?4 IS NULL, 'text', 'file'), text = ?3, file_path = ?4,
                            file_size = ?5, sha256 = ?6,
                            file_name = iif(?4 IS NULL, NULL, 'Locked file'),
                            mime = iif(?4 IS NULL, NULL, 'application/octet-stream'),
                            secret_concealed = ?12 IS NOT NULL, secret_kind = ?12, search_body = ?13, {rest}
                         WHERE id = ?1 AND sealed = 0 AND text IS ?7 AND file_path IS ?8 AND custom_title IS ?9
                           AND (SELECT s.sealed FROM item_secrets s WHERE s.item_id = ?1) IS ?10 AND {} = ?11",
                        in_locked("items.id")
                    ),
                    params![
                        id.0,
                        if file.is_some() && locked { "file" } else { "text" },
                        file.is_none().then_some(""),
                        path,
                        file.as_ref().map(|(_, size, _)| super::to_db(*size)),
                        file.as_ref().map(|(.., sha256)| sha256),
                        old.text,
                        old.file_path,
                        item.custom_title,
                        protected_row,
                        locked,
                        shown.secret_kind.map(|kind| kind.as_str()),
                        if locked { String::new() } else { super::search_body(&shown) },
                    ],
                )
                .db()?;
            if changed == 0 {
                // It changed or went away meanwhile. The next round looks at it again.
                return Ok(false);
            }
            tx.execute("DELETE FROM item_formats WHERE item_id = ?1", [&id.0])
                .db()?;
            tx.execute("DELETE FROM item_secrets WHERE item_id = ?1", [&id.0])
                .db()?;
            tx.execute(
                "INSERT INTO item_formats(item_id, format, data) VALUES (?1, ?2, ?3)",
                params![id.0, SEALED, sealed],
            )
            .db()?;
            if locked {
                leave_open_places(&tx, id)?;
            }
            if item.secret_concealed {
                // It never told the others that it is in here.
                tx.execute(
                    "UPDATE item_categories SET added_at = added_at WHERE item_id = ?1",
                    [&id.0],
                )
                .db()?;
            }
            let uid: Option<String> = tx
                .query_row("SELECT sync_uid FROM items WHERE id = ?1", [&id.0], |r| {
                    r.get(0)
                })
                .db()?;
            match uid {
                Some(uid) if locked => forget_plain(&tx, &uid)?,
                Some(uid) => forget_keys(&tx, &uid)?,
                None => {}
            }
            tx.commit().db()?;
            Ok(true)
        });
        let discard = || {
            if let Some((path, ..)) = &file {
                super::remove_blob(path);
            }
        };
        let conn = match written {
            Ok((true, conn)) => conn,
            Ok((false, _)) => {
                discard();
                return Ok(false);
            }
            Err(err) => {
                discard();
                return Err(err);
            }
        };
        let mut stale: Vec<PathBuf> = item.thumb.iter().cloned().collect();
        if let Payload::File { path, .. } = &item.payload {
            stale.push(path.clone());
        }
        if let Some(link) = &item.link_meta {
            stale.extend(link.image.iter().chain(&link.favicon).cloned());
        }
        self.shred_owned_paths(&conn, &stale);
        drop(conn);
        self.purge_due.store(true, Ordering::Relaxed);
        if item.secret_concealed {
            self.remove_sealed_blob(id);
        }
        let event = if locked {
            ShelfEvent::Removed(id.clone())
        } else {
            ShelfEvent::Changed(id.clone())
        };
        self.emit([event, ShelfEvent::CountsChanged]);
        Ok(true)
    }

    /// The app an item in a locked collection came from. Without an icon in the envelope (sealed by
    /// a phone or an older version) it gets the one other items of that app have.
    pub(super) fn envelope_app(&self, envelope: &Envelope) -> Result<Option<SourceApp>> {
        let Some(name) = envelope.app.clone() else {
            return Ok(None);
        };
        let sealed = envelope.icon.as_ref().and_then(|icon| STANDARD.decode(icon).ok());
        let icon: Option<Vec<u8>> = match sealed.filter(|icon| icon.len() <= MAX_ICON) {
            Some(icon) => Some(icon),
            None => self
                .lock()
                .prepare_cached(
                    "SELECT png FROM source_icons WHERE app_name = ?1 ORDER BY id DESC LIMIT 1",
                )
                .db()?
                .query_row([&name], |r| r.get(0))
                .optional()
                .db()?,
        };
        Ok(Some(SourceApp {
            name,
            key: None,
            icon_png: icon.map(Into::into),
        }))
    }

    /// Put what would tell something about an item in a locked collection into the envelope: its
    /// title, its app and where else it is.
    fn pack_place(&self, item: &Item, envelope: &mut Envelope) -> Result<()> {
        envelope.title = item.custom_title.clone();
        let app = item.origin.app.as_ref();
        envelope.app = app.map(|app| app.name.clone());
        envelope.icon = app
            .and_then(|app| app.icon_png.as_ref())
            .filter(|icon| icon.len() <= MAX_ICON)
            .map(|icon| STANDARD.encode(icon));
        envelope.places = (!item.hidden_from_history)
            .then(|| "all".to_owned())
            .into_iter()
            .collect();
        let conn = self.lock();
        let mut query = conn
            .prepare_cached(&format!(
                "SELECT c.sync_uid FROM item_categories m JOIN categories c ON c.id = m.category_id
                 WHERE m.item_id = ?1 AND NOT {LOCKED_CATEGORY}c.id) ORDER BY 1"
            ))
            .db()?;
        let rows = query.query_map([&item.id.0], |r| r.get(0)).db()?;
        envelope
            .places
            .extend(rows.collect::<rusqlite::Result<Vec<String>>>().db()?);
        Ok(())
    }

    /// A protected item came into a locked collection: its title goes into the box too. The
    /// encrypted file stays as it is.
    fn hide_secret(&self, id: &ItemId) -> Result<bool> {
        let vaults = self.vaults()?;
        let vault = vaults.first().ok_or_else(no_key)?;
        let Some(sealed) = self.sealed_box(id, "i.secret_concealed = 1")? else {
            return Ok(true);
        };
        let mut envelope = Envelope::open(&sealed, &vaults)?.ok_or_else(no_key)?;
        let Some(item) = super::query_raw(&self.lock(), "WHERE id = ?1", &[&id.0])? else {
            return Ok(true);
        };
        self.pack_place(&item, &mut envelope)?;
        let resealed = envelope.seal(vault)?;
        drop(envelope);
        let written = self.with_secure_delete(|conn| {
            let tx = conn.transaction().db()?;
            let changed = tx
                .execute(
                    &format!(
                        "UPDATE items SET kind = iif(ptype = 'text', 'text', 'file'), secret_concealed = 0,
                             hidden_from_history = 1, secret_kind = NULL, search_body = '', {CLEARED}
                         WHERE id = ?1 AND sealed = 1 AND secret_concealed = 1 AND custom_title IS ?2
                           AND (SELECT data FROM item_formats WHERE item_id = ?1 AND format = 'sealed') = ?3 AND {}",
                        in_locked("items.id")
                    ),
                    params![id.0, item.custom_title, sealed],
                )
                .db()?;
            if changed == 0 {
                return Ok(false);
            }
            tx.execute(
                "UPDATE item_formats SET data = ?2 WHERE item_id = ?1 AND format = 'sealed'",
                params![id.0, resealed],
            )
            .db()?;
            leave_open_places(&tx, id)?;
            let uid: Option<String> = tx
                .query_row("SELECT sync_uid FROM items WHERE id = ?1", [&id.0], |r| {
                    r.get(0)
                })
                .db()?;
            if let Some(uid) = uid {
                forget_plain(&tx, &uid)?;
            }
            tx.commit().db()?;
            Ok(true)
        })?
        .0;
        if written {
            self.purge_due.store(true, Ordering::Relaxed);
            self.emit([ShelfEvent::Removed(id.clone()), ShelfEvent::CountsChanged]);
        }
        Ok(written)
    }

    /// The reverse of [`Self::hide_secret`]: it is protected by itself again.
    fn show_secret(
        &self,
        id: &ItemId,
        item: &Item,
        mut envelope: zeroize::Zeroizing<Envelope>,
        to: Option<Option<&CategoryId>>,
    ) -> Result<bool> {
        let vaults = self.vaults()?;
        let vault = vaults.first().ok_or_else(no_key)?;
        let secret = envelope.secret.as_deref().and_then(SecretKind::parse);
        let mut shown = item.clone();
        shown.custom_title = envelope.title.take();
        shown.secret_kind = Some(secret.unwrap_or(SecretKind::ProtectedNote));
        shown.secret_concealed = true;
        let app = self.envelope_app(&envelope)?;
        (envelope.app, envelope.icon) = (None, None);
        let places = std::mem::take(&mut envelope.places);
        let sealed = envelope.seal(vault)?;
        drop(envelope);
        let mut conn = self.lock();
        let tx = conn.transaction().db()?;
        leave_locked_places(&tx, id, to)?;
        // In All only from the next update on, so that it is also told to the others.
        let changed = tx
            .execute(
                &format!(
                    "UPDATE items SET lane = 'clipboard', kind = 'text', secret_concealed = 1, secret_kind = ?2,
                         custom_title = ?3, app_name = ?4, search_body = ?5, hidden_from_history = 1, source_icon_id = ?6
                     WHERE id = ?1 AND sealed = 1 AND secret_concealed = 0 AND NOT {}",
                    in_locked("items.id")
                ),
                params![
                    id.0,
                    shown.secret_kind.map(|kind| kind.as_str()),
                    shown.custom_title,
                    app.as_ref().map(|app| &app.name),
                    super::search_body(&shown),
                    super::source_icon_id(&tx, app.as_ref())?,
                ],
            )
            .db()?;
        if changed == 0 {
            return Ok(false);
        }
        tx.execute(
            "UPDATE item_formats SET data = ?2 WHERE item_id = ?1 AND format = 'sealed'",
            params![id.0, sealed],
        )
        .db()?;
        return_to_places(&tx, id, &places, !item.hidden_from_history, to)?;
        tx.commit().db()?;
        drop(conn);
        self.emit([ShelfEvent::Added(id.clone()), ShelfEvent::CountsChanged]);
        Ok(true)
    }

    /// What is in a protected item, in the form its actions use.
    pub(super) fn open_secret(&self, id: &ItemId) -> Result<Option<ProtectedPayload>> {
        let Some(envelope) = self.open_locked(id)? else {
            return Ok(None);
        };
        let decode = |name: &str| STANDARD.decode(envelope.formats.get(name)?).ok();
        let kind = super::kind_from_str(&envelope.kind).unwrap_or(Kind::File);
        let ptype = match kind {
            _ if envelope.name.is_some() => ProtectedType::File,
            Kind::Link => ProtectedType::Url,
            Kind::Color => ProtectedType::Hex,
            _ => ProtectedType::Text,
        };
        let mut payload = ProtectedPayload::text(ptype, kind, String::new());
        if let Some(name) = &envelope.name {
            payload.file_name = name.clone();
            payload.mime = envelope.mime.clone().unwrap_or_default();
            payload.size = envelope.size.unwrap_or_default();
            if payload.mime.starts_with("video/") {
                payload.kind = Kind::Video;
            }
        } else {
            payload.text = self.sealed_text(id, &envelope)?;
        }
        payload.html = decode("html");
        payload.rtf = decode("rtf");
        Ok(Some(payload))
    }

    fn sealed_text(&self, id: &ItemId, envelope: &Envelope) -> Result<String> {
        if let Some(text) = &envelope.text {
            return Ok(text.clone());
        }
        let mut bytes = Vec::new();
        self.read_locked_file(id, envelope, &mut bytes)?;
        String::from_utf8(bytes).map_err(|_| crypto_io(std::io::ErrorKind::InvalidData.into()))
    }

    /// What is in a sealed item. `None` if it is not sealed. Ask for the unlock before calling.
    pub fn open_locked(&self, id: &ItemId) -> Result<Option<zeroize::Zeroizing<Envelope>>> {
        self.open_locked_with(id, &self.vaults()?)
    }

    fn open_locked_with(
        &self,
        id: &ItemId,
        vaults: &[KeyPair],
    ) -> Result<Option<zeroize::Zeroizing<Envelope>>> {
        let Some(sealed) = self.sealed_box(id, "1")? else {
            return Ok(None);
        };
        Envelope::open(&sealed, vaults)?
            .map(Some)
            .ok_or_else(no_key)
    }

    /// The readable file of a sealed item. Any part can be read without the rest.
    pub fn locked_file(
        &self,
        id: &ItemId,
        envelope: &Envelope,
    ) -> Result<FileReader<BufReader<fs::File>>> {
        let path: Option<String> = self
            .lock()
            .query_row(
                "SELECT file_path FROM items WHERE id = ?1 AND ptype = 'file'",
                [&id.0],
                |r| r.get(0),
            )
            .optional()
            .db()?
            .flatten();
        let path = path.ok_or_else(|| {
            ShelfError::InvalidInput("This file is still on your other devices".into())
        })?;
        let key = envelope
            .file_key()?
            .ok_or_else(|| ShelfError::InvalidInput("This item has no file".into()))?;
        FileReader::new(&key, BufReader::new(fs::File::open(path)?)).map_err(crypto_io)
    }

    pub fn read_locked_file(
        &self,
        id: &ItemId,
        envelope: &Envelope,
        out: &mut dyn Write,
    ) -> Result<u64> {
        std::io::copy(&mut self.locked_file(id, envelope)?, out).map_err(crypto_io)
    }

    /// Make a sealed item readable again. With `to`, take it out of its locked collections in the
    /// same step: into that collection, or to All. One that was protected before it was locked is
    /// protected again. A protected item that is in no locked collection becomes an ordinary one.
    /// `false` if its file is on another device.
    pub(super) fn unseal_item(&self, id: &ItemId, to: Option<Option<&CategoryId>>) -> Result<bool> {
        let row = super::query_raw(&self.lock(), "WHERE id = ?1", &[&id.0])?;
        let (Some(envelope), Some(item)) = (self.open_locked(id)?, row) else {
            return Ok(true);
        };
        if envelope.secret.is_some() && !item.secret_concealed {
            return self.show_secret(id, &item, envelope, to);
        }
        if item.payload.is_pending() {
            return Ok(false);
        }
        let mut made = Vec::new();
        let written = self.write_unsealed(id, &item, &envelope, to, &mut made);
        if !matches!(written, Ok(true)) {
            for path in &made {
                super::protect::shred_file(path);
                super::remove_blob(path);
            }
            return written;
        }
        self.remove_owned_files(&self.lock(), std::slice::from_ref(&item));
        let event = if item.secret_concealed {
            ShelfEvent::Changed(id.clone())
        } else {
            ShelfEvent::Added(id.clone())
        };
        self.emit([event, ShelfEvent::CountsChanged]);
        Ok(true)
    }

    fn write_unsealed(
        &self,
        id: &ItemId,
        item: &Item,
        envelope: &Envelope,
        to: Option<Option<&CategoryId>>,
        made: &mut Vec<PathBuf>,
    ) -> Result<bool> {
        let decode = |value: &String| STANDARD.decode(value).ok();
        let mut plain = item.clone();
        plain.kind = super::kind_from_str(&envelope.kind).unwrap_or(Kind::File);
        // Its title, app and places are on the row.
        let in_place = item.secret_concealed;
        if !in_place {
            plain.custom_title = envelope.title.clone();
            plain.origin.app = self.envelope_app(envelope)?;
            plain.lane = Lane::Clipboard;
        }
        plain.secret_kind = None;
        plain.secret_concealed = false;
        plain.has_rich = !envelope.formats.is_empty();
        if let Some(name) = &envelope.name {
            let mime = envelope.mime.clone().unwrap_or_default();
            if mime.starts_with("video/") {
                plain.kind = Kind::Video;
            }
            let (path, (size, sha256)) = self.publish_blob(&self.shelf_dir, name, |file| {
                let mut out = Hashing::new(BufWriter::new(file));
                let size = self.read_locked_file(id, envelope, &mut out)?;
                out.flush()?;
                Ok((size, out.digest()))
            })?;
            made.push(path.clone());
            plain.payload = Payload::File {
                path,
                name: name.clone(),
                size,
                mime,
                sha256: Some(sha256),
            };
        } else {
            let text = self.sealed_text(id, envelope)?;
            plain.payload = match plain.kind {
                Kind::Link => Payload::Url(text),
                Kind::Color => Payload::Hex(text),
                _ => Payload::Text(text),
            };
        }
        let thumb = match envelope.thumb.as_ref().and_then(decode) {
            Some(bytes) if plain.kind.has_picture() => {
                let path = self.write_owned_file("thumb.png", &bytes, true)?;
                made.push(path.clone());
                Some(path)
            }
            _ => None,
        };
        let cols = Cols::of(&plain)?;
        let mut conn = self.lock();
        let tx = conn.transaction().db()?;
        leave_locked_places(&tx, id, to)?;
        tx.execute("DELETE FROM item_formats WHERE item_id = ?1", [&id.0])
            .db()?;
        // In All only from the next update on, so that it is also told to the others.
        let changed = tx
            .execute(
                &format!(
                    "UPDATE items SET sealed = 0, lane = iif(lane = 'locked', 'clipboard', lane), kind = ?2, ptype = ?3, text = ?4,
                        file_path = ?5, file_name = ?6, file_size = ?7, mime = ?8, sha256 = ?9,
                        custom_title = ?10, app_name = ?11, thumb = ?12, dedupe_key = ?13, search_body = ?14,
                        is_code = ?15, has_rich = ?16, thumb_bytes = ?17, secret_kind = NULL,
                        secret_concealed = 0, hidden_from_history = iif(?18, hidden_from_history, 1),
                        source_icon_id = iif(?18, source_icon_id, ?19)
                     WHERE id = ?1 AND sealed = 1 AND NOT {}",
                    in_locked("items.id")
                ),
                params![
                    id.0,
                    plain.kind.as_str(),
                    cols.ptype,
                    cols.text,
                    cols.file_path,
                    cols.file_name,
                    cols.file_size,
                    cols.mime,
                    cols.sha256,
                    plain.custom_title,
                    plain.origin.app.as_ref().map(|app| &app.name),
                    thumb.as_ref().map(|path| path.to_string_lossy()),
                    dedupe_key(&plain.payload),
                    search_body(&plain),
                    library::payload_is_code(&plain.payload),
                    plain.has_rich,
                    thumb
                        .as_ref()
                        .and_then(|path| path.metadata().ok())
                        .map(|meta| super::to_db(meta.len())),
                    in_place,
                    super::source_icon_id(&tx, plain.origin.app.as_ref())?,
                ],
            )
            .db()?;
        if changed == 0 {
            return Ok(false);
        }
        for (format, data) in &envelope.formats {
            if let Some(data) = decode(data).filter(|_| matches!(format.as_str(), "html" | "rtf")) {
                tx.execute(
                    "INSERT INTO item_formats(item_id, format, data) VALUES (?1, ?2, ?3)",
                    params![id.0, format, data],
                )
                .db()?;
            }
        }
        if !in_place {
            return_to_places(&tx, id, &envelope.places, !item.hidden_from_history, to)?;
        }
        tx.commit().db()?;
        Ok(true)
    }

    /// Change the text or title of an item in a locked collection.
    pub fn update_locked(
        &self,
        id: &ItemId,
        text: Option<String>,
        title: Option<Option<String>>,
    ) -> Result<()> {
        let vaults = self.vaults()?;
        let vault = vaults.first().ok_or_else(no_key)?;
        let mut envelope = self
            .open_locked_with(id, &vaults)?
            .ok_or_else(|| ShelfError::ItemNotFound(id.0.clone()))?;
        if let Some(title) = title {
            envelope.title = title.filter(|title| !title.trim().is_empty());
        }
        if let Some(text) = text {
            if envelope.name.is_some() || envelope.text.is_none() {
                return Err(ShelfError::InvalidInput(
                    "This item can't be edited. Remove the lock first.".into(),
                ));
            }
            envelope.text = Some(text);
            envelope.formats.clear();
        }
        if envelope.encode()?.len() > MAX_ENVELOPE {
            return Err(ShelfError::InvalidInput("This text is too long".into()));
        }
        let sealed = envelope.seal(vault)?;
        let conn = self.lock();
        let changed = conn
            .execute(
                "UPDATE item_formats SET data = ?2 WHERE item_id = ?1 AND format = 'sealed'",
                params![id.0, sealed],
            )
            .db()?;
        drop(conn);
        if changed == 0 {
            return Err(ShelfError::ItemNotFound(id.0.clone()));
        }
        self.emit([ShelfEvent::Changed(id.clone())]);
        Ok(())
    }

    /// Everything in locked collections with what is in it, for showing it after the unlock.
    /// Also what is hidden already and not sealed yet, without an envelope. The number is of
    /// items this device has no key for.
    pub fn open_locked_items(&self) -> Result<(Vec<LockedItem>, usize)> {
        let vaults = self.vaults()?;
        if vaults.is_empty() {
            return Err(no_key());
        }
        let rows = {
            let conn = self.lock();
            let mut query = conn
                .prepare_cached(&format!(
                    "SELECT {COLS}, sealed, (SELECT data FROM item_formats f
                             WHERE f.item_id = items.id AND f.format = 'sealed')
                     FROM items WHERE lane = 'locked' ORDER BY seq"
                ))
                .db()?;
            let rows = query
                .query_map([], |r| {
                    Ok((
                        super::row_to_item_raw(r)?,
                        r.get::<_, bool>(super::ITEM_COL_COUNT)?,
                        r.get::<_, Option<Vec<u8>>>(super::ITEM_COL_COUNT + 1)?,
                    ))
                })
                .db()?;
            super::collect_decoded(rows).db()?
        };
        let mut unreadable = 0;
        let mut open = Vec::with_capacity(rows.len());
        for (item, sealed, data) in rows {
            let envelope = match data.filter(|_| sealed) {
                Some(data) => match Envelope::open(&data, &vaults) {
                    Ok(Some(envelope)) => Some(envelope),
                    _ => {
                        unreadable += 1;
                        continue;
                    }
                },
                None if sealed => {
                    unreadable += 1;
                    continue;
                }
                None => None,
            };
            open.push(LockedItem { item, envelope });
        }
        Ok((open, unreadable))
    }

    /// Whether this item is in a locked collection.
    pub fn is_locked_item(&self, id: &ItemId) -> bool {
        let conn = self.lock();
        query_one(&conn, "WHERE id = ?1 AND lane = 'locked'", &[&id.0])
            .is_ok_and(|item| item.is_some())
    }
}

/// A locked item keeps only its place in locked collections.
fn leave_open_places(tx: &Connection, id: &ItemId) -> Result<()> {
    tx.execute(
        &format!(
            "DELETE FROM item_categories WHERE item_id = ?1 AND NOT {LOCKED_CATEGORY}item_categories.category_id)"
        ),
        [&id.0],
    )
    .db()?;
    set_category(tx, id)
}

/// With `to`: out of its locked collections, on the way to that collection or to All.
fn leave_locked_places(
    tx: &Connection,
    id: &ItemId,
    to: Option<Option<&CategoryId>>,
) -> Result<()> {
    let Some(to) = to else { return Ok(()) };
    super::check_category(tx, &to.cloned())?;
    tx.execute(
        &format!(
            "DELETE FROM item_categories WHERE item_id = ?1 AND {LOCKED_CATEGORY}item_categories.category_id)"
        ),
        [&id.0],
    )
    .db()?;
    Ok(())
}

/// Put an item back where it was before it was locked, and into `to`.
fn return_to_places(
    tx: &Connection,
    id: &ItemId,
    places: &[String],
    shown: bool,
    to: Option<Option<&CategoryId>>,
) -> Result<()> {
    let target: Option<String> = match to {
        Some(Some(category)) => Some(collection_uid(tx, category)?),
        _ => None,
    };
    for place in places.iter().chain(&target) {
        tx.execute(
            &format!(
                "INSERT OR IGNORE INTO item_categories(item_id, category_id, added_at)
                 SELECT ?1, c.id, MAX(COALESCE((SELECT MAX(added_at) FROM item_categories WHERE category_id = c.id), 0) + 1, ?3)
                 FROM categories c WHERE c.sync_uid = ?2 AND NOT {LOCKED_CATEGORY}c.id)"
            ),
            params![id.0, place, super::now_ms_db()],
        )
        .db()?;
    }
    // It is always somewhere, or nobody would find it again.
    let in_all = to == Some(None) || shown || places.iter().any(|place| place == "all");
    tx.execute(
        "UPDATE items SET hidden_from_history = 0 WHERE id = ?1 AND (?2
             OR NOT EXISTS (SELECT 1 FROM item_categories WHERE item_id = ?1))",
        params![id.0, in_all],
    )
    .db()?;
    set_category(tx, id)
}

fn set_category(tx: &Connection, id: &ItemId) -> Result<()> {
    tx.execute(
        "UPDATE items SET category = (SELECT min(category_id) FROM item_categories WHERE item_id = ?1)
         WHERE id = ?1",
        [&id.0],
    )
    .db()?;
    Ok(())
}

macro_rules! bare {
    () => {
        "thumb = NULL, thumb_bytes = NULL,
    link_present = 0, link_title = NULL, link_image = NULL, link_fetched_at = NULL,
    link_description = NULL, link_image_kind = 0, link_favicon = NULL, link_image_bytes = NULL,
    dedupe_key = NULL, is_code = 0, has_rich = 0, expires_at = NULL"
    };
}
/// Everything of a row that would tell what is in the box.
const BARE: &str = bare!();
/// In a locked collection also everything that would tell what the item is.
const CLEARED: &str = concat!(
    bare!(),
    ", lane = 'locked', custom_title = NULL, app_name = NULL, app_key = NULL,
    source_icon_id = NULL"
);

pub(super) fn is_sealed(conn: &Connection, id: &str) -> Result<bool> {
    conn.prepare_cached("SELECT sealed FROM items WHERE id = ?1")
        .db()?
        .query_row([id], |r| r.get(0))
        .db()
}

/// After sync wrote the content of a row: the rest of the row follows.
pub(super) fn mark_sealed(
    conn: &Connection,
    id: &str,
    sealed: bool,
    app: Option<&str>,
) -> Result<()> {
    if sealed {
        conn.execute(
            &format!(
                "UPDATE items SET sealed = 1, secret_concealed = 0, secret_kind = NULL, search_body = '', {CLEARED}, sync_touch = sync_touch + 1,
                    file_name = iif(ptype = 'text', NULL, 'Locked file'),
                    mime = iif(ptype = 'text', NULL, 'application/octet-stream')
                 WHERE id = ?1"
            ),
            [id],
        )
    } else {
        conn.execute(
            &format!(
                "UPDATE items SET sealed = 0, secret_concealed = 0, secret_kind = NULL, app_name = ?2,
                     sync_touch = sync_touch + 1,
                     lane = CASE WHEN {} THEN 'locked' ELSE 'clipboard' END
                 WHERE id = ?1",
                in_locked("items.id")
            ),
            params![id, app],
        )
    }
    .db()?;
    Ok(())
}

/// After sync wrote a protected item: it is shown by its title and kind only.
pub(super) fn mark_secret(
    conn: &Connection,
    item: &Item,
    secret: SecretKind,
    app: Option<&str>,
) -> Result<()> {
    let mut shown = item.clone();
    shown.secret_kind = Some(secret);
    shown.secret_concealed = true;
    conn.execute(
        &format!(
            "UPDATE items SET sealed = 1, secret_concealed = 1, secret_kind = ?2, search_body = ?3,
                 app_name = ?4, kind = 'text', {BARE}, sync_touch = sync_touch + 1,
                 file_name = iif(ptype = 'text', NULL, 'Locked file'),
                 mime = iif(ptype = 'text', NULL, 'application/octet-stream'),
                 lane = CASE WHEN {} THEN 'locked' ELSE 'clipboard' END
             WHERE id = ?1",
            in_locked("items.id")
        ),
        params![item.id.0, secret.as_str(), super::search_body(&shown), app],
    )
    .db()?;
    Ok(())
}

/// Another device sealed an item whose encrypted file is not here yet. Returns whether it was
/// visible until now.
pub(super) fn hide_item(
    conn: &Connection,
    id: &str,
    categories: &BTreeSet<String>,
) -> Result<bool> {
    for category in categories {
        conn.execute(
            "INSERT OR IGNORE INTO item_categories(item_id, category_id, added_at) VALUES (?1, ?2, ?3)",
            params![id, category, super::now_ms_db()],
        )
        .db()?;
    }
    let changed = conn
        .execute(
            "UPDATE items SET lane = 'locked', hidden_from_history = 1, sync_touch = sync_touch + 1
             WHERE id = ?1 AND (lane != 'locked' OR hidden_from_history = 0)",
            [id],
        )
        .db()?;
    Ok(changed != 0)
}

/// The key in a field of the `vault` record, or `None` if it is not one.
pub(super) fn vault_key(name: &str, value: &str) -> Option<KeyPair> {
    let id = name.strip_prefix("key:")?;
    let secret = zeroize::Zeroizing::new(STANDARD.decode(value).ok()?);
    KeyPair::from_secret(&secret)
        .ok()
        .filter(|key| key.id() == id)
}

/// Drop what must not stay next to a sealed box: title, app and the fingerprints of the content.
pub(super) fn forget_plain(conn: &Connection, uid: &str) -> Result<()> {
    // The same stamp with a value that wins over every title, so that devices agree.
    conn.execute(
        "UPDATE library_fields SET value = 'null'
         WHERE kind = 1 AND uid = ?1 AND field = 'title' AND value != 'null'",
        [uid],
    )
    .db()?;
    conn.execute(
        "DELETE FROM library_fields WHERE kind = 1 AND uid = ?1 AND field = 'app'",
        [uid],
    )
    .db()?;
    forget_keys(conn, uid)
}

/// The fingerprints of the content, which would confirm a guess.
pub(super) fn forget_keys(conn: &Connection, uid: &str) -> Result<()> {
    conn.execute(
        "DELETE FROM library_keys WHERE kind = 1 AND uid = ?1",
        [uid],
    )
    .db()?;
    Ok(())
}

fn wire_kind(kind: Kind) -> String {
    match kind {
        Kind::Video => "file",
        kind => kind.as_str(),
    }
    .into()
}

/// A readable copy that is overwritten and removed as soon as it is not needed.
struct Shredded(PathBuf);

impl Drop for Shredded {
    fn drop(&mut self) {
        super::protect::shred_file(&self.0);
        let _ = fs::remove_file(&self.0);
        if let Some(folder) = self.0.parent() {
            let _ = fs::remove_dir(folder);
        }
    }
}

fn small_picture(path: &std::path::Path) -> Option<Vec<u8>> {
    #[cfg(feature = "thumbnails")]
    {
        crate::thumbs::compact_thumbnail(path, MAX_THUMB).ok()
    }
    #[cfg(not(feature = "thumbnails"))]
    {
        fs::read(path).ok().filter(|bytes| bytes.len() <= MAX_THUMB)
    }
}

struct Hashing<W> {
    to: W,
    digest: sha2::Sha256,
}

impl<W> Hashing<W> {
    fn new(to: W) -> Self {
        Self {
            to,
            digest: sha2::Digest::new(),
        }
    }

    fn digest(self) -> String {
        vault::hex(&sha2::Digest::finalize(self.digest))
    }
}

impl<W: Write> Write for Hashing<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.to.write(buf)?;
        sha2::Digest::update(&mut self.digest, &buf[..n]);
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.to.flush()
    }
}

#[cfg(test)]
#[path = "locked_tests.rs"]
mod tests;

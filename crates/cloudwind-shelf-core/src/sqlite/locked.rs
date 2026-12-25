//! Locked collections in the store (docs/LOCKED_COLLECTIONS.md).
//!
//! An item in a locked collection is in [`Lane::Locked`], which no list, count or search shows.
//! Triggers move it there as soon as the membership or the lock arrives, so it is hidden before
//! it is sealed. `items.sealed` tells whether the row holds only ciphertext: the box in
//! `item_formats` and, for files, an encrypted file. [`SqliteStore::settle_collection`]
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
    SqliteStore, COLS,
};
use crate::{
    error::{Result, ShelfError},
    model::{CategoryId, Item, ItemId, Kind, Lane, Payload, SourceApp},
    protected::{ProtectedPayload, ProtectedType},
    secrets::SecretKind,
    store::{ItemStore, ShelfEvent},
    vault::{
        self, seal_for, vault_purpose, Envelope, EnvelopeLink, FileKey, FileReader, KeyPair,
        MAX_ENVELOPE,
    },
};

/// The pseudo collection that carries the keys.
pub(super) const VAULT: &str = "vault";
pub(super) const FIELD: &str = "vault:";
/// Format name of the box in `item_formats`.
pub(super) const SEALED: &str = "sealed";
const KEY_META: &str = "vault.key:";
const BOX_META: &str = "vault.box";
const MAX_THUMB: usize = 32 * 1024;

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
             WHERE lane = 'locked' AND sealed = 0 AND {which} AND NOT {};",
            in_locked("items.id")
        )
    };
    let members = "id IN (SELECT ic.item_id FROM item_categories ic JOIN categories c ON c.id = ic.category_id
                          WHERE c.sync_uid = new.uid)";
    schema::ensure_sealed(tx)?;
    tx.execute_batch(&format!(
        "CREATE INDEX items_locked ON items(sealed) WHERE lane = 'locked';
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

/// What a device may still do with the keys of locked collections.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VaultStatus {
    /// This device can open locked collections.
    pub has_key: bool,
    /// Some device made a vault, so locked collections may exist.
    pub exists: bool,
    /// A recovery code exists.
    pub has_code: bool,
    /// Devices with a published key that cannot open them yet: id and `<key>.<signature>`.
    pub waiting: Vec<(String, String)>,
}

/// An item in a locked collection. Without an envelope it is not sealed yet.
pub struct LockedItem {
    pub item: Item,
    pub envelope: Option<zeroize::Zeroizing<Envelope>>,
}

fn not_allowed() -> ShelfError {
    ShelfError::InvalidInput(
        "This device can't open locked collections yet. Open one on your other device and allow this one."
            .into(),
    )
}

fn crypto_io(err: std::io::Error) -> ShelfError {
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

/// Whether a row must not leave this device yet: readable content that this device will seal.
pub(super) fn withheld(conn: &Connection, uid: &str) -> Result<bool> {
    conn.prepare_cached(
        "SELECT EXISTS (SELECT 1 FROM items WHERE sync_uid = ?1 AND lane = 'locked' AND sealed = 0)
            AND EXISTS (SELECT 1 FROM meta WHERE substr(key, 1, 10) = 'vault.key:')",
    )
    .db()?
    .query_row([uid], |r| r.get(0))
    .db()
}

impl SqliteStore {
    fn vault_fields(&self) -> Result<BTreeMap<String, String>> {
        let conn = self.lock();
        let mut query = conn
            .prepare_cached(
                "SELECT substr(field, 7), json_extract(value, '$') FROM library_fields
                 WHERE kind = 0 AND uid = 'vault'",
            )
            .db()?;
        let rows = query.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).db()?;
        rows.collect::<rusqlite::Result<_>>().db()
    }

    fn put_vault_fields(&self, fields: &[(String, String)]) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction().db()?;
        for (name, value) in fields {
            let value = serde_json::Value::from(value.as_str()).to_string();
            schema::stamp_category_field(&tx, VAULT, &format!("{FIELD}{name}"), &value)?;
        }
        tx.commit().db()?;
        drop(conn);
        self.emit([ShelfEvent::CountsChanged]);
        Ok(())
    }

    fn keep_key(&self, meta: &str, key: &KeyPair) -> Result<()> {
        let sealed = STANDARD.encode(self.current_sealer()?.seal(&key.secret())?);
        super::schema::set_meta(&self.lock(), meta, &sealed).db()
    }

    fn kept_keys(&self, prefix: &str) -> Result<Vec<KeyPair>> {
        let stored: Vec<String> = {
            let conn = self.lock();
            let mut query = conn
                .prepare_cached(
                    "SELECT value FROM meta WHERE substr(key, 1, length(?1)) = ?1 ORDER BY key",
                )
                .db()?;
            let rows = query.query_map([prefix], |r| r.get(0)).db()?;
            rows.collect::<rusqlite::Result<_>>().db()?
        };
        if stored.is_empty() {
            return Ok(Vec::new());
        }
        let sealer = self.current_sealer()?;
        stored
            .iter()
            .map(|sealed| {
                let sealed = STANDARD
                    .decode(sealed)
                    .map_err(|err| ShelfError::Other(err.into()))?;
                KeyPair::from_secret(&zeroize::Zeroizing::new(sealer.unseal(&sealed)?))
            })
            .collect()
    }

    /// The vaults this device can open, smallest id first.
    pub fn vaults(&self) -> Result<Vec<KeyPair>> {
        self.kept_keys(KEY_META)
    }

    fn vault_ids(&self) -> Result<Vec<String>> {
        let conn = self.lock();
        let mut query = conn
            .prepare_cached(
                "SELECT substr(key, 11) FROM meta WHERE substr(key, 1, 10) = 'vault.key:' ORDER BY key",
            )
            .db()?;
        let rows = query.query_map([], |r| r.get(0)).db()?;
        rows.collect::<rusqlite::Result<_>>().db()
    }

    fn has_vault(&self) -> Result<bool> {
        self.lock()
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM meta WHERE substr(key, 1, 10) = 'vault.key:')",
                [],
                |r| r.get(0),
            )
            .db()
    }

    /// Publish the key with which this device receives vaults, and take the ones already sent.
    /// `sign` signs the text of the contract with the device's own key. Returns whether anything
    /// changed. Cheap when nothing did, so it can run after every sync.
    pub fn vault_join(&self, me: &str, sign: impl FnOnce(&str) -> Result<String>) -> Result<bool> {
        let fields = self.vault_fields()?;
        let kept = self.kept_keys(BOX_META)?;
        let mut changed = false;
        let key = match kept.into_iter().next() {
            Some(key) => key,
            None => {
                let key = KeyPair::generate();
                self.keep_key(BOX_META, &key)?;
                key
            }
        };
        let public = STANDARD.encode(key.public());
        let field = format!("box:{me}");
        if !fields
            .get(&field)
            .is_some_and(|value| value.split('.').next() == Some(&public))
        {
            let signature = sign(&format!("slipstream-box-key/1\n{me}\n{public}"))?;
            self.put_vault_fields(&[(field, format!("{public}.{signature}"))])?;
            changed = true;
        }
        let here = self.vault_ids()?;
        for (name, value) in &fields {
            let Some(vault) = name
                .strip_prefix("wrap:")
                .and_then(|rest| rest.split_once(':'))
                .filter(|(_, member)| *member == me)
                .map(|(vault, _)| vault)
            else {
                continue;
            };
            if here.iter().any(|id| id == vault) {
                continue;
            }
            let opened = STANDARD
                .decode(value)
                .ok()
                .and_then(|sealed| key.open(&vault_purpose(vault, me), &sealed).ok())
                .and_then(|secret| KeyPair::from_secret(&secret).ok())
                .filter(|pair| pair.id() == vault);
            if let Some(pair) = opened {
                self.keep_key(&format!("{KEY_META}{vault}"), &pair)?;
                changed = true;
            }
        }
        if changed {
            self.emit([ShelfEvent::CountsChanged]);
        }
        Ok(changed)
    }

    /// Changes whenever a key of the group does.
    pub fn vault_version(&self) -> Result<(u64, String)> {
        self.lock()
            .query_row(
                "SELECT count(*), COALESCE(max(stamp), '') FROM library_fields WHERE kind = 0 AND uid = 'vault'",
                [],
                |r| Ok((r.get::<_, i64>(0)? as u64, r.get(1)?)),
            )
            .db()
    }

    /// The keys with which members receive vaults, as they published them.
    pub fn vault_boxes(&self) -> Result<Vec<(String, String)>> {
        Ok(self
            .vault_fields()?
            .into_iter()
            .filter_map(|(name, value)| Some((name.strip_prefix("box:")?.to_owned(), value)))
            .collect())
    }

    pub fn vault_status(&self) -> Result<VaultStatus> {
        let fields = self.vault_fields()?;
        let here = self.vault_ids()?;
        let waiting = fields
            .iter()
            .filter(|(_, value)| !value.is_empty())
            .filter_map(|(name, value)| Some((name.strip_prefix("box:")?, value)))
            .filter(|(member, _)| {
                here.iter()
                    .any(|vault| !fields.contains_key(&format!("wrap:{vault}:{member}")))
            })
            .map(|(member, value)| (member.to_owned(), value.clone()))
            .collect();
        Ok(VaultStatus {
            has_key: !here.is_empty(),
            exists: !here.is_empty() || fields.keys().any(|name| name.starts_with("wrap:")),
            has_code: fields.keys().any(|name| name.starts_with("code:")),
            waiting,
        })
    }

    /// Give members the vaults of this device. `members` are ids with their verified public keys.
    pub fn vault_allow(&self, members: &[(String, Vec<u8>)]) -> Result<()> {
        let fields = self.vault_fields()?;
        let mut added = Vec::new();
        for vault in self.vaults()? {
            let id = vault.id();
            for (member, public) in members {
                let field = format!("wrap:{id}:{member}");
                if !fields.contains_key(&field) {
                    let sealed = seal_for(public, &vault_purpose(&id, member), &vault.secret())?;
                    added.push((field, STANDARD.encode(sealed)));
                }
            }
        }
        if !added.is_empty() {
            self.put_vault_fields(&added)?;
        }
        Ok(())
    }

    /// Make the vault if this device has none. `members` as in [`Self::vault_allow`], this device
    /// included. Returns the recovery code when it made one.
    pub fn vault_create(
        &self,
        members: &[(String, Vec<u8>)],
    ) -> Result<Option<zeroize::Zeroizing<String>>> {
        let status = self.vault_status()?;
        if status.has_key {
            return Ok(None);
        }
        if status.exists {
            return Err(not_allowed());
        }
        let vault = KeyPair::generate();
        self.keep_key(&format!("{KEY_META}{}", vault.id()), &vault)?;
        self.vault_allow(members)?;
        self.vault_new_code().map(Some)
    }

    /// Replace the recovery code. The old one stops working.
    pub fn vault_new_code(&self) -> Result<zeroize::Zeroizing<String>> {
        let code = vault::new_code();
        let fields = self
            .vaults()?
            .iter()
            .map(|vault| {
                let sealed = vault::seal_with_code(vault, &code)?;
                Ok((format!("code:{}", vault.id()), STANDARD.encode(sealed)))
            })
            .collect::<Result<Vec<_>>>()?;
        if fields.is_empty() {
            return Err(not_allowed());
        }
        self.put_vault_fields(&fields)?;
        Ok(code)
    }

    /// Get the vaults back with the recovery code. `false` if the code is wrong.
    pub fn vault_recover(&self, code: &str, me: Option<(String, Vec<u8>)>) -> Result<bool> {
        let mut found = false;
        for (name, value) in self.vault_fields()? {
            let Some(id) = name.strip_prefix("code:") else {
                continue;
            };
            let opened = STANDARD
                .decode(value)
                .ok()
                .and_then(|sealed| vault::open_with_code(id, &sealed, code));
            if let Some(vault) = opened {
                self.keep_key(&format!("{KEY_META}{id}"), &vault)?;
                found = true;
            }
        }
        if found {
            self.vault_allow(me.as_slice())?;
            self.emit([ShelfEvent::CountsChanged]);
        }
        Ok(found)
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
            return Err(not_allowed());
        }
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
    /// never comes back into All by this.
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
        self.set_category_locked(id, false)?;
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
                       AND CASE sealed WHEN 0 THEN {locked} ELSE NOT {locked} AND (hidden_from_history = 0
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

    /// Earlier versions of rows stay in unused parts of pages until the file is rewritten.
    fn purge(&self) {
        if self.purge_due.swap(false, Ordering::Relaxed) {
            let conn = self.lock();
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
        let state: Option<(bool, bool)> = self
            .lock()
            .query_row(
                &format!(
                    "SELECT sealed, {} FROM items WHERE id = ?1",
                    in_locked("items.id")
                ),
                [&id.0],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .db()?;
        match state {
            Some((false, true)) if self.has_vault()? => self.seal_item(id),
            Some((true, false)) if self.has_vault()? => self.unseal_item(id, None),
            Some((sealed, locked)) => Ok(sealed == locked),
            None => Ok(true),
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
        if self.sealed_box(id)?.is_some() {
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

    pub(super) fn sealed_box(&self, id: &ItemId) -> Result<Option<Vec<u8>>> {
        self.lock()
            .prepare_cached(
                "SELECT f.data FROM item_formats f JOIN items i ON i.id = f.item_id
                 WHERE f.item_id = ?1 AND f.format = 'sealed' AND i.sealed = 1",
            )
            .db()?
            .query_row([&id.0], |r| r.get(0))
            .optional()
            .db()
    }

    /// Fail before anything is put into a locked collection that this device cannot encrypt for.
    pub(super) fn check_can_lock(&self, category: &CategoryId) -> Result<()> {
        if self.category_locked(category) && !self.has_vault()? {
            return Err(not_allowed());
        }
        Ok(())
    }

    fn seal_item(&self, id: &ItemId) -> Result<bool> {
        let vaults = self.vaults()?;
        let vault = vaults.first().ok_or_else(not_allowed)?;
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
        let mut places: Vec<String> = (!item.hidden_from_history)
            .then(|| "all".to_owned())
            .into_iter()
            .collect();
        {
            let conn = self.lock();
            let mut query = conn
                .prepare_cached(&format!(
                    "SELECT c.sync_uid FROM item_categories m JOIN categories c ON c.id = m.category_id
                     WHERE m.item_id = ?1 AND NOT {LOCKED_CATEGORY}c.id) ORDER BY 1"
                ))
                .db()?;
            let rows = query.query_map([&id.0], |r| r.get(0)).db()?;
            places.extend(rows.collect::<rusqlite::Result<Vec<String>>>().db()?);
        }
        let thumb = item
            .thumb
            .as_ref()
            .and_then(|path| small_picture(path))
            .map(|bytes| STANDARD.encode(bytes));
        let mut envelope = zeroize::Zeroizing::new(Envelope {
            v: 1,
            kind: wire_kind(item.kind),
            title: item.custom_title.clone(),
            app: item.origin.app.as_ref().map(|app| app.name.clone()),
            thumb,
            link: item.link_meta.as_ref().map(|link| EnvelopeLink {
                title: link.title.clone(),
                description: link.description.clone(),
            }),
            places,
            secret: item.secret_concealed,
            ..Envelope::default()
        });
        let rich = if let Some(plain) = &mut protected {
            envelope.kind = wire_kind(if plain.enveloped {
                plain.kind
            } else {
                crate::detect_kind(&plain.text)
            });
            if envelope.title.is_none() && !plain.enveloped {
                // Its name was the kind of secret, which only this device knows.
                envelope.title = item.secret_kind.map(|kind| kind.label().to_owned());
            }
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
                let path = self.decrypt_protected_file_to(id, &self.shelf_dir)?;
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
        let written = self.with_secure_delete(|conn| {
            let tx = conn.transaction().db()?;
            let changed = tx
                .execute(
                    &format!(
                        "UPDATE items SET sealed = 1, kind = ?2, ptype = ?2, text = ?3, file_path = ?4,
                            file_size = ?5, sha256 = ?6, secret_concealed = 0, hidden_from_history = 1,
                            file_name = iif(?4 IS NULL, NULL, 'Locked file'),
                            mime = iif(?4 IS NULL, NULL, 'application/octet-stream'), {CLEARED}
                         WHERE id = ?1 AND sealed = 0 AND text IS ?7 AND file_path IS ?8 AND custom_title IS ?9
                           AND (SELECT s.sealed FROM item_secrets s WHERE s.item_id = ?1) IS ?10 AND {}",
                        in_locked("items.id")
                    ),
                    params![
                        id.0,
                        if file.is_some() { "file" } else { "text" },
                        file.is_none().then_some(""),
                        path,
                        file.as_ref().map(|(_, size, _)| super::to_db(*size)),
                        file.as_ref().map(|(.., sha256)| sha256),
                        old.text,
                        old.file_path,
                        item.custom_title,
                        protected_row,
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
            tx.execute(
                &format!(
                    "DELETE FROM item_categories WHERE item_id = ?1 AND NOT {LOCKED_CATEGORY}item_categories.category_id)"
                ),
                [&id.0],
            )
            .db()?;
            tx.execute(
                "UPDATE items SET category = (SELECT min(category_id) FROM item_categories WHERE item_id = ?1)
                 WHERE id = ?1",
                [&id.0],
            )
            .db()?;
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
            if let Some(uid) = uid {
                forget_plain(&tx, &uid)?;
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
        self.emit([ShelfEvent::Removed(id.clone()), ShelfEvent::CountsChanged]);
        Ok(true)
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
        let Some(sealed) = self.sealed_box(id)? else {
            return Ok(None);
        };
        Envelope::open(&sealed, vaults)?
            .map(Some)
            .ok_or_else(not_allowed)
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
    /// same step: into that collection, or to All. `false` if its file is on another device.
    pub(super) fn unseal_item(&self, id: &ItemId, to: Option<Option<&CategoryId>>) -> Result<bool> {
        let (Some(envelope), Some(item)) = (self.open_locked(id)?, self.try_get_item(id)?) else {
            return Ok(true);
        };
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
        self.emit([ShelfEvent::Added(id.clone()), ShelfEvent::CountsChanged]);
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
        plain.custom_title = envelope.title.clone();
        plain.origin.app = envelope.app.clone().map(|name| SourceApp {
            name,
            icon_png: None,
            key: None,
        });
        plain.lane = Lane::Clipboard;
        plain.has_rich = !envelope.formats.is_empty();
        let mut protected = None;
        if let Some(name) = &envelope.name {
            let mime = envelope.mime.clone().unwrap_or_default();
            if mime.starts_with("video/") {
                plain.kind = Kind::Video;
            }
            if envelope.secret {
                let mut payload =
                    ProtectedPayload::text(ProtectedType::File, plain.kind, String::new());
                payload.file_name = name.clone();
                payload.mime = mime;
                let (key, size) = self.protect_stream(id, name, || {
                    self.locked_file(id, envelope)
                        .map_err(std::io::Error::other)
                })?;
                made.push(self.sealed_blob_path(id));
                payload.size = size;
                payload.file_key = Some(key);
                protected = Some((payload, SecretKind::ProtectedFile));
            } else {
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
            }
        } else {
            let text = match &envelope.text {
                Some(text) => text.clone(),
                None => {
                    let mut bytes = Vec::new();
                    self.read_locked_file(id, envelope, &mut bytes)?;
                    String::from_utf8(bytes)
                        .map_err(|_| crypto_io(std::io::ErrorKind::InvalidData.into()))?
                }
            };
            plain.payload = match plain.kind {
                Kind::Link => Payload::Url(text),
                Kind::Color => Payload::Hex(text),
                _ => Payload::Text(text),
            };
            if envelope.secret {
                let (ptype, kind) = match plain.payload {
                    Payload::Url(_) => (ProtectedType::Url, SecretKind::ProtectedLink),
                    Payload::Hex(_) => (ProtectedType::Hex, SecretKind::ProtectedNote),
                    _ => (ProtectedType::Text, SecretKind::ProtectedNote),
                };
                let text = plain.payload.as_text().unwrap_or_default().to_owned();
                protected = Some((ProtectedPayload::text(ptype, plain.kind, text), kind));
            }
        }
        let mut sealed_secret = None;
        if let Some((mut payload, kind)) = protected {
            payload.html = envelope.formats.get("html").and_then(decode);
            payload.rtf = envelope.formats.get("rtf").and_then(decode);
            sealed_secret = Some(self.current_sealer()?.seal(&payload.encode())?);
            plain.kind = Kind::Text;
            plain.payload = Payload::Text(String::new());
            plain.secret_kind = Some(kind);
            plain.secret_concealed = true;
            plain.has_rich = false;
        }
        let secret = plain.secret_concealed;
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
        if let Some(to) = to {
            super::check_category(&tx, &to.cloned())?;
            tx.execute(
                &format!(
                    "DELETE FROM item_categories WHERE item_id = ?1 AND {LOCKED_CATEGORY}item_categories.category_id)"
                ),
                [&id.0],
            )
            .db()?;
        }
        tx.execute("DELETE FROM item_formats WHERE item_id = ?1", [&id.0])
            .db()?;
        // In All only from the next update on, so that it is also told to the others.
        let changed = tx
            .execute(
                &format!(
                    "UPDATE items SET sealed = 0, lane = 'clipboard', kind = ?2, ptype = ?3, text = ?4,
                        file_path = ?5, file_name = ?6, file_size = ?7, mime = ?8, sha256 = ?9,
                        custom_title = ?10, app_name = ?11, thumb = ?12, dedupe_key = ?13, search_body = ?14,
                        is_code = ?15, has_rich = ?16, thumb_bytes = ?17, secret_kind = ?18,
                        secret_concealed = ?19, hidden_from_history = 1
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
                    envelope.app,
                    thumb.as_ref().map(|path| path.to_string_lossy()),
                    if secret { None } else { dedupe_key(&plain.payload) },
                    search_body(&plain),
                    !secret && library::payload_is_code(&plain.payload),
                    plain.has_rich,
                    thumb
                        .as_ref()
                        .and_then(|path| path.metadata().ok())
                        .map(|meta| super::to_db(meta.len())),
                    plain.secret_kind.map(|kind| kind.as_str()),
                    secret,
                ],
            )
            .db()?;
        if changed == 0 {
            return Ok(false);
        }
        if let Some(sealed) = sealed_secret {
            tx.execute(
                "INSERT OR REPLACE INTO item_secrets(item_id, sealed) VALUES (?1, ?2)",
                params![id.0, sealed],
            )
            .db()?;
        } else {
            for (format, data) in &envelope.formats {
                if let Some(data) =
                    decode(data).filter(|_| matches!(format.as_str(), "html" | "rtf"))
                {
                    tx.execute(
                        "INSERT INTO item_formats(item_id, format, data) VALUES (?1, ?2, ?3)",
                        params![id.0, format, data],
                    )
                    .db()?;
                }
            }
        }
        let target: Option<String> = match to {
            Some(Some(category)) => Some(collection_uid(&tx, category)?),
            _ => None,
        };
        for place in envelope.places.iter().chain(&target) {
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
        let in_all = to == Some(None)
            || !item.hidden_from_history
            || envelope.places.iter().any(|place| place == "all");
        tx.execute(
            "UPDATE items SET hidden_from_history = 0 WHERE id = ?1 AND (?2
                 OR NOT EXISTS (SELECT 1 FROM item_categories WHERE item_id = ?1))",
            params![id.0, in_all],
        )
        .db()?;
        tx.execute(
            "UPDATE items SET category = (SELECT min(category_id) FROM item_categories WHERE item_id = ?1)
             WHERE id = ?1",
            [&id.0],
        )
        .db()?;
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
        let vault = vaults.first().ok_or_else(not_allowed)?;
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
            return Err(not_allowed());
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
                        super::row_to_item(r)?,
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

/// Everything of a row that would tell what is in the box.
const CLEARED: &str = "lane = 'locked', custom_title = NULL,
    app_name = NULL, app_key = NULL, source_icon_id = NULL, thumb = NULL, thumb_bytes = NULL,
    link_present = 0, link_title = NULL, link_image = NULL, link_fetched_at = NULL,
    link_description = NULL, link_image_kind = 0, link_favicon = NULL, link_image_bytes = NULL,
    dedupe_key = NULL, is_code = 0, has_rich = 0, search_body = '', secret_kind = NULL, expires_at = NULL";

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
                "UPDATE items SET sealed = 1, {CLEARED}, sync_touch = sync_touch + 1,
                    file_name = iif(ptype = 'text', NULL, 'Locked file'),
                    mime = iif(ptype = 'text', NULL, 'application/octet-stream')
                 WHERE id = ?1"
            ),
            [id],
        )
    } else {
        conn.execute(
            &format!(
                "UPDATE items SET sealed = 0, app_name = ?2, sync_touch = sync_touch + 1,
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

pub(super) fn vault_field(name: &str) -> bool {
    let id = |s: &str| {
        !s.is_empty()
            && s.len() <= 64
            && s.bytes()
                .all(|b| b.is_ascii_digit() || b.is_ascii_lowercase() || b == b'-')
    };
    match name.split_once(':') {
        Some(("box", member)) => id(member),
        Some(("code", vault)) => id(vault),
        Some(("wrap", rest)) => rest
            .split_once(':')
            .is_some_and(|(vault, member)| id(vault) && id(member)),
        _ => false,
    }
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

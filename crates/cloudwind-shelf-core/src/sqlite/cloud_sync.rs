use std::collections::{BTreeSet, HashSet};

use super::*;

pub(super) fn migrate_v22(tx: &rusqlite::Transaction<'_>) -> Result<()> {
    super::cloud_drive::migrate(tx)?;
    tx.execute_batch(
        "CREATE TABLE cloud_state (id INTEGER PRIMARY KEY CHECK(id = 1), writer TEXT NOT NULL, token TEXT, device TEXT, view_rev INTEGER NOT NULL DEFAULT 0);
         CREATE TRIGGER cloud_view_privacy AFTER UPDATE OF shared ON categories
         WHEN old.shared != new.shared BEGIN UPDATE cloud_state SET view_rev = view_rev + 1; END;
         CREATE TABLE cloud_inventory (
             key TEXT PRIMARY KEY, bytes INTEGER NOT NULL, modified INTEGER NOT NULL,
             writer TEXT, unused_since INTEGER
         ) WITHOUT ROWID;
         CREATE INDEX cloud_inventory_writer ON cloud_inventory(writer, modified);
         CREATE TABLE cloud_writes (
             key TEXT PRIMARY KEY, bucket INTEGER NOT NULL, digest TEXT NOT NULL, checksum TEXT NOT NULL, phase INTEGER NOT NULL
         ) WITHOUT ROWID;
         CREATE INDEX cloud_writes_bucket ON cloud_writes(bucket);
         CREATE TABLE cloud_coverage (
             kind INTEGER NOT NULL, uid TEXT NOT NULL, digest TEXT, own_digest TEXT, own INTEGER NOT NULL DEFAULT 0,
             rescue INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(kind, uid)
         ) WITHOUT ROWID;
         CREATE TABLE cloud_refs (hash TEXT PRIMARY KEY) WITHOUT ROWID;
         CREATE TABLE cloud_rows (
             kind INTEGER NOT NULL, uid TEXT NOT NULL, digest TEXT NOT NULL, bucket INTEGER NOT NULL,
             first INTEGER NOT NULL, last INTEGER NOT NULL, local INTEGER NOT NULL, present INTEGER NOT NULL,
             selected INTEGER NOT NULL DEFAULT 0, over_limit INTEGER NOT NULL DEFAULT 0, hash TEXT, size INTEGER, PRIMARY KEY(kind, uid)
         ) WITHOUT ROWID;
         CREATE INDEX cloud_rows_bucket ON cloud_rows(bucket, selected, uid);
         CREATE INDEX cloud_rows_size ON cloud_rows(size, uid) WHERE hash IS NOT NULL;
         CREATE INDEX cloud_rows_hash ON cloud_rows(hash) WHERE hash IS NOT NULL;",
    ).db()
}

pub(super) fn migrate_v23(tx: &rusqlite::Transaction<'_>) -> Result<()> {
    // Retain writer identity and in-flight writes. The inventory, coverage, and work
    // queues can all be reconstructed from the library and a fresh cloud listing.
    tx.execute_batch(
        "DROP TRIGGER IF EXISTS cloud_view_privacy;
         DROP TRIGGER IF EXISTS cloud_capture_object_insert;
         DROP TRIGGER IF EXISTS cloud_capture_object_update;
         DROP TRIGGER IF EXISTS cloud_capture_object_delete;
         DROP TRIGGER IF EXISTS cloud_capture_visibility;
         DROP TRIGGER IF EXISTS cloud_capture_collection_delete;
         DROP TABLE IF EXISTS cloud_dirty;
         DROP TABLE IF EXISTS cloud_rebuild;
         DROP TABLE IF EXISTS cloud_file_errors;
         DROP TABLE cloud_refs;
         DROP TABLE cloud_inventory;
         DROP TABLE cloud_coverage;
         DROP TABLE cloud_rows;
         UPDATE cloud_state SET token = NULL;
         CREATE TABLE cloud_collection_view (id INTEGER PRIMARY KEY CHECK(id = 1), digest TEXT NOT NULL);
         CREATE TABLE cloud_inventory (
             key TEXT PRIMARY KEY, bytes INTEGER NOT NULL, modified INTEGER NOT NULL,
             writer TEXT, bucket INTEGER, health INTEGER NOT NULL DEFAULT 0,
             device TEXT, aliases INTEGER NOT NULL DEFAULT 0, unused_since INTEGER
         ) WITHOUT ROWID;
         CREATE INDEX cloud_inventory_writer ON cloud_inventory(writer, modified);
         CREATE INDEX cloud_inventory_bucket ON cloud_inventory(bucket, key);
         CREATE INDEX cloud_inventory_health ON cloud_inventory(health) WHERE health != 0;
         CREATE TABLE cloud_file_usage (bytes INTEGER NOT NULL);
         INSERT INTO cloud_file_usage VALUES (0);
         CREATE TRIGGER cloud_file_usage_insert AFTER INSERT ON cloud_inventory
         WHEN new.bucket IS NULL BEGIN
             UPDATE cloud_file_usage SET bytes = bytes + new.bytes;
         END;
         CREATE TRIGGER cloud_file_usage_update AFTER UPDATE OF bytes ON cloud_inventory
         WHEN new.bucket IS NULL AND new.bytes != old.bytes BEGIN
             UPDATE cloud_file_usage SET bytes = bytes + (new.bytes - old.bytes);
         END;
         CREATE TRIGGER cloud_file_usage_delete AFTER DELETE ON cloud_inventory
         WHEN old.bucket IS NULL BEGIN
             UPDATE cloud_file_usage SET bytes = bytes - old.bytes;
         END;
         CREATE TABLE cloud_coverage (
             kind INTEGER NOT NULL, uid TEXT NOT NULL, bucket INTEGER NOT NULL, digest TEXT, own_digest TEXT, own INTEGER NOT NULL DEFAULT 0,
             rescue INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(kind, uid)
         ) WITHOUT ROWID;
         CREATE INDEX cloud_coverage_bucket ON cloud_coverage(bucket);
         CREATE TABLE cloud_refs (
             key TEXT NOT NULL REFERENCES cloud_inventory(key) ON DELETE CASCADE,
             hash TEXT NOT NULL, PRIMARY KEY(key, hash)
         ) WITHOUT ROWID;
         CREATE INDEX cloud_refs_hash ON cloud_refs(hash);
         CREATE TABLE cloud_rebuild (bucket INTEGER PRIMARY KEY);
         CREATE TABLE cloud_dirty (
             kind INTEGER NOT NULL, uid TEXT NOT NULL, version TEXT NOT NULL,
             PRIMARY KEY(kind, uid)
         ) WITHOUT ROWID;
         CREATE TABLE cloud_rows (
             kind INTEGER NOT NULL, uid TEXT NOT NULL, digest TEXT NOT NULL, bucket INTEGER NOT NULL,
             first INTEGER NOT NULL, last INTEGER NOT NULL, local INTEGER NOT NULL, present INTEGER NOT NULL,
             selected INTEGER NOT NULL DEFAULT 0, needs INTEGER NOT NULL DEFAULT 1, over_limit INTEGER NOT NULL DEFAULT 0, hash TEXT, size INTEGER, PRIMARY KEY(kind, uid)
         ) WITHOUT ROWID;
         CREATE INDEX cloud_rows_bucket ON cloud_rows(bucket, selected, uid);
         CREATE INDEX cloud_rows_file_bucket ON cloud_rows(bucket, size, uid) WHERE hash IS NOT NULL;
         CREATE INDEX cloud_rows_hash ON cloud_rows(hash) WHERE hash IS NOT NULL;
         CREATE INDEX cloud_rows_relay ON cloud_rows(last) WHERE needs AND present AND NOT local;
         CREATE INDEX cloud_rows_needs ON cloud_rows(bucket) WHERE needs;
         CREATE INDEX cloud_coverage_rescue ON cloud_coverage(rescue) WHERE rescue = 1;
         CREATE TRIGGER cloud_work_covered AFTER INSERT ON cloud_coverage BEGIN
             UPDATE cloud_rows SET needs = (digest IS NOT new.digest OR (new.own AND digest IS NOT new.own_digest))
                WHERE (kind, uid) = (new.kind, new.uid);
         END;
         CREATE TRIGGER cloud_work_recovered AFTER UPDATE ON cloud_coverage BEGIN
             UPDATE cloud_rows SET needs = (digest IS NOT new.digest OR (new.own AND digest IS NOT new.own_digest))
                WHERE (kind, uid) = (new.kind, new.uid);
         END;
         CREATE TRIGGER cloud_work_uncovered AFTER DELETE ON cloud_coverage BEGIN
             UPDATE cloud_rows SET needs = 1 WHERE (kind, uid) = (old.kind, old.uid);
         END;
         CREATE TABLE cloud_file_errors (
             hash TEXT NOT NULL, direction INTEGER NOT NULL, attempts INTEGER NOT NULL,
             retry INTEGER NOT NULL, corrupt INTEGER NOT NULL, PRIMARY KEY(hash, direction)
         ) WITHOUT ROWID;
         INSERT INTO cloud_dirty SELECT kind, uid, hex(randomblob(8)) FROM library_objects
             WHERE EXISTS (SELECT 1 FROM cloud_state);",
    ).db()?;
    migrate_dirty_triggers(tx)
}

/// The total of the files in Drive lives in one row that the triggers only change. An account
/// switch used to delete it, and no file could be uploaded any more (up to 0.2.3).
pub(super) fn ensure_file_usage(conn: &Connection) -> Result<()> {
    let there: bool = conn
        .query_row("SELECT EXISTS(SELECT 1 FROM cloud_file_usage)", [], |r| r.get(0))
        .db()?;
    if !there {
        conn.execute(
            "INSERT INTO cloud_file_usage
             SELECT coalesce(sum(bytes), 0) FROM cloud_inventory WHERE bucket IS NULL",
            [],
        )
        .db()?;
    }
    Ok(())
}

pub(super) fn migrate_dirty_triggers(tx: &rusqlite::Transaction<'_>) -> Result<()> {
    // An outer library UPSERT can override INSERT OR REPLACE in a nested trigger.
    // An explicit UPSERT preserves the dirty row's version even when edits overlap merges.
    tx.execute_batch(
        "DROP TRIGGER IF EXISTS cloud_capture_object_insert;
         DROP TRIGGER IF EXISTS cloud_capture_object_update;
         DROP TRIGGER IF EXISTS cloud_capture_object_delete;
         DROP TRIGGER IF EXISTS cloud_capture_visibility;
         DROP TRIGGER IF EXISTS cloud_capture_collection_delete;
         CREATE TRIGGER cloud_capture_object_insert AFTER INSERT ON library_objects
         WHEN EXISTS(SELECT 1 FROM cloud_state) BEGIN
             INSERT INTO cloud_dirty VALUES(new.kind, new.uid, hex(randomblob(8)))
             ON CONFLICT(kind, uid) DO UPDATE SET version = excluded.version;
         END;
         CREATE TRIGGER cloud_capture_object_update AFTER UPDATE OF rev ON library_objects
         WHEN new.rev != old.rev AND EXISTS(SELECT 1 FROM cloud_state) BEGIN
             INSERT INTO cloud_dirty VALUES(new.kind, new.uid, hex(randomblob(8)))
             ON CONFLICT(kind, uid) DO UPDATE SET version = excluded.version;
         END;
         CREATE TRIGGER cloud_capture_object_delete AFTER DELETE ON library_objects
         WHEN EXISTS(SELECT 1 FROM cloud_state) BEGIN
             INSERT INTO cloud_dirty VALUES(old.kind, old.uid, hex(randomblob(8)))
             ON CONFLICT(kind, uid) DO UPDATE SET version = excluded.version;
         END;
         CREATE TRIGGER cloud_capture_visibility AFTER UPDATE OF shared ON categories
         WHEN new.shared != old.shared AND EXISTS(SELECT 1 FROM cloud_state) BEGIN
             INSERT INTO cloud_dirty VALUES(0, new.sync_uid, hex(randomblob(8)))
                 ON CONFLICT(kind, uid) DO UPDATE SET version = excluded.version;
             INSERT INTO cloud_dirty
                 SELECT kind, uid, hex(randomblob(8)) FROM library_fields
                 WHERE kind = 1 AND field = new.sync_uid
                 ON CONFLICT(kind, uid) DO UPDATE SET version = excluded.version;
         END;
         CREATE TRIGGER cloud_capture_collection_delete BEFORE DELETE ON categories
         WHEN EXISTS(SELECT 1 FROM cloud_state) BEGIN
             INSERT INTO cloud_dirty
                 SELECT kind, uid, hex(randomblob(8)) FROM library_fields
                 WHERE kind = 1 AND field = old.sync_uid
                 ON CONFLICT(kind, uid) DO UPDATE SET version = excluded.version;
         END;",
    )
    .db()
}

/// A thumbnail generated after the file reached Drive still needs a file pass.
pub(super) fn queue_thumbnail(conn: &rusqlite::Connection, item_id: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO cloud_dirty(kind, uid, version)
         SELECT r.kind, r.uid, hex(randomblob(8)) FROM items i
         JOIN cloud_rows r ON r.kind = 1 AND r.uid = i.sync_uid
         WHERE i.id = ?1 AND r.hash IS NOT NULL
         ON CONFLICT(kind, uid) DO UPDATE SET version = excluded.version",
        [item_id],
    )
    .db()?;
    Ok(())
}

/// A row this device publishes is done once its own current record is in Drive. The merged record
/// can stay different for good: another device may name a removed membership this one withholds.
pub(super) fn migrate_own_coverage(tx: &rusqlite::Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "DROP TRIGGER IF EXISTS cloud_work_covered;
         DROP TRIGGER IF EXISTS cloud_work_recovered;
         CREATE TRIGGER cloud_work_covered AFTER INSERT ON cloud_coverage BEGIN
             UPDATE cloud_rows SET needs = digest IS NOT iif(new.own, new.own_digest, new.digest)
                WHERE (kind, uid) = (new.kind, new.uid);
         END;
         CREATE TRIGGER cloud_work_recovered AFTER UPDATE ON cloud_coverage BEGIN
             UPDATE cloud_rows SET needs = digest IS NOT iif(new.own, new.own_digest, new.digest)
                WHERE (kind, uid) = (new.kind, new.uid);
         END;
         UPDATE cloud_rows SET needs = 0 WHERE needs AND EXISTS (
             SELECT 1 FROM cloud_coverage c WHERE (c.kind, c.uid) = (cloud_rows.kind, cloud_rows.uid)
                 AND c.own AND c.own_digest = cloud_rows.digest);",
    )
    .db()?;
    // The triggers that record changes take much less memory since they share their steps.
    super::library_sync_schema::migrate_clock(tx)
}

pub(super) fn migrate_v25(tx: &rusqlite::Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "ALTER TABLE cloud_inventory ADD COLUMN sha256 TEXT;
         ALTER TABLE drive_objects ADD COLUMN sha256 TEXT;",
    )
    .db()
}

#[cfg(test)]
#[test]
fn upgrade_v22_preserves_writer_and_unfinished_publication() {
    let mut conn = Connection::open_in_memory().unwrap();
    schema::migrate_to(&mut conn, 22).unwrap();
    conn.execute_batch(
        "INSERT INTO cloud_state(id, writer, token, device) VALUES (1, 'writer', 'old', 'device');
         INSERT INTO cloud_writes VALUES ('pending', 2, 'digest', 'checksum', 0);",
    )
    .unwrap();
    schema::migrate_to(&mut conn, 23).unwrap();
    let (writer, token): (String, Option<String>) = conn
        .query_row("SELECT writer, token FROM cloud_state", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!((writer.as_str(), token), ("writer", None));
    let checksum: String = conn
        .query_row(
            "SELECT checksum FROM cloud_writes WHERE key = 'pending' AND phase = 0",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(checksum, "checksum");
}

#[derive(Clone, Debug)]
pub struct CloudObject {
    pub key: String,
    pub bytes: u64,
    pub modified: i64,
    pub sha256: Option<String>,
}

pub struct CloudStateObject {
    pub key: String,
    pub bytes: u64,
    pub modified: i64,
    pub sha256: Option<String>,
    pub bucket: u8,
    pub health: i8,
    pub device: Option<String>,
    pub aliases: i64,
}

pub struct CloudWrite {
    pub key: String,
    pub bucket: u8,
    pub digest: String,
    pub checksum: String,
    pub phase: u8,
}

pub struct CloudSelection {
    pub uid: String,
    pub digest: String,
}

pub struct CloudFileRow {
    pub uid: String,
    pub hash: String,
    pub bytes: u64,
    pub record_backed_up: bool,
    pub over_limit: bool,
}

impl SqliteStore {
    pub fn cloud_bind_account(&self, account: &str) -> Result<()> {
        let mut conn = self.lock();
        if schema::get_meta(&conn, "cloud_account").db()?.as_deref() == Some(account) {
            return Ok(());
        }
        let tx = conn.transaction().db()?;
        tx.execute_batch(
            "DELETE FROM cloud_writes;
             DELETE FROM cloud_inventory;
             DELETE FROM cloud_coverage;
             DELETE FROM cloud_collection_view;
             DELETE FROM cloud_rebuild;
             DELETE FROM cloud_rows;
             DELETE FROM cloud_file_errors;
             DELETE FROM cloud_dirty;
             DELETE FROM cloud_state;",
        )
        .db()?;
        schema::set_meta(&tx, "cloud_account", account).db()?;
        tx.commit().db()
    }

    pub fn cloud_backup_bytes(&self) -> Result<u64> {
        self.lock()
            .query_row(
                "SELECT COALESCE(sum(bytes), 0) FROM cloud_inventory",
                [],
                |r| r.get(0),
            )
            .db()
    }

    pub fn cloud_next_work(&self, blob_prefix: &str, deferred: &[u8]) -> Result<Option<i64>> {
        let deferred = serde_json::to_string(deferred).map_err(anyhow::Error::from)?;
        self.lock()
            .query_row(
                "SELECT min(due) FROM (
                SELECT min(CASE WHEN r.local OR c.own THEN min(r.last + 10, r.first + 60)
                                ELSE r.last + 300 END) AS due
                FROM cloud_rows r LEFT JOIN cloud_coverage c USING(kind, uid)
                WHERE r.needs AND (r.local OR c.own OR (r.present AND NOT coalesce(c.rescue, 0)))
                 AND r.bucket NOT IN (SELECT value FROM json_each(?2))
                UNION ALL
                SELECT min(e.retry) FROM cloud_file_errors e
                JOIN cloud_rows r ON r.hash = e.hash
                LEFT JOIN cloud_inventory i ON i.key = ?1 || e.hash
                WHERE e.direction = 1 OR (i.health >= 0 AND i.bytes = r.size)
            )",
                params![blob_prefix, deferred],
                |r| r.get(0),
            )
            .db()
    }

    pub fn cloud_identity(&self) -> Result<(String, Option<String>)> {
        let mut conn = self.lock();
        let sql = "SELECT writer, token FROM cloud_state";
        let read = |row: &Row<'_>| Ok((row.get(0)?, row.get(1)?));
        if let Some(state) = conn.query_row(sql, [], read).optional().db()? {
            return Ok(state);
        }
        let tx = conn.transaction().db()?;
        tx.execute_batch(
            "INSERT INTO cloud_state(id, writer) VALUES (1, lower(hex(randomblob(16))));
             INSERT OR IGNORE INTO cloud_dirty SELECT kind, uid, hex(randomblob(8)) FROM library_objects;",
        ).db()?;
        let state = tx.query_row(sql, [], read).db()?;
        tx.commit().db()?;
        Ok(state)
    }

    pub fn cloud_bind_device(&self, device: &str) -> Result<bool> {
        let mut conn = self.lock();
        let prior: Option<String> = conn
            .query_row("SELECT device FROM cloud_state", [], |row| row.get(0))
            .db()?;
        if prior.as_deref() == Some(device) {
            return Ok(false);
        }
        let tx = conn.transaction().db()?;
        if prior.is_some() {
            tx.execute_batch(
                "DELETE FROM cloud_writes;
                 UPDATE cloud_state SET writer = lower(hex(randomblob(16)));",
            )
            .db()?;
        }
        tx.execute("UPDATE cloud_state SET device = ?1", [device])
            .db()?;
        tx.commit().db()?;
        Ok(prior.is_some())
    }

    pub fn cloud_rotate_writer(&self) -> Result<String> {
        let mut conn = self.lock();
        let tx = conn.transaction().db()?;
        tx.execute("DELETE FROM cloud_writes", []).db()?;
        let writer = tx
            .query_row(
                "UPDATE cloud_state SET writer = lower(hex(randomblob(16))) RETURNING writer",
                [],
                |row| row.get(0),
            )
            .db()?;
        tx.commit().db()?;
        Ok(writer)
    }

    pub fn cloud_checkpoint(&self, token: &str) -> Result<()> {
        self.lock()
            .execute("UPDATE cloud_state SET token = ?1", [token])
            .db()?;
        Ok(())
    }

    pub fn cloud_collection_alias_digest(&self) -> Result<Option<String>> {
        self.lock()
            .query_row("SELECT digest FROM cloud_collection_view", [], |r| r.get(0))
            .optional()
            .db()
    }

    pub fn cloud_set_collection_alias_digest(&self, digest: &str) -> Result<()> {
        self.lock()
            .execute(
                "INSERT OR REPLACE INTO cloud_collection_view VALUES (1, ?1)",
                [digest],
            )
            .db()?;
        Ok(())
    }

    /// Prepares for a list of everything that is there. Whatever could not be read is read
    /// again. Returns the keys known so far, and those to read again.
    pub fn cloud_inventory_known(&self) -> Result<(HashSet<String>, Vec<String>)> {
        let conn = self.lock();
        let keys = |sql| -> rusqlite::Result<Vec<String>> {
            conn.prepare(sql)?.query_map([], |r| r.get(0))?.collect()
        };
        let again =
            keys("UPDATE cloud_inventory SET health = 0 WHERE health = -1 RETURNING key").db()?;
        let known = keys("SELECT key FROM cloud_inventory").db()?;
        Ok((known.into_iter().collect(), again))
    }

    pub fn cloud_object_put(&self, object: &CloudObject, state: Option<(&str, u8)>) -> Result<()> {
        let (writer, bucket) = state.unzip();
        self.lock().execute(
            "INSERT INTO cloud_inventory(key, bytes, modified, writer, bucket, sha256) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(key) DO UPDATE SET bytes = excluded.bytes, modified = excluded.modified, sha256 = excluded.sha256,
               health = CASE WHEN bytes = excluded.bytes AND modified = excluded.modified AND sha256 IS excluded.sha256 THEN health ELSE 0 END,
               unused_since = CASE WHEN modified = excluded.modified THEN unused_since END",
            params![object.key, to_db(object.bytes), object.modified, writer, bucket, object.sha256],
        ).db()?;
        Ok(())
    }

    pub fn cloud_index_state(&self, key: &str, device: Option<&str>, aliases: i64) -> Result<()> {
        self.lock()
            .execute(
                "UPDATE cloud_inventory SET health = ?2, device = ?3, aliases = ?4 WHERE key = ?1",
                params![key, if device.is_some() { 1 } else { -1 }, device, aliases],
            )
            .db()?;
        Ok(())
    }

    pub fn cloud_object_version(&self, key: &str) -> Result<Option<(u64, i64, Option<String>)>> {
        self.lock()
            .query_row(
                "SELECT bytes, modified, sha256 FROM cloud_inventory WHERE key = ?1",
                [key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .db()
    }

    pub fn cloud_object_health(&self, key: &str) -> Result<Option<i8>> {
        self.lock()
            .query_row(
                "SELECT health FROM cloud_inventory WHERE key = ?1",
                [key],
                |r| r.get(0),
            )
            .optional()
            .db()
    }

    pub fn cloud_unreadable(&self) -> Result<bool> {
        self.lock().query_row(
            "SELECT EXISTS(SELECT 1 FROM cloud_inventory WHERE health != 1 AND bucket IS NOT NULL)", [], |r| r.get(0)
        ).db()
    }

    pub fn cloud_bucket_objects(&self, bucket: u8, after: &str) -> Result<Option<CloudObject>> {
        self.lock()
            .query_row(
                "SELECT key, bytes, modified, sha256 FROM cloud_inventory
             WHERE bucket = ?1 AND key > ?2 AND health = 1 ORDER BY key LIMIT 1",
                params![bucket, after],
                |r| {
                    Ok(CloudObject {
                        key: r.get(0)?,
                        bytes: r.get(1)?,
                        modified: r.get(2)?,
                        sha256: r.get(3)?,
                    })
                },
            )
            .optional()
            .db()
    }

    pub fn cloud_inventory_marks(&self) -> Result<Vec<CloudStateObject>> {
        let conn = self.lock();
        let mut q = conn
            .prepare(
                "SELECT key, bytes, modified, bucket, health, device, aliases, sha256
             FROM cloud_inventory WHERE bucket IS NOT NULL",
            )
            .db()?;
        let rows = q
            .query_map([], |r| {
                Ok(CloudStateObject {
                    key: r.get(0)?,
                    bytes: r.get(1)?,
                    modified: r.get(2)?,
                    bucket: r.get(3)?,
                    health: r.get(4)?,
                    device: r.get(5)?,
                    aliases: r.get(6)?,
                    sha256: r.get(7)?,
                })
            })
            .db()?;
        rows.collect::<rusqlite::Result<_>>().db()
    }

    pub fn cloud_object_aliases(&self, key: &str) -> Result<i64> {
        self.lock()
            .query_row(
                "SELECT aliases FROM cloud_inventory WHERE key = ?1",
                [key],
                |r| r.get(0),
            )
            .optional()
            .db()
            .map(|value| value.unwrap_or(0))
    }

    pub fn cloud_own_references(&self, key: &str, bucket: u8) -> Result<()> {
        self.lock()
            .execute(
                "INSERT OR IGNORE INTO cloud_refs SELECT ?1, hash FROM cloud_rows
                 WHERE bucket = ?2 AND selected AND hash IS NOT NULL",
                params![key, bucket],
            )
            .db()?;
        Ok(())
    }

    pub fn cloud_mark_rebuild(&self, bucket: u8) -> Result<()> {
        self.lock()
            .execute("INSERT OR IGNORE INTO cloud_rebuild VALUES (?1)", [bucket])
            .db()?;
        Ok(())
    }

    pub fn cloud_rebuild_buckets(&self) -> Result<Vec<u8>> {
        let conn = self.lock();
        let mut q = conn
            .prepare("SELECT bucket FROM cloud_rebuild ORDER BY bucket DESC")
            .db()?;
        let rows = q.query_map([], |r| r.get(0)).db()?;
        rows.collect::<rusqlite::Result<_>>().db()
    }

    pub fn cloud_clear_rebuild(&self, bucket: u8) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction().db()?;
        tx.execute("DELETE FROM cloud_rebuild WHERE bucket = ?1", [bucket])
            .db()?;
        // Drive was read again: a re-shared collection may now be restamped.
        super::library_sync_schema::finish_reshare(&tx)?;
        tx.commit().db()
    }

    pub fn cloud_take_dirty(&self) -> Result<Option<(i64, String, String)>> {
        self.lock()
            .query_row(
                "SELECT kind, uid, version FROM cloud_dirty ORDER BY kind, uid LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .db()
    }

    pub fn cloud_ack_dirty(&self, kind: i64, uid: &str, version: &str) -> Result<()> {
        self.lock()
            .execute(
                "DELETE FROM cloud_dirty WHERE (kind, uid, version) = (?1, ?2, ?3)",
                params![kind, uid, version],
            )
            .db()?;
        Ok(())
    }

    pub fn cloud_dirty_pending(&self) -> Result<bool> {
        self.lock()
            .query_row("SELECT EXISTS(SELECT 1 FROM cloud_dirty)", [], |r| r.get(0))
            .db()
    }

    pub fn cloud_forget_row(&self, kind: i64, uid: &str) -> Result<()> {
        self.lock()
            .execute(
                "DELETE FROM cloud_rows WHERE (kind, uid) = (?1, ?2)",
                params![kind, uid],
            )
            .db()?;
        Ok(())
    }

    pub fn cloud_object_drop(&self, key: &str) -> Result<()> {
        self.lock()
            .execute("DELETE FROM cloud_inventory WHERE key = ?1", [key])
            .db()?;
        Ok(())
    }

    pub fn cloud_object_size(&self, key: &str) -> Result<Option<u64>> {
        self.lock()
            .query_row(
                "SELECT bytes FROM cloud_inventory WHERE key = ?1",
                [key],
                |r| r.get(0),
            )
            .optional()
            .db()
    }

    pub fn cloud_next_object(&self, after: &str, end: &str) -> Result<Option<CloudObject>> {
        self.lock()
            .query_row(
                "SELECT key, bytes, modified, sha256 FROM cloud_inventory WHERE key > ?1 AND key < ?2
             ORDER BY key LIMIT 1",
                params![after, end],
                |r| {
                    Ok(CloudObject {
                        key: r.get(0)?,
                        bytes: r.get(1)?,
                        modified: r.get(2)?,
                        sha256: r.get(3)?,
                    })
                },
            )
            .optional()
            .db()
    }

    pub fn cloud_writer_modified(&self, writer: &str) -> Result<Option<i64>> {
        self.lock()
            .query_row(
                "SELECT max(modified) FROM cloud_inventory WHERE writer = ?1",
                [writer],
                |r| r.get(0),
            )
            .db()
    }

    pub fn cloud_writes(&self) -> Result<Vec<CloudWrite>> {
        let conn = self.lock();
        let mut q = conn
            .prepare("SELECT key, bucket, digest, checksum, phase FROM cloud_writes")
            .db()?;
        let rows = q
            .query_map([], |r| {
                Ok(CloudWrite {
                    key: r.get(0)?,
                    bucket: r.get(1)?,
                    digest: r.get(2)?,
                    checksum: r.get(3)?,
                    phase: r.get(4)?,
                })
            })
            .db()?;
        rows.collect::<rusqlite::Result<_>>().db()
    }

    pub fn cloud_begin_write(
        &self,
        key: &str,
        bucket: u8,
        digest: &str,
        checksum: &str,
    ) -> Result<()> {
        self.lock()
            .execute(
                "INSERT INTO cloud_writes VALUES (?1, ?2, ?3, ?4, 0)",
                params![key, bucket, digest, checksum],
            )
            .db()?;
        Ok(())
    }

    pub fn cloud_commit_write(&self, key: &str) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction().db()?;
        tx.execute(
            "UPDATE cloud_writes SET phase = 2 WHERE bucket =
                (SELECT bucket FROM cloud_writes WHERE key = ?1) AND key != ?1",
            [key],
        )
        .db()?;
        tx.execute("UPDATE cloud_writes SET phase = 1 WHERE key = ?1", [key])
            .db()?;
        tx.commit().db()
    }

    /// Select a tracked row for the write being prepared. Returns whether it was tracked as is.
    pub fn cloud_claim_row(&self, kind: i64, uid: &str, digest: &str) -> Result<bool> {
        Ok(self
            .lock()
            .execute(
                "UPDATE cloud_rows SET selected = 1 WHERE (kind, uid, digest) = (?1, ?2, ?3)",
                params![kind, uid, digest],
            )
            .db()?
            != 0)
    }

    pub fn cloud_owns_record(&self, kind: i64, uid: &str, digest: &str) -> Result<bool> {
        self.lock().query_row(
            "SELECT EXISTS (SELECT 1 FROM cloud_coverage WHERE kind = ?1 AND uid = ?2 AND own AND own_digest = ?3)",
            params![kind, uid, digest],
            |row| row.get(0),
        ).db()
    }

    pub fn cloud_drop_write(&self, key: &str) -> Result<()> {
        self.lock()
            .execute("DELETE FROM cloud_writes WHERE key = ?1", [key])
            .db()?;
        Ok(())
    }

    pub fn cloud_reset_coverage(&self, bucket: u8) -> Result<()> {
        self.lock()
            .execute("DELETE FROM cloud_coverage WHERE bucket = ?1", [bucket])
            .db()?;
        Ok(())
    }

    pub fn cloud_covered(&self, kind: i64, uid: &str, bucket: u8, digest: &str) -> Result<()> {
        self.lock().execute(
            "INSERT INTO cloud_coverage(kind, uid, bucket, digest) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(kind, uid) DO UPDATE SET digest = excluded.digest, bucket = excluded.bucket",
            params![kind, uid, bucket, digest],
        ).db()?;
        Ok(())
    }

    pub fn cloud_mark_owner(
        &self,
        kind: i64,
        uid: &str,
        bucket: u8,
        own_digest: Option<&str>,
    ) -> Result<()> {
        self.lock().execute(
            "INSERT INTO cloud_coverage(kind, uid, bucket, own_digest, own, rescue)
                 VALUES (?1, ?2, ?3, ?4, ?4 IS NOT NULL, ?4 IS NULL)
             ON CONFLICT(kind, uid) DO UPDATE SET own = max(own, excluded.own),
                 own_digest = coalesce(excluded.own_digest, own_digest), rescue = max(rescue, excluded.rescue)",
            params![kind, uid, bucket, own_digest],
        ).db()?;
        Ok(())
    }

    pub fn cloud_clear_rescue(&self) -> Result<()> {
        self.lock()
            .execute("UPDATE cloud_coverage SET rescue = 0 WHERE rescue = 1", [])
            .db()?;
        Ok(())
    }

    pub fn cloud_reference(&self, key: &str, hash: &str) -> Result<()> {
        self.lock()
            .execute(
                "INSERT OR IGNORE INTO cloud_refs VALUES (?1, ?2)",
                params![key, hash],
            )
            .db()?;
        Ok(())
    }

    pub fn cloud_clear_refs(&self, key: &str) -> Result<()> {
        self.lock()
            .execute("DELETE FROM cloud_refs WHERE key = ?1", [key])
            .db()?;
        Ok(())
    }

    pub fn cloud_commit_coverage(&self, bucket: u8) -> Result<bool> {
        let mut conn = self.lock();
        let tx = conn.transaction().db()?;
        let dropped = tx
            .execute(
                "UPDATE cloud_coverage AS c SET own = 0, own_digest = NULL
             WHERE c.bucket = ?1 AND c.own AND NOT EXISTS (
                SELECT 1 FROM cloud_rows r WHERE (r.kind, r.uid) = (c.kind, c.uid)
                    AND r.bucket = ?1 AND r.selected)",
                [bucket],
            )
            .db()?
            != 0;
        tx.execute(
            "INSERT INTO cloud_coverage(kind, uid, bucket, digest, own_digest, own)
             SELECT kind, uid, bucket, digest, digest, 1 FROM cloud_rows WHERE bucket = ?1 AND selected
             ON CONFLICT(kind, uid) DO UPDATE SET digest = excluded.digest,
                 own_digest = excluded.own_digest, own = 1", [bucket],
        ).db()?;
        tx.commit().db()?;
        Ok(dropped)
    }

    /// Returns `(backed_up, waiting)` for rows without a file in `bucket`. A deletion is
    /// kept in the backup too, but it is not an item: it only counts while it waits.
    pub fn cloud_refresh_counts(&self, bucket: u8) -> Result<(u64, u64)> {
        self.lock()
            .query_row(
                "WITH rows AS (
                    SELECT coalesce(r.digest IN (c.digest, iif(c.own, c.own_digest, NULL)), 0) AS backed,
                        EXISTS (SELECT 1 FROM library_fields f WHERE f.kind = 1 AND f.uid = r.uid
                            AND f.field = 'deleted' AND f.value = 'true') AS deleted
                    FROM cloud_rows r LEFT JOIN cloud_coverage c USING(kind, uid)
                    WHERE r.bucket = ?1 AND r.kind = 1 AND r.hash IS NULL
                 )
                 SELECT count(*) FILTER (WHERE backed AND NOT deleted), count(*) FILTER (WHERE NOT backed)
                 FROM rows",
                [bucket],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .db()
    }

    /// Returns `(backed_up, waiting, over_limit)` for file rows in `bucket`.
    pub fn cloud_refresh_file_counts(
        &self,
        bucket: u8,
        blob_prefix: &str,
        max_file_bytes: u64,
    ) -> Result<(u64, u64, u64)> {
        self.lock()
            .query_row(
                "WITH rows AS (
                    SELECT
                        coalesce(r.digest IN (c.digest, iif(c.own, c.own_digest, NULL)) AND i.bytes = r.size AND i.health != -1, 0) AS backed,
                        coalesce(r.over_limit OR r.size > ?3, 0) AS over_lim
                    FROM cloud_rows r
                    LEFT JOIN cloud_coverage c USING(kind, uid)
                    LEFT JOIN cloud_inventory i ON i.key = ?2 || r.hash
                    WHERE r.bucket = ?1 AND r.kind = 1 AND r.hash IS NOT NULL
                 )
                 SELECT
                    count(*) FILTER (WHERE backed),
                    count(*) FILTER (WHERE NOT backed AND NOT over_lim),
                    count(*) FILTER (WHERE NOT backed AND over_lim)
                 FROM rows",
                params![bucket, blob_prefix, to_db(max_file_bytes)],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .db()
    }

    /// All-only changes share one publication schedule across the state shards. The flag tells
    /// that the shard is due for another change as well, which does not wait for the batch.
    pub fn cloud_all_batch(&self, now: i64) -> Result<(Vec<(u8, bool)>, Option<i64>)> {
        let conn = self.lock();
        let mut query = conn.prepare_cached(
            "WITH pending AS (
               SELECT r.bucket, r.first,
                 EXISTS (SELECT 1 FROM library_fields a
                         WHERE (a.kind, a.uid, a.field) = (r.kind, r.uid, 'all'))
                 AND NOT EXISTS (
                   SELECT 1 FROM library_fields m JOIN categories c ON c.sync_uid = m.field
                   LEFT JOIN library_fields cloud ON (cloud.kind, cloud.uid, cloud.field) = (0, m.field, 'cloud')
                   WHERE m.kind = 1 AND m.uid = r.uid AND m.value = 'true' AND c.shared
                     AND cloud.value IS NOT 'false') AS all_only,
                 COALESCE(own.own, 0) OR r.local OR r.last <= ?1 - 300 AS due
               FROM cloud_rows r LEFT JOIN cloud_coverage own USING(kind, uid)
               WHERE r.kind = 1 AND r.needs
                 AND EXISTS (SELECT 1 FROM library_fields WHERE kind = 0 AND uid = 'all'
                             AND field = 'cloud' AND value = 'true')
                 AND NOT EXISTS (SELECT 1 FROM meta WHERE key = 'library_all_private'))
             SELECT bucket, min(CASE WHEN all_only THEN first END), max(due AND NOT all_only)
             FROM pending GROUP BY bucket HAVING max(all_only)",
        ).db()?;
        let rows = query
            .query_map([now], |row| {
                Ok((
                    row.get::<_, u8>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, bool>(2)?,
                ))
            })
            .db()?
            .collect::<rusqlite::Result<Vec<_>>>()
            .db()?;
        let Some(first) = rows.iter().map(|(_, first, _)| *first).min() else {
            return Ok((Vec::new(), None));
        };
        let latest = now.saturating_add(300);
        let earliest = first.saturating_add(300).min(latest);
        let due = super::schema::get_meta(&conn, "cloud_all_batch_after")
            .db()?
            .and_then(|value| value.parse::<i64>().ok())
            .map_or(earliest, |gate| gate.clamp(earliest, latest));
        Ok((
            rows.into_iter()
                .map(|(bucket, _, mixed)| (bucket, mixed))
                .collect(),
            Some(due),
        ))
    }

    pub fn cloud_finish_all_batch(&self, now: i64) -> Result<()> {
        super::schema::set_meta(
            &self.lock(),
            "cloud_all_batch_after",
            &now.saturating_add(300).to_string(),
        )
        .db()
    }

    pub fn cloud_buckets_with_pending(&self, now: i64, flush: bool) -> Result<Vec<u8>> {
        let conn = self.lock();
        let mut q = conn
            .prepare(
                "SELECT DISTINCT r.bucket FROM cloud_rows r
             LEFT JOIN cloud_coverage c USING(kind, uid)
             WHERE r.needs AND (c.own OR r.local OR r.last <= ?1 - 300)
               AND (?2 OR r.last <= ?1 - 10 OR r.first <= ?1 - 60)",
            )
            .db()?;
        let rows = q.query_map(params![now, flush], |r| r.get(0)).db()?;
        rows.collect::<rusqlite::Result<_>>().db()
    }

    pub fn cloud_track(
        &self,
        kind: i64,
        row: &CloudSelection,
        bucket: u8,
        now: i64,
        local: bool,
        file: Option<(&str, u64)>,
    ) -> Result<()> {
        let (hash, size) = file.unzip();
        self.lock().execute(
            "INSERT INTO cloud_rows(kind, uid, digest, bucket, first, last, local, present, hash, size, needs)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?6, 1, ?7, ?8,
                    NOT EXISTS(SELECT 1 FROM cloud_coverage WHERE (kind, uid) = (?1, ?2)
                            AND iif(own, own_digest, digest) = ?3))
             ON CONFLICT(kind, uid) DO UPDATE SET
                 first = CASE WHEN digest IS NOT excluded.digest AND EXISTS (
                    SELECT 1 FROM cloud_coverage WHERE kind = ?1 AND uid = ?2 AND digest = cloud_rows.digest
                 ) THEN excluded.first ELSE first END,
                 last = CASE WHEN digest IS NOT excluded.digest THEN excluded.last ELSE last END,
                 digest = excluded.digest, bucket = excluded.bucket, local = excluded.local, present = 1,
                 hash = excluded.hash, size = excluded.size, needs = excluded.needs",
            params![kind, row.uid, row.digest, bucket, now, local, hash, size.map(to_db)],
        ).db()?;
        Ok(())
    }

    pub fn cloud_select_bucket(
        &self,
        bucket: u8,
        now: i64,
        flush: bool,
        checked: bool,
    ) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction().db()?;
        tx.execute(
            "UPDATE cloud_rows AS r SET selected =
                 COALESCE((SELECT own OR rescue FROM cloud_coverage c
                           WHERE (c.kind, c.uid) = (r.kind, r.uid)), 0)
                 OR ((?2 OR r.first <= ?1 - 60 OR r.last <= ?1 - 10)
                    AND (r.local OR (?3 AND r.last <= ?1 - 300))
                    AND NOT EXISTS (SELECT 1 FROM cloud_coverage c
                        WHERE (c.kind, c.uid, c.digest) = (r.kind, r.uid, r.digest)))
                 WHERE r.bucket = ?4",
            params![now, flush, checked, bucket],
        )
        .db()?;
        tx.commit().db()
    }

    pub fn cloud_mark_blob(&self, key: &str, health: i8) -> Result<()> {
        self.lock()
            .execute(
                "UPDATE cloud_inventory SET health = ?2 WHERE key = ?1 AND bucket IS NULL",
                params![key, health],
            )
            .db()?;
        Ok(())
    }

    pub fn cloud_file_error(
        &self,
        hash: &str,
        upload: bool,
        now: i64,
        corrupt: bool,
    ) -> Result<()> {
        self.lock()
            .execute(
                "INSERT INTO cloud_file_errors VALUES (?1, ?2, 1, ?3 + 5, ?4)
             ON CONFLICT(hash, direction) DO UPDATE SET
                retry = ?3 + min(300, 5 << min(attempts, 6)),
                attempts = min(7, attempts + 1), corrupt = corrupt OR excluded.corrupt",
                params![hash, upload, now, corrupt],
            )
            .db()?;
        Ok(())
    }

    pub fn cloud_file_retry_buckets(&self, now: i64, blob_prefix: &str) -> Result<Vec<u8>> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT DISTINCT r.bucket FROM cloud_file_errors e
             JOIN cloud_rows r ON r.hash = e.hash
             LEFT JOIN cloud_inventory i ON i.key = ?2 || e.hash
             WHERE e.retry <= ?1 AND (e.direction = 1 OR (i.health >= 0 AND i.bytes = r.size))",
            )
            .db()?;
        let rows = stmt
            .query_map(params![now, blob_prefix], |r| r.get(0))
            .db()?;
        rows.collect::<rusqlite::Result<_>>().db()
    }

    pub fn cloud_file_buckets(&self, hash: &str) -> Result<Vec<u8>> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare("SELECT DISTINCT bucket FROM cloud_rows WHERE hash = ?1")
            .db()?;
        let rows = stmt.query_map([hash], |r| r.get(0)).db()?;
        rows.collect::<rusqlite::Result<_>>().db()
    }

    /// Shards with a file that is not here yet and can be downloaded.
    pub fn cloud_waiting_buckets(&self, blob_prefix: &str, max: u64) -> Result<BTreeSet<u8>> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare_cached(
                "SELECT DISTINCT r.bucket FROM items p
                 JOIN cloud_rows r ON r.kind = 1 AND r.uid = p.sync_uid
                 JOIN cloud_inventory i ON i.key = ?1 || r.hash
                 WHERE p.ptype = 'pending_file' AND r.size <= ?2 AND i.health >= 0 AND i.bytes = r.size
                   AND NOT EXISTS (SELECT 1 FROM cloud_file_errors e
                                   WHERE e.hash = r.hash AND e.direction = 0)",
            )
            .db()?;
        let rows = stmt
            .query_map(params![blob_prefix, to_db(max)], |r| r.get(0))
            .db()?;
        rows.collect::<rusqlite::Result<_>>().db()
    }

    /// Items whose file is not here yet and can be downloaded, newest first. Also those that
    /// came directly from another device a moment ago and are not counted yet.
    pub fn cloud_waiting_files(&self, blob_prefix: &str, max: u64) -> Result<Vec<String>> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare_cached(
                "SELECT p.sync_uid FROM items p
                 CROSS JOIN library_fields f ON f.kind = 1 AND f.uid = p.sync_uid AND f.field = 'content'
                 CROSS JOIN cloud_inventory i ON i.key = ?1 || json_extract(f.value, '$.sha256')
                 WHERE p.ptype = 'pending_file' AND i.bytes <= ?2 AND i.health >= 0
                   AND i.bytes = json_extract(f.value, '$.size')
                   AND NOT EXISTS (SELECT 1 FROM cloud_file_errors e
                                   WHERE e.hash = json_extract(f.value, '$.sha256') AND e.direction = 0)
                 ORDER BY p.rowid DESC LIMIT 8",
            )
            .db()?;
        let rows = stmt
            .query_map(params![blob_prefix, to_db(max)], |r| r.get(0))
            .db()?;
        rows.collect::<rusqlite::Result<_>>().db()
    }

    pub fn cloud_file_error_state(&self, hash: &str, upload: bool) -> Result<Option<(i64, bool)>> {
        self.lock()
            .query_row(
                "SELECT retry, corrupt FROM cloud_file_errors WHERE hash = ?1 AND direction = ?2",
                params![hash, upload],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .db()
    }

    pub fn cloud_clear_file_error(&self, hash: &str, upload: bool) -> Result<()> {
        self.lock()
            .execute(
                "DELETE FROM cloud_file_errors WHERE hash = ?1 AND direction = ?2",
                params![hash, upload],
            )
            .db()?;
        Ok(())
    }

    pub fn cloud_relay_due(&self, now: i64) -> Result<bool> {
        self.lock().query_row(
            "SELECT EXISTS(SELECT 1 FROM cloud_rows r LEFT JOIN cloud_coverage c USING(kind, uid)
              WHERE r.needs AND r.present AND NOT r.local AND r.last <= ?1 - 300
                AND (c.uid IS NULL OR (NOT (c.own OR c.rescue) AND c.digest IS NOT r.digest)))",
            [now], |r| r.get(0),
        ).db()
    }

    pub fn cloud_bucket_waiting(&self, bucket: u8, now: i64) -> Result<bool> {
        self.lock()
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM cloud_rows r JOIN cloud_coverage c USING(kind, uid)
                 WHERE r.bucket = ?1 AND c.own AND c.own_digest IS NOT r.digest
                   AND r.last > ?2 - 10 AND r.first > ?2 - 60)
             AND NOT EXISTS(SELECT 1 FROM cloud_rows r LEFT JOIN cloud_coverage c USING(kind, uid)
                 WHERE r.bucket = ?1 AND r.selected AND c.own_digest IS NOT r.digest
                    AND (r.last <= ?2 - 10 OR r.first <= ?2 - 60))",
                params![bucket, now],
                |r| r.get(0),
            )
            .db()
    }

    pub fn cloud_selected(&self, kind: i64, uid: &str, digest: &str) -> Result<bool> {
        self.lock().query_row(
            "SELECT EXISTS(SELECT 1 FROM cloud_rows WHERE (kind, uid, digest) = (?1, ?2, ?3) AND selected)",
            params![kind, uid, digest], |r| r.get(0),
        ).db()
    }

    pub fn cloud_next_selected(&self, bucket: u8, after: &str) -> Result<Option<CloudSelection>> {
        self.lock()
            .query_row(
                "SELECT uid, digest FROM cloud_rows WHERE bucket = ?1 AND selected = 1 AND uid > ?2
             ORDER BY uid LIMIT 1",
                params![bucket, after],
                |r| {
                    Ok(CloudSelection {
                        uid: r.get(0)?,
                        digest: r.get(1)?,
                    })
                },
            )
            .optional()
            .db()
    }

    pub fn cloud_next_file(
        &self,
        bucket: u8,
        bytes: u64,
        after: &str,
    ) -> Result<Option<CloudFileRow>> {
        self.lock()
            .query_row(
                "SELECT r.uid, hash, size, EXISTS(SELECT 1 FROM cloud_coverage c
                 WHERE (c.kind, c.uid) = (r.kind, r.uid)
                   AND r.digest IN (c.digest, iif(c.own, c.own_digest, NULL))), r.over_limit
             FROM cloud_rows r WHERE bucket = ?3 AND hash IS NOT NULL AND (size, uid) > (?1, ?2)
             ORDER BY size, uid LIMIT 1",
                params![to_db(bytes), after, bucket],
                |r| {
                    Ok(CloudFileRow {
                        uid: r.get(0)?,
                        hash: r.get(1)?,
                        bytes: r.get(2)?,
                        record_backed_up: r.get(3)?,
                        over_limit: r.get(4)?,
                    })
                },
            )
            .optional()
            .db()
    }

    pub fn cloud_set_over_limit(&self, uid: &str, over: bool) -> Result<()> {
        self.lock().execute(
            "UPDATE cloud_rows SET over_limit = ?2 WHERE kind = 1 AND uid = ?1 AND over_limit != ?2",
            params![uid, over],
        ).db()?;
        Ok(())
    }

    pub fn cloud_backup_state(&self, uid: &str) -> Result<Option<(bool, bool)>> {
        self.lock().query_row(
            "SELECT coalesce(r.digest IN (c.digest, iif(c.own, c.own_digest, NULL)), 0), r.over_limit FROM cloud_rows r LEFT JOIN cloud_coverage c
                USING(kind, uid) WHERE r.kind = 1 AND r.uid = ?1 AND r.present",
            [uid], |r| Ok((r.get(0)?, r.get(1)?)),
        ).optional().db()
    }

    pub fn cloud_file_bytes(&self) -> Result<u64> {
        self.lock()
            .query_row("SELECT bytes FROM cloud_file_usage", [], |r| r.get(0))
            .db()
    }

    pub fn cloud_next_unused(&self, after: &str, end: &str, now: i64) -> Result<Option<String>> {
        self.lock()
            .query_row(
                "SELECT key FROM cloud_inventory WHERE key > ?1 AND key < ?2
             AND unused_since <= ?3 - 2592000 ORDER BY key LIMIT 1",
                params![after, end, now],
                |r| r.get(0),
            )
            .optional()
            .db()
    }

    pub fn cloud_age_blobs(&self, start: &str, end: &str, now: i64) -> Result<()> {
        self.lock()
            .execute(
                "UPDATE cloud_inventory SET unused_since = CASE WHEN
                  EXISTS(SELECT 1 FROM cloud_refs WHERE hash = substr(cloud_inventory.key, length(?1) + 1))
                  OR EXISTS(SELECT 1 FROM cloud_rows WHERE hash = substr(cloud_inventory.key, length(?1) + 1))
                THEN NULL ELSE coalesce(unused_since, ?3) END WHERE key > ?1 AND key < ?2",
                params![start, end, now],
            )
            .db()?;
        Ok(())
    }
}

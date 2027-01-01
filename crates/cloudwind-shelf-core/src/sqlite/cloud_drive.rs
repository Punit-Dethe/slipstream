use super::*;

pub(super) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS drive_objects (
             account TEXT NOT NULL, id TEXT NOT NULL, key TEXT NOT NULL,
             bytes INTEGER NOT NULL, modified INTEGER NOT NULL,
             PRIMARY KEY(account, id)
         ) WITHOUT ROWID;
         CREATE INDEX IF NOT EXISTS drive_objects_key ON drive_objects(account, key, id);
         CREATE TABLE IF NOT EXISTS drive_checkpoints (
             account TEXT PRIMARY KEY, token TEXT NOT NULL
         ) WITHOUT ROWID;
         CREATE TABLE IF NOT EXISTS drive_uploads (
             account TEXT NOT NULL, key TEXT NOT NULL, id TEXT NOT NULL,
             session BLOB, complete INTEGER NOT NULL DEFAULT 0, bytes INTEGER,
             PRIMARY KEY(account, key)
         ) WITHOUT ROWID;",
    )
    .db()?;
    let has_bytes: bool = conn
        .query_row(
            "SELECT 1 FROM pragma_table_info('drive_uploads') WHERE name = 'bytes'",
            [],
            |_| Ok(true),
        )
        .optional()
        .db()?
        .unwrap_or(false);
    if !has_bytes {
        conn.execute("ALTER TABLE drive_uploads ADD COLUMN bytes INTEGER", [])
            .db()?;
    }
    Ok(())
}

pub struct Reservation {
    pub id: String,
    pub session: Option<Vec<u8>>,
    pub complete: bool,
    pub bytes: Option<u64>,
}

pub struct Index {
    shelf: Arc<SqliteStore>,
    account: String,
}

impl Index {
    pub fn new(shelf: Arc<SqliteStore>, account: String) -> Result<Self> {
        {
            let conn = shelf.lock();
            // Also support databases already at the cloud schema version.
            migrate(&conn)?;
            conn.execute_batch(
                "CREATE TEMP TABLE IF NOT EXISTS drive_scan (
                     scan TEXT NOT NULL, id TEXT NOT NULL, key TEXT,
                     bytes INTEGER, modified INTEGER, sha256 TEXT, PRIMARY KEY(scan, id)
                 ) WITHOUT ROWID;
                 CREATE INDEX IF NOT EXISTS drive_scan_key ON drive_scan(scan, key, id);
                 CREATE TEMP TABLE IF NOT EXISTS drive_results (
                     scan TEXT NOT NULL, key TEXT NOT NULL, bytes INTEGER, modified INTEGER, sha256 TEXT,
                     PRIMARY KEY(scan, key)
                 ) WITHOUT ROWID;",
            )
            .db()?;
        }
        Ok(Self { shelf, account })
    }

    pub fn checkpoint(&self) -> Result<Option<String>> {
        self.shelf
            .lock()
            .query_row(
                "SELECT token FROM drive_checkpoints WHERE account = ?1",
                [&self.account],
                |row| row.get(0),
            )
            .optional()
            .db()
    }

    pub fn clear(&self) -> Result<()> {
        let mut conn = self.shelf.lock();
        let tx = conn.transaction().db()?;
        tx.execute(
            "DELETE FROM drive_objects WHERE account = ?1",
            [&self.account],
        )
        .db()?;
        tx.execute(
            "DELETE FROM drive_checkpoints WHERE account = ?1",
            [&self.account],
        )
        .db()?;
        tx.execute(
            "DELETE FROM drive_uploads WHERE account = ?1",
            [&self.account],
        )
        .db()?;
        tx.commit().db()
    }

    /// The keys that begin with this, or None before the first complete list.
    pub fn known(&self, prefix: &str) -> Result<Option<Vec<String>>> {
        if self.checkpoint()?.is_none() {
            return Ok(None);
        }
        let conn = self.shelf.lock();
        let mut stmt = conn
            .prepare_cached(
                "SELECT DISTINCT key FROM drive_objects
                 WHERE account = ?1 AND substr(key, 1, length(?2)) = ?2 ORDER BY key",
            )
            .db()?;
        let keys = stmt
            .query_map(params![self.account, prefix], |row| row.get(0))
            .db()?;
        keys.collect::<rusqlite::Result<_>>().map(Some).db()
    }

    pub fn first_object(&self, key: &str) -> Result<Option<(String, u64)>> {
        self.shelf
            .lock()
            .query_row(
                "SELECT id, bytes FROM drive_objects
                 WHERE account = ?1 AND key = ?2 ORDER BY id LIMIT 1",
                params![self.account, key],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .db()
    }

    pub fn ids(&self, key: &str, after: &str) -> Result<Vec<String>> {
        let conn = self.shelf.lock();
        let mut stmt = conn
            .prepare_cached(
                "SELECT id FROM drive_objects WHERE account = ?1 AND key = ?2 AND id > ?3
             ORDER BY id LIMIT 64",
            )
            .db()?;
        let ids = stmt
            .query_map(params![self.account, key, after], |row| row.get(0))
            .db()?;
        ids.collect::<rusqlite::Result<_>>().db()
    }

    pub fn reservation(&self, key: &str) -> Result<Option<Reservation>> {
        reservation(&self.shelf.lock(), &self.account, key)
    }

    pub fn reserve(&self, key: &str, id: &str) -> Result<Reservation> {
        let mut conn = self.shelf.lock();
        let tx = conn.transaction().db()?;
        tx.execute(
            "INSERT OR IGNORE INTO drive_uploads(account, key, id) VALUES (?1, ?2, ?3)",
            params![self.account, key, id],
        )
        .db()?;
        let row = reservation(&tx, &self.account, key)?
            .ok_or_else(|| ShelfError::Other(anyhow::anyhow!("Drive reservation missing")))?;
        tx.commit().db()?;
        Ok(row)
    }

    pub fn save_session(&self, key: &str, id: &str, session: Option<&[u8]>) -> Result<()> {
        self.shelf
            .lock()
            .execute(
                "UPDATE drive_uploads SET session = ?4
                 WHERE account = ?1 AND key = ?2 AND id = ?3 AND complete = 0",
                params![self.account, key, id, session],
            )
            .db()?;
        Ok(())
    }

    pub fn upload_complete(&self, key: &str, id: &str, bytes: u64) -> Result<()> {
        self.shelf
            .lock()
            .execute(
                "UPDATE drive_uploads SET complete = 1, session = NULL, bytes = ?4
                 WHERE account = ?1 AND key = ?2 AND id = ?3",
                params![self.account, key, id, to_db(bytes)],
            )
            .db()?;
        Ok(())
    }

    pub fn forget_upload(&self, key: &str, id: &str) -> Result<()> {
        self.shelf
            .lock()
            .execute(
                "DELETE FROM drive_uploads WHERE account = ?1 AND key = ?2 AND id = ?3",
                params![self.account, key, id],
            )
            .db()?;
        Ok(())
    }

    /// Everything this computer uploaded or began to upload, as (key, file ID).
    pub fn uploads(&self) -> Result<Vec<(String, String)>> {
        let conn = self.shelf.lock();
        let mut stmt = conn
            .prepare("SELECT key, id FROM drive_uploads WHERE account = ?1")
            .db()?;
        let rows = stmt
            .query_map([&self.account], |row| Ok((row.get(0)?, row.get(1)?)))
            .db()?;
        rows.collect::<rusqlite::Result<_>>().db()
    }

    pub fn scan(&self) -> Result<Scan<'_>> {
        let id = self
            .shelf
            .lock()
            .query_row("SELECT lower(hex(randomblob(16)))", [], |row| row.get(0))
            .db()?;
        Ok(Scan { index: self, id })
    }
}

fn reservation(conn: &Connection, account: &str, key: &str) -> Result<Option<Reservation>> {
    conn.query_row(
        "SELECT id, session, complete, bytes FROM drive_uploads
         WHERE account = ?1 AND key = ?2",
        params![account, key],
        |row| {
            Ok(Reservation {
                id: row.get(0)?,
                session: row.get(1)?,
                complete: row.get(2)?,
                bytes: row.get(3)?,
            })
        },
    )
    .optional()
    .db()
}

pub struct Scan<'a> {
    index: &'a Index,
    id: String,
}

impl Scan<'_> {
    pub fn stage(&self, files: &[(String, Option<CloudObject>)]) -> Result<()> {
        let mut conn = self.index.shelf.lock();
        let tx = conn.transaction().db()?;
        {
            let mut stmt = tx
                .prepare_cached(
                    "INSERT OR REPLACE INTO temp.drive_scan(scan, id, key, bytes, modified, sha256)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                )
                .db()?;
            for (id, object) in files {
                stmt.execute(params![
                    self.id,
                    id,
                    object.as_ref().map(|obj| &obj.key),
                    object.as_ref().map(|obj| to_db(obj.bytes)),
                    object.as_ref().map(|obj| obj.modified),
                    object.as_ref().and_then(|obj| obj.sha256.as_deref()),
                ])
                .db()?;
            }
        }
        tx.commit().db()
    }

    pub fn finish_list(&self) -> Result<()> {
        self.index
            .shelf
            .lock()
            .execute(
                "INSERT INTO temp.drive_results
             SELECT scan, key, bytes, modified, sha256 FROM temp.drive_scan s
             WHERE scan = ?1 AND id = (SELECT min(id) FROM temp.drive_scan
                                        WHERE scan = s.scan AND key = s.key)",
                [&self.id],
            )
            .db()?;
        Ok(())
    }

    pub fn prepare_changes(&self, previous: Option<&str>) -> Result<bool> {
        let account = &self.index.account;
        let mut conn = self.index.shelf.lock();
        let tx = conn.transaction().db()?;
        if let Some(previous) = previous {
            let current: Option<String> = tx
                .query_row(
                    "SELECT token FROM drive_checkpoints WHERE account = ?1",
                    [account],
                    |row| row.get(0),
                )
                .optional()
                .db()?;
            if current.as_deref() != Some(previous) {
                return Ok(false);
            }
            tx.execute(
                "INSERT OR IGNORE INTO temp.drive_results(scan, key)
                 SELECT ?1, o.key FROM drive_objects o JOIN temp.drive_scan s ON s.id = o.id
                 WHERE s.scan = ?1 AND o.account = ?2",
                params![self.id, account],
            )
            .db()?;
            tx.execute(
                "INSERT OR IGNORE INTO temp.drive_results(scan, key)
                 SELECT scan, key FROM temp.drive_scan WHERE scan = ?1 AND key IS NOT NULL",
                [&self.id],
            )
            .db()?;
            tx.execute(
                "UPDATE temp.drive_results AS r SET (bytes, modified, sha256) = (
                     SELECT bytes, modified, sha256 FROM drive_objects
                     WHERE account = ?2 AND key = r.key
                       AND id NOT IN (SELECT id FROM temp.drive_scan WHERE scan = ?1)
                     ORDER BY id LIMIT 1
                 ) WHERE scan = ?1",
                params![self.id, account],
            )
            .db()?;
            tx.execute(
                "UPDATE temp.drive_results AS r SET (bytes, modified, sha256) = (
                     SELECT bytes, modified, sha256 FROM temp.drive_scan
                     WHERE scan = ?1 AND key = r.key
                     ORDER BY id LIMIT 1
                 ) WHERE scan = ?1
                   AND EXISTS (SELECT 1 FROM temp.drive_scan WHERE scan = ?1 AND key = r.key)
                   AND NOT EXISTS (
                       SELECT 1 FROM drive_objects
                       WHERE account = ?2 AND key = r.key
                         AND id NOT IN (SELECT id FROM temp.drive_scan WHERE scan = ?1)
                         AND id < (SELECT min(id) FROM temp.drive_scan
                                   WHERE scan = ?1 AND key = r.key)
                   )",
                params![self.id, account],
            )
            .db()?;
        } else {
            tx.execute(
                "INSERT INTO temp.drive_results
                 SELECT scan, key, bytes, modified, sha256 FROM temp.drive_scan s
                 WHERE scan = ?1 AND key IS NOT NULL
                   AND id = (SELECT min(id) FROM temp.drive_scan
                             WHERE scan = s.scan AND key = s.key)",
                [&self.id],
            )
            .db()?;
        }
        tx.commit().db()?;
        Ok(true)
    }

    pub fn commit_changes(&self, previous: Option<&str>, tip: &str) -> Result<bool> {
        let account = &self.index.account;
        let mut conn = self.index.shelf.lock();
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .db()?;
        if let Some(previous) = previous {
            let current: Option<String> = tx
                .query_row(
                    "SELECT token FROM drive_checkpoints WHERE account = ?1",
                    [account],
                    |row| row.get(0),
                )
                .optional()
                .db()?;
            if current.as_deref() != Some(previous) {
                return Ok(false);
            }
            tx.execute(
                "DELETE FROM drive_objects WHERE account = ?1
                 AND id IN (SELECT id FROM temp.drive_scan WHERE scan = ?2)",
                params![account, self.id],
            )
            .db()?;
        } else {
            tx.execute("DELETE FROM drive_objects WHERE account = ?1", [account])
                .db()?;
        }
        tx.execute(
            "INSERT INTO drive_objects
             SELECT ?1, id, key, bytes, modified, sha256 FROM temp.drive_scan
             WHERE scan = ?2 AND key IS NOT NULL",
            params![account, self.id],
        )
        .db()?;
        tx.execute(
            "INSERT INTO drive_checkpoints(account, token) VALUES (?1, ?2)
             ON CONFLICT(account) DO UPDATE SET token = excluded.token",
            params![account, tip],
        )
        .db()?;
        tx.commit().db()?;
        Ok(true)
    }

    // Only pairs affected by this scan. Both checksums will be checked again before deleting.
    pub fn duplicate_batch(&self, after: &str) -> Result<Vec<(String, String, String)>> {
        let conn = self.index.shelf.lock();
        let mut stmt = conn
            .prepare_cached(
                "SELECT e.key, w.id, e.id FROM temp.drive_results r
             JOIN drive_objects e ON e.account = ?2 AND e.key = r.key AND e.id > ?3
             JOIN drive_objects w ON w.account = ?2 AND w.id = (
                 SELECT min(id) FROM drive_objects WHERE account = ?2 AND key = r.key
             )
             WHERE r.scan = ?1 AND w.id < e.id AND w.sha256 = e.sha256 AND w.bytes = e.bytes
             ORDER BY e.id LIMIT 64",
            )
            .db()?;
        let rows = stmt
            .query_map(params![self.id, self.index.account, after], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .db()?;
        rows.collect::<rusqlite::Result<_>>().db()
    }

    pub fn batch(&self, after: &str) -> Result<Vec<(String, Option<CloudObject>)>> {
        let conn = self.index.shelf.lock();
        let mut stmt = conn
            .prepare_cached(
                "SELECT key, bytes, modified, sha256 FROM temp.drive_results WHERE scan = ?1 AND key > ?2
                 ORDER BY key LIMIT 64",
            )
            .db()?;
        let rows = stmt
            .query_map(params![self.id, after], |row| {
                let key: String = row.get(0)?;
                let bytes: Option<u64> = row.get(1)?;
                let object = match bytes {
                    Some(bytes) => Some(CloudObject {
                        key: key.clone(),
                        bytes,
                        modified: row.get(2)?,
                        sha256: row.get(3)?,
                    }),
                    None => None,
                };
                Ok((key, object))
            })
            .db()?;
        rows.collect::<rusqlite::Result<_>>().db()
    }
}

impl Drop for Scan<'_> {
    fn drop(&mut self) {
        let conn = self.index.shelf.lock();
        let _ = conn.execute("DELETE FROM temp.drive_scan WHERE scan = ?1", [&self.id]);
        let _ = conn.execute("DELETE FROM temp.drive_results WHERE scan = ?1", [&self.id]);
    }
}

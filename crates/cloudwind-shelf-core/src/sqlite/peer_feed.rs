//! Durable clipboard feed and receive journal. Feed rows point to History, never duplicate payloads.

use rusqlite::{params, Connection, OptionalExtension};

use super::{
    insert_row_with_uid, next_order, query_one, stored_events, to_db, DbResult, SqliteStore,
};
use crate::{error::Result, Item, ItemId, NewItem, RichFormats, ShelfEvent};

const RETENTION_MS: u64 = 7 * 24 * 60 * 60 * 1_000;
pub const MAX_FEED_ENTRIES: usize = 200;
const EPOCH: &str = "peer_feed_epoch";

pub(super) fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch("
        ALTER TABLE items ADD COLUMN sync_uid TEXT;
        ALTER TABLE items ADD COLUMN desktop_peer INTEGER NOT NULL DEFAULT 0;
        UPDATE items SET sync_uid = CASE WHEN substr(id, 1, 3) = 'it-'
            AND length(id) >= 17 AND substr(id, -13, 1) = '-'
            AND substr(id, 4, length(id) - 16) NOT GLOB '*[^0-9]*'
            AND substr(id, -12) NOT GLOB '*[^0-9a-f]*'
            THEN id ELSE lower(hex(randomblob(16))) END;
        CREATE UNIQUE INDEX items_sync_uid ON items(sync_uid) WHERE sync_uid IS NOT NULL;
        CREATE TRIGGER items_default_sync_uid AFTER INSERT ON items WHEN new.sync_uid IS NULL BEGIN
            UPDATE items SET sync_uid = CASE WHEN substr(new.id, 1, 3) = 'it-' AND length(new.id) >= 17
                AND substr(new.id, -13, 1) = '-' AND substr(new.id, 4, length(new.id) - 16) NOT GLOB '*[^0-9]*'
                AND substr(new.id, -12) NOT GLOB '*[^0-9a-f]*'
                THEN new.id ELSE lower(hex(randomblob(16))) END
            WHERE seq = new.seq;
        END;
        CREATE TABLE peer_feed (
            seq INTEGER PRIMARY KEY AUTOINCREMENT,
            group_id TEXT NOT NULL,
            captured_ms INTEGER NOT NULL,
            item_id TEXT REFERENCES items(id) ON DELETE SET NULL,
            bitmap INTEGER NOT NULL,
            remote INTEGER NOT NULL,
            file_modified TEXT
        );
        CREATE INDEX peer_feed_item ON peer_feed(item_id);
        CREATE TABLE peer_cursors (
            source TEXT PRIMARY KEY,
            epoch TEXT NOT NULL,
            seq INTEGER NOT NULL
        ) WITHOUT ROWID;
        CREATE TABLE peer_retired_epochs (
            source TEXT NOT NULL,
            epoch TEXT NOT NULL,
            PRIMARY KEY (source, epoch)
        ) WITHOUT ROWID;
        CREATE TABLE peer_pending (
            source TEXT NOT NULL,
            seq INTEGER NOT NULL,
            sha TEXT NOT NULL,
            entry BLOB NOT NULL,
            failures INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY (source, seq)
        ) WITHOUT ROWID;
        CREATE TABLE peer_echo (
            key TEXT PRIMARY KEY,
            expires_ms INTEGER NOT NULL
        ) WITHOUT ROWID;
        CREATE TRIGGER peer_feed_payload_update
        AFTER UPDATE OF lane, text, file_path, file_name, file_size, mime, sha256, secret_kind,
                        secret_concealed, hidden_from_history ON items
        WHEN old.lane IS NOT new.lane OR old.text IS NOT new.text OR old.file_path IS NOT new.file_path
             OR old.file_name IS NOT new.file_name OR old.file_size IS NOT new.file_size
             OR old.mime IS NOT new.mime OR old.sha256 IS NOT new.sha256
             OR new.secret_kind IS NOT NULL OR new.secret_concealed != 0 OR new.hidden_from_history != 0
        BEGIN
            UPDATE peer_feed SET item_id = NULL WHERE item_id = old.id;
        END;
        CREATE TRIGGER peer_feed_format_delete AFTER DELETE ON item_formats BEGIN
            UPDATE peer_feed SET item_id = NULL WHERE item_id = old.item_id;
        END;
        CREATE TRIGGER peer_feed_format_update AFTER UPDATE OF data ON item_formats WHEN old.data IS NOT new.data BEGIN
            UPDATE peer_feed SET item_id = NULL WHERE item_id = old.item_id;
        END;
        CREATE TRIGGER peer_feed_format_insert AFTER INSERT ON item_formats BEGIN
            UPDATE peer_feed SET item_id = NULL WHERE item_id = new.item_id;
        END;
    ")?;
    super::schema::set_meta(conn, EPOCH, &super::sync::random_hex(conn, 16)?)
}

#[derive(Clone, PartialEq, Eq)]
pub struct FeedCursor {
    pub epoch: String,
    pub seq: u64,
}

impl FeedCursor {
    pub fn parse(value: &str) -> Option<Self> {
        let (epoch, seq) = value.split_once('.')?;
        if epoch.len() != 32
            || !epoch
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return None;
        }
        let seq = seq.parse::<u64>().ok().filter(|n| *n <= i64::MAX as u64)?;
        Some(Self {
            epoch: epoch.to_owned(),
            seq,
        })
    }
}

impl std::fmt::Display for FeedCursor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}", self.epoch, self.seq)
    }
}

pub struct FeedPosition {
    pub seq: u64,
    pub group: String,
    pub captured_ms: u64,
}

pub struct FeedWindow {
    pub cursor: FeedCursor,
    pub reset: bool,
    pub positions: Vec<FeedPosition>,
}

pub struct FeedCapture<'a> {
    pub id: &'a ItemId,
    pub bitmap: bool,
    pub file_modified: Option<&'a str>,
}

pub struct FeedItem {
    pub uid: String,
    pub item: Item,
    pub formats: RichFormats,
    pub bitmap: bool,
    pub remote: bool,
    pub file_modified: Option<String>,
}

pub struct PendingClip {
    pub seq: u64,
    pub sha: String,
    pub entry: Vec<u8>,
    pub failures: u32,
}

fn receive_cursor(conn: &Connection, source: &str) -> rusqlite::Result<Option<FeedCursor>> {
    conn.query_row(
        "SELECT epoch, seq FROM peer_cursors WHERE source = ?1",
        [source],
        |r| {
            Ok(FeedCursor {
                epoch: r.get(0)?,
                seq: r.get(1)?,
            })
        },
    )
    .optional()
}

const ECHO_MS: u64 = 30_000;
/// How long a text can still echo once another copy has followed it.
const FOLLOWED_ECHO_MS: u64 = 5_000;

fn remember_echo(conn: &Connection, key: &str, now: u64) -> rusqlite::Result<()> {
    forget_echoes(conn, now)?;
    conn.execute(
        "INSERT INTO peer_echo VALUES (?1, ?2)
        ON CONFLICT(key) DO UPDATE SET expires_ms = excluded.expires_ms",
        params![key, now + ECHO_MS],
    )?;
    Ok(())
}

/// Only what arrived last can echo. Once something else was copied, the same thing again is a new
/// copy. What belongs to one copy arrives within moments and stays together.
fn forget_echoes(conn: &Connection, now: u64) -> rusqlite::Result<()> {
    conn.execute(
        "DELETE FROM peer_echo WHERE expires_ms <= ?1",
        [now + ECHO_MS - 2_000],
    )?;
    Ok(())
}

fn store_received(
    conn: &Connection,
    uid: &str,
    item: NewItem,
    rich: RichFormats,
) -> Result<Option<(Item, Vec<ShelfEvent>)>> {
    let Some(uid) = super::library_sync::live_clip_uid(conn, uid)? else {
        return Ok(None);
    };
    if let Some(mut known) = query_one(conn, "WHERE sync_uid = ?1", &[&uid])? {
        if known.secret_concealed || known.secret_kind.is_some() {
            return Ok(None);
        }
        let mut events = Vec::new();
        if known.payload.is_pending() {
            // The library announced this file before its bytes came with the clipboard.
            if let crate::Payload::File {
                path,
                sha256: Some(hash),
                ..
            } = &item.payload
            {
                super::library_sync::complete_waiting(
                    conn,
                    &uid,
                    hash,
                    path,
                    &mut events,
                    &mut Vec::new(),
                )?;
                if let Some(complete) = query_one(conn, "WHERE sync_uid = ?1", &[&uid])? {
                    known = complete;
                }
            }
        }
        if item.created_at >= known.created_at {
            known.created_at = item.created_at;
            let order = next_order(conn)?;
            conn.execute(
                "UPDATE items SET created_at = ?1, refreshed_order = ?2 WHERE id = ?3",
                params![to_db(known.created_at), order, known.id.0],
            )
            .db()?;
        }
        if let Some(key) = crate::dedupe_key(&item.payload) {
            remember_echo(conn, &key, super::sync::now_ms()).db()?;
        }
        events.push(ShelfEvent::Changed(known.id.clone()));
        return Ok(Some((known, events)));
    }
    let mut item = insert_row_with_uid(conn, item, None, None, Some(&uid), false)?;
    let events: Vec<_> = stored_events(&item, true, false).collect();
    if let Some(key) = crate::dedupe_key(&item.payload) {
        remember_echo(conn, &key, super::sync::now_ms()).db()?;
    }
    let has_rich = !rich.is_empty();
    if has_rich || item.has_rich {
        conn.execute("DELETE FROM item_formats WHERE item_id = ?1", [&item.id.0])
            .db()?;
        for (format, data) in [("html", rich.html), ("rtf", rich.rtf)] {
            if let Some(data) = data {
                conn.execute(
                    "INSERT INTO item_formats VALUES (?1, ?2, ?3)",
                    params![item.id.0, format, data],
                )
                .db()?;
            }
        }
        item.has_rich = has_rich;
        conn.execute(
            "UPDATE items SET has_rich = ?2 WHERE id = ?1",
            params![item.id.0, item.has_rich],
        )
        .db()?;
    }
    Ok(Some((item, events)))
}

fn append_capture(
    conn: &Connection,
    items: &[FeedCapture<'_>],
    remote: bool,
    now: u64,
) -> Result<usize> {
    let group = super::sync::random_hex(conn, 16).db()?;
    let mut appended = 0;
    {
        let mut insert = conn.prepare_cached("
            INSERT INTO peer_feed(group_id, captured_ms, item_id, bitmap, remote, file_modified)
            SELECT ?1, ?2, id, ?3, ?4, ?5 FROM items
            WHERE id = ?6 AND lane = 'clipboard'
              AND (ptype != 'file' OR (origin_device = 'pc' AND desktop_peer = 0))
              AND saved_from IS NULL AND grain_dictation_id IS NULL AND hidden_from_history = 0
              AND secret_kind IS NULL AND secret_concealed = 0
              AND NOT EXISTS (SELECT 1 FROM peer_echo WHERE key = items.dedupe_key AND expires_ms > ?2
                  AND (items.ptype = 'file' OR expires_ms > ?7
                       OR expires_ms = (SELECT MAX(expires_ms) FROM peer_echo)))
        ").db()?;
        for it in items {
            appended += insert
                .execute(params![
                    group,
                    now,
                    it.bitmap,
                    remote,
                    it.file_modified,
                    it.id.0,
                    now + ECHO_MS - FOLLOWED_ECHO_MS
                ])
                .db()?;
        }
    }
    if appended > 0 {
        forget_echoes(conn, now).db()?;
        // Prune entire groups, including any group straddling the count boundary.
        conn.execute(
            "DELETE FROM peer_feed WHERE seq <= COALESCE((
            SELECT MAX(seq) FROM peer_feed WHERE group_id = (
                SELECT group_id FROM peer_feed ORDER BY seq DESC LIMIT 1 OFFSET 200
            )
        ), 0) OR captured_ms < ?1",
            [now.saturating_sub(RETENTION_MS)],
        )
        .db()?;
    }
    Ok(appended)
}

impl SqliteStore {
    pub fn peer_feed_generation(&self) -> u64 {
        *self
            .peer_feed_wake
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    pub fn wake_peer_feed(&self) {
        let mut generation = self
            .peer_feed_wake
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *generation = generation.wrapping_add(1);
        self.peer_feed_wake.1.notify_all();
    }

    /// Something was copied on this computer, whether or not it is kept.
    pub fn note_own_copy(&self) {
        *self.own_copy.lock().unwrap_or_else(|e| e.into_inner()) = Some(std::time::Instant::now());
    }

    pub fn since_own_copy(&self) -> Option<std::time::Duration> {
        let copied = *self.own_copy.lock().unwrap_or_else(|e| e.into_inner());
        copied.map(|at| at.elapsed())
    }

    pub fn wait_peer_feed(&self, generation: u64, timeout: std::time::Duration) {
        let current = self
            .peer_feed_wake
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _wait = self
            .peer_feed_wake
            .1
            .wait_timeout_while(current, timeout, |v| *v == generation);
    }

    /// Fast path for the common single text copy. History, rich formats, and the feed row commit together.
    pub(crate) fn capture_peer_text(
        &self,
        item: NewItem,
        rich: RichFormats,
        remote: bool,
        now: u64,
    ) -> Result<(Item, bool)> {
        let mut conn = self.lock();
        let tx = conn.transaction().db()?;
        let (mut item, inserted, refreshed) =
            super::insert_or_refresh(&tx, item, None, true, false)?;
        let has_rich = !rich.is_empty();
        let mut rich_changed = false;
        if has_rich || item.has_rich {
            for (format, data) in [("html", rich.html), ("rtf", rich.rtf)] {
                let changed = match data {
                    Some(data) => tx.execute("INSERT INTO item_formats VALUES (?1, ?2, ?3)
                        ON CONFLICT(item_id, format) DO UPDATE SET data = excluded.data WHERE data != excluded.data",
                        params![item.id.0, format, data]).db()?,
                    None => tx.execute("DELETE FROM item_formats WHERE item_id = ?1 AND format = ?2",
                        params![item.id.0, format]).db()?,
                };
                rich_changed |= changed != 0;
            }
            if item.has_rich != has_rich {
                tx.execute(
                    "UPDATE items SET has_rich = ?2 WHERE id = ?1",
                    params![item.id.0, has_rich],
                )
                .db()?;
                item.has_rich = has_rich;
            }
        }
        let appended = append_capture(
            &tx,
            &[FeedCapture {
                id: &item.id,
                bitmap: false,
                file_modified: None,
            }],
            remote,
            now,
        )?;
        tx.commit().db()?;
        self.emit(stored_events(&item, inserted, refreshed || rich_changed));
        if appended > 0 {
            self.wake_peer_feed();
        }
        Ok((item, inserted))
    }

    /// Publish a complete copy together, once all its captured items are known.
    pub fn append_peer_capture(
        &self,
        items: &[FeedCapture<'_>],
        remote: bool,
        now: u64,
    ) -> Result<bool> {
        if items.is_empty() || items.len() > MAX_FEED_ENTRIES {
            return Ok(false);
        }
        let mut conn = self.lock();
        let tx = conn.transaction().db()?;
        let appended = append_capture(&tx, items, remote, now)?;
        tx.commit().db()?;
        if appended > 0 {
            self.wake_peer_feed();
        }
        Ok(appended > 0)
    }

    pub fn peer_feed_window(&self, after: Option<&FeedCursor>, now: u64) -> Result<FeedWindow> {
        let conn = self.lock();
        let mut epoch = super::schema::get_meta(&conn, EPOCH)
            .db()?
            .unwrap_or_default();
        let seq: u64 = conn
            .query_row(
                "SELECT seq FROM sqlite_sequence WHERE name = 'peer_feed'",
                [],
                |r| r.get(0),
            )
            .optional()
            .db()?
            .unwrap_or(0);
        if after.is_some_and(|c| c.epoch == epoch && c.seq > seq) {
            // The other device has seen more than this database knows: an older copy of it was put
            // back, or a power cut took the last copies. New ones would repeat numbers that count
            // as received, so numbering starts afresh.
            epoch = super::sync::random_hex(&conn, 16).db()?;
            super::schema::set_meta(&conn, EPOCH, &epoch).db()?;
        }
        let cutoff = now.saturating_sub(RETENTION_MS);
        let oldest: Option<u64> = conn
            .query_row(
                "SELECT MIN(seq) FROM peer_feed WHERE captured_ms >= ?1",
                [cutoff],
                |r| r.get(0),
            )
            .db()?;
        let mut after_seq = after
            .filter(|c| {
                c.epoch == epoch
                    && c.seq <= seq
                    && c.seq >= oldest.unwrap_or(seq.saturating_add(1)).saturating_sub(1)
            })
            .map(|c| c.seq);
        if let Some(seq) = after_seq {
            after_seq = Some(
                conn.query_row(
                    "
                SELECT COALESCE((
                    SELECT MIN(seq) - 1 FROM peer_feed WHERE group_id = (
                        SELECT group_id FROM peer_feed WHERE seq = ?1
                    ) HAVING MAX(seq) > ?1
                ), ?1)",
                    [seq],
                    |r| r.get(0),
                )
                .db()?,
            );
        }
        let mut stmt = conn
            .prepare_cached(
                "SELECT seq, group_id, captured_ms FROM peer_feed
            WHERE seq > ?1 AND captured_ms >= ?2 ORDER BY seq DESC",
            )
            .db()?;
        let mut rows = stmt.query(params![after_seq.unwrap_or(0), cutoff]).db()?;
        let mut positions: Vec<FeedPosition> = Vec::new();
        while let Some(row) = rows.next().db()? {
            let group = row.get(1).db()?;
            if positions.len() >= 50 && positions.last().is_some_and(|p| p.group != group) {
                break;
            }
            positions.push(FeedPosition {
                seq: row.get(0).db()?,
                group,
                captured_ms: row.get(2).db()?,
            });
        }
        positions.reverse();
        Ok(FeedWindow {
            reset: after_seq.is_none(),
            cursor: FeedCursor { epoch, seq },
            positions,
        })
    }

    pub fn peer_feed_item(&self, seq: u64, now: u64) -> Result<Option<FeedItem>> {
        let conn = self.lock();
        let Some((id, bitmap, remote, file_modified)) = conn
            .query_row(
                "SELECT item_id, bitmap, remote, file_modified FROM peer_feed
             WHERE seq = ?1 AND captured_ms >= ?2 AND item_id IS NOT NULL",
                params![seq, now.saturating_sub(RETENTION_MS)],
                |r| Ok((ItemId(r.get(0)?), r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()
            .db()?
        else {
            return Ok(None);
        };
        let Some(item) = query_one(&conn,
            "WHERE id = ?1 AND lane = 'clipboard'
               AND (ptype != 'file' OR (origin_device = 'pc' AND desktop_peer = 0))
             AND saved_from IS NULL AND hidden_from_history = 0 AND secret_kind IS NULL AND secret_concealed = 0",
            &[&id.0])? else { return Ok(None); };
        let mut formats = RichFormats::default();
        if item.has_rich {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT format, data FROM item_formats WHERE item_id = ?1
                AND (SELECT SUM(length(data)) FROM item_formats WHERE item_id = ?1) <= 1048576",
                )
                .db()?;
            let mut rows = stmt.query([&id.0]).db()?;
            while let Some(row) = rows.next().db()? {
                match row.get::<_, String>(0).db()?.as_str() {
                    "html" => formats.html = Some(row.get(1).db()?),
                    "rtf" => formats.rtf = Some(row.get(1).db()?),
                    _ => {}
                }
            }
        }
        let uid = conn
            .query_row("SELECT sync_uid FROM items WHERE id = ?1", [&id.0], |r| {
                r.get(0)
            })
            .db()?;
        Ok(Some(FeedItem {
            uid,
            item,
            formats,
            bitmap,
            remote,
            file_modified,
        }))
    }

    pub fn peer_receive_cursor(&self, source: &str) -> Result<Option<FeedCursor>> {
        receive_cursor(&self.lock(), source).db()
    }

    /// Advance a source journal atomically with History rows and pending transfers.
    pub fn commit_peer_feed(
        &self,
        source: &str,
        cursor: &FeedCursor,
        entries: Vec<(u64, String, NewItem, RichFormats)>,
        pending: &[PendingClip],
    ) -> Result<Vec<(u64, Item)>> {
        let mut conn = self.lock();
        let tx = conn.transaction().db()?;
        let mut after = 0;
        if let Some(previous) = receive_cursor(&tx, source).db()? {
            if previous.epoch == cursor.epoch {
                after = previous.seq;
                if cursor.seq <= after {
                    return Ok(Vec::new());
                }
            } else {
                let retired = tx
                    .query_row(
                        "SELECT 1 FROM peer_retired_epochs WHERE source = ?1 AND epoch = ?2",
                        params![source, cursor.epoch],
                        |_| Ok(()),
                    )
                    .optional()
                    .db()?
                    .is_some();
                if retired {
                    return Ok(Vec::new());
                }
                tx.execute(
                    "INSERT INTO peer_retired_epochs VALUES (?1, ?2)",
                    params![source, previous.epoch],
                )
                .db()?;
                tx.execute("DELETE FROM peer_pending WHERE source = ?1", [source])
                    .db()?;
            }
        }
        let mut items = Vec::new();
        let mut events = Vec::new();
        for (seq, uid, item, rich) in entries {
            if seq <= after || seq > cursor.seq {
                continue;
            }
            if let Some((item, update)) = store_received(&tx, &uid, item, rich)? {
                items.push((seq, item));
                events.extend(update);
            }
        }
        for p in pending
            .iter()
            .filter(|p| p.seq > after && p.seq <= cursor.seq)
        {
            tx.execute(
                "INSERT INTO peer_pending(source, seq, sha, entry) VALUES (?1, ?2, ?3, ?4)",
                params![source, p.seq, p.sha, p.entry],
            )
            .db()?;
        }
        tx.execute(
            "DELETE FROM peer_pending WHERE source = ?1 AND seq IN (
            SELECT seq FROM (
                SELECT seq,
                    ROW_NUMBER() OVER (ORDER BY seq DESC) AS position,
                    SUM(length(entry)) OVER (ORDER BY seq DESC) AS bytes
                FROM peer_pending WHERE source = ?1
            ) WHERE position > 200 OR bytes > 16777216
        )",
            [source],
        )
        .db()?;
        tx.execute(
            "INSERT INTO peer_cursors VALUES (?1, ?2, ?3)
            ON CONFLICT(source) DO UPDATE SET epoch = excluded.epoch, seq = excluded.seq",
            params![source, cursor.epoch, cursor.seq],
        )
        .db()?;
        tx.commit().db()?;
        self.emit(events);
        Ok(items)
    }

    pub fn peer_pending(&self, source: &str) -> Result<Vec<PendingClip>> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare_cached(
                "SELECT seq, sha, entry, failures FROM peer_pending
            WHERE source = ?1 ORDER BY seq",
            )
            .db()?;
        let rows = stmt
            .query_map([source], |r| {
                Ok(PendingClip {
                    seq: r.get(0)?,
                    sha: r.get(1)?,
                    entry: r.get(2)?,
                    failures: r.get(3)?,
                })
            })
            .db()?;
        rows.collect::<rusqlite::Result<_>>().db()
    }

    pub fn finish_peer_blob(
        &self,
        source: &str,
        seq: u64,
        uid: &str,
        item: NewItem,
        rich: RichFormats,
    ) -> Result<Option<Item>> {
        let mut conn = self.lock();
        let tx = conn.transaction().db()?;
        if tx
            .execute(
                "DELETE FROM peer_pending WHERE source = ?1 AND seq = ?2",
                params![source, seq],
            )
            .db()?
            == 0
        {
            return Ok(None);
        }
        let result = store_received(&tx, uid, item, rich)?;
        tx.commit().db()?;
        Ok(result.map(|(item, events)| {
            self.emit(events);
            item
        }))
    }

    pub fn fail_peer_blob(&self, source: &str, seq: u64, drop: bool) -> Result<()> {
        self.lock()
            .execute(
                if drop {
                    "DELETE FROM peer_pending WHERE source = ?1 AND seq = ?2"
                } else {
                    "UPDATE peer_pending SET failures = failures + 1 WHERE source = ?1 AND seq = ?2"
                },
                params![source, seq],
            )
            .db()?;
        Ok(())
    }

    pub fn forget_peer_feed(&self, source: &str) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction().db()?;
        for sql in [
            "DELETE FROM peer_pending WHERE source = ?1",
            "DELETE FROM peer_cursors WHERE source = ?1",
            "DELETE FROM peer_retired_epochs WHERE source = ?1",
        ] {
            tx.execute(sql, [source]).db()?;
        }
        tx.commit().db()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ItemStore, Lane, Origin, Payload};

    #[test]
    fn migrate_19_preserves_data_and_backfills_item_uids() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shelf.db");
        {
            let mut conn = Connection::open(&path).unwrap();
            super::super::schema::migrate_to(&mut conn, 19).unwrap();
            conn.execute_batch(
                "
                INSERT INTO items(seq, id, kind, lane, ptype, text, origin_device, created_at)
                VALUES (1, 'it-1-0123456789ab', 'text', 'clipboard', 'text', 'existing', 'pc', 1),
                       (2, 'legacy-id', 'text', 'clipboard', 'text', 'legacy', 'pc', 1);
                INSERT INTO item_formats VALUES ('it-1-0123456789ab', 'html', x'3c623e');
                UPDATE items SET has_rich = 1 WHERE seq = 1;
                UPDATE meta SET value = '3' WHERE key = 'next_seq';
            ",
            )
            .unwrap();
        }
        let store = SqliteStore::open(&path, &dir.path().join("shelf")).unwrap();
        let known = ItemId::from("it-1-0123456789ab");
        assert_eq!(
            store.get(&known).unwrap().payload,
            Payload::Text("existing".into())
        );
        assert_eq!(
            store.get_rich_formats(&known).unwrap().html.as_deref(),
            Some(&b"<b>"[..])
        );
        let new = store
            .insert(NewItem::from_text(
                Lane::Clipboard,
                "new",
                Origin::pc(None),
                2,
            ))
            .unwrap();
        let conn = store.lock();
        let uid = |id: &str| -> String {
            conn.query_row("SELECT sync_uid FROM items WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .unwrap()
        };
        assert_eq!(uid(&known.0), known.0);
        assert_eq!(uid("legacy-id").len(), 32);
        assert_eq!(uid(&new.id.0), new.id.0);
        assert_eq!(super::super::schema::user_version(&conn).unwrap(), super::super::SCHEMA_VERSION);
    }

    #[test]
    fn a_text_that_another_one_followed_at_once_can_be_copied_here_soon() {
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteStore::open_in_memory(dir.path()).unwrap();
        let text = |value: &str| NewItem::from_text(Lane::Clipboard, value, Origin::pc(None), 2);
        let received = |seq: u64, value: &str| {
            let cursor = FeedCursor { epoch: "a".repeat(32), seq };
            let uid = format!("{seq:032x}");
            let entry = (seq, uid, text(value), RichFormats::default());
            let stored = store.commit_peer_feed("peer", &cursor, vec![entry], &[]).unwrap();
            assert_eq!(stored.len(), 1);
        };
        received(1, "first");
        std::thread::sleep(std::time::Duration::from_millis(5));
        received(2, "second");
        let now = super::super::sync::now_ms();
        let sent = |value: &str, after_ms: u64| {
            let before = store.peer_feed_window(None, now).unwrap().cursor.seq;
            store
                .capture_peer_text(text(value), RichFormats::default(), false, now + after_ms)
                .unwrap();
            store.peer_feed_window(None, now).unwrap().cursor.seq > before
        };
        // Another tool can still bring either of them back.
        assert!(!sent("first", 1_000));
        assert!(!sent("second", 6_000));
        // By now somebody copied it.
        assert!(sent("first", 6_000));
    }

    #[test]
    fn cursor_retention_keeps_groups_whole_and_expired_rows_unservable() {
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteStore::open_in_memory(dir.path()).unwrap();
        let item = store
            .insert(NewItem::from_text(
                Lane::Clipboard,
                "sample",
                Origin::pc(None),
                2,
            ))
            .unwrap();
        let row = || FeedCapture {
            id: &item.id,
            bitmap: false,
            file_modified: None,
        };
        for _ in 0..194 {
            store.append_peer_capture(&[row()], false, 10_000).unwrap();
        }
        store
            .append_peer_capture(
                &[row(), row(), row(), row(), row(), row(), row(), row()],
                false,
                10_000,
            )
            .unwrap();
        for _ in 0..48 {
            store.append_peer_capture(&[row()], false, 10_000).unwrap();
        }
        let window = store.peer_feed_window(None, 10_001).unwrap();
        assert_eq!(window.positions.len(), 56);
        assert_eq!(window.cursor.seq, 250);
        assert!(window.positions[..8]
            .windows(2)
            .all(|p| p[0].group == p[1].group));
        let expired_at = 10_001 + RETENTION_MS;
        assert!(store.peer_feed_item(250, expired_at).unwrap().is_none());
        assert!(store
            .peer_feed_window(None, expired_at)
            .unwrap()
            .positions
            .is_empty());
        let row_count: u64 = store
            .lock()
            .query_row("SELECT COUNT(*) FROM peer_feed", [], |r| r.get(0))
            .unwrap();
        assert_eq!(row_count, 200);
    }
}

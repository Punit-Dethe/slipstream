//! Switching to a different Google account, and saved copies (ACCOUNT_AND_ALL.md section 3).
//!
//! **Copy format, version 1.** One uncompressed POSIX tar (ustar) file, entries in this order:
//!
//! - `manifest.json`: `{"format":"slipstream-copy","v":1,"created":<unix ms>,"device":"<name>",
//!   "items":<n>,"collections":<n>,"files":[{"entry":"files/0","path":"<original path>"} |
//!   {"entry":"files/1","sealed":"<item id>"}, …]}`
//! - `library.db`: a consistent SQLite snapshot of this device's library (`VACUUM INTO`): All,
//!   every collection including private ones, stars, titles and the sync stamps.
//! - `files/<n>`: every file an item refers to (payloads, thumbnails, link images), and the sealed
//!   blob of each protected file. Files missing on disk are left out.
//!
//! Restoring reads only this file: no account, network or Google service takes part. A newer
//! `v` is refused. Protected items stay sealed to this computer's user account.

use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
};

use rusqlite::{params, Connection, OpenFlags, Transaction};
use serde::{Deserialize, Serialize};

use super::{now_ms_db, path_str, DbResult, SqliteStore, THUMBS_DIR_NAME};
use crate::{
    error::{Result, ShelfError},
    health::StorageHealthKind,
    model::ItemId,
    store::ShelfEvent,
};

const FORMAT: &str = "slipstream-copy";
const VERSION: u32 = 1;
const MANIFEST: &str = "manifest.json";
const LIBRARY: &str = "library.db";
const MANIFEST_LIMIT: u64 = 64 << 20;

/// Library data a copy carries and a restore replaces, parents before children.
const DATA_TABLES: [&str; 10] = [
    "categories",
    "items",
    "item_categories",
    "item_formats",
    "item_secrets",
    "recent_grain_dictations",
    "library_objects",
    "library_fields",
    "library_aliases",
    "library_keys",
];

/// Bookkeeping about what other devices, Drive or the hub have seen. A wipe clears it with the
/// data; a restore starts it afresh.
const SYNC_TABLES: [&str; 11] = [
    "quick_send_exports",
    "library_pending",
    "library_sent",
    "library_source",
    "peer_cursors",
    "peer_echo",
    "peer_feed",
    "peer_pending",
    "peer_retired_epochs",
    "sync_tombstones",
    "source_icons",
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CopySummary {
    pub items: u64,
    pub collections: u64,
    pub files: u64,
}

#[derive(Serialize, Deserialize)]
struct Manifest {
    format: String,
    v: u32,
    created: i64,
    device: String,
    items: u64,
    collections: u64,
    files: Vec<CopyFile>,
}

#[derive(Serialize, Deserialize)]
struct CopyFile {
    entry: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sealed: Option<String>,
}

fn invalid_copy(message: &str) -> ShelfError {
    ShelfError::InvalidInput(message.into())
}

impl SqliteStore {
    /// Local changes that have not reached another device yet: objects whose newest stamp was
    /// made here, after the last time a computer took everything from this one, and not in Drive.
    /// Phones only pull, so a change only a phone has counts as not reached.
    pub fn unsent_changes(&self) -> Result<u64> {
        self.lock()
            .query_row(
                "SELECT count(*) FROM (
                    SELECT o.kind, o.uid, (SELECT f.stamp FROM library_fields f
                        WHERE f.kind = o.kind AND f.uid = o.uid AND f.stamp != ''
                        ORDER BY f.stamp DESC LIMIT 1) AS newest
                    FROM library_objects o) c, library_state s
                 WHERE substr(c.newest, 19) = s.device
                   AND c.newest > coalesce((SELECT value FROM meta
                        WHERE key = 'library_sent_stamp'), '')
                   AND NOT EXISTS (SELECT 1 FROM cloud_rows r
                        WHERE r.kind = c.kind AND r.uid = c.uid AND NOT r.needs)",
                [],
                |r| r.get::<_, i64>(0),
            )
            .db()
            .map(|n| n.max(0) as u64)
    }

    /// Remove everything this device holds for an account: All, every collection including
    /// private ones, their files and thumbnails, and what it knows about other devices, Drive and
    /// the hub. Store the new account's settings in the same transaction as the wipe.
    pub fn clear_for_new_account(&self, account_meta: &[(&str, &str)]) -> Result<()> {
        let mut conn = self.lock();
        let old = self.stored_entries(None)?;
        let removed = item_ids(&conn)?;
        let tx = conn.transaction().db()?;
        clear_library(&tx, &[])?;
        tx.execute("DELETE FROM meta WHERE key GLOB 'vault.*'", [])
            .db()?;
        restart_sync(&tx)?;
        for (key, value) in account_meta {
            tx.execute(
                "INSERT OR REPLACE INTO meta(key, value) VALUES (?1, ?2)",
                params![key, value],
            )
            .db()?;
        }
        tx.commit().db()?;
        drop(conn);
        remove_entries(old);
        let _ = fs::create_dir_all(self.shelf_dir.join(THUMBS_DIR_NAME));
        *self.gc_scan.lock().unwrap_or_else(|err| err.into_inner()) = None;
        self.emit(
            removed
                .into_iter()
                .map(|id| ShelfEvent::Removed(ItemId(id)))
                .chain([ShelfEvent::CountsChanged]),
        );
        Ok(())
    }

    /// Write a copy (format in the module notes) to `dest`, replacing a file already there only
    /// once the new one is complete.
    pub fn write_copy(&self, dest: &Path, device: &str) -> Result<CopySummary> {
        let parent = dest
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let work = tempfile::tempdir_in(parent)?;
        let snapshot = work.path().join(LIBRARY);
        self.lock()
            .execute("VACUUM INTO ?1", [path_str(&snapshot)?])
            .db()?;
        let snap = Connection::open_with_flags(&snapshot, OpenFlags::SQLITE_OPEN_READ_ONLY).db()?;
        let count = |sql: &str| snap.query_row(sql, [], |r| r.get::<_, i64>(0)).db();
        let items = count("SELECT count(*) FROM items")? as u64;
        let collections = count("SELECT count(*) FROM categories")? as u64;
        let mut files = Vec::new();
        let mut sources = Vec::new();
        {
            let mut paths = snap
                .prepare(
                    "SELECT path FROM (SELECT file_path AS path FROM items
                     UNION SELECT thumb FROM items UNION SELECT link_image FROM items
                     UNION SELECT link_favicon FROM items) WHERE path IS NOT NULL ORDER BY path",
                )
                .db()?;
            let mut rows = paths.query([]).db()?;
            while let Some(row) = rows.next().db()? {
                let path: String = row.get(0).db()?;
                if Path::new(&path).is_file() {
                    files.push(CopyFile {
                        entry: format!("files/{}", files.len()),
                        path: Some(path.clone()),
                        sealed: None,
                    });
                    sources.push(PathBuf::from(path));
                }
            }
            let mut sealed = snap
                .prepare("SELECT id FROM items WHERE secret_kind = 'protected_file' AND sealed = 0 ORDER BY id")
                .db()?;
            let mut rows = sealed.query([]).db()?;
            while let Some(row) = rows.next().db()? {
                let id: String = row.get(0).db()?;
                let path = self.sealed_blob_path(&ItemId(id.clone()));
                if path.is_file() {
                    files.push(CopyFile {
                        entry: format!("files/{}", files.len()),
                        path: None,
                        sealed: Some(id),
                    });
                    sources.push(path);
                }
            }
        }
        drop(snap);
        let manifest = Manifest {
            format: FORMAT.into(),
            v: VERSION,
            created: now_ms_db(),
            device: device.into(),
            items,
            collections,
            files,
        };
        let json = serde_json::to_vec(&manifest).map_err(|err| ShelfError::Other(err.into()))?;
        let mut out = tempfile::NamedTempFile::new_in(parent)?;
        {
            let mut tar = BufWriter::new(out.as_file_mut());
            tar_entry(&mut tar, MANIFEST, json.len() as u64, &mut json.as_slice())?;
            tar_file(&mut tar, LIBRARY, &snapshot)?;
            for (file, source) in manifest.files.iter().zip(&sources) {
                tar_file(&mut tar, &file.entry, source)?;
            }
            tar.write_all(&[0; 1024])?;
            tar.flush()?;
        }
        out.as_file().sync_all()?;
        out.persist(dest)
            .map_err(|err| ShelfError::from(err.error))?;
        Ok(CopySummary {
            items,
            collections,
            files: manifest.files.len() as u64,
        })
    }

    /// Replace this device's library with a copy, keeping `keep` in `meta`. What other devices or Drive have is not
    /// touched; this device reads everything again from them afterwards.
    pub fn restore_copy(&self, source: &Path, keep: &[&str]) -> Result<CopySummary> {
        let mut tar = TarReader(BufReader::new(File::open(source)?));
        let not_a_copy = || invalid_copy("This file is not a Slipstream copy.");
        let size = tar.expect(MANIFEST).ok_or_else(not_a_copy)?;
        if size > MANIFEST_LIMIT {
            return Err(not_a_copy());
        }
        let mut json = Vec::new();
        (&mut tar.0).take(size).read_to_end(&mut json)?;
        tar.pad(size)?;
        let manifest: Manifest = serde_json::from_slice(&json).map_err(|_| not_a_copy())?;
        if manifest.format != FORMAT {
            return Err(not_a_copy());
        }
        if manifest.v > VERSION {
            return Err(invalid_copy(
                "This copy was made by a newer Slipstream. Update Slipstream first.",
            ));
        }
        let work = tempfile::Builder::new()
            .prefix(".restore-")
            .tempdir_in(&self.shelf_dir)?;
        let library = work.path().join(LIBRARY);
        let size = tar.expect(LIBRARY).ok_or_else(not_a_copy)?;
        tar.extract(size, &mut File::create(&library)?)?;
        {
            // Opening brings an older copy up to this schema; a damaged one is refused.
            let copy = SqliteStore::open(&library, &work.path().join("shelf"))?;
            if copy.health().kind != StorageHealthKind::Ok || copy.recovered_at.is_some() {
                return Err(invalid_copy("This copy is damaged and cannot be restored."));
            }
        }
        let old = self.stored_entries(Some(work.path()))?;
        let mut by_entry: HashMap<&str, &CopyFile> = manifest
            .files
            .iter()
            .map(|file| (file.entry.as_str(), file))
            .collect();
        let staged_sealed = work.path().join("sealed");
        fs::create_dir_all(&staged_sealed)?;
        let mut moved = Vec::new();
        let mut sealed = Vec::new();
        let restored = (|| {
            let mut files = 0;
            while let Some((name, size)) = tar.next()? {
                let Some(file) = by_entry.remove(name.as_str()) else {
                    tar.skip(size)?;
                    continue;
                };
                if let Some(id) = &file.sealed {
                    let target = staged_sealed.join(format!("{}", sealed.len()));
                    tar.extract(size, &mut File::create(&target)?)?;
                    sealed.push((target, self.sealed_blob_path(&ItemId(id.clone()))));
                } else if let Some(path) = &file.path {
                    let name = Path::new(path)
                        .file_name()
                        .map_or_else(|| "file".into(), |name| name.to_string_lossy().into_owned());
                    let (target, ()) = self.publish_blob(&self.shelf_dir, &name, |out| {
                        tar.extract(size, out)?;
                        Ok(())
                    })?;
                    moved.push((path.clone(), path_str(&target)?.to_owned()));
                } else {
                    tar.skip(size)?;
                    continue;
                }
                files += 1;
            }
            if !by_entry.is_empty() {
                return Err(invalid_copy("This copy is incomplete."));
            }
            let mut conn = self.lock();
            let removed = item_ids(&conn)?;
            conn.execute("ATTACH DATABASE ?1 AS copy", [path_str(&library)?])
                .db()?;
            let swapped = (|| {
                let tx = conn.transaction().db()?;
                clear_library(&tx, keep)?;
                let summary = copy_library(&tx, &moved)?;
                restart_sync(&tx)?;
                tx.commit().db()?;
                Ok::<_, ShelfError>(summary)
            })();
            let _ = conn.execute("DETACH DATABASE copy", []);
            let summary = swapped?;
            self.emit(
                removed
                    .into_iter()
                    .map(|id| ShelfEvent::Removed(ItemId(id)))
                    .chain([ShelfEvent::CountsChanged]),
            );
            Ok::<_, ShelfError>((summary, files))
        })();
        if restored.is_err() {
            for (_, path) in &moved {
                self.discard_blob(Path::new(path));
            }
        }
        let (summary, files) = restored?;
        remove_entries(old);
        if !sealed.is_empty() {
            fs::create_dir_all(self.sealed_dir())?;
        }
        for (staged, target) in sealed {
            fs::rename(staged, target)?;
        }
        *self.gc_scan.lock().unwrap_or_else(|err| err.into_inner()) = None;
        self.old_secrets.store(true, std::sync::atomic::Ordering::Relaxed);
        Ok(CopySummary { files, ..summary })
    }

    /// Everything stored under the shelf folder except the thumbnail and sealed folders
    /// themselves (their contents are listed) and `except`.
    fn stored_entries(&self, except: Option<&Path>) -> Result<Vec<PathBuf>> {
        let mut entries = Vec::new();
        let keep = [THUMBS_DIR_NAME, super::SEALED_DIR_NAME];
        for entry in fs::read_dir(&self.shelf_dir)? {
            let path = entry?.path();
            if Some(path.as_path()) == except {
                continue;
            }
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
            if name.as_deref().is_some_and(|name| keep.contains(&name)) && path.is_dir() {
                for inner in fs::read_dir(&path)? {
                    entries.push(inner?.path());
                }
            } else {
                entries.push(path);
            }
        }
        Ok(entries)
    }
}

fn item_ids(conn: &Connection) -> Result<Vec<String>> {
    let mut query = conn.prepare("SELECT id FROM items").db()?;
    let ids = query
        .query_map([], |r| r.get::<_, String>(0))
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    Ok(ids)
}

fn tables(tx: &Transaction<'_>, pattern: &str) -> Result<Vec<String>> {
    let mut query = tx
        .prepare("SELECT name FROM main.sqlite_schema WHERE type = 'table' AND name GLOB ?1")
        .db()?;
    let names = query
        .query_map([pattern], |r| r.get::<_, String>(0))
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    Ok(names)
}

fn clear_library(tx: &Transaction<'_>, keep: &[&str]) -> Result<()> {
    tx.execute_batch("PRAGMA defer_foreign_keys = ON; UPDATE library_state SET applying = 1;")
        .db()?;
    let mut all: Vec<String> = DATA_TABLES
        .iter()
        .rev()
        .chain(SYNC_TABLES.iter())
        .map(|name| (*name).to_owned())
        .collect();
    all.extend(tables(tx, "cloud_*")?);
    all.extend(tables(tx, "drive_*")?);
    for table in all {
        tx.execute_batch(&format!("DELETE FROM main.\"{table}\";"))
            .db()?;
    }
    super::cloud_sync::ensure_file_usage(tx)?;
    let mut remove = tx
        .prepare(
            "SELECT key FROM main.meta WHERE key GLOB 'cloud_*' OR key GLOB 'library_reread:*'
             OR key IN ('grain_category', 'library_clock_offset', 'library_sent_stamp')",
        )
        .db()?;
    let keys = remove
        .query_map([], |r| r.get::<_, String>(0))
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    drop(remove);
    for key in keys.iter().filter(|key| !keep.contains(&key.as_str())) {
        tx.execute("DELETE FROM main.meta WHERE key = ?1", [key])
            .db()?;
    }
    tx.execute_batch("UPDATE library_state SET applying = 0;")
        .db()
}

/// Everything another device holds a cursor for starts over: the library session, the feed
/// epoch and the phone sync epoch.
fn restart_sync(tx: &Transaction<'_>) -> Result<()> {
    super::library_sync::rotate_session(tx, now_ms_db(), true)?;
    tx.execute_batch(
        "UPDATE meta SET value = lower(hex(randomblob(16))) WHERE key = 'peer_feed_epoch';
         UPDATE sync_state SET rev = max(rev,
                 (SELECT coalesce(max(rev), 0) FROM items),
                 (SELECT coalesce(max(rev), 0) FROM categories)),
             epoch = lower(hex(randomblob(8)));
         UPDATE sync_state SET floor = rev;",
    )
    .db()
}

fn copy_library(tx: &Transaction<'_>, moved: &[(String, String)]) -> Result<CopySummary> {
    tx.execute_batch("UPDATE library_state SET applying = 1;")
        .db()?;
    for table in DATA_TABLES {
        let mut query = tx
            .prepare(
                "SELECT m.name FROM pragma_table_info(?1, 'main') m
                 JOIN pragma_table_info(?1, 'copy') c ON c.name = m.name",
            )
            .db()?;
        let columns = query
            .query_map([table], |r| r.get::<_, String>(0))
            .db()?
            .collect::<rusqlite::Result<Vec<_>>>()
            .db()?
            .into_iter()
            .map(|name| format!("\"{}\"", name.replace('"', "\"\"")))
            .collect::<Vec<_>>()
            .join(", ");
        if columns.is_empty() {
            continue;
        }
        tx.execute_batch(&format!(
            "INSERT OR REPLACE INTO main.\"{table}\" ({columns}) SELECT {columns} FROM copy.\"{table}\";"
        ))
        .db()?;
    }
    tx.execute_batch(
        "CREATE TEMP TABLE restore_paths (
             original TEXT PRIMARY KEY, restored TEXT NOT NULL
         ) WITHOUT ROWID;",
    )
    .db()?;
    {
        let mut insert = tx
            .prepare("INSERT INTO temp.restore_paths VALUES (?1, ?2)")
            .db()?;
        for (original, restored) in moved {
            insert.execute(params![original, restored]).db()?;
        }
    }
    // Only use paths whose bytes were in the archive. A missing attachment with a known
    // digest can be fetched on the next sync, even if the old path now holds another file.
    tx.execute_batch(
        "UPDATE main.items SET
             ptype = CASE WHEN ptype = 'file' AND (secret_concealed = 0 OR sealed != 0)
                               AND sha256 IS NOT NULL AND file_size IS NOT NULL
                               AND mime IS NOT NULL AND file_name IS NOT NULL
                               AND NOT EXISTS (SELECT 1 FROM temp.restore_paths WHERE original = file_path)
                          THEN 'pending_file' ELSE ptype END,
             file_path = (SELECT restored FROM temp.restore_paths WHERE original = file_path),
             thumb = (SELECT restored FROM temp.restore_paths WHERE original = thumb),
             link_image = (SELECT restored FROM temp.restore_paths WHERE original = link_image),
             link_favicon = (SELECT restored FROM temp.restore_paths WHERE original = link_favicon);
         DROP TABLE temp.restore_paths;",
    )
    .db()?;
    // Keep All private if either the saved library or this computer set it to private.
    // New local changes must still pass every stamp and revision the copy brought.
    tx.execute_batch(
        "INSERT OR REPLACE INTO main.meta(key, value)
             SELECT key, value FROM copy.meta WHERE key IN ('grain_category', 'library_all_private')
                 OR key GLOB 'vault.key:*';
         UPDATE main.library_state SET
             millis = max(millis, (SELECT millis FROM copy.library_state)) + 1, counter = 0,
             rev = max(rev, (SELECT rev FROM copy.library_state)) + 1, applying = 0;
         UPDATE main.library_objects SET rev = (SELECT rev FROM main.library_state);",
    )
    .db()?;
    let count = |sql: &str| tx.query_row(sql, [], |r| r.get::<_, i64>(0)).db();
    Ok(CopySummary {
        items: count("SELECT count(*) FROM main.items")? as u64,
        collections: count("SELECT count(*) FROM main.categories")? as u64,
        files: 0,
    })
}

fn remove_entries(paths: Vec<PathBuf>) {
    for path in paths {
        // A file still open elsewhere stays until the orphan clean-up gets to it.
        let _ = if path.is_dir() {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        };
    }
}

// --- A minimal ustar writer and reader: regular files only, short entry names. ---

fn octal(field: &mut [u8], value: u64) {
    let digits = field.len() - 1;
    let text = format!("{value:0digits$o}");
    if text.len() <= digits {
        field[..digits].copy_from_slice(text.as_bytes());
        field[digits] = 0;
    } else {
        // GNU base-256 for sizes over 8 GiB.
        field.fill(0);
        let bytes = value.to_be_bytes();
        let len = field.len();
        field[len - 8..].copy_from_slice(&bytes);
        field[0] |= 0x80;
    }
}

fn tar_entry(out: &mut impl Write, name: &str, size: u64, data: &mut impl Read) -> Result<()> {
    if name.len() > 99 {
        return Err(invalid_copy("entry name too long"));
    }
    let mut header = [0u8; 512];
    header[..name.len()].copy_from_slice(name.as_bytes());
    octal(&mut header[100..108], 0o644);
    octal(&mut header[108..116], 0);
    octal(&mut header[116..124], 0);
    octal(&mut header[124..136], size);
    octal(&mut header[136..148], (now_ms_db() / 1000).max(0) as u64);
    header[148..156].fill(b' ');
    header[156] = b'0';
    header[257..263].copy_from_slice(b"ustar\0");
    header[263..265].copy_from_slice(b"00");
    let sum: u32 = header.iter().map(|&b| u32::from(b)).sum();
    header[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
    out.write_all(&header)?;
    let copied = io::copy(&mut data.take(size), out)?;
    if copied != size || io::copy(&mut data.take(1), &mut io::sink())? != 0 {
        return Err(file_changed());
    }
    out.write_all(&[0; 512][..padding(size)])?;
    Ok(())
}

fn tar_file(out: &mut impl Write, name: &str, path: &Path) -> Result<()> {
    let mut file = File::open(path)?;
    let before = file.metadata()?;
    tar_entry(out, name, before.len(), &mut file)?;
    let after = file.metadata()?;
    if after.len() != before.len() || after.modified().ok() != before.modified().ok() {
        return Err(file_changed());
    }
    Ok(())
}

fn file_changed() -> ShelfError {
    invalid_copy("a file changed while the copy was written")
}

fn padding(size: u64) -> usize {
    ((512 - size % 512) % 512) as usize
}

struct TarReader<R>(R);

impl<R: Read> TarReader<R> {
    /// The next entry's name and size, or `None` at the end of the archive.
    fn next(&mut self) -> Result<Option<(String, u64)>> {
        let mut header = [0u8; 512];
        self.0.read_exact(&mut header)?;
        if header.iter().all(|&b| b == 0) {
            self.0.read_exact(&mut header)?;
            if header.iter().any(|&b| b != 0) {
                return Err(invalid_copy("This copy is damaged."));
            }
            return Ok(None);
        }
        let stored: u32 = parse_octal(&header[148..156]).unwrap_or(u64::MAX) as u32;
        let mut check = header;
        check[148..156].fill(b' ');
        if check.iter().map(|&b| u32::from(b)).sum::<u32>() != stored {
            return Err(invalid_copy("This file is not a Slipstream copy."));
        }
        let end = header[..100].iter().position(|&b| b == 0).unwrap_or(100);
        let name = String::from_utf8_lossy(&header[..end]).into_owned();
        let size = if header[124] & 0x80 != 0 {
            let mut bytes = [0u8; 8];
            bytes.copy_from_slice(&header[128..136]);
            u64::from_be_bytes(bytes)
        } else {
            parse_octal(&header[124..136]).ok_or_else(|| invalid_copy("damaged copy"))?
        };
        Ok(Some((name, size)))
    }

    fn expect(&mut self, name: &str) -> Option<u64> {
        match self.next() {
            Ok(Some((found, size))) if found == name => Some(size),
            _ => None,
        }
    }

    fn extract(&mut self, size: u64, out: &mut impl Write) -> Result<()> {
        let copied = io::copy(&mut (&mut self.0).take(size), out)?;
        if copied != size {
            return Err(invalid_copy("This copy is incomplete."));
        }
        out.flush()?;
        self.pad(size)
    }

    fn skip(&mut self, size: u64) -> Result<()> {
        self.extract(size, &mut io::sink())
    }

    fn pad(&mut self, size: u64) -> Result<()> {
        let mut pad = [0u8; 512];
        self.0.read_exact(&mut pad[..padding(size)])?;
        Ok(())
    }
}

fn parse_octal(field: &[u8]) -> Option<u64> {
    let text = std::str::from_utf8(field).ok()?;
    let text = text.trim_matches(|c: char| c == '\0' || c == ' ');
    if text.is_empty() {
        return Some(0);
    }
    u64::from_str_radix(text, 8).ok()
}

#[cfg(test)]
#[path = "account_tests.rs"]
mod tests;

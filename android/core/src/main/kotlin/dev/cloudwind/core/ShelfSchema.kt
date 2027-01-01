package dev.cloudwind.core

/**
 * The phone's `shelf.db`. The tables up to version 5 show collections and clips and queue edits for
 * a computer with the older protocol. Version 6 adds the mergeable library, of which the same
 * display tables are a projection once this phone belongs to the user's devices. Version 7 adds what
 * the phone knows about the user's cloud, so that none of it has to stay in memory. Version 9 adds the
 * collection switches: which collections stay on this phone, and which cloud rows stay as they were.
 * Version 10 adds the built-in All collection, Drive removal tracking, and All batching. Version 11 adds
 * locked collections and protected items: their keys, and what is hidden because of a lock.
 */
object ShelfSchema {
    const val VERSION = 11

    private val DISPLAY = listOf(
        "CREATE TABLE sync_meta (key TEXT PRIMARY KEY, value TEXT)",
        """CREATE TABLE categories (id TEXT PRIMARY KEY, name TEXT NOT NULL, color TEXT,
            sort_order INTEGER NOT NULL DEFAULT 0, updated INTEGER NOT NULL DEFAULT 0,
            exclude_from_all INTEGER NOT NULL DEFAULT 0)""",
        """CREATE TABLE items (id TEXT PRIMARY KEY, category TEXT NOT NULL, kind TEXT NOT NULL, text TEXT, title TEXT,
            custom_title TEXT, url TEXT, color TEXT, name TEXT, mime TEXT, size INTEGER NOT NULL DEFAULT 0,
            favorite INTEGER NOT NULL DEFAULT 0, source TEXT, created INTEGER NOT NULL DEFAULT 0,
            updated INTEGER NOT NULL DEFAULT 0, has_file INTEGER NOT NULL DEFAULT 0, has_thumb INTEGER NOT NULL DEFAULT 0,
            has_rich INTEGER NOT NULL DEFAULT 0, rich_html TEXT, sha256 TEXT)""",
        "CREATE INDEX items_category ON items(category)",
        "CREATE INDEX items_kind ON items(kind)",
        "CREATE INDEX items_fav ON items(favorite)",
        "CREATE INDEX items_created ON items(created DESC)",
        """CREATE TABLE item_categories (item_id TEXT NOT NULL, category_id TEXT NOT NULL,
            sort_idx INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (item_id, category_id))""",
        "CREATE INDEX item_categories_cat ON item_categories(category_id)",
        "CREATE VIRTUAL TABLE items_fts USING fts4(item_id, content, tokenize=unicode61)",
        """CREATE TABLE pending_ops (id INTEGER PRIMARY KEY AUTOINCREMENT, op_type TEXT NOT NULL, client_id TEXT,
            target_id TEXT, category_id TEXT, add_category_id TEXT, remove_category_id TEXT, kind TEXT, text TEXT,
            name TEXT, mime TEXT, size INTEGER NOT NULL DEFAULT 0, color TEXT, favorite INTEGER, staged_path TEXT,
            created_at INTEGER NOT NULL, state TEXT NOT NULL DEFAULT 'pending', quarantine_reason TEXT,
            error_message TEXT, retry_count INTEGER NOT NULL DEFAULT 0)""",
        "CREATE TABLE recent_categories (category_id TEXT PRIMARY KEY, used_at INTEGER NOT NULL)",
    )

    private val LIBRARY = listOf(
        "ALTER TABLE categories ADD COLUMN match_name TEXT",
        "ALTER TABLE categories ADD COLUMN view_rev INTEGER NOT NULL DEFAULT 0",
        "ALTER TABLE items ADD COLUMN view_rev INTEGER NOT NULL DEFAULT 0",
        "CREATE INDEX categories_match ON categories(match_name)",
        "CREATE INDEX items_view ON items(view_rev)",
        // What disappeared from the lists since a given view revision, and what took its place.
        """CREATE TABLE view_removed (kind INTEGER NOT NULL, id TEXT NOT NULL, view_rev INTEGER NOT NULL,
            replaced_by TEXT, PRIMARY KEY (kind, id)) WITHOUT ROWID""",
        "CREATE INDEX view_removed_rev ON view_removed(view_rev)",
        """CREATE TABLE library_state (id INTEGER PRIMARY KEY CHECK (id = 1), active INTEGER NOT NULL DEFAULT 0,
            rev INTEGER NOT NULL DEFAULT 0, view_rev INTEGER NOT NULL DEFAULT 1, millis INTEGER NOT NULL DEFAULT 0,
            counter INTEGER NOT NULL DEFAULT 0, device TEXT NOT NULL DEFAULT '', replica TEXT NOT NULL DEFAULT '',
            mirror_of TEXT)""",
        "INSERT INTO library_state(id) VALUES (1)",
        // base: 0 = ordinary, 1 = copied from the earlier single-computer mirror, 2 = copied and then edited here.
        """CREATE TABLE library_objects (kind INTEGER NOT NULL, uid TEXT NOT NULL, rev INTEGER NOT NULL DEFAULT 0,
            src TEXT, base INTEGER NOT NULL DEFAULT 0, removed_at INTEGER, PRIMARY KEY (kind, uid)) WITHOUT ROWID""",
        "CREATE INDEX library_revisions ON library_objects(rev)",
        "CREATE INDEX library_base_objects ON library_objects(base) WHERE base != 0",
        "CREATE INDEX library_removed ON library_objects(removed_at) WHERE removed_at IS NOT NULL",
        """CREATE TABLE library_fields (kind INTEGER NOT NULL, uid TEXT NOT NULL, field TEXT NOT NULL,
            value TEXT NOT NULL, stamp TEXT NOT NULL, PRIMARY KEY (kind, uid, field)) WITHOUT ROWID""",
        "CREATE INDEX library_memberships ON library_fields(field, uid) WHERE kind = 1 AND value = 'true'",
        """CREATE TABLE library_aliases (kind INTEGER NOT NULL, alias TEXT NOT NULL, uid TEXT NOT NULL,
            PRIMARY KEY (kind, alias)) WITHOUT ROWID""",
        "CREATE INDEX library_aliases_target ON library_aliases(kind, uid)",
        """CREATE TABLE library_keys (kind INTEGER NOT NULL, key TEXT NOT NULL, uid TEXT NOT NULL,
            PRIMARY KEY (kind, key, uid)) WITHOUT ROWID""",
        "CREATE INDEX library_keys_target ON library_keys(kind, uid)",
        // One opaque cursor for what was read from each computer, one own revision for what it was given.
        """CREATE TABLE library_peers (peer TEXT PRIMARY KEY, cursor TEXT, sent_rev INTEGER NOT NULL DEFAULT 0)
            WITHOUT ROWID""",
        // Files that exist only here until a computer has confirmed them.
        """CREATE TABLE library_files (sha256 TEXT PRIMARY KEY, uid TEXT NOT NULL, path TEXT NOT NULL,
            size INTEGER NOT NULL) WITHOUT ROWID""",
        "CREATE TABLE library_previews (sha256 TEXT PRIMARY KEY, text TEXT NOT NULL) WITHOUT ROWID",
        // Names and pending edits of the earlier mirror, until that computer's collections were read once.
        "CREATE TABLE library_mirror_names (uid TEXT PRIMARY KEY, name TEXT NOT NULL) WITHOUT ROWID",
        """CREATE TABLE library_mirror_edits (kind INTEGER NOT NULL, uid TEXT NOT NULL, field TEXT NOT NULL,
            value TEXT NOT NULL, seen TEXT NOT NULL, PRIMARY KEY (kind, uid, field)) WITHOUT ROWID""",
    )

    private val CLOUD = listOf(
        """CREATE TABLE cloud_state (id INTEGER PRIMARY KEY CHECK (id = 1), account TEXT NOT NULL DEFAULT '', writer TEXT NOT NULL DEFAULT '',
            token TEXT, joined TEXT NOT NULL DEFAULT '', pass INTEGER NOT NULL DEFAULT 0, since INTEGER NOT NULL DEFAULT 1)""",
        "INSERT INTO cloud_state(id) VALUES (1)",
        // What is in the cloud. bucket is set for state files; read: 0 = not yet, 1 = kept in a local copy, 2 = unreadable.
        """CREATE TABLE cloud_objects (id TEXT PRIMARY KEY, key TEXT NOT NULL, size INTEGER NOT NULL, sha256 TEXT, modified TEXT,
            mime TEXT, bucket INTEGER, read INTEGER NOT NULL DEFAULT 0, pass INTEGER NOT NULL DEFAULT 0) WITHOUT ROWID""",
        "CREATE INDEX cloud_objects_key ON cloud_objects(key)",
        "CREATE INDEX cloud_objects_state ON cloud_objects(bucket) WHERE bucket IS NOT NULL",
        // Other ids that a state file gives for a record.
        """CREATE TABLE cloud_links (file TEXT NOT NULL, kind INTEGER NOT NULL, alias TEXT NOT NULL, uid TEXT NOT NULL,
            PRIMARY KEY (file, alias, uid)) WITHOUT ROWID""",
        // The merged state of all files, as one checksum per record, and the same for what is on this phone.
        """CREATE TABLE cloud_rows (kind INTEGER NOT NULL, uid TEXT NOT NULL, bucket INTEGER NOT NULL, digest TEXT NOT NULL,
            pass INTEGER NOT NULL, PRIMARY KEY (kind, uid)) WITHOUT ROWID""",
        "CREATE INDEX cloud_rows_bucket ON cloud_rows(bucket)",
        // due: when a change of another device is passed on if the cloud still lacks it.
        """CREATE TABLE cloud_local (kind INTEGER NOT NULL, uid TEXT NOT NULL, rev INTEGER NOT NULL, bucket INTEGER NOT NULL, digest TEXT,
            own INTEGER NOT NULL, sha256 TEXT, size INTEGER NOT NULL DEFAULT 0, mime TEXT, due INTEGER, PRIMARY KEY (kind, uid)) WITHOUT ROWID""",
        "CREATE INDEX cloud_local_bucket ON cloud_local(bucket, uid)",
        "CREATE TABLE cloud_dirty (bucket INTEGER PRIMARY KEY)",
        // This phone's own state files. phase: 0 = about to be uploaded, 1 = current, 2 = replaced and to be deleted, 3 = deleted.
        """CREATE TABLE cloud_writes (key TEXT PRIMARY KEY, bucket INTEGER NOT NULL, digest TEXT NOT NULL, sha256 TEXT NOT NULL,
            size INTEGER NOT NULL, phase INTEGER NOT NULL, file TEXT, at INTEGER NOT NULL DEFAULT 0) WITHOUT ROWID""",
        "CREATE TABLE cloud_owned (kind INTEGER NOT NULL, uid TEXT NOT NULL, bucket INTEGER NOT NULL, PRIMARY KEY (kind, uid, bucket)) WITHOUT ROWID",
        // Where a long text can be found in the state files.
        "CREATE TABLE cloud_texts (sha256 TEXT NOT NULL, file TEXT NOT NULL, PRIMARY KEY (sha256, file)) WITHOUT ROWID",
        "CREATE TABLE cloud_uploads (key TEXT PRIMARY KEY, id TEXT NOT NULL, sha256 TEXT NOT NULL, started INTEGER NOT NULL DEFAULT 0, session TEXT) WITHOUT ROWID",
        // What this phone tells about itself; phase as in cloud_writes. body is only kept until it is uploaded.
        """CREATE TABLE cloud_introductions (key TEXT PRIMARY KEY, since INTEGER NOT NULL, at INTEGER NOT NULL, digest TEXT NOT NULL,
            phase INTEGER NOT NULL, file TEXT, body TEXT) WITHOUT ROWID""",
        // The newest that every other device tells about itself.
        """CREATE TABLE cloud_devices (writer TEXT PRIMARY KEY, key TEXT NOT NULL, since INTEGER NOT NULL, at INTEGER NOT NULL, body TEXT NOT NULL)
            WITHOUT ROWID""",
    )

    private val SWITCHES = listOf(
        // "Sync with your devices" is off for these collections, on this phone only.
        "CREATE TABLE library_private (uid TEXT PRIMARY KEY) WITHOUT ROWID",
        // 1: the row stays in the cloud as last published, because "Back up to Google Drive" is off for it.
        "ALTER TABLE cloud_local ADD COLUMN held INTEGER NOT NULL DEFAULT 0",
    )

    private val ALL_AND_ACCOUNTS = listOf(
        // Whether the item is shown in the built-in All folder on this device.
        "ALTER TABLE items ADD COLUMN in_all INTEGER NOT NULL DEFAULT 0",
        // 1: item's only cloud-backed membership is `all`, so Drive writes batch at most once per 5 min.
        "ALTER TABLE cloud_local ADD COLUMN all_only INTEGER NOT NULL DEFAULT 0",
        // Last Drive write that included an All-only item, and the scheduled time for the next All batch.
        "ALTER TABLE cloud_state ADD COLUMN all_written_at INTEGER NOT NULL DEFAULT 0",
        "ALTER TABLE cloud_state ADD COLUMN all_batch_due INTEGER",
    )

    private val LOCKS = listOf(
        // The keys of locked collections. key is sealed by the Android Keystore, public is enough to put something in.
        "CREATE TABLE library_vaults (id TEXT PRIMARY KEY, public TEXT NOT NULL, key TEXT NOT NULL) WITHOUT ROWID",
        // Items that no list, count or search shows, because they are in a locked collection.
        // todo: 0 = nothing, 1 = still has to be sealed, 2 = is to be opened again; since: when this phone saw that.
        "CREATE TABLE library_locked (uid TEXT PRIMARY KEY, todo INTEGER NOT NULL, since INTEGER NOT NULL) WITHOUT ROWID",
        "CREATE INDEX library_locked_todo ON library_locked(since) WHERE todo != 0",
        "ALTER TABLE categories ADD COLUMN locked INTEGER NOT NULL DEFAULT 0",
        // Kind of secret of an item that is protected by itself.
        "ALTER TABLE items ADD COLUMN secret TEXT",
        // What a computer with an older version refused. It is offered again, because that computer may have been updated.
        "CREATE TABLE library_refused (peer TEXT NOT NULL, kind INTEGER NOT NULL, uid TEXT NOT NULL, PRIMARY KEY (peer, kind, uid)) WITHOUT ROWID",
    )

    private const val HUB ="""CREATE TABLE cloud_hub (id INTEGER PRIMARY KEY CHECK (id = 1), file TEXT NOT NULL,
        sha256 TEXT NOT NULL, body TEXT NOT NULL)"""

    fun create(db: SqlDb) {
        DISPLAY.forEach { db.run(it) }
        LIBRARY.forEach { db.run(it) }
        CLOUD.forEach { db.run(it) }
        db.run(HUB)
        SWITCHES.forEach { db.run(it) }
        ALL_AND_ACCOUNTS.forEach { db.run(it) }
        LOCKS.forEach { db.run(it) }
    }

    fun upgrade(db: SqlDb, from: Int) {
        if (from < 2) {
            db.run("ALTER TABLE pending_ops ADD COLUMN state TEXT NOT NULL DEFAULT 'pending'")
            db.run("ALTER TABLE pending_ops ADD COLUMN quarantine_reason TEXT")
            db.run("ALTER TABLE pending_ops ADD COLUMN error_message TEXT")
            db.run("ALTER TABLE pending_ops ADD COLUMN retry_count INTEGER NOT NULL DEFAULT 0")
        }
        if (from < 3) db.run("ALTER TABLE items ADD COLUMN sha256 TEXT")
        if (from < 4) {
            db.run("ALTER TABLE categories ADD COLUMN exclude_from_all INTEGER NOT NULL DEFAULT 0")
            db.run("ALTER TABLE items ADD COLUMN custom_title TEXT")
            db.run("ALTER TABLE items ADD COLUMN has_rich INTEGER NOT NULL DEFAULT 0")
            db.run("ALTER TABLE items ADD COLUMN rich_html TEXT")
        }
        if (from < 5) {
            db.run(
                """CREATE TABLE IF NOT EXISTS item_categories (item_id TEXT NOT NULL, category_id TEXT NOT NULL,
                    sort_idx INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (item_id, category_id))""",
            )
            db.run("CREATE INDEX IF NOT EXISTS item_categories_cat ON item_categories(category_id)")
            db.run(
                """INSERT OR IGNORE INTO item_categories(item_id, category_id, sort_idx)
                   SELECT id, category, 0 FROM items WHERE category IS NOT NULL AND category != ''""",
            )
            db.run("ALTER TABLE pending_ops ADD COLUMN add_category_id TEXT")
            db.run("ALTER TABLE pending_ops ADD COLUMN remove_category_id TEXT")
        }
        if (from < 6) {
            LIBRARY.forEach { db.run(it) }
            // Search rows are found by the row of their item from now on, not by reading the whole index.
            db.run("DELETE FROM items_fts")
            db.run(
                """INSERT INTO items_fts(docid, item_id, content) SELECT rowid, id, $SEARCH_TEXT FROM items""",
            )
        }
        if (from < 7) CLOUD.forEach { db.run(it) }
        if (from < 8) db.run(HUB)
        if (from < 9) SWITCHES.forEach { db.run(it) }
        if (from < 10) {
            ALL_AND_ACCOUNTS.forEach { db.run(it) }
            // Keep existing non-excluded items visible in All without bumping rev or overriding newer remote stamps.
            val device = db.first("SELECT device FROM library_state WHERE active = 1") { it.string(0) }?.takeIf { it.isNotEmpty() }
            if (device != null) {
                val oldest = Stamps.format(ClockState(1), device)
                db.run(
                    """INSERT OR IGNORE INTO library_fields(kind, uid, field, value, stamp)
                       SELECT 1, i.id, 'all', 'true', ? FROM items i
                       WHERE EXISTS (
                           SELECT 1 FROM item_categories ic JOIN categories c ON c.id = ic.category_id
                           WHERE ic.item_id = i.id AND c.exclude_from_all = 0 AND lower(trim(c.name)) != 'grain'
                             AND c.id NOT IN (SELECT uid FROM library_private)
                       )""",
                    oldest,
                )
                db.run(
                    """UPDATE items SET in_all = 1 WHERE id IN (
                           SELECT uid FROM library_fields WHERE kind = 1 AND field = 'all' AND value = 'true'
                       )""",
                )
            }
        }
        if (from < 11) {
            LOCKS.forEach { db.run(it) }
            // The last version left out what it did not know of locked collections, so everything is read once more.
            db.run("UPDATE library_peers SET cursor = NULL")
            db.run("INSERT OR IGNORE INTO cloud_dirty(bucket) SELECT DISTINCT bucket FROM cloud_objects WHERE read = 1 AND bucket IS NOT NULL")
            db.run("UPDATE cloud_rows SET digest = ''")
        }
    }

    /** Empties everything, as after a first start. The next library is a new participant. */
    fun clear(db: SqlDb) {
        for (table in CONTENTS) db.run("DELETE FROM $table")
        db.run("UPDATE library_state SET active = 0, view_rev = view_rev + 1, millis = 0, counter = 0, device = '', replica = '', mirror_of = NULL")
        clearCloud(db)
    }

    /** Forgets everything about the cloud, for another account or when signing out. */
    fun clearCloud(db: SqlDb) {
        for (table in CLOUD_CONTENTS) db.run("DELETE FROM $table")
        db.run("UPDATE cloud_state SET account = '', writer = '', token = NULL, joined = '', pass = 0, since = 1, all_written_at = 0, all_batch_due = NULL")
    }

    private val CLOUD_CONTENTS = listOf(
        "cloud_objects", "cloud_links", "cloud_rows", "cloud_local", "cloud_dirty", "cloud_writes", "cloud_owned", "cloud_texts",
        "cloud_uploads", "cloud_introductions", "cloud_devices", "cloud_hub",
    )

    private val CONTENTS = listOf(
        "sync_meta", "categories", "items", "item_categories", "items_fts", "pending_ops", "recent_categories", "view_removed",
        "library_objects", "library_fields", "library_aliases", "library_keys", "library_peers", "library_files",
        "library_previews", "library_mirror_names", "library_mirror_edits", "library_private",
        "library_vaults", "library_locked", "library_refused",
    )

    internal const val SEARCH_TEXT = """coalesce(custom_title || ' ', '') || coalesce(text || ' ', '') ||
        coalesce(title || ' ', '') || coalesce(url || ' ', '') || coalesce(name || ' ', '') ||
        coalesce(source || ' ', '') || coalesce(color, '')"""

    /** Keeps the search entry of one item up to date. Call [unindex] before its row changes or goes. */
    fun index(db: SqlDb, id: String) {
        db.run("INSERT INTO items_fts(docid, item_id, content) SELECT rowid, id, $SEARCH_TEXT FROM items WHERE id = ?", id)
    }

    fun unindex(db: SqlDb, id: String) {
        db.run("DELETE FROM items_fts WHERE docid = (SELECT rowid FROM items WHERE id = ?)", id)
    }
}

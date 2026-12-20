package dev.cloudwind.app

import android.content.ContentValues
import android.content.Context
import android.database.Cursor
import android.database.sqlite.SQLiteDatabase
import android.database.sqlite.SQLiteOpenHelper
import dev.cloudwind.core.ShelfCategory
import dev.cloudwind.core.ShelfChanges
import dev.cloudwind.core.ShelfItem
import java.io.File
import java.util.UUID

/**
 * Local SQLite mirror of the PC's shared shelf categories & items, FTS4 search index,
 * offline pending-operations queue, and recently-picked categories for the Share sheet.
 */
class ShelfDb(context: Context) :
    SQLiteOpenHelper(context.applicationContext, "shelf.db", null, 5),
    ShelfOpStore {

    private val appCtx = context.applicationContext

    override fun onCreate(db: SQLiteDatabase) {
        db.execSQL(
            """CREATE TABLE sync_meta (
                key TEXT PRIMARY KEY,
                value TEXT
            )""",
        )
        db.execSQL(
            """CREATE TABLE categories (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                color TEXT,
                sort_order INTEGER NOT NULL DEFAULT 0,
                updated INTEGER NOT NULL DEFAULT 0,
                exclude_from_all INTEGER NOT NULL DEFAULT 0
            )""",
        )
        db.execSQL(
            """CREATE TABLE items (
                id TEXT PRIMARY KEY,
                category TEXT NOT NULL,
                kind TEXT NOT NULL,
                text TEXT,
                title TEXT,
                custom_title TEXT,
                url TEXT,
                color TEXT,
                name TEXT,
                mime TEXT,
                size INTEGER NOT NULL DEFAULT 0,
                favorite INTEGER NOT NULL DEFAULT 0,
                source TEXT,
                created INTEGER NOT NULL DEFAULT 0,
                updated INTEGER NOT NULL DEFAULT 0,
                has_file INTEGER NOT NULL DEFAULT 0,
                has_thumb INTEGER NOT NULL DEFAULT 0,
                has_rich INTEGER NOT NULL DEFAULT 0,
                rich_html TEXT,
                sha256 TEXT
            )""",
        )
        db.execSQL("CREATE INDEX items_category ON items(category)")
        db.execSQL("CREATE INDEX items_kind ON items(kind)")
        db.execSQL("CREATE INDEX items_fav ON items(favorite)")
        db.execSQL("CREATE INDEX items_created ON items(created DESC)")

        db.execSQL(
            """CREATE TABLE item_categories (
                item_id TEXT NOT NULL,
                category_id TEXT NOT NULL,
                sort_idx INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (item_id, category_id)
            )""",
        )
        db.execSQL("CREATE INDEX item_categories_cat ON item_categories(category_id)")

        db.execSQL(
            """CREATE VIRTUAL TABLE items_fts USING fts4(
                item_id,
                content,
                tokenize=unicode61
            )""",
        )

        db.execSQL(
            """CREATE TABLE pending_ops (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                op_type TEXT NOT NULL,
                client_id TEXT,
                target_id TEXT,
                category_id TEXT,
                add_category_id TEXT,
                remove_category_id TEXT,
                kind TEXT,
                text TEXT,
                name TEXT,
                mime TEXT,
                size INTEGER NOT NULL DEFAULT 0,
                color TEXT,
                favorite INTEGER,
                staged_path TEXT,
                created_at INTEGER NOT NULL,
                state TEXT NOT NULL DEFAULT 'pending',
                quarantine_reason TEXT,
                error_message TEXT,
                retry_count INTEGER NOT NULL DEFAULT 0
            )""",
        )
        db.execSQL(
            """CREATE TABLE recent_categories (
                category_id TEXT PRIMARY KEY,
                used_at INTEGER NOT NULL
            )""",
        )
    }

    override fun onUpgrade(db: SQLiteDatabase, oldVersion: Int, newVersion: Int) {
        if (oldVersion < 2) {
            db.execSQL("ALTER TABLE pending_ops ADD COLUMN state TEXT NOT NULL DEFAULT 'pending'")
            db.execSQL("ALTER TABLE pending_ops ADD COLUMN quarantine_reason TEXT")
            db.execSQL("ALTER TABLE pending_ops ADD COLUMN error_message TEXT")
            db.execSQL("ALTER TABLE pending_ops ADD COLUMN retry_count INTEGER NOT NULL DEFAULT 0")
        }
        if (oldVersion < 3) {
            db.execSQL("ALTER TABLE items ADD COLUMN sha256 TEXT")
        }
        if (oldVersion < 4) {
            db.execSQL("ALTER TABLE categories ADD COLUMN exclude_from_all INTEGER NOT NULL DEFAULT 0")
            db.execSQL("ALTER TABLE items ADD COLUMN custom_title TEXT")
            db.execSQL("ALTER TABLE items ADD COLUMN has_rich INTEGER NOT NULL DEFAULT 0")
            db.execSQL("ALTER TABLE items ADD COLUMN rich_html TEXT")
        }
        if (oldVersion < 5) {
            db.execSQL(
                """CREATE TABLE IF NOT EXISTS item_categories (
                    item_id TEXT NOT NULL,
                    category_id TEXT NOT NULL,
                    sort_idx INTEGER NOT NULL DEFAULT 0,
                    PRIMARY KEY (item_id, category_id)
                )""",
            )
            db.execSQL("CREATE INDEX IF NOT EXISTS item_categories_cat ON item_categories(category_id)")
            db.execSQL(
                """INSERT OR IGNORE INTO item_categories(item_id, category_id, sort_idx)
                   SELECT id, category, 0 FROM items WHERE category IS NOT NULL AND category != ''""",
            )
            db.execSQL("ALTER TABLE pending_ops ADD COLUMN add_category_id TEXT")
            db.execSQL("ALTER TABLE pending_ops ADD COLUMN remove_category_id TEXT")
        }
    }

    // ==================== Sync Metadata ====================

    var cursor: String?
        get() = getMeta(KEY_CURSOR)
        set(v) = setMeta(KEY_CURSOR, v)

    var lastSyncedAtMs: Long
        get() = getMeta(KEY_LAST_SYNCED)?.toLongOrNull() ?: 0L
        set(v) = setMeta(KEY_LAST_SYNCED, v.toString())

    var pcUnsupported: Boolean
        get() = getMeta(KEY_UNSUPPORTED) == "1"
        set(v) {
            if (pcUnsupported != v) {
                setMeta(KEY_UNSUPPORTED, if (v) "1" else "0")
                DataChangeBus.notifyShelfChanged()
            }
        }

    private fun getMeta(key: String): String? =
        readableDatabase.rawQuery("SELECT value FROM sync_meta WHERE key=?", arrayOf(key)).use { c ->
            if (c.moveToFirst() && !c.isNull(0)) c.getString(0) else null
        }

    private fun setMeta(key: String, value: String?) {
        val db = writableDatabase
        if (value == null) {
            db.delete("sync_meta", "key=?", arrayOf(key))
        } else {
            val cv = ContentValues().apply {
                put("key", key)
                put("value", value)
            }
            db.insertWithOnConflict("sync_meta", null, cv, SQLiteDatabase.CONFLICT_REPLACE)
        }
    }

    // ==================== Mirror Read / Write ====================

    fun applyChanges(changes: ShelfChanges, syncedAtMs: Long = System.currentTimeMillis()) {
        val db = writableDatabase
        val removedItems = LinkedHashSet<String>()
        db.beginTransaction()
        try {
            if (changes.full) {
                db.delete("categories", null, null)
                db.delete("items", null, null)
                db.delete("item_categories", null, null)
                db.delete("items_fts", null, null)
            }
            for (catId in changes.deleted.categories) {
                deleteCategoryLocked(db, catId, if (changes.full) null else removedItems)
            }
            for (itemId in changes.deleted.items) {
                deleteItemLocked(db, itemId)
                if (!changes.full) removedItems.add(itemId)
            }
            for (cat in changes.categories) {
                upsertCategoryLocked(db, cat)
            }
            for (item in changes.items) {
                upsertItemLocked(db, item)
                removedItems.remove(item.id)
            }
            if (changes.cursor.isNotBlank()) {
                val cv = ContentValues().apply {
                    put("key", KEY_CURSOR)
                    put("value", changes.cursor)
                }
                db.insertWithOnConflict("sync_meta", null, cv, SQLiteDatabase.CONFLICT_REPLACE)
            }
            val syncCv = ContentValues().apply {
                put("key", KEY_LAST_SYNCED)
                put("value", syncedAtMs.toString())
            }
            db.insertWithOnConflict("sync_meta", null, syncCv, SQLiteDatabase.CONFLICT_REPLACE)
            val supCv = ContentValues().apply {
                put("key", KEY_UNSUPPORTED)
                put("value", "0")
            }
            db.insertWithOnConflict("sync_meta", null, supCv, SQLiteDatabase.CONFLICT_REPLACE)
            db.setTransactionSuccessful()
        } finally {
            db.endTransaction()
        }
        for (itemId in removedItems) {
            ShelfCache.deleteItemFiles(appCtx, itemId)
        }
        DataChangeBus.notifyShelfChanged()
    }

    fun readMirror(): ShelfMirrorState {
        val db = readableDatabase
        val cats = LinkedHashMap<String, ShelfCategory>()
        db.rawQuery(
            "SELECT id, name, color, sort_order, updated, exclude_from_all FROM categories ORDER BY sort_order ASC, name COLLATE NOCASE ASC",
            null,
        ).use { c ->
            while (c.moveToNext()) {
                val cat = ShelfCategory(
                    id = c.getString(0),
                    name = c.getString(1),
                    color = if (c.isNull(2)) null else c.getString(2),
                    order = c.getInt(3),
                    updated = c.getLong(4),
                    exclude_from_all = c.getInt(5) == 1,
                )
                cats[cat.id] = cat
            }
        }
        val memberships = HashMap<String, MutableList<String>>()
        db.rawQuery(
            "SELECT item_id, category_id FROM item_categories ORDER BY item_id ASC, sort_idx ASC",
            null,
        ).use { c ->
            while (c.moveToNext()) {
                memberships.getOrPut(c.getString(0)) { ArrayList(2) }.add(c.getString(1))
            }
        }
        val items = LinkedHashMap<String, ShelfItem>()
        db.rawQuery(
            """SELECT id, category, kind, text, title, custom_title, url, color, name, mime, size, favorite,
                      source, created, updated, has_file, has_thumb, has_rich, rich_html, sha256
               FROM items
               ORDER BY created DESC, updated DESC""",
            null,
        ).use { c ->
            while (c.moveToNext()) {
                val item = readItem(c, memberships)
                items[item.id] = item
            }
        }
        return ShelfMirrorState(cursor = cursor, categories = cats, items = items)
    }

    /** Returns the mirror with optimistic pending operations layered on top for immediate UI display. */
    fun readEffectiveMirror(): ShelfMirrorState =
        ShelfMirrorEngine.withOptimisticOps(readMirror(), listPendingOps())

    /** Fast FTS4 search over synced item ids, returning null if query is empty. */
    fun searchItemIds(query: String): Set<String>? {
        val expr = ShelfMirrorEngine.ftsQuery(query) ?: return null
        return try {
            readableDatabase.rawQuery(
                "SELECT item_id FROM items_fts WHERE items_fts MATCH ?",
                arrayOf(expr),
            ).use { c ->
                buildSet { while (c.moveToNext()) add(c.getString(0)) }
            }
        } catch (_: Exception) {
            null
        }
    }

    override fun upsertCategory(cat: ShelfCategory) {
        val db = writableDatabase
        db.beginTransaction()
        try {
            upsertCategoryLocked(db, cat)
            db.setTransactionSuccessful()
        } finally {
            db.endTransaction()
        }
        DataChangeBus.notifyShelfChanged()
    }

    override fun upsertItem(item: ShelfItem) {
        val db = writableDatabase
        db.beginTransaction()
        try {
            upsertItemLocked(db, item)
            db.setTransactionSuccessful()
        } finally {
            db.endTransaction()
        }
        DataChangeBus.notifyShelfChanged()
    }

    override fun deleteItemLocal(id: String) {
        val db = writableDatabase
        db.beginTransaction()
        try {
            deleteItemLocked(db, id)
            db.setTransactionSuccessful()
        } finally {
            db.endTransaction()
        }
        ShelfCache.deleteItemFiles(appCtx, id)
        DataChangeBus.notifyShelfChanged()
    }

    override fun deleteCategoryLocal(id: String) {
        val db = writableDatabase
        val removedItems = LinkedHashSet<String>()
        db.beginTransaction()
        try {
            deleteCategoryLocked(db, id, removedItems)
            db.setTransactionSuccessful()
        } finally {
            db.endTransaction()
        }
        for (itemId in removedItems) {
            ShelfCache.deleteItemFiles(appCtx, itemId)
        }
        DataChangeBus.notifyShelfChanged()
    }

    private fun upsertCategoryLocked(db: SQLiteDatabase, cat: ShelfCategory) {
        val cv = ContentValues().apply {
            put("id", cat.id)
            put("name", cat.name)
            if (cat.color != null) put("color", cat.color) else putNull("color")
            put("sort_order", cat.order)
            put("updated", cat.updated)
            put("exclude_from_all", if (cat.exclude_from_all) 1 else 0)
        }
        db.insertWithOnConflict("categories", null, cv, SQLiteDatabase.CONFLICT_REPLACE)
    }

    private fun upsertItemLocked(db: SQLiteDatabase, item: ShelfItem) {
        val memberships = item.effectiveCategories
        val primaryCategory = memberships.firstOrNull() ?: item.category
        val cv = ContentValues().apply {
            put("id", item.id)
            put("category", primaryCategory)
            put("kind", item.kind)
            if (item.text != null) put("text", item.text) else putNull("text")
            if (item.title != null) put("title", item.title) else putNull("title")
            if (item.custom_title != null) put("custom_title", item.custom_title) else putNull("custom_title")
            if (item.url != null) put("url", item.url) else putNull("url")
            if (item.color != null) put("color", item.color) else putNull("color")
            if (item.name != null) put("name", item.name) else putNull("name")
            if (item.mime != null) put("mime", item.mime) else putNull("mime")
            put("size", item.size)
            put("favorite", if (item.favorite) 1 else 0)
            if (item.source != null) put("source", item.source) else putNull("source")
            put("created", item.created)
            put("updated", item.updated)
            put("has_file", if (item.has_file) 1 else 0)
            put("has_thumb", if (item.has_thumb) 1 else 0)
            put("has_rich", if (item.has_rich) 1 else 0)
            if (item.rich_html != null) put("rich_html", item.rich_html) else putNull("rich_html")
            if (item.sha256 != null) put("sha256", item.sha256) else putNull("sha256")
        }
        db.insertWithOnConflict("items", null, cv, SQLiteDatabase.CONFLICT_REPLACE)

        db.delete("item_categories", "item_id=?", arrayOf(item.id))
        memberships.forEachIndexed { idx, catId ->
            val mcv = ContentValues().apply {
                put("item_id", item.id)
                put("category_id", catId)
                put("sort_idx", idx)
            }
            db.insertWithOnConflict("item_categories", null, mcv, SQLiteDatabase.CONFLICT_REPLACE)
        }

        db.delete("items_fts", "item_id=?", arrayOf(item.id))
        val searchable = listOfNotNull(item.custom_title, item.text, item.title, item.url, item.name, item.source, item.color)
            .joinToString(" ")
        val fts = ContentValues().apply {
            put("item_id", item.id)
            put("content", searchable)
        }
        db.insert("items_fts", null, fts)
    }

    private fun deleteItemLocked(db: SQLiteDatabase, id: String) {
        db.delete("items", "id=?", arrayOf(id))
        db.delete("item_categories", "item_id=?", arrayOf(id))
        db.delete("items_fts", "item_id=?", arrayOf(id))
    }

    private fun deleteCategoryLocked(
        db: SQLiteDatabase,
        categoryId: String,
        removedItemsOut: MutableSet<String>? = null,
    ) {
        db.delete("categories", "id=?", arrayOf(categoryId))
        val affectedIds = LinkedHashSet<String>()
        db.rawQuery("SELECT item_id FROM item_categories WHERE category_id=?", arrayOf(categoryId)).use { c ->
            while (c.moveToNext()) affectedIds.add(c.getString(0))
        }
        db.rawQuery("SELECT id FROM items WHERE category=?", arrayOf(categoryId)).use { c ->
            while (c.moveToNext()) affectedIds.add(c.getString(0))
        }
        db.delete("item_categories", "category_id=?", arrayOf(categoryId))
        for (id in affectedIds) {
            val nextPrimary = db.rawQuery(
                "SELECT category_id FROM item_categories WHERE item_id=? ORDER BY sort_idx ASC LIMIT 1",
                arrayOf(id),
            ).use { c ->
                if (c.moveToFirst()) c.getString(0) else null
            }
            if (nextPrimary == null) {
                deleteItemLocked(db, id)
                removedItemsOut?.add(id)
            } else {
                val cv = ContentValues().apply { put("category", nextPrimary) }
                db.update("items", cv, "id=?", arrayOf(id))
            }
        }
    }

    private fun readItem(c: Cursor, memberships: Map<String, List<String>>): ShelfItem {
        val id = c.getString(0)
        val cats = memberships[id]?.takeIf { it.isNotEmpty() }
        val primary = cats?.first() ?: c.getString(1)
        return ShelfItem(
            id = id,
            category = primary,
            categories = cats,
            kind = c.getString(2),
            text = if (c.isNull(3)) null else c.getString(3),
            title = if (c.isNull(4)) null else c.getString(4),
            custom_title = if (c.isNull(5)) null else c.getString(5),
            url = if (c.isNull(6)) null else c.getString(6),
            color = if (c.isNull(7)) null else c.getString(7),
            name = if (c.isNull(8)) null else c.getString(8),
            mime = if (c.isNull(9)) null else c.getString(9),
            size = c.getLong(10),
            favorite = c.getInt(11) == 1,
            source = if (c.isNull(12)) null else c.getString(12),
            created = c.getLong(13),
            updated = c.getLong(14),
            has_file = c.getInt(15) == 1,
            has_thumb = c.getInt(16) == 1,
            has_rich = c.getInt(17) == 1,
            rich_html = if (c.isNull(18)) null else c.getString(18),
            sha256 = if (c.isNull(19)) null else c.getString(19),
        )
    }

    // ==================== Pending Operations Queue ====================

    fun enqueueAddTextItem(categoryId: String, kind: String, text: String, clientId: String = UUID.randomUUID().toString()): String {
        val cv = ContentValues().apply {
            put("op_type", OP_ADD_TEXT)
            put("client_id", clientId)
            put("category_id", categoryId)
            put("kind", kind)
            put("text", text)
            put("created_at", System.currentTimeMillis())
        }
        writableDatabase.insert("pending_ops", null, cv)
        recordRecentCategory(categoryId)
        DataChangeBus.notifyShelfChanged()
        return clientId
    }

    fun enqueueAddFileItem(
        categoryId: String,
        kind: String,
        name: String,
        mime: String,
        size: Long,
        stagedPath: String,
        clientId: String = UUID.randomUUID().toString(),
    ): String {
        val cv = ContentValues().apply {
            put("op_type", OP_ADD_FILE)
            put("client_id", clientId)
            put("category_id", categoryId)
            put("kind", kind)
            put("name", name)
            put("mime", mime)
            put("size", size)
            put("staged_path", stagedPath)
            put("created_at", System.currentTimeMillis())
        }
        writableDatabase.insert("pending_ops", null, cv)
        recordRecentCategory(categoryId)
        DataChangeBus.notifyShelfChanged()
        return clientId
    }

    fun enqueueUpdateItem(
        itemId: String,
        favorite: Boolean? = null,
        categoryId: String? = null,
        addCategoryId: String? = null,
        removeCategoryId: String? = null,
    ) {
        val cv = ContentValues().apply {
            put("op_type", OP_UPDATE_ITEM)
            put("target_id", itemId)
            if (favorite != null) put("favorite", if (favorite) 1 else 0) else putNull("favorite")
            if (categoryId != null) put("category_id", categoryId) else putNull("category_id")
            if (addCategoryId != null) put("add_category_id", addCategoryId) else putNull("add_category_id")
            if (removeCategoryId != null) put("remove_category_id", removeCategoryId) else putNull("remove_category_id")
            put("created_at", System.currentTimeMillis())
        }
        writableDatabase.insert("pending_ops", null, cv)
        if (categoryId != null) recordRecentCategory(categoryId)
        if (addCategoryId != null) recordRecentCategory(addCategoryId)
        DataChangeBus.notifyShelfChanged()
    }

    fun enqueueDeleteItem(itemId: String) {
        val cv = ContentValues().apply {
            put("op_type", OP_DELETE_ITEM)
            put("target_id", itemId)
            put("created_at", System.currentTimeMillis())
        }
        writableDatabase.insert("pending_ops", null, cv)
        DataChangeBus.notifyShelfChanged()
    }

    fun enqueueCreateCategory(name: String, color: String? = null, clientId: String = UUID.randomUUID().toString()): String {
        val cv = ContentValues().apply {
            put("op_type", OP_CREATE_CAT)
            put("client_id", clientId)
            put("name", name.trim())
            if (!color.isNullOrBlank()) put("color", color) else putNull("color")
            put("created_at", System.currentTimeMillis())
        }
        writableDatabase.insert("pending_ops", null, cv)
        val tempId = PendingShelfOp.pendingId(clientId)
        recordRecentCategory(tempId)
        DataChangeBus.notifyShelfChanged()
        return tempId
    }

    fun enqueueUpdateCategory(categoryId: String, name: String? = null, color: String? = null) {
        val cv = ContentValues().apply {
            put("op_type", OP_UPDATE_CAT)
            put("target_id", categoryId)
            if (name != null) put("name", name.trim()) else putNull("name")
            if (color != null) put("color", color) else putNull("color")
            put("created_at", System.currentTimeMillis())
        }
        writableDatabase.insert("pending_ops", null, cv)
        DataChangeBus.notifyShelfChanged()
    }

    fun enqueueDeleteCategory(categoryId: String) {
        val cv = ContentValues().apply {
            put("op_type", OP_DELETE_CAT)
            put("target_id", categoryId)
            put("created_at", System.currentTimeMillis())
        }
        writableDatabase.insert("pending_ops", null, cv)
        DataChangeBus.notifyShelfChanged()
    }

    private fun readPendingOp(c: Cursor): PendingShelfOp? {
        val opId = c.getLong(0)
        val type = c.getString(1)
        val clientId = if (c.isNull(2)) null else c.getString(2)
        val targetId = if (c.isNull(3)) null else c.getString(3)
        val categoryId = if (c.isNull(4)) null else c.getString(4)
        val kind = if (c.isNull(5)) null else c.getString(5)
        val text = if (c.isNull(6)) null else c.getString(6)
        val name = if (c.isNull(7)) null else c.getString(7)
        val mime = if (c.isNull(8)) null else c.getString(8)
        val size = c.getLong(9)
        val color = if (c.isNull(10)) null else c.getString(10)
        val fav = if (c.isNull(11)) null else (c.getInt(11) == 1)
        val stagedPath = if (c.isNull(12)) null else c.getString(12)
        val createdAt = c.getLong(13)
        val addCategoryId = if (c.isNull(14)) null else c.getString(14)
        val removeCategoryId = if (c.isNull(15)) null else c.getString(15)

        return when (type) {
            OP_ADD_TEXT -> if (clientId != null && categoryId != null && kind != null && text != null) {
                PendingShelfOp.AddTextItem(opId, clientId, categoryId, kind, text, createdAt)
            } else null
            OP_ADD_FILE -> if (clientId != null && categoryId != null && kind != null && name != null && stagedPath != null) {
                PendingShelfOp.AddFileItem(opId, clientId, categoryId, kind, name, mime ?: "application/octet-stream", size, stagedPath, createdAt)
            } else null
            OP_UPDATE_ITEM -> if (targetId != null) {
                PendingShelfOp.UpdateItem(opId, targetId, fav, categoryId, createdAt, addCategoryId, removeCategoryId)
            } else null
            OP_DELETE_ITEM -> if (targetId != null) {
                PendingShelfOp.DeleteItem(opId, targetId, createdAt)
            } else null
            OP_CREATE_CAT -> if (clientId != null && name != null) {
                PendingShelfOp.CreateCategory(opId, clientId, name, color, createdAt)
            } else null
            OP_UPDATE_CAT -> if (targetId != null) {
                PendingShelfOp.UpdateCategory(opId, targetId, name, color, createdAt)
            } else null
            OP_DELETE_CAT -> if (targetId != null) {
                PendingShelfOp.DeleteCategory(opId, targetId, createdAt)
            } else null
            else -> null
        }
    }

    override fun listPendingOps(): List<PendingShelfOp> =
        readableDatabase.rawQuery(
            """SELECT id, op_type, client_id, target_id, category_id, kind, text, name, mime, size, color, favorite, staged_path, created_at,
                      add_category_id, remove_category_id
               FROM pending_ops
               WHERE state=?
               ORDER BY id ASC""",
            arrayOf(STATE_PENDING),
        ).use { c ->
            buildList {
                while (c.moveToNext()) {
                    readPendingOp(c)?.let { add(it) }
                }
            }
        }

    override fun listQuarantinedOps(): List<QuarantinedShelfOp> =
        readableDatabase.rawQuery(
            """SELECT id, op_type, client_id, target_id, category_id, kind, text, name, mime, size, color, favorite, staged_path, created_at,
                      add_category_id, remove_category_id, quarantine_reason, error_message
               FROM pending_ops
               WHERE state=?
               ORDER BY created_at DESC, id DESC""",
            arrayOf(STATE_QUARANTINED),
        ).use { c ->
            buildList {
                while (c.moveToNext()) {
                    val op = readPendingOp(c) ?: continue
                    val reason = QuarantineReason.fromWire(if (c.isNull(16)) null else c.getString(16))
                    val err = if (c.isNull(17)) null else c.getString(17)
                    val staged = (op as? PendingShelfOp.AddFileItem)?.let { File(it.stagedPath).exists() } ?: true
                    add(QuarantinedShelfOp(op = op, reason = reason, error = err, stagedFileExists = staged))
                }
            }
        }

    fun pendingCount(): Int =
        readableDatabase.rawQuery("SELECT COUNT(*) FROM pending_ops WHERE state=?", arrayOf(STATE_PENDING)).use { c ->
            if (c.moveToFirst()) c.getInt(0) else 0
        }

    override fun removePendingOp(opId: Long) {
        writableDatabase.delete("pending_ops", "id=?", arrayOf(opId.toString()))
        DataChangeBus.notifyShelfChanged()
    }

    override fun quarantinePendingOp(opId: Long, reason: QuarantineReason, error: String?) {
        val cv = ContentValues().apply {
            put("state", STATE_QUARANTINED)
            put("quarantine_reason", reason.wire)
            if (error != null) put("error_message", error.take(240)) else putNull("error_message")
        }
        writableDatabase.update("pending_ops", cv, "id=?", arrayOf(opId.toString()))
        DataChangeBus.notifyShelfChanged()
    }

    override fun incrementOpRetry(opId: Long): Int {
        val db = writableDatabase
        db.beginTransaction()
        try {
            db.execSQL("UPDATE pending_ops SET retry_count = retry_count + 1 WHERE id=?", arrayOf(opId.toString()))
            val count = db.rawQuery("SELECT retry_count FROM pending_ops WHERE id=?", arrayOf(opId.toString())).use { c ->
                if (c.moveToFirst()) c.getInt(0) else 0
            }
            db.setTransactionSuccessful()
            return count
        } finally {
            db.endTransaction()
        }
    }

    /**
     * Applies a compaction of [original] in place: rows dropped by compaction are deleted and merged
     * rows are rewritten under their existing id (so FIFO order and retry counts survive). Only the
     * ids in [original] are touched, so an op enqueued concurrently (share sheet, UI) is never lost.
     */
    override fun replacePendingOps(original: List<PendingShelfOp>, compacted: List<PendingShelfOp>) {
        val keep = compacted.associateBy { it.opId }
        val db = writableDatabase
        db.beginTransaction()
        try {
            for (op in original) {
                val next = keep[op.opId]
                val args = arrayOf(op.opId.toString(), STATE_PENDING)
                if (next == null) {
                    db.delete("pending_ops", "id=? AND state=?", args)
                } else if (next != op) {
                    db.update("pending_ops", opValues(next), "id=? AND state=?", args)
                }
            }
            db.setTransactionSuccessful()
        } finally {
            db.endTransaction()
        }
        DataChangeBus.notifyShelfChanged()
    }

    /** Every payload column of [op] (unused ones null) for an in-place rewrite. */
    private fun opValues(op: PendingShelfOp) = ContentValues().apply {
        for (col in arrayOf(
            "client_id", "target_id", "category_id", "add_category_id", "remove_category_id",
            "kind", "text", "name", "mime", "color", "favorite", "staged_path",
        )) {
            putNull(col)
        }
        put("size", 0L)
        put("created_at", op.createdAt)
        when (op) {
            is PendingShelfOp.AddTextItem -> {
                put("op_type", OP_ADD_TEXT)
                put("client_id", op.clientId)
                put("category_id", op.categoryId)
                put("kind", op.kind)
                put("text", op.text)
            }
            is PendingShelfOp.AddFileItem -> {
                put("op_type", OP_ADD_FILE)
                put("client_id", op.clientId)
                put("category_id", op.categoryId)
                put("kind", op.kind)
                put("name", op.name)
                put("mime", op.mime)
                put("size", op.size)
                put("staged_path", op.stagedPath)
            }
            is PendingShelfOp.UpdateItem -> {
                put("op_type", OP_UPDATE_ITEM)
                put("target_id", op.itemId)
                if (op.favorite != null) put("favorite", if (op.favorite) 1 else 0)
                if (op.categoryId != null) put("category_id", op.categoryId)
                if (op.addCategoryId != null) put("add_category_id", op.addCategoryId)
                if (op.removeCategoryId != null) put("remove_category_id", op.removeCategoryId)
            }
            is PendingShelfOp.DeleteItem -> {
                put("op_type", OP_DELETE_ITEM)
                put("target_id", op.itemId)
            }
            is PendingShelfOp.CreateCategory -> {
                put("op_type", OP_CREATE_CAT)
                put("client_id", op.clientId)
                put("name", op.name)
                if (op.color != null) put("color", op.color)
            }
            is PendingShelfOp.UpdateCategory -> {
                put("op_type", OP_UPDATE_CAT)
                put("target_id", op.categoryId)
                if (op.name != null) put("name", op.name)
                if (op.color != null) put("color", op.color)
            }
            is PendingShelfOp.DeleteCategory -> {
                put("op_type", OP_DELETE_CAT)
                put("target_id", op.categoryId)
            }
        }
    }

    /** Moves a quarantined add op to another category and returns it to the pending queue. */
    fun requeueQuarantinedOpToCategory(opId: Long, newCategoryId: String) {
        val cv = ContentValues().apply {
            put("category_id", newCategoryId)
            put("state", STATE_PENDING)
            putNull("quarantine_reason")
            putNull("error_message")
            put("retry_count", 0)
        }
        writableDatabase.update("pending_ops", cv, "id=? AND state=?", arrayOf(opId.toString(), STATE_QUARANTINED))
        recordRecentCategory(newCategoryId)
        DataChangeBus.notifyShelfChanged()
    }

    /** Permanently deletes a quarantined op and any staged file belonging to it. */
    fun deleteQuarantinedOp(opId: Long, deleteStagedFile: Boolean = true) {
        if (deleteStagedFile) {
            readableDatabase.rawQuery(
                "SELECT staged_path FROM pending_ops WHERE id=?",
                arrayOf(opId.toString()),
            ).use { c ->
                if (c.moveToFirst() && !c.isNull(0)) {
                    try { File(c.getString(0)).delete() } catch (_: Exception) {}
                }
            }
        }
        writableDatabase.delete("pending_ops", "id=?", arrayOf(opId.toString()))
        DataChangeBus.notifyShelfChanged()
    }

    override fun remapPendingCategory(oldCategoryId: String, newCategoryId: String) {
        val db = writableDatabase
        db.beginTransaction()
        try {
            db.execSQL(
                "UPDATE pending_ops SET category_id=? WHERE category_id=? AND state=?",
                arrayOf(newCategoryId, oldCategoryId, STATE_PENDING),
            )
            db.execSQL(
                "UPDATE pending_ops SET add_category_id=? WHERE add_category_id=? AND state=?",
                arrayOf(newCategoryId, oldCategoryId, STATE_PENDING),
            )
            db.execSQL(
                "UPDATE pending_ops SET remove_category_id=? WHERE remove_category_id=? AND state=?",
                arrayOf(newCategoryId, oldCategoryId, STATE_PENDING),
            )
            db.execSQL(
                "UPDATE pending_ops SET target_id=? WHERE target_id=? AND state=? AND op_type IN (?, ?)",
                arrayOf(newCategoryId, oldCategoryId, STATE_PENDING, OP_UPDATE_CAT, OP_DELETE_CAT),
            )
            db.execSQL(
                "INSERT OR REPLACE INTO recent_categories(category_id, used_at) SELECT ?, used_at FROM recent_categories WHERE category_id=?",
                arrayOf(newCategoryId, oldCategoryId),
            )
            db.delete("recent_categories", "category_id=?", arrayOf(oldCategoryId))
            db.setTransactionSuccessful()
        } finally {
            db.endTransaction()
        }
        DataChangeBus.notifyShelfChanged()
    }

    override fun remapPendingItem(oldItemId: String, newItemId: String) {
        writableDatabase.execSQL(
            "UPDATE pending_ops SET target_id=? WHERE target_id=? AND state=? AND op_type IN (?, ?)",
            arrayOf(newItemId, oldItemId, STATE_PENDING, OP_UPDATE_ITEM, OP_DELETE_ITEM),
        )
    }

    // ==================== Recent Categories (for Share Sheet Picker) ====================

    fun recordRecentCategory(categoryId: String, nowMs: Long = System.currentTimeMillis()) {
        val cv = ContentValues().apply {
            put("category_id", categoryId)
            put("used_at", nowMs)
        }
        writableDatabase.insertWithOnConflict("recent_categories", null, cv, SQLiteDatabase.CONFLICT_REPLACE)
    }

    fun recentCategoryOrder(): Map<String, Long> =
        readableDatabase.rawQuery("SELECT category_id, used_at FROM recent_categories", null).use { c ->
            buildMap { while (c.moveToNext()) put(c.getString(0), c.getLong(1)) }
        }

    /** Drops all unsent pending/quarantined edits and staged upload files while keeping synced mirror data. */
    fun clearPendingOps() {
        writableDatabase.delete("pending_ops", null, null)
        File(appCtx.filesDir, "shelf_queue").deleteRecursively()
        DataChangeBus.notifyShelfChanged()
    }

    fun clearAll() {
        val db = writableDatabase
        db.beginTransaction()
        try {
            db.delete("sync_meta", null, null)
            db.delete("categories", null, null)
            db.delete("items", null, null)
            db.delete("item_categories", null, null)
            db.delete("items_fts", null, null)
            db.delete("pending_ops", null, null)
            db.delete("recent_categories", null, null)
            db.setTransactionSuccessful()
        } finally {
            db.endTransaction()
        }
        File(appCtx.filesDir, "shelf_queue").deleteRecursively()
        DataChangeBus.notifyShelfChanged()
    }

    companion object {
        private const val KEY_CURSOR = "cursor"
        private const val KEY_LAST_SYNCED = "last_synced_at"
        private const val KEY_UNSUPPORTED = "pc_unsupported"

        private const val OP_ADD_TEXT = "add_text"
        private const val OP_ADD_FILE = "add_file"
        private const val OP_UPDATE_ITEM = "update_item"
        private const val OP_DELETE_ITEM = "delete_item"
        private const val OP_CREATE_CAT = "create_cat"
        private const val OP_UPDATE_CAT = "update_cat"
        private const val OP_DELETE_CAT = "delete_cat"

        private const val STATE_PENDING = "pending"
        private const val STATE_QUARANTINED = "quarantined"
    }
}

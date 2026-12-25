package dev.cloudwind.app

import dev.cloudwind.core.Explained
import android.content.ContentValues
import android.content.Context
import android.database.Cursor
import android.database.sqlite.SQLiteCursor
import android.database.sqlite.SQLiteDatabase
import android.database.sqlite.SQLiteOpenHelper
import android.database.sqlite.SQLiteProgram
import dev.cloudwind.core.SharedLibrary
import dev.cloudwind.core.ShelfCategory
import dev.cloudwind.core.ShelfChanges
import dev.cloudwind.core.ShelfItem
import dev.cloudwind.core.ShelfSchema
import dev.cloudwind.core.ShelfSync
import dev.cloudwind.core.SqlDb
import dev.cloudwind.core.SqlRow
import java.io.File
import java.io.IOException
import java.util.UUID

/**
 * The phone's collections and clips, their search index and the recently used collections.
 *
 * While this phone belongs to the user's devices, [library] owns everything and the display tables
 * only show it. With a computer that has the older protocol the same tables mirror that one
 * computer, and edits wait in `pending_ops`.
 *
 * One instance per process: the service, workers and UI share its connections and statements.
 */
class ShelfDb private constructor(private val appCtx: Context) :
    SQLiteOpenHelper(appCtx, "shelf.db", null, ShelfSchema.VERSION),
    ShelfOpStore, SqlDb {

    init { setWriteAheadLoggingEnabled(true) }

    private val sql = AndroidSqlDb { writableDatabase }
    private val files = ShelfFiles(appCtx)

    val library = SharedLibrary(
        this,
        files,
        HubClock::now,
        PhoneKeys(appCtx),
        onChange = { shown, local ->
            if (shown) DataChangeBus.notifyShelfChanged()
            if (local) DataChangeBus.notifyLocalEdit()
        },
    )

    override fun onConfigure(db: SQLiteDatabase) {
        db.setMaxSqlCacheSize(SQLiteDatabase.MAX_SQL_CACHE_SIZE)
        // What was encrypted or deleted does not stay readable in the free space of the file.
        db.rawQuery("PRAGMA secure_delete = ON", null).use { it.moveToFirst() }
    }
    override fun onCreate(db: SQLiteDatabase) = ShelfSchema.create(AndroidSqlDb { db })
    override fun onUpgrade(db: SQLiteDatabase, oldVersion: Int, newVersion: Int) =
        ShelfSchema.upgrade(AndroidSqlDb { db }, oldVersion)

    override fun run(sql: String, vararg args: Any?): Int = this.sql.run(sql, *args)
    override fun <T> query(sql: String, vararg args: Any?, read: (SqlRow) -> T): List<T> = this.sql.query(sql, *args, read = read)
    override fun <T> transaction(block: () -> T): T = sql.transaction(block)

    /** An edit goes into the shared library, or into the queue for a computer with the older protocol. */
    private fun <T> edit(queue: () -> T, share: SharedLibrary.() -> T): T {
        if (!library.active) {
            // Decided in one transaction, so joining the devices meanwhile cannot leave an edit behind.
            val queued = transaction { if (library.active) null else listOf(queue()) }
            if (queued != null) {
                DataChangeBus.notifyShelfChanged()
                return queued.single()
            }
        }
        return library.share()
    }

    /** The mirror of one computer is never written once the library has taken over. */
    private fun mirror(block: () -> Unit) {
        val written = transaction { if (library.active) false else { block(); true } }
        if (written) DataChangeBus.notifyShelfChanged()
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
        val removedItems = LinkedHashSet<String>()
        mirror {
            if (changes.full) {
                for (table in arrayOf("categories", "items", "item_categories", "items_fts")) run("DELETE FROM $table")
            }
            for (catId in changes.deleted.categories) {
                deleteCategoryLocked(catId, if (changes.full) null else removedItems)
            }
            for (itemId in changes.deleted.items) {
                deleteItemLocked(itemId)
                if (!changes.full) removedItems.add(itemId)
            }
            for (cat in changes.categories) upsertCategoryLocked(cat)
            for (item in changes.items) {
                upsertItemLocked(item)
                removedItems.remove(item.id)
            }
            if (changes.cursor.isNotBlank()) setMeta(KEY_CURSOR, changes.cursor)
            setMeta(KEY_LAST_SYNCED, syncedAtMs.toString())
            setMeta(KEY_UNSUPPORTED, "0")
        }
        for (itemId in removedItems) ShelfCache.deleteItemFiles(appCtx, itemId)
    }

    private fun readCategories(): LinkedHashMap<String, ShelfCategory> {
        val db = readableDatabase
        val cats = LinkedHashMap<String, ShelfCategory>()
        db.rawQuery(
            """SELECT id, name, color, sort_order, updated, exclude_from_all, id NOT IN (SELECT uid FROM library_private),
               NOT EXISTS (SELECT 1 FROM library_fields f WHERE f.kind = 0 AND f.uid = categories.id AND f.field = 'cloud' AND f.value = 'false'), locked
               FROM categories ORDER BY sort_order ASC, name COLLATE NOCASE ASC""",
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
                    shared = c.getInt(6) == 1,
                    cloud = c.getInt(7) == 1,
                    locked = c.getInt(8) == 1,
                )
                cats[cat.id] = cat
            }
        }
        return cats
    }

    /** The collections and how many clips each has, for choosing one. */
    fun collectionSizes(): Pair<Collection<ShelfCategory>, Map<String, Int>> {
        if (library.active) {
            val sizes = query("SELECT category_id, COUNT(*) FROM item_categories GROUP BY category_id") { it.string(0) to it.long(1).toInt() }
            return readCategories().values to sizes.toMap()
        }
        val mirror = readEffectiveMirror()
        return mirror.categories.values to mirror.items.values.groupingBy { it.category }.eachCount()
    }

    fun readMirror(): ShelfMirrorState {
        val db = readableDatabase
        val cats = readCategories()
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
                      source, created, updated, has_file, has_thumb, has_rich, rich_html, sha256, in_all, secret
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
        if (library.active) readMirror() else ShelfMirrorEngine.withOptimisticOps(readMirror(), listPendingOps())

    /** Fast FTS4 search over synced item ids, returning null if query is empty. */
    fun searchItemIds(query: String): Set<String>? {
        val expr = ShelfMirrorEngine.ftsQuery(query) ?: return null
        return try {
            readableDatabase.rawQuery(
                "SELECT i.id FROM items_fts f JOIN items i ON i.rowid = f.docid WHERE items_fts MATCH ?",
                arrayOf(expr),
            ).use { c ->
                buildSet { while (c.moveToNext()) add(c.getString(0)) }
            }
        } catch (_: Exception) {
            null
        }
    }

    override fun upsertCategory(cat: ShelfCategory) = mirror { upsertCategoryLocked(cat) }

    override fun upsertItem(item: ShelfItem) = mirror { upsertItemLocked(item) }

    override fun deleteItemLocal(id: String) {
        mirror { deleteItemLocked(id) }
        ShelfCache.deleteItemFiles(appCtx, id)
    }

    override fun deleteCategoryLocal(id: String) {
        val removedItems = LinkedHashSet<String>()
        mirror { deleteCategoryLocked(id, removedItems) }
        for (itemId in removedItems) ShelfCache.deleteItemFiles(appCtx, itemId)
    }

    private fun upsertCategoryLocked(cat: ShelfCategory) {
        run(
            """INSERT OR REPLACE INTO categories(id, name, color, sort_order, updated, exclude_from_all)
               VALUES (?, ?, ?, ?, ?, ?)""",
            cat.id, cat.name, cat.color, cat.order, cat.updated, if (cat.exclude_from_all) 1 else 0,
        )
    }

    private fun upsertItemLocked(item: ShelfItem) {
        val memberships = item.effectiveCategories
        // The search entry is found by the row of the item, which a replacement changes.
        ShelfSchema.unindex(this, item.id)
        run(
            """INSERT OR REPLACE INTO items(id, category, kind, text, title, custom_title, url, color, name, mime, size,
               favorite, source, created, updated, has_file, has_thumb, has_rich, rich_html, sha256)
               VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)""",
            item.id, memberships.firstOrNull() ?: item.category, item.kind, item.text, item.title, item.custom_title,
            item.url, item.color, item.name, item.mime, item.size, if (item.favorite) 1 else 0, item.source,
            item.created, item.updated, if (item.has_file) 1 else 0, if (item.has_thumb) 1 else 0,
            if (item.has_rich) 1 else 0, item.rich_html, item.sha256,
        )
        run("DELETE FROM item_categories WHERE item_id = ?", item.id)
        memberships.forEachIndexed { idx, catId ->
            run("INSERT OR REPLACE INTO item_categories(item_id, category_id, sort_idx) VALUES (?, ?, ?)", item.id, catId, idx)
        }
        ShelfSchema.index(this, item.id)
    }

    private fun deleteItemLocked(id: String) {
        ShelfSchema.unindex(this, id)
        run("DELETE FROM items WHERE id = ?", id)
        run("DELETE FROM item_categories WHERE item_id = ?", id)
    }

    private fun deleteCategoryLocked(categoryId: String, removedItemsOut: MutableSet<String>? = null) {
        run("DELETE FROM categories WHERE id = ?", categoryId)
        val affectedIds = LinkedHashSet<String>()
        affectedIds += query("SELECT item_id FROM item_categories WHERE category_id = ?", categoryId) { it.string(0) }
        affectedIds += query("SELECT id FROM items WHERE category = ?", categoryId) { it.string(0) }
        run("DELETE FROM item_categories WHERE category_id = ?", categoryId)
        for (id in affectedIds) {
            val nextPrimary = query(
                "SELECT category_id FROM item_categories WHERE item_id = ? ORDER BY sort_idx ASC LIMIT 1", id,
            ) { it.string(0) }.firstOrNull()
            if (nextPrimary == null) {
                deleteItemLocked(id)
                removedItemsOut?.add(id)
            } else {
                run("UPDATE items SET category = ? WHERE id = ?", nextPrimary, id)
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
            inAll = c.getInt(20) == 1,
            secret = if (c.isNull(21)) null else c.getString(21),
        )
    }

    // ==================== Pending Operations Queue ====================

    private fun queueOp(type: String, values: ContentValues.() -> Unit) {
        val cv = ContentValues().apply {
            put("op_type", type)
            put("created_at", System.currentTimeMillis())
            values()
        }
        writableDatabase.insertOrThrow("pending_ops", null, cv)
    }

    private fun requireCollection(id: String) {
        if (!library.hasCollection(id)) throw Explained("This collection no longer exists.")
    }

    private val origin: String get() = Settings(appCtx).effectiveDeviceName()

    fun enqueueAddTextItem(categoryId: String, kind: String, text: String, clientId: String = UUID.randomUUID().toString()): String = edit(
        queue = {
            queueOp(OP_ADD_TEXT) {
                put("client_id", clientId)
                put("category_id", categoryId)
                put("kind", kind)
                put("text", text)
            }
            clientId
        },
        share = {
            requireCollection(categoryId)
            addText(categoryId, kind, text, origin)
        },
    ).also { recordRecentCategory(categoryId) }

    /** Everything in a locked collection is encrypted right away, also what was too large to do at once. */
    private fun settled(categoryId: String) {
        if (library.active && library.locked.isLocked(categoryId)) LockedKeeper.settleNow(appCtx, categoryId)
    }

    fun enqueueAddFileItem(
        categoryId: String,
        kind: String,
        name: String,
        mime: String,
        size: Long,
        stagedPath: String,
        clientId: String = UUID.randomUUID().toString(),
    ): String = edit(
        queue = {
            queueOp(OP_ADD_FILE) {
                put("client_id", clientId)
                put("category_id", categoryId)
                put("kind", kind)
                put("name", name)
                put("mime", mime)
                put("size", size)
                put("staged_path", stagedPath)
            }
            clientId
        },
        share = {
            requireCollection(categoryId)
            val staged = files.inspect(stagedPath) ?: throw Explained("Couldn't read this file. Try picking it again.")
            addFile(categoryId, kind == ShelfSync.KIND_IMAGE, name, mime, stagedPath, staged, origin)
        },
    ).also {
        recordRecentCategory(categoryId)
        settled(categoryId)
    }

    fun enqueueUpdateItem(
        itemId: String,
        favorite: Boolean? = null,
        categoryId: String? = null,
        addCategoryId: String? = null,
        removeCategoryId: String? = null,
    ) {
        edit(
            queue = {
                queueOp(OP_UPDATE_ITEM) {
                    put("target_id", itemId)
                    if (favorite != null) put("favorite", if (favorite) 1 else 0)
                    put("category_id", categoryId)
                    put("add_category_id", addCategoryId)
                    put("remove_category_id", removeCategoryId)
                }
            },
            share = {
                favorite?.let { setFavorite(itemId, it) }
                categoryId?.let { moveItem(itemId, it) }
                addCategoryId?.let { addToCollection(itemId, it) }
                removeCategoryId?.let { removeFromCollection(itemId, it) }
            },
        )
        for (target in listOfNotNull(categoryId, addCategoryId)) {
            recordRecentCategory(target)
            settled(target)
        }
    }

    /** Hides what is in the collection at once, on every device, and encrypts it. */
    fun lockCategory(categoryId: String) {
        library.locked.lock(categoryId)
        LockedKeeper.settleNow(appCtx, categoryId)
    }

    /** After the unlock. */
    fun removeCategoryLock(categoryId: String) {
        library.locked.removeLock(categoryId)
        LockedKeeper.settleNow(appCtx, categoryId)
    }

    fun enqueueDeleteItem(itemId: String) = edit(
        queue = { queueOp(OP_DELETE_ITEM) { put("target_id", itemId) } },
        share = { deleteItem(itemId) },
    )

    /** Removes [itemId] from [placeId] (a collection uid or `all`). Deletes the item when no place remains. */
    fun enqueueRemoveFromPlace(itemId: String, placeId: String) = edit(
        queue = {
            if (placeId == SharedLibrary.ALL_UID) {
                queueOp(OP_DELETE_ITEM) { put("target_id", itemId) }
            } else {
                queueOp(OP_UPDATE_ITEM) {
                    put("target_id", itemId)
                    put("remove_category_id", placeId)
                }
            }
        },
        share = { removeFromCollection(itemId, placeId) },
    )

    /** Restores an item after a place removal or Delete everywhere (Undo). */
    fun enqueueRestoreItem(itemId: String, places: Collection<String>) {
        if (!library.active) return
        library.restoreItem(itemId, places)
    }

    /**
     * Returns the id of the new collection. [shared] and [cloud] are its two switches, which exist only
     * once this phone is one of the user's devices.
     */
    fun enqueueCreateCategory(
        name: String, color: String? = null, clientId: String = UUID.randomUUID().toString(), shared: Boolean = true, cloud: Boolean = true,
    ): String = edit(
        queue = {
            queueOp(OP_CREATE_CAT) {
                put("client_id", clientId)
                put("name", name.trim())
                put("color", color?.takeIf(String::isNotBlank))
            }
            PendingShelfOp.pendingId(clientId)
        },
        share = { createCollection(name, color, private = !shared).also { if (!cloud) setCloud(it, false) } },
    ).also { recordRecentCategory(it) }

    /** "Sync with your devices" (this phone only) and "Back up to Google Drive" (all devices). */
    fun setCategorySwitches(categoryId: String, shared: Boolean, cloud: Boolean, removeFromDrive: Boolean = false) {
        if (!library.active) return
        library.setShared(categoryId, shared)
        library.setCloud(categoryId, cloud, removeFromDrive = removeFromDrive)
    }

    /** Built-in All switches: "Sync with your devices" (this phone) and "Back up to Google Drive" (all devices). */
    fun setAllSwitches(shared: Boolean, cloud: Boolean, removeFromDrive: Boolean = false) {
        if (!library.active) return
        library.setAllShared(shared)
        library.setAllCloud(cloud, removeFromDrive = removeFromDrive)
    }

    fun enqueueUpdateCategory(categoryId: String, name: String? = null, color: String? = null) = edit(
        queue = {
            queueOp(OP_UPDATE_CAT) {
                put("target_id", categoryId)
                put("name", name?.trim())
                put("color", color)
            }
        },
        share = { updateCollection(categoryId, name, color) },
    )

    fun enqueueDeleteCategory(categoryId: String) = edit(
        queue = { queueOp(OP_DELETE_CAT) { put("target_id", categoryId) } },
        share = { deleteCollection(categoryId) },
    )

    /** Moves this phone's data into the shared library. Repeating it changes nothing. */
    fun joinLibrary(device: String, mirrorOf: String?) {
        if (library.active) return library.activate(device, origin, null)
        // Hashing files can take a while, so it happens before the transaction.
        val staged = query("SELECT staged_path FROM pending_ops WHERE staged_path IS NOT NULL") { it.string(0) }
            .mapNotNull { path -> files.inspect(path)?.let { path to it } }.toMap()
        library.activate(device, origin, mirrorOf, staged)
        pcUnsupported = false
    }

    /** Changes no other device has yet. */
    val unsentCount: Int get() = if (library.active) library.unsent else pendingCount()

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
        if (library.active) {
            when (val op = listQuarantinedOps().firstOrNull { it.opId == opId }?.op ?: return) {
                is PendingShelfOp.AddTextItem -> enqueueAddTextItem(newCategoryId, op.kind, op.text)
                is PendingShelfOp.AddFileItem -> enqueueAddFileItem(newCategoryId, op.kind, op.name, op.mime, op.size, op.stagedPath)
                else -> Unit
            }
            return deleteQuarantinedOp(opId, deleteStagedFile = false)
        }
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
            put("category_id", library.canonicalCollection(categoryId))
            put("used_at", nowMs)
        }
        writableDatabase.insertWithOnConflict("recent_categories", null, cv, SQLiteDatabase.CONFLICT_REPLACE)
    }

    fun recentCategoryOrder(): Map<String, Long> =
        readableDatabase.rawQuery("SELECT category_id, used_at FROM recent_categories", null).use { c ->
            buildMap { while (c.moveToNext()) put(c.getString(0), c.getLong(1)) }
        }.let { used ->
            // Collections found to be the same one since then share their place.
            if (!library.active) used else buildMap { used.entries.sortedBy { it.value }.forEach { put(library.canonicalCollection(it.key), it.value) } }
        }

    /** Drops edits queued for a computer with the older protocol. The shared library keeps everything. */
    fun clearPendingOps() {
        if (library.active) return
        writableDatabase.delete("pending_ops", null, null)
        File(appCtx.filesDir, "shelf_queue").deleteRecursively()
        DataChangeBus.notifyShelfChanged()
    }

    fun clearAll() {
        transaction { ShelfSchema.clear(this) }
        File(appCtx.filesDir, "shelf_queue").deleteRecursively()
        DataChangeBus.notifyShelfReset()
    }

    companion object {
        @Volatile private var instance: ShelfDb? = null

        operator fun invoke(context: Context): ShelfDb = instance ?: synchronized(this) {
            instance ?: ShelfDb(context.applicationContext).also { instance = it }
        }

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

/** [SqlDb] on the platform's SQLite. Values keep their type, which `rawQuery` would turn into text. */
internal class AndroidSqlDb(private val db: () -> SQLiteDatabase) : SqlDb {
    private fun SQLiteProgram.bindValues(args: Array<out Any?>) = args.forEachIndexed { index, value ->
        when (value) {
            null -> bindNull(index + 1)
            is String -> bindString(index + 1, value)
            is Long -> bindLong(index + 1, value)
            is Int -> bindLong(index + 1, value.toLong())
            else -> throw IllegalArgumentException("Unsupported value")
        }
    }

    override fun run(sql: String, vararg args: Any?): Int = db().compileStatement(sql).use { statement ->
        statement.bindValues(args)
        statement.executeUpdateDelete()
    }

    override fun <T> query(sql: String, vararg args: Any?, read: (SqlRow) -> T): List<T> =
        db().rawQueryWithFactory({ _, driver, table, query ->
            query.bindValues(args)
            SQLiteCursor(driver, table, query)
        }, sql, null, "").use { cursor ->
            val row = object : SqlRow {
                override fun text(column: Int): String? = cursor.getString(column)
                override fun long(column: Int): Long = cursor.getLong(column)
            }
            buildList { while (cursor.moveToNext()) add(read(row)) }
        }

    override fun <T> transaction(block: () -> T): T {
        val database = db()
        database.beginTransactionNonExclusive()
        try {
            return block().also { database.setTransactionSuccessful() }
        } finally {
            database.endTransaction()
        }
    }
}

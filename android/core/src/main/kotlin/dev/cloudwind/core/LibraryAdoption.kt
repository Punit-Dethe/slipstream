package dev.cloudwind.core

import kotlinx.serialization.builtins.MapSerializer
import kotlinx.serialization.builtins.serializer

/** Moves the lists and the edit queue of schema version 5 into the library, inside one transaction. */
internal class LibraryAdoption(
    private val db: SqlDb,
    private val files: LibraryFiles,
    private val change: LibraryChange,
    private val origin: String,
    private val staged: Map<String, StagedFile>,
) {
    private val mirrored = change.state.mirrorOf != null
    private val base = if (mirrored) 1 else 0
    private val stamp = change.mirrorStamp()
    private val collections = HashMap<String, String>()
    private val items = HashMap<String, String>()

    fun run() {
        adoptCollections()
        adoptItems()
        replayQueue()
        remapRefused()
        rememberIds()
        db.run("DELETE FROM sync_meta WHERE key = 'cursor'")
        change.everythingShownAnew()
    }

    private fun adoptCollections() {
        val rows = db.query("SELECT id, name, color, sort_order FROM categories") {
            ShelfCategory(it.string(0), it.string(1), it.text(2), it.long(3).toInt())
        }
        for (row in rows) {
            val uid = randomId()
            collections[row.id] = uid
            change.newObject(CATEGORY, uid, base)
            change.put(CATEGORY, uid, "name", quote(row.name), stamp)
            change.put(CATEGORY, uid, "color", quote(row.color), stamp)
            change.put(CATEGORY, uid, "order", row.order.coerceAtLeast(0).toString(), stamp)
            change.put(CATEGORY, uid, "deleted", "false", stamp)
            change.put(CATEGORY, uid, OWNER + change.state.replica, quote(uid), "")
            db.run("UPDATE categories SET id = ?, match_name = ? WHERE id = ?", uid, normalizedName(row.name), row.id)
            db.run("UPDATE item_categories SET category_id = ? WHERE category_id = ?", uid, row.id)
            db.run("UPDATE items SET category = ? WHERE category = ?", uid, row.id)
            db.run("UPDATE recent_categories SET category_id = ? WHERE category_id = ?", uid, row.id)
            if (mirrored) db.run("INSERT INTO library_mirror_names(uid, name) VALUES (?, ?)", uid, normalizedName(row.name))
            else change.mark(CATEGORY, uid, removed = false)
        }
    }

    private fun adoptItems() {
        val within = HashMap<String, MutableList<String>>()
        db.query("SELECT item_id, category_id FROM item_categories ORDER BY item_id, sort_idx") {
            within.getOrPut(it.string(0)) { ArrayList(1) }.add(it.string(1))
        }
        for (id in db.query("SELECT id FROM items") { it.string(0) }) {
            val row = db.first("$ITEM_COLUMNS FROM items WHERE id = ?", id) { shelfItem(it, within) } ?: continue
            // The computer's own ids are valid everywhere, so most items are recognized by them at once.
            val uid = if (LibraryRules.itemId(id)) id else randomId()
            items[id] = uid
            val content = content(row)
            change.newObject(ITEM, uid, base)
            change.put(ITEM, uid, "content", encode(content), stamp)
            change.put(ITEM, uid, "title", quote(row.custom_title), stamp)
            change.put(ITEM, uid, "favorite", row.favorite.toString(), stamp)
            change.put(ITEM, uid, "deleted", "false", stamp)
            row.source?.let { change.put(ITEM, uid, "origin", quote(it), stamp) }
            change.put(ITEM, uid, "created", row.created.coerceAtLeast(0).toString(), stamp)
            for (collection in row.effectiveCategories) {
                if (!isMember(collection)) continue
                change.put(ITEM, uid, collection, "true", stamp)
                matchKey(collection, content)?.let { change.addKey(it, uid) }
            }
            if (row.effectiveCategories.any { !db.excludedFromAll(it) }) {
                change.put(ITEM, uid, SharedLibrary.ALL_UID, "true", stamp)
                db.run("UPDATE items SET in_all = 1 WHERE id = ?", id)
            }
            if (uid != id) {
                db.run("UPDATE items SET id = ? WHERE id = ?", uid, id)
                db.run("UPDATE item_categories SET item_id = ? WHERE item_id = ?", uid, id)
            }
            if (!mirrored) change.mark(ITEM, uid, removed = false)
        }
    }

    private fun content(row: ShelfItem): LibraryContent = when (row.kind) {
        ShelfSync.KIND_IMAGE, ShelfSync.KIND_FILE -> LibraryContent(
            row.kind, name = row.name, mime = row.mime, size = row.size, sha256 = Outbox.normalizeSha256(row.sha256),
        )
        ShelfSync.KIND_LINK -> text(ShelfSync.KIND_LINK, row, row.url ?: row.text)
        ShelfSync.KIND_COLOR -> text(ShelfSync.KIND_COLOR, row, row.color ?: row.text)
        else -> text(ShelfSync.KIND_TEXT, row, row.text)
    }

    /** The older protocol shortened long text. Only a complete one can be told to others. */
    private fun text(kind: String, row: ShelfItem, value: String?): LibraryContent {
        val formats = row.rich_html?.let { mapOf("html" to GroupIdentity.encode(it.toByteArray())) }.orEmpty()
        return if (row.has_file || value == null || LibraryRules.bytes(value) > LibraryPage.INLINE_BYTES) {
            LibraryContent(kind, size = row.size, sha256 = Outbox.normalizeSha256(row.sha256), formats = formats, preview = value)
        } else {
            LibraryContent(kind, text = value, formats = formats)
        }
    }

    // ==================== The queue ====================

    private class Op(row: SqlRow) {
        val id = row.long(0)
        val type = row.string(1)
        val client = row.text(2)
        val target = row.text(3)
        val collection = row.text(4)
        val kind = row.text(5)
        val text = row.text(6)
        val name = row.text(7)
        val mime = row.text(8)
        val color = row.text(9)
        val favorite = row.text(10)?.let { it == "1" }
        val path = row.text(11)
        val at = row.long(12)
        val add = row.text(13)
        val remove = row.text(14)
    }

    private fun collection(id: String?) = id?.let { collections[it] }
    private fun item(id: String?) = id?.let { items[it] }

    /** In the order and with the times in which the edits were made. */
    private fun replayQueue() {
        val ops = db.query(
            """SELECT id, op_type, client_id, target_id, category_id, kind, text, name, mime, color, favorite, staged_path, created_at,
               add_category_id, remove_category_id FROM pending_ops WHERE state = 'pending' ORDER BY id""",
        ) { Op(it) }
        for (op in ops) {
            if (replay(op)) {
                db.run("DELETE FROM pending_ops WHERE id = ?", op.id)
            } else {
                // Nothing is dropped silently: it joins the edits that wait for the user's decision.
                val reason = if (op.type.startsWith("add_") && collection(op.collection) == null) "category_unavailable" else "rejected"
                db.run("UPDATE pending_ops SET state = 'quarantined', quarantine_reason = ? WHERE id = ?", reason, op.id)
            }
        }
    }

    private fun replay(op: Op): Boolean {
        when (op.type) {
            "create_cat" -> {
                val uid = change.createCollection(op.name?.takeIf(String::isNotBlank) ?: return false, op.color, op.at)
                collections["pending:" + op.client] = uid
                db.run("UPDATE OR REPLACE recent_categories SET category_id = ? WHERE category_id = ?", uid, "pending:" + op.client)
            }
            "update_cat" -> collection(op.target)?.let { uid ->
                remembering(CATEGORY, uid) { change.updateCollection(uid, op.name, op.color, op.at) }
            }
            "delete_cat" -> collection(op.target)?.let { uid ->
                remembering(CATEGORY, uid) { change.deleteCollection(uid, op.at) }
            }
            "add_text" -> {
                val text = op.text ?: return false
                val content = SharedLibrary.textContent(op.kind.orEmpty(), text)
                val target = collection(op.collection) ?: return false
                val path = content.sha256?.let { hash ->
                    db.savePreview(hash, text)
                    files.save(hash, text.toByteArray())
                }
                items["pending:" + op.client] = change.addItem(target, content, path, origin, op.at)
            }
            "add_file" -> {
                val target = collection(op.collection) ?: return false
                val path = op.path ?: return false
                val file = staged[path] ?: files.inspect(path) ?: return false
                val content = SharedLibrary.fileContent(
                    op.kind == ShelfSync.KIND_IMAGE, op.name ?: "file", op.mime ?: "application/octet-stream", file,
                )
                items["pending:" + op.client] = change.addItem(target, content, path, origin, op.at)
            }
            // An item that is no longer in the lists was deleted on the computer, which was also the
            // end of such an edit before.
            "delete_item" -> item(op.target)?.let { uid -> remembering(ITEM, uid) { change.deleteItem(uid, op.at) } }
            "update_item" -> item(op.target)?.let { uid ->
                remembering(ITEM, uid) {
                    op.favorite?.let { value -> change.editItem(uid, op.at) { mapOf("favorite" to value.toString()) } }
                    collection(op.collection)?.let { change.moveItem(uid, it, op.at) }
                    collection(op.add)?.let { change.addToCollection(uid, it, op.at) }
                    collection(op.remove)?.let { change.removeFromCollection(uid, it, op.at) }
                }
            }
            else -> return false
        }
        return true
    }

    /** Notes what the user saw before the edit, see [LibraryChange.repeatMirrorEdits]. */
    private fun remembering(kind: Int, uid: String, edit: () -> Unit) {
        if (!mirrored || !db.exists("SELECT 1 FROM library_objects WHERE kind = ? AND uid = ? AND base != 0", kind, uid)) return edit()
        val before = db.fields(kind, uid)
        edit()
        for ((field, value) in db.fields(kind, uid)) {
            if (field.startsWith(OWNER) || value == before[field]) continue
            val seen = if (field == "deleted") seenState(kind, uid, before)
                else before[field]?.v ?: if (isMember(field)) "false" else "null"
            db.run("INSERT OR IGNORE INTO library_mirror_edits(kind, uid, field, value, seen) VALUES (?, ?, ?, ?, ?)", kind, uid, field, value.v, seen)
            db.run("UPDATE library_mirror_edits SET value = ? WHERE kind = ? AND uid = ? AND field = ?", value.v, kind, uid, field)
        }
    }

    /** The object as that computer knew it, without the edits made here before it was deleted. */
    private fun seenState(kind: Int, uid: String, before: Fields): String {
        val state = before.filterKeys { if (kind == CATEGORY) it == "name" || it == "color" else it == "title" || it == "favorite" || isMember(it) }
            .mapValuesTo(HashMap()) { it.value.v }
        db.query("SELECT field, seen FROM library_mirror_edits WHERE kind = ? AND uid = ? AND field != 'deleted'", kind, uid) {
            state[it.string(0)] = it.string(1)
        }
        return libraryJson.encodeToString(MapSerializer(String.serializer(), String.serializer()), state)
    }

    /** A list that is on screen during the move still has the earlier ids. */
    private fun rememberIds() {
        for ((kind, ids) in listOf(CATEGORY to collections, ITEM to items)) for ((id, uid) in ids) if (id != uid) {
            db.run("INSERT OR REPLACE INTO library_aliases(kind, alias, uid) VALUES (?, ?, ?)", kind + EARLIER, id, uid)
        }
    }

    /** Edits a computer had refused keep waiting for the user's decision, now under the new ids. */
    private fun remapRefused() {
        for (op in db.query("SELECT id, category_id FROM pending_ops") { it.long(0) to it.text(1) }) {
            collection(op.second)?.let { db.run("UPDATE pending_ops SET category_id = ? WHERE id = ?", it, op.first) }
        }
    }
}

package dev.cloudwind.core

/** Where files and long texts that exist only on this phone are kept outside the database. */
interface LibraryFiles {
    /** Keeps [bytes] as a local original and returns its path. */
    fun save(sha256: String, bytes: ByteArray): String
    /** Keeps the contents of [source] as a local original without holding it all in memory. */
    fun saveFile(sha256: String, source: java.io.File): String = save(sha256, source.readBytes())
    /** Null when the file cannot be read any more. */
    fun inspect(path: String): StagedFile?
    fun delete(path: String)
    /** A copy of a file that is not a local original, such as one that was downloaded. */
    fun cached(sha256: String): java.io.File? = null
    /** Where a file can be put together before it is kept. Whoever asks deletes it. */
    fun temporary(): java.io.File = java.io.File.createTempFile("library", null)
    /** A picture of at most [limit] bytes to go into the box with the file. */
    fun thumbnail(source: java.io.File, mime: String?, limit: Int): ByteArray? = null
    /** Item [uid] was encrypted: its pictures and, if [sha256] is given, all copies of that file must go. */
    fun forget(uid: String, sha256: String?) {}
}

data class StagedFile(val sha256: String, val size: Long)

/** A file or long text of which no computer has confirmed a copy yet. */
data class LocalOriginal(val uid: String, val sha256: String, val path: String, val size: Long) {
    override fun toString() = "LocalOriginal($size bytes)"
}

/** [upTo] goes to [SharedLibrary.acknowledge] once the computer has taken [page]. */
data class LibraryBatch(val page: LibraryPage, val upTo: Long, val more: Boolean)

/** What the lists have to change since an earlier [rev]. Removed ids may have been replaced by another one. */
data class LibraryView(
    val rev: Long,
    val full: Boolean,
    val collections: List<ShelfCategory> = emptyList(),
    val items: List<ShelfItem> = emptyList(),
    val removedCollections: Map<String, String?> = emptyMap(),
    val removedItems: Map<String, String?> = emptyMap(),
    val allShared: Boolean = true,
    val allCloud: Boolean = false,
)

/**
 * The collections of all the user's devices (docs/COLLECTION_SYNC.md). Every field carries the time
 * of the action that set it, and the newest action wins wherever it was made. Merging is independent
 * of order and repetition. The display tables only show the result, so one change touches one row.
 *
 * Every public function is one transaction and nothing is cached, so service, workers and UI can use
 * the same database at the same time.
 */
class SharedLibrary(
    private val db: SqlDb,
    private val files: LibraryFiles,
    private val now: () -> Long = System::currentTimeMillis,
    keys: KeyWrap = KeyWrap.None,
    /** Called after a transaction that changed the lists, or that made something to tell the others. */
    private val onChange: (shown: Boolean, local: Boolean) -> Unit = { _, _ -> },
) {
    internal val vaults = Vaults(db, keys)
    /** Locked collections and protected items. */
    val locked = LockedItems(this, db, files, now)

    /** False while the phone still follows one computer with the older protocol, or none. */
    val active: Boolean get() = db.exists("SELECT 1 FROM library_state WHERE active = 1")

    internal fun <T> write(
        local: Boolean = true,
        cloud: Set<String>? = null,
        cloudItems: Set<String> = emptySet(),
        block: LibraryChange.() -> T,
    ): T {
        var shown = false
        var changed = false
        var replaced = emptyList<Pair<String, LibraryContent>>()
        val result = db.transaction {
            val state = db.first("SELECT rev, view_rev, millis, counter, device, replica, mirror_of FROM library_state") {
                LibraryState(it.long(0), it.long(1), ClockState(it.long(2), it.long(3).toInt()), it.string(4), it.string(5), it.text(6))
            }!!
            val before = state.rev
            val change = LibraryChange(db, files, now, state, cloud, cloudItems, vaults)
            val result = change.block()
            change.finish()
            db.run(
                "UPDATE library_state SET rev = ?, view_rev = ?, millis = ?, counter = ?, device = ?, replica = ?, mirror_of = ?",
                state.rev, state.view, state.clock.millis, state.clock.counter, state.device, state.replica, state.mirrorOf,
            )
            shown = change.shown
            changed = state.rev != before
            replaced = change.replaced
            if (replaced.isNotEmpty()) db.run("INSERT OR REPLACE INTO sync_meta(key, value) VALUES ('$TIDY', '1')")
            result
        }
        for ((uid, content) in replaced) forgetFiles(uid, content.sha256)
        if (shown || changed) onChange(shown, local && changed)
        return result
    }

    /** After an item was encrypted or opened: nothing keeps its earlier file, unless another item has the same. */
    private fun forgetFiles(uid: String, sha256: String?) {
        val unused = sha256?.takeUnless { holder(it) != null }
        if (unused != null) {
            original(unused)?.let { files.delete(it.path) }
            confirmed(unused)
            db.run("DELETE FROM library_previews WHERE sha256 = ?", unused)
        }
        files.forget(uid, unused)
    }

    /** A live item with this file. */
    private fun holder(sha256: String): String? = db.query(
        """SELECT o.uid FROM library_fields f JOIN library_objects o ON o.kind = 1 AND o.uid = f.uid
           WHERE f.kind = 1 AND f.field = 'content' AND o.removed_at IS NULL AND instr(f.value, ?) > 0""", sha256,
    ) { it.string(0) }.firstOrNull { content(db.fields(ITEM, it))?.sha256 == sha256 }

    // ==================== Actions of the user ====================

    /** A [private] collection never appears on another device. */
    fun createCollection(name: String, color: String? = null, at: Long? = null, private: Boolean = false): String =
        write { createCollection(name, color, at, private) }
    /** "Sync with your devices", for this phone only. */
    fun setShared(id: String, shared: Boolean, at: Long? = null) = write { setPrivate(id, !shared, at) }
    /** "Back up to Google Drive", for all devices. With [removeFromDrive], removes it from Drive state. */
    fun setCloud(id: String, on: Boolean, at: Long? = null, removeFromDrive: Boolean = false) =
        write { setCloud(id, on, at, removeFromDrive) }
    fun allShared(): Boolean = !db.private(ALL_UID)
    fun allCloud(): Boolean = !db.cloudOff(ALL_UID)
    fun setAllShared(shared: Boolean, at: Long? = null) = write { setPrivate(ALL_UID, !shared, at) }
    fun setAllCloud(on: Boolean, at: Long? = null, removeFromDrive: Boolean = false) =
        write { setCloud(ALL_UID, on, at, removeFromDrive) }
    fun updateCollection(id: String, name: String? = null, color: String? = null, at: Long? = null) = write { updateCollection(id, name, color, at) }
    fun deleteCollection(id: String, at: Long? = null) = write { deleteCollection(id, at) }

    /** Text, link or color. Long text is kept like a file, as it also travels. */
    fun addText(collection: String, kind: String, text: String, origin: String, at: Long? = null, includeInAll: Boolean? = null): String {
        val content = textContent(kind, text)
        locked.checkTarget(collection)
        return write {
            val path = content.sha256?.let { hash ->
                db.savePreview(hash, text)
                files.save(hash, text.toByteArray())
            }
            addItem(collection, content, path, origin, at, includeInAll)
        }.also(locked::added)
    }

    fun addFile(
        collection: String, image: Boolean, name: String, mime: String, path: String, file: StagedFile, origin: String,
        at: Long? = null, includeInAll: Boolean? = null,
    ): String {
        locked.checkTarget(collection)
        return write { addItem(collection, fileContent(image, name, mime, file), path, origin, at, includeInAll) }.also(locked::added)
    }

    fun setFavorite(id: String, favorite: Boolean, at: Long? = null) = write { editItem(id, at) { mapOf("favorite" to favorite.toString()) } }
    fun setTitle(id: String, title: String?, at: Long? = null) {
        if (locked.boxed(id)) return locked.edit(id, title = title.orEmpty())
        write { editItem(id, at) { mapOf("title" to quote(title)) } }
    }
    fun setText(id: String, text: String, at: Long? = null): Unit = if (locked.holds(id)) locked.edit(id, text = text) else write {
        editItem(id, at) { current ->
            content(current)?.let { mapOf("content" to encode(LibraryContent(it.kind, text = text))) }.orEmpty()
        }
    }
    /** What is in a locked collection is in no other one, so adding it to one takes it out of the locked one. */
    fun addToCollection(id: String, collection: String, at: Long? = null) = place(id, collection) { addToCollection(id, collection, at) }
    fun removeFromCollection(id: String, collection: String, at: Long? = null) = write { removeFromCollection(id, collection, at) }
    fun removeFromAll(id: String, at: Long? = null) = write { removeFromCollection(id, ALL_UID, at) }
    fun moveItem(id: String, collection: String, at: Long? = null) = place(id, collection) { moveItem(id, collection, at) }

    private fun place(id: String, collection: String, change: LibraryChange.() -> Unit) {
        locked.checkTarget(collection)
        if (!locked.isLocked(collection) && locked.hides(id)) return locked.moveOut(id, collection)
        write(block = change)
        locked.added(id)
    }
    fun deleteItem(id: String, at: Long? = null) = write { deleteItem(id, at) }
    fun restoreItem(id: String, places: Collection<String>, at: Long? = null) = write { restoreItem(id, places, at) }

    // ==================== Exchange with one computer ====================

    fun cursor(peer: String): String? = db.first("SELECT cursor FROM library_peers WHERE peer = ?", peer) { it.text(0) }

    /** Merges one page. With [remember] its cursor is stored in the same transaction. */
    fun apply(peer: String, page: LibraryPage, remember: Boolean = true) = write(local = false) {
        val received = LinkedHashSet<Pair<Int, String>>()
        for (entry in page.collections) if (LibraryRules.valid(entry)) received += CATEGORY to mergeCollection(peer, entry)
        for (entry in page.items) if (LibraryRules.valid(entry)) received += ITEM to mergeItem(peer, entry)
        showQueued()
        if (state.mirrorOf != null) repeatMirrorEdits(received)
        if (remember) {
            // A computer that starts over may have lost what it was told earlier.
            if (page.full && cursor(peer) != null) db.run("UPDATE library_peers SET sent_rev = 0 WHERE peer = ?", peer)
            db.run(
                "INSERT INTO library_peers(peer, cursor) VALUES (?, ?) ON CONFLICT(peer) DO UPDATE SET cursor = excluded.cursor",
                peer, page.cursor,
            )
        }
    }

    /**
     * Merges what the cloud holds. [identities] are all collections it tells apart, by every id they
     * have. Long texts are inline there; here they are kept like a file, as those from a computer.
     */
    internal fun applyCloud(collections: List<LibraryCollection>, items: List<LibraryItem>, identities: Set<String>) =
        write(local = false, cloud = identities, cloudItems = items.flatMapTo(HashSet(items.size)) { listOf(it.uid) + it.aliases }) {
            collections.forEach { mergeCollection(CLOUD, it) }
            for (item in items) mergeItem(CLOUD, item.content?.let { field ->
                val text = field.v.text ?: return@let null
                val kept = textContent(field.v.kind, text)
                if (kept.text != null) return@let null
                db.savePreview(kept.sha256!!, text)
                item.copy(content = Field(kept.copy(formats = field.v.formats), field.t))
            } ?: item)
        }

    /** A key arrived that this phone could not store, so it has to be asked for again. */
    internal val keysMissing: Boolean get() = db.exists("SELECT 1 FROM sync_meta WHERE key = '$KEYS_MISSING'")

    /** Everything [peer] has was read once. Until then the earlier mirror is not told to anyone. */
    fun pulled(peer: String) {
        if (keysMissing) db.run("UPDATE library_peers SET cursor = NULL WHERE peer = ?", peer)
        if (mirrorSource != null) write { settleMirror(peer) }
    }

    private class Pending(val kind: Int, val uid: String, val rev: Long, val source: String?)

    /** The next changes [peer] does not know yet, oldest first, or null. */
    fun changesFor(peer: String, limit: Int = 200, maxChars: Int = 2 * 1024 * 1024): LibraryBatch? = db.transaction {
        val sent = db.first("SELECT sent_rev FROM library_peers WHERE peer = ?", peer) { it.long(0) } ?: 0
        val rows = db.query(
            "SELECT kind, uid, rev, src FROM library_objects WHERE rev > ? AND base = 0 ORDER BY rev LIMIT ?", sent, limit + 1,
        ) { Pending(it.long(0).toInt(), it.string(1), it.long(2), it.text(3)) }
        if (rows.isEmpty()) return@transaction null
        val collections = LinkedHashMap<String, LibraryCollection>()
        val items = ArrayList<LibraryItem>()
        var upTo = sent
        var chars = 0
        var done = 0
        for (row in rows.take(limit)) {
            if (row.source != peer) {
                if (row.kind == CATEGORY) {
                    db.readCollection(row.uid, vaults)?.let { collections[row.uid] = it }
                } else db.readItem(row.uid)?.let { item ->
                    val content = item.content?.v
                    val size = 512 + (content?.text?.length ?: 0) + content?.formats.orEmpty().values.sumOf(String::length)
                    if (items.isNotEmpty() && (chars + size > maxChars || collections.size + items.size > MAX_ENTRIES)) return@transaction batch(collections, items, upTo, true)
                    chars += size
                    items += item
                    // Never an item before its collection, even if that has changed again since.
                    for (uid in item.memberships.keys) if (uid !in collections && unsent(uid, sent)) db.readCollection(uid, vaults)?.let { collections[uid] = it }
                }
            }
            upTo = row.rev
            done++
        }
        batch(collections, items, upTo, done < rows.size)
    }

    private fun unsent(collection: String, sent: Long) =
        db.exists("SELECT 1 FROM library_objects WHERE kind = 0 AND uid = ? AND rev > ? AND base = 0", collection, sent)

    private fun batch(collections: Map<String, LibraryCollection>, items: List<LibraryItem>, upTo: Long, more: Boolean) =
        LibraryBatch(LibraryPage(cursor = "phone.$upTo", collections = collections.values.toList(), items = items), upTo, more)

    fun acknowledge(peer: String, upTo: Long) {
        db.run(
            """INSERT INTO library_peers(peer, sent_rev) VALUES (?, ?)
               ON CONFLICT(peer) DO UPDATE SET sent_rev = max(sent_rev, excluded.sent_rev)""", peer, upTo,
        )
    }

    /** [peer] cannot read these entries, probably because its version is older than locked collections. */
    fun refused(peer: String, page: LibraryPage) = db.transaction {
        for ((kind, uid) in page.collections.map { CATEGORY to it.uid } + page.items.map { ITEM to it.uid }) {
            db.run("INSERT OR IGNORE INTO library_refused(peer, kind, uid) VALUES (?, ?, ?)", peer, kind, uid)
        }
    }

    /** One of the entries [peer] refused, to find out whether it was updated since. */
    fun refusedBy(peer: String): LibraryPage? = db.transaction {
        for ((kind, uid) in db.query("SELECT kind, uid FROM library_refused WHERE peer = ? ORDER BY random()", peer) { it.long(0).toInt() to it.string(1) }) {
            val page = if (kind == CATEGORY) db.readCollection(uid, vaults)?.let { LibraryPage(cursor = "phone.0", collections = listOf(it)) }
            else db.readItem(uid)?.let { LibraryPage(cursor = "phone.0", items = listOf(it)) }
            if (page != null) return@transaction page
            db.run("DELETE FROM library_refused WHERE peer = ? AND kind = ? AND uid = ?", peer, kind, uid)
        }
        null
    }

    /** It can read them now. It may also have ignored a part of what it took, so it is told everything again. */
    fun understands(peer: String) = db.transaction {
        db.run("DELETE FROM library_refused WHERE peer = ?", peer)
        db.run("UPDATE library_peers SET sent_rev = 0 WHERE peer = ?", peer)
    }

    /** One item again, for a computer that may still lack its file. */
    fun itemPage(uid: String): LibraryPage? = db.transaction {
        db.readItem(db.canonical(ITEM, uid))?.let { LibraryPage(cursor = "phone.0", items = listOf(it)) }
    }

    fun originals(): List<LocalOriginal> = db.transaction {
        ownerless()
        db.query(
            """SELECT f.uid, f.sha256, f.path, f.size FROM library_files f JOIN library_objects o ON o.kind = 1 AND o.uid = f.uid
               WHERE o.base = 0 AND o.removed_at IS NULL ORDER BY o.rev""",
        ) { LocalOriginal(it.string(0), it.string(1), it.string(2), it.long(3)) }
    }

    /**
     * Originals whose item is gone. The same file can be in several items but is kept once, so it first goes to another
     * item that still shows it.
     */
    private fun ownerless(): List<LocalOriginal> = db.query(
        """SELECT f.uid, f.sha256, f.path, f.size FROM library_files f LEFT JOIN library_objects o ON o.kind = 1 AND o.uid = f.uid
           WHERE o.uid IS NULL OR o.removed_at IS NOT NULL""",
    ) { LocalOriginal(it.string(0), it.string(1), it.string(2), it.long(3)) }.filter { original ->
        val heir = holder(original.sha256)
        if (heir != null) db.run("UPDATE library_files SET uid = ? WHERE sha256 = ?", heir, original.sha256)
        heir == null
    }

    fun original(sha256: String): LocalOriginal? =
        db.first("SELECT uid, sha256, path, size FROM library_files WHERE sha256 = ?", sha256) {
            LocalOriginal(it.string(0), it.string(1), it.string(2), it.long(3))
        }

    /** A computer has a verified copy; from now on the file follows the ordinary cache rules. */
    fun confirmed(sha256: String) { db.run("DELETE FROM library_files WHERE sha256 = ?", sha256) }

    /** Takes originals off the list whose item was deleted before any computer had them. */
    fun takeAbandonedOriginals(): List<LocalOriginal> = db.transaction {
        ownerless().onEach { confirmed(it.sha256) }
    }

    /** Long texts whose beginning is not on this phone yet, newest first. */
    fun missingPreviews(limit: Int): List<ShelfItem> = db.query(
        """$ITEM_COLUMNS FROM items WHERE has_file = 1 AND secret IS NULL AND kind IN ('text', 'link', 'color') AND sha256 IS NOT NULL
           AND size <= $MAX_TEXT_BYTES AND NOT EXISTS (SELECT 1 FROM library_previews p WHERE p.sha256 = items.sha256)
           ORDER BY created DESC LIMIT ?""", limit,
    ) { shelfItem(it, emptyMap()) }

    fun preview(sha256: String, text: String) = write(local = false) {
        db.savePreview(sha256, text)
        for (uid in db.query("SELECT id FROM items WHERE sha256 = ? AND has_file = 1", sha256) { it.string(0) }) {
            showItem(uid, db.fields(ITEM, uid))
        }
    }

    fun forgetPeer(peer: String) {
        db.run("DELETE FROM library_peers WHERE peer = ?", peer)
        db.run("DELETE FROM library_refused WHERE peer = ?", peer)
    }

    /** Keeps everything on this phone. Devices joined later receive it with the original times. */
    fun leaveDevices() = write(local = false) {
        releaseMirror()
        db.run("DELETE FROM library_peers")
        db.run("DELETE FROM library_refused")
        db.run("UPDATE library_objects SET src = NULL")
    }

    /** The computer the first lists were copied from, until it has been read once. */
    val mirrorSource: String? get() = db.first("SELECT mirror_of FROM library_state") { it.text(0) }

    /** That computer is not one of the devices, so nobody else can bring its collections. */
    fun mirrorSourceGone() = write { releaseMirror() }

    /** Forgets deletions nobody can still contradict. */
    fun prune() {
        val before = now() - RETENTION_MS
        if (!db.exists("SELECT 1 FROM library_objects WHERE removed_at < ? LIMIT 1", before)) return
        write(local = false) {
            db.query("SELECT kind, uid FROM library_objects WHERE removed_at < ?", before) { it.long(0).toInt() to it.string(1) }
                .forEach { (kind, uid) -> dropObject(kind, uid) }
        }
    }

    // ==================== What is shown ====================

    fun canonicalCollection(id: String) = db.shown(CATEGORY, id)
    fun canonicalItem(id: String) = db.shown(ITEM, id)

    /** False when another device has deleted it since the list was shown. */
    fun hasCollection(id: String) = db.exists("SELECT 1 FROM categories WHERE id = ?", canonicalCollection(id))

    /** Only what changed since [since]; 0 reads everything. */
    fun viewSince(since: Long): LibraryView = db.transaction {
        val rev = db.first("SELECT view_rev FROM library_state") { it.long(0) } ?: 0
        val allShared = !db.private(ALL_UID)
        val allCloud = !db.cloudOff(ALL_UID)
        val full = since <= 0 || since > rev
        if (since == rev) return@transaction LibraryView(rev, false, allShared = allShared, allCloud = allCloud)
        val from = if (full) -1 else since
        val removed = if (full) emptyList() else db.query("SELECT kind, id, replaced_by FROM view_removed WHERE view_rev > ?", from) {
            Triple(it.long(0).toInt(), it.string(1), it.text(2))
        }
        val memberships = HashMap<String, MutableList<String>>()
        db.query(
            """SELECT item_id, category_id FROM item_categories WHERE item_id IN (SELECT id FROM items WHERE view_rev > ?)
               ORDER BY item_id, sort_idx""", from,
        ) { memberships.getOrPut(it.string(0)) { ArrayList(1) }.add(it.string(1)) }
        LibraryView(
            rev, full,
            db.query(
                """SELECT id, name, color, sort_order, updated, exclude_from_all, $SHARED, NOT EXISTS (SELECT 1 FROM library_fields f
                   WHERE f.kind = 0 AND f.uid = categories.id AND f.field = 'cloud' AND f.value = 'false'), locked FROM categories WHERE view_rev > ?""",
                from,
            ) {
                ShelfCategory(it.string(0), it.string(1), it.text(2), it.long(3).toInt(), it.long(4), it.long(5) == 1L, it.long(6) == 1L, it.long(7) == 1L, it.long(8) == 1L)
            },
            db.query("$ITEM_COLUMNS FROM items WHERE view_rev > ?", from) { shelfItem(it, memberships) },
            removed.filter { it.first == CATEGORY }.associate { it.second to it.third },
            removed.filter { it.first == ITEM }.associate { it.second to it.third },
            allShared = allShared,
            allCloud = allCloud,
        )
    }

    fun item(id: String): ShelfItem? = db.transaction {
        val uid = db.shown(ITEM, id)
        val within = db.query("SELECT category_id FROM item_categories WHERE item_id = ? ORDER BY sort_idx", uid) { it.string(0) }
        db.first("$ITEM_COLUMNS FROM items WHERE id = ?", uid) { shelfItem(it, mapOf(uid to within)) }
    }

    /** The complete state as others would receive it, sorted by id. */
    fun snapshot(cloud: Boolean = false): LibraryPage = db.transaction {
        LibraryPage(
            collections = db.query("SELECT uid FROM library_objects WHERE kind = 0 ORDER BY uid") { it.string(0) }.mapNotNull { db.readCollection(it, vaults) },
            items = db.query("SELECT uid FROM library_objects WHERE kind = 1 ORDER BY uid") { it.string(0) }.mapNotNull { db.readItem(it, cloud = cloud) },
        )
    }

    val clock: ClockState get() = db.first("SELECT millis, counter FROM library_state") { ClockState(it.long(0), it.long(1).toInt()) }!!

    /** A hub time sample may correct an ahead clock before the next local action. */
    fun correctClock(now: Long) {
        db.run("UPDATE library_state SET millis = ?, counter = 0 WHERE millis > ?", now, now)
    }

    /** Moves whenever there may be something another device does not know. */
    val revision: Long get() = db.first("SELECT rev FROM library_state") { it.long(0) } ?: 0

    /** Items and collections changed here, or files added here, that no other device has yet. */
    val unsent: Int get() = db.first(
        """SELECT count(*) FROM (
               SELECT uid FROM library_objects WHERE rev > coalesce((SELECT max(sent_rev) FROM library_peers), 0) AND src IS NULL AND base = 0
               UNION SELECT uid FROM library_files)""",
    ) { it.long(0).toInt() } ?: 0

    // ==================== Joining ====================

    /**
     * Turns the lists and queued edits of the older connection into library objects, all at once.
     * [mirrorOf] is the computer they were copied from: its own copy decides, so the copied values get
     * the oldest possible time, and only the queued edits count as actions, at the time they were made.
     * Without such a computer everything here is contributed. [device] is this phone's id.
     */
    fun activate(device: String, origin: String, mirrorOf: String?, staged: Map<String, StagedFile> = emptyMap()) = write {
        state.device = device.take(16)
        if (state.replica.isEmpty()) state.replica = randomId()
        if (!active) {
            db.run("UPDATE library_state SET active = 1")
            state.mirrorOf = mirrorOf?.takeIf { db.exists("SELECT 1 FROM categories LIMIT 1") }
            LibraryAdoption(db, files, this, origin, staged).run()
        }
    }

    /** Fixed identities for tests; otherwise [activate] chooses them. */
    internal fun identify(device: String, replica: String) {
        db.run("UPDATE library_state SET device = ?, replica = ?, active = 1", device, replica)
    }

    companion object {
        /** Fixed uid of the built-in All collection (docs/ACCOUNT_AND_ALL.md §1). */
        const val ALL_UID = "all"
        const val MAX_TEXT_BYTES = 1024 * 1024
        /** Stands for the cloud where a change remembers which device told it. */
        internal const val CLOUD = "cloud"
        private const val MAX_ENTRIES = 400
        private const val RETENTION_MS = 365L * 24 * 60 * 60 * 1000

        internal fun textContent(kind: String, text: String): LibraryContent {
            val wire = if (kind == ShelfSync.KIND_LINK || kind == ShelfSync.KIND_COLOR) kind else ShelfSync.KIND_TEXT
            val bytes = text.toByteArray()
            return if (bytes.size <= LibraryPage.INLINE_BYTES) LibraryContent(wire, text = text)
            else LibraryContent(wire, size = bytes.size.toLong(), sha256 = sha256Hex(bytes))
        }

        internal fun fileContent(image: Boolean, name: String, mime: String, file: StagedFile) = LibraryContent(
            if (image) ShelfSync.KIND_IMAGE else ShelfSync.KIND_FILE, name = name, mime = mime, size = file.size, sha256 = file.sha256,
        )
    }
}

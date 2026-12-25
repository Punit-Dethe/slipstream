package dev.cloudwind.core

/** In `sync_meta`: a key arrived that this phone could not store. */
internal const val KEYS_MISSING = "locked_keys_missing"
/** Set in `sync_meta` until the storage behind the tables no longer has what was encrypted. */
internal const val TIDY = "locked_tidy"

internal fun noKey() = Explained("The key of your locked collections isn't on this phone yet. It comes with the next sync.")

internal class LibraryState(
    var rev: Long, var view: Long, var clock: ClockState, var device: String, var replica: String, var mirrorOf: String?,
)

/** The work of one transaction on the library. The rules are those of library_sync.rs. */
internal class LibraryChange(
    private val db: SqlDb,
    private val files: LibraryFiles,
    private val now: () -> Long,
    val state: LibraryState,
    /**
     * Every collection the cloud already tells apart, while its records are merged. Then only ids join
     * items, and a name joins a collection that is not among these: a view of the cloud can hold a new
     * collection or item before the change that made room for it.
     */
    private val cloud: Set<String>? = null,
    /** Items in the current cloud batch, so two cloud items never join by content within one batch. */
    private val cloudItems: Set<String> = emptySet(),
    private val vaults: Vaults = Vaults(db, KeyWrap.None),
) {
    /** Readable files and texts that were encrypted. They go once the transaction is done. */
    val replaced = ArrayList<Pair<String, LibraryContent>>()

    private val view = state.view + 1
    private val queue = LinkedHashSet<String>()
    var shown = false
        private set

    private fun changedView(): Long {
        shown = true
        return view
    }

    fun finish() {
        showQueued()
        if (shown) state.view = view
    }

    fun newObject(kind: Int, uid: String, base: Int = 0): Boolean =
        db.run("INSERT OR IGNORE INTO library_objects(kind, uid, base) VALUES (?, ?, ?)", kind, uid, base) != 0

    fun put(kind: Int, uid: String, field: String, value: String, stamp: String) {
        db.run("INSERT OR REPLACE INTO library_fields(kind, uid, field, value, stamp) VALUES (?, ?, ?, ?, ?)", kind, uid, field, value, stamp)
    }

    fun addKey(key: String, uid: String): Boolean =
        db.run("INSERT OR IGNORE INTO library_keys(kind, key, uid) VALUES (1, ?, ?)", key, uid) != 0

    /**
     * The time of a user's action: now, or [at] for one that was queued earlier, but always after
     * everything the object has, so a device whose clock was ahead cannot make it uneditable. The
     * clock itself is not moved by that.
     */
    fun stamp(current: Fields, at: Long?): String {
        val wall = now()
        val own = if (at == null) Stamps.tick(state.clock, wall) else ClockState(minOf(at, wall).coerceAtLeast(2))
        if (own > state.clock) state.clock = own
        val floor = current.values.maxOfOrNull { it.t }?.let(Stamps::clock)?.next()
        return Stamps.format(if (floor != null && floor > own) floor else own, state.device)
    }

    /** Older than every real action. */
    fun mirrorStamp() = Stamps.format(ClockState(1), state.device)

    /** Every object gets a revision of its own, so a page for another device can end anywhere. */
    fun mark(kind: Int, uid: String, removed: Boolean, source: String? = null, merged: Boolean = false) {
        state.rev++
        db.run(
            """UPDATE library_objects SET rev = ?, src = ?, base = CASE WHEN ? = 1 THEN 0 WHEN base = 1 THEN 2 ELSE base END,
               removed_at = CASE WHEN ? = 1 THEN coalesce(removed_at, ?) END WHERE kind = ? AND uid = ?""",
            state.rev, source, flag(merged), flag(removed), now(), kind, uid,
        )
    }

    fun refresh(kind: Int, uid: String, current: Fields) {
        if (kind == CATEGORY) {
            if (uid != SharedLibrary.ALL_UID) showCollection(uid, current) else changedView()
            mark(kind, uid, uid != SharedLibrary.ALL_UID && deletedCollection(current))
        } else {
            showItem(uid, current)
            mark(kind, uid, deleted(current))
        }
        showQueued()
    }

    // ==================== Actions of the user ====================

    /** Only the fields the action changed get its time. */
    fun edit(kind: Int, uid: String, current: MutableMap<String, Field<String>>, values: Map<String, String>, at: Long?, always: Boolean = false) {
        val changed = values.filter { always || current[it.key]?.v != it.value }
        if (changed.isEmpty()) return
        val t = stamp(current, at)
        for ((field, value) in changed) {
            put(kind, uid, field, value, t)
            current[field] = Field(value, t)
        }
        refresh(kind, uid, current)
    }

    fun createCollection(name: String, color: String?, at: Long?, private: Boolean = false): String {
        val uid = randomId()
        newObject(CATEGORY, uid)
        if (private) db.run("INSERT INTO library_private(uid) VALUES (?)", uid)
        val t = stamp(emptyMap(), at)
        val order = db.first("SELECT coalesce(max(sort_order), -1) + 1 FROM categories") { it.long(0) } ?: 0
        put(CATEGORY, uid, "name", quote(name.trim()), t)
        put(CATEGORY, uid, "color", quote(color?.takeIf(String::isNotBlank)), t)
        put(CATEGORY, uid, "order", order.toString(), t)
        put(CATEGORY, uid, "deleted", "false", t)
        refresh(CATEGORY, uid, db.fields(CATEGORY, uid))
        return uid
    }

    fun updateCollection(id: String, name: String?, color: String?, at: Long?) {
        val uid = db.shown(CATEGORY, id)
        val current = db.fields(CATEGORY, uid)
        if (current.isEmpty()) return
        edit(CATEGORY, uid, current, buildMap {
            name?.trim()?.takeIf(String::isNotEmpty)?.let { put("name", quote(it)) }
            color?.let { put("color", quote(it.takeIf(String::isNotBlank))) }
        }, at)
    }

    /**
     * "Sync with your devices", for this phone only. Works for both user collections and built-in `all`.
     * A private collection stops sending and ignores what comes in; the others keep their copy. Sharing
     * it again reads again from every route and restamps live state so local changes win.
     */
    fun setPrivate(id: String, private: Boolean, at: Long?) {
        val isAll = id == SharedLibrary.ALL_UID
        val uid = if (isAll) SharedLibrary.ALL_UID else db.shown(CATEGORY, id)
        // A locked collection always syncs, or its items could stay readable elsewhere.
        if (private && db.locked(uid)) return
        val current = db.fields(CATEGORY, uid)
        if (!isAll && current.isEmpty()) return
        if (private) {
            if (db.run("INSERT OR IGNORE INTO library_private(uid) VALUES (?)", uid) == 0) return
            if (!isAll) mark(CATEGORY, uid, deletedCollection(current))
        } else {
            if (db.run("DELETE FROM library_private WHERE uid = ?", uid) == 0) return
            // Read again from every route so changes made elsewhere while private are recovered.
            db.run("UPDATE library_peers SET cursor = NULL")
            db.run("INSERT OR IGNORE INTO cloud_dirty(bucket) SELECT DISTINCT bucket FROM cloud_objects WHERE read = 1 AND bucket IS NOT NULL")
            db.run("UPDATE cloud_rows SET digest = ''")
            if (!isAll) {
                edit(CATEGORY, uid, current, current.filterKeys { it == "name" || it == "color" || it == "order" }.mapValues { it.value.v }, at, always = true)
            }
            for (item in db.query("SELECT uid FROM library_fields WHERE kind = 1 AND field = ?", uid) { it.string(0) }) {
                val fields = db.fields(ITEM, item)
                // A new time would bring a deleted item back or undo a removal made while private.
                val live = fields[uid]?.v == "true" && !deleted(fields) && !withdrawn(fields)
                if (live) {
                    edit(ITEM, item, fields, mapOf(uid to "true"), at, always = true)
                } else {
                    mark(ITEM, item, deleted(fields))
                }
            }
        }
        switched(uid)
    }

    /**
     * "Back up to Google Drive", the same on all devices. Works for both user collections and built-in `all`.
     * With [removeFromDrive] (only when turning off), removes this collection's record and its items'
     * memberships from Drive state on the next cloud pass (nothing is deleted on any device).
     */
    fun setCloud(id: String, on: Boolean, at: Long?, removeFromDrive: Boolean = false) {
        val isAll = id == SharedLibrary.ALL_UID
        val uid = if (isAll) SharedLibrary.ALL_UID else db.shown(CATEGORY, id)
        if (isAll) newObject(CATEGORY, uid)
        val current = db.fields(CATEGORY, uid)
        if (!isAll && current.isEmpty()) return
        val wasOn = if (isAll) current["cloud"]?.v == "true" else current["cloud"]?.v != "false"
        if (!on && removeFromDrive) {
            // Both with one stamp, which is how the other devices recognise the choice.
            edit(CATEGORY, uid, current, mapOf("cloud" to "false", DRIVE_REMOVED to "true"), at, always = true)
            switched(uid, dropHeld = true)
        } else if (wasOn != on) {
            edit(CATEGORY, uid, current, mapOf("cloud" to on.toString()), at)
            switched(uid)
        }
    }

    /**
     * What goes to the cloud for the collection and its items has changed without their revision: the
     * cloud reads them again, updates coverage for withheld memberships, and the list shows the new markers.
     */
    private fun switched(uid: String, dropHeld: Boolean = false) {
        if (dropHeld) {
            db.run("UPDATE cloud_local SET rev = -1, held = 0 WHERE kind = 0 AND uid = ?", uid)
            db.run("UPDATE cloud_local SET rev = -1, held = 0 WHERE kind = 1 AND uid IN (SELECT uid FROM library_fields WHERE kind = 1 AND field = ?)", uid)
        } else {
            db.run("UPDATE cloud_local SET rev = -1 WHERE kind = 0 AND uid = ?", uid)
            db.run("UPDATE cloud_local SET rev = -1 WHERE kind = 1 AND uid IN (SELECT uid FROM library_fields WHERE kind = 1 AND field = ?)", uid)
        }
        val readBuckets = db.query("SELECT DISTINCT bucket FROM cloud_objects WHERE read = 1") { it.long(0).toInt() }
        if (readBuckets.isNotEmpty()) {
            val ids = db.query(
                """SELECT uid FROM library_fields WHERE kind = 1 AND field = ?
                   UNION
                   SELECT a.alias FROM library_aliases a
                   JOIN library_fields f ON f.kind = 1 AND f.uid = a.uid AND f.field = ?
                   WHERE a.kind = 1""",
                uid, uid,
            ) { it.string(0) }
            val buckets = HashSet<Int>()
            buckets += CloudWire.COLLECTIONS
            for (item in ids) buckets += CloudWire.bucket(item)
            val dirty = readBuckets.filter { it in buckets }
            if (dirty.isNotEmpty()) {
                db.run("INSERT OR IGNORE INTO cloud_dirty(bucket) VALUES " + dirty.joinToString(",") { "($it)" })
            }
        }
        val rev = changedView()
        if (uid != SharedLibrary.ALL_UID) db.run("UPDATE categories SET view_rev = ? WHERE id = ?", rev, uid)
    }

    /** What is in a locked collection is deleted with it on every device. Otherwise its items stay. */
    fun deleteCollection(id: String, at: Long?) {
        if (id == SharedLibrary.ALL_UID) return
        val uid = db.shown(CATEGORY, id)
        val current = db.fields(CATEGORY, uid)
        if (current.isNotEmpty()) {
            val locked = db.locked(uid)
            if (locked) for (item in members(uid)) {
                val fields = db.fields(ITEM, item)
                if (!deleted(fields) && !withdrawn(fields)) edit(ITEM, item, fields, mapOf("deleted" to "true"), at, always = true)
            }
            edit(CATEGORY, uid, current, if (locked) mapOf("locked" to "false", "deleted" to "true") else mapOf("deleted" to "true"), at, always = true)
            switched(uid)
        }
    }

    private fun members(uid: String) =
        db.query("SELECT uid FROM library_fields WHERE kind = 1 AND length(field) = 32 AND field = ? AND value = 'true'", uid) { it.string(0) }

    // ==================== Locked collections ====================

    /** Before the first lock and the first protected item. Nobody is asked. */
    fun makeVault() {
        if (vaults.any) return
        val key = VaultKey.generate()
        if (!vaults.keep(key)) throw Explained("This phone couldn't store the key. Restart it, then try again.")
        newObject(CATEGORY, Vaults.UID)
        edit(CATEGORY, Vaults.UID, db.fields(CATEGORY, Vaults.UID), mapOf(Vaults.FIELD + Vaults.name(key.vault.id) to Vaults.HERE), null, always = true)
    }

    /** What is in it is hidden or shown at once, and sealed or opened by [LockedItems.settle]. */
    fun setLocked(id: String, locked: Boolean, at: Long?) {
        val uid = db.shown(CATEGORY, id)
        val current = db.fields(CATEGORY, uid)
        if (id == SharedLibrary.ALL_UID || current.isEmpty() || db.locked(uid) == locked) return
        if (locked && db.private(uid)) throw Explained("Turn on \"Sync with your devices\" for this collection before you lock it.")
        if (locked) makeVault() else if (!vaults.any) throw noKey()
        edit(CATEGORY, uid, current, mapOf("locked" to locked.toString()), at)
    }

    /** The content is now a box, or is readable again. [app] only comes with the latter, because it is not kept next to a box. */
    fun replaceContent(uid: String, current: MutableMap<String, Field<String>>, content: LibraryContent, values: Map<String, String>, app: String?) {
        content(current)?.let { replaced += uid to it }
        edit(ITEM, uid, current, values + ("content" to encode(content)), null, always = true)
        if (app != null) put(ITEM, uid, "app", quote(app), (current["origin"] ?: current.getValue("content")).t)
        settleSealed(uid, current)
        if (!content.sealed) for ((place, member) in current) if (place != SharedLibrary.ALL_UID && isMember(place) && member.v == "true") {
            matchKey(place, content)?.let { addKey(it, uid) }
        }
        showItem(uid, db.fields(ITEM, uid))
    }

    /** Title, app and fingerprints do not stay next to a box. */
    private fun settleSealed(uid: String, current: MutableMap<String, Field<String>>) {
        if (!sealed(current)) return
        val title = current["title"]
        forgetPlain(current)
        current["title"]?.let { if (it != title) put(ITEM, uid, "title", it.v, it.t) }
        if ("app" !in current) db.run("DELETE FROM library_fields WHERE kind = 1 AND uid = ? AND field = 'app'", uid)
        db.run("DELETE FROM library_keys WHERE kind = 1 AND uid = ?", uid)
    }

    private fun mergeVault(peer: String, entry: LibraryCollection): String {
        val incoming = HashMap<String, Field<String>>()
        var failed = false
        for ((name, field) in fieldsOf(entry)) {
            val key = Vaults.read(name.substring(Vaults.FIELD.length), unquote(field.v).orEmpty()) ?: continue
            // Without its field the key counts as unknown, so the next sync brings it again.
            if (vaults.key(key.vault.id) != null || vaults.keep(key)) incoming[name] = Field(Vaults.HERE, field.t) else failed = true
        }
        if (failed) db.run("INSERT OR REPLACE INTO sync_meta(key, value) VALUES ('$KEYS_MISSING', '1')")
        else db.run("DELETE FROM sync_meta WHERE key = '$KEYS_MISSING'")
        incoming.values.forEach { observe(it.t) }
        if (incoming.isEmpty()) return Vaults.UID
        newObject(CATEGORY, Vaults.UID)
        val current = db.fields(CATEGORY, Vaults.UID)
        if (mergeInto(CATEGORY, Vaults.UID, current, incoming)) {
            // With the key, what is locked can be opened from now on.
            changedView()
            mark(CATEGORY, Vaults.UID, removed = false, source = peer.takeIf { current == incoming }, merged = true)
        }
        return Vaults.UID
    }

    fun addItem(collection: String, content: LibraryContent, path: String?, origin: String, at: Long?, includeInAll: Boolean? = null): String {
        val isAll = collection == SharedLibrary.ALL_UID
        val category = if (isAll) SharedLibrary.ALL_UID else db.shown(CATEGORY, collection)
        val key = if (isAll) null else matchKey(category, content)
        // The same thing again in the same collection is the same item, as on the computers.
        val twin = key?.let {
            db.query("SELECT uid FROM library_keys WHERE kind = 1 AND key = ?", key) { it.string(0) }.firstOrNull { uid ->
                val other = db.fields(ITEM, uid)
                !deleted(other) && category in db.liveCollections(other) && content(other)?.let { matchKey(category, it) } == key
            }
        }
        if (twin != null) {
            path?.let { keepOriginal(twin, content, it) }
            edit(ITEM, twin, db.fields(ITEM, twin), mapOf(category to "true"), at, always = true)
            return twin
        }
        val uid = randomId()
        newObject(ITEM, uid)
        val t = stamp(emptyMap(), at)
        put(ITEM, uid, "content", encode(content), t)
        put(ITEM, uid, "title", "null", t)
        put(ITEM, uid, "favorite", "false", t)
        put(ITEM, uid, "deleted", "false", t)
        put(ITEM, uid, "origin", quote(origin), t)
        put(ITEM, uid, "created", (at ?: now()).toString(), t)
        put(ITEM, uid, category, "true", t)
        val alsoAll = !isAll && (includeInAll ?: (!db.private(category) && !db.excludedFromAll(category)))
        if (alsoAll) put(ITEM, uid, SharedLibrary.ALL_UID, "true", t)
        key?.let { addKey(it, uid) }
        path?.let { keepOriginal(uid, content, it) }
        if (!isAll) useCollection(category)
        refresh(ITEM, uid, db.fields(ITEM, uid))
        return uid
    }

    fun keepOriginal(uid: String, content: LibraryContent, path: String) {
        val hash = content.sha256 ?: return
        val known = db.first("SELECT path FROM library_files WHERE sha256 = ?", hash) { it.string(0) }
        if (known == null) {
            db.run("INSERT INTO library_files(sha256, uid, path, size) VALUES (?, ?, ?, ?)", hash, uid, path, content.size ?: 0)
        } else if (known != path) {
            files.delete(path)
        }
    }

    /** A mirrored collection that gets something new is no longer only a copy. */
    private fun useCollection(uid: String) {
        db.run("UPDATE library_objects SET base = 2 WHERE kind = 0 AND uid = ? AND base = 1", uid)
    }

    fun editItem(id: String, at: Long?, values: (Fields) -> Map<String, String>) {
        val uid = db.shown(ITEM, id)
        val current = db.fields(ITEM, uid)
        if (current.isNotEmpty() && !withdrawn(current)) edit(ITEM, uid, current, values(current), at)
    }

    /** Values are by collection. Leaving a collection the item never was in is not an action. */
    fun changeMemberships(id: String, at: Long?, change: (Fields) -> Map<String, Boolean>) = editItem(id, at) { current ->
        val wanted = change(current)
        val content = content(current)
        // What changes nothing is not told to the others either, so it must not leave a key here.
        for ((category, present) in wanted) if (present && current[category]?.v != "true" && category != SharedLibrary.ALL_UID) {
            useCollection(category)
            content?.let { matchKey(category, it) }?.let { addKey(it, db.shown(ITEM, id)) }
        }
        wanted.filter { it.value || it.key in current }.mapValues { it.value.toString() }
    }

    fun addToCollection(id: String, collection: String, at: Long?) {
        val target = if (collection == SharedLibrary.ALL_UID) SharedLibrary.ALL_UID else db.shown(CATEGORY, collection)
        changeMemberships(id, at) { current ->
            if (target != SharedLibrary.ALL_UID && current[SharedLibrary.ALL_UID]?.v != "true" && db.inAll(current)) {
                // Shown in All without the others being told: it stays there everywhere.
                mapOf(target to true, SharedLibrary.ALL_UID to true)
            } else {
                mapOf(target to true)
            }
        }
    }

    /**
     * Removes [id] from [collection] (a user collection or built-in `all`).
     * When the file is left in no place any more, it is deleted (stamped) per docs/ACCOUNT_AND_ALL.md §0.
     */
    fun removeFromCollection(id: String, collection: String, at: Long?) {
        val target = if (collection == SharedLibrary.ALL_UID) SharedLibrary.ALL_UID else db.shown(CATEGORY, collection)
        val uid = db.shown(ITEM, id)
        val current = db.fields(ITEM, uid)
        if (current.isEmpty() || withdrawn(current)) return
        val isAll = target == SharedLibrary.ALL_UID
        if (current[target]?.v != "true" && !(isAll && db.inAll(current))) return
        val before = db.liveCollections(current)
        // Drive may not say that an item is in All. Leaving the last collection known here is not a delete.
        if ((before - target).isEmpty() && (isAll || db.neverInAll(current, before, state.device))) {
            // Always stamp deleted so an item previously deleted and revived by another edit is deleted again.
            edit(ITEM, uid, current, mapOf(target to "false", "deleted" to "true"), at, always = true)
        } else {
            edit(ITEM, uid, current, mapOf(target to "false"), at)
        }
    }

    /** The item is in [collection] and in no other user collection afterwards (its All membership stays). */
    fun moveItem(id: String, collection: String, at: Long?) = changeMemberships(id, at) { current ->
        val keepAll = if (current[SharedLibrary.ALL_UID]?.v != "true" && db.inAll(current)) {
            mapOf(SharedLibrary.ALL_UID to true)
        } else emptyMap()
        current.filter { it.key != SharedLibrary.ALL_UID && isMember(it.key) && it.value.v == "true" }.mapValues { false } +
            (db.shown(CATEGORY, collection) to true) + keepAll
    }

    /** Delete everywhere: stamped delete that syncs across all places and devices. */
    fun deleteItem(id: String, at: Long?) {
        val uid = db.shown(ITEM, id)
        val current = db.fields(ITEM, uid)
        if (db.liveMemberships(current).isNotEmpty()) edit(ITEM, uid, current, mapOf("deleted" to "true"), at, always = true)
    }

    /** Restores an item after an accidental delete or place removal (Undo). */
    fun restoreItem(id: String, places: Collection<String>, at: Long?) {
        val uid = db.shown(ITEM, id)
        val current = db.fields(ITEM, uid)
        if (current.isEmpty() || withdrawn(current)) return
        val targets = places.map { if (it == SharedLibrary.ALL_UID) SharedLibrary.ALL_UID else db.shown(CATEGORY, it) }
        val values = LinkedHashMap<String, String>()
        if (deleted(current)) values["deleted"] = "false"
        for (place in targets) values[place] = "true"
        if (values.isNotEmpty()) edit(ITEM, uid, current, values, at, always = true)
    }

    // ==================== Merging ====================

    private fun observe(stamp: String) { state.clock = Stamps.observe(state.clock, stamp, now()) }

    private fun mergeInto(kind: Int, uid: String, current: MutableMap<String, Field<String>>, incoming: Fields): Boolean {
        var changed = false
        for ((name, field) in incoming) if (newer(field, current[name])) {
            put(kind, uid, name, field.v, field.t)
            current[name] = field
            changed = true
        }
        return changed
    }

    /**
     * A collection that stays on this phone keeps everything as it is here. Only its backup switch counts, so that
     * "Remove it from Drive" also reaches what this phone wrote there earlier.
     */
    private fun mergePrivate(uid: String, entry: LibraryCollection): String {
        val incoming = fieldsOf(entry).filterKeys { it == "cloud" || it == DRIVE_REMOVED }
        incoming.values.forEach { observe(it.t) }
        val current = db.fields(CATEGORY, uid)
        val removedBefore = removedFromDrive(current)
        newObject(CATEGORY, uid)
        if (mergeInto(CATEGORY, uid, current, incoming)) {
            switched(uid, dropHeld = removedFromDrive(current) && !removedBefore)
            mark(CATEGORY, uid, removed = false, merged = true)
        }
        return uid
    }

    fun mergeCollection(peer: String, entry: LibraryCollection): String {
        if (entry.uid == Vaults.UID) return mergeVault(peer, entry)
        if (entry.uid == SharedLibrary.ALL_UID) {
            if (db.private(SharedLibrary.ALL_UID)) return mergePrivate(SharedLibrary.ALL_UID, entry)
            val incoming = fieldsOf(entry).filterKeys { it == "cloud" || it == DRIVE_REMOVED }
            if (incoming.isEmpty()) return SharedLibrary.ALL_UID
            incoming.values.forEach { observe(it.t) }
            newObject(CATEGORY, SharedLibrary.ALL_UID)
            val current = db.fields(CATEGORY, SharedLibrary.ALL_UID)
            val before = current["cloud"]?.v
            val removedBefore = removedFromDrive(current)
            if (mergeInto(CATEGORY, SharedLibrary.ALL_UID, current, incoming)) {
                val dropHeld = removedFromDrive(current) && !removedBefore
                if (current["cloud"]?.v != before || dropHeld) switched(SharedLibrary.ALL_UID, dropHeld)
                mark(CATEGORY, SharedLibrary.ALL_UID, removed = false, source = peer.takeIf { current.all { (name, field) -> incoming[name] == field } }, merged = true)
            }
            return SharedLibrary.ALL_UID
        }
        val incoming = fieldsOf(entry)
        incoming.values.forEach { observe(it.t) }
        // A collection that stays on this phone ignores what the others do with it, as on the computers.
        val original = db.canonical(CATEGORY, entry.uid)
        (listOf(original) + entry.aliases.map { db.canonical(CATEGORY, it) }).firstOrNull(db::private)?.let { mergePrivate(it, entry); return original }
        val (uid, joined, cloudMismatch) = joinCollection(entry)
        val current = db.fields(CATEGORY, uid)
        val cloudBefore = current["cloud"]?.v
        val removedBefore = removedFromDrive(current)
        val deletedBefore = deletedCollection(current)
        var changed = mergeInto(CATEGORY, uid, current, incoming) || joined
        if (cloudMismatch) {
            // Section 2: joining same-name collections with different `cloud` gets off, stamped at join time.
            val t = stamp(current, null)
            put(CATEGORY, uid, "cloud", "false", t)
            current["cloud"] = Field("false", t)
            changed = true
        }
        if (changed) {
            showCollection(uid, current)
            val dropHeld = removedFromDrive(current) && !removedBefore
            if (current["cloud"]?.v != cloudBefore || dropHeld || deletedCollection(current) != deletedBefore) switched(uid, dropHeld)
            // The sender need not be told what it has just said itself.
            val complete = !cloudMismatch && uid == entry.uid && db.aliases(CATEGORY, uid).all(entry.aliases::contains) &&
                db.owners(uid) == entry.sources && current.all { (name, field) -> name.startsWith(OWNER) || incoming[name] == field }
            mark(CATEGORY, uid, deletedCollection(current), peer.takeIf { complete }, merged = true)
        }
        return uid
    }

    fun mergeItem(peer: String, entry: LibraryItem): String {
        val incoming = fieldsOf(entry) { if (it == SharedLibrary.ALL_UID) SharedLibrary.ALL_UID else db.canonical(CATEGORY, it) }
        // Memberships of a collection that stays on this phone (including All when off) are ignored here.
        val filteredPrivate = incoming.keys.removeAll { isMember(it) && db.private(it) }
        var keys: Set<String> = if (entry.keys.isNotEmpty()) {
            entry.keys.mapNotNullTo(LinkedHashSet()) { key ->
                val col = keyCollection(key) ?: return@mapNotNullTo null
                val target = if (col == SharedLibrary.ALL_UID) SharedLibrary.ALL_UID else db.canonical(CATEGORY, col)
                target + key.substring(col.length)
            }
        } else {
            entry.memberships.filterValues { it.v }.keys.mapNotNullTo(LinkedHashSet()) { category ->
                if (category == SharedLibrary.ALL_UID) return@mapNotNullTo null
                val target = db.canonical(CATEGORY, category)
                entry.content?.let { matchKey(target, it.v) }
            }
        }
        keys = keys.filterTo(LinkedHashSet()) { keyCollection(it)?.let { col -> !db.private(col) } == true }
        incoming.values.forEach { observe(it.t) }
        val original = db.canonical(ITEM, entry.uid)
        val localIds = (listOf(original) + entry.aliases.map { db.canonical(ITEM, it) }).distinct()
        val liveLocal = localIds.flatMap { id ->
            db.fields(ITEM, id).entries.filter { isMember(it.key) && it.value.v == "true" }.map { it.key }
        }.filter { it == SharedLibrary.ALL_UID || !deletedCollection(db.fields(CATEGORY, it)) }
        val localHasPrivate = liveLocal.any { db.private(it) }
        val localHasShared = liveLocal.any { !db.private(it) }
        val incomingHasShared = incoming.any {
            isMember(it.key) && it.value.v == "true" && (it.key == SharedLibrary.ALL_UID || !deletedCollection(db.fields(CATEGORY, it.key)))
        }
        // Incoming edits and deletes to an item that is only in private collections (or private All) here are ignored.
        if (!incomingHasShared && !localHasShared && (localHasPrivate || filteredPrivate)) return original
        val known = db.fields(ITEM, original)
        val previous = known["withdrawn"]
        val withdrawal = incoming["withdrawn"]?.takeIf { newer(it, previous) } ?: previous
        if (withdrawal?.v == "true") {
            incoming.keys.retainAll { isMember(it) || it == "deleted" || it == "withdrawn" }
            keys = emptySet()
        }
        val privatePlaces = LinkedHashSet<String>()
        val readable = ArrayList<LibraryContent>()
        for (id in localIds) {
            val fields = db.fields(ITEM, id)
            content(fields)?.takeUnless { it.sealed }?.let(readable::add)
            if (!deleted(fields) && !withdrawn(fields) && content(fields) != null) {
                privatePlaces += db.liveCollections(fields).filter(db::private)
                if (db.private(SharedLibrary.ALL_UID) && db.inAll(fields)) privatePlaces += SharedLibrary.ALL_UID
            }
        }
        val (uid, joined) = joinItem(entry.uid, entry.aliases, keys, content(if (newerContent(incoming, known)) incoming else known))
        val current = db.fields(ITEM, uid)
        if (mergeInto(ITEM, uid, current, incoming) || joined) {
            // The delete does not reach what stays on this phone: split the private copy onto its own uid.
            if (privatePlaces.isNotEmpty() && deleted(current) && !withdrawn(current)) {
                splitPrivateCopy(uid, current, privatePlaces.toList())
            }
            if (withdrawn(current)) {
                current.keys.removeAll(PAYLOAD)
                for (field in PAYLOAD) db.run("DELETE FROM library_fields WHERE kind = 1 AND uid = ? AND field = ?", uid, field)
                db.run("DELETE FROM library_keys WHERE kind = 1 AND uid = ?", uid)
            }
            if (sealed(current)) {
                settleSealed(uid, current)
                readable.forEach { replaced += uid to it }
            }
            val complete = uid == entry.uid && current.all { (name, field) -> incoming[name] == field } &&
                db.aliases(ITEM, uid).all(entry.aliases::contains) && db.itemKeys(uid).all(entry.keys::contains)
            mark(ITEM, uid, deleted(current), peer.takeIf { complete }, merged = true)
            showItem(uid, current)
        }
        return uid
    }

    private fun splitPrivateCopy(oldUid: String, current: MutableMap<String, Field<String>>, places: List<String>) {
        val contentField = current["content"] ?: return
        val copy = randomId()
        newObject(ITEM, copy)
        val t = stamp(emptyMap(), null)
        put(ITEM, copy, "content", contentField.v, t)
        put(ITEM, copy, "title", current["title"]?.v ?: "null", t)
        put(ITEM, copy, "favorite", current["favorite"]?.v ?: "false", t)
        put(ITEM, copy, "deleted", "false", t)
        current["origin"]?.let { put(ITEM, copy, "origin", it.v, t) }
        current["app"]?.let { put(ITEM, copy, "app", it.v, t) }
        put(ITEM, copy, "created", current["created"]?.v ?: now().toString(), t)
        for (place in places) {
            put(ITEM, copy, place, "true", t)
            db.run("DELETE FROM library_fields WHERE kind = 1 AND uid = ? AND field = ?", oldUid, place)
            current.remove(place)
        }
        db.run("UPDATE library_files SET uid = ? WHERE uid = ?", copy, oldUid)
        refresh(ITEM, copy, db.fields(ITEM, copy))
    }

    private fun newerContent(next: Map<String, Field<String>>, old: Fields) = next["content"]?.let { newer(it, old["content"]) } == true

    private fun joinCollection(entry: LibraryCollection): Triple<String, Boolean, Boolean> {
        val original = db.canonical(CATEGORY, entry.uid)
        val evidence = db.owners(original)
        evidence.addOwners(entry.sources)
        val group = sortedSetOf(original)
        // Another device has joined these. Refusing that here would leave the devices apart for good,
        // so only a match by name looks at what was kept side by side.
        for (alias in entry.aliases) {
            val uid = db.canonical(CATEGORY, alias)
            evidence.addOwners(db.owners(uid))
            group += uid
        }
        // A collection never seen here continues the only one with its current name. Without a key
        // the sender saw several with that name and cannot say which one it is.
        var cloudMismatch = false
        val name = entry.name?.v?.let(::normalizedName)
        if (name != null && (cloud != null || entry.sources.isEmpty() || entry.keys.isNotEmpty()) && !db.shows(CATEGORY, original)) {
            named(name).singleOrNull()?.let { match ->
                val apart = cloud != null && (match in cloud || db.aliases(CATEGORY, match).any(cloud::contains))
                if (!apart && compatible(evidence, db.owners(match))) {
                    val localCloud = db.fields(CATEGORY, match)["cloud"]?.v != "false"
                    val incomingCloud = entry.cloud?.v != false
                    if (localCloud != incomingCloud) cloudMismatch = true
                    group += match
                }
            }
        }
        val uid = group.first()
        var changed = unite(CATEGORY, uid, group)
        // Items that came before their collection are shown once it is a local one.
        if (group.size > 1) queueMembers(uid)
        for ((device, member) in evidence) {
            changed = db.run(
                """INSERT INTO library_fields(kind, uid, field, value, stamp) VALUES (0, ?, ?, ?, '')
                   ON CONFLICT(kind, uid, field) DO UPDATE SET value = excluded.value WHERE value < excluded.value""",
                uid, OWNER + device, quote(member),
            ) != 0 || changed
        }
        return Triple(uid, changed, cloudMismatch)
    }

    /** The greater id wins, so that every device ends up with the same evidence in any order. */
    private fun MutableMap<String, String>.addOwners(more: Map<String, String>) {
        for ((device, uid) in more) if (getOrDefault(device, "") < uid) put(device, uid)
    }

    private fun named(name: String): Set<String> {
        if (state.mirrorOf == null) return db.query("SELECT id FROM categories WHERE match_name = ? AND $SHARED LIMIT 2", name) { it.string(0) }.toSet()
        // The earlier computer knows its collections by the names they had when they were copied.
        return db.query(
            """SELECT id FROM categories WHERE match_name = ? AND id NOT IN (SELECT uid FROM library_mirror_names)
               UNION SELECT uid FROM library_mirror_names WHERE name = ?""", name, name,
        ) { it.string(0) }.mapTo(HashSet()) { db.canonical(CATEGORY, it) }.filterTo(HashSet()) { !db.private(it) }
    }

    private fun itemInCloud(uid: String): Boolean {
        if (uid in cloudItems || db.aliases(ITEM, uid).any(cloudItems::contains)) return true
        return db.exists(
            """SELECT 1 FROM cloud_rows WHERE kind = 1 AND (uid = ? OR uid IN (SELECT alias FROM library_aliases WHERE kind = 1 AND uid = ?))
               UNION ALL
               SELECT 1 FROM cloud_owned WHERE kind = 1 AND (uid = ? OR uid IN (SELECT alias FROM library_aliases WHERE kind = 1 AND uid = ?))""",
            uid, uid, uid, uid,
        )
    }

    /**
     * [keys] also remember earlier content. Only what both items hold now counts, or saving a text again
     * would replace the item that was made from it and edited.
     */
    private fun joinItem(id: String, aliases: List<String>, keys: Set<String>, now: LibraryContent?): Pair<String, Boolean> {
        val original = db.canonical(ITEM, id)
        val group = sortedSetOf(original)
        aliases.mapTo(group) { db.canonical(ITEM, it) }
        if (cloud == null || !db.shows(ITEM, original)) {
            for (key in keys) for (uid in db.query("SELECT uid FROM library_keys WHERE kind = 1 AND key = ?", key) { it.string(0) }) {
                val col = keyCollection(key) ?: continue
                if (uid in group || now == null || matchKey(col, now) != key) continue
                if (cloud != null && itemInCloud(uid)) continue
                val other = db.fields(ITEM, uid)
                if (content(other)?.let { matchKey(col, it) } != key) continue
                if (!withdrawn(other) && (!deleted(other) || deletedInMirror(uid))) group += uid
            }
        }
        val uid = group.first()
        var changed = unite(ITEM, uid, group)
        for (key in keys) changed = addKey(key, uid) || changed
        return uid to changed
    }

    private fun deletedInMirror(uid: String) = state.mirrorOf != null &&
        db.exists("SELECT 1 FROM library_mirror_edits WHERE kind = 1 AND uid = ? AND field = 'deleted'", uid)

    private fun unite(kind: Int, uid: String, group: Set<String>): Boolean {
        var changed = newObject(kind, uid)
        for (other in group) if (other != uid) {
            handOver(kind, uid, other)
            mergeInto(kind, uid, db.fields(kind, uid), db.fields(kind, other))
            db.run("UPDATE library_aliases SET uid = ? WHERE kind = ? AND uid = ?", uid, kind, other)
            db.run("INSERT OR IGNORE INTO library_keys(kind, key, uid) SELECT kind, key, ? FROM library_keys WHERE kind = ? AND uid = ?", uid, kind, other)
            if (kind == CATEGORY) rekey(uid, other) else db.run("UPDATE library_files SET uid = ? WHERE uid = ?", uid, other)
            if (state.mirrorOf != null) {
                db.run("UPDATE OR IGNORE library_mirror_edits SET uid = ? WHERE kind = ? AND uid = ?", uid, kind, other)
            }
            // What was taken from a device is told to the others, even if the copy had only been mirrored.
            db.run(
                """UPDATE library_objects SET base = (SELECT CASE WHEN min(base) = 0 THEN 0 ELSE max(base) END FROM library_objects
                   WHERE kind = ? AND uid IN (?, ?)) WHERE kind = ? AND uid = ?""", kind, uid, other, kind, uid,
            )
            dropObject(kind, other)
            db.run("INSERT OR REPLACE INTO library_aliases(kind, alias, uid) VALUES (?, ?, ?)", kind, other, uid)
            changed = true
        }
        return changed
    }

    /** Items keep their place when their collection turns out to be another one. */
    private fun rekey(uid: String, old: String) {
        val affected = db.query("SELECT uid FROM library_fields WHERE kind = 1 AND length(field) = 32 AND field = ?", old) { it.string(0) }
        db.run(
            """INSERT OR IGNORE INTO library_keys(kind, key, uid) SELECT 1, ? || substr(key, 33), uid FROM library_keys
               WHERE kind = 1 AND key >= ? AND key < ?""", uid, "$old/", "${old}0",
        )
        db.run("DELETE FROM library_keys WHERE kind = 1 AND key >= ? AND key < ?", "$old/", "${old}0")
        if (affected.isEmpty()) return
        db.run(
            """INSERT INTO library_fields(kind, uid, field, value, stamp)
               SELECT 1, uid, ?, value, stamp FROM library_fields WHERE kind = 1 AND length(field) = 32 AND field = ?
               ON CONFLICT(kind, uid, field) DO UPDATE SET value = excluded.value, stamp = excluded.stamp
               WHERE excluded.stamp > stamp OR (excluded.stamp = stamp AND excluded.value > value)""", uid, old,
        )
        db.run("DELETE FROM library_fields WHERE kind = 1 AND length(field) = 32 AND field = ?", old)
        for (item in affected) {
            state.rev++
            db.run("UPDATE library_objects SET rev = ?, src = NULL WHERE kind = 1 AND uid = ?", state.rev, item)
        }
        queue += affected
    }

    fun dropObject(kind: Int, uid: String) {
        db.run("DELETE FROM library_fields WHERE kind = ? AND uid = ?", kind, uid)
        db.run("DELETE FROM library_keys WHERE kind = ? AND uid = ?", kind, uid)
        db.run("DELETE FROM library_aliases WHERE kind = ? AND uid = ?", kind, uid)
        db.run("DELETE FROM library_objects WHERE kind = ? AND uid = ?", kind, uid)
        if (kind == ITEM) db.run("DELETE FROM library_locked WHERE uid = ?", uid)
        if (kind == CATEGORY) db.run("DELETE FROM library_private WHERE uid = ?", uid)
    }

    // ==================== Lists ====================

    /** The row in the lists follows its object to another id. */
    private fun handOver(kind: Int, uid: String, other: String) {
        if (kind == ITEM) db.run("DELETE FROM library_locked WHERE uid = ?", other)
        if (!db.shows(kind, other)) return
        val taken = db.shows(kind, uid)
        if (kind == CATEGORY) {
            val members = db.query("SELECT item_id FROM item_categories WHERE category_id = ?", other) { it.string(0) }
            db.run("UPDATE OR IGNORE item_categories SET category_id = ? WHERE category_id = ?", uid, other)
            db.run("DELETE FROM item_categories WHERE category_id = ?", other)
            db.run("UPDATE items SET category = ? WHERE category = ?", uid, other)
            for (item in members) db.run("UPDATE items SET view_rev = ? WHERE id = ?", changedView(), item)
            db.run("UPDATE OR IGNORE recent_categories SET category_id = ? WHERE category_id = ?", uid, other)
            if (taken) db.run("DELETE FROM categories WHERE id = ?", other)
            else db.run("UPDATE categories SET id = ?, view_rev = ? WHERE id = ?", uid, changedView(), other)
        } else if (taken) {
            hideRow(other)
        } else {
            db.run("UPDATE item_categories SET item_id = ? WHERE item_id = ?", uid, other)
            db.run("UPDATE items SET id = ?, view_rev = ? WHERE id = ?", uid, changedView(), other)
        }
        gone(kind, other, uid)
        back(kind, uid)
    }

    private fun gone(kind: Int, id: String, replacement: String? = null) {
        db.run("INSERT OR REPLACE INTO view_removed(kind, id, view_rev, replaced_by) VALUES (?, ?, ?, ?)", kind, id, changedView(), replacement)
    }

    private fun back(kind: Int, id: String) { db.run("DELETE FROM view_removed WHERE kind = ? AND id = ?", kind, id) }

    fun showCollection(uid: String, current: Fields) {
        val name = current["name"]?.let { unquote(it.v) } ?: return
        if (deletedCollection(current)) return hideCollection(uid, current["deleted"]?.t)
        val color = current["color"]?.let { unquote(it.v) }
        val order = current["order"]?.v?.toLongOrNull() ?: 0
        val updated = Stamps.clock(maxOf(current.getValue("name").t, current["color"]?.t.orEmpty()))?.millis ?: 0
        val locked = flag(current["locked"]?.v == "true")
        val before = db.first("SELECT locked FROM categories WHERE id = ?", uid) { it.long(0) }
        if (before != null) {
            val changed = db.run(
                """UPDATE categories SET name = ?, match_name = ?, color = ?, sort_order = ?, updated = ?, locked = ?, view_rev = ?
                   WHERE id = ? AND (name IS NOT ? OR color IS NOT ? OR sort_order IS NOT ? OR locked IS NOT ?)""",
                name, normalizedName(name), color, order, updated, locked, view, uid, name, color, order, locked,
            )
            if (changed != 0) changedView()
            // Its items are hidden or shown in the same step.
            if (before != locked) queueMembers(uid)
            return
        }
        db.run(
            "INSERT INTO categories(id, name, match_name, color, sort_order, updated, locked, view_rev) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            uid, name, normalizedName(name), color, order, updated, locked, changedView(),
        )
        back(CATEGORY, uid)
        db.run("INSERT OR IGNORE INTO library_fields(kind, uid, field, value, stamp) VALUES (0, ?, ?, ?, '')", uid, OWNER + state.replica, quote(uid))
        queueMembers(uid)
    }

    /** Items can arrive before their collection and wait for it. */
    private fun queueMembers(uid: String) { queue += members(uid) }

    /** In few statements, because a collection can hold thousands of items. */
    private fun hideCollection(uid: String, deleted: String?) {
        if (!db.shows(CATEGORY, uid)) return
        // What a lock hides has no row in the lists.
        queue += db.query(
            """SELECT l.uid FROM library_locked l JOIN library_fields f ON f.kind = 1 AND f.uid = l.uid AND f.field = ? AND f.value = 'true'""", uid,
        ) { it.string(0) }
        val only = """SELECT a.item_id FROM item_categories a JOIN items i ON i.id = a.item_id
            WHERE a.category_id = ? AND i.in_all = 0 AND NOT EXISTS
            (SELECT 1 FROM item_categories b WHERE b.item_id = a.item_id AND b.category_id != a.category_id)"""
        // Items this was the last place of are in All again, see inAll.
        if (deleted != null && (!db.private(SharedLibrary.ALL_UID) || db.private(uid))) db.run(
            """UPDATE items SET in_all = 1 WHERE id IN ($only)
               AND NOT EXISTS (SELECT 1 FROM library_fields f WHERE f.kind = 1 AND f.uid = items.id AND f.field = 'all' AND f.stamp >= ?)""",
            uid, deleted,
        )
        db.run("INSERT OR REPLACE INTO view_removed(kind, id, view_rev) SELECT 1, item_id, ? FROM ($only)", changedView(), uid)
        db.run("DELETE FROM items_fts WHERE docid IN (SELECT rowid FROM items WHERE id IN ($only))", uid)
        db.run("DELETE FROM items WHERE id IN ($only)", uid)
        db.run(
            """UPDATE items SET view_rev = ?, category = coalesce((SELECT category_id FROM item_categories WHERE item_id = items.id
               AND category_id != ? ORDER BY sort_idx LIMIT 1), '') WHERE id IN (SELECT item_id FROM item_categories WHERE category_id = ?)""",
            view, uid, uid,
        )
        db.run("DELETE FROM item_categories WHERE category_id = ?", uid)
        db.run("DELETE FROM categories WHERE id = ?", uid)
        db.run("DELETE FROM recent_categories WHERE category_id = ?", uid)
        gone(CATEGORY, uid)
    }

    private fun hideRow(uid: String) {
        ShelfSchema.unindex(db, uid)
        db.run("DELETE FROM items WHERE id = ?", uid)
        db.run("DELETE FROM item_categories WHERE item_id = ?", uid)
    }

    fun showItem(uid: String, current: Fields) {
        queue -= uid
        val content = content(current)
        val live = content != null && !deleted(current) && !withdrawn(current)
        val collections = if (live) db.liveCollections(current) else emptyList()
        val inAll = live && db.inAll(current)
        val somewhere = collections.isNotEmpty() || inAll
        val locked = collections.any(db::locked)
        val hidden = somewhere && (locked || content!!.sealed && content.secret == null)
        val before = db.first("SELECT todo FROM library_locked WHERE uid = ?", uid) { it.long(0).toInt() }
        if (hidden) {
            val todo = if (!locked) TO_OPEN else if (content!!.sealed && content.secret == null) SETTLED else TO_SEAL
            if (before != todo) db.run("INSERT OR REPLACE INTO library_locked(uid, todo, since) VALUES (?, ?, ?)", uid, todo, now())
            changedView()
        } else if (before != null) {
            db.run("DELETE FROM library_locked WHERE uid = ?", uid)
            changedView()
            // It did not leave this phone while it was to be sealed, so the others hear of it now.
            if (before == TO_SEAL) mark(ITEM, uid, deleted(current))
        }
        if (hidden || !somewhere) {
            if (db.shows(ITEM, uid)) {
                hideRow(uid)
                gone(ITEM, uid)
            }
            return
        }
        val next = db.itemRow(uid, content!!, collections, inAll, current)
        val old = db.first("$ITEM_COLUMNS FROM items WHERE id = ?", uid) { shelfItem(it, emptyMap()) }
        val indexed = old != null && searchable(old) == searchable(next)
        if (old != null && !indexed) ShelfSchema.unindex(db, uid)
        val values = arrayOf<Any?>(
            next.category, next.kind, next.text, next.title, next.custom_title, next.url, next.color, next.name, next.mime, next.size,
            flag(next.favorite), next.source, next.created, next.updated, flag(next.has_file), flag(next.has_thumb), flag(next.has_rich),
            next.rich_html, next.sha256, flag(next.inAll), next.secret, changedView(), uid,
        )
        if (old != null) {
            db.run(
                """UPDATE items SET category = ?, kind = ?, text = ?, title = ?, custom_title = ?, url = ?, color = ?, name = ?, mime = ?,
                   size = ?, favorite = ?, source = ?, created = ?, updated = ?, has_file = ?, has_thumb = ?, has_rich = ?, rich_html = ?,
                   sha256 = ?, in_all = ?, secret = ?, view_rev = ? WHERE id = ?""", *values,
            )
        } else {
            db.run(
                """INSERT INTO items(category, kind, text, title, custom_title, url, color, name, mime, size, favorite, source, created,
                   updated, has_file, has_thumb, has_rich, rich_html, sha256, in_all, secret, view_rev, id)
                   VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)""", *values,
            )
            back(ITEM, uid)
        }
        if (!indexed) ShelfSchema.index(db, uid)
        val rows = db.query("SELECT category_id FROM item_categories WHERE item_id = ? ORDER BY sort_idx", uid) { it.string(0) }
        if (rows != collections) {
            db.run("DELETE FROM item_categories WHERE item_id = ?", uid)
            collections.forEachIndexed { index, category ->
                db.run("INSERT INTO item_categories(item_id, category_id, sort_idx) VALUES (?, ?, ?)", uid, category, index)
            }
        }
    }

    fun showQueued() {
        while (queue.isNotEmpty()) {
            val received = queue.first()
            queue -= received
            var uid = db.canonical(ITEM, received)
            var current = db.fields(ITEM, uid)
            if (current.isNotEmpty() && !deleted(current) && !withdrawn(current)) {
                // The same content in two collections that became one is one item.
                val (same, joined) = joinItem(uid, emptyList(), db.itemKeys(uid).toSet(), content(current))
                if (joined) {
                    uid = same
                    current = db.fields(ITEM, uid)
                    mark(ITEM, uid, deleted(current))
                }
            }
            showItem(uid, current)
        }
    }

    /** Rows that were taken over from the older connection as they were. */
    fun everythingShownAnew() {
        db.run("UPDATE categories SET view_rev = ?", changedView())
        db.run("UPDATE items SET view_rev = ?", changedView())
    }

    // ==================== The earlier single-computer mirror ====================

    private class MirrorEdit(val field: String, val value: String, val seen: String)

    private fun canonicalField(field: String) = if (isMember(field)) db.canonical(CATEGORY, field) else field

    /**
     * That computer stamped all it had when it was updated, possibly after an edit that was still
     * waiting on this phone. If it still has what the user saw when making the edit, nobody has
     * changed it since, so the edit is the latest action and is put after it.
     */
    fun repeatMirrorEdits(received: Set<Pair<Int, String>>) {
        if (!db.exists("SELECT 1 FROM library_mirror_edits LIMIT 1")) return
        for ((kind, uid) in received.mapTo(LinkedHashSet()) { (kind, uid) -> kind to db.canonical(kind, uid) }) {
            val edits = db.query("SELECT field, value, seen FROM library_mirror_edits WHERE kind = ? AND uid = ?", kind, uid) {
                MirrorEdit(canonicalField(it.string(0)), it.string(1), it.string(2))
            }
            if (edits.isEmpty()) continue
            val current = db.fields(kind, uid)
            val (deletions, single) = edits.partition { it.field == "deleted" }
            val repeat = HashMap<String, String>()
            for (edit in single) {
                val value = value(current, edit.field)
                if (value != edit.value && value == edit.seen) repeat[edit.field] = edit.value
            }
            val gone = if (kind == CATEGORY) deletedCollection(current) else deleted(current)
            val deletion = deletions.firstOrNull()
            if (deletion != null && !gone) {
                val seen = libraryJson.decodeFromString<Map<String, String>>(deletion.seen).mapKeys { canonicalField(it.key) }
                val fields = seen.keys + current.keys.filter(::isMember)
                if (fields.all { field ->
                        val value = value(current, field)
                        value == (seen[field] ?: "false") || single.any { it.field == field && it.value == value }
                    }) repeat["deleted"] = "true"
            }
            if (repeat.isNotEmpty()) {
                val t = Stamps.format(Stamps.clock(current.values.maxOf { it.t })!!.next(), state.device)
                for ((field, value) in repeat) {
                    put(kind, uid, field, value, t)
                    current[field] = Field(value, t)
                }
                refresh(kind, uid, current)
            }
            db.run("DELETE FROM library_mirror_edits WHERE kind = ? AND uid = ?", kind, uid)
        }
    }

    private fun value(current: Fields, field: String) = current[field]?.v ?: if (isMember(field)) "false" else "null"

    /** [peer] has been read completely. What only the mirror still has was deleted on that computer. */
    fun settleMirror(peer: String) {
        val source = state.mirrorOf ?: return
        if (peer != source) return release("base = 2")
        val stale = db.query("SELECT kind, uid FROM library_objects WHERE base = 1 ORDER BY kind DESC, uid") { it.long(0).toInt() to it.string(1) }
        for ((kind, uid) in stale) {
            if (kind == CATEGORY) {
                hideCollection(uid, null)
            } else if (db.shows(ITEM, uid)) {
                hideRow(uid)
                gone(ITEM, uid)
            }
            dropObject(kind, uid)
        }
        releaseMirror()
    }

    /** Nothing is held back any longer. */
    fun releaseMirror() {
        release("base != 0")
        db.run("DELETE FROM library_mirror_names")
        db.run("DELETE FROM library_mirror_edits")
        state.mirrorOf = null
    }

    private fun release(condition: String) {
        val held = db.query("SELECT kind, uid FROM library_objects WHERE $condition ORDER BY kind, uid") { it.long(0).toInt() to it.string(1) }
        for ((kind, uid) in held) {
            val current = db.fields(kind, uid)
            mark(kind, uid, if (kind == CATEGORY) deletedCollection(current) else deleted(current), merged = true)
        }
    }
}

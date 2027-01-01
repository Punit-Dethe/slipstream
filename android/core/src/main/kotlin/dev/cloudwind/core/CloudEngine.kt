package dev.cloudwind.core

import dev.cloudwind.core.CloudException.Reason
import java.io.File
import java.io.FileNotFoundException
import java.io.IOException
import java.security.MessageDigest
import java.util.concurrent.Callable
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.ExecutionException
import java.util.concurrent.Executors
import java.util.concurrent.Semaphore

/** The files that are on this phone, as the engine needs them. */
interface CloudFiles {
    /** Copies of shared files here, by checksum. Their content is checked before it is used. */
    fun here(): Map<String, File>
    /** A small JPEG of at most [limit] bytes, or null when this phone cannot show the file. */
    fun thumbnail(file: File, mime: String?, limit: Int): ByteArray?
    /** Whether every computer can get a file from the cloud, so that this phone need not keep the original for one. */
    val releases: Boolean
    /** Drive provably holds this original, so it follows the ordinary cache rules from now on. */
    fun confirmed(sha256: String)
}

/**
 * [waiting] counts changes and files that are not in the cloud yet, [metered] says that some of them
 * wait for another network. [wakeAt] is when there may be more to do.
 */
data class CloudStatus(
    val waiting: Int = 0, val overLimit: Int = 0, val unreadable: Boolean = false, val wakeAt: Long? = null, val metered: Boolean = false,
    val driveFull: Boolean = false,
)

/**
 * Keeps the collections in the user's cloud (docs/CLOUD.md). It reads the current state that every
 * device has left there and merges it with [SharedLibrary], and leaves what this phone contributed
 * in files that only this phone writes. What it knows is in `shelf.db` and in local copies of the
 * state files, so a pass can stop at any point and the next one continues.
 *
 * Removing unused files and the folders of silent devices is left to the computers.
 */
class CloudEngine(
    private val db: SqlDb,
    private val library: SharedLibrary,
    private val drive: DriveStore,
    private val files: CloudFiles,
    private val dir: File,
    /** This phone's id among the user's devices. */
    private val device: String,
    private val now: () -> Long = System::currentTimeMillis,
) {
    private val passes = Any()
    private val uploads = Any()
    private val downloads = Semaphore(4)
    /** Files that failed, by key: when to try again, and the wait after that. */
    @Volatile private var retry = ConcurrentHashMap<String, Pair<Long, Long>>()
    /** Files of other devices that the cloud lacked, and since when. */
    private val missingSince = ConcurrentHashMap<String, Long>()
    /** Items seen over the hub in this session, so deletes and withdrawals still reach online devices. */
    private val hubSent = ConcurrentHashMap.newKeySet<String>()
    @Volatile private var settledAt = -1L
    @Volatile private var overLimit = 0
    @Volatile private var driveFull = false

    init {
        dir.mkdirs()
        // An update of the app may be able to read what the last version could not.
        db.run("UPDATE cloud_objects SET read = 0 WHERE read = 2")
    }

    private val writer: String get() = db.first("SELECT writer FROM cloud_state") { it.string(0) }.orEmpty()

    /** Starts anew when this is another account than before. */
    fun open(account: String) = synchronized(passes) {
        val id = sha256Hex(account.toByteArray())
        if (db.first("SELECT account FROM cloud_state") { it.string(0) } == id) return@synchronized
        db.transaction {
            ShelfSchema.clearCloud(db)
            db.run("UPDATE cloud_state SET account = ?, writer = ?", id, randomId())
        }
        hubSent.clear()
        missingSince.clear()
        retry.clear()
        settledAt = -1
        overLimit = 0
        driveFull = false
        dir.listFiles()?.forEach { it.delete() }
    }

    // ==================== One pass ====================

    /** Reads what others have changed, then publishes what the cloud lacks. */
    fun sync(stop: () -> Boolean = DriveStore.NEVER, looked: () -> Unit = {}): CloudStatus = synchronized(passes) {
        if (!library.active) return CloudStatus()
        look(stop)
        looked()
        keepWriterApart()
        try { readStates(stop) } catch (e: CloudException) {
            if (e.reason != Reason.MISSING) throw e
            // A device may replace a file between the listing and the download.
            look(stop)
            try { readStates(stop) } catch (again: CloudException) {
                if (again.reason != Reason.MISSING) throw again
                db.run("UPDATE cloud_state SET token = NULL")
                throw CloudException(Reason.UNAVAILABLE, cause = again)
            }
        }
        val arrived = merge(stop)
        val revision = library.revision
        val quiet = !arrived && settledAt == revision && !db.exists("SELECT 1 FROM cloud_writes WHERE phase = 0") &&
            !db.exists("SELECT 1 FROM cloud_local WHERE due <= ? OR rev = -1", now())
        if (!quiet) {
            readLibrary(stop)
            val complete = publish(stop)
            settledAt = if (complete) revision else -1
        }
        clean(stop)
        status()
    }

    fun status(): CloudStatus {
        val here = files.here().keys
        val at = now()
        val unstored = db.query(
            "SELECT l.sha256, max(l.size), max(${mine("l")}) FROM cloud_local l WHERE l.sha256 IS NOT NULL AND NOT ${stored("l")} GROUP BY l.sha256",
        ) { Triple(it.string(0), it.long(1), it.long(2) == 1L) }.filter { it.first in here }
        val missing = unstored.filter { (sha256, _, mine) ->
            mine || missingSince[sha256]?.let { at - it >= RELAY_MS } == true
        }
        val relayWake = unstored.mapNotNull { (sha256, _, mine) ->
            if (mine) null else missingSince[sha256]?.let { since -> (since + RELAY_MS).takeIf { it > at } }
        }.minOrNull()
        return CloudStatus(
            waiting = (db.first("SELECT count(*) FROM cloud_local l WHERE l.digest IS NOT NULL AND ${uncovered("l")}") { it.long(0) } ?: 0).toInt() +
                (missing.size - overLimit).coerceAtLeast(0),
            overLimit = overLimit,
            driveFull = driveFull,
            unreadable = db.exists("SELECT 1 FROM cloud_objects WHERE read = 2 AND bucket IS NOT NULL"),
            wakeAt = listOfNotNull(
                db.first("SELECT min(due) FROM cloud_local") { it.text(0)?.toLong() },
                retry.values.minOfOrNull { it.first },
                relayWake,
            ).minOrNull(),
            metered = missing.any { it.second in METERED_LIMIT + 1..FILE_LIMIT },
        )
    }

    private fun check(stop: () -> Boolean) { if (stop()) throw cloudError(Reason.STOPPED) }

    // ==================== What is in the cloud ====================

    private fun look(stop: () -> Boolean) {
        db.first("SELECT token FROM cloud_state") { it.text(0) }?.let { token ->
            try {
                return follow(token, stop)
            } catch (e: CloudException) {
                // The checkpoint is too old.
                if (e.reason != Reason.MISSING && e.status != 400 && e.status != 410) throw e
            }
        }
        // The checkpoint first, so nothing that is uploaded during the listing is missed.
        val token = drive.startToken()
        db.run("UPDATE cloud_state SET pass = pass + 1")
        val pass = pass()
        drive.list(stop = stop) { page -> db.transaction { page.forEach { seen(it, pass) } } }
        // A listing can lag behind what was already read or written.
        for (id in db.query("SELECT id FROM cloud_objects WHERE bucket IS NOT NULL AND pass != ?", pass) { it.string(0) }) {
            check(stop)
            drive.metadata(id)?.let { seen(it, pass) }
        }
        db.transaction { db.query("SELECT id FROM cloud_objects WHERE pass != ?", pass) { it.string(0) }.forEach(::gone) }
        follow(token, stop)
    }

    private fun pass() = db.first("SELECT pass FROM cloud_state") { it.long(0) } ?: 0

    private fun follow(token: String, stop: () -> Boolean) {
        val pass = pass()
        val next = drive.changes(token, stop) { page ->
            db.transaction { for ((id, file) in page) if (file == null) gone(id) else seen(file, pass) }
        }
        db.run("UPDATE cloud_state SET token = ? WHERE token IS NOT ?", next, next)
    }

    private fun seen(file: DriveObject, pass: Long, read: Int = 0) {
        val known = db.first("SELECT sha256, modified FROM cloud_objects WHERE id = ? AND key = ?", file.id, file.key) { it.text(0) to it.text(1) }
        // A name is only ever given to one content, so its checksum decides.
        if (known != null && read == 0 && if (file.sha256 != null) known.first == file.sha256 else known.second == file.modified) {
            db.run("UPDATE cloud_objects SET pass = ? WHERE id = ?", pass, file.id)
            return
        }
        gone(file.id)
        val bucket = StateKey.parse(file.key)?.bucket
        db.run(
            "INSERT INTO cloud_objects(id, key, size, sha256, modified, mime, bucket, read, pass) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            file.id, file.key, file.size, file.sha256, file.modified, file.mime, bucket, read, pass,
        )
        if (bucket != null && read == 0) changed(bucket)
    }

    private fun gone(id: String, quietly: Boolean = false) {
        val bucket = db.first("SELECT bucket FROM cloud_objects WHERE id = ?", id) { it.text(0)?.toInt() }
        if (bucket != null) {
            db.run("DELETE FROM cloud_links WHERE file = ?", id)
            db.run("DELETE FROM cloud_texts WHERE file = ?", id)
            if (!quietly) changed(bucket)
        }
        db.run("DELETE FROM cloud_objects WHERE id = ?", id)
    }

    private fun changed(bucket: Int) { db.run("INSERT OR IGNORE INTO cloud_dirty(bucket) VALUES (?)", bucket) }

    /** Files in this phone's folder that it did not write come from a copy of it, so it leaves that folder to the copy. */
    private fun keepWriterApart() {
        val folder = StateKey.PREFIX + writer
        val foreign = db.exists(
            "SELECT 1 FROM cloud_objects o WHERE o.key > ? AND o.key < ? AND NOT EXISTS (SELECT 1 FROM cloud_writes w WHERE w.key = o.key)",
            "$folder/", "${folder}0",
        )
        if (foreign || writer.isEmpty()) db.transaction {
            db.run("UPDATE cloud_state SET writer = ?", randomId())
            db.run("DELETE FROM cloud_writes")
            db.run("DELETE FROM cloud_owned")
            settledAt = -1
        }
    }

    private class StateFile(val file: DriveObject, val key: StateKey)

    private fun states(where: String, vararg args: Any?) = db.query(
        "SELECT id, key, size, sha256, modified FROM cloud_objects WHERE bucket IS NOT NULL AND $where ORDER BY key, id", *args,
    ) { DriveObject(it.string(0), it.string(1), it.long(2), it.text(3), it.text(4), null) }.map { StateFile(it, StateKey.parse(it.key)!!) }

    private fun copyOf(file: DriveObject) = File(dir, "state-" + sha256Hex("${file.id}\n${file.modified}\n${file.sha256}".toByteArray()))

    /** Every state file is checked as a whole before anything of it counts. */
    private fun readStates(stop: () -> Boolean) {
        val fresh = states("read = 0")
        if (fresh.isEmpty()) return
        val results = together(fresh) { state ->
            check(stop)
            val target = copyOf(state.file)
            val partial = File(dir, target.name + ".part")
            if (!target.isFile) {
                drive.download(state.file, partial, STATE_FILE_LIMIT, stop)
                if (state.file.sha256 != null && Digests.of(partial).sha256 != state.file.sha256) {
                    partial.delete()
                    throw cloudError(Reason.INVALID)
                }
                if (!partial.renameTo(target)) throw IOException("Couldn't keep a copy of the cloud")
            }
            val index = Index()
            StateReader(target, state.key).use { reader -> while (true) index.add(reader.next() ?: break) }
            db.transaction {
                index.save(state.file.id)
                db.run("UPDATE cloud_objects SET read = 1 WHERE id = ?", state.file.id)
            }
        }
        var failure: Throwable? = null
        results.forEachIndexed { i, result ->
            val error = result.exceptionOrNull() ?: return@forEachIndexed
            if ((error as? CloudException)?.reason == Reason.INVALID) {
                copyOf(fresh[i].file).delete()
                db.run("UPDATE cloud_objects SET read = 2 WHERE id = ?", fresh[i].file.id)
            } else if (failure == null || (error as? CloudException)?.reason != Reason.MISSING) failure = error
        }
        failure?.let { throw it }
    }

    /** What has to be found again without reading all files: ids that belong together, and long texts. */
    private inner class Index {
        private val links = ArrayList<Triple<Int, String, String>>()
        private val texts = HashSet<String>()

        fun add(record: CloudRecord) {
            for (alias in record.aliases) links += Triple(record.kind, alias, record.uid)
            record.item?.content?.v?.text?.let { text ->
                if (text.length * 3L > LibraryPage.INLINE_BYTES) text.toByteArray().let { if (it.size > LibraryPage.INLINE_BYTES) texts += sha256Hex(it) }
            }
        }

        fun save(file: String) {
            for ((kind, alias, uid) in links) db.run("INSERT OR IGNORE INTO cloud_links(file, kind, alias, uid) VALUES (?, ?, ?, ?)", file, kind, alias, uid)
            for (text in texts) db.run("INSERT OR IGNORE INTO cloud_texts(sha256, file) VALUES (?, ?)", text, file)
        }
    }

    private fun open(state: StateFile): StateReader = try {
        StateReader(copyOf(state.file), state.key)
    } catch (e: FileNotFoundException) {
        // Someone emptied the folder with the local copies.
        db.run("UPDATE cloud_objects SET read = 0 WHERE id = ?", state.file.id)
        throw CloudException(Reason.UNAVAILABLE, cause = e)
    }

    // ==================== Merging what others have left ====================

    /** Ids that any of the readable files joins. The smallest one stands for all. */
    private inner class Groups(kind: Int) {
        private val parent = HashMap<String, String>()

        init {
            db.query("SELECT DISTINCT alias, uid FROM cloud_links WHERE kind = ?", kind) { it.string(0) to it.string(1) }.forEach { (alias, uid) ->
                val a = find(alias)
                val b = find(uid)
                parent.putIfAbsent(a, a)
                parent.putIfAbsent(b, b)
                if (a != b) parent[maxOf(a, b)] = minOf(a, b)
            }
        }

        /** By the id that stands for them. */
        val members: Map<String, List<String>> = parent.keys.sorted().groupBy(::find)
        fun find(uid: String): String {
            var id = uid
            while (true) id = parent[id]?.takeIf { it != id } ?: return id
        }
        fun aliases(uid: String) = members[uid].orEmpty() - uid
        fun digest() = sha256Hex(members.toSortedMap().toString().toByteArray())
    }

    private class Merged {
        val fields = HashMap<String, Field<String>>()
        val keys = sortedSetOf<String>()
        val sources = sortedMapOf<String, String>()
        fun add(more: Fields) { for ((name, field) in more) if (newer(field, fields[name])) fields[name] = field }
    }

    /** Merges the files of every shard that has changed and hands the result to the library. */
    private fun merge(stop: () -> Boolean): Boolean {
        if (!db.exists("SELECT 1 FROM cloud_dirty")) return false
        db.run("UPDATE cloud_state SET pass = pass + 1")
        val pass = pass()
        val names = Groups(CATEGORY)
        if (db.exists("SELECT 1 FROM cloud_dirty WHERE bucket = ?", CloudWire.COLLECTIONS)) {
            mergeCollections(names, pass)
            val joined = names.digest()
            db.transaction {
                // Items are filed under the ids of their collections, so every shard is affected.
                if (db.run("UPDATE cloud_state SET joined = ? WHERE joined != ?", joined, joined) != 0) repeat(CloudWire.COLLECTIONS, ::changed)
                settle(CloudWire.COLLECTIONS, pass)
            }
        }
        val dirty = db.query("SELECT bucket FROM cloud_dirty") { it.long(0).toInt() }.toSortedSet()
        if (dirty.isNotEmpty()) mergeItems(dirty, names, pass, stop)
        // A key that could not be stored is read again at the next sync.
        if (library.keysMissing) db.transaction {
            db.run("UPDATE cloud_rows SET digest = '' WHERE kind = 0 AND uid = ?", Vaults.UID)
            changed(CloudWire.COLLECTIONS)
        }
        val keep = states("read = 1").mapTo(HashSet()) { copyOf(it.file).name }
        dir.listFiles()?.filter { it.name.startsWith("state-") && it.name !in keep }?.forEach { it.delete() }
        return true
    }

    private fun settle(bucket: Int, pass: Long) {
        db.run("DELETE FROM cloud_rows WHERE bucket = ? AND pass != ?", bucket, pass)
        db.run("DELETE FROM cloud_dirty WHERE bucket = ?", bucket)
    }

    private fun mergeCollections(names: Groups, pass: Long) {
        val all = sortedMapOf<String, Merged>()
        for (state in states("read = 1 AND bucket = ?", CloudWire.COLLECTIONS)) open(state).use { reader ->
            while (true) {
                val entry = (reader.next() ?: break).collection!!
                all.getOrPut(names.find(entry.uid), ::Merged).run {
                    add(fieldsOf(entry))
                    keys += entry.keys
                    for ((device, uid) in entry.sources) if (sources.getOrDefault(device, "") < uid) sources[device] = uid
                }
            }
        }
        val identities = all.keys + names.members.values.flatten()
        val arrivals = Arrivals(CATEGORY, pass, identities)
        for ((uid, merged) in all) arrivals.add(CloudRecord(
            collectionRecord(uid, merged.fields, names.aliases(uid), merged.keys.toList(), merged.sources),
        ))
        arrivals.flush()
    }

    private fun mergeItems(dirty: Set<Int>, names: Groups, pass: Long, stop: () -> Boolean) {
        val items = Groups(ITEM)
        val shards = items.members.filterValues { group -> group.any { CloudWire.bucket(it) in dirty } }
        // Records that belong together can be in different shards; the rest is merged while it is read.
        val joined = HashMap<String, Merged>()
        val arrivals = Arrivals(ITEM, pass, emptySet())
        fun Merged.add(entry: LibraryItem) {
            add(fieldsOf(entry) { if (it == SharedLibrary.ALL_UID) SharedLibrary.ALL_UID else names.find(it) })
            entry.keys.mapNotNullTo(keys) { key ->
                val col = keyCollection(key) ?: return@mapNotNullTo null
                val target = if (col == SharedLibrary.ALL_UID) SharedLibrary.ALL_UID else names.find(col)
                target + key.substring(col.length)
            }
        }
        fun withheld(fields: Fields): (String) -> Boolean = { id ->
            val target = if (id == SharedLibrary.ALL_UID) SharedLibrary.ALL_UID else db.canonical(CATEGORY, id)
            db.private(target) || db.cloudOff(target) && !(sealed(fields) && db.keptInDrive(fields[id], target))
        }
        val liveCollection: (String) -> Boolean = { id ->
            id == SharedLibrary.ALL_UID || !deletedCollection(db.fields(CATEGORY, db.canonical(CATEGORY, id)))
        }
        fun arrive(uid: String, merged: Merged) {
            if (withdrawn(merged.fields)) merged.fields.keys.removeAll(PAYLOAD)
            // An older row can still have the title and the app of what is encrypted by now.
            forgetPlain(merged.fields)
            val aliases = items.aliases(uid)
            val raw = itemRecord(uid, merged.fields, aliases) { merged.keys.toList() } ?: return
            // Coverage ignores withheld memberships and deleted collections so old rows do not trigger relays.
            val covered = itemRecord(uid, merged.fields, aliases, withheld(merged.fields), bareRedacted = true, cloud = true, liveCollection = liveCollection) { emptyList() }
            arrivals.add(CloudRecord(item = raw), CloudRecord(item = covered ?: raw).fingerprint())
        }
        for (bucket in dirty + shards.values.flatten().map(CloudWire::bucket)) {
            check(stop)
            val readers = ArrayList<StateReader>()
            try {
                val heads = states("read = 1 AND bucket = ?", bucket).mapNotNull { state ->
                    val reader = open(state).also(readers::add)
                    reader.next()?.let { arrayOf<Any>(reader, it.item!!) }
                }.toMutableList()
                // Every file is in ascending order, so one record of each is enough.
                while (heads.isNotEmpty()) {
                    val uid = heads.minOf { (it[1] as LibraryItem).uid }
                    val root = items.find(uid)
                    val merged = if (root in shards) joined.getOrPut(root, ::Merged) else Merged()
                    val each = heads.iterator()
                    while (each.hasNext()) {
                        val head = each.next()
                        val entry = head[1] as LibraryItem
                        if (entry.uid != uid) continue
                        merged.add(entry)
                        val next = (head[0] as StateReader).next()
                        if (next == null) each.remove() else head[1] = next.item!!
                    }
                    if (root !in shards && bucket in dirty) arrive(uid, merged)
                }
            } finally {
                readers.forEach { it.close() }
            }
        }
        joined.forEach(::arrive)
        arrivals.flush()
        db.transaction { dirty.forEach { settle(it, pass) } }
    }

    /** Merged records on their way into the library, a limited number at a time. */
    private inner class Arrivals(private val kind: Int, private val pass: Long, private val identities: Set<String>) {
        private val news = ArrayList<CloudRecord>()
        private val rows = ArrayList<Pair<CloudRecord, String>>()
        private var chars = 0

        fun add(record: CloudRecord, digest: String = record.fingerprint()) {
            val stored = db.first("SELECT digest FROM cloud_rows WHERE kind = ? AND uid = ?", kind, record.uid) { it.string(0) }
            val known = stored != "" && (stored == digest ||
                db.exists("SELECT 1 FROM cloud_local WHERE kind = ? AND uid = ? AND digest = ?", kind, record.uid, digest))
            // Only the id is needed for a record that changes nothing.
            rows += (if (known) CloudRecord(record.collection?.let { LibraryCollection(it.uid) }, record.item?.let { LibraryItem(it.uid) }) else record) to digest
            if (!known) {
                news += record
                chars += 512 + (record.item?.content?.v?.let { (it.text?.length ?: 0) + it.formats.values.sumOf(String::length) } ?: 0)
            }
            if (news.size >= 128 || rows.size >= 512 || chars >= 256 * 1024) flush()
        }

        fun flush() {
            if (news.isNotEmpty()) library.applyCloud(news.mapNotNull { it.collection }, news.mapNotNull { it.item }, identities)
            db.transaction { for ((record, digest) in rows) covered(record.kind, record.uid, record.bucket, digest, pass) }
            news.clear()
            rows.clear()
            chars = 0
        }
    }

    private fun covered(kind: Int, uid: String, bucket: Int, digest: String, pass: Long) {
        db.run("INSERT OR REPLACE INTO cloud_rows(kind, uid, bucket, digest, pass) VALUES (?, ?, ?, ?, ?)", kind, uid, bucket, digest, pass)
    }

    // ==================== What this phone leaves there ====================

    private class Changed(val kind: Int, val uid: String, val rev: Long)

    /** Brings the checksums of the library up to date. */
    private fun readLibrary(stop: () -> Boolean) {
        db.run("DELETE FROM cloud_local WHERE NOT EXISTS (SELECT 1 FROM library_objects o WHERE o.kind = cloud_local.kind AND o.uid = cloud_local.uid AND o.base = 0)")
        val writer = db.first("SELECT device FROM library_state") { it.string(0) }
        val fresh = db.query(
            """SELECT o.kind, o.uid, o.rev FROM library_objects o LEFT JOIN cloud_local l ON l.kind = o.kind AND l.uid = o.uid
               WHERE o.base = 0 AND l.rev IS NOT o.rev""",
        ) { Changed(it.long(0).toInt(), it.string(1), it.long(2)) }
        for (some in fresh.chunked(200)) {
            check(stop)
            db.transaction {
                for (row in some) {
                    val record = record(row.kind, row.uid)
                    // With backup off or local sync off the cloud keeps what this phone published before, unless deleted or protected.
                    if (record == null && withheldForCloud(row.kind, row.uid) && db.run(
                            """UPDATE cloud_local SET rev = ?, held = 1, sha256 = NULL, size = 0, mime = NULL, due = NULL
                               WHERE kind = ? AND uid = ? AND digest IS NOT NULL AND (held = 1 OR ${owned("cloud_local")})""",
                            row.rev, row.kind, row.uid,
                        ) != 0) continue
                    val digest = record?.fingerprint()
                    val file = record?.item?.content?.v?.takeIf { it.text == null }
                    val allOnly = row.kind == ITEM && record?.item?.let { item ->
                        val live = item.memberships.filterValues { it.v }.keys
                        live.size == 1 && SharedLibrary.ALL_UID in live
                    } == true
                    // Whoever made the last change uploads it; the others only help out.
                    val own = db.first(
                        "SELECT stamp FROM library_fields WHERE kind = ? AND uid = ? AND stamp != '' ORDER BY stamp DESC LIMIT 1", row.kind, row.uid,
                    ) { it.string(0).substring(18) } == writer
                    val due = db.first("SELECT due FROM cloud_local WHERE kind = ? AND uid = ? AND digest IS ?", row.kind, row.uid, digest) { it.text(0)?.toLong() }
                    db.run(
                        """INSERT OR REPLACE INTO cloud_local(kind, uid, rev, bucket, digest, own, sha256, size, mime, due, held, all_only)
                           VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 0, ?)""",
                        row.kind, row.uid, row.rev, record?.bucket ?: if (row.kind == CATEGORY) CloudWire.COLLECTIONS else CloudWire.bucket(row.uid),
                        digest, flag(own), file?.sha256, file?.size ?: 0, file?.mime, due, flag(allOnly),
                    )
                }
            }
        }
        val at = now()
        db.run("UPDATE cloud_local SET due = NULL WHERE due IS NOT NULL AND NOT ${uncovered("cloud_local")}")
        db.run("UPDATE cloud_local SET due = ? WHERE due IS NULL AND digest IS NOT NULL AND own = 0 AND all_only = 0 AND ${uncovered("cloud_local")}", at + RELAY_MS)
        if (db.exists("SELECT 1 FROM cloud_local WHERE due IS NULL AND digest IS NOT NULL AND all_only = 1 AND ${uncovered("cloud_local")}")) {
            val (lastAll, existingDue) = db.first("SELECT all_written_at, all_batch_due FROM cloud_state") {
                it.long(0) to it.text(1)?.toLong()
            } ?: (0L to null)
            val batchDue = existingDue?.takeIf { it > at } ?: maxOf(at + ALL_BATCH_MS, lastAll + ALL_BATCH_MS)
            db.run("UPDATE cloud_state SET all_batch_due = ?", batchDue)
            db.run("UPDATE cloud_local SET due = ? WHERE due IS NULL AND digest IS NOT NULL AND all_only = 1 AND ${uncovered("cloud_local")}", batchDue)
        }
    }

    /** True when the object is withheld by a switch rather than deleted, protected, removed from Drive, or missing a text file. */
    private fun withheldForCloud(kind: Int, uid: String): Boolean = if (kind == CATEGORY) {
        // Keys that cannot be read right now stay there as they are.
        uid == Vaults.UID || db.private(uid) && !db.removedFromDrive(uid)
    } else {
        val fields = db.fields(ITEM, uid)
        if (!deleted(fields) && !withdrawn(fields) && db.withheldByLock(uid)) {
            true
        } else if (deleted(fields) || withdrawn(fields) || db.readItem(uid, cloud = true) != null) {
            false
        } else {
            // Section 4: when any membership (including one cleared while private or backup-off) was removed from Drive
            // and no backed-up collection remains, drop from Drive state.
            fields.keys.filter(::isMember).none {
                db.removedFromDrive(if (it == SharedLibrary.ALL_UID) it else db.canonical(CATEGORY, it))
            }
        }
    }

    /** True when the item already has a row in Drive or was prepared for it. */
    private fun inCloud(uid: String): Boolean = db.exists(
        """SELECT 1 FROM cloud_rows WHERE kind = 1 AND (uid = ? OR uid IN (SELECT alias FROM library_aliases WHERE kind = 1 AND uid = ?))
           UNION ALL
           SELECT 1 FROM cloud_owned WHERE kind = 1 AND (uid = ? OR uid IN (SELECT alias FROM library_aliases WHERE kind = 1 AND uid = ?))
           UNION ALL
           SELECT 1 FROM cloud_local WHERE kind = 1 AND uid = ? AND digest IS NOT NULL""",
        uid, uid, uid, uid, uid,
    )

    private fun sentOnHub(uid: String): Boolean = uid in hubSent || db.aliases(ITEM, uid).any { it in hubSent }

    /** As it goes to Drive, or with [hub] over the hub using [HubRoutePolicy]. */
    private fun record(kind: Int, uid: String, hub: Boolean = false): CloudRecord? {
        val record = if (kind == CATEGORY) {
            val col = db.readCollection(uid, library.vaults)?.takeIf {
                if (uid == Vaults.UID) return@takeIf it.vault.size == db.fields(CATEGORY, uid).size
                it.name != null || it.deleted != null || (it.uid == SharedLibrary.ALL_UID && it.cloud != null)
            } ?: return null
            // Only what tells the other devices to drop their rows too: a record without a name is never shown.
            CloudRecord(if (db.removedFromDrive(uid)) col.copy(name = null, color = null, order = null, keys = emptyList()) else col)
        } else {
            val item = if (hub) {
                db.readItem(uid, cloud = HubRoutePolicy.FOLLOWS_BACKUP, withheld = { HubRoutePolicy.withheld(db, it) }, bareRedacted = inCloud(uid) || sentOnHub(uid))
            } else {
                db.readItem(uid, cloud = true, bareRedacted = inCloud(uid))
            } ?: return null
            val content = item.content
            // Long text goes inline, so that the old one is gone as soon as the file is replaced.
            if (content == null || content.v.text != null || content.v.inFile) CloudRecord(item = item)
            else CloudRecord(item = item.copy(content = Field(content.v.copy(text = text(content.v.sha256 ?: return null) ?: return null, sha256 = null, size = null), content.t)))
        }
        return record.takeIf(CloudRecord::valid)
    }

    /** Changes made here since the hub last asked. Incoming changes never trigger another send. */
    internal fun hubRecords(after: Long, through: Long): List<CloudRecord> = db.transaction {
        db.query(
            """SELECT kind, uid FROM library_objects WHERE base = 0 AND src IS NULL AND rev > ? AND rev <= ?
               ORDER BY kind, rev LIMIT ?""", after, through, LibraryPage.MAX_OBJECTS,
        ) { it.long(0).toInt() to it.string(1) }.mapNotNull { (kind, uid) ->
            record(kind, uid, hub = true)?.sorted()?.also { if (kind == ITEM) hubSent += uid }
        }
    }

    internal fun hubReceive(note: HubWire.Note): Long? {
        if (note.collections.size + note.items.size > LibraryPage.MAX_OBJECTS || !library.active) return null
        val collections = note.collections.filter { CloudRecord(collection = it).valid() }
        val items = note.items.filter { CloudRecord(item = it).valid() }
        val distinct = db.query("SELECT uid FROM cloud_rows WHERE kind = ?", CATEGORY) { it.string(0) }.toMutableSet()
        collections.forEach { distinct += it.uid; distinct += it.aliases }
        val revision = library.revision
        library.applyCloud(collections, items, distinct)
        for (item in items) hubSent += db.canonical(ITEM, item.uid)
        if (library.revision == revision) return null
        return synchronized(passes) {
            if (db.first("SELECT account FROM cloud_state") { it.string(0) }.isNullOrEmpty()) return@synchronized null
            readLibrary(DriveStore.NEVER)
            db.first("SELECT min(due) FROM cloud_local") { it.text(0)?.toLong() }?.let { it - now() }
        }
    }

    fun hasObject(key: String): Boolean = db.exists("SELECT 1 FROM cloud_objects WHERE key = ?", key)

    /** A long text, from this phone or from the local copy of a state file. */
    fun text(sha256: String): String? {
        val file = library.original(sha256)?.let { File(it.path) }?.takeIf(File::isFile) ?: files.here()[sha256]
        if (file != null && file.length() <= SharedLibrary.MAX_TEXT_BYTES) {
            val bytes = runCatching { file.readBytes() }.getOrNull()
            if (bytes != null && sha256Hex(bytes) == sha256) return String(bytes, Charsets.UTF_8)
        }
        for (state in states("read = 1 AND id IN (SELECT file FROM cloud_texts WHERE sha256 = ?)", sha256)) try {
            open(state).use { reader ->
                while (true) {
                    val text = (reader.next() ?: break).item?.content?.v?.text ?: continue
                    if (text.length * 3L > LibraryPage.INLINE_BYTES && sha256Hex(text.toByteArray()) == sha256) return text
                }
            }
        } catch (_: IOException) {
            // Another file may have it.
        }
        return null
    }

    private fun uncovered(row: String) = "NOT EXISTS (SELECT 1 FROM cloud_rows r WHERE r.kind = $row.kind AND r.uid = $row.uid AND r.digest = $row.digest)"

    /** What this phone has published before stays its own to keep current, also under another id. */
    private fun owned(row: String) = """EXISTS (SELECT 1 FROM cloud_owned o WHERE o.kind = $row.kind AND (o.uid = $row.uid
        OR o.uid IN (SELECT a.alias FROM library_aliases a WHERE a.kind = $row.kind AND a.uid = $row.uid)))"""

    private fun mine(row: String) = "($row.own = 1 OR ${owned(row)})"
    private fun stored(row: String) = """EXISTS (SELECT 1 FROM cloud_objects b WHERE b.key = '${CloudWire.BLOB}' || $row.sha256
        AND b.sha256 = $row.sha256 AND b.size = $row.size)"""

    private class Write(val key: String, val digest: String, val content: StagedFile, val file: String?)
    private class Job(val bucket: Int, val write: Write, val payload: File, val rows: List<Pair<String, String>>)

    private fun write(bucket: Int, phase: Int) = db.first("SELECT key, digest, sha256, size, file FROM cloud_writes WHERE bucket = ? AND phase = ?", bucket, phase) {
        Write(it.string(0), it.string(1), StagedFile(it.string(2), it.long(3)), it.text(4))
    }

    private fun payload(key: String) = File(dir, "write-" + sha256Hex(key.toByteArray()))

    /** False when the library changed meanwhile, so that another pass is needed. */
    private fun publish(stop: () -> Boolean): Boolean {
        var complete = true
        var wroteAllOnly = false
        val jobs = ArrayList<Job>()
        val at = now()
        // Collections before the items in them.
        for (bucket in CloudWire.COLLECTIONS downTo 0) {
            check(stop)
            val active = write(bucket, CURRENT)
            val pending = write(bucket, PENDING)
            val activeValid = active != null && db.exists("SELECT 1 FROM cloud_objects WHERE key = ? AND sha256 = ?", active.key, active.content.sha256)
            // Do not rewrite a shard solely for an All-only item whose 5-minute batch window has not arrived yet.
            val hasDeferredAllOnly = db.exists(
                "SELECT 1 FROM cloud_local l WHERE l.bucket = ? AND l.all_only = 1 AND l.due > ? AND l.digest IS NOT NULL AND ${uncovered("l")}",
                bucket, at,
            )
            if (hasDeferredAllOnly) {
                val hasReady = db.exists(
                    """SELECT 1 FROM cloud_local l WHERE l.bucket = ? AND l.digest IS NOT NULL AND ${uncovered("l")}
                       AND ((l.all_only = 0 AND (l.own = 1 OR l.due <= ?)) OR (l.all_only = 1 AND l.due <= ?))""",
                    bucket, at, at,
                )
                val hasDrop = db.exists(
                    """SELECT 1 FROM cloud_owned o WHERE o.bucket = ? AND NOT EXISTS (
                           SELECT 1 FROM cloud_local l WHERE l.kind = o.kind AND l.uid = o.uid AND l.bucket = o.bucket AND l.digest IS NOT NULL
                       )""",
                    bucket,
                )
                if (!hasReady && !hasDrop && (activeValid || active == null)) {
                    pending?.let(::giveUp)
                    continue
                }
            }
            val rows = db.query(
                """SELECT l.uid, l.digest FROM cloud_local l WHERE l.bucket = ? AND l.digest IS NOT NULL
                   AND (
                       ${owned("l")}
                       OR ((l.all_only = 0 AND (l.own = 1 OR l.due <= ?)) OR (l.all_only = 1 AND l.due <= ?)) AND ${uncovered("l")}
                   ) ORDER BY l.uid""",
                bucket, at, at,
            ) { it.string(0) to it.string(1) }
            val digest = Digests.sha256().run {
                for ((_, one) in rows) update(one.toByteArray())
                hexOf(digest())
            }
            val current = active?.digest == digest && activeValid
            if (current || rows.isEmpty() && active == null) {
                pending?.let(::giveUp)
                continue
            }
            val ready = pending?.takeIf { it.digest == digest && payload(it.key).isFile }
            val prepared = if (ready != null) ready to rows else prepare(bucket, rows, digest, pending)
            if (prepared == null) {
                complete = false
            } else {
                val kind = if (bucket == CloudWire.COLLECTIONS) CATEGORY else ITEM
                if (prepared.second.any { (uid, _) ->
                        db.exists("SELECT 1 FROM cloud_local l WHERE l.kind = ? AND l.uid = ? AND l.all_only = 1 AND ${uncovered("l")}", kind, uid)
                    }) {
                    wroteAllOnly = true
                }
                jobs += Job(bucket, prepared.first, payload(prepared.first.key), prepared.second)
            }
            if (jobs.size == PARALLEL || jobs.any { it.write.content.size > DriveStore.SMALL_UPLOAD }) send(jobs, stop)
        }
        send(jobs, stop)
        if (wroteAllOnly) db.run("UPDATE cloud_state SET all_written_at = ?, all_batch_due = NULL", now())
        return complete
    }

    /**
     * The name of the new file is stored before it is uploaded, and the file is kept, so a repetition is identical.
     * Returns the rows that are in it.
     */
    private fun prepare(bucket: Int, rows: List<Pair<String, String>>, digest: String, before: Write?): Pair<Write, List<Pair<String, String>>>? {
        val key = StateKey(writer, bucket)
        val kind = if (bucket == CloudWire.COLLECTIONS) CATEGORY else ITEM
        val target = payload(key.path)
        val held = db.query("SELECT uid FROM cloud_local WHERE kind = ? AND bucket = ? AND held = 1", kind, bucket) { it.string(0) }.toHashSet()
        val kept = held.takeIf { it.isNotEmpty() }?.let { lastWritten(bucket, before) }
        val lost = HashSet<String>()
        val content = try {
            CloudWire.write(target, key, device, rows.asSequence().mapNotNull { (uid, digest) ->
                if (uid in held) kept?.find(uid)?.takeIf { it.fingerprint() == digest } ?: null.also { lost += uid }
                else record(kind, uid)?.takeIf { it.fingerprint() == digest } ?: throw ChangedMeanwhile()
            })
        } catch (e: Exception) {
            target.delete()
            if (e is ChangedMeanwhile) return null
            throw e
        } finally {
            kept?.close()
        }
        val written = rows.filter { it.first !in lost }
        db.transaction {
            before?.let(::giveUp)
            db.run(
                "INSERT INTO cloud_writes(key, bucket, digest, sha256, size, phase, at) VALUES (?, ?, ?, ?, ?, ?, ?)",
                key.path, bucket, digest, content.sha256, content.size, PENDING, now(),
            )
            for ((uid) in written) db.run("INSERT OR IGNORE INTO cloud_owned(kind, uid, bucket) VALUES (?, ?, ?)", kind, uid, bucket)
            // Nothing is left to keep of these.
            for (uid in lost) db.run("UPDATE cloud_local SET digest = NULL, held = 0 WHERE kind = ? AND uid = ?", kind, uid)
        }
        return Write(key.path, digest, content, null) to written
    }

    /** What this phone wrote last for a shard, read in the order of the ids. */
    private class Written(private val reader: StateReader) : AutoCloseable {
        private var head = reader.next()
        fun find(uid: String): CloudRecord? {
            while (head != null && head!!.uid < uid) head = reader.next()
            return head?.takeIf { it.uid == uid }
        }
        override fun close() = reader.close()
    }

    /** The file about to be replaced if there is one, otherwise the one in the cloud. */
    private fun lastWritten(bucket: Int, pending: Write?): Written? {
        pending?.let { write -> payload(write.key).takeIf(File::isFile)?.let { return Written(StateReader(it, StateKey.parse(write.key)!!)) } }
        val file = write(bucket, CURRENT)?.file ?: return null
        return states("read = 1 AND id = ?", file).firstOrNull()?.let { Written(open(it)) }
    }

    private class ChangedMeanwhile : RuntimeException()

    /** An upload that is no longer wanted may have arrived all the same. */
    private fun giveUp(write: Write) = db.transaction {
        db.run("UPDATE cloud_writes SET phase = ?, file = (SELECT id FROM cloud_uploads u WHERE u.key = cloud_writes.key) WHERE key = ?", REPLACED, write.key)
        drive.finished(write.key)
        payload(write.key).delete()
    }

    private fun send(jobs: MutableList<Job>, stop: () -> Boolean) {
        if (jobs.isEmpty()) return
        val batch = jobs.toList()
        jobs.clear()
        val results = together(batch) { job -> drive.put(job.write.key, job.write.content, stop) { job.payload.inputStream() } }
        // What has arrived is recorded even if another one failed.
        results.forEachIndexed { i, result -> result.getOrNull()?.let { commit(batch[i], it) } }
        results.firstNotNullOfOrNull { it.exceptionOrNull() }?.let { throw it }
    }

    private fun commit(job: Job, file: DriveObject) {
        val kind = if (job.bucket == CloudWire.COLLECTIONS) CATEGORY else ITEM
        val index = Index()
        StateReader(job.payload, StateKey.parse(job.write.key)!!).use { reader -> while (true) index.add(reader.next() ?: break) }
        val pass = pass()
        db.transaction {
            write(job.bucket, CURRENT)?.let { old ->
                db.run("UPDATE cloud_writes SET phase = ? WHERE key = ?", REPLACED, old.key)
                old.file?.let { gone(it, quietly = true) }
            }
            db.run("UPDATE cloud_writes SET phase = ?, file = ? WHERE key = ?", CURRENT, file.id, job.write.key)
            seen(file, pass, read = 1)
            index.save(file.id)
            // Everything others had left was merged before, so this is the merged state now.
            for ((uid, digest) in job.rows) {
                covered(kind, uid, job.bucket, digest, pass)
                db.run("UPDATE cloud_local SET due = NULL WHERE kind = ? AND uid = ? AND digest = ?", kind, uid, digest)
            }
            val kept = job.rows.mapTo(HashSet()) { it.first }
            val left = db.query("SELECT uid FROM cloud_owned WHERE bucket = ?", job.bucket) { it.string(0) } - kept
            for (uid in left) db.run("DELETE FROM cloud_owned WHERE uid = ? AND bucket = ?", uid, job.bucket)
            if (left.isNotEmpty()) changed(job.bucket)
        }
        job.payload.renameTo(copyOf(file))
        drive.finished(job.write.key)
    }

    private class Old(val key: String, val sha256: String, val ids: List<String>)

    /** Deletes this phone's replaced files, after a look at what is really there. */
    private fun clean(stop: () -> Boolean) {
        db.run("DELETE FROM cloud_writes WHERE phase = ? AND at < ? AND NOT EXISTS (SELECT 1 FROM cloud_objects o WHERE o.key = cloud_writes.key)", DELETED, now() - LAG_MS)
        // A listing that lags can show a deleted file again.
        val old = db.query(
            "SELECT key, sha256, file FROM cloud_writes w WHERE phase = ? OR phase = ? AND EXISTS (SELECT 1 FROM cloud_objects o WHERE o.key = w.key)", REPLACED, DELETED,
        ) { Triple(it.string(0), it.string(1), it.text(2)) }.map { (key, sha256, file) ->
            Old(key, sha256, (db.query("SELECT id FROM cloud_objects WHERE key = ?", key) { it.string(0) } + listOfNotNull(file)).distinct())
        }
        if (old.isEmpty()) return
        val results = together(old) { write ->
            check(stop)
            for (id in write.ids) {
                val file = drive.metadata(id)
                if (file != null && file.key == write.key && file.sha256 == write.sha256) drive.delete(id)
                db.transaction { gone(id) }
            }
            db.run("UPDATE cloud_writes SET phase = ?, at = ? WHERE key = ?", DELETED, now(), write.key)
        }
        results.firstNotNullOfOrNull { it.exceptionOrNull() }?.let { throw it }
    }

    // ==================== Files ====================

    private class FileRow(val sha256: String, val size: Long, val mime: String?, val mine: Boolean, val stored: Boolean)

    /**
     * Uploads files of live items that are here and that the cloud lacks, small ones first. Large ones
     * wait until [unmetered] allows them. Stops at the first sign that nothing else would work either.
     */
    fun sendFiles(unmetered: () -> Boolean, stop: () -> Boolean = DriveStore.NEVER): CloudStatus = synchronized(uploads) {
        val here = files.here()
        overLimit = 0
        driveFull = false
        if (here.isEmpty()) {
            missingSince.clear()
            return status()
        }
        val originals = library.originals().mapTo(HashSet()) { it.sha256 }
        val at = now()
        val retries = retry
        fun ready(key: String) = retries[key]?.let { it.first <= at } ?: true
        val allRows = db.query(
            """SELECT l.sha256, max(l.size), max(l.mime), max(${mine("l")}), max(${stored("l")}) FROM cloud_local l
               WHERE l.sha256 IS NOT NULL AND NOT ${uncovered("l")} GROUP BY l.sha256 ORDER BY 2, 1""",
        ) { FileRow(it.string(0), it.long(1), it.text(2), it.long(3) == 1L, it.long(4) == 1L) }
        val relayCandidates = allRows.filter { !it.stored && !it.mine && it.sha256 in here }.mapTo(HashSet()) { it.sha256 }
        missingSince.keys.retainAll(relayCandidates)
        val rows = allRows.filter { row ->
            if (row.sha256 !in here) false else if (row.stored || row.mine) true
            // The device it was added on is probably about to upload it.
            else at - (missingSince.putIfAbsent(row.sha256, at) ?: at) >= RELAY_MS
        }
        var room: Long? = null
        var freeOnDrive = Long.MAX_VALUE
        val batch = ArrayList<() -> Unit>()
        fun send() {
            val results = together(batch.toList()) { it() }
            batch.clear()
            for (error in results.mapNotNull { it.exceptionOrNull() }) {
                if (error !is CloudException || error.reason in BLOCKING) throw error
                if (error.reason == Reason.NO_SPACE) {
                    overLimit++
                    driveFull = true
                }
            }
        }
        for (row in rows) {
            check(stop)
            val file = here.getValue(row.sha256)
            val key = CloudWire.BLOB + row.sha256
            if (row.stored && row.sha256 in originals && files.releases) {
                // Before the phone may drop its only copy, Drive has to say that it still has the file.
                val id = db.first("SELECT id FROM cloud_objects WHERE key = ? AND sha256 = ? AND size = ?", key, row.sha256, row.size) { it.string(0) } ?: continue
                val now = drive.metadata(id)
                if (now?.key == key && now.sha256 == row.sha256 && now.size == row.size) files.confirmed(row.sha256)
                else db.transaction { gone(id) }
                continue
            }
            val thumb = CloudWire.THUMB + row.sha256
            val wantsThumb = pictured(row.mime) && ready(thumb) && !db.exists("SELECT 1 FROM cloud_objects WHERE key = ?", thumb)
            val wantsFile = !row.stored && ready(key) && (row.size <= METERED_LIMIT || unmetered())
            if (!row.stored && row.size > FILE_LIMIT) { overLimit++; continue }
            if (!wantsFile && !(row.stored && wantsThumb)) continue
            if (wantsFile) {
                val left = room ?: run {
                    freeOnDrive = drive.available() - RESERVE
                    val used = db.first("SELECT coalesce(sum(size), 0) FROM cloud_objects WHERE bucket IS NULL") { it.long(0) } ?: 0
                    minOf(TOTAL_LIMIT - used, freeOnDrive)
                }
                if (row.size + THUMB_LIMIT > left) {
                    if (row.size + THUMB_LIMIT > freeOnDrive) driveFull = true
                    room = left
                    overLimit++
                    continue
                }
                room = left - row.size - THUMB_LIMIT
                freeOnDrive -= row.size + THUMB_LIMIT
            }
            if (row.size > DriveStore.SMALL_UPLOAD) send()
            batch += {
                val until: () -> Boolean = { stop() || row.size > METERED_LIMIT && !unmetered() }
                if (wantsFile) attempt(retries, key) { sendFile(row, key, file, row.sha256 in originals, until) }
                if (wantsThumb) attempt(retries, thumb) { sendThumb(thumb, file, row.mime, stop) }
            }
            if (batch.size == PARALLEL || row.size > DriveStore.SMALL_UPLOAD) send()
        }
        send()
        // What was not tried again has gone or is waiting for something else than time.
        retries.values.removeIf { it.first <= at }
        status()
    }

    private fun pictured(mime: String?) = mime != null && (mime.startsWith("image/") || mime.startsWith("video/"))

    /** Old in-flight uploads can only update the retry deadlines for their previous network. */
    fun networkChanged() { retry = ConcurrentHashMap() }

    private fun attempt(retries: MutableMap<String, Pair<Long, Long>>, key: String, send: () -> Unit) {
        try {
            send()
            retries.remove(key)
        } catch (e: IOException) {
            val reason = (e as? CloudException)?.reason
            if (reason != Reason.STOPPED) {
                val wait = retries[key]?.second ?: 5_000
                retries[key] = now() + wait to minOf(wait * 2, 300_000)
            }
            throw e
        }
    }

    private fun sendFile(row: FileRow, key: String, file: File, original: Boolean, stop: () -> Boolean) {
        val content = try { Digests.of(file) } catch (_: FileNotFoundException) { return }
        if (content != StagedFile(row.sha256, row.size)) return
        val made = drive.put(key, content, stop) { file.inputStream() }
        db.transaction { seen(made, pass()) }
        missingSince.remove(row.sha256)
        drive.finished(key)
        if (original && files.releases) files.confirmed(row.sha256)
    }

    private fun sendThumb(key: String, file: File, mime: String?, stop: () -> Boolean) {
        val image = files.thumbnail(file, mime, THUMB_LIMIT - 32) ?: return
        val body = Digests.sha256().digest(image) + image
        val made = drive.put(key, StagedFile(sha256Hex(body), body.size.toLong()), stop) { body.inputStream() }
        db.transaction { seen(made, pass()) }
        drive.finished(key)
    }

    /** Whether a file can be loaded from the cloud, as far as this phone knows. */
    fun has(sha256: String) = db.exists("SELECT 1 FROM cloud_objects WHERE key = ? AND sha256 = ?", CloudWire.BLOB + sha256, sha256)

    /** The checksums of all files that can be loaded from the cloud. */
    fun stored(): Set<String> = db.query(
        "SELECT sha256 FROM cloud_objects WHERE key > ? AND key < ? AND sha256 IS NOT NULL", CloudWire.BLOB, CloudWire.BLOB.dropLast(1) + "0",
    ) { it.string(0) }.toHashSet()

    /** Changes when files or pictures have come to the cloud. */
    fun count(): Long = db.first("SELECT count(*) FROM cloud_objects WHERE bucket IS NULL") { it.long(0) } ?: 0

    /** Loads a file into [target], continuing what is there, and checks it. */
    fun fetch(sha256: String, size: Long, target: File, stop: () -> Boolean = DriveStore.NEVER, onBytes: (Long) -> Unit = {}) {
        download(CloudWire.BLOB + sha256, { it.sha256 == sha256 && (size <= 0 || it.size == size) }) { file ->
            drive.download(file, target, FILE_LIMIT, stop, onBytes)
            if (Digests.of(target).sha256 != sha256) {
                target.delete()
                throw cloudError(Reason.INVALID)
            }
        }
    }

    /** The small picture of a file, or null when there is none. */
    fun thumbnail(sha256: String): ByteArray? {
        val key = CloudWire.THUMB + sha256
        if (!db.exists("SELECT 1 FROM cloud_objects WHERE key = ?", key)) return null
        val target = File(dir, "thumb-$sha256-${randomId()}")
        return try {
            download(key, { it.size in 33..THUMB_LIMIT }) { file ->
                drive.download(file, target, THUMB_LIMIT.toLong())
                val body = target.readBytes()
                val image = body.copyOfRange(32, body.size)
                if (!MessageDigest.isEqual(Digests.sha256().digest(image), body.copyOf(32))) throw cloudError(Reason.INVALID)
                image
            }
        } finally {
            target.delete()
        }
    }

    private fun <T> download(key: String, fits: (DriveObject) -> Boolean, load: (DriveObject) -> T): T {
        downloads.acquire()
        try {
            val known = db.query("SELECT id, size, sha256 FROM cloud_objects WHERE key = ? ORDER BY id", key) {
                DriveObject(it.string(0), key, it.long(1), it.text(2), null, null)
            }.firstOrNull(fits)
            if (known != null) try { return load(known) } catch (e: CloudException) {
                if (e.reason != Reason.MISSING) throw e
                db.transaction { gone(known.id) }
            }
            var found: DriveObject? = null
            drive.list(key) { page -> found = found ?: page.firstOrNull(fits) }
            return load(found ?: throw cloudError(Reason.MISSING))
        } finally {
            downloads.release()
        }
    }

    /** Deletes all Slipstream backup files from Google Drive (sign-out "delete backup" choice, §4). */
    fun deleteAllFromDrive(stop: () -> Boolean = DriveStore.NEVER) = synchronized(passes) {
        synchronized(uploads) {
            val fileIds = LinkedHashSet<String>()
            drive.list(stop = stop, deleting = true) { page ->
                page.filter { DriveStore.isBackupObject(it.key, it.mime) }.mapTo(fileIds) { it.id }
            }
            // Also include locally known Drive IDs in case Drive's files.list index lags behind recent uploads.
            val backedUp = db.query("SELECT id, key, mime FROM cloud_objects") { Triple(it.string(0), it.string(1), it.text(2)) }
            val uploads = db.query("SELECT id, key FROM cloud_uploads") { it.string(0) to it.string(1) }
            val unlisted = backedUp.filter { DriveStore.isBackupObject(it.second, it.third) }.mapTo(LinkedHashSet()) { it.first }
            uploads.filter { DriveStore.isBackupObject(it.second, null) }.mapTo(unlisted) { it.first }
            db.query("SELECT file FROM cloud_hub WHERE file IS NOT NULL") { it.string(0) }
                .forEach { unlisted += it }
            db.query("SELECT file FROM cloud_introductions WHERE file IS NOT NULL") { it.string(0) }
                .forEach { unlisted += it }
            db.query("SELECT file FROM cloud_writes WHERE file IS NOT NULL") { it.string(0) }
                .forEach { unlisted += it }
            unlisted.removeAll(fileIds)
            val fileResults = together(fileIds.toList()) { id ->
                check(stop)
                drive.delete(id)
            }
            fileResults.firstNotNullOfOrNull { it.exceptionOrNull() }?.let { throw it }
            // The containing folder can also hold the user's own files and receives later backups.
            val unlistedResults = together(unlisted.toList()) { id ->
                check(stop)
                drive.deleteBackupObject(id)
            }
            unlistedResults.firstNotNullOfOrNull { it.exceptionOrNull() }?.let { throw it }
            db.transaction { ShelfSchema.clearCloud(db) }
            hubSent.clear()
            missingSince.clear()
            retry.clear()
            settledAt = -1
            overLimit = 0
            driveFull = false
            dir.listFiles()?.forEach { it.delete() }
        }
    }

    companion object {
        const val FILE_LIMIT = 2L * 1024 * 1024 * 1024
        const val TOTAL_LIMIT = 10L * 1024 * 1024 * 1024
        const val RESERVE = 1024L * 1024 * 1024
        const val METERED_LIMIT = 10_000_000L
        const val RELAY_MS = 5 * 60_000L
        /** Section 1: All state is written to Drive in batches, at most once every 5 minutes. */
        const val ALL_BATCH_MS = 5 * 60_000L
        private const val STATE_FILE_LIMIT = CloudWire.STATE_LIMIT + 1024 * 1024
        private const val THUMB_LIMIT = 30 * 1024
        private const val LAG_MS = 7L * 24 * 60 * 60 * 1000
        private const val PENDING = 0
        private const val CURRENT = 1
        private const val REPLACED = 2
        private const val DELETED = 3
        /** After these the next file would fail as well. */
        private val BLOCKING = setOf(Reason.SIGN_IN, Reason.PERMISSION, Reason.NOT_REGISTERED, Reason.STOPPED)
    }
}

private const val PARALLEL = 4

/** Runs a few requests side by side, as each one mostly waits. The threads end with the work. */
internal fun <T, R> together(work: List<T>, one: (T) -> R): List<Result<R>> {
    if (work.size < 2) return work.map { runCatching { one(it) } }
    val pool = Executors.newFixedThreadPool(minOf(work.size, PARALLEL))
    try {
        return pool.invokeAll(work.map { Callable { one(it) } }).map { future ->
            try { Result.success(future.get()) } catch (e: ExecutionException) { Result.failure(e.cause ?: e) }
        }
    } finally {
        pool.shutdownNow()
    }
}

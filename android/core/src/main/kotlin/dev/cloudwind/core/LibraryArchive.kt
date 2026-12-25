@file:OptIn(ExperimentalSerializationApi::class)

package dev.cloudwind.core

import java.io.ByteArrayOutputStream
import java.io.File
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.util.zip.Deflater
import java.util.zip.ZipEntry
import java.util.zip.ZipInputStream
import java.util.zip.ZipOutputStream
import kotlinx.serialization.EncodeDefault
import kotlinx.serialization.ExperimentalSerializationApi
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive

/**
 * Portable ZIP backup of All, every collection (including private ones), and local files on this device
 * (docs/ACCOUNT_AND_ALL.md §3: "Save a copy first" and "Restore from a copy").
 *
 * ZIP layout:
 *  - `manifest.json` — UTF-8 JSON ([Manifest], `v = 1`) describing All's switches, all live collections
 *    (shared and private), and all live items with their memberships (`in`).
 *  - `files/<sha256>` — raw file or long-text bytes for each item whose file is present locally on this
 *    device at export time (deduplicated by lowercase 64-hex SHA-256).
 */
object LibraryArchive {
    const val FORMAT_VERSION = 1
    const val APP_ID = "slipstream-android"
    const val MANIFEST_ENTRY = "manifest.json"
    const val FILES_PREFIX = "files/"
    private const val MAX_MANIFEST_BYTES = 64 * 1024 * 1024
    private const val BUFFER_BYTES = 64 * 1024

    @Serializable
    data class AllSwitches(
        @EncodeDefault val shared: Boolean = true,
        @EncodeDefault val cloud: Boolean = false,
    )

    @Serializable
    data class ArchiveCollection(
        val uid: String,
        val name: String,
        val color: String? = null,
        @EncodeDefault val order: Long = 0,
        @EncodeDefault val shared: Boolean = true,
        @EncodeDefault val cloud: Boolean = true,
        @EncodeDefault @SerialName("exclude_from_all") val excludeFromAll: Boolean = false,
        val locked: Boolean = false,
    )

    /** A key of locked collections as it is kept here: only this phone can read it. */
    @Serializable
    data class ArchiveKey(val id: String, val public: String, val key: String) {
        override fun toString() = "ArchiveKey"
    }

    @Serializable
    data class ArchiveItem(
        val uid: String,
        val kind: String,
        val text: String? = null,
        val title: String? = null,
        @EncodeDefault val favorite: Boolean = false,
        val name: String? = null,
        val mime: String? = null,
        @EncodeDefault val size: Long = 0,
        val sha256: String? = null,
        /** Kind of secret of an item that is protected by itself. */
        val secret: String? = null,
        val formats: Map<String, String> = emptyMap(),
        val origin: String? = null,
        val app: String? = null,
        @EncodeDefault val created: Long = 0,
        @SerialName("in") val memberships: List<String> = emptyList(),
        @EncodeDefault @SerialName("has_local_file") val hasLocalFile: Boolean = false,
    )

    @Serializable
    data class Manifest(
        @EncodeDefault val v: Int = FORMAT_VERSION,
        @SerialName("exported_at") val exportedAt: Long,
        @EncodeDefault val app: String = "slipstream-android",
        @EncodeDefault val all: AllSwitches = AllSwitches(),
        @EncodeDefault val collections: List<ArchiveCollection> = emptyList(),
        @EncodeDefault val items: List<ArchiveItem> = emptyList(),
        val locks: List<ArchiveKey> = emptyList(),
    )

    data class Summary(val collections: Int, val items: Int, val files: Int)

    /**
     * Writes a ZIP containing `manifest.json` and any local files in [localFiles] referenced by live items.
     * Holds only what is currently on this device (docs/ACCOUNT_AND_ALL.md §3, §5).
     */
    fun export(
        db: SqlDb,
        localFiles: Map<String, File>,
        out: OutputStream,
        nowMs: Long = System.currentTimeMillis(),
    ): Summary {
        val (manifest, filesToWrite) = db.transaction { buildManifest(db, localFiles, nowMs) }
        val manifestBytes = libraryJson.encodeToString(Manifest.serializer(), manifest).toByteArray(Charsets.UTF_8)
        ZipOutputStream(out.buffered(BUFFER_BYTES)).use { zip ->
            zip.setLevel(Deflater.BEST_SPEED)
            zip.putNextEntry(ZipEntry(MANIFEST_ENTRY).apply { time = nowMs })
            zip.write(manifestBytes)
            zip.closeEntry()
            val buf = ByteArray(BUFFER_BYTES)
            for ((sha256, file) in filesToWrite) {
                zip.putNextEntry(ZipEntry(FILES_PREFIX + sha256).apply { time = nowMs })
                file.inputStream().use { input ->
                    while (true) {
                        val n = input.read(buf)
                        if (n < 0) break
                        zip.write(buf, 0, n)
                    }
                }
                zip.closeEntry()
            }
        }
        return Summary(manifest.collections.size, manifest.items.size, filesToWrite.size)
    }

    private fun buildManifest(
        db: SqlDb,
        localFiles: Map<String, File>,
        nowMs: Long,
    ): Pair<Manifest, LinkedHashMap<String, File>> {
        val active = db.exists("SELECT 1 FROM library_state WHERE active = 1")
        val allSwitches = AllSwitches(
            shared = !db.private(SharedLibrary.ALL_UID),
            cloud = !db.cloudOff(SharedLibrary.ALL_UID),
        )
        val collections = db.query(
            """SELECT id, name, color, sort_order, exclude_from_all, $SHARED,
               NOT EXISTS (SELECT 1 FROM library_fields f WHERE f.kind = 0 AND f.uid = categories.id AND f.field = 'cloud' AND f.value = 'false'), locked
               FROM categories ORDER BY sort_order ASC, id ASC""",
        ) {
            ArchiveCollection(
                uid = it.string(0),
                name = it.string(1),
                color = it.text(2),
                order = it.long(3),
                shared = it.long(5) == 1L,
                cloud = it.long(6) == 1L,
                excludeFromAll = it.long(4) == 1L,
                locked = it.long(7) == 1L,
            )
        }
        val memberships = HashMap<String, MutableList<String>>()
        db.query("SELECT item_id, category_id FROM item_categories ORDER BY item_id, sort_idx") {
            memberships.getOrPut(it.string(0)) { ArrayList(1) }.add(it.string(1))
        }
        val filesToWrite = LinkedHashMap<String, File>()
        // What is in locked collections has no row in the lists.
        val hidden = db.query("SELECT uid FROM library_locked ORDER BY uid") { it.string(0) }.mapNotNull { uid ->
            val fields = db.fields(ITEM, uid)
            content(fields)?.let { db.itemRow(uid, it, db.liveCollections(fields), db.inAll(fields), fields) }
        }
        val items = (db.query("$ITEM_COLUMNS FROM items ORDER BY created DESC, id ASC") { row ->
            shelfItem(row, memberships)
        } + hidden).map { shown ->
            val fields = if (active) db.fields(ITEM, shown.id) else emptyMap()
            val storedContent = content(fields)
            val sha = storedContent?.sha256 ?: Outbox.normalizeSha256(shown.sha256)
            val localFile = sha?.let { hash -> localFiles[hash]?.takeIf(File::isFile) }
            if (sha != null && localFile != null) filesToWrite.putIfAbsent(sha, localFile)
            val places = buildList {
                if (shown.inAll) add(SharedLibrary.ALL_UID)
                addAll(shown.effectiveCategories)
            }
            ArchiveItem(
                uid = shown.id,
                kind = storedContent?.kind ?: shown.kind,
                text = storedContent?.text ?: shown.text,
                title = shown.custom_title,
                favorite = shown.favorite,
                name = storedContent?.name ?: shown.name,
                mime = storedContent?.mime ?: shown.mime,
                size = storedContent?.size ?: shown.size,
                sha256 = sha,
                secret = storedContent?.secret,
                formats = storedContent?.formats.orEmpty(),
                origin = fields["origin"]?.let { unquote(it.v) } ?: shown.source,
                app = fields["app"]?.let { unquote(it.v) },
                created = shown.created,
                memberships = places,
                hasLocalFile = localFile != null,
            )
        }
        return Manifest(
            exportedAt = nowMs,
            all = allSwitches,
            collections = collections,
            items = items,
            locks = db.query("SELECT id, public, key FROM library_vaults ORDER BY id") { ArchiveKey(it.string(0), it.string(1), it.string(2)) },
        ) to filesToWrite
    }

    /**
     * Replaces this device's library data with the contents of [input] (a ZIP written by [export]).
     * Caller must ensure the device is signed out or syncing has not started yet (docs/ACCOUNT_AND_ALL.md §3).
     */
    fun restore(
        db: SqlDb,
        files: LibraryFiles,
        deviceId: String,
        input: InputStream,
        tempDir: File,
        nowMs: Long = System.currentTimeMillis(),
        keys: KeyWrap = KeyWrap.None,
    ): Summary {
        tempDir.mkdirs()
        val staging = File(tempDir, "restore-${randomId()}").apply { mkdirs() }
        var manifest: Manifest? = null
        val extracted = HashMap<String, File>()
        try {
            ZipInputStream(input.buffered(BUFFER_BYTES)).use { zip ->
                val buf = ByteArray(BUFFER_BYTES)
                while (true) {
                    val entry = zip.nextEntry ?: break
                    val name = entry.name
                    if (entry.isDirectory || name.contains("..")) {
                        zip.closeEntry()
                        continue
                    }
                    when {
                        name == MANIFEST_ENTRY -> {
                            val out = ByteArrayOutputStream()
                            while (true) {
                                val n = zip.read(buf)
                                if (n < 0) break
                                if (out.size() + n > MAX_MANIFEST_BYTES) throw Explained("This copy can't be read.")
                                out.write(buf, 0, n)
                            }
                            val rawManifest = out.toString(Charsets.UTF_8.name())
                            val rootObj = try {
                                libraryJson.parseToJsonElement(rawManifest) as? JsonObject
                            } catch (e: IllegalArgumentException) {
                                throw Explained("This file isn't a Slipstream backup copy.", e)
                            } ?: throw Explained("This file isn't a Slipstream backup copy.")
                            val appTag = (rootObj["app"] as? JsonPrimitive)?.takeIf { it.isString }?.content
                            val formatTag = (rootObj["format"] as? JsonPrimitive)?.takeIf { it.isString }?.content
                            if ((appTag != null && appTag != APP_ID) || (formatTag == "slipstream-copy" && appTag != APP_ID)) {
                                throw Explained("This copy was made on another kind of device, so it can't be restored on this phone.")
                            }
                            manifest = try {
                                libraryJson.decodeFromJsonElement(Manifest.serializer(), rootObj)
                            } catch (e: IllegalArgumentException) {
                                throw Explained("This copy can't be read.", e)
                            }
                        }
                        name.startsWith(FILES_PREFIX) -> {
                            val sha = name.removePrefix(FILES_PREFIX)
                            if (isHex(sha, 64)) {
                                val dst = File(staging, sha)
                                val digest = Digests.sha256()
                                dst.outputStream().buffered(BUFFER_BYTES).use { out ->
                                    while (true) {
                                        val n = zip.read(buf)
                                        if (n < 0) break
                                        digest.update(buf, 0, n)
                                        out.write(buf, 0, n)
                                    }
                                }
                                if (hexOf(digest.digest()) == sha) extracted[sha] = dst else dst.delete()
                            }
                        }
                    }
                    zip.closeEntry()
                }
            }
            val parsed = manifest ?: throw Explained("This file isn't a Slipstream backup copy.")
            if (parsed.app != APP_ID) {
                throw Explained("This copy was made on another kind of device, so it can't be restored on this phone.")
            }
            if (parsed.v != FORMAT_VERSION) throw Explained("This copy was made by a newer version of Slipstream.")

            // Persist extracted files into the library's file store before starting the DB transaction.
            val savedPaths = HashMap<String, Pair<String, StagedFile>>()
            for ((sha, tmp) in extracted) {
                val size = tmp.length()
                val path = files.saveFile(sha, tmp)
                savedPaths[sha] = path to StagedFile(sha, size)
            }

            return db.transaction {
                ShelfSchema.clear(db)
                val device = deviceId.take(16).ifEmpty { randomId().take(16) }
                val replica = randomId()
                db.run(
                    "UPDATE library_state SET active = 1, rev = 0, view_rev = view_rev + 1, millis = ?, counter = 0, device = ?, replica = ?, mirror_of = NULL",
                    nowMs, device, replica,
                )
                val state = db.first("SELECT rev, view_rev, millis, counter, device, replica, mirror_of FROM library_state") {
                    LibraryState(it.long(0), it.long(1), ClockState(it.long(2), it.long(3).toInt()), it.string(4), it.string(5), it.text(6))
                }!!
                val change = LibraryChange(db, files, { nowMs }, state)

                // A key from another phone cannot be read here. It comes from the other devices then.
                for (lock in parsed.locks) {
                    if (keys.unwrap(lock.key)?.let { VaultKey.of(lock.id, it) } == null) continue
                    db.run("INSERT INTO library_vaults(id, public, key) VALUES (?, ?, ?)", lock.id, lock.public, lock.key)
                    change.newObject(CATEGORY, Vaults.UID)
                    change.put(CATEGORY, Vaults.UID, Vaults.FIELD + Vaults.name(lock.id), Vaults.HERE, change.stamp(emptyMap(), nowMs))
                    change.mark(CATEGORY, Vaults.UID, removed = false)
                }

                // Built-in All switches.
                if (!parsed.all.shared) db.run("INSERT OR IGNORE INTO library_private(uid) VALUES (?)", SharedLibrary.ALL_UID)
                if (parsed.all.cloud) change.setCloud(SharedLibrary.ALL_UID, true, nowMs)

                // Collections (shared and private).
                val collectionMap = HashMap<String, String>()
                for (col in parsed.collections) {
                    val cleanName = col.name.trim()
                    if (!LibraryRules.name(cleanName)) continue
                    val uid = if (isHex(col.uid, 32) && col.uid !in collectionMap.values) col.uid else randomId()
                    collectionMap[col.uid] = uid
                    change.newObject(CATEGORY, uid)
                    if (!col.shared) db.run("INSERT OR IGNORE INTO library_private(uid) VALUES (?)", uid)
                    val t = change.stamp(emptyMap(), nowMs)
                    change.put(CATEGORY, uid, "name", quote(cleanName), t)
                    change.put(CATEGORY, uid, "color", quote(col.color?.takeIf { it.isNotBlank() && LibraryRules.color(it) }), t)
                    change.put(CATEGORY, uid, "order", col.order.coerceAtLeast(0).toString(), t)
                    change.put(CATEGORY, uid, "deleted", "false", t)
                    if (!col.cloud) change.put(CATEGORY, uid, "cloud", "false", t)
                    if (col.locked) change.put(CATEGORY, uid, "locked", "true", t)
                    change.refresh(CATEGORY, uid, db.fields(CATEGORY, uid))
                    if (col.excludeFromAll) db.run("UPDATE categories SET exclude_from_all = 1 WHERE id = ?", uid)
                }

                // Items.
                val usedItems = HashSet<String>()
                var restoredItems = 0
                for (item in parsed.items) {
                    val places = item.memberships.mapNotNull { m ->
                        if (m == SharedLibrary.ALL_UID) SharedLibrary.ALL_UID else collectionMap[m]
                    }.distinct()
                    if (places.isEmpty()) continue
                    val uid = if (LibraryRules.itemId(item.uid) && usedItems.add(item.uid)) item.uid else randomId().also(usedItems::add)
                    val isFile = item.kind == ShelfSync.KIND_IMAGE || item.kind == ShelfSync.KIND_FILE
                    val saved = item.sha256?.let { savedPaths[it] }
                    val wireKind = when (item.kind) {
                        ShelfSync.KIND_IMAGE, ShelfSync.KIND_FILE, ShelfSync.KIND_LINK, ShelfSync.KIND_COLOR -> item.kind
                        else -> ShelfSync.KIND_TEXT
                    }
                    val content = if (item.kind == LibraryContent.LOCKED) {
                        LibraryContent(
                            LibraryContent.LOCKED, text = if (item.sha256 == null) "" else null, size = item.size.takeIf { item.sha256 != null },
                            sha256 = item.sha256, secret = item.secret, formats = item.formats,
                        )
                    } else if (isFile) {
                        LibraryContent(
                            kind = wireKind,
                            name = item.name,
                            mime = item.mime,
                            size = saved?.second?.size ?: item.size,
                            sha256 = item.sha256,
                        )
                    } else if (item.sha256 == null && item.text != null && LibraryRules.bytes(item.text) <= LibraryPage.INLINE_BYTES) {
                        LibraryContent(kind = wireKind, text = item.text, formats = item.formats)
                    } else {
                        val textBytes = item.text?.toByteArray(Charsets.UTF_8)
                        val hash = item.sha256 ?: textBytes?.let(::sha256Hex)
                        if (item.text != null && hash != null) db.savePreview(hash, item.text)
                        else if (saved != null && hash != null) {
                            runCatching {
                                File(saved.first).inputStream().use { input ->
                                    val head = ByteArray(16 * 1024)
                                    val n = input.read(head)
                                    if (n > 0) String(head, 0, n, Charsets.UTF_8) else null
                                }
                            }.getOrNull()?.let { db.savePreview(hash, it) }
                        }
                        LibraryContent(
                            kind = wireKind,
                            size = saved?.second?.size ?: item.size.takeIf { it > 0L } ?: textBytes?.size?.toLong() ?: 0L,
                            sha256 = hash,
                            formats = item.formats,
                        )
                    }
                    if (!LibraryRules.valid(content, cloud = false)) continue
                    change.newObject(ITEM, uid)
                    val t = change.stamp(emptyMap(), nowMs)
                    change.put(ITEM, uid, "content", encode(content), t)
                    change.put(ITEM, uid, "title", quote(item.title), t)
                    change.put(ITEM, uid, "favorite", item.favorite.toString(), t)
                    change.put(ITEM, uid, "deleted", "false", t)
                    item.origin?.let { change.put(ITEM, uid, "origin", quote(it), t) }
                    item.app?.let { change.put(ITEM, uid, "app", quote(it), t) }
                    change.put(ITEM, uid, "created", item.created.coerceAtLeast(0).toString(), t)
                    for (place in places) {
                        change.put(ITEM, uid, place, "true", t)
                        if (place != SharedLibrary.ALL_UID) matchKey(place, content)?.let { change.addKey(it, uid) }
                    }
                    // The others may still know it from before the lock.
                    if (SharedLibrary.ALL_UID !in places && places.any(db::locked)) change.put(ITEM, uid, SharedLibrary.ALL_UID, "false", t)
                    if (saved != null && content.sha256 != null) {
                        db.run(
                            "INSERT OR IGNORE INTO library_files(sha256, uid, path, size) VALUES (?, ?, ?, ?)",
                            content.sha256, uid, saved.first, saved.second.size,
                        )
                    }
                    change.refresh(ITEM, uid, db.fields(ITEM, uid))
                    restoredItems++
                }

                change.finish()
                db.run(
                    "UPDATE library_state SET rev = ?, view_rev = ?, millis = ?, counter = ?, device = ?, replica = ?, mirror_of = ?",
                    state.rev, state.view, state.clock.millis, state.clock.counter, state.device, state.replica, state.mirrorOf,
                )
                Summary(collectionMap.size, restoredItems, savedPaths.size)
            }
        } finally {
            staging.deleteRecursively()
        }
    }
}

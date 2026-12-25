package dev.cloudwind.core

import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.security.DigestInputStream

const val FILE_ELSEWHERE = "This file is still on your other devices."

/** What was read from boxes while locked collections are open. Drop it to lock them again. */
class OpenedBoxes {
    internal class Box(val stamp: String, val envelope: Envelope)
    internal val boxes = HashMap<String, Box>()
}

/** [unreadable] items are encrypted with a key this phone does not have, or are damaged. */
class LockedList(val items: List<ShelfItem>, val unreadable: Int)

/** An encrypted file as it is kept and sent. */
data class SealedFile(val sha256: String, val size: Long)

/** The content of one item after the unlock. [text] is null for a file. */
class OpenedItem(val kind: String, val text: String?, val html: String?, val name: String?, val mime: String?, val size: Long, val file: SealedFile?) {
    override fun toString() = "OpenedItem"
}

/**
 * Locked collections and protected items (docs/LOCKED_COLLECTIONS.md). Nothing here asks for the unlock: whoever shows
 * what these functions return asks first.
 *
 * An item is hidden or shown again in the transaction that brings the lock or the membership. Encrypting and opening
 * follow outside of a transaction, one item at a time, and can stop and go on at any point.
 */
class LockedItems internal constructor(
    private val library: SharedLibrary,
    private val db: SqlDb,
    private val files: LibraryFiles,
    private val now: () -> Long,
) {
    private val vaults get() = library.vaults

    /** Without it a locked collection can neither be opened nor added to. */
    val hasKey: Boolean get() = vaults.any

    fun isLocked(collection: String): Boolean = collection != SharedLibrary.ALL_UID && db.locked(db.shown(CATEGORY, collection))

    /** Its content is encrypted. */
    fun holds(id: String): Boolean = sealed(fields(id))

    /** Encrypted together with its title, as everything in a locked collection. */
    fun boxed(id: String): Boolean = content(fields(id))?.let { it.sealed && it.secret == null } == true

    /** Is in a locked collection, or was until just now. No list shows it. */
    fun hides(id: String): Boolean = db.exists("SELECT 1 FROM library_locked WHERE uid = ?", db.shown(ITEM, id))

    private fun fields(id: String) = db.fields(ITEM, db.shown(ITEM, id))

    // ==================== Actions of the user ====================

    /** Hides what is in it at once. [settleCollection] encrypts it. */
    fun lock(collection: String) = library.write { setLocked(collection, true, null) }

    /** Needs the unlock. [settleCollection] opens what is in it. */
    fun removeLock(collection: String) = library.write { setLocked(collection, false, null) }

    /** What this phone changed itself is encrypted or opened right away. */
    fun settleCollection(collection: String) { settle(0, members(collection)) }

    fun members(collection: String): Set<String> = db.query(
        "SELECT uid FROM library_fields WHERE kind = 1 AND length(field) = 32 AND field = ? AND value = 'true'", db.shown(CATEGORY, collection),
    ) { it.string(0) }.toSet()

    /** Fails before anything is put into a collection that this phone cannot encrypt for. */
    internal fun checkTarget(collection: String) {
        if (isLocked(collection) && !hasKey) throw noKey()
    }

    /** Something was just added or moved here. A large file is hidden now and encrypted later, so that nobody waits for it. */
    internal fun added(id: String) {
        val uid = db.shown(ITEM, id)
        val todo = db.first("SELECT todo FROM library_locked WHERE uid = ?", uid) { it.long(0).toInt() }
        if (todo != TO_SEAL || (content(db.fields(ITEM, uid))?.size ?: 0) > SOON_BYTES) return
        attempt(uid)
    }

    /** "Protect": it stays where it is, with its title. */
    fun protect(id: String) {
        val uid = db.shown(ITEM, id)
        val content = content(db.fields(ITEM, uid)) ?: return
        if (content.sealed || hides(uid)) return
        library.write { makeVault() }
        val kind = when (content.kind) {
            ShelfSync.KIND_IMAGE, ShelfSync.KIND_FILE -> "protected_file"
            ShelfSync.KIND_LINK -> "protected_link"
            else -> "protected_note"
        }
        if (!seal(uid, kind)) throw Explained(if (content.inFile || content.text == null) FILE_ELSEWHERE else CHANGED)
    }

    /** Needs the unlock. */
    fun unprotect(id: String) {
        val uid = db.shown(ITEM, id)
        if (content(db.fields(ITEM, uid))?.secret != null && !unseal(uid, null)) throw Explained(CHANGED)
    }

    /** Needs the unlock. Takes the item out of its locked collections in the same step: to [target], and back to where it was before. */
    fun moveOut(id: String, target: String) {
        val uid = db.shown(ITEM, id)
        val to = if (target == SharedLibrary.ALL_UID) target else db.shown(CATEGORY, target)
        if (!unseal(uid, to)) throw Explained(CHANGED)
    }

    /** Needs the unlock. Changes what is in the box. */
    fun edit(id: String, text: String? = null, title: String? = null) {
        val uid = db.shown(ITEM, id)
        repeat(3) {
            val fields = db.fields(ITEM, uid)
            val content = content(fields)?.takeIf { it.sealed } ?: throw Explained(CHANGED)
            var envelope = envelope(content, vaults.keys())
            if (title != null) envelope = envelope.copy(title = title.trim().ifEmpty { null })
            if (text != null) {
                if (envelope.isFile || envelope.text == null) throw Explained("This item can't be edited. Remove the lock first.")
                envelope = envelope.copy(text = text, formats = emptyMap())
            }
            if (envelope.encode().size > Envelope.MAX_BYTES) throw Explained("This text is too long.")
            val next = content.copy(formats = box(envelope))
            if (commit(uid, fields) { replaceContent(uid, it, next, emptyMap(), null) }) return
        }
        throw Explained(CHANGED)
    }

    // ==================== After the unlock ====================

    /** Everything in locked collections, also what is hidden already and not encrypted yet. */
    fun open(opened: OpenedBoxes): LockedList {
        val keys = vaults.keys()
        if (keys.isEmpty()) throw noKey()
        var unreadable = 0
        val items = db.query("SELECT uid FROM library_locked") { it.string(0) }.mapNotNull { uid ->
            val fields = db.fields(ITEM, uid)
            val content = content(fields) ?: return@mapNotNull null
            val collections = db.liveCollections(fields)
            val row = db.itemRow(uid, content, collections, false, fields)
            if (!content.sealed) return@mapNotNull row.copy(locked = true)
            val stamp = fields.getValue("content").t
            val envelope = opened.boxes[uid]?.takeIf { it.stamp == stamp }?.envelope ?: try {
                envelope(content, keys).also { opened.boxes[uid] = OpenedBoxes.Box(stamp, it) }
            } catch (_: Explained) {
                unreadable++
                return@mapNotNull null
            }
            shown(row, envelope)
        }
        return LockedList(items.sortedByDescending { it.created }, unreadable)
    }

    /** As it would look in the lists if it were not encrypted. */
    private fun shown(row: ShelfItem, envelope: Envelope): ShelfItem {
        val text = envelope.text
        val short = text?.takeIf { it.length <= PREVIEW_CHARS } ?: text?.take(PREVIEW_CHARS)
        return row.copy(
            kind = envelope.kind, text = short, title = envelope.link?.title,
            custom_title = envelope.title ?: row.custom_title,
            url = text?.trim()?.takeIf { envelope.kind == ShelfSync.KIND_LINK },
            color = text?.trim()?.takeIf { envelope.kind == ShelfSync.KIND_COLOR },
            name = envelope.name, mime = envelope.mime,
            size = envelope.size ?: text?.toByteArray()?.size?.toLong() ?: row.size,
            source = envelope.app ?: row.source,
            has_file = envelope.isFile || text == null || short !== text,
            has_thumb = envelope.thumb != null || envelope.kind == ShelfSync.KIND_IMAGE,
            has_rich = envelope.formats.isNotEmpty(), rich_html = envelope.formats["html"]?.let(::compactHtml),
            // That of the encrypted file would only mislead.
            sha256 = null, secret = null, locked = true,
        )
    }

    /** The small picture that came with the item, if it has one. */
    fun thumbnail(id: String, opened: OpenedBoxes? = null): ByteArray? {
        val uid = db.shown(ITEM, id)
        val envelope = opened?.boxes?.get(uid)?.envelope
            ?: content(db.fields(ITEM, uid))?.takeIf { it.sealed }?.let { envelope(it, vaults.keys()) }
        return envelope?.thumb?.let(::unbase64)
    }

    /** The encrypted file of an item, which has to be on this phone before its content can be read. */
    fun sealedFile(id: String): SealedFile? =
        content(fields(id))?.takeIf { it.sealed && it.text == null }?.let { SealedFile(it.sha256!!, it.size ?: 0) }

    /** Null when it is not encrypted. A long text is read from [sealedFile]. */
    fun read(id: String): OpenedItem? {
        val content = content(fields(id))?.takeIf { it.sealed } ?: return null
        val envelope = envelope(content, vaults.keys())
        val file = if (envelope.hasFile) SealedFile(content.sha256!!, content.size ?: 0) else null
        return OpenedItem(
            envelope.kind, if (envelope.isFile) null else text(envelope, content),
            envelope.formats["html"]?.let(::compactHtml), envelope.name, envelope.mime, envelope.size ?: 0, file.takeIf { envelope.isFile },
        )
    }

    /** Decrypts the file of an item into [to]. What was written before a failure must not be used. */
    fun readFile(id: String, to: OutputStream) {
        val content = content(fields(id))?.takeIf { it.sealed } ?: throw Explained(CHANGED)
        decrypt(envelope(content, vaults.keys()), content, to)
    }

    private fun envelope(content: LibraryContent, keys: List<VaultKey>): Envelope =
        Envelope.open(content.formats[LibraryContent.SEALED] ?: throw Explained(CANT_READ_ITEM), keys) ?: throw noKey()

    private fun text(envelope: Envelope, content: LibraryContent): String = envelope.text
        ?: ByteArrayOutputStream().also { decrypt(envelope, content, it) }.toString("UTF-8")

    private fun decrypt(envelope: Envelope, content: LibraryContent, to: OutputStream): Long {
        val key = FileKey.of(envelope.key ?: throw Explained(CANT_READ_FILE))
        val source = content.sha256?.let(::here) ?: throw Explained(FILE_ELSEWHERE)
        return source.inputStream().use { key.decrypt(it, to) }
    }

    private fun box(envelope: Envelope) = mapOf(LibraryContent.SEALED to envelope.seal(vaults.forSealing() ?: throw noKey()))

    // ==================== Encrypting and opening ====================

    /** A key that the system can no longer open is asked for again at the next sync. The old one stays until then. */
    fun checkKeys() {
        val lost = db.query("SELECT id FROM library_vaults") { it.string(0) }.any { vaults.key(it) == null }
        if (lost) db.run("INSERT OR REPLACE INTO sync_meta(key, value) VALUES ('$KEYS_MISSING', '1')")
    }

    /** Takes what was encrypted out of the free space of the search index and out of the log of the database. */
    fun tidy() {
        if (!db.exists("SELECT 1 FROM sync_meta WHERE key = '$TIDY'")) return
        db.run("INSERT INTO items_fts(items_fts) VALUES('optimize')")
        db.run("DELETE FROM sync_meta WHERE key = '$TIDY'")
        val busy = db.query("PRAGMA wal_checkpoint(TRUNCATE)") { it.long(0) }.firstOrNull() == 1L
        if (busy) db.run("INSERT OR REPLACE INTO sync_meta(key, value) VALUES ('$TIDY', '1')")
    }

    /**
     * Does for other devices what they have not done for [waitMs] after this one saw it: encrypts what is still readable
     * in a locked collection, and opens what is encrypted without being in one. Returns after how many milliseconds
     * there is more to do. What needs a file that is not on this phone waits for another device.
     */
    fun settle(waitMs: Long = WAIT_MS, only: Set<String>? = null): Long? {
        if (!hasKey) return null
        var next: Long? = null
        val rows = db.query("SELECT uid, since FROM library_locked WHERE todo != $SETTLED ORDER BY since") { it.string(0) to it.long(1) }
        for ((uid, since) in rows) {
            if (only != null && uid !in only) continue
            // A clock that was set back must not make anything wait longer.
            val due = minOf(since, now()) + waitMs - now()
            if (due > 0) next = minOf(next ?: due, due) else attempt(uid)
        }
        return next
    }

    /**
     * Files that [settle] needs and that are not on this phone, for items that wait for longer than [waitMs]. Usually another
     * device has them and does it.
     */
    fun waitingFor(waitMs: Long, only: Set<String>? = null): Map<String, SealedFile> {
        if (!hasKey) return emptyMap()
        return db.query("SELECT uid FROM library_locked WHERE todo != $SETTLED AND since <= ?", now() - waitMs) { it.string(0) }
            .filter { only == null || it in only }
            .mapNotNull { uid ->
                val content = content(db.fields(ITEM, uid))?.takeIf { it.text == null } ?: return@mapNotNull null
                content.sha256?.takeIf { here(it) == null }?.let { uid to SealedFile(it, content.size ?: 0) }
            }.toMap()
    }

    /** A problem with one item, such as a full or damaged storage, must not hold back the others. It is tried again. */
    private fun attempt(uid: String) {
        try { settleItem(uid) } catch (_: IOException) { }
    }

    private fun settleItem(uid: String): Boolean {
        val fields = db.fields(ITEM, uid)
        val content = content(fields) ?: return true
        val locked = db.inLocked(fields)
        return when {
            !content.sealed && locked -> seal(uid, null)
            content.sealed && content.secret != null && locked -> hideSecret(uid)
            content.sealed && content.secret == null && !locked -> unseal(uid, null)
            else -> true
        }
    }

    /** Runs [change] if nothing happened to the item since [seen] was read. */
    private fun commit(uid: String, seen: Fields, change: LibraryChange.(MutableMap<String, Field<String>>) -> Unit): Boolean = library.write {
        val current = db.fields(ITEM, uid)
        val same = current == seen && db.inLocked(current) == db.inLocked(seen)
        if (same) change(current)
        same
    }

    private fun here(sha256: String): File? =
        library.original(sha256)?.let { File(it.path) }?.takeIf(File::isFile) ?: files.cached(sha256)

    /** Where an item is besides its locked collections, to bring it back there. */
    private fun places(fields: Fields): List<String> =
        (if (db.inAll(fields)) listOf(SharedLibrary.ALL_UID) else emptyList()) + db.liveCollections(fields).filterNot(db::locked).sorted()

    private fun leavePlaces(fields: Fields): Map<String, String> =
        fields.filter { isMember(it.key) && it.value.v == "true" && (it.key == SharedLibrary.ALL_UID || !db.locked(it.key)) }.mapValues { "false" }

    private fun title(fields: Fields) = fields["title"]?.let { unquote(it.v) }

    private fun seal(uid: String, protect: String?): Boolean {
        val fields = db.fields(ITEM, uid)
        val content = content(fields)?.takeUnless { it.sealed } ?: return true
        val locked = db.inLocked(fields)
        if (deleted(fields) || withdrawn(fields) || !locked && protect == null) return true
        val isFile = content.kind == ShelfSync.KIND_IMAGE || content.kind == ShelfSync.KIND_FILE
        var source = content.sha256?.takeIf { content.text == null }?.let { here(it) ?: return false }
        var text = content.text
        if (!isFile && source != null && source.length() <= Envelope.MAX_BYTES) {
            val bytes = source.readBytes()
            if (sha256Hex(bytes) != content.sha256) return false
            text = String(bytes)
            source = null
        }
        var envelope = Envelope(
            kind = content.kind, text = text, name = if (isFile) content.name.orEmpty() else null, mime = content.mime.takeIf { isFile },
            thumb = source?.takeIf { isFile }?.let { files.thumbnail(it, content.mime, Envelope.MAX_THUMB) }
                ?.takeIf { it.size <= Envelope.MAX_THUMB }?.let(::base64),
            formats = content.formats, secret = protect,
        )
        if (locked) envelope = envelope.copy(title = title(fields), app = fields["app"]?.let { unquote(it.v) }, places = places(fields))
        if (envelope.encode().size > Envelope.MAX_BYTES) envelope = envelope.copy(formats = emptyMap())
        var long: ByteArray? = null
        if (envelope.encode().size > Envelope.MAX_BYTES) {
            long = envelope.text?.toByteArray()
            envelope = envelope.copy(text = null)
        }
        if (source == null && long == null) return finishSeal(uid, fields, envelope, locked, protect, null)
        val temporary = files.temporary()
        try {
            val key = FileKey.generate()
            val from = long?.let(::ByteArrayInputStream) ?: source!!.inputStream()
            val hashed = DigestInputStream(from, Digests.sha256())
            val made = hashed.use { input -> temporary.outputStream().buffered(FileKey.PIECE).use { key.encrypt(input, it) } }
            if (long == null && hexOf(hashed.messageDigest.digest()) != content.sha256) return false
            envelope = envelope.copy(key = key.toBase64(), size = made.plainSize.takeIf { isFile })
            val path = files.saveFile(made.file.sha256, temporary)
            return keepUnless(path) { finishSeal(uid, fields, envelope, locked, protect, path to made.file) }
        } finally {
            temporary.delete()
        }
    }

    /** A file that did not become a part of the library goes again. */
    private inline fun keepUnless(path: String, commit: () -> Boolean): Boolean {
        var kept = false
        try { kept = commit() } finally { if (!kept) files.delete(path) }
        return kept
    }

    private fun finishSeal(uid: String, seen: Fields, envelope: Envelope, locked: Boolean, protect: String?, file: Pair<String, StagedFile>?): Boolean {
        val content = LibraryContent(
            LibraryContent.LOCKED, text = if (file == null) "" else null, size = file?.second?.size, sha256 = file?.second?.sha256,
            secret = protect.takeUnless { locked }, formats = box(envelope),
        )
        return commit(uid, seen) { current ->
            file?.let { keepOriginal(uid, content, it.first) }
            replaceContent(uid, current, content, if (locked) mapOf("title" to "null") + leavePlaces(current) else emptyMap(), null)
        }
    }

    /** A protected item came into a locked collection: its title goes into the box too. The encrypted file stays as it is. */
    private fun hideSecret(uid: String): Boolean {
        val fields = db.fields(ITEM, uid)
        val content = content(fields)?.takeIf { it.sealed } ?: return true
        val envelope = envelope(content, vaults.keys())
        val next = envelope.copy(
            title = title(fields), app = fields["app"]?.let { unquote(it.v) }, places = places(fields),
            secret = envelope.secret ?: content.secret,
        )
        return commit(uid, fields) { current ->
            replaceContent(uid, current, content.copy(secret = null, formats = box(next)), mapOf("title" to "null") + leavePlaces(current), null)
        }
    }

    /**
     * Makes an encrypted item readable again, with [to] on the way out of its locked collections. What was protected before
     * it was locked is protected again. False if it changed meanwhile.
     */
    private fun unseal(uid: String, to: String?): Boolean {
        val fields = db.fields(ITEM, uid)
        val content = content(fields) ?: return true
        if (!content.sealed) {
            // It was only hidden and never encrypted.
            if (to != null) library.write { editItem(uid, null) { returning(it, emptyList(), to) } }
            return true
        }
        val envelope = envelope(content, vaults.keys())
        val inPlace = content.secret != null
        val values = { current: Fields ->
            if (inPlace) emptyMap() else returning(current, envelope.places, to) + ("title" to quote(envelope.title))
        }
        val app = envelope.app.takeUnless { inPlace }
        if (envelope.secret != null && !inPlace) {
            val again = content.copy(secret = envelope.secret, formats = box(envelope.copy(title = null, app = null, places = emptyList())))
            return commit(uid, fields) { replaceContent(uid, it, again, values(it), app) }
        }
        val formats = envelope.formats.filterKeys { it == "html" || it == "rtf" }
        if (!envelope.isFile) {
            val text = text(envelope, content)
            val plain = SharedLibrary.textContent(envelope.kind, text).copy(formats = formats)
            if (plain.text != null) return commit(uid, fields) { replaceContent(uid, it, plain, values(it), app) }
            db.savePreview(plain.sha256!!, text)
            return keepOriginal(uid, fields, plain, files.save(plain.sha256, text.toByteArray())) { replaceContent(uid, it, plain, values(it), app) }
        }
        val temporary = files.temporary()
        try {
            val out = Digests.Output(temporary.outputStream().buffered(FileKey.PIECE))
            out.use { decrypt(envelope, content, it) }
            val file = StagedFile(out.sha256(), out.size)
            val plain = SharedLibrary.fileContent(
                envelope.kind == ShelfSync.KIND_IMAGE, envelope.name.orEmpty(), envelope.mime ?: "application/octet-stream", file,
            ).copy(formats = formats)
            return keepOriginal(uid, fields, plain, files.saveFile(file.sha256, temporary)) { replaceContent(uid, it, plain, values(it), app) }
        } finally {
            temporary.delete()
        }
    }

    private fun keepOriginal(
        uid: String, seen: Fields, content: LibraryContent, path: String, change: LibraryChange.(MutableMap<String, Field<String>>) -> Unit,
    ): Boolean {
        // Another item can have the same file here already.
        if (library.original(content.sha256!!)?.path == path) return commit(uid, seen, change)
        return keepUnless(path) {
            commit(uid, seen) { current ->
                keepOriginal(uid, content, path)
                change(current)
            }
        }
    }

    /** Memberships after leaving. An item is always somewhere, or nobody would find it again. */
    private fun returning(fields: Fields, places: List<String>, to: String?): Map<String, String> {
        val values = HashMap<String, String>()
        if (to != null) for (place in db.liveCollections(fields)) if (db.locked(place)) values[place] = "false"
        for (place in places + listOfNotNull(to)) {
            val target = if (place == SharedLibrary.ALL_UID) place else db.canonical(CATEGORY, place)
            if (target == SharedLibrary.ALL_UID || db.shows(CATEGORY, target) && !db.locked(target)) values[target] = "true"
        }
        val somewhere = values.any { it.value == "true" } || db.liveCollections(fields).any { values[it] != "false" }
        if (!somewhere) values[SharedLibrary.ALL_UID] = "true"
        return values.filter { (place, value) -> fields[place]?.v != value }
    }

    companion object {
        const val WAIT_MS = 60_000L
        private const val SOON_BYTES = 16L * 1024 * 1024
        private const val PREVIEW_CHARS = 64 * 1024
        private const val CHANGED = "This item just changed. Try again."
    }
}

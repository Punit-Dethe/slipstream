package dev.cloudwind.core

import dev.cloudwind.core.CloudException.Reason
import java.io.ByteArrayOutputStream
import java.io.Closeable
import java.io.File
import java.io.FileOutputStream
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.net.URI
import java.util.zip.GZIPInputStream
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

/** Gives a token for Drive. [rejected] is one that no longer works. Throws [Reason.SIGN_IN] when only the user can help. */
fun interface DriveAccess { fun token(rejected: String?): String }

/** Keeps the addresses of unfinished uploads unreadable in the database: whoever has one can finish the upload. */
interface CloudSecrets {
    fun seal(text: String): String
    fun open(sealed: String): String?
}

data class DriveAccount(val id: String, val email: String) { override fun toString() = "DriveAccount" }

internal data class DriveObject(val id: String, val key: String, val size: Long, val sha256: String?, val modified: String?, val mime: String?)

/**
 * Google Drive as a store of named objects, with the names, properties and folder that the computers
 * use (docs/CLOUD.md). Every request takes about half a second, so none is made for something that is
 * already known. Files are streamed in both directions.
 */
class DriveStore(
    private val db: SqlDb,
    private val http: CloudHttp,
    private val access: DriveAccess,
    internal val secrets: CloudSecrets,
    private val sleep: (Long) -> Unit = Thread::sleep,
) : Closeable {
    @Volatile private var token: String? = null
    @Volatile private var closed = false
    @Volatile private var folder: String? = null
    private val ids = ArrayDeque<String>()
    private val opening = Any()
    fun onPublication(callback: (String) -> Unit) { published = callback }

    @Volatile internal var published: (String) -> Unit = {}

    /** Nothing is asked or answered any more, also by transfers that are under way. */
    override fun close() {
        closed = true
        http.close()
    }

    fun rest() = http.rest()

    // ==================== Requests ====================

    private fun bearer(rejected: String? = null): String = synchronized(access) {
        token?.takeIf { it != rejected } ?: access.token(rejected).also { token = it }
    }

    private fun check(stop: () -> Boolean) {
        if (closed || stop()) throw cloudError(Reason.STOPPED)
    }

    private fun pause(millis: Long, stop: () -> Boolean) {
        var left = millis
        while (left > 0) {
            check(stop)
            sleep(minOf(left, 250))
            left -= 250
        }
    }

    /**
     * One request, repeated when Google is busy unless [repeat] is off. [read] gets a reply with a
     * code of 2xx or in [also].
     */
    private fun <T> request(
        method: String, path: String, headers: List<Pair<String, String>> = emptyList(), length: Long = -1,
        body: ((OutputStream) -> Unit)? = null, also: Set<Int> = emptySet(), repeat: Boolean = true, authorized: Boolean = true,
        stop: () -> Boolean = NEVER, read: (CloudReply) -> T,
    ): T {
        var bearer = if (authorized) bearer() else null
        var renewed = false
        var attempt = 0
        while (true) {
            check(stop)
            val reply = try {
                http.exchange(method, path, headers + listOfNotNull(bearer?.let { "Authorization" to "Bearer $it" }), length, body)
            } catch (e: IOException) {
                check(stop)
                throw e
            }
            val wait = reply.use {
                check(NEVER)
                if (it.code in 200..299 || it.code in also) return read(it)
                if (it.code == 401 && bearer != null && !renewed) null else {
                    val (error, busy) = failure(it)
                    if (!busy || !repeat || attempt == 3) throw error
                    (it.header("Retry-After")?.toLongOrNull()?.times(1000) ?: (1000L shl attempt)).coerceIn(250, 30_000)
                }
            }
            if (wait == null) {
                bearer = bearer(bearer)
                renewed = true
            } else {
                pause(wait, stop)
                attempt++
            }
        }
    }

    /** With whether it is worth asking again. */
    private fun failure(reply: CloudReply): Pair<CloudException, Boolean> {
        val code = reply.code
        if (code == 401) return cloudError(Reason.SIGN_IN) to false
        if (code == 404) return cloudError(Reason.MISSING) to false
        var detail: String? = null
        if (code == 403) {
            val reasons = runCatching { json.decodeFromString(Failure.serializer(), text(reply)).error.errors.map { it.reason } }.getOrDefault(emptyList())
            if ("storageQuotaExceeded" in reasons) return cloudError(Reason.NO_SPACE) to false
            if ("insufficientPermissions" in reasons || reply.header("WWW-Authenticate")?.contains("insufficient_scope") == true) {
                return cloudError(Reason.SIGN_IN) to false
            }
            // Says whether Drive is busy or refuses this app, for example when its API is not turned on.
            detail = reasons.firstOrNull { it.isNotEmpty() }
        }
        return CloudException(Reason.UNAVAILABLE, code, detail = detail) to (code == 403 || code == 429 || code >= 500)
    }

    private fun text(reply: CloudReply): String {
        val body = if (reply.header("Content-Encoding")?.contains("gzip") == true) GZIPInputStream(reply.body) else reply.body
        val held = ByteArrayOutputStream()
        val buffer = ByteArray(16 * 1024)
        while (true) {
            val n = body.read(buffer)
            if (n < 0) return String(held.toByteArray(), Charsets.UTF_8)
            held.write(buffer, 0, n)
            if (held.size() > MAX_JSON) throw cloudError(Reason.INVALID)
        }
    }

    private inline fun <reified T> parse(reply: CloudReply): T = try {
        json.decodeFromString<T>(text(reply))
    } catch (e: IllegalArgumentException) {
        throw CloudException(Reason.INVALID, cause = e)
    }

    private inline fun <reified T> get(path: String, vararg query: Pair<String, String>, noinline stop: () -> Boolean = NEVER): T =
        request("GET", API + path + query(*query), ZIPPED, stop = stop) { parse<T>(it) }

    private fun query(vararg query: Pair<String, String>) =
        query.joinToString("&", "?") { (name, value) -> "$name=${ShelfSync.urlEncode(value)}" }

    private fun file(id: String, vararg query: Pair<String, String>): String {
        val plain = id.all { it in 'a'..'z' || it in 'A'..'Z' || it in '0'..'9' || it == '-' || it == '_' }
        if (id.length !in 1..256 || !plain) throw cloudError(Reason.INVALID)
        return API + "files/" + id + query(*query, ALL)
    }

    // ==================== What is there ====================

    fun account(): DriveAccount {
        val user = get<About>("about", "fields" to "user(emailAddress,permissionId)").user
        if (user == null || user.permissionId.isEmpty() || user.emailAddress.isEmpty()) throw cloudError(Reason.INVALID)
        return DriveAccount(user.permissionId, user.emailAddress)
    }

    /** Free bytes, or a very large number when the account has no limit. */
    internal fun available(): Long {
        val quota = get<About>("about", "fields" to "storageQuota(limit,usage)").storageQuota ?: throw cloudError(Reason.INVALID)
        val limit = quota.limit ?: return Long.MAX_VALUE
        return ((limit.toLongOrNull() ?: 0) - (quota.usage.toLongOrNull() ?: 0)).coerceAtLeast(0)
    }

    /** What Drive says about a file now; null when it is gone or in the bin. */
    internal fun metadata(id: String): DriveObject? = try {
        request("GET", file(id, "fields" to FIELDS), ZIPPED) { parse<Entry>(it) }.known()
    } catch (e: CloudException) {
        if (e.reason == Reason.MISSING) null else throw e
    }

    internal fun list(key: String? = null, stop: () -> Boolean = NEVER, deleting: Boolean = false, page: (List<DriveObject>) -> Unit) {
        val filter = (if (deleting) "" else "trashed = false and ") + "appProperties has { key='s' and value='$SPACE' }" +
            (key?.let { " and appProperties has { key='k' and value='${it.replace("\\", "\\\\").replace("'", "\\'")}' }" } ?: "")
        var next: String? = null
        do {
            val reply = get<Files>(
                "files", "q" to filter, "spaces" to "drive", "pageSize" to "200", ALL, "includeItemsFromAllDrives" to "true",
                "fields" to "nextPageToken,incompleteSearch,files($FIELDS${if (deleting) ",ownedByMe" else ""})",
                *listOfNotNull(next?.let { "pageToken" to it }).toTypedArray(), stop = stop,
            )
            if (reply.incompleteSearch || reply.nextPageToken != null && reply.nextPageToken == next) throw cloudError(Reason.INVALID)
            page(reply.files.mapNotNull { if (deleting && it.ownedByMe != true) null else it.known(includeTrash = deleting) })
            next = reply.nextPageToken
        } while (next != null)
    }

    internal fun startToken(): String =
        get<Changes>("changes/startPageToken", ALL).startPageToken ?: throw cloudError(Reason.INVALID)

    /** What has changed since [from], by file id; null stands for a file that is gone. Returns the next checkpoint. */
    internal fun changes(from: String, stop: () -> Boolean = NEVER, page: (Map<String, DriveObject?>) -> Unit): String {
        var token = from
        while (true) {
            val reply = get<Changes>(
                "changes", "pageToken" to token, "pageSize" to "200", "spaces" to "drive", "includeRemoved" to "true",
                "includeItemsFromAllDrives" to "true", ALL,
                "fields" to "nextPageToken,newStartPageToken,changes(fileId,removed,file($FIELDS))", stop = stop,
            )
            val found = LinkedHashMap<String, DriveObject?>()
            for (change in reply.changes) if (change.removed || change.file != null) {
                found[change.fileId] = change.file?.takeUnless { change.removed }?.known()
            }
            page(found)
            val next = reply.nextPageToken ?: return reply.newStartPageToken ?: throw cloudError(Reason.INVALID)
            if (next == token) throw cloudError(Reason.INVALID)
            token = next
        }
    }

    internal fun delete(id: String) = request("DELETE", file(id), also = setOf(404)) {}

    internal fun deleteBackupObject(id: String) {
        val entry = try {
            request("GET", file(id, "fields" to "$FIELDS,ownedByMe"), ZIPPED) { parse<Entry>(it) }
        } catch (e: CloudException) {
            if (e.reason == Reason.MISSING) return
            throw e
        }
        if (entry.ownedByMe == true && entry.known(includeTrash = true)?.let { isBackupObject(it.key, it.mime) } == true) delete(id)
    }

    // ==================== Uploading ====================

    private fun newId(): String = synchronized(ids) {
        if (ids.isEmpty()) {
            ids += get<Ids>("files/generateIds", "count" to "20", "space" to "drive").ids.distinct()
            if (ids.isEmpty()) throw cloudError(Reason.INVALID)
        }
        ids.removeLast()
    }

    /** The visible folder. It only keeps the user's Drive tidy: files are found by their properties. */
    private fun folder(): String = folder ?: synchronized(opening) {
        folder ?: run {
            val id = known(FOLDER) { it.mime == FOLDER_TYPE } ?: makeFolder()
            if (known(README) { true } == null) {
                val body = README_TEXT.toByteArray()
                remember(create(README, "Read me.txt", "text/plain", id, sha256Hex(body), body.size.toLong(), NEVER) { body.inputStream() })
                finished(README)
            }
            id.also { folder = it }
        }
    }

    /** From what was listed before, else from a search, because a listing can lag behind. */
    private fun known(key: String, fits: (DriveObject) -> Boolean): String? {
        db.query("SELECT id, mime FROM cloud_objects WHERE key = ? ORDER BY id", key) { DriveObject(it.string(0), key, 0, null, null, it.text(1)) }
            .firstOrNull(fits)?.let { return it.id }
        val found = ArrayList<DriveObject>()
        list(key) { found += it }
        found.forEach(::remember)
        return found.filter(fits).minOfOrNull { it.id }
    }

    private fun remember(file: DriveObject) {
        db.run(
            "INSERT OR REPLACE INTO cloud_objects(id, key, size, sha256, modified, mime) VALUES (?, ?, ?, ?, ?, ?)",
            file.id, file.key, file.size, file.sha256, file.modified, file.mime,
        )
    }

    private fun makeFolder(): String {
        val id = (upload(FOLDER) ?: renew(FOLDER, "")).id
        val body = buildJsonObject {
            put("id", id)
            put("name", "Slipstream")
            put("mimeType", FOLDER_TYPE)
            put("appProperties", properties(FOLDER))
        }.toString().toByteArray()
        val made = request(
            "POST", API + "files" + query(ALL, "fields" to FIELDS), ZIPPED + ("Content-Type" to "application/json"), body.size.toLong(),
            { it.write(body) }, also = setOf(409),
        ) { if (it.code == 409) null else parse<Entry>(it).known() } ?: metadata(id)
        finished(FOLDER)
        if (made?.key != FOLDER || made.mime != FOLDER_TYPE) throw cloudError(Reason.INVALID)
        remember(made)
        return made.id
    }

    private class Upload(val id: String, val sha256: String, val started: Boolean, val session: String?)

    private fun upload(key: String) = db.first("SELECT id, sha256, started, session FROM cloud_uploads WHERE key = ?", key) {
        Upload(it.string(0), it.string(1), it.long(2) == 1L, it.text(3))
    }

    /** The id is stored before it is used, so an upload whose reply was lost is found again. */
    private fun renew(key: String, sha256: String) = Upload(newId(), sha256, false, null).also {
        db.run("INSERT OR REPLACE INTO cloud_uploads(key, id, sha256) VALUES (?, ?, ?)", key, it.id, sha256)
    }

    /** The caller has recorded the finished object, or gives it up, so its reservation is no longer needed. */
    internal fun finished(key: String) { db.run("DELETE FROM cloud_uploads WHERE key = ?", key) }

    /** Stores a file under [key] and returns it once Drive has confirmed its checksum. */
    internal fun put(key: String, content: StagedFile, stop: () -> Boolean = NEVER, open: () -> InputStream): DriveObject {
        if (content.size < 0 || key.length >= 124) throw cloudError(Reason.INVALID)
        check(stop)
        val parent = folder()
        return try {
            create(key, key.substringAfterLast('/'), "application/octet-stream", parent, content.sha256, content.size, stop, open)
                .also { published(it.key) }
        } catch (e: CloudException) {
            if (e.reason == Reason.MISSING) {
                // The folder was deleted. It is looked for again next time.
                folder = null
                db.run("DELETE FROM cloud_objects WHERE id = ?", parent)
            }
            throw e
        }
    }

    private fun create(
        key: String, name: String, mime: String, parent: String, sha256: String, size: Long, stop: () -> Boolean, open: () -> InputStream,
    ): DriveObject {
        var upload = upload(key) ?: renew(key, sha256)
        val made = if (upload.started) metadata(upload.id) else null
        if (made?.fits(key, sha256, size) == true) return made
        if (made != null || upload.sha256 != sha256) upload = renew(key, sha256)
        val about = buildJsonObject {
            put("id", upload.id)
            put("name", name)
            put("mimeType", mime)
            put("appProperties", properties(key))
            put("parents", JsonArray(listOf(JsonPrimitive(parent))))
        }.toString().toByteArray()
        db.run("UPDATE cloud_uploads SET started = 1 WHERE key = ?", key)
        val sent = if (size <= SMALL_UPLOAD) multipart(about, mime, size, stop, open) else resumable(key, upload, about, mime, size, stop, open)
        val result = sent?.takeIf { it.sha256 != null } ?: metadata(upload.id)
        if (result?.fits(key, sha256, size) != true) {
            finished(key)
            throw cloudError(Reason.INVALID)
        }
        return result
    }

    private fun DriveObject.fits(key: String, sha256: String, size: Long) = this.key == key && this.sha256 == sha256 && this.size == size

    /** Null when Drive already has this file id. */
    private fun multipart(about: ByteArray, mime: String, size: Long, stop: () -> Boolean, open: () -> InputStream): DriveObject? {
        val boundary = "slipstream-${randomId()}"
        val head = "--$boundary\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n".toByteArray() + about +
            "\r\n--$boundary\r\nContent-Type: $mime\r\n\r\n".toByteArray()
        val tail = "\r\n--$boundary--\r\n".toByteArray()
        return request(
            "POST", UPLOAD + query("uploadType" to "multipart", ALL, "fields" to FIELDS),
            ZIPPED + ("Content-Type" to "multipart/related; boundary=$boundary"), head.size + size + tail.size,
            { out ->
                out.write(head)
                copy(open, 0, size, out, stop)
                out.write(tail)
            }, also = setOf(409), stop = stop,
        ) { if (it.code == 409) null else parse<Entry>(it).known() }
    }

    /** In pieces, so that a lost connection or a stopped app costs at most one of them. */
    private fun resumable(
        key: String, upload: Upload, about: ByteArray, mime: String, size: Long, stop: () -> Boolean, open: () -> InputStream,
    ): DriveObject? {
        var session = upload.session?.let(secrets::open)
        repeat(2) {
            var probe = session != null
            val path = session ?: request(
                "POST", UPLOAD + query("uploadType" to "resumable", ALL, "fields" to FIELDS),
                listOf("Content-Type" to "application/json", "X-Upload-Content-Type" to mime, "X-Upload-Content-Length" to size.toString()),
                about.size.toLong(), { it.write(about) }, also = setOf(409), stop = stop,
            ) { if (it.code == 409) null else location(it.header("Location")) } ?: return null
            if (session == null) db.run("UPDATE cloud_uploads SET session = ? WHERE key = ?", secrets.seal(path), key)
            var offset = 0L
            var stuck = 0
            while (true) {
                val from = offset
                val count = if (probe) 0 else minOf(CHUNK, size - from)
                var expired = false
                var made: DriveObject? = null
                try {
                    // The address itself is the permission. A code of 2xx ends the upload.
                    request(
                        "PUT", path, listOf("Content-Range" to if (probe) "bytes */$size" else "bytes $from-${from + count - 1}/$size"), count,
                        { copy(open, from, count, it, stop) }, also = setOf(308, 404, 410), repeat = false, authorized = false, stop = stop,
                    ) {
                        when (it.code) {
                            308 -> offset = received(it.header("Range"), size)
                            404, 410 -> expired = true
                            else -> made = parse<Entry>(it).known() ?: throw cloudError(Reason.INVALID)
                        }
                    }
                } catch (e: IOException) {
                    if (e is CloudException && e.reason != Reason.UNAVAILABLE || ++stuck == 4) throw e
                    pause(1000L * stuck, stop)
                    probe = true
                    continue
                }
                made?.let { return it }
                if (expired) break
                if (!probe) {
                    if (offset !in from..from + count) throw cloudError(Reason.INVALID)
                    if (offset > from) stuck = 0 else if (++stuck == 4) throw cloudError(Reason.UNAVAILABLE) else pause(1000L * stuck, stop)
                }
                probe = false
            }
            session = null
            db.run("UPDATE cloud_uploads SET session = NULL WHERE key = ?", key)
        }
        throw cloudError(Reason.UNAVAILABLE)
    }

    private fun received(range: String?, size: Long): Long {
        if (range == null) return 0
        val end = range.takeIf { it.startsWith("bytes=0-") }?.substring(8)?.toLongOrNull()
        if (end == null || end !in 0 until size - 1) throw cloudError(Reason.INVALID)
        return end + 1
    }

    /** Only an address at Google may get the file. */
    private fun location(address: String?): String {
        val uri = runCatching { URI(address!!) }.getOrNull()
        if (uri == null || uri.scheme != "https" || uri.host != GoogleHttp.HOST || uri.port !in listOf(-1, 443) ||
            uri.rawUserInfo != null || uri.rawFragment != null
        ) throw cloudError(Reason.INVALID)
        return uri.rawPath + (uri.rawQuery?.let { "?$it" } ?: "")
    }

    private fun copy(open: () -> InputStream, from: Long, count: Long, out: OutputStream, stop: () -> Boolean) {
        if (count == 0L) return
        open().use { input ->
            if (from > 0 && input.skip(from) != from) throw UploadInterrupted()
            val buffer = ByteArray(minOf(BUFFER, count).toInt())
            var left = count
            while (left > 0) {
                // Half a body cannot be answered, so this must end the connection rather than wait for a reply.
                val n = if (closed || stop()) -1 else input.read(buffer, 0, minOf(buffer.size.toLong(), left).toInt())
                if (n < 0) throw UploadInterrupted()
                out.write(buffer, 0, n)
                left -= n
            }
        }
    }

    // ==================== Downloading ====================

    /** Reads a small key object without writing its contents to disk. */
    internal fun readSmall(file: DriveObject, limit: Int, stop: () -> Boolean): ByteArray {
        if (file.size !in 1..limit.toLong()) throw cloudError(Reason.INVALID)
        return request("GET", file(file.id, "alt" to "media"), listOf("Accept-Encoding" to "identity"), stop = stop) { reply ->
            val bytes = ByteArray(file.size.toInt())
            val input = java.io.DataInputStream(reply.body)
            input.readFully(bytes)
            if (input.read() != -1 || file.sha256?.let { sha256Hex(bytes) != it } == true) throw cloudError(Reason.INVALID)
            bytes
        }
    }

    /** Continues [target] where it ends. The caller checks the checksum of the whole. */
    internal fun download(file: DriveObject, target: File, limit: Long, stop: () -> Boolean = NEVER, onBytes: (Long) -> Unit = {}) {
        if (file.size !in 0..limit) throw cloudError(Reason.INVALID)
        if (target.length() > file.size || file.size == 0L) target.writeBytes(ByteArray(0))
        var broken = 0
        while (target.length() < file.size) {
            val from = target.length()
            val to = minOf(from + RANGE, file.size) - 1
            val part = from != 0L || to + 1 != file.size
            try {
                request(
                    "GET", file(file.id, "alt" to "media"),
                    listOf("Accept-Encoding" to "identity") + listOfNotNull(if (part) "Range" to "bytes=$from-$to" else null), stop = stop,
                ) { reply ->
                    val asked = if (part) reply.code == 206 && reply.header("Content-Range") == "bytes $from-$to/${file.size}" else reply.code == 200
                    if (!asked) throw cloudError(Reason.INVALID)
                    FileOutputStream(target, true).use { out ->
                        var left = to - from + 1
                        val buffer = ByteArray(minOf(BUFFER, left).toInt())
                        while (left > 0) {
                            check(stop)
                            val n = reply.body.read(buffer, 0, minOf(buffer.size.toLong(), left).toInt())
                            if (n < 0) throw IOException("Drive closed the connection early")
                            out.write(buffer, 0, n)
                            left -= n
                            onBytes(to + 1 - left)
                        }
                    }
                }
                broken = 0
            } catch (e: IOException) {
                check(stop)
                if (e is CloudException) throw e
                // What has arrived is kept, so a weak connection still makes progress.
                if (target.length() > from) broken = 0 else if (++broken == 2) throw e
                pause(500, stop)
            }
        }
    }

    // ==================== Wire ====================

    @Serializable private data class Entry(
        val id: String = "", val appProperties: Map<String, String> = emptyMap(), val trashed: Boolean = false, val mimeType: String? = null,
        val size: String? = null, val modifiedTime: String? = null, val sha256Checksum: String? = null, val ownedByMe: Boolean? = null,
    ) {
        /** Null for what is not ours or was thrown away. */
        fun known(includeTrash: Boolean = false): DriveObject? {
            val key = appProperties["k"]?.takeIf { appProperties["s"] == SPACE && (includeTrash || !trashed) && id.isNotEmpty() } ?: return null
            return DriveObject(id, key, size?.toLongOrNull() ?: 0, sha256Checksum, modifiedTime, mimeType)
        }
    }
    @Serializable private data class Files(val files: List<Entry> = emptyList(), val nextPageToken: String? = null, val incompleteSearch: Boolean = false)
    @Serializable private data class Change(val fileId: String = "", val removed: Boolean = false, val file: Entry? = null)
    @Serializable private data class Changes(
        val changes: List<Change> = emptyList(), val nextPageToken: String? = null, val newStartPageToken: String? = null, val startPageToken: String? = null,
    )
    @Serializable private data class Ids(val ids: List<String> = emptyList())
    @Serializable private data class About(val user: User? = null, val storageQuota: Quota? = null)
    @Serializable private data class User(val emailAddress: String = "", val permissionId: String = "")
    @Serializable private data class Quota(val limit: String? = null, val usage: String = "0")
    @Serializable private data class Failure(val error: Details)
    @Serializable private data class Details(val errors: List<Cause> = emptyList())
    @Serializable private data class Cause(val reason: String = "")

    companion object {
        const val SCOPE = "https://www.googleapis.com/auth/drive.file"
        const val SMALL_UPLOAD = 5L * 1024 * 1024
        internal const val CHUNK = 4L * 1024 * 1024
        internal const val RANGE = 16L * 1024 * 1024
        internal val NEVER = { false }
        internal const val FOLDER = "@folder"
        internal const val README = "@readme"
        internal const val FOLDER_TYPE = "application/vnd.google-apps.folder"
        internal fun isBackupObject(key: String, mime: String?): Boolean =
            mime != FOLDER_TYPE && (key == README || key.startsWith("slipstream/v1/"))
        private const val BUFFER = 64L * 1024
        private const val MAX_JSON = 8 * 1024 * 1024
        private const val API = "/drive/v3/"
        private const val UPLOAD = "/upload/drive/v3/files"
        private const val SPACE = "slipstream-v1"
        private const val README_TEXT = "Slipstream stores cloud backups and sync data here. Please do not edit these files.\n"
        private const val FIELDS = "id,appProperties,trashed,mimeType,size,modifiedTime,sha256Checksum"
        private val ALL = "supportsAllDrives" to "true"
        private val ZIPPED = listOf("Accept-Encoding" to "gzip", "User-Agent" to "Slipstream (gzip)")
        private val json = Json { ignoreUnknownKeys = true; coerceInputValues = true }
        private fun properties(key: String) = buildJsonObject {
            put("s", SPACE)
            put("k", key)
        }
    }
}

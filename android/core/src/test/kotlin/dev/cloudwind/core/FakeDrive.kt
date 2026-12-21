package dev.cloudwind.core

import java.io.ByteArrayOutputStream
import java.io.File
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.net.URLDecoder
import java.util.Collections
import java.util.TreeMap
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonArray
import kotlinx.serialization.json.putJsonObject

/** Drive as far as Slipstream uses it, with its files on disk and its faults on request. */
class FakeDrive(private val root: File) {
    class Stored(val id: String, val key: String, val mime: String, val name: String, val parents: List<String>, val file: File) {
        var sha256: String? = null
        val size get() = file.length()
    }

    val objects = TreeMap<String, Stored>()
    private val events = ArrayList<Pair<String, Stored?>>()
    private val staged = HashMap<String, Pair<Stored, Long>>()
    private var number = 0
    /** Method and path of every request, without its query. */
    val requests: MutableList<String> = Collections.synchronizedList(ArrayList())
    var limit: Long? = null
    var usage = 0L
    /** Whether listings leave out state files, and changes stay unreported. */
    var lagging = false
    var revoked = false
    /** Called before a request is handled; may throw, or return a reply of its own. */
    var fault: (method: String, path: String, query: Map<String, String>, headers: Map<String, String>) -> Reply? = { _, _, _, _ -> null }
    /** Called after a request had its effect; throwing loses the reply. */
    var after: (method: String, path: String, key: String?) -> Unit = { _, _, _ -> }
    var largestChunk = 0L
    var largestRange = 0L

    val keys: List<String> get() = synchronized(this) { objects.values.map { it.key } }
    fun states(writer: String? = null) = synchronized(this) {
        objects.values.filter { it.key.startsWith(StateKey.PREFIX + writer.orEmpty()) }.sortedBy { it.key }
    }
    fun blob(sha256: String) = synchronized(this) { objects.values.firstOrNull { it.key == CloudWire.BLOB + sha256 } }
    fun count(method: String, part: String) = requests.count { it.startsWith("$method ") && part in it }

    fun seed(key: String, bytes: ByteArray, quietly: Boolean = false): Stored = synchronized(this) {
        val stored = fresh(nextId(), key, "application/octet-stream", key.substringAfterLast('/'), emptyList())
        stored.file.writeBytes(bytes)
        finish(stored, quietly)
        stored
    }

    fun remove(id: String) = synchronized(this) { objects.remove(id); events += id to null }

    fun records(state: Stored): List<LibraryItem> = read(state).mapNotNull { it.item }
    internal fun read(state: Stored): List<CloudRecord> =
        StateReader(state.file, StateKey.parse(state.key)!!).use { reader -> generateSequence { reader.next() }.toList() }

    private fun nextId() = "file-${number++}"
    private fun fresh(id: String, key: String, mime: String, name: String, parents: List<String>) =
        Stored(id, key, mime, name, parents, File(root, id).also { it.writeBytes(ByteArray(0)) })

    private fun finish(stored: Stored, quietly: Boolean = false) {
        stored.sha256 = Digests.of(stored.file).sha256
        objects[stored.id] = stored
        usage += stored.size
        if (!quietly) events += stored.id to stored
    }

    class Reply(override val code: Int, private val headers: Map<String, String>, override val body: InputStream) : CloudReply {
        constructor(code: Int, body: String = "{}", vararg headers: Pair<String, String>) : this(code, headers.toMap(), body.toByteArray().inputStream())
        override fun header(name: String) = headers.entries.firstOrNull { it.key.equals(name, ignoreCase = true) }?.value
        override fun close() = body.close()
    }

    fun connect() = object : CloudHttp {
        @Volatile private var closed = false
        override fun close() { closed = true }
        override fun exchange(method: String, path: String, headers: List<Pair<String, String>>, length: Long, body: ((OutputStream) -> Unit)?): CloudReply {
            if (closed) throw IOException("closed")
            val at = path.substringBefore('?')
            val query = path.substringAfter('?', "").split('&').filter { it.isNotEmpty() }
                .associate { part -> part.substringBefore('=') to URLDecoder.decode(part.substringAfter('='), "UTF-8") }
            requests += "$method $at"
            val sent = headers.toMap()
            fault(method, at, query, sent)?.let { return it }
            if (!at.startsWith("/upload/session/") && (revoked || sent["Authorization"] != "Bearer good")) return Reply(401)
            val key = arrayOfNulls<String>(1)
            val reply = when {
                method == "PUT" -> piece(at, sent, length, body!!)
                method == "POST" && at == "/upload/drive/v3/files" -> upload(query, length, body!!, key)
                else -> synchronized(this@FakeDrive) { simple(method, at, query, sent, body) }
            }
            after(method, at, key[0])
            return reply
        }
    }

    private fun written(length: Long, body: (OutputStream) -> Unit): ByteArray =
        ByteArrayOutputStream().also(body).toByteArray().also { check(it.size.toLong() == length) { "length" } }

    private fun entry(file: Stored) = buildJsonObject {
        put("id", file.id)
        putJsonObject("appProperties") { put("s", "slipstream-v1"); put("k", file.key) }
        put("trashed", false)
        put("mimeType", file.mime)
        put("size", file.size.toString())
        put("modifiedTime", "2026-12-21T00:00:00Z")
        put("sha256Checksum", file.sha256)
    }

    private fun about(json: String): Stored {
        val about = Json.parseToJsonElement(json).jsonObject
        fun text(name: String) = about.getValue(name).jsonPrimitive.content
        val properties = about.getValue("appProperties").jsonObject
        check(properties.getValue("s").jsonPrimitive.content == "slipstream-v1")
        val parents = about["parents"]?.let { list -> (list as kotlinx.serialization.json.JsonArray).map { it.jsonPrimitive.content } }.orEmpty()
        return fresh(text("id"), properties.getValue("k").jsonPrimitive.content, text("mimeType"), text("name"), parents)
    }

    /** Written straight to disk, as the files of one test do not fit into memory. */
    private fun upload(query: Map<String, String>, length: Long, body: (OutputStream) -> Unit, key: Array<String?>): Reply {
        if (query["uploadType"] == "resumable") {
            val stored = about(String(written(length, body)))
            return synchronized(this) {
                if (stored.id in objects) return Reply(409)
                staged[stored.id] = stored to -1
                Reply(200, "", "Location" to "https://www.googleapis.com/upload/session/${stored.id}?upload_id=secret")
            }
        }
        val bytes = written(length, body)
        val text = String(bytes, Charsets.ISO_8859_1)
        val first = text.indexOf("\r\n\r\n") + 4
        val stored = about(String(bytes, first, text.indexOf("\r\n--", first) - first))
        key[0] = stored.key
        val start = text.indexOf("\r\n\r\n", first) + 4
        return synchronized(this) {
            if (stored.id in objects) return Reply(409)
            stored.file.writeBytes(bytes.copyOfRange(start, text.lastIndexOf("\r\n--")))
            finish(stored)
            Reply(200, entry(stored).toString())
        }
    }

    private fun piece(at: String, headers: Map<String, String>, length: Long, body: (OutputStream) -> Unit): Reply {
        val stored = staged[at.substringAfterLast('/')]?.first ?: return Reply(404)
        val range = headers.getValue("Content-Range")
        val total = range.substringAfter('/').toLong()
        if (!range.startsWith("bytes */")) {
            largestChunk = maxOf(largestChunk, length)
            check(range.substringAfter(' ').substringBefore('-').toLong() == stored.size)
            java.io.FileOutputStream(stored.file, true).use(body)
        }
        if (stored.size == total) return synchronized(this) {
            if (stored.id !in objects) finish(stored)
            Reply(200, entry(stored).toString())
        }
        return if (stored.size == 0L) Reply(308) else Reply(308, "", "Range" to "bytes=0-${stored.size - 1}")
    }

    private fun simple(method: String, at: String, query: Map<String, String>, headers: Map<String, String>, body: ((OutputStream) -> Unit)?): Reply {
        val id = at.substringAfterLast('/')
        return when {
            at == "/drive/v3/about" -> Reply(200, buildJsonObject {
                putJsonObject("user") { put("emailAddress", "someone@example.invalid"); put("permissionId", "account") }
                putJsonObject("storageQuota") { limit?.let { put("limit", it.toString()) }; put("usage", usage.toString()) }
            }.toString())
            at == "/drive/v3/changes/startPageToken" -> Reply(200, "{\"startPageToken\":\"${if (lagging) 0 else events.size}\"}")
            at == "/drive/v3/changes" -> {
                val from = query.getValue("pageToken").toInt()
                val until = if (lagging) from else minOf(events.size, from + query.getValue("pageSize").toInt())
                Reply(200, buildJsonObject {
                    if (until < events.size && !lagging) put("nextPageToken", until.toString()) else put("newStartPageToken", until.toString())
                    putJsonArray("changes") {
                        for ((file, stored) in events.subList(from, until)) add(buildJsonObject {
                            put("fileId", file)
                            if (stored == null || file !in objects) put("removed", true) else put("file", entry(stored))
                        })
                    }
                }.toString())
            }
            at == "/drive/v3/files/generateIds" -> Reply(200, buildJsonObject {
                putJsonArray("ids") { repeat(query.getValue("count").toInt()) { add(JsonPrimitive(nextId())) } }
            }.toString())
            at == "/drive/v3/files" && method == "GET" -> {
                val filter = query.getValue("q")
                val wanted = Regex("key='k' and value='([^']*)'").find(filter)?.groupValues?.get(1)
                val all = objects.values.filter { (wanted == null || it.key == wanted) && !(lagging && it.key.startsWith(StateKey.PREFIX)) }
                val from = query["pageToken"]?.toInt() ?: 0
                val page = all.drop(from).take(query.getValue("pageSize").toInt())
                Reply(200, buildJsonObject {
                    putJsonArray("files") { page.forEach { add(entry(it)) } }
                    if (from + page.size < all.size) put("nextPageToken", (from + page.size).toString())
                }.toString())
            }
            at == "/drive/v3/files" -> {
                val stored = about(String(ByteArrayOutputStream().also(body!!).toByteArray()))
                if (stored.id in objects) Reply(409) else {
                    finish(stored)
                    Reply(200, entry(stored).toString())
                }
            }
            id !in objects -> Reply(404)
            method == "DELETE" -> {
                remove(id)
                Reply(204, "")
            }
            query["alt"] == "media" -> {
                val stored = objects.getValue(id)
                val range = headers["Range"]?.removePrefix("bytes=")?.split('-')?.map { it.toLong() }
                if (range == null) Reply(200, emptyMap(), stored.file.inputStream()) else {
                    val count = range[1] - range[0] + 1
                    largestRange = maxOf(largestRange, count)
                    val input = stored.file.inputStream().also { it.skip(range[0]) }
                    Reply(206, mapOf("Content-Range" to "bytes ${range[0]}-${range[1]}/${stored.size}"), object : InputStream() {
                        var left = count
                        override fun read() = throw UnsupportedOperationException()
                        override fun read(b: ByteArray, off: Int, len: Int): Int {
                            if (left == 0L) return -1
                            return input.read(b, off, minOf(len.toLong(), left).toInt()).also { left -= it }
                        }
                        override fun close() = input.close()
                    })
                }
            }
            else -> Reply(200, entry(objects.getValue(id)).toString())
        }
    }
}

object PlainSecrets : CloudSecrets {
    override fun seal(text: String) = text.reversed()
    override fun open(sealed: String) = sealed.reversed()
}

/** A phone with its collections, its files and its view of the cloud, which survives [restart]. */
class CloudPhone(number: Int, private val cloud: FakeDrive, root: File) : CloudFiles {
    val device = TestDevice(number)
    val library get() = device.library
    val dir = File(root, "phone-$number").apply { mkdirs() }
    val cache = HashMap<String, File>()
    var unmetered = true
    override var releases = true
    lateinit var drive: DriveStore
    lateinit var engine: CloudEngine
    init {
        device.files.root = dir
        restart()
    }

    fun restart(access: DriveAccess = DriveAccess { "good" }) {
        device.restart()
        drive = DriveStore(device.db, cloud.connect(), access, PlainSecrets, sleep = {})
        engine = CloudEngine(device.db, library, drive, this, File(dir, "cloud"), device.id, { device.time })
        engine.open("account")
    }

    fun sync() = engine.sync()
    fun files() = engine.sendFiles({ unmetered })
    val writer get() = device.db.query("SELECT writer FROM cloud_state") { it.string(0) }.single()

    /** A file the user adds on this phone, of which it then has the only copy. */
    fun add(collection: String, name: String, bytes: ByteArray, mime: String = "application/pdf"): StagedFile {
        val file = File(dir, name).apply { writeBytes(bytes) }
        return Digests.of(file).also { library.addFile(collection, mime.startsWith("image/"), name, mime, file.path, it, "Phone") }
    }

    override fun here() = cache + library.originals().associate { it.sha256 to File(it.path) }.filterValues { it.isFile }
    override fun thumbnail(file: File, mime: String?, limit: Int): ByteArray? = "small ${file.length()}".toByteArray()
    override fun confirmed(sha256: String) {
        library.original(sha256)?.let { cache[sha256] = File(it.path) }
        library.confirmed(sha256)
    }
}

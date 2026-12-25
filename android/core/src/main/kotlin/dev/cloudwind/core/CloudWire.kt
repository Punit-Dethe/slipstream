package dev.cloudwind.core

import java.io.BufferedInputStream
import java.io.ByteArrayOutputStream
import java.io.Closeable
import java.io.File
import java.io.IOException
import java.io.InputStream
import java.util.zip.CRC32
import java.util.zip.Deflater
import java.util.zip.GZIPOutputStream
import java.util.zip.Inflater
import java.util.zip.ZipException
import kotlinx.serialization.EncodeDefault
import kotlinx.serialization.ExperimentalSerializationApi
import kotlinx.serialization.Serializable

/** What can go wrong with the cloud, as far as it makes a difference to what happens next. */
/** [status] is the HTTP status, or the Play services status for [Reason.SIGN_IN_FAILED]. [detail] is the reason Drive gave for a 403. */
class CloudException(val reason: Reason, val status: Int = 0, message: String? = null, cause: Throwable? = null, val detail: String? = null) :
    IOException(message ?: "Cloud: $reason${if (status != 0) " ($status)" else ""}", cause) {
    enum class Reason {
        /** The access was revoked or has expired; only the user can change that. */
        SIGN_IN,
        /** The box that allows access to Drive was left empty. */
        PERMISSION,
        /** Google does not know this build of the app. */
        NOT_REGISTERED,
        /** Play services could not sign in for another reason; trying again may work. */
        SIGN_IN_FAILED,
        NO_SPACE, MISSING, INVALID, UNAVAILABLE,
        /** Stopped here, on purpose. */
        STOPPED,
    }
}

internal fun cloudError(reason: CloudException.Reason, message: String? = null) = CloudException(reason, message = message)

/** One entry of a state file (docs/CLOUD.md, "Storage layout"). */
@Serializable internal data class CloudRecord(val collection: LibraryCollection? = null, val item: LibraryItem? = null) {
    val kind: Int get() = if (collection != null) CATEGORY else ITEM
    val uid: String get() = collection?.uid ?: item!!.uid
    val aliases: List<String> get() = collection?.aliases ?: item!!.aliases
    val bucket: Int get() = if (collection != null) CloudWire.COLLECTIONS else CloudWire.bucket(uid)
    fun encode() = libraryJson.encodeToString(serializer(), this)

    /** Matching hints can differ between devices that agree on everything else. */
    fun fingerprint(): String = sha256Hex(
        CloudRecord(collection?.copy(keys = emptyList(), sources = emptyMap()), item?.copy(keys = emptyList())).sorted().encode().toByteArray(),
    )

    fun sorted() = CloudRecord(
        collection?.run { copy(sources = sources.toSortedMap(), vault = vault.toSortedMap()) },
        item?.run {
            copy(
                memberships = memberships.toSortedMap(),
                content = content?.let { Field(it.v.copy(formats = it.v.formats.toSortedMap(), preview = null), it.t) },
            )
        },
    )

    fun valid() = if (collection != null) {
        item == null && LibraryRules.valid(collection) && (collection.order?.v ?: 0) in 0..0xffff_ffffL
    } else item != null && LibraryRules.valid(item, cloud = true) && (item.created ?: 0) >= 0
}

/** Name of a state file. [write] is new for each version, so readers can tell them apart. */
internal data class StateKey(val writer: String, val bucket: Int, val write: String = randomId()) {
    val path: String
        get() = "$PREFIX$writer/${if (bucket == CloudWire.COLLECTIONS) "collections" else "items-" + bucket.toString(16).padStart(2, '0')}/$write$SUFFIX"

    companion object {
        const val PREFIX = "slipstream/v1/state/"
        private const val SUFFIX = ".json.gz"

        fun parse(path: String): StateKey? {
            if (!path.startsWith(PREFIX) || !path.endsWith(SUFFIX)) return null
            val parts = path.substring(PREFIX.length, path.length - SUFFIX.length).split('/')
            if (parts.size != 3 || !isHex(parts[0], 32) || !isHex(parts[2], 32)) return null
            val bucket = if (parts[1] == "collections") CloudWire.COLLECTIONS else {
                val shard = parts[1].removePrefix("items-")
                if (shard == parts[1] || !isHex(shard, 2)) return null
                shard.toInt(16).takeIf { it < CloudWire.COLLECTIONS } ?: return null
            }
            return StateKey(parts[0], bucket, parts[2])
        }
    }
}

internal object CloudWire {
    const val COLLECTIONS = 64
    const val BLOB = "slipstream/v1/blob/"
    const val THUMB = "slipstream/v1/thumb/"
    const val DEVICE = "slipstream/v1/device/"
    const val STATE_LIMIT = 256L * 1024 * 1024
    const val LINE_LIMIT = 8 * 1024 * 1024
    const val HEADER_LIMIT = 4096

    fun bucket(uid: String) = Digests.sha256().digest(uid.toByteArray())[0].toInt() and 63

    @OptIn(ExperimentalSerializationApi::class)
    @Serializable internal data class Header(
        @EncodeDefault val v: Int = 1, val writer: String, val write: String, val device: String, @EncodeDefault val enc: String? = null,
    )

    /** Writes records in ascending order of their uid. Returns the checksum and size of the file. */
    fun write(target: File, key: StateKey, device: String, records: Sequence<CloudRecord>): StagedFile {
        val hashed = Digests.Output(target.outputStream().buffered(64 * 1024))
        val gzip = object : GZIPOutputStream(hashed, 32 * 1024) { init { def.setLevel(Deflater.BEST_SPEED) } }
        gzip.use { out ->
            var total = 0L
            fun line(text: String, limit: Int) {
                val bytes = text.toByteArray()
                total += bytes.size + 1
                if (bytes.size >= limit || total > STATE_LIMIT) throw cloudError(CloudException.Reason.INVALID)
                out.write(bytes)
                out.write('\n'.code)
            }
            line(libraryJson.encodeToString(Header.serializer(), Header(writer = key.writer, write = key.write, device = device)), HEADER_LIMIT)
            var previous = ""
            for (record in records) {
                if (record.bucket != key.bucket || record.uid <= previous || !record.valid()) throw cloudError(CloudException.Reason.INVALID)
                line(record.encode(), LINE_LIMIT)
                previous = record.uid
            }
        }
        return StagedFile(hashed.sha256(), hashed.size)
    }
}

/**
 * Reads a state file record by record. Anything that is not exactly as agreed makes the whole file
 * unreadable ([CloudException.Reason.INVALID]), which callers find out by reading to the end.
 */
internal class StateReader(file: File, private val key: StateKey) : Closeable {
    private val input = GzipMember(file.inputStream().buffered(32 * 1024))
    private val buffer = ByteArray(32 * 1024)
    private var at = 0
    private var end = 0
    private var total = 0L
    private var previous = ""

    init {
        try {
            val header = decode { libraryJson.decodeFromString(CloudWire.Header.serializer(), line(CloudWire.HEADER_LIMIT) ?: bad()) }
            if (header.v != 1 || header.enc != null || header.writer != key.writer || header.write != key.write) bad()
        } catch (e: Throwable) {
            input.close()
            throw e
        }
    }

    fun next(): CloudRecord? {
        val line = line(CloudWire.LINE_LIMIT) ?: return null
        val record = decode { libraryJson.decodeFromString(CloudRecord.serializer(), line) }
        if ((record.collection == null) == (record.item == null) || record.bucket != key.bucket || record.uid <= previous || !record.valid()) bad()
        previous = record.uid
        return record
    }

    private fun line(limit: Int): String? {
        var held: ByteArrayOutputStream? = null
        while (true) {
            if (at == end) {
                end = try { input.read(buffer) } catch (e: ZipException) { bad(e) }.coerceAtLeast(0)
                at = 0
                if (end == 0) return if (held == null) null else bad()
                total += end
                if (total > CloudWire.STATE_LIMIT) bad()
            }
            var stop = at
            while (stop < end && buffer[stop] != '\n'.code.toByte()) stop++
            if ((held?.size() ?: 0) + stop - at >= limit) bad()
            if (stop < end) {
                val text = if (held == null) String(buffer, at, stop - at) else {
                    held.write(buffer, at, stop - at)
                    String(held.toByteArray(), Charsets.UTF_8)
                }
                at = stop + 1
                return text
            }
            held = (held ?: ByteArrayOutputStream(64 * 1024)).also { it.write(buffer, at, stop - at) }
            at = end
        }
    }

    private inline fun <T> decode(read: () -> T): T = try { read() } catch (e: IllegalArgumentException) { bad(e) }
    private fun bad(cause: Throwable? = null): Nothing = throw CloudException(CloudException.Reason.INVALID, cause = cause)
    override fun close() = input.close()
}

/** One gzip member and nothing after it; the class of the JDK accepts more and ignores the rest. */
private class GzipMember(private val input: BufferedInputStream) : InputStream() {
    private val inflater = Inflater(true)
    private val crc = CRC32()
    private val packed = ByteArray(16 * 1024)
    private var held = 0
    private var done = false

    init {
        try {
            val head = ByteArray(10) { byte().toByte() }
            if (head[0] != 0x1f.toByte() || head[1] != 0x8b.toByte() || head[2] != 8.toByte()) throw ZipException("not gzip")
            val flags = head[3].toInt()
            if (flags and 4 != 0) repeat(byte() or (byte() shl 8)) { byte() }
            for (text in listOf(8, 16)) if (flags and text != 0) while (byte() != 0) Unit
            if (flags and 2 != 0) repeat(2) { byte() }
        } catch (e: IOException) {
            close()
            throw if (e is ZipException) CloudException(CloudException.Reason.INVALID, cause = e) else e
        }
    }

    private fun byte(): Int = input.read().also { if (it < 0) throw ZipException("truncated") }

    override fun read(): Int = ByteArray(1).let { if (read(it, 0, 1) < 0) -1 else it[0].toInt() and 0xff }

    override fun read(b: ByteArray, off: Int, len: Int): Int {
        if (done) return -1
        while (true) {
            val n = try { inflater.inflate(b, off, len) } catch (e: java.util.zip.DataFormatException) { throw ZipException(e.message) }
            if (n > 0) {
                crc.update(b, off, n)
                return n
            }
            if (inflater.finished()) {
                trailer()
                done = true
                return -1
            }
            if (inflater.needsDictionary()) throw ZipException("dictionary")
            held = input.read(packed)
            if (held < 0) throw ZipException("truncated")
            inflater.setInput(packed, 0, held)
        }
    }

    private fun trailer() {
        var at = held - inflater.remaining
        fun next() = if (at < held) packed[at++].toInt() and 0xff else byte()
        fun number() = (0 until 4).sumOf { next().toLong() shl (8 * it) }
        if (number() != crc.value || number() != inflater.bytesWritten and 0xffff_ffffL) throw ZipException("damaged")
        if (at < held || input.read() >= 0) throw ZipException("more data")
    }

    override fun close() {
        inflater.end()
        input.close()
    }
}

/** Checksums while reading and writing, so nothing has to be read twice or held in memory. */
internal object Digests {
    fun sha256(): java.security.MessageDigest = java.security.MessageDigest.getInstance("SHA-256")

    class Output(private val out: java.io.OutputStream) : java.io.OutputStream() {
        private val digest = Digests.sha256()
        var size = 0L
            private set
        private var hash: String? = null
        fun sha256(): String = hash ?: hexOf(digest.digest()).also { hash = it }
        override fun write(b: Int) = write(byteArrayOf(b.toByte()))
        override fun write(b: ByteArray, off: Int, len: Int) {
            digest.update(b, off, len)
            size += len
            out.write(b, off, len)
        }
        override fun flush() = out.flush()
        override fun close() = out.close()
    }

    fun of(file: File): StagedFile = file.inputStream().use(Crypto::hash).let { (sha256, size) -> StagedFile(sha256, size) }
}

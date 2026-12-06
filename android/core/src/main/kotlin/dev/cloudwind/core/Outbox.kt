package dev.cloudwind.core

import java.io.IOException
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.jsonObject

/**
 * One thing the PC's shelf queued for this phone (`GET /lan/v1/outbox`). Files are fetched separately by id;
 * text and links arrive inline in [text].
 */
@Serializable
data class OutboxItem(
    val id: String,
    val kind: String,
    val name: String? = null,
    val size: Long = 0,
    val mime: String? = null,
    val text: String? = null,
    val created: Long = 0,
    val sha256: String? = null,
    val batch_id: String? = null,
    val batch_total: Int? = null,
    val batch_bytes: Long? = null,
)

/** The PC runs an agent that predates the outbox (the endpoint answered 404). */
class OutboxUnsupported : IOException("this PC can't send to the phone yet")

/** Result of fetching one outbox file. */
sealed interface OutboxFetch {
    /** Every byte is in the sink; [total] is the full length written (including any resumed part). */
    data class Done(val total: Long, val sha256: String? = null) : OutboxFetch

    /** The PC no longer has it (cancelled or expired): drop it locally and don't ack. */
    data object Gone : OutboxFetch

    /** The PC refused our resume offset (HTTP 416): throw the partial away and start over. */
    data object RangeRejected : OutboxFetch
}

/** Pure protocol helpers for the PC → phone outbox, kept separate from the HTTP plumbing so they're unit-tested. */
object Outbox {
    const val FILE = "file"
    const val TEXT = "text"
    const val LINK = "link"
    val KINDS = setOf(FILE, TEXT, LINK)
    const val MAX_WAIT_SECS = 25
    /** The PC lists at most this many items per response (oldest first). */
    const val MAX_LISTED = 100

    private val ID = Regex("^[0-9a-fA-F]{32}$")
    private val SHA256 = Regex("^[0-9a-fA-F]{64}$")
    private val json = Json { ignoreUnknownKeys = true }

    fun isValidId(id: String) = ID.matches(id)

    /** Extracts a normalized lowercase 64-hex SHA-256 digest (stripping optional ETag quotes), or null. */
    fun normalizeSha256(raw: String?): String? {
        val clean = raw?.trim()?.removePrefix("W/")?.trim()?.trim('"') ?: return null
        return if (SHA256.matches(clean)) clean.lowercase() else null
    }

    /** Formats a strong quoted ETag suitable for HTTP `If-Range`, or null if absent/weak/invalid. */
    fun formatIfRangeEtag(raw: String?): String? {
        val trimmed = raw?.trim()?.takeIf { it.isNotEmpty() } ?: return null
        if (trimmed.startsWith("W/", ignoreCase = true) || trimmed.any { it == '\r' || it == '\n' }) return null
        normalizeSha256(trimmed)?.let { return "\"$it\"" }
        val inner = trimmed.trim('"').trim()
        if (inner.isEmpty() || inner.contains('"')) return null
        return "\"$inner\""
    }

    /** Compares two ETags or SHA-256 digests. Returns true when either side is absent (legacy PC) or they match. */
    fun etagsMatch(expected: String?, actual: String?): Boolean {
        val e = expected?.trim()?.takeIf { it.isNotEmpty() } ?: return true
        val a = actual?.trim()?.takeIf { it.isNotEmpty() } ?: return true
        val eSha = normalizeSha256(e)
        val aSha = normalizeSha256(a)
        if (eSha != null && aSha != null) return eSha == aSha
        return e.removePrefix("W/").trim().trim('"') == a.removePrefix("W/").trim().trim('"')
    }

    fun clampWait(secs: Int) = secs.coerceIn(0, MAX_WAIT_SECS)

    /**
     * Parse a listing. Each item is decoded on its own so one odd entry can't hide the rest; items with an
     * unknown `kind`, a malformed id or a negative size are dropped (and therefore never acked). Text and link
     * items must carry their text inline.
     */
    fun parse(body: String): List<OutboxItem> {
        val root = json.parseToJsonElement(body) as? JsonObject ?: throw IOException("outbox reply is not an object")
        val items = root["items"] as? JsonArray ?: return emptyList()
        return items.mapNotNull { el ->
            val item = try {
                json.decodeFromJsonElement(OutboxItem.serializer(), el.jsonObject)
            } catch (e: Exception) {
                return@mapNotNull null
            }
            item.takeIf {
                it.kind in KINDS && isValidId(it.id) && it.size >= 0 && (it.kind == FILE || it.text != null)
            }?.copy(sha256 = normalizeSha256(item.sha256))
        }
    }

    /** `Range` header for resuming at [offset], or null to fetch the whole file. */
    fun rangeHeader(offset: Long): String? = if (offset > 0) "bytes=$offset-" else null

    /** First byte of a `Content-Range: bytes N-M/T` reply, or null if it isn't one. */
    fun contentRangeStart(header: String?): Long? =
        header?.trim()?.let { Regex("^bytes\\s+(\\d+)-\\d+/(\\d+|\\*)$", RegexOption.IGNORE_CASE).find(it) }
            ?.groupValues?.get(1)?.toLongOrNull()

    /** Total length `T` of a `Content-Range: bytes N-M/T` reply, or null if `*` or absent. */
    fun contentRangeTotal(header: String?): Long? =
        header?.trim()?.let { Regex("^bytes\\s+\\d+-\\d+/(\\d+)$", RegexOption.IGNORE_CASE).find(it) }
            ?.groupValues?.get(1)?.toLongOrNull()
}

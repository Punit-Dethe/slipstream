package dev.cloudwind.core

import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.net.URI
import java.net.URLEncoder
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.intOrNull
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.put

/** One shared shelf category mirrored from the PC. Times are Unix milliseconds. */
@Serializable
data class ShelfCategory(
    val id: String,
    val name: String,
    val color: String? = null,
    val order: Int = 0,
    val updated: Long = 0,
    val exclude_from_all: Boolean = false,
    /** "Sync with your devices" on this phone. Not on the wire. */
    @kotlinx.serialization.Transient val shared: Boolean = true,
    /** "Back up to Google Drive". Not on the wire of the older connection. */
    @kotlinx.serialization.Transient val cloud: Boolean = true,
    /** Its items are encrypted and only shown after an unlock. */
    @kotlinx.serialization.Transient val locked: Boolean = false,
) {
    /** True for built-in collections like Grain that stay out of "All Clips" and Type views. */
    val isExcludedFromAll: Boolean
        get() = exclude_from_all || name.trim().equals("Grain", ignoreCase = true)
}

/** One clip/item inside one or more shared shelf categories. Times are Unix milliseconds. */
@Serializable
data class ShelfItem(
    val id: String,
    val category: String,
    val kind: String,
    val text: String? = null,
    val title: String? = null,
    val custom_title: String? = null,
    val url: String? = null,
    val color: String? = null,
    val name: String? = null,
    val mime: String? = null,
    val size: Long = 0,
    val favorite: Boolean = false,
    val source: String? = null,
    val created: Long = 0,
    val updated: Long = 0,
    val has_file: Boolean = false,
    val has_thumb: Boolean = false,
    val image_kind: String? = null,
    val has_rich: Boolean = false,
    val rich_html: String? = null,
    val sha256: String? = null,
    val categories: List<String>? = null,
    /** Whether this item is in the built-in All folder (not on the older single-PC wire). */
    @kotlinx.serialization.Transient val inAll: Boolean = false,
    /** Kind of secret of an item that is protected by itself. Nothing else tells what is in it. */
    @kotlinx.serialization.Transient val secret: String? = null,
    /** From an opened locked collection: this object holds what was encrypted. */
    @kotlinx.serialization.Transient val locked: Boolean = false,
) {
    /**
     * All user collection ids this item belongs to, deduplicated in order.
     * Uses [categories] when present and non-empty; falls back to [category] for older PCs.
     */
    val effectiveCategories: List<String>
        get() {
            val multi = categories?.map { it.trim() }?.filter { it.isNotEmpty() && it != SharedLibrary.ALL_UID }?.distinct().orEmpty()
            if (multi.isNotEmpty()) return multi
            val primary = category.trim()
            return if (primary.isNotEmpty() && primary != SharedLibrary.ALL_UID) listOf(primary) else emptyList()
        }

    /** Total number of folders (All + user collections) this item belongs to. */
    val placesCount: Int get() = effectiveCategories.size + if (inAll) 1 else 0

    fun isInCategory(categoryId: String): Boolean = categoryId in effectiveCategories
}

@Serializable
data class ShelfDeleted(
    val categories: List<String> = emptyList(),
    val items: List<String> = emptyList(),
)

/** Response from `GET /lan/v1/shelf/changes`. */
@Serializable
data class ShelfChanges(
    val v: Int = 1,
    val cursor: String = "",
    val full: Boolean = false,
    val more: Boolean = false,
    val categories: List<ShelfCategory> = emptyList(),
    val items: List<ShelfItem> = emptyList(),
    val deleted: ShelfDeleted = ShelfDeleted(),
)

/** The PC runs an older version without shelf sync (`GET /lan/v1/shelf/changes` returned 404). */
class ShelfSyncUnsupported : IOException("this PC doesn't support shelf sync yet")

/** Target category does not exist on the PC (HTTP 404). */
class ShelfCategoryNotFound(message: String = "category not found") : IOException(message)

/** Target category is private on the PC (HTTP 403). */
class ShelfCategoryPrivate(message: String = "category is private") : IOException(message)

/** Target item is gone or became private on the PC (HTTP 404). */
class ShelfItemGone(message: String = "item is gone") : IOException(message)

/**
 * Permanent rejection from the PC (HTTP 400, 411, 413, 422): retrying the exact same payload
 * will never succeed, so callers must quarantine/surface it instead of blocking the FIFO queue.
 */
class ShelfOpPermanentError(
    val status: Int,
    val code: String? = null,
    message: String = "PC rejected request (HTTP $status${code?.let { ": $it" } ?: ""})",
) : IOException(message)

/** Transient server/rate-limit failure from the PC (HTTP 408, 429, 5xx) that should retry with backoff. */
class ShelfOpTransientError(
    val status: Int,
    message: String = "PC temporarily failed (HTTP $status)",
) : IOException(message)

/** Result of fetching a full clip file (`GET /lan/v1/shelf/items/{id}/file`). */
sealed interface ShelfFileFetch {
    data class Done(val total: Long, val sha256: String? = null) : ShelfFileFetch
    data object Gone : ShelfFileFetch
    data object RangeRejected : ShelfFileFetch
}

/** Result of fetching a clip thumbnail (`GET /lan/v1/shelf/items/{id}/thumb`). */
sealed interface ShelfThumbFetch {
    data class Found(val bytes: ByteArray, val contentType: String?) : ShelfThumbFetch
    data object NotFound : ShelfThumbFetch
}

/** Pure protocol helpers for Sync Contract v1 (shelf shared categories & items). */
object ShelfSync {
    const val HEADER_DEVICE_NAME = "X-Cloudwind-Device-Name"

    const val KIND_TEXT = "text"
    const val KIND_LINK = "link"
    const val KIND_IMAGE = "image"
    const val KIND_FILE = "file"
    const val KIND_COLOR = "color"
    const val KIND_CODE = "code"

    val KINDS = setOf(KIND_TEXT, KIND_LINK, KIND_IMAGE, KIND_FILE, KIND_COLOR, KIND_CODE)
    const val MAX_WAIT_SECS = 25
    internal const val BUF = 256 * 1024

    internal val json = Json {
        ignoreUnknownKeys = true
        isLenient = false
        explicitNulls = false
    }

    fun clampWait(secs: Int): Int = secs.coerceIn(0, MAX_WAIT_SECS)

    /** URL-encodes the phone's display name for `X-Cloudwind-Device-Name`, using `%20` for spaces. */
    fun encodeDeviceName(name: String): String {
        val clean = name.trim().take(80)
        if (clean.isEmpty()) return ""
        return URLEncoder.encode(clean, "UTF-8").replace("+", "%20")
    }

    internal fun urlEncode(value: String): String =
        URLEncoder.encode(value, "UTF-8").replace("+", "%20")

    internal fun parseErrorCode(body: String): String? = try {
        val obj = json.parseToJsonElement(body) as? JsonObject
        (obj?.get("error") as? JsonPrimitive)?.takeIf { it.isString }?.content?.takeIf { it.isNotBlank() }
    } catch (_: Exception) {
        null
    }

    /**
     * Parses a `/lan/v1/shelf/changes` JSON response. Unknown fields at any level are ignored, and
     * malformed individual category/item entries are skipped rather than failing the whole sync pass.
     */
    fun parseChanges(body: String): ShelfChanges {
        val root = json.parseToJsonElement(body) as? JsonObject
            ?: throw IOException("shelf changes reply is not a JSON object")
        val v = (root["v"] as? JsonPrimitive)?.intOrNull ?: 1
        val cursor = (root["cursor"] as? JsonPrimitive)?.takeIf { it.isString }?.content ?: ""
        val full = (root["full"] as? JsonPrimitive)?.booleanOrNull ?: false
        val more = (root["more"] as? JsonPrimitive)?.booleanOrNull ?: false

        val categories = (root["categories"] as? JsonArray)?.mapNotNull { el ->
            try {
                val cat = json.decodeFromJsonElement(ShelfCategory.serializer(), el.jsonObject)
                cat.takeIf { it.id.isNotBlank() }
            } catch (_: Exception) {
                null
            }
        } ?: emptyList()

        val items = (root["items"] as? JsonArray)?.mapNotNull { el ->
            try {
                val item = json.decodeFromJsonElement(ShelfItem.serializer(), el.jsonObject)
                normalizeItem(item)
            } catch (_: Exception) {
                null
            }
        } ?: emptyList()

        val deletedObj = root["deleted"] as? JsonObject
        val deletedCategories = (deletedObj?.get("categories") as? JsonArray)?.mapNotNull {
            (it as? JsonPrimitive)?.takeIf { p -> p.isString }?.content?.takeIf { s -> s.isNotBlank() }
        } ?: emptyList()
        val deletedItems = (deletedObj?.get("items") as? JsonArray)?.mapNotNull {
            (it as? JsonPrimitive)?.takeIf { p -> p.isString }?.content?.takeIf { s -> s.isNotBlank() }
        } ?: emptyList()

        return ShelfChanges(
            v = v,
            cursor = cursor,
            full = full,
            more = more,
            categories = categories,
            items = items,
            deleted = ShelfDeleted(deletedCategories, deletedItems),
        )
    }

    private fun normalizeItem(item: ShelfItem): ShelfItem? {
        val cats = item.effectiveCategories
        if (item.id.isBlank() || cats.isEmpty() || item.kind !in KINDS || item.size < 0) return null
        val normalizedCats = item.categories?.map { it.trim() }?.filter { it.isNotEmpty() }?.distinct()
            ?.takeIf { it.isNotEmpty() }
        val primary = item.category.trim().takeIf { it.isNotEmpty() } ?: cats.first()
        return item.copy(
            category = primary,
            categories = normalizedCats,
            sha256 = Outbox.normalizeSha256(item.sha256),
        )
    }

    fun parseItem(body: String): ShelfItem {
        val item = json.decodeFromString(ShelfItem.serializer(), body)
        return normalizeItem(item) ?: throw IOException("malformed shelf item reply")
    }

    fun parseCategory(body: String): ShelfCategory {
        val cat = json.decodeFromString(ShelfCategory.serializer(), body)
        if (cat.id.isBlank()) throw IOException("malformed shelf category reply")
        return cat
    }

    private val HEX_COLOR = Regex("^#(?:[0-9a-fA-F]{3}|[0-9a-fA-F]{6}|[0-9a-fA-F]{8})$")
    private const val MAX_SHARED_URL_SURROUNDING_CHARS = 300
    private const val MAX_SHARED_URL_SURROUNDING_LINES = 3

    /**
     * Extracts a single `http://` or `https://` URL from text shared by a mobile browser or app
     * (such as Chrome's `"Page Title\nhttps://example.com"`). Returns null when there are zero or
     * multiple URLs, when the text looks like code, or when surrounding text exceeds short
     * share-wrapper limits (3 non-empty lines / 300 characters).
     */
    fun extractSharedUrl(raw: String): String? {
        val trimmed = raw.trim()
        if (trimmed.isEmpty()) return null
        if (isValidHttpUrl(trimmed)) return trimmed

        var foundStart = -1
        var foundEnd = -1
        var foundUrl: String? = null
        var i = 0
        while (i < raw.length) {
            val schemeLen = when {
                raw.regionMatches(i, "https://", 0, 8, ignoreCase = true) -> 8
                raw.regionMatches(i, "http://", 0, 7, ignoreCase = true) -> 7
                else -> {
                    i++
                    continue
                }
            }
            if (i > 0 && raw[i - 1].isLetterOrDigit()) {
                i += schemeLen
                continue
            }
            var end = i + schemeLen
            while (end < raw.length && !isUrlStop(raw[end])) {
                end++
            }
            val candidate = trimTrailingUrlPunct(raw.substring(i, end))
            if (isValidHttpUrl(candidate)) {
                if (foundUrl != null) return null // Multiple URLs: keep as plain text.
                foundStart = i
                foundEnd = i + candidate.length
                foundUrl = candidate
            }
            i = maxOf(end, i + schemeLen)
        }

        val url = foundUrl ?: return null
        val before = raw.substring(0, foundStart).trim()
        val after = raw.substring(foundEnd).trim()
        if (isSimpleUrlWrapper(before, after)) return url
        if (looksLikeCode(raw.trim())) return null
        val nonEmptyLines = (before.lineSequence() + after.lineSequence()).count { it.isNotBlank() }
        val surroundingChars = before.length + after.length
        return if (nonEmptyLines <= MAX_SHARED_URL_SURROUNDING_LINES && surroundingChars <= MAX_SHARED_URL_SURROUNDING_CHARS) {
            url
        } else {
            null
        }
    }

    /**
     * Classifies shared text and normalizes the payload:
     * - hex color -> `(KIND_COLOR, trimmed)`
     * - single shared URL (including `"Title\nhttps://…"`) -> `(KIND_LINK, extractedUrl)`
     * - code -> `(KIND_CODE, raw)`
     * - plain text -> `(KIND_TEXT, raw)`
     */
    fun normalizeSharedText(raw: String): Pair<String, String> {
        val t = raw.trim()
        if (t.isEmpty()) return KIND_TEXT to raw
        if (HEX_COLOR.matches(t)) return KIND_COLOR to t
        val url = extractSharedUrl(raw)
        if (url != null) return KIND_LINK to url
        if (looksLikeCode(t)) return KIND_CODE to raw
        return KIND_TEXT to raw
    }

    /** Classifies pasted or shared text into `link`, `color`, `code`, or `text`. */
    fun classifyTextKind(raw: String): String = normalizeSharedText(raw).first

    private fun isUrlStop(ch: Char): Boolean =
        ch.isWhitespace() ||
            ch.isISOControl() ||
            ch == '<' || ch == '>' || ch == '"' || ch == '`' ||
            ch == '{' || ch == '}' || ch == '|' || ch == '^' || ch == '\\'

    private fun trimTrailingUrlPunct(raw: String): String {
        var s = raw
        while (s.isNotEmpty()) {
            val last = s.last()
            val strip = when (last) {
                '.', ',', ';', ':', '!', '?', '\'', '"', '>', '}', '…', '”', '’', '»', '›' -> true
                ')' -> s.count { it == ')' } > s.count { it == '(' }
                ']' -> s.count { it == ']' } > s.count { it == '[' }
                else -> false
            }
            if (strip) s = s.dropLast(1) else break
        }
        return s
    }

    private fun isSimpleUrlWrapper(before: String, after: String): Boolean =
        (before.isEmpty() && after.isEmpty()) ||
            (before == "<" && after == ">") ||
            (before == "(" && after == ")") ||
            (before == "[" && after == "]") ||
            (before == "\"" && after == "\"") ||
            (before == "'" && after == "'") ||
            (before == "“" && after == "”")

    private fun isValidHttpUrl(t: String): Boolean {
        if (t.isEmpty() || t.any { it.isWhitespace() || it.isISOControl() }) return false
        val rest = when {
            t.regionMatches(0, "https://", 0, 8, ignoreCase = true) -> t.substring(8)
            t.regionMatches(0, "http://", 0, 7, ignoreCase = true) -> t.substring(7)
            else -> return false
        }
        val authority = rest.substringBefore('/').substringBefore('?').substringBefore('#')
        val hostPort = authority.substringAfterLast('@')
        val host = if (hostPort.startsWith("[")) {
            hostPort.substringBefore(']').removePrefix("[")
        } else {
            hostPort.substringBefore(':')
        }
        if (host.isEmpty() || host.startsWith('.') || host.endsWith('.')) return false
        if (!host.any { it in '0'..'9' || it in 'a'..'z' || it in 'A'..'Z' }) return false
        return try {
            val u = URI(t)
            (u.scheme.equals("http", true) || u.scheme.equals("https", true)) && !u.host.isNullOrEmpty()
        } catch (_: Exception) {
            true
        }
    }

    fun looksLikeCode(text: String): Boolean {
        val lines = text.lines()
        if (lines.size < 2) {
            return (text.contains("{") && text.contains("}") && text.contains(";")) ||
                text.startsWith("import ") || text.startsWith("SELECT ") ||
                text.startsWith("curl ") || text.startsWith("git ")
        }
        var score = 0
        if (lines.any { it.startsWith("  ") || it.startsWith("\t") }) score++
        if (text.contains("fun ") || text.contains("function ") || text.contains("def ") ||
            text.contains("const ") || text.contains("class ") || text.contains("struct ") ||
            text.contains("impl ") || text.contains("return ")
        ) score += 2
        if (text.count { it == '{' || it == '}' || it == ';' } >= 3) score++
        if (text.contains("=>") || text.contains("->") || text.contains("::")) score++
        return score >= 2
    }
}

// ==================== LanClient Shelf Sync Extensions (over keep-alive LanHttp) ====================

/**
 * Pulls shared categories and items since [since] (omit or pass null/blank for a full snapshot).
 * Long-polls up to [waitSecs] (0..25 s). Throws [ShelfSyncUnsupported] on 404 (older PC).
 */
fun LanClient.shelfChanges(
    since: String? = null,
    waitSecs: Int = 0,
    onSocket: ((java.net.Socket) -> Unit)? = null,
): ShelfChanges {
    val w = ShelfSync.clampWait(waitSecs)
    val q = buildString {
        append("?wait=$w")
        if (!since.isNullOrBlank()) append("&since=${ShelfSync.urlEncode(since)}")
    }
    val r = http.exchange(
        method = "GET",
        path = "/lan/v1/shelf/changes$q",
        headers = auth,
        readTimeoutMs = maxOf(readTimeoutMs, (w + 15) * 1000),
        onSocket = onSocket,
    )
    val text = r.text()
    return when (val code = r.code) {
        200 -> { observePcNameHeader(r); ShelfSync.parseChanges(text) }
        404 -> throw ShelfSyncUnsupported()
        401, 403 -> throwAuthError(code, text)
        else -> throw IOException("PC replied HTTP $code")
    }
}

/**
 * Downloads the full file (or truncated >64 KiB text payload) of a shelf item, supporting HTTP Range resume.
 * [sink] is invoked with `append = true` on 206 with exact Content-Range match, or `false` on 200.
 */
fun LanClient.fetchShelfFile(
    id: String,
    offset: Long = 0L,
    sink: (append: Boolean) -> OutputStream,
    shouldStop: () -> Boolean = { false },
    onBytes: (total: Long) -> Unit = {},
    ifRange: String? = null,
    onEtag: (String) -> Unit = {},
): ShelfFileFetch {
    require(id.isNotBlank()) { "blank item id" }
    return fetchFile("/lan/v1/shelf/items/${ShelfSync.urlEncode(id)}/file", offset, sink, shouldStop, onBytes, ifRange, onEtag)
}

internal fun LanClient.fetchFile(
    path: String,
    offset: Long,
    sink: (append: Boolean) -> OutputStream,
    shouldStop: () -> Boolean,
    onBytes: (total: Long) -> Unit,
    ifRange: String?,
    onEtag: (String) -> Unit = {},
): ShelfFileFetch {
    val formattedIfRange = if (offset > 0) Outbox.formatIfRangeEtag(ifRange) else null
    val headers = auth + ("Accept-Encoding" to "identity") +
        listOfNotNull(
            Outbox.rangeHeader(offset)?.let { "Range" to it },
            formattedIfRange?.let { "If-Range" to it },
        )
    val r = http.exchange("GET", path, headers)
    r.use {
        val responseEtag = r.header("etag")?.trim()?.takeIf { it.isNotEmpty() }
        val headerSha = Outbox.normalizeSha256(r.header("x-cloudwind-sha256"))
            ?: Outbox.normalizeSha256(responseEtag)
        val append = when (val code = r.code) {
            206 -> {
                observePcNameHeader(r)
                if (Outbox.contentRangeStart(r.header("content-range")) != offset) return ShelfFileFetch.RangeRejected
                if (ifRange != null) {
                    if (responseEtag != null && !Outbox.etagsMatch(ifRange, responseEtag)) return ShelfFileFetch.RangeRejected
                    if (headerSha != null && !Outbox.etagsMatch(ifRange, headerSha)) return ShelfFileFetch.RangeRejected
                }
                true
            }
            200 -> { observePcNameHeader(r); false }
            404, 410 -> return ShelfFileFetch.Gone
            416 -> return ShelfFileFetch.RangeRejected
            401, 403 -> throwAuthError(code, r.text())
            else -> throw IOException("PC replied HTTP $code")
        }
        (responseEtag ?: headerSha?.let { "\"$it\"" })?.let(onEtag)
        val rangeTotal = if (append) Outbox.contentRangeTotal(r.header("content-range")) else null
        var total = if (append) offset else 0L
        sink(append).use { out ->
            val buf = ByteArray(ShelfSync.BUF)
            while (true) {
                if (shouldStop()) throw UploadInterrupted()
                val n = r.body.read(buf)
                if (n < 0) break
                out.write(buf, 0, n)
                total += n
                onBytes(total)
            }
        }
        if (rangeTotal != null && total != rangeTotal) {
            throw IOException("shelf file download truncated ($total != $rangeTotal)")
        }
        return ShelfFileFetch.Done(total, headerSha)
    }
}

/** Fetches a clip thumbnail (`GET /lan/v1/shelf/items/{id}/thumb`). Returns [ShelfThumbFetch.NotFound] on 404. */
fun LanClient.fetchShelfThumb(id: String): ShelfThumbFetch {
    require(id.isNotBlank()) { "blank item id" }
    val r = http.exchange("GET", "/lan/v1/shelf/items/${ShelfSync.urlEncode(id)}/thumb", auth)
    r.use {
        return when (val code = r.code) {
            200 -> {
                observePcNameHeader(r)
                ShelfThumbFetch.Found(
                    bytes = r.body.readBytes(),
                    contentType = r.header("content-type"),
                )
            }
            404, 410 -> ShelfThumbFetch.NotFound
            401, 403 -> throwAuthError(code, r.text())
            else -> throw IOException("PC replied HTTP $code")
        }
    }
}

/** Creates a text, link, color, or code item in a shared category. Idempotent by [clientId]. */
fun LanClient.addShelfTextItem(
    clientId: String,
    categoryId: String,
    kind: String,
    text: String,
): ShelfItem {
    val payload = buildJsonObject {
        put("client_id", clientId)
        put("category", categoryId)
        put("kind", kind)
        put("text", text)
    }.toString().toByteArray(Charsets.UTF_8)
    val r = http.exchange(
        method = "POST",
        path = "/lan/v1/shelf/items",
        headers = auth + ("Content-Type" to "application/json; charset=utf-8"),
        length = payload.size.toLong(),
    ) { it.write(payload) }
    val body = r.text()
    return when (val code = r.code) {
        200, 201 -> { observePcNameHeader(r); ShelfSync.parseItem(body) }
        404 -> throw ShelfCategoryNotFound()
        403 -> throw ShelfCategoryPrivate()
        401 -> throwAuthError(code, body)
        400, 411, 413, 422 -> throw ShelfOpPermanentError(code, ShelfSync.parseErrorCode(body))
        408, 429, in 500..599 -> throw ShelfOpTransientError(code)
        else -> throw IOException("PC replied HTTP $code")
    }
}

/** Uploads a file or image item to a shared category as a raw request body. Idempotent by [clientId]. */
fun LanClient.addShelfFileItem(
    clientId: String,
    categoryId: String,
    kind: String,
    name: String,
    mime: String,
    size: Long,
    openStream: () -> InputStream,
    shouldStop: () -> Boolean = { false },
): ShelfItem {
    val q = "?client_id=${ShelfSync.urlEncode(clientId)}" +
        "&category=${ShelfSync.urlEncode(categoryId)}" +
        "&kind=${ShelfSync.urlEncode(kind)}" +
        "&name=${ShelfSync.urlEncode(name)}"
    val r = http.exchange(
        method = "POST",
        path = "/lan/v1/shelf/items$q",
        headers = auth + ("Content-Type" to mime.ifBlank { "application/octet-stream" }),
        length = size,
    ) { out ->
        openStream().use { input ->
            val buf = ByteArray(ShelfSync.BUF)
            var left = size
            while (left > 0) {
                if (shouldStop()) throw UploadInterrupted()
                val n = input.read(buf, 0, minOf(buf.size.toLong(), left).toInt())
                if (n < 0) throw IOException("file shorter than expected")
                out.write(buf, 0, n)
                left -= n
            }
        }
    }
    val body = r.text()
    return when (val code = r.code) {
        200, 201 -> { observePcNameHeader(r); ShelfSync.parseItem(body) }
        404 -> throw ShelfCategoryNotFound()
        403 -> throw ShelfCategoryPrivate()
        401 -> throwAuthError(code, body)
        400, 411, 413, 422 -> throw ShelfOpPermanentError(code, ShelfSync.parseErrorCode(body))
        408, 429, in 500..599 -> throw ShelfOpTransientError(code)
        else -> throw IOException("PC replied HTTP $code")
    }
}

/** Updates an item's favorite state and/or moves, adds, or removes shared category memberships. */
fun LanClient.updateShelfItem(
    id: String,
    favorite: Boolean? = null,
    categoryId: String? = null,
    addCategoryId: String? = null,
    removeCategoryId: String? = null,
): ShelfItem {
    val payload = buildJsonObject {
        if (favorite != null) put("favorite", favorite)
        if (categoryId != null) put("category", categoryId)
        if (addCategoryId != null) put("add_category", addCategoryId)
        if (removeCategoryId != null) put("remove_category", removeCategoryId)
    }.toString().toByteArray(Charsets.UTF_8)
    val r = http.exchange(
        method = "POST",
        path = "/lan/v1/shelf/items/${ShelfSync.urlEncode(id)}/update",
        headers = auth + ("Content-Type" to "application/json; charset=utf-8"),
        length = payload.size.toLong(),
    ) { it.write(payload) }
    val body = r.text()
    return when (val code = r.code) {
        200 -> { observePcNameHeader(r); ShelfSync.parseItem(body) }
        404 -> throw ShelfItemGone()
        403 -> throw ShelfCategoryPrivate()
        401 -> throwAuthError(code, body)
        400, 411, 413, 422 -> throw ShelfOpPermanentError(code, ShelfSync.parseErrorCode(body))
        408, 429, in 500..599 -> throw ShelfOpTransientError(code)
        else -> throw IOException("PC replied HTTP $code")
    }
}

/** Deletes a shelf item on the PC (idempotent: 204, 200, or 404 all count as deleted). */
fun LanClient.deleteShelfItem(id: String): Boolean {
    val r = http.exchange("POST", "/lan/v1/shelf/items/${ShelfSync.urlEncode(id)}/delete", auth, 0)
    val code = r.code
    val text = if (code in listOf(400, 401, 403, 411, 413, 422)) r.text() else { r.close(); "" }
    return when (code) {
        200, 204, 404 -> { observePcNameHeader(r); true }
        403 -> throw ShelfCategoryPrivate()
        401 -> throwAuthError(code, text)
        400, 411, 413, 422 -> throw ShelfOpPermanentError(code, ShelfSync.parseErrorCode(text))
        408, 429, in 500..599 -> throw ShelfOpTransientError(code)
        else -> throw IOException("PC replied HTTP $code")
    }
}

/** Creates a new shared category on the PC. Idempotent by [clientId]. */
fun LanClient.createShelfCategory(
    clientId: String,
    name: String,
    color: String? = null,
): ShelfCategory {
    val payload = buildJsonObject {
        put("client_id", clientId)
        put("name", name)
        if (!color.isNullOrBlank()) put("color", color)
    }.toString().toByteArray(Charsets.UTF_8)
    val r = http.exchange(
        method = "POST",
        path = "/lan/v1/shelf/categories",
        headers = auth + ("Content-Type" to "application/json; charset=utf-8"),
        length = payload.size.toLong(),
    ) { it.write(payload) }
    val body = r.text()
    return when (val code = r.code) {
        200, 201 -> { observePcNameHeader(r); ShelfSync.parseCategory(body) }
        403 -> throw ShelfCategoryPrivate()
        401 -> throwAuthError(code, body)
        400, 411, 413, 422 -> throw ShelfOpPermanentError(code, ShelfSync.parseErrorCode(body))
        408, 429, in 500..599 -> throw ShelfOpTransientError(code)
        else -> throw IOException("PC replied HTTP $code")
    }
}

/** Updates an existing shared category's name and/or color. */
fun LanClient.updateShelfCategory(
    id: String,
    name: String? = null,
    color: String? = null,
): ShelfCategory {
    val payload = buildJsonObject {
        if (name != null) put("name", name)
        if (color != null) put("color", color)
    }.toString().toByteArray(Charsets.UTF_8)
    val r = http.exchange(
        method = "POST",
        path = "/lan/v1/shelf/categories/${ShelfSync.urlEncode(id)}/update",
        headers = auth + ("Content-Type" to "application/json; charset=utf-8"),
        length = payload.size.toLong(),
    ) { it.write(payload) }
    val body = r.text()
    return when (val code = r.code) {
        200 -> { observePcNameHeader(r); ShelfSync.parseCategory(body) }
        404 -> throw ShelfCategoryNotFound()
        403 -> throw ShelfCategoryPrivate()
        401 -> throwAuthError(code, body)
        400, 411, 413, 422 -> throw ShelfOpPermanentError(code, ShelfSync.parseErrorCode(body))
        408, 429, in 500..599 -> throw ShelfOpTransientError(code)
        else -> throw IOException("PC replied HTTP $code")
    }
}

/** Deletes a shared category on the PC (idempotent: 204, 200, or 404 all count as deleted). */
fun LanClient.deleteShelfCategory(id: String): Boolean {
    val r = http.exchange("POST", "/lan/v1/shelf/categories/${ShelfSync.urlEncode(id)}/delete", auth, 0)
    val code = r.code
    val text = if (code in listOf(400, 401, 403, 411, 413, 422)) r.text() else { r.close(); "" }
    return when (code) {
        200, 204, 404 -> { observePcNameHeader(r); true }
        403 -> throw ShelfCategoryPrivate()
        401 -> throwAuthError(code, text)
        400, 411, 413, 422 -> throw ShelfOpPermanentError(code, ShelfSync.parseErrorCode(text))
        408, 429, in 500..599 -> throw ShelfOpTransientError(code)
        else -> throw IOException("PC replied HTTP $code")
    }
}

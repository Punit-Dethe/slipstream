package dev.cloudwind.core

import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.net.URLDecoder
import java.net.URLEncoder
import java.security.MessageDigest
import java.security.SecureRandom
import java.security.cert.CertificateException
import java.security.cert.X509Certificate
import java.util.Base64
import javax.crypto.Mac
import javax.crypto.spec.SecretKeySpec
import javax.net.ssl.SSLContext
import javax.net.ssl.SSLSocketFactory
import javax.net.ssl.X509TrustManager
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

/** `Authorization` token for the LAN link. Derived from the library key, so only paired phones can compute it. */
class UploadInterrupted : java.io.IOException("transfer paused")

fun lanAuthToken(key: ByteArray): String {
    val mac = Mac.getInstance("HmacSHA256")
    mac.init(SecretKeySpec(key, "HmacSHA256"))
    return Crypto.hex(mac.doFinal("cloudwind/lan-auth/v1".toByteArray()))
}

@Serializable data class LanBatchInfo(
    val id: String,
    val total_items: Int,
    val total_bytes: Long = 0,
)
@Serializable data class LanPlanItem(
    val id: String,
    val sha256: String,
    val size: Long,
    val delivery: String,
    val client_id: String? = null,
)
@Serializable data class LanWant(val id: String, val offset: Long = 0)
@Serializable data class LanPlan(val have: List<String> = emptyList(), val want: List<LanWant> = emptyList())
@Serializable data class LanHelloInfo(
    val v: Int = 1,
    val pc_name: String? = null,
    val device_id: String? = null,
    val addrs: List<String> = emptyList(),
    val quick_text: Boolean = false,
    /** Slipstream push wake protocol version the PC accepts (`PUT /lan/v1/push`); 0 on older PCs. */
    val push_wake: Int = 0,
    /** Whether the PC holds a push registration for this phone; null on PCs that don't say. */
    val push_registered: Boolean? = null,
    /** True when the PC supports multi-category item memberships (`add_category` / `remove_category`). */
    val multi_category: Boolean = false,
)
@Serializable data class LanPairReply(
    val v: Int = 1,
    val device_id: String = "",
    val lan_token: String = "",
    val pc_name: String? = null,
    val addrs: List<String> = emptyList(),
    /** Slipstream push wake version the PC accepts; 0 on older PCs. */
    val push_wake: Int = 0,
    /** True when the PC stored the `push` registration sent with this pairing. */
    val push_registered: Boolean = false,
    val member: DeviceMember? = null,
    val members: List<DeviceMember> = emptyList(),
    val accounts: Map<String, Field<String?>> = emptyMap(),
    val hub: GroupHubKey? = null,
) {
    override fun toString() = "LanPairReply(v=$v)"
}
@Serializable internal data class LanPairRequest(
    val pair_token: String,
    val device_name: String? = null,
    /** Optional push-wake registration; older PCs ignore it. */
    val push: LanPushRegistration? = null,
    val key: String? = null,
    val kind: String? = null,
    val os: String? = null,
    val members: List<DeviceMember>? = null,
    val accounts: Map<String, Field<String?>> = emptyMap(),
)
@Serializable data class LanEvent(
    val v: Int = 1,
    val generation: String,
    val kind: String? = null,
    val kinds: List<String> = emptyList(),
    val outbox_generation: String? = null,
    val shelf_cursor: String? = null,
) {
    /** True when the PC replied with the legacy outbox-only schema (no `outbox_generation` and no `kind`). */
    val isLegacy: Boolean get() = outbox_generation == null && kind == null && kinds.isEmpty()

    /** True when this event signals an outbox change. */
    val hasOutbox: Boolean get() = "outbox" in kinds || kind == "outbox" || kind == "both"

    /** True when this event signals a shared-category shelf change. */
    val hasShelf: Boolean get() = "shelf" in kinds || kind == "shelf" || kind == "both"
}
@Serializable private data class LanErrorBody(val error: String? = null)
@Serializable private data class LanPlanRequest(
    val items: List<LanPlanItem>,
    val batch: LanBatchInfo? = null,
)
@Serializable private data class HaveBody(val have: Long = 0)
@Serializable private data class PutStoredBody(val stored: Boolean = true, val duplicate: Boolean = false, val drop_id: String? = null)
@Serializable private data class QuickTextStoredBody(
    val stored: Boolean = true,
    val duplicate: Boolean = false,
    val item_id: String? = null,
    val kind: String? = null,
)

sealed interface LanQuickTextResult {
    /** Stored as a first-class Quick Send shelf item on the PC. */
    data class Stored(val itemId: String?, val kind: String?, val duplicate: Boolean) : LanQuickTextResult
    /** Older PC or non-Shelf build that does not accept `POST /lan/v1/quick` (fall back to file upload). */
    data object Unsupported : LanQuickTextResult
    /** Inline text exceeded the PC's 1 MiB limit (fall back to file upload). */
    data object TooLarge : LanQuickTextResult
    /** Another request for the same `client_id` is in flight on the PC. */
    data object Busy : LanQuickTextResult
}

sealed interface LanSend {
    /** Verified and stored on the PC. `duplicate` means it already had these bytes. */
    data class Stored(val duplicate: Boolean) : LanSend
    data class Progress(val have: Long) : LanSend
    data class Conflict(val have: Long) : LanSend
    data object BadHash : LanSend
    data object Busy : LanSend
}

/** The PC can't be reached or authenticated on this network. */
open class LanUnavailable(message: String, cause: Throwable? = null) : IOException(message, cause)

/** The PC rejected this request with HTTP 401/403 (e.g. `unauthorized`), distinct from explicit revocation. */
class LanUnauthorized(
    val errorCode: String = "unauthorized",
    message: String = "PC rejected this phone ($errorCode)",
) : LanUnavailable(message)

/** `POST /lan/v1/pair` rejected an expired or already-used pairing token (`401 {"error":"invalid_pair_token"}`). */
class LanPairConflict : Explained("These devices use different Google accounts. Sign in with the same one on both.")

class LanInvalidPairToken(message: String = "Pairing code expired or already used") : IOException(message)

/**
 * The paired PC explicitly revoked this phone's credential (`401 {"error":"device_revoked"}`), or,
 * with [removed], this phone is no longer one of the user's devices.
 */
class LanRevoked(val removed: Boolean = false, val removalMillis: Long = 0) :
    IOException(if (removed) "This phone was removed from your devices" else "This phone was unpaired from the PC")

/** Another event listener is already parked for this phone or the PC hit its 4-listener cap (`409 {"error":"event_listener_busy"}`). */
class LanEventListenerBusy(message: String = "Another event listener is already active on the PC") : IOException(message)

/** The PC's outbox could not serve the request right now (`500 {"error":"outbox_unavailable"}`). */
class OutboxUnavailable(message: String = "PC outbox is temporarily unavailable") : IOException(message)

/**
 * Talks to the PC over HTTPS, trusting exactly one certificate: the one whose SHA-256 fingerprint was in the
 * pairing QR. No certificate authority is involved, so a look-alike PC on the same Wi-Fi is rejected.
 */
class LanClient(
    val host: String,
    val port: Int,
    pinSha256Hex: String,
    private val token: String,
    private val connectTimeoutMs: Int = 1500,
    internal val readTimeoutMs: Int = 30_000,
    val deviceName: String? = null,
    private val onPcName: ((String) -> Unit)? = null,
    openSocket: () -> java.net.Socket = { java.net.Socket() },
    sslFactory: SSLSocketFactory? = null,
    val computerId: String? = null,
    private val session: GroupSession? = null,
    private val canTransfer: () -> Boolean = { true },
) : java.io.Closeable {
    private val json = Json { ignoreUnknownKeys = true }
    internal val http = LanHttp(host, port, sslFactory ?: pinnedSslSocketFactory(pinSha256Hex), connectTimeoutMs, readTimeoutMs, openSocket,
        renewAuth = session?.let { session ->
            { refused, reply ->
                if (parseErrorCode(reply) != "session_expired") null else {
                    session.expire(refused.removePrefix(BEARER))
                    BEARER + session.token()
                }
            }
        })
    internal val auth: List<Pair<String, String>> get() {
        if (!canTransfer()) throw IOException("Uses another Google account")
        return groupAuth
    }
    internal val groupAuth: List<Pair<String, String>> get() = buildList {
        add(LanHttp.AUTHORIZATION to BEARER + (session?.token() ?: token))
        deviceName?.let { ShelfSync.encodeDeviceName(it) }?.takeIf { it.isNotEmpty() }?.let {
            add(ShelfSync.HEADER_DEVICE_NAME to it)
        }
    }

    /** Digest of the device list that computer had when the session was opened. */
    val remoteMembers: String? get() = session?.members
    val remoteMetadata: GroupSessionReply? get() = session?.metadata

    /** Most recent PC display name observed from `hello`, `pair`, or `X-Cloudwind-Pc-Name`. */
    @Volatile
    var lastPcName: String? = null
        private set

    @Volatile
    private var useLegacyEventsPath: Boolean = false

    @Volatile
    private var quickTextUnsupported: Boolean = false

    internal fun recordPcName(raw: String?) {
        val clean = raw?.trim()?.take(64)?.takeIf { it.isNotEmpty() } ?: return
        if (clean != lastPcName) {
            lastPcName = clean
            onPcName?.invoke(clean)
        }
    }

    internal fun observePcNameHeader(r: LanHttp.Response) {
        val raw = r.header(HEADER_PC_NAME) ?: return
        val decoded = try { URLDecoder.decode(raw, "UTF-8") } catch (_: Exception) { raw }
        recordPcName(decoded)
    }

    internal fun parseErrorCode(body: String): String? =
        try { json.decodeFromString(LanErrorBody.serializer(), body).error?.trim()?.takeIf { it.isNotEmpty() } } catch (_: Exception) { null }

    /** Only `removed` ends a membership; `device_revoked` is about a token of the older protocol. */
    private fun revocation(code: Int, body: String, signedIn: Boolean = true): LanRevoked? = when (parseErrorCode(body).takeIf { code == 401 }) {
        "removed" -> LanRevoked(removed = true)
        "device_revoked" -> if (session == null && signedIn) LanRevoked() else null
        else -> null
    }

    internal fun throwAuthError(code: Int, body: String, signedIn: Boolean = true): Nothing {
        val err = parseErrorCode(body)
        revocation(code, body, signedIn)?.let { throw it }
        if (code == 401 && err == "invalid_pair_token") throw LanInvalidPairToken()
        throw LanUnauthorized(err ?: "unauthorized")
    }

    /** Drop idle connections (they also expire on their own). */
    override fun close() = http.close()

    /**
     * Contacts `GET /lan/v1/hello`. Returns [LanHelloInfo] if the PC presents the pinned certificate and
     * accepts our token; returns null on network errors; throws [LanRevoked] if the PC explicitly revoked us.
     */
    fun helloInfo(): LanHelloInfo? = try {
        val r = http.exchange("GET", "/lan/v1/hello", auth)
        val text = r.text()
        when (r.code) {
            200 -> {
                observePcNameHeader(r)
                val info = try { json.decodeFromString(LanHelloInfo.serializer(), text) } catch (_: Exception) { LanHelloInfo() }
                recordPcName(info.pc_name)
                info
            }
            401 -> {
                revocation(r.code, text)?.let { throw it }
                null
            }
            else -> null
        }
    } catch (e: LanRevoked) {
        throw e
    } catch (_: IOException) {
        null
    }

    /** True if the PC at this address presents the pinned certificate and accepts our token. Throws [LanRevoked] if revoked. */
    fun hello(): Boolean = helloInfo() != null

    /**
     * Redeems a single-use pairing token from the QR code (`POST /lan/v1/pair`) over pinned TLS,
     * obtaining this phone's dedicated `device_id` and `lan_token`.
     */
    fun pair(
        pairToken: String, name: String? = deviceName, push: LanPushRegistration? = null,
        key: String? = null, members: List<DeviceMember>? = null,
        accounts: Map<String, Field<String?>> = emptyMap(),
    ): LanPairReply {
        val cleanName = name?.trim()?.take(64)?.takeIf { it.isNotEmpty() }
        val payload = groupJson.encodeToString(
            LanPairRequest.serializer(),
            LanPairRequest(pair_token = pairToken, device_name = cleanName, push = push,
                key = key, kind = key?.let { "phone" }, os = key?.let { "android" }, members = members, accounts = accounts),
        ).toByteArray(Charsets.UTF_8)
        val headers = buildList {
            add("Content-Type" to "application/json")
            cleanName?.let { ShelfSync.encodeDeviceName(it) }?.takeIf { it.isNotEmpty() }?.let {
                add(ShelfSync.HEADER_DEVICE_NAME to it)
            }
        }
        val r = http.exchange("POST", "/lan/v1/pair", headers, payload.size.toLong()) { it.write(payload) }
        val text = r.text()
        return when (r.code) {
            200 -> {
                observePcNameHeader(r)
                val reply = json.decodeFromString(LanPairReply.serializer(), text)
                recordPcName(reply.pc_name)
                reply
            }
            401 -> {
                revocation(r.code, text)?.let { throw it }
                throw LanInvalidPairToken()
            }
            410 -> throw LanInvalidPairToken()
            409 -> {
                val err = parseErrorCode(text)
                if (err == "account_conflict") throw LanPairConflict()
                throw IOException("PC refused pairing: HTTP 409${err?.let { " ($it)" } ?: ""}")
            }
            else -> {
                val err = parseErrorCode(text)
                if (err == "account_conflict") throw LanPairConflict()
                if (err == "offer_closed" || err == "invalid_pair_token") throw LanInvalidPairToken()
                throw IOException("PC refused pairing: HTTP ${r.code}${err?.let { " ($it)" } ?: ""}")
            }
        }
    }

    fun plan(items: List<LanPlanItem>, batch: LanBatchInfo? = null): LanPlan {
        val body = json.encodeToString(LanPlanRequest.serializer(), LanPlanRequest(items, batch)).toByteArray()
        val r = http.exchange("POST", "/lan/v1/plan", auth + ("Content-Type" to "application/json"), body.size.toLong()) { it.write(body) }
        val text = r.text()
        if (r.code == 401 || r.code == 403) throwAuthError(r.code, text)
        if (r.code != 200) {
            val err = parseErrorCode(text)
            throw LanUnavailable("PC refused the plan: HTTP ${r.code}${err?.let { " ($it)" } ?: ""}")
        }
        observePcNameHeader(r)
        return json.decodeFromString(LanPlan.serializer(), text)
    }

    /**
     * Send an inline Quick Send text/link/color item (`POST /lan/v1/quick`).
     * Reuses the same per-device `client_id` idempotency window as `PUT /lan/v1/file`.
     * Returns [LanQuickTextResult.Unsupported] on older or non-Shelf PCs so callers can fall back
     * to the legacy `.txt` file upload.
     */
    fun sendQuickText(
        kind: String,
        text: String,
        clientId: String? = null,
        batchId: String? = null,
        batchTotal: Int? = null,
        batchBytes: Long? = null,
    ): LanQuickTextResult {
        if (quickTextUnsupported) return LanQuickTextResult.Unsupported
        val cleanClientId = clientId?.trim()?.ifEmpty { null }
        val cleanBatchId = batchId?.trim()?.ifEmpty { null }
        val payload = buildJsonObject {
            if (cleanClientId != null) put("client_id", cleanClientId)
            put("kind", kind)
            put("text", text)
            if (cleanBatchId != null) {
                put("batch_id", cleanBatchId)
                if (batchTotal != null && batchTotal > 1) put("batch_total", batchTotal)
                if (batchBytes != null && batchBytes > 0L) put("batch_bytes", batchBytes)
            }
        }.toString().toByteArray(Charsets.UTF_8)
        val r = http.exchange(
            method = "POST",
            path = "/lan/v1/quick",
            headers = auth + ("Content-Type" to "application/json; charset=utf-8"),
            length = payload.size.toLong(),
        ) { it.write(payload) }
        val code = r.code
        val body = r.text()
        if (code in 200..299) observePcNameHeader(r)
        return when (code) {
            200, 201 -> {
                val parsed = try {
                    json.decodeFromString(QuickTextStoredBody.serializer(), body)
                } catch (_: Exception) {
                    null
                }
                val duplicate = parsed?.let { it.duplicate || !it.stored } ?: body.contains("\"duplicate\":true")
                LanQuickTextResult.Stored(
                    itemId = parsed?.item_id,
                    kind = parsed?.kind,
                    duplicate = duplicate,
                )
            }
            404 -> {
                quickTextUnsupported = true
                LanQuickTextResult.Unsupported
            }
            400 -> LanQuickTextResult.Unsupported
            413 -> LanQuickTextResult.TooLarge
            423 -> LanQuickTextResult.Busy
            401, 403 -> throwAuthError(code, body)
            else -> {
                val err = parseErrorCode(body)
                throw IOException("PC replied HTTP $code${err?.let { " ($it)" } ?: ""}")
            }
        }
    }

    /**
     * Send `size` bytes of the file starting at `offset`. `open` yields a fresh stream of the whole file
     * (we skip to `offset`). `shouldStop` is checked every chunk; stopping leaves the PC with a resumable partial.
     */
    fun send(
        sha256: String, size: Long, offset: Long, name: String, modified: Long?,
        open: () -> InputStream, shouldStop: () -> Boolean = { false },
        delivery: String, clientId: String? = null,
        batchId: String? = null, batchTotal: Int? = null, batchBytes: Long? = null,
        onBytes: (Long) -> Unit = {},
    ): LanSend {
        val cleanClientId = clientId?.trim()?.ifEmpty { null }
        val cleanBatchId = batchId?.trim()?.ifEmpty { null }
        val q = buildString {
            append("?size=$size&offset=$offset&name=${ShelfSync.urlEncode(name)}")
            append("&delivery=${ShelfSync.urlEncode(delivery)}")
            if (cleanClientId != null) append("&client_id=${ShelfSync.urlEncode(cleanClientId)}")
            if (modified != null) append("&modified=$modified")
            if (cleanBatchId != null) {
                append("&batch_id=${ShelfSync.urlEncode(cleanBatchId)}")
                if (batchTotal != null && batchTotal > 1) append("&batch_total=$batchTotal")
                if (batchBytes != null && batchBytes > 0L) append("&batch_bytes=$batchBytes")
            }
        }
        val r = http.exchange("PUT", "/lan/v1/file/${sha256.lowercase()}$q", auth, size - offset) { out ->
            open().use { input ->
                var skipped = 0L
                while (skipped < offset) { val n = input.skip(offset - skipped); if (n <= 0) throw IOException("file shorter than expected"); skipped += n }
                val buf = ByteArray(BUF)
                var left = size - offset
                var sentSoFar = offset
                while (left > 0) {
                    if (shouldStop()) throw UploadInterrupted()
                    val n = input.read(buf, 0, minOf(buf.size.toLong(), left).toInt())
                    if (n < 0) throw IOException("file shorter than expected")
                    out.write(buf, 0, n); left -= n; sentSoFar += n
                    onBytes(sentSoFar)
                }
            }
        }
        val code = r.code
        val text = r.text()
        if (code in 200..299) observePcNameHeader(r)
        fun have() = try { json.decodeFromString(HaveBody.serializer(), text).have } catch (e: Exception) { 0L }
        return when (code) {
            200 -> {
                val parsed = try { json.decodeFromString(PutStoredBody.serializer(), text) } catch (_: Exception) { null }
                val duplicate = parsed?.let { it.duplicate || !it.stored } ?: text.contains("\"stored\":false")
                LanSend.Stored(duplicate = duplicate)
            }
            202 -> LanSend.Progress(have())
            409 -> LanSend.Conflict(have())
            422 -> LanSend.BadHash
            423 -> LanSend.Busy
            401, 403 -> throwAuthError(code, text)
            else -> {
                val err = parseErrorCode(text)
                throw IOException("PC replied HTTP $code${err?.let { " ($it)" } ?: ""}")
            }
        }
    }

    /**
     * Combined Instant Receive long-poll (`GET /lan/v1/events`, with cached fallback to
     * `GET /lan/v1/outbox/events` on older PCs). Omit all cursors for an immediate snapshot.
     * [waitSecs] is clamped to `0..60`.
     */
    fun events(
        afterOutbox: String? = null,
        sinceShelf: String? = null,
        after: String? = null,
        waitSecs: Int = DEFAULT_EVENT_WAIT_SECS,
        onSocket: ((java.net.Socket) -> Unit)? = null,
    ): LanEvent {
        val w = waitSecs.coerceIn(0, MAX_EVENT_WAIT_SECS)
        val params = buildList {
            if (!afterOutbox.isNullOrBlank()) {
                add("after_outbox=${ShelfSync.urlEncode(afterOutbox)}")
            } else if (!after.isNullOrBlank()) {
                add("after=${ShelfSync.urlEncode(after)}")
            }
            if (!sinceShelf.isNullOrBlank()) {
                add("since_shelf=${ShelfSync.urlEncode(sinceShelf)}")
            }
            add("wait=$w")
        }
        val query = "?" + params.joinToString("&")
        val timeoutMs = maxOf(readTimeoutMs, (w + 15) * 1000)

        if (!useLegacyEventsPath) {
            val r = http.exchange("GET", "/lan/v1/events$query", auth, readTimeoutMs = timeoutMs, onSocket = onSocket)
            val body = r.text()
            if (r.code != 404) return parseEventResponse(r, body)
            if (parseErrorCode(body) == "outbox_unavailable") throw OutboxUnsupported()
            useLegacyEventsPath = true
        }

        // Fallback for older PCs that only expose `/lan/v1/outbox/events?after=<gen>`.
        val legacyAfter = afterOutbox?.takeIf { it.isNotBlank() } ?: after?.takeIf { it.isNotBlank() }
        val legacyQuery = "?wait=$w" + legacyAfter?.let { "&after=${ShelfSync.urlEncode(it)}" }.orEmpty()
        val r = http.exchange("GET", "/lan/v1/outbox/events$legacyQuery", auth,
            readTimeoutMs = maxOf(timeoutMs, 75_000), onSocket = onSocket)
        val body = r.text()
        return parseEventResponse(r, body)
    }

    private fun parseEventResponse(r: LanHttp.Response, body: String): LanEvent = when (val code = r.code) {
        200 -> {
            observePcNameHeader(r)
            val event = try {
                json.decodeFromString(LanEvent.serializer(), body)
            } catch (e: kotlinx.serialization.SerializationException) {
                throw IOException("Invalid outbox event", e)
            }
            if (event.v != 1 || event.generation.isBlank()) throw IOException("Invalid outbox event cursor")
            event
        }
        404 -> throw OutboxUnsupported()
        401, 403 -> throwAuthError(code, body)
        409 -> {
            val err = parseErrorCode(body)
            if (err == "event_listener_busy") throw LanEventListenerBusy()
            throw IOException("Event endpoint replied HTTP 409${err?.let { " ($it)" } ?: ""}")
        }
        400 -> {
            val err = parseErrorCode(body)
            throw IOException("Event endpoint replied HTTP 400${err?.let { " ($it)" } ?: ""}")
        }
        else -> {
            val err = parseErrorCode(body)
            throw IOException("Event endpoint replied HTTP $code${err?.let { " ($it)" } ?: ""}")
        }
    }

    /** Legacy snapshot/poll helper kept for compatibility with callers expecting a numeric outbox generation. */
    fun outboxEvent(after: ULong?): ULong {
        val query = after?.let { "?after=$it" }.orEmpty()
        val r = http.exchange("GET", "/lan/v1/outbox/events$query", auth, readTimeoutMs = 75_000)
        val body = r.text()
        val event = parseEventResponse(r, body)
        return event.generation.toULongOrNull() ?: throw IOException("Invalid outbox event cursor")
    }

    /**
     * What the PC has queued for this phone. Long-polls: the PC answers at once if something is waiting,
     * otherwise after up to [waitSecs] (0..25) seconds. Throws [OutboxUnsupported] on an older PC.
     */
    fun outbox(waitSecs: Int): List<OutboxItem> {
        val w = Outbox.clampWait(waitSecs)
        val r = http.exchange("GET", "/lan/v1/outbox?wait=$w", auth, readTimeoutMs = maxOf(readTimeoutMs, (w + 15) * 1000))
        val text = r.text()
        return when (val code = r.code) {
            200 -> { observePcNameHeader(r); Outbox.parse(text) }
            404 -> throw OutboxUnsupported()
            401, 403 -> throwAuthError(code, text)
            500 -> if (parseErrorCode(text) == "outbox_unavailable") throw OutboxUnavailable() else throw IOException("PC replied HTTP 500")
            else -> {
                val err = parseErrorCode(text)
                throw IOException("PC replied HTTP $code${err?.let { " ($it)" } ?: ""}")
            }
        }
    }

    /**
     * Download one outbox file, resuming at [offset] with a `Range` request. [sink] is called once with
     * `append = true` when the PC resumed (206) or `false` when it sent the whole file (200): the caller must
     * then truncate. [shouldStop] is checked every chunk; stopping throws [UploadInterrupted] and leaves the
     * partial in the sink for next time.
     */
    fun fetchOutbox(
        id: String,
        offset: Long,
        sink: (append: Boolean) -> OutputStream,
        shouldStop: () -> Boolean = { false },
        onBytes: (total: Long) -> Unit = {},
        ifRange: String? = null,
        onEtag: (String) -> Unit = {},
    ): OutboxFetch {
        require(Outbox.isValidId(id)) { "bad outbox id" }
        val formattedIfRange = if (offset > 0) Outbox.formatIfRangeEtag(ifRange) else null
        val headers = auth + ("Accept-Encoding" to "identity") + // byte offsets must mean file offsets
            listOfNotNull(
                Outbox.rangeHeader(offset)?.let { "Range" to it },
                formattedIfRange?.let { "If-Range" to it },
            )
        val r = http.exchange("GET", "/lan/v1/outbox/$id", headers)
        r.use {
            val responseEtag = r.header("etag")?.trim()?.takeIf { it.isNotEmpty() }
            val headerSha = Outbox.normalizeSha256(r.header("x-cloudwind-sha256"))
                ?: Outbox.normalizeSha256(responseEtag)
            val append = when (val code = r.code) {
                206 -> {
                    observePcNameHeader(r)
                    if (Outbox.contentRangeStart(r.header("content-range")) != offset) return OutboxFetch.RangeRejected
                    if (ifRange != null) {
                        if (responseEtag != null && !Outbox.etagsMatch(ifRange, responseEtag)) return OutboxFetch.RangeRejected
                        if (headerSha != null && !Outbox.etagsMatch(ifRange, headerSha)) return OutboxFetch.RangeRejected
                    }
                    true
                }
                200 -> { observePcNameHeader(r); false }
                404, 410 -> return OutboxFetch.Gone
                416 -> return OutboxFetch.RangeRejected
                401, 403 -> throwAuthError(code, r.text())
                500 -> {
                    val text = r.text()
                    if (parseErrorCode(text) == "outbox_unavailable") throw OutboxUnavailable()
                    throw IOException("PC replied HTTP 500")
                }
                else -> {
                    val err = parseErrorCode(r.text())
                    throw IOException("PC replied HTTP $code${err?.let { " ($it)" } ?: ""}")
                }
            }
            (responseEtag ?: headerSha?.let { "\"$it\"" })?.let(onEtag)
            val rangeTotal = if (append) Outbox.contentRangeTotal(r.header("content-range")) else null
            var total = if (append) offset else 0L
            sink(append).use { out ->
                val buf = ByteArray(BUF)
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
                throw IOException("outbox download truncated ($total != $rangeTotal)")
            }
            return OutboxFetch.Done(total, headerSha)
        }
    }

    /**
     * Stores (`PUT /lan/v1/push`) or clears (`DELETE`, [registration] null) this phone's push-wake
     * registration on the PC. Returns false when the PC does not support push wake (404).
     */
    fun setPushRegistration(registration: LanPushRegistration?): Boolean {
        val r = if (registration == null) {
            http.exchange("DELETE", "/lan/v1/push", auth, 0)
        } else {
            val body = json.encodeToString(LanPushRegistration.serializer(), registration).toByteArray(Charsets.UTF_8)
            http.exchange("PUT", "/lan/v1/push", auth + ("Content-Type" to "application/json"), body.size.toLong()) { it.write(body) }
        }
        val code = r.code
        val text = if (code >= 400) r.text() else { r.close(); "" }
        return when (code) {
            200, 204 -> { observePcNameHeader(r); true }
            404, 405 -> false
            401, 403 -> throwAuthError(code, text)
            else -> {
                val err = parseErrorCode(text)
                throw IOException("PC replied HTTP $code${err?.let { " ($it)" } ?: ""}")
            }
        }
    }

    /** Tell the PC this item is safely on the phone. Idempotent; true once the PC has let go of it (204, or 404 = already gone). */
    fun ackOutbox(id: String): Boolean {
        require(Outbox.isValidId(id)) { "bad outbox id" }
        val r = http.exchange("POST", "/lan/v1/outbox/$id/ack", auth, 0)
        val code = r.code
        val text = if (code == 401 || code == 403 || code >= 400) r.text() else { r.close(); "" }
        return when (code) {
            200, 204, 404 -> { observePcNameHeader(r); true }
            401, 403 -> throwAuthError(code, text)
            500 -> if (parseErrorCode(text) == "outbox_unavailable") throw OutboxUnavailable() else throw IOException("PC replied HTTP 500")
            else -> {
                val err = parseErrorCode(text)
                throw IOException("PC replied HTTP $code${err?.let { " ($it)" } ?: ""}")
            }
        }
    }

    companion object {
        const val HEADER_PC_NAME = "x-cloudwind-pc-name"
        const val DEFAULT_EVENT_WAIT_SECS = 45
        const val MAX_EVENT_WAIT_SECS = 60
        private const val BUF = 256 * 1024
        private const val BEARER = "Bearer "

        /** Builds a pinned-certificate TLS [SSLSocketFactory] that trusts only [pinSha256Hex] (reusable across probes). */
        fun pinnedSslSocketFactory(pinSha256Hex: String): SSLSocketFactory = pinnedSslSocketFactory(setOf(pinSha256Hex))

        /** Trusts any of several computers. [identify] then tells which one has answered. */
        fun pinnedSslSocketFactory(pins: Set<String>): SSLSocketFactory {
            val accepted = pins.map { it.lowercase().toByteArray() }
            val tm = object : X509TrustManager {
                override fun checkClientTrusted(chain: Array<X509Certificate>, authType: String) =
                    throw CertificateException("no client auth")
                override fun checkServerTrusted(chain: Array<X509Certificate>, authType: String) {
                    val got = Crypto.hex(MessageDigest.getInstance("SHA-256").digest(chain[0].encoded))
                    if (accepted.none { MessageDigest.isEqual(got.toByteArray(), it) }) {
                        throw CertificateException("certificate does not match the paired PC")
                    }
                }
                override fun getAcceptedIssuers(): Array<X509Certificate> = emptyArray()
            }
            val ctx = SSLContext.getInstance("TLS")
            ctx.init(null, arrayOf(tm), SecureRandom())
            return ctx.socketFactory
        }

        /** The certificate fingerprint of the computer at this address, if [factory] accepts it. */
        fun identify(host: String, port: Int, factory: SSLSocketFactory, openSocket: () -> java.net.Socket, connectTimeoutMs: Int, readTimeoutMs: Int): String =
            openSocket().use { raw ->
                raw.connect(java.net.InetSocketAddress(host, port), connectTimeoutMs)
                raw.soTimeout = readTimeoutMs
                (factory.createSocket(raw, host, port, true) as javax.net.ssl.SSLSocket).use {
                    it.startHandshake()
                    sha256Hex(it.session.peerCertificates[0].encoded)
                }
            }

        /** Matches LAN_PROTOCOL.md: 1–128 printable ASCII bytes (`0x21..=0x7E`, no whitespace). */
        fun isValidClientId(raw: String): Boolean =
            raw.length in 1..128 && raw.all { it.code in 0x21..0x7E }
    }
}

class LanFinder(
    private val pin: String,
    private val token: String,
    private val port: Int,
    private val deviceName: String? = null,
    private val openSocket: () -> java.net.Socket = { java.net.Socket() },
) {
    fun find(candidates: List<String>, hintPort: Int? = null): LanClient? {
        for (host in candidates.distinct()) {
            val c = LanClient(host, hintPort ?: port, pin, token, deviceName = deviceName, openSocket = openSocket)
            if (c.hello()) return c
            c.close()
        }
        return null
    }
}


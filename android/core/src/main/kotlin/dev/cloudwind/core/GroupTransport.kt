package dev.cloudwind.core

import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import kotlinx.serialization.KSerializer
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

@Serializable private data class Challenge(val nonce: String)
@Serializable private data class SessionRequest(val id: String, val nonce: String, val sig: String, val member: DeviceMember)
@Serializable data class GroupSessionReply(val token: String, val expires_in: Long, val members: String = "", val accounts: String? = null, val hub: String? = null) {
    override fun toString() = "GroupSessionReply(expires_in=$expires_in)"
}

/** The token of one computer, renewed with a fresh challenge. It is never written to disk. */
class GroupSession(private val elapsedMs: () -> Long, private val open: () -> GroupSessionReply) {
    private var lease: GroupSessionReply? = null
    private var renewAt = 0L

    /** Digest of the device list of that computer when the session was opened. */
    @get:Synchronized val members: String? get() = lease?.members

    @get:Synchronized val metadata: GroupSessionReply? get() = lease

    @Synchronized fun token(): String {
        lease?.takeIf { elapsedMs() < renewAt }?.let { return it.token }
        val result = open()
        if (result.token.isBlank() || result.expires_in <= 0) throw IOException("Invalid device session")
        val lifetime = result.expires_in.coerceAtMost(86_400) * 1000
        lease = result
        renewAt = elapsedMs() + lifetime - minOf(60_000, lifetime / 10)
        return result.token
    }

    /** Only the token that was refused, not one another thread has obtained since. */
    @Synchronized fun expire(refused: String) {
        if (refused == lease?.token) lease = null
    }
}

/** [sign] gets the exact text of the protocol and returns a base64 signature. */
fun LanClient.openGroupSession(server: String, own: DeviceMember, sign: (String) -> String): GroupSessionReply {
    val challenge = call("POST", "/mesh/challenge", buildJsonObject { put("id", own.id) }.toString(), Challenge.serializer(), signedIn = false)
    if (runCatching { GroupIdentity.decode(challenge.nonce) }.getOrNull()?.size != 32) throw IOException("Invalid device challenge")
    val request = SessionRequest(own.id, challenge.nonce, sign(GroupIdentity.sessionInput(server, own.id, challenge.nonce)), own)
    return call("POST", "/mesh/session", groupJson.encodeToString(SessionRequest.serializer(), request), GroupSessionReply.serializer(), signedIn = false)
}

/** Turns an existing pairing into a membership. Null from a computer that only has the older protocol. */
fun LanClient.upgradeGroup(key: String, name: String): LanPairReply? = try {
    val request = buildJsonObject {
        put("key", key)
        put("os", "android")
        put("name", name)
    }
    call("POST", "/mesh/upgrade", request.toString(), LanPairReply.serializer())
} catch (_: ShelfSyncUnsupported) {
    null
}

fun LanClient.exchangeMembers(members: List<DeviceMember>): List<DeviceMember> =
    exchangeMembers(MemberList(members)).members

fun LanClient.exchangeMembers(exchange: MemberList): MemberList =
    call("POST", "/mesh/members", groupJson.encodeToString(MemberList.serializer(), exchange), MemberList.serializer())

/** Collections are switched off for this phone on that computer. The phone remains one of the devices. */
class CollectionsOff : IOException("Collections are off on this computer")

/** The computer cannot read a page. Sending the same again would not help. */
class LibraryPageRefused : IOException("Collections page refused")

/** One computer as seen by [LibrarySync]. */
interface LibraryRemote {
    val id: String
    fun pull(cursor: String?): LibraryPage
    /** Hashes of files the computer still needs. */
    fun push(page: LibraryPage): List<String>
    fun has(original: LocalOriginal): Boolean
    /** True when the computer verified the complete file. */
    fun upload(original: LocalOriginal, shouldStop: () -> Boolean): Boolean
    fun text(item: ShelfItem, maxBytes: Int): String?
}

class LanLibraryRemote(private val lan: LanClient, override val id: String, private val open: (LocalOriginal) -> InputStream) : LibraryRemote {
    override fun pull(cursor: String?): LibraryPage {
        val query = cursor?.let { "?since=${ShelfSync.urlEncode(it)}" }.orEmpty()
        return LibraryPage.parse(library("GET", "/peer/library$query"))
    }

    override fun push(page: LibraryPage): List<String> {
        val reply = library("POST", "/peer/library", libraryJson.encodeToString(LibraryPage.serializer(), page))
        return runCatching { libraryJson.decodeFromString(LibraryReceipt.serializer(), reply) }
            .getOrElse { throw IOException("Invalid collections reply") }.want
    }

    private fun library(method: String, path: String, body: String? = null): String {
        val (code, text) = lan.exchangeText(method, path, body)
        return when (code) {
            200 -> text
            400 -> if (method == "POST") throw LibraryPageRefused() else throw IOException("Collections request refused")
            403 -> throw CollectionsOff()
            404, 405, 501 -> throw ShelfSyncUnsupported()
            else -> throw IOException("Collections request failed (HTTP $code)")
        }
    }

    override fun has(original: LocalOriginal): Boolean {
        val last = original.size - 1
        val range = if (last < 0) emptyList() else listOf("Range" to "bytes=$last-")
        lan.http.exchange("GET", blobPath(original.uid, original.sha256), lan.auth + range).use { reply ->
            if (reply.code == 401) lan.throwAuthError(reply.code, reply.text())
            return reply.code == 206 || last < 0 && reply.code == 200
        }
    }

    override fun upload(original: LocalOriginal, shouldStop: () -> Boolean): Boolean {
        var offset = 0L
        repeat(4) {
            val path = blobPath(original.uid, original.sha256) + "&size=${original.size}&offset=$offset"
            val reply = lan.http.exchange("PUT", path, lan.auth, original.size - offset) { out ->
                open(original).use { copy(it, out, offset, original.size, shouldStop) }
            }
            val body = reply.text()
            when (reply.code) {
                200, 201, 204 -> return true
                202, 409 -> {
                    val have = runCatching { libraryJson.decodeFromString(BlobProgress.serializer(), body).have }.getOrDefault(0)
                    if (have !in 0..original.size) return false
                    offset = have
                }
                401 -> lan.throwAuthError(reply.code, body)
                403 -> throw CollectionsOff()
                // The computer has not noticed yet that the connection before this one broke off.
                423 -> throw IOException("The computer is still busy with this file")
                // Not wanted any more, or the file here is damaged. Neither improves by repeating it now.
                else -> return false
            }
        }
        return false
    }

    private fun copy(input: InputStream, out: OutputStream, offset: Long, size: Long, shouldStop: () -> Boolean) {
        var skipped = 0L
        while (skipped < offset) {
            val n = input.skip(offset - skipped)
            if (n <= 0) throw IOException("Incomplete local file")
            skipped += n
        }
        val buffer = ByteArray(ShelfSync.BUF)
        var left = size - offset
        while (left > 0) {
            if (shouldStop()) throw UploadInterrupted()
            val n = input.read(buffer, 0, minOf(left, buffer.size.toLong()).toInt())
            if (n < 0) throw IOException("Incomplete local file")
            out.write(buffer, 0, n)
            left -= n
        }
    }

    override fun text(item: ShelfItem, maxBytes: Int): String? {
        val hash = item.sha256 ?: return null
        lan.http.exchange("GET", blobPath(item.id, hash), lan.auth).use { reply ->
            if (reply.code == 401) lan.throwAuthError(reply.code, reply.text())
            if (reply.code != 200) return null
            if ((reply.header("content-length")?.toLongOrNull() ?: Long.MAX_VALUE) > maxBytes) return null
            val bytes = reply.body.readBytes()
            return if (sha256Hex(bytes) == hash) String(bytes) else null
        }
    }
}

@Serializable private data class BlobProgress(val have: Long = 0)

/** The item says which shared collection allows this phone to have the file. */
private fun blobPath(uid: String, sha256: String): String {
    require(isHex(sha256, 64))
    return "/lan/v1/peer/blob/$sha256?item=${ShelfSync.urlEncode(uid)}"
}

/** Downloads a shared file by its content hash, resuming at [offset]. */
fun LanClient.fetchLibraryBlob(
    uid: String,
    sha256: String,
    offset: Long,
    sink: (append: Boolean) -> OutputStream,
    shouldStop: () -> Boolean = { false },
    onBytes: (Long) -> Unit = {},
): ShelfFileFetch = fetchFile(blobPath(uid, sha256), offset, sink, shouldStop, onBytes, ifRange = "\"$sha256\"")

internal fun LanClient.exchangeText(method: String, path: String, payload: String? = null, signedIn: Boolean = true): Pair<Int, String> {
    val bytes = payload?.toByteArray()
    val headers = (if (signedIn) (if (path == "/mesh/members") groupAuth else auth) else emptyList()) +
        if (bytes == null) emptyList() else listOf("Content-Type" to "application/json")
    val response = http.exchange(method, "/lan/v1$path", headers, bytes?.size?.toLong() ?: -1, body = bytes?.let { data -> { it.write(data) } })
    val text = response.text()
    if (response.code == 401) throwAuthError(response.code, text, signedIn)
    return response.code to text
}

private fun <T> LanClient.call(method: String, path: String, payload: String, type: KSerializer<T>, signedIn: Boolean = true): T {
    val (code, text) = exchangeText(method, path, payload, signedIn)
    when (code) {
        200, 201 -> Unit
        403 -> throwAuthError(code, text)
        404, 405, 501 -> throw ShelfSyncUnsupported()
        else -> throw IOException("Device request failed (HTTP $code)")
    }
    return runCatching { groupJson.decodeFromString(type, text) }.getOrElse { throw IOException("Invalid device reply") }
}

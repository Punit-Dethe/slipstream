package dev.cloudwind.core

import java.io.IOException
import java.io.InputStream
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

@Serializable private data class Challenge(val nonce: String)
@Serializable private data class ChallengeRequest(val id: String)
@Serializable private data class SessionRequest(val id: String, val nonce: String, val sig: String, val member: DeviceMember)
@Serializable data class GroupSessionReply(val token: String, val expires_in: Long, val members: String) {
    override fun toString() = "GroupSessionReply(expires_in=$expires_in)"
}

/** A fresh challenge is required for each renewal. No bearer token is written to disk. */
class GroupSession(
    private val open: () -> GroupSessionReply,
    private val elapsedMs: () -> Long,
) {
    private var lease: GroupSessionReply? = null
    private var renewAt = 0L

    @Synchronized fun token(): String {
        lease?.takeIf { elapsedMs() < renewAt }?.let { return it.token }
        val result = open()
        if (result.token.isBlank() || result.expires_in <= 0) throw IOException("Invalid device session")
        lease = result
        val lifetime = result.expires_in.coerceAtMost(86_400) * 1000
        renewAt = elapsedMs() + lifetime - minOf(60_000, lifetime / 10)
        return result.token
    }

    @Synchronized fun expire() { renewAt = 0L; lease = null }
}

fun LanClient.openGroupSession(server: String, own: DeviceMember, sign: (ByteArray) -> ByteArray): GroupSessionReply {
    val challenge = groupJson<Challenge>("POST", "/mesh/challenge", libraryJson.encodeToString(ChallengeRequest.serializer(), ChallengeRequest(own.id)), false)
    val nonce = runCatching { GroupIdentity.decode(challenge.nonce) }.getOrNull()
    if (nonce?.size != 32) throw IOException("Invalid device challenge")
    val message = GroupIdentity.sessionMessage(server, own.id, challenge.nonce)
    val request = SessionRequest(own.id, challenge.nonce, GroupIdentity.encode(sign(message.toByteArray())), own)
    return groupJson("POST", "/mesh/session", libraryJson.encodeToString(SessionRequest.serializer(), request), false)
}

fun LanClient.upgradeGroup(key: String, name: String): LanPairReply? = try {
    groupJson("POST", "/mesh/upgrade", buildJsonObject {
        put("key", key)
        put("os", "android")
        put("name", name)
    }.toString())
} catch (_: ShelfSyncUnsupported) {
    null
}

fun LanClient.exchangeMembers(members: List<DeviceMember>): List<DeviceMember> =
    groupJson<MemberList>("POST", "/mesh/members", libraryJson.encodeToString(MemberList.serializer(), MemberList(members))).members

fun LanClient.pullLibrary(cursor: String?): LibraryPage = groupJson(
    "GET", "/peer/library" + (cursor?.let { "?since=${ShelfSync.urlEncode(it)}" } ?: ""),
)

fun LanClient.pushLibrary(page: LibraryPage): LibraryReceipt = groupJson(
    "POST", "/peer/library", libraryJson.encodeToString(LibraryPage.serializer(), page),
)

private inline fun <reified T> LanClient.groupJson(method: String, path: String, payload: String? = null, authenticated: Boolean = true): T {
    val bytes = payload?.toByteArray()
    val headers = (if (authenticated) auth else emptyList()) +
        if (bytes == null) emptyList() else listOf("Content-Type" to "application/json")
    val response = http.exchange(method, "/lan/v1$path", headers, bytes?.size?.toLong() ?: -1,
        body = bytes?.let { data -> { out -> out.write(data) } })
    val body = response.text()
    when (response.code) {
        401, 403 -> throwAuthError(response.code, body)
        404, 405, 501 -> throw ShelfSyncUnsupported()
    }
    if (response.code !in 200..299) throw IOException("Device request failed (HTTP ${response.code})")
    return try {
        libraryJson.decodeFromString<T>(body)
    } catch (_: IllegalArgumentException) {
        throw IOException("Invalid device response")
    }
}

fun LanClient.uploadLibraryBlob(
    hash: String, size: Long, offset: Long, source: (Long) -> InputStream, shouldStop: () -> Boolean,
): Long {
    require(Outbox.normalizeSha256(hash) == hash && offset in 0..size)
    val response = http.exchange("PUT", "/lan/v1/peer/blob/$hash?size=$size&offset=$offset", auth, size - offset) { out ->
        source(offset).use { input ->
            val buffer = ByteArray(64 * 1024)
            var remaining = size - offset
            while (remaining > 0) {
                if (shouldStop()) throw UploadInterrupted()
                val read = input.read(buffer, 0, minOf(remaining, buffer.size.toLong()).toInt())
                if (read < 0) throw IOException("Incomplete local file")
                out.write(buffer, 0, read)
                remaining -= read
            }
        }
    }
    val body = response.text()
    return when (response.code) {
        200, 201, 204 -> size
        202, 409 -> libraryJson.decodeFromString(BlobProgress.serializer(), body).have.coerceIn(0, size)
        401, 403 -> throwAuthError(response.code, body)
        else -> throw IOException("Device refused file (HTTP ${response.code})")
    }
}

@Serializable private data class BlobProgress(val have: Long)

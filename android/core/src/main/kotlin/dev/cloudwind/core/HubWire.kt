package dev.cloudwind.core

import java.net.URI
import java.security.SecureRandom
import java.util.Base64
import javax.crypto.Cipher
import javax.crypto.Mac
import javax.crypto.spec.GCMParameterSpec
import javax.crypto.spec.SecretKeySpec
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive

internal object HubWire {
    const val FRAME_LIMIT = 256 * 1024
    const val RECORD_LIMIT = 180_000
    const val PREFIX = "slipstream/v1/hub/"
    const val KEY_LIMIT = 4096
    val random = SecureRandom()
    private val keyPath = Regex(Regex.escape(PREFIX) + "([0-9a-f]{8})-[0-9a-f]{32}\\.json")

    fun endpoint(config: String, allowLocal: Boolean = false): URI? = runCatching {
        val base = URI(config.trim())
        val scheme = when (base.scheme) {
            "https", "wss" -> "wss"
            "http", "ws" -> if (allowLocal && base.host == "localhost") "ws" else return null
            else -> return null
        }
        if (base.host == null || base.rawUserInfo != null || base.rawQuery != null || base.rawFragment != null ||
            base.port !in -1..65535 || base.port == 0) return null
        URI("$scheme://${base.rawAuthority}${base.rawPath.trimEnd('/')}/v1/connect")
    }.getOrNull()

    fun generation(path: String): Long? = keyPath.matchEntire(path)?.groupValues?.get(1)?.toLong(16)
    /**
     * The number of a key is at most the seconds since 1970 at the [latest] time that counts. Every
     * device has the same limit, and it always leaves room for the next key.
     */
    fun counts(path: String, latest: Long) = generation(path)?.let { it in 1..latest / 1000 } == true
    fun keyPath(generation: Long) = "$PREFIX${generation.toString(16).padStart(8, '0')}-${randomId()}.json"

    @Serializable private class Key(val v: Int, val key: String)

    fun key(body: ByteArray): ByteArray? = runCatching {
        if (body.size > KEY_LIMIT) return null
        val value = libraryJson.decodeFromString(Key.serializer(), body.decodeToString(throwOnInvalidSequence = true))
        GroupIdentity.decode(value.key).takeIf { value.v == 1 && it.size == 32 && GroupIdentity.encode(it) == value.key }
    }.getOrNull()

    fun keyBody(key: ByteArray) = libraryJson.encodeToString(Key.serializer(), Key(1, GroupIdentity.encode(key))).toByteArray()

    @Serializable class Packet(
        val t: String,
        val v: Int? = null,
        val now: Long? = null,
        val online: List<String> = emptyList(),
        val id: String? = null,
        val from: String? = null,
        val to: String? = null,
        val b: String? = null,
    )

    @Serializable class Note(
        val k: String,
        val collections: List<LibraryCollection> = emptyList(),
        val items: List<LibraryItem> = emptyList(),
        val keys: List<String> = emptyList(),
        val members: List<DeviceMember> = emptyList(),
        val accounts: Map<String, Field<String?>> = emptyMap(),
        val backup: Boolean = false,
    ) {
        /** With [groupJson]: other devices refuse a member without its `addrs` and `port`. */
        fun encode() = groupJson.encodeToString(serializer(), this)
    }

    fun packet(text: String) = runCatching { libraryJson.decodeFromString(Packet.serializer(), text) }.getOrNull()
    fun note(text: String) = runCatching { libraryJson.decodeFromString(Note.serializer(), text) }.getOrNull()

    fun message(sealed: String, to: String? = null) = JsonObject(buildMap {
        put("t", JsonPrimitive("msg"))
        put("b", JsonPrimitive(sealed))
        if (to != null) put("to", JsonPrimitive(to))
    }).toString()

    fun objectKey(key: String): Boolean = StateKey.parse(key) != null || Introduction.writer(key) != null ||
        generation(key) != null || listOf(CloudWire.BLOB, CloudWire.THUMB).any { key.startsWith(it) && isHex(key.removePrefix(it), 64) }
}

internal class HubKey(key: ByteArray) {
    val secret = Base64.getUrlEncoder().withoutPadding().encodeToString(derive(key, "room"))
    private val sealKey = SecretKeySpec(derive(key, "seal"), "AES")

    private val addressKey = SecretKeySpec(key, "HmacSHA256")
    fun address(device: String) = hexOf(derive(addressKey, "device\n$device").copyOf(16))

    fun seal(from: String, to: String?, plain: String, nonce: ByteArray = ByteArray(12).also(HubWire.random::nextBytes)): String {
        val cipher = cipher(Cipher.ENCRYPT_MODE, from, to, nonce)
        return GroupIdentity.encode(nonce + cipher.doFinal(plain.toByteArray()))
    }

    fun open(from: String, to: String?, body: String): String? = runCatching {
        val bytes = GroupIdentity.decode(body)
        if (bytes.size !in 28..(HubWire.RECORD_LIMIT + 28)) return null
        cipher(Cipher.DECRYPT_MODE, from, to, bytes.copyOf(12)).doFinal(bytes, 12, bytes.size - 12).decodeToString(throwOnInvalidSequence = true)
    }.getOrNull()

    private fun cipher(mode: Int, from: String, to: String?, nonce: ByteArray) = Cipher.getInstance("AES/GCM/NoPadding").apply {
        init(mode, sealKey, GCMParameterSpec(128, nonce))
        updateAAD("slipstream-hub/1\n$from\n${to ?: "*"}".toByteArray())
    }

    companion object {
        internal fun derive(key: ByteArray, label: String) = derive(SecretKeySpec(key, "HmacSHA256"), label)
        private fun derive(key: SecretKeySpec, label: String) = Mac.getInstance("HmacSHA256").run {
            init(key)
            doFinal("slipstream-hub/1 $label".toByteArray())
        }
    }
}

package dev.cloudwind.core

import java.io.IOException
import java.util.Base64
import javax.crypto.Cipher
import javax.crypto.Mac
import javax.crypto.spec.GCMParameterSpec
import javax.crypto.spec.SecretKeySpec
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.JsonObject

/** A scanned invitation already carries its random credential, so the phone uses no typed code exchange. */
object ScanEnrollment {
    private const val MIN_CLEAR_JSON = 40

    @Serializable private data class Request(val k: String = "pair", val body: LanPairRequest)
    @Serializable private data class Reply(val k: String, val status: Int, val body: JsonObject)

    internal fun roomSecret(meeting: String): String =
        Base64.getUrlEncoder().withoutPadding().encodeToString(hmac("slipstream-add/1", "room\n$meeting"))

    internal fun mdnsAddMarker(secret: String): String = sha256Hex(secret.toByteArray()).take(16)

    internal fun scanSealKey(offer: String): ByteArray = hmac(offer, "slipstream-add/1 seal")

    internal fun encodeClear(json: String): String {
        val raw = json.toByteArray(Charsets.UTF_8)
        val padded = if (raw.size >= MIN_CLEAR_JSON) raw else raw + ByteArray(MIN_CLEAR_JSON - raw.size) { ' '.code.toByte() }
        return GroupIdentity.encode(byteArrayOf(0) + padded)
    }

    internal fun decodeClear(encoded: String): String? = runCatching {
        val bytes = GroupIdentity.decode(encoded)
        if (bytes.size !in (MIN_CLEAR_JSON + 1)..(HubWire.RECORD_LIMIT + 1) || bytes.first() != 0.toByte()) return null
        bytes.copyOfRange(1, bytes.size).decodeToString(throwOnInvalidSequence = true).trimEnd()
    }.getOrNull()

    internal fun sealType2(
        offer: String,
        from: String,
        to: String?,
        plain: ByteArray,
        nonce: ByteArray = ByteArray(12).also(HubWire.random::nextBytes),
    ): String {
        val seal = SecretKeySpec(scanSealKey(offer), "AES")
        val encrypted = cipher(Cipher.ENCRYPT_MODE, seal, nonce, from, to ?: "*").doFinal(plain)
        return GroupIdentity.encode(byteArrayOf(2) + nonce + encrypted)
    }

    internal fun openType2(offer: String, from: String, to: String?, encoded: String): ByteArray? =
        openType2WithKey(SecretKeySpec(scanSealKey(offer), "AES"), from, to ?: "*", encoded)

    suspend fun throughHub(
        config: String,
        pairing: Pairing,
        name: String,
        push: LanPushRegistration?,
        key: String,
        list: DeviceList?,
        allowLocal: Boolean = false,
        connector: HubConnector = HubConnector { url, secret, addr -> HubWebSocket(url, secret, addr) },
        timeoutMs: Long = 6_000L,
        retryMs: Long = 500L,
    ): LanPairReply? = coroutineScope {
        val meeting = pairing.meeting ?: return@coroutineScope null
        val offer = pairing.pairToken ?: return@coroutineScope null
        val url = HubWire.endpoint(config, allowLocal = allowLocal) ?: return@coroutineScope null
        val room = roomSecret(meeting)
        val seal = SecretKeySpec(scanSealKey(offer), "AES")
        val address = hexOf(ByteArray(16).also(HubWire.random::nextBytes))
        val socket = connector.socket(url, room, address)
        val closer = launch(start = CoroutineStart.UNDISPATCHED) {
            try { awaitCancellation() } finally { socket.close() }
        }
        val deadline = launch { delay(timeoutMs); socket.close() }
        try {
            val payload = LanPairRequest(
                offer, name.trim().take(64).takeIf(String::isNotEmpty), push, key, "phone", "android",
                list?.records, list?.accounts.orEmpty(),
            )
            // The relay and local routes redeem the same request. Retries keep its bytes and nonce.
            val plain = groupJson.encodeToString(Request.serializer(), Request("pair", payload)).toByteArray()
            if (plain.size > HubWire.RECORD_LIMIT) return@coroutineScope null
            val nonce = ByteArray(12).also(HubWire.random::nextBytes)
            val encrypted = try {
                cipher(Cipher.ENCRYPT_MODE, seal, nonce, address, "*").doFinal(plain)
            } finally { plain.fill(0) }
            val frame = HubWire.message(GroupIdentity.encode(byteArrayOf(2) + nonce + encrypted))
            withContext(Dispatchers.IO) {
                socket.open()
                val hello = HubWire.packet(socket.receive())
                if (hello?.t != "hello" || hello.v != 1) throw IOException("Invalid enrollment greeting")
            }
            val repeat = launch(Dispatchers.IO) {
                try {
                    while (true) {
                        socket.send(frame)
                        delay(retryMs)
                    }
                } catch (_: IOException) { socket.close() }
            }
            try {
                withContext(Dispatchers.IO) {
                    while (true) {
                        val packet = HubWire.packet(socket.receive()) ?: continue
                        val from = packet.from?.takeIf { isHex(it, 32) && it != address } ?: continue
                        if (packet.t != "msg" || packet.to != address) continue
                        val reply = packet.b?.let { decode(it, seal, from, address) } ?: continue
                        if (reply.k != "paired") continue
                        when (reply.status) {
                            200 -> return@withContext groupJson.decodeFromString(LanPairReply.serializer(), reply.body.toString())
                            409 -> throw LanPairConflict()
                            410, 401 -> throw LanInvalidPairToken()
                            else -> throw IOException("The computer couldn't add this phone.")
                        }
                    }
                    @Suppress("UNREACHABLE_CODE")
                    null
                }
            } finally { repeat.cancel() }
        } catch (error: LanPairConflict) { throw error }
        catch (error: LanInvalidPairToken) { throw error }
        catch (_: IOException) { null }
        finally {
            deadline.cancel()
            closer.cancel()
        }
    }

    private fun openType2WithKey(key: SecretKeySpec, from: String, to: String, encoded: String): ByteArray? = runCatching {
        val bytes = GroupIdentity.decode(encoded)
        if (bytes.size !in 29..(HubWire.RECORD_LIMIT + 29) || bytes.first() != 2.toByte()) return null
        val nonce = bytes.copyOfRange(1, 13)
        cipher(Cipher.DECRYPT_MODE, key, nonce, from, to).doFinal(bytes, 13, bytes.size - 13)
    }.getOrNull()

    private fun decode(encoded: String, key: SecretKeySpec, from: String, to: String): Reply? = runCatching {
        val plain = openType2WithKey(key, from, to, encoded) ?: return null
        try { groupJson.decodeFromString(Reply.serializer(), plain.decodeToString(throwOnInvalidSequence = true)) }
        finally { plain.fill(0) }
    }.getOrNull()

    private fun hmac(key: String, label: String) = Mac.getInstance("HmacSHA256").run {
        init(SecretKeySpec(key.toByteArray(), "HmacSHA256"))
        doFinal(label.toByteArray())
    }

    private fun cipher(mode: Int, key: SecretKeySpec, nonce: ByteArray, from: String, to: String) =
        Cipher.getInstance("AES/GCM/NoPadding").apply {
            init(mode, key, GCMParameterSpec(128, nonce))
            updateAAD("slipstream-add/1\n$from\n$to".toByteArray())
        }
}

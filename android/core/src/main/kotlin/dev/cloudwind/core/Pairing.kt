package dev.cloudwind.core

import java.util.Base64
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.decodeFromJsonElement
import kotlinx.serialization.json.intOrNull
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive

/** What the PC shows as a QR code: `cloudwind://pair/<base64url(json)>`. */
data class Pairing(
    val key: ByteArray? = null,
    /** SHA-256 of the PC's LAN certificate and its port; from the pairing code. */
    val lanFingerprint: String? = null,
    val lanPort: Int? = null,
    /** Single-use pairing token from the QR, exchanged once over LAN for [deviceId] + [lanToken]. */
    val pairToken: String? = null,
    /** Stable per-phone id assigned by the PC after enrollment. */
    val deviceId: String? = null,
    /** Per-phone LAN bearer token assigned by the PC (replaces shared HMAC(key) when present). */
    val lanToken: String? = null,
    /** Friendly name of the paired PC, from QR or LAN hello. */
    val pcName: String? = null,
    /** Optional candidate LAN IPs advertised in the QR for immediate first-time enrollment. */
    val lanAddrs: List<String> = emptyList(),
    val meeting: String? = null,
) {

    /** Token to send in `Authorization: Bearer ...` on the LAN link. */
    fun effectiveLanToken(): String? = lanToken?.takeIf { it.isNotEmpty() } ?: key?.let(::lanAuthToken)

    override fun equals(other: Any?) =
        other is Pairing && key.contentEquals(other.key) &&
            lanFingerprint == other.lanFingerprint && lanPort == other.lanPort &&
            pairToken == other.pairToken && deviceId == other.deviceId &&
            lanToken == other.lanToken && pcName == other.pcName && lanAddrs == other.lanAddrs && meeting == other.meeting
    override fun hashCode() = key.contentHashCode()
    override fun toString() = "Pairing(deviceId=$deviceId, pcName=$pcName)" // never print keys or tokens

    @Serializable
    private data class LegacyPayload(
        val key: String,
        val fp: String? = null, val port: Int? = null,
        val pair_token: String? = null, val pc_name: String? = null, val addrs: List<String>? = null,
    )

    @Serializable
    private data class CompactPayload(
        @SerialName("f") val fingerprint: String,
        @SerialName("t") val offer: String,
        @SerialName("n") val name: String? = null,
        @SerialName("p") val port: Int = 47615,
        @SerialName("a") val addresses: String = "",
        @SerialName("k") val key: String? = null,
        @SerialName("m") val meeting: String? = null,
    )

    companion object {
        private const val PREFIX = "cloudwind://pair/"
        private val json = Json { ignoreUnknownKeys = true }

        private val base64 = Base64.getUrlDecoder()

        private fun pcName(name: String?): String? = name?.trim()?.take(64)?.takeIf { it.isNotEmpty() }

        private fun parseLegacy(p: LegacyPayload): Pairing? {
            val key = base64.decode(p.key)
            val fingerprint = p.fp?.lowercase()?.takeIf { it.matches(Regex("^[0-9a-f]{64}$")) }
            val port = p.port?.takeIf { it in 1..65535 }
            val offer = p.pair_token?.trim()?.takeIf { it.isNotEmpty() }
            if (key.size != 32 || fingerprint == null || port == null) return null
            return Pairing(
                key, lanFingerprint = fingerprint, lanPort = port, pairToken = offer,
                pcName = pcName(p.pc_name),
                lanAddrs = p.addrs.orEmpty().map { it.trim() }.filter { it.isNotEmpty() }.distinct(),
            )
        }

        private val CROCKFORD = "0123456789ABCDEFGHJKMNPQRSTVWXYZ"

        /** Normalizes a typed 8-character add-device code per docs/ADD_DEVICE.md, or returns null. */
        fun normalizeAddCode(raw: String): String? {
            val out = StringBuilder(8)
            for (ch in raw) {
                if (ch == '-' || ch == ' ' || ch == '\t' || ch == '\r' || ch == '\n' || ch == '\u000B' || ch == '\u000C') continue
                val mapped = when (val u = ch.uppercaseChar()) {
                    'O' -> '0'
                    'I', 'L' -> '1'
                    else -> u
                }
                if (mapped !in CROCKFORD) return null
                out.append(mapped)
            }
            return out.toString().takeIf { it.length == 8 }
        }

        private fun parseCompact(p: CompactPayload, current: Boolean = false): Pairing? {
            val fingerprint = base64.decode(p.fingerprint)
            val addresses = base64.decode(p.addresses)
            val validOffer = if (current) {
                p.offer.isNotEmpty() && p.offer.none(Char::isWhitespace) &&
                    base64.decode(p.offer).size >= 16 &&
                    p.meeting?.matches(Regex("^[0-9ABCDEFGHJKMNPQRSTVWXYZ]{4}$")) == true
            } else {
                base64.decode(p.offer).size == 16
            }
            if (fingerprint.size != 32 || !validOffer ||
                p.port !in 1..65535 || addresses.size % 4 != 0
            ) return null

            val key = p.key?.let(base64::decode)

            return Pairing(
                key, lanFingerprint = fingerprint.joinToString("") { "%02x".format(it) },
                lanPort = p.port, pairToken = p.offer, pcName = pcName(p.name), meeting = p.meeting.takeIf { current },
                lanAddrs = addresses.asList().chunked(4).map { octets ->
                    octets.joinToString(".") { (it.toInt() and 0xff).toString() }
                }.distinct(),
            )
        }

        /** Returns null if `text` isn't a usable pairing code. */
        fun parse(text: String): Pairing? = try {
            val t = text.trim()
            if (!t.startsWith(PREFIX)) null else {
                val raw = String(base64.decode(t.removePrefix(PREFIX)), Charsets.UTF_8)
                val payload = json.parseToJsonElement(raw).jsonObject
                val version = payload["v"]?.jsonPrimitive
                when (if (version == null) 1 else version.intOrNull) {
                    1 -> parseLegacy(json.decodeFromJsonElement<LegacyPayload>(payload))
                    2 -> parseCompact(json.decodeFromJsonElement<CompactPayload>(payload))
                    3 -> parseCompact(json.decodeFromJsonElement<CompactPayload>(payload), current = true)
                    else -> null
                }
            }
        } catch (e: Exception) {
            null
        }
    }
}

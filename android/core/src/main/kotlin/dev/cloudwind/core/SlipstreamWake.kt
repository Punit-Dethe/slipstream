package dev.cloudwind.core

import java.security.MessageDigest
import kotlinx.serialization.EncodeDefault
import kotlinx.serialization.ExperimentalSerializationApi
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive

/**
 * What the phone hands the PC so the PC can ask the slipstream-wake relay to wake it
 * (`POST /lan/v1/pair` `push`, or `PUT /lan/v1/push`). See docs/LAN_PROTOCOL.md.
 */
@Serializable
data class LanPushRegistration(
    @OptIn(ExperimentalSerializationApi::class) @EncodeDefault
    val v: Int = SlipstreamWake.PROTOCOL_VERSION,
    val fcm_token: String,
    val ticket: String,
) {
    override fun toString() = "LanPushRegistration(v=$v)" // never print the token or ticket
}

/** Pure helpers for Slipstream push wake (docs/PUSH_WAKE_SETUP.md). No Android APIs. */
object SlipstreamWake {
    const val PROTOCOL_VERSION = 1

    private val json = Json { ignoreUnknownKeys = true }
    private val tokenChars = Regex("^[A-Za-z0-9_:.\\-]+$")
    private val ticketChars = Regex("^[A-Za-z0-9_-]{43}$")
    private val pcIdChars = Regex("^[A-Za-z0-9_-]{1,64}$")

    /** Same rules as the relay and the PC (`PushRegistration::new`). */
    fun isValidFcmToken(token: String?): Boolean =
        token != null && token.length in 20..4096 && tokenChars.matches(token)

    fun isValidTicket(ticket: String?): Boolean = ticket != null && ticketChars.matches(ticket)

    /**
     * True when an FCM data message is a Slipstream wake for this pairing. `p` is the PC-assigned
     * device id; a legacy pairing without a device id accepts any well-formed wake.
     */
    fun isWakeFor(data: Map<String, String>, deviceId: String?): Boolean {
        if (data["t"] != "wake") return false
        val pc = data["p"] ?: return false
        if (!pcIdChars.matches(pc)) return false
        return deviceId.isNullOrEmpty() || deviceId == pc
    }

    /**
     * Fingerprint of what the PC should currently hold for this phone (`null` registration =
     * "nothing"). The phone re-sends whenever this differs from what it last confirmed.
     */
    fun registrationKey(deviceId: String?, registration: LanPushRegistration?): String {
        val raw = if (registration == null) {
            "none\n${deviceId.orEmpty()}"
        } else {
            "v${registration.v}\n${deviceId.orEmpty()}\n${registration.fcm_token}\n${registration.ticket}"
        }
        return Crypto.hex(MessageDigest.getInstance("SHA-256").digest(raw.toByteArray(Charsets.UTF_8)))
    }

    /** `https://…` relay base URL without a trailing slash, or null when push wake is not built in. */
    fun normalizeRelayUrl(raw: String?): String? {
        val url = raw?.trim()?.trimEnd('/') ?: return null
        if (url.isEmpty() || url.length > 512 || url.any { it.isWhitespace() || it.isISOControl() }) return null
        val lower = url.lowercase()
        val ok = lower.startsWith("https://") || lower.startsWith("http://127.0.0.1") || lower.startsWith("http://localhost")
        return url.takeIf { ok }
    }

    /** Body for `POST <relay>/v1/register`. */
    fun registerRequestBody(fcmToken: String): String =
        json.encodeToString(RegisterRequest.serializer(), RegisterRequest(fcmToken))

    /** The ticket from a `/v1/register` reply, or null if the reply is unusable. */
    fun parseTicket(body: String): String? = try {
        val obj = json.parseToJsonElement(body).jsonObject
        obj["ticket"]?.jsonPrimitive?.content?.takeIf(::isValidTicket)
    } catch (_: Exception) {
        null
    }

    @Serializable
    private data class RegisterRequest(val token: String)
}

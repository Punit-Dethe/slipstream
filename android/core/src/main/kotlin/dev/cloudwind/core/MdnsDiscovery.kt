package dev.cloudwind.core

import java.net.Inet4Address
import java.net.InetAddress
import java.security.MessageDigest

/** A candidate LAN `(host, port)` endpoint for reaching the paired PC. */
data class LanEndpoint(
    val host: String,
    val port: Int,
)

/** A resolved `_slipstream._tcp` mDNS service matching the paired PC's pinned fingerprint. */
data class MdnsEndpoint(
    val host: String,
    val port: Int,
    val deviceId: String,
    val pcName: String? = null,
)

/**
 * Pure mDNS discovery matching and address-extraction helpers (no Android types, JVM-tested).
 *
 * Contract (`docs/DEVICE_SYNC.md` — Identity and discovery):
 *  - Service type: `_slipstream._tcp` (`.local.`)
 *  - TXT `id`: lowercase 64-char hex SHA-256 of the PC's LAN certificate (same as pinned fingerprint)
 *  - TXT `n`: optional UTF-8 PC display name (<= 63 bytes)
 *  - SRV port: LAN port; A records: filtered private IPv4 addresses.
 *
 * mDNS data is only a hint; callers must still connect over pinned TLS and verify `/lan/v1/hello`.
 */
object MdnsDiscovery {
    const val SERVICE_TYPE = "_slipstream._tcp."
    const val SERVICE_TYPE_BARE = "_slipstream._tcp"
    const val RACE_GRACE_MS = 2_000L

    private val FINGERPRINT_HEX = Regex("^[0-9a-fA-F]{64}$")

    fun normalizeServiceType(raw: String?): String =
        raw?.trim()?.trim('.')?.lowercase().orEmpty()

    fun matchesServiceType(raw: String?): Boolean =
        normalizeServiceType(raw) == SERVICE_TYPE_BARE

    fun normalizeFingerprint(raw: String?): String? {
        val clean = raw?.trim() ?: return null
        return if (FINGERPRINT_HEX.matches(clean)) clean.lowercase() else null
    }

    /** Extracts and validates the 64-hex `id` attribute from DNS-SD TXT records. */
    fun parseTxtId(attributes: Map<String, ByteArray?>): String? {
        val rawBytes = attributes["id"]
            ?: attributes.entries.firstOrNull { it.key.equals("id", ignoreCase = true) }?.value
            ?: return null
        val text = rawBytes.toString(Charsets.UTF_8)
        return normalizeFingerprint(text)
    }

    /** Extracts the optional UTF-8 PC name (`n`) from DNS-SD TXT records, stripped of control characters. */
    fun parseTxtName(attributes: Map<String, ByteArray?>): String? {
        val rawBytes = attributes["n"]
            ?: attributes.entries.firstOrNull { it.key.equals("n", ignoreCase = true) }?.value
            ?: return null
        val clean = rawBytes.toString(Charsets.UTF_8)
            .filterNot { it.isISOControl() }
            .trim()
            .take(64)
        return clean.ifEmpty { null }
    }

    /** True only when TXT `id` is a valid 64-hex digest equal to [pinnedFingerprint]. */
    fun matchesPinnedFingerprint(
        attributes: Map<String, ByteArray?>,
        pinnedFingerprint: String?,
    ): Boolean {
        val pin = normalizeFingerprint(pinnedFingerprint) ?: return false
        val txtId = parseTxtId(attributes) ?: return false
        return MessageDigest.isEqual(txtId.toByteArray(Charsets.US_ASCII), pin.toByteArray(Charsets.US_ASCII))
    }

    /** Keeps only private/local IPv4 addresses (skipping loopback, public, IPv6, and duplicates). */
    fun extractPrivateIpv4Hosts(addresses: Iterable<InetAddress>): List<String> {
        val out = LinkedHashSet<String>()
        for (addr in addresses) {
            if (addr !is Inet4Address) continue
            val bytes = addr.address
            if (bytes.size != 4) continue
            val ip = ((bytes[0].toInt() and 0xFF) shl 24) or
                ((bytes[1].toInt() and 0xFF) shl 16) or
                ((bytes[2].toInt() and 0xFF) shl 8) or
                (bytes[3].toInt() and 0xFF)
            if (LanDiscovery.isPrivateLanIpv4(ip)) {
                out.add(LanDiscovery.formatIpv4(ip))
            }
        }
        return out.toList()
    }

    /**
     * Validates a resolved mDNS service against [pinnedFingerprint] and returns private IPv4
     * endpoints ready to be verified over pinned TLS + `/hello`.
     */
    fun resolveEndpoints(
        attributes: Map<String, ByteArray?>,
        pinnedFingerprint: String?,
        port: Int,
        addresses: Iterable<InetAddress>,
    ): List<MdnsEndpoint> {
        if (port !in 1..65535) return emptyList()
        val pin = normalizeFingerprint(pinnedFingerprint) ?: return emptyList()
        if (!matchesPinnedFingerprint(attributes, pin)) return emptyList()
        val hosts = extractPrivateIpv4Hosts(addresses)
        if (hosts.isEmpty()) return emptyList()
        val pcName = parseTxtName(attributes)
        return hosts.map { host -> MdnsEndpoint(host = host, port = port, deviceId = pin, pcName = pcName) }
    }
}

/** High-level LAN connection state surfaced by the app model. */
enum class ConnectionState {
    CONNECTING,
    CONNECTED,
    OFFLINE,
    NEEDS_PAIRING,
}

/** Events that drive [ConnectionReducer] and foreground reconnect backoff. */
enum class ConnectionEvent {
    UNPAIRED,
    REVOKED,
    START_CONNECT,
    CONNECTED,
    DISCONNECTED,
    OFFLINE,
    NETWORK_CHANGED,
    FOREGROUNDED,
    MDNS_FOUND,
}

/** Pure connection-state transition rules shared across foreground sync and tests. */
object ConnectionReducer {
    fun reduce(current: ConnectionState, event: ConnectionEvent): ConnectionState = when (event) {
        ConnectionEvent.UNPAIRED, ConnectionEvent.REVOKED -> ConnectionState.NEEDS_PAIRING
        ConnectionEvent.START_CONNECT -> ConnectionState.CONNECTING
        ConnectionEvent.CONNECTED -> if (current == ConnectionState.NEEDS_PAIRING) ConnectionState.NEEDS_PAIRING else ConnectionState.CONNECTED
        ConnectionEvent.DISCONNECTED, ConnectionEvent.OFFLINE ->
            if (current == ConnectionState.NEEDS_PAIRING) ConnectionState.NEEDS_PAIRING else ConnectionState.OFFLINE
        ConnectionEvent.NETWORK_CHANGED ->
            if (current == ConnectionState.NEEDS_PAIRING) ConnectionState.NEEDS_PAIRING else ConnectionState.CONNECTING
        ConnectionEvent.FOREGROUNDED, ConnectionEvent.MDNS_FOUND -> when (current) {
            ConnectionState.OFFLINE -> ConnectionState.CONNECTING
            ConnectionState.CONNECTED, ConnectionState.CONNECTING, ConnectionState.NEEDS_PAIRING -> current
        }
    }

    fun resetsBackoff(event: ConnectionEvent): Boolean = when (event) {
        ConnectionEvent.CONNECTED,
        ConnectionEvent.FOREGROUNDED,
        ConnectionEvent.NETWORK_CHANGED,
        ConnectionEvent.MDNS_FOUND,
        -> true
        else -> false
    }
}

/**
 * Exponential reconnect backoff while in the foreground (0.5 s doubling up to 60 s, with optional
 * bounded positive jitter in `[0.0, 1.0]`).
 */
object ReconnectBackoff {
    const val INITIAL_MS: Long = 500L
    const val MAX_MS: Long = 60_000L
    const val MAX_JITTER_FRACTION: Double = 0.2

    fun delayMs(attempt: Int, jitterUnit: Double = 0.0, maxMs: Long = MAX_MS): Long {
        val clampedAttempt = attempt.coerceIn(0, 10)
        val base = minOf(INITIAL_MS shl clampedAttempt, maxMs)
        val jitter = jitterUnit.coerceIn(0.0, 1.0)
        return (base + (base * MAX_JITTER_FRACTION * jitter).toLong()).coerceAtMost(maxMs)
    }
}

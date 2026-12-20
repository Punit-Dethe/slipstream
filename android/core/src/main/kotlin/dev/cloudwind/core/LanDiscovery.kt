package dev.cloudwind.core

import java.io.IOException
import java.net.Socket
import java.util.Collections
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicReference
import javax.net.ssl.SSLSocketFactory

/**
 * IPv4 subnet descriptor for phone-side LAN recovery.
 *
 * Scans are always clamped to at most a `/24` window around [localAddr] (even when the network mask
 * is wider such as `/16` or `/20`), keeping worst-case discovery bounded to 253 hosts.
 */
data class Ipv4Subnet(
    val localAddr: Int,
    val prefixLength: Int,
) {
    /** Prefix length actually scanned: clamped to `[24, 32]`. */
    val clampedPrefixLength: Int = prefixLength.coerceIn(LanDiscovery.MIN_SCAN_PREFIX, 32)

    /** True if [addr] belongs to the network's actual IPv4 prefix (false for invalid prefix `<= 0`). */
    fun containsInActualSubnet(addr: Int): Boolean {
        if (prefixLength !in 1..32) return false
        val mask = prefixMask(prefixLength)
        return (localAddr.toLong() and mask) == (addr.toLong() and mask)
    }

    /** True if [addr] belongs to the clamped scan window (`<= /24`) around [localAddr]. */
    fun containsInScanSubnet(addr: Int): Boolean {
        val mask = prefixMask(clampedPrefixLength)
        return (localAddr.toLong() and mask) == (addr.toLong() and mask)
    }

    /**
     * Returns all scannable peer IPv4 addresses in the clamped subnet, excluding [localAddr],
     * network/broadcast addresses (for `/24`..`/30`), and any already-tried addresses in [exclude].
     *
     * Ordering prioritizes the highest-probability hosts first so discovery typically completes
     * in milliseconds:
     *  1. Gateway (`network + 1`, e.g. `.1` on Windows Mobile Hotspot).
     *  2. Exact last-octet matches from previously known PC addresses ([preferredLastOctets]).
     *  3. Outward spiral from the most recent known PC octet (if in range) interleaved with an
     *     outward spiral from the phone's own IPv4 address (DHCP pools allocate sequentially).
     */
    fun scanCandidates(
        preferredLastOctets: List<Int> = emptyList(),
        exclude: Set<Int> = emptySet(),
    ): List<Int> {
        if (clampedPrefixLength == 32) return emptyList()
        val ipU = localAddr.toLong() and 0xFFFFFFFFL
        val mask = prefixMask(clampedPrefixLength)
        val network = ipU and mask
        val broadcast = network or (mask.inv() and 0xFFFFFFFFL)
        val firstHost = if (clampedPrefixLength == 31) network else network + 1L
        val lastHost = if (clampedPrefixLength == 31) broadcast else broadcast - 1L
        if (firstHost > lastHost) return emptyList()

        val capacity = (lastHost - firstHost + 1L).toInt().coerceAtLeast(1)
        val out = LinkedHashSet<Int>(capacity)

        fun tryAdd(candidateU: Long) {
            if (candidateU in firstHost..lastHost) {
                val c = candidateU.toInt()
                if (c != localAddr && c !in exclude) out.add(c)
            }
        }

        // 1. Gateway (.1 in a /24): catches PC-hosted hotspots immediately.
        if (clampedPrefixLength <= 30) {
            tryAdd(network + 1L)
        }

        // 2. Exact last-octet match from previously known PC addresses (e.g. router renumbered 192.168.0.x -> 192.168.1.x).
        val base24 = ipU and 0xFFFFFF00L
        val validPreferred = ArrayList<Long>(preferredLastOctets.size)
        for (rawOctet in preferredLastOctets) {
            val oct = rawOctet and 0xFF
            val candidate = base24 or oct.toLong()
            if (candidate in firstHost..lastHost) {
                validPreferred.add(candidate)
                tryAdd(candidate)
            }
        }

        // 3. Interleaved outward spiral from primary previous PC octet and the phone's own address.
        val primaryAnchor = validPreferred.firstOrNull()
        val maxDist = maxOf(
            ipU - firstHost,
            lastHost - ipU,
            primaryAnchor?.let { maxOf(it - firstHost, lastHost - it) } ?: 0L,
        )
        for (d in 1L..maxDist) {
            if (primaryAnchor != null) {
                tryAdd(primaryAnchor + d)
                tryAdd(primaryAnchor - d)
            }
            tryAdd(ipU + d)
            tryAdd(ipU - d)
        }

        // 4. Defensive sweep so no host in [firstHost, lastHost] can ever be missed.
        var cur = firstHost
        while (cur <= lastHost) {
            tryAdd(cur)
            cur++
        }

        return out.toList()
    }

    companion object {
        internal fun prefixMask(prefix: Int): Long {
            if (prefix <= 0) return 0L
            if (prefix >= 32) return 0xFFFFFFFFL
            return (0xFFFFFFFFL shl (32 - prefix)) and 0xFFFFFFFFL
        }
    }
}

/** Pure IPv4 parsing, MRU address-book updates, and candidate ordering for LAN PC recovery. */
object LanDiscovery {
    const val MIN_SCAN_PREFIX = 24
    const val MAX_LAST_GOOD_HOSTS = 8
    const val DEFAULT_SCAN_CONCURRENCY = 16
    const val DEFAULT_SCAN_CONNECT_TIMEOUT_MS = 300
    const val DEFAULT_SCAN_READ_TIMEOUT_MS = 1500

    /** Strict dotted-quad IPv4 parser with zero DNS lookups. Returns null on invalid input. */
    fun parseIpv4(raw: String?): Int? {
        val s = raw?.trim() ?: return null
        if (s.isEmpty() || s.length > 15) return null
        var result = 0
        var part = 0
        var digits = 0
        var dots = 0
        for (i in s.indices) {
            val ch = s[i]
            when {
                ch in '0'..'9' -> {
                    if (digits == 1 && part == 0) return null // reject leading zeros like "01"
                    part = part * 10 + (ch - '0')
                    if (part > 255) return null
                    digits++
                }
                ch == '.' -> {
                    if (digits == 0 || dots == 3) return null
                    result = (result shl 8) or part
                    part = 0
                    digits = 0
                    dots++
                }
                else -> return null
            }
        }
        if (digits == 0 || dots != 3) return null
        return (result shl 8) or part
    }

    fun formatIpv4(addr: Int): String =
        "${(addr ushr 24) and 0xFF}.${(addr ushr 16) and 0xFF}.${(addr ushr 8) and 0xFF}.${addr and 0xFF}"

    /**
     * True for non-loopback local/private IPv4 ranges safe to scan on Wi-Fi/Ethernet:
     * RFC 1918 (`10/8`, `172.16/12`, `192.168/16`), RFC 6598 (`100.64/10`), and link-local (`169.254/16`).
     * Never returns true for loopback, multicast, or public Internet addresses.
     */
    fun isPrivateLanIpv4(addr: Int): Boolean {
        val a = (addr ushr 24) and 0xFF
        val b = (addr ushr 16) and 0xFF
        return when {
            a == 10 -> true
            a == 172 && b in 16..31 -> true
            a == 192 && b == 168 -> true
            a == 100 && b in 64..127 -> true
            a == 169 && b == 254 -> true
            else -> false
        }
    }

    /**
     * Updates the bounded MRU "last good" host list after a successful verified connection.
     * [connectedHost] is always placed first, followed by valid private IPv4 addresses advertised
     * by the PC (e.g. from `/lan/v1/hello`), followed by previously working hosts.
     */
    fun recordGoodHost(
        existing: List<String>,
        connectedHost: String,
        advertisedAddrs: List<String> = emptyList(),
        maxSize: Int = MAX_LAST_GOOD_HOSTS,
    ): List<String> {
        val cap = maxSize.coerceAtLeast(1)
        val out = LinkedHashSet<String>(cap)
        connectedHost.trim().takeIf { it.isNotEmpty() }?.let { out.add(it) }
        for (raw in advertisedAddrs) {
            val ip = parseIpv4(raw) ?: continue
            if (isPrivateLanIpv4(ip)) {
                out.add(formatIpv4(ip))
                if (out.size >= cap) return out.toList()
            }
        }
        for (raw in existing) {
            val clean = raw.trim()
            if (clean.isEmpty()) continue
            out.add(clean)
            if (out.size >= cap) break
        }
        return out.take(cap)
    }

    /**
     * Orders known candidate hosts before falling back to a subnet scan:
     *  - Combines MRU [lastGood], QR [qrAddrs], and optional [extraHints] (deduplicated).
     *  - When [subnet] is known, drops the phone's own IPv4 address and prioritizes addresses in
     *    the phone's clamped scan subnet first, then the wider actual subnet, then all other hosts,
     *    preserving MRU priority within each tier.
     */
    fun orderKnownCandidates(
        lastGood: List<String>,
        qrAddrs: List<String>,
        extraHints: List<String> = emptyList(),
        subnet: Ipv4Subnet? = null,
    ): List<String> {
        val combined = LinkedHashSet<String>()
        fun collect(list: List<String>) {
            for (raw in list) {
                val clean = raw.trim()
                if (clean.isNotEmpty()) combined.add(clean)
            }
        }
        collect(lastGood)
        collect(qrAddrs)
        collect(extraHints)
        if (subnet == null) return combined.toList()

        val inScan = ArrayList<String>(combined.size)
        val inActual = ArrayList<String>()
        val other = ArrayList<String>()
        for (host in combined) {
            val parsed = parseIpv4(host)
            if (parsed != null) {
                if (parsed == subnet.localAddr) continue // never probe the phone's own IP
                when {
                    subnet.containsInScanSubnet(parsed) -> inScan.add(host)
                    subnet.containsInActualSubnet(parsed) -> inActual.add(host)
                    else -> other.add(host)
                }
            } else {
                other.add(host)
            }
        }
        return ArrayList<String>(inScan.size + inActual.size + other.size).apply {
            addAll(inScan)
            addAll(inActual)
            addAll(other)
        }
    }

    /**
     * Orders candidate `(host, port)` endpoints for connection:
     *  1. Fresh [mdnsEndpoints] first (valid port, phone's own IP excluded, current subnet first).
     *  2. Known hosts via [orderKnownCandidates] paired with [preferredPort] (and [fallbackPort]
     *     when different), deduplicated against any already-listed mDNS endpoint.
     */
    fun orderCandidateEndpoints(
        mdnsEndpoints: List<LanEndpoint> = emptyList(),
        lastGood: List<String> = emptyList(),
        qrAddrs: List<String> = emptyList(),
        extraHints: List<String> = emptyList(),
        preferredPort: Int,
        fallbackPort: Int = preferredPort,
        subnet: Ipv4Subnet? = null,
    ): List<LanEndpoint> {
        val out = LinkedHashSet<LanEndpoint>()
        if (mdnsEndpoints.isNotEmpty()) {
            val cleaned = LinkedHashSet<LanEndpoint>()
            for (ep in mdnsEndpoints) {
                val host = ep.host.trim()
                if (host.isEmpty() || ep.port !in 1..65535) continue
                val parsed = parseIpv4(host)
                if (subnet != null && parsed != null && parsed == subnet.localAddr) continue
                cleaned.add(LanEndpoint(host, ep.port))
            }
            if (subnet == null) {
                out.addAll(cleaned)
            } else {
                val inScan = ArrayList<LanEndpoint>(cleaned.size)
                val inActual = ArrayList<LanEndpoint>()
                val other = ArrayList<LanEndpoint>()
                for (ep in cleaned) {
                    val parsed = parseIpv4(ep.host)
                    when {
                        parsed != null && subnet.containsInScanSubnet(parsed) -> inScan.add(ep)
                        parsed != null && subnet.containsInActualSubnet(parsed) -> inActual.add(ep)
                        else -> other.add(ep)
                    }
                }
                out.addAll(inScan)
                out.addAll(inActual)
                out.addAll(other)
            }
        }
        val knownHosts = orderKnownCandidates(
            lastGood = lastGood,
            qrAddrs = qrAddrs,
            extraHints = extraHints,
            subnet = subnet,
        )
        for (host in knownHosts) {
            if (preferredPort in 1..65535) out.add(LanEndpoint(host, preferredPort))
            if (fallbackPort != preferredPort && fallbackPort in 1..65535) out.add(LanEndpoint(host, fallbackPort))
        }
        return out.toList()
    }
}

/**
 * Rate limiter for phone-side subnet scans so an offline PC never drains the battery.
 *
 * Policy:
 *  - On a new Wi-Fi/Ethernet network (or local IPv4/prefix change): first scan is allowed at once.
 *  - Consecutive unsuccessful scans on the same network back off: 1 min -> 3 min -> 7 min -> 15 min cap.
 *  - Any verified connection resets backoff immediately so a future DHCP change recovers at once.
 *  - User-initiated manual sync (`force = true`) bypasses long backoff with a short 10s anti-spam floor.
 */
class LanDiscoveryRateLimiter(
    private val clockMs: () -> Long = System::currentTimeMillis,
) {
    data class Snapshot(
        val networkKey: String?,
        val consecutiveMisses: Int,
        val lastFinishedAtMs: Long,
    )

    private val lock = Any()
    private var lastNetworkKey: String? = null
    private var consecutiveMisses: Int = 0
    private var lastFinishedAtMs: Long = 0L
    private var inProgress: Boolean = false

    fun restore(snapshot: Snapshot) = synchronized(lock) {
        if (inProgress) return@synchronized
        lastNetworkKey = snapshot.networkKey
        consecutiveMisses = snapshot.consecutiveMisses.coerceIn(0, BACKOFF_STEPS_MS.lastIndex)
        lastFinishedAtMs = snapshot.lastFinishedAtMs.coerceAtLeast(0L)
    }

    fun snapshot(): Snapshot = synchronized(lock) {
        Snapshot(lastNetworkKey, consecutiveMisses, lastFinishedAtMs)
    }

    /** Remaining wait in milliseconds before a scan on [networkKey] would be permitted (0 = allowed now). */
    fun nextAllowedDelayMs(networkKey: String, force: Boolean = false): Long = synchronized(lock) {
        if (inProgress) return@synchronized Long.MAX_VALUE
        if (networkKey != lastNetworkKey || lastFinishedAtMs == 0L) return@synchronized 0L
        val required = if (force) MANUAL_COOLDOWN_MS else backoffForMisses(consecutiveMisses)
        val elapsed = clockMs() - lastFinishedAtMs
        if (elapsed < 0L) return@synchronized 0L // wall clock jumped backward; don't deadlock
        (required - elapsed).coerceAtLeast(0L)
    }

    /** Attempts to reserve a discovery scan slot for [networkKey]. Returns false if rate-limited or busy. */
    fun tryAcquire(networkKey: String, force: Boolean = false): Boolean = synchronized(lock) {
        if (inProgress) return@synchronized false
        if (networkKey != lastNetworkKey) {
            lastNetworkKey = networkKey
            consecutiveMisses = 0
            lastFinishedAtMs = 0L
        }
        val required = when {
            lastFinishedAtMs == 0L -> 0L
            force -> MANUAL_COOLDOWN_MS
            else -> backoffForMisses(consecutiveMisses)
        }
        val now = clockMs()
        val elapsed = now - lastFinishedAtMs
        if (lastFinishedAtMs != 0L && elapsed >= 0L && elapsed < required) {
            return@synchronized false
        }
        inProgress = true
        true
    }

    /** Marks a scan finished. A match resets backoff; a miss advances backoff up to 15 minutes. */
    fun finish(networkKey: String, found: Boolean) = synchronized(lock) {
        inProgress = false
        if (networkKey != lastNetworkKey) {
            // Network changed mid-scan: allow an immediate scan on the new network.
            consecutiveMisses = 0
            lastFinishedAtMs = 0L
            return@synchronized
        }
        if (found) {
            consecutiveMisses = 0
            lastFinishedAtMs = 0L
        } else {
            consecutiveMisses = (consecutiveMisses + 1).coerceAtMost(BACKOFF_STEPS_MS.lastIndex)
            lastFinishedAtMs = clockMs()
        }
    }

    /** Releases the in-progress lock after external cancellation without penalizing backoff. */
    fun abort() = synchronized(lock) {
        inProgress = false
    }

    /** Resets backoff after any verified connection succeeds (known address or discovered address). */
    fun onConnected() = synchronized(lock) {
        consecutiveMisses = 0
        lastFinishedAtMs = 0L
    }

    /** Resets state on Wi-Fi / Ethernet network change so recovery triggers promptly. */
    fun onNetworkChanged() = synchronized(lock) {
        lastNetworkKey = null
        consecutiveMisses = 0
        lastFinishedAtMs = 0L
    }

    /** Full reset (e.g. on unpair). */
    fun reset() = synchronized(lock) {
        lastNetworkKey = null
        consecutiveMisses = 0
        lastFinishedAtMs = 0L
        inProgress = false
    }

    companion object {
        val BACKOFF_STEPS_MS = longArrayOf(
            0L,
            60_000L,      // 1 min
            180_000L,     // 3 min
            420_000L,     // 7 min
            900_000L,     // 15 min max
        )
        const val MANUAL_COOLDOWN_MS = 10_000L

        fun backoffForMisses(misses: Int): Long =
            BACKOFF_STEPS_MS[misses.coerceIn(0, BACKOFF_STEPS_MS.lastIndex)]
    }
}

/** Verified match returned by [LanSubnetScanner.scanForVerifiedPc]. */
data class DiscoveredPc(
    val host: String,
    val hello: LanHelloInfo,
)

/**
 * Bounded-concurrency scanner that probes candidate hosts and stops at the first verified match.
 *
 * Uses at most [LanDiscovery.DEFAULT_SCAN_CONCURRENCY] short-lived daemon worker threads (no
 * persistent thread pool) and closes all losing in-flight sockets as soon as a winner is verified.
 */
object LanSubnetScanner {
    /**
     * Probes [hosts] with at most [maxConcurrency] concurrent workers.
     *
     * [probe] receives each candidate host and a tracked socket factory that cancels promptly once
     * another worker finds a match or [shouldStop] becomes true. Any [LanRevoked] or
     * [LanInvalidPairToken] thrown by [probe] aborts the scan immediately and is rethrown.
     */
    fun <T : Any> scan(
        hosts: List<String>,
        maxConcurrency: Int = LanDiscovery.DEFAULT_SCAN_CONCURRENCY,
        openSocket: () -> Socket = { Socket() },
        shouldStop: () -> Boolean = { false },
        probe: (host: String, socketFactory: () -> Socket) -> T?,
    ): T? {
        if (hosts.isEmpty() || shouldStop()) return null
        val workers = minOf(maxConcurrency.coerceIn(1, LanDiscovery.DEFAULT_SCAN_CONCURRENCY), hosts.size)
        val cursor = AtomicInteger(0)
        val done = AtomicBoolean(false)
        val winner = AtomicReference<T?>(null)
        val fatal = AtomicReference<Throwable?>(null)
        val activeSockets = Collections.newSetFromMap(ConcurrentHashMap<Socket, Boolean>())

        fun closeAllActive() {
            val iter = activeSockets.iterator()
            while (iter.hasNext()) {
                val s = iter.next()
                iter.remove()
                try { s.close() } catch (_: IOException) {}
            }
        }

        val threads = Array(workers) { idx ->
            Thread({
                while (!done.get() && !shouldStop()) {
                    val i = cursor.getAndIncrement()
                    if (i >= hosts.size) break
                    val host = hosts[i]
                    val localSockets = ArrayList<Socket>(1)
                    val trackedFactory: () -> Socket = {
                        if (done.get() || shouldStop()) throw IOException("scan cancelled")
                        val sock = openSocket()
                        activeSockets.add(sock)
                        localSockets.add(sock)
                        if (done.get() || shouldStop()) {
                            activeSockets.remove(sock)
                            try { sock.close() } catch (_: IOException) {}
                            throw IOException("scan cancelled")
                        }
                        sock
                    }
                    try {
                        val hit = probe(host, trackedFactory)
                        if (hit != null && winner.compareAndSet(null, hit)) {
                            done.set(true)
                            closeAllActive()
                        }
                    } catch (e: LanRevoked) {
                        if (fatal.compareAndSet(null, e)) {
                            done.set(true)
                            closeAllActive()
                        }
                    } catch (e: LanInvalidPairToken) {
                        if (fatal.compareAndSet(null, e)) {
                            done.set(true)
                            closeAllActive()
                        }
                    } catch (_: IOException) {
                        // Unreachable host, timeout, or TLS pin mismatch: continue scanning.
                    } catch (_: RuntimeException) {
                        // Defensive: never let a malformed response from an unrelated host abort the scan.
                    } finally {
                        for (s in localSockets) {
                            activeSockets.remove(s)
                            try { s.close() } catch (_: IOException) {}
                        }
                    }
                }
            }, "cw-lan-scan-$idx").apply {
                isDaemon = true
                start()
            }
        }

        for (t in threads) {
            try {
                t.join()
            } catch (_: InterruptedException) {
                done.set(true)
                closeAllActive()
                Thread.currentThread().interrupt()
                break
            }
        }
        closeAllActive()

        fatal.get()?.let { throw it }
        return winner.get()
    }

    /**
     * Scans [hosts] on [port] and returns the first host that BOTH passes pinned TLS certificate
     * verification against [pinSha256Hex] AND accepts [token] on `GET /lan/v1/hello`.
     *
     * Reuses a single pinned [SSLSocketFactory] across all probes to avoid per-host TLS setup
     * allocations.
     */
    fun scanForVerifiedPc(
        hosts: List<String>,
        port: Int,
        pinSha256Hex: String,
        token: String,
        deviceName: String? = null,
        onPcName: ((String) -> Unit)? = null,
        maxConcurrency: Int = LanDiscovery.DEFAULT_SCAN_CONCURRENCY,
        connectTimeoutMs: Int = LanDiscovery.DEFAULT_SCAN_CONNECT_TIMEOUT_MS,
        readTimeoutMs: Int = LanDiscovery.DEFAULT_SCAN_READ_TIMEOUT_MS,
        openSocket: () -> Socket = { Socket() },
        shouldStop: () -> Boolean = { false },
        sslFactory: SSLSocketFactory = LanClient.pinnedSslSocketFactory(pinSha256Hex),
    ): DiscoveredPc? = scan(
        hosts = hosts,
        maxConcurrency = maxConcurrency,
        openSocket = openSocket,
        shouldStop = shouldStop,
    ) { host, socketFactory ->
        val client = LanClient(
            host = host,
            port = port,
            pinSha256Hex = pinSha256Hex,
            token = token,
            connectTimeoutMs = connectTimeoutMs,
            readTimeoutMs = readTimeoutMs,
            deviceName = deviceName,
            onPcName = onPcName,
            openSocket = socketFactory,
            sslFactory = sslFactory,
        )
        try {
            client.helloInfo()?.let { DiscoveredPc(host, it) }
        } finally {
            client.close()
        }
    }
}

package dev.cloudwind.app

import android.content.Context
import android.net.Network
import android.util.Log
import dev.cloudwind.core.LanClient
import dev.cloudwind.core.LanDiscovery
import dev.cloudwind.core.LanDiscoveryRateLimiter
import dev.cloudwind.core.LanInvalidPairToken
import dev.cloudwind.core.LanRevoked
import dev.cloudwind.core.LanSubnetScanner
import dev.cloudwind.core.Pairing
import java.io.IOException
import java.net.Socket
import java.util.concurrent.atomic.AtomicBoolean
import javax.net.ssl.SSLSocketFactory

/**
 * Shared PC-finding logic and single cached keep-alive [LanClient] for the whole process.
 * Outbox polling, shelf sync, pending-op replay, and lazy thumbnail loads all reuse the same
 * pinned TLS connection pool, carrying `X-Cloudwind-Device-Name` on every request and updating
 * `Settings.pcName` from `hello` / `X-Cloudwind-Pc-Name`.
 *
 * Address recovery order (zero added PC cost):
 *  1. Persisted MRU "last good" addresses + QR addresses (current subnet first).
 *  2. If all known addresses fail on Wi-Fi/Ethernet, a rate-limited, bounded-concurrency `/24`
 *     subnet scan on the paired LAN port accepting only a host that passes pinned TLS verification
 *     and authenticates with this phone's per-device token (or deferred pair offer).
 */
object LanSession {
    private const val TAG = "CloudwindLan"
    private const val KNOWN_PROBE_CONCURRENCY = 4
    private const val KNOWN_PROBE_CONNECT_MS = 1000
    private const val KNOWN_PROBE_READ_MS = 2500

    private val lock = Any()
    private val enrollLock = Any()
    private val discoveryRateLimiter = LanDiscoveryRateLimiter()
    private val rateLimiterLoaded = AtomicBoolean(false)

    @Volatile private var cached: LanClient? = null
    @Volatile private var cachedDeviceName: String? = null
    @Volatile private var cachedNetwork: Network? = null

    private data class ProbeMatch(
        val host: String,
        val port: Int,
        val token: String,
        val advertisedAddrs: List<String>,
        val reusableClient: LanClient? = null,
        /** Push-wake version from `hello` / `pair` and this phone's device id (SlipstreamPush). */
        val pushWake: Int = 0,
        val deviceId: String? = null,
        /** Whether the PC says it holds our push registration (`hello`); null = not reported. */
        val pcHasPush: Boolean? = null,
    )

    /**
     * Best-effort immediate per-device enrollment right when a QR code is scanned on home Wi-Fi.
     * Returns the updated [Pairing] (with `deviceId` + `lanToken` and `pairToken = null`) if the
     * PC was reachable, or the original [pairing] (keeping `pairToken` for deferred enrollment on
     * first LAN contact) if the PC was unreachable.
     */
    fun tryEnrollAtPair(ctx: Context, pairing: Pairing, deviceName: String): Pairing {
        val app = ctx.applicationContext
        val fp = pairing.lanFingerprint ?: return pairing
        val port = pairing.lanPort ?: return pairing
        val pairToken = pairing.pairToken ?: return pairing
        val localNet = Device.localNetwork(app) ?: return pairing
        val boundSocket: () -> Socket = { localNet.socketFactory.createSocket() }
        val subnet = Device.localIpv4Subnet(app, localNet)
        val candidates = LanDiscovery.orderKnownCandidates(
            lastGood = emptyList(),
            qrAddrs = pairing.lanAddrs,
            subnet = subnet,
        )

        val settings = Settings(app)
        val outboxStore = OutboxStore(app)
        val sslFactory = LanClient.pinnedSslSocketFactory(fp)
        for (host in candidates) {
            val probe = LanClient(
                host = host,
                port = port,
                pinSha256Hex = fp,
                token = "",
                deviceName = deviceName,
                onPcName = { settings.pcName = it },
                openSocket = boundSocket,
                sslFactory = sslFactory,
            )
            try {
                val push = SlipstreamPush.desiredRegistration(app)
                val reply = probe.pair(pairToken, deviceName, push)
                SlipstreamPush.onPaired(app, reply.device_id, reply.push_wake, push, reply.push_registered)
                probe.close()
                val resolvedPcName = reply.pc_name?.trim()?.takeIf { it.isNotEmpty() } ?: pairing.pcName
                settings.replaceLanHosts(host, reply.addrs)
                outboxStore.lastPort = port
                settings.pcOnNetwork = true
                if (resolvedPcName != null) settings.pcName = resolvedPcName
                discoveryRateLimiter.onConnected()
                settings.saveDiscoveryRateLimit(discoveryRateLimiter.snapshot())
                return pairing.copy(
                    pairToken = null,
                    deviceId = reply.device_id,
                    lanToken = reply.lan_token,
                    pcName = resolvedPcName,
                )
            } catch (e: LanInvalidPairToken) {
                probe.close()
                throw e
            } catch (e: LanRevoked) {
                probe.close()
                throw e
            } catch (_: IOException) {
                probe.close()
            }
        }
        return pairing
    }

    /**
     * Returns the cached [LanClient], or locates the PC using known/last-good addresses first and a
     * rate-limited `/24` pinned-TLS subnet scan on Wi-Fi/Ethernet if all known addresses fail.
     * Throws [LanRevoked] if the pinned PC explicitly reports that this phone was unpaired.
     */
    @Synchronized // Prevent two callers from redeeming the same single-use offer or scanning concurrently.
    fun obtain(
        ctx: Context,
        openSocket: (() -> Socket)? = null,
        network: Network? = null,
        extraHints: List<String> = emptyList(),
        hintPort: Int? = null,
        forceDiscovery: Boolean = false,
        shouldStop: () -> Boolean = { false },
    ): LanClient? {
        val app = ctx.applicationContext
        val secure = SecureStore(app)
        if (!secure.hasPairing()) return null
        val localNet = network ?: Device.localNetwork(app)
        if (localNet == null && openSocket == null) return null

        // Concurrent probes must create independent sockets on the Wi-Fi/Ethernet Network.
        val probeSocketFactory: () -> Socket = if (localNet != null) {
            { localNet.socketFactory.createSocket() }
        } else {
            openSocket!!
        }
        val clientSocketFactory: () -> Socket = openSocket ?: probeSocketFactory

        val settings = Settings(app)
        val wantedName = settings.effectiveDeviceName()

        val reusable = if (openSocket == null) synchronized(lock) {
            val existing = cached
            if (existing != null && cachedDeviceName == wantedName && cachedNetwork == localNet) {
                existing
            } else {
                if (existing != null) {
                    existing.close()
                    cached = null
                    cachedNetwork = null
                }
                null
            }
        } else null
        if (reusable != null) {
            // Throttled: at most one cheap check a minute on a reused connection (outside [lock]).
            SlipstreamPush.syncIfNeeded(app, reusable)
            return reusable
        }

        val pairing = secure.loadPairing() ?: return null
        val fp = pairing.lanFingerprint ?: return null
        val outboxStore = OutboxStore(app)
        val qrPort = pairing.lanPort ?: return null
        val preferredPort = hintPort?.takeIf { it in 1..65535 }
            ?: outboxStore.lastPort.takeIf { it in 1..65535 }
            ?: qrPort

        if (rateLimiterLoaded.compareAndSet(false, true)) {
            discoveryRateLimiter.restore(settings.loadDiscoveryRateLimit())
        }

        val sslFactory = LanClient.pinnedSslSocketFactory(fp)
        val subnet = localNet?.let { Device.localIpv4Subnet(app, it) }
        val knownHosts = LanDiscovery.orderKnownCandidates(
            lastGood = settings.lastLanHosts,
            qrAddrs = pairing.lanAddrs,
            extraHints = extraHints,
            subnet = subnet,
        )
        val knownPairs = buildList {
            val seen = LinkedHashSet<Pair<String, Int>>()
            for (host in knownHosts) {
                if (seen.add(host to preferredPort)) add(host to preferredPort)
                if (qrPort != preferredPort && seen.add(host to qrPort)) add(host to qrPort)
            }
        }

        // ---- Phase 1: Known / last-good addresses first ----
        val first = knownPairs.firstOrNull()
        if (first != null && !shouldStop()) {
            probeHost(
                ctx = app,
                host = first.first,
                port = first.second,
                fp = fp,
                pairing = pairing,
                deviceName = wantedName,
                secure = secure,
                settings = settings,
                outboxStore = outboxStore,
                openSocket = clientSocketFactory,
                sslFactory = sslFactory,
                connectTimeoutMs = 1500,
                readTimeoutMs = 30_000,
                keepClient = true,
            )?.let { match ->
                return finishMatch(app, match, fp, wantedName, settings, outboxStore, clientSocketFactory, sslFactory, openSocket == null, localNet)
            }
        }

        val remainingKnown = if (knownPairs.size > 1) knownPairs.drop(1) else emptyList()
        if (remainingKnown.isNotEmpty() && !shouldStop()) {
            val keyed = remainingKnown.mapIndexed { i, _ -> i.toString() }
            val match = LanSubnetScanner.scan(
                hosts = keyed,
                maxConcurrency = KNOWN_PROBE_CONCURRENCY,
                openSocket = probeSocketFactory,
                shouldStop = shouldStop,
            ) { idxStr, trackedSocket ->
                val (host, port) = remainingKnown[idxStr.toInt()]
                probeHost(
                    ctx = app,
                    host = host,
                    port = port,
                    fp = fp,
                    pairing = pairing,
                    deviceName = wantedName,
                    secure = secure,
                    settings = settings,
                    outboxStore = outboxStore,
                    openSocket = trackedSocket,
                    sslFactory = sslFactory,
                    connectTimeoutMs = KNOWN_PROBE_CONNECT_MS,
                    readTimeoutMs = KNOWN_PROBE_READ_MS,
                    keepClient = false,
                )
            }
            if (match != null) {
                return finishMatch(app, match, fp, wantedName, settings, outboxStore, clientSocketFactory, sslFactory, openSocket == null, localNet)
            }
        }

        // ---- Phase 2: Rate-limited bounded /24 subnet scan fallback on Wi-Fi/Ethernet ----
        if (localNet != null && subnet != null && !shouldStop()) {
            val networkKey = Device.networkDiscoveryKey(localNet, subnet)
            if (discoveryRateLimiter.tryAcquire(networkKey, force = forceDiscovery)) {
                val triedIps = knownHosts.mapNotNull(LanDiscovery::parseIpv4).toSet()
                val preferredOctets = (settings.lastLanHosts + pairing.lanAddrs)
                    .mapNotNull(LanDiscovery::parseIpv4)
                    .map { it and 0xFF }
                    .distinct()
                val scanHosts = subnet.scanCandidates(
                    preferredLastOctets = preferredOctets,
                    exclude = triedIps,
                ).map(LanDiscovery::formatIpv4)

                var settled = false
                try {
                    Log.d(TAG, "Known PC addresses unreachable; scanning ${scanHosts.size} subnet hosts on port $preferredPort")
                    val match = LanSubnetScanner.scan(
                        hosts = scanHosts,
                        maxConcurrency = LanDiscovery.DEFAULT_SCAN_CONCURRENCY,
                        openSocket = probeSocketFactory,
                        shouldStop = shouldStop,
                    ) { host, trackedSocket ->
                        probeHost(
                            ctx = app,
                            host = host,
                            port = preferredPort,
                            fp = fp,
                            pairing = pairing,
                            deviceName = wantedName,
                            secure = secure,
                            settings = settings,
                            outboxStore = outboxStore,
                            openSocket = trackedSocket,
                            sslFactory = sslFactory,
                            connectTimeoutMs = LanDiscovery.DEFAULT_SCAN_CONNECT_TIMEOUT_MS,
                            readTimeoutMs = LanDiscovery.DEFAULT_SCAN_READ_TIMEOUT_MS,
                            keepClient = false,
                        )
                    }
                    if (match != null) {
                        Log.i(TAG, "Recovered paired PC at ${match.host}:${match.port}")
                        discoveryRateLimiter.finish(networkKey, found = true)
                        settings.saveDiscoveryRateLimit(discoveryRateLimiter.snapshot())
                        settled = true
                        return finishMatch(app, match, fp, wantedName, settings, outboxStore, clientSocketFactory, sslFactory, openSocket == null, localNet)
                    }
                    if (shouldStop()) {
                        discoveryRateLimiter.abort()
                    } else {
                        discoveryRateLimiter.finish(networkKey, found = false)
                        settings.saveDiscoveryRateLimit(discoveryRateLimiter.snapshot())
                    }
                    settled = true
                } catch (e: LanRevoked) {
                    discoveryRateLimiter.finish(networkKey, found = true)
                    settings.saveDiscoveryRateLimit(discoveryRateLimiter.snapshot())
                    settled = true
                    throw e
                } catch (_: LanInvalidPairToken) {
                    discoveryRateLimiter.finish(networkKey, found = false)
                    settings.saveDiscoveryRateLimit(discoveryRateLimiter.snapshot())
                    settled = true
                } finally {
                    if (!settled) discoveryRateLimiter.abort()
                }
            }
        }

        settings.pcOnNetwork = false
        return null
    }

    private fun finishMatch(
        ctx: Context,
        match: ProbeMatch,
        fp: String,
        deviceName: String,
        settings: Settings,
        outboxStore: OutboxStore,
        clientSocketFactory: () -> Socket,
        sslFactory: SSLSocketFactory,
        shouldCache: Boolean,
        network: Network?,
    ): LanClient {
        settings.recordLanHost(match.host, match.advertisedAddrs)
        outboxStore.lastPort = match.port
        settings.pcOnNetwork = true
        discoveryRateLimiter.onConnected()
        settings.saveDiscoveryRateLimit(discoveryRateLimiter.snapshot())

        val client = match.reusableClient ?: LanClient(
            host = match.host,
            port = match.port,
            pinSha256Hex = fp,
            token = match.token,
            deviceName = deviceName,
            onPcName = { name -> settings.pcName = name },
            openSocket = clientSocketFactory,
            sslFactory = sslFactory,
        )
        // New or rotated FCM token / ticket goes to the PC on this LAN contact.
        SlipstreamPush.syncIfNeeded(
            ctx,
            client,
            pcVersion = match.pushWake,
            deviceId = match.deviceId,
            pcHasRegistration = match.pcHasPush,
        )
        return if (shouldCache) cache(client, deviceName, network) else client
    }

    /**
     * Probes [host]:[port] over pinned TLS. If this phone holds a deferred `pairToken` from an
     * offline QR scan, redeems it once for a dedicated `(deviceId, lanToken)` and persists it.
     * Propagates [LanRevoked] immediately.
     */
    private fun probeHost(
        ctx: Context,
        host: String,
        port: Int,
        fp: String,
        pairing: Pairing,
        deviceName: String,
        secure: SecureStore,
        settings: Settings,
        outboxStore: OutboxStore,
        openSocket: () -> Socket,
        sslFactory: SSLSocketFactory,
        connectTimeoutMs: Int,
        readTimeoutMs: Int,
        keepClient: Boolean,
    ): ProbeMatch? {
        val onPcName: (String) -> Unit = { name -> settings.pcName = name }
        val pendingOffer = pairing.pairToken?.takeIf { pairing.lanToken.isNullOrEmpty() }
        if (pendingOffer != null) {
            val probe = LanClient(
                host = host,
                port = port,
                pinSha256Hex = fp,
                token = "",
                connectTimeoutMs = connectTimeoutMs,
                readTimeoutMs = readTimeoutMs,
                deviceName = deviceName,
                onPcName = onPcName,
                openSocket = openSocket,
                sslFactory = sslFactory,
            )
            return try {
                val push = SlipstreamPush.desiredRegistration(ctx)
                val reply = synchronized(enrollLock) {
                    // Re-check in case another concurrent probe already redeemed the single-use offer.
                    val latest = secure.loadPairing()
                    if (latest != null && !latest.lanToken.isNullOrEmpty()) return null
                    probe.pair(pendingOffer, deviceName, push)
                }
                SlipstreamPush.onPaired(ctx, reply.device_id, reply.push_wake, push, reply.push_registered)
                val updated = pairing.copy(
                    pairToken = null,
                    deviceId = reply.device_id,
                    lanToken = reply.lan_token,
                    pcName = reply.pc_name?.trim()?.takeIf { it.isNotEmpty() } ?: pairing.pcName,
                )
                secure.savePairing(updated)
                updated.pcName?.let { settings.pcName = it }
                outboxStore.lastPort = port
                ProbeMatch(
                    host = host,
                    port = port,
                    token = reply.lan_token,
                    advertisedAddrs = reply.addrs,
                    pushWake = reply.push_wake,
                    deviceId = reply.device_id,
                )
            } catch (_: LanInvalidPairToken) {
                null
            } catch (e: LanRevoked) {
                throw e
            } catch (_: IOException) {
                null
            } finally {
                probe.close()
            }
        }

        val token = pairing.effectiveLanToken() ?: return null
        val client = LanClient(
            host = host,
            port = port,
            pinSha256Hex = fp,
            token = token,
            connectTimeoutMs = connectTimeoutMs,
            readTimeoutMs = readTimeoutMs,
            deviceName = deviceName,
            onPcName = onPcName,
            openSocket = openSocket,
            sslFactory = sslFactory,
        )
        return try {
            val info = client.helloInfo()
            if (info != null) {
                if (!keepClient) client.close()
                ProbeMatch(
                    host = host,
                    port = port,
                    token = token,
                    advertisedAddrs = info.addrs,
                    reusableClient = if (keepClient) client else null,
                    pushWake = info.push_wake,
                    deviceId = info.device_id ?: pairing.deviceId,
                    pcHasPush = info.push_registered,
                )
            } else {
                client.close()
                null
            }
        } catch (e: LanRevoked) {
            client.close()
            throw e
        } catch (_: IOException) {
            client.close()
            null
        }
    }

    /** True if the paired PC advertises direct LAN support (fingerprint present). */
    fun hasLanPairing(ctx: Context): Boolean {
        val p = SecureStore(ctx.applicationContext).loadPairing() ?: return false
        return p.lanFingerprint != null
    }

    /** Called by [LocalNetworkMonitor] on Wi-Fi/Ethernet changes: drops cache and re-arms discovery. */
    fun onNetworkChanged() {
        invalidate()
        rateLimiterLoaded.set(true)
        discoveryRateLimiter.onNetworkChanged()
    }

    /** Drops the cached client after an IO error or device-name change. */
    fun invalidate(expected: LanClient? = null) {
        synchronized(lock) {
            if (expected == null || cached === expected) {
                cached?.close()
                cached = null
                cachedDeviceName = null
                cachedNetwork = null
            }
        }
    }

    /** Full reset (after unpairing or pairing a new PC). */
    fun reset() {
        synchronized(lock) {
            cached?.close()
            cached = null
            cachedDeviceName = null
            cachedNetwork = null
        }
        rateLimiterLoaded.set(true)
        discoveryRateLimiter.reset()
    }

    private fun cache(client: LanClient, deviceName: String, network: Network?): LanClient {
        synchronized(lock) {
            cached?.takeIf { it !== client }?.close()
            cached = client
            cachedDeviceName = deviceName
            cachedNetwork = network
            return client
        }
    }
}

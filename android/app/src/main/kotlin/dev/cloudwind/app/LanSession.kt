package dev.cloudwind.app

import android.content.Context
import android.net.Network
import android.util.Log
import dev.cloudwind.core.DeviceMember
import dev.cloudwind.core.LanClient
import dev.cloudwind.core.LanPairReply
import dev.cloudwind.core.LanPairConflict
import dev.cloudwind.core.ScanEnrollment
import dev.cloudwind.core.LanDiscovery
import dev.cloudwind.core.LanDiscoveryRateLimiter
import dev.cloudwind.core.LanEndpoint
import dev.cloudwind.core.LanInvalidPairToken
import dev.cloudwind.core.LanRevoked
import dev.cloudwind.core.LanSubnetScanner
import dev.cloudwind.core.MdnsDiscovery
import dev.cloudwind.core.Pairing
import dev.cloudwind.core.upgradeGroup
import java.io.IOException
import java.net.Socket
import java.util.Collections
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicReference
import javax.net.ssl.SSLSocketFactory
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull

/**
 * Shared PC-finding logic and single cached keep-alive [LanClient] for the whole process.
 * Outbox polling, shelf sync, pending-op replay, and lazy thumbnail loads all reuse the same
 * pinned TLS connection pool, carrying `X-Cloudwind-Device-Name` on every request and updating
 * `Settings.pcName` from `hello` / `X-Cloudwind-Pc-Name`.
 *
 * Address recovery order:
 *  1. Persisted MRU "last good" + QR addresses raced against system mDNS (`_slipstream._tcp`,
 *     TXT `id` matching pinned fingerprint), so mDNS wins over stale addresses without delaying
 *     fast last-good hits or breaking older PCs that do not advertise mDNS.
 *  2. If Phase 1 fails on Wi-Fi/Ethernet, a rate-limited, bounded-concurrency `/24` subnet scan
 *     on the paired LAN port accepting only a host that passes pinned TLS verification and
 *     authenticates with this phone's per-device token (or deferred pair offer).
 */
object LanSession {
    private const val TAG = "CloudwindLan"
    private const val KNOWN_PROBE_CONCURRENCY = 4
    private const val KNOWN_PROBE_FIRST_CONNECT_MS = 1500
    private const val KNOWN_PROBE_CONNECT_MS = 1000
    private const val KNOWN_PROBE_READ_MS = 2500
    private const val MDNS_INFLIGHT_EXTRA_MS = 1500L

    private val lock = Any()
    private val enrollLock = Any()
    private val upgradeChecks = ConcurrentHashMap<String, Long>()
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
        /** True when `/hello` reported `"multi_category":true`. */
        val multiCategory: Boolean? = null,
    )

    internal sealed interface Enrollment {
        /** The phone is now one of the user's devices; everything else is done. */
        data class Joined(val name: String? = null, val offNetwork: Boolean = false) : Enrollment
        /** The computer only has the older protocol and gave this phone a token of its own. */
        data class Single(val pairing: Pairing) : Enrollment
        /** The same, but this phone already has shared collections, which such a computer cannot take part in. */
        data object TooOld : Enrollment
        data object Unreachable : Enrollment
    }

    /** Best-effort immediate enrollment right when a QR code is scanned on home Wi-Fi. */
    internal fun tryEnrollAtPair(ctx: Context, pairing: Pairing, deviceName: String): Enrollment {
        val app = ctx.applicationContext
        val fp = pairing.lanFingerprint ?: return Enrollment.Unreachable
        val port = pairing.lanPort ?: return Enrollment.Unreachable
        val pairToken = pairing.pairToken ?: return Enrollment.Single(pairing)
        val localNet = Device.localNetwork(app) ?: return Enrollment.Unreachable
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
                openSocket = boundSocket,
                sslFactory = sslFactory,
            )
            try {
                val push = SlipstreamPush.desiredRegistration(app)
                val reply = enroll(app, probe, fp, pairToken, deviceName, push)
                probe.close()
                if (reply.member != null) {
                    settings.pcOnNetwork = true
                    onComputerFound(app)
                    return Enrollment.Joined(reply.pc_name)
                }
                if (YourDevices.current(app) != null || ShelfDb(app).library.active) return Enrollment.TooOld
                SlipstreamPush.onPaired(app, reply.device_id, reply.push_wake, push, reply.push_registered)
                val resolvedPcName = reply.pc_name?.trim()?.takeIf { it.isNotEmpty() } ?: pairing.pcName
                settings.replaceLanHosts(host, reply.addrs)
                outboxStore.lastPort = port
                settings.pcOnNetwork = true
                if (resolvedPcName != null) settings.pcName = resolvedPcName
                discoveryRateLimiter.onConnected()
                settings.saveDiscoveryRateLimit(discoveryRateLimiter.snapshot())
                return Enrollment.Single(
                    pairing.copy(pairToken = null, deviceId = reply.device_id, lanToken = reply.lan_token, pcName = resolvedPcName),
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
        return Enrollment.Unreachable
    }

    /** Both routes offer the same membership request. Only the first accepted answer is installed. */
    internal suspend fun enrollInvitation(ctx: Context, pairing: Pairing, name: String): Enrollment = coroutineScope {
        val pin = pairing.lanFingerprint ?: return@coroutineScope Enrollment.Unreachable
        val port = pairing.lanPort ?: return@coroutineScope Enrollment.Unreachable
        val offer = pairing.pairToken ?: return@coroutineScope Enrollment.Unreachable
        val identity = YourDevices.publicKey()
        val list = YourDevices.current(ctx)
        val push = SlipstreamPush.desiredRegistration(ctx)
        val network = Device.localNetwork(ctx)
        val candidates = network?.let {
            LanDiscovery.orderKnownCandidates(
                lastGood = emptyList(),
                qrAddrs = pairing.lanAddrs,
                subnet = Device.localIpv4Subnet(ctx, it),
            ).take(4)
        }.orEmpty()
        val answers = Channel<Result<Pair<LanPairReply, Boolean>?>>(2)
        val lanDone = CompletableDeferred<Unit>()
        val lan = launch(Dispatchers.IO) {
            val result = try {
                runCatching {
                    if (network == null) return@runCatching null
                    val factory = LanClient.pinnedSslSocketFactory(pin)
                    for (host in candidates) {
                        ensureActive()
                        val reply = try {
                            LanClient(host, port, pin, "", connectTimeoutMs = 900, readTimeoutMs = 1500,
                                deviceName = name, openSocket = { network.socketFactory.createSocket() },
                                sslFactory = factory).use {
                                it.pair(offer, name, push, identity, list?.records, list?.accounts.orEmpty())
                            }
                        } catch (error: LanPairConflict) { throw error }
                        catch (error: LanInvalidPairToken) { throw error }
                        catch (_: IOException) { continue }
                        return@runCatching reply to false
                    }
                    null
                }
            } finally {
                lanDone.complete(Unit)
            }
            answers.send(result)
        }
        val relay = launch(Dispatchers.IO) {
            if (candidates.isNotEmpty()) withTimeoutOrNull(1_500) { lanDone.await() }
            answers.send(runCatching {
                ScanEnrollment.throughHub(BuildConfig.SLIPSTREAM_HUB_URL, pairing, name, push, identity, list)?.let { it to true }
            })
        }
        try {
            repeat(2) {
                val (reply, remote) = answers.receive().getOrThrow() ?: return@repeat
                if (!YourDevices.join(ctx, pin, identity, reply)) throw IOException("Invalid device enrollment")
                if (!remote) {
                    Settings(ctx).pcOnNetwork = true
                    onComputerFound(ctx)
                }
                return@coroutineScope Enrollment.Joined(reply.pc_name ?: pairing.pcName,
                    remote && YourDevices.current(ctx)?.cloudWith(pin.lowercase()) != true)
            }
            Enrollment.Unreachable
        } finally {
            lan.cancel()
            relay.cancel()
        }
    }

    /** Looks through the network for one of [computers], at most as often as for a single PC. */
    internal fun scanForComputer(
        ctx: Context,
        network: Network,
        computers: Collection<DeviceMember>,
        force: Boolean,
        shouldStop: () -> Boolean,
    ): Pair<String, LanEndpoint>? {
        val subnet = Device.localIpv4Subnet(ctx, network) ?: return null
        val settings = Settings(ctx)
        if (rateLimiterLoaded.compareAndSet(false, true)) discoveryRateLimiter.restore(settings.loadDiscoveryRateLimit())
        val key = Device.networkDiscoveryKey(network, subnet)
        if (!discoveryRateLimiter.tryAcquire(key, force)) return null
        var finished = false
        try {
            val factory = LanClient.pinnedSslSocketFactory(computers.mapTo(HashSet()) { it.id })
            val last = computers.flatMap { it.addrs }.mapNotNull(LanDiscovery::parseIpv4).map { it and 0xFF }.distinct()
            val hosts = subnet.scanCandidates(preferredLastOctets = last, exclude = emptySet()).map(LanDiscovery::formatIpv4)
            for (port in computers.map { it.port }.filter { it in 1..65535 }.distinct().take(2)) {
                val match = LanSubnetScanner.scan(hosts, openSocket = { network.socketFactory.createSocket() }, shouldStop = shouldStop) { host, socket ->
                    LanClient.identify(
                        host, port, factory, socket, LanDiscovery.DEFAULT_SCAN_CONNECT_TIMEOUT_MS, LanDiscovery.DEFAULT_SCAN_READ_TIMEOUT_MS,
                    ) to LanEndpoint(host, port)
                }
                if (match != null || shouldStop()) return match
            }
            finished = true
        } finally {
            if (finished) {
                discoveryRateLimiter.finish(key, found = false)
                settings.saveDiscoveryRateLimit(discoveryRateLimiter.snapshot())
            } else {
                discoveryRateLimiter.abort()
            }
        }
        return null
    }

    internal fun onComputerFound(ctx: Context) {
        discoveryRateLimiter.onConnected()
        Settings(ctx).saveDiscoveryRateLimit(discoveryRateLimiter.snapshot())
    }

    /**
     * Returns the cached [LanClient], or locates the PC by racing known/last-good addresses with
     * mDNS (`_slipstream._tcp`, TXT `id` matching the pinned fingerprint), falling back to a
     * rate-limited `/24` pinned-TLS subnet scan on Wi-Fi/Ethernet.
     * Throws [LanRevoked] if the pinned PC explicitly reports that this phone was unpaired.
     */
    @Synchronized // Prevent two callers from redeeming the same single-use offer or scanning concurrently.
    fun obtain(
        ctx: Context,
        openSocket: (() -> Socket)? = null,
        network: Network? = null,
        extraHints: List<String> = emptyList(),
        hintPort: Int? = null,
        mdnsHints: List<LanEndpoint> = emptyList(),
        forceDiscovery: Boolean = false,
        shouldStop: () -> Boolean = { false },
    ): LanClient? {
        val app = ctx.applicationContext
        val secure = SecureStore(app)
        if (!secure.hasPairing()) return null
        if (secure.hasGroup()) return DeviceLinks.first(app, force = forceDiscovery, shouldStop = shouldStop)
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
            tryUpgrade(app, reusable, secure.loadPairing()?.lanFingerprint, wantedName)
            if (secure.hasGroup()) return DeviceLinks.first(app, shouldStop = shouldStop)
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
        val knownEndpoints = LanDiscovery.orderCandidateEndpoints(
            mdnsEndpoints = mdnsHints,
            lastGood = settings.lastLanHosts,
            qrAddrs = pairing.lanAddrs,
            extraHints = extraHints,
            preferredPort = preferredPort,
            fallbackPort = qrPort,
            subnet = subnet,
        )

        // ---- Phase 1: Known / last-good addresses raced with live mDNS discovery ----
        val triedEndpoints = HashSet<LanEndpoint>()
        if (!shouldStop()) {
            val phase1Match = raceKnownAndMdns(
                app = app,
                knownEndpoints = knownEndpoints,
                fp = fp,
                pairing = pairing,
                deviceName = wantedName,
                secure = secure,
                settings = settings,
                outboxStore = outboxStore,
                probeSocketFactory = probeSocketFactory,
                sslFactory = sslFactory,
                localNet = localNet,
                shouldStop = shouldStop,
                triedOut = triedEndpoints,
            )
            if (phase1Match != null) {
                return finishMatch(app, phase1Match, fp, wantedName, settings, outboxStore, clientSocketFactory, sslFactory, openSocket == null, localNet)
            }
        }

        // ---- Phase 2: Rate-limited bounded /24 subnet scan fallback on Wi-Fi/Ethernet ----
        if (localNet != null && subnet != null && !shouldStop()) {
            val networkKey = Device.networkDiscoveryKey(localNet, subnet)
            if (discoveryRateLimiter.tryAcquire(networkKey, force = forceDiscovery)) {
                val triedIps = (knownEndpoints.map { it.host } + triedEndpoints.map { it.host })
                    .mapNotNull(LanDiscovery::parseIpv4)
                    .toSet()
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

    /**
     * Races known/last-good endpoints against live mDNS (`_slipstream._tcp`) discovery so fresh
     * mDNS announcements beat hanging stale addresses while fast last-good hits return immediately
     * and stop mDNS browsing.
     */
    private fun raceKnownAndMdns(
        app: Context,
        knownEndpoints: List<LanEndpoint>,
        fp: String,
        pairing: Pairing,
        deviceName: String,
        secure: SecureStore,
        settings: Settings,
        outboxStore: OutboxStore,
        probeSocketFactory: () -> Socket,
        sslFactory: SSLSocketFactory,
        localNet: Network?,
        shouldStop: () -> Boolean,
        triedOut: MutableSet<LanEndpoint>,
    ): ProbeMatch? {
        if (knownEndpoints.isEmpty() && localNet == null) return null

        val done = AtomicBoolean(false)
        val winner = AtomicReference<ProbeMatch?>(null)
        val fatal = AtomicReference<Throwable?>(null)
        val knownFinished = AtomicBoolean(knownEndpoints.isEmpty())
        val mdnsUnavailable = AtomicBoolean(localNet == null)
        val inFlightMdns = AtomicInteger(0)
        val probed = ConcurrentHashMap.newKeySet<LanEndpoint>()
        val activeSockets = Collections.newSetFromMap(ConcurrentHashMap<Socket, Boolean>())
        val workerThreads = CopyOnWriteArrayList<Thread>()
        val wakeMonitor = Object()

        fun notifyWake() {
            synchronized(wakeMonitor) { wakeMonitor.notifyAll() }
        }

        fun closeAllActive() {
            val iter = activeSockets.iterator()
            while (iter.hasNext()) {
                val s = iter.next()
                iter.remove()
                try { s.close() } catch (_: IOException) {}
            }
        }

        fun makeTrackedSocketFactory(localSockets: MutableList<Socket>): () -> Socket = {
            if (done.get() || shouldStop()) throw IOException("race cancelled")
            val sock = probeSocketFactory()
            activeSockets.add(sock)
            localSockets.add(sock)
            if (done.get() || shouldStop()) {
                activeSockets.remove(sock)
                try { sock.close() } catch (_: IOException) {}
                throw IOException("race cancelled")
            }
            sock
        }

        fun probeEndpoint(ep: LanEndpoint, connectMs: Int, readMs: Int) {
            if (done.get() || shouldStop()) return
            if (!probed.add(ep)) return
            val localSockets = ArrayList<Socket>(1)
            try {
                val hit = probeHost(
                    ctx = app,
                    host = ep.host,
                    port = ep.port,
                    fp = fp,
                    pairing = pairing,
                    deviceName = deviceName,
                    secure = secure,
                    settings = settings,
                    outboxStore = outboxStore,
                    openSocket = makeTrackedSocketFactory(localSockets),
                    sslFactory = sslFactory,
                    connectTimeoutMs = connectMs,
                    readTimeoutMs = readMs,
                    keepClient = false,
                )
                if (hit != null && winner.compareAndSet(null, hit)) {
                    done.set(true)
                    closeAllActive()
                    notifyWake()
                }
            } catch (e: LanRevoked) {
                if (fatal.compareAndSet(null, e)) {
                    done.set(true)
                    closeAllActive()
                    notifyWake()
                }
            } catch (e: LanInvalidPairToken) {
                if (fatal.compareAndSet(null, e)) {
                    done.set(true)
                    closeAllActive()
                    notifyWake()
                }
            } catch (_: IOException) {
            } catch (_: RuntimeException) {
            } finally {
                for (s in localSockets) {
                    activeSockets.remove(s)
                    try { s.close() } catch (_: IOException) {}
                }
            }
        }

        var mdnsBrowser: MdnsBrowser? = null
        val startNs = System.nanoTime()
        try {
            if (localNet != null && !shouldStop()) {
                val browser = MdnsBrowser(
                    context = app,
                    pinnedFingerprint = fp,
                    network = localNet,
                    onEndpoint = { ep ->
                        if (done.get() || shouldStop()) return@MdnsBrowser
                        if (ep in probed) return@MdnsBrowser
                        inFlightMdns.incrementAndGet()
                        val t = Thread({
                            try {
                                probeEndpoint(ep, KNOWN_PROBE_FIRST_CONNECT_MS, KNOWN_PROBE_READ_MS)
                            } finally {
                                inFlightMdns.decrementAndGet()
                                notifyWake()
                            }
                        }, "cw-mdns-probe").apply { isDaemon = true }
                        workerThreads.add(t)
                        t.start()
                    },
                    onUnavailable = {
                        mdnsUnavailable.set(true)
                        notifyWake()
                    },
                )
                mdnsBrowser = browser
                if (!browser.start()) {
                    mdnsUnavailable.set(true)
                }
            }

            if (knownEndpoints.isNotEmpty() && !shouldStop()) {
                val knownThread = Thread({
                    try {
                        probeEndpoint(knownEndpoints.first(), KNOWN_PROBE_FIRST_CONNECT_MS, KNOWN_PROBE_READ_MS)
                        val rest = knownEndpoints.drop(1)
                        if (rest.isNotEmpty() && !done.get() && !shouldStop()) {
                            val keyed = rest.mapIndexed { i, _ -> i.toString() }
                            val hit = LanSubnetScanner.scan(
                                hosts = keyed,
                                maxConcurrency = KNOWN_PROBE_CONCURRENCY,
                                openSocket = probeSocketFactory,
                                shouldStop = { done.get() || shouldStop() },
                            ) { idxStr, trackedSocket ->
                                val ep = rest[idxStr.toInt()]
                                if (!probed.add(ep)) return@scan null
                                probeHost(
                                    ctx = app,
                                    host = ep.host,
                                    port = ep.port,
                                    fp = fp,
                                    pairing = pairing,
                                    deviceName = deviceName,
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
                            if (hit != null && winner.compareAndSet(null, hit)) {
                                done.set(true)
                                closeAllActive()
                            }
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
                    } finally {
                        knownFinished.set(true)
                        notifyWake()
                    }
                }, "cw-known-race").apply { isDaemon = true }
                workerThreads.add(knownThread)
                knownThread.start()
            }

            while (!done.get() && !shouldStop()) {
                val elapsedMs = (System.nanoTime() - startNs) / 1_000_000L
                val mdnsDone = mdnsUnavailable.get() ||
                    (elapsedMs >= MdnsDiscovery.RACE_GRACE_MS && inFlightMdns.get() == 0) ||
                    elapsedMs >= MdnsDiscovery.RACE_GRACE_MS + MDNS_INFLIGHT_EXTRA_MS
                if (knownFinished.get() && mdnsDone) break
                var interrupted = false
                synchronized(wakeMonitor) {
                    if (!done.get() && !shouldStop()) {
                        try {
                            wakeMonitor.wait(100L)
                        } catch (_: InterruptedException) {
                            Thread.currentThread().interrupt()
                            interrupted = true
                        }
                    }
                }
                if (interrupted) break
            }
        } finally {
            done.set(true)
            try { mdnsBrowser?.close() } catch (_: Exception) {}
            closeAllActive()
            for (t in workerThreads) {
                try { t.join(200L) } catch (_: InterruptedException) {
                    Thread.currentThread().interrupt()
                    break
                }
            }
            triedOut.addAll(probed)
        }

        fatal.get()?.let { throw it }
        return winner.get()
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
    ): LanClient? {
        if (SecureStore(ctx).hasGroup()) return DeviceLinks.first(ctx)
        settings.recordLanHost(match.host, match.advertisedAddrs)
        outboxStore.lastPort = match.port
        settings.pcOnNetwork = true
        match.multiCategory?.let { settings.pcMultiCategory = it }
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
        tryUpgrade(ctx, client, fp, deviceName)
        if (SecureStore(ctx).hasGroup()) {
            client.close()
            return DeviceLinks.first(ctx)
        }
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
                    if (secure.hasGroup() || latest != null && !latest.lanToken.isNullOrEmpty()) return null
                    enroll(ctx, probe, fp, pendingOffer, deviceName, push).also { reply ->
                        if (reply.member == null) {
                            val updated = pairing.copy(
                                pairToken = null,
                                deviceId = reply.device_id,
                                lanToken = reply.lan_token,
                                pcName = reply.pc_name?.trim()?.takeIf { it.isNotEmpty() } ?: pairing.pcName,
                            )
                            secure.savePairing(updated)
                            updated.pcName?.let { settings.pcName = it }
                            SlipstreamPush.onPaired(ctx, reply.device_id, reply.push_wake, push, reply.push_registered)
                        }
                    }
                }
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
                // The code ran out before the computer could be reached. Waiting longer cannot help, only a new code.
                if (secure.hasGroup() || secure.loadPairing()?.pairToken != pendingOffer) null else throw LanRevoked()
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
                    multiCategory = info.multi_category,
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
        if (SecureStore(ctx.applicationContext).hasGroup()) return true
        val p = SecureStore(ctx.applicationContext).loadPairing() ?: return false
        return p.lanFingerprint != null
    }

    /** Called by [LocalNetworkMonitor] on Wi-Fi/Ethernet changes: drops cache and re-arms discovery. */
    fun onNetworkChanged() {
        DeviceLinks.reset()
        invalidate()
        rateLimiterLoaded.set(true)
        discoveryRateLimiter.onNetworkChanged()
    }

    /** Drops the cached client after an IO error or device-name change. */
    fun invalidate(expected: LanClient? = null) {
        if (expected?.computerId != null) { DeviceLinks.invalidate(expected); return }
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
        DeviceLinks.reset()
        upgradeChecks.clear()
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

    private fun enroll(ctx: Context, client: LanClient, pin: String, offer: String, name: String,
        push: dev.cloudwind.core.LanPushRegistration?): dev.cloudwind.core.LanPairReply {
        val key = YourDevices.publicKey()
        val group = YourDevices.current(ctx)
        val reply = client.pair(offer, name, push, key, group?.records, group?.accounts.orEmpty())
        YourDevices.join(ctx, pin, key, reply)
        return reply
    }

    private fun tryUpgrade(ctx: Context, client: LanClient, pin: String?, name: String) {
        if (pin == null || SecureStore(ctx).hasGroup()) return
        val now = android.os.SystemClock.elapsedRealtime()
        if (upgradeChecks[pin]?.let { now - it < 60_000 } == true) return
        upgradeChecks[pin] = now
        try {
            val key = YourDevices.publicKey()
            val reply = client.upgradeGroup(key, name)
            if (reply != null) YourDevices.join(ctx, pin, key, reply)
        } catch (e: LanRevoked) {
            throw e
        } catch (_: IOException) {
            // Keep the legacy token. A retry uses the same persistent device key.
        } catch (_: java.security.GeneralSecurityException) {
            // The key is unavailable at the moment: the same.
        }
    }
}

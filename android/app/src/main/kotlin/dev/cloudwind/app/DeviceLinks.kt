package dev.cloudwind.app

import android.content.Context
import android.net.Network
import android.os.SystemClock
import dev.cloudwind.core.CollectionsOff
import dev.cloudwind.core.DeviceMember
import dev.cloudwind.core.GroupSession
import dev.cloudwind.core.LanClient
import dev.cloudwind.core.LanDiscovery
import dev.cloudwind.core.LanEndpoint
import dev.cloudwind.core.LanEvent
import dev.cloudwind.core.LanEventListenerBusy
import dev.cloudwind.core.LanRevoked
import dev.cloudwind.core.MdnsDiscovery
import dev.cloudwind.core.OutboxUnsupported
import dev.cloudwind.core.ReconnectBackoff
import dev.cloudwind.core.ShelfSyncUnsupported
import dev.cloudwind.core.UploadInterrupted
import dev.cloudwind.core.openGroupSession
import java.io.IOException
import java.net.Socket
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.ThreadPoolExecutor
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import kotlin.random.Random
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.cancelChildren
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.drop
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.supervisorScope
import kotlinx.coroutines.withTimeoutOrNull

/**
 * Connections to the user's computers. One is kept per computer and shared by everything in the
 * process. Workers and the share sheet look for what they need and stop; while the app is open or
 * Instant receive is on, [hold] keeps every reachable computer linked and waits for its events.
 */
internal object DeviceLinks {
    private class Connection(val network: Network, val own: String, val client: LanClient) {
        @Volatile var checkedAt = SystemClock.elapsedRealtime()
    }

    private const val DIALERS = 6
    private const val CONNECT_MS = 1_500
    private const val SESSION_READ_MS = 5_000
    private const val SEARCH_MS = MdnsDiscovery.RACE_GRACE_MS + 3_500
    /** A connection unused for longer is asked for a sign of life before it is handed out. */
    private const val TRUSTED_MS = 15_000L
    private const val EVENT_WAIT_SECS = 50
    /** Changes that came from one computer are passed on to the others after a pause, together. */
    private const val RELAY_MS = 5_000L
    /** The longest pauses between two looks for a computer: somebody watches and none is there, one is there or nobody watches, neither. */
    private const val ALONE_VISIBLE_MS = 8_000L
    private const val MISSING_VISIBLE_MS = 60_000L
    private const val MISSING_MS = 300_000L

    private val connections = ConcurrentHashMap<String, Connection>()
    private val hints = ConcurrentHashMap<String, LanEndpoint>()
    private val installing = Any()
    private val dialers = ThreadPoolExecutor(DIALERS, DIALERS, 20, TimeUnit.SECONDS, LinkedBlockingQueue()) { job ->
        Thread(job, "slipstream-connect").apply { isDaemon = true }
    }.apply { allowCoreThreadTimeOut(true) }

    private val _online = MutableStateFlow(emptySet<String>())
    /** The computers this phone has a connection to. */
    val online: StateFlow<Set<String>> = _online

    @Synchronized private fun publish(ctx: Context?) {
        val online = if (holders == 0) emptySet() else links.values.asSequence()
            .filter { it.heardFromComputer && connections[it.id]?.client === it.lan }
            .mapTo(HashSet()) { it.id }
        _online.value = online
        ctx?.let {
            val settings = Settings(it)
            val connected = online.isNotEmpty()
            if (settings.pcOnNetwork != connected) settings.pcOnNetwork = connected
        }
    }

    // ==================== Finding computers ====================

    /** The first computer that answers, or only [target]. */
    fun first(ctx: Context, target: String? = null, force: Boolean = false, shouldStop: () -> Boolean = { false }): LanClient? {
        var result: LanClient? = null
        search(ctx, target?.let(::setOf), force, shouldStop) { result = it; false }
        return result
    }

    /** Runs [use] for each computer as soon as it answers, until that returns false. */
    fun eachReachable(ctx: Context, shouldStop: () -> Boolean = { false }, force: Boolean = false, use: (LanClient) -> Boolean) =
        search(ctx, null, force, shouldStop, use)

    /** The computers that are connected right now, without looking for others. */
    fun connected(ctx: Context): List<LanClient> {
        val network = Device.localNetwork(ctx) ?: return emptyList()
        val state = YourDevices.current(ctx) ?: return emptyList()
        return state.reachable.mapNotNull { current(it.id, network, state.own)?.client }
    }

    private fun current(id: String, network: Network, own: String) =
        connections[id]?.takeIf { it.network == network && it.own == own }

    private fun alive(ctx: Context, connection: Connection): Boolean {
        if (SystemClock.elapsedRealtime() - connection.checkedAt < TRUSTED_MS) return true
        if (connection.client.helloInfo() == null) {
            invalidate(connection.client, ctx)
            return false
        }
        connection.checkedAt = SystemClock.elapsedRealtime()
        return true
    }

    private fun search(ctx: Context, wanted: Set<String>?, force: Boolean, shouldStop: () -> Boolean, found: (LanClient) -> Boolean) {
        val network = Device.localNetwork(ctx) ?: return
        val state = YourDevices.current(ctx) ?: return
        val missing = LinkedHashMap<String, DeviceMember>()
        var any = false
        for (device in state.reachable) {
            if (wanted != null && device.id !in wanted) continue
            val ready = current(device.id, network, state.own)?.takeIf { alive(ctx, it) }
            if (shouldStop()) return
            if (ready == null) {
                missing[device.id] = device
            } else {
                any = true
                if (!found(ready.client)) return
            }
        }
        if (missing.isEmpty()) return
        if (!dial(ctx, network, state.own, missing, shouldStop) { any = true; found(it) }) return
        if (any || shouldStop()) return
        // Nothing answered at its last address and nothing was announced: look through the network.
        val (id, endpoint) = LanSession.scanForComputer(ctx, network, missing.values, force, shouldStop) ?: return
        try {
            connect(ctx, network, state.own, id, endpoint)?.let(found)
        } catch (e: LanRevoked) {
            throw e
        } catch (_: IOException) {
            // Gone again.
        }
    }

    /** False when [found] wants no more. Every known and announced address is tried at the same time. */
    private fun dial(
        ctx: Context,
        network: Network,
        own: String,
        missing: MutableMap<String, DeviceMember>,
        shouldStop: () -> Boolean,
        found: (LanClient) -> Boolean,
    ): Boolean {
        val ended = AtomicBoolean(false)
        val running = AtomicInteger(0)
        val results = LinkedBlockingQueue<Any>()
        val tried = ConcurrentHashMap.newKeySet<Pair<String, LanEndpoint>>()
        fun submit(id: String, endpoint: LanEndpoint) {
            if (!tried.add(id to endpoint)) return
            running.incrementAndGet()
            dialers.execute {
                try {
                    if (!ended.get() && !shouldStop()) connect(ctx, network, own, id, endpoint)?.let(results::put)
                } catch (e: LanRevoked) {
                    results.put(e)
                } catch (_: Exception) {
                    // Not there, or not ready to answer.
                } finally {
                    running.decrementAndGet()
                    results.put(Unit)
                }
            }
        }
        val ids = missing.keys.toSet()
        val started = SystemClock.elapsedRealtime()
        val browser = browse(ctx, network, ids) { id, endpoint ->
            hints[id] = endpoint
            submit(id, endpoint)
        }
        try {
            val known = missing.values.map { it.id to endpoints(it) }
            for (i in 0 until (known.maxOfOrNull { it.second.size } ?: 0)) {
                for ((id, list) in known) list.getOrNull(i)?.let { submit(id, it) }
            }
            while (missing.isNotEmpty() && !shouldStop()) {
                when (val result = results.poll(100, TimeUnit.MILLISECONDS)) {
                    is LanClient -> if (missing.remove(result.computerId) != null && !found(result)) return false
                    is LanRevoked -> throw result
                }
                val elapsed = SystemClock.elapsedRealtime() - started
                if (results.isEmpty() && (elapsed >= SEARCH_MS || elapsed >= MdnsDiscovery.RACE_GRACE_MS && running.get() == 0)) break
            }
        } catch (_: InterruptedException) {
            Thread.currentThread().interrupt()
            return false
        } finally {
            ended.set(true)
            browser.close()
        }
        return true
    }

    private fun browse(ctx: Context, network: Network, ids: Set<String>, found: (String, LanEndpoint) -> Unit) = MdnsBrowser(
        ctx, "", network, {}, groupEndpoint = { found(it.deviceId, LanEndpoint(it.host, it.port)) }, acceptsDevice = ids::contains,
    ).also { it.start() }

    private fun endpoints(device: DeviceMember): List<LanEndpoint> =
        (listOfNotNull(hints[device.id]) + device.addrs.map { LanEndpoint(it, device.port) }).distinct()
            .filter { it.port in 1..65535 && LanDiscovery.parseIpv4(it.host)?.let(LanDiscovery::isPrivateLanIpv4) == true }

    /** Opens a session with exactly this computer, as its certificate is the id. */
    private fun connect(ctx: Context, network: Network, own: String, id: String, endpoint: LanEndpoint): LanClient? {
        current(id, network, own)?.let { return it.client }
        val socket = { network.socketFactory.createSocket() }
        val factory = LanClient.pinnedSslSocketFactory(id)
        val session = GroupSession(SystemClock::elapsedRealtime) {
            val record = YourDevices.refreshOwn(ctx)?.takeIf { it.own == own }?.ownRecord ?: throw IOException("This phone is not one of the devices")
            LanClient(endpoint.host, endpoint.port, id, "", CONNECT_MS, SESSION_READ_MS, openSocket = socket, sslFactory = factory)
                .use { it.openGroupSession(id, record, YourDevices::sign) }
        }
        val client = LanClient(
            endpoint.host, endpoint.port, id, "", CONNECT_MS, deviceName = Settings(ctx).effectiveDeviceName(),
            openSocket = socket, sslFactory = factory, computerId = id, session = session,
            canTransfer = { YourDevices.current(ctx)?.let { !it.setAside(id) } == true },
        )
        var kept = false
        try {
            YourDevices.exchange(ctx, client)
            if (client.helloInfo() == null) return null
            synchronized(installing) {
                // The exchange can have shown that this computer has left meanwhile.
                val state = YourDevices.current(ctx)?.takeIf { it.own == own }
                if (state?.computer(id) == null) return null
                current(id, network, own)?.let { return it.client }
                connections.put(id, Connection(network, own, client))?.client?.close()
                kept = true
            }
            hints[id] = endpoint
            LanSession.onComputerFound(ctx)
            publish(ctx)
            return client
        } finally {
            if (!kept) client.close()
        }
    }

    fun invalidate(client: LanClient, ctx: Context? = null) {
        val id = client.computerId ?: return
        connections.computeIfPresent(id) { _, connection -> connection.takeIf { it.client !== client } }
        links[id]?.takeIf { it.lan === client }?.job?.cancel()
        client.close()
        YourDevices.forgetTold(id)
        publish(ctx)
    }

    fun drop(id: String) {
        connections[id]?.client?.let { invalidate(it) }
        links[id]?.job?.cancel()
    }

    fun reset() {
        links.values.forEach { it.job?.cancel() }
        connections.values.forEach { invalidate(it.client) }
        hints.clear()
    }

    // ==================== Standing links ====================

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val wake = Channel<Unit>(Channel.CONFLATED)
    private val links = ConcurrentHashMap<String, Link>()
    private var holders = 0
    private var hub: Job? = null
    @Volatile private var visible = 0

    /** Looks for the missing computers now instead of at the next turn. */
    fun nudge() { wake.trySend(Unit) }

    /** Keeps the links while the caller runs. Several callers share them. Returns when this phone has no devices any more. */
    suspend fun hold(ctx: Context, onScreen: Boolean) {
        val app = ctx.applicationContext
        val job = synchronized(this) {
            holders++
            if (onScreen) visible++
            hub?.takeIf(Job::isActive) ?: scope.launch { run(app) }.also { hub = it }
        }
        nudge()
        try {
            job.join()
        } finally {
            synchronized(this) {
                holders--
                if (onScreen) visible--
                if (holders == 0) {
                    hub?.cancel()
                    hub = null
                    publish(app)
                }
            }
        }
    }

    private suspend fun run(ctx: Context) = supervisorScope {
        ShelfDb(ctx).library.prune()
        launch { Device.networkChanges.drop(1).collect { nudge() } }
        launch { DataChangeBus.localEdits.drop(1).collect { links.values.forEach(Link::tell) } }
        launch { DataChangeBus.devicesVersion.drop(1).collect { links.values.forEach(Link::tell); nudge() } }
        launch { DataChangeBus.shelfVersion.drop(1).collectLatest { delay(RELAY_MS); links.values.forEach(Link::tell) } }
        val mine = ConcurrentHashMap<String, Link>()
        var attempt = 0
        try {
            while (true) {
                ensureActive()
                val ids = YourDevices.current(ctx)?.reachable?.mapTo(HashSet()) { it.id } ?: break
                mine.filterKeys { it !in ids }.values.forEach { it.job?.cancel() }
                val network = Device.localNetwork(ctx)
                if (network != null && !mine.keys.containsAll(ids)) {
                    search(ctx, ids - mine.keys, force = false, shouldStop = { !isActive }) { lan ->
                        val link = Link(ctx, lan)
                        mine[link.id] = link
                        links[link.id] = link
                        link.job = launch { link.run() }.apply {
                            invokeOnCompletion {
                                mine.remove(link.id, link)
                                links.remove(link.id, link)
                                publish(ctx)
                                nudge()
                            }
                        }
                        true
                    }
                }
                publish(ctx)
                val missing = ids - mine.keys
                if (network == null || missing.isEmpty()) {
                    attempt = 0
                    wake.receive()
                    continue
                }
                val alone = mine.isEmpty()
                // A computer that was there a moment ago is often back soon, at the same address and so without news.
                val longest = when {
                    alone && visible > 0 -> ALONE_VISIBLE_MS
                    alone || visible > 0 -> MISSING_VISIBLE_MS
                    else -> MISSING_MS
                }
                val pause = ReconnectBackoff.delayMs(attempt++, Random.nextDouble(), longest)
                if (waitForNews(ctx, network, missing.takeIf { alone || visible > 0 }, pause)) attempt = 0
            }
        } catch (e: LanRevoked) {
            RevocationHandler.handleRevoked(ctx, e)
        } finally {
            coroutineContext.cancelChildren()
        }
    }

    /** Computers announce themselves when they wake up. Listening for that is only worth it when none is linked or somebody looks. */
    private suspend fun waitForNews(ctx: Context, network: Network, listenFor: Set<String>?, pause: Long): Boolean {
        val browser = listenFor?.let { ids ->
            browse(ctx, network, ids) { id, endpoint -> if (hints.put(id, endpoint) != endpoint) nudge() }
        }
        return try {
            withTimeoutOrNull(pause) { wake.receive(); true } ?: false
        } finally {
            browser?.close()
        }
    }

    /** One computer: one parked request for its events, and work only when there is something to do. */
    private class Link(private val ctx: Context, val lan: LanClient) {
        val id = lan.computerId!!
        @Volatile var job: Job? = null
        @Volatile var heardFromComputer = false
            private set
        @Volatile private var parked: Socket? = null
        private val pull = AtomicBoolean(true)
        private val collections = Channel<Unit>(Channel.CONFLATED)
        private val outbox = Channel<Unit>(Channel.CONFLATED)

        /** There may be something this computer does not know. */
        fun tell() { collections.trySend(Unit) }

        suspend fun run() {
            try {
                coroutineScope {
                    // Ending the link also ends the request that waits for events.
                    launch { try { awaitCancellation() } finally { runCatching { parked?.close() } } }
                    launch { for (turn in collections) exchangeCollections() }
                    launch { for (turn in outbox) receiveOutbox() }
                    try {
                        waitForEvents()
                    } catch (e: IOException) {
                        // First of all, or a file that is still being read keeps this link, and with it the next one, waiting.
                        invalidate(lan, ctx)
                        throw e
                    }
                }
            } catch (e: LanRevoked) {
                RevocationHandler.handleRevoked(ctx, e)
            } catch (_: IOException) {
                invalidate(lan, ctx)
            }
        }

        private suspend fun waitForEvents() {
            // The cursors come first, so nothing can slip in between them and the first reading.
            var event: LanEvent? = null
            while (true) {
                currentCoroutineContext().ensureActive()
                val started = SystemClock.elapsedRealtime()
                val before = event
                val next = try {
                    lan.events(
                        afterOutbox = before?.outbox_generation, sinceShelf = before?.shelf_cursor, after = before?.generation,
                        waitSecs = if (before == null) 0 else EVENT_WAIT_SECS, onSocket = { parked = it },
                    )
                } catch (_: LanEventListenerBusy) {
                    heard()
                    if (before == null) {
                        // An older computer still holds the request of a lost connection. What waits there need not.
                        pull.set(true)
                        tell()
                        outbox.trySend(Unit)
                    }
                    delay(5_000)
                    continue
                } catch (_: OutboxUnsupported) {
                    // A computer without events is asked now and then.
                    heard()
                    pull.set(true)
                    tell()
                    delay(MISSING_MS)
                    continue
                }
                heard()
                val news = before == null || next.hasShelf || next.shelf_cursor != before.shelf_cursor
                val offers = before == null || next.hasOutbox || next.outbox_generation != before.outbox_generation
                if (news) {
                    pull.set(true)
                    tell()
                }
                if (offers) outbox.trySend(Unit)
                if (before != null && SystemClock.elapsedRealtime() - started < 1_000) delay(if (news || offers) 250 else 3_000)
                event = next
            }
        }

        private fun heard() {
            val connection = connections[id]?.takeIf { it.client === lan } ?: return
            connection.checkedAt = SystemClock.elapsedRealtime()
            if (!heardFromComputer) {
                heardFromComputer = true
                publish(ctx)
                SendScheduler.computerAnswers(ctx)
            }
        }

        private suspend fun exchangeCollections() {
            val context = currentCoroutineContext()
            var pause = 3_000L
            while (true) {
                context.ensureActive()
                val read = pull.getAndSet(false)
                try {
                    YourDevices.exchange(ctx, lan)
                    SharedCollections.sync(ctx, lan, read) { !context.isActive }
                    return
                } catch (_: CollectionsOff) {
                    return
                } catch (_: ShelfSyncUnsupported) {
                    return
                } catch (_: UploadInterrupted) {
                    return
                } catch (e: LanRevoked) {
                    throw e
                } catch (e: IOException) {
                    if (read) pull.set(true)
                    if (lan.helloInfo() == null) throw e
                }
                delay(pause)
                pause = (pause * 2).coerceAtMost(60_000)
            }
        }

        private suspend fun receiveOutbox() {
            val context = currentCoroutineContext()
            val receiver = OutboxReceiver(ctx)
            var pause = 0L
            while (true) {
                context.ensureActive()
                val started = SystemClock.elapsedRealtime()
                val outcome = OutboxDrainLoop.drain(shouldStop = { !context.isActive }) {
                    receiver.check(0, shouldStop = { !context.isActive }, connection = lan)
                }.lastOutcome
                if (outcome == OutboxReceiver.Outcome.Stopped) OutboxScheduler.checkSoon(ctx)
                when (outcome) {
                    is OutboxReceiver.Outcome.Checked -> if (outcome.received > 0 || outcome.offered <= outcome.deferred) return
                    OutboxReceiver.Outcome.Busy -> Unit
                    OutboxReceiver.Outcome.PcNotFound -> if (lan.helloInfo() == null) throw IOException("Connection lost")
                    else -> return
                }
                pause = OutboxPolling.nextDelayMs(outcome, pause, SystemClock.elapsedRealtime() - started)
                delay(pause)
            }
        }
    }
}

package dev.cloudwind.app

import android.content.Context
import android.net.Network
import android.os.SystemClock
import dev.cloudwind.core.DeviceMember
import dev.cloudwind.core.GroupSession
import dev.cloudwind.core.LanClient
import dev.cloudwind.core.LanDiscovery
import dev.cloudwind.core.LanEndpoint
import dev.cloudwind.core.LanRevoked
import dev.cloudwind.core.MdnsDiscovery
import dev.cloudwind.core.OutboxUnsupported
import dev.cloudwind.core.ReconnectBackoff
import dev.cloudwind.core.openGroupSession
import java.io.IOException
import java.net.Socket
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.ExecutionException
import java.util.concurrent.ExecutorCompletionService
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import kotlin.random.Random
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.collect
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.selects.select
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull

internal object DeviceLinks {
    private data class Connection(val network: Network, val own: String, val client: LanClient)
    private val connections = ConcurrentHashMap<String, Connection>()
    private val hints = ConcurrentHashMap<String, LanEndpoint>()
    private val dialing = Executors.newFixedThreadPool(4) { job ->
        Thread(job, "slipstream-connect").apply { isDaemon = true }
    }
    private val connectLocks = ConcurrentHashMap<String, Any>()
    private val listeners = ConcurrentHashMap.newKeySet<String>()
    private val eventSockets = ConcurrentHashMap<String, Socket>()
    private val syncedMembers = ConcurrentHashMap<String, String>()

    fun connectedIds(): Set<String> = connections.keys.toSet()

    fun first(ctx: Context, target: String? = null, shouldStop: () -> Boolean = { false }): LanClient? =
        find(ctx, target, first = true, shouldStop).firstOrNull()

    fun reachable(ctx: Context, shouldStop: () -> Boolean = { false }): List<LanClient> =
        find(ctx, null, first = false, shouldStop)

    private fun find(ctx: Context, target: String?, first: Boolean, shouldStop: () -> Boolean): List<LanClient> {
        val net = Device.localNetwork(ctx) ?: return emptyList()
        val state = YourDevices.load(ctx) ?: return emptyList()
        val devices = computers(state).filter { target == null || it.id == target }
        if (devices.isEmpty()) return emptyList()
        val ready = devices.mapNotNull { current(it.id, net, state.own) }
        if (first && ready.isNotEmpty() || ready.size == devices.size) return ready
        val missing = devices.filter { device -> ready.none { it.computerId == device.id } }
        val accepted = missing.mapTo(hashSetOf(), DeviceMember::id)
        val discovered = java.util.concurrent.LinkedBlockingQueue<String>()
        val browser = MdnsBrowser(ctx, "", net, {}, groupEndpoint = { endpoint ->
            val next = LanEndpoint(endpoint.host, endpoint.port)
            if (hints.put(endpoint.deviceId, next) != next) discovered.offer(endpoint.deviceId)
        }, acceptsDevice = accepted::contains)
        val completion = ExecutorCompletionService<LanClient?>(dialing)
        val requested = mutableMapOf<String, java.util.concurrent.Future<LanClient?>>()
        fun submit(device: DeviceMember) {
            if (requested[device.id]?.isDone == false) return
            requested[device.id] = completion.submit { connect(ctx, net, state.own, device, shouldStop) }
        }
        val result = ready.toMutableList()
        val deadline = SystemClock.elapsedRealtime() + MdnsDiscovery.RACE_GRACE_MS + 3500
        try {
            browser.start()
            missing.forEach(::submit)
            while (!shouldStop() && SystemClock.elapsedRealtime() < deadline) {
                val found = completion.poll(100, TimeUnit.MILLISECONDS)
                val client = try { found?.get() } catch (e: ExecutionException) {
                    if (e.cause is LanRevoked) throw LanRevoked()
                    null
                }
                if (client != null && result.none { it.computerId == client.computerId }) {
                    result += client
                    if (first || result.size == devices.size) break
                }
                while (true) {
                    val id = discovered.poll() ?: break
                    missing.firstOrNull { it.id == id }?.let(::submit)
                }
                if (requested.values.all { it.isDone } && SystemClock.elapsedRealtime() >= deadline - 3500) break
            }
        } catch (_: InterruptedException) {
            Thread.currentThread().interrupt()
        } finally {
            browser.close()
        }
        return result
    }

    private fun computers(state: YourDevices.Stored) = state.records.filter { it.active && it.kind == "computer" }

    private fun current(id: String, network: Network, own: String) = connections[id]
        ?.takeIf { it.network == network && it.own == own }?.client

    private fun connect(ctx: Context, net: Network, ownId: String, device: DeviceMember, stop: () -> Boolean): LanClient? =
        synchronized(connectLocks.computeIfAbsent(device.id) { Any() }) {
            current(device.id, net, ownId)?.let { return@synchronized it }
            val state = YourDevices.load(ctx)?.takeIf { it.own == ownId } ?: return@synchronized null
            if (state.records.none { it.id == device.id && it.active }) return@synchronized null
            val endpoints = (listOfNotNull(hints[device.id]) + device.addrs.take(8).map { LanEndpoint(it, device.port) }).distinct()
            for (endpoint in endpoints) {
                if (stop() || endpoint.port !in 1..65535 || LanDiscovery.parseIpv4(endpoint.host)
                        ?.let(LanDiscovery::isPrivateLanIpv4) != true) continue
                val socket = { net.socketFactory.createSocket() }
                val session = GroupSession(open = {
                    val own = YourDevices.updateLocal(ctx)?.takeIf { it.own == ownId }?.records
                        ?.firstOrNull { it.id == ownId && it.active } ?: throw IOException("Device session ended")
                    LanClient(endpoint.host, endpoint.port, device.id, "", openSocket = socket).use { bootstrap ->
                        bootstrap.openGroupSession(device.id, own, YourDevices::sign)
                    }
                }, elapsedMs = SystemClock::elapsedRealtime)
                val client = LanClient(endpoint.host, endpoint.port, device.id, "", deviceName = Settings(ctx).effectiveDeviceName(),
                    openSocket = socket, computerId = device.id, session = session)
                var keep = false
                try {
                    if (client.helloInfo() == null) continue
                    exchange(ctx, client, force = true)
                    if (YourDevices.load(ctx)?.takeIf { it.own == ownId }?.records?.none { it.id == device.id && it.active } != false) continue
                    connections.put(device.id, Connection(net, ownId, client))?.client?.close()
                    keep = true
                    hints[device.id] = endpoint
                    SecureStore(ctx).clearLegacyPairing()
                    Settings(ctx).apply { pcMultiCategory = true; pcOnNetwork = true }
                    DataChangeBus.notifyShelfChanged()
                    return@synchronized client
                } catch (e: LanRevoked) {
                    RevocationHandler.handleRevoked(ctx)
                    throw e
                } catch (_: IOException) {
                    // Try the next known address or a fresh mDNS advertisement.
                } finally {
                    if (!keep) client.close()
                }
            }
            null
        }

    fun exchange(ctx: Context, client: LanClient, force: Boolean = false) {
        val id = client.computerId ?: return
        val state = YourDevices.updateLocal(ctx) ?: return
        val digest = dev.cloudwind.core.DeviceGroup(state.records).digest()
        if (!force && syncedMembers[id] == digest) return
        YourDevices.exchange(ctx, client)
        syncedMembers[id] = digest
    }

    fun invalidate(client: LanClient) {
        val id = client.computerId ?: return
        connections.computeIfPresent(id) { _, value ->
            if (value.client !== client) value else {
                runCatching { eventSockets.remove(id)?.close() }
                value.client.close()
                syncedMembers.remove(id)
                DataChangeBus.notifyShelfChanged()
                null
            }
        }
    }

    fun reset() {
        eventSockets.values.forEach { runCatching { it.close() } }
        eventSockets.clear()
        connections.values.forEach { it.client.close() }
        connections.clear()
        hints.clear()
        syncedMembers.clear()
    }

    suspend fun listen(ctx: Context, active: () -> Boolean, onState: (Boolean) -> Unit) = coroutineScope {
        val jobs = mutableMapOf<String, Job>()
        val wake = Channel<Unit>(Channel.CONFLATED)
        val discovery = launch {
            Device.networkChanges.collect {
                eventSockets.values.forEach { socket -> runCatching { socket.close() } }
                wake.trySend(Unit)
            }
        }
        val changes = launch { DataChangeBus.shelfVersion.collect { wake.trySend(Unit) } }
        var attempt = 0
        try {
            while (isActive && active()) {
                val state = withContext(Dispatchers.IO) { YourDevices.load(ctx) } ?: break
                val ids = computers(state).mapTo(hashSetOf(), DeviceMember::id)
                jobs.keys.retainAll(ids)
                val connected = withContext(Dispatchers.IO) { reachable(ctx) { !isActive || !active() } }
                onState(connected.isNotEmpty())
                for (lan in connected) {
                    val id = lan.computerId ?: continue
                    if (jobs[id]?.isActive == true || !listeners.add(id)) continue
                    jobs[id] = launch(Dispatchers.IO) {
                        try { listenTo(ctx, lan) { !isActive || !active() } }
                        finally { listeners.remove(id); wake.trySend(Unit) }
                    }
                }
                val complete = connected.size == ids.size
                val delayMs = if (complete) 60_000 else ReconnectBackoff.delayMs(attempt++, Random.nextDouble())
                if (complete) attempt = 0
                withTimeoutOrNull(delayMs) { select<Unit> { wake.onReceive {} } }
            }
        } catch (_: LanRevoked) {
            RevocationHandler.handleRevoked(ctx)
        } finally {
            jobs.forEach { (id, job) -> job.cancel(); runCatching { eventSockets.remove(id)?.close() } }
            discovery.cancel()
            changes.cancel()
            wake.close()
        }
    }

    private suspend fun listenTo(ctx: Context, lan: LanClient, stop: () -> Boolean) {
        val id = lan.computerId ?: return
        val receiver = OutboxReceiver(ctx)
        val shelf = ShelfSyncManager(ctx)
        val db = ShelfDb(ctx)
        try {
            var event = lan.events(waitSecs = 0)
            var drain = true
            while (!stop() && YourDevices.load(ctx)?.records?.any { it.id == id && it.active } == true) {
                if (drain) {
                    val summary = OutboxDrainLoop.drain(shouldStop = stop) { receiver.check(0, shouldStop = stop, connection = lan) }
                    if (summary.lastOutcome == OutboxReceiver.Outcome.Revoked) return
                }
                val outcome = shelf.syncOnce(0, shouldStop = stop, connection = lan)
                if (outcome == ShelfSyncManager.Outcome.Revoked) return
                event = try {
                    lan.events(afterOutbox = event.outbox_generation, after = event.generation,
                        sinceLibrary = db.libraryCursor(id), waitSecs = 25, onSocket = { eventSockets[id] = it })
                } finally {
                    eventSockets.remove(id)
                }
                drain = event.hasOutbox || event.isLegacy
            }
        } catch (_: LanRevoked) {
            RevocationHandler.handleRevoked(ctx)
        } catch (_: OutboxUnsupported) {
            while (!stop()) {
                shelf.syncOnce(0, shouldStop = stop, connection = lan)
                delay(25_000)
            }
        } catch (_: IOException) {
            if (!stop()) invalidate(lan)
        }
    }
}

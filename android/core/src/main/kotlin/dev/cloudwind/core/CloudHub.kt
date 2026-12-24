package dev.cloudwind.core

import dev.cloudwind.core.CloudException.Reason
import java.io.IOException
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import kotlin.math.abs
import kotlin.random.Random

/** The optional on-screen connection. Drive remains the durable copy. */
class CloudHub private constructor(
    private val url: java.net.URI,
    private val own: String,
    private val db: SqlDb,
    private val drive: DriveStore?,
    private val engine: () -> CloudEngine?,
    private val library: SharedLibrary,
    private val connector: HubConnector,
    private val wall: () -> Long,
    private val ticks: () -> Long,
    private val jitter: (Long) -> Long,
    private val group: (() -> DeviceList?)? = null,
    private val mergeDevices: ((String, MemberList) -> Unit)? = null,
    private val keepKey: ((GroupHubKey) -> Unit)? = null,
) {
    class Presence internal constructor(private val key: HubKey? = null, private val addresses: Set<String> = emptySet()) {
        val connected get() = key != null
        fun online(id: String) = key?.address(id) in addresses
    }

    private class Choice(val file: DriveObject, val key: GroupHubKey, val sealed: String?)
    private class Draft(val path: String, val body: ByteArray, val key: GroupHubKey)
    private var chosen: Choice? = null
    private val room = MutableStateFlow<GroupHubKey?>(null)
    fun update(key: GroupHubKey?) { room.value = key }
    fun membershipChanged() { connection?.members?.trySend(Unit) }
    fun flushMembership(proposed: DeviceList? = null) { connection?.tellDevices(proposed) }
    private fun cloudActive() = engine() != null
    private var draft: Draft? = null
    private val _presence = MutableStateFlow(Presence())
    val presence: StateFlow<Presence> = _presence
    @Volatile private var connection: Live? = null

    init {
        drive?.published = ::published
    }

    fun published(key: String) { if (cloudActive()) connection?.published(key) }

    /** Runs after the engine has seen the complete inventory and after device removals merge. */
    @Synchronized fun keys(
        rotate: Boolean = false, stop: () -> Boolean = DriveStore.NEVER, store: DriveStore? = drive, now: Long = wall(),
    ) {
        val drive = store ?: return
        val list = group?.invoke()
        val latest = Stamps.latest(list?.clock ?: ClockState(), now)
        val objects = db.query(
            "SELECT id, key, size, sha256, modified FROM cloud_objects WHERE key >= ? AND key < ? ORDER BY key DESC, id DESC",
            HubWire.PREFIX, HubWire.PREFIX.dropLast(1) + "0",
        ) { DriveObject(it.string(0), it.string(1), it.long(2), it.text(3), it.text(4), null) }
            .filter { HubWire.generation(it.key) != null }
        val candidates = objects.filter { HubWire.counts(it.key, latest) }

        val current = candidates.firstNotNullOfOrNull { file ->
            chosen?.takeIf {
                it.file.id == file.id && it.file.key == file.key &&
                    (file.sha256?.let { hash -> hash == it.file.sha256 } ?: (file.modified == it.file.modified))
            } ?: load(drive, file, stop)
        }
        var winner = current
        val local = list?.hub?.takeIf { it.counts(latest) }
        val newer = local?.takeIf { it.path > current?.file?.key.orEmpty() && it.bytes() != null }
        if (rotate || current == null || newer != null) {
            val generation = maxOf(current?.let { HubWire.generation(it.file.key) } ?: 0,
                local?.let { HubWire.generation(it.path) } ?: 0) + 1
            if (generation > latest / 1000) throw cloudError(Reason.INVALID)
            val pending = if (newer != null && !rotate) Draft(newer.path, HubWire.keyBody(newer.bytes()!!), newer)
                else draft?.takeIf { HubWire.generation(it.path) == generation } ?: ByteArray(32).also(HubWire.random::nextBytes)
                    .let { raw -> GroupHubKey.from(HubWire.keyPath(generation), raw).let { Draft(it.path, HubWire.keyBody(raw), it) } }
                    .also { draft = it }
            val body = pending.body
            val file = drive.put(pending.path, StagedFile(sha256Hex(body), body.size.toLong()), stop) { body.inputStream() }
            db.transaction {
                db.run("INSERT OR REPLACE INTO cloud_objects(id, key, size, sha256, modified, read) VALUES (?, ?, ?, ?, ?, 1)",
                    file.id, file.key, file.size, file.sha256, file.modified)
                drive.finished(file.key)
            }
            winner = Choice(file, pending.key, drive.secrets.seal(body.decodeToString()))
        }
        draft = null
        if (winner !== chosen) {
            if (winner.sealed != null && winner.file.sha256 != null) {
                db.run("INSERT OR REPLACE INTO cloud_hub(id, file, sha256, body) VALUES (1, ?, ?, ?)",
                    winner.file.id, winner.file.sha256, winner.sealed)
            }
            // The old room needs to see the rotation and any introductions published with it.
            connection?.flushLook()
            chosen = winner
            if (group == null) update(winner.key) else keepKey?.invoke(winner.key)
        }
        for (file in objects) if (file.id != winner.file.id) {
            try {
                drive.delete(file.id)
                db.run("DELETE FROM cloud_objects WHERE id = ?", file.id)
            } catch (_: IOException) {
                // Its path cannot win. Try cleanup after another look.
            }
        }
    }

    private fun load(drive: DriveStore, file: DriveObject, stop: () -> Boolean): Choice? = try {
        val sealed = file.sha256?.let { hash ->
            db.first("SELECT body FROM cloud_hub WHERE file = ? AND sha256 = ?", file.id, hash) { it.string(0) }
        }
        val cached = sealed?.let(drive.secrets::open)?.toByteArray()?.let(HubWire::key)
        if (cached != null) Choice(file, GroupHubKey.from(file.key, cached), sealed)
        else {
            val body = drive.readSmall(file, HubWire.KEY_LIMIT, stop)
            HubWire.key(body)?.let { Choice(file, GroupHubKey.from(file.key, it), drive.secrets.seal(body.decodeToString())) }
        }
    } catch (error: CloudException) {
        if (error.reason !in setOf(Reason.MISSING, Reason.INVALID)) throw error
        null
    }

    fun edited() { if (cloudActive()) connection?.edits?.trySend(Unit) }
    fun disconnect() { connection?.close() }

    @Synchronized fun forget() {
        update(null)
        chosen = null
        draft = null
        db.run("DELETE FROM cloud_hub")
    }

    /** This coroutine and its socket only exist while the screen follows this signed-in account. */
    suspend fun follow(
        network: Flow<Long>,
        look: (List<String>) -> Unit,
        time: (Long) -> Unit,
        relay: (Long) -> Unit = {},
    ) = combine(room, network) { key, stamp -> key to stamp }.collectLatest { (choice, _) ->
        val raw = choice?.bytes() ?: return@collectLatest
        val key = HubKey(raw)
        var backoff = 1_000L
        while (true) {
            val address = key.address(own)
            val live = Live(key, address, connector.socket(url, key.secret, address))
            connection = live
            try {
                live.run(look, time, relay) { backoff = 1_000L }
            } catch (closed: HubClosed) {
                if (closed.code == 4001) return@collectLatest
            } catch (_: IOException) {
                // Drive will still be checked when the connection goes away.
            } finally {
                live.close()
                connection = null
                _presence.value = Presence()
            }
            delay(jitter(backoff))
            backoff = (backoff * 2).coerceAtMost(300_000)
        }
    }

    private inner class Live(private val key: HubKey, private val address: String, private val socket: HubSocket) {
        @Volatile private var online = emptySet<String>()
        val edits = Channel<Unit>(Channel.CONFLATED)
        val members = Channel<Unit>(Channel.CONFLATED)
        private val eligible = java.util.concurrent.ConcurrentHashMap<String, String>()
        private val publications = Channel<Unit>(Channel.CONFLATED)
        private val discoveries = Channel<Unit>(Channel.CONFLATED)
        private val keys = LinkedHashSet<String>()
        private val lookLock = Any()

        /** Whether a removed device can still read this room and write in it. */
        private fun awaitsKey() = group?.invoke()?.awaitsKey == true

        fun close() { runCatching { socket.close() } }

        fun published(path: String) {
            if (!cloudActive() || online.isEmpty() || !HubWire.objectKey(path)) return
            synchronized(keys) { if (keys.size < 256) keys += path }
            publications.trySend(Unit)
        }

        fun flushLook() = synchronized(lookLock) {
            if (group != null && eligible.isEmpty()) return@synchronized
            val paths = synchronized(keys) { keys.toList().also { keys.clear() } }
            try {
                for (batch in paths.chunked(64)) sendCloud(HubWire.Note("look", keys = batch).encode())
            } catch (_: IOException) {
                close()
            }
        }

        suspend fun run(look: (List<String>) -> Unit, time: (Long) -> Unit, relay: (Long) -> Unit, connected: () -> Unit) = coroutineScope {
            val closer = launch(start = CoroutineStart.UNDISPATCHED) {
                try { awaitCancellation() } finally { close() }
            }
            val deadline = launch { delay(15_000); close() }
            val started = ticks()
            var revision = library.revision
            try {
                val hello = withContext(Dispatchers.IO) {
                    socket.open()
                    HubWire.packet(socket.receive())?.takeIf { it.t == "hello" && it.v == 1 && it.now in 1..0xffff_ffff_ffffL }
                        ?: throw IOException("Invalid hub greeting")
                }
                deadline.cancel()
                val offset = hello.now!! + (ticks() - started) / 2 - wall()
                withContext(Dispatchers.IO) { time(if (abs(offset) >= 2_000) offset else 0) }
                showOnline(hello.online.take(64).filter { isHex(it, 32) }.toSet() - address)
                connected()
                if (cloudActive()) look(emptyList())
                if (unknownDevices()) discoveries.trySend(Unit)
                withContext(Dispatchers.IO) { tellDevices(full = true) }
                launch(Dispatchers.IO) {
                    while (isActive) {
                        discoveries.receive()
                        for (wait in listOf(2_000L, 2_000L, 4_000L)) {
                            if (!cloudActive() || !unknownDevices()) break
                            delay(wait)
                            if (cloudActive() && unknownDevices()) look(emptyList())
                        }
                    }
                }
                launch(Dispatchers.IO) {
                    while (isActive) {
                        members.receive()
                        delay(1_000)
                        tellDevices()
                    }
                }
                launch(Dispatchers.IO) {
                    delay(60_000)
                    while (isActive) {
                        val ping = ByteArray(8).also(HubWire.random::nextBytes)
                        launch { socket.ping(ping) }
                        delay(15_000)
                        if (!socket.gotPong(ping)) close()
                        delay(45_000)
                    }
                }
                launch(Dispatchers.IO) {
                    while (isActive) {
                        publications.receive()
                        delay(1_000)
                        flushLook()
                    }
                }
                launch(Dispatchers.IO) {
                    while (isActive) {
                        edits.receive()
                        val until = ticks() + 1_000
                        while (withTimeoutOrNull(minOf(300, until - ticks()).coerceAtLeast(0)) { edits.receive() } != null) Unit
                        val end = library.revision
                        if (online.isNotEmpty()) engine()?.let { tellRecords(it.hubRecords(revision, end)) }
                        revision = end
                    }
                }
                withContext(Dispatchers.IO) { while (isActive) receive(socket.receive(), look, relay) }
            } finally {
                deadline.cancel()
                closer.cancel()
            }
        }

        private fun unknownDevices(): Boolean {
            val list = group?.invoke() ?: return false
            if (list.awaitsKey) return true
            val known = list.records.mapTo(HashSet()) { key.address(it.id) }
            return online.any { it !in known }
        }

        private fun showOnline(addresses: Set<String>) {
            online = addresses
            _presence.value = Presence(key, addresses)
        }

        private fun receive(text: String, look: (List<String>) -> Unit, relay: (Long) -> Unit) {
            val packet = HubWire.packet(text) ?: return
            when (packet.t) {
                "on" -> packet.id?.takeIf { isHex(it, 32) && it != address && online.size < 64 }?.let {
                    showOnline(online + it)
                    if (cloudActive() && unknownDevices()) {
                        look(emptyList())
                        discoveries.trySend(Unit)
                    }
                    tellDevices(full = true)
                }
                "off" -> if (packet.id in online) { val id = packet.id ?: return; eligible.remove(id); showOnline(online - id) }
                "msg" -> {
                    val from = packet.from?.takeIf { it in online && it != address } ?: return
                    if (packet.to != null && packet.to != address) return
                    val plain = key.open(from, packet.to, packet.b ?: return) ?: return
                    val note = HubWire.note(plain) ?: return
                    when (note.k) {
                        "members" -> {
                            val before = group?.invoke() ?: return
                            val sender = before.devices.firstOrNull { it.live && key.address(it.id) == from } ?: return
                            // While waiting, the rest comes from the local network, from Drive or with the new key.
                            mergeDevices?.invoke(sender.id,
                                if (before.awaitsKey) MemberList(note.members.map(DeviceMember::keepOwnRemoval))
                                else MemberList(note.members, note.accounts))
                            val after = group.invoke()
                            val removedOther = after != null && before.devices.any {
                                it.live && it.id != own && after.records.none { r -> r.id == it.id && r.live }
                            }
                            if (removedOther && cloudActive()) {
                                look(emptyList())
                                discoveries.trySend(Unit)
                            }
                            if (note.backup && after?.cloudWith(sender.id) == true) {
                                if (eligible.put(from, sender.id) == null) publications.trySend(Unit)
                            } else eligible.remove(from)
                        }
                        "records" -> if ((group == null || packet.to != null) && !awaitsKey() && cloudSender(from)) engine()?.hubReceive(note)?.let(relay)
                        "look" -> if (cloudActive() && (group == null || packet.to != null &&
                            (cloudSender(from) || group.invoke()?.records?.none { key.address(it.id) == from } == true))) {
                            note.keys.take(64).filter(HubWire::objectKey).takeIf { it.isNotEmpty() }?.let(look)
                        }
                    }
                }
            }
        }

        private fun cloudSender(from: String): Boolean = cloudActive() && (group == null ||
            eligible[from]?.let { id -> group.invoke()?.let { list ->
                list.records.any { it.id == id && it.live } && list.cloudWith(id)
            } } == true)

        private fun sendCloud(plain: String) {
            if (!cloudActive() || online.isEmpty()) return
            if (group == null) socket.send(HubWire.message(key.seal(address, null, plain)))
            else for (to in online.intersect(eligible.keys)) {
                if (!cloudActive()) break
                if (!cloudSender(to)) continue
                socket.send(HubWire.message(key.seal(address, to, plain), to))
            }
        }

        fun tellDevices(proposed: DeviceList? = null, full: Boolean = false) {
            val list = proposed ?: group?.invoke() ?: return
            if (online.isEmpty()) return
            val plain = HubWire.Note("members", members = list.records.filter { it.id == own || !it.live && (full || it.removed?.by == own) },
                accounts = list.accounts, backup = cloudActive()).encode()
            if (plain.toByteArray().size <= HubWire.RECORD_LIMIT) {
                try { socket.send(HubWire.message(key.seal(address, null, plain))) } catch (_: IOException) { close() }
            }
        }

        private fun tellRecords(records: List<CloudRecord>) {
            val collections = ArrayList<String>()
            val items = ArrayList<String>()
            var bytes = EMPTY_RECORDS
            var sent = 0
            fun flush() {
                if (!awaitsKey()) sendCloud("{\"k\":\"records\",\"collections\":[${collections.joinToString(",")}],\"items\":[${items.joinToString(",")}]}")
                collections.clear()
                items.clear()
                bytes = EMPTY_RECORDS
                sent++
            }
            for (record in records) {
                val json = record.collection?.let { libraryJson.encodeToString(LibraryCollection.serializer(), it) }
                    ?: libraryJson.encodeToString(LibraryItem.serializer(), record.item!!)
                val size = json.toByteArray().size + 1
                if (size + EMPTY_RECORDS > HubWire.RECORD_LIMIT) continue
                if (bytes + size > HubWire.RECORD_LIMIT) flush()
                if (sent == 4) return
                if (record.collection != null) collections += json else items += json
                bytes += size
            }
            if (bytes > EMPTY_RECORDS) flush()
        }
    }

    companion object {
        fun group(
            config: String, own: String, db: SqlDb, library: SharedLibrary, connector: HubConnector?,
            engine: () -> CloudEngine?, devices: () -> DeviceList?, merge: (String, MemberList) -> Unit,
            keep: (GroupHubKey) -> Unit,
        ): CloudHub? = HubWire.endpoint(config)?.let { url ->
            CloudHub(url, own, db, null, engine, library,
                connector ?: HubConnector { endpoint, secret, address -> HubWebSocket(endpoint, secret, address) },
                System::currentTimeMillis, { System.nanoTime() / 1_000_000 },
                { (it * Random.nextDouble(0.8, 1.2)).toLong() }, devices, merge, keep)
        }

        private const val EMPTY_RECORDS = 45 // Upper bound on the empty JSON envelope.
        fun create(
            config: String, own: String, db: SqlDb, drive: DriveStore, engine: CloudEngine, library: SharedLibrary,
            connector: HubConnector = HubConnector { url, secret, address -> HubWebSocket(url, secret, address) },
            wall: () -> Long = System::currentTimeMillis,
            ticks: () -> Long = { System.nanoTime() / 1_000_000 },
            jitter: (Long) -> Long = { (it * Random.nextDouble(0.8, 1.2)).toLong() },
            allowLocal: Boolean = false,
        ): CloudHub? = HubWire.endpoint(config, allowLocal)?.let { CloudHub(it, own, db, drive, { engine }, library, connector, wall, ticks, jitter) }
    }
}

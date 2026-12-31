package dev.cloudwind.core

import java.io.File
import java.io.IOException
import java.net.URI
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit
import kotlin.io.path.createTempDirectory
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive

class CloudHubTest {
    private val root = createTempDirectory("hub").toFile()
    private val drive = FakeDrive(File(root, "drive").apply { mkdirs() })
    @AfterTest fun clear() { root.deleteRecursively() }

    private val fixture = groupJson.parseToJsonElement(File(System.getProperty("wireFixtures"), "hub.json").readText()).jsonObject

    @Test fun sharedMembersFrameContainsOnlyDeviceMetadata() {
        val example = fixture.getValue("members").jsonObject
        val local = groupJson.decodeFromString(GroupHubKey.serializer(), fixture.getValue("local_key").toString())
        val key = HubKey(local.bytes()!!)
        val plain = key.open(example.getValue("from").jsonPrimitive.content, null, example.getValue("b").jsonPrimitive.content)
        assertTrue(plain == example.getValue("plain").jsonPrimitive.content)
        val note = HubWire.note(plain!!)!!
        assertEquals("members", note.k)
        assertTrue(note.members.isNotEmpty() && note.accounts.isNotEmpty() && !note.backup)
        assertTrue(note.collections.isEmpty() && note.items.isEmpty() && note.keys.isEmpty())
    }

    @Test fun sharedDerivationsSealedMessagesAndKeySelection() {
        val raw = GroupIdentity.decode(fixture.getValue("key").jsonPrimitive.content)
        val key = HubKey(raw)
        assertEquals(fixture.getValue("room_secret").jsonPrimitive.content, key.secret)
        assertEquals(fixture.getValue("room").jsonPrimitive.content, sha256Hex(key.secret.toByteArray()))
        for (example in fixture.getValue("devices").jsonArray.map { it.jsonObject }) {
            assertEquals(example.getValue("address").jsonPrimitive.content, key.address(example.getValue("id").jsonPrimitive.content))
        }
        for (example in fixture.getValue("sealed").jsonArray.map { it.jsonObject }) {
            val from = example.getValue("from").jsonPrimitive.content
            val to = example.getValue("to").jsonPrimitive.takeUnless { it.content == "null" }?.content
            val plain = example.getValue("plain").jsonPrimitive.content
            val sealed = example.getValue("b").jsonPrimitive.content
            assertEquals(plain, key.open(from, to, sealed))
            assertEquals(sealed, key.seal(from, to, plain, GroupIdentity.decode(sealed).copyOf(12)))
            assertNull(key.open("0".repeat(32), to, sealed))
            assertNull(key.open(from, "0".repeat(32), sealed))
            assertNull(HubKey(ByteArray(32)).open(from, to, sealed))
        }
        val keys = fixture.getValue("keys").jsonObject
        for (example in keys.getValue("objects").jsonArray.map { it.jsonObject }) {
            drive.seed(example.getValue("path").jsonPrimitive.content, example.getValue("body").jsonPrimitive.content.toByteArray())
        }
        val phone = CloudPhone(1, drive, root)
        val fake = FakeHub()
        val hub = phone.hub(fake)
        phone.engine.sync { hub.keys() }
        assertEquals(listOf(keys.getValue("chosen").jsonPrimitive.content), drive.keys.filter { HubWire.generation(it) != null })
        assertEquals(fixture.getValue("seal_key").jsonPrimitive.content, GroupIdentity.encode(HubKey.derive(raw, "seal")))
        phone.engine.sync { hub.keys(rotate = true) }
        assertEquals(3L, drive.keys.single { HubWire.generation(it) != null }.let(HubWire::generation))
    }

    @Test fun twoPhonesUseRecordsAndLookAndRecoverAfterAnOfflineEdit() = runBlocking {
        val server = FakeHub()
        val a = CloudPhone(1, drive, root)
        val b = CloudPhone(2, drive, root)
        val first = a.hub(server)
        val second = b.hub(server)
        a.engine.sync { first.keys() }
        b.engine.sync { second.keys() }
        val network = MutableStateFlow(0L)
        val looks = LinkedBlockingQueue<List<String>>()
        val fromFirst = launch { first.follow(network, {}, {}) }
        var fromSecond = launch { second.follow(network, { looks.add(it) }, {}) }
        try {
            until { first.presence.value.online(b.device.id) && second.presence.value.online(a.device.id) }
            assertEquals(emptyList(), looks.poll())
            val before = drive.requests.size
            val collection = a.library.createCollection("Notes")
            a.library.addText(collection, "text", "Across networks", "Phone")
            first.edited()
            until { b.library.viewSince(0).items.any { it.text == "Across networks" } }
            assertEquals(before, drive.requests.size)
            assertEquals(1, server.messages.size)

            val basePacket = HubWire.packet(server.messages.single())!!
            val from = server.address(a.device.id)
            val to = server.address(b.device.id)
            val secret = server.key()
            val bad = HubWire.Note("look", keys = listOf(CloudWire.BLOB + "0".repeat(64))).encode()
            server.deliver(to, from, "0".repeat(32), secret.seal(from, "0".repeat(32), bad))
            server.deliver(to, from, null, HubKey(ByteArray(32)).seal(from, null, bad))
            server.deliver(to, from, null, basePacket.b!!)
            delay(100)
            assertTrue(looks.isEmpty())

            a.engine.sync()
            until { looks.isNotEmpty() }
            assertTrue(looks.poll().any { it.startsWith(StateKey.PREFIX) })
            b.engine.sync()
            assertEquals(1, drive.states().sumOf { drive.records(it).size })

            server.dropMessages = true
            a.library.addText(collection, "text", "Dropped live message", "Phone")
            first.edited()
            until { server.messages.size >= 3 }
            assertFalse(b.library.viewSince(0).items.any { it.text == "Dropped live message" })
            server.dropMessages = false
            a.engine.sync()
            until { looks.isNotEmpty() }
            assertTrue(looks.poll().any { it.startsWith(StateKey.PREFIX) })
            b.engine.sync()
            assertTrue(b.library.viewSince(0).items.any { it.text == "Dropped live message" })

            val beforeReply = drive.requests.size
            b.library.addText(collection, "text", "And back", "Phone")
            second.edited()
            until { a.library.viewSince(0).items.any { it.text == "And back" } }
            assertEquals(beforeReply, drive.requests.size)

            fromSecond.cancelAndJoin()
            until { !first.presence.value.online(b.device.id) }
            a.library.addText(collection, "text", "While away", "Phone")
            first.edited()
            a.engine.sync()
            assertFalse(b.library.viewSince(0).items.any { it.text == "While away" })
            fromSecond = launch { second.follow(network, { looks.add(it) }, {}) }
            until { looks.isNotEmpty() }
            assertEquals(emptyList(), looks.poll())
            b.engine.sync()
            assertTrue(b.library.viewSince(0).items.any { it.text == "While away" })
        } finally {
            fromSecond.cancelAndJoin()
            fromFirst.cancelAndJoin()
        }
        assertEquals(0, server.size())
    }

    @Test fun pairedComputerAndPhoneSeePresenceWithoutRelayingLibraryContent() = runBlocking {
        val groups = groupJson.parseToJsonElement(File(System.getProperty("wireFixtures"), "device_group.json").readText()).jsonObject
        val example = groups.getValue("group_exchange").jsonObject.getValue("exchange")
        val exchange = groupJson.decodeFromString(MemberList.serializer(), example.toString())
        val computer = exchange.members.single { it.isComputer }
        val mobile = exchange.members.single { !it.isComputer }
        val local = assertNotNull(exchange.hub)
        val key = HubKey(assertNotNull(local.bytes()))
        val server = FakeHub(key)
        val pc = CloudPhone(1, drive, root)
        val phone = CloudPhone(2, drive, root)
        val first = CloudHub.group(
            "https://hub.example", computer.id, pc.device.db, pc.library, server, { null },
            { DeviceList(computer.id, exchange.members, hub = local) }, { _, _ -> }, {},
        )!!
        val second = CloudHub.group(
            "https://hub.example", mobile.id, phone.device.db, phone.library, server, { null },
            { DeviceList(mobile.id, exchange.members, hub = local) }, { _, _ -> }, {},
        )!!
        val network = MutableStateFlow(0L)
        val looks = LinkedBlockingQueue<List<String>>()
        val a = launch { first.follow(network, { looks.add(it) }, {}) }
        val b = launch { second.follow(network, { looks.add(it) }, {}) }
        try {
            first.update(local)
            second.update(local)
            until { first.presence.value.online(mobile.id) && second.presence.value.online(computer.id) }
            until { server.messages.size >= 2 }
            val collection = pc.library.createCollection("Private on this route")
            pc.library.addText(collection, "text", "Stays on the local network", "Computer")
            first.edited()
            first.published(HubWire.PREFIX + local.name + ".json")
            val from = key.address(computer.id)
            val to = key.address(mobile.id)
            val look = HubWire.Note("look", keys = listOf(CloudWire.BLOB + "0".repeat(64))).encode()
            server.deliver(to, from, to, key.seal(from, to, look))
            delay(400)
            assertTrue(looks.isEmpty())
            assertTrue(phone.library.viewSince(0).items.isEmpty())
            for (frame in server.messages.toList()) {
                val packet = assertNotNull(HubWire.packet(frame))
                val plain = listOf(from, to).firstNotNullOf { key.open(it, packet.to, packet.b!!) }
                assertEquals("members", HubWire.note(plain)?.k)
                for (member in groupJson.parseToJsonElement(plain).jsonObject.getValue("members").jsonArray) {
                    assertTrue(member.jsonObject.keys.containsAll(listOf("addrs", "port")), "refused by computers up to 0.2.0")
                }
                assertFalse(plain.contains("Stays on the local network"))
            }
        } finally {
            a.cancelAndJoin()
            b.cancelAndJoin()
        }
    }

    @Test fun removalOfAnotherMemberOverHubTriggersImmediateDriveLookForRotatedKey() = runBlocking {
        val groups = groupJson.parseToJsonElement(File(System.getProperty("wireFixtures"), "device_group.json").readText()).jsonObject
        val example = groups.getValue("group_exchange").jsonObject.getValue("exchange")
        val exchange = groupJson.decodeFromString(MemberList.serializer(), example.toString())
        val computer = exchange.members.single { it.isComputer }
        val mobile = exchange.members.single { !it.isComputer }
        val local = assertNotNull(exchange.hub)
        val key = HubKey(assertNotNull(local.bytes()))
        val server = FakeHub(key)
        val phone = CloudPhone(2, drive, root)
        val thirdId = "c".repeat(64)
        val third = mobile.copy(
            id = thirdId,
            name = Field("Removed phone", mobile.name.t),
            added = mobile.added,
            removed = null,
        )
        var current = DeviceList(mobile.id, listOf(computer, mobile, third), hub = local)
        val hub = CloudHub.group(
            "https://hub.example", mobile.id, phone.device.db, phone.library, server, { phone.engine },
            { current },
            { _, _ ->
                current = current.copy(
                    records = current.records.map {
                        if (it.id == thirdId) it.copy(removed = MemberProof(computer.id, "ffffffffffff-0001-${computer.id.take(16)}", "sig"))
                        else it
                    },
                )
            },
            {},
        )!!
        val network = MutableStateFlow(0L)
        val looks = LinkedBlockingQueue<List<String>>()
        val job = launch { hub.follow(network, { looks.add(it) }, {}) }
        try {
            hub.update(local)
            until { hub.presence.value.connected }
            // Drain initial connect look.
            assertNotNull(looks.poll(2, TimeUnit.SECONDS))
            val from = key.address(computer.id)
            val to = key.address(mobile.id)
            // Bring computer online and drain any look triggered by "on".
            val pcSocket = server.socket(URI("wss://hub.example/v1/connect"), key.secret, from)
            withContext(Dispatchers.IO) { pcSocket.open() }
            until { hub.presence.value.online(computer.id) }
            looks.clear()
            // Computer sends a members message removing thirdId; phone must look at Drive right away.
            val msg = HubWire.Note("members", members = emptyList(), backup = true).encode()
            server.deliver(to, from, null, key.seal(from, null, msg))
            assertNotNull(looks.poll(2, TimeUnit.SECONDS), "Removal over hub must trigger immediate Drive look for rotated key")
            pcSocket.close()
        } finally {
            job.cancelAndJoin()
        }
    }

    @Test fun theKeyOfARemovedDeviceCarriesNoRecordsAndRemovesNobody() = runBlocking {
        val now = System.currentTimeMillis()
        val a = Signer.computer("a")
        val (me, x) = List(2) { Signer.phone() }
        val members = listOf(a.admit(a, now - 9), a.admit(me, now - 8), a.admit(x, now - 7))
        val accounts = listOf(a, me).associate { it.id to Field<String?>("a".repeat(64), it.stamp(now - 6)) }
        val old = GroupHubKey.newAfter(null)
        val key = HubKey(old.bytes()!!)
        val server = FakeHub(key)
        val pc = CloudPhone(1, drive, root)
        val phone = CloudPhone(2, drive, root)
        var current = DeviceList(me.id, members, ClockState(now), accounts = accounts, hub = old)
        val hub = CloudHub.group(
            "https://hub.example", me.id, phone.device.db, phone.library, server, { phone.engine }, { current },
            { sender, list -> current = current.mergeExchange(sender, list, now + 100) }, {},
        )!!
        val from = key.address(a.id)
        val to = key.address(me.id)
        fun tell(note: HubWire.Note) = server.deliver(to, from, to, key.seal(from, to, note.encode()))
        val collection = pc.library.createCollection("Notes")
        fun tellRecords(text: String) {
            pc.library.addText(collection, "text", text, "Computer")
            val records = pc.engine.hubRecords(0, pc.library.revision)
            tell(HubWire.Note("records", collections = records.mapNotNull { it.collection }, items = records.mapNotNull { it.item }))
        }
        fun has(text: String) = phone.library.viewSince(0).items.any { it.text == text }
        fun sent(kind: String) = server.messages.toList().map { HubWire.packet(it)!! }
            .count { HubWire.note(key.open(to, it.to, it.b!!) ?: return@count false)?.k == kind }
        val job = launch { hub.follow(MutableStateFlow(0L), {}, {}) }
        try {
            hub.update(old)
            until { hub.presence.value.connected }
            withContext(Dispatchers.IO) { server.socket(URI("wss://hub.example/v1/connect"), key.secret, from).open() }
            until { hub.presence.value.online(a.id) }
            tell(HubWire.Note("members", backup = true))
            tellRecords("before")
            until { has("before") }
            phone.library.addText(phone.library.createCollection("Own"), "text", "one", "Phone")
            hub.edited()
            until { sent("records") > 0 }

            // The phone hears that X was removed, but the new key is not there yet.
            current = current.mergeExchange(a.id, MemberList(listOf(a.remove(members[2], now + 1))), now + 100)
            assertTrue(current.awaitsKey)
            val before = sent("records")
            tellRecords("after")
            tell(HubWire.Note("members", members = listOf(x.remove(members[0], now)), backup = true))
            tell(HubWire.Note("members", members = listOf(a.describe(members[0], now + 3, "Renamed")), backup = true,
                accounts = mapOf(a.id to Field("b".repeat(64), a.stamp(now + 3)))))
            until { current.group()[a.id]!!.name.v == "Renamed" }
            assertTrue(current.group()[a.id]!!.live && current.cloudWith(a.id))
            assertFalse(has("after"))
            // It still says that there is something new in Drive, but not what.
            phone.library.addText(phone.library.createCollection("Own"), "text", "two", "Phone")
            hub.edited()
            hub.published(CloudWire.BLOB + "0".repeat(64))
            until { sent("look") > 0 }
            assertEquals(before, sent("records"))

            current = current.mergeExchange(a.id, MemberList(current.records, hub = GroupHubKey.newAfter(old)), now + 100)
            assertFalse(current.awaitsKey)
            tellRecords("later")
            until { has("later") }
        } finally {
            job.cancelAndJoin()
        }
    }

    @Test fun aKeyWithAnImplausibleNumberIsRemovedFromDrive() {
        val phone = CloudPhone(1, drive, root)
        val hub = phone.hub(FakeHub())
        drive.seed(HubWire.PREFIX + "ffffffff-" + "0".repeat(32) + ".json", HubWire.keyBody(ByteArray(32)))
        phone.engine.sync { hub.keys() }
        assertEquals(1L, drive.keys.single { HubWire.generation(it) != null }.let(HubWire::generation))
    }

    @Test fun reconnectBumpsBackoffAndAReplacementWaitsForTheNetwork() = runBlocking {
        val phone = CloudPhone(1, drive, root)
        val server = FakeHub()
        server.failures = 2
        val waits = LinkedBlockingQueue<Long>()
        val offsets = LinkedBlockingQueue<Long>()
        val network = MutableStateFlow(0L)
        var skew = 7_200_000L
        val hub = phone.hub(server, jitter = { waits.add(it); 1 }, wall = { server.time + skew })
        phone.engine.sync { hub.keys() }
        val follow = launch { hub.follow(network, {}, { offsets.add(it) }) }
        try {
            until { hub.presence.value.connected }
            assertEquals(listOf(1000L, 2000L), waits.toList())
            assertEquals(-7_200_000L, offsets.poll())
            server.drop(4001)
            until { !hub.presence.value.connected }
            delay(100)
            assertEquals(0, server.size())
            skew = 2_000
            network.value++
            until { hub.presence.value.connected }
            assertEquals(-2_000L, offsets.poll())
            skew = 1_999
            server.drop(1009)
            until { waits.size == 3 && hub.presence.value.connected }
            assertEquals(1000L, waits.last())
            assertEquals(0L, offsets.poll())
        } finally {
            follow.cancelAndJoin()
        }
        assertEquals(0, server.size())
        assertFalse(hub.presence.value.connected)
    }

    @Test fun aBlankOrUnsafeAddressDoesNotStartAHub() {
        val phone = CloudPhone(1, drive, root)
        for (url in listOf("", "http://example.org", "https://user@example.org", "https://example.org?token=other")) {
            assertNull(CloudHub.create(url, phone.device.id, phone.device.db, phone.drive, phone.engine, phone.library))
        }
        phone.engine.sync()
        assertTrue(drive.keys.none { it.startsWith(HubWire.PREFIX) })
    }

    private fun CloudPhone.hub(server: FakeHub, jitter: (Long) -> Long = { it }, wall: () -> Long = { server.time }): CloudHub =
        CloudHub.create("https://hub.example", device.id, device.db, drive, engine, library, server, wall, { 0 }, jitter)!!

    private suspend fun until(check: () -> Boolean) = withTimeout(8_000) { while (!check()) delay(10) }

    private inner class FakeHub(private val local: HubKey? = null) : HubConnector {
        val time = 1_900_000_000_000L
        var failures = 0
        @Volatile var dropMessages = false
        private val connected = LinkedHashMap<String, FakeSocket>()
        val messages = java.util.Collections.synchronizedList(ArrayList<String>())
        /** The tests follow the hub where the app does: on the thread of the screen, which Android keeps off the network. */
        private val screen = Thread.currentThread()
        private fun offScreen() = check(Thread.currentThread() !== screen) { "The connection was used on the screen's thread" }

        fun key() = local ?: HubKey(HubWire.key(drive.objects.values.single { HubWire.generation(it.key) != null }.file.readBytes())!!)
        fun address(id: String) = key().address(id)
        @Synchronized fun size() = connected.size
        @Synchronized fun deliver(receiver: String, from: String, to: String?, body: String) {
            connected[receiver]?.tell(HubWire.Packet("msg", from = from, to = to, b = body))
        }

        @Synchronized fun drop(code: Int) { connected.values.toList().forEach { it.end(HubClosed(code)) } }

        override fun socket(url: URI, secret: String, address: String): HubSocket {
            assertEquals("/v1/connect", url.path)
            assertEquals(key().secret, secret)
            return FakeSocket(address)
        }

        private inner class FakeSocket(private val address: String) : HubSocket {
            private val inbox = LinkedBlockingQueue<Any>()
            override fun open() = synchronized(this@FakeHub) {
                offScreen()
                if (failures > 0) {
                    failures--
                    throw IOException("Offline")
                }
                tell(HubWire.Packet("hello", v = 1, now = time, online = connected.keys.toList()))
                connected.values.forEach { it.tell(HubWire.Packet("on", id = address)) }
                connected[address] = this
            }
            fun tell(message: HubWire.Packet) { inbox.add(libraryJson.encodeToString(HubWire.Packet.serializer(), message)) }
            override fun receive(): String = when (val next = inbox.poll(10, TimeUnit.SECONDS)) {
                is IOException -> throw next
                is String -> next
                else -> throw IOException("Test read timed out")
            }
            override fun send(text: String) = synchronized(this@FakeHub) {
                offScreen()
                messages.add(text)
                val packet = assertNotNull(HubWire.packet(text))
                connected.keys.filter { !dropMessages && it != address && (packet.to == null || packet.to == it) }.forEach {
                    deliver(it, address, packet.to, packet.b!!)
                }
            }
            override fun ping(bytes: ByteArray) = offScreen()
            override fun gotPong(bytes: ByteArray) = true
            override fun close() = end(IOException("Closed"))
            fun end(error: IOException): Unit = synchronized(this@FakeHub) {
                if (connected.remove(address, this)) connected.values.forEach { it.tell(HubWire.Packet("off", id = address)) }
                inbox.add(error)
            }
        }
    }
}

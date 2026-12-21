package dev.cloudwind.core

import dev.cloudwind.core.CloudDevices.Case
import dev.cloudwind.core.CloudException.Reason
import java.io.File
import java.io.IOException
import kotlin.io.path.createTempDirectory
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNotEquals
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.long

class CloudDevicesTest {
    private val root = createTempDirectory("devices").toFile()
    private val cloud = FakeDrive(File(root, "drive").apply { mkdirs() })
    private var time = 1_900_000_000_000L
    private val fixture = groupJson.parseToJsonElement(File(System.getProperty("wireFixtures"), "cloud_devices.json").readText()).jsonObject
    @AfterTest fun clear() { root.deleteRecursively() }

    /** A phone as the app has it: its key, its list and its view of the cloud. */
    private inner class Phone(number: Int, val signer: Signer = Signer.phone()) : DeviceKeeper {
        val at = CloudPhone(number, cloud, root)
        override var list: DeviceList? = DeviceList.start(signer.public, "My phone", null, time, signer::sign)
        lateinit var devices: CloudDevices
        val db get() = at.device.db
        init { start() }

        fun start() {
            at.device.time = time
            at.restart()
            devices = CloudDevices(db, at.drive, PlainSecrets, this, at.dir, ::time)
        }

        override fun change(edit: (DeviceList) -> DeviceList) {
            val next = edit(list!!)
            if (next.ownRecord?.live != true) throw LanRevoked(removed = true)
            list = DeviceList.decode(next.encode())
        }

        override fun sign(text: String) = signer.sign(text)

        fun sync(): List<DeviceCard> {
            at.device.time = time
            at.engine.sync(looked = devices::sync)
            return devices.cards
        }

        val told get() = cloud.objects.values.filter { it.key.startsWith(CloudWire.DEVICE + signer.id) }
        fun live(id: String) = list!!.records.any { it.id == id && it.live }
    }

    /** Leaves in the cloud what a computer would. */
    private fun Signer.tell(members: List<DeviceMember>, since: Long = time, at: Long = time, edit: (String) -> String = { it }): FakeDrive.Stored {
        val text = edit(Introduction.encode(id, since, at, Introduction.list(members), ::sign))
        return cloud.seed(Introduction.key(id), text.toByteArray())
    }

    private fun Signer.founder(name: String) = admit(this, time - 5000, name)
    private val laptop = Signer.computer("cloud-laptop")
    private val desk = Signer.computer("cloud-desk")
    private fun reason(block: () -> Unit) = assertFailsWith<CloudException> { block() }.reason

    // ==================== The shared examples ====================

    @Test fun theExamplesOfTheComputersAreDecidedAlike() {
        val now = fixture.getValue("now").jsonPrimitive.long
        val check = fixture.getValue("check_number").jsonObject
        val ids = check.getValue("ids").jsonArray.map { it.jsonPrimitive.content }
        assertEquals(check.getValue("digits").jsonPrimitive.content, CloudDevices.checkNumber(ids[0], ids[1]))
        assertEquals(check.getValue("digits").jsonPrimitive.content, CloudDevices.checkNumber(ids[1], ids[0]))
        val objects = fixture.getValue("objects").jsonArray.map { it.jsonObject }.map {
            it.getValue("key").jsonPrimitive.content to it.getValue("body").jsonPrimitive.content
        }
        time = now
        val reader = Phone(1)
        val cases = fixture.getValue("cases").jsonArray.map { it.jsonObject }
        assertEquals(5, cases.size)
        for (case in cases) {
            val (key, body) = objects[case.getValue("object").jsonPrimitive.content.toInt()]
            val found = assertNotNull(Introduction.decode(key, body, now))
            val members = case.getValue("reader_members").jsonArray.map { groupJson.decodeFromJsonElement(DeviceMember.serializer(), it) }
            val list = DeviceList(reader.signer.id, members)
            assertEquals(case.getValue("expected").jsonPrimitive.content, reader.devices.case(list, DeviceGroup(members), found).name.lowercase())
        }
        // Passed on by this phone, the records still carry valid signatures.
        for ((key, body) in objects) {
            val found = Introduction.decode(key, body, now)!!
            assertEquals(found.members, groupJson.decodeFromString<List<DeviceMember>>(Introduction.list(found.members)))
            assertTrue(DeviceGroup(found.members).introduces(found.id))
        }
    }

    @Test fun onlyWellSignedIntroductionsCount() {
        val members = listOf(laptop.founder("Laptop"))
        val key = Introduction.key(laptop.id)
        val good = Introduction.encode(laptop.id, time, time, Introduction.list(members), laptop::sign)
        assertNotNull(Introduction.decode(key, good, time))
        assertNotNull(Introduction.decode(key, good.replace("{\"v\":1", "{\"later\":[1,{\"members\":[]}],\"v\":1"), time))
        assertNull(Introduction.decode(Introduction.key(desk.id), good, time))
        assertNull(Introduction.decode(key, good.replace("\"v\":1", "\"v\":2"), time))
        assertNull(Introduction.decode(key, good.replace("\"since\":$time", "\"since\":${time - 1}"), time))
        assertNull(Introduction.decode(key, good.replace("Laptop", "Laptoq"), time))
        assertNull(Introduction.decode(key, good.replace("\"members\":[", "\"members\":[ "), time))
        assertNull(Introduction.decode(key, good.dropLast(1) + ",\"members\":[]}", time))
        assertNull(Introduction.decode(key, good.dropLast(1), time))
        assertNull(Introduction.decode(key, good, time - Stamps.MAX_AHEAD_MS - 1))
        assertNull(Introduction.decode(key, Introduction.encode(laptop.id, time, time - 1, Introduction.list(members), laptop::sign), time))
        assertNull(Introduction.decode(key, Introduction.encode(laptop.id, 0, time, Introduction.list(members), laptop::sign), time))
        assertNull(Introduction.decode(key, Introduction.encode(laptop.id, time, time, Introduction.list(members + members), laptop::sign), time))
        val many = List(129) { members[0].copy(id = it.toString().padStart(64, '0')) }
        assertNull(Introduction.decode(key, Introduction.encode(laptop.id, time, time, Introduction.list(members + many), laptop::sign), time))
        // A name that the device did not sign.
        val forged = members[0].copy(name = members[0].name.copy(v = "Yours"))
        assertNull(Introduction.decode(key, Introduction.encode(laptop.id, time, time, Introduction.list(listOf(forged)), laptop::sign), time))
        // A computer that only its own list says is admitted by someone it does not show.
        assertNull(Introduction.decode(key, Introduction.encode(laptop.id, time, time, Introduction.list(listOf(desk.admit(laptop, time))), laptop::sign), time))
    }

    // ==================== Adding ====================

    @Test fun aNewPhoneAndAComputerAddEachOther() {
        val phone = Phone(1)
        phone.devices.signedIn()
        assertEquals(emptyList(), phone.sync())
        // The computer reads the request of the phone.
        val request = Introduction.decode(phone.told.single().key, phone.told.single().file.readText(), time)!!
        assertEquals(time, request.since)
        assertFalse(request.writer.admitted)
        assertTrue(phone.list!!.reachable.isEmpty())

        val tablet = Signer.phone()
        val founder = laptop.founder("Punit's laptop")
        val others = listOf(founder, laptop.admit(tablet, time - 4000, "iPhone"))
        laptop.tell(others)
        val card = phone.sync().single()
        assertEquals("Punit's laptop", card.name)
        assertEquals(listOf("iPhone"), card.brings)
        assertEquals(CloudDevices.checkNumber(laptop.id, phone.signer.id), card.check)
        assertFalse(card.alreadyAdded || card.waiting)

        phone.devices.decide(card, DeviceDecision.ADD)
        assertTrue(phone.live(laptop.id) && phone.live(tablet.id))
        phone.devices.cards.single().run { assertTrue(waiting); assertEquals(card.check, check) }
        // It is not known there yet, so it does not connect.
        assertTrue(phone.list!!.reachable.isEmpty())
        time += 1000
        assertTrue(phone.sync().single().waiting)
        assertEquals(3, Introduction.decode(phone.told.single().key, phone.told.single().file.readText(), time)!!.members.size)

        time += 1000
        laptop.tell(others + laptop.admit(phone.signer, time, "My phone"))
        assertEquals(emptyList(), phone.sync())
        assertEquals(listOf(laptop.id), phone.list!!.reachable.map { it.id })
        assertTrue(phone.list!!.ownRecord!!.run { admitted && grants.isEmpty() && added.by == laptop.id })
    }

    @Test fun theComputerMayGoFirst() {
        val phone = Phone(1)
        laptop.tell(listOf(laptop.founder("Laptop"), laptop.admit(phone.signer, time, "My phone")))
        val card = phone.sync().single()
        assertTrue(card.alreadyAdded)
        phone.devices.decide(card, DeviceDecision.ADD)
        assertEquals(emptyList(), phone.devices.cards)
        assertEquals(listOf(laptop.id), phone.list!!.reachable.map { it.id })
    }

    @Test fun aPhoneThatWasRemovedBeforeCanAskAgain() {
        val phone = Phone(1)
        // The clock of the computer that removed it was ahead.
        val removed = laptop.remove(laptop.admit(phone.signer, time - 9000), time + 60_000)
        laptop.tell(listOf(laptop.founder("Laptop"), removed))
        phone.devices.decide(phone.sync().single(), DeviceDecision.ADD)
        assertTrue(phone.live(phone.signer.id))
        assertTrue(phone.list!!.reachable.isEmpty())
        time += 1000
        assertTrue(phone.sync().single().waiting)
        val again = laptop.admit(phone.signer, time + 61_000).copy(removed = removed.removed)
        laptop.tell(listOf(laptop.founder("Laptop"), again), at = time + 1)
        assertEquals(emptyList(), phone.sync())
        assertTrue(phone.list!!.ownRecord!!.run { live && admitted && added.by == laptop.id })
        // A later removal does count.
        time += 120_000
        laptop.tell(listOf(laptop.founder("Laptop"), laptop.remove(again, time)))
        assertFailsWith<LanRevoked> { phone.sync() }
    }

    @Test fun notNowAndIgnoreLast() {
        val phone = Phone(1)
        laptop.tell(listOf(laptop.founder("Laptop")))
        phone.devices.decide(phone.sync().single(), DeviceDecision.NOT_NOW)
        assertEquals(emptyList(), phone.devices.cards)
        val since = time
        time += 3_600_000
        laptop.tell(listOf(laptop.describe(laptop.founder("Laptop"), time, "Renamed")), since = since)
        assertEquals(emptyList(), phone.sync())
        time += 24 * 3_600_000
        val card = phone.sync().single()
        assertEquals("Renamed", card.name)
        phone.devices.decide(card, DeviceDecision.IGNORE)
        time += 9 * 24 * 3_600_000L
        phone.start()
        assertEquals(emptyList(), phone.sync())
        laptop.tell(listOf(laptop.founder("Laptop")))
        assertEquals(1, phone.sync().size)
        time += 31 * 24 * 3_600_000L
        assertEquals(emptyList(), phone.sync())
    }

    @Test fun aCardThatChangedIsNotAnswered() {
        val phone = Phone(1)
        laptop.tell(listOf(laptop.founder("Laptop")))
        val card = phone.sync().single()
        time += 1
        laptop.tell(listOf(laptop.founder("Laptop"), laptop.admit(desk, time)))
        phone.sync()
        assertEquals("This device request changed. Try again.", assertFailsWith<IOException> { phone.devices.decide(card, DeviceDecision.ADD) }.message)
        assertFalse(phone.live(laptop.id))
    }

    @Test fun phonesDoNotOfferEachOther() {
        val phones = listOf(Phone(1), Phone(2))
        repeat(2) { for (phone in phones) assertEquals(emptyList(), phone.sync()) }
    }

    @Test fun changesOfAcceptedDevicesTravelThroughTheCloud() {
        val phone = Phone(1)
        val founder = laptop.founder("Laptop")
        val own = laptop.admit(phone.signer, time, "My phone")
        phone.list = DeviceList(phone.signer.id, listOf(founder, own))
        // The desk is only acceptable once the list of the laptop is merged, whichever is read first.
        val added = laptop.admit(desk, time, "Desk")
        val tablet = Signer.phone()
        desk.tell(listOf(founder, added, desk.admit(tablet, time, "Tablet")))
        laptop.tell(listOf(founder, own, added))
        assertEquals(emptyList(), phone.sync())
        assertTrue(phone.live(desk.id) && phone.live(tablet.id))
        // A device that leaves says so itself, and is not offered again.
        time += 1000
        desk.tell(listOf(desk.remove(added, time)))
        assertEquals(emptyList(), phone.sync())
        assertFalse(phone.live(desk.id))
        // Unless it signs in once more, or a computer adds it.
        time += 1000
        desk.tell(listOf(desk.founder("Desk").let { desk.admit(desk, time, "Desk") }))
        assertEquals("Desk", phone.sync().single().name)
        time += 1000
        val again = laptop.admit(desk, time, "Desk").copy(removed = desk.remove(added, time - 2000).removed)
        desk.tell(listOf(founder, again))
        assertEquals(emptyList(), phone.sync())
        assertTrue(phone.live(desk.id))
    }

    // ==================== Publishing ====================

    @Test fun nothingIsUploadedWithoutAChange() {
        val phone = Phone(1)
        phone.sync()
        val before = cloud.requests.size
        phone.sync()
        phone.start()
        phone.sync()
        assertEquals(2, cloud.requests.drop(before).size, cloud.requests.drop(before).toString())
        // A name change replaces the file; so does signing in again.
        time += 1000
        val first = phone.told.single().key
        phone.change { list -> list.with(DeviceGroup(list.records, list.clock).apply { updateOwn(list.own, "New name", null, time, phone::sign) }) }
        phone.sync()
        val second = phone.told.single()
        assertNotEquals(first, second.key)
        assertEquals("New name", Introduction.decode(second.key, second.file.readText(), time)!!.writer.name.v)
        phone.devices.signedIn()
        phone.sync()
        val third = Introduction.decode(phone.told.single().key, phone.told.single().file.readText(), time + 1)!!
        assertEquals(time, third.since)
        assertEquals(time + 1, third.at)
    }

    @Test fun anInterruptedUploadIsContinued() {
        val phone = Phone(1)
        cloud.after = { method, _, key -> if (method == "POST" && key?.startsWith(CloudWire.DEVICE) == true) throw IOException("lost") }
        assertFailsWith<IOException> { phone.sync() }
        val key = phone.told.single().key
        cloud.after = { _, _, _ -> }
        phone.start()
        phone.sync()
        assertEquals(key, phone.told.single().key)
        // One that is outdated by the time it is continued goes away.
        time += 1000
        phone.devices.signedIn()
        cloud.after = { method, _, posted -> if (method == "POST" && posted?.startsWith(CloudWire.DEVICE) == true) throw IOException("lost") }
        assertFailsWith<IOException> { phone.sync() }
        assertEquals(2, phone.told.size)
        cloud.after = { _, _, _ -> }
        time += 1000
        phone.devices.signedIn()
        phone.start()
        phone.sync()
        assertEquals(time, Introduction.decode(phone.told.single().key, phone.told.single().file.readText(), time)!!.since)
    }

    @Test fun signingOutAndLeaving() {
        val phone = Phone(1)
        phone.sync()
        val state = phone.list!!
        val group = DeviceGroup(state.records, state.clock)
        assertTrue(group.remove(state.own, state.own, time + 1, phone::sign))
        phone.devices.leave(state.with(group))
        val left = Introduction.decode(phone.told.single().key, phone.told.single().file.readText(), time + 1)!!
        assertFalse(left.writer.live)
        phone.devices.withdraw()
        assertTrue(phone.told.isEmpty())
        cloud.revoked = true
        assertEquals(Reason.SIGN_IN, reason { phone.start(); phone.sync() })
    }

    @Test fun theListOfOthersIsNotKeptReadable() {
        val phone = Phone(1)
        laptop.tell(listOf(laptop.founder("Laptop")))
        phone.sync()
        assertFalse("Laptop" in phone.db.query("SELECT body FROM cloud_devices") { it.string(0) }.single())
        // An older object counts again when the newest is deleted.
        time += 1000
        val newer = laptop.tell(listOf(laptop.describe(laptop.founder("Laptop"), time, "Newer")))
        assertEquals("Newer", phone.sync().single().name)
        cloud.remove(newer.id)
        assertEquals("Laptop", phone.sync().single().name)
        assertFalse(phone.at.engine.status().unreadable)
        cloud.seed(Introduction.key(desk.id), "nonsense".toByteArray())
        cloud.seed(Introduction.key(desk.id), ByteArray(Introduction.MAX_BYTES + 1))
        assertEquals(1, phone.sync().size)
        assertFalse(phone.at.engine.status().unreadable)
    }
}

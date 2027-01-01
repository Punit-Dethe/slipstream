package dev.cloudwind.core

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

        fun sync() {
            at.device.time = time
            at.engine.sync { devices.sync() }
        }

        val told get() = cloud.objects.values.filter { it.key.startsWith(CloudWire.DEVICE + signer.id) }
        fun live(id: String) = list!!.devices.any { it.id == id }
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
            val group = DeviceGroup(members)
            val expected = case.getValue("expected").jsonPrimitive.content
            assertEquals(expected, reader.devices.case(group, found).name.lowercase())
            if (expected == "join") {
                assertTrue(group.joinCloud(found.writer, found.members, found.since, now))
                assertTrue(group.live(found.id))
            }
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

    @Test fun oldStoredListsWithChoicesStillLoad() {
        val list = Phone(1).list!!
        val old = list.encode().decodeToString().dropLast(1) + ""","choices":{"old":{"since":1,"until":2}}}"""
        assertEquals(list, DeviceList.decode(old.toByteArray()))
    }

    @Test fun aNewPhoneAndAComputerJoinBySigningIn() {
        val phone = Phone(1)
        phone.devices.signedIn()
        phone.sync()
        val intro = Introduction.decode(phone.told.single().key, phone.told.single().file.readText(), time)!!
        assertEquals(time, intro.since)
        assertEquals(Stamps.format(ClockState(time), phone.signer.id), intro.writer.added.t)
        assertFalse(intro.writer.admitted)

        val tablet = Signer.phone()
        val old = time - 40 * 86_400_000L
        val others = listOf(laptop.admit(laptop, old, "Laptop"), laptop.admit(tablet, old, "Tablet"))
        laptop.tell(others, since = old, at = old)
        phone.sync()
        assertTrue(phone.live(laptop.id) && phone.live(tablet.id))
        assertTrue(phone.list!!.reachable.isEmpty())
        assertEquals(3, Introduction.decode(phone.told.single().key, phone.told.single().file.readText(), time)!!.members.size)

        time += 1000
        laptop.tell(others + laptop.admit(phone.signer, time, "My phone"))
        phone.sync()
        assertEquals(listOf(laptop.id), phone.list!!.reachable.map { it.id })
    }

    @Test fun theComputerMayGoFirst() {
        val phone = Phone(1)
        laptop.tell(listOf(laptop.founder("Laptop"), laptop.admit(phone.signer, time, "My phone")))
        phone.sync()
        assertEquals(listOf(laptop.id), phone.list!!.reachable.map { it.id })
    }

    @Test fun aComputerLearnedThroughAnotherAlsoHasToKnowThePhoneBeforeLan() {
        val phone = Phone(1)
        val own = laptop.admit(phone.signer, time)
        val founder = laptop.founder("Laptop")
        val other = laptop.admit(desk, time, "Desk")
        laptop.tell(listOf(founder, own, other))
        phone.sync()
        assertTrue(phone.live(desk.id))
        assertEquals(listOf(laptop.id), phone.list!!.reachable.map { it.id })
        time += 1
        desk.tell(listOf(founder, other, own))
        phone.sync()
        assertEquals(setOf(laptop.id, desk.id), phone.list!!.reachable.map { it.id }.toSet())
    }

    @Test fun signInIsAfterTheNewestKnownRemovalEvenWithASlowClock() {
        val phone = Phone(1)
        val removedAt = time + 60_000
        val own = laptop.remove(laptop.admit(phone.signer, time - 9000), removedAt)
        phone.list = DeviceList(phone.signer.id, listOf(laptop.founder("Laptop"), own))
        phone.devices.signedIn()
        phone.sync()
        val intro = Introduction.decode(phone.told.single().key, phone.told.single().file.readText(), time)!!
        assertEquals(removedAt + 1, intro.since)
        assertEquals(Stamps.format(ClockState(removedAt + 1), phone.signer.id), intro.writer.added.t)
        assertEquals(own.removed, intro.writer.removed)
        assertFalse(intro.writer.admitted)
    }

    @Test fun phonesLearnOfEachOtherThroughAComputer() {
        val phones = listOf(Phone(1), Phone(2))
        repeat(2) { phones.forEach { it.sync() } }
        for (phone in phones) assertEquals(listOf(phone.signer.id), phone.list!!.devices.map { it.id })
        laptop.tell(listOf(laptop.founder("Laptop")) + phones.map { laptop.admit(it.signer, time) })
        for (phone in phones) {
            phone.sync()
            assertTrue(phones.all { phone.live(it.signer.id) })
        }
    }

    @Test fun removalAndSignInUseTheSameTimelineInEitherWriterOrder() {
        for ((number, writers) in listOf(listOf(laptop, desk), listOf(desk, laptop)).withIndex()) {
            val (founder, joining) = writers
            val phone = Phone(number + 1)
            val first = time
            val anchor = founder.admit(founder, first)
            val joined = joining.admit(joining, first)
            val removed = founder.remove(joined, first + 1)
            joining.tell(listOf(joined))
            time += 2
            val mine = founder.admit(phone.signer, time)
            founder.tell(listOf(anchor, mine, removed))
            phone.sync()
            assertFalse(phone.live(joining.id))

            time += 1
            val back = joining.admit(joining, time).copy(removed = removed.removed)
            joining.tell(listOf(back))
            phone.sync()
            assertTrue(phone.live(joining.id))
            assertEquals(back.added.t, phone.list!!.records.single { it.id == joining.id }.added.t)
            assertTrue(joining.id in phone.list!!.waiting)

            time += 1
            val cut = founder.remove(back, time)
            founder.tell(listOf(anchor, mine, cut))
            phone.sync()
            assertFalse(phone.live(joining.id))
            assertFalse(joining.id in phone.list!!.waiting)
            time += 100
        }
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
        phone.sync()
        assertEquals("Newer", phone.list!!.computer(laptop.id)?.name?.v)
        cloud.remove(newer.id)
        phone.sync()
        assertEquals("Newer", phone.list!!.computer(laptop.id)?.name?.v)
        assertFalse(phone.at.engine.status().unreadable)
        cloud.seed(Introduction.key(desk.id), "nonsense".toByteArray())
        cloud.seed(Introduction.key(desk.id), ByteArray(Introduction.MAX_BYTES + 1))
        phone.sync()
        assertEquals(1, phone.list!!.computers.size)
        assertFalse(phone.at.engine.status().unreadable)
    }

    @Test fun pairingByCodeAfterSigningInPreservesCloudGroupAndAddsUnsignedComputer() {
        // Case 9 & Case 12: Google-first phone + laptop, then QR-pair with laptop (already in group)
        // and with desk (unsigned-in computer), preserving every device once with its original identity.
        val phone = Phone(1)
        val ownIdBefore = phone.signer.id
        phone.devices.signedIn()
        val founder = laptop.founder("Laptop")
        val phoneByLaptop = laptop.admit(phone.signer, time, "My phone")
        laptop.tell(listOf(founder, phoneByLaptop))
        phone.sync()
        assertEquals(setOf(ownIdBefore, laptop.id), phone.list!!.devices.map { it.id }.toSet())

        // Case 9: scanning laptop's QR code when already in the same group via Drive keeps laptop once.
        time += 1000
        val rePairReply = listOf(founder, laptop.admit(phone.signer, time, "My phone"))
        phone.change { list ->
            val group = list.group()
            assertTrue(group.join(laptop.id, ownIdBefore, rePairReply, time))
            list.with(group).copy(waiting = list.waiting - laptop.id)
        }
        assertEquals(setOf(ownIdBefore, laptop.id), phone.list!!.devices.map { it.id }.toSet())
        assertEquals(2, phone.list!!.devices.size)

        // Case 12: scanning an unsigned-in computer (desk) merges desk into the existing cloud group,
        // publishes desk to Drive so laptop learns of desk, and desk keeps its identity if it signs in later.
        time += 1000
        val deskFounder = desk.admit(desk, time, "Desk")
        val phoneByDesk = desk.admit(phone.signer, time, "My phone")
        phone.change { list ->
            val group = list.group()
            assertTrue(group.join(desk.id, ownIdBefore, listOf(deskFounder, phoneByDesk), time))
            list.with(group).copy(waiting = list.waiting - desk.id)
        }
        assertEquals(setOf(ownIdBefore, laptop.id, desk.id), phone.list!!.devices.map { it.id }.toSet())
        assertEquals(3, phone.list!!.devices.size)
        assertTrue(phone.devices.knows(laptop.id))
        assertFalse(phone.devices.knows(desk.id))

        phone.sync()
        val published = Introduction.decode(phone.told.single().key, phone.told.single().file.readText(), time)!!
        assertEquals(setOf(ownIdBefore, laptop.id, desk.id), published.members.filter { it.live }.map { it.id }.toSet())

        // Later, desk signs in to Google itself with the exact same identity.
        time += 1000
        desk.tell(listOf(deskFounder, phoneByDesk, founder), since = time, at = time)
        phone.sync()
        assertTrue(phone.devices.knows(desk.id))
        assertEquals(setOf(ownIdBefore, laptop.id, desk.id), phone.list!!.devices.map { it.id }.toSet())
        assertEquals(3, phone.list!!.devices.size)
    }

    @Test fun deviceIdentityPreservedAndRemovedDeviceDoesNotReturnFromOfflinePeerSignIn() {
        // Case 7: Wi-Fi paired group (laptop + desk + phone1 + offline phone2). Desk is removed while
        // paired-only. Offline phone2 signs in first with stale list, then laptop signs in with removal:
        // desk stays removed, identities stay identical, and desk can only come back by its own sign-in.
        val phone1 = Phone(1)
        val phone2 = Phone(2)
        val id1Before = phone1.signer.id
        val id2Before = phone2.signer.id
        val founder = laptop.founder("Laptop")
        val deskMember = laptop.admit(desk, time - 3000, "Desk")
        val p1Member = laptop.admit(phone1.signer, time - 2000, "Phone 1")
        val p2Member = laptop.admit(phone2.signer, time - 2000, "Phone 2")
        val initial = listOf(founder, deskMember, p1Member, p2Member)
        phone1.list = DeviceList(phone1.signer.id, initial)
        phone2.list = DeviceList(phone2.signer.id, initial)

        // While paired-only, laptop removes desk; phone1 hears it, offline phone2 does not.
        val removedAt = time - 1000
        val deskRemoved = laptop.remove(deskMember, removedAt)
        phone1.list = DeviceList(phone1.signer.id, listOf(founder, deskRemoved, p1Member, p2Member))

        // Offline phone2 signs in FIRST (carrying stale live desk!), then laptop signs in with removal.
        phone2.devices.signedIn()
        phone2.sync()
        time += 500
        laptop.tell(listOf(founder, deskRemoved, p1Member, p2Member), since = time, at = time)
        phone1.devices.signedIn()
        phone1.sync()
        phone2.sync()

        assertEquals(id1Before, phone1.list!!.own)
        assertEquals(id2Before, phone2.list!!.own)
        assertFalse(phone1.live(desk.id), "Removed device must not come back from offline peer sign-in")
        assertFalse(phone2.live(desk.id), "Offline peer must adopt removal on sign-in")
        assertEquals(setOf(laptop.id, id1Before, id2Before), phone1.list!!.devices.map { it.id }.toSet())
        assertEquals(setOf(laptop.id, id1Before, id2Before), phone2.list!!.devices.map { it.id }.toSet())

        // Desk can come back by its own sign-in after the removal.
        time += 1000
        val deskBack = desk.admit(desk, time, "Desk").copy(removed = deskRemoved.removed)
        desk.tell(listOf(deskBack), since = time, at = time)
        phone1.sync()
        phone2.sync()
        assertTrue(phone1.live(desk.id), "Removed device can come back by its own sign-in")
        assertTrue(phone2.live(desk.id))
        assertEquals(4, phone1.list!!.devices.size)
        assertEquals(4, phone2.list!!.devices.size)
    }

    @Test fun longAbsentPairedOnlyDeviceMeetsGroupMovedToGoogle() {
        // Case 10: phone paired over Wi-Fi goes away for 60 days while laptop and desk move to Google
        // and add a tablet. Phone returns over LAN, then signs in: converges with each device once.
        val phone = Phone(1)
        val tablet = Signer.phone()
        val founder = laptop.founder("Laptop")
        val deskMember = laptop.admit(desk, time - 4000, "Desk")
        val phoneMember = laptop.admit(phone.signer, time - 3000, "My phone")
        phone.list = DeviceList(phone.signer.id, listOf(founder, deskMember, phoneMember))

        // 60 days later, laptop + desk have moved to Google, renamed laptop, and added tablet.
        time += 60L * 86_400_000L
        val renamedLaptop = laptop.describe(founder, time, "Laptop Pro")
        val tabletMember = laptop.admit(tablet, time, "Tablet")
        val groupAfter = listOf(renamedLaptop, deskMember, phoneMember, tabletMember)
        laptop.tell(groupAfter, since = time, at = time)

        // Phone returns still paired-only and exchanges members with laptop over LAN.
        phone.change { list ->
            val group = list.group()
            assertTrue(group.merge(laptop.id, groupAfter, time))
            list.with(group)
        }
        assertEquals(setOf(laptop.id, desk.id, phone.signer.id, tablet.id), phone.list!!.devices.map { it.id }.toSet())
        assertEquals("Laptop Pro", phone.list!!.computer(laptop.id)?.name?.v)

        // Phone then signs in to Google: identity preserved, each device listed once.
        phone.devices.signedIn()
        phone.sync()
        assertEquals(setOf(laptop.id, desk.id, phone.signer.id, tablet.id), phone.list!!.devices.map { it.id }.toSet())
        assertEquals(4, phone.list!!.devices.size)
    }

    @Test fun googleFirstSignOutEveryoneContinueWifiAndSignInAgain() {
        // Case 13: Google-first (never used a code), everyone signs out (including after backup deletion),
        // continues over Wi-Fi only (adding a new device), then signs in again -> republishes cleanly.
        val phone = Phone(1)
        phone.devices.signedIn()
        val founder = laptop.founder("Laptop")
        val phoneAdmitted = laptop.admit(phone.signer, time, "My phone")
        laptop.tell(listOf(founder, phoneAdmitted), since = time, at = time)
        phone.sync()
        assertEquals(setOf(laptop.id, phone.signer.id), phone.list!!.devices.map { it.id }.toSet())

        // Both sign out and delete backup from Drive. The containing folder stays.
        phone.at.engine.deleteAllFromDrive()
        assertTrue(cloud.keys.all { it == "@folder" })

        // Continue over Wi-Fi only: laptop admits desk and exchanges with phone.
        time += 5000
        val deskAdmitted = laptop.admit(desk, time, "Desk")
        val wifiList = listOf(founder, phoneAdmitted, deskAdmitted)
        phone.change { list ->
            val group = list.group()
            assertTrue(group.merge(laptop.id, wifiList, time))
            list.with(group)
        }
        assertEquals(setOf(laptop.id, phone.signer.id, desk.id), phone.list!!.devices.map { it.id }.toSet())

        // Sign in again: phone republishes its own introduction even though Drive was wiped.
        time += 1000
        phone.start()
        phone.devices.signedIn()
        laptop.tell(wifiList, since = time, at = time)
        phone.sync()
        assertEquals(1, phone.told.size)
        val published = Introduction.decode(phone.told.single().key, phone.told.single().file.readText(), time)!!
        assertEquals(setOf(laptop.id, phone.signer.id, desk.id), published.members.filter { it.live }.map { it.id }.toSet())
    }
}

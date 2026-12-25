package dev.cloudwind.core

import java.io.ByteArrayOutputStream
import java.io.File
import kotlin.io.path.createTempDirectory
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertTrue

/** docs/LOCKED_COLLECTIONS.md through Google Drive and the relay. */
class LockedCloudTest {
    private val root = createTempDirectory("locked-cloud").toFile()
    private val cloud = FakeDrive(File(root, "drive").apply { mkdirs() })
    @AfterTest fun clear() { root.deleteRecursively() }

    private fun phone(number: Int) = CloudPhone(number, cloud, root)
    private val CloudPhone.locked get() = library.locked
    private fun CloudPhone.texts() = library.viewSince(0).items.mapNotNull { it.text }.sorted()
    private fun CloudPhone.inside() = locked.open(OpenedBoxes()).items.mapNotNull { it.text ?: it.name }.sorted()
    private fun CloudPhone.lock(collection: String) { locked.lock(collection); locked.settleCollection(collection) }
    private fun CloudPhone.item(text: String) = library.viewSince(0).items.single { it.text == text }.id
    private fun CloudPhone.later(ms: Long) { device.time += ms }
    private fun CloudPhone.load(id: String) {
        val file = locked.sealedFile(id)!!
        val target = File(dir, "loaded-" + file.sha256)
        engine.fetch(file.sha256, file.size, target)
        cache[file.sha256] = target
    }
    private fun CloudPhone.bytes(id: String) = String(ByteArrayOutputStream().also { locked.readFile(id, it) }.toByteArray())

    /** Everything readable in the state files that are in the cloud now. */
    private fun stored(): String = cloud.states().flatMap { cloud.read(it) }.joinToString("\n") { it.encode() }

    @Test fun aLockReachesDriveEncryptedAndANewPhoneOpensIt() {
        val (a, b) = phone(1) to phone(2)
        val work = a.library.createCollection("Work")
        val note = a.library.addText(work, "text", "top secret", "Phone")
        a.library.setTitle(note, "Telling title")
        a.add(work, "plan.pdf", "secret file".toByteArray())
        val long = "long secret ".repeat(9_000)
        a.library.addText(work, "text", long, "Phone")
        a.sync(); a.files(); b.sync()
        assertTrue("top secret" in stored())
        a.later(1000)
        a.lock(work)
        a.sync(); a.files()
        for (secret in listOf("top secret", "Telling", "plan.pdf", "long secret")) assertFalse(secret in stored(), secret)
        b.sync()
        assertEquals(0, b.library.viewSince(0).items.size)
        val fresh = phone(3)
        fresh.sync()
        for (one in listOf(b, fresh)) {
            assertEquals(listOf(long.take(65536).trimEnd(), "plan.pdf", "top secret"), one.inside().map { it.trimEnd() })
            val file = one.locked.open(OpenedBoxes()).items.single { it.name == "plan.pdf" }.id
            one.load(file)
            assertEquals("secret file", one.bytes(file))
        }
        b.later(2000)
        b.locked.removeLock(work)
        b.locked.settleCollection(work)
        b.sync(); b.files(); a.sync(); fresh.sync()
        assertEquals("Telling title", a.library.item(note)!!.custom_title)
        assertEquals("Telling title", fresh.library.item(note)!!.custom_title)
    }

    @Test fun protectedItemsFollowTheSwitchesAndOpenElsewhere() {
        val (a, b) = phone(1) to phone(2)
        val work = a.library.createCollection("Work")
        val home = a.library.createCollection("Home")
        a.library.setCloud(home, false)
        val one = a.library.addText(work, "text", "sk-in-drive", "Phone")
        val two = a.library.addText(home, "text", "sk-at-home", "Phone")
        a.library.setTitle(one, "Drive key")
        a.locked.protect(one)
        a.locked.protect(two)
        a.sync(); b.sync()
        assertFalse("sk-" in stored())
        assertEquals("Drive key", b.library.item(one)!!.custom_title)
        assertEquals("sk-in-drive", b.locked.read(one)!!.text)
        assertEquals(null, b.library.item(two))
    }

    @Test fun whatDriveKeptOfACollectionWithoutBackupIsReplaced() {
        val (a, b) = phone(1) to phone(2)
        val work = a.library.createCollection("Work")
        a.library.addText(work, "text", "kept there", "Phone")
        a.sync(); b.sync()
        a.later(1000)
        a.library.setCloud(work, false)
        a.later(1000)
        a.library.addText(work, "text", "never there", "Phone")
        a.sync()
        assertTrue("kept there" in stored())
        a.later(1000)
        a.lock(work)
        a.sync()
        assertFalse("kept there" in stored())
        assertEquals(1, Regex("\"kind\":\"locked\"").findAll(stored()).count())
        b.sync()
        assertEquals(listOf("kept there"), b.inside())
    }

    @Test fun aKeyThatCannotBeStoredComesWithTheNextSync() {
        val (a, b) = phone(1) to phone(2)
        val work = a.library.createCollection("Work")
        a.library.addText(work, "text", "patience", "Phone")
        a.lock(work)
        a.sync()
        b.device.keys.broken = true
        b.sync()
        assertFalse(b.locked.hasKey)
        // It does not take the key out of the cloud for the others.
        b.library.createCollection("Something new")
        b.sync()
        assertTrue("key:" in stored())
        b.device.keys.broken = false
        b.sync()
        assertEquals(listOf("patience"), b.inside())
    }

    @Test fun anUnreadableKeyIsNotTakenOutOfDrive() {
        val a = phone(1)
        val work = a.library.createCollection("Work")
        a.library.addText(work, "text", "still there", "Phone")
        a.lock(work)
        a.sync()
        a.device.keys.broken = true
        a.library.createCollection("Another")
        a.sync()
        assertTrue("key:" in stored())
    }

    @Test fun whatWaitsForTheLockDoesNotReachDrive() {
        val (a, b) = phone(1) to phone(2)
        val work = a.library.createCollection("Work")
        a.sync(); b.sync()
        a.later(1000)
        a.lock(work)
        a.sync()
        b.later(500)
        b.library.addText(work, "text", "added offline", "Phone")
        b.sync()
        assertEquals(listOf("added offline"), b.inside())
        assertFalse("added offline" in stored())
        b.later(LockedItems.WAIT_MS)
        b.locked.settle()
        b.sync(); a.sync()
        assertFalse("added offline" in stored())
        assertEquals(listOf("added offline"), a.inside())
    }

    @Test fun phonesThatAgreeStopWriting() {
        val (a, b) = phone(1) to phone(2)
        val work = a.library.createCollection("Work")
        a.library.addText(work, "text", "calm", "Phone")
        a.lock(work)
        repeat(3) { a.sync(); b.sync() }
        val before = cloud.states().map { it.key }.toSet()
        repeat(3) { a.later(600_000); b.later(600_000); a.sync(); b.sync() }
        assertEquals(before, cloud.states().map { it.key }.toSet())
    }

    @Test fun anotherAccountForgetsTheKeys() {
        val a = phone(1)
        val work = a.library.createCollection("Work")
        a.library.addText(work, "text", "old account", "Phone")
        a.lock(work)
        a.device.db.transaction { ShelfSchema.clear(a.device.db) }
        assertFalse(a.locked.hasKey)
        assertEquals(0L, a.device.db.first("SELECT count(*) FROM library_locked") { it.long(0) })
    }

    @Test fun theRelayCarriesThemToo() {
        val (a, b) = phone(1) to phone(2)
        val work = a.library.createCollection("Work")
        a.sync(); b.sync()
        val since = a.library.revision
        a.library.addText(work, "text", "over the relay", "Phone")
        a.lock(work)
        val records = a.engine.hubRecords(since, a.library.revision)
        assertFalse(records.any { "over the relay" in it.encode() })
        b.engine.hubReceive(HubWire.Note("library", collections = records.mapNotNull { it.collection }, items = records.mapNotNull { it.item }))
        assertEquals(listOf("over the relay"), b.inside())
    }
}

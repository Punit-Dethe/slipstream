package dev.cloudwind.core

import java.io.File
import kotlin.io.path.createTempDirectory
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** "Sync with your devices" (this phone only) and "Back up to Google Drive" (all devices) of each collection. */
class CollectionSwitchesTest {
    private val root = createTempDirectory("switches").toFile()
    private val cloud = FakeDrive(File(root, "drive").apply { mkdirs() })
    @AfterTest fun clear() { root.deleteRecursively() }

    private fun TestDevice.collection(name: String) = library.viewSince(0).collections.single { it.name == name }
    private fun TestDevice.item(text: String) = library.viewSince(0).items.single { it.text == text }
    private fun TestDevice.texts() = library.viewSince(0).items.mapNotNull { it.text }.sorted()
    private fun TestDevice.names() = library.viewSince(0).collections.map { it.name }.sorted()
    private fun CloudPhone.collection(name: String) = device.collection(name)
    private fun CloudPhone.item(text: String) = device.item(text)
    private fun CloudPhone.texts() = device.texts()

    // ==================== Back up to Google Drive: the field ====================

    @Test fun theCloudSwitchMergesLikeANameAndIsOnWithoutAValue() {
        val a = TestDevice(1)
        val b = TestDevice(2)
        val ideas = a.library.createCollection("Ideas")
        transfer(a, b)
        assertTrue(b.collection("Ideas").cloud)
        assertNull(a.library.snapshot().collections.single().cloud, "Only a user's action stamps it")
        a.time += 1000
        a.library.setCloud(ideas, false)
        b.time += 2000
        b.library.setCloud(ideas, true)
        b.library.setCloud(ideas, false)
        b.library.setCloud(ideas, true)
        transfer(a, b); transfer(b, a)
        assertEquals(a.library.snapshot(), b.library.snapshot())
        assertTrue(a.collection("Ideas").cloud, "The newest action wins")
        // A page without the field leaves the value alone, as from an older app.
        b.time += 1000
        b.library.setCloud(ideas, false)
        a.library.apply("old", LibraryPage(cursor = "1", collections = listOf(a.library.snapshot().collections.single().copy(cloud = null))))
        transfer(b, a)
        assertFalse(a.collection("Ideas").cloud)
        a.library.apply("old", LibraryPage(cursor = "2", collections = listOf(a.library.snapshot().collections.single().copy(cloud = null))))
        assertFalse(a.collection("Ideas").cloud)
    }

    @Test fun aCloudChangeAloneDoesNotBringBackADeletedCollection() {
        val a = TestDevice(1)
        val b = TestDevice(2)
        val ideas = a.library.createCollection("Ideas")
        transfer(a, b)
        b.time += 1000
        b.library.deleteCollection(ideas)
        a.time += 2000
        a.library.setCloud(ideas, false)
        transfer(a, b); transfer(b, a)
        assertEquals(emptyList(), a.names())
        assertEquals(emptyList(), b.names())
        assertEquals(a.library.snapshot(), b.library.snapshot())
    }

    // ==================== Sync with your devices ====================

    @Test fun aCollectionMadePrivateNeverLeavesThisPhone() {
        val a = TestDevice(1)
        val b = TestDevice(2)
        val secret = a.library.createCollection("Secret", private = true)
        val shared = a.library.createCollection("Shared")
        a.library.addText(secret, "text", "only here", "Phone")
        val both = a.library.addText(secret, "text", "in both", "Phone")
        a.library.addToCollection(both, shared)
        a.library.deleteItem(a.library.addText(secret, "text", "deleted here", "Phone"))
        assertFalse(a.collection("Secret").shared)
        val page = libraryJson.encodeToString(LibraryPage.serializer(), a.library.changesFor(b.id)!!.page)
        assertFalse(secret in page || "only here" in page || "deleted here" in page, page)
        transfer(a, b)
        assertEquals(listOf("Shared"), b.names())
        assertEquals(listOf("in both"), b.texts())
        assertEquals(listOf(b.collection("Shared").id), b.item("in both").effectiveCategories)
        // Not through the cloud either, also when another device passes it on.
        val phone = CloudPhone(3, cloud, root)
        transfer(a, phone.device)
        phone.sync()
        phone.device.time += CloudEngine.RELAY_MS + 1
        phone.sync()
        val fresh = CloudPhone(4, cloud, root)
        fresh.sync()
        assertEquals(listOf("in both"), fresh.texts())
        assertEquals(listOf("Shared"), fresh.device.names())
    }

    @Test fun aPrivateCollectionStopsSendingIgnoresWhatComesAndOthersKeepTheirCopy() {
        val a = TestDevice(1)
        val b = TestDevice(2)
        val ideas = a.library.createCollection("Ideas")
        val work = a.library.createCollection("Work")
        a.library.addText(ideas, "text", "note", "Phone")
        val both = a.library.addText(ideas, "text", "both", "Phone")
        a.library.addToCollection(both, work)
        transfer(a, b)
        val before = b.shown()
        a.time += 1000
        a.library.setShared(ideas, false)
        assertNull(a.library.changesFor(b.id)?.page?.collections?.firstOrNull { it.uid == ideas })
        a.library.updateCollection(ideas, name = "Private ideas")
        a.library.addText(ideas, "text", "new here", "Phone")
        a.library.removeFromCollection(a.item("note").id, ideas)
        a.library.setTitle(a.item("both").id, "Titled")
        transfer(a, b)
        // Nothing went, except the edit of an item that is also in a shared collection.
        assertEquals(listOf("Ideas", "Work"), b.names())
        assertEquals(listOf("both", "note"), b.texts())
        assertEquals("Titled", b.item("both").custom_title)
        assertEquals(before.second.getValue(b.item("note").id), b.shown().second.getValue(b.item("note").id))
        assertEquals(setOf(ideas, work), b.item("both").effectiveCategories.toSet())
        // What the others do with it is ignored here.
        b.time += 5000
        b.library.updateCollection(ideas, name = "Renamed elsewhere")
        b.library.addText(ideas, "text", "from b", "PC")
        b.library.removeFromCollection(b.item("both").id, ideas)
        b.library.deleteCollection(work)
        transfer(b, a)
        assertEquals(listOf("Private ideas"), a.names())
        assertEquals(listOf("both", "new here"), a.texts())
        assertEquals(listOf(ideas), a.item("both").effectiveCategories)
        // A collection by the same name elsewhere does not join it.
        val c = TestDevice(3)
        c.library.createCollection("Private ideas")
        transfer(c, a)
        assertEquals(listOf("Private ideas", "Private ideas"), a.names())
    }

    @Test fun sharingAgainSendsWhatItHoldsHereNow() {
        val a = TestDevice(1)
        val b = TestDevice(2)
        val ideas = a.library.createCollection("Ideas")
        a.library.addText(ideas, "text", "note", "Phone")
        transfer(a, b)
        a.time += 1000
        a.library.setShared(ideas, false)
        a.library.updateCollection(ideas, name = "Thoughts")
        a.library.addText(ideas, "text", "while private", "Phone")
        a.library.deleteItem(a.library.addText(ideas, "text", "gone again", "Phone"))
        b.time += 2000
        b.library.updateCollection(ideas, name = "Elsewhere")
        transfer(b, a)
        a.time += 5000
        a.library.setShared(ideas, true)
        assertTrue(a.collection("Thoughts").shared)
        transfer(a, b); transfer(b, a)
        assertEquals(listOf("Thoughts"), b.names())
        assertEquals(listOf("note", "while private"), b.texts())
        assertEquals(a.shown(), b.shown())
    }

    // ==================== Back up to Google Drive: what goes there ====================

    @Test fun withBackupOffItemsTravelOnlyOverTheNetworkAndNothingIsDeleted() {
        val a = CloudPhone(1, cloud, root)
        val b = CloudPhone(2, cloud, root)
        val ideas = a.library.createCollection("Ideas")
        val work = a.library.createCollection("Work")
        a.library.addText(ideas, "text", "old", "Phone")
        a.library.addText(ideas, "text", "mixed", "Phone")
        a.sync()
        b.sync()
        assertEquals(listOf("mixed", "old"), b.texts())

        a.device.time += 1000
        a.library.setCloud(ideas, false)
        a.library.addToCollection(a.item("mixed").id, work)
        a.library.addText(ideas, "text", "new", "Phone")
        a.library.setTitle(a.item("old").id, "Edited after")
        val pdf = a.add(ideas, "plan.pdf", ByteArray(4000) { it.toByte() })
        a.sync()
        a.files()
        assertNull(cloud.blob(pdf.sha256), "No file of a cloud-off collection")

        // Every device learns the switch, also through Drive, and keeps everything it had.
        b.sync()
        assertFalse(b.collection("Ideas").cloud)
        assertEquals(listOf("mixed", "old"), b.texts())
        assertNull(b.item("old").custom_title)
        assertEquals(setOf(b.collection("Ideas").id, b.collection("Work").id), b.item("mixed").effectiveCategories.toSet())
        // What Drive had stays there for a device that comes later; the mixed item goes with its cloud-on collection.
        val fresh = CloudPhone(3, cloud, root)
        fresh.sync()
        assertEquals(listOf("mixed", "old"), fresh.texts())
        assertEquals(listOf(fresh.collection("Work").id), fresh.item("mixed").effectiveCategories)
        assertNull(fresh.item("old").custom_title, "Only what was there before")
        // Publishing something else keeps it there as well.
        a.device.time += 1000
        a.library.addText(work, "text", "other change", "Phone")
        a.sync()
        val later = CloudPhone(4, cloud, root)
        later.sync()
        assertEquals(listOf("mixed", "old", "other change"), later.texts())

        // Over the network everything goes.
        transfer(a.device, b.device)
        assertEquals(listOf("mixed", "new", "old", "other change", "plan.pdf"), (b.texts() + b.device.library.viewSince(0).items.mapNotNull { it.name }).sorted())

        // On again: the current items go to the cloud as usual.
        a.device.time += 1000
        a.library.setCloud(ideas, true)
        a.sync()
        a.files()
        assertNotNull(cloud.blob(pdf.sha256))
        val last = CloudPhone(5, cloud, root)
        last.sync()
        assertEquals(listOf("mixed", "new", "old", "other change"), last.texts())
        assertEquals("Edited after", last.item("old").custom_title)
    }

    @Test fun theHubCarriesTheSwitchButNotTheItemsOfACloudOffCollection() {
        val a = CloudPhone(1, cloud, root)
        val b = CloudPhone(2, cloud, root)
        val ideas = a.library.createCollection("Ideas")
        val work = a.library.createCollection("Work")
        val only = a.library.addText(ideas, "text", "only in ideas", "Phone")
        val mixed = a.library.addText(ideas, "text", "mixed", "Phone")
        a.library.addToCollection(mixed, work)
        val start = a.library.revision
        a.library.setCloud(ideas, false)
        a.device.time += 1000
        a.library.setTitle(only, "Edited")
        a.library.setTitle(mixed, "Edited too")
        val records = a.engine.hubRecords(start, a.library.revision)
        assertEquals(false, records.single { it.collection?.uid == ideas }.collection!!.cloud?.v)
        assertTrue(records.none { it.item?.uid == only })
        assertEquals(setOf(work), records.single { it.item?.uid == mixed }.item!!.memberships.keys)
        // And from the start, through Drive and the hub alike.
        val all = a.engine.hubRecords(0, a.library.revision)
        assertTrue(all.none { it.item?.uid == only })
        // A receiver that misses rows or memberships deletes nothing.
        transfer(a.device, b.device)
        b.engine.hubReceive(HubWire.Note("records", records.mapNotNull { it.collection }, records.mapNotNull { it.item }))
        assertEquals(listOf("mixed", "only in ideas"), b.texts())
        assertEquals(setOf(ideas, work), b.item("mixed").effectiveCategories.toSet())
    }

    @Test fun aPhoneThatKeepsACollectionPrivateIgnoresItFromTheCloud() {
        val a = CloudPhone(1, cloud, root)
        val b = CloudPhone(2, cloud, root)
        val ideas = a.library.createCollection("Ideas")
        a.library.addText(ideas, "text", "first", "Phone")
        a.sync()
        b.sync()
        b.library.setShared(b.collection("Ideas").id, false)
        a.device.time += 1000
        a.library.updateCollection(ideas, name = "Renamed")
        a.library.addText(ideas, "text", "second", "Phone")
        a.sync()
        b.sync()
        assertEquals(listOf("Ideas"), b.device.names())
        assertEquals(listOf("first"), b.texts())
    }
}

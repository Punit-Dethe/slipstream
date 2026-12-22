package dev.cloudwind.core

import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.File
import java.util.zip.ZipInputStream
import kotlin.io.path.createTempDirectory
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotEquals
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** Contract tests for docs/ACCOUNT_AND_ALL.md sections 0, 1, 2, 3 (archive), 4, and 6. */
class AllAndAccountsTest {
    private val root = createTempDirectory("all-accounts").toFile()
    private val cloud = FakeDrive(File(root, "drive").apply { mkdirs() })

    @AfterTest fun clear() { root.deleteRecursively() }

    private fun driveRecords(): List<CloudRecord> = cloud.states().flatMap { cloud.read(it) }
    private fun TestDevice.item(text: String) = library.viewSince(0).items.single { it.text == text }
    private fun TestDevice.texts() = library.viewSince(0).items.mapNotNull { it.text }.sorted()
    private fun TestDevice.allTexts() = library.viewSince(0).items.filter { it.inAll }.mapNotNull { it.text }.sorted()
    private fun TestDevice.names() = library.viewSince(0).collections.map { it.name }.sorted()

    // ==================== Section 0: Folders (one file, several places) ====================

    @Test fun deleteInsideLastCollectionKeepsItemInAllAndDeleteInAllKeepsItemInCollection() {
        val a = TestDevice(1)
        val b = TestDevice(2)
        val work = a.library.createCollection("Work")
        val id1 = a.library.addText(work, "text", "keep in all", "Phone")
        val id2 = a.library.addText(work, "text", "keep in work", "Phone")
        transfer(a, b)

        assertTrue(b.item("keep in all").inAll)
        assertEquals(listOf(work), b.item("keep in all").effectiveCategories)
        assertEquals(2, b.item("keep in all").placesCount)

        // Delete inside last collection -> removed from Work only, stays in All.
        a.time += 1000
        a.library.removeFromCollection(id1, work)
        val afterWorkDelete = a.item("keep in all")
        assertTrue(afterWorkDelete.inAll)
        assertTrue(afterWorkDelete.effectiveCategories.isEmpty())
        assertEquals(1, afterWorkDelete.placesCount)
        assertEquals(false, a.library.snapshot().items.single { it.uid == id1 }.deleted?.v)

        // Delete in All -> removed from All only, stays in Work.
        a.time += 1000
        a.library.removeFromAll(id2)
        val afterAllDelete = a.item("keep in work")
        assertFalse(afterAllDelete.inAll)
        assertEquals(listOf(work), afterAllDelete.effectiveCategories)
        assertEquals(1, afterAllDelete.placesCount)
        assertEquals(false, a.library.snapshot().items.single { it.uid == id2 }.deleted?.v)

        // Both place deletes sync cleanly to b over LAN.
        transfer(a, b)
        assertTrue(b.item("keep in all").inAll)
        assertTrue(b.item("keep in all").effectiveCategories.isEmpty())
        assertFalse(b.item("keep in work").inAll)
        assertEquals(listOf(work), b.item("keep in work").effectiveCategories)
    }

    @Test fun leavingTheOnlyCollectionKnownHereKeepsTheItemInAllElsewhere() {
        val a = CloudPhone(1, cloud, root)
        val b = CloudPhone(2, cloud, root)
        val work = a.library.createCollection("Work")
        val both = a.library.addText(work, "text", "in All and Work", "Phone")
        val filed = a.library.addText(work, "text", "only Work", "Phone", includeInAll = false)
        a.sync(); b.sync()

        // Drive does not say that an item is in All while All is not backed up.
        assertFalse(b.library.item(both)!!.inAll)
        b.device.time += 1000
        b.library.removeFromCollection(both, work)
        assertEquals(true to 0, b.library.item(both)!!.let { it.inAll to it.effectiveCategories.size })
        b.sync(); a.sync()
        assertEquals(true to 0, a.library.item(both)!!.let { it.inAll to it.effectiveCategories.size })
        transfer(b.device, a.device)
        transfer(a.device, b.device)
        assertEquals(true to 0, a.library.item(both)!!.let { it.inAll to it.effectiveCategories.size })

        // The phone it was added on knows that it never was in All, and says so.
        assertFalse(b.library.item(filed)!!.inAll)
        a.device.time += 5000
        a.library.removeFromCollection(filed, work)
        assertNull(a.library.item(filed))
        transfer(a.device, b.device)
        assertNull(b.library.item(filed))

        // A delete in All is told also when nobody said that the item was in All.
        val other = a.library.addText(work, "text", "other", "Phone")
        a.sync(); b.sync()
        b.device.time += 9000
        b.library.removeFromCollection(other, work)
        assertTrue(b.library.item(other)!!.inAll)
        b.library.removeFromAll(other)
        assertNull(b.library.item(other))
        transfer(b.device, a.device)
        assertNull(a.library.item(other))
    }

    @Test fun deletingACollectionReturnsItsItemsToAllOnEveryDevice() {
        val a = TestDevice(1)
        val b = TestDevice(2)
        val work = a.library.createCollection("Work")
        val item = a.library.addText(work, "text", "taken out of All", "Phone")
        a.time += 1000
        a.library.removeFromAll(item)
        transfer(a, b)
        assertFalse(b.item("taken out of All").inAll)
        a.time += 1000
        a.library.deleteCollection(work)
        transfer(a, b)
        for (device in listOf(a, b)) {
            device.restart()
            assertEquals(true to 0, device.item("taken out of All").let { it.inAll to it.effectiveCategories.size })
        }
        b.time += 5000
        b.library.setFavorite(item, true)
        transfer(b, a)
        assertTrue(a.item("taken out of All").let { it.inAll && it.favorite })
        a.time += 9000
        a.library.setFavorite(item, false)
        a.library.removeFromAll(item)
        transfer(a, b)
        assertTrue(a.texts().isEmpty() && b.texts().isEmpty())
    }

    @Test fun addingToACollectionAfterPreviousCollectionWasDeletedKeepsItemInAll() {
        val a = TestDevice(1)
        val b = TestDevice(2)
        val work = a.library.createCollection("Work")
        val ideas = a.library.createCollection("Ideas")
        val item = a.library.addText(work, "text", "returned to all", "Phone")
        a.time += 1000
        a.library.removeFromAll(item)
        transfer(a, b)
        a.time += 1000
        a.library.deleteCollection(work)
        transfer(a, b)
        assertEquals(true to emptyList<String>(), a.item("returned to all").let { it.inAll to it.effectiveCategories })
        assertEquals(true to emptyList<String>(), b.item("returned to all").let { it.inAll to it.effectiveCategories })

        a.time += 1000
        a.library.addToCollection(item, ideas)
        transfer(a, b)
        assertEquals(true to listOf(ideas), a.item("returned to all").let { it.inAll to it.effectiveCategories })
        assertEquals(true to listOf(ideas), b.item("returned to all").let { it.inAll to it.effectiveCategories })
    }

    @Test fun leavingLastCollectionAfterAnotherCollectionWasDeletedReturnsItemToAll() {
        val a = TestDevice(1)
        val b = TestDevice(2)
        val work = a.library.createCollection("Work")
        val item = a.library.addText(work, "text", "saved", "Phone")
        a.time += 1000
        a.library.removeFromAll(item)
        transfer(a, b)
        val personal = b.library.createCollection("Personal", private = true)
        b.time += 1000
        b.library.addToCollection(item, personal)

        // Deleting Work returns the item to All on A while B still holds it in Personal.
        a.time += 2000
        a.library.deleteCollection(work)
        transfer(a, b)
        assertEquals(true to emptyList<String>(), a.item("saved").let { it.inAll to it.effectiveCategories })
        assertEquals(false to listOf(personal), b.item("saved").let { it.inAll to it.effectiveCategories })

        // Removing it from Personal on B returns it to All instead of deleting it on A.
        b.time += 3000
        b.library.removeFromCollection(item, personal)
        transfer(b, a)
        assertEquals(true to emptyList<String>(), b.item("saved").let { it.inAll to it.effectiveCategories })
        assertEquals(true to emptyList<String>(), a.item("saved").let { it.inAll to it.effectiveCategories })
    }

    @Test fun leavingSharedCollectionOverDriveDoesNotEnterPrivateAll() {
        val a = CloudPhone(1, cloud, root)
        val b = CloudPhone(2, cloud, root)
        b.library.setAllShared(false)
        val work = a.library.createCollection("Work")
        val note = a.library.addText(work, "text", "work note", "Phone")
        a.sync(); b.sync()
        assertEquals(false to listOf(work), b.library.item(note)!!.let { it.inAll to it.effectiveCategories })

        // A removes the item from Work while keeping it in A's All; Drive sends Work = false with All absent.
        a.device.time += 1000
        a.library.removeFromCollection(note, work)
        a.sync(); b.sync()
        assertEquals(true to emptyList<String>(), a.library.item(note)!!.let { it.inAll to it.effectiveCategories })
        assertNull(b.library.item(note))
    }

    @Test fun leavingACollectionMadePrivateHereNeverDeletesAnotherDevicesItem() {
        val a = CloudPhone(1, cloud, root)
        val b = CloudPhone(2, cloud, root)
        val work = a.library.createCollection("Work")
        val note = a.library.addText(work, "text", "from the other phone", "Phone")
        a.sync(); b.sync()

        // Drive does not say that A has it in All too, and being only in a private collection here does not prove otherwise.
        b.library.setShared(work, false)
        b.device.time += 1000
        b.library.removeFromCollection(note, work)
        b.sync(); a.sync()
        assertEquals(true to listOf(work), a.library.item(note)!!.let { it.inAll to it.effectiveCategories })
        assertEquals(true to emptyList<String>(), b.library.item(note)!!.let { it.inAll to it.effectiveCategories })
    }

    @Test fun anItemShownInAllHereIsInAllEverywhereOnceItGetsANewCollection() {
        val a = TestDevice(1)
        val b = TestDevice(2)
        val work = a.library.createCollection("Work", private = true)
        val ideas = a.library.createCollection("Ideas")
        val item = a.library.addText(work, "text", "note", "Phone")
        // Nobody was told whether it is in All.
        a.time += 1000
        a.library.setShared(work, true)
        transfer(a, b)
        assertEquals(false to listOf(work), b.item("note").let { it.inAll to it.effectiveCategories })

        // It leaves the only collection B knows of, is in All there, and then gets another one.
        b.time += 2000
        b.library.removeFromCollection(item, work)
        assertEquals(true to emptyList<String>(), b.item("note").let { it.inAll to it.effectiveCategories })
        b.time += 1000
        b.library.addToCollection(item, ideas)
        transfer(b, a)
        assertEquals(true to listOf(ideas), b.item("note").let { it.inAll to it.effectiveCategories })
        assertEquals(true to listOf(ideas), a.item("note").let { it.inAll to it.effectiveCategories })
    }

    @Test fun removingFromTheLastPlaceStampsDeletedAndDeleteEverywhereRemovesAllPlaces() {
        val a = CloudPhone(1, cloud, root)
        val b = CloudPhone(2, cloud, root)
        val lan = TestDevice(3)
        val work = a.library.createCollection("Work")
        val stepByStep = a.library.addText(work, "text", "step by step", "Phone")
        val everywhere = a.library.addText(work, "text", "delete everywhere", "Phone")
        a.sync(); b.sync()
        transfer(a.device, lan)

        // Step-by-step removal from Work then All -> leaves no place -> stamped deleted.
        a.device.time += 1000
        a.library.removeFromCollection(stepByStep, work)
        assertTrue(a.library.item(stepByStep)!!.inAll)
        a.device.time += 1000
        val beforeLastRemove = a.library.revision
        a.library.removeFromAll(stepByStep)
        assertNull(a.library.item(stepByStep))

        // Delete everywhere on an item in 2 places -> stamped deleted across LAN, Hub, and Drive.
        a.device.time += 1000
        a.library.deleteItem(everywhere)
        assertNull(a.library.item(everywhere))

        // LAN receives stamped deletes for both.
        val lanItems = a.library.changesFor(lan.id)!!.page.items.associateBy { it.uid }
        assertEquals(true, lanItems.getValue(stepByStep).deleted?.v)
        assertEquals(true, lanItems.getValue(everywhere).deleted?.v)
        transfer(a.device, lan)
        assertTrue(lan.texts().isEmpty())

        // Hub receives bare/stamped deletes for both.
        val hubItems = a.engine.hubRecords(beforeLastRemove, a.library.revision).mapNotNull { it.item }.associateBy { it.uid }
        assertEquals(true, hubItems.getValue(stepByStep).deleted?.v)
        assertEquals(true, hubItems.getValue(everywhere).deleted?.v)

        // Drive receives deletes and b removes both.
        a.sync()
        val driveItems = driveRecords().mapNotNull { it.item }.associateBy { it.uid }
        assertEquals(true, driveItems.getValue(stepByStep).deleted?.v)
        assertEquals(true, driveItems.getValue(everywhere).deleted?.v)
        assertNull(driveItems.getValue(everywhere).content)
        b.sync()
        assertTrue(b.device.texts().isEmpty())

        // Undo / restore brings a deleted item back into its places.
        a.device.time += 1000
        a.library.restoreItem(everywhere, listOf(work, SharedLibrary.ALL_UID))
        val restored = a.library.item(everywhere)!!
        assertTrue(restored.inAll)
        assertEquals(listOf(work), restored.effectiveCategories)
    }

    @Test fun itemInPrivateCollectionOnlyNeverEntersAllAndFileActionSyncsThroughSharedPlace() {
        val a = TestDevice(1)
        val b = TestDevice(2)
        val work = a.library.createCollection("Work")
        val personal = a.library.createCollection("Personal", private = true)
        val onlyPrivate = a.library.addText(personal, "text", "secret note", "Phone")
        val both = a.library.addText(work, "text", "shared file", "Phone")
        a.library.addToCollection(both, personal)
        assertFalse(a.item("secret note").inAll)

        // Rename file action affects the file wherever it is, including Work on b.
        a.time += 1000
        a.library.setTitle(both, "Renamed title")
        transfer(a, b)
        assertEquals(listOf("Work"), b.names())
        assertEquals(listOf("shared file"), b.texts())
        assertEquals("Renamed title", b.item("shared file").custom_title)

        // Deleting private-only item from its only place stamps deleted immediately.
        a.time += 1000
        a.library.removeFromCollection(onlyPrivate, personal)
        assertNull(a.library.item(onlyPrivate))
    }

    // ==================== Section 1 & Section 6: All sync, switches, 5-min batching, hub policy ====================

    @Test fun aDeleteOnAnotherDeviceLeavesTheItemInAPrivateCollectionHere() {
        val a = TestDevice(1)
        val phone = TestDevice(2)
        val clip = a.library.addText(SharedLibrary.ALL_UID, "text", "clip", "PC")
        val second = a.library.addText(SharedLibrary.ALL_UID, "text", "second", "PC")
        transfer(a, phone)
        val personal = phone.library.createCollection("Personal", private = true)
        phone.time += 1000
        phone.library.addToCollection(clip, personal)
        phone.library.addToCollection(second, personal)
        val expected = false to listOf(personal)
        fun TestDevice.placeByText(text: String) =
            library.viewSince(0).items.firstOrNull { it.text == text }?.let { it.inAll to it.effectiveCategories }

        // All is the only place the other device knows of, so leaving it is a delete there.
        a.time += 5000
        a.library.removeFromAll(clip)
        a.library.removeFromAll(second)
        assertNull(a.library.item(clip))
        transfer(a, phone)
        assertNull(phone.library.item(clip), "old uid becomes an ordinary deleted record")
        val clipCopy = phone.item("clip").id
        val secondCopy = phone.item("second").id
        assertNotEquals(clip, clipCopy)
        assertNotEquals(second, secondCopy)
        assertEquals(expected, phone.placeByText("clip"))
        phone.restart()
        phone.library.apply(a.id, wire(a.library.snapshot()), remember = false)
        phone.library.pruneHistory()
        assertEquals(expected, phone.placeByText("clip"))
        assertNotNull(phone.db.first("SELECT removed_at FROM library_objects WHERE uid = ?", clip) { it.text(0) })
        assertNull(phone.db.first("SELECT removed_at FROM library_objects WHERE uid = ?", clipCopy) { it.text(0) })
        transfer(phone, a)
        assertTrue(a.texts().isEmpty())

        // Leaving that collection ends it, and Undo brings it back only here.
        phone.time += 9000
        phone.library.removeFromCollection(clipCopy, personal)
        assertNull(phone.library.item(clipCopy))
        phone.library.restoreItem(clipCopy, listOf(personal))
        assertEquals(expected, phone.placeByText("clip"))
        transfer(phone, a)
        assertTrue(a.texts().isEmpty())

        // Deleted here as well. Another delete elsewhere does not bring it back.
        phone.library.deleteItem(clipCopy)
        assertNull(phone.library.item(clipCopy))
        a.time += 20_000
        a.library.restoreItem(clip, listOf(SharedLibrary.ALL_UID))
        a.library.deleteItem(clip)
        transfer(a, phone)
        assertNull(phone.placeByText("clip"))

        // Sharing the collection sends only the copy in Personal, without reviving the deleted item in All.
        phone.time += 20_000
        phone.library.setShared(personal, true)
        transfer(phone, a)
        assertEquals(listOf("second"), a.texts())
        assertEquals(listOf("second"), phone.texts())
        val aSecond = a.item("second")
        assertEquals(secondCopy, aSecond.id)
        assertFalse(aSecond.inAll)
        assertEquals(listOf(personal), aSecond.effectiveCategories)
    }

    @Test fun remoteDeleteSplitsPrivateCopiesForAllActionsAndDuplicateRoutes() {
        val a = CloudPhone(1, cloud, root)
        val phone = CloudPhone(2, cloud, root)
        val work = a.library.createCollection("Work")
        val ideas = a.library.createCollection("Ideas")
        val names = listOf("edit_star", "move_out", "add_shared", "reshare_col", "remove_last", "delete_col")
        val oldIds = names.associateWith { a.library.addText(work, "text", it, "PC") }
        transfer(a.device, phone.device)
        a.sync()
        phone.sync()

        val personal = phone.library.createCollection("Personal", private = true)
        val personal2 = phone.library.createCollection("Personal2", private = true)
        phone.device.time += 1000
        for (name in listOf("edit_star", "move_out", "add_shared", "reshare_col", "remove_last")) {
            phone.library.addToCollection(oldIds.getValue(name), personal)
        }
        phone.library.addToCollection(oldIds.getValue("delete_col"), personal2)

        // Device A deletes all items everywhere, delivered twice over LAN and again over Drive.
        a.device.time += 5000
        for (id in oldIds.values) a.library.deleteItem(id)
        transfer(a.device, phone.device)
        phone.library.apply(a.device.id, wire(a.library.snapshot()), remember = false)
        a.sync()
        phone.sync()

        val copies = names.associateWith { name ->
            val shown = phone.device.library.viewSince(0).items.filter { it.text == name }
            assertEquals(1, shown.size, "duplicate deletes must keep exactly one copy for $name")
            assertNotEquals(oldIds.getValue(name), shown.single().id)
            shown.single().id
        }

        // 1. Edit title and star while private: stays private, old item stays deleted on A.
        phone.device.time += 1000
        phone.library.setTitle(copies.getValue("edit_star"), "Private title")
        phone.library.setFavorite(copies.getValue("edit_star"), true)
        transfer(phone.device, a.device)
        assertTrue(a.device.texts().isEmpty())

        // 2. Remove from last private place: disappears locally, sends nothing to A.
        phone.device.time += 1000
        phone.library.removeFromCollection(copies.getValue("remove_last"), personal)
        assertNull(phone.library.item(copies.getValue("remove_last")))
        transfer(phone.device, a.device)
        assertTrue(a.device.texts().isEmpty())

        // 3. Delete private collection Personal2: copy returns to All locally, old item stays deleted on A.
        phone.device.time += 1000
        phone.library.deleteCollection(personal2)
        val afterColDel = phone.device.item("delete_col")
        assertTrue(afterColDel.inAll)
        assertTrue(afterColDel.effectiveCategories.isEmpty())
        transfer(phone.device, a.device)
        assertTrue(a.device.texts().isEmpty())

        // 4. Move to shared Ideas: arrives on A ONLY in Ideas (not Work or All).
        phone.device.time += 1000
        phone.library.moveItem(copies.getValue("move_out"), ideas)
        transfer(phone.device, a.device)
        val aMoved = a.device.item("move_out")
        assertEquals(copies.getValue("move_out"), aMoved.id)
        assertEquals(listOf(ideas), aMoved.effectiveCategories)
        assertFalse(aMoved.inAll)

        // 5. Add to shared Ideas while keeping Personal: arrives on A ONLY in Ideas (not Work or All).
        phone.device.time += 1000
        phone.library.addToCollection(copies.getValue("add_shared"), ideas)
        transfer(phone.device, a.device)
        val aAdded = a.device.item("add_shared")
        assertEquals(copies.getValue("add_shared"), aAdded.id)
        assertEquals(listOf(ideas), aAdded.effectiveCategories)
        assertFalse(aAdded.inAll)

        // 6. Share Personal again: remaining copies arrive ONLY in Personal (not Work or All).
        phone.device.time += 1000
        phone.library.setShared(personal, true)
        transfer(phone.device, a.device)
        val aReshared = a.device.item("reshare_col")
        assertEquals(copies.getValue("reshare_col"), aReshared.id)
        assertEquals(listOf(personal), aReshared.effectiveCategories)
        assertFalse(aReshared.inAll)
        val aEdited = a.device.item("edit_star")
        assertEquals("Private title", aEdited.custom_title)
        assertTrue(aEdited.favorite)
        assertEquals(listOf(personal), aEdited.effectiveCategories)
        assertFalse(aEdited.inAll)
        assertEquals(listOf("add_shared", "edit_star", "move_out", "reshare_col"), a.device.texts())
        assertTrue(a.device.allTexts().isEmpty())
    }

    @Test fun aDeleteOnAnotherDeviceLeavesTheItemInAPrivateAllHere() {
        val a = TestDevice(1)
        val phone = TestDevice(2)
        val work = a.library.createCollection("Work")
        val clip = a.library.addText(work, "text", "clip", "PC")
        transfer(a, phone)
        phone.library.setAllShared(false)
        a.time += 5000
        a.library.deleteItem(clip)
        transfer(a, phone)
        assertNull(phone.library.item(clip))
        val copy = phone.item("clip")
        assertNotEquals(clip, copy.id)
        assertTrue(copy.inAll)
        assertTrue(copy.effectiveCategories.isEmpty())
        phone.time += 9000
        phone.library.removeFromAll(copy.id)
        assertNull(phone.library.item(copy.id))
        transfer(phone, a)
        assertTrue(a.texts().isEmpty())
    }

    @Test fun aliasJoinWithDeletedRecordSplitsPrivateCopyOnce() {
        val phone = CloudPhone(1, cloud, root)
        val dev = "bbbbbbbbbbbbbbbb"
        val base = phone.device.time
        val t1 = "%012x-0000-$dev".format(base + 1_000L)
        val t3 = "%012x-0000-$dev".format(base + 100_000L)
        val work = "1".repeat(32)
        val liveUid = "3".repeat(32)
        val deadUid = "2".repeat(32) // deadUid < liveUid so joinItem picks deadUid as canonical
        val workCol = LibraryCollection(uid = work, name = Field("Work", t1), order = Field(0L, t1), deleted = Field(false, t1))
        val liveItem = LibraryItem(
            uid = liveUid,
            content = Field(LibraryContent("text", text = "keep privately"), t1),
            favorite = Field(false, t1),
            deleted = Field(false, t1),
            memberships = mapOf(work to Field(true, t1)),
            origin = "PC",
            created = 1_000L,
            metaStamp = t1,
        )
        val deadItem = LibraryItem(uid = deadUid, deleted = Field(true, t3), memberships = mapOf(work to Field(true, t1)))
        phone.library.apply("pc", LibraryPage(cursor = "1", collections = listOf(workCol), items = listOf(liveItem)))
        val personal = phone.library.createCollection("Personal", private = true)
        phone.device.time = base + 2_000L
        phone.library.addToCollection(liveUid, personal)
        phone.library.apply("pc", LibraryPage(cursor = "2", items = listOf(deadItem)))

        // Incoming alias join unites liveUid (in private Personal) with already-deleted deadUid, delivered twice.
        val join = LibraryItem(uid = deadUid, deleted = Field(true, t3), aliases = listOf(liveUid))
        phone.library.apply("pc", LibraryPage(cursor = "3", items = listOf(join)))
        phone.library.apply("pc", LibraryPage(cursor = "4", items = listOf(join)))

        assertNull(phone.library.item(liveUid))
        assertNull(phone.library.item(deadUid))
        val shown = phone.device.library.viewSince(0).items.filter { it.text == "keep privately" }
        assertEquals(1, shown.size)
        val copy = shown.single()
        assertNotEquals(liveUid, copy.id)
        assertNotEquals(deadUid, copy.id)
        assertFalse(copy.inAll)
        assertEquals(listOf(personal), copy.effectiveCategories)
        // Nothing about the split copy or its new uid leaves on LAN or Drive.
        assertFalse(phone.library.snapshot().items.any { it.uid == copy.id })
        phone.sync()
        assertFalse(driveRecords().mapNotNull { it.item }.any { it.uid == copy.id })
    }

    @Test fun allOnlyItemsSyncOverLanButStayOffDriveAndHubByDefault() {
        val a = CloudPhone(1, cloud, root)
        val b = CloudPhone(2, cloud, root)
        val lan = TestDevice(3)
        assertTrue(a.library.allShared())
        assertFalse(a.library.allCloud())

        val beforeRev = a.library.revision
        val clip = a.library.addText(SharedLibrary.ALL_UID, "text", "clipboard copy", "PC")

        // All is never shown as a category.
        assertTrue(a.library.viewSince(0).collections.isEmpty())
        assertTrue(a.library.item(clip)!!.inAll)
        assertTrue(a.library.item(clip)!!.effectiveCategories.isEmpty())

        // LAN carries All-only items with `"in": {"all": true}`.
        val lanPage = a.library.changesFor(lan.id)!!.page
        assertTrue(lanPage.collections.none { it.uid == SharedLibrary.ALL_UID })
        val lanItem = lanPage.items.single { it.uid == clip }
        assertEquals(mapOf(SharedLibrary.ALL_UID to true), lanItem.memberships.mapValues { it.value.v })
        assertEquals("clipboard copy", lanItem.content?.v?.text)
        transfer(a.device, lan)
        assertEquals(listOf("clipboard copy"), lan.allTexts())

        // Hub follows backup (Section 6 default): All backup is off, so All-only item is NOT sent on the hub.
        assertTrue(HubRoutePolicy.FOLLOWS_BACKUP)
        assertTrue(a.engine.hubRecords(beforeRev, a.library.revision).none { it.item?.uid == clip })

        // Drive: All backup is off, so All-only item is NOT written to Drive.
        a.sync()
        assertTrue(driveRecords().none { it.item?.uid == clip })
        b.sync()
        assertTrue(b.device.texts().isEmpty())

        // Removing from All sends `"in": {"all": false}` and `deleted: true` on LAN (only place).
        a.device.time += 1000
        a.library.removeFromAll(clip)
        val lanRemoval = a.library.changesFor(lan.id)!!.page.items.single { it.uid == clip }
        assertEquals(false, lanRemoval.memberships[SharedLibrary.ALL_UID]?.v)
        assertEquals(true, lanRemoval.deleted?.v)
        assertNull(lanRemoval.content)
        transfer(a.device, lan)
        assertTrue(lan.texts().isEmpty())
    }

    @Test fun allSyncOffBehavesLikeAPrivateCollectionAndRestampsWhenTurnedBackOn() {
        val a = TestDevice(1)
        val b = TestDevice(2)
        val work = a.library.createCollection("Work")
        a.library.addText(work, "text", "in work", "Phone")
        transfer(a, b)

        // Turn All sync OFF on a.
        a.time += 1000
        a.library.setAllShared(false)
        assertFalse(a.library.allShared())
        val localAll = a.library.addText(SharedLibrary.ALL_UID, "text", "private all on a", "Phone")
        val workItem = a.library.addText(work, "text", "new in work", "Phone")
        // On b, add an All-only item and a Work item.
        b.time += 2000
        val remoteAll = b.library.addText(SharedLibrary.ALL_UID, "text", "remote all on b", "PC")

        transfer(a, b)
        transfer(b, a)
        // All-only items did NOT cross in either direction; Work item DID sync.
        assertEquals(listOf("in work", "new in work", "remote all on b"), b.texts())
        assertEquals(listOf("in work", "new in work", "private all on a"), a.texts())
        assertNull(b.library.item(localAll))
        assertNull(a.library.item(remoteAll))
        assertNotNull(b.library.item(workItem))

        // Turn All sync back ON on a -> full re-read + restamp brings both together.
        a.time += 5000
        a.library.setAllShared(true)
        assertNull(a.library.cursor(b.id))
        // Simulate full pull from b then push.
        a.library.apply(b.id, wire(b.library.snapshot().copy(cursor = "b.full", full = true)))
        transfer(a, b)
        assertEquals(listOf("in work", "new in work", "private all on a", "remote all on b"), a.texts())
        assertEquals(listOf("in work", "new in work", "private all on a", "remote all on b"), b.texts())
    }

    @Test fun allBackupOnBatchesDriveWritesAtMostOnceEveryFiveMinutesAndHubCarriesAllRecords() {
        val a = CloudPhone(1, cloud, root)
        val b = CloudPhone(2, cloud, root)

        val beforeSwitch = a.library.revision
        a.library.setAllCloud(true)
        assertTrue(a.library.allCloud())
        // All's `cloud` record goes out on hub and Drive, never shown as a user category.
        val hubSwitch = a.engine.hubRecords(beforeSwitch, a.library.revision)
        assertEquals(true, hubSwitch.mapNotNull { it.collection }.single { it.uid == SharedLibrary.ALL_UID }.cloud?.v)
        a.sync()
        assertEquals(true, driveRecords().mapNotNull { it.collection }.single { it.uid == SharedLibrary.ALL_UID }.cloud?.v)
        b.sync()
        assertTrue(b.library.allCloud())
        assertTrue(b.library.viewSince(0).collections.isEmpty())

        // Copy 1 at t0: hub receives it immediately (since all.cloud == true), Drive batches it (5 min).
        val beforeCopy1 = a.library.revision
        val c1 = a.library.addText(SharedLibrary.ALL_UID, "text", "copy 1", "PC")
        assertTrue(a.engine.hubRecords(beforeCopy1, a.library.revision).any { it.item?.uid == c1 })
        val status1 = a.sync()
        assertTrue(driveRecords().none { it.item?.uid == c1 }, "Must not write to Drive on every copy")
        assertEquals(a.device.time + CloudEngine.ALL_BATCH_MS, status1.wakeAt)

        // Copy 2 at t0 + 60s: still batched, 0 item shards written to Drive yet.
        a.device.time += 60_000
        val c2 = a.library.addText(SharedLibrary.ALL_UID, "text", "copy 2", "PC")
        a.sync()
        assertTrue(driveRecords().none { it.item?.uid == c1 || it.item?.uid == c2 })

        // At t0 + 5 min: BOTH copies flush together in one Drive batch.
        a.device.time += CloudEngine.ALL_BATCH_MS - 60_000
        val uploadsBefore = cloud.count("POST", "/upload/")
        a.sync()
        val driveItems = driveRecords().mapNotNull { it.item }.associateBy { it.uid }
        assertEquals("copy 1", driveItems.getValue(c1).content?.v?.text)
        assertEquals("copy 2", driveItems.getValue(c2).content?.v?.text)
        assertTrue(cloud.count("POST", "/upload/") > uploadsBefore)

        // Copy 3 right after the batch: waits another 5 minutes before writing to Drive.
        a.device.time += 10_000
        val c3 = a.library.addText(SharedLibrary.ALL_UID, "text", "copy 3", "PC")
        a.sync()
        assertTrue(driveRecords().none { it.item?.uid == c3 })
        a.device.time += CloudEngine.ALL_BATCH_MS
        a.sync()
        assertEquals("copy 3", driveRecords().mapNotNull { it.item }.single { it.uid == c3 }.content?.v?.text)

        // b syncs from Drive and receives all three All-only items.
        b.sync()
        assertEquals(listOf("copy 1", "copy 2", "copy 3"), b.device.allTexts())
    }

    @Test fun retentionClearsOldAllItemsLocallyWithoutDeletingElsewhereAndIgnoresOldIncoming() {
        val dayMs = 86_400_000L
        val sevenDays = 7 * dayMs
        val phone = TestDevice(1, time = 1_900_000_000_000L)
        val pc = TestDevice(2, time = phone.time)
        // Re-open phone's library with 7-day retention.
        val phoneLib = SharedLibrary(phone.db, phone.files, { phone.time }, retentionMs = { sevenDays })

        val work = pc.library.createCollection("Work")
        // Create 10-day-old items on PC (one All-only, one in Work + All) and a 1-day-old All-only item.
        pc.time = phone.time - 10 * dayMs
        val oldAllOnly = pc.library.addText(SharedLibrary.ALL_UID, "text", "old clip", "PC")
        val oldInWork = pc.library.addText(work, "text", "old work", "PC")
        pc.time = phone.time - dayMs
        val recentAllOnly = pc.library.addText(SharedLibrary.ALL_UID, "text", "recent clip", "PC")

        // Transfer PC -> 7-day phone: oldAllOnly is NOT stored; oldInWork and recentAllOnly ARE stored.
        phoneLib.apply(pc.id, wire(pc.library.snapshot().copy(cursor = "pc.1", full = true)))
        assertNull(phoneLib.item(oldAllOnly))
        assertNotNull(phoneLib.item(oldInWork))
        assertNotNull(phoneLib.item(recentAllOnly))

        // Advance phone clock 8 days so recentAllOnly and oldInWork are both older than 7 days.
        phone.time += 8 * dayMs
        val revBeforePrune = phoneLib.revision
        phoneLib.pruneHistory()

        // No rev bump and no stamped deletes sent to PC!
        assertEquals(revBeforePrune, phoneLib.revision)
        assertNull(phoneLib.item(recentAllOnly), "All-only item removed locally")
        val keptWork = phoneLib.item(oldInWork)!!
        assertFalse(keptWork.inAll, "Hidden from All locally")
        assertEquals(listOf(work), keptWork.effectiveCategories, "Kept in Work")

        // Sync phone -> PC: PC keeps all its older items untouched!
        phoneLib.changesFor(pc.id)?.let { pc.library.apply(phone.id, wire(it.page), remember = false) }
        assertEquals(listOf("old clip", "old work", "recent clip"), pc.allTexts())

        // Removing oldInWork from its last collection on the 7-day phone must NOT stamp deleted
        // and delete it from the PC's All history (where it is still in All).
        phone.time += 1000
        phoneLib.removeFromCollection(oldInWork, work)
        assertNull(phoneLib.item(oldInWork), "Hidden locally on 7-day phone")
        phoneLib.changesFor(pc.id)?.let { pc.library.apply(phone.id, wire(it.page), remember = false) }
        val pcItem = pc.library.item(oldInWork)
        assertNotNull(pcItem, "PC must keep item in All")
        assertTrue(pcItem.inAll)
        assertTrue(pcItem.effectiveCategories.isEmpty())
    }

    @Test fun wideningRetentionUnhidesLocallyHiddenItemsInAll() {
        val dayMs = 86_400_000L
        val phone = TestDevice(1, time = 1_900_000_000_000L)
        var retention = 7 * dayMs
        val phoneLib = SharedLibrary(phone.db, phone.files, { phone.time }, retentionMs = { retention })
        val work = phoneLib.createCollection("Work")
        val item = phoneLib.addText(work, "text", "keep me", "Phone")
        phone.time += 10 * dayMs
        phoneLib.pruneHistory()
        assertFalse(phoneLib.item(item)!!.inAll)

        // Switching retention to Forever (0) brings the still-present item back into All locally.
        retention = 0L
        phoneLib.pruneHistory()
        assertTrue(phoneLib.item(item)!!.inAll)
    }

    // ==================== Section 2: First sign-in combines with stricter `cloud` ====================

    @Test fun sameNameCollectionsJoiningWithDifferentCloudGetOffStampedAtJoinTime() {
        // Case 1: local has cloud=false (older), account/Drive has cloud=true (newer) -> joined gets off, stamped at join time.
        run {
            val local = CloudPhone(1, cloud, root)
            val remote = CloudPhone(2, cloud, root)
            val localIdeas = local.library.createCollection("Ideas")
            local.device.time += 1000
            local.library.setCloud(localIdeas, false)
            local.library.addText(localIdeas, "text", "local private-from-drive", "Phone")

            remote.device.time += 5000
            val remoteIdeas = remote.library.createCollection("ideas")
            remote.library.addText(remoteIdeas, "text", "remote note", "PC")
            remote.sync()

            // First sign-in on local combines with Drive.
            local.device.time += 10_000
            local.sync()
            val joined = local.library.viewSince(0).collections.single { it.name.equals("Ideas", ignoreCase = true) }
            assertFalse(joined.cloud, "Stricter cloud (off) must win")
            assertTrue(driveRecords().none { it.item?.content?.v?.text == "local private-from-drive" }, "Nothing kept out of Drive ends up in Drive")

            // The join-time stamp propagates so remote also sees cloud=false.
            remote.sync()
            val remoteJoined = remote.library.viewSince(0).collections.single()
            assertFalse(remoteJoined.cloud)
            assertEquals(joined.id, remoteJoined.id)
        }

        // Case 2: local has cloud=true (default), incoming has cloud=false (older than local's explicit cloud=true) -> off still wins!
        run {
            val a = TestDevice(10)
            val b = TestDevice(11)
            val aCol = a.library.createCollection("Notes")
            a.time += 5000
            a.library.setCloud(aCol, false)
            a.time += 1000
            a.library.setCloud(aCol, true) // explicit cloud=true at t+6000
            val bCol = b.library.createCollection("Notes")
            b.time += 1000
            b.library.setCloud(bCol, false) // older cloud=false at t+1000
            transfer(b, a)
            transfer(a, b)
            assertFalse(a.library.viewSince(0).collections.single().cloud)
            assertFalse(b.library.viewSince(0).collections.single().cloud)
        }

        // Private collections stay on device and never join by name.
        run {
            val a = TestDevice(12)
            val b = TestDevice(13)
            a.library.createCollection("Secret", private = true)
            b.library.createCollection("Secret", private = false)
            transfer(b, a)
            transfer(a, b)
            assertEquals(2, a.library.viewSince(0).collections.size)
            assertEquals(1, b.library.viewSince(0).collections.size)
        }
    }

    // ==================== Section 3: Portable ZIP archive export & restore ====================

    @Test fun archiveExportsAllCollectionsIncludingPrivateAndLocalFilesAndRestoresCleanly() {
        val source = TestDevice(1)
        val sharedCol = source.library.createCollection("Work", "#1A2B45")
        val privateCol = source.library.createCollection("Private", "#3E1D24", private = true)
        source.library.setCloud(sharedCol, false)
        source.library.setAllCloud(true)

        val workText = source.library.addText(sharedCol, "text", "shared note", "Phone")
        source.library.setTitle(workText, "Important")
        source.library.setFavorite(workText, true)
        source.library.addText(privateCol, "text", "private note", "Phone")
        source.library.addText(SharedLibrary.ALL_UID, "text", "all only note", "PC")

        val pdfBytes = ByteArray(2048) { (it * 7).toByte() }
        val pdfFile = File(root, "report.pdf").apply { writeBytes(pdfBytes) }
        val pdfStaged = Digests.of(pdfFile)
        source.library.addFile(sharedCol, false, "report.pdf", "application/pdf", pdfFile.path, pdfStaged, "Phone")

        val zipBytes = ByteArrayOutputStream().use { out ->
            val summary = LibraryArchive.export(source.db, mapOf(pdfStaged.sha256 to pdfFile), out, source.time)
            assertEquals(2, summary.collections)
            assertEquals(4, summary.items)
            assertEquals(1, summary.files)
            out.toByteArray()
        }

        // Verify ZIP contains manifest.json and files/<sha256>.
        val entries = HashSet<String>()
        ZipInputStream(ByteArrayInputStream(zipBytes)).use { zip ->
            while (true) entries += (zip.nextEntry ?: break).name
        }
        assertTrue(LibraryArchive.MANIFEST_ENTRY in entries)
        assertTrue("${LibraryArchive.FILES_PREFIX}${pdfStaged.sha256}" in entries)

        // Restore onto a second device that previously held unrelated data -> replaces it completely.
        val dest = TestDevice(2)
        dest.library.createCollection("OldStuff")
        val restored = LibraryArchive.restore(
            dest.db, dest.files, dest.id, ByteArrayInputStream(zipBytes), File(root, "tmp"), dest.time,
        )
        assertEquals(2, restored.collections)
        assertEquals(4, restored.items)
        assertEquals(1, restored.files)

        val view = dest.library.viewSince(0)
        assertEquals(listOf("Private", "Work"), view.collections.map { it.name }.sorted())
        assertTrue(view.allShared)
        assertTrue(view.allCloud)
        val restoredWork = view.collections.single { it.name == "Work" }
        val restoredPrivate = view.collections.single { it.name == "Private" }
        assertTrue(restoredWork.shared)
        assertFalse(restoredWork.cloud)
        assertFalse(restoredPrivate.shared)

        val restoredWorkItem = dest.item("shared note")
        assertEquals("Important", restoredWorkItem.custom_title)
        assertTrue(restoredWorkItem.favorite)
        assertTrue(restoredWorkItem.inAll)
        assertEquals(listOf(restoredWork.id), restoredWorkItem.effectiveCategories)

        assertEquals(listOf("all only note", "shared note"), dest.allTexts())
        assertEquals(listOf(restoredPrivate.id), dest.item("private note").effectiveCategories)
        assertFalse(dest.item("private note").inAll)

        val restoredOriginal = dest.library.original(pdfStaged.sha256)
        assertNotNull(restoredOriginal)
        assertContentEquals(pdfBytes, dest.files.contents.getValue(restoredOriginal.path))
    }

    @Test fun archivePreservesLongTextFileAndRefusesNonAndroidOrInvalidFiles() {
        val source = TestDevice(1)
        val work = source.library.createCollection("Work")
        val longText = "line-0123456789\n".repeat(5_000) // ~80 KiB (> 64 KiB inline limit)
        assertTrue(longText.toByteArray().size > LibraryPage.INLINE_BYTES)
        val longUid = source.library.addText(work, "text", longText, "Phone")
        val longOriginal = source.library.originals().single { it.uid == longUid }
        val tempLongFile = File(root, "long.txt").apply { writeBytes(source.files.contents.getValue(longOriginal.path)) }

        val zipBytes = ByteArrayOutputStream().use { out ->
            val summary = LibraryArchive.export(source.db, mapOf(longOriginal.sha256 to tempLongFile), out, source.time)
            assertEquals(1, summary.files)
            out.toByteArray()
        }

        val dest = TestDevice(2)
        LibraryArchive.restore(dest.db, dest.files, dest.id, ByteArrayInputStream(zipBytes), File(root, "tmp2"), dest.time)
        val restoredItem = dest.library.item(longUid)!!
        assertTrue(restoredItem.has_file, "Long text must stay file-backed, not truncated to 4000-char preview")
        assertEquals(longOriginal.sha256, restoredItem.sha256)
        assertEquals(longText.toByteArray().size.toLong(), restoredItem.size)
        val restoredFile = dest.library.original(longOriginal.sha256)
        assertNotNull(restoredFile)
        assertEquals(longText, dest.files.contents.getValue(restoredFile.path).decodeToString())

        // Non-ZIP file is refused without wiping existing data.
        val err1 = kotlin.runCatching {
            LibraryArchive.restore(dest.db, dest.files, dest.id, ByteArrayInputStream("not a zip".toByteArray()), File(root, "tmp3"), dest.time)
        }.exceptionOrNull()
        assertNotNull(err1)
        assertNotNull(dest.library.item(longUid))

        // Backup copy from another platform (iPhone/desktop app tag or format) is refused with a clear message.
        fun makeZipWithManifest(json: String): ByteArray = ByteArrayOutputStream().use { out ->
            java.util.zip.ZipOutputStream(out).use { z ->
                z.putNextEntry(java.util.zip.ZipEntry(LibraryArchive.MANIFEST_ENTRY))
                z.write(json.toByteArray())
                z.closeEntry()
            }
            out.toByteArray()
        }
        val iosManifest = makeZipWithManifest("""{"v":1,"exported_at":1000,"app":"slipstream-ios","collections":[],"items":[]}""")
        val err2 = kotlin.runCatching {
            LibraryArchive.restore(dest.db, dest.files, dest.id, ByteArrayInputStream(iosManifest), File(root, "tmp4"), dest.time)
        }.exceptionOrNull()
        assertNotNull(err2)
        assertTrue(err2.message!!.contains("another kind of device", ignoreCase = true), err2.message)

        val iphoneCopyFormat = makeZipWithManifest("""{"format":"slipstream-copy","v":1,"created":1000,"device":"iPhone","collections":[],"items":[],"private":[],"files":[]}""")
        val err3 = kotlin.runCatching {
            LibraryArchive.restore(dest.db, dest.files, dest.id, ByteArrayInputStream(iphoneCopyFormat), File(root, "tmp5"), dest.time)
        }.exceptionOrNull()
        assertNotNull(err3)
        assertTrue(err3.message!!.contains("another kind of device", ignoreCase = true), err3.message)
        assertNotNull(dest.library.item(longUid), "Failed restore must not touch existing data")
    }

    // ==================== Section 4: Turning backup off (Keep vs Remove from Drive) ====================

    @Test fun turningBackupOffWithRemoveDeletesCollectionAndOnlyItemsFromDriveButKeepsEverythingOnDevices() {
        val a = CloudPhone(1, cloud, root)
        val b = CloudPhone(2, cloud, root)
        val ideas = a.library.createCollection("Ideas")
        val work = a.library.createCollection("Work")
        val onlyIdeas = a.library.addText(ideas, "text", "only ideas", "Phone")
        val mixed = a.library.addText(ideas, "text", "in both", "Phone")
        a.library.addToCollection(mixed, work)
        val pdf = a.add(ideas, "doc.pdf", ByteArray(1024) { 3 })
        a.sync(); a.files()
        b.sync()
        val fromB = b.library.addText(ideas, "text", "from the other phone", "Phone 2")
        b.sync()
        a.sync()
        assertNotNull(cloud.blob(pdf.sha256))
        assertTrue(driveRecords().any { it.item?.uid == fromB })
        assertTrue(driveRecords().any { it.collection?.uid == ideas && it.collection?.name != null })
        assertTrue(driveRecords().any { it.item?.uid == onlyIdeas })

        // Turn backup off for Ideas with "Remove it from Drive".
        a.device.time += 1000
        a.library.setCloud(ideas, false, removeFromDrive = true)
        a.sync()

        // The other device drops what it wrote itself once it hears of the choice.
        b.sync()

        // Drive only keeps the choice itself: no name, onlyIdeas item, or Ideas membership on mixed.
        val afterDrive = driveRecords()
        val left = afterDrive.mapNotNull { it.collection }.filter { it.uid == ideas }
        assertTrue(left.isNotEmpty() && left.all { it.name == null && it.color == null && it.driveRemoved?.v == true && it.cloud?.v == false })
        assertTrue(afterDrive.none { it.item?.uid == fromB }, "The other device's items leave too")
        assertTrue(afterDrive.none { it.item?.uid == onlyIdeas }, "Items only in Ideas removed from Drive state")
        val driveMixed = afterDrive.mapNotNull { it.item }.single { it.uid == mixed }
        assertEquals(setOf(work), driveMixed.memberships.keys)
        // Blob stays for the 30-day unused-file rule.
        assertNotNull(cloud.blob(pdf.sha256))

        // Nothing is deleted on either device!
        b.sync()
        assertEquals(listOf("from the other phone", "in both", "only ideas"), a.device.texts())
        assertEquals(listOf("from the other phone", "in both", "only ideas"), b.device.texts())
        assertEquals(listOf("Ideas", "Work"), a.device.names())
        assertEquals(listOf("Ideas", "Work"), b.device.names())

        // Turning it on again, on the other device, brings everything back to Drive.
        b.device.time += 1000
        b.library.setCloud(ideas, true)
        b.sync(); a.device.time += 1000; a.sync()
        assertTrue(driveRecords().any { it.collection?.uid == ideas && it.collection?.name?.v == "Ideas" })
        assertTrue(driveRecords().any { it.item?.uid == onlyIdeas })
    }

    @Test fun removingACollectionFromDriveReachesAPhoneThatKeepsItPrivate() {
        val a = CloudPhone(1, cloud, root)
        val b = CloudPhone(2, cloud, root)
        val ideas = a.library.createCollection("Ideas")
        val item = a.library.addText(ideas, "text", "idea", "Phone")
        a.sync(); b.sync()
        a.library.setShared(ideas, false)
        a.sync()
        assertTrue(driveRecords().any { it.item?.uid == item })

        b.device.time += 1000
        b.library.setCloud(ideas, false, removeFromDrive = true)
        b.sync()
        a.device.time += 2000
        a.sync()
        b.sync()
        assertTrue(driveRecords().none { it.item?.uid == item })
        assertTrue(driveRecords().none { it.collection?.name != null })
        // It stays private and whole on the phone.
        assertTrue(a.device.db.private(ideas))
        assertEquals(listOf("idea"), a.device.texts())
        assertEquals(listOf("Ideas"), a.device.names())
    }

    @Test fun removingACollectionFromDriveDropsAnItemThatLeftItWhilePrivateOrBackupOff() {
        val a = CloudPhone(1, cloud, root)
        val b = CloudPhone(2, cloud, root)
        val ideas = a.library.createCollection("Ideas")
        val item = a.library.addText(ideas, "text", "moved out while private", "Phone")
        a.sync(); b.sync()
        assertTrue(driveRecords().any { it.item?.uid == item })

        // Phone A makes Ideas private and removes the item from Ideas (keeping it in backup-off All).
        a.library.setShared(ideas, false)
        a.device.time += 1000
        a.library.removeFromCollection(item, ideas)
        a.sync()
        assertTrue(driveRecords().any { it.item?.uid == item })

        // Phone B turns Ideas backup off with "Remove it from Drive".
        b.device.time += 2000
        b.library.setCloud(ideas, false, removeFromDrive = true)
        b.sync()
        a.device.time += 3000
        a.sync()
        b.sync()

        assertTrue(driveRecords().none { it.item?.uid == item }, "Held Drive row from removed collection must be dropped")
        assertEquals(listOf("moved out while private"), a.device.allTexts())
    }

    @Test fun turningAllBackupOffWithRemoveClearsAllFromDriveWhileKeepingLocalAll() {
        val a = CloudPhone(1, cloud, root)
        a.library.setAllCloud(true)
        val clip = a.library.addText(SharedLibrary.ALL_UID, "text", "all clip", "PC")
        a.sync()
        a.device.time += CloudEngine.ALL_BATCH_MS
        a.sync()
        assertTrue(driveRecords().any { it.collection?.uid == SharedLibrary.ALL_UID })
        assertTrue(driveRecords().any { it.item?.uid == clip })

        // Turn All backup off with "Remove it from Drive".
        a.device.time += 1000
        a.library.setAllCloud(false, removeFromDrive = true)
        a.sync()
        val after = driveRecords()
        assertTrue(after.mapNotNull { it.collection }.single { it.uid == SharedLibrary.ALL_UID }.driveRemoved!!.v)
        assertTrue(after.none { it.item?.uid == clip })
        // Local All still has the clip!
        assertEquals(listOf("all clip"), a.device.allTexts())
    }

    @Test fun allOnlyItemsNeverProduceOrEmitAllMatchKeysAndStayDistinct() {
        // Real wire JSON shape emitted by Rust computers for two separate All-only copies of the same text.
        val rustPage = """
            {"v":1,"cursor":"0123456789abcdef.2","full":true,"more":false,"collections":[],"items":[
              {"uid":"11111111111111111111111111111111","content":{"v":{"kind":"text","text":"copied twice"},"t":"019000000001-0000-aaaaaaaaaaaaaaaa"},"title":{"v":null,"t":"019000000001-0000-aaaaaaaaaaaaaaaa"},"favorite":{"v":false,"t":"019000000001-0000-aaaaaaaaaaaaaaaa"},"in":{"all":{"v":true,"t":"019000000001-0000-aaaaaaaaaaaaaaaa"}},"deleted":{"v":false,"t":"019000000001-0000-aaaaaaaaaaaaaaaa"},"origin":"Desktop","created":1717986918401,"meta_t":"019000000001-0000-aaaaaaaaaaaaaaaa"},
              {"uid":"22222222222222222222222222222222","content":{"v":{"kind":"text","text":"copied twice"},"t":"019000000002-0000-bbbbbbbbbbbbbbbb"},"title":{"v":null,"t":"019000000002-0000-bbbbbbbbbbbbbbbb"},"favorite":{"v":false,"t":"019000000002-0000-bbbbbbbbbbbbbbbb"},"in":{"all":{"v":true,"t":"019000000002-0000-bbbbbbbbbbbbbbbb"}},"deleted":{"v":false,"t":"019000000002-0000-bbbbbbbbbbbbbbbb"},"origin":"Laptop","created":1717986918402,"meta_t":"019000000002-0000-bbbbbbbbbbbbbbbb"}
            ]}
        """.trimIndent()
        val phone = TestDevice(1)
        phone.library.apply("pc", LibraryPage.parse(rustPage))

        // Separate copies in All must stay two distinct items (ACCOUNT_AND_ALL.md §5).
        val shown = phone.library.viewSince(0).items.filter { it.inAll }
        assertEquals(2, shown.size, "Separate copies in All must not be joined by content")

        // Starring one or adding another item to All must never emit an `all/...` key (Rust rejects non-32-hex keys).
        phone.time += 1000
        phone.library.setFavorite("11111111111111111111111111111111", true)
        val work = phone.library.createCollection("Work")
        val added = phone.library.addText(work, "text", "re-added to all", "Phone", includeInAll = false)
        phone.time += 1000
        phone.library.addToCollection(added, SharedLibrary.ALL_UID)

        val outgoing = phone.library.snapshot().items
        for (item in outgoing) {
            assertTrue(item.keys.none { it.startsWith("${SharedLibrary.ALL_UID}/") }, "Unexpected all/ key in ${item.keys}")
        }
        val bad = LibraryItem(
            uid = "33333333333333333333333333333333",
            memberships = mapOf(SharedLibrary.ALL_UID to Field(true, "019000000001-0000-aaaaaaaaaaaaaaaa")),
            keys = listOf("all/text:${"a".repeat(64)}"),
        )
        assertFalse(LibraryRules.valid(bad), "all/... keys are rejected by computers")
    }

    @Test fun turningAllSyncOffUpdatesWaitingCountWithoutOtherEditsAndShardWriteDoesNotResetAllBatchDue() {
        val a = CloudPhone(1, cloud, root)
        a.library.setAllCloud(true)
        a.sync()
        val c1 = a.library.addText(SharedLibrary.ALL_UID, "text", "deferred all clip", "PC")
        val statusBefore = a.sync()
        assertEquals(1, statusBefore.waiting)

        // Turning All sync off sets cloud_local.rev = -1 without bumping library.revision;
        // even when no Drive shards need re-merging, sync must refresh cloud_local so waiting drops to 0.
        a.library.setAllShared(false)
        a.device.db.run("DELETE FROM cloud_dirty")
        val statusAfterOff = a.sync()
        assertEquals(0, statusAfterOff.waiting)

        // Turn All sync back on and verify writing an unrelated collection item in the same shard
        // does not falsely reset all_batch_due for a deferred All-only item.
        a.library.setAllShared(true)
        a.sync() // schedules c1 for 5 min from now
        a.device.time += CloudEngine.ALL_BATCH_MS
        a.sync() // flushes c1
        a.device.time += 10_000
        val work = a.library.createCollection("Work")
        val allClip = a.library.addText(SharedLibrary.ALL_UID, "text", "waiting 5 min", "PC")
        val targetBucket = CloudWire.bucket(allClip)
        a.sync()
        val expectedDue = a.device.time + CloudEngine.ALL_BATCH_MS
        assertEquals(expectedDue, a.device.db.first("SELECT all_batch_due FROM cloud_state") { it.text(0)?.toLong() })

        // Find a collection item that lands in the same shard as allClip.
        var sameShardItem: String
        var n = 0
        while (true) {
            val uid = a.library.addText(work, "text", "work-$n", "Phone")
            if (CloudWire.bucket(uid) == targetBucket) {
                sameShardItem = uid
                break
            }
            n++
        }
        a.device.time += 60_000
        a.sync()
        assertTrue(driveRecords().any { it.item?.uid == sameShardItem })
        assertTrue(driveRecords().none { it.item?.uid == allClip })
        assertEquals(
            expectedDue,
            a.device.db.first("SELECT all_batch_due FROM cloud_state") { it.text(0)?.toLong() },
            "Writing a collection item in the same shard must not clear all_batch_due",
        )
    }

    @Test fun videoFileItemsMarkHasThumbForPreviewLoading() {
        val a = TestDevice(1)
        val work = a.library.createCollection("Work")
        val vid = a.library.addFile(work, false, "demo.mp4", "video/mp4", "/tmp/demo.mp4", StagedFile("a".repeat(64), 1024), "Phone")
        val pdf = a.library.addFile(work, false, "doc.pdf", "application/pdf", "/tmp/doc.pdf", StagedFile("b".repeat(64), 1024), "Phone")
        assertTrue(a.library.item(vid)!!.has_thumb)
        assertFalse(a.library.item(pdf)!!.has_thumb)
    }
}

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
        a.library.addText(ideas, "text", "note", "Phone", includeInAll = false)
        val both = a.library.addText(ideas, "text", "both", "Phone", includeInAll = false)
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
        b.library.addText(ideas, "text", "from b", "PC", includeInAll = false)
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

    // ==================== Send rules (R1, R2, R4, R5, R6, R7, R8) ====================

    private fun driveRecords(): List<CloudRecord> = cloud.states().flatMap { cloud.read(it) }

    @Test fun deletingOrProtectingInABackupOffCollectionSendsBareRecordToDriveAndHub() {
        val a = CloudPhone(1, cloud, root)
        val b = CloudPhone(2, cloud, root)
        val lan = TestDevice(3)
        val ideas = a.library.createCollection("Ideas")
        val toDelete = a.library.addText(ideas, "text", "delete secret", "Phone")
        val toProtect = a.library.addText(ideas, "text", "protect secret", "Phone")
        a.sync()
        b.sync()
        transfer(a.device, lan)

        // Turn backup off; existing rows stay in Drive until deleted or protected.
        a.device.time += 1000
        a.library.setCloud(ideas, false)
        val neverBackedUp = a.library.addText(ideas, "text", "never in drive", "Phone")
        a.sync()
        transfer(a.device, lan)

        // Case a: delete while only in backup-off collection.
        a.device.time += 1000
        val beforeDelete = a.library.revision
        a.library.deleteItem(toDelete)
        a.library.deleteItem(neverBackedUp)

        // Network (LAN): backup-off is still shared, so LAN carries the memberships and delete without content.
        val lanPage = a.library.changesFor(lan.id)!!.page
        val lanDelete = lanPage.items.single { it.uid == toDelete }
        assertEquals(true, lanDelete.deleted?.v)
        assertNull(lanDelete.content)
        assertEquals(setOf(ideas, SharedLibrary.ALL_UID), lanDelete.memberships.keys)
        transfer(a.device, lan)

        // Hub: bare record (uid, deleted, no content, no memberships) for the item in Drive; nothing for neverBackedUp.
        val hubDelete = a.engine.hubRecords(beforeDelete, a.library.revision)
        val hubDeletedItem = hubDelete.mapNotNull { it.item }.single()
        assertEquals(toDelete, hubDeletedItem.uid)
        assertEquals(true, hubDeletedItem.deleted?.v)
        assertNull(hubDeletedItem.content)
        assertTrue(hubDeletedItem.memberships.isEmpty())
        assertTrue(hubDeletedItem.keys.isEmpty())

        // Case a (protection): item protected on a computer arrives over LAN while backup is off.
        a.device.time += 1000
        val protectStamp = at(a.device.time, device = "3")
        a.library.apply(
            lan.id,
            LibraryPage(
                cursor = "p1",
                items = listOf(
                    LibraryItem(
                        uid = toProtect,
                        memberships = mapOf(ideas to Field(true, protectStamp)),
                        withdrawn = Field(true, protectStamp),
                    ),
                ),
            ),
            remember = false,
        )

        // Drive: both old plaintext rows are replaced by bare records; neverBackedUp never goes to Drive.
        a.sync()
        val driveItems = driveRecords().mapNotNull { it.item }
        assertEquals(setOf(toDelete, toProtect), driveItems.map { it.uid }.toSet())
        val driveDeleted = driveItems.single { it.uid == toDelete }
        assertEquals(true, driveDeleted.deleted?.v)
        assertNull(driveDeleted.content)
        assertTrue(driveDeleted.memberships.isEmpty())
        val driveProtected = driveItems.single { it.uid == toProtect }
        assertEquals(true, driveProtected.withdrawn?.v)
        assertNull(driveProtected.content)
        assertTrue(driveProtected.memberships.isEmpty())

        // Another device syncing from Drive removes both, and a fresh restore gets neither.
        b.sync()
        assertEquals(emptyList(), b.texts())
        val fresh = CloudPhone(4, cloud, root)
        fresh.sync()
        assertEquals(emptyList(), fresh.texts())

        // Also when an item was only sent over the hub (not synced to Drive yet), deleting it sends a bare record on the hub.
        val c = CloudPhone(5, cloud, root)
        val notes = c.library.createCollection("Notes")
        val hubOnly = c.library.addText(notes, "text", "sent on hub", "Phone")
        assertTrue(c.engine.hubRecords(0, c.library.revision).any { it.item?.uid == hubOnly })
        c.device.time += 1000
        c.library.setCloud(notes, false)
        val beforeHubDel = c.library.revision
        c.library.deleteItem(hubOnly)
        val bareHub = c.engine.hubRecords(beforeHubDel, c.library.revision).mapNotNull { it.item }.single()
        assertEquals(hubOnly, bareHub.uid)
        assertEquals(true, bareHub.deleted?.v)
        assertNull(bareHub.content)
        assertTrue(bareHub.memberships.isEmpty())
    }

    @Test fun deletingInAPrivateCollectionThatWasSharedBeforeSendsBareRecordAndKeepsCollectionInDrive() {
        val a = CloudPhone(1, cloud, root)
        val b = CloudPhone(2, cloud, root)
        val lan = TestDevice(3)
        val ideas = a.library.createCollection("Ideas")
        val kept = a.library.addText(ideas, "text", "kept note", "Phone", includeInAll = false)
        val doomed = a.library.addText(ideas, "text", "doomed note", "Phone", includeInAll = false)
        a.sync()
        b.sync()
        transfer(a.device, lan)

        // R8: making Ideas private keeps its collection record and items in Drive even when another shard publishes.
        a.device.time += 1000
        a.library.setShared(ideas, false)
        a.library.updateCollection(ideas, name = "Private Ideas")
        a.library.createCollection("Work")
        a.sync()
        assertEquals(setOf("Ideas", "Work"), driveRecords().mapNotNull { it.collection?.name?.v }.toSet())
        assertEquals(setOf(kept, doomed), driveRecords().mapNotNull { it.item?.uid }.toSet())
        val afterPrivate = CloudPhone(4, cloud, root)
        afterPrivate.sync()
        assertEquals(listOf("Ideas", "Work"), afterPrivate.device.names())
        assertEquals(listOf("doomed note", "kept note"), afterPrivate.texts())

        // Case b (R1): delete an item while its collection is private.
        a.device.time += 1000
        val beforeDelete = a.library.revision
        a.library.deleteItem(doomed)

        // Network (LAN): private collection sends nothing while private.
        val lanChanges = a.library.changesFor(lan.id)
        assertTrue(lanChanges == null || lanChanges.page.items.none { it.uid == doomed })

        // Hub: sends a bare delete record (no content, no memberships, no private collection record).
        val hub = a.engine.hubRecords(beforeDelete, a.library.revision)
        assertTrue(hub.none { it.collection?.uid == ideas })
        val hubItem = hub.mapNotNull { it.item }.single()
        assertEquals(doomed, hubItem.uid)
        assertEquals(true, hubItem.deleted?.v)
        assertNull(hubItem.content)
        assertTrue(hubItem.memberships.isEmpty())

        // Drive: replaces doomed with a bare delete record while keeping Ideas and kept intact.
        a.sync()
        assertEquals(setOf("Ideas", "Work"), driveRecords().mapNotNull { it.collection?.name?.v }.toSet())
        val driveDoomed = driveRecords().mapNotNull { it.item }.single { it.uid == doomed }
        assertEquals(true, driveDoomed.deleted?.v)
        assertNull(driveDoomed.content)
        assertTrue(driveDoomed.memberships.isEmpty())
        assertEquals("kept note", driveRecords().mapNotNull { it.item }.single { it.uid == kept }.content?.v?.text)

        b.sync()
        assertEquals(listOf("kept note"), b.texts())
        val fresh = CloudPhone(5, cloud, root)
        fresh.sync()
        assertEquals(listOf("Ideas", "Work"), fresh.device.names())
        assertEquals(listOf("kept note"), fresh.texts())
    }

    @Test fun movingOutOfTheLastAllowedCollectionSendsOnlyMembershipRemovalWithoutContent() {
        val a = CloudPhone(1, cloud, root)
        val b = CloudPhone(2, cloud, root)
        val lan = TestDevice(3)
        val backupOn = a.library.createCollection("CloudOn")
        val backupOff = a.library.createCollection("CloudOff")
        a.library.setCloud(backupOff, false)
        val priv = a.library.createCollection("Private", private = true)
        val toOff = a.library.addText(backupOn, "text", "going cloud off", "Phone", includeInAll = false)
        val toPriv = a.library.addText(backupOn, "text", "going private", "Phone", includeInAll = false)
        a.sync()
        b.sync()
        transfer(a.device, lan)

        // Case c: move from backup-on A into backup-off B, and from A into private P.
        a.device.time += 1000
        val beforeMove = a.library.revision
        a.library.moveItem(toOff, backupOff)
        a.library.moveItem(toPriv, priv)

        // Network (LAN): toOff goes with {A: false, B: true} + content; toPriv goes with ONLY {A: false} and no content.
        val lanPage = a.library.changesFor(lan.id)!!.page
        val lanOff = lanPage.items.single { it.uid == toOff }
        assertEquals(mapOf(backupOn to false, backupOff to true), lanOff.memberships.mapValues { it.value.v })
        assertEquals("going cloud off", lanOff.content?.v?.text)
        val lanPriv = lanPage.items.single { it.uid == toPriv }
        assertEquals(mapOf(backupOn to false), lanPriv.memberships.mapValues { it.value.v })
        assertNull(lanPriv.content)
        assertNull(lanPriv.title)
        assertNull(lanPriv.favorite)
        transfer(a.device, lan)
        // What left the last collection the others know of stays in All there.
        assertEquals(listOf("going cloud off", "going private"), lan.texts())
        assertTrue(lan.item("going private").let { it.inAll && it.effectiveCategories.isEmpty() })

        // Hub: BOTH moves send only {A: false} with no content and no B/P membership.
        val hubItems = a.engine.hubRecords(beforeMove, a.library.revision).mapNotNull { it.item }.associateBy { it.uid }
        for (uid in listOf(toOff, toPriv)) {
            val record = hubItems.getValue(uid)
            assertEquals(mapOf(backupOn to false), record.memberships.mapValues { it.value.v })
            assertNull(record.content)
            assertNull(record.title)
            assertNull(record.favorite)
        }

        // Drive: BOTH old plaintext rows are replaced by {A: false} with no content.
        a.sync()
        val driveItems = driveRecords().mapNotNull { it.item }.associateBy { it.uid }
        for (uid in listOf(toOff, toPriv)) {
            val record = driveItems.getValue(uid)
            assertEquals(mapOf(backupOn to false), record.memberships.mapValues { it.value.v })
            assertNull(record.content)
            assertNull(record.title)
            assertNull(record.favorite)
        }

        // Another device syncing from Drive removes both from CloudOn and keeps them in All, and a fresh device shows neither.
        b.sync()
        assertEquals(listOf("going cloud off", "going private"), b.texts())
        assertTrue(b.library.viewSince(0).items.all { it.inAll && it.effectiveCategories.isEmpty() })
        val fresh = CloudPhone(4, cloud, root)
        fresh.sync()
        assertEquals(emptyList(), fresh.texts())
    }

    @Test fun mixedItemDropsBackupOffMembershipOnRepublishAndIgnoresWithheldInCoverage() {
        val a = CloudPhone(1, cloud, root)
        val b = CloudPhone(2, cloud, root)
        val lan = TestDevice(3)
        val work = a.library.createCollection("Work")
        val ideas = a.library.createCollection("Ideas")
        val mixed = a.library.addText(work, "text", "mixed clip", "Phone")
        a.library.addToCollection(mixed, ideas)
        a.sync()
        b.sync()
        transfer(a.device, lan)
        assertEquals(setOf(work, ideas), driveRecords().mapNotNull { it.item }.single { it.uid == mixed }.memberships.keys)

        // Turn backup off on Ideas on b first (while a's old {Work, Ideas} shard is still in Drive).
        b.device.time += 1000
        b.library.setCloud(ideas, false)
        // R7: b ignores the withheld Ideas membership when checking Drive coverage, so b does NOT relay mixed.
        b.sync()
        b.device.time += CloudEngine.RELAY_MS + 1
        b.sync()
        assertTrue(cloud.states(b.writer).none { StateKey.parse(it.key)!!.bucket != CloudWire.COLLECTIONS })
        assertEquals(0, b.engine.status().waiting)

        // Now a learns Ideas is cloud-off and syncs: a republishes mixed dropping Ideas from Drive.
        a.sync()
        val driveMixed = driveRecords().mapNotNull { it.item }.single { it.uid == mixed }
        assertEquals(setOf(work), driveMixed.memberships.keys)
        assertEquals("mixed clip", driveMixed.content?.v?.text)

        // Hub carries only Work; LAN still carries both Work and Ideas.
        a.device.time += 1000
        val beforeEdit = a.library.revision
        a.library.setTitle(mixed, "Retitled")
        val hubMixed = a.engine.hubRecords(beforeEdit, a.library.revision).mapNotNull { it.item }.single { it.uid == mixed }
        assertEquals(setOf(work), hubMixed.memberships.keys)
        val lanMixed = a.library.changesFor(lan.id)!!.page.items.single { it.uid == mixed }
        assertEquals(setOf(work, ideas, SharedLibrary.ALL_UID), lanMixed.memberships.keys)

        val fresh = CloudPhone(4, cloud, root)
        fresh.sync()
        assertEquals(listOf(fresh.collection("Work").id), fresh.item("mixed clip").effectiveCategories)
    }

    @Test fun incomingEditsAndDeletesToAPrivateOnlyItemAreIgnored() {
        val a = CloudPhone(1, cloud, root)
        val b = CloudPhone(2, cloud, root)
        val ideas = a.library.createCollection("Ideas")
        val work = a.library.createCollection("Work")
        val privOnly = a.library.addText(ideas, "text", "private note", "Phone", includeInAll = false)
        val sharedToo = a.library.addText(ideas, "text", "shared note", "Phone", includeInAll = false)
        a.library.addToCollection(sharedToo, work)
        a.sync()
        b.sync()
        transfer(a.device, b.device)

        a.device.time += 1000
        a.library.setShared(ideas, false)

        // b edits and deletes privOnly, and edits sharedToo.
        b.device.time += 2000
        b.library.setTitle(b.item("private note").id, "PC title")
        b.library.setText(b.item("private note").id, "PC text")
        b.library.setTitle(b.item("shared note").id, "Shared title")
        transfer(b.device, a.device)
        assertEquals("private note", a.item("private note").text)
        assertNull(a.item("private note").custom_title)
        assertEquals("Shared title", a.item("shared note").custom_title)

        // Incoming LAN delete and bare Drive/hub delete are also ignored for a private-only item.
        b.device.time += 1000
        b.library.deleteItem(privOnly)
        transfer(b.device, a.device)
        b.sync()
        a.sync()
        a.engine.hubReceive(HubWire.Note("records", items = listOf(LibraryItem(uid = privOnly, deleted = Field(true, at(b.device.time + 5000))))))
        assertEquals("private note", a.item("private note").text)
        assertEquals(listOf("private note", "shared note"), a.texts())
    }

    @Test fun privateCollectionEditedThenSharedAgainRereadsRestampsAndSendsRecordedChanges() {
        // LAN route: LibrarySync with a peer whose cursor was already advanced.
        val phone = TestDevice(1)
        val pc = TestDevice(2)
        val remote = object : LibraryRemote {
            override val id = pc.id
            override fun pull(cursor: String?): LibraryPage {
                if (cursor == null) {
                    val rev = pc.library.revision
                    pc.library.acknowledge(phone.id, rev)
                    return wire(pc.library.snapshot().copy(cursor = "pc.$rev", full = true))
                }
                val known = cursor.substringAfter('.').toLong()
                pc.library.acknowledge(phone.id, known)
                val batch = pc.library.changesFor(phone.id)
                return wire((batch?.page ?: LibraryPage(cursor = "pc.$known")).copy(
                    cursor = "pc.${batch?.upTo ?: known}", full = false, more = batch?.more ?: false,
                ))
            }
            override fun push(page: LibraryPage): List<String> {
                pc.library.apply(phone.id, wire(page), remember = false)
                return emptyList()
            }
            override fun has(original: LocalOriginal) = false
            override fun upload(original: LocalOriginal, shouldStop: () -> Boolean) = false
            override fun text(item: ShelfItem, maxBytes: Int): String? = null
        }
        val sync = LibrarySync(phone.library)
        val ideas = phone.library.createCollection("Ideas")
        val keep = phone.library.addText(ideas, "text", "keep", "Phone", includeInAll = false)
        val removeMe = phone.library.addText(ideas, "text", "remove me", "Phone", includeInAll = false)
        val deleteMe = phone.library.addText(ideas, "text", "delete me", "Phone", includeInAll = false)
        sync.sync(remote, pull = true)
        assertNotNull(phone.library.cursor(pc.id))

        // Make Ideas private on phone; edit on both sides and sync while private.
        phone.time += 1000
        phone.library.setShared(ideas, false)
        phone.library.updateCollection(ideas, name = "Phone name")
        phone.library.addText(ideas, "text", "from phone", "Phone", includeInAll = false)
        phone.library.removeFromCollection(removeMe, ideas)
        phone.library.deleteItem(deleteMe)
        pc.time += 2000
        pc.library.updateCollection(ideas, name = "PC name")
        pc.library.setCloud(ideas, false)
        pc.library.addText(ideas, "text", "from pc", "PC", includeInAll = false)
        // Sync while private advances phone's sent_rev past private edits and phone's pull cursor past pc's edits.
        sync.sync(remote, pull = true)
        assertEquals(listOf("Phone name"), phone.names())
        assertEquals(listOf("from phone", "keep"), phone.texts())
        assertEquals(listOf("PC name"), pc.names())
        assertEquals(listOf("delete me", "from pc", "keep", "remove me"), pc.texts())

        // Share again: resets LAN cursor, restamps name/color/order and live memberships (never cloud), marks removals/deletes.
        phone.time += 5000
        phone.library.setShared(ideas, true)
        assertNull(phone.library.cursor(pc.id))
        // The backup switch arrived while private, with the stamp it was set with.
        assertEquals(pc.library.snapshot().collections.single { it.uid == ideas }.cloud, phone.library.snapshot().collections.single { it.uid == ideas }.cloud, "Never restamp cloud")

        // Even with pull = false (standing link after local edit), the cleared cursor forces a full pull before push.
        sync.sync(remote, pull = false)
        assertEquals(listOf("Phone name"), phone.names())
        assertEquals(listOf("Phone name"), pc.names())
        assertFalse(phone.collection("Phone name").cloud)
        assertFalse(pc.collection("Phone name").cloud)
        assertEquals(listOf("from pc", "from phone", "keep"), phone.texts())
        assertEquals(listOf("from pc", "from phone", "keep"), pc.texts())
        assertNotNull(phone.library.item(keep))

        // Drive route (no LAN): re-merges cached Drive shards on re-share, recovers items added elsewhere, sends recorded changes.
        val driveA = CloudPhone(3, cloud, root)
        val driveB = CloudPhone(4, cloud, root)
        val list = driveA.library.createCollection("Shared")
        driveA.library.addText(list, "text", "stay", "Phone", includeInAll = false)
        val drop = driveA.library.addText(list, "text", "drop", "Phone", includeInAll = false)
        val erase = driveA.library.addText(list, "text", "erase", "Phone", includeInAll = false)
        driveA.sync()
        driveB.sync()

        driveA.device.time += 1000
        driveA.library.setShared(list, false)
        driveA.library.updateCollection(list, name = "Local title")
        driveA.library.addText(list, "text", "added locally", "Phone")
        driveA.library.removeFromCollection(drop, list)
        driveA.library.deleteItem(erase)

        driveB.device.time += 2000
        driveB.library.updateCollection(list, name = "Remote title")
        driveB.library.addText(list, "text", "added remotely", "Phone")
        driveB.sync()
        // driveA reads driveB's shards while list is private, caching them and ignoring the private collection's rows.
        driveA.sync()
        assertEquals(listOf("Local title"), driveA.device.names())
        assertEquals(listOf("added locally", "stay"), driveA.texts())

        // Share again on driveA: re-merges cached Drive shards (recovering "added remotely"), restamps, publishes changes.
        driveA.device.time += 5000
        val beforeReshare = driveA.library.revision
        driveA.library.setShared(list, true)
        val hubReshare = driveA.engine.hubRecords(beforeReshare, driveA.library.revision)
        assertEquals("Local title", hubReshare.mapNotNull { it.collection }.single { it.uid == list }.name?.v)
        assertTrue(hubReshare.mapNotNull { it.item }.any { it.uid == drop && it.memberships[list]?.v == false })
        assertTrue(hubReshare.mapNotNull { it.item }.any { it.uid == erase && it.deleted?.v == true })

        driveA.sync()
        assertEquals(listOf("Local title"), driveA.device.names())
        assertEquals(listOf("added locally", "added remotely", "stay"), driveA.texts())
        driveB.sync()
        assertEquals(listOf("Local title"), driveB.device.names())
        assertEquals(listOf("added locally", "added remotely", "stay"), driveB.texts())
    }
}

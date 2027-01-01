package dev.cloudwind.core

import dev.cloudwind.core.CloudException.Reason
import java.io.File
import java.io.IOException
import kotlin.io.path.createTempDirectory
import kotlin.random.Random
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNotEquals
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

class CloudEngineTest {
    private val root = createTempDirectory("cloud").toFile()
    private val cloud = FakeDrive(File(root, "drive").apply { mkdirs() })
    @AfterTest fun clear() { root.deleteRecursively() }

    private fun phone(number: Int) = CloudPhone(number, cloud, root)
    private fun CloudPhone.names() = library.viewSince(0).collections.map { it.name }.sorted()
    private fun CloudPhone.texts() = library.viewSince(0).items.mapNotNull { it.text }.sorted()
    private fun CloudPhone.item(text: String) = library.viewSince(0).items.single { it.text == text }
    private fun CloudPhone.collection(name: String) = library.viewSince(0).collections.single { it.name == name }.id
    /** Everything backed up to the cloud, except hints which may differ between devices that agree. */
    private fun CloudPhone.state() = library.snapshot(cloud = true).run {
        collections.associate { it.uid to it.copy(keys = emptyList(), sources = emptyMap()) } to items.associate { it.uid to it.copy(keys = emptyList()) }
    }
    private fun reason(block: () -> Unit) = assertFailsWith<CloudException> { block() }.reason

    // ==================== Sharing through the cloud ====================

    @Test fun aNewPhoneGetsWhatThreeOthersHaveLeft() {
        val phones = (1..3).map(::phone)
        for ((i, one) in phones.withIndex()) {
            val collection = one.library.createCollection("List $i")
            repeat(40) { one.library.addText(collection, "text", "text $i $it", "Phone") }
            one.sync()
        }
        assertEquals(3, cloud.states().map { StateKey.parse(it.key)!!.writer }.distinct().size)
        val fresh = phone(4)
        val status = fresh.sync()
        assertEquals(listOf("List 0", "List 1", "List 2"), fresh.names())
        assertEquals(120, fresh.texts().size)
        assertEquals(0, status.waiting)
        // Reading is not contributing, so it leaves nothing there itself.
        assertTrue(cloud.states(fresh.writer).isEmpty())
        for (one in phones) one.sync()
        assertEquals(fresh.state(), phones[0].state())
        assertEquals(fresh.state(), phones[2].state())
    }

    @Test fun editsMovesAndDeletesMerge() {
        val a = phone(1)
        val b = phone(2)
        val ideas = a.library.createCollection("Ideas")
        a.library.createCollection("Work")
        for (text in listOf("one", "two", "three")) a.library.addText(ideas, "text", text, "Phone")
        a.sync()
        b.sync()
        a.device.time += 1000
        b.device.time += 2000
        a.library.setTitle(a.item("one").id, "From a")
        b.library.setFavorite(b.item("one").id, true)
        b.library.moveItem(b.item("two").id, b.collection("Work"))
        a.library.setTitle(a.item("two").id, "Earlier")
        a.library.deleteItem(a.item("three").id)
        b.library.updateCollection(b.collection("Ideas"), name = "Thoughts")
        a.sync(); b.sync(); a.sync(); b.sync()
        assertEquals(a.state(), b.state())
        assertEquals(listOf("Thoughts", "Work"), a.names())
        assertEquals(listOf("one", "two"), b.texts())
        a.item("one").run { assertEquals("From a", custom_title); assertTrue(favorite) }
        assertEquals(listOf(b.collection("Work")), a.item("two").effectiveCategories)
        val before = cloud.requests.size
        a.sync(); b.sync(); a.sync()
        // Nothing left to say: one look each.
        assertEquals(3, cloud.requests.size - before)
    }

    @Test fun laterEditBringsADeletedItemBack() {
        val a = phone(1)
        val b = phone(2)
        a.library.addText(a.library.createCollection("Ideas"), "text", "kept", "Phone")
        a.sync(); b.sync()
        a.device.time += 1000
        a.library.deleteItem(a.item("kept").id)
        b.device.time += 5000
        b.library.setText(b.item("kept").id, "kept and edited")
        a.sync(); b.sync(); a.sync()
        assertEquals(listOf("kept and edited"), a.texts())
        assertEquals(a.state(), b.state())
    }

    @Test fun theLanAndTheCloudConvergeWithoutEcho() {
        val a = phone(1)
        val b = phone(2)
        a.library.addText(a.library.createCollection("Ideas"), "text", "first", "Phone")
        transfer(a.device, b.device)
        a.sync()
        b.sync()
        assertTrue(cloud.states(b.writer).isEmpty(), "The other device had already published it")
        b.device.time += 1000
        b.library.setTitle(b.item("first").id, "Better")
        transfer(b.device, a.device)
        b.sync()
        a.sync()
        transfer(a.device, b.device)
        assertEquals(a.state(), b.state())
        val uploads = cloud.count("POST", "/upload/")
        val revisions = a.library.revision to b.library.revision
        repeat(3) { a.sync(); b.sync(); transfer(a.device, b.device); transfer(b.device, a.device) }
        assertEquals(uploads, cloud.count("POST", "/upload/"))
        assertEquals(revisions, a.library.revision to b.library.revision)
    }

    @Test fun aChangeOfAnotherDeviceIsPassedOnOnlyWhenItDoesNotComeByItself() {
        val a = phone(1)
        val b = phone(2)
        a.library.addText(a.library.createCollection("Ideas"), "text", "only on the network", "Phone")
        transfer(a.device, b.device)
        val status = b.sync()
        assertEquals(2, status.waiting)
        assertEquals(b.device.time + CloudEngine.RELAY_MS, status.wakeAt)
        assertTrue(cloud.states().isEmpty())
        b.device.time += CloudEngine.RELAY_MS - 1
        b.sync()
        assertTrue(cloud.states().isEmpty())
        b.device.time += 1
        assertEquals(0, b.sync().waiting)
        assertEquals(2, cloud.states(b.writer).size)
        a.sync()
        val c = phone(3)
        c.sync()
        assertEquals(a.state(), c.state())
    }

    @Test fun whatWasPublishedOnceStaysCurrent() {
        val a = phone(1)
        val b = phone(2)
        a.library.addText(a.library.createCollection("Ideas"), "text", "first", "Phone")
        a.sync(); b.sync()
        b.device.time += 1000
        b.library.setText(b.item("first").id, "second")
        b.sync()
        a.sync()
        assertTrue(cloud.states(a.writer).flatMap { cloud.records(it) }.all { it.content!!.v.text == "second" })
        // The old text has left the cloud.
        assertEquals(3, cloud.states().size)
    }

    @Test fun collectionsWithTheSameNameBecomeOneUnlessTheCloudTellsThemApart() {
        val a = phone(1)
        val b = phone(2)
        a.library.addText(a.library.createCollection("Ideas"), "text", "from a", "Phone")
        b.library.addText(b.library.createCollection("ideas"), "text", "from b", "Phone")
        a.sync(); b.sync(); a.sync(); b.sync()
        assertEquals(1, a.names().size)
        assertEquals(listOf("from a", "from b"), a.texts())
        assertEquals(a.state(), b.state())
        val fresh = phone(3)
        fresh.sync()
        assertEquals(a.state(), fresh.state())

        // Two in the cloud with one name: a rename may still be on its way.
        a.device.time += 1000
        val second = a.library.createCollection("Second")
        a.sync(); b.sync()
        a.device.time += 1000
        a.library.updateCollection(second, name = "Ideas")
        a.sync(); b.sync()
        assertEquals(2, b.names().size)
        assertEquals(a.state(), b.state())
    }

    @Test fun recordsThatOthersJoinedAreOneAlsoAcrossShards() {
        val a = phone(1)
        val b = phone(2)
        val collection = a.library.createCollection("Ideas")
        a.sync(); b.sync()
        repeat(20) {
            a.library.addText(collection, "text", "same $it", "Phone")
            b.library.addText(b.collection("Ideas"), "text", "same $it", "Phone")
        }
        a.sync(); b.sync()
        // On the network the same content in the same collection is one item.
        transfer(a.device, b.device); transfer(b.device, a.device); transfer(a.device, b.device)
        a.sync(); b.sync(); a.sync(); b.sync()
        assertEquals(20, a.texts().size)
        assertEquals(a.state(), b.state())
        val fresh = phone(3)
        fresh.sync()
        assertEquals(a.state(), fresh.state())
        assertEquals(0, fresh.sync().waiting)
    }

    @Test fun manyDevicesConvergeWhateverTheOrder() {
        val random = Random(7)
        val phones = (1..3).map(::phone)
        phones[0].library.createCollection("Zero")
        repeat(60) { step ->
            val one = phones[random.nextInt(3)]
            one.device.time += random.nextLong(1, 5000)
            val view = one.library.viewSince(0)
            val collection = view.collections.randomOrNull(random)?.id
            val item = view.items.randomOrNull(random)?.id
            when (random.nextInt(9)) {
                0 -> one.library.createCollection("Collection ${random.nextInt(4)}")
                1, 2, 3 -> collection?.let { one.library.addText(it, "text", "text ${random.nextInt(12)}", "Phone") }
                4 -> item?.let { one.library.setTitle(it, "title $step") }
                5 -> if (item != null && collection != null) one.library.moveItem(item, collection)
                6 -> item?.let { one.library.deleteItem(it) }
                7 -> collection?.let { one.library.updateCollection(it, name = "Renamed $step") }
                8 -> phones.random(random).let { other -> if (other !== one) transfer(one.device, other.device) }
            }
            if (random.nextInt(4) == 0) one.restart()
            if (random.nextInt(3) == 0) one.sync()
        }
        repeat(3) { for (one in phones) { one.device.time += CloudEngine.RELAY_MS; one.sync() } }
        val fresh = phone(4).also { it.sync() }
        for (one in phones) assertEquals(fresh.state(), one.state())
        assertEquals(phones[0].texts(), fresh.texts())
    }

    // ==================== What must not go up, or must not be believed ====================

    @Test fun onlyTheFactThatAnItemIsProtectedGoesUp() {
        val a = phone(1)
        val collection = a.library.createCollection("Ideas")
        val item = a.library.addText(collection, "text", "my secret", "Phone")
        val plain = a.library.addText(collection, "text", "plain", "Phone")
        val later = Stamps.format(ClockState(a.device.time + 10), "9".repeat(16))
        a.library.apply("pc", LibraryPage(items = listOf(LibraryItem(item, withdrawn = Field(true, later)))), remember = false)
        a.device.time += CloudEngine.RELAY_MS
        a.sync(); a.device.time += CloudEngine.RELAY_MS; a.sync()
        val records = cloud.states().filter { "items" in it.key }.flatMap { cloud.records(it) }.associateBy { it.uid }
        assertEquals("plain", records.getValue(plain).content!!.v.text)
        records.getValue(item).run {
            assertEquals(true, withdrawn?.v)
            assertNull(content); assertNull(title); assertNull(origin); assertTrue(keys.isEmpty())
        }
        assertTrue(cloud.objects.values.none { "my secret" in cloud.runCatching { read(it).toString() + read(it).map(CloudRecord::encode) }.getOrDefault("") })
    }

    @Test fun unreadableAndNewerFilesAreReportedAndLeftAlone() {
        val a = phone(1)
        a.library.addText(a.library.createCollection("Ideas"), "text", "mine", "Phone")
        a.sync()
        val other = StateKey("e".repeat(32), CloudWire.COLLECTIONS)
        val damaged = cloud.seed(other.path, "damaged".toByteArray())
        val b = phone(2)
        assertTrue(b.sync().unreadable)
        assertEquals(listOf("mine"), b.texts())
        repeat(2) { a.device.time += 1000; a.library.createCollection("More $it"); assertTrue(a.sync().unreadable) }
        assertTrue(damaged.id in cloud.objects)
        // It does not keep the readable ones from being read again and again.
        val downloads = cloud.count("GET", damaged.id)
        b.sync()
        assertEquals(downloads, cloud.count("GET", damaged.id))
    }

    @Test fun aFolderThatACopyOfThisPhoneWritesToIsLeftToTheCopy() {
        val a = phone(1)
        a.library.addText(a.library.createCollection("Ideas"), "text", "mine", "Phone")
        a.sync()
        val before = a.writer
        val foreign = StateKey(before, CloudWire.COLLECTIONS)
        val file = File(root, "foreign")
        val name = "f".repeat(32)
        CloudWire.write(file, foreign, "d".repeat(64), sequenceOf(CloudRecord(LibraryCollection(name, Field("Copy", at(5))))))
        cloud.seed(foreign.path, file.readBytes())
        a.device.time += 1000
        a.library.createCollection("Later")
        a.sync()
        assertNotEquals(before, a.writer)
        assertEquals(3, cloud.states(before).size, "Nothing there was deleted")
        assertEquals(listOf("Copy", "Ideas", "Later"), a.names())
        assertEquals(listOf("Later"), cloud.states(a.writer).flatMap { cloud.read(it) }.mapNotNull { it.collection?.name?.v })
    }

    // ==================== Delays and interruptions ====================

    @Test fun aListingThatLagsNeitherHidesNorRepeatsAnything() {
        val a = phone(1)
        a.library.addText(a.library.createCollection("Ideas"), "text", "one", "Phone")
        a.sync()
        cloud.lagging = true
        a.restart()
        a.device.db.run("UPDATE cloud_state SET token = NULL")
        val uploads = cloud.count("POST", "/upload/")
        a.sync()
        assertEquals(uploads, cloud.count("POST", "/upload/"), "Its own files are confirmed by their ids")
        val b = phone(2)
        b.sync()
        assertTrue(b.names().isEmpty())
        cloud.lagging = false
        b.sync()
        assertEquals(listOf("one"), b.texts())
    }

    @Test fun aFileReplacedDuringTheVisitIsLookedForAgain() {
        val a = phone(1)
        val b = phone(2)
        a.library.addText(a.library.createCollection("Ideas"), "text", "one", "Phone")
        a.sync()
        var once = true
        cloud.fault = { method, path, query, _ ->
            if (once && method == "GET" && query["alt"] == "media") {
                once = false
                a.device.time += 1000
                a.library.updateCollection(a.collection("Ideas"), name = "Renamed")
                a.library.setText(a.item("one").id, "two")
                a.sync()
                if (path.substringAfterLast('/') in cloud.objects) null else FakeDrive.Reply(404)
            } else null
        }
        b.sync()
        b.sync()
        assertEquals(listOf("Renamed"), b.names())
        assertEquals(listOf("two"), b.texts())
    }

    @Test fun everyStepCanBeTheLastBeforeTheAppIsStopped() {
        // Counts the requests of a complete run, then stops after each one of them.
        var steps = 1
        var stopAfter = 0
        while (stopAfter < steps) {
            val space = File(root, "run-$stopAfter").apply { mkdirs() }
            val drive = FakeDrive(File(space, "drive").apply { mkdirs() })
            val a = CloudPhone(1, drive, space)
            val collection = a.library.createCollection("Ideas")
            a.library.addText(collection, "text", "one", "Phone")
            a.sync()
            a.device.time += 1000
            a.library.setText(a.item("one").id, "two")
            a.library.updateCollection(collection, name = "Better")
            drive.requests.clear()
            var left = if (stopAfter == 0) Int.MAX_VALUE else stopAfter
            drive.after = { _, _, _ -> if (--left == 0) throw IOException("stopped") }
            if (stopAfter == 0) {
                a.sync()
                steps = drive.requests.size + 1
            } else assertFailsWith<IOException> { a.sync() }
            drive.after = { _, _, _ -> }
            a.restart()
            a.sync()
            a.sync()
            assertEquals(2, drive.states().size, "after $stopAfter: ${drive.states().map { it.key }}")
            assertEquals(2, drive.states(a.writer).size)
            val b = CloudPhone(2, drive, space)
            b.sync()
            assertEquals(listOf("two"), b.texts())
            assertEquals(a.state(), b.state())
            stopAfter++
        }
        assertTrue(steps > 6, "$steps")
    }

    @Test fun theUploadIsIdenticalAfterARestartAndItsNameIsKnownBefore() {
        val a = phone(1)
        a.library.createCollection("Ideas")
        cloud.fault = { method, path, _, _ -> if (method == "POST" && path.startsWith("/upload/")) throw IOException("offline") else null }
        assertFailsWith<IOException> { a.sync() }
        val planned = a.device.db.query("SELECT key, sha256 FROM cloud_writes WHERE phase = 0") { it.string(0) to it.string(1) }.single()
        cloud.fault = { _, _, _, _ -> null }
        a.restart()
        a.sync()
        assertEquals(planned, cloud.states().single().let { it.key to it.sha256 })
    }

    @Test fun signingOutEndsWhatIsUnderWay() {
        val a = phone(1)
        a.library.createCollection("Ideas")
        cloud.fault = { method, path, _, _ -> if (method == "POST" && path.startsWith("/upload/")) a.drive.close(); null }
        assertEquals(Reason.STOPPED, reason { a.sync() })
        val requests = cloud.requests.size
        assertEquals(Reason.STOPPED, reason { a.sync() })
        assertEquals(requests, cloud.requests.size)
        assertEquals(1, a.device.db.query("SELECT 1 FROM cloud_writes WHERE phase = 0") { 1 }.size)
    }

    @Test fun anotherAccountStartsAnew() {
        val a = phone(1)
        a.library.createCollection("Ideas")
        a.sync()
        val before = a.writer
        a.engine.open("account")
        assertEquals(before, a.writer)
        a.engine.open("another")
        assertNotEquals(before, a.writer)
        assertEquals(0L, a.device.db.query("SELECT count(*) FROM cloud_objects") { it.long(0) }.single())
        assertEquals(listOf("Ideas"), a.names())
    }

    @Test fun anExpiredCheckpointMeansACompleteListing() {
        val a = phone(1)
        val b = phone(2)
        a.library.createCollection("Ideas")
        a.sync(); b.sync()
        a.device.time += 1000
        a.library.createCollection("More")
        a.sync()
        var expired = true
        cloud.fault = { _, path, _, _ -> if (expired && path == "/drive/v3/changes") { expired = false; FakeDrive.Reply(410) } else null }
        b.sync()
        assertEquals(listOf("Ideas", "More"), b.names())
    }

    @Test fun aRefusalSaysWhyAndABusyDriveIsToldApart() {
        val a = phone(1)
        a.library.createCollection("Ideas")
        fun failure(code: Int, body: String) = run {
            cloud.fault = { _, path, _, _ -> if (path == "/drive/v3/changes" || path == "/drive/v3/files") FakeDrive.Reply(code, body) else null }
            assertFailsWith<CloudException> { a.sync() }.also { cloud.fault = { _, _, _, _ -> null } }
        }
        val refused = failure(403, """{"error":{"errors":[{"domain":"usageLimits","reason":"accessNotConfigured"}],"code":403}}""")
        assertEquals(Reason.UNAVAILABLE to 403, refused.reason to refused.status)
        assertEquals("accessNotConfigured", refused.detail)
        assertEquals("userRateLimitExceeded", failure(403, """{"error":{"errors":[{"reason":"userRateLimitExceeded"}]}}""").detail)
        val down = failure(503, "{}")
        assertEquals(503 to null, down.status to down.detail)
    }

    @Test fun aRevokedAccessIsReportedAndABusyDriveIsAskedAgain() {
        val a = phone(1)
        a.library.createCollection("Ideas")
        var busy = 2
        cloud.fault = { _, path, _, _ -> if (path == "/drive/v3/changes" && busy-- > 0) FakeDrive.Reply(429, "{}", "Retry-After" to "2") else null }
        a.sync()
        assertEquals(1, cloud.states().size)
        cloud.revoked = true
        assertEquals(Reason.SIGN_IN, reason { a.sync() })
        cloud.revoked = false
        // An access that has just ended is renewed without anyone noticing.
        var asked = 0
        a.restart { rejected -> asked++; if (rejected == null) "old" else "good" }
        a.sync()
        assertEquals(2, asked)
    }

    // ==================== Long texts ====================

    @Test fun longTextsAreInlineInTheCloudAndComplete() {
        val a = phone(1)
        val b = phone(2)
        val text = "long – text ".repeat(12_000)
        val collection = a.library.createCollection("Ideas")
        val item = a.library.addText(collection, "text", text, "Phone")
        a.sync()
        val record = cloud.states().flatMap { cloud.read(it) }.first { it.item != null }.item!!.content!!.v
        assertEquals(text, record.text)
        assertNull(record.sha256)
        b.sync()
        val shown = b.library.item(item)!!
        assertTrue(shown.has_file)
        assertTrue(text.startsWith(shown.text!!) && shown.text!!.length < text.length)
        assertEquals(text, b.engine.text(shown.sha256!!))
        assertEquals(0, b.sync().waiting)
        // An edit elsewhere keeps the text, which this phone only has in its copy of the cloud.
        b.device.time += 1000
        b.library.setTitle(item, "Long")
        b.sync()
        assertEquals(text, cloud.states(b.writer).flatMap { cloud.records(it) }.single().content!!.v.text)
        a.sync()
        assertEquals(a.state(), b.state())
    }

    // ==================== Files ====================

    @Test fun a_new_network_retries_a_failed_upload_without_waiting_for_the_old_deadline() {
        val phone = phone(1)
        val collection = phone.library.createCollection("Files")
        val content = phone.add(collection, "file.pdf", ByteArray(2_000))
        phone.sync()
        cloud.fault = { method, path, _, _ ->
            if (method == "POST" && path.startsWith("/upload/")) throw IOException("offline") else null
        }
        assertFailsWith<IOException> { phone.files() }
        assertTrue(phone.engine.status().wakeAt!! > phone.device.time)
        cloud.fault = { _, _, _, _ -> null }
        assertEquals(1, phone.files().waiting)

        phone.engine.networkChanged()

        assertEquals(0, phone.files().waiting)
        assertNotNull(cloud.blob(content.sha256))
    }

    @Test fun aPhoneKeepsItsOnlyCopyUntilDriveProvablyHasIt() {
        val a = phone(1)
        val bytes = Random(1).nextBytes(20_000)
        val content = a.add(a.library.createCollection("Ideas"), "photo.jpg", bytes, "image/jpeg")
        assertEquals(2, a.sync().waiting + a.files().waiting + 1)
        assertNull(a.library.original(content.sha256))
        assertContentEquals(bytes, cloud.blob(content.sha256)!!.file.readBytes())
        assertEquals(0, a.sync().waiting)

        val b = phone(2)
        b.sync()
        assertTrue(b.engine.has(content.sha256))
        val target = File(root, "target")
        b.engine.fetch(content.sha256, content.size, target)
        assertContentEquals(bytes, target.readBytes())
        assertEquals("small 20000", String(b.engine.thumbnail(content.sha256)!!))
        assertNull(b.engine.thumbnail("0".repeat(64)))
    }

    @Test fun aCopyInDriveIsAskedForAgainBeforeTheOriginalGoes() {
        val a = phone(1)
        val b = phone(2)
        val bytes = Random(2).nextBytes(3000)
        val collection = a.library.createCollection("Ideas")
        val content = a.add(collection, "one.pdf", bytes)
        a.sync(); a.files()
        b.sync()
        b.add(b.collection("Ideas"), "one.pdf", bytes)
        assertNotNull(b.library.original(content.sha256))
        b.sync()
        // Removed since, and the listing has not said so yet.
        cloud.lagging = true
        cloud.remove(cloud.blob(content.sha256)!!.id)
        b.sync(); b.files()
        assertNotNull(b.library.original(content.sha256))
        b.files()
        assertNull(b.library.original(content.sha256))
        assertNotNull(cloud.blob(content.sha256))
    }

    @Test fun theOriginalStaysWhileAComputerCouldNotGetItFromDrive() {
        val phone = phone(1).apply { releases = false }
        val file = phone.add(phone.library.createCollection("Files"), "a.pdf", ByteArray(3_000) { it.toByte() })
        repeat(2) { phone.sync(); phone.files() }
        assertEquals(setOf(file.sha256), phone.engine.stored())
        assertEquals(1, phone.library.originals().size)
        val before = cloud.requests.size
        phone.files()
        assertEquals(before, cloud.requests.size)
        phone.releases = true
        phone.files()
        assertTrue(phone.library.originals().isEmpty())
    }

    @Test fun aWrongChecksumNeverReleasesTheOriginal() {
        val a = phone(1)
        val content = a.add(a.library.createCollection("Ideas"), "one.pdf", ByteArray(500) { 1 })
        a.sync()
        cloud.after = { method, path, key -> if (method == "POST" && path.startsWith("/upload") && key!!.startsWith(CloudWire.BLOB)) {
            cloud.blob(content.sha256)!!.sha256 = "0".repeat(64)
            throw IOException("reply lost")
        } }
        assertFailsWith<IOException> { a.files() }
        assertNotNull(a.library.original(content.sha256))
        assertTrue(a.engine.status().wakeAt!! > a.device.time)
        // A file that changed on disk is not uploaded under the old checksum either.
        cloud.after = { _, _, _ -> }
        cloud.remove(cloud.blob(content.sha256)!!.id)
        File(a.library.original(content.sha256)!!.path).writeBytes(ByteArray(500) { 2 })
        a.device.time += 10_000
        a.files()
        assertNull(cloud.blob(content.sha256))
        assertNotNull(a.library.original(content.sha256))
    }

    @Test fun largeFilesWaitForAnUnmeteredNetworkAndContinueInPieces() {
        val a = phone(1)
        val bytes = Random(3).nextBytes(11_000_000)
        val collection = a.library.createCollection("Ideas")
        val large = a.add(collection, "film.mp4", bytes, "video/mp4")
        val small = a.add(collection, "small.pdf", ByteArray(100))
        a.unmetered = false
        a.sync()
        assertEquals(1, a.files().waiting)
        assertNotNull(cloud.blob(small.sha256))
        assertNull(cloud.blob(large.sha256))
        a.unmetered = true
        // The connection goes and the app is stopped after the first piece.
        var pieces = 0
        cloud.after = { method, _, _ -> if (method == "PUT" && ++pieces >= 1) throw IOException("gone") }
        cloud.fault = { method, _, _, _ -> if (method == "PUT" && pieces >= 1) throw IOException("gone") else null }
        assertFailsWith<IOException> { a.files() }
        assertNotNull(a.library.original(large.sha256))
        assertTrue(a.device.db.query("SELECT session FROM cloud_uploads") { it.string(0) }.single().isNotEmpty())
        cloud.after = { _, _, _ -> }
        cloud.fault = { _, _, _, _ -> null }
        a.restart()
        val sessions = cloud.count("POST", "/upload/")
        a.files()
        assertEquals(sessions + 1, cloud.count("POST", "/upload/"), "Only the small picture is new")
        assertContentEquals(bytes, cloud.blob(large.sha256)!!.file.readBytes())
        assertEquals(DriveStore.CHUNK, cloud.largestChunk)
        assertNull(a.library.original(large.sha256))

        val target = File(root, "target")
        val b = phone(2)
        b.sync()
        target.writeBytes(bytes.copyOf(1000))
        b.engine.fetch(large.sha256, large.size, target)
        assertContentEquals(bytes, target.readBytes())
        target.writeBytes(ByteArray(1000))
        assertEquals(Reason.INVALID, reason { b.engine.fetch(large.sha256, large.size, target) })
        assertFalse(target.exists())
    }

    @Test fun limitsStopFilesButNotChanges() {
        val a = phone(1)
        val collection = a.library.createCollection("Ideas")
        val content = a.add(collection, "one.pdf", ByteArray(100_000))
        cloud.limit = CloudEngine.RESERVE + 50_000
        a.sync()
        val status = a.files()
        assertEquals(1, status.overLimit)
        assertTrue(status.driveFull)
        assertNull(cloud.blob(content.sha256))
        assertNotNull(a.library.original(content.sha256))
        a.device.time += 1000
        a.library.createCollection("More")
        a.sync()
        assertEquals(listOf("Ideas", "More"), cloud.states().flatMap { cloud.read(it) }.mapNotNull { it.collection?.name?.v }.sorted())
        cloud.limit = null
        assertEquals(0, a.files().overLimit)
        assertNotNull(cloud.blob(content.sha256))
    }

    @Test fun aFileOfAnotherDeviceIsOnlyHelpedOutWith() {
        val a = phone(1)
        val b = phone(2)
        val content = a.add(a.library.createCollection("Ideas"), "one.pdf", ByteArray(100))
        a.sync(); b.sync()
        b.cache[content.sha256] = File(root, "cached").apply { writeBytes(ByteArray(100)) }
        assertEquals(0, b.files().waiting)
        assertNull(cloud.blob(content.sha256))
        b.device.time += CloudEngine.RELAY_MS
        b.files()
        assertNotNull(cloud.blob(content.sha256))
    }

    @Test fun aLargeFileIsStreamedInBothDirections() {
        // Larger than the memory of the test would allow at once, if every piece were held.
        val a = phone(1)
        val size = 96L * 1024 * 1024
        val file = File(root, "large")
        java.io.RandomAccessFile(file, "rw").use { it.setLength(size) }
        val content = Digests.of(file)
        a.library.addFile(a.library.createCollection("Ideas"), false, "large.bin", "application/octet-stream", file.path, content, "Phone")
        a.sync()
        val threads = java.lang.management.ManagementFactory.getThreadMXBean() as com.sun.management.ThreadMXBean
        val id = Thread.currentThread().id
        val before = threads.getThreadAllocatedBytes(id)
        a.files()
        assertEquals(size, cloud.blob(content.sha256)!!.size)
        val target = File(root, "target")
        a.engine.fetch(content.sha256, size, target)
        assertEquals(size, target.length())
        val used = threads.getThreadAllocatedBytes(id) - before
        assertTrue(used < 8L * 1024 * 1024, "Allocated ${used / 1024} KiB in all")
        assertEquals(DriveStore.CHUNK, cloud.largestChunk)
        assertEquals(DriveStore.RANGE, cloud.largestRange)
    }

    @Test fun fewRequestsAreMade() {
        val a = phone(1)
        val collection = a.library.createCollection("Ideas")
        a.library.addText(collection, "text", "one", "Phone")
        a.sync()
        cloud.requests.clear()
        a.device.time += 1000
        a.library.setText(a.item("one").id, "two")
        a.sync()
        // Look, upload, and the check before the old file is deleted.
        assertEquals(listOf("GET /drive/v3/changes", "POST /upload/drive/v3/files"), cloud.requests.take(2).toList())
        assertEquals(4, cloud.requests.size)
        assertEquals(1, cloud.objects.values.count { it.key == DriveStore.FOLDER })
        assertEquals(1, cloud.objects.values.count { it.key == DriveStore.README })
        val folder = cloud.objects.values.single { it.key == DriveStore.FOLDER }
        assertEquals("Slipstream" to DriveStore.FOLDER_TYPE, folder.name to folder.mime)
        assertTrue(cloud.objects.values.filter { it !== folder }.all { it.parents == listOf(folder.id) })
        val b = phone(2)
        b.library.createCollection("More")
        b.sync()
        assertEquals(1, cloud.objects.values.count { it.key == DriveStore.FOLDER })
    }

    @Test fun deletingACollectionStripsPayloadsOfItsOnlyMembersOnDriveAndHub() {
        val a = phone(1)
        val b = phone(2)
        val work = a.library.createCollection("Work")
        val itemId = a.library.addText(work, "text", "secret work note", "Phone")
        a.library.setTitle(itemId, "Work title")
        a.sync()
        b.sync()
        assertEquals("secret work note", cloud.states(a.writer).flatMap { cloud.records(it) }.single().content?.v?.text)

        // Phone B deletes Work; both sync. Phone A must strip the payload from its Drive shard
        // (matching Rust and iOS) and neither phone may keep or re-upload the payload.
        b.device.time += 1000
        b.library.deleteCollection(b.collection("Work"))
        b.sync()
        a.sync()
        b.sync()

        val driveItems = cloud.states().flatMap { cloud.records(it) }.filter { it.uid == itemId }
        assertTrue(driveItems.isNotEmpty())
        for (record in driveItems) {
            assertNull(record.content, "Drive record must strip content once its only backed-up collection is deleted")
            assertNull(record.title)
            assertNull(record.favorite)
            assertTrue(record.keys.isEmpty(), "Drive record must clear match keys when payload is hidden")
        }

        // Hub record for an edit to an item whose only backed-up collection is deleted also strips payload.
        val beforeHub = a.library.revision
        a.device.time += 1000
        a.library.setFavorite(itemId, true)
        val hubItems = a.engine.hubRecords(beforeHub, a.library.revision).mapNotNull { it.item }
        assertEquals(1, hubItems.size)
        assertNull(hubItems.single().content)
        assertTrue(hubItems.single().keys.isEmpty())

        // Local delete of a collection on the writer itself also strips payloads on Drive, while
        // keeping payloads of items that are still live in backed-up All.
        val c = phone(3)
        c.library.setAllCloud(true)
        val temp = c.library.createCollection("Temp")
        val onlyTemp = c.library.addText(temp, "text", "only temp", "Phone", includeInAll = false)
        val alsoAll = c.library.addText(temp, "text", "in all too", "Phone", includeInAll = true)
        c.sync()
        c.device.time += 1000
        c.library.deleteCollection(temp)
        c.sync()
        val cItems = cloud.states(c.writer).flatMap { cloud.records(it) }.associateBy { it.uid }
        assertNull(cItems.getValue(onlyTemp).content)
        assertTrue(cItems.getValue(onlyTemp).keys.isEmpty())
        assertEquals("in all too", cItems.getValue(alsoAll).content?.v?.text)
    }

    @Test fun relayedFileSchedulesWakeUpAndReportsMeteredStatusAfterDelay() {
        val a = phone(1)
        val b = phone(2)
        val col = a.library.createCollection("Ideas")
        val smallBytes = ByteArray(256) { 3 }
        val largeBytes = Random(9).nextBytes(10_500_000)
        val small = a.add(col, "small.pdf", smallBytes)
        val large = a.add(col, "large.mp4", largeBytes, "video/mp4")
        a.sync()
        b.sync()
        b.cache[small.sha256] = File(root, "cached-small").apply { writeBytes(smallBytes) }
        b.cache[large.sha256] = File(root, "cached-large").apply { writeBytes(largeBytes) }

        val first = b.files()
        assertEquals(0, first.waiting)
        assertEquals(b.device.time + CloudEngine.RELAY_MS, first.wakeAt)
        assertNull(cloud.blob(small.sha256))
        assertNull(cloud.blob(large.sha256))

        b.device.time += CloudEngine.RELAY_MS
        b.unmetered = false
        val metered = b.files()
        assertNotNull(cloud.blob(small.sha256))
        assertNull(cloud.blob(large.sha256))
        assertEquals(1, metered.waiting)
        assertTrue(metered.metered)

        b.unmetered = true
        val done = b.files()
        assertNotNull(cloud.blob(large.sha256))
        assertEquals(0, done.waiting)
        assertFalse(done.metered)
        assertNull(done.wakeAt)
    }

    @Test fun firstSignInJoinsMatchingItemsAlreadyInDrive() {
        val outside = phone(1)
        val outsideWork = outside.library.createCollection("Work")
        outside.library.addText(outsideWork, "text", "shared note", "PC")
        val pdfBytes = ByteArray(2000) { it.toByte() }
        val outsideFile = outside.add(outsideWork, "guide.pdf", pdfBytes)
        outside.sync()
        outside.files()

        val local = phone(2)
        val localWork = local.library.createCollection("Work")
        local.library.addText(localWork, "text", "shared note", "Phone")
        local.add(localWork, "guide.pdf", pdfBytes)

        // First sign-in into an account that already has the same collection, text, and file.
        local.sync()
        local.files()
        outside.sync()
        assertEquals(listOf("Work"), local.names())
        assertEquals(listOf("shared note"), local.texts())
        assertEquals(2, local.library.viewSince(0).items.size)
        assertEquals(outside.state(), local.state())
        assertEquals(1, cloud.objects.values.count { it.key == CloudWire.BLOB + outsideFile.sha256 })

        // Two items that Drive already tells apart remain distinct on a fresh phone.
        outside.device.time += 1000
        val second = outside.library.addText(outside.collection("Work"), "text", "temporary", "PC")
        outside.sync()
        outside.device.time += 1000
        outside.library.setText(second, "shared note")
        outside.sync()
        val fresh = phone(3)
        fresh.sync()
        assertEquals(listOf("shared note", "shared note"), fresh.texts())
    }

    // ==================== Wi-Fi / Google starting orders & migration (Cases 1–15) ====================

    private fun FakeDrive.dumpStates(): String =
        states().flatMap { read(it) }.joinToString("\n") { it.encode() }

    private fun lanSync(vararg phones: CloudPhone) {
        repeat(2) {
            for (from in phones) for (to in phones) if (from !== to) transfer(from.device, to.device)
        }
    }

    @Test fun wifiPairedLibraryMigrationToGoogleConvergesInAllOrders() {
        // Case 1: 3 paired devices with collections, multi-place items, stars, edits, files, private
        // collections, protected items, Grain, All backup on & off, pre-sign-in backup-off switch.
        // Tested across sign-in orders (at once, hours apart, reversed, and while one edits offline).
        for (allCloudOn in listOf(false, true)) for (orderIdx in 0..2) {
            val space = File(root, "case1-$allCloudOn-$orderIdx").apply { mkdirs() }
            val drive = FakeDrive(File(space, "drive").apply { mkdirs() })
            val a = CloudPhone(1, drive, space)
            val b = CloudPhone(2, drive, space)
            val c = CloudPhone(3, drive, space)

            a.library.setAllCloud(allCloudOn)
            val work = a.library.createCollection("Work")
            val ideas = a.library.createCollection("Ideas")
            val grain = a.library.createCollection("Grain")
            val wifiOnly = a.library.createCollection("LocalOnly")
            a.library.setCloud(wifiOnly, false)
            val secretA = a.library.createCollection("PrivateA", private = true)

            val multi = a.library.addText(work, "text", "multi-place note", "PC-A")
            a.library.addToCollection(multi, ideas)
            a.library.setTitle(multi, "Important")
            a.library.setFavorite(multi, true)
            val grainItem = a.library.addText(grain, "text", "grain note", "PC-A")
            val wifiOnlyItem = a.library.addText(wifiOnly, "text", "backup off only", "PC-A", includeInAll = false)
            a.library.addText(secretA, "text", "top secret private", "PC-A")
            val protectedItem = a.library.addText(work, "text", "password-1234", "PC-A")
            val pdfBytes = ByteArray(4096) { (it * 13).toByte() }
            val fileStaged = a.add(work, "spec.pdf", pdfBytes)
            val deletedItem = a.library.addText(work, "text", "deleted before signin", "PC-A")

            // Sync over Wi-Fi only (no Google sign-in yet).
            lanSync(a, b, c)
            assertFalse(a.library.item(grainItem)!!.inAll, "Grain items stay out of All")
            // Cache the file on b and c as LAN transfer would have done.
            val cachedFile = File(space, "lan-spec.pdf").apply { writeBytes(pdfBytes) }
            b.cache[fileStaged.sha256] = cachedFile
            c.cache[fileStaged.sha256] = cachedFile

            // Edits, delete, and protected withdrawal over Wi-Fi before anyone signs in.
            b.device.time += 2_000
            b.library.setText(multi, "multi-place edited")
            b.library.deleteItem(deletedItem)
            val withdrawStamp = Stamps.format(ClockState(b.device.time + 500), b.device.id.takeLast(16))
            b.library.apply("pc", LibraryPage(items = listOf(LibraryItem(protectedItem, withdrawn = Field(true, withdrawStamp)))), remember = false)
            val secretB = b.library.createCollection("PrivateB", private = true)
            b.library.addText(secretB, "text", "secret on b", "PC-B")
            lanSync(a, b, c)

            // Sign in in different orders, including hours apart and while c is offline editing.
            when (orderIdx) {
                0 -> { // All at once, same network.
                    a.sync(); a.files()
                    b.sync(); b.files()
                    c.sync(); c.files()
                }
                1 -> { // Hours apart, different networks (no LAN during migration).
                    a.sync(); a.files()
                    b.device.time += 3 * 3_600_000L
                    b.sync(); b.files()
                    c.device.time += 6 * 3_600_000L
                    c.sync(); c.files()
                }
                else -> { // Reversed order while c stays offline and keeps editing.
                    b.sync(); b.files()
                    c.device.time += 10_000
                    c.library.addText(c.collection("Ideas"), "text", "made offline on c", "Phone-C")
                    c.library.setFavorite(multi, false)
                    a.device.time += 5_000
                    a.sync(); a.files()
                    // c finally signs in later.
                    c.device.time += 60_000
                    c.sync(); c.files()
                }
            }
            // Settle through Drive (advance past RELAY_MS and ALL_BATCH_MS) and LAN.
            repeat(3) {
                for (p in listOf(a, b, c)) {
                    p.device.time += CloudEngine.RELAY_MS + 1000
                    p.sync(); p.files()
                }
            }
            lanSync(a, b, c)

            // End state: identical backed-up state across all 3, private/backup-off-only never in Drive,
            // deleted never returns, protected payload stripped, file uploaded once.
            assertEquals(a.state(), b.state(), "allCloud=$allCloudOn order=$orderIdx")
            assertEquals(a.state(), c.state(), "allCloud=$allCloudOn order=$orderIdx")
            val driveDump = drive.dumpStates()
            assertFalse("PrivateA" in driveDump)
            assertFalse("PrivateB" in driveDump)
            assertFalse("top secret private" in driveDump)
            assertFalse("secret on b" in driveDump)
            assertFalse("password-1234" in driveDump)
            assertFalse("backup off only" in driveDump, "allCloud=$allCloudOn: backup-off-only item leaked to Drive")
            assertEquals(1, drive.objects.values.count { it.key == CloudWire.BLOB + fileStaged.sha256 })
            assertNull(a.library.item(deletedItem))
            assertNull(b.library.item(deletedItem))
            assertNull(c.library.item(deletedItem))
            assertEquals("multi-place edited", a.library.item(multi)?.text)
            assertEquals("multi-place edited", c.library.item(multi)?.text)
            assertNotNull(c.library.item(wifiOnlyItem), "Backup-off item still exists on LAN peers")
        }
    }

    @Test fun singleSignedInDeviceRelaysUnsignedPairedGroupBothWays() {
        // Case 2: Only device A signs in; unsigned paired devices B and C send changes & files through A
        // to Drive, and remote signed-in device D's changes & files reach B and C through A.
        val a = phone(1).apply { releases = false }
        val b = phone(2) // Never calls sync() or files() (not signed in)
        val c = phone(3) // Never calls sync() or files() (not signed in)
        val d = phone(4) // Remote signed-in device

        val colB = b.library.createCollection("FromPhoneB")
        b.library.addText(colB, "text", "note from unsigned B", "Phone-B")
        val fileBytes = ByteArray(3500) { (it * 5).toByte() }
        val fileB = b.add(colB, "photo.jpg", fileBytes, "image/jpeg")
        lanSync(a, b, c)
        // A pulled B's file over LAN into its cache.
        a.cache[fileB.sha256] = File(root, "a-cached-photo").apply { writeBytes(fileBytes) }

        // A relays B's metadata and file to Drive after RELAY_MS.
        a.sync(); a.files()
        a.device.time += CloudEngine.RELAY_MS
        a.sync(); a.files()
        assertNotNull(cloud.blob(fileB.sha256), "A must relay unsigned B's cached file to Drive")

        // Remote D reads B's note and file from Drive, then creates its own note + file.
        d.sync()
        assertEquals(listOf("note from unsigned B"), d.texts())
        assertTrue(d.engine.has(fileB.sha256))
        d.device.time += 2_000
        d.library.addText(d.collection("FromPhoneB"), "text", "reply from remote D", "PC-D")
        val remoteBytes = ByteArray(1800) { 42 }
        val fileD = d.add(d.collection("FromPhoneB"), "reply.pdf", remoteBytes)
        d.sync(); d.files()

        // A fetches from Drive and syncs over LAN to unsigned B and C.
        a.sync()
        lanSync(a, b, c)
        assertEquals(listOf("note from unsigned B", "reply from remote D"), b.texts())
        assertEquals(listOf("note from unsigned B", "reply from remote D"), c.texts())
        assertTrue(b.library.viewSince(0).items.any { it.sha256 == fileD.sha256 })
        assertTrue(c.library.viewSince(0).items.any { it.sha256 == fileD.sha256 })
    }

    @Test fun preSignInDeletesPlaceRemovalsAndCollectionDeletesStayDeleted() {
        // Case 3: Deletes, single-place removals, and collection deletes made before first sign-in
        // (including by a device away until after the others sign in) never resurrect.
        val a = phone(1)
        val b = phone(2)
        val away = phone(3)

        val work = a.library.createCollection("Work")
        val archive = a.library.createCollection("Archive")
        val doomedCol = a.library.createCollection("Temporary")
        val goneEverywhere = a.library.addText(work, "text", "delete everywhere", "A")
        val multiPlace = a.library.addText(work, "text", "kept in archive", "A")
        a.library.addToCollection(multiPlace, archive)
        val awayDeleted = a.library.addText(work, "text", "deleted by away", "A")
        val inDoomed = a.library.addText(doomedCol, "text", "in temp col", "A", includeInAll = false)
        lanSync(a, b, away)

        // Before anyone signs in:
        a.device.time += 1_000
        a.library.deleteItem(goneEverywhere)
        a.library.removeFromCollection(multiPlace, work)
        lanSync(a, b)

        // Away device deletes another item and deletes Temporary collection while offline.
        away.device.time += 2_000
        away.library.deleteItem(awayDeleted)
        away.library.deleteCollection(away.collection("Temporary"))

        // A and B sign in first.
        a.sync(); b.sync(); a.sync()
        assertNull(b.library.item(goneEverywhere))
        assertEquals(listOf(archive), b.library.item(multiPlace)?.effectiveCategories)

        // Away finally connects & signs in later: its pre-sign-in deletes must win and stay deleted.
        away.sync()
        a.sync(); b.sync(); away.sync()
        assertNull(a.library.item(goneEverywhere))
        assertNull(a.library.item(awayDeleted))
        assertNull(b.library.item(awayDeleted))
        assertFalse(a.library.hasCollection(doomedCol))
        assertFalse(b.library.hasCollection(doomedCol))
        assertEquals(listOf(archive), a.library.item(multiPlace)?.effectiveCategories)
        assertNotNull(a.library.item(inDoomed), "Deleting a collection moves its last-place items to All rather than deleting them")
        assertTrue(a.library.item(inDoomed)!!.inAll)
        assertEquals(a.state(), b.state())
        assertEquals(a.state(), away.state())
    }

    @Test fun sameNameCollectionsMatchingAndDifferingCloudAndOutsideAccountData() {
        // Case 4: Joining an existing Google account that already has data from an outside device:
        // same-name collections with matching cloud stay backed up, differing cloud turns backup off (§2),
        // identical items join without duplicating, outside-only data arrives cleanly.
        val outside = phone(1)
        val outWork = outside.library.createCollection("Work")
        val outRefs = outside.library.createCollection("Refs")
        val outExtra = outside.library.createCollection("OutsideOnly")
        outside.library.addText(outWork, "text", "common item", "Outside")
        outside.library.addText(outWork, "text", "outside work item", "Outside")
        outside.library.addText(outRefs, "text", "outside ref", "Outside")
        outside.library.addText(outExtra, "text", "from outside", "Outside")
        outside.sync()

        // Local paired group (never signed in yet).
        val a = phone(2)
        val b = phone(3)
        val locWork = a.library.createCollection("work")
        val locRefs = a.library.createCollection("Refs")
        a.library.setCloud(locRefs, false)
        a.library.addText(locWork, "text", "common item", "Local")
        a.library.addText(locWork, "text", "local work item", "Local")
        a.library.addText(locRefs, "text", "local ref", "Local", includeInAll = false)
        lanSync(a, b)

        // A signs in first, then B signs in.
        a.device.time += 5_000
        a.sync()
        b.device.time += 6_000
        b.sync()
        outside.device.time += 7_000
        outside.sync()
        a.sync(); b.sync(); outside.sync()

        assertEquals(listOf("OutsideOnly", "Refs", "Work"), a.names().map { if (it.equals("work", true)) "Work" else it }.sorted())
        assertEquals(1, a.library.viewSince(0).collections.count { it.name.equals("Work", true) })
        assertEquals(1, a.library.viewSince(0).collections.count { it.name == "Refs" })
        // Differing backup switches on Refs -> cloud turns OFF everywhere (§2).
        assertFalse(a.library.viewSince(0).collections.single { it.name == "Refs" }.cloud)
        assertFalse(b.library.viewSince(0).collections.single { it.name == "Refs" }.cloud)
        assertFalse(outside.library.viewSince(0).collections.single { it.name == "Refs" }.cloud)
        // Common item joined (appears once!), unique items from both sides preserved.
        assertEquals(1, a.texts().count { it == "common item" })
        assertTrue("outside work item" in a.texts())
        assertTrue("local work item" in a.texts())
        assertTrue("from outside" in a.texts())
        assertEquals(a.state(), b.state())
        assertEquals(a.state(), outside.state())
    }

    @Test fun oldFutureStampsAndWrongClockBeforeSignInStillMergeAndAllowEdits() {
        // Case 5: Very old Wi-Fi stamps (months earlier) and a 48h-fast clock before sign-in.
        val a = phone(1)
        val b = phone(2)
        val realTime = a.device.time

        // A has an item from 90 days ago; B's clock was 48h fast before sign-in.
        a.device.time = realTime - 90L * 86_400_000L
        val colA = a.library.createCollection("History")
        val oldItem = a.library.addText(colA, "text", "ancient wifi note", "A")
        a.device.time = realTime

        b.device.time = realTime + 48L * 3_600_000L
        val colB = b.library.createCollection("FastClock")
        val fastItem = b.library.addText(colB, "text", "fast clock note", "B")
        lanSync(a, b)

        // B's clock is corrected before sign-in; both sign in.
        b.device.time = realTime
        b.library.correctClock(realTime)
        a.sync(); b.sync(); a.sync()

        assertEquals(listOf("ancient wifi note", "fast clock note"), a.texts())
        assertEquals(a.state(), b.state())

        // Editing the fast-clock item after sign-in must still win because stamp() advances past its floor.
        a.device.time = realTime + 1_000
        a.library.setText(fastItem, "edited after clock fix")
        a.sync(); b.sync(); a.sync()
        assertEquals("edited after clock fix", b.library.item(fastItem)?.text)
        assertEquals("ancient wifi note", b.library.item(oldItem)?.text)
        assertEquals(a.state(), b.state())
    }

    @Test fun largeLibraryQuotaInterruptionsAndSmallFirstUploadOrder() {
        // Case 6: Large library (1,200 items across shards) + multiple file sizes + nearly full Drive
        // + mid-upload network loss + app restart resuming cleanly.
        val a = phone(1)
        val col = a.library.createCollection("BigLibrary")
        repeat(1200) { n ->
            a.library.addText(col, "text", "bulk item #$n", "Phone")
        }
        val tiny = a.add(col, "tiny.pdf", ByteArray(2_000) { 1 })
        val medium = a.add(col, "medium.pdf", ByteArray(80_000) { 2 })
        val bigger = a.add(col, "bigger.pdf", ByteArray(200_000) { 3 })

        // Nearly full Drive: first only tiny fits (proving smallest-first order), then medium fits, not bigger.
        a.sync()
        cloud.limit = cloud.usage + CloudEngine.RESERVE + 50_000
        val step1 = a.files()
        assertNotNull(cloud.blob(tiny.sha256), "Smallest file must upload first under tight quota")
        assertNull(cloud.blob(medium.sha256))
        assertNull(cloud.blob(bigger.sha256))
        assertEquals(2, step1.overLimit)

        cloud.limit = cloud.usage + CloudEngine.RESERVE + 130_000
        val limited = a.files()
        assertNotNull(cloud.blob(medium.sha256), "Second smallest file must upload next")
        assertNull(cloud.blob(bigger.sha256))
        assertEquals(1, limited.overLimit)

        // Free space, fail mid-upload on bigger, restart app, then finish cleanly.
        cloud.limit = null
        var failOnce = true
        cloud.after = { method, path, key ->
            if (failOnce && method == "POST" && path.startsWith("/upload/") && key == CloudWire.BLOB + bigger.sha256) {
                failOnce = false
                throw IOException("network lost mid-upload")
            }
        }
        assertFailsWith<IOException> { a.files() }
        cloud.after = { _, _, _ -> }
        a.restart()
        val done = a.files()
        assertEquals(0, done.waiting)
        assertEquals(0, done.overLimit)
        assertNotNull(cloud.blob(bigger.sha256))

        // Fresh device downloads all 1,200 items + 3 files identically.
        val b = phone(2)
        b.sync()
        assertEquals(1203, b.library.viewSince(0).items.size)
        assertTrue(b.engine.has(tiny.sha256) && b.engine.has(medium.sha256) && b.engine.has(bigger.sha256))
    }

    @Test fun deleteAllFromDriveRemovesLocallyKnownObjectsEvenWhenListingLags() {
        val space = File(root, "delete-lagging").apply { mkdirs() }
        val drive = FakeDrive(File(space, "drive").apply { mkdirs() })
        val phone = CloudPhone(1, drive, space)
        val col = phone.library.createCollection("Notes")
        phone.library.addText(col, "text", "freshly uploaded", "Phone")
        phone.sync()
        assertTrue(drive.states().isNotEmpty())

        // Simulate Drive's files.list index lagging behind recently uploaded state files.
        drive.lagging = true
        phone.engine.deleteAllFromDrive()
        drive.lagging = false
        assertTrue(drive.keys.all { it == "@folder" }, "Expected all Drive objects (including lagged state files) to be deleted, remaining: ${drive.keys}")
    }

    @Test fun deletingDriveBackupKeepsTheFolderAndFilesOutsideTheBackupAndOtherDevicesRebuild() {
        val deleting = phone(1)
        val remaining = phone(2)
        val col = remaining.library.createCollection("Work")
        remaining.library.addText(col, "text", "owned by another device", "Phone")
        val media = remaining.add(col, "photo.png", ByteArray(2048) { 8 }, "image/png")
        val private = remaining.library.createCollection("Private", private = true)
        remaining.library.addText(private, "text", "only here", "Phone")
        remaining.sync()
        remaining.files()
        assertNotNull(cloud.blob(media.sha256))
        assertTrue(CloudWire.THUMB + media.sha256 in cloud.keys)
        deleting.sync()
        cloud.seed("slipstream/v1/blob/trashed", byteArrayOf(1)).trashed = true
        cloud.seed("slipstream/v1/blob/shared", byteArrayOf(1)).ownedByMe = false
        cloud.seed("outside-backup", byteArrayOf(1))
        deleting.engine.deleteAllFromDrive()
        assertEquals(setOf("@folder", "slipstream/v1/blob/shared", "outside-backup"), cloud.keys.toSet())

        remaining.device.time += CloudEngine.RELAY_MS
        remaining.sync()
        remaining.device.time += CloudEngine.RELAY_MS
        remaining.sync()
        assertEquals(0, remaining.files().waiting)
        assertNotNull(cloud.blob(media.sha256))
        assertTrue(CloudWire.THUMB + media.sha256 in cloud.keys)
        assertEquals(listOf("only here", "owned by another device"), remaining.texts())
        val restored = phone(3)
        restored.sync()
        assertEquals(listOf("owned by another device"), restored.texts())
    }

    @Test fun signOutKeepAndDeleteBackupWifiEditsThenSignInAgain() {
        // Case 8 & Case 13: Sign out keeping backup AND deleting backup -> continue over Wi-Fi only
        // (edits, deletes, new items) -> sign in again: no duplicates, no old state winning, no resurrection.
        for (deleteBackup in listOf(false, true)) {
            val space = File(root, "signout-$deleteBackup").apply { mkdirs() }
            val drive = FakeDrive(File(space, "drive").apply { mkdirs() })
            val a = CloudPhone(1, drive, space)
            val b = CloudPhone(2, drive, space)

            val col = a.library.createCollection("Notes")
            val kept = a.library.addText(col, "text", "v1", "A")
            val doomed = a.library.addText(col, "text", "will delete offline", "A")
            a.sync(); b.sync()

            // Sign out both devices.
            if (deleteBackup) {
                a.engine.deleteAllFromDrive()
                assertTrue(drive.keys.all { it == "@folder" })
            }

            // Continue over Wi-Fi only while signed out.
            a.device.time += 5_000
            a.library.setText(kept, "v2 on wifi")
            a.library.deleteItem(doomed)
            a.library.addText(col, "text", "added on wifi", "A")
            lanSync(a, b)

            // Sign in again on both devices.
            a.restart(); b.restart()
            if (deleteBackup) {
                // Simulate B having wiped local cloud state or starting fresh sign-in after Drive wipe.
                b.device.db.transaction { ShelfSchema.clearCloud(b.device.db) }
                b.restart()
            }
            a.sync(); b.sync(); a.sync(); b.sync()

            assertEquals(listOf("added on wifi", "v2 on wifi"), a.texts(), "deleteBackup=$deleteBackup")
            assertEquals(listOf("added on wifi", "v2 on wifi"), b.texts(), "deleteBackup=$deleteBackup")
            assertNull(a.library.item(doomed))
            assertNull(b.library.item(doomed))
            assertEquals(a.state(), b.state())
            val fresh = CloudPhone(3, drive, space).also { it.sync() }
            assertEquals(a.texts(), fresh.texts())
        }
    }

    @Test fun longAbsentPairedDeviceMeetsGroupMovedToGoogle() {
        // Case 10: Paired device C goes away for 60 days while A and B move to Google and keep editing.
        val a = phone(1)
        val b = phone(2)
        val c = phone(3)

        val col = a.library.createCollection("Shared")
        val kept = a.library.addText(col, "text", "initial", "A")
        val deletedByGroup = a.library.addText(col, "text", "deleted while c away", "A")
        lanSync(a, b, c)

        // C goes away for 60 days, makes one local addition before returning.
        c.device.time += 30L * 86_400_000L
        c.library.addText(col, "text", "c offline gem", "C")

        // Meanwhile A and B move to Google, edit, delete, and add a new collection.
        for (p in listOf(a, b)) p.device.time += 60L * 86_400_000L
        a.library.setText(kept, "updated on google")
        a.library.deleteItem(deletedByGroup)
        a.library.addText(a.library.createCollection("NewOnGoogle"), "text", "from cloud era", "A")
        a.sync(); b.sync(); a.sync()

        // C returns still paired-only and meets A on LAN, then A relays to Drive after RELAY_MS.
        c.device.time = a.device.time + 1_000
        lanSync(a, c)
        a.sync()
        a.device.time += CloudEngine.RELAY_MS + 1_000
        a.sync(); b.sync()

        val expectedTexts = listOf("c offline gem", "from cloud era", "updated on google")
        assertEquals(expectedTexts, a.texts())
        assertEquals(expectedTexts, b.texts())
        assertEquals(expectedTexts, c.texts())
        assertNull(c.library.item(deletedByGroup))

        // C then signs in to Google as well: still identical, no duplicates.
        c.sync(); a.sync(); b.sync()
        assertEquals(expectedTexts, c.texts())
        assertEquals(a.state(), c.state())
    }

    @Test fun mixedTopologyTwoOnLanOneRemoteAllSignedInAndOneUnsigned() {
        // Case 15: Two devices on one LAN (A, B) + one remote (C, Drive only).
        // Tested with all 3 signed in AND with B not signed in.
        for (bSignedIn in listOf(true, false)) {
            val space = File(root, "case15-$bSignedIn").apply { mkdirs() }
            val drive = FakeDrive(File(space, "drive").apply { mkdirs() })
            val a = CloudPhone(1, drive, space)
            val b = CloudPhone(2, drive, space)
            val c = CloudPhone(3, drive, space)

            val col = a.library.createCollection("Mixed")
            a.library.addText(col, "text", "from A", "A")
            lanSync(a, b)
            a.sync(); c.sync()
            if (bSignedIn) b.sync()

            b.device.time += 2_000
            b.library.addText(b.collection("Mixed"), "text", "from B", "B")
            val bFile = b.add(b.collection("Mixed"), "b.pdf", ByteArray(2048) { 11 })
            c.device.time += 3_000
            c.library.addText(c.collection("Mixed"), "text", "from C", "C")
            val cFile = c.add(c.collection("Mixed"), "c.pdf", ByteArray(2048) { 22 })

            lanSync(a, b)
            a.cache[bFile.sha256] = File(space, "lan-b.pdf").apply { writeBytes(ByteArray(2048) { 11 }) }
            if (bSignedIn) { b.sync(); b.files() }
            c.sync(); c.files()
            a.sync(); a.files()
            if (!bSignedIn) {
                a.device.time += CloudEngine.RELAY_MS
                a.sync(); a.files()
            }
            c.sync(); a.sync()
            if (bSignedIn) b.sync()
            lanSync(a, b)

            val expected = listOf("from A", "from B", "from C")
            assertEquals(expected, a.texts(), "bSignedIn=$bSignedIn")
            assertEquals(expected, b.texts(), "bSignedIn=$bSignedIn")
            assertEquals(expected, c.texts(), "bSignedIn=$bSignedIn")
            assertTrue(c.engine.has(bFile.sha256), "bSignedIn=$bSignedIn: C must see B's file in Drive")
            assertTrue(a.engine.has(cFile.sha256), "bSignedIn=$bSignedIn: A must see C's file in Drive")
            assertEquals(1, drive.objects.values.count { it.key == CloudWire.BLOB + bFile.sha256 })
            assertEquals(1, drive.objects.values.count { it.key == CloudWire.BLOB + cFile.sha256 })
        }
    }

    @Test fun randomizedMultiOrderLifecycleConverges() {
        // Randomized run mixing Wi-Fi-first, Google-first, mixed starting orders, sign in, sign out
        // (keep & delete backup), network switches, offline edits/deletes/files, and restarts.
        for (seed in 1..10) {
            val rng = Random(seed * 91_771)
            val space = File(root, "rand-$seed").apply { mkdirs() }
            val drive = FakeDrive(File(space, "drive").apply { mkdirs() })
            val phones = (1..3).map { CloudPhone(it, drive, space) }
            // Starting order varies by seed: Wi-Fi-first (none signed in), Google-first (all signed in), or mixed.
            val signedIn = when (seed % 3) {
                0 -> booleanArrayOf(false, false, false)
                1 -> booleanArrayOf(true, true, true)
                else -> booleanArrayOf(true, false, false)
            }
            // Network id per device: 0 = LAN-A, 1 = LAN-B, 2 = offline.
            val net = IntArray(3) { if (seed % 3 == 0) 0 else rng.nextInt(3) }
            // Give device 0 one private collection to verify privacy never leaks across any transition.
            val priv = phones[0].library.createCollection("PrivSeed$seed", private = true)
            phones[0].library.addText(priv, "text", "private-secret-$seed", "P0")

            var clock = phones[0].device.time
            repeat(70) { step ->
                clock += rng.nextLong(500, 15_000)
                val i = rng.nextInt(3)
                val p = phones[i]
                p.device.time = clock
                val view = p.library.viewSince(0)
                val sharedCols = view.collections.filter { it.shared }
                val sharedItems = view.items.filter { it.effectiveCategories.any { cId -> sharedCols.any { sc -> sc.id == cId } } }

                when (rng.nextInt(15)) {
                    0 -> p.library.createCollection("Col ${rng.nextInt(4)}")
                    1, 2 -> sharedCols.randomOrNull(rng)?.let { p.library.addText(it.id, "text", "val ${rng.nextInt(10)}", "P$i") }
                    3 -> sharedCols.randomOrNull(rng)?.let { col ->
                        val bytes = ByteArray(1024 + rng.nextInt(512)) { (step + it).toByte() }
                        p.add(col.id, "f-$step.pdf", bytes)
                    }
                    4 -> sharedItems.randomOrNull(rng)?.let { p.library.setTitle(it.id, "t-$step") }
                    5 -> sharedItems.randomOrNull(rng)?.let { p.library.setFavorite(it.id, !it.favorite) }
                    6 -> sharedItems.randomOrNull(rng)?.let { item ->
                        sharedCols.randomOrNull(rng)?.let { p.library.moveItem(item.id, it.id) }
                    }
                    7 -> sharedItems.randomOrNull(rng)?.let { p.library.deleteItem(it.id) }
                    8 -> sharedCols.randomOrNull(rng)?.let { p.library.updateCollection(it.id, name = "Ren ${rng.nextInt(5)}") }
                    9 -> sharedCols.randomOrNull(rng)?.let { if (sharedCols.size > 1) p.library.deleteCollection(it.id) }
                    10 -> { // Toggle sign-in (with occasional delete backup on sign-out).
                        if (signedIn[i]) {
                            if (rng.nextInt(5) == 0 && net[i] != 2) {
                                p.engine.deleteAllFromDrive()
                                for (k in 0..2) if (k != i && signedIn[k]) {
                                    phones[k].device.db.transaction { ShelfSchema.clearCloud(phones[k].device.db) }
                                    phones[k].restart()
                                }
                            }
                            signedIn[i] = false
                        } else {
                            signedIn[i] = true
                            p.restart()
                        }
                    }
                    11 -> net[i] = rng.nextInt(3)
                    12 -> p.library.setAllCloud(rng.nextBoolean())
                    13 -> { // LAN sync between two devices on the same network.
                        val peers = (0..2).filter { it != i && net[it] == net[i] && net[i] != 2 }
                        peers.randomOrNull(rng)?.let { j ->
                            transfer(p.device, phones[j].device)
                            transfer(phones[j].device, p.device)
                        }
                    }
                    14 -> p.restart()
                }
                if (signedIn[i] && net[i] != 2 && rng.nextInt(2) == 0) {
                    p.sync()
                    p.files()
                }
            }

            // Settle: bring everyone online on the same network and signed in.
            clock += CloudEngine.RELAY_MS + CloudEngine.ALL_BATCH_MS + 5_000
            for (p in phones) {
                p.device.time = clock
                p.restart()
            }
            lanSync(phones[0], phones[1], phones[2])
            repeat(3) {
                clock += CloudEngine.RELAY_MS + CloudEngine.ALL_BATCH_MS + 5_000
                for (p in phones) {
                    p.device.time = clock
                    p.sync()
                    p.files()
                }
                lanSync(phones[0], phones[1], phones[2])
            }

            // End state: identical backed-up state on all 3 devices, private data never in Drive,
            // each blob stored at most once.
            assertEquals(phones[0].state(), phones[1].state(), "seed $seed: 0 vs 1")
            assertEquals(phones[0].state(), phones[2].state(), "seed $seed: 0 vs 2")
            val dump = drive.dumpStates()
            assertFalse("PrivSeed$seed" in dump, "seed $seed: private collection leaked to Drive")
            assertFalse("private-secret-$seed" in dump, "seed $seed: private item leaked to Drive")
            val blobKeys = drive.objects.values.map { it.key }.filter { it.startsWith(CloudWire.BLOB) }
            assertEquals(blobKeys.size, blobKeys.toSet().size, "seed $seed: duplicate blobs in Drive")
        }
    }
}

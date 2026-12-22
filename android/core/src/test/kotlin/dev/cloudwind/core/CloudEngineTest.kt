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
}

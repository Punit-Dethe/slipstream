package dev.cloudwind.core

import java.io.IOException
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertNull
import kotlin.test.assertTrue

class LibrarySyncTest {
    private val phone = TestDevice(1)

    /** A computer that merges with the same engine and stores files. */
    private inner class Computer(number: Int) : LibraryRemote {
        val device = TestDevice(number)
        override val id = device.id
        val blobs = HashMap<String, ByteArray>()
        var refuse: (LibraryPage) -> Boolean = { false }
        var wants = true
        var off = false
        var failAfterMerge = false
        var pushes = 0
        private var read = 0L

        override fun pull(cursor: String?): LibraryPage {
            if (off) throw CollectionsOff()
            if (cursor == null) read = 0
            val known = cursor?.substringAfter('.')?.toLong() ?: 0
            device.library.acknowledge(phone.id, known)
            val batch = device.library.changesFor(phone.id, limit = 3)
            return wire((batch?.page ?: LibraryPage(cursor = "phone.$known")).copy(
                cursor = "pc.${batch?.upTo ?: known}", full = cursor == null, more = batch?.more ?: false))
        }

        override fun push(page: LibraryPage): List<String> {
            if (off) throw CollectionsOff()
            pushes++
            if (refuse(page)) throw LibraryPageRefused()
            device.library.apply(phone.id, wire(page), remember = false)
            if (failAfterMerge) throw IOException("reply lost")
            return if (wants) page.items.mapNotNull { it.content?.v?.sha256 }.filter { it !in blobs } else emptyList()
        }

        override fun has(original: LocalOriginal) = original.sha256 in blobs
        override fun upload(original: LocalOriginal, shouldStop: () -> Boolean): Boolean {
            blobs[original.sha256] = phone.files.contents.getValue(original.path)
            return true
        }
        override fun text(item: ShelfItem, maxBytes: Int) = blobs[item.sha256]?.let(::String)
    }

    @Test fun everyComputerHasItsOwnPlaceInBothDirections() {
        val (a, b) = Computer(2) to Computer(3)
        val work = a.device.library.createCollection("Work")
        repeat(10) { a.device.library.addText(work, "text", "a$it", "pc") }
        val home = phone.library.createCollection("Home")
        phone.library.addText(home, "text", "mine", "Phone")
        val sync = LibrarySync(phone.library)
        sync.sync(a, pull = true)
        // What came from one computer is passed on to the other.
        sync.sync(b, pull = true)
        sync.sync(a, pull = true)
        assertEquals(11, phone.shown().second.size)
        assertEquals(phone.shown().second.values.toSet(), b.device.shown().second.values.toSet())
        assertEquals(phone.shown().second.values.toSet(), a.device.shown().second.values.toSet())
        // Who else has a collection is told once more, then everything is quiet.
        repeat(2) { sync.sync(b); sync.sync(a) }
        val quiet = a.pushes to b.pushes
        assertEquals(0, sync.sync(a, pull = true).pushed)
        assertEquals(0, sync.sync(b, pull = true).pushed)
        assertEquals(quiet, a.pushes to b.pushes)
    }

    @Test fun aLostReplyIsRepeatedWithoutEffect() {
        val pc = Computer(2)
        val c = phone.library.createCollection("Work")
        phone.library.addText(c, "text", "once", "Phone")
        pc.failAfterMerge = true
        val sync = LibrarySync(phone.library)
        assertFailsWith<IOException> { sync.sync(pc) }
        pc.failAfterMerge = false
        assertTrue(sync.sync(pc).pushed > 0)
        assertEquals(1, pc.device.shown().second.size)
        assertEquals(phone.library.snapshot(), pc.device.library.snapshot())
    }

    @Test fun oneUnreadableEntryDoesNotHoldBackTheOthers() {
        val pc = Computer(2)
        val c = phone.library.createCollection("Work")
        repeat(4) { phone.library.addText(c, "text", "t$it", "Phone") }
        pc.refuse = { page -> page.items.any { it.content?.v?.text == "t2" } }
        val sync = LibrarySync(phone.library)
        sync.sync(pc)
        assertEquals(setOf<Any?>("t0", "t1", "t3"), pc.device.shown().second.values.map { it[0] }.toSet())
        assertNull(phone.library.changesFor(pc.id))
    }

    @Test fun anOriginalStaysUntilOneComputerProvedThatItHasIt() {
        val pc = Computer(2)
        val bytes = ByteArray(1000) { it.toByte() }
        phone.files.contents["photo"] = bytes
        val c = phone.library.createCollection("Work")
        phone.library.addFile(c, true, "a.jpg", "image/jpeg", "photo", phone.files.inspect("photo")!!, "Phone")
        val confirmed = ArrayList<LocalOriginal>()
        val sync = LibrarySync(phone.library) { confirmed += it }
        pc.wants = false
        assertEquals(1, sync.sync(pc).filesLeft)
        assertEquals(1, phone.library.originals().size)
        pc.wants = true
        assertEquals(0, sync.sync(pc).filesLeft)
        assertEquals(listOf("photo"), confirmed.map { it.path })
        assertTrue(phone.library.originals().isEmpty())
        assertTrue(bytes.contentEquals(pc.blobs.values.single()))
    }

    @Test fun aFileInTwoItemsOutlivesOneOfThem() {
        val pc = Computer(2)
        val bytes = ByteArray(1000) { it.toByte() }
        phone.files.contents["photo"] = bytes
        val file = phone.files.inspect("photo")!!
        val items = listOf("Work", "Home").map { name ->
            phone.library.addFile(phone.library.createCollection(name), true, "a.jpg", "image/jpeg", "photo", file, "Phone")
        }
        phone.library.deleteItem(items[0])
        assertTrue(phone.library.takeAbandonedOriginals().isEmpty())
        assertEquals(items[1], phone.library.originals().single().uid)
        assertEquals(0, LibrarySync(phone.library).sync(pc).filesLeft)
        assertTrue(bytes.contentEquals(pc.blobs.values.single()))

        phone.files.contents["other"] = byteArrayOf(1)
        val only = phone.library.addFile(phone.library.createCollection("Trip"), true, "b.jpg", "image/jpeg", "other",
            phone.files.inspect("other")!!, "Phone")
        phone.library.deleteItem(only)
        assertEquals(listOf("other"), phone.library.takeAbandonedOriginals().map { it.path })
    }

    @Test fun switchedOffCollectionsLoseNothing() {
        val pc = Computer(2).apply { off = true }
        val c = phone.library.createCollection("Work")
        phone.library.addText(c, "text", "later", "Phone")
        val sync = LibrarySync(phone.library)
        assertFailsWith<CollectionsOff> { sync.sync(pc) }
        pc.off = false
        sync.sync(pc)
        assertEquals(1, pc.device.shown().second.size)
    }

    @Test fun stoppingEndsBetweenPages() {
        val pc = Computer(2)
        val c = pc.device.library.createCollection("Work")
        repeat(10) { pc.device.library.addText(c, "text", "t$it", "pc") }
        var asked = 0
        val sync = LibrarySync(phone.library)
        assertFailsWith<UploadInterrupted> { sync.sync(pc) { asked++ >= 2 } }
        val partial = phone.shown().second.size
        assertTrue(partial in 1..9)
        sync.sync(pc)
        assertEquals(10, phone.shown().second.size)
    }

    /** The service syncs two computers while a worker and the UI change and read the same database. */
    @Test fun serviceWorkerAndUiTogether() {
        val pcs = listOf(Computer(2), Computer(3))
        val shared = phone.library.createCollection("Shared")
        pcs.forEach { pc ->
            val own = pc.device.library.createCollection("From ${pc.id.last()}")
            repeat(60) { pc.device.library.addText(own, "text", "${pc.id.last()}-$it", "pc") }
        }
        // One instance for the service, one for a worker, as separate components would have.
        val service = LibrarySync(phone.library)
        val workerLibrary = SharedLibrary(phone.db, phone.files, { phone.time })
        val worker = LibrarySync(workerLibrary)
        val pool = Executors.newFixedThreadPool(6)
        val seen = java.util.concurrent.atomic.AtomicLong()
        val tasks = pcs.flatMap { pc ->
            // A computer of this test handles one request at a time, like the lock of one LibrarySync.
            listOf(service, worker).map { sync -> pool.submit { repeat(15) { synchronized(pc) { sync.sync(pc) } } } }
        } + pool.submit {
            repeat(80) { n ->
                val id = phone.library.addText(shared, "text", "ui $n", "Phone")
                phone.library.setFavorite(id, n % 2 == 0)
                if (n % 5 == 0) phone.library.deleteItem(id)
            }
        } + pool.submit {
            repeat(200) {
                val view = workerLibrary.viewSince(seen.get())
                assertTrue(view.rev >= seen.get())
                seen.set(view.rev)
            }
        }
        tasks.forEach { it.get(60, TimeUnit.SECONDS) }
        pool.shutdown()
        repeat(2) { pcs.forEach { service.sync(it) } }
        assertEquals(64 + 120, phone.shown().second.size)
        for (pc in pcs) assertEquals(phone.library.snapshot(), pc.device.library.snapshot())
    }
}

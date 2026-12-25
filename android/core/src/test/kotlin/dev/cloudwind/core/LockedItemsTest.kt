package dev.cloudwind.core

import java.io.ByteArrayOutputStream
import java.io.File
import kotlin.io.path.createTempDirectory
import kotlin.random.Random
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** docs/LOCKED_COLLECTIONS.md in the library and between devices on the same network. */
class LockedItemsTest {
    private val root = createTempDirectory("locked").toFile()
    @AfterTest fun clear() { root.deleteRecursively() }

    private fun device(number: Int) = TestDevice(number).also { it.files.root = File(root, "device-$number").apply { mkdirs() } }
    private val TestDevice.locked get() = library.locked
    private fun TestDevice.texts() = library.viewSince(0).items.mapNotNull { it.text }.sorted()
    private fun TestDevice.inside() = locked.open(OpenedBoxes()).items.mapNotNull { it.text ?: it.name }.sorted()
    private fun TestDevice.note(text: String, collection: String = "all") = library.addText(collection, "text", text, "Phone")
    private fun TestDevice.lock(collection: String) { locked.lock(collection); locked.settleCollection(collection) }
    private fun TestDevice.unlock(collection: String) { locked.removeLock(collection); locked.settleCollection(collection) }
    private fun TestDevice.later(ms: Long = LockedItems.WAIT_MS) { time += ms }
    private fun TestDevice.found(text: String) =
        db.query("SELECT item_id FROM items_fts WHERE items_fts MATCH ?", text) { it.string(0) }.size
    private fun TestDevice.file(name: String, bytes: ByteArray, mime: String = "application/pdf", collection: String = "all"): String {
        val staged = StagedFile(sha256Hex(bytes), bytes.size.toLong())
        val path = files.save(staged.sha256, bytes)
        return library.addFile(collection, mime.startsWith("image/"), name, mime, path, staged, "Phone")
    }
    private fun TestDevice.bytes(id: String) = ByteArrayOutputStream().also { locked.readFile(id, it) }.toByteArray()

    /** What anybody would find who reads the storage of this device. */
    private fun TestDevice.onDisk(text: String): List<String> {
        val tables = listOf("items", "library_fields", "library_keys", "library_previews", "items_fts", "categories", "library_vaults", "library_objects")
        val rows = tables.flatMap { table ->
            val columns = db.query("SELECT * FROM $table LIMIT 0") { }.let { db.query("SELECT name FROM pragma_table_info('$table')") { it.string(0) } }
            columns.filter { db.exists("SELECT 1 FROM $table WHERE instr(\"$it\", ?) > 0", text) }.map { "$table.$it" }
        }
        val files = files.root!!.walk().filter { it.isFile && String(it.readBytes(), Charsets.ISO_8859_1).contains(text) }.map { it.name }
        return rows + files
    }

    private fun both(a: TestDevice, b: TestDevice) = repeat(2) {
        transfer(a, b)
        transfer(b, a)
    }

    private fun files(from: TestDevice, to: TestDevice) {
        for (original in from.library.originals()) {
            val copy = File(to.files.root, "cache-" + original.sha256)
            File(original.path).copyTo(copy, overwrite = true)
            to.files.cache[original.sha256] = copy
        }
    }

    private fun wired(device: TestDevice) = libraryJson.encodeToString(LibraryPage.serializer(), device.library.snapshot())

    // ==================== Locked collections ====================

    @Test fun lockingHidesAndEncryptsOnEveryDeviceAndComesBack() {
        val (a, b) = device(1) to device(2)
        val work = a.library.createCollection("Work")
        val ideas = a.library.createCollection("Ideas")
        val id = a.note("hidden words", work)
        a.library.addToCollection(id, ideas)
        a.library.setTitle(id, "Telling title")
        a.library.setFavorite(id, true)
        a.note("other words", ideas)
        both(a, b)
        assertEquals(listOf("hidden words", "other words"), b.texts())
        a.later(1000)
        a.lock(work)
        both(a, b)
        for (device in listOf(a, b)) {
            assertEquals(listOf("other words"), device.texts())
            assertEquals(0, device.found("hidden"))
            assertTrue(device.locked.isLocked(work))
            assertTrue(device.library.viewSince(0).collections.single { it.id == work }.locked)
            assertEquals(listOf("hidden words"), device.inside())
            val item = device.locked.open(OpenedBoxes()).items.single()
            assertEquals("Telling title", item.custom_title)
            assertEquals(listOf(work), item.effectiveCategories)
            assertTrue(item.favorite && item.locked)
            for (secret in listOf("hidden", "Telling")) assertEquals(emptyList(), device.onDisk(secret))
            assertFalse("hidden" in wired(device) || "Telling" in wired(device))
        }
        b.later(2000)
        b.unlock(work)
        both(a, b)
        for (device in listOf(a, b)) {
            assertEquals(listOf("hidden words", "other words"), device.texts())
            val item = device.library.item(id)!!
            assertEquals("Telling title", item.custom_title)
            assertEquals(setOf(work, ideas), item.effectiveCategories.toSet())
            assertTrue(item.favorite && item.inAll)
            assertEquals(1, device.found("hidden"))
            assertEquals(0, device.locked.open(OpenedBoxes()).items.size)
        }
        assertEquals(a.library.snapshot().items, b.library.snapshot().items)
    }

    @Test fun filesAndLongTextsTravelEncrypted() {
        val (a, b) = device(1) to device(2)
        val work = a.library.createCollection("Work")
        val pdf = Random(1).nextBytes(FileKey.PIECE * 2 + 5)
        val file = a.file("secret-plan.pdf", pdf, collection = work)
        val picture = a.file("face.png", "picture bytes".toByteArray(), "image/png", work)
        val long = "long words ".repeat(20_000)
        val text = a.library.addText(work, "text", long, "Phone")
        val huge = "huge words ".repeat(100_000)
        val hugeText = a.library.addText(work, "text", huge, "Phone")
        a.lock(work)
        assertEquals(emptyList(), a.onDisk("secret-plan") + a.onDisk("picture bytes") + a.onDisk("long words") + a.onDisk("huge words"))
        both(a, b)
        assertFailsWith<Explained> { b.bytes(file) }.let { assertEquals(FILE_ELSEWHERE, it.message) }
        files(a, b)
        for (device in listOf(a, b)) {
            assertContentEquals(pdf, device.bytes(file))
            assertContentEquals("picture bytes".toByteArray(), device.bytes(picture))
            assertEquals("small", String(device.locked.thumbnail(picture)!!))
            assertNull(device.locked.thumbnail(file))
            assertEquals(long, device.locked.read(text)!!.text)
            assertEquals(huge, device.locked.read(hugeText)!!.text)
            val list = device.locked.open(OpenedBoxes()).items.associateBy { it.id }
            assertEquals(listOf("secret-plan.pdf", "file", pdf.size.toLong()), list.getValue(file).run { listOf(name, kind, size) })
            assertTrue(list.getValue(text).has_file && list.getValue(picture).has_thumb)
        }
        b.later(1000)
        b.unlock(work)
        both(a, b)
        assertEquals("secret-plan.pdf", a.library.item(file)!!.name)
        assertEquals(sha256Hex(pdf), a.library.item(file)!!.sha256)
        assertContentEquals(pdf, File(b.library.original(sha256Hex(pdf))!!.path).readBytes())
        assertEquals(sha256Hex(huge.toByteArray()), a.library.item(hugeText)!!.sha256)
    }

    @Test fun theSameFileInAnotherItemStays() {
        val a = device(1)
        val work = a.library.createCollection("Work")
        val bytes = "shared bytes".toByteArray()
        a.file("one.pdf", bytes, collection = work)
        a.file("two.pdf", bytes)
        a.lock(work)
        assertTrue(File(a.library.original(sha256Hex(bytes))!!.path).isFile)
        val free = a.library.viewSince(0).items.single()
        assertEquals("two.pdf", free.name)
        a.locked.protect(free.id)
        assertNull(a.library.original(sha256Hex(bytes)))
        assertEquals(emptyList(), a.onDisk("shared bytes"))
    }

    @Test fun whatAnotherDeviceAddsMeanwhileIsHiddenAtOnceAndSealedLater() {
        val (a, b) = device(1) to device(2)
        val work = a.library.createCollection("Work")
        both(a, b)
        b.later(1000)
        b.note("too late", work)
        a.later(2000)
        a.lock(work)
        transfer(b, a)
        assertEquals(emptyList(), a.texts())
        assertEquals(listOf("too late"), a.inside())
        // It waits for the other device first, and does not pass on what is about to be encrypted.
        assertFalse("too late" in wired(a))
        assertEquals(LockedItems.WAIT_MS, a.locked.settle())
        assertEquals(1, a.onDisk("too late").count { it.startsWith("library_fields") })
        a.later()
        assertNull(a.locked.settle())
        assertEquals(emptyList(), a.onDisk("too late"))
        both(a, b)
        assertEquals(emptyList(), b.texts() + b.onDisk("too late"))
        assertEquals(listOf("too late"), b.inside())
    }

    @Test fun theLockOfAnotherDeviceIsFinishedByThisOne() {
        val (a, b) = device(1) to device(2)
        val work = a.library.createCollection("Work")
        a.note("left open", work)
        both(a, b)
        a.later(1000)
        a.locked.lock(work)
        // Only the lock and the key get out before that device is switched off.
        transfer(a, b)
        b.later(2000)
        assertEquals(listOf("left open"), b.inside())
        b.locked.settle()
        b.later()
        b.locked.settle()
        assertEquals(emptyList(), b.onDisk("left open"))
        both(a, b)
        a.later(600_000)
        assertNull(a.locked.settle())
        assertEquals(emptyList(), a.onDisk("left open"))
        assertEquals(a.library.snapshot().items, b.library.snapshot().items)
        // The same for a lock that was removed.
        a.locked.removeLock(work)
        transfer(a, b)
        assertEquals(emptyList(), b.texts())
        b.later(700_000)
        b.locked.settle()
        b.later()
        b.locked.settle()
        both(a, b)
        assertEquals(listOf(listOf("left open"), listOf("left open")), listOf(a.texts(), b.texts()))
    }

    @Test fun bothDevicesSealAtTheSameTime() {
        val (a, b) = device(1) to device(2)
        val work = a.library.createCollection("Work")
        a.note("twice", work)
        both(a, b)
        a.later(1000); b.later(1000)
        a.locked.lock(work)
        transfer(a, b)
        a.locked.settleCollection(work)
        b.locked.settle(0)
        both(a, b)
        assertEquals(a.library.snapshot().items, b.library.snapshot().items)
        assertEquals(listOf("twice"), a.inside())
        assertEquals(listOf("twice"), b.inside())
        a.later(1000)
        a.unlock(work)
        both(a, b)
        assertTrue(b.library.viewSince(0).items.single().inAll)
    }

    @Test fun theKeyCanComeAfterTheContent() {
        val (a, b) = device(1) to device(2)
        val work = a.library.createCollection("Work")
        a.note("needs a key", work)
        a.lock(work)
        val page = wire(a.library.snapshot())
        val (key, rest) = page.collections.partition { it.uid == "vault" }
        b.library.apply(a.id, page.copy(cursor = "1", collections = rest))
        assertEquals(emptyList(), b.texts())
        assertTrue(b.locked.isLocked(work))
        assertFalse(b.locked.hasKey)
        assertFailsWith<Explained> { b.locked.open(OpenedBoxes()) }
        // Nothing can be added that this phone could not encrypt.
        assertFailsWith<Explained> { b.note("plain", work) }
        assertFailsWith<Explained> { b.locked.removeLock(work) }
        b.library.apply(a.id, LibraryPage(cursor = "2", collections = key))
        assertEquals(listOf("needs a key"), b.inside())
        b.note("now it can", work)
        assertEquals(listOf("needs a key", "now it can"), b.inside())
        assertEquals(emptyList(), b.onDisk("now it can"))
    }

    @Test fun theLockCanComeAfterTheContent() {
        val (a, b) = device(1) to device(2)
        val work = a.library.createCollection("Work")
        a.note("sealed first", work)
        a.lock(work)
        val page = wire(a.library.snapshot())
        // An item, then its collection without the lock, then the lock.
        b.library.apply(a.id, page.copy(collections = emptyList()))
        b.library.apply(a.id, page.copy(collections = page.collections.map { it.copy(locked = null) }, items = emptyList()))
        assertEquals(0, b.library.viewSince(0).items.size)
        b.library.apply(a.id, page)
        b.later(600_000)
        assertNull(b.locked.settle(0))
        assertEquals(listOf("sealed first"), b.inside())
        assertEquals(a.library.snapshot().items, b.library.snapshot().items)
    }

    @Test fun aKeyThatCannotBeStoredIsAskedForAgain() {
        val (a, b) = device(1) to device(2)
        val work = a.library.createCollection("Work")
        a.note("wait for it", work)
        a.lock(work)
        b.keys.broken = true
        b.library.apply(a.id, wire(a.library.snapshot()).copy(cursor = "5"))
        b.library.pulled(a.id)
        assertFalse(b.locked.hasKey)
        assertNull(b.library.cursor(a.id))
        assertFalse(wired(b).contains("vault"))
        b.keys.broken = false
        b.restart()
        b.library.apply(a.id, wire(a.library.snapshot()).copy(cursor = "5"))
        b.library.pulled(a.id)
        assertEquals("5", b.library.cursor(a.id))
        assertEquals(listOf("wait for it"), b.inside())
    }

    @Test fun aWrongKeyIsDropped() {
        val b = device(2)
        val wrong = mapOf("key:0000000000000000" to Field(base64(ByteArray(32) { 7 }), at(5)), "key:x" to Field("?", at(5)), "other" to Field("a", at(5)))
        b.library.apply("pc", LibraryPage(cursor = "1", collections = listOf(LibraryCollection("vault", vault = wrong))))
        assertFalse(b.locked.hasKey)
        assertEquals(emptyList(), b.library.viewSince(0).collections)
    }

    @Test fun twoKeysMadeApartBothOpen() {
        val (a, b) = device(1) to device(2)
        val one = a.library.createCollection("One")
        val two = b.library.createCollection("Two")
        a.note("from a", one)
        b.note("from b", two)
        a.lock(one)
        b.lock(two)
        both(a, b)
        for (device in listOf(a, b)) {
            assertEquals(listOf("from a", "from b"), device.inside())
            assertEquals(2, device.library.snapshot().collections.single { it.uid == "vault" }.vault.size)
        }
        assertEquals(a.library.vaults.forSealing()!!.id, b.library.vaults.forSealing()!!.id)
    }

    @Test fun movingInAndOut() {
        val (a, b) = device(1) to device(2)
        val work = a.library.createCollection("Work")
        val ideas = a.library.createCollection("Ideas")
        a.lock(work)
        val id = a.note("on the move", ideas)
        a.later(1000)
        a.library.moveItem(id, work)
        assertEquals(emptyList(), a.texts() + a.onDisk("on the move"))
        both(a, b)
        assertEquals(listOf("on the move"), b.inside())
        b.later(2000)
        b.library.moveItem(id, ideas)
        both(a, b)
        for (device in listOf(a, b)) {
            assertEquals(listOf("on the move"), device.texts())
            assertEquals(listOf(ideas), device.library.item(id)!!.effectiveCategories)
            // It was in All before.
            assertTrue(device.library.item(id)!!.inAll)
            assertEquals(emptyList(), device.inside())
        }
        a.later(3000)
        a.library.addToCollection(id, work)
        assertEquals(emptyList(), a.texts())
        a.library.setTitle(id, "New title")
        a.library.setText(id, "changed inside")
        assertEquals("New title" to "changed inside", a.locked.open(OpenedBoxes()).items.single().let { it.custom_title to it.text })
        assertEquals(emptyList(), a.onDisk("New title") + a.onDisk("changed inside"))
        a.library.moveItem(id, "all")
        assertEquals(listOf("changed inside"), a.texts())
        assertEquals("New title", a.library.item(id)!!.custom_title)
    }

    @Test fun theLockWinsOverAnotherPlace() {
        val (a, b) = device(1) to device(2)
        val work = a.library.createCollection("Work")
        val ideas = a.library.createCollection("Ideas")
        val id = a.note("contested", work)
        both(a, b)
        a.later(1000); b.later(1500)
        a.lock(work)
        b.library.addToCollection(id, ideas)
        both(a, b)
        for (device in listOf(a, b)) {
            assertEquals(emptyList(), device.texts())
            assertEquals(listOf("contested"), device.inside())
        }
    }

    @Test fun deletingTakesWhatIsInItAlong() {
        val (a, b) = device(1) to device(2)
        val work = a.library.createCollection("Work")
        a.note("gone with it", work)
        val single = a.note("gone alone", work)
        a.lock(work)
        both(a, b)
        b.later(1000)
        b.library.deleteItem(single)
        both(a, b)
        assertEquals(listOf("gone with it"), a.inside())
        a.later(2000)
        a.library.deleteCollection(work)
        both(a, b)
        for (device in listOf(a, b)) {
            assertEquals(emptyList(), device.library.viewSince(0).collections)
            assertEquals(emptyList(), device.texts() + device.inside())
            device.later(600_000)
            device.locked.settle()
            assertEquals(emptyList(), device.texts())
        }
    }

    @Test fun aLockedCollectionAlwaysSyncs() {
        val a = device(1)
        val private = a.library.createCollection("Mine", private = true)
        assertFailsWith<Explained> { a.locked.lock(private) }
        a.library.setShared(private, true)
        a.lock(private)
        a.library.setShared(private, false)
        assertTrue(a.library.viewSince(0).collections.single().shared)
        assertTrue(a.library.snapshot().collections.any { it.uid == private })
    }

    @Test fun aDamagedItemDoesNotHideTheOthers() {
        val a = device(1)
        val work = a.library.createCollection("Work")
        a.lock(work)
        a.note("fine", work)
        val stamp = at(a.time + 5)
        val broken = LibraryContent("locked", text = "", formats = mapOf("sealed" to base64(ByteArray(200))))
        a.library.apply("pc", LibraryPage(cursor = "1", items = listOf(LibraryItem("c".repeat(32), Field(broken, stamp), memberships = mapOf(work to Field(true, stamp))))))
        val list = a.locked.open(OpenedBoxes())
        assertEquals(listOf("fine"), list.items.map { it.text })
        assertEquals(1, list.unreadable)
        a.later()
        assertNull(a.locked.settle())
    }

    // ==================== Protected items ====================

    @Test fun protectedItemsStayWhereTheyAreAndTellNothing() {
        val (a, b) = device(1) to device(2)
        val ideas = a.library.createCollection("Ideas")
        val id = a.note("sk-very-secret", ideas)
        a.library.setTitle(id, "Test key")
        val link = a.library.addText("all", "link", "https://example.com/token", "Phone")
        val file = a.file("passport.pdf", "scanned page".toByteArray())
        both(a, b)
        a.later(1000)
        for (one in listOf(id, link, file)) a.locked.protect(one)
        both(a, b)
        files(a, b)
        for (device in listOf(a, b)) {
            val shown = device.library.viewSince(0).items.associateBy { it.id }
            assertEquals(listOf("protected_note", "protected_link", "protected_file"), listOf(id, link, file).map { shown.getValue(it).secret })
            assertEquals("Test key", shown.getValue(id).custom_title)
            assertEquals(listOf(ideas), shown.getValue(id).effectiveCategories)
            assertTrue(shown.values.all { it.text == null && it.name == null && it.url == null && it.inAll })
            assertEquals(emptyList(), listOf("very-secret", "example.com", "passport", "scanned page").flatMap { device.onDisk(it) })
            assertEquals("sk-very-secret", device.locked.read(id)!!.text)
            assertEquals("https://example.com/token", device.locked.read(link)!!.text)
            assertEquals("passport.pdf", device.locked.read(file)!!.name)
            assertEquals("scanned page", String(device.bytes(file)))
        }
        b.later(2000)
        b.library.setText(id, "sk-new")
        b.library.setTitle(id, "Newer key")
        b.locked.unprotect(link)
        b.locked.unprotect(file)
        both(a, b)
        assertEquals("sk-new", a.locked.read(id)!!.text)
        assertEquals("Newer key", a.library.item(id)!!.custom_title)
        assertEquals("https://example.com/token", a.library.item(link)!!.url)
        assertEquals("passport.pdf", a.library.item(file)!!.name)
        a.later(3000)
        a.locked.unprotect(id)
        both(a, b)
        assertEquals("sk-new", b.library.item(id)!!.text)
        assertEquals(a.library.snapshot().items, b.library.snapshot().items)
    }

    @Test fun protectedItemsJoinALockedCollectionAndLeaveItProtected() {
        val (a, b) = device(1) to device(2)
        val work = a.library.createCollection("Work")
        a.lock(work)
        val id = a.note("4111 1111")
        a.library.setTitle(id, "My card")
        a.locked.protect(id)
        both(a, b)
        a.later(1000)
        a.library.moveItem(id, work)
        both(a, b)
        for (device in listOf(a, b)) {
            assertEquals(0, device.library.viewSince(0).items.size)
            assertEquals(emptyList(), device.onDisk("My card"))
            assertEquals("My card" to "4111 1111", device.locked.open(OpenedBoxes()).items.single().let { it.custom_title to it.text })
        }
        b.later(2000)
        b.unlock(work)
        both(a, b)
        for (device in listOf(a, b)) {
            val item = device.library.item(id)!!
            assertEquals(listOf("My card", "protected_note", null, true), listOf(item.custom_title, item.secret, item.text, item.inAll))
            assertEquals("4111 1111", device.locked.read(id)!!.text)
        }
    }

    @Test fun theTitleOfAProtectedItemDoesNotLeaveFromALockedCollection() {
        val a = device(1)
        val work = a.library.createCollection("Work")
        val id = a.note("value", work)
        a.library.setTitle(id, "Bank code")
        a.locked.protect(id)
        a.locked.lock(work)
        assertFalse("Bank code" in wired(a))
        a.locked.settleCollection(work)
        assertTrue(a.library.snapshot().items.single().title!!.v == null)
        a.library.moveItem(id, "all")
        assertEquals("Bank code", a.library.item(id)!!.custom_title)
    }

    @Test fun protectWhileOfflineAndAnEditElsewhere() {
        val (a, b) = device(1) to device(2)
        val id = a.note("plain")
        both(a, b)
        a.later(1000)
        a.locked.protect(id)
        b.later(500)
        b.library.setText(id, "edited earlier")
        b.library.setTitle(id, "Title of b")
        both(a, b)
        for (device in listOf(a, b)) {
            assertEquals("protected_note", device.library.item(id)!!.secret)
            assertEquals("Title of b", device.library.item(id)!!.custom_title)
            assertEquals("plain", device.locked.read(id)!!.text)
            assertEquals(emptyList(), device.onDisk("edited earlier"))
        }
        assertEquals(a.library.snapshot().items, b.library.snapshot().items)
    }

    @Test fun aFileThatIsNotHereCannotBeProtectedYet() {
        val (a, b) = device(1) to device(2)
        val file = a.file("far.pdf", "far away".toByteArray())
        both(a, b)
        assertEquals(FILE_ELSEWHERE, assertFailsWith<Explained> { b.locked.protect(file) }.message)
        assertEquals("far.pdf", b.library.item(file)!!.name)
        files(a, b)
        b.locked.protect(file)
        assertEquals("protected_file", b.library.item(file)!!.secret)
        assertEquals(emptyList(), b.onDisk("far away"))
    }

    @Test fun anUnknownKindOfSecretIsKept() {
        val a = device(1)
        val id = a.note("x")
        a.locked.protect(id)
        val item = a.library.snapshot().items.single()
        val b = device(2)
        val content = item.content!!.let { Field(it.v.copy(secret = "new_kind"), it.t) }
        b.library.apply(a.id, LibraryPage(cursor = "1", items = listOf(item.copy(content = content))))
        assertEquals("new_kind", b.library.item(id)!!.secret)
        assertEquals("new_kind", b.library.snapshot().items.single().content!!.v.secret)
    }

    // ==================== Computers with an older version, copies, upgrades ====================

    private class OldComputer(override val id: String) : LibraryRemote {
        var updated = false
        val taken = ArrayList<LibraryPage>()
        override fun pull(cursor: String?) = LibraryPage(cursor = cursor ?: "1")
        override fun push(page: LibraryPage): List<String> {
            if (!updated && (page.collections.any { it.uid == "vault" } || page.items.any { it.content?.v?.kind == "locked" })) throw LibraryPageRefused()
            taken += page
            return emptyList()
        }
        override fun has(original: LocalOriginal) = false
        override fun upload(original: LocalOriginal, shouldStop: () -> Boolean) = false
        override fun text(item: ShelfItem, maxBytes: Int): String? = null
    }

    @Test fun anOlderComputerIsToldAgainAfterItsUpdate() {
        val a = device(1)
        val work = a.library.createCollection("Work")
        a.note("in there", work)
        a.note("ordinary")
        a.lock(work)
        val pc = OldComputer("p".repeat(64))
        LibrarySync(a.library).sync(pc)
        assertEquals(listOf("ordinary"), pc.taken.flatMap { it.items }.mapNotNull { it.content?.v?.text })
        pc.updated = true
        pc.taken.clear()
        LibrarySync(a.library).sync(pc)
        val told = pc.taken.drop(1)
        assertEquals(setOf("vault", work), told.flatMap { it.collections }.map { it.uid }.toSet())
        assertEquals(2, told.flatMap { it.items }.size)
        pc.taken.clear()
        LibrarySync(a.library).sync(pc)
        assertEquals(0, pc.taken.size)
    }

    @Test fun aSavedCopyBringsThemBackOnTheSamePhoneOnly() {
        val a = device(1)
        val work = a.library.createCollection("Work")
        a.note("in the copy", work)
        val file = a.file("plan.pdf", "file in the copy".toByteArray(), collection = work)
        a.lock(work)
        val secret = a.note("sk-copied")
        a.locked.protect(secret)
        val zip = ByteArrayOutputStream()
        LibraryArchive.export(a.db, a.library.originals().associate { it.sha256 to File(it.path) }, zip)
        fun restore(device: TestDevice) = LibraryArchive.restore(
            device.db, device.files, device.id.takeLast(16), zip.toByteArray().inputStream(), File(root, "restore"), device.time, device.keys,
        )
        a.db.transaction { ShelfSchema.clear(a.db) }
        assertFalse(a.locked.hasKey)
        assertEquals(0, a.library.viewSince(0).items.size)
        restore(a)
        a.restart()
        assertEquals(listOf("in the copy", "plan.pdf"), a.inside())
        assertEquals("file in the copy", String(a.bytes(file)))
        assertEquals("sk-copied", a.locked.read(secret)!!.text)
        assertEquals(listOf(secret), a.library.viewSince(0).items.map { it.id })
        val other = device(2)
        restore(other)
        assertFalse(other.locked.hasKey)
        assertTrue(other.locked.isLocked(work))
        assertEquals("protected_note", other.library.item(secret)!!.secret)
        both(a, other)
        assertEquals(listOf("in the copy", "plan.pdf"), other.inside())
    }

    @Test fun nothingReadableStaysInTheDatabaseFile() {
        val file = File(root, "shelf.db")
        TestDb("jdbc:sqlite:${file.path}").use { db ->
            db.query("PRAGMA journal_mode = WAL") { it.string(0) }
            db.query("PRAGMA secure_delete = ON") { it.long(0) }
            db.transaction { ShelfSchema.create(db) }
            val library = SharedLibrary(db, TestFiles(), { 1_900_000_000_000 }, TestWrap(1))
            library.identify("1".repeat(16), "a".repeat(32))
            val work = library.createCollection("Work")
            library.addText(work, "text", "zebrafish quokka " + "words ".repeat(4000), "Phone")
            library.locked.tidy()
            fun traces() = root.listFiles()!!.filter { it.name.startsWith("shelf.db") }
                .count { String(it.readBytes(), Charsets.ISO_8859_1).contains("zebrafish") }
            assertTrue(traces() > 0)
            library.locked.lock(work)
            library.locked.settleCollection(work)
            library.locked.tidy()
            assertEquals(0, traces())
        }
    }

    @Test fun aKeyThatTheSystemLostComesAgain() {
        val (a, b) = device(1) to device(2)
        val work = a.library.createCollection("Work")
        a.note("inside", work)
        a.lock(work)
        both(a, b)
        b.locked.checkKeys()
        assertFalse(b.library.keysMissing)
        b.db.run("UPDATE library_vaults SET key = 'of another keystore'")
        assertFailsWith<Explained> { b.locked.open(OpenedBoxes()) }
        b.locked.checkKeys()
        assertTrue(b.library.keysMissing)
        b.library.apply(a.id, a.library.snapshot())
        assertEquals(listOf("inside"), b.inside())
        assertFalse(b.library.keysMissing)
    }

    @Test fun anUpgradedPhoneReadsEverythingOnceMore() {
        val db = TestDb()
        val now = TestDevice(1)
        val old = now.library.createCollection("Work")
        now.library.apply("pc", LibraryPage(cursor = "7"))
        // Back to what the last version had.
        for (sql in listOf("DROP TABLE library_vaults", "DROP TABLE library_locked", "DROP TABLE library_refused",
            "ALTER TABLE categories RENAME TO c", "CREATE TABLE categories AS SELECT id, name, color, sort_order, updated, exclude_from_all, match_name, view_rev FROM c", "DROP TABLE c",
        )) now.db.run(sql)
        val columns = now.db.query("SELECT name FROM pragma_table_info('items')") { it.string(0) }.filter { it != "secret" }.joinToString()
        now.db.run("CREATE TABLE i AS SELECT $columns FROM items")
        now.db.run("DROP TABLE items")
        now.db.run("ALTER TABLE i RENAME TO items")
        now.db.transaction { ShelfSchema.upgrade(now.db, 10) }
        assertNull(now.library.cursor("pc"))
        assertFalse(now.library.viewSince(0).collections.single { it.id == old }.locked)
        db.close()
    }
}

package dev.cloudwind.core

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** The earlier mirror of one computer, its queued edits, and that computer's own collections. */
class LibraryAdoptionTest {
    private val db = TestDb()
    private val files = TestFiles()
    private var time = 1_900_000_000_000
    private val library = SharedLibrary(db, files, { time })
    private val me = "f".repeat(64)
    private val pc = "c".repeat(64)
    private val other = "d".repeat(64)
    private val ideas = "1a".repeat(16)
    private val work = "2b".repeat(16)

    /** Version 5 as released, from before the library existed. */
    private val version5 = listOf(
        "CREATE TABLE sync_meta (key TEXT PRIMARY KEY, value TEXT)",
        """CREATE TABLE categories (id TEXT PRIMARY KEY, name TEXT NOT NULL, color TEXT, sort_order INTEGER NOT NULL DEFAULT 0,
            updated INTEGER NOT NULL DEFAULT 0, exclude_from_all INTEGER NOT NULL DEFAULT 0)""",
        """CREATE TABLE items (id TEXT PRIMARY KEY, category TEXT NOT NULL, kind TEXT NOT NULL, text TEXT, title TEXT, custom_title TEXT,
            url TEXT, color TEXT, name TEXT, mime TEXT, size INTEGER NOT NULL DEFAULT 0, favorite INTEGER NOT NULL DEFAULT 0, source TEXT,
            created INTEGER NOT NULL DEFAULT 0, updated INTEGER NOT NULL DEFAULT 0, has_file INTEGER NOT NULL DEFAULT 0,
            has_thumb INTEGER NOT NULL DEFAULT 0, has_rich INTEGER NOT NULL DEFAULT 0, rich_html TEXT, sha256 TEXT)""",
        "CREATE TABLE item_categories (item_id TEXT NOT NULL, category_id TEXT NOT NULL, sort_idx INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (item_id, category_id))",
        "CREATE VIRTUAL TABLE items_fts USING fts4(item_id, content, tokenize=unicode61)",
        """CREATE TABLE pending_ops (id INTEGER PRIMARY KEY AUTOINCREMENT, op_type TEXT NOT NULL, client_id TEXT, target_id TEXT, category_id TEXT,
            add_category_id TEXT, remove_category_id TEXT, kind TEXT, text TEXT, name TEXT, mime TEXT, size INTEGER NOT NULL DEFAULT 0, color TEXT,
            favorite INTEGER, staged_path TEXT, created_at INTEGER NOT NULL, state TEXT NOT NULL DEFAULT 'pending', quarantine_reason TEXT,
            error_message TEXT, retry_count INTEGER NOT NULL DEFAULT 0)""",
        "CREATE TABLE recent_categories (category_id TEXT PRIMARY KEY, used_at INTEGER NOT NULL)",
    )

    private fun id(n: Int) = "it-$n-0123456789ab"

    private fun item(n: Int, text: String, vararg collections: String) {
        db.run("INSERT INTO items(id, category, kind, text, source, created, updated) VALUES (?, ?, 'text', ?, 'Chrome', ?, ?)",
            id(n), collections[0], text, time - 50_000 + n, time - 50_000 + n)
        collections.forEachIndexed { index, collection -> db.run("INSERT INTO item_categories VALUES (?, ?, ?)", id(n), collection, index) }
        db.run("INSERT INTO items_fts(item_id, content) VALUES (?, ?)", id(n), text)
    }

    private fun op(type: String, at: Long, vararg values: Pair<String, Any?>) {
        db.run("INSERT INTO pending_ops(op_type, created_at${values.joinToString("") { ", " + it.first }}) VALUES (?, ?${", ?".repeat(values.size)})",
            type, at, *values.map { it.second }.toTypedArray())
    }

    private fun mirror() {
        version5.forEach { db.run(it) }
        db.run("INSERT INTO sync_meta VALUES ('cursor', 'old.cursor')")
        db.run("INSERT INTO categories(id, name, color, sort_order) VALUES ('cat-1', 'Ideas', '#112233', 0), ('cat-2', 'Work', NULL, 1)")
        db.run("INSERT INTO recent_categories VALUES ('cat-1', 5)")
        item(1, "one", "cat-1")
        item(2, "two", "cat-1", "cat-2")
        item(3, "three", "cat-2")
    }

    private fun upgrade() = db.transaction { ShelfSchema.upgrade(db, 5) }

    private fun told(n: Int, text: String, stamped: Long, vararg within: String, uid: String = id(n)): LibraryItem {
        val t = at(stamped)
        val content = LibraryContent("text", text)
        return LibraryItem(uid, Field(content, t), Field(null, t), Field(false, t), within.associateWith { Field(true, t) }, Field(false, t),
            origin = "pc", app = "Chrome", created = time - 50_000 + n, metaStamp = t, keys = within.map { matchKey(it, content)!! })
    }

    private fun all(stamped: Long) =
        listOf(told(1, "one", stamped, ideas), told(2, "two", stamped, ideas, work), told(3, "three", stamped, work))

    /** The computer's library, stamped when it was updated, possibly after edits were queued here. */
    private fun computer(stamped: Long, names: Map<String, String> = mapOf(ideas to "Ideas", work to "Work"), items: List<LibraryItem> = all(stamped)): LibraryPage {
        val t = at(stamped)
        return LibraryPage(cursor = "pc.1", full = true, items = items, collections = names.entries.mapIndexed { index, (uid, name) ->
            LibraryCollection(uid, Field(name, t), Field(if (uid == ideas) "#112233" else null, t), Field(index.toLong(), t), Field(false, t),
                keys = listOf(normalizedName(name)), sources = mapOf("e".repeat(32) to uid))
        })
    }

    private fun receive(page: LibraryPage, peer: String = pc) {
        library.apply(peer, wire(page))
        library.pulled(peer)
    }

    private fun shown(): Map<String?, Set<String?>> = library.viewSince(0).let { view ->
        val names = view.collections.associate { it.id to it.name }
        view.items.associate { it.text to it.effectiveCategories.map(names::get).toSet() }
    }

    private val unchanged = mapOf<String?, Set<String?>>("one" to setOf("Ideas"), "two" to setOf("Ideas", "Work"), "three" to setOf("Work"))

    @Test fun theUpgradeKeepsTheListsAndEqualsANewDatabase() {
        mirror()
        upgrade()
        assertFalse(library.active)
        assertEquals(unchanged, shown())
        assertEquals(listOf(id(2)), db.query("SELECT i.id FROM items_fts f JOIN items i ON i.rowid = f.docid WHERE items_fts MATCH 'two'") { it.string(0) })
        val fresh = TestDb().also { ShelfSchema.create(it) }
        fun tables(of: SqlDb) = of.query("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name") { it.string(0) }
            .associateWith { table -> of.query("SELECT name FROM pragma_table_info('$table') ORDER BY name") { it.string(0) } }
        assertEquals(tables(fresh), tables(db))
    }

    @Test fun theMirrorMeetsItsComputerWithoutDuplicates() {
        mirror()
        upgrade()
        library.activate(me, "Phone", pc)
        assertEquals(unchanged, shown())
        assertEquals(library.viewSince(0).collections.single { it.name == "Ideas" }.id, db.first("SELECT category_id FROM recent_categories") { it.string(0) })
        // Nothing from the copy is told to anyone before that computer was read.
        assertNull(library.changesFor(pc))
        assertNull(library.cursor(pc))
        receive(computer(time))
        assertEquals(unchanged, shown())
        assertEquals(2, library.viewSince(0).collections.size)
        assertEquals(setOf(id(1), id(2), id(3)), library.viewSince(0).items.map { it.id }.toSet())
        assertEquals(1, db.query("SELECT 1 FROM recent_categories r JOIN categories c ON c.id = r.category_id") { true }.size)
        assertNull(library.mirrorSource)
    }

    @Test fun aListShownDuringTheMoveStillWorks() {
        mirror()
        op("create_cat", time - 10_000, "client_id" to "c1", "name" to "New")
        upgrade()
        library.activate(me, "Phone", pc)
        library.addText("cat-1", "text", "late", "Phone")
        library.addText("pending:c1", "text", "later", "Phone")
        library.updateCollection("cat-2", "Office", null)
        assertEquals(setOf("Ideas"), shown()["late"])
        assertEquals(setOf("New"), shown()["later"])
        assertEquals(setOf("Office"), shown()["three"])
        receive(computer(time - 90_000))
        assertTrue(library.hasCollection("cat-1"))
        assertFalse(library.hasCollection("cat-9"))
        library.addText("cat-1", "text", "after", "Phone")
        assertEquals(setOf("Ideas"), shown()["after"])
        assertEquals(setOf("Office"), shown()["three"])
        // The earlier ids mean nothing to others.
        val told = wire(library.changesFor(pc)!!.page)
        assertTrue(told.collections.flatMap { it.aliases }.none { it.startsWith("cat-") || it.startsWith("pending") })
    }

    @Test fun whatTheComputerNoLongerHasDisappears() {
        mirror()
        upgrade()
        library.activate(me, "Phone", pc)
        receive(computer(time, mapOf(ideas to "Ideas"), listOf(told(1, "one", time, ideas))))
        assertEquals(mapOf<String?, Set<String?>>("one" to setOf("Ideas")), shown())
        assertEquals(1, library.viewSince(0).collections.size)
        assertEquals(listOf(id(1)), library.snapshot().items.map { it.uid })
    }

    /** The computer stamps all it has when it is updated, which can be before or after the edits were made. */
    @Test fun queuedEditsMadeAfterTheComputerWasUpdated() = queuedEdits(time - 90_000)
    @Test fun queuedEditsMadeBeforeTheComputerWasUpdated() = queuedEdits(time - 1_000)

    private fun queuedEdits(stamped: Long) {
        mirror()
        val staged = "staged/file"
        files.contents[staged] = ByteArray(10) { it.toByte() }
        val long = "long ".repeat(20_000)
        op("create_cat", time - 10_000, "client_id" to "c1", "name" to "New", "color" to "#445566")
        op("add_text", time - 9_000, "client_id" to "t1", "category_id" to "pending:c1", "kind" to "link", "text" to "https://example.org/x")
        op("add_text", time - 8_900, "client_id" to "t2", "category_id" to "cat-2", "kind" to "text", "text" to long)
        op("add_file", time - 8_800, "client_id" to "f1", "category_id" to "cat-1", "kind" to "image", "name" to "a.png", "mime" to "image/png",
            "size" to 10, "staged_path" to staged)
        op("update_item", time - 8_000, "target_id" to id(1), "favorite" to 1)
        op("update_item", time - 7_000, "target_id" to id(2), "remove_category_id" to "cat-2")
        op("update_item", time - 6_500, "target_id" to id(1), "category_id" to "cat-2")
        op("delete_item", time - 6_000, "target_id" to id(3))
        op("update_cat", time - 5_000, "target_id" to "cat-1", "name" to "Thoughts", "color" to "#445566")
        op("add_text", time - 4_000, "client_id" to "t3", "category_id" to "cat-gone", "kind" to "text", "text" to "lost collection")
        upgrade()
        library.activate(me, "Phone", pc)
        assertEdited(long)
        // Only the edit without a collection still needs a decision.
        assertEquals(listOf("t3" to "category_unavailable"),
            db.query("SELECT client_id, quarantine_reason FROM pending_ops WHERE state = 'quarantined'") { it.string(0) to it.string(1) })
        assertEquals(1L, db.first("SELECT count(*) FROM pending_ops") { it.long(0) })
        assertEquals(setOf(staged, "text/" + sha256Hex(long.toByteArray())), db.query("SELECT path FROM library_files") { it.string(0) }.toSet())
        assertEquals(time - 8_000, Stamps.clock(library.snapshot().items.single { it.uid == id(1) }.favorite!!.t)!!.millis)

        receive(computer(stamped))
        assertEdited(long)
        assertEquals(3, library.viewSince(0).collections.size)

        // The computer gets exactly the edits, under its own ids.
        val there = TestDevice(3, time)
        there.library.apply("self", computer(stamped), remember = false)
        while (true) {
            val batch = library.changesFor(pc) ?: break
            there.library.apply("phone", wire(batch.page), remember = false)
            library.acknowledge(pc, batch.upTo)
        }
        val (mine, theirs) = library.viewSince(0) to there.library.viewSince(0)
        assertEquals(mine.collections.associate { it.id to it.name }, theirs.collections.associate { it.id to it.name })
        assertEquals(mine.items.associate { it.id to it.effectiveCategories.toSet() }, theirs.items.associate { it.id to it.effectiveCategories.toSet() })
    }

    private fun assertEdited(long: String) {
        val view = library.viewSince(0)
        val names = view.collections.associate { it.id to it.name }
        assertEquals(setOf("New", "Thoughts", "Work"), names.values.toSet())
        assertEquals("#445566", view.collections.single { it.name == "Thoughts" }.color)
        val items = view.items.associateBy { it.text ?: it.name }
        val beginning = long.take(4000)
        assertEquals(setOf<String?>("one", "two", "https://example.org/x", beginning, "a.png"), items.keys)
        fun within(key: String) = items.getValue(key).effectiveCategories.map(names::get)
        assertEquals(listOf<String?>("Work"), within("one"))
        assertTrue(items.getValue("one").favorite)
        assertEquals(listOf<String?>("Thoughts"), within("two"))
        assertEquals(listOf<String?>("New"), within("https://example.org/x"))
        assertEquals(listOf<String?>("Work"), within(beginning))
        assertEquals(listOf<String?>("Thoughts"), within("a.png"))
        assertEquals("Phone", items.getValue("a.png").source)
        assertEquals(time - 8_800, items.getValue("a.png").created)
        assertTrue(items.getValue(beginning).has_file)
    }

    @Test fun aRealLaterChangeOnTheComputerStillWins() {
        mirror()
        op("update_cat", time - 9_000, "target_id" to "cat-1", "name" to "Thoughts")
        op("delete_item", time - 8_000, "target_id" to id(1))
        op("update_item", time - 7_000, "target_id" to id(2), "favorite" to 1)
        upgrade()
        library.activate(me, "Phone", pc)
        val before = time - 90_000
        val later = at(time - 1_000)
        val page = computer(before, items = listOf(
            told(1, "one", before, ideas).copy(title = Field("edited there", later)),
            told(2, "two", before, ideas, work).copy(favorite = Field(false, later)),
            told(3, "three", before, work),
        ))
        receive(page.copy(collections = page.collections.map { if (it.uid == ideas) it.copy(color = Field("#999999", later)) else it }))
        val view = library.viewSince(0)
        assertEquals("Thoughts", view.collections.single { it.color == "#999999" }.name)
        assertEquals("edited there", view.items.single { it.id == id(1) }.custom_title)
        // The star there is what this phone had seen, so the edit here is the last change of it.
        assertTrue(view.items.single { it.id == id(2) }.favorite)
    }

    @Test fun clipsThatCameFromAnotherDeviceAreRecognizedByTheirContent() {
        mirror()
        op("delete_item", time - 5_000, "target_id" to id(3))
        upgrade()
        library.activate(me, "Phone", pc)
        // On that computer these have another identity than the number the phone knew.
        val foreign = "9".repeat(32)
        val gone = "8".repeat(32)
        val stamped = time - 1_000
        receive(computer(stamped, items = listOf(
            told(1, "one", stamped, ideas, uid = foreign), told(2, "two", stamped, ideas, work), told(3, "three", stamped, work, uid = gone),
        )))
        assertEquals(unchanged - "three", shown())
        assertEquals(foreign, library.canonicalItem(id(1)))
        assertTrue(library.snapshot().items.single { it.uid == gone }.deleted!!.v)
    }

    @Test fun anotherComputerDoesNotDecideAboutTheMirror() {
        mirror()
        op("add_text", time - 5_000, "client_id" to "t", "category_id" to "cat-1", "kind" to "text", "text" to "new here")
        upgrade()
        library.activate(me, "Phone", pc)
        receive(LibraryPage(cursor = "x.1"), peer = other)
        assertEquals(4, shown().size)
        val told = library.changesFor(other)!!.page
        assertEquals(listOf<String?>("new here"), told.items.map { it.content!!.v.text })
        assertEquals(1, told.collections.size)
        receive(computer(time - 90_000))
        assertEquals(4, shown().size)
        assertEquals(2, library.viewSince(0).collections.size)
    }

    @Test fun withoutThatComputerEverythingIsContributed() {
        mirror()
        op("update_item", time - 5_000, "target_id" to id(1), "favorite" to 1)
        upgrade()
        library.activate(me, "Phone", null)
        val page = library.changesFor(pc)!!.page
        assertEquals(2, page.collections.size)
        assertEquals(3, page.items.size)
        assertEquals(1L, Stamps.clock(page.items.first().content!!.t)!!.millis)
    }

    @Test fun aComputerThatIsNotAmongTheDevicesReleasesTheMirror() {
        mirror()
        upgrade()
        library.activate(me, "Phone", pc)
        assertNull(library.changesFor(other))
        library.mirrorSourceGone()
        assertEquals(3, library.changesFor(other)!!.page.items.size)
        assertEquals(unchanged, shown())
    }

    @Test fun shortenedTextIsShownButNotTold() {
        mirror()
        db.run("UPDATE items SET has_file = 1, size = 90000, text = 'beginning' WHERE id = ?", id(1))
        op("update_item", time - 5_000, "target_id" to id(1), "favorite" to 1)
        upgrade()
        library.activate(me, "Phone", null)
        assertEquals("beginning", library.item(id(1))!!.text)
        assertTrue(library.item(id(1))!!.has_file)
        assertTrue(library.changesFor(pc)!!.page.items.none { it.uid == id(1) })
    }

    @Test fun activatingAgainOnlyChangesTheIdentity() {
        mirror()
        upgrade()
        library.activate(me, "Phone", pc)
        val before = library.viewSince(0)
        library.activate("a".repeat(64), "Phone", other)
        assertEquals(before.items, library.viewSince(0).items)
        assertEquals(pc, library.mirrorSource)
        val uid = library.createCollection("Next")
        assertEquals("a".repeat(16), library.snapshot().collections.single { it.uid == uid }.name!!.t.takeLast(16))
        assertNotNull(library.item(id(1)))
    }
}

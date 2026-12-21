package dev.cloudwind.app

import android.app.Application
import android.content.Context
import android.database.sqlite.SQLiteDatabase
import java.io.File
import java.util.concurrent.Callable
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config
import org.robolectric.annotation.SQLiteMode

/** The phone database on Android's SQLite classes: the upgrade from the released version, joining, and shared use. */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [30], application = Application::class, manifest = Config.NONE)
@SQLiteMode(SQLiteMode.Mode.NATIVE)
class PhoneDatabaseTest {
    private val ctx: Context get() = RuntimeEnvironment.getApplication()
    private val me = "f".repeat(64)
    private val pc = "c".repeat(64)
    private val time = 1_900_000_000_000

    @Before fun fresh() = forget()
    @After fun forget() {
        val field = ShelfDb::class.java.getDeclaredField("instance").apply { isAccessible = true }
        (field.get(null) as ShelfDb?)?.close()
        field.set(null, null)
        ctx.deleteDatabase("shelf.db")
    }

    /** Version 5 as released, with three clips and edits that were queued while the PC was away. */
    private fun released(staged: File? = null) {
        val path = ctx.getDatabasePath("shelf.db").apply { parentFile!!.mkdirs() }
        SQLiteDatabase.openOrCreateDatabase(path, null).use { db ->
            for (table in listOf(
                "CREATE TABLE sync_meta (key TEXT PRIMARY KEY, value TEXT)",
                "CREATE TABLE categories (id TEXT PRIMARY KEY, name TEXT NOT NULL, color TEXT, sort_order INTEGER NOT NULL DEFAULT 0, updated INTEGER NOT NULL DEFAULT 0, exclude_from_all INTEGER NOT NULL DEFAULT 0)",
                "CREATE TABLE items (id TEXT PRIMARY KEY, category TEXT NOT NULL, kind TEXT NOT NULL, text TEXT, title TEXT, custom_title TEXT, url TEXT, color TEXT, name TEXT, mime TEXT, size INTEGER NOT NULL DEFAULT 0, favorite INTEGER NOT NULL DEFAULT 0, source TEXT, created INTEGER NOT NULL DEFAULT 0, updated INTEGER NOT NULL DEFAULT 0, has_file INTEGER NOT NULL DEFAULT 0, has_thumb INTEGER NOT NULL DEFAULT 0, has_rich INTEGER NOT NULL DEFAULT 0, rich_html TEXT, sha256 TEXT)",
                "CREATE INDEX items_category ON items(category)",
                "CREATE INDEX items_kind ON items(kind)",
                "CREATE INDEX items_fav ON items(favorite)",
                "CREATE INDEX items_created ON items(created DESC)",
                "CREATE TABLE item_categories (item_id TEXT NOT NULL, category_id TEXT NOT NULL, sort_idx INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (item_id, category_id))",
                "CREATE INDEX item_categories_cat ON item_categories(category_id)",
                "CREATE VIRTUAL TABLE items_fts USING fts4(item_id, content, tokenize=unicode61)",
                "CREATE TABLE pending_ops (id INTEGER PRIMARY KEY AUTOINCREMENT, op_type TEXT NOT NULL, client_id TEXT, target_id TEXT, category_id TEXT, add_category_id TEXT, remove_category_id TEXT, kind TEXT, text TEXT, name TEXT, mime TEXT, size INTEGER NOT NULL DEFAULT 0, color TEXT, favorite INTEGER, staged_path TEXT, created_at INTEGER NOT NULL, state TEXT NOT NULL DEFAULT 'pending', quarantine_reason TEXT, error_message TEXT, retry_count INTEGER NOT NULL DEFAULT 0)",
                "CREATE TABLE recent_categories (category_id TEXT PRIMARY KEY, used_at INTEGER NOT NULL)",
            )) db.execSQL(table)
            db.execSQL("INSERT INTO sync_meta VALUES ('cursor', 'old.cursor')")
            db.execSQL("INSERT INTO categories(id, name, color, sort_order) VALUES ('cat-1', 'Ideas', '#112233', 0), ('cat-2', 'Work', NULL, 1)")
            db.execSQL("INSERT INTO recent_categories VALUES ('cat-1', 5)")
            listOf("one" to "cat-1", "two" to "cat-1", "three" to "cat-2").forEachIndexed { n, (text, category) ->
                val id = "it-$n-0123456789ab"
                db.execSQL("INSERT INTO items(id, category, kind, text, created, updated) VALUES (?, ?, 'text', ?, ?, ?)",
                    arrayOf<Any>(id, category, text, time - 50_000 + n, time - 50_000 + n))
                db.execSQL("INSERT INTO item_categories VALUES (?, ?, 0)", arrayOf(id, category))
                db.execSQL("INSERT INTO items_fts(item_id, content) VALUES (?, ?)", arrayOf(id, text))
            }
            db.execSQL("INSERT INTO pending_ops(op_type, client_id, category_id, kind, text, created_at) VALUES ('add_text', 'c-1', 'cat-1', 'text', 'queued note', ?)", arrayOf<Any>(time - 9_000))
            db.execSQL("INSERT INTO pending_ops(op_type, target_id, favorite, created_at) VALUES ('update_item', 'it-0-0123456789ab', 1, ?)", arrayOf<Any>(time - 8_000))
            db.execSQL("INSERT INTO pending_ops(op_type, target_id, created_at) VALUES ('delete_item', 'it-2-0123456789ab', ?)", arrayOf<Any>(time - 7_000))
            staged?.let {
                db.execSQL("INSERT INTO pending_ops(op_type, client_id, category_id, kind, name, mime, size, staged_path, created_at) VALUES ('add_file', 'c-2', 'cat-2', 'file', 'plan.pdf', 'application/pdf', ?, ?, ?)",
                    arrayOf<Any>(it.length(), it.path, time - 6_000))
            }
            db.version = 5
        }
    }

    private fun ShelfDb.shown() = readEffectiveMirror().items.values.associate { (it.text ?: it.name) to it.favorite }

    @Test fun theReleasedDatabaseIsUpgradedWithItsQueuedEdits() {
        val staged = File(ShelfCache.stageDir(ctx), "queued.bin").apply { writeBytes(ByteArray(3_000) { it.toByte() }) }
        released(staged)
        val db = ShelfDb(ctx)
        val expected = mapOf("one" to true, "two" to false, "queued note" to false, "plan.pdf" to false)
        assertFalse(db.library.active)
        assertEquals(expected, db.shown())
        assertEquals(4, db.pendingCount())
        assertEquals("old.cursor", db.cursor)
        assertEquals(setOf("it-1-0123456789ab"), db.searchItemIds("two"))

        db.joinLibrary(me, pc)
        db.joinLibrary(me, pc)
        assertTrue(db.library.active)
        assertEquals(0, db.pendingCount())
        assertEquals(expected, db.shown())
        assertEquals(1, db.searchItemIds("queued")!!.size)
        assertEquals(listOf("Ideas", "Work"), db.collectionSizes().first.map { it.name })
        assertEquals(listOf(3, 1), db.collectionSizes().let { (all, sizes) -> all.map { sizes[it.id] } })
        assertEquals(setOf(db.collectionSizes().first.first().id), db.recentCategoryOrder().keys)
        // The queued file waits here until a computer has confirmed it.
        val original = db.library.originals().single()
        assertEquals(3_000, original.size)
        assertTrue(File(original.path).isFile)

        // Everything is still there after a restart.
        db.close()
        ShelfDb::class.java.getDeclaredField("instance").apply { isAccessible = true }.set(null, null)
        assertEquals(expected, ShelfDb(ctx).shown())
        assertTrue(ShelfDb(ctx).library.active)
    }

    @Test fun actionsApplyAtOnceAndAreWaitingForAComputer() {
        val db = ShelfDb(ctx)
        db.joinLibrary(me, null)
        val ideas = db.enqueueCreateCategory("Ideas", "#112233")
        val work = db.enqueueCreateCategory("Work")
        val note = db.enqueueAddTextItem(ideas, "text", "note")
        val revision = db.library.viewSince(0).rev
        db.enqueueUpdateItem(note, favorite = true, addCategoryId = work)
        val change = db.library.viewSince(revision)
        assertFalse(change.full)
        assertEquals(listOf(note), change.items.map { it.id })
        assertEquals(setOf(ideas, work), change.items.single().effectiveCategories.toSet())
        assertTrue(change.items.single().favorite)
        assertEquals(3, db.unsentCount)
        val batch = db.library.changesFor(pc)!!
        db.library.acknowledge(pc, batch.upTo)
        assertEquals(0, db.unsentCount)
        assertNull(db.library.changesFor(pc))
        db.enqueueDeleteItem(note)
        assertEquals(setOf(note), db.library.viewSince(change.rev).removedItems.keys)
        assertNotNull(db.library.changesFor(pc))
    }

    @Test fun theCollectionSwitchesAreKeptAndShownOnAndroidsDatabase() {
        released()
        val db = ShelfDb(ctx)
        // Before this phone is one of the devices there is nothing to switch.
        db.setCategorySwitches("cat-1", shared = false, cloud = false)
        db.joinLibrary(me, null)
        val ideas = db.collectionSizes().first.single { it.name == "Ideas" }
        assertTrue(ideas.shared && ideas.cloud)
        db.setCategorySwitches(ideas.id, shared = true, cloud = false)
        val secret = db.enqueueCreateCategory("Secret", shared = false)
        db.enqueueAddTextItem(secret, "text", "only here")
        val shown = db.library.viewSince(0).collections.associateBy { it.name }
        assertFalse(shown.getValue("Ideas").cloud)
        assertTrue(shown.getValue("Ideas").shared)
        assertFalse(shown.getValue("Secret").shared)
        val page = db.library.changesFor(pc)!!.page
        assertTrue(page.collections.none { it.uid == secret })
        assertTrue(page.items.none { it.content?.v?.text == "only here" })
        assertEquals(false, page.collections.single { it.uid == ideas.id }.cloud?.v)
    }

    /** The service, a worker and the UI share one database; the phone joins in the middle of it. */
    @Test fun nothingIsLostWhenEverythingWorksAtTheSameTime() {
        released()
        val db = ShelfDb(ctx)
        val pool = Executors.newFixedThreadPool(5)
        try {
            val writers = (0 until 3).map { writer ->
                pool.submit(Callable {
                    repeat(40) { n ->
                        val target = db.collectionSizes().first.first { it.name == "Ideas" }.id
                        db.enqueueAddTextItem(target, "text", "writer $writer number $n")
                    }
                })
            }
            val reader = pool.submit(Callable {
                var since = 0L
                val seen = HashSet<String?>()
                while (writers.any { !it.isDone } || !db.library.active) {
                    if (db.library.active) db.library.viewSince(since).let { view -> since = view.rev; view.items.forEach { seen += it.text } }
                    else db.readEffectiveMirror()
                }
                db.library.viewSince(since).items.forEach { seen += it.text }
                seen
            })
            val joiner = pool.submit(Callable { Thread.sleep(30); db.joinLibrary(me, pc) })
            writers.forEach { it.get(60, TimeUnit.SECONDS) }
            joiner.get(60, TimeUnit.SECONDS)
            val expected = (0 until 3).flatMap { writer -> (0 until 40).map { "writer $writer number $it" } }.toSet()
            assertEquals(emptySet<String>(), expected + "queued note" + "one" + "two" - db.shown().keys)
            assertEquals(emptySet<String?>(), expected - reader.get(60, TimeUnit.SECONDS))
            assertEquals(0, db.pendingCount())
        } finally {
            pool.shutdownNow()
        }
    }

    @Test fun unfinishedDownloadsBelongToTheComputerThatOffersThem() {
        val store = OutboxStore(ctx)
        val (a, b, c) = listOf("a", "b", "c").map { it.repeat(32) }
        fun offer(id: String) = PendingOutboxDownload(id = id, name = "$id.bin", size = 200_000_000, mime = null, created = 1, approved = false)
        store.updatePendingDownloads { listOf(offer(a), offer(b)) }
        store.assignOwner(pc)
        store.updatePendingDownloads { it + offer(c) }
        store.setOwner(c, "d".repeat(64))
        assertEquals(pc, store.owner(a))
        // Assigning again leaves what already has an owner.
        store.assignOwner("e".repeat(64))
        assertEquals("d".repeat(64), store.owner(c))
        store.forgetOwner(ctx, pc)
        assertEquals(listOf(c), store.pendingDownloads().map { it.id })
        assertNull(store.owner(a))
    }

    @Test fun leavingKeepsTheCollections() {
        val db = ShelfDb(ctx)
        db.joinLibrary(me, null)
        db.enqueueAddTextItem(db.enqueueCreateCategory("Ideas"), "text", "note")
        db.library.leaveDevices()
        assertTrue(db.library.active)
        assertEquals(setOf("note"), db.shown().keys)
        db.enqueueAddTextItem(db.collectionSizes().first.single().id, "text", "afterwards")
        db.joinLibrary(me, null)
        assertEquals(setOf("note", "afterwards"), db.shown().keys)
        assertNotNull(db.library.changesFor(pc))
    }
}

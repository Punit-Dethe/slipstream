package dev.cloudwind.core

import java.io.File
import java.util.TreeMap
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotEquals
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.int
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.long

class SharedLibraryTest {
    private val ideas = "11111111111111111111111111111111"
    private val other = "22222222222222222222222222222222"
    private val clip = "33333333333333333333333333333333"

    @Test fun everySharedMergeFixtureHasTheSameResult() {
        val root = libraryJson.parseToJsonElement(File(System.getProperty("wireFixtures"), "collection_merge.json").readText()).jsonObject
        val cases = root.getValue("cases").jsonArray.map { it.jsonObject }
        assertEquals(24, cases.size)
        for (case in cases) {
            val name = case.getValue("name").jsonPrimitive.content
            val device = TestDevice(1, System.currentTimeMillis())
            device.library.identify(root.getValue("writer").jsonPrimitive.content, "01234567890123456789012345678901")
            for (page in listOf(case.getValue("starting")) + case.getValue("pages").jsonArray) {
                device.library.apply("fixture", LibraryPage.parse(page.toString()), remember = false)
            }
            val expected = case.getValue("expected").jsonObject
            val result = device.library.snapshot()
            val clock = expected.getValue("clock").jsonObject
            assertEquals(ClockState(clock.getValue("millis").jsonPrimitive.long, clock.getValue("counter").jsonPrimitive.int), device.library.clock, name)
            val encoded = libraryJson.parseToJsonElement(libraryJson.encodeToString(LibraryPage.serializer(), result)).jsonObject
            assertEquals(expected.getValue("collections"), encoded.getValue("collections"), "$name: collections")
            assertEquals(expected.getValue("items"), encoded.getValue("items"), "$name: items")
            val view = device.library.viewSince(0)
            assertEquals(expected.count("collection_count"), view.collections.size, name)
            val filed = view.items.filter { it.effectiveCategories.isNotEmpty() }
            assertEquals(expected.count("visible_item_count"), filed.size, name)
            // The rest is in All only, which the computers call History.
            val kept = device.db.query("SELECT uid FROM library_objects WHERE kind = 1") { it.string(0) }.count { uid ->
                val fields = device.db.fields(ITEM, uid)
                fields["content"] != null && !deleted(fields) && !withdrawn(fields) && filed.none { it.id == uid }
            }
            assertEquals(expected.count("history_item_count"), kept, name)
        }
    }

    private fun JsonObject.count(name: String) = getValue(name).jsonPrimitive.int

    @Test fun identicalItemsSeenApartInTheCloudBecomeOneWhenAComputerSendsOne() {
        val t = at(1_000)
        val one = "4".repeat(32)
        val two = "5".repeat(32)
        fun item(uid: String, collection: String = ideas, withdrawn: Boolean = false) = LibraryItem(
            uid, Field(LibraryContent("text", "same note"), t), memberships = mapOf(collection to Field(true, t)),
            withdrawn = if (withdrawn) Field(true, at(2_000)) else null,
        )
        val folders = listOf(LibraryCollection(ideas, Field("Ideas", t), deleted = Field(false, t)))
        fun device(lan: LibraryItem, vararg collections: LibraryCollection): TestDevice = TestDevice(1).apply {
            library.applyCloud(folders + collections, listOf(item(one), item(two)), setOf(ideas, other))
            assertEquals(2, library.viewSince(0).items.size)
            library.apply("pc", LibraryPage(cursor = "1", collections = collections.toList(), items = listOf(lan)))
        }
        // The same as on the computers and the iPhone: one item, which remembers the other id.
        val joined = device(item(two)).library.snapshot().items.single()
        assertEquals(one to listOf(two), joined.uid to joined.aliases)
        // Also when the computer knows the collection by another id.
        val renamed = device(item(two, other), LibraryCollection(ideas, Field("Ideas", t), aliases = listOf(other))).library
        assertEquals(listOf(one), renamed.viewSince(0).items.map { it.id })
        // A withdrawn item stays apart.
        assertEquals(listOf(one), device(item(two, withdrawn = true)).library.viewSince(0).items.map { it.id })
        assertEquals(2, device(item(two, withdrawn = true)).library.snapshot().items.size)
    }

    // ==================== Times ====================

    @Test fun onlyTheChangedFieldsGetTheTimeOfAnAction() {
        val device = TestDevice(1)
        val first = device.library.createCollection("Ideas")
        val second = device.library.createCollection("Other")
        val item = device.library.addText(first, "text", "body", "Phone")
        val before = device.library.snapshot()
        device.time += 1000
        device.library.setFavorite(item, true)
        val starred = device.library.snapshot().items.single()
        assertEquals(before.items.single().copy(favorite = starred.favorite), starred)
        device.time += 1000
        device.library.addToCollection(item, second)
        val added = device.library.snapshot().items.single()
        assertEquals(starred.memberships[first], added.memberships[first])
        assertEquals(device.time, Stamps.clock(added.memberships.getValue(second).t)!!.millis)
        assertEquals(starred.copy(memberships = added.memberships, keys = added.keys), added)
        device.time += 1000
        device.library.updateCollection(first, name = "Thoughts")
        val renamed = device.library.snapshot().collections.single { it.uid == first }
        val old = before.collections.single { it.uid == first }
        assertEquals(old.copy(name = renamed.name, keys = renamed.keys), renamed)
        assertNotEquals(old.name!!.t, renamed.name!!.t)
    }

    @Test fun anActionWithoutEffectIsNotTold() {
        val device = TestDevice(1)
        val collection = device.library.createCollection("Ideas", "#112233")
        val item = device.library.addText(collection, "text", "body", "Phone")
        val revision = device.library.revision
        device.library.setFavorite(item, false)
        device.library.updateCollection(collection, "Ideas", "#112233")
        device.library.addToCollection(item, collection)
        device.library.removeFromCollection(item, other)
        assertEquals(revision, device.library.revision)
    }

    @Test fun aLocalChangeFollowsEverythingTheObjectHasWithoutMovingTheClock() {
        val device = TestDevice(1)
        val ahead = device.time + 10L * 365 * 24 * 3600 * 1000
        val t = at(ahead, 0xffff)
        device.library.apply("x", LibraryPage(cursor = "a", collections = listOf(LibraryCollection(ideas, Field("Ideas", t), deleted = Field(false, t))),
            items = listOf(LibraryItem(clip, Field(LibraryContent("text", "body"), t), memberships = mapOf(ideas to Field(true, t))))))
        assertTrue(device.library.clock.millis < device.time)
        device.library.setTitle(clip, "mine")
        val title = device.library.snapshot().items.single().title!!
        assertEquals(Stamps.format(ClockState(ahead + 1, 0), "1".padStart(16, '0')), title.t)
        assertEquals(device.time, device.library.clock.millis)
        device.library.deleteItem(clip)
        assertTrue(device.library.viewSince(0).items.isEmpty())
        device.library.deleteCollection(ideas)
        assertTrue(device.library.viewSince(0).collections.isEmpty())
        // The time of another object is not affected.
        val fresh = device.library.createCollection("New")
        assertEquals(device.time, Stamps.clock(device.library.snapshot().collections.single { it.uid == fresh }.name!!.t)!!.millis)
    }

    @Test fun editsOfAnItemOutsideAllCollectionsKeepTheirTimeUntilItReturns() {
        val device = TestDevice(1)
        val collection = device.library.createCollection("Ideas")
        val item = device.library.addText(collection, "text", "body", "Phone", includeInAll = false)
        device.library.removeFromCollection(item, collection)
        device.time += 1000
        val edited = device.time
        device.library.setTitle(item, "private so far")
        val hidden = device.library.snapshot().items.single()
        assertNull(hidden.title)
        assertNull(hidden.content)
        // An edit after the delete brings it back, in All.
        assertTrue(device.library.viewSince(0).items.single().let { it.inAll && it.effectiveCategories.isEmpty() })
        device.time += 1000
        device.library.addToCollection(item, collection)
        val back = device.library.snapshot().items.single()
        assertEquals("private so far", back.title!!.v)
        assertEquals(edited, Stamps.clock(back.title!!.t)!!.millis)
        assertEquals("private so far", device.library.item(item)!!.custom_title)
    }

    @Test fun laterActionRevivesAndLaterDeletionWinsInAnyOrder() {
        for (deletedLast in listOf(false, true)) for (reversed in listOf(false, true)) {
            val (a, b, c) = List(3) { TestDevice(it + 1) }
            val collection = a.library.createCollection("Ideas")
            val item = a.library.addText(collection, "text", "body", "Phone")
            transfer(a, b)
            transfer(a, c)
            val (edit, delete) = if (deletedLast) 1000L to 2000L else 2000L to 1000L
            a.time += delete
            a.library.deleteItem(item)
            b.time += edit
            b.library.setTitle(item, "edited")
            for (source in if (reversed) listOf(b, a) else listOf(a, b)) transfer(source, c)
            val shown = c.library.viewSince(0).items
            if (deletedLast) assertTrue(shown.isEmpty())
            else assertEquals("edited" to "body", shown.single().let { it.custom_title to it.text })
        }
    }

    @Test fun removingARevivedItemFromItsLastCollectionDeletesIt() {
        val (a, b) = List(2) { TestDevice(it + 1) }
        val ideas = a.library.createCollection("Ideas")
        val work = a.library.createCollection("Work")
        val item = a.library.addText(ideas, "text", "body", "Phone", includeInAll = false)
        transfer(a, b)

        a.time += 1000
        a.library.deleteItem(item)
        b.time += 2000
        b.library.setTitle(item, "revived")
        transfer(a, b)
        transfer(b, a)
        assertEquals("revived", a.library.item(item)?.custom_title)

        // While B concurrently adds the revived item to a second collection, A removes it from its last known place later.
        b.time += 500
        b.library.addToCollection(item, work)
        a.time += 3000
        a.library.removeFromCollection(item, ideas)
        assertTrue(a.library.viewSince(0).items.isEmpty())
        transfer(a, b)
        transfer(b, a)
        assertTrue(a.library.viewSince(0).items.isEmpty(), "Last-place removal of a revived item must stamp deleted")
        assertTrue(b.library.viewSince(0).items.isEmpty())
    }

    // ==================== Identity ====================

    @Test fun sameNameMeetsOnceAndSideBySideCollectionsStayApart() {
        val (a, b) = List(2) { TestDevice(it + 1) }
        val mine = a.library.createCollection(" Ideas ")
        a.library.addText(mine, "text", "same", "A")
        a.library.addText(mine, "text", "only A", "A")
        val yours = b.library.createCollection("ideas")
        b.library.addText(yours, "text", "same", "B")
        repeat(3) { transfer(a, b); transfer(b, a) }
        assertEquals(a.shown(), b.shown())
        assertEquals(setOf("same", "only A"), a.library.viewSince(0).items.map { it.text }.toSet())
        assertEquals(minOf(mine, yours), a.library.viewSince(0).collections.single().id)
        assertEquals(a.library.canonicalCollection(mine), a.library.canonicalCollection(yours))
        // A second collection with the same name, made on purpose, is never swallowed.
        a.time += 1000
        a.library.createCollection("Ideas")
        repeat(2) { transfer(a, b); transfer(b, a) }
        assertEquals(2, b.library.viewSince(0).collections.size)
        assertEquals(a.shown(), b.shown())
    }

    /**
     * Computer 1 sees two collections named Ideas on computer 2 and keeps its own apart, while computer 3
     * still has only one of them and joins it with that of computer 1.
     */
    @Test fun severalCollectionsOfOneNameEndUpTheSameEverywhere() {
        val (one, two, three) = List(3) { TestDevice(it + 1) }
        one.library.createCollection("Ideas")
        two.library.createCollection("Ideas")
        transfer(two, three)
        two.time += 1000
        two.library.createCollection("Ideas")
        val devices = listOf(one, two, three)
        repeat(4) { for (from in devices) for (to in devices) if (from !== to) transfer(from, to) }
        assertEquals(one.shown(), two.shown())
        assertEquals(one.shown(), three.shown())
    }

    /** Both must end with the item in Ideas, whichever of the two collections has the smaller id. */
    @Test fun anItemWaitsForItsCollectionHoweverThatArrives() {
        repeat(8) {
            val (a, b) = List(2) { TestDevice(it + 1) }
            val theirs = a.library.createCollection("Ideas")
            val item = a.library.addText(theirs, "text", "body", "A", includeInAll = false)
            val page = a.library.changesFor(b.id)!!.page
            assertEquals(1, page.collections.size)
            b.library.createCollection("Ideas")
            b.library.apply(a.id, page.copy(collections = emptyList()), remember = false)
            assertTrue(b.library.viewSince(0).items.isEmpty())
            b.library.apply(a.id, page.copy(items = emptyList()), remember = false)
            assertEquals(item, b.library.viewSince(0).items.single().id)
        }
    }

    @Test fun aCollectionIsAlwaysToldBeforeItsItems() {
        val device = TestDevice(1)
        val collection = device.library.createCollection("Ideas")
        repeat(5) { device.library.addText(collection, "text", "text $it", "P") }
        device.library.updateCollection(collection, "Renamed last")
        val known = HashSet<String>()
        while (true) {
            val batch = device.library.changesFor("pc", 2) ?: break
            batch.page.collections.mapTo(known) { it.uid }
            batch.page.items.forEach { assertTrue(known.containsAll(it.memberships.keys - SharedLibrary.ALL_UID)) }
            device.library.acknowledge("pc", batch.upTo)
        }
    }

    @Test fun theListsLearnWhereARenamedRowWent() {
        val (a, b) = List(2) { TestDevice(it + 1) }
        val ids = listOf(a, b).map { it.library.createCollection("Ideas") }
        val later = if (ids[0] > ids[1]) a else b
        val earlier = if (later === a) b else a
        val old = later.library.addText(ids.max(), "text", "body", "Phone")
        val view = later.library.viewSince(0)
        transfer(earlier, later)
        val next = later.library.viewSince(view.rev)
        assertFalse(next.full)
        assertEquals(mapOf<String, String?>(ids.max() to ids.min()), next.removedCollections)
        assertEquals(listOf(ids.min()), next.items.single { it.id == old }.effectiveCategories)
    }

    @Test fun addingTheSameTwiceIsOneItem() {
        val device = TestDevice(1)
        val collection = device.library.createCollection("Ideas")
        val first = device.library.addText(collection, "text", "body", "Phone")
        assertEquals(first, device.library.addText(collection, "code", "body", "Phone"))
        device.library.deleteItem(first)
        assertNotEquals(first, device.library.addText(collection, "text", "body", "Phone"))
        assertEquals(1, device.library.viewSince(0).items.size)
    }

    // ==================== One timeline ====================

    private class IdealItem(var text: String) {
        var title: String? = null
        var favorite = false
        var deleted = false
        val within = HashMap<String, Boolean>()
    }

    private class Timeline {
        val collections = HashMap<String, Pair<String, Boolean>>()
        val items = HashMap<String, IdealItem>()
        fun shown(): Pair<Map<String, String>, Map<String, List<Any?>>> {
            val live = collections.filterValues { !it.second }.mapValues { it.value.first }
            return live to items.filterValues { item -> !item.deleted && item.within.any { it.value && it.key in live } }
                .mapValues { (_, item) -> listOf(item.text, item.title, item.favorite, item.within.filter { it.value && it.key in live }.keys) }
        }
    }

    private class Dice(private var state: Long) {
        fun roll(sides: Int): Int {
            state = state xor (state shl 13)
            state = state xor (state ushr 7)
            state = state xor (state shl 17)
            return java.lang.Long.remainderUnsigned(state ushr 16, sides.toLong()).toInt()
        }
        fun <T> pick(all: Collection<T>): T = all.elementAt(roll(all.size))
    }

    private fun act(device: TestDevice, ideal: Timeline, dice: Dice, step: Int) {
        val library = device.library
        val (collections, items) = device.shown()
        val choice = dice.roll(17)
        if (collections.isEmpty() || choice == 0) {
            val name = "collection $step"
            ideal.collections[library.createCollection(name)] = name to false
            return
        }
        val collection = dice.pick(collections.keys.sorted())
        if (items.isEmpty() || choice < 4) {
            ideal.items[library.addText(collection, "text", "text $step", "Phone", includeInAll = false)] = IdealItem("text $step").apply { within[collection] = true }
            return
        }
        if (choice == 4) {
            library.deleteCollection(collection)
            ideal.collections[collection] = collections.getValue(collection) to true
            return
        }
        if (choice == 5) {
            library.updateCollection(collection, name = "renamed $step")
            ideal.collections[collection] = "renamed $step" to false
            return
        }
        val id = dice.pick(items.keys.sorted())
        val target = ideal.items.getValue(id)
        val wasDeleted = target.deleted
        target.deleted = false
        @Suppress("UNCHECKED_CAST") val within = items.getValue(id)[3] as Set<String>
        when (choice) {
            6, 7 -> { library.deleteItem(id); target.deleted = true }
            8, 9 -> { library.setTitle(id, "title $step"); target.title = "title $step" }
            10, 11 -> { library.setText(id, "changed $step"); target.text = "changed $step" }
            12, 13 -> {
                val favorite = items.getValue(id)[2] as Boolean
                library.setFavorite(id, !favorite)
                target.favorite = !favorite
            }
            14 -> {
                // A move leaves every collection the user could know about on this device.
                val known = device.db.fields(ITEM, id).filter { isMember(it.key) && it.value.v == "true" }.keys
                library.moveItem(id, collection)
                val changed = known != setOf(collection)
                if (!changed) {
                    target.deleted = wasDeleted
                    return
                }
                (known - collection).forEach { target.within[it] = false }
                if (collection !in known) target.within[collection] = true
            }
            else -> if (collection in within) {
                // Only the device it was added on knows that it is not in All, or anywhere else.
                val known = device.db.fields(ITEM, id).let { it["all"]?.v == "false" || it.getValue("created").t.endsWith(device.id.takeLast(16)) }
                library.removeFromCollection(id, collection)
                target.within[collection] = false
                if (within.size == 1 && known) target.deleted = true
            } else {
                library.addToCollection(id, collection)
                target.within[collection] = true
            }
        }
    }

    @Test fun offlineDevicesEndUpAsIfAllHadBeenOnlineOnOneTimeline() {
        for (seed in 1L..40L) {
            val dice = Dice(seed * -0x61c8864680b583ebL)
            val devices = List(4) { TestDevice(it + 1) }
            val ideal = Timeline()
            val late = ArrayList<Pair<String, LibraryPage>>()
            val start = devices[0].time
            for (step in 0 until 160) {
                val who = dice.pick(devices)
                who.time = start + step * 1000
                act(who, ideal, dice, step)
                if (dice.roll(3) == 0) {
                    val from = dice.pick(devices)
                    val to = dice.pick(devices)
                    if (from !== to) transfer(from, to, dice.pick(listOf(1, 3, 500)))
                }
                when (dice.roll(12)) {
                    0 -> late += who.id to wire(who.library.snapshot().copy(cursor = "late"))
                    1 -> if (late.isNotEmpty()) dice.pick(late).let { (from, page) -> who.library.apply(from, page, remember = false) }
                    2 -> who.restart()
                }
            }
            val expected = ideal.shown()
            fun exchange() = devices.forEach { from -> devices.forEach { to -> if (from !== to) transfer(from, to, 500) } }
            fun settle() {
                repeat(3) { exchange() }
                devices.forEachIndexed { n, device -> assertShown(expected, device, "seed $seed, device $n") }
                val before = devices.map { it.library.revision }
                exchange()
                assertEquals(before, devices.map { it.library.revision }, "seed $seed: traffic did not stop")
                val states = devices.map { it.library.snapshot() }
                states.forEach { assertSame(states[0], it, "seed $seed: devices differ") }
            }
            settle()
            for (device in devices) for ((from, page) in late) device.library.apply(from, page, remember = false)
            settle()
            for (device in devices) assertSearchMatchesLists(device)
        }
    }

    /** Independently made copies meet by name and content, in every order of exchange. */
    @Test fun everyOrderOfExchangeConverges() {
        for (seed in 1L..30L) {
            val dice = Dice(seed * 7919)
            val devices = List(4) { TestDevice(it + 1) }
            for (step in 0 until 60) {
                val device = dice.pick(devices)
                device.time += dice.roll(3) * 500L
                val library = device.library
                val (collections, items) = device.shown()
                when {
                    collections.isEmpty() || dice.roll(6) == 0 -> library.createCollection("Name ${dice.roll(4)}")
                    items.isEmpty() || dice.roll(2) == 0 -> library.addText(dice.pick(collections.keys), "text", "text ${dice.roll(5)}", "P")
                    dice.roll(3) == 0 -> library.deleteItem(dice.pick(items.keys))
                    dice.roll(3) == 0 -> library.updateCollection(dice.pick(collections.keys), color = "#00000${dice.roll(9)}")
                    else -> library.setTitle(dice.pick(items.keys), "title $step")
                }
                if (dice.roll(8) == 0) {
                    val from = dice.pick(devices)
                    val to = dice.pick(devices)
                    if (from !== to) transfer(from, to, 1 + dice.roll(4))
                }
            }
            repeat(6) { devices.shuffled(java.util.Random(seed + it)).let { order -> order.forEach { from -> order.forEach { to -> if (from !== to) transfer(from, to) } } } }
            val states = devices.map { it.library.snapshot() }
            states.forEach { assertSame(states[0], it, "seed $seed") }
            devices.forEach { assertShown(devices[0].shown(), it, "seed $seed") }
        }
    }

    /** Devices make collections of the same name while apart, also several on one device. */
    @Test fun sameNamesMadeWhileApartEndUpTheSameEverywhere() {
        for (seed in 1L..60L) {
            val devices = List(4) { TestDevice(it + 1) }
            val dice = Dice(seed * 104729)
            repeat(40) {
                val device = dice.pick(devices)
                device.time += dice.roll(3) * 500L
                val collections = device.shown().first
                if (collections.isEmpty() || dice.roll(3) == 0) device.library.createCollection(listOf("Ideas", "Work")[dice.roll(2)])
                else device.library.addText(dice.pick(collections.keys), "text", "text ${dice.roll(12)}", "P")
                val from = dice.pick(devices)
                val to = dice.pick(devices)
                if (dice.roll(3) == 0 && from !== to) transfer(from, to, listOf(1, 3, 500)[dice.roll(3)])
            }
            repeat(6) { for (from in devices) for (to in devices) if (from !== to) transfer(from, to, 500) }
            for (device in devices.drop(1)) {
                assertSame(devices[0].library.snapshot(), device.library.snapshot(), "seed $seed")
                assertShown(devices[0].shown(), device, "seed $seed")
            }
        }
    }

    private fun assertShown(expected: Pair<Map<String, String>, Map<String, List<Any?>>>, device: TestDevice, message: String) {
        val actual = device.shown()
        assertEquals(expected.first, actual.first, message)
        for (id in expected.second.keys + actual.second.keys) {
            assertEquals(expected.second[id], actual.second[id], "$message, item $id: ${device.db.fields(ITEM, id)}")
        }
    }

    /** Compares the wire text, because it names the entry that differs. */
    private fun assertSame(expected: LibraryPage, actual: LibraryPage, message: String) {
        // Edits of an item outside all collections stay where they were made, so only membership counts there.
        fun lines(page: LibraryPage) = page.collections.map { libraryJson.encodeToString(LibraryCollection.serializer(), it) } +
            page.items.map { item ->
                val told = if (item.content == null) LibraryItem(item.uid, memberships = item.memberships) else item
                libraryJson.encodeToString(LibraryItem.serializer(), told)
            }
        assertEquals(lines(expected).size, lines(actual).size, message)
        lines(expected).zip(lines(actual)).forEach { (a, b) -> assertEquals(a, b, message) }
    }

    private fun assertSearchMatchesLists(device: TestDevice) {
        assertEquals(
            device.db.query("SELECT rowid, id FROM items ORDER BY rowid") { it.long(0) to it.string(1) }.map { it.first },
            device.db.query("SELECT docid FROM items_fts ORDER BY docid") { it.long(0) },
        )
        val shown = TreeMap(device.library.viewSince(0).items.associateBy { it.id })
        for (item in shown.values.take(5)) {
            val word = item.text!!.substringAfterLast(' ')
            assertTrue(device.db.query("SELECT i.id FROM items_fts f JOIN items i ON i.rowid = f.docid WHERE items_fts MATCH ?", "\"$word\"") { it.string(0) }.contains(item.id))
        }
    }

    // ==================== Lists and cost ====================

    @Test fun theListsFollowByChangesAlone() {
        val dice = Dice(42)
        val (a, b) = List(2) { TestDevice(it + 1) }
        val collections = HashMap<String, ShelfCategory>()
        val items = HashMap<String, ShelfItem>()
        var rev = 0L
        for (step in 0 until 300) {
            val device = if (dice.roll(2) == 0) a else b
            device.time += 1000
            act(device, Timeline().also { ideal ->
                device.shown().let { (c, i) ->
                    c.forEach { ideal.collections[it.key] = it.value to false }
                    i.keys.forEach { ideal.items[it] = IdealItem("") }
                }
            }, dice, step)
            if (dice.roll(4) == 0) transfer(b, a)
            if (dice.roll(4) == 0) transfer(a, b)
            val view = a.library.viewSince(rev)
            if (view.full) { collections.clear(); items.clear() }
            view.removedCollections.keys.forEach(collections::remove)
            view.removedItems.keys.forEach(items::remove)
            view.collections.associateByTo(collections) { it.id }
            view.items.associateByTo(items) { it.id }
            rev = view.rev
            val full = a.library.viewSince(0)
            assertEquals(full.collections.associateBy { it.id }, collections, "step $step")
            assertEquals(full.items.associateBy { it.id }, items, "step $step")
        }
    }

    @Test fun oneChangeStaysSmallInALargeLibrary() {
        val device = TestDevice(1)
        val big = device.library.createCollection("Big")
        val items = (0 until 5000).map { n ->
            LibraryItem("it-$n-0123456789ab", Field(LibraryContent("text", "clip number $n"), at(1000L + n)), Field(null, at(1000L + n)),
                Field(false, at(1000L + n)), mapOf(big to Field(true, at(1000L + n))), Field(false, at(1000L + n)), created = 1000L + n)
        }
        items.chunked(500).forEachIndexed { n, page -> device.library.apply("pc", LibraryPage(cursor = "c.$n", items = page)) }
        val view = device.library.viewSince(0)
        assertEquals(5000, view.items.size)
        assertNull(device.library.changesFor("pc")?.page?.items?.firstOrNull { it.keys.isEmpty() })
        while (true) device.library.changesFor("pc")?.let { device.library.acknowledge("pc", it.upTo) } ?: break
        var before = device.db.statementsRun
        device.library.setFavorite(items[2500].uid, true)
        assertTrue(device.db.statementsRun - before < 25, "one change needs few statements")
        assertEquals(listOf(items[2500].uid), device.library.viewSince(view.rev).items.map { it.id })
        assertEquals(1, device.library.changesFor("pc")!!.page.items.size)
        before = device.db.statementsRun
        device.library.deleteCollection(big)
        assertTrue(device.db.statementsRun - before < 40, "deleting a collection must not visit every item")
        // They stay in All, and the lists are told that they changed.
        val changed = device.library.viewSince(view.rev)
        assertTrue(changed.removedItems.isEmpty())
        assertEquals(5000, changed.items.count { it.inAll && it.effectiveCategories.isEmpty() })
        assertEquals(5000, device.db.query("SELECT docid FROM items_fts") { it.long(0) }.size)
        // What was taken out of All after that is gone with its next collection.
        val next = device.library.createCollection("Next")
        device.library.addToCollection(items[0].uid, next)
        device.library.removeFromAll(items[0].uid)
        assertEquals(1, device.library.viewSince(0).items.count { !it.inAll })
    }
}

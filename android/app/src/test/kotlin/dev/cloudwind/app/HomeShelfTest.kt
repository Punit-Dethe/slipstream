package dev.cloudwind.app

import androidx.compose.ui.unit.dp
import dev.cloudwind.app.ui.Appearance
import dev.cloudwind.app.ui.placeColumns
import dev.cloudwind.app.ui.places
import dev.cloudwind.core.ShelfCategory
import dev.cloudwind.core.ShelfItem
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** Nothing from a locked collection and no protected item may be on the first page (docs/LOCKED_COLLECTIONS.md). */
class HomeShelfTest {
    private fun category(id: String, locked: Boolean = false, excluded: Boolean = false) =
        ShelfCategory(id, id, locked = locked, exclude_from_all = excluded)

    private fun item(
        id: String, kind: String = "text", created: Long = 1, places: List<String> = emptyList(), inAll: Boolean = true,
        star: Boolean = false, secret: String? = null, locked: Boolean = false,
    ) = ShelfItem(
        id = id, category = places.firstOrNull().orEmpty(), kind = kind, text = "secret words of $id", created = created, updated = created,
        favorite = star, has_thumb = kind == "image", categories = places, inAll = inAll, secret = secret, locked = locked,
    )

    private fun home(categories: List<ShelfCategory>, vararg items: ShelfItem) = HomeShelf.of(items.toList(), categories, sharedCollections = true)

    private fun everything(home: HomeShelf) = home.recent.map { it.id }.toSet()

    @Test
    fun recent_is_the_newest_first_and_ends_somewhere() {
        val home = home(emptyList(), *Array(40) { item("$it", created = it.toLong()) })
        assertEquals((28 until 40).reversed().map(Int::toString), home.recent.map { it.id })
        assertEquals(40, home.all)
        assertTrue(home(emptyList()).recent.isEmpty())
    }

    @Test
    fun nothing_from_a_locked_collection_is_shown() {
        val home = home(
            listOf(category("open"), category("closed", locked = true)),
            item("fine", kind = "image", places = listOf("open")),
            item("inside", kind = "image", places = listOf("closed"), inAll = false, star = true),
            // Another device has put it in a locked collection and it has not left the other places yet.
            item("both", kind = "image", places = listOf("open", "closed"), star = true),
            item("read", kind = "image", places = listOf("open"), locked = true),
        )
        assertEquals(setOf("fine"), everything(home))
        assertNull("A locked collection does not say how much is in it", home.byCategory["closed"])
    }

    @Test
    fun no_protected_item_is_shown() {
        val home = home(
            listOf(category("open")),
            item("password", places = listOf("open"), secret = "password"),
            item("key", places = listOf("open"), star = true, secret = "api_key"),
            item("picture", kind = "image", places = listOf("open"), secret = "protected_file"),
            item("later", kind = "image", places = listOf("open"), secret = "a kind this version does not know"),
        )
        assertEquals(emptySet<String>(), everything(home))
        assertFalse("secret types are not among the types", home.byKind.keys.any { it == "text" || it == "image" })
    }

    @Test
    fun an_unknown_collection_could_be_a_locked_one() {
        val home = home(
            emptyList(),
            item("early", places = listOf("not-here-yet"), inAll = false),
            item("all", places = listOf("not-here-yet"), inAll = true),
        )
        assertEquals(setOf("all"), everything(home))
    }

    @Test
    fun unlocking_brings_nothing_onto_the_first_page() {
        val categories = listOf(category("open"), category("closed", locked = true))
        val sealed = item("sealed", places = listOf("open"), secret = "password")
        val closed = UiState(shelfCategories = categories, shelfItems = listOf(item("fine", places = listOf("open")), sealed), sharedCollections = true)
        val open = closed.copy(
            lockedOpen = true,
            lockedItems = listOf(item("inside", kind = "image", places = listOf("closed"), inAll = false, locked = true)),
            revealed = sealed.copy(text = "the words of it", locked = true),
        )
        fun of(ui: UiState) = HomeShelf.of(ui.shelfItems, ui.shelfCategories, ui.sharedCollections)
        assertEquals(setOf("fine"), everything(of(open)))
        assertEquals(of(closed), of(open))
    }

    @Test
    fun a_collection_left_out_of_all_stays_out_of_recent() {
        val home = home(
            listOf(category("dictation", excluded = true), category("open")),
            item("said", places = listOf("dictation"), inAll = false),
            item("only here", places = listOf("open"), inAll = false),
            item("in all"),
        )
        assertEquals(setOf("only here", "in all"), home.recent.map { it.id }.toSet())
        assertEquals(1, home.byCategory["dictation"])
        // The older connection to one computer has no All of its own.
        val older = HomeShelf.of(listOf(item("said", places = listOf("dictation"), inAll = false), item("one", places = listOf("open"), inAll = false)),
            listOf(category("dictation", excluded = true), category("open")), sharedCollections = false)
        assertEquals(listOf("one"), older.recent.map { it.id })
        assertEquals(1, older.all)
    }

    @Test
    fun a_dropped_item_never_gets_the_name_of_the_wrong_computer() {
        fun computer(id: String) = DeviceRow(id, id, thisPhone = false, connected = true, computer = true)
        val one = UiState(pcName = "Studio PC", devices = listOf(computer("a")))
        assertEquals("Studio PC", one.droppedFrom)
        assertEquals("Your computers", one.copy(devices = listOf(computer("a"), computer("b"))).droppedFrom)
        assertEquals("Your computer", UiState().droppedFrom)
    }

    @Test
    fun a_locked_collection_never_says_how_much_is_in_it() {
        val categories = listOf(category("open"), category("closed", locked = true))
        val items = listOf(item("fine", places = listOf("open")), item("early", places = listOf("closed")))
        for (opened in listOf(false, true)) {
            val ui = UiState(shelfCategories = categories, shelfItems = items, sharedCollections = true, lockedOpen = opened)
            val places = places(ui, HomeShelf.of(ui.shelfItems, ui.shelfCategories, ui.sharedCollections))
            assertEquals(listOf("All", "Favorites", "open", "closed"), places.map { it.name })
            assertEquals(1, places[2].count)
            assertEquals(null, places[3].count)
        }
    }

    @Test
    fun there_are_two_columns_on_every_phone() {
        for (width in listOf(320, 360, 393, 412, 448)) assertEquals("$width", 2, placeColumns(width.dp))
        assertEquals(1, placeColumns(200.dp))
        assertEquals(5, placeColumns(800.dp))
    }

    @Test
    fun light_is_the_default() {
        assertEquals(Appearance.LIGHT, Appearance.of(null))
        assertEquals(Appearance.LIGHT, Appearance.of("something else"))
        for (appearance in Appearance.entries) assertEquals(appearance, Appearance.of(appearance.key))
    }
}

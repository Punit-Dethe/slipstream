package dev.cloudwind.app

import dev.cloudwind.core.SharedLibrary
import dev.cloudwind.core.ShelfCategory
import dev.cloudwind.core.ShelfItem
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class PendingDeletionTest {
    private val work = ShelfCategory("work", "Work", "#1A2B45", 0, 1L)
    private val ideas = ShelfCategory("ideas", "Ideas", "#1B3328", 1, 1L)

    private fun item(id: String, cats: List<String>, inAll: Boolean, favorite: Boolean = false) = ShelfItem(
        id = id,
        category = cats.firstOrNull().orEmpty(),
        kind = "text",
        text = id,
        categories = cats,
        inAll = inAll,
        favorite = favorite,
    )

    @Test
    fun removeFromNonLastPlaceHidesOnlyFromThatPlace() {
        val clip = item("a", listOf("work"), inAll = true)
        assertEquals("Removed", deleteToastMessage(listOf(clip), "work"))
        val (_, shown) = applyPendingDeletion(
            listOf(work),
            listOf(clip),
            PendingDeletion.Items(listOf("a"), "work", "Removed"),
        )
        assertEquals(1, shown.size)
        assertTrue(shown[0].inAll)
        assertTrue(shown[0].effectiveCategories.isEmpty())
    }

    @Test
    fun removeFromLastPlaceAndDeleteEverywhereHideItemCompletely() {
        val onlyWork = item("a", listOf("work"), inAll = false)
        assertEquals("Deleted", deleteToastMessage(listOf(onlyWork), "work"))
        val (_, shownLast) = applyPendingDeletion(
            listOf(work),
            listOf(onlyWork),
            PendingDeletion.Items(listOf("a"), "work", "Deleted"),
        )
        assertTrue(shownLast.isEmpty())

        val everywhere = item("b", listOf("work", "ideas"), inAll = true)
        assertEquals("Deleted", deleteToastMessage(listOf(everywhere), null))
        val (_, shownAll) = applyPendingDeletion(
            listOf(work, ideas),
            listOf(everywhere),
            PendingDeletion.Items(listOf("b"), null, "Deleted"),
        )
        assertTrue(shownAll.isEmpty())
    }

    @Test
    fun multiSelectMessagesAndHidingWorkForBothPlaceAndEverywhere() {
        val a = item("a", listOf("work"), inAll = true)
        val b = item("b", listOf("work"), inAll = true)
        assertEquals("2 removed", deleteToastMessage(listOf(a, b), "work"))
        assertEquals("2 deleted", deleteToastMessage(listOf(a, b), null))

        val (_, afterAll) = applyPendingDeletion(
            listOf(work),
            listOf(a, b),
            PendingDeletion.Items(listOf("a", "b"), SharedLibrary.ALL_UID, "2 removed"),
        )
        assertEquals(2, afterAll.size)
        assertTrue(afterAll.all { !it.inAll && it.isInCategory("work") })
    }

    @Test
    fun deletingCollectionHidesItAndReturnsLastPlaceItemsToAll() {
        val onlyWork = item("a", listOf("work"), inAll = false)
        val both = item("b", listOf("work", "ideas"), inAll = false)
        val (cats, items) = applyPendingDeletion(
            listOf(work, ideas),
            listOf(onlyWork, both),
            PendingDeletion.Category("work", "Work"),
        )
        assertEquals(listOf("ideas"), cats.map { it.id })
        val shownA = items.first { it.id == "a" }
        assertTrue(shownA.inAll)
        assertTrue(shownA.effectiveCategories.isEmpty())
        val shownB = items.first { it.id == "b" }
        assertFalse(shownB.inAll)
        assertEquals(listOf("ideas"), shownB.effectiveCategories)
    }

    @Test
    fun clearTakesOnlyWhatIsInTheCollectionAndKeepsStarredAndProtected() {
        val items = listOf(
            item("plain", listOf("work"), inAll = true),
            item("elsewhere", listOf("ideas"), inAll = true),
            item("starred", listOf("work"), inAll = false, favorite = true),
            item("protected", listOf("work"), inAll = true).copy(secret = "password"),
            item("two", listOf("ideas", "work"), inAll = false),
        )
        assertEquals(listOf("plain", "two") to 2, clearedItems(items, "work"))
        assertEquals(emptyList<String>() to 0, clearedItems(items, "empty"))
    }

    @Test
    fun pickerAllowsReAddingAllAndRefusesUntickingLastPlace() {
        val onlyAll = item("a", emptyList(), inAll = true)
        assertFalse(dev.cloudwind.app.ui.canUntickPlaceInPicker(onlyAll, SharedLibrary.ALL_UID, sharedCollections = true))

        val onlyWork = item("b", listOf("work"), inAll = false)
        assertFalse(dev.cloudwind.app.ui.canUntickPlaceInPicker(onlyWork, "work", sharedCollections = true))
        assertFalse(dev.cloudwind.app.ui.canUntickPlaceInPicker(onlyWork, "work", sharedCollections = false))

        val inAllAndWork = item("c", listOf("work"), inAll = true)
        assertTrue(dev.cloudwind.app.ui.canUntickPlaceInPicker(inAllAndWork, SharedLibrary.ALL_UID, sharedCollections = true))
        assertTrue(dev.cloudwind.app.ui.canUntickPlaceInPicker(inAllAndWork, "work", sharedCollections = true))
    }

    @Test
    fun backupOffPromptsOnlyWhenAnyDeviceInGroupIsSignedIn() {
        assertFalse(UiState().anyDeviceSignedIn)
        assertTrue(UiState(cloud = CloudState(email = "user@example.invalid")).anyDeviceSignedIn)
        assertTrue(UiState(groupHasAccount = true).anyDeviceSignedIn)
        assertFalse(UiState(cloud = CloudState(email = null), groupHasAccount = false).anyDeviceSignedIn)
    }
}

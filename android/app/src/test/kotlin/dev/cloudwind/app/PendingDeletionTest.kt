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
        assertEquals("Removed from Work", deleteToastMessage(listOf(clip), "work", "Work"))
        val (_, shown) = applyPendingDeletion(
            listOf(work),
            listOf(clip),
            PendingDeletion.Items(listOf("a"), "work", "Removed from Work"),
        )
        assertEquals(1, shown.size)
        assertTrue(shown[0].inAll)
        assertTrue(shown[0].effectiveCategories.isEmpty())
    }

    @Test
    fun removeFromLastPlaceAndDeleteEverywhereHideItemCompletely() {
        val onlyWork = item("a", listOf("work"), inAll = false)
        assertEquals("Clip deleted", deleteToastMessage(listOf(onlyWork), "work", "Work"))
        val (_, shownLast) = applyPendingDeletion(
            listOf(work),
            listOf(onlyWork),
            PendingDeletion.Items(listOf("a"), "work", "Clip deleted"),
        )
        assertTrue(shownLast.isEmpty())

        val everywhere = item("b", listOf("work", "ideas"), inAll = true)
        assertEquals("Clip deleted", deleteToastMessage(listOf(everywhere), null, null))
        val (_, shownAll) = applyPendingDeletion(
            listOf(work, ideas),
            listOf(everywhere),
            PendingDeletion.Items(listOf("b"), null, "Clip deleted"),
        )
        assertTrue(shownAll.isEmpty())
    }

    @Test
    fun multiSelectMessagesAndHidingWorkForBothPlaceAndEverywhere() {
        val a = item("a", listOf("work"), inAll = true)
        val b = item("b", listOf("work"), inAll = true)
        assertEquals("Removed 2 clips from Work", deleteToastMessage(listOf(a, b), "work", "Work"))
        assertEquals("2 clips deleted", deleteToastMessage(listOf(a, b), null, null))

        val (_, afterAll) = applyPendingDeletion(
            listOf(work),
            listOf(a, b),
            PendingDeletion.Items(listOf("a", "b"), SharedLibrary.ALL_UID, "Removed 2 clips from All"),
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

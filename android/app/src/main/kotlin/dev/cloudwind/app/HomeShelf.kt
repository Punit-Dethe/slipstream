package dev.cloudwind.app

import dev.cloudwind.core.ShelfCategory
import dev.cloudwind.core.ShelfItem
import dev.cloudwind.core.ShelfSync

/**
 * What the home page shows of the library: the newest items and the counts.
 *
 * It is made only from what may be seen without an unlock. Nothing from a locked collection and no protected item gets
 * in here, also while they are open somewhere else in the app (docs/LOCKED_COLLECTIONS.md).
 */
data class HomeShelf(
    val recent: List<ShelfItem> = emptyList(),
    val all: Int = 0,
    val favorites: Int = 0,
    /** A locked collection has no entry. How much is in it is part of what it hides. */
    val byCategory: Map<String, Int> = emptyMap(),
    val byKind: Map<String, Int> = emptyMap(),
) {
    companion object {
        const val RECENT_LIMIT = 12

        /** [items] must be the ones of [UiState.shelfItems], never those of an opened collection. */
        fun of(items: List<ShelfItem>, categories: List<ShelfCategory>, sharedCollections: Boolean): HomeShelf {
            val byId = categories.associateBy { it.id }
            val excluded = categories.filter { it.isExcludedFromAll }.mapTo(HashSet()) { it.id }
            fun inAll(item: ShelfItem) = if (sharedCollections) item.inAll else !ShelfMirrorEngine.isExcludedFromAll(item, excluded)

            val recent = items.asSequence()
                // A collection that is left out of All stays out of the way here too.
                .filter { mayShow(it, byId) && (inAll(it) || it.effectiveCategories.any { id -> id !in excluded }) }
                .sortedWith(compareByDescending<ShelfItem> { it.created }.thenByDescending { it.id })
                .take(RECENT_LIMIT)
                .toList()
            val locked = categories.filter { it.locked }.mapTo(HashSet()) { it.id }
            return HomeShelf(
                recent = recent,
                all = items.count(::inAll),
                favorites = items.count { it.favorite },
                byCategory = ShelfMirrorEngine.categoryCounts(items) - locked,
                byKind = ShelfMirrorEngine.typeCounts(items, excluded),
            )
        }

        private fun mayShow(item: ShelfItem, categories: Map<String, ShelfCategory>): Boolean {
            if (item.secret != null || item.locked) return false
            return item.effectiveCategories.all { id ->
                // A collection that has not arrived yet could be a locked one. Those items are never in All.
                val category = categories[id] ?: return@all item.inAll
                !category.locked
            }
        }

        fun hasPicture(item: ShelfItem): Boolean = item.has_thumb && when (item.clipType) {
            ShelfSync.KIND_IMAGE, CLIP_VIDEO -> true
            ShelfSync.KIND_LINK -> item.image_kind == "preview"
            else -> false
        }
    }
}

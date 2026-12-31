package dev.cloudwind.app

import dev.cloudwind.core.SharedLibrary
import dev.cloudwind.core.ShelfCategory
import dev.cloudwind.core.ShelfItem
import dev.cloudwind.core.ShelfSync

/**
 * What the home page shows of the library: the newest items, the counts and the pictures on the collection tiles.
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
    /** The newest items with a picture for each place: [SharedLibrary.ALL_UID], [FAVORITES] or a collection. */
    val glimpses: Map<String, List<ShelfItem>> = emptyMap(),
) {
    companion object {
        const val RECENT_LIMIT = 12
        /** More than a tile shows, because a picture may not have reached this phone yet. */
        const val GLIMPSE_LIMIT = 6
        const val FAVORITES = "favorites"

        /** [items] must be the ones of [UiState.shelfItems], never those of an opened collection. */
        fun of(items: List<ShelfItem>, categories: List<ShelfCategory>, sharedCollections: Boolean): HomeShelf {
            val byId = categories.associateBy { it.id }
            val excluded = categories.filter { it.isExcludedFromAll }.mapTo(HashSet()) { it.id }
            fun inAll(item: ShelfItem) = if (sharedCollections) item.inAll else !ShelfMirrorEngine.isExcludedFromAll(item, excluded)

            val recent = ArrayList<ShelfItem>()
            val glimpses = HashMap<String, MutableList<ShelfItem>>()
            for (item in items.asSequence().filter { mayShow(it, byId) }.sortedWith(compareByDescending<ShelfItem> { it.created }.thenByDescending { it.id })) {
                val places = item.effectiveCategories
                // A collection that is left out of All stays out of the way here too.
                if (recent.size < RECENT_LIMIT && (inAll(item) || places.any { it !in excluded })) recent += item
                if (!hasPicture(item)) continue
                val on = buildList {
                    if (inAll(item)) add(SharedLibrary.ALL_UID)
                    if (item.favorite) add(FAVORITES)
                    addAll(places)
                }
                for (place in on) glimpses.getOrPut(place) { ArrayList() }.let { if (it.size < GLIMPSE_LIMIT) it += item }
            }
            val locked = categories.filter { it.locked }.mapTo(HashSet()) { it.id }
            return HomeShelf(
                recent = recent,
                all = items.count(::inAll),
                favorites = items.count { it.favorite },
                byCategory = ShelfMirrorEngine.categoryCounts(items) - locked,
                byKind = ShelfMirrorEngine.typeCounts(items, excluded),
                glimpses = glimpses,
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

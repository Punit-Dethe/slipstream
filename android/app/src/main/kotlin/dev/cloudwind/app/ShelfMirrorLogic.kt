package dev.cloudwind.app

import dev.cloudwind.core.LanRevoked
import dev.cloudwind.core.LanUnavailable
import dev.cloudwind.core.ShelfCategory
import dev.cloudwind.core.ShelfCategoryNotFound
import dev.cloudwind.core.ShelfCategoryPrivate
import dev.cloudwind.core.ShelfChanges
import dev.cloudwind.core.ShelfItem
import dev.cloudwind.core.ShelfItemGone
import dev.cloudwind.core.ShelfOpPermanentError
import dev.cloudwind.core.ShelfOpTransientError
import dev.cloudwind.core.ShelfSync
import java.io.File
import java.io.IOException
import java.util.concurrent.atomic.AtomicLong
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update

/**
 * Lightweight in-process change notifications so the foreground UI reacts immediately to mutations
 * from sync loops, Share sheet, and on-demand workers without unconditional idle polling.
 */
object ShelfLists {
    val collectionOrder: Comparator<ShelfCategory> = compareBy<ShelfCategory> { it.order }.thenBy { it.name.lowercase() }
    val itemOrder: Comparator<ShelfItem> = compareByDescending<ShelfItem> { it.created }.thenByDescending { it.updated }

    /** Puts [changed] into the ordered [list] and takes out [removed], without sorting the rest again. */
    fun <T> updated(list: List<T>, changed: List<T>, removed: Set<String>, order: Comparator<T>, id: (T) -> String): List<T> {
        if (changed.isEmpty() && removed.isEmpty()) return list
        val out = changed.mapTo(HashSet(removed), id)
        val added = changed.sortedWith(order)
        val result = ArrayList<T>(list.size + added.size)
        var next = 0
        for (entry in list) {
            if (id(entry) in out) continue
            while (next < added.size && order.compare(added[next], entry) < 0) result.add(added[next++])
            result.add(entry)
        }
        while (next < added.size) result.add(added[next++])
        return result
    }
}

object DataChangeBus {
    private val shelfSeq = AtomicLong(0L)
    private val shelfResetSeq = AtomicLong(0L)
    private val outboxSeq = AtomicLong(0L)

    private val _shelfVersion = MutableStateFlow(0L)
    private val _shelfResetVersion = MutableStateFlow(0L)
    private val _outboxVersion = MutableStateFlow(0L)
    private val _localEdits = MutableStateFlow(0L)
    private val _devicesVersion = MutableStateFlow(0L)

    val shelfVersion: StateFlow<Long> = _shelfVersion.asStateFlow()
    /** Moves when the whole library was cleared or restored, so incremental view cursors must reset. */
    val shelfResetVersion: StateFlow<Long> = _shelfResetVersion.asStateFlow()
    val outboxVersion: StateFlow<Long> = _outboxVersion.asStateFlow()

    /** Moves when this phone has something to tell the user's other devices. */
    val localEdits: StateFlow<Long> = _localEdits.asStateFlow()
    /** Moves when a device joined, left, changed its name, or became reachable or unreachable. */
    val devicesVersion: StateFlow<Long> = _devicesVersion.asStateFlow()

    fun notifyLocalEdit() = _localEdits.update { it + 1 }
    fun notifyDevicesChanged() = _devicesVersion.update { it + 1 }

    fun notifyShelfChanged() {
        _shelfVersion.value = shelfSeq.incrementAndGet()
    }

    fun notifyShelfReset() {
        _shelfResetVersion.value = shelfResetSeq.incrementAndGet()
        notifyShelfChanged()
    }

    fun notifyOutboxChanged() {
        _outboxVersion.value = outboxSeq.incrementAndGet()
    }

}

/**
 * Pure mirror state & pending-operation queue engine for the local clipboard shelf.
 * Zero Android dependencies so every edge case (full replace, deletes, cursor persistence,
 * optimistic overlay, offline replay & idempotency) is JVM unit-tested.
 */
data class ShelfMirrorState(
    val cursor: String? = null,
    val categories: Map<String, ShelfCategory> = emptyMap(),
    val items: Map<String, ShelfItem> = emptyMap(),
)

sealed interface PendingShelfOp {
    val opId: Long
    val createdAt: Long

    data class AddTextItem(
        override val opId: Long,
        val clientId: String,
        val categoryId: String,
        val kind: String,
        val text: String,
        override val createdAt: Long,
    ) : PendingShelfOp

    data class AddFileItem(
        override val opId: Long,
        val clientId: String,
        val categoryId: String,
        val kind: String,
        val name: String,
        val mime: String,
        val size: Long,
        val stagedPath: String,
        override val createdAt: Long,
    ) : PendingShelfOp

    data class UpdateItem(
        override val opId: Long,
        val itemId: String,
        val favorite: Boolean? = null,
        val categoryId: String? = null,
        override val createdAt: Long,
        val addCategoryId: String? = null,
        val removeCategoryId: String? = null,
    ) : PendingShelfOp

    data class DeleteItem(
        override val opId: Long,
        val itemId: String,
        override val createdAt: Long,
    ) : PendingShelfOp

    data class CreateCategory(
        override val opId: Long,
        val clientId: String,
        val name: String,
        val color: String? = null,
        override val createdAt: Long,
    ) : PendingShelfOp

    data class UpdateCategory(
        override val opId: Long,
        val categoryId: String,
        val name: String? = null,
        val color: String? = null,
        override val createdAt: Long,
    ) : PendingShelfOp

    data class DeleteCategory(
        override val opId: Long,
        val categoryId: String,
        override val createdAt: Long,
    ) : PendingShelfOp

    companion object {
        const val PENDING_PREFIX = "pending:"
        fun pendingId(clientId: String): String = "$PENDING_PREFIX$clientId"
        fun isPendingId(id: String): Boolean = id.startsWith(PENDING_PREFIX)
    }
}

object ShelfMirrorEngine {
    /**
     * Applies one `/lan/v1/shelf/changes` payload onto [state].
     * - `full == true` replaces the entire local mirror with the snapshot.
     * - `full == false` removes deleted categories (dropping only memberships in those categories,
     *   and removing an item only when it has no shared collections left), removes deleted items,
     *   and upserts updated categories & items.
     */
    fun applyChanges(state: ShelfMirrorState, changes: ShelfChanges): ShelfMirrorState {
        val cats = if (changes.full) LinkedHashMap() else LinkedHashMap(state.categories)
        val items = if (changes.full) LinkedHashMap() else LinkedHashMap(state.items)

        if (changes.deleted.categories.isNotEmpty()) {
            val delCatSet = changes.deleted.categories.toHashSet()
            delCatSet.forEach { cats.remove(it) }
            removeCategoriesFromItems(items, delCatSet)
        }
        for (delItem in changes.deleted.items) {
            items.remove(delItem)
        }
        for (cat in changes.categories) {
            cats[cat.id] = cat
        }
        for (item in changes.items) {
            items[item.id] = item
        }
        val nextCursor = changes.cursor.ifBlank { state.cursor }
        return ShelfMirrorState(cursor = nextCursor, categories = cats, items = items)
    }

    /** Returns item IDs that were present before [changes] and are absent after (safe for cache cleanup). */
    fun removedItemIds(before: ShelfMirrorState, after: ShelfMirrorState, fullSnapshot: Boolean): Set<String> {
        if (fullSnapshot) return emptySet()
        return before.items.keys - after.items.keys
    }

    /** Counts items per collection, counting an item in every shared collection it belongs to. */
    fun categoryCounts(items: Collection<ShelfItem>): Map<String, Int> = buildMap {
        for (item in items) {
            for (catId in item.effectiveCategories) {
                put(catId, (get(catId) ?: 0) + 1)
            }
        }
    }

    /** Counts items per type, matching the Types screen (excludes only items limited to Grain/excluded collections). */
    fun typeCounts(items: Collection<ShelfItem>, excludedCatIds: Set<String>): Map<String, Int> = buildMap {
        for (item in items) {
            if (isExcludedFromAll(item, excludedCatIds)) continue
            val type = item.clipType
            put(type, (get(type) ?: 0) + 1)
        }
    }

    /** True if every shared collection the item belongs to is in [excludedCatIds]. */
    fun isExcludedFromAll(item: ShelfItem, excludedCatIds: Set<String>): Boolean {
        if (excludedCatIds.isEmpty()) return false
        val cats = item.effectiveCategories
        return cats.isNotEmpty() && cats.all { it in excludedCatIds }
    }

    private fun removeCategoriesFromItems(items: MutableMap<String, ShelfItem>, removedCatIds: Set<String>) {
        val iter = items.entries.iterator()
        while (iter.hasNext()) {
            val entry = iter.next()
            val item = entry.value
            val current = item.effectiveCategories
            if (current.none { it in removedCatIds }) continue
            val remaining = current.filterNot { it in removedCatIds }
            if (remaining.isEmpty()) {
                iter.remove()
            } else {
                entry.setValue(
                    item.copy(
                        category = remaining.first(),
                        categories = if (item.categories != null) remaining else null,
                    ),
                )
            }
        }
    }

    /**
     * Overlays queued local edits onto the authoritative mirror so the UI feels instant even offline.
     * Once ops replay and the next `changes` response arrives, the pending ops are gone and the PC's
     * authoritative state cleanly takes over.
     */
    fun withOptimisticOps(mirror: ShelfMirrorState, ops: List<PendingShelfOp>): ShelfMirrorState {
        if (ops.isEmpty()) return mirror
        val cats = LinkedHashMap(mirror.categories)
        val items = LinkedHashMap(mirror.items)
        var maxOrder = cats.values.maxOfOrNull { it.order } ?: -1

        for (op in ops) {
            when (op) {
                is PendingShelfOp.CreateCategory -> {
                    val tempId = PendingShelfOp.pendingId(op.clientId)
                    if (tempId !in cats) {
                        maxOrder += 1
                        cats[tempId] = ShelfCategory(
                            id = tempId,
                            name = op.name,
                            color = op.color,
                            order = maxOrder,
                            updated = op.createdAt,
                        )
                    }
                }
                is PendingShelfOp.UpdateCategory -> {
                    val existing = cats[op.categoryId] ?: continue
                    cats[op.categoryId] = existing.copy(
                        name = op.name ?: existing.name,
                        color = op.color ?: existing.color,
                        updated = op.createdAt,
                    )
                }
                is PendingShelfOp.DeleteCategory -> {
                    cats.remove(op.categoryId)
                    removeCategoriesFromItems(items, setOf(op.categoryId))
                }
                is PendingShelfOp.AddTextItem -> {
                    val tempId = PendingShelfOp.pendingId(op.clientId)
                    val trimmed = op.text.trim()
                    items[tempId] = ShelfItem(
                        id = tempId,
                        category = op.categoryId,
                        categories = listOf(op.categoryId),
                        kind = op.kind,
                        text = op.text,
                        title = if (op.kind == ShelfSync.KIND_LINK) extractHost(trimmed) else null,
                        url = if (op.kind == ShelfSync.KIND_LINK) trimmed else null,
                        color = if (op.kind == ShelfSync.KIND_COLOR) trimmed else null,
                        size = op.text.toByteArray(Charsets.UTF_8).size.toLong(),
                        favorite = false,
                        source = "This phone",
                        created = op.createdAt,
                        updated = op.createdAt,
                        has_file = false,
                        has_thumb = false,
                    )
                }
                is PendingShelfOp.AddFileItem -> {
                    val tempId = PendingShelfOp.pendingId(op.clientId)
                    items[tempId] = ShelfItem(
                        id = tempId,
                        category = op.categoryId,
                        categories = listOf(op.categoryId),
                        kind = op.kind,
                        name = op.name,
                        mime = op.mime,
                        size = op.size,
                        favorite = false,
                        source = "This phone",
                        created = op.createdAt,
                        updated = op.createdAt,
                        has_file = true,
                        has_thumb = false,
                    )
                }
                is PendingShelfOp.UpdateItem -> {
                    val existing = items[op.itemId] ?: continue
                    val nextCats = existing.effectiveCategories.toMutableList()
                    if (op.categoryId != null) {
                        nextCats.clear()
                        nextCats.add(op.categoryId)
                    }
                    if (op.addCategoryId != null && op.addCategoryId !in nextCats) {
                        nextCats.add(op.addCategoryId)
                    }
                    if (op.removeCategoryId != null) {
                        nextCats.remove(op.removeCategoryId)
                    }
                    if (nextCats.isEmpty()) {
                        items.remove(op.itemId)
                    } else {
                        items[op.itemId] = existing.copy(
                            favorite = op.favorite ?: existing.favorite,
                            category = nextCats.first(),
                            categories = nextCats,
                            updated = op.createdAt,
                        )
                    }
                }
                is PendingShelfOp.DeleteItem -> {
                    items.remove(op.itemId)
                }
            }
        }
        return ShelfMirrorState(cursor = mirror.cursor, categories = cats, items = items)
    }

    fun extractHost(url: String?): String? {
        if (url.isNullOrBlank()) return null
        return try {
            java.net.URI(url.trim()).host?.removePrefix("www.")
        } catch (_: Exception) {
            null
        }
    }

    /** Filters items by search query across text, title, url, name, source, and color. */
    fun matchesQuery(item: ShelfItem, query: String): Boolean {
        val q = query.trim().lowercase()
        if (q.isEmpty()) return true
        val tokens = q.split(Regex("\\s+")).filter { it.isNotEmpty() }
        return tokens.all { tok ->
            item.text?.lowercase()?.contains(tok) == true ||
                item.title?.lowercase()?.contains(tok) == true ||
                item.custom_title?.lowercase()?.contains(tok) == true ||
                item.url?.lowercase()?.contains(tok) == true ||
                item.name?.lowercase()?.contains(tok) == true ||
                item.source?.lowercase()?.contains(tok) == true ||
                item.color?.lowercase()?.contains(tok) == true
        }
    }

    /** Formats a safe SQLite FTS4 MATCH expression from arbitrary user input. */
    fun ftsQuery(raw: String): String? {
        val tokens = raw.trim()
            .replace(Regex("[^\\p{L}\\p{N}_-]+"), " ")
            .trim()
            .split(Regex("\\s+"))
            .filter { it.isNotEmpty() }
        if (tokens.isEmpty()) return null
        return tokens.joinToString(" ") { "$it*" }
    }
}

/** Why a queued local shelf operation was quarantined instead of retried. */
enum class QuarantineReason(val wire: String, val summary: String) {
    CATEGORY_UNAVAILABLE("category_unavailable", "This collection is no longer on your computer"),
    TOO_LARGE("too_large", "Too large for a collection (50 MB at most)"),
    REJECTED("rejected", "Your computer couldn't save this");

    companion object {
        fun fromWire(value: String?): QuarantineReason =
            entries.firstOrNull { it.wire == value } ?: REJECTED
    }
}

/** A pending operation moved out of the FIFO replay queue so user data is never silently lost. */
data class QuarantinedShelfOp(
    val op: PendingShelfOp,
    val reason: QuarantineReason,
    val error: String? = null,
    /** Whether an add's staged file is still on disk; checked when the row is read (off the UI thread). */
    val stagedFileExists: Boolean = true,
) {
    val opId: Long get() = op.opId
    val createdAt: Long get() = op.createdAt

    /** Computed once per row, not per recomposition. */
    val title: String = when (op) {
        is PendingShelfOp.AddFileItem -> op.name
        is PendingShelfOp.AddTextItem -> op.text.trim().replace(WHITESPACE, " ").take(80).ifEmpty { "Text clip" }
        is PendingShelfOp.CreateCategory -> "Collection “${op.name}”"
        is PendingShelfOp.UpdateCategory -> op.name?.let { "Rename collection to “$it”" } ?: "Collection change"
        is PendingShelfOp.DeleteCategory -> "Delete collection"
        is PendingShelfOp.UpdateItem -> "Clip change"
        is PendingShelfOp.DeleteItem -> "Delete clip"
    }

    /** What the person reads. Released versions stored texts for developers with some edits. */
    val explanation: String get() = error?.takeIf { it.isNotBlank() && !it.contains("HTTP") && !it.contains("PC") && !it.contains("ategory") } ?: reason.summary

    val canMoveToCategory: Boolean
        // Another category has the same size cap, so a too-large item can only be Quick Sent.
        get() = reason != QuarantineReason.TOO_LARGE && canQuickSend

    val canQuickSend: Boolean
        get() = op is PendingShelfOp.AddTextItem || (op is PendingShelfOp.AddFileItem && stagedFileExists)

    private companion object {
        val WHITESPACE = Regex("\\s+")
    }
}

/** Size limits for sharing from the phone directly into a synced shelf category (owner decision 2026-12-05). */
object ShelfShareLimits {
    const val MAX_CATEGORY_FILE_BYTES: Long = 50L * 1024L * 1024L
    const val MAX_CATEGORY_TEXT_BYTES: Int = 1024 * 1024
    const val STAGE_FREE_RESERVE_BYTES: Long = 128L * 1024L * 1024L

    fun isFileTooLarge(sizeBytes: Long): Boolean = sizeBytes > MAX_CATEGORY_FILE_BYTES
    fun isTextTooLarge(text: String): Boolean = text.toByteArray(Charsets.UTF_8).size > MAX_CATEGORY_TEXT_BYTES
}

/**
 * Live transient retry backoff: 1s → 3s → 10s → 30s → 60s plus up to +20% jitter.
 * Pure & deterministic when [jitterUnit] (0.0..1.0) is supplied in unit tests.
 */
object ShelfRetryBackoff {
    val STEPS_MS = longArrayOf(1_000L, 3_000L, 10_000L, 30_000L, 60_000L)
    const val JITTER_FRACTION = 0.20

    fun delayMs(attempt: Int, jitterUnit: Double = Math.random()): Long {
        val idx = attempt.coerceIn(0, STEPS_MS.lastIndex)
        val base = STEPS_MS[idx]
        val clampedJitter = jitterUnit.coerceIn(0.0, 1.0)
        return base + (base * JITTER_FRACTION * clampedJitter).toLong()
    }
}

sealed interface ShelfOpErrorKind {
    data object Revoked : ShelfOpErrorKind
    data class CategoryUnavailable(val status: Int) : ShelfOpErrorKind
    data object ItemGone : ShelfOpErrorKind
    data class Permanent(val status: Int, val reason: String?) : ShelfOpErrorKind
    data class Transient(val status: Int? = null) : ShelfOpErrorKind
}

/** Classifies errors thrown by [ShelfOpTransport] so permanent errors never wedge the FIFO queue. */
object ShelfOpErrorClassifier {
    private val HTTP_CODE_RE = Regex("\\bHTTP\\s+(\\d{3})\\b", RegexOption.IGNORE_CASE)

    fun classify(e: Throwable): ShelfOpErrorKind = when (e) {
        is LanRevoked -> ShelfOpErrorKind.Revoked
        is ShelfCategoryPrivate -> ShelfOpErrorKind.CategoryUnavailable(403)
        is ShelfCategoryNotFound -> ShelfOpErrorKind.CategoryUnavailable(404)
        is ShelfItemGone -> ShelfOpErrorKind.ItemGone
        is ShelfOpPermanentError -> ShelfOpErrorKind.Permanent(e.status, e.code ?: e.message)
        is ShelfOpTransientError -> ShelfOpErrorKind.Transient(e.status)
        is LanUnavailable -> ShelfOpErrorKind.Transient(null)
        is IOException -> {
            val code = e.message?.let { HTTP_CODE_RE.find(it)?.groupValues?.get(1)?.toIntOrNull() }
            when (code) {
                400, 411, 413, 422 -> ShelfOpErrorKind.Permanent(code, e.message)
                403 -> ShelfOpErrorKind.CategoryUnavailable(403)
                404 -> ShelfOpErrorKind.CategoryUnavailable(404)
                408, 429, in 500..599 -> ShelfOpErrorKind.Transient(code)
                else -> ShelfOpErrorKind.Transient(null)
            }
        }
        else -> ShelfOpErrorKind.Transient(null)
    }
}

/** Result of compacting redundant offline operations prior to replay. */
data class OpCompactionResult(
    val ops: List<PendingShelfOp>,
    val changed: Boolean,
    val filesToDelete: List<String>,
)

/**
 * Compacts redundant pending operations in FIFO order without changing the final observable state:
 * - Add(pending:X) + Delete(pending:X) cancels out (and marks any staged file for cleanup).
 * - Add(pending:X) + UpdateItem(pending:X, categoryId=C, favorite=null) folds category into the Add.
 * - Multiple UpdateItem ops for the same itemId merge their fields.
 * - UpdateItem(I) + DeleteItem(I) drops the superseded UpdateItem.
 * - CreateCategory(pending:C) + DeleteCategory(pending:C) cancels out the category, its updates,
 *   and any pending adds targeting pending:C.
 * - CreateCategory(pending:C) + UpdateCategory(pending:C) folds name/color into CreateCategory.
 * - Multiple UpdateCategory ops for the same categoryId merge; UpdateCategory + DeleteCategory drops the update.
 */
object ShelfOpCompactor {
    fun compact(ops: List<PendingShelfOp>): OpCompactionResult {
        if (ops.size < 2) return OpCompactionResult(ops, changed = false, filesToDelete = emptyList())
        val out = ArrayList<PendingShelfOp>(ops.size)
        val filesToDelete = mutableListOf<String>()
        var changed = false

        for (op in ops) {
            when (op) {
                is PendingShelfOp.DeleteItem -> {
                    val target = op.itemId
                    if (PendingShelfOp.isPendingId(target)) {
                        val addIdx = out.indexOfFirst {
                            (it is PendingShelfOp.AddTextItem && PendingShelfOp.pendingId(it.clientId) == target) ||
                                (it is PendingShelfOp.AddFileItem && PendingShelfOp.pendingId(it.clientId) == target)
                        }
                        if (addIdx >= 0) {
                            val removed = out.removeAt(addIdx)
                            if (removed is PendingShelfOp.AddFileItem) filesToDelete += removed.stagedPath
                            out.removeAll { it is PendingShelfOp.UpdateItem && it.itemId == target }
                            changed = true
                            continue
                        }
                    }
                    // Drop any earlier UpdateItem or duplicate DeleteItem for the same server item.
                    val removedPrior = out.removeAll {
                        (it is PendingShelfOp.UpdateItem && it.itemId == target) ||
                            (it is PendingShelfOp.DeleteItem && it.itemId == target)
                    }
                    if (removedPrior) changed = true
                    out += op
                }

                is PendingShelfOp.UpdateItem -> {
                    val target = op.itemId
                    val hasMembershipOp = op.addCategoryId != null || op.removeCategoryId != null
                    // Fold pure category move directly into a pending Add* if the new category isn't created after the add.
                    if (!hasMembershipOp && PendingShelfOp.isPendingId(target) && op.favorite == null && op.categoryId != null) {
                        val addIdx = out.indexOfFirst {
                            (it is PendingShelfOp.AddTextItem && PendingShelfOp.pendingId(it.clientId) == target) ||
                                (it is PendingShelfOp.AddFileItem && PendingShelfOp.pendingId(it.clientId) == target)
                        }
                        val newCatCreatedLater = PendingShelfOp.isPendingId(op.categoryId) && out.indexOfFirst {
                            it is PendingShelfOp.CreateCategory && PendingShelfOp.pendingId(it.clientId) == op.categoryId
                        } > addIdx
                        if (addIdx >= 0 && !newCatCreatedLater) {
                            out[addIdx] = when (val cur = out[addIdx]) {
                                is PendingShelfOp.AddTextItem -> cur.copy(categoryId = op.categoryId)
                                is PendingShelfOp.AddFileItem -> cur.copy(categoryId = op.categoryId)
                                else -> cur
                            }
                            changed = true
                            continue
                        }
                    }
                    // Cancel out pure add(X) followed by pure remove(X) on the same item.
                    if (op.favorite == null && op.categoryId == null && op.addCategoryId == null && op.removeCategoryId != null) {
                        val addIdx = out.indexOfLast {
                            it is PendingShelfOp.UpdateItem &&
                                it.itemId == target &&
                                it.favorite == null &&
                                it.categoryId == null &&
                                it.removeCategoryId == null &&
                                it.addCategoryId == op.removeCategoryId
                        }
                        if (addIdx >= 0) {
                            out.removeAt(addIdx)
                            changed = true
                            continue
                        }
                    }
                    if (!hasMembershipOp) {
                        val prevIdx = out.indexOfLast {
                            it is PendingShelfOp.UpdateItem &&
                                it.itemId == target &&
                                it.addCategoryId == null &&
                                it.removeCategoryId == null
                        }
                        if (prevIdx >= 0) {
                            val prev = out[prevIdx] as PendingShelfOp.UpdateItem
                            out.removeAt(prevIdx)
                            out += op.copy(
                                favorite = op.favorite ?: prev.favorite,
                                categoryId = op.categoryId ?: prev.categoryId,
                            )
                            changed = true
                            continue
                        }
                    }
                    out += op
                }

                is PendingShelfOp.DeleteCategory -> {
                    val target = op.categoryId
                    if (PendingShelfOp.isPendingId(target)) {
                        val createIdx = out.indexOfFirst {
                            it is PendingShelfOp.CreateCategory && PendingShelfOp.pendingId(it.clientId) == target
                        }
                        if (createIdx >= 0) {
                            out.removeAt(createIdx)
                            val iter = out.iterator()
                            while (iter.hasNext()) {
                                val existing = iter.next()
                                when {
                                    existing is PendingShelfOp.UpdateCategory && existing.categoryId == target -> iter.remove()
                                    existing is PendingShelfOp.UpdateItem && (existing.addCategoryId == target || existing.removeCategoryId == target) -> iter.remove()
                                    existing is PendingShelfOp.AddTextItem && existing.categoryId == target -> iter.remove()
                                    existing is PendingShelfOp.AddFileItem && existing.categoryId == target -> {
                                        filesToDelete += existing.stagedPath
                                        iter.remove()
                                    }
                                }
                            }
                            changed = true
                            continue
                        }
                    }
                    val removedPrior = out.removeAll {
                        (it is PendingShelfOp.UpdateCategory && it.categoryId == target) ||
                            (it is PendingShelfOp.DeleteCategory && it.categoryId == target)
                    }
                    if (removedPrior) changed = true
                    out += op
                }

                is PendingShelfOp.UpdateCategory -> {
                    val target = op.categoryId
                    if (PendingShelfOp.isPendingId(target)) {
                        val createIdx = out.indexOfFirst {
                            it is PendingShelfOp.CreateCategory && PendingShelfOp.pendingId(it.clientId) == target
                        }
                        if (createIdx >= 0) {
                            val cur = out[createIdx] as PendingShelfOp.CreateCategory
                            out[createIdx] = cur.copy(
                                name = op.name ?: cur.name,
                                color = op.color ?: cur.color,
                            )
                            changed = true
                            continue
                        }
                    }
                    val prevIdx = out.indexOfLast { it is PendingShelfOp.UpdateCategory && it.categoryId == target }
                    if (prevIdx >= 0) {
                        val prev = out[prevIdx] as PendingShelfOp.UpdateCategory
                        out.removeAt(prevIdx)
                        out += op.copy(
                            name = op.name ?: prev.name,
                            color = op.color ?: prev.color,
                        )
                        changed = true
                    } else {
                        out += op
                    }
                }

                else -> out += op
            }
        }

        return OpCompactionResult(ops = out, changed = changed, filesToDelete = filesToDelete)
    }
}

/** Narrow transport interface for pending-op replay (implemented by `LanClient`, mocked in unit tests). */
interface ShelfOpTransport {
    fun addTextItem(clientId: String, categoryId: String, kind: String, text: String): ShelfItem
    fun addFileItem(clientId: String, categoryId: String, kind: String, name: String, mime: String, size: Long, file: File): ShelfItem
    fun updateItem(id: String, favorite: Boolean?, categoryId: String?): ShelfItem
    fun updateItemMembership(
        id: String,
        favorite: Boolean?,
        categoryId: String?,
        addCategoryId: String?,
        removeCategoryId: String?,
    ): ShelfItem = updateItem(id, favorite, categoryId)
    fun deleteItem(id: String): Boolean
    fun createCategory(clientId: String, name: String, color: String?): ShelfCategory
    fun updateCategory(id: String, name: String?, color: String?): ShelfCategory
    fun deleteCategory(id: String): Boolean
}

/** Persistence hooks used by [ShelfOpReplayer] (implemented by `ShelfDb`, mocked in unit tests). */
interface ShelfOpStore {
    fun listPendingOps(): List<PendingShelfOp>
    fun removePendingOp(opId: Long)
    /** Moves the op out of the replay queue, keeping its payload (and staged file) for the user. */
    fun quarantinePendingOp(opId: Long, reason: QuarantineReason, error: String? = null)
    /** Bumps and returns the op's server-error retry count. */
    fun incrementOpRetry(opId: Long): Int
    /** Applies a compaction of [original] (see [ShelfOpCompactor]); must leave ops outside [original] alone. */
    fun replacePendingOps(original: List<PendingShelfOp>, compacted: List<PendingShelfOp>)
    fun listQuarantinedOps(): List<QuarantinedShelfOp>
    fun remapPendingCategory(oldCategoryId: String, newCategoryId: String)
    fun remapPendingItem(oldItemId: String, newItemId: String)
    fun upsertCategory(cat: ShelfCategory)
    fun upsertItem(item: ShelfItem)
    fun deleteItemLocal(id: String)
    fun deleteCategoryLocal(id: String)
}

data class ReplaySummary(
    val applied: Int = 0,
    val dropped: Int = 0,
    val remaining: Int = 0,
    val stoppedByNetwork: Boolean = false,
    val revoked: Boolean = false,
    val quarantined: Int = 0,
    val transientStatus: Int? = null,
)

/**
 * Replays queued local edits in FIFO order against the PC.
 * - Compacts redundant offline ops before replay (e.g. add+delete cancels out).
 * - Preserves `client_id` across retries so creates are idempotent.
 * - Remaps offline-created `pending:<clientId>` category/item ids once the PC assigns real ids.
 * - Stops immediately on transient errors (network / 408 / 429 / 5xx) for caller backoff retry;
 *   quarantines repeated 5xx errors after [MAX_SERVER_ERROR_RETRIES] so a broken item never wedges the queue.
 * - Quarantines permanent rejections (400 / 413 / 422) AND offline adds whose category disappeared or
 *   became private (403 / 404) while preserving staged files, so user data is never silently lost and
 *   subsequent ops continue syncing.
 */
object ShelfOpReplayer {
    const val MAX_SERVER_ERROR_RETRIES = 5

    fun replayAll(
        store: ShelfOpStore,
        transport: ShelfOpTransport,
        shouldStop: () -> Boolean = { false },
    ): ReplaySummary {
        // Compact redundant offline ops once before starting replay.
        val initialOps = store.listPendingOps()
        if (initialOps.size >= 2) {
            val compacted = ShelfOpCompactor.compact(initialOps)
            if (compacted.changed) {
                store.replacePendingOps(initialOps, compacted.ops)
                for (path in compacted.filesToDelete) {
                    try { File(path).delete() } catch (_: Exception) {}
                }
            }
        }

        var applied = 0
        var dropped = 0
        var quarantined = 0
        while (!shouldStop()) {
            val ops = store.listPendingOps()
            if (ops.isEmpty()) return ReplaySummary(applied, dropped, 0, stoppedByNetwork = false, quarantined = quarantined)
            val op = ops.first()
            try {
                when (op) {
                    is PendingShelfOp.CreateCategory -> {
                        val created = transport.createCategory(op.clientId, op.name, op.color)
                        val tempId = PendingShelfOp.pendingId(op.clientId)
                        store.upsertCategory(created)
                        store.remapPendingCategory(tempId, created.id)
                        store.removePendingOp(op.opId)
                        applied++
                    }
                    is PendingShelfOp.UpdateCategory -> {
                        if (PendingShelfOp.isPendingId(op.categoryId)) {
                            store.removePendingOp(op.opId); dropped++; continue
                        }
                        val updated = transport.updateCategory(op.categoryId, op.name, op.color)
                        store.upsertCategory(updated)
                        store.removePendingOp(op.opId)
                        applied++
                    }
                    is PendingShelfOp.DeleteCategory -> {
                        if (!PendingShelfOp.isPendingId(op.categoryId)) {
                            transport.deleteCategory(op.categoryId)
                        }
                        store.deleteCategoryLocal(op.categoryId)
                        store.removePendingOp(op.opId)
                        applied++
                    }
                    is PendingShelfOp.AddTextItem -> {
                        if (PendingShelfOp.isPendingId(op.categoryId)) {
                            store.quarantinePendingOp(op.opId, QuarantineReason.CATEGORY_UNAVAILABLE, "Its new collection couldn't be made on your computer")
                            quarantined++
                            continue
                        }
                        val created = transport.addTextItem(op.clientId, op.categoryId, op.kind, op.text)
                        val tempId = PendingShelfOp.pendingId(op.clientId)
                        store.upsertItem(created)
                        store.remapPendingItem(tempId, created.id)
                        store.removePendingOp(op.opId)
                        applied++
                    }
                    is PendingShelfOp.AddFileItem -> {
                        val file = File(op.stagedPath)
                        if (!file.exists()) {
                            store.removePendingOp(op.opId)
                            dropped++
                            continue
                        }
                        if (PendingShelfOp.isPendingId(op.categoryId)) {
                            // Keep staged file intact so user can move or Quick Send it.
                            store.quarantinePendingOp(op.opId, QuarantineReason.CATEGORY_UNAVAILABLE, "Its new collection couldn't be made on your computer")
                            quarantined++
                            continue
                        }
                        val created = transport.addFileItem(
                            op.clientId, op.categoryId, op.kind, op.name, op.mime, file.length(), file,
                        )
                        val tempId = PendingShelfOp.pendingId(op.clientId)
                        store.upsertItem(created)
                        store.remapPendingItem(tempId, created.id)
                        file.delete()
                        store.removePendingOp(op.opId)
                        applied++
                    }
                    is PendingShelfOp.UpdateItem -> {
                        if (PendingShelfOp.isPendingId(op.itemId)) {
                            store.removePendingOp(op.opId); dropped++; continue
                        }
                        val updated = if (op.addCategoryId != null || op.removeCategoryId != null) {
                            transport.updateItemMembership(
                                op.itemId,
                                op.favorite,
                                op.categoryId,
                                op.addCategoryId,
                                op.removeCategoryId,
                            )
                        } else {
                            transport.updateItem(op.itemId, op.favorite, op.categoryId)
                        }
                        store.upsertItem(updated)
                        store.removePendingOp(op.opId)
                        applied++
                    }
                    is PendingShelfOp.DeleteItem -> {
                        if (!PendingShelfOp.isPendingId(op.itemId)) {
                            transport.deleteItem(op.itemId)
                        }
                        store.deleteItemLocal(op.itemId)
                        store.removePendingOp(op.opId)
                        applied++
                    }
                }
            } catch (e: IOException) {
                when (val kind = ShelfOpErrorClassifier.classify(e)) {
                    ShelfOpErrorKind.Revoked -> {
                        return ReplaySummary(
                            applied = applied,
                            dropped = dropped,
                            remaining = store.listPendingOps().size,
                            stoppedByNetwork = false,
                            revoked = true,
                            quarantined = quarantined,
                        )
                    }
                    is ShelfOpErrorKind.CategoryUnavailable -> {
                        if (op is PendingShelfOp.AddTextItem || op is PendingShelfOp.AddFileItem) {
                            // Never silently delete user content whose target category was deleted/made private.
                            val detail = if (kind.status == 403) "Your computer no longer shares this collection" else "This collection was deleted on your computer"
                            store.quarantinePendingOp(op.opId, QuarantineReason.CATEGORY_UNAVAILABLE, detail)
                            quarantined++
                        } else {
                            store.removePendingOp(op.opId)
                            dropped++
                        }
                    }
                    ShelfOpErrorKind.ItemGone -> {
                        store.removePendingOp(op.opId)
                        dropped++
                    }
                    is ShelfOpErrorKind.Permanent -> {
                        val reason = if (kind.status == 413) QuarantineReason.TOO_LARGE else QuarantineReason.REJECTED
                        // Preserve staged file on quarantine so the user can Quick Send or delete it.
                        store.quarantinePendingOp(op.opId, reason, null)
                        quarantined++
                    }
                    is ShelfOpErrorKind.Transient -> {
                        if (kind.status != null && kind.status in 500..599) {
                            val retries = store.incrementOpRetry(op.opId)
                            if (retries >= MAX_SERVER_ERROR_RETRIES) {
                                store.quarantinePendingOp(op.opId, QuarantineReason.REJECTED, null)
                                quarantined++
                                continue
                            }
                        }
                        return ReplaySummary(
                            applied = applied,
                            dropped = dropped,
                            remaining = store.listPendingOps().size,
                            stoppedByNetwork = true,
                            quarantined = quarantined,
                            transientStatus = kind.status,
                        )
                    }
                }
            }
        }
        return ReplaySummary(applied, dropped, store.listPendingOps().size, stoppedByNetwork = false, quarantined = quarantined)
    }
}

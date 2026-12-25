package dev.cloudwind.app

import dev.cloudwind.core.OutboxItem
import kotlin.math.roundToInt

enum class BatchDirection { RECEIVING, SENDING }

/**
 * Snapshot of a single Android batch notification (either ongoing determinate progress or the
 * final completion notification posted under the exact same [notificationId]).
 */
data class BatchNotificationModel(
    val notificationId: Int,
    val direction: BatchDirection,
    val title: String,
    val text: String,
    val progress: Int,
    val progressMax: Int,
    val ongoing: Boolean,
    val onlyAlertOnce: Boolean,
    val isComplete: Boolean,
    val isFailure: Boolean,
)

object BatchProgressMath {
    const val PROGRESS_MAX = 1000
    private const val BATCH_NOTIF_BASE = 2_000_000
    private const val BATCH_NOTIF_SPAN = 1_000_000

    /** Stable notification ID per batch, clear of app IDs (1..9), summary/failure (998..999) and per-item IDs (1000..1_000_999). */
    fun notificationIdForBatch(batchId: String): Int {
        var h = 2166136261L
        for (ch in batchId) {
            h = h xor ch.code.toLong()
            h = (h * 16777619L) and 0xFFFF_FFFFL
        }
        return BATCH_NOTIF_BASE + (h % BATCH_NOTIF_SPAN).toInt()
    }

    /** Monotonic progress in 0..1000 anchored to item count (done/total), smoothed by bytes when available. */
    fun permille(done: Int, total: Int, bytesDone: Long, bytesTotal: Long): Int {
        if (total <= 0) return 0
        if (done >= total) return PROGRESS_MAX
        val base = done.toDouble() / total.toDouble()
        val ceil = ((done + 1).toDouble() / total.toDouble()).coerceAtMost(0.995)
        val frac = if (bytesTotal > 0L && bytesDone > 0L) {
            (bytesDone.toDouble() / bytesTotal.toDouble()).coerceIn(0.0, 0.995).coerceIn(base, ceil)
        } else {
            base
        }
        return (frac * PROGRESS_MAX).roundToInt().coerceIn(0, PROGRESS_MAX)
    }

    fun pcLabel(pcName: String?): String =
        pcName?.trim()?.takeIf { it.isNotEmpty() } ?: "your computer"
}

/**
 * Thread-safe state machine for ONE multi-item transfer batch (either phone -> PC or PC -> phone).
 * Updates one notification ID in place while transferring and morphs it into a single completion
 * notification when done.
 */
class BatchTransferTracker(
    val direction: BatchDirection,
    val batchId: String,
    pcName: String?,
    initialTotalItems: Int,
    initialTotalBytes: Long,
) {
    val notificationId: Int = BatchProgressMath.notificationIdForBatch(batchId)
    private val pcLabel: String = BatchProgressMath.pcLabel(pcName)
    private var totalItems: Int = initialTotalItems.coerceAtLeast(1)
    private var totalBytes: Long = initialTotalBytes.coerceAtLeast(0L)
    private val completedIds = HashSet<String>()
    private val failedIds = HashSet<String>()
    private var completedBytes: Long = 0L
    private val inFlightBytes = HashMap<String, Long>()
    private var lastByteEmitMs: Long = 0L
    private var finished: Boolean = false

    @Synchronized
    fun isFinished(): Boolean = finished

    @Synchronized
    fun doneCount(): Int = completedIds.size

    @Synchronized
    fun failedCount(): Int = failedIds.size

    @Synchronized
    fun totalCount(): Int = totalItems

    @Synchronized
    fun expandTarget(newTotalItems: Int, newTotalBytes: Long) {
        if (newTotalItems > totalItems) totalItems = newTotalItems
        if (newTotalBytes > totalBytes) totalBytes = newTotalBytes
    }

    @Synchronized
    fun onStart(nowMs: Long = 0L): BatchNotificationModel {
        lastByteEmitMs = nowMs
        return buildProgressModel()
    }

    @Synchronized
    fun onItemBytes(
        itemId: String,
        bytesSoFar: Long,
        nowMs: Long,
        minIntervalMs: Long = DEFAULT_BYTE_THROTTLE_MS,
    ): BatchNotificationModel? {
        if (finished || itemId in completedIds) return null
        val prev = inFlightBytes[itemId] ?: 0L
        if (bytesSoFar > prev) inFlightBytes[itemId] = bytesSoFar
        if (nowMs - lastByteEmitMs < minIntervalMs) return null
        lastByteEmitMs = nowMs
        return buildProgressModel()
    }

    @Synchronized
    fun onItemDone(itemId: String, itemSize: Long, nowMs: Long = 0L): BatchNotificationModel {
        if (finished) return buildCompletionModel(interruptedRemainingAsFailed = false)
        inFlightBytes.remove(itemId)
        failedIds.remove(itemId)
        if (completedIds.add(itemId)) {
            completedBytes += itemSize.coerceAtLeast(0L)
        }
        lastByteEmitMs = nowMs
        return if (completedIds.size + failedIds.size >= totalItems) {
            finished = true
            buildCompletionModel(interruptedRemainingAsFailed = false)
        } else {
            buildProgressModel()
        }
    }

    @Synchronized
    fun onItemFailed(itemId: String, nowMs: Long = 0L): BatchNotificationModel {
        if (finished) return buildCompletionModel(interruptedRemainingAsFailed = false)
        inFlightBytes.remove(itemId)
        if (itemId !in completedIds) {
            failedIds.add(itemId)
        }
        lastByteEmitMs = nowMs
        return if (completedIds.size + failedIds.size >= totalItems) {
            finished = true
            buildCompletionModel(interruptedRemainingAsFailed = false)
        } else {
            buildProgressModel()
        }
    }

    @Synchronized
    fun finish(interruptedRemainingAsFailed: Boolean = true): BatchNotificationModel {
        finished = true
        inFlightBytes.clear()
        return buildCompletionModel(interruptedRemainingAsFailed)
    }

    private fun bytesDone(): Long {
        var inFlight = 0L
        for (v in inFlightBytes.values) inFlight += v
        val sum = completedBytes + inFlight
        return if (totalBytes > 0L) sum.coerceAtMost(totalBytes) else sum
    }

    private fun buildProgressModel(): BatchNotificationModel {
        val done = completedIds.size.coerceAtMost(totalItems)
        val permille = BatchProgressMath.permille(done, totalItems, bytesDone(), totalBytes)
        val title = when (direction) {
            BatchDirection.RECEIVING -> "Receiving $done of $totalItems from $pcLabel"
            BatchDirection.SENDING -> "Sending $done of $totalItems to $pcLabel"
        }
        val text = when (direction) {
            BatchDirection.RECEIVING -> "Saving to Downloads"
            BatchDirection.SENDING -> "Sending over Wi-Fi"
        }
        return BatchNotificationModel(
            notificationId = notificationId,
            direction = direction,
            title = title,
            text = text,
            progress = permille,
            progressMax = BatchProgressMath.PROGRESS_MAX,
            ongoing = true,
            onlyAlertOnce = true,
            isComplete = false,
            isFailure = false,
        )
    }

    private fun buildCompletionModel(interruptedRemainingAsFailed: Boolean): BatchNotificationModel {
        val succeeded = completedIds.size.coerceAtMost(totalItems)
        val failed = if (interruptedRemainingAsFailed) {
            (totalItems - succeeded).coerceAtLeast(0)
        } else {
            failedIds.size.coerceAtMost((totalItems - succeeded).coerceAtLeast(0))
        }
        val past = if (direction == BatchDirection.RECEIVING) "received" else "sent"
        val inf = if (direction == BatchDirection.RECEIVING) "receive" else "send"
        val title = when {
            failed == 0 -> "$succeeded ${if (succeeded == 1) "file" else "files"} $past"
            succeeded == 0 -> "Couldn't $inf $totalItems ${if (totalItems == 1) "file" else "files"}"
            else -> "$succeeded of $totalItems $past, $failed failed"
        }
        val text = when (direction) {
            BatchDirection.RECEIVING -> "From $pcLabel"
            BatchDirection.SENDING -> "To $pcLabel"
        }
        return BatchNotificationModel(
            notificationId = notificationId,
            direction = direction,
            title = title,
            text = text,
            progress = 0,
            progressMax = 0,
            ongoing = false,
            onlyAlertOnce = false,
            isComplete = true,
            isFailure = failed > 0,
        )
    }

    companion object {
        const val DEFAULT_BYTE_THROTTLE_MS = 250L
    }
}

/**
 * Coordinates PC -> phone outbox batch notifications across 100-item listing pages and handles
 * backward-compatible coalescing when talking to an older PC that sends no `batch_id` metadata.
 */
class BatchReceiveCoordinator {
    private val activeBatches = LinkedHashMap<String, BatchTransferTracker>()
    private var unbatchedBurst: BatchTransferTracker? = null
    private var unbatchedLastActivityMs: Long = 0L
    private var unbatchedSeq: Int = 0

    sealed interface ItemPlan {
        data object SingleItem : ItemPlan
        data class Batched(
            val tracker: BatchTransferTracker,
            val initialNotification: BatchNotificationModel?,
        ) : ItemPlan
    }

    /**
     * Decide whether each actionable item in a listing page should use a batch progress notification
     * or keep single-item notification behavior.
     */
    @Synchronized
    fun preparePage(
        actionable: List<OutboxItem>,
        pcName: String?,
        nowMs: Long,
    ): Map<String, ItemPlan> {
        val plans = HashMap<String, ItemPlan>(actionable.size)
        val unbatchedItems = actionable.filter { it.batch_id.isNullOrBlank() || (it.batch_total ?: 0) <= 1 }
        val burstStillWarm = unbatchedBurst != null && !unbatchedBurst!!.isFinished() &&
            (nowMs - unbatchedLastActivityMs) <= UNBATCHED_COALESCE_WINDOW_MS
        val coalesceUnbatched = unbatchedItems.size > 1 || (unbatchedItems.isNotEmpty() && burstStillWarm)

        var unbatchedTracker: BatchTransferTracker? = null
        var unbatchedFirstNotif: BatchNotificationModel? = null
        if (coalesceUnbatched) {
            val pageBytes = unbatchedItems.sumOf { it.size.coerceAtLeast(0L) }
            val existing = unbatchedBurst?.takeIf { !it.isFinished() && burstStillWarm }
            if (existing != null) {
                existing.expandTarget(existing.doneCount() + existing.failedCount() + unbatchedItems.size, pageBytes)
                unbatchedTracker = existing
            } else {
                unbatchedSeq++
                val created = BatchTransferTracker(
                    direction = BatchDirection.RECEIVING,
                    batchId = "unbatched-recv-$unbatchedSeq",
                    pcName = pcName,
                    initialTotalItems = unbatchedItems.size,
                    initialTotalBytes = pageBytes,
                )
                unbatchedBurst = created
                unbatchedTracker = created
                unbatchedFirstNotif = created.onStart(nowMs)
            }
            unbatchedLastActivityMs = nowMs
        } else if (!burstStillWarm) {
            unbatchedBurst = null
        }

        val announcedInPage = HashSet<String>()
        var unbatchedAnnounced = false
        for (item in actionable) {
            val bid = item.batch_id?.takeIf { it.isNotBlank() }
            val bTotal = item.batch_total ?: 0
            if (bid != null && bTotal > 1) {
                val existing = activeBatches[bid]
                val (tracker, initial) = if (existing != null && !existing.isFinished()) {
                    existing.expandTarget(bTotal, item.batch_bytes ?: 0L)
                    existing to null
                } else {
                    val created = BatchTransferTracker(
                        direction = BatchDirection.RECEIVING,
                        batchId = bid,
                        pcName = pcName,
                        initialTotalItems = bTotal,
                        initialTotalBytes = item.batch_bytes ?: 0L,
                    )
                    activeBatches[bid] = created
                    val notif = if (announcedInPage.add(bid)) created.onStart(nowMs) else null
                    created to notif
                }
                plans[item.id] = ItemPlan.Batched(tracker, initial)
            } else if (unbatchedTracker != null) {
                val initial = if (!unbatchedAnnounced) {
                    unbatchedAnnounced = true
                    unbatchedFirstNotif
                } else {
                    null
                }
                plans[item.id] = ItemPlan.Batched(unbatchedTracker, initial)
            } else {
                plans[item.id] = ItemPlan.SingleItem
            }
        }
        return plans
    }

    /**
     * Finalize any batches touched in this page when the pass ends (either because there are no
     * more pages or because the download stopped/errored), ensuring no stuck ongoing notifications.
     */
    @Synchronized
    fun finalizePage(
        touchedTrackers: Collection<BatchTransferTracker>,
        hasMorePages: Boolean,
        interrupted: Boolean,
        nowMs: Long,
    ): List<BatchNotificationModel> {
        val finals = mutableListOf<BatchNotificationModel>()
        val seenIds = HashSet<Int>()
        for (tracker in touchedTrackers) {
            if (!seenIds.add(tracker.notificationId)) continue
            if (tracker.isFinished()) {
                activeBatches.remove(tracker.batchId)
                if (unbatchedBurst === tracker) unbatchedBurst = null
                continue
            }
            if (interrupted || !hasMorePages) {
                finals += tracker.finish(interruptedRemainingAsFailed = true)
                activeBatches.remove(tracker.batchId)
                if (unbatchedBurst === tracker) unbatchedBurst = null
            } else if (unbatchedBurst === tracker) {
                unbatchedLastActivityMs = nowMs
            }
        }
        return finals
    }

    @Synchronized
    fun reset() {
        activeBatches.clear()
        unbatchedBurst = null
        unbatchedLastActivityMs = 0L
    }

    companion object {
        const val UNBATCHED_COALESCE_WINDOW_MS = 5_000L
    }
}

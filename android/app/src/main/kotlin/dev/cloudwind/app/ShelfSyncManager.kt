package dev.cloudwind.app

import android.content.Context
import android.util.Log
import dev.cloudwind.core.LanClient
import dev.cloudwind.core.LanRevoked
import dev.cloudwind.core.LanUnavailable
import dev.cloudwind.core.ShelfCategory
import dev.cloudwind.core.ShelfItem
import dev.cloudwind.core.ShelfSync
import dev.cloudwind.core.ShelfSyncUnsupported
import dev.cloudwind.core.addShelfFileItem
import dev.cloudwind.core.addShelfTextItem
import dev.cloudwind.core.createShelfCategory
import dev.cloudwind.core.deleteShelfCategory
import dev.cloudwind.core.deleteShelfItem
import dev.cloudwind.core.shelfChanges
import dev.cloudwind.core.updateShelfCategory
import dev.cloudwind.core.updateShelfItem
import java.io.File
import java.io.IOException
import java.net.Socket
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference
import java.util.concurrent.locks.ReentrantLock

/**
 * Coordinates two-way shelf sync over the shared [LanSession] client:
 *  - Replays queued offline edits (`pending_ops`) in FIFO order with idempotent `client_id`s.
 *  - Pulls `/lan/v1/shelf/changes` (long-poll in foreground, `wait=0` in background) and follows
 *    `more:true` pages immediately.
 *  - Detects older PCs (404) and records `pcUnsupported` so the UI quietly hides sync features.
 */
class ShelfSyncManager(context: Context) {
    private val ctx = context.applicationContext
    private val db = ShelfDb(ctx)
    private val secure = SecureStore(ctx)
    private val settings = Settings(ctx)

    sealed interface Outcome {
        data object Unpaired : Outcome
        data object Revoked : Outcome
        data object OffNetwork : Outcome
        data object PcNotFound : Outcome
        /** PC returned 404 on `/lan/v1/shelf/changes` (or pairing has no LAN fingerprint). */
        data object Unsupported : Outcome
        data object Busy : Outcome
        data class Synced(
            val pages: Int,
            val changed: Boolean,
            val replayed: Int,
            val pendingRemaining: Int,
        ) : Outcome
    }

    /** Replays any queued local edits right now over the shared LAN link. */
    fun replayPendingNow(shouldStop: () -> Boolean = { false }): ReplaySummary {
        if (!secure.hasPairing() || !Device.onLocalNetwork(ctx)) {
            return ReplaySummary(remaining = db.pendingCount())
        }
        if (!replayLock.tryLock()) return ReplaySummary(remaining = db.pendingCount())
        try {
            if (db.pendingCount() == 0) return ReplaySummary()
            val lan = try {
                LanSession.obtain(ctx) ?: return ReplaySummary(remaining = db.pendingCount(), stoppedByNetwork = true)
            } catch (_: LanRevoked) {
                RevocationHandler.handleRevoked(ctx)
                return ReplaySummary(remaining = db.pendingCount(), revoked = true)
            }
            val summary = ShelfOpReplayer.replayAll(db, LanTransport(lan, shouldStop), shouldStop)
            if (summary.revoked) {
                RevocationHandler.handleRevoked(ctx)
            } else if (summary.stoppedByNetwork && summary.transientStatus == null) {
                LanSession.invalidate(lan)
            } else if (summary.applied > 0 || summary.quarantined > 0) {
                Log.d(TAG, "replayed ${summary.applied} shelf edit(s), quarantined=${summary.quarantined}")
            }
            return summary
        } finally {
            replayLock.unlock()
        }
    }

    /**
     * Interrupts any idle foreground long-poll (`wait > 0`) so a manual "Sync now" can acquire
     * [syncLock] immediately without returning [Outcome.Busy].
     */
    fun interruptLongPoll(): Boolean {
        val sock = activeLongPollSocket.getAndSet(null) ?: return false
        longPollInterrupted.set(true)
        try { sock.close() } catch (_: IOException) {}
        return true
    }

    /**
     * Manual "Sync now" entry point: interrupts any parked foreground long-poll so we don't
     * silently fail with [Outcome.Busy], waits briefly for the lock, and runs an immediate
     * replay + pull (`waitSecs = 0`). Returns [Outcome.Busy] only if an active transfer/sync is
     * genuinely running right now.
     */
    fun syncNow(shouldStop: () -> Boolean = { false }): Outcome {
        interruptLongPoll()
        val acquired = try {
            syncLock.tryLock(MANUAL_SYNC_WAIT_MS, TimeUnit.MILLISECONDS)
        } catch (_: InterruptedException) {
            Thread.currentThread().interrupt()
            false
        }
        if (!acquired) return Outcome.Busy
        return try {
            syncOnceLocked(waitSecs = 0, shouldStop = shouldStop, forceDiscovery = true)
        } finally {
            syncLock.unlock()
        }
    }

    /**
     * One sync cycle: replay pending edits (if any), then pull `/lan/v1/shelf/changes` (following `more:true`).
     * Safe to call from the foreground long-poll loop (`waitSecs = 25`) and on-demand `OutboxWorker` (`waitSecs = 0`).
     */
    fun syncOnce(
        waitSecs: Int,
        shouldStop: () -> Boolean = { false },
        connection: LanClient? = null,
    ): Outcome {
        if (!syncLock.tryLock()) return Outcome.Busy
        return try {
            syncOnceLocked(waitSecs, shouldStop, connection)
        } finally {
            syncLock.unlock()
        }
    }

    private fun syncOnceLocked(
        waitSecs: Int,
        shouldStop: () -> Boolean,
        connection: LanClient? = null,
        forceDiscovery: Boolean = false,
    ): Outcome {
        try {
            if (!secure.hasPairing()) return Outcome.Unpaired
            if (connection == null && !Device.onLocalNetwork(ctx)) return Outcome.OffNetwork
            if (!LanSession.hasLanPairing(ctx)) {
                db.pcUnsupported = true
                return Outcome.Unsupported
            }
            var lan = connection ?: LanSession.obtain(ctx, forceDiscovery = forceDiscovery, shouldStop = shouldStop) ?: return Outcome.PcNotFound
            val replayed = replayLocked(lan, shouldStop)
            if (replayed.revoked) {
                RevocationHandler.handleRevoked(ctx)
                return Outcome.Revoked
            }
            if (replayed.stoppedByNetwork && replayed.transientStatus == null) {
                if (connection != null) return Outcome.PcNotFound
                LanSession.invalidate(lan)
                lan = LanSession.obtain(ctx) ?: return Outcome.PcNotFound
            }

            var pages = 0
            var changed = replayed.applied > 0 || replayed.dropped > 0 || replayed.quarantined > 0
            var currentWait = ShelfSync.clampWait(waitSecs)

            while (!shouldStop() && pages < MAX_PAGES_PER_SYNC) {
                val res = try {
                    fetchChangesTracked(lan, db.cursor, currentWait)
                } catch (_: ShelfSyncUnsupported) {
                    db.pcUnsupported = true
                    return Outcome.Unsupported
                } catch (e: LanRevoked) {
                    throw e
                } catch (e: IOException) {
                    if (currentWait > 0 && longPollInterrupted.getAndSet(false)) {
                        // Interrupted intentionally by manual Sync now: yield syncLock cleanly without dropping LanSession.
                        return Outcome.Busy
                    }
                    if (connection != null) {
                        return if (pages > 0) {
                            Outcome.Synced(pages, changed, replayed.applied, db.pendingCount())
                        } else {
                            Outcome.PcNotFound
                        }
                    }
                    LanSession.invalidate(lan)
                    if (pages > 0) {
                        return Outcome.Synced(pages, changed, replayed.applied, db.pendingCount())
                    }
                    // Retry once on a fresh connection if the pooled socket was stale.
                    val retryLan = LanSession.obtain(ctx) ?: run {
                        settings.pcOnNetwork = false
                        Log.d(TAG, "shelf sync failed: ${e.javaClass.simpleName}")
                        return Outcome.PcNotFound
                    }
                    lan = retryLan
                    try {
                        fetchChangesTracked(lan, db.cursor, currentWait)
                    } catch (_: ShelfSyncUnsupported) {
                        db.pcUnsupported = true
                        return Outcome.Unsupported
                    } catch (e2: LanRevoked) {
                        throw e2
                    } catch (_: IOException) {
                        if (currentWait > 0 && longPollInterrupted.getAndSet(false)) {
                            return Outcome.Busy
                        }
                        LanSession.invalidate(lan)
                        settings.pcOnNetwork = false
                        return Outcome.PcNotFound
                    }
                }

                pages++
                settings.pcOnNetwork = true
                val hasDelta = res.full ||
                    res.categories.isNotEmpty() ||
                    res.items.isNotEmpty() ||
                    res.deleted.categories.isNotEmpty() ||
                    res.deleted.items.isNotEmpty()
                if (hasDelta) changed = true
                db.applyChanges(res)

                if (!res.more) break
                currentWait = 0
            }

            // If new ops arrived while we were waiting in long-poll, flush them now.
            val tail = if (!shouldStop() && !replayed.stoppedByNetwork && db.pendingCount() > 0) replayLocked(lan, shouldStop) else ReplaySummary()
            if (tail.revoked) {
                RevocationHandler.handleRevoked(ctx)
                return Outcome.Revoked
            }
            val tailReplayed = tail.applied
            val anyChanged = changed || tailReplayed > 0 || tail.quarantined > 0
            if (anyChanged) {
                Log.d(TAG, "shelf synced: pages=$pages replayed=${replayed.applied + tailReplayed} quarantined=${replayed.quarantined + tail.quarantined}")
            }
            return Outcome.Synced(
                pages = pages,
                changed = anyChanged,
                replayed = replayed.applied + tailReplayed,
                pendingRemaining = db.pendingCount(),
            )
        } catch (_: LanRevoked) {
            RevocationHandler.handleRevoked(ctx)
            return Outcome.Revoked
        } catch (e: LanUnavailable) {
            if (connection == null) {
                LanSession.invalidate()
                settings.pcOnNetwork = false
            }
            Log.d(TAG, "shelf sync unavailable: ${e.javaClass.simpleName}")
            return Outcome.PcNotFound
        } catch (e: RuntimeException) {
            if (connection == null) LanSession.invalidate()
            Log.w(TAG, "shelf sync error: ${e.javaClass.simpleName}")
            return Outcome.PcNotFound
        }
    }

    private fun fetchChangesTracked(lan: LanClient, since: String?, waitSecs: Int) =
        if (waitSecs > 0) {
            longPollInterrupted.set(false)
            try {
                lan.shelfChanges(since = since, waitSecs = waitSecs) { sock ->
                    activeLongPollSocket.set(sock)
                }
            } finally {
                activeLongPollSocket.set(null)
            }
        } else {
            lan.shelfChanges(since = since, waitSecs = 0)
        }

    private fun replayLocked(lan: LanClient, shouldStop: () -> Boolean): ReplaySummary {
        if (!replayLock.tryLock()) return ReplaySummary(remaining = db.pendingCount())
        try {
            if (db.pendingCount() == 0) return ReplaySummary()
            return ShelfOpReplayer.replayAll(db, LanTransport(lan, shouldStop), shouldStop)
        } finally {
            replayLock.unlock()
        }
    }

    private class LanTransport(
        private val lan: LanClient,
        private val shouldStop: () -> Boolean,
    ) : ShelfOpTransport {
        override fun addTextItem(clientId: String, categoryId: String, kind: String, text: String): ShelfItem =
            lan.addShelfTextItem(clientId, categoryId, kind, text)

        override fun addFileItem(
            clientId: String,
            categoryId: String,
            kind: String,
            name: String,
            mime: String,
            size: Long,
            file: File,
        ): ShelfItem = lan.addShelfFileItem(
            clientId = clientId,
            categoryId = categoryId,
            kind = kind,
            name = name,
            mime = mime,
            size = size,
            openStream = { file.inputStream().buffered() },
            shouldStop = shouldStop,
        )

        override fun updateItem(id: String, favorite: Boolean?, categoryId: String?): ShelfItem =
            lan.updateShelfItem(id, favorite, categoryId)

        override fun updateItemMembership(
            id: String,
            favorite: Boolean?,
            categoryId: String?,
            addCategoryId: String?,
            removeCategoryId: String?,
        ): ShelfItem = lan.updateShelfItem(id, favorite, categoryId, addCategoryId, removeCategoryId)

        override fun deleteItem(id: String): Boolean = lan.deleteShelfItem(id)

        override fun createCategory(clientId: String, name: String, color: String?): ShelfCategory =
            lan.createShelfCategory(clientId, name, color)

        override fun updateCategory(id: String, name: String?, color: String?): ShelfCategory =
            lan.updateShelfCategory(id, name, color)

        override fun deleteCategory(id: String): Boolean = lan.deleteShelfCategory(id)
    }

    companion object {
        private const val TAG = "CloudwindShelf"
        private const val MAX_PAGES_PER_SYNC = 50
        private const val MANUAL_SYNC_WAIT_MS = 1500L
        private val syncLock = ReentrantLock()
        private val replayLock = ReentrantLock()
        private val activeLongPollSocket = AtomicReference<Socket?>(null)
        private val longPollInterrupted = AtomicBoolean(false)
    }
}

/** User-facing status text for manual "Sync now" actions (pure, JVM-tested). */
object SyncNowStatus {
    fun messageFor(outcome: ShelfSyncManager.Outcome, pcName: String): String {
        val pc = pcName.trim().ifEmpty { "PC" }
        return when (outcome) {
            is ShelfSyncManager.Outcome.Synced -> when {
                outcome.replayed > 0 -> "Synced ${outcome.replayed} edit(s) with $pc"
                outcome.changed -> "Synced with $pc"
                else -> "Up to date with $pc"
            }
            ShelfSyncManager.Outcome.Busy -> "Already syncing"
            ShelfSyncManager.Outcome.OffNetwork -> "Connect to Wi-Fi to sync"
            // Only reported while on Wi-Fi, so the likely causes are a sleeping PC, another network,
            // or Windows Firewall (Public profile) / router client isolation blocking the port.
            ShelfSyncManager.Outcome.PcNotFound -> "Couldn't reach $pc. Check it's on this Wi-Fi and its firewall allows Slipstream."
            ShelfSyncManager.Outcome.Unsupported -> "Update Slipstream on $pc"
            ShelfSyncManager.Outcome.Unpaired, ShelfSyncManager.Outcome.Revoked -> "Pair your PC to sync"
        }
    }
}

/** Backoff schedule for the foreground shelf long-poll loop (pure, JVM-tested). */
object ShelfPolling {
    private const val SEC = 1000L

    fun nextDelayMs(outcome: ShelfSyncManager.Outcome, prevMs: Long, elapsedMs: Long): Long = when (outcome) {
        is ShelfSyncManager.Outcome.Synced -> when {
            outcome.changed -> 0L
            elapsedMs < 5 * SEC -> 3 * SEC // PC answered immediately with no changes: avoid tight loop
            else -> 0L
        }
        ShelfSyncManager.Outcome.PcNotFound -> (prevMs * 2).coerceIn(10 * SEC, 2 * 60 * SEC)
        ShelfSyncManager.Outcome.OffNetwork -> 15 * SEC
        ShelfSyncManager.Outcome.Unsupported -> 10 * 60 * SEC
        ShelfSyncManager.Outcome.Busy -> 3 * SEC
        ShelfSyncManager.Outcome.Unpaired -> 10 * SEC
        ShelfSyncManager.Outcome.Revoked -> 0L
    }
}

package dev.cloudwind.app

import android.content.ContentResolver
import android.content.ContentValues
import android.content.Context
import android.net.Uri
import android.os.Bundle
import android.os.Environment
import android.os.ParcelFileDescriptor
import android.os.StatFs
import android.provider.MediaStore
import android.util.Log
import android.webkit.MimeTypeMap
import androidx.work.BackoffPolicy
import androidx.work.CoroutineWorker
import androidx.work.ExistingWorkPolicy
import androidx.work.ForegroundInfo
import androidx.work.OneTimeWorkRequestBuilder
import androidx.work.OutOfQuotaPolicy
import androidx.work.WorkInfo
import androidx.work.WorkManager
import androidx.work.WorkerParameters
import dev.cloudwind.core.LanClient
import dev.cloudwind.core.LanRevoked
import dev.cloudwind.core.Outbox
import dev.cloudwind.core.OutboxFetch
import dev.cloudwind.core.OutboxItem
import dev.cloudwind.core.OutboxUnsupported
import dev.cloudwind.core.UploadInterrupted
import dev.cloudwind.core.lanAuthToken
import java.io.File
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.TimeUnit
import java.util.concurrent.locks.ReentrantLock
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

/**
 * What this phone has received from the PC. Delivered ids and the "Dropped to you" list are small files in
 * app storage; in-flight downloads (their pending Downloads URI) and failure counts are preferences.
 */
class OutboxStore(context: Context) {
    private val dir = File(context.applicationContext.filesDir, "outbox").apply { mkdirs() }
    private val deliveredFile = File(dir, "delivered.tsv")
    private val receivedFile = File(dir, "received.tsv")
    private val pendingDownloadsFile = File(dir, "pending_downloads.tsv")
    private val sp = context.applicationContext.getSharedPreferences("cloudwind_outbox", Context.MODE_PRIVATE)

    private fun read(f: File) = if (f.exists()) f.readText() else ""
    private fun write(f: File, text: String) {
        val tmp = File(dir, f.name + ".tmp")
        tmp.writeText(text)
        if (!tmp.renameTo(f)) { f.writeText(text); tmp.delete() }
    }

    fun isDelivered(id: String) = synchronized(LOCK) { id in DeliveredIds.decode(read(deliveredFile)) }

    fun markDelivered(id: String, nowSecs: Long = System.currentTimeMillis() / 1000) = synchronized(LOCK) {
        val d = DeliveredIds.decode(read(deliveredFile))
        d.add(id, nowSecs)
        d.prune(nowSecs)
        write(deliveredFile, d.encode())
    }

    fun received(): List<ReceivedEntry> = synchronized(LOCK) { ReceivedEntry.decode(read(receivedFile)) }

    fun addReceived(e: ReceivedEntry) = synchronized(LOCK) {
        write(receivedFile, ReceivedEntry.encode(ReceivedEntry.prepend(received(), e)))
        DataChangeBus.notifyOutboxChanged()
    }

    fun dismissReceived(id: String) = synchronized(LOCK) {
        write(receivedFile, ReceivedEntry.encode(received().filterNot { it.id == id }))
        DataChangeBus.notifyOutboxChanged()
    }

    /** Changes whenever the list does; lets the UI skip re-reading it. */
    fun receivedStamp(): Long = receivedFile.lastModified()

    fun partialUri(id: String): String? = sp.getString("partial_$id", null)
    fun setPartialUri(id: String, uri: String) = sp.edit().putString("partial_$id", uri).apply()
    fun partialEtag(id: String): String? = sp.getString("partial_etag_$id", null)
    fun setPartialEtag(id: String, etag: String) = sp.edit().putString("partial_etag_$id", etag).apply()

    /** Ids with an in-flight download row. */
    fun partialIds(): List<String> = sp.all.keys.filter { it.startsWith("partial_") && !it.startsWith("partial_etag_") }.map { it.removePrefix("partial_") }

    /** The computer that offers an item, as only its list says whether the item still exists. Null with a single PC. */
    fun owner(id: String): String? = sp.getString("owner_$id", null)
    fun setOwner(id: String, computer: String?) {
        if (computer != null && owner(id) != computer) sp.edit().putString("owner_$id", computer).apply()
    }

    private fun unfinished() = (partialIds() + promptedIds() + pendingDownloads().map { it.id }).distinct()

    /** Unfinished work from the time with a single PC belongs to that computer. */
    fun assignOwner(computer: String) = unfinished().forEach { if (owner(it) == null) setOwner(it, computer) }

    /** [computer] is no longer one of the devices, so what it offered can never be finished. */
    fun forgetOwner(context: Context, computer: String) {
        val writer = DownloadsWriter(context.applicationContext)
        for (id in unfinished()) if (owner(id) == computer) {
            partialUri(id)?.let { writer.delete(Uri.parse(it)) }
            if (isLargePrompted(id)) FromPcNotifications.dismiss(context, OutboxActions.notificationId(id))
            clearWork(id)
        }
    }

    fun clearPartial(id: String) = sp.edit().remove("partial_$id").remove("partial_etag_$id").apply()

    /** Large (>100 MB) outbox files wait for explicit user tap on the Download notification or in-app list. */
    fun isDownloadApproved(id: String): Boolean = sp.getBoolean("approved_$id", false)
    fun approveDownload(id: String) {
        sp.edit().putBoolean("approved_$id", true).apply()
        synchronized(LOCK) {
            val existing = PendingOutboxDownload.decode(read(pendingDownloadsFile))
            if (existing.any { it.id == id && !it.approved }) {
                write(pendingDownloadsFile, PendingOutboxDownload.encode(existing.map { if (it.id == id) it.copy(approved = true) else it }))
            }
        }
        DataChangeBus.notifyOutboxChanged()
    }
    fun isLargePrompted(id: String): Boolean = sp.getBoolean("prompted_$id", false)
    fun markLargePrompted(id: String) = sp.edit().putBoolean("prompted_$id", true).apply()
    fun promptedIds(): List<String> = sp.all.keys.filter { it.startsWith("prompted_") }.map { it.removePrefix("prompted_") }

    fun pendingDownloads(): List<PendingOutboxDownload> = synchronized(LOCK) {
        PendingOutboxDownload.decode(read(pendingDownloadsFile)).map { item ->
            item.copy(approved = item.approved || isDownloadApproved(item.id))
        }
    }

    fun updatePendingDownloads(change: (List<PendingOutboxDownload>) -> List<PendingOutboxDownload>) {
        var changed = false
        synchronized(LOCK) {
            val encoded = PendingOutboxDownload.encode(change(pendingDownloads()))
            if (encoded != read(pendingDownloadsFile)) {
                if (encoded.isEmpty()) pendingDownloadsFile.delete() else write(pendingDownloadsFile, encoded)
                changed = true
            }
        }
        if (changed) DataChangeBus.notifyOutboxChanged()
    }

    fun removePendingDownload(id: String) {
        var changed = false
        synchronized(LOCK) {
            val current = PendingOutboxDownload.decode(read(pendingDownloadsFile))
            val next = current.filterNot { it.id == id }
            if (next.size != current.size) {
                if (next.isEmpty()) pendingDownloadsFile.delete() else write(pendingDownloadsFile, PendingOutboxDownload.encode(next))
                changed = true
            }
        }
        if (changed) DataChangeBus.notifyOutboxChanged()
    }

    fun noteFailure(id: String): Int {
        val n = sp.getInt("fail_$id", 0) + 1
        sp.edit().putInt("fail_$id", n).apply()
        return n
    }

    /** True exactly once per item: [atOnce], or after it has failed [FAILS_BEFORE_NOTICE] times. */
    fun shouldAnnounceFailure(id: String, atOnce: Boolean = false): Boolean {
        if (!atOnce && sp.getInt("fail_$id", 0) < FAILS_BEFORE_NOTICE || sp.getBoolean("failnote_$id", false)) return false
        sp.edit().putBoolean("failnote_$id", true).apply()
        return true
    }

    /** Forget in-flight state for an item (done, or gone from the PC). */
    fun clearWork(id: String) {
        sp.edit()
            .remove("partial_$id")
            .remove("partial_etag_$id")
            .remove("fail_$id")
            .remove("failnote_$id")
            .remove("approved_$id")
            .remove("prompted_$id")
            .remove("owner_$id")
            .apply()
        removePendingDownload(id)
    }

    /** Port the PC was last reached on. */
    var lastPort: Int
        get() = sp.getInt("last_port", 0)
        set(v) = sp.edit().putInt("last_port", v).apply()

    /** Deletes incomplete MediaStore `IS_PENDING` rows and clears in-flight per-PC outbox state. */
    fun clearPendingDownloads(context: Context) {
        val writer = DownloadsWriter(context.applicationContext)
        for (id in partialIds()) {
            partialUri(id)?.let {
                try { writer.delete(Uri.parse(it)) } catch (_: Exception) {}
            }
        }
        val editor = sp.edit()
        for (key in sp.all.keys) {
            if (key.startsWith("partial_") || key.startsWith("fail_") || key.startsWith("failnote_") ||
                key.startsWith("approved_") || key.startsWith("prompted_") || key.startsWith("owner_")
            ) {
                editor.remove(key)
            }
        }
        editor.apply()
        synchronized(LOCK) { pendingDownloadsFile.delete() }
        DataChangeBus.notifyOutboxChanged()
    }

    fun clearAll(context: Context? = null) {
        if (context != null) clearPendingDownloads(context)
        sp.edit().clear().apply()
        synchronized(LOCK) { deliveredFile.delete(); receivedFile.delete(); pendingDownloadsFile.delete() }
        DataChangeBus.notifyOutboxChanged()
    }

    companion object {
        private val LOCK = Any()
        const val FAILS_BEFORE_NOTICE = 3
    }
}

/**
 * Writes into the public Downloads folder through MediaStore (no storage permission on Android 10+).
 * The row stays `IS_PENDING` (hidden from other apps) while bytes arrive, so a half-written file never shows.
 */
class DownloadsWriter(context: Context, folder: String? = null) {
    private val resolver: ContentResolver = context.applicationContext.contentResolver
    private val collection: Uri = MediaStore.Downloads.getContentUri(MediaStore.VOLUME_EXTERNAL_PRIMARY)
    private val relPath = Environment.DIRECTORY_DOWNLOADS + "/" + folder?.let { "$it/" }.orEmpty()

    private fun nameTaken(name: String): Boolean {
        val args = Bundle().apply {
            putString(ContentResolver.QUERY_ARG_SQL_SELECTION, "${MediaStore.MediaColumns.DISPLAY_NAME}=? AND ${MediaStore.MediaColumns.RELATIVE_PATH}=?")
            putStringArray(ContentResolver.QUERY_ARG_SQL_SELECTION_ARGS, arrayOf(name, relPath))
            putInt(MediaStore.QUERY_ARG_MATCH_PENDING, MediaStore.MATCH_INCLUDE)
        }
        return try {
            resolver.query(collection, arrayOf(MediaStore.MediaColumns._ID), args, null)?.use { it.count > 0 } ?: false
        } catch (e: Exception) {
            false
        }
    }

    /**
     * New hidden row named "name" or "name (n)". We can only see our own files here; if another app already
     * has the name, MediaStore itself picks a free one, which [publish] reports back.
     */
    fun createPending(name: String, mime: String): Uri {
        val values = ContentValues().apply {
            put(MediaStore.MediaColumns.DISPLAY_NAME, ReceivedNaming.unique(name, ::nameTaken))
            put(MediaStore.MediaColumns.MIME_TYPE, mime)
            put(MediaStore.MediaColumns.RELATIVE_PATH, relPath)
            put(MediaStore.MediaColumns.IS_PENDING, 1)
        }
        return resolver.insert(collection, values) ?: throw IOException("Couldn't create a file in Downloads")
    }

    /** Bytes already written, or null if the row is gone (e.g. MediaStore cleaned up an old pending file). */
    fun length(uri: Uri): Long? = try {
        resolver.openFileDescriptor(uri, "r")?.use { it.statSize }
    } catch (e: Exception) {
        null
    }

    /** Stream into the row: appending at [offset], or truncating to empty. */
    fun open(uri: Uri, append: Boolean, offset: Long): OutputStream {
        val pfd = resolver.openFileDescriptor(uri, if (append) "rw" else "rwt") ?: throw IOException("Couldn't open the Downloads file")
        val out = ParcelFileDescriptor.AutoCloseOutputStream(pfd)
        if (append) out.channel.position(offset)
        return out
    }

    /** Read back the downloaded bytes (used to verify SHA-256 across Range resumes before publishing). */
    fun openRead(uri: Uri): InputStream =
        resolver.openInputStream(uri) ?: throw IOException("Couldn't read the Downloads file for verification")

    /** Make it visible in Downloads. Returns the name MediaStore actually gave it. */
    fun publish(uri: Uri): String? {
        val published = resolver.update(uri, ContentValues().apply { put(MediaStore.MediaColumns.IS_PENDING, 0) }, null, null)
        if (published == 0) throw IOException("Couldn't finish saving the Downloads file")
        return try {
            resolver.query(uri, arrayOf(MediaStore.MediaColumns.DISPLAY_NAME), null, null, null)?.use { c ->
                if (c.moveToFirst()) c.getString(0) else null
            }
        } catch (e: Exception) {
            null
        }
    }

    /** Where the file is on disk, or null if it is gone or in the bin. */
    @Suppress("DEPRECATION")
    fun path(uri: Uri): String? = resolver.query(uri, arrayOf(MediaStore.MediaColumns.DATA), null, null, null)?.use { c ->
        if (c.moveToFirst()) c.getString(0) else null
    }

    fun delete(uri: Uri) { try { resolver.delete(uri, null, null) } catch (_: Exception) {} }

    fun freeBytes(): Long = try { StatFs(Environment.getExternalStorageDirectory().path).availableBytes } catch (e: Exception) { Long.MAX_VALUE }
}

private class NoSpace : IOException("Not enough free space on this phone")
private class DownloadIntegrityException(message: String) : IOException(message)

/**
 * Pulls what the PC's shelf queued for this phone over the paired LAN link and lands it: files in Downloads,
 * text and links in the "Dropped to you" list plus a heads-up notification. Every item is acked only after it
 * is safely on the phone, and handled at most once (see [DeliveredIds]).
 *
 * One check at a time per computer: the visible-app long-poll, FCM wake service, and on-demand worker
 * share its lock. Checks of different computers do not wait for each other.
 */
class OutboxReceiver(context: Context) {
    private val ctx = context.applicationContext
    private val store = OutboxStore(ctx)
    private val secure = SecureStore(ctx)
    private val settings = Settings(ctx)
    private val downloads = DownloadsWriter(ctx)

    sealed interface Outcome {
        data object Unpaired : Outcome
        /** The PC explicitly unpaired / revoked this phone. Credentials cleared, local data kept. */
        data object Revoked : Outcome
        /** Not on Wi-Fi/Ethernet: nothing was attempted. */
        data object OffNetwork : Outcome
        data object PcNotFound : Outcome
        /** The PC doesn't do direct sync, or runs a version without the outbox. */
        data object Unsupported : Outcome
        /** Another check is running. */
        data object Busy : Outcome
        /** Asked to stop mid-download; the partial is kept for next time. */
        data object Stopped : Outcome
        /** [received] items were saved this pass. [acknowledged] includes retries for items already saved. */
        data class Checked(
            val offered: Int,
            val received: Int,
            val acknowledged: Int = received,
            val deferred: Int = 0,
        ) : Outcome {
            /** Something the PC offered is not here yet, such as a file whose download broke off. */
            val unfinished: Boolean get() = offered > acknowledged + deferred
        }
    }

    fun check(
        waitSecs: Int,
        shouldStop: () -> Boolean = { false },
        onLargeDownload: () -> Unit = {},
        onTransferProgress: ((TransferProgress) -> Boolean)? = null,
        connection: LanClient? = null,
    ): Outcome {
        if (connection == null && secure.hasGroup()) return checkAll(waitSecs, shouldStop, onLargeDownload, onTransferProgress)
        val lock = locks.computeIfAbsent(connection?.computerId.orEmpty()) { ReentrantLock() }
        if (!lock.tryLock()) return Outcome.Busy
        try {
            if (shouldStop()) return Outcome.Stopped
            if (!secure.hasPairing()) return Outcome.Unpaired
            if (connection == null && !Device.onLocalNetwork(ctx)) return Outcome.OffNetwork
            if (!LanSession.hasLanPairing(ctx)) return Outcome.Unsupported
            var lan = connection ?: LanSession.obtain(ctx) ?: return Outcome.PcNotFound
            // The computer was updated and has just taken this phone among the user's devices.
            if (connection == null && lan.computerId != null) return checkAll(waitSecs, shouldStop, onLargeDownload, onTransferProgress)
            val items = try {
                lan.outbox(waitSecs)
            } catch (e: OutboxUnsupported) {
                throw e
            } catch (e: LanRevoked) {
                throw e
            } catch (e: IOException) {
                if (connection != null) throw e
                LanSession.invalidate(lan)
                lan = LanSession.obtain(ctx) ?: return Outcome.PcNotFound
                lan.outbox(waitSecs)
            }
            if (shouldStop()) return Outcome.Stopped
            dropOrphanPartials(items, lan.computerId)
            return process(lan, items, shouldStop, onLargeDownload, onTransferProgress)
        } catch (e: LanRevoked) {
            RevocationHandler.handleRevoked(ctx, e)
            return Outcome.Revoked
        } catch (e: OutboxUnsupported) {
            return Outcome.Unsupported
        } catch (e: UploadInterrupted) {
            return Outcome.Stopped
        } catch (e: IOException) {
            if (connection == null) LanSession.invalidate()
            Log.d(TAG, "outbox check failed: ${e.javaClass.simpleName}")
            return Outcome.PcNotFound
        } catch (e: RuntimeException) {
            if (connection == null) LanSession.invalidate()
            Log.w(TAG, "outbox check crashed: ${e.javaClass.simpleName}")
            return Outcome.PcNotFound
        } finally {
            lock.unlock()
        }
    }

    /** Receives from every computer that answers. [waitSecs] only applies when there is just one. */
    private fun checkAll(
        waitSecs: Int,
        shouldStop: () -> Boolean,
        onLargeDownload: () -> Unit,
        onTransferProgress: ((TransferProgress) -> Boolean)?,
    ): Outcome {
        if (!Device.onLocalNetwork(ctx)) return Outcome.OffNetwork
        val wait = if (YourDevices.current(ctx)?.reachable?.size == 1) waitSecs else 0
        val outcomes = ArrayList<Outcome>()
        try {
            DeviceLinks.eachReachable(ctx, shouldStop) { lan ->
                val outcome = check(wait, shouldStop, onLargeDownload, onTransferProgress, lan)
                if (outcome == Outcome.PcNotFound) LanSession.invalidate(lan)
                outcomes += outcome
                outcome != Outcome.Revoked && outcome != Outcome.Stopped
            }
        } catch (e: LanRevoked) {
            RevocationHandler.handleRevoked(ctx, e)
            return Outcome.Revoked
        }
        return together(outcomes) ?: if (shouldStop()) Outcome.Stopped else Outcome.PcNotFound
    }

    /**
     * A half-downloaded file whose item the PC no longer lists (cancelled or expired there) would otherwise stay
     * hidden in Downloads until MediaStore's 7-day cleanup. Only trusted when the listing isn't truncated.
     */
    private fun dropOrphanPartials(items: List<OutboxItem>, computer: String?) {
        if (items.size >= Outbox.MAX_LISTED) return
        val listed = items.mapTo(HashSet()) { it.id }
        for (id in store.partialIds()) {
            if (id in listed || store.owner(id) != computer) continue
            store.partialUri(id)?.let { downloads.delete(Uri.parse(it)) }
            store.clearWork(id)
        }
        for (id in store.promptedIds()) {
            if (id in listed || store.owner(id) != computer) continue
            FromPcNotifications.dismiss(ctx, OutboxActions.notificationId(id))
            store.clearWork(id)
        }
    }

    private fun emitBatchProgress(model: BatchNotificationModel, onTransferProgress: ((TransferProgress) -> Boolean)?) {
        if (!model.isComplete && onTransferProgress?.invoke(
                TransferProgress(
                    title = model.title,
                    text = model.text,
                    progress = model.progress,
                    progressMax = model.progressMax,
                    indeterminate = model.progressMax <= 0,
                ),
            ) == true
        ) {
            return
        }
        Notifications.showBatchNotification(ctx, model)
    }

    private fun process(
        lan: LanClient,
        items: List<OutboxItem>,
        shouldStop: () -> Boolean,
        onLargeDownload: () -> Unit,
        onTransferProgress: ((TransferProgress) -> Boolean)? = null,
    ): Outcome {
        var received = 0
        var acknowledged = 0
        var deferred = 0
        val shownSingle = mutableListOf<ReceivedEntry>()
        val deferredEntries = mutableListOf<PendingOutboxDownload>()
        val doneOrGoneIds = HashSet<String>()
        val touchedTrackers = LinkedHashSet<BatchTransferTracker>()
        var interrupted = false

        // Pre-classify actionable items so multi-item batches (and unbatched bursts from older PCs)
        // get ONE in-place progress notification instead of per-item notification spam.
        val actionable = items.filter { item ->
            !store.isDelivered(item.id) &&
                !(item.kind == Outbox.FILE &&
                    !DownloadIntegrity.shouldAutoDownloadOutbox(item.size) &&
                    !store.isDownloadApproved(item.id))
        }
        val sender = YourDevices.current(ctx)?.computer(lan.computerId)?.name?.v ?: settings.pcName
        val plans = batchCoordinator.preparePage(actionable, sender, System.currentTimeMillis())

        try {
            for (item in items) {
                if (shouldStop()) throw UploadInterrupted()
                if (store.isDelivered(item.id)) {
                    doneOrGoneIds += item.id
                    if (ack(lan, item.id)) acknowledged++
                    continue
                }
                if (item.kind == Outbox.FILE &&
                    !DownloadIntegrity.shouldAutoDownloadOutbox(item.size) &&
                    !store.isDownloadApproved(item.id)
                ) {
                    deferred++
                    store.setOwner(item.id, lan.computerId)
                    deferredEntries += PendingOutboxDownload(
                        id = item.id,
                        name = ReceivedNaming.sanitize(item.name),
                        size = item.size,
                        mime = item.mime,
                        created = item.created,
                        approved = false,
                    )
                    if (!store.isLargePrompted(item.id) && FromPcNotifications.showLargeFilePrompt(ctx, item, sender)) {
                        store.markLargePrompted(item.id)
                    }
                    continue
                }

                val batchPlan = plans[item.id] as? BatchReceiveCoordinator.ItemPlan.Batched
                val tracker = batchPlan?.tracker
                if (tracker != null) {
                    touchedTrackers += tracker
                    batchPlan.initialNotification?.let { emitBatchProgress(it, onTransferProgress) }
                }

                var lastSingleProgressMs = 0L
                val singleFileTitle = if (tracker == null && item.kind == Outbox.FILE) {
                    "Receiving ${SendNaming.shortDisplayName(ReceivedNaming.sanitize(item.name), 28)}"
                } else {
                    null
                }
                if (singleFileTitle != null && onTransferProgress != null) {
                    onTransferProgress(TransferProgress.fileBytes(singleFileTitle, 0L, item.size, "Saving to Downloads"))
                }

                val entry = try {
                    when (item.kind) {
                        Outbox.TEXT, Outbox.LINK -> receiveText(item)
                        Outbox.FILE -> receiveFile(
                            lan = lan,
                            item = item,
                            shouldStop = shouldStop,
                            onLargeDownload = onLargeDownload,
                            onBytes = { downloaded ->
                                val now = System.currentTimeMillis()
                                if (tracker != null) {
                                    tracker.onItemBytes(item.id, downloaded, now)?.let {
                                        emitBatchProgress(it, onTransferProgress)
                                    }
                                } else if (singleFileTitle != null && onTransferProgress != null &&
                                    now - lastSingleProgressMs >= BatchTransferTracker.DEFAULT_BYTE_THROTTLE_MS
                                ) {
                                    lastSingleProgressMs = now
                                    onTransferProgress(
                                        TransferProgress.fileBytes(singleFileTitle, downloaded, item.size, "Saving to Downloads"),
                                    )
                                }
                            },
                        )
                        else -> null // unknown kinds are filtered by the parser; never acked
                    }
                } catch (e: UploadInterrupted) {
                    interrupted = true
                    throw e
                } catch (e: LanRevoked) {
                    interrupted = true
                    throw e
                } catch (e: DownloadIntegrityException) {
                    store.noteFailure(item.id)
                    if (tracker != null) {
                        emitBatchProgress(tracker.onItemFailed(item.id, System.currentTimeMillis()), onTransferProgress)
                    } else if (store.shouldAnnounceFailure(item.id, atOnce = true)) {
                        FromPcNotifications.showFailure(ctx, noSpace = false, integrityError = true, from = sender)
                    }
                    Log.w(TAG, "outbox integrity failed for ${item.id}: ${e.message}")
                    null
                } catch (e: Exception) { // IOException, or MediaStore refusing something: try again next time
                    store.noteFailure(item.id)
                    if (tracker != null) {
                        emitBatchProgress(tracker.onItemFailed(item.id, System.currentTimeMillis()), onTransferProgress)
                    } else if (store.shouldAnnounceFailure(item.id, atOnce = e is NoSpace)) {
                        FromPcNotifications.showFailure(ctx, noSpace = e is NoSpace, from = sender)
                    }
                    if (e is dev.cloudwind.core.LanUnavailable) {
                        interrupted = true
                        throw e
                    }
                    Log.d(TAG, "outbox item failed: ${e.javaClass.simpleName}")
                    null
                } ?: continue
                doneOrGoneIds += item.id
                received++
                if (tracker != null) {
                    emitBatchProgress(tracker.onItemDone(item.id, item.size, System.currentTimeMillis()), onTransferProgress)
                } else {
                    FromPcNotifications.show(ctx, entry, alert = shownSingle.isEmpty(), from = sender)
                    shownSingle += entry
                }
                if (ack(lan, item.id)) acknowledged++
            }
        } finally {
            store.updatePendingDownloads { all ->
                val (own, others) = all.partition { store.owner(it.id) == lan.computerId }
                (others + PendingOutboxDownload.reconcile(
                    existing = own,
                    deferred = deferredEntries,
                    listedIds = items.mapTo(HashSet()) { it.id },
                    listingComplete = items.size < Outbox.MAX_LISTED,
                    deliveredOrGoneIds = doneOrGoneIds,
                )).sortedByDescending { it.created }
            }
            if (touchedTrackers.isNotEmpty()) {
                val hasMorePages = !interrupted && items.size >= Outbox.MAX_LISTED && acknowledged > 0
                for (finalNotif in batchCoordinator.finalizePage(touchedTrackers, hasMorePages, interrupted, System.currentTimeMillis())) {
                    emitBatchProgress(finalNotif, onTransferProgress)
                }
            }
            if (shownSingle.isNotEmpty()) FromPcNotifications.updateSummary(ctx)
        }
        if (received > 0) Log.d(TAG, "received $received item(s) from the PC")
        return Outcome.Checked(items.size, received, acknowledged, deferred)
    }

    private fun ack(lan: LanClient, id: String): Boolean = try {
        lan.ackOutbox(id)
        true
    } catch (e: LanRevoked) {
        throw e
    } catch (_: IOException) {
        false // Re-offered next time. The delivered marker prevents saving a second copy.
    }

    private fun receiveText(item: OutboxItem): ReceivedEntry {
        val text = item.text.orEmpty()
        val kind = if (item.kind == Outbox.LINK && OutboxActions.isWebLink(text)) Outbox.LINK else Outbox.TEXT
        val entry = ReceivedEntry(
            id = item.id, kind = kind, title = ReceivedEntry.titleFor(text), text = text,
            size = text.length.toLong(), at = System.currentTimeMillis() / 1000,
        )
        store.addReceived(entry)
        store.markDelivered(item.id)
        return entry
    }

    private fun receiveFile(
        lan: LanClient,
        item: OutboxItem,
        shouldStop: () -> Boolean,
        onLargeDownload: () -> Unit,
        onBytes: (Long) -> Unit = {},
    ): ReceivedEntry? {
        val (name, mime) = ReceivedNaming.resolve(
            item.name, item.mime,
            extToMime = { MimeTypeMap.getSingleton().getMimeTypeFromExtension(it) },
            mimeToExt = { MimeTypeMap.getSingleton().getExtensionFromMimeType(it) },
        )
        var uri = store.partialUri(item.id)?.let(Uri::parse)
        var have = uri?.let { downloads.length(it) }
        if (uri == null || have == null) {
            ensureSpace(item.size)
            uri = downloads.createPending(name, mime)
            store.setOwner(item.id, lan.computerId)
            store.setPartialUri(item.id, uri.toString())
            have = 0L
        } else {
            ensureSpace(item.size - have)
        }
        val storedEtag = store.partialEtag(item.id)
        val manifestSha = Outbox.normalizeSha256(item.sha256)
        val staleEtag = have > 0 && storedEtag != null && manifestSha != null && !Outbox.etagsMatch(storedEtag, manifestSha)
        if ((item.size > 0 && have > item.size) || staleEtag) {
            // Stale oversized or changed partial: delete and start clean.
            downloads.delete(uri)
            store.clearPartial(item.id)
            ensureSpace(item.size)
            uri = downloads.createPending(name, mime)
            store.setPartialUri(item.id, uri.toString())
            have = 0L
        }
        var headerSha: String? = null
        val complete = item.size > 0 && have == item.size
        if (!complete) {
            if (item.size - have > LARGE_BYTES) onLargeDownload()
            val ifRange = if (have > 0) Outbox.formatIfRangeEtag(store.partialEtag(item.id) ?: manifestSha) else null
            var r = fetch(lan, item.id, uri, have, ifRange, shouldStop, onBytes)
            if (r == OutboxFetch.RangeRejected) {
                // File changed or offset rejected: reset partial metadata and restart cleanly from byte 0.
                store.clearPartial(item.id)
                store.setPartialUri(item.id, uri.toString())
                ensureSpace(item.size)
                r = fetch(lan, item.id, uri, 0, null, shouldStop, onBytes)
            }
            when (r) {
                OutboxFetch.Gone -> {
                    downloads.delete(uri); store.clearWork(item.id); return null
                }
                OutboxFetch.RangeRejected -> {
                    downloads.delete(uri); store.clearPartial(item.id)
                    throw IOException("PC refused to resume")
                }
                is OutboxFetch.Done -> {
                    headerSha = r.sha256
                    if (manifestSha != null && headerSha != null && manifestSha != headerSha) {
                        downloads.delete(uri); store.clearPartial(item.id)
                        throw DownloadIntegrityException("ETag/manifest SHA-256 mismatch")
                    }
                    if (item.size > 0 && r.total != item.size) {
                        downloads.delete(uri); store.clearPartial(item.id)
                        throw DownloadIntegrityException("size mismatch (${r.total} != ${item.size})")
                    }
                }
            }
        }
        // Verify final file length and SHA-256 (across Range resumes too) before publishing to Downloads.
        val actualLen = downloads.length(uri) ?: -1L
        if (item.size > 0 && actualLen != item.size) {
            downloads.delete(uri); store.clearPartial(item.id)
            throw DownloadIntegrityException("disk size mismatch ($actualLen != ${item.size})")
        }
        val expectedSha = manifestSha ?: Outbox.normalizeSha256(headerSha)
        if (expectedSha != null) {
            val check = downloads.openRead(uri).buffered().use {
                DownloadIntegrity.verifyStream(it, item.size, expectedSha)
            }
            if (check !is DownloadIntegrity.VerifyResult.Ok) {
                downloads.delete(uri); store.clearPartial(item.id)
                throw DownloadIntegrityException("SHA-256 mismatch")
            }
        }
        val shownName = downloads.publish(uri) ?: name
        val entry = ReceivedEntry(
            id = item.id, kind = Outbox.FILE, title = shownName, uri = uri.toString(), mime = mime,
            size = item.size, at = System.currentTimeMillis() / 1000,
        )
        store.addReceived(entry)
        store.markDelivered(item.id)
        store.clearWork(item.id)
        return entry
    }

    private fun fetch(
        lan: LanClient,
        id: String,
        uri: Uri,
        offset: Long,
        ifRange: String?,
        shouldStop: () -> Boolean,
        onBytes: (Long) -> Unit,
    ) = try {
        lan.fetchOutbox(
            id = id,
            offset = offset,
            sink = { append -> downloads.open(uri, append, offset) },
            shouldStop = shouldStop,
            onBytes = onBytes,
            ifRange = ifRange,
            onEtag = { tag -> store.setPartialEtag(id, tag) },
        )
    } catch (e: UploadInterrupted) {
        throw e
    } catch (e: LanRevoked) {
        throw e
    } catch (e: IOException) {
        // Per LAN_PROTOCOL.md, mid-stream revocation closes a streaming download and returns 401 device_revoked
        // on the next request. Probe once so revocation triggers RevocationHandler immediately instead of waiting.
        if (!shouldStop()) {
            try { lan.helloInfo() } catch (revoked: LanRevoked) { throw revoked } catch (_: IOException) {}
        }
        throw e
    }

    private fun ensureSpace(needed: Long) {
        if (!DownloadIntegrity.hasEnoughSpace(downloads.freeBytes(), needed, RESERVE_BYTES)) throw NoSpace()
    }

    companion object {
        private const val TAG = "CloudwindOutbox"
        private const val LARGE_BYTES = 16L shl 20
        private const val RESERVE_BYTES = DownloadIntegrity.FREE_SPACE_RESERVE_BYTES
        private val locks = ConcurrentHashMap<String, ReentrantLock>()

        /** One answer for checks of several computers; null when there were none. */
        internal fun together(outcomes: List<Outcome>): Outcome? {
            if (Outcome.Revoked in outcomes) return Outcome.Revoked
            if (Outcome.Stopped in outcomes) return Outcome.Stopped
            val checked = outcomes.filterIsInstance<Outcome.Checked>()
            if (checked.isEmpty()) return if (Outcome.Busy in outcomes) Outcome.Busy else outcomes.firstOrNull()
            return Outcome.Checked(
                offered = checked.sumOf { it.offered }, received = checked.sumOf { it.received },
                acknowledged = checked.sumOf { it.acknowledged }, deferred = checked.sumOf { it.deferred },
            )
        }
        private val batchCoordinator = BatchReceiveCoordinator()

        /** Forget the remembered PC link (after unpairing). */
        fun reset() {
            batchCoordinator.reset()
            LanSession.reset()
        }
    }
}

/**
 * On-demand transfer worker scheduler (no idle periodic polling).
 * Used for deprioritized/refused FCM wakes, user-approved >100 MB downloads, interrupted downloads,
 * and pending shelf-edit replays. Stops immediately when the transfer finishes.
 */
object OutboxScheduler {
    private const val LEGACY_PERIODIC = "cloudwind-outbox-periodic"
    private const val NOW = "cloudwind-outbox-now"

    // Requires Wi-Fi or Ethernet (no INTERNET capability required), so work queued off-Wi-Fi runs
    // promptly when the phone arrives on home Wi-Fi instead of finishing immediately with nothing done.
    private fun constraints() = Device.localNetworkConstraints()

    /** Check as soon as Wi-Fi/Ethernet is available (e.g. deprioritized FCM wake, approved large file, or shelf edit). */
    fun checkSoon(context: Context) {
        // Without a computer there is nobody to ask.
        if (YourDevices.current(context)?.reachable?.isEmpty() == true) return
        val work = WorkManager.getInstance(context)
        // One that only rests between attempts must not hold this one up.
        val running = runCatching { work.getWorkInfosForUniqueWork(NOW).get() }.getOrNull().orEmpty().any { it.state == WorkInfo.State.RUNNING }
        work.enqueueUniqueWork(
            NOW, if (running) ExistingWorkPolicy.APPEND_OR_REPLACE else ExistingWorkPolicy.REPLACE,
            OneTimeWorkRequestBuilder<OutboxWorker>()
                .setConstraints(constraints())
                .setExpedited(OutOfQuotaPolicy.RUN_AS_NON_EXPEDITED_WORK_REQUEST)
                .setBackoffCriteria(BackoffPolicy.EXPONENTIAL, 30, TimeUnit.SECONDS)
                .build(),
        )
    }

    /** The app is leaving the screen, and with it goes whatever was receiving. */
    fun finishDownloads(context: Context) {
        if (OutboxStore(context).partialIds().isNotEmpty()) checkSoon(context)
    }

    fun cancel(context: Context) {
        val wm = WorkManager.getInstance(context)
        wm.cancelUniqueWork(LEGACY_PERIODIC); wm.cancelUniqueWork(NOW)
    }
}

class OutboxWorker(context: Context, params: WorkerParameters) : CoroutineWorker(context, params) {
    override suspend fun getForegroundInfo(): ForegroundInfo {
        val pc = Settings(applicationContext).pcName ?: "your computer"
        return Notifications.foregroundProgress(
            applicationContext,
            TransferProgress(title = "Receiving from $pc…", text = "Connecting over Wi-Fi", indeterminate = true),
            id = Notifications.RECEIVE_FG_ID,
            deferShort = true,
        )
    }

    override suspend fun doWork(): Result = withContext(Dispatchers.IO) {
        val ctx = applicationContext
        if (!SecureStore(ctx).hasPairing()) return@withContext Result.success()
        if (!Device.onLocalNetwork(ctx)) return@withContext Result.retry()

        val budget = FgBudget(ctx)
        var fgStart = 0L
        val receiver = OutboxReceiver(ctx)
        val drain = try {
            OutboxDrainLoop.drain(
                maxItems = OutboxDrainLoop.MAX_ITEMS_PER_RUN,
                pageLimit = Outbox.MAX_LISTED,
                shouldStop = { isStopped },
            ) {
                receiver.check(
                    waitSecs = 0,
                    shouldStop = { isStopped },
                    onLargeDownload = {
                        // Big files get a dataSync foreground run while the daily Android 15 allowance lasts.
                        if (fgStart == 0L && budget.remainingMs() > 0L) {
                            try {
                                val pc = Settings(ctx).pcName ?: "your computer"
                                setForegroundAsync(
                                    Notifications.foregroundProgress(
                                        ctx,
                                        TransferProgress(title = "Receiving from $pc…", text = "Saving to Downloads", indeterminate = true),
                                        id = Notifications.RECEIVE_FG_ID,
                                        deferShort = false,
                                    ),
                                ).get()
                                fgStart = System.currentTimeMillis()
                            } catch (_: Exception) { /* not allowed right now: carry on in the background */ }
                        }
                    },
                    onTransferProgress = { progress ->
                        if (fgStart != 0L) {
                            Notifications.updateTransferProgress(ctx, Notifications.RECEIVE_FG_ID, progress)
                            true
                        } else {
                            false
                        }
                    },
                )
            }
        } finally {
            if (fgStart != 0L) budget.record(fgStart, System.currentTimeMillis())
        }
        val outcome = drain.lastOutcome
        if (outcome == OutboxReceiver.Outcome.Revoked || outcome == OutboxReceiver.Outcome.Unpaired) {
            return@withContext Result.success()
        }
        // Replay any pending user-initiated shelf edits while on Wi-Fi (only when pending ops exist).
        var shelfOutcome: ShelfSyncManager.Outcome? = null
        if (!isStopped && Device.onLocalNetwork(ctx) && ShelfDb(ctx).unsentCount > 0) {
            shelfOutcome = ShelfSyncManager(ctx).syncOnce(waitSecs = 0, shouldStop = { isStopped })
            if (shelfOutcome == ShelfSyncManager.Outcome.Revoked) return@withContext Result.success()
        }
        val pendingShelfRetry = shelfOutcome is ShelfSyncManager.Outcome.Synced && shelfOutcome.pendingRemaining > 0
        // Broken off mid-file, or pending shelf edits the PC couldn't take yet: retry with exponential backoff.
        if (receiveAgain(outcome, runAttemptCount) || pendingShelfRetry) Result.retry() else Result.success()
    }
}

package dev.cloudwind.app

import dev.cloudwind.core.Explained
import dev.cloudwind.core.PHONE_IS_FULL
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.provider.OpenableColumns
import android.webkit.MimeTypeMap
import androidx.work.BackoffPolicy
import androidx.work.CoroutineWorker
import androidx.work.ExistingWorkPolicy
import androidx.work.OneTimeWorkRequestBuilder
import androidx.work.OutOfQuotaPolicy
import androidx.work.WorkInfo
import androidx.work.WorkManager
import androidx.work.WorkerParameters
import dev.cloudwind.core.Crypto
import dev.cloudwind.core.LanBatchInfo
import dev.cloudwind.core.LanClient
import dev.cloudwind.core.LanPlanItem
import dev.cloudwind.core.LanQuickTextResult
import dev.cloudwind.core.LanRevoked
import dev.cloudwind.core.LanSend
import dev.cloudwind.core.LanUnavailable
import dev.cloudwind.core.Meta
import dev.cloudwind.core.ShelfSync
import dev.cloudwind.core.UploadInterrupted
import java.io.File
import java.io.IOException
import java.net.URLDecoder
import java.net.URLEncoder
import java.nio.file.Files
import java.nio.file.StandardCopyOption
import java.security.MessageDigest
import java.util.UUID
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

enum class SendDelivery(val wire: String) {
    SAVE(Meta.DELIVERY_SAVE), // Existing queued jobs retain their original delivery mode.
    QUICK(Meta.DELIVERY_QUICK);

    companion object {
        fun fromWire(value: String?): SendDelivery =
            if (value == Meta.DELIVERY_QUICK) QUICK else SAVE
    }
}

enum class SendKind(val wire: String) {
    FILE("file"),
    TEXT("text"),
    LINK("link"),
    COLOR("color");

    val isInlineText: Boolean get() = this != FILE

    companion object {
        fun fromWire(value: String?): SendKind = when (value?.trim()?.lowercase()) {
            "text", "code" -> TEXT
            "link" -> LINK
            "color" -> COLOR
            else -> FILE
        }
    }
}

data class SendJob(
    val id: String,
    val name: String,
    val fileNameOnDisk: String,
    val size: Long,
    val delivery: SendDelivery,
    val createdAt: Long,
    /** SHA-256 of the staged copy, computed while staging (null for jobs queued by older versions). */
    val sha256: String? = null,
    /** Stable per-job idempotency key sent on `/lan/v1/plan`, `PUT /lan/v1/file/<sha256>`, and `POST /lan/v1/quick`. */
    val clientId: String = id,
    /** Inline text/link/color Quick Send item vs binary file upload (defaults to FILE for older manifest rows). */
    val kind: SendKind = SendKind.FILE,
    /** The computer the user chose; null = the first that answers. */
    val target: String? = null,
)

/** Pure filename resolution and manifest encoding helpers (JVM-testable). */
object SendNaming {
    fun sanitize(raw: String?): String {
        val cleaned = raw
            .orEmpty()
            .substringAfterLast('/')
            .substringAfterLast('\\')
            .replace(Regex("[\\p{Cntrl}<>:\"|?*]"), "_")
            .trim()
            .trimEnd('.', ' ')
        return cleaned.ifEmpty { "Shared file" }
    }

    fun resolveName(displayName: String?, uriLastSegment: String?, mimeType: String?): String {
        val candidate = displayName?.takeIf { it.isNotBlank() }
            ?: uriLastSegment?.takeIf { it.isNotBlank() && !it.all(Char::isDigit) }
        val base = sanitize(candidate)
        if (base != "Shared file" && base.contains('.')) return base

        val ext = extensionForMime(mimeType)
        val stem = if (candidate.isNullOrBlank()) {
            when {
                mimeType?.startsWith("image/") == true -> "Shared photo"
                mimeType?.startsWith("video/") == true -> "Shared video"
                mimeType?.startsWith("audio/") == true -> "Shared audio"
                mimeType == "application/pdf" -> "Shared document"
                mimeType?.startsWith("text/") == true -> "Shared note"
                else -> "Shared file"
            }
        } else {
            base
        }
        return if (!ext.isNullOrBlank() && !stem.endsWith(".$ext", ignoreCase = true)) {
            "$stem.$ext"
        } else {
            stem
        }
    }

    fun textFileName(text: String): String {
        return if (ShelfSync.extractSharedUrl(text) != null) {
            "Shared link.txt"
        } else {
            "Shared note.txt"
        }
    }

    /** Caps long filenames cleanly in the middle so extensions stay visible on a single line. */
    fun shortDisplayName(name: String, maxChars: Int = 26): String {
        val s = name.trim()
        if (s.length <= maxChars) return s
        val dot = s.lastIndexOf('.')
        val ext = if (dot in 1 until s.length && s.length - dot <= 8) s.substring(dot) else ""
        val keepTail = (ext.length + 3).coerceAtMost(maxChars - 6)
        val keepHead = (maxChars - keepTail - 1).coerceAtLeast(4)
        return s.take(keepHead) + "…" + s.takeLast(keepTail)
    }

    private fun extensionForMime(mimeType: String?): String? {
        if (mimeType.isNullOrBlank() || mimeType == "*/*" || mimeType == "application/octet-stream") return null
        return when (mimeType.lowercase()) {
            "image/jpeg", "image/jpg" -> "jpg"
            "image/png" -> "png"
            "image/webp" -> "webp"
            "image/gif" -> "gif"
            "image/heic" -> "heic"
            "video/mp4" -> "mp4"
            "application/pdf" -> "pdf"
            "text/plain" -> "txt"
            "application/zip" -> "zip"
            else -> try {
                MimeTypeMap.getSingleton().getExtensionFromMimeType(mimeType)
            } catch (_: Throwable) {
                null
            }
        }
    }

    fun encodeManifest(jobs: List<SendJob>): String = jobs.joinToString("\n") { j ->
        listOf(
            j.id,
            URLEncoder.encode(j.name, "UTF-8"),
            j.fileNameOnDisk,
            j.size.toString(),
            j.delivery.wire,
            "", // Former cloud object ID column, kept for manifest compatibility.
            j.createdAt.toString(),
            j.sha256 ?: "", // older versions ignore extra columns
            j.clientId, // persisted idempotency key; older rows fall back to id
            j.kind.wire, // inline text/link/color vs file; older rows default to file
            j.target.orEmpty(),
        ).joinToString("\t")
    }

    fun decodeManifest(raw: String): List<SendJob> = raw.lineSequence()
        .map { it.trim() }
        .filter { it.isNotEmpty() }
        .mapNotNull { line ->
            val p = line.split('\t')
            if (p.size < 7) return@mapNotNull null
            try {
                val id = p[0]
                val rawClientId = p.getOrNull(8)?.trim()
                val clientId = when {
                    rawClientId != null && LanClient.isValidClientId(rawClientId) -> rawClientId
                    LanClient.isValidClientId(id) -> id
                    else -> UUID.randomUUID().toString()
                }
                SendJob(
                    id = id,
                    name = URLDecoder.decode(p[1], "UTF-8"),
                    fileNameOnDisk = p[2],
                    size = p[3].toLong(),
                    delivery = SendDelivery.fromWire(p[4]),
                    createdAt = p[6].toLong(),
                    sha256 = p.getOrNull(7)?.takeIf { it.length == 64 },
                    clientId = clientId,
                    kind = SendKind.fromWire(p.getOrNull(9)),
                    target = p.getOrNull(10)?.takeIf { it.length == 64 },
                )
            } catch (_: Exception) {
                null
            }
        }.toList()
}

/** Thrown when Quick Send exceeds the 100-item or 2 GiB queue cap. */
class SendQueueLimitException(message: String) : Explained(message)

/**
 * Persistent staging queue for files shared into Cloudwind.
 * Files are copied out of temporary `content://` URIs immediately while Share permissions are alive,
 * so transfers finish reliably even if the user leaves the sheet or the PC is offline.
 * Bounded to [MAX_ITEMS] items, [MAX_TOTAL_BYTES] total staged bytes, and [TTL_SECS] lifetime.
 */
class SendQueue(private val dir: File) {
    constructor(context: Context) : this(File(context.filesDir, "send_queue"))

    private val manifest = File(dir, "jobs.tsv")

    init {
        dir.mkdirs()
    }

    fun fileFor(job: SendJob): File = File(dir, job.fileNameOnDisk)

    fun list(): List<SendJob> = synchronized(LOCK) {
        if (!manifest.exists()) return emptyList()
        SendNaming.decodeManifest(manifest.readText()).filter { fileFor(it).exists() }
    }

    fun enqueueStagedFile(
        name: String,
        stagedFile: File,
        delivery: SendDelivery,
        sha256: String? = null,
        nowSecs: Long = System.currentTimeMillis() / 1000,
        kind: SendKind = SendKind.FILE,
        target: String? = null,
    ): SendJob = synchronized(LOCK) {
        val incomingSize = stagedFile.length()
        val current = pruneExpiredLocked(nowSecs).first
        checkCapacityLocked(current, incomingSize)
        val id = UUID.randomUUID().toString().replace("-", "").take(16)
        val clientId = UUID.randomUUID().toString()
        val destName = "$id.bin"
        val dest = File(dir, destName)
        // A file coming from a failed collection add is still referenced by the shelf queue.
        // Keep that source intact until the send queue has committed its own copy.
        val ownedTemp = stagedFile.parentFile == dir && isStageTemp(stagedFile.name)
        val job = try {
            if (!ownedTemp || !stagedFile.renameTo(dest)) stagedFile.copyTo(dest)
            SendJob(
                id = id,
                name = SendNaming.sanitize(name),
                fileNameOnDisk = destName,
                size = dest.length(),
                delivery = delivery,
                createdAt = nowSecs,
                sha256 = sha256,
                clientId = clientId,
                kind = kind,
                target = target,
            ).also { saveLocked(current + it) }
        } catch (e: IOException) {
            dest.delete()
            throw e
        }
        stagedFile.delete()
        job
    }

    /** Removes queued Quick Send jobs older than [TTL_SECS] (7 days) and returns the expired jobs. */
    fun pruneExpired(nowSecs: Long = System.currentTimeMillis() / 1000): List<SendJob> = synchronized(LOCK) {
        pruneExpiredLocked(nowSecs).second
    }

    /** Verifies item count (<100) and total queued bytes (<=2 GiB) before staging a new file. */
    fun checkCapacity(incomingBytes: Long, nowSecs: Long = System.currentTimeMillis() / 1000) = synchronized(LOCK) {
        val current = pruneExpiredLocked(nowSecs).first
        checkCapacityLocked(current, incomingBytes)
    }

    private fun pruneExpiredLocked(nowSecs: Long): Pair<List<SendJob>, List<SendJob>> {
        val all = list()
        if (all.isEmpty()) return all to emptyList()
        val kept = mutableListOf<SendJob>()
        val expired = mutableListOf<SendJob>()
        for (job in all) {
            if (job.createdAt > 0L && nowSecs - job.createdAt > TTL_SECS) {
                expired += job
            } else {
                kept += job
            }
        }
        if (expired.isNotEmpty()) {
            saveLocked(kept)
            for (job in expired) deletePayload(job)
        }
        return kept to expired
    }

    private fun checkCapacityLocked(current: List<SendJob>, incomingBytes: Long) {
        if (current.size >= MAX_ITEMS) {
            throw SendQueueLimitException("$MAX_ITEMS things are already waiting to be sent. Open Slipstream on the same Wi-Fi as your computer first.")
        }
        val usedBytes = current.sumOf { it.size.coerceAtLeast(0L) }
        val adding = incomingBytes.coerceAtLeast(0L)
        if (usedBytes + adding > MAX_TOTAL_BYTES) {
            throw SendQueueLimitException(if (usedBytes == 0L) "This is too large for Quick Send (2 GB at most)."
                else "2 GB are already waiting to be sent. Open Slipstream on the same Wi-Fi as your computer first.")
        }
    }

    fun ensureFreeSpace(neededBytes: Long) {
        if (neededBytes <= 0L) return
        val reserve = 32L * 1024 * 1024 // keep at least 32 MiB free on internal storage
        val usable = dir.usableSpace
        if (usable > 0L && usable < neededBytes + reserve) {
            throw Explained(PHONE_IS_FULL)
        }
    }

    /** Deletes stale temporary files and unpublished payloads left behind by process kills. */
    fun cleanOrphanTemps(maxAgeMs: Long = 3_600_000L, nowMs: Long = System.currentTimeMillis()): Int = synchronized(LOCK) {
        val files = dir.listFiles() ?: return 0
        val queued = list().mapTo(HashSet()) { it.fileNameOnDisk }
        var deleted = 0
        for (f in files) {
            if (!f.isFile) continue
            val stale = nowMs - f.lastModified() >= maxAgeMs
            val orphan = PAYLOAD_NAME.matches(f.name) && f.name !in queued
            if (stale && (orphan || isStageTemp(f.name) || f.name.endsWith(".enc") || f.name == MANIFEST_TEMP) && f.delete()) deleted++
        }
        deleted
    }

    fun stageUri(context: Context, uri: Uri, mimeHint: String?, delivery: SendDelivery, target: String? = null): SendJob {
        val resolver = context.contentResolver
        var displayName: String? = null
        var knownSize = -1L
        try {
            resolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE), null, null, null)?.use { c ->
                if (c.moveToFirst()) {
                    val nameIdx = c.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                    if (nameIdx >= 0) displayName = c.getString(nameIdx)
                    val sizeIdx = c.getColumnIndex(OpenableColumns.SIZE)
                    if (sizeIdx >= 0 && !c.isNull(sizeIdx)) knownSize = c.getLong(sizeIdx)
                }
            }
        } catch (_: Exception) {
            // Fall back to URI segment / MIME type.
        }
        if (knownSize > 0L) {
            checkCapacity(knownSize)
            ensureFreeSpace(knownSize)
        } else {
            checkCapacity(0L)
        }
        val resolvedMime = resolver.getType(uri) ?: mimeHint
        val name = SendNaming.resolveName(displayName, uri.lastPathSegment, resolvedMime)

        val tmp = File(dir, "stage-${UUID.randomUUID()}.tmp")
        try {
            val input = resolver.openInputStream(uri) ?: throw Explained("Couldn't read this file. Try sharing it again.")
            // Hash while copying: the direct link needs the SHA-256 up front, and this saves a second full read.
            val md = MessageDigest.getInstance("SHA-256")
            input.use { src ->
                tmp.outputStream().use { out ->
                    val buf = ByteArray(256 * 1024)
                    while (true) {
                        val n = src.read(buf)
                        if (n < 0) break
                        md.update(buf, 0, n)
                        out.write(buf, 0, n)
                    }
                }
            }
            return enqueueStagedFile(name, tmp, delivery, Crypto.hex(md.digest()), target = target)
        } catch (e: Exception) {
            tmp.delete()
            throw e
        }
    }

    fun stageText(
        text: String,
        delivery: SendDelivery,
        nowSecs: Long = System.currentTimeMillis() / 1000,
        target: String? = null,
    ): SendJob {
        val (payloadText, jobKind) = if (delivery == SendDelivery.QUICK) {
            val (shelfKind, normalized) = ShelfSync.normalizeSharedText(text)
            val normBytes = normalized.toByteArray(Charsets.UTF_8)
            val kind = if (normBytes.size <= MAX_INLINE_TEXT_BYTES) {
                SendKind.fromWire(shelfKind)
            } else {
                SendKind.FILE
            }
            normalized to kind
        } else {
            text to SendKind.FILE
        }
        val bytes = payloadText.toByteArray(Charsets.UTF_8)
        checkCapacity(bytes.size.toLong(), nowSecs)
        val name = if (jobKind == SendKind.LINK) "Shared link.txt" else SendNaming.textFileName(payloadText)
        val tmp = File(dir, "stage-${UUID.randomUUID()}.tmp")
        try {
            tmp.writeBytes(bytes)
            return enqueueStagedFile(
                name = name,
                stagedFile = tmp,
                delivery = delivery,
                sha256 = Crypto.hex(MessageDigest.getInstance("SHA-256").digest(bytes)),
                nowSecs = nowSecs,
                kind = jobKind,
                target = target,
            )
        } catch (e: Exception) {
            tmp.delete()
            throw e
        }
    }

    fun remove(jobId: String) = synchronized(LOCK) {
        val all = list()
        val target = all.firstOrNull { it.id == jobId } ?: return@synchronized
        saveLocked(all.filterNot { it.id == jobId })
        deletePayload(target)
    }

    private fun deletePayload(job: SendJob) {
        fileFor(job).delete()
        File(dir, "${job.id}.enc").delete() // Legacy cloud staging file.
    }

    /** Deletes the manifest, every staged payload, and any temp files (called on unpair / revocation). */
    fun clearAll() = synchronized(LOCK) {
        dir.listFiles()?.forEach { it.deleteRecursively() }
        manifest.delete()
    }

    private fun saveLocked(jobs: List<SendJob>) {
        val tmp = File(dir, MANIFEST_TEMP)
        try {
            tmp.writeText(SendNaming.encodeManifest(jobs))
            Files.move(tmp.toPath(), manifest.toPath(), StandardCopyOption.ATOMIC_MOVE, StandardCopyOption.REPLACE_EXISTING)
        } finally {
            if (tmp.isFile) tmp.delete()
        }
    }

    companion object {
        private val LOCK = Any()
        private const val MANIFEST_TEMP = "jobs.tsv.tmp"
        private val PAYLOAD_NAME = Regex("[0-9a-f]{16}\\.bin")
        private fun isStageTemp(name: String) = name.startsWith("stage-") && name.endsWith(".tmp")
        const val MAX_ITEMS = 100
        const val MAX_TOTAL_BYTES = 2L * 1024L * 1024L * 1024L // 2 GiB
        const val MAX_INLINE_TEXT_BYTES = 1024 * 1024 // 1 MiB (matches PC shelf text limit)
        const val TTL_SECS = 7L * 24L * 60L * 60L // 7 days

        /** Deletes `filesDir/send_queue/` and all staged Quick Send files for the unpaired PC. */
        fun clearAll(context: Context) {
            val dir = File(context.applicationContext.filesDir, "send_queue")
            synchronized(LOCK) {
                dir.deleteRecursively()
            }
        }

        fun extractUris(intent: Intent): List<Uri> {
            val out = LinkedHashSet<Uri>()
            when (intent.action) {
                Intent.ACTION_SEND -> {
                    val u = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                        intent.getParcelableExtra(Intent.EXTRA_STREAM, Uri::class.java)
                    } else {
                        @Suppress("DEPRECATION")
                        intent.getParcelableExtra(Intent.EXTRA_STREAM)
                    }
                    if (u != null) out += u
                }
                Intent.ACTION_SEND_MULTIPLE -> {
                    val list = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                        intent.getParcelableArrayListExtra(Intent.EXTRA_STREAM, Uri::class.java)
                    } else {
                        @Suppress("DEPRECATION")
                        intent.getParcelableArrayListExtra(Intent.EXTRA_STREAM)
                    }
                    list?.filterNotNull()?.let { out.addAll(it) }
                }
            }
            val clip = intent.clipData
            val text = intent.getCharSequenceExtra(Intent.EXTRA_TEXT)
            if (clip != null && !clipDataIsSharePreview(intent.action, out.isNotEmpty(), intent.type, text)) {
                for (i in 0 until clip.itemCount) {
                    clip.getItemAt(i).uri?.let { out += it }
                }
            }
            return out.toList()
        }

        /**
         * Browsers share a link as `ACTION_SEND` + `text/plain` + `EXTRA_TEXT`, and attach the page's
         * favicon or preview image as a `ClipData` URI only so the system share sheet can draw a
         * thumbnail. That URI is not the shared content: treating it as a file sent the favicon to
         * the PC instead of the link. ClipData URIs are therefore ignored for a single text share
         * that has no `EXTRA_STREAM`.
         */
        internal fun clipDataIsSharePreview(
            action: String?,
            hasStream: Boolean,
            mimeType: String?,
            text: CharSequence?,
        ): Boolean =
            action == Intent.ACTION_SEND &&
                !hasStream &&
                !text.isNullOrBlank() &&
                (mimeType == null || mimeType.startsWith("text/"))
    }
}

internal fun waitingForPc(settings: Settings): String = waitingForPcMessage(settings.pcName)

/**
 * Sends staged shares over pinned LAN TLS. Unfinished jobs stay on disk for WorkManager to retry.
 * [findLan] gets the computer a share is for, or null when any will do.
 */
internal class SendRunner(
    private val queue: SendQueue,
    private val nameOf: (LanClient) -> String? = { null },
    private val onLost: (LanClient) -> Unit = {},
    private val findLan: (String?) -> LanClient?,
) {
    data class Outcome(
        val sent: Int,
        val retry: Boolean,
        val expired: Int = 0,
    )

    fun sendJobs(
        nowSecs: Long = System.currentTimeMillis() / 1000,
        pcName: String? = null,
        onExpired: (List<SendJob>) -> Unit = {},
        onTransferStart: (String?) -> Unit = {},
        onTransferProgress: ((TransferProgress) -> Boolean)? = null,
        onBatchNotification: (BatchNotificationModel) -> Unit = {},
        shouldStop: () -> Boolean,
    ): Outcome {
        queue.cleanOrphanTemps()
        val expired = queue.pruneExpired(nowSecs)
        if (expired.isNotEmpty()) onExpired(expired)
        val jobs = queue.list()
        if (jobs.isEmpty()) return Outcome(0, false, expired.size)
        var sent = 0
        var failure: IOException? = null
        for ((target, own) in jobs.groupBy { it.target }) {
            if (shouldStop()) break
            val lan = findLan(target) ?: continue
            try {
                sent += sendTo(lan, own, nameOf(lan) ?: pcName, onTransferStart, onTransferProgress, onBatchNotification, shouldStop)
            } catch (e: LanRevoked) {
                throw e
            } catch (e: IOException) {
                // One computer that has gone does not hold back what is for another.
                if (e !is UploadInterrupted) onLost(lan)
                failure = failure ?: e
            }
        }
        failure?.let { throw it }
        return Outcome(sent, queue.list().isNotEmpty(), expired.size)
    }

    /** Returns how many of [jobs] have arrived. */
    private fun sendTo(
        lan: LanClient,
        jobs: List<SendJob>,
        pcName: String?,
        onTransferStart: (String?) -> Unit,
        onTransferProgress: ((TransferProgress) -> Boolean)?,
        onBatchNotification: (BatchNotificationModel) -> Unit,
        shouldStop: () -> Boolean,
    ): Int {
        val ready = jobs.mapNotNull { job ->
            if (shouldStop()) return@mapNotNull null
            val file = queue.fileFor(job)
            val sha = job.sha256 ?: try {
                file.inputStream().buffered().use { Crypto.hash(it) }.first
            } catch (_: IOException) {
                return@mapNotNull null
            }
            Ready(job, file, sha, file.length())
        }
        if (ready.isEmpty() || shouldStop()) return 0

        onTransferStart(pcName)
        val emitBatch: (BatchNotificationModel) -> Unit = { model ->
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
                // Rendered on the active foreground notification; avoid a duplicate ongoing notification.
            } else {
                onBatchNotification(model)
            }
        }

        val totalItems = ready.size
        val totalBytes = ready.sumOf { it.size.coerceAtLeast(0L) }
        val batchId = if (totalItems > 1) UUID.randomUUID().toString().replace("-", "").take(16) else null
        val batchInfo = batchId?.let { LanBatchInfo(id = it, total_items = totalItems, total_bytes = totalBytes) }
        val tracker = batchId?.let {
            BatchTransferTracker(
                direction = BatchDirection.SENDING,
                batchId = it,
                pcName = pcName,
                initialTotalItems = totalItems,
                initialTotalBytes = totalBytes,
            )
        }
        tracker?.let { emitBatch(it.onStart(System.currentTimeMillis())) }

        try {
            val inlineQuick = mutableListOf<Ready>()
            val fileJobs = mutableListOf<Ready>()
            for (r in ready) {
                if (r.job.delivery == SendDelivery.QUICK &&
                    r.job.kind.isInlineText &&
                    r.size in 1L..SendQueue.MAX_INLINE_TEXT_BYTES
                ) {
                    inlineQuick += r
                } else {
                    fileJobs += r
                }
            }

            var inlineDelivered = 0
            for (r in inlineQuick) {
                if (shouldStop()) break
                when (sendQuickTextWithRetry(lan, r, batchInfo, shouldStop)) {
                    InlineOutcome.DELIVERED -> {
                        queue.remove(r.job.id)
                        inlineDelivered++
                        tracker?.let { emitBatch(it.onItemDone(r.job.id, r.size, System.currentTimeMillis())) }
                    }
                    InlineOutcome.FALLBACK_TO_FILE -> fileJobs += r
                }
            }

            if (fileJobs.isEmpty() || shouldStop()) {
                if (tracker != null && !tracker.isFinished()) {
                    emitBatch(tracker.finish(interruptedRemainingAsFailed = true))
                }
                return inlineDelivered
            }

            val plan = try {
                lan.plan(
                    fileJobs.map {
                        LanPlanItem(
                            id = it.job.id,
                            sha256 = it.sha,
                            size = it.size,
                            delivery = it.job.delivery.wire,
                            client_id = it.job.clientId,
                        )
                    },
                    batch = batchInfo,
                )
            } catch (e: LanRevoked) {
                throw e
            } catch (e: LanUnavailable) {
                throw e
            } catch (_: IOException) {
                null // Older PCs can still accept an upload starting at byte zero.
            }
            var alreadyDelivered = 0
            val toSend: List<Ready>
            val offsets: Map<String, Long>
            if (plan != null) {
                val haveIds = plan.have.toHashSet()
                if (haveIds.isNotEmpty()) {
                    for (r in fileJobs) {
                        if (r.job.id in haveIds) {
                            queue.remove(r.job.id)
                            alreadyDelivered++
                            tracker?.let { emitBatch(it.onItemDone(r.job.id, r.size, System.currentTimeMillis())) }
                        }
                    }
                }
                toSend = fileJobs.filterNot { it.job.id in haveIds }
                offsets = plan.want.associate { it.id to it.offset }
            } else {
                toSend = fileJobs
                offsets = emptyMap()
            }
            val uploaded = if (toSend.isNotEmpty()) {
                sendDirectAll(lan, toSend, offsets, batchInfo, tracker, emitBatch, onTransferProgress, shouldStop)
            } else {
                0
            }
            if (tracker != null && !tracker.isFinished()) {
                emitBatch(tracker.finish(interruptedRemainingAsFailed = true))
            }
            return inlineDelivered + alreadyDelivered + uploaded
        } catch (e: Exception) {
            if (tracker != null && !tracker.isFinished()) {
                emitBatch(tracker.finish(interruptedRemainingAsFailed = true))
            }
            throw e
        }
    }

    private enum class InlineOutcome { DELIVERED, FALLBACK_TO_FILE }

    private fun sendQuickTextWithRetry(
        lan: LanClient,
        r: Ready,
        batchInfo: LanBatchInfo?,
        shouldStop: () -> Boolean,
    ): InlineOutcome {
        val text = try {
            r.file.readText(Charsets.UTF_8)
        } catch (_: IOException) {
            return InlineOutcome.FALLBACK_TO_FILE
        }
        if (text.isBlank()) return InlineOutcome.FALLBACK_TO_FILE
        for (attempt in 0 until 4) {
            if (shouldStop()) throw UploadInterrupted()
            try {
                when (
                    lan.sendQuickText(
                        kind = r.job.kind.wire,
                        text = text,
                        clientId = r.job.clientId,
                        batchId = batchInfo?.id,
                        batchTotal = batchInfo?.total_items,
                        batchBytes = batchInfo?.total_bytes,
                    )
                ) {
                    is LanQuickTextResult.Stored -> return InlineOutcome.DELIVERED
                    LanQuickTextResult.Unsupported, LanQuickTextResult.TooLarge -> return InlineOutcome.FALLBACK_TO_FILE
                    LanQuickTextResult.Busy -> Thread.sleep(2000)
                }
            } catch (e: UploadInterrupted) {
                throw e
            } catch (e: LanRevoked) {
                throw e
            } catch (e: LanUnavailable) {
                throw e
            } catch (e: InterruptedException) {
                throw UploadInterrupted()
            } catch (e: IOException) {
                if (attempt >= 3 || shouldStop()) throw LanUnavailable("PC connection lost", e)
                try {
                    Thread.sleep(500)
                } catch (_: InterruptedException) {
                    throw UploadInterrupted()
                }
            }
        }
        throw LanUnavailable("Direct send did not finish")
    }

    private class Ready(val job: SendJob, val file: File, val sha: String, val size: Long)

    /**
     * Upload [ready] over [DIRECT_STREAMS] parallel connections. Many small files are bound by per-file round
     * trips rather than bandwidth; two streams hide most of that (docs/LAN_SPEED.md). Each file is still one
     * resumable PUT. Stops picking new files once the user stops or the PC is lost.
     */
    private fun sendDirectAll(
        lan: LanClient,
        ready: List<Ready>,
        offsets: Map<String, Long>,
        batchInfo: LanBatchInfo?,
        tracker: BatchTransferTracker?,
        onBatchNotification: (BatchNotificationModel) -> Unit,
        onTransferProgress: ((TransferProgress) -> Boolean)?,
        shouldStop: () -> Boolean,
    ): Int {
        val next = AtomicInteger(0)
        val delivered = AtomicInteger(0)
        val interrupted = AtomicBoolean(false)
        val lost = AtomicBoolean(false)
        val revoked = AtomicBoolean(false)
        val removed = AtomicBoolean(false)
        val stop = { interrupted.get() || revoked.get() || shouldStop() }
        val worker = Runnable {
            while (!interrupted.get() && !lost.get() && !revoked.get()) {
                val i = next.getAndIncrement()
                if (i >= ready.size) return@Runnable
                val r = ready[i]
                if (shouldStop()) { interrupted.set(true); return@Runnable }
                try {
                    val offset = offsets[r.job.id]?.coerceIn(0L, r.size) ?: 0L
                    var lastSingleProgressMs = 0L
                    val singleTitle = if (tracker == null) "Sending ${SendNaming.shortDisplayName(r.job.name, 28)}" else null
                    if (singleTitle != null) {
                        onTransferProgress?.invoke(
                            TransferProgress.fileBytes(singleTitle, offset, r.size, "Sending over Wi-Fi"),
                        )
                    }
                    val onBytes: (Long) -> Unit = { sentSoFar ->
                        val now = System.currentTimeMillis()
                        if (tracker != null) {
                            tracker.onItemBytes(r.job.id, sentSoFar, now)?.let(onBatchNotification)
                        } else if (singleTitle != null && onTransferProgress != null &&
                            now - lastSingleProgressMs >= BatchTransferTracker.DEFAULT_BYTE_THROTTLE_MS
                        ) {
                            lastSingleProgressMs = now
                            onTransferProgress(
                                TransferProgress.fileBytes(singleTitle, sentSoFar, r.size, "Sending over Wi-Fi"),
                            )
                        }
                    }
                    if (sendDirect(lan, r.file, r.job, r.sha, r.size, offset, batchInfo, onBytes, stop)) {
                        queue.remove(r.job.id)
                        delivered.incrementAndGet()
                        tracker?.let { onBatchNotification(it.onItemDone(r.job.id, r.size, System.currentTimeMillis())) }
                    }
                } catch (_: UploadInterrupted) {
                    interrupted.set(true)
                } catch (e: LanRevoked) {
                    if (e.removed) removed.set(true)
                    revoked.set(true)
                } catch (_: IOException) {
                    lost.set(true)
                } catch (_: InterruptedException) {
                    interrupted.set(true)
                }
            }
        }
        val extra = (1 until minOf(DIRECT_STREAMS, ready.size)).map { Thread(worker, "cloudwind-send-$it").apply { start() } }
        worker.run()
        extra.forEach { it.join() }
        if (revoked.get()) throw LanRevoked(removed.get())
        if (lost.get()) throw LanUnavailable("PC connection lost")
        return delivered.get()
    }

    /** Returns resume byte offset, or null if `/plan` reports the job already has a receipt (`have`). */
    private fun queryDropResumeOffset(lan: LanClient, job: SendJob, sha: String, size: Long): Long? {
        val plan = lan.plan(
            listOf(
                LanPlanItem(
                    id = job.id,
                    sha256 = sha,
                    size = size,
                    delivery = job.delivery.wire,
                    client_id = job.clientId,
                ),
            ),
        )
        if (job.id in plan.have) return null
        return plan.want.firstOrNull { it.id == job.id }?.offset?.coerceIn(0L, size) ?: 0L
    }

    private fun sendDirect(
        lan: LanClient,
        file: File,
        job: SendJob,
        sha: String,
        size: Long,
        startOffset: Long,
        batchInfo: LanBatchInfo?,
        onBytes: (Long) -> Unit,
        shouldStop: () -> Boolean,
    ): Boolean {
        var offset = startOffset
        for (attempt in 0 until 4) {
            try {
                when (
                    val r = lan.send(
                        sha256 = sha,
                        size = size,
                        offset = offset,
                        name = job.name,
                        modified = job.createdAt,
                        open = { file.inputStream() },
                        shouldStop = shouldStop,
                        delivery = job.delivery.wire,
                        clientId = job.clientId,
                        batchId = batchInfo?.id,
                        batchTotal = batchInfo?.total_items,
                        batchBytes = batchInfo?.total_bytes,
                        onBytes = onBytes,
                    )
                ) {
                    is LanSend.Stored -> return true
                    is LanSend.Conflict -> offset = r.have
                    is LanSend.Progress -> offset = r.have
                    LanSend.BadHash -> offset = 0L
                    LanSend.Busy -> Thread.sleep(2000)
                }
            } catch (e: UploadInterrupted) {
                throw e
            } catch (e: LanRevoked) {
                throw e
            } catch (e: LanUnavailable) {
                throw e
            } catch (e: IOException) {
                if (attempt >= 3 || shouldStop()) throw e
                try {
                    Thread.sleep(500)
                } catch (_: InterruptedException) {
                    throw UploadInterrupted()
                }
                // Re-query the PC's partial offset (or receipt in `have`) so post-commit drops don't duplicate.
                offset = queryDropResumeOffset(lan, job, sha, size) ?: return true
            }
        }
        throw LanUnavailable("Direct send did not finish")
    }

    private companion object {
        /** Parallel uploads for a multi-file share. */
        const val DIRECT_STREAMS = 2
    }
}

object SendScheduler {
    private const val WORK_NAME = "cloudwind-send-to-pc"

    fun enqueueBackground(context: Context) = enqueue(context, ExistingWorkPolicy.APPEND_OR_REPLACE)

    /** What waits is sent now. The rest between attempts may have grown to hours while the computer was off. */
    fun computerAnswers(context: Context) {
        val rests = runCatching { WorkManager.getInstance(context).getWorkInfosForUniqueWork(WORK_NAME).get() }.getOrNull().orEmpty()
            .filterNot { it.state.isFinished }
        if (rests.isNotEmpty() && rests.none { it.state == WorkInfo.State.RUNNING }) enqueue(context, ExistingWorkPolicy.REPLACE)
    }

    private fun enqueue(context: Context, policy: ExistingWorkPolicy) {
        val req = OneTimeWorkRequestBuilder<SendWorker>()
            .setConstraints(Device.localNetworkConstraints())
            .setExpedited(OutOfQuotaPolicy.RUN_AS_NON_EXPEDITED_WORK_REQUEST)
            .setBackoffCriteria(BackoffPolicy.LINEAR, 1, TimeUnit.MINUTES)
            .build()
        WorkManager.getInstance(context).enqueueUniqueWork(WORK_NAME, policy, req)
    }

    fun cancel(context: Context) {
        WorkManager.getInstance(context).cancelUniqueWork(WORK_NAME)
    }
}

class SendWorker(context: Context, params: WorkerParameters) : CoroutineWorker(context, params) {
    override suspend fun getForegroundInfo(): androidx.work.ForegroundInfo {
        val pc = Settings(applicationContext).pcName ?: "your computer"
        return Notifications.foregroundProgress(
            applicationContext,
            TransferProgress(title = "Sending to $pc…", text = "Sending over Wi-Fi", indeterminate = true),
            id = Notifications.SEND_FG_ID,
            deferShort = true,
        )
    }

    override suspend fun doWork(): Result = withContext(Dispatchers.IO) {
        val ctx = applicationContext
        val settings = Settings(ctx)
        if (!SecureStore(ctx).hasPairing()) return@withContext Result.failure()

        val budget = FgBudget(ctx)
        var fgStart = 0L
        var emittedBatch = false
        val queue = SendQueue(ctx)
        fun waiting(): String {
            val devices = YourDevices.current(ctx)
            val names = queue.list().map { devices?.computer(it.target)?.name?.v }.distinct()
            return names.singleOrNull()?.let(::waitingForPcMessage) ?: waitingForPc(settings)
        }
        try {
            val runner = SendRunner(
                queue,
                nameOf = { YourDevices.current(ctx)?.computer(it.computerId)?.name?.v },
                onLost = LanSession::invalidate,
            ) { target ->
                val devices = YourDevices.current(ctx)
                // A computer that has been removed meanwhile is replaced by the first that answers.
                if (devices == null) LanSession.obtain(ctx) else DeviceLinks.first(ctx, devices.computer(target)?.id, shouldStop = { isStopped })
            }
            val outcome = runner.sendJobs(
                pcName = settings.pcName,
                shouldStop = { isStopped },
                onTransferStart = { name ->
                    if (fgStart == 0L && budget.remainingMs() > 0L) {
                        try {
                            val pc = name ?: "your computer"
                            setForegroundAsync(
                                Notifications.foregroundProgress(
                                    ctx,
                                    TransferProgress(title = "Sending to $pc…", text = "Sending over Wi-Fi", indeterminate = true),
                                    id = Notifications.SEND_FG_ID,
                                    deferShort = true,
                                ),
                            ).get()
                            fgStart = System.currentTimeMillis()
                        } catch (_: Exception) {
                            // Background retry without FGS exemption: continue inside WorkManager.
                        }
                    }
                },
                onTransferProgress = { progress ->
                    if (fgStart != 0L) {
                        Notifications.updateTransferProgress(ctx, Notifications.SEND_FG_ID, progress)
                        true
                    } else {
                        false
                    }
                },
                onBatchNotification = { model ->
                    emittedBatch = true
                    Notifications.showBatchNotification(ctx, model)
                },
                onExpired = { expired ->
                    val count = expired.size
                    val pc = settings.pcName ?: "your computer"
                    Notifications.showSendResult(
                        ctx,
                        "Not sent",
                        (if (count == 1) "1 item" else "$count items") + " couldn't reach $pc for 7 days. Send again when both are on the same Wi-Fi.",
                    )
                },
            )
            when {
                outcome.retry -> {
                    if (!emittedBatch && !isStopped && runAttemptCount == 0) {
                        Notifications.showSendResult(ctx, "Waiting to send", waiting())
                    }
                    Result.retry()
                }
                else -> {
                    if (outcome.sent > 0 && !emittedBatch) {
                        val total = outcome.sent
                        Notifications.showSendResult(
                            ctx, if (total == 1) "Sent" else "Sent $total items", "To ${settings.pcName ?: "your computer"}",
                        )
                    }
                    Result.success()
                }
            }
        } catch (e: LanRevoked) {
            RevocationHandler.handleRevoked(ctx, e)
            Result.failure()
        } catch (_: IOException) {
            if (!emittedBatch && !isStopped && runAttemptCount == 0) {
                Notifications.showSendResult(ctx, "Waiting to send", waiting())
            }
            Result.retry()
        } finally {
            if (fgStart != 0L) budget.record(fgStart, System.currentTimeMillis())
        }
    }
}

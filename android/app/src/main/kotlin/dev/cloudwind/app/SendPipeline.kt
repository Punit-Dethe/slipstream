package dev.cloudwind.app

import dev.cloudwind.core.Explained
import dev.cloudwind.core.PHONE_IS_FULL
import dev.cloudwind.core.explain
import android.content.Context
import android.net.Uri
import android.provider.OpenableColumns
import dev.cloudwind.core.ShelfSync
import java.io.File
import java.io.IOException
import java.util.UUID

internal class ShelfFileTooLargeException(val fileName: String, val sizeBytes: Long) :
    IOException("$fileName is too large for a collection")

internal data class ProbedUriMeta(
    val name: String,
    val mime: String,
    val sizeBytes: Long,
)

internal data class StagedShelfFile(
    val name: String,
    val mime: String,
    val kind: String,
    val size: Long,
    val path: String,
)

sealed interface QuickSendOutcome {
    data object Empty : QuickSendOutcome
    data object NotPaired : QuickSendOutcome
    data class Queued(val count: Int, val onLocalNetwork: Boolean, val pcName: String?) : QuickSendOutcome
    data class PartialError(val queued: Int, val message: String) : QuickSendOutcome
    data class Error(val message: String) : QuickSendOutcome

    fun toastMessage(): String = when (this) {
        Empty -> "Nothing to send"
        NotPaired -> CONNECT_FIRST
        is Queued -> when {
            !onLocalNetwork -> waitingForPcMessage(pcName)
            count == 1 -> "Sending…"
            else -> "Sending $count items…"
        }
        is PartialError -> message
        is Error -> message
    }
}

sealed interface CategoryAddOutcome {
    data object Empty : CategoryAddOutcome
    data object NotPaired : CategoryAddOutcome
    data class Added(val count: Int, val categoryId: String, val categoryName: String) : CategoryAddOutcome
    data class TooLarge(val fileName: String, val sizeBytes: Long) : CategoryAddOutcome
    data class Error(val message: String) : CategoryAddOutcome

    fun toastMessage(): String = when (this) {
        Empty -> "Nothing to add"
        NotPaired -> CONNECT_FIRST
        is Added -> if (count == 1) "Added to $categoryName" else "Added $count items to $categoryName"
        is TooLarge -> "${SendNaming.shortDisplayName(fileName, 28)} is too large for a collection (50 MB at most)"
        is Error -> message
    }
}

internal fun waitingForPcMessage(pcName: String?): String =
    "Sends once this phone and ${pcName?.trim()?.takeIf { it.isNotEmpty() } ?: "your computer"} are on the same Wi-Fi"

internal const val CONNECT_FIRST = "Open Slipstream and connect a computer first"
internal const val DOWNLOADS_LATER = "Downloads once this phone and your computer are on the same Wi-Fi"

internal fun shelfKindForMime(mime: String?): String =
    if (mime?.startsWith("image/", ignoreCase = true) == true) ShelfSync.KIND_IMAGE else ShelfSync.KIND_FILE

/**
 * Pure Quick Send batch staging orchestration shared by the system share target (`SendToPcActivity`)
 * and the in-app Send FAB. Always schedules the background sender when at least one item staged.
 */
internal fun <T> enqueueQuickSendItems(
    items: List<T>,
    hasPairing: Boolean,
    onLocalNetwork: Boolean,
    pcName: String?,
    sharedText: String? = null,
    stageItem: (T) -> Unit,
    stageText: (String) -> Unit = {},
    onScheduleBackground: () -> Unit,
): QuickSendOutcome {
    if (!hasPairing) return QuickSendOutcome.NotPaired
    val text = sharedText?.takeIf { it.isNotBlank() }
    if (items.isEmpty() && text == null) return QuickSendOutcome.Empty

    var queued = 0
    return try {
        for (item in items) {
            stageItem(item)
            queued++
        }
        if (items.isEmpty() && text != null) {
            stageText(text)
            queued++
        }
        QuickSendOutcome.Queued(count = queued, onLocalNetwork = onLocalNetwork, pcName = pcName)
    } catch (e: IOException) {
        if (queued == 0) QuickSendOutcome.Error(explain(e, "Couldn't read this. Try sharing it again."))
        else QuickSendOutcome.PartialError(queued, explain(e, "Sending $queued. The rest couldn't be read."))
    } catch (_: SecurityException) {
        if (queued == 0) QuickSendOutcome.Error("Slipstream isn't allowed to read this. Try sharing it again.")
        else QuickSendOutcome.PartialError(queued, "Sending $queued. The rest couldn't be read.")
    } finally {
        if (queued > 0) onScheduleBackground()
    }
}

/**
 * Pure category-add batch orchestration shared by `SendToPcActivity` (share sheet "Add to category")
 * and the in-app category "+" button. Stages and validates every file before creating/writing DB rows,
 * cleaning up staged temp files if any item fails or exceeds the 50 MB category limit.
 */
internal fun <T> enqueueCategoryItems(
    items: List<T>,
    hasPairing: Boolean,
    resolveCategory: () -> Pair<String, String>,
    sharedText: String? = null,
    stageItem: (T) -> StagedShelfFile,
    cleanupStaged: (StagedShelfFile) -> Unit = { try { File(it.path).delete() } catch (_: Exception) {} },
    enqueueFile: (categoryId: String, file: StagedShelfFile) -> Unit,
    enqueueText: (categoryId: String, kind: String, text: String) -> Unit = { _, _, _ -> },
    onEnqueued: () -> Unit,
): CategoryAddOutcome {
    if (!hasPairing) return CategoryAddOutcome.NotPaired
    val text = sharedText?.takeIf { it.isNotBlank() }
    if (items.isEmpty() && text == null) return CategoryAddOutcome.Empty

    var enqueued = 0
    val stagedFiles = mutableListOf<StagedShelfFile>()
    var committedCount = 0
    return try {
        if (items.isNotEmpty()) {
            for (item in items) {
                stagedFiles += stageItem(item)
            }
        } else if (text != null && ShelfShareLimits.isTextTooLarge(text)) {
            throw ShelfFileTooLargeException("Shared text", text.toByteArray(Charsets.UTF_8).size.toLong())
        }

        val (categoryId, categoryName) = resolveCategory()
        if (stagedFiles.isNotEmpty()) {
            for (staged in stagedFiles) {
                enqueueFile(categoryId, staged)
                committedCount++
                enqueued++
            }
        } else if (text != null) {
            val (kind, normalizedText) = ShelfSync.normalizeSharedText(text)
            enqueueText(categoryId, kind, normalizedText)
            enqueued++
        }
        CategoryAddOutcome.Added(count = enqueued, categoryId = categoryId, categoryName = categoryName)
    } catch (e: ShelfFileTooLargeException) {
        CategoryAddOutcome.TooLarge(e.fileName, e.sizeBytes)
    } catch (e: IOException) {
        CategoryAddOutcome.Error(explain(e, "Couldn't read this. Try adding it again."))
    } catch (_: SecurityException) {
        CategoryAddOutcome.Error("Slipstream isn't allowed to read this. Try adding it again.")
    } finally {
        if (committedCount < stagedFiles.size) {
            for (i in committedCount until stagedFiles.size) {
                cleanupStaged(stagedFiles[i])
            }
        }
        if (enqueued > 0) onEnqueued()
    }
}

/**
 * Shared Android file staging & queueing pipeline used by both the Share sheet (`SendToPcActivity`)
 * and the in-app file pickers (Home Send FAB and Category "+" button).
 */
internal object SendPipeline {
    fun probeUriMeta(ctx: Context, uri: Uri, mimeHint: String? = null): ProbedUriMeta {
        val resolver = ctx.contentResolver
        var displayName: String? = null
        var knownSize = -1L
        try {
            resolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE), null, null, null)?.use { c ->
                if (c.moveToFirst()) {
                    val nameIdx = c.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                    if (nameIdx >= 0 && !c.isNull(nameIdx)) displayName = c.getString(nameIdx)
                    val sizeIdx = c.getColumnIndex(OpenableColumns.SIZE)
                    if (sizeIdx >= 0 && !c.isNull(sizeIdx)) knownSize = c.getLong(sizeIdx)
                }
            }
        } catch (_: Exception) {}

        if (knownSize < 0L) {
            try {
                resolver.openAssetFileDescriptor(uri, "r")?.use { afd ->
                    if (afd.length > 0L) knownSize = afd.length
                }
            } catch (_: Exception) {}
        }

        val resolvedMime = resolver.getType(uri) ?: mimeHint ?: "application/octet-stream"
        val name = SendNaming.resolveName(displayName, uri.lastPathSegment, resolvedMime)
        return ProbedUriMeta(name = name, mime = resolvedMime, sizeBytes = knownSize)
    }

    fun stageUriForShelf(ctx: Context, uri: Uri, mimeHint: String? = null): StagedShelfFile {
        val meta = probeUriMeta(ctx, uri, mimeHint)
        if (meta.sizeBytes > 0L && ShelfShareLimits.isFileTooLarge(meta.sizeBytes)) {
            throw ShelfFileTooLargeException(meta.name, meta.sizeBytes)
        }

        val dir = ShelfCache.stageDir(ctx)
        val needed = if (meta.sizeBytes > 0L) meta.sizeBytes else 0L
        val usable = dir.usableSpace
        if (usable > 0L && usable < needed + ShelfShareLimits.STAGE_FREE_RESERVE_BYTES) {
            throw Explained(PHONE_IS_FULL)
        }

        val kind = shelfKindForMime(meta.mime)
        val dest = File(dir, "${UUID.randomUUID()}.bin")
        val input = ctx.contentResolver.openInputStream(uri) ?: throw Explained("Couldn't read this file. Try picking it again.")
        try {
            var written = 0L
            input.use { src ->
                dest.outputStream().buffered().use { out ->
                    val buf = ByteArray(64 * 1024)
                    while (true) {
                        val n = src.read(buf)
                        if (n < 0) break
                        written += n
                        if (ShelfShareLimits.isFileTooLarge(written)) {
                            throw ShelfFileTooLargeException(meta.name, maxOf(written, meta.sizeBytes))
                        }
                        out.write(buf, 0, n)
                    }
                }
            }
            return StagedShelfFile(name = meta.name, mime = meta.mime, kind = kind, size = written, path = dest.absolutePath)
        } catch (e: Exception) {
            dest.delete()
            throw e
        }
    }

    fun quickSendUris(
        ctx: Context,
        uris: List<Uri>,
        mimeHint: String? = null,
        sharedText: String? = null,
        target: SendTarget? = null,
    ): QuickSendOutcome {
        val appCtx = ctx.applicationContext
        val queue = SendQueue(appCtx)
        target?.let { SendTargets.used(appCtx, it.id) }
        return enqueueQuickSendItems(
            items = uris,
            hasPairing = SendTargets.any(appCtx),
            onLocalNetwork = Device.onLocalNetwork(appCtx),
            pcName = target?.name ?: Settings(appCtx).pcName,
            sharedText = sharedText,
            stageItem = { uri -> queue.stageUri(appCtx, uri, mimeHint, SendDelivery.QUICK, target?.id) },
            stageText = { text -> queue.stageText(text, SendDelivery.QUICK, target = target?.id) },
            onScheduleBackground = { SendScheduler.enqueueBackground(appCtx) },
        )
    }

    /** Shared collections stay usable on this phone, also after it has left the user's devices. */
    fun hasCollections(ctx: Context): Boolean = ShelfDb(ctx).library.active || SecureStore(ctx).loadPairing() != null

    fun addUrisToCategory(
        ctx: Context,
        uris: List<Uri>,
        resolveCategory: (ShelfDb) -> Pair<String, String>,
        mimeHint: String? = null,
        sharedText: String? = null,
    ): CategoryAddOutcome {
        val appCtx = ctx.applicationContext
        val db = ShelfDb(appCtx)
        return enqueueCategoryItems(
            items = uris,
            hasPairing = hasCollections(appCtx),
            resolveCategory = { resolveCategory(db) },
            sharedText = sharedText,
            stageItem = { uri -> stageUriForShelf(appCtx, uri, mimeHint) },
            enqueueFile = { categoryId, staged ->
                db.enqueueAddFileItem(
                    categoryId = categoryId,
                    kind = staged.kind,
                    name = staged.name,
                    mime = staged.mime,
                    size = staged.size,
                    stagedPath = staged.path,
                )
            },
            enqueueText = { categoryId, kind, normalizedText ->
                db.enqueueAddTextItem(categoryId, kind, normalizedText)
            },
            onEnqueued = {
                OutboxScheduler.checkSoon(appCtx)
                if (CloudBackup.signedIn(appCtx)?.state?.value?.signInAgain == false) CloudBackup.finishLater(appCtx)
            },
        )
    }
}

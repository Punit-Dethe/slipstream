package dev.cloudwind.app

import dev.cloudwind.core.PHONE_IS_FULL
import android.content.Context
import android.graphics.Bitmap
import android.graphics.ImageDecoder
import android.media.ThumbnailUtils
import android.net.Uri
import android.os.StatFs
import android.util.Log
import android.util.Size
import androidx.core.content.FileProvider
import dev.cloudwind.core.Crypto
import dev.cloudwind.core.LanClient
import dev.cloudwind.core.LanRevoked
import dev.cloudwind.core.LibraryArchive
import dev.cloudwind.core.LibraryFiles
import dev.cloudwind.core.LocalOriginal
import dev.cloudwind.core.Outbox
import dev.cloudwind.core.SharedLibrary
import dev.cloudwind.core.ShelfFileFetch
import dev.cloudwind.core.ShelfItem
import dev.cloudwind.core.ShelfSync
import dev.cloudwind.core.ShelfThumbFetch
import dev.cloudwind.core.StagedFile
import dev.cloudwind.core.UploadInterrupted
import dev.cloudwind.core.fetchLibraryBlob
import dev.cloudwind.core.fetchShelfFile
import dev.cloudwind.core.fetchShelfThumb
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.FileOutputStream
import java.io.IOException
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.TimeUnit
import java.util.concurrent.locks.ReentrantLock

sealed interface ShelfFileResult {
    data class Ready(val file: File) : ShelfFileResult
    data class Failed(val message: String) : ShelfFileResult
}

sealed interface KeptFile {
    /** [saved] is false when the file could be loaded but not copied to Downloads. */
    data class Ready(val uri: Uri, val mime: String, val saved: Boolean) : KeptFile
    data class Failed(val message: String) : KeptFile
}

/**
 * Disk caches for shelf thumbnails (lazy, visible cards only, bounded LRU cap) and on-demand full
 * clip files (never fetched until the user explicitly opens, copies, or shares a clip).
 */
object ShelfCache {
    private const val INCOMPLETE = "This file didn't arrive complete. Try again."
    private const val THUMB_MAX_BYTES = 20L * 1024 * 1024 // 20 MiB
    private const val FILE_MAX_BYTES = 64L * 1024 * 1024 // 64 MiB
    private const val TEXT_NAME = "clip.txt"
    private const val THUMB_PIXELS = 640
    /** Larger images are only loaded when the user opens them. */
    private const val THUMB_SOURCE_MAX_BYTES = 8L * 1024 * 1024
    private const val STALE_PART_MS = 24L * 60L * 60L * 1000L // 24 hours

    private val inFlightThumbs = ConcurrentHashMap.newKeySet<String>()

    fun thumbDir(ctx: Context): File = File(ctx.applicationContext.cacheDir, "shelf_thumbs").apply { mkdirs() }
    fun fileDir(ctx: Context): File = File(ctx.applicationContext.cacheDir, "shelf_files").apply { mkdirs() }
    fun stageDir(ctx: Context): File = File(ctx.applicationContext.filesDir, "shelf_queue").apply { mkdirs() }

    private fun safeKey(id: String): String =
        id.replace(Regex("[^a-zA-Z0-9._-]"), "_").take(80)

    fun thumbFile(ctx: Context, itemId: String): File = File(thumbDir(ctx), "${safeKey(itemId)}.img")

    fun existingThumbPath(ctx: Context, itemId: String, sha256: String? = null): String? {
        val hash = Outbox.normalizeSha256(sha256)
        val candidates = if (hash != null) listOf(thumbFile(ctx, hash), thumbFile(ctx, itemId)) else listOf(thumbFile(ctx, itemId))
        val f = candidates.firstOrNull { it.exists() && it.length() > 0L } ?: return null
        f.setLastModified(System.currentTimeMillis())
        return f.absolutePath
    }

    /**
     * Fetches one thumbnail lazily if not cached already. Returns the absolute path when available,
     * or null on 404/offline. Coalesces concurrent requests for the same item id.
     */
    fun fetchThumbIfNeeded(ctx: Context, itemId: String): String? {
        existingThumbPath(ctx, itemId)?.let { return it }
        if (PendingShelfOp.isPendingId(itemId)) return null
        if (!inFlightThumbs.add(itemId)) return null
        try {
            val library = ShelfDb(ctx).library
            if (library.active) return sharedThumb(ctx, library, itemId)
            val lan = LanSession.obtain(ctx) ?: return null
            return (lan.fetchShelfThumb(itemId) as? ShelfThumbFetch.Found)?.let { saveThumb(ctx, itemId, it.bytes) }
        } catch (e: LanRevoked) {
            RevocationHandler.handleRevoked(ctx, e)
            return null
        } catch (_: IOException) {
            return null
        } finally {
            inFlightThumbs.remove(itemId)
        }
    }

    @Synchronized private fun saveThumb(ctx: Context, itemId: String, bytes: ByteArray): String {
        val dst = thumbFile(ctx, itemId)
        val tmp = File(dst.parentFile, "${dst.name}.tmp")
        tmp.writeBytes(bytes)
        if (!tmp.renameTo(dst)) {
            dst.writeBytes(bytes)
            tmp.delete()
        }
        pruneDir(thumbDir(ctx), THUMB_MAX_BYTES)
        return dst.absolutePath
    }

    /**
     * Only the computer an image was added on has a small version of it. Otherwise the image itself
     * is loaded, if it is not large, and scaled here.
     */
    private fun sharedThumb(ctx: Context, library: SharedLibrary, itemId: String): String? {
        val item = library.item(itemId) ?: return null
        val hash = item.sha256 ?: return null
        existingThumbPath(ctx, itemId, hash)?.let { return it }
        val here = library.original(hash)?.let { File(it.path) }?.takeIf(File::isFile)
            ?: cachedContent(ctx, hash)
        val isVideo = item.mime?.startsWith("video/") == true
        if (here == null) {
            for (lan in DeviceLinks.connected(ctx)) {
                val found = try {
                    lan.fetchShelfThumb(item.id) as? ShelfThumbFetch.Found
                } catch (e: LanRevoked) {
                    throw e
                } catch (_: IOException) {
                    null
                }
                if (found != null) return saveThumb(ctx, hash, found.bytes)
            }
            val cloud = CloudBackup.signedIn(ctx)
            cloud?.thumbnail(hash)?.let { return saveThumb(ctx, hash, it) }
            if (isVideo || item.size > THUMB_SOURCE_MAX_BYTES) return null
            if (cloud?.has(hash) == true && DeviceLinks.online.value.isEmpty()) return null
        }
        val source = here ?: (fetchFullFileResult(ctx, item.id, item.name, item.size, hash) as? ShelfFileResult.Ready)?.file ?: return null
        return try {
            val bitmap = if (isVideo) ThumbnailUtils.createVideoThumbnail(source, Size(THUMB_PIXELS, THUMB_PIXELS), null)
            else image(source, THUMB_PIXELS)
            saveThumb(ctx, hash, jpeg(bitmap, 82))
        } catch (_: IOException) {
            null // Not an image or video this phone can read.
        }
    }

    private fun image(source: File, pixels: Int): Bitmap = ImageDecoder.decodeBitmap(ImageDecoder.createSource(source)) { decoder, info, _ ->
        decoder.allocator = ImageDecoder.ALLOCATOR_SOFTWARE
        val largest = maxOf(info.size.width, info.size.height)
        if (largest > pixels) {
            val scale = pixels.toFloat() / largest
            decoder.setTargetSize((info.size.width * scale).toInt().coerceAtLeast(1), (info.size.height * scale).toInt().coerceAtLeast(1))
        }
    }

    private fun jpeg(bitmap: Bitmap, quality: Int): ByteArray = ByteArrayOutputStream().use { out ->
        bitmap.compress(Bitmap.CompressFormat.JPEG, quality, out)
        bitmap.recycle()
        out.toByteArray()
    }

    /** A picture of an image or a video in at most [limit] bytes, for devices without the file. */
    fun small(file: File, mime: String?, limit: Int): ByteArray? {
        for (pixels in intArrayOf(256, 160, 96)) {
            val bytes = try {
                jpeg(
                    when {
                        mime?.startsWith("video/") == true -> ThumbnailUtils.createVideoThumbnail(file, Size(pixels, pixels), null)
                        else -> image(file, pixels)
                    },
                    75,
                )
            } catch (_: IOException) {
                return null
            }
            if (bytes.size <= limit) return bytes
        }
        return null
    }

    /** The shared files that are here, by their checksum. */
    fun contents(ctx: Context): Map<String, File> = fileDir(ctx).listFiles().orEmpty()
        .filter { it.name.length > 65 && it.name[64] == '-' && it.length() > 0 }.associateBy { it.name.take(64) }

    /** Shared files are kept by content, so it does not matter which computer or item they came with. */
    internal fun cachedContent(ctx: Context, sha256: String): File? =
        fileDir(ctx).listFiles { f -> f.name.startsWith("$sha256-") }?.firstOrNull { it.length() > 0 }

    /** A computer has confirmed this original, so from now on it is an ordinary cached file. */
    fun adoptOriginal(ctx: Context, original: LocalOriginal) {
        val source = File(original.path)
        val item = ShelfDb(ctx).library.item(original.uid)
        val isFile = item?.kind == ShelfSync.KIND_FILE || item?.kind == ShelfSync.KIND_IMAGE
        val name = ReceivedNaming.sanitize(if (isFile) item?.name ?: original.uid else TEXT_NAME)
        val target = File(fileDir(ctx), "${original.sha256}-$name")
        if (original.size > FILE_MAX_BYTES || !source.renameTo(target)) source.delete()
        else {
            target.setLastModified(System.currentTimeMillis())
            pruneDir(fileDir(ctx), FILE_MAX_BYTES, keep = target)
        }
    }

    /**
     * Downloads a clip's full payload on demand (supports HTTP Range resume), verifying expected size
     * and optional SHA-256 across resumes, checking StatFs free space with a 128 MiB reserve, and
     * evicting old cached files sensibly before reporting an error.
     */
    fun fetchFullFileResult(
        ctx: Context,
        itemId: String,
        displayName: String?,
        expectedSize: Long,
        expectedSha256: String? = null,
        shouldStop: () -> Boolean = { false },
    ): ShelfFileResult = oneAtATime(Outbox.normalizeSha256(expectedSha256) ?: safeKey(itemId), shouldStop) {
        fetchAlone(ctx, itemId, displayName, expectedSize, expectedSha256, shouldStop)
    } ?: ShelfFileResult.Failed(INCOMPLETE)

    private class Turn { val lock = ReentrantLock(); var users = 0 }
    private val turns = HashMap<String, Turn>()

    /**
     * A picture can be opened while its preview is still loading. The second one waits and then finds the
     * file here, instead of both writing the same partial download. Null if [shouldStop] ends the wait.
     */
    internal fun <T> oneAtATime(key: String, shouldStop: () -> Boolean = { false }, body: () -> T): T? {
        val turn = synchronized(turns) { turns.getOrPut(key, ::Turn).also { it.users++ } }
        try {
            while (!turn.lock.tryLock(100, TimeUnit.MILLISECONDS)) if (shouldStop()) return null
            try { return body() } finally { turn.lock.unlock() }
        } finally {
            synchronized(turns) { if (--turn.users == 0) turns.remove(key) }
        }
    }

    private fun fetchAlone(
        ctx: Context,
        itemId: String,
        displayName: String?,
        expectedSize: Long,
        expectedSha256: String?,
        shouldStop: () -> Boolean,
    ): ShelfFileResult {
        val library = ShelfDb(ctx).library
        val hash = Outbox.normalizeSha256(expectedSha256)
        val shared = hash != null && library.active
        if (shared) {
            library.original(hash!!)?.let { File(it.path) }?.takeIf(File::isFile)?.let { return ShelfFileResult.Ready(named(ctx, it, hash, displayName)) }
        }
        val dir = fileDir(ctx)
        val key = if (shared) hash!! else safeKey(itemId)
        val safeName = ReceivedNaming.sanitize(displayName ?: itemId)
        val dst = File(dir, "$key-$safeName")
        if (shared && !dst.exists()) cachedContent(ctx, hash!!)?.renameTo(dst)
        if (dst.exists()) {
            val cachedCheck = DownloadIntegrity.verifyFile(dst, expectedSize, expectedSha256)
            if (cachedCheck is DownloadIntegrity.VerifyResult.Ok && (expectedSize > 0L || dst.length() > 0L)) {
                dst.setLastModified(System.currentTimeMillis())
                return ShelfFileResult.Ready(dst)
            }
            dst.delete()
        }

        val part = File(dir, "$key.part")
        val etagFile = File(dir, "$key.part.etag")
        val normExpectedSha = Outbox.normalizeSha256(expectedSha256)
        val storedEtag = try { etagFile.takeIf { it.isFile }?.readText()?.trim()?.takeIf { it.isNotEmpty() } } catch (_: IOException) { null }
        var offset = if (part.exists()) part.length() else 0L
        val staleEtag = offset > 0L && storedEtag != null && normExpectedSha != null && !Outbox.etagsMatch(storedEtag, normExpectedSha)
        if ((expectedSize > 0L && offset > expectedSize) || staleEtag) {
            part.delete()
            etagFile.delete()
            offset = 0L
        }

        // Check StatFs free space with 128 MiB reserve before downloading; evict cache first if tight.
        val needed = (expectedSize - offset).coerceAtLeast(0L)
        if (needed > 0L && !DownloadIntegrity.hasEnoughSpace(availableBytes(dir), needed)) {
            pruneDir(dir, maxBytes = 0L, keep = part)
            pruneDir(thumbDir(ctx), maxBytes = THUMB_MAX_BYTES / 2)
            if (!DownloadIntegrity.hasEnoughSpace(availableBytes(dir), needed)) {
                part.delete()
                etagFile.delete()
                return ShelfFileResult.Failed(PHONE_IS_FULL)
            }
        }

        fun download(lanClient: LanClient, start: Long, ifRange: String?): ShelfFileFetch = try {
            val sink = { append: Boolean -> FileOutputStream(part, append) }
            if (shared) lanClient.fetchLibraryBlob(itemId, hash!!, start, sink, shouldStop)
            else lanClient.fetchShelfFile(
                id = itemId,
                offset = start,
                sink = sink,
                shouldStop = shouldStop,
                ifRange = ifRange,
                onEtag = { tag -> try { etagFile.writeText(tag) } catch (_: IOException) {} },
            )
        } catch (e: LanRevoked) {
            throw e
        } catch (e: IOException) {
            if (!shouldStop()) {
                try { lanClient.helloInfo() } catch (revoked: LanRevoked) { throw revoked } catch (_: IOException) {}
            }
            throw e
        }

        /** Continues what another computer may have begun, as the content is the same. */
        fun from(lan: LanClient): ShelfFileFetch {
            offset = if (part.exists()) part.length() else 0L
            val ifRange = if (offset > 0L) Outbox.formatIfRangeEtag(storedEtag ?: normExpectedSha) else null
            val first = download(lan, offset, ifRange)
            if (first != ShelfFileFetch.RangeRejected) return first
            part.delete()
            etagFile.delete()
            return download(lan, 0L, null)
        }

        var res: ShelfFileFetch? = null
        val cloud = if (shared) CloudBackup.signedIn(ctx)?.takeIf { it.has(hash!!) } else null
        /** False when no other computer has to be asked. */
        fun ask(lan: LanClient): Boolean {
            val got = try { from(lan) } catch (e: LanRevoked) { throw e } catch (_: UploadInterrupted) { return false } catch (_: IOException) { null }
            // One that lacks the file says so; another may have it.
            if (got != null && (res == null || got is ShelfFileFetch.Done)) res = got
            return got !is ShelfFileFetch.Done
        }
        try {
            if (shared) {
                // Looking for computers that are not connected takes longer than the cloud.
                if (cloud != null && DeviceLinks.connected(ctx).all(::ask) && !shouldStop()) try {
                    cloud.fetch(hash!!, expectedSize, part, shouldStop)
                    res = ShelfFileFetch.Done(part.length(), hash)
                } catch (e: IOException) {
                    Log.d("SlipstreamCloud", "not loaded: ${e.javaClass.simpleName}")
                }
                if (res !is ShelfFileFetch.Done && !shouldStop()) DeviceLinks.eachReachable(ctx, shouldStop, use = ::ask)
            } else {
                res = LanSession.obtain(ctx)?.let(::from)
            }
        } catch (e: LanRevoked) {
            RevocationHandler.handleRevoked(ctx, e)
            return ShelfFileResult.Failed(if (shared) "This phone is no longer one of your devices" else "This phone is no longer connected to your computer")
        } catch (_: IOException) {
            res = null
        }
        return when (val got = res) {
            null -> ShelfFileResult.Failed(
                if (!shared) "Couldn't reach your computer. Check that it's on and on the same Wi-Fi."
                else if (cloud != null) "Couldn't download this file. Check your internet connection."
                else if (YourDevices.current(ctx)?.computers.isNullOrEmpty()) "This file isn't in your Google Drive yet"
                else "None of your computers could send this file right now",
            )
            is ShelfFileFetch.Done -> {
                val resSha = Outbox.normalizeSha256(got.sha256)
                if (normExpectedSha != null && resSha != null && normExpectedSha != resSha) {
                    part.delete()
                    etagFile.delete()
                    return ShelfFileResult.Failed(INCOMPLETE)
                }
                val effectiveSha = normExpectedSha ?: resSha
                when (val check = DownloadIntegrity.verifyFile(part, expectedSize, effectiveSha)) {
                    DownloadIntegrity.VerifyResult.Ok -> {
                        etagFile.delete()
                        if (!part.renameTo(dst)) {
                            part.copyTo(dst, overwrite = true)
                            part.delete()
                        }
                        pruneDir(dir, FILE_MAX_BYTES, keep = dst)
                        ShelfFileResult.Ready(dst)
                    }
                    is DownloadIntegrity.VerifyResult.SizeMismatch -> {
                        part.delete()
                        etagFile.delete()
                        ShelfFileResult.Failed(INCOMPLETE)
                    }
                    is DownloadIntegrity.VerifyResult.HashMismatch -> {
                        part.delete()
                        etagFile.delete()
                        ShelfFileResult.Failed(INCOMPLETE)
                    }
                }
            }
            ShelfFileFetch.Gone -> {
                if (!shared) {
                    part.delete()
                    etagFile.delete()
                }
                ShelfFileResult.Failed(if (shared) "None of your computers here has this file" else "This file is no longer on your computer")
            }
            ShelfFileFetch.RangeRejected -> {
                part.delete()
                etagFile.delete()
                ShelfFileResult.Failed(INCOMPLETE)
            }
        }
    }

    /** Whether opening the file needs no download. */
    fun isHere(ctx: Context, item: ShelfItem): Boolean = localFile(ctx, item) != null

    /** The file of an item when it is on this phone. This never downloads. */
    fun localFile(ctx: Context, item: ShelfItem): File? {
        SavedFiles.find(ctx, SavedFiles.key(item))?.let { return File(it.path) }
        val hash = Outbox.normalizeSha256(item.sha256)
        val library = ShelfDb(ctx).library
        if (hash == null || !library.active) {
            return File(fileDir(ctx), "${safeKey(item.id)}-${ReceivedNaming.sanitize(item.name ?: item.id)}").takeIf { it.length() > 0L }
        }
        return library.original(hash)?.let { File(it.path) }?.takeIf { it.isFile } ?: cachedContent(ctx, hash)
    }

    /** Downloads a file the user asked for, if needed, and keeps it on the phone in Downloads/Slipstream. */
    fun keepFile(ctx: Context, item: ShelfItem): KeptFile =
        oneAtATime(Outbox.normalizeSha256(item.sha256) ?: safeKey(item.id)) { keepAlone(ctx, item) }!!

    private fun keepAlone(ctx: Context, item: ShelfItem): KeptFile {
        val key = SavedFiles.key(item)
        SavedFiles.find(ctx, key)?.let { return KeptFile.Ready(it.uri, it.mime, saved = true) }
        val file = when (val result = fetchFullFileResult(ctx, item.id, item.name, item.size, item.sha256)) {
            is ShelfFileResult.Failed -> return KeptFile.Failed(result.message)
            is ShelfFileResult.Ready -> result.file
        }
        val saved = SavedFiles.save(ctx, key, file, item.name, item.mime)
        if (saved == null) {
            val uri = FileProvider.getUriForFile(ctx, "${ctx.packageName}.fileprovider", file)
            return KeptFile.Ready(uri, item.mime ?: "application/octet-stream", saved = false)
        }
        // The cache would drop a file this large next time anyway.
        if (file.length() > FILE_MAX_BYTES && file.parentFile == fileDir(ctx)) file.delete()
        return KeptFile.Ready(saved.uri, saved.mime, saved = true)
    }

    /** An original has a random name on disk; whoever opens or shares it sees the real one. */
    private fun named(ctx: Context, original: File, sha256: String, displayName: String?): File {
        val name = ReceivedNaming.sanitize(displayName ?: return original)
        val link = File(fileDir(ctx), "$sha256-$name")
        if (link.length() == original.length() && link.isFile) return link
        return try {
            original.copyTo(link, overwrite = true)
        } catch (_: IOException) {
            link.delete()
            original
        }
    }

    /** Convenience wrapper returning the cached [File] or null on failure. */
    fun fetchFullFile(
        ctx: Context,
        itemId: String,
        displayName: String?,
        expectedSize: Long,
        expectedSha256: String? = null,
        shouldStop: () -> Boolean = { false },
    ): File? = (fetchFullFileResult(ctx, itemId, displayName, expectedSize, expectedSha256, shouldStop) as? ShelfFileResult.Ready)?.file

    /** Fetches the full UTF-8 text of a truncated (>64 KiB) text/code item on demand. */
    fun fetchFullText(ctx: Context, itemId: String, expectedSize: Long, expectedSha256: String? = null): String? {
        val hash = Outbox.normalizeSha256(expectedSha256)
        val text = hash?.let { CloudBackup.signedIn(ctx)?.text(it) } ?: run {
            val f = fetchFullFile(ctx, itemId, TEXT_NAME, expectedSize, expectedSha256) ?: return null
            try {
                f.readText(Charsets.UTF_8)
            } catch (_: Exception) {
                return null
            }
        }
        if (hash != null) {
            val library = ShelfDb(ctx).library
            if (library.active) library.preview(hash, text)
        }
        return text
    }

    private fun availableBytes(dir: File): Long = try {
        StatFs(dir.path).availableBytes
    } catch (_: Exception) {
        val usable = dir.usableSpace
        if (usable > 0L) usable else Long.MAX_VALUE
    }

    fun clearPartials(ctx: Context) {
        deleteIncompleteFilesIn(thumbDir(ctx))
        deleteIncompleteFilesIn(fileDir(ctx))
        // Once files are shared, this holds the only copies of what was added on the phone.
        if (!ShelfDb(ctx).library.active) stageDir(ctx).deleteRecursively()
    }

    internal fun deleteIncompleteFilesIn(dir: File): Int {
        val files = dir.listFiles() ?: return 0
        var deleted = 0
        for (f in files) {
            if (f.isFile && (f.name.endsWith(".part") || f.name.endsWith(".part.etag") || f.name.endsWith(".tmp"))) {
                if (f.delete()) deleted++
            }
        }
        return deleted
    }

    fun clearAll(ctx: Context) {
        thumbDir(ctx).deleteRecursively()
        fileDir(ctx).deleteRecursively()
        stageDir(ctx).deleteRecursively()
        SavedFiles.forgetAll(ctx)
    }

    /**
     * Deletes cached thumbnail and full/partial files for a single item that has left the mirror
     * completely (never call when an item was only removed from one of several collections).
     */
    fun deleteItemFiles(ctx: Context, itemId: String) {
        deleteItemFilesIn(thumbDir(ctx), fileDir(ctx), itemId)
    }

    internal fun deleteItemFilesIn(thumbs: File, files: File, itemId: String): Int {
        val prefix = safeKey(itemId)
        var deleted = 0
        val thumb = File(thumbs, "$prefix.img")
        if (thumb.isFile && thumb.delete()) deleted++
        val thumbTmp = File(thumbs, "$prefix.img.tmp")
        if (thumbTmp.isFile && thumbTmp.delete()) deleted++
        for (f in files.listFiles().orEmpty()) {
            if (!f.isFile) continue
            if (f.name.startsWith("$prefix-") || f.name == "$prefix.part" || f.name == "$prefix.part.etag") {
                if (f.delete()) deleted++
            }
        }
        return deleted
    }

    /** All local files currently on this device (originals + cached files) by SHA-256. */
    fun localFilesForArchive(ctx: Context): Map<String, File> =
        contents(ctx) + ShelfDb(ctx).library.originals().associate { it.sha256 to File(it.path) }.filterValues(File::isFile)

    /** Writes a backup ZIP of All, every collection (including private ones), and local files to Downloads. */
    fun exportBackupCopyToDownloads(ctx: Context): Pair<String, LibraryArchive.Summary> {
        // What is in a locked collection does not go into the copy readable.
        ShelfDb(ctx).library.locked.settle(0)
        val stamp = java.text.SimpleDateFormat("yyyyMMdd-HHmmss", java.util.Locale.US).format(java.util.Date())
        val rawName = "slipstream-backup-$stamp.zip"
        val writer = DownloadsWriter(ctx)
        val uri = writer.createPending(rawName, "application/zip")
        try {
            val summary = writer.open(uri, append = false, offset = 0L).use { out ->
                LibraryArchive.export(ShelfDb(ctx), localFilesForArchive(ctx), out)
            }
            val finalName = writer.publish(uri) ?: rawName
            return finalName to summary
        } catch (e: Exception) {
            writer.delete(uri)
            throw e
        }
    }

    /** Restores a backup ZIP, replacing this device's library data while signed out or before syncing starts. */
    fun restoreBackupCopy(ctx: Context, input: java.io.InputStream): LibraryArchive.Summary {
        val db = ShelfDb(ctx)
        val deviceId = dev.cloudwind.core.GroupIdentity.id(dev.cloudwind.core.GroupIdentity.decode(YourDevices.publicKey()))
        // Validate and commit the restored database BEFORE removing old cached files/originals,
        // so selecting a non-backup or corrupt file never destroys existing local data.
        val summary = LibraryArchive.restore(db, ShelfFiles(ctx), deviceId, input, File(ctx.cacheDir, "restore_tmp"), keys = PhoneKeys(ctx))
        thumbDir(ctx).deleteRecursively()
        fileDir(ctx).deleteRecursively()
        File(ctx.filesDir, "cloud").deleteRecursively()
        val keep = db.library.originals().mapTo(HashSet()) { File(it.path).absolutePath }
        stageDir(ctx).listFiles()?.forEach { f ->
            if (f.absolutePath !in keep) f.deleteRecursively()
        }
        DataChangeBus.notifyShelfReset()
        return summary
    }

    internal fun pruneDir(dir: File, maxBytes: Long, keep: File? = null, nowMs: Long = System.currentTimeMillis()) {
        val all = dir.listFiles() ?: return
        // Clean up stale abandoned partial files (>24h old).
        for (f in all) {
            if (f.isFile && (f.name.endsWith(".part") || f.name.endsWith(".part.etag") || f.name.endsWith(".tmp")) &&
                (keep == null || f.absolutePath != keep.absolutePath) &&
                nowMs - f.lastModified() >= STALE_PART_MS
            ) {
                f.delete()
            }
        }
        val files = all.filter { it.isFile && !it.name.endsWith(".tmp") && !it.name.endsWith(".part") && !it.name.endsWith(".part.etag") }
        var total = files.sumOf { it.length() }
        if (total <= maxBytes) return
        val oldestFirst = files.sortedBy { it.lastModified() }
        for (f in oldestFirst) {
            if (total <= maxBytes) break
            if (keep != null && f.absolutePath == keep.absolutePath) continue
            val len = f.length()
            if (f.delete()) total -= len
        }
    }
}

/** Files and long texts of which this phone has the only copy. They are not a cache and never pruned. */
internal class ShelfFiles(private val ctx: Context) : LibraryFiles {
    override fun save(sha256: String, bytes: ByteArray): String {
        val file = File(ShelfCache.stageDir(ctx), "text-$sha256")
        if (file.length() != bytes.size.toLong()) {
            val tmp = File(file.parentFile, "${file.name}.${System.nanoTime()}.tmp")
            tmp.writeBytes(bytes)
            if (!tmp.renameTo(file)) throw IOException("Couldn't keep the text on this phone")
        }
        return file.absolutePath
    }

    override fun saveFile(sha256: String, source: File): String {
        val file = File(ShelfCache.stageDir(ctx), "file-$sha256")
        if (file.length() != source.length()) {
            val tmp = File(file.parentFile, "${file.name}.${System.nanoTime()}.tmp")
            source.inputStream().use { input -> tmp.outputStream().use { output -> input.copyTo(output, 64 * 1024) } }
            if (!tmp.renameTo(file)) {
                tmp.delete()
                throw IOException("Couldn't keep the file on this phone")
            }
        }
        return file.absolutePath
    }

    override fun inspect(path: String): StagedFile? = try {
        File(path).inputStream().use { Crypto.hash(it) }.let { (sha256, size) -> StagedFile(sha256, size) }
    } catch (_: IOException) {
        null
    }

    override fun delete(path: String) { File(path).delete() }

    override fun cached(sha256: String): File? = ShelfCache.cachedContent(ctx, sha256)

    override fun temporary(): File = File.createTempFile("work", null, File(ctx.cacheDir, "locked_work").apply { mkdirs() })

    override fun thumbnail(source: File, mime: String?, limit: Int): ByteArray? =
        if (mime?.startsWith("image/") == true || mime?.startsWith("video/") == true) ShelfCache.small(source, mime, limit) else null

    override fun forget(uid: String, sha256: String?) {
        for (key in listOfNotNull(uid, sha256)) ShelfCache.deleteItemFiles(ctx, key)
    }
}

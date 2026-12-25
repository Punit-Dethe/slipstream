package dev.cloudwind.app

import android.content.Context
import android.os.StatFs
import androidx.core.content.FileProvider
import dev.cloudwind.core.Explained
import dev.cloudwind.core.FILE_ELSEWHERE
import dev.cloudwind.core.KeyWrap
import dev.cloudwind.core.OpenedBoxes
import dev.cloudwind.core.OpenedItem
import dev.cloudwind.core.PHONE_IS_FULL
import dev.cloudwind.core.ShelfItem
import dev.cloudwind.core.ShelfSync
import dev.cloudwind.core.explain
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.IOException
import java.util.UUID
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.launch

/** Keeps the private keys of locked collections encrypted with a key that never leaves the Android Keystore. */
internal class PhoneKeys(ctx: Context) : KeyWrap {
    private val store by lazy { SecureStore(ctx) }
    override fun wrap(secret: ByteArray): String = store.encrypt(secret)
    override fun unwrap(wrapped: String): ByteArray? = store.decrypt(wrapped)
}

/** Encrypts and opens in the background what a lock or another device left to do (docs/LOCKED_COLLECTIONS.md). */
internal object LockedKeeper {
    private const val START_MS = 4_000L
    private const val SMALL_BYTES = 2L * 1024 * 1024
    private const val PAUSE_MS = 1_000L
    /** Loading what is missing is left to a device that has it, for a while. */
    private const val LOAD_AFTER_MS = 10 * 60_000L
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private var following: Job? = null

    /** Runs as long as the process, so that it also follows a sync in the background. */
    @Synchronized fun start(ctx: Context) {
        val app = ctx.applicationContext
        if (following != null) return
        following = scope.launch {
            OpenedFiles.wipe(app)
            File(app.cacheDir, "locked_work").deleteRecursively()
            delay(START_MS)
            work { ShelfDb(app).library.locked.checkKeys() }
            DataChangeBus.shelfVersion.collectLatest {
                delay(PAUSE_MS)
                while (true) {
                    val next = work { settle(app) }
                    val missing = work { load(app, LOAD_AFTER_MS, null) } == true
                    delay((next ?: if (missing) LOAD_AFTER_MS else break) + PAUSE_MS)
                }
            }
        }
    }

    /** What was changed here just now does not wait. */
    fun settleNow(ctx: Context, collection: String) {
        val app = ctx.applicationContext
        scope.launch {
            val locked = ShelfDb(app).library.locked
            work {
                synchronized(this@LockedKeeper) { locked.settleCollection(collection) }
                load(app, 0, locked.members(collection))
            }
            work { locked.tidy() }
        }
    }

    /** Loads the files that nobody else took care of. True when some are still missing. */
    private fun load(ctx: Context, waitMs: Long, only: Set<String>?): Boolean {
        val locked = ShelfDb(ctx).library.locked
        for ((id, file) in locked.waitingFor(waitMs, only)) {
            if (only == null && file.size > SMALL_BYTES && !CloudBackup.unmetered(ctx)) continue
            // The others are most likely not here either.
            if (ShelfCache.fetchFullFileResult(ctx, id, null, file.size, file.sha256) is ShelfFileResult.Failed) return true
            synchronized(this) { locked.settle(0, setOf(id)) }
        }
        return only == null && locked.waitingFor(0).isNotEmpty()
    }

    @Synchronized private fun settle(ctx: Context): Long? = ShelfDb(ctx).library.locked.run { settle().also { tidy() } }

    /** It is tried again with the next change and after the next start. */
    private inline fun <T> work(block: () -> T): T? = try {
        block()
    } catch (_: IOException) {
        null
    } catch (_: android.database.sqlite.SQLiteException) {
        null
    }
}

/**
 * Files that were decrypted to be opened in another app or shared. They are wiped when the collections lock and when
 * the app starts. One that another app is just reading stays until the user comes back, or for a few minutes.
 */
internal object OpenedFiles {
    private const val IN_USE_MS = 10 * 60_000L
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private var inUse = false
    private var later: Job? = null

    private fun dir(ctx: Context) = File(ctx.applicationContext.cacheDir, "opened_files")

    fun create(ctx: Context, name: String): File =
        File(dir(ctx), UUID.randomUUID().toString()).apply { mkdirs() }.resolve(ReceivedNaming.sanitize(name.ifBlank { "file" }))

    @Synchronized fun handedOver() { inUse = true }

    @Synchronized fun left(ctx: Context) {
        later?.cancel()
        later = scope.launch {
            if (synchronized(this@OpenedFiles) { inUse }) delay(IN_USE_MS)
            wipe(ctx)
        }
    }

    @Synchronized fun returned(ctx: Context) {
        later?.cancel()
        later = if (inUse) scope.launch { wipe(ctx) } else null
        inUse = false
    }

    fun wipe(ctx: Context) { dir(ctx).deleteRecursively() }
}

/** Reads what is encrypted. Whoever calls this has asked for the unlock. */
internal object LockedContent {
    /** Pictures that are shown larger than their small version. */
    private const val PICTURE_MAX_BYTES = 12L * 1024 * 1024

    private fun locked(ctx: Context) = ShelfDb(ctx).library.locked

    /** Loads the encrypted file of an item, if it is not here. */
    private fun bring(ctx: Context, id: String) {
        val sealed = locked(ctx).sealedFile(id) ?: return
        val result = ShelfCache.fetchFullFileResult(ctx, id, null, sealed.size, sealed.sha256)
        if (result is ShelfFileResult.Failed) throw Explained(result.message)
    }

    private inline fun <T> bringing(ctx: Context, id: String, read: () -> T): T = try {
        read()
    } catch (e: Explained) {
        if (e.message != FILE_ELSEWHERE) throw e
        bring(ctx, id)
        read()
    }

    /** Null when the item is not encrypted. */
    fun read(ctx: Context, id: String): OpenedItem? = bringing(ctx, id) { locked(ctx).read(id) }

    /** The card and the sheet of an item with its content in it. */
    fun shown(item: ShelfItem, opened: OpenedItem): ShelfItem {
        val text = opened.text
        val isFile = text == null
        return item.copy(
            kind = opened.kind, text = text,
            url = text?.trim()?.takeIf { opened.kind == ShelfSync.KIND_LINK },
            color = text?.trim()?.takeIf { opened.kind == ShelfSync.KIND_COLOR },
            name = opened.name, mime = opened.mime, size = if (isFile) opened.size else text!!.toByteArray().size.toLong(),
            has_file = isFile, has_thumb = opened.kind == ShelfSync.KIND_IMAGE || opened.mime?.startsWith("video/") == true,
            has_rich = opened.html != null, rich_html = opened.html, sha256 = null, secret = null, locked = true,
        )
    }

    /** A readable copy of the file for other apps, never in Downloads. */
    fun file(ctx: Context, item: ShelfItem): KeptFile = try {
        val opened = locked(ctx).read(item.id)
        if (opened == null) {
            // Hidden already, but not encrypted yet.
            when (val plain = ShelfCache.fetchFullFileResult(ctx, item.id, item.name, item.size, item.sha256)) {
                is ShelfFileResult.Failed -> KeptFile.Failed(plain.message)
                is ShelfFileResult.Ready -> ready(ctx, plain.file, item.mime)
            }
        } else {
            val space = StatFs(ctx.cacheDir.path).availableBytes
            if (!DownloadIntegrity.hasEnoughSpace(space, opened.size)) throw Explained(PHONE_IS_FULL)
            ready(ctx, decrypt(ctx, item.id, opened.name.orEmpty()), opened.mime)
        }
    } catch (e: IOException) {
        KeptFile.Failed(explain(e, "Couldn't open this file. Try again."))
    }

    internal fun decrypt(ctx: Context, id: String, name: String): File {
        val file = OpenedFiles.create(ctx, name)
        try {
            bringing(ctx, id) { file.outputStream().use { locked(ctx).readFile(id, it) } }
            return file
        } catch (e: IOException) {
            file.parentFile?.deleteRecursively()
            throw e
        }
    }

    private fun ready(ctx: Context, file: File, mime: String?) = KeptFile.Ready(
        FileProvider.getUriForFile(ctx, "${ctx.packageName}.fileprovider", file), mime ?: "application/octet-stream", saved = false,
    )

    /** The user wants the file in Downloads, where it is readable for everybody. */
    fun save(ctx: Context, item: ShelfItem): KeptFile = try {
        val opened = locked(ctx).read(item.id)
        if (opened == null) ShelfCache.keepFile(ctx, item) else {
            val file = decrypt(ctx, item.id, opened.name.orEmpty())
            try {
                SavedFiles.save(ctx, SavedFiles.key(item), file, opened.name, opened.mime)?.let { KeptFile.Ready(it.uri, it.mime, saved = true) }
                    ?: KeptFile.Failed("Couldn't save the file to Downloads. Check the free space on this phone.")
            } finally {
                file.parentFile?.deleteRecursively()
            }
        }
    } catch (e: IOException) {
        KeptFile.Failed(explain(e, "Couldn't open this file. Try again."))
    }

    /** For a picture on screen. It is never written anywhere. */
    fun picture(ctx: Context, item: ShelfItem, boxes: OpenedBoxes?, large: Boolean): ByteArray? = try {
        val sealed = locked(ctx).sealedFile(item.id)
        if (large && sealed != null && item.mime?.startsWith("video/") != true && item.size in 1..PICTURE_MAX_BYTES) {
            val out = ByteArrayOutputStream(item.size.toInt())
            bringing(ctx, item.id) { out.reset(); locked(ctx).readFile(item.id, out) }
            out.toByteArray()
        } else locked(ctx).thumbnail(item.id, boxes)
    } catch (_: IOException) {
        null
    }

    /** The file of an item has to be here before it can be encrypted or made readable again. */
    fun bringPlain(ctx: Context, item: ShelfItem) {
        if (item.locked || item.secret != null) return bring(ctx, item.id)
        if (!item.has_file) return
        val result = ShelfCache.fetchFullFileResult(ctx, item.id, item.name, item.size, item.sha256)
        if (result is ShelfFileResult.Failed) throw Explained(result.message)
    }
}

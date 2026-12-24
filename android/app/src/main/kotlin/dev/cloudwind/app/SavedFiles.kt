package dev.cloudwind.app

import android.content.Context
import android.net.Uri
import dev.cloudwind.core.Outbox
import dev.cloudwind.core.ShelfItem
import java.io.File

/** A shelf file in the phone's Downloads/Slipstream folder. */
data class SavedFile(val uri: Uri, val path: String, val mime: String)

/**
 * Files the user opened, saved or shared. Unlike [ShelfCache] nothing clears them: they are the user's own files in
 * Downloads/Slipstream and stay until the user deletes them there, also when the item leaves the shelf.
 */
object SavedFiles {
    private const val FOLDER = "Slipstream"
    private val lock = Any()

    private fun prefs(ctx: Context) = ctx.applicationContext.getSharedPreferences("saved_files", Context.MODE_PRIVATE)

    /** Shared files are known by content. A clip of one paired PC may have no checksum. */
    fun key(item: ShelfItem): String = Outbox.normalizeSha256(item.sha256) ?: "item:${item.id}"

    fun find(ctx: Context, key: String): SavedFile? = synchronized(lock) {
        val parts = prefs(ctx).getString(key, null)?.split('\n')?.takeIf { it.size == 3 } ?: return null
        val saved = SavedFile(Uri.parse(parts[0]), parts[1], parts[2])
        if (File(saved.path).isFile) return saved
        // Renamed or moved in a file manager, or deleted.
        val path = try {
            DownloadsWriter(ctx).path(saved.uri)
        } catch (_: Exception) {
            return null // Storage is not available right now.
        }
        if (path != null && File(path).isFile) return saved.copy(path = path).also { write(ctx, key, it) }
        prefs(ctx).edit().remove(key).apply()
        null
    }

    /** The keys of all files that are still in the folder. */
    fun present(ctx: Context): Set<String> = prefs(ctx).all.keys.filterTo(HashSet()) { find(ctx, it) != null }

    /** Copies [source] into the folder, unless the file is there already. Null when it could not be saved. */
    fun save(ctx: Context, key: String, source: File, name: String?, mime: String?): SavedFile? = synchronized(lock) {
        find(ctx, key)?.let { return it }
        val writer = DownloadsWriter(ctx, FOLDER)
        if (writer.freeBytes() < source.length()) return null
        val (safeName, type) = ReceivedNaming.resolve(name ?: source.name, mime)
        try {
            val uri = writer.createPending(safeName, type)
            try {
                writer.open(uri, append = false, offset = 0L).use { out -> source.inputStream().use { it.copyTo(out, 64 * 1024) } }
                writer.publish(uri)
                SavedFile(uri, writer.path(uri) ?: throw java.io.IOException("Couldn't find the saved file"), type).also { write(ctx, key, it) }
            } catch (e: Exception) {
                writer.delete(uri)
                null
            }
        } catch (_: Exception) {
            null
        }
    }

    private fun write(ctx: Context, key: String, file: SavedFile) {
        prefs(ctx).edit().putString(key, "${file.uri}\n${file.path}\n${file.mime}").apply()
    }

    /** Forgets which files were saved. The files themselves stay in Downloads. */
    fun forgetAll(ctx: Context) = synchronized(lock) { prefs(ctx).edit().clear().apply() }
}

package dev.cloudwind.app

import android.app.Application
import android.content.ContentProvider
import android.content.ContentUris
import android.content.ContentValues
import android.content.Context
import android.database.MatrixCursor
import android.net.Uri
import android.os.Environment
import android.os.ParcelFileDescriptor
import android.provider.MediaStore.MediaColumns
import java.io.File
import java.util.Collections
import java.util.concurrent.CountDownLatch
import kotlin.concurrent.thread
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config
import org.robolectric.shadows.ShadowStatFs

/** Files that were opened once stay on the phone, whatever happens to the cache. */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [30], application = Application::class, manifest = Config.NONE)
class SavedFilesTest {
    private val ctx: Context get() = RuntimeEnvironment.getApplication()

    @Before fun fresh() {
        Robolectric.buildContentProvider(Downloads::class.java).create("media")
        ShadowStatFs.registerStats(Environment.getExternalStorageDirectory(), 1_000_000, 900_000, 900_000)
        SavedFiles.forgetAll(ctx)
    }

    private fun cached(text: String) = File(ctx.cacheDir, "cached").apply { writeText(text) }

    @Test fun openingAFileThatIsAlreadyLoadingWaitsForIt() {
        val loading = CountDownLatch(1)
        val finish = CountDownLatch(1)
        val order = Collections.synchronizedList(mutableListOf<String>())
        val first = thread { ShelfCache.oneAtATime("a") { loading.countDown(); finish.await(); order += "preview" } }
        loading.await()
        assertNull(ShelfCache.oneAtATime("a", { true }) { "both" })
        assertEquals("other", ShelfCache.oneAtATime("b") { "other" })
        val second = thread { ShelfCache.oneAtATime("a") { ShelfCache.oneAtATime("a") { order += "opened" } } }
        finish.countDown()
        first.join(5_000); second.join(5_000)
        assertEquals(listOf("preview", "opened"), order)
    }

    @Test fun anOpenedFileOutlivesTheCacheAndIsSavedOnce() {
        val source = cached("plan")
        val saved = SavedFiles.save(ctx, "a", source, "plan.pdf", null)!!
        assertEquals("plan.pdf", File(saved.path).name)
        assertEquals("Slipstream", File(saved.path).parentFile!!.name)
        assertEquals("application/pdf", saved.mime)
        assertEquals(saved, SavedFiles.save(ctx, "a", source, "plan.pdf", null))
        source.delete()
        assertEquals("plan", File(SavedFiles.find(ctx, "a")!!.path).readText())
        assertEquals(setOf("a"), SavedFiles.present(ctx))
    }

    @Test fun aRenamedFileIsFoundAndADeletedOneIsNot() {
        val saved = SavedFiles.save(ctx, "a", cached("plan"), "plan.pdf", null)!!
        val renamed = File(File(saved.path).parentFile, "other.pdf")
        ctx.contentResolver.update(saved.uri, ContentValues().apply { put(MediaColumns.DATA, renamed.path) }, null, null)
        File(saved.path).renameTo(renamed)
        assertEquals(renamed.path, SavedFiles.find(ctx, "a")!!.path)
        ctx.contentResolver.delete(saved.uri, null, null)
        assertNull(SavedFiles.find(ctx, "a"))
        assertNotNull(SavedFiles.save(ctx, "a", cached("plan"), "plan.pdf", null))
    }

    @Test fun aFullPhoneSavesNothing() {
        ShadowStatFs.registerStats(Environment.getExternalStorageDirectory(), 1_000_000, 0, 0)
        assertNull(SavedFiles.save(ctx, "a", cached("plan"), "plan.pdf", null))
        assertEquals(emptySet<String>(), SavedFiles.present(ctx))
    }

    /** Stands in for the phone's list of downloads. */
    class Downloads : ContentProvider() {
        private val rows = HashMap<Long, String>()
        private var last = 0L
        override fun onCreate() = true
        override fun getType(uri: Uri): String? = null
        override fun insert(uri: Uri, values: ContentValues?): Uri {
            val file = File(context!!.filesDir, values!!.getAsString(MediaColumns.RELATIVE_PATH) + values.getAsString(MediaColumns.DISPLAY_NAME))
            file.parentFile!!.mkdirs()
            rows[++last] = file.path
            return ContentUris.withAppendedId(uri, last)
        }
        override fun query(uri: Uri, columns: Array<String>?, where: String?, args: Array<String>?, order: String?) = MatrixCursor(columns!!).apply {
            val path = uri.lastPathSegment!!.toLongOrNull()?.let(rows::get) ?: return@apply
            addRow(columns.map { if (it == MediaColumns.DATA) path else File(path).name })
        }
        override fun update(uri: Uri, values: ContentValues?, where: String?, args: Array<String>?): Int {
            values!!.getAsString(MediaColumns.DATA)?.let { rows[ContentUris.parseId(uri)] = it }
            return 1
        }
        override fun delete(uri: Uri, where: String?, args: Array<String>?): Int {
            rows.remove(ContentUris.parseId(uri))?.let { File(it).delete() }
            return 1
        }
        override fun openFile(uri: Uri, mode: String): ParcelFileDescriptor =
            ParcelFileDescriptor.open(File(rows.getValue(ContentUris.parseId(uri))), ParcelFileDescriptor.parseMode(mode))
    }
}

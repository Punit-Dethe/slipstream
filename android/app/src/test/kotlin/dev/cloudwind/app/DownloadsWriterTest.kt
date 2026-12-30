package dev.cloudwind.app

import android.app.Application
import android.content.ContentProvider
import android.content.ContentValues
import android.net.Uri
import java.io.IOException
import org.junit.Assert.assertThrows
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config
import org.robolectric.shadows.ShadowContentResolver

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [30], application = Application::class, manifest = Config.NONE)
class DownloadsWriterTest {
    @Test fun a_missing_download_row_cannot_be_published() {
        ShadowContentResolver.registerProviderInternal("media", object : ContentProvider() {
            override fun onCreate() = true
            override fun update(uri: Uri, values: ContentValues?, selection: String?, selectionArgs: Array<out String>?) = 0
            override fun query(uri: Uri, projection: Array<out String>?, selection: String?,
                               selectionArgs: Array<out String>?, sortOrder: String?) = null
            override fun insert(uri: Uri, values: ContentValues?) = null
            override fun delete(uri: Uri, selection: String?, selectionArgs: Array<out String>?) = 0
            override fun getType(uri: Uri) = null
        })
        val writer = DownloadsWriter(RuntimeEnvironment.getApplication())
        val gone = Uri.parse("content://media/external_primary/downloads/37")

        assertThrows(IOException::class.java) { writer.publish(gone) }
    }
}

package dev.cloudwind.app

import android.app.NotificationManager
import android.content.Context
import androidx.work.WorkManager
import java.io.File

/** Removes private data created by retired features (phone backup and always-on Instant receive). */
internal object RetiredBackup {
    fun cleanUp(context: Context) {
        val settings = context.getSharedPreferences("cloudwind_settings", Context.MODE_PRIVATE)
        if (!settings.getBoolean("retired_backup_cleaned", false)) {
            val work = WorkManager.getInstance(context)
            for (name in listOf("periodic", "on-change", "now", "continue", "settle")) {
                work.cancelUniqueWork("cloudwind-$name")
            }
            // Backup folder selection was the only feature taking persistable URI grants.
            val resolver = context.contentResolver
            for (grant in resolver.persistedUriPermissions) {
                if (grant.isReadPermission) runCatching {
                    resolver.releasePersistableUriPermission(grant.uri, android.content.Intent.FLAG_GRANT_READ_URI_PERMISSION)
                }
            }
            context.deleteDatabase("photos.db")
            File(context.filesDir, "thumbs").deleteRecursively()
            File(context.filesDir, "staging").deleteRecursively()
            context.getSystemService(NotificationManager::class.java).deleteNotificationChannel("backup")
            SecureStore(context).migrateLegacyLanToken()

            val edit = settings.edit()
            for (key in settings.all.keys) {
                if (key in backupKeys || key.startsWith("scan_gen_") || key.startsWith("scan_ver_")) edit.remove(key)
            }
            edit.putBoolean("retired_backup_cleaned", true).apply()
        }
        if (!settings.getBoolean("retired_background_cleaned", false)) {
            // Stop the retired 15-minute idle outbox check and remove legacy always-on service channels/prefs.
            WorkManager.getInstance(context).cancelUniqueWork("cloudwind-outbox-periodic")
            val nm = context.getSystemService(NotificationManager::class.java)
            nm.deleteNotificationChannel("instant_receive")
            nm.deleteNotificationChannel("slipstream_wake")
            settings.edit()
                .remove("instant_receive")
                .putBoolean("retired_background_cleaned", true)
                .apply()
        }
    }

    private val backupKeys = setOf(
        "direct_enabled", "wifi_only", "battery_gate", "battery_min", "big_mb", "new_photo_delay_secs",
        "home_only_folders", "cloud_folders", "last_direct", "last_cloud", "waiting", "waiting_count",
        "all_folders", "explicit_folders", "selected_folders", "saf_folders",
        "selected_file_folders", "saf_file_folders", "pc_folders", "since", "last_error",
        "inbox_full", "max_object", "notice", "paired_at", "last_run",
    )
}

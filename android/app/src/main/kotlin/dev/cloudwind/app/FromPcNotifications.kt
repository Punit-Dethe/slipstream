package dev.cloudwind.app

import android.app.DownloadManager
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.PersistableBundle
import android.widget.Toast
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import dev.cloudwind.core.Outbox
import dev.cloudwind.core.OutboxItem

/** Intents for acting on something that came from the PC; shared by the notification and the in-app list. */
object FromPcIntents {
    /** Open a Downloads file in whatever handles its type; the Downloads screen if nothing does. */
    fun view(ctx: Context, uri: String, mime: String?): Intent {
        val direct = Intent(Intent.ACTION_VIEW)
            .setDataAndType(Uri.parse(uri), mime ?: "application/octet-stream")
            .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
        if (direct.resolveActivity(ctx.packageManager) != null) return direct
        return Intent(DownloadManager.ACTION_VIEW_DOWNLOADS).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
    }

    fun openLink(url: String): Intent =
        Intent(Intent.ACTION_VIEW, Uri.parse(url.trim())).addCategory(Intent.CATEGORY_BROWSABLE).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)

    /** Android 13+ shows its own "copied" confirmation; older versions get a short toast. */
    fun copy(ctx: Context, text: String) = copy(ctx, ClipData.newPlainText("From your computer", text))

    /** For encrypted items: the keyboard and the system do not show what was copied. */
    fun copySecret(ctx: Context, text: String) = copy(ctx, secretClip(text))

    internal fun secretClip(text: String): ClipData = ClipData.newPlainText("Slipstream", text).apply {
        // The name of ClipDescription.EXTRA_IS_SENSITIVE, which older versions of Android know as well.
        description.extras = PersistableBundle().apply { putBoolean("android.content.extra.IS_SENSITIVE", true) }
    }

    private fun copy(ctx: Context, clip: ClipData) {
        ctx.getSystemService(ClipboardManager::class.java).setPrimaryClip(clip)
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) Toast.makeText(ctx, "Copied", Toast.LENGTH_SHORT).show()
    }
}

/**
 * Heads-up notifications for things arriving from the PC. Text → Copy; link → Open + Copy; file → View.
 * Tapping the body does the first action. Several at once are grouped under a summary.
 */
object FromPcNotifications {
    const val CHANNEL = "from_pc"
    private const val GROUP = "dev.cloudwind.FROM_PC"
    private const val SUMMARY_ID = 999
    private const val FAILURE_ID = 998
    private const val PENDING_WAKE_ID = 997
    const val ACTION_COPY = "dev.cloudwind.app.FROM_PC_COPY"
    const val ACTION_DOWNLOAD = "dev.cloudwind.app.FROM_PC_DOWNLOAD"
    const val EXTRA_TEXT = "text"
    const val EXTRA_OUTBOX_ID = "outbox_id"
    const val EXTRA_NOTIFICATION = "notification"

    /** Notifications are allowed for the app and the "From your PC" channel isn't switched off. */
    fun enabled(ctx: Context): Boolean {
        val nmc = NotificationManagerCompat.from(ctx)
        if (!nmc.areNotificationsEnabled()) return false
        val ch = ctx.getSystemService(NotificationManager::class.java).getNotificationChannel(CHANNEL) ?: return true
        return ch.importance != NotificationManager.IMPORTANCE_NONE
    }

    private fun copyIntent(ctx: Context, text: String, notifId: Int): PendingIntent = PendingIntent.getBroadcast(
        ctx, notifId * 4 + 1,
        Intent(ctx, FromPcActionReceiver::class.java).setAction(ACTION_COPY).putExtra(EXTRA_TEXT, text).putExtra(EXTRA_NOTIFICATION, notifId),
        PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
    )

    private fun activityIntent(ctx: Context, intent: Intent, notifId: Int, slot: Int): PendingIntent =
        PendingIntent.getActivity(ctx, notifId * 4 + slot, intent, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)

    fun show(ctx: Context, e: ReceivedEntry, alert: Boolean, from: String? = null) {
        try {
            Notifications.ensureChannel(ctx)
            val id = OutboxActions.notificationId(e.id)
            val b = NotificationCompat.Builder(ctx, CHANNEL)
                .setSmallIcon(R.drawable.ic_stat)
                .setPriority(NotificationCompat.PRIORITY_HIGH) // heads-up on Android < 8 style builders; the channel decides on 8+
                .setCategory(NotificationCompat.CATEGORY_MESSAGE)
                .setAutoCancel(true)
                .setGroup(GROUP)
                .setSilent(!alert) // a batch drops down once, not once per item
                .setWhen(e.at * 1000)
                .setShowWhen(true)
            val actions = e.actions
            when (e.kind) {
                Outbox.FILE -> {
                    b.setContentTitle("Saved to Downloads").setContentText(e.title)
                    val view = activityIntent(ctx, FromPcIntents.view(ctx, e.uri.orEmpty(), e.mime), id, 2)
                    b.setContentIntent(view).addAction(0, FromPcAction.VIEW.label, view)
                }
                else -> {
                    val pcLabel = from ?: Settings(ctx).pcName ?: "your computer"
                    val text = e.text.orEmpty()
                    val shown = if (text.length > 2000) text.take(2000) + "…" else text
                    b.setContentTitle(if (e.kind == Outbox.LINK) "Link from $pcLabel" else "Text from $pcLabel")
                        .setContentText(e.title)
                        .setStyle(NotificationCompat.BigTextStyle().bigText(shown))
                    val copy = copyIntent(ctx, text, id)
                    if (FromPcAction.OPEN in actions) {
                        val open = activityIntent(ctx, FromPcIntents.openLink(text), id, 3)
                        b.setContentIntent(open).addAction(0, FromPcAction.OPEN.label, open)
                    } else {
                        b.setContentIntent(copy)
                    }
                    b.addAction(0, FromPcAction.COPY.label, copy)
                }
            }
            NotificationManagerCompat.from(ctx).notify(id, b.build())
            // Clear any earlier "pending on Wi-Fi" wake notice now that an item arrived.
            try { ctx.getSystemService(NotificationManager::class.java).cancel(PENDING_WAKE_ID) } catch (_: Exception) {}
        } catch (_: SecurityException) {
            // POST_NOTIFICATIONS not granted: the item is still saved and listed in the app.
        }
    }

    /** Group summary while two or more are showing; removed when one or none is left. */
    fun updateSummary(ctx: Context) {
        try {
            val nm = ctx.getSystemService(NotificationManager::class.java)
            val n = nm.activeNotifications.count { it.notification.group == GROUP && it.id != SUMMARY_ID }
            if (n < 2) { nm.cancel(SUMMARY_ID); return }
            val pcLabel = Settings(ctx).pcName ?: "your computer"
            val s = NotificationCompat.Builder(ctx, CHANNEL)
                .setSmallIcon(R.drawable.ic_stat)
                .setContentTitle("From $pcLabel")
                .setContentText("$n items")
                .setGroup(GROUP)
                .setGroupSummary(true)
                .setGroupAlertBehavior(NotificationCompat.GROUP_ALERT_CHILDREN)
                .setAutoCancel(true)
                .build()
            NotificationManagerCompat.from(ctx).notify(SUMMARY_ID, s)
        } catch (_: SecurityException) {
        }
    }

    private fun downloadIntent(ctx: Context, outboxId: String, notifId: Int): PendingIntent = PendingIntent.getBroadcast(
        ctx, notifId * 4 + 3,
        Intent(ctx, FromPcActionReceiver::class.java)
            .setAction(ACTION_DOWNLOAD)
            .putExtra(EXTRA_OUTBOX_ID, outboxId)
            .putExtra(EXTRA_NOTIFICATION, notifId),
        PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
    )

    /**
     * Prompt shown for PC -> phone outbox files larger than 100 MB instead of auto-downloading.
     * Returns false when it couldn't be shown (notifications off), so the caller asks again next time.
     */
    fun showLargeFilePrompt(ctx: Context, item: OutboxItem, from: String? = null): Boolean {
        if (!enabled(ctx)) return false
        return try {
            Notifications.ensureChannel(ctx)
            val id = OutboxActions.notificationId(item.id)
            val pcLabel = from ?: Settings(ctx).pcName ?: "your computer"
            val name = ReceivedNaming.sanitize(item.name)
            val download = downloadIntent(ctx, item.id, id)
            val n = NotificationCompat.Builder(ctx, CHANNEL)
                .setSmallIcon(R.drawable.ic_stat)
                .setPriority(NotificationCompat.PRIORITY_HIGH)
                .setCategory(NotificationCompat.CATEGORY_MESSAGE)
                .setContentTitle("Large file from $pcLabel")
                .setContentText("$name (${formatBytes(item.size)})")
                .setAutoCancel(true)
                .setGroup(GROUP)
                .setContentIntent(download)
                .addAction(0, "Download", download)
                .build()
            NotificationManagerCompat.from(ctx).notify(id, n)
            true
        } catch (_: SecurityException) {
            false // POST_NOTIFICATIONS not granted.
        }
    }

    /** Shown once per item after repeated failures to save it (or immediately on integrity failure). */
    fun showFailure(ctx: Context, noSpace: Boolean, integrityError: Boolean = false, from: String? = null) {
        try {
            Notifications.ensureChannel(ctx)
            val pcLabel = from ?: Settings(ctx).pcName ?: "your computer"
            val body = when {
                noSpace -> "This phone is low on space. Free some up and Slipstream will try again."
                integrityError -> "It didn't arrive complete. Slipstream will try again."
                else -> "Open Slipstream on the same Wi-Fi as your computer to try again."
            }
            val n = NotificationCompat.Builder(ctx, CHANNEL)
                .setSmallIcon(R.drawable.ic_stat)
                .setContentTitle("Couldn't save something from $pcLabel")
                .setContentText(body)
                .setAutoCancel(true)
                .setSilent(true)
                .build()
            NotificationManagerCompat.from(ctx).notify(FAILURE_ID, n)
        } catch (_: SecurityException) {
        }
    }

    /**
     * Quiet notice shown when a high-priority FCM wake arrived while the phone was off home Wi-Fi
     * or couldn't reach the PC. Keeps the user informed and ensures high-priority wakes always
     * result in a visible notification (preventing FCM 7-day deprioritization).
     */
    fun showPendingTransferNotice(ctx: Context) {
        if (!enabled(ctx)) return
        try {
            Notifications.ensureChannel(ctx)
            val pcLabel = Settings(ctx).pcName ?: "your computer"
            val open = PendingIntent.getActivity(
                ctx,
                PENDING_WAKE_ID,
                Intent(ctx, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP),
                PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
            )
            val n = NotificationCompat.Builder(ctx, CHANNEL)
                .setSmallIcon(R.drawable.ic_stat)
                .setContentTitle("Waiting to receive from $pcLabel")
                .setContentText("It arrives once both are on the same Wi-Fi.")
                .setContentIntent(open)
                .setAutoCancel(true)
                .setSilent(true)
                .build()
            NotificationManagerCompat.from(ctx).notify(PENDING_WAKE_ID, n)
        } catch (_: SecurityException) {
        }
    }

    fun dismiss(ctx: Context, notifId: Int) {
        val nm = ctx.getSystemService(NotificationManager::class.java)
        nm.cancel(notifId)
        updateSummary(ctx)
    }
}

/**
 * Copy from a notification. A receiver (not an activity trampoline, which Android 12+ blocks) writes the
 * clipboard and dismisses the notification; it never starts an activity.
 */
class FromPcActionReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val id = intent.getIntExtra(FromPcNotifications.EXTRA_NOTIFICATION, 0)
        when (intent.action) {
            FromPcNotifications.ACTION_COPY -> {
                val text = intent.getStringExtra(FromPcNotifications.EXTRA_TEXT) ?: return
                FromPcIntents.copy(context, text)
                if (id != 0) FromPcNotifications.dismiss(context, id)
            }
            FromPcNotifications.ACTION_DOWNLOAD -> {
                val outboxId = intent.getStringExtra(FromPcNotifications.EXTRA_OUTBOX_ID) ?: return
                OutboxStore(context).approveDownload(outboxId)
                if (id != 0) FromPcNotifications.dismiss(context, id)
                val msg = if (Device.onLocalNetwork(context)) "Downloading…" else DOWNLOADS_LATER
                Toast.makeText(context, msg, Toast.LENGTH_SHORT).show()
                OutboxScheduler.checkSoon(context)
            }
        }
    }
}

package dev.cloudwind.app

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.work.ForegroundInfo

object Notifications {
    private const val TRANSFER_CHANNEL = "transfer_progress"
    private const val SEND_CHANNEL = "send_to_pc"
    private const val SEND_ID = 2
    /** Foreground notification while a big file arrives from the PC. */
    const val RECEIVE_FG_ID = 3
    const val SEND_FG_ID = 4

    fun ensureChannel(context: Context) {
        val nm = context.getSystemService(NotificationManager::class.java)
        nm.createNotificationChannel(NotificationChannel(TRANSFER_CHANNEL, "Transfer progress", NotificationManager.IMPORTANCE_LOW))
        nm.createNotificationChannel(NotificationChannel(SEND_CHANNEL, "Send to PC", NotificationManager.IMPORTANCE_DEFAULT))
        // High importance = heads-up: what you send from the PC drops down from the top of the screen.
        nm.createNotificationChannel(
            NotificationChannel(FromPcNotifications.CHANNEL, "From your PC", NotificationManager.IMPORTANCE_HIGH).apply {
                description = "Text, links and files you send from your PC's shelf"
            },
        )
    }

    private fun openAppIntent(context: Context, requestCode: Int): PendingIntent = PendingIntent.getActivity(
        context,
        requestCode,
        Intent(context, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP),
        PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
    )

    private fun build(context: Context, text: String, done: Int, total: Int): Notification {
        ensureChannel(context)
        return NotificationCompat.Builder(context, TRANSFER_CHANNEL)
            .setSmallIcon(R.drawable.ic_stat)
            .setContentTitle("Slipstream")
            .setContentText(if (total > 0) "$text (${done + 1}/$total)" else text)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setProgress(total, done, total == 0)
            .build()
    }

    fun foreground(context: Context, text: String, done: Int, total: Int, id: Int) =
        ForegroundInfo(id,build(context, text, done, total), ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC)

    /**
     * Posts or updates a single batch transfer notification in place under [model.notificationId].
     * While ongoing, uses [TRANSFER_CHANNEL] with a determinate progress bar and `setOnlyAlertOnce(true)`.
     * On completion, replaces the same notification ID with a single auto-cancel result notification on
     * [FromPcNotifications.CHANNEL] (receiving) or [SEND_CHANNEL] (sending).
     * Falls back quietly if POST_NOTIFICATIONS is not granted.
     */
    fun showBatchNotification(context: Context, model: BatchNotificationModel) {
        try {
            val nmc = NotificationManagerCompat.from(context)
            if (!nmc.areNotificationsEnabled()) return
            ensureChannel(context)
            val channel = when {
                !model.isComplete -> TRANSFER_CHANNEL
                model.direction == BatchDirection.RECEIVING -> FromPcNotifications.CHANNEL
                else -> SEND_CHANNEL
            }
            val builder = NotificationCompat.Builder(context, channel)
                .setSmallIcon(R.drawable.ic_stat)
                .setContentTitle(model.title)
                .setContentText(model.text)
                .setContentIntent(openAppIntent(context, model.notificationId))
                .setOngoing(model.ongoing)
                .setAutoCancel(model.isComplete)
                .setOnlyAlertOnce(model.onlyAlertOnce)
            if (!model.isComplete) {
                builder.setProgress(model.progressMax, model.progress, false)
            } else {
                builder.setProgress(0, 0, false)
                if (model.direction == BatchDirection.RECEIVING) {
                    builder.setPriority(NotificationCompat.PRIORITY_HIGH)
                        .setCategory(NotificationCompat.CATEGORY_MESSAGE)
                }
            }
            nmc.notify(model.notificationId, builder.build())
        } catch (_: SecurityException) {
            // POST_NOTIFICATIONS not granted; ignore quietly.
        }
    }

    fun cancelBatchNotification(context: Context, notificationId: Int) {
        try {
            NotificationManagerCompat.from(context).cancel(notificationId)
        } catch (_: SecurityException) {
            // Ignore quietly.
        }
    }

    fun showSendResult(context: Context, title: String, text: String) {
        try {
            ensureChannel(context)
            val nm = context.getSystemService(NotificationManager::class.java)
            val n = NotificationCompat.Builder(context, SEND_CHANNEL)
                .setSmallIcon(R.drawable.ic_stat)
                .setContentTitle(title)
                .setContentText(text)
                .setAutoCancel(true)
                .build()
            nm.notify(SEND_ID, n)
        } catch (_: SecurityException) {
            // POST_NOTIFICATIONS not granted; ignore quietly.
        }
    }
}

package dev.cloudwind.app

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.SystemClock
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.content.ContextCompat
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull

/** Outcome of one woken receive pass, as decided by [wakeReceiveStep]. */
internal enum class WakeStep { DONE, RETRY, GIVE_UP }

/**
 * What to do after one outbox drain during a wake: stop when the queue was handled (or someone
 * else is handling it, or pairing is gone); retry while the PC isn't reachable yet (Wi-Fi coming
 * back from Doze) until [windowLeftMs] runs out.
 */
internal fun wakeReceiveStep(outcome: OutboxReceiver.Outcome, windowLeftMs: Long): WakeStep = when (outcome) {
    is OutboxReceiver.Outcome.Checked,
    OutboxReceiver.Outcome.Busy,
    OutboxReceiver.Outcome.Revoked,
    OutboxReceiver.Outcome.Unpaired,
    OutboxReceiver.Outcome.Unsupported -> WakeStep.DONE
    OutboxReceiver.Outcome.Stopped -> WakeStep.GIVE_UP
    OutboxReceiver.Outcome.OffNetwork,
    OutboxReceiver.Outcome.PcNotFound -> if (windowLeftMs > 0) WakeStep.RETRY else WakeStep.GIVE_UP
}

/**
 * Short-lived `connectedDevice` foreground service started by a Slipstream wake: connect to the
 * paired PC over the LAN, receive everything pending (one batch notification per batch, as
 * usual), then stop. Always stops: on completion, after [CONNECT_WINDOW_MS] without the PC,
 * or at the [HARD_STOP_MS] safety timeout. Not a resident service and no setting of its own.
 */
class SlipstreamWakeService : Service() {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val handler = Handler(Looper.getMainLooper())
    private val hardStop = Runnable { finish() }
    private var job: Job? = null

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        try {
            startForeground(NOTIFICATION, notification(), ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE)
        } catch (e: RuntimeException) {
            // ForegroundServiceStartNotAllowedException (deprioritised message) or missing
            // permission: fall back to the regular check.
            Log.d(TAG, "Wake service not allowed: ${e.javaClass.simpleName}")
            OutboxScheduler.checkSoon(this)
            stopSelf(startId)
            return START_NOT_STICKY
        }
        if (job?.isActive == true) return START_NOT_STICKY // coalesce: one pass drains everything
        handler.removeCallbacks(hardStop)
        handler.postDelayed(hardStop, HARD_STOP_MS)
        job = scope.launch {
            val done = withTimeoutOrNull(WORK_TIMEOUT_MS) { receive() } ?: false
            if (!done) OutboxScheduler.checkSoon(this@SlipstreamWakeService)
            handler.post { finish() }
        }
        return START_NOT_STICKY
    }

    /** Returns true when the outbox was handled (by us or another receiver). */
    private suspend fun receive(): Boolean {
        val active = currentCoroutineContext()
        val receiver = OutboxReceiver(this)
        val deadline = SystemClock.elapsedRealtime() + CONNECT_WINDOW_MS
        var backoffMs = 1_000L
        while (active.isActive) {
            if (!SecureStore(this).hasPairing()) return true
            if (InstantReceiveService.listening.value) return true
            val summary = OutboxDrainLoop.drain(shouldStop = { !active.isActive }) {
                receiver.check(0, shouldStop = { !active.isActive })
            }
            when (wakeReceiveStep(summary.lastOutcome, deadline - SystemClock.elapsedRealtime())) {
                WakeStep.DONE -> return true
                WakeStep.GIVE_UP -> return false
                WakeStep.RETRY -> {
                    delay(backoffMs)
                    backoffMs = (backoffMs * 2).coerceAtMost(8_000L)
                }
            }
        }
        return false
    }

    private fun finish() {
        handler.removeCallbacks(hardStop)
        job?.cancel()
        stopForeground(STOP_FOREGROUND_REMOVE)
        stopSelf()
    }

    override fun onDestroy() {
        handler.removeCallbacks(hardStop)
        scope.cancel()
        super.onDestroy()
    }

    override fun onTimeout(startId: Int, fgsType: Int) {
        // Android 15 system timeout for time-limited types; ours isn't one, but stop cleanly anyway.
        finish()
    }

    private fun notification(): Notification {
        val manager = getSystemService(NotificationManager::class.java)
        // LOW is the quietest importance a foreground service may use: no sound, no peek.
        manager.createNotificationChannel(
            NotificationChannel(CHANNEL, "Receiving from PC", NotificationManager.IMPORTANCE_LOW).apply {
                setSound(null, null)
                enableVibration(false)
                setShowBadge(false)
            },
        )
        val pc = Settings(this).pcName ?: "your PC"
        val open = PendingIntent.getActivity(
            this,
            0,
            Intent(this, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        return NotificationCompat.Builder(this, CHANNEL)
            .setSmallIcon(R.drawable.ic_stat)
            .setContentTitle("Receiving from $pc…")
            .setContentIntent(open)
            .setOngoing(true)
            .setSilent(true)
            .setPriority(NotificationCompat.PRIORITY_LOW)
            .setCategory(NotificationCompat.CATEGORY_PROGRESS)
            // Short passes finish before Android shows the notice at all (up to 10 s deferral).
            .setForegroundServiceBehavior(NotificationCompat.FOREGROUND_SERVICE_DEFERRED)
            .build()
    }

    companion object {
        private const val TAG = "SlipstreamWake"
        private const val CHANNEL = "slipstream_wake"
        private const val NOTIFICATION = 8
        /** How long to keep looking for the PC after a wake (Wi-Fi may still be waking up). */
        internal const val CONNECT_WINDOW_MS = 30_000L
        /** Longest receive pass; an unfinished large file resumes in the regular check. */
        internal const val WORK_TIMEOUT_MS = 10 * 60_000L
        /** Safety net: the service never outlives this, whatever happens to the work. */
        internal const val HARD_STOP_MS = WORK_TIMEOUT_MS + 30_000L

        fun start(context: Context, highPriority: Boolean) {
            if (InstantReceiveService.listening.value) return // already connected: PC delivers directly
            if (!highPriority) {
                OutboxScheduler.checkSoon(context)
                return
            }
            try {
                ContextCompat.startForegroundService(context, Intent(context, SlipstreamWakeService::class.java))
            } catch (e: IllegalStateException) {
                // ForegroundServiceStartNotAllowedException extends IllegalStateException.
                Log.d(TAG, "Foreground start refused; scheduling a check", e)
                OutboxScheduler.checkSoon(context)
            } catch (e: SecurityException) {
                Log.w(TAG, "Foreground start rejected; scheduling a check", e)
                OutboxScheduler.checkSoon(context)
            }
        }
    }
}

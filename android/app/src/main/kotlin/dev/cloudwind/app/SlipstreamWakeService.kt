package dev.cloudwind.app

import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.PowerManager
import android.os.SystemClock
import android.util.Log
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat
import java.util.concurrent.atomic.AtomicBoolean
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

/** How an incoming FCM wake message should execute work on Android 12–15. */
internal enum class WakeStartStrategy { FOREGROUND_SERVICE, EXPEDITED_WORK }

/**
 * High-priority FCM messages qualify for the Android 12+ background foreground-service start
 * exemption. Deprioritised messages, or wakes arriving once our Android 15 `dataSync` 24h budget
 * is exhausted, fall back to an expedited WorkManager job instead.
 */
internal fun wakeStartStrategy(highPriority: Boolean, fgBudgetRemainingMs: Long): WakeStartStrategy =
    if (highPriority && fgBudgetRemainingMs >= SlipstreamWakeService.MIN_FG_BUDGET_MS) {
        WakeStartStrategy.FOREGROUND_SERVICE
    } else {
        WakeStartStrategy.EXPEDITED_WORK
    }

/**
 * What to do after one outbox drain during a wake: stop when the queue was handled (or someone
 * else is handling it, or pairing is gone); retry while the PC isn't reachable yet (Wi-Fi coming
 * back from Doze) or a download broke off, until [windowLeftMs] runs out.
 */
internal fun wakeReceiveStep(outcome: OutboxReceiver.Outcome, windowLeftMs: Long): WakeStep = when (outcome) {
    is OutboxReceiver.Outcome.Checked -> when {
        !outcome.unfinished -> WakeStep.DONE
        windowLeftMs > 0 -> WakeStep.RETRY
        else -> WakeStep.GIVE_UP
    }
    OutboxReceiver.Outcome.Busy,
    OutboxReceiver.Outcome.Revoked,
    OutboxReceiver.Outcome.Unpaired,
    OutboxReceiver.Outcome.Unsupported -> WakeStep.DONE
    OutboxReceiver.Outcome.Stopped -> WakeStep.GIVE_UP
    OutboxReceiver.Outcome.OffNetwork,
    OutboxReceiver.Outcome.PcNotFound -> if (windowLeftMs > 0) WakeStep.RETRY else WakeStep.GIVE_UP
}

/**
 * Whether the background worker tries again. Something is known to wait, but a computer that stays away
 * is not looked for all day: it wakes the phone when it is back, and so does opening the app.
 */
internal fun receiveAgain(outcome: OutboxReceiver.Outcome, attempts: Int): Boolean = when (outcome) {
    OutboxReceiver.Outcome.Stopped -> true
    is OutboxReceiver.Outcome.Checked -> outcome.unfinished
    OutboxReceiver.Outcome.PcNotFound, OutboxReceiver.Outcome.OffNetwork -> attempts < 6
    else -> false
}

/**
 * Short-lived `dataSync` foreground service started by a high-priority Slipstream FCM wake:
 * connects to the paired PC over the LAN, drains pending outbox transfers with live progress on
 * the foreground notification, then stops immediately once the queue is empty.
 *
 * Respects Android 12+ background-start rules, Android 14+ `dataSync` FGS typing, and Android 15
 * `dataSync` 6h/24h runtime limits (`FgBudget` + `onTimeout`). Never runs while idle.
 */
class SlipstreamWakeService : Service() {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val handler = Handler(Looper.getMainLooper())
    private val hardStop = Runnable { finish(scheduleFallback = !completed.get()) }
    private val wakeAgain = AtomicBoolean(false)
    private val completed = AtomicBoolean(false)
    private val destroyed = AtomicBoolean(false)
    private val budgetRecorded = AtomicBoolean(false)
    @Volatile private var fgStartMs = 0L
    private var job: Job? = null
    private var wakeLock: PowerManager.WakeLock? = null

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val pc = Settings(this).pcName ?: "your computer"
        val initialProgress = TransferProgress(
            title = "Receiving from $pc…",
            text = "Connecting over Wi-Fi",
            indeterminate = true,
        )
        try {
            ServiceCompat.startForeground(
                this,
                Notifications.RECEIVE_FG_ID,
                Notifications.buildTransferNotification(
                    this,
                    initialProgress,
                    id = Notifications.RECEIVE_FG_ID,
                    deferShort = true,
                ),
                ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC,
            )
        } catch (e: RuntimeException) {
            // ForegroundServiceStartNotAllowedException (deprioritised message / quota) or missing
            // permission: fall back to an expedited WorkManager job.
            Log.d(TAG, "Wake service not allowed: ${e.javaClass.simpleName}")
            OutboxScheduler.checkSoon(this)
            stopSelf(startId)
            return START_NOT_STICKY
        }
        if (fgStartMs == 0L) {
            fgStartMs = System.currentTimeMillis()
            budgetRecorded.set(false)
        }
        acquireWakeLock()
        if (job?.isActive == true) {
            wakeAgain.set(true)
            return START_NOT_STICKY
        }
        completed.set(false)
        wakeAgain.set(false)
        handler.removeCallbacks(hardStop)
        handler.postDelayed(hardStop, HARD_STOP_MS)
        job = scope.launch {
            val done = withTimeoutOrNull(WORK_TIMEOUT_MS) { receive() } ?: false
            completed.set(done)
            handler.post { finish(scheduleFallback = !done) }
        }
        return START_NOT_STICKY
    }

    /** Returns true when the outbox was handled (by us or another receiver). */
    private suspend fun receive(): Boolean {
        val active = currentCoroutineContext()
        val receiver = OutboxReceiver(this)
        val deadline = SystemClock.elapsedRealtime() + CONNECT_WINDOW_MS
        var backoffMs = INITIAL_RETRY_MS
        val onProgress: (TransferProgress) -> Boolean = { progress ->
            Notifications.updateTransferProgress(this, Notifications.RECEIVE_FG_ID, progress)
            true
        }
        while (active.isActive) {
            if (!SecureStore(this).hasPairing()) return true
            val summary = OutboxDrainLoop.drain(shouldStop = { !active.isActive }) {
                receiver.check(
                    waitSecs = 0,
                    shouldStop = { !active.isActive },
                    onTransferProgress = onProgress,
                )
            }
            when (wakeReceiveStep(summary.lastOutcome, deadline - SystemClock.elapsedRealtime())) {
                WakeStep.DONE -> {
                    if (wakeAgain.getAndSet(false)) continue
                    // Short grace window ONLY after receiving items, to catch rapid back-to-back
                    // sends without flapping the foreground service. Empty queues stop at once.
                    if (summary.totalReceived > 0 && summary.lastOutcome is OutboxReceiver.Outcome.Checked) {
                        val grace = receiver.check(
                            waitSecs = GRACE_WINDOW_SECS,
                            shouldStop = { !active.isActive },
                            onTransferProgress = onProgress,
                        )
                        if ((grace is OutboxReceiver.Outcome.Checked && grace.received > 0) ||
                            wakeAgain.getAndSet(false)
                        ) {
                            continue
                        }
                    }
                    return true
                }
                WakeStep.GIVE_UP -> return false
                WakeStep.RETRY -> {
                    delay(backoffMs)
                    backoffMs = (backoffMs * 2).coerceAtMost(MAX_RETRY_MS)
                }
            }
        }
        return false
    }

    private fun recordBudgetOnce() {
        val start = fgStartMs
        if (start > 0L && budgetRecorded.compareAndSet(false, true)) {
            FgBudget(this).record(start, System.currentTimeMillis())
        }
    }

    private fun acquireWakeLock() {
        try {
            val wl = wakeLock ?: getSystemService(PowerManager::class.java)
                ?.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "cloudwind:wake")
                ?.apply { setReferenceCounted(false) }
                ?.also { wakeLock = it }
            wl?.acquire(CONNECT_WINDOW_MS + 10_000L)
        } catch (_: Exception) {
            // Best-effort: never block wake execution if PowerManager refuses.
        }
    }

    private fun releaseWakeLock() {
        try {
            wakeLock?.takeIf { it.isHeld }?.release()
        } catch (_: Exception) {
        }
        wakeLock = null
    }

    private fun finish(scheduleFallback: Boolean = false) {
        if (destroyed.get()) return
        handler.removeCallbacks(hardStop)
        job?.cancel()
        recordBudgetOnce()
        releaseWakeLock()
        if (scheduleFallback && SecureStore(this).hasPairing()) {
            FromPcNotifications.showPendingTransferNotice(this)
            OutboxScheduler.checkSoon(this)
        }
        ServiceCompat.stopForeground(this, ServiceCompat.STOP_FOREGROUND_REMOVE)
        stopSelf()
    }

    override fun onDestroy() {
        destroyed.set(true)
        handler.removeCallbacksAndMessages(null)
        recordBudgetOnce()
        releaseWakeLock()
        scope.cancel()
        super.onDestroy()
    }

    override fun onTimeout(startId: Int, fgsType: Int) {
        // Android 15 calls this when the 6h/24h dataSync FGS runtime limit is reached.
        // We must stop promptly (within a few seconds) and hand any remaining transfer to WorkManager.
        Log.w(TAG, "dataSync foreground service timeout (type=$fgsType); stopping cleanly")
        finish(scheduleFallback = !completed.get())
    }

    companion object {
        private const val TAG = "SlipstreamWake"
        /** Minimum remaining daily `dataSync` budget required to start as a foreground service. */
        internal const val MIN_FG_BUDGET_MS = 60_000L
        /** How long to keep looking for the PC after a wake (Wi-Fi may still be waking up). */
        internal const val CONNECT_WINDOW_MS = 30_000L
        /** Fast initial retry while Wi-Fi associates after waking from Doze. */
        internal const val INITIAL_RETRY_MS = 250L
        internal const val MAX_RETRY_MS = 4_000L
        /** Burst grace poll after receiving items so back-to-back sends arrive in <50 ms without flashing the progress notification. */
        internal const val GRACE_WINDOW_SECS = 5
        /** Longest receive pass; an unfinished large file resumes via WorkManager. */
        internal const val WORK_TIMEOUT_MS = 10 * 60_000L
        /** Safety net: the service never outlives this, whatever happens to the work. */
        internal const val HARD_STOP_MS = WORK_TIMEOUT_MS + 30_000L

        fun start(context: Context, highPriority: Boolean) {
            val strategy = wakeStartStrategy(
                highPriority = highPriority,
                fgBudgetRemainingMs = FgBudget(context).remainingMs(),
            )
            if (strategy == WakeStartStrategy.EXPEDITED_WORK) {
                OutboxScheduler.checkSoon(context)
                return
            }
            try {
                ContextCompat.startForegroundService(context, Intent(context, SlipstreamWakeService::class.java))
            } catch (e: IllegalStateException) {
                // ForegroundServiceStartNotAllowedException extends IllegalStateException.
                Log.d(TAG, "Foreground start refused; scheduling expedited work", e)
                OutboxScheduler.checkSoon(context)
            } catch (e: SecurityException) {
                Log.w(TAG, "Foreground start rejected; scheduling expedited work", e)
                OutboxScheduler.checkSoon(context)
            }
        }

        fun stop(context: Context) {
            context.stopService(Intent(context, SlipstreamWakeService::class.java))
        }
    }
}

package dev.cloudwind.app

import android.content.Context
import dev.cloudwind.core.LanRevoked
import dev.cloudwind.core.Stamps
import dev.cloudwind.core.exchangeMembers
import java.io.IOException
import java.util.concurrent.atomic.AtomicLong
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow

/**
 * Handles PC-initiated revocation (`401 {"error":"device_revoked"}`):
 *  - Drops pairing credentials from [SecureStore] so no future LAN work runs.
 *  - Cancels all WorkManager jobs (outbox, send, push sync) and stops any active wake service.
 *  - Purges all per-PC pending data (`filesDir/send_queue/`, `filesDir/shelf_queue/`, pending ops,
 *    incomplete `.part` cache files, and pending outbox MediaStore rows) so
 *    nothing from the old PC can leak to a newly paired PC.
 *  - Records `revokedByPc` + the PC's name so the app shows a calm re-pair prompt.
 *  - **Keeps already-synced local data** (ShelfDb mirror, OutboxStore received list, preferences).
 *
 * The same when one of the user's devices has removed this phone from the list. Then also the changes
 * and files no computer has yet stay here, as they belong to the user and not to one computer.
 */
object RevocationHandler {
    private val counter = AtomicLong(0L)
    private val _events = MutableStateFlow(0L)
    val events: StateFlow<Long> = _events
    /** The computers answer a leaving phone as one that was removed. */
    @Volatile private var leaving = false

    fun handleRevoked(context: Context, cause: LanRevoked? = null) {
        val app = context.applicationContext
        // The earlier token ends when this phone joins the devices. Late answers to it mean nothing.
        val removed = cause?.removed == true
        val removalMillis = cause?.removalMillis ?: 0
        if (leaving) return
        if (removed != SecureStore(app).hasGroup()) return
        // A signed removal has its time, which was compared with the sign-in. An answer without one may be older.
        if (removed && removalMillis == 0L && CloudBackup.signedIn(app)?.justJoined == true) return
        val settings = Settings(app)
        if (!removed) settings.earlierComputer = SecureStore(app).loadPairing()?.lanFingerprint?.lowercase()
        val rememberedPc = settings.pcName ?: settings.revokedPcName
        settings.revokedPcName = rememberedPc
        settings.revokedByPc = true
        settings.pcOnNetwork = false
        settings.pcMultiCategory = false
        settings.clearLanHosts()
        settings.clearDiscoveryRateLimit()

        settings.instantReceiveEnabled = false
        endConnection(app, removalMillis)
        _events.value = counter.incrementAndGet()
    }

    /** The user takes this phone off the list. It tells the computers it reaches; the rest learn it from them. */
    internal fun leave(context: Context) {
        leaving = true
        try { leaveDevices(context.applicationContext) } finally { leaving = false }
    }

    private fun leaveDevices(app: Context) {
        val state = YourDevices.current(app) ?: return
        val farewell = YourDevices.remove(app, state.own, CloudBackup.of(app)::sendMembership)
        val removalMillis = farewell?.ownRecord?.removed?.let { Stamps.clock(it.t)?.millis } ?: 0
        if (farewell != null) {
            CloudBackup.signedIn(app)?.leave(farewell)
            try {
                DeviceLinks.eachReachable(app) { lan ->
                    try {
                        lan.exchangeMembers(farewell.records)
                    } catch (_: LanRevoked) {
                        // It knows now.
                    } catch (_: IOException) {
                        // The others tell it.
                    }
                    true
                }
            } catch (_: LanRevoked) {
                // Another device was faster.
            }
        }
        Settings(app).apply {
            instantReceiveEnabled = false
            pcOnNetwork = false
            pcName = null
        }
        endConnection(app, removalMillis)
        _events.value = counter.incrementAndGet()
    }

    private fun endConnection(app: Context, removalMillis: Long) {
        val shared = SecureStore(app).hasGroup()
        val cloud = if (shared) CloudBackup.of(app) else CloudBackup.signedIn(app)
        YourDevices.clear(app, removalMillis)
        cloud?.dropped()
        if (shared) ShelfDb(app).library.leaveDevices()
        InstantReceiveService.stop(app)
        SlipstreamWakeService.stop(app)
        SlipstreamPush.onUnpaired(app)
        OutboxScheduler.cancel(app)
        SendScheduler.cancel(app)
        SendQueue.clearAll(app)
        OutboxStore(app).clearPendingDownloads(app)
        ShelfDb(app).clearPendingOps()
        ShelfCache.clearPartials(app)
        LanSession.reset()
    }
}

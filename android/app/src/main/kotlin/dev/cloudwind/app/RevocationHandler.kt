package dev.cloudwind.app

import android.content.Context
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
 */
object RevocationHandler {
    private val counter = AtomicLong(0L)
    private val _events = MutableStateFlow(0L)
    val events: StateFlow<Long> = _events

    fun handleRevoked(context: Context) {
        val app = context.applicationContext
        val settings = Settings(app)
        val rememberedPc = settings.pcName ?: settings.revokedPcName
        settings.revokedPcName = rememberedPc
        settings.revokedByPc = true
        settings.pcOnNetwork = false
        settings.pcMultiCategory = false
        settings.clearLanHosts()
        settings.clearDiscoveryRateLimit()

        settings.instantReceiveEnabled = false
        SecureStore(app).clear()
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

        _events.value = counter.incrementAndGet()
    }
}

package dev.cloudwind.app

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.IBinder
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat
import dev.cloudwind.core.LanClient
import dev.cloudwind.core.LanEndpoint
import dev.cloudwind.core.LanEventListenerBusy
import dev.cloudwind.core.LanRevoked
import dev.cloudwind.core.OutboxUnsupported
import dev.cloudwind.core.ReconnectBackoff
import java.io.IOException
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.random.Random
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.selects.select
import kotlinx.coroutines.withTimeoutOrNull

/**
 * Opt-in Hybrid "Instant Receive" `connectedDevice` foreground service.
 *
 * When enabled by the user (in Settings or via [InstantReceiveTileService]), holds one pinned-TLS
 * `GET /lan/v1/events?wait=50` connection to the paired PC over home Wi-Fi so both Quick Send and
 * shared Shelf updates arrive in <100 ms without relying on FCM or Google Play services.
 *
 * - Default is OFF (zero idle background footprint; push wake is the default).
 * - Uses `FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE` (exempt from Android 15's 6 h `dataSync` cap).
 * - Posts an `IMPORTANCE_LOW` silent notification on its own channel (swipe-dismissible on
 *   Android 14+) with a direct "Turn off" action.
 * - Sleeps cleanly when off Wi-Fi and wakes immediately when [onNetworkAvailable] fires.
 */
class InstantReceiveService : Service() {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private var loopJob: Job? = null
    @Volatile private var activeClient: LanClient? = null

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == ACTION_STOP) {
            Settings(this).instantReceiveEnabled = false
            InstantReceiveTileService.requestRefresh(this)
            stopCleanly()
            return START_NOT_STICKY
        }
        val settings = Settings(this)
        if (!settings.instantReceiveEnabled || !SecureStore(this).hasPairing()) {
            stopCleanly()
            return START_NOT_STICKY
        }
        try {
            ServiceCompat.startForeground(
                this,
                NOTIFICATION_ID,
                buildNotification(this, connected = if (SecureStore(this).hasGroup()) DeviceLinks.online.value.isNotEmpty() else settings.pcOnNetwork),
                ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE,
            )
        } catch (e: RuntimeException) {
            Log.w(TAG, "Instant Receive foreground start refused: ${e.javaClass.simpleName}")
            stopSelf(startId)
            return START_NOT_STICKY
        }
        running.set(true)
        InstantReceiveTileService.requestRefresh(this)
        if (loopJob?.isActive != true) {
            loopJob = scope.launch { runLoop() }
        }
        return START_STICKY
    }

    private suspend fun runLoop() {
        val ctx = applicationContext
        val settings = Settings(ctx)
        val secure = SecureStore(ctx)
        val receiver = OutboxReceiver(ctx)
        val shelfSync = ShelfSyncManager(ctx)
        val shelfDb = ShelfDb(ctx)
        var backoffAttempt = 0
        var pendingMdnsHints: List<LanEndpoint> = emptyList()

        while (scope.isActive && settings.instantReceiveEnabled && secure.hasPairing()) {
            if (secure.hasGroup()) {
                holdDevices(ctx)
                if (secure.hasGroup()) delay(5_000)
                continue
            }
            if (!Device.onLocalNetwork(ctx)) {
                updateNotification(connected = false)
                waitForNetworkOrDelay(OFF_NETWORK_WAIT_MS)
                backoffAttempt = 0
                pendingMdnsHints = emptyList()
                continue
            }

            // Dedicated LanClient so the parked /events socket never blocks foreground/worker requests.
            val lan = try {
                val net = Device.localNetwork(ctx)
                val openSocket = net?.let { n -> { n.socketFactory.createSocket() } }
                val hints = pendingMdnsHints
                pendingMdnsHints = emptyList()
                LanSession.obtain(
                    ctx,
                    openSocket = openSocket,
                    network = net,
                    mdnsHints = hints,
                    shouldStop = { !scope.isActive },
                )
            } catch (e: LanRevoked) {
                RevocationHandler.handleRevoked(ctx, e)
                return
            }

            if (lan == null) {
                updateNotification(connected = false)
                val delayMs = ReconnectBackoff.delayMs(backoffAttempt, Random.nextDouble())
                val wake = waitForReconnectOrMdns(ctx, secure, delayMs)
                if (wake.wokeEarly) {
                    backoffAttempt = 0
                    pendingMdnsHints = listOfNotNull(wake.mdnsEndpoint)
                } else {
                    backoffAttempt++
                }
                continue
            }

            if (lan.computerId != null) {
                // The computer was updated and has just taken this phone among the user's devices.
                lan.close()
                continue
            }

            activeClient = lan
            backoffAttempt = 0
            updateNotification(connected = true)

            try {
                // Take initial cursor snapshot BEFORE draining so no enqueue can slip in between.
                var lastEvent = lan.events(waitSecs = 0)
                drainOutbox(receiver)
                shelfSync.syncOnce(waitSecs = 0, shouldStop = { !scope.isActive })

                while (scope.isActive && settings.instantReceiveEnabled && secure.hasPairing()) {
                    val event = lan.events(
                        afterOutbox = lastEvent.outbox_generation,
                        sinceShelf = shelfDb.cursor,
                        after = if (lastEvent.outbox_generation == null) lastEvent.generation else null,
                        waitSecs = EVENT_WAIT_SECS,
                    )
                    lastEvent = event
                    if (event.hasOutbox || (event.isLegacy && event.kind != "none")) {
                        drainOutbox(receiver)
                    }
                    if (event.hasShelf) {
                        shelfSync.syncOnce(waitSecs = 0, shouldStop = { !scope.isActive })
                    }
                }
            } catch (e: LanRevoked) {
                RevocationHandler.handleRevoked(ctx, e)
                return
            } catch (_: OutboxUnsupported) {
                Log.i(TAG, "PC does not support /events; stopping Instant Receive")
                settings.instantReceiveEnabled = false
                break
            } catch (_: LanEventListenerBusy) {
                // Another listener is briefly parked (e.g. reconnect race): retry shortly.
                waitForNetworkOrDelay(5_000L)
            } catch (e: IOException) {
                Log.d(TAG, "Instant Receive link reset: ${e.javaClass.simpleName}")
                updateNotification(connected = false)
                val delayMs = ReconnectBackoff.delayMs(backoffAttempt, Random.nextDouble())
                val wake = waitForReconnectOrMdns(ctx, secure, delayMs)
                if (wake.wokeEarly) {
                    backoffAttempt = 0
                    pendingMdnsHints = listOfNotNull(wake.mdnsEndpoint)
                } else {
                    backoffAttempt++
                }
            } finally {
                activeClient = null
                try { lan.close() } catch (_: Exception) {}
            }
        }
        stopCleanly()
    }

    /** Keeps the links to all of the user's computers until this phone is no longer one of the devices. */
    private suspend fun holdDevices(ctx: Context) = coroutineScope {
        val status = launch { DeviceLinks.online.collect { updateNotification(connected = it.isNotEmpty()) } }
        DeviceLinks.hold(ctx, onScreen = false)
        status.cancel()
    }

    private data class ReconnectWake(
        val wokeEarly: Boolean,
        val mdnsEndpoint: LanEndpoint? = null,
    )

    private suspend fun waitForReconnectOrMdns(
        ctx: Context,
        secure: SecureStore,
        ms: Long,
    ): ReconnectWake {
        val net = Device.localNetwork(ctx)
        val fp = secure.loadPairing()?.lanFingerprint
        val mdnsHit = Channel<LanEndpoint>(Channel.CONFLATED)
        val browser = if (net != null && fp != null) {
            MdnsBrowser(
                context = ctx,
                pinnedFingerprint = fp,
                network = net,
                onEndpoint = { ep -> mdnsHit.trySend(ep) },
            ).also { it.start() }
        } else {
            null
        }
        return try {
            withTimeoutOrNull(ms) {
                select<ReconnectWake> {
                    networkNudge.onReceive { ReconnectWake(wokeEarly = true) }
                    mdnsHit.onReceive { ep -> ReconnectWake(wokeEarly = true, mdnsEndpoint = ep) }
                }
            } ?: ReconnectWake(wokeEarly = false)
        } finally {
            try { browser?.close() } catch (_: Exception) {}
            mdnsHit.close()
        }
    }

    private fun drainOutbox(receiver: OutboxReceiver) {
        OutboxDrainLoop.drain(shouldStop = { !scope.isActive }) {
            receiver.check(waitSecs = 0, shouldStop = { !scope.isActive })
        }
    }

    private suspend fun waitForNetworkOrDelay(ms: Long) {
        withTimeoutOrNull(ms) {
            select<Unit> {
                networkNudge.onReceive { }
            }
        }
    }

    private fun updateNotification(connected: Boolean) {
        try {
            val nm = getSystemService(NotificationManager::class.java)
            nm.notify(NOTIFICATION_ID, buildNotification(this, connected))
        } catch (_: Exception) {
        }
    }

    private fun stopCleanly() {
        running.set(false)
        try { activeClient?.close() } catch (_: Exception) {}
        activeClient = null
        loopJob?.cancel()
        ServiceCompat.stopForeground(this, ServiceCompat.STOP_FOREGROUND_REMOVE)
        stopSelf()
        InstantReceiveTileService.requestRefresh(this)
    }

    override fun onDestroy() {
        running.set(false)
        try { activeClient?.close() } catch (_: Exception) {}
        activeClient = null
        scope.cancel()
        InstantReceiveTileService.requestRefresh(this)
        super.onDestroy()
    }

    companion object {
        private const val TAG = "InstantReceive"
        const val CHANNEL_ID = "instant_receive"
        internal const val NOTIFICATION_ID = 5
        private const val ACTION_STOP = "dev.cloudwind.app.INSTANT_RECEIVE_STOP"
        private const val EVENT_WAIT_SECS = 50
        private const val OFF_NETWORK_WAIT_MS = 60_000L

        private val running = AtomicBoolean(false)
        private val networkNudge = Channel<Unit>(Channel.CONFLATED)

        val isRunning: Boolean get() = running.get()

        fun onNetworkAvailable() {
            networkNudge.trySend(Unit)
        }

        fun ensureChannel(context: Context) {
            val nm = context.getSystemService(NotificationManager::class.java)
            nm.createNotificationChannel(
                NotificationChannel(CHANNEL_ID, "Instant Receive", NotificationManager.IMPORTANCE_LOW).apply {
                    description = "Stays connected to your computer over Wi-Fi, so things arrive right away"
                    setSound(null, null)
                    enableVibration(false)
                    setShowBadge(false)
                },
            )
        }

        private fun buildNotification(context: Context, connected: Boolean): Notification {
            ensureChannel(context)
            val linked = YourDevices.current(context)?.computers?.filter { it.id in DeviceLinks.online.value }.orEmpty()
            val pc = linked.joinToString(", ") { it.name.v }.ifEmpty { Settings(context).pcName ?: "your computer" }
            val open = PendingIntent.getActivity(
                context,
                NOTIFICATION_ID,
                Intent(context, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP),
                PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
            )
            val stop = PendingIntent.getService(
                context,
                NOTIFICATION_ID + 100,
                Intent(context, InstantReceiveService::class.java).setAction(ACTION_STOP),
                PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
            )
            val text = if (connected) {
                "Connected to $pc over Wi-Fi"
            } else {
                "Waiting for $pc on the same Wi-Fi"
            }
            return NotificationCompat.Builder(context, CHANNEL_ID)
                .setSmallIcon(R.drawable.ic_stat)
                .setContentTitle("Instant Receive is on")
                .setContentText(text)
                .setContentIntent(open)
                .setOngoing(true)
                .setSilent(true)
                .setOnlyAlertOnce(true)
                .setPriority(NotificationCompat.PRIORITY_LOW)
                .setCategory(NotificationCompat.CATEGORY_SERVICE)
                .addAction(0, "Turn off", stop)
                .build()
        }

        fun start(context: Context): Boolean {
            val app = context.applicationContext
            if (!SecureStore(app).hasPairing()) return false
            return try {
                ContextCompat.startForegroundService(app, Intent(app, InstantReceiveService::class.java))
                true
            } catch (e: RuntimeException) {
                Log.w(TAG, "Cannot start InstantReceiveService: ${e.javaClass.simpleName}")
                false
            }
        }

        fun stop(context: Context) {
            val app = context.applicationContext
            running.set(false)
            app.stopService(Intent(app, InstantReceiveService::class.java))
            InstantReceiveTileService.requestRefresh(app)
        }

        fun syncWithPreference(context: Context) {
            val app = context.applicationContext
            if (Settings(app).instantReceiveEnabled && SecureStore(app).hasPairing()) {
                start(app)
            } else {
                stop(app)
            }
        }
    }
}

package dev.cloudwind.app

import android.content.Context
import android.os.SystemClock
import android.util.Log
import androidx.core.app.NotificationManagerCompat
import androidx.work.BackoffPolicy
import androidx.work.Constraints
import androidx.work.CoroutineWorker
import androidx.work.ExistingWorkPolicy
import androidx.work.NetworkType
import androidx.work.OneTimeWorkRequestBuilder
import androidx.work.WorkManager
import androidx.work.WorkerParameters
import com.google.android.gms.tasks.Tasks
import com.google.firebase.FirebaseApp
import com.google.firebase.FirebaseOptions
import com.google.firebase.messaging.FirebaseMessaging
import dev.cloudwind.core.LanClient
import dev.cloudwind.core.LanPushRegistration
import dev.cloudwind.core.SlipstreamWake
import java.io.IOException
import java.net.HttpURLConnection
import java.net.URL
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

/**
 * Slipstream push wake, phone side (docs/PUSH_WAKE_SETUP.md):
 *  - The build carries Firebase values and the relay URL (else everything here is a no-op).
 *  - [SlipstreamPushRegisterWorker] gets the FCM token and a relay ticket for it (internet).
 *  - The token + ticket go to the PC at pairing, or on the next LAN contact after they change
 *    ([syncIfNeeded], called by [LanSession]).
 *  - [SlipstreamMessagingService] receives `{t:"wake"}` and starts [SlipstreamWakeService].
 *
 * Registration is withdrawn from the PC while notifications are off, so a phone that can't show
 * what arrives isn't woken for it (and FCM doesn't demote the app for invisible wakes).
 */
object SlipstreamPush {
    private const val TAG = "SlipstreamPush"
    private const val PREFS = "slipstream_push"
    private const val KEY_TOKEN = "fcm_token"
    private const val KEY_TICKET = "ticket"
    private const val KEY_TICKET_FOR = "ticket_for"
    private const val KEY_SYNCED = "synced_key"
    private const val KEY_PC_VERSION = "pc_push_wake"
    private const val KEY_DEVICE_ID = "device_id"
    /** How often a reused LAN connection re-checks whether the PC needs an update. */
    private const val CHECK_INTERVAL_MS = 60_000L

    @Volatile private var firebaseReady = false
    @Volatile private var lastCheckMs = 0L

    private fun prefs(ctx: Context) = ctx.applicationContext.getSharedPreferences(PREFS, Context.MODE_PRIVATE)

    val relayUrl: String? get() = SlipstreamWake.normalizeRelayUrl(BuildConfig.SLIPSTREAM_WAKE_RELAY_URL)

    /** True when this build was made with google-services.json and a relay URL. */
    val isBuiltIn: Boolean
        get() = relayUrl != null && BuildConfig.SLIPSTREAM_FIREBASE_APP_ID.isNotEmpty() &&
            BuildConfig.SLIPSTREAM_FIREBASE_API_KEY.isNotEmpty() &&
            BuildConfig.SLIPSTREAM_FIREBASE_PROJECT_ID.isNotEmpty() &&
            BuildConfig.SLIPSTREAM_FIREBASE_SENDER_ID.isNotEmpty()

    val isAvailable: Boolean get() = firebaseReady

    /** From [CloudwindApp.onCreate]: set up Firebase (no-op without push wake in the build). */
    fun init(ctx: Context) {
        if (!isBuiltIn) return
        val app = ctx.applicationContext
        try {
            if (FirebaseApp.getApps(app).isEmpty()) {
                FirebaseApp.initializeApp(
                    app,
                    FirebaseOptions.Builder()
                        .setApplicationId(BuildConfig.SLIPSTREAM_FIREBASE_APP_ID)
                        .setApiKey(BuildConfig.SLIPSTREAM_FIREBASE_API_KEY)
                        .setProjectId(BuildConfig.SLIPSTREAM_FIREBASE_PROJECT_ID)
                        .setGcmSenderId(BuildConfig.SLIPSTREAM_FIREBASE_SENDER_ID)
                        .build(),
                )
            }
            firebaseReady = true
        } catch (e: RuntimeException) {
            Log.w(TAG, "Firebase unavailable; push wake off", e)
            return
        }
        if (SecureStore(app).hasPairing()) ensureRegistered(app)
    }

    /** Get a token and relay ticket in the background if we don't have a matching pair yet. */
    fun ensureRegistered(ctx: Context) {
        if (!firebaseReady) return
        val sp = prefs(ctx)
        val token = sp.getString(KEY_TOKEN, null)
        if (token != null && sp.getString(KEY_TICKET_FOR, null) == token &&
            SlipstreamWake.isValidTicket(sp.getString(KEY_TICKET, null))
        ) return
        SlipstreamPushRegisterWorker.enqueue(ctx, replace = false)
    }

    /** FCM rotated the token: the old ticket is useless; fetch a new one and tell the PC. */
    fun onNewToken(ctx: Context, token: String) {
        if (!firebaseReady) return
        prefs(ctx).edit().putString(KEY_TOKEN, token).remove(KEY_TICKET).remove(KEY_TICKET_FOR).apply()
        lastCheckMs = 0L
        if (SecureStore(ctx).hasPairing()) SlipstreamPushRegisterWorker.enqueue(ctx, replace = true)
    }

    internal fun storeToken(ctx: Context, token: String) {
        val sp = prefs(ctx)
        if (sp.getString(KEY_TOKEN, null) != token) {
            sp.edit().putString(KEY_TOKEN, token).remove(KEY_TICKET).remove(KEY_TICKET_FOR).apply()
        }
    }

    internal fun hasTicketFor(ctx: Context, token: String): Boolean {
        val sp = prefs(ctx)
        return sp.getString(KEY_TICKET_FOR, null) == token && SlipstreamWake.isValidTicket(sp.getString(KEY_TICKET, null))
    }

    internal fun storeTicket(ctx: Context, token: String, ticket: String) {
        prefs(ctx).edit().putString(KEY_TICKET, ticket).putString(KEY_TICKET_FOR, token).apply()
        lastCheckMs = 0L
    }

    /** What the PC should hold for this phone right now, or null for "nothing". */
    fun desiredRegistration(ctx: Context): LanPushRegistration? {
        if (!firebaseReady) return null
        if (!NotificationManagerCompat.from(ctx).areNotificationsEnabled()) return null
        val sp = prefs(ctx)
        val token = sp.getString(KEY_TOKEN, null)?.takeIf(SlipstreamWake::isValidFcmToken) ?: return null
        val ticket = sp.getString(KEY_TICKET, null)?.takeIf(SlipstreamWake::isValidTicket) ?: return null
        if (sp.getString(KEY_TICKET_FOR, null) != token) return null
        return LanPushRegistration(fcm_token = token, ticket = ticket)
    }

    /** After `POST /pair`: remember the PC's capability and whether it stored what we sent. */
    fun onPaired(ctx: Context, deviceId: String, pcVersion: Int, sent: LanPushRegistration?, stored: Boolean) {
        prefs(ctx).edit().apply {
            putInt(KEY_PC_VERSION, pcVersion)
            putString(KEY_DEVICE_ID, deviceId)
            if (sent != null && stored) putString(KEY_SYNCED, SlipstreamWake.registrationKey(deviceId, sent)) else remove(KEY_SYNCED)
        }.apply()
        lastCheckMs = 0L
        ensureRegistered(ctx)
    }

    /**
     * After connecting to the PC (`hello`), or periodically on a reused connection: send a new or
     * changed registration, or withdraw it. Never throws; failures retry on a later contact.
     */
    fun syncIfNeeded(ctx: Context, client: LanClient, pcVersion: Int? = null, deviceId: String? = null) {
        if (!firebaseReady) return
        val sp = prefs(ctx)
        if (pcVersion != null || deviceId != null) {
            sp.edit().apply {
                pcVersion?.let { putInt(KEY_PC_VERSION, it) }
                deviceId?.takeIf { it.isNotEmpty() }?.let { putString(KEY_DEVICE_ID, it) }
            }.apply()
        } else {
            val now = SystemClock.elapsedRealtime()
            if (lastCheckMs != 0L && now - lastCheckMs < CHECK_INTERVAL_MS) return
            lastCheckMs = now
        }
        if (sp.getInt(KEY_PC_VERSION, 0) < SlipstreamWake.PROTOCOL_VERSION) return
        val id = sp.getString(KEY_DEVICE_ID, null)
        val desired = desiredRegistration(ctx)
        val synced = sp.getString(KEY_SYNCED, null)
        // Never registered and nothing to register: nothing to withdraw either.
        if (desired == null && synced == null) return
        val key = SlipstreamWake.registrationKey(id, desired)
        if (key == synced) return
        try {
            if (client.setPushRegistration(desired)) {
                sp.edit().apply { if (desired == null) remove(KEY_SYNCED) else putString(KEY_SYNCED, key) }.apply()
            } else {
                sp.edit().putInt(KEY_PC_VERSION, 0).apply()
            }
        } catch (e: IOException) {
            Log.d(TAG, "Push registration not sent: ${e.javaClass.simpleName}")
        } catch (e: RuntimeException) {
            Log.d(TAG, "Push registration not sent: ${e.javaClass.simpleName}")
        }
    }
}

/** Gets the FCM token and a relay ticket for it (needs internet; retries with backoff). */
class SlipstreamPushRegisterWorker(context: Context, params: WorkerParameters) : CoroutineWorker(context, params) {
    override suspend fun doWork(): Result = withContext(Dispatchers.IO) {
        val ctx = applicationContext
        // Enqueued only while paired or pairing (the pairing may be saved just after this starts).
        if (!SlipstreamPush.isAvailable) return@withContext Result.success()
        val relay = SlipstreamPush.relayUrl ?: return@withContext Result.success()
        val token = try {
            val messaging = FirebaseMessaging.getInstance()
            messaging.isAutoInitEnabled = true
            Tasks.await(messaging.token, 30, TimeUnit.SECONDS)
        } catch (e: Exception) {
            // No Google Play services, or not reachable yet: a few retries, then stay on the fallbacks.
            Log.d(TAG, "No FCM token: ${e.javaClass.simpleName}")
            return@withContext if (runAttemptCount < MAX_ATTEMPTS) Result.retry() else Result.failure()
        }
        if (!SlipstreamWake.isValidFcmToken(token)) return@withContext Result.failure()
        SlipstreamPush.storeToken(ctx, token)
        if (SlipstreamPush.hasTicketFor(ctx, token)) return@withContext Result.success()
        when (val r = requestTicket(relay, token)) {
            is TicketResult.Ok -> {
                SlipstreamPush.storeTicket(ctx, token, r.ticket)
                Result.success()
            }
            TicketResult.Rejected -> Result.failure()
            TicketResult.Retry -> if (runAttemptCount < MAX_ATTEMPTS) Result.retry() else Result.failure()
        }
    }

    private sealed interface TicketResult {
        data class Ok(val ticket: String) : TicketResult
        data object Rejected : TicketResult
        data object Retry : TicketResult
    }

    private fun requestTicket(relay: String, token: String): TicketResult {
        val body = SlipstreamWake.registerRequestBody(token).toByteArray(Charsets.UTF_8)
        val conn = try {
            URL("$relay/v1/register").openConnection() as HttpURLConnection
        } catch (_: IOException) {
            return TicketResult.Retry
        }
        return try {
            conn.requestMethod = "POST"
            conn.connectTimeout = 10_000
            conn.readTimeout = 15_000
            conn.doOutput = true
            conn.setRequestProperty("Content-Type", "application/json")
            conn.setFixedLengthStreamingMode(body.size)
            conn.outputStream.use { it.write(body) }
            when (val code = conn.responseCode) {
                200 -> {
                    val text = conn.inputStream.use { it.readBytes().toString(Charsets.UTF_8) }
                    SlipstreamWake.parseTicket(text)?.let { TicketResult.Ok(it) } ?: TicketResult.Retry
                }
                400, 403, 404 -> TicketResult.Rejected
                else -> {
                    Log.d(TAG, "Relay replied HTTP $code")
                    TicketResult.Retry
                }
            }
        } catch (_: IOException) {
            TicketResult.Retry
        } finally {
            conn.disconnect()
        }
    }

    companion object {
        private const val TAG = "SlipstreamPush"
        private const val WORK = "slipstream-push-register"
        private const val MAX_ATTEMPTS = 6

        fun enqueue(ctx: Context, replace: Boolean) {
            WorkManager.getInstance(ctx).enqueueUniqueWork(
                WORK,
                if (replace) ExistingWorkPolicy.REPLACE else ExistingWorkPolicy.KEEP,
                OneTimeWorkRequestBuilder<SlipstreamPushRegisterWorker>()
                    .setConstraints(Constraints.Builder().setRequiredNetworkType(NetworkType.CONNECTED).build())
                    .setBackoffCriteria(BackoffPolicy.EXPONENTIAL, 1, TimeUnit.MINUTES)
                    .build(),
            )
        }
    }
}

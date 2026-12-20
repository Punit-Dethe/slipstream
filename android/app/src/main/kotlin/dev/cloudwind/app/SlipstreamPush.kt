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
import com.google.android.gms.common.ConnectionResult
import com.google.android.gms.common.GoogleApiAvailability
import com.google.android.gms.tasks.Tasks
import com.google.firebase.FirebaseApp
import com.google.firebase.FirebaseOptions
import com.google.firebase.messaging.FirebaseMessaging
import dev.cloudwind.core.LanClient
import dev.cloudwind.core.LanPushRegistration
import dev.cloudwind.core.LanRevoked
import dev.cloudwind.core.MemberPush
import dev.cloudwind.core.SlipstreamWake
import java.io.IOException
import java.net.HttpURLConnection
import java.net.URL
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

/** User-visible status of FCM push wake on this phone/build. */
enum class PushWakeStatus {
    /** Registered: the paired PC holds this phone's current token and relay ticket. */
    AVAILABLE,
    /** Supported and allowed, but the registration hasn't reached the PC yet (no failure seen). */
    SETTING_UP,
    /** Registration failed; [SlipstreamPush.problem] says why (relay, Firebase, or an old PC). */
    NOT_WORKING,
    /** Build was compiled without google-services.json or a relay URL. */
    NOT_BUILT_IN,
    /** Build supports push wake, but Google Play services is unavailable on this device. */
    NO_PLAY_SERVICES,
    /** Notifications are disabled, so push wake registration is withdrawn until enabled. */
    NOTIFICATIONS_OFF,
}

/** Pure decision for [SlipstreamPush.status] (JVM-testable). */
internal fun resolvePushWakeStatus(
    isBuiltIn: Boolean,
    playServicesReady: Boolean,
    notificationsEnabled: Boolean,
    registeredOnPc: Boolean = true,
    problem: String? = null,
): PushWakeStatus = when {
    !isBuiltIn -> PushWakeStatus.NOT_BUILT_IN
    !playServicesReady -> PushWakeStatus.NO_PLAY_SERVICES
    !notificationsEnabled -> PushWakeStatus.NOTIFICATIONS_OFF
    registeredOnPc -> PushWakeStatus.AVAILABLE
    problem != null -> PushWakeStatus.NOT_WORKING
    else -> PushWakeStatus.SETTING_UP
}

/**
 * After `hello`: a PC that says it holds no registration for us (`push_registered:false`) lost
 * it (re-pair, restored or rewritten paired_devices.json, relay 410), so forget that we synced
 * and send it again. `null` (older PC) keeps what we know.
 */
internal fun syncedKeyAfterHello(syncedKey: String?, pcHasRegistration: Boolean?): String? =
    if (pcHasRegistration == false) null else syncedKey

/** Plain-language reason for a failed relay registration (`POST /v1/register`), for Settings. */
internal fun relayRegistrationProblem(httpCode: Int, errorCode: String?): String = when {
    errorCode == "fcm_project_mismatch" ->
        "the wake relay is set up for a different Firebase project than this app"
    errorCode == "bad_token" -> "the wake relay rejected this phone's Firebase token"
    errorCode == "not_configured" -> "the wake relay isn't configured yet"
    httpCode == 429 -> "the wake relay is busy; it will retry"
    else -> "the wake relay replied HTTP $httpCode${errorCode?.let { " ($it)" } ?: ""}"
}

/**
 * Pure decision for whether the phone needs to send or withdraw its push registration on the PC.
 * `pcVersion == -1` means we haven't checked the PC's push-wake support yet (try once).
 */
internal fun shouldSyncPushRegistration(
    firebaseReady: Boolean,
    pcVersion: Int,
    deviceId: String?,
    desired: LanPushRegistration?,
    syncedKey: String?,
): Boolean {
    if (!firebaseReady) return false
    if (pcVersion in 0 until SlipstreamWake.PROTOCOL_VERSION) return false
    if (desired == null && syncedKey == null) return false
    return SlipstreamWake.registrationKey(deviceId, desired) != syncedKey
}

/**
 * Slipstream push wake, phone side (docs/PUSH_WAKE_SETUP.md):
 *  - The build carries Firebase values and the relay URL, and the device has Google Play services
 *    (otherwise everything here degrades gracefully to app-open transfers with no persistent service).
 *  - [SlipstreamPushRegisterWorker] gets the FCM token and a relay ticket (internet-constrained).
 *  - [SlipstreamPushSyncWorker] delivers a new, rotated, or withdrawn registration to the PC over
 *    the LAN (`PUT /lan/v1/push`), retrying with backoff via WorkManager when the PC is offline.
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
    /** Last registration failure in plain words (Settings); cleared once the PC has it. */
    private const val KEY_PROBLEM = "problem"
    /** How often a reused LAN connection re-checks whether the PC needs an update. */
    private const val CHECK_INTERVAL_MS = 60_000L

    @Volatile private var firebaseReady = false
    @Volatile private var lastCheckMs = 0L

    internal enum class SyncOutcome { SYNCED, UNSUPPORTED, RETRY }

    private fun prefs(ctx: Context) = ctx.applicationContext.getSharedPreferences(PREFS, Context.MODE_PRIVATE)

    val relayUrl: String? get() = SlipstreamWake.normalizeRelayUrl(BuildConfig.SLIPSTREAM_WAKE_RELAY_URL)

    /** True when this build was made with google-services.json and a relay URL. */
    val isBuiltIn: Boolean
        get() = relayUrl != null && BuildConfig.SLIPSTREAM_FIREBASE_APP_ID.isNotEmpty() &&
            BuildConfig.SLIPSTREAM_FIREBASE_API_KEY.isNotEmpty() &&
            BuildConfig.SLIPSTREAM_FIREBASE_PROJECT_ID.isNotEmpty() &&
            BuildConfig.SLIPSTREAM_FIREBASE_SENDER_ID.isNotEmpty()

    val isAvailable: Boolean get() = firebaseReady

    fun hasPlayServices(ctx: Context): Boolean = try {
        GoogleApiAvailability.getInstance().isGooglePlayServicesAvailable(ctx.applicationContext) == ConnectionResult.SUCCESS
    } catch (_: Throwable) {
        false
    }

    fun status(ctx: Context): PushWakeStatus {
        val notifOn = try {
            NotificationManagerCompat.from(ctx.applicationContext).areNotificationsEnabled()
        } catch (_: Throwable) {
            true
        }
        return resolvePushWakeStatus(
            isBuiltIn = isBuiltIn,
            playServicesReady = firebaseReady && hasPlayServices(ctx),
            notificationsEnabled = notifOn,
            registeredOnPc = firebaseReady && isRegisteredOnPc(ctx),
            problem = problem(ctx),
        )
    }

    /** Why push wake isn't working yet, in plain words, or null (see [PushWakeStatus.NOT_WORKING]). */
    fun problem(ctx: Context): String? = prefs(ctx).getString(KEY_PROBLEM, null)

    internal fun setProblem(ctx: Context, problem: String?) {
        val sp = prefs(ctx)
        if (sp.getString(KEY_PROBLEM, null) == problem) return
        sp.edit().apply { if (problem == null) remove(KEY_PROBLEM) else putString(KEY_PROBLEM, problem) }.apply()
    }

    /** True when the PC confirmed it holds exactly the registration we want it to have. */
    private fun isRegisteredOnPc(ctx: Context): Boolean {
        val desired = desiredRegistration(ctx) ?: return false
        val sp = prefs(ctx)
        return sp.getString(KEY_SYNCED, null) == SlipstreamWake.registrationKey(sp.getString(KEY_DEVICE_ID, null), desired)
    }

    /** From [CloudwindApp.onCreate]: set up Firebase (graceful no-op without config or Play Services). */
    fun init(ctx: Context) {
        if (!isBuiltIn) {
            Log.i(TAG, "push wake off: not built into this APK (no Firebase config or relay URL)")
            return
        }
        val app = ctx.applicationContext
        if (!hasPlayServices(app)) {
            Log.i(TAG, "push wake off: Google Play services unavailable")
            return
        }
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
            Log.w(TAG, "push wake off: Firebase init failed (${e.javaClass.simpleName})")
            return
        }
        val paired = SecureStore(app).hasPairing()
        Log.i(TAG, "push wake ready (paired=$paired)")
        if (paired) {
            ensureRegistered(app)
            verifyCurrentTokenAsync(app)
        }
    }

    /**
     * Ensures we have a matching `(token, ticket)` pair and that any unsynced registration change
     * is delivered to the PC via WorkManager (never a persistent service).
     */
    fun ensureRegistered(ctx: Context) {
        if (!firebaseReady) return
        val app = ctx.applicationContext
        val sp = prefs(app)
        val token = sp.getString(KEY_TOKEN, null)
        val haveTicket = token != null &&
            sp.getString(KEY_TICKET_FOR, null) == token &&
            SlipstreamWake.isValidTicket(sp.getString(KEY_TICKET, null))
        if (!haveTicket) {
            Log.i(TAG, "register: no relay ticket yet, scheduling registration")
            SlipstreamPushRegisterWorker.enqueue(app, replace = false)
        } else if (SecureStore(app).hasPairing() && needsPcSync(app)) {
            Log.i(TAG, "register: PC needs the registration, scheduling LAN sync")
            SlipstreamPushSyncWorker.enqueue(app, replace = false)
        }
    }

    /** Non-blocking app-start check: catches a token rotation missed while the app was stopped. */
    private fun verifyCurrentTokenAsync(ctx: Context) {
        if (!firebaseReady) return
        try {
            val messaging = FirebaseMessaging.getInstance()
            messaging.isAutoInitEnabled = true
            messaging.token.addOnSuccessListener { current ->
                if (!SlipstreamWake.isValidFcmToken(current)) return@addOnSuccessListener
                val stored = prefs(ctx).getString(KEY_TOKEN, null)
                if (stored != current) {
                    onNewToken(ctx, current)
                } else if (needsPcSync(ctx)) {
                    SlipstreamPushSyncWorker.enqueue(ctx, replace = false)
                }
            }
        } catch (_: RuntimeException) {
            // Play services temporarily unavailable; ensureRegistered / next app start handles it.
        }
    }

    /** FCM rotated the token: fetch a new relay ticket and sync to the PC via WorkManager. */
    fun onNewToken(ctx: Context, token: String) {
        if (!firebaseReady) return
        val app = ctx.applicationContext
        prefs(app).edit()
            .putString(KEY_TOKEN, token)
            .remove(KEY_TICKET)
            .remove(KEY_TICKET_FOR)
            .remove(KEY_SYNCED)
            .apply()
        lastCheckMs = 0L
        if (SecureStore(app).hasPairing()) SlipstreamPushRegisterWorker.enqueue(app, replace = true)
    }

    /**
     * Called on every app resume and when notification permission may have changed: retries a
     * registration that failed earlier (WorkManager keeps one already queued) and sends or
     * withdraws the PC's copy as needed.
     */
    fun onNotificationsMayHaveChanged(ctx: Context) {
        if (!firebaseReady) return
        val app = ctx.applicationContext
        lastCheckMs = 0L
        if (SecureStore(app).hasPairing()) ensureRegistered(app)
    }

    /** Called on unpair or PC revocation: cancel pending push work and clear PC-bound sync state. */
    fun onUnpaired(ctx: Context) {
        val app = ctx.applicationContext
        SlipstreamPushRegisterWorker.cancel(app)
        SlipstreamPushSyncWorker.cancel(app)
        prefs(app).edit()
            .remove(KEY_SYNCED)
            .remove(KEY_PC_VERSION)
            .remove(KEY_DEVICE_ID)
            .apply()
        lastCheckMs = 0L
    }

    internal fun storeToken(ctx: Context, token: String) {
        val sp = prefs(ctx)
        if (sp.getString(KEY_TOKEN, null) != token) {
            sp.edit()
                .putString(KEY_TOKEN, token)
                .remove(KEY_TICKET)
                .remove(KEY_TICKET_FOR)
                .remove(KEY_SYNCED)
                .apply()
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

    internal fun needsPcSync(ctx: Context): Boolean {
        val sp = prefs(ctx)
        return shouldSyncPushRegistration(
            firebaseReady = firebaseReady,
            pcVersion = sp.getInt(KEY_PC_VERSION, -1),
            deviceId = sp.getString(KEY_DEVICE_ID, null),
            desired = desiredRegistration(ctx),
            syncedKey = sp.getString(KEY_SYNCED, null),
        )
    }

    /** This phone is one of the user's devices now; its registration is part of its own entry in their list. */
    internal fun onJoined(ctx: Context, deviceId: String) {
        val sp = prefs(ctx)
        if (sp.getString(KEY_DEVICE_ID, null) != deviceId || sp.getInt(KEY_PC_VERSION, -1) != SlipstreamWake.PROTOCOL_VERSION) {
            sp.edit().putString(KEY_DEVICE_ID, deviceId).putInt(KEY_PC_VERSION, SlipstreamWake.PROTOCOL_VERSION).remove(KEY_SYNCED).apply()
        }
        ensureRegistered(ctx)
    }

    /**
     * The registration for the own entry. Only switched-off notifications withdraw it; while a new
     * token or ticket is still on its way the entry keeps [current].
     */
    internal fun memberPush(ctx: Context, current: MemberPush?): MemberPush? {
        if (!firebaseReady) return current
        if (!NotificationManagerCompat.from(ctx).areNotificationsEnabled()) return null
        val wanted = desiredRegistration(ctx) ?: return current
        if (current?.fcm_token == wanted.fcm_token && current.ticket == wanted.ticket) return current
        return MemberPush(wanted.fcm_token, wanted.ticket, System.currentTimeMillis() / 1000)
    }

    /** A computer has the own entry with [push], and passes it on to the others. */
    internal fun onDevicesTold(ctx: Context, push: MemberPush?) {
        if (!firebaseReady) return
        val sp = prefs(ctx)
        val desired = desiredRegistration(ctx)
        if (desired?.fcm_token != push?.fcm_token || desired?.ticket != push?.ticket) return
        val key = desired?.let { SlipstreamWake.registrationKey(sp.getString(KEY_DEVICE_ID, null), it) }
        if (sp.getString(KEY_SYNCED, null) == key) return
        sp.edit().apply { if (key == null) remove(KEY_SYNCED) else putString(KEY_SYNCED, key) }.apply()
        if (key != null) setProblem(ctx, null)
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
     * changed registration, or withdraw it. Never throws; failures retry via [SlipstreamPushSyncWorker]
     * or on a later LAN contact.
     */
    fun syncIfNeeded(
        ctx: Context,
        client: LanClient,
        pcVersion: Int? = null,
        deviceId: String? = null,
        pcHasRegistration: Boolean? = null,
    ) {
        if (!firebaseReady || client.computerId != null) return
        val sp = prefs(ctx)
        if (pcVersion != null || deviceId != null || pcHasRegistration != null) {
            val synced = sp.getString(KEY_SYNCED, null)
            val keep = syncedKeyAfterHello(synced, pcHasRegistration)
            if (keep != synced) Log.i(TAG, "sync: PC has no push registration for this phone, sending it again")
            sp.edit().apply {
                pcVersion?.let { putInt(KEY_PC_VERSION, it) }
                deviceId?.takeIf { it.isNotEmpty() }?.let { putString(KEY_DEVICE_ID, it) }
                if (keep == null) remove(KEY_SYNCED)
            }.apply()
            if (pcHasRegistration == false && desiredRegistration(ctx) == null) {
                // Nothing to send yet (no relay ticket, or notifications off): say why, and make
                // sure a registration is under way.
                val notifOn = NotificationManagerCompat.from(ctx).areNotificationsEnabled()
                Log.i(TAG, "sync: PC has no push registration; this phone has none to send (notifications on=$notifOn)")
                if (notifOn) ensureRegistered(ctx)
            }
        } else {
            val now = SystemClock.elapsedRealtime()
            if (lastCheckMs != 0L && now - lastCheckMs < CHECK_INTERVAL_MS) return
            lastCheckMs = now
        }
        syncNow(ctx, client)
    }

    internal fun syncNow(ctx: Context, client: LanClient): SyncOutcome {
        if (!firebaseReady) return SyncOutcome.SYNCED
        if (client.computerId != null) return try {
            YourDevices.exchange(ctx, client)
            SyncOutcome.SYNCED
        } catch (e: LanRevoked) {
            throw e
        } catch (_: IOException) {
            SyncOutcome.RETRY
        }
        val sp = prefs(ctx)
        val pcVer = sp.getInt(KEY_PC_VERSION, -1)
        if (pcVer in 0 until SlipstreamWake.PROTOCOL_VERSION) return SyncOutcome.UNSUPPORTED
        val id = sp.getString(KEY_DEVICE_ID, null)
        val desired = desiredRegistration(ctx)
        val synced = sp.getString(KEY_SYNCED, null)
        if (!shouldSyncPushRegistration(firebaseReady, pcVer, id, desired, synced)) {
            if (desired != null && synced == null) Log.w(TAG, "sync: not sent (PC push wake version $pcVer)")
            return SyncOutcome.SYNCED
        }
        Log.i(TAG, "sync: sending the registration to the PC (${if (desired == null) "withdraw" else "store"})")
        val key = SlipstreamWake.registrationKey(id, desired)
        return try {
            if (client.setPushRegistration(desired)) {
                sp.edit().apply { if (desired == null) remove(KEY_SYNCED) else putString(KEY_SYNCED, key) }.apply()
                if (desired == null) {
                    Log.i(TAG, "sync: registration withdrawn from the PC (notifications off)")
                } else {
                    Log.i(TAG, "sync: registration stored on the PC; push wake active")
                    setProblem(ctx, null)
                }
                SyncOutcome.SYNCED
            } else {
                Log.w(TAG, "sync: the PC's Slipstream doesn't support push wake (HTTP 404)")
                sp.edit().putInt(KEY_PC_VERSION, 0).apply()
                setProblem(ctx, "your PC's Slipstream is too old for push wake; update it")
                SyncOutcome.UNSUPPORTED
            }
        } catch (e: LanRevoked) {
            throw e
        } catch (e: IOException) {
            Log.w(TAG, "sync: registration not sent to the PC (${e.javaClass.simpleName}: ${e.message?.take(80)}); will retry")
            if (desired != null) setProblem(ctx, "couldn't send the registration to your PC (${e.message?.take(60) ?: e.javaClass.simpleName})")
            SyncOutcome.RETRY
        } catch (e: RuntimeException) {
            Log.w(TAG, "sync: registration not sent to the PC (${e.javaClass.simpleName}); will retry")
            SyncOutcome.RETRY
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
        val retryOrFail = { if (runAttemptCount < MAX_ATTEMPTS) Result.retry() else Result.failure() }
        Log.i(TAG, "register: getting the FCM token (attempt ${runAttemptCount + 1})")
        val token = try {
            val messaging = FirebaseMessaging.getInstance()
            messaging.isAutoInitEnabled = true
            Tasks.await(messaging.token, 30, TimeUnit.SECONDS)
        } catch (e: Exception) {
            // No Google Play services, or not reachable yet: a few retries, then degrade to app-open receive.
            val why = (e.cause ?: e).let { c -> c.message?.take(60) ?: c.javaClass.simpleName }
            Log.w(TAG, "register: no FCM token ($why); will retry")
            SlipstreamPush.setProblem(ctx, "couldn't get a Firebase token ($why)")
            return@withContext retryOrFail()
        }
        if (!SlipstreamWake.isValidFcmToken(token)) {
            Log.w(TAG, "register: FCM returned an unusable token")
            SlipstreamPush.setProblem(ctx, "Firebase returned an unusable token")
            return@withContext Result.failure()
        }
        SlipstreamPush.storeToken(ctx, token)
        if (!SlipstreamPush.hasTicketFor(ctx, token)) {
            Log.i(TAG, "register: requesting a relay ticket")
            when (val r = requestTicket(relay, token)) {
                is TicketResult.Ok -> {
                    Log.i(TAG, "register: relay ticket received")
                    SlipstreamPush.storeTicket(ctx, token, r.ticket)
                    SlipstreamPush.setProblem(ctx, null)
                }
                is TicketResult.Failed -> {
                    Log.w(TAG, "register: relay refused (${r.problem})${if (r.retry) "; will retry" else ""}")
                    SlipstreamPush.setProblem(ctx, r.problem)
                    return@withContext if (r.retry) retryOrFail() else Result.failure()
                }
            }
        }
        // Deliver the newly obtained (or rotated) registration to the paired PC on home Wi-Fi.
        if (SecureStore(ctx).hasPairing() && SlipstreamPush.needsPcSync(ctx)) {
            Log.i(TAG, "register: scheduling LAN sync to the PC")
            SlipstreamPushSyncWorker.enqueue(ctx, replace = true)
        } else if (SlipstreamPush.desiredRegistration(ctx) == null) {
            Log.i(TAG, "register: notifications are off, nothing sent to the PC")
        }
        Result.success()
    }

    private sealed interface TicketResult {
        data class Ok(val ticket: String) : TicketResult
        /** [problem] is shown in Settings; [retry] = worth retrying with backoff. */
        data class Failed(val problem: String, val retry: Boolean) : TicketResult
    }

    private fun requestTicket(relay: String, token: String): TicketResult {
        val body = SlipstreamWake.registerRequestBody(token).toByteArray(Charsets.UTF_8)
        val unreachable = { e: IOException ->
            TicketResult.Failed("couldn't reach the wake relay (${e.javaClass.simpleName})", retry = true)
        }
        val conn = try {
            URL("$relay/v1/register").openConnection() as HttpURLConnection
        } catch (e: IOException) {
            return unreachable(e)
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
                    SlipstreamWake.parseTicket(text)?.let { TicketResult.Ok(it) }
                        ?: TicketResult.Failed("the wake relay sent an unusable reply", retry = true)
                }
                else -> {
                    val err = try {
                        conn.errorStream?.use { it.readBytes().toString(Charsets.UTF_8) }
                            ?.let { Regex("\"error\"\\s*:\\s*\"([a-z_]{1,40})\"").find(it)?.groupValues?.get(1) }
                    } catch (_: IOException) {
                        null
                    }
                    // 400/403/404: this token can't get a ticket; retrying won't help until it rotates.
                    TicketResult.Failed(relayRegistrationProblem(code, err), retry = code !in setOf(400, 403, 404))
                }
            }
        } catch (e: IOException) {
            unreachable(e)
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

        fun cancel(ctx: Context) {
            WorkManager.getInstance(ctx).cancelUniqueWork(WORK)
        }
    }
}

/**
 * Constraint-based WorkManager job that sends a new, rotated, or withdrawn FCM push registration
 * to the paired PC (`PUT` / `DELETE /lan/v1/push`) over home Wi-Fi/Ethernet. When the PC is
 * offline during an FCM token refresh, WorkManager retries later with exponential backoff instead
 * of running a background service.
 */
class SlipstreamPushSyncWorker(context: Context, params: WorkerParameters) : CoroutineWorker(context, params) {
    override suspend fun doWork(): Result = withContext(Dispatchers.IO) {
        val ctx = applicationContext
        if (!SlipstreamPush.isAvailable || !SecureStore(ctx).hasPairing()) return@withContext Result.success()
        if (!SlipstreamPush.needsPcSync(ctx)) return@withContext Result.success()
        if (!Device.onLocalNetwork(ctx)) {
            Log.i(TAG, "sync: not on Wi-Fi/Ethernet; will retry")
            return@withContext Result.retry()
        }

        val lan = try {
            LanSession.obtain(ctx)
        } catch (e: LanRevoked) {
            RevocationHandler.handleRevoked(ctx, e)
            return@withContext Result.success()
        } ?: run {
            Log.i(TAG, "sync: PC not found on this network; will retry")
            return@withContext if (runAttemptCount < MAX_ATTEMPTS) Result.retry() else Result.failure()
        }

        return@withContext try {
            when (SlipstreamPush.syncNow(ctx, lan)) {
                SlipstreamPush.SyncOutcome.SYNCED,
                SlipstreamPush.SyncOutcome.UNSUPPORTED -> Result.success()
                SlipstreamPush.SyncOutcome.RETRY -> {
                    LanSession.invalidate(lan)
                    if (runAttemptCount < MAX_ATTEMPTS) Result.retry() else Result.failure()
                }
            }
        } catch (e: LanRevoked) {
            RevocationHandler.handleRevoked(ctx, e)
            Result.success()
        }
    }

    companion object {
        private const val TAG = "SlipstreamPush"
        private const val WORK = "slipstream-push-sync"
        private const val MAX_ATTEMPTS = 12

        fun enqueue(ctx: Context, replace: Boolean) {
            WorkManager.getInstance(ctx).enqueueUniqueWork(
                WORK,
                if (replace) ExistingWorkPolicy.REPLACE else ExistingWorkPolicy.KEEP,
                OneTimeWorkRequestBuilder<SlipstreamPushSyncWorker>()
                    .setConstraints(Device.localNetworkConstraints())
                    .setBackoffCriteria(BackoffPolicy.EXPONENTIAL, 1, TimeUnit.MINUTES)
                    .build(),
            )
        }

        fun cancel(ctx: Context) {
            WorkManager.getInstance(ctx).cancelUniqueWork(WORK)
        }
    }
}

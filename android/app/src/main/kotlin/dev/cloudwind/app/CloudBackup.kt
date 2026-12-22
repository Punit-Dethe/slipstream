package dev.cloudwind.app

import android.annotation.SuppressLint
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.net.ConnectivityManager
import android.net.Network
import android.os.SystemClock
import android.util.Log
import androidx.work.BackoffPolicy
import androidx.work.Constraints
import androidx.work.CoroutineWorker
import androidx.work.ExistingWorkPolicy
import androidx.work.ForegroundInfo
import androidx.work.NetworkType
import androidx.work.OneTimeWorkRequestBuilder
import androidx.work.OutOfQuotaPolicy
import androidx.work.WorkManager
import androidx.work.WorkerParameters
import dev.cloudwind.core.CloudDevices
import dev.cloudwind.core.CloudEngine
import dev.cloudwind.core.CloudException
import dev.cloudwind.core.CloudException.Reason
import dev.cloudwind.core.CloudFiles
import dev.cloudwind.core.CloudHttp
import dev.cloudwind.core.CloudHub
import dev.cloudwind.core.HubConnector
import dev.cloudwind.core.CloudSchedule
import dev.cloudwind.core.CloudSecrets
import dev.cloudwind.core.CloudStatus
import dev.cloudwind.core.DeviceList
import dev.cloudwind.core.DriveAccess
import dev.cloudwind.core.DriveAccount
import dev.cloudwind.core.DriveStore
import dev.cloudwind.core.GoogleHttp
import dev.cloudwind.core.LanRevoked
import dev.cloudwind.core.LibraryArchive
import dev.cloudwind.core.Stamps
import dev.cloudwind.core.exchangeMembers
import java.io.File
import java.io.IOException
import java.io.OutputStream
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.channels.awaitClose
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.callbackFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.drop
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull

/** Warning shown before switching to a different Google account (docs/ACCOUNT_AND_ALL.md §3). */
data class PendingAccountSwitch(
    val fromEmail: String,
    val toEmail: String,
    val toAccountId: String,
    val deviceNames: List<String>,
    val unsentCount: Int,
)

/** The cloud backup as the screen shows it. */
data class CloudState(
    /** Why this phone cannot use it. */
    val missing: String? = null,
    /** The signed-in account. */
    val email: String? = null,
    val status: String = "",
    val busy: Boolean = false,
    val signInAgain: Boolean = false,
    /** Changes and files that are not in the cloud yet. */
    val waiting: Int = 0,
    /** Every computer has signed in as well, so what is in the cloud has reached them all. */
    val everywhere: Boolean = false,
    /** Moves when other files or pictures are in the cloud. */
    val files: Long = 0,
    /** Non-null when the user signed in to a different Google account and must confirm or cancel. */
    val pendingSwitch: PendingAccountSwitch? = null,
)

/**
 * The collections in the user's own Google Drive (docs/CLOUD.md): signing in, and when to look and
 * to upload. The work itself is done by [CloudEngine] and [CloudDevices]. Nothing of this exists
 * until the user signs in, and nothing runs while the app is closed except one job that finishes
 * what was begun.
 */
internal class CloudBackup(
    private val ctx: Context,
    private val google: GoogleAccess = PlayAccess(ctx),
    private val schedule: CloudSchedule = CloudSchedule(SystemClock::elapsedRealtime),
    private val connect: () -> CloudHttp = ::GoogleHttp,
    private val hubUrl: String = BuildConfig.SLIPSTREAM_HUB_URL,
    private val hubConnector: HubConnector? = null,
) {
    private val secure = SecureStore(ctx)
    private val dir = File(ctx.filesDir, "cloud")
    private val changing = Mutex()
    private val opening = Any()
    private val nudges = Channel<Unit>(Channel.CONFLATED)
    private val sessions = MutableStateFlow<Session?>(null)
    private var session: Session?
        get() = sessions.value
        set(value) { sessions.value = value }
    private val rotation = Any()
    private val _hubOnline = MutableStateFlow<Set<String>?>(null)
    val hubOnline: StateFlow<Set<String>?> = _hubOnline
    /** The list of devices that the last pass has published. */
    @Volatile private var told: String? = null
    private val _state = MutableStateFlow(CloudState(email = if (secure.hasCloud()) secure.loadCloud()?.second else null))
    val state: StateFlow<CloudState> = _state
    private val _joined = MutableSharedFlow<String>(extraBufferCapacity = 1)
    val joined = _joined
    private class PendingAuth(val account: DriveAccount, val token: String)
    @Volatile private var pendingAuth: PendingAuth? = null

    val signedIn: Boolean get() = session != null || secure.hasCloud()

    private val secrets = object : CloudSecrets {
        override fun seal(text: String) = secure.encrypt(text.toByteArray())
        override fun open(sealed: String) = secure.decrypt(sealed)?.toString(Charsets.UTF_8)
    }

    /** One signed-in account until it is signed out. */
    private inner class Session(account: DriveAccount, val access: Access) : CloudFiles {
        private val db = ShelfDb(ctx)
        val drive = drive(access)
        @Volatile var ended = false
        val engine = CloudEngine(db, db.library, drive, this, dir, YourDevices.current(ctx)?.own.orEmpty()).also { it.open(account.id) }
        val devices = CloudDevices(db, drive, secrets, YourDevices.keeper(ctx), dir, HubClock::now)
        val hub = YourDevices.current(ctx)?.own?.let { own ->
            if (hubConnector == null) CloudHub.create(hubUrl, own, db, drive, engine, db.library)
            else CloudHub.create(hubUrl, own, db, drive, engine, db.library, connector = hubConnector)
        }

        fun correctClock(offset: Long) {
            if (HubClock.offset == offset) return
            val before = HubClock.offset
            HubClock.keep(ctx, offset)
            if (offset < before) {
                val now = HubClock.now()
                db.library.correctClock(now)
                YourDevices.correctClock(ctx, now)
            }
        }

        override fun here(): Map<String, File> =
            ShelfCache.contents(ctx) + db.library.originals().associate { it.sha256 to File(it.path) }.filterValues(File::isFile)

        override fun thumbnail(file: File, mime: String?, limit: Int) = ShelfCache.small(file, mime, limit)
        override val releases: Boolean get() = YourDevices.current(ctx)?.computers.orEmpty().all { devices.knows(it.id) }

        override fun confirmed(sha256: String) {
            val original = db.library.original(sha256) ?: return
            db.library.confirmed(sha256)
            ShelfCache.adoptOriginal(ctx, original)
        }
    }

    private inner class Access(private val email: String?, private var token: String? = null) : DriveAccess {
        @Synchronized override fun token(rejected: String?): String {
            if (rejected == null) token?.let { return it } else google.forget(rejected)
            return google.authorize(email).token?.also { token = it } ?: throw CloudException(Reason.SIGN_IN)
        }

        @Synchronized fun forget() { token?.let(google::forget) }
    }

    private fun drive(access: DriveAccess) = DriveStore(ShelfDb(ctx), connect(), access, secrets)

    private fun session(): Session? = session ?: synchronized(opening) {
        session ?: secure.loadCloud()?.takeIf { YourDevices.current(ctx) != null }
            ?.let { (id, email) -> Session(DriveAccount(id, email), Access(email)).also { session = it } }
    }

    @Volatile private var joinedAt: Long? = null

    /** The computers need a moment to read that this phone has joined. Until then they answer with its earlier removal. */
    val justJoined: Boolean get() = joinedAt?.let { SystemClock.elapsedRealtime() - it < JOINING_MS } == true

    // ==================== Signing in and out ====================

    /** Explains it when this phone cannot sign in. */
    suspend fun check() = withContext(Dispatchers.IO) { google.missing.let { missing -> _state.update { it.copy(missing = missing) } } }

    /** Returns the screen of Google that the user has to see, if any; its outcome goes to [answer]. */
    suspend fun signIn(switchAccount: Boolean = false): PendingIntent? =
        signIn { google.authorize(if (switchAccount) null else _state.value.email) }

    suspend fun answer(data: Intent?) { signIn { google.answer(data) } }

    private suspend fun signIn(ask: () -> Grant): PendingIntent? = changing.withLock {
        withContext(Dispatchers.IO) {
            // An earlier failure to connect says nothing any more; what the user has to do about Google stays.
            _state.update { it.copy(busy = true, status = if (it.status != TRY_AGAIN) it.status else if (it.signInAgain) SIGN_IN_AGAIN else "") }
            var screen: PendingIntent? = null
            try {
                val grant = ask()
                screen = grant.ask
                if (grant.token != null) begin(grant.token)
            } catch (e: IOException) {
                val offline = e !is CloudException && message(e) == OFFLINE
                _state.update { it.copy(status = if (offline) TRY_AGAIN else message(e)) }
            } finally {
                _state.update { it.copy(busy = screen != null) }
            }
            screen
        }
    }

    private fun begin(token: String) {
        val access = Access(null, token)
        val probe = drive(access)
        val account = try { probe.account() } finally { probe.close() }
        val last = secure.lastCloud()
        if (last != null && last.first != account.id) {
            // Section 3: different Google account -> show warning first, change nothing until confirmed.
            val currentGroup = YourDevices.current(ctx)
            val otherDevices = currentGroup?.devices.orEmpty().filter { it.id != currentGroup?.own }.map { it.name.v }
            pendingAuth = PendingAuth(account, token)
            _state.update {
                it.copy(
                    busy = false,
                    pendingSwitch = PendingAccountSwitch(
                        fromEmail = last.second,
                        toEmail = account.email,
                        toAccountId = account.id,
                        deviceNames = otherDevices,
                        unsentCount = ShelfDb(ctx).unsentCount,
                    ),
                )
            }
            return
        }
        startAccount(account, token)
    }

    private fun startAccount(account: DriveAccount, token: String) {
        joinedAt = SystemClock.elapsedRealtime()
        YourDevices.begin(ctx)
        end()
        if (secure.loadCloud()?.first != account.id) synchronized(rotation) { secure.hubRotation(null) }
        if (!secure.saveCloud(account.id to account.email)) throw IOException("Couldn't save the account")
        val next = Session(account, Access(account.email, token))
        next.devices.signedIn(secure.lastRemoval())
        session = next
        _state.update { CloudState(it.missing, account.email, busy = true) }
        schedule.watch()
        ask()
    }

    /** Cancels a pending account switch without changing anything (docs/ACCOUNT_AND_ALL.md §3). */
    suspend fun cancelAccountSwitch() = changing.withLock {
        withContext(Dispatchers.IO) {
            pendingAuth?.let { google.forget(it.token) }
            pendingAuth = null
            _state.update { it.copy(pendingSwitch = null) }
        }
    }

    /**
     * Completes a confirmed account switch (docs/ACCOUNT_AND_ALL.md §3):
     * 1. Stop in-flight transfers.
     * 2. Optionally save a backup copy first (aborting without wiping on failure).
     * 3. Leave the old device group (publish signed removal to old Drive & LAN, clear old Google access).
     * 4. Wipe library, files, thumbnails, Drive bookkeeping, hub state, device-group records (preserving non-data settings).
     * 5. Join the new account fresh.
     *
     * Returns the saved backup file name (if [saveCopy] was true), or null.
     */
    suspend fun confirmAccountSwitch(
        saveCopy: Boolean,
        exportStream: (() -> OutputStream)? = null,
    ): String? = changing.withLock {
        withContext(Dispatchers.IO) {
            val pending = pendingAuth ?: return@withContext null
            _state.update { it.copy(busy = true, status = "Switching account…") }
            val oldSession = session()
            // 1. Stop transfers before saving the copy and wiping.
            oldSession?.ended = true
            oldSession?.hub?.disconnect()
            cancelWork(ctx)
            OutboxScheduler.cancel(ctx)
            SendScheduler.cancel(ctx)
            InstantReceiveService.stop(ctx)
            SlipstreamWakeService.stop(ctx)

            // 2. Save a copy first (if checked). Abort without wiping if saving fails.
            var savedName: String? = null
            if (saveCopy) {
                try {
                    if (exportStream != null) {
                        exportStream().use { out ->
                            LibraryArchive.export(ShelfDb(ctx), ShelfCache.localFilesForArchive(ctx), out)
                        }
                        savedName = "slipstream-backup.zip"
                    } else {
                        savedName = ShelfCache.exportBackupCopyToDownloads(ctx).first
                    }
                } catch (e: Exception) {
                    oldSession?.ended = false
                    ask()
                    _state.update { it.copy(busy = false, status = e.message ?: "Couldn't save a backup copy.") }
                    throw if (e is IOException) e else IOException(e.message ?: "Couldn't save a backup copy", e)
                }
            }

            // 3. Leave the old group (publish signed removal to old Drive & LAN while access remains).
            val oldGroup = YourDevices.current(ctx)
            val farewell = oldGroup?.let { YourDevices.remove(ctx, it.own) }
            val removalMillis = farewell?.ownRecord?.removed?.let { Stamps.clock(it.t)?.millis } ?: 0L
            if (farewell != null) {
                // Use a fresh Drive handle on old credentials because oldSession was stopped above.
                if (oldSession != null) {
                    val leaveDrive = drive(oldSession.access)
                    try {
                        CloudDevices(ShelfDb(ctx), leaveDrive, secrets, YourDevices.keeper(ctx), dir, HubClock::now).leave(farewell)
                    } catch (e: IOException) {
                        Log.d(TAG, "leave old drive: ${e.javaClass.simpleName}")
                    } finally {
                        leaveDrive.close()
                    }
                }
                try {
                    DeviceLinks.eachReachable(ctx) { lan ->
                        try {
                            lan.exchangeMembers(farewell.records)
                        } catch (_: LanRevoked) {
                            // Computer already knows.
                        } catch (_: IOException) {
                            // Others will relay.
                        }
                        true
                    }
                } catch (_: LanRevoked) {
                    // Already removed.
                }
            }
            oldSession?.drive?.close()
            oldSession?.hub?.forget()
            oldSession?.access?.forget()
            session = null

            // 4. Wipe library, files, thumbnails, Drive bookkeeping, hub state, device-group records.
            // Keep last_cloud_account until all local data is wiped, so a crash mid-wipe still triggers
            // the switch flow rather than combining Account A's leftover data into Account B.
            DeviceLinks.reset()
            LanSession.reset()
            YourDevices.clear(ctx, removalMillis)
            synchronized(rotation) { secure.hubRotation(null) }
            SlipstreamPush.onUnpaired(ctx)
            SendQueue.clearAll(ctx)
            OutboxStore(ctx).clearAll(ctx)
            ShelfDb(ctx).clearAll()
            ShelfCache.clearAll(ctx)
            dir.listFiles()?.forEach { it.delete() }
            HubClock.keep(ctx, 0)
            Settings(ctx).clearConnectionState()
            secure.saveLastCloud(null)

            // 5. Join the new account fresh.
            pendingAuth = null
            startAccount(pending.account, pending.token)
            savedName
        }
    }

    /** Signs out. With [deleteBackup], removes all Slipstream files from Google Drive first (docs/ACCOUNT_AND_ALL.md §4). */
    suspend fun signOut(deleteBackup: Boolean = false) = changing.withLock {
        withContext(Dispatchers.IO) {
            val last = session()
            _state.update { it.copy(busy = true) }
            if (deleteBackup && last != null) {
                last.ended = true
                last.hub?.disconnect()
                cancelWork(ctx)
                try {
                    last.engine.deleteAllFromDrive()
                } catch (e: IOException) {
                    last.ended = false
                    ask()
                    _state.update { it.copy(busy = false, status = message(e)) }
                    throw e
                }
            }
            secure.saveCloud(null)
            session = null
            last?.ended = true
            last?.hub?.disconnect()
            synchronized(rotation) { secure.hubRotation(null) }
            cancelWork(ctx)
            // Without a connection the last introduction stays there.
            if (!deleteBackup) {
                try { last?.devices?.withdraw() } catch (e: IOException) { Log.d(TAG, "not withdrawn: ${e.javaClass.simpleName}") }
            }
            last?.drive?.close()
            last?.hub?.forget()
            last?.access?.forget()
            HubClock.keep(ctx, 0)
            _state.update { CloudState(it.missing) }
        }
    }

    /** This phone leaves the user's devices; [farewell] has its signed removal, which others may only find in the cloud. */
    internal fun leave(farewell: DeviceList) {
        try { session()?.devices?.leave(farewell) } catch (e: IOException) { Log.d(TAG, "not told: ${e.javaClass.simpleName}") }
    }

    /** Without the devices there is no account either. The credentials are gone already. */
    internal fun dropped() {
        val last = session
        end()
        last?.hub?.forget()
        last?.access?.forget()
        HubClock.keep(ctx, 0)
        cancelWork(ctx)
        _state.update { CloudState(it.missing) }
    }

    private fun end() {
        session?.let {
            it.ended = true
            it.hub?.disconnect()
            it.drive.close()
        }
        session = null
    }

    // ==================== When ====================

    fun ask() {
        schedule.ask()
        nudges.trySend(Unit)
    }

    /** Follows the cloud while the app is on screen, and leaves what is unfinished to a job of the system. */
    suspend fun follow() = coroutineScope {
        if (hubUrl.isNotBlank()) launch {
            combine(sessions, _state) { current, state -> current.takeUnless { state.signInAgain } }
                .distinctUntilChanged().collectLatest { current ->
                    val hub = current?.hub ?: return@collectLatest
                    coroutineScope {
                        launch {
                            combine(hub.presence, DataChangeBus.devicesVersion) { presence, _ ->
                                if (!presence.connected) null
                                else YourDevices.current(ctx)?.devices.orEmpty().mapNotNullTo(HashSet()) { device ->
                                    device.id.takeIf(presence::online)
                                }
                            }.collect {
                                _hubOnline.value = it
                                nudges.trySend(Unit)
                            }
                        }
                        try {
                            hub.follow(networkChanges(), look = { keys ->
                                if (keys.isEmpty()) ask()
                                else {
                                    schedule.hint(keys)
                                    nudges.trySend(Unit)
                                }
                            }, time = current::correctClock, relay = {
                                schedule.relayIn(it)
                                nudges.trySend(Unit)
                            })
                        } finally {
                            _hubOnline.value = null
                        }
                    }
                }
        }
        launch {
            DataChangeBus.localEdits.drop(1).collect {
                schedule.edited()
                session?.hub?.edited()
                nudges.trySend(Unit)
            }
        }
        launch {
            DataChangeBus.devicesVersion.drop(1).collect {
                if (YourDevices.current(ctx)?.digest != told) schedule.edited()
                nudges.trySend(Unit)
            }
        }
        launch { DeviceLinks.online.drop(1).collect { nudges.trySend(Unit) } }
        // The hub notices this too, but only once there is one.
        launch { networkChanges().drop(1).collect { if (it != -1L) ask() } }
        launch {
            // At once, without waiting for a request that is on its way.
            try { awaitCancellation() } finally {
                if (signedIn && !_state.value.signInAgain && (schedule.unsaved || _state.value.waiting > 0)) finishLater(ctx)
                withContext(NonCancellable + Dispatchers.IO) { session?.drive?.rest() }
            }
        }
        var files: Job? = null
        var again = false
        schedule.ask()
        while (true) {
            val current = if (_state.value.signInAgain) null else withContext(Dispatchers.IO) { session() }
            val wait = current?.let { schedule.due(allConnected(), it.hub?.presence?.value?.connected == true) }
            when {
                wait == null || wait > 0 -> pause(wait, current)
                withContext(Dispatchers.IO) { pass(current, foreground = true) { !isActive } } == null -> {
                    // Files take their time; meanwhile changes still go up.
                    again = true
                    if (files?.isActive != true) files = launch {
                        while (again) {
                            again = false
                            if (withContext(Dispatchers.IO) { send(current) { !isActive } } != null) break
                        }
                        nudges.trySend(Unit)
                    }
                }
            }
        }
    }

    private fun networkChanges() = callbackFlow {
        val manager = ctx.getSystemService(ConnectivityManager::class.java)
        val callback = object : ConnectivityManager.NetworkCallback() {
            override fun onAvailable(network: Network) { trySend(network.networkHandle) }
            override fun onLost(network: Network) { trySend(manager.activeNetwork?.networkHandle ?: -1L) }
        }
        val registered = runCatching { manager.registerDefaultNetworkCallback(callback) }.isSuccess
        trySend(manager.activeNetwork?.networkHandle ?: -1L)
        awaitClose { if (registered) runCatching { manager.unregisterNetworkCallback(callback) } }
    }.distinctUntilChanged()

    fun rotateHub() {
        if (session()?.hub == null) return
        synchronized(rotation) { secure.hubRotation(java.util.UUID.randomUUID().toString()) }
        ask()
    }

    /** Waits until something happens or [wait] is over, and lets go of connections that nobody uses. */
    private suspend fun pause(wait: Long?, current: Session?) {
        val first = minOf(wait ?: REST_MS, REST_MS)
        if (withTimeoutOrNull(first) { nudges.receive() } != null || wait == first) return
        withContext(Dispatchers.IO) { current?.drive?.rest() }
        if (wait == null) nudges.receive() else withTimeoutOrNull(wait - first) { nudges.receive() }
    }

    private fun allConnected(): Boolean {
        val computers = YourDevices.current(ctx)?.computers.orEmpty()
        return computers.isNotEmpty() && computers.all { it.id in DeviceLinks.online.value }
    }

    /** Finishes what was begun on screen. */
    internal fun finish(stop: () -> Boolean): IOException? {
        if (_state.value.signInAgain) return null
        val current = session() ?: return null
        return (pass(current, foreground = false, stop) ?: send(current, stop)).also { current.drive.rest() }
    }

    internal val waitsForUnmetered: Boolean
        get() = !_state.value.signInAgain && session?.engine?.status()?.metered == true

    /** Reads and tells everything but files. Returns why it failed. */
    private fun pass(current: Session, foreground: Boolean, stop: () -> Boolean): IOException? = guarded(current) {
        if (schedule.started()) _state.update { it.copy(status = SYNCING) }
        val until = { stop() || current.ended }
        YourDevices.refreshOwn(ctx)
        var failure: IOException? = null
        val result = current.engine.sync(until) {
            // The collections do not depend on it.
            try {
                current.devices.sync(until) { names ->
                    if (foreground && !stop() && !current.ended) _joined.tryEmit("${names.joinToString(", ")} joined your devices")
                }
                if (foreground) current.hub?.let { hub ->
                    val requested = synchronized(rotation) { secure.hubRotation() }
                    try {
                        hub.keys(requested != null, until)
                        if (requested != null) synchronized(rotation) {
                            if (secure.hubRotation() == requested) secure.hubRotation(null)
                        }
                    } catch (error: CloudException) {
                        if (error.reason in ONLY_THE_USER || error.reason == Reason.STOPPED) throw error
                        // Hub provisioning is retried on the next Drive look.
                    } catch (_: IOException) {
                        // Collections can still sync.
                    }
                }
            } catch (e: LanRevoked) { throw e } catch (e: IOException) { failure = e }
            schedule.looked(current.engine::hasObject)
        }
        told = YourDevices.current(ctx)?.digest
        failure?.let { throw it }
        val db = ShelfDb(ctx)
        if (YourDevices.current(ctx)?.reachable.isNullOrEmpty()) db.lastSyncedAtMs = System.currentTimeMillis()
        db.library.takeAbandonedOriginals().forEach { File(it.path).delete() }
        schedule.succeeded(result.wakeIn())
        done(current, result)
    }

    private fun send(current: Session, stop: () -> Boolean): IOException? = guarded(current) {
        val result = current.engine.sendFiles({ unmetered(ctx) }) { stop() || current.ended }
        schedule.wake(result.wakeIn())
        done(current, result)
    }

    private fun CloudStatus.wakeIn() = wakeAt?.let { it - System.currentTimeMillis() }

    private fun done(current: Session, result: CloudStatus) {
        if (current.ended) return
        _state.update {
            it.copy(status = cloudStatusText(result), signInAgain = false, waiting = result.waiting, everywhere = current.releases,
                files = current.engine.count())
        }
    }

    private fun guarded(current: Session, work: () -> Unit): IOException? = try {
        work()
        null
    } catch (e: LanRevoked) {
        RevocationHandler.handleRevoked(ctx, e)
        e
    } catch (e: IOException) {
        schedule.failed()
        val reason = (e as? CloudException)?.reason
        if (!current.ended && reason != Reason.STOPPED) {
            val refused = (e as? CloudException)?.takeIf { it.status == 403 }
            if (refused != null) Log.w(TAG, "not synced: Drive refused with 403 ${refused.detail}")
            else Log.d(TAG, "not synced: ${reason ?: e.javaClass.simpleName}")
            _state.update { it.copy(status = message(e), signInAgain = reason in ONLY_THE_USER) }
        }
        e
    }

    // ==================== Files ====================

    /** Of [wanted], the files that are only in the cloud as far as this phone is concerned. */
    fun onlyThere(wanted: Collection<String>): Set<String> {
        val current = session() ?: return emptySet()
        val there = current.engine.stored()
        if (there.isEmpty()) return emptySet()
        val here = current.here().keys
        return wanted.filterTo(HashSet()) { it in there && it !in here }
    }

    fun has(sha256: String): Boolean = session()?.engine?.has(sha256) == true
    fun text(sha256: String): String? = session()?.engine?.text(sha256)

    fun thumbnail(sha256: String): ByteArray? = try {
        session()?.engine?.thumbnail(sha256)
    } catch (_: IOException) {
        null
    }

    /** Continues what is in [part]. */
    fun fetch(sha256: String, size: Long, part: File, stop: () -> Boolean) {
        val current = session() ?: throw CloudException(Reason.STOPPED)
        try {
            current.engine.fetch(sha256, size, part, { stop() || current.ended })
        } catch (e: CloudException) {
            if (e.reason in ONLY_THE_USER) _state.update { it.copy(status = message(e), signInAgain = true) }
            throw e
        }
    }

    companion object {
        private const val TAG = "SlipstreamCloud"
        private const val WORK = "slipstream-cloud"
        private const val LARGE = "slipstream-cloud-large"
        private const val REST_MS = 10_000L
        private const val JOINING_MS = 180_000L
        private const val TRY_AGAIN = "Connect to the internet and try again."
        private const val SIGN_IN_AGAIN = "Sign in again"
        private const val OFFLINE = "Waiting for an internet connection."
        internal const val SYNCING = "Syncing…"
        private val ONLY_THE_USER = setOf(Reason.SIGN_IN, Reason.PERMISSION, Reason.NOT_REGISTERED)

        @SuppressLint("StaticFieldLeak") // It holds the application.
        @Volatile private var instance: CloudBackup? = null

        fun of(context: Context): CloudBackup = instance ?: synchronized(this) {
            instance ?: CloudBackup(context.applicationContext).also { instance = it }
        }

        /** The instance if there is something signed in, without making one for nothing. */
        fun signedIn(context: Context): CloudBackup? = (instance ?: if (SecureStore(context).hasCloud()) of(context) else null)?.takeIf { it.signedIn }

        private fun unmetered(ctx: Context): Boolean = !ctx.getSystemService(ConnectivityManager::class.java).isActiveNetworkMetered

        private fun request(network: NetworkType) = OneTimeWorkRequestBuilder<CloudWorker>()
            .setConstraints(Constraints.Builder().setRequiredNetworkType(network).build())
            .setBackoffCriteria(BackoffPolicy.EXPONENTIAL, 30, TimeUnit.SECONDS)

        internal fun finishLater(ctx: Context) {
            WorkManager.getInstance(ctx).enqueueUniqueWork(
                // Whatever an earlier job was uploading continues where it stopped.
                WORK, ExistingWorkPolicy.REPLACE,
                request(NetworkType.CONNECTED).setExpedited(OutOfQuotaPolicy.RUN_AS_NON_EXPEDITED_WORK_REQUEST).build(),
            )
        }

        internal fun largeFilesLater(ctx: Context) {
            WorkManager.getInstance(ctx).enqueueUniqueWork(LARGE, ExistingWorkPolicy.KEEP, request(NetworkType.UNMETERED).build())
        }

        private fun cancelWork(ctx: Context) = WorkManager.getInstance(ctx).run {
            cancelUniqueWork(WORK)
            cancelUniqueWork(LARGE)
        }

        internal fun message(e: IOException): String = when ((e as? CloudException)?.reason) {
            null -> e.message?.takeIf { it.startsWith("Update Slipstream") || it.startsWith("Couldn't") } ?: OFFLINE
            Reason.SIGN_IN -> SIGN_IN_AGAIN
            Reason.PERMISSION -> "Allow Slipstream to access its files in Google Drive to turn on cloud backup."
            Reason.NOT_REGISTERED -> "This version of Slipstream isn't set up for Google sign-in yet."
            Reason.NO_SPACE -> "Google Drive is low on space."
            Reason.SIGN_IN_FAILED -> "Couldn't sign in with Google (code ${(e as CloudException).status}). Try again."
            else -> (e as CloudException).let { error ->
                when {
                    error.status == 429 || error.status == 403 && error.detail in RATE_LIMITS -> "Google Drive is busy. Slipstream will try again shortly."
                    error.status == 403 -> "Google Drive refused the request (403${error.detail?.let { " $it" }.orEmpty()})."
                    else -> "Google Drive is temporarily unavailable."
                }
            }
        }

        private val RATE_LIMITS = setOf("userRateLimitExceeded", "rateLimitExceeded")
    }
}

internal fun cloudStatusText(status: CloudStatus): String = when {
    status.unreadable -> "Some backup data couldn't be read."
    status.overLimit > 0 -> "${status.overLimit} over the backup limit"
    status.waiting > 0 && status.metered -> "${status.waiting} waiting for Wi-Fi"
    status.waiting > 0 -> "${status.waiting} waiting for backup"
    else -> "Up to date"
}

/** Finishes uploads after the app has left the screen. Large files continue where they stopped. */
class CloudWorker(context: Context, params: WorkerParameters) : CoroutineWorker(context, params) {
    override suspend fun getForegroundInfo(): ForegroundInfo = Notifications.foregroundProgress(
        applicationContext,
        TransferProgress(title = "Backing up to Google Drive…", text = "Your collections", indeterminate = true),
        id = Notifications.CLOUD_FG_ID,
        deferShort = true,
    )

    override suspend fun doWork(): Result = withContext(Dispatchers.IO) {
        val cloud = CloudBackup.signedIn(applicationContext) ?: return@withContext Result.success()
        val context = currentCoroutineContext()
        val failure = cloud.finish { !context.isActive }
        if (cloud.waitsForUnmetered) CloudBackup.largeFilesLater(applicationContext)
        when {
            failure == null || failure is LanRevoked || cloud.state.value.signInAgain -> Result.success()
            else -> Result.retry()
        }
    }
}

/** This phone's clock with the correction from the hub, which stays until the hub says otherwise or the user signs out. */
internal object HubClock {
    @Volatile var offset = 0L
        private set

    fun load(ctx: Context) { offset = Settings(ctx).clockOffset }

    fun keep(ctx: Context, millis: Long) {
        if (offset == millis) return
        offset = millis
        Settings(ctx).clockOffset = millis
    }

    fun now() = System.currentTimeMillis() + offset
}

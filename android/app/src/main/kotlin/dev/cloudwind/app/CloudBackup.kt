package dev.cloudwind.app

import dev.cloudwind.core.Explained
import dev.cloudwind.core.explain
import android.annotation.SuppressLint
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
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
import java.util.concurrent.locks.ReentrantReadWriteLock
import kotlin.concurrent.read
import kotlin.concurrent.write
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.channels.awaitClose
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.callbackFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.drop
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull

/** Warning shown before switching to a different Google account (docs/ACCOUNT_AND_ALL.md §3). */
data class PendingAccountSwitch(
    val fromEmail: String?,
    val toEmail: String,
    val toAccountId: String,
    val deviceNames: List<String>,
    val unsentCount: Int,
    val groupConflict: Boolean = false,
) { override fun toString() = "PendingAccountSwitch" }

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
    val deletionPending: Boolean = false,
    val paused: Boolean = false,
)

internal sealed interface GooglePrompt {
    data object Account : GooglePrompt
    class Consent(val intent: PendingIntent) : GooglePrompt
}

/**
 * The collections in the user's own Google Drive (docs/CLOUD.md): signing in, and when to look and
 * to upload. The work itself is done by [CloudEngine] and [CloudDevices].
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
    @Volatile private var groupHub: CloudHub? = null
    private var hubOwner: String? = null
    private val _hubOnline = MutableStateFlow<Set<String>?>(null)
    val hubOnline: StateFlow<Set<String>?> = _hubOnline
    /** The list of devices that the last pass has published. */
    @Volatile private var told: String? = null
    private fun savedState(missing: String? = null) = CloudState(
        missing = missing,
        email = secure.loadCloud()?.second,
        status = when {
            secure.pendingCloudDeletion() != null && !secure.hasCloud() -> "Sign in again to finish deleting the backup."
            secure.pendingCloudDeletion() != null -> RETRY_DELETE
            secure.cloudPaused() -> BACKUP_OFF
            else -> ""
        },
        deletionPending = secure.pendingCloudDeletion() != null,
        paused = secure.cloudPaused(),
    )
    private val _state = MutableStateFlow(savedState())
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

    private fun setAside(): Boolean = YourDevices.current(ctx)?.let { it.setAside(it.own) } == true

    private fun hubForGroup(): CloudHub? = synchronized(opening) {
        if (hubUrl.isBlank()) return@synchronized null
        val group = YourDevices.current(ctx) ?: return@synchronized null
        if (!secure.hasCloud() && session == null && group.accounts[group.own]?.v != null) YourDevices.account(ctx, null)
        if (hubOwner == group.own && groupHub != null) return@synchronized groupHub
        groupHub?.disconnect()
        val db = ShelfDb(ctx)
        CloudHub.group(hubUrl, group.own, db, db.library, hubConnector,
            engine = { session?.takeUnless { it.ended || !backupAllowed() || _state.value.signInAgain || setAside() }?.engine },
            devices = { YourDevices.current(ctx) },
            merge = { sender, exchange ->
                try { YourDevices.merge(ctx, sender, exchange) }
                catch (error: LanRevoked) { RevocationHandler.handleRevoked(ctx, error) }
            },
            keep = { YourDevices.keepKey(ctx, it) },
        ).also { groupHub = it; hubOwner = group.own }
    }

    private fun correctClock(offset: Long) {
        val before = HubClock.offset
        HubClock.keep(ctx, offset)
        val now = HubClock.now()
        if (offset < before) ShelfDb(ctx).library.correctClock(now)
        // The time of the phone itself may have been set as well.
        YourDevices.correctClock(ctx, now, if (offset < before) 0 else Stamps.MAX_AHEAD_MS)
    }

    /** One signed-in account until it is signed out. */
    private inner class Session(account: DriveAccount, val access: Access) : CloudFiles {
        private val db = ShelfDb(ctx)
        val drive = drive(access)
        @Volatile var ended = false
        val transfers = ReentrantReadWriteLock(true)
        val engine = CloudEngine(db, db.library, drive, this, dir, YourDevices.current(ctx)?.own.orEmpty()).also { it.open(account.id) }
        val devices = CloudDevices(db, drive, secrets, YourDevices.keeper(ctx), dir, HubClock::now)
        init { drive.onPublication { key -> groupHub?.published(key) } }

        fun stopTransfers() {
            ended = true
            transfers.write { /* Wait for transfers using this session to return. */ }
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

    private fun backupAllowed(): Boolean = !_state.value.deletionPending && !_state.value.paused

    private fun session(forAccountChange: Boolean = false): Session? {
        if (!forAccountChange && (!backupAllowed() || setAside())) return null
        return session ?: synchronized(opening) {
            session ?: secure.loadCloud()?.takeIf { forAccountChange || YourDevices.current(ctx) != null }?.let { (id, email) ->
                YourDevices.account(ctx, dev.cloudwind.core.groupAccountId(id))
                Session(DriveAccount(id, email), Access(email)).also { session = it }
            }
        }
    }

    @Volatile private var joinedAt: Long? = null

    /** The computers need a moment to read that this phone has joined. Until then they answer with its earlier removal. */
    val justJoined: Boolean get() = joinedAt?.let { SystemClock.elapsedRealtime() - it < JOINING_MS } == true

    // ==================== Signing in and out ====================

    /** Explains it when this phone cannot sign in. */
    suspend fun check() = withContext(Dispatchers.IO) { google.missing.let { missing -> _state.update { it.copy(missing = missing) } } }

    private enum class GoogleStep { ACCOUNT, CONSENT }
    @Volatile private var googleStep: GoogleStep? = null
    internal val savedGooglePrompt: String? get() = googleStep?.name

    /** Activity results can arrive after the process has been recreated. No account data is saved in the activity. */
    internal fun restoreGooglePrompt(saved: String?) {
        if (googleStep != null || saved == null) return
        googleStep = GoogleStep.entries.firstOrNull { it.name == saved }
        if (googleStep != null) startGoogle()
    }

    /** Explicit sign-in and switching choose an account. Renewing access stays on the same account. */
    suspend fun requestSignIn(switchAccount: Boolean): GooglePrompt? = changing.withLock {
        withContext(Dispatchers.IO) {
            if (googleStep != null || pendingAuth != null) return@withContext null
            val missing = google.missing
            _state.update { it.copy(missing = missing, status = if (it.email != null && missing != null) missing else it.status) }
            if (missing != null) return@withContext null
            val current = secure.loadCloud()?.second
            if (_state.value.deletionPending && switchAccount) return@withContext null
            if (switchAccount || current == null) {
                startGoogle()
                googleStep = GoogleStep.ACCOUNT
                GooglePrompt.Account
            } else if (_state.value.signInAgain) {
                startGoogle()
                acceptGoogle { google.authorize(current) }
            } else null
        }
    }

    suspend fun accountChosen(email: String?, launchFailed: Boolean = false): GooglePrompt? = changing.withLock {
        withContext(Dispatchers.IO) {
            if (googleStep != GoogleStep.ACCOUNT) return@withContext null
            googleStep = null
            when {
                launchFailed -> finishGoogle("Couldn't open the Google account chooser. Try again.")
                email.isNullOrBlank() -> finishGoogle()
                email.equals(secure.loadCloud()?.second, ignoreCase = true) && !_state.value.signInAgain -> finishGoogle()
                else -> {
                    return@withContext acceptGoogle { google.authorize(email) }
                }
            }
            null
        }
    }

    suspend fun answer(data: Intent?, launchFailed: Boolean = false) {
        changing.withLock {
            withContext(Dispatchers.IO) {
                if (googleStep != GoogleStep.CONSENT) return@withContext
                googleStep = null
                when {
                    launchFailed -> finishGoogle("Couldn't open Google sign-in. Try again.")
                    data == null -> finishGoogle()
                    else -> acceptGoogle { google.answer(data) }
                }
            }
        }
    }

    private fun startGoogle() {
        _state.update { it.copy(busy = true, status = if (it.status != TRY_AGAIN) it.status else if (it.signInAgain) SIGN_IN_AGAIN else "") }
    }

    private fun finishGoogle(status: String? = null) {
        _state.update { it.copy(busy = false, status = status ?: it.status) }
    }

    private fun acceptGoogle(ask: () -> Grant): GooglePrompt? {
        try {
            val grant = ask()
            grant.ask?.let {
                googleStep = GoogleStep.CONSENT
                return GooglePrompt.Consent(it)
            }
            grant.token?.let(::begin)
            finishGoogle()
        } catch (e: IOException) {
            val status = message(e, internetValidated())
            finishGoogle(if (status == OFFLINE) TRY_AGAIN else status)
        }
        return null
    }

    private fun begin(token: String) {
        // Identify the account on the result itself before allowing any token renewal.
        val access = DriveAccess { rejected ->
            if (rejected != null) {
                // Otherwise Play services would hand out the same token at the next try.
                google.forget(rejected)
                throw CloudException(Reason.SIGN_IN)
            }
            token
        }
        val probe = drive(access)
        val account = try { probe.account() } finally { probe.close() }
        if (_state.value.deletionPending) {
            if (dev.cloudwind.core.groupAccountId(account.id) != secure.pendingCloudDeletionAccount()) {
                throw IOException("Couldn't finish deleting. Sign in with the same Google account.")
            }
            if (!secure.saveCloud(account.id to account.email)) throw IOException("Couldn't save the account")
            end()
            session = Session(account, Access(account.email, token))
            _state.update { it.copy(email = account.email, signInAgain = false, status = RETRY_DELETE) }
            return
        }
        val last = secure.lastCloud()
        val groupConflict = YourDevices.current(ctx)?.groupAccount?.let { it != dev.cloudwind.core.groupAccountId(account.id) } == true
        if (groupConflict || last != null && last.first != account.id) {
            // Section 3: different Google account -> show warning first, change nothing until confirmed.
            val currentGroup = YourDevices.current(ctx)
            val otherDevices = currentGroup?.devices.orEmpty().filter { it.id != currentGroup?.own }.map { it.name.v }
            pendingAuth = PendingAuth(account, token)
            _state.update {
                it.copy(
                    busy = false,
                    pendingSwitch = PendingAccountSwitch(
                        fromEmail = last?.second,
                        toEmail = account.email,
                        toAccountId = account.id,
                        deviceNames = otherDevices,
                        unsentCount = ShelfDb(ctx).unsentCount,
                        groupConflict = groupConflict,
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
        if (!secure.saveCloud(account.id to account.email)) throw IOException("Couldn't save the account")
        YourDevices.account(ctx, dev.cloudwind.core.groupAccountId(account.id))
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
            try {
                val oldSession = session(forAccountChange = true)
                // 1. Stop transfers before saving the copy and wiping.
                oldSession?.stopTransfers()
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
                        _state.update { it.copy(busy = false, status = explain(e, COPY_FAILED)) }
                        throw Explained(explain(e, COPY_FAILED), e)
                    }
                }

                // 3. Leave the old group (publish signed removal to old Drive & LAN while access remains).
                val oldGroup = YourDevices.current(ctx)
                val farewell = oldGroup?.let { YourDevices.remove(ctx, it.own, ::sendMembership) }
                groupHub?.disconnect()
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
                groupHub?.forget()
                oldSession?.access?.forget()
                session = null

                // 4. Wipe library, files, thumbnails, Drive bookkeeping, hub state, device-group records.
                // Keep last_cloud_account until all local data is wiped, so a crash mid-wipe still triggers
                // the switch flow rather than combining Account A's leftover data into Account B.
                DeviceLinks.reset()
                LanSession.reset()
                YourDevices.clear(ctx, removalMillis)
                SlipstreamPush.onUnpaired(ctx)
                SendQueue.clearAll(ctx)
                OutboxStore(ctx).clearAll(ctx)
                ShelfDb(ctx).clearAll()
                ShelfCache.clearAll(ctx)
                if (!dir.deleteRecursively()) throw IOException("Couldn't remove old backup data. Try again.")
                HubClock.keep(ctx, 0)
                Settings(ctx).clearConnectionState()
                secure.saveLastCloud(null)

                // 5. Join the new account fresh.
                pendingAuth = null
                told = null
                schedule.reset()
                startAccount(pending.account, pending.token)
                savedName
            } catch (e: android.database.sqlite.SQLiteException) {
                Log.e(TAG, "Local account switch failed", e)
                throw Explained("Couldn't replace the data on this phone. Try again.", e)
            } finally {
                _state.update { it.copy(busy = false, email = secure.loadCloud()?.second) }
            }
        }
    }

    /**
     * Deletes Drive data before dropping the credential. A failed deletion stays paused until retried, or until
     * signing out without [deleteBackup] gives it up, such as for an account that no longer exists.
     */
    suspend fun signOut(deleteBackup: Boolean = false) {
        if (deleteBackup) deleteBackup(signOut = true) else changing.withLock {
            withContext(Dispatchers.IO) {
                if (googleStep != null || pendingAuth != null) return@withContext
                val givenUp = _state.value.deletionPending
                _state.update { it.copy(busy = true) }
                val last = session(forAccountChange = true)
                last?.stopTransfers()
                cancelWork(ctx)
                try {
                    // Without a connection the last introduction stays there.
                    if (!givenUp) try { last?.devices?.withdraw() } catch (e: IOException) { Log.d(TAG, "not withdrawn: ${e.javaClass.simpleName}") }
                    val saved = if (givenUp) secure.finishCloudDeletion(signOut = true) else secure.saveCloud(null)
                    if (!saved) throw IOException("Couldn't sign out. Try again.")
                    finishSignOut(last)
                } catch (e: IOException) {
                    last?.ended = false
                    _state.update { it.copy(busy = false, status = message(e, internetValidated())) }
                    ask()
                    throw e
                }
            }
        }
    }

    suspend fun deleteBackup(signOut: Boolean) = changing.withLock {
        withContext(Dispatchers.IO) {
            if (googleStep != null || pendingAuth != null) return@withContext
            val target = session(forAccountChange = true) ?: return@withContext
            val mode = secure.pendingCloudDeletion() ?: signOut
            if (!secure.beginCloudDeletion(mode)) throw IOException("Couldn't start deleting the backup. Try again.")
            _state.update { it.copy(busy = true, deletionPending = true, status = DELETING) }
            target.stopTransfers()
            cancelWork(ctx)
            groupHub?.disconnect()
            nudges.trySend(Unit)
            try {
                target.engine.deleteAllFromDrive()
                val signingOut = secure.pendingCloudDeletion() ?: mode
                if (!secure.finishCloudDeletion(signingOut)) throw IOException("Couldn't save the deletion result. Try again.")
                if (signingOut) finishSignOut(target)
                else {
                    end()
                    _state.update { CloudState(it.missing, it.email, status = BACKUP_OFF, paused = true) }
                }
            } catch (e: Exception) {
                val needsSignIn = (e as? CloudException)?.reason in ONLY_THE_USER
                val status = when {
                    needsSignIn -> "Sign in again to finish deleting the backup."
                    e is CloudException && (e.status == 429 || e.detail in RATE_LIMITS) -> "Google Drive is busy. Retry backup deletion shortly."
                    e is CloudException && e.status == 403 -> "Google Drive denied deletion. Check permissions and retry."
                    !internetValidated() -> "Offline. Reconnect and retry backup deletion."
                    else -> RETRY_DELETE
                }
                _state.update { it.copy(busy = false, status = status, signInAgain = needsSignIn) }
                if (e is IOException) throw Explained(status, e)
                Log.e(TAG, "Local backup deletion failed", e)
                throw Explained(status, e)
            }
        }
    }

    suspend fun resumeBackup() = changing.withLock {
        withContext(Dispatchers.IO) {
            if (!_state.value.paused || _state.value.deletionPending) return@withContext
            if (!secure.resumeCloud()) throw IOException("Couldn't turn on cloud backup.")
            schedule.reset()
            _state.update { it.copy(paused = false, status = "") }
            ask()
        }
    }

    suspend fun restoreFromCopy(input: () -> java.io.InputStream): LibraryArchive.Summary = changing.withLock {
        withContext(Dispatchers.IO) {
            if (signedIn || googleStep != null || pendingAuth != null) throw Explained("Sign out first to restore from a copy.")
            _state.update { it.copy(busy = true) }
            try { input().use { ShelfCache.restoreBackupCopy(ctx, it) } }
            finally { _state.update { it.copy(busy = false) } }
        }
    }

    private fun finishSignOut(last: Session?) {
        session = null
        last?.drive?.close()
        YourDevices.account(ctx, null)
        last?.access?.forget()
        told = null
        schedule.reset()
        HubClock.keep(ctx, 0)
        _state.update { savedState(it.missing) }
        nudges.trySend(Unit)
    }

    /** This phone leaves the user's devices; [farewell] has its signed removal, which others may only find in the cloud. */
    internal fun leave(farewell: DeviceList) {
        try { session()?.devices?.leave(farewell) } catch (e: IOException) { Log.d(TAG, "not told: ${e.javaClass.simpleName}") }
    }

    /** Without the devices there is no account either. The credentials are gone already. */
    internal fun dropped() {
        val last = session
        end()
        groupHub?.forget()
        last?.access?.forget()
        HubClock.keep(ctx, 0)
        cancelWork(ctx)
        _state.update { savedState(it.missing) }
    }

    private fun end() {
        session?.let {
            it.ended = true
            it.drive.close()
            it.stopTransfers()
        }
        session = null
    }

    // ==================== When ====================

    fun ask() {
        schedule.ask()
        nudges.trySend(Unit)
    }

    /** Marks a local edit synchronously so an immediate onStop() still schedules background upload. */
    fun noteLocalEdit() {
        schedule.edited()
        groupHub?.edited()
        nudges.trySend(Unit)
    }

    /** Follows the cloud while the app is on screen, and leaves what is unfinished to a job of the system. */
    suspend fun follow() = coroutineScope {
        if (hubUrl.isNotBlank()) launch {
            DataChangeBus.devicesVersion.map { YourDevices.current(ctx)?.own }.distinctUntilChanged().collectLatest {
                val hub = hubForGroup() ?: return@collectLatest
                coroutineScope {
                    launch {
                        combine(DataChangeBus.devicesVersion, sessions, _state) { _, current, status ->
                            val group = YourDevices.current(ctx)
                            val cloud = current != null && !current.ended && !status.signInAgain && backupAllowed() && !setAside()
                            val enabled = cloud || group?.let { list -> list.devices.any { it.id != list.own && it.live } } == true
                            Triple(group, enabled && !status.deletionPending && !setAside(), cloud)
                        }.distinctUntilChanged().collect { (group, enabled, _) ->
                            hub.update(group?.hub.takeIf { enabled })
                            hub.membershipChanged()
                        }
                    }
                    launch {
                        DataChangeBus.devicesVersion.collectLatest {
                            delay(YourDevices.current(ctx)?.keyDueIn(HubClock.now()) ?: return@collectLatest)
                            withContext(Dispatchers.IO) { rotateHub() }
                        }
                    }
                    launch {
                        combine(hub.presence, DataChangeBus.devicesVersion) { presence, _ ->
                            if (!presence.connected) null
                            else YourDevices.current(ctx)?.let { list ->
                                list.devices.mapNotNullTo(HashSet()) { it.id.takeIf { id -> !list.setAside(id) && presence.online(id) } }
                            }
                        }.collect {
                            _hubOnline.value = it
                            nudges.trySend(Unit)
                        }
                    }
                    try {
                        hub.follow(networkChanges().map { it.network?.networkHandle ?: -1L }, look = { keys ->
                            if (keys.isEmpty()) ask()
                            else {
                                schedule.hint(keys)
                                nudges.trySend(Unit)
                            }
                        }, time = ::correctClock, relay = {
                            schedule.relayIn(it)
                            nudges.trySend(Unit)
                        })
                    } finally { _hubOnline.value = null }
                }
            }
        }
        launch {
            DataChangeBus.localEdits.drop(1).collect {
                schedule.edited()
                groupHub?.edited()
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
        launch {
            networkChanges().drop(1).collect {
                if (it.network != null && it.validated != false) {
                    session?.engine?.networkChanged()
                    ask()
                }
            }
        }
        launch {
            // At once, without waiting for a request that is on its way.
            try { awaitCancellation() } finally {
                if (signedIn && backupAllowed() && !_state.value.signInAgain && (schedule.unsaved || _state.value.waiting > 0)) finishLater(ctx)
                withContext(NonCancellable + Dispatchers.IO) { session?.drive?.rest() }
            }
        }
        var files: Job? = null
        var again = false
        schedule.ask()
        while (true) {
            val current = if (_state.value.signInAgain) null else withContext(Dispatchers.IO) { session() }
            // Without the new key the hub does not carry changes, so Drive is looked at as often as without it.
            val live = groupHub?.presence?.value?.connected == true && YourDevices.current(ctx)?.awaitsKey != true
            val wait = current?.let { schedule.due(allConnected(), live) }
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

    private data class InternetPath(val network: Network?, val validated: Boolean?, val unmetered: Boolean?)

    private fun networkChanges() = callbackFlow {
        val manager = ctx.getSystemService(ConnectivityManager::class.java)
        // The callback serializes updates. Send the initial sample before registering it.
        var current = manager.activeNetwork
        fun update(network: Network?, capabilities: NetworkCapabilities?) {
            trySend(InternetPath(network, capabilities?.hasCapability(NetworkCapabilities.NET_CAPABILITY_VALIDATED),
                capabilities?.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_METERED)))
        }
        update(current, current?.let(manager::getNetworkCapabilities))
        val callback = object : ConnectivityManager.NetworkCallback() {
            override fun onAvailable(network: Network) {
                if (network != current) { current = network; update(network, null) }
            }
            override fun onCapabilitiesChanged(network: Network, networkCapabilities: NetworkCapabilities) {
                if (network == current) update(network, networkCapabilities)
            }
            override fun onLost(network: Network) {
                if (network == current) { current = null; update(null, null) }
            }
        }
        val registered = runCatching { manager.registerDefaultNetworkCallback(callback) }.isSuccess
        awaitClose { if (registered) runCatching { manager.unregisterNetworkCallback(callback) } }
    }.distinctUntilChanged()

    private fun internetValidated(): Boolean {
        val manager = ctx.getSystemService(ConnectivityManager::class.java)
        return manager.activeNetwork?.let(manager::getNetworkCapabilities)
            ?.hasCapability(NetworkCapabilities.NET_CAPABILITY_VALIDATED) == true
    }

    fun sendMembership(list: DeviceList) { groupHub?.flushMembership(list) }

    /** False when a removed device still knows the key of the others. [follow] tries again. */
    fun rotateHub(): Boolean {
        val current = YourDevices.current(ctx) ?: return true
        if (hubForGroup() == null && current.hub == null) return true
        val renewed = try { YourDevices.renewKey(ctx) } catch (_: IOException) { false }
        ask()
        return renewed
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
        if (schedule.started()) _state.update { if (it.signInAgain) it else it.copy(status = SYNCING) }
        val until = { stop() || current.ended || setAside() }
        YourDevices.refreshOwn(ctx)
        var failure: IOException? = null
        val result = current.engine.sync(until) {
            // The collections do not depend on it.
            try {
                current.devices.sync(until) { names ->
                    if (foreground && !stop() && !current.ended) _joined.tryEmit("${names.joinToString(", ")} joined your devices")
                }
                if (foreground) hubForGroup()?.let { hub ->
                    try {
                        hub.keys(stop = until, store = current.drive, now = HubClock.now())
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
        val result = current.engine.sendFiles({ unmetered(ctx) }) { stop() || current.ended || setAside() }
        schedule.wake(result.wakeIn())
        done(current, result)
    }

    private fun CloudStatus.wakeIn() = wakeAt?.let { it - System.currentTimeMillis() }

    private fun done(current: Session, result: CloudStatus) {
        if (current.ended) return
        _state.update {
            if (current.ended || it.signInAgain) it else it.copy(status = cloudStatusText(result), waiting = result.waiting, everywhere = current.releases,
                files = current.engine.count())
        }
    }

    private fun guarded(current: Session, work: () -> Unit): IOException? = try {
        current.transfers.read {
            if (current.ended || !backupAllowed() || setAside()) throw CloudException(Reason.STOPPED)
            work()
        }
        null
    } catch (e: LanRevoked) {
        RevocationHandler.handleRevoked(ctx, e)
        e
    } catch (e: IOException) {
        val reason = (e as? CloudException)?.reason
        if (!current.ended && reason != Reason.STOPPED) {
            schedule.failed()
            val refused = (e as? CloudException)?.takeIf { it.status == 403 }
            if (refused != null) Log.w(TAG, "not synced: Drive refused with 403")
            else Log.d(TAG, "not synced: ${reason ?: e.javaClass.simpleName}")
            val status = message(e, internetValidated())
            _state.update {
                if (current.ended || it.signInAgain) it else it.copy(status = status, signInAgain = reason in ONLY_THE_USER)
            }
        }
        e
    } catch (e: android.database.sqlite.SQLiteException) {
        Log.e(TAG, "Local backup database operation failed", e)
        if (!current.ended) {
            schedule.failed()
            _state.update { it.copy(status = "Couldn't read or save backup data on this phone. Try again.") }
        }
        IOException("Local backup database operation failed", e)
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
        session()?.let { current ->
            current.transfers.read { if (current.ended) null else current.engine.thumbnail(sha256) }
        }
    } catch (_: IOException) {
        null
    }

    /** Continues what is in [part]. */
    fun fetch(sha256: String, size: Long, part: File, stop: () -> Boolean) {
        val current = session() ?: throw CloudException(Reason.STOPPED)
        try {
            current.transfers.read {
                if (current.ended) throw CloudException(Reason.STOPPED)
                current.engine.fetch(sha256, size, part, { stop() || current.ended || setAside() })
            }
        } catch (e: CloudException) {
            if (e.reason in ONLY_THE_USER) _state.update {
                if (current.ended || it.signInAgain) it else it.copy(status = message(e), signInAgain = true)
            }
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
        private const val COPY_FAILED = "Couldn't save a copy, so nothing was changed. Try again."
        private const val SIGN_IN_AGAIN = "Sign in again"
        private const val RETRY_DELETE = "Backup deletion is unfinished. Retry deletion."
        private const val DELETING = "Deleting the backup from Google Drive…"
        private const val BACKUP_OFF = "Cloud backup is off on this phone."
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

        internal fun unmetered(ctx: Context): Boolean = !ctx.getSystemService(ConnectivityManager::class.java).isActiveNetworkMetered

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

        internal fun message(e: IOException, internetValidated: Boolean = false): String = when ((e as? CloudException)?.reason) {
            null -> e.message?.takeIf { it.startsWith("Update Perch") || it.startsWith("Couldn't") } ?: when {
                !internetValidated -> OFFLINE
                e is GoogleNetworkException -> "Couldn't connect to Google sign-in. Try again."
                else -> "Cloud backup couldn't finish. Perch will try again."
            }
            Reason.SIGN_IN -> SIGN_IN_AGAIN
            Reason.PERMISSION -> "Allow Perch to access its files in Google Drive to turn on cloud backup."
            Reason.NOT_REGISTERED -> "This version of Perch isn't set up for Google sign-in yet."
            Reason.NO_SPACE -> "Google Drive is full. Free some space to resume backup."
            Reason.SIGN_IN_FAILED -> "Couldn't sign in with Google. Try again."
            else -> (e as CloudException).let { error ->
                when {
                    error.status == 429 || error.status == 403 && error.detail in RATE_LIMITS -> "Google Drive is busy. Perch will try again shortly."
                    error.status == 403 -> "Google Drive couldn't complete the request."
                    else -> "Google Drive is temporarily unavailable."
                }
            }
        }

        private val RATE_LIMITS = setOf("userRateLimitExceeded", "rateLimitExceeded")
    }
}

internal fun cloudStatusText(status: CloudStatus): String = when {
    status.unreadable -> "Some backup data couldn't be read."
    status.driveFull -> "Free space in Google Drive to resume backup."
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

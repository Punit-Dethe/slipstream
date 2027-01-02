package dev.cloudwind.app

import dev.cloudwind.core.Explained
import dev.cloudwind.core.explain
import android.app.Application
import android.content.Intent
import android.net.Uri
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import dev.cloudwind.core.ConnectionState
import dev.cloudwind.core.LanEndpoint
import dev.cloudwind.core.LanInvalidPairToken
import dev.cloudwind.core.LanRevoked
import dev.cloudwind.core.Pairing
import dev.cloudwind.core.ReconnectBackoff
import dev.cloudwind.core.ShelfCategory
import dev.cloudwind.core.OpenedBoxes
import dev.cloudwind.core.OpenedItem
import dev.cloudwind.core.ShelfItem
import dev.cloudwind.core.ShelfSync
import java.io.File
import java.io.IOException
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference
import kotlin.random.Random
import dev.cloudwind.core.Outbox
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.cancel
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.drop
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.isActive
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.selects.select
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull

data class UiState(
    /** False until the first DB/pairing load finishes so we never flash the Pairing screen on cold start. */
    val loaded: Boolean = false,
    val paired: Boolean = false,
    val pcOnNetwork: Boolean = false,
    /** Explicit connection state maintained by [MainViewModel]; derived from [paired]/[pcOnNetwork] when null. */
    private val connectionStateOverride: ConnectionState? = null,
    val busy: Boolean = false,
    val message: String? = null,
    val nowSecs: Long = 0,
    /** Recent things sent from the PC's shelf, newest first. */
    val fromPc: List<ReceivedEntry> = emptyList(),
    /** >100 MB PC -> phone files waiting for an explicit Download tap. */
    val pendingFromPc: List<PendingOutboxDownload> = emptyList(),
    /** Heads-up notifications for them can be shown (permission granted and channel on). */
    val notificationsOn: Boolean = true,
    /** Opt-in Hybrid Instant Receive (`connectedDevice` FGS on home Wi-Fi). */
    val instantReceiveEnabled: Boolean = false,
    /** Whether FCM push wake is active, paused (notifications off), or unavailable on this phone/build. */
    val pushWakeStatus: PushWakeStatus = PushWakeStatus.AVAILABLE,
    /** Why push wake isn't working ([PushWakeStatus.NOT_WORKING]), in plain words. */
    val pushWakeProblem: String? = null,
    // ---- Clipboard-first shelf mirror ----
    val shelfCategories: List<ShelfCategory> = emptyList(),
    val shelfItems: List<ShelfItem> = emptyList(),
    val shelfPendingCount: Int = 0,
    val quarantinedOps: List<QuarantinedShelfOp> = emptyList(),
    val shelfLastSyncedAtMs: Long = 0L,
    val shelfUnsupported: Boolean = false,
    val shelfThumbPaths: Map<String, String> = emptyMap(),
    val recentCategoryIds: Map<String, Long> = emptyMap(),
    val deviceName: String = "",
    val pcHost: String? = null,
    val pcName: String = "",
    val pcMultiCategory: Boolean = false,
    val revokedByPc: Boolean = false,
    val revokedPcName: String = "",
    /** The user's devices, this phone first. Empty with a computer that has the older protocol. */
    val devices: List<DeviceRow> = emptyList(),
    /** The collections are the user's own here, not the mirror of one paired PC. */
    val sharedCollections: Boolean = false,
    /** Switches for the built-in All collection: Sync with your devices (default on), Back up to Drive (default off). */
    val allSwitches: CollectionSwitches = CollectionSwitches(shared = true, cloud = false),
    val cloud: CloudState = CloudState(),
    /** Checksums of files that would come from the cloud. */
    val onlyInCloud: Set<String> = emptySet(),
    /** [SavedFiles.key] of the files in Downloads/Slipstream. */
    val savedFiles: Set<String> = emptySet(),
    /** Pending delete waiting for the 4.2 s Undo window before committing to DB / sync / disk cleanup. */
    val pendingUndo: PendingUndo? = null,
    /** True when any live device in the group has a Google account. */
    val groupHasAccount: Boolean = false,
    // ---- Locked collections and protected items ----
    /** This phone has the key, so locked collections can be opened and added to. */
    val hasLockKey: Boolean = false,
    /** From the unlock until the app leaves the screen or the user locks them again. */
    val lockedOpen: Boolean = false,
    /** What is in all locked collections while they are open. */
    val lockedItems: List<ShelfItem> = emptyList(),
    /** Items in them that this phone cannot read. */
    val lockedUnreadable: Int = 0,
    /** A protected item with its content, for a minute after the unlock. */
    val revealed: ShelfItem? = null,
) {
    /** The time of the last change, or the clock of the phone. */
    fun nowMs(): Long = if (nowSecs > 0L) nowSecs * 1000L else System.currentTimeMillis()

    /** Where a received item came from. Its entry does not say which computer it was, so with several no name is given. */
    val droppedFrom: String
        get() = if (devices.count { it.computer } > 1) "Your computers" else pcName.ifBlank { "Your computer" }

    /** The item as it can be shown now. */
    fun clip(id: String): ShelfItem? {
        val item = lockedItems.firstOrNull { it.id == id } ?: shelfItems.firstOrNull { it.id == id } ?: return null
        val open = revealed?.takeIf { item.secret != null && it.id == item.id } ?: return item
        return open.copy(
            custom_title = item.custom_title, favorite = item.favorite, category = item.category, categories = item.categories, inAll = item.inAll,
        )
    }

    fun isLocked(categoryId: String): Boolean = shelfCategories.any { it.id == categoryId && it.locked }

    /** True when this phone or any other device in the group is signed in to Google. */
    val anyDeviceSignedIn: Boolean get() = cloud.email != null || groupHasAccount
    /** High-level PC connection state: connecting, connected, offline, or needs pairing. */
    val connectionState: ConnectionState
        get() = connectionStateOverride ?: when {
            pcOnNetwork -> ConnectionState.CONNECTED
            paired -> ConnectionState.OFFLINE
            else -> ConnectionState.NEEDS_PAIRING
        }

    fun withConnectionState(state: ConnectionState): UiState = copy(
        pcOnNetwork = state == ConnectionState.CONNECTED,
        connectionStateOverride = state,
    )
}

/** Active Undo banner for a delayed delete (4.2 s window before DB/network/disk commit). */
data class PendingUndo(val id: Long, val message: String)

internal sealed interface PendingDeletion {
    val message: String
    data class Items(val ids: List<String>, val place: String?, override val message: String) : PendingDeletion
    data class Category(val id: String, val name: String) : PendingDeletion {
        override val message: String get() = "Deleted"
    }
}

internal fun deleteToastMessage(items: List<ShelfItem>, place: String?): String {
    val done = if (place == null || items.all { it.placesCount <= 1 }) "Deleted" else "Removed"
    return if (items.size <= 1) done else "${items.size} ${done.lowercase()}"
}

/** What Clear deletes from [collection], and how many items it keeps. */
internal fun clearedItems(items: List<ShelfItem>, collection: String): Pair<List<String>, Int> {
    val (keep, clear) = items.filter { it.isInCategory(collection) }.distinctBy { it.id }.partition { it.favorite || it.secret != null }
    return clear.map { it.id } to keep.size
}

internal fun applyPendingDeletion(
    categories: List<ShelfCategory>,
    items: List<ShelfItem>,
    pending: PendingDeletion?,
): Pair<List<ShelfCategory>, List<ShelfItem>> {
    if (pending == null) return categories to items
    return when (pending) {
        is PendingDeletion.Items -> {
            val targets = pending.ids.toSet()
            val place = pending.place
            val filtered = items.mapNotNull { item ->
                if (item.id !in targets) return@mapNotNull item
                if (place == null) return@mapNotNull null
                if (place == dev.cloudwind.core.SharedLibrary.ALL_UID) {
                    if (item.effectiveCategories.isEmpty()) null else item.copy(inAll = false)
                } else {
                    val remaining = item.effectiveCategories.filterNot { it == place }
                    if (!item.inAll && remaining.isEmpty()) null
                    else item.copy(category = remaining.firstOrNull().orEmpty(), categories = remaining)
                }
            }
            categories to filtered
        }
        is PendingDeletion.Category -> {
            val nextCats = categories.filterNot { it.id == pending.id }
            val nextItems = items.map { item ->
                if (!item.isInCategory(pending.id)) return@map item
                val remaining = item.effectiveCategories.filterNot { it == pending.id }
                item.copy(
                    category = remaining.firstOrNull().orEmpty(),
                    categories = remaining,
                    inAll = item.inAll || remaining.isEmpty(),
                )
            }
            nextCats to nextItems
        }
    }
}

/** "Sync with your devices" (this phone only) and "Back up to Google Drive" (all devices) of a collection. */
data class CollectionSwitches(val shared: Boolean = true, val cloud: Boolean = true)

/** One line of "Your devices". */
data class DeviceRow(
    val id: String, val name: String, val thisPhone: Boolean, val connected: Boolean, val computer: Boolean,
    val hubOnline: Boolean? = null,
    val accountConflict: Boolean = false,
) {
    val online: Boolean get() = !accountConflict && (connected || hubOnline == true)

    val stateText: String get() = when {
        accountConflict -> "Uses another Google account"
        thisPhone -> "This phone"
        online -> "Online"
        !computer && hubOnline == null -> "Phone"
        else -> "Offline"
    }
}

class MainViewModel(app: Application) : AndroidViewModel(app) {
    private val store = SecureStore(app)
    private val settings = Settings(app)
    private val _state = MutableStateFlow(UiState())
    val state: StateFlow<UiState> = _state
    private val outboxStore = OutboxStore(app)
    private val shelfDb = ShelfDb(app)
    private val shelfSync = ShelfSyncManager(app)
    private val replayNudge = Channel<Unit>(Channel.CONFLATED)
    private val reconnectNudge = Channel<Unit>(Channel.CONFLATED)
    private val manualSyncRunning = AtomicBoolean(false)
    @Volatile private var fromPcStamp = -1L
    @Volatile private var observedOutboxVersion = -1L
    @Volatile private var observedShelfVersion = -1L
    /** How far the lists on screen follow the shared library; 0 reads everything. Guarded by [shelfRefresh]. */
    private var shownRevision = 0L
    private var observedShelfReset = DataChangeBus.shelfResetVersion.value
    private val shelfRefresh = Any()
    private var rawCategories: List<ShelfCategory> = emptyList()
    private var rawItems: List<ShelfItem> = emptyList()
    @Volatile private var rawLocked: List<ShelfItem> = emptyList()
    /** What was read from locked collections since the unlock. Null while they are locked. */
    @Volatile private var opened: OpenedBoxes? = null
    private var hideAgain: Job? = null
    /** Only touched on the main thread. Content that arrives after it was locked again is dropped. */
    private var showing = 0
    private val pendingDeleteLock = Any()
    @Volatile private var pendingDeletion: PendingDeletion? = null
    private var pendingDeleteJob: Job? = null
    private var pendingUndoSeq = 0L
    private val cloud by lazy { CloudBackup.of(app) }
    val updates = Updates(app, viewModelScope)

    /**
     * PC status lives in [Settings] and changes from workers / LAN sessions; react to those writes
     * (delivered on the main thread, only when a value really changes) instead of polling.
     */
    private val statusListener = android.content.SharedPreferences.OnSharedPreferenceChangeListener { _, key ->
        if (key in STATUS_KEYS) {
            _state.update { cur ->
                val pcOnline = pcOnNetwork()
                val nextConn = when {
                    !cur.paired || settings.revokedByPc -> ConnectionState.NEEDS_PAIRING
                    pcOnline -> ConnectionState.CONNECTED
                    cur.connectionState == ConnectionState.CONNECTING -> ConnectionState.CONNECTING
                    else -> ConnectionState.OFFLINE
                }
                cur.withConnectionState(nextConn).copy(
                    pcName = settings.pcName.orEmpty(),
                    pcHost = settings.lastLanHost,
                    pcMultiCategory = settings.pcMultiCategory,
                    revokedByPc = settings.revokedByPc,
                    revokedPcName = settings.revokedPcName.orEmpty(),
                    instantReceiveEnabled = settings.instantReceiveEnabled,
                )
            }
        }
    }

    init {
        viewModelScope.launch {
            RevocationHandler.events.collect { seq ->
                if (seq > 0L) onRevokedInUi()
            }
        }
        settings.addChangeListener(statusListener)
        viewModelScope.launch { cloud.joined.collect { message(it) } }
        viewModelScope.launch(Dispatchers.IO) {
            combine(DataChangeBus.devicesVersion, DeviceLinks.online, cloud.hubOnline) { _, lan, hub -> lan to hub }.collect { (lan, hub) ->
                val list = YourDevices.current(app)
                val rows = list?.devices.orEmpty()
                    .map { DeviceRow(it.id, it.name.v, it.id == list?.own, it.id in lan, it.isComputer, hub?.contains(it.id), list?.setAside(it.id) == true) }
                    .sortedWith(compareByDescending<DeviceRow> { it.thisPhone }.thenByDescending { it.computer }.thenBy { it.name.lowercase() })
                _state.update { it.copy(devices = rows, paired = it.paired || rows.isNotEmpty(), groupHasAccount = list?.groupAccount != null) }
            }
        }
        viewModelScope.launch(Dispatchers.IO) {
            cloud.check()
            cloud.state.collect { now ->
                val before = _state.value.cloud
                _state.update { it.copy(cloud = now) }
                if (now.waiting != before.waiting || now.everywhere != before.everywhere || now.files != before.files || now.email != before.email) refreshShelf(force = true)
            }
        }
        refresh()
    }

    // ---- Cloud backup ----

    suspend fun followCloud() = cloud.follow()
    private val pendingGooglePrompt = MutableStateFlow<GooglePrompt?>(null)
    internal val googlePrompt: StateFlow<GooglePrompt?> = pendingGooglePrompt
    private var shownGooglePrompt: String? = null
    internal val savedGooglePrompt: String?
        get() = shownGooglePrompt?.takeIf { it == cloud.savedGooglePrompt }

    internal fun restoreGooglePrompt(saved: String?) {
        if (saved == null) return
        cloud.restoreGooglePrompt(saved)
        shownGooglePrompt = saved
    }

    internal fun takeGooglePrompt(prompt: GooglePrompt): Boolean {
        if (!pendingGooglePrompt.compareAndSet(prompt, null)) return false
        shownGooglePrompt = cloud.savedGooglePrompt
        return true
    }

    internal fun signIn(switchAccount: Boolean) {
        viewModelScope.launch { cloud.requestSignIn(switchAccount)?.let { pendingGooglePrompt.value = it } }
    }

    internal fun googleAccountChosen(email: String?, launchFailed: Boolean = false) {
        shownGooglePrompt = null
        viewModelScope.launch { cloud.accountChosen(email, launchFailed)?.let { pendingGooglePrompt.value = it } }
    }

    fun signInAnswered(data: Intent?, launchFailed: Boolean = false) {
        shownGooglePrompt = null
        viewModelScope.launch { cloud.answer(data, launchFailed) }
    }

    fun signOut(deleteBackup: Boolean = false, onError: (String) -> Unit = {}) {
        commitPendingDelete()
        viewModelScope.launch {
            try {
                cloud.signOut(deleteBackup)
            } catch (e: IOException) {
                onError(explain(e, cloud.state.value.status.ifBlank { CloudBackup.message(e) }))
            }
        }
    }

    fun deleteCloudBackup(onError: (String) -> Unit) {
        commitPendingDelete()
        viewModelScope.launch {
            try { cloud.deleteBackup(signOut = false) }
            catch (e: IOException) { onError(explain(e, cloud.state.value.status.ifBlank { CloudBackup.message(e) })) }
        }
    }

    fun resumeCloudBackup(onError: (String) -> Unit) {
        viewModelScope.launch {
            try { cloud.resumeBackup() }
            catch (e: IOException) { onError(CloudBackup.message(e)) }
        }
    }

    fun confirmAccountSwitch(saveCopy: Boolean, onDone: (String) -> Unit = {}) {
        commitPendingDelete()
        viewModelScope.launch {
            try {
                val saved = cloud.confirmAccountSwitch(saveCopy)
                withContext(Dispatchers.IO) { refreshShelf(force = true, full = true) }
                onDone(if (saved != null) "Saved $saved to Downloads and switched account" else "Switched Google account")
            } catch (e: IOException) {
                onDone(explain(e, "Couldn't switch accounts. Check the internet connection and try again."))
            }
        }
    }

    fun cancelAccountSwitch() {
        viewModelScope.launch { cloud.cancelAccountSwitch() }
    }

    fun restoreFromCopy(uri: Uri, onDone: (String) -> Unit = {}) {
        commitPendingDelete()
        viewModelScope.launch {
            val msg = try {
                val app = getApplication<Application>()
                val summary = cloud.restoreFromCopy {
                    app.contentResolver.openInputStream(uri) ?: throw Explained("Couldn't open this file. Try picking it again.")
                }
                withContext(Dispatchers.IO) { refreshShelf(force = true, full = true) }
                "Restored ${summary.items} clips and ${summary.collections} collections"
            } catch (e: IOException) {
                explain(e, "This copy can't be read.")
            }
            onDone(msg)
        }
    }

    fun syncCloudNow() = cloud.ask()

    private fun pcOnNetwork(): Boolean =
        if (store.hasGroup()) DeviceLinks.online.value.isNotEmpty() else settings.pcOnNetwork

    override fun onCleared() {
        commitPendingDelete()
        settings.removeChangeListener(statusListener)
        super.onCleared()
    }

    private fun setConnectionState(state: ConnectionState) {
        _state.update { it.withConnectionState(state) }
    }

    /** Wakes any offline reconnect backoff immediately when the app returns to the foreground. */
    fun onForegroundResumed() {
        DeviceLinks.nudge()
        val cur = _state.value
        if (cur.paired && cur.connectionState == ConnectionState.OFFLINE) {
            reconnectNudge.trySend(Unit)
        }
    }

    private fun onRevokedInUi() {
        _state.update {
            it.withConnectionState(ConnectionState.NEEDS_PAIRING).copy(
                loaded = true,
                paired = false,
                revokedByPc = settings.revokedByPc,
                revokedPcName = settings.revokedPcName.orEmpty(),
            )
        }
    }

    /** Cheap: re-reads the received and pending-download lists only when changed. */
    private fun refreshFromPc() {
        val app = getApplication<Application>()
        val curOutboxVersion = DataChangeBus.outboxVersion.value
        val stamp = outboxStore.receivedStamp()
        val outboxChanged = curOutboxVersion != observedOutboxVersion
        val list = if (stamp != fromPcStamp || outboxChanged) outboxStore.received().also { fromPcStamp = stamp } else null
        val pending = if (outboxChanged || observedOutboxVersion == -1L) outboxStore.pendingDownloads() else null
        observedOutboxVersion = curOutboxVersion
        val notifOn = FromPcNotifications.enabled(app)
        val pushStatus = SlipstreamPush.status(app)
        val pushProblem = SlipstreamPush.problem(app)
        _state.update {
            it.copy(
                fromPc = list ?: it.fromPc,
                pendingFromPc = pending ?: it.pendingFromPc,
                notificationsOn = notifOn,
                instantReceiveEnabled = settings.instantReceiveEnabled,
                pushWakeStatus = pushStatus,
                pushWakeProblem = pushProblem,
            )
        }
    }

    /** Triggered by [DataChangeBus.outboxVersion] when a wake service or worker saves an item. */
    fun refreshFromPcNow() {
        viewModelScope.launch(Dispatchers.IO) { refreshFromPc() }
    }

    /** Pure in-memory clock tick for relative timestamps ("2 min ago") with zero DB or disk I/O. */
    fun tickClock() {
        _state.update { it.copy(nowSecs = System.currentTimeMillis() / 1000) }
    }

    /**
     * Refreshes the local shelf mirror (with optimistic pending ops overlaid) and cached thumb paths.
     * Skips SQLite reads and thumbnail filesystem stats when [DataChangeBus.shelfVersion] hasn't moved
     * unless [force] is true.
     */
    fun refreshShelf(force: Boolean = false, full: Boolean = false) = synchronized(shelfRefresh) {
        val curVersion = DataChangeBus.shelfVersion.value
        val curReset = DataChangeBus.shelfResetVersion.value
        val resetOccurred = full || curReset != observedShelfReset
        if (resetOccurred) {
            shownRevision = 0
            observedShelfReset = curReset
        }
        val curPcOnNetwork = pcOnNetwork()
        val curPcName = settings.pcName.orEmpty()
        val curMultiCategory = settings.pcMultiCategory
        val curDeviceName = settings.effectiveDeviceName()
        val curHost = settings.lastLanHost
        val prev = _state.value
        if (!force &&
            !resetOccurred &&
            observedShelfVersion == curVersion &&
            prev.pcOnNetwork == curPcOnNetwork &&
            prev.pcName == curPcName &&
            prev.pcMultiCategory == curMultiCategory &&
            prev.deviceName == curDeviceName &&
            prev.pcHost == curHost
        ) {
            return@synchronized
        }
        val app = getApplication<Application>()
        val cats: List<ShelfCategory>
        val items: List<ShelfItem>
        /** The items whose picture may be new. */
        val news: List<ShelfItem>
        var knownThumbs = prev.shelfThumbPaths
        val allSwitches: CollectionSwitches
        if (shelfDb.library.active) {
            val view = shelfDb.library.viewSince(shownRevision)
            shownRevision = view.rev
            val oldItems = if (view.full) emptyList() else rawItems
            cats = ShelfLists.updated(
                if (view.full) emptyList() else rawCategories, view.collections, view.removedCollections.keys, ShelfLists.collectionOrder, ShelfCategory::id,
            )
            items = ShelfLists.updated(oldItems, view.items, view.removedItems.keys, ShelfLists.itemOrder, ShelfItem::id)
            news = view.items
            allSwitches = CollectionSwitches(shared = view.allShared, cloud = view.allCloud)
            val gone = view.removedItems.keys + view.items.mapNotNull { item -> item.id.takeIf { item.secret != null } }
            if (gone.isNotEmpty()) knownThumbs = knownThumbs - gone
        } else {
            shownRevision = 0
            val mirror = shelfDb.readEffectiveMirror()
            cats = mirror.categories.values.sortedWith(ShelfLists.collectionOrder)
            items = mirror.items.values.sortedWith(ShelfLists.itemOrder)
            news = items
            allSwitches = CollectionSwitches(shared = true, cloud = false)
        }
        rawCategories = cats
        rawItems = items
        val (shownCats, shownItems) = applyPendingDeletion(cats, items, pendingDeletion)
        val inCloud = prev.cloud
        val pending = if (inCloud.email != null && inCloud.everywhere) inCloud.waiting else shelfDb.unsentCount
        val savedFiles = SavedFiles.present(app)
        val onlyInCloud = if (inCloud.email == null) emptySet()
        else cloud.onlyThere(shownItems.mapNotNull { item -> item.sha256.takeIf { item.has_file && it !in savedFiles } })
        val quarantined = shelfDb.listQuarantinedOps()
        val syncedAt = shelfDb.lastSyncedAtMs
        val unsupported = shelfDb.pcUnsupported
        val recents = shelfDb.recentCategoryOrder()
        val thumbs = HashMap<String, String>()
        for (item in news) {
            if (item.has_thumb && item.id !in knownThumbs) {
                ShelfCache.existingThumbPath(app, item.id, item.sha256)?.let { thumbs[item.id] = it }
            }
        }
        observedShelfVersion = curVersion
        _state.update {
            it.copy(
                shelfCategories = shownCats,
                shelfItems = shownItems,
                sharedCollections = shelfDb.library.active,
                allSwitches = allSwitches,
                shelfPendingCount = pending,
                onlyInCloud = onlyInCloud,
                savedFiles = savedFiles,
                quarantinedOps = quarantined,
                shelfLastSyncedAtMs = syncedAt,
                shelfUnsupported = unsupported,
                shelfThumbPaths = (if (knownThumbs === prev.shelfThumbPaths) it.shelfThumbPaths else it.shelfThumbPaths.filterKeys { id -> id in knownThumbs }) + thumbs,
                recentCategoryIds = recents,
                deviceName = curDeviceName,
                pcHost = curHost,
                pcName = curPcName,
                pcMultiCategory = curMultiCategory,
                pcOnNetwork = curPcOnNetwork,
                revokedByPc = settings.revokedByPc,
                revokedPcName = settings.revokedPcName.orEmpty(),
                hasLockKey = shelfDb.library.locked.hasKey,
            )
        }
        refreshLocked()
    }

    // ---- Locked collections and protected items (docs/LOCKED_COLLECTIONS.md) ----
    // Whatever shows something here is called after the unlock of the phone.

    /** One unlock opens all locked collections. */
    fun openLocked() {
        val boxes = OpenedBoxes()
        opened = boxes
        viewModelScope.launch(Dispatchers.IO) { synchronized(shelfRefresh) { refreshLocked() } }
    }

    /** "Lock now", and whenever the app leaves the screen. */
    fun closeLocked() {
        opened = null
        rawLocked = emptyList()
        hideRevealed()
        _state.update { it.copy(lockedOpen = false, lockedItems = emptyList(), lockedUnreadable = 0) }
        OpenedFiles.left(getApplication())
    }

    /** Guarded by [shelfRefresh]. */
    private fun refreshLocked() {
        val boxes = opened
        if (boxes == null) {
            rawLocked = emptyList()
            return
        }
        val list = try {
            shelfDb.library.locked.open(boxes)
        } catch (e: IOException) {
            viewModelScope.launch { closeLocked() }
            return message(explain(e, "Couldn't open your locked collections. Try again."))
        }
        rawLocked = if (opened === boxes) list.items else emptyList()
        val (_, items) = applyPendingDeletion(emptyList(), list.items, pendingDeletion)
        // They may have been locked again while this was reading.
        _state.update { if (opened !== boxes) it else it.copy(lockedOpen = true, lockedItems = items, lockedUnreadable = list.unreadable) }
    }

    /** Shows a protected item for a minute. */
    suspend fun reveal(item: ShelfItem) {
        val turn = ++showing
        val shown = withContext(Dispatchers.IO) {
            try {
                LockedContent.read(getApplication(), item.id)?.let { LockedContent.shown(item, it) }
            } catch (e: IOException) {
                message(explain(e, "Couldn't open this item. Try again."))
                null
            }
        } ?: return
        if (turn != showing) return
        _state.update { it.copy(revealed = shown) }
        hideAgain?.cancel()
        hideAgain = viewModelScope.launch {
            delay(REVEAL_MS)
            hideRevealed()
        }
    }

    fun hideRevealed() {
        showing++
        hideAgain?.cancel()
        _state.update { it.copy(revealed = null) }
    }

    /** The text of an encrypted item, or null after saying why it cannot be read. */
    suspend fun readLocked(item: ShelfItem): OpenedItem? = withContext(Dispatchers.IO) {
        try {
            LockedContent.read(getApplication(), item.id)
        } catch (e: IOException) {
            message(explain(e, "Couldn't open this item. Try again."))
            null
        }
    }

    suspend fun lockedFile(item: ShelfItem): KeptFile = withContext(Dispatchers.IO) { LockedContent.file(getApplication(), item) }

    suspend fun saveLockedFile(item: ShelfItem): KeptFile = withContext(Dispatchers.IO) {
        LockedContent.save(getApplication(), item).also { if (it is KeptFile.Ready) refreshShelf(force = true) }
    }

    suspend fun lockedPicture(item: ShelfItem, large: Boolean): ByteArray? =
        withContext(Dispatchers.IO) { LockedContent.picture(getApplication(), item, opened, large) }

    /** [done] is only called when it worked. Otherwise the reason was shown. */
    fun lockCategory(id: String, done: () -> Unit) = act(done, "Couldn't lock this collection. Try again.") { shelfDb.lockCategory(id) }

    fun removeCategoryLock(id: String, done: () -> Unit) = act(done, "Couldn't remove the lock. Try again.") { shelfDb.removeCategoryLock(id) }

    private fun act(done: () -> Unit, otherwise: String, change: () -> Unit) {
        viewModelScope.launch { if (changed(otherwise, change)) done() }
    }

    /** Takes an item out of its locked collections, to another one or to All. */
    fun moveOutOfLocked(item: ShelfItem, place: String, done: () -> Unit) = act(done, "Couldn't move this item. Try again.") {
        LockedContent.bringPlain(getApplication(), item)
        shelfDb.library.locked.moveOut(item.id, place)
    }

    fun protect(item: ShelfItem, done: () -> Unit) = act(done, "Couldn't protect this item. Try again.") {
        LockedContent.bringPlain(getApplication(), item)
        shelfDb.library.locked.protect(item.id)
    }

    fun unprotect(item: ShelfItem, done: () -> Unit) = act(done, "Couldn't open this item. Try again.") {
        LockedContent.bringPlain(getApplication(), item)
        shelfDb.library.locked.unprotect(item.id)
    }

    /** False after saying why it did not work. */
    private suspend fun changed(otherwise: String, change: () -> Unit): Boolean = withContext(Dispatchers.IO) {
        val done = try {
            change()
            true
        } catch (e: IOException) {
            message(explain(e, otherwise))
            false
        }
        refreshShelf()
        replayNudge.trySend(Unit)
        done
    }

    private enum class ConnectedExit {
        DISCONNECTED,
        NETWORK_CHANGED,
        REVOKED,
        STOPPED,
    }

    private data class ReconnectWake(
        val wokeEarly: Boolean,
        val mdnsEndpoint: LanEndpoint? = null,
    )

    /**
     * While the app is on screen:
     *  - Tracks [ConnectionState] (`CONNECTING`, `CONNECTED`, `OFFLINE`, `NEEDS_PAIRING`).
     *  - Reconnects immediately on foreground entry, Wi-Fi/Ethernet change, or mDNS discovery;
     *    otherwise backs off exponentially from 0.5 s up to 60 s via [ReconnectBackoff].
     *  - Once connected, shares the single [LanSession] keep-alive client across the existing
     *    outbox long-poll, shelf changes long-poll, and pending-op replay loop.
     */
    suspend fun syncWhileVisible() = coroutineScope {
        val app = getApplication<Application>()
        val receiver = OutboxReceiver(app)
        val networkNudge = Channel<Unit>(Channel.CONFLATED)

        val networkObserver = launch {
            Device.networkChanges.drop(1).collect {
                networkNudge.trySend(Unit)
                shelfSync.interruptLongPoll()
            }
        }

        // Immediate pending-op replay when the user makes an edit while the app is open,
        // with live transient backoff (1s → 3s → 10s → 30s → 60s + up to 20% jitter).
        val replayJob = launch {
            for (unit in replayNudge) {
                reconnectNudge.trySend(Unit)
                var attempt = 0
                while (currentCoroutineContext().isActive) {
                    val summary = withContext(Dispatchers.IO) { shelfSync.replayPendingNow() }
                    if (summary.revoked) {
                        onRevokedInUi()
                        return@launch
                    }
                    withContext(Dispatchers.IO) { refreshShelf() }
                    if (summary.remaining == 0) break
                    if (!summary.stoppedByNetwork) break
                    OutboxScheduler.checkSoon(app)
                    val waitMs = ShelfRetryBackoff.delayMs(attempt)
                    attempt++
                    delay(waitMs)
                    if (!Device.onLocalNetwork(app)) break
                }
            }
        }

        try {
            var backoffAttempt = 0
            var pendingMdnsHints: List<LanEndpoint> = emptyList()

            while (currentCoroutineContext().isActive) {
                val hasPairing = withContext(Dispatchers.IO) { store.hasPairing() }
                if (!hasPairing) {
                    setConnectionState(ConnectionState.NEEDS_PAIRING)
                    return@coroutineScope
                }
                if (store.hasGroup()) {
                    followDevices(app)
                    if (store.hasGroup()) delay(5_000)
                    continue
                }

                val localNet = withContext(Dispatchers.IO) { Device.localNetwork(app) }
                if (localNet == null) {
                    setConnectionState(ConnectionState.OFFLINE)
                    settings.pcOnNetwork = false
                    select<Unit> {
                        networkNudge.onReceive { }
                        reconnectNudge.onReceive { }
                    }
                    backoffAttempt = 0
                    pendingMdnsHints = emptyList()
                    continue
                }

                setConnectionState(ConnectionState.CONNECTING)
                val loopJob = currentCoroutineContext()[Job]
                val hints = pendingMdnsHints
                pendingMdnsHints = emptyList()
                val obtained = try {
                    withContext(Dispatchers.IO + NonCancellable) {
                        LanSession.obtain(
                            app,
                            network = localNet,
                            mdnsHints = hints,
                            shouldStop = { loopJob?.isActive == false },
                        )
                    }
                } catch (e: LanRevoked) {
                    withContext(Dispatchers.IO) { RevocationHandler.handleRevoked(app, e) }
                    onRevokedInUi()
                    return@coroutineScope
                }

                if (obtained == null) {
                    setConnectionState(ConnectionState.OFFLINE)
                    val delayMs = ReconnectBackoff.delayMs(backoffAttempt, Random.nextDouble())
                    val wake = waitForForegroundReconnect(app, delayMs, networkNudge)
                    if (wake.wokeEarly) {
                        backoffAttempt = 0
                        pendingMdnsHints = listOfNotNull(wake.mdnsEndpoint)
                    } else {
                        backoffAttempt++
                    }
                    continue
                }

                backoffAttempt = 0
                if (obtained.computerId != null) continue
                setConnectionState(ConnectionState.CONNECTED)
                withContext(Dispatchers.IO) { refreshShelf() }

                val exit = runConnectedLoops(app, receiver, networkNudge)
                when (exit) {
                    ConnectedExit.REVOKED -> {
                        onRevokedInUi()
                        return@coroutineScope
                    }
                    ConnectedExit.STOPPED -> return@coroutineScope
                    ConnectedExit.NETWORK_CHANGED -> {
                        backoffAttempt = 0
                        pendingMdnsHints = emptyList()
                        setConnectionState(ConnectionState.CONNECTING)
                    }
                    ConnectedExit.DISCONNECTED -> {
                        setConnectionState(ConnectionState.OFFLINE)
                        if (withContext(Dispatchers.IO) { Device.onLocalNetwork(app) }) {
                            val delayMs = ReconnectBackoff.delayMs(backoffAttempt, Random.nextDouble())
                            val wake = waitForForegroundReconnect(app, delayMs, networkNudge)
                            if (wake.wokeEarly) {
                                backoffAttempt = 0
                                pendingMdnsHints = listOfNotNull(wake.mdnsEndpoint)
                            } else {
                                backoffAttempt++
                            }
                        }
                    }
                }
            }
        } finally {
            shelfSync.interruptLongPoll()
            networkObserver.cancel()
            replayJob.cancel()
            networkNudge.close()
        }
    }

    /** While the app is open, every computer that can be reached is linked and tells what is new. */
    private suspend fun followDevices(app: Application) = coroutineScope {
        val status = launch {
            DeviceLinks.online.collectLatest { online ->
                if (online.isEmpty()) {
                    setConnectionState(ConnectionState.CONNECTING)
                    delay(CONNECTING_MS)
                }
                setConnectionState(if (online.isEmpty()) ConnectionState.OFFLINE else ConnectionState.CONNECTED)
            }
        }
        try {
            DeviceLinks.hold(app, onScreen = true)
        } finally {
            status.cancel()
            // What no computer has yet is sent as soon as one can be reached.
            withContext(NonCancellable + Dispatchers.IO) { if (shelfDb.unsentCount > 0) OutboxScheduler.checkSoon(app) }
        }
    }

    private suspend fun waitForForegroundReconnect(
        app: Application,
        delayMs: Long,
        networkNudge: Channel<Unit>,
    ): ReconnectWake {
        val (net, fp) = withContext(Dispatchers.IO) {
            Device.localNetwork(app) to store.loadPairing()?.lanFingerprint
        }
        val mdnsHit = Channel<LanEndpoint>(Channel.CONFLATED)
        val browser = if (net != null && fp != null) {
            MdnsBrowser(
                context = app,
                pinnedFingerprint = fp,
                network = net,
                onEndpoint = { ep -> mdnsHit.trySend(ep) },
            ).also { it.start() }
        } else {
            null
        }
        return try {
            withTimeoutOrNull(delayMs) {
                select<ReconnectWake> {
                    networkNudge.onReceive { ReconnectWake(wokeEarly = true) }
                    reconnectNudge.onReceive { ReconnectWake(wokeEarly = true) }
                    mdnsHit.onReceive { ep -> ReconnectWake(wokeEarly = true, mdnsEndpoint = ep) }
                }
            } ?: ReconnectWake(wokeEarly = false)
        } finally {
            try { browser?.close() } catch (_: Exception) {}
            mdnsHit.close()
        }
    }

    private suspend fun runConnectedLoops(
        app: Application,
        receiver: OutboxReceiver,
        networkNudge: Channel<Unit>,
    ): ConnectedExit {
        val reason = AtomicReference<ConnectedExit?>(null)
        try {
            coroutineScope {
                fun finishWith(exit: ConnectedExit) {
                    if (reason.compareAndSet(null, exit)) {
                        shelfSync.interruptLongPoll()
                        this.cancel()
                    }
                }

                // Watch for network switches while connected so we reconnect immediately.
                launch {
                    networkNudge.receive()
                    finishWith(ConnectedExit.NETWORK_CHANGED)
                }

                // The computer was updated and has taken this phone among the user's devices.
                launch {
                    DataChangeBus.devicesVersion.first { store.hasGroup() }
                    finishWith(ConnectedExit.NETWORK_CHANGED)
                }

                // 1. Outbox long-poll (PC -> phone quick sends)
                launch {
                    val job = currentCoroutineContext()[Job]
                    var idleMs = 0L
                    while (currentCoroutineContext().isActive) {
                        val started = android.os.SystemClock.elapsedRealtime()
                        val r = withContext(Dispatchers.IO + NonCancellable) {
                            receiver.check(Outbox.MAX_WAIT_SECS, shouldStop = { job?.isActive == false })
                        }
                        when (r) {
                            OutboxReceiver.Outcome.Revoked -> {
                                finishWith(ConnectedExit.REVOKED)
                                return@launch
                            }
                            OutboxReceiver.Outcome.PcNotFound,
                            OutboxReceiver.Outcome.OffNetwork,
                            -> {
                                finishWith(ConnectedExit.DISCONNECTED)
                                return@launch
                            }
                            OutboxReceiver.Outcome.Stopped -> {
                                OutboxScheduler.checkSoon(app)
                                finishWith(ConnectedExit.STOPPED)
                                return@launch
                            }
                            else -> Unit
                        }
                        if (r is OutboxReceiver.Outcome.Checked && r.received > 0) refreshFromPc()
                        idleMs = OutboxPolling.nextDelayMs(r, idleMs, android.os.SystemClock.elapsedRealtime() - started)
                        if (idleMs > 0) delay(idleMs)
                    }
                }

                // 2. Shelf shared-categories long-poll (two-way mirror)
                launch {
                    val job = currentCoroutineContext()[Job]
                    var idleMs = 0L
                    while (currentCoroutineContext().isActive) {
                        val started = android.os.SystemClock.elapsedRealtime()
                        val r = withContext(Dispatchers.IO + NonCancellable) {
                            shelfSync.syncOnce(ShelfSync.MAX_WAIT_SECS, shouldStop = { job?.isActive == false })
                        }
                        when (r) {
                            ShelfSyncManager.Outcome.Revoked -> {
                                finishWith(ConnectedExit.REVOKED)
                                return@launch
                            }
                            ShelfSyncManager.Outcome.PcNotFound,
                            ShelfSyncManager.Outcome.OffNetwork,
                            -> {
                                withContext(Dispatchers.IO) { refreshShelf() }
                                finishWith(ConnectedExit.DISCONNECTED)
                                return@launch
                            }
                            else -> Unit
                        }
                        if (r is ShelfSyncManager.Outcome.Synced || r == ShelfSyncManager.Outcome.Unsupported) {
                            withContext(Dispatchers.IO) { refreshShelf() }
                        }
                        idleMs = ShelfPolling.nextDelayMs(r, idleMs, android.os.SystemClock.elapsedRealtime() - started)
                        if (idleMs > 0) delay(idleMs)
                    }
                }
            }
        } catch (e: CancellationException) {
            if (reason.get() == null) throw e
        }
        return reason.get() ?: ConnectedExit.DISCONNECTED
    }

    /** Backwards-compatible alias for tests or callers expecting the old name. */
    suspend fun receiveFromPcWhileVisible() = syncWhileVisible()

    fun dismissFromPc(e: ReceivedEntry) {
        viewModelScope.launch(Dispatchers.IO) { outboxStore.dismissReceived(e.id) }
    }

    fun copyFromPc(e: ReceivedEntry) { e.text?.let { FromPcIntents.copy(getApplication(), it) } }

    fun finishDownloads() {
        viewModelScope.launch(Dispatchers.IO) { OutboxScheduler.finishDownloads(getApplication()) }
    }

    /** Approves a >100 MB pending outbox file from the in-app list and starts downloading it. */
    fun downloadPendingFromPc(item: PendingOutboxDownload, onStatus: (String) -> Unit = {}) {
        val app = getApplication<Application>()
        viewModelScope.launch {
            val onWifi = withContext(Dispatchers.IO) {
                outboxStore.approveDownload(item.id)
                FromPcNotifications.dismiss(app, OutboxActions.notificationId(item.id))
                refreshFromPc()
                OutboxScheduler.checkSoon(app)
                Device.onLocalNetwork(app)
            }
            onStatus(if (onWifi) "Downloading ${item.name}…" else DOWNLOADS_LATER)
            if (onWifi) {
                withContext(Dispatchers.IO) {
                    val outcome = OutboxReceiver(app).check(waitSecs = 0)
                    if (outcome == OutboxReceiver.Outcome.Revoked) onRevokedInUi()
                    refreshFromPc()
                }
            }
        }
    }

    // ---- Two-way shelf actions (optimistic local overlay + queued replay) ----

    /** [onResult] gets what to say and whether everything is in step now. */
    fun syncShelfNow(onResult: (String, Boolean) -> Unit = { _, _ -> }) {
        if (!manualSyncRunning.compareAndSet(false, true)) {
            onResult("Already syncing", false)
            return
        }
        reconnectNudge.trySend(Unit)
        val throughCloud = _state.value.cloud.run { email != null && !signInAgain }
        if (throughCloud) cloud.ask()
        viewModelScope.launch {
            try {
                val app = getApplication<Application>()
                if (_state.value.devices.run { isNotEmpty() && none { it.computer } }) return@launch
                if (_state.value.connectionState == ConnectionState.OFFLINE) {
                    setConnectionState(ConnectionState.CONNECTING)
                }
                val r = withContext(Dispatchers.IO) {
                    val outcome = shelfSync.syncNow()
                    if (outcome == ShelfSyncManager.Outcome.Revoked) {
                        outcome
                    } else {
                        // Also piggyback a non-blocking outbox check.
                        val outboxOutcome = OutboxReceiver(app).check(waitSecs = 0)
                        if (outboxOutcome is OutboxReceiver.Outcome.Checked && outboxOutcome.received > 0) {
                            refreshFromPc()
                        }
                        refreshShelf()
                        outcome
                    }
                }
                when (r) {
                    ShelfSyncManager.Outcome.Revoked -> onRevokedInUi()
                    ShelfSyncManager.Outcome.Unpaired -> setConnectionState(ConnectionState.NEEDS_PAIRING)
                    is ShelfSyncManager.Outcome.Synced -> setConnectionState(ConnectionState.CONNECTED)
                    ShelfSyncManager.Outcome.OffNetwork,
                    ShelfSyncManager.Outcome.PcNotFound,
                    -> setConnectionState(ConnectionState.OFFLINE)
                    else -> Unit
                }
                val away = r == ShelfSyncManager.Outcome.OffNetwork || r == ShelfSyncManager.Outcome.PcNotFound
                if (!(away && throughCloud)) onResult(SyncNowStatus.messageFor(r, settings.pcName.orEmpty()), r is ShelfSyncManager.Outcome.Synced)
            } finally {
                manualSyncRunning.set(false)
            }
        }
    }

    fun setInstantReceive(enabled: Boolean) {
        val app = getApplication<Application>()
        settings.instantReceiveEnabled = enabled
        val effective = if (enabled) InstantReceiveService.start(app) else {
            InstantReceiveService.stop(app)
            false
        }
        if (enabled && !effective) {
            settings.instantReceiveEnabled = false
        }
        _state.update { it.copy(instantReceiveEnabled = settings.instantReceiveEnabled) }
    }

    fun setDeviceName(name: String) {
        viewModelScope.launch(Dispatchers.IO) {
            val app = getApplication<Application>()
            settings.deviceName = name
            if (store.hasGroup()) {
                YourDevices.refreshOwn(app)
                refreshShelf()
                return@launch
            }
            LanSession.invalidate()
            refreshShelf()
            // Immediately propagate the new X-Cloudwind-Device-Name via a lightweight LAN hello,
            // even while the foreground long-poll holds ShelfSyncManager.syncLock.
            try {
                LanSession.obtain(app)
            } catch (e: LanRevoked) {
                RevocationHandler.handleRevoked(app, e)
                onRevokedInUi()
                return@launch
            }
            refreshShelf()
        }
    }


    fun toggleFavorite(item: ShelfItem) {
        viewModelScope.launch { changed(NOT_SAVED) { shelfDb.enqueueUpdateItem(item.id, favorite = !item.favorite) } }
    }

    fun moveItemCategory(item: ShelfItem, newCategoryId: String) {
        if (item.category == newCategoryId) return
        viewModelScope.launch { changed(NOT_SAVED) { shelfDb.enqueueUpdateItem(item.id, categoryId = newCategoryId) } }
    }

    fun addItemToCategory(item: ShelfItem, categoryId: String) {
        val already = if (categoryId == dev.cloudwind.core.SharedLibrary.ALL_UID) item.inAll else item.isInCategory(categoryId)
        if (already) return
        viewModelScope.launch { changed(NOT_SAVED) { shelfDb.enqueueUpdateItem(item.id, addCategoryId = categoryId) } }
    }

    fun removeItemFromCategory(item: ShelfItem, categoryId: String) {
        val isAll = categoryId == dev.cloudwind.core.SharedLibrary.ALL_UID
        val isMember = if (isAll) item.inAll else item.isInCategory(categoryId)
        if (!isMember) return
        val lastPlace = if (shelfDb.library.active) item.placesCount <= 1 else item.effectiveCategories.size <= 1
        if (lastPlace) return
        viewModelScope.launch(Dispatchers.IO) {
            shelfDb.enqueueRemoveFromPlace(item.id, categoryId)
            refreshShelf()
            replayNudge.trySend(Unit)
        }
    }

    fun removeItemFromPlace(item: ShelfItem, placeId: String) {
        viewModelScope.launch(Dispatchers.IO) {
            shelfDb.enqueueRemoveFromPlace(item.id, placeId)
            refreshShelf()
            replayNudge.trySend(Unit)
        }
    }

    /** Schedules single or multi-item delete with a 4.2 s Undo window; commits to DB/sync only when Undo expires or app backgrounds. */
    fun scheduleDeleteItems(items: List<ShelfItem>, place: String?): Boolean {
        val eligible = items.filterNot { it.favorite }
        if (eligible.isEmpty()) {
            message("Unstar to delete")
            return false
        }
        val effectivePlace = place.takeIf { _state.value.sharedCollections }
        val msg = deleteToastMessage(eligible, effectivePlace)
        stagePendingDeletion(PendingDeletion.Items(eligible.map { it.id }, effectivePlace, msg))
        return true
    }

    /**
     * Deletes what is in the collection, with Undo; the collection stays. [everywhere] also deletes what is in
     * other places too. Starred and locked items stay.
     */
    fun scheduleClearCategory(category: ShelfCategory, everywhere: Boolean) {
        val (clear, keep) = synchronized(shelfRefresh) { clearedItems(rawItems + rawLocked, category.id) }
        if (clear.isEmpty()) return message(if (keep > 0) "Starred kept" else "Nothing to clear")
        val place = category.id.takeIf { !everywhere }
        val msg = if (keep > 0) "Cleared · starred kept" else "Cleared"
        stagePendingDeletion(PendingDeletion.Items(clear, place, msg))
    }

    /** Schedules collection deletion with a 4.2 s Undo window; commits to DB/sync only when Undo expires or app backgrounds. */
    fun scheduleDeleteCategory(category: ShelfCategory) {
        stagePendingDeletion(PendingDeletion.Category(category.id, category.name))
    }

    private fun stagePendingDeletion(next: PendingDeletion) {
        commitPendingDelete()
        val seq: Long
        synchronized(pendingDeleteLock) {
            pendingDeletion = next
            seq = ++pendingUndoSeq
            pendingDeleteJob?.cancel()
            pendingDeleteJob = viewModelScope.launch {
                delay(UNDO_DELETE_MS)
                withContext(Dispatchers.IO) { commitPendingDelete(expectedSeq = seq) }
            }
        }
        val (cats, items) = synchronized(shelfRefresh) { applyPendingDeletion(rawCategories, rawItems, next) }
        val locked = synchronized(shelfRefresh) { applyPendingDeletion(emptyList(), rawLocked, next).second }
        _state.update {
            it.copy(
                shelfCategories = cats,
                shelfItems = items,
                lockedItems = if (it.lockedOpen) locked else emptyList(),
                pendingUndo = PendingUndo(seq, next.message),
            )
        }
    }

    fun undoPendingDelete() {
        synchronized(pendingDeleteLock) {
            pendingDeleteJob?.cancel()
            pendingDeleteJob = null
            if (pendingDeletion == null) return
            pendingDeletion = null
        }
        val (cats, items) = synchronized(shelfRefresh) { rawCategories to rawItems }
        val locked = synchronized(shelfRefresh) { rawLocked }
        _state.update {
            it.copy(
                shelfCategories = cats,
                shelfItems = items,
                lockedItems = if (it.lockedOpen) locked else emptyList(),
                pendingUndo = null,
            )
        }
    }

    /** Commits any pending delete immediately (called on Undo timer expiry, onStop, onCleared, or before destructive transitions). */
    fun commitPendingDelete(expectedSeq: Long? = null) {
        val toCommit = synchronized(pendingDeleteLock) {
            if (expectedSeq != null && pendingUndoSeq != expectedSeq) return
            pendingDeleteJob?.cancel()
            pendingDeleteJob = null
            val current = pendingDeletion ?: return
            pendingDeletion = null
            current
        }
        _state.update { it.copy(pendingUndo = null) }
        when (toCommit) {
            is PendingDeletion.Items -> {
                for (id in toCommit.ids) {
                    if (toCommit.place != null) shelfDb.enqueueRemoveFromPlace(id, toCommit.place)
                    else shelfDb.enqueueDeleteItem(id)
                }
            }
            is PendingDeletion.Category -> shelfDb.enqueueDeleteCategory(toCommit.id)
        }
        cloud.noteLocalEdit()
        refreshShelf()
        replayNudge.trySend(Unit)
    }

    fun deleteItem(item: ShelfItem) {
        viewModelScope.launch(Dispatchers.IO) {
            shelfDb.enqueueDeleteItem(item.id)
            refreshShelf()
            replayNudge.trySend(Unit)
        }
    }

    fun restoreItem(itemId: String, places: List<String>) {
        viewModelScope.launch(Dispatchers.IO) {
            shelfDb.enqueueRestoreItem(itemId, places)
            refreshShelf()
            replayNudge.trySend(Unit)
        }
    }

    fun createCategory(name: String, color: String?, switches: CollectionSwitches = CollectionSwitches()) {
        val clean = name.trim()
        if (clean.isEmpty()) return
        viewModelScope.launch(Dispatchers.IO) {
            shelfDb.enqueueCreateCategory(clean, color, shared = switches.shared, cloud = switches.cloud)
            refreshShelf()
            replayNudge.trySend(Unit)
        }
    }

    fun updateCategory(
        categoryId: String,
        name: String?,
        color: String?,
        switches: CollectionSwitches? = null,
        removeFromDrive: Boolean = false,
    ) {
        viewModelScope.launch(Dispatchers.IO) {
            shelfDb.enqueueUpdateCategory(categoryId, name?.trim()?.takeIf { it.isNotEmpty() }, color)
            switches?.let { shelfDb.setCategorySwitches(categoryId, it.shared, it.cloud, removeFromDrive) }
            refreshShelf()
            replayNudge.trySend(Unit)
        }
    }

    fun updateAllSwitches(shared: Boolean, cloud: Boolean, removeFromDrive: Boolean = false) {
        viewModelScope.launch(Dispatchers.IO) {
            shelfDb.setAllSwitches(shared, cloud, removeFromDrive)
            refreshShelf(force = true)
            replayNudge.trySend(Unit)
        }
    }

    fun deleteCategory(categoryId: String) {
        viewModelScope.launch(Dispatchers.IO) {
            shelfDb.enqueueDeleteCategory(categoryId)
            refreshShelf()
            replayNudge.trySend(Unit)
        }
    }

    fun moveQuarantinedToCategory(opId: Long, newCategoryId: String) {
        viewModelScope.launch(Dispatchers.IO) {
            try {
                shelfDb.requeueQuarantinedOpToCategory(opId, newCategoryId)
            } catch (_: IOException) {
                // The collection or the file is gone: the edit keeps waiting for a decision.
            }
            refreshShelf()
            replayNudge.trySend(Unit)
            OutboxScheduler.checkSoon(getApplication())
        }
    }

    fun quickSendQuarantined(q: QuarantinedShelfOp, onResult: (String) -> Unit = {}) {
        viewModelScope.launch {
            val app = getApplication<Application>()
            val msg = withContext(Dispatchers.IO) {
                try {
                    val queue = SendQueue(app)
                    when (val op = q.op) {
                        is PendingShelfOp.AddFileItem -> {
                            val file = File(op.stagedPath)
                            if (!file.exists()) {
                                shelfDb.deleteQuarantinedOp(q.opId, deleteStagedFile = false)
                                return@withContext "This file is no longer on this phone"
                            }
                            queue.enqueueStagedFile(op.name, file, SendDelivery.QUICK)
                            shelfDb.deleteQuarantinedOp(q.opId, deleteStagedFile = false)
                        }
                        is PendingShelfOp.AddTextItem -> {
                            queue.stageText(op.text, SendDelivery.QUICK)
                            shelfDb.deleteQuarantinedOp(q.opId, deleteStagedFile = false)
                        }
                        else -> return@withContext "This change can't be sent with Drop"
                    }
                    SendScheduler.enqueueBackground(app)
                    if (Device.onLocalNetwork(app)) "Sending…" else waitingForPc(settings)
                } catch (e: Exception) {
                    explain(e, "Couldn't send this. Try again.")
                }
            }
            withContext(Dispatchers.IO) { refreshShelf() }
            onResult(msg)
        }
    }

    fun deleteQuarantined(opId: Long) {
        viewModelScope.launch(Dispatchers.IO) {
            shelfDb.deleteQuarantinedOp(opId, deleteStagedFile = true)
            refreshShelf()
        }
    }

    /** The computers to choose from before a Quick Send; empty when there is nothing to choose. */
    internal fun sendChoices(): List<SendTarget> = SendTargets.choices(getApplication(), DeviceLinks.online.value)

    /** Sends picked files through the same Quick Send pipeline as the system Share sheet. */
    fun quickSendPickedFiles(uris: List<Uri>, target: SendTarget? = null, onResult: (String) -> Unit = {}) {
        if (uris.isEmpty()) return
        viewModelScope.launch {
            val outcome = withContext(Dispatchers.IO) {
                SendPipeline.quickSendUris(getApplication(), uris, target = target)
            }
            if (outcome != QuickSendOutcome.Empty) {
                onResult(outcome.toastMessage())
            }
        }
    }

    /** Adds picked files directly into a synced category via the same pipeline as the Share sheet. */
    fun addPickedFilesToCategory(
        categoryId: String,
        categoryName: String,
        uris: List<Uri>,
        onResult: (CategoryAddOutcome) -> Unit = {},
    ) {
        if (uris.isEmpty()) return
        viewModelScope.launch {
            val outcome = withContext(Dispatchers.IO) {
                val res = SendPipeline.addUrisToCategory(
                    ctx = getApplication(),
                    uris = uris,
                    resolveCategory = { categoryId to categoryName },
                )
                if (res is CategoryAddOutcome.Added) {
                    refreshShelf(force = true)
                    replayNudge.trySend(Unit)
                }
                res
            }
            onResult(outcome)
        }
    }

    /** Lazily fetches a visible card's thumbnail over LAN and updates UI state when ready. */
    fun requestThumb(itemId: String) {
        if (_state.value.shelfThumbPaths.containsKey(itemId)) return
        viewModelScope.launch(Dispatchers.IO) {
            val path = ShelfCache.fetchThumbIfNeeded(getApplication(), itemId) ?: return@launch
            _state.update { it.copy(shelfThumbPaths = it.shelfThumbPaths + (itemId to path)) }
        }
    }

    /** Downloads full text for a truncated (>64 KiB) clip on demand when opened or copied. */
    suspend fun loadFullText(item: ShelfItem): String? = withContext(Dispatchers.IO) {
        if (!item.has_file || PendingShelfOp.isPendingId(item.id)) return@withContext item.text
        if (item.locked && item.sha256 == null) return@withContext readLocked(item)?.text
        ShelfCache.fetchFullText(getApplication(), item.id, item.size, item.sha256)
    }

    /** The original of a picture, only when it is on this phone. */
    suspend fun localPicture(item: ShelfItem): java.io.File? = withContext(Dispatchers.IO) { ShelfCache.localFile(getApplication(), item) }

    suspend fun isFileHere(item: ShelfItem): Boolean = withContext(Dispatchers.IO) { ShelfCache.isHere(getApplication(), item) }

    /** Downloads a clip's file on demand (never in the background) and keeps it on the phone. */
    suspend fun keepClipFile(item: ShelfItem): KeptFile = withContext(Dispatchers.IO) {
        if (PendingShelfOp.isPendingId(item.id)) return@withContext KeptFile.Failed("This is still on its way to your computer. Try again in a moment.")
        ShelfCache.keepFile(getApplication(), item).also { result ->
            if (result is KeptFile.Ready) _state.update {
                it.copy(
                    onlyInCloud = item.sha256?.let(it.onlyInCloud::minus) ?: it.onlyInCloud,
                    savedFiles = if (result.saved) it.savedFiles + SavedFiles.key(item) else it.savedFiles,
                )
            }
        }
    }

    /** Fast FTS4 search across synced items plus in-memory matching for pending optimistic items. */
    suspend fun searchShelfIds(query: String): Set<String>? = withContext(Dispatchers.IO) {
        val q = query.trim()
        if (q.isEmpty()) return@withContext null
        val fts = shelfDb.searchItemIds(q).orEmpty()
        val extra = _state.value.shelfItems
            .filter { ShelfMirrorEngine.matchesQuery(it, q) }
            .map { it.id }
        fts + extra
    }

    fun refresh() {
        viewModelScope.launch(Dispatchers.IO) {
            refreshFromPc()
            refreshShelf()
            val app = getApplication<Application>()
            val paired = YourDevices.current(app) != null || store.loadPairing() != null
            val pcOnline = pcOnNetwork()
            _state.update { cur ->
                val nextConn = when {
                    !paired -> ConnectionState.NEEDS_PAIRING
                    cur.connectionState == ConnectionState.CONNECTING -> ConnectionState.CONNECTING
                    pcOnline -> ConnectionState.CONNECTED
                    else -> ConnectionState.OFFLINE
                }
                cur.withConnectionState(nextConn).copy(
                    loaded = true,
                    paired = paired,
                    nowSecs = System.currentTimeMillis() / 1000,
                )
            }
        }
    }

    fun message(text: String?) = _state.update { it.copy(message = text) }

    /** Called with the text of a scanned or pasted pairing code. */
    fun pair(text: String) {
        val p = Pairing.parse(text)
        if (p == null) { message("That isn't a Perch code. Open Add a device in Perch on your computer and use the code shown there."); return }
        _state.update { it.copy(busy = true, message = null) }
        viewModelScope.launch {
            val app = getApplication<Application>()
            val enrollment = try {
                withContext(Dispatchers.IO) {
                    if (p.meeting != null) LanSession.enrollInvitation(app, p, settings.effectiveDeviceName())
                    else LanSession.tryEnrollAtPair(app, p, settings.effectiveDeviceName())
                }
            } catch (error: IOException) {
                val text = if (error is LanInvalidPairToken || error is LanRevoked) "That code is no longer shown. Open Add a device on the other computer again."
                    else explain(error, "Couldn't add this phone. Open Add a device on the other computer again and scan the new code.")
                _state.update { it.copy(busy = false, message = text) }
                return@launch
            }
            val enrolled = when (enrollment) {
                is LanSession.Enrollment.Joined -> {
                    SlipstreamPush.ensureRegistered(app)
                    val status = if (enrollment.offNetwork) "Added. They sync when both are on the same Wi-Fi. To sync from anywhere, sign in with Google on both."
                        else enrollment.name?.let { "$it joined your devices" }
                    _state.update { it.copy(busy = false, message = status) }
                    refresh()
                    return@launch
                }
                is LanSession.Enrollment.Single -> enrollment.pairing
                LanSession.Enrollment.TooOld -> {
                    val pc = p.pcName ?: "that computer"
                    _state.update { it.copy(busy = false, message = "Update Perch on $pc first. The version there can't share collections between several devices.") }
                    return@launch
                }
                LanSession.Enrollment.Unreachable -> {
                    if (p.meeting != null) {
                        _state.update { it.copy(busy = false, message = "Couldn't reach the other device. Check the internet connection, or connect both to the same Wi-Fi.") }
                        return@launch
                    }
                    val first = withContext(Dispatchers.IO) {
                        !store.hasPairing() && !shelfDb.library.active && settings.earlierComputer == null && !settings.revokedByPc
                    }
                    if (!first) {
                        _state.update { it.copy(busy = false, message = "Couldn't reach ${p.pcName ?: "that computer"}. Connect this phone to the same Wi-Fi and scan again.") }
                        return@launch
                    }
                    p
                }
            }
            withContext(Dispatchers.IO) {
                val preserveDeviceName = settings.deviceName
                store.savePairing(enrolled)
                SendQueue.clearAll(app)
                OutboxStore(app).clearPendingDownloads(app)
                shelfDb.clearAll()
                ShelfCache.clearAll(app)
                LanSession.reset()
                settings.clearDiscoveryRateLimit()
                if (enrolled.lanToken == null) {
                    settings.clearLanHosts()
                    settings.pcOnNetwork = false
                }
                settings.pcName = enrolled.pcName
                settings.revokedByPc = false
                settings.revokedPcName = null
                settings.earlierComputer = null
                if (preserveDeviceName != null) settings.deviceName = preserveDeviceName
            }
            SlipstreamPush.ensureRegistered(app)
            val waiting = if (enrolled.lanToken == null) "Couldn't reach ${enrolled.pcName ?: "your computer"} yet. This phone connects by itself once both are on the same Wi-Fi." else null
            _state.update { it.copy(busy = false, message = waiting) }
            refresh()
        }
    }

    fun unpair() {
        commitPendingDelete()
        viewModelScope.launch(Dispatchers.IO) {
            val app = getApplication<Application>()
            if (store.hasGroup()) {
                // The collections belong to the user, so they stay on this phone.
                RevocationHandler.leave(app)
                refreshShelf()
                return@launch
            }
            InstantReceiveService.stop(app)
            SlipstreamWakeService.stop(app)
            SlipstreamPush.onUnpaired(app)
            OutboxScheduler.cancel(app)
            SendScheduler.cancel(app)
            SendQueue.clearAll(app)
            OutboxStore(app).clearAll(app)
            shelfDb.clearAll()
            ShelfCache.clearAll(app)
            LanSession.reset()
            fromPcStamp = -1L
            store.clear(); settings.clear()
            _state.value = UiState(loaded = true)
        }
    }

    /** Takes a lost or unused device off the list of all devices. */
    fun removeDevice(id: String) {
        viewModelScope.launch(Dispatchers.IO) {
            val app = getApplication<Application>()
            if (YourDevices.remove(app, id, cloud::sendMembership) != null && !cloud.rotateHub()) {
                message("The device was removed, but for now it can still reach your other devices over the internet. " +
                    "Perch keeps trying to end that.")
            }
        }
    }

    private companion object {
        const val CONNECTING_MS = 6_000L
        const val UNDO_DELETE_MS = 4_200L
        const val REVEAL_MS = 60_000L
        const val NOT_SAVED = "Couldn't save this change. Try again."
        val STATUS_KEYS = setOf("pc_on_network", "pc_name", "pc_multi_category", "last_lan_host", "revoked_by_pc", "revoked_pc_name", "instant_receive_enabled")
    }
}

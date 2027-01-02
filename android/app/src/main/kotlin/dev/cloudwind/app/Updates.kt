package dev.cloudwind.app

import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageInfo
import android.content.pm.PackageInstaller
import android.content.pm.PackageManager
import android.os.Build
import android.os.StatFs
import androidx.core.content.IntentCompat
import androidx.core.content.edit
import androidx.core.content.pm.PackageInfoCompat
import dev.cloudwind.core.Explained
import dev.cloudwind.core.PHONE_IS_FULL
import dev.cloudwind.core.UpdateManifest
import dev.cloudwind.core.explain
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.IOException
import java.io.OutputStream
import java.net.HttpURLConnection
import java.net.URL
import java.security.MessageDigest
import kotlin.coroutines.coroutineContext
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

enum class UpdateStep {
    OFFER,
    /** Android wants the user to allow Perch to install apps first. */
    ALLOW,
    DOWNLOAD,
    /** The system has it. */
    INSTALL,
}

data class UpdateState(
    /** The newer version, if there is one for this phone. */
    val newer: UpdateManifest? = null,
    val automatic: Boolean = true,
    /** The last look found nothing newer, and that was not long ago. */
    val upToDate: Boolean = false,
    val looking: Boolean = false,
    /** The card is on screen. */
    val open: Boolean = false,
    val step: UpdateStep = UpdateStep.OFFER,
    /** How much of the file is here, 0 to 1. */
    val progress: Float = 0f,
    val problem: String? = null,
    /** The question of the system, until it is shown. */
    val question: Intent? = null,
)

/** Looks for a new version, downloads it and hands it to the system (docs/UPDATES.md). Lives as long as the app is open. */
class Updates(
    context: Context,
    private val scope: CoroutineScope,
    private val own: String = BuildConfig.VERSION_NAME,
    private val site: String = "https://github.com/Punit-Dethe/slipstream/releases",
    private val key: String = UpdateManifest.KEY,
    private val clock: () -> Long = System::currentTimeMillis,
) {
    private val app = context.applicationContext
    private val saved = app.getSharedPreferences("updates", Context.MODE_PRIVATE)
    private val file = File(app.cacheDir, "update.apk")
    private val _state = MutableStateFlow(known())
    val state: StateFlow<UpdateState> = _state

    private var work: Job? = null
    @Volatile private var connection: HttpURLConnection? = null
    @Volatile private var session = -1

    init {
        // From a download that was interrupted, or from the version that runs now.
        file.delete()
        scope.launch { answers.collect(::answered) }
    }

    /** What the last look found. It is checked again like a new one. */
    private fun known(): UpdateState {
        val newer = saved.getString("manifest", null)
            ?.let { UpdateManifest.read(it.toByteArray(), saved.getString("signature", null).orEmpty(), key) }
            ?.takeIf(::suits)
        return UpdateState(
            newer = newer,
            automatic = saved.getBoolean("automatic", true),
            upToDate = newer == null && clock() - saved.getLong("looked", 0) in 0 until 7 * DAY,
        )
    }

    private fun suits(update: UpdateManifest) = update.android != null && UpdateManifest.isNewer(update.version, own)

    fun setAutomatic(on: Boolean) {
        saved.edit { putBoolean("automatic", on) }
        _state.update { it.copy(automatic = on) }
    }

    /** Asked every minute while the app is on screen; looks once a day. */
    suspend fun lookIfDue() {
        if (state.value.automatic && saved.getLong("due", 0) - clock() !in 1..DAY) look()
    }

    /** Returns what to tell the user if it could not look. */
    suspend fun look(): String? {
        if (state.value.looking || state.value.step != UpdateStep.OFFER) return null
        _state.update { it.copy(looking = true) }
        try {
            val (body, signature) = withContext(Dispatchers.IO) {
                fetch("$site/latest/download/update.json", 64 shl 10) to fetch("$site/latest/download/update.json.sig", 1 shl 10).decodeToString()
            }
            saved.edit { putLong("due", clock() + DAY) }
            val found = UpdateManifest.read(body, signature, key) ?: return NOT_LOOKED
            val newer = found.takeIf(::suits)
            saved.edit {
                putLong("looked", clock())
                putString("manifest", newer?.let { body.decodeToString() })
                putString("signature", newer?.let { signature })
            }
            _state.update { it.copy(newer = newer, upToDate = newer == null) }
            return null
        } catch (_: IOException) {
            // Not a whole day without a look because the phone was offline for a moment.
            saved.edit { putLong("due", clock() + HOUR) }
            return NOT_LOOKED
        } finally {
            _state.update { it.copy(looking = false) }
        }
    }

    /** There is a version the user has not been told about. */
    fun isNews(now: UpdateState): Boolean =
        now.automatic && !now.open && now.newer != null && now.newer.version != saved.getString("announced", null)

    fun open() {
        val version = state.value.newer?.version ?: return
        saved.edit { putString("announced", version) }
        _state.update { it.copy(open = true, problem = null) }
    }

    /** Later, Cancel, or the card was swiped away. */
    fun close() {
        work?.cancel()
        val (line, asked) = connection to session
        session = -1
        scope.launch(Dispatchers.IO) {
            line?.disconnect()
            if (asked >= 0) runCatching { app.packageManager.packageInstaller.abandonSession(asked) }
        }
        _state.update { it.copy(open = false, step = UpdateStep.OFFER, problem = null, question = null) }
    }

    fun update() {
        val version = state.value.newer ?: return
        val download = version.android ?: return
        if (!app.packageManager.canRequestPackageInstalls()) {
            _state.update { it.copy(open = true, step = UpdateStep.ALLOW, problem = null) }
            return
        }
        val before = work
        _state.update { it.copy(open = true, step = UpdateStep.DOWNLOAD, progress = 0f, problem = null, question = null) }
        work = scope.launch(Dispatchers.IO) {
            before?.cancelAndJoin()
            try {
                download("$site/download/slipstream-v${version.version}/${download.name}", download)
                check(version)
                coroutineContext.ensureActive()
                _state.update { it.copy(step = UpdateStep.INSTALL, progress = 1f) }
                install(download.size)
            } catch (e: Exception) {
                coroutineContext.ensureActive()
                failed(explain(e, if (e is IOException) "The download stopped. Check the internet connection and try again." else NOT_INSTALLED))
            } finally {
                file.delete()
            }
        }
    }

    /** Back from the system screen where installing is allowed. */
    fun allowed() {
        if (app.packageManager.canRequestPackageInstalls()) update()
    }

    fun asked() = _state.update { it.copy(question = null) }

    private fun failed(problem: String?) {
        session = -1
        _state.update { it.copy(step = UpdateStep.OFFER, problem = problem, question = null) }
    }

    private fun connect(address: String): HttpURLConnection = (URL(address).openConnection() as HttpURLConnection).apply {
        connectTimeout = 15_000
        readTimeout = 30_000
        useCaches = false
        // Android would name the phone and its version here.
        setRequestProperty("User-Agent", "Perch")
        setRequestProperty("Accept-Encoding", "identity")
    }

    private fun fetch(address: String, most: Int): ByteArray {
        val line = connect(address)
        try {
            if (line.responseCode != 200) throw IOException("${line.responseCode}")
            val body = ByteArrayOutputStream()
            line.inputStream.use { input ->
                val buffer = ByteArray(8 shl 10)
                while (true) {
                    val read = input.read(buffer)
                    if (read < 0) break
                    if (body.size() + read > most) throw IOException("too large")
                    body.write(buffer, 0, read)
                }
            }
            return body.toByteArray()
        } finally {
            line.disconnect()
        }
    }

    private suspend fun download(address: String, wanted: UpdateManifest.Download) {
        file.delete()
        // Once here, once with the system, and once installed.
        if (StatFs(app.cacheDir.path).availableBytes < wanted.size * 3) throw Explained(PHONE_IS_FULL)
        val line = connect(address)
        connection = line
        try {
            if (line.responseCode != 200) throw IOException("${line.responseCode}")
            val digest = MessageDigest.getInstance("SHA-256")
            var here = 0L
            line.inputStream.use { input ->
                file.outputStream().use { output ->
                    val buffer = ByteArray(64 shl 10)
                    while (true) {
                        coroutineContext.ensureActive()
                        val read = input.read(buffer)
                        if (read < 0) break
                        here += read
                        if (here > wanted.size) throw Explained(DAMAGED)
                        output.write(buffer, 0, read)
                        digest.update(buffer, 0, read)
                        val progress = (here * 100 / wanted.size) / 100f
                        if (progress != state.value.progress) _state.update { it.copy(progress = progress) }
                    }
                }
            }
            if (here < wanted.size) throw IOException("ended early")
            if (digest.digest().joinToString("") { "%02x".format(it) } != wanted.sha256) throw Explained(DAMAGED)
        } finally {
            connection = null
            line.disconnect()
        }
    }

    /** The system checks the same, but only after it has asked the user. */
    private fun check(version: UpdateManifest) {
        val manager = app.packageManager
        // Before Android 13 the signer of a file is only read with the older flag.
        @Suppress("DEPRECATION")
        val flags = PackageManager.GET_SIGNING_CERTIFICATES or PackageManager.GET_SIGNATURES
        val new = manager.getPackageArchiveInfo(file.path, flags)?.let(::ApkIdentity)
        val now = ApkIdentity(manager.getPackageInfo(app.packageName, flags))
        if (new == null || !new.replaces(now) || new.version != version.version) throw Explained(NOT_OURS)
    }

    private suspend fun install(size: Long) {
        val installer = app.packageManager.packageInstaller
        for (old in installer.mySessions) runCatching { installer.abandonSession(old.sessionId) }
        val params = PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL).apply {
            setAppPackageName(app.packageName)
            setSize(size)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) setRequireUserAction(PackageInstaller.SessionParams.USER_ACTION_NOT_REQUIRED)
        }
        val id = installer.createSession(params)
        session = id
        try {
            installer.openSession(id).use { open ->
                open.openWrite("perch", 0, size).use { output: OutputStream ->
                    file.inputStream().use { it.copyTo(output) }
                    open.fsync(output)
                }
                // The system writes its answer into the intent.
                val flags = PendingIntent.FLAG_UPDATE_CURRENT or if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) PendingIntent.FLAG_MUTABLE else 0
                val answer = PendingIntent.getBroadcast(app, id, Intent(app, UpdateReceiver::class.java), flags)
                coroutineContext.ensureActive()
                open.commit(answer.intentSender)
            }
        } catch (e: Exception) {
            runCatching { installer.abandonSession(id) }
            throw e
        }
    }

    private fun answered(answer: Intent) {
        if (answer.getIntExtra(PackageInstaller.EXTRA_SESSION_ID, -2) != session) return
        when (answer.getIntExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_FAILURE)) {
            PackageInstaller.STATUS_PENDING_USER_ACTION ->
                _state.update { it.copy(question = IntentCompat.getParcelableExtra(answer, Intent.EXTRA_INTENT, Intent::class.java)) }
            // The system ends this version now.
            PackageInstaller.STATUS_SUCCESS -> Unit
            PackageInstaller.STATUS_FAILURE_ABORTED -> failed(null)
            PackageInstaller.STATUS_FAILURE_STORAGE -> failed(PHONE_IS_FULL)
            else -> failed(NOT_INSTALLED)
        }
    }

    companion object {
        private const val HOUR = 3_600_000L
        private const val DAY = 24 * HOUR
        private const val NOT_LOOKED = "Couldn't look for updates. Try again later."
        private const val DAMAGED = "The download was damaged. Try again."
        private const val NOT_OURS = "This file is not a newer Perch, so it was not installed."
        private const val NOT_INSTALLED = "Android couldn't install the update. Try again."

        internal val answers = MutableSharedFlow<Intent>(extraBufferCapacity = 8)
    }
}

/** What decides whether one APK may take the place of another. */
internal data class ApkIdentity(val name: String, val code: Long, val version: String?, val signers: Set<String>) {
    @Suppress("DEPRECATION")
    constructor(info: PackageInfo) : this(
        info.packageName,
        PackageInfoCompat.getLongVersionCode(info),
        info.versionName,
        (info.signingInfo?.apkContentsSigners ?: info.signatures).orEmpty().map { it.toCharsString() }.toSet(),
    )

    fun replaces(now: ApkIdentity): Boolean = name == now.name && code > now.code && signers.isNotEmpty() && signers == now.signers
}

/** The answer of the system to an update that was handed to it. */
class UpdateReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        Updates.answers.tryEmit(intent)
    }
}

package dev.cloudwind.app

import android.app.Application
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.os.SystemClock
import android.os.Looper
import androidx.work.Configuration
import androidx.work.NetworkType
import androidx.work.WorkInfo
import androidx.work.WorkManager
import dev.cloudwind.app.ui.connectionPopoverModel
import dev.cloudwind.core.CloudException
import dev.cloudwind.core.CloudException.Reason
import dev.cloudwind.core.CloudSchedule
import dev.cloudwind.core.CloudStatus
import dev.cloudwind.core.ConnectionState
import dev.cloudwind.core.FakeDrive
import dev.cloudwind.core.Field
import dev.cloudwind.core.HubConnector
import dev.cloudwind.core.HubSocket
import dev.cloudwind.core.LanClient
import dev.cloudwind.core.LanRevoked
import dev.cloudwind.core.LibraryCollection
import dev.cloudwind.core.LibraryContent
import dev.cloudwind.core.LibraryItem
import dev.cloudwind.core.LibraryPage
import dev.cloudwind.core.Pairing
import dev.cloudwind.core.StagedFile
import java.security.MessageDigest
import java.io.File
import java.io.IOException
import java.util.concurrent.CountDownLatch
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.TimeUnit
import kotlin.concurrent.thread
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import org.robolectric.annotation.SQLiteMode
import org.robolectric.shadows.ShadowNetwork
import org.robolectric.shadows.ShadowNetworkCapabilities
import org.robolectric.shadows.ShadowStatFs

/** Signing in and out, and the files of the app, with a pretended Google and a pretended Drive. */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [30], application = Application::class, manifest = Config.NONE)
@SQLiteMode(SQLiteMode.Mode.NATIVE)
class CloudBackupTest {
    private val ctx: Context get() = RuntimeEnvironment.getApplication()
    private lateinit var drive: FakeDrive
    private val google = object : GoogleAccess {
        override var missing: String? = null
        var ask: PendingIntent? = null
        var next: () -> Grant = { Grant("good") }
        val asked = ArrayList<String?>()
        val forgotten = ArrayList<String>()
        override fun authorize(email: String?): Grant = ask?.let { Grant(ask = it) } ?: next().also { asked += email }
        override fun answer(data: Intent?): Grant = next()
        override fun forget(token: String) { forgotten += token }
    }
    private lateinit var cloud: CloudBackup

    @Before fun fresh() {
        PretendedKeyStore.install()
        drive = FakeDrive(File(ctx.cacheDir, "drive").apply { mkdirs() })
        ShadowStatFs.registerStats(ShelfCache.fileDir(ctx), 1_000_000, 900_000, 900_000)
        runCatching { WorkManager.initialize(ctx, Configuration.Builder().build()) }
        install()
    }

    @After fun clear() = uninstall()

    private fun instance(owner: Class<*>, value: Any?) = owner.getDeclaredField("instance").apply { isAccessible = true }.let {
        (if (value == null) it.get(null) else null).also { _ -> it.set(null, value) }
    }

    /** The app as installed on a new phone. */
    private fun install() {
        uninstall()
        PretendedKeyStore.install()
        cloud = CloudBackup(ctx, google, CloudSchedule { System.nanoTime() / 1_000_000 }, connect = drive::connect)
        instance(CloudBackup::class.java, cloud)
    }

    private fun uninstall() {
        instance(CloudBackup::class.java, null)
        YourDevices.clear(ctx)
        (instance(ShelfDb::class.java, null) as ShelfDb?)?.close()
        ctx.deleteDatabase("shelf.db")
        ShelfCache.clearAll(ctx)
        File(ctx.filesDir, "cloud").deleteRecursively()
    }

    private val library get() = ShelfDb(ctx).library
    private val state get() = cloud.state.value
    private fun signIn() = runBlocking { cloud.signIn() }
    private fun finish() = cloud.finish { false }

    private suspend fun CloudBackup.signIn(switchAccount: Boolean = false): PendingIntent? {
        val prompt = when (val next = requestSignIn(switchAccount)) {
            GooglePrompt.Account -> accountChosen(drive.accountEmail)
            else -> next
        }
        return (prompt as? GooglePrompt.Consent)?.intent
    }

    @Test fun chooserSerializesTapsAndCancellationDoesNotAuthorize() = runBlocking {
        assertEquals(GooglePrompt.Account, cloud.requestSignIn(false))
        assertTrue(state.busy)
        assertNull(cloud.requestSignIn(true))
        assertNull(cloud.accountChosen(null))
        assertFalse(state.busy)
        assertTrue(google.asked.isEmpty())
        assertEquals(GooglePrompt.Account, cloud.requestSignIn(false))
        cloud.accountChosen(drive.accountEmail)
        assertEquals(listOf(drive.accountEmail), google.asked)
        assertTrue(cloud.signedIn)
        assertFalse(state.busy)
    }

    @Test fun switchingToTheCurrentAccountLeavesTheSessionAlone() = runBlocking {
        cloud.signIn()
        val device = YourDevices.current(ctx)?.own
        val requests = drive.requests.size
        assertEquals(GooglePrompt.Account, cloud.requestSignIn(true))
        assertNull(cloud.accountChosen(drive.accountEmail))
        assertNull(state.pendingSwitch)
        assertFalse(state.busy)
        assertEquals(device, YourDevices.current(ctx)?.own)
        assertEquals(requests, drive.requests.size)
    }

    @Test fun unavailablePlayServicesDoesNotOpenTheChooser() = runBlocking {
        google.missing = "Update Google Play services."
        assertNull(cloud.requestSignIn(false))
        assertEquals(google.missing, state.missing)
        assertFalse(state.busy)
    }

    @Test fun aResultCanReturnAfterTheAppRecreatesEitherGoogleScreen() = runBlocking {
        fun recreate() {
            val prompt = cloud.savedGooglePrompt
            cloud = CloudBackup(ctx, google, connect = drive::connect)
            cloud.restoreGooglePrompt(prompt)
        }
        assertEquals(GooglePrompt.Account, cloud.requestSignIn(false))
        recreate()
        assertTrue(state.busy)
        google.ask = PendingIntent.getActivity(ctx, 0, Intent(), PendingIntent.FLAG_IMMUTABLE)
        assertTrue(cloud.accountChosen(drive.accountEmail) is GooglePrompt.Consent)
        recreate()
        assertTrue(state.busy)
        cloud.answer(Intent())
        assertTrue(cloud.signedIn)
        assertFalse(state.busy)
    }

    @Test fun aGooglePromptWaitsForTheActivityAndCanOnlyBeLaunchedOnce() = runBlocking {
        val vm = MainViewModel(ctx as Application)
        vm.signIn(switchAccount = false)
        val prompt = withTimeout(5_000) {
            while (vm.googlePrompt.value == null) {
                shadowOf(Looper.getMainLooper()).idle()
                delay(10)
            }
            vm.googlePrompt.value!!
        }
        assertEquals(GooglePrompt.Account, prompt)
        assertNull(vm.savedGooglePrompt)
        assertTrue(vm.takeGooglePrompt(prompt))
        assertFalse(vm.takeGooglePrompt(prompt))
        assertNotNull(vm.savedGooglePrompt)
        vm.googleAccountChosen(null)
        assertNull(vm.savedGooglePrompt)
    }

    private fun add(bytes: ByteArray, collection: String = library.createCollection("Files")): String {
        val file = File(ShelfCache.stageDir(ctx), "original").apply { writeBytes(bytes) }
        val sha256 = MessageDigest.getInstance("SHA-256").digest(bytes).joinToString("") { "%02x".format(it) }
        library.addFile(collection, false, "plan.pdf", "application/pdf", file.path, StagedFile(sha256, bytes.size.toLong()), "Phone")
        return sha256
    }

    @Test fun theHubIsOnlyConnectedWhileSignedInAndOnScreen() = runBlocking {
        val count = AtomicInteger()
        val opened = AtomicInteger()
        val hub = HubConnector { _, _, _ ->
            val inbox = LinkedBlockingQueue<String>()
            val connected = AtomicBoolean()
            object : HubSocket {
                override fun open() {
                    if (connected.compareAndSet(false, true)) {
                        count.incrementAndGet()
                        opened.incrementAndGet()
                        inbox.add("""{"t":"hello","v":1,"now":${System.currentTimeMillis()},"online":[]}""")
                    }
                }
                override fun receive(): String = inbox.take().takeIf { it.isNotEmpty() } ?: throw IOException("Closed")
                override fun send(text: String) = Unit
                override fun ping(bytes: ByteArray) = Unit
                override fun gotPong(bytes: ByteArray) = true
                override fun close() {
                    if (connected.compareAndSet(true, false)) count.decrementAndGet()
                    inbox.offer("")
                }
            }
        }
        cloud = CloudBackup(ctx, google, CloudSchedule { System.nanoTime() / 1_000_000 },
            connect = drive::connect, hubUrl = "https://hub.example", hubConnector = hub)
        instance(CloudBackup::class.java, cloud)
        cloud.signIn()
        assertNull(finish())
        assertEquals(0, opened.get())
        assertTrue(drive.keys.none { it.startsWith("slipstream/v1/hub/") })

        suspend fun until(check: () -> Boolean) = withTimeout(10_000) { while (!check()) delay(10) }
        val first = launch { cloud.follow() }
        try {
            until { count.get() == 1 && state.status == "Up to date" }
        } finally {
            first.cancelAndJoin()
        }
        assertEquals(0, count.get())

        val second = launch { cloud.follow() }
        try {
            until { count.get() == 1 }
            cloud.signOut()
            until { count.get() == 0 }
            assertNull(state.email)
        } finally {
            second.cancelAndJoin()
        }
    }

    @Test fun aPhoneWithoutAComputerGetsItsCollectionsByOnlySigningIn() {
        assertNull(CloudBackup.signedIn(ctx))
        assertNull(signIn())
        assertEquals("someone@example.invalid", state.email)
        assertTrue(library.active)
        assertEquals(1, YourDevices.current(ctx)!!.devices.size)
        library.addText(library.createCollection("Ideas"), "text", "remember this", "Phone")
        val sha256 = add(ByteArray(40_000) { it.toByte() })
        assertNull(finish())
        assertEquals("Up to date", state.status)
        assertTrue(state.everywhere)
        assertNotNull(drive.blob(sha256))
        val stored = ctx.getSharedPreferences("cloudwind_secure", Context.MODE_PRIVATE).all.toString()
        assertFalse("example.invalid" in stored || "good" in stored)

        install()
        signIn()
        assertNull(finish())
        val view = library.viewSince(0)
        assertEquals(setOf("Ideas", "Files"), view.collections.map { it.name }.toSet())
        assertTrue(view.items.any { it.text == "remember this" })
        // The file is loaded when it is wanted.
        assertEquals(setOf(sha256), cloud.onlyThere(listOf(sha256, "0".repeat(64))))
        val item = view.items.first { it.sha256 == sha256 }
        val got = ShelfCache.fetchFullFileResult(ctx, item.id, item.name, item.size, sha256).let { it as? ShelfFileResult.Ready ?: error(it) }
        assertEquals(40_000, got.file.length())
        assertTrue(got.file.name.endsWith("-plan.pdf"))
        assertTrue(cloud.onlyThere(listOf(sha256)).isEmpty())
    }

    @Test fun theOnlyCopyBecomesAnOrdinaryFileOnceDriveHasIt() {
        signIn()
        val sha256 = add(ByteArray(2_000) { 7 })
        drive.fault = { method, path, _, _ -> if (method == "POST" && path == "/upload/drive/v3/files") throw IOException("lost") else null }
        assertNotNull(finish())
        assertNotNull(library.original(sha256))
        drive.fault = { _, _, _, _ -> null }
        assertNull(finish())
        assertNull(library.original(sha256))
        assertTrue(sha256 in ShelfCache.contents(ctx))
    }

    @Test fun googleMayWantToShowSomethingFirst() {
        google.ask = PendingIntent.getActivity(ctx, 0, Intent(), PendingIntent.FLAG_IMMUTABLE)
        assertNotNull(signIn())
        assertTrue(state.busy)
        // Closed again.
        google.next = { Grant() }
        runBlocking { cloud.answer(null) }
        assertEquals(CloudState(), state)
        assertFalse(cloud.signedIn)
        assertNull(YourDevices.current(ctx))
        google.next = { Grant("good") }
        runBlocking { cloud.answer(Intent()) }
        assertFalse(cloud.signedIn)
        assertNotNull(signIn())
        runBlocking { cloud.answer(Intent()) }
        assertEquals("someone@example.invalid", state.email)
    }

    @Test fun whatWentWrongIsSaidPlainly() {
        fun says(text: String, error: () -> Grant) {
            google.next = error
            signIn()
            assertEquals(text, state.status)
            assertFalse(state.busy || cloud.signedIn || library.active)
        }
        says("Allow Perch to access its files in Google Drive to turn on cloud backup.") { throw CloudException(Reason.PERMISSION) }
        says("This version of Perch isn't set up for Google sign-in yet.") { throw CloudException(Reason.NOT_REGISTERED) }
        says("Connect to the internet and try again.") { throw IOException("no route") }
        google.missing = "Cloud backup needs Google Play services, which this phone doesn't have."
        runBlocking { cloud.check() }
        assertEquals(google.missing, state.missing)
        assertEquals(Reason.NOT_REGISTERED, signInFailure(10, null))
        assertEquals(Reason.NOT_REGISTERED, signInFailure(8, "[28444] Developer console is not set up correctly."))
        assertEquals(Reason.SIGN_IN, signInFailure(4, null))
        assertEquals(Reason.SIGN_IN_FAILED, signInFailure(13, null))
        assertEquals(Reason.UNAVAILABLE, signInFailure(null, null))
        assertNull(signInFailure(16, null))
        google.missing = null
        says("Couldn't sign in with Google. Try again.") { throw CloudException(Reason.SIGN_IN_FAILED, 13) }
    }

    @Test fun driveFailuresSayWhatHappened() {
        fun says(text: String, status: Int, detail: String? = null) =
            assertEquals(text, CloudBackup.message(CloudException(Reason.UNAVAILABLE, status, detail = detail)))
        says("Google Drive is busy. Perch will try again shortly.", 429)
        says("Google Drive is busy. Perch will try again shortly.", 403, "userRateLimitExceeded")
        says("Google Drive is busy. Perch will try again shortly.", 403, "rateLimitExceeded")
        says("Google Drive couldn't complete the request.", 403, "accessNotConfigured")
        says("Google Drive couldn't complete the request.", 403)
        says("Google Drive is temporarily unavailable.", 503)
        says("Google Drive is temporarily unavailable.", 0)
    }

    @Test fun anOlderComputerHasToBeUpdatedFirst() {
        SecureStore(ctx).savePairing(Pairing(lanFingerprint = "a".repeat(64), lanPort = 1234, deviceId = "d", lanToken = "t", pcName = "Desk"))
        signIn()
        assertEquals("Couldn't sign in yet. Update Perch on Desk first, then try again with both on the same Wi-Fi.", state.status)
        assertFalse(cloud.signedIn)
        assertNotNull(SecureStore(ctx).loadPairing())
    }

    @Test fun anExpiredTokenIsReplacedAndARevokedOneAsksToSignInAgain() {
        signIn()
        assertNull(finish())
        google.next = { Grant("newer") }
        drive.revoked = true
        assertNotNull(finish())
        assertTrue(state.signInAgain)
        assertEquals("Sign in again", state.status)
        assertTrue("good" in google.forgotten)
        assertTrue(cloud.signedIn)
        library.createCollection("While signed out")
        drive.revoked = false
        google.next = { Grant("good") }
        signIn()
        assertEquals("someone@example.invalid", google.asked.last())
        assertFalse(state.signInAgain)
        assertNull(finish())
        assertEquals("Up to date", state.status)
    }

    @Test fun cancellingGoogleKeepsThePermissionInstructions() = runBlocking {
        cloud.signIn()
        google.next = { throw CloudException(Reason.PERMISSION) }
        drive.revoked = true
        assertNotNull(finish())
        val status = state.status
        assertTrue(state.signInAgain)

        google.ask = PendingIntent.getActivity(ctx, 0, Intent(), PendingIntent.FLAG_IMMUTABLE)
        assertNotNull(cloud.signIn())
        google.next = { Grant() }
        cloud.answer(null)

        assertFalse(state.busy)
        assertTrue(state.signInAgain)
        assertEquals(status, state.status)
    }

    @Test fun anOldConnectionErrorIsGoneAtTheNextAttempt() = runBlocking {
        fun offline() { google.ask = null; google.next = { throw IOException("no route") } }
        suspend fun cancel() {
            google.ask = PendingIntent.getActivity(ctx, 0, Intent(), PendingIntent.FLAG_IMMUTABLE)
            assertNotNull(cloud.signIn())
            google.next = { Grant() }
            cloud.answer(null)
        }
        offline()
        cloud.signIn()
        assertEquals("Connect to the internet and try again.", state.status)
        cancel()
        assertEquals("", state.status)

        google.ask = null
        google.next = { Grant("good") }
        cloud.signIn()
        drive.revoked = true
        google.next = { Grant("newer") }
        assertNotNull(finish())
        offline()
        cloud.signIn()
        assertEquals("Connect to the internet and try again.", state.status)
        cancel()
        assertEquals("Sign in again", state.status)
        assertTrue(state.signInAgain)
    }

    @Test fun anEarlierRemovalDoesNotUndoANewSignIn() {
        signIn()
        // A computer that has not read the sign-in yet still answers with the removal before it.
        RevocationHandler.handleRevoked(ctx, LanRevoked(removed = true))
        assertTrue(cloud.signedIn)
        assertNotNull(YourDevices.current(ctx))
        assertNull(finish())
        // Later the same answer counts, as does a signed removal at any time.
        SystemClock.setCurrentTimeMillis(SystemClock.uptimeMillis() + 181_000)
        RevocationHandler.handleRevoked(ctx, LanRevoked(removed = true))
        assertFalse(cloud.signedIn)
        signIn()
        RevocationHandler.handleRevoked(ctx, LanRevoked(removed = true, removalMillis = System.currentTimeMillis()))
        assertFalse(cloud.signedIn)
        assertNull(YourDevices.current(ctx))
    }

    @Test fun aReturningConnectionIsUsedAtOnce() = runBlocking {
        signIn()
        drive.fault = { _, _, _, _ -> throw IOException("no route") }
        val connectivity = shadowOf(ctx.getSystemService(ConnectivityManager::class.java))
        val listening = connectivity.networkCallbacks.size
        val screen = launch(Dispatchers.Default) { cloud.follow() }
        try {
            withTimeout(20_000) { cloud.state.first { it.status == "Waiting for an internet connection." } }
            // The first pass can fail before the app listens for the network.
            withTimeout(5_000) { while (connectivity.networkCallbacks.size <= listening) delay(10) }
            drive.fault = { _, _, _, _ -> null }
            val network = ShadowNetwork.newInstance(77)
            connectivity.networkCallbacks.toList().forEach { it.onAvailable(network) }
            // The next regular attempt is at least five seconds away.
            withTimeout(4_000) { cloud.state.first { it.status == "Up to date" } }
            Unit
        } finally {
            screen.cancelAndJoin()
        }
    }

    @Test fun validationOnTheSameNetworkWakesDriveBeforeItsRetryTimer() = runBlocking {
        signIn()
        val manager = ctx.getSystemService(ConnectivityManager::class.java)
        val connectivity = shadowOf(manager)
        val network = checkNotNull(manager.activeNetwork)
        val listening = connectivity.networkCallbacks.size
        drive.fault = { _, _, _, _ -> throw IOException("no route") }
        val screen = launch(Dispatchers.Default) { cloud.follow() }
        try {
            withTimeout(20_000) { cloud.state.first { it.status == "Waiting for an internet connection." } }
            withTimeout(5_000) { while (connectivity.networkCallbacks.size <= listening) delay(10) }
            drive.fault = { _, _, _, _ -> null }
            val validated = ShadowNetworkCapabilities.newInstance().also {
                shadowOf(it).addCapability(NetworkCapabilities.NET_CAPABILITY_VALIDATED)
            }
            connectivity.networkCallbacks.toList().forEach { it.onCapabilitiesChanged(network, validated) }
            withTimeout(4_000) { cloud.state.first { it.status == "Up to date" } }
            Unit
        } finally {
            screen.cancelAndJoin()
        }
    }

    @Test fun a_late_offline_error_does_not_clear_the_sign_in_needed_by_a_download() {
        signIn()
        assertNull(finish())
        val started = CountDownLatch(1)
        val release = CountDownLatch(1)
        drive.fault = { _, path, _, _ ->
            when (path) {
                "/drive/v3/changes" -> {
                    started.countDown()
                    check(release.await(5, TimeUnit.SECONDS))
                    throw IOException("no route")
                }
                "/drive/v3/files" -> throw CloudException(Reason.SIGN_IN)
                else -> null
            }
        }
        val stale = thread { finish() }
        try {
            assertTrue(started.await(5, TimeUnit.SECONDS))
            val part = File(ctx.cacheDir, "missing-cloud-file")
            assertThrows(CloudException::class.java) { cloud.fetch("7".repeat(64), 1, part) { false } }
            assertTrue(state.signInAgain)
        } finally {
            release.countDown()
            stale.join(5_000)
        }
        assertFalse(stale.isAlive)
        assertTrue(state.signInAgain)
        assertEquals("Sign in again", state.status)
    }

    @Test fun validated_network_errors_do_not_claim_the_phone_is_offline() {
        signIn()
        val manager = ctx.getSystemService(ConnectivityManager::class.java)
        val capabilities = ShadowNetworkCapabilities.newInstance().also {
            shadowOf(it).addCapability(NetworkCapabilities.NET_CAPABILITY_VALIDATED)
        }
        shadowOf(manager).setNetworkCapabilities(checkNotNull(manager.activeNetwork), capabilities)
        drive.fault = { _, _, _, _ -> throw IOException("connection reset") }
        assertNotNull(finish())
        assertEquals("Cloud backup couldn't finish. Perch will try again.", state.status)
        assertEquals("Couldn't connect to Google sign-in. Try again.",
            CloudBackup.message(GoogleNetworkException(IOException()), internetValidated = true))
    }

    @Test fun reopening_does_not_publish_a_cached_connection_without_a_live_listener() = runBlocking {
        signIn()
        val id = "7".repeat(64)
        val lan = LanClient("127.0.0.1", 1, id, "test", computerId = id)
        val connectionType = DeviceLinks::class.java.declaredClasses.single { it.simpleName == "Connection" }
        val cached = connectionType.getDeclaredConstructor(Network::class.java, String::class.java, LanClient::class.java)
            .apply { isAccessible = true }.newInstance(ShadowNetwork.newInstance(101), YourDevices.current(ctx)!!.own, lan)
        @Suppress("UNCHECKED_CAST")
        val cache = DeviceLinks::class.java.getDeclaredField("connections").apply { isAccessible = true }
            .get(DeviceLinks) as MutableMap<String, Any>
        cache[id] = cached
        val settings = Settings(ctx)
        settings.pcOnNetwork = true
        val screen = launch(Dispatchers.IO) { DeviceLinks.hold(ctx, onScreen = true) }
        try {
            withTimeout(2_000) { while (settings.pcOnNetwork) delay(10) }
            assertTrue(DeviceLinks.online.value.isEmpty())
        } finally {
            screen.cancelAndJoin()
            DeviceLinks.reset()
        }
    }

    @Test fun queuedBackupWaitsForTheUserAfterGoogleAccessIsLost() {
        signIn()
        drive.revoked = true
        assertNotNull(finish())
        assertTrue(state.signInAgain)
        val requests = AtomicInteger()
        drive.fault = { _, _, _, _ -> requests.incrementAndGet(); null }

        assertNull(finish())

        assertEquals(0, requests.get())
        assertTrue(state.signInAgain)
    }

    @Test fun signingOutStopsAnUploadAndKeepsTheBackup() {
        signIn()
        library.createCollection("Kept")
        assertNull(finish())
        val states = drive.states().size
        assertTrue(states > 0)
        assertTrue(drive.keys.any { "/device/" in it })
        val sha256 = add(ByteArray(6 * 1024 * 1024))
        val uploading = CountDownLatch(1)
        val signedOut = CountDownLatch(1)
        drive.fault = { method, _, _, _ ->
            if (method == "PUT") {
                uploading.countDown()
                signedOut.await(20, TimeUnit.SECONDS)
            }
            null
        }
        var failure: IOException? = null
        val upload = thread { failure = finish() }
        assertTrue(uploading.await(20, TimeUnit.SECONDS))
        runBlocking { cloud.signOut() }
        assertEquals(CloudState(), state)
        signedOut.countDown()
        upload.join(20_000)
        assertNotNull(failure)
        assertEquals(CloudState(), state)
        assertNull(drive.blob(sha256))
        assertNotNull(library.original(sha256))
        assertTrue(drive.states().size >= states)
        assertFalse(drive.keys.any { "/device/" in it })
        assertTrue("good" in google.forgotten)
        assertNull(CloudBackup.signedIn(ctx))
        assertTrue(library.active)
    }

    @Test fun leavingYourDevicesTellsTheCloudAndSignsOut() {
        signIn()
        assertNull(finish())
        val before = drive.keys.filter { "/device/" in it }
        RevocationHandler.leave(ctx)
        assertFalse(cloud.signedIn)
        assertEquals(CloudState(), state)
        val after = drive.keys.filter { "/device/" in it }
        assertEquals(1, after.size)
        assertTrue(after != before)
        assertTrue(library.viewSince(0).full)
    }

    @Test fun whileOnScreenChangesGoUpAndTheRestIsLeftToOneJob() = runBlocking {
        signIn()
        val screen = launch(Dispatchers.Default) { cloud.follow() }
        withTimeout(20_000) { cloud.state.first { it.status == "Up to date" } }
        library.createCollection("Late")
        DataChangeBus.notifyLocalEdit()
        // It waits for quiet, but the app is left before.
        Thread.sleep(200)
        screen.cancelAndJoin()
        val work = WorkManager.getInstance(ctx).getWorkInfosForUniqueWork("slipstream-cloud").get().single()
        assertTrue(work.state == WorkInfo.State.ENQUEUED || work.state == WorkInfo.State.RUNNING)
        assertEquals(NetworkType.CONNECTED, work.constraints.requiredNetworkType)
        assertNull(work.periodicityInfo)
        assertNull(finish())
        assertEquals("Up to date", state.status)
    }

    @Test fun largeFilesWaitForWifi() {
        shadowOf(ctx.getSystemService(ConnectivityManager::class.java)).setDefaultNetworkActive(true)
        signIn()
        val sha256 = add(ByteArray(11 * 1024 * 1024))
        assertTrue(ctx.getSystemService(ConnectivityManager::class.java).isActiveNetworkMetered)
        assertNull(finish())
        assertNull(drive.blob(sha256))
        assertEquals("1 waiting for Wi-Fi", state.status)
        assertTrue(cloud.waitsForUnmetered)
        assertNotNull(library.original(sha256))
    }

    @Test fun thePopoverNamesDriveWhenNoComputerIsThere() {
        val phone = DeviceRow("p", "Phone", thisPhone = true, connected = false, computer = false)
        val desk = DeviceRow("d", "Desk", thisPhone = false, connected = false, computer = true)
        val cloud = CloudState(email = "a@example.invalid", status = "Up to date")
        val alone = connectionPopoverModel(UiState(devices = listOf(phone), cloud = cloud), 0)
        assertEquals("Google Drive" to "Up to date", alone.title to alone.statusText)
        val away = connectionPopoverModel(UiState(devices = listOf(phone, desk), pcName = "Desk", cloud = cloud).withConnectionState(ConnectionState.OFFLINE), 0)
        assertEquals("Desk" to "Google Drive · Up to date", away.title to away.statusText)
        val home = connectionPopoverModel(UiState(devices = listOf(phone, desk.copy(connected = true)), pcName = "Desk", cloud = cloud).withConnectionState(ConnectionState.CONNECTED), 0)
        assertEquals("Connected over Wi-Fi", home.statusText)
        assertEquals("No computer yet", connectionPopoverModel(UiState(devices = listOf(phone)), 0).title)
        assertEquals("2 over the backup limit", cloudStatusText(CloudStatus(waiting = 3, overLimit = 2)))
        assertEquals("3 waiting for backup", cloudStatusText(CloudStatus(waiting = 3)))
    }

    // ==================== Sections 2, 3, 4: Account switch, save/restore copy, sign-out delete ====================

    @Test fun switchingToADifferentAccountShowsWarningAndCancelChangesNothing() = runBlocking {
        drive.accountId = "acct-a"
        drive.accountEmail = "alice@example.invalid"
        cloud.signIn()
        val ideas = library.createCollection("Ideas")
        val priv = library.createCollection("Private", private = true)
        library.addText(ideas, "text", "alice note", "Phone")
        library.addText(priv, "text", "alice secret", "Phone")
        assertNull(finish())

        // Sign out of A, then sign in as B -> triggers Section 3 warning!
        cloud.signOut()
        assertNull(state.email)
        drive.accountId = "acct-b"
        drive.accountEmail = "bob@example.invalid"
        cloud.signIn()

        val pending = state.pendingSwitch
        assertNotNull(pending)
        assertEquals("alice@example.invalid", pending!!.fromEmail)
        assertEquals("bob@example.invalid", pending.toEmail)
        assertNull(state.email)

        // Cancelling at the warning changes nothing.
        cloud.cancelAccountSwitch()
        assertNull(state.pendingSwitch)
        assertEquals(setOf("Ideas", "Private"), library.viewSince(0).collections.map { it.name }.toSet())
        assertEquals(setOf("alice note", "alice secret"), library.viewSince(0).items.mapNotNull { it.text }.toSet())
    }

    @Test fun confirmingAccountSwitchSavesCopyLeavesOldGroupWipesAndJoinsFresh() = runBlocking {
        drive.accountId = "acct-a"
        drive.accountEmail = "alice@example.invalid"
        Settings(ctx).deviceName = "My Pixel"
        cloud.signIn()
        val ideas = library.createCollection("Ideas")
        val priv = library.createCollection("Secret", private = true)
        library.addText(ideas, "text", "alice shared", "Phone")
        library.addText(priv, "text", "alice private", "Phone")
        val fileSha = add(ByteArray(2048) { 9 }, ideas)
        assertNull(finish())
        val oldDeviceKeys = drive.keys.filter { "/device/" in it }
        assertEquals(1, oldDeviceKeys.size)

        // Attempt to switch directly to Account B.
        drive.accountId = "acct-b"
        drive.accountEmail = "bob@example.invalid"
        cloud.signIn(switchAccount = true)
        assertNotNull(state.pendingSwitch)

        val backupFile = File(ctx.cacheDir, "switch-backup.zip")
        val saved = cloud.confirmAccountSwitch(saveCopy = true) { backupFile.outputStream() }
        assertNotNull(saved)
        assertTrue(backupFile.isFile && backupFile.length() > 0)

        // Old group received signed removal in Drive before switching.
        val afterDeviceKeys = drive.keys.filter { "/device/" in it }
        assertTrue(afterDeviceKeys.any { it !in oldDeviceKeys })

        // Library, files, thumbnails, cloud bookkeeping were wiped; non-data settings stayed!
        assertEquals("bob@example.invalid", state.email)
        assertNull(state.pendingSwitch)
        assertTrue(library.viewSince(0).collections.isEmpty())
        assertTrue(library.viewSince(0).items.isEmpty())
        assertNull(library.original(fileSha))
        assertEquals("My Pixel", Settings(ctx).deviceName)

        // Sign out and restore from the saved copy -> Alice's shared, private, and file data all come back!
        cloud.signOut()
        val summary = backupFile.inputStream().use { ShelfCache.restoreBackupCopy(ctx, it) }
        assertEquals(2, summary.collections)
        assertEquals(3, summary.items)
        assertEquals(1, summary.files)
        val restoredView = library.viewSince(0)
        assertEquals(setOf("Ideas", "Secret"), restoredView.collections.map { it.name }.toSet())
        assertFalse(restoredView.collections.single { it.name == "Secret" }.shared)
        assertEquals(setOf("alice shared", "alice private"), restoredView.items.mapNotNull { it.text }.toSet())
        assertNotNull(library.original(fileSha))
    }

    @Test fun signingOutWithDeleteBackupErasesDriveFilesAndKeepsLocalData() = runBlocking {
        cloud.signIn()
        library.addText(library.createCollection("Kept"), "text", "stay local", "Phone")
        assertNull(finish())
        assertTrue(drive.keys.isNotEmpty())

        cloud.signOut(deleteBackup = true)
        assertNull(state.email)
        assertTrue(drive.keys.all { it == "@folder" })
        assertEquals(listOf("stay local"), library.viewSince(0).items.mapNotNull { it.text })
    }

    @Test fun aDifferentAccountAfterDeleteAndSignOutStartsFreshWithoutACopy() = runBlocking {
        cloud.signIn()
        val work = library.createCollection("Old account")
        val oldHash = add(ByteArray(2048) { 3 }, work)
        assertNull(finish())
        cloud.signOut(deleteBackup = true)
        assertNotNull(ShelfCache.contents(ctx)[oldHash])

        drive.accountId = "second-account"
        drive.accountEmail = "second@example.invalid"
        cloud.signIn()
        assertNotNull(state.pendingSwitch)
        assertNull(cloud.confirmAccountSwitch(saveCopy = false) { error("A copy was not requested") })
        assertTrue(library.viewSince(0).items.isEmpty())
        assertFalse(oldHash in ShelfCache.contents(ctx))
        val newHash = add(ByteArray(2048) { 9 })
        assertNull(finish())
        assertNotNull(drive.blob(newHash))
        assertNull(drive.blob(oldHash))
    }

    @Test fun partialBackupDeletionSurvivesRestartAndRetryKeepsItsOriginalSignOutChoice() = runBlocking {
        cloud.signIn()
        library.addText(library.createCollection("Kept"), "text", "stay local", "Phone")
        assertNull(finish())
        val remaining = drive.objects.values.first { it.key.contains("/device/") }.id
        drive.fault = { method, path, _, _ ->
            if (method == "DELETE" && path.endsWith("/$remaining")) FakeDrive.Reply(403) else null
        }
        assertTrue(runCatching { cloud.signOut(deleteBackup = true) }.isFailure)
        assertTrue(state.deletionPending)
        assertTrue(cloud.signedIn)
        assertTrue(drive.states().isEmpty())
        cloud = CloudBackup(ctx, google, connect = drive::connect)
        assertTrue(state.deletionPending)
        assertTrue(cloud.signedIn)
        assertNull(finish())
        assertTrue(drive.states().isEmpty())
        drive.fault = { _, _, _, _ -> null }
        cloud.deleteBackup(signOut = false)
        assertFalse(cloud.signedIn)
        assertFalse(state.deletionPending)
        assertEquals(listOf("stay local"), library.viewSince(0).items.mapNotNull { it.text })
    }

    @Test fun signingOutGivesUpADeletionThatCannotFinish() = runBlocking {
        cloud.signIn()
        library.addText(library.createCollection("Kept"), "text", "stay local", "Phone")
        assertNull(finish())
        drive.fault = { method, _, _, _ -> if (method == "DELETE") FakeDrive.Reply(403) else null }
        assertTrue(runCatching { cloud.signOut(deleteBackup = true) }.isFailure)
        assertTrue(state.deletionPending)

        cloud.signOut()
        assertFalse(cloud.signedIn)
        assertFalse(state.deletionPending)
        cloud = CloudBackup(ctx, google, connect = drive::connect)
        assertFalse(state.deletionPending)
        drive.fault = { _, _, _, _ -> null }
        cloud.signIn()
        assertNull(finish())
        assertTrue(drive.states().isNotEmpty())
        assertEquals(listOf("stay local"), library.viewSince(0).items.mapNotNull { it.text })
    }

    @Test fun deleteOnlyPausesBackupAcrossRestartUntilResumed() = runBlocking {
        cloud.signIn()
        val hash = add(ByteArray(2048) { 4 })
        assertNull(finish())
        assertNotNull(drive.blob(hash))
        cloud.deleteBackup(signOut = false)
        assertTrue(cloud.signedIn)
        assertTrue(state.paused)
        cloud = CloudBackup(ctx, google, connect = drive::connect)
        assertTrue(state.paused)
        assertNull(finish())
        assertNull(drive.blob(hash))
        cloud.resumeBackup()
        assertNull(finish())
        assertNotNull(drive.blob(hash))
    }

    @Test fun failedRestoreFromNonBackupFilePreservesExistingLocalFilesAndThumbnails() = runBlocking {
        cloud.signIn()
        val col = library.createCollection("Docs")
        val sha = add(ByteArray(2048) { 5 }, col)
        val originalPath = library.original(sha)!!.path
        val thumb = ShelfCache.thumbFile(ctx, "existing-item").apply { writeBytes(byteArrayOf(1, 2, 3)) }
        val cached = File(ShelfCache.fileDir(ctx), "${"a".repeat(64)}-cached.bin").apply { writeBytes(byteArrayOf(4, 5, 6)) }
        cloud.signOut()

        // Selecting a random non-ZIP file must fail without deleting any local originals, cached files, or thumbnails.
        val err = kotlin.runCatching {
            ShelfCache.restoreBackupCopy(ctx, "not a backup copy".byteInputStream())
        }.exceptionOrNull()
        assertNotNull(err)
        assertTrue("Local original must not be deleted on failed restore", File(originalPath).isFile)
        assertTrue("Thumbnail must not be deleted on failed restore", thumb.isFile)
        assertTrue("Cached file must not be deleted on failed restore", cached.isFile)
        assertNotNull(library.original(sha))
    }

    @Test fun failedSaveCopyDuringAccountSwitchKeepsExistingAccountSyncing() = runBlocking {
        drive.accountId = "acct-a"
        drive.accountEmail = "alice@example.invalid"
        cloud.signIn()
        val ideas = library.createCollection("Ideas")
        library.addText(ideas, "text", "alice note", "Phone")
        assertNull(finish())

        drive.accountId = "acct-b"
        drive.accountEmail = "bob@example.invalid"
        cloud.signIn(switchAccount = true)
        assertNotNull(state.pendingSwitch)

        // Saving the copy fails (e.g. disk full) -> must abort without wiping and leave Alice's session working!
        val err = kotlin.runCatching {
            cloud.confirmAccountSwitch(saveCopy = true) { throw IOException("Disk full") }
        }.exceptionOrNull()
        assertNotNull(err)
        cloud.cancelAccountSwitch()

        // Alice's session must still be alive and able to sync new changes (not permanently stuck with ended=true).
        drive.accountId = "acct-a"
        drive.accountEmail = "alice@example.invalid"
        library.addText(ideas, "text", "after failed switch", "Phone")
        assertNull(finish())
        assertEquals("Up to date", state.status)
    }

    @Test fun mdnsBrowserStopsDiscoveryEvenIfClosedBeforeOnDiscoveryStartedAndNetworkSwitchesStayStable() = runBlocking {
        // Closing MdnsBrowser before onDiscoveryStarted arrives must still cleanly stop without crashing.
        val browser = MdnsBrowser(ctx, "a".repeat(64), onEndpoint = {})
        browser.close()
        val listenerField = MdnsBrowser::class.java.getDeclaredField("discoveryListener").apply { isAccessible = true }
        val listener = listenerField.get(browser) as android.net.nsd.NsdManager.DiscoveryListener
        listener.onDiscoveryStarted("_slipstream._tcp.")

        // Rapid Wi-Fi -> mobile -> Wi-Fi transitions while CloudBackup.follow() is active must not crash.
        signIn()
        val connectivity = shadowOf(ctx.getSystemService(ConnectivityManager::class.java))
        val screen = launch(Dispatchers.Default) { cloud.follow() }
        try {
            withTimeout(15_000) { cloud.state.first { it.status == "Up to date" } }
            val net1 = ShadowNetwork.newInstance(101)
            val net2 = ShadowNetwork.newInstance(102)
            connectivity.networkCallbacks.toList().forEach {
                it.onAvailable(net1)
                it.onLost(net1)
                it.onAvailable(net2)
                it.onLost(net2)
            }
            // Cancel follow() while callbacks are still in flight.
        } finally {
            screen.cancelAndJoin()
        }
        assertTrue(cloud.signedIn)
    }

    @Test fun loadingLongTextOnDemandPersistsItsPreviewInTheLibrary() {
        signIn()
        val col = library.createCollection("Notes")
        val longText = "paragraph-0123456789\n".repeat(4_000)
        val uid = library.addText(col, "text", longText, "Phone")
        val sha = library.item(uid)!!.sha256!!
        // Simulate a long text whose preview is missing locally (e.g. arrived over LAN past the per-sync cap).
        ShelfDb(ctx).run("DELETE FROM library_previews WHERE sha256 = ?", sha)
        ShelfDb(ctx).run("UPDATE items SET text = NULL WHERE id = ?", uid)
        assertNull(library.item(uid)!!.text)

        val loaded = ShelfCache.fetchFullText(ctx, uid, longText.toByteArray().size.toLong(), sha)
        assertEquals(longText, loaded)
        assertNotNull("Loading full text on demand must populate the missing preview", library.item(uid)!!.text)
    }

    @Test fun shareSheetAddToCategorySchedulesBackgroundCloudBackup() {
        signIn()
        val col = library.createCollection("Links")
        val outcome = SendPipeline.addUrisToCategory(
            ctx = ctx,
            uris = emptyList(),
            resolveCategory = { col to "Links" },
            sharedText = "https://example.invalid/shared",
        )
        assertTrue(outcome is CategoryAddOutcome.Added)
        val work = WorkManager.getInstance(ctx).getWorkInfosForUniqueWork("slipstream-cloud").get().single()
        assertTrue(work.state == WorkInfo.State.ENQUEUED || work.state == WorkInfo.State.RUNNING)
    }

    @Test fun clearingLibraryResetsIncrementalViewCursorInMainViewModel() {
        signIn()
        val col = library.createCollection("OldAccount")
        library.addText(col, "text", "secret item", "Phone")
        val vm = MainViewModel(ctx as Application)
        vm.refreshShelf(force = true)
        assertEquals(1, vm.state.value.shelfCategories.size)
        assertEquals(1, vm.state.value.shelfItems.size)

        // Simulate account-switch wipe + immediate activation of new account while UI reacts to shelfVersion.
        ShelfDb(ctx).clearAll()
        YourDevices.begin(ctx)
        vm.refreshShelf(force = true)
        assertTrue("Old categories must not linger after wipe", vm.state.value.shelfCategories.isEmpty())
        assertTrue("Old items must not linger after wipe", vm.state.value.shelfItems.isEmpty())
    }

    @Test fun splitPrivateCopyKeepsCachedThumbnailAndFileAfterRestart() = runBlocking {
        signIn()
        val remoteDev = "bbbbbbbbbbbbbbbb"
        val now = System.currentTimeMillis()
        val t1 = "%012x-0000-$remoteDev".format(now - 60_000L)
        val t2 = "%012x-0000-$remoteDev".format(now + 60_000L)
        val work = "1".repeat(32)
        val oldUid = "2".repeat(32)
        val fileBytes = ByteArray(1024) { (it * 7).toByte() }
        val fileSha = MessageDigest.getInstance("SHA-256").digest(fileBytes).joinToString("") { "%02x".format(it) }
        val thumbImage = byteArrayOf(10, 20, 30, 40, 50)
        val thumbBody = MessageDigest.getInstance("SHA-256").digest(thumbImage) + thumbImage
        drive.seed("slipstream/v1/blob/$fileSha", fileBytes)
        drive.seed("slipstream/v1/thumb/$fileSha", thumbBody)
        assertNull(finish())

        // Remote video arrives in Work (size > THUMB_SOURCE_MAX_BYTES so thumbnail cannot be regenerated from file alone).
        val workCol = LibraryCollection(uid = work, name = Field("Work", t1), order = Field(0L, t1), deleted = Field(false, t1))
        val remoteItem = LibraryItem(
            uid = oldUid,
            content = Field(LibraryContent("file", name = "clip.mp4", mime = "video/mp4", size = fileBytes.size.toLong(), sha256 = fileSha), t1),
            favorite = Field(false, t1),
            deleted = Field(false, t1),
            memberships = mapOf(work to Field(true, t1)),
            origin = "PC",
            created = 1_000L,
            metaStamp = t1,
        )
        library.apply("pc-1", LibraryPage(cursor = "1", collections = listOf(workCol), items = listOf(remoteItem)))
        val personal = library.createCollection("Personal", private = true)
        library.addToCollection(oldUid, personal)

        // Fetch thumbnail and full file while still under oldUid.
        val thumbBefore = ShelfCache.fetchThumbIfNeeded(ctx, oldUid)
        assertNotNull(thumbBefore)
        val fileBefore = ShelfCache.fetchFullFile(ctx, oldUid, "clip.mp4", fileBytes.size.toLong(), fileSha)
        assertNotNull(fileBefore)

        // Remote device deletes the item everywhere -> Android splits it onto a fresh copy uid.
        library.apply("pc-1", LibraryPage(cursor = "2", items = listOf(LibraryItem(uid = oldUid, deleted = Field(true, t2)))))
        assertNull(library.item(oldUid))
        val copy = library.viewSince(0).items.single { it.sha256 == fileSha }
        assertTrue(copy.id != oldUid)

        // Sign out (no Drive, no LAN) and reopen ShelfDb to simulate an offline restart.
        cloud.signOut()
        (instance(ShelfDb::class.java, null) as ShelfDb?)?.close()

        val restartedCopy = library.item(copy.id)!!
        val thumbAfter = ShelfCache.existingThumbPath(ctx, restartedCopy.id, restartedCopy.sha256)
        assertNotNull("Split copy must find its cached thumbnail by sha256 after restart", thumbAfter)
        assertEquals(thumbImage.toList(), File(thumbAfter!!).readBytes().toList())
        assertEquals(thumbAfter, ShelfCache.fetchThumbIfNeeded(ctx, restartedCopy.id))
        val fileAfter = ShelfCache.fetchFullFile(ctx, restartedCopy.id, restartedCopy.name, restartedCopy.size, restartedCopy.sha256)
        assertNotNull("Split copy must still open its cached file after restart", fileAfter)
        assertEquals(fileBytes.toList(), fileAfter!!.readBytes().toList())
        val vm = MainViewModel(ctx as Application)
        vm.refreshShelf(force = true)
        assertEquals(thumbAfter, vm.state.value.shelfThumbPaths[restartedCopy.id])
    }

    @Test fun signOutKeepAndDeleteBackupWifiEditsThenSignInAgainPreservesIdentityAndState() = runBlocking {
        // Case 8 & Case 13 at CloudBackup app layer.
        for (deleteBackup in listOf(false, true)) {
            drive = FakeDrive(File(ctx.cacheDir, "drive-signout-$deleteBackup").apply { deleteRecursively(); mkdirs() })
            install()
            cloud.signIn()
            val ownIdBefore = YourDevices.current(ctx)!!.own
            val col = library.createCollection("Work")
            val kept = library.addText(col, "text", "before signout", "Phone")
            val doomed = library.addText(col, "text", "delete while signed out", "Phone")
            assertNull(finish())

            cloud.signOut(deleteBackup = deleteBackup)
            assertNull(state.email)
            if (deleteBackup) assertTrue(drive.keys.all { it == "@folder" }) else assertTrue(drive.states().isNotEmpty())
            assertEquals(ownIdBefore, YourDevices.current(ctx)!!.own)

            // Edit, delete, and add while signed out (Wi-Fi only mode).
            Thread.sleep(5)
            library.setText(kept, "edited while signed out")
            library.deleteItem(doomed)
            library.addText(col, "text", "added while signed out", "Phone")

            // Sign in again -> same device identity, newer state wins, nothing deleted returns.
            cloud.signIn()
            assertNull(finish())
            assertEquals("Up to date", state.status)
            assertEquals(ownIdBefore, YourDevices.current(ctx)!!.own)
            assertEquals(listOf("added while signed out", "edited while signed out"), library.viewSince(0).items.mapNotNull { it.text }.sorted())
            assertNull(library.item(doomed))
        }
    }

    @Test fun commitPendingDeleteSynchronouslyMarksCloudScheduleUnsavedForOnStop() {
        val schedule = CloudSchedule { System.nanoTime() / 1_000_000 }
        uninstall()
        PretendedKeyStore.install()
        cloud = CloudBackup(ctx, google, schedule, connect = drive::connect)
        instance(CloudBackup::class.java, cloud)
        signIn()
        val col = library.createCollection("Work")
        val uid = library.addText(col, "text", "delete before background", "Phone")
        assertNull(finish())
        assertFalse(schedule.unsaved)

        val vm = MainViewModel(ctx as Application)
        vm.refreshShelf(force = true)
        val item = vm.state.value.shelfItems.single { it.id == uid }
        assertTrue(vm.scheduleDeleteItems(listOf(item), null))
        // Still inside Undo window: not yet written to DB or marked unsaved.
        assertNotNull(library.item(uid))
        assertFalse(schedule.unsaved)

        // Simulating MainActivity.onStop() immediately before super.onStop() cancels followCloud().
        vm.commitPendingDelete()
        assertNull(library.item(uid))
        assertTrue("commitPendingDelete must mark CloudSchedule unsaved synchronously before onStop cancels followCloud", schedule.unsaved)
    }

    @Test fun signOutDeleteBackupStillDeletesFromDriveWhenSetAside() = runBlocking {
        signIn()
        val col = library.createCollection("Work")
        library.addText(col, "text", "backed up before conflict", "Phone")
        assertNull(finish())
        assertTrue(drive.objects.isNotEmpty())

        // Put this phone in set-aside state (another live member uses a different Google account with an older stamp).
        val current = YourDevices.current(ctx)!!
        val otherId = "b".repeat(64)
        val otherStamp = "000000000001-0001-${otherId.take(16)}"
        val otherMember = current.ownRecord!!.copy(
            id = otherId,
            kind = dev.cloudwind.core.DeviceMember.COMPUTER,
            os = "windows",
            removed = null,
        )
        val conflicted = current.copy(
            records = current.records + otherMember,
            accounts = current.accounts + (otherId to dev.cloudwind.core.Field(dev.cloudwind.core.groupAccountId("other-account"), otherStamp)),
        )
        assertTrue(conflicted.setAside(current.own))
        SecureStore(ctx).saveGroup(conflicted.encode())
        // Force YourDevices cache to reload the set-aside group.
        val knownField = YourDevices::class.java.getDeclaredField("known").apply { isAccessible = true }
        knownField.set(YourDevices, conflicted)

        cloud.signOut(deleteBackup = true)
        assertNull(state.email)
        assertTrue("Expected Drive backup to be deleted even while set aside, remaining: ${drive.keys}", drive.keys.all { it == "@folder" })
    }

    @Test fun midTransferNetworkChangeResumesPartialFileThroughDriveAndDeduplicatesEdit() {
        // Case 14: File transfer partially downloaded on LAN (.part file) resumes seamlessly through
        // Google Drive from exact offset after leaving Wi-Fi, and an edit arriving over both routes
        // produces a single item.
        signIn()
        val col = library.createCollection("Transfers")
        val bytes = ByteArray(128 * 1024) { ((it * 31) xor (it ushr 8)).toByte() }
        val sha256 = add(bytes, col)
        val noteUid = library.addText(col, "text", "edit during switch", "Phone")
        assertNull(finish())
        assertNotNull(drive.blob(sha256))

        // Second phone signs in remotely: metadata arrives from Drive, file is not cached yet.
        install()
        signIn()
        assertNull(finish())
        val item = library.viewSince(0).items.single { it.sha256 == sha256 }

        // Simulate 32 KiB already written to .part by a LAN download that dropped when leaving Wi-Fi.
        val part = File(ShelfCache.fileDir(ctx), "$sha256.part").apply {
            parentFile?.mkdirs()
            writeBytes(bytes.copyOf(32 * 1024))
        }
        assertEquals(32 * 1024L, part.length())

        // Continue through Drive -> completes from offset 32 KiB and verifies exact bytes & SHA-256.
        val result = ShelfCache.fetchFullFileResult(ctx, item.id, item.name, item.size, sha256)
        val ready = result as? ShelfFileResult.Ready ?: error("Expected Ready, got $result")
        assertEquals(bytes.toList(), ready.file.readBytes().toList())
        assertFalse(part.exists())

        // Same edit arriving again over LAN after already arriving via Drive stays a single item.
        val page = library.snapshot()
        library.apply("pc-lan", page.copy(cursor = "lan.1"))
        assertEquals(1, library.viewSince(0).items.count { it.id == noteUid })
        assertEquals(listOf("edit during switch"), library.viewSince(0).items.mapNotNull { it.text })
    }
}

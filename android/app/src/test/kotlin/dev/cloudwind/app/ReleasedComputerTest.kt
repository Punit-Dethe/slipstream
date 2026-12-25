package dev.cloudwind.app

import android.app.Application
import android.content.Context
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import androidx.work.Configuration
import androidx.work.WorkManager
import dev.cloudwind.core.Crypto
import dev.cloudwind.core.Pairing
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.InputStream
import java.net.InetAddress
import java.nio.file.Files
import java.security.KeyStore
import java.security.MessageDigest
import java.util.concurrent.CopyOnWriteArrayList
import javax.net.ssl.KeyManagerFactory
import javax.net.ssl.SSLContext
import javax.net.ssl.SSLServerSocket
import kotlin.concurrent.thread
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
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

/** People update the phone before the computer. The computer here answers as version 0.1.7 does. */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [30], application = Application::class, manifest = Config.NONE)
@SQLiteMode(SQLiteMode.Mode.NATIVE)
class ReleasedComputerTest {
    private val ctx: Context get() = RuntimeEnvironment.getApplication()
    private val requests = CopyOnWriteArrayList<String>()
    @Volatile private var offerIsOpen = true
    private lateinit var server: SSLServerSocket
    private lateinit var pin: String

    private fun answer(method: String, path: String): Pair<Int, String> = when ("$method $path") {
        "POST /lan/v1/pair" -> if (offerIsOpen) 200 to """{"v":1,"device_id":"dev-1","lan_token":"token","pc_name":"Desk","addrs":[]}"""
            else 401 to """{"error":"invalid_pair_token"}"""
        "GET /lan/v1/hello" -> 200 to """{"v":2,"service":"cloudwind","keepalive":true,"pc_name":"Desk","addrs":[],"push_wake":1,"push_registered":false,"device_id":"dev-1","quick_text":true}"""
        "GET /lan/v1/shelf/changes" -> 200 to
            """{"v":1,"cursor":"a.1","full":true,"more":false,"categories":[{"id":"work","name":"Work","order":0,"updated":1}],"items":[],"deleted":{"categories":[],"items":[]}}"""
        "GET /lan/v1/outbox" -> 200 to """{"v":1,"items":[]}"""
        else -> 404 to """{"error":"not_found"}"""
    }

    @Before fun start() {
        PretendedKeyStore.install()
        runCatching { WorkManager.initialize(ctx, Configuration.Builder().build()) }
        val cm = ctx.getSystemService(ConnectivityManager::class.java)
        val wifi = ShadowNetwork.newInstance(41)
        val abilities = ShadowNetworkCapabilities.newInstance()
        shadowOf(abilities).addTransportType(NetworkCapabilities.TRANSPORT_WIFI)
        shadowOf(cm).addNetwork(wifi, cm.activeNetworkInfo)
        shadowOf(cm).setNetworkCapabilities(wifi, abilities)

        val dir = Files.createTempDirectory("released").toFile()
        val keys = File(dir, "k.p12")
        val keytool = File(System.getProperty("java.home"), "bin/keytool" + if (File.separatorChar == '\\') ".exe" else "")
        val made = ProcessBuilder(keytool.path, "-genkeypair", "-alias", "pc", "-keyalg", "EC", "-groupname", "secp256r1",
            "-dname", "CN=test", "-validity", "2", "-storetype", "PKCS12", "-keystore", keys.path, "-storepass", "changeit").redirectErrorStream(true).start()
        made.inputStream.readBytes()
        check(made.waitFor() == 0)
        val store = KeyStore.getInstance("PKCS12").apply { keys.inputStream().use { load(it, "changeit".toCharArray()) } }
        dir.deleteRecursively()
        pin = Crypto.hex(MessageDigest.getInstance("SHA-256").digest(store.getCertificate("pc").encoded))
        val managers = KeyManagerFactory.getInstance(KeyManagerFactory.getDefaultAlgorithm()).apply { init(store, "changeit".toCharArray()) }
        val tls = SSLContext.getInstance("TLS").apply { init(managers.keyManagers, null, null) }
        server = tls.serverSocketFactory.createServerSocket(0, 16, InetAddress.getByName("127.0.0.1")) as SSLServerSocket
        thread(isDaemon = true) {
            while (true) {
                val socket = runCatching { server.accept() }.getOrNull() ?: break
                thread(isDaemon = true) { runCatching { socket.use { serve(it.inputStream.buffered(), it.outputStream) } } }
            }
        }
        forget()
    }

    @After fun stop() {
        server.close()
        forget()
    }

    private fun forget() {
        LanSession.reset()
        SecureStore(ctx).clear()
        Settings(ctx).clear()
        ShelfDb(ctx).clearAll()
    }

    private fun InputStream.line(): String? {
        val out = ByteArrayOutputStream()
        while (true) when (val b = read()) {
            -1 -> return null
            '\n'.code -> return out.toString().trimEnd('\r')
            else -> out.write(b)
        }
    }

    private fun serve(input: InputStream, output: java.io.OutputStream) {
        while (true) {
            val (method, target) = input.line()?.split(' ') ?: return
            val headers = generateSequence { input.line()?.takeIf(String::isNotEmpty) }.toList()
            var left = headers.firstOrNull { it.startsWith("Content-Length:", true) }?.substringAfter(':')?.trim()?.toLong() ?: 0
            while (left > 0) left -= input.skip(left).also { if (it <= 0) return }
            val path = target.substringBefore('?')
            requests += "$method $path"
            val (code, text) = answer(method, path)
            val body = text.toByteArray()
            output.write("HTTP/1.1 $code OK\r\nContent-Type: application/json\r\nContent-Length: ${body.size}\r\n\r\n".toByteArray() + body)
            output.flush()
        }
    }

    private fun scanned() = Pairing(lanFingerprint = pin, lanPort = server.localPort, pairToken = "offer", pcName = "Desk", lanAddrs = listOf("127.0.0.1"))

    private fun asked(path: String) = requests.count { it.endsWith(path) }

    @Test fun theOlderComputerKeepsWorkingAndIsNotAskedAgainAndAgain() {
        val joined = LanSession.tryEnrollAtPair(ctx, scanned(), "Phone") as LanSession.Enrollment.Single
        SecureStore(ctx).savePairing(joined.pairing)
        val sync = ShelfSyncManager(ctx)
        repeat(5) { assertTrue(sync.syncNow() is ShelfSyncManager.Outcome.Synced) }
        assertEquals(listOf("Work"), ShelfDb(ctx).readMirror().categories.values.map { it.name })
        assertEquals(OutboxReceiver.Outcome.Checked(0, 0), OutboxReceiver(ctx).check(0))
        assertEquals("whether the computer was updated", 1, asked("/mesh/upgrade"))
        assertEquals(0, requests.count { "/peer/" in it || it.endsWith("/mesh/session") || it.endsWith("/mesh/members") })
        assertFalse(SecureStore(ctx).hasGroup())
        assertFalse(Settings(ctx).pcMultiCategory)
        assertFalse(Settings(ctx).revokedByPc)
    }

    @Test fun aCodeScannedWhileTheComputerSleptWorksOnceItIsAwake() {
        SecureStore(ctx).savePairing(scanned())
        assertTrue(ShelfSyncManager(ctx).syncNow() is ShelfSyncManager.Outcome.Synced)
        assertEquals("token", SecureStore(ctx).loadPairing()?.lanToken)
    }

    /** It used to say "Not connected" for good, with nothing to do about it. */
    @Test fun aCodeThatRanOutBeforeTheComputerWokeAsksForANewOne() {
        offerIsOpen = false
        SecureStore(ctx).savePairing(scanned())
        Settings(ctx).pcName = "Desk"
        assertEquals(ShelfSyncManager.Outcome.Revoked, ShelfSyncManager(ctx).syncNow())
        assertFalse(SecureStore(ctx).hasPairing())
        assertTrue(Settings(ctx).revokedByPc)
        assertEquals("Desk", Settings(ctx).revokedPcName)
        assertEquals(1, asked("/pair"))
        assertEquals(ShelfSyncManager.Outcome.Unpaired, ShelfSyncManager(ctx).syncNow())
    }

    @Test fun aFailedDownloadIsMentionedOnceAndNotAtEveryAttempt() {
        val store = OutboxStore(ctx)
        assertFalse(store.shouldAnnounceFailure("a"))
        assertTrue(store.shouldAnnounceFailure("a", atOnce = true))
        assertFalse(store.shouldAnnounceFailure("a", atOnce = true))
        store.clearWork("a")
        assertTrue(store.shouldAnnounceFailure("a", atOnce = true))
    }

    @Test fun aPhoneWithoutAComputerHasNowhereToSend() {
        assertFalse(SendTargets.any(ctx))
        SecureStore(ctx).savePairing(scanned())
        assertTrue(SendTargets.any(ctx))
        assertNotNull(SecureStore(ctx).loadPairing())
    }
}

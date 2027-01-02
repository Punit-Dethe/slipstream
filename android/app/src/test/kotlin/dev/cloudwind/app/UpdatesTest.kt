package dev.cloudwind.app

import android.app.Application
import android.content.Context
import android.content.Intent
import android.content.pm.PackageInfo
import android.content.pm.PackageInstaller
import android.content.pm.Signature
import java.io.File
import java.net.InetAddress
import java.net.ServerSocket
import java.security.KeyPairGenerator
import java.security.MessageDigest
import java.security.spec.ECGenParameterSpec
import java.util.Base64
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import kotlin.concurrent.thread
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import org.robolectric.shadows.ShadowStatFs

/** Looking, downloading and checking against a pretended GitHub, up to handing the APK to the system. */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [30, 33], application = Application::class, manifest = Config.NONE)
class UpdatesTest {
    private val ctx: Context get() = RuntimeEnvironment.getApplication()
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
    private val keys = KeyPairGenerator.getInstance("EC").apply { initialize(ECGenParameterSpec("secp256r1")) }.generateKeyPair()
    private val apk = ByteArray(300_000) { it.toByte() }
    private val file get() = File(ctx.cacheDir, "update.apk")
    private val asked = ArrayList<String>()
    private var agents = HashSet<String?>()
    private val pages = HashMap<String, ByteArray>()
    private val server = ServerSocket(0, 50, InetAddress.getByName("127.0.0.1"))
    private val reached = CountDownLatch(1)
    private var hold: CountDownLatch? = null
    private var now = 1_800_000_000_000L

    @Before fun start() {
        thread(isDaemon = true) {
            while (true) {
                val call = runCatching { server.accept() }.getOrNull() ?: break
                thread(isDaemon = true) { runCatching { call.use(::answer) } }
            }
        }
        ShadowStatFs.registerStats(ctx.cacheDir, 1_000_000, 1_000_000, 1_000_000)
        shadowOf(ctx.packageManager).run {
            setCanRequestPackageInstalls(true)
            installPackage(info(ctx.packageName, 14, "0.2.3", "aa"))
        }
        release()
    }

    private fun answer(call: java.net.Socket) {
        val lines = call.getInputStream().bufferedReader().let { input -> generateSequence { input.readLine()?.ifEmpty { null } }.toList() }
        val path = lines.first().split(" ")[1]
        synchronized(asked) {
            asked += path
            agents += lines.firstOrNull { it.startsWith("User-Agent: ") }?.substringAfter(": ")
        }
        val page = pages[path]
        val out = call.getOutputStream()
        out.write("HTTP/1.1 ${if (page == null) 404 else 200} x\r\nContent-Length: ${page?.size ?: 0}\r\nConnection: close\r\n\r\n".toByteArray())
        if (page == null) return
        val half = page.size / 2
        out.write(page, 0, half)
        out.flush()
        if (page.size > 100_000) { reached.countDown(); hold?.await(20, TimeUnit.SECONDS) }
        out.write(page, half, page.size - half)
    }

    @After fun stop() {
        hold?.countDown()
        scope.cancel()
        server.close()
    }

    @Suppress("DEPRECATION")
    private fun info(name: String, code: Int, version: String, signer: String) = PackageInfo().apply {
        packageName = name
        versionCode = code
        versionName = version
        signatures = arrayOf(Signature(signer))
        applicationInfo = android.content.pm.ApplicationInfo().apply { packageName = name }
    }

    private fun release(version: String = "0.2.5", kind: String = "android", hash: String = sha(apk), size: Int = apk.size) {
        val body = """{"format":1,"version":"$version","notes":[{"title":"New","text":"Something."}],""" +
            """"files":{"$kind":{"name":"perch.apk","size":$size,"sha256":"$hash"}}}"""
        val sign = java.security.Signature.getInstance("SHA256withECDSA").apply { initSign(keys.private); update(body.toByteArray()) }.sign()
        pages["/latest/download/update.json"] = body.toByteArray()
        pages["/latest/download/update.json.sig"] = Base64.getEncoder().encode(sign)
        pages["/download/slipstream-v$version/perch.apk"] = apk
    }

    private fun sha(bytes: ByteArray) = MessageDigest.getInstance("SHA-256").digest(bytes).joinToString("") { "%02x".format(it) }

    private fun updates() = Updates(
        ctx, scope, own = "0.2.3", site = "http://127.0.0.1:${server.localPort}",
        key = Base64.getEncoder().encodeToString(keys.public.encoded.takeLast(65).toByteArray()), clock = { now },
    )

    private fun Updates.wait(what: (UpdateState) -> Boolean): UpdateState = runBlocking { withTimeout(15_000) { state.first(what) } }

    /** What the system reads from the downloaded file. */
    private fun archive(name: String = ctx.packageName, code: Int = 15, version: String = "0.2.5", signer: String = "aa") =
        shadowOf(ctx.packageManager).setPackageArchiveInfo(file.path, info(name, code, version, signer))

    @Test fun itLooksOnceADayAndOnlyIfWanted() = runBlocking {
        val updates = updates()
        updates.setAutomatic(false)
        updates.lookIfDue()
        assertEquals(0, asked.size)
        updates.setAutomatic(true)
        updates.lookIfDue()
        assertEquals("0.2.5", updates.state.value.newer?.version)
        assertEquals(2, asked.size)
        assertEquals(setOf<String?>("Perch"), agents)
        now += 23 * 3_600_000L
        updates.lookIfDue()
        updates().lookIfDue()
        assertEquals(2, asked.size)
        now += 2 * 3_600_000L
        updates.lookIfDue()
        assertEquals(4, asked.size)
        // The clock of the phone was wrong and is set back.
        now -= 400 * 24 * 3_600_000L
        updates.lookIfDue()
        assertEquals(6, asked.size)
    }

    @Test fun eachVersionComesByItselfOnce() = runBlocking {
        val updates = updates()
        assertFalse(updates.isNews(updates.state.value))
        updates.look()
        assertTrue(updates.isNews(updates.state.value))
        updates.open()
        assertTrue(updates.state.value.open)
        updates.close()
        assertFalse(updates.isNews(updates.state.value))
        // It stays in the settings, also after the next start.
        val later = updates()
        assertEquals("0.2.5", later.state.value.newer?.version)
        assertFalse(later.isNews(later.state.value))
        release("0.2.6")
        later.look()
        assertTrue(later.isNews(later.state.value))
        later.setAutomatic(false)
        assertFalse(later.isNews(later.state.value))
    }

    @Test fun theSameAnOlderAndAMissingFileAreNoUpdate() = runBlocking {
        for (version in listOf("0.2.3", "0.2.2")) {
            release(version)
            val updates = updates()
            assertNull(updates.look())
            assertNull(updates.state.value.newer)
            assertTrue(updates.state.value.upToDate)
        }
        release(kind = "macos")
        val updates = updates()
        assertNull(updates.look())
        assertNull(updates.state.value.newer)
    }

    @Test fun aWrongSignatureAndNoAnswerSayNothingIsKnown() = runBlocking {
        pages["/latest/download/update.json"] = pages.getValue("/latest/download/update.json") + ' '.code.toByte()
        val updates = updates()
        assertNotNull(updates.look())
        pages.clear()
        assertNotNull(updates.look())
        assertNull(updates.state.value.newer)
        assertFalse(updates.state.value.upToDate)
        assertFalse(updates.state.value.looking)
    }

    @Test fun aDamagedOrForeignFileIsNotInstalled() = runBlocking {
        fun attempt(): String {
            val updates = updates()
            runBlocking { updates.look() }
            updates.update()
            val end = updates.wait { it.problem != null }
            assertEquals(UpdateStep.OFFER, end.step)
            val gone = System.currentTimeMillis() + 5_000
            while (file.exists() && System.currentTimeMillis() < gone) Thread.sleep(10)
            assertFalse(file.exists())
            assertTrue(ctx.packageManager.packageInstaller.allSessions.isEmpty())
            return end.problem!!
        }
        archive()
        release(hash = "0".repeat(64))
        assertTrue(attempt().contains("damaged"))
        release(size = apk.size - 1)
        assertTrue(attempt().contains("damaged"))
        release(size = apk.size + 1)
        assertTrue(attempt().contains("stopped"))
        release()
        for (wrong in listOf<() -> Unit>({ archive(name = "org.other") }, { archive(code = 14) }, { archive(signer = "bb") }, { archive(version = "0.2.4") })) {
            wrong()
            assertTrue(attempt().contains("not a newer Perch"))
        }
        archive()
        ShadowStatFs.registerStats(ctx.cacheDir, 1, 1, 1)
        assertEquals(dev.cloudwind.core.PHONE_IS_FULL, attempt())
    }

    @Test fun aSoundFileGoesToTheSystem() {
        file.writeText("left behind")
        val updates = updates()
        assertFalse(file.exists())
        archive()
        runBlocking { updates.look() }
        shadowOf(ctx.packageManager).setCanRequestPackageInstalls(false)
        updates.update()
        assertEquals(UpdateStep.ALLOW, updates.state.value.step)
        updates.allowed()
        assertEquals(UpdateStep.ALLOW, updates.state.value.step)
        shadowOf(ctx.packageManager).setCanRequestPackageInstalls(true)
        updates.allowed()
        updates.wait { it.step == UpdateStep.INSTALL && it.progress == 1f }
        val installer = ctx.packageManager.packageInstaller
        val until = System.currentTimeMillis() + 5_000
        while ((installer.allSessions.isEmpty() || file.exists()) && System.currentTimeMillis() < until) Thread.sleep(10)
        assertNull(updates.state.value.problem)
        val id = installer.allSessions.single().sessionId
        assertFalse(file.exists())

        fun answer(status: Int, session: Int = id, more: Intent.() -> Unit = {}) = UpdateReceiver().onReceive(
            ctx, Intent().putExtra(PackageInstaller.EXTRA_SESSION_ID, session).putExtra(PackageInstaller.EXTRA_STATUS, status).apply(more),
        )
        answer(PackageInstaller.STATUS_FAILURE, session = id + 1)
        answer(PackageInstaller.STATUS_PENDING_USER_ACTION) { putExtra(Intent.EXTRA_INTENT, Intent("ask")) }
        assertEquals("ask", updates.wait { it.question != null }.question?.action)
        updates.asked()
        // The user said no to the system.
        answer(PackageInstaller.STATUS_FAILURE_ABORTED)
        assertNull(updates.wait { it.step == UpdateStep.OFFER }.problem)
    }

    @Test fun cancelEndsTheDownloadAndTheNextOneStartsOver() {
        archive()
        val updates = updates()
        runBlocking { updates.look() }
        hold = CountDownLatch(1)
        updates.update()
        assertTrue(reached.await(10, TimeUnit.SECONDS))
        updates.wait { it.progress > 0f }
        updates.close()
        assertEquals(UpdateStep.OFFER, updates.state.value.step)
        assertFalse(updates.state.value.open)
        updates.update()
        hold!!.countDown()
        updates.wait { it.step == UpdateStep.INSTALL }
        assertEquals(2, asked.count { it.endsWith("perch.apk") })
    }
}

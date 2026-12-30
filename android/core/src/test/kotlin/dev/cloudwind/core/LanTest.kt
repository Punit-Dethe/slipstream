package dev.cloudwind.core

import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.IOException
import java.util.Base64
import java.util.concurrent.CountDownLatch
import java.util.concurrent.FutureTask
import java.util.concurrent.TimeUnit
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

class LanBasicsTest {
    private val key = ByteArray(32) { it.toByte() }

    @Test
    fun auth_token_matches_the_rust_agent_and_an_independent_hmac() {
        // Same vector as the Rust test `lan_token_is_stable_across_implementations`.
        assertEquals("a705ba1efe81f5e88a6bde701f73204c7dade81427253c5881607ff21720cbcc", lanAuthToken(key))
    }

    @Test
    fun pairing_carries_the_pc_certificate_fingerprint_and_port() {
        val fp = "ab".repeat(32)
        val k = Base64.getUrlEncoder().withoutPadding().encodeToString(key)
        fun code(extra: String) = "cloudwind://pair/" + Base64.getUrlEncoder().withoutPadding().encodeToString(
            """{"v":1,"key":"$k","url":"https://x.example","token":"t"$extra}""".toByteArray(),
        )
        val p = Pairing.parse(code(""","fp":"$fp","port":47615"""))!!
        assertEquals(fp, p.lanFingerprint)
        assertEquals(47615, p.lanPort)
        // Codes need a valid port and certificate fingerprint to pair.
        assertNull(Pairing.parse(code("")))
        assertNull(Pairing.parse(code(""","fp":"not-hex","port":99999""")))
        assertNull(Pairing.parse(code(""","fp":"$fp","port":99999""")))

        // New per-phone fields: pair_token, pc_name, addrs, and effectiveLanToken().
        val p2 = Pairing.parse(
            code(""","fp":"$fp","port":47615,"pair_token":"offer123","pc_name":"Studio PC","addrs":["192.168.1.5","10.0.0.2"]"""),
        )!!
        assertEquals("offer123", p2.pairToken)
        assertEquals("Studio PC", p2.pcName)
        assertEquals(listOf("192.168.1.5", "10.0.0.2"), p2.lanAddrs)
        assertEquals(lanAuthToken(key), p2.effectiveLanToken())
        val enrolled = p2.copy(pairToken = null, deviceId = "dev-1", lanToken = "per-device-secret")
        assertEquals("per-device-secret", enrolled.effectiveLanToken())
    }

    @Test
    fun pairing_ignores_obsolete_cloud_fields_in_lan_codes() {
        val k = Base64.getUrlEncoder().withoutPadding().encodeToString(key)
        fun code(fields: String) = "cloudwind://pair/" + Base64.getUrlEncoder().withoutPadding().encodeToString(
            """{"v":1,"key":"$k"$fields}""".toByteArray(),
        )
        val fp = "ab".repeat(32)
        val lan = ""","fp":"$fp","port":48415,"pair_token":"offer","pc_name":"Studio PC","addrs":["192.168.1.5"]"""
        val local = assertNotNull(Pairing.parse(code(lan)))
        assertContentEquals(key, local.key)
        assertEquals("offer", local.pairToken)
        assertEquals(fp, local.lanFingerprint)
        assertEquals(48415, local.lanPort)
        assertEquals("Studio PC", local.pcName)
        assertEquals(listOf("192.168.1.5"), local.lanAddrs)

        assertNull(Pairing.parse(code(""","url":"https://x.example/","token":"t"""")))
        val legacy = assertNotNull(Pairing.parse(code(""","fp":"$fp","port":48415,"url":"https://x.example","token":"t"""")))
        assertEquals(lanAuthToken(key), legacy.effectiveLanToken())
        assertNotNull(Pairing.parse(code(lan + ""","url":"https://x.example"""")))

    }

    @Test
    fun client_id_validation_matches_protocol() {
        assertTrue(LanClient.isValidClientId("job-1234_abc.XYZ~"))
        assertTrue(LanClient.isValidClientId("a".repeat(128)))
        assertFalse(LanClient.isValidClientId(""))
        assertFalse(LanClient.isValidClientId("a".repeat(129)))
        assertFalse(LanClient.isValidClientId("has space"))
        assertFalse(LanClient.isValidClientId("tab\tid"))
        assertFalse(LanClient.isValidClientId("non-ascii-\u00e9"))
    }
}

class LanQuickSendIdempotencyTest {
    private var server: com.sun.net.httpserver.HttpsServer? = null
    private val token = "tok-qs"

    @AfterTest
    fun stop() {
        server?.stop(0)
        server = null
    }

    private data class Pc(val port: Int, val pin: String)

    private fun startPc(handler: (com.sun.net.httpserver.HttpExchange, ByteArray) -> Unit): Pc {
        val dir = File.createTempFile("cwqs", "").also { it.delete(); it.mkdirs() }
        val ks = File(dir, "k.p12")
        val keytool = File(
            System.getProperty("java.home"),
            "bin/keytool" + if (System.getProperty("os.name").startsWith("Windows")) ".exe" else "",
        )
        val p = ProcessBuilder(
            keytool.path, "-genkeypair", "-alias", "pc", "-keyalg", "EC", "-groupname", "secp256r1",
            "-dname", "CN=cloudwind-qs-test", "-validity", "2", "-storetype", "PKCS12",
            "-keystore", ks.path, "-storepass", "changeit", "-keypass", "changeit",
        ).redirectErrorStream(true).start()
        val out = p.inputStream.bufferedReader().readText()
        check(p.waitFor() == 0) { "keytool failed: $out" }
        val store = java.security.KeyStore.getInstance("PKCS12").apply { ks.inputStream().use { load(it, "changeit".toCharArray()) } }
        val pin = Crypto.hex(java.security.MessageDigest.getInstance("SHA-256").digest(store.getCertificate("pc").encoded))
        val kmf = javax.net.ssl.KeyManagerFactory.getInstance(javax.net.ssl.KeyManagerFactory.getDefaultAlgorithm()).apply {
            init(store, "changeit".toCharArray())
        }
        val ctx = javax.net.ssl.SSLContext.getInstance("TLS").apply { init(kmf.keyManagers, null, null) }
        val s = com.sun.net.httpserver.HttpsServer.create(java.net.InetSocketAddress("127.0.0.1", 0), 0)
        s.httpsConfigurator = com.sun.net.httpserver.HttpsConfigurator(ctx)
        s.createContext("/") { ex ->
            try {
                val reqBody = ex.requestBody.readBytes()
                if (ex.requestURI.path != "/lan/v1/pair" && ex.requestHeaders.getFirst("Authorization") != "Bearer $token") {
                    ex.sendResponseHeaders(401, -1)
                    return@createContext
                }
                handler(ex, reqBody)
            } finally {
                ex.close()
            }
        }
        s.start()
        server = s
        return Pc(s.address.port, pin)
    }

    private fun com.sun.net.httpserver.HttpExchange.reply(code: Int, body: String) {
        val bytes = body.toByteArray(Charsets.UTF_8)
        responseHeaders.add("Content-Type", "application/json")
        sendResponseHeaders(code, bytes.size.toLong())
        responseBody.use { it.write(bytes) }
    }

    @Test
    fun closing_a_lan_client_interrupts_a_parked_event_and_rejects_new_sockets() {
        val parked = CountDownLatch(1)
        val release = CountDownLatch(1)
        val pc = startPc { ex, _ ->
            parked.countDown()
            if (release.await(10, TimeUnit.SECONDS)) ex.reply(200, """{"v":1,"generation":"1"}""")
        }
        val lan = LanClient("127.0.0.1", pc.port, pc.pin, token)
        val waiting = FutureTask { runCatching { lan.events(waitSecs = 50) }.exceptionOrNull() }
        Thread(waiting).apply { isDaemon = true; start() }
        try {
            assertTrue(parked.await(5, TimeUnit.SECONDS))
            lan.close()
            assertTrue(waiting.get(2, TimeUnit.SECONDS) is IOException)
            assertFailsWith<IOException> { lan.events(waitSecs = 0) }
        } finally {
            release.countDown()
            lan.close()
        }
    }

    @Test
    fun resting_the_socket_pool_leaves_active_exchanges_and_future_requests_usable() {
        val started = CountDownLatch(1)
        val release = CountDownLatch(1)
        val pc = startPc { ex, _ ->
            if (ex.requestURI.path == "/waiting") {
                started.countDown()
                check(release.await(5, TimeUnit.SECONDS))
            }
            ex.reply(200, "ok")
        }
        val headers = listOf("Authorization" to "Bearer $token")
        LanHttp("127.0.0.1", pc.port, LanClient.pinnedSslSocketFactory(pc.pin), 2_000, 5_000).use { http ->
            val waiting = FutureTask { http.exchange("GET", "/waiting", headers).text() }
            Thread(waiting).apply { isDaemon = true; start() }
            try {
                assertTrue(started.await(5, TimeUnit.SECONDS))
                http.rest()
            } finally {
                release.countDown()
            }
            assertEquals("ok", waiting.get(5, TimeUnit.SECONDS))
            assertEquals("ok", http.exchange("GET", "/again", headers).text())
        }
    }

    @Test
    fun legacy_event_requests_preserve_the_wait_and_socket_callback() {
        val queries = java.util.concurrent.LinkedBlockingQueue<String>()
        val pc = startPc { ex, _ ->
            if (ex.requestURI.path == "/lan/v1/events") {
                ex.reply(404, """{"error":"not_found"}""")
            } else {
                queries.add(ex.requestURI.rawQuery.orEmpty())
                ex.reply(200, """{"v":1,"generation":"2"}""")
            }
        }
        LanClient("127.0.0.1", pc.port, pc.pin, token).use { lan ->
            assertEquals("2", lan.events(waitSecs = 0).generation)
            assertEquals("wait=0", queries.remove())
            var socketSeen = false
            assertEquals("2", lan.events(afterOutbox = "2", after = "combined", waitSecs = 3, onSocket = { socketSeen = true }).generation)
            assertEquals(setOf("after=2", "wait=3"), queries.remove().split('&').toSet())
            assertTrue(socketSeen)
        }
    }

    @Test
    fun plan_and_put_send_client_id_and_parse_duplicate_replay_as_stored() {
        val data = "hello quick send".toByteArray()
        val sha = Crypto.hex(java.security.MessageDigest.getInstance("SHA-256").digest(data))
        val receipts = LinkedHashMap<String, String>()
        var planRequests = 0
        var putRequests = 0
        val seenPlanBodies = mutableListOf<String>()
        val seenPutQueries = mutableListOf<String>()

        val pc = startPc { ex, body ->
            val path = ex.requestURI.path
            val query = ex.requestURI.rawQuery.orEmpty()
            when {
                path == "/lan/v1/plan" -> {
                    planRequests++
                    val raw = body.toString(Charsets.UTF_8)
                    seenPlanBodies += raw
                    val cid = Regex("\"client_id\":\"([^\"]+)\"").find(raw)?.groupValues?.get(1)
                    if (cid != null && cid in receipts) {
                        ex.reply(200, """{"have":["job1"],"cloud":[],"want":[]}""")
                    } else {
                        ex.reply(200, """{"have":[],"cloud":[],"want":[{"id":"job1","offset":0}]}""")
                    }
                }
                path == "/lan/v1/file/$sha" -> {
                    putRequests++
                    seenPutQueries += query
                    val cid = Regex("(?:^|&)client_id=([^&]+)").find(query)?.groupValues?.get(1)
                    if (cid != null && cid in receipts) {
                        ex.reply(200, """{"stored":true,"duplicate":true,"drop_id":"${receipts[cid]}"}""")
                    } else {
                        val dropId = "drop-${receipts.size + 1}"
                        if (cid != null) receipts[cid] = dropId
                        ex.reply(200, """{"stored":true,"drop_id":"$dropId"}""")
                    }
                }
                else -> ex.reply(404, """{"error":"not_found"}""")
            }
        }

        LanClient("127.0.0.1", pc.port, pc.pin, token).use { lan ->
            val cid = "cid-quick-001"
            val p1 = lan.plan(listOf(LanPlanItem("job1", sha, data.size.toLong(), delivery = "quick", client_id = cid)))
            assertEquals(emptyList(), p1.have)
            assertEquals(listOf(LanWant("job1", 0)), p1.want)
            assertTrue(seenPlanBodies.single().contains("\"client_id\":\"$cid\""))

            val r1 = lan.send(sha, data.size.toLong(), 0, "note.txt", 1700, { ByteArrayInputStream(data) }, delivery = "quick", clientId = cid)
            assertEquals(LanSend.Stored(duplicate = false), r1)
            assertTrue(seenPutQueries.single().contains("client_id=$cid"))
            assertTrue(seenPutQueries.single().contains("delivery=quick"))

            // Direct PUT replay with same client_id returns stored:true, duplicate:true -> LanSend.Stored(duplicate = true).
            val r2 = lan.send(sha, data.size.toLong(), 0, "note.txt", 1700, { ByteArrayInputStream(data) }, delivery = "quick", clientId = cid)
            assertEquals(LanSend.Stored(duplicate = true), r2)
            assertEquals(1, receipts.size)

            // Subsequent /plan with same client_id sees receipt in `have`.
            val p2 = lan.plan(listOf(LanPlanItem("job1", sha, data.size.toLong(), delivery = "quick", client_id = cid)))
            assertEquals(listOf("job1"), p2.have)
            assertEquals(emptyList(), p2.want)
            assertEquals(2, planRequests)
            assertEquals(2, putRequests)
        }
    }

    @Test
    fun quick_text_sends_inline_json_dedupes_and_falls_back_on_404_or_400() {
        val receipts = LinkedHashMap<String, String>()
        var quickHits = 0
        var mode = "ok"

        val pc = startPc { ex, body ->
            val path = ex.requestURI.path
            if (path != "/lan/v1/quick") {
                ex.reply(404, """{"error":"not_found"}""")
                return@startPc
            }
            quickHits++
            when (mode) {
                "404" -> ex.reply(404, """{"error":"not_found"}""")
                "400" -> ex.reply(400, """{"error":"bad_request"}""")
                "413" -> ex.reply(413, """{"error":"too_large"}""")
                "423" -> ex.reply(423, """{"error":"busy"}""")
                "revoked" -> ex.reply(401, """{"error":"device_revoked"}""")
                else -> {
                    val raw = body.toString(Charsets.UTF_8)
                    val cid = Regex("\"client_id\":\"([^\"]+)\"").find(raw)?.groupValues?.get(1)
                    val kind = Regex("\"kind\":\"([^\"]+)\"").find(raw)?.groupValues?.get(1) ?: "text"
                    if (cid != null && cid in receipts) {
                        ex.reply(200, """{"stored":true,"duplicate":true,"item_id":"${receipts[cid]}","kind":"$kind"}""")
                    } else {
                        val id = "it-${receipts.size + 1}"
                        if (cid != null) receipts[cid] = id
                        ex.reply(200, """{"stored":true,"item_id":"$id","kind":"$kind"}""")
                    }
                }
            }
        }

        LanClient("127.0.0.1", pc.port, pc.pin, token).use { lan ->
            val r1 = lan.sendQuickText("link", "https://example.com", "cid-t1")
            assertEquals(LanQuickTextResult.Stored("it-1", "link", duplicate = false), r1)
            val r2 = lan.sendQuickText("link", "https://example.com", "cid-t1")
            assertEquals(LanQuickTextResult.Stored("it-1", "link", duplicate = true), r2)

            mode = "400"
            assertEquals(LanQuickTextResult.Unsupported, lan.sendQuickText("text", "hi", "cid-t2"))
            mode = "413"
            assertEquals(LanQuickTextResult.TooLarge, lan.sendQuickText("text", "big", "cid-t3"))
            mode = "423"
            assertEquals(LanQuickTextResult.Busy, lan.sendQuickText("text", "busy", "cid-t4"))
            mode = "revoked"
            assertFailsWith<LanRevoked> { lan.sendQuickText("text", "rev", "cid-t5") }

            // 404 caches unsupported on this client instance so subsequent calls skip network round trips.
            mode = "404"
            val before404 = quickHits
            assertEquals(LanQuickTextResult.Unsupported, lan.sendQuickText("text", "old pc", "cid-t6"))
            assertEquals(before404 + 1, quickHits)
            assertEquals(LanQuickTextResult.Unsupported, lan.sendQuickText("text", "old pc 2", "cid-t7"))
            assertEquals(before404 + 1, quickHits)
        }
    }

    @Test
    fun pair_maps_410_offer_closed_and_409_account_conflict() {
        var mode = 410
        val pc = startPc { ex, _ ->
            if (ex.requestURI.path != "/lan/v1/pair") {
                ex.reply(404, """{"error":"not_found"}""")
                return@startPc
            }
            when (mode) {
                410 -> ex.reply(410, """{"error":"offer_closed"}""")
                409 -> ex.reply(409, """{"error":"account_conflict"}""")
                else -> ex.reply(401, """{"error":"invalid_pair_token"}""")
            }
        }
        LanClient("127.0.0.1", pc.port, pc.pin, "").use { lan ->
            assertFailsWith<LanInvalidPairToken> { lan.pair("offer-1", "Pixel 9") }
            mode = 409
            assertFailsWith<LanPairConflict> { lan.pair("offer-1", "Pixel 9") }
            mode = 401
            assertFailsWith<LanInvalidPairToken> { lan.pair("offer-1", "Pixel 9") }
        }
    }
}

/**
 * Real end-to-end: launches the Rust agent (`cloudwind run`) and drives it from Kotlin over actual TLS with a
 * pinned certificate. Skipped unless CLOUDWIND_BIN points at the built agent.
 */
class LanEndToEndTest {
    private val bin = System.getenv("CLOUDWIND_BIN")
    private var proc: Process? = null
    private lateinit var dir: File

    @AfterTest fun stop() { proc?.destroy(); proc?.waitFor(5, TimeUnit.SECONDS) }

    private fun sh(vararg cmd: String) = ProcessBuilder(*cmd).redirectErrorStream(true).start().also { it.waitFor() }

    private class Pc(val port: Int, val fp: String, val key: ByteArray, val received: File)

    private fun startPc(): Pc {
        dir = File.createTempFile("cwlan", "").also { it.delete(); it.mkdirs() }
        val cfg = File(dir, "c.json")
        sh(bin, "--config", cfg.path, "init").also { check(it.exitValue() == 0) }
        val json = kotlinx.serialization.json.Json.parseToJsonElement(cfg.readText()) as kotlinx.serialization.json.JsonObject
        cfg.writeText(kotlinx.serialization.json.JsonObject(json + ("receive_dir" to kotlinx.serialization.json.JsonPrimitive(File(dir, "received").path))).toString())
        val keyB64 = Regex("\"key\":\\s*\"([^\"]+)\"").find(cfg.readText())!!.groupValues[1]
        val key = Base64.getUrlDecoder().decode(keyB64)
        proc = ProcessBuilder(bin, "--config", cfg.path, "run", "--bind", "127.0.0.1", "--port", "0", "--no-ui", "--no-tray")
            .redirectErrorStream(true).start()
        val line = proc!!.inputStream.bufferedReader().readLine() ?: error("agent printed nothing")
        val m = Regex("listening on 127\\.0\\.0\\.1:(\\d+) \\(certificate ([0-9a-f]{64})\\)").find(line) ?: error("unexpected: $line")
        return Pc(m.groupValues[1].toInt(), m.groupValues[2], key, File(dir, "received"))
    }

    private fun item(id: String, data: ByteArray) =
        LanPlanItem(id, Crypto.hex(java.security.MessageDigest.getInstance("SHA-256").digest(data)), data.size.toLong(), delivery = "save", client_id = id)

    @Test
    fun pinned_handshake_auth_plan_resume_and_dedup() {
        if (bin.isNullOrEmpty()) return
        val pc = startPc()
        val token = lanAuthToken(pc.key)

        // --- trust: only the exact pinned certificate and the right key are accepted
        assertTrue(LanClient("127.0.0.1", pc.port, pc.fp, token).hello(), "pinned handshake works")
        assertFalse(LanClient("127.0.0.1", pc.port, "00".repeat(32), token).hello(), "a different certificate is refused")
        assertFalse(LanClient("127.0.0.1", pc.port, pc.fp, "wrong-token").hello(), "wrong token is refused")
        assertNotNull(LanFinder(pc.fp, token, pc.port).find(listOf("10.255.255.1", "127.0.0.1")), "finder skips dead addresses")
        val lan = LanClient("127.0.0.1", pc.port, pc.fp, token)

        // --- plan -> send -> verified on the PC
        val photo = ByteArray(300_000) { (it * 31 % 251).toByte() }
        val video = ByteArray(3_000_000) { (it * 7 % 253).toByte() }
        var plan = lan.plan(listOf(item("p1", photo), item("v1", video)))
        assertEquals(listOf("p1", "v1"), plan.want.map { it.id })
        assertEquals(0L, plan.want[0].offset)
        val r = lan.send(item("p1", photo).sha256, photo.size.toLong(), 0, "IMG 1 & 2+3.jpg", 1_700_000_000, { ByteArrayInputStream(photo) }, delivery = "save", clientId = "p1")
        assertEquals(LanSend.Stored(duplicate = false), r)
        assertContentEquals(photo, File(pc.received, "IMG 1 & 2+3.jpg").readBytes())

        // --- a big video is interrupted partway; the PC keeps the partial and the plan tells us where to resume
        var chunks = 0
        assertFailsWith<UploadInterrupted> {
            lan.send(item("v1", video).sha256, video.size.toLong(), 0, "VID.mp4", null, { ByteArrayInputStream(video) }, delivery = "save", clientId = "v1", shouldStop = { ++chunks > 4 })
        }
        plan = lan.plan(listOf(item("v1", video)))
        val offset = plan.want.single().offset
        assertTrue(offset in 1 until video.size, "PC reports a partial offset, got $offset")
        assertEquals(LanSend.Conflict(offset), lan.send(item("v1", video).sha256, video.size.toLong(), 12345, "VID.mp4", null, { ByteArrayInputStream(video) }, delivery = "save", clientId = "v1"))
        val done = lan.send(item("v1", video).sha256, video.size.toLong(), offset, "VID.mp4", null, { ByteArrayInputStream(video) }, delivery = "save", clientId = "v1")
        assertEquals(LanSend.Stored(duplicate = false), done)
        assertContentEquals(video, File(pc.received, "VID.mp4").readBytes())

        // --- duplicates: the PC already has these bytes, so nothing is stored twice and the phone is told "have"
        plan = lan.plan(listOf(item("again", photo), item("p1", photo)))
        assertEquals(listOf("p1"), plan.have)
        assertEquals(LanSend.Stored(duplicate = true), lan.send(item("p1", photo).sha256, photo.size.toLong(), 0, "copy.jpg", null, { ByteArrayInputStream(photo) }, delivery = "save", clientId = "p1"))
        assertEquals(2, pc.received.listFiles { f -> !f.name.startsWith(".") }!!.size)

        // --- corrupt bytes are rejected, not stored
        val good = ByteArray(10_000) { 5 }
        val bad = good.copyOf().also { it[100] = 6 }
        assertEquals(LanSend.BadHash, lan.send(item("x", good).sha256, good.size.toLong(), 0, "bad.jpg", null, { ByteArrayInputStream(bad) }, delivery = "save", clientId = "x"))
        assertFalse(File(pc.received, "bad.jpg").exists())
    }

    private fun generatePhoneKey(): Pair<String, (String) -> String> {
        val kp = java.security.KeyPairGenerator.getInstance("EC")
            .apply { initialize(java.security.spec.ECGenParameterSpec("secp256r1")) }
            .generateKeyPair()
        val pub = GroupIdentity.encode(kp.public.encoded)
        val sign: (String) -> String = { text ->
            GroupIdentity.encode(java.security.Signature.getInstance("SHA256withECDSA").run {
                initSign(kp.private)
                update(text.toByteArray())
                sign()
            })
        }
        return pub to sign
    }

    private fun openInvitationQr(uiPort: Int): Pairing {
        var qr: String? = null
        for (i in 0 until 20) {
            try {
                val conn = java.net.URL("http://127.0.0.1:$uiPort/api/peers/add/open").openConnection() as java.net.HttpURLConnection
                conn.setRequestProperty("X-Slipstream-Token", File(dir, "api-token").readText())
                conn.requestMethod = "POST"
                conn.doOutput = true
                conn.connectTimeout = 5000
                conn.readTimeout = 5000
                conn.setRequestProperty("Content-Type", "application/json")
                conn.outputStream.use { it.write("""{"fresh":true}""".toByteArray(Charsets.UTF_8)) }
                if (conn.responseCode == 200) {
                    val body = conn.inputStream.bufferedReader().use { it.readText() }
                    qr = Regex("\"qr\":\"([^\"]+)\"").find(body)?.groupValues?.get(1)
                    if (qr != null) break
                }
            } catch (_: Exception) {}
            Thread.sleep(150)
        }
        return checkNotNull(Pairing.parse(checkNotNull(qr) { "failed to open /api/peers/add/open" }))
    }

    private fun closeInvitation(uiPort: Int) {
        val conn = java.net.URL("http://127.0.0.1:$uiPort/api/peers/add/close").openConnection() as java.net.HttpURLConnection
        conn.setRequestProperty("X-Slipstream-Token", File(dir, "api-token").readText())
        conn.requestMethod = "POST"
        conn.doOutput = true
        conn.outputStream.use { it.write("{}".toByteArray(Charsets.UTF_8)) }
        conn.responseCode
    }

    @Test
    fun protocol_hardening_against_live_agent() {
        if (bin.isNullOrEmpty()) return
        dir = File.createTempFile("cwproto", "").also { it.delete(); it.mkdirs() }
        val cfg = File(dir, "config.json")
        val recvDir = File(dir, "received").apply { mkdirs() }

        fun runAgent(vararg args: String): ProcessBuilder = ProcessBuilder(bin, *args).apply {
            environment()["USERPROFILE"] = dir.absolutePath
            environment()["HOME"] = dir.absolutePath
            redirectErrorStream(true)
        }

        check(runAgent("--config", cfg.path, "init").start().waitFor() == 0)
        // Point receive_dir into the isolated temp folder so Quick Send drops never touch real Downloads.
        val rawCfg = cfg.readText().trimEnd()
        val escapedRecv = recvDir.absolutePath.replace("\\", "\\\\")
        cfg.writeText(rawCfg.removeSuffix("}") + """, "receive_dir": "$escapedRecv"}""")

        val lanPort = 49715
        val uiPort = 49716
        proc = runAgent(
            "--config", cfg.path, "run",
            "--bind", "127.0.0.1",
            "--port", lanPort.toString(),
            "--ui-port", uiPort.toString(),
            "--no-tray",
        ).start()

        val reader = proc!!.inputStream.bufferedReader()
        var fp: String? = null
        val deadline = System.currentTimeMillis() + 15_000L
        while (System.currentTimeMillis() < deadline && fp == null) {
            val line = reader.readLine() ?: break
            val m = Regex("listening on 127\\.0\\.0\\.1:$lanPort \\(certificate ([0-9a-f]{64})\\)").find(line)
            if (m != null) fp = m.groupValues[1]
        }
        val pin = checkNotNull(fp) { "agent did not report listening certificate on port $lanPort" }
        // Drain remaining stdout on a daemon thread so the agent never blocks on pipe writes.
        Thread { while (reader.readLine() != null) {} }.apply { isDaemon = true; start() }

        fun apiCall(method: String, path: String, jsonBody: String? = null): Pair<Int, String> {
            val conn = java.net.URL("http://127.0.0.1:$uiPort$path").openConnection() as java.net.HttpURLConnection
            conn.setRequestProperty("X-Slipstream-Token", File(dir, "api-token").readText())
            conn.requestMethod = method
            conn.connectTimeout = 5000
            conn.readTimeout = 10_000
            if (jsonBody != null) {
                conn.doOutput = true
                conn.setRequestProperty("Content-Type", "application/json")
                conn.outputStream.use { it.write(jsonBody.toByteArray(Charsets.UTF_8)) }
            }
            val code = conn.responseCode
            val stream = if (code in 200..299) conn.inputStream else (conn.errorStream ?: ByteArrayInputStream(ByteArray(0)))
            val text = stream.bufferedReader().use { it.readText() }
            return code to text
        }

        // Wait until local API is up and open an Add a device invitation.
        val pairing = openInvitationQr(uiPort)
        val pairToken = checkNotNull(pairing.pairToken)
        val (phoneKey, phoneSign) = generatePhoneKey()

        // 1. Pair with single-use invitation + verify closed card refuses with LanInvalidPairToken.
        val pairReply = LanClient("127.0.0.1", lanPort, pin, "", deviceName = "Smoke Phone").use { probe ->
            probe.pair(pairToken, "Smoke Phone", key = phoneKey, members = emptyList())
        }
        val member = checkNotNull(pairReply.member)
        closeInvitation(uiPort)
        LanClient("127.0.0.1", lanPort, pin, "").use { probe ->
            assertFailsWith<LanInvalidPairToken> { probe.pair(pairToken, "Smoke Phone", key = phoneKey, members = emptyList()) }
        }
        LanClient("127.0.0.1", lanPort, pin, "wrong-bearer-token").use { bad ->
            assertFailsWith<LanUnauthorized> { bad.outbox(0) }
        }

        val session = GroupSession(System::currentTimeMillis) {
            LanClient("127.0.0.1", lanPort, pin, "", deviceName = "Smoke Phone").use {
                it.openGroupSession(pin, member, phoneSign)
            }
        }
        LanClient("127.0.0.1", lanPort, pin, "", deviceName = "Smoke Phone", computerId = pin, session = session).use { lan ->
            // 2. Quick Send idempotency: PUT with client_id -> replay returns duplicate=true -> /plan returns have.
            val qsBytes = "Quick Send payload from live smoke test".toByteArray()
            val qsSha = Crypto.hex(java.security.MessageDigest.getInstance("SHA-256").digest(qsBytes))
            val cid = "smoke-client-id-001"
            val plan1 = lan.plan(listOf(LanPlanItem("j1", qsSha, qsBytes.size.toLong(), delivery = "quick", client_id = cid)))
            assertEquals(emptyList(), plan1.have)
            assertEquals(listOf(LanWant("j1", 0)), plan1.want)
            assertEquals(
                LanSend.Stored(duplicate = false),
                lan.send(qsSha, qsBytes.size.toLong(), 0, "smoke.txt", 1_700_000_000, { ByteArrayInputStream(qsBytes) }, delivery = "quick", clientId = cid),
            )
            assertEquals(
                LanSend.Stored(duplicate = true),
                lan.send(qsSha, qsBytes.size.toLong(), 0, "smoke.txt", 1_700_000_000, { ByteArrayInputStream(qsBytes) }, delivery = "quick", clientId = cid),
            )
            val plan2 = lan.plan(listOf(LanPlanItem("j1", qsSha, qsBytes.size.toLong(), delivery = "quick", client_id = cid)))
            assertEquals(listOf("j1"), plan2.have)
            assertEquals(emptyList(), plan2.want)

            // 3. Unified /lan/v1/events: snapshot + shelf wake + outbox wake + ETag/Range/SHA-256 download + ack.
            val snap = lan.events(waitSecs = 0)
            assertFalse(snap.isLegacy)
            val outboxGen = checkNotNull(snap.outbox_generation)
            val shelfCursor = checkNotNull(snap.shelf_cursor)

            // Trigger a shared-category shelf change -> /lan/v1/events wakes with hasShelf.
            val createdCat = lan.createShelfCategory("smoke-cat-1", "Smoke Shared", "#0A84FF")
            val shelfEv = lan.events(afterOutbox = outboxGen, sinceShelf = shelfCursor, waitSecs = 5)
            assertTrue(shelfEv.hasShelf, "expected shelf wake, got $shelfEv")
            val changes = lan.shelfChanges(since = shelfCursor, waitSecs = 0)
            assertTrue(changes.categories.any { it.id == createdCat.id })
            val appliedShelf = changes.cursor

            // Send a file to this phone via PC local API -> /lan/v1/events wakes with hasOutbox.
            val outFile = File(dir, "from-pc.bin").apply { writeBytes(ByteArray(200_000) { (it * 17 % 251).toByte() }) }
            val expectedOutSha = Crypto.hex(java.security.MessageDigest.getInstance("SHA-256").digest(outFile.readBytes()))
            val sendJson = """{"device_id":"${member.id}","files":["${outFile.absolutePath.replace("\\", "\\\\")}"]}"""
            val (sendCode, sendReply) = apiCall("POST", "/api/send", sendJson)
            assertEquals(200, sendCode, "POST /api/send failed: $sendReply")

            val outboxEv = lan.events(afterOutbox = outboxGen, sinceShelf = appliedShelf, waitSecs = 5)
            assertTrue(outboxEv.hasOutbox, "expected outbox wake, got $outboxEv")
            val items = lan.outbox(0)
            val fileItem = items.single { it.kind == Outbox.FILE }
            assertEquals(expectedOutSha, fileItem.sha256)

            // Download first half, interrupt, resume with Range + If-Range, verify ETag & full SHA-256, then ack.
            val sink = ByteArrayOutputStream()
            var etag: String? = null
            var reads = 0
            assertFailsWith<UploadInterrupted> {
                lan.fetchOutbox(
                    id = fileItem.id,
                    offset = 0,
                    sink = { append -> if (!append) sink.reset(); sink },
                    shouldStop = { ++reads > 1 },
                    onEtag = { etag = it },
                )
            }
            assertEquals("\"$expectedOutSha\"", etag)
            val resumed = lan.fetchOutbox(
                id = fileItem.id,
                offset = sink.size().toLong(),
                sink = { append -> if (!append) sink.reset(); sink },
                ifRange = etag,
            )
            assertEquals(OutboxFetch.Done(outFile.length(), expectedOutSha), resumed)
            assertContentEquals(outFile.readBytes(), sink.toByteArray())
            assertTrue(lan.ackOutbox(fileItem.id))

            // 4. Remove this phone -> subsequent calls receive 401 removed (LanRevoked).
            val (unpairCode, unpairReply) = apiCall("POST", "/api/peers/${member.id}/remove", "{}")
            assertEquals(200, unpairCode, "remove failed: $unpairReply")
            assertFailsWith<LanRevoked> { lan.outbox(0) }
            assertFailsWith<LanRevoked> { lan.hello() }
        }
    }

    @Test
    fun ip_change_recovery_against_live_agent() {
        if (bin.isNullOrEmpty()) return
        dir = File.createTempFile("cwrec", "").also { it.delete(); it.mkdirs() }
        val cfg = File(dir, "config.json")
        val recvDir = File(dir, "received").apply { mkdirs() }

        fun runAgent(vararg args: String): ProcessBuilder = ProcessBuilder(bin, *args).apply {
            environment()["USERPROFILE"] = dir.absolutePath
            environment()["HOME"] = dir.absolutePath
            redirectErrorStream(true)
        }

        check(runAgent("--config", cfg.path, "init").start().waitFor() == 0)
        val rawCfg = cfg.readText().trimEnd()
        val escapedRecv = recvDir.absolutePath.replace("\\", "\\\\")
        cfg.writeText(rawCfg.removeSuffix("}") + """, "receive_dir": "$escapedRecv"}""")

        val lanPort = 49815
        val uiPort = 49816
        proc = runAgent(
            "--config", cfg.path, "run",
            "--bind", "127.0.0.1",
            "--port", lanPort.toString(),
            "--ui-port", uiPort.toString(),
            "--no-tray",
        ).start()

        val reader = proc!!.inputStream.bufferedReader()
        var fp: String? = null
        val deadline = System.currentTimeMillis() + 15_000L
        while (System.currentTimeMillis() < deadline && fp == null) {
            val line = reader.readLine() ?: break
            val m = Regex("listening on 127\\.0\\.0\\.1:$lanPort \\(certificate ([0-9a-f]{64})\\)").find(line)
            if (m != null) fp = m.groupValues[1]
        }
        val pin = checkNotNull(fp) { "agent did not report listening certificate on port $lanPort" }
        Thread { while (reader.readLine() != null) {} }.apply { isDaemon = true; start() }

        val pairing = openInvitationQr(uiPort)
        val (phoneKey, phoneSign) = generatePhoneKey()
        val pairReply = LanClient("127.0.0.1", lanPort, pin, "", deviceName = "Recovery Phone").use {
            it.pair(checkNotNull(pairing.pairToken), "Recovery Phone", key = phoneKey, members = emptyList())
        }
        closeInvitation(uiPort)
        val member = checkNotNull(pairReply.member)
        val sessionToken = LanClient("127.0.0.1", lanPort, pin, "", deviceName = "Recovery Phone").use {
            it.openGroupSession(pin, member, phoneSign).token
        }

        // Verify /lan/v1/hello returns valid private IPv4 addrs (if any) and passes pinned TLS + session auth.
        val hello = LanClient("127.0.0.1", lanPort, pin, sessionToken, deviceName = "Recovery Phone").use {
            checkNotNull(it.helloInfo())
        }
        for (addr in hello.addrs) {
            val parsed = checkNotNull(LanDiscovery.parseIpv4(addr)) { "invalid addr in /hello: $addr" }
            assertTrue(LanDiscovery.isPrivateLanIpv4(parsed), "non-private addr in /hello: $addr")
        }

        // Simulate DHCP IP change: scan candidates where only 192.168.77.88 routes to the live release agent.
        val routedSocket: () -> java.net.Socket = {
            object : java.net.Socket() {
                override fun connect(endpoint: java.net.SocketAddress, timeout: Int) {
                    val inet = endpoint as java.net.InetSocketAddress
                    if (inet.hostString != "192.168.77.88") throw java.io.IOException("no host at ${inet.hostString}")
                    super.connect(java.net.InetSocketAddress("127.0.0.1", lanPort), timeout)
                }
            }
        }
        val subnet = Ipv4Subnet(LanDiscovery.parseIpv4("192.168.77.40")!!, 24)
        val candidates = subnet.scanCandidates(
            preferredLastOctets = listOf(42),
            exclude = setOf(LanDiscovery.parseIpv4("192.168.77.42")!!),
        ).map(LanDiscovery::formatIpv4)

        val discovered = LanSubnetScanner.scanForVerifiedPc(
            hosts = candidates,
            port = lanPort,
            pinSha256Hex = pin,
            token = sessionToken,
            deviceName = "Recovery Phone",
            openSocket = routedSocket,
        )
        assertNotNull(discovered)
        assertEquals("192.168.77.88", discovered.host)
        assertEquals(member.id, discovered.hello.device_id)

        // Wrong pin must NOT match the live release agent.
        val wrongPin = LanSubnetScanner.scanForVerifiedPc(
            hosts = listOf("192.168.77.88"),
            port = lanPort,
            pinSha256Hex = "00".repeat(32),
            token = sessionToken,
            openSocket = routedSocket,
        )
        assertNull(wrongPin)
    }

    @Test
    fun quick_send_inline_text_links_and_legacy_shim_against_live_agent() {
        if (bin.isNullOrEmpty()) return
        dir = File.createTempFile("cwqtext", "").also { it.delete(); it.mkdirs() }
        val cfg = File(dir, "config.json")
        val recvDir = File(dir, "received").apply { mkdirs() }

        fun runAgent(vararg args: String): ProcessBuilder = ProcessBuilder(bin, *args).apply {
            environment()["USERPROFILE"] = dir.absolutePath
            environment()["HOME"] = dir.absolutePath
            redirectErrorStream(true)
        }

        check(runAgent("--config", cfg.path, "init").start().waitFor() == 0)
        val rawCfg = cfg.readText().trimEnd()
        val escapedRecv = recvDir.absolutePath.replace("\\", "\\\\")
        cfg.writeText(rawCfg.removeSuffix("}") + """, "receive_dir": "$escapedRecv"}""")

        val lanPort = 49915
        val uiPort = 49916
        proc = runAgent(
            "--config", cfg.path, "run",
            "--bind", "127.0.0.1",
            "--port", lanPort.toString(),
            "--ui-port", uiPort.toString(),
            "--no-tray",
        ).start()

        val reader = proc!!.inputStream.bufferedReader()
        var fp: String? = null
        val deadline = System.currentTimeMillis() + 15_000L
        while (System.currentTimeMillis() < deadline && fp == null) {
            val line = reader.readLine() ?: break
            val m = Regex("listening on 127\\.0\\.0\\.1:$lanPort \\(certificate ([0-9a-f]{64})\\)").find(line)
            if (m != null) fp = m.groupValues[1]
        }
        val pin = checkNotNull(fp) { "agent did not report listening certificate on port $lanPort" }
        Thread { while (reader.readLine() != null) {} }.apply { isDaemon = true; start() }

        fun apiGet(path: String): Pair<Int, String> {
            val conn = java.net.URL("http://127.0.0.1:$uiPort$path").openConnection() as java.net.HttpURLConnection
            conn.setRequestProperty("X-Slipstream-Token", File(dir, "api-token").readText())
            conn.connectTimeout = 5000
            conn.readTimeout = 10_000
            val code = conn.responseCode
            val stream = if (code in 200..299) conn.inputStream else (conn.errorStream ?: ByteArrayInputStream(ByteArray(0)))
            return code to stream.bufferedReader().use { it.readText() }
        }

        val pairing = openInvitationQr(uiPort)
        val (phoneKey, phoneSign) = generatePhoneKey()
        val pairReply = LanClient("127.0.0.1", lanPort, pin, "", deviceName = "Live Link Phone").use {
            it.pair(checkNotNull(pairing.pairToken), "Live Link Phone", key = phoneKey, members = emptyList())
        }
        closeInvitation(uiPort)
        val member = checkNotNull(pairReply.member)
        val session = GroupSession(System::currentTimeMillis) {
            LanClient("127.0.0.1", lanPort, pin, "", deviceName = "Live Link Phone").use {
                it.openGroupSession(pin, member, phoneSign)
            }
        }

        LanClient("127.0.0.1", lanPort, pin, "", deviceName = "Live Link Phone", computerId = pin, session = session).use { lan ->
            val hello = checkNotNull(lan.helloInfo())
            assertTrue(hello.quick_text, "shelf-enabled PC must advertise quick_text in /hello")

            // 1. Inline Quick Send link (Chrome title + URL) + idempotent replay.
            val rLink = lan.sendQuickText("link", "Rust Book\nhttps://doc.rust-lang.org/book/", "live-cid-link")
            assertTrue(rLink is LanQuickTextResult.Stored && !rLink.duplicate && rLink.kind == "link", "got $rLink")
            val rLinkDup = lan.sendQuickText("link", "Rust Book\nhttps://doc.rust-lang.org/book/", "live-cid-link")
            assertEquals(LanQuickTextResult.Stored((rLink as LanQuickTextResult.Stored).itemId, "link", duplicate = true), rLinkDup)

            // 2. Inline Quick Send plain text.
            val rText = lan.sendQuickText("text", "Pick up coffee beans", "live-cid-text")
            assertTrue(rText is LanQuickTextResult.Stored && !rText.duplicate && rText.kind == "text", "got $rText")

            // 3. Legacy older-phone shim: PUT "Shared link.txt" -> becomes Kind::Link with no .txt file on disk.
            val legacyBytes = "https://example.org/from-old-phone".toByteArray(Charsets.UTF_8)
            val legacySha = Crypto.hex(java.security.MessageDigest.getInstance("SHA-256").digest(legacyBytes))
            val rLegacy = lan.send(
                legacySha, legacyBytes.size.toLong(), 0, "Shared link.txt", 1_700_000_000,
                { ByteArrayInputStream(legacyBytes) }, delivery = "quick", clientId = "live-cid-legacy",
            )
            assertEquals(LanSend.Stored(duplicate = false), rLegacy)

            // 4. Verify PC's Shelf API lists all 3 items in quick_send with proper kinds and NO .txt files in Temp/.
            val (listCode, listBody) = apiGet("/api/shelf/items?tab=quick_send")
            assertEquals(200, listCode, listBody)
            assertTrue(listBody.contains("\"kind\":\"link\""), listBody)
            assertTrue(listBody.contains("https://doc.rust-lang.org/book/"), listBody)
            assertTrue(listBody.contains("https://example.org/from-old-phone"), listBody)
            assertTrue(listBody.contains("\"kind\":\"text\""), listBody)
            assertTrue(listBody.contains("Pick up coffee beans"), listBody)
            val tempDir = File(recvDir, "Temp")
            assertTrue(!tempDir.exists() || tempDir.listFiles().isNullOrEmpty(), "No .txt files should be left in Temp/")

            // 5. Category share ("Add to category") with Chrome-shaped link creates a link item.
            val cat = lan.createShelfCategory("live-cat-links", "Reading", "#0A84FF")
            val (catKind, catText) = ShelfSync.normalizeSharedText("Cloudwind Docs\nhttps://cloudwind.dev/docs")
            assertEquals(ShelfSync.KIND_LINK, catKind)
            val catItem = lan.addShelfTextItem("live-cat-item-1", cat.id, catKind, catText)
            assertEquals(ShelfSync.KIND_LINK, catItem.kind)
            assertEquals("https://cloudwind.dev/docs", catItem.url)
        }
    }
}

package dev.cloudwind.core

import java.io.File
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNotEquals
import kotlin.test.assertNull
import kotlin.test.assertTrue

class SlipstreamWakeTest {
    private val token = "fA1b2C3d4E5f6G7h8I9j0:APA91bUnitTestOnly_abcdefghijklmnop-qrstuv"
    private val ticket = "T".repeat(43)

    @Test
    fun validation_matches_the_relay_and_the_pc() {
        assertTrue(SlipstreamWake.isValidFcmToken(token))
        assertFalse(SlipstreamWake.isValidFcmToken("short"))
        assertFalse(SlipstreamWake.isValidFcmToken("$token x"))
        assertFalse(SlipstreamWake.isValidFcmToken("x".repeat(4097)))
        assertFalse(SlipstreamWake.isValidFcmToken(null))
        assertTrue(SlipstreamWake.isValidTicket(ticket))
        assertFalse(SlipstreamWake.isValidTicket("T".repeat(42)))
        assertFalse(SlipstreamWake.isValidTicket("T".repeat(42) + "="))
    }

    @Test
    fun only_wakes_for_this_pairing_are_accepted() {
        assertTrue(SlipstreamWake.isWakeFor(mapOf("t" to "wake", "p" to "dev-1"), "dev-1"))
        assertFalse(SlipstreamWake.isWakeFor(mapOf("t" to "wake", "p" to "dev-2"), "dev-1"))
        assertFalse(SlipstreamWake.isWakeFor(mapOf("t" to "check", "p" to "dev-1"), "dev-1"))
        assertFalse(SlipstreamWake.isWakeFor(mapOf("t" to "wake"), "dev-1"))
        assertFalse(SlipstreamWake.isWakeFor(mapOf("t" to "wake", "p" to "has space"), null))
        // Legacy shared-key pairing has no device id: any well-formed wake is for us.
        assertTrue(SlipstreamWake.isWakeFor(mapOf("t" to "wake", "p" to "legacy"), null))
    }

    @Test
    fun registration_key_changes_with_token_ticket_or_pairing() {
        val reg = LanPushRegistration(fcm_token = token, ticket = ticket)
        val k = SlipstreamWake.registrationKey("dev-1", reg)
        assertEquals(k, SlipstreamWake.registrationKey("dev-1", reg.copy()))
        assertNotEquals(k, SlipstreamWake.registrationKey("dev-2", reg))
        assertNotEquals(k, SlipstreamWake.registrationKey("dev-1", reg.copy(fcm_token = token + "x")))
        assertNotEquals(k, SlipstreamWake.registrationKey("dev-1", reg.copy(ticket = "U".repeat(43))))
        assertNotEquals(k, SlipstreamWake.registrationKey("dev-1", null))
        assertFalse(reg.toString().contains(token))
    }

    @Test
    fun relay_url_and_register_reply() {
        assertEquals("https://slipstream-wake.example.workers.dev", SlipstreamWake.normalizeRelayUrl(" https://slipstream-wake.example.workers.dev/ "))
        assertEquals("http://127.0.0.1:8787", SlipstreamWake.normalizeRelayUrl("http://127.0.0.1:8787"))
        assertNull(SlipstreamWake.normalizeRelayUrl("http://example.com"))
        assertNull(SlipstreamWake.normalizeRelayUrl(""))
        assertNull(SlipstreamWake.normalizeRelayUrl(null))
        assertEquals("""{"token":"$token"}""", SlipstreamWake.registerRequestBody(token))
        assertEquals(ticket, SlipstreamWake.parseTicket("""{"v":1,"ticket":"$ticket"}"""))
        assertNull(SlipstreamWake.parseTicket("""{"v":1,"ticket":"short"}"""))
        assertNull(SlipstreamWake.parseTicket("not json"))
    }
}

/** LanClient's push-wake calls against a fake pinned-TLS PC. */
class LanPushWakeTest {
    private var server: com.sun.net.httpserver.HttpsServer? = null
    private val lanToken = "tok-push"

    @AfterTest
    fun stop() {
        server?.stop(0)
        server = null
    }

    private data class Pc(val port: Int, val pin: String)

    private fun startPc(handler: (com.sun.net.httpserver.HttpExchange, String) -> Unit): Pc {
        val dir = File.createTempFile("cwpush", "").also { it.delete(); it.mkdirs() }
        val ks = File(dir, "k.p12")
        val keytool = File(
            System.getProperty("java.home"),
            "bin/keytool" + if (System.getProperty("os.name").startsWith("Windows")) ".exe" else "",
        )
        val p = ProcessBuilder(
            keytool.path, "-genkeypair", "-alias", "pc", "-keyalg", "EC", "-groupname", "secp256r1",
            "-dname", "CN=cloudwind-push-test", "-validity", "2", "-storetype", "PKCS12",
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
                handler(ex, ex.requestBody.readBytes().toString(Charsets.UTF_8))
            } finally {
                ex.close()
            }
        }
        s.start()
        server = s
        return Pc(s.address.port, pin)
    }

    private fun com.sun.net.httpserver.HttpExchange.reply(code: Int, body: String) {
        if (code == 204) {
            sendResponseHeaders(204, -1)
            return
        }
        val bytes = body.toByteArray(Charsets.UTF_8)
        responseHeaders.add("Content-Type", "application/json")
        sendResponseHeaders(code, bytes.size.toLong())
        responseBody.use { it.write(bytes) }
    }

    private val reg = LanPushRegistration(fcm_token = "fcm-token-0123456789-abcdef", ticket = "T".repeat(43))

    @Test
    fun pairing_carries_the_registration_and_reads_the_capability() {
        val bodies = mutableListOf<String>()
        val pc = startPc { ex, body ->
            bodies += body
            ex.reply(200, """{"v":1,"device_id":"dev-9","lan_token":"$lanToken","pc_name":"Desk","push_wake":1,"push_registered":true}""")
        }
        LanClient("127.0.0.1", pc.port, pc.pin, token = "").use { c ->
            val reply = c.pair("offer", "Phone", reg)
            assertEquals(1, reply.push_wake)
            assertTrue(reply.push_registered)
            val reply2 = c.pair("offer2", "Phone")
            assertEquals("dev-9", reply2.device_id)
        }
        assertTrue(bodies[0].contains(""""push":{"v":1,"fcm_token":"fcm-token-0123456789-abcdef","ticket":"${"T".repeat(43)}"}"""), bodies[0])
        assertTrue(bodies[0].contains(""""pair_token":"offer""""))
    }

    @Test
    fun older_pc_pair_reply_and_hello_default_to_no_push() {
        val pc = startPc { ex, _ ->
            if (ex.requestURI.path == "/lan/v1/pair") {
                ex.reply(200, """{"v":1,"device_id":"dev-1","lan_token":"$lanToken"}""")
            } else {
                ex.reply(200, """{"v":2,"service":"cloudwind","pc_name":"Old"}""")
            }
        }
        LanClient("127.0.0.1", pc.port, pc.pin, token = lanToken).use { c ->
            val reply = c.pair("offer", "Phone", reg)
            assertEquals(0, reply.push_wake)
            assertFalse(reply.push_registered)
            assertEquals(0, c.helloInfo()!!.push_wake)
        }
    }

    @Test
    fun set_and_clear_registration() {
        val seen = mutableListOf<Pair<String, String>>()
        var supported = true
        var revoked = false
        val pc = startPc { ex, body ->
            if (ex.requestHeaders.getFirst("Authorization") != "Bearer $lanToken") {
                ex.reply(401, """{"error":"unauthorized"}""")
                return@startPc
            }
            seen += ex.requestMethod to body
            when {
                revoked -> ex.reply(401, """{"error":"device_revoked"}""")
                !supported -> ex.reply(404, """{"error":"not_found"}""")
                ex.requestURI.path == "/lan/v1/hello" -> ex.reply(200, """{"v":2,"push_wake":1,"push_registered":false}""")
                else -> ex.reply(204, "")
            }
        }
        LanClient("127.0.0.1", pc.port, pc.pin, token = lanToken).use { c ->
            val hello = c.helloInfo()!!
            assertEquals(1, hello.push_wake)
            // The PC says it holds no registration for us: the phone re-sends it.
            assertEquals(false, hello.push_registered)
            assertTrue(c.setPushRegistration(reg))
            assertTrue(c.setPushRegistration(null))
            supported = false
            assertFalse(c.setPushRegistration(reg))
            revoked = true
            assertFailsWith<LanRevoked> { c.setPushRegistration(reg) }
        }
        assertEquals("PUT", seen[1].first)
        assertEquals("""{"v":1,"fcm_token":"fcm-token-0123456789-abcdef","ticket":"${"T".repeat(43)}"}""", seen[1].second)
        assertEquals("DELETE" to "", seen[2])
    }
}

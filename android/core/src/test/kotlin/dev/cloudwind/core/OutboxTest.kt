package dev.cloudwind.core

import com.sun.net.httpserver.HttpExchange
import com.sun.net.httpserver.HttpsConfigurator
import com.sun.net.httpserver.HttpsServer
import java.io.ByteArrayOutputStream
import java.io.File
import java.net.InetSocketAddress
import java.security.KeyStore
import java.security.MessageDigest
import java.util.concurrent.CopyOnWriteArrayList
import javax.net.ssl.KeyManagerFactory
import javax.net.ssl.SSLContext
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertNull
import kotlin.test.assertTrue

class OutboxParsingTest {
    private val a = "a".repeat(32)
    private val b = "b".repeat(32)

    @Test
    fun parses_all_three_kinds_oldest_first_and_ignores_unknown_fields() {
        val body = """{"v":1,"future":{"x":1},"items":[
            {"id":"$a","kind":"file","name":"photo.jpg","size":12345,"mime":"image/jpeg","text":null,"created":1700000000,"sha256":"zz"},
            {"id":"$b","kind":"text","name":null,"size":5,"mime":null,"text":"hello","created":1700000001},
            {"id":"${"c".repeat(32)}","kind":"link","text":"https://example.com/x","created":1700000002}
        ]}"""
        val items = Outbox.parse(body)
        assertEquals(listOf("file", "text", "link"), items.map { it.kind })
        assertEquals(OutboxItem(a, "file", "photo.jpg", 12345, "image/jpeg", null, 1700000000), items[0])
        assertEquals("hello", items[1].text)
        assertNull(items[2].name)
        assertEquals(0L, items[2].size)
    }

    @Test
    fun unknown_kinds_and_malformed_items_are_skipped_not_fatal() {
        val body = """{"v":2,"items":[
            {"id":"$a","kind":"contact","size":1},
            {"id":"not-hex","kind":"text","text":"x"},
            {"id":"$b","kind":"file","size":"big"},
            {"id":"${"d".repeat(32)}","kind":"text"},
            {"id":"${"e".repeat(32)}","kind":"file","size":-1},
            "junk",
            {"id":"${"f".repeat(32)}","kind":"text","text":"kept"}
        ]}"""
        assertEquals(listOf("kept"), Outbox.parse(body).map { it.text })
        assertEquals(emptyList(), Outbox.parse("""{"v":1}"""))
        assertFailsWith<Exception> { Outbox.parse("[1,2]") }
    }

    @Test
    fun range_request_and_reply_headers() {
        assertNull(Outbox.rangeHeader(0))
        assertEquals("bytes=4096-", Outbox.rangeHeader(4096))
        assertEquals(4096L, Outbox.contentRangeStart("bytes 4096-9999/10000"))
        assertEquals(10L, Outbox.contentRangeStart("Bytes 10-19/*"))
        assertNull(Outbox.contentRangeStart("bytes */10000"))
        assertNull(Outbox.contentRangeStart(null))
    }

    @Test
    fun wait_is_clamped_to_the_contract() {
        assertEquals(0, Outbox.clampWait(-3))
        assertEquals(25, Outbox.clampWait(60))
        assertEquals(10, Outbox.clampWait(10))
    }

    @Test
    fun parses_valid_sha256_and_content_range_total() {
        val validSha = "A".repeat(64)
        val body = """{"v":1,"items":[{"id":"$a","kind":"file","name":"a.bin","size":10,"sha256":"$validSha"}]}"""
        assertEquals(validSha.lowercase(), Outbox.parse(body).single().sha256)
        assertEquals(validSha.lowercase(), Outbox.normalizeSha256("\"$validSha\""))
        assertNull(Outbox.normalizeSha256("not-a-sha"))
        assertEquals(10000L, Outbox.contentRangeTotal("bytes 4096-9999/10000"))
        assertNull(Outbox.contentRangeTotal("bytes 10-19/*"))

        assertEquals("\"${validSha.lowercase()}\"", Outbox.formatIfRangeEtag(validSha))
        assertEquals("\"${validSha.lowercase()}\"", Outbox.formatIfRangeEtag("\"$validSha\""))
        assertEquals("\"v2\"", Outbox.formatIfRangeEtag("v2"))
        assertNull(Outbox.formatIfRangeEtag("W/\"weak\""))
        assertNull(Outbox.formatIfRangeEtag("   "))

        assertTrue(Outbox.etagsMatch(validSha, "\"${validSha.lowercase()}\""))
        assertTrue(Outbox.etagsMatch(null, "\"anything\""))
        assertTrue(Outbox.etagsMatch("\"$validSha\"", null))
        assertTrue(!Outbox.etagsMatch(validSha, "\"${"b".repeat(64)}\""))
    }
}

/**
 * Drives [LanClient]'s outbox calls against a small fake PC: a real TLS server with a throwaway certificate
 * (made with the JDK's keytool), pinned exactly like the real agent.
 */
class OutboxClientTest {
    private var server: HttpsServer? = null
    private val token = "t0k"
    private val requests = CopyOnWriteArrayList<String>()

    @AfterTest fun stop() { server?.stop(0) }

    private data class Pc(val port: Int, val pin: String)

    private fun startPc(handler: (HttpExchange) -> Unit): Pc {
        val dir = File.createTempFile("cwob", "").also { it.delete(); it.mkdirs() }
        val ks = File(dir, "k.p12")
        val keytool = File(System.getProperty("java.home"), "bin/keytool" + if (System.getProperty("os.name").startsWith("Windows")) ".exe" else "")
        val p = ProcessBuilder(
            keytool.path, "-genkeypair", "-alias", "pc", "-keyalg", "EC", "-groupname", "secp256r1", "-dname", "CN=cloudwind-test",
            "-validity", "2", "-storetype", "PKCS12", "-keystore", ks.path, "-storepass", "changeit", "-keypass", "changeit",
        ).redirectErrorStream(true).start()
        val out = p.inputStream.bufferedReader().readText()
        check(p.waitFor() == 0) { "keytool failed: $out" }
        val store = KeyStore.getInstance("PKCS12").apply { ks.inputStream().use { load(it, "changeit".toCharArray()) } }
        val pin = Crypto.hex(MessageDigest.getInstance("SHA-256").digest(store.getCertificate("pc").encoded))
        val kmf = KeyManagerFactory.getInstance(KeyManagerFactory.getDefaultAlgorithm()).apply { init(store, "changeit".toCharArray()) }
        val ctx = SSLContext.getInstance("TLS").apply { init(kmf.keyManagers, null, null) }
        val s = HttpsServer.create(InetSocketAddress("127.0.0.1", 0), 0)
        s.httpsConfigurator = HttpsConfigurator(ctx)
        s.createContext("/") { ex ->
            try {
                requests += "${ex.requestMethod} ${ex.requestURI} range=${ex.requestHeaders.getFirst("range")} if-range=${ex.requestHeaders.getFirst("if-range")}"
                if (ex.requestHeaders.getFirst("authorization") != "Bearer $token") { ex.sendResponseHeaders(401, -1); return@createContext }
                handler(ex)
            } finally { ex.close() }
        }
        s.start()
        server = s
        return Pc(s.address.port, pin)
    }

    private fun HttpExchange.reply(code: Int, body: ByteArray = ByteArray(0), headers: Map<String, String> = emptyMap()) {
        headers.forEach { (k, v) -> responseHeaders.add(k, v) }
        sendResponseHeaders(code, if (body.isEmpty()) -1 else body.size.toLong())
        if (body.isNotEmpty()) responseBody.use { it.write(body) }
    }

    @Test
    fun list_resume_download_and_ack() {
        val id = "0123456789abcdef0123456789abcdef"
        val data = ByteArray(700_000) { (it * 13 % 251).toByte() }
        val acked = mutableListOf<String>()
        val pc = startPc { ex ->
            val path = ex.requestURI.path
            when {
                path == "/lan/v1/outbox" -> ex.reply(200, """{"v":1,"items":[{"id":"$id","kind":"file","name":"a.bin","size":${data.size},"created":1}]}""".toByteArray())
                path == "/lan/v1/outbox/$id" && ex.requestMethod == "GET" -> {
                    val r = ex.requestHeaders.getFirst("range")
                    if (r == null) ex.reply(200, data)
                    else {
                        val start = r.removePrefix("bytes=").removeSuffix("-").toInt()
                        ex.reply(206, data.copyOfRange(start, data.size), mapOf("content-range" to "bytes $start-${data.size - 1}/${data.size}"))
                    }
                }
                path == "/lan/v1/outbox/$id/ack" && ex.requestMethod == "POST" -> { acked += id; ex.reply(204) }
                else -> ex.reply(404)
            }
        }
        val lan = LanClient("127.0.0.1", pc.port, pc.pin, token)

        val items = lan.outbox(99)
        assertEquals(listOf(id), items.map { it.id })
        assertTrue(requests.last().contains("wait=25"), "wait is clamped before it goes on the wire")

        // First attempt stops partway: what was written stays as a resumable partial.
        val sink = ByteArrayOutputStream()
        var reads = 0
        assertFailsWith<UploadInterrupted> {
            lan.fetchOutbox(id, 0, { append -> if (!append) sink.reset(); sink }, shouldStop = { ++reads > 1 })
        }
        val have = sink.size().toLong()
        assertTrue(have in 1 until data.size, "kept a partial of $have bytes")

        // Resume with Range from where we stopped; the PC answers 206 and we append.
        var appended: Boolean? = null
        val done = lan.fetchOutbox(id, have, { append -> appended = append; if (!append) sink.reset(); sink })
        assertEquals(true, appended)
        assertTrue(requests.last().contains("range=bytes=$have-"))
        assertEquals(OutboxFetch.Done(data.size.toLong()), done)
        assertContentEquals(data, sink.toByteArray())

        assertTrue(lan.ackOutbox(id))
        assertTrue(lan.ackOutbox(id), "ack is idempotent")
        assertEquals(listOf(id, id), acked)
    }

    @Test
    fun pc_that_ignores_range_restarts_from_zero_and_gone_items_are_reported() {
        val id = "f".repeat(32)
        val gone = "e".repeat(32)
        val data = ByteArray(1000) { it.toByte() }
        val pc = startPc { ex ->
            when (ex.requestURI.path) {
                "/lan/v1/outbox/$id" -> ex.reply(200, data) // ignores Range
                "/lan/v1/outbox/$gone/ack" -> ex.reply(404)
                else -> ex.reply(404)
            }
        }
        val lan = LanClient("127.0.0.1", pc.port, pc.pin, token)
        val sink = ByteArrayOutputStream().apply { write(ByteArray(300) { 9 }) }
        val r = lan.fetchOutbox(id, 300, { append -> if (!append) sink.reset(); sink })
        assertEquals(OutboxFetch.Done(1000), r)
        assertContentEquals(data, sink.toByteArray())
        assertEquals(OutboxFetch.Gone, lan.fetchOutbox(gone, 0, { ByteArrayOutputStream() }))
        assertTrue(lan.ackOutbox(gone), "acking something already gone counts as done")
    }

    @Test
    fun older_pc_wrong_token_and_wrong_certificate() {
        val pc = startPc { ex -> ex.reply(404) }
        assertFailsWith<OutboxUnsupported> { LanClient("127.0.0.1", pc.port, pc.pin, token).outbox(0) }
        assertFailsWith<LanUnavailable> { LanClient("127.0.0.1", pc.port, pc.pin, "nope").outbox(0) }
        assertFailsWith<LanUnavailable> { LanClient("127.0.0.1", pc.port, "00".repeat(32), token).outbox(0) }
    }

    @Test
    fun resume_sends_if_range_and_restarts_when_etag_changes_on_206_or_200() {
        val id = "0123456789abcdef0123456789abcdef"
        val v1 = ByteArray(600_000) { (it * 5 % 251).toByte() }
        val v2 = ByteArray(600_000) { (it * 11 % 251).toByte() }
        val sha1 = Crypto.hex(MessageDigest.getInstance("SHA-256").digest(v1))
        val sha2 = Crypto.hex(MessageDigest.getInstance("SHA-256").digest(v2))
        var current = v1
        var currentSha = sha1
        var honorIfRange = false

        val pc = startPc { ex ->
            if (ex.requestURI.path != "/lan/v1/outbox/$id") {
                ex.reply(404)
                return@startPc
            }
            val range = ex.requestHeaders.getFirst("range")
            val ifRange = ex.requestHeaders.getFirst("if-range")
            val headers = mapOf("ETag" to "\"$currentSha\"", "Accept-Ranges" to "bytes")
            if (range == null || (honorIfRange && ifRange != null && ifRange != "\"$currentSha\"")) {
                ex.reply(200, current, headers)
            } else {
                val start = range.removePrefix("bytes=").removeSuffix("-").toInt()
                ex.reply(
                    206,
                    current.copyOfRange(start, current.size),
                    headers + ("Content-Range" to "bytes $start-${current.size - 1}/${current.size}"),
                )
            }
        }

        val lan = LanClient("127.0.0.1", pc.port, pc.pin, token)
        val sink = ByteArrayOutputStream()
        var savedEtag: String? = null
        var reads = 0
        assertFailsWith<UploadInterrupted> {
            lan.fetchOutbox(
                id = id,
                offset = 0,
                sink = { append -> if (!append) sink.reset(); sink },
                shouldStop = { ++reads > 1 },
                onEtag = { savedEtag = it },
            )
        }
        val have = sink.size().toLong()
        assertTrue(have in 1 until v1.size)
        assertEquals("\"$sha1\"", savedEtag)

        // File mutates on PC while server ignores If-Range and replies 206 with new ETag -> client rejects 206!
        current = v2
        currentSha = sha2
        val rejected = lan.fetchOutbox(
            id = id,
            offset = have,
            sink = { append -> if (!append) sink.reset(); sink },
            ifRange = savedEtag,
        )
        assertEquals(OutboxFetch.RangeRejected, rejected)
        assertTrue(requests.last().contains("if-range=\"$sha1\""), "resume must send If-Range")

        // Restart cleanly from byte 0 -> downloads intact v2 and reports sha2!
        val clean = lan.fetchOutbox(
            id = id,
            offset = 0,
            sink = { append -> if (!append) sink.reset(); sink },
            onEtag = { savedEtag = it },
        )
        assertEquals(OutboxFetch.Done(v2.size.toLong(), sha2), clean)
        assertEquals("\"$sha2\"", savedEtag)
        assertContentEquals(v2, sink.toByteArray())

        // When a server DOES honor If-Range, stale ETag yields 200 and truncates automatically.
        honorIfRange = true
        sink.reset()
        sink.write(v1.copyOfRange(0, 1000))
        val restarted = lan.fetchOutbox(
            id = id,
            offset = 1000,
            sink = { append -> if (!append) sink.reset(); sink },
            ifRange = "\"$sha1\"",
        )
        assertEquals(OutboxFetch.Done(v2.size.toLong(), sha2), restarted)
        assertContentEquals(v2, sink.toByteArray())
    }

    @Test
    fun events_uses_unified_endpoint_with_independent_cursors_and_handles_409_and_401() {
        var mode = "snapshot"
        val seenUris = CopyOnWriteArrayList<String>()
        val pc = startPc { ex ->
            seenUris += ex.requestURI.toString()
            when (mode) {
                "snapshot" -> ex.reply(
                    200,
                    """{"v":1,"generation":"100","kind":"none","kinds":[],"outbox_generation":"100","shelf_cursor":"ep1.12"}""".toByteArray(),
                )
                "both" -> ex.reply(
                    200,
                    """{"v":1,"generation":"102","kind":"both","kinds":["outbox","shelf"],"outbox_generation":"101","shelf_cursor":"ep1.13"}""".toByteArray(),
                )
                "busy" -> ex.reply(409, """{"error":"event_listener_busy"}""".toByteArray())
                "revoked" -> ex.reply(401, """{"error":"device_revoked"}""".toByteArray())
                "unavailable" -> ex.reply(404, """{"error":"outbox_unavailable"}""".toByteArray())
                else -> ex.reply(404, """{"error":"not_found"}""".toByteArray())
            }
        }

        LanClient("127.0.0.1", pc.port, pc.pin, token).use { lan ->
            val snap = lan.events(waitSecs = 45)
            assertEquals("100", snap.outbox_generation)
            assertEquals("ep1.12", snap.shelf_cursor)
            assertTrue(!snap.isLegacy && !snap.hasOutbox && !snap.hasShelf)
            assertEquals("/lan/v1/events?wait=45", seenUris.last())

            mode = "both"
            val ev = lan.events(afterOutbox = "100", sinceShelf = "ep1.12", waitSecs = 45)
            assertTrue(ev.hasOutbox && ev.hasShelf)
            assertEquals("101", ev.outbox_generation)
            assertEquals("ep1.13", ev.shelf_cursor)
            assertEquals("/lan/v1/events?after_outbox=100&since_shelf=ep1.12&wait=45", seenUris.last())

            mode = "busy"
            assertFailsWith<LanEventListenerBusy> { lan.events(afterOutbox = "101", sinceShelf = "ep1.13") }

            mode = "revoked"
            assertFailsWith<LanRevoked> { lan.events(afterOutbox = "101", sinceShelf = "ep1.13") }

            // 404 outbox_unavailable on /events throws OutboxUnsupported without falling back to /outbox/events.
            mode = "unavailable"
            val beforeUnavailable = seenUris.size
            assertFailsWith<OutboxUnsupported> { lan.events() }
            assertEquals(beforeUnavailable + 1, seenUris.size)
            assertTrue(seenUris.last().startsWith("/lan/v1/events"))
        }
    }

    @Test
    fun events_falls_back_to_legacy_outbox_events_on_older_pc_and_caches_fallback() {
        val seenPaths = CopyOnWriteArrayList<String>()
        var gen = 7
        val pc = startPc { ex ->
            seenPaths += ex.requestURI.toString()
            when (ex.requestURI.path) {
                "/lan/v1/events" -> ex.reply(404, """{"error":"not_found"}""".toByteArray())
                "/lan/v1/outbox/events" -> ex.reply(200, """{"v":1,"generation":"$gen"}""".toByteArray())
                else -> ex.reply(404)
            }
        }
        LanClient("127.0.0.1", pc.port, pc.pin, token).use { lan ->
            val first = lan.events()
            assertTrue(first.isLegacy)
            assertEquals("7", first.generation)
            assertEquals(listOf("/lan/v1/events?wait=45", "/lan/v1/outbox/events?wait=45"), seenPaths.toList())

            gen = 8
            val second = lan.events(after = "7")
            assertTrue(second.isLegacy)
            assertEquals("8", second.generation)
            // Cached fallback: second call goes directly to /lan/v1/outbox/events without probing /lan/v1/events again.
            assertEquals(
                listOf("/lan/v1/events?wait=45", "/lan/v1/outbox/events?wait=45", "/lan/v1/outbox/events?wait=45&after=7"),
                seenPaths.toList(),
            )
        }
    }
}

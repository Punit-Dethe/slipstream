package dev.cloudwind.core

import com.sun.net.httpserver.HttpExchange
import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.File
import java.util.Base64
import java.util.concurrent.Executors
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive

/** Sessions, joining and files against a computer reduced to its HTTP answers. */
class GroupLinkTest {
    private var server: com.sun.net.httpserver.HttpsServer? = null
    private val executor = Executors.newCachedThreadPool()
    @AfterTest fun stop() { server?.stop(0); executor.shutdownNow() }

    private val keys = java.security.KeyPairGenerator.getInstance("EC").apply { initialize(java.security.spec.ECGenParameterSpec("secp256r1")) }.generateKeyPair()
    private val key = Base64.getEncoder().encodeToString(keys.public.encoded)
    private val own = GroupIdentity.id(keys.public.encoded).let { id -> DeviceMember(id, "phone", "android", key, Field("Phone", at(1)), added = MemberProof("a".repeat(64), at(1), "")) }
    private fun sign(text: String) = java.security.Signature.getInstance("SHA256withECDSA").run {
        initSign(keys.private); update(text.toByteArray()); Base64.getEncoder().encodeToString(sign())
    }

    /** What the computer checks and knows. */
    private inner class Pc(var answer: Pc.(HttpExchange, ByteArray) -> Pair<Int, String>) {
        lateinit var pin: String
        var port = 0
        var sessions = 0
        val valid = HashSet<String>()
        var refuseWith: String? = null

        fun client(session: GroupSession?, token: String = "old") = LanClient("127.0.0.1", port, pin, token, session = session)
        fun session() = GroupSession({ System.nanoTime() / 1_000_000 }) { LanClient("127.0.0.1", port, pin, "").openGroupSession(pin, own, ::sign) }

        fun handle(ex: HttpExchange) {
            val body = ex.requestBody.readBytes()
            val json = runCatching { groupJson.parseToJsonElement(String(body)).jsonObject }.getOrNull()
            val bearer = ex.requestHeaders.getFirst("Authorization")?.removePrefix("Bearer ")
            val (code, text) = when (ex.requestURI.path) {
                "/lan/v1/mesh/challenge" -> 200 to """{"nonce":"$NONCE"}"""
                "/lan/v1/mesh/session" -> {
                    val sig = json!!.getValue("sig").jsonPrimitive.content
                    val input = GroupIdentity.sessionInput(pin, own.id, NONCE)
                    when {
                        refuseWith != null -> 401 to """{"error":"$refuseWith"}"""
                        bearer != null || !GroupIdentity.verify(own, input, sig) -> 401 to """{"error":"bad_signature"}"""
                        else -> 200 to """{"token":"s${++sessions}","expires_in":86400,"members":"d"}""".also { valid += "s$sessions" }
                    }
                }
                else -> if (bearer == "old" || bearer in valid) answer(ex, body) else 401 to """{"error":"${refuseWith ?: "session_expired"}"}"""
            }
            if (code < 0) return
            val bytes = text.toByteArray()
            ex.sendResponseHeaders(code, if (bytes.isEmpty()) -1 else bytes.size.toLong())
            if (bytes.isNotEmpty()) ex.responseBody.write(bytes)
            ex.close()
        }
    }

    private fun start(answer: Pc.(HttpExchange, ByteArray) -> Pair<Int, String>): Pc {
        val dir = File.createTempFile("group", "").also { it.delete(); it.mkdirs(); it.deleteOnExit() }
        val store = File(dir, "k.p12")
        val keytool = File(System.getProperty("java.home"), "bin/keytool" + if (File.separatorChar == '\\') ".exe" else "")
        val made = ProcessBuilder(keytool.path, "-genkeypair", "-alias", "pc", "-keyalg", "EC", "-groupname", "secp256r1",
            "-dname", "CN=test", "-validity", "2", "-storetype", "PKCS12", "-keystore", store.path, "-storepass", "changeit").redirectErrorStream(true).start()
        made.inputStream.readBytes()
        check(made.waitFor() == 0)
        val ks = java.security.KeyStore.getInstance("PKCS12").apply { store.inputStream().use { load(it, "changeit".toCharArray()) } }
        store.delete(); dir.delete()
        val kmf = javax.net.ssl.KeyManagerFactory.getInstance("SunX509").apply { init(ks, "changeit".toCharArray()) }
        val tls = javax.net.ssl.SSLContext.getInstance("TLS").apply { init(kmf.keyManagers, null, null) }
        val pc = Pc(answer)
        server = com.sun.net.httpserver.HttpsServer.create(java.net.InetSocketAddress("127.0.0.1", 0), 0).apply {
            httpsConfigurator = com.sun.net.httpserver.HttpsConfigurator(tls)
            executor = this@GroupLinkTest.executor
            createContext("/") { ex -> try { pc.handle(ex) } finally { ex.close() } }
            start()
        }
        pc.port = server!!.address.port
        pc.pin = sha256Hex(ks.getCertificate("pc").encoded)
        return pc
    }

    @Test fun anExpiredSessionIsRenewedOnceWithoutTheCallerNoticing() {
        val pc = start { _, _ -> 200 to """{"v":1,"cursor":"x.1"}""" }
        val session = pc.session()
        val remote = LanLibraryRemote(pc.client(session), pc.pin) { error("unused") }
        assertEquals("x.1", remote.pull(null).cursor)
        assertEquals("d", session.members)
        remote.pull("x.1")
        assertEquals(1, pc.sessions)
        pc.valid.clear()   // the computer was restarted
        assertEquals("x.1", remote.pull("x.1").cursor)
        assertEquals(2, pc.sessions)
        // The same holds for every other request.
        pc.valid.clear()
        assertNotNull(pc.client(session).helloInfo())
        assertEquals(3, pc.sessions)
    }

    @Test fun aComputerThatNeverAcceptsTheSessionIsNotAskedForever() {
        val pc = start { _, _ -> 200 to "{}" }
        val session = pc.session()
        val remote = LanLibraryRemote(pc.client(session), pc.pin) { error("unused") }
        session.token()
        pc.valid.clear()
        pc.refuseWith = "session_expired"
        assertFailsWith<LanUnauthorized> { remote.pull(null) }
    }

    @Test fun theSessionIsRenewedBeforeItEnds() {
        var time = 0L
        var opened = 0
        val session = GroupSession({ time }) { GroupSessionReply("t${++opened}", 600) }
        assertEquals("t1", session.token())
        time = 530_000
        assertEquals("t1", session.token())
        time = 541_000
        assertEquals("t2", session.token())
        session.expire("t1")   // a late refusal of the earlier one
        assertEquals("t2", session.token())
        session.expire("t2")
        assertEquals("t3", session.token())
    }

    @Test fun removalIsToldApartFromEverythingElse() {
        val pc = start { _, _ -> 200 to "{}" }
        pc.refuseWith = "removed"
        assertTrue(assertFailsWith<LanRevoked> { pc.client(pc.session()).exchangeMembers(listOf(own)) }.removed)
        // That is about a token of the older protocol and never ends a membership.
        pc.refuseWith = "device_revoked"
        assertFailsWith<LanUnauthorized> { pc.client(pc.session()).exchangeMembers(listOf(own)) }
        pc.refuseWith = "unknown_device"
        assertEquals("unknown_device", assertFailsWith<LanUnauthorized> { pc.client(pc.session()).exchangeMembers(listOf(own)) }.errorCode)
        pc.refuseWith = "bad_signature"
        assertFailsWith<LanUnauthorized> { pc.client(pc.session()).exchangeMembers(listOf(own)) }
    }

    @Test fun upgradingAnOlderPairing() {
        var known = true
        val pc = start { ex, _ ->
            if (ex.requestURI.path == "/lan/v1/mesh/upgrade" && known)
                200 to """{"v":1,"member":${groupJson.encodeToString(DeviceMember.serializer(), own)},"members":[]}"""
            else 404 to """{"error":"not_found"}"""
        }
        assertEquals(own.id, pc.client(null).upgradeGroup(key, "Phone")?.member?.id)
        known = false
        assertNull(pc.client(null).upgradeGroup(key, "Phone"))
    }

    @Test fun collectionsThatAreOffAreNoRemoval() {
        val pc = start { _, _ -> 403 to """{"error":"collections_disabled"}""" }
        val remote = LanLibraryRemote(pc.client(pc.session()), pc.pin) { error("unused") }
        assertFailsWith<CollectionsOff> { remote.pull(null) }
        assertFailsWith<CollectionsOff> { remote.push(LibraryPage(cursor = "phone.1")) }
    }

    @Test fun anUploadContinuesWhereTheComputerStopped() {
        val data = ByteArray(300_000) { (it * 7).toByte() }
        val hash = sha256Hex(data)
        val stored = ByteArrayOutputStream()
        var calls = 0
        val pc = start { ex, body ->
            val query = ex.requestURI.query.split('&').associate { it.substringBefore('=') to it.substringAfter('=') }
            assertEquals("item-1", query["item"])
            when (ex.requestMethod) {
                "PUT" -> {
                    val offset = query.getValue("offset").toInt()
                    calls++
                    if (offset != stored.size()) 409 to """{"have":${stored.size()}}"""
                    else if (calls == 1) { stored.write(body, 0, 100_000); 202 to """{"have":100000}""" }
                    else { stored.write(body); 201 to "{}" }
                }
                else -> {
                    val from = ex.requestHeaders.getFirst("Range").removePrefix("bytes=").removeSuffix("-").toInt()
                    if (from >= stored.size()) 404 to "" else {
                        ex.responseHeaders.add("Content-Range", "bytes $from-${stored.size() - 1}/${stored.size()}")
                        ex.responseHeaders.add("ETag", "\"$hash\"")
                        val part = stored.toByteArray().copyOfRange(from, stored.size())
                        ex.sendResponseHeaders(206, part.size.toLong())
                        ex.responseBody.write(part)
                        -1 to ""
                    }
                }
            }
        }
        val remote = LanLibraryRemote(pc.client(pc.session()), pc.pin) { ByteArrayInputStream(data) }
        val original = LocalOriginal("item-1", hash, "p", data.size.toLong())
        assertEquals(false, remote.has(original))
        assertTrue(remote.upload(original) { false })
        assertContentEquals(data, stored.toByteArray())
        assertTrue(remote.has(original))

        val out = ByteArrayOutputStream().apply { write(data, 0, 120_000) }
        val fetched = pc.client(pc.session()).fetchLibraryBlob("item-1", hash, 120_000, { append -> assertTrue(append); out })
        assertTrue(fetched is ShelfFileFetch.Done)
        assertContentEquals(data, out.toByteArray())
    }

    private companion object { val NONCE: String = Base64.getUrlEncoder().withoutPadding().encodeToString(ByteArray(32) { it.toByte() }) }
}

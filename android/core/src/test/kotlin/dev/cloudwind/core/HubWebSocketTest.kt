package dev.cloudwind.core

import java.io.DataInputStream
import java.io.DataOutputStream
import java.io.IOException
import java.io.File
import java.net.ServerSocket
import java.net.Socket
import java.security.MessageDigest
import java.security.KeyStore
import javax.net.ssl.KeyManagerFactory
import javax.net.ssl.SSLContext
import javax.net.ssl.SSLException
import javax.net.ssl.TrustManagerFactory
import java.util.concurrent.FutureTask
import java.util.concurrent.TimeUnit
import kotlin.concurrent.thread
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertNotEquals
import kotlin.test.assertTrue

class HubWebSocketTest {
    @Test fun upgradeMaskingFragmentationPingPongAndClose() {
        local({ socket ->
            val input = socket.upgrade()
            val out = DataOutputStream(socket.getOutputStream())
            val (_, first) = input.clientFrame(1)
            val (_, second) = input.clientFrame(1)
            assertContentEquals("hi".toByteArray(), first)
            assertContentEquals(first, second)
            val utf8 = "hello 👋".toByteArray()
            out.frame(0x01, utf8.copyOf(8))
            out.frame(0x89, byteArrayOf(5))
            out.frame(0x80, utf8.copyOfRange(8, utf8.size))
            out.frame(0x82, byteArrayOf(0, 1))
            input.clientFrame(10).let { assertContentEquals(byteArrayOf(5), it.second) }
            input.clientFrame(9).let { out.frame(0x8a, it.second) }
            out.frame(0x81, "next".toByteArray())
            val close = byteArrayOf(0x0f, 0xa1.toByte()) // 4001
            out.frame(0x88, close)
            input.clientFrame(8).let { assertContentEquals(close, it.second) }
        }) { client ->
            client.open()
            client.send("hi")
            client.send("hi")
            assertEquals("hello 👋", client.receive())
            val ping = byteArrayOf(0, 2, 3)
            client.ping(ping)
            assertEquals("next", client.receive())
            assertTrue(client.gotPong(ping))
            assertEquals(4001, assertFailsWith<HubClosed> { client.receive() }.code)
        }
    }

    @Test fun rejectsAFalseUpgradeAndMaskedOrOversizedFrames() {
        local({ socket -> socket.upgrade(valid = false) }) { assertFailsWith<IOException> { it.open() } }
        local({ socket ->
            socket.upgrade()
            socket.getOutputStream().write(byteArrayOf(0x81.toByte(), 0x80.toByte()))
        }) { it.open(); assertFailsWith<IOException> { it.receive() } }
        local({ socket ->
            val input = socket.upgrade()
            val out = DataOutputStream(socket.getOutputStream())
            out.writeByte(0x81)
            out.writeByte(127)
            out.writeLong(HubWire.FRAME_LIMIT + 1L)
            out.flush()
            assertContentEquals(byteArrayOf(3, 0xf1.toByte()), input.clientFrame(8).second)
        }) { it.open(); assertFailsWith<IOException> { it.receive() } }
    }

    @Test fun tlsChecksTheCertificateAndTheHostname() {
        val file = File.createTempFile("hub-tls", ".p12").also { it.delete() }
        val password = "testing".toCharArray()
        val keytool = File(System.getProperty("java.home"), "bin/keytool").path
        try {
            val command = ProcessBuilder(keytool, "-genkeypair", "-keyalg", "EC", "-groupname", "secp256r1",
                "-alias", "hub", "-dname", "CN=localhost", "-ext", "SAN=dns:localhost", "-keystore", file.path,
                "-storetype", "PKCS12", "-storepass", String(password), "-validity", "2").redirectErrorStream(true).start()
            val output = command.inputStream.bufferedReader().readText()
            assertEquals(0, command.waitFor(), output)
            val store = KeyStore.getInstance("PKCS12").apply { file.inputStream().use { load(it, password) } }
            val identity = KeyManagerFactory.getInstance(KeyManagerFactory.getDefaultAlgorithm()).apply { init(store, password) }
            val trust = TrustManagerFactory.getInstance(TrustManagerFactory.getDefaultAlgorithm()).apply { init(store) }
            val serverTls = SSLContext.getInstance("TLS").apply { init(identity.keyManagers, null, null) }
            val clientTls = SSLContext.getInstance("TLS").apply { init(null, trust.trustManagers, null) }
            fun connect(host: String, trusted: Boolean, succeeds: Boolean) {
                serverTls.serverSocketFactory.createServerSocket(0).use { listener ->
                    listener.soTimeout = 3000
                    val work = FutureTask {
                        listener.accept().use { socket ->
                            socket.soTimeout = 3000
                            if (succeeds) socket.upgrade() else assertFailsWith<IOException> { socket.upgrade() }
                        }
                    }
                    thread(isDaemon = true) { work.run() }
                    val url = HubWire.endpoint("https://$host:${listener.localPort}")!!
                    val address = "a".repeat(32)
                    val client = if (trusted) HubWebSocket(url, "fixture-secret", address) { clientTls.socketFactory }
                        else HubWebSocket(url, "fixture-secret", address)
                    client.use {
                        if (succeeds) it.open() else assertFailsWith<SSLException> { it.open() }
                    }
                    work.get(5, TimeUnit.SECONDS)
                }
            }
            connect("localhost", trusted = true, succeeds = true)
            connect("127.0.0.1", trusted = true, succeeds = false)
            connect("localhost", trusted = false, succeeds = false)
        } finally {
            file.delete()
        }
    }

    private fun local(server: (Socket) -> Unit, client: (HubSocket) -> Unit) {
        ServerSocket(0).use { listener ->
            listener.soTimeout = 3000
            val work = FutureTask {
                listener.accept().use { socket -> socket.soTimeout = 3000; server(socket) }
            }
            thread(isDaemon = true) { work.run() }
            val url = HubWire.endpoint("ws://localhost:${listener.localPort}", allowLocal = true)!!
            HubWebSocket(url, "fixture-secret", "a".repeat(32)).use(client)
            work.get(5, TimeUnit.SECONDS)
        }
    }

    @Suppress("DEPRECATION")
    private fun Socket.upgrade(valid: Boolean = true): DataInputStream {
        val input = DataInputStream(getInputStream().buffered())
        assertEquals("GET /v1/connect HTTP/1.1", input.readLine())
        val headers = generateSequence(input::readLine).takeWhile { it.isNotEmpty() }
            .associate { it.substringBefore(':') to it.substringAfter(": ") }
        assertEquals("Bearer fixture-secret", headers["Authorization"])
        assertEquals("a".repeat(32), headers["X-Slipstream-Address"])
        val key = headers.getValue("Sec-WebSocket-Key")
        val accept = GroupIdentity.encode(MessageDigest.getInstance("SHA-1")
            .digest((key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").toByteArray()))
        assertNotEquals(key, accept)
        getOutputStream().write(("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: keep-alive, Upgrade\r\n" +
            "Sec-WebSocket-Accept: ${if (valid) accept else "other"}\r\n\r\n").toByteArray())
        return input
    }

    private fun DataOutputStream.frame(op: Int, data: ByteArray) {
        writeByte(op)
        writeByte(data.size)
        write(data)
        flush()
    }

    private fun DataInputStream.clientFrame(op: Int): Pair<ByteArray, ByteArray> {
        assertEquals(0x80 or op, readUnsignedByte())
        val size = readUnsignedByte()
        assertTrue(size and 128 != 0)
        val mask = ByteArray(4).also(::readFully)
        val data = ByteArray(size and 127).also(::readFully)
        return mask to ByteArray(data.size) { (data[it].toInt() xor mask[it % 4].toInt()).toByte() }
    }
}

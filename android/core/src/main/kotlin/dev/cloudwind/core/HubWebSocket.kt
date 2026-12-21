package dev.cloudwind.core

import java.io.BufferedInputStream
import java.io.ByteArrayOutputStream
import java.io.Closeable
import java.io.DataInputStream
import java.io.IOException
import java.net.Inet6Address
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.Socket
import java.net.URI
import java.nio.ByteBuffer
import java.security.MessageDigest
import java.security.SecureRandom
import javax.net.ssl.SSLSocket
import javax.net.ssl.SSLSocketFactory

/** A hub connection owns one socket. Closing it interrupts both the reader and the writers. */
interface HubSocket : Closeable {
    fun open()
    fun receive(): String
    fun send(text: String)
    fun ping(bytes: ByteArray)
    fun gotPong(bytes: ByteArray): Boolean
}

fun interface HubConnector {
    fun socket(url: URI, secret: String, address: String): HubSocket
}

internal class HubClosed(val code: Int) : IOException("Hub closed the connection")

/** The RFC 6455 subset used by the hub, over the platform's verified TLS connection. */
internal class HubWebSocket(
    private val url: URI,
    private val secret: String,
    private val address: String,
    private val tls: () -> SSLSocketFactory = { SSLSocketFactory.getDefault() as SSLSocketFactory },
) : HubSocket {
    @Volatile private var tcp = Socket()
    @Volatile private var closed = false
    private val random = SecureRandom()
    private val writeLock = Any()
    private lateinit var input: DataInputStream
    private lateinit var socket: Socket
    @Volatile private var pong: ByteArray? = null

    override fun open() {
        val local = url.scheme == "ws"
        val port = if (url.port != -1) url.port else if (local) 80 else 443
        dial(port)
        tcp.soTimeout = TIMEOUT
        socket = if (local) tcp else tls().createSocket(tcp, url.host, port, true).let { it as SSLSocket }.apply {
                soTimeout = TIMEOUT
                sslParameters = sslParameters.apply { endpointIdentificationAlgorithm = "HTTPS" }
                startHandshake()
            }
        input = DataInputStream(BufferedInputStream(socket.getInputStream()))
        val key = GroupIdentity.encode(ByteArray(16).also(random::nextBytes))
        val request = "GET ${url.rawPath} HTTP/1.1\r\nHost: ${url.rawAuthority}\r\n" +
            "Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\n" +
            "Sec-WebSocket-Key: $key\r\nAuthorization: Bearer $secret\r\nX-Slipstream-Address: $address\r\n\r\n"
        socket.getOutputStream().apply { write(request.toByteArray(Charsets.US_ASCII)); flush() }
        val headers = response().split("\r\n")
        if (headers.first().split(' ').take(2) != listOf("HTTP/1.1", "101")) bad()
        val fields = headers.drop(1).filter(String::isNotEmpty).groupBy(
            { it.substringBefore(':').lowercase() }, { it.substringAfter(':', "").trim() },
        )
        fun token(field: String, value: String) = fields[field].orEmpty().flatMap { it.split(',') }.any { it.trim().equals(value, true) }
        val accept = GroupIdentity.encode(MessageDigest.getInstance("SHA-1")
            .digest((key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").toByteArray(Charsets.US_ASCII)))
        if (!token("upgrade", "websocket") || !token("connection", "upgrade") ||
            fields["sec-websocket-accept"]?.singleOrNull() != accept ||
            "sec-websocket-extensions" in fields || "sec-websocket-protocol" in fields) bad()
        socket.soTimeout = 0
    }

    /** An address of a kind the network only pretends to carry must not use up all the time. */
    private fun dial(port: Int) {
        val addresses = InetAddress.getAllByName(url.host).sortedBy { it is Inet6Address }
        for ((n, address) in addresses.withIndex()) try {
            return tcp.connect(InetSocketAddress(address, port), TIMEOUT / 3)
        } catch (error: IOException) {
            if (closed || n == addresses.lastIndex) throw error
            tcp.close()
            tcp = Socket()
            if (closed) tcp.close()
        }
    }

    private fun response(): String {
        val bytes = ByteArrayOutputStream()
        var tail = 0
        repeat(8192) {
            val b = input.readUnsignedByte()
            bytes.write(b)
            tail = (tail shl 8) or b
            if (tail == 0x0d0a0d0a) return bytes.toString(Charsets.US_ASCII.name())
        }
        bad()
    }

    override fun receive(): String {
        var message: ByteArrayOutputStream? = null
        var type = 0
        do {
            val first = input.readUnsignedByte()
            val second = input.readUnsignedByte()
            val last = first and 0x80 != 0
            val op = first and 15
            val small = second and 127
            if (first and 0x70 != 0 || second and 0x80 != 0 || op !in OPS ||
                op >= 8 && (!last || small > 125)) bad()
            val size = when (small) {
                126 -> input.readUnsignedShort().toLong().also { if (it < 126) bad() }
                127 -> input.readLong().also { if (it < 65536) bad() }
                else -> small.toLong()
            }
            if (op < 8) {
                if ((op == 0) != (message != null)) bad()
                if (op != 0) {
                    type = op
                    message = ByteArrayOutputStream()
                }
                val limit = if (type == 1) HubWire.FRAME_LIMIT else 1024 * 1024 + 64 * 1024
                if (size > limit - message!!.size()) {
                    frame(8, byteArrayOf(3, 0xf1.toByte())) // 1009
                    bad()
                }
            }
            val payload = ByteArray(size.toInt()).also(input::readFully)
            when (op) {
                8 -> {
                    if (payload.size == 1) bad()
                    val code = if (payload.isEmpty()) 1005 else ByteBuffer.wrap(payload).short.toInt() and 0xffff
                    if (payload.isNotEmpty()) {
                        if (code !in 1000..4999 || code in listOf(1004, 1005, 1006, 1015) || code in 1016..2999) bad()
                        utf8(payload.copyOfRange(2, payload.size))
                    }
                    runCatching { frame(8, payload) }
                    throw HubClosed(code)
                }
                9 -> frame(10, payload)
                10 -> pong = payload
                else -> {
                    message!!.write(payload)
                    if (last) {
                        if (type == 1) return utf8(message.toByteArray())
                        message = null // Binary is reserved for later phases.
                    }
                }
            }
        } while (true)
    }

    override fun send(text: String) = frame(1, text.toByteArray().also { if (it.size > HubWire.FRAME_LIMIT) bad() })
    override fun ping(bytes: ByteArray) {
        require(bytes.size <= 125)
        pong = null
        frame(9, bytes)
    }
    override fun gotPong(bytes: ByteArray) = pong?.contentEquals(bytes) == true

    private fun frame(op: Int, payload: ByteArray) = synchronized(writeLock) {
        val mask = ByteArray(4).also(random::nextBytes)
        val out = java.io.DataOutputStream(socket.getOutputStream())
        out.writeByte(0x80 or op)
        when (payload.size) {
            in 0..125 -> out.writeByte(0x80 or payload.size)
            in 126..65535 -> { out.writeByte(0xfe); out.writeShort(payload.size) }
            else -> { out.writeByte(0xff); out.writeLong(payload.size.toLong()) }
        }
        out.write(mask)
        out.write(ByteArray(payload.size) { (payload[it].toInt() xor mask[it % 4].toInt()).toByte() })
        out.flush()
    }

    override fun close() {
        closed = true
        tcp.close()
    }

    private fun utf8(bytes: ByteArray) = Charsets.UTF_8.newDecoder().decode(ByteBuffer.wrap(bytes)).toString()
    private fun bad(): Nothing = throw IOException("Invalid WebSocket response")

    companion object {
        private const val TIMEOUT = 15_000
        private val OPS = setOf(0, 1, 2, 8, 9, 10)
    }
}

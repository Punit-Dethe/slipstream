package dev.cloudwind.core

import java.io.BufferedInputStream
import java.io.BufferedOutputStream
import java.io.ByteArrayOutputStream
import java.io.Closeable
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.net.Inet6Address
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.Socket
import java.net.UnknownHostException
import javax.net.ssl.SSLException
import javax.net.ssl.SSLSocket
import javax.net.ssl.SSLSocketFactory

/**
 * The addresses of [host] worth trying, IPv4 first and then in turn. Many a home network hands out IPv6 addresses
 * and carries nothing on them, so a host is only out of reach when the other kind fails too.
 */
internal fun dialable(host: String): List<InetAddress> = inTurn(InetAddress.getAllByName(host).asList())

internal fun inTurn(addresses: List<InetAddress>): List<InetAddress> {
    val (six, four) = addresses.partition { it is Inet6Address }
    return (0 until 2).flatMap { listOfNotNull(four.getOrNull(it), six.getOrNull(it)) }
}

/**
 * A small HTTP/1.1 client for the LAN link, over the pinned TLS socket factory. It replaces HttpsURLConnection,
 * whose behaviour differs between the JVM and Android and costs a stall per request (the JDK probes a reused
 * connection with a 1 ms read timeout before every streamed POST: 15.6 ms on Windows; Nagle's algorithm adds
 * a delayed ACK between head and body). Here a connection is kept alive and reused, Nagle is off, the request
 * head and the first body bytes leave together, and the code is the same on the phone and in JVM benchmarks.
 * See docs/LAN_SPEED.md.
 *
 * Thread-safe: each exchange takes its own connection from a small idle pool, so parallel uploads and the
 * outbox long-poll each get a socket.
 */
internal class LanHttp(
    private val host: String,
    private val port: Int,
    private val factory: SSLSocketFactory,
    private val connectTimeoutMs: Int,
    private val readTimeoutMs: Int,
    private val openSocket: () -> Socket = { Socket() },
    /** Gets the refused authorization and the reply; returns a new one if the request is worth repeating. */
    private val renewAuth: ((refused: String, reply: String) -> String?)? = null,
    private val resolve: (String) -> List<InetAddress> = ::dialable,
) : Closeable {
    private val idle = ArrayDeque<Conn>()
    // Includes active exchanges, idle connections, and sockets still connecting or handshaking.
    private val sockets = HashSet<Socket>()
    private var closed = false

    internal class Conn(val raw: Socket, val socket: SSLSocket) : Closeable {
        val input = BufferedInputStream(socket.inputStream, 64 * 1024)
        val output = BufferedOutputStream(socket.outputStream, 64 * 1024)
        var idleSince = 0L
        override fun close() { try { socket.close() } catch (_: IOException) {} }
    }

    /** A received response. Close it: a fully read (or small) body returns the connection to the pool. */
    inner class Response internal constructor(
        val code: Int,
        private val headers: Map<String, String>,
        private val conn: Conn?,
        private var reusable: Boolean,
        val body: InputStream,
    ) : Closeable {
        private var closed = false
        fun header(name: String): String? = headers[name.lowercase()]
        /** The same reply again after its body was read. */
        internal fun with(text: String) = Response(code, headers, null, false, text.toByteArray().inputStream())
        fun text(): String = use { body.readBytes().toString(Charsets.UTF_8) }
        override fun close() {
            if (closed) return
            closed = true
            val done = reusable && try { drain(body, 64 * 1024) } catch (_: IOException) { false }
            if (conn != null) if (done) release(conn) else discard(conn)
        }
    }

    private fun connect(): Conn {
        val addresses = resolve(host)
        var refused: IOException? = null
        for (address in addresses) {
            val raw = synchronized(idle) {
                if (closed) throw LanUnavailable("Connection closed")
                openSocket().also { sockets.add(it) }
            }
            try {
                raw.tcpNoDelay = true
                raw.keepAlive = true
                raw.connect(InetSocketAddress(address, port), if (addresses.size == 1) connectTimeoutMs else connectTimeoutMs / 3)
            } catch (e: IOException) {
                forget(raw)
                refused = e
                continue
            }
            return secured(raw)
        }
        throw refused ?: UnknownHostException(host)
    }

    private fun forget(raw: Socket) {
        closeSocket(raw)
        synchronized(idle) { sockets.remove(raw) }
    }

    private fun secured(raw: Socket): Conn {
        try {
            raw.soTimeout = readTimeoutMs
            val s = factory.createSocket(raw, host, port, true) as SSLSocket
            try {
                s.startHandshake()
            } catch (e: SSLException) {
                s.close()
                throw LanUnavailable("not the paired PC", e)
            }
            return Conn(raw, s)
        } catch (e: Throwable) {
            forget(raw)
            throw e
        }
    }

    private fun take(): Conn? = synchronized(idle) {
        val now = System.nanoTime()
        while (idle.isNotEmpty()) {
            val c = idle.removeLast()
            // The PC drops idle connections after 20 s; don't race it.
            if (now - c.idleSince < IDLE_NS && !c.socket.isClosed) return c
            discard(c)
        }
        null
    }

    private fun release(c: Conn) {
        c.idleSince = System.nanoTime()
        synchronized(idle) {
            if (!closed && idle.size < MAX_IDLE && !c.raw.isClosed) { idle.addLast(c); return }
        }
        discard(c)
    }

    override fun close() {
        val active = synchronized(idle) {
            closed = true
            idle.clear()
            sockets.toList().also { sockets.clear() }
        }
        active.forEach(::closeSocket)
    }

    /** Retires just the pool. The Drive client calls this when it goes idle and is used again later. */
    fun rest() {
        val unused = synchronized(idle) { idle.toList().also { idle.clear() } }
        unused.forEach(::discard)
    }

    private fun discard(c: Conn) {
        closeSocket(c.raw)
        c.close()
        synchronized(idle) { sockets.remove(c.raw) }
    }

    private fun closeSocket(socket: Socket) {
        try { socket.close() } catch (_: IOException) {}
    }

    /** A session that has just ended is renewed once, without the caller noticing. */
    fun exchange(
        method: String,
        path: String,
        headers: List<Pair<String, String>> = emptyList(),
        length: Long = -1,
        readTimeoutMs: Int = this.readTimeoutMs,
        onSocket: ((Socket) -> Unit)? = null,
        body: ((OutputStream) -> Unit)? = null,
    ): Response {
        val reply = request(method, path, headers, length, readTimeoutMs, onSocket, body)
        val refused = headers.firstOrNull { it.first == AUTHORIZATION }?.second
        if (reply.code != 401 || renewAuth == null || refused == null) return reply
        val text = reply.text()
        val renewed = renewAuth.invoke(refused, text) ?: return reply.with(text)
        return request(method, path, headers.map { if (it.first == AUTHORIZATION) AUTHORIZATION to renewed else it }, length, readTimeoutMs, onSocket, body)
    }

    /**
     * One request. [body] writes exactly [length] bytes; it may be called again on a fresh connection when a pooled
     * one turned out to be stale, so it must be replayable. A stale connection is retried once; anything else throws.
     */
    private fun request(
        method: String,
        path: String,
        headers: List<Pair<String, String>>,
        length: Long,
        readTimeoutMs: Int,
        onSocket: ((Socket) -> Unit)?,
        body: ((OutputStream) -> Unit)?,
    ): Response {
        val head = buildString {
            append(method).append(' ').append(path).append(" HTTP/1.1\r\n")
            append("Host: ").append(host).append(':').append(port).append("\r\n")
            for ((k, v) in headers) append(k).append(": ").append(v).append("\r\n")
            if (length >= 0) append("Content-Length: ").append(length).append("\r\n")
            append("\r\n")
        }.toByteArray(Charsets.ISO_8859_1)
        while (true) {
            val pooled = take()
            val c = pooled ?: connect()
            var wroteBody = false
            try {
                c.socket.soTimeout = readTimeoutMs
                onSocket?.invoke(c.socket)
                c.output.write(head)
                try {
                    if (body != null) { wroteBody = true; body(c.output) }
                    c.output.flush()
                } catch (e: UploadInterrupted) {
                    throw e
                } catch (e: IOException) {
                    // The PC may have answered (and closed) before taking the whole body, e.g. 401 or 409.
                    if (pooled == null || wroteBody) {
                        val early = try { readResponse(c, method, forceClose = true) } catch (_: IOException) { null }
                        if (early != null) return early
                    }
                    throw e
                }
                return readResponse(c, method, forceClose = false)
            } catch (e: UploadInterrupted) {
                discard(c)
                throw e
            } catch (e: LanUnavailable) {
                discard(c)
                throw e
            } catch (e: IOException) {
                discard(c)
                if (pooled == null) throw e
                // Stale keep-alive connection: try once more on a new one.
            } catch (e: Throwable) {
                discard(c)
                throw e
            }
        }
    }

    private fun readResponse(c: Conn, method: String, forceClose: Boolean): Response {
        while (true) {
            val status = readLine(c.input) ?: throw IOException("PC closed the connection")
            val parts = status.split(' ', limit = 3)
            if (parts.size < 2 || !parts[0].startsWith("HTTP/1.")) throw IOException("bad response from PC")
            val code = parts[1].toIntOrNull() ?: throw IOException("bad response from PC")
            val headers = HashMap<String, String>()
            while (true) {
                val line = readLine(c.input) ?: throw IOException("PC closed the connection")
                if (line.isEmpty()) break
                val i = line.indexOf(':')
                if (i > 0) headers[line.substring(0, i).trim().lowercase()] = line.substring(i + 1).trim()
            }
            if (code in 100..199) continue // 100 Continue and friends
            val connection = headers["connection"]?.lowercase() ?: ""
            var keep = !forceClose && when {
                connection.contains("close") -> false
                parts[0] == "HTTP/1.0" -> connection.contains("keep-alive")
                else -> true
            }
            val te = headers["transfer-encoding"]?.lowercase()
            val len = headers["content-length"]?.toLongOrNull()
            val body: InputStream = when {
                method == "HEAD" || code == 204 || code == 304 -> ByteArray(0).inputStream()
                te != null && te.contains("chunked") -> Chunked(c.input)
                len != null -> Bounded(c.input, len)
                else -> { keep = false; c.input } // until the PC closes
            }
            return Response(code, headers, c, keep, body)
        }
    }

    companion object {
        const val AUTHORIZATION = "Authorization"
        private const val MAX_IDLE = 4
        private const val IDLE_NS = 10_000_000_000L

        private fun readLine(input: InputStream): String? {
            val b = ByteArrayOutputStream(128)
            while (true) {
                val x = input.read()
                if (x < 0) return if (b.size() == 0) null else throw IOException("truncated response")
                if (x == '\n'.code) break
                if (b.size() > 16 * 1024) throw IOException("response head too large")
                b.write(x)
            }
            return String(b.toByteArray(), Charsets.ISO_8859_1).removeSuffix("\r")
        }

        /** Read and discard up to [limit] bytes; true if the stream ended within it. */
        private fun drain(input: InputStream, limit: Long): Boolean {
            val buf = ByteArray(8192)
            var left = limit
            while (left >= 0) {
                val n = input.read(buf)
                if (n < 0) return true
                left -= n
            }
            return false
        }
    }

    private class Bounded(private val input: InputStream, private var left: Long) : InputStream() {
        override fun read(): Int {
            val one = ByteArray(1)
            return if (read(one, 0, 1) < 0) -1 else one[0].toInt() and 0xff
        }
        override fun read(b: ByteArray, off: Int, len: Int): Int {
            if (left <= 0) return -1
            if (len == 0) return 0
            val n = input.read(b, off, minOf(len.toLong(), left).toInt())
            if (n < 0) throw IOException("PC closed the connection early")
            left -= n
            return n
        }
        override fun available(): Int = minOf(left, input.available().toLong()).toInt()
    }

    private class Chunked(private val input: InputStream) : InputStream() {
        private var left = 0L
        private var done = false
        private var first = true
        override fun read(): Int {
            val one = ByteArray(1)
            return if (read(one, 0, 1) < 0) -1 else one[0].toInt() and 0xff
        }
        override fun read(b: ByteArray, off: Int, len: Int): Int {
            if (done) return -1
            if (len == 0) return 0
            if (left == 0L) {
                if (!first) readLine(input) // CRLF after the previous chunk
                first = false
                val line = readLine(input) ?: throw IOException("truncated chunked body")
                left = line.substringBefore(';').trim().toLongOrNull(16) ?: throw IOException("bad chunk size")
                if (left == 0L) {
                    while (true) { val t = readLine(input) ?: break; if (t.isEmpty()) break } // trailers
                    done = true
                    return -1
                }
            }
            val n = input.read(b, off, minOf(len.toLong(), left).toInt())
            if (n < 0) throw IOException("truncated chunked body")
            left -= n
            return n
        }
    }
}

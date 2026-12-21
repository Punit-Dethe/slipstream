package dev.cloudwind.core

import java.io.Closeable
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.net.InetAddress
import java.net.Socket
import java.util.concurrent.ConcurrentHashMap
import javax.net.ssl.SSLSocket
import javax.net.ssl.SSLSocketFactory

/** The connection to Google; tests put a pretended Drive here. */
interface CloudHttp : Closeable {
    /** [body] writes exactly [length] bytes and can be called again. */
    fun exchange(
        method: String, path: String, headers: List<Pair<String, String>>, length: Long = -1, body: ((OutputStream) -> Unit)? = null,
    ): CloudReply

    /** Lets go of idle connections. */
    fun rest() {}
}

interface CloudReply : Closeable {
    val code: Int
    val body: InputStream
    fun header(name: String): String?
}

/** The client of the LAN link, with the certificates and host names of the open internet. */
class GoogleHttp : CloudHttp {
    private val sockets = ConcurrentHashMap.newKeySet<Socket>()
    @Volatile private var closed = false
    private val http = LanHttp(HOST, 443, Verified(SSLSocketFactory.getDefault() as SSLSocketFactory), 15_000, 30_000)

    override fun exchange(
        method: String, path: String, headers: List<Pair<String, String>>, length: Long, body: ((OutputStream) -> Unit)?,
    ): CloudReply {
        if (closed) throw CloudException(CloudException.Reason.STOPPED)
        val used = ArrayList<Socket>(1)
        val reply = try {
            http.exchange(method, path, headers, length, onSocket = {
                used += it
                sockets += it
                if (closed) it.close()
            }, body = body)
        } catch (e: IOException) {
            sockets -= used.toSet()
            throw e
        }
        return object : CloudReply {
            override val code = reply.code
            override val body = reply.body
            override fun header(name: String) = reply.header(name)
            override fun close() {
                sockets -= used.toSet()
                reply.close()
            }
        }
    }

    override fun rest() = http.close()

    /** Also ends what is under way. */
    override fun close() {
        closed = true
        sockets.forEach { runCatching { it.close() } }
        http.close()
    }

    /** A plain SSLSocket checks the certificate but not whose it is. */
    private class Verified(private val base: SSLSocketFactory) : SSLSocketFactory() {
        private fun Socket.checked() = apply {
            this as SSLSocket
            sslParameters = sslParameters.apply { endpointIdentificationAlgorithm = "HTTPS" }
        }
        override fun createSocket(s: Socket, host: String, port: Int, autoClose: Boolean) = base.createSocket(s, host, port, autoClose).checked()
        override fun createSocket(host: String, port: Int) = base.createSocket(host, port).checked()
        override fun createSocket(host: String, port: Int, from: InetAddress, fromPort: Int) = base.createSocket(host, port, from, fromPort).checked()
        override fun createSocket(host: InetAddress, port: Int) = base.createSocket(host, port).checked()
        override fun createSocket(host: InetAddress, port: Int, from: InetAddress, fromPort: Int) = base.createSocket(host, port, from, fromPort).checked()
        override fun getDefaultCipherSuites(): Array<String> = base.defaultCipherSuites
        override fun getSupportedCipherSuites(): Array<String> = base.supportedCipherSuites
    }

    companion object { const val HOST = "www.googleapis.com" }
}

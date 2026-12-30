package dev.cloudwind.core

import java.io.IOException
import java.net.InetAddress
import java.net.ServerSocket
import java.util.concurrent.CompletableFuture
import java.util.concurrent.TimeUnit
import javax.net.ssl.SSLSocketFactory
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertTrue

class DialTest {
    private fun ip(text: String) = InetAddress.getByName(text)

    @Test fun `both kinds of address get a turn, IPv4 first`() {
        val (a4, b4, c4) = listOf("192.0.2.1", "192.0.2.2", "192.0.2.3").map(::ip)
        val (a6, b6, c6) = listOf("2001:db8::1", "2001:db8::2", "2001:db8::3").map(::ip)
        assertEquals(listOf(a4, a6, b4, b6), inTurn(listOf(a6, b6, c6, a4, b4, c4)))
        assertEquals(listOf(a6, b6), inTurn(listOf(a6, b6, c6)))
        assertEquals(listOf(a4), inTurn(listOf(a4)))
    }

    /** A home router that hands out IPv6 but carries none refuses the first address Google resolves to. */
    @Test fun `an address that refuses does not end the attempt`() = ServerSocket(0, 5, ip("127.0.0.1")).use { server ->
        val reached = CompletableFuture.supplyAsync { server.accept().use { true } }
        val http = LanHttp("google.test", server.localPort, SSLSocketFactory.getDefault() as SSLSocketFactory, 3000, 3000,
            resolve = { listOf(ip("127.0.0.2"), ip("127.0.0.1")) })
        // The server speaks no TLS; getting as far as the handshake is what counts.
        assertFailsWith<IOException> { http.exchange("GET", "/") }
        assertTrue(reached.get(3, TimeUnit.SECONDS))
    }
}

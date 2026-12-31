package dev.cloudwind.core

import java.net.InetAddress
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

class MdnsDiscoveryTest {
    private val pin = "0123456789abcdef".repeat(4)
    private val otherPin = "fedcba9876543210".repeat(4)

    @Test
    fun service_type_normalization_accepts_dot_variants() {
        assertTrue(MdnsDiscovery.matchesServiceType("_slipstream._tcp"))
        assertTrue(MdnsDiscovery.matchesServiceType("_slipstream._tcp."))
        assertTrue(MdnsDiscovery.matchesServiceType("._slipstream._tcp"))
        assertTrue(MdnsDiscovery.matchesServiceType(" _SLIPSTREAM._TCP. "))
        assertFalse(MdnsDiscovery.matchesServiceType("_http._tcp."))
        assertFalse(MdnsDiscovery.matchesServiceType(null))
    }

    @Test
    fun txt_id_matching_accepts_only_exact_pinned_64_hex_fingerprint() {
        assertTrue(MdnsDiscovery.matchesPinnedFingerprint(mapOf("id" to pin.toByteArray()), pin))
        assertTrue(MdnsDiscovery.matchesPinnedFingerprint(mapOf("ID" to "  ${pin.uppercase()}  ".toByteArray()), pin))

        assertFalse(MdnsDiscovery.matchesPinnedFingerprint(mapOf("id" to otherPin.toByteArray()), pin))
        assertFalse(MdnsDiscovery.matchesPinnedFingerprint(mapOf("id" to "not-hex".toByteArray()), pin))
        assertFalse(MdnsDiscovery.matchesPinnedFingerprint(mapOf("id" to pin.dropLast(2).toByteArray()), pin))
        assertFalse(MdnsDiscovery.matchesPinnedFingerprint(mapOf("v" to "1".toByteArray()), pin))
        assertFalse(MdnsDiscovery.matchesPinnedFingerprint(mapOf("id" to null), pin))
        assertFalse(MdnsDiscovery.matchesPinnedFingerprint(mapOf("id" to pin.toByteArray()), "bad-pin"))

        assertEquals(
            "Studio PC",
            MdnsDiscovery.parseTxtName(mapOf("n" to " Studio PC\u0000\n ".toByteArray())),
        )
        assertNull(MdnsDiscovery.parseTxtName(mapOf("n" to "   ".toByteArray())))
    }

    @Test
    fun resolve_endpoints_filters_non_private_and_ipv6_addresses_and_validates_port() {
        val addrs = listOf(
            InetAddress.getByAddress(byteArrayOf(127, 0, 0, 1)),
            InetAddress.getByAddress(byteArrayOf(8, 8, 8, 8)),
            InetAddress.getByAddress(ByteArray(16).apply { this[15] = 1 }),
            InetAddress.getByAddress(byteArrayOf(192.toByte(), 168.toByte(), 1, 44)),
            InetAddress.getByAddress(byteArrayOf(192.toByte(), 168.toByte(), 1, 44)),
            InetAddress.getByAddress(byteArrayOf(10, 0, 0, 9)),
        )
        val attrs = mapOf("v" to "1".toByteArray(), "id" to pin.toByteArray(), "n" to "Workstation".toByteArray())

        val endpoints = MdnsDiscovery.resolveEndpoints(attrs, pin, 47615, addrs)
        assertEquals(
            listOf(
                MdnsEndpoint("192.168.1.44", 47615, pin, "Workstation"),
                MdnsEndpoint("10.0.0.9", 47615, pin, "Workstation"),
            ),
            endpoints,
        )

        assertTrue(MdnsDiscovery.resolveEndpoints(attrs, otherPin, 47615, addrs).isEmpty())
        assertTrue(MdnsDiscovery.resolveEndpoints(attrs, pin, 0, addrs).isEmpty())
        assertTrue(MdnsDiscovery.resolveEndpoints(attrs, pin, 70_000, addrs).isEmpty())
    }

    @Test
    fun candidate_endpoint_ordering_places_fresh_mdns_ahead_of_stale_addresses_and_drops_self() {
        val subnet = Ipv4Subnet(LanDiscovery.parseIpv4("192.168.1.50")!!, 24)
        val ordered = LanDiscovery.orderCandidateEndpoints(
            mdnsEndpoints = listOf(
                LanEndpoint("10.0.0.5", 47616),
                LanEndpoint("192.168.1.50", 47616), // phone's own IP -> dropped
                LanEndpoint("192.168.1.88", 47616), // fresh mDNS on current /24 -> first
            ),
            lastGood = listOf("192.168.1.20", "192.168.1.88"),
            qrAddrs = listOf("192.168.1.21", "172.16.0.4"),
            preferredPort = 47615,
            fallbackPort = 47616,
            subnet = subnet,
        )

        assertEquals(
            listOf(
                LanEndpoint("192.168.1.88", 47616), // mDNS same /24 first
                LanEndpoint("10.0.0.5", 47616),     // mDNS off-subnet before stale stored
                LanEndpoint("192.168.1.20", 47615), // lastGood same /24 preferred port
                LanEndpoint("192.168.1.20", 47616), // lastGood fallback port
                LanEndpoint("192.168.1.88", 47615), // same IP different port kept; 47616 deduped
                LanEndpoint("192.168.1.21", 47615),
                LanEndpoint("192.168.1.21", 47616),
                LanEndpoint("172.16.0.4", 47615),
                LanEndpoint("172.16.0.4", 47616),
            ),
            ordered,
        )
    }

    @Test
    fun reconnect_backoff_doubles_from_500ms_up_to_60s_with_bounded_jitter() {
        assertEquals(
            listOf(500L, 1_000L, 2_000L, 4_000L, 8_000L, 16_000L, 32_000L, 60_000L, 60_000L),
            (0..8).map { ReconnectBackoff.delayMs(it, jitterUnit = 0.0) },
        )
        assertEquals(600L, ReconnectBackoff.delayMs(0, jitterUnit = 1.0))
        assertEquals(60_000L, ReconnectBackoff.delayMs(7, jitterUnit = 1.0))
        assertEquals(500L, ReconnectBackoff.delayMs(-3, jitterUnit = -1.0))
        assertEquals(8_000L, ReconnectBackoff.delayMs(9, jitterUnit = 1.0, maxMs = 8_000L))
        assertEquals(300_000L, ReconnectBackoff.delayMs(10, maxMs = 300_000L))
    }

    @Test
    fun connection_state_transitions_and_backoff_resets_match_contract() {
        assertEquals(ConnectionState.CONNECTING, ConnectionReducer.reduce(ConnectionState.OFFLINE, ConnectionEvent.START_CONNECT))
        assertEquals(ConnectionState.CONNECTED, ConnectionReducer.reduce(ConnectionState.CONNECTING, ConnectionEvent.CONNECTED))
        assertEquals(ConnectionState.OFFLINE, ConnectionReducer.reduce(ConnectionState.CONNECTED, ConnectionEvent.DISCONNECTED))
        assertEquals(ConnectionState.CONNECTING, ConnectionReducer.reduce(ConnectionState.OFFLINE, ConnectionEvent.FOREGROUNDED))
        assertEquals(ConnectionState.CONNECTING, ConnectionReducer.reduce(ConnectionState.OFFLINE, ConnectionEvent.MDNS_FOUND))
        assertEquals(ConnectionState.CONNECTING, ConnectionReducer.reduce(ConnectionState.OFFLINE, ConnectionEvent.NETWORK_CHANGED))
        assertEquals(ConnectionState.CONNECTING, ConnectionReducer.reduce(ConnectionState.CONNECTED, ConnectionEvent.NETWORK_CHANGED))
        assertEquals(ConnectionState.CONNECTED, ConnectionReducer.reduce(ConnectionState.CONNECTED, ConnectionEvent.FOREGROUNDED))
        assertEquals(ConnectionState.NEEDS_PAIRING, ConnectionReducer.reduce(ConnectionState.CONNECTED, ConnectionEvent.REVOKED))
        assertEquals(ConnectionState.NEEDS_PAIRING, ConnectionReducer.reduce(ConnectionState.OFFLINE, ConnectionEvent.UNPAIRED))
        assertEquals(ConnectionState.NEEDS_PAIRING, ConnectionReducer.reduce(ConnectionState.NEEDS_PAIRING, ConnectionEvent.MDNS_FOUND))
        assertEquals(ConnectionState.NEEDS_PAIRING, ConnectionReducer.reduce(ConnectionState.NEEDS_PAIRING, ConnectionEvent.NETWORK_CHANGED))

        assertTrue(ConnectionReducer.resetsBackoff(ConnectionEvent.CONNECTED))
        assertTrue(ConnectionReducer.resetsBackoff(ConnectionEvent.FOREGROUNDED))
        assertTrue(ConnectionReducer.resetsBackoff(ConnectionEvent.NETWORK_CHANGED))
        assertTrue(ConnectionReducer.resetsBackoff(ConnectionEvent.MDNS_FOUND))
        assertFalse(ConnectionReducer.resetsBackoff(ConnectionEvent.OFFLINE))
        assertFalse(ConnectionReducer.resetsBackoff(ConnectionEvent.DISCONNECTED))
    }

    @Test
    fun shelf_changes_parses_multi_category_items_and_falls_back_for_older_pcs() {
        val body = """
            {
              "v": 1,
              "cursor": "ep.42",
              "full": false,
              "more": false,
              "categories": [
                {"id": "c1", "name": "Ideas", "order": 0, "updated": 1},
                {"id": "c2", "name": "Work", "order": 1, "updated": 1}
              ],
              "items": [
                {"id": "i-multi", "category": "c1", "categories": ["c1", "c2", "c1"], "kind": "text", "text": "shared", "size": 6, "created": 1, "updated": 2},
                {"id": "i-legacy", "category": "c2", "kind": "text", "text": "older pc", "size": 8, "created": 1, "updated": 2}
              ],
              "deleted": {"categories": [], "items": []}
            }
        """.trimIndent()
        val parsed = ShelfSync.parseChanges(body)
        assertEquals(2, parsed.items.size)
        val multi = parsed.items[0]
        assertEquals(listOf("c1", "c2"), multi.effectiveCategories)
        assertTrue(multi.isInCategory("c1"))
        assertTrue(multi.isInCategory("c2"))
        assertFalse(multi.isInCategory("c3"))

        val legacy = parsed.items[1]
        assertNull(legacy.categories)
        assertEquals(listOf("c2"), legacy.effectiveCategories)
        assertTrue(legacy.isInCategory("c2"))
    }
}

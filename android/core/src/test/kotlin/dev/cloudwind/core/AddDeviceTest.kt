package dev.cloudwind.core

import java.io.File
import java.io.IOException
import java.net.URI
import java.security.KeyPairGenerator
import java.security.Signature
import java.security.spec.ECGenParameterSpec
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue
import kotlinx.coroutines.runBlocking
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive

class AddDeviceTest {
    private val fixture = groupJson
        .parseToJsonElement(File(System.getProperty("wireFixtures"), "add_device.json").readText())
        .jsonObject

    @Test
    fun shared_fixture_matches_codes_room_payloads_and_qr() {
        assertEquals(1, fixture.getValue("v").jsonPrimitive.content.toInt())

        for (case in fixture.getValue("codes").jsonArray.map { it.jsonObject }) {
            val input = case.getValue("input").jsonPrimitive.content
            val expected = case.getValue("normalized").takeUnless { it is JsonNull }?.jsonPrimitive?.content
            assertEquals(expected, Pairing.normalizeAddCode(input), "input=$input")
        }

        val meeting = fixture.getValue("meeting").jsonPrimitive.content
        val roomSecret = ScanEnrollment.roomSecret(meeting)
        assertEquals(fixture.getValue("room_secret").jsonPrimitive.content, roomSecret)
        assertEquals(fixture.getValue("room").jsonPrimitive.content, sha256Hex(roomSecret.toByteArray()))
        assertEquals(fixture.getValue("mdns_add").jsonPrimitive.content, ScanEnrollment.mdnsAddMarker(roomSecret))

        val offer = fixture.getValue("offer").jsonPrimitive.content
        assertEquals(
            fixture.getValue("scan_seal_key").jsonPrimitive.content,
            GroupIdentity.encode(ScanEnrollment.scanSealKey(offer)),
        )

        val payloads = fixture.getValue("payloads").jsonObject
        val clear = payloads.getValue("clear").jsonObject
        val clearPlain = clear.getValue("plain").jsonPrimitive.content
        val clearB = clear.getValue("b").jsonPrimitive.content
        assertEquals(clearB, ScanEnrollment.encodeClear(clearPlain))
        assertEquals(clearPlain, ScanEnrollment.decodeClear(clearB))

        val scanBroadcast = payloads.getValue("scan_broadcast").jsonObject
        val sbFrom = scanBroadcast.getValue("from").jsonPrimitive.content
        val sbNonce = GroupIdentity.decode(scanBroadcast.getValue("nonce").jsonPrimitive.content)
        val sbPlain = scanBroadcast.getValue("plain").jsonPrimitive.content.toByteArray()
        val sbB = scanBroadcast.getValue("b").jsonPrimitive.content
        assertEquals(sbB, ScanEnrollment.sealType2(offer, sbFrom, null, sbPlain, sbNonce))
        assertContentEquals(sbPlain, ScanEnrollment.openType2(offer, sbFrom, null, sbB))
        assertNull(ScanEnrollment.openType2(offer, "0".repeat(32), null, sbB))
        assertNull(ScanEnrollment.openType2(offer, sbFrom, "0".repeat(32), sbB))
        assertNull(ScanEnrollment.openType2("wrong-offer", sbFrom, null, sbB))

        val scanReply = payloads.getValue("scan_reply").jsonObject
        val srFrom = scanReply.getValue("from").jsonPrimitive.content
        val srTo = scanReply.getValue("to").jsonPrimitive.content
        val srNonce = GroupIdentity.decode(scanReply.getValue("nonce").jsonPrimitive.content)
        val srPlain = scanReply.getValue("plain").jsonPrimitive.content.toByteArray()
        val srB = scanReply.getValue("b").jsonPrimitive.content
        assertEquals(srB, ScanEnrollment.sealType2(offer, srFrom, srTo, srPlain, srNonce))
        assertContentEquals(srPlain, ScanEnrollment.openType2(offer, srFrom, srTo, srB))
        assertNull(ScanEnrollment.openType2(offer, srFrom, null, srB))
        assertNull(ScanEnrollment.openType2(offer, "0".repeat(32), srTo, srB))
        assertNull(ScanEnrollment.openType2("wrong-offer", srFrom, srTo, srB))

        val qr = fixture.getValue("qr").jsonObject
        val parsed = assertNotNull(Pairing.parse(qr.getValue("uri").jsonPrimitive.content))
        assertEquals(qr.getValue("fingerprint").jsonPrimitive.content, parsed.lanFingerprint)
        assertEquals(qr.getValue("offer").jsonPrimitive.content, parsed.pairToken)
        assertEquals(qr.getValue("name").jsonPrimitive.content, parsed.pcName)
        assertEquals(qr.getValue("port").jsonPrimitive.content.toInt(), parsed.lanPort)
        assertEquals(qr.getValue("meeting").jsonPrimitive.content, parsed.meeting)
        assertEquals(qr.getValue("addrs").jsonArray.map { it.jsonPrimitive.content }, parsed.lanAddrs)

        val custom = assertNotNull(Pairing.parse(qr.getValue("custom_port_uri").jsonPrimitive.content))
        assertEquals(qr.getValue("custom_port").jsonPrimitive.content.toInt(), custom.lanPort)

        for (bad in qr.getValue("invalid").jsonArray.map { it.jsonPrimitive.content }) {
            assertNull(Pairing.parse(bad), "should reject invalid QR: $bad")
        }
    }

    private class MockEnrollmentSocket(
        private val onSend: (String, (String) -> Unit) -> Unit,
    ) : HubSocket {
        private val incoming = LinkedBlockingQueue<String>()
        private val closed = AtomicBoolean(false)

        override fun open() {
            incoming.put("""{"t":"hello","v":1,"now":1770000000000,"online":[]}""")
        }

        override fun receive(): String {
            if (closed.get()) throw IOException("closed")
            val next = incoming.take()
            if (next.isEmpty() || closed.get()) throw IOException("closed")
            return next
        }

        override fun send(text: String) {
            if (closed.get()) throw IOException("closed")
            onSend(text) { reply -> if (!closed.get()) incoming.put(reply) }
        }

        override fun ping(bytes: ByteArray) {}
        override fun gotPong(bytes: ByteArray) = true

        override fun close() {
            if (closed.compareAndSet(false, true)) incoming.offer("")
        }
    }

    @Test
    fun scan_enrollment_retries_lost_reply_ignores_hostile_frames_and_maps_refusals(): Unit = runBlocking {
        val qr = fixture.getValue("qr").jsonObject
        val pairing = Pairing.parse(qr.getValue("uri").jsonPrimitive.content)!!
        val offer = pairing.pairToken!!
        val expectedSecret = fixture.getValue("room_secret").jsonPrimitive.content
        val hostAddr = "b".repeat(32)
        val kp = KeyPairGenerator.getInstance("EC").apply { initialize(ECGenParameterSpec("secp256r1")) }.generateKeyPair()
        val phonePub = GroupIdentity.encode(kp.public.encoded)
        val phoneId = GroupIdentity.id(kp.public.encoded)

        // 1. Missing hub URL returns null cleanly without touching network.
        assertNull(ScanEnrollment.throughHub("", pairing, "Pixel 9", null, phonePub, null))

        // 2. Drops first request (lost reply), injects hostile/bogus frames, then answers on retry!
        val sends = AtomicInteger(0)
        var capturedSecret: String? = null
        val okReply = ScanEnrollment.throughHub(
            config = "https://hub.example",
            pairing = pairing,
            name = "Pixel 9",
            push = null,
            key = phonePub,
            list = null,
            connector = HubConnector { _: URI, secret: String, phoneAddr: String ->
                capturedSecret = secret
                MockEnrollmentSocket { raw, enqueue ->
                    // Wire frame must never leak device name, phone id, or library data in clear.
                    assertFalse(raw.contains("Pixel 9"))
                    assertFalse(raw.contains(phoneId))
                    val pkt = HubWire.packet(raw)!!
                    assertEquals("msg", pkt.t)
                    assertNull(pkt.to)
                    val opened = assertNotNull(ScanEnrollment.openType2(offer, phoneAddr, null, pkt.b!!))
                    val reqText = opened.decodeToString()
                    assertTrue(reqText.contains("\"k\":\"pair\""))
                    assertTrue(reqText.contains("\"os\":\"android\""))

                    val attempt = sends.incrementAndGet()
                    if (attempt == 1) {
                        // Drop first answer and inject hostile garbage that must all be ignored.
                        val wrongKey = ScanEnrollment.sealType2("wrong-offer", hostAddr, phoneAddr, """{"k":"paired","status":409,"body":{}}""".toByteArray())
                        val wrongTo = ScanEnrollment.sealType2(offer, hostAddr, "0".repeat(32), """{"k":"paired","status":409,"body":{}}""".toByteArray())
                        val clearBogus = ScanEnrollment.encodeClear("""{"k":"paired","status":200,"body":{}}""")
                        enqueue("""{"t":"msg","from":"$hostAddr","to":"$phoneAddr","b":"$wrongKey"}""")
                        enqueue("""{"t":"msg","from":"$hostAddr","to":"$phoneAddr","b":"$wrongTo"}""")
                        enqueue("""{"t":"msg","from":"$hostAddr","to":"$phoneAddr","b":"$clearBogus"}""")
                        return@MockEnrollmentSocket
                    }
                    val body = """{"k":"paired","status":200,"body":{"v":1,"pc_name":"Studio PC","addrs":["192.168.1.5"],"push_wake":1}}"""
                    val sealed = ScanEnrollment.sealType2(offer, hostAddr, phoneAddr, body.toByteArray())
                    enqueue("""{"t":"msg","from":"$hostAddr","to":"$phoneAddr","b":"$sealed"}""")
                }
            },
            timeoutMs = 4_000L,
            retryMs = 80L,
        )
        assertEquals(expectedSecret, capturedSecret)
        assertTrue(sends.get() >= 2, "must retry when first reply is lost")
        assertEquals("Studio PC", okReply?.pc_name)

        // 3. 409 account_conflict -> LanPairConflict
        assertFailsWith<LanPairConflict> {
            ScanEnrollment.throughHub(
                config = "https://hub.example",
                pairing = pairing,
                name = "Pixel 9",
                push = null,
                key = phonePub,
                list = null,
                connector = HubConnector { _, _, phoneAddr ->
                    MockEnrollmentSocket { _, enqueue ->
                        val body = """{"k":"paired","status":409,"body":{"error":"account_conflict"}}"""
                        val sealed = ScanEnrollment.sealType2(offer, hostAddr, phoneAddr, body.toByteArray())
                        enqueue("""{"t":"msg","from":"$hostAddr","to":"$phoneAddr","b":"$sealed"}""")
                    }
                },
                timeoutMs = 2_000L,
                retryMs = 100L,
            )
        }

        // 4. 410 offer_closed -> LanInvalidPairToken
        assertFailsWith<LanInvalidPairToken> {
            ScanEnrollment.throughHub(
                config = "https://hub.example",
                pairing = pairing,
                name = "Pixel 9",
                push = null,
                key = phonePub,
                list = null,
                connector = HubConnector { _, _, phoneAddr ->
                    MockEnrollmentSocket { _, enqueue ->
                        val body = """{"k":"paired","status":410,"body":{"error":"offer_closed"}}"""
                        val sealed = ScanEnrollment.sealType2(offer, hostAddr, phoneAddr, body.toByteArray())
                        enqueue("""{"t":"msg","from":"$hostAddr","to":"$phoneAddr","b":"$sealed"}""")
                    }
                },
                timeoutMs = 2_000L,
                retryMs = 100L,
            )
        }
    }

    @Test
    fun pairing_conflicts_rejects_different_google_accounts_and_allows_same_or_mixed() {
        val kp = KeyPairGenerator.getInstance("EC").apply { initialize(ECGenParameterSpec("secp256r1")) }.generateKeyPair()
        val pub = GroupIdentity.encode(kp.public.encoded)
        val sign: (String) -> String = { text ->
            GroupIdentity.encode(Signature.getInstance("SHA256withECDSA").run {
                initSign(kp.private)
                update(text.toByteArray())
                sign()
            })
        }
        val list = DeviceList.start(pub, "Pixel 9", null, 1_750_000_000_000L, sign)
            .account(groupAccountId("work-acct"), 1_750_000_000_100L)
        val anchor = "a".repeat(64)
        val anchorStamp = Stamps.format(ClockState(1_750_000_000_200L), anchor)

        assertTrue(
            list.pairingConflicts(
                incomingMembers = emptyList(),
                incomingAccounts = mapOf(anchor to Field(groupAccountId("personal-acct"), anchorStamp)),
                anchorId = anchor,
            ),
        )
        assertFalse(
            list.pairingConflicts(
                incomingMembers = emptyList(),
                incomingAccounts = mapOf(anchor to Field(groupAccountId("work-acct"), anchorStamp)),
                anchorId = anchor,
            ),
        )
        assertFalse(
            list.pairingConflicts(
                incomingMembers = emptyList(),
                incomingAccounts = emptyMap(),
                anchorId = anchor,
            ),
        )
    }
}

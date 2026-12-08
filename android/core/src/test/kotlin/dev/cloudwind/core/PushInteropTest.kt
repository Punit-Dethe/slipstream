package dev.cloudwind.core

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNotNull
import kotlin.test.assertTrue

/**
 * Manual interop check against a real PC agent (skipped unless `SLIPSTREAM_INTEROP_PAIR_CODE` is
 * set): pairs like the app does on first scan (no push registration yet), then sends the
 * registration with `PUT /lan/v1/push` exactly as [LanClient] does, and reads `hello` back.
 *
 * ```
 * cloudwind --config <scratch>/config.json init
 * cloudwind --config <scratch>/config.json pair          # copy the code
 * cloudwind --config <scratch>/config.json run --port 47999 --ui-port 48999 --no-ui --no-tray
 * SLIPSTREAM_INTEROP_PAIR_CODE=<code> gradlew :core:test --tests '*PushInteropTest*'
 * ```
 */
class PushInteropTest {
    @Test
    fun registration_reaches_a_real_pc() {
        val code = System.getenv("SLIPSTREAM_INTEROP_PAIR_CODE")?.takeIf { it.isNotBlank() } ?: return
        val pairing = assertNotNull(Pairing.parse(code))
        val port = System.getenv("SLIPSTREAM_INTEROP_PORT")?.toIntOrNull() ?: assertNotNull(pairing.lanPort)
        val pin = assertNotNull(pairing.lanFingerprint)
        val reply = LanClient("127.0.0.1", port, pin, token = "").use { it.pair(assertNotNull(pairing.pairToken), "Interop phone", null) }
        assertEquals(1, reply.push_wake, "the PC must advertise push wake at pairing")
        val reg = LanPushRegistration(
            fcm_token = "fA1b2C3d4E5f6G7h8I9j0:APA91bInteropOnly_abcdefghijklmnop-qrstuv",
            ticket = "T".repeat(43),
        )
        LanClient("127.0.0.1", port, pin, token = reply.lan_token, deviceName = "Interop phone").use { c ->
            val before = assertNotNull(c.helloInfo())
            assertEquals(1, before.push_wake)
            assertEquals(reply.device_id, before.device_id)
            assertTrue(c.setPushRegistration(reg), "PUT /lan/v1/push must be accepted")
            val after = assertNotNull(c.helloInfo())
            // PCs from this change on report it; older ones leave it null.
            if (after.push_registered != null) assertEquals(true, after.push_registered)
        }
        println("interop: paired ${reply.device_id}, registration accepted")
    }
}

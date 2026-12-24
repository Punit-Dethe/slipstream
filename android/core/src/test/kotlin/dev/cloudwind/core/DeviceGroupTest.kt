package dev.cloudwind.core

import java.io.File
import java.io.IOException
import java.security.KeyPairGenerator
import java.security.KeyStore
import java.security.PrivateKey
import java.security.Signature
import java.security.spec.ECGenParameterSpec
import java.util.concurrent.TimeUnit
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertSame
import kotlin.test.assertTrue
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.boolean
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.long

/** A device with its private key, able to make every signature the protocol has. */
class Signer(val kind: String, encoded: ByteArray, private val key: PrivateKey, private val algorithm: String) {
    val id = GroupIdentity.id(encoded)
    val public = GroupIdentity.encode(encoded)

    fun sign(text: String): String = Signature.getInstance(algorithm).run {
        initSign(key)
        update(text.toByteArray())
        GroupIdentity.encode(sign())
    }

    fun stamp(ms: Long, counter: Int = 0) = Stamps.format(ClockState(ms, counter), id)

    fun admit(other: Signer, ms: Long, name: String = "Device"): DeviceMember {
        val t = stamp(ms)
        val proof = MemberProof(id, t, sign(GroupIdentity.admissionInput(other.id, other.kind, t)))
        val os = if (other.kind == DeviceMember.COMPUTER) "windows" else "android"
        return describe(DeviceMember(other.id, other.kind, os, other.public, Field(name, t), added = proof), ms)
    }

    fun describe(member: DeviceMember, ms: Long, name: String = member.name.v): DeviceMember {
        val t = stamp(ms)
        val next = member.copy(name = Field(name, t))
        return next.copy(profile = MemberProof(id, t, sign(GroupIdentity.profileInput(next, t))))
    }

    fun remove(member: DeviceMember, ms: Long): DeviceMember {
        val t = stamp(ms)
        return member.copy(removed = MemberProof(id, t, sign(GroupIdentity.removalInput(member.id, t))))
    }

    companion object {
        private val certificates = HashMap<String, Pair<ByteArray, PrivateKey>>()

        fun phone(): Signer = KeyPairGenerator.getInstance("EC").run {
            initialize(ECGenParameterSpec("secp256r1"))
            generateKeyPair().let { Signer(DeviceMember.PHONE, it.public.encoded, it.private, "SHA256withECDSA") }
        }

        /** [name] stands for one computer; its certificate is made once per test run. */
        fun computer(name: String, algorithm: String = "SHA256withECDSA", vararg options: String = arrayOf("-keyalg", "EC", "-groupname", "secp256r1")): Signer {
            val (encoded, key) = certificates.getOrPut(name) { certificate(options) }
            return Signer(DeviceMember.COMPUTER, encoded, key, algorithm)
        }

        private fun certificate(options: Array<out String>): Pair<ByteArray, PrivateKey> {
            val file = File.createTempFile("device", ".p12").also { it.delete() }
            try {
                val tool = File(System.getProperty("java.home"), "bin/keytool").path
                val command = listOf(tool, "-genkeypair", "-alias", "k", "-dname", "CN=Test", "-storetype", "PKCS12", "-storepass", "testing",
                    "-keystore", file.path, "-validity", "3650") + options
                val process = ProcessBuilder(command).redirectErrorStream(true).start()
                process.inputStream.readBytes()
                check(process.waitFor(60, TimeUnit.SECONDS) && process.exitValue() == 0)
                val store = KeyStore.getInstance("PKCS12").apply { file.inputStream().use { load(it, "testing".toCharArray()) } }
                return store.getCertificate("k").encoded to store.getKey("k", "testing".toCharArray()) as PrivateKey
            } finally {
                file.delete()
            }
        }
    }
}

class DeviceGroupTest {
    private val now = 1_900_000_000_000L
    private val fixture = groupJson.parseToJsonElement(File(System.getProperty("wireFixtures"), "device_group.json").readText()).jsonObject

    @Test fun sharedGroupMetadataAndOlderMessages() {
        val example = fixture.getValue("group_exchange").jsonObject
        val exchange = groupJson.decodeFromString(MemberList.serializer(), example.getValue("exchange").toString())
        val older = groupJson.decodeFromString(MemberList.serializer(), example.getValue("old_exchange").toString())
        val account = groupAccountId(example.getValue("permission").jsonPrimitive.content)
        assertTrue(account == example.getValue("account").jsonPrimitive.content)
        val list = DeviceList(exchange.members.first().id, exchange.members, accounts = exchange.accounts, hub = exchange.hub)
        assertTrue(list.groupAccount == account)
        assertTrue(list.accountsDigest == example.getValue("accounts_digest").jsonPrimitive.content)
        val removed = "0".repeat(64)
        assertTrue(list.copy(accounts = list.accounts + (removed to list.accounts.values.first())).accountsDigest == list.accountsDigest)
        assertTrue(list.hub?.bytes()?.size == 32)
        assertTrue(older.accounts.isEmpty() && older.hub == null)
        assertTrue(!list.toString().contains(account) && !exchange.toString().contains(list.hub!!.key))
    }
    private fun member(json: JsonObject) = groupJson.decodeFromJsonElement(DeviceMember.serializer(), json)
    private fun computer(name: String) = Signer.computer(name)
    private fun phone() = Signer.phone()

    // ==================== Shared examples ====================

    @Test fun everySharedMembershipCaseIsDecidedAlike() {
        val trusted = fixture.getValue("trusted").jsonArray.map { member(it.jsonObject) }
        val cases = fixture.getValue("cases").jsonArray.map { it.jsonObject }
        assertEquals(6, cases.size)
        for (case in cases) {
            val record = member((case["record"] ?: case["member"])!!.jsonObject)
            val group = DeviceGroup(trusted.filter { it.id != record.id })
            group.merge(trusted.first().id, listOf(record), System.currentTimeMillis())
            assertEquals(case.getValue("accepted").jsonPrimitive.boolean, group[record.id]?.live == true, case.getValue("name").jsonPrimitive.content)
        }
    }

    @Test fun theDigestAndTheSessionSignatureMatchTheComputers() {
        val digest = fixture.getValue("digest").jsonObject
        val members = digest.getValue("members").jsonArray.map { member(it.jsonObject) }
        assertEquals(digest.getValue("sha256").jsonPrimitive.content, DeviceGroup(members.reversed()).digest())
        val session = fixture.getValue("session").jsonObject.mapValues { it.value.jsonPrimitive.content }
        val input = GroupIdentity.sessionInput(session.getValue("server_id"), session.getValue("client_id"), session.getValue("nonce"))
        assertEquals(session["input"], input)
        val client = members.first { it.id == session["client_id"] }
        assertTrue(GroupIdentity.verify(client, input, session.getValue("sig")))
        assertFalse(GroupIdentity.verify(client, "$input ", session.getValue("sig")))
        // The details of every example are signed over the exact compact JSON.
        for (member in members) member.profile?.let { profile ->
            val signer = if (profile.by == member.id) member else members.first { it.id == profile.by }
            assertTrue(GroupIdentity.verify(signer, GroupIdentity.profileInput(member, profile.t), profile.sig))
        }
    }

    @Test fun profileTextIsEscapedLikeTheComputersDo() {
        val push = MemberPush("token", "ticket", 7)
        val member = DeviceMember("id", "phone", "android", "", Field("a\"b\\c/\u0001\u001f\n\t\r\b\u000c\u007f é\u2028😀", "t"),
            listOf("10.0.0.1", "10.0.0.2"), 47654, push, MemberProof("", "", ""))
        assertEquals(
            "slipstream-profile/1\nid\nT\n[\"android\",\"a\\\"b\\\\c/\\u0001\\u001f\\n\\t\\r\\b\\f\u007f é\u2028😀\"," +
                "[\"10.0.0.1\",\"10.0.0.2\"],47654,[\"token\",\"ticket\",7]]",
            GroupIdentity.profileInput(member, "T"),
        )
        assertTrue(GroupIdentity.profileInput(member.copy(addrs = emptyList(), port = 0, push = null), "T").endsWith(",[],0,null]"))
    }

    @Test fun mandatoryFieldsAreWrittenEvenWhenEmpty() {
        val text = groupJson.encodeToString(DeviceMember.serializer(), computer("a").admit(phone(), now))
        for (field in listOf("\"addrs\":[]", "\"port\":0")) assertTrue(field in text)
    }

    // ==================== Rules ====================

    @Test fun joiningTrustsOnlyTheScannedComputerAndWhatItVouchesFor() {
        val (a, b, c) = listOf("a", "b", "c").map(::computer)
        val me = phone()
        val list = listOf(b.admit(c, now + 2, "C"), a.admit(b, now + 1, "B"), a.admit(a, now, "A"), a.admit(me, now + 3, "Me"))
        val group = DeviceGroup()
        assertTrue(group.join(a.id, me.id, list, now + 10))
        assertEquals(mapOf(a.id to "A", b.id to "B", c.id to "C", me.id to "Me"), group.snapshot().associate { it.id to it.name.v })
        assertFalse(DeviceGroup().join(b.id, me.id, list.filter { it.id != a.id }, now + 10), "nobody accepted vouches for this phone")
        assertFalse(DeviceGroup().join("0".repeat(64), me.id, list, now + 10))
        val stranger = computer("d")
        val alone = DeviceGroup()
        assertTrue(alone.join(a.id, me.id, list + stranger.admit(stranger, now, "Stranger"), now + 10))
        assertNull(alone[stranger.id])
    }

    @Test fun aRemovalNeedsTheSignatureOfAnAcceptedDevice() {
        val (a, b) = listOf("a", "b").map(::computer)
        val (me, other) = List(2) { phone() }
        val records = listOf(a.admit(a, now), a.admit(b, now + 1), a.admit(me, now + 2), a.admit(other, now + 3))
        val group = DeviceGroup(records)
        val target = group[other.id]!!
        val unsigned = target.copy(removed = MemberProof(a.id, a.stamp(now + 9), a.sign("something else")))
        assertFalse(group.merge(a.id, listOf(unsigned), now + 10))
        assertFalse(group.merge(a.id, listOf(computer("d").remove(target, now + 9)), now + 10))
        assertTrue(group[other.id]!!.live)
        // Any device may remove another, also this phone.
        assertTrue(group.remove(other.id, me.id, now + 10, me::sign))
        assertFalse(group[other.id]!!.live)
        val elsewhere = DeviceGroup(records)
        assertTrue(elsewhere.merge(me.id, group.snapshot(), now + 11))
        assertEquals(group.digest(), elsewhere.digest())
        assertFalse(elsewhere.merge(me.id, records, now + 12), "an older list changes nothing")
        // A removed device is not listened to, and only a later admission brings it back.
        assertFalse(elsewhere.merge(other.id, listOf(b.describe(elsewhere[b.id]!!, now + 20, "Renamed")), now + 21))
        elsewhere.merge(a.id, listOf(b.admit(other, now + 9)), now + 22)
        assertFalse(elsewhere[other.id]!!.live)
        assertTrue(elsewhere.merge(a.id, listOf(b.admit(other, now + 30)), now + 31))
        assertTrue(elsewhere[other.id]!!.live)
    }

    @Test fun aRemovedComputerAdmitsNobodyAndVouchersAreKept() {
        val (a, b) = listOf("a", "b").map(::computer)
        val me = phone()
        val start = listOf(a.admit(a, now), a.admit(b, now + 1), a.admit(me, now + 2))
        val group = DeviceGroup(start)
        assertTrue(group.merge(b.id, listOf(b.remove(start[0], now + 5)), now + 6))
        assertFalse(group[a.id]!!.live)
        assertFalse(group.merge(b.id, listOf(a.admit(phone(), now + 9)), now + 10))
        val renewed = b.admit(me, now + 7).copy(grants = listOf(start[2].added))
        assertTrue(group.merge(b.id, listOf(renewed), now + 8))
        assertEquals(listOf(b.id, a.id), group[me.id]!!.admissions.map { it.by })
        assertFalse(group.merge(b.id, listOf(renewed), now + 8))
    }

    @Test fun anApprovalTakenOverKeepsItsStampAndNeverUndoesARemoval() {
        val (a, b) = listOf("a", "b").map(::computer)
        val (me, other) = listOf(phone(), phone())
        val start = listOf(a.admit(a, now), a.admit(b, now + 1), a.admit(me, now + 2))
        val first = a.admit(other, now + 3)
        val t = first.added.t
        val takenOver = first.copy(
            added = MemberProof(b.id, t, b.sign(GroupIdentity.admissionInput(other.id, other.kind, t))), grants = listOf(first.added))
        // Known before: both approvals are kept, in the same order on every device.
        for (order in listOf(listOf(first, takenOver), listOf(takenOver, first))) {
            val group = DeviceGroup(start)
            for (record in order) group.merge(b.id, listOf(record), now + 4)
            assertEquals(listOf(a.id, b.id).sortedDescending(), group[other.id]!!.admissions.map { it.by })
        }
        // First heard of after the computer that had approved it was removed.
        val later = DeviceGroup(start)
        later.merge(b.id, listOf(b.remove(start[0], now + 5), takenOver), now + 6)
        assertTrue(later[other.id]!!.live)
        // Taking over an approval does not bring a removed phone back.
        val removed = DeviceGroup(start + first)
        removed.merge(b.id, listOf(a.remove(first, now + 4)), now + 5)
        removed.merge(b.id, listOf(takenOver), now + 6)
        assertFalse(removed[other.id]!!.live)
    }

    @Test fun detailsFollowTheirNewestSignature() {
        val a = computer("a")
        val me = phone()
        val push = MemberPush("t".repeat(30), "k".repeat(43), 5)
        val start = listOf(a.admit(a, now), a.admit(me, now + 1, "Old name"))
        val group = DeviceGroup(start)
        assertTrue(group.updateOwn(me.id, "  My \u0007phone ", push, now + 5, me::sign))
        val own = group[me.id]!!
        assertEquals("My phone", own.name.v)
        assertEquals(own.name.t, own.profile!!.t)
        assertFalse(group.updateOwn(me.id, "My phone", push.copy(updated_at = 99), now + 6, me::sign), "nothing to tell")
        val elsewhere = DeviceGroup(start)
        assertTrue(elsewhere.merge(a.id, listOf(own), now + 7))
        assertEquals(push, elsewhere[me.id]!!.push)
        assertFalse(elsewhere.merge(a.id, listOf(own.copy(name = own.name.copy(v = "Forged"))), now + 8))
        assertFalse(elsewhere.merge(a.id, listOf(a.describe(own, now + 2, "Earlier")), now + 8))
        assertTrue(elsewhere.merge(a.id, listOf(a.describe(own, now + 9, "Later")), now + 9))
        assertEquals("Later", elsewhere[me.id]!!.name.v)
        // The next change here is later than that, even if this clock is behind.
        assertTrue(elsewhere.updateOwn(me.id, "Mine again", push, now - 100_000, me::sign))
        assertTrue(elsewhere[me.id]!!.name.t > a.stamp(now + 9))
    }

    @Test fun computersMayUseOtherKeys() {
        val a = computer("a")
        val me = phone()
        val kinds = listOf(
            Signer.computer("p384", "SHA384withECDSA", "-keyalg", "EC", "-groupname", "secp384r1"),
            Signer.computer("rsa", "SHA256withRSA", "-keyalg", "RSA", "-keysize", "2048"),
            Signer.computer("ed", "Ed25519", "-keyalg", "Ed25519"),
        )
        for (other in kinds) {
            val group = DeviceGroup(listOf(a.admit(a, now), a.admit(me, now + 1)))
            assertTrue(group.merge(a.id, listOf(a.admit(other, now + 2), other.admit(computer("c"), now + 3)), now + 4))
            assertTrue(group[computer("c").id]!!.live)
            assertTrue(DeviceGroup().join(other.id, me.id, listOf(other.admit(other, now), other.admit(me, now + 1)), now + 2))
        }
        // An algorithm that is not supported costs only what that computer vouches for.
        val odd = Signer.computer("p521", "SHA512withECDSA", "-keyalg", "EC", "-groupname", "secp521r1")
        val group = DeviceGroup(listOf(a.admit(a, now), a.admit(me, now + 1)))
        assertTrue(group.merge(a.id, listOf(a.admit(odd, now + 2), odd.admit(computer("c"), now + 3), a.admit(computer("b"), now + 4)), now + 5))
        assertNotNull(group[odd.id])
        assertNull(group[computer("c").id])
        assertNotNull(group[computer("b").id])
    }

    @Test fun aWrongClockElsewhereDoesNotMoveOurs() {
        val a = computer("a")
        val me = phone()
        val group = DeviceGroup(listOf(a.admit(a, now), a.admit(me, now + 1)), ClockState(now))
        assertFalse(group.merge(a.id, listOf(a.describe(group[a.id]!!, now + 5L * 365 * 24 * 3600 * 1000, "Ahead")), now + 5))
        assertEquals("Device", group[a.id]!!.name.v)
        assertEquals(now, group.clock.millis)
        assertTrue(group.remove(a.id, me.id, now + 6, me::sign))
        assertTrue(group[a.id]!!.removed!!.t > group[a.id]!!.name.t)
        assertEquals(now + 6, group.clock.millis)
    }

    @Test fun everythingStampedTooFarAheadIsAbsent() {
        val limit = groupJson.parseToJsonElement(File(System.getProperty("wireFixtures"), "time_limit.json").readText()).jsonObject
        val now = limit.getValue("now").jsonPrimitive.long
        val latest = limit.getValue("latest").jsonPrimitive.long
        val trusted = limit.getValue("trusted").jsonArray.map { member(it.jsonObject) }
        val nobody = "0".repeat(64)
        assertEquals(latest, Stamps.latest(ClockState(), now))
        for (case in limit.getValue("members").jsonArray.map { it.jsonObject }) {
            val name = case.getValue("name").jsonPrimitive.content
            val record = member(case.getValue("record").jsonObject)
            val received = DeviceGroup(trusted).apply { merge(trusted.first().id, listOf(record), now) }
            val stored = DeviceGroup(trusted + record).apply { settle(nobody, now) { error("nothing to sign") } }
            for (group in listOf(received, stored)) {
                val kept = group[record.id]
                assertEquals(case.getValue("admitted").jsonPrimitive.boolean, kept != null, name)
                if (kept == null) continue
                assertEquals(case.getValue("live").jsonPrimitive.boolean, kept.live, name)
                assertEquals(case.getValue("device_name").jsonPrimitive.content, kept.name.v, name)
            }
        }
        for (case in limit.getValue("accounts").jsonArray.map { it.jsonObject }) {
            val account = groupJson.decodeFromString(MemberList.serializer(), "{\"members\":[],\"accounts\":{${case["id"]}:${case["account"]}}}").accounts
            val kept = DeviceList(nobody, trusted, accounts = account).settle(now) { error("nothing to sign") }.accounts
            assertEquals(case.getValue("counts").jsonPrimitive.boolean, kept.isNotEmpty())
        }
        for (case in limit.getValue("keys").jsonArray.map { it.jsonObject }) {
            val name = case.getValue("name").jsonPrimitive.content
            assertEquals(case.getValue("counts").jsonPrimitive.boolean, GroupHubKey(name, "").counts(latest), name)
        }
        val removal = limit.getValue("removal").jsonObject
        val record = member(removal.getValue("record").jsonObject)
        val me = phone()
        val group = DeviceGroup(trusted + record + computer("a").admit(me, now))
        assertTrue(group.remove(record.id, me.id, now, me::sign))
        assertEquals(removal.getValue("after").jsonPrimitive.content, group[record.id]!!.removed!!.t.take(17))
        val digest = limit.getValue("digest").jsonObject
        val members = digest.getValue("members").jsonArray.map { member(it.jsonObject) }
        assertEquals(digest.getValue("sha256").jsonPrimitive.content, DeviceGroup(members).digest())
    }

    @Test fun whatThisPhoneSaidWithAWrongClockIsSaidAgain() {
        val a = computer("a")
        val (me, other) = List(2) { phone() }
        val day = 86_400_000L
        val account = "a".repeat(64)
        val records = listOf(a.admit(a, now), a.admit(me, now + 1), a.admit(other, now + 2))
        val start = DeviceList(me.id, records, ClockState(now + 3 * day)).account(account, now + 3 * day)
        val group = start.group()
        assertTrue(group.updateOwn(me.id, "Mine", null, now + 3 * day, me::sign))
        assertTrue(group.remove(other.id, me.id, now + 3 * day, me::sign))
        val wrong = start.with(group)
        // The time falls back without the hub: nothing is lost here, and the others do not take it.
        assertSame(wrong, wrong.settle(now - 400 * day, me::sign))
        val elsewhere = DeviceList(a.id, records, ClockState(now + 5))
        assertSame(elsewhere, elsewhere.mergeExchange(me.id, wrong.exchange(a.id), now + 10))
        val right = wrong.correctClock(now + 10, 0, me::sign)
        assertEquals("Mine", right.ownRecord!!.name.v)
        assertFalse(right.group()[other.id]!!.live)
        assertEquals(account, right.accounts[me.id]!!.v)
        val told = elsewhere.mergeExchange(me.id, right.exchange(a.id), now + 20)
        assertFalse(told.group()[other.id]!!.live)
        assertEquals(right.digest, told.digest)
        assertEquals(right.accountsDigest, told.accountsDigest)
        assertSame(right, right.correctClock(now + 20, day, me::sign))
    }

    @Test fun aKeyThatARemovedDeviceKnowsIsNotPassedOn() {
        val a = computer("a")
        val (me, other) = List(2) { phone() }
        val records = listOf(a.admit(a, now), a.admit(me, now + 1), a.admit(other, now + 2))
        val key = GroupHubKey.newAfter(null)
        val list = DeviceList(me.id, records, ClockState(now + 2), hub = key)
        val told = list.mergeExchange(a.id, MemberList(listOf(a.remove(records[2], now + 5))), now + 6)
        val heard = DeviceList.decode(told.encode())!!
        assertEquals(told, heard)
        assertTrue(heard.awaitsKey)
        assertNull(heard.exchange(a.id).hub)
        assertEquals(3_600_000L, heard.keyDueIn(now + 6))
        assertEquals(0L, heard.keyDueIn(now + 3_600_006))
        assertTrue(heard.mergeExchange(a.id, MemberList(heard.records, hub = key), now + 7).awaitsKey)
        val next = GroupHubKey.newAfter(key)
        val moved = heard.mergeExchange(a.id, MemberList(heard.records, hub = next), now + 8)
        assertFalse(moved.awaitsKey)
        assertEquals(next, moved.exchange(a.id).hub)
        assertNull(moved.keyDueIn(now + 8))
        // Whoever removes a device makes the key at once. A device that leaves needs none.
        val group = list.group()
        assertTrue(group.remove(other.id, me.id, now + 5, me::sign))
        val removed = list.with(group)
        assertEquals(0L, removed.keyDueIn(now + 5))
        assertFalse(removed.renewKey(now + 5).awaitsKey)
        assertFalse(list.mergeExchange(a.id, MemberList(listOf(other.remove(records[2], now + 5))), now + 6).awaitsKey)
    }

    @Test fun aKeyWithAnImplausibleNumberIsAbsent() {
        val a = computer("a")
        val me = phone()
        fun key(number: Long) = GroupHubKey("%08x-%s".format(number, "0".repeat(32)), GroupIdentity.encode(ByteArray(32)))
        val records = listOf(a.admit(a, now), a.admit(me, now + 1))
        val list = DeviceList(me.id, records, ClockState(now + 1), hub = key(3))
        val limit = (now + Stamps.MAX_AHEAD_MS) / 1000
        for (number in listOf(limit + 1, 0xffff_ffffL)) {
            assertEquals(key(3), list.mergeExchange(a.id, MemberList(records, hub = key(number)), now).hub)
            assertNull(list.copy(hub = key(number)).settle(now, me::sign).hub)
        }
        // Also after a jump up to the limit there is a next key, a second later.
        val jumped = list.mergeExchange(a.id, MemberList(records, hub = key(limit)), now)
        assertEquals(key(limit), jumped.hub)
        assertSame(jumped, jumped.renewKey(now + 1000))
        val last = jumped.copy(retired = RetiredKey(key(limit).name, 0))
        assertSame(last, last.renewKey(now))
        assertFalse(last.renewKey(now + 1000).awaitsKey)
    }

    // ==================== Sessions ====================

    @Test fun aSessionIsRenewedInTimeAndOnlyForTheRefusedToken() {
        var clock = 0L
        var opened = 0
        val session = GroupSession({ clock }) { GroupSessionReply("token${++opened}", 86_400, "digest") }
        assertNull(session.members)
        assertEquals("token1", session.token())
        assertEquals("digest", session.members)
        clock += 86_000_000
        assertEquals("token1", session.token())
        clock += 341_000
        assertEquals("token2", session.token())
        session.expire("token1")
        assertEquals("token2", session.token())
        session.expire("token2")
        assertEquals("token3", session.token())
        assertFailsWith<IOException> { GroupSession({ clock }) { GroupSessionReply("", 10) }.token() }
    }
}

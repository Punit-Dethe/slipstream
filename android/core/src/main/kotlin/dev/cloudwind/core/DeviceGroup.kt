package dev.cloudwind.core

import java.io.ByteArrayInputStream
import java.math.BigInteger
import java.security.KeyFactory
import java.security.PublicKey
import java.security.Signature
import java.security.cert.CertificateFactory
import java.security.interfaces.ECPublicKey
import java.security.interfaces.RSAPublicKey
import java.security.spec.ECFieldFp
import java.security.spec.X509EncodedKeySpec
import java.util.Base64
import kotlin.math.abs
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json

/** `addrs` and `port` are mandatory on the wire even when empty, so defaults are always written. */
val groupJson = Json { ignoreUnknownKeys = true; encodeDefaults = true; explicitNulls = false }

/** Who vouches for a statement, when, and the signature over it. */
@Serializable data class MemberProof(val by: String, val t: String, val sig: String) {
    override fun toString() = "MemberProof"
}

@Serializable data class MemberPush(val fcm_token: String, val ticket: String, val updated_at: Long) {
    val valid: Boolean get() = fcm_token.length in 20..4096 && fcm_token.all { plain(it) || it == ':' || it == '.' } &&
        ticket.length == 43 && ticket.all(::plain)
    private fun plain(c: Char) = c in 'a'..'z' || c in 'A'..'Z' || c in '0'..'9' || c == '_' || c == '-'
    override fun toString() = "MemberPush"
}

@Serializable data class DeviceMember(
    val id: String,
    val kind: String,
    val os: String,
    val key: String,
    val name: Field<String>,
    val addrs: List<String> = emptyList(),
    val port: Int = 0,
    val push: MemberPush? = null,
    val added: MemberProof,
    val removed: MemberProof? = null,
    val profile: MemberProof? = null,
    val grants: List<MemberProof> = emptyList(),
) {
    val live: Boolean get() = removed == null || added.t > removed.t
    val isComputer: Boolean get() = kind == COMPUTER
    val newest: String get() = maxOf(maxOf(added.t, name.t), maxOf(removed?.t.orEmpty(), profile?.t.orEmpty()))
    val admissions: List<MemberProof> get() = listOf(added) + grants.take(DeviceGroup.LIMIT)
    /** A phone that no computer has admitted yet only vouches for itself. */
    val admitted: Boolean get() = isComputer || admissions.any { it.by != id && it.t > removed?.t.orEmpty() }

    /** What decides membership; the name and the other profile values do not. */
    internal val membershipFloor: String get() = maxOf(admissions.maxOf(MemberProof::t), removed?.t.orEmpty())

    fun activeAt(stamp: String) = live || removed != null && stamp < removed.t
    override fun toString() = "DeviceMember(kind=$kind, live=$live)"

    internal fun keepOwnRemoval() = if (removed != null && removed.by != id) copy(removed = null) else this

    /** Whether anything in this record is stamped after [latest]. */
    internal fun ahead(latest: Long) =
        !((admissions + listOfNotNull(removed, profile)).all { Stamps.counts(it.t, latest) } && Stamps.counts(name.t, latest))

    /**
     * This record without what is stamped after [latest]. Without any admission left it keeps an
     * unsigned one at time zero: that admits nobody, but a removal stays on record.
     */
    internal fun forgetAhead(latest: Long): DeviceMember {
        if (!ahead(latest)) return this
        val kept = admissions.filter { Stamps.counts(it.t, latest) }
        val first = if (Stamps.counts(added.t, latest)) added
            else kept.maxWithOrNull(compareBy(MemberProof::t, MemberProof::by)) ?: MemberProof(id, "000000000000-0000-${id.take(16)}", "")
        val next = copy(added = first, grants = kept.filter { it.by != first.by },
            removed = removed?.takeIf { Stamps.counts(it.t, latest) })
        return if (Stamps.counts(name.t, latest) && profile?.let { Stamps.counts(it.t, latest) } != false) next else next.withoutDetails()
    }

    internal fun withoutDetails() = copy(
        name = Field(if (isComputer) "Computer" else "Phone", added.t),
        addrs = emptyList(), port = 0, push = null, profile = null,
    )

    internal fun keepGrant(grant: MemberProof): DeviceMember {
        if (admissions.any { it.by == grant.by && it.t >= grant.t }) return this
        // What a phone says about itself only counts until a computer admits it.
        val settled = !isComputer && grant.by != id && grant.t > removed?.t.orEmpty()
        val all = admissions.filter { it.sig.isNotEmpty() && it.by != grant.by && !(settled && it.by == id && it.t <= grant.t) } + grant
        // Approvals of one admission share its stamp; every device then shows the same one first.
        val latest = all.maxWith(compareBy(MemberProof::t, MemberProof::by))
        return copy(added = latest, grants = all.filter { it.by != latest.by }.sortedBy(MemberProof::by))
    }

    companion object {
        const val COMPUTER = "computer"
        const val PHONE = "phone"
    }
}

@Serializable data class MemberList(
    val members: List<DeviceMember>,
    val accounts: Map<String, Field<String?>> = emptyMap(),
    val hub: GroupHubKey? = null,
) {
    override fun toString() = "MemberList(${members.size})"
}

@Serializable data class GroupHubKey(val name: String, val key: String) {
    internal val path get() = HubWire.PREFIX + name + ".json"
    internal fun bytes(): ByteArray? = runCatching {
        if ((HubWire.generation(path) ?: 0) == 0L) return null
        GroupIdentity.decode(key).takeIf { it.size == 32 && GroupIdentity.encode(it) == key }
    }.getOrNull()

    fun counts(latest: Long) = HubWire.counts(path, latest)
    override fun toString() = "GroupHubKey"

    companion object {
        fun newAfter(current: GroupHubKey?): GroupHubKey {
            val generation = (current?.let { HubWire.generation(it.path) } ?: 0) + 1
            return from(HubWire.keyPath(generation), ByteArray(32).also(HubWire.random::nextBytes))
        }

        internal fun from(path: String, bytes: ByteArray) =
            GroupHubKey(path.removePrefix(HubWire.PREFIX).removeSuffix(".json"), GroupIdentity.encode(bytes))
    }
}

/** A removed device still knows the key with this name and the ones before it. */
@Serializable data class RetiredKey(val name: String, val since: Long)

fun groupAccountId(permissionId: String): String = sha256Hex("slipstream-account/1\n$permissionId".toByteArray())

private fun validAccount(id: String, field: Field<String?>) =
    isHex(id, 64) && Stamps.valid(field.t) && field.t.endsWith(id.take(16)) && (field.v == null || isHex(field.v, 64))

/** Keys, fingerprints and the exact bytes that are signed (docs/DEVICE_GROUP.md). */
object GroupIdentity {
    private const val MAX_KEY = 8192
    private const val MAX_SIGNATURE = 1500
    private const val MAX_NAME = 64
    private fun two(n: Int) = BigInteger.ONE.shiftLeft(n)
    private val P256 = two(256) - two(224) + two(192) + two(96) - BigInteger.ONE
    private val P384 = two(384) - two(128) - two(96) + two(32) - BigInteger.ONE

    fun id(key: ByteArray) = sha256Hex(key)
    fun encode(bytes: ByteArray): String = Base64.getEncoder().encodeToString(bytes)
    fun decode(value: String): ByteArray = Base64.getDecoder().decode(value)

    fun sessionInput(server: String, client: String, nonce: String) = "slipstream-session/1\n$server\n$client\n$nonce"
    fun admissionInput(id: String, kind: String, stamp: String) = "slipstream-member/1\n$id\n$kind\n$stamp"
    fun removalInput(id: String, stamp: String) = "slipstream-remove/1\n$id\n$stamp"

    fun profileInput(member: DeviceMember, stamp: String): String = buildString {
        append("slipstream-profile/1\n").append(member.id).append('\n').append(stamp).append("\n[")
        quoted(member.os).append(',')
        quoted(member.name.v).append(",[")
        member.addrs.forEachIndexed { i, address ->
            if (i > 0) append(',')
            quoted(address)
        }
        append("],").append(member.port).append(',')
        val push = member.push
        if (push == null) append("null") else {
            append('[')
            quoted(push.fcm_token).append(',')
            quoted(push.ticket).append(',').append(push.updated_at).append(']')
        }
        append(']')
    }

    private fun StringBuilder.quoted(value: String): StringBuilder {
        append('"')
        for (c in value) when (c) {
            '"' -> append("\\\"")
            '\\' -> append("\\\\")
            '\b' -> append("\\b")
            '\u000c' -> append("\\f")
            '\n' -> append("\\n")
            '\r' -> append("\\r")
            '\t' -> append("\\t")
            else -> if (c < ' ') append("\\u00").append(hexOf(byteArrayOf(c.code.toByte()))) else append(c)
        }
        return append('"')
    }

    fun cleanName(raw: String): String? {
        val kept = StringBuilder()
        var count = 0
        var i = 0
        while (i < raw.length && count < MAX_NAME) {
            val c = raw.codePointAt(i)
            i += Character.charCount(c)
            if (!Character.isISOControl(c)) {
                kept.appendCodePoint(c)
                count++
            }
        }
        return kept.trim().toString().ifEmpty { null }
    }

    /** Whether the key is well formed and belongs to the id. It may still use an algorithm this phone lacks. */
    fun validKey(member: DeviceMember): Boolean = runCatching {
        require(member.key.length <= MAX_KEY)
        val bytes = decode(member.key)
        require(id(bytes) == member.id)
        if (member.isComputer) certificate(bytes) else spki(bytes)
        true
    }.getOrDefault(false)

    private fun certificate(der: ByteArray) =
        CertificateFactory.getInstance("X.509").generateCertificate(ByteArrayInputStream(der))

    private fun spki(der: ByteArray) = KeyFactory.getInstance("EC").generatePublic(X509EncodedKeySpec(der))

    /**
     * P-256, P-384 and RSA work on every supported Android version, Ed25519 only where the platform
     * provides it (13 and later). Without it nothing signed by that computer is accepted; TLS cannot
     * reach such a computer there either, so the rest of the devices are unaffected.
     */
    fun verify(signer: DeviceMember, input: String, signature: String): Boolean = runCatching {
        require(signature.length <= MAX_SIGNATURE && signer.key.length <= MAX_KEY)
        val der = decode(signer.key)
        val key = if (signer.isComputer) certificate(der).publicKey else spki(der)
        val algorithm = requireNotNull(algorithm(key))
        require(signer.isComputer || algorithm == "SHA256withECDSA")
        Signature.getInstance(algorithm).run {
            initVerify(key)
            update(input.toByteArray())
            verify(decode(signature))
        }
    }.getOrDefault(false)

    private fun algorithm(key: PublicKey): String? = when (key) {
        is ECPublicKey -> when ((key.params.curve.field as? ECFieldFp)?.p) {
            P256 -> "SHA256withECDSA"
            P384 -> "SHA384withECDSA"
            else -> null
        }
        is RSAPublicKey -> "SHA256withRSA".takeIf { key.modulus.bitLength() in 2048..8192 }
        else -> "Ed25519".takeIf { key.algorithm == "Ed25519" || key.algorithm == "EdDSA" || key.algorithm == "1.3.101.112" }
    }
}

/**
 * The signed list of the user's devices. Entry is only possible through a computer that is already
 * accepted, removal through any accepted device. Callers serialize changes and store the result.
 */
class DeviceGroup(
    records: Collection<DeviceMember> = emptyList(),
    clock: ClockState = ClockState(),
    cloudSince: Map<String, Long> = emptyMap(),
) {
    private val cloudSince = cloudSince.toMutableMap()
    private val records = records.associateByTo(sortedMapOf(), DeviceMember::id)
    var clock = clock
        private set

    /** Since when a new key is due, because a device was removed. The one that removed it makes the key at once. */
    internal var keyDue: Long? = null
        private set

    operator fun get(id: String) = records[id]
    fun snapshot(): List<DeviceMember> = records.values.toList()
    internal fun signIns() = cloudSince.toMap()
    internal fun live(id: String) = records[id]?.let { it.live || cloudLive(it, cloudSince[id]) } == true
    internal fun confirms(member: DeviceMember): Boolean {
        val removal = records[member.id]?.removed?.t.orEmpty()
        return member.live && member.admissions.any { it.t > removal && admits(member, it) }
    }
    /** A profile that is newer than the removal does not reach every device. */
    fun digest(): String = sha256Hex(records.values.joinToString("") {
        "${it.id} ${if (it.live) it.newest else it.removed!!.t}\n"
    }.toByteArray())

    internal fun counting(member: DeviceMember, now: Long) = member.forgetAhead(Stamps.latest(clock, now))

    /** [anchorId] is the fingerprint from the scanned code; everything else follows from signatures. */
    fun join(anchorId: String, ownId: String, incoming: List<DeviceMember>, now: Long): Boolean {
        val anchor = incoming.firstOrNull { it.id == anchorId }?.let { counting(it, now) }
            ?.takeIf { it.isComputer && it.live && valid(it) } ?: return false
        if (!live(anchorId)) records[anchorId] = anchor.withoutDetails()
        mergeRecords(incoming, now)
        return records[ownId]?.let { it.live && !it.isComputer } == true && live(anchorId)
    }

    /** The signed introduction is local evidence of when this computer joined. A phone
     * keeps that time alongside the actual signed record it can pass to other devices. */
    internal fun joinCloud(offered: DeviceMember, incoming: List<DeviceMember>, since: Long, now: Long): Boolean {
        val writer = counting(offered, now)
        val known = records[writer.id]
        if (known == null && records.size >= LIMIT) return false
        val stamp = Stamps.format(ClockState(since), writer.id)
        val introduced = DeviceGroup(incoming)
        val grants = writer.admissions.filter { introduced.introductionGrant(writer, it) }
        val grant = grants.firstOrNull { it.t == stamp } ?: grants.firstOrNull() ?: return false
        records[writer.id] = known?.let { if (grant.t == stamp) it.keepGrant(grant) else it }
            ?: writer.copy(added = grant, grants = emptyList(), removed = null).withoutDetails()
        cloudSince[writer.id] = since
        observe(stamp, now)
        mergeRecords(incoming, now)
        return true
    }

    internal fun cloudSignIn(id: String, now: Long, sign: (String) -> String): Long {
        val own = records[id] ?: return now
        val removal = own.removed?.let { Stamps.clock(it.t)?.millis } ?: 0
        val since = maxOf(now, removal + 1)
        val stamp = Stamps.format(ClockState(since), id)
        if (own.admissions.none { it.by == id && it.t == stamp }) {
            val proof = MemberProof(id, stamp, sign(GroupIdentity.admissionInput(id, own.kind, stamp)))
            records[id] = own.keepGrant(proof)
            observe(stamp, now)
        }
        return since
    }

    /** Whether an accepted computer has admitted [writer] again after its removal. */
    internal fun rejoins(writer: DeviceMember): Boolean {
        val removal = records[writer.id]?.takeUnless { live(it.id) }?.removed ?: return false
        return writer.admissions.any { it.t > removal.t && admits(writer, it) }
    }

    internal fun readmit(writer: DeviceMember, incoming: List<DeviceMember>, now: Long) = rejoins(writer) && mergeRecords(incoming, now)

    /** Whether these records, which one device has left in the cloud, show that it is what it says. */
    internal fun introduces(id: String): Boolean {
        val writer = records[id]?.takeIf(::valid) ?: return false
        val removal = writer.removed
        // A device that leaves may no longer have the computers that signed its details.
        if (!writer.live && removal?.by == id && ownStamp(removal) &&
            GroupIdentity.verify(writer, GroupIdentity.removalInput(id, removal.t), removal.sig)) return true
        return writer.admissions.any { introductionGrant(writer, it) } && writer.profile?.let { describes(writer, it) } == true
    }

    private fun introductionGrant(writer: DeviceMember, grant: MemberProof): Boolean {
        val signer = records[grant.by]?.takeIf { it.isComputer && valid(it) || it === writer && ownStamp(grant) }
        return signer != null && approvalStamp(grant) &&
            GroupIdentity.verify(signer, GroupIdentity.admissionInput(writer.id, writer.kind, grant.t), grant.sig)
    }

    /** True when the list changed. Nothing is taken from a sender that is no longer accepted. */
    fun merge(sender: String, incoming: List<DeviceMember>, now: Long): Boolean =
        live(sender) && mergeRecords(incoming, now)

    fun remove(id: String, by: String, now: Long, sign: (String) -> String): Boolean {
        val target = records[id]?.takeIf { live(id) } ?: return false
        if (!live(by)) return false
        val signedIn = cloudSince[id]?.let { Stamps.format(ClockState(it), id) }.orEmpty()
        val stamp = nextStamp(by, maxOf(target.membershipFloor, signedIn), now)
        records[id] = target.copy(removed = MemberProof(by, stamp, sign(GroupIdentity.removalInput(id, stamp))))
        if (id != by) keyDue = 0
        return true
    }

    /**
     * Stored values that do not count are absent. What this phone signed while its own clock was
     * ahead is signed again with the right time.
     */
    internal fun settle(own: String, now: Long, sign: (String) -> String): Boolean {
        val latest = Stamps.latest(clock, now)
        val signIns = cloudSince.values.removeAll { it > latest }
        val ahead = records.values.filter { it.ahead(latest) }
        for (old in ahead) {
            val removal = old.removed?.takeIf { !old.live && it.by == own && !Stamps.counts(it.t, latest) }
            var next = old.forgetAhead(latest)
            if (removal != null) {
                val stamp = nextStamp(own, next.membershipFloor, now)
                next = next.copy(removed = MemberProof(own, stamp, sign(GroupIdentity.removalInput(next.id, stamp))))
            } else if (next.id == own && next.added.sig.isEmpty() && next.removed == null) {
                val stamp = nextStamp(own, next.membershipFloor, now)
                next = next.keepGrant(MemberProof(own, stamp, sign(GroupIdentity.admissionInput(own, next.kind, stamp))))
            }
            if (next.added.sig.isEmpty() && next.removed == null) {
                records.remove(next.id)
                continue
            }
            records[next.id] = next
            if (next.id == own && next.profile == null) describeOwn(next, old.name.v, old.push, now, sign)
        }
        return signIns || ahead.isNotEmpty()
    }

    /** This phone's own details. A change is signed by the phone itself, so any computer can pass it on. */
    fun updateOwn(id: String, name: String, push: MemberPush?, now: Long, sign: (String) -> String): Boolean {
        val own = records[id]?.takeIf(DeviceMember::live) ?: return false
        val clean = GroupIdentity.cleanName(name) ?: own.name.v
        if (own.name.v == clean && own.push?.fcm_token == push?.fcm_token && own.push?.ticket == push?.ticket) return false
        describeOwn(own, clean, push, now, sign)
        return true
    }

    private fun describeOwn(own: DeviceMember, name: String, push: MemberPush?, now: Long, sign: (String) -> String) {
        val stamp = nextStamp(own.id, own.newest, now)
        val next = own.copy(name = Field(name, stamp), push = push, addrs = emptyList(), port = 0)
        records[own.id] = next.copy(profile = MemberProof(own.id, stamp, sign(GroupIdentity.profileInput(next, stamp))))
    }

    private fun nextStamp(by: String, newest: String, now: Long): String {
        clock = Stamps.tick(Stamps.observe(clock, newest, now), now)
        val floor = Stamps.clock(newest)?.next() ?: clock
        return Stamps.format(maxOf(clock, floor), by)
    }

    private fun observe(stamp: String, now: Long) {
        clock = Stamps.observe(clock, stamp, now)
    }

    private fun mergeRecords(incoming: List<DeviceMember>, now: Long): Boolean {
        val latest = Stamps.latest(clock, now)
        val batch = incoming.take(MAX_BATCH).filter(::valid).map { it.forgetAhead(latest) }
        var changed = false
        // Each pass can establish another accepted computer; the order on the wire is irrelevant.
        do {
            var advanced = false
            for (offered in batch) {
                val known = records[offered.id]
                if (known == null && records.size >= LIMIT) continue
                val usable = offered.admissions.filter { grant ->
                    known?.admissions.orEmpty().none { it.by == grant.by && it.t >= grant.t } && admits(offered, grant)
                }
                for (grant in usable) {
                    observe(grant.t, now)
                    records[offered.id] = records[offered.id]?.keepGrant(grant)
                        ?: offered.copy(added = grant, grants = emptyList(), removed = null).withoutDetails()
                    advanced = true
                }
            }
            changed = changed || advanced
        } while (advanced)
        for (offered in batch) {
            val known = records[offered.id] ?: continue
            val removal = offered.removed?.takeIf { (known.removed == null || known.removed.t < it.t) && removes(offered.id, it) }
            val details = offered.profile?.takeIf { (known.profile == null || known.profile.t < it.t) && describes(offered, it) }
            var next = known
            if (removal != null) {
                observe(removal.t, now)
                next = next.copy(removed = removal)
            }
            if (details != null) {
                observe(details.t, now)
                next = next.copy(os = offered.os, name = offered.name, addrs = offered.addrs, port = offered.port,
                    push = offered.push, profile = details)
            }
            if (next != known) {
                val wasLive = live(offered.id)
                records[offered.id] = next
                changed = true
                // Whoever removes another device makes the new key. A device that leaves does not.
                if (wasLive && !live(offered.id) && next.removed?.by != offered.id) keyDue = minOf(keyDue ?: now, now)
            }
        }
        return changed
    }

    private fun admits(offered: DeviceMember, grant: MemberProof): Boolean {
        val signer = records[grant.by]?.takeIf { live(it.id) && it.isComputer } ?: return false
        return grant.by != offered.id && approvalStamp(grant) &&
            GroupIdentity.verify(signer, GroupIdentity.admissionInput(offered.id, offered.kind, grant.t), grant.sig)
    }

    private fun removes(id: String, removal: MemberProof): Boolean {
        val signer = records[removal.by] ?: return false
        return ownStamp(removal) && (live(signer.id) || signer.activeAt(removal.t)) &&
            GroupIdentity.verify(signer, GroupIdentity.removalInput(id, removal.t), removal.sig)
    }

    private fun describes(offered: DeviceMember, profile: MemberProof): Boolean {
        val signer = if (profile.by == offered.id) offered else records[profile.by]?.takeIf(DeviceMember::isComputer)
        return signer != null && offered.addrs.size <= 8 && offered.port in 0..65535 && offered.name.t == profile.t &&
            GroupIdentity.cleanName(offered.name.v) == offered.name.v && offered.push?.valid != false &&
            ownStamp(profile) && (live(signer.id) || signer.activeAt(profile.t)) &&
            GroupIdentity.verify(signer, GroupIdentity.profileInput(offered, profile.t), profile.sig)
    }

    companion object {
        const val LIMIT = 128
        private const val MAX_BATCH = 1024
        private val COMPUTERS = setOf("windows", "macos", "linux")
        private val PHONES = setOf("android", "ios")

        private fun ownStamp(proof: MemberProof) = approvalStamp(proof) && proof.t.regionMatches(18, proof.by, 0, 16)

        /** A computer that takes over an approval keeps the stamp of the one that gave it. */
        private fun approvalStamp(proof: MemberProof) = isHex(proof.by, 64) && Stamps.valid(proof.t)

        private fun valid(member: DeviceMember): Boolean {
            val os = when (member.kind) {
                DeviceMember.COMPUTER -> COMPUTERS
                DeviceMember.PHONE -> PHONES
                else -> return false
            }
            return member.os in os && approvalStamp(member.added) && GroupIdentity.validKey(member)
        }
    }
}

/**
 * The devices as one of them keeps them: its own id, every record and its clock. [waiting] are the
 * computers added here that have not admitted this phone yet.
 */
@Serializable data class DeviceList(
    val own: String,
    val records: List<DeviceMember>,
    val clock: ClockState = ClockState(),
    val waiting: Set<String> = emptySet(),
    val cloudSince: Map<String, Long> = emptyMap(),
    val accounts: Map<String, Field<String?>> = emptyMap(),
    val hub: GroupHubKey? = null,
    val retired: RetiredKey? = null,
) {
    val ownRecord: DeviceMember? get() = records.firstOrNull { it.id == own }
    val devices: List<DeviceMember> get() = records.filter { it.live || cloudLive(it, cloudSince[it.id]) }
    val computers: List<DeviceMember> get() = devices.filter(DeviceMember::isComputer)
    /** Computers that know this phone, so that it can connect to them. */
    val reachable: List<DeviceMember> get() = if (ownRecord?.admitted == true) computers.filter { it.id !in waiting && !setAside(it.id) } else emptyList()
    val digest: String by lazy { DeviceGroup(records).digest() }

    /** Removed devices do not count: a device that joined later never hears of their entries. */
    val accountsDigest: String get() = sha256Hex(accounts.toSortedMap().entries
        .filter { (id, _) -> records.any { it.id == id && it.live } }
        .joinToString("") { (id, field) -> "$id ${field.t}\n" }.toByteArray())
    val groupAccount: String? get() = accounts.toSortedMap().entries
        .filter { (id, field) -> field.v != null && validAccount(id, field) && records.any { it.id == id && it.live } }
        .minByOrNull { it.value.t }?.value?.v

    /** True if the incoming group uses a different Google account from this group. */
    fun pairingConflicts(
        incomingMembers: List<DeviceMember>,
        incomingAccounts: Map<String, Field<String?>>,
        anchorId: String,
    ): Boolean {
        val own = groupAccount ?: return false
        val incoming = incomingAccounts.toSortedMap().entries
            .filter { (id, field) ->
                field.v != null && validAccount(id, field) &&
                    (id == anchorId || incomingMembers.any { it.id == id && it.live })
            }
            .minByOrNull { it.value.t }?.value?.v ?: return false
        return incoming != own
    }

    fun setAside(id: String): Boolean = groupAccount?.let { group ->
        listOf(own, id).any { accounts[it]?.v?.let { account -> account != group } == true }
    } ?: false

    fun cloudWith(id: String): Boolean = !setAside(id) && accounts[own]?.v?.let { it == accounts[id]?.v } == true

    fun account(value: String?, now: Long): DeviceList =
        if (accounts[own]?.v == value) this else sayAccount(value, now)

    private fun sayAccount(value: String?, now: Long): DeviceList {
        val next = Stamps.tick(accounts[own]?.let { Stamps.observe(clock, it.t, now) } ?: clock, now)
        return copy(clock = next, accounts = accounts + (own to Field(value, Stamps.format(next, own))))
    }

    /** A key that a removed device still knows is not passed on. */
    fun exchange(id: String) = MemberList(records, accounts,
        hub.takeIf { !awaitsKey && !setAside(id) && ownRecord?.live == true && records.any { it.id == id && it.live } })

    fun latest(now: Long) = Stamps.latest(clock, now)

    /** Whether a removed device still knows the current key. */
    val awaitsKey: Boolean get() = hub != null && retired != null && hub.name <= retired.name

    /** How long until this phone makes the new key itself, unless it arrives. Null when none is due. */
    fun keyDueIn(now: Long): Long? =
        if (retired != null && awaitsKey) (KEY_WAIT_MS - abs(now - retired.since)).coerceAtLeast(0) else null

    /** Makes a key if there is none that removed devices do not know, unless its number does not count yet. */
    fun renewKey(now: Long): DeviceList = if (hub == null || awaitsKey) keep(GroupHubKey.newAfter(hub), now) else this

    /** This list with [key] if that is later than the current one and counts. */
    fun keep(key: GroupHubKey, now: Long): DeviceList =
        if (key.name > hub?.name.orEmpty() && key.bytes() != null && key.counts(latest(now))) copy(hub = key, retired = null) else this

    /** The hub told the time. Only this turns the own clock back, by more than [tolerance]. */
    fun correctClock(now: Long, tolerance: Long, sign: (String) -> String): DeviceList =
        (if (clock.millis > now + tolerance) copy(clock = ClockState(now)) else this).settle(now, sign)

    /**
     * Stored values that do not count are absent. What this phone said itself while its own clock
     * was ahead, it says again with the right time.
     */
    fun settle(now: Long, sign: (String) -> String): DeviceList {
        val latest = latest(now)
        val group = group()
        val settled = if (group.settle(own, now, sign)) with(group) else this
        val counting = if (settled.hub?.counts(latest) == false) settled.copy(hub = null, retired = null) else settled
        val kept = counting.accounts.filterValues { Stamps.counts(it.t, latest) }
        if (kept.size == accounts.size) return counting
        val next = counting.copy(accounts = kept)
        return if (own in kept || own !in accounts) next else next.sayAccount(accounts.getValue(own).v, now)
    }

    fun mergeExchange(sender: String, exchange: MemberList, now: Long): DeviceList {
        val group = group()
        val merged = if (group.merge(sender, exchange.members, now)) with(group) else this
        return merged.mergeMetadata(sender, exchange.accounts, exchange.hub, now)
    }

    fun mergeMetadata(sender: String, incoming: Map<String, Field<String?>>, key: GroupHubKey?, now: Long): DeviceList {
        val accepted = records.filter { it.live }.mapTo(HashSet()) { it.id }
        if (sender !in accepted || own !in accepted) return this
        val latest = latest(now)
        var nextClock = clock
        val changed = incoming.filter { (id, field) ->
            id != own && id in accepted && validAccount(id, field) && Stamps.counts(field.t, latest) &&
                field.t > accounts[id]?.t.orEmpty()
        }
        changed.values.forEach { nextClock = Stamps.observe(nextClock, it.t, now) }
        val next = if (changed.isEmpty()) this else copy(clock = nextClock, accounts = accounts + changed)
        return if (!next.setAside(sender) && key != null) next.keep(key, now) else next
    }

    fun computer(id: String?): DeviceMember? = computers.firstOrNull { it.id == id }
    fun encode(): ByteArray = groupJson.encodeToString(serializer(), this).toByteArray()
    override fun toString() = "DeviceList(devices=${records.size})"

    fun group() = DeviceGroup(records, clock, cloudSince)
    fun with(group: DeviceGroup) = copy(records = group.snapshot(), clock = group.clock, cloudSince = group.signIns(),
        retired = if (group.keyDue == null || hub == null) retired
            else RetiredKey(hub.name, minOf(group.keyDue!!, retired?.since?.takeIf { awaitsKey } ?: Long.MAX_VALUE)))

    companion object {
        /** How long to wait for the new key after a removal before making it here. */
        private const val KEY_WAIT_MS = 3_600_000L

        /** A phone without a computer, which it can then add or be added by. */
        fun start(key: String, name: String, push: MemberPush?, now: Long, sign: (String) -> String): DeviceList {
            val id = GroupIdentity.id(GroupIdentity.decode(key))
            val stamp = Stamps.format(ClockState(now), id)
            val proof = MemberProof(id, stamp, sign(GroupIdentity.admissionInput(id, DeviceMember.PHONE, stamp)))
            val group = DeviceGroup(listOf(DeviceMember(id, DeviceMember.PHONE, "android", key, Field("", stamp), added = proof)), ClockState(now))
            group.updateOwn(id, GroupIdentity.cleanName(name) ?: "Phone", push, now, sign)
            return DeviceList(id, emptyList()).with(group)
        }

        fun decode(bytes: ByteArray): DeviceList? =
            runCatching { groupJson.decodeFromString(serializer(), bytes.toString(Charsets.UTF_8)) }.getOrNull()
    }
}

/** Same-millisecond removals beat the admission's zero counter according to the full stamp. */
private fun cloudLive(member: DeviceMember, since: Long?) = since != null &&
    Stamps.format(ClockState(since), member.id) > member.removed?.t.orEmpty()

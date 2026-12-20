package dev.cloudwind.core

import java.io.ByteArrayInputStream
import java.security.KeyFactory
import java.security.MessageDigest
import java.security.PublicKey
import java.security.Signature
import java.security.cert.CertificateFactory
import java.security.interfaces.ECPublicKey
import java.security.spec.ECGenParameterSpec
import java.security.spec.ECParameterSpec
import java.security.spec.X509EncodedKeySpec
import java.util.Base64
import kotlinx.serialization.Serializable

@Serializable data class MemberAddition(val by: String, val t: String, val sig: String)
@Serializable data class MemberRemoval(val by: String, val t: String)

@Serializable data class DeviceMember(
    val id: String,
    val kind: String,
    val os: String,
    val key: String,
    val name: Field<String>,
    val addrs: List<String> = emptyList(),
    val port: Int = 0,
    val push: LanPushRegistration? = null,
    val added: MemberAddition,
    val removed: MemberRemoval? = null,
) {
    val active: Boolean get() = removed == null || added.t > removed.t
    val newest: String get() = maxOf(name.t, added.t, removed?.t.orEmpty())
    override fun toString() = "DeviceMember(kind=$kind, active=$active)"
}

@Serializable data class MemberList(val members: List<DeviceMember>)

object GroupIdentity {
    fun id(bytes: ByteArray) = Crypto.hex(MessageDigest.getInstance("SHA-256").digest(bytes))
    fun encode(bytes: ByteArray): String = Base64.getEncoder().encodeToString(bytes)
    fun decode(value: String): ByteArray = Base64.getDecoder().decode(value)
    fun memberMessage(member: DeviceMember) = "slipstream-member/1\n${member.id}\n${member.kind}\n${member.added.t}"
    fun sessionMessage(server: String, client: String, nonce: String) = "slipstream-session/1\n$server\n$client\n$nonce"

    private val p256: ECParameterSpec by lazy {
        java.security.AlgorithmParameters.getInstance("EC").apply { init(ECGenParameterSpec("secp256r1")) }
            .getParameterSpec(ECParameterSpec::class.java)
    }

    fun publicKey(member: DeviceMember): PublicKey? = runCatching {
        val bytes = decode(member.key)
        require(id(bytes) == member.id)
        val key = when (member.kind) {
            "computer" -> CertificateFactory.getInstance("X.509").generateCertificate(ByteArrayInputStream(bytes)).publicKey
            "phone" -> KeyFactory.getInstance("EC").generatePublic(X509EncodedKeySpec(bytes))
            else -> error("Unknown device kind")
        } as ECPublicKey
        val params = key.params
        require(params.curve == p256.curve && params.generator == p256.generator &&
            params.order == p256.order && params.cofactor == p256.cofactor)
        key
    }.getOrNull()

    fun verify(record: DeviceMember, adder: DeviceMember): Boolean {
        if (adder.kind != "computer" || record.added.by != adder.id || publicKey(record) == null) return false
        val key = publicKey(adder) ?: return false
        return runCatching {
            Signature.getInstance("SHA256withECDSA").apply {
                initVerify(key)
                update(memberMessage(record).toByteArray(Charsets.UTF_8))
            }.verify(decode(record.added.sig))
        }.getOrDefault(false)
    }
}

/** Callers serialize mutations and persist the returned records as one list. */
class DeviceGroup(records: List<DeviceMember> = emptyList()) {
    private val records = records.associateByTo(sortedMapOf(), DeviceMember::id)
    operator fun get(id: String) = records[id]
    fun snapshot() = records.values.toList()
    fun digest(): String = GroupIdentity.id(snapshot().joinToString("\n") { "${it.id} ${it.newest}" }.toByteArray())

    fun join(anchorId: String, ownId: String, incoming: List<DeviceMember>): Boolean {
        val supplied = incoming.associateBy(DeviceMember::id)
        if (supplied.size != incoming.size) return false
        val anchor = supplied[anchorId]?.takeIf { it.active && it.kind == "computer" } ?: return false
        if (GroupIdentity.publicKey(anchor) == null) return false
        val own = supplied[ownId]?.takeIf { it.active && it.kind == "phone" } ?: return false
        val ownAdder = supplied[own.added.by] ?: return false
        if (!ownAdder.active || !GroupIdentity.verify(own, ownAdder)) return false
        for (record in incoming) {
            val adder = supplied[record.added.by] ?: continue
            if (validStamps(record) && GroupIdentity.verify(record, adder)) apply(record, anchorId)
        }
        return records[ownId]?.active == true && records[anchorId]?.active == true
    }

    fun merge(sender: String, incoming: List<DeviceMember>): Boolean {
        if (records[sender]?.active != true) return false
        val accepted = records.filterValues { it.active && it.kind == "computer" }
        val verified = incoming.filter { record ->
            if (!validStamps(record)) return@filter false
            val adder = accepted[record.added.by]
            // An old, already verified addition may carry a newer tombstone after its signer left.
            if (adder == null) records[record.id]?.let { it.key == record.key && it.added == record.added } == true
            else GroupIdentity.verify(record, adder)
        }
        var changed = false
        for (record in verified) changed = apply(record, sender) || changed
        return changed
    }

    fun remove(id: String, by: String, stamp: String): Boolean {
        val target = records[id] ?: return false
        if (records[by]?.active != true || stamp <= target.added.t) return false
        return apply(target.copy(removed = MemberRemoval(by, stamp)), by)
    }

    fun updateSelf(record: DeviceMember): Boolean = apply(record, record.id)

    private fun validStamps(record: DeviceMember) = listOfNotNull(record.name.t, record.added.t, record.removed?.t)
        .all(LibraryClock.stampPattern::matches)

    private fun apply(record: DeviceMember, sender: String): Boolean {
        val previous = records[record.id]
        val result = if (previous == null) record else {
            val acceptDetails = sender == record.id || record.name.t > previous.name.t
            val addition = when {
                record.added.t > previous.added.t -> record.added
                record.added.t == previous.added.t && record.added.by != previous.added.by &&
                    (records[previous.added.by]?.active == false || previous.added.by == sender) -> record.added
                else -> previous.added
            }
            previous.copy(
                name = newer(previous.name, record.name)!!,
                added = addition,
                removed = listOfNotNull(previous.removed, record.removed).maxWithOrNull(compareBy(MemberRemoval::t, MemberRemoval::by)),
                addrs = if (acceptDetails) record.addrs else previous.addrs,
                port = if (acceptDetails) record.port else previous.port,
                push = if (acceptDetails) record.push else previous.push,
            )
        }
        if (result == previous) return false
        records[record.id] = result
        return true
    }
}

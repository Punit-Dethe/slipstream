package dev.cloudwind.app

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import dev.cloudwind.core.DeviceGroup
import dev.cloudwind.core.DeviceMember
import dev.cloudwind.core.Field
import dev.cloudwind.core.GroupIdentity
import dev.cloudwind.core.LanClient
import dev.cloudwind.core.LanPairReply
import dev.cloudwind.core.LanRevoked
import dev.cloudwind.core.LibraryClock
import dev.cloudwind.core.MemberList
import dev.cloudwind.core.exchangeMembers
import dev.cloudwind.core.libraryJson
import java.io.IOException
import java.security.KeyPairGenerator
import java.security.KeyStore
import java.security.PrivateKey
import java.security.Signature
import java.security.spec.ECGenParameterSpec
import kotlinx.serialization.Serializable

internal object YourDevices {
    private const val KEY_ALIAS = "slipstream_device_v1"
    private val lock = Any()

    @Serializable data class Stored(val own: String, val records: List<DeviceMember>) {
        override fun toString() = "Stored(devices=${records.size})"
    }

    fun publicKey(): String = synchronized(lock) {
        val ks = keyStore()
        val existing = ks.getCertificate(KEY_ALIAS)?.publicKey
        val public = existing ?: KeyPairGenerator.getInstance(KeyProperties.KEY_ALGORITHM_EC, "AndroidKeyStore").run {
            initialize(KeyGenParameterSpec.Builder(KEY_ALIAS, KeyProperties.PURPOSE_SIGN)
                .setAlgorithmParameterSpec(ECGenParameterSpec("secp256r1"))
                .setDigests(KeyProperties.DIGEST_SHA256)
                .build())
            generateKeyPair().public
        }
        GroupIdentity.encode(public.encoded)
    }

    fun sign(message: ByteArray): ByteArray = Signature.getInstance("SHA256withECDSA").run {
        val key = keyStore().getKey(KEY_ALIAS, null) as? PrivateKey ?: throw IOException("Device key unavailable")
        initSign(key)
        update(message)
        sign()
    }

    fun load(ctx: Context): Stored? = synchronized(lock) {
        SecureStore(ctx).loadGroup()?.let { bytes ->
            runCatching { libraryJson.decodeFromString(Stored.serializer(), bytes.toString(Charsets.UTF_8)) }.getOrNull()
        }
    }

    fun join(ctx: Context, pin: String, key: String, reply: LanPairReply): Boolean = synchronized(lock) {
        val record = reply.member ?: return false
        val own = GroupIdentity.id(GroupIdentity.decode(key))
        if (record.id != own) throw IOException("Invalid device enrollment")
        val group = DeviceGroup(load(ctx)?.records.orEmpty())
        if (!group.join(pin, own, reply.members.filterNot { it.id == own } + record)) {
            throw IOException("Invalid device list")
        }
        save(ctx, Stored(own, group.snapshot()))
        true
    }

    fun merge(ctx: Context, sender: String, list: List<DeviceMember>, expectedOwn: String) = synchronized(lock) {
        val state = load(ctx)?.takeIf { it.own == expectedOwn } ?: return@synchronized
        val group = DeviceGroup(state.records)
        if (group.merge(sender, list)) {
            if (group[state.own]?.active != true) throw LanRevoked()
            save(ctx, state.copy(records = group.snapshot()))
        }
    }

    fun updateLocal(ctx: Context): Stored? = synchronized(lock) {
        val state = load(ctx) ?: return null
        val group = DeviceGroup(state.records)
        val own = group[state.own] ?: return null
        val push = SlipstreamPush.desiredRegistration(ctx)
        val name = Settings(ctx).effectiveDeviceName()
        if (own.push == push && own.name.v == name) return state
        val stamp = nextStamp(state)
        group.updateSelf(own.copy(name = Field(name, stamp), push = push))
        state.copy(records = group.snapshot()).also { save(ctx, it) }
    }

    fun markRemoved(ctx: Context, id: String): Stored? = synchronized(lock) {
        val state = load(ctx) ?: return null
        val group = DeviceGroup(state.records)
        if (!group.remove(id, state.own, nextStamp(state))) return null
        state.copy(records = group.snapshot()).also { save(ctx, it) }
    }

    fun exchange(ctx: Context, client: LanClient, digest: String? = null) {
        val computer = client.computerId ?: return
        val state = updateLocal(ctx) ?: return
        if (digest != null && DeviceGroup(state.records).digest() == digest) return
        val incoming = client.exchangeMembers(state.records)
        merge(ctx, computer, incoming, state.own)
    }

    fun clear(ctx: Context) = synchronized(lock) { SecureStore(ctx).clear() }

    private fun nextStamp(state: Stored): String {
        val now = System.currentTimeMillis()
        return LibraryClock(state.own).run {
            state.records.forEach { observe(it.newest, now) }
            next(now)
        }
    }

    private fun save(ctx: Context, state: Stored) {
        val bytes = libraryJson.encodeToString(Stored.serializer(), state).toByteArray()
        if (!SecureStore(ctx).saveGroup(bytes)) throw IOException("Could not save your devices")
        DataChangeBus.notifyShelfChanged()
    }

    private fun keyStore() = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
}

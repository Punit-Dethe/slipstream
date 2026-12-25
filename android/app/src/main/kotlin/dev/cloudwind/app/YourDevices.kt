package dev.cloudwind.app

import dev.cloudwind.core.Explained
import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import dev.cloudwind.core.DeviceGroup
import dev.cloudwind.core.DeviceKeeper
import dev.cloudwind.core.DeviceList
import dev.cloudwind.core.DeviceMember
import dev.cloudwind.core.GroupIdentity
import dev.cloudwind.core.GroupHubKey
import dev.cloudwind.core.MemberList
import dev.cloudwind.core.LanClient
import dev.cloudwind.core.LanPairConflict
import dev.cloudwind.core.LanPairReply
import dev.cloudwind.core.Stamps
import dev.cloudwind.core.LanRevoked
import dev.cloudwind.core.exchangeMembers
import java.io.IOException
import java.security.KeyPairGenerator
import java.security.KeyStore
import java.security.PrivateKey
import java.security.Signature
import java.security.spec.ECGenParameterSpec
import java.util.concurrent.ConcurrentHashMap

/**
 * The user's devices as this phone knows them (docs/DEVICE_GROUP.md), and the phone's own key. The
 * list is kept encrypted, the private key never leaves the Android Keystore.
 */
internal object YourDevices {
    private const val KEY_ALIAS = "slipstream_device_v1"
    private val lock = Any()
    private val joining = Any()

    @Volatile private var known: DeviceList? = null
    /** What each computer had, by its id, when the lists were last compared. */
    private val told = ConcurrentHashMap<String, String>()

    fun current(ctx: Context): DeviceList? = known ?: synchronized(lock) {
        known ?: SecureStore(ctx).loadGroup()
            ?.let(DeviceList::decode)
            ?.let { stored ->
                // The time may have been set, or something was stored that does not count.
                val settled = runCatching { stored.settle(HubClock.now(), ::sign) }.getOrDefault(stored)
                if (settled !== stored) SecureStore(ctx).saveGroup(settled.encode())
                settled
            }
            ?.also { known = it }
    }

    /** The key is made once and kept, also after leaving, so this phone stays the same device. */
    fun publicKey(): String = synchronized(lock) {
        val public = keyStore().getCertificate(KEY_ALIAS)?.publicKey
            ?: KeyPairGenerator.getInstance(KeyProperties.KEY_ALGORITHM_EC, "AndroidKeyStore").run {
                initialize(
                    KeyGenParameterSpec.Builder(KEY_ALIAS, KeyProperties.PURPOSE_SIGN)
                        .setAlgorithmParameterSpec(ECGenParameterSpec("secp256r1"))
                        .setDigests(KeyProperties.DIGEST_SHA256)
                        .build(),
                )
                generateKeyPair().public
            }
        GroupIdentity.encode(public.encoded)
    }

    fun sign(text: String): String {
        val key = keyStore().getKey(KEY_ALIAS, null) as? PrivateKey ?: throw IOException("The key of this phone is unavailable")
        return GroupIdentity.encode(
            Signature.getInstance("SHA256withECDSA").run {
                initSign(key)
                update(text.toByteArray())
                sign()
            },
        )
    }

    private fun keyStore() = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }

    // ==================== Joining ====================

    /**
     * Takes the list from a computer whose certificate was verified against [pin]. Doing it again
     * with the same reply changes nothing, so a lost reply or a crash cannot leave the phone between
     * two states. False when the computer only has the older protocol.
     */
    fun join(ctx: Context, pin: String, key: String, reply: LanPairReply): Boolean {
        val record = reply.member ?: return false
        val own = GroupIdentity.id(GroupIdentity.decode(key))
        if (record.id != own) throw IOException("Invalid device enrollment")
        synchronized(lock) {
            val before = current(ctx)?.takeIf { it.own == own }
            val anchor = pin.lowercase()
            if (before != null && before.pairingConflicts(reply.members, reply.accounts, anchor)) {
                throw LanPairConflict()
            }
            val group = before?.group() ?: DeviceGroup()
            val offered = reply.members.filterNot { it.id == own } + record
            if (!group.join(anchor, own, offered, HubClock.now())) {
                val early = !Stamps.counts(record.added.t, Stamps.latest(group.clock, HubClock.now()))
                throw if (early) Explained(WRONG_TIME) else IOException("Invalid device list")
            }
            val joined = (before ?: DeviceList(own, emptyList())).with(group)
                .mergeMetadata(anchor, reply.accounts, reply.hub, HubClock.now())
            save(ctx, joined.copy(waiting = joined.waiting - anchor))
        }
        finishJoining(ctx)
        return true
    }

    /** A phone that signs in to the cloud without having a computer begins its own list. */
    fun begin(ctx: Context) {
        synchronized(lock) {
            if (current(ctx) == null) {
                SecureStore(ctx).loadPairing()?.let {
                    throw Explained("Couldn't sign in yet. Update Slipstream on ${it.pcName ?: "your computer"} first, then try again with both on the same Wi-Fi.")
                }
                save(ctx, DeviceList.start(publicKey(), Settings(ctx).effectiveDeviceName(), null, HubClock.now(), ::sign))
            }
        }
        finishJoining(ctx)
    }

    /**
     * Moves the collections of an earlier single-computer pairing into the shared ones, then forgets
     * that pairing. Runs again after an interruption, because each step can be repeated.
     */
    fun finishJoining(ctx: Context) = synchronized(joining) {
        val state = current(ctx) ?: return@synchronized
        val secure = SecureStore(ctx)
        val settings = Settings(ctx)
        val db = ShelfDb(ctx)
        val earlier = secure.loadPairing()?.lanFingerprint?.lowercase() ?: settings.earlierComputer
        if (!db.library.active || earlier != null) {
            db.joinLibrary(state.own, earlier)
            earlier?.let { OutboxStore(ctx).assignOwner(it) }
            settings.earlierComputer = null
            secure.clearLegacyPairing()
        }
        SlipstreamPush.onJoined(ctx, state.own)
        db.library.mirrorSource?.let { if (state.computer(it) == null) db.library.mirrorSourceGone() }
    }

    // ==================== The list ====================

    /** Merges what [sender] has. Throws when that shows that this phone was removed. */
    fun merge(ctx: Context, sender: String, incoming: MemberList) {
        change(ctx) { it.mergeExchange(sender, incoming, HubClock.now()) }
    }

    fun account(ctx: Context, digest: String?) {
        change(ctx) { it.account(digest, HubClock.now()) }
    }

    fun keepKey(ctx: Context, key: GroupHubKey) {
        change(ctx) { if (it.setAside(it.own)) it else it.keep(key, HubClock.now()) }
    }

    /** Makes a key that removed devices do not know. False when they still know the current one. */
    fun renewKey(ctx: Context): Boolean {
        change(ctx) { if (it.setAside(it.own)) it else it.renewKey(HubClock.now()) }
        return current(ctx)?.awaitsKey != true
    }

    private fun DeviceList.revision() = "$digest/$accountsDigest/${hub?.name.orEmpty()}"

    /** Puts the current name and push registration into the own record. */
    fun refreshOwn(ctx: Context): DeviceList? {
        val state = current(ctx) ?: return null
        val own = state.ownRecord ?: return state
        val push = SlipstreamPush.memberPush(ctx, own.push)
        val name = Settings(ctx).effectiveDeviceName()
        change(ctx) { list -> list.edit { it.updateOwn(state.own, name, push, HubClock.now(), ::sign) } }
        return current(ctx)
    }

    fun correctClock(ctx: Context, now: Long, tolerance: Long) {
        change(ctx) { it.correctClock(now, tolerance, ::sign) }
    }

    /** Removes a device for all of them, or this phone itself. The others learn it from the signed record. */
    fun remove(ctx: Context, id: String, tell: (DeviceList) -> Unit = {}): DeviceList? {
        var removed: DeviceList? = null
        synchronized(lock) {
            val state = current(ctx) ?: return null
            val group = state.group()
            if (!group.remove(id, state.own, HubClock.now(), ::sign)) return null
            removed = state.with(group)
            tell(removed!!)
            // Leaving is not stored: until the others are told, only the records of this call know it.
            if (id != state.own) save(ctx, removed!!)
        }
        if (id != removed!!.own) forget(ctx, setOf(id))
        return removed
    }

    /** Compares the lists with one computer, unless both are known to be the same. */
    fun exchange(ctx: Context, client: LanClient) {
        val id = client.computerId ?: return
        val state = refreshOwn(ctx) ?: return
        val remote = client.remoteMetadata
        val matching = remote != null && remote.members == state.digest && remote.accounts == state.accountsDigest && remote.hub == state.hub?.name
        if (told[id] != state.revision() && !matching) merge(ctx, id, client.exchangeMembers(state.exchange(id)))
        told[id] = current(ctx)?.revision() ?: return
        SlipstreamPush.onDevicesTold(ctx, current(ctx)?.ownRecord?.push)
    }

    fun isTold(id: String, state: DeviceList) = told[id] == state.revision()
    fun forgetTold(id: String) { told.remove(id) }

    /** Ends the membership on this phone. Everything the user has here stays. */
    fun clear(ctx: Context, removalMillis: Long = 0) {
        synchronized(lock) {
            known = null
            told.clear()
            SecureStore(ctx).clearAfterRemoval(removalMillis)
        }
        DataChangeBus.notifyDevicesChanged()
    }

    private fun DeviceList.edit(change: (DeviceGroup) -> Boolean): DeviceList {
        val group = group()
        return if (change(group)) with(group) else this
    }

    /** The list for the cloud, which exchanges it with devices that signed in to the same account. */
    fun keeper(ctx: Context) = object : DeviceKeeper {
        override val list get() = current(ctx)
        override fun change(edit: (DeviceList) -> DeviceList) = this@YourDevices.change(ctx, edit)
        override fun sign(text: String) = this@YourDevices.sign(text)
    }

    private fun change(ctx: Context, edit: (DeviceList) -> DeviceList) {
        val (before, after) = synchronized(lock) {
            val state = current(ctx) ?: return
            val next = edit(state)
            if (next === state) return
            if (next.ownRecord?.live != true) {
                val removal = next.ownRecord?.removed?.let { Stamps.clock(it.t)?.millis } ?: 0
                throw LanRevoked(removed = true, removalMillis = removal)
            }
            save(ctx, next)
            state to next
        }
        forget(ctx, before.computers.mapTo(HashSet()) { it.id } - after.computers.mapTo(HashSet()) { it.id })
        after.computers.filter { after.setAside(it.id) && !before.setAside(it.id) }.forEach { DeviceLinks.drop(it.id) }
    }

    /** These computers are no longer among the devices. */
    private fun forget(ctx: Context, ids: Set<String>) {
        if (ids.isEmpty()) return
        val library = ShelfDb(ctx).library
        for (id in ids) {
            told.remove(id)
            DeviceLinks.drop(id)
            OutboxStore(ctx).forgetOwner(ctx, id)
            if (library.mirrorSource == id) library.mirrorSourceGone()
            library.forgetPeer(id)
        }
    }

    private fun save(ctx: Context, state: DeviceList) {
        if (!SecureStore(ctx).saveGroup(state.encode())) {
            throw IOException("Couldn't save your devices")
        }
        known = state
        Settings(ctx).apply {
            pcName = state.computers.let { if (it.size == 1) it.single().name.v else if (it.isEmpty()) null else SEVERAL }
            pcMultiCategory = true
            revokedByPc = false
            revokedPcName = null
        }
        DataChangeBus.notifyDevicesChanged()
    }

    /** Stands where texts otherwise name the paired computer. */
    const val SEVERAL = "your computers"
    private const val WRONG_TIME = "The date is wrong on this phone or on the computer. Correct it, then try again."
}

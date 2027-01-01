package dev.cloudwind.app

import android.content.Context
import android.content.SharedPreferences
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import dev.cloudwind.core.Pairing
import dev.cloudwind.core.groupAccountId
import dev.cloudwind.core.lanAuthToken
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * Keeps LAN pairing credentials, the devices and the cloud account encrypted with an Android Keystore key.
 */
class SecureStore(context: Context) {
    private val sp = context.applicationContext.getSharedPreferences("cloudwind_secure", Context.MODE_PRIVATE)

    private fun wrapKey(): SecretKey {
        val ks = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
        (ks.getKey(ALIAS, null) as? SecretKey)?.let { return it }
        val gen = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore")
        gen.init(
            KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build(),
        )
        return gen.generateKey()
    }

    private fun SharedPreferences.Editor.putEncrypted(name: String, bytes: ByteArray) {
        putString(name, encrypt(bytes))
    }

    private fun get(name: String): ByteArray? = sp.getString(name, null)?.let(::decrypt)

    internal fun encrypt(bytes: ByteArray): String {
        val c = Cipher.getInstance("AES/GCM/NoPadding")
        c.init(Cipher.ENCRYPT_MODE, wrapKey())
        return Base64.encodeToString(c.iv + c.doFinal(bytes), Base64.NO_WRAP)
    }

    internal fun decrypt(sealed: String): ByteArray? {
        return try {
            val blob = Base64.decode(sealed, Base64.NO_WRAP)
            val c = Cipher.getInstance("AES/GCM/NoPadding")
            c.init(Cipher.DECRYPT_MODE, wrapKey(), GCMParameterSpec(128, blob, 0, 12))
            c.doFinal(blob, 12, blob.size - 12)
        } catch (e: Exception) {
            null // wrapping key lost (e.g. restored to a new phone): treat as unpaired
        }
    }

    private fun SharedPreferences.Editor.putOptional(name: String, value: String?) {
        if (value == null) remove(name) else putEncrypted(name, value.toByteArray())
    }

    fun savePairing(p: Pairing) {
        sp.edit().apply {
            putOptional("lan_fp", p.lanFingerprint)
            putOptional("lan_port", p.lanPort?.toString())
            putOptional("pair_token", p.pairToken)
            putOptional("device_id", p.deviceId)
            putOptional("lan_token", p.lanToken ?: p.effectiveLanToken().takeIf { p.pairToken == null })
            putOptional("pc_name", p.pcName)
            putOptional("lan_addrs", p.lanAddrs.takeIf { it.isNotEmpty() }?.joinToString("\n"))
        }.apply()
    }

    /** Fast checks for stored credentials without decrypting them. */
    fun hasPairing(): Boolean = hasGroup() || sp.contains("lan_fp") && sp.contains("lan_port") && (sp.contains("pair_token") || sp.contains("lan_token"))

    fun hasGroup(): Boolean = sp.contains("device_group")
    internal fun loadGroup(): ByteArray? = get("device_group")
    internal fun saveGroup(value: ByteArray): Boolean = sp.edit().apply { putEncrypted("device_group", value) }.commit()

    /** The Google account whose Drive has the collections: its id there and its address. */
    fun hasCloud(): Boolean = sp.contains("cloud_account")
    internal fun loadCloud(): Pair<String, String>? = get("cloud_account")?.toString(Charsets.UTF_8)?.split('\n')?.takeIf { it.size == 2 }?.let { it[0] to it[1] }
    internal fun saveCloud(account: Pair<String, String>?): Boolean =
        sp.edit().apply {
            putOptional("cloud_account", account?.let { "${it.first}\n${it.second}" })
            if (account != null) putEncrypted("last_cloud_account", "${account.first}\n${account.second}".toByteArray())
            remove("cloud_paused")
        }.commit()

    internal fun pendingCloudDeletion(): Boolean? =
        if (sp.contains("cloud_delete_sign_out")) sp.getBoolean("cloud_delete_sign_out", true) else null

    internal fun pendingCloudDeletionAccount(): String? = sp.getString("cloud_delete_account", null)

    internal fun beginCloudDeletion(signOut: Boolean): Boolean {
        val account = loadCloud()?.first ?: return false
        return sp.edit().putBoolean("cloud_delete_sign_out", signOut)
            .putString("cloud_delete_account", groupAccountId(account)).commit()
    }

    internal fun cloudPaused(): Boolean = sp.getBoolean("cloud_paused", false)

    internal fun resumeCloud(): Boolean = sp.edit().remove("cloud_paused").commit()

    /** Commit the result with the credential change so a restart cannot mistake a completed deletion for a partial one. */
    internal fun finishCloudDeletion(signOut: Boolean): Boolean =
        sp.edit().remove("cloud_delete_sign_out").remove("cloud_delete_account").apply {
            if (signOut) remove("cloud_account").remove("cloud_paused")
            else putBoolean("cloud_paused", true)
        }.commit()

    /** The Google account this device last signed in to (kept across sign-out so a different account triggers a switch). */
    internal fun lastCloud(): Pair<String, String>? =
        loadCloud() ?: get("last_cloud_account")?.toString(Charsets.UTF_8)?.split('\n')?.takeIf { it.size == 2 }?.let { it[0] to it[1] }

    internal fun saveLastCloud(account: Pair<String, String>?): Boolean =
        sp.edit().apply { putOptional("last_cloud_account", account?.let { "${it.first}\n${it.second}" }) }.commit()

    internal fun clearLegacyPairing() {
        sp.edit().remove("lan_fp").remove("lan_port").remove("pair_token").remove("lan_token")
            .remove("device_id").remove("pc_name").remove("lan_addrs").commit()
    }

    /** The pairing with one computer that has the older protocol. */
    fun loadPairing(): Pairing? = readStoredPairing(::get)

    fun migrateLegacyLanToken() {
        sp.edit().apply {
            if (sp.contains("lan_fp") && sp.contains("lan_port") &&
                !sp.contains("lan_token") && !sp.contains("pair_token")
            ) {
                val legacyKey = runCatching { get("key") }.getOrNull()
                legacyKey?.takeIf { it.size == 32 }?.let { putOptional("lan_token", lanAuthToken(it)) }
            }
            remove("key")
            remove("url")
            remove("token")
        }.apply()
    }

    internal fun hubRotation(): String? = sp.getString("cloud_hub_rotation", null)
    internal fun hubRotation(value: String?) { sp.edit().putString("cloud_hub_rotation", value).apply() }

    internal fun lastRemoval(): Long = sp.getLong("own_removal", 0)

    fun clear() = clearAfterRemoval(0, keepLastCloud = false)

    internal fun clearAfterRemoval(millis: Long, keepLastCloud: Boolean = true) {
        val removal = maxOf(lastRemoval(), millis)
        val preservedCloud = if (keepLastCloud) sp.getString("last_cloud_account", null) else null
        val deleting = pendingCloudDeletionAccount().takeIf { keepLastCloud }
        sp.edit().clear().apply {
            if (removal > 0) putLong("own_removal", removal)
            if (preservedCloud != null) putString("last_cloud_account", preservedCloud)
            if (deleting != null) putString("cloud_delete_account", deleting).putBoolean("cloud_delete_sign_out", true)
        }.commit()
    }

    private companion object { const val ALIAS = "cloudwind_wrap_v1" }
}

/** Reads the same encrypted preference fields used by existing installations. */
internal fun readStoredPairing(get: (String) -> ByteArray?): Pairing? {
    fun read(name: String) = get(name)?.toString(Charsets.UTF_8)

    val fingerprint = read("lan_fp")
    val port = read("lan_port")?.toIntOrNull()
    val pairToken = read("pair_token")
    val lanToken = read("lan_token")
    val hasLanCredentials = !fingerprint.isNullOrEmpty() && port != null && port in 1..65535 &&
        (!pairToken.isNullOrEmpty() || !lanToken.isNullOrEmpty())
    if (!hasLanCredentials) return null

    return Pairing(
        lanFingerprint = fingerprint,
        lanPort = port,
        pairToken = pairToken,
        deviceId = read("device_id"),
        lanToken = lanToken,
        pcName = read("pc_name"),
        lanAddrs = read("lan_addrs")?.lineSequence()?.map { it.trim() }?.filter { it.isNotEmpty() }?.toList().orEmpty(),
    )
}

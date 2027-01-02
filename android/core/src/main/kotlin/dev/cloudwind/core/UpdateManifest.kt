package dev.cloudwind.core

import java.security.KeyFactory
import java.security.Signature
import java.security.spec.X509EncodedKeySpec
import java.util.Base64
import kotlinx.serialization.Serializable

/** What a release says about itself (docs/UPDATES.md). Only [read] makes one, after the signature was checked. */
@Serializable
data class UpdateManifest(
    val format: Int,
    val version: String,
    val notes: List<Note>,
    val files: Map<String, Download> = emptyMap(),
) {
    @Serializable
    data class Note(val title: String, val text: String)

    @Serializable
    data class Download(val name: String, val size: Long, val sha256: String)

    val android: Download? get() = files["android"]?.takeIf { it.sound }

    private val sound: Boolean
        get() = format == 1 && parts(version) != null && notes.size in 1..6 &&
            notes.all { letters(it.title) in 1..40 && letters(it.text) in 1..140 }

    private val Download.sound: Boolean
        get() = NAME.matches(name) && size in 1..MAX_APK && HASH.matches(sha256)

    companion object {
        /** The public half of the key that signs the releases, as a point on P-256. */
        const val KEY = "BDMHMRuDTU7eezBup0I//5vqztvjTCTHa4jOYdA4NCMs86NTszQrIV/sLnM0X32Vvjkf8cxNmMD05hx5RY+NJeM="
        private const val MAX_APK = 300L shl 20
        private val NAME = Regex("[A-Za-z0-9_-][A-Za-z0-9._-]*")
        private val HASH = Regex("[0-9a-f]{64}")
        private val VERSION = Regex("(0|[1-9][0-9]{0,5})\\.(0|[1-9][0-9]{0,5})\\.(0|[1-9][0-9]{0,5})")
        /** What stands before such a point when the key is written as X.509. */
        private val POINT = Base64.getDecoder().decode("MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgA=")

        /** Null unless [signature] fits these exact bytes and everything in them is as agreed. */
        fun read(body: ByteArray, signature: String, key: String = KEY): UpdateManifest? = runCatching {
            val check = Signature.getInstance("SHA256withECDSA").apply {
                initVerify(KeyFactory.getInstance("EC").generatePublic(X509EncodedKeySpec(POINT + Base64.getDecoder().decode(key.trim()))))
                update(body)
            }
            if (!check.verify(Base64.getDecoder().decode(signature.trim()))) return null
            libraryJson.decodeFromString(serializer(), body.toString(Charsets.UTF_8)).takeIf { it.sound }
        }.getOrNull()

        /** An app only goes up. */
        fun isNewer(version: String, than: String): Boolean {
            val (new, old) = (parts(version) ?: return false) to (parts(than) ?: return false)
            return new.zip(old).firstOrNull { (a, b) -> a != b }?.let { (a, b) -> a > b } ?: false
        }

        private fun parts(version: String): List<Int>? = VERSION.matchEntire(version)?.groupValues?.drop(1)?.map(String::toInt)
        private fun letters(text: String): Int = if (text.isBlank()) 0 else text.codePointCount(0, text.length)
    }
}

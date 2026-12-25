@file:OptIn(ExperimentalSerializationApi::class)

package dev.cloudwind.core

import java.io.ByteArrayInputStream
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.math.BigInteger
import java.security.AlgorithmParameters
import java.security.GeneralSecurityException
import java.security.KeyFactory
import java.security.KeyPairGenerator
import java.security.PrivateKey
import java.security.SecureRandom
import java.security.interfaces.ECPrivateKey
import java.security.interfaces.ECPublicKey
import java.security.spec.ECFieldFp
import java.security.spec.ECGenParameterSpec
import java.security.spec.ECParameterSpec
import java.security.spec.ECPoint
import java.security.spec.ECPrivateKeySpec
import java.security.spec.ECPublicKeySpec
import java.util.Base64
import javax.crypto.Cipher
import javax.crypto.KeyAgreement
import javax.crypto.Mac
import javax.crypto.spec.GCMParameterSpec
import javax.crypto.spec.SecretKeySpec
import kotlinx.serialization.EncodeDefault
import kotlinx.serialization.ExperimentalSerializationApi
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable

// The encryption of locked collections and protected items (docs/LOCKED_COLLECTIONS.md).
// No storage and no prompts. Nothing in here may appear in a log, so no class prints its content.

const val CANT_READ_ITEM = "This item can't be read. It may be damaged."
const val CANT_READ_FILE = "This file can't be read. It may be damaged."

internal fun base64(bytes: ByteArray): String = Base64.getEncoder().encodeToString(bytes)
internal fun unbase64(text: String): ByteArray? = try { Base64.getDecoder().decode(text) } catch (_: IllegalArgumentException) { null }

/** The curve P-256 with what the platform does not offer: checking a point and finding it by its x coordinate. */
private object P256 {
    val spec: ECParameterSpec = AlgorithmParameters.getInstance("EC").run {
        init(ECGenParameterSpec("secp256r1"))
        getParameterSpec(ECParameterSpec::class.java)
    }
    private val p = (spec.curve.field as ECFieldFp).p

    private fun square(x: BigInteger) = (x.pow(3) + spec.curve.a * x + spec.curve.b).mod(p)

    fun encode(point: ECPoint): ByteArray = byteArrayOf(4) + point.affineX.fixed() + point.affineY.fixed()

    fun decode(bytes: ByteArray): ECPublicKey? {
        if (bytes.size != Vault.PUBLIC || bytes[0] != 4.toByte()) return null
        val x = BigInteger(1, bytes.copyOfRange(1, 33))
        val y = BigInteger(1, bytes.copyOfRange(33, 65))
        if (x >= p || y >= p || y.multiply(y).mod(p) != square(x)) return null
        return public(ECPoint(x, y))
    }

    fun public(point: ECPoint) = KeyFactory.getInstance("EC").generatePublic(ECPublicKeySpec(point, spec)) as ECPublicKey

    /** Both points with this x coordinate. */
    fun points(x: BigInteger): List<ECPoint> {
        val y = square(x).modPow((p + BigInteger.ONE).shiftRight(2), p)
        return listOf(ECPoint(x, y), ECPoint(x, p - y))
    }

    fun agree(private: PrivateKey, public: ECPublicKey): ByteArray = KeyAgreement.getInstance("ECDH").run {
        init(private)
        doPhase(public, true)
        generateSecret()
    }

    fun BigInteger.fixed(): ByteArray {
        val bytes = toByteArray()
        return if (bytes.size >= 32) bytes.copyOfRange(bytes.size - 32, bytes.size) else ByteArray(32 - bytes.size) + bytes
    }
}

private fun hmac(key: ByteArray, vararg parts: ByteArray): ByteArray = Mac.getInstance("HmacSHA256").run {
    init(SecretKeySpec(key, "HmacSHA256"))
    parts.forEach(::update)
    doFinal()
}

/** HKDF-SHA256 for one block of output. */
private fun hkdf(input: ByteArray, salt: ByteArray, info: String) = hmac(hmac(salt, input), info.toByteArray(), byteArrayOf(1))

private fun gcm(mode: Int, key: ByteArray, nonce: ByteArray, purpose: ByteArray? = null): Cipher = Cipher.getInstance("AES/GCM/NoPadding").apply {
    init(mode, SecretKeySpec(key, "AES"), GCMParameterSpec(128, nonce))
    purpose?.let(::updateAAD)
}

/** The public half of the keys of locked collections: enough to put something in. */
class Vault(val public: ByteArray) {
    val idBytes: ByteArray = Digests.sha256().digest(public).copyOf(8)
    /** 16 hex digits. */
    val id: String = hexOf(idBytes)

    /** Seals [bytes] for the holder of the private key. Needs no unlock. */
    fun seal(purpose: String, bytes: ByteArray): ByteArray {
        val to = P256.decode(public) ?: throw Explained(CANT_READ_ITEM)
        val once = KeyPairGenerator.getInstance("EC").apply { initialize(ECGenParameterSpec("secp256r1")) }.generateKeyPair()
        val sender = P256.encode((once.public as ECPublicKey).w)
        val key = hkdf(P256.agree(once.private, to), sender + public, BOX)
        // The key is used once, so the nonce is fixed.
        return byteArrayOf(1) + sender + gcm(Cipher.ENCRYPT_MODE, key, ByteArray(12), purpose.toByteArray()).doFinal(bytes)
    }

    override fun toString() = "Vault"

    companion object {
        internal const val PUBLIC = 65
        internal const val BOX = "slipstream-box/1"
    }
}

/** Both halves: opens what was sealed for [vault]. */
class VaultKey private constructor(private val key: PrivateKey, val vault: Vault, private val bytes: ByteArray) {
    /** The private key as it travels and as the system seals it: 32 bytes. */
    fun secret(): ByteArray = bytes.copyOf()

    fun open(purpose: String, sealed: ByteArray): ByteArray {
        if (sealed.size < 1 + Vault.PUBLIC + TAG) throw Explained(CANT_READ_ITEM)
        if (sealed[0] != 1.toByte()) throw Explained("This was locked by a newer version of Slipstream. Update Slipstream to open it.")
        val sender = sealed.copyOfRange(1, 1 + Vault.PUBLIC)
        try {
            val from = P256.decode(sender) ?: throw Explained(CANT_READ_ITEM)
            val key = hkdf(P256.agree(key, from), sender + vault.public, Vault.BOX)
            return gcm(Cipher.DECRYPT_MODE, key, ByteArray(12), purpose.toByteArray())
                .doFinal(sealed, sender.size + 1, sealed.size - sender.size - 1)
        } catch (_: GeneralSecurityException) {
            throw Explained(CANT_READ_ITEM)
        }
    }

    override fun toString() = "VaultKey"

    companion object {
        fun generate(): VaultKey {
            val pair = KeyPairGenerator.getInstance("EC").apply { initialize(ECGenParameterSpec("secp256r1")) }.generateKeyPair()
            val secret = with(P256) { (pair.private as ECPrivateKey).s.fixed() }
            return VaultKey(pair.private, Vault(P256.encode((pair.public as ECPublicKey).w)), secret)
        }

        /** Null unless [secret] is the private key of the vault with this [id]. */
        fun of(id: String, secret: ByteArray): VaultKey? {
            val number = BigInteger(1, secret)
            if (secret.size != 32 || number.signum() == 0 || number >= P256.spec.order) return null
            val private = KeyFactory.getInstance("EC").generatePrivate(ECPrivateKeySpec(number, P256.spec))
            // The platform derives no public key. Agreeing with the generator gives its x coordinate, and the id tells which
            // of the two points it is.
            val x = BigInteger(1, P256.agree(private, P256.public(P256.spec.generator)))
            return P256.points(x).map { Vault(P256.encode(it)) }.firstOrNull { it.id == id }?.let { VaultKey(private, it, secret.copyOf()) }
        }
    }
}

private const val TAG = 16

@Serializable data class EnvelopeLink(val title: String? = null, val description: String? = null) {
    override fun toString() = "EnvelopeLink"
}

/** Everything about a sealed item that is not a star, a membership, its time or its device. */
@Serializable data class Envelope(
    @EncodeDefault val v: Int = 1,
    /** `text`, `link`, `color`, `image` or `file`. */
    val kind: String = "",
    val text: String? = null,
    val title: String? = null,
    val app: String? = null,
    val name: String? = null,
    val mime: String? = null,
    val size: Long? = null,
    val key: String? = null,
    val thumb: String? = null,
    val formats: Map<String, String> = emptyMap(),
    val link: EnvelopeLink? = null,
    /** Where it was before its collection was locked: `all` and collection uids. */
    @SerialName("in") val places: List<String> = emptyList(),
    /** It was protected by itself: the kind of secret. */
    val secret: String? = null,
) {
    // Never print what is locked.
    override fun toString() = "Envelope"

    /** Its content is in an encrypted file: a real file, or a text too long for the envelope. */
    val hasFile: Boolean get() = key != null
    val isFile: Boolean get() = name != null

    fun encode(): ByteArray = libraryJson.encodeToString(serializer(), this).toByteArray()

    /** `sealed` as stored with an item: the vault id, then the box. */
    fun seal(vault: Vault): String = base64(vault.idBytes + vault.seal(PURPOSE, encode()))

    companion object {
        const val PURPOSE = "slipstream-item/1"
        /** A larger envelope moves its text into the file. */
        const val MAX_BYTES = 900 * 1024
        const val MAX_THUMB = 32 * 1024

        fun vaultOf(sealed: String): String? = unbase64(sealed)?.takeIf { it.size > 8 }?.let { hexOf(it.copyOf(8)) }

        /** Null when the key is not among [keys]. */
        fun open(sealed: String, keys: List<VaultKey>): Envelope? {
            val bytes = unbase64(sealed)?.takeIf { it.size > 8 } ?: throw Explained(CANT_READ_ITEM)
            val id = hexOf(bytes.copyOf(8))
            val key = keys.firstOrNull { it.vault.id == id } ?: return null
            val plain = key.open(PURPOSE, bytes.copyOfRange(8, bytes.size))
            val envelope = try {
                libraryJson.decodeFromString(serializer(), String(plain, Charsets.UTF_8))
            } catch (_: IllegalArgumentException) {
                throw Explained(CANT_READ_ITEM)
            }
            if (envelope.v != 1) throw Explained(CANT_READ_ITEM)
            return envelope
        }
    }
}

class EncryptedFile(val plainSize: Long, val file: StagedFile)

/** The key of one encrypted file. Every piece can be read without the others, and only one is in memory. */
class FileKey private constructor(private val key: ByteArray) {
    fun toBase64() = base64(key)
    override fun toString() = "FileKey"

    private fun nonce(index: Long, last: Boolean): ByteArray = ByteArray(12).also { nonce ->
        nonce[0] = if (last) 1 else 0
        for (i in 0 until 8) nonce[4 + i] = (index ushr (56 - 8 * i)).toByte()
    }

    fun encrypt(from: InputStream, to: OutputStream): EncryptedFile {
        val out = Digests.Output(to)
        val plain = pieces(from, PIECE) { index, last, piece, size ->
            out.write(gcm(Cipher.ENCRYPT_MODE, key, nonce(index, last)).doFinal(piece, 0, size))
        }
        out.flush()
        return EncryptedFile(plain, StagedFile(out.sha256(), out.size))
    }

    /** Returns the plain size. What was written before a failure must not be used. */
    fun decrypt(from: InputStream, to: OutputStream): Long {
        var total = 0L
        pieces(from, PIECE + TAG) { index, last, piece, size ->
            // Only a whole file of nothing has an empty piece.
            if (size < TAG || size == TAG && index > 0) throw Explained(CANT_READ_FILE)
            val plain = try {
                gcm(Cipher.DECRYPT_MODE, key, nonce(index, last)).doFinal(piece, 0, size)
            } catch (_: GeneralSecurityException) {
                throw Explained(CANT_READ_FILE)
            }
            to.write(plain)
            total += plain.size
            plain.fill(0)
        }
        to.flush()
        return total
    }

    fun decrypt(bytes: ByteArray, to: OutputStream) = decrypt(ByteArrayInputStream(bytes), to)

    /** Calls [each] at least once; the last piece is the one that nothing follows. */
    private inline fun pieces(from: InputStream, length: Int, each: (Long, Boolean, ByteArray, Int) -> Unit): Long {
        var piece = ByteArray(length)
        var next = ByteArray(length)
        var filled = fill(from, piece)
        var index = 0L
        var total = 0L
        while (true) {
            val after = if (filled == length) fill(from, next) else 0
            each(index, after == 0, piece, filled)
            total += filled
            if (after == 0) break
            piece = next.also { next = piece }
            filled = after
            index++
        }
        piece.fill(0)
        next.fill(0)
        return total
    }

    private fun fill(from: InputStream, buffer: ByteArray): Int {
        var filled = 0
        while (filled < buffer.size) {
            val read = from.read(buffer, filled, buffer.size - filled)
            if (read < 0) break
            filled += read
        }
        return filled
    }

    companion object {
        /** Plain bytes in one piece. */
        const val PIECE = 256 * 1024
        private val random = SecureRandom()

        fun generate() = FileKey(ByteArray(32).also(random::nextBytes))
        fun of(text: String): FileKey = FileKey(unbase64(text)?.takeIf { it.size == 32 } ?: throw Explained(CANT_READ_FILE))
    }
}

/** Keeps a private key at rest: on the phone with a key of the Android Keystore. */
interface KeyWrap {
    /** Throws when nothing can be kept now. */
    fun wrap(secret: ByteArray): String
    /** Null when this phone cannot read it any more. */
    fun unwrap(wrapped: String): ByteArray?

    /** Where there is no safe place, no key is kept. */
    object None : KeyWrap {
        override fun wrap(secret: ByteArray): String = throw IOException("No place for keys")
        override fun unwrap(wrapped: String): ByteArray? = null
    }
}

/** The keys of locked collections that this phone has. */
internal class Vaults(private val db: SqlDb, private val wrap: KeyWrap) {
    val any: Boolean get() = db.hasVault()

    /** Two devices can each have made one. All stay valid, and new content uses the smallest id on every device. */
    fun forSealing(): Vault? = db.first("SELECT public FROM library_vaults ORDER BY id LIMIT 1") { it.string(0) }?.let(::unbase64)?.let(::Vault)

    fun has(id: String) = db.exists("SELECT 1 FROM library_vaults WHERE id = ?", id)

    fun key(id: String): VaultKey? = db.first("SELECT key FROM library_vaults WHERE id = ?", id) { it.string(0) }
        ?.let(wrap::unwrap)?.let { VaultKey.of(id, it) }

    fun keys(): List<VaultKey> = db.query("SELECT id FROM library_vaults ORDER BY id") { it.string(0) }.mapNotNull(::key)

    /** False when it cannot be kept. The text of a failure could hold a part of the key, so it goes nowhere. */
    fun keep(key: VaultKey): Boolean {
        val wrapped = try { wrap.wrap(key.secret()) } catch (_: Exception) { return false }
        db.run("INSERT OR REPLACE INTO library_vaults(id, public, key) VALUES (?, ?, ?)", key.vault.id, base64(key.vault.public), wrapped)
        return true
    }

    companion object {
        /** The pseudo collection that carries the keys. */
        const val UID = "vault"
        const val FIELD = "vault:"
        private const val KEY = "key:"
        /** `library_fields` only holds that a key is known. */
        const val HERE = "\"\""

        fun name(id: String) = KEY + id

        /** The key in a field of the record, or null when it is damaged or not one. */
        fun read(name: String, value: String): VaultKey? {
            if (!name.startsWith(KEY)) return null
            return unbase64(value)?.let { VaultKey.of(name.substring(KEY.length), it) }
        }
    }
}

internal fun SqlDb.hasVault() = exists("SELECT 1 FROM library_vaults LIMIT 1")

package dev.cloudwind.app

import android.security.keystore.KeyGenParameterSpec
import java.io.InputStream
import java.io.OutputStream
import java.math.BigInteger
import java.security.Key
import java.security.KeyPair
import java.security.KeyPairGenerator
import java.security.KeyPairGeneratorSpi
import java.security.KeyStoreSpi
import java.security.Principal
import java.security.Provider
import java.security.PublicKey
import java.security.SecureRandom
import java.security.Security
import java.security.cert.Certificate
import java.security.cert.X509Certificate
import java.security.spec.AlgorithmParameterSpec
import java.security.spec.ECGenParameterSpec
import java.util.Collections
import java.util.Date
import javax.crypto.KeyGenerator
import javax.crypto.KeyGeneratorSpi
import javax.crypto.SecretKey

/** The part of the Android Keystore that the app uses, in memory. */
object PretendedKeyStore : Provider("AndroidKeyStore", 1.0, "for tests") {
    private val held = HashMap<String, Any>()

    init {
        put("KeyStore.AndroidKeyStore", Store::class.java.name)
        put("KeyGenerator.AES", Aes::class.java.name)
        put("KeyPairGenerator.EC", Ec::class.java.name)
    }

    fun install() {
        if (Security.getProvider(name) == null) Security.addProvider(this)
        held.clear()
    }

    class Aes : KeyGeneratorSpi() {
        private lateinit var alias: String
        override fun engineInit(random: SecureRandom?) = Unit
        override fun engineInit(size: Int, random: SecureRandom?) = Unit
        override fun engineInit(params: AlgorithmParameterSpec, random: SecureRandom?) { alias = (params as KeyGenParameterSpec).keystoreAlias }
        override fun engineGenerateKey(): SecretKey {
            val other = Security.getProviders("KeyGenerator.AES").first { it !== PretendedKeyStore }
            return KeyGenerator.getInstance("AES", other).apply { init(256) }.generateKey().also { held[alias] = it }
        }
    }

    class Ec : KeyPairGeneratorSpi() {
        private lateinit var alias: String
        override fun initialize(size: Int, random: SecureRandom?) = Unit
        override fun initialize(params: AlgorithmParameterSpec, random: SecureRandom?) { alias = (params as KeyGenParameterSpec).keystoreAlias }
        override fun generateKeyPair(): KeyPair {
            val other = Security.getProviders("KeyPairGenerator.EC").first { it !== PretendedKeyStore }
            return KeyPairGenerator.getInstance("EC", other).apply { initialize(ECGenParameterSpec("secp256r1")) }.generateKeyPair().also { held[alias] = it }
        }
    }

    class Store : KeyStoreSpi() {
        override fun engineGetKey(alias: String, password: CharArray?): Key? = held[alias].let { (it as? KeyPair)?.private ?: it as? SecretKey }
        override fun engineGetCertificate(alias: String): Certificate? = (held[alias] as? KeyPair)?.let { OnlyKey(it.public) }
        override fun engineLoad(stream: InputStream?, password: CharArray?) = Unit
        override fun engineGetCertificateChain(alias: String): Array<Certificate>? = null
        override fun engineGetCreationDate(alias: String): Date? = null
        override fun engineSetKeyEntry(alias: String, key: Key, password: CharArray?, chain: Array<out Certificate>?) = throw UnsupportedOperationException()
        override fun engineSetKeyEntry(alias: String, key: ByteArray, chain: Array<out Certificate>?) = throw UnsupportedOperationException()
        override fun engineSetCertificateEntry(alias: String, cert: Certificate) = throw UnsupportedOperationException()
        override fun engineDeleteEntry(alias: String) { held.remove(alias) }
        override fun engineAliases() = Collections.enumeration(held.keys)
        override fun engineContainsAlias(alias: String) = alias in held
        override fun engineSize() = held.size
        override fun engineIsKeyEntry(alias: String) = alias in held
        override fun engineIsCertificateEntry(alias: String) = false
        override fun engineGetCertificateAlias(cert: Certificate?): String? = null
        override fun engineStore(stream: OutputStream?, password: CharArray?) = Unit
    }

    private class OnlyKey(private val key: PublicKey) : X509Certificate() {
        override fun getPublicKey() = key
        override fun toString() = "test"
        override fun getEncoded() = ByteArray(0)
        override fun verify(key: PublicKey?) = Unit
        override fun verify(key: PublicKey?, provider: String?) = Unit
        override fun hasUnsupportedCriticalExtension() = false
        override fun getCriticalExtensionOIDs(): Set<String>? = null
        override fun getNonCriticalExtensionOIDs(): Set<String>? = null
        override fun getExtensionValue(oid: String?): ByteArray? = null
        override fun checkValidity() = Unit
        override fun checkValidity(date: Date?) = Unit
        override fun getVersion() = 3
        override fun getSerialNumber(): BigInteger = BigInteger.ONE
        override fun getIssuerDN(): Principal = Principal { "test" }
        override fun getSubjectDN(): Principal = Principal { "test" }
        override fun getNotBefore() = Date(0)
        override fun getNotAfter() = Date(Long.MAX_VALUE)
        override fun getTBSCertificate() = ByteArray(0)
        override fun getSignature() = ByteArray(0)
        override fun getSigAlgName() = "none"
        override fun getSigAlgOID() = "0"
        override fun getSigAlgParams(): ByteArray? = null
        override fun getIssuerUniqueID(): BooleanArray? = null
        override fun getSubjectUniqueID(): BooleanArray? = null
        override fun getKeyUsage(): BooleanArray? = null
        override fun getBasicConstraints() = -1
    }
}

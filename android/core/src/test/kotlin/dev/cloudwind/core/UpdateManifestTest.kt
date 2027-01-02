package dev.cloudwind.core

import java.io.File
import java.security.KeyPair
import java.security.KeyPairGenerator
import java.security.Signature
import java.security.spec.ECGenParameterSpec
import java.util.Base64
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

class UpdateManifestTest {
    private val fixture = File(System.getProperty("wireFixtures"), "update")
    private val body = File(fixture, "update.json").readBytes()
    private val signature = File(fixture, "update.json.sig").readText()
    private val key = File(fixture, "public-key.txt").readText()

    private val ours: KeyPair = KeyPairGenerator.getInstance("EC").apply { initialize(ECGenParameterSpec("secp256r1")) }.generateKeyPair()
    private val ourKey = Base64.getEncoder().encodeToString(ours.public.encoded.takeLast(65).toByteArray())
    private fun signed(text: String): UpdateManifest? {
        val bytes = text.toByteArray()
        val sign = Signature.getInstance("SHA256withECDSA").apply { initSign(ours.private); update(bytes) }.sign()
        return UpdateManifest.read(bytes, Base64.getEncoder().encodeToString(sign), ourKey)
    }

    private fun manifest(
        format: Int = 1, version: String = "1.2.3", notes: String = note(), kind: String = "android",
        name: String = "slipstream-1.2.3-android.apk", size: String = "19", hash: String = "a".repeat(64),
    ) = """{"format":$format,"version":"$version","later":true,"notes":[$notes],"files":{"$kind":{"name":"$name","size":$size,"sha256":"$hash"}}}"""
    private fun note(title: String = "Title", text: String = "One sentence.") = """{"title":"$title","text":"$text"}"""

    @Test fun theSharedExampleIsRead() {
        val update = assertNotNull(UpdateManifest.read(body, signature, key))
        assertEquals("9.8.7", update.version)
        assertEquals(listOf("Updates by themselves", "A nicer goodbye"), update.notes.map { it.title })
        assertEquals(UpdateManifest.Download("slipstream-9.8.7-android.apk", 19, "9738cfa4a2d2c9a46b90a59cd6019cbe2bc0fb4645b5bd2d7e18073e9f3c0d77"), update.android)
    }

    @Test fun nothingIsReadWithoutTheRightSignature() {
        for (at in listOf(0, body.size / 2, body.size - 1)) {
            assertNull(UpdateManifest.read(body.clone().also { it[at] = (it[at].toInt() xor 1).toByte() }, signature, key))
        }
        assertNull(UpdateManifest.read(body + '\n'.code.toByte(), signature, key))
        assertNull(UpdateManifest.read(body, signature))
        assertNull(UpdateManifest.read(body, signature, ourKey))
        assertNull(UpdateManifest.read(body, "", key))
        assertNull(UpdateManifest.read(body, "not base64", key))
    }

    @Test fun aSignedFileStillHasToBeAsAgreed() {
        assertNotNull(signed(manifest())?.android)
        assertNull(signed(manifest(format = 2)))
        for (version in listOf("1.2", "1.2.3.4", "1.2.x", "v1.2.3", "1.02.3", "1.2.3-beta", "")) assertNull(signed(manifest(version = version)), version)
        assertNull(signed(manifest(notes = "")))
        assertNotNull(signed(manifest(notes = List(6) { note() }.joinToString(","))))
        assertNull(signed(manifest(notes = List(7) { note() }.joinToString(","))))
        assertNotNull(signed(manifest(notes = note("ä".repeat(39) + "🙂", "🙂".repeat(140)))))
        assertNull(signed(manifest(notes = note(title = "a".repeat(41)))))
        assertNull(signed(manifest(notes = note(text = "a".repeat(141)))))
        assertNull(signed("[]"))
    }

    @Test fun withoutASoundFileForThisPhoneThereIsNoUpdate() {
        assertNull(assertNotNull(signed(manifest(kind = "macos"))).android)
        for (name in listOf("", "..", ".apk", "a/b.apk", "a b.apk", "a%2fb.apk", "ä.apk")) assertNull(signed(manifest(name = name))?.android, name)
        for (size in listOf("0", "-1", "999999999999")) assertNull(signed(manifest(size = size))?.android, size)
        for (hash in listOf("", "a".repeat(63), "g".repeat(64))) assertNull(signed(manifest(hash = hash))?.android, hash)
    }

    @Test fun onlyUp() {
        assertTrue(UpdateManifest.isNewer("0.2.5", "0.2.4"))
        assertTrue(UpdateManifest.isNewer("0.2.10", "0.2.9"))
        assertTrue(UpdateManifest.isNewer("1.0.0", "0.99.99"))
        assertFalse(UpdateManifest.isNewer("0.2.4", "0.2.4"))
        assertFalse(UpdateManifest.isNewer("0.2.3", "0.2.4"))
        assertFalse(UpdateManifest.isNewer("0.3", "0.2.4"))
    }
}

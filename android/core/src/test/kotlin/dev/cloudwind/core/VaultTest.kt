package dev.cloudwind.core

import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.File
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertNotEquals
import kotlin.test.assertNull
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive

/** docs/fixtures/locked_collections.json, which the computers and iPhones read and write the same way. */
class VaultTest {
    private val fixture = libraryJson.parseToJsonElement(File(System.getProperty("wireFixtures"), "locked_collections.json").readText()).jsonObject
    private fun JsonObject.text(name: String) = getValue(name).jsonPrimitive.content
    private val vault = fixture.getValue("vault").jsonObject
    private val key = VaultKey.of(vault.text("id"), ByteArray(32) { 7 })!!
    private fun plain(size: Int) = ByteArray(size) { (it * 7 + it / 256).toByte() }

    @Test fun theKeyIsFoundFromItsPrivateHalf() {
        assertEquals(vault.text("id"), key.vault.id)
        assertEquals(vault.text("public"), base64(key.vault.public))
        assertNull(VaultKey.of("0000000000000000", ByteArray(32) { 7 }))
        assertNull(VaultKey.of(vault.text("id"), ByteArray(32)))
        assertNull(VaultKey.of(vault.text("id"), ByteArray(32) { -1 }))
        repeat(20) {
            val made = VaultKey.generate()
            assertContentEquals(made.vault.public, VaultKey.of(made.vault.id, made.secret())!!.vault.public)
        }
    }

    @Test fun boxesOpenInBothDirections() {
        val box = fixture.getValue("box").jsonObject
        val sealed = unbase64(box.text("sealed"))!!
        assertEquals(box.text("plain"), base64(key.open(box.text("purpose"), sealed)))
        assertFailsWith<Explained> { key.open("another", sealed) }
        for (at in listOf(0, 1, 40, 70, sealed.size - 1)) {
            assertFailsWith<Explained> { key.open("test", sealed.copyOf().also { it[at] = (it[at] + 1).toByte() }) }
        }
        assertFailsWith<Explained> { key.open("test", sealed.copyOf(50)) }
        val mine = key.vault.seal("test", "Grüße".toByteArray())
        assertEquals("Grüße", String(key.open("test", mine)))
        assertNotEquals(base64(mine), base64(key.vault.seal("test", "Grüße".toByteArray())))
    }

    @Test fun envelopesOpenInBothDirections() {
        for (name in listOf("item", "secret")) {
            val case = fixture.getValue(name).jsonObject
            val sealed = case["sealed"]?.jsonPrimitive?.content
                ?: libraryJson.decodeFromJsonElement(LibraryContent.serializer(), case.getValue("content")).formats.getValue("sealed")
            val opened = Envelope.open(sealed, listOf(key))!!
            assertEquals(case.getValue("envelope"), libraryJson.parseToJsonElement(String(opened.encode())))
            assertEquals(key.vault.id, Envelope.vaultOf(sealed))
            assertEquals(opened, Envelope.open(opened.seal(key.vault), listOf(VaultKey.generate(), key)))
            assertNull(Envelope.open(sealed, listOf(VaultKey.generate())))
        }
    }

    @Test fun filesAreTheSameBytesEverywhere() {
        val file = fixture.getValue("file").jsonObject
        val fileKey = FileKey.of(file.text("key"))
        assertEquals(file.text("piece").toInt(), FileKey.PIECE)
        for (case in file.getValue("cases").jsonArray.map { it.jsonObject }) {
            val size = case.text("size").toInt()
            val out = ByteArrayOutputStream()
            val made = fileKey.encrypt(ByteArrayInputStream(plain(size)), out)
            assertEquals(StagedFile(case.text("sha256"), case.text("sealed_size").toLong()), made.file)
            assertEquals(size.toLong(), made.plainSize)
            case.getValue("sealed").takeIf { it !is JsonNull }?.let { assertEquals(it.jsonPrimitive.content, base64(out.toByteArray())) }
            val back = ByteArrayOutputStream()
            assertEquals(size.toLong(), fileKey.decrypt(out.toByteArray(), back))
            assertContentEquals(plain(size), back.toByteArray())
        }
    }

    @Test fun aChangedOrCutFileIsNotRead() {
        val fileKey = FileKey.generate()
        val sealed = ByteArrayOutputStream().also { fileKey.encrypt(ByteArrayInputStream(plain(FileKey.PIECE * 2)), it) }.toByteArray()
        val piece = FileKey.PIECE + 16
        fun fails(bytes: ByteArray) = assertFailsWith<Explained> { fileKey.decrypt(bytes, ByteArrayOutputStream()) }
        fails(sealed.copyOf(piece))
        fails(sealed.copyOf(sealed.size - 1))
        fails(ByteArray(0))
        fails(sealed + ByteArray(16))
        fails(sealed.copyOfRange(piece, piece * 2) + sealed.copyOf(piece))
        fails(sealed.copyOf().also { it[5] = (it[5] + 1).toByte() })
    }

    @Test fun theRecordIsReadAsWritten() {
        val record = libraryJson.decodeFromJsonElement(LibraryCollection.serializer(), vault.getValue("record"))
        assertEquals(true, LibraryRules.valid(record))
        assertEquals(vault.getValue("record"), libraryJson.encodeToJsonElement(LibraryCollection.serializer(), record))
        val content = libraryJson.decodeFromJsonElement(LibraryContent.serializer(), fixture.getValue("secret").jsonObject.getValue("content"))
        assertEquals(true, LibraryRules.valid(content, cloud = false))
        val device = TestDevice(1)
        device.library.apply("pc", LibraryPage(cursor = "1", collections = listOf(record)))
        assertEquals(true, device.library.locked.hasKey)
        assertEquals(record, device.library.snapshot().collections.single())
    }

    @Test fun nothingSecretIsPrinted() {
        val opened = Envelope(kind = "text", text = "sk-secret", title = "title", key = "file-key")
        for (value in listOf(opened, key, key.vault, FileKey.generate(), EnvelopeLink("t"), OpenedItem("text", "sk-secret", null, null, null, 0, null))) {
            assertEquals(false, value.toString().contains("secret") || value.toString().contains("key") && value.toString().length > 12, value.toString())
        }
    }
}

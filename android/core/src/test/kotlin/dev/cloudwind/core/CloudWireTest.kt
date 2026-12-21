package dev.cloudwind.core

import java.io.ByteArrayOutputStream
import java.io.File
import java.util.zip.GZIPOutputStream
import kotlin.io.path.createTempDirectory
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertNull
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive

class CloudWireTest {
    private val root = createTempDirectory("cloud-wire").toFile()
    @AfterTest fun clear() { root.deleteRecursively() }

    private fun read(key: StateKey, bytes: ByteArray): List<CloudRecord> {
        val file = File(root, "read").apply { writeBytes(bytes) }
        return StateReader(file, key).use { reader -> generateSequence { reader.next() }.toList() }
    }
    private fun zip(text: String) = ByteArrayOutputStream().also { out -> GZIPOutputStream(out).use { it.write(text.toByteArray()) } }.toByteArray()
    private fun unreadable(key: StateKey, bytes: ByteArray) =
        assertEquals(CloudException.Reason.INVALID, assertFailsWith<CloudException> { read(key, bytes) }.reason)

    @Test fun readsWhatTheComputersWriteAndAgreesOnItsFingerprint() {
        val cases = libraryJson.parseToJsonElement(File(System.getProperty("wireFixtures"), "cloud_state.json").readText()).jsonArray
        assertEquals(3, cases.size)
        for (case in cases.map { it.jsonObject }) {
            fun text(name: String) = case.getValue(name).jsonPrimitive.content
            val key = StateKey.parse(text("key"))!!
            assertEquals(text("key"), key.path)
            val records = read(key, text("gzip").chunked(2).map { it.toInt(16).toByte() }.toByteArray())
            assertEquals(text("fingerprint"), records.single().fingerprint())
            // And the same in the other direction: what this phone writes has the same records.
            val target = File(root, "written")
            val content = CloudWire.write(target, key, "d".repeat(64), records.asSequence())
            assertEquals(Digests.of(target), content)
            assertEquals(records, read(key, target.readBytes()))
            val lines = java.util.zip.GZIPInputStream(target.inputStream()).bufferedReader().readLines()
            assertEquals("""{"v":1,"writer":"${key.writer}","write":"${key.write}","device":"${"d".repeat(64)}","enc":null}""", lines[0])
            assertEquals(libraryJson.parseToJsonElement(text("swift_json")), libraryJson.parseToJsonElement(lines[1]))
            assertEquals(2, lines.size)
        }
    }

    @Test fun anythingUnexpectedMakesAFileUnreadable() {
        val key = StateKey("a".repeat(32), CloudWire.COLLECTIONS, "b".repeat(32))
        fun header(v: Int = 1, writer: String = key.writer, enc: String = "null") =
            """{"v":$v,"writer":"$writer","write":"${key.write}","device":"${"c".repeat(64)}","enc":$enc}""" + "\n"
        fun line(uid: String) = """{"collection":{"uid":"$uid","name":{"v":"A","t":"${at(5)}"}}}""" + "\n"
        val first = "1".repeat(32)
        val second = "2".repeat(32)
        val good = zip(header() + line(first) + line(second))
        assertEquals(listOf(first, second), read(key, good).map { it.uid })
        unreadable(key, zip(header(v = 2) + line(first)))
        unreadable(key, zip(header(enc = "{\"alg\":\"x\"}") + line(first)))
        unreadable(key, zip(header(writer = "d".repeat(32)) + line(first)))
        unreadable(key, zip(header() + line(second) + line(first)))
        unreadable(key, zip(header() + line(first) + line(first)))
        unreadable(key, zip(header() + line("short")))
        unreadable(key, zip(header() + line(first).trimEnd()))
        unreadable(key, zip(header() + "{}\n"))
        unreadable(key, zip(header() + """{"item":{"uid":"$first"}}""" + "\n"))
        unreadable(key, zip(header().trimEnd() + " ".repeat(5000) + "\n"))
        unreadable(key, zip(""))
        unreadable(key, good + 0)
        unreadable(key, good + good)
        unreadable(key, good.copyOf(good.size - 3))
        unreadable(key, good.copyOf().also { it[good.size - 6] = (it[good.size - 6] + 1).toByte() })
        unreadable(key, "not gzip".toByteArray())
    }

    @Test fun onlyWellFormedNamesAreStateFiles() {
        val a = "a".repeat(32)
        assertEquals(0x3f, StateKey.parse("slipstream/v1/state/$a/items-3f/$a.json.gz")!!.bucket)
        for (name in listOf("$a/items-40/$a.json.gz", "$a/items-3F/$a.json.gz", "$a/items-3/$a.json.gz", "$a/other/$a.json.gz",
            "$a/collections/$a.json", "short/collections/$a.json.gz", "$a/collections/x/$a.json.gz")) assertNull(StateKey.parse(StateKey.PREFIX + name))
    }
}

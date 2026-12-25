package dev.cloudwind.core

import java.io.Closeable
import java.sql.Connection
import java.sql.DriverManager
import java.sql.PreparedStatement
import java.util.concurrent.locks.ReentrantLock
import kotlin.concurrent.withLock

/** The same statements as on the phone, on the SQLite version of the oldest supported Android. */
class TestDb(url: String = "jdbc:sqlite::memory:") : SqlDb, Closeable {
    private val connection: Connection = DriverManager.getConnection(url)
    private val lock = ReentrantLock()
    private val statements = HashMap<String, PreparedStatement>()
    private var depth = 0
    var statementsRun = 0
        private set

    private fun prepared(sql: String, args: Array<out Any?>): PreparedStatement {
        statementsRun++
        val statement = statements.getOrPut(sql) { connection.prepareStatement(sql) }
        args.forEachIndexed { index, value ->
            when (value) {
                null -> statement.setNull(index + 1, java.sql.Types.NULL)
                is String -> statement.setString(index + 1, value)
                is Int -> statement.setLong(index + 1, value.toLong())
                is Long -> statement.setLong(index + 1, value)
                else -> error("Unsupported argument")
            }
        }
        return statement
    }

    override fun run(sql: String, vararg args: Any?): Int = lock.withLock {
        if (args.isEmpty()) {
            statementsRun++
            connection.createStatement().use { it.executeUpdate(sql) }
        } else prepared(sql, args).executeUpdate()
    }

    override fun <T> query(sql: String, vararg args: Any?, read: (SqlRow) -> T): List<T> = lock.withLock {
        // A statement cannot be read twice at the same time, so nested reads of one kind get their own.
        val statement = if (depth > 0 && sql in reading) connection.prepareStatement(sql).also { fresh ->
            args.forEachIndexed { index, value -> fresh.setObject(index + 1, value) }
        } else prepared(sql, args)
        reading += sql
        try {
            statement.executeQuery().use { rows ->
                val row = object : SqlRow {
                    override fun text(column: Int): String? = rows.getString(column + 1)
                    override fun long(column: Int): Long = rows.getLong(column + 1)
                }
                buildList { while (rows.next()) add(read(row)) }
            }
        } finally { reading -= sql }
    }

    private val reading = HashSet<String>()

    override fun <T> transaction(block: () -> T): T = lock.withLock {
        if (depth++ == 0) connection.createStatement().use { it.execute("BEGIN IMMEDIATE") }
        var done = false
        try {
            block().also { done = true }
        } finally {
            if (--depth == 0) connection.createStatement().use { it.execute(if (done) "COMMIT" else "ROLLBACK") }
        }
    }

    override fun close() = lock.withLock { connection.close() }
}

/** Originals in memory; a path is just a name. */
class TestFiles : LibraryFiles {
    /** Where the paths have to be real. */
    var root: java.io.File? = null
    val contents = HashMap<String, ByteArray>()
    override fun save(sha256: String, bytes: ByteArray): String =
        (root?.resolve("text-$sha256")?.apply { writeBytes(bytes) }?.path ?: "text/$sha256").also { contents[it] = bytes }
    override fun inspect(path: String): StagedFile? = contents[path]?.let { StagedFile(sha256Hex(it), it.size.toLong()) }
    override fun delete(path: String) { contents.remove(path); if (root != null) java.io.File(path).delete() }

    /** Files that were loaded from another device. */
    val cache = HashMap<String, java.io.File>()
    override fun cached(sha256: String) = cache[sha256]?.takeIf { it.isFile }
    override fun thumbnail(source: java.io.File, mime: String?, limit: Int): ByteArray? =
        if (mime?.startsWith("image/") == true) "small".toByteArray() else null
    override fun forget(uid: String, sha256: String?) { if (sha256 != null) cache.remove(sha256)?.delete() }
}

/** Stands for the Android Keystore of one phone. */
class TestWrap(private val phone: Int) : KeyWrap {
    var broken = false
    override fun wrap(secret: ByteArray): String = if (broken) error("full") else "$phone:" + base64(secret.reversedArray())
    override fun unwrap(wrapped: String): ByteArray? =
        if (broken || !wrapped.startsWith("$phone:")) null else unbase64(wrapped.substringAfter(':'))?.reversedArray()
}

class TestDevice(number: Int, var time: Long = 1_900_000_000_000) {
    val db = TestDb().also { database -> database.transaction { ShelfSchema.create(database) } }
    val files = TestFiles()
    val keys = TestWrap(number)
    val id = number.toString().padStart(64, '0')
    var library = open()
    init { library.identify(id.takeLast(16), number.toString().padStart(32, 'a')) }
    private fun open() = SharedLibrary(db, files, { time }, keys)
    /** Nothing may depend on what an object remembers. */
    fun restart() { library = open() }

    /** The collections and what is in them. Items that are only in All are left out. */
    fun shown(): Pair<Map<String, String>, Map<String, List<Any?>>> {
        val view = library.viewSince(0)
        return view.collections.associate { it.id to it.name } to
            view.items.filter { it.effectiveCategories.isNotEmpty() }.associate { it.id to listOf(it.text, it.custom_title, it.favorite, it.effectiveCategories.toSet()) }
    }
}

/** What one device would send another that has read everything up to its last page. */
fun transfer(from: TestDevice, to: TestDevice, limit: Int = 200) {
    while (true) {
        val batch = from.library.changesFor(to.id, limit) ?: return
        to.library.apply(from.id, wire(batch.page), remember = false)
        from.library.acknowledge(to.id, batch.upTo)
        if (!batch.more) return
    }
}

fun wire(page: LibraryPage) = LibraryPage.parse(libraryJson.encodeToString(LibraryPage.serializer(), page))

fun at(ms: Long, counter: Int = 0, device: String = "2") = Stamps.format(ClockState(ms, counter), device.padStart(16, '0'))

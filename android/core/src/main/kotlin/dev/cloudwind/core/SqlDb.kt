package dev.cloudwind.core

/** One result row. Columns are counted from 0. */
interface SqlRow {
    fun text(column: Int): String?
    fun long(column: Int): Long
    fun string(column: Int): String = text(column).orEmpty()
}

/**
 * The little the shared library needs from SQLite, so the same statements run on the phone and in
 * the JVM tests. Transactions nest and are exclusive to one writer at a time.
 */
interface SqlDb {
    /** Returns the number of changed rows. */
    fun run(sql: String, vararg args: Any?): Int
    fun <T> query(sql: String, vararg args: Any?, read: (SqlRow) -> T): List<T>
    fun <T> transaction(block: () -> T): T
}

internal fun <T> SqlDb.first(sql: String, vararg args: Any?, read: (SqlRow) -> T): T? =
    query(sql, *args, read = read).firstOrNull()

internal fun SqlDb.exists(sql: String, vararg args: Any?): Boolean = query(sql, *args) { true }.isNotEmpty()

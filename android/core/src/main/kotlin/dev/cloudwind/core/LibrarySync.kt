package dev.cloudwind.core

import java.io.IOException
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.locks.ReentrantLock
import kotlin.concurrent.withLock

/**
 * Exchanges collections with one computer at a time per computer. Both directions continue where
 * they stopped: the computer's cursor and the own revision are stored only for what was applied.
 */
class LibrarySync(
    private val library: SharedLibrary,
    /** The original is confirmed and may move to the ordinary cache. */
    private val onConfirmed: (LocalOriginal) -> Unit = {},
) {
    private val locks = ConcurrentHashMap<String, ReentrantLock>()

    data class Result(val pulled: Int, val pushed: Int, val filesLeft: Int)

    /** Reads what is new, then tells what is new here. */
    fun sync(remote: LibraryRemote, pull: Boolean = true, shouldStop: () -> Boolean = { false }): Result =
        locks.getOrPut(remote.id) { ReentrantLock() }.withLock {
            retryRefused(remote)
            val read = pull || library.cursor(remote.id) == null
            val pulled = if (read) pull(remote, shouldStop) else 0
            val pushed = push(remote, shouldStop)
            if (read) loadTexts(remote, shouldStop)
            Result(pulled, pushed, sendFiles(remote, shouldStop))
        }

    private fun pull(remote: LibraryRemote, shouldStop: () -> Boolean): Int {
        var count = 0
        while (true) {
            check(shouldStop)
            val cursor = library.cursor(remote.id)
            val page = remote.pull(cursor)
            if (page.cursor.isEmpty() || page.more && page.cursor == cursor) throw IOException("Invalid collections cursor")
            library.apply(remote.id, page)
            count += page.collections.size + page.items.size
            if (!page.more) break
        }
        library.pulled(remote.id)
        return count
    }

    private fun push(remote: LibraryRemote, shouldStop: () -> Boolean): Int {
        var count = 0
        while (true) {
            check(shouldStop)
            val batch = library.changesFor(remote.id) ?: return count
            send(remote, batch.page)
            library.acknowledge(remote.id, batch.upTo)
            count += batch.page.collections.size + batch.page.items.size
            if (!batch.more) return count
        }
    }

    private val retriedAt = ConcurrentHashMap<String, Long>()

    /** A computer that was updated since can read what it refused before. */
    private fun retryRefused(remote: LibraryRemote) {
        val now = System.nanoTime()
        if (retriedAt[remote.id]?.let { now - it < RETRY_NANOS } == true) return
        val page = library.refusedBy(remote.id) ?: return
        retriedAt[remote.id] = now
        try {
            remote.push(page)
        } catch (_: LibraryPageRefused) {
            return
        }
        library.understands(remote.id)
    }

    /** A page is refused as a whole, so one entry the computer cannot read must not hold back the others. */
    private fun send(remote: LibraryRemote, page: LibraryPage) {
        val entries = page.collections.size + page.items.size
        if (entries == 0) return
        try {
            remote.push(page)
        } catch (e: LibraryPageRefused) {
            if (entries == 1) return library.refused(remote.id, page)
            for (entry in page.collections) send(remote, page.copy(collections = listOf(entry), items = emptyList()))
            for (entry in page.items) send(remote, page.copy(collections = emptyList(), items = listOf(entry)))
        }
    }

    /**
     * A file stays here until a computer has shown that it has all of it. Not asking for it is no
     * proof, because the computer may keep the collection private.
     */
    private fun sendFiles(remote: LibraryRemote, shouldStop: () -> Boolean): Int {
        var left = 0
        for (original in library.originals()) {
            check(shouldStop)
            val page = library.itemPage(original.uid) ?: continue
            if (page.items.single().content?.v?.sha256 != original.sha256) {
                left++
                continue
            }
            val wanted = try {
                original.sha256 in remote.push(page)
            } catch (_: LibraryPageRefused) {
                false
            }
            if (if (wanted) remote.upload(original, shouldStop) else remote.has(original)) {
                library.confirmed(original.sha256)
                onConfirmed(original)
            } else left++
        }
        return left
    }

    private fun loadTexts(remote: LibraryRemote, shouldStop: () -> Boolean) {
        for (item in library.missingPreviews(TEXTS_PER_SYNC)) {
            check(shouldStop)
            remote.text(item, SharedLibrary.MAX_TEXT_BYTES)?.let { library.preview(item.sha256!!, it) }
        }
    }

    private fun check(shouldStop: () -> Boolean) { if (shouldStop()) throw UploadInterrupted() }

    private companion object {
        const val TEXTS_PER_SYNC = 20
        const val RETRY_NANOS = 3_600_000_000_000
    }
}

package dev.cloudwind.core

/**
 * When to look at the cloud next while the app is on screen: soon after the user changed something,
 * and now and then as long as a computer is missing that would have brought the news. [clock] counts
 * milliseconds and never jumps.
 */
class CloudSchedule(private val clock: () -> Long) {
    private var asked = false
    private var firstEdit: Long? = null
    private var lastEdit = 0L
    private var endedAt: Long? = null
    private var watchUntil = 0L
    private var pause = 0L
    private var wakeAt: Long? = null
    private var relayAt: Long? = null

    @Synchronized fun relayIn(wait: Long) {
        val at = clock() + wait.coerceAtLeast(1_000)
        relayAt = minOf(relayAt ?: at, at)
    }
    private data class Hint(val attempt: Int, val at: Long)
    private val hints = LinkedHashMap<String, Hint>()
    private var checking = emptyMap<String, Hint>()

    @Synchronized fun hint(keys: List<String>) {
        val now = clock()
        for (key in keys) if (hints.size < 256) hints[key] = Hint(0, now)
    }

    @Synchronized fun looked(has: (String) -> Boolean) {
        val now = clock()
        for ((key, hint) in checking) {
            if (hints[key] !== hint) continue
            if (has(key) || hint.attempt >= LOOK_RETRIES.size) hints.remove(key)
            else hints[key] = Hint(hint.attempt + 1, now + LOOK_RETRIES[hint.attempt])
        }
        checking = emptyMap()
    }

    /** There are changes that no finished pass has included. */
    @get:Synchronized var unsaved = false
        private set

    /** The next pass begins at once. */
    @Synchronized fun ask() {
        asked = true
        pause = 0
    }

    @Synchronized fun reset() {
        asked = false
        firstEdit = null
        endedAt = null
        watchUntil = 0
        pause = 0
        wakeAt = null
        relayAt = null
        hints.clear()
        checking = emptyMap()
        unsaved = false
    }

    @Synchronized fun edited() {
        unsaved = true
        lastEdit = clock()
        firstEdit = firstEdit ?: lastEdit
    }

    /** Another device is about to answer. */
    @Synchronized fun watch() { watchUntil = clock() + WATCH_MS }

    /** Everything known so far goes into the pass that begins. True when it is more than a look. */
    @Synchronized fun started(): Boolean {
        if (relayAt?.let { it <= clock() } == true) relayAt = null
        checking = hints.filterValues { it.at <= clock() }
        val wanted = asked || firstEdit != null
        asked = false
        firstEdit = null
        wakeAt = null
        return wanted
    }

    /** [wakeIn] is how long until something is due without another change. */
    @Synchronized fun succeeded(wakeIn: Long?) {
        endedAt = clock()
        pause = 0
        unsaved = firstEdit != null
        wake(wakeIn)
    }

    /** Files that could not be sent are tried again after [wakeIn]. */
    @Synchronized fun wake(wakeIn: Long?) { wakeAt = wakeIn?.let { clock() + it.coerceAtLeast(1_000) } }

    @Synchronized fun failed() {
        endedAt = clock()
        pause = (pause * 2).coerceIn(RETRY_MS, RETRY_MAX_MS)
    }

    /** Milliseconds until the next pass, or null when nothing is to be done until something happens. */
    @Synchronized fun due(allConnected: Boolean, hubConnected: Boolean = false): Long? {
        if (asked) return 0
        val now = clock()
        val ended = endedAt ?: return 0
        val times = arrayListOf<Long>()
        firstEdit?.let { times += minOf(lastEdit + QUIET_MS, it + LATEST_MS) }
        if (pause > 0) times += ended + pause else {
            wakeAt?.let { times += it }
            relayAt?.let { times += it }
            hints.values.minOfOrNull { it.at }?.let(times::add)
            if (hubConnected) times += ended + HUB_POLL_MS
            else {
                if (now < watchUntil) times += ended + WATCH_EVERY_MS
                if (!allConnected) times += ended + POLL_MS
            }
        }
        return times.minOrNull()?.let { (it - now).coerceAtLeast(0) }
    }

    companion object {
        const val QUIET_MS = 10_000L
        const val LATEST_MS = 60_000L
        const val POLL_MS = 60_000L
        const val WATCH_EVERY_MS = 5_000L
        const val WATCH_MS = 180_000L
        private const val HUB_POLL_MS = 15 * 60_000L
        private val LOOK_RETRIES = longArrayOf(2_000, 2_000, 4_000)
        private const val RETRY_MS = 5_000L
        private const val RETRY_MAX_MS = 900_000L
    }
}

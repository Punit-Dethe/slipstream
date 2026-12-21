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

    /** There are changes that no finished pass has included. */
    @get:Synchronized var unsaved = false
        private set

    /** The next pass begins at once. */
    @Synchronized fun ask() {
        asked = true
        pause = 0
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
    @Synchronized fun due(allConnected: Boolean): Long? {
        if (asked) return 0
        val now = clock()
        val ended = endedAt ?: return 0
        val times = arrayListOf<Long>()
        firstEdit?.let { times += minOf(lastEdit + QUIET_MS, it + LATEST_MS) }
        if (pause > 0) times += ended + pause else {
            wakeAt?.let { times += it }
            if (now < watchUntil) times += ended + WATCH_EVERY_MS
            if (!allConnected) times += ended + POLL_MS
        }
        return times.minOrNull()?.let { (it - now).coerceAtLeast(0) }
    }

    companion object {
        const val QUIET_MS = 10_000L
        const val LATEST_MS = 60_000L
        const val POLL_MS = 60_000L
        const val WATCH_EVERY_MS = 5_000L
        const val WATCH_MS = 180_000L
        private const val RETRY_MS = 5_000L
        private const val RETRY_MAX_MS = 900_000L
    }
}

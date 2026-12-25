package dev.cloudwind.app

import android.content.Context
import android.os.SystemClock
import dev.cloudwind.core.LanRevoked

data class SendTarget(val id: String, val name: String)

/** Where a Quick Send can go when the user has several computers. */
internal object SendTargets {
    private const val FIRST_ANSWER_MS = 3_000L
    private const val OTHERS_MS = 1_200L

    /**
     * The computers to choose from, last used first. Empty when there is nothing to choose: then the
     * first computer that answers gets it. Looks for computers, so it can take a few seconds.
     */
    fun choices(ctx: Context): List<SendTarget> {
        if ((YourDevices.current(ctx)?.reachable?.size ?: 0) < 2) return emptyList()
        val started = SystemClock.elapsedRealtime()
        var firstAt = 0L
        val found = LinkedHashSet<String>()
        try {
            DeviceLinks.eachReachable(ctx, shouldStop = {
                val now = SystemClock.elapsedRealtime()
                now - started > FIRST_ANSWER_MS || firstAt > 0L && now - firstAt > OTHERS_MS
            }) { lan ->
                lan.computerId?.let(found::add)
                if (firstAt == 0L) firstAt = SystemClock.elapsedRealtime()
                true
            }
        } catch (e: LanRevoked) {
            RevocationHandler.handleRevoked(ctx, e)
            return emptyList()
        }
        return choices(ctx, found)
    }

    /** Whether there is a computer this phone can send to, now or later. */
    fun any(ctx: Context): Boolean = YourDevices.current(ctx)?.computers?.isNotEmpty() ?: SecureStore(ctx).hasPairing()

    /** The same for computers already known to be reachable. */
    fun choices(ctx: Context, reachable: Set<String>): List<SendTarget> {
        val computers = YourDevices.current(ctx)?.computers.orEmpty()
            .filter { it.id in reachable }.map { SendTarget(it.id, it.name.v) }
        return if (computers.size < 2) emptyList() else ordered(computers, Settings(ctx).sendTargets)
    }

    fun ordered(computers: List<SendTarget>, recent: List<String>): List<SendTarget> {
        val place = recent.withIndex().associate { (index, id) -> id to index }
        return computers.sortedWith(compareBy<SendTarget> { place[it.id] ?: Int.MAX_VALUE }.thenBy { it.name.lowercase() })
    }

    fun used(ctx: Context, id: String) {
        val settings = Settings(ctx)
        settings.sendTargets = listOf(id) + settings.sendTargets.filter { it != id }
    }
}

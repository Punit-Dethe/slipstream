package dev.cloudwind.core

import java.security.MessageDigest
import kotlinx.serialization.Serializable

/** One value and the time of the action that set it. */
@Serializable data class Field<T>(val v: T, val t: String) {
    override fun toString() = "Field($t)"
}

@Serializable data class ClockState(val millis: Long = 0, val counter: Int = 0) : Comparable<ClockState> {
    override fun compareTo(other: ClockState) = compareValuesBy(this, other, ClockState::millis, ClockState::counter)
    fun next() = if (counter == 0xffff) ClockState(millis + 1) else copy(counter = counter + 1)
}

/** Stamps `<ms 12hex>-<counter 4hex>-<first 16 hex of the device id>`, ordered as plain text. */
object Stamps {
    const val MAX_AHEAD_MS = 86_400_000L
    private val pattern = Regex("[0-9a-f]{12}-[0-9a-f]{4}-[0-9a-f]{16}")

    fun valid(stamp: String) = pattern.matches(stamp)

    fun format(at: ClockState, device: String): String {
        val out = CharArray(34)
        hex(out, 0, 12, at.millis)
        out[12] = '-'
        hex(out, 13, 4, at.counter.toLong())
        out[17] = '-'
        device.toCharArray(out, 18, 0, 16)
        return String(out)
    }

    fun clock(stamp: String): ClockState? = if (stamp.length < 17) null else runCatching {
        ClockState(stamp.substring(0, 12).toLong(16), stamp.substring(13, 17).toInt(16))
    }.getOrNull()

    /**
     * The latest time that counts, in the list of devices too (docs/DEVICE_GROUP.md). The own clock is
     * part of it, so that a phone whose time falls back does not lose the devices it knows.
     */
    fun latest(clock: ClockState, now: Long) = maxOf(now + MAX_AHEAD_MS, clock.millis)

    fun counts(stamp: String, latest: Long) = clock(stamp)?.let { it.millis <= latest } ?: true

    /** The clock after it has seen [stamp]. Times more than a day ahead never move it. */
    fun observe(clock: ClockState, stamp: String, now: Long): ClockState {
        val seen = clock(stamp) ?: return clock
        return if (seen > clock && seen.millis <= now + MAX_AHEAD_MS) seen else clock
    }

    fun tick(clock: ClockState, now: Long): ClockState = if (now > clock.millis) ClockState(now) else clock.next()

    private fun hex(out: CharArray, at: Int, count: Int, value: Long) {
        for (i in 0 until count) out[at + i] = HEX[(value ushr (4 * (count - 1 - i))).toInt() and 15]
    }
}

private const val HEX = "0123456789abcdef"

internal fun hexOf(bytes: ByteArray): String {
    val out = CharArray(bytes.size * 2)
    for (i in bytes.indices) {
        val b = bytes[i].toInt()
        out[i * 2] = HEX[(b ushr 4) and 15]
        out[i * 2 + 1] = HEX[b and 15]
    }
    return String(out)
}

internal fun sha256Hex(bytes: ByteArray): String = hexOf(MessageDigest.getInstance("SHA-256").digest(bytes))

internal fun isHex(value: String, length: Int) =
    value.length == length && value.all { it in '0'..'9' || it in 'a'..'f' }

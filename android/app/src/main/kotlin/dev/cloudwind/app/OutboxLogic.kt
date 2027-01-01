package dev.cloudwind.app

import dev.cloudwind.core.Crypto
import dev.cloudwind.core.Outbox
import java.io.File
import java.io.InputStream
import java.net.URI
import java.net.URLDecoder
import java.net.URLEncoder
import java.security.MessageDigest

/**
 * Pure helpers for things arriving from the PC's shelf (no Android types, so they're JVM-tested).
 * The Android side lives in [OutboxReceiver].
 */
object ReceivedNaming {
    private const val FALLBACK = "Received file"
    private const val MAX_LEN = 120
    /** Android takes 255 bytes in a name, and the shelf cache puts a 64 character hash in front. */
    private const val MAX_BYTES = 180

    /** Change the text direction and can make an ending look like another one; same list as the PC and iPhone. */
    private val DIRECTION_CONTROLS = Regex("[\\u061C\\u200E\\u200F\\u202A-\\u202E\\u2066-\\u2069]")

    private val KNOWN = mapOf(
        "jpg" to "image/jpeg", "jpeg" to "image/jpeg", "png" to "image/png", "gif" to "image/gif", "webp" to "image/webp",
        "heic" to "image/heic", "mp4" to "video/mp4", "mov" to "video/quicktime", "mkv" to "video/x-matroska",
        "mp3" to "audio/mpeg", "m4a" to "audio/mp4", "pdf" to "application/pdf", "txt" to "text/plain",
        "zip" to "application/zip", "apk" to "application/vnd.android.package-archive", "csv" to "text/csv",
        "docx" to "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xlsx" to "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
    )

    /** A safe single-segment file name: no folders, control or reserved characters, hidden-file dots, or huge length. */
    fun sanitize(raw: String?): String {
        val cleaned = raw.orEmpty()
            .substringAfterLast('/')
            .substringAfterLast('\\')
            .replace(DIRECTION_CONTROLS, "")
            .replace(Regex("[\\p{Cntrl}<>:\"|?*]"), "_")
            .trim()
            .trimStart('.')
            .trimEnd('.', ' ')
            .trim()
        val name = cleaned.ifEmpty { FALLBACK }
        if (name.length <= MAX_LEN && name.toByteArray().size <= MAX_BYTES) return name
        val (stem, ext) = splitExt(name)
        var end = minOf(stem.length, MAX_LEN - ext.length)
        while (end > 0 && (stem.take(end) + ext).toByteArray().size > MAX_BYTES) end--
        // Never half of a character that takes two places.
        if (end > 0 && stem[end - 1].isHighSurrogate()) end--
        return stem.take(end).trimEnd() + ext
    }

    /** "photo.jpg" -> ("photo", ".jpg"); "archive" -> ("archive", ""). A leading dot or a long tail isn't an extension. */
    fun splitExt(name: String): Pair<String, String> {
        val dot = name.lastIndexOf('.')
        if (dot <= 0 || dot == name.lastIndex || name.length - dot > 11) return name to ""
        return name.substring(0, dot) to name.substring(dot)
    }

    /** "name.ext", or the first free "name (n).ext". */
    fun unique(name: String, taken: (String) -> Boolean): String {
        if (!taken(name)) return name
        val (stem, ext) = splitExt(name)
        for (n in 1..999) {
            val candidate = "$stem ($n)$ext"
            if (!taken(candidate)) return candidate
        }
        return "$stem (${System.currentTimeMillis()})$ext"
    }

    /**
     * Final (name, mime). When the name has a recognised extension its MIME wins, so Android never "fixes" the
     * extension behind our back; otherwise the PC's MIME is used and its extension appended.
     * "Just bytes" says nothing about the file, so its name stays as it is.
     */
    fun resolve(
        rawName: String?,
        mime: String?,
        extToMime: (String) -> String? = { null },
        mimeToExt: (String) -> String? = { null },
    ): Pair<String, String> {
        val name = sanitize(rawName)
        val ext = splitExt(name).second.removePrefix(".").lowercase()
        val fromExt = ext.takeIf { it.isNotEmpty() }?.let { KNOWN[it] ?: extToMime(it) }
        if (fromExt != null) return name to fromExt
        val given = mime?.trim()?.lowercase()?.takeIf { Regex("^[a-z0-9.+-]+/[a-z0-9.+-]+$").matches(it) && it != "*/*" }
        if (given != null && given != "application/octet-stream" && ext.isEmpty()) {
            val add = KNOWN.entries.firstOrNull { it.value == given }?.key ?: mimeToExt(given)
            if (add != null) return sanitize("$name.$add") to given
        }
        return name to (given ?: "application/octet-stream")
    }
}

enum class FromPcAction(val label: String) { COPY("Copy"), OPEN("Open"), VIEW("View") }

object OutboxActions {
    /** The only links the app opens itself; other schemes could start any app on the phone. */
    fun opensInBrowser(url: String): Boolean = Regex("^https?://\\S+$", RegexOption.IGNORE_CASE).matches(url.trim())

    /** An http(s) URL we can hand to a browser. Anything else is treated as plain text. */
    fun isWebLink(text: String?): Boolean {
        val t = text?.trim().orEmpty()
        if (t.isEmpty() || t.any { it.isWhitespace() }) return false
        return try {
            val u = URI(t)
            (u.scheme.equals("http", true) || u.scheme.equals("https", true)) && !u.host.isNullOrEmpty()
        } catch (e: Exception) {
            false
        }
    }

    /** Buttons for an arrived item; the first one is also what tapping the notification body does. */
    fun forItem(kind: String, text: String?): List<FromPcAction> = when (kind) {
        Outbox.FILE -> listOf(FromPcAction.VIEW)
        Outbox.LINK -> if (isWebLink(text)) listOf(FromPcAction.OPEN, FromPcAction.COPY) else listOf(FromPcAction.COPY)
        else -> listOf(FromPcAction.COPY)
    }

    /** Stable notification id per outbox item, clear of the app's other notification ids (1..9). */
    fun notificationId(itemId: String): Int =
        1000 + ((itemId.take(7).toLongOrNull(16) ?: itemId.hashCode().toLong().and(0x7fffffff)) % 1_000_000).toInt()
}

/**
 * Outbox ids already handled, with when (epoch seconds). Kept for [KEEP_SECS] so a lost ack (the PC offers the
 * item again) produces an ack, not a second file or notification.
 */
class DeliveredIds(entries: Map<String, Long> = emptyMap()) {
    private val map = LinkedHashMap(entries)

    operator fun contains(id: String) = map.containsKey(id.lowercase())

    fun add(id: String, nowSecs: Long) { map.remove(id.lowercase()); map[id.lowercase()] = nowSecs }

    fun prune(nowSecs: Long, keepSecs: Long = KEEP_SECS, max: Int = MAX) {
        map.entries.removeAll { nowSecs - it.value > keepSecs }
        while (map.size > max) map.remove(map.keys.first())
    }

    val size get() = map.size

    fun encode(): String = map.entries.joinToString("\n") { "${it.key}\t${it.value}" }

    companion object {
        const val KEEP_SECS = 30L * 86400
        const val MAX = 2000

        fun decode(raw: String?): DeliveredIds = DeliveredIds(
            raw.orEmpty().lineSequence().mapNotNull { line ->
                val p = line.trim().split('\t')
                val at = p.getOrNull(1)?.toLongOrNull()
                if (p.size == 2 && Outbox.isValidId(p[0]) && at != null) p[0].lowercase() to at else null
            }.toMap(),
        )
    }
}

/** One row of the "From your PC" list. Files carry their Downloads content URI; text/links carry the text. */
data class ReceivedEntry(
    val id: String,
    val kind: String,
    val title: String,
    val text: String? = null,
    val uri: String? = null,
    val mime: String? = null,
    val size: Long = 0,
    val at: Long = 0,
) {
    val actions get() = OutboxActions.forItem(kind, text)

    companion object {
        const val MAX = 50

        private fun enc(s: String?) = if (s == null) "~" else URLEncoder.encode(s, "UTF-8")
        private fun dec(s: String) = if (s == "~") null else URLDecoder.decode(s, "UTF-8")

        fun encode(list: List<ReceivedEntry>): String = list.joinToString("\n") { e ->
            listOf(e.id, e.kind, enc(e.title), enc(e.text), enc(e.uri), enc(e.mime), e.size.toString(), e.at.toString()).joinToString("\t")
        }

        fun decode(raw: String?): List<ReceivedEntry> = raw.orEmpty().lineSequence().mapNotNull { line ->
            val p = line.split('\t')
            if (p.size < 8) return@mapNotNull null
            try {
                ReceivedEntry(p[0], p[1], dec(p[2]).orEmpty(), dec(p[3]), dec(p[4]), dec(p[5]), p[6].toLong(), p[7].toLong())
            } catch (e: Exception) {
                null
            }
        }.toList()

        /** Newest first, one row per id, capped. */
        fun prepend(list: List<ReceivedEntry>, e: ReceivedEntry, max: Int = MAX) =
            (listOf(e) + list.filter { it.id != e.id }).take(max)

        /** Short single-line title for a text/link body. */
        fun titleFor(text: String): String {
            val one = text.trim().replace(Regex("\\s+"), " ")
            return if (one.length <= 80) one else one.take(79) + "…"
        }
    }
}

/** A >100 MB PC -> phone outbox file waiting for the user's explicit Download tap (reachable even if the notification was swiped). */
data class PendingOutboxDownload(
    val id: String,
    val name: String,
    val size: Long,
    val mime: String? = null,
    val created: Long = 0,
    val approved: Boolean = false,
) {
    companion object {
        private fun enc(s: String?) = if (s == null) "~" else URLEncoder.encode(s, "UTF-8")
        private fun dec(s: String) = if (s == "~") null else URLDecoder.decode(s, "UTF-8")

        fun encode(list: List<PendingOutboxDownload>): String = list.joinToString("\n") { e ->
            listOf(
                e.id,
                enc(e.name),
                e.size.toString(),
                enc(e.mime),
                e.created.toString(),
                if (e.approved) "1" else "0",
            ).joinToString("\t")
        }

        fun decode(raw: String?): List<PendingOutboxDownload> = raw.orEmpty().lineSequence().mapNotNull { line ->
            val p = line.split('\t')
            if (p.size < 5) return@mapNotNull null
            try {
                val id = p[0]
                if (!Outbox.isValidId(id)) return@mapNotNull null
                PendingOutboxDownload(
                    id = id,
                    name = dec(p[1]).orEmpty().ifBlank { "Received file" },
                    size = p[2].toLong().coerceAtLeast(0L),
                    mime = dec(p[3]),
                    created = p[4].toLong(),
                    approved = p.getOrNull(5) == "1",
                )
            } catch (_: Exception) {
                null
            }
        }.toList()

        /**
         * Merges newly seen >100 MB deferred items with previously persisted pending downloads.
         * Drops items in [deliveredOrGoneIds], and when [listingComplete] is true, drops items
         * that are no longer listed on the PC.
         */
        fun reconcile(
            existing: List<PendingOutboxDownload>,
            deferred: List<PendingOutboxDownload>,
            listedIds: Set<String>,
            listingComplete: Boolean,
            deliveredOrGoneIds: Set<String> = emptySet(),
        ): List<PendingOutboxDownload> {
            val byId = LinkedHashMap<String, PendingOutboxDownload>()
            for (item in existing) {
                if (item.id in deliveredOrGoneIds) continue
                if (listingComplete && item.id !in listedIds) continue
                byId[item.id] = item
            }
            for (item in deferred) {
                if (item.id in deliveredOrGoneIds) continue
                val prev = byId[item.id]
                byId[item.id] = item.copy(approved = prev?.approved == true || item.approved)
            }
            return byId.values.sortedByDescending { it.created }
        }
    }
}

/** How long the visible-app loop rests before the next outbox check. Pure, so the "no busy loop" rule is tested. */
object OutboxPolling {
    private const val SEC = 1000L

    /**
     * [prevMs] is the last rest (for backing off), [elapsedMs] how long this check took. A long-poll that waited
     * and found nothing goes straight back to waiting; a PC that answers instantly with nothing (or with items we
     * can't take yet) is not hammered.
     */
    fun nextDelayMs(outcome: OutboxReceiver.Outcome, prevMs: Long, elapsedMs: Long): Long = when (outcome) {
        is OutboxReceiver.Outcome.Checked -> when {
            outcome.received > 0 -> 0L
            outcome.offered > outcome.deferred -> (prevMs * 2).coerceIn(3 * SEC, 5 * 60 * SEC) // broken off or stuck: soon, then slower
            // Only big files waiting for the user's "Download" tap (which schedules its own check): the PC
            // answers at once while they're listed, so rest long instead of re-asking.
            outcome.offered > 0 -> 5 * 60 * SEC
            elapsedMs < 5 * SEC -> 3 * SEC // the PC didn't hold the request open
            else -> 0L
        }
        OutboxReceiver.Outcome.PcNotFound -> (prevMs * 2).coerceIn(10 * SEC, 2 * 60 * SEC)
        OutboxReceiver.Outcome.OffNetwork -> 15 * SEC
        OutboxReceiver.Outcome.Unsupported -> 10 * 60 * SEC
        OutboxReceiver.Outcome.Busy -> 5 * SEC
        OutboxReceiver.Outcome.Unpaired -> 10 * SEC
        OutboxReceiver.Outcome.Revoked -> 0L
        OutboxReceiver.Outcome.Stopped -> 0L
    }
}

/**
 * Pure download integrity & policy helpers shared by [OutboxReceiver] and [ShelfCache].
 * Streaming SHA-256 uses a fixed 64 KiB buffer so RAM stays flat even on multi-GB files.
 */
object DownloadIntegrity {
    /** Minimum free storage left untouched when downloading files from the PC. */
    const val FREE_SPACE_RESERVE_BYTES: Long = 128L * 1024L * 1024L

    /** PC -> phone outbox files up to 100 MB auto-download on Wi-Fi; larger files prompt first. */
    const val OUTBOX_AUTO_DOWNLOAD_MAX_BYTES: Long = 100L * 1024L * 1024L

    private const val BUF = 64 * 1024

    sealed interface VerifyResult {
        data object Ok : VerifyResult
        data class SizeMismatch(val expected: Long, val actual: Long) : VerifyResult
        data class HashMismatch(val expected: String, val actual: String) : VerifyResult
    }

    fun shouldAutoDownloadOutbox(sizeBytes: Long): Boolean =
        sizeBytes <= OUTBOX_AUTO_DOWNLOAD_MAX_BYTES

    fun hasEnoughSpace(
        availableBytes: Long,
        neededBytes: Long,
        reserveBytes: Long = FREE_SPACE_RESERVE_BYTES,
    ): Boolean {
        if (neededBytes <= 0L) return true
        return availableBytes >= neededBytes + reserveBytes
    }

    /** Computes `(totalBytes, lowercaseHexSha256)` in a single streaming pass. */
    fun hashStream(input: InputStream): Pair<Long, String> {
        val md = MessageDigest.getInstance("SHA-256")
        val buf = ByteArray(BUF)
        var total = 0L
        while (true) {
            val n = input.read(buf)
            if (n < 0) break
            md.update(buf, 0, n)
            total += n
        }
        return total to Crypto.hex(md.digest())
    }

    /** Verifies exact expected size (when > 0) and SHA-256 digest (when provided) over [input]. */
    fun verifyStream(input: InputStream, expectedSize: Long, expectedSha256: String?): VerifyResult {
        val normSha = Outbox.normalizeSha256(expectedSha256)
        val (actualSize, actualSha) = hashStream(input)
        if (expectedSize > 0L && actualSize != expectedSize) {
            return VerifyResult.SizeMismatch(expectedSize, actualSize)
        }
        if (normSha != null && !MessageDigest.isEqual(actualSha.toByteArray(), normSha.toByteArray())) {
            return VerifyResult.HashMismatch(normSha, actualSha)
        }
        return VerifyResult.Ok
    }

    /** Verifies a completed (including Range-resumed) file on disk before publishing/exposing it. */
    fun verifyFile(file: File, expectedSize: Long, expectedSha256: String?): VerifyResult {
        if (!file.isFile) return VerifyResult.SizeMismatch(expectedSize, 0L)
        val len = file.length()
        if (expectedSize > 0L && len != expectedSize) {
            return VerifyResult.SizeMismatch(expectedSize, len)
        }
        val normSha = Outbox.normalizeSha256(expectedSha256) ?: return VerifyResult.Ok
        return file.inputStream().buffered().use { verifyStream(it, expectedSize, normSha) }
    }
}

/**
 * Loops [OutboxReceiver.check] across 100-item pages up to [MAX_ITEMS_PER_RUN] (500) so large PC
 * bursts drain in a single worker wakeup instead of waiting 15 minutes per 100-item batch.
 */
object OutboxDrainLoop {
    const val MAX_ITEMS_PER_RUN = 500

    data class DrainSummary(
        val lastOutcome: OutboxReceiver.Outcome,
        val totalReceived: Int,
        val totalAcknowledged: Int,
        val pages: Int,
    )

    fun drain(
        maxItems: Int = MAX_ITEMS_PER_RUN,
        pageLimit: Int = Outbox.MAX_LISTED,
        shouldStop: () -> Boolean = { false },
        fetchPage: () -> OutboxReceiver.Outcome,
    ): DrainSummary {
        var totalReceived = 0
        var totalAcknowledged = 0
        var totalHandled = 0
        var pages = 0
        var last: OutboxReceiver.Outcome = OutboxReceiver.Outcome.Stopped

        while (!shouldStop() && totalHandled < maxItems) {
            val outcome = fetchPage()
            last = outcome
            pages++
            if (outcome !is OutboxReceiver.Outcome.Checked) break
            totalReceived += outcome.received
            totalAcknowledged += outcome.acknowledged
            val progressed = maxOf(outcome.received, outcome.acknowledged)
            totalHandled += progressed
            if (outcome.offered < pageLimit || progressed == 0) break
        }

        return DrainSummary(
            lastOutcome = last,
            totalReceived = totalReceived,
            totalAcknowledged = totalAcknowledged,
            pages = pages,
        )
    }
}

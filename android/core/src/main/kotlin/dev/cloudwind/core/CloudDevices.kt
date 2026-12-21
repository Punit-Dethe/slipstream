package dev.cloudwind.core

import dev.cloudwind.core.CloudException.Reason
import java.io.File
import java.io.IOException
import java.nio.ByteBuffer
import kotlinx.serialization.Serializable
import kotlinx.serialization.builtins.ListSerializer

/** The list of devices as the app keeps it. Changes are serialized, and stored before they count. */
interface DeviceKeeper {
    val list: DeviceList?
    /** Throws [LanRevoked] when the result no longer has this phone in it. */
    fun change(edit: (DeviceList) -> DeviceList)
    fun sign(text: String): String
}

/** A computer that signed in to the same account: to be added, or [waiting] for the user to confirm there. */
data class DeviceCard(
    val id: String,
    val name: String,
    val os: String,
    /** Names of other devices that come along. */
    val brings: List<String>,
    /** Both screens show the same six digits. */
    val check: String,
    val alreadyAdded: Boolean,
    val waiting: Boolean,
    /** Which request this is, so that one that changed meanwhile is not answered. */
    val revision: String = "",
)

enum class DeviceDecision { ADD, NOT_NOW, IGNORE }

/** What one device tells about itself, signed by its own key over the exact text of its list. */
internal class Introduction(val id: String, val since: Long, val at: Long, val members: List<DeviceMember>, private val digest: String) {
    val writer: DeviceMember get() = members.first { it.id == id }
    val revision: String get() = sha256Hex(input(id, since, at, digest).toByteArray())

    @Serializable private class Envelope(val v: Int, val id: String, val since: Long, val at: Long, val sig: String)

    companion object {
        const val MAX_BYTES = 256 * 1024
        private val records = ListSerializer(DeviceMember.serializer())
        private val path = Regex(Regex.escape(CloudWire.DEVICE) + "([0-9a-f]{64})/[0-9a-f]{32}\\.json")

        fun writer(key: String): String? = path.matchEntire(key)?.groupValues?.get(1)
        fun key(id: String) = CloudWire.DEVICE + id + "/" + randomId() + ".json"
        fun list(members: List<DeviceMember>): String = groupJson.encodeToString(records, members)
        private fun input(id: String, since: Long, at: Long, digest: String) = "slipstream-device/1\n$id\n$since\n$at\n$digest"

        fun encode(id: String, since: Long, at: Long, list: String, sign: (String) -> String) =
            """{"v":1,"id":"$id","since":$since,"at":$at,"members":$list,"sig":"${sign(input(id, since, at, sha256Hex(list.toByteArray())))}"}"""

        /** [now] is null for one that was checked before. */
        fun decode(key: String, text: String, now: Long?): Introduction? = try {
            val envelope = groupJson.decodeFromString(Envelope.serializer(), text)
            val list = membersIn(text).orEmpty()
            val members = groupJson.decodeFromString(records, list)
            val digest = sha256Hex(list.toByteArray())
            Introduction(envelope.id, envelope.since, envelope.at, members, digest).takeIf {
                now == null || envelope.v == 1 && it.id == writer(key) && it.since > 0 && it.at >= it.since && it.at <= now + Stamps.MAX_AHEAD_MS &&
                    members.size <= DeviceGroup.LIMIT && members.distinctBy(DeviceMember::id).size == members.size &&
                    DeviceGroup(members).introduces(it.id) && GroupIdentity.verify(it.writer, input(it.id, it.since, it.at, digest), envelope.sig)
            }
        } catch (_: IllegalArgumentException) {
            null
        }

        /** The text of `members` exactly as it was written, from a valid object. Null when there is not one list. */
        private fun membersIn(text: String): String? {
            var depth = 0
            var name = ""
            var start = -1
            var found: String? = null
            var i = 0
            while (i < text.length) {
                when (text[i]) {
                    '"' -> {
                        val from = ++i
                        while (text[i] != '"') i += if (text[i] == '\\') 2 else 1
                        if (depth == 1) name = text.substring(from, i)
                    }
                    '{', '[' -> if (++depth == 2 && name == "members") {
                        if (found != null) return null
                        start = i
                    }
                    '}', ']' -> if (--depth == 1 && start >= 0) {
                        found = text.substring(start, i + 1)
                        start = -1
                    }
                }
                i++
            }
            return found
        }
    }
}

/**
 * Adding devices by signing in (docs/CLOUD.md): this phone leaves its signed list in the cloud and
 * reads those of others. Lists of accepted devices are merged as over the local network, a computer
 * that is not one of the devices becomes a question. It shares the change feed of [CloudEngine].
 */
class CloudDevices(
    private val db: SqlDb,
    private val drive: DriveStore,
    private val secrets: CloudSecrets,
    private val keeper: DeviceKeeper,
    private val dir: File,
    private val now: () -> Long = System::currentTimeMillis,
) {
    private val passes = Any()
    private val deciding = Any()
    @Volatile var cards: List<DeviceCard> = emptyList()
        private set

    /** An explicit sign-in is a new request, also to computers that were told to ignore this phone. */
    fun signedIn() { db.run("UPDATE cloud_state SET since = ?", now()) }

    /** Belongs right after the engine has looked for changes. */
    fun sync(stop: () -> Boolean = DriveStore.NEVER) = synchronized(passes) {
        read(stop)
        resolve()
        keeper.list?.let { publish(it, stop) }
    }

    // ==================== What others tell ====================

    private fun read(stop: () -> Boolean) {
        val own = keeper.list?.own ?: return
        for (writer in db.query("SELECT writer FROM cloud_devices d WHERE NOT EXISTS (SELECT 1 FROM cloud_objects o WHERE o.key = d.key)") { it.string(0) }) db.transaction {
            db.run("DELETE FROM cloud_devices WHERE writer = ?", writer)
            // An older one may count again.
            db.run("UPDATE cloud_objects SET read = 0 WHERE key > ? AND key < ?", "${CloudWire.DEVICE}$writer/", "${CloudWire.DEVICE}${writer}0")
        }
        val fresh = db.query(
            "SELECT id, key, size, sha256, modified FROM cloud_objects WHERE key > ? AND key < ? AND read = 0", CloudWire.DEVICE, CloudWire.DEVICE.dropLast(1) + "0",
        ) { DriveObject(it.string(0), it.string(1), it.long(2), it.text(3), it.text(4), null) }
        val results = together(fresh) { file ->
            if (stop()) throw cloudError(Reason.STOPPED)
            val writer = Introduction.writer(file.key)
            val text = if (writer == null || writer == own || file.size > Introduction.MAX_BYTES) null else load(file, stop)
            val found = text?.let { Introduction.decode(file.key, it, now()) }
            db.transaction {
                if (found != null) keep(found, file.key, text)
                db.run("UPDATE cloud_objects SET read = ? WHERE id = ?", if (found != null) 1 else 2, file.id)
            }
        }
        results.firstNotNullOfOrNull { it.exceptionOrNull() }?.let { throw it }
    }

    private fun load(file: DriveObject, stop: () -> Boolean): String? {
        val target = File(dir, "device-" + randomId())
        return try {
            drive.download(file, target, Introduction.MAX_BYTES.toLong(), stop)
            target.readText()
        } catch (e: CloudException) {
            if (e.reason != Reason.MISSING && e.reason != Reason.INVALID) throw e
            null
        } finally {
            target.delete()
        }
    }

    private fun keep(found: Introduction, key: String, text: String) {
        val known = db.first("SELECT at, key FROM cloud_devices WHERE writer = ?", found.id) { it.long(0) to it.string(1) }
        if (known != null && compareValuesBy(found.at to key, known, { it.first }, { it.second }) <= 0) return
        db.run("INSERT OR REPLACE INTO cloud_devices(writer, key, since, at, body) VALUES (?, ?, ?, ?, ?)", found.id, key, found.since, found.at, secrets.seal(text))
        db.run("DELETE FROM cloud_devices WHERE writer NOT IN (SELECT writer FROM cloud_devices ORDER BY at DESC, writer LIMIT ?)", MAX_DEVICES)
    }

    /** Whether a device has signed in to the same account. */
    fun knows(id: String) = db.exists("SELECT 1 FROM cloud_devices WHERE writer = ?", id)

    /** One at a time, as each may be large. */
    private fun introduction(writer: String): Introduction? =
        db.first("SELECT key, body FROM cloud_devices WHERE writer = ?", writer) { it.string(0) to it.string(1) }
            ?.let { (key, body) -> secrets.open(body)?.let { Introduction.decode(key, it, null) } }

    internal enum class Case { MERGE, OFFER, IGNORE }

    internal fun case(list: DeviceList, group: DeviceGroup, found: Introduction): Case {
        val writer = found.writer
        val known = group[found.id]
        if (known?.live == true || group.rejoins(writer)) return Case.MERGE
        val choice = list.choices[found.id]
        val asksAgain = known == null || known.removed?.let { found.since > (Stamps.clock(it.t)?.millis ?: 0) } == true
        val dismissed = choice != null && choice.since >= found.since && now() < choice.until
        // Only computers can admit a device, so two phones have nothing to ask each other.
        return if (writer.live && writer.isComputer && asksAgain && !dismissed && found.at >= now() - MONTH_MS) Case.OFFER else Case.IGNORE
    }

    /** Merges the lists of accepted devices, and works out what to ask the user. */
    fun resolve() = synchronized(deciding) {
        val writers = db.query("SELECT writer FROM cloud_devices ORDER BY writer") { it.string(0) }
        val merged = HashSet<String>()
        // One list can make the writer of another one acceptable.
        do {
            var changed = false
            for (writer in writers) if (writer !in merged) {
                val found = introduction(writer) ?: continue
                keeper.change { list ->
                    val group = DeviceGroup(list.records, list.clock)
                    if (case(list, group, found) != Case.MERGE) return@change list
                    merged += writer
                    if (!group.merge(writer, found.members, now()) && !group.readmit(found.writer, found.members, now())) return@change list
                    changed = true
                    list.with(group)
                }
            }
        } while (changed)

        val list = keeper.list ?: return@synchronized
        val group = DeviceGroup(list.records, list.clock)
        val confirmed = HashSet<String>()
        val questions = ArrayList<DeviceCard>()
        for (writer in writers) {
            val found = introduction(writer) ?: continue
            val there = found.writer.live && found.members.any { it.id == list.own && it.live }
            if (there && group[writer]?.live == true) confirmed += writer
            else if (case(list, group, found) == Case.OFFER) questions += DeviceCard(
                writer, found.writer.name.v, found.writer.os, brings(list, found), checkNumber(list.own, writer), there, false, found.revision,
            )
        }
        val waiting = list.waiting.filterTo(HashSet()) { it !in confirmed && group[it]?.live == true }
        if (waiting != list.waiting) keeper.change { it.copy(waiting = it.waiting intersect waiting) }
        cards = questions + waiting.sorted().map { id ->
            val device = group[id]!!
            DeviceCard(id, device.name.v, device.os, emptyList(), checkNumber(list.own, id), false, true)
        }
    }

    private fun brings(list: DeviceList, found: Introduction): List<String> {
        val group = DeviceGroup(list.records, list.clock)
        group.join(found.id, list.own, found.members, now())
        val known = list.records.mapTo(hashSetOf(found.id)) { it.id }
        return group.snapshot().filter { it.live && it.id !in known }.map { it.name.v }
    }

    /** The user's answer to [card]. The message of an [IOException] can be shown. */
    fun decide(card: DeviceCard, decision: DeviceDecision) {
        synchronized(deciding) {
            val found = introduction(card.id)?.takeIf { it.revision == card.revision } ?: throw IOException("This device request changed. Try again.")
            keeper.change { list ->
                val group = DeviceGroup(list.records, list.clock)
                val gone = "This device can no longer be added."
                if (case(list, group, found) != Case.OFFER) throw IOException(gone)
                if (decision == DeviceDecision.ADD) {
                    if (!group.accept(found.id, list.own, found.members, now(), keeper::sign)) throw IOException(gone)
                    list.with(group).copy(waiting = list.waiting + found.id, choices = list.choices - found.id)
                } else {
                    val until = if (decision == DeviceDecision.IGNORE) Long.MAX_VALUE else now() + DAY_MS
                    val others = (list.choices - found.id).entries.filter { it.value.until > now() }.sortedBy { it.value.since }.takeLast(DeviceGroup.LIMIT - 1)
                    list.copy(choices = others.associate { it.toPair() } + (found.id to DeviceChoice(found.since, until)))
                }
            }
        }
        resolve()
    }

    // ==================== What this phone tells ====================

    private class Told(val key: String, val since: Long, val at: Long, val digest: String, val body: String?)

    private fun told(phase: Int) = db.first("SELECT key, since, at, digest, body FROM cloud_introductions WHERE phase = ?", phase) {
        Told(it.string(0), it.long(1), it.long(2), it.string(3), it.text(4))
    }

    /** Leaves [list] in the cloud unless it is there. The new file comes first, so there is always one. */
    private fun publish(list: DeviceList, stop: () -> Boolean) {
        val since = db.first("SELECT since FROM cloud_state") { it.long(0) } ?: 1
        val members = Introduction.list(list.records)
        val digest = sha256Hex(members.toByteArray())
        val current = told(CURRENT)
        fun Told.fits() = this.since == since && this.digest == digest && Introduction.writer(key) == list.own
        var pending = told(PENDING)
        var body = pending?.takeIf { it.fits() }?.body?.let(secrets::open)
        if (pending != null && body == null) {
            giveUp(pending.key)
            pending = null
        }
        if (pending == null) {
            val there = current?.fits() == true && db.exists("SELECT 1 FROM cloud_objects WHERE key = ?", current.key)
            if (there || list.records.size > DeviceGroup.LIMIT) return clean()
            val at = maxOf(now(), since, (db.first("SELECT max(at) FROM cloud_introductions") { it.text(0)?.toLong() } ?: 0) + 1)
            body = Introduction.encode(list.own, since, at, members, keeper::sign)
            if (body.toByteArray().size > Introduction.MAX_BYTES) return clean()
            pending = Told(Introduction.key(list.own), since, at, digest, null)
            // The name and the text are stored first, so a repeated upload is the same one.
            db.run("INSERT INTO cloud_introductions(key, since, at, digest, phase, body) VALUES (?, ?, ?, ?, ?, ?)",
                pending.key, since, at, digest, PENDING, secrets.seal(body))
        }
        val bytes = body!!.toByteArray()
        val made = drive.put(pending.key, StagedFile(sha256Hex(bytes), bytes.size.toLong()), stop) { bytes.inputStream() }
        db.transaction {
            db.run("UPDATE cloud_introductions SET phase = ? WHERE phase = ?", REPLACED, CURRENT)
            db.run("UPDATE cloud_introductions SET phase = ?, file = ?, body = NULL WHERE key = ?", CURRENT, made.id, made.key)
            db.run("INSERT OR REPLACE INTO cloud_objects(id, key, size, sha256, modified, read) VALUES (?, ?, ?, ?, ?, 1)", made.id, made.key, made.size, made.sha256, made.modified)
            drive.finished(made.key)
        }
        clean()
    }

    /** It may have arrived all the same. */
    private fun giveUp(key: String) = db.transaction {
        db.run("UPDATE cloud_introductions SET phase = ?, body = NULL, file = coalesce(file, (SELECT id FROM cloud_uploads u WHERE u.key = cloud_introductions.key)) WHERE key = ?", REPLACED, key)
        drive.finished(key)
    }

    private fun clean() {
        for ((key, file) in db.query("SELECT key, file FROM cloud_introductions WHERE phase = ?", REPLACED) { it.string(0) to it.text(1) }) {
            for (id in (db.query("SELECT id FROM cloud_objects WHERE key = ?", key) { it.string(0) } + listOfNotNull(file)).distinct()) drive.delete(id)
            db.transaction {
                db.run("DELETE FROM cloud_objects WHERE key = ?", key)
                db.run("DELETE FROM cloud_introductions WHERE key = ?", key)
            }
        }
    }

    /** Signing out: this phone no longer asks to be added. */
    fun withdraw() = synchronized(passes) {
        db.query("SELECT key FROM cloud_introductions WHERE phase != ?", REPLACED) { it.string(0) }.forEach(::giveUp)
        clean()
    }

    /** Leaving the devices: [last] has the signed removal, which the others find here. */
    fun leave(last: DeviceList) = synchronized(passes) { publish(last, DriveStore.NEVER) }

    companion object {
        private const val MAX_DEVICES = 2 * DeviceGroup.LIMIT
        private const val DAY_MS = 24 * 60 * 60_000L
        private const val MONTH_MS = 30 * DAY_MS
        private const val PENDING = 0
        private const val CURRENT = 1
        private const val REPLACED = 2

        fun checkNumber(a: String, b: String): String {
            val digest = Digests.sha256().digest("slipstream-check/1\n${minOf(a, b)}\n${maxOf(a, b)}".toByteArray())
            val number = (ByteBuffer.wrap(digest).int.toLong() and 0xffffffffL) % 1_000_000
            return "%03d %03d".format(java.util.Locale.ROOT, number / 1000, number % 1000)
        }
    }
}

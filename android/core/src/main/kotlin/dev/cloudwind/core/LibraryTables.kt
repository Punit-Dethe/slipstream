package dev.cloudwind.core

import java.security.SecureRandom
import java.util.Base64
import java.util.Locale
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonPrimitive

internal typealias Fields = Map<String, Field<String>>

internal const val CATEGORY = 0
internal const val ITEM = 1
/** Added to a kind for ids that were only valid on this phone. They are never told to other devices. */
internal const val EARLIER = 2
internal const val OWNER = "owner:"
private const val PREVIEW_CHARS = 4000
private const val MAX_RICH_HTML_BYTES = 3072
private val random = SecureRandom()

internal fun randomId(): String = hexOf(ByteArray(16).also(random::nextBytes))
internal fun isMember(field: String) = field == SharedLibrary.ALL_UID || isHex(field, 32)
internal fun keyCollection(key: String): String? = key.indexOf('/').takeIf { it > 0 }?.let { key.substring(0, it) }?.takeIf { isHex(it, 32) }
internal fun quote(value: String?): String = if (value == null) "null" else JsonPrimitive(value).toString()
internal fun unquote(value: String): String? =
    (libraryJson.parseToJsonElement(value) as? JsonPrimitive)?.takeUnless { it is JsonNull }?.content

internal fun encode(content: LibraryContent) = libraryJson.encodeToString(LibraryContent.serializer(), content)
internal fun normalizedName(name: String) = name.trim().lowercase(Locale.ROOT)
internal fun flag(value: Boolean) = if (value) 1L else 0L

/** Newest action wins. Equal times are decided by the stored text, in the byte order of UTF-8. */
internal fun newer(next: Field<String>, old: Field<String>?): Boolean {
    if (old == null) return true
    val time = next.t.compareTo(old.t)
    return time > 0 || time == 0 && compareBytes(next.v, old.v) > 0
}

private fun compareBytes(a: String, b: String): Int {
    for (i in 0 until minOf(a.length, b.length)) if (a[i] != b[i]) return rank(a[i]) - rank(b[i])
    return a.length - b.length
}

/** Surrogates stand for characters beyond all others, although their code units do not sort last. */
private fun rank(c: Char) = if (c.isSurrogate()) c.code + 0x2000 else if (c.code >= 0xE000) c.code - 0x800 else c.code

private val NOT_REVIVING = setOf("deleted", "origin", "app", "created", "withdrawn")
internal val PAYLOAD = setOf("content", "title", "favorite", "origin", "app", "created")

/** Every later action on a deleted item brings it back. */
internal fun deleted(fields: Fields): Boolean {
    val deletion = fields["deleted"]?.takeIf { it.v == "true" } ?: return false
    return fields.all { (name, field) -> name in NOT_REVIVING || field.t <= deletion.t }
}

internal fun deletedCollection(fields: Fields): Boolean {
    val deletion = fields["deleted"]?.takeIf { it.v == "true" } ?: return false
    return fields["name"].orEarliest() <= deletion.t && fields["color"].orEarliest() <= deletion.t
}

private fun Field<String>?.orEarliest() = this?.t.orEmpty()

/** Protected on a computer: only the fact itself is kept. */
internal fun withdrawn(fields: Fields) = fields["withdrawn"]?.v == "true"

internal fun content(fields: Fields): LibraryContent? =
    fields["content"]?.let { libraryJson.decodeFromString(LibraryContent.serializer(), it.v) }

/** Finds the same clip in the same collection on two devices that had not met before. */
internal fun matchKey(category: String, content: LibraryContent): String? {
    // Two boxes never look the same, and a fingerprint of what is in them would confirm a guess.
    if (content.sealed) return null
    val file = content.kind == "image" || content.kind == "file"
    val value = when {
        file -> content.sha256?.let { "sha256:$it" }
        content.text != null -> "text:" + sha256Hex(content.text.toByteArray())
        else -> content.sha256?.let { "text:$it" }
    } ?: return null
    return "$category/${content.kind}/$value"
}

internal fun compatible(a: Map<String, String>, b: Map<String, String>) = a.all { (device, uid) -> b[device]?.let { it == uid } != false }

internal fun SqlDb.canonical(kind: Int, uid: String): String =
    first("SELECT uid FROM library_aliases WHERE kind = ? AND alias = ?", kind, uid) { it.string(0) } ?: uid

/** For ids that come from a list on screen: it may still show those from before this phone had a library. */
internal fun SqlDb.shown(kind: Int, id: String): String =
    canonical(kind, first("SELECT uid FROM library_aliases WHERE kind = ? AND alias = ?", kind + EARLIER, id) { it.string(0) } ?: id)

internal fun SqlDb.fields(kind: Int, uid: String): MutableMap<String, Field<String>> {
    val fields = HashMap<String, Field<String>>()
    query("SELECT field, value, stamp FROM library_fields WHERE kind = ? AND uid = ?", kind, uid) {
        fields[it.string(0)] = Field(it.string(1), it.string(2))
    }
    return fields
}

internal fun SqlDb.owners(uid: String): MutableMap<String, String> {
    val owners = sortedMapOf<String, String>()
    query("SELECT field, value FROM library_fields WHERE kind = 0 AND uid = ? AND field >= 'owner:' AND field < 'owner;'", uid) {
        owners[it.string(0).substring(OWNER.length)] = unquote(it.string(1)).orEmpty()
    }
    return owners
}

internal fun SqlDb.aliases(kind: Int, uid: String): List<String> =
    query("SELECT alias FROM library_aliases WHERE kind = ? AND uid = ? ORDER BY alias", kind, uid) { it.string(0) }

internal fun SqlDb.itemKeys(uid: String): List<String> =
    query("SELECT key FROM library_keys WHERE kind = 1 AND uid = ? ORDER BY key", uid) { it.string(0) }

internal fun SqlDb.shows(kind: Int, uid: String) =
    exists(if (kind == CATEGORY) "SELECT 1 FROM categories WHERE id = ?" else "SELECT 1 FROM items WHERE id = ?", uid)

internal fun SqlDb.excludedFromAll(uid: String): Boolean =
    first("SELECT exclude_from_all, name FROM categories WHERE id = ?", uid) {
        it.long(0) == 1L || it.string(1).trim().equals("Grain", ignoreCase = true)
    } == true

/**
 * In All on your devices (docs/ACCOUNT_AND_ALL.md §0). Leaving the last collection,
 * also because the collection was deleted, puts an item in All unless it was taken out of All later.
 */
internal fun SqlDb.inAll(fields: Fields): Boolean {
    if (deleted(fields) || withdrawn(fields)) return false
    val all = fields[SharedLibrary.ALL_UID]
    if (all?.v == "true") return true
    if (liveCollections(fields).isNotEmpty()) return false
    return fields.any { (place, field) ->
        if (place == SharedLibrary.ALL_UID || !isMember(place)) return@any false
        if (field.v != "true") return@any all == null && !private(SharedLibrary.ALL_UID)
        val deletion = fields(CATEGORY, place).takeIf(::deletedCollection)?.get("deleted")
        deletion != null && (all == null || deletion.t > all.t) && (!private(SharedLibrary.ALL_UID) || private(place))
    }
}

/**
 * This phone knows that no device has the item in All, so leaving its last collection is a delete. Who sent the item may not have
 * said whether it is in All: Drive does not carry that while All is not backed up.
 */
internal fun SqlDb.neverInAll(fields: Fields, collections: List<String>, device: String): Boolean {
    val all = fields[SharedLibrary.ALL_UID]
    if (all != null) {
        if (all.v == "true") return false
        val returned = fields.any { (place, field) ->
            place != SharedLibrary.ALL_UID && place !in collections && isMember(place) && field.v == "true" &&
                fields(CATEGORY, place).takeIf(::deletedCollection)?.get("deleted")?.let { it.t > all.t } == true
        }
        return !returned
    }
    val createdByMe = device.isNotEmpty() && fields["created"]?.t?.let {
        it.endsWith(device) && (Stamps.clock(it)?.millis ?: 0L) > 1L
    } == true
    return createdByMe || (collections.isNotEmpty() && collections.all(::excludedFromAll))
}

/** User collections that are shown and contain the item, in the order it was added to them. */
internal fun SqlDb.liveCollections(fields: Fields): List<String> {
    if (deleted(fields) || withdrawn(fields)) return emptyList()
    return fields.entries
        .filter { it.key != SharedLibrary.ALL_UID && isMember(it.key) && it.value.v == "true" }
        .sortedWith(compareBy({ it.value.t }, { it.key }))
        .map { it.key }
        .filter { shows(CATEGORY, it) }
}

// ==================== Locked collections (docs/LOCKED_COLLECTIONS.md) ====================

/** What is left to do for an item that is hidden because of a lock. */
internal const val SETTLED = 0
internal const val TO_SEAL = 1
internal const val TO_OPEN = 2

internal fun SqlDb.locked(collection: String): Boolean =
    exists("SELECT 1 FROM library_fields WHERE kind = 0 AND uid = ? AND field = 'locked' AND value = 'true'", collection)

internal fun SqlDb.inLocked(fields: Fields): Boolean = liveCollections(fields).any(::locked)

/** This phone is about to encrypt it, or its title, so it does not leave yet. */
internal fun SqlDb.withheldByLock(uid: String): Boolean =
    exists("SELECT 1 FROM library_locked WHERE uid = ? AND todo = $TO_SEAL", uid) && hasVault()

/**
 * Drive may still have this item from before the backup of the collection was turned off. If that was
 * readable, the encrypted form has to replace it.
 */
internal fun SqlDb.keptInDrive(member: Field<String>?, collection: String): Boolean {
    val fields = fields(CATEGORY, collection)
    return member != null && fields["cloud"]?.let { member.t < it.t } == true && !removedFromDrive(fields)
}

internal fun sealed(fields: Fields) = content(fields)?.sealed == true

/** What must not stay next to a box. The title keeps its time, with a value that wins over every title at that time. */
internal fun forgetPlain(fields: MutableMap<String, Field<String>>) {
    if (content(fields)?.let { it.sealed && it.secret == null } != true) return
    fields["title"]?.let { fields["title"] = Field("null", it.t) }
    fields.remove("app")
}

/** All places (user collections and built-in All) that currently hold the item. */
internal fun SqlDb.liveMemberships(fields: Fields): List<String> {
    val collections = liveCollections(fields)
    return if (inAll(fields)) collections + SharedLibrary.ALL_UID else collections
}

internal fun SqlDb.savePreview(sha256: String, text: String) {
    var end = minOf(text.length, PREVIEW_CHARS)
    if (end < text.length && text[end - 1].isHighSurrogate()) end--
    run("INSERT OR REPLACE INTO library_previews(sha256, text) VALUES (?, ?)", sha256, text.substring(0, end))
}

// ==================== What other devices are told ====================

/** "Sync with your devices" is off here: the collection stays on this device. */
internal fun SqlDb.private(uid: String) = exists("SELECT 1 FROM library_private WHERE uid = ?", uid)

/**
 * "Back up to Google Drive" is off: its items and memberships travel only over the local network.
 * User collections default to on (absent = on); built-in `all` defaults to off (absent = off).
 */
internal fun SqlDb.cloudOff(uid: String): Boolean = if (uid == SharedLibrary.ALL_UID) {
    !exists("SELECT 1 FROM library_fields WHERE kind = 0 AND uid = 'all' AND field = 'cloud' AND value = 'true'")
} else {
    exists("SELECT 1 FROM library_fields WHERE kind = 0 AND uid = ? AND field = 'cloud' AND value = 'false'", uid)
}

internal const val DRIVE_REMOVED = "drive_removed"

/** Backup was turned off with "Remove it from Drive" on any device, and not switched again since. */
internal fun removedFromDrive(fields: Fields): Boolean {
    val cloud = fields["cloud"] ?: return false
    val removed = fields[DRIVE_REMOVED] ?: return false
    return cloud.v == "false" && removed.v == "true" && removed.t >= cloud.t
}

internal fun SqlDb.removedFromDrive(uid: String): Boolean = removedFromDrive(fields(CATEGORY, uid))

/**
 * Single policy point for what the hub carries (docs/ACCOUNT_AND_ALL.md §6).
 * Default: the hub follows "Back up to Google Drive" for collections and All.
 * Flip [FOLLOWS_BACKUP] to false to have the hub follow "Sync with your devices" instead.
 */
internal object HubRoutePolicy {
    const val FOLLOWS_BACKUP = true
    fun withheld(db: SqlDb, uid: String): Boolean = db.private(uid) || (FOLLOWS_BACKUP && db.cloudOff(uid))
}

/** Null for a collection that stays on this device, or `all` before its backup switch was ever set. */
internal fun SqlDb.readCollection(uid: String, vaults: Vaults): LibraryCollection? {
    if (private(uid)) return null
    val fields = fields(CATEGORY, uid)
    if (uid == Vaults.UID) {
        val keys = fields.filterKeys { it.startsWith(Vaults.FIELD) }.entries.mapNotNull { (field, known) ->
            val name = field.substring(Vaults.FIELD.length)
            vaults.key(name.substringAfter(':'))?.let { name to Field(base64(it.secret()), known.t) }
        }
        return if (keys.isEmpty()) null else LibraryCollection(uid = uid, vault = keys.toMap().toSortedMap())
    }
    if (uid == SharedLibrary.ALL_UID) {
        val cloud = fields["cloud"]?.let { Field(it.v == "true", it.t) } ?: return null
        return LibraryCollection(uid = SharedLibrary.ALL_UID, cloud = cloud, driveRemoved = fields[DRIVE_REMOVED]?.let { Field(it.v == "true", it.t) })
    }
    // Without a key the others know that this name does not identify one collection here.
    val key = fields["name"]?.takeUnless { deletedCollection(fields) }?.let { normalizedName(unquote(it.v).orEmpty()) }?.takeIf {
        query("SELECT id FROM categories WHERE match_name = ? AND $SHARED LIMIT 2", it) { row -> row.string(0) } == listOf(uid)
    }
    return collectionRecord(uid, fields, aliases(CATEGORY, uid), listOfNotNull(key), owners(uid))
}

/** For a query on `categories`. */
internal const val SHARED = "id NOT IN (SELECT uid FROM library_private)"

internal fun collectionRecord(uid: String, fields: Fields, aliases: List<String>, keys: List<String>, sources: Map<String, String>) =
    LibraryCollection(
        uid = uid, name = fields["name"]?.let { Field(unquote(it.v).orEmpty(), it.t) },
        color = fields["color"]?.let { Field(unquote(it.v), it.t) },
        order = fields["order"]?.let { Field(it.v.toLong(), it.t) },
        deleted = fields["deleted"]?.let { Field(it.v == "true", it.t) },
        cloud = fields["cloud"]?.let { Field(it.v == "true", it.t) },
        driveRemoved = fields[DRIVE_REMOVED]?.let { Field(it.v == "true", it.t) },
        locked = fields["locked"]?.let { Field(it.v == "true", it.t) },
        vault = if (uid != Vaults.UID) emptyMap() else fields.filterKeys { it.startsWith(Vaults.FIELD) }.entries
            .associateTo(sortedMapOf()) { it.key.substring(Vaults.FIELD.length) to Field(unquote(it.value.v).orEmpty(), it.value.t) },
        aliases = aliases, keys = keys, sources = sources,
    )

/** As it goes to the computers, or with [cloud] through Google Drive, or with custom [withheld] for the hub. */
internal fun SqlDb.readItem(
    uid: String,
    cloud: Boolean = false,
    bareRedacted: Boolean = false,
    withheld: ((String) -> Boolean)? = null,
): LibraryItem? {
    val fields = fields(ITEM, uid)
    val encrypted = cloud && sealed(fields)
    val item = itemRecord(
        uid,
        fields,
        aliases(ITEM, uid),
        withheld ?: { private(it) || cloud && cloudOff(it) && !(encrypted && keptInDrive(fields[it], it)) },
        bareRedacted,
        cloud = cloud,
        liveCollection = if (cloud) { { it == SharedLibrary.ALL_UID || !deletedCollection(fields(CATEGORY, it)) } } else { { true } },
    ) { itemKeys(uid) }
    return item?.takeUnless { it.content != null && withheldByLock(uid) }
}

/**
 * Memberships of [withheld] collections are left out. An item with no remaining membership is withheld
 * unless [bareRedacted] asks for a bare delete or withdrawal record to reach the cloud or hub.
 */
internal fun itemRecord(
    uid: String, fields: Fields, aliases: List<String>,
    withheld: (String) -> Boolean = { false }, bareRedacted: Boolean = false,
    cloud: Boolean = false, liveCollection: (String) -> Boolean = { true },
    keys: () -> List<String>,
): LibraryItem? {
    val all = fields.filterKeys(::isMember)
    val redacted = withdrawn(fields) || deleted(fields)
    val memberships = all.filterKeys { !withheld(it) }.mapValuesTo(sortedMapOf()) { Field(it.value.v == "true", it.value.t) }
    if (memberships.isEmpty() && all.isNotEmpty() && !(bareRedacted && redacted)) return null
    if (memberships.isEmpty() && !redacted) return null
    // An item that has left all live collections tells the others no more than where it was removed.
    val hidden = redacted || memberships.none { (col, field) -> field.v && liveCollection(col) }
    val content = if (hidden) null else content(fields)
    if (content != null && content.text == null && content.sha256 == null) return null
    fun boolean(name: String) = fields[name]?.let { Field(it.v == "true", it.t) }
    return LibraryItem(
        uid = uid, memberships = memberships, deleted = boolean("deleted"), withdrawn = boolean("withdrawn"),
        content = content?.let { Field(it.copy(preview = null), fields.getValue("content").t) },
        title = if (hidden) null else fields["title"]?.let { Field(unquote(it.v), it.t) },
        favorite = if (hidden) null else boolean("favorite"),
        origin = if (hidden) null else fields["origin"]?.let { unquote(it.v) },
        app = if (hidden) null else fields["app"]?.let { unquote(it.v) },
        created = if (hidden) null else fields["created"]?.v?.toLongOrNull(),
        metaStamp = if (hidden) null else fields["origin"]?.t,
        aliases = aliases,
        keys = if (redacted || (cloud && hidden)) emptyList() else keys().filter { keyCollection(it) in memberships },
    )
}

/** The fields of a record as they are kept, for merging. */
internal fun fieldsOf(entry: LibraryCollection): MutableMap<String, Field<String>> = HashMap<String, Field<String>>().apply {
    entry.name?.let { put("name", Field(quote(it.v), it.t)) }
    entry.color?.let { put("color", Field(quote(it.v), it.t)) }
    entry.order?.let { put("order", Field(it.v.toString(), it.t)) }
    entry.deleted?.let { put("deleted", Field(it.v.toString(), it.t)) }
    entry.cloud?.let { put("cloud", Field(it.v.toString(), it.t)) }
    entry.driveRemoved?.let { put(DRIVE_REMOVED, Field(it.v.toString(), it.t)) }
    entry.locked?.let { put("locked", Field(it.v.toString(), it.t)) }
    // Whatever is not a whole key with the right id is dropped.
    if (entry.uid == Vaults.UID) for ((name, key) in entry.vault) {
        if (Stamps.valid(key.t) && Vaults.read(name, key.v) != null) put(Vaults.FIELD + name, Field(quote(key.v), key.t))
    }
}

/** [collection] gives the id under which a collection is known now. */
internal fun fieldsOf(entry: LibraryItem, collection: (String) -> String): MutableMap<String, Field<String>> = HashMap<String, Field<String>>().apply {
    for ((id, member) in entry.memberships) {
        val target = collection(id)
        val field = Field(member.v.toString(), member.t)
        if (newer(field, get(target))) put(target, field)
    }
    entry.content?.let { put("content", Field(encode(it.v.copy(preview = null)), it.t)) }
    entry.title?.let { put("title", Field(quote(it.v), it.t)) }
    entry.favorite?.let { put("favorite", Field(it.v.toString(), it.t)) }
    entry.deleted?.let { put("deleted", Field(it.v.toString(), it.t)) }
    entry.withdrawn?.let { put("withdrawn", Field(it.v.toString(), it.t)) }
    (entry.metaStamp ?: entry.content?.t)?.let { t ->
        entry.origin?.let { put("origin", Field(quote(it), t)) }
        entry.app?.let { put("app", Field(quote(it), t)) }
        entry.created?.let { put("created", Field(it.toString(), t)) }
    }
}

// ==================== Rows of the lists ====================

internal const val ITEM_COLUMNS = """SELECT id, category, kind, text, title, custom_title, url, color, name, mime, size, favorite,
    source, created, updated, has_file, has_thumb, has_rich, rich_html, sha256, in_all, secret"""

internal fun shelfItem(row: SqlRow, memberships: Map<String, List<String>>): ShelfItem {
    val within = memberships[row.string(0)]?.filter { it != SharedLibrary.ALL_UID }?.takeIf { it.isNotEmpty() }
    return ShelfItem(
        id = row.string(0), category = within?.first() ?: row.string(1), categories = within, kind = row.string(2),
        text = row.text(3), title = row.text(4), custom_title = row.text(5), url = row.text(6), color = row.text(7), name = row.text(8),
        mime = row.text(9), size = row.long(10), favorite = row.long(11) == 1L, source = row.text(12), created = row.long(13),
        updated = row.long(14), has_file = row.long(15) == 1L, has_thumb = row.long(16) == 1L, has_rich = row.long(17) == 1L,
        rich_html = row.text(18), sha256 = row.text(19), inAll = row.long(20) == 1L, secret = row.text(21),
    )
}

internal fun searchable(item: ShelfItem) =
    listOf(item.custom_title, item.text, item.title, item.url, item.name, item.source, item.color)

internal fun SqlDb.itemRow(uid: String, content: LibraryContent, collections: List<String>, inAll: Boolean, fields: Fields): ShelfItem {
    val file = content.kind == ShelfSync.KIND_IMAGE || content.kind == ShelfSync.KIND_FILE
    val text = if (file) null else content.text ?: content.preview
        ?: content.sha256?.let { hash -> first("SELECT text FROM library_previews WHERE sha256 = ?", hash) { it.text(0) } }
    val created = fields["created"]?.v?.toLongOrNull() ?: Stamps.clock(fields.getValue("content").t)?.millis ?: 0
    val updated = listOfNotNull(fields["content"], fields["title"], fields["favorite"]).maxOf { it.t }
    if (content.sealed) return ShelfItem(
        id = uid, category = collections.firstOrNull().orEmpty(), categories = collections.takeIf { it.isNotEmpty() },
        kind = ShelfSync.KIND_TEXT, custom_title = fields["title"]?.let { unquote(it.v) }, favorite = fields["favorite"]?.v == "true",
        source = source(fields), created = created, updated = maxOf(created, Stamps.clock(updated)?.millis ?: 0),
        has_file = content.text == null, sha256 = content.sha256, inAll = inAll, secret = content.secret,
    )
    return ShelfItem(
        id = uid, category = collections.firstOrNull().orEmpty(), categories = collections.takeIf { it.isNotEmpty() },
        kind = content.kind, text = text,
        title = if (content.kind == ShelfSync.KIND_LINK) host(text) else null,
        custom_title = fields["title"]?.let { unquote(it.v) },
        url = text?.trim()?.takeIf { content.kind == ShelfSync.KIND_LINK },
        color = text?.trim()?.takeIf { content.kind == ShelfSync.KIND_COLOR },
        name = content.name, mime = content.mime, size = content.size ?: text?.toByteArray()?.size?.toLong() ?: 0,
        favorite = fields["favorite"]?.v == "true",
        source = source(fields),
        created = created, updated = maxOf(created, Stamps.clock(updated)?.millis ?: 0),
        has_file = file || content.text == null, has_thumb = content.kind == ShelfSync.KIND_IMAGE || content.mime?.startsWith("video/") == true,
        has_rich = content.formats.isNotEmpty(), rich_html = content.formats["html"]?.let(::compactHtml), sha256 = content.sha256,
        inAll = inAll,
    )
}

private fun source(fields: Fields) = fields["app"]?.let { unquote(it.v) } ?: fields["origin"]?.let { unquote(it.v) }?.takeIf { it != "pc" }

private fun host(url: String?): String? = runCatching { java.net.URI(url.orEmpty().trim()).host?.removePrefix("www.") }.getOrNull()

/** The copied fragment only, short enough for a list row. Same rules as the computers use for older phones. */
internal fun compactHtml(encoded: String): String? {
    val raw = runCatching { String(Base64.getDecoder().decode(encoded)) }.getOrNull() ?: return null
    val start = raw.indexOf(FRAGMENT_START, ignoreCase = true)
    val fragment = when {
        start >= 0 -> raw.substring(start + FRAGMENT_START.length).let { rest ->
            rest.indexOf(FRAGMENT_END, ignoreCase = true).let { if (it < 0) rest else rest.substring(0, it) }
        }
        raw.startsWith("Version:") -> raw.substring(raw.indexOf('<').coerceAtLeast(0))
        else -> raw
    }.trim().ifEmpty { return null }
    var bytes = 0
    var end = 0
    while (end < fragment.length) {
        val c = fragment.codePointAt(end)
        bytes += if (c < 0x80) 1 else if (c < 0x800) 2 else if (c < 0x10000) 3 else 4
        if (bytes > MAX_RICH_HTML_BYTES) break
        end += Character.charCount(c)
    }
    return fragment.substring(0, end)
}

private const val FRAGMENT_START = "<!--StartFragment-->"
private const val FRAGMENT_END = "<!--EndFragment-->"

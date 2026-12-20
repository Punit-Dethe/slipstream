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
internal fun isMember(field: String) = isHex(field, 32)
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

/** Collections that are shown and contain the item, in the order it was added to them. */
internal fun SqlDb.liveMemberships(fields: Fields): List<String> = fields.entries
    .filter { isMember(it.key) && it.value.v == "true" }
    .sortedWith(compareBy({ it.value.t }, { it.key }))
    .map { it.key }
    .filter { shows(CATEGORY, it) }

internal fun SqlDb.savePreview(sha256: String, text: String) {
    var end = minOf(text.length, PREVIEW_CHARS)
    if (end < text.length && text[end - 1].isHighSurrogate()) end--
    run("INSERT OR REPLACE INTO library_previews(sha256, text) VALUES (?, ?)", sha256, text.substring(0, end))
}

// ==================== What other devices are told ====================

internal fun SqlDb.readCollection(uid: String): LibraryCollection {
    val fields = fields(CATEGORY, uid)
    val name = fields["name"]?.let { Field(unquote(it.v).orEmpty(), it.t) }
    // Without a key the others know that this name does not identify one collection here.
    val key = name?.takeUnless { deletedCollection(fields) }?.v?.let(::normalizedName)?.takeIf {
        query("SELECT id FROM categories WHERE match_name = ? LIMIT 2", it) { row -> row.string(0) } == listOf(uid)
    }
    return LibraryCollection(
        uid = uid, name = name,
        color = fields["color"]?.let { Field(unquote(it.v), it.t) },
        order = fields["order"]?.let { Field(it.v.toLong(), it.t) },
        deleted = fields["deleted"]?.let { Field(it.v == "true", it.t) },
        aliases = aliases(CATEGORY, uid), keys = listOfNotNull(key), sources = owners(uid),
    )
}

internal fun SqlDb.readItem(uid: String): LibraryItem? {
    val fields = fields(ITEM, uid)
    val memberships = fields.filterKeys(::isMember).mapValuesTo(sortedMapOf()) { Field(it.value.v == "true", it.value.t) }
    val redacted = withdrawn(fields) || deleted(fields)
    if (memberships.isEmpty() && !redacted) return null
    // An item that has left all collections tells the others no more than where it was removed.
    val hidden = redacted || memberships.values.none { it.v }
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
        aliases = aliases(ITEM, uid),
        keys = if (redacted) emptyList() else itemKeys(uid).filter { it.substring(0, 32) in memberships },
    )
}

// ==================== Rows of the lists ====================

internal const val ITEM_COLUMNS = """SELECT id, category, kind, text, title, custom_title, url, color, name, mime, size, favorite,
    source, created, updated, has_file, has_thumb, has_rich, rich_html, sha256"""

internal fun shelfItem(row: SqlRow, memberships: Map<String, List<String>>): ShelfItem {
    val within = memberships[row.string(0)]?.takeIf { it.isNotEmpty() }
    return ShelfItem(
        id = row.string(0), category = within?.first() ?: row.string(1), categories = within, kind = row.string(2),
        text = row.text(3), title = row.text(4), custom_title = row.text(5), url = row.text(6), color = row.text(7), name = row.text(8),
        mime = row.text(9), size = row.long(10), favorite = row.long(11) == 1L, source = row.text(12), created = row.long(13),
        updated = row.long(14), has_file = row.long(15) == 1L, has_thumb = row.long(16) == 1L, has_rich = row.long(17) == 1L,
        rich_html = row.text(18), sha256 = row.text(19),
    )
}

internal fun searchable(item: ShelfItem) =
    listOf(item.custom_title, item.text, item.title, item.url, item.name, item.source, item.color)

internal fun SqlDb.itemRow(uid: String, content: LibraryContent, within: List<String>, fields: Fields): ShelfItem {
    val file = content.kind == ShelfSync.KIND_IMAGE || content.kind == ShelfSync.KIND_FILE
    val text = if (file) null else content.text ?: content.preview
        ?: content.sha256?.let { hash -> first("SELECT text FROM library_previews WHERE sha256 = ?", hash) { it.text(0) } }
    val created = fields["created"]?.v?.toLongOrNull() ?: Stamps.clock(fields.getValue("content").t)?.millis ?: 0
    val updated = listOfNotNull(fields["content"], fields["title"], fields["favorite"]).maxOf { it.t }
    return ShelfItem(
        id = uid, category = within.first(), categories = within, kind = content.kind, text = text,
        title = if (content.kind == ShelfSync.KIND_LINK) host(text) else null,
        custom_title = fields["title"]?.let { unquote(it.v) },
        url = text?.trim()?.takeIf { content.kind == ShelfSync.KIND_LINK },
        color = text?.trim()?.takeIf { content.kind == ShelfSync.KIND_COLOR },
        name = content.name, mime = content.mime, size = content.size ?: text?.toByteArray()?.size?.toLong() ?: 0,
        favorite = fields["favorite"]?.v == "true",
        source = fields["app"]?.let { unquote(it.v) } ?: fields["origin"]?.let { unquote(it.v) }?.takeIf { it != "pc" },
        created = created, updated = maxOf(created, Stamps.clock(updated)?.millis ?: 0),
        has_file = file || content.text == null, has_thumb = content.kind == ShelfSync.KIND_IMAGE,
        has_rich = content.formats.isNotEmpty(), rich_html = content.formats["html"]?.let(::compactHtml), sha256 = content.sha256,
    )
}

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

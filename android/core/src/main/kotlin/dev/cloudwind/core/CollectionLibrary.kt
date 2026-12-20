package dev.cloudwind.core

import java.util.Locale
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject

val libraryJson = Json { ignoreUnknownKeys = true; explicitNulls = false }

@Serializable data class Field<T>(val v: T, val t: String)

@Serializable data class ClockState(val millis: Long = 0, val counter: Int = 0)

class LibraryClock(private val writer: String, initial: ClockState = ClockState()) {
    var state = initial
        private set

    fun observe(stamp: String, now: Long) {
        if (!stampPattern.matches(stamp)) return
        val millis = stamp.substring(0, 12).toLong(16)
        if (millis > now + 86_400_000) return
        val counter = stamp.substring(13, 17).toInt(16)
        if (millis > state.millis || millis == state.millis && counter > state.counter) {
            state = ClockState(millis, counter)
        }
    }

    fun next(now: Long): String {
        state = when {
            now > state.millis -> ClockState(now)
            state.counter == 0xffff -> ClockState(state.millis + 1)
            else -> state.copy(counter = state.counter + 1)
        }
        return String.format(Locale.ROOT, "%012x-%04x-%s", state.millis, state.counter, writer.take(16))
    }

    companion object {
        val stampPattern = Regex("[0-9a-f]{12}-[0-9a-f]{4}-[0-9a-f]{16}")
    }
}

internal fun <T> newer(a: Field<T>?, b: Field<T>?): Field<T>? = when {
    a == null -> b
    b == null || a.t >= b.t -> a
    else -> b
}

@Serializable data class LibraryCollection(
    val uid: String,
    val name: Field<String>? = null,
    val color: Field<String?>? = null,
    val order: Field<Long>? = null,
    val deleted: Field<Boolean>? = null,
    val aliases: Set<String> = emptySet(),
    val keys: Set<String> = emptySet(),
    val sources: Map<String, String> = emptyMap(),
) {
    val visible: Boolean get() = name != null && (deleted?.v != true ||
        maxOf(name.t, color?.t.orEmpty()) > deleted.t)

    internal fun merge(other: LibraryCollection) = copy(
        name = newer(name, other.name), color = newer(color, other.color),
        order = newer(order, other.order), deleted = newer(deleted, other.deleted),
        aliases = aliases + other.aliases + other.uid - uid, sources = other.sources + sources,
    )
}

@Serializable data class LibraryContent(
    val kind: String,
    val text: String? = null,
    val formats: JsonObject? = null,
    val name: String? = null,
    val mime: String? = null,
    val size: Long? = null,
    val sha256: String? = null,
)

@Serializable data class LibraryItem(
    val uid: String,
    val content: Field<LibraryContent>? = null,
    val title: Field<String?>? = null,
    val favorite: Field<Boolean>? = null,
    @SerialName("in") val memberships: Map<String, Field<Boolean>> = emptyMap(),
    val deleted: Field<Boolean>? = null,
    val origin: String? = null,
    val app: String? = null,
    val created: Long? = null,
    @SerialName("meta_t") val metaStamp: String? = null,
    val withdrawn: Field<Boolean>? = null,
    val aliases: Set<String> = emptySet(),
    val keys: Set<String> = emptySet(),
) {
    val visible: Boolean get() = content != null && withdrawn?.v != true && (deleted?.v != true ||
        maxOf(content.t, title?.t.orEmpty(), favorite?.t.orEmpty(), memberships.values.maxOfOrNull { it.t }.orEmpty()) > deleted.t)

    internal fun merge(other: LibraryItem): LibraryItem {
        val newerMeta = other.metaStamp.orEmpty() > metaStamp.orEmpty() ||
            metaStamp == null && created == null && other.created != null
        val removal = newer(withdrawn, other.withdrawn)
        val merged = copy(
            content = newer(content, other.content), title = newer(title, other.title),
            favorite = newer(favorite, other.favorite), memberships = mergeMemberships(memberships, other.memberships),
            deleted = newer(deleted, other.deleted), withdrawn = removal,
            origin = if (newerMeta) other.origin else origin, app = if (newerMeta) other.app else app,
            created = if (newerMeta) other.created else created, metaStamp = if (newerMeta) other.metaStamp else metaStamp,
            aliases = aliases + other.aliases + other.uid - uid, keys = keys + other.keys,
        )
        return if (removal?.v == true) merged.copy(
            content = null, title = null, favorite = null, origin = null, app = null,
            created = null, metaStamp = null, keys = emptySet(),
        ) else merged.copy(
            content = merged.content?.takeIf { removal == null || it.t >= removal.t },
            title = merged.title?.takeIf { removal == null || it.t >= removal.t },
            favorite = merged.favorite?.takeIf { removal == null || it.t >= removal.t },
        )
    }
}

private fun mergeMemberships(a: Map<String, Field<Boolean>>, b: Map<String, Field<Boolean>>) = a.toMutableMap().apply {
    for ((uid, field) in b) put(uid, newer(get(uid), field)!!)
}

@Serializable data class LibraryPage(
    val v: Int = 1,
    val cursor: String = "",
    val full: Boolean = false,
    val more: Boolean = false,
    val collections: List<LibraryCollection> = emptyList(),
    val items: List<LibraryItem> = emptyList(),
)

@Serializable data class LibraryReceipt(val cursor: String, val want: Set<String> = emptySet())

/** Canonicalizes aliases independently of row identities and retains nonprojected records. */
class CollectionLibrary(val clock: LibraryClock, private val replica: String) {
    private val categories = sortedMapOf<String, LibraryCollection>()
    private val entries = sortedMapOf<String, LibraryItem>()
    private val categoryAliases = mutableMapOf<String, String>()
    private val itemAliases = mutableMapOf<String, String>()
    private val categoryKeys = mutableMapOf<String, MutableSet<String>>()
    private val itemKeys = mutableMapOf<String, MutableSet<String>>()

    fun collectionId(uid: String) = categoryAliases[uid] ?: uid
    fun itemId(uid: String) = itemAliases[uid] ?: uid
    fun collection(uid: String) = categories[collectionId(uid)]
    fun item(uid: String) = entries[itemId(uid)]
    fun snapshot() = LibraryPage(collections = categories.values.toList(), items = entries.values.toList())

    fun wireSnapshot(): LibraryPage = LibraryPage(
        collections = categories.values.map { category ->
            category.copy(keys = category.normalizedName()?.takeIf { categoryKeys[it]?.size == 1 }?.let(::setOf).orEmpty())
        },
        items = entries.values.map { item ->
            if (item.withdrawn?.v == true || item.deleted?.v == true && !item.visible) {
                item.copy(content = null, title = null, favorite = null, created = null, app = null,
                    origin = null, metaStamp = null, keys = emptySet())
            } else item
        },
    )

    fun restore(page: LibraryPage) {
        for (category in page.collections) putCategory(category)
        for (item in page.items) putItem(item)
    }

    fun merge(page: LibraryPage, now: Long, matchNames: Boolean = true) {
        var aliasesChanged = false
        val incomingNames = page.collections.mapNotNull { it.normalizedName() }.groupingBy { it }.eachCount()
        for (raw in page.collections) {
            observe(now, raw.name, raw.color, raw.order, raw.deleted)
            val existing = collection(raw.uid)
            val candidate = raw.normalizedName()?.let { name ->
                name.takeIf { matchNames && existing == null && incomingNames[name] == 1 }
                    ?.let { categoryKeys[it]?.singleOrNull() }?.let(categories::get)
            }
            val matched = candidate?.takeIf { it.compatible(raw) }?.uid
            val aliases = raw.aliases.filter { alias -> collection(alias)?.compatible(raw) != false }.toSet()
            val ids = (aliases + raw.uid).map(::collectionId) + listOfNotNull(matched)
            val canonical = (ids + aliases + raw.uid).min()
            var merged = raw.copy(uid = canonical, keys = emptySet(), aliases = aliases + raw.uid - canonical)
            for (id in ids.distinct()) {
                val old = categories.remove(id) ?: continue
                old.normalizedName()?.let { unindex(categoryKeys, id, setOf(it)) }
                merged = merged.merge(old)
            }
            if (replica !in merged.sources) merged = merged.copy(sources = merged.sources + (replica to canonical))
            aliasesChanged = aliasesChanged || merged.aliases.any { categoryAliases[it] != canonical }
            putCategory(merged)
        }
        if (aliasesChanged) {
            val previous = entries.values.toList()
            entries.clear()
            itemAliases.clear()
            itemKeys.clear()
            for (item in previous) mergeItem(item.normalized())
        }
        for (item in page.items) {
            observe(now, item.content, item.title, item.favorite, item.deleted, item.withdrawn)
            item.memberships.values.forEach { clock.observe(it.t, now) }
            item.metaStamp?.let { clock.observe(it, now) }
            mergeItem(item.normalized())
        }
    }

    private fun observe(now: Long, vararg fields: Field<*>?) = fields.forEach { field ->
        field?.let { clock.observe(it.t, now) }
    }

    private fun LibraryItem.normalized(): LibraryItem {
        val normalized = mutableMapOf<String, Field<Boolean>>()
        for ((uid, field) in memberships) {
            val id = collectionId(uid)
            normalized[id] = newer(normalized[id], field)!!
        }
        return copy(memberships = normalized, keys = keys.mapTo(mutableSetOf()) { key ->
            collectionId(key.substringBefore('/')) + key.substringAfter('/', "").let { if (it.isEmpty()) "" else "/$it" }
        })
    }

    private fun mergeItem(raw: LibraryItem) {
        val existing = item(raw.uid)
        val keys = raw.keys.ifEmpty {
            if ((existing == null || existing.keys.isEmpty()) && raw.withdrawn?.v != true) firstItemKeys(raw) else emptySet()
        }
        val matched = if (existing == null || raw.keys.isNotEmpty()) keys.flatMap { itemKeys[it].orEmpty() } else emptyList()
        val ids = (raw.aliases + raw.uid).map(::itemId) + matched
        val canonical = (ids + raw.aliases + raw.uid).min()
        var merged = LibraryItem(canonical).merge(raw.copy(keys = keys))
        for (id in ids.distinct()) {
            val old = entries.remove(id) ?: continue
            unindex(itemKeys, id, old.keys)
            merged = merged.merge(old)
        }
        putItem(merged)
    }

    private fun firstItemKeys(item: LibraryItem): Set<String> {
        val content = item.content?.v ?: return emptySet()
        val data = content.text?.let { "text:${Crypto.hex(java.security.MessageDigest.getInstance("SHA-256").digest(it.toByteArray()))}" }
            ?: content.sha256?.let { "blob:$it" } ?: return emptySet()
        return item.memberships.filterValues { it.v }.keys.mapTo(mutableSetOf()) { "$it/${content.kind}/$data" }
    }

    private fun putCategory(category: LibraryCollection) {
        categories[category.uid] = category
        categoryAliases.remove(category.uid)
        category.aliases.forEach { categoryAliases[it] = category.uid }
        category.normalizedName()?.let { categoryKeys.getOrPut(it, ::mutableSetOf).add(category.uid) }
    }

    private fun LibraryCollection.normalizedName() = name?.v?.trim()?.lowercase(Locale.ROOT)?.takeIf { visible && it.isNotEmpty() }

    private fun LibraryCollection.compatible(other: LibraryCollection) =
        sources.all { (device, id) -> other.sources[device]?.let { it == id } ?: true }

    private fun putItem(item: LibraryItem) {
        entries[item.uid] = item
        itemAliases.remove(item.uid)
        item.aliases.forEach { itemAliases[it] = item.uid }
        item.keys.forEach { itemKeys.getOrPut(it, ::mutableSetOf).add(item.uid) }
    }

    private fun unindex(index: MutableMap<String, MutableSet<String>>, id: String, keys: Set<String>) {
        keys.forEach { key -> index[key]?.let { if (it.remove(id) && it.isEmpty()) index.remove(key) } }
    }
}

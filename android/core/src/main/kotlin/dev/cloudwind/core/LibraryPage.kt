@file:OptIn(ExperimentalSerializationApi::class)

package dev.cloudwind.core

import java.io.IOException
import kotlinx.serialization.EncodeDefault
import kotlinx.serialization.ExperimentalSerializationApi
import kotlinx.serialization.KSerializer
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.intOrNull

/** Absent fields are left out, but a value that is null on purpose (`color`, `title`) is written. */
val libraryJson = Json { ignoreUnknownKeys = true; encodeDefaults = false; explicitNulls = true }

@Serializable data class LibraryCollection(
    val uid: String,
    val name: Field<String>? = null,
    val color: Field<String?>? = null,
    val order: Field<Long>? = null,
    val deleted: Field<Boolean>? = null,
    /** "Back up to Google Drive", the same on all devices. Absent means on. */
    val cloud: Field<Boolean>? = null,
    /** "Remove it from Drive" (ACCOUNT_AND_ALL.md section 4). Counts while `cloud` is off and not newer. */
    @SerialName("drive_removed") val driveRemoved: Field<Boolean>? = null,
    /** What is in it is encrypted and only shown after an unlock (docs/LOCKED_COLLECTIONS.md). */
    val locked: Field<Boolean>? = null,
    /** Only in the pseudo collection `vault`: the keys of locked collections. */
    val vault: Map<String, Field<String>> = emptyMap(),
    val aliases: List<String> = emptyList(),
    val keys: List<String> = emptyList(),
    val sources: Map<String, String> = emptyMap(),
) {
    override fun toString() = "LibraryCollection"
}

/** The member order is also the order of the stored text, which decides between equal stamps. */
@Serializable data class LibraryContent(
    val kind: String,
    val text: String? = null,
    val name: String? = null,
    val mime: String? = null,
    val size: Long? = null,
    val sha256: String? = null,
    /** Kind of secret of a sealed item that is protected by itself. */
    val secret: String? = null,
    val formats: Map<String, String> = emptyMap(),
    /** Beginning of a text that this phone only knows from an older connection. Never sent. */
    val preview: String? = null,
) {
    /** Only a device with the key can read it. */
    val sealed: Boolean get() = kind == LOCKED
    /** The content is a file, or was put into one. */
    val inFile: Boolean get() = kind == "image" || kind == "file" || sealed && text == null

    override fun toString() = "LibraryContent($kind)"

    companion object {
        const val LOCKED = "locked"
        /** Name of the box among the formats. */
        const val SEALED = "sealed"
    }
}

@Serializable data class LibraryItem(
    val uid: String,
    val content: Field<LibraryContent>? = null,
    val title: Field<String?>? = null,
    val favorite: Field<Boolean>? = null,
    @SerialName("in") val memberships: Map<String, Field<Boolean>> = emptyMap(),
    val deleted: Field<Boolean>? = null,
    val withdrawn: Field<Boolean>? = null,
    val origin: String? = null,
    val app: String? = null,
    val created: Long? = null,
    @SerialName("meta_t") val metaStamp: String? = null,
    val aliases: List<String> = emptyList(),
    val keys: List<String> = emptyList(),
) {
    override fun toString() = "LibraryItem"
}

@Serializable data class LibraryPage(
    @EncodeDefault val v: Int = 1,
    @EncodeDefault val cursor: String = "",
    @EncodeDefault val full: Boolean = false,
    @EncodeDefault val more: Boolean = false,
    @EncodeDefault val collections: List<LibraryCollection> = emptyList(),
    @EncodeDefault val items: List<LibraryItem> = emptyList(),
) {
    override fun toString() = "LibraryPage(collections=${collections.size}, items=${items.size}, more=$more)"

    companion object {
        const val MAX_OBJECTS = 500
        const val INLINE_BYTES = 64 * 1024

        /** One entry this version cannot read must not stop all others, so it is left out. */
        fun parse(body: String): LibraryPage {
            val root = runCatching { libraryJson.parseToJsonElement(body) as? JsonObject }.getOrNull()
                ?: throw IOException("Invalid collections reply")
            if ((root["v"] as? JsonPrimitive)?.intOrNull != 1) throw IOException("Unknown collections version")
            return LibraryPage(
                cursor = (root["cursor"] as? JsonPrimitive)?.takeIf { it.isString }?.content.orEmpty(),
                full = (root["full"] as? JsonPrimitive)?.booleanOrNull ?: false,
                more = (root["more"] as? JsonPrimitive)?.booleanOrNull ?: false,
                collections = root["collections"].entries(LibraryCollection.serializer()),
                items = root["items"].entries(LibraryItem.serializer()),
            )
        }

        private fun <T> JsonElement?.entries(type: KSerializer<T>): List<T> = (this as? JsonArray)?.mapNotNull {
            runCatching { libraryJson.decodeFromJsonElement(type, it) }.getOrNull()
        }.orEmpty()
    }
}

@Serializable data class LibraryReceipt(val cursor: String = "", val want: List<String> = emptyList()) {
    override fun toString() = "LibraryReceipt(${want.size})"
}

/** Limits of docs/COLLECTION_SYNC.md. A computer refuses a whole page for one entry beyond them. */
internal object LibraryRules {
    private val itemId = Regex("it-[0-9]{1,20}-[0-9a-fA-F]{12}")
    private val color = Regex("#?([0-9a-fA-F]{3}|[0-9a-fA-F]{6})")
    private val kinds = setOf("text", "link", "color", "image", "file")

    fun collectionId(value: String) = value == SharedLibrary.ALL_UID || isHex(value, 32)
    fun itemId(value: String) = isHex(value, 32) || itemId.matches(value)
    fun color(value: String?) = value == null || color.matches(value)
    fun name(value: String) = value.isNotBlank() && bytes(value) <= 4096
    fun bytes(value: String) = value.toByteArray().size

    // Of the record with the keys only the keys are read, and a damaged one is left out by itself.
    fun valid(entry: LibraryCollection): Boolean = entry.uid == Vaults.UID || collectionId(entry.uid) && entry.vault.isEmpty() &&
        (entry.uid != SharedLibrary.ALL_UID || entry.aliases.isEmpty() && entry.sources.isEmpty() && entry.keys.isEmpty()) &&
        entry.aliases.all { isHex(it, 32) } &&
        entry.sources.all { isHex(it.key, 32) && isHex(it.value, 32) } && entry.keys.all { bytes(it) <= 4096 } &&
        entry.name?.let { name(it.v) } != false && entry.color?.let { color(it.v) } != false &&
        listOfNotNull(entry.name?.t, entry.color?.t, entry.order?.t, entry.deleted?.t, entry.cloud?.t, entry.driveRemoved?.t, entry.locked?.t).all(Stamps::valid)

    /** In the [cloud] long texts are inline, limited only by the length of a line. */
    fun valid(entry: LibraryItem, cloud: Boolean = false): Boolean = itemId(entry.uid) && entry.aliases.all(::itemId) &&
        entry.memberships.all { collectionId(it.key) && Stamps.valid(it.value.t) } &&
        entry.keys.all { it.length <= 128 && keyCollection(it) != null } &&
        entry.title?.v?.let { bytes(it) <= 4096 } != false && entry.content?.let { valid(it.v, cloud) } != false &&
        listOfNotNull(entry.content?.t, entry.title?.t, entry.favorite?.t, entry.deleted?.t, entry.withdrawn?.t, entry.metaStamp)
            .all(Stamps::valid)

    fun valid(content: LibraryContent, cloud: Boolean): Boolean = (if (content.sealed) sealed(content) else content.kind in kinds && content.secret == null) &&
        (content.text == null || content.kind != "image" && content.kind != "file" && (cloud || bytes(content.text) <= LibraryPage.INLINE_BYTES)) &&
        (content.sha256 == null || isHex(content.sha256, 64)) && (content.name == null || bytes(content.name) <= 4096) &&
        (content.mime == null || bytes(content.mime) <= 255) && (content.size ?: 0) >= 0 &&
        content.formats.keys.all { if (content.sealed) it == LibraryContent.SEALED else it == "html" || it == "rtf" } && content.formats.values.sumOf(String::length) <= 1_398_112

    private fun sealed(content: LibraryContent) = content.formats.isNotEmpty() && (content.secret == null || bytes(content.secret) <= 64) &&
        (if (content.text == null) content.sha256 != null && content.size != null else content.text.isEmpty())
}

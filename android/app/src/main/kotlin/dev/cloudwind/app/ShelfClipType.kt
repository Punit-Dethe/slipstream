package dev.cloudwind.app

import dev.cloudwind.core.ShelfItem
import dev.cloudwind.core.ShelfSync

// Android display type. The shelf sync protocol carries videos as files.
internal const val CLIP_VIDEO = "video"

internal fun fileClipType(mime: String?, name: String?): String {
    val mediaType = mime.orEmpty().trim()
    return when {
        mediaType.startsWith("image/", ignoreCase = true) -> ShelfSync.KIND_IMAGE
        mediaType.startsWith("video/", ignoreCase = true) -> CLIP_VIDEO
        // Match cloudwind_shelf_core::kind_for_file when MIME gives no media type.
        else -> when (name.orEmpty().substringAfterLast('.', "").lowercase()) {
            "jpg", "jpeg", "png", "gif", "webp", "bmp", "heic", "heif", "avif", "tif", "tiff" -> ShelfSync.KIND_IMAGE
            "mp4", "mov", "m4v", "mkv", "webm", "avi", "3gp", "wmv" -> CLIP_VIDEO
            else -> ShelfSync.KIND_FILE
        }
    }
}

/** An item that is protected by itself, until it is unlocked. */
internal const val CLIP_PROTECTED = "protected"

/** What is in a protected item, in words. One that this version does not know is a note or a file. */
internal fun secretLabel(item: ShelfItem): String = when (item.secret) {
    "api_key" -> "API key"
    "password" -> "Password"
    "auth_token" -> "Auth token"
    "private_key" -> "Private key"
    "credit_card" -> "Credit card"
    "connection_string" -> "Connection string"
    "sign_in_link" -> "Sign-in link"
    "license_key" -> "License key"
    "protected_note" -> "Protected note"
    "protected_link" -> "Protected link"
    "protected_file" -> "Protected file"
    else -> if (item.has_file) "Protected file" else "Protected note"
}

internal val ShelfItem.clipType: String
    get() = if (secret != null) CLIP_PROTECTED else when (kind) {
        ShelfSync.KIND_FILE -> fileClipType(mime, name)
        ShelfSync.KIND_IMAGE -> if (fileClipType(mime, name) == CLIP_VIDEO) CLIP_VIDEO else kind
        ShelfSync.KIND_TEXT -> {
            val rawText = text
            if (!has_rich && rawText != null && ShelfSync.looksLikeCode(rawText)) {
                ShelfSync.KIND_CODE
            } else {
                ShelfSync.KIND_TEXT
            }
        }
        else -> kind
    }

internal val ShelfItem.isCodeClip: Boolean
    get() = clipType == ShelfSync.KIND_CODE

internal val ShelfItem.isRichTextClip: Boolean
    get() = kind == ShelfSync.KIND_TEXT && has_rich && !isCodeClip

internal val ShelfItem.isFileClip: Boolean
    get() = kind == ShelfSync.KIND_FILE || kind == ShelfSync.KIND_IMAGE

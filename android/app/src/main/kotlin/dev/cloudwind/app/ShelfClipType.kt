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

internal val ShelfItem.clipType: String
    get() = when (kind) {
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

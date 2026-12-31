package dev.cloudwind.app.ui

import android.graphics.BitmapFactory
import android.graphics.ImageDecoder
import android.net.Uri
import android.util.LruCache
import android.util.Size as AndroidSize
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.Image
import androidx.compose.foundation.layout.size
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import dev.cloudwind.app.CLIP_PROTECTED
import dev.cloudwind.app.CLIP_VIDEO
import dev.cloudwind.core.ShelfItem
import java.io.File
import java.nio.ByteBuffer
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale
import kotlin.math.cos
import kotlin.math.sin
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

/** Curated collection folder colors (iOS-like dark palette). */
/** Row 1 of the PC Liquid Glass collection palette (Cool & classic smoked glass). */
val CollectionPaletteMuted: List<Pair<String, Color>> = listOf(
    "#1A2B45" to Color(0xFF1A2B45), // Navy
    "#3E1D24" to Color(0xFF3E1D24), // Wine
    "#1B3328" to Color(0xFF1B3328), // Pine
    "#18353B" to Color(0xFF18353B), // Teal
    "#262F3D" to Color(0xFF262F3D), // Slate
)

/** Row 2 of the PC Liquid Glass collection palette (Warm, earth & dusk smoked glass). */
val CollectionPaletteTonal: List<Pair<String, Color>> = listOf(
    "#282442" to Color(0xFF282442), // Indigo
    "#3D2433" to Color(0xFF3D2433), // Rose
    "#40271E" to Color(0xFF40271E), // Terracotta
    "#3A2E1B" to Color(0xFF3A2E1B), // Ochre
    "#2B3321" to Color(0xFF2B3321), // Olive
)

/** Full 10-color low-saturation Liquid Glass palette matching desktop Shelf 1:1. */
val CollectionPalette: List<Pair<String, Color>> = CollectionPaletteMuted + CollectionPaletteTonal

private fun hueToRgb(p: Double, q: Double, tIn: Double): Double {
    var t = tIn
    if (t < 0.0) t += 1.0
    if (t > 1.0) t -= 1.0
    return when {
        t < 1.0 / 6.0 -> p + (q - p) * 6.0 * t
        t < 0.5 -> q
        t < 2.0 / 3.0 -> p + (q - p) * (2.0 / 3.0 - t) * 6.0
        else -> p
    }
}

/**
 * Lifts dark collection colors in HSL so folder icons and swatches remain calm and clearly
 * visible on dark cards while keeping the same hue. Already-bright colors stay unchanged.
 */
internal fun liftCollectionRgb(r: Double, g: Double, b: Double): Triple<Double, Double, Double> {
    val maxC = maxOf(r, g, b)
    val minC = minOf(r, g, b)
    val d = maxC - minC
    val l = (maxC + minC) / 2.0
    if (l >= 0.45) return Triple(r, g, b)

    var h = 0.0
    var s = 0.0
    if (d > 0.0) {
        s = if (l > 0.5) d / (2.0 - maxC - minC) else d / (maxC + minC)
        h = when (maxC) {
            r -> ((g - b) / d + if (g < b) 6.0 else 0.0) / 6.0
            g -> ((b - r) / d + 2.0) / 6.0
            else -> ((r - g) / d + 4.0) / 6.0
        }
    }

    val newL = 0.62 + (l / 0.45) * 0.06
    val newS = if (s > 0.05) (s * 1.25).coerceIn(0.35, 0.60) else s
    if (newS == 0.0) return Triple(newL, newL, newL)

    val q = if (newL < 0.5) newL * (1.0 + newS) else newL + newS - newL * newS
    val p = 2.0 * newL - q
    return Triple(
        hueToRgb(p, q, h + 1.0 / 3.0),
        hueToRgb(p, q, h),
        hueToRgb(p, q, h - 1.0 / 3.0),
    )
}

/** On a white page every collection color is set deeper, with the same hue. */
internal fun deepenCollectionRgb(r: Double, g: Double, b: Double): Triple<Double, Double, Double> {
    val lifted = liftCollectionRgb(r, g, b)
    val l = (maxOf(lifted.first, lifted.second, lifted.third) + minOf(lifted.first, lifted.second, lifted.third)) / 2
    if (l <= 0.46) return lifted
    val k = 0.46 / l
    return Triple(lifted.first * k, lifted.second * k, lifted.third * k)
}

fun collectionDisplayColor(color: Color, isDark: Boolean = true): Color {
    val (nr, ng, nb) = if (isDark) liftCollectionRgb(color.red.toDouble(), color.green.toDouble(), color.blue.toDouble())
    else deepenCollectionRgb(color.red.toDouble(), color.green.toDouble(), color.blue.toDouble())
    return Color(nr.toFloat(), ng.toFloat(), nb.toFloat(), color.alpha)
}

/** Parses a stored collection color for folder icons and swatches on a dark or a light page. */
fun collectionColor(raw: String?, fallback: Color, isDark: Boolean = true): Color {
    val parsed = parseHexColor(raw, Color.Unspecified)
    if (parsed == Color.Unspecified) return fallback
    return collectionDisplayColor(parsed, isDark)
}

/** Safely parses `#RGB`, `#RRGGBB`, or `#AARRGGBB` hex colors without throwing. */
fun parseHexColor(raw: String?, fallback: Color): Color {
    val s = raw?.trim()?.removePrefix("#") ?: return fallback
    return try {
        when (s.length) {
            3 -> {
                val r = s[0].digitToInt(16) * 17
                val g = s[1].digitToInt(16) * 17
                val b = s[2].digitToInt(16) * 17
                Color(r, g, b)
            }
            6 -> {
                val v = s.toLong(16)
                Color(0xFF000000L or v)
            }
            8 -> {
                val v = s.toLong(16)
                Color(v)
            }
            else -> fallback
        }
    } catch (_: Exception) {
        fallback
    }
}

fun relativeTimeAgo(timeMs: Long, nowMs: Long): String {
    if (timeMs <= 0L) return ""
    val diffSec = ((nowMs - timeMs) / 1000L).coerceAtLeast(0L)
    return when {
        diffSec < 45L -> "Just now"
        diffSec < 3600L -> "${(diffSec / 60).coerceAtLeast(1)} min ago"
        diffSec < 86400L -> "${diffSec / 3600} hr ago"
        diffSec < 86400L * 2 -> "1 day ago"
        else -> "${diffSec / 86400} days ago"
    }
}

fun formatClipDate(timeMs: Long): String {
    if (timeMs <= 0L) return "Unknown"
    val fmt = SimpleDateFormat("yyyy MMM d, HH:mm", Locale.getDefault())
    return fmt.format(Date(timeMs))
}

/** The pictures of the cards that were seen last, at most 24 MB of them. */
private object ShelfDecodedThumbCache {
    private val cache = object : LruCache<String, ImageBitmap>(24 * 1024 * 1024) {
        override fun sizeOf(key: String, value: ImageBitmap) = value.width * value.height * 4
    }
    fun get(path: String): ImageBitmap? = cache.get(path)
    fun put(path: String, picture: ImageBitmap) { cache.put(path, picture) }
}

internal fun putShelfThumbInCacheForTest(key: String, bmp: ImageBitmap) {
    ShelfDecodedThumbCache.put(key, bmp)
}

/** A larger picture than the thumbnail, for the cards in Recent, when the file is on this phone anyway. */
private const val LARGE_PIXELS = 640

@Composable
internal fun rememberLargePicture(item: ShelfItem, find: suspend (ShelfItem) -> File?): ImageBitmap? {
    val key = "large:${item.id}:${item.updated}"
    var picture by remember(key) { mutableStateOf(ShelfDecodedThumbCache.get(key)) }
    LaunchedEffect(key) {
        if (picture != null) return@LaunchedEffect
        val file = find(item) ?: return@LaunchedEffect
        val loaded = withContext(Dispatchers.IO) { decodePicture(ImageDecoder.createSource(file), LARGE_PIXELS) }
        if (loaded != null) {
            ShelfDecodedThumbCache.put(key, loaded)
            picture = loaded
        }
    }
    return picture
}

@Composable
internal fun rememberShelfThumb(
    path: String?,
    mediaUri: String? = null,
    data: ByteArray? = null,
): ImageBitmap? {
    if (data != null) {
        var picture by remember(data) { mutableStateOf<ImageBitmap?>(null) }
        LaunchedEffect(data) {
            withContext(Dispatchers.Default) { decodePicture(ImageDecoder.createSource(ByteBuffer.wrap(data)), PICTURE_PIXELS) }
                ?.let { picture = it }
        }
        return picture
    }
    val context = LocalContext.current
    val key = path ?: mediaUri
    var bmp by remember(key) { mutableStateOf(key?.let { ShelfDecodedThumbCache.get(it) }) }

    LaunchedEffect(key) {
        if (key == null || bmp != null) return@LaunchedEffect
        val loaded = withContext(Dispatchers.IO) {
            try {
                if (path != null) {
                    val f = File(path)
                    if (f.length() > 0L) BitmapFactory.decodeFile(path)?.asImageBitmap() else null
                } else {
                    context.contentResolver.loadThumbnail(Uri.parse(mediaUri), AndroidSize(320, 320), null)
                        .asImageBitmap()
                }
            } catch (_: Exception) {
                null
            }
        }
        if (loaded != null) {
            ShelfDecodedThumbCache.put(key, loaded)
            bmp = loaded
        }
    }
    return bmp
}

/** Large enough for the sheet of an item. */
private const val PICTURE_PIXELS = 1280

private fun decodePicture(source: ImageDecoder.Source, pixels: Int): ImageBitmap? = try {
    ImageDecoder.decodeBitmap(source) { decoder, info, _ ->
        decoder.allocator = ImageDecoder.ALLOCATOR_SOFTWARE
        val scale = pixels.toFloat() / maxOf(info.size.width, info.size.height)
        if (scale < 1) decoder.setTargetSize((info.size.width * scale).toInt().coerceAtLeast(1), (info.size.height * scale).toInt().coerceAtLeast(1))
    }.asImageBitmap()
} catch (_: java.io.IOException) {
    null
}

// ==================== Crisp Stroke & Glyph Icons for Clipboard-First Screens ====================

@Composable
fun GearIcon(tint: Color, modifier: Modifier = Modifier.size(18.dp)) {
    Canvas(modifier) {
        val s = size.minDimension / 24f
        val sw = 1.9f * s
        val cx = 12f * s
        val cy = 12f * s
        drawCircle(tint, 3.2f * s, Offset(cx, cy), style = Stroke(sw))
        drawCircle(tint, 6.8f * s, Offset(cx, cy), style = Stroke(sw))
        for (i in 0 until 8) {
            val rad = Math.toRadians(i * 45.0)
            val x1 = (12f + 7.0f * cos(rad)).toFloat() * s
            val y1 = (12f + 7.0f * sin(rad)).toFloat() * s
            val x2 = (12f + 9.4f * cos(rad)).toFloat() * s
            val y2 = (12f + 9.4f * sin(rad)).toFloat() * s
            drawLine(tint, Offset(x1, y1), Offset(x2, y2), sw * 1.15f, StrokeCap.Round)
        }
    }
}

@Composable
fun BackArrowIcon(tint: Color, modifier: Modifier = Modifier.size(16.dp)) {
    Canvas(modifier) {
        val s = size.minDimension / 24f
        val p = Path().apply {
            moveTo(15f * s, 5.5f * s)
            lineTo(8.5f * s, 12f * s)
            lineTo(15f * s, 18.5f * s)
        }
        drawPath(p, tint, style = Stroke(2.3f * s, cap = StrokeCap.Round, join = StrokeJoin.Round))
    }
}

@Composable
fun StarIcon(tint: Color, filled: Boolean, modifier: Modifier = Modifier.size(18.dp)) {
    Canvas(modifier) {
        val s = size.minDimension / 24f
        val p = Path()
        for (i in 0 until 10) {
            val r = if (i % 2 == 0) 9.2f * s else 4.2f * s
            val angle = Math.toRadians(-90.0 + i * 36.0)
            val x = 12f * s + (r * cos(angle)).toFloat()
            val y = 12f * s + (r * sin(angle)).toFloat()
            if (i == 0) p.moveTo(x, y) else p.lineTo(x, y)
        }
        p.close()
        if (filled) {
            drawPath(p, tint)
        } else {
            drawPath(p, tint, style = Stroke(1.85f * s, join = StrokeJoin.Round))
        }
    }
}

@Composable
fun FolderFilledIcon(tint: Color, modifier: Modifier = Modifier.size(20.dp)) {
    Canvas(modifier) {
        val s = size.minDimension / 24f
        val p = Path().apply {
            moveTo(4.5f * s, 19f * s)
            lineTo(19.5f * s, 19f * s)
            quadraticTo(21.5f * s, 19f * s, 21.5f * s, 17f * s)
            lineTo(21.5f * s, 9.2f * s)
            quadraticTo(21.5f * s, 7.2f * s, 19.5f * s, 7.2f * s)
            lineTo(11.6f * s, 7.2f * s)
            lineTo(10.0f * s, 5.3f * s)
            quadraticTo(9.4f * s, 4.8f * s, 8.6f * s, 4.8f * s)
            lineTo(4.5f * s, 4.8f * s)
            quadraticTo(2.5f * s, 4.8f * s, 2.5f * s, 6.8f * s)
            lineTo(2.5f * s, 17f * s)
            quadraticTo(2.5f * s, 19f * s, 4.5f * s, 19f * s)
            close()
        }
        drawPath(p, tint)
    }
}

@Composable
fun SearchIcon(tint: Color, modifier: Modifier = Modifier.size(16.dp)) {
    Canvas(modifier) {
        val s = size.minDimension / 24f
        val sw = 2.0f * s
        drawCircle(tint, 6.8f * s, Offset(10.5f * s, 10.5f * s), style = Stroke(sw))
        drawLine(tint, Offset(15.6f * s, 15.6f * s), Offset(20.2f * s, 20.2f * s), sw, StrokeCap.Round)
    }
}

@Composable
fun CopyIcon(tint: Color, modifier: Modifier = Modifier.size(17.dp)) {
    Canvas(modifier) {
        val s = size.minDimension / 24f
        val sw = 1.9f * s
        val stroke = Stroke(sw, cap = StrokeCap.Round, join = StrokeJoin.Round)
        drawRoundRect(tint, Offset(8.5f * s, 8.5f * s), Size(11.5f * s, 12f * s), CornerRadius(2.4f * s, 2.4f * s), style = stroke)
        val back = Path().apply {
            moveTo(6f * s, 15.5f * s)
            lineTo(5.5f * s, 15.5f * s)
            quadraticTo(4f * s, 15.5f * s, 4f * s, 14f * s)
            lineTo(4f * s, 5.5f * s)
            quadraticTo(4f * s, 4f * s, 5.5f * s, 4f * s)
            lineTo(14f * s, 4f * s)
            quadraticTo(15.5f * s, 4f * s, 15.5f * s, 5.5f * s)
            lineTo(15.5f * s, 6f * s)
        }
        drawPath(back, tint, style = stroke)
    }
}

@Composable
fun TrashIcon(tint: Color, modifier: Modifier = Modifier.size(17.dp)) {
    Canvas(modifier) {
        val s = size.minDimension / 24f
        val sw = 1.9f * s
        val stroke = Stroke(sw, cap = StrokeCap.Round, join = StrokeJoin.Round)
        drawLine(tint, Offset(4.5f * s, 6.5f * s), Offset(19.5f * s, 6.5f * s), sw, StrokeCap.Round)
        drawRoundRect(tint, Offset(9f * s, 3.5f * s), Size(6f * s, 3f * s), CornerRadius(1.2f * s, 1.2f * s), style = stroke)
        val body = Path().apply {
            moveTo(6.5f * s, 6.5f * s)
            lineTo(7.4f * s, 19.2f * s)
            quadraticTo(7.5f * s, 20.5f * s, 9f * s, 20.5f * s)
            lineTo(15f * s, 20.5f * s)
            quadraticTo(16.5f * s, 20.5f * s, 16.6f * s, 19.2f * s)
            lineTo(17.5f * s, 6.5f * s)
        }
        drawPath(body, tint, style = stroke)
        drawLine(tint, Offset(10.2f * s, 10.5f * s), Offset(10.2f * s, 16.8f * s), sw, StrokeCap.Round)
        drawLine(tint, Offset(13.8f * s, 10.5f * s), Offset(13.8f * s, 16.8f * s), sw, StrokeCap.Round)
    }
}

@Composable
fun ShareIcon(tint: Color, modifier: Modifier = Modifier.size(17.dp)) {
    Canvas(modifier) {
        val s = size.minDimension / 24f
        val sw = 1.9f * s
        val stroke = Stroke(sw, cap = StrokeCap.Round, join = StrokeJoin.Round)
        drawLine(tint, Offset(12f * s, 15f * s), Offset(12f * s, 4f * s), sw, StrokeCap.Round)
        val arrow = Path().apply {
            moveTo(8.2f * s, 7.8f * s)
            lineTo(12f * s, 4f * s)
            lineTo(15.8f * s, 7.8f * s)
        }
        drawPath(arrow, tint, style = stroke)
        val box = Path().apply {
            moveTo(5.5f * s, 12.5f * s)
            lineTo(5.5f * s, 18.2f * s)
            quadraticTo(5.5f * s, 20f * s, 7.3f * s, 20f * s)
            lineTo(16.7f * s, 20f * s)
            quadraticTo(18.5f * s, 20f * s, 18.5f * s, 18.2f * s)
            lineTo(18.5f * s, 12.5f * s)
        }
        drawPath(box, tint, style = stroke)
    }
}

@Composable
fun ExternalLinkIcon(tint: Color, modifier: Modifier = Modifier.size(16.dp)) {
    Canvas(modifier) {
        val s = size.minDimension / 24f
        val sw = 2.0f * s
        val stroke = Stroke(sw, cap = StrokeCap.Round, join = StrokeJoin.Round)
        drawLine(tint, Offset(7f * s, 17f * s), Offset(17.5f * s, 6.5f * s), sw, StrokeCap.Round)
        val head = Path().apply {
            moveTo(10.5f * s, 6.5f * s)
            lineTo(17.5f * s, 6.5f * s)
            lineTo(17.5f * s, 13.5f * s)
        }
        drawPath(head, tint, style = stroke)
    }
}

@Composable
fun TextTypeIcon(tint: Color, modifier: Modifier = Modifier.size(18.dp)) {
    Canvas(modifier) {
        val s = size.minDimension / 24f
        val sw = 1.9f * s
        drawLine(tint, Offset(4.5f * s, 7f * s), Offset(19.5f * s, 7f * s), sw, StrokeCap.Round)
        drawLine(tint, Offset(4.5f * s, 12f * s), Offset(19.5f * s, 12f * s), sw, StrokeCap.Round)
        drawLine(tint, Offset(4.5f * s, 17f * s), Offset(13.5f * s, 17f * s), sw, StrokeCap.Round)
    }
}

@Composable
fun CodeTypeIcon(tint: Color, modifier: Modifier = Modifier.size(18.dp)) {
    Canvas(modifier) {
        val s = size.minDimension / 24f
        val sw = 1.9f * s
        val stroke = Stroke(sw, cap = StrokeCap.Round, join = StrokeJoin.Round)
        val left = Path().apply {
            moveTo(8.5f * s, 7.5f * s)
            lineTo(4f * s, 12f * s)
            lineTo(8.5f * s, 16.5f * s)
        }
        val right = Path().apply {
            moveTo(15.5f * s, 7.5f * s)
            lineTo(20f * s, 12f * s)
            lineTo(15.5f * s, 16.5f * s)
        }
        drawPath(left, tint, style = stroke)
        drawPath(right, tint, style = stroke)
        drawLine(tint, Offset(13.5f * s, 6f * s), Offset(10.5f * s, 18f * s), sw, StrokeCap.Round)
    }
}

@Composable
fun LinkTypeIcon(tint: Color, modifier: Modifier = Modifier.size(18.dp)) {
    Canvas(modifier) {
        val s = size.minDimension / 24f
        val sw = 1.9f * s
        val stroke = Stroke(sw, cap = StrokeCap.Round, join = StrokeJoin.Round)
        drawRoundRect(tint, Offset(3.2f * s, 8.2f * s), Size(9.5f * s, 7.6f * s), CornerRadius(3.8f * s, 3.8f * s), style = stroke)
        drawRoundRect(tint, Offset(11.3f * s, 8.2f * s), Size(9.5f * s, 7.6f * s), CornerRadius(3.8f * s, 3.8f * s), style = stroke)
    }
}

@Composable
fun ColorSwatchTypeIcon(tint: Color, modifier: Modifier = Modifier.size(18.dp)) {
    Canvas(modifier) {
        val s = size.minDimension / 24f
        val sw = 1.9f * s
        drawCircle(tint, 8.2f * s, Offset(12f * s, 12f * s), style = Stroke(sw))
        drawCircle(tint, 3.5f * s, Offset(12f * s, 12f * s))
    }
}

@Composable
private fun VideoTypeIcon(tint: Color, modifier: Modifier = Modifier.size(18.dp)) {
    Canvas(modifier) {
        val s = size.minDimension / 24f
        val triangle = Path().apply {
            moveTo(8f * s, 5f * s)
            lineTo(19f * s, 12f * s)
            lineTo(8f * s, 19f * s)
            close()
        }
        drawPath(color = tint, path = triangle)
    }
}

@Composable
internal fun VideoPlayBadge(modifier: Modifier = Modifier) = PlayBadge(58.dp, modifier)

@Composable
fun KindIcon(kind: String, tint: Color, modifier: Modifier = Modifier.size(18.dp)) {
    when (kind) {
        "text" -> TextTypeIcon(tint, modifier)
        "code" -> CodeTypeIcon(tint, modifier)
        "link" -> LinkTypeIcon(tint, modifier)
        "image" -> PhotoTileIcon(tint, modifier)
        CLIP_VIDEO -> VideoTypeIcon(tint, modifier)
        "color" -> ColorSwatchTypeIcon(tint, modifier)
        CLIP_PROTECTED -> LockIcon(tint, modifier)
        else -> FileDocTileIcon(tint, modifier)
    }
}

fun kindLabel(kind: String): String = when (kind) {
    "text" -> "Text"
    "link" -> "Link"
    "image" -> "Image"
    CLIP_VIDEO -> "Video"
    "file" -> "File"
    "color" -> "Color"
    "code" -> "Code"
    CLIP_PROTECTED -> "Protected"
    else -> "Clip"
}

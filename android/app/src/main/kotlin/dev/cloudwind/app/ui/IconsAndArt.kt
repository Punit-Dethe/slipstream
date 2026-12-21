package dev.cloudwind.app.ui

import android.graphics.BitmapFactory
import android.util.LruCache
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.Image
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import java.io.File
import kotlin.math.cos
import kotlin.math.sin
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

// ==================== Minimalist Apple-Stroke Vector Icons ====================

@Composable
fun BrandGlyphIcon(tint: Color, modifier: Modifier = Modifier.size(22.dp)) {
    Canvas(modifier) {
        val s = size.minDimension * 1.18f
        val ox = (size.width - s) / 2f
        val oy = (size.height - s) / 2f
        val mark = Path().apply {
            for (side in intArrayOf(-1, 1)) {
                fun x(u: Float) = ox + (if (side == -1) u else 1f - u) * s
                fun y(v: Float) = oy + v * s
                moveTo(x(0.478f), y(0.135f))
                lineTo(x(0.478f), y(0.353f))
                cubicTo(x(0.478f), y(0.415f), x(0.440f), y(0.466f), x(0.336f), y(0.495f))
                cubicTo(x(0.438f), y(0.514f), x(0.478f), y(0.554f), x(0.478f), y(0.620f))
                lineTo(x(0.478f), y(0.684f))
                lineTo(x(0.153f), y(0.863f))
                lineTo(x(0.153f), y(0.776f))
                cubicTo(x(0.153f), y(0.728f), x(0.168f), y(0.706f), x(0.194f), y(0.683f))
                lineTo(x(0.314f), y(0.587f))
                lineTo(x(0.171f), y(0.635f))
                lineTo(x(0.171f), y(0.495f))
                cubicTo(x(0.171f), y(0.452f), x(0.186f), y(0.431f), x(0.215f), y(0.402f))
                close()
            }
        }
        drawPath(mark, tint)
    }
}

/** 4-square photo grid icon for History tab (matches cloudwind_v4.html). */
@Composable
fun HistoryGridTabIcon(tint: Color, modifier: Modifier = Modifier.size(22.dp)) {
    Canvas(modifier) {
        val s = size.minDimension / 24f
        val stroke = Stroke(width = 1.85f * s, join = StrokeJoin.Round)
        val r = CornerRadius(1.7f * s, 1.7f * s)
        val sz = Size(7f * s, 7f * s)
        drawRoundRect(tint, Offset(3.5f * s, 3.5f * s), sz, r, style = stroke)
        drawRoundRect(tint, Offset(13.5f * s, 3.5f * s), sz, r, style = stroke)
        drawRoundRect(tint, Offset(3.5f * s, 13.5f * s), sz, r, style = stroke)
        drawRoundRect(tint, Offset(13.5f * s, 13.5f * s), sz, r, style = stroke)
    }
}

@Composable
fun ReceiveTrayIcon(tint: Color, modifier: Modifier = Modifier.size(16.dp)) {
    Canvas(modifier) {
        val s = size.minDimension / 24f
        val stroke = Stroke(width = 2.0f * s, cap = StrokeCap.Round, join = StrokeJoin.Round)
        drawLine(tint, Offset(12f * s, 4f * s), Offset(12f * s, 14f * s), 2.0f * s, StrokeCap.Round)
        val arrow = Path().apply {
            moveTo(8.5f * s, 10.6f * s)
            lineTo(12f * s, 14.2f * s)
            lineTo(15.5f * s, 10.6f * s)
        }
        drawPath(arrow, tint, style = stroke)
        val tray = Path().apply {
            moveTo(4.5f * s, 16f * s)
            lineTo(4.5f * s, 17.5f * s)
            quadraticTo(4.5f * s, 19.5f * s, 6.5f * s, 19.5f * s)
            lineTo(17.5f * s, 19.5f * s)
            quadraticTo(19.5f * s, 19.5f * s, 19.5f * s, 17.5f * s)
            lineTo(19.5f * s, 16f * s)
        }
        drawPath(tray, tint, style = stroke)
    }
}

@Composable
fun FileDocTileIcon(tint: Color, modifier: Modifier = Modifier.size(20.dp)) {
    Canvas(modifier) {
        val s = size.minDimension / 24f
        val stroke = Stroke(width = 1.9f * s, cap = StrokeCap.Round, join = StrokeJoin.Round)
        val doc = Path().apply {
            moveTo(14f * s, 3.5f * s)
            lineTo(7.5f * s, 3.5f * s)
            quadraticTo(5.5f * s, 3.5f * s, 5.5f * s, 5.5f * s)
            lineTo(5.5f * s, 18.5f * s)
            quadraticTo(5.5f * s, 20.5f * s, 7.5f * s, 20.5f * s)
            lineTo(16.5f * s, 20.5f * s)
            quadraticTo(18.5f * s, 20.5f * s, 18.5f * s, 18.5f * s)
            lineTo(18.5f * s, 8.5f * s)
            close()
        }
        drawPath(doc, tint, style = stroke)
        val fold = Path().apply {
            moveTo(14f * s, 3.5f * s)
            lineTo(14f * s, 8.5f * s)
            lineTo(18.5f * s, 8.5f * s)
        }
        drawPath(fold, tint, style = stroke)
    }
}

@Composable
fun FilterCircleIcon(tint: Color, modifier: Modifier = Modifier.size(22.dp)) {
    Canvas(modifier) {
        val s = size.minDimension / 24f
        val sw = 1.85f * s
        drawCircle(tint, 9.5f * s, Offset(12f * s, 12f * s), style = Stroke(sw))
        drawLine(tint, Offset(7.5f * s, 9.5f * s), Offset(16.5f * s, 9.5f * s), sw, StrokeCap.Round)
        drawLine(tint, Offset(9.5f * s, 12.5f * s), Offset(14.5f * s, 12.5f * s), sw, StrokeCap.Round)
        drawLine(tint, Offset(11f * s, 15.5f * s), Offset(13f * s, 15.5f * s), sw, StrokeCap.Round)
    }
}

@Composable
fun PlusIcon(tint: Color, modifier: Modifier = Modifier.size(15.dp)) {
    Canvas(modifier) {
        val s = size.minDimension / 24f
        val sw = 2.4f * s
        drawLine(tint, Offset(12f * s, 5f * s), Offset(12f * s, 19f * s), sw, StrokeCap.Round)
        drawLine(tint, Offset(5f * s, 12f * s), Offset(19f * s, 12f * s), sw, StrokeCap.Round)
    }
}

@Composable
fun ThemeToggleIcon(isDark: Boolean, tint: Color, modifier: Modifier = Modifier.size(15.dp)) {
    Canvas(modifier) {
        val s = size.minDimension / 24f
        val sw = 2.2f * s
        if (isDark) {
            drawCircle(tint, 4.2f * s, Offset(12f * s, 12f * s))
            for (i in 0 until 8) {
                val rad = Math.toRadians(i * 45.0)
                val x1 = (12f + 7.2f * cos(rad)).toFloat() * s
                val y1 = (12f + 7.2f * sin(rad)).toFloat() * s
                val x2 = (12f + 9.5f * cos(rad)).toFloat() * s
                val y2 = (12f + 9.5f * sin(rad)).toFloat() * s
                drawLine(tint, Offset(x1, y1), Offset(x2, y2), sw, StrokeCap.Round)
            }
        } else {
            val moon = Path().apply {
                moveTo(20f * s, 14.5f * s)
                cubicTo(18.2f * s, 19.0f * s, 12.6f * s, 21.0f * s, 8.0f * s, 18.8f * s)
                cubicTo(3.6f * s, 16.8f * s, 2.2f * s, 11.2f * s, 4.8f * s, 6.8f * s)
                cubicTo(6.1f * s, 4.6f * s, 8.2f * s, 3.6f * s, 10.2f * s, 3.6f * s)
                cubicTo(8.3f * s, 6.8f * s, 8.8f * s, 11.0f * s, 12.0f * s, 13.4f * s)
                cubicTo(14.5f * s, 15.2f * s, 17.6f * s, 15.4f * s, 20f * s, 14.5f * s)
                close()
            }
            drawPath(moon, tint)
        }
    }
}

@Composable
fun ChevronIcon(tint: Color, modifier: Modifier = Modifier.size(13.dp)) {
    Canvas(modifier) {
        val s = size.minDimension / 24f
        val p = Path().apply {
            moveTo(9f * s, 5.5f * s)
            lineTo(15.5f * s, 12f * s)
            lineTo(9f * s, 18.5f * s)
        }
        drawPath(p, tint, style = Stroke(2.4f * s, cap = StrokeCap.Round, join = StrokeJoin.Round))
    }
}

@Composable
fun CheckSmallIcon(tint: Color, modifier: Modifier = Modifier.size(15.dp)) {
    Canvas(modifier) {
        val s = size.minDimension / 24f
        val p = Path().apply {
            moveTo(4.5f * s, 12.2f * s)
            lineTo(9.5f * s, 17.2f * s)
            lineTo(19.5f * s, 6.5f * s)
        }
        drawPath(p, tint, style = Stroke(2.6f * s, cap = StrokeCap.Round, join = StrokeJoin.Round))
    }
}

@Composable
fun CloseIcon(tint: Color, modifier: Modifier = Modifier.size(14.dp)) {
    Canvas(modifier) {
        val s = size.minDimension / 24f
        val sw = 2.4f * s
        drawLine(tint, Offset(6f * s, 6f * s), Offset(18f * s, 18f * s), sw, StrokeCap.Round)
        drawLine(tint, Offset(18f * s, 6f * s), Offset(6f * s, 18f * s), sw, StrokeCap.Round)
    }
}

@Composable
fun PhotoTileIcon(tint: Color, modifier: Modifier = Modifier.size(17.dp)) {
    Canvas(modifier) {
        val s = size.minDimension / 24f
        val stroke = Stroke(2.0f * s, cap = StrokeCap.Round, join = StrokeJoin.Round)
        drawRoundRect(tint, Offset(3f * s, 4f * s), Size(18f * s, 16f * s), CornerRadius(3f * s, 3f * s), style = stroke)
        drawCircle(tint, 1.8f * s, Offset(9f * s, 10f * s), style = stroke)
        val mtn = Path().apply {
            moveTo(21f * s, 16f * s)
            lineTo(16f * s, 11f * s)
            lineTo(8f * s, 19f * s)
        }
        drawPath(mtn, tint, style = stroke)
    }
}

@Composable
fun PcTileIcon(tint: Color, modifier: Modifier = Modifier.size(17.dp)) {
    Canvas(modifier) {
        val s = size.minDimension / 24f
        val stroke = Stroke(2.0f * s, cap = StrokeCap.Round, join = StrokeJoin.Round)
        drawRoundRect(tint, Offset(3f * s, 4f * s), Size(18f * s, 12f * s), CornerRadius(2.2f * s, 2.2f * s), style = stroke)
        drawLine(tint, Offset(8.5f * s, 20f * s), Offset(15.5f * s, 20f * s), 2.0f * s, StrokeCap.Round)
        drawLine(tint, Offset(12f * s, 16f * s), Offset(12f * s, 20f * s), 2.0f * s, StrokeCap.Round)
    }
}

@Composable
fun CloudIcon(tint: Color, modifier: Modifier = Modifier.size(18.dp)) {
    Canvas(modifier) {
        val s = size.minDimension / 24f
        val p = Path().apply {
            moveTo(7f * s, 19f * s)
            cubicTo(0.6f * s, 19f * s, 0.6f * s, 10.4f * s, 6.6f * s, 10f * s)
            cubicTo(7.4f * s, 3.4f * s, 16.4f * s, 3.2f * s, 17.4f * s, 10f * s)
            cubicTo(23f * s, 10.2f * s, 23f * s, 19f * s, 17.2f * s, 19f * s)
            close()
        }
        drawPath(p, tint, style = Stroke(2.0f * s, cap = StrokeCap.Round, join = StrokeJoin.Round))
    }
}

/** A collection that stays on this device, drawn like the computers' lock. */
@Composable
fun LockIcon(tint: Color, modifier: Modifier = Modifier.size(14.dp)) {
    Canvas(modifier) {
        val s = size.minDimension / 24f
        val stroke = Stroke(2.0f * s, cap = StrokeCap.Round, join = StrokeJoin.Round)
        drawRoundRect(tint, Offset(5f * s, 11f * s), Size(14f * s, 10f * s), CornerRadius(2f * s), style = stroke)
        val shackle = Path().apply {
            moveTo(8.5f * s, 11f * s)
            lineTo(8.5f * s, 8f * s)
            cubicTo(8.5f * s, 3.4f * s, 15.5f * s, 3.4f * s, 15.5f * s, 8f * s)
            lineTo(15.5f * s, 11f * s)
        }
        drawPath(shackle, tint, style = stroke)
    }
}

/** A collection whose items stay out of Google Drive. */
@Composable
fun CloudOffIcon(tint: Color, modifier: Modifier = Modifier.size(15.dp)) {
    Box(modifier) {
        CloudIcon(tint, Modifier.matchParentSize())
        Canvas(Modifier.matchParentSize()) {
            val s = size.minDimension / 24f
            drawLine(tint, Offset(3.5f * s, 3.5f * s), Offset(20.5f * s, 20.5f * s), 2.0f * s, StrokeCap.Round)
        }
    }
}

@Composable
fun PhoneTileIcon(tint: Color, modifier: Modifier = Modifier.size(17.dp)) {
    Canvas(modifier) {
        val s = size.minDimension / 24f
        val stroke = Stroke(2.0f * s, cap = StrokeCap.Round, join = StrokeJoin.Round)
        drawRoundRect(tint, Offset(6f * s, 2.5f * s), Size(12f * s, 19f * s), CornerRadius(2.6f * s, 2.6f * s), style = stroke)
        drawLine(tint, Offset(10.5f * s, 18f * s), Offset(13.5f * s, 18f * s), 2.0f * s, StrokeCap.Round)
    }
}

// ==================== Cached WebP Preview Renderer + Fallback Artwork ====================

/** Bounded in-memory LRU cache for decoded 320px WebP thumbnails so the 4-column grid scrolls smoothly. */
private object DecodedThumbCache {
    private val cache = LruCache<String, ImageBitmap>(80)
    fun get(path: String): ImageBitmap? = cache.get(path)
    fun put(path: String, bmp: ImageBitmap) { cache.put(path, bmp) }
}

@Composable
fun CachedThumbImage(
    thumbDirPath: String,
    thumbFile: String?,
    fallbackArt: ThumbArt,
    modifier: Modifier = Modifier,
    cornerRadius: Dp = 0.dp,
    showBorder: Boolean = false,
) {
    val fullPath = if (thumbDirPath.isNotEmpty() && !thumbFile.isNullOrBlank()) "$thumbDirPath/$thumbFile" else null
    var bmp by remember(fullPath) { mutableStateOf(fullPath?.let { DecodedThumbCache.get(it) }) }

    LaunchedEffect(fullPath) {
        if (fullPath == null || bmp != null) return@LaunchedEffect
        val loaded = withContext(Dispatchers.IO) {
            try {
                val f = File(fullPath)
                if (!f.exists() || f.length() <= 0L) null
                else BitmapFactory.decodeFile(fullPath)?.asImageBitmap()
            } catch (_: Exception) {
                null
            }
        }
        if (loaded != null) {
            DecodedThumbCache.put(fullPath, loaded)
            bmp = loaded
        }
    }

    val shape = RoundedCornerShape(cornerRadius)
    val shaped = if (cornerRadius > 0.dp) {
        modifier
            .clip(shape)
            .then(if (showBorder) Modifier.border(0.5.dp, CwTheme.colors.cardBorder, shape) else Modifier)
    } else {
        modifier
    }

    val loadedBmp = bmp
    if (loadedBmp != null) {
        Image(
            bitmap = loadedBmp,
            contentDescription = null,
            contentScale = ContentScale.Crop,
            modifier = shaped,
        )
    } else {
        ArtworkThumbnail(
            art = fallbackArt,
            modifier = modifier,
            cornerRadius = cornerRadius,
            showBorder = showBorder,
        )
    }
}

enum class ThumbArt { SUNSET, COAST, DESERT, VIDEO, SCREENSHOT, DOCUMENT, FOREST, NIGHT }

fun thumbArtForFolder(relPath: String): ThumbArt {
    val p = relPath.lowercase()
    return when {
        "screenshot" in p -> ThumbArt.SCREENSHOT
        "video" in p || "movie" in p || "clip" in p -> ThumbArt.VIDEO
        "download" in p -> ThumbArt.DOCUMENT
        "whatsapp" in p -> ThumbArt.FOREST
        "telegram" in p -> ThumbArt.COAST
        "canva" in p -> ThumbArt.DESERT
        "dcim" in p || "camera" in p -> ThumbArt.SUNSET
        else -> ThumbArt.COAST
    }
}

fun thumbArtForItem(name: String, relPath: String, isVideo: Boolean, seed: Long): ThumbArt {
    val n = name.lowercase()
    val p = relPath.lowercase()
    if ("screenshot" in n || "screenshot" in p) return ThumbArt.SCREENSHOT
    if (n.endsWith(".pdf") || "document" in p || "scan" in p) return ThumbArt.DOCUMENT
    if (isVideo) return ThumbArt.VIDEO
    val landscapes = listOf(ThumbArt.SUNSET, ThumbArt.COAST, ThumbArt.FOREST, ThumbArt.DESERT, ThumbArt.NIGHT)
    val idx = ((seed % landscapes.size) + landscapes.size).toInt() % landscapes.size
    return landscapes[idx]
}

@Composable
fun ArtworkThumbnail(
    art: ThumbArt,
    modifier: Modifier = Modifier,
    cornerRadius: Dp = 10.dp,
    showBorder: Boolean = false,
) {
    val borderColor = CwTheme.colors.cardBorder
    val shape = RoundedCornerShape(cornerRadius)
    Canvas(
        modifier
            .then(if (cornerRadius > 0.dp) Modifier.clip(shape) else Modifier)
            .then(if (showBorder && cornerRadius > 0.dp) Modifier.border(0.5.dp, borderColor, shape) else Modifier),
    ) {
        val w = size.width
        val h = size.height
        when (art) {
            ThumbArt.SUNSET -> {
                drawRect(Brush.verticalGradient(listOf(Color(0xFFDCE8F2), Color(0xFFF3E0C8), Color(0xFFDFB98E))))
                drawCircle(Color(0xE6FFF8EC), radius = w * 0.095f, center = Offset(w * 0.70f, h * 0.28f))
                drawPath(
                    Path().apply {
                        moveTo(0f, h * 0.64f)
                        quadraticTo(w * 0.30f, h * 0.48f, w * 0.56f, h * 0.62f)
                        quadraticTo(w * 0.80f, h * 0.72f, w, h * 0.57f)
                        lineTo(w, h); lineTo(0f, h); close()
                    },
                    Color(0xB3B9A48E),
                )
                drawPath(
                    Path().apply {
                        moveTo(0f, h * 0.74f)
                        quadraticTo(w * 0.35f, h * 0.62f, w * 0.65f, h * 0.76f)
                        quadraticTo(w * 0.85f, h * 0.82f, w, h * 0.70f)
                        lineTo(w, h); lineTo(0f, h); close()
                    },
                    Color(0xD96E6A63),
                )
                drawPath(
                    Path().apply {
                        moveTo(0f, h * 0.85f)
                        quadraticTo(w * 0.45f, h * 0.78f, w, h * 0.85f)
                        lineTo(w, h); lineTo(0f, h); close()
                    },
                    Color(0xFF3A3B3E),
                )
            }
            ThumbArt.COAST -> {
                drawRect(Brush.linearGradient(listOf(Color(0xFFCFE3F1), Color(0xFF9CC3DD), Color(0xFF5E8FB1))))
                drawCircle(Color(0xD9FFFFFF), radius = w * 0.085f, center = Offset(w * 0.28f, h * 0.25f))
                drawPath(
                    Path().apply {
                        moveTo(0f, h * 0.60f)
                        quadraticTo(w * 0.32f, h * 0.52f, w * 0.62f, h * 0.60f)
                        quadraticTo(w * 0.85f, h * 0.65f, w, h * 0.56f)
                        lineTo(w, h); lineTo(0f, h); close()
                    },
                    Color(0xB32F5E80),
                )
                drawPath(
                    Path().apply {
                        moveTo(0f, h * 0.75f)
                        quadraticTo(w * 0.38f, h * 0.66f, w * 0.72f, h * 0.76f)
                        lineTo(w, h * 0.72f); lineTo(w, h); lineTo(0f, h); close()
                    },
                    Color(0xFF173850),
                )
            }
            ThumbArt.FOREST -> {
                drawRect(Brush.verticalGradient(listOf(Color(0xFFDDE9E2), Color(0xFFAFC9BA))))
                drawCircle(Color(0xD9F7FBF4), radius = w * 0.085f, center = Offset(w * 0.64f, h * 0.24f))
                drawPath(
                    Path().apply {
                        moveTo(0f, h * 0.58f)
                        quadraticTo(w * 0.28f, h * 0.46f, w * 0.55f, h * 0.58f)
                        quadraticTo(w * 0.82f, h * 0.68f, w, h * 0.54f)
                        lineTo(w, h); lineTo(0f, h); close()
                    },
                    Color(0xB37C9F8D),
                )
                drawPath(
                    Path().apply {
                        moveTo(0f, h * 0.72f)
                        quadraticTo(w * 0.36f, h * 0.62f, w * 0.72f, h * 0.74f)
                        lineTo(w, h * 0.70f); lineTo(w, h); lineTo(0f, h); close()
                    },
                    Color(0xD9476B5C),
                )
                drawPath(
                    Path().apply {
                        moveTo(0f, h * 0.84f)
                        quadraticTo(w * 0.48f, h * 0.77f, w, h * 0.84f)
                        lineTo(w, h); lineTo(0f, h); close()
                    },
                    Color(0xFF22392F),
                )
            }
            ThumbArt.DESERT -> {
                drawRect(Brush.verticalGradient(listOf(Color(0xFFE6EEF4), Color(0xFFF0DCC2), Color(0xFFD3A877))))
                drawCircle(Color(0xD9FFFBF2), radius = w * 0.085f, center = Offset(w * 0.75f, h * 0.27f))
                drawPath(
                    Path().apply {
                        moveTo(0f, h * 0.64f)
                        quadraticTo(w * 0.35f, h * 0.50f, w * 0.68f, h * 0.64f)
                        lineTo(w, h * 0.60f); lineTo(w, h); lineTo(0f, h); close()
                    },
                    Color(0xB3A9774A),
                )
                drawPath(
                    Path().apply {
                        moveTo(0f, h * 0.78f)
                        quadraticTo(w * 0.42f, h * 0.66f, w * 0.80f, h * 0.78f)
                        lineTo(w, h * 0.75f); lineTo(w, h); lineTo(0f, h); close()
                    },
                    Color(0xFF6E4A2C),
                )
            }
            ThumbArt.NIGHT -> {
                drawRect(Brush.verticalGradient(listOf(Color(0xFF1E2733), Color(0xFF2D3A4A))))
                drawCircle(Color(0xCCE8EEF5), radius = w * 0.075f, center = Offset(w * 0.32f, h * 0.26f))
                drawPath(
                    Path().apply {
                        moveTo(0f, h * 0.62f)
                        quadraticTo(w * 0.30f, h * 0.52f, w * 0.62f, h * 0.64f)
                        lineTo(w, h * 0.58f); lineTo(w, h); lineTo(0f, h); close()
                    },
                    Color(0xB33E5266),
                )
                drawPath(
                    Path().apply {
                        moveTo(0f, h * 0.78f)
                        quadraticTo(w * 0.45f, h * 0.70f, w, h * 0.78f)
                        lineTo(w, h); lineTo(0f, h); close()
                    },
                    Color(0xFF141B24),
                )
            }
            ThumbArt.VIDEO -> {
                drawRect(Brush.verticalGradient(listOf(Color(0xFFD7E6DF), Color(0xFF84A697), Color(0xFF29463E))))
                drawPath(
                    Path().apply {
                        moveTo(0f, h * 0.58f); lineTo(w * 0.28f, h * 0.38f)
                        lineTo(w * 0.58f, h * 0.60f); lineTo(w * 0.80f, h * 0.37f)
                        lineTo(w, h * 0.57f); lineTo(w, h); lineTo(0f, h); close()
                    },
                    Color(0x9937574E),
                )
                drawPath(
                    Path().apply {
                        moveTo(0f, h * 0.73f)
                        quadraticTo(w * 0.42f, h * 0.64f, w, h * 0.70f)
                        lineTo(w, h); lineTo(0f, h); close()
                    },
                    Color(0xE01B302A),
                )
            }
            ThumbArt.SCREENSHOT -> {
                drawRect(Color(0xFF1C1F25))
                drawRoundRect(Color(0xFF2B3039), Offset(w * 0.14f, h * 0.14f), Size(w * 0.72f, h * 0.22f), CornerRadius(w * 0.06f, w * 0.06f))
                drawRoundRect(Color(0xFF2B3039), Offset(w * 0.14f, h * 0.42f), Size(w * 0.72f, h * 0.44f), CornerRadius(w * 0.06f, w * 0.06f))
                drawRoundRect(Color(0xFF8C95A3), Offset(w * 0.21f, h * 0.22f), Size(w * 0.30f, h * 0.05f), CornerRadius(4f, 4f))
                drawRoundRect(Color(0xD90A84FF), Offset(w * 0.21f, h * 0.51f), Size(w * 0.40f, h * 0.04f), CornerRadius(4f, 4f))
                drawRoundRect(Color(0xFF4A515D), Offset(w * 0.21f, h * 0.61f), Size(w * 0.52f, h * 0.04f), CornerRadius(4f, 4f))
                drawRoundRect(Color(0xFF4A515D), Offset(w * 0.21f, h * 0.70f), Size(w * 0.34f, h * 0.04f), CornerRadius(4f, 4f))
            }
            ThumbArt.DOCUMENT -> {
                drawRect(Color(0xFFE9ECF0))
                drawRoundRect(Color.White, Offset(w * 0.22f, h * 0.12f), Size(w * 0.56f, h * 0.76f), CornerRadius(w * 0.05f, w * 0.05f))
                drawRoundRect(Color(0xCC007AFF), Offset(w * 0.31f, h * 0.24f), Size(w * 0.24f, h * 0.05f), CornerRadius(4f, 4f))
                drawRoundRect(Color(0xFFD3D8DF), Offset(w * 0.31f, h * 0.36f), Size(w * 0.38f, h * 0.035f), CornerRadius(4f, 4f))
                drawRoundRect(Color(0xFFD3D8DF), Offset(w * 0.31f, h * 0.44f), Size(w * 0.34f, h * 0.035f), CornerRadius(4f, 4f))
                drawRoundRect(Color(0xFFD3D8DF), Offset(w * 0.31f, h * 0.52f), Size(w * 0.38f, h * 0.035f), CornerRadius(4f, 4f))
            }
        }
    }
}

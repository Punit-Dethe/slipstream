package dev.cloudwind.app.ui

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.layout.size
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.unit.dp
import kotlin.math.cos
import kotlin.math.sin

// ==================== Minimalist Apple-Stroke Vector Icons ====================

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

@Composable
fun PhoneTileIcon(tint: Color, modifier: Modifier = Modifier.size(17.dp)) {
    Canvas(modifier) {
        val s = size.minDimension / 24f
        val stroke = Stroke(2.0f * s, cap = StrokeCap.Round, join = StrokeJoin.Round)
        drawRoundRect(tint, Offset(6f * s, 2.5f * s), Size(12f * s, 19f * s), CornerRadius(2.6f * s, 2.6f * s), style = stroke)
        drawLine(tint, Offset(10.5f * s, 18f * s), Offset(13.5f * s, 18f * s), 2.0f * s, StrokeCap.Round)
    }
}

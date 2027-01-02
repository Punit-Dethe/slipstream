package dev.cloudwind.app.ui

import android.content.Context
import android.graphics.BitmapFactory
import android.provider.Settings
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.drawscope.withTransform
import androidx.compose.ui.graphics.lerp
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import dev.cloudwind.app.R
import kotlin.math.PI
import kotlin.math.hypot
import kotlin.math.pow
import kotlin.math.sin

// Perch, the star of the logo, as on the computer (crates/cloudwind-desktop/src/pixels.rs).

private const val SIDE = 12
private val Ink = Color(0xFF16141A)

/** [turn] says when it lights up, from 0 for the heart to 1. */
private class StarPixel(val x: Int, val y: Int, val color: Color, val turn: Float)

/** The same small number for the same pixel every time. */
private fun chance(at: Int): Float {
    var n = at * -0x61c8864f xor 6 * -0x7a143595
    n = (n xor (n ushr 15)) * 0x2c1b3c6d
    n = (n xor (n ushr 12)) * 0x297a2d39
    return ((n xor (n ushr 15)).toUInt() % 65_536u).toFloat() / 65_536f
}

private fun starPixels(context: Context): List<StarPixel> {
    val logo = BitmapFactory.decodeResource(context.resources, R.drawable.perch, BitmapFactory.Options().apply { inScaled = false })
    val order = (0 until SIDE * SIDE).filter { logo.getPixel(it % SIDE, it / SIDE) ushr 24 > 0 }
        .sortedBy { hypot(it % SIDE - 5f, it / SIDE - 5.5f) + 2.2f * chance(it) }
    return order.mapIndexed { rank, at ->
        val (x, y) = at % SIDE to at / SIDE
        // The logo looks to one side. Here the face is drawn on top, so its eyes are filled in.
        val from = if (y != 5) x else when (x) { 4, 5 -> 3; 7, 8 -> 6; else -> x }
        val color = Color(logo.getPixel(from, y))
        StarPixel(x, y, lerp(Color.White, color.copy(alpha = 1f), color.alpha), rank / (order.size - 1f))
    }
}

/** A part of the face: x, y, width and height in pixels of the star. */
private class Part(val x: Float, val y: Float, val w: Float, val h: Float, val color: Color = Ink)

private val Open = listOf(Part(4f, 4.5f, 1f, 1.5f), Part(7f, 4.5f, 1f, 1.5f), Part(4.5f, 4.5f, .5f, .5f, Color.White), Part(7.5f, 4.5f, .5f, .5f, Color.White))
private val Shut = listOf(Part(3.75f, 5.5f, 1.5f, .5f), Part(6.75f, 5.5f, 1.5f, .5f))
private val Happy = listOf(
    Part(3.5f, 5.5f, .5f, .5f), Part(4f, 5f, 1f, .5f), Part(5f, 5.5f, .5f, .5f),
    Part(6.5f, 5.5f, .5f, .5f), Part(7f, 5f, 1f, .5f), Part(8f, 5.5f, .5f, .5f),
)
private val Curve = listOf(Part(5f, 6.5f, .5f, .5f), Part(5.5f, 7f, 1f, .5f), Part(6.5f, 6.5f, .5f, .5f))
private val Laugh = listOf(Part(5f, 6.5f, 2f, .5f), Part(5.5f, 7f, 1f, .5f))

private const val FILL = 1.35f
private const val POP = 0.24f
private const val AWAKE = 0.1f + FILL + POP
private const val CROUCH = 0.13f
private const val FLIGHT = 0.34f
private const val LANDING = 0.22f
private const val BLINK = 0.13f

private fun smooth(t: Float): Float = t.coerceIn(0f, 1f).let { it * it * (3 - 2 * it) }

/** Goes a little too far and comes back. */
private fun springy(t: Float): Float = (t.coerceIn(0f, 1f) - 1).let { 1 + 2.9f * it * it * it + 1.9f * it * it }

/** Crouch, jump and land: how high it is (0 to 1), and how much taller than usual. */
private fun hop(t: Float): Pair<Float, Float> {
    val p = (t - CROUCH) / FLIGHT
    return when {
        t < 0 || t >= CROUCH + FLIGHT + LANDING -> 0f to 0f
        p < 0 -> 0f to -0.16f * smooth(t / CROUCH)
        p < 0.25f -> 4 * p * (1 - p) to -0.16f + 0.28f * smooth(p * 4)
        p < 1 -> 4 * p * (1 - p) to 0.12f * (1 - smooth((p - 0.25f) / 0.75f))
        else -> 0f to -0.17f * sin(PI.toFloat() * ((t - CROUCH - FLIGHT) / LANDING).pow(0.7f))
    }
}

/** Whether the user has turned animations off in the settings of the phone. */
@Composable
internal fun animationsOff(): Boolean {
    val resolver = LocalContext.current.contentResolver
    return remember { Settings.Global.getFloat(resolver, Settings.Global.ANIMATOR_DURATION_SCALE, 1f) == 0f }
}

/**
 * Perch lights up pixel by pixel, hops for joy and then smiles. With [progress] it goes pale and its pixels light up again
 * one after another as far as that is. [still] shows every end at once.
 */
@Composable
fun Perch(size: Dp, modifier: Modifier = Modifier, progress: Float? = null, still: Boolean = animationsOff()) {
    val context = LocalContext.current
    val star = remember { starPixels(context) }
    var now by remember { mutableFloatStateOf(0f) }
    if (!still) LaunchedEffect(Unit) {
        val began = withFrameNanos { it }
        while (true) withFrameNanos { now = (it - began) / 1e9f }
    }
    // The last progress stays for the way back to a whole star.
    var reached by remember { mutableFloatStateOf(1f) }
    if (progress != null) reached = progress
    val pale by animateFloatAsState(if (progress == null) 0f else 1f, tween(if (still) 0 else 450), label = "pale")
    val lit by animateFloatAsState(reached, tween(if (still) 0 else 300), label = "lit")
    val dark = CwTheme.colors.isDark
    Box(
        modifier
            // The logo needs a white ground; on a dark page it has its tile.
            .then(if (dark) Modifier.background(Color.White, RoundedCornerShape(size * 0.27f)).padding(size * 0.14f) else Modifier)
            .size(if (dark) size * 0.9f else size),
        contentAlignment = Alignment.Center,
    ) {
        Canvas(Modifier.size(if (dark) size * 0.9f else size)) { drawPerch(star, if (still) Float.MAX_VALUE else now, pale, lit) }
    }
}

private fun DrawScope.drawPerch(star: List<StarPixel>, now: Float, pale: Float, lit: Float) {
    val pitch = size.width / SIDE
    val moving = now != Float.MAX_VALUE
    val (up, taller) = if (moving) hop(now - AWAKE) else 0f to 0f
    val float = if (moving) 0.018f * sin((now - AWAKE).coerceAtLeast(0f) * 1.75f) else 0f
    withTransform({
        translate(top = -(up * 0.14f + float) * size.height)
        scale(1 - 0.7f * taller, 1 + taller, Offset(size.width / 2, size.height * 0.94f))
    }) {
        for (pixel in star) {
            val pop = if (moving) springy((now - 0.1f - FILL * pixel.turn.pow(0.6f)) / POP) else 1f
            if (pop <= 0) continue
            // One pixel after the other, and the last one with the last percent.
            val light = ((lit * star.size) - pixel.turn * (star.size - 1)).coerceIn(0f, 1f)
            // A hair wider than a pixel, or lines show between them.
            val side = pitch * pop * 1.02f
            drawRect(
                color = lerp(pixel.color, Color.White, 0.8f * pale * (1 - light)),
                topLeft = Offset((pixel.x + 0.5f) * pitch - side / 2, (pixel.y + 0.5f) * pitch - side / 2),
                size = Size(side, side),
            )
        }
        if (now < AWAKE) return@withTransform
        val joy = moving && now < AWAKE + 2.2f
        val blinks = moving && (now - AWAKE < BLINK || now % 4.2f < BLINK && !joy)
        val eyes = if (blinks) Shut else if (joy) Happy else Open
        for (part in eyes + if (joy) Laugh else Curve) {
            drawRect(part.color, Offset(part.x * pitch, part.y * pitch), Size(part.w * pitch, part.h * pitch))
        }
    }
}

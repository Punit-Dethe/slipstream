package dev.cloudwind.app.ui

import android.content.Context
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.provider.Settings as AndroidSettings
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.CubicBezierEasing
import androidx.compose.animation.core.tween
import androidx.compose.foundation.Image
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.graphics.BlendMode
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.Paint
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.drawscope.drawIntoCanvas
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import dev.cloudwind.app.R
import kotlin.math.pow
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.withTimeoutOrNull

private const val SPLASH_WAIT_LOAD_MS = 1500L
private const val SPLASH_SETTLE_MS = 80L
private const val SPLASH_EXIT_MS = 500
private val SplashExitEasing = CubicBezierEasing(0.42f, 0f, 0.58f, 1f)

/**
 * Pure parameters for the upward-streaming light dissolve at normalized progress [p] in [0, 1].
 * Keeps the bitmap's bottom edge strictly below [clearY] for all p > 0 so no hard edge appears.
 */
internal data class SplashDissolveFrame(
    val shiftFraction: Float,
    val opaqueY: Float,
    val clearY: Float,
    val topAlpha: Float,
)

internal fun splashDissolveFrame(progress: Float): SplashDissolveFrame {
    val p = progress.coerceIn(0f, 1f)
    val shiftFraction = -0.36f * p
    val opaqueY = (1f - 2.25f * p).coerceAtLeast(0f)
    val clearY = (1f - 0.46f * p).coerceIn(0f, 1f)
    val topAlpha = (1f - p.pow(1.65f)).coerceIn(0f, 1f)
    return SplashDissolveFrame(shiftFraction, opaqueY, clearY, topAlpha)
}

/** Builds smoothstep-sampled vertical alpha stops so the dissolving edge reads as soft light. */
private fun dissolveColorStops(frame: SplashDissolveFrame): Array<Pair<Float, Color>> {
    val top = frame.topAlpha
    val a = frame.opaqueY
    val b = frame.clearY
    if (top <= 0.001f || b <= 0.001f) {
        return arrayOf(0f to Color.Transparent, 1f to Color.Transparent)
    }
    if (a >= 0.999f && top >= 0.999f) {
        return arrayOf(0f to Color.Black, 1f to Color.Black)
    }
    val steps = 8
    val stops = ArrayList<Pair<Float, Color>>(steps + 3)
    if (a > 0f) stops.add(0f to Color.Black.copy(alpha = top))
    for (i in 0..steps) {
        val t = i.toFloat() / steps
        val y = (a + (b - a) * t).coerceIn(0f, 1f)
        // Smoothstep falloff: zero slope at both ends prevents Mach-band creases.
        val s = 1f - t * t * (3f - 2f * t)
        stops.add(y to Color.Black.copy(alpha = (top * s).coerceIn(0f, 1f)))
    }
    if (b < 1f) stops.add(1f to Color.Transparent)
    return stops.toTypedArray()
}

private fun decodeSplashGradient(context: Context): Bitmap? {
    val opts = BitmapFactory.Options().apply {
        inScaled = false
        inPreferredConfig = Bitmap.Config.ARGB_8888
    }
    return BitmapFactory.decodeResource(context.resources, R.drawable.splash_gradient, opts)
}

private fun animationsDisabled(context: Context): Boolean = runCatching {
    AndroidSettings.Global.getFloat(
        context.contentResolver,
        AndroidSettings.Global.ANIMATOR_DURATION_SCALE,
        1f,
    ) == 0f
}.getOrDefault(false)

/**
 * Renders the full-screen gradient at exit [progressProvider] in [0, 1] strictly in the draw/layer
 * phase so the animation runs on the GPU without per-frame recomposition or bitmap allocation.
 */
@Composable
fun BrandSplashLayer(
    gradient: ImageBitmap,
    progressProvider: () -> Float,
    modifier: Modifier = Modifier,
) {
    val layerPaint = remember { Paint() }
    Box(
        modifier = modifier
            .fillMaxSize()
            .clipToBounds()
            .drawWithContent {
                val p = progressProvider().coerceIn(0f, 1f)
                if (p >= 1f) return@drawWithContent
                if (p <= 0f) {
                    drawContent()
                    return@drawWithContent
                }
                val frame = splashDissolveFrame(p)
                drawIntoCanvas { canvas ->
                    canvas.saveLayer(Rect(Offset.Zero, size), layerPaint)
                    drawContent()
                    drawRect(
                        brush = Brush.verticalGradient(*dissolveColorStops(frame)),
                        blendMode = BlendMode.DstIn,
                    )
                    canvas.restore()
                }
            },
    ) {
        Image(
            bitmap = gradient,
            contentDescription = null,
            contentScale = ContentScale.Crop,
            modifier = Modifier
                .fillMaxSize()
                .graphicsLayer {
                    val p = progressProvider().coerceIn(0f, 1f)
                    translationY = splashDissolveFrame(p).shiftFraction * size.height
                },
        )
    }
}

/**
 * Cold-start splash overlay rendered above the home screen from frame 1.
 * Decodes directly from resources and recycles the bitmap as soon as it leaves composition.
 */
@Composable
fun BrandSplashOverlay(
    loaded: Boolean,
    onFinished: () -> Unit,
) {
    val context = LocalContext.current
    val bitmap = remember { decodeSplashGradient(context) }
    val image = remember(bitmap) { bitmap?.asImageBitmap() }

    DisposableEffect(Unit) {
        onDispose { bitmap?.recycle() }
    }

    if (image == null) {
        LaunchedEffect(Unit) { onFinished() }
        return
    }

    val reduced = remember { animationsDisabled(context) }
    val progress = remember { Animatable(0f) }
    var exiting by remember { mutableStateOf(false) }

    LaunchedEffect(Unit) {
        // Wait only until the home screen is loaded and has rendered its first frame underneath.
        withTimeoutOrNull(SPLASH_WAIT_LOAD_MS) {
            snapshotFlow { loaded }.first { it }
        }
        withFrameNanos { }

        if (reduced) {
            onFinished()
            return@LaunchedEffect
        }

        delay(SPLASH_SETTLE_MS)
        exiting = true
        progress.animateTo(
            targetValue = 1f,
            animationSpec = tween(durationMillis = SPLASH_EXIT_MS, easing = SplashExitEasing),
        )
        onFinished()
    }

    val blockTouches = if (exiting) {
        Modifier
    } else {
        Modifier.pointerInput(Unit) {
            awaitPointerEventScope {
                while (true) {
                    val event = awaitPointerEvent()
                    event.changes.forEach { it.consume() }
                }
            }
        }
    }

    BrandSplashLayer(
        gradient = image,
        progressProvider = { progress.value },
        modifier = blockTouches,
    )
}

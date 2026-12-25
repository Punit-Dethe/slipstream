package dev.cloudwind.app.ui

import android.content.Context
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.provider.Settings as AndroidSettings
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.CubicBezierEasing
import androidx.compose.animation.core.FastOutSlowInEasing
import androidx.compose.animation.core.tween
import androidx.compose.foundation.Image
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.BlendMode
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.Paint
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.drawscope.drawIntoCanvas
import androidx.compose.ui.graphics.drawscope.withTransform
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import dev.cloudwind.app.R
import kotlin.math.pow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull

private const val SPLASH_WAIT_LOAD_MS = 1500L
private const val SPLASH_ENTER_MS = 110
private const val SPLASH_EXIT_MS = 520
private const val SPLASH_REDUCED_EXIT_MS = 200
private const val SPLASH_PLATE_ASPECT = 580f / 310f
private val SplashExitEasing = CubicBezierEasing(0.32f, 0f, 0.24f, 1f)

/**
 * Pure parameters for the centred soft-plate dissolve at normalized progress [p] in [0, 1].
 * Gently expands the plate while widening its soft edge inward and fading the backdrop underneath.
 */
internal data class SplashPlateFrame(
    val scale: Float,
    val plateAlpha: Float,
    val backdropAlpha: Float,
    val maskInnerRadius: Float,
    val maskOuterRadius: Float,
)

private fun smootherStep(t: Float): Float {
    val x = t.coerceIn(0f, 1f)
    return x * x * x * (x * (x * 6f - 15f) + 10f)
}

internal fun splashPlateFrame(progress: Float): SplashPlateFrame {
    val p = progress.coerceIn(0f, 1f)
    val scale = 1f + 0.28f * p
    val plateAlpha = (1f - p).pow(1.55f).coerceIn(0f, 1f)
    val backdropAlpha = (1f - smootherStep(p / 0.78f)).coerceIn(0f, 1f)
    val maskInner = (0.85f * (1f - p)).coerceIn(0f, 1f)
    val maskOuter = (1f - 0.14f * p).coerceIn(maskInner + 0.05f, 1f)
    return SplashPlateFrame(
        scale = scale,
        plateAlpha = plateAlpha,
        backdropAlpha = backdropAlpha,
        maskInnerRadius = maskInner,
        maskOuterRadius = maskOuter,
    )
}

/** Quintic smootherstep radial mask stops so the widening soft edge never shows a crease. */
private fun plateDissolveMaskStops(frame: SplashPlateFrame): Array<Pair<Float, Color>> {
    val inner = frame.maskInnerRadius
    val outer = frame.maskOuterRadius
    val steps = 8
    val stops = ArrayList<Pair<Float, Color>>(steps + 3)
    if (inner > 0f) stops.add(0f to Color.Black)
    for (i in 0..steps) {
        val t = i.toFloat() / steps
        val r = (inner + (outer - inner) * t).coerceIn(0f, 1f)
        val alpha = (1f - smootherStep(t)).coerceIn(0f, 1f)
        stops.add(r to Color.Black.copy(alpha = alpha))
    }
    if (outer < 1f) stops.add(1f to Color.Transparent)
    return stops.toTypedArray()
}

private fun decodeSplashPlate(context: Context): Bitmap? {
    val opts = BitmapFactory.Options().apply {
        inScaled = false
        inPreferredConfig = Bitmap.Config.ARGB_8888
    }
    return BitmapFactory.decodeResource(context.resources, R.drawable.splash_plate, opts)
}

private fun animationsDisabled(context: Context): Boolean = runCatching {
    AndroidSettings.Global.getFloat(
        context.contentResolver,
        AndroidSettings.Global.ANIMATOR_DURATION_SCALE,
        1f,
    ) == 0f
}.getOrDefault(false)

/**
 * Renders the centred soft-edged Slipstream plate on the home screen's own plain background colour
 * strictly in the draw/layer phase so the exit runs on the GPU with zero per-frame allocation.
 */
@Composable
fun BrandSplashLayer(
    plate: ImageBitmap,
    progressProvider: () -> Float,
    modifier: Modifier = Modifier,
    plateOpacityProvider: () -> Float = { 1f },
) {
    val bgColor = CwTheme.colors.bgApp
    val layerPaint = remember { Paint() }
    Box(
        modifier = modifier
            .fillMaxSize()
            .drawBehind {
                val alpha = splashPlateFrame(progressProvider()).backdropAlpha
                if (alpha > 0.001f) drawRect(bgColor.copy(alpha = alpha))
            },
        contentAlignment = Alignment.Center,
    ) {
        Image(
            bitmap = plate,
            contentDescription = null,
            contentScale = ContentScale.Fit,
            modifier = Modifier
                .padding(horizontal = 24.dp)
                .widthIn(max = 290.dp)
                .aspectRatio(SPLASH_PLATE_ASPECT)
                .graphicsLayer {
                    val frame = splashPlateFrame(progressProvider())
                    scaleX = frame.scale
                    scaleY = frame.scale
                    alpha = (frame.plateAlpha * plateOpacityProvider()).coerceIn(0f, 1f)
                }
                .drawWithContent {
                    val p = progressProvider().coerceIn(0f, 1f)
                    if (p >= 1f) return@drawWithContent
                    if (p <= 0f) {
                        drawContent()
                        return@drawWithContent
                    }
                    val frame = splashPlateFrame(p)
                    val cx = size.width * 0.5f
                    val cy = size.height * 0.5f
                    val aspect = (size.width / size.height.coerceAtLeast(1f)).coerceAtLeast(0.1f)
                    val radius = cy * 1.05f
                    val stops = plateDissolveMaskStops(frame)
                    drawIntoCanvas { canvas ->
                        canvas.saveLayer(Rect(Offset.Zero, size), layerPaint)
                        drawContent()
                        withTransform({
                            scale(scaleX = aspect, scaleY = 1f, pivot = Offset(cx, cy))
                        }) {
                            drawRect(
                                brush = Brush.radialGradient(
                                    colorStops = stops,
                                    center = Offset(cx, cy),
                                    radius = radius,
                                ),
                                topLeft = Offset(cx - cy, 0f),
                                size = Size(size.height, size.height),
                                blendMode = BlendMode.DstIn,
                            )
                        }
                        canvas.restore()
                    }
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
    val bitmap = remember { decodeSplashPlate(context) }
    val image = remember(bitmap) { bitmap?.asImageBitmap() }

    DisposableEffect(Unit) {
        onDispose { bitmap?.recycle() }
    }

    if (image == null) {
        LaunchedEffect(Unit) { onFinished() }
        return
    }

    val reduced = remember { animationsDisabled(context) }
    val enterAlpha = remember { Animatable(if (reduced) 1f else 0f) }
    val progress = remember { Animatable(0f) }
    val reducedAlpha = remember { Animatable(1f) }
    var exiting by remember { mutableStateOf(false) }

    LaunchedEffect(Unit) {
        // Fade the plate softly onto the matching black launch background while home loads underneath.
        val enterJob = if (!reduced) {
            launch {
                enterAlpha.animateTo(
                    targetValue = 1f,
                    animationSpec = tween(durationMillis = SPLASH_ENTER_MS, easing = FastOutSlowInEasing),
                )
            }
        } else {
            null
        }

        // Wait only until the home screen is loaded and has rendered its first frame underneath.
        withTimeoutOrNull(SPLASH_WAIT_LOAD_MS) {
            snapshotFlow { loaded }.first { it }
        }
        withFrameNanos { }

        if (reduced) {
            exiting = true
            reducedAlpha.animateTo(
                targetValue = 0f,
                animationSpec = tween(durationMillis = SPLASH_REDUCED_EXIT_MS, easing = FastOutSlowInEasing),
            )
            onFinished()
            return@LaunchedEffect
        }

        enterJob?.join()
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
        plate = image,
        progressProvider = { progress.value },
        plateOpacityProvider = { if (reduced) reducedAlpha.value else enterAlpha.value },
        modifier = blockTouches.graphicsLayer {
            if (reduced) alpha = reducedAlpha.value
        },
    )
}

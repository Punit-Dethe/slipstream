package dev.cloudwind.app.ui

import android.content.Context
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.os.SystemClock
import android.provider.Settings as AndroidSettings
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.FastOutSlowInEasing
import androidx.compose.animation.core.tween
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.size
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.remember
import androidx.compose.runtime.snapshotFlow
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.unit.dp
import dev.cloudwind.app.R
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull

private const val SPLASH_WAIT_LOAD_MS = 1500L
private const val SPLASH_MIN_SHOW_MS = 500L
private const val SPLASH_GLOW_FADE_IN_MS = 180
private const val WORDMARK_ASPECT = 477.7f / 93.8f
private const val WORDMARK_WIDTH_FRAC = 0.56f
private const val WORDMARK_OPTICAL_Y = 0.415f
private const val GLOW_HEIGHT_FRAC = 0.47f

private fun decodeSplashGlow(context: Context): Bitmap? {
    val opts = BitmapFactory.Options().apply {
        inScaled = false
        inPreferredConfig = Bitmap.Config.ARGB_8888
    }
    return BitmapFactory.decodeResource(context.resources, R.drawable.splash_glow, opts)
}

private fun animationsDisabled(context: Context): Boolean = runCatching {
    AndroidSettings.Global.getFloat(
        context.contentResolver,
        AndroidSettings.Global.ANIMATOR_DURATION_SCALE,
        1f,
    ) == 0f
}.getOrDefault(false)

/**
 * Still "Rising glow" cold-start splash: always pure black with the crisp white wordmark and
 * bottom-edge glow spanning full width behind system bars. Adapts to every screen shape and
 * orientation without stretching the name or letting the glow touch it.
 */
@Composable
fun BrandSplashLayer(
    glow: ImageBitmap,
    glowAlphaProvider: () -> Float = { 1f },
    modifier: Modifier = Modifier,
) {
    BoxWithConstraints(
        modifier = modifier
            .fillMaxSize()
            .background(Color.Black),
    ) {
        val wordWidth = (minOf(maxWidth, maxHeight) * WORDMARK_WIDTH_FRAC).coerceAtMost(240.dp)
        val wordHeight = wordWidth / WORDMARK_ASPECT
        val wordTop = maxHeight * WORDMARK_OPTICAL_Y - wordHeight * 0.42f

        Image(
            bitmap = glow,
            contentDescription = null,
            contentScale = ContentScale.FillBounds,
            modifier = Modifier
                .align(Alignment.BottomCenter)
                .fillMaxWidth()
                .height(maxHeight * GLOW_HEIGHT_FRAC)
                .graphicsLayer { alpha = glowAlphaProvider().coerceIn(0f, 1f) },
        )

        Image(
            painter = painterResource(R.drawable.splash_wordmark),
            contentDescription = null,
            contentScale = ContentScale.Fit,
            modifier = Modifier
                .align(Alignment.TopCenter)
                .offset(y = wordTop)
                .size(width = wordWidth, height = wordHeight),
        )
    }
}

/**
 * Cold-start splash overlay rendered above the home screen from frame 1.
 * Leaves directly (no movement or fade-out) once home is loaded and drawn, after at least 500 ms
 * so it never flickers. Recycles its glow bitmap as soon as it leaves composition.
 */
@Composable
fun BrandSplashOverlay(
    loaded: Boolean,
    onFinished: () -> Unit,
) {
    val context = LocalContext.current
    val bitmap = remember { decodeSplashGlow(context) }
    val image = remember(bitmap) { bitmap?.asImageBitmap() }

    DisposableEffect(Unit) {
        onDispose { bitmap?.recycle() }
    }

    if (image == null) {
        LaunchedEffect(Unit) { onFinished() }
        return
    }

    val reduced = remember { animationsDisabled(context) }
    val glowAlpha = remember { Animatable(if (reduced) 1f else 0f) }

    LaunchedEffect(Unit) {
        withFrameNanos { }
        val firstFrameMs = SystemClock.elapsedRealtime()
        if (!reduced) {
            launch {
                glowAlpha.animateTo(
                    targetValue = 1f,
                    animationSpec = tween(durationMillis = SPLASH_GLOW_FADE_IN_MS, easing = FastOutSlowInEasing),
                )
            }
        }
        withTimeoutOrNull(SPLASH_WAIT_LOAD_MS) {
            snapshotFlow { loaded }.first { it }
        }
        withFrameNanos { }
        val remaining = SPLASH_MIN_SHOW_MS - (SystemClock.elapsedRealtime() - firstFrameMs)
        if (remaining > 0L) delay(remaining)
        onFinished()
    }

    BrandSplashLayer(
        glow = image,
        glowAlphaProvider = { glowAlpha.value },
        modifier = Modifier.pointerInput(Unit) {
            awaitPointerEventScope {
                while (true) {
                    val event = awaitPointerEvent()
                    event.changes.forEach { it.consume() }
                }
            }
        },
    )
}

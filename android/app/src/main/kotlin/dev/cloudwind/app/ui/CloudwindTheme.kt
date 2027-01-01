package dev.cloudwind.app.ui

import android.content.res.Configuration
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.remember
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.unit.sp

/**
 * The colours of the app: a white page, quiet grey cards and neutral ink. What people keep in it brings the colour.
 * No purple anywhere.
 */
@Immutable
data class CwColors(
    val isDark: Boolean,
    val bgApp: Color,
    val bgAppFrosted: Color,
    val bgCard: Color,
    val bgElevated: Color,
    val pillBg: Color,
    val cardBorder: Color,
    val fillSecondary: Color,
    val hairline: Color,
    val ink1: Color,
    val ink2: Color,
    val ink3: Color,
    /** Buttons, switches and marks: ink, not a colour. */
    val accent: Color,
    val accentTint: Color,
    val onAccent: Color,
    val green: Color,
    /** The dot of the connection while it is being made. */
    val connecting: Color,
    val greenSolid: Color,
    val greenTint: Color,
    val amber: Color,
    val amberSolid: Color,
    val amberTint: Color,
    val red: Color,
    val redSolid: Color,
    val redTint: Color,
    val ringPc: Color,
    val ringCloud: Color,
    val ringWait: Color,
    val trackBar: Color,
    val tabbarBg: Color,
    val tabbarBorder: Color,
    val tabbarThumb: Color,
    val segBg: Color,
    val segThumb: Color,
    val switchOff: Color,
    val switchOn: Color,
    val sliderTrack: Color,
    val sheetBg: Color,
    val sheetSurface: Color,
    val menuBg: Color,
    val toastBg: Color,
    val toastInk: Color,
    val slateTile: Color,
)

val LightCwColors = CwColors(
    isDark = false,
    bgApp = Color(0xFFFFFFFF),
    bgAppFrosted = Color(0xD9FFFFFF),
    bgCard = Color(0xFFF3F3F5),
    bgElevated = Color(0xFFE9E9EC),
    pillBg = Color(0xFFF0F0F2),
    cardBorder = Color(0x0A000000),
    fillSecondary = Color(0xFFE9E9EC),
    hairline = Color(0x17000000),
    ink1 = Color(0xFF111113),
    ink2 = Color(0xFF66666D),
    ink3 = Color(0xFFABABB2),
    accent = Color(0xFF111113),
    accentTint = Color(0x12111113),
    onAccent = Color(0xFFFFFFFF),
    green = Color(0xFF248A3D),
    connecting = Color(0xFF007AFF),
    greenSolid = Color(0xFF34C759),
    greenTint = Color(0x1F34C759),
    amber = Color(0xFFB25000),
    amberSolid = Color(0xFFFF9500),
    amberTint = Color(0x1FFF9500),
    red = Color(0xFFFF3B30),
    redSolid = Color(0xFFFF3B30),
    redTint = Color(0x16FF3B30),
    ringPc = Color(0xFF34C759),
    ringCloud = Color(0xFF111113),
    ringWait = Color(0xFFFF9500),
    trackBar = Color(0x24787880),
    tabbarBg = Color(0xEBFFFFFF),
    tabbarBorder = Color(0x1A3C3C43),
    tabbarThumb = Color(0x0D000000),
    segBg = Color(0x1E787880),
    segThumb = Color(0xFFFFFFFF),
    switchOff = Color(0x29787880),
    switchOn = Color(0xFF34C759),
    sliderTrack = Color(0x24787880),
    sheetBg = Color(0xFFFFFFFF),
    sheetSurface = Color(0xFFF3F3F5),
    menuBg = Color(0xFFFFFFFF),
    toastBg = Color(0xF01C1C1E),
    toastInk = Color(0xFFFFFFFF),
    slateTile = Color(0xFF8E8E93),
)

val DarkCwColors = CwColors(
    isDark = true,
    bgApp = Color(0xFF000000),
    bgAppFrosted = Color(0xD9000000),
    bgCard = Color(0xFF1A1A1C),
    bgElevated = Color(0xFF2A2A2D),
    pillBg = Color(0xFF1A1A1C),
    cardBorder = Color(0x14FFFFFF),
    fillSecondary = Color(0xFF2A2A2D),
    hairline = Color(0xFF262629),
    ink1 = Color(0xFFFFFFFF),
    ink2 = Color(0x99EBEBF5),
    ink3 = Color(0x47EBEBF5),
    accent = Color(0xFFFFFFFF),
    accentTint = Color(0x21FFFFFF),
    onAccent = Color(0xFF111113),
    green = Color(0xFF30D158),
    connecting = Color(0xFF0A84FF),
    greenSolid = Color(0xFF30D158),
    greenTint = Color(0x2630D158),
    amber = Color(0xFFFF9F0A),
    amberSolid = Color(0xFFFF9F0A),
    amberTint = Color(0x29FF9F0A),
    red = Color(0xFFFF453A),
    redSolid = Color(0xFFFF453A),
    redTint = Color(0x21FF453A),
    ringPc = Color(0xFF30D158),
    ringCloud = Color(0xFFFFFFFF),
    ringWait = Color(0xFFFF9F0A),
    trackBar = Color(0x42787880),
    tabbarBg = Color(0xE01E1E20),
    tabbarBorder = Color(0x52545458),
    tabbarThumb = Color(0x1AFFFFFF),
    segBg = Color(0x38787880),
    segThumb = Color(0xFF3A3A3C),
    switchOff = Color(0x52787880),
    switchOn = Color(0xFF30D158),
    sliderTrack = Color(0x3D787880),
    sheetBg = Color(0xFF141416),
    sheetSurface = Color(0xFF1C1C1F),
    menuBg = Color(0xF5202023),
    toastBg = Color(0xF5222225),
    toastInk = Color(0xFFFFFFFF),
    slateTile = Color(0xFF636366),
)

/** The body text of Material is set wider than the text of the app needs. */
private val AppTypography = Typography().let { it.copy(bodyLarge = it.bodyLarge.copy(letterSpacing = 0.sp)) }

val LocalCwColors = staticCompositionLocalOf { LightCwColors }

object CwTheme {
    val colors: CwColors
        @Composable get() = LocalCwColors.current
}

@Composable
fun CloudwindDesignTheme(
    dark: Boolean = isSystemInDarkTheme(),
    content: @Composable () -> Unit,
) {
    val c = if (dark) DarkCwColors else LightCwColors
    val m3Scheme = if (dark) {
        darkColorScheme(
            primary = c.accent,
            onPrimary = c.onAccent,
            secondaryContainer = c.bgElevated,
            onSecondaryContainer = c.ink1,
            surfaceTint = c.bgCard,
            surfaceContainerLow = c.sheetBg,
            surfaceContainer = c.menuBg,
            surfaceContainerHigh = c.sheetBg,
            surfaceContainerHighest = c.bgElevated,
            background = c.bgApp,
            onBackground = c.ink1,
            surface = c.bgApp,
            onSurface = c.ink1,
            surfaceVariant = c.bgElevated,
            onSurfaceVariant = c.ink2,
            error = c.red,
            onError = Color.White,
            outline = c.hairline,
        )
    } else {
        lightColorScheme(
            primary = c.accent,
            onPrimary = c.onAccent,
            secondaryContainer = c.bgElevated,
            onSecondaryContainer = c.ink1,
            surfaceTint = c.bgCard,
            surfaceContainerLow = c.sheetBg,
            surfaceContainer = c.menuBg,
            surfaceContainerHigh = c.sheetBg,
            surfaceContainerHighest = c.bgElevated,
            background = c.bgApp,
            onBackground = c.ink1,
            surface = c.bgApp,
            onSurface = c.ink1,
            surfaceVariant = c.bgElevated,
            onSurfaceVariant = c.ink2,
            error = c.red,
            onError = Color.White,
            outline = c.hairline,
        )
    }
    // Sheets and menus of Material ask the phone, not the app, whether it is dark.
    val phone = LocalConfiguration.current
    val configuration = remember(phone, dark) {
        Configuration(phone).apply {
            uiMode = uiMode and Configuration.UI_MODE_NIGHT_MASK.inv() or
                if (dark) Configuration.UI_MODE_NIGHT_YES else Configuration.UI_MODE_NIGHT_NO
        }
    }
    CompositionLocalProvider(LocalCwColors provides c, LocalConfiguration provides configuration) {
        MaterialTheme(colorScheme = m3Scheme, typography = AppTypography, content = content)
    }
}

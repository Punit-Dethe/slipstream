package dev.cloudwind.app.ui

import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.core.Spring
import androidx.compose.animation.core.animateDpAsState
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.spring
import androidx.compose.foundation.background
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsPressedAsState
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.composed
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.scale
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

/** Shared Apple-inspired spring specs for fluid, non-stiff motion throughout the app. */
object CwMotion {
    val SpringFloat = spring<Float>(dampingRatio = 0.80f, stiffness = 360f)
    val SpringPopDp = spring<Dp>(dampingRatio = 0.74f, stiffness = 420f)
    val SpringSwitchDp = spring<Dp>(dampingRatio = 0.72f, stiffness = 480f)
    val SpringRing = spring<Float>(dampingRatio = 0.84f, stiffness = 170f)
    val SpringColor = spring<Color>(dampingRatio = Spring.DampingRatioNoBouncy, stiffness = 360f)
}

/** Tactile spring press scale (subtle Apple bounce without heavy ripple). */
@OptIn(ExperimentalFoundationApi::class)
fun Modifier.springClickable(
    enabled: Boolean = true,
    pressedScale: Float = 0.965f,
    onLongClick: (() -> Unit)? = null,
    onLongClickLabel: String? = null,
    onClick: () -> Unit,
): Modifier = composed {
    val interaction = remember { MutableInteractionSource() }
    val pressed by interaction.collectIsPressedAsState()
    val scale by animateFloatAsState(
        targetValue = if (pressed && enabled) pressedScale else 1f,
        animationSpec = spring(dampingRatio = 0.70f, stiffness = 520f),
        label = "pressScale",
    )
    this
        .scale(scale)
        .combinedClickable(
            enabled = enabled,
            interactionSource = interaction,
            indication = null,
            onLongClickLabel = onLongClickLabel,
            onLongClick = onLongClick,
            onClick = onClick,
        )
}

@Composable
fun InsetCard(
    modifier: Modifier = Modifier,
    containerColor: Color = CwTheme.colors.bgCard,
    content: @Composable ColumnScope.() -> Unit,
) {
    val shape = RoundedCornerShape(16.dp)
    Column(
        modifier = modifier
            .fillMaxWidth()
            .clip(shape)
            .background(containerColor),
        content = content,
    )
}

@Composable
fun Hairline(indent: Dp = 16.dp) {
    Box(
        Modifier
            .fillMaxWidth()
            .padding(start = indent)
            .height(0.5.dp)
            .background(CwTheme.colors.hairline),
    )
}

@Composable
fun SectionLabel(text: String) {
    Text(
        text = text.uppercase(),
        fontSize = 12.5.sp,
        fontWeight = FontWeight.Normal,
        letterSpacing = 0.35.sp,
        color = CwTheme.colors.ink2,
        modifier = Modifier.padding(horizontal = 16.dp),
    )
}

@Composable
fun SectionFootnote(text: String) {
    Text(
        text = text,
        fontSize = 12.5.sp,
        lineHeight = 17.5.sp,
        color = CwTheme.colors.ink2,
        modifier = Modifier.padding(horizontal = 16.dp),
    )
}

/** Crisp Apple-style sliding segmented control with fluid spring thumb physics. */
@Composable
fun <T> SlidingSegmentedControl(
    options: List<Pair<T, String>>,
    selected: T,
    onSelect: (T) -> Unit,
    modifier: Modifier = Modifier,
) {
    val c = CwTheme.colors
    val selectedIdx = options.indexOfFirst { it.first == selected }.coerceAtLeast(0)
    val shape = RoundedCornerShape(10.dp)
    val thumbShape = RoundedCornerShape(7.5.dp)

    BoxWithConstraints(
        modifier = modifier
            .fillMaxWidth()
            .height(36.dp)
            .clip(shape)
            .background(c.segBg)
            .padding(2.5.dp),
    ) {
        val segWidth = maxWidth / options.size.coerceAtLeast(1)
        val thumbOffset by animateDpAsState(
            targetValue = segWidth * selectedIdx,
            animationSpec = CwMotion.SpringPopDp,
            label = "segThumb",
        )
        Box(
            Modifier
                .offset(x = thumbOffset)
                .width(segWidth)
                .fillMaxHeight()
                .then(if (!c.isDark) Modifier.shadow(2.dp, thumbShape, ambientColor = Color(0x1C000000), spotColor = Color(0x18000000)) else Modifier)
                .clip(thumbShape)
                .background(c.segThumb),
        )
        Row(Modifier.fillMaxSize()) {
            options.forEach { (value, label) ->
                val active = value == selected
                Box(
                    modifier = Modifier
                        .weight(1f)
                        .fillMaxHeight()
                        .clickable(
                            interactionSource = remember { MutableInteractionSource() },
                            indication = null,
                        ) { onSelect(value) },
                    contentAlignment = Alignment.Center,
                ) {
                    Text(
                        text = label,
                        fontSize = 13.sp,
                        fontWeight = if (active) FontWeight.SemiBold else FontWeight.Medium,
                        color = if (active) c.ink1 else c.ink2,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }
        }
    }
}

/** Tactile Apple-style rounded toggle switch with spring knob travel. */
@Composable
fun AppleSwitch(
    checked: Boolean,
    onCheckedChange: (Boolean) -> Unit,
    modifier: Modifier = Modifier,
) {
    val c = CwTheme.colors
    val trackColor by animateColorAsState(
        targetValue = if (checked) c.switchOn else c.switchOff,
        animationSpec = CwMotion.SpringColor,
        label = "swTrack",
    )
    val knobOffset by animateDpAsState(
        targetValue = if (checked) 22.dp else 2.dp,
        animationSpec = CwMotion.SpringSwitchDp,
        label = "swKnob",
    )
    Box(
        modifier = modifier
            .size(width = 51.dp, height = 31.dp)
            .clip(CircleShape)
            .background(trackColor)
            .clickable(
                interactionSource = remember { MutableInteractionSource() },
                indication = null,
            ) { onCheckedChange(!checked) },
    ) {
        Box(
            Modifier
                .offset(x = knobOffset, y = 2.dp)
                .size(27.dp)
                .shadow(3.dp, CircleShape, ambientColor = Color(0x28000000), spotColor = Color(0x2A000000))
                .clip(CircleShape)
                .background(Color.White),
        )
    }
}

@Composable
fun PillPrimaryButton(
    text: String,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    calm: Boolean = false,
    enabled: Boolean = true,
) {
    val c = CwTheme.colors
    val bg = when {
        !enabled -> c.accent.copy(alpha = 0.55f)
        calm -> c.fillSecondary
        else -> c.accent
    }
    val fg = (if (calm) c.ink1 else c.onAccent).let { if (enabled) it else it.copy(alpha = 0.55f) }
    Box(
        modifier = modifier
            .widthIn(min = 200.dp)
            .heightIn(min = 52.dp)
            .clip(CircleShape)
            .background(bg)
            .springClickable(enabled = enabled, onClick = onClick)
            .padding(horizontal = 30.dp, vertical = 12.dp),
        contentAlignment = Alignment.Center,
    ) {
        Text(text, fontSize = 17.sp, fontWeight = FontWeight.SemiBold, color = fg, maxLines = 1)
    }
}

@Composable
fun PillSecondaryButton(
    text: String,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
) {
    val c = CwTheme.colors
    Box(
        modifier = modifier
            .heightIn(min = 48.dp)
            .clip(CircleShape)
            .background(if (enabled) c.fillSecondary else c.fillSecondary.copy(alpha = 0.55f))
            .springClickable(enabled = enabled, onClick = onClick)
            .padding(horizontal = 22.dp, vertical = 12.dp),
        contentAlignment = Alignment.Center,
    ) {
        Text(text, fontSize = 16.sp, fontWeight = FontWeight.Medium, color = if (enabled) c.ink1 else c.ink1.copy(alpha = 0.5f), maxLines = 1)
    }
}

@Composable
fun TintedPill(
    text: String,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val c = CwTheme.colors
    Box(
        modifier = modifier
            .heightIn(min = 48.dp)
            .springClickable(onClick = onClick),
        contentAlignment = Alignment.Center,
    ) {
        Box(
            modifier = Modifier
                .heightIn(min = 34.dp)
                .clip(CircleShape)
                .background(c.accentTint)
                .padding(horizontal = 14.dp, vertical = 6.dp),
            contentAlignment = Alignment.Center,
        ) {
            Text(text, fontSize = 13.5.sp, fontWeight = FontWeight.SemiBold, color = c.accent, maxLines = 1)
        }
    }
}

@Composable
fun SheetFullButton(
    text: String,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    bg: Color = CwTheme.colors.accent,
    fg: Color = CwTheme.colors.onAccent,
    enabled: Boolean = true,
    cornerRadius: Dp = 14.dp,
) {
    val shape = RoundedCornerShape(cornerRadius)
    Box(
        modifier = modifier
            .fillMaxWidth()
            .heightIn(min = 52.dp)
            .clip(shape)
            .background(if (enabled) bg else bg.copy(alpha = 0.55f))
            .springClickable(enabled = enabled, pressedScale = 0.98f, onClick = onClick)
            .padding(horizontal = 16.dp, vertical = 12.dp),
        contentAlignment = Alignment.Center,
    ) {
        Text(text, fontSize = 16.5.sp, fontWeight = FontWeight.SemiBold, color = if (enabled) fg else fg.copy(alpha = 0.5f), maxLines = 1)
    }
}

@Composable
fun SheetDragHandle() {
    Box(
        Modifier
            .padding(top = 10.dp, bottom = 6.dp)
            .size(width = 36.dp, height = 4.5.dp)
            .clip(CircleShape)
            .background(CwTheme.colors.ink3),
    )
}

@Composable
fun IosIconTile(color: Color, icon: @Composable () -> Unit) {
    Box(
        Modifier
            .size(30.dp)
            .clip(RoundedCornerShape(7.dp))
            .background(color),
        contentAlignment = Alignment.Center,
    ) {
        icon()
    }
}

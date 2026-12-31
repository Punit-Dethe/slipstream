package dev.cloudwind.app.ui

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxScope
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.drawscope.Fill
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.cloudwind.app.CLIP_PROTECTED
import dev.cloudwind.app.CLIP_VIDEO
import dev.cloudwind.app.PendingShelfOp
import dev.cloudwind.app.clipType
import dev.cloudwind.app.isRichTextClip
import dev.cloudwind.app.secretLabel
import dev.cloudwind.core.ShelfItem
import dev.cloudwind.core.ShelfSync
import java.io.File

/** Text may grow with the setting of the phone, up to where a card can still hold it. */
@Composable
internal fun cardTextScale(): Float = LocalDensity.current.fontScale.coerceIn(1f, 1.5f)

@Composable
internal fun CardText(content: @Composable () -> Unit) {
    val density = LocalDensity.current
    if (density.fontScale <= 1.5f) content()
    else CompositionLocalProvider(LocalDensity provides Density(density.density, 1.5f), content = content)
}

internal val CardRadius = 18.dp
internal val CardHeight = 168.dp

/** Sizes of the same card: small in a grid or a row, large in Recent. */
private class CardSizes(val large: Boolean) {
    val radius = if (large) 24.dp else CardRadius
    val inset = if (large) 18.dp else 13.dp
    val glyph = if (large) 54.dp else 38.dp
    val title = TextStyle(
        fontSize = if (large) 17.5.sp else 14.5.sp, lineHeight = if (large) 22.5.sp else 18.5.sp, fontWeight = FontWeight.SemiBold, letterSpacing = (-0.1).sp,
    )
}

/**
 * One item as a card, the same everywhere: only what it is, and the name of a link or a file.
 * Where it came from and when is in its sheet.
 */
@Composable
fun ClipGridCard(
    item: ShelfItem,
    thumbPath: String?,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    mediaUri: String? = null,
    inCloud: Boolean = false,
    picture: ByteArray? = null,
    large: Boolean = false,
    /** Finds the original of a picture on this phone, for a large card. */
    original: (suspend (ShelfItem) -> File?)? = null,
) {
    val col = CwTheme.colors
    val sizes = remember(large) { CardSizes(large) }
    val kind = item.clipType
    val shape = RoundedCornerShape(sizes.radius)
    val sharp = if (large && kind == ShelfSync.KIND_IMAGE && original != null) rememberLargePicture(item, original) else null
    val shown = if (kind == CLIP_PROTECTED) null
    else sharp ?: rememberShelfThumb(path = thumbPath, mediaUri = mediaUri, data = picture)
    val favicon = kind == ShelfSync.KIND_LINK && shown != null && isLinkFavicon(item.image_kind, shown.width, shown.height)
    val covered = kind == ShelfSync.KIND_COLOR || shown != null && !favicon
    val spoken = remember(item, inCloud) { spokenCard(item, kind, inCloud) }

    CardText {
        Box(
            modifier = modifier
                .fillMaxWidth()
                .then(if (large) Modifier.fillMaxHeight() else Modifier.height(CardHeight * cardTextScale()))
                .springClickable(pressedScale = 0.975f, onClick = onClick)
                .semantics(mergeDescendants = true) {
                    contentDescription = spoken
                    role = Role.Button
                }
                .clip(shape)
                .background(col.bgCard)
                // A white picture or a white colour still ends somewhere on a white page.
                .then(if (covered) Modifier.border(0.5.dp, col.ink1.copy(alpha = 0.08f), shape) else Modifier),
        ) {
            Box(Modifier.fillMaxSize().clearAndSetSemantics { }) {
                val card = Card(item, sizes, marked = inCloud || item.favorite)
                when (kind) {
                    CLIP_PROTECTED -> card.Protected()
                    ShelfSync.KIND_COLOR -> card.Swatch()
                    ShelfSync.KIND_IMAGE, CLIP_VIDEO -> if (shown != null) card.Picture(shown, video = kind == CLIP_VIDEO) else card.File(kind)
                    ShelfSync.KIND_LINK -> card.Link(shown, favicon)
                    ShelfSync.KIND_FILE -> card.File(kind)
                    ShelfSync.KIND_CODE -> card.Code()
                    else -> card.Words()
                }
                Row(
                    modifier = Modifier.align(Alignment.TopEnd).padding(if (large) 14.dp else 9.dp),
                    horizontalArrangement = Arrangement.spacedBy(if (covered) 6.dp else 0.dp),
                ) {
                    if (inCloud) Mark(large, covered) { tint, size -> CloudIcon(tint, size) }
                    if (item.favorite) Mark(large, covered) { tint, size -> StarIcon(tint, filled = true, modifier = size) }
                }
                if (PendingShelfOp.isPendingId(item.id)) Box(
                    Modifier
                        .align(Alignment.BottomEnd)
                        .padding(if (large) 18.dp else 12.dp)
                        .size(8.dp)
                        .clip(CircleShape)
                        .background(col.amberSolid)
                        .border(0.75.dp, Color(0x40000000), CircleShape),
                )
            }
        }
    }
}

/** A small sign in the corner. On a picture it needs something dark behind it. */
@Composable
private fun Mark(large: Boolean, covered: Boolean, icon: @Composable (Color, Modifier) -> Unit) {
    val size = if (large) 32.dp else 24.dp
    Box(
        Modifier.size(size).then(if (covered) Modifier.clip(CircleShape).background(Color(0xB3141416)) else Modifier),
        contentAlignment = Alignment.Center,
    ) { icon(if (covered) Color.White else CwTheme.colors.ink1, Modifier.size(size * 0.56f)) }
}

private fun clean(value: String?): String? = value?.trim()?.takeIf { it.isNotEmpty() }

private fun spokenCard(item: ShelfItem, kind: String, inCloud: Boolean): String {
    val name = clean(item.custom_title)
    val parts = if (kind == CLIP_PROTECTED) listOf(name ?: secretLabel(item), "Protected")
    else listOfNotNull(kindLabel(kind), (name ?: clean(item.title) ?: clean(item.name) ?: clean(item.text) ?: clean(item.url))?.take(200))
    return (parts + listOfNotNull(
        "Favorite".takeIf { item.favorite },
        "In Google Drive".takeIf { inCloud },
        "Waiting to sync".takeIf { PendingShelfOp.isPendingId(item.id) },
    )).joinToString(", ")
}

private class Card(val item: ShelfItem, val sizes: CardSizes, val marked: Boolean) {
    val large = sizes.large
    val customTitle = clean(item.custom_title)

    @Composable
    fun Protected() = IconCard(customTitle ?: secretLabel(item)) { SecretLockIcon(Modifier.size(sizes.glyph)) }

    @Composable
    fun Picture(picture: ImageBitmap, video: Boolean) = Titled(customTitle, lines = 1) {
        Image(picture, contentDescription = null, contentScale = ContentScale.Crop, modifier = Modifier.fillMaxSize())
        if (video) PlayBadge(if (large) 52.dp else 38.dp, Modifier.align(Alignment.Center))
    }

    @Composable
    fun Link(picture: ImageBitmap?, favicon: Boolean) {
        val url = item.url ?: item.text.orEmpty()
        // The address as people read it. A link without a title shows it whole, so its site is not said twice.
        val address = url.substringAfter("://").removePrefix("www.").trimEnd('/').ifEmpty { "Link" }
        val title = customTitle ?: clean(item.title) ?: address
        val site = address.substringBefore('/').substringBefore('?').takeIf { title != address }
        if (picture == null || favicon) return IconCard(title, site) {
            if (picture != null) Image(
                picture, contentDescription = null, contentScale = ContentScale.Fit,
                modifier = Modifier.size(sizes.glyph).clip(RoundedCornerShape(if (large) 13.dp else 9.dp)),
            ) else WebsiteGlobeIcon(Modifier.size(sizes.glyph))
        }
        Titled(title, lines = if (large) 2 else 1, site) {
            Image(picture, contentDescription = null, contentScale = ContentScale.Crop, modifier = Modifier.fillMaxSize())
        }
    }

    @Composable
    fun File(kind: String) {
        val family = remember(item.name, item.mime) { classifyFileFamily(item.name, item.mime) }
        val name = customTitle ?: clean(item.name)?.let {
            // The end of a file name says what it is, so a long one loses its middle.
            val short = if (it.length > 34) it.take(18).trimEnd() + "…" + it.takeLast(14).trimStart() else it
            // It may break after a dash, so that it does not break inside its ending.
            short.replace("-", "-\u200B").replace("_", "_\u200B")
        }
        IconCard(name ?: kindLabel(kind)) {
            when (kind) {
                ShelfSync.KIND_IMAGE, CLIP_VIDEO -> KindIcon(kind, CwTheme.colors.ink2, Modifier.size(sizes.glyph))
                else -> FileCardGlyph(family, Modifier.size(sizes.glyph))
            }
        }
    }

    @Composable
    fun Swatch() {
        val col = CwTheme.colors
        val hex = (item.color ?: item.text ?: "").trim()
        val swatch = parseHexColor(hex, col.ink2)
        val ink = if (useDarkTextOnCardColor(swatch, col.bgCard)) Color(0xFF111113) else Color.White
        Column(Modifier.fillMaxSize().background(swatch).padding(sizes.inset), verticalArrangement = Arrangement.Bottom) {
            if (customTitle != null) Text(customTitle, style = sizes.title, color = ink, maxLines = 1, overflow = TextOverflow.Ellipsis)
            Text(
                text = hex.uppercase(),
                style = when {
                    customTitle != null -> sizes.title.copy(fontWeight = FontWeight.Normal)
                    large -> sizes.title.copy(fontSize = 24.sp, lineHeight = 29.sp, letterSpacing = (-0.5).sp)
                    else -> sizes.title.copy(fontSize = 16.sp)
                },
                color = if (customTitle != null) ink.copy(alpha = 0.8f) else ink,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }

    @Composable
    fun Code() {
        val col = CwTheme.colors
        val code = (item.text ?: item.title ?: item.name ?: "").trim()
        val line = if (large) 19.sp else 16.5.sp
        Writing {
            BoxWithConstraints(
                Modifier
                    .weight(1f)
                    .fillMaxWidth()
                    // Long lines run out instead of wrapping.
                    .drawWithContent {
                        drawContent()
                        drawRect(Brush.horizontalGradient(0.82f to col.bgCard.copy(alpha = 0f), 1f to col.bgCard))
                    },
            ) {
                val lines = (maxHeight / with(LocalDensity.current) { line.toDp() }).toInt().coerceAtLeast(1)
                val text = remember(code, col.isDark, lines) { highlightCode(code, isDark = col.isDark, maxLines = lines, maxLineChars = 96) }
                Text(
                    text = text,
                    fontSize = if (large) 13.sp else 11.5.sp,
                    lineHeight = line,
                    fontFamily = FontFamily.Monospace,
                    maxLines = lines,
                    softWrap = false,
                    overflow = TextOverflow.Clip,
                )
            }
        }
    }

    @Composable
    fun Words() {
        val col = CwTheme.colors
        val body = (item.text ?: item.title ?: item.name ?: "").trim().take(if (large) 900 else 360)
        val rich = if (!item.isRichTextClip) null else remember(item.rich_html, col.isDark, large) {
            parseRichHtmlToAnnotatedString(item.rich_html, col.isDark, col.ink1, maxBlocks = if (large) 14 else 7, baseSize = if (large) 17f else 14f)
        }
        Writing {
            if (rich != null) Text(
                text = rich,
                lineHeight = if (large) 24.sp else 19.sp,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f).fillMaxWidth(),
            ) else Text(
                text = body.ifEmpty { "(empty)" },
                style = wordStyle(body),
                color = col.ink1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f).fillMaxWidth(),
            )
        }
    }

    /** The fewer words, the larger they are. */
    private fun wordStyle(text: String): TextStyle {
        val length = if ('\n' in text) maxOf(text.length, 90) else text.length
        fun style(size: Double, line: Double, weight: FontWeight, spacing: Double = 0.0) =
            TextStyle(fontSize = size.sp, lineHeight = line.sp, fontWeight = weight, letterSpacing = spacing.sp)
        return if (large) when {
            length <= 44 -> style(24.0, 30.0, FontWeight.SemiBold, -0.5)
            length <= 120 -> style(20.0, 26.5, FontWeight.Medium, -0.3)
            length <= 240 -> style(17.0, 24.0, FontWeight.Normal, -0.1)
            else -> style(15.5, 22.0, FontWeight.Normal)
        } else when {
            length <= 26 -> style(19.0, 24.0, FontWeight.SemiBold, -0.3)
            length <= 64 -> style(16.0, 21.5, FontWeight.Medium, -0.1)
            else -> style(14.0, 19.5, FontWeight.Normal)
        }
    }

    // ---- Frames ----

    @Composable
    private fun Writing(body: @Composable ColumnScope.() -> Unit) {
        // Leaves the corner to the marks.
        val end = sizes.inset + if (marked) (if (large) 16.dp else 12.dp) else 0.dp
        Column(
            Modifier.fillMaxSize().padding(start = sizes.inset, top = sizes.inset, end = end, bottom = sizes.inset),
            verticalArrangement = Arrangement.spacedBy(if (large) 12.dp else 7.dp),
        ) {
            if (customTitle != null) Text(customTitle, style = sizes.title, color = CwTheme.colors.ink1, maxLines = 1, overflow = TextOverflow.Ellipsis)
            body()
        }
    }

    @Composable
    private fun IconCard(title: String, site: String? = null, icon: @Composable () -> Unit) {
        Column(Modifier.fillMaxSize().padding(sizes.inset)) {
            Box(Modifier.weight(1f).fillMaxWidth(), contentAlignment = Alignment.Center) { icon() }
            if (site != null) Site(site)
            Text(title, style = sizes.title, color = CwTheme.colors.ink1, maxLines = if (site != null && !large) 1 else 2, overflow = TextOverflow.Ellipsis)
        }
    }

    /** A picture, with a name under it when it has one. */
    @Composable
    private fun Titled(title: String?, lines: Int, site: String? = null, picture: @Composable BoxScope.() -> Unit) {
        Column(Modifier.fillMaxSize()) {
            Box(Modifier.weight(1f).fillMaxWidth(), content = picture)
            if (title != null) Column(Modifier.padding(horizontal = sizes.inset, vertical = if (large) 14.dp else 10.dp)) {
                if (site != null) Site(site)
                Text(title, style = sizes.title, color = CwTheme.colors.ink1, maxLines = lines, overflow = TextOverflow.Ellipsis)
            }
        }
    }

    /** Where a link leads, above its title. */
    @Composable
    private fun Site(site: String) = Row(
        Modifier.padding(bottom = if (large) 4.dp else 2.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(5.dp),
    ) {
        WebsiteGlobeIcon(Modifier.size(if (large) 14.dp else 12.dp), strokeScale = 1.25f)
        Text(
            text = site,
            color = CwTheme.colors.ink2,
            fontSize = if (large) 13.5.sp else 12.sp,
            lineHeight = if (large) 18.sp else 16.sp,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
    }
}

@Composable
internal fun PlayBadge(size: Dp, modifier: Modifier = Modifier) {
    Box(modifier.size(size).clip(CircleShape).background(Color(0xB3141416)), contentAlignment = Alignment.Center) {
        Canvas(Modifier.size(size * 0.42f)) {
            val s = this.size.minDimension / 24f
            val play = Path().apply {
                moveTo(7f * s, 4.5f * s)
                lineTo(20f * s, 12f * s)
                lineTo(7f * s, 19.5f * s)
                close()
            }
            drawPath(play, Color.White, style = Fill)
            drawPath(play, Color.White, style = Stroke(2.4f * s, join = StrokeJoin.Round))
        }
    }
}

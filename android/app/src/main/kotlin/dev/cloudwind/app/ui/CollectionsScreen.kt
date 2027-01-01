package dev.cloudwind.app.ui

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.asPaddingValues
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.geometry.RoundRect
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.ClipOp
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.drawscope.clipPath
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.cloudwind.app.HomeShelf
import dev.cloudwind.app.UiState
import dev.cloudwind.core.ShelfCategory

/** How many of the places fit on the first page, All and Favorites included: four rows of two. */
internal const val HOME_PLACES = 8

/** All, Favorites or a collection. */
internal class Place(
    val key: String,
    val name: String,
    val filter: ClipsFilter,
    /** Null for a locked collection. How much is in it is part of what it hides. */
    val count: Int?,
    val category: ShelfCategory? = null,
)

internal fun places(ui: UiState, shelf: HomeShelf): List<Place> = buildList {
    add(Place("all", "All", ClipsFilter.All, shelf.all))
    add(Place("favorites", "Favorites", ClipsFilter.Favorites, shelf.favorites))
    for (category in ui.shelfCategories) add(
        Place("c-${category.id}", category.name, ClipsFilter.Collection(category.id), if (category.locked) null else shelf.byCategory[category.id] ?: 0, category),
    )
}

/** Two next to each other on every phone, more on a wider screen. */
internal fun placeColumns(width: Dp): Int = ((width - Margin * 2 + Gap) / (135.dp + Gap)).toInt().coerceAtLeast(1)

/** Every collection, for the ones that have more than the first page shows. */
@Composable
fun CollectionsScreen(
    ui: UiState,
    onBack: () -> Unit,
    onOpenClips: (ClipsFilter) -> Unit,
    onNewCollection: () -> Unit,
    onEditCollection: (ShelfCategory) -> Unit,
    onEditAll: () -> Unit = {},
    /** Kept by the caller, so that the page is where it was after a look into a collection. */
    pageState: LazyListState = rememberLazyListState(),
) {
    val col = CwTheme.colors
    val places = remember(ui.shelfItems, ui.shelfCategories, ui.sharedCollections) {
        places(ui, HomeShelf.of(ui.shelfItems, ui.shelfCategories, ui.sharedCollections))
    }
    BoxWithConstraints(Modifier.fillMaxSize().background(col.bgApp)) {
        val columns = placeColumns(maxWidth)
        Column(Modifier.fillMaxSize().statusBarsPadding()) {
            PageBar("Collections", onBack) { NewCollectionButton(onNewCollection) }
            LazyColumn(
                state = pageState,
                modifier = Modifier.fillMaxSize(),
                contentPadding = PaddingValues(top = 8.dp, bottom = WindowInsets.navigationBars.asPaddingValues().calculateBottomPadding() + 18.dp),
            ) { placeRows(places, columns, ui, onOpenClips, onNewCollection, onEditCollection, onEditAll) }
        }
    }
}

/** The tiles in rows, the same on the first page and on the page with all of them. */
internal fun LazyListScope.placeRows(
    places: List<Place>,
    columns: Int,
    ui: UiState,
    onOpenClips: (ClipsFilter) -> Unit,
    onNewCollection: () -> Unit,
    onEditCollection: (ShelfCategory) -> Unit,
    onEditAll: () -> Unit,
) = items(places.chunked(columns), key = { row -> row.first().key }) { row ->
    Row(
        modifier = Modifier.padding(start = Margin, end = Margin, bottom = Gap),
        horizontalArrangement = Arrangement.spacedBy(Gap),
    ) {
        for (place in row) PlaceTile(
            place = place,
            lockedOpen = ui.lockedOpen,
            onClick = { onOpenClips(place.filter) },
            onLongClick = when {
                place.category != null -> { { onEditCollection(place.category) } }
                place.filter == ClipsFilter.All && ui.sharedCollections -> onEditAll
                else -> null
            },
            modifier = Modifier.weight(1f),
        )
        // A place that would stay empty at the end offers a new one.
        if (row.size < columns) NewCollectionTile(onNewCollection, Modifier.weight(1f))
        repeat(columns - row.size - 1) { Box(Modifier.weight(1f)) }
    }
}

@Composable
internal fun NewCollectionButton(onClick: () -> Unit) =
    RoundIconButton("New Collection", onClick) { PlusIcon(CwTheme.colors.ink1, Modifier.size(19.dp)) }

/** The top of a page that was opened from another one: the way back, its title next to it, and what can be done at the end. */
@Composable
internal fun PageBar(title: String, onBack: () -> Unit, actions: @Composable RowScope.() -> Unit = {}) {
    val col = CwTheme.colors
    Row(
        modifier = Modifier.fillMaxWidth().padding(horizontal = Margin, vertical = 4.dp),
        horizontalArrangement = Arrangement.spacedBy(4.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        RoundIconButton("Back", onBack, alignment = Alignment.CenterStart) { BackArrowIcon(col.ink1, Modifier.size(16.dp)) }
        Box(Modifier.weight(1f).padding(end = 4.dp)) {
            CardText {
                Text(
                    text = title,
                    fontSize = 23.sp,
                    lineHeight = 29.sp,
                    fontWeight = FontWeight.Bold,
                    letterSpacing = (-0.5).sp,
                    color = col.ink1,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.semantics { heading() },
                )
            }
        }
        actions()
    }
}

/** A quiet round button that is easier to hit than it looks. */
@Composable
internal fun RoundIconButton(
    label: String,
    onClick: () -> Unit,
    alignment: Alignment = Alignment.CenterEnd,
    icon: @Composable () -> Unit,
) {
    val col = CwTheme.colors
    Box(
        modifier = Modifier
            .size(48.dp)
            .springClickable(onClick = onClick)
            .semantics(mergeDescendants = true) {
                contentDescription = label
                role = Role.Button
            },
        contentAlignment = alignment,
    ) {
        Box(
            Modifier.size(36.dp).clip(CircleShape).background(col.pillBg).border(0.5.dp, col.cardBorder, CircleShape),
            contentAlignment = Alignment.Center,
        ) { icon() }
    }
}

/** Its icon, and under it its name and how much is in it. */
@Composable
private fun PlaceTile(
    place: Place,
    lockedOpen: Boolean,
    onClick: () -> Unit,
    onLongClick: (() -> Unit)?,
    modifier: Modifier = Modifier,
) {
    val col = CwTheme.colors
    val under = place.count?.let(::itemCount) ?: if (lockedOpen) "Unlocked" else "Locked"
    Tile("${place.name}, $under", onClick, modifier, Modifier.clip(TileShape).background(col.bgCard), onLongClick) {
        // The drawings fill their squares differently; like this they look equally large.
        TileIcon {
            val icon = Modifier.size((if (place.category?.locked == true) 34.dp else 38.dp) * cardTextScale())
            if (place.category?.locked != true) PlaceIcon(place, icon)
            else if (lockedOpen) SecretUnlockedIcon(icon) else SecretLockIcon(icon)
        }
        TileName(place.name)
        TileDetail(under)
    }
}

/** Fills the last place of the grid: a tile that is not there yet, so only its outline. */
@Composable
private fun NewCollectionTile(onClick: () -> Unit, modifier: Modifier = Modifier) {
    val col = CwTheme.colors
    Tile("New Collection", onClick, modifier, Modifier.border(1.dp, col.ink1.copy(alpha = if (col.isDark) 0.15f else 0.1f), TileShape).clip(TileShape)) {
        TileIcon { PlusIcon(col.ink2, Modifier.size(30.dp * cardTextScale())) }
        // As high as a name and a count, so that it stands on the line of the other names. Large text may use both lines.
        Text(
            text = "New Collection",
            fontSize = 15.sp,
            lineHeight = 18.sp,
            fontWeight = FontWeight.SemiBold,
            letterSpacing = (-0.1).sp,
            textAlign = TextAlign.Center,
            color = col.ink2,
            minLines = 2,
            maxLines = 2,
        )
    }
}

private val TileShape = RoundedCornerShape(CardRadius)

@Composable
private fun Tile(
    label: String,
    onClick: () -> Unit,
    modifier: Modifier,
    look: Modifier,
    onLongClick: (() -> Unit)? = null,
    content: @Composable ColumnScope.() -> Unit,
) = CardText {
    Column(
        modifier = modifier
            // As high as a dropped card. Larger text makes it higher, and a wide screen gives it more columns.
            .height(SmallCard * cardTextScale())
            .springClickable(pressedScale = 0.975f, onLongClick = onLongClick, onLongClickLabel = "Collection settings", onClick = onClick)
            .semantics(mergeDescendants = true) {
                contentDescription = label
                role = Role.Button
            }
            .then(look)
            .padding(start = 12.dp, top = 8.dp, end = 12.dp, bottom = 18.dp)
            .clearAndSetSemantics { },
        horizontalAlignment = Alignment.CenterHorizontally,
        content = content,
    )
}

@Composable
private fun ColumnScope.TileIcon(icon: @Composable () -> Unit) = Box(Modifier.weight(1f), contentAlignment = Alignment.Center) { icon() }

@Composable
private fun TileName(name: String) = Text(
    text = name,
    fontSize = 15.sp,
    lineHeight = 19.sp,
    fontWeight = FontWeight.SemiBold,
    letterSpacing = (-0.1).sp,
    color = CwTheme.colors.ink1,
    maxLines = 1,
    overflow = TextOverflow.Ellipsis,
)

@Composable
private fun TileDetail(text: String) =
    Text(text, fontSize = 12.5.sp, lineHeight = 17.sp, color = CwTheme.colors.ink2, maxLines = 1)

internal fun itemCount(count: Int) = when (count) {
    0 -> "Empty"
    1 -> "1 item"
    else -> "$count items"
}

@Composable
private fun PlaceIcon(place: Place, modifier: Modifier) {
    val col = CwTheme.colors
    when (place.filter) {
        ClipsFilter.All -> AllFilledIcon(col.ink2, modifier)
        ClipsFilter.Favorites -> StarIcon(col.amberSolid, filled = true, modifier = modifier)
        else -> CollectionFolderIcon(collectionColor(place.category?.color, col.ink2, col.isDark), modifier)
    }
}

/** A folder with its back and, in front of it, its cover. */
@Composable
private fun CollectionFolderIcon(tint: Color, modifier: Modifier) = Canvas(modifier) {
    val s = size.minDimension / 24f
    val back = Path().apply {
        addRoundRect(RoundRect(Rect(2.2f * s, 4.4f * s, 11.2f * s, 12f * s), CornerRadius(2.2f * s)))
        addRoundRect(RoundRect(Rect(2.2f * s, 6.6f * s, 21.8f * s, 15f * s), CornerRadius(2.2f * s)))
    }
    val cover = Path().apply { addRoundRect(RoundRect(Rect(2.2f * s, 9.6f * s, 21.8f * s, 19.8f * s), CornerRadius(2.4f * s))) }
    clipPath(cover, ClipOp.Difference) { drawPath(back, tint.copy(alpha = tint.alpha * 0.6f)) }
    drawPath(cover, tint)
}

/** Four tiles, as solid as the folders next to it. */
@Composable
private fun AllFilledIcon(tint: Color, modifier: Modifier) = Canvas(modifier) {
    val s = size.minDimension / 24f
    for (x in listOf(4.2f, 12.8f)) for (y in listOf(4.2f, 12.8f)) {
        drawRoundRect(tint, Offset(x * s, y * s), Size(7f * s, 7f * s), CornerRadius(2f * s))
    }
}

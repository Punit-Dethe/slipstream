package dev.cloudwind.app.ui

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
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
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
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
            Row(
                modifier = Modifier.fillMaxWidth().padding(horizontal = Margin, vertical = 4.dp),
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                RoundIconButton("Back", onBack, alignment = Alignment.CenterStart) { BackArrowIcon(col.ink1, Modifier.size(16.dp)) }
                NewCollectionButton(onNewCollection)
            }
            Text(
                text = "Collections",
                fontSize = 30.sp,
                fontWeight = FontWeight.Bold,
                letterSpacing = (-0.9).sp,
                color = col.ink1,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.padding(horizontal = Margin, vertical = 2.dp).semantics { heading() },
            )
            LazyColumn(
                state = pageState,
                modifier = Modifier.fillMaxSize(),
                contentPadding = PaddingValues(top = 12.dp, bottom = WindowInsets.navigationBars.asPaddingValues().calculateBottomPadding() + 18.dp),
            ) { placeRows(places, columns, ui, onOpenClips, onEditCollection, onEditAll) }
        }
    }
}

/** The tiles in rows, the same on the first page and on the page with all of them. */
internal fun LazyListScope.placeRows(
    places: List<Place>,
    columns: Int,
    ui: UiState,
    onOpenClips: (ClipsFilter) -> Unit,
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
        repeat(columns - row.size) { Box(Modifier.weight(1f)) }
    }
}

@Composable
internal fun NewCollectionButton(onClick: () -> Unit) =
    RoundIconButton("New Collection", onClick) { PlusIcon(CwTheme.colors.ink1, Modifier.size(19.dp)) }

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
    CardText {
        Column(
            modifier = modifier
                // As high as a dropped card. Larger text makes it higher, and a wide screen gives it more columns.
                .height(SmallCard * cardTextScale())
                .springClickable(pressedScale = 0.975f, onLongClick = onLongClick, onLongClickLabel = "Collection settings", onClick = onClick)
                .semantics(mergeDescendants = true) {
                    contentDescription = "${place.name}, $under"
                    role = Role.Button
                }
                .clip(RoundedCornerShape(CardRadius))
                .background(col.bgCard)
                .padding(start = 12.dp, top = 10.dp, end = 12.dp, bottom = 14.dp)
                .clearAndSetSemantics { },
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            // The drawings fill their squares differently; like this they look equally large.
            Box(Modifier.weight(1f), contentAlignment = Alignment.Center) {
                val icon = Modifier.size((if (place.category?.locked == true) 34.dp else 38.dp) * cardTextScale())
                if (place.category?.locked != true) PlaceIcon(place, icon)
                else if (lockedOpen) SecretUnlockedIcon(icon) else SecretLockIcon(icon)
            }
            Text(
                text = place.name,
                fontSize = 15.sp,
                lineHeight = 19.sp,
                fontWeight = FontWeight.SemiBold,
                letterSpacing = (-0.1).sp,
                color = col.ink1,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            Text(under, fontSize = 12.5.sp, lineHeight = 17.sp, color = col.ink2, maxLines = 1)
        }
    }
}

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
        else -> FolderFilledIcon(collectionColor(place.category?.color, col.ink2, col.isDark), modifier)
    }
}

/** Four tiles, as solid as the folders next to it. */
@Composable
private fun AllFilledIcon(tint: Color, modifier: Modifier) = Canvas(modifier) {
    val s = size.minDimension / 24f
    for (x in listOf(4.2f, 12.8f)) for (y in listOf(4.2f, 12.8f)) {
        drawRoundRect(tint, Offset(x * s, y * s), Size(7f * s, 7f * s), CornerRadius(2f * s))
    }
}

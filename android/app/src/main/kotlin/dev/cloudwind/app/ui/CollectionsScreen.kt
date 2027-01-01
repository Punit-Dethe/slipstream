package dev.cloudwind.app.ui

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.asPaddingValues
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.requiredSize
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.itemsIndexed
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
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.cloudwind.app.HomeShelf
import dev.cloudwind.app.UiState
import dev.cloudwind.core.ShelfCategory

/** How many of the places fit on the first page, All and Favorites included. */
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
    Column(Modifier.fillMaxSize().background(col.bgApp).statusBarsPadding()) {
        PageBar("Collections", onBack) { NewCollectionButton(onNewCollection) }
        LazyColumn(
            state = pageState,
            modifier = Modifier.fillMaxSize(),
            contentPadding = PaddingValues(top = 8.dp, bottom = WindowInsets.navigationBars.asPaddingValues().calculateBottomPadding() + 18.dp),
        ) { placeRows(places, ui, onOpenClips, onNewCollection, onEditCollection, onEditAll) }
    }
}

/** One under the other, in one group, the same on the first page and on the page with all of them. */
internal fun LazyListScope.placeRows(
    places: List<Place>,
    ui: UiState,
    onOpenClips: (ClipsFilter) -> Unit,
    onNewCollection: () -> Unit,
    onEditCollection: (ShelfCategory) -> Unit,
    onEditAll: () -> Unit,
) {
    // Without a collection of their own the list says how to get one.
    val offerNew = places.none { it.category != null }
    itemsIndexed(places, key = { _, place -> place.key }) { index, place ->
        PlaceRow(
            place = place,
            lockedOpen = ui.lockedOpen,
            onClick = { onOpenClips(place.filter) },
            onLongClick = when {
                place.category != null -> { { onEditCollection(place.category) } }
                place.filter == ClipsFilter.All && ui.sharedCollections -> onEditAll
                else -> null
            },
            modifier = Modifier.inGroup(first = index == 0, last = index == places.lastIndex && !offerNew),
            divider = index > 0,
        )
    }
    if (offerNew) item(key = "new-collection") {
        ListRow(
            name = "New Collection",
            label = "New Collection",
            onClick = onNewCollection,
            modifier = Modifier.inGroup(first = places.isEmpty(), last = true),
            divider = places.isNotEmpty(),
            leads = false,
        ) { PlusIcon(CwTheme.colors.ink2, Modifier.size(19.dp)) }
    }
}

/** Each row is an item of the page, so the first and the last one carry the corners of the group. */
@Composable
private fun Modifier.inGroup(first: Boolean, last: Boolean): Modifier {
    val top = if (first) CardRadius else 0.dp
    val bottom = if (last) CardRadius else 0.dp
    return padding(horizontal = Margin).clip(RoundedCornerShape(top, top, bottom, bottom)).background(CwTheme.colors.bgCard)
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

/** Its icon, its name and how much is in it. A locked one only says that it is locked. */
@Composable
private fun PlaceRow(place: Place, lockedOpen: Boolean, onClick: () -> Unit, onLongClick: (() -> Unit)?, modifier: Modifier, divider: Boolean) {
    val state = if (lockedOpen) "Unlocked" else "Locked"
    ListRow(
        name = place.name,
        label = "${place.name}, ${place.count?.let(::itemCount) ?: state}",
        detail = when (place.count) {
            null -> state
            0 -> "Empty"
            else -> "${place.count}"
        },
        onClick = onClick,
        onLongClick = onLongClick,
        onLongClickLabel = "Collection settings",
        modifier = modifier,
        divider = divider,
    ) {
        // Solid drawings leave a margin in their squares; like this they are as wide as the icons of the types.
        val icon = Modifier.requiredSize(if (place.category?.locked == true) 21.dp else 24.dp)
        if (place.category?.locked != true) PlaceIcon(place, icon)
        else if (lockedOpen) SecretUnlockedIcon(icon) else SecretLockIcon(icon)
    }
}

/** A row of a group: an icon, a name, how much is behind it, and that it leads there. */
@OptIn(ExperimentalFoundationApi::class)
@Composable
internal fun ListRow(
    name: String,
    /** What a screen reader says for the row. */
    label: String,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    detail: String? = null,
    onLongClick: (() -> Unit)? = null,
    onLongClickLabel: String? = null,
    divider: Boolean = false,
    leads: Boolean = true,
    icon: @Composable () -> Unit,
) {
    val col = CwTheme.colors
    Column(modifier) {
        if (divider) Hairline(indent = 50.dp)
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(min = 52.dp)
                .combinedClickable(onLongClickLabel = onLongClickLabel, onLongClick = onLongClick, onClick = onClick)
                .semantics(mergeDescendants = true) {
                    contentDescription = label
                    role = Role.Button
                }
                .padding(horizontal = 16.dp, vertical = 12.dp)
                .clearAndSetSemantics { },
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Box(Modifier.size(19.dp), contentAlignment = Alignment.Center) { icon() }
            Text(
                text = name,
                fontSize = 16.sp,
                fontWeight = FontWeight.Medium,
                color = col.ink1,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.padding(start = 15.dp, end = 10.dp).weight(1f),
            )
            if (detail != null) Text(detail, fontSize = 15.sp, color = col.ink2, maxLines = 1, modifier = Modifier.padding(end = 8.dp))
            if (leads) ChevronIcon(col.ink3, Modifier.size(13.dp))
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

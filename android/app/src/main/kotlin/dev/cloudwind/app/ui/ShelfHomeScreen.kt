package dev.cloudwind.app.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.snapping.SnapPosition
import androidx.compose.foundation.gestures.snapping.rememberSnapFlingBehavior
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.asPaddingValues
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.DpOffset
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.cloudwind.app.CLIP_VIDEO
import dev.cloudwind.app.HomeActions
import dev.cloudwind.app.HomeShelf
import dev.cloudwind.app.QuarantinedShelfOp
import dev.cloudwind.app.UiState
import dev.cloudwind.core.SharedLibrary
import dev.cloudwind.core.ShelfCategory
import dev.cloudwind.core.ShelfItem
import dev.cloudwind.core.ShelfSync
import java.io.File

private val Margin = 16.dp
private val Gap = 10.dp

/** The first page: what came last, what was sent to this phone, the collections and the types. */
@Composable
fun ShelfHomeScreen(
    ui: UiState,
    onOpenClips: (ClipsFilter) -> Unit,
    onNewCollection: () -> Unit,
    onEditCollection: (ShelfCategory) -> Unit,
    onOpenSettings: () -> Unit,
    onSyncNow: () -> Unit,
    onEditAll: () -> Unit = {},
    onMoveQuarantined: (QuarantinedShelfOp) -> Unit = {},
    onQuickSendQuarantined: (QuarantinedShelfOp) -> Unit = {},
    onDeleteQuarantined: (QuarantinedShelfOp) -> Unit = {},
    onSendFiles: () -> Unit = {},
    onSelectClip: (ShelfItem) -> Unit = {},
    onRequestThumb: (String) -> Unit = {},
    onLocalPicture: suspend (ShelfItem) -> File? = { null },
    fromPcActions: HomeActions = HomeActions(),
    /** Kept by the caller, so that the page is where it was after a look into a collection. */
    pageState: LazyListState = rememberLazyListState(),
    recentState: LazyListState = rememberLazyListState(),
) {
    val col = CwTheme.colors
    val shelf = remember(ui.shelfItems, ui.shelfCategories, ui.sharedCollections) {
        HomeShelf.of(ui.shelfItems, ui.shelfCategories, ui.sharedCollections)
    }
    var receivedId by remember { mutableStateOf<String?>(null) }
    var pendingId by remember { mutableStateOf<String?>(null) }

    BoxWithConstraints(Modifier.fillMaxSize().background(col.bgApp)) {
        val width = maxWidth
        val columns = if (LocalDensity.current.fontScale > 1.5f) (width / 280.dp).toInt().coerceAtLeast(1)
        else ((width - Margin * 2 + Gap) / (142.dp + Gap)).toInt().coerceAtLeast(2)
        val places = remember(shelf, ui.shelfCategories, ui.lockedOpen, ui.sharedCollections) { places(ui, shelf) }

        LazyColumn(
            state = pageState,
            modifier = Modifier.fillMaxSize().statusBarsPadding(),
            contentPadding = PaddingValues(bottom = WindowInsets.navigationBars.asPaddingValues().calculateBottomPadding() + FabScrollClearance),
        ) {
            item(key = "header") { HomeHeader(ui, onOpenSettings, onSyncNow) }

            if (ui.quarantinedOps.isNotEmpty()) item(key = "not-synced") {
                Box(Modifier.padding(start = Margin, end = Margin, top = 18.dp)) {
                    NotSyncedBannerCard(
                        ops = ui.quarantinedOps,
                        hasCategories = ui.shelfCategories.isNotEmpty(),
                        onMove = onMoveQuarantined,
                        onQuickSend = onQuickSendQuarantined,
                        onDelete = onDeleteQuarantined,
                    )
                }
            }

            if (!ui.shelfUnsupported) item(key = "recent") {
                SectionTitle("Recent", top = 20.dp) { onOpenClips(ClipsFilter.All) }
                if (shelf.recent.isEmpty()) QuietNote("What you copy or add on your devices appears here.") {
                    HistoryGridTabIcon(col.ink2, Modifier.size(21.dp))
                } else RecentRow(shelf.recent, ui, width, recentState, onSelectClip, onRequestThumb, onLocalPicture)
            }

            item(key = "received") {
                SectionTitle(if (ui.pcName.isNotBlank()) "From ${ui.pcName}" else "From your computer", top = if (ui.shelfUnsupported) 20.dp else 30.dp) {
                    onOpenClips(ClipsFilter.FromPc)
                }
                if (ui.pendingFromPc.isEmpty() && ui.fromPc.isEmpty()) QuietNote("Things you send from your computer appear here.") {
                    ReceiveTrayIcon(col.ink2, Modifier.size(21.dp))
                } else ReceivedRow(ui, fromPcActions, onReceived = { receivedId = it }, onPending = { pendingId = it })
            }

            if (ui.shelfUnsupported) {
                item(key = "update") { UpdateNote(ui.pcName) }
                return@LazyColumn
            }

            item(key = "collections") { SectionTitle("Collections", top = 30.dp) }
            items(places.chunked(columns), key = { row -> row.first().key }) { row ->
                Row(
                    modifier = Modifier.padding(start = Margin, end = Margin, bottom = Gap),
                    horizontalArrangement = Arrangement.spacedBy(Gap),
                ) {
                    for (place in row) PlaceTile(
                        place = place,
                        ui = ui,
                        onRequestThumb = onRequestThumb,
                        onClick = { place.filter?.let(onOpenClips) ?: onNewCollection() },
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

            if (TYPES.any { (shelf.byKind[it] ?: 0) > 0 }) item(key = "types") {
                SectionTitle("Types", top = 20.dp)
                TypeChips(shelf.byKind) { onOpenClips(ClipsFilter.Type(it)) }
            }
        }

        SendToPcFab(onClick = onSendFiles, modifier = Modifier.align(Alignment.BottomEnd))
    }

    FromPcSheets(ui, fromPcActions, receivedId, pendingId) {
        receivedId = null
        pendingId = null
    }
}

// ---- Header ----

@Composable
private fun HomeHeader(ui: UiState, onOpenSettings: () -> Unit, onSyncNow: () -> Unit) {
    val col = CwTheme.colors
    Row(
        modifier = Modifier.fillMaxWidth().padding(start = Margin, end = Margin, top = 10.dp),
        verticalAlignment = Alignment.Top,
    ) {
        Column(Modifier.weight(1f)) {
            Text(
                text = "Slipstream",
                fontSize = 32.sp,
                lineHeight = 38.sp,
                fontWeight = FontWeight.Bold,
                letterSpacing = (-1.0).sp,
                color = col.ink1,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            ConnectionStatusLine(ui, onSyncNow)
        }
        Box(
            modifier = Modifier
                .size(48.dp)
                .springClickable(onClick = onOpenSettings)
                .semantics(mergeDescendants = true) {
                    contentDescription = "Settings"
                    role = Role.Button
                },
            contentAlignment = Alignment.CenterEnd,
        ) {
            Box(Modifier.size(40.dp).clip(CircleShape).background(col.pillBg), contentAlignment = Alignment.Center) {
                GearIcon(col.ink1, Modifier.size(20.dp))
            }
        }
    }
}

/** One line under the name. It opens the details and Sync now. */
@Composable
internal fun ConnectionStatusLine(ui: UiState, onSyncNow: () -> Unit) {
    val col = CwTheme.colors
    var expanded by remember { mutableStateOf(false) }
    val model = connectionPopoverModel(ui, ui.nowMs())
    Box {
        Row(
            modifier = Modifier
                .heightIn(min = 40.dp)
                .springClickable(pressedScale = 0.98f) { expanded = true }
                .semantics(mergeDescendants = true) { role = Role.Button }
                .padding(end = 12.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Box(
                Modifier.size(7.dp).clip(CircleShape).background(
                    when (model.tone) {
                        ConnectionTone.CONNECTED -> col.greenSolid
                        ConnectionTone.WARNING -> col.amberSolid
                        ConnectionTone.SYNCING -> col.ink2
                        ConnectionTone.DISCONNECTED -> col.ink3
                    },
                ),
            )
            Text(
                text = connectionLine(model),
                fontSize = 14.5.sp,
                lineHeight = 19.sp,
                color = if (model.tone == ConnectionTone.WARNING) col.amber else col.ink2,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
            )
        }
        DropdownMenu(
            expanded = expanded,
            onDismissRequest = { expanded = false },
            offset = DpOffset(x = 0.dp, y = 4.dp),
            containerColor = col.menuBg,
            shape = RoundedCornerShape(18.dp),
            border = BorderStroke(0.5.dp, col.cardBorder),
        ) {
            ConnectionStatusPopoverContent(
                model = model,
                onAction = {
                    expanded = false
                    onSyncNow()
                },
            )
        }
    }
}

/** The popover in one line. */
internal fun connectionLine(model: ConnectionPopoverModel): String = when {
    model.title in listOf("Connected", "Connecting…", "Not connected") -> if (model.tone == ConnectionTone.WARNING) model.statusText else model.title
    model.title in model.statusText -> model.statusText
    model.title == "Your computers" -> model.statusText
    // A long name leaves room for what is going on.
    else -> "${model.title.let { if (it.length > 26) it.take(24).trimEnd() + "…" else it }} · ${model.statusText}"
}

// ---- Sections ----

/** A heading of the page. It leads to the whole of its section when there is more. */
@Composable
private fun SectionTitle(text: String, top: Dp, onOpen: (() -> Unit)? = null) {
    val col = CwTheme.colors
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .padding(start = Margin, end = Margin, top = top, bottom = 4.dp)
            .heightIn(min = 44.dp)
            .then(if (onOpen != null) Modifier.springClickable(pressedScale = 0.99f, onClick = onOpen) else Modifier)
            .semantics(mergeDescendants = true) { heading() },
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(5.dp),
    ) {
        Text(
            text = text,
            fontSize = 21.sp,
            lineHeight = 26.sp,
            fontWeight = FontWeight.Bold,
            letterSpacing = (-0.4).sp,
            color = col.ink1,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier.weight(1f, fill = false),
        )
        if (onOpen != null) ChevronIcon(col.ink3, Modifier.size(14.dp))
    }
}

/** Says what will be here, without taking the place of it. */
@Composable
private fun QuietNote(text: String, icon: @Composable () -> Unit) {
    val col = CwTheme.colors
    Row(
        modifier = Modifier
            .padding(horizontal = Margin)
            .fillMaxWidth()
            .clip(RoundedCornerShape(CardRadius))
            .background(col.bgCard)
            .padding(18.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(14.dp),
    ) {
        icon()
        Text(text, fontSize = 14.5.sp, lineHeight = 20.sp, color = col.ink2)
    }
}

@Composable
private fun UpdateNote(pcName: String) {
    val col = CwTheme.colors
    Column(
        modifier = Modifier
            .padding(start = Margin, end = Margin, top = 30.dp)
            .fillMaxWidth()
            .clip(RoundedCornerShape(CardRadius))
            .background(col.bgCard)
            .padding(18.dp),
        verticalArrangement = Arrangement.spacedBy(4.dp),
    ) {
        Text(
            text = if (pcName.isNotBlank()) "Update Slipstream on $pcName" else "Update Slipstream on your computer",
            fontSize = 16.sp,
            fontWeight = FontWeight.SemiBold,
            color = col.ink1,
        )
        Text(
            text = "Shared collections need a newer Slipstream app on your computer. Received items still work.",
            fontSize = 14.sp,
            lineHeight = 20.sp,
            color = col.ink2,
        )
    }
}

@Composable
private fun RecentRow(
    recent: List<ShelfItem>,
    ui: UiState,
    width: Dp,
    state: LazyListState,
    onSelectClip: (ShelfItem) -> Unit,
    onRequestThumb: (String) -> Unit,
    onLocalPicture: suspend (ShelfItem) -> File?,
) {
    val card = if (recent.size == 1) (width - Margin * 2).coerceAtMost(460.dp) else ((width - Margin * 2) * 0.72f).coerceAtMost(290.dp)
    // A few words alone do not need the room of a picture.
    val height = if (recent.size == 1 && !HomeShelf.hasPicture(recent.first())) 168.dp else 248.dp
    // Something new comes into view at the front.
    val first = recent.first().id
    LaunchedEffect(first) { if (state.firstVisibleItemIndex <= 1) state.scrollToItem(0) }
    LazyRow(
        state = state,
        modifier = Modifier.fillMaxWidth().height((height * cardTextScale()).coerceAtMost(350.dp)),
        contentPadding = PaddingValues(horizontal = Margin),
        horizontalArrangement = Arrangement.spacedBy(12.dp),
        flingBehavior = rememberSnapFlingBehavior(state, SnapPosition.Start),
    ) {
        items(recent, key = { it.id }) { item ->
            RequestThumb(item, ui, onRequestThumb)
            ClipGridCard(
                item = item,
                thumbPath = ui.shelfThumbPaths[item.id],
                onClick = { onSelectClip(item) },
                inCloud = item.sha256 in ui.onlyInCloud,
                large = true,
                original = onLocalPicture,
                modifier = Modifier.width(card),
            )
        }
    }
}

@Composable
private fun RequestThumb(item: ShelfItem, ui: UiState, onRequestThumb: (String) -> Unit) {
    if (item.has_thumb && item.id !in ui.shelfThumbPaths) LaunchedEffect(item.id, ui.cloud.files, ui.pcOnNetwork) { onRequestThumb(item.id) }
}

@Composable
private fun ReceivedRow(ui: UiState, actions: HomeActions, onReceived: (String) -> Unit, onPending: (String) -> Unit) {
    val source = ui.pcName.ifBlank { "Computer" }
    val state = rememberLazyListState()
    val card = 152.dp * cardTextScale().coerceAtMost(1.3f)
    LazyRow(
        state = state,
        contentPadding = PaddingValues(horizontal = Margin),
        horizontalArrangement = Arrangement.spacedBy(Gap),
        flingBehavior = rememberSnapFlingBehavior(state, SnapPosition.Start),
    ) {
        items(ui.pendingFromPc, key = { "pending-${it.id}" }) { entry ->
            PendingCard(entry, onOpen = { onPending(entry.id) }, onDownload = { actions.downloadFromPc(entry) }, modifier = Modifier.width(card))
        }
        items(ui.fromPc, key = { "received-${it.id}" }) { entry ->
            ClipGridCard(
                item = remember(entry, source) { entry.asClip(source) },
                thumbPath = null,
                mediaUri = entry.uri,
                onClick = { onReceived(entry.id) },
                modifier = Modifier.width(card),
            )
        }
    }
}

// ---- Collections ----

private class Place(
    val key: String,
    val name: String,
    /** Null for New Collection. */
    val filter: ClipsFilter?,
    val count: Int = 0,
    val glimpses: List<ShelfItem> = emptyList(),
    val category: ShelfCategory? = null,
)

private fun places(ui: UiState, shelf: HomeShelf): List<Place> = buildList {
    add(Place("all", "All", ClipsFilter.All, shelf.all, shelf.glimpses[SharedLibrary.ALL_UID].orEmpty()))
    add(Place("favorites", "Favorites", ClipsFilter.Favorites, shelf.favorites, shelf.glimpses[HomeShelf.FAVORITES].orEmpty()))
    for (category in ui.shelfCategories) {
        add(Place("c-${category.id}", category.name, ClipsFilter.Collection(category.id), shelf.byCategory[category.id] ?: 0, shelf.glimpses[category.id].orEmpty(), category))
    }
    add(Place("new", "New Collection", null))
}

/** All, Favorites or a collection: its newest pictures, its colour, its name and how much is in it. */
@Composable
private fun PlaceTile(
    place: Place,
    ui: UiState,
    onRequestThumb: (String) -> Unit,
    onClick: () -> Unit,
    onLongClick: (() -> Unit)?,
    modifier: Modifier = Modifier,
) {
    val col = CwTheme.colors
    val locked = place.category?.locked == true
    val glimpses = if (locked) emptyList() else place.glimpses.take(3)
    for (item in glimpses) RequestThumb(item, ui, onRequestThumb)
    val paths = if (locked) emptyList() else place.glimpses.mapNotNull { ui.shelfThumbPaths[it.id] }.take(3)
    val spoken = when {
        place.filter == null -> place.name
        locked -> "${place.name}, ${if (ui.lockedOpen) "Unlocked" else "Locked"}"
        else -> "${place.name}, ${if (place.count == 1) "1 item" else "${place.count} items"}"
    }
    CardText {
        Column(
            modifier = modifier
                .height(146.dp * cardTextScale())
                .springClickable(pressedScale = 0.975f, onLongClick = onLongClick, onLongClickLabel = "Collection settings", onClick = onClick)
                .semantics(mergeDescendants = true) {
                    contentDescription = spoken
                    role = Role.Button
                }
                .clip(RoundedCornerShape(CardRadius))
                .background(col.bgCard),
        ) {
            Box(Modifier.weight(1f).fillMaxWidth().padding(start = 7.dp, end = 7.dp, top = 7.dp), contentAlignment = Alignment.Center) {
                when {
                    locked -> if (ui.lockedOpen) SecretUnlockedIcon(Modifier.size(34.dp)) else SecretLockIcon(Modifier.size(34.dp))
                    place.filter == null -> PlusIcon(col.ink2, Modifier.size(26.dp))
                    paths.isEmpty() -> PlaceIcon(place, Modifier.size(34.dp))
                    else -> Mosaic(paths)
                }
            }
            Row(
                modifier = Modifier.padding(horizontal = 13.dp, vertical = 11.dp).clearAndSetSemantics { },
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(7.dp),
            ) {
                if (paths.isNotEmpty()) PlaceIcon(place, Modifier.size(16.dp))
                Text(
                    text = place.name,
                    fontSize = 15.sp,
                    lineHeight = 20.sp,
                    fontWeight = FontWeight.SemiBold,
                    letterSpacing = (-0.1).sp,
                    color = col.ink1,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                if (!locked && place.count > 0) Text(place.count.toString(), fontSize = 13.sp, lineHeight = 20.sp, color = col.ink2)
            }
        }
    }
}

@Composable
private fun PlaceIcon(place: Place, modifier: Modifier) {
    val col = CwTheme.colors
    when (place.filter) {
        ClipsFilter.All -> HistoryGridTabIcon(col.ink2, modifier)
        ClipsFilter.Favorites -> StarIcon(col.amberSolid, filled = true, modifier = modifier)
        else -> FolderFilledIcon(collectionColor(place.category?.color, col.ink2, col.isDark), modifier)
    }
}

/** One picture fills it, two share it, a third goes under the second. */
@Composable
private fun Mosaic(paths: List<String>) {
    Row(Modifier.fillMaxSize().clip(RoundedCornerShape(12.dp)), horizontalArrangement = Arrangement.spacedBy(2.dp)) {
        Piece(paths[0], Modifier.weight(if (paths.size == 3) 1.75f else 1f).fillMaxHeight())
        if (paths.size > 1) Column(Modifier.weight(1f).fillMaxHeight(), verticalArrangement = Arrangement.spacedBy(2.dp)) {
            for (path in paths.drop(1)) Piece(path, Modifier.weight(1f).fillMaxWidth())
        }
    }
}

@Composable
private fun Piece(path: String, modifier: Modifier) {
    val picture = rememberShelfThumb(path)
    Box(modifier.background(CwTheme.colors.bgElevated)) {
        if (picture != null) Image(picture, contentDescription = null, contentScale = ContentScale.Crop, modifier = Modifier.fillMaxSize())
    }
}

// ---- Types ----

private val TYPES = listOf(
    ShelfSync.KIND_TEXT, ShelfSync.KIND_LINK, ShelfSync.KIND_IMAGE, CLIP_VIDEO, ShelfSync.KIND_FILE, ShelfSync.KIND_COLOR, ShelfSync.KIND_CODE,
)

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun TypeChips(counts: Map<String, Int>, onOpen: (String) -> Unit) {
    val col = CwTheme.colors
    FlowRow(Modifier.padding(horizontal = Margin), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        for (kind in TYPES) {
            val count = counts[kind] ?: continue
            Box(
                modifier = Modifier
                    .heightIn(min = 48.dp)
                    .springClickable { onOpen(kind) }
                    .semantics(mergeDescendants = true) {
                        contentDescription = "${kindLabel(kind)}, $count"
                        role = Role.Button
                    },
                contentAlignment = Alignment.Center,
            ) {
                Row(
                    modifier = Modifier
                        .heightIn(min = 38.dp)
                        .clip(CircleShape)
                        .background(col.bgCard)
                        .padding(horizontal = 14.dp, vertical = 8.dp)
                        .clearAndSetSemantics { },
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    KindIcon(kind, col.ink2, Modifier.size(16.dp))
                    Text(kindLabel(kind), fontSize = 14.5.sp, fontWeight = FontWeight.Medium, color = col.ink1)
                    Text(count.toString(), fontSize = 13.sp, color = col.ink2)
                }
            }
        }
    }
}

package dev.cloudwind.app.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.snapping.SnapPosition
import androidx.compose.foundation.gestures.snapping.rememberSnapFlingBehavior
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
import androidx.compose.foundation.shape.RoundedCornerShape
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
import dev.cloudwind.app.CLIP_VIDEO
import dev.cloudwind.app.DROPPED_EMPTY
import dev.cloudwind.app.DROPPED_TO_YOU
import dev.cloudwind.app.HomeActions
import dev.cloudwind.app.HomeShelf
import dev.cloudwind.app.QuarantinedShelfOp
import dev.cloudwind.app.UiState
import dev.cloudwind.core.ShelfCategory
import dev.cloudwind.core.ShelfItem
import dev.cloudwind.core.ShelfSync
import java.io.File

internal val Margin = 16.dp
internal val Gap = 10.dp
/** Two and a half of them fit on a phone, so that the row shows that it goes on. */
private val StoryWidth = 150.dp
private val StoryHeight = 186.dp
internal val SmallCard = 124.dp

/** The first page: what came last, what was sent to this phone, the collections and the types. */
@Composable
fun ShelfHomeScreen(
    ui: UiState,
    onOpenClips: (ClipsFilter) -> Unit,
    onOpenCollections: () -> Unit,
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
        val columns = placeColumns(maxWidth)
        val places = remember(shelf, ui.shelfCategories) { places(ui, shelf) }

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
                } else RecentRow(shelf.recent, ui, recentState, onSelectClip, onRequestThumb, onLocalPicture)
            }

            item(key = "received") {
                SectionTitle(DROPPED_TO_YOU, top = if (ui.shelfUnsupported) 20.dp else 30.dp) { onOpenClips(ClipsFilter.FromPc) }
                if (ui.pendingFromPc.isEmpty() && ui.fromPc.isEmpty()) QuietNote(DROPPED_EMPTY) {
                    ReceiveTrayIcon(col.ink2, Modifier.size(21.dp))
                } else ReceivedRow(ui, fromPcActions, onReceived = { receivedId = it }, onPending = { pendingId = it })
            }

            if (ui.shelfUnsupported) {
                item(key = "update") { UpdateNote(ui.pcName) }
                return@LazyColumn
            }

            item(key = "collections") {
                Row(Modifier.padding(top = 28.dp, bottom = 4.dp, end = Margin), verticalAlignment = Alignment.CenterVertically) {
                    SectionTitle("Collections", top = 0.dp, bottom = 0.dp, modifier = Modifier.weight(1f))
                    NewCollectionButton(onNewCollection)
                }
            }
            placeRows(places.take(HOME_PLACES), columns, ui, onOpenClips, onNewCollection, onEditCollection, onEditAll)
            if (places.size > HOME_PLACES) item(key = "more") { ViewMore(onOpenCollections) }

            if (TYPES.any { (shelf.byKind[it] ?: 0) > 0 }) item(key = "types") {
                SectionTitle("Types", top = 20.dp)
                TypeRows(shelf.byKind) { onOpenClips(ClipsFilter.Type(it)) }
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
        modifier = Modifier.fillMaxWidth().padding(start = Margin, end = Margin, top = 6.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(
            text = "Slipstream",
            fontSize = 32.sp,
            fontWeight = FontWeight.Bold,
            letterSpacing = (-1.0).sp,
            color = col.ink1,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier.weight(1f),
        )
        ConnectionStatusButton(ui, onSyncNow)
        RoundIconButton("Settings", onOpenSettings) { GearIcon(col.ink1, Modifier.size(18.dp)) }
    }
}

// ---- Sections ----

/** A heading of the page. It leads to the whole of its section when there is more. */
@Composable
private fun SectionTitle(text: String, top: Dp, bottom: Dp = 4.dp, modifier: Modifier = Modifier, onOpen: (() -> Unit)? = null) {
    val col = CwTheme.colors
    Row(
        modifier = modifier
            .fillMaxWidth()
            .padding(start = Margin, end = Margin, top = top, bottom = bottom)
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

/** Leads to all collections, under the ones that fit here. */
@Composable
private fun ViewMore(onClick: () -> Unit) {
    val col = CwTheme.colors
    Row(
        modifier = Modifier
            .padding(horizontal = Margin)
            .heightIn(min = 48.dp)
            .springClickable(pressedScale = 0.99f, onClick = onClick)
            .semantics(mergeDescendants = true) {
                contentDescription = "View more collections"
                role = Role.Button
            },
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(5.dp),
    ) {
        Text("View more", fontSize = 15.sp, lineHeight = 20.sp, fontWeight = FontWeight.SemiBold, color = col.ink1)
        ChevronIcon(col.ink3, Modifier.size(13.dp))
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
    state: LazyListState,
    onSelectClip: (ShelfItem) -> Unit,
    onRequestThumb: (String) -> Unit,
    onLocalPicture: suspend (ShelfItem) -> File?,
) {
    val scale = cardTextScale()
    // Something new comes into view at the front.
    val first = recent.first().id
    LaunchedEffect(first) { if (state.firstVisibleItemIndex <= 1) state.scrollToItem(0) }
    LazyRow(
        state = state,
        modifier = Modifier.fillMaxWidth().height(StoryHeight * scale),
        contentPadding = PaddingValues(horizontal = Margin),
        horizontalArrangement = Arrangement.spacedBy(Gap),
        flingBehavior = rememberSnapFlingBehavior(state, SnapPosition.Start),
    ) {
        items(recent, key = { it.id }) { item ->
            RequestThumb(item, ui, onRequestThumb)
            ClipGridCard(
                item = item,
                thumbPath = ui.shelfThumbPaths[item.id],
                onClick = { onSelectClip(item) },
                inCloud = item.sha256 in ui.onlyInCloud,
                size = CardSize.STORY,
                original = onLocalPicture,
                modifier = Modifier.width(StoryWidth * scale),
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
    val source = ui.droppedFrom
    val state = rememberLazyListState()
    val card = SmallCard * cardTextScale()
    LazyRow(
        state = state,
        modifier = Modifier.fillMaxWidth().height(card),
        contentPadding = PaddingValues(horizontal = Margin),
        horizontalArrangement = Arrangement.spacedBy(Gap),
        flingBehavior = rememberSnapFlingBehavior(state, SnapPosition.Start),
    ) {
        items(ui.pendingFromPc, key = { "pending-${it.id}" }) { entry ->
            PendingCard(entry, onOpen = { onPending(entry.id) }, onDownload = { actions.downloadFromPc(entry) }, modifier = Modifier.width(card), small = true)
        }
        items(ui.fromPc, key = { "received-${it.id}" }) { entry ->
            ClipGridCard(
                item = remember(entry, source) { entry.asClip(source) },
                thumbPath = null,
                mediaUri = entry.uri,
                onClick = { onReceived(entry.id) },
                modifier = Modifier.width(card),
                size = CardSize.SMALL,
            )
        }
    }
}

// ---- Types ----

private val TYPES = listOf(
    ShelfSync.KIND_TEXT, ShelfSync.KIND_LINK, ShelfSync.KIND_IMAGE, CLIP_VIDEO, ShelfSync.KIND_FILE, ShelfSync.KIND_COLOR, ShelfSync.KIND_CODE,
)

/** One under the other, in one group. A type without items stays, so that the list is always the same. */
@Composable
private fun TypeRows(counts: Map<String, Int>, onOpen: (String) -> Unit) {
    val col = CwTheme.colors
    Column(Modifier.padding(horizontal = Margin).fillMaxWidth().clip(RoundedCornerShape(CardRadius)).background(col.bgCard)) {
        TYPES.forEachIndexed { index, kind ->
            val count = counts[kind] ?: 0
            if (index > 0) Hairline(indent = 50.dp)
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = 52.dp)
                    .clickable { onOpen(kind) }
                    .semantics(mergeDescendants = true) {
                        contentDescription = "${kindLabel(kind)}, ${itemCount(count)}"
                        role = Role.Button
                    }
                    .padding(horizontal = 16.dp, vertical = 12.dp)
                    .clearAndSetSemantics { },
                verticalAlignment = Alignment.CenterVertically,
            ) {
                KindIcon(kind, col.ink2, Modifier.size(19.dp))
                Text(
                    text = kindLabel(kind),
                    fontSize = 16.sp,
                    fontWeight = FontWeight.Medium,
                    color = col.ink1,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.padding(start = 15.dp, end = 10.dp).weight(1f),
                )
                if (count > 0) Text("$count", fontSize = 15.sp, color = col.ink2, modifier = Modifier.padding(end = 8.dp))
                ChevronIcon(col.ink3, Modifier.size(13.dp))
            }
        }
    }
}

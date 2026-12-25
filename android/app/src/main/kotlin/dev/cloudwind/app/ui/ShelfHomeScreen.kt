package dev.cloudwind.app.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.tooling.preview.Preview
import androidx.compose.ui.unit.DpOffset
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.cloudwind.app.QuarantinedShelfOp
import dev.cloudwind.app.ShelfMirrorEngine
import dev.cloudwind.app.UiState
import dev.cloudwind.core.ConnectionState
import dev.cloudwind.core.ShelfCategory
import dev.cloudwind.app.CLIP_VIDEO
import dev.cloudwind.app.clipType
import dev.cloudwind.core.ShelfSync
import java.time.Instant
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.util.Locale

sealed interface ClipsFilter {
    data object All : ClipsFilter
    data object Favorites : ClipsFilter
    data object FromPc : ClipsFilter
    data class Collection(val categoryId: String) : ClipsFilter
    data class Type(val kind: String) : ClipsFilter
}

enum class ConnectionTone {
    CONNECTED,
    SYNCING,
    WARNING,
    DISCONNECTED,
}

data class ConnectionPopoverModel(
    val title: String,
    val statusText: String,
    val tone: ConnectionTone,
    val lastSyncText: String,
    val actionLabel: String,
)

private val LAST_SYNC_TIME_FMT: DateTimeFormatter = DateTimeFormatter.ofPattern("HH:mm")
private val LAST_SYNC_MONTH_DAY_FMT: DateTimeFormatter = DateTimeFormatter.ofPattern("MMM d")
private val LAST_SYNC_FULL_DATE_FMT: DateTimeFormatter = DateTimeFormatter.ofPattern("yyyy MMM d")

fun connectionButtonContentDescription(
    connected: Boolean,
    pcName: String,
): String = connectionButtonContentDescription(
    state = if (connected) ConnectionState.CONNECTED else ConnectionState.OFFLINE,
    pcName = pcName,
)

fun connectionButtonContentDescription(
    state: ConnectionState,
    pcName: String,
): String {
    val clean = pcName.trim()
    return when (state) {
        ConnectionState.CONNECTED -> if (clean.isNotEmpty()) "Connected to $clean" else "Connected to your computer"
        ConnectionState.CONNECTING -> if (clean.isNotEmpty()) "Connecting to $clean" else "Connecting to your computer"
        ConnectionState.OFFLINE, ConnectionState.NEEDS_PAIRING -> "Not connected"
    }
}

fun formatLastSyncDateTime(
    lastSyncedAtMs: Long,
    nowMs: Long,
    zoneId: ZoneId = ZoneId.systemDefault(),
    locale: Locale = Locale.getDefault(),
): String {
    if (lastSyncedAtMs <= 0L) return "Never synced"
    val synced = Instant.ofEpochMilli(lastSyncedAtMs).atZone(zoneId)
    val time = LAST_SYNC_TIME_FMT.withLocale(locale).format(synced)
    if (nowMs > 0L) {
        val today = Instant.ofEpochMilli(nowMs).atZone(zoneId).toLocalDate()
        val syncedDate = synced.toLocalDate()
        return when {
            syncedDate == today -> "Today, $time"
            syncedDate == today.minusDays(1) -> "Yesterday, $time"
            syncedDate.year == today.year -> "${LAST_SYNC_MONTH_DAY_FMT.withLocale(locale).format(synced)}, $time"
            else -> "${LAST_SYNC_FULL_DATE_FMT.withLocale(locale).format(synced)}, $time"
        }
    }
    return "${LAST_SYNC_FULL_DATE_FMT.withLocale(locale).format(synced)}, $time"
}

fun connectionPopoverModel(
    ui: UiState,
    nowMs: Long,
    zoneId: ZoneId = ZoneId.systemDefault(),
    locale: Locale = Locale.getDefault(),
): ConnectionPopoverModel {
    val state = ui.connectionState
    val isConnected = state == ConnectionState.CONNECTED
    val isConnecting = state == ConnectionState.CONNECTING
    val cleanPcName = ui.pcName.trim()
    val hasPcName = cleanPcName.isNotEmpty()
    val computers = ui.devices.filter { it.computer }
    val cloud = ui.cloud.takeIf { it.email != null && !isConnected && !ui.shelfUnsupported && (computers.isEmpty() || !isConnecting) }
    if (cloud != null || ui.devices.isNotEmpty() && computers.isEmpty()) return ConnectionPopoverModel(
        title = if (computers.isEmpty()) (if (cloud != null) "Google Drive" else "No computer yet") else if (computers.size > 1) "Your computers" else cleanPcName,
        statusText = when {
            cloud == null -> "Connect one in Settings"
            computers.isEmpty() -> cloud.status
            else -> "Google Drive · ${cloud.status}"
        },
        tone = when {
            cloud == null -> ConnectionTone.DISCONNECTED
            cloud.signInAgain -> ConnectionTone.WARNING
            cloud.status == "Up to date" -> ConnectionTone.CONNECTED
            else -> ConnectionTone.SYNCING
        },
        lastSyncText = formatLastSyncDateTime(ui.shelfLastSyncedAtMs, nowMs, zoneId, locale),
        actionLabel = "Sync now",
    )
    val title = when {
        computers.size > 1 -> "Your computers"
        hasPcName -> cleanPcName
        isConnected -> "Connected"
        isConnecting -> "Connecting…"
        else -> "Not connected"
    }
    val editWord = if (ui.shelfPendingCount == 1) "change" else "changes"
    val (tone, statusText) = when {
        ui.shelfUnsupported -> ConnectionTone.WARNING to (
            if (hasPcName) "Update Slipstream on $cleanPcName" else "Update Slipstream on your computer"
            )
        isConnected && ui.shelfPendingCount > 0 -> ConnectionTone.SYNCING to "Syncing ${ui.shelfPendingCount} $editWord…"
        isConnected && computers.size > 1 ->
            ConnectionTone.CONNECTED to "Connected to ${computers.count { it.connected }} of ${computers.size}"
        isConnected -> ConnectionTone.CONNECTED to (if (hasPcName) "Connected over Wi-Fi" else "Over Wi-Fi")
        isConnecting -> ConnectionTone.SYNCING to (if (hasPcName) "Connecting to $cleanPcName…" else "Connecting…")
        ui.shelfPendingCount > 0 -> ConnectionTone.WARNING to "Not connected · ${ui.shelfPendingCount} $editWord waiting"
        hasPcName -> ConnectionTone.DISCONNECTED to "Not connected"
        else -> ConnectionTone.DISCONNECTED to "Connects on the same Wi-Fi as your computer"
    }
    return ConnectionPopoverModel(
        title = title,
        statusText = statusText,
        tone = tone,
        lastSyncText = formatLastSyncDateTime(ui.shelfLastSyncedAtMs, nowMs, zoneId, locale),
        actionLabel = if (isConnected) "Sync now" else "Reconnect",
    )
}

/**
 * Clipboard-first Home screen:
 *  - "Slipstream" title, compact PC connection status button, Settings gear
 *  - All Clips / Favorites / From your PC
 *  - Collections (shared categories with color + count, New Collection)
 *  - Types (Text, Link, Image, Video, File, Color, Code with counts)
 */
@OptIn(ExperimentalFoundationApi::class)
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
) {
    val col = CwTheme.colors
    val excludedCatIds = remember(ui.shelfCategories) {
        ui.shelfCategories.filter { it.isExcludedFromAll }.mapTo(HashSet()) { it.id }
    }
    val allVisibleItems = remember(ui.shelfItems, ui.sharedCollections, excludedCatIds) {
        if (ui.sharedCollections) {
            ui.shelfItems.filter { it.inAll }
        } else if (excludedCatIds.isEmpty()) {
            ui.shelfItems
        } else {
            ui.shelfItems.filterNot { ShelfMirrorEngine.isExcludedFromAll(it, excludedCatIds) }
        }
    }
    val allCount = allVisibleItems.size
    val favCount = ui.shelfItems.count { it.favorite }
    val fromPcCount = ui.fromPc.size + ui.pendingFromPc.size
    val countsByCat = remember(ui.shelfItems) { ShelfMirrorEngine.categoryCounts(ui.shelfItems) }
    val countsByKind = remember(ui.shelfItems, excludedCatIds) {
        ShelfMirrorEngine.typeCounts(ui.shelfItems, excludedCatIds)
    }

    val orderedTypes = listOf(
        ShelfSync.KIND_TEXT to "Text",
        ShelfSync.KIND_LINK to "Link",
        ShelfSync.KIND_IMAGE to "Image",
        CLIP_VIDEO to "Video",
        ShelfSync.KIND_FILE to "File",
        ShelfSync.KIND_COLOR to "Color",
        ShelfSync.KIND_CODE to "Code",
    )

    Box(
        modifier = Modifier
            .fillMaxSize()
            .background(col.bgApp),
    ) {
        Column(
            modifier = Modifier
                .fillMaxSize()
                .statusBarsPadding()
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 16.dp)
                .navigationBarsPadding(),
            verticalArrangement = Arrangement.spacedBy(20.dp),
        ) {
        // ---- Top Header: "Slipstream" + Connection Status + Settings ----
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(top = 6.dp),
            horizontalArrangement = Arrangement.SpaceBetween,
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
            Row(
                verticalAlignment = Alignment.CenterVertically,
            ) {
                ConnectionStatusButton(
                    ui = ui,
                    onSyncNow = onSyncNow,
                )
                Box(
                    modifier = Modifier
                        .size(48.dp)
                        .semantics(mergeDescendants = true) {
                            contentDescription = "Settings"
                            role = Role.Button
                        }
                        .springClickable(onClick = onOpenSettings),
                    contentAlignment = Alignment.CenterEnd,
                ) {
                    Box(
                        modifier = Modifier
                            .size(36.dp)
                            .clip(CircleShape)
                            .background(col.pillBg)
                            .border(0.5.dp, col.cardBorder, CircleShape),
                        contentAlignment = Alignment.Center,
                    ) {
                        GearIcon(col.ink1, Modifier.size(18.dp))
                    }
                }
            }
        }

        // ---- Quarantined ("Not synced") Banner / List ----
        if (ui.quarantinedOps.isNotEmpty()) {
            NotSyncedBannerCard(
                ops = ui.quarantinedOps,
                hasCategories = ui.shelfCategories.isNotEmpty(),
                onMove = onMoveQuarantined,
                onQuickSend = onQuickSendQuarantined,
                onDelete = onDeleteQuarantined,
            )
        }


        // ---- Smart Lists: All / Favorites / From your PC ----
        InsetCard {
            if (!ui.shelfUnsupported) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 52.dp)
                        .combinedClickable(
                            onClick = { onOpenClips(ClipsFilter.All) },
                            onLongClick = { if (ui.sharedCollections) onEditAll() },
                        )
                        .padding(horizontal = 16.dp, vertical = 12.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(14.dp),
                ) {
                    Box(Modifier.size(22.dp), contentAlignment = Alignment.Center) {
                        HistoryGridTabIcon(col.ink2, Modifier.size(19.dp))
                    }
                    Row(
                        modifier = Modifier.weight(1f),
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text(
                            text = "All",
                            fontSize = 16.sp,
                            fontWeight = FontWeight.Normal,
                            color = col.ink1,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            modifier = Modifier.weight(1f, fill = false),
                        )
                        if (ui.sharedCollections) {
                            CollectionMarks(ui.allSwitches.shared, ui.allSwitches.cloud)
                        }
                    }
                    if (allCount > 0) {
                        Text(
                            text = allCount.toString(),
                            fontSize = 15.sp,
                            color = col.ink2,
                        )
                    }
                    ChevronIcon(col.ink3, Modifier.size(12.dp))
                }
                Hairline(indent = 52.dp)
                HomeListRow(
                    icon = { StarIcon(col.amberSolid, filled = false, modifier = Modifier.size(19.dp)) },
                    label = "Favorites",
                    count = favCount,
                    onClick = { onOpenClips(ClipsFilter.Favorites) },
                )
                Hairline(indent = 52.dp)
            }
            HomeListRow(
                icon = { ReceiveTrayIcon(col.blue, Modifier.size(19.dp)) },
                label = if (ui.pcName.isNotBlank()) "From ${ui.pcName}" else "From your computer",
                count = fromPcCount,
                onClick = { onOpenClips(ClipsFilter.FromPc) },
            )
        }

        // ---- Collections (Shared Categories) ----
        if (ui.shelfUnsupported) {
            InsetCard {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(16.dp),
                    verticalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    Text(
                        text = if (ui.pcName.isNotBlank()) "Update Slipstream on ${ui.pcName}" else "Update Slipstream on your computer",
                        fontSize = 15.5.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = col.ink1,
                    )
                    Text(
                        text = "Shared collections need a newer Slipstream app on your computer. Received items still work.",
                        fontSize = 13.5.sp,
                        lineHeight = 19.sp,
                        color = col.ink2,
                    )
                }
            }
        } else {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Text(
                    text = "Collections",
                    fontSize = 14.sp,
                    fontWeight = FontWeight.Medium,
                    color = col.ink2,
                    modifier = Modifier.padding(horizontal = 4.dp),
                )
                InsetCard {
                    if (ui.shelfCategories.isEmpty()) {
                        Text(
                            text = if (ui.sharedCollections) "No collections yet. Make one here or on a computer." else "No collections yet. Make one here, or share one from your computer.",
                            fontSize = 15.sp,
                            color = col.ink2,
                            modifier = Modifier.padding(horizontal = 16.dp, vertical = 14.dp),
                        )
                    } else {
                        ui.shelfCategories.forEachIndexed { idx, cat ->
                            if (idx > 0) Hairline(indent = 52.dp)
                            val folderColor = collectionColor(cat.color, col.blue)
                            val count = countsByCat[cat.id] ?: 0
                            Row(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .heightIn(min = 52.dp)
                                    .combinedClickable(
                                        onClick = { onOpenClips(ClipsFilter.Collection(cat.id)) },
                                        onLongClick = { onEditCollection(cat) },
                                    )
                                    .padding(horizontal = 16.dp, vertical = 12.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(14.dp),
                            ) {
                                FolderFilledIcon(folderColor, Modifier.size(20.dp))
                                Row(
                                    modifier = Modifier.weight(1f),
                                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                                    verticalAlignment = Alignment.CenterVertically,
                                ) {
                                    Text(
                                        text = cat.name,
                                        fontSize = 16.sp,
                                        fontWeight = FontWeight.Normal,
                                        color = col.ink1,
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                        modifier = Modifier.weight(1f, fill = false),
                                    )
                                    CollectionMarks(cat, ui.lockedOpen)
                                }
                                if (count > 0) {
                                    Text(
                                        text = count.toString(),
                                        fontSize = 15.sp,
                                        color = col.ink2,
                                    )
                                }
                                ChevronIcon(col.ink3, Modifier.size(12.dp))
                            }
                        }
                    }
                    Hairline(indent = 52.dp)
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .heightIn(min = 52.dp)
                            .clickable(onClick = onNewCollection)
                            .padding(horizontal = 16.dp, vertical = 12.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(14.dp),
                    ) {
                        Box(Modifier.size(20.dp), contentAlignment = Alignment.Center) {
                            PlusIcon(col.blue, Modifier.size(15.dp))
                        }
                        Text(
                            text = "New Collection",
                            fontSize = 16.sp,
                            fontWeight = FontWeight.Medium,
                            color = col.blue,
                        )
                    }
                }
            }

            // ---- Types ----
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Text(
                    text = "Types",
                    fontSize = 14.sp,
                    fontWeight = FontWeight.Medium,
                    color = col.ink2,
                    modifier = Modifier.padding(horizontal = 4.dp),
                )
                InsetCard {
                    orderedTypes.forEachIndexed { idx, (kind, label) ->
                        if (idx > 0) Hairline(indent = 52.dp)
                        HomeListRow(
                            icon = { KindIcon(kind, col.ink2, Modifier.size(19.dp)) },
                            label = label,
                            count = countsByKind[kind] ?: 0,
                            showZero = false,
                            onClick = { onOpenClips(ClipsFilter.Type(kind)) },
                        )
                    }
                }
            }
        }

        Spacer(Modifier.height(FabScrollClearance))
        }

        SendToPcFab(
            onClick = onSendFiles,
            modifier = Modifier.align(Alignment.BottomEnd),
        )
    }
}

@Composable
internal fun ConnectionStatusButton(
    ui: UiState,
    onSyncNow: () -> Unit,
) {
    val col = CwTheme.colors
    var expanded by remember { mutableStateOf(false) }
    val state = ui.connectionState
    val isConnected = state == ConnectionState.CONNECTED
    val cloudOnly = ui.cloud.email != null && ui.devices.none { it.computer }
    val isConnecting = state == ConnectionState.CONNECTING && !cloudOnly
    val buttonDescription = if (cloudOnly) "Google Drive" else connectionButtonContentDescription(
        state = state,
        pcName = ui.pcName,
    )

    Box(contentAlignment = Alignment.Center) {
        Box(
            modifier = Modifier
                .size(48.dp)
                .semantics(mergeDescendants = true) {
                    contentDescription = buttonDescription
                    role = Role.Button
                }
                .springClickable(onClick = { expanded = !expanded }),
            contentAlignment = Alignment.CenterEnd,
        ) {
            Box(
                modifier = Modifier.size(36.dp),
                contentAlignment = Alignment.Center,
            ) {
                Box(
                    modifier = Modifier
                        .matchParentSize()
                        .clip(CircleShape)
                        .background(col.pillBg)
                        .border(0.5.dp, col.cardBorder, CircleShape),
                    contentAlignment = Alignment.Center,
                ) {
                    if (cloudOnly) CloudIcon(if (ui.cloud.signInAgain) col.slateTile else col.ink1, Modifier.size(18.dp))
                    else PcTileIcon(
                        tint = if (isConnected || isConnecting) col.ink1 else col.slateTile,
                        modifier = Modifier.size(17.dp),
                    )
                }
                if (isConnected || isConnecting) {
                    Box(
                        modifier = Modifier
                            .align(Alignment.BottomEnd)
                            .offset(x = 1.dp, y = 1.dp)
                            .size(10.dp)
                            .clip(CircleShape)
                            .background(col.bgApp)
                            .padding(1.5.dp)
                            .clip(CircleShape)
                            .background(if (isConnected) col.greenSolid else col.blue),
                    )
                }
            }
        }

        DropdownMenu(
            expanded = expanded,
            onDismissRequest = { expanded = false },
            offset = DpOffset(x = 0.dp, y = 8.dp),
            containerColor = col.menuBg,
            shape = RoundedCornerShape(14.dp),
            border = BorderStroke(0.5.dp, col.cardBorder),
        ) {
            val nowMs = if (ui.nowSecs > 0L) ui.nowSecs * 1000L else System.currentTimeMillis()
            ConnectionStatusPopoverContent(
                model = connectionPopoverModel(ui, nowMs),
                onAction = {
                    expanded = false
                    onSyncNow()
                },
            )
        }
    }
}

@Composable
internal fun ConnectionStatusPopoverCard(
    model: ConnectionPopoverModel,
    onAction: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val col = CwTheme.colors
    val shape = RoundedCornerShape(14.dp)
    Box(
        modifier = modifier
            .clip(shape)
            .background(col.menuBg)
            .border(0.5.dp, col.cardBorder, shape)
            .padding(vertical = 8.dp),
    ) {
        ConnectionStatusPopoverContent(
            model = model,
            onAction = onAction,
        )
    }
}

@Composable
internal fun ConnectionStatusPopoverContent(
    model: ConnectionPopoverModel,
    onAction: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val col = CwTheme.colors
    val dotColor = when (model.tone) {
        ConnectionTone.CONNECTED -> col.greenSolid
        ConnectionTone.SYNCING -> col.blue
        ConnectionTone.WARNING -> col.amberSolid
        ConnectionTone.DISCONNECTED -> col.slateTile
    }
    val statusColor = when (model.tone) {
        ConnectionTone.CONNECTED -> col.green
        ConnectionTone.SYNCING -> col.blue
        ConnectionTone.WARNING -> col.amber
        ConnectionTone.DISCONNECTED -> col.ink2
    }

    Column(
        modifier = modifier
            .widthIn(min = 228.dp, max = 272.dp)
            .padding(horizontal = 14.dp, vertical = 6.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Row(
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Box(
                Modifier
                    .size(8.dp)
                    .clip(CircleShape)
                    .background(dotColor),
            )
            Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                Text(
                    text = model.title,
                    fontSize = 14.5.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = col.ink1,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                Text(
                    text = model.statusText,
                    fontSize = 12.5.sp,
                    color = statusColor,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }

        Box(
            Modifier
                .fillMaxWidth()
                .height(0.5.dp)
                .background(col.cardBorder),
        )

        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(12.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                text = "Last sync",
                fontSize = 12.5.sp,
                color = col.ink2,
                modifier = Modifier.weight(1f),
            )
            Text(
                text = model.lastSyncText,
                fontSize = 12.5.sp,
                fontWeight = FontWeight.Medium,
                color = col.ink1,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }

        Box(
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(min = 48.dp)
                .clip(RoundedCornerShape(10.dp))
                .background(col.blueTint)
                .semantics { role = Role.Button }
                .springClickable(onClick = onAction)
                .padding(horizontal = 12.dp, vertical = 10.dp),
            contentAlignment = Alignment.Center,
        ) {
            Text(
                text = model.actionLabel,
                fontSize = 14.sp,
                fontWeight = FontWeight.SemiBold,
                color = col.blue,
                maxLines = 1,
            )
        }
    }
}

@Composable
private fun HomeListRow(
    icon: @Composable () -> Unit,
    label: String,
    count: Int,
    showZero: Boolean = false,
    onClick: () -> Unit,
) {
    val col = CwTheme.colors
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = 52.dp)
            .clickable(onClick = onClick)
            .padding(horizontal = 16.dp, vertical = 12.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(14.dp),
    ) {
        Box(Modifier.size(22.dp), contentAlignment = Alignment.Center) {
            icon()
        }
        Text(
            text = label,
            fontSize = 16.sp,
            fontWeight = FontWeight.Normal,
            color = col.ink1,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier.weight(1f),
        )
        if (count > 0 || showZero) {
            Text(
                text = count.toString(),
                fontSize = 15.sp,
                color = col.ink2,
            )
        }
        ChevronIcon(col.ink3, Modifier.size(12.dp))
    }
}

@Composable
private fun NotSyncedBannerCard(
    ops: List<QuarantinedShelfOp>,
    hasCategories: Boolean,
    onMove: (QuarantinedShelfOp) -> Unit,
    onQuickSend: (QuarantinedShelfOp) -> Unit,
    onDelete: (QuarantinedShelfOp) -> Unit,
) {
    val col = CwTheme.colors
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Row(
            modifier = Modifier.padding(horizontal = 4.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Box(
                Modifier
                    .size(7.dp)
                    .clip(CircleShape)
                    .background(col.amberSolid),
            )
            Text(
                text = "Not synced (${ops.size})",
                fontSize = 14.sp,
                fontWeight = FontWeight.Medium,
                color = col.amber,
            )
        }
        InsetCard {
            // The header shows the full count; handling a row reveals the next one. Keeps the card short.
            ops.take(MAX_NOT_SYNCED_ROWS).forEachIndexed { idx, q ->
                if (idx > 0) Hairline(indent = 16.dp)
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 16.dp, vertical = 12.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                        Text(
                            text = q.title,
                            fontSize = 15.sp,
                            fontWeight = FontWeight.Medium,
                            color = col.ink1,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        Text(
                            text = q.explanation,
                            fontSize = 12.5.sp,
                            color = col.ink2,
                            maxLines = 2,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                    Row(
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        if (q.canMoveToCategory && hasCategories) {
                            TintedBluePill(
                                text = "Move",
                                onClick = { onMove(q) },
                            )
                        }
                        if (q.canQuickSend) {
                            TintedBluePill(
                                text = "Quick Send",
                                onClick = { onQuickSend(q) },
                            )
                        }
                        Box(
                            modifier = Modifier
                                .heightIn(min = 48.dp)
                                .springClickable { onDelete(q) },
                            contentAlignment = Alignment.Center,
                        ) {
                            Box(
                                modifier = Modifier
                                    .heightIn(min = 34.dp)
                                    .clip(CircleShape)
                                    .background(col.redTint)
                                    .padding(horizontal = 14.dp, vertical = 6.dp),
                                contentAlignment = Alignment.Center,
                            ) {
                                Text(
                                    text = "Delete",
                                    fontSize = 13.5.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    color = col.red,
                                )
                            }
                        }
                    }
                }
            }
        }
    }
}

private const val MAX_NOT_SYNCED_ROWS = 5

@Preview(name = "Home - Connected (Dark)", showBackground = true, backgroundColor = 0xFF000000)
@Composable
private fun ShelfHomeConnectedPreview() {
    val nowSecs = 1_795_800_000L
    CloudwindDesignTheme(dark = true) {
        ShelfHomeScreen(
            ui = UiState(
                loaded = true,
                paired = true,
                pcOnNetwork = true,
                pcName = "Studio PC",
                nowSecs = nowSecs,
                shelfLastSyncedAtMs = nowSecs * 1000L - 60_000L,
            ),
            onOpenClips = {},
            onNewCollection = {},
            onEditCollection = {},
            onOpenSettings = {},
            onSyncNow = {},
        )
    }
}

@Preview(name = "Home - Disconnected (Dark)", showBackground = true, backgroundColor = 0xFF000000)
@Composable
private fun ShelfHomeDisconnectedPreview() {
    val nowSecs = 1_795_800_000L
    CloudwindDesignTheme(dark = true) {
        ShelfHomeScreen(
            ui = UiState(
                loaded = true,
                paired = true,
                pcOnNetwork = false,
                pcName = "Studio PC",
                nowSecs = nowSecs,
                shelfLastSyncedAtMs = nowSecs * 1000L - 86_400_000L,
            ),
            onOpenClips = {},
            onNewCollection = {},
            onEditCollection = {},
            onOpenSettings = {},
            onSyncNow = {},
        )
    }
}

@Preview(name = "Connection Popover - Connected (Dark)", showBackground = true, backgroundColor = 0xFF000000)
@Composable
private fun ConnectionPopoverConnectedPreview() {
    val nowMs = 1_795_800_000_000L
    CloudwindDesignTheme(dark = true) {
        Box(Modifier.padding(16.dp)) {
            ConnectionStatusPopoverCard(
                model = connectionPopoverModel(
                    ui = UiState(
                        pcOnNetwork = true,
                        pcName = "Studio PC",
                        shelfLastSyncedAtMs = nowMs - 60_000L,
                    ),
                    nowMs = nowMs,
                    zoneId = ZoneId.of("UTC"),
                    locale = Locale.US,
                ),
                onAction = {},
            )
        }
    }
}

@Preview(name = "Connection Popover - Disconnected (Dark)", showBackground = true, backgroundColor = 0xFF000000)
@Composable
private fun ConnectionPopoverDisconnectedPreview() {
    val nowMs = 1_795_800_000_000L
    CloudwindDesignTheme(dark = true) {
        Box(Modifier.padding(16.dp)) {
            ConnectionStatusPopoverCard(
                model = connectionPopoverModel(
                    ui = UiState(
                        pcOnNetwork = false,
                        pcName = "Studio PC",
                        shelfLastSyncedAtMs = nowMs - 86_400_000L,
                    ),
                    nowMs = nowMs,
                    zoneId = ZoneId.of("UTC"),
                    locale = Locale.US,
                ),
                onAction = {},
            )
        }
    }
}

/** A lock for a collection kept only on this device, a crossed-out cloud for one kept out of Google Drive. */
@Composable
internal fun CollectionMarks(cat: ShelfCategory, open: Boolean = false) {
    if (cat.locked) {
        val tint = CwTheme.colors.ink3
        if (open) LockOpenIcon(tint, Modifier.size(14.dp).semantics { contentDescription = "Unlocked" })
        else LockIcon(tint, Modifier.size(14.dp).semantics { contentDescription = "Locked" })
    }
    CollectionMarks(cat.shared, cat.cloud)
}

@Composable
internal fun CollectionMarks(shared: Boolean, cloud: Boolean) {
    val tint = CwTheme.colors.ink3
    if (!shared) {
        PhoneTileIcon(tint, Modifier.size(15.dp).semantics { contentDescription = "Only on this device" })
    } else if (!cloud) {
        CloudOffIcon(tint, Modifier.size(16.dp).semantics { contentDescription = "Not backed up to Google Drive" })
    }
}

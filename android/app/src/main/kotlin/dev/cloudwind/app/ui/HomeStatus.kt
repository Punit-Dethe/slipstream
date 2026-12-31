package dev.cloudwind.app.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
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
import androidx.compose.ui.unit.DpOffset
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.cloudwind.app.QuarantinedShelfOp
import dev.cloudwind.app.UiState
import dev.cloudwind.core.ConnectionState
import dev.cloudwind.core.ShelfCategory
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
                            .background(if (isConnected) col.greenSolid else col.connecting),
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
            ConnectionStatusPopoverContent(
                model = connectionPopoverModel(ui, ui.nowMs()),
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
        ConnectionTone.SYNCING -> col.connecting
        ConnectionTone.WARNING -> col.amberSolid
        ConnectionTone.DISCONNECTED -> col.slateTile
    }
    val statusColor = when (model.tone) {
        ConnectionTone.CONNECTED -> col.green
        ConnectionTone.SYNCING -> col.connecting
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
                .background(col.accentTint)
                .semantics { role = Role.Button }
                .springClickable(onClick = onAction)
                .padding(horizontal = 12.dp, vertical = 10.dp),
            contentAlignment = Alignment.Center,
        ) {
            Text(
                text = model.actionLabel,
                fontSize = 14.sp,
                fontWeight = FontWeight.SemiBold,
                color = col.accent,
                maxLines = 1,
            )
        }
    }
}

@Composable
internal fun NotSyncedBannerCard(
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
                            TintedPill(
                                text = "Move",
                                onClick = { onMove(q) },
                            )
                        }
                        if (q.canQuickSend) {
                            TintedPill(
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

@Composable
internal fun CollectionLock(cat: ShelfCategory, open: Boolean = false) {
    if (!cat.locked) return
    val tint = CwTheme.colors.ink3
    if (open) LockOpenIcon(tint, Modifier.size(14.dp).semantics { contentDescription = "Unlocked" })
    else LockIcon(tint, Modifier.size(14.dp).semantics { contentDescription = "Locked" })
}

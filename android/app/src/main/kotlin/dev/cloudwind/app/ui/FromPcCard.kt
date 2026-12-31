package dev.cloudwind.app.ui

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.grid.GridCells
import androidx.compose.foundation.lazy.grid.GridItemSpan
import androidx.compose.foundation.lazy.grid.LazyVerticalGrid
import androidx.compose.foundation.lazy.grid.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.cloudwind.app.CLIP_VIDEO
import dev.cloudwind.app.DROPPED_EMPTY
import dev.cloudwind.app.FromPcAction
import dev.cloudwind.app.HomeActions
import dev.cloudwind.app.PendingOutboxDownload
import dev.cloudwind.app.PushWakeStatus
import dev.cloudwind.app.ReceivedEntry
import dev.cloudwind.app.UiState
import dev.cloudwind.app.fileClipType
import dev.cloudwind.app.formatBytes
import dev.cloudwind.core.Outbox
import dev.cloudwind.core.ShelfItem
import dev.cloudwind.core.ShelfSync

/** Shares the Clips card renderer for received items and files awaiting download. */
@Composable
fun FromPcCard(ui: UiState, a: HomeActions) {
    val col = CwTheme.colors
    val source = ui.droppedFrom
    var selectedReceivedId by remember { mutableStateOf<String?>(null) }
    var selectedPendingId by remember { mutableStateOf<String?>(null) }

    LazyVerticalGrid(
        columns = GridCells.Adaptive(150.dp),
        modifier = Modifier.fillMaxWidth(),
        contentPadding = PaddingValues(top = 4.dp, bottom = 28.dp),
        horizontalArrangement = Arrangement.spacedBy(10.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        if (ui.pendingFromPc.isEmpty() && ui.fromPc.isEmpty()) {
            item(span = { GridItemSpan(maxLineSpan) }) {
                Text(
                    text = DROPPED_EMPTY,
                    fontSize = 16.sp,
                    color = col.ink2,
                    modifier = Modifier.padding(horizontal = 4.dp, vertical = 12.dp),
                )
            }
        }
        items(ui.pendingFromPc, key = { "pending-${it.id}" }) { entry ->
            PendingCard(entry, onOpen = { selectedPendingId = entry.id }, onDownload = { a.downloadFromPc(entry) })
        }
        items(ui.fromPc, key = { "received-${it.id}" }) { entry ->
            ClipGridCard(
                item = entry.asClip(source),
                thumbPath = null,
                mediaUri = entry.uri,
                onClick = { selectedReceivedId = entry.id },
            )
        }
        if (!ui.notificationsOn) {
            item(span = { GridItemSpan(maxLineSpan) }) {
                InsetCard {
                    Row(
                        modifier = Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 6.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(12.dp),
                    ) {
                        Text(
                            text = "Notifications are off, so new items only show up here.",
                            fontSize = 13.5.sp,
                            lineHeight = 18.sp,
                            color = col.amber,
                            modifier = Modifier.weight(1f),
                        )
                        TintedPill("Turn On", onClick = a.notificationSettings)
                    }
                }
            }
        }
        item(span = { GridItemSpan(maxLineSpan) }) {
            val note = if (ui.pushWakeStatus == PushWakeStatus.NO_PLAY_SERVICES || ui.pushWakeStatus == PushWakeStatus.NOT_BUILT_IN ||
                ui.pushWakeStatus == PushWakeStatus.NOT_WORKING
            ) {
                "Received files are saved to Downloads. Open Slipstream to receive new items from your computer."
            } else {
                "Received files are saved to Downloads."
            }
            SectionFootnote(note)
        }
    }

    FromPcSheets(ui, a, selectedReceivedId, selectedPendingId) {
        selectedReceivedId = null
        selectedPendingId = null
    }
}

/** The sheet of what was chosen among the things sent to this phone. */
@Composable
internal fun FromPcSheets(ui: UiState, a: HomeActions, receivedId: String?, pendingId: String?, onDismiss: () -> Unit) {
    val source = ui.droppedFrom
    ui.fromPc.firstOrNull { it.id == receivedId }?.let { entry ->
        val actions = entry.actions
        ClipDetailSheet(
            item = entry.asClip(source),
            categories = emptyList(),
            thumbPath = null,
            mediaUri = entry.uri,
            onDismiss = onDismiss,
            onDelete = {
                onDismiss()
                a.dismissFromPc(entry)
            },
            removeLabel = "Remove from received history",
            onCopy = if (FromPcAction.COPY in actions) ({ a.copyFromPc(entry) }) else null,
            onOpen = if (FromPcAction.OPEN in actions || FromPcAction.VIEW in actions) ({ a.openFromPc(entry) }) else null,
            onShare = { a.shareFromPc(entry) },
        )
    }

    ui.pendingFromPc.firstOrNull { it.id == pendingId }?.let { entry ->
        ClipDetailSheet(
            item = entry.asClip(source),
            categories = emptyList(),
            thumbPath = null,
            onDismiss = onDismiss,
            primaryLabel = if (entry.approved) "Retry download" else "Download to phone",
            onCopy = {
                onDismiss()
                a.downloadFromPc(entry)
            },
        )
    }
}

internal fun ReceivedEntry.asClip(source: String) = ShelfItem(
    id = id,
    category = "",
    kind = when (kind) {
        Outbox.FILE -> ShelfSync.KIND_FILE
        Outbox.LINK -> ShelfSync.KIND_LINK
        else -> ShelfSync.KIND_TEXT
    },
    name = title.takeIf { kind == Outbox.FILE },
    text = text ?: title.takeUnless { kind == Outbox.FILE },
    url = text.takeIf { kind == Outbox.LINK },
    size = size,
    mime = mime,
    source = source,
    created = at * 1000L,
    updated = at * 1000L,
)

internal fun PendingOutboxDownload.asClip(source: String) = ShelfItem(
    id = id,
    category = "",
    kind = ShelfSync.KIND_FILE,
    name = name,
    size = size,
    mime = mime,
    source = source,
    created = created * 1000L,
    updated = created * 1000L,
)

/** Something large that waits on the computer until it is asked for. */
@Composable
internal fun PendingCard(entry: PendingOutboxDownload, onOpen: () -> Unit, onDownload: () -> Unit, modifier: Modifier = Modifier, small: Boolean = false) {
    val col = CwTheme.colors
    val family = remember(entry.name, entry.mime) { classifyFileFamily(entry.name, entry.mime) }
    val inset = if (small) 11.dp else 13.dp
    val glyph = Modifier.size(if (small) 26.dp else 38.dp)
    CardText {
        Column(
            modifier = modifier
                .fillMaxWidth()
                .then(if (small) Modifier.fillMaxHeight() else Modifier.height(CardHeight * cardTextScale()))
                .springClickable(pressedScale = 0.975f, onClick = onOpen)
                .clip(RoundedCornerShape(CardRadius))
                .background(col.bgCard)
                .padding(start = inset, top = inset),
        ) {
            Box(Modifier.weight(1f).fillMaxWidth().padding(end = inset), contentAlignment = Alignment.Center) {
                if (fileClipType(entry.mime, entry.name) == CLIP_VIDEO) KindIcon(CLIP_VIDEO, col.ink2, glyph)
                else FileCardGlyph(family, glyph)
            }
            Text(
                text = entry.name,
                fontSize = if (small) 12.5.sp else 14.5.sp,
                lineHeight = if (small) 16.sp else 18.5.sp,
                fontWeight = FontWeight.SemiBold,
                color = col.ink1,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.padding(end = inset),
            )
            Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                Text(
                    text = if (entry.approved) "Waiting…" else formatBytes(entry.size),
                    fontSize = if (small) 11.5.sp else 12.sp,
                    color = col.ink2,
                    maxLines = 1,
                    modifier = Modifier.weight(1f),
                )
                Box(
                    modifier = Modifier
                        .size(if (small) 40.dp else 48.dp)
                        .springClickable(pressedScale = 0.9f, onClick = onDownload)
                        .semantics(mergeDescendants = true) {
                            contentDescription = if (entry.approved) "Retry download" else "Download ${entry.name}"
                            role = Role.Button
                        },
                    contentAlignment = Alignment.Center,
                ) {
                    Box(
                        Modifier.size(if (small) 24.dp else 30.dp).clip(CircleShape).background(if (entry.approved) col.bgElevated else col.accent),
                        contentAlignment = Alignment.Center,
                    ) {
                        DownloadArrowIcon(if (entry.approved) col.ink2 else col.onAccent, Modifier.size(if (small) 12.dp else 15.dp))
                    }
                }
            }
        }
    }
}

@Composable
private fun DownloadArrowIcon(tint: Color, modifier: Modifier) {
    Canvas(modifier) {
        val s = size.minDimension / 24f
        val stroke = Stroke(2.8f * s, cap = StrokeCap.Round, join = StrokeJoin.Round)
        drawLine(tint, Offset(12f * s, 3.5f * s), Offset(12f * s, 20f * s), 2.8f * s, StrokeCap.Round)
        drawPath(
            Path().apply {
                moveTo(5f * s, 13.5f * s)
                lineTo(12f * s, 20.5f * s)
                lineTo(19f * s, 13.5f * s)
            },
            tint,
            style = stroke,
        )
    }
}

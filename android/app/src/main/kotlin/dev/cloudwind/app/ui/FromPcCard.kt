package dev.cloudwind.app.ui

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.grid.GridCells
import androidx.compose.foundation.lazy.grid.GridItemSpan
import androidx.compose.foundation.lazy.grid.LazyVerticalGrid
import androidx.compose.foundation.lazy.grid.items
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.cloudwind.app.FromPcAction
import dev.cloudwind.app.HomeActions
import dev.cloudwind.app.PendingOutboxDownload
import dev.cloudwind.app.PushWakeStatus
import dev.cloudwind.app.ReceivedEntry
import dev.cloudwind.app.UiState
import dev.cloudwind.core.Outbox
import dev.cloudwind.core.ShelfItem
import dev.cloudwind.core.ShelfSync

/** Shares the Clips card renderer for received items and files awaiting download. */
@Composable
fun FromPcCard(ui: UiState, a: HomeActions) {
    val col = CwTheme.colors
    val source = ui.pcName.ifBlank { "Computer" }
    var selectedReceivedId by remember { mutableStateOf<String?>(null) }
    var selectedPendingId by remember { mutableStateOf<String?>(null) }

    LazyVerticalGrid(
        columns = GridCells.Fixed(2),
        modifier = Modifier.fillMaxWidth(),
        contentPadding = PaddingValues(top = 4.dp, bottom = 28.dp),
        horizontalArrangement = Arrangement.spacedBy(12.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        if (ui.pendingFromPc.isEmpty() && ui.fromPc.isEmpty()) {
            item(span = { GridItemSpan(maxLineSpan) }) {
                Text(
                    text = "Things you send from your computer appear here.",
                    fontSize = 16.sp,
                    color = col.ink2,
                    modifier = Modifier.padding(horizontal = 4.dp, vertical = 12.dp),
                )
            }
        }
        items(ui.pendingFromPc, key = { "pending-${it.id}" }) { entry ->
            ClipGridCard(
                item = entry.asClip(source),
                thumbPath = null,
                onClick = { selectedPendingId = entry.id },
            )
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
                        TintedBluePill("Turn On", onClick = a.notificationSettings)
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

    ui.fromPc.firstOrNull { it.id == selectedReceivedId }?.let { entry ->
        val actions = entry.actions
        ClipDetailSheet(
            item = entry.asClip(source),
            categories = emptyList(),
            thumbPath = null,
            mediaUri = entry.uri,
            onDismiss = { selectedReceivedId = null },
            onDelete = {
                selectedReceivedId = null
                a.dismissFromPc(entry)
            },
            removeLabel = "Remove from received history",
            onCopy = if (FromPcAction.COPY in actions) ({ a.copyFromPc(entry) }) else null,
            onOpen = if (FromPcAction.OPEN in actions || FromPcAction.VIEW in actions) ({ a.openFromPc(entry) }) else null,
            onShare = { a.shareFromPc(entry) },
        )
    }

    ui.pendingFromPc.firstOrNull { it.id == selectedPendingId }?.let { entry ->
        ClipDetailSheet(
            item = entry.asClip(source),
            categories = emptyList(),
            thumbPath = null,
            onDismiss = { selectedPendingId = null },
            primaryLabel = if (entry.approved) "Retry download" else "Download to phone",
            onCopy = {
                selectedPendingId = null
                a.downloadFromPc(entry)
            },
        )
    }
}

private fun ReceivedEntry.asClip(source: String) = ShelfItem(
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

private fun PendingOutboxDownload.asClip(source: String) = ShelfItem(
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

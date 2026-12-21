package dev.cloudwind.app.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Text
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.cloudwind.app.DeviceRow
import dev.cloudwind.app.HomeActions
import dev.cloudwind.app.SendTarget
import dev.cloudwind.app.UiState
import dev.cloudwind.core.ConnectionState

@Composable
fun HomePcSheet(
    ui: UiState,
    a: HomeActions,
    onDismiss: () -> Unit,
) = BottomSheet(onDismiss) {
    HomePcSheetContent(ui, onDismiss, onDisconnect = {
        onDismiss()
        a.unpair()
    })
}

/** One of the user's devices: its state, and leaving or removing it. */
@Composable
fun DeviceSheet(device: DeviceRow, cloud: Boolean, onDismiss: () -> Unit, onRemove: () -> Unit) = BottomSheet(onDismiss) {
    DeviceSheetContent(device, cloud, onDismiss) {
        onDismiss()
        onRemove()
    }
}

/** Asks which computer gets a Quick Send when several can be reached. */
@Composable
internal fun SendTargetSheet(computers: List<SendTarget>, onPick: (SendTarget) -> Unit, onDismiss: () -> Unit) = BottomSheet(onDismiss) {
    SendTargetList(computers, onPick)
}

@Composable
internal fun SendTargetList(computers: List<SendTarget>, onPick: (SendTarget) -> Unit) {
    val col = CwTheme.colors
    Text("Send to", fontSize = 20.sp, fontWeight = FontWeight.Bold, color = col.ink1)
    InsetCard(modifier = Modifier.heightIn(max = 280.dp), containerColor = col.sheetSurface) {
        Column(Modifier.verticalScroll(rememberScrollState())) {
            computers.forEachIndexed { idx, computer ->
                if (idx > 0) Hairline(indent = 50.dp)
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(52.dp)
                        .clickable { onPick(computer) }
                        .padding(horizontal = 16.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(14.dp),
                ) {
                    PcTileIcon(col.ink2, Modifier.size(20.dp))
                    Text(
                        text = computer.name,
                        fontSize = 16.sp,
                        color = col.ink1,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f),
                    )
                    ChevronIcon(col.ink3, Modifier.size(12.dp))
                }
            }
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun BottomSheet(onDismiss: () -> Unit, content: @Composable ColumnScope.() -> Unit) {
    val col = CwTheme.colors
    val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)

    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = sheetState,
        containerColor = col.sheetBg,
        shape = RoundedCornerShape(topStart = 32.dp, topEnd = 32.dp),
        dragHandle = {
            Box(
                Modifier
                    .padding(top = 10.dp, bottom = 6.dp)
                    .size(width = 36.dp, height = 5.dp)
                    .clip(CircleShape)
                    .background(col.ink3),
            )
        },
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .navigationBarsPadding()
                .padding(start = 20.dp, end = 20.dp, top = 4.dp, bottom = 28.dp),
            verticalArrangement = Arrangement.spacedBy(18.dp),
            content = content,
        )
    }
}

@Composable
private fun CenteredSheetHeader(
    title: String,
    subtitle: String? = null,
    icon: (@Composable () -> Unit)? = null,
) {
    val col = CwTheme.colors
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .padding(horizontal = 8.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        if (icon != null) {
            icon()
            Spacer(Modifier.height(14.dp))
        }
        Text(
            text = title,
            fontSize = 22.sp,
            fontWeight = FontWeight.Bold,
            letterSpacing = (-0.5).sp,
            color = col.ink1,
            textAlign = TextAlign.Center,
        )
        if (!subtitle.isNullOrBlank()) {
            Spacer(Modifier.height(6.dp))
            Text(
                text = subtitle,
                fontSize = 15.sp,
                lineHeight = 20.5.sp,
                color = col.ink2,
                textAlign = TextAlign.Center,
            )
        }
    }
}

@Composable
private fun SheetIconBadge(color: Color, content: @Composable () -> Unit) {
    Box(
        modifier = Modifier
            .size(60.dp)
            .clip(RoundedCornerShape(16.dp))
            .background(color),
        contentAlignment = Alignment.Center,
    ) {
        content()
    }
}

@Composable
private fun HomePcSheetContent(
    ui: UiState,
    onDismiss: () -> Unit,
    onDisconnect: () -> Unit,
) {
    val col = CwTheme.colors
    var confirmDisconnect by remember { mutableStateOf(false) }
    val statusSub = when (ui.connectionState) {
        ConnectionState.CONNECTED -> "Online on Home Network"
        ConnectionState.CONNECTING -> "Connecting on Home Network…"
        ConnectionState.OFFLINE -> "Offline on Home Network"
        ConnectionState.NEEDS_PAIRING -> "Needs Pairing"
    }

    val pcTitle = ui.pcName.ifBlank { "Home PC" }
    CenteredSheetHeader(
        title = pcTitle,
        subtitle = statusSub,
        icon = { SheetIconBadge(col.slateTile) { PcTileIcon(Color.White, Modifier.size(30.dp)) } },
    )

    InsetCard(containerColor = col.sheetSurface) {
        if (!ui.pcHost.isNullOrBlank()) {
            SheetKvRow("Address", ui.pcHost)
        }
    }

    if (confirmDisconnect) {
        Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Text(
                text = "You can pair again from the Devices page on your PC.",
                fontSize = 13.5.sp,
                lineHeight = 18.5.sp,
                color = col.ink2,
                textAlign = TextAlign.Center,
                modifier = Modifier.padding(horizontal = 8.dp),
            )
            SheetFullButton(text = "Confirm Disconnect", onClick = onDisconnect, bg = col.redTint, fg = col.red)
            SheetFullButton(text = "Cancel", onClick = { confirmDisconnect = false }, bg = col.fillSecondary, fg = col.ink1)
        }
    } else {
        Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(10.dp)) {
            SheetFullButton(
                text = "Disconnect This Phone",
                onClick = { confirmDisconnect = true },
                bg = col.sheetSurface,
                fg = col.red,
            )
            SheetFullButton(text = "Done", onClick = onDismiss, bg = col.fillSecondary, fg = col.ink1)
        }
    }
}

@Composable
private fun DeviceSheetContent(device: DeviceRow, cloud: Boolean, onDismiss: () -> Unit, onRemove: () -> Unit) {
    val col = CwTheme.colors
    var confirm by remember { mutableStateOf(false) }
    CenteredSheetHeader(
        title = device.name,
        subtitle = device.stateText,
        icon = {
            SheetIconBadge(col.slateTile) {
                if (device.computer) PcTileIcon(Color.White, Modifier.size(30.dp)) else PhoneTileIcon(Color.White, Modifier.size(30.dp))
            }
        },
    )
    if (confirm) {
        Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Text(
                text = if (device.thisPhone) {
                    "This phone stops sharing collections with your devices. Your collections stay on it, and you can join again by scanning the code on any of your computers."
                } else {
                    "${device.name} stops sharing collections with your devices. What it already has stays on it."
                },
                fontSize = 13.5.sp,
                lineHeight = 18.5.sp,
                color = col.ink2,
                textAlign = TextAlign.Center,
                modifier = Modifier.padding(horizontal = 8.dp),
            )
            if (cloud && !device.thisPhone) {
                // Nothing here can end what Google has granted to a device that never comes online again.
                Text(
                    text = "If it's lost, it may still be signed in to your Google Drive. You can end that in your Google account, which signs out all your devices.",
                    fontSize = 13.5.sp,
                    lineHeight = 18.5.sp,
                    color = col.ink2,
                    textAlign = TextAlign.Center,
                    modifier = Modifier.padding(horizontal = 8.dp),
                )
                val links = LocalUriHandler.current
                SheetFullButton(
                    text = "Open Google Account",
                    onClick = { runCatching { links.openUri("https://myaccount.google.com/connections") } },
                    bg = col.sheetSurface,
                    fg = col.blue,
                )
            }
            SheetFullButton(text = if (device.thisPhone) "Leave" else "Remove", onClick = onRemove, bg = col.redTint, fg = col.red)
            SheetFullButton(text = "Cancel", onClick = { confirm = false }, bg = col.fillSecondary, fg = col.ink1)
        }
    } else {
        Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(10.dp)) {
            SheetFullButton(
                text = if (device.thisPhone) "Leave Your Devices" else "Remove From Your Devices",
                onClick = { confirm = true },
                bg = col.sheetSurface,
                fg = col.red,
            )
            SheetFullButton(text = "Done", onClick = onDismiss, bg = col.fillSecondary, fg = col.ink1)
        }
    }
}

@Composable
private fun SheetKvRow(key: String, value: String) {
    val col = CwTheme.colors
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .height(48.dp)
            .padding(horizontal = 16.dp),
        horizontalArrangement = Arrangement.SpaceBetween,
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(key, fontSize = 16.sp, color = col.ink1)
        Spacer(Modifier.width(12.dp))
        Text(
            text = value,
            fontSize = 15.5.sp,
            color = col.ink2,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
    }
}

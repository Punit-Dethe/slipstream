package dev.cloudwind.app.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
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
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.OutlinedTextFieldDefaults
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
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.toggleableState
import androidx.compose.ui.state.ToggleableState
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.cloudwind.app.BuildConfig
import dev.cloudwind.app.DeviceRow
import dev.cloudwind.app.PushWakeStatus
import dev.cloudwind.app.UiState
import dev.cloudwind.core.ConnectionState

internal fun pushWakeSettingsFootnote(status: PushWakeStatus, problem: String? = null): String = when (status) {
    PushWakeStatus.AVAILABLE ->
        "Transfers from your PC wake Slipstream briefly and stop when done. Nothing runs while idle."
    PushWakeStatus.SETTING_UP ->
        "Push wake is being set up. Until it's ready, open Slipstream on home Wi-Fi to receive transfers from your PC."
    PushWakeStatus.NOT_WORKING ->
        "Push wake isn't working${problem?.let { ": $it" } ?: ""}. Open Slipstream on home Wi-Fi to receive transfers from your PC."
    PushWakeStatus.NOTIFICATIONS_OFF ->
        "Notifications are off. Turn them on to receive transfers while Slipstream is closed, or open the app to receive."
    PushWakeStatus.NO_PLAY_SERVICES ->
        "Push wake isn't available without Google Play services. Open Slipstream on home Wi-Fi to receive transfers from your PC."
    PushWakeStatus.NOT_BUILT_IN ->
        "Push wake isn't enabled in this build. Open Slipstream on home Wi-Fi to receive transfers from your PC."
}

/**
 * Clipboard-first Settings screen:
 *  - Device name (sent on every LAN request as X-Cloudwind-Device-Name)
 *  - Your devices (or the one paired PC) & sync trigger
 *  - Notifications
 *  - Appearance (Dark / Light)
 *  - About
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun SettingsScreen(
    ui: UiState,
    onBack: () -> Unit,
    onSetDeviceName: (String) -> Unit,
    onSyncNow: () -> Unit,
    onOpenHomePc: () -> Unit,
    onOpenNotifications: () -> Unit,
    onSetInstantReceive: (Boolean) -> Unit = {},
    onSetRetentionDays: (Int) -> Unit = {},
    onOpenDevice: (DeviceRow) -> Unit = {},
    cloud: CloudActions = CloudActions(),
) {
    val col = CwTheme.colors
    var editingName by remember { mutableStateOf(false) }
    var editingRetention by remember { mutableStateOf(false) }
    val nowMs = if (ui.nowSecs > 0L) ui.nowSecs * 1000L else System.currentTimeMillis()

    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(col.bgApp)
            .statusBarsPadding()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 16.dp)
            .navigationBarsPadding(),
        verticalArrangement = Arrangement.spacedBy(22.dp),
    ) {
        Column(verticalArrangement = Arrangement.spacedBy(16.dp)) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(top = 4.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Box(
                    modifier = Modifier
                        .size(48.dp)
                        .semantics(mergeDescendants = true) {
                            contentDescription = "Back"
                            role = Role.Button
                        }
                        .springClickable(onClick = onBack),
                    contentAlignment = Alignment.CenterStart,
                ) {
                    Box(
                        modifier = Modifier
                            .size(36.dp)
                            .clip(CircleShape)
                            .background(col.pillBg)
                            .border(0.5.dp, col.cardBorder, CircleShape),
                        contentAlignment = Alignment.Center,
                    ) {
                        BackArrowIcon(col.ink1, Modifier.size(16.dp))
                    }
                }
            }

            Text(
                text = "Settings",
                fontSize = 32.sp,
                fontWeight = FontWeight.Bold,
                letterSpacing = (-1.0).sp,
                color = col.ink1,
            )
        }

        // ---- Device Name ----
        Column(verticalArrangement = Arrangement.spacedBy(7.dp)) {
            SectionLabel("This Phone")
            InsetCard {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 54.dp)
                        .clickable { editingName = true }
                        .padding(horizontal = 16.dp, vertical = 12.dp),
                    horizontalArrangement = Arrangement.spacedBy(12.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text("Device Name", fontSize = 16.sp, color = col.ink1)
                    Row(
                        modifier = Modifier.weight(1f),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp, Alignment.End),
                    ) {
                        Text(
                            text = ui.deviceName.ifBlank { "Android Phone" },
                            fontSize = 15.5.sp,
                            color = col.ink2,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            modifier = Modifier.weight(1f, fill = false),
                        )
                        ChevronIcon(col.ink3, Modifier.size(12.dp))
                    }
                }
            }
        }

        // ---- Your devices, or the paired computer ----
        Column(verticalArrangement = Arrangement.spacedBy(7.dp)) {
            SectionLabel(if (ui.devices.isEmpty()) "Your Computer" else "Your Devices")
            val alone = ui.devices.isNotEmpty() && ui.devices.none { it.computer }
            InsetCard {
                if (ui.devices.isEmpty()) PairedPcRow(ui, onOpenHomePc) else DeviceRows(ui.devices, onOpenDevice)
                Hairline(indent = 58.dp)
                if (alone) ActionRow("Scan a Computer's Code", col.blue, !ui.busy, cloud.scan) else
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 54.dp)
                        .clickable(enabled = !ui.busy, onClick = onSyncNow)
                        .padding(start = 58.dp, end = 16.dp, top = 12.dp, bottom = 12.dp),
                    horizontalArrangement = Arrangement.spacedBy(12.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(
                        text = "Sync Now",
                        fontSize = 16.sp,
                        color = if (!ui.busy) col.blue else col.blue.copy(alpha = 0.42f),
                        modifier = Modifier.weight(1f),
                    )
                    val syncInfo = when {
                        ui.shelfUnsupported -> "Update computer"
                        ui.shelfPendingCount > 0 -> "${ui.shelfPendingCount} queued"
                        ui.shelfLastSyncedAtMs > 0L -> relativeTimeAgo(ui.shelfLastSyncedAtMs, nowMs)
                        else -> ""
                    }
                    if (syncInfo.isNotEmpty()) {
                        Text(syncInfo, fontSize = 15.5.sp, color = col.ink2)
                    }
                }
            }
        }

        // Each device signs in to Google Drive itself, also one that joined by QR code.
        CloudBackupSection(
            ui.cloud, cloud,
            otherDevices = when {
                ui.devices.any { it.computer && !it.thisPhone } -> "your computer"
                ui.devices.any { !it.thisPhone } -> "your other devices"
                else -> null
            },
        )

        // ---- Backup Copy (Restore from a copy, docs/ACCOUNT_AND_ALL.md §3) ----
        Column(verticalArrangement = Arrangement.spacedBy(7.dp)) {
            SectionLabel("Backup Copy")
            val canRestore = ui.cloud.email == null && !ui.cloud.busy
            InsetCard {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 54.dp)
                        .clickable(enabled = canRestore, onClick = cloud.restoreFromCopy)
                        .padding(horizontal = 16.dp, vertical = 12.dp),
                    horizontalArrangement = Arrangement.spacedBy(12.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(
                        text = "Restore from a copy",
                        fontSize = 16.sp,
                        color = if (canRestore) col.blue else col.blue.copy(alpha = 0.42f),
                        modifier = Modifier.weight(1f),
                    )
                    ChevronIcon(col.ink3, Modifier.size(12.dp))
                }
            }
            SectionFootnote(
                if (canRestore) "Replaces this phone's All, collections, and files with a saved copy."
                else "Sign out first to restore from a saved copy.",
            )
        }

        // ---- Notifications & Theme ----
        Column(verticalArrangement = Arrangement.spacedBy(7.dp)) {
            SectionLabel("Preferences")
            InsetCard {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 54.dp)
                        .clickable { editingRetention = true }
                        .padding(horizontal = 16.dp, vertical = 12.dp),
                    horizontalArrangement = Arrangement.spacedBy(12.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text("Keep All History", fontSize = 16.sp, color = col.ink1, modifier = Modifier.weight(1f))
                    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                        Text(
                            text = retentionLabel(ui.allRetentionDays),
                            fontSize = 15.5.sp,
                            color = col.ink2,
                        )
                        ChevronIcon(col.ink3, Modifier.size(12.dp))
                    }
                }
                Hairline()
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 54.dp)
                        .clickable(onClick = onOpenNotifications)
                        .padding(horizontal = 16.dp, vertical = 12.dp),
                    horizontalArrangement = Arrangement.spacedBy(12.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text("Notifications", fontSize = 16.sp, color = col.ink1, modifier = Modifier.weight(1f))
                    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                        Text(
                            text = if (ui.notificationsOn) "On" else "Off",
                            fontSize = 15.5.sp,
                            color = if (ui.notificationsOn) col.ink2 else col.amber,
                        )
                        ChevronIcon(col.ink3, Modifier.size(12.dp))
                    }
                }
                Hairline()
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 54.dp)
                        .semantics(mergeDescendants = true) {
                            role = Role.Switch
                            toggleableState = ToggleableState(ui.instantReceiveEnabled)
                        }
                        .clickable { onSetInstantReceive(!ui.instantReceiveEnabled) }
                        .padding(horizontal = 16.dp, vertical = 10.dp),
                    horizontalArrangement = Arrangement.spacedBy(12.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text("Instant Receive (Wi-Fi)", fontSize = 16.sp, color = col.ink1, modifier = Modifier.weight(1f))
                    AppleSwitch(
                        checked = ui.instantReceiveEnabled,
                        onCheckedChange = onSetInstantReceive,
                    )
                }
                Hairline()
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 54.dp)
                        .padding(horizontal = 16.dp, vertical = 12.dp),
                    horizontalArrangement = Arrangement.spacedBy(12.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text("Theme", fontSize = 16.sp, color = col.ink1, modifier = Modifier.weight(1f))
                    Text("Dark", fontSize = 15.5.sp, color = col.ink2)
                }
            }
        }

        // ---- About ----
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(vertical = 8.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            Text(
                text = "Slipstream ${BuildConfig.VERSION_NAME}",
                fontSize = 13.5.sp,
                fontWeight = FontWeight.Medium,
                color = col.ink2,
                textAlign = TextAlign.Center,
            )
        }
    }

    if (editingName) {
        var draft by remember(ui.deviceName) { mutableStateOf(ui.deviceName) }
        ModalBottomSheet(
            onDismissRequest = { editingName = false },
            sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true),
            containerColor = col.sheetBg,
            shape = RoundedCornerShape(topStart = 28.dp, topEnd = 28.dp),
            dragHandle = { SheetDragHandle() },
        ) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .navigationBarsPadding()
                    .padding(horizontal = 20.dp, vertical = 12.dp),
                verticalArrangement = Arrangement.spacedBy(14.dp),
            ) {
                Text("Device Name", fontSize = 20.sp, fontWeight = FontWeight.Bold, color = col.ink1)
                OutlinedTextField(
                    value = draft,
                    onValueChange = { draft = it },
                    singleLine = true,
                    placeholder = { Text("Phone name", color = col.ink3) },
                    modifier = Modifier.fillMaxWidth(),
                    shape = RoundedCornerShape(14.dp),
                    colors = OutlinedTextFieldDefaults.colors(
                        focusedBorderColor = col.blue,
                        unfocusedBorderColor = col.hairline,
                        focusedTextColor = col.ink1,
                        unfocusedTextColor = col.ink1,
                    ),
                )
                SheetFullButton(
                    text = "Save",
                    onClick = {
                        onSetDeviceName(draft)
                        editingName = false
                    },
                )
                Spacer(Modifier.height(10.dp))
            }
        }
    }

    if (editingRetention) {
        ModalBottomSheet(
            onDismissRequest = { editingRetention = false },
            sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true),
            containerColor = col.sheetBg,
            shape = RoundedCornerShape(topStart = 28.dp, topEnd = 28.dp),
            dragHandle = { SheetDragHandle() },
        ) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .navigationBarsPadding()
                    .padding(horizontal = 20.dp, vertical = 12.dp),
                verticalArrangement = Arrangement.spacedBy(14.dp),
            ) {
                Text("Keep All History", fontSize = 20.sp, fontWeight = FontWeight.Bold, color = col.ink1)
                InsetCard(containerColor = col.sheetSurface) {
                    RETENTION_OPTIONS.forEachIndexed { idx, days ->
                        if (idx > 0) Hairline()
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .heightIn(min = 52.dp)
                                .clickable {
                                    onSetRetentionDays(days)
                                    editingRetention = false
                                }
                                .padding(horizontal = 16.dp, vertical = 12.dp),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Text(retentionLabel(days), fontSize = 16.sp, color = col.ink1, modifier = Modifier.weight(1f))
                            if (ui.allRetentionDays == days) CheckSmallIcon(col.blue, Modifier.size(14.dp))
                        }
                    }
                }
                SectionFootnote("Only clears old items from All on this phone. Items in collections and on your other devices are never removed.")
                Spacer(Modifier.height(10.dp))
            }
        }
    }
}

private val RETENTION_OPTIONS = listOf(7, 30, 90, 0)

internal fun retentionLabel(days: Int): String = when {
    days <= 0 -> "Forever"
    days == 1 -> "1 day"
    else -> "$days days"
}

@Composable
private fun DeviceRows(devices: List<DeviceRow>, onOpen: (DeviceRow) -> Unit) {
    val col = CwTheme.colors
    devices.forEachIndexed { idx, device ->
        if (idx > 0) Hairline(indent = 58.dp)
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(min = 54.dp)
                .clickable { onOpen(device) }
                .padding(horizontal = 16.dp, vertical = 10.dp),
            horizontalArrangement = Arrangement.spacedBy(12.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            IosIconTile(col.slateTile) { if (device.computer) PcTileIcon(Color.White) else PhoneTileIcon(Color.White) }
            Text(
                text = device.name,
                fontSize = 16.sp,
                color = col.ink1,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f),
            )
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                Text(
                    text = device.stateText,
                    fontSize = 15.5.sp,
                    color = if (device.online) col.green else col.ink2,
                )
                ChevronIcon(col.ink3, Modifier.size(12.dp))
            }
        }
    }
}

@Composable
private fun PairedPcRow(ui: UiState, onOpenHomePc: () -> Unit) {
    val col = CwTheme.colors
    val connState = ui.connectionState
    val pcState = when (connState) {
        ConnectionState.CONNECTED -> "Online"
        ConnectionState.CONNECTING -> "Connecting…"
        ConnectionState.OFFLINE -> "Offline"
        ConnectionState.NEEDS_PAIRING -> "Needs pairing"
    }
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = 54.dp)
            .clickable(onClick = onOpenHomePc)
            .padding(horizontal = 16.dp, vertical = 10.dp),
        horizontalArrangement = Arrangement.spacedBy(12.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Row(
            modifier = Modifier.weight(1f),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            IosIconTile(col.slateTile) { PcTileIcon(Color.White) }
            Text(
                text = ui.pcName.ifBlank { "Paired Computer" },
                fontSize = 16.sp,
                color = col.ink1,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
            Text(
                text = if (connState == ConnectionState.CONNECTED && !ui.pcHost.isNullOrBlank()) ui.pcHost else pcState,
                fontSize = 15.5.sp,
                color = when (connState) {
                    ConnectionState.CONNECTED -> col.green
                    ConnectionState.CONNECTING -> col.blue
                    else -> col.ink2
                },
            )
            ChevronIcon(col.ink3, Modifier.size(12.dp))
        }
    }
}

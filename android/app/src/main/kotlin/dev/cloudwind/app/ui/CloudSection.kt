package dev.cloudwind.app.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.cloudwind.app.CloudState

/** What the user can do with the cloud backup. */
data class CloudActions(
    val signIn: () -> Unit = {},
    val switchAccount: () -> Unit = {},
    val syncNow: () -> Unit = {},
    val signOut: () -> Unit = {},
    val scan: () -> Unit = {},
    val restoreFromCopy: () -> Unit = {},
)

internal const val NOT_ENCRYPTED = "Your files are stored in your Google Drive without additional encryption from Slipstream."

private fun isCalmCloudStatus(status: String): Boolean =
    status.isEmpty() || status == "Up to date" || status == "Syncing…" || "waiting for" in status

@Composable
internal fun CloudBackupSection(cloud: CloudState, actions: CloudActions, otherDevices: String? = null) {
    val col = CwTheme.colors
    Column(verticalArrangement = Arrangement.spacedBy(7.dp)) {
        SectionLabel("Cloud Backup")
        if (cloud.email == null) {
            if (cloud.missing != null) return SectionFootnote(cloud.missing)
            InsetCard {
                CloudRow(
                    title = if (cloud.busy) "Signing in…" else "Sign in with Google",
                    status = cloud.status,
                    titleColor = if (cloud.busy) col.ink2 else col.blue,
                    statusColor = col.amber,
                    enabled = !cloud.busy,
                    onClick = actions.signIn,
                )
            }
            SectionFootnote(
                if (otherDevices != null) "Sign in with the same Google account as $otherDevices to keep your collections in sync away from home. $NOT_ENCRYPTED"
                else "Back up your collections and keep them in sync away from home. $NOT_ENCRYPTED",
            )
            return
        }
        InsetCard {
            // The button below says it already.
            val shownStatus = cloud.status.takeIf { it != "Sign in again" }.orEmpty()
            val warn = cloud.signInAgain || !isCalmCloudStatus(shownStatus)
            CloudRow(cloud.email, shownStatus, col.ink1, if (warn) col.amber else col.ink2)
            Hairline(indent = 58.dp)
            val syncing = cloud.status == "Syncing…"
            if (cloud.signInAgain) ActionRow(if (cloud.busy) "Signing in…" else "Sign In Again", col.blue, !cloud.busy, actions.signIn)
            else ActionRow("Sync Now", col.blue, !syncing && !cloud.busy, actions.syncNow)
            Hairline(indent = 58.dp)
            ActionRow("Switch Account", col.blue, !cloud.busy, actions.switchAccount)
            Hairline(indent = 58.dp)
            ActionRow("Sign Out", col.red, !cloud.busy, actions.signOut)
        }
        SectionFootnote("$NOT_ENCRYPTED Signing out lets you keep or delete the backup in Google Drive.")
    }
}

@Composable
private fun CloudRow(title: String, status: String, titleColor: Color, statusColor: Color, enabled: Boolean = false, onClick: () -> Unit = {}) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = 54.dp)
            .clickable(enabled = enabled, onClick = onClick)
            .padding(horizontal = 16.dp, vertical = 11.dp),
        horizontalArrangement = Arrangement.spacedBy(12.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        IosIconTile(CwTheme.colors.blue) { CloudIcon(Color.White) }
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
            Text(title, fontSize = 16.sp, color = titleColor, maxLines = 1, overflow = TextOverflow.Ellipsis)
            if (status.isNotEmpty()) Text(status, fontSize = 13.sp, lineHeight = 17.5.sp, color = statusColor)
        }
    }
}

@Composable
internal fun ActionRow(text: String, color: Color, enabled: Boolean, onClick: () -> Unit) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = 54.dp)
            .clickable(enabled = enabled, onClick = onClick)
            .padding(start = 58.dp, end = 16.dp, top = 12.dp, bottom = 12.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(text, fontSize = 16.sp, color = if (enabled) color else color.copy(alpha = 0.42f))
    }
}

/** The file of this item is not on the phone and loads from the cloud when it is opened. */
@Composable
internal fun InCloudMark(
    modifier: Modifier = Modifier,
    onMedia: Boolean = false,
) {
    val useDarkPlate = CwTheme.colors.isDark || onMedia
    val bg = if (useDarkPlate) Color(0x80000000) else Color(0xEBFFFFFF)
    val tint = if (useDarkPlate) Color(0xEBFFFFFF) else Color(0xFF3C4452)
    Box(
        modifier = modifier
            .size(22.dp)
            .clip(CircleShape)
            .background(bg)
            .then(if (!useDarkPlate) Modifier.border(0.5.dp, Color(0x22000000), CircleShape) else Modifier)
            .semantics { contentDescription = "In Google Drive" },
        contentAlignment = Alignment.Center,
    ) {
        CloudIcon(tint, Modifier.size(13.dp))
    }
}

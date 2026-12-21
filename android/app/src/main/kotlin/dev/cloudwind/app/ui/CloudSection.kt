package dev.cloudwind.app.ui

import androidx.compose.foundation.background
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
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.cloudwind.app.CloudState
import dev.cloudwind.core.DeviceCard
import dev.cloudwind.core.DeviceDecision

/** What the user can do with the cloud backup and with computers they have not added yet. */
data class CloudActions(
    val signIn: () -> Unit = {},
    val syncNow: () -> Unit = {},
    val signOut: () -> Unit = {},
    val decide: (DeviceCard, DeviceDecision) -> Unit = { _, _ -> },
    val scan: () -> Unit = {},
)

internal const val NOT_ENCRYPTED = "Your files are stored in your Google Drive without additional encryption from Slipstream."

@Composable
internal fun CloudBackupSection(cloud: CloudState, actions: CloudActions) {
    val col = CwTheme.colors
    Column(verticalArrangement = Arrangement.spacedBy(7.dp)) {
        SectionLabel("Cloud Backup")
        if (cloud.email == null) {
            if (cloud.missing != null) return SectionFootnote(cloud.missing)
            InsetCard {
                CloudRow(if (cloud.busy) "Signing in…" else "Sign in with Google", cloud.status, col.blue, col.amber, enabled = !cloud.busy, onClick = actions.signIn)
            }
            SectionFootnote("Back up your collections and keep them in sync away from home. $NOT_ENCRYPTED")
            return
        }
        InsetCard {
            // The button below says it already.
            CloudRow(cloud.email, cloud.status.takeIf { it != "Sign in again" }.orEmpty(), col.ink1, if (cloud.signInAgain) col.amber else col.ink2)
            Hairline(indent = 58.dp)
            val syncing = cloud.status == "Syncing…"
            if (cloud.signInAgain) ActionRow(if (cloud.busy) "Signing in…" else "Sign In Again", col.blue, !cloud.busy, actions.signIn)
            else ActionRow("Sync Now", col.blue, !syncing && !cloud.busy, actions.syncNow)
            Hairline(indent = 58.dp)
            ActionRow("Sign Out", col.red, !cloud.busy, actions.signOut)
        }
        SectionFootnote("$NOT_ENCRYPTED Your backup stays there when you sign out.")
    }
}

@Composable
private fun CloudRow(title: String, status: String, titleColor: Color, statusColor: Color, enabled: Boolean = false, onClick: () -> Unit = {}) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = 54.dp)
            .clickable(enabled = enabled, onClick = onClick)
            .padding(horizontal = 16.dp, vertical = 9.dp),
        horizontalArrangement = Arrangement.spacedBy(12.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        IosIconTile(CwTheme.colors.blue) { CloudIcon(Color.White) }
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
            Text(title, fontSize = 16.sp, color = titleColor, maxLines = 1, overflow = TextOverflow.Ellipsis)
            if (status.isNotEmpty()) Text(status, fontSize = 13.sp, lineHeight = 17.sp, color = statusColor)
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
            .padding(start = 58.dp, end = 16.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(text, fontSize = 16.sp, color = if (enabled) color else CwTheme.colors.ink3)
    }
}

/** Computers that signed in to the same account: whether they belong to the user's devices. */
@Composable
internal fun DeviceQuestion(device: DeviceCard, onDecide: (DeviceCard, DeviceDecision) -> Unit) {
    val col = CwTheme.colors
    InsetCard {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(16.dp),
            horizontalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            IosIconTile(col.blue) { PcTileIcon(Color.White) }
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                Text(
                    text = if (device.waiting) "Waiting for you to confirm on ${device.name}" else "Add ${device.name} to your devices?",
                    fontSize = 15.5.sp,
                    lineHeight = 20.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = col.ink1,
                )
                val details = listOfNotNull(
                    "${device.name} already added this phone.".takeIf { device.alreadyAdded && !device.waiting },
                    "It brings: ${device.brings.joinToString(", ")}.".takeIf { device.brings.isNotEmpty() },
                    "Both screens show ${device.check}",
                )
                for (line in details) Text(line, fontSize = 13.5.sp, lineHeight = 18.sp, color = col.ink2)
                if (!device.waiting) Row(
                    modifier = Modifier.padding(top = 8.dp),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    QuestionButton("Add", col.blue, Color.White) { onDecide(device, DeviceDecision.ADD) }
                    val quiet = col.ink1.copy(alpha = 0.1f)
                    QuestionButton("Not now", quiet, col.ink1) { onDecide(device, DeviceDecision.NOT_NOW) }
                    QuestionButton("Ignore", quiet, col.ink1) { onDecide(device, DeviceDecision.IGNORE) }
                }
            }
        }
    }
}

@Composable
private fun QuestionButton(text: String, bg: Color, fg: Color, onClick: () -> Unit) {
    Box(
        modifier = Modifier
            .heightIn(min = 36.dp)
            .clip(CircleShape)
            .background(bg)
            .springClickable(onClick = onClick)
            .padding(horizontal = 16.dp, vertical = 8.dp),
        contentAlignment = Alignment.Center,
    ) {
        Text(text, fontSize = 14.sp, fontWeight = FontWeight.SemiBold, color = fg, maxLines = 1)
    }
}

/** The file of this item is not on the phone and loads from the cloud when it is opened. */
@Composable
internal fun InCloudMark(modifier: Modifier = Modifier) {
    Box(
        modifier = modifier
            .size(22.dp)
            .clip(CircleShape)
            .background(Color(0x66000000))
            .semantics { contentDescription = "In Google Drive" },
        contentAlignment = Alignment.Center,
    ) {
        CloudIcon(Color(0xD9FFFFFF), Modifier.size(13.dp))
    }
}

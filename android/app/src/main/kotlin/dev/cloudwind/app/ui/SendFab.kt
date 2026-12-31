package dev.cloudwind.app.ui

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Text
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.shadow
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
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.cloudwind.app.SendNaming
import dev.cloudwind.app.formatBytes

/** Bottom clearance added to scrollable lists when a bottom-right FAB is overlaid. */
val FabScrollClearance = 100.dp

/** Quick Send, within reach of the thumb on the home page. */
@Composable
fun SendToPcFab(
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    SlipstreamFab(
        contentDescription = "Quick Send, send files to computer",
        onClick = onClick,
        modifier = modifier,
        label = "Quick Send",
    ) {
        SendPlaneIcon(tint = CwTheme.colors.onAccent, modifier = Modifier.size(21.dp))
    }
}

/** Matching circular "+" FAB fixed at the bottom-right of a category/collection screen (P2). */
@Composable
fun AddToCategoryFab(
    categoryName: String?,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val label = categoryName?.trim()?.takeIf { it.isNotEmpty() }?.let { "Add files to $it" }
        ?: "Add files to collection"
    SlipstreamFab(
        contentDescription = label,
        onClick = onClick,
        modifier = modifier,
    ) {
        PlusIcon(tint = CwTheme.colors.onAccent, modifier = Modifier.size(26.dp))
    }
}

@Composable
private fun SlipstreamFab(
    contentDescription: String,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    label: String? = null,
    icon: @Composable () -> Unit,
) {
    val col = CwTheme.colors
    Row(
        modifier = modifier
            .navigationBarsPadding()
            .padding(end = 16.dp, bottom = 16.dp)
            .then(if (label == null) Modifier.size(60.dp) else Modifier.heightIn(min = 56.dp))
            .shadow(
                elevation = 8.dp,
                shape = CircleShape,
                ambientColor = Color(0x40000000),
                spotColor = Color(0x59000000),
            )
            .clip(CircleShape)
            .background(col.accent)
            .semantics(mergeDescendants = true) {
                this.contentDescription = contentDescription
                role = Role.Button
            }
            .springClickable(pressedScale = 0.95f, onClick = onClick)
            .then(if (label != null) Modifier.padding(start = 20.dp, end = 24.dp) else Modifier),
        horizontalArrangement = Arrangement.spacedBy(10.dp, Alignment.CenterHorizontally),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        icon()
        if (label != null) Text(label, fontSize = 16.sp, fontWeight = FontWeight.SemiBold, color = col.onAccent, maxLines = 1)
    }
}

@Composable
private fun SendPlaneIcon(tint: Color, modifier: Modifier = Modifier.size(24.dp)) {
    Canvas(modifier) {
        val s = size.minDimension / 24f
        val stroke = Stroke(width = 2.15f * s, cap = StrokeCap.Round, join = StrokeJoin.Round)
        val plane = Path().apply {
            moveTo(20.2f * s, 3.8f * s)
            lineTo(3.6f * s, 10.4f * s)
            lineTo(10.7f * s, 13.3f * s)
            lineTo(13.6f * s, 20.4f * s)
            close()
        }
        drawPath(plane, tint, style = stroke)
        drawLine(
            color = tint,
            start = Offset(10.7f * s, 13.3f * s),
            end = Offset(20.2f * s, 3.8f * s),
            strokeWidth = 2.0f * s,
            cap = StrokeCap.Round,
        )
    }
}

/**
 * Shown when the user picks a >50 MB file inside a category, matching the Share sheet's
 * one-tap "Quick Send to PC instead" flow.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun CategoryFileTooLargeSheet(
    fileName: String,
    sizeBytes: Long,
    onQuickSendInstead: () -> Unit,
    onDismiss: () -> Unit,
) {
    val col = CwTheme.colors
    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true),
        containerColor = col.sheetBg,
        shape = RoundedCornerShape(topStart = 28.dp, topEnd = 28.dp),
        dragHandle = { SheetDragHandle() },
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .navigationBarsPadding()
                .padding(start = 20.dp, end = 20.dp, top = 6.dp, bottom = 24.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            Text(
                text = "Too large for a collection",
                fontSize = 19.sp,
                fontWeight = FontWeight.SemiBold,
                color = col.amber,
            )
            Text(
                text = "“${SendNaming.shortDisplayName(fileName, 34)}” (${formatBytes(sizeBytes)}) is over the 50 MB limit for collections. Quick Send takes larger files straight to your computer.",
                fontSize = 14.sp,
                lineHeight = 20.sp,
                color = col.ink2,
                textAlign = TextAlign.Center,
            )
            PillPrimaryButton(
                text = "Quick Send instead",
                onClick = onQuickSendInstead,
                modifier = Modifier.fillMaxWidth(),
            )
            PillSecondaryButton(
                text = "Cancel",
                onClick = onDismiss,
                modifier = Modifier.fillMaxWidth(),
            )
        }
    }
}

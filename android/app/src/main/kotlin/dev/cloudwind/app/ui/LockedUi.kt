package dev.cloudwind.app.ui

import androidx.compose.foundation.Canvas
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
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.LocalTextStyle
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.LineBreak
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.cloudwind.app.secretLabel
import dev.cloudwind.core.ShelfItem

/** How a collection is now. [NO_KEY]: locked on another device, and this phone waits for the key. */
enum class CollectionLock { NONE, CLOSED, OPEN, NO_KEY }

internal const val UNLOCK_WITH = "your fingerprint, face or screen lock"
internal const val KEY_ON_ITS_WAY = "Its key is still on the way from your other devices. It comes with the next sync."

@Composable
fun LockOpenIcon(tint: Color, modifier: Modifier = Modifier.size(14.dp)) {
    Canvas(modifier) {
        val s = size.minDimension / 24f
        val stroke = Stroke(2.0f * s, cap = StrokeCap.Round, join = StrokeJoin.Round)
        drawRoundRect(tint, Offset(5f * s, 11f * s), Size(14f * s, 10f * s), CornerRadius(2f * s), style = stroke)
        val shackle = Path().apply {
            moveTo(8.5f * s, 11f * s)
            lineTo(8.5f * s, 7f * s)
            cubicTo(8.5f * s, 2.6f * s, 14.6f * s, 2.2f * s, 15.6f * s, 6f * s)
        }
        drawPath(shackle, tint, style = stroke)
    }
}

@Composable
private fun LockBadge(size: Int = 60) {
    val col = CwTheme.colors
    Box(
        modifier = Modifier
            .size(size.dp)
            .clip(CircleShape)
            .background(col.pillBg)
            .border(0.5.dp, col.cardBorder, CircleShape),
        contentAlignment = Alignment.Center,
    ) {
        LockIcon(col.ink1, Modifier.size((size * 0.42f).dp))
    }
}

/** What a locked collection shows until it is opened. */
@Composable
internal fun LockedCollectionNotice(name: String, hasKey: Boolean, onUnlock: () -> Unit) {
    val col = CwTheme.colors
    Box(
        modifier = Modifier
            .fillMaxSize()
            .padding(horizontal = 32.dp)
            .padding(bottom = 96.dp),
        contentAlignment = Alignment.Center,
    ) {
        Column(horizontalAlignment = Alignment.CenterHorizontally) {
            LockBadge()
            Spacer(Modifier.height(18.dp))
            Text(
                text = "$name is locked",
                fontSize = 20.sp,
                lineHeight = 25.sp,
                fontWeight = FontWeight.SemiBold,
                letterSpacing = (-0.4).sp,
                color = col.ink1,
                textAlign = TextAlign.Center,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
            )
            Spacer(Modifier.height(8.dp))
            Text(
                text = if (hasKey) "Open it with $UNLOCK_WITH. It locks again when you leave Slipstream." else KEY_ON_ITS_WAY,
                fontSize = 14.5.sp,
                lineHeight = 20.sp,
                color = col.ink2,
                textAlign = TextAlign.Center,
                style = LocalTextStyle.current.copy(lineBreak = LineBreak.Heading),
            )
            if (hasKey) {
                Spacer(Modifier.height(22.dp))
                PillPrimaryButton("Unlock", onClick = onUnlock)
            }
        }
    }
}

/** The card of a protected item: its title and what kind it is, and nothing of what is in it. */
@Composable
internal fun ProtectedCard(
    item: ShelfItem,
    unlocked: Boolean = false,
    pendingEndInset: Boolean = false,
) {
    val col = CwTheme.colors
    val title = item.custom_title?.takeIf { it.isNotBlank() }
    Column(
        modifier = Modifier
            .fillMaxSize()
            .padding(12.dp),
    ) {
        Box(
            modifier = Modifier
                .weight(1f)
                .fillMaxWidth(),
            contentAlignment = Alignment.Center,
        ) {
            if (unlocked) {
                SecretUnlockedIcon(Modifier.size(40.dp))
            } else {
                SecretLockIcon(Modifier.size(40.dp))
            }
        }
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(end = if (pendingEndInset) 18.dp else 0.dp),
            verticalArrangement = Arrangement.spacedBy(3.dp),
        ) {
            Text(
                text = title ?: secretLabel(item),
                fontSize = 13.5.sp,
                lineHeight = 17.5.sp,
                fontWeight = FontWeight.Medium,
                color = col.ink1,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
            )
            Text(
                text = if (title != null) secretLabel(item) else "Protected",
                fontSize = 11.sp,
                fontWeight = FontWeight.Medium,
                letterSpacing = 0.2.sp,
                color = if (col.isDark) Color(0xFFB9BEC8) else col.ink2,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }
}

/** The same in the sheet of the item. */
@Composable
internal fun ProtectedHero(item: ShelfItem, onShow: (() -> Unit)?) {
    val col = CwTheme.colors
    val title = item.custom_title?.takeIf { it.isNotBlank() }
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(18.dp))
            .background(col.bgCard)
            .border(0.5.dp, col.cardBorder, RoundedCornerShape(18.dp))
            .then(if (onShow != null) Modifier.clickable(onClick = onShow) else Modifier)
            .padding(horizontal = 20.dp, vertical = 26.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        LockBadge(52)
        Spacer(Modifier.height(14.dp))
        Text(
            text = title ?: secretLabel(item),
            fontSize = 17.sp,
            lineHeight = 22.sp,
            fontWeight = FontWeight.SemiBold,
            color = col.ink1,
            textAlign = TextAlign.Center,
            maxLines = 3,
            overflow = TextOverflow.Ellipsis,
        )
        Spacer(Modifier.height(4.dp))
        Text(
            text = if (title != null) secretLabel(item) else "Protected",
            fontSize = 13.5.sp,
            color = col.ink2,
        )
    }
}

/** Asks before the items of a collection leave everything else. */
@Composable
fun LockCollectionSheet(name: String, onLock: () -> Unit, onDismiss: () -> Unit) = BottomSheet(onDismiss) {
    LockCollectionBody(name, onLock, onDismiss)
}

@Composable
internal fun LockCollectionBody(name: String, onLock: () -> Unit, onDismiss: () -> Unit) = LockSheetBody(
    title = "Lock \"$name\"?",
    text = "Its items are encrypted and leave All and search. Open them with $UNLOCK_WITH.",
    action = "Lock",
    onAction = onLock,
    onDismiss = onDismiss,
)

/** Without a screen lock on the phone nothing here could be kept from others. */
@Composable
fun NoScreenLockSheet(onOpenSettings: () -> Unit, onDismiss: () -> Unit) = BottomSheet(onDismiss) {
    NoScreenLockBody(onOpenSettings, onDismiss)
}

@Composable
internal fun NoScreenLockBody(onOpenSettings: () -> Unit, onDismiss: () -> Unit) = LockSheetBody(
    title = "Set up a screen lock first",
    text = "Locked collections and protected items open with the screen lock of this phone. It has none yet. Set up a PIN, pattern, password, fingerprint or face.",
    action = "Open Settings",
    onAction = onOpenSettings,
    onDismiss = onDismiss,
)

@Composable
private fun LockSheetBody(title: String, text: String, action: String, onAction: () -> Unit, onDismiss: () -> Unit) {
    val col = CwTheme.colors
    Column(Modifier.fillMaxWidth(), horizontalAlignment = Alignment.CenterHorizontally) {
        LockBadge()
        Spacer(Modifier.height(14.dp))
        Text(
            text = title,
            fontSize = 21.sp,
            lineHeight = 26.sp,
            fontWeight = FontWeight.Bold,
            letterSpacing = (-0.5).sp,
            color = col.ink1,
            textAlign = TextAlign.Center,
        )
        Spacer(Modifier.height(6.dp))
        Text(
            text = text,
            fontSize = 14.5.sp,
            lineHeight = 20.sp,
            color = col.ink2,
            textAlign = TextAlign.Center,
            style = LocalTextStyle.current.copy(lineBreak = LineBreak.Heading),
            modifier = Modifier.padding(horizontal = 6.dp),
        )
    }
    Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(10.dp)) {
        SheetFullButton(text = action, onClick = onAction)
        SheetFullButton(text = "Cancel", onClick = onDismiss, bg = col.fillSecondary, fg = col.ink1)
    }
}

/** The lock in the menu of a collection. */
@Composable
internal fun CollectionLockRows(lock: CollectionLock, onLock: () -> Unit, onUnlock: () -> Unit, onLockNow: () -> Unit, onRemoveLock: () -> Unit) {
    val ink = CwTheme.colors.ink2
    InsetCard(containerColor = CwTheme.colors.pillBg) {
        if (lock == CollectionLock.NONE) {
            LockRow("Lock…", onLock) { LockIcon(ink, Modifier.size(18.dp)) }
        } else {
            if (lock == CollectionLock.OPEN) LockRow("Lock now", onLockNow) { LockIcon(ink, Modifier.size(18.dp)) }
            else LockRow("Unlock", onUnlock) { LockOpenIcon(ink, Modifier.size(18.dp)) }
            Hairline(indent = 50.dp)
            LockRow("Remove lock", onRemoveLock) { CloseIcon(ink, Modifier.size(15.dp)) }
        }
    }
}

@Composable
private fun LockRow(text: String, onClick: () -> Unit, icon: @Composable () -> Unit) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = 52.dp)
            .semantics(mergeDescendants = true) { role = Role.Button }
            .clickable(onClick = onClick)
            .padding(horizontal = 16.dp, vertical = 12.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(14.dp),
    ) {
        Box(Modifier.size(20.dp), contentAlignment = Alignment.Center) { icon() }
        Text(text, fontSize = 16.sp, color = CwTheme.colors.ink1)
    }
}

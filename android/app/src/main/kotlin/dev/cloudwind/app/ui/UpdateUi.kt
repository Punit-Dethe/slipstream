package dev.cloudwind.app.ui

import android.content.ActivityNotFoundException
import android.content.Intent
import android.net.Uri
import android.provider.Settings
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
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
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalWindowInfo
import androidx.compose.ui.semantics.ProgressBarRangeInfo
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.progressBarRangeInfo
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.semantics.toggleableState
import androidx.compose.ui.state.ToggleableState
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.withResumed
import dev.cloudwind.app.BuildConfig
import dev.cloudwind.app.UpdateState
import dev.cloudwind.app.UpdateStep
import dev.cloudwind.app.Updates
import kotlin.math.roundToInt
import kotlinx.coroutines.delay

/** The card of a new version. It comes by itself once, when [free] says that the user is just looking at the home page. */
@Composable
fun UpdateHost(updates: Updates, free: Boolean) {
    val now by updates.state.collectAsStateWithLifecycle()
    val context = LocalContext.current
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    // A sheet, a menu, or another app in front of the page takes the focus.
    val undisturbed = free && LocalWindowInfo.current.isWindowFocused && updates.isNews(now)
    LaunchedEffect(undisturbed) {
        if (!undisturbed) return@LaunchedEffect
        delay(1_500)
        updates.open()
    }
    now.question?.let { question ->
        LaunchedEffect(question) {
            lifecycle.withResumed { runCatching { context.startActivity(question) } }
            updates.asked()
        }
    }
    val allowing = rememberLauncherForActivityResult(ActivityResultContracts.StartActivityForResult()) { updates.allowed() }
    if (now.open) BottomSheet(updates::close) {
        UpdateCard(
            now = now,
            onUpdate = updates::update,
            onAllow = {
                try {
                    allowing.launch(Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES, Uri.parse("package:${context.packageName}")))
                } catch (_: ActivityNotFoundException) {
                    context.startActivity(Intent(Settings.ACTION_SETTINGS))
                }
            },
            onClose = updates::close,
        )
    }
}

@Composable
internal fun ColumnScope.UpdateCard(now: UpdateState, onUpdate: () -> Unit, onAllow: () -> Unit, onClose: () -> Unit, still: Boolean = animationsOff()) {
    val newer = now.newer ?: return
    val col = CwTheme.colors
    val working = now.step == UpdateStep.DOWNLOAD || now.step == UpdateStep.INSTALL
    Column(
        modifier = Modifier.weight(1f, fill = false).fillMaxWidth().verticalScroll(rememberScrollState()),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Perch(
            size = 124.dp,
            progress = now.progress.takeIf { working },
            still = still,
            modifier = Modifier.padding(top = 22.dp).clearAndSetSemantics {
                if (working) {
                    contentDescription = "Download"
                    stateDescription = "${(now.progress * 100).roundToInt()} percent"
                    progressBarRangeInfo = ProgressBarRangeInfo(now.progress, 0f..1f)
                }
            },
        )
        Text(
            text = if (working) "Updating to ${newer.version}" else "Perch ${newer.version} is here",
            fontSize = 25.sp,
            lineHeight = 31.sp,
            fontWeight = FontWeight.Bold,
            letterSpacing = (-0.6).sp,
            color = col.ink1,
            textAlign = TextAlign.Center,
            modifier = Modifier.padding(top = 24.dp, bottom = 26.dp).semantics { heading() },
        )
        Column(Modifier.fillMaxWidth().padding(horizontal = 8.dp), verticalArrangement = Arrangement.spacedBy(18.dp)) {
            for (note in newer.notes) Column(
                Modifier.fillMaxWidth().semantics(mergeDescendants = true) {},
                verticalArrangement = Arrangement.spacedBy(3.dp),
            ) {
                Text(note.title, fontSize = 16.sp, lineHeight = 21.sp, fontWeight = FontWeight.SemiBold, letterSpacing = (-0.2).sp, color = col.ink1)
                Text(note.text, fontSize = 15.sp, lineHeight = 21.sp, color = col.ink2)
            }
        }
    }
    Column(Modifier.fillMaxWidth().padding(top = 6.dp), horizontalAlignment = Alignment.CenterHorizontally) {
        val line = now.problem ?: when (now.step) {
            UpdateStep.OFFER -> null
            UpdateStep.ALLOW -> "Allow Perch to install its updates, then come back."
            UpdateStep.DOWNLOAD, UpdateStep.INSTALL -> "Perch closes at the end. Just open it again."
        }
        if (line != null) Box(Modifier.fillMaxWidth().heightIn(min = if (working) 52.dp else 0.dp), contentAlignment = Alignment.Center) {
            Text(line, fontSize = 14.sp, lineHeight = 19.sp, color = col.ink2, textAlign = TextAlign.Center)
        }
        if (!working) {
            if (line != null) Spacer(Modifier.height(14.dp))
            when {
                now.step == UpdateStep.ALLOW -> SheetFullButton("Open settings", onAllow)
                now.problem != null -> SheetFullButton("Try again", onUpdate)
                else -> SheetFullButton("Update", onUpdate)
            }
        }
        Spacer(Modifier.height(6.dp))
        SheetFullButton(
            text = if (working) "Cancel" else "Later",
            onClick = onClose,
            modifier = Modifier.semantics { role = Role.Button },
            bg = Color.Transparent,
            fg = col.ink2,
        )
    }
}

/** The place of updates in the settings. */
@Composable
internal fun UpdateSection(now: UpdateState, onOpen: () -> Unit, onLook: () -> Unit, onSetAutomatic: (Boolean) -> Unit) {
    val col = CwTheme.colors
    Column(verticalArrangement = Arrangement.spacedBy(7.dp)) {
        SectionLabel("Updates")
        InsetCard {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = 54.dp)
                    .clickable(enabled = !now.looking, onClick = if (now.newer != null) onOpen else onLook)
                    .padding(horizontal = 16.dp, vertical = 12.dp),
                horizontalArrangement = Arrangement.spacedBy(12.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    text = when {
                        now.newer != null -> "Update to ${now.newer.version}"
                        now.upToDate -> "Up to date"
                        else -> "Perch ${BuildConfig.VERSION_NAME}"
                    },
                    fontSize = 16.sp,
                    fontWeight = if (now.newer != null) FontWeight.SemiBold else FontWeight.Normal,
                    color = col.ink1,
                    modifier = Modifier.weight(1f),
                )
                if (now.newer != null) ChevronIcon(col.ink3, Modifier.size(12.dp))
                else Text(if (now.looking) "Looking…" else "Look now", fontSize = 15.5.sp, color = col.ink2)
            }
            Hairline()
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = 54.dp)
                    .semantics(mergeDescendants = true) {
                        role = Role.Switch
                        toggleableState = ToggleableState(now.automatic)
                    }
                    .clickable { onSetAutomatic(!now.automatic) }
                    .padding(horizontal = 16.dp, vertical = 10.dp),
                horizontalArrangement = Arrangement.spacedBy(12.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text("Look for updates", fontSize = 16.sp, color = col.ink1, modifier = Modifier.weight(1f))
                AppleSwitch(checked = now.automatic, onCheckedChange = onSetAutomatic)
            }
        }
    }
}

package dev.cloudwind.app

import android.content.Intent
import android.net.Uri
import android.os.Bundle
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.setContent
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.FastOutSlowInEasing
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.spring
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.slideOutVertically
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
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
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.OutlinedTextFieldDefaults
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.lifecycleScope
import dev.cloudwind.app.ui.ChevronIcon
import dev.cloudwind.app.ui.CloudwindDesignTheme
import dev.cloudwind.app.ui.isDark
import dev.cloudwind.app.ui.rememberAppearance
import dev.cloudwind.app.ui.CollectionPalette
import dev.cloudwind.app.ui.CwTheme
import dev.cloudwind.app.ui.FolderFilledIcon
import dev.cloudwind.app.ui.Hairline
import dev.cloudwind.app.ui.InsetCard
import dev.cloudwind.app.ui.LockIcon
import dev.cloudwind.app.ui.PillPrimaryButton
import dev.cloudwind.app.ui.PillSecondaryButton
import dev.cloudwind.app.ui.PlusIcon
import dev.cloudwind.app.ui.SendTargetList
import dev.cloudwind.app.ui.collectionColor
import dev.cloudwind.core.ShelfCategory
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

internal enum class ShareDestination {
    QUICK_SEND, CATEGORY;

    companion object {
        fun forComponent(className: String?): ShareDestination? = when (className?.substringAfterLast('.')) {
            "QuickSendAlias" -> QUICK_SEND
            "AddToCloudwindAlias" -> CATEGORY
            else -> null
        }
    }
}

class SendToPcActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val uris = SendQueue.extractUris(intent)
        val mimeHint = intent.type
        val sharedText = if (uris.isEmpty()) {
            intent.getCharSequenceExtra(Intent.EXTRA_TEXT)?.toString()?.takeIf { it.isNotBlank() }
        } else {
            null
        }

        when (ShareDestination.forComponent(intent.component?.className)) {
            ShareDestination.QUICK_SEND -> lifecycleScope.launch {
                val ctx = applicationContext
                suspend fun send(target: SendTarget?) {
                    val message = withContext(Dispatchers.IO) {
                        SendPipeline.quickSendUris(ctx, uris, mimeHint, sharedText, target).toastMessage()
                    }
                    Toast.makeText(ctx, message, Toast.LENGTH_LONG).show()
                    finish()
                }
                val choices = withContext(Dispatchers.IO) { SendTargets.choices(ctx) }
                if (choices.isEmpty()) send(null) else setContent {
                    CloudwindDesignTheme(dark = rememberAppearance().isDark()) {
                        SendTargetHost(choices, onPick = { lifecycleScope.launch { send(it) } }, onDismiss = { finish() })
                    }
                }
            }
            ShareDestination.CATEGORY -> setContent {
                CloudwindDesignTheme(dark = rememberAppearance().isDark()) {
                    AddToCategorySheetHost(
                        uris = uris,
                        mimeHint = mimeHint,
                        sharedText = sharedText,
                        onOpenApp = {
                            startActivity(Intent(this, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
                            finish()
                        },
                        onDismiss = { finish() },
                    )
                }
            }
            null -> finish()
        }
    }
}

@Composable
private fun SendTargetHost(computers: List<SendTarget>, onPick: (SendTarget) -> Unit, onDismiss: () -> Unit) {
    val scope = rememberCoroutineScope()
    var visible by remember { mutableStateOf(false) }
    var done by remember { mutableStateOf(false) }
    LaunchedEffect(Unit) { visible = true }
    fun close(then: () -> Unit) {
        if (done) return
        done = true
        scope.launch {
            visible = false
            delay(180L)
            then()
        }
    }
    BackHandler { close(onDismiss) }
    ShareSheetFrame(visible, onClose = { close(onDismiss) }) {
        SendTargetList(computers, onPick = { close { onPick(it) } })
    }
}

private sealed interface AddPhase {
    data object Pick : AddPhase
    data object Creating : AddPhase
    data class Saving(val categoryName: String) : AddPhase
    data object QuickSending : AddPhase
    data class Choosing(val computers: List<SendTarget>) : AddPhase
    data class TooLarge(val fileName: String, val sizeBytes: Long) : AddPhase
    data object NotPaired : AddPhase
    data class Error(val message: String) : AddPhase
}

@Composable
private fun AddToCategorySheetHost(
    uris: List<Uri>,
    mimeHint: String?,
    sharedText: String?,
    onOpenApp: () -> Unit,
    onDismiss: () -> Unit,
) {
    val ctx = androidx.compose.ui.platform.LocalContext.current
    val scope = rememberCoroutineScope()
    val col = CwTheme.colors

    var visible by remember { mutableStateOf(false) }
    var closing by remember { mutableStateOf(false) }
    var phase by remember { mutableStateOf<AddPhase>(AddPhase.Pick) }
    var categories by remember { mutableStateOf<List<ShelfCategory>>(emptyList()) }
    var itemCounts by remember { mutableStateOf<Map<String, Int>>(emptyMap()) }
    var newName by remember { mutableStateOf("") }

    fun closeSmoothly() {
        if (closing || phase is AddPhase.Saving || phase is AddPhase.QuickSending) return
        closing = true
        scope.launch {
            visible = false
            delay(180L)
            onDismiss()
        }
    }

    BackHandler { closeSmoothly() }

    LaunchedEffect(Unit) {
        visible = true
        if (!withContext(Dispatchers.IO) { SendPipeline.hasCollections(ctx) }) {
            phase = AddPhase.NotPaired
            return@LaunchedEffect
        }
        if (uris.isEmpty() && sharedText.isNullOrBlank()) {
            phase = AddPhase.Error("Nothing to add")
            return@LaunchedEffect
        }
        if (!sharedText.isNullOrBlank() && ShelfShareLimits.isTextTooLarge(sharedText)) {
            phase = AddPhase.TooLarge("Shared text", sharedText.toByteArray(Charsets.UTF_8).size.toLong())
            return@LaunchedEffect
        }
        val oversized = withContext(Dispatchers.IO) {
            if (uris.isNotEmpty()) {
                for (u in uris) {
                    val meta = SendPipeline.probeUriMeta(ctx, u, mimeHint)
                    if (meta.sizeBytes > 0L && ShelfShareLimits.isFileTooLarge(meta.sizeBytes)) {
                        return@withContext meta
                    }
                }
            }
            val db = ShelfDb(ctx)
            val (collections, sizes) = db.collectionSizes()
            val recents = db.recentCategoryOrder()
            categories = collections.sortedWith(
                compareByDescending<ShelfCategory> { recents[it.id] ?: 0L }
                    .thenBy { it.order }
                    .thenBy { it.name.lowercase() },
            )
            itemCounts = sizes
            null
        }
        if (oversized != null) {
            phase = AddPhase.TooLarge(oversized.name, oversized.sizeBytes)
        }
    }

    fun quickSendInstead(target: SendTarget? = null) {
        phase = AddPhase.QuickSending
        scope.launch {
            if (target == null) {
                val choices = withContext(Dispatchers.IO) { SendTargets.choices(ctx) }
                if (choices.isNotEmpty()) {
                    phase = AddPhase.Choosing(choices)
                    return@launch
                }
            }
            val outcome = withContext(Dispatchers.IO) {
                SendPipeline.quickSendUris(ctx, uris, mimeHint, sharedText, target)
            }
            when (outcome) {
                is QuickSendOutcome.Queued, is QuickSendOutcome.PartialError -> {
                    Toast.makeText(ctx, outcome.toastMessage(), Toast.LENGTH_LONG).show()
                    onDismiss()
                }
                QuickSendOutcome.NotPaired -> phase = AddPhase.NotPaired
                QuickSendOutcome.Empty -> phase = AddPhase.Error(outcome.toastMessage())
                is QuickSendOutcome.Error -> phase = AddPhase.Error(outcome.message)
            }
        }
    }

    fun submitToCategory(category: ShelfCategory? = null, newCategoryName: String = "") {
        val categoryName = category?.name ?: newCategoryName
        phase = AddPhase.Saving(categoryName)
        scope.launch {
            val outcome = withContext(Dispatchers.IO) {
                SendPipeline.addUrisToCategory(
                    ctx = ctx,
                    uris = uris,
                    resolveCategory = { db ->
                        val categoryId = category?.id ?: db.enqueueCreateCategory(categoryName, CollectionPalette.first().first)
                        categoryId to categoryName
                    },
                    mimeHint = mimeHint,
                    sharedText = sharedText,
                )
            }
            when (outcome) {
                is CategoryAddOutcome.Added -> {
                    Toast.makeText(ctx, outcome.toastMessage(), Toast.LENGTH_LONG).show()
                    onDismiss()
                }
                is CategoryAddOutcome.TooLarge -> phase = AddPhase.TooLarge(outcome.fileName, outcome.sizeBytes)
                CategoryAddOutcome.NotPaired -> phase = AddPhase.NotPaired
                CategoryAddOutcome.Empty -> phase = AddPhase.Error(outcome.toastMessage())
                is CategoryAddOutcome.Error -> phase = AddPhase.Error(outcome.message)
            }
        }
    }

    ShareSheetFrame(visible, onClose = { closeSmoothly() }) {
        when (val state = phase) {
            AddPhase.Pick -> {
                Text("Add to collection", fontSize = 20.sp, fontWeight = FontWeight.Bold, color = col.ink1)
                val preview = when {
                    uris.size > 1 -> "${uris.size} items selected"
                    uris.size == 1 -> SendNaming.shortDisplayName(uris.first().lastPathSegment ?: "Shared item", 36)
                    else -> sharedText.orEmpty().trim()
                }
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(12.dp))
                        .background(col.bgCard)
                        .padding(12.dp),
                ) {
                    Text(
                        text = preview,
                        fontSize = 13.5.sp,
                        color = col.ink2,
                        maxLines = 2,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
                InsetCard(
                    modifier = Modifier.heightIn(max = 280.dp),
                ) {
                    Column(Modifier.verticalScroll(rememberScrollState())) {
                        if (categories.isEmpty()) {
                            Text(
                                text = "No collections yet. Make one below.",
                                fontSize = 14.5.sp,
                                color = col.ink2,
                                modifier = Modifier.padding(16.dp),
                            )
                        } else {
                            categories.forEachIndexed { idx, cat ->
                                if (idx > 0) Hairline(indent = 50.dp)
                                val cnt = itemCounts[cat.id] ?: 0
                                Row(
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .height(52.dp)
                                        .clickable { submitToCategory(cat) }
                                        .padding(horizontal = 16.dp),
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(14.dp),
                                ) {
                                    FolderFilledIcon(collectionColor(cat.color, col.ink2, col.isDark), Modifier.size(20.dp))
                                    Text(
                                        text = cat.name,
                                        fontSize = 16.sp,
                                        color = col.ink1,
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                        modifier = Modifier.weight(1f),
                                    )
                                    if (cat.locked) {
                                        LockIcon(col.ink3, Modifier.size(14.dp).semantics { contentDescription = "Locked" })
                                    } else if (cnt > 0) {
                                        Text(cnt.toString(), fontSize = 14.5.sp, color = col.ink2)
                                    }
                                    ChevronIcon(col.ink3, Modifier.size(12.dp))
                                }
                            }
                        }
                        Hairline(indent = 50.dp)
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .height(50.dp)
                                .clickable { phase = AddPhase.Creating }
                                .padding(horizontal = 16.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(14.dp),
                        ) {
                            PlusIcon(col.accent, Modifier.size(15.dp))
                            Text("New collection", fontSize = 15.5.sp, fontWeight = FontWeight.Medium, color = col.accent)
                        }
                    }
                }
            }

            AddPhase.Creating -> {
                Text("New collection", fontSize = 20.sp, fontWeight = FontWeight.Bold, color = col.ink1)
                OutlinedTextField(
                    value = newName,
                    onValueChange = { newName = it },
                    singleLine = true,
                    placeholder = { Text("Collection name", color = col.ink3) },
                    modifier = Modifier.fillMaxWidth(),
                    shape = RoundedCornerShape(14.dp),
                    colors = OutlinedTextFieldDefaults.colors(
                        focusedBorderColor = col.accent,
                        unfocusedBorderColor = col.hairline,
                        focusedTextColor = col.ink1,
                        unfocusedTextColor = col.ink1,
                    ),
                )
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    PillSecondaryButton(
                        text = "Back",
                        onClick = { phase = AddPhase.Pick },
                        modifier = Modifier.weight(1f),
                    )
                    PillPrimaryButton(
                        text = "Create & Add",
                        enabled = newName.trim().isNotEmpty(),
                        onClick = {
                            submitToCategory(newCategoryName = newName.trim())
                        },
                        modifier = Modifier.weight(1f),
                    )
                }
            }

            is AddPhase.Saving -> {
                Column(
                    modifier = Modifier.fillMaxWidth().padding(vertical = 22.dp),
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.spacedBy(14.dp),
                ) {
                    CircularProgressIndicator(color = col.accent, strokeWidth = 2.5.dp, modifier = Modifier.size(36.dp))
                    Text("Adding to ${state.categoryName}…", fontSize = 17.sp, fontWeight = FontWeight.SemiBold, color = col.ink1)
                }
            }

            AddPhase.QuickSending -> {
                Column(
                    modifier = Modifier.fillMaxWidth().padding(vertical = 22.dp),
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.spacedBy(14.dp),
                ) {
                    CircularProgressIndicator(color = col.accent, strokeWidth = 2.5.dp, modifier = Modifier.size(36.dp))
                    Text("Sending…", fontSize = 17.sp, fontWeight = FontWeight.SemiBold, color = col.ink1)
                }
            }

            is AddPhase.Choosing -> SendTargetList(state.computers, onPick = { quickSendInstead(it) })

            is AddPhase.TooLarge -> {
                Column(
                    modifier = Modifier.fillMaxWidth().padding(vertical = 10.dp),
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    Text("Too large for a collection", fontSize = 19.sp, fontWeight = FontWeight.SemiBold, color = col.amber)
                    Text(
                        text = "“${SendNaming.shortDisplayName(state.fileName, 34)}” (${formatBytes(state.sizeBytes)}) is over the 50 MB limit for collections. Quick Send takes larger files straight to your computer.",
                        fontSize = 14.sp,
                        lineHeight = 20.sp,
                        color = col.ink2,
                        textAlign = TextAlign.Center,
                    )
                    PillPrimaryButton(
                        text = "Quick Send instead",
                        onClick = { quickSendInstead() },
                        modifier = Modifier.fillMaxWidth(),
                    )
                    PillSecondaryButton(
                        text = "Cancel",
                        onClick = { closeSmoothly() },
                        modifier = Modifier.fillMaxWidth(),
                    )
                }
            }

            AddPhase.NotPaired -> {
                Column(
                    modifier = Modifier.fillMaxWidth().padding(vertical = 12.dp),
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    Text("No computer yet", fontSize = 19.sp, fontWeight = FontWeight.SemiBold, color = col.ink1)
                    Text("Open Slipstream and connect a computer first.", fontSize = 14.sp, color = col.ink2)
                    PillPrimaryButton("Open Slipstream", onClick = onOpenApp, modifier = Modifier.fillMaxWidth())
                }
            }

            is AddPhase.Error -> {
                Column(
                    modifier = Modifier.fillMaxWidth().padding(vertical = 12.dp),
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    Text("Couldn't add this", fontSize = 19.sp, fontWeight = FontWeight.SemiBold, color = col.red)
                    Text(state.message, fontSize = 14.sp, color = col.ink2, textAlign = TextAlign.Center)
                    PillSecondaryButton("Close", onClick = { closeSmoothly() }, modifier = Modifier.fillMaxWidth())
                }
            }
        }
    }
}

@Composable
private fun ShareSheetFrame(visible: Boolean, onClose: () -> Unit, content: @Composable ColumnScope.() -> Unit) {
    val col = CwTheme.colors
    val scrimAlpha by animateFloatAsState(
        targetValue = if (visible) 0.44f else 0f,
        animationSpec = tween(200, easing = FastOutSlowInEasing),
        label = "addScrim",
    )

    Box(
        modifier = Modifier
            .fillMaxSize()
            .background(Color.Black.copy(alpha = scrimAlpha))
            .clickable(
                interactionSource = remember { MutableInteractionSource() },
                indication = null,
                onClick = onClose,
            ),
        contentAlignment = Alignment.BottomCenter,
    ) {
        AnimatedVisibility(
            visible = visible,
            enter = slideInVertically(
                animationSpec = spring(dampingRatio = 0.86f, stiffness = 360f),
                initialOffsetY = { it / 2 },
            ) + fadeIn(tween(180)),
            exit = slideOutVertically(
                animationSpec = tween(180, easing = FastOutSlowInEasing),
                targetOffsetY = { it / 2 },
            ) + fadeOut(tween(150)),
        ) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(topStart = 28.dp, topEnd = 28.dp))
                    .background(col.sheetBg)
                    .clickable(
                        interactionSource = remember { MutableInteractionSource() },
                        indication = null,
                        onClick = {},
                    )
                    .navigationBarsPadding()
                    .padding(horizontal = 20.dp, vertical = 14.dp),
                verticalArrangement = Arrangement.spacedBy(14.dp),
            ) {
                Box(
                    modifier = Modifier
                        .align(Alignment.CenterHorizontally)
                        .width(34.dp)
                        .height(4.dp)
                        .clip(CircleShape)
                        .background(col.hairline),
                )

                content()

                Spacer(Modifier.height(6.dp))
            }
        }
    }
}

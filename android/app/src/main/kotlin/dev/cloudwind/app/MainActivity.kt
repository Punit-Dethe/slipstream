package dev.cloudwind.app

import android.content.ActivityNotFoundException
import android.content.Context
import android.provider.Settings as AndroidSettings
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.SystemClock
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.activity.viewModels
import androidx.core.content.FileProvider
import androidx.core.splashscreen.SplashScreen.Companion.installSplashScreen
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.spring
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.slideOutVertically
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.OutlinedTextFieldDefaults
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.repeatOnLifecycle
import com.google.mlkit.vision.barcode.common.Barcode
import com.google.mlkit.vision.codescanner.GmsBarcodeScannerOptions
import com.google.mlkit.vision.codescanner.GmsBarcodeScanning
import dev.cloudwind.app.ui.BrandGlyphIcon
import dev.cloudwind.app.ui.CategoryEditorSheet
import dev.cloudwind.app.ui.CategoryFileTooLargeSheet
import dev.cloudwind.app.ui.CategoryPickerSheet
import dev.cloudwind.app.ui.CheckSmallIcon
import dev.cloudwind.app.ui.ClipDetailSheet
import dev.cloudwind.app.ui.ClipsFilter
import dev.cloudwind.app.ui.ClipsGridScreen
import dev.cloudwind.app.ui.CloudwindDesignTheme
import dev.cloudwind.app.ui.HomePcSheet
import dev.cloudwind.app.ui.CwTheme
import dev.cloudwind.app.ui.InsetCard
import dev.cloudwind.app.ui.PillPrimaryButton
import dev.cloudwind.app.ui.PillSecondaryButton
import dev.cloudwind.app.ui.SettingsScreen
import dev.cloudwind.app.ui.ShelfHomeScreen
import dev.cloudwind.app.ui.springClickable
import dev.cloudwind.core.ShelfCategory
import dev.cloudwind.core.ShelfSync
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.drop
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

class MainActivity : ComponentActivity() {
    private val vm: MainViewModel by viewModels()

    private val notificationPermissionLauncher = registerForActivityResult(
        ActivityResultContracts.RequestPermission(),
    ) { _ ->
        vm.refresh()
        SlipstreamPush.onNotificationsMayHaveChanged(this)
    }

    private fun requestReceiveNotificationsIfNeeded() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) return
        val permission = android.Manifest.permission.POST_NOTIFICATIONS
        if (checkSelfPermission(permission) == android.content.pm.PackageManager.PERMISSION_GRANTED) return
        val settings = Settings(this)
        if (settings.notificationsPrompted) return
        settings.notificationsPrompted = true
        notificationPermissionLauncher.launch(permission)
    }

    override fun onResume() {
        super.onResume()
        SlipstreamPush.onNotificationsMayHaveChanged(this)
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        val splash = installSplashScreen()
        super.onCreate(savedInstanceState)
        // Keep the dark launch splash up for the ~20-40ms initial DB/pairing check so
        // the Pairing screen never flashes before Home appears.
        val launchStart = SystemClock.elapsedRealtime()
        splash.setKeepOnScreenCondition {
            !vm.state.value.loaded && (SystemClock.elapsedRealtime() - launchStart) <= 1500L
        }
        splash.setOnExitAnimationListener { splashView ->
            splashView.view.animate()
                .alpha(0f)
                .setDuration(150L)
                .withEndAction { splashView.remove() }
                .start()
        }
        enableEdgeToEdge(
            statusBarStyle = SystemBarStyle.dark(android.graphics.Color.TRANSPARENT),
            navigationBarStyle = SystemBarStyle.dark(android.graphics.Color.TRANSPARENT),
        )
        setContent {
            CloudwindTheme(dark = true, dynamic = false) {
                Surface(Modifier.fillMaxSize(), color = CwTheme.colors.bgApp) {
                    Root(vm, onRequestNotificationsIfNeeded = ::requestReceiveNotificationsIfNeeded)
                }
            }
        }
    }
}

@Composable
fun CloudwindTheme(
    dark: Boolean = true,
    @Suppress("UNUSED_PARAMETER") dynamic: Boolean = false,
    content: @Composable () -> Unit,
) {
    CloudwindDesignTheme(dark = dark, content = content)
}

fun formatBytes(b: Long): String = when {
    b >= 1L shl 30 -> "%.1f GB".format(b / (1024.0 * 1024 * 1024))
    b >= 1L shl 20 -> "%.1f MB".format(b / (1024.0 * 1024))
    else -> "%d KB".format((b / 1024).coerceAtLeast(1))
}

@Composable
fun Root(vm: MainViewModel, onRequestNotificationsIfNeeded: () -> Unit = {}) {
    val ui by vm.state.collectAsState()
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    LaunchedEffect(ui.paired) {
        if (ui.paired) onRequestNotificationsIfNeeded()
    }
    // Refresh once on resume, then react immediately to in-process data change notifications
    // instead of polling SQLite and thumbnail files every 4 seconds while idle.
    LaunchedEffect(lifecycle) {
        lifecycle.repeatOnLifecycle(Lifecycle.State.RESUMED) {
            vm.refresh()
            // StateFlows conflate, so the short pause coalesces a burst of writes (a sync page, a
            // replay) into one re-read instead of one per row.
            launch {
                DataChangeBus.shelfVersion.drop(1).collect {
                    delay(150)
                    withContext(Dispatchers.IO) { vm.refreshShelf(force = true) }
                }
            }
            launch {
                DataChangeBus.outboxVersion.drop(1).collect {
                    vm.refreshFromPcNow()
                }
            }
            launch {
                while (true) {
                    delay(60_000)
                    vm.tickClock()
                }
            }
        }
    }
    // While the app is on screen, run the shared outbox + shelf-sync loop over one LAN connection pool.
    LaunchedEffect(lifecycle, ui.paired) {
        if (ui.paired) lifecycle.repeatOnLifecycle(Lifecycle.State.STARTED) { vm.syncWhileVisible() }
    }
    when {
        !ui.loaded -> Box(Modifier.fillMaxSize().background(CwTheme.colors.bgApp))
        ui.paired -> ClipboardFirstHost(vm, ui)
        else -> Pairing(vm, ui)
    }
}

@Composable
fun Pairing(vm: MainViewModel, ui: UiState) {
    val ctx = LocalContext.current
    PairingScreen(
        ui = ui,
        onScan = {
            val opts = GmsBarcodeScannerOptions.Builder().setBarcodeFormats(Barcode.FORMAT_QR_CODE).build()
            GmsBarcodeScanning.getClient(ctx, opts).startScan()
                .addOnSuccessListener { code -> code.rawValue?.let(vm::pair) }
                .addOnFailureListener { vm.message("Couldn't open the scanner. You can paste the code instead.") }
        },
        onPair = vm::pair,
    )
}

@Composable
fun PairingScreen(
    ui: UiState,
    onScan: () -> Unit,
    onPair: (String) -> Unit,
) {
    val col = CwTheme.colors
    var pasted by remember { mutableStateOf("") }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(col.bgApp)
            .statusBarsPadding()
            .navigationBarsPadding()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 20.dp, vertical = 14.dp),
        verticalArrangement = Arrangement.spacedBy(18.dp),
    ) {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            BrandGlyphIcon(col.blue)
            Text("Slipstream", fontSize = 18.sp, fontWeight = FontWeight.SemiBold, letterSpacing = (-0.5).sp, color = col.ink1)
        }

        Spacer(Modifier.height(12.dp))

        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Text(
                text = "Share and back up files\nwith your PC.",
                fontSize = 30.sp,
                lineHeight = 35.sp,
                fontWeight = FontWeight.Bold,
                letterSpacing = (-0.9).sp,
                color = col.ink1,
            )
            Text(
                text = "Sync shared collections two ways over your home Wi-Fi, send clips either way in an instant, and optionally back up your phone.",
                fontSize = 15.sp,
                lineHeight = 21.sp,
                color = col.ink2,
            )
        }

        if (ui.revokedByPc) {
            InsetCard {
                Column(
                    Modifier
                        .fillMaxWidth()
                        .padding(16.dp),
                    verticalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    val revokedFrom = ui.revokedPcName.ifBlank { "your PC" }
                    Text(
                        text = "Unpaired from $revokedFrom",
                        fontSize = 15.5.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = col.amber,
                    )
                    Text(
                        text = "This phone was removed on $revokedFrom. Syncing with $revokedFrom has stopped and your local clips, downloads, and settings were kept. Scan a new QR code on your PC to pair again.",
                        fontSize = 13.5.sp,
                        lineHeight = 19.sp,
                        color = col.ink2,
                    )
                }
            }
        }

        InsetCard {
            Column(
                Modifier
                    .fillMaxWidth()
                    .padding(18.dp),
                verticalArrangement = Arrangement.spacedBy(14.dp),
            ) {
                Text("Pair with your PC", fontSize = 16.sp, fontWeight = FontWeight.SemiBold, color = col.ink1)
                Text(
                    "Open Slipstream on your PC and click Pair Phone, then scan the QR code.",
                    fontSize = 13.5.sp,
                    lineHeight = 19.sp,
                    color = col.ink2,
                )
                PillPrimaryButton(
                    text = if (ui.busy) "Connecting…" else "Scan QR Code",
                    onClick = onScan,
                    enabled = !ui.busy,
                    modifier = Modifier.fillMaxWidth(),
                )
            }
        }

        InsetCard {
            Column(
                Modifier
                    .fillMaxWidth()
                    .padding(18.dp),
                verticalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                Text("Or paste pairing code", fontSize = 14.sp, fontWeight = FontWeight.SemiBold, color = col.ink1)
                OutlinedTextField(
                    value = pasted,
                    onValueChange = { pasted = it },
                    placeholder = { Text("Paste pairing code…", color = col.ink3, fontSize = 13.5.sp) },
                    modifier = Modifier.fillMaxWidth(),
                    minLines = 2,
                    shape = RoundedCornerShape(12.dp),
                    colors = OutlinedTextFieldDefaults.colors(
                        focusedBorderColor = col.blue,
                        unfocusedBorderColor = col.hairline,
                        focusedTextColor = col.ink1,
                        unfocusedTextColor = col.ink1,
                    ),
                )
                PillSecondaryButton(
                    text = if (ui.busy) "Connecting…" else "Pair with Code",
                    onClick = { if (pasted.isNotBlank() && !ui.busy) onPair(pasted) },
                    modifier = Modifier.fillMaxWidth(),
                )
            }
        }

        ui.message?.let {
            Text(it, fontSize = 13.5.sp, color = col.red, modifier = Modifier.padding(horizontal = 4.dp))
        }
    }
}

/** Everything the home screen can ask the app to do. Defaults are no-ops so screenshots/tests stay short. */
data class HomeActions(
    val copyFromPc: (ReceivedEntry) -> Unit = {},
    val openFromPc: (ReceivedEntry) -> Unit = {},
    val shareFromPc: (ReceivedEntry) -> Unit = {},
    val dismissFromPc: (ReceivedEntry) -> Unit = {},
    val downloadFromPc: (PendingOutboxDownload) -> Unit = {},
    val notificationSettings: () -> Unit = {},
    val unpair: () -> Unit = {},
)

private sealed interface MainRoute {
    data object Home : MainRoute
    data class Clips(val filter: ClipsFilter) : MainRoute
    data object Settings : MainRoute
}

private fun shareTextIntent(text: String): Intent = Intent.createChooser(
    Intent(Intent.ACTION_SEND).apply {
        type = "text/plain"
        putExtra(Intent.EXTRA_TEXT, text)
    },
    "Share clip",
)

private fun fileUriFor(ctx: Context, file: java.io.File): Uri =
    FileProvider.getUriForFile(ctx, "${ctx.packageName}.fileprovider", file)

@Composable
fun ClipboardFirstHost(
    vm: MainViewModel,
    ui: UiState,
) {
    val ctx = LocalContext.current
    val scope = rememberCoroutineScope()
    val col = CwTheme.colors

    var route by remember { mutableStateOf<MainRoute>(MainRoute.Home) }
    var selectedClipId by remember { mutableStateOf<String?>(null) }
    var movingQuarantined by remember { mutableStateOf<QuarantinedShelfOp?>(null) }
    var editingCategory by remember { mutableStateOf<ShelfCategory?>(null) }
    var showNewCategory by remember { mutableStateOf(false) }
    var homePcSheetOpen by remember { mutableStateOf(false) }
    var toastText by remember { mutableStateOf<String?>(null) }
    var pendingPickerCategoryId by rememberSaveable { mutableStateOf<String?>(null) }
    var oversizedCategoryPick by remember { mutableStateOf<Triple<String, Long, List<Uri>>?>(null) }

    fun showToast(msg: String) {
        toastText = msg
        scope.launch {
            delay(2300)
            if (toastText == msg) toastText = null
        }
    }

    val filePickerLauncher = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.OpenMultipleDocuments(),
    ) { uris ->
        val targetCategoryId = pendingPickerCategoryId
        pendingPickerCategoryId = null
        if (uris.isEmpty()) return@rememberLauncherForActivityResult
        if (targetCategoryId == null) {
            vm.quickSendPickedFiles(uris) { msg -> showToast(msg) }
        } else {
            val catName = ui.shelfCategories.firstOrNull { it.id == targetCategoryId }?.name ?: "collection"
            vm.addPickedFilesToCategory(targetCategoryId, catName, uris) { outcome ->
                when (outcome) {
                    is CategoryAddOutcome.Added -> showToast(outcome.toastMessage())
                    is CategoryAddOutcome.TooLarge -> oversizedCategoryPick = Triple(outcome.fileName, outcome.sizeBytes, uris)
                    CategoryAddOutcome.Empty -> Unit
                    CategoryAddOutcome.NotPaired, is CategoryAddOutcome.Error -> showToast(outcome.toastMessage())
                }
            }
        }
    }

    fun launchFilePicker(categoryId: String?) {
        pendingPickerCategoryId = categoryId
        try {
            filePickerLauncher.launch(arrayOf("*/*"))
        } catch (_: ActivityNotFoundException) {
            pendingPickerCategoryId = null
            showToast("No file picker available")
        }
    }

    val homeActions = rememberHomeActions(vm, onToast = ::showToast)

    BackHandler(enabled = route != MainRoute.Home) {
        route = MainRoute.Home
    }

    Box(Modifier.fillMaxSize().background(col.bgApp)) {
        when (val r = route) {
            MainRoute.Home -> ShelfHomeScreen(
                ui = ui,
                onOpenClips = { filter -> route = MainRoute.Clips(filter) },
                onNewCollection = { showNewCategory = true },
                onEditCollection = { cat -> editingCategory = cat },
                onOpenSettings = { route = MainRoute.Settings },
                onSyncNow = {
                    showToast("Syncing with ${ui.pcName.ifBlank { "PC" }}…")
                    vm.syncShelfNow { msg -> showToast(msg) }
                },
                onMoveQuarantined = { q -> movingQuarantined = q },
                onQuickSendQuarantined = { q ->
                    vm.quickSendQuarantined(q) { msg -> showToast(msg) }
                },
                onDeleteQuarantined = { q ->
                    vm.deleteQuarantined(q.opId)
                    showToast("Removed unsynced item")
                },
                onSendFiles = { launchFilePicker(categoryId = null) },
            )

            is MainRoute.Clips -> ClipsGridScreen(
                ui = ui,
                filter = r.filter,
                homeActions = homeActions,
                onBack = { route = MainRoute.Home },
                onSelectClip = { item -> selectedClipId = item.id },
                onRequestThumb = vm::requestThumb,
                onSearchIds = vm::searchShelfIds,
                onAddFilesToCategory = { catId -> launchFilePicker(categoryId = catId) },
            )

            MainRoute.Settings -> SettingsScreen(
                ui = ui,
                onBack = { route = MainRoute.Home },
                onSetDeviceName = { name ->
                    vm.setDeviceName(name)
                    showToast("Device name updated")
                },
                onSyncNow = {
                    showToast("Syncing with ${ui.pcName.ifBlank { "PC" }}…")
                    vm.syncShelfNow { msg -> showToast(msg) }
                },
                onOpenHomePc = { homePcSheetOpen = true },
                onOpenNotifications = homeActions.notificationSettings,
            )

        }

        // ---- Clip Detail Bottom Sheet ----
        val selectedClip = selectedClipId?.let { id -> ui.shelfItems.firstOrNull { it.id == id } }
        if (selectedClip != null) {
            ClipDetailSheet(
                item = selectedClip,
                categories = ui.shelfCategories,
                thumbPath = ui.shelfThumbPaths[selectedClip.id],
                onDismiss = { selectedClipId = null },
                onMoveCategory = { newCatId ->
                    vm.moveItemCategory(selectedClip, newCatId)
                    val targetName = ui.shelfCategories.firstOrNull { it.id == newCatId }?.name ?: "collection"
                    showToast("Moved to $targetName")
                },
                onToggleFavorite = { vm.toggleFavorite(selectedClip) },
                onDelete = {
                    selectedClipId = null
                    vm.deleteItem(selectedClip)
                    showToast("Clip deleted")
                },
                onCopy = { resolvedText ->
                    scope.launch {
                        when (selectedClip.kind) {
                            ShelfSync.KIND_FILE, ShelfSync.KIND_IMAGE -> {
                                val pcLabel = ui.pcName.ifBlank { "PC" }
                                showToast("Downloading from $pcLabel…")
                                when (val res = vm.downloadClipFileResult(selectedClip)) {
                                    is ShelfFileResult.Failed -> showToast(res.message)
                                    is ShelfFileResult.Ready -> {
                                        val saved = copyFileToDownloads(ctx, res.file, selectedClip.name ?: res.file.name, selectedClip.mime)
                                        showToast(if (saved) "Saved to Downloads" else "Downloaded to cache")
                                    }
                                }
                            }
                            else -> {
                                val text = resolvedText
                                    ?: selectedClip.url
                                    ?: selectedClip.color
                                    ?: selectedClip.text
                                    ?: ""
                                if (text.isNotEmpty()) {
                                    FromPcIntents.copy(ctx, text)
                                    showToast("Copied to clipboard")
                                }
                            }
                        }
                    }
                },
                onOpen = {
                    scope.launch {
                        if (selectedClip.kind == ShelfSync.KIND_LINK) {
                            val url = (selectedClip.url ?: selectedClip.text).orEmpty()
                            if (url.isNotBlank()) {
                                try {
                                    ctx.startActivity(FromPcIntents.openLink(url))
                                } catch (_: Exception) {
                                    showToast("Couldn't open link")
                                }
                            }
                        } else {
                            val pcLabel = ui.pcName.ifBlank { "PC" }
                            showToast("Downloading from $pcLabel…")
                            when (val res = vm.downloadClipFileResult(selectedClip)) {
                                is ShelfFileResult.Failed -> showToast(res.message)
                                is ShelfFileResult.Ready -> {
                                    val uri = fileUriFor(ctx, res.file)
                                    val mime = selectedClip.mime ?: "application/octet-stream"
                                    val intent = Intent(Intent.ACTION_VIEW)
                                        .setDataAndType(uri, mime)
                                        .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                                    try {
                                        ctx.startActivity(intent)
                                    } catch (_: Exception) {
                                        showToast("No app on this phone can open that")
                                    }
                                }
                            }
                        }
                    }
                },
                onShare = { resolvedText ->
                    scope.launch {
                        when (selectedClip.kind) {
                            ShelfSync.KIND_FILE, ShelfSync.KIND_IMAGE -> {
                                val pcLabel = ui.pcName.ifBlank { "PC" }
                                showToast("Downloading from $pcLabel…")
                                when (val res = vm.downloadClipFileResult(selectedClip)) {
                                    is ShelfFileResult.Failed -> showToast(res.message)
                                    is ShelfFileResult.Ready -> {
                                        val uri = fileUriFor(ctx, res.file)
                                        val mime = selectedClip.mime ?: "*/*"
                                        val intent = Intent(Intent.ACTION_SEND).apply {
                                            type = mime
                                            putExtra(Intent.EXTRA_STREAM, uri)
                                            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                                        }
                                        ctx.startActivity(Intent.createChooser(intent, "Share clip"))
                                    }
                                }
                            }
                            else -> {
                                val text = resolvedText
                                    ?: selectedClip.url
                                    ?: selectedClip.color
                                    ?: selectedClip.text
                                    ?: ""
                                if (text.isNotEmpty()) ctx.startActivity(shareTextIntent(text))
                            }
                        }
                    }
                },
                onLoadFullText = vm::loadFullText,
            )
        }

        // ---- New / Edit Collection Sheet ----
        if (showNewCategory || editingCategory != null) {
            val currentEdit = editingCategory
            CategoryEditorSheet(
                editing = currentEdit,
                onDismiss = {
                    showNewCategory = false
                    editingCategory = null
                },
                onSave = { name, hex ->
                    if (currentEdit == null) {
                        vm.createCategory(name, hex)
                        showToast("Created $name")
                    } else {
                        vm.updateCategory(currentEdit.id, name, hex)
                        showToast("Updated $name")
                    }
                    showNewCategory = false
                    editingCategory = null
                },
                onDelete = currentEdit?.let { cat ->
                    {
                        vm.deleteCategory(cat.id)
                        editingCategory = null
                        showToast("Deleted ${cat.name}")
                    }
                },
            )
        }

        // ---- Move Quarantined Item to Category Sheet ----
        val movingOp = movingQuarantined
        if (movingOp != null) {
            CategoryPickerSheet(
                title = "Move to collection",
                previewText = movingOp.title,
                categories = ui.shelfCategories,
                recentOrder = ui.recentCategoryIds,
                onDismiss = { movingQuarantined = null },
                onPick = { cat ->
                    movingQuarantined = null
                    vm.moveQuarantinedToCategory(movingOp.opId, cat.id)
                    showToast("Moved to ${cat.name}")
                },
                onCreateNew = {
                    movingQuarantined = null
                    showNewCategory = true
                },
            )
        }

        // ---- Home PC Pairing Sheet (when opened from Settings) ----
        if (homePcSheetOpen) {
            HomePcSheet(
                ui = ui,
                a = homeActions,
                onDismiss = { homePcSheetOpen = false },
            )
        }

        // ---- Category >50 MB Quick Send Fallback Sheet ----
        val oversized = oversizedCategoryPick
        if (oversized != null) {
            CategoryFileTooLargeSheet(
                fileName = oversized.first,
                sizeBytes = oversized.second,
                onQuickSendInstead = {
                    oversizedCategoryPick = null
                    vm.quickSendPickedFiles(oversized.third) { msg -> showToast(msg) }
                },
                onDismiss = { oversizedCategoryPick = null },
            )
        }

        // ---- Floating Top Toast ----
        AnimatedVisibility(
            visible = toastText != null,
            enter = fadeIn(tween(180)) + slideInVertically(spring(dampingRatio = 0.72f, stiffness = 460f)) { -it },
            exit = fadeOut(tween(160)) + slideOutVertically(spring(stiffness = 500f)) { -it },
            modifier = Modifier
                .align(Alignment.TopCenter)
                .statusBarsPadding()
                .padding(top = 12.dp, start = 20.dp, end = 20.dp),
        ) {
            Row(
                modifier = Modifier
                    .shadow(12.dp, CircleShape)
                    .clip(CircleShape)
                    .background(col.toastBg)
                    .padding(horizontal = 15.dp, vertical = 9.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Box(
                    Modifier
                        .size(20.dp)
                        .clip(CircleShape)
                        .background(col.greenSolid),
                    contentAlignment = Alignment.Center,
                ) {
                    CheckSmallIcon(Color.White, Modifier.size(11.dp))
                }
                Text(
                    text = toastText.orEmpty(),
                    fontSize = 13.5.sp,
                    fontWeight = FontWeight.Medium,
                    color = col.toastInk,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
    }
}

private suspend fun copyFileToDownloads(ctx: Context, src: java.io.File, rawName: String, rawMime: String?): Boolean =
    kotlinx.coroutines.withContext(kotlinx.coroutines.Dispatchers.IO) {
        try {
            val (name, mime) = ReceivedNaming.resolve(rawName, rawMime)
            val writer = DownloadsWriter(ctx)
            val uri = writer.createPending(name, mime)
            try {
                writer.open(uri, append = false, offset = 0L).use { out ->
                    src.inputStream().buffered().use { it.copyTo(out, 64 * 1024) }
                }
                writer.publish(uri)
                true
            } catch (e: Exception) {
                writer.delete(uri)
                false
            }
        } catch (_: Exception) {
            false
        }
    }

@Composable
private fun rememberHomeActions(
    vm: MainViewModel,
    onToast: (String) -> Unit = {},
): HomeActions {
    val ctx = LocalContext.current
    return HomeActions(
        unpair = vm::unpair,
        copyFromPc = vm::copyFromPc,
        openFromPc = { e ->
            val intent = when {
                e.uri != null -> FromPcIntents.view(ctx, e.uri, e.mime)
                FromPcAction.OPEN in e.actions -> FromPcIntents.openLink(e.text.orEmpty())
                else -> null
            }
            if (intent != null) try { ctx.startActivity(intent) } catch (_: android.content.ActivityNotFoundException) { vm.message("No app on this phone can open that.") }
        },
        shareFromPc = { e ->
            val intent = if (e.uri != null) {
                Intent.createChooser(Intent(Intent.ACTION_SEND).apply {
                    type = e.mime ?: "*/*"
                    putExtra(Intent.EXTRA_STREAM, Uri.parse(e.uri))
                    addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                }, "Share received file")
            } else {
                e.text?.let(::shareTextIntent)
            }
            if (intent != null) ctx.startActivity(intent)
        },
        dismissFromPc = vm::dismissFromPc,
        downloadFromPc = { item ->
            vm.downloadPendingFromPc(item) { msg -> onToast(msg) }
        },
        notificationSettings = {
            ctx.startActivity(Intent(AndroidSettings.ACTION_APP_NOTIFICATION_SETTINGS).putExtra(AndroidSettings.EXTRA_APP_PACKAGE, ctx.packageName))
        },
    )
}

package dev.cloudwind.app

import android.app.Activity
import android.accounts.AccountManager
import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.graphics.drawable.ColorDrawable
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.SystemClock
import android.provider.Settings as AndroidSettings
import android.view.WindowManager
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.IntentSenderRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.activity.viewModels
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.spring
import androidx.compose.animation.core.tween
import androidx.compose.animation.expandVertically
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.shrinkVertically
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.slideOutVertically
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.OutlinedTextFieldDefaults
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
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
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.toArgb
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.splashscreen.SplashScreen.Companion.installSplashScreen
import androidx.core.view.WindowCompat
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.repeatOnLifecycle
import com.google.mlkit.vision.barcode.common.Barcode
import com.google.mlkit.vision.codescanner.GmsBarcodeScannerOptions
import com.google.mlkit.vision.codescanner.GmsBarcodeScanning
import dev.cloudwind.app.ui.AccountSwitchSheet
import dev.cloudwind.app.ui.AllSwitchesSheet
import dev.cloudwind.app.ui.BackupOffChoiceSheet
import dev.cloudwind.app.ui.BrandSplashOverlay
import dev.cloudwind.app.ui.CategoryEditorSheet
import dev.cloudwind.app.ui.CategoryFileTooLargeSheet
import dev.cloudwind.app.ui.CategoryPickerSheet
import dev.cloudwind.app.ui.CheckSmallIcon
import dev.cloudwind.app.ui.ClipDetailSheet
import dev.cloudwind.app.ui.ClipsFilter
import dev.cloudwind.app.ui.ClipsGridScreen
import dev.cloudwind.app.ui.CloudActions
import dev.cloudwind.app.ui.CloudwindDesignTheme
import dev.cloudwind.app.ui.CollectionLock
import dev.cloudwind.app.ui.CollectionLockRows
import dev.cloudwind.app.ui.CollectionsScreen
import dev.cloudwind.app.ui.CwTheme
import dev.cloudwind.app.ui.DeviceSheet
import dev.cloudwind.app.ui.HomePcSheet
import dev.cloudwind.app.ui.KEY_ON_ITS_WAY
import dev.cloudwind.app.ui.LockCollectionSheet
import dev.cloudwind.app.ui.NOT_ENCRYPTED
import dev.cloudwind.app.ui.NoScreenLockSheet
import dev.cloudwind.app.ui.PillSecondaryButton
import dev.cloudwind.app.ui.SendTargetSheet
import dev.cloudwind.app.ui.SettingsScreen
import dev.cloudwind.app.ui.SheetFullButton
import dev.cloudwind.app.ui.ShelfHomeScreen
import dev.cloudwind.app.ui.SignOutChoiceSheet
import dev.cloudwind.app.ui.isDark
import dev.cloudwind.app.ui.rememberAppearance
import dev.cloudwind.app.ui.springClickable
import dev.cloudwind.core.SharedLibrary
import dev.cloudwind.core.ShelfCategory
import dev.cloudwind.core.ShelfItem
import dev.cloudwind.core.ShelfSync
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.drop
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

internal fun isColdLauncherStart(savedInstanceState: Bundle?, intent: Intent?): Boolean {
    if (savedInstanceState != null || intent == null) return false
    if (intent.action != Intent.ACTION_MAIN) return false
    if (!intent.hasCategory(Intent.CATEGORY_LAUNCHER)) return false
    if (intent.data != null) return false
    if ((intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY) != 0) return false
    return true
}

class MainActivity : ComponentActivity() {
    companion object {
        private var coldSplashShown = false
    }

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

    override fun onStop() {
        vm.commitPendingDelete()
        // Turning the phone does not count as leaving.
        if (!isChangingConfigurations) {
            vm.closeLocked()
            vm.finishDownloads()
        }
        super.onStop()
    }

    override fun onStart() {
        super.onStart()
        OpenedFiles.returned(this)
    }

    override fun onSaveInstanceState(outState: Bundle) {
        outState.putString("googlePrompt", vm.savedGooglePrompt)
        super.onSaveInstanceState(outState)
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        val splash = installSplashScreen()
        super.onCreate(savedInstanceState)
        vm.restoreGooglePrompt(savedInstanceState?.getString("googlePrompt"))
        val showBrandSplash = !coldSplashShown && isColdLauncherStart(savedInstanceState, intent)
        if (showBrandSplash) {
            coldSplashShown = true
            // Let the first Compose frame take over immediately with the full-screen gradient.
            splash.setOnExitAnimationListener { it.remove() }
        } else {
            // Keep the dark launch splash up for the ~20-40ms initial DB/pairing check so
            // the Pairing screen never flashes before Home appears.
            val launchStart = SystemClock.elapsedRealtime()
            splash.setKeepOnScreenCondition {
                !vm.state.value.loaded && (SystemClock.elapsedRealtime() - launchStart) <= 1500L
            }
            splash.setOnExitAnimationListener { it.remove() }
        }
        enableEdgeToEdge(
            statusBarStyle = SystemBarStyle.dark(android.graphics.Color.TRANSPARENT),
            navigationBarStyle = SystemBarStyle.dark(android.graphics.Color.TRANSPARENT),
        )
        setContent {
            val dark = rememberAppearance().isDark()
            var splashVisible by remember { mutableStateOf(showBrandSplash) }
            CloudwindTheme(dark = dark, dynamic = false) {
                val page = CwTheme.colors.bgApp
                // The opening is dark. The bars and the window change together with the page that comes after it.
                LaunchedEffect(dark, splashVisible) {
                    val light = !dark && !splashVisible
                    WindowCompat.getInsetsController(window, window.decorView).run {
                        isAppearanceLightStatusBars = light
                        isAppearanceLightNavigationBars = light
                    }
                    if (!splashVisible) window.setBackgroundDrawable(ColorDrawable(page.toArgb()))
                }
                Surface(Modifier.fillMaxSize(), color = page) {
                    val ui by vm.state.collectAsState()
                    Box(Modifier.fillMaxSize()) {
                        Root(vm, onRequestNotificationsIfNeeded = ::requestReceiveNotificationsIfNeeded)
                        if (splashVisible) {
                            BrandSplashOverlay(
                                loaded = ui.loaded,
                                onFinished = { splashVisible = false },
                            )
                        }
                    }
                }
            }
        }
    }
}

@Composable
fun CloudwindTheme(
    dark: Boolean = false,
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
    // The collections stay usable when this phone is no longer one of the user's devices.
    var browsing by rememberSaveable { mutableStateOf(false) }
    LaunchedEffect(ui.paired) {
        if (ui.paired) browsing = false
        if (ui.paired) onRequestNotificationsIfNeeded()
    }
    // Refresh once on resume, then react immediately to in-process data change notifications
    // instead of polling SQLite and thumbnail files every 4 seconds while idle.
    LaunchedEffect(lifecycle) {
        lifecycle.repeatOnLifecycle(Lifecycle.State.RESUMED) {
            vm.refresh()
            vm.onForegroundResumed()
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
    LaunchedEffect(lifecycle) {
        lifecycle.repeatOnLifecycle(Lifecycle.State.STARTED) { vm.followCloud() }
    }
    val google = rememberLauncherForActivityResult(ActivityResultContracts.StartIntentSenderForResult()) { result ->
        val failed = result.data?.action == ActivityResultContracts.StartIntentSenderForResult.ACTION_INTENT_SENDER_REQUEST
        vm.signInAnswered(result.data.takeUnless { failed }, launchFailed = failed)
    }
    val chooser = rememberLauncherForActivityResult(ActivityResultContracts.StartActivityForResult()) { result ->
        val email = if (result.resultCode == Activity.RESULT_OK) result.data?.getStringExtra(AccountManager.KEY_ACCOUNT_NAME) else null
        vm.googleAccountChosen(email)
    }
    LaunchedEffect(lifecycle) {
        lifecycle.repeatOnLifecycle(Lifecycle.State.STARTED) {
            vm.googlePrompt.collect { prompt ->
                if (prompt == null || !vm.takeGooglePrompt(prompt)) return@collect
                when (prompt) {
                    GooglePrompt.Account -> try {
                        chooser.launch(googleAccountPicker())
                    } catch (_: ActivityNotFoundException) {
                        vm.googleAccountChosen(null, launchFailed = true)
                    }
                    is GooglePrompt.Consent -> try {
                        google.launch(IntentSenderRequest.Builder(prompt.intent).build())
                    } catch (_: ActivityNotFoundException) {
                        vm.signInAnswered(null, launchFailed = true)
                    }
                }
            }
        }
    }
    val signIn = { vm.signIn(false) }
    val switchAccount = { vm.signIn(true) }
    val hasLocalData = ui.shelfCategories.isNotEmpty() || ui.shelfItems.isNotEmpty()
    when {
        !ui.loaded -> Box(Modifier.fillMaxSize().background(CwTheme.colors.bgApp))
        ui.paired || browsing && hasLocalData -> ClipboardFirstHost(
            vm,
            ui,
            onPair = { browsing = false },
            onSignIn = signIn,
            onSwitchAccount = switchAccount,
        )
        else -> Pairing(vm, ui, onBrowse = { browsing = true }, onSignIn = signIn)
    }
    ui.cloud.pendingSwitch?.let { pending ->
        AccountSwitchSheet(
            pending = pending,
            busy = ui.cloud.busy,
            onConfirm = { saveCopy ->
                vm.confirmAccountSwitch(saveCopy) { msg -> vm.message(msg) }
            },
            onDismiss = vm::cancelAccountSwitch,
        )
    }
}

private fun scan(ctx: Context, vm: MainViewModel) {
    val opts = GmsBarcodeScannerOptions.Builder().setBarcodeFormats(Barcode.FORMAT_QR_CODE).build()
    GmsBarcodeScanning.getClient(ctx, opts).startScan()
        .addOnSuccessListener { code -> code.rawValue?.let(vm::pair) }
        .addOnFailureListener { vm.message("Couldn't open the scanner. Check the internet connection and try again, or paste the code instead.") }
}

@Composable
fun Pairing(vm: MainViewModel, ui: UiState, onBrowse: () -> Unit, onSignIn: () -> Unit) {
    val ctx = LocalContext.current
    PairingScreen(
        ui = ui,
        onScan = { scan(ctx, vm) },
        onPair = vm::pair,
        onBrowse = onBrowse,
        onSignIn = onSignIn,
    )
}

@Composable
fun PairingScreen(
    ui: UiState,
    onScan: () -> Unit,
    onPair: (String) -> Unit,
    onBrowse: () -> Unit = {},
    onSignIn: () -> Unit = {},
) {
    val col = CwTheme.colors
    var pasted by remember { mutableStateOf("") }
    var showManual by remember { mutableStateOf(false) }

    BoxWithConstraints(
        modifier = Modifier
            .fillMaxSize()
            .background(col.bgApp)
            .statusBarsPadding()
            .navigationBarsPadding()
            .imePadding(),
    ) {
        val viewportHeight = maxHeight
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(min = viewportHeight)
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 24.dp, vertical = 18.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
        // Quiet top brand mark
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.Center,
        ) {
            Image(painterResource(R.drawable.slipstream_logo), contentDescription = null, modifier = Modifier.size(22.dp))
            Spacer(Modifier.size(8.dp))
            Text(
                text = "Slipstream",
                fontSize = 16.sp,
                fontWeight = FontWeight.SemiBold,
                letterSpacing = (-0.4).sp,
                color = col.ink1,
            )
        }

        Spacer(Modifier.weight(1f, fill = true))
        Spacer(Modifier.height(24.dp))

        // Minimalist QR viewfinder emblem
        PairingQrEmblem(isDark = col.isDark, accent = col.accent)

        Spacer(Modifier.height(28.dp))

        Text(
            text = "Join your devices",
            fontSize = 28.sp,
            lineHeight = 33.sp,
            fontWeight = FontWeight.Bold,
            letterSpacing = (-0.8).sp,
            color = col.ink1,
            textAlign = TextAlign.Center,
        )

        Spacer(Modifier.height(8.dp))

        Text(
            text = "Open Add a device in Slipstream on your computer, then scan the QR code.",
            fontSize = 14.5.sp,
            lineHeight = 20.sp,
            color = col.ink2,
            textAlign = TextAlign.Center,
            modifier = Modifier.padding(horizontal = 12.dp),
        )

        if (ui.revokedByPc) {
            Spacer(Modifier.height(18.dp))
            val revokedFrom = ui.revokedPcName.ifBlank { "your computer" }
            Row(
                modifier = Modifier
                    .clip(RoundedCornerShape(12.dp))
                    .background(col.amberTint)
                    .border(0.5.dp, col.amber.copy(alpha = 0.35f), RoundedCornerShape(12.dp))
                    .padding(horizontal = 14.dp, vertical = 10.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    text = if (ui.sharedCollections) {
                        "This phone was removed from your devices. Scan the code on any of your computers to join again. Your collections are still here."
                    } else {
                        "This phone isn't connected to $revokedFrom. Open Add a device there and scan the new code."
                    },
                    fontSize = 12.5.sp,
                    lineHeight = 17.sp,
                    color = col.amber,
                    textAlign = TextAlign.Center,
                )
            }
        }

        Spacer(Modifier.weight(1.15f, fill = true))
        Spacer(Modifier.height(24.dp))

        (ui.message ?: ui.cloud.status.ifEmpty { null })?.let {
            Text(
                text = it,
                fontSize = 13.sp,
                lineHeight = 18.sp,
                color = if (ui.message == null && ui.cloud.busy) col.ink2 else col.red,
                textAlign = TextAlign.Center,
                modifier = Modifier.padding(bottom = 12.dp, start = 8.dp, end = 8.dp),
            )
        }

        // Primary thumb-zone Scan CTA (high-contrast white on dark, crisp ink on light)
        val ctaBg = col.accent
        val ctaFg = col.onAccent
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(min = 54.dp)
                .clip(RoundedCornerShape(16.dp))
                .background(if (ui.busy) ctaBg.copy(alpha = 0.65f) else ctaBg)
                .springClickable(enabled = !ui.busy, pressedScale = 0.98f, onClick = onScan)
                .padding(horizontal = 16.dp, vertical = 12.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.Center,
        ) {
            QrScanMiniIcon(tint = ctaFg, modifier = Modifier.size(18.dp))
            Spacer(Modifier.size(9.dp))
            Text(
                text = if (ui.busy) "Connecting…" else "Scan QR Code",
                fontSize = 16.sp,
                fontWeight = FontWeight.SemiBold,
                letterSpacing = (-0.2).sp,
                color = ctaFg,
            )
        }

        Spacer(Modifier.height(10.dp))

        if (ui.cloud.missing == null) {
            SheetFullButton(
                text = if (ui.cloud.busy) "Signing in…" else "Sign in with Google",
                onClick = onSignIn,
                modifier = Modifier.heightIn(min = 54.dp),
                bg = col.fillSecondary,
                fg = col.ink1,
                enabled = !ui.cloud.busy && !ui.busy,
                cornerRadius = 16.dp,
            )
            Text(
                text = "Gets the collections you back up. $NOT_ENCRYPTED",
                fontSize = 12.sp,
                lineHeight = 16.sp,
                color = col.ink2,
                textAlign = TextAlign.Center,
                modifier = Modifier.padding(horizontal = 12.dp, vertical = 8.dp),
            )
        }

        if (ui.sharedCollections && (ui.shelfCategories.isNotEmpty() || ui.shelfItems.isNotEmpty())) {
            Box(
                modifier = Modifier
                    .heightIn(min = 48.dp)
                    .clip(RoundedCornerShape(10.dp))
                    .clickable(onClick = onBrowse)
                    .padding(horizontal = 14.dp, vertical = 8.dp),
                contentAlignment = Alignment.Center,
            ) {
                Text(text = "Show my collections", fontSize = 13.5.sp, fontWeight = FontWeight.Medium, color = col.ink2)
            }
        }

        // Quiet manual paste disclosure
        Box(
            modifier = Modifier
                .heightIn(min = 48.dp)
                .clip(RoundedCornerShape(10.dp))
                .clickable { showManual = !showManual }
                .padding(horizontal = 14.dp, vertical = 8.dp),
            contentAlignment = Alignment.Center,
        ) {
            Text(
                text = if (showManual) "Hide" else "Paste a code instead",
                fontSize = 13.5.sp,
                fontWeight = FontWeight.Medium,
                color = col.ink2,
            )
        }

        AnimatedVisibility(
            visible = showManual,
            enter = fadeIn(tween(160)) + expandVertically(tween(200)),
            exit = fadeOut(tween(120)) + shrinkVertically(tween(180)),
        ) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(top = 8.dp)
                    .clip(RoundedCornerShape(16.dp))
                    .background(
                        if (col.isDark) {
                            Brush.verticalGradient(listOf(Color(0xFF191A1D), Color(0xFF141518)))
                        } else {
                            Brush.verticalGradient(listOf(col.bgCard, col.bgCard))
                        },
                    )
                    .border(0.5.dp, if (col.isDark) Color(0x14FFFFFF) else col.cardBorder, RoundedCornerShape(16.dp))
                    .padding(14.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                OutlinedTextField(
                    value = pasted,
                    onValueChange = { pasted = it },
                    placeholder = { Text("Paste the code from your computer", color = col.ink3, fontSize = 13.5.sp) },
                    modifier = Modifier.fillMaxWidth(),
                    singleLine = true,
                    shape = RoundedCornerShape(12.dp),
                    colors = OutlinedTextFieldDefaults.colors(
                        focusedBorderColor = col.accent,
                        unfocusedBorderColor = col.hairline,
                        focusedTextColor = col.ink1,
                        unfocusedTextColor = col.ink1,
                    ),
                )
                PillSecondaryButton(
                    text = if (ui.busy) "Connecting…" else "Connect",
                    onClick = { if (pasted.isNotBlank() && !ui.busy) onPair(pasted) },
                    modifier = Modifier.fillMaxWidth(),
                )
            }
        }

        Spacer(Modifier.height(6.dp))
        }
    }
}

@Composable
private fun PairingQrEmblem(
    isDark: Boolean,
    accent: Color,
) {
    val shape = RoundedCornerShape(28.dp)
    val bg = if (isDark) {
        Brush.verticalGradient(listOf(Color(0xFF191A1D), Color(0xFF16171A), Color(0xFF141518)))
    } else {
        Brush.verticalGradient(listOf(Color(0xFFFFFFFF), Color(0xFFF3F4F8)))
    }
    val border = if (isDark) Color(0x16FFFFFF) else Color(0x12000000)
    val bracketColor = if (isDark) Color(0xFFD0D5DE) else Color(0xFF2C313A)
    val matrixColor = if (isDark) Color(0xFF8E96A4) else Color(0xFF5A6270)

    Box(
        modifier = Modifier
            .size(132.dp)
            .clip(shape)
            .background(bg)
            .border(0.75.dp, border, shape),
        contentAlignment = Alignment.Center,
    ) {
        Canvas(modifier = Modifier.size(72.dp)) {
            val w = size.width
            val h = size.height
            val stroke = 2.6.dp.toPx()
            val arm = 15.dp.toPx()
            val inset = 2.dp.toPx()
            val cr = CornerRadius(3.dp.toPx(), 3.dp.toPx())

            // Four sleek corner viewfinder brackets
            fun bracket(x1: Float, y1: Float, dx: Float, dy: Float) {
                drawLine(bracketColor, Offset(x1, y1), Offset(x1 + dx, y1), strokeWidth = stroke, cap = StrokeCap.Round)
                drawLine(bracketColor, Offset(x1, y1), Offset(x1, y1 + dy), strokeWidth = stroke, cap = StrokeCap.Round)
            }
            bracket(inset, inset, arm, arm)
            bracket(w - inset, inset, -arm, arm)
            bracket(inset, h - inset, arm, -arm)
            bracket(w - inset, h - inset, -arm, -arm)

            // Minimal geometric QR finder squares inside
            val box = 15.dp.toPx()
            val pad = 16.dp.toPx()
            val innerStroke = Stroke(width = 2.dp.toPx())
            drawRoundRect(matrixColor, topLeft = Offset(pad, pad), size = Size(box, box), cornerRadius = cr, style = innerStroke)
            drawRoundRect(matrixColor, topLeft = Offset(w - pad - box, pad), size = Size(box, box), cornerRadius = cr, style = innerStroke)
            drawRoundRect(matrixColor, topLeft = Offset(pad, h - pad - box), size = Size(box, box), cornerRadius = cr, style = innerStroke)

            // Subtle accent dot in bottom-right quadrant
            val dot = 6.dp.toPx()
            drawRoundRect(
                color = accent,
                topLeft = Offset(w - pad - box + 4.dp.toPx(), h - pad - box + 4.dp.toPx()),
                size = Size(dot, dot),
                cornerRadius = CornerRadius(2.dp.toPx(), 2.dp.toPx()),
            )
            drawRoundRect(
                color = matrixColor.copy(alpha = 0.7f),
                topLeft = Offset(w - pad - dot, h - pad - box),
                size = Size(4.dp.toPx(), 4.dp.toPx()),
                cornerRadius = CornerRadius(1.dp.toPx(), 1.dp.toPx()),
            )
        }
    }
}

@Composable
private fun QrScanMiniIcon(
    tint: Color,
    modifier: Modifier = Modifier,
) {
    Canvas(modifier = modifier) {
        val w = size.width
        val h = size.height
        val s = 1.8.dp.toPx()
        val a = w * 0.28f
        val i = s * 0.5f
        fun corner(x: Float, y: Float, dx: Float, dy: Float) {
            drawLine(tint, Offset(x, y), Offset(x + dx, y), strokeWidth = s, cap = StrokeCap.Round)
            drawLine(tint, Offset(x, y), Offset(x, y + dy), strokeWidth = s, cap = StrokeCap.Round)
        }
        corner(i, i, a, a)
        corner(w - i, i, -a, a)
        corner(i, h - i, a, -a)
        corner(w - i, h - i, -a, -a)
        drawLine(tint, Offset(w * 0.25f, h * 0.5f), Offset(w * 0.75f, h * 0.5f), strokeWidth = s, cap = StrokeCap.Round)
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
    data object Collections : MainRoute
    /** [back] is the page it was opened from. */
    data class Clips(val filter: ClipsFilter, val back: MainRoute = Home) : MainRoute
    data object Settings : MainRoute
}

private fun shareTextIntent(text: String): Intent = Intent.createChooser(
    Intent(Intent.ACTION_SEND).apply {
        type = "text/plain"
        putExtra(Intent.EXTRA_TEXT, text)
    },
    "Share clip",
)

private fun shareFileIntent(file: KeptFile.Ready): Intent = Intent.createChooser(
    Intent(Intent.ACTION_SEND).apply {
        type = file.mime
        putExtra(Intent.EXTRA_STREAM, file.uri)
        addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
    },
    "Share clip",
)

@Composable
fun ClipboardFirstHost(
    vm: MainViewModel,
    ui: UiState,
    onPair: () -> Unit = {},
    onSignIn: () -> Unit = {},
    onSwitchAccount: () -> Unit = {},
) {
    val ctx = LocalContext.current
    val scope = rememberCoroutineScope()
    val col = CwTheme.colors

    var route by remember { mutableStateOf<MainRoute>(MainRoute.Home) }
    val homePage = rememberLazyListState()
    val homeRecent = rememberLazyListState()
    var collectionsPage by remember { mutableStateOf(LazyListState()) }
    var selectedClipId by remember { mutableStateOf<String?>(null) }
    var movingQuarantined by remember { mutableStateOf<QuarantinedShelfOp?>(null) }
    var editingCategory by remember { mutableStateOf<ShelfCategory?>(null) }
    var editingAll by remember { mutableStateOf(false) }
    var showNewCategory by remember { mutableStateOf(false) }
    var showSignOutChoice by remember { mutableStateOf(false) }
    var pendingBackupOff by remember { mutableStateOf<PendingBackupOff?>(null) }
    var homePcSheetOpen by remember { mutableStateOf(false) }
    var toastText by remember { mutableStateOf<String?>(null) }
    var toastUndo by remember { mutableStateOf<(() -> Unit)?>(null) }
    var toastDone by remember { mutableStateOf(false) }
    var toastTimer by remember { mutableStateOf<Job?>(null) }
    var pendingPickerCategoryId by rememberSaveable { mutableStateOf<String?>(null) }
    var openDevice by remember { mutableStateOf<DeviceRow?>(null) }
    var sendingTo by remember { mutableStateOf<Pair<List<SendTarget>, List<Uri>>?>(null) }
    var oversizedCategoryPick by remember { mutableStateOf<Triple<String, Long, List<Uri>>?>(null) }
    var lockingCategory by remember { mutableStateOf<ShelfCategory?>(null) }
    var noScreenLock by remember { mutableStateOf(false) }

    // The picture in the list of recent apps and screenshots show nothing of what is unlocked.
    val secret = ui.lockedOpen || ui.revealed != null
    DisposableEffect(secret) {
        val window = (ctx as? Activity)?.window
        if (secret) window?.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        onDispose { if (secret) window?.clearFlags(WindowManager.LayoutParams.FLAG_SECURE) }
    }

    /** Only something that is [done] gets the check mark. */
    fun showToast(msg: String, done: Boolean = false, onUndo: (() -> Unit)? = null) {
        toastText = msg
        toastUndo = onUndo
        toastDone = done || onUndo != null
        toastTimer?.cancel()
        toastTimer = scope.launch {
            delay(if (onUndo != null) 4200 else 2300L + (msg.length - 40).coerceIn(0, 100) * 50)
            toastText = null
            toastUndo = null
        }
    }

    LaunchedEffect(ui.message) {
        ui.message?.let {
            showToast(it)
            vm.message(null)
        }
    }

    suspend fun unlocked(reason: String): Boolean = when (val result = Unlock.ask(ctx, reason)) {
        UnlockResult.Unlocked -> true
        UnlockResult.Cancelled -> false
        UnlockResult.NoScreenLock -> { noScreenLock = true; false }
        is UnlockResult.Failed -> { showToast(result.message); false }
    }

    /** One unlock opens all of them. */
    fun openLocked() {
        if (!ui.hasLockKey) return showToast(KEY_ON_ITS_WAY)
        if (!ui.lockedOpen) scope.launch { if (unlocked("Unlock your locked collections")) vm.openLocked() }
    }

    /** Protected items ask every time, until they are shown. */
    suspend fun mayRead(item: ShelfItem, reason: String = "Unlock this secret first"): Boolean = item.secret == null || unlocked(reason)

    val alone = ui.devices.isNotEmpty() && ui.devices.none { it.computer }

    fun syncNow() {
        showToast(if (alone || ui.cloud.email != null) "Syncing…" else "Syncing with ${ui.pcName.ifBlank { "computer" }}…")
        vm.syncShelfNow { msg, done -> showToast(msg, done) }
    }


    /** The file of a clip, kept on the phone. Says so only when it has to be downloaded. */
    suspend fun keptFile(item: ShelfItem): KeptFile.Ready? {
        if (!vm.isFileHere(item)) {
            showToast("Downloading from ${if (item.sha256 in ui.onlyInCloud && !ui.pcOnNetwork) "Google Drive" else ui.pcName.ifBlank { "computer" }}…")
        }
        return when (val file = vm.keepClipFile(item)) {
            is KeptFile.Failed -> null.also { showToast(file.message) }
            is KeptFile.Ready -> file
        }
    }

    /** A decrypted copy for one other app. It is wiped again. */
    suspend fun openedFile(item: ShelfItem): KeptFile.Ready? = when (val file = vm.lockedFile(item)) {
        is KeptFile.Failed -> null.also { showToast(file.message) }
        is KeptFile.Ready -> file.also { OpenedFiles.handedOver() }
    }

    fun quickSend(uris: List<Uri>) {
        if (!ui.paired) return onPair()
        if (alone) return showToast("Connect a computer in Settings to send files to it")
        val choices = vm.sendChoices()
        if (choices.isEmpty()) vm.quickSendPickedFiles(uris) { msg -> showToast(msg) } else sendingTo = choices to uris
    }

    val filePickerLauncher = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.OpenMultipleDocuments(),
    ) { uris ->
        val targetCategoryId = pendingPickerCategoryId
        pendingPickerCategoryId = null
        if (uris.isEmpty()) return@rememberLauncherForActivityResult
        if (targetCategoryId == null) {
            quickSend(uris)
        } else {
            val catName = ui.shelfCategories.firstOrNull { it.id == targetCategoryId }?.name ?: "collection"
            vm.addPickedFilesToCategory(targetCategoryId, catName, uris) { outcome ->
                when (outcome) {
                    is CategoryAddOutcome.Added -> showToast(outcome.toastMessage(), done = true)
                    is CategoryAddOutcome.TooLarge -> oversizedCategoryPick = Triple(outcome.fileName, outcome.sizeBytes, uris)
                    CategoryAddOutcome.Empty -> Unit
                    CategoryAddOutcome.NotPaired, is CategoryAddOutcome.Error -> showToast(outcome.toastMessage())
                }
            }
        }
    }

    val restoreLauncher = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.OpenDocument(),
    ) { uri ->
        if (uri != null) vm.restoreFromCopy(uri) { msg -> showToast(msg) }
    }

    fun launchFilePicker(categoryId: String?) {
        pendingPickerCategoryId = categoryId
        try {
            filePickerLauncher.launch(arrayOf("*/*"))
        } catch (_: ActivityNotFoundException) {
            pendingPickerCategoryId = null
            showToast("This phone has no app for picking files")
        }
    }

    val homeActions = rememberHomeActions(vm, onToast = ::showToast)

    BackHandler(enabled = route != MainRoute.Home || !ui.paired) {
        if (route != MainRoute.Home) route = (route as? MainRoute.Clips)?.back ?: MainRoute.Home else onPair()
    }

    fun openClips(filter: ClipsFilter, back: MainRoute) {
        route = MainRoute.Clips(filter, back)
        if (filter is ClipsFilter.Collection && ui.isLocked(filter.categoryId) && ui.hasLockKey) openLocked()
    }

    Box(Modifier.fillMaxSize().background(col.bgApp)) {
        when (val r = route) {
            MainRoute.Home -> ShelfHomeScreen(
                ui = ui,
                onOpenClips = { openClips(it, back = MainRoute.Home) },
                onOpenCollections = {
                    collectionsPage = LazyListState()
                    route = MainRoute.Collections
                },
                onNewCollection = { showNewCategory = true },
                onEditCollection = { cat -> editingCategory = cat },
                onEditAll = { editingAll = true },
                onOpenSettings = { route = MainRoute.Settings },
                onSyncNow = ::syncNow,
                onMoveQuarantined = { q -> movingQuarantined = q },
                onQuickSendQuarantined = { q ->
                    vm.quickSendQuarantined(q) { msg -> showToast(msg) }
                },
                onDeleteQuarantined = { q ->
                    vm.deleteQuarantined(q.opId)
                    showToast("Removed unsynced item", done = true)
                },
                onSendFiles = { launchFilePicker(categoryId = null) },
                onSelectClip = { item -> selectedClipId = item.id },
                onRequestThumb = vm::requestThumb,
                onLocalPicture = vm::localPicture,
                fromPcActions = homeActions,
                pageState = homePage,
                recentState = homeRecent,
            )

            MainRoute.Collections -> CollectionsScreen(
                ui = ui,
                onBack = { route = MainRoute.Home },
                onOpenClips = { openClips(it, back = MainRoute.Collections) },
                onNewCollection = { showNewCategory = true },
                onEditCollection = { cat -> editingCategory = cat },
                onEditAll = { editingAll = true },
                pageState = collectionsPage,
            )

            is MainRoute.Clips -> ClipsGridScreen(
                ui = ui,
                filter = r.filter,
                homeActions = homeActions,
                onBack = { route = r.back },
                onSelectClip = { item -> selectedClipId = item.id },
                onRequestThumb = vm::requestThumb,
                onSearchIds = vm::searchShelfIds,
                onAddFilesToCategory = { catId -> launchFilePicker(categoryId = catId) },
                onUnlock = ::openLocked,
                onLockNow = vm::closeLocked,
                onLoadPicture = { vm.lockedPicture(it, large = false) },
                onEditAll = if (r.filter == ClipsFilter.All && ui.sharedCollections) { { editingAll = true } } else null,
            )

            MainRoute.Settings -> SettingsScreen(
                ui = ui,
                onBack = { route = MainRoute.Home },
                onSetDeviceName = { name ->
                    vm.setDeviceName(name)
                    showToast("Device name updated", done = true)
                },
                onSyncNow = ::syncNow,
                onOpenHomePc = { if (ui.paired) homePcSheetOpen = true else onPair() },
                onOpenDevice = { openDevice = it },
                cloud = CloudActions(
                    signIn = onSignIn,
                    switchAccount = onSwitchAccount,
                    syncNow = vm::syncCloudNow,
                    signOut = { showSignOutChoice = true },
                    retryDeletion = { vm.deleteCloudBackup { showToast(it) } },
                    resumeBackup = { vm.resumeCloudBackup { showToast(it) } },
                    scan = { scan(ctx, vm) },
                    restoreFromCopy = {
                        try {
                            restoreLauncher.launch(arrayOf("application/zip", "*/*"))
                        } catch (_: ActivityNotFoundException) {
                            showToast("This phone has no app for picking files")
                        }
                    },
                ),
                onOpenNotifications = homeActions.notificationSettings,
                appearance = rememberAppearance(),
                onSetAppearance = { Settings(ctx).appearance = it },
                onSetInstantReceive = { enabled ->
                    vm.setInstantReceive(enabled)
                    showToast(if (enabled) "Instant Receive on" else "Instant Receive off", done = true)
                },
            )

        }

        // ---- Clip Detail Bottom Sheet ----
        val selectedClip = selectedClipId?.let(ui::clip)
        LaunchedEffect(selectedClipId) { if (ui.revealed != null && ui.revealed.id != selectedClipId) vm.hideRevealed() }
        if (selectedClip != null) {
            /** In a locked collection, and not only protected by itself. */
            val inLocked = selectedClip.locked && ui.revealed?.id != selectedClip.id
            var picture by remember(selectedClip.id, selectedClip.locked) { mutableStateOf<ByteArray?>(null) }
            if (selectedClip.locked && selectedClip.has_thumb) LaunchedEffect(selectedClip.id, selectedClip.updated) {
                picture = vm.lockedPicture(selectedClip, large = false)
                vm.lockedPicture(selectedClip, large = true)?.let { picture = it }
            }
            /** Puts it into a collection that shows nothing of it. This never asks for the unlock. */
            fun intoLocked(id: String): Boolean {
                if (!ui.isLocked(id)) return false
                if (!ui.hasLockKey) showToast(KEY_ON_ITS_WAY) else {
                    vm.addItemToCategory(selectedClip, id)
                    showToast("Moved to ${ui.shelfCategories.first { it.id == id }.name}", done = true)
                    if (!inLocked) selectedClipId = null
                }
                return true
            }
            fun deleteClip(place: String?) {
                scope.launch {
                    if (!mayRead(selectedClip, "Confirm it's you to delete this protected item")) return@launch
                    if (vm.scheduleDeleteItems(listOf(selectedClip), place)) selectedClipId = null
                }
            }
            fun outOfLocked(id: String) {
                val name = if (id == SharedLibrary.ALL_UID) "All" else ui.shelfCategories.firstOrNull { it.id == id }?.name ?: "collection"
                vm.moveOutOfLocked(selectedClip, id) {
                    selectedClipId = null
                    showToast("Moved to $name", done = true)
                }
            }
            val activePlace = when (val cur = route) {
                is MainRoute.Clips -> when (val f = cur.filter) {
                    ClipsFilter.All -> if (ui.sharedCollections) SharedLibrary.ALL_UID else null
                    is ClipsFilter.Collection -> f.categoryId
                    else -> null
                }
                else -> null
            }
            ClipDetailSheet(
                item = selectedClip,
                categories = ui.shelfCategories,
                thumbPath = ui.shelfThumbPaths[selectedClip.id],
                inCloud = selectedClip.sha256 in ui.onlyInCloud,
                savedHere = SavedFiles.key(selectedClip) in ui.savedFiles,
                picture = picture,
                onShow = { scope.launch { if (mayRead(selectedClip)) vm.reveal(selectedClip) } },
                protected = !inLocked && (selectedClip.secret != null || selectedClip.locked),
                onProtect = if (!ui.sharedCollections || inLocked) null else {
                    {
                        when {
                            selectedClip.secret != null || selectedClip.locked -> scope.launch {
                                if (mayRead(selectedClip)) vm.unprotect(selectedClip) { showToast("Unprotected", done = true) }
                            }
                            !Unlock.hasScreenLock(ctx) -> noScreenLock = true
                            else -> vm.protect(selectedClip) { showToast("Protected", done = true) }
                        }
                    }
                },
                onDismiss = { selectedClipId = null },
                onMoveCategory = { newCatId ->
                    if (intoLocked(newCatId)) return@ClipDetailSheet
                    vm.moveItemCategory(selectedClip, newCatId)
                    val targetName = ui.shelfCategories.firstOrNull { it.id == newCatId }?.name ?: "collection"
                    showToast("Moved to $targetName", done = true)
                },
                onAddCategory = { addCatId ->
                    if (intoLocked(addCatId)) return@ClipDetailSheet
                    if (inLocked) return@ClipDetailSheet outOfLocked(addCatId)
                    vm.addItemToCategory(selectedClip, addCatId)
                    val targetName = if (addCatId == SharedLibrary.ALL_UID) "All"
                    else ui.shelfCategories.firstOrNull { it.id == addCatId }?.name ?: "collection"
                    showToast("Added to $targetName", done = true)
                },
                onRemoveCategory = { removeCatId ->
                    val isLast = if (ui.sharedCollections) selectedClip.placesCount <= 1 else selectedClip.effectiveCategories.size <= 1
                    if (!isLast) {
                        val targetName = if (removeCatId == SharedLibrary.ALL_UID) "All"
                        else ui.shelfCategories.firstOrNull { it.id == removeCatId }?.name ?: "collection"
                        vm.removeItemFromCategory(selectedClip, removeCatId)
                        showToast(
                            "Removed from $targetName",
                            done = true,
                            onUndo = if (ui.sharedCollections) { { vm.restoreItem(selectedClip.id, listOf(removeCatId)) } } else null,
                        )
                    }
                },
                multiCategory = ui.pcMultiCategory || ui.sharedCollections,
                showAllInPicker = ui.sharedCollections,
                onToggleFavorite = { vm.toggleFavorite(selectedClip) },
                currentPlace = activePlace,
                onDeleteFromPlace = if (ui.sharedCollections && activePlace != null) {
                    {
                        deleteClip(activePlace)
                    }
                } else null,
                onDeleteEverywhere = {
                    deleteClip(null)
                },
                onDelete = {
                    deleteClip(null)
                },
                onCopy = { resolvedText ->
                    scope.launch {
                        if (selectedClip.secret != null || selectedClip.locked) {
                            if (!mayRead(selectedClip)) return@launch
                            if (selectedClip.secret == null && selectedClip.isFileClip) {
                                when (val file = vm.saveLockedFile(selectedClip)) {
                                    is KeptFile.Failed -> showToast(file.message)
                                    is KeptFile.Ready -> showToast("Saved in Downloads › Slipstream", done = true)
                                }
                            } else {
                                val text = resolvedText ?: vm.readLocked(selectedClip)?.text ?: return@launch
                                FromPcIntents.copySecret(ctx, text)
                                showToast("Copied to clipboard", done = true)
                            }
                            return@launch
                        }
                        when (selectedClip.kind) {
                            ShelfSync.KIND_FILE, ShelfSync.KIND_IMAGE -> {
                                keptFile(selectedClip)?.let {
                                    showToast(if (it.saved) "Saved in Downloads › Slipstream" else "Couldn't save the file to Downloads. Check the free space on this phone.", done = it.saved)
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
                                    showToast("Copied to clipboard", done = true)
                                }
                            }
                        }
                    }
                },
                onOpen = {
                    scope.launch {
                        var link = (selectedClip.url ?: selectedClip.text).takeIf { selectedClip.kind == ShelfSync.KIND_LINK }
                        if (selectedClip.secret != null || selectedClip.locked) {
                            if (!mayRead(selectedClip)) return@launch
                            if (link == null) {
                                val content = if (selectedClip.isFileClip) null else vm.readLocked(selectedClip) ?: return@launch
                                link = content?.text
                                if (link == null) {
                                    openedFile(selectedClip)?.let { file ->
                                        val view = Intent(Intent.ACTION_VIEW).setDataAndType(file.uri, file.mime).addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                                        try {
                                            ctx.startActivity(view)
                                        } catch (_: Exception) {
                                            showToast("No app on this phone can open that")
                                        }
                                    }
                                    return@launch
                                }
                            }
                        }
                        if (link != null) {
                            val url: String = link
                            if (url.isNotBlank()) {
                                try {
                                    require(OutboxActions.opensInBrowser(url))
                                    ctx.startActivity(FromPcIntents.openLink(url))
                                } catch (_: Exception) {
                                    showToast("Couldn't open link")
                                }
                            }
                        } else {
                            keptFile(selectedClip)?.let { file ->
                                val intent = Intent(Intent.ACTION_VIEW)
                                    .setDataAndType(file.uri, file.mime)
                                    .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                                try {
                                    ctx.startActivity(intent)
                                } catch (_: Exception) {
                                    showToast("No app on this phone can open that")
                                }
                            }
                        }
                    }
                },
                onShare = { resolvedText ->
                    scope.launch {
                        if (selectedClip.secret != null || selectedClip.locked) {
                            if (!mayRead(selectedClip)) return@launch
                            val text = if (selectedClip.isFileClip) null else resolvedText ?: (vm.readLocked(selectedClip) ?: return@launch).text
                            if (text != null) ctx.startActivity(shareTextIntent(text)) else openedFile(selectedClip)?.let { file ->
                                ctx.startActivity(shareFileIntent(file))
                            }
                            return@launch
                        }
                        when (selectedClip.kind) {
                            ShelfSync.KIND_FILE, ShelfSync.KIND_IMAGE -> {
                                keptFile(selectedClip)?.let { file ->
                                    ctx.startActivity(shareFileIntent(file))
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
                switches = ui.sharedCollections,
                onSave = { name, hex, switches ->
                    if (currentEdit == null) {
                        vm.createCategory(name, hex, switches)
                        showToast("Created $name", done = true)
                    } else if (ui.sharedCollections && currentEdit.cloud && !switches.cloud && ui.anyDeviceSignedIn) {
                        pendingBackupOff = PendingBackupOff.Collection(currentEdit.id, name, hex, switches)
                    } else {
                        vm.updateCategory(currentEdit.id, name, hex, switches.takeIf { ui.sharedCollections })
                        showToast("Updated $name", done = true)
                    }
                    showNewCategory = false
                    editingCategory = null
                },
                onDelete = currentEdit?.let { cat ->
                    {
                        editingCategory = null
                        scope.launch {
                            val allowed = !cat.locked || vm.state.value.lockedOpen || unlocked("Confirm it's you to delete this locked collection")
                            if (allowed) vm.scheduleDeleteCategory(cat)
                        }
                    }
                },
                lock = {
                    if (currentEdit != null && ui.sharedCollections) CollectionLockRows(
                        lock = if (!currentEdit.locked) CollectionLock.NONE else if (ui.lockedOpen) CollectionLock.OPEN else CollectionLock.CLOSED,
                        onLock = {
                            editingCategory = null
                            if (currentEdit.shared) lockingCategory = currentEdit
                            else showToast("Turn on \"Sync with your devices\" for this collection before you lock it")
                        },
                        onUnlock = {
                            editingCategory = null
                            route = MainRoute.Clips(ClipsFilter.Collection(currentEdit.id), back = if (route == MainRoute.Collections) route else MainRoute.Home)
                            openLocked()
                        },
                        onLockNow = {
                            editingCategory = null
                            vm.closeLocked()
                        },
                        onRemoveLock = {
                            editingCategory = null
                            if (!ui.hasLockKey) showToast(KEY_ON_ITS_WAY) else scope.launch {
                                if (vm.state.value.lockedOpen || unlocked("Confirm it's you to remove this lock")) {
                                    vm.removeCategoryLock(currentEdit.id) { showToast("${currentEdit.name} is no longer locked", done = true) }
                                }
                            }
                        },
                    )
                },
            )
        }

        // ---- Lock a Collection ----
        val locking = lockingCategory
        if (locking != null) {
            LockCollectionSheet(
                name = locking.name,
                onLock = {
                    lockingCategory = null
                    if (!Unlock.hasScreenLock(ctx)) noScreenLock = true else scope.launch {
                        // Asked once at the start, so that nobody locks what this phone can't unlock.
                        if (vm.state.value.hasLockKey || unlocked("Confirm it's you to lock a collection")) {
                            vm.lockCategory(locking.id) { showToast("${locking.name} is locked", done = true) }
                        }
                    }
                },
                onDismiss = { lockingCategory = null },
            )
        }
        if (noScreenLock) {
            NoScreenLockSheet(
                onOpenSettings = {
                    noScreenLock = false
                    Unlock.openSettings(ctx)
                },
                onDismiss = { noScreenLock = false },
            )
        }

        // ---- Built-in All Switches Sheet ----
        if (editingAll) {
            AllSwitchesSheet(
                switches = ui.allSwitches,
                onDismiss = { editingAll = false },
                onSave = { next ->
                    editingAll = false
                    if (ui.allSwitches.cloud && !next.cloud && ui.anyDeviceSignedIn) {
                        pendingBackupOff = PendingBackupOff.All(next)
                    } else {
                        vm.updateAllSwitches(next.shared, next.cloud)
                        showToast("Updated All settings", done = true)
                    }
                },
            )
        }

        // ---- Turning Backup Off: Keep or Remove from Drive (Section 4) ----
        val backupOff = pendingBackupOff
        if (backupOff != null) {
            BackupOffChoiceSheet(
                targetName = backupOff.displayName,
                onKeepInDrive = {
                    pendingBackupOff = null
                    when (backupOff) {
                        is PendingBackupOff.Collection -> {
                            vm.updateCategory(backupOff.id, backupOff.name, backupOff.color, backupOff.switches, removeFromDrive = false)
                            showToast("Updated ${backupOff.name}", done = true)
                        }
                        is PendingBackupOff.All -> {
                            vm.updateAllSwitches(backupOff.switches.shared, backupOff.switches.cloud, removeFromDrive = false)
                            showToast("Updated All settings", done = true)
                        }
                    }
                },
                onRemoveFromDrive = {
                    pendingBackupOff = null
                    when (backupOff) {
                        is PendingBackupOff.Collection -> {
                            vm.updateCategory(backupOff.id, backupOff.name, backupOff.color, backupOff.switches, removeFromDrive = true)
                            showToast("Removing ${backupOff.name} from Google Drive")
                        }
                        is PendingBackupOff.All -> {
                            vm.updateAllSwitches(backupOff.switches.shared, backupOff.switches.cloud, removeFromDrive = true)
                            showToast("Removing All from Google Drive")
                        }
                    }
                },
                onDismiss = { pendingBackupOff = null },
            )
        }

        // ---- Sign Out Choice: Keep or Delete Backup (Section 4) ----
        if (showSignOutChoice && ui.cloud.email != null) {
            SignOutChoiceSheet(
                email = ui.cloud.email,
                busy = ui.cloud.busy,
                onKeepBackup = {
                    showSignOutChoice = false
                    vm.signOut(deleteBackup = false)
                },
                onDeleteBackup = {
                    showSignOutChoice = false
                    vm.signOut(deleteBackup = true) { err -> showToast(err) }
                },
                onDeleteBackupOnly = {
                    showSignOutChoice = false
                    vm.deleteCloudBackup { showToast(it) }
                },
                onDismiss = { showSignOutChoice = false },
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
                    showToast("Moved to ${cat.name}", done = true)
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

        // ---- One of the user's devices (opened from Settings) ----
        val device = openDevice?.let { open -> ui.devices.firstOrNull { it.id == open.id } }
        if (device != null) {
            DeviceSheet(
                device = device,
                cloud = ui.cloud.email != null,
                onDismiss = { openDevice = null },
                onRemove = {
                    if (device.thisPhone) {
                        vm.unpair()
                        showToast("Leaving your devices…")
                    } else {
                        vm.removeDevice(device.id)
                        showToast("Removed ${device.name}", done = true)
                    }
                },
            )
        }

        // ---- Quick Send with several computers in reach ----
        val sending = sendingTo
        if (sending != null) {
            SendTargetSheet(
                computers = sending.first,
                onPick = { target ->
                    sendingTo = null
                    vm.quickSendPickedFiles(sending.second, target) { msg -> showToast(msg) }
                },
                onDismiss = { sendingTo = null },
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
                    quickSend(oversized.third)
                },
                onDismiss = { oversizedCategoryPick = null },
            )
        }

        // ---- Floating Top Toast ----
        val activeUndo = ui.pendingUndo
        val shownToastText = activeUndo?.message ?: toastText
        val shownUndoAction: (() -> Unit)? = if (activeUndo != null) { { vm.undoPendingDelete() } } else toastUndo
        AnimatedVisibility(
            visible = shownToastText != null,
            enter = fadeIn(tween(180)) + slideInVertically(spring(dampingRatio = 0.72f, stiffness = 460f)) { -it },
            exit = fadeOut(tween(160)) + slideOutVertically(spring(stiffness = 500f)) { -it },
            modifier = Modifier
                .align(Alignment.TopCenter)
                .statusBarsPadding()
                .padding(top = 12.dp, start = 20.dp, end = 20.dp),
        ) {
            Row(
                modifier = Modifier
                    .shadow(12.dp, RoundedCornerShape(20.dp))
                    .clip(RoundedCornerShape(20.dp))
                    .background(col.toastBg)
                    .padding(horizontal = 15.dp, vertical = 9.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                if (toastDone || activeUndo != null) Box(
                    Modifier
                        .size(20.dp)
                        .clip(CircleShape)
                        .background(col.greenSolid),
                    contentAlignment = Alignment.Center,
                ) {
                    CheckSmallIcon(Color.White, Modifier.size(11.dp))
                }
                Text(
                    text = shownToastText.orEmpty(),
                    fontSize = 13.5.sp,
                    fontWeight = FontWeight.Medium,
                    color = col.toastInk,
                    lineHeight = 18.sp,
                    maxLines = 5,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f, fill = false),
                )
                if (shownUndoAction != null) {
                    Text(
                        text = "Undo",
                        fontSize = 13.5.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = col.toastInk,
                        modifier = Modifier
                            .clip(CircleShape)
                            .background(Color(0x2EFFFFFF))
                            .clickable {
                                if (activeUndo == null) {
                                    toastText = null
                                    toastUndo = null
                                }
                                shownUndoAction()
                            }
                            .padding(horizontal = 11.dp, vertical = 5.dp),
                    )
                }
            }
        }
    }
}

private sealed interface PendingBackupOff {
    val displayName: String
    data class Collection(val id: String, val name: String, val color: String?, val switches: CollectionSwitches) : PendingBackupOff {
        override val displayName: String get() = name
    }
    data class All(val switches: CollectionSwitches) : PendingBackupOff {
        override val displayName: String get() = "All"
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

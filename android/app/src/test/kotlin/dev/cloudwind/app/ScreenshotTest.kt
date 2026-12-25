package dev.cloudwind.app

import app.cash.paparazzi.DeviceConfig
import app.cash.paparazzi.Paparazzi
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.GenericShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ColorFilter
import androidx.compose.ui.graphics.Shape
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlin.math.PI
import kotlin.math.abs
import kotlin.math.cos
import kotlin.math.pow
import kotlin.math.sign
import kotlin.math.sin
import org.junit.Rule
import org.junit.Test

/** Renders the real screens with sample data to PNGs (no phone needed). Run: ./gradlew :app:recordPaparazziDebug */
class ScreenshotTest {
    @get:Rule
    val paparazzi = Paparazzi(
        // Standard phone viewport so the floating pill tab bar anchors naturally at the bottom.
        deviceConfig = DeviceConfig.PIXEL_5,
        theme = "android:Theme.Material.Light.NoActionBar",
    )

    private val now = 1_795_800_000L

    @Test
    fun pairing() = paparazzi.snapshot {
        CloudwindTheme(dark = true, dynamic = false) { Surface(Modifier.fillMaxSize()) { PairingScreen(UiState(), {}, {}) } }
    }

    @Test
    fun pairing_connecting() = paparazzi.snapshot {
        CloudwindTheme(dark = true, dynamic = false) {
            Surface(Modifier.fillMaxSize()) { PairingScreen(UiState(busy = true), {}, {}) }
        }
    }

    @Test
    fun pairing_different_google() = paparazzi.snapshot {
        CloudwindTheme(dark = true, dynamic = false) {
            Surface(Modifier.fillMaxSize()) {
                PairingScreen(
                    UiState(message = "These devices use different Google accounts. Sign in with the same one on both."),
                    {},
                    {},
                )
            }
        }
    }

    @Test
    fun pairing_code_closed() = paparazzi.snapshot {
        CloudwindTheme(dark = true, dynamic = false) {
            Surface(Modifier.fillMaxSize()) {
                PairingScreen(
                    UiState(message = "That code is no longer shown. Open Add a device on the other computer again."),
                    {},
                    {},
                )
            }
        }
    }

    @Test
    fun from_pc_card() = paparazzi.snapshot {
        val items = listOf(
            ReceivedEntry("1".repeat(32), "link", "https://example.com/recipes/pasta", "https://example.com/recipes/pasta", at = now - 40),
            ReceivedEntry("2".repeat(32), "file", "Boarding pass.pdf", null, "content://media/external/downloads/7", "application/pdf", 182_000, now - 600),
            ReceivedEntry("3".repeat(32), "text", "Wi-Fi password for the guest network is on the fridge", "Wi-Fi password for the guest network is on the fridge", at = now - 7200),
            ReceivedEntry("4".repeat(32), "file", "field-notes.jpg", mime = "image/jpeg"),
            ReceivedEntry("5".repeat(32), "file", "studio-walkthrough.mp4", mime = "video/mp4"),
        )
        CloudwindTheme(dark = true, dynamic = false) {
            Surface(Modifier.fillMaxSize()) {
                dev.cloudwind.app.ui.ClipsGridScreen(
                    ui = UiState(nowSecs = now, pcName = "Studio PC", fromPc = items, notificationsOn = false),
                    filter = dev.cloudwind.app.ui.ClipsFilter.FromPc,
                    homeActions = HomeActions(),
                    onBack = {},
                    onSelectClip = {},
                    onRequestThumb = {},
                )
            }
        }
    }

    private fun sampleShelfState(): UiState {
        val nowMs = now * 1000L
        val categories = listOf(
            dev.cloudwind.core.ShelfCategory("c1", "Assets", "#30D158", 0, nowMs - 60_000L),
            dev.cloudwind.core.ShelfCategory("c2", "Email templates", "#FF375F", 1, nowMs - 120_000L),
            dev.cloudwind.core.ShelfCategory("c3", "Colors", "#0A84FF", 2, nowMs - 180_000L),
            dev.cloudwind.core.ShelfCategory("c4", "Snippets", "#FF9F0A", 3, nowMs - 240_000L),
        )
        val items = listOf(
            dev.cloudwind.core.ShelfItem(
                id = "i1", category = "c2", kind = "text",
                text = "Hi {name},\n\nJust following up on our call earlier today — let me know if those notes look good.",
                size = 92, favorite = true, source = "Chrome", created = nowMs - 120_000L, updated = nowMs - 120_000L,
            ),
            dev.cloudwind.core.ShelfItem(
                id = "i2", category = "c4", kind = "code",
                text = "fun lanAuthToken(key: ByteArray): String {\n  val mac = Mac.getInstance(\"HmacSHA256\")\n  return hex(mac.doFinal())\n}",
                size = 114, favorite = false, source = "VS Code", created = nowMs - 300_000L, updated = nowMs - 300_000L,
            ),
            dev.cloudwind.core.ShelfItem(
                id = "i3", category = "c1", kind = "image",
                name = "dynamic-portrait.png", mime = "image/png", size = 430_000,
                favorite = false, source = "Finder", created = nowMs - 600_000L, updated = nowMs - 600_000L, has_file = true, has_thumb = false,
            ),
            dev.cloudwind.core.ShelfItem(
                id = "i4", category = "c3", kind = "color",
                color = "#9DDB46", text = "#9DDB46", size = 7,
                favorite = true, source = "Figma", created = nowMs - 900_000L, updated = nowMs - 900_000L,
            ),
            dev.cloudwind.core.ShelfItem(
                id = "i5", category = "c1", kind = "link",
                title = "Slipstream Local Transfer Guide", url = "https://slipstream.dev/lan-sync", text = "https://slipstream.dev/lan-sync",
                size = 30, favorite = false, source = "Firefox", created = nowMs - 1_800_000L, updated = nowMs - 1_800_000L,
            ),
            dev.cloudwind.core.ShelfItem(
                id = "i6", category = "c1", kind = "file",
                name = "Q4-Release-Checklist.pdf", mime = "application/pdf", size = 1_450_000,
                favorite = false, source = "Explorer", created = nowMs - 3_600_000L, updated = nowMs - 3_600_000L, has_file = true,
            ),
            dev.cloudwind.core.ShelfItem(
                id = "i7", category = "c1", kind = "file",
                name = "studio-walkthrough.mp4", mime = "video/mp4", size = 8_000_000,
                source = "Explorer", created = nowMs - 3_600_000L, has_file = true,
            ),
        )
        return UiState(
            loaded = true,
            paired = true,
            pcOnNetwork = true,
            pcHost = "192.168.1.42",
            nowSecs = now,
            fromPc = listOf(
                ReceivedEntry("1".repeat(32), "link", "https://example.com/notes", "https://example.com/notes", at = now - 60),
                ReceivedEntry("2".repeat(32), "file", "invoice.pdf", null, "content://media/external/downloads/1", "application/pdf", 94_000, now - 600),
            ),
            shelfCategories = categories,
            shelfItems = items,
            shelfLastSyncedAtMs = nowMs - 30_000L,
            deviceName = "Pixel 8 Pro",
        )
    }

    @Test
    fun shelf_home_dark() = paparazzi.snapshot {
        CloudwindTheme(dark = true, dynamic = false) {
            Surface(Modifier.fillMaxSize()) {
                dev.cloudwind.app.ui.ShelfHomeScreen(
                    ui = sampleShelfState(),
                    onOpenClips = {},
                    onNewCollection = {},
                    onEditCollection = {},
                    onOpenSettings = {},
                    onSyncNow = {},
                )
            }
        }
    }

    @Test
    fun shelf_home_disconnected_dark() = paparazzi.snapshot {
        CloudwindTheme(dark = true, dynamic = false) {
            Surface(Modifier.fillMaxSize()) {
                dev.cloudwind.app.ui.ShelfHomeScreen(
                    ui = sampleShelfState().copy(
                        pcOnNetwork = false,
                        pcName = "Studio PC",
                        shelfLastSyncedAtMs = now * 1000L - 86_400_000L,
                    ),
                    onOpenClips = {},
                    onNewCollection = {},
                    onEditCollection = {},
                    onOpenSettings = {},
                    onSyncNow = {},
                )
            }
        }
    }

    @Test
    fun connection_status_popover_connected_dark() = paparazzi.snapshot {
        val nowMs = now * 1000L
        val state = sampleShelfState().copy(
            pcOnNetwork = true,
            pcName = "Studio PC",
            shelfLastSyncedAtMs = nowMs - 60_000L,
        )
        CloudwindTheme(dark = true, dynamic = false) {
            Surface(Modifier.fillMaxSize(), color = dev.cloudwind.app.ui.CwTheme.colors.bgApp) {
                androidx.compose.foundation.layout.Box(Modifier.padding(16.dp)) {
                    dev.cloudwind.app.ui.ConnectionStatusPopoverCard(
                        model = dev.cloudwind.app.ui.connectionPopoverModel(
                            ui = state,
                            nowMs = nowMs,
                            zoneId = java.time.ZoneId.of("UTC"),
                            locale = java.util.Locale.US,
                        ),
                        onAction = {},
                    )
                }
            }
        }
    }

    @Test
    fun connection_status_popover_disconnected_dark() = paparazzi.snapshot {
        val nowMs = now * 1000L
        val state = sampleShelfState().copy(
            pcOnNetwork = false,
            pcName = "Studio PC",
            shelfLastSyncedAtMs = nowMs - 86_400_000L,
        )
        CloudwindTheme(dark = true, dynamic = false) {
            Surface(Modifier.fillMaxSize(), color = dev.cloudwind.app.ui.CwTheme.colors.bgApp) {
                androidx.compose.foundation.layout.Box(Modifier.padding(16.dp)) {
                    dev.cloudwind.app.ui.ConnectionStatusPopoverCard(
                        model = dev.cloudwind.app.ui.connectionPopoverModel(
                            ui = state,
                            nowMs = nowMs,
                            zoneId = java.time.ZoneId.of("UTC"),
                            locale = java.util.Locale.US,
                        ),
                        onAction = {},
                    )
                }
            }
        }
    }

    @Test
    fun clips_grid_dark() = paparazzi.snapshot {
        CloudwindTheme(dark = true, dynamic = false) {
            Surface(Modifier.fillMaxSize()) {
                dev.cloudwind.app.ui.ClipsGridScreen(
                    ui = sampleShelfState(),
                    filter = dev.cloudwind.app.ui.ClipsFilter.All,
                    homeActions = HomeActions(),
                    onBack = {},
                    onSelectClip = {},
                    onRequestThumb = {},
                )
            }
        }
    }

    @Test
    fun clips_video_filter_dark() = paparazzi.snapshot {
        CloudwindTheme(dark = true, dynamic = false) {
            Surface(Modifier.fillMaxSize()) {
                dev.cloudwind.app.ui.ClipsGridScreen(
                    ui = sampleShelfState(),
                    filter = dev.cloudwind.app.ui.ClipsFilter.Type(CLIP_VIDEO),
                    homeActions = HomeActions(),
                    onBack = {},
                    onSelectClip = {},
                    onRequestThumb = {},
                )
            }
        }
    }

    @Test
    fun category_clips_dark() = paparazzi.snapshot {
        CloudwindTheme(dark = true, dynamic = false) {
            Surface(Modifier.fillMaxSize()) {
                dev.cloudwind.app.ui.ClipsGridScreen(
                    ui = sampleShelfState(),
                    filter = dev.cloudwind.app.ui.ClipsFilter.Collection("c1"),
                    homeActions = HomeActions(),
                    onBack = {},
                    onSelectClip = {},
                    onRequestThumb = {},
                )
            }
        }
    }

    @Test
    fun clip_detail_dark() = paparazzi.snapshot {
        val state = sampleShelfState()
        CloudwindTheme(dark = true, dynamic = false) {
            Surface(Modifier.fillMaxSize(), color = dev.cloudwind.app.ui.CwTheme.colors.sheetBg) {
                dev.cloudwind.app.ui.ClipDetailContent(
                    item = state.shelfItems[4],
                    categories = state.shelfCategories,
                    thumbPath = null,
                    onDismiss = {},
                    onMoveCategory = {},
                    onToggleFavorite = {},
                    onDelete = {},
                    onCopy = {},
                    onOpen = {},
                    onShare = {},
                )
            }
        }
    }

    @Test
    fun file_detail_dark() = paparazzi.snapshot {
        val state = sampleShelfState()
        val file = state.shelfItems[4].copy(
            kind = "file", name = "Trip plan.pdf", title = null, text = null, url = null, mime = "application/pdf", size = 2_400_000, has_file = true,
        )
        CloudwindTheme(dark = true, dynamic = false) {
            Column(Modifier.fillMaxSize().background(dev.cloudwind.app.ui.CwTheme.colors.sheetBg)) {
                for (saved in listOf(false, true)) dev.cloudwind.app.ui.ClipDetailContent(
                    item = file,
                    categories = state.shelfCategories,
                    thumbPath = null,
                    onDismiss = {},
                    onMoveCategory = {},
                    onToggleFavorite = {},
                    onDelete = {},
                    onCopy = {},
                    onOpen = {},
                    onShare = {},
                    inCloud = !saved,
                    savedHere = saved,
                )
            }
        }
    }

    @Test
    fun shelf_settings_dark() = paparazzi.snapshot {
        CloudwindTheme(dark = true, dynamic = false) {
            Surface(Modifier.fillMaxSize()) {
                dev.cloudwind.app.ui.SettingsScreen(
                    ui = sampleShelfState(),
                    onBack = {},
                    onSetDeviceName = {},
                    onSyncNow = {},
                    onOpenHomePc = {},
                    onOpenNotifications = {},
                )
            }
        }
    }

    private fun cloudSettings(ui: UiState) = paparazzi.snapshot {
        CloudwindTheme(dark = true, dynamic = false) {
            Surface(Modifier.fillMaxSize()) {
                dev.cloudwind.app.ui.SettingsScreen(ui, onBack = {}, onSetDeviceName = {}, onSyncNow = {}, onOpenHomePc = {}, onOpenNotifications = {})
            }
        }
    }

    private val devices = listOf(
        DeviceRow("p", "Pixel 8 Pro", thisPhone = true, connected = false, computer = false),
        DeviceRow("a", "Studio PC", thisPhone = false, connected = true, computer = true),
    )

    @Test
    fun cloud_settings_signed_in_dark() = cloudSettings(
        sampleShelfState().copy(devices = devices, cloud = CloudState(email = "someone@example.com", status = "Up to date")),
    )

    @Test
    fun cloud_settings_only_phone_dark() = cloudSettings(
        sampleShelfState().copy(devices = devices.take(1), cloud = CloudState(email = "someone@example.com", status = "Sign in again", signInAgain = true)),
    )

    @Test
    fun cloud_settings_not_allowed_dark() = cloudSettings(
        sampleShelfState().copy(devices = devices, cloud = CloudState(status = "Allow Slipstream to access its files in Google Drive to turn on cloud backup.")),
    )

    @Test
    fun cloud_settings_no_play_services_dark() = cloudSettings(
        sampleShelfState().copy(devices = devices, cloud = CloudState(missing = "Cloud backup needs Google Play services, which this phone doesn't have.")),
    )

    @Test
    fun cloud_settings_signing_in_dark() = cloudSettings(
        sampleShelfState().copy(devices = devices, cloud = CloudState(busy = true)),
    )

    @Test
    fun cloud_settings_syncing_dark() = cloudSettings(
        sampleShelfState().copy(
            deviceName = "Alex's Pixel 8 Pro (Work)",
            devices = listOf(
                DeviceRow("p", "Alex's Pixel 8 Pro (Work)", thisPhone = true, connected = false, computer = false),
                DeviceRow("a", "Studio Workstation Desktop", thisPhone = false, connected = true, computer = true),
                DeviceRow("b", "Travel Laptop", thisPhone = false, connected = false, computer = true),
            ),
            cloud = CloudState(email = "alexander.very.long.email@company-example.com", status = "Syncing…"),
        ),
    )

    @Test
    fun cloud_settings_error_dark() = cloudSettings(
        sampleShelfState().copy(
            devices = devices,
            cloud = CloudState(email = "someone@example.com", status = "Connect to the internet and try again."),
        ),
    )

    @Test
    fun settings_large_font_dark() = paparazzi.snapshot {
        val base = LocalDensity.current
        CompositionLocalProvider(LocalDensity provides Density(base.density, fontScale = 1.3f)) {
            CloudwindTheme(dark = true, dynamic = false) {
                Surface(Modifier.fillMaxSize()) {
                    dev.cloudwind.app.ui.SettingsScreen(
                        ui = sampleShelfState().copy(
                            deviceName = "Alex's Pixel 8 Pro",
                            devices = listOf(
                                DeviceRow("p", "Alex's Pixel 8 Pro", thisPhone = true, connected = false, computer = false),
                                DeviceRow("a", "Studio Workstation", thisPhone = false, connected = true, computer = true),
                            ),
                            cloud = CloudState(email = "alexander.long.name@example.com", status = "Up to date"),
                        ),
                        onBack = {},
                        onSetDeviceName = {},
                        onSyncNow = {},
                        onOpenHomePc = {},
                        onOpenNotifications = {},
                    )
                }
            }
        }
    }

    @Test
    fun cloud_marks_dark() = paparazzi.snapshot {
        CloudwindTheme(dark = true, dynamic = false) {
            Surface(Modifier.fillMaxSize()) {
                val state = sampleShelfState()
                dev.cloudwind.app.ui.ClipsGridScreen(
                    ui = state.copy(
                        shelfItems = state.shelfItems.map { it.copy(sha256 = if (it.has_file) it.id else null) },
                        onlyInCloud = setOf("i3", "i6"),
                    ),
                    filter = dev.cloudwind.app.ui.ClipsFilter.All,
                    homeActions = HomeActions(),
                    onBack = {},
                    onSelectClip = {},
                    onRequestThumb = {},
                )
            }
        }
    }

    // ==================== Collection switches ====================

    private fun collectionSheet(editing: dev.cloudwind.core.ShelfCategory) = paparazzi.snapshot {
        CloudwindTheme(dark = true, dynamic = false) {
            Surface(Modifier.fillMaxSize(), color = dev.cloudwind.app.ui.CwTheme.colors.sheetBg) {
                dev.cloudwind.app.ui.CategoryEditorBody(editing, switches = true, onSave = { _, _, _ -> }, onDelete = {})
            }
        }
    }

    private val ideas = dev.cloudwind.core.ShelfCategory("c1", "Ideas", "#30D158", 0, now * 1000L)

    @Test
    fun collection_switches_on_dark() = collectionSheet(ideas)

    @Test
    fun collection_switches_sync_off_dark() = collectionSheet(ideas.copy(shared = false, cloud = false))

    @Test
    fun collection_switches_cloud_off_dark() = collectionSheet(ideas.copy(cloud = false))

    @Test
    fun collection_switch_marks_dark() = paparazzi.snapshot {
        CloudwindTheme(dark = true, dynamic = false) {
            Surface(Modifier.fillMaxSize()) {
                val state = sampleShelfState()
                dev.cloudwind.app.ui.ShelfHomeScreen(
                    ui = state.copy(
                        sharedCollections = true,
                        shelfCategories = state.shelfCategories.mapIndexed { i, cat ->
                            when (i) {
                                1 -> cat.copy(name = "Passwords and private notes kept on this phone", shared = false)
                                2 -> cat.copy(cloud = false)
                                else -> cat
                            }
                        },
                    ),
                    onOpenClips = {},
                    onNewCollection = {},
                    onEditCollection = {},
                    onOpenSettings = {},
                    onSyncNow = {},
                )
            }
        }
    }

    @Test
    fun cloud_settings_signed_out_with_devices_dark() = cloudSettings(sampleShelfState().copy(devices = devices, cloud = CloudState()))

    // ==================== All tab, All switches, Delete everywhere, Account switch warning ====================

    @Test
    fun all_tab_dark() = paparazzi.snapshot {
        CloudwindTheme(dark = true, dynamic = false) {
            Surface(Modifier.fillMaxSize()) {
                val base = sampleShelfState()
                val nowMs = now * 1000L
                val allItems = listOf(
                    dev.cloudwind.core.ShelfItem(
                        id = "all-1", category = "", kind = "text",
                        text = "Copied on Studio PC — synced straight to All over your Wi-Fi.",
                        size = 64, favorite = false, source = "Studio PC", created = nowMs - 30_000L, updated = nowMs - 30_000L,
                        inAll = true,
                    ),
                    dev.cloudwind.core.ShelfItem(
                        id = "all-2", category = "", kind = "file",
                        name = "architecture-notes.pdf", mime = "application/pdf", size = 2_400_000,
                        favorite = false, source = "Studio PC", created = nowMs - 90_000L, updated = nowMs - 90_000L,
                        has_file = true, sha256 = "all-2", inAll = true,
                    ),
                ) + base.shelfItems.map { it.copy(inAll = true) }
                dev.cloudwind.app.ui.ClipsGridScreen(
                    ui = base.copy(
                        sharedCollections = true,
                        allSwitches = CollectionSwitches(shared = true, cloud = false),
                        shelfItems = allItems,
                        onlyInCloud = setOf("all-2"),
                    ),
                    filter = dev.cloudwind.app.ui.ClipsFilter.All,
                    homeActions = HomeActions(),
                    onBack = {},
                    onSelectClip = {},
                    onRequestThumb = {},
                    onEditAll = {},
                )
            }
        }
    }

    @Test
    fun all_switches_dark() = paparazzi.snapshot {
        CloudwindTheme(dark = true, dynamic = false) {
            Surface(Modifier.fillMaxSize(), color = dev.cloudwind.app.ui.CwTheme.colors.sheetBg) {
                dev.cloudwind.app.ui.AllSwitchesBody(
                    switches = CollectionSwitches(shared = true, cloud = false),
                    onSave = {},
                )
            }
        }
    }

    @Test
    fun delete_everywhere_menu_dark() = paparazzi.snapshot {
        val state = sampleShelfState()
        val item = state.shelfItems[4].copy(inAll = true)
        CloudwindTheme(dark = true, dynamic = false) {
            Surface(Modifier.fillMaxSize(), color = dev.cloudwind.app.ui.CwTheme.colors.sheetBg) {
                dev.cloudwind.app.ui.ClipDetailContent(
                    item = item,
                    categories = state.shelfCategories,
                    thumbPath = null,
                    onDismiss = {},
                    onMoveCategory = {},
                    onAddCategory = {},
                    onRemoveCategory = {},
                    multiCategory = true,
                    onToggleFavorite = {},
                    currentPlace = dev.cloudwind.core.SharedLibrary.ALL_UID,
                    onDeleteFromPlace = {},
                    onDeleteEverywhere = {},
                    onCopy = {},
                    onOpen = {},
                    onShare = {},
                    previewMoreMenu = true,
                )
            }
        }
    }

    @Test
    fun account_switch_warning_dark() = paparazzi.snapshot {
        CloudwindTheme(dark = true, dynamic = false) {
            Surface(Modifier.fillMaxSize(), color = dev.cloudwind.app.ui.CwTheme.colors.sheetBg) {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 20.dp, vertical = 20.dp),
                    verticalArrangement = Arrangement.spacedBy(18.dp),
                ) {
                    dev.cloudwind.app.ui.AccountSwitchWarningContent(
                        pending = PendingAccountSwitch(
                            fromEmail = "alex.work@example.com",
                            toEmail = "alex.personal@example.com",
                            toAccountId = "acct-2",
                            deviceNames = listOf("Studio PC", "Travel Laptop"),
                            unsentCount = 3,
                        ),
                        saveCopy = true,
                        onSaveCopyChange = {},
                        busy = false,
                        onConfirm = {},
                        onCancel = {},
                    )
                }
            }
        }
    }

    @Test
    fun backup_off_choice_dark() = paparazzi.snapshot {
        CloudwindTheme(dark = true, dynamic = false) {
            Surface(Modifier.fillMaxSize(), color = dev.cloudwind.app.ui.CwTheme.colors.sheetBg) {
                dev.cloudwind.app.ui.BackupOffChoiceBody(
                    targetName = "Ideas",
                    onKeepInDrive = {},
                    onRemoveFromDrive = {},
                    onCancel = {},
                )
            }
        }
    }

    @Test
    fun brand_adaptive_icons() = paparazzi.snapshot {
        val squircle = GenericShape { size, _ ->
            val cx = size.width / 2f
            val cy = size.height / 2f
            val rx = cx
            val ry = cy
            val exp = 2.0 / 4.5
            val steps = 128
            for (i in 0 until steps) {
                val t = 2.0 * PI * i / steps
                val ct = cos(t)
                val st = sin(t)
                val px = (cx + rx * sign(ct) * abs(ct).pow(exp)).toFloat()
                val py = (cy + ry * sign(st) * abs(st).pow(exp)).toFloat()
                if (i == 0) moveTo(px, py) else lineTo(px, py)
            }
            close()
        }

        @Composable
        fun AdaptiveTile(label: String, shape: Shape, monochrome: Boolean = false) {
            Column(
                horizontalAlignment = Alignment.CenterHorizontally,
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                // Adaptive icons crop the inner 72dp of a 108dp viewport (1.5x zoom inside the mask).
                Box(
                    modifier = Modifier
                        .size(96.dp)
                        .clip(shape),
                    contentAlignment = Alignment.Center,
                ) {
                    if (monochrome) {
                        Box(Modifier.fillMaxSize().background(Color(0xFF1F2433)))
                        Image(
                            painter = painterResource(R.drawable.ic_launcher_monochrome),
                            contentDescription = label,
                            colorFilter = ColorFilter.tint(Color(0xFFBDC6FF)),
                            modifier = Modifier
                                .fillMaxSize()
                                .graphicsLayer(scaleX = 1.5f, scaleY = 1.5f),
                        )
                    } else {
                        Image(
                            painter = painterResource(R.mipmap.ic_launcher_background),
                            contentDescription = label,
                            modifier = Modifier
                                .fillMaxSize()
                                .graphicsLayer(scaleX = 1.5f, scaleY = 1.5f),
                        )
                    }
                }
                Text(label, fontSize = 12.sp, color = Color(0xFFB8B8C4))
            }
        }

        Column(
            modifier = Modifier
                .fillMaxSize()
                .background(Color(0xFF000000))
                .padding(horizontal = 24.dp, vertical = 48.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(28.dp),
        ) {
            Text(
                text = "Slipstream Adaptive Icons",
                fontSize = 22.sp,
                fontWeight = FontWeight.Bold,
                color = Color.White,
            )
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceEvenly,
            ) {
                AdaptiveTile("Circle", CircleShape)
                AdaptiveTile("Squircle", squircle)
            }
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceEvenly,
            ) {
                AdaptiveTile("Rounded", RoundedCornerShape(22.dp))
                AdaptiveTile("Square", RoundedCornerShape(6.dp))
            }
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceEvenly,
            ) {
                AdaptiveTile("Themed (Mono)", CircleShape, monochrome = true)
                Column(
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Box(
                        modifier = Modifier
                            .size(96.dp)
                            .clip(CircleShape)
                            .background(Color(0xFF161618)),
                        contentAlignment = Alignment.Center,
                    ) {
                        Image(
                            painter = painterResource(R.drawable.ic_stat),
                            contentDescription = "Status icon",
                            modifier = Modifier.size(36.dp),
                        )
                    }
                    Text("Notification", fontSize = 12.sp, color = Color(0xFFB8B8C4))
                }
            }
        }
    }

    private fun syntheticThumb(width: Int, height: Int, topColor: Int, midColor: Int, botColor: Int, accentColor: Int): androidx.compose.ui.graphics.ImageBitmap {
        val bmp = android.graphics.Bitmap.createBitmap(width, height, android.graphics.Bitmap.Config.ARGB_8888)
        val canvas = android.graphics.Canvas(bmp)
        val paint = android.graphics.Paint(android.graphics.Paint.ANTI_ALIAS_FLAG)
        paint.shader = android.graphics.LinearGradient(
            0f, 0f, width.toFloat(), height.toFloat(),
            intArrayOf(topColor, midColor, botColor),
            floatArrayOf(0f, 0.52f, 1f),
            android.graphics.Shader.TileMode.CLAMP,
        )
        canvas.drawRect(0f, 0f, width.toFloat(), height.toFloat(), paint)
        paint.shader = null
        paint.color = accentColor
        canvas.drawCircle(width * 0.72f, height * 0.34f, height * 0.24f, paint)
        paint.color = 0x55FFFFFF
        canvas.drawCircle(width * 0.28f, height * 0.68f, height * 0.30f, paint)
        return bmp.asImageBitmap()
    }

    private fun allCardKindsState(): UiState {
        val nowMs = now * 1000L
        val picKey = "paparazzi://thumb-pic"
        val vidKey = "paparazzi://thumb-vid"
        val linkKey = "paparazzi://thumb-link"
        dev.cloudwind.app.ui.putShelfThumbInCacheForTest(
            picKey,
            syntheticThumb(320, 200, 0xFF1B3A7A.toInt(), 0xFF4278C6.toInt(), 0xFFD98B5F.toInt(), 0xCCFFF2D6.toInt()),
        )
        dev.cloudwind.app.ui.putShelfThumbInCacheForTest(
            vidKey,
            syntheticThumb(320, 200, 0xFF1D3B32.toInt(), 0xFF3E7866.toInt(), 0xFF8AB5A4.toInt(), 0x88E8F5EE.toInt()),
        )
        dev.cloudwind.app.ui.putShelfThumbInCacheForTest(
            linkKey,
            syntheticThumb(320, 200, 0xFF1C2648.toInt(), 0xFF2855A8.toInt(), 0xFF66B2FF.toInt(), 0xCCFFE082.toInt()),
        )
        val categories = listOf(
            dev.cloudwind.core.ShelfCategory("c1", "Assets", "#30D158", 0, nowMs - 60_000L),
        )
        val items = listOf(
            dev.cloudwind.core.ShelfItem(
                id = "k-short", category = "c1", kind = "text",
                text = "Pick up oat milk.",
                size = 17, favorite = false, source = "Phone", created = nowMs - 10_000L, updated = nowMs - 10_000L, inAll = true,
            ),
            dev.cloudwind.core.ShelfItem(
                id = "k-long", category = "c1", kind = "text",
                text = "Rewrite this paragraph so it reads clearly for a non-technical reader and keeps all key release dates, rollout notes, and follow-up action items in order.",
                size = 152, favorite = true, source = "Notes", created = nowMs - 20_000L, updated = nowMs - 20_000L, inAll = true,
            ),
            dev.cloudwind.core.ShelfItem(
                id = "k-rich", category = "c1", kind = "text",
                text = "Release 0.2.1 notes with changelog and polished cards.",
                has_rich = true,
                rich_html = "<b>Release 0.2.1</b> notes with <a href=\"https://slipstream.dev\">changelog</a> and <i>polished cards</i> across Android and iPhone.",
                size = 112, favorite = false, source = "Docs", created = nowMs - 30_000L, updated = nowMs - 30_000L, inAll = true,
            ),
            dev.cloudwind.core.ShelfItem(
                id = "k-code", category = "c1", kind = "code",
                text = "fun lanAuthToken(key: ByteArray): String {\n  val mac = Mac.getInstance(\"HmacSHA256\")\n  mac.init(SecretKeySpec(key, \"HmacSHA256\"))\n  val digest = mac.doFinal()\n  return hex(digest)\n}\n// trailing line",
                size = 190, favorite = false, source = "VS Code", created = nowMs - 40_000L, updated = nowMs - 40_000L, inAll = true,
            ),
            dev.cloudwind.core.ShelfItem(
                id = "k-color-light", category = "c1", kind = "color",
                color = "#E06D53", text = "#E06D53", size = 7,
                favorite = true, source = "Figma", created = nowMs - 50_000L, updated = nowMs - 50_000L, inAll = true,
            ),
            dev.cloudwind.core.ShelfItem(
                id = "k-color-dark", category = "c1", kind = "color",
                color = "#1B3A6B", text = "#1B3A6B", size = 7,
                favorite = false, source = "Figma", created = nowMs - 60_000L, updated = nowMs - 60_000L, inAll = true,
            ),
            dev.cloudwind.core.ShelfItem(
                id = "k-pic", category = "c1", kind = "image",
                name = "carina-nebula.jpg", mime = "image/jpeg", size = 430_000,
                favorite = true, source = "Finder", created = nowMs - 70_000L, updated = nowMs - 70_000L, has_file = true, has_thumb = true, inAll = true,
            ),
            dev.cloudwind.core.ShelfItem(
                id = "k-vid", category = "c1", kind = "file",
                name = "studio-walkthrough.mp4", mime = "video/mp4", size = 8_200_000,
                favorite = false, source = "Explorer", created = nowMs - 80_000L, updated = nowMs - 80_000L, has_file = true, has_thumb = true, sha256 = "k-vid", inAll = true,
            ),
            dev.cloudwind.core.ShelfItem(
                id = "k-link-preview", category = "c1", kind = "link",
                title = "Coldplay", url = "https://open.spotify.com/artist/coldplay", text = "https://open.spotify.com/artist/coldplay",
                image_kind = "preview", size = 42, favorite = false, source = "Chrome", created = nowMs - 90_000L, updated = nowMs - 90_000L, has_thumb = true, inAll = true,
            ),
            dev.cloudwind.core.ShelfItem(
                id = "k-link-plain", category = "c1", kind = "link",
                title = "The Linear Method: practices for building software", url = "https://linear.app/method", text = "https://linear.app/method",
                size = 25, favorite = false, source = "Chrome", created = nowMs - 100_000L, updated = nowMs - 100_000L, inAll = true,
            ),
            dev.cloudwind.core.ShelfItem(
                id = "k-file", category = "c1", kind = "file",
                name = "settings-schema.json", mime = "application/json", size = 14_336,
                favorite = false, source = "Explorer", created = nowMs - 110_000L, updated = nowMs - 110_000L, has_file = true, sha256 = "k-file", inAll = true,
            ),
            dev.cloudwind.core.ShelfItem(
                id = "k-secret", category = "c1", kind = "text",
                custom_title = "Google API key", secret = "api_key",
                size = 0, favorite = false, source = "Chrome", created = nowMs - 120_000L, updated = nowMs - 120_000L, inAll = true,
            ),
        )
        return UiState(
            loaded = true,
            paired = true,
            pcOnNetwork = true,
            pcHost = "192.168.1.42",
            nowSecs = now,
            sharedCollections = true,
            shelfCategories = categories,
            shelfItems = items,
            shelfThumbPaths = mapOf(
                "k-pic" to picKey,
                "k-vid" to vidKey,
                "k-link-preview" to linkKey,
            ),
            onlyInCloud = setOf("k-vid", "k-file"),
            shelfLastSyncedAtMs = nowMs - 30_000L,
            deviceName = "Pixel 8 Pro",
        )
    }

    private fun renderAllCardKinds(dark: Boolean) {
        paparazzi.unsafeUpdateConfig(
            deviceConfig = DeviceConfig.PIXEL_5.copy(screenHeight = 3550),
        )
        paparazzi.snapshot {
            CloudwindTheme(dark = dark, dynamic = false) {
                Surface(Modifier.fillMaxSize()) {
                    dev.cloudwind.app.ui.ClipsGridScreen(
                        ui = allCardKindsState(),
                        filter = dev.cloudwind.app.ui.ClipsFilter.All,
                        homeActions = HomeActions(),
                        onBack = {},
                        onSelectClip = {},
                        onRequestThumb = {},
                    )
                }
            }
        }
    }

    @Test
    fun cards_all_kinds_dark() = renderAllCardKinds(dark = true)

    @Test
    fun cards_all_kinds_light() = renderAllCardKinds(dark = false)

    @Test
    fun brand_splash_screen() {
        paparazzi.unsafeUpdateConfig(
            deviceConfig = DeviceConfig.PIXEL_5.copy(
                screenWidth = 1080 * 3 + 32 * 4,
                screenHeight = 2340 + 140,
                orientation = com.android.resources.ScreenOrientation.LANDSCAPE,
            ),
        )
        paparazzi.snapshot {
            val context = androidx.compose.ui.platform.LocalContext.current
            val opts = android.graphics.BitmapFactory.Options().apply { inScaled = false }
            val plate = android.graphics.BitmapFactory.decodeResource(context.resources, R.drawable.splash_plate, opts)
                .asImageBitmap()
            val state = sampleShelfState()
            val frames = listOf(0f to "0%", 0.35f to "35%", 0.70f to "70%")
            CloudwindTheme(dark = true, dynamic = false) {
                Row(
                    modifier = Modifier
                        .fillMaxSize()
                        .background(Color(0xFF0A0A0C))
                        .padding(12.dp),
                    horizontalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    frames.forEach { (progress, label) ->
                        Column(
                            modifier = Modifier.weight(1f),
                            horizontalAlignment = Alignment.CenterHorizontally,
                            verticalArrangement = Arrangement.spacedBy(8.dp),
                        ) {
                            Box(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .weight(1f)
                                    .clip(RoundedCornerShape(24.dp)),
                            ) {
                                dev.cloudwind.app.ui.ShelfHomeScreen(
                                    ui = state,
                                    onOpenClips = {},
                                    onNewCollection = {},
                                    onEditCollection = {},
                                    onOpenSettings = {},
                                    onSyncNow = {},
                                )
                                dev.cloudwind.app.ui.BrandSplashLayer(
                                    plate = plate,
                                    progressProvider = { progress },
                                )
                            }
                            Text(label, fontSize = 14.sp, fontWeight = FontWeight.Medium, color = Color(0xFFD0D4DC))
                        }
                    }
                }
            }
        }
    }
}

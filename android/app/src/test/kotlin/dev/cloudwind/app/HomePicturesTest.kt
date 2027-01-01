package dev.cloudwind.app

import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.LinearGradient
import android.graphics.Paint
import android.graphics.Path
import android.graphics.Shader
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.material3.Surface
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.unit.dp
import app.cash.paparazzi.DeviceConfig
import app.cash.paparazzi.Paparazzi
import dev.cloudwind.app.ui.Appearance
import dev.cloudwind.app.ui.ClipDetailContent
import dev.cloudwind.app.ui.ClipsFilter
import dev.cloudwind.app.ui.ClipsGridScreen
import dev.cloudwind.app.ui.CollectionsScreen
import dev.cloudwind.app.ui.CwTheme
import dev.cloudwind.app.ui.SettingsScreen
import dev.cloudwind.app.ui.ShelfHomeScreen
import dev.cloudwind.app.ui.putShelfThumbInCacheForTest
import dev.cloudwind.core.ShelfCategory
import dev.cloudwind.core.ShelfItem
import kotlin.math.abs
import kotlin.math.sin
import org.junit.Rule
import org.junit.Test

/** The home page and what belongs to it, with drawn sample pictures. Run: ./gradlew :app:recordPaparazziDebug */
class HomePicturesTest {
    private val phone = DeviceConfig.PIXEL_5
    /** 360 x 640 dp, the smallest phone that is still common. */
    private val small = phone.copy(screenWidth = 720, screenHeight = 1280, xdpi = 320, ydpi = 320, density = com.android.resources.Density.XHIGH)

    @get:Rule
    val paparazzi = Paparazzi(deviceConfig = phone, theme = "android:Theme.Material.Light.NoActionBar")

    private val now = 1_795_800_000L

    private fun picture(config: DeviceConfig = phone, dark: Boolean = false, sheet: Boolean = false, content: @Composable () -> Unit) {
        paparazzi.unsafeUpdateConfig(deviceConfig = config)
        paparazzi.snapshot {
            CloudwindTheme(dark = dark) {
                Surface(Modifier.fillMaxSize(), color = if (sheet) CwTheme.colors.sheetBg else CwTheme.colors.bgApp) { content() }
            }
        }
    }

    private fun home(ui: UiState, config: DeviceConfig = phone, dark: Boolean = false, end: Boolean = false) = picture(config, dark) {
        ShelfHomeScreen(pageState = LazyListState(if (end) 99 else 0), ui = ui, onOpenClips = {}, onOpenCollections = {}, onNewCollection = {}, onEditCollection = {}, onOpenSettings = {}, onSyncNow = {})
    }

    private val whole = phone.copy(screenHeight = 4700)

    @Test fun home_light() = home(sample())
    @Test fun home_dark() = home(sample(), dark = true)
    @Test fun home_whole_light() = home(sample(), whole)
    @Test fun home_whole_dark() = home(sample(), whole, dark = true)
    @Test fun home_empty() = home(empty)
    @Test fun home_one() = home(sample().let { it.copy(shelfItems = it.shelfItems.slice(1..1), shelfCategories = it.shelfCategories.take(1), fromPc = emptyList(), pendingFromPc = emptyList()) })
    @Test fun home_offline_long() = home(crowded(), phone.copy(screenHeight = 6000))
    @Test fun home_small() = home(sample(), small)
    @Test fun home_small_long() = home(crowded(), small)
    @Test fun home_large_text() = home(sample(), whole.copy(fontScale = 1.5f))
    @Test fun home_largest_text_small() = home(sample(), small.copy(fontScale = 2f, screenHeight = 5600))
    @Test fun home_older_computer() = home(empty.copy(shelfUnsupported = true, pcName = "Studio PC"))

    @Test fun collections_none() = home(collections(0), whole)
    @Test fun collections_1() = home(collections(1), whole)
    @Test fun collections_2() = home(collections(2), whole)
    @Test fun collections_5_dark() = home(collections(5), whole, dark = true)
    @Test fun collections_6() = home(collections(6), whole)
    @Test fun collections_7() = home(collections(7), whole)
    @Test fun collections_8() = home(collections(8), whole)
    @Test fun collections_9_dark() = home(collections(9), whole, dark = true)

    /** Drop must leave the last row free. */
    @Test fun home_end() = home(collections(8), end = true)
    @Test fun home_end_without_types() = home(collections(8).copy(shelfItems = emptyList()), end = true)
    @Test fun home_end_dark() = home(collections(8), dark = true, end = true)
    @Test fun home_small_end_large_text() = home(collections(6), small.copy(fontScale = 2f), end = true)
    @Test fun home_small_end() = home(collections(6), small, end = true)

    private fun all(count: Int, config: DeviceConfig = phone, dark: Boolean = false) = picture(config, dark) {
        CollectionsScreen(ui = collections(count), onBack = {}, onOpenClips = {}, onNewCollection = {}, onEditCollection = {})
    }
    @Test fun all_collections_light() = all(30)
    @Test fun all_collections_dark() = all(30, dark = true)
    @Test fun all_collections_none() = all(0)
    @Test fun all_collections_1() = all(1)
    @Test fun all_collections_2() = all(2)
    @Test fun all_collections_7() = all(7)
    @Test fun all_collections_8() = all(8)
    @Test fun all_collections_9() = all(9)
    /** The last one is locked. */
    @Test fun all_collections_5_dark() = all(5, dark = true)
    @Test fun all_collections_5_small() = all(5, small)
    @Test fun all_collections_5_large_text() = all(5, small.copy(fontScale = 2f, screenHeight = 1900))
    @Test fun all_collections_whole() = all(30, phone.copy(screenHeight = 6600))
    @Test fun all_collections_small() = all(30, small)
    @Test fun all_collections_large_text() = all(30, small.copy(fontScale = 1.5f))
    @Test fun all_collections_wide() = all(30, phone.copy(screenWidth = 2200, screenHeight = 1700))

    /** So many collections, one of them locked and one with a long name. */
    private fun collections(count: Int): UiState {
        val names = listOf("Ideas", "Travel", "Studio", "Reading", "Private", "Recipes for long winter evenings", "Garden", "Gift ideas", "Workshop", "Music")
        val colors = listOf("#1A2B45", "#18353B", "#40271E", "#3A2E1B", "#3E1D24", "#1B3328", "#2B3321")
        val known = listOf("ideas", "travel", "studio", "reading", "private")
        return sample().copy(shelfCategories = List(count) {
            ShelfCategory(known.getOrElse(it) { i -> "more-$i" }, names[it % names.size], colors[it % colors.size], locked = it == 4)
        })
    }

    /** Every kind as it is in Recent. */

    @Test fun recent_kinds_light() = kinds(false)
    @Test fun recent_kinds_dark() = kinds(true)

    @OptIn(androidx.compose.foundation.layout.ExperimentalLayoutApi::class)
    private fun kinds(dark: Boolean) = picture(dark = dark) {
        val ui = sample()
        androidx.compose.foundation.layout.FlowRow(
            Modifier.fillMaxSize().padding(16.dp),
            horizontalArrangement = androidx.compose.foundation.layout.Arrangement.spacedBy(10.dp),
            verticalArrangement = androidx.compose.foundation.layout.Arrangement.spacedBy(10.dp),
        ) {
            for (item in ui.shelfItems.filter { it.id in listOf("photo", "text", "link", "code", "color", "video", "note", "file") }) dev.cloudwind.app.ui.ClipGridCard(
                item = item, thumbPath = ui.shelfThumbPaths[item.id], onClick = {}, size = dev.cloudwind.app.ui.CardSize.STORY, inCloud = item.id == "video",
                modifier = Modifier.size(150.dp, 186.dp),
            )
        }
    }

    @Test fun grid_light() = grid(false)
    @Test fun grid_dark() = grid(true)
    private fun grid(dark: Boolean) = picture(phone.copy(screenHeight = 4000), dark) {
        ClipsGridScreen(ui = sample(), filter = ClipsFilter.All, homeActions = HomeActions(), onBack = {}, onSelectClip = {}, onRequestThumb = {})
    }
    /** The title stands next to the back button and gives way to what is at the end of the row. */
    private fun page(filter: ClipsFilter, config: DeviceConfig = phone, dark: Boolean = false, ui: UiState = sample()) = picture(config, dark) {
        ClipsGridScreen(ui = ui, filter = filter, homeActions = HomeActions(), onBack = {}, onSelectClip = {}, onRequestThumb = {}, onEditAll = {})
    }
    @Test fun page_all() = page(ClipsFilter.All)
    @Test fun page_favorites() = page(ClipsFilter.Favorites)
    @Test fun page_type() = page(ClipsFilter.Type("image"))
    @Test fun page_collection_dark() = page(ClipsFilter.Collection("travel"), dark = true)
    @Test fun page_long_name() = page(ClipsFilter.Collection("ideas"), ui = crowded())
    @Test fun page_long_name_small_large_text() = page(ClipsFilter.Collection("ideas"), small.copy(fontScale = 2f), ui = crowded())
    @Test fun page_private_open() = page(ClipsFilter.Collection("private"), ui = sample().let { ui ->
        ui.copy(lockedOpen = true, shelfCategories = ui.shelfCategories.map { if (it.locked) it.copy(name = "Private papers and keys of the boathouse") else it })
    })
    @Test fun page_all_small_large_text() = page(ClipsFilter.All, small.copy(fontScale = 2f))
    @Test fun received_dark_small() = page(ClipsFilter.FromPc, small, dark = true)
    @Test fun received_large_text() = page(ClipsFilter.FromPc, small.copy(fontScale = 2f))
    @Test fun received_light() = picture {
        ClipsGridScreen(ui = sample(), filter = ClipsFilter.FromPc, homeActions = HomeActions(), onBack = {}, onSelectClip = {}, onRequestThumb = {})
    }

    private fun detail(id: String, dark: Boolean = false) = picture(dark = dark, sheet = true) {
        val ui = sample()
        val item = ui.shelfItems.first { it.id == id }
        ClipDetailContent(
            item = item, categories = ui.shelfCategories, thumbPath = ui.shelfThumbPaths[id], onDismiss = {}, onMoveCategory = {},
            onToggleFavorite = {}, onDelete = {}, onCopy = {}, onOpen = {}, onShare = {},
        )
    }
    @Test fun detail_photo() = detail("photo")
    @Test fun detail_link() = detail("link")
    @Test fun detail_code() = detail("code")
    @Test fun detail_text() = detail("note")
    @Test fun detail_color() = detail("color")
    @Test fun detail_file() = detail("file")
    @Test fun detail_photo_dark() = detail("photo", dark = true)

    @Test fun settings_light() = settings(Appearance.LIGHT)
    @Test fun settings_dark() = settings(Appearance.DARK)
    @Test fun settings_large_text() = settings(Appearance.LIGHT, small.copy(fontScale = 1.5f, screenHeight = 3400))
    private fun settings(appearance: Appearance, config: DeviceConfig = phone.copy(screenHeight = 3000)) = picture(config, appearance == Appearance.DARK) {
        SettingsScreen(
            ui = sample().copy(
                devices = listOf(
                    DeviceRow("p", "Pixel 8 Pro", thisPhone = true, connected = false, computer = false),
                    DeviceRow("a", "Studio PC", thisPhone = false, connected = true, computer = true),
                ),
                cloud = CloudState(email = "someone@example.com", status = "Up to date"),
            ),
            onBack = {}, onSetDeviceName = {}, onSyncNow = {}, onOpenHomePc = {}, onOpenNotifications = {}, appearance = appearance,
        )
    }
    @Test fun pairing_light() = picture { PairingScreen(UiState(), {}, {}) }

    // ---- Sample library ----

    private val empty = UiState(
        loaded = true, paired = true, pcOnNetwork = true, pcName = "Studio PC", nowSecs = now, sharedCollections = true, deviceName = "Pixel 8 Pro",
        shelfLastSyncedAtMs = now * 1000 - 30_000,
    )

    private fun sample(): UiState {
        val art = mapOf("photo" to dunes, "link" to walk, "video" to pines, "coast" to coast, "tiles" to tiles, "snow" to snow)
        for ((id, bitmap) in art) putShelfThumbInCacheForTest("art://$id", bitmap.asImageBitmap())
        putShelfThumbInCacheForTest("art://ridge", pines.asImageBitmap())
        fun item(id: String, kind: String, minutes: Long, place: String, text: String? = null, title: String? = null, name: String? = null, mime: String? = null, rich: String? = null, size: Long = 40, star: Boolean = false) =
            ShelfItem(
                id = id, category = place, kind = kind, text = text, title = title, url = text.takeIf { kind == "link" }, color = text.takeIf { kind == "color" },
                name = name, mime = mime, size = size, favorite = star, source = "Studio PC", created = (now - minutes * 60) * 1000, updated = 1, has_file = name != null,
                has_thumb = id in art, image_kind = "preview".takeIf { kind == "link" && id in art }, has_rich = rich != null, rich_html = rich, inAll = true, sha256 = id,
            )
        return empty.copy(
            shelfCategories = listOf(
                ShelfCategory("ideas", "Ideas", "#1A2B45"), ShelfCategory("travel", "Travel", "#18353B"),
                ShelfCategory("studio", "Studio", "#40271E"), ShelfCategory("reading", "Reading", "#3A2E1B"), ShelfCategory("private", "Private", "#3E1D24", locked = true),
            ),
            hasLockKey = true,
            shelfItems = listOf(
                item("photo", "image", 3, "travel", name = "Dunes at noon.jpg", mime = "image/jpeg", size = 2_430_000, star = true),
                item("text", "text", 12, "ideas", text = "Keep the header quiet. The pictures do the talking."),
                item("link", "link", 26, "reading", text = "https://fieldnotes.example.org/north-coast", title = "Walking the North Coast in Nine Days"),
                item("code", "code", 48, "studio", text = "fun shelf(items: List<Clip>): Shelf {\n  // The newest come first.\n  val sorted = items\n    .filter { it.isReady }\n    .sortedByDescending { it.created }\n  return Shelf(\n    recent = sorted.take(12),\n    count = items.size,\n  )\n}", size = 260),
                item("color", "color", 75, "studio", text = "#E4572E", star = true),
                item("video", "file", 130, "travel", name = "Fog lifting.mp4", mime = "video/mp4", size = 48_200_000),
                item("file", "file", 190, "studio", name = "Boathouse plans.pdf", mime = "application/pdf", size = 2_400_000),
                item("note", "text", 300, "ideas", text = "For the cabin: two lamps, the long table, wool blankets, matches, the good knife, coffee for six mornings and the map with the pencil marks. Ask Sam about the boat before Thursday.", size = 180, star = true),
                item("site", "link", 1_500, "reading", text = "https://example.org/type/spacing"),
                item("rich", "text", 1_700, "reading", text = "Release notes: calmer cards, larger pictures and a page that starts with what came last.", rich = "<b>Release notes</b>: calmer cards, <i>larger pictures</i> and a page that starts with <a href=\"https://example.org\">what came last</a>."),
                item("coast", "image", 2_900, "travel", name = "Harbour.jpg", mime = "image/jpeg", size = 3_100_000, star = true),
                item("short", "text", 4_400, "ideas", text = "Oat milk"),
                item("tiles", "image", 5_900, "studio", name = "Tile pattern.png", mime = "image/png", size = 640_000),
                item("snow", "image", 7_300, "travel", name = "First snow.jpg", mime = "image/jpeg", size = 2_900_000),
                item("secret", "text", 7_400, "ideas").copy(secret = "api_key", custom_title = "Payment test key"),
            ),
            shelfThumbPaths = art.keys.associateWith { "art://$it" },
            onlyInCloud = setOf("video"),
            pendingFromPc = listOf(PendingOutboxDownload("a".repeat(32), "Boathouse walkthrough.mov", 1_420_000_000, "video/quicktime", now - 120)),
            fromPc = listOf(
                ReceivedEntry("b".repeat(32), "file", "Ridge line.jpg", null, "art://ridge", "image/jpeg", 1_900_000, now - 540),
                ReceivedEntry("c".repeat(32), "text", "Bring the revised notes to the next review.", "Bring the revised notes to the next review.", at = now - 2_000),
                ReceivedEntry("d".repeat(32), "link", "https://example.org/tickets", "https://example.org/tickets", at = now - 10_800),
                ReceivedEntry("e".repeat(32), "file", "Budget 2027.xlsx", null, null, "application/vnd.ms-excel", 48_000, now - 96_000),
            ),
        )
    }

    private fun crowded(): UiState = sample().let { ui ->
        ui.copy(
            pcOnNetwork = false, pcName = "Workstation in the attic studio by the window", shelfPendingCount = 2,
            shelfCategories = ui.shelfCategories.mapIndexed { i, c -> if (i == 0) c.copy(name = "Everything we might still want to do with the old boathouse") else c } +
                List(14) { ShelfCategory("more-$it", listOf("Recipes", "Gift ideas", "Garden", "Workshop drawings 2026")[it % 4], listOf("#1A2B45", "#3E1D24", "#1B3328", "#2B3321", null)[it % 5]) },
            shelfItems = ui.shelfItems.mapIndexed { i, item ->
                when (i) {
                    0 -> item.copy(id = "text-long", kind = "text", name = null, mime = null, has_thumb = false, has_file = false, text = "One word that is much too long: Donaudampfschifffahrtsgesellschaftskapitän.")
                    6 -> item.copy(name = "A very long file name that somebody forgot to shorten before sending it (final, really final) 2.pdf", created = (now - 200) * 1000)
                    else -> item
                }
            },
            quarantinedOps = listOf(
                QuarantinedShelfOp(
                    PendingShelfOp.AddFileItem(1, "x", "studio", "file", "Drawing set for the roof.zip", "application/zip", 88_000_000, "", now * 1000),
                    QuarantineReason.TOO_LARGE,
                ),
            ),
        )
    }

    // ---- Drawn pictures ----

    private fun argb(hex: Long, alpha: Int = 255) = (alpha shl 24) or hex.toInt()

    /** Ridges one behind the other, each a little nearer and deeper, with haze between them. */
    private fun hills(sky: List<Long>, sun: List<Float>?, sunColor: Long, ridges: List<Long>, start: Double, seed: Double, sharp: Double): Bitmap {
        val w = 512
        val h = 614
        val bitmap = Bitmap.createBitmap(w, h, Bitmap.Config.ARGB_8888)
        val canvas = Canvas(bitmap)
        val paint = Paint(Paint.ANTI_ALIAS_FLAG)
        paint.shader = LinearGradient(0f, 0f, 0f, (h * (start + 0.18)).toFloat(), sky.map { argb(it) }.toIntArray(), null, Shader.TileMode.CLAMP)
        canvas.drawRect(0f, 0f, w.toFloat(), h.toFloat(), paint)
        paint.shader = null
        if (sun != null) {
            paint.color = argb(sunColor, 56)
            canvas.drawCircle(sun[0] * w, sun[1] * h, sun[2] * w * 1.45f, paint)
            paint.color = argb(sunColor, 242)
            canvas.drawCircle(sun[0] * w, sun[1] * h, sun[2] * w, paint)
        }
        ridges.forEachIndexed { index, ridge ->
            val base = start + (1 - start) * index / ridges.size
            val path = Path().apply { moveTo(0f, h.toFloat()) }
            var top = h.toFloat()
            for (i in 0..250) {
                val x = i / 250.0
                val shape = sin(x * 3.1 + seed + index * 1.9) * 0.5 + sin(x * 7.3 + seed * 2 + index * 2.9) * 0.26 +
                    abs(sin(x * 13 + index * 4.1 + seed)) * sharp + sin(x * 41 + index) * sharp * 0.18
                val y = ((base + shape * 0.075) * h).toFloat()
                top = minOf(top, y)
                path.lineTo((x * w).toFloat(), y)
            }
            path.lineTo(w.toFloat(), h.toFloat())
            path.close()
            paint.shader = null
            paint.color = argb(ridge)
            canvas.drawPath(path, paint)
            if (index + 1 < ridges.size) {
                paint.shader = LinearGradient(0f, top, 0f, top + h * 0.34f, argb(ridge, 0), argb(sky.last(), 140), Shader.TileMode.CLAMP)
                canvas.drawPath(path, paint)
            }
        }
        return bitmap
    }

    /** A poster of plain shapes. */
    private fun poster(paper: Long, a: Long, b: Long, c: Long): Bitmap {
        val w = 512
        val h = 341
        val bitmap = Bitmap.createBitmap(w, h, Bitmap.Config.ARGB_8888)
        val canvas = Canvas(bitmap)
        canvas.drawColor(argb(paper))
        val paint = Paint(Paint.ANTI_ALIAS_FLAG)
        val u = h / 4f
        fun quarter(column: Float, row: Float, start: Float, color: Long) {
            paint.color = argb(color)
            canvas.drawArc(column * u - 2 * u, row * u - 2 * u, column * u + 2 * u, row * u + 2 * u, start, 90f, true, paint)
        }
        quarter(0f, 0f, 0f, a)
        quarter(4f, 0f, 90f, c)
        quarter(2f, 4f, 270f, b)
        quarter(6f, 4f, 180f, a)
        paint.color = argb(c)
        canvas.drawCircle(u, 3 * u, 0.75f * u, paint)
        paint.color = argb(b)
        canvas.drawCircle(5 * u, u, 0.5f * u, paint)
        return bitmap
    }

    private val dunes by lazy { hills(listOf(0xF9E3C8, 0xF4BE94, 0xEB9A6E), listOf(0.68f, 0.27f, 0.085f), 0xFFF6E3, listOf(0xDD9468, 0xC67350, 0x99503A, 0x64302B), 0.44, 0.6, 0.02) }
    private val pines by lazy { hills(listOf(0xF0F4F0, 0xD5E1DA), null, 0, listOf(0xB3C8BE, 0x85A497, 0x51766A, 0x27483F), 0.34, 2.2, 0.42) }
    private val coast by lazy { hills(listOf(0x2A4B73, 0x6E97B8, 0xF3C39A), listOf(0.3f, 0.42f, 0.06f), 0xFFF1D8, listOf(0x6F8CA3, 0x3F6480, 0x24465F, 0x122B3F), 0.5, 4.1, 0.05) }
    private val snow by lazy { hills(listOf(0xBBD4EE, 0xE6F0FA), null, 0, listOf(0xC7D9EC, 0x9FBBD9, 0xD9E6F3, 0xF4F8FC), 0.38, 5.3, 0.55) }
    private val walk by lazy { poster(0xF3EDE2, 0xE4572E, 0xF0B33A, 0x1F3F57) }
    private val tiles by lazy { poster(0x17364F, 0xF3EDE2, 0xE4572E, 0x7FB2A8) }
}

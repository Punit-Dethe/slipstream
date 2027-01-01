package dev.cloudwind.app

import app.cash.paparazzi.DeviceConfig
import app.cash.paparazzi.Paparazzi
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.Surface
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import dev.cloudwind.app.ui.CategoryEditorBody
import dev.cloudwind.app.ui.ClipDetailContent
import dev.cloudwind.app.ui.ClipsFilter
import dev.cloudwind.app.ui.ClipsGridScreen
import dev.cloudwind.app.ui.CollectionLock
import dev.cloudwind.app.ui.CollectionLockRows
import dev.cloudwind.app.ui.CwTheme
import dev.cloudwind.app.ui.LockCollectionBody
import dev.cloudwind.app.ui.NoScreenLockBody
import dev.cloudwind.app.ui.ShelfHomeScreen
import dev.cloudwind.core.ShelfCategory
import dev.cloudwind.core.ShelfItem
import org.junit.Rule
import org.junit.Test

/** Pictures of locked collections and protected items, in light and dark. Run: ./gradlew :app:recordPaparazziDebug */
class LockedPicturesTest {
    @get:Rule
    val paparazzi = Paparazzi(deviceConfig = DeviceConfig.PIXEL_5, theme = "android:Theme.Material.Light.NoActionBar")

    private val nowMs = 1_795_800_000_000L
    private val work = ShelfCategory("c1", "Work", "#0A84FF", 0, nowMs, locked = true)
    private val passport = ShelfCategory("c2", "Passport and visa papers", "#FF375F", 1, nowMs, locked = true)
    private val ideas = ShelfCategory("c3", "Ideas", "#30D158", 2, nowMs)

    private fun item(id: String, category: String, kind: String, text: String?, title: String? = null, secret: String? = null, name: String? = null, mime: String? = null, size: Long = 40, locked: Boolean = false) =
        ShelfItem(
            id = id, category = category, kind = kind, text = text, custom_title = title, name = name, mime = mime, size = size, source = "Studio PC",
            url = text?.takeIf { kind == "link" }, created = nowMs - 300_000, updated = nowMs - 300_000, has_file = mime != null, inAll = !locked, secret = secret, locked = locked,
        )

    private val inside = listOf(
        item("i1", "c1", "text", "Offer for the new office: 14 desks, two meeting rooms, from March.", title = "Office offer", locked = true),
        item("i2", "c1", "link", "https://example.com/contract", locked = true),
        item("i3", "c1", "file", null, name = "Salary-plan.pdf", mime = "application/pdf", size = 840_000, locked = true),
        item("i4", "c1", "text", null, title = "Server login", secret = "password", locked = true),
    )
    private val shown = listOf(
        item("p1", "c3", "text", null, title = "Bank card for travel", secret = "credit_card"),
        item("p2", "c3", "text", null, secret = "api_key"),
        item("p3", "c3", "file", null, title = "A long title that needs more than two lines on a card of this size", secret = "protected_file", mime = "", size = 0),
        item("n1", "c3", "text", "Paint the shelf blue, and buy new handles for the drawers."),
        item("p4", "c3", "link", null, secret = "sign_in_link"),
    )
    private val ui = UiState(
        loaded = true, paired = true, pcOnNetwork = true, pcHost = "192.168.1.42", nowSecs = nowMs / 1000, sharedCollections = true,
        shelfCategories = listOf(work, passport, ideas), shelfItems = shown, shelfLastSyncedAtMs = nowMs - 30_000, hasLockKey = true,
    )
    private val open = ui.copy(lockedOpen = true, lockedItems = inside)

    private fun picture(dark: Boolean, sheet: Boolean = false, content: @Composable () -> Unit) = paparazzi.snapshot {
        CloudwindTheme(dark = dark, dynamic = false) {
            Surface(Modifier.fillMaxSize(), color = if (sheet) CwTheme.colors.sheetBg else CwTheme.colors.bgApp) { content() }
        }
    }

    private fun home(dark: Boolean, ui: UiState) = picture(dark) {
        ShelfHomeScreen(ui = ui, onOpenClips = {}, onOpenCollections = {}, onNewCollection = {}, onEditCollection = {}, onOpenSettings = {}, onSyncNow = {})
    }
    @Test fun home_dark() = home(true, ui)
    @Test fun home_light() = home(false, ui)
    @Test fun home_open_dark() = home(true, open)
    @Test fun home_open_light() = home(false, open)

    private fun grid(dark: Boolean, ui: UiState, filter: ClipsFilter = ClipsFilter.Collection("c1")) = picture(dark) {
        ClipsGridScreen(ui = ui, filter = filter, homeActions = HomeActions(), onBack = {}, onSelectClip = {}, onRequestThumb = {})
    }
    @Test fun collection_closed_dark() = grid(true, ui)
    @Test fun collection_closed_light() = grid(false, ui)
    @Test fun collection_without_key_dark() = grid(true, ui.copy(hasLockKey = false))
    @Test fun collection_without_key_light() = grid(false, ui.copy(hasLockKey = false))
    @Test fun collection_open_dark() = grid(true, open)
    @Test fun collection_open_light() = grid(false, open)
    @Test fun collection_open_unreadable_dark() = grid(true, open.copy(lockedUnreadable = 2))
    @Test fun collection_open_unreadable_light() = grid(false, open.copy(lockedUnreadable = 2))
    @Test fun collection_open_empty_dark() = grid(true, open, ClipsFilter.Collection("c2"))
    @Test fun collection_open_empty_light() = grid(false, open, ClipsFilter.Collection("c2"))
    @Test fun protected_cards_dark() = grid(true, ui, ClipsFilter.All)
    @Test fun protected_cards_light() = grid(false, ui, ClipsFilter.All)

    private fun detail(dark: Boolean, item: ShelfItem, protected: Boolean, menu: Boolean = false) = picture(dark, sheet = true) {
        ClipDetailContent(
            item = item, categories = ui.shelfCategories, thumbPath = null, onDismiss = {}, onMoveCategory = {}, onAddCategory = {}, onRemoveCategory = {},
            multiCategory = true, showAllInPicker = true, onToggleFavorite = {}, currentPlace = "c3", onDeleteFromPlace = {}, onDeleteEverywhere = {},
            onCopy = {}, onOpen = {}, onShare = {}, previewMoreMenu = menu, onShow = if (item.secret != null) ({}) else null, onProtect = {}, protected = protected,
        )
    }
    private val revealed = item("p1", "c3", "text", "4000 0000 0000 0002, 12/29", title = "Bank card for travel", locked = true)
    @Test fun protected_sheet_dark() = detail(true, shown[0], true)
    @Test fun protected_sheet_light() = detail(false, shown[0], true)
    @Test fun protected_file_sheet_dark() = detail(true, shown[2], true)
    @Test fun protected_file_sheet_light() = detail(false, shown[2], true)
    @Test fun protected_sheet_shown_dark() = detail(true, revealed, true)
    @Test fun protected_sheet_shown_light() = detail(false, revealed, true)
    @Test fun unprotect_menu_dark() = detail(true, shown[0], true, menu = true)
    @Test fun unprotect_menu_light() = detail(false, shown[0], true, menu = true)
    @Test fun protect_menu_dark() = detail(true, shown[3], false, menu = true)
    @Test fun protect_menu_light() = detail(false, shown[3], false, menu = true)

    private fun editor(dark: Boolean, collection: ShelfCategory, lock: CollectionLock) = picture(dark, sheet = true) {
        CategoryEditorBody(collection, switches = true, onSave = { _, _, _ -> }, onDelete = {}) {
            CollectionLockRows(lock, onLock = {}, onUnlock = {}, onLockNow = {}, onRemoveLock = {})
        }
    }
    @Test fun editor_without_lock_dark() = editor(true, ideas, CollectionLock.NONE)
    @Test fun editor_without_lock_light() = editor(false, ideas, CollectionLock.NONE)
    @Test fun editor_closed_dark() = editor(true, work, CollectionLock.CLOSED)
    @Test fun editor_closed_light() = editor(false, work, CollectionLock.CLOSED)
    @Test fun editor_open_dark() = editor(true, work, CollectionLock.OPEN)
    @Test fun editor_open_light() = editor(false, work, CollectionLock.OPEN)

    private fun question(dark: Boolean, body: @Composable () -> Unit) = picture(dark, sheet = true) {
        Column(Modifier.padding(horizontal = 20.dp, vertical = 24.dp), verticalArrangement = Arrangement.spacedBy(20.dp)) { body() }
    }
    @Test fun lock_question_dark() = question(true) { LockCollectionBody("Work", {}, {}) }
    @Test fun lock_question_light() = question(false) { LockCollectionBody("Work", {}, {}) }
    @Test fun no_screen_lock_dark() = question(true) { NoScreenLockBody({}, {}) }
    @Test fun no_screen_lock_light() = question(false) { NoScreenLockBody({}, {}) }
}

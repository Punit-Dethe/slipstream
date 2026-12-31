package dev.cloudwind.app.ui

import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.snap
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.scaleIn
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.lazy.grid.GridCells
import androidx.compose.foundation.lazy.grid.LazyVerticalGrid
import androidx.compose.foundation.lazy.grid.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.cloudwind.app.CLIP_VIDEO
import dev.cloudwind.app.HomeActions
import dev.cloudwind.app.ShelfMirrorEngine
import dev.cloudwind.app.UiState
import dev.cloudwind.app.clipType
import dev.cloudwind.core.ShelfItem
import dev.cloudwind.core.ShelfSync

/**
 * 2-column Clips Grid (All / Favorites / Collection / Type) with search, type filter chips,
 * and lazy thumbnail loading. Also renders the dedicated "From your PC" view.
 */
@Composable
fun ClipsGridScreen(
    ui: UiState,
    filter: ClipsFilter,
    homeActions: HomeActions,
    onBack: () -> Unit,
    onSelectClip: (ShelfItem) -> Unit,
    onRequestThumb: (String) -> Unit,
    onSearchIds: suspend (String) -> Set<String>? = { null },
    onAddFilesToCategory: (String) -> Unit = {},
    onEditAll: (() -> Unit)? = null,
    onUnlock: () -> Unit = {},
    onLockNow: () -> Unit = {},
    onLoadPicture: suspend (ShelfItem) -> ByteArray? = { null },
) {
    val col = CwTheme.colors
    if (filter == ClipsFilter.FromPc) {
        FromPcFullScreen(ui = ui, a = homeActions, onBack = onBack)
        return
    }

    var searchOpen by remember { mutableStateOf(false) }
    var searchQuery by remember { mutableStateOf("") }
    val query = searchQuery.trim()
    var searchMatchIds by remember(query) { mutableStateOf<Set<String>?>(null) }
    var chipKind by remember(filter) { mutableStateOf<String?>(null) }
    var chipCategory by remember(filter) { mutableStateOf<String?>(null) }

    val collection = (filter as? ClipsFilter.Collection)?.let { shown -> ui.shelfCategories.firstOrNull { it.id == shown.categoryId } }
    val lock = when {
        collection?.locked != true -> CollectionLock.NONE
        ui.lockedOpen -> CollectionLock.OPEN
        ui.hasLockKey -> CollectionLock.CLOSED
        else -> CollectionLock.NO_KEY
    }
    val closed = lock == CollectionLock.CLOSED || lock == CollectionLock.NO_KEY

    LaunchedEffect(query, lock) {
        // Nothing of a locked collection is in the search index.
        if (query.isNotEmpty() && lock == CollectionLock.NONE) searchMatchIds = onSearchIds(query)
    }
    LaunchedEffect(closed) {
        if (closed) {
            searchOpen = false
            searchQuery = ""
        }
    }

    val screenTitle = when (filter) {
        ClipsFilter.All -> "All"
        ClipsFilter.Favorites -> "Favorites"
        ClipsFilter.FromPc -> if (ui.pcName.isNotBlank()) "From ${ui.pcName}" else "From your computer"
        is ClipsFilter.Collection -> collection?.name ?: "Collection"
        is ClipsFilter.Type -> kindLabel(filter.kind)
    }

    val excludedCatIds = remember(ui.shelfCategories) {
        ui.shelfCategories.filter { it.isExcludedFromAll }.mapTo(HashSet()) { it.id }
    }

    val source = if (lock == CollectionLock.NONE) ui.shelfItems else ui.lockedItems
    val filtered = remember(source, ui.sharedCollections, excludedCatIds, filter, chipKind, chipCategory, query, searchMatchIds) {
        source.filter { item ->
            val inExcluded = ShelfMirrorEngine.isExcludedFromAll(item, excludedCatIds)
            val baseMatch = when (filter) {
                ClipsFilter.All -> if (ui.sharedCollections) item.inAll else (query.isNotEmpty() || !inExcluded)
                ClipsFilter.Favorites -> item.favorite
                ClipsFilter.FromPc -> false
                is ClipsFilter.Collection -> item.isInCategory(filter.categoryId)
                is ClipsFilter.Type -> item.clipType == filter.kind && (query.isNotEmpty() || chipCategory != null || !inExcluded)
            }
            if (!baseMatch) return@filter false
            if (chipKind != null && item.clipType != chipKind) return@filter false
            if (chipCategory != null && !item.isInCategory(chipCategory!!)) return@filter false
            if (query.isNotEmpty()) {
                searchMatchIds?.contains(item.id) == true || ShelfMirrorEngine.matchesQuery(item, query)
            } else {
                true
            }
        }
    }

    val isCategoryScreen = filter is ClipsFilter.Collection

    Box(
        modifier = Modifier
            .fillMaxSize()
            .background(col.bgApp),
    ) {
        Column(
            modifier = Modifier
                .fillMaxSize()
                .statusBarsPadding(),
        ) {
        // ---- Top Navigation Row ----
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 16.dp, vertical = 4.dp),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Box(
                modifier = Modifier
                    .size(48.dp)
                    .semantics(mergeDescendants = true) {
                        contentDescription = "Back"
                        role = Role.Button
                    }
                    .springClickable(onClick = onBack),
                contentAlignment = Alignment.CenterStart,
            ) {
                Box(
                    modifier = Modifier
                        .size(36.dp)
                        .clip(CircleShape)
                        .background(col.pillBg)
                        .border(0.5.dp, col.cardBorder, CircleShape),
                    contentAlignment = Alignment.Center,
                ) {
                    BackArrowIcon(col.ink1, Modifier.size(16.dp))
                }
            }

            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                if (filter == ClipsFilter.All && ui.sharedCollections && onEditAll != null) {
                    Box(
                        modifier = Modifier
                            .size(48.dp)
                            .semantics(mergeDescendants = true) {
                                contentDescription = "All sync settings"
                                role = Role.Button
                            }
                            .springClickable(onClick = onEditAll),
                        contentAlignment = Alignment.CenterEnd,
                    ) {
                        Box(
                            modifier = Modifier
                                .size(36.dp)
                                .clip(CircleShape)
                                .background(col.pillBg)
                                .border(0.5.dp, col.cardBorder, CircleShape),
                            contentAlignment = Alignment.Center,
                        ) {
                            GearIcon(col.ink1, Modifier.size(16.dp))
                        }
                    }
                }
                if (lock == CollectionLock.OPEN) {
                    Row(
                        modifier = Modifier
                            .heightIn(min = 48.dp)
                            .semantics(mergeDescendants = true) { role = Role.Button }
                            .springClickable(onClick = onLockNow),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Row(
                            modifier = Modifier
                                .height(36.dp)
                                .clip(CircleShape)
                                .background(col.pillBg)
                                .border(0.5.dp, col.cardBorder, CircleShape)
                                .padding(horizontal = 13.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(7.dp),
                        ) {
                            LockIcon(col.ink1, Modifier.size(15.dp))
                            Text("Lock now", fontSize = 13.5.sp, fontWeight = FontWeight.Medium, color = col.ink1)
                        }
                    }
                }
                if (!closed) Box(
                    modifier = Modifier
                        .size(48.dp)
                        .semantics(mergeDescendants = true) {
                            contentDescription = if (searchOpen) "Close search" else "Search"
                            role = Role.Button
                        }
                        .springClickable {
                            searchOpen = !searchOpen
                            if (!searchOpen) searchQuery = ""
                        },
                    contentAlignment = Alignment.CenterEnd,
                ) {
                    Box(
                        modifier = Modifier
                            .size(36.dp)
                            .clip(CircleShape)
                            .background(if (searchOpen) col.accent else col.pillBg)
                            .border(0.5.dp, col.cardBorder, CircleShape),
                        contentAlignment = Alignment.Center,
                    ) {
                        SearchIcon(if (searchOpen) col.onAccent else col.ink1, Modifier.size(16.dp))
                    }
                }
            }
        }

        // ---- Large Title ----
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 16.dp, vertical = 2.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Text(
                text = screenTitle,
                fontSize = 30.sp,
                fontWeight = FontWeight.Bold,
                letterSpacing = (-0.9).sp,
                color = col.ink1,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f, fill = false),
            )
        }

        AnimatedContent(
            targetState = closed,
            transitionSpec = {
                // What was open is gone at once when it locks.
                if (targetState) fadeIn(tween(200)) togetherWith fadeOut(snap())
                else (fadeIn(tween(220)) + scaleIn(tween(240), initialScale = 0.985f)) togetherWith fadeOut(tween(120))
            },
            label = "locked",
        ) { hidden ->
        if (hidden) LockedCollectionNotice(screenTitle, hasKey = lock != CollectionLock.NO_KEY, onUnlock = onUnlock)
        else Column(Modifier.fillMaxSize()) {
        // ---- Collapsible Search Bar ----
        AnimatedVisibility(visible = searchOpen) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 16.dp, vertical = 8.dp)
                    .height(42.dp)
                    .clip(RoundedCornerShape(12.dp))
                    .background(col.pillBg)
                    .border(0.5.dp, col.cardBorder, RoundedCornerShape(12.dp))
                    .padding(horizontal = 12.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                SearchIcon(col.ink2, Modifier.size(15.dp))
                Box(Modifier.weight(1f), contentAlignment = Alignment.CenterStart) {
                    if (searchQuery.isEmpty()) {
                        Text("Search clips…", fontSize = 15.sp, color = col.ink3)
                    }
                    BasicTextField(
                        value = searchQuery,
                        onValueChange = { searchQuery = it },
                        singleLine = true,
                        textStyle = TextStyle(color = col.ink1, fontSize = 15.sp),
                        cursorBrush = SolidColor(col.accent),
                        modifier = Modifier.fillMaxWidth(),
                    )
                }
                if (searchQuery.isNotEmpty()) {
                    Box(
                        modifier = Modifier
                            .size(36.dp)
                            .semantics(mergeDescendants = true) {
                                contentDescription = "Clear search"
                                role = Role.Button
                            }
                            .clickable { searchQuery = "" },
                        contentAlignment = Alignment.Center,
                    ) {
                        Box(
                            modifier = Modifier
                                .size(22.dp)
                                .clip(CircleShape)
                                .background(col.bgElevated),
                            contentAlignment = Alignment.Center,
                        ) {
                            CloseIcon(col.ink2, Modifier.size(11.dp))
                        }
                    }
                }
            }
        }

        // ---- Filter Chips Row ----
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .horizontalScroll(rememberScrollState())
                .padding(horizontal = 16.dp, vertical = 2.dp),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            if (filter is ClipsFilter.Type) {
                FilterPill(
                    label = "All",
                    selected = chipCategory == null,
                    onClick = { chipCategory = null },
                )
                ui.shelfCategories.filterNot { it.locked }.forEach { cat ->
                    FilterPill(
                        label = cat.name,
                        selected = chipCategory == cat.id,
                        onClick = { chipCategory = if (chipCategory == cat.id) null else cat.id },
                    )
                }
            } else {
                val typeChips = listOf(
                    null to "All",
                    ShelfSync.KIND_TEXT to "Text",
                    ShelfSync.KIND_CODE to "Code",
                    ShelfSync.KIND_LINK to "Link",
                    ShelfSync.KIND_IMAGE to "Image",
                    CLIP_VIDEO to "Video",
                    ShelfSync.KIND_FILE to "File",
                    ShelfSync.KIND_COLOR to "Color",
                )
                typeChips.forEach { (kind, label) ->
                    FilterPill(
                        label = label,
                        kind = kind,
                        selected = chipKind == kind,
                        onClick = { chipKind = kind },
                    )
                }
            }
        }

        if (lock == CollectionLock.OPEN && ui.lockedUnreadable > 0) {
            Text(
                text = if (ui.lockedUnreadable == 1) "1 item can't be shown on this phone yet. Sync your devices, then open it again."
                else "${ui.lockedUnreadable} items can't be shown on this phone yet. Sync your devices, then open them again.",
                fontSize = 13.sp,
                lineHeight = 18.sp,
                color = col.amber,
                modifier = Modifier.padding(horizontal = 16.dp, vertical = 6.dp),
            )
        }

        // ---- 2-Column Clips Grid ----
        if (filtered.isEmpty()) {
            val hasFilter = searchQuery.isNotBlank() || chipKind != null || chipCategory != null
            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .padding(horizontal = 24.dp),
                contentAlignment = Alignment.Center,
            ) {
                Column(
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    Text(
                        text = if (hasFilter) "No matching clips" else "No clips here yet",
                        fontSize = 18.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = col.ink1,
                        textAlign = TextAlign.Center,
                    )
                    Text(
                        text = if (hasFilter) {
                            "Try a different search or clear the filter."
                        } else if (filter == ClipsFilter.All && ui.sharedCollections) {
                            "Items synced from your devices appear here."
                        } else {
                            "Share from another app and choose Add to collection."
                        },
                        fontSize = 14.sp,
                        color = col.ink2,
                        textAlign = TextAlign.Center,
                    )
                }
            }
        } else {
            LazyVerticalGrid(
                columns = GridCells.Adaptive(150.dp),
                modifier = Modifier
                    .fillMaxSize()
                    .navigationBarsPadding(),
                contentPadding = PaddingValues(
                    start = 16.dp,
                    end = 16.dp,
                    top = 4.dp,
                    bottom = if (isCategoryScreen) FabScrollClearance else 28.dp,
                ),
                horizontalArrangement = Arrangement.spacedBy(10.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                items(filtered, key = { it.id }) { item ->
                    if (item.has_thumb && !item.locked && item.id !in ui.shelfThumbPaths) {
                        LaunchedEffect(item.id, ui.cloud.files, ui.pcOnNetwork) { onRequestThumb(item.id) }
                    }
                    var picture by remember(item.id) { mutableStateOf<ByteArray?>(null) }
                    if (item.has_thumb && item.locked) LaunchedEffect(item.id, item.updated) { picture = onLoadPicture(item) }
                    ClipGridCard(
                        item = item,
                        thumbPath = ui.shelfThumbPaths[item.id].takeUnless { item.locked },
                        picture = picture,
                        onClick = { onSelectClip(item) },
                        inCloud = item.sha256 in ui.onlyInCloud,
                    )
                }
            }
        }
        }
        }
        }

        if (filter is ClipsFilter.Collection && lock != CollectionLock.NO_KEY) {
            AddToCategoryFab(
                categoryName = screenTitle,
                onClick = { onAddFilesToCategory(filter.categoryId) },
                modifier = Modifier.align(Alignment.BottomEnd),
            )
        }
    }
}

@Composable
private fun FilterPill(
    label: String,
    kind: String? = null,
    selected: Boolean,
    onClick: () -> Unit,
) {
    val col = CwTheme.colors
    val bg = if (selected) col.accent else col.pillBg
    val fg = if (selected) col.onAccent else col.ink1
    Box(
        modifier = Modifier
            .heightIn(min = 48.dp)
            .semantics { role = Role.Button }
            .springClickable(onClick = onClick),
        contentAlignment = Alignment.Center,
    ) {
        Row(
            modifier = Modifier
                .heightIn(min = 32.dp)
                .clip(CircleShape)
                .background(bg)
                .padding(horizontal = 13.dp, vertical = 4.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            if (kind != null) {
                KindIcon(kind, fg.copy(alpha = if (selected) 1f else 0.78f), Modifier.size(13.dp))
            }
            Text(
                text = label,
                fontSize = 13.sp,
                fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
                color = fg,
                maxLines = 1,
            )
        }
    }
}

@Composable
private fun FromPcFullScreen(
    ui: UiState,
    a: HomeActions,
    onBack: () -> Unit,
) {
    val col = CwTheme.colors
    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(col.bgApp)
            .statusBarsPadding()
            .padding(horizontal = 16.dp)
            .navigationBarsPadding(),
        verticalArrangement = Arrangement.spacedBy(16.dp),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(top = 4.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Box(
                modifier = Modifier
                    .size(48.dp)
                    .semantics(mergeDescendants = true) {
                        contentDescription = "Back"
                        role = Role.Button
                    }
                    .springClickable(onClick = onBack),
                contentAlignment = Alignment.CenterStart,
            ) {
                Box(
                    modifier = Modifier
                        .size(36.dp)
                        .clip(CircleShape)
                        .background(col.pillBg)
                        .border(0.5.dp, col.cardBorder, CircleShape),
                    contentAlignment = Alignment.Center,
                ) {
                    BackArrowIcon(col.ink1, Modifier.size(16.dp))
                }
            }
        }
        Text(
            text = if (ui.pcName.isNotBlank()) "From ${ui.pcName}" else "From your computer",
            fontSize = 30.sp,
            fontWeight = FontWeight.Bold,
            letterSpacing = (-0.9).sp,
            color = col.ink1,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
        FromPcCard(ui = ui, a = a)
    }
}

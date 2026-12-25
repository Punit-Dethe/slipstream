package dev.cloudwind.app.ui

import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.snap
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.scaleIn
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.width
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
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.cloudwind.app.CLIP_PROTECTED
import dev.cloudwind.app.CLIP_VIDEO
import dev.cloudwind.app.HomeActions
import dev.cloudwind.app.PendingShelfOp
import dev.cloudwind.app.ShelfMirrorEngine
import dev.cloudwind.app.UiState
import dev.cloudwind.app.clipType
import dev.cloudwind.app.formatBytes
import dev.cloudwind.app.isRichTextClip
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
                            .background(if (searchOpen) col.blue else col.pillBg)
                            .border(0.5.dp, col.cardBorder, CircleShape),
                        contentAlignment = Alignment.Center,
                    ) {
                        SearchIcon(if (searchOpen) Color.White else col.ink1, Modifier.size(16.dp))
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
            if (filter == ClipsFilter.All && ui.sharedCollections) {
                CollectionMarks(ui.allSwitches.shared, ui.allSwitches.cloud)
            }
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
                        cursorBrush = SolidColor(col.blue),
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
                columns = GridCells.Fixed(2),
                modifier = Modifier
                    .fillMaxSize()
                    .navigationBarsPadding(),
                contentPadding = PaddingValues(
                    start = 16.dp,
                    end = 16.dp,
                    top = 4.dp,
                    bottom = if (isCategoryScreen) FabScrollClearance else 28.dp,
                ),
                horizontalArrangement = Arrangement.spacedBy(12.dp),
                verticalArrangement = Arrangement.spacedBy(12.dp),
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
    val bg = if (selected) col.blue else col.pillBg
    val fg = if (selected) Color.White else col.ink1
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
                .then(if (!selected) Modifier.border(0.5.dp, col.cardBorder, CircleShape) else Modifier)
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
fun ClipGridCard(
    item: ShelfItem,
    thumbPath: String?,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    mediaUri: String? = null,
    inCloud: Boolean = false,
    picture: ByteArray? = null,
) {
    val col = CwTheme.colors
    val shape = RoundedCornerShape(16.dp)
    val isPending = PendingShelfOp.isPendingId(item.id)

    val kind = item.clipType
    val isCode = kind == ShelfSync.KIND_CODE
    val isFile = kind == ShelfSync.KIND_FILE
    val isRich = item.isRichTextClip
    val cardBgModifier = when {
        isCode && col.isDark -> Modifier.background(
            Brush.verticalGradient(listOf(Color(0xFF14161A), Color(0xFF111317))),
        )
        (isFile || isRich) && col.isDark -> Modifier.background(
            Brush.verticalGradient(listOf(Color(0xFF191A1D), Color(0xFF16171A), Color(0xFF141518))),
        )
        else -> Modifier.background(col.bgCard)
    }
    val cardBorderColor = if ((isCode || isFile || isRich) && col.isDark) Color(0x12FFFFFF) else col.cardBorder

    Box(
        modifier = modifier
            .fillMaxWidth()
            .height(166.dp)
            .clip(shape)
            .then(cardBgModifier)
            .border(0.5.dp, cardBorderColor, shape)
            .springClickable(pressedScale = 0.97f, onClick = onClick),
    ) {
        when (kind) {
            CLIP_PROTECTED -> ProtectedCard(item)

            ShelfSync.KIND_COLOR -> {
                val hex = (item.color ?: item.text ?: "#0A84FF").trim()
                val swatch = parseHexColor(hex, col.blue)
                Box(
                    modifier = Modifier
                        .fillMaxSize()
                        .background(swatch),
                )
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(86.dp)
                        .align(Alignment.BottomCenter)
                        .background(
                            Brush.verticalGradient(
                                listOf(Color.Transparent, Color(0xB8000000)),
                            ),
                        ),
                )
                Text(
                    modifier = Modifier
                        .align(Alignment.BottomStart)
                        .fillMaxWidth()
                        .padding(12.dp),
                    text = hex.uppercase(),
                    fontSize = 15.sp,
                    fontWeight = FontWeight.SemiBold,
                    fontFamily = FontFamily.Monospace,
                    color = Color.White,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }

            ShelfSync.KIND_IMAGE, CLIP_VIDEO -> {
                ShelfThumbImage(
                    path = thumbPath,
                    mediaUri = mediaUri,
                    data = picture,
                    modifier = Modifier.fillMaxSize(),
                    contentScale = ContentScale.Crop,
                    placeholder = {
                        if (kind == ShelfSync.KIND_IMAGE) ArtworkThumbnail(
                            art = thumbArtForItem(item.name.orEmpty(), "", false, item.id.hashCode().toLong()),
                            modifier = Modifier.fillMaxSize(),
                            cornerRadius = 0.dp,
                        )
                    },
                )
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(92.dp)
                        .align(Alignment.BottomCenter)
                        .background(
                            Brush.verticalGradient(
                                listOf(Color.Transparent, Color(0xD9000000)),
                            ),
                        ),
                )
                if (kind == CLIP_VIDEO) {
                    VideoPlayBadge(Modifier.align(Alignment.Center))
                }
                Text(
                    modifier = Modifier
                        .align(Alignment.BottomStart)
                        .fillMaxWidth()
                        .padding(12.dp),
                    text = item.name?.takeIf { it.isNotBlank() } ?: kindLabel(kind),
                    fontSize = 13.sp,
                    fontWeight = FontWeight.Medium,
                    color = Color.White,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }

            ShelfSync.KIND_LINK -> {
                val url = item.url ?: item.text.orEmpty()
                val host = ShelfMirrorEngine.extractHost(url) ?: url
                val title = item.title?.takeIf { it.isNotBlank() }
                if (thumbPath != null) {
                    ShelfThumbImage(
                        path = thumbPath,
                        modifier = Modifier.fillMaxSize(),
                        contentScale = ContentScale.Crop,
                    )
                    Box(
                        modifier = Modifier
                            .fillMaxWidth()
                            .height(104.dp)
                            .align(Alignment.BottomCenter)
                            .background(
                                Brush.verticalGradient(
                                    listOf(Color.Transparent, Color(0xE0000000)),
                                ),
                            ),
                    )
                    Text(
                        modifier = Modifier
                            .align(Alignment.BottomStart)
                            .fillMaxWidth()
                            .padding(12.dp),
                        text = title ?: host,
                        fontSize = 13.5.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = Color.White,
                        maxLines = 2,
                        overflow = TextOverflow.Ellipsis,
                    )
                } else {
                    Column(
                        modifier = Modifier
                            .fillMaxSize()
                            .padding(13.dp),
                        verticalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        Box(
                            modifier = Modifier
                                .size(28.dp)
                                .clip(RoundedCornerShape(8.dp))
                                .background(col.blueTint),
                            contentAlignment = Alignment.Center,
                        ) {
                            LinkTypeIcon(col.blue, Modifier.size(15.dp))
                        }
                        Text(
                            text = title ?: host,
                            fontSize = 14.sp,
                            lineHeight = 18.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = col.ink1,
                            maxLines = 3,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }
            }

            ShelfSync.KIND_FILE -> {
                val family = remember(item.name, item.mime) { classifyFileFamily(item.name, item.mime) }
                val extBadge = remember(item.name, item.mime) { fileExtensionBadge(item.name, item.mime) }
                val displayName = item.custom_title?.takeIf { it.isNotBlank() }
                    ?: item.name?.takeIf { it.isNotBlank() }
                    ?: "File"
                val footerMeta = listOfNotNull(
                    extBadge,
                    item.size.takeIf { it > 0L }?.let(::formatBytes),
                ).joinToString(" · ")

                Box(Modifier.fillMaxSize()) {
                    // Subtle bottom scrim matching desktop Metadata Defined fade.
                    if (col.isDark) {
                        Box(
                            modifier = Modifier
                                .fillMaxWidth()
                                .height(62.dp)
                                .align(Alignment.BottomCenter)
                                .background(
                                    Brush.verticalGradient(
                                        listOf(Color.Transparent, Color(0x55000000), Color(0x88000000)),
                                    ),
                                ),
                        )
                    }
                    // Optically centered brushed-metallic glyph in the upper visual band.
                    Box(
                        modifier = Modifier
                            .fillMaxWidth()
                            .height(94.dp)
                            .align(Alignment.TopCenter),
                        contentAlignment = Alignment.Center,
                    ) {
                        FileCardGlyph(
                            family = family,
                            modifier = Modifier.size(40.dp),
                        )
                    }
                    // Bottom-aligned filename + metadata footer.
                    Column(
                        modifier = Modifier
                            .align(Alignment.BottomStart)
                            .fillMaxWidth()
                            .padding(horizontal = 13.dp, vertical = 12.dp),
                        verticalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        Text(
                            text = displayName,
                            fontSize = 13.5.sp,
                            lineHeight = 17.5.sp,
                            fontWeight = FontWeight.Medium,
                            color = col.ink1,
                            maxLines = 2,
                            overflow = TextOverflow.Ellipsis,
                        )
                        Text(
                            text = footerMeta,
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

            ShelfSync.KIND_CODE -> {
                val rawCode = (item.text ?: item.title ?: item.name ?: "").trim()
                val lang = remember(rawCode) { detectCodeLanguage(rawCode) }
                val highlighted = remember(rawCode, col.isDark) {
                    highlightCode(rawCode, isDark = col.isDark, maxLines = 6, maxLineChars = 96)
                }
                val customTitle = item.custom_title?.takeIf { it.isNotBlank() }

                Box(Modifier.fillMaxSize()) {
                    Text(
                        modifier = Modifier
                            .fillMaxSize()
                            .padding(start = 12.dp, end = 12.dp, top = 12.dp, bottom = 36.dp),
                        text = if (highlighted.isNotEmpty()) highlighted else androidx.compose.ui.text.AnnotatedString("(empty)"),
                        fontSize = 11.5.sp,
                        lineHeight = 16.sp,
                        fontFamily = FontFamily.Monospace,
                        maxLines = if (customTitle != null) 5 else 6,
                        softWrap = false,
                        overflow = TextOverflow.Clip,
                    )
                    // Smooth bottom fade so code lines dissolve cleanly into the language footer.
                    Box(
                        modifier = Modifier
                            .fillMaxWidth()
                            .height(54.dp)
                            .align(Alignment.BottomCenter)
                            .background(
                                Brush.verticalGradient(
                                    if (col.isDark) {
                                        listOf(Color.Transparent, Color(0xCC111317), Color(0xF5111317))
                                    } else {
                                        listOf(Color.Transparent, Color(0xDDF8F9FB), Color(0xFFF8F9FB))
                                    },
                                ),
                            ),
                    )
                    Column(
                        modifier = Modifier
                            .align(Alignment.BottomStart)
                            .fillMaxWidth()
                            .padding(horizontal = 12.dp, vertical = 10.dp),
                        verticalArrangement = Arrangement.spacedBy(2.dp),
                    ) {
                        if (customTitle != null) {
                            Text(
                                text = customTitle,
                                fontSize = 12.5.sp,
                                fontWeight = FontWeight.Medium,
                                color = col.ink1,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                        Row(
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(5.dp),
                        ) {
                            CodeTypeIcon(
                                tint = if (col.isDark) Color(0xFFC5A4ED) else Color(0xFF8250DF),
                                modifier = Modifier.size(11.dp),
                            )
                            Text(
                                text = lang,
                                fontSize = 11.sp,
                                fontWeight = FontWeight.Medium,
                                letterSpacing = 0.2.sp,
                                color = if (col.isDark) Color(0xFFB9BEC8) else col.ink2,
                                maxLines = 1,
                            )
                        }
                    }
                }
            }

            else -> {
                val body = (item.text ?: item.title ?: item.name ?: "").trim()
                val customTitle = item.custom_title?.takeIf { it.isNotBlank() }
                if (isRich && customTitle == null) {
                    val richStyled = remember(item.rich_html, col.isDark) {
                        parseRichHtmlToAnnotatedString(item.rich_html, col.isDark, col.ink1, maxBlocks = 5)
                    }
                    Box(Modifier.fillMaxSize()) {
                        if (richStyled != null) {
                            Text(
                                modifier = Modifier
                                    .fillMaxSize()
                                    .padding(start = 13.dp, end = 13.dp, top = 13.dp, bottom = 34.dp),
                                text = richStyled,
                                lineHeight = 19.sp,
                                maxLines = 5,
                                overflow = TextOverflow.Ellipsis,
                            )
                        } else {
                            Text(
                                modifier = Modifier
                                    .fillMaxSize()
                                    .padding(start = 13.dp, end = 13.dp, top = 13.dp, bottom = 34.dp),
                                text = body.ifEmpty { "(empty)" },
                                fontSize = 13.5.sp,
                                lineHeight = 19.sp,
                                color = col.ink1,
                                maxLines = 5,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                        Box(
                            modifier = Modifier
                                .fillMaxWidth()
                                .height(46.dp)
                                .align(Alignment.BottomCenter)
                                .background(
                                    Brush.verticalGradient(
                                        if (col.isDark) {
                                            listOf(Color.Transparent, Color(0xBA1C1D20), Color(0xEE1C1D20))
                                        } else {
                                            listOf(Color.Transparent, Color(0xCCF9FAFC), Color(0xFFF9FAFC))
                                        },
                                    ),
                                ),
                        )
                        Row(
                            modifier = Modifier
                                .align(Alignment.BottomStart)
                                .padding(horizontal = 13.dp, vertical = 10.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(5.dp),
                        ) {
                            Text(
                                text = "Aa",
                                fontSize = 11.sp,
                                fontWeight = FontWeight.SemiBold,
                                fontFamily = FontFamily.Serif,
                                color = if (col.isDark) Color(0xFF6CB4FF) else Color(0xFF0969DA),
                            )
                            Text(
                                text = "Rich Text",
                                fontSize = 11.sp,
                                fontWeight = FontWeight.Medium,
                                letterSpacing = 0.2.sp,
                                color = if (col.isDark) Color(0xFFB9BEC8) else col.ink2,
                            )
                        }
                    }
                } else {
                    Text(
                        modifier = Modifier
                            .fillMaxSize()
                            .padding(13.dp),
                        text = customTitle ?: body.ifEmpty { "(empty)" },
                        fontSize = 13.5.sp,
                        lineHeight = 18.5.sp,
                        fontWeight = if (customTitle != null) FontWeight.SemiBold else FontWeight.Normal,
                        color = col.ink1,
                        maxLines = 5,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }
        }

        if (isPending) {
            Box(
                Modifier.align(Alignment.BottomEnd)
                    .padding(10.dp)
                    .size(8.dp)
                    .clip(CircleShape)
                    .background(col.amberSolid)
                    .semantics { contentDescription = "Waiting to sync" },
            )
        }

        if (inCloud) InCloudMark(Modifier.align(Alignment.TopStart).padding(9.dp))

        // Top-right favorite star badge
        if (item.favorite) {
            Box(
                modifier = Modifier
                    .align(Alignment.TopEnd)
                    .padding(9.dp)
                    .size(22.dp)
                    .clip(CircleShape)
                    .background(Color(0x99000000)),
                contentAlignment = Alignment.Center,
            ) {
                StarIcon(col.amberSolid, filled = true, modifier = Modifier.size(12.dp))
            }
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

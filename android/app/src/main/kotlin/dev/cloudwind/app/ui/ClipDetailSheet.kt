package dev.cloudwind.app.ui

import androidx.compose.animation.animateContentSize
import androidx.compose.animation.core.spring
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.aspectRatio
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
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.ModalBottomSheetProperties
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.OutlinedTextFieldDefaults
import androidx.compose.material3.Text
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.disabled
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.toggleableState
import androidx.compose.ui.state.ToggleableState
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.window.SecureFlagPolicy
import dev.cloudwind.app.CLIP_PROTECTED
import dev.cloudwind.app.CLIP_VIDEO
import dev.cloudwind.app.CollectionSwitches
import dev.cloudwind.app.PendingShelfOp
import dev.cloudwind.app.clipType
import dev.cloudwind.app.formatBytes
import dev.cloudwind.app.isFileClip
import dev.cloudwind.app.isRichTextClip
import dev.cloudwind.core.SharedLibrary
import dev.cloudwind.core.ShelfCategory
import dev.cloudwind.core.ShelfItem
import dev.cloudwind.core.ShelfSync

internal fun canUntickPlaceInPicker(item: ShelfItem, placeId: String, sharedCollections: Boolean): Boolean {
    val isMember = if (placeId == SharedLibrary.ALL_UID) item.inAll else item.isInCategory(placeId)
    if (!isMember) return false
    return if (sharedCollections) item.placesCount > 1 else item.effectiveCategories.size > 1
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun ClipDetailSheet(
    item: ShelfItem,
    categories: List<ShelfCategory>,
    thumbPath: String?,
    onDismiss: () -> Unit,
    onMoveCategory: ((String) -> Unit)? = null,
    onAddCategory: ((String) -> Unit)? = null,
    onRemoveCategory: ((String) -> Unit)? = null,
    multiCategory: Boolean = false,
    showAllInPicker: Boolean = false,
    onToggleFavorite: (() -> Unit)? = null,
    onDelete: (() -> Unit)? = null,
    currentPlace: String? = null,
    onDeleteFromPlace: (() -> Unit)? = null,
    onDeleteEverywhere: (() -> Unit)? = null,
    onCopy: ((resolvedText: String?) -> Unit)? = null,
    onOpen: (() -> Unit)? = null,
    onShare: ((resolvedText: String?) -> Unit)? = null,
    onLoadFullText: suspend (ShelfItem) -> String? = { it.text },
    primaryLabel: String? = null,
    mediaUri: String? = null,
    removeLabel: String = "Delete clip",
    inCloud: Boolean = false,
    /** The file is in Downloads/Slipstream. */
    savedHere: Boolean = false,
    /** The picture of an encrypted item. */
    picture: ByteArray? = null,
    /** Shows what is in a protected item, after the unlock. */
    onShow: (() -> Unit)? = null,
    /** Protects the item, or takes the protection away. */
    onProtect: (() -> Unit)? = null,
    protected: Boolean = false,
) {
    val col = CwTheme.colors
    val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)

    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = sheetState,
        containerColor = col.sheetBg,
        shape = RoundedCornerShape(topStart = 28.dp, topEnd = 28.dp),
        dragHandle = { SheetDragHandle() },
        // The sheet is a window of its own.
        properties = ModalBottomSheetProperties(
            securePolicy = if (item.locked || item.secret != null) SecureFlagPolicy.SecureOn else SecureFlagPolicy.Inherit,
        ),
    ) {
        ClipDetailContent(
            item = item,
            categories = categories,
            thumbPath = thumbPath,
            onDismiss = onDismiss,
            onMoveCategory = onMoveCategory,
            onAddCategory = onAddCategory,
            onRemoveCategory = onRemoveCategory,
            multiCategory = multiCategory,
            showAllInPicker = showAllInPicker,
            onToggleFavorite = onToggleFavorite,
            onDelete = onDelete,
            currentPlace = currentPlace,
            onDeleteFromPlace = onDeleteFromPlace,
            onDeleteEverywhere = onDeleteEverywhere,
            onCopy = onCopy,
            onOpen = onOpen,
            onShare = onShare,
            onLoadFullText = onLoadFullText,
            primaryLabel = primaryLabel,
            mediaUri = mediaUri,
            removeLabel = removeLabel,
            inCloud = inCloud,
            savedHere = savedHere,
            picture = picture,
            onShow = onShow,
            onProtect = onProtect,
            protected = protected,
        )
    }
}

/** Standalone composable body so it can be rendered both in [ClipDetailSheet] and Paparazzi screenshots. */
@OptIn(ExperimentalLayoutApi::class)
@Composable
fun ClipDetailContent(
    item: ShelfItem,
    categories: List<ShelfCategory>,
    thumbPath: String?,
    onDismiss: () -> Unit,
    onMoveCategory: ((String) -> Unit)? = null,
    onAddCategory: ((String) -> Unit)? = null,
    onRemoveCategory: ((String) -> Unit)? = null,
    multiCategory: Boolean = false,
    showAllInPicker: Boolean = false,
    onToggleFavorite: (() -> Unit)? = null,
    onDelete: (() -> Unit)? = null,
    currentPlace: String? = null,
    onDeleteFromPlace: (() -> Unit)? = null,
    onDeleteEverywhere: (() -> Unit)? = null,
    onCopy: ((resolvedText: String?) -> Unit)? = null,
    onOpen: (() -> Unit)? = null,
    onShare: ((resolvedText: String?) -> Unit)? = null,
    onLoadFullText: suspend (ShelfItem) -> String? = { it.text },
    primaryLabel: String? = null,
    mediaUri: String? = null,
    removeLabel: String = "Delete clip",
    inCloud: Boolean = false,
    /** The file is in Downloads/Slipstream. */
    savedHere: Boolean = false,
    previewMoreMenu: Boolean = false,
    picture: ByteArray? = null,
    onShow: (() -> Unit)? = null,
    onProtect: (() -> Unit)? = null,
    protected: Boolean = false,
) {
    val col = CwTheme.colors
    var catMenuOpen by remember { mutableStateOf(false) }
    var moreMenuOpen by remember { mutableStateOf(false) }
    var readerExpanded by remember(item.id) { mutableStateOf(false) }
    var fullText by remember(item.id, item.text) { mutableStateOf(item.text) }
    var loadingFullText by remember(item.id) { mutableStateOf(false) }

    val needsFullText = item.has_file &&
        (item.kind == ShelfSync.KIND_TEXT || item.kind == ShelfSync.KIND_CODE) &&
        !PendingShelfOp.isPendingId(item.id)

    LaunchedEffect(item.id, needsFullText) {
        if (needsFullText) {
            loadingFullText = true
            val fetched = onLoadFullText(item)
            if (!fetched.isNullOrEmpty()) fullText = fetched
            loadingFullText = false
        }
    }

    val itemCategories = categories.filter { item.isInCategory(it.id) }
    val currentCategory = itemCategories.firstOrNull() ?: categories.firstOrNull { it.id == item.category }
    val canEditCategories = onMoveCategory != null || (multiCategory && (onAddCategory != null || onRemoveCategory != null))
    val kind = item.clipType
    val isCode = kind == ShelfSync.KIND_CODE
    val isRich = item.isRichTextClip
    val isTextual = kind == ShelfSync.KIND_TEXT || isCode
    val catName = when {
        itemCategories.isNotEmpty() -> itemCategories.joinToString(", ") { it.name }
        currentCategory != null -> currentCategory.name
        item.inAll -> "All"
        !canEditCategories -> kindLabel(kind)
        else -> "Collection"
    }
    val catColor = collectionColor(currentCategory?.color, col.ink2, col.isDark)
    val isPending = PendingShelfOp.isPendingId(item.id)
    val openAction = onOpen.takeIf { kind == ShelfSync.KIND_LINK || item.isFileClip }
    val resolvedBody = fullText.orEmpty()
    val canExpandReader = isTextual && (resolvedBody.length > 180 || resolvedBody.count { it == '\n' } >= 5 || item.has_file)

    val placesCount = item.placesCount.coerceAtLeast(if (item.effectiveCategories.isNotEmpty() || item.inAll) 1 else 1)
    val inCurrentPlace = currentPlace != null && (
        (currentPlace == SharedLibrary.ALL_UID && item.inAll) ||
            (currentPlace != SharedLibrary.ALL_UID && item.isInCategory(currentPlace))
        )
    val placeLabel = when (currentPlace) {
        SharedLibrary.ALL_UID -> "All"
        null -> null
        else -> categories.firstOrNull { it.id == currentPlace }?.name ?: "collection"
    }
    val hasDeleteMenu = onProtect != null || onDeleteFromPlace != null || onDeleteEverywhere != null || onDelete != null

    Box(modifier = Modifier.fillMaxWidth()) {
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .background(col.sheetBg)
            .navigationBarsPadding()
            .verticalScroll(rememberScrollState())
            .animateContentSize(spring(dampingRatio = 0.9f, stiffness = 420f))
            .padding(start = 20.dp, end = 20.dp, top = 4.dp, bottom = 24.dp),
        verticalArrangement = Arrangement.spacedBy(14.dp),
    ) {
        // ---- Clean Header Bar: Collection Mover | Star | Overflow (Delete) ----
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Box(Modifier.weight(1f, fill = false)) {
                Box(
                    modifier = Modifier
                        .heightIn(min = 48.dp)
                        .then(if (canEditCategories && (categories.isNotEmpty() || (multiCategory && showAllInPicker))) Modifier.clickable { catMenuOpen = true } else Modifier),
                    contentAlignment = Alignment.CenterStart,
                ) {
                    Row(
                        modifier = Modifier
                            .heightIn(min = 34.dp)
                            .clip(CircleShape)
                            .background(col.pillBg)
                            .border(0.5.dp, col.cardBorder, CircleShape)
                            .padding(horizontal = 12.dp, vertical = 6.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(7.dp),
                    ) {
                        if (currentCategory != null) {
                            FolderFilledIcon(catColor, Modifier.size(14.dp))
                        } else if (item.inAll) {
                            HistoryGridTabIcon(col.ink2, Modifier.size(14.dp))
                        } else {
                            KindIcon(kind, catColor, Modifier.size(14.dp))
                        }
                        Text(
                            text = catName,
                            fontSize = 13.5.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = col.ink1,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        if (canEditCategories) ChevronIcon(col.ink3, Modifier.size(10.dp).rotate(90f))
                    }
                }
                DropdownMenu(
                    expanded = catMenuOpen,
                    onDismissRequest = { catMenuOpen = false },
                    containerColor = col.menuBg,
                    shape = RoundedCornerShape(14.dp),
                ) {
                    if (multiCategory && showAllInPicker) {
                        val allLast = item.inAll && !canUntickPlaceInPicker(item, SharedLibrary.ALL_UID, sharedCollections = true)
                        DropdownMenuItem(
                            enabled = !allLast,
                            text = {
                                Row(
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                                    modifier = Modifier.alpha(if (allLast) 0.42f else 1f),
                                ) {
                                    HistoryGridTabIcon(col.ink2, Modifier.size(16.dp))
                                    Text("All", fontSize = 15.sp, color = col.ink1)
                                    if (item.inAll) {
                                        Spacer(Modifier.weight(1f))
                                        CheckSmallIcon(col.accent, Modifier.size(14.dp))
                                    }
                                }
                            },
                            onClick = {
                                catMenuOpen = false
                                if (item.inAll) {
                                    if (!allLast) onRemoveCategory?.invoke(SharedLibrary.ALL_UID)
                                } else {
                                    onAddCategory?.invoke(SharedLibrary.ALL_UID)
                                }
                            },
                        )
                    }
                    categories.forEach { cat ->
                        val isMember = item.isInCategory(cat.id)
                        val isLast = multiCategory && isMember && !canUntickPlaceInPicker(item, cat.id, sharedCollections = showAllInPicker)
                        DropdownMenuItem(
                            enabled = !isLast,
                            text = {
                                Row(
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                                    modifier = Modifier.alpha(if (isLast) 0.42f else 1f),
                                ) {
                                    FolderFilledIcon(collectionColor(cat.color, col.ink2, col.isDark), Modifier.size(16.dp))
                                    Text(cat.name, fontSize = 15.sp, color = col.ink1)
                                    if (cat.locked) LockIcon(col.ink3, Modifier.size(13.dp).semantics { contentDescription = "Locked" })
                                    if (isMember) {
                                        Spacer(Modifier.weight(1f))
                                        CheckSmallIcon(col.accent, Modifier.size(14.dp))
                                    }
                                }
                            },
                            onClick = {
                                catMenuOpen = false
                                if (multiCategory && (onAddCategory != null || onRemoveCategory != null)) {
                                    if (isMember) {
                                        if (!isLast) onRemoveCategory?.invoke(cat.id)
                                    } else {
                                        onAddCategory?.invoke(cat.id)
                                    }
                                } else {
                                    onMoveCategory?.invoke(cat.id)
                                }
                            },
                        )
                    }
                }
            }

            Row(verticalAlignment = Alignment.CenterVertically) {
                if (onToggleFavorite != null) DetailIconButton(
                    label = if (item.favorite) "Unstar" else "Star",
                    bg = if (item.favorite) col.amberTint else col.pillBg,
                    onClick = onToggleFavorite,
                ) {
                    StarIcon(
                        tint = if (item.favorite) col.amberSolid else col.ink2,
                        filled = item.favorite,
                        modifier = Modifier.size(16.dp),
                    )
                }
                if (hasDeleteMenu) {
                    Box {
                        DetailIconButton(
                            label = "More options",
                            bg = col.pillBg,
                            onClick = { moreMenuOpen = true },
                        ) {
                            MoreDotsIcon(col.ink2, Modifier.size(16.dp))
                        }
                        DropdownMenu(
                            expanded = moreMenuOpen,
                            onDismissRequest = { moreMenuOpen = false },
                            containerColor = col.menuBg,
                            shape = RoundedCornerShape(14.dp),
                        ) {
                            ClipOverflowMenuItems(
                                favorite = item.favorite,
                                placesCount = placesCount,
                                placeLabel = placeLabel.takeIf { inCurrentPlace },
                                removeLabel = removeLabel,
                                protected = protected,
                                onProtect = onProtect?.let { cb ->
                                    {
                                        moreMenuOpen = false
                                        cb()
                                    }
                                },
                                onDeleteFromPlace = onDeleteFromPlace?.let { cb ->
                                    {
                                        moreMenuOpen = false
                                        cb()
                                    }
                                },
                                onDeleteEverywhere = (onDeleteEverywhere ?: onDelete)?.let { cb ->
                                    {
                                        moreMenuOpen = false
                                        cb()
                                    }
                                },
                            )
                        }
                    }
                }
            }
        }

        // ---- Hero Content Preview ----
        when (kind) {
            CLIP_PROTECTED -> ProtectedHero(item, onShow)

            ShelfSync.KIND_COLOR -> {
                val hex = (item.color ?: item.text ?: "#0A84FF").trim().uppercase()
                val swatch = parseHexColor(hex, col.ink2)
                val ink = if (useDarkTextOnCardColor(swatch, col.sheetBg)) Color(0xFF111113) else Color.White
                val r = (swatch.red * 255).toInt()
                val g = (swatch.green * 255).toInt()
                val b = (swatch.blue * 255).toInt()
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(148.dp)
                        .clip(RoundedCornerShape(18.dp))
                        .background(swatch)
                        .border(0.5.dp, col.cardBorder, RoundedCornerShape(18.dp))
                        .padding(18.dp),
                    contentAlignment = Alignment.BottomStart,
                ) {
                    Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                        Text(
                            text = hex,
                            fontSize = 24.sp,
                            fontWeight = FontWeight.Bold,
                            fontFamily = FontFamily.Monospace,
                            color = ink,
                        )
                        Text(
                            text = "RGB($r, $g, $b)",
                            fontSize = 12.5.sp,
                            fontFamily = FontFamily.Monospace,
                            color = ink.copy(alpha = 0.78f),
                        )
                    }
                }
            }

            ShelfSync.KIND_IMAGE, CLIP_VIDEO -> {
                val shown = rememberShelfThumb(path = thumbPath, mediaUri = mediaUri, data = picture)
                // The whole picture, unless it is a very long or a very wide one.
                val shape = shown?.let { (it.width.toFloat() / it.height).coerceIn(0.85f, 2f) } ?: 1.5f
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .aspectRatio(shape)
                        .clip(RoundedCornerShape(18.dp))
                        .background(col.bgCard)
                        .border(0.5.dp, col.cardBorder, RoundedCornerShape(18.dp))
                        .then(if (openAction != null) Modifier.clickable(onClick = openAction) else Modifier),
                    contentAlignment = Alignment.Center,
                ) {
                    if (shown != null) {
                        Image(shown, contentDescription = null, contentScale = ContentScale.Crop, modifier = Modifier.fillMaxSize())
                        if (kind == CLIP_VIDEO) VideoPlayBadge()
                    } else {
                        KindIcon(kind, col.ink3, Modifier.size(46.dp))
                    }
                }
                val titleText = item.custom_title?.takeIf { it.isNotBlank() } ?: item.name?.takeIf { it.isNotBlank() }
                if (titleText != null) {
                    Text(
                        text = titleText,
                        fontSize = 15.5.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = col.ink1,
                        maxLines = 2,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }

            ShelfSync.KIND_LINK -> {
                val url = item.url ?: item.text.orEmpty()
                val titleText = item.custom_title?.takeIf { it.isNotBlank() } ?: item.title?.takeIf { it.isNotBlank() }
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(18.dp))
                        .background(col.bgCard)
                        .border(0.5.dp, col.cardBorder, RoundedCornerShape(18.dp))
                        .then(if (openAction != null) Modifier.clickable(onClick = openAction) else Modifier),
                ) {
                    val shown = rememberShelfThumb(path = thumbPath, data = picture)
                    if (shown != null) {
                        if (isLinkFavicon(item.image_kind, shown.width, shown.height)) Image(
                            shown,
                            contentDescription = null,
                            contentScale = ContentScale.Fit,
                            modifier = Modifier.padding(start = 16.dp, top = 18.dp).size(44.dp).clip(RoundedCornerShape(10.dp)),
                        ) else Image(
                            shown,
                            contentDescription = null,
                            contentScale = ContentScale.Crop,
                            modifier = Modifier.fillMaxWidth().aspectRatio((shown.width.toFloat() / shown.height).coerceIn(1.3f, 2.1f)),
                        )
                    }
                    Column(
                        modifier = Modifier.padding(16.dp),
                        verticalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        if (titleText != null) {
                            Text(
                                text = titleText,
                                fontSize = 16.5.sp,
                                lineHeight = 22.sp,
                                fontWeight = FontWeight.SemiBold,
                                color = col.ink1,
                                maxLines = 2,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                        Text(
                            text = url,
                            fontSize = 13.5.sp,
                            color = col.ink2,
                            maxLines = 2,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }
            }

            ShelfSync.KIND_FILE -> {
                val family = remember(item.name, item.mime) { classifyFileFamily(item.name, item.mime) }
                val extBadge = remember(item.name, item.mime) { fileExtensionBadge(item.name, item.mime) }
                val fileTitle = item.custom_title?.takeIf { it.isNotBlank() }
                    ?: item.name?.takeIf { it.isNotBlank() }
                    ?: "File"
                val fileMeta = listOfNotNull(
                    extBadge,
                    item.size.takeIf { it > 0L }?.let(::formatBytes),
                    item.mime?.takeIf { it.isNotBlank() && it != "application/octet-stream" },
                ).joinToString(" · ").ifEmpty { "Stored on computer" }

                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(18.dp))
                        .background(
                            if (col.isDark) {
                                Brush.verticalGradient(listOf(Color(0xFF191A1D), Color(0xFF141518)))
                            } else {
                                Brush.verticalGradient(listOf(col.bgCard, col.bgCard))
                            },
                        )
                        .border(0.5.dp, col.cardBorder, RoundedCornerShape(18.dp))
                        .then(if (openAction != null) Modifier.clickable(onClick = openAction) else Modifier)
                        .padding(18.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(16.dp),
                ) {
                    Box(
                        modifier = Modifier
                            .size(56.dp)
                            .clip(RoundedCornerShape(14.dp))
                            .background(if (col.isDark) Color(0x16FFFFFF) else col.bgElevated)
                            .border(0.5.dp, col.cardBorder, RoundedCornerShape(14.dp)),
                        contentAlignment = Alignment.Center,
                    ) {
                        FileCardGlyph(family = family, modifier = Modifier.size(34.dp))
                    }
                    Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                        Text(
                            text = fileTitle,
                            fontSize = 16.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = col.ink1,
                            maxLines = 2,
                            overflow = TextOverflow.Ellipsis,
                        )
                        Text(
                            text = fileMeta,
                            fontSize = 13.sp,
                            color = col.ink2,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }
            }

            ShelfSync.KIND_CODE -> {
                val lang = remember(resolvedBody) { detectCodeLanguage(resolvedBody) }
                val highlighted = remember(resolvedBody, col.isDark, readerExpanded) {
                    highlightCode(
                        resolvedBody,
                        isDark = col.isDark,
                        maxLines = if (readerExpanded) 250 else 14,
                        maxLineChars = 240,
                    )
                }
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(18.dp))
                        .background(
                            if (col.isDark) {
                                Brush.verticalGradient(listOf(Color(0xFF14161A), Color(0xFF111317)))
                            } else {
                                Brush.verticalGradient(listOf(col.bgCard, col.bgCard))
                            },
                        )
                        .border(0.5.dp, if (col.isDark) Color(0x12FFFFFF) else col.cardBorder, RoundedCornerShape(18.dp)),
                ) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(start = 14.dp, end = 10.dp, top = 10.dp, bottom = 6.dp),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Row(
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                        ) {
                            CodeTypeIcon(
                                tint = col.ink2,
                                modifier = Modifier.size(13.dp),
                            )
                            Text(
                                text = item.custom_title?.takeIf { it.isNotBlank() } ?: lang,
                                fontSize = 12.5.sp,
                                fontWeight = FontWeight.SemiBold,
                                color = if (col.isDark) Color(0xFFB9BEC8) else col.ink2,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                        if (canExpandReader) {
                            ReaderTogglePill(
                                expanded = readerExpanded,
                                onClick = { readerExpanded = !readerExpanded },
                            )
                        }
                    }
                    Box(
                        modifier = Modifier
                            .fillMaxWidth()
                            .heightIn(min = 88.dp, max = if (readerExpanded) 460.dp else 220.dp)
                            .verticalScroll(rememberScrollState())
                            .horizontalScroll(rememberScrollState())
                            .padding(start = 14.dp, end = 14.dp, top = 4.dp, bottom = 14.dp),
                    ) {
                        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                            SelectionContainer {
                                Text(
                                    text = if (highlighted.isNotEmpty()) highlighted else androidx.compose.ui.text.AnnotatedString("(empty)"),
                                    fontSize = 13.sp,
                                    lineHeight = 19.sp,
                                    fontFamily = FontFamily.Monospace,
                                    softWrap = false,
                                )
                            }
                            if (loadingFullText) {
                                Row(
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                                ) {
                                    CircularProgressIndicator(modifier = Modifier.size(14.dp), strokeWidth = 2.dp, color = col.accent)
                                    Text("Loading full snippet…", fontSize = 12.sp, color = col.ink2)
                                }
                            }
                        }
                    }
                }
            }

            else -> {
                val richStyled = remember(item.rich_html, isRich, col.isDark, readerExpanded) {
                    if (isRich) {
                        parseRichHtmlToAnnotatedString(
                            item.rich_html,
                            isDark = col.isDark,
                            baseTextColor = col.ink1,
                            maxBlocks = if (readerExpanded) 120 else 16,
                        )
                    } else null
                }
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(18.dp))
                        .background(col.bgCard)
                        .border(0.5.dp, col.cardBorder, RoundedCornerShape(18.dp)),
                ) {
                    if (isRich || canExpandReader || !item.custom_title.isNullOrBlank()) {
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(start = 15.dp, end = 10.dp, top = 10.dp, bottom = 2.dp),
                            horizontalArrangement = Arrangement.SpaceBetween,
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Row(
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(6.dp),
                            ) {
                                if (isRich) {
                                    Text(
                                        text = "Aa",
                                        fontSize = 12.sp,
                                        fontWeight = FontWeight.SemiBold,
                                        fontFamily = FontFamily.Serif,
                                        color = col.ink2,
                                    )
                                }
                                val headerLabel = item.custom_title?.takeIf { it.isNotBlank() }
                                    ?: if (isRich) "Rich Text" else "Text"
                                Text(
                                    text = headerLabel,
                                    fontSize = 12.5.sp,
                                    fontWeight = FontWeight.Medium,
                                    color = col.ink2,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                            }
                            if (canExpandReader) {
                                ReaderTogglePill(
                                    expanded = readerExpanded,
                                    onClick = { readerExpanded = !readerExpanded },
                                )
                            }
                        }
                    }
                    Box(
                        modifier = Modifier
                            .fillMaxWidth()
                            .heightIn(min = 92.dp, max = if (readerExpanded) 460.dp else 220.dp)
                            .verticalScroll(rememberScrollState())
                            .padding(horizontal = 15.dp, vertical = 12.dp),
                    ) {
                        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                            SelectionContainer {
                                if (richStyled != null && !readerExpanded) {
                                    Text(
                                        text = richStyled,
                                        lineHeight = 22.sp,
                                    )
                                } else {
                                    Text(
                                        text = resolvedBody.takeIf { it.isNotEmpty() } ?: "(empty)",
                                        fontSize = 15.sp,
                                        lineHeight = 22.sp,
                                        color = col.ink1,
                                    )
                                }
                            }
                            if (loadingFullText) {
                                Row(
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                                ) {
                                    CircularProgressIndicator(modifier = Modifier.size(14.dp), strokeWidth = 2.dp, color = col.accent)
                                    Text("Loading full text…", fontSize = 12.sp, color = col.ink2)
                                }
                            }
                        }
                    }
                }
            }
        }

        // ---- Quiet 1-line Metadata Strip ----
        val createdMs = item.created.takeIf { it > 0L } ?: item.updated
        val metaLine = listOfNotNull(
            item.source?.takeIf { it.isNotBlank() },
            createdMs.takeIf { it > 0L }?.let(::formatClipDate),
            item.size.takeIf { it > 0L && kind != ShelfSync.KIND_FILE && item.secret == null }?.let(::formatBytes),
            if (savedHere) "On this phone" else "In Google Drive".takeIf { inCloud },
        ).joinToString(" · ")
        if (metaLine.isNotEmpty() || isPending) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                if (metaLine.isNotEmpty()) {
                    Text(
                        text = metaLine,
                        fontSize = 12.5.sp,
                        color = col.ink2,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f),
                    )
                }
                if (isPending) {
                    Text(
                        text = "Waiting",
                        fontSize = 11.5.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = col.amber,
                        modifier = Modifier
                            .clip(CircleShape)
                            .background(col.amberTint)
                            .padding(horizontal = 8.dp, vertical = 3.dp),
                    )
                }
            }
        }

        // ---- Context-Smart Thumb-Zone Action Hierarchy ----
        val primaryBg = col.accent
        val primaryFg = col.onAccent

        if (kind == CLIP_PROTECTED) {
            if (onShow != null) SheetFullButton("Show", onClick = onShow, bg = primaryBg, fg = primaryFg)
            // What is in one of an unknown kind is only known after it was shown.
            val opens = item.secret == "protected_file" || item.secret == "protected_link"
            val copies = item.secret in COPIED_SECRETS
            if (opens || copies) Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                if (opens && onOpen != null) SecondaryActionButton("Open", Modifier.weight(1f), onOpen) { ExternalLinkIcon(col.ink1, Modifier.size(15.dp)) }
                if (copies && onCopy != null) SecondaryActionButton("Copy", Modifier.weight(1f), { onCopy(null) }) { CopyIcon(col.ink1, Modifier.size(15.dp)) }
                if (onShare != null) SecondaryActionButton("Share", Modifier.weight(1f), { onShare(null) }) { ShareIcon(col.ink1, Modifier.size(15.dp)) }
            }
        } else if (kind == ShelfSync.KIND_LINK && openAction != null && primaryLabel == null) {
            // Links: Open is #1 action; Copy URL + Share sit neatly side by side.
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .height(50.dp)
                    .clip(RoundedCornerShape(14.dp))
                    .background(primaryBg)
                    .springClickable(pressedScale = 0.98f, onClick = openAction),
                horizontalArrangement = Arrangement.Center,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                ExternalLinkIcon(primaryFg, Modifier.size(16.dp))
                Spacer(Modifier.width(8.dp))
                Text("Open Link", fontSize = 16.sp, fontWeight = FontWeight.SemiBold, color = primaryFg)
            }
            if (onCopy != null || onShare != null) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    if (onCopy != null) SecondaryActionButton(
                        label = "Copy URL",
                        modifier = Modifier.weight(1f),
                        onClick = { onCopy(fullText) },
                    ) { CopyIcon(col.ink1, Modifier.size(15.dp)) }
                    if (onShare != null) SecondaryActionButton(
                        label = "Share",
                        modifier = Modifier.weight(1f),
                        onClick = { onShare(fullText) },
                    ) { ShareIcon(col.ink1, Modifier.size(15.dp)) }
                }
            }
        } else if (item.isFileClip && openAction != null && primaryLabel == null) {
            // Files: opening one also keeps it on the phone, so Save is only offered until then.
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .height(50.dp)
                    .clip(RoundedCornerShape(14.dp))
                    .background(primaryBg)
                    .springClickable(pressedScale = 0.98f, onClick = openAction),
                horizontalArrangement = Arrangement.Center,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                ExternalLinkIcon(primaryFg, Modifier.size(16.dp))
                Spacer(Modifier.width(8.dp))
                Text("Open", fontSize = 16.sp, fontWeight = FontWeight.SemiBold, color = primaryFg)
            }
            val canSave = onCopy != null && !savedHere
            if (canSave || onShare != null) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    if (canSave) SecondaryActionButton(
                        label = "Save to Phone",
                        modifier = Modifier.weight(1f),
                        onClick = { onCopy?.invoke(fullText) },
                    ) { ReceiveTrayIcon(col.ink1, Modifier.size(15.dp)) }
                    if (onShare != null) SecondaryActionButton(
                        label = "Share",
                        modifier = Modifier.weight(1f),
                        onClick = { onShare(fullText) },
                    ) { ShareIcon(col.ink1, Modifier.size(15.dp)) }
                }
            }
        } else {
            // Text / Code / Rich Text / Color / Media
            val computedPrimaryLabel = primaryLabel ?: when {
                item.isFileClip -> "Save to Phone"
                isCode -> "Copy Code"
                kind == ShelfSync.KIND_COLOR -> "Copy Hex"
                else -> "Copy"
            }
            if (onCopy != null) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(50.dp)
                        .clip(RoundedCornerShape(14.dp))
                        .background(primaryBg)
                        .springClickable(pressedScale = 0.98f) { onCopy(fullText) },
                    horizontalArrangement = Arrangement.Center,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    if (primaryLabel == null && !item.isFileClip) {
                        CopyIcon(primaryFg, Modifier.size(16.dp))
                        Spacer(Modifier.width(8.dp))
                    }
                    Text(
                        text = computedPrimaryLabel,
                        fontSize = 16.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = primaryFg,
                    )
                }
            }

            val showReadSecondary = canExpandReader
            if (openAction != null || showReadSecondary || onShare != null) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    if (openAction != null) {
                        SecondaryActionButton(
                            label = "Open",
                            modifier = Modifier.weight(1f),
                            onClick = openAction,
                        ) { ExternalLinkIcon(col.ink1, Modifier.size(15.dp)) }
                    } else if (showReadSecondary) {
                        SecondaryActionButton(
                            label = if (readerExpanded) "Compact" else "Read",
                            modifier = Modifier.weight(1f),
                            onClick = { readerExpanded = !readerExpanded },
                        ) { ExpandReadIcon(col.ink1, expanded = readerExpanded, modifier = Modifier.size(15.dp)) }
                    }
                    if (onShare != null) {
                        SecondaryActionButton(
                            label = "Share",
                            modifier = Modifier.weight(1f),
                            onClick = { onShare(fullText) },
                        ) { ShareIcon(col.ink1, Modifier.size(15.dp)) }
                    }
                }
            }
        }
    }
    if (previewMoreMenu && hasDeleteMenu) {
        Column(
            modifier = Modifier
                .align(Alignment.TopEnd)
                .padding(top = 56.dp, end = 20.dp)
                .width(232.dp)
                .shadow(12.dp, RoundedCornerShape(14.dp))
                .clip(RoundedCornerShape(14.dp))
                .background(if (col.isDark) Color(0xFF23252A) else Color.White)
                .border(0.5.dp, col.cardBorder, RoundedCornerShape(14.dp))
                .padding(vertical = 4.dp),
        ) {
            ClipOverflowMenuItems(
                favorite = item.favorite,
                placesCount = placesCount,
                placeLabel = placeLabel.takeIf { inCurrentPlace },
                removeLabel = removeLabel,
                protected = protected,
                onProtect = onProtect,
                onDeleteFromPlace = onDeleteFromPlace,
                onDeleteEverywhere = onDeleteEverywhere ?: onDelete,
            )
        }
    }
    }
}

/** Protected items with a text in them. */
private val COPIED_SECRETS = setOf(
    "api_key", "password", "auth_token", "private_key", "credit_card", "connection_string", "sign_in_link", "license_key", "protected_note",
)

@Composable
private fun ClipOverflowMenuItems(
    favorite: Boolean,
    placesCount: Int,
    placeLabel: String?,
    removeLabel: String,
    protected: Boolean,
    onProtect: (() -> Unit)?,
    onDeleteFromPlace: (() -> Unit)?,
    onDeleteEverywhere: (() -> Unit)?,
) {
    val col = CwTheme.colors
    if (onProtect != null) DropdownMenuItem(
        text = {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                if (protected) LockOpenIcon(col.ink2, Modifier.size(16.dp)) else LockIcon(col.ink2, Modifier.size(16.dp))
                Text(if (protected) "Unprotect" else "Protect", fontSize = 15.sp, color = col.ink1)
            }
        },
        onClick = onProtect,
    )
    if (onDeleteFromPlace != null && placeLabel != null) {
        if (placesCount > 1) {
            DropdownMenuItem(
                text = {
                    Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                        Text(
                            text = "Remove from $placeLabel",
                            fontSize = 15.sp,
                            color = if (favorite) col.ink2 else col.ink1,
                        )
                        if (favorite) Text("Unstar to delete", fontSize = 12.sp, color = col.ink3)
                    }
                },
                onClick = onDeleteFromPlace,
            )
            if (onDeleteEverywhere != null) {
                DropdownMenuItem(
                    text = {
                        Row(
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(10.dp),
                        ) {
                            TrashIcon(if (favorite) col.red.copy(alpha = 0.5f) else col.red, Modifier.size(15.dp))
                            Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                                Text(
                                    text = "Delete everywhere",
                                    fontSize = 15.sp,
                                    color = if (favorite) col.red.copy(alpha = 0.5f) else col.red,
                                )
                                if (favorite) Text("Unstar to delete", fontSize = 12.sp, color = col.ink3)
                            }
                        }
                    },
                    onClick = onDeleteEverywhere,
                )
            }
        } else {
            DropdownMenuItem(
                text = {
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(10.dp),
                    ) {
                        TrashIcon(if (favorite) col.red.copy(alpha = 0.5f) else col.red, Modifier.size(15.dp))
                        Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                            Text(
                                text = "Delete",
                                fontSize = 15.sp,
                                color = if (favorite) col.red.copy(alpha = 0.5f) else col.red,
                            )
                            if (favorite) Text("Unstar to delete", fontSize = 12.sp, color = col.ink3)
                        }
                    }
                },
                onClick = onDeleteFromPlace,
            )
        }
    } else if (onDeleteEverywhere != null) {
        DropdownMenuItem(
            text = {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    TrashIcon(if (favorite) col.red.copy(alpha = 0.5f) else col.red, Modifier.size(15.dp))
                    Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                        Text(
                            text = if (placesCount > 1) "Delete everywhere" else removeLabel,
                            fontSize = 15.sp,
                            color = if (favorite) col.red.copy(alpha = 0.5f) else col.red,
                        )
                        if (favorite) Text("Unstar to delete", fontSize = 12.sp, color = col.ink3)
                    }
                }
            },
            onClick = onDeleteEverywhere,
        )
    }
}

@Composable
private fun SecondaryActionButton(
    label: String,
    modifier: Modifier = Modifier,
    onClick: () -> Unit,
    icon: @Composable () -> Unit,
) {
    val col = CwTheme.colors
    Row(
        modifier = modifier
            .heightIn(min = 48.dp)
            .clip(RoundedCornerShape(13.dp))
            .background(col.pillBg)
            .border(0.5.dp, col.cardBorder, RoundedCornerShape(13.dp))
            .springClickable(onClick = onClick)
            .padding(horizontal = 12.dp, vertical = 10.dp),
        horizontalArrangement = Arrangement.Center,
        verticalAlignment = Alignment.CenterVertically,
    ) {
        icon()
        Spacer(Modifier.width(7.dp))
        Text(label, fontSize = 14.5.sp, fontWeight = FontWeight.Medium, color = col.ink1)
    }
}

@Composable
private fun ReaderTogglePill(
    expanded: Boolean,
    onClick: () -> Unit,
) {
    val col = CwTheme.colors
    Row(
        modifier = Modifier
            .clip(CircleShape)
            .background(if (col.isDark) Color(0x18FFFFFF) else col.pillBg)
            .clickable(onClick = onClick)
            .padding(horizontal = 9.dp, vertical = 4.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(4.dp),
    ) {
        ExpandReadIcon(col.ink2, expanded = expanded, modifier = Modifier.size(12.dp))
        Text(
            text = if (expanded) "Less" else "Read",
            fontSize = 11.5.sp,
            fontWeight = FontWeight.Medium,
            color = col.ink2,
        )
    }
}

@Composable
private fun MoreDotsIcon(tint: Color, modifier: Modifier = Modifier.size(16.dp)) {
    Canvas(modifier) {
        val r = size.minDimension * 0.085f
        val cy = size.height / 2f
        drawCircle(tint, r, Offset(size.width * 0.24f, cy))
        drawCircle(tint, r, Offset(size.width * 0.50f, cy))
        drawCircle(tint, r, Offset(size.width * 0.76f, cy))
    }
}

@Composable
private fun ExpandReadIcon(tint: Color, expanded: Boolean, modifier: Modifier = Modifier.size(15.dp)) {
    Canvas(modifier) {
        val s = size.minDimension / 24f
        val sw = 2.0f * s
        val p = Path().apply {
            if (!expanded) {
                moveTo(14f * s, 4f * s); lineTo(20f * s, 4f * s); lineTo(20f * s, 10f * s)
                moveTo(20f * s, 4f * s); lineTo(13.5f * s, 10.5f * s)
                moveTo(10f * s, 20f * s); lineTo(4f * s, 20f * s); lineTo(4f * s, 14f * s)
                moveTo(4f * s, 20f * s); lineTo(10.5f * s, 13.5f * s)
            } else {
                moveTo(20f * s, 10f * s); lineTo(14f * s, 10f * s); lineTo(14f * s, 4f * s)
                moveTo(14f * s, 10f * s); lineTo(20f * s, 4f * s)
                moveTo(4f * s, 14f * s); lineTo(10f * s, 14f * s); lineTo(10f * s, 20f * s)
                moveTo(10f * s, 14f * s); lineTo(4f * s, 20f * s)
            }
        }
        drawPath(p, tint, style = Stroke(sw, cap = StrokeCap.Round, join = StrokeJoin.Round))
    }
}

@Composable
private fun DetailIconButton(
    label: String,
    bg: Color,
    onClick: () -> Unit,
    icon: @Composable () -> Unit,
) {
    Box(
        modifier = Modifier
            .size(48.dp)
            .semantics(mergeDescendants = true) {
                contentDescription = label
                role = Role.Button
            }
            .springClickable(onClick = onClick),
        contentAlignment = Alignment.CenterEnd,
    ) {
        Box(
            modifier = Modifier
                .size(36.dp)
                .clip(CircleShape)
                .background(bg),
            contentAlignment = Alignment.Center,
        ) {
            icon()
        }
    }
}

/**
 * Modal bottom sheet for creating or editing a shared collection. With [switches] it also shows
 * "Sync with your devices" and "Back up to Google Drive", which exist once this phone is one of the devices.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun CategoryEditorSheet(
    editing: ShelfCategory?,
    onDismiss: () -> Unit,
    onSave: (name: String, colorHex: String?, switches: CollectionSwitches) -> Unit,
    onDelete: (() -> Unit)? = null,
    switches: Boolean = false,
    onClear: ((everywhere: Boolean) -> Unit)? = null,
    lock: @Composable () -> Unit = {},
) {
    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true),
        containerColor = CwTheme.colors.sheetBg,
        shape = RoundedCornerShape(topStart = 28.dp, topEnd = 28.dp),
        dragHandle = { SheetDragHandle() },
    ) {
        CategoryEditorBody(editing, switches, onSave, onDelete, onClear, lock = lock)
    }
}

@Composable
internal fun CategoryEditorBody(
    editing: ShelfCategory?,
    switches: Boolean,
    onSave: (name: String, colorHex: String?, switches: CollectionSwitches) -> Unit,
    onDelete: (() -> Unit)?,
    /** Deletes what is in the collection, or only takes it out of there. */
    onClear: ((everywhere: Boolean) -> Unit)? = null,
    askToClear: Boolean = false,
    /** The rows for the lock of the collection. */
    lock: @Composable () -> Unit = {},
) {
    val col = CwTheme.colors
    var name by remember(editing?.id) { mutableStateOf(editing?.name.orEmpty()) }
    var selectedHex by remember(editing?.id) { mutableStateOf(editing?.color?.trim()?.uppercase()?.takeIf { it.isNotEmpty() }) }
    var shared by remember(editing?.id) { mutableStateOf(editing?.shared ?: true) }
    var cloud by remember(editing?.id) { mutableStateOf(editing?.cloud ?: true) }
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .verticalScroll(rememberScrollState())
            .navigationBarsPadding()
            .padding(horizontal = 20.dp, vertical = 12.dp),
        verticalArrangement = Arrangement.spacedBy(16.dp),
    ) {
        Text(
            text = if (editing == null) "New Collection" else "Edit Collection",
            fontSize = 20.sp,
            fontWeight = FontWeight.Bold,
            color = col.ink1,
        )
        OutlinedTextField(
            value = name,
            onValueChange = { name = it },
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

        // Exact 6x2 Liquid Glass palette matching desktop Shelf + Default (no color).
        Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text("Color", fontSize = 13.5.sp, fontWeight = FontWeight.Medium, color = col.ink2)
                val isDefault = selectedHex == null
                Box(
                    modifier = Modifier
                        .clip(CircleShape)
                        .background(if (isDefault) col.accentTint else col.pillBg)
                        .border(
                            width = if (isDefault) 1.dp else 0.5.dp,
                            color = if (isDefault) col.accent else col.cardBorder,
                            shape = CircleShape,
                        )
                        .clickable { selectedHex = null }
                        .padding(horizontal = 11.dp, vertical = 4.dp),
                ) {
                    Text(
                        text = "Default",
                        fontSize = 12.sp,
                        fontWeight = FontWeight.Medium,
                        color = if (isDefault) col.accent else col.ink2,
                    )
                }
            }
            listOf(CollectionPaletteMuted, CollectionPaletteTonal).forEach { row ->
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    row.forEach { (hex, swatch) ->
                        val active = hex.equals(selectedHex, ignoreCase = true)
                        Box(
                            modifier = Modifier
                                .size(48.dp)
                                .semantics(mergeDescendants = true) {
                                    contentDescription = "Color $hex"
                                    role = Role.Button
                                }
                                .clickable { selectedHex = hex },
                            contentAlignment = Alignment.Center,
                        ) {
                            Box(
                                modifier = Modifier
                                    .size(38.dp)
                                    .clip(CircleShape)
                                    .background(collectionDisplayColor(swatch, col.isDark))
                                    .border(
                                        width = if (active) 2.5.dp else 0.5.dp,
                                        color = if (active) col.ink1 else col.cardBorder,
                                        shape = CircleShape,
                                    ),
                                contentAlignment = Alignment.Center,
                            ) {
                                if (active) CheckSmallIcon(Color.White, Modifier.size(14.dp))
                            }
                        }
                    }
                }
            }
        }

        if (switches) CollectionSwitchRows(shared, cloud, onShared = { shared = it }, onCloud = { cloud = it }, locked = editing?.locked == true)
        lock()

        SheetFullButton(
            text = if (editing == null) "Create Collection" else "Save Changes",
            enabled = name.trim().isNotEmpty(),
            onClick = { onSave(name.trim(), selectedHex, CollectionSwitches(shared, cloud)) },
        )
        if (editing != null && onClear != null) {
            var asking by remember(editing.id) { mutableStateOf(askToClear) }
            if (!asking) {
                SheetFullButton("Clear Collection", onClick = { asking = true }, bg = col.fillSecondary, fg = col.ink1)
            } else Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                Text(
                    if (editing.locked) "Delete everything in it? Starred items stay."
                    else "Delete everything in it? \"Only here\" keeps what is also somewhere else. Starred and protected items stay.",
                    fontSize = 14.5.sp, lineHeight = 20.sp, color = col.ink2,
                )
                Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                    val (first, second) = if (editing.locked) "Cancel" to "Delete" else "Only here" to "Everywhere"
                    SheetFullButton(
                        first, { if (editing.locked) asking = false else onClear(false) },
                        Modifier.weight(1f), bg = col.fillSecondary, fg = col.ink1,
                    )
                    SheetFullButton(second, { onClear(true) }, Modifier.weight(1f), bg = col.redTint, fg = col.red)
                }
            }
        }
        if (editing != null && onDelete != null) {
            SheetFullButton(
                text = "Delete Collection",
                bg = col.redTint,
                fg = col.red,
                onClick = onDelete,
            )
        }
        Spacer(Modifier.height(10.dp))
    }
}


/** Bottom sheet for the built-in All collection's two switches (docs/ACCOUNT_AND_ALL.md §1). */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun AllSwitchesSheet(
    switches: CollectionSwitches,
    onDismiss: () -> Unit,
    onSave: (CollectionSwitches) -> Unit,
) {
    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true),
        containerColor = CwTheme.colors.sheetBg,
        shape = RoundedCornerShape(topStart = 28.dp, topEnd = 28.dp),
        dragHandle = { SheetDragHandle() },
    ) {
        AllSwitchesBody(switches, onSave)
    }
}

@Composable
internal fun AllSwitchesBody(
    switches: CollectionSwitches,
    onSave: (CollectionSwitches) -> Unit,
) {
    val col = CwTheme.colors
    var shared by remember(switches) { mutableStateOf(switches.shared) }
    var cloud by remember(switches) { mutableStateOf(switches.cloud) }
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .verticalScroll(rememberScrollState())
            .navigationBarsPadding()
            .padding(horizontal = 20.dp, vertical = 12.dp),
        verticalArrangement = Arrangement.spacedBy(16.dp),
    ) {
        Text(
            text = "All",
            fontSize = 20.sp,
            fontWeight = FontWeight.Bold,
            color = col.ink1,
        )
        CollectionSwitchRows(shared, cloud, onShared = { shared = it }, onCloud = { cloud = it })
        if (shared && cloud) {
            SectionFootnote("Backed up to Google Drive in batches (at most once every 5 minutes).")
        }
        SheetFullButton(
            text = "Save Changes",
            onClick = { onSave(CollectionSwitches(shared, cloud)) },
        )
        Spacer(Modifier.height(10.dp))
    }
}

/** Asks once when turning "Back up to Google Drive" off for a collection or All (docs/ACCOUNT_AND_ALL.md §4). */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun BackupOffChoiceSheet(
    targetName: String,
    onKeepInDrive: () -> Unit,
    onRemoveFromDrive: () -> Unit,
    onDismiss: () -> Unit,
) {
    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true),
        containerColor = CwTheme.colors.sheetBg,
        shape = RoundedCornerShape(topStart = 28.dp, topEnd = 28.dp),
        dragHandle = { SheetDragHandle() },
    ) {
        BackupOffChoiceBody(targetName, onKeepInDrive, onRemoveFromDrive, onDismiss)
    }
}

@Composable
internal fun BackupOffChoiceBody(
    targetName: String,
    onKeepInDrive: () -> Unit,
    onRemoveFromDrive: () -> Unit,
    onCancel: () -> Unit,
) {
    val col = CwTheme.colors
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .navigationBarsPadding()
            .padding(horizontal = 20.dp, vertical = 12.dp),
        verticalArrangement = Arrangement.spacedBy(14.dp),
    ) {
        Text(
            text = "Turn off Google Drive backup for $targetName?",
            fontSize = 20.sp,
            fontWeight = FontWeight.Bold,
            color = col.ink1,
        )
        Text(
            text = "Nothing is deleted on any of your devices.",
            fontSize = 14.5.sp,
            lineHeight = 20.sp,
            color = col.ink2,
        )
        SheetFullButton(
            text = "Keep what's in Drive",
            onClick = onKeepInDrive,
        )
        SectionFootnote("What's already in Google Drive stays there. New changes stop backing up.")
        SheetFullButton(
            text = "Remove it from Drive",
            bg = col.redTint,
            fg = col.red,
            onClick = onRemoveFromDrive,
        )
        SectionFootnote("Removes $targetName and items only in it from Google Drive. Nothing is deleted on your devices.")
        SheetFullButton(
            text = "Cancel",
            bg = col.fillSecondary,
            fg = col.ink1,
            onClick = onCancel,
        )
        Spacer(Modifier.height(8.dp))
    }
}

/** Backup only means something while the collection syncs, so it is greyed out otherwise and keeps its value. */
@Composable
internal fun CollectionSwitchRows(
    shared: Boolean, cloud: Boolean, onShared: (Boolean) -> Unit, onCloud: (Boolean) -> Unit, locked: Boolean = false,
) {
    InsetCard(containerColor = CwTheme.colors.pillBg) {
        SwitchRow("Sync with your devices", shared, enabled = !locked, onShared)
        Hairline()
        SwitchRow("Back up to Google Drive", cloud, enabled = shared, onCloud)
    }
}

@Composable
private fun SwitchRow(title: String, checked: Boolean, enabled: Boolean, onChange: (Boolean) -> Unit) {
    val col = CwTheme.colors
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = 52.dp)
            .semantics(mergeDescendants = true) {
                role = Role.Switch
                toggleableState = ToggleableState(checked)
                if (!enabled) disabled()
            }
            .clickable(enabled = enabled) { onChange(!checked) }
            .padding(horizontal = 16.dp, vertical = 10.dp)
            .alpha(if (enabled) 1f else 0.42f),
        horizontalArrangement = Arrangement.spacedBy(12.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(title, fontSize = 16.sp, color = col.ink1, modifier = Modifier.weight(1f))
        AppleSwitch(checked = checked, onCheckedChange = { if (enabled) onChange(it) })
    }
}

/** Quick picker when pasting clipboard text from Home / All Clips. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun CategoryPickerSheet(
    title: String,
    previewText: String,
    categories: List<ShelfCategory>,
    recentOrder: Map<String, Long>,
    onDismiss: () -> Unit,
    onPick: (ShelfCategory) -> Unit,
    onCreateNew: () -> Unit,
) {
    val col = CwTheme.colors
    val sorted = remember(categories, recentOrder) {
        categories.sortedWith(
            compareByDescending<ShelfCategory> { recentOrder[it.id] ?: 0L }
                .thenBy { it.order }
                .thenBy { it.name.lowercase() },
        )
    }

    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true),
        containerColor = col.sheetBg,
        shape = RoundedCornerShape(topStart = 28.dp, topEnd = 28.dp),
        dragHandle = { SheetDragHandle() },
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .navigationBarsPadding()
                .padding(horizontal = 20.dp, vertical = 10.dp),
            verticalArrangement = Arrangement.spacedBy(14.dp),
        ) {
            Text(title, fontSize = 20.sp, fontWeight = FontWeight.Bold, color = col.ink1)
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(12.dp))
                    .background(col.bgCard)
                    .padding(12.dp),
            ) {
                Text(
                    text = previewText.trim(),
                    fontSize = 13.5.sp,
                    color = col.ink2,
                    maxLines = 3,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            InsetCard {
                if (sorted.isEmpty()) {
                    Text(
                        text = "Create a collection first to save clips.",
                        fontSize = 14.5.sp,
                        color = col.ink2,
                        modifier = Modifier.padding(16.dp),
                    )
                } else {
                    sorted.forEachIndexed { idx, cat ->
                        if (idx > 0) Hairline(indent = 50.dp)
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .heightIn(min = 52.dp)
                                .clickable { onPick(cat) }
                                .padding(horizontal = 16.dp, vertical = 12.dp),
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
                            if (cat.locked) LockIcon(col.ink3, Modifier.size(14.dp).semantics { contentDescription = "Locked" })
                            ChevronIcon(col.ink3, Modifier.size(12.dp))
                        }
                    }
                }
                Hairline(indent = 50.dp)
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 52.dp)
                        .clickable(onClick = onCreateNew)
                        .padding(horizontal = 16.dp, vertical = 12.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(14.dp),
                ) {
                    PlusIcon(col.accent, Modifier.size(15.dp))
                    Text("New Collection", fontSize = 16.sp, fontWeight = FontWeight.Medium, color = col.accent)
                }
            }
            Spacer(Modifier.height(12.dp))
        }
    }
}

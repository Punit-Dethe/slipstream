package dev.cloudwind.app

import dev.cloudwind.core.ShelfCategory
import dev.cloudwind.core.ShelfItem
import dev.cloudwind.core.ShelfSync
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class ShelfClipTypeTest {
    @Test
    fun classifiesSyncedVideosByMimeOrDesktopExtension() {
        val file = ShelfItem(id = "i1", category = "c1", kind = ShelfSync.KIND_FILE)
        assertEquals(CLIP_VIDEO, file.copy(mime = " Video/MP4 ", name = "unnamed").clipType)
        assertEquals(CLIP_VIDEO, file.copy(mime = "application/octet-stream", name = "clip.M4V").clipType)
        assertEquals(CLIP_VIDEO, file.copy(kind = ShelfSync.KIND_IMAGE, mime = "video/mp4").clipType)
        assertEquals(ShelfSync.KIND_IMAGE, file.copy(mime = "image/jpeg", name = "image.mov").clipType)
        assertEquals(ShelfSync.KIND_FILE, file.copy(name = "notes.pdf").clipType)
        assertEquals(ShelfSync.KIND_LINK, file.copy(kind = ShelfSync.KIND_LINK, name = "clip.mp4").clipType)
    }

    @Test
    fun classifiesSyncedCodeAndRichText() {
        val codeText = ShelfItem(
            id = "c1",
            category = "cat",
            kind = ShelfSync.KIND_TEXT,
            text = "fun greet(name: String) {\n    println(\"Hello, \$name\")\n}",
        )
        assertEquals(ShelfSync.KIND_CODE, codeText.clipType)
        assertTrue(codeText.isCodeClip)
        assertFalse(codeText.isRichTextClip)

        val richText = ShelfItem(
            id = "r1",
            category = "cat",
            kind = ShelfSync.KIND_TEXT,
            text = "Meeting notes",
            has_rich = true,
            rich_html = "<b>Meeting</b> notes with <a href=\"https://example.com\">link</a>",
        )
        assertEquals(ShelfSync.KIND_TEXT, richText.clipType)
        assertFalse(richText.isCodeClip)
        assertTrue(richText.isRichTextClip)

        val plainText = ShelfItem(
            id = "t1",
            category = "cat",
            kind = ShelfSync.KIND_TEXT,
            text = "Remember to pick up groceries on the way home.",
        )
        assertEquals(ShelfSync.KIND_TEXT, plainText.clipType)
        assertFalse(plainText.isCodeClip)
        assertFalse(plainText.isRichTextClip)
    }

    @Test
    fun grainCategoryIsExcludedFromAllClips() {
        val explicit = ShelfCategory(id = "g1", name = "Dictations", exclude_from_all = true)
        val byName = ShelfCategory(id = "g2", name = "Grain", exclude_from_all = false)
        val byLowerName = ShelfCategory(id = "g3", name = "  grain ", exclude_from_all = false)
        val regular = ShelfCategory(id = "c1", name = "Work", exclude_from_all = false)

        assertTrue(explicit.isExcludedFromAll)
        assertTrue(byName.isExcludedFromAll)
        assertTrue(byLowerName.isExcludedFromAll)
        assertFalse(regular.isExcludedFromAll)
    }

    @Test
    fun cardColorContrastMatchesDesktopRule() {
        val darkBg = androidx.compose.ui.graphics.Color(0xFF161618)
        val lightBg = androidx.compose.ui.graphics.Color.White
        assertTrue(dev.cloudwind.app.ui.useDarkTextOnCardColor(androidx.compose.ui.graphics.Color(0xFFE06D53), darkBg))
        assertTrue(dev.cloudwind.app.ui.useDarkTextOnCardColor(androidx.compose.ui.graphics.Color(0xFF9DDB46), darkBg))
        assertFalse(dev.cloudwind.app.ui.useDarkTextOnCardColor(androidx.compose.ui.graphics.Color(0xFF1B3A6B), darkBg))
        assertFalse(dev.cloudwind.app.ui.useDarkTextOnCardColor(androidx.compose.ui.graphics.Color(0x80E06D53), darkBg))
        assertTrue(dev.cloudwind.app.ui.useDarkTextOnCardColor(androidx.compose.ui.graphics.Color(0x80E06D53), lightBg))
        assertEquals("rgb(224, 109, 83)", dev.cloudwind.app.ui.formatRgbLabel(androidx.compose.ui.graphics.Color(0xFFE06D53)))
    }

    @Test
    fun splashPlateFrameExpandsAndFadesSmoothly() {
        val start = dev.cloudwind.app.ui.splashPlateFrame(0f)
        val mid = dev.cloudwind.app.ui.splashPlateFrame(0.35f)
        val late = dev.cloudwind.app.ui.splashPlateFrame(0.70f)
        val end = dev.cloudwind.app.ui.splashPlateFrame(1f)

        assertEquals(1f, start.scale, 1e-4f)
        assertEquals(1f, start.plateAlpha, 1e-4f)
        assertEquals(1f, start.backdropAlpha, 1e-4f)

        assertTrue(mid.scale > start.scale && late.scale > mid.scale && end.scale > late.scale)
        assertTrue(mid.plateAlpha < start.plateAlpha && late.plateAlpha < mid.plateAlpha)
        assertTrue(mid.backdropAlpha < start.backdropAlpha && late.backdropAlpha < mid.backdropAlpha)
        assertTrue(mid.maskInnerRadius < start.maskInnerRadius && late.maskInnerRadius < mid.maskInnerRadius)

        assertEquals(0f, end.plateAlpha, 1e-4f)
        assertEquals(0f, end.backdropAlpha, 1e-4f)
    }

    @Test
    fun detectsLinkFaviconWithoutAffectingPreviews() {
        assertTrue(dev.cloudwind.app.ui.isLinkFavicon("favicon", 256, 256))
        assertFalse(dev.cloudwind.app.ui.isLinkFavicon("preview", 64, 64))
        assertTrue(dev.cloudwind.app.ui.isLinkFavicon(null, 32, 32))
        assertFalse(dev.cloudwind.app.ui.isLinkFavicon(null, 320, 180))
    }
}

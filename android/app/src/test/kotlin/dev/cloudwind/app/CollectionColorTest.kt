package dev.cloudwind.app

import androidx.compose.ui.graphics.Color
import dev.cloudwind.app.ui.collectionColor
import dev.cloudwind.app.ui.liftCollectionRgb
import kotlin.math.roundToInt
import org.junit.Assert.assertEquals
import org.junit.Test

class CollectionColorTest {
    private fun liftedHex(hex: String): String {
        val v = hex.removePrefix("#").toInt(16)
        val (r, g, b) = liftCollectionRgb(
            ((v shr 16) and 0xFF) / 255.0,
            ((v shr 8) and 0xFF) / 255.0,
            (v and 0xFF) / 255.0,
        )
        return "#%02X%02X%02X".format(
            (r * 255.0).roundToInt(),
            (g * 255.0).roundToInt(),
            (b * 255.0).roundToInt(),
        )
    }

    @Test
    fun lifts_dark_collection_palette_colors_with_same_hue() {
        val cases = listOf(
            "#1A2B45" to "#719AD8", // Navy
            "#3E1D24" to "#CD7B8C", // Wine
            "#1B3328" to "#80C7A6", // Pine
            "#18353B" to "#73C3D4", // Teal
            "#262F3D" to "#859EC4", // Slate
            "#282442" to "#8D84C6", // Indigo
            "#3D2433" to "#C485AB", // Rose
            "#40271E" to "#CD917B", // Terracotta
            "#3A2E1B" to "#CDAD7A", // Ochre
            "#2B3321" to "#A7C484", // Olive
        )
        for ((stored, expected) in cases) {
            assertEquals("Mismatch for $stored", expected, liftedHex(stored))
        }
    }

    @Test
    fun leaves_already_bright_colors_unchanged() {
        for (hex in listOf("#0A84FF", "#30D158", "#FF9F0A", "#FF375F")) {
            assertEquals(hex, liftedHex(hex))
        }
    }

    @Test
    fun lifts_dark_neutral_gray_without_adding_saturation() {
        assertEquals("#A3A3A3", liftedHex("#222222"))
        assertEquals("#9E9E9E", liftedHex("#000000"))
    }

    @Test
    fun returns_fallback_for_missing_or_invalid_color() {
        val fallback = Color(0xFF0A84FF)
        assertEquals(fallback, collectionColor(null, fallback))
        assertEquals(fallback, collectionColor("", fallback))
        assertEquals(fallback, collectionColor("not-a-color", fallback))
    }
}

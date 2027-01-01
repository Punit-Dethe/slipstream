package dev.cloudwind.app.ui

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.layout.size
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlin.math.pow
import kotlin.math.roundToInt

// ==================== Desktop-Matched Color Contrast & Link Artwork Rules ====================

/**
 * Matches desktop `use_dark_text_on_card` (`crates/cloudwind-shelf-ui/src/format.rs`):
 * at relative luminance 0.19, `#111113` and white have nearly equal WCAG contrast.
 */
internal fun useDarkTextOnCardColor(swatch: Color, bg: Color): Boolean {
    val a = swatch.alpha.toDouble()
    fun linearize(fg: Float, bgC: Float): Double {
        val c = fg.toDouble() * a + bgC.toDouble() * (1.0 - a)
        return if (c <= 0.03928) c / 12.92 else ((c + 0.055) / 1.055).pow(2.4)
    }
    val lum = 0.2126 * linearize(swatch.red, bg.red) +
        0.7152 * linearize(swatch.green, bg.green) +
        0.0722 * linearize(swatch.blue, bg.blue)
    return lum > 0.19
}

internal fun formatRgbLabel(swatch: Color): String {
    val r = (swatch.red * 255f).roundToInt().coerceIn(0, 255)
    val g = (swatch.green * 255f).roundToInt().coerceIn(0, 255)
    val b = (swatch.blue * 255f).roundToInt().coerceIn(0, 255)
    val a = (swatch.alpha * 255f).roundToInt().coerceIn(0, 255)
    return if (a >= 255) {
        "rgb($r, $g, $b)"
    } else {
        val alphaStr = "%.2f".format(java.util.Locale.US, a / 255.0).trimEnd('0').trimEnd('.')
        "rgba($r, $g, $b, $alphaStr)"
    }
}

/** True when a link's already-cached thumbnail is a site icon (favicon) rather than a wide preview. */
internal fun isLinkFavicon(imageKind: String?, width: Int, height: Int): Boolean {
    if (imageKind.equals("favicon", ignoreCase = true)) return true
    if (imageKind.equals("preview", ignoreCase = true)) return false
    if (width <= 0 || height <= 0) return false
    val maxDim = maxOf(width, height)
    val minDim = minOf(width, height)
    return maxDim <= 128 && minDim * 4 >= maxDim * 3
}

/**
 * Centered 36x36 monochrome-metallic Website / Globe glyph matching desktop `WebsiteGlobeIcon`
 * (`crates/cloudwind-shelf-ui/ui/icons.slint`).
 */
@Composable
internal fun WebsiteGlobeIcon(
    modifier: Modifier = Modifier.size(40.dp),
    strokeScale: Float = 1f,
) {
    val isLight = !CwTheme.colors.isDark
    val strokeBrush = if (isLight) {
        Brush.linearGradient(
            listOf(Color(0xFF6B7688), Color(0xFF444E5E), Color(0xFF667183), Color(0xFF37404F)),
        )
    } else {
        Brush.linearGradient(
            listOf(Color(0xFFDCE1E8), Color(0xFFBBC2CC), Color(0xFF9AA3B0), Color(0xFFC5CCD5), Color(0xFF939BA8)),
        )
    }

    Canvas(modifier) {
        val s = size.minDimension / 36f
        val sw = 1.65f * s * strokeScale
        val stroke = Stroke(width = sw, cap = StrokeCap.Round, join = StrokeJoin.Round)

        drawCircle(strokeBrush, radius = 14.25f * s, center = Offset(18f * s, 18f * s), style = stroke)
        drawLine(strokeBrush, Offset(18f * s, 3.75f * s), Offset(18f * s, 32.25f * s), sw, StrokeCap.Round)
        drawLine(strokeBrush, Offset(3.75f * s, 18f * s), Offset(32.25f * s, 18f * s), sw, StrokeCap.Round)

        val leftMeridian = Path().apply {
            moveTo(18f * s, 3.75f * s)
            cubicTo(9.9f * s, 8.7f * s, 9.9f * s, 27.3f * s, 18f * s, 32.25f * s)
        }
        val rightMeridian = Path().apply {
            moveTo(18f * s, 3.75f * s)
            cubicTo(26.1f * s, 8.7f * s, 26.1f * s, 27.3f * s, 18f * s, 32.25f * s)
        }
        val northLat = Path().apply {
            moveTo(6.3f * s, 10.2f * s)
            quadraticTo(18f * s, 15f * s, 29.7f * s, 10.2f * s)
        }
        val southLat = Path().apply {
            moveTo(6.3f * s, 25.8f * s)
            quadraticTo(18f * s, 21f * s, 29.7f * s, 25.8f * s)
        }
        drawPath(leftMeridian, strokeBrush, style = stroke)
        drawPath(rightMeridian, strokeBrush, style = stroke)
        drawPath(northLat, strokeBrush, style = stroke)
        drawPath(southLat, strokeBrush, style = stroke)
    }
}

/**
 * Centered 36x36 warm copper/bronze metallic padlock glyph matching desktop `SecretLockIcon`
 * (`crates/cloudwind-shelf-ui/ui/icons.slint`).
 */
@Composable
internal fun SecretLockIcon(
    modifier: Modifier = Modifier.size(40.dp),
    strokeScale: Float = 1f,
) {
    val isLight = !CwTheme.colors.isDark
    val bronzeStroke = if (isLight) {
        Brush.linearGradient(
            listOf(Color(0xFF8E6948), Color(0xFF63452A), Color(0xFF825E3E), Color(0xFF4F351E)),
        )
    } else {
        Brush.verticalGradient(
            listOf(Color(0xFFE9D1B8), Color(0xFFC19A75), Color(0xFFDDBF9E), Color(0xFFA57F5D)),
        )
    }
    val bronzeFill = if (isLight) {
        Brush.linearGradient(
            listOf(Color(0x1C7A5838), Color(0x0A63452A), Color(0x164F351E)),
        )
    } else {
        Brush.linearGradient(
            listOf(Color(0x22DAB08B), Color(0x0CB28862), Color(0x14B28862), Color(0x1C825D3E)),
        )
    }

    Canvas(modifier) {
        val s = size.minDimension / 36f
        val sw = 2.05f * s * strokeScale
        val stroke = Stroke(width = sw, cap = StrokeCap.Round, join = StrokeJoin.Round)
        val bodyPos = Offset(6f * s, 16f * s)
        val bodySize = Size(24f * s, 16.5f * s)
        val cr = CornerRadius(3f * s, 3f * s)

        drawRoundRect(bronzeFill, bodyPos, bodySize, cr)
        drawRoundRect(bronzeStroke, bodyPos, bodySize, cr, style = stroke)

        val shackle = Path().apply {
            moveTo(11.5f * s, 16f * s)
            lineTo(11.5f * s, 10f * s)
            arcTo(
                rect = androidx.compose.ui.geometry.Rect(11.5f * s, 3.5f * s, 24.5f * s, 16.5f * s),
                startAngleDegrees = 180f,
                sweepAngleDegrees = 180f,
                forceMoveTo = false,
            )
            lineTo(24.5f * s, 16f * s)
        }
        drawPath(shackle, bronzeStroke, style = stroke)
    }
}

/**
 * Centered 36x36 emerald open padlock wireframe matching desktop `SecretUnlockedIcon`
 * (`crates/cloudwind-shelf-ui/ui/icons.slint`).
 */
@Composable
internal fun SecretUnlockedIcon(
    modifier: Modifier = Modifier.size(40.dp),
    strokeScale: Float = 1f,
) {
    val isLight = !CwTheme.colors.isDark
    val emeraldStroke = if (isLight) {
        Brush.linearGradient(
            listOf(Color(0xFF247D57), Color(0xFF115236), Color(0xFF1D6D4B), Color(0xFF0B3824)),
        )
    } else {
        Brush.linearGradient(
            listOf(Color(0xFF74DAA9), Color(0xFF2B8F63), Color(0xFF4ABF8A), Color(0xFF1B6344)),
        )
    }

    Canvas(modifier) {
        val s = size.minDimension / 36f
        val sw = 2.05f * s * strokeScale
        val stroke = Stroke(width = sw, cap = StrokeCap.Round, join = StrokeJoin.Round)
        val bodyPos = Offset(6f * s, 16f * s)
        val bodySize = Size(24f * s, 16.5f * s)
        val cr = CornerRadius(3f * s, 3f * s)

        drawRoundRect(emeraldStroke, bodyPos, bodySize, cr, style = stroke)

        val shackle = Path().apply {
            moveTo(11.5f * s, 16f * s)
            lineTo(11.5f * s, 9.5f * s)
            arcTo(
                rect = androidx.compose.ui.geometry.Rect(11.5f * s, 3.0f * s, 24.5f * s, 16.0f * s),
                startAngleDegrees = 180f,
                sweepAngleDegrees = 168f,
                forceMoveTo = false,
            )
        }
        drawPath(shackle, emeraldStroke, style = stroke)
    }
}

// ==================== Desktop-Matched File Family Classification & Metallic Glyphs ====================

internal enum class FileFamily {
    PDF, DOC, CODE, AUDIO, ARCHIVE, SHEET, SLIDES, APP, GENERIC
}

internal fun classifyFileFamily(name: String?, mime: String?): FileFamily {
    val ext = name.orEmpty().substringAfterLast('.', "").lowercase()
    val m = mime.orEmpty().lowercase()
    return when {
        ext == "pdf" || m == "application/pdf" -> FileFamily.PDF
        ext in setOf("doc", "docx", "odt", "rtf", "txt", "md", "markdown", "pages") ||
            m.startsWith("text/plain") || m.startsWith("text/markdown") -> FileFamily.DOC
        ext in setOf(
            "rs", "kt", "kts", "swift", "ts", "tsx", "js", "jsx", "mjs", "cjs", "py", "go",
            "c", "h", "cpp", "hpp", "cc", "java", "cs", "rb", "php", "sh", "bash", "zsh", "ps1",
            "json", "yaml", "yml", "toml", "xml", "html", "htm", "css", "scss", "sql", "slint",
            "gradle", "ini", "env", "conf",
        ) || m.contains("json") || m.contains("javascript") || m.contains("xml") -> FileFamily.CODE
        ext in setOf("mp3", "wav", "flac", "m4a", "aac", "ogg", "opus", "wma", "aiff") ||
            m.startsWith("audio/") -> FileFamily.AUDIO
        ext in setOf("zip", "tar", "gz", "tgz", "bz2", "xz", "7z", "rar", "zst") ||
            m.contains("zip") || m.contains("tar") || m.contains("compressed") || m.contains("archive") -> FileFamily.ARCHIVE
        ext in setOf("xls", "xlsx", "csv", "tsv", "ods", "numbers") ||
            m.contains("spreadsheet") || m.contains("excel") || m == "text/csv" -> FileFamily.SHEET
        ext in setOf("ppt", "pptx", "key", "odp") ||
            m.contains("presentation") || m.contains("powerpoint") -> FileFamily.SLIDES
        ext in setOf("exe", "msi", "apk", "aab", "dmg", "pkg", "deb", "rpm", "appimage", "msix") ||
            m.contains("android.package-archive") || m.contains("x-msdownload") -> FileFamily.APP
        else -> FileFamily.GENERIC
    }
}

internal fun fileExtensionBadge(name: String?, mime: String?): String {
    val ext = name.orEmpty().substringAfterLast('.', "").trim()
    if (ext.isNotEmpty() && ext.length in 1..6 && ext != name.orEmpty().trim() && ext.all { it.isLetterOrDigit() }) {
        return ext.uppercase()
    }
    return when (classifyFileFamily(name, mime)) {
        FileFamily.PDF -> "PDF"
        FileFamily.DOC -> "DOC"
        FileFamily.CODE -> "CODE"
        FileFamily.AUDIO -> "AUDIO"
        FileFamily.ARCHIVE -> "ARCHIVE"
        FileFamily.SHEET -> "SHEET"
        FileFamily.SLIDES -> "SLIDES"
        FileFamily.APP -> "APP"
        FileFamily.GENERIC -> "FILE"
    }
}

/**
 * Centered brushed-metallic File card icon matching desktop `FileCardGlyph` (`icons.slint`).
 * Uses the exact silver gradient stroke (`#D8DDE4 -> #A0A8B4 -> #C7CED8 -> #9099A7`) and subtle
 * glass interior fill over a 36x36 coordinate system.
 */
@Composable
internal fun FileCardGlyph(
    family: FileFamily,
    modifier: Modifier = Modifier.size(38.dp),
    strokeScale: Float = 1f,
) {
    val isLight = !CwTheme.colors.isDark
    val metalStroke = if (isLight) {
        Brush.linearGradient(
            listOf(Color(0xFF6B7688), Color(0xFF444E5E), Color(0xFF667183), Color(0xFF37404F)),
        )
    } else {
        Brush.verticalGradient(
            listOf(Color(0xFFD8DDE4), Color(0xFFA0A8B4), Color(0xFFC7CED8), Color(0xFF9099A7)),
        )
    }
    val glassFill = if (isLight) {
        Brush.linearGradient(
            listOf(Color(0x1A475569), Color(0x0964748B), Color(0x16334155)),
        )
    } else {
        Brush.linearGradient(
            listOf(Color(0x22D5D5D5), Color(0x0CAAAAAA), Color(0x14AAAAAA), Color(0x1C777777)),
        )
    }

    Canvas(modifier) {
        val s = size.minDimension / 36f
        val sw = 2.05f * s * strokeScale
        val stroke = Stroke(width = sw, cap = StrokeCap.Round, join = StrokeJoin.Round)

        when (family) {
            FileFamily.PDF, FileFamily.DOC, FileFamily.GENERIC -> {
                val page = Path().apply {
                    moveTo(21f * s, 3f * s)
                    lineTo(9f * s, 3f * s)
                    quadraticTo(6f * s, 3f * s, 6f * s, 6f * s)
                    lineTo(6f * s, 30f * s)
                    quadraticTo(6f * s, 33f * s, 9f * s, 33f * s)
                    lineTo(27f * s, 33f * s)
                    quadraticTo(30f * s, 33f * s, 30f * s, 30f * s)
                    lineTo(30f * s, 12f * s)
                    close()
                }
                drawPath(page, glassFill)
                drawPath(page, metalStroke, style = stroke)
                val fold = Path().apply {
                    moveTo(21f * s, 3f * s)
                    lineTo(21f * s, 12f * s)
                    lineTo(30f * s, 12f * s)
                }
                drawPath(fold, metalStroke, style = stroke)
                if (family != FileFamily.GENERIC) {
                    drawLine(metalStroke, Offset(12f * s, 13.5f * s), Offset(15f * s, 13.5f * s), sw, StrokeCap.Round)
                    drawLine(metalStroke, Offset(12f * s, 19.5f * s), Offset(24f * s, 19.5f * s), sw, StrokeCap.Round)
                    drawLine(metalStroke, Offset(12f * s, 25.5f * s), Offset(24f * s, 25.5f * s), sw, StrokeCap.Round)
                }
            }

            FileFamily.CODE -> {
                val brackets = Path().apply {
                    moveTo(12f * s, 9f * s)
                    lineTo(3f * s, 18f * s)
                    lineTo(12f * s, 27f * s)
                    moveTo(24f * s, 9f * s)
                    lineTo(33f * s, 18f * s)
                    lineTo(24f * s, 27f * s)
                }
                drawPath(brackets, metalStroke, style = stroke)
            }

            FileFamily.AUDIO -> {
                val r = 4.5f * s
                val c1 = Offset(9f * s, 27f * s)
                val c2 = Offset(27f * s, 24f * s)
                drawCircle(glassFill, r, c1)
                drawCircle(glassFill, r, c2)
                drawCircle(metalStroke, r, c1, style = stroke)
                drawCircle(metalStroke, r, c2, style = stroke)
                val stem = Path().apply {
                    moveTo(13.5f * s, 27f * s)
                    lineTo(13.5f * s, 7.5f * s)
                    lineTo(31.5f * s, 4.5f * s)
                    lineTo(31.5f * s, 24f * s)
                }
                drawPath(stem, metalStroke, style = stroke)
            }

            FileFamily.ARCHIVE -> {
                val lid = Size(30f * s, 7.5f * s)
                drawRoundRect(glassFill, Offset(3f * s, 4.5f * s), lid, CornerRadius(1.5f * s))
                drawRoundRect(glassFill, Offset(6f * s, 12f * s), Size(24f * s, 19.5f * s), CornerRadius(3f * s))
                drawRoundRect(metalStroke, Offset(3f * s, 4.5f * s), lid, CornerRadius(1.5f * s), style = stroke)
                val body = Path().apply {
                    moveTo(6f * s, 12f * s)
                    lineTo(6f * s, 28.5f * s)
                    quadraticTo(6f * s, 31.5f * s, 9f * s, 31.5f * s)
                    lineTo(27f * s, 31.5f * s)
                    quadraticTo(30f * s, 31.5f * s, 30f * s, 28.5f * s)
                    lineTo(30f * s, 12f * s)
                }
                drawPath(body, metalStroke, style = stroke)
                drawLine(metalStroke, Offset(15f * s, 18f * s), Offset(21f * s, 18f * s), sw, StrokeCap.Round)
            }

            FileFamily.SHEET -> {
                val cell = Size(10.5f * s, 10.5f * s)
                val cr = CornerRadius(1.5f * s)
                val positions = listOf(
                    Offset(4.5f * s, 4.5f * s),
                    Offset(21f * s, 4.5f * s),
                    Offset(4.5f * s, 21f * s),
                    Offset(21f * s, 21f * s),
                )
                for (pos in positions) {
                    drawRoundRect(glassFill, pos, cell, cr)
                    drawRoundRect(metalStroke, pos, cell, cr, style = stroke)
                }
            }

            FileFamily.SLIDES -> {
                drawLine(metalStroke, Offset(3f * s, 4.5f * s), Offset(33f * s, 4.5f * s), sw, StrokeCap.Round)
                val screen = Path().apply {
                    moveTo(6f * s, 4.5f * s)
                    lineTo(6f * s, 22.5f * s)
                    quadraticTo(6f * s, 24.5f * s, 8f * s, 24.5f * s)
                    lineTo(28f * s, 24.5f * s)
                    quadraticTo(30f * s, 24.5f * s, 30f * s, 22.5f * s)
                    lineTo(30f * s, 4.5f * s)
                }
                drawPath(screen, glassFill)
                drawPath(screen, metalStroke, style = stroke)
                drawLine(metalStroke, Offset(18f * s, 24.5f * s), Offset(18f * s, 29.5f * s), sw, StrokeCap.Round)
                val legs = Path().apply {
                    moveTo(12.5f * s, 32.5f * s)
                    lineTo(18f * s, 29.5f * s)
                    lineTo(23.5f * s, 32.5f * s)
                }
                drawPath(legs, metalStroke, style = stroke)
                val chart = Path().apply {
                    moveTo(11.5f * s, 18f * s)
                    lineTo(15.5f * s, 14f * s)
                    lineTo(19.5f * s, 17.5f * s)
                    lineTo(24.5f * s, 12f * s)
                }
                drawPath(chart, metalStroke, style = stroke)
            }

            FileFamily.APP -> {
                val boxSize = Size(27f * s, 27f * s)
                drawRoundRect(glassFill, Offset(4.5f * s, 4.5f * s), boxSize, CornerRadius(3f * s))
                drawRoundRect(metalStroke, Offset(4.5f * s, 4.5f * s), boxSize, CornerRadius(3f * s), style = stroke)
                drawLine(metalStroke, Offset(4.5f * s, 11.5f * s), Offset(31.5f * s, 11.5f * s), sw, StrokeCap.Round)
                drawLine(metalStroke, Offset(18f * s, 16f * s), Offset(18f * s, 26f * s), sw, StrokeCap.Round)
                val arrow = Path().apply {
                    moveTo(13.5f * s, 21.5f * s)
                    lineTo(18f * s, 26f * s)
                    lineTo(22.5f * s, 21.5f * s)
                }
                drawPath(arrow, metalStroke, style = stroke)
            }
        }
    }
}

// ==================== Desktop-Matched Code Language Detection & Syntax Highlighting ====================

private object CodePalette {
    val defaultDark = Color(0xFFD0D5DE)
    val keywordDark = Color(0xFFF0A3A0)
    val functionDark = Color(0xFF92BDF5)
    val typeDark = Color(0xFFE1C293)
    val literalDark = Color(0xFFE3A78B)
    val fieldDark = Color(0xFFB7C8DC)
    val commentDark = Color(0xFF7D8594)

    val defaultLight = Color(0xFF24292F)
    val keywordLight = Color(0xFFCF222E)
    val functionLight = Color(0xFF0550AE)
    val typeLight = Color(0xFF953800)
    val literalLight = Color(0xFFB35920)
    val fieldLight = Color(0xFF1B4D7E)
    val commentLight = Color(0xFF6E7781)
}

private val CODE_KEYWORDS = setOf(
    "fn", "pub", "let", "mut", "if", "else", "elif", "for", "while", "loop", "match", "return",
    "struct", "enum", "impl", "trait", "use", "mod", "const", "static", "async", "await", "move",
    "ref", "where", "in", "as", "type", "def", "class", "import", "from", "try", "except", "catch",
    "finally", "with", "yield", "lambda", "pass", "break", "continue", "function", "var", "val",
    "fun", "object", "override", "export", "default", "interface", "extends", "implements", "new",
    "this", "super", "self", "Self", "package", "func", "go", "defer", "chan", "select", "case",
    "switch", "when", "public", "private", "protected", "internal", "readonly", "guard",
    "SELECT", "FROM", "WHERE", "JOIN", "LEFT", "RIGHT", "INNER", "ON", "GROUP", "ORDER", "BY",
    "LIMIT", "INSERT", "INTO", "VALUES", "UPDATE", "SET", "DELETE", "CREATE", "TABLE", "AND", "OR", "NOT",
)

private val CODE_LITERALS = setOf(
    "true", "false", "True", "False", "null", "nil", "None", "undefined", "NaN",
)

private val CODE_TYPES = setOf(
    "bool", "char", "str", "u8", "u16", "u32", "u64", "u128", "usize",
    "i8", "i16", "i32", "i64", "i128", "isize", "f32", "f64",
    "void", "int", "float", "double", "string", "number", "boolean", "any", "unknown", "never",
)

/** Detects a concise language label matching desktop `detect_code_language` (`code_card.rs`). */
internal fun detectCodeLanguage(text: String): String {
    val t = text.trim()
    if (t.isEmpty()) return "Code"
    if (((t.startsWith('{') && t.endsWith('}')) || (t.startsWith('[') && t.endsWith(']'))) && t.contains("\":")) {
        return "JSON"
    }
    val head = t.take(120).lowercase()
    if (head.startsWith("<!doctype html") || head.startsWith("<html") || head.startsWith("<div") ||
        head.startsWith("<section") || head.startsWith("<main") || head.startsWith("<template")
    ) return "HTML"
    if (head.startsWith("<?xml")) return "XML"
    if (t.startsWith("#!/bin/") || t.startsWith("#!/usr/bin/env bash") || t.startsWith("#!/usr/bin/env sh") ||
        t.startsWith("$ ") || t.startsWith("git ") || t.startsWith("cargo ") || t.startsWith("npm ") ||
        t.startsWith("npx ") || t.startsWith("pnpm ") || t.startsWith("yarn ") || t.startsWith("docker ") ||
        t.startsWith("kubectl ") || t.startsWith("curl ") || t.startsWith("sudo ") || t.startsWith("pip ")
    ) return "Shell"
    if (listOf("fn ", "pub fn ", "pub struct ", "pub enum ", "impl ", "let mut ", "&mut ", "use std::", "use crate::", "println!(", "#[derive(").any { t.contains(it) }) {
        return "Rust"
    }
    if (listOf("fun ", "data class ", "sealed interface ", "@Composable", "val ").any { t.contains(it) } && !t.contains("function ")) {
        return "Kotlin"
    }
    if (listOf("struct ", "var body: some View", "import SwiftUI", "guard let ").any { t.contains(it) }) {
        return "Swift"
    }
    if ((t.contains("def ") || t.contains("elif ") || t.contains("self.") || t.contains("__init__") ||
            (t.contains("from ") && t.contains(" import "))) && !t.contains("function ") && !t.contains("=>")
    ) return "Python"
    if (listOf("package main", "func ", ":= ", "fmt.Print", "go func").any { t.contains(it) }) return "Go"
    if (listOf("#include <", "#include \"", "std::", "int main(", "nullptr").any { t.contains(it) }) {
        return if (t.contains("std::") || t.contains("nullptr") || t.contains("template<")) "C++" else "C"
    }
    val upper = t.take(256).uppercase()
    val hasFrom = upper.contains(" FROM ") || upper.contains("\nFROM ") || upper.contains("\tFROM ")
    if ((upper.startsWith("SELECT ") && hasFrom) || upper.startsWith("INSERT INTO ") ||
        upper.startsWith("CREATE TABLE ") || upper.startsWith("UPDATE ") || upper.startsWith("DELETE FROM ")
    ) return "SQL"
    if (listOf("interface ", "export type ", "readonly ", ": string", ": number", ": boolean", ": Promise<", "Record<", "as const").any { t.contains(it) }) {
        return "TypeScript"
    }
    if (listOf("function ", "const ", "export default ", "export function ", "console.log(", " => {", "import {", "async function ").any { t.contains(it) }) {
        return "JavaScript"
    }
    if (listOf("public class ", "public static void ", "System.out.").any { t.contains(it) }) return "Java"
    if (listOf("namespace ", "Console.WriteLine", "public async Task").any { t.contains(it) }) return "C#"
    if (t.contains('{') && t.contains('}') && listOf("display:", "padding:", "margin:", "background:", "border-radius:", "font-size:", "@media").any { t.contains(it) }) {
        return "CSS"
    }
    if (t.startsWith('[') && listOf("[package]", "[dependencies]", "version = \"").any { t.contains(it) }) return "TOML"
    return "Code"
}

/**
 * Lightweight syntax highlighter matching desktop `code_card.rs` token roles & Figma colors.
 * Dedents common leading indentation and bounds lines/chars so scrolling stays 60fps.
 */
internal fun highlightCode(
    text: String,
    isDark: Boolean,
    maxLines: Int = 6,
    maxLineChars: Int = 120,
): AnnotatedString {
    val cDef = if (isDark) CodePalette.defaultDark else CodePalette.defaultLight
    val cKw = if (isDark) CodePalette.keywordDark else CodePalette.keywordLight
    val cFn = if (isDark) CodePalette.functionDark else CodePalette.functionLight
    val cTy = if (isDark) CodePalette.typeDark else CodePalette.typeLight
    val cLit = if (isDark) CodePalette.literalDark else CodePalette.literalLight
    val cFld = if (isDark) CodePalette.fieldDark else CodePalette.fieldLight
    val cCom = if (isDark) CodePalette.commentDark else CodePalette.commentLight

    val rawLines = text.replace("\r\n", "\n").replace('\r', '\n')
        .lineSequence()
        .dropWhile { it.isBlank() }
        .take(maxLines)
        .map { it.replace("\t", "  ") }
        .toList()
    if (rawLines.isEmpty()) return AnnotatedString("")

    val minIndent = rawLines.filter { it.isNotBlank() }
        .minOfOrNull { line -> line.takeWhile { it == ' ' }.length } ?: 0

    return buildAnnotatedString {
        rawLines.forEachIndexed { lineIdx, raw ->
            if (lineIdx > 0) append('\n')
            val line = (if (raw.length >= minIndent) raw.substring(minIndent) else raw).take(maxLineChars)
            val len = line.length
            var i = 0
            while (i < len) {
                val ch = line[i]
                // Comments: //, --, or # (non-preprocessor)
                if ((ch == '/' && i + 1 < len && line[i + 1] == '/') ||
                    (ch == '-' && i + 1 < len && line[i + 1] == '-' && (i + 2 == len || line[i + 2] == ' '))
                ) {
                    pushStyle(SpanStyle(color = cCom))
                    append(line.substring(i))
                    pop()
                    break
                }
                if (ch == '#') {
                    val rest = line.substring(i)
                    if (!rest.startsWith("#include") && !rest.startsWith("#define") &&
                        !rest.startsWith("#[") && !rest.startsWith("#![") &&
                        !rest.startsWith("#ifdef") && !rest.startsWith("#endif")
                    ) {
                        pushStyle(SpanStyle(color = cCom))
                        append(rest)
                        pop()
                        break
                    }
                }
                // Rust `&mut`
                if (ch == '&' && line.startsWith("&mut", i)) {
                    val after = i + 4
                    if (after == len || (!line[after].isLetterOrDigit() && line[after] != '_')) {
                        pushStyle(SpanStyle(color = cKw))
                        append("&mut")
                        pop()
                        i = after
                        continue
                    }
                }
                // Strings
                if (ch == '"' || ch == '\'' || ch == '`') {
                    if (ch == '\'' && i + 1 < len && (line[i + 1].isLetter() || line[i + 1] == '_') &&
                        (i + 2 == len || line[i + 2] != '\'')
                    ) {
                        val start = i
                        i++
                        while (i < len && (line[i].isLetterOrDigit() || line[i] == '_')) i++
                        pushStyle(SpanStyle(color = cTy))
                        append(line.substring(start, i))
                        pop()
                        continue
                    }
                    val start = i
                    i++
                    while (i < len) {
                        if (line[i] == '\\' && i + 1 < len) { i += 2; continue }
                        val c = line[i++]
                        if (c == ch) break
                    }
                    var look = i
                    while (look < len && line[look] == ' ') look++
                    val color = if (ch == '"' && look < len && line[look] == ':') cFld else cLit
                    pushStyle(SpanStyle(color = color))
                    append(line.substring(start, i))
                    pop()
                    continue
                }
                // Numbers
                if (ch.isDigit() && (i == 0 || (!line[i - 1].isLetterOrDigit() && line[i - 1] != '_'))) {
                    val start = i
                    i++
                    while (i < len && (line[i].isLetterOrDigit() || line[i] == '.' || line[i] == '_')) i++
                    pushStyle(SpanStyle(color = cLit))
                    append(line.substring(start, i))
                    pop()
                    continue
                }
                // Identifiers / keywords / types / calls / fields
                if (ch.isLetter() || ch == '_') {
                    val start = i
                    val prevDot = start > 0 && line[start - 1] == '.'
                    val prevTag = (start > 0 && line[start - 1] == '<') ||
                        (start > 1 && line[start - 2] == '<' && line[start - 1] == '/')
                    i++
                    while (i < len && (line[i].isLetterOrDigit() || line[i] == '_')) i++
                    val word = line.substring(start, i)
                    val nextCall = (i < len && line[i] == '(') ||
                        (i + 1 < len && line[i] == '!' && line[i + 1] == '(')
                    val nextColon = i < len && line[i] == ':' && (i + 1 >= len || line[i + 1] != ':')
                    val isPascalType = word.length >= 2 && word[0].isUpperCase() && word.any { it.isLowerCase() }
                    val color = when {
                        word in CODE_KEYWORDS -> cKw
                        word in CODE_LITERALS -> cLit
                        prevTag -> cTy
                        nextCall -> cFn
                        prevDot || (nextColon && i + 1 < len && line[i + 1] == ' ') -> cFld
                        word in CODE_TYPES || isPascalType -> cTy
                        else -> cDef
                    }
                    pushStyle(SpanStyle(color = color))
                    append(word)
                    pop()
                    continue
                }
                pushStyle(SpanStyle(color = cDef))
                append(ch)
                pop()
                i++
            }
        }
    }
}

// ==================== Desktop-Matched Rich Text HTML Parser ====================

private val HTML_BLOCK_TAGS = setOf(
    "p", "div", "h1", "h2", "h3", "h4", "h5", "h6", "li", "blockquote", "pre", "tr", "section", "article", "br",
)

private val HTML_SKIP_TAGS = setOf("style", "script", "head", "noscript", "svg", "title")

private data class RichStyleState(
    val bold: Boolean = false,
    val italic: Boolean = false,
    val underline: Boolean = false,
    val isLink: Boolean = false,
    val heading: Boolean = false,
    val serif: Boolean = false,
    val mono: Boolean = false,
)

/**
 * Parses compact synced HTML fragments (`rich_html`) into a Compose [AnnotatedString] preserving
 * headings, bold, italic, underline, inline links (`#6CB4FF`), bullets, and serif accents —
 * matching desktop `rich_card.rs`. Returns null if no meaningful rich formatting is found.
 */
internal fun parseRichHtmlToAnnotatedString(
    rawHtml: String?,
    isDark: Boolean,
    baseTextColor: Color,
    maxBlocks: Int = 8,
    baseSize: Float = 13.5f,
): AnnotatedString? {
    val html = rawHtml?.trim()?.takeIf { it.isNotEmpty() } ?: return null
    val linkColor = if (isDark) Color(0xFF6CB4FF) else Color(0xFF0969DA)
    val len = html.length
    var i = 0
    val stack = ArrayDeque<Pair<String, RichStyleState>>()
    stack.addLast("" to RichStyleState())
    var skipTag: String? = null
    var hasAnyStyle = false
    var blockCount = 0

    val result = buildAnnotatedString {
        var atLineStart = true
        var lastWasSpace = true

        fun ensureNewline() {
            if (!atLineStart && length > 0) {
                append('\n')
                atLineStart = true
                lastWasSpace = true
                blockCount++
            }
        }

        while (i < len && blockCount < maxBlocks) {
            if (html[i] == '<') {
                if (html.startsWith("<!--", i)) {
                    val end = html.indexOf("-->", i + 4)
                    i = if (end >= 0) end + 3 else len
                    continue
                }
                val close = findHtmlTagClose(html, i)
                if (close < 0) break
                val inner = html.substring(i + 1, close).trim()
                i = close + 1
                if (inner.isEmpty() || inner.startsWith('!') || inner.startsWith('?')) continue

                val closing = inner.startsWith('/')
                val selfClosing = inner.endsWith('/')
                val body = inner.trimStart('/').trimEnd('/').trim()
                val nameEnd = body.indexOfFirst { it.isWhitespace() || it == '/' }.let { if (it < 0) body.length else it }
                val tag = body.substring(0, nameEnd).lowercase()
                val attrs = body.substring(nameEnd).trim()

                if (skipTag != null) {
                    if (closing && tag == skipTag) skipTag = null
                    continue
                }
                if (!closing && !selfClosing && tag in HTML_SKIP_TAGS) {
                    skipTag = tag
                    continue
                }
                if (tag == "br") {
                    ensureNewline()
                    continue
                }
                if (closing) {
                    if (tag in HTML_BLOCK_TAGS) ensureNewline()
                    val idx = stack.indexOfLast { it.first == tag }
                    if (idx > 0) {
                        while (stack.size > idx) stack.removeLast()
                    }
                    continue
                }
                if (tag in HTML_BLOCK_TAGS) {
                    ensureNewline()
                    if (blockCount >= maxBlocks) break
                }
                val prev = stack.last().second
                var next = prev
                when (tag) {
                    "b", "strong" -> { next = next.copy(bold = true); hasAnyStyle = true }
                    "i", "em", "cite" -> { next = next.copy(italic = true); hasAnyStyle = true }
                    "u", "ins" -> { next = next.copy(underline = true); hasAnyStyle = true }
                    "a" -> { next = next.copy(isLink = true, underline = true); hasAnyStyle = true }
                    "code", "kbd" -> { next = next.copy(mono = true); hasAnyStyle = true }
                    "h1", "h2", "h3" -> { next = next.copy(bold = true, heading = true); hasAnyStyle = true }
                    "h4", "h5", "h6" -> { next = next.copy(bold = true); hasAnyStyle = true }
                    "li" -> {
                        if (atLineStart) {
                            pushStyle(SpanStyle(color = baseTextColor.copy(alpha = 0.65f)))
                            append("• ")
                            pop()
                            atLineStart = false
                            lastWasSpace = true
                            hasAnyStyle = true
                        }
                    }
                }
                if (attrs.isNotEmpty()) {
                    val lowerAttrs = attrs.lowercase()
                    if (lowerAttrs.contains("font-weight") && (lowerAttrs.contains("bold") || lowerAttrs.contains("600") || lowerAttrs.contains("700"))) {
                        next = next.copy(bold = true); hasAnyStyle = true
                    }
                    if (lowerAttrs.contains("font-style") && lowerAttrs.contains("italic")) {
                        next = next.copy(italic = true); hasAnyStyle = true
                    }
                    if (lowerAttrs.contains("underline")) {
                        next = next.copy(underline = true); hasAnyStyle = true
                    }
                    if (lowerAttrs.contains("georgia") || lowerAttrs.contains("times") || lowerAttrs.contains("merriweather") ||
                        (lowerAttrs.contains("serif") && !lowerAttrs.contains("sans-serif"))
                    ) {
                        next = next.copy(serif = true); hasAnyStyle = true
                    }
                }
                if (!selfClosing) stack.addLast(tag to next)
            } else {
                val nextLt = html.indexOf('<', i).let { if (it < 0) len else it }
                if (skipTag == null) {
                    val decoded = decodeHtmlEntities(html.substring(i, nextLt))
                    val collapsed = buildString(decoded.length) {
                        for (c in decoded) {
                            if (c.isWhitespace()) {
                                if (!lastWasSpace && !atLineStart) {
                                    append(' ')
                                    lastWasSpace = true
                                }
                            } else {
                                append(c)
                                atLineStart = false
                                lastWasSpace = false
                            }
                        }
                    }
                    if (collapsed.isNotEmpty()) {
                        val st = stack.last().second
                        pushStyle(
                            SpanStyle(
                                color = if (st.isLink) linkColor else baseTextColor,
                                fontWeight = if (st.bold || st.heading) FontWeight.SemiBold else FontWeight.Normal,
                                fontStyle = if (st.italic) FontStyle.Italic else FontStyle.Normal,
                                textDecoration = if (st.underline || st.isLink) TextDecoration.Underline else TextDecoration.None,
                                fontFamily = when {
                                    st.mono -> FontFamily.Monospace
                                    st.serif -> FontFamily.Serif
                                    else -> FontFamily.Default
                                },
                                fontSize = (if (st.heading) baseSize * 1.15f else baseSize).sp,
                            ),
                        )
                        append(collapsed)
                        pop()
                    }
                }
                i = nextLt
            }
        }
    }

    val trimmedText = result.text.trim()
    if (trimmedText.isEmpty() || !hasAnyStyle) return null
    return result
}

private fun findHtmlTagClose(s: String, start: Int): Int {
    var quote: Char? = null
    for (idx in (start + 1) until s.length) {
        val c = s[idx]
        if (quote != null) {
            if (c == quote) quote = null
        } else if (c == '"' || c == '\'') {
            quote = c
        } else if (c == '>') {
            return idx
        }
    }
    return -1
}

private fun decodeHtmlEntities(s: String): String {
    if ('&' !in s) return s
    return s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ")
        .replace("&mdash;", "—")
        .replace("&ndash;", "–")
        .replace("&hellip;", "…")
        .replace("&bull;", "•")
        .replace("&rsquo;", "’")
        .replace("&lsquo;", "‘")
        .replace("&rdquo;", "”")
        .replace("&ldquo;", "“")
}

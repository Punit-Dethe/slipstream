//! Pure formatting, color-contrast, drag-payload, and label helpers for the shelf UI.
//!
//! Kept UI-framework-free (except where noted) so every formatting rule is fast and
//! thoroughly unit-tested without opening a window.

use std::path::PathBuf;

use cloudwind_platform::DragPayload;
use cloudwind_shelf_core::{
    transforms::format_css_alpha, Category, CategoryId, Item, Kind, Origin, Payload,
};

/// Format a relative timestamp like `"just now"`, `"23 min ago"`, `"3h ago"`, `"2d ago"`.
pub fn format_relative_time(created_at: u64, now: u64) -> String {
    let elapsed = now.saturating_sub(created_at);
    if elapsed < 60 {
        return "just now".to_owned();
    }
    let mins = elapsed / 60;
    if mins < 60 {
        return format!("{mins} min ago");
    }
    let hours = elapsed / 3600;
    if hours < 24 {
        return format!("{hours}h ago");
    }
    let days = elapsed / 86_400;
    if days < 30 {
        return format!("{days}d ago");
    }
    let months = days / 30;
    if months < 12 {
        return format!("{months}mo ago");
    }
    let years = days / 365;
    format!("{years}y ago")
}

/// Compact relative timestamp for shelf card footers (`"now"`, `"3m"`, `"2h"`, `"3d"`, `"2mo"`, `"1y"`).
pub fn format_compact_time(created_at: u64, now: u64) -> String {
    let elapsed = now.saturating_sub(created_at);
    if elapsed < 60 {
        return "now".to_owned();
    }
    let mins = elapsed / 60;
    if mins < 60 {
        return format!("{mins}m");
    }
    let hours = elapsed / 3600;
    if hours < 24 {
        return format!("{hours}h");
    }
    let days = elapsed / 86_400;
    if days < 30 {
        return format!("{days}d");
    }
    let months = days / 30;
    if months < 12 {
        return format!("{months}mo");
    }
    let years = days / 365;
    format!("{years}y")
}

/// Compact TTL countdown for shelf card footers (`"58m left"`, `"3h left"`, `"<1m left"`, `"expiring"`).
pub fn format_compact_ttl(item: &Item, now: u64) -> Option<String> {
    format_ttl_countdown(item, now).map(|t| match t.strip_prefix("expires in ") {
        Some(rest) => format!("{rest} left"),
        None => t,
    })
}

/// Format a byte count using locale-neutral dot decimals (e.g. `"3.5 MB"`, `"178 KB"`, `"512 B"`).
///
/// Uses binary (KiB/MiB/GiB = 1024-based) thresholds with standard desktop `KB`/`MB`/`GB` units
/// so `3_670_016` bytes renders cleanly as `"3.5 MB"`.
pub fn format_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;

    if bytes < 1024 {
        format!("{bytes} B")
    } else if (bytes as f64) < MB {
        let v = bytes as f64 / KB;
        if v >= 100.0 {
            format!("{v:.0} KB")
        } else {
            format!("{v:.1} KB")
        }
    } else if (bytes as f64) < GB {
        let v = bytes as f64 / MB;
        if v >= 100.0 {
            format!("{v:.0} MB")
        } else {
            format!("{v:.1} MB")
        }
    } else {
        let v = bytes as f64 / GB;
        format!("{v:.1} GB")
    }
}

/// Quick Send TTL countdown text (e.g. `"expires in 3h"`, `"expires in 45m"`).
///
/// Returns `None` for permanent or exempt items (favorites, categorized items, or clipboard items
/// without `expires_at`).
pub fn format_ttl_countdown(item: &Item, now: u64) -> Option<String> {
    let expires_at = item.effective_expires_at()?;
    if expires_at <= now {
        return Some("expiring".to_owned());
    }
    let rem = expires_at - now;
    if rem < 60 {
        Some("expires in <1m".to_owned())
    } else if rem < 3600 {
        let mins = rem / 60;
        Some(format!("expires in {mins}m"))
    } else if rem < 86_400 {
        let hours = rem / 3600;
        Some(format!("expires in {hours}h"))
    } else {
        let days = rem / 86_400;
        Some(format!("expires in {days}d"))
    }
}

/// Parse `#RGB`, `#RRGGBB`, or `#RRGGBBAA` into `(r, g, b, a)`.
pub fn parse_hex_rgba(hex: &str) -> Option<(u8, u8, u8, u8)> {
    let raw = hex.trim().strip_prefix('#')?;
    match raw.len() {
        3 => {
            let r = u8::from_str_radix(&raw[0..1], 16).ok()? * 17;
            let g = u8::from_str_radix(&raw[1..2], 16).ok()? * 17;
            let b = u8::from_str_radix(&raw[2..3], 16).ok()? * 17;
            Some((r, g, b, 255))
        }
        6 => {
            let r = u8::from_str_radix(&raw[0..2], 16).ok()?;
            let g = u8::from_str_radix(&raw[2..4], 16).ok()?;
            let b = u8::from_str_radix(&raw[4..6], 16).ok()?;
            Some((r, g, b, 255))
        }
        8 => {
            let r = u8::from_str_radix(&raw[0..2], 16).ok()?;
            let g = u8::from_str_radix(&raw[2..4], 16).ok()?;
            let b = u8::from_str_radix(&raw[4..6], 16).ok()?;
            let a = u8::from_str_radix(&raw[6..8], 16).ok()?;
            Some((r, g, b, a))
        }
        _ => None,
    }
}

/// Category pills retain white labels on saturated brand mid-tones.
pub fn use_dark_text_on_color(rgba: (u8, u8, u8, u8), bg: (u8, u8, u8)) -> bool {
    composited_luminance(rgba, bg) > 0.36
}

/// At relative luminance 0.19, #111113 and white have nearly equal contrast.
pub(crate) fn use_dark_text_on_card(rgba: (u8, u8, u8, u8), bg: (u8, u8, u8)) -> bool {
    composited_luminance(rgba, bg) > 0.19
}

fn composited_luminance(rgba: (u8, u8, u8, u8), bg: (u8, u8, u8)) -> f64 {
    let alpha = rgba.3 as f64 / 255.0;
    let blend = |fg: u8, bg_c: u8| -> f64 {
        let c = (fg as f64 * alpha + bg_c as f64 * (1.0 - alpha)) / 255.0;
        if c <= 0.03928 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * blend(rgba.0, bg.0)
        + 0.7152 * blend(rgba.1, bg.1)
        + 0.0722 * blend(rgba.2, bg.2)
}

/// Extract a clean display host from an HTTP(S) URL (strips scheme, `www.`, path, query, port).
pub fn extract_domain(url: &str) -> String {
    let trimmed = url.trim();
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .or_else(|| {
            trimmed
                .split_once("://")
                .map(|(_, rest)| rest)
        })
        .unwrap_or(trimmed);
    let host_port = without_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or(without_scheme);
    let host = host_port.split(':').next().unwrap_or(host_port);
    host.strip_prefix("www.").unwrap_or(host).to_owned()
}

/// Extract an uppercase file extension badge (up to 4 chars, or `"FILE"` if absent).
pub fn file_extension_badge(name: &str) -> String {
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.trim())
        .filter(|e| !e.is_empty());
    // A "dot" inside a name ("Report v2.final draft") is not an extension.
    match ext.filter(|e| e.chars().count() <= 8 && !e.contains(char::is_whitespace)) {
        Some(e) => e.to_uppercase(),
        None => "FILE".to_owned(),
    }
}

/// Whether `origin` is an item synced from another computer (not a phone).
pub fn is_computer_origin(origin: &Origin) -> bool {
    origin.desktop_peer
}

/// Whether `origin` is a local PC item with no attributed application: `app: None`, an empty
/// name, the `"clipboard:unknown"` pseudo-key, or the neutral `"Clipboard"` source stored by
/// clipboard capture and legacy items.
pub fn is_neutral_clipboard_origin(origin: &Origin) -> bool {
    if !origin.is_local() {
        return false;
    }
    let Some(app) = origin.app.as_ref() else {
        return true;
    };
    if app
        .key
        .as_deref()
        .is_some_and(|k| k.trim().eq_ignore_ascii_case("clipboard:unknown"))
    {
        return true;
    }
    let name = app.name.trim();
    name.is_empty()
        || (app.key.is_none()
            && (name.eq_ignore_ascii_case("clipboard")
                || name.eq_ignore_ascii_case("clipboard (unknown app)")))
        || (app.icon_png.is_none() && name.eq_ignore_ascii_case("clipboard"))
}

/// Returns `(display_source_name, 1..2 char monogram, RGB badge tint)` for an item's origin.
/// An item from another computer reads `"Firefox · Work Laptop"`.
pub fn source_badge_info(origin: &Origin) -> (String, String, (u8, u8, u8)) {
    if is_computer_origin(origin) {
        let local = Origin::pc(origin.app.clone());
        let device = origin.device.trim();
        let (app, mono, rgb) = source_badge_info(&local);
        return if is_neutral_clipboard_origin(&local) {
            (device.to_owned(), mono, rgb)
        } else {
            (format!("{app} · {device}"), mono, rgb)
        };
    }
    if is_neutral_clipboard_origin(origin) {
        return ("Clipboard".to_owned(), "Cl".to_owned(), (72, 72, 78));
    }

    if let Some(app) = origin.app.as_ref().filter(|_| origin.is_local()) {
        let name = app.name.trim();
        let (mono, rgb) = match name {
            "Figma" => ("Fg".to_owned(), (162, 89, 255)),
            "Visual Studio Code" => ("VS".to_owned(), (0, 122, 204)),
            "Windows Terminal" => (">_".to_owned(), (45, 45, 52)),
            "Firefox" => ("Fx".to_owned(), (255, 113, 57)),
            "Microsoft Edge" => ("Ed".to_owned(), (16, 132, 215)),
            "Snipping Tool" => ("Sn".to_owned(), (239, 68, 68)),
            "Outlook" => ("Ol".to_owned(), (0, 114, 198)),
            "Slack" => ("Sl".to_owned(), (74, 21, 75)),
            "Notepad" => ("Np".to_owned(), (71, 85, 105)),
            "Photoshop" => ("Ps".to_owned(), (0, 30, 54)),
            "Pinterest" => ("Pi".to_owned(), (230, 0, 35)),
            "File Explorer" => ("Ex".to_owned(), (234, 179, 8)),
            other => (monogram_from_name(other), hash_tint(other)),
        };
        return (name.to_owned(), mono, rgb);
    }

    if origin.is_local() {
        ("Clipboard".to_owned(), "Cl".to_owned(), (72, 72, 78))
    } else {
        let dev = origin.device.trim();
        (dev.to_owned(), monogram_from_name(dev), (10, 132, 255))
    }
}

fn monogram_from_name(name: &str) -> String {
    let mut parts = name.split_whitespace();
    let first = parts.next().unwrap_or("");
    let second = parts.next();
    let mut out = String::new();
    if let Some(c) = first.chars().next() {
        out.push(c.to_ascii_uppercase());
    }
    if let Some(s) = second {
        if let Some(c) = s.chars().next() {
            out.push(c.to_ascii_uppercase());
        }
    } else if let Some(c) = first.chars().nth(1) {
        out.push(c.to_ascii_lowercase());
    }
    if out.is_empty() {
        "?".to_owned()
    } else {
        out
    }
}

fn hash_tint(key: &str) -> (u8, u8, u8) {
    const PALETTE: [(u8, u8, u8); 8] = [
        (59, 130, 246),
        (139, 92, 246),
        (16, 185, 129),
        (245, 158, 11),
        (239, 68, 68),
        (236, 72, 153),
        (14, 165, 233),
        (99, 102, 241),
    ];
    let mut h: u32 = 2166136261;
    for b in key.bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(16777619);
    }
    PALETTE[(h as usize) % PALETTE.len()]
}

/// Map one or more selected shelf items into an OS [`DragPayload`] following SHELF_PLAN 2.2:
///
/// - `Kind::Image`, `Kind::Video`, `Kind::File` -> [`DragPayload::Files`] (real file paths)
/// - `Kind::Text`, `Kind::Link`, `Kind::Color` -> [`DragPayload::Text`] (plain text, never a file)
/// - Multi-selection (in the given order): text-like items are joined with `\n`, file-backed
///   items become one file list, and a mixed selection carries both ([`DragPayload::Mixed`]).
pub fn drag_payload_for_items(items: &[&Item]) -> Option<DragPayload> {
    if items.is_empty() || items.iter().any(|item| item.payload.is_pending()) {
        return None;
    }
    let files: Vec<PathBuf> = items
        .iter()
        .filter_map(|it| match (&it.kind, &it.payload) {
            (k, Payload::File { path, .. }) if k.is_file_backed() => Some(path.clone()),
            _ => None,
        })
        .collect();
    let texts: Vec<&str> = items
        .iter()
        .filter_map(|it| match it.kind {
            Kind::Text | Kind::Link | Kind::Color => it.payload.as_text(),
            _ => None,
        })
        .collect();
    match (files.is_empty(), texts.is_empty()) {
        (true, true) => None,
        (false, true) => Some(DragPayload::Files(files)),
        (true, false) => Some(DragPayload::Text(texts.join("\n"))),
        // A mixed multi-selection: both formats, so the drop target takes what it understands.
        (false, false) => Some(DragPayload::Mixed {
            files,
            text: texts.join("\n"),
        }),
    }
}

/// Generate a unique slug [`CategoryId`] for a newly added category name.
pub fn make_category_id(name: &str, existing: &[Category]) -> CategoryId {
    let mut slug = String::from("cat-");
    let mut last_dash = true;
    for ch in name.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash {
            slug.push('-');
            last_dash = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug == "cat" || slug.is_empty() {
        slug = "cat-custom".to_owned();
    }
    if !existing.iter().any(|c| c.id.as_str() == slug) {
        return CategoryId(slug);
    }
    for n in 2..1000 {
        let candidate = format!("{slug}-{n}");
        if !existing.iter().any(|c| c.id.as_str() == candidate) {
            return CategoryId(candidate);
        }
    }
    CategoryId(format!("{slug}-new"))
}

/// Compact display title for any item (used on cards, accessibility, and send-status text).
pub fn item_primary_text(item: &Item) -> String {
    match &item.payload {
        Payload::File { name, .. } | Payload::PendingFile { name, .. } => name.clone(),
        Payload::Text(s) => s.trim().to_owned(),
        Payload::Url(u) => item
            .link_meta
            .as_ref()
            .and_then(|m| m.title.clone())
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| extract_domain(u)),
        Payload::Hex(h) => h.clone(),
    }
}

/// Collapse whitespace (including newlines) to single spaces and cut `text` to at most
/// `max_chars` characters, ending in `…` when anything was dropped. Status lines use this as a
/// hard cap; Slint's pixel-based `overflow: elide` then trims further to the actual width.
pub fn elide_one_line(text: &str, max_chars: usize) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        return collapsed;
    }
    if max_chars == 0 {
        return String::new();
    }
    let kept: String = collapsed.chars().take(max_chars - 1).collect();
    format!("{}…", kept.trim_end())
}

#[cfg(test)]
mod elide_tests {
    use super::elide_one_line;

    #[test]
    fn short_text_is_unchanged() {
        assert_eq!(elide_one_line("Pixel 8", 24), "Pixel 8");
        assert_eq!(elide_one_line("", 24), "");
    }

    #[test]
    fn long_text_is_cut_with_ellipsis_within_the_cap() {
        let out = elide_one_line("A really very long device name from a phone", 20);
        assert_eq!(out, "A really very long…");
        assert!(out.chars().count() <= 20);
    }

    #[test]
    fn newlines_and_runs_of_space_collapse_to_one_line() {
        assert_eq!(
            elide_one_line("  connection\nrefused \t (os error 10061) ", 80),
            "connection refused (os error 10061)"
        );
    }

    #[test]
    fn multibyte_text_is_cut_on_char_boundaries() {
        let out = elide_one_line("Téléphone de Zoë 📱📱📱📱", 12);
        assert_eq!(out.chars().count(), 12);
        assert!(out.ends_with('…'));
        assert_eq!(elide_one_line("anything", 0), "");
        assert_eq!(elide_one_line("ab", 1), "…");
    }
}

/// File family for a card's glyph and accent (`Theme.file-color` in the UI). Takes the upper-case
/// extension from [`file_extension_badge`]; unknown or niche formats return `""` and get the
/// neutral page glyph with the extension written inside it.
pub fn file_family(ext: &str) -> &'static str {
    match ext {
        "PDF" => "pdf",
        "DOC" | "DOCX" | "DOCM" | "ODT" | "RTF" | "PAGES" | "WPD" => "doc",
        "XLS" | "XLSX" | "XLSM" | "XLSB" | "CSV" | "TSV" | "ODS" | "NUMBERS" => "sheet",
        "PPT" | "PPTX" | "PPTM" | "ODP" | "KEY" => "slides",
        "TXT" | "MD" | "MARKDOWN" | "LOG" | "NFO" | "TEX" | "ORG" | "RST" => "text",
        "MP3" | "WAV" | "FLAC" | "M4A" | "AAC" | "OGG" | "OPUS" | "WMA" | "AIFF" | "AIF"
        | "ALAC" | "MID" | "MIDI" => "audio",
        "MP4" | "MOV" | "MKV" | "AVI" | "WEBM" | "WMV" | "M4V" | "FLV" | "MPG" | "MPEG"
        | "3GP" => "video",
        "ZIP" | "RAR" | "7Z" | "TAR" | "GZ" | "TGZ" | "BZ2" | "XZ" | "ZST" | "CAB" | "ISO" => {
            "archive"
        }
        "PNG" | "JPG" | "JPEG" | "GIF" | "WEBP" | "BMP" | "TIF" | "TIFF" | "HEIC" | "HEIF"
        | "AVIF" | "SVG" | "PSD" | "AI" | "SKETCH" | "FIG" | "RAW" | "CR2" | "NEF" | "DNG"
        | "ICO" | "XCF" => "image",
        "RS" | "TS" | "TSX" | "JS" | "JSX" | "MJS" | "PY" | "JSON" | "TOML" | "YAML" | "YML"
        | "XML" | "HTML" | "HTM" | "CSS" | "SCSS" | "C" | "H" | "CPP" | "HPP" | "CC" | "CS"
        | "GO" | "JAVA" | "KT" | "KTS" | "SWIFT" | "RB" | "PHP" | "LUA" | "SH" | "BASH" | "PS1"
        | "SQL" | "SLINT" | "VUE" | "DART" | "ZIG" | "INI" | "CFG" | "GRADLE" | "LOCK" => "code",
        "EXE" | "MSI" | "MSIX" | "APPX" | "APK" | "AAB" | "DMG" | "PKG" | "DEB" | "RPM"
        | "APPIMAGE" | "BAT" | "CMD" | "COM" | "JAR" => "app",
        _ => "",
    }
}

/// Glyph that stands in for the source app when there is no app icon: `"clipboard"` for the
/// neutral PC clipboard, `"phone"` for a paired device, `""` for an app shown as a monogram.
pub fn source_glyph(origin: &Origin) -> &'static str {
    if is_computer_origin(origin) {
        source_glyph(&Origin::pc(origin.app.clone()))
    } else if origin.device != Origin::THIS_PC {
        "phone"
    } else if is_neutral_clipboard_origin(origin) {
        "clipboard"
    } else {
        ""
    }
}

/// `rgb(245, 163, 83)` (or `rgba(…, 0.502)` when translucent) for a colour card's second line.
pub fn rgb_label(rgba: (u8, u8, u8, u8)) -> String {
    let (r, g, b, a) = rgba;
    if a == 255 {
        format!("rgb({r}, {g}, {b})")
    } else {
        let alpha = format_css_alpha(a);
        format!("rgba({r}, {g}, {b}, {alpha})")
    }
}

/// Readable path for a link card without a preview: segments joined by ` / `, without the
/// query string or fragment, percent-escapes for spaces undone, and zero-width break points
/// after `-`, `_` and `.` inside long segments so word wrapping never has to cut mid-word.
/// Returns `""` for a bare host.
pub fn link_path_display(url: &str) -> String {
    let trimmed = url.trim();
    let without_scheme = trimmed
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(trimmed);
    let path = match without_scheme.find(['/', '?', '#']) {
        Some(i) if without_scheme[i..].starts_with('/') => &without_scheme[i..],
        _ => "",
    };
    let path = path.split(['?', '#']).next().unwrap_or("");
    let segments: Vec<String> = path
        .split('/')
        .filter(|s| !s.is_empty())
        .map(|seg| {
            let seg = seg.replace("%20", " ");
            if seg.chars().count() <= 16 {
                return seg;
            }
            let mut out = String::with_capacity(seg.len() + 8);
            for ch in seg.chars() {
                out.push(ch);
                if matches!(ch, '-' | '_' | '.') {
                    out.push('\u{200B}');
                }
            }
            out
        })
        .collect();
    segments.join(" / ")
}

#[cfg(test)]
mod card_format_tests {
    use super::*;

    #[test]
    fn card_contrast_accounts_for_midtones_and_transparency() {
        let coral = parse_hex_rgba("#E06D53").unwrap();
        let dark = (0, 0, 0);
        assert!(use_dark_text_on_card(coral, dark));
        assert!(!use_dark_text_on_color(coral, dark));
        let translucent = parse_hex_rgba("#E06D5380").unwrap();
        assert!(!use_dark_text_on_card(translucent, dark));
        assert!(use_dark_text_on_card(translucent, (255, 255, 255)));
    }

    #[test]
    fn popular_formats_map_to_families_and_niche_ones_fall_back() {
        assert_eq!(file_family("PDF"), "pdf");
        assert_eq!(file_family("DOCX"), "doc");
        assert_eq!(file_family("CSV"), "sheet");
        assert_eq!(file_family("PPTX"), "slides");
        assert_eq!(file_family("MD"), "text");
        assert_eq!(file_family("FLAC"), "audio");
        assert_eq!(file_family("MKV"), "video");
        assert_eq!(file_family("7Z"), "archive");
        assert_eq!(file_family("PSD"), "image");
        assert_eq!(file_family("RS"), "code");
        assert_eq!(file_family("MSI"), "app");
        assert_eq!(file_family("BLEND"), "");
        assert_eq!(file_family("FILE"), "");
        assert_eq!(file_family(&file_extension_badge("Budget.numbers")), "sheet");
        assert_eq!(file_extension_badge("dataset.parquet"), "PARQUET");
        assert_eq!(file_extension_badge("Report v2.final draft"), "FILE");
        assert_eq!(file_extension_badge("notes.verylongext"), "FILE");
        assert_eq!(file_extension_badge("café.été"), "ÉTÉ");
    }

    #[test]
    fn clipboard_and_devices_get_glyphs_apps_keep_monograms() {
        assert_eq!(source_glyph(&Origin::pc(None)), "clipboard");
        // Capture fallback stores a neutral SourceApp named "Clipboard" with key: None.
        let neutral_fallback = Origin::pc(Some(cloudwind_shelf_core::SourceApp {
            name: "Clipboard".into(),
            key: None,
            icon_png: None,
        }));
        assert_eq!(source_glyph(&neutral_fallback), "clipboard");
        assert_eq!(source_badge_info(&neutral_fallback).0, "Clipboard");
        // Case-insensitive / legacy / unknown-key variants also get the clipboard glyph.
        for origin in [
            Origin::pc(Some(cloudwind_shelf_core::SourceApp {
                name: "clipboard".into(),
                key: None,
                icon_png: None,
            })),
            Origin::pc(Some(cloudwind_shelf_core::SourceApp {
                name: "Clipboard".into(),
                key: Some("legacy".into()),
                icon_png: None,
            })),
            Origin::pc(Some(cloudwind_shelf_core::SourceApp {
                name: "Clipboard (unknown app)".into(),
                key: None,
                icon_png: None,
            })),
            Origin::pc(Some(cloudwind_shelf_core::SourceApp {
                name: "Unknown".into(),
                key: Some("clipboard:unknown".into()),
                icon_png: None,
            })),
            Origin::pc(Some(cloudwind_shelf_core::SourceApp {
                name: "   ".into(),
                key: None,
                icon_png: None,
            })),
        ] {
            assert_eq!(source_glyph(&origin), "clipboard", "{origin:?}");
        }
        let app = Origin::pc(Some(cloudwind_shelf_core::SourceApp {
            name: "Figma".into(),
            key: None,
            icon_png: None,
        }));
        assert_eq!(source_glyph(&app), "");
        let phone = Origin {
            grain_dictation_id: None,
            device: "Pixel 8".into(),
            desktop_peer: false,
            app: None,
        };
        assert_eq!(source_glyph(&phone), "phone");
        let computer = |name: &str| Origin {
            desktop_peer: true,
            app: Some(cloudwind_shelf_core::SourceApp {
                name: name.into(),
                key: None,
                icon_png: None,
            }),
            ..Origin::device("Work Laptop")
        };
        assert_eq!(source_badge_info(&computer("Firefox")).0, "Firefox · Work Laptop");
        assert_eq!(source_badge_info(&computer("Firefox")).1, "Fx");
        assert_eq!(source_glyph(&computer("Firefox")), "");
        assert_eq!(source_badge_info(&computer("Clipboard")).0, "Work Laptop");
        assert_eq!(source_glyph(&computer("Clipboard")), "clipboard");
    }

    #[test]
    fn link_paths_read_as_breadcrumbs() {
        assert_eq!(link_path_display("https://docs.rs/slint"), "slint");
        assert_eq!(link_path_display("https://example.com"), "");
        assert_eq!(link_path_display("https://example.com/?q=1"), "");
        assert_eq!(
            link_path_display("https://github.com/slint-ui/slint/blob/master/README.md?plain=1#L5"),
            "slint-ui / slint / blob / master / README.md"
        );
        let long = link_path_display("https://x.dev/why-continuous-corners-feel-softer");
        assert!(long.contains("why-\u{200B}continuous-\u{200B}"));
        assert_eq!(link_path_display("https://x.dev/My%20Notes"), "My Notes");
        assert_eq!(link_path_display("https://x.dev/C++/reference"), "C++ / reference");
    }

    #[test]
    fn rgb_labels() {
        assert_eq!(rgb_label((245, 163, 83, 255)), "rgb(245, 163, 83)");
        assert_eq!(rgb_label((0, 0, 0, 128)), "rgba(0, 0, 0, 0.502)");
    }
}

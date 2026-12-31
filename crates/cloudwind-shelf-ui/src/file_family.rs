//! Which glyph a file gets, on the cards of the Shelf and of the desktop app.

/// File family for a card's glyph and accent (`Theme.file-color` in the UI). Takes the upper-case
/// extension; unknown or niche formats return `""` and get the neutral page glyph.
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

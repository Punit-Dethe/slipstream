//! Pure text/colour helpers for Library cards and the detail panel (no Slint types).

/// "just now", "5 min ago", "3 hr ago", "Yesterday", "4 days ago", "3 wk ago", "5 mo ago".
pub fn relative_time(created_at: u64, now: u64) -> String {
    let s = now.saturating_sub(created_at);
    match s {
        0..=59 => "just now".into(),
        60..=3_599 => format!("{} min ago", s / 60),
        3_600..=86_399 => format!("{} hr ago", s / 3_600),
        86_400..=172_799 => "Yesterday".into(),
        172_800..=1_209_599 => format!("{} days ago", s / 86_400),
        1_209_600..=5_183_999 => format!("{} wk ago", s / 604_800),
        _ if s < 31_536_000 => format!("{} mo ago", s / 2_592_000),
        _ => format!("{} yr ago", s / 31_536_000),
    }
}

/// "512 B", "3.5 KB", "178 KB", "3.5 MB", "1.2 GB" (1024-based).
pub fn size(bytes: u64) -> String {
    const K: f64 = 1024.0;
    let b = bytes as f64;
    let (v, unit) = if bytes < 1024 {
        return format!("{bytes} B");
    } else if b < K * K {
        (b / K, "KB")
    } else if b < K * K * K {
        (b / (K * K), "MB")
    } else {
        (b / (K * K * K), "GB")
    };
    if v >= 100.0 {
        format!("{v:.0} {unit}")
    } else {
        format!("{v:.1} {unit}")
    }
}

/// Quick Send time left: "45 min left", "5 hr left", "2 days left", "expiring".
pub fn ttl_left(expires_at: u64, now: u64) -> String {
    let rem = expires_at.saturating_sub(now);
    match rem {
        0 => "expiring".into(),
        1..=3_599 => format!("{} min left", rem.div_ceil(60)),
        3_600..=172_799 => format!("{} hr left", rem / 3_600),
        _ => format!("{} days left", rem / 86_400),
    }
}

/// Parse `#RGB`, `#RRGGBB` or `#RRGGBBAA` into RGBA.
pub fn parse_hex(hex: &str) -> Option<(u8, u8, u8, u8)> {
    let h = hex.trim().trim_start_matches('#');
    let byte = |i: usize| u8::from_str_radix(h.get(i..i + 2)?, 16).ok();
    match h.len() {
        3 => {
            let n = |i: usize| u8::from_str_radix(h.get(i..i + 1)?, 16).ok().map(|v| v * 17);
            Some((n(0)?, n(1)?, n(2)?, 255))
        }
        6 => Some((byte(0)?, byte(2)?, byte(4)?, 255)),
        8 => Some((byte(0)?, byte(2)?, byte(4)?, byte(6)?)),
        _ => None,
    }
}

/// The colour of a collection as a mark in the sidebar. The Shelf's own colours are dark glass,
/// too dark for a dot: they get lighter and keep their hue.
pub fn collection_mark(hex: &str) -> Option<(u8, u8, u8)> {
    let (r, g, b, _) = parse_hex(hex)?;
    let [r1, g1, b1] = [r, g, b].map(|v| f32::from(v) / 255.0);
    let (max, min) = (r1.max(g1).max(b1), r1.min(g1).min(b1));
    let light = (max + min) / 2.0;
    if light > 0.36 {
        return Some((r, g, b));
    }
    let span = max - min;
    let saturation = if span == 0.0 { 0.0 } else { (span / (max + min) * 1.4).min(0.5) };
    let hue = if span == 0.0 {
        0.0
    } else if max == r1 {
        ((g1 - b1) / span).rem_euclid(6.0)
    } else if max == g1 {
        (b1 - r1) / span + 2.0
    } else {
        (r1 - g1) / span + 4.0
    };
    const LIGHT: f32 = 0.52;
    let c = (1.0 - (2.0 * LIGHT - 1.0).abs()) * saturation;
    let x = c * (1.0 - (hue % 2.0 - 1.0).abs());
    let (r, g, b) = match hue as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let to = |v: f32| ((v + LIGHT - c / 2.0) * 255.0).round() as u8;
    Some((to(r), to(g), to(b)))
}

/// Dark text reads better on this colour (composited over black).
pub fn dark_text_on(rgba: (u8, u8, u8, u8)) -> bool {
    let a = rgba.3 as f32 / 255.0;
    let lin = |c: u8| {
        let c = c as f32 / 255.0 * a;
        if c <= 0.039_28 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(rgba.0) + 0.7152 * lin(rgba.1) + 0.0722 * lin(rgba.2) > 0.30
}

/// Host part of a URL without `www.`.
pub fn domain(url: &str) -> String {
    let rest = url.trim().split_once("://").map_or(url.trim(), |(_, r)| r);
    let host = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
    host.trim_start_matches("www.").to_owned()
}

/// Upper-case extension for the file pill ("PDF"), "FILE" when there is none.
pub fn extension(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() && ext.len() <= 5 => ext.to_ascii_uppercase(),
        _ => "FILE".into(),
    }
}

pub fn extension_rgb(ext: &str) -> (u8, u8, u8) {
    match ext {
        "PDF" => (220, 38, 38),
        "XLS" | "XLSX" | "CSV" => (22, 163, 74),
        "DOC" | "DOCX" | "TXT" | "MD" | "RTF" => (37, 99, 235),
        "PPT" | "PPTX" | "KEY" => (234, 88, 12),
        "ZIP" | "7Z" | "TAR" | "GZ" | "RAR" => (217, 119, 6),
        "M4A" | "MP3" | "WAV" | "FLAC" | "OGG" => (147, 51, 234),
        "RS" | "TS" | "JS" | "PY" | "JSON" | "TOML" | "HTML" | "CSS" => (14, 165, 233),
        "EXE" | "MSI" | "APK" => (100, 116, 139),
        _ => (71, 85, 105),
    }
}

/// Monogram and badge colour for a source app or device name.
pub fn badge(name: &str) -> (String, (u8, u8, u8)) {
    // Letters and digits only, so "Phone (Pixel 8)" reads "PP", not "P(".
    let mut words = name
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty());
    let first = words.next().unwrap_or("");
    let mut mono = String::new();
    if let Some(c) = first.chars().next() {
        mono.extend(c.to_uppercase());
    }
    match words.next().and_then(|w| w.chars().next()) {
        Some(c) => mono.extend(c.to_uppercase()),
        None => {
            if let Some(c) = first.chars().nth(1) {
                mono.extend(c.to_lowercase());
            }
        }
    }
    if mono.is_empty() {
        mono.push('?');
    }
    const PALETTE: [(u8, u8, u8); 8] = [
        (59, 130, 246), (139, 92, 246), (16, 185, 129), (245, 158, 11),
        (239, 68, 68), (236, 72, 153), (14, 165, 233), (99, 102, 241),
    ];
    let mut h: u32 = 2_166_136_261;
    for b in name.bytes() {
        h = (h ^ b as u32).wrapping_mul(16_777_619);
    }
    (mono, PALETTE[h as usize % PALETTE.len()])
}

/// Card preview of a text: drop leading blank lines, cap the length.
pub fn preview(text: &str, max_chars: usize) -> String {
    let start = text.find(|c: char| !c.is_whitespace()).map_or(text.len(), |i| text[..i].rfind('\n').map_or(0, |n| n + 1));
    let t = text[start..].trim_end();
    match t.char_indices().nth(max_chars) {
        Some((i, _)) => format!("{}…", &t[..i]),
        None => t.to_owned(),
    }
}

/// "2026-12-04 22:14" in local time.
pub fn local_datetime(unix: u64) -> String {
    let (y, mo, d, h, mi) = local_parts(unix);
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    format!("{} {d}, {y} at {h:02}:{mi:02}", MONTHS[(mo as usize).clamp(1, 12) - 1])
}

#[cfg(windows)]
fn local_parts(unix: u64) -> (u32, u32, u32, u32, u32) {
    use windows_sys::Win32::{
        Foundation::{FILETIME, SYSTEMTIME},
        System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime},
    };
    let ticks = (unix + 11_644_473_600) * 10_000_000;
    let ft = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    // SAFETY: plain out-parameter Win32 calls on stack values.
    unsafe {
        let mut utc: SYSTEMTIME = std::mem::zeroed();
        let mut local: SYSTEMTIME = std::mem::zeroed();
        if FileTimeToSystemTime(&ft, &mut utc) != 0
            && SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) != 0
        {
            return (local.wYear as u32, local.wMonth as u32, local.wDay as u32, local.wHour as u32, local.wMinute as u32);
        }
    }
    utc_parts(unix)
}

#[cfg(not(windows))]
fn local_parts(unix: u64) -> (u32, u32, u32, u32, u32) {
    let time = unix as libc::time_t;
    // SAFETY: plain out-parameter call on a stack value.
    unsafe {
        let mut local: libc::tm = std::mem::zeroed();
        if !libc::localtime_r(&time, &mut local).is_null() {
            return (local.tm_year as u32 + 1900, local.tm_mon as u32 + 1, local.tm_mday as u32, local.tm_hour as u32, local.tm_min as u32);
        }
    }
    utc_parts(unix)
}

/// Civil date from Unix seconds (UTC), Howard Hinnant's algorithm.
fn utc_parts(unix: u64) -> (u32, u32, u32, u32, u32) {
    let days = (unix / 86_400) as i64;
    let secs = unix % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y as u32, m as u32, d as u32, (secs / 3_600) as u32, (secs % 3_600 / 60) as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        assert_eq!(relative_time(100, 130), "just now");
        assert_eq!(relative_time(0, 3_700), "1 hr ago");
        assert_eq!(relative_time(0, 90_000), "Yesterday");
        assert_eq!(size(512), "512 B");
        assert_eq!(size(3_670_016), "3.5 MB");
        assert_eq!(ttl_left(100, 40), "1 min left");
        assert_eq!(ttl_left(100 + 7_200, 100), "2 hr left");
        assert_eq!(parse_hex("#FF8000"), Some((255, 128, 0, 255)));
        assert_eq!(parse_hex("#f00"), Some((255, 0, 0, 255)));
        assert_eq!(parse_hex("nope"), None);
        assert!(dark_text_on((255, 255, 0, 255)));
        assert!(!dark_text_on((0, 0, 128, 255)));
        assert_eq!(collection_mark("#E06D53"), Some((224, 109, 83)));
        let (r, g, b) = collection_mark("#1A2B45").unwrap();
        assert!(b > g && g > r && b > 150, "navy stays blue: {r} {g} {b}");
        let (r, g, b) = collection_mark("#3E1D24").unwrap();
        assert!(r > b && b > g && r > 150, "wine stays red: {r} {g} {b}");
        assert_eq!(collection_mark("red"), None);
        assert_eq!(domain("https://www.example.com/a?b"), "example.com");
        assert_eq!(extension("report.final.pdf"), "PDF");
        assert_eq!(extension("Makefile"), "FILE");
        assert_eq!(badge("Visual Studio Code").0, "VS");
        assert_eq!(badge("Notepad").0, "No");
        assert_eq!(badge("Phone (Test Phone)").0, "PT");
        assert_eq!(badge("(+)").0, "?");
        assert_eq!(preview("\n\n  hello\nworld  \n", 100), "  hello\nworld");
        assert_eq!(preview("abcdef", 3), "abc…");
        assert_eq!(utc_parts(1_800_000_000), (2027, 1, 15, 8, 0));
    }
}

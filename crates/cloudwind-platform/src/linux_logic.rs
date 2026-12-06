use crate::{Edge, EdgeCapabilities, Rect};

pub(crate) fn prefer_wayland(session: Option<&str>, wayland_available: bool) -> bool {
    match session {
        Some("wayland") => true,
        Some("x11") => false,
        _ => wayland_available,
    }
}

pub(crate) fn output_work_area(output: Rect, desktop: Option<&[u32]>) -> (Rect, EdgeCapabilities) {
    let Some([x, y, width, height]) = desktop else {
        return (output, EdgeCapabilities::ALL);
    };
    let desktop = Rect::new(*x as i32, *y as i32, *width, *height);
    let left = output.x.max(desktop.x);
    let top = output.y.max(desktop.y);
    let right = output.right().min(desktop.right());
    let bottom = output.bottom().min(desktop.bottom());
    if right <= i64::from(left) || bottom <= i64::from(top) {
        return (output, EdgeCapabilities::NONE);
    }
    let work = Rect::new(
        left,
        top,
        (right - i64::from(left)) as u32,
        (bottom - i64::from(top)) as u32,
    );
    let mut edges = EdgeCapabilities::NONE;
    for (same, edge) in [
        (work.y == output.y, Edge::Top),
        (work.bottom() == output.bottom(), Edge::Bottom),
        (work.x == output.x, Edge::Left),
        (work.right() == output.right(), Edge::Right),
    ] {
        if same {
            edges = edges.with(edge);
        }
    }
    (work, edges)
}

pub(crate) fn preferred_target<T: Copy + Eq>(offered: &[T], preferences: &[T]) -> Option<T> {
    preferences
        .iter()
        .copied()
        .find(|target| offered.contains(target))
}

pub(crate) fn encode_file_uri(path: &[u8]) -> String {
    let mut uri = String::from("file://");
    for &byte in path {
        if byte.is_ascii_alphanumeric() || b"/-_.~".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            use std::fmt::Write;
            let _ = write!(uri, "%{byte:02X}");
        }
    }
    uri
}

pub(crate) fn decode_file_uri_list(list: &[u8]) -> Vec<Vec<u8>> {
    list.split(|byte| *byte == b'\n')
        .filter_map(|line| {
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            let mut path = line.strip_prefix(b"file://")?;
            if let Some(local) = path.strip_prefix(b"localhost") {
                path = local;
            }
            if !path.starts_with(b"/") {
                return None;
            }
            let mut decoded = Vec::with_capacity(path.len());
            while let Some((&byte, rest)) = path.split_first() {
                if byte == b'%' {
                    let hex = std::str::from_utf8(rest.get(..2)?).ok()?;
                    decoded.push(u8::from_str_radix(hex, 16).ok()?);
                    path = &rest[2..];
                } else {
                    decoded.push(byte);
                    path = rest;
                }
            }
            (!decoded.contains(&0)).then_some(decoded)
        })
        .collect()
}

/// Parse Nautilus / GNOME Files `x-special/gnome-copied-files` payload:
/// line 1 is `"copy"` or `"cut"`, followed by `\n`-separated `file://` URIs.
pub(crate) fn decode_gnome_copied_files(payload: &[u8]) -> Vec<Vec<u8>> {
    let mut lines = payload.splitn(2, |&b| b == b'\n');
    let Some(first) = lines.next() else {
        return Vec::new();
    };
    let action = first.strip_suffix(b"\r").unwrap_or(first);
    if action != b"copy" && action != b"cut" {
        return Vec::new();
    }
    let Some(rest) = lines.next() else {
        return Vec::new();
    };
    decode_file_uri_list(rest)
}

/// Encode absolute file paths into `x-special/gnome-copied-files` (`copy\nfile://...`).
pub(crate) fn encode_gnome_copied_files(paths: &[&[u8]]) -> Vec<u8> {
    let mut out = String::from("copy");
    for path in paths {
        out.push('\n');
        out.push_str(&encode_file_uri(path));
    }
    out.into_bytes()
}

/// Decode `text/html` clipboard bytes, handling UTF-8 (with optional BOM) and UTF-16LE/BE
/// with BOM (produced by Firefox and some Electron/Wine apps on Linux).
pub(crate) fn decode_html_bytes(bytes: &[u8]) -> Option<String> {
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        if rest.len() % 2 != 0 {
            return None;
        }
        let units: Vec<u16> = rest
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let mut s = String::from_utf16(&units).ok()?;
        while s.ends_with('\0') {
            s.pop();
        }
        return Some(s);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        if rest.len() % 2 != 0 {
            return None;
        }
        let units: Vec<u16> = rest
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        let mut s = String::from_utf16(&units).ok()?;
        while s.ends_with('\0') {
            s.pop();
        }
        return Some(s);
    }
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let bytes = bytes.strip_suffix(&[0]).unwrap_or(bytes);
    std::str::from_utf8(bytes).ok().map(str::to_owned)
}

/// Whether a MIME type marks a selection that must never be captured (own writes,
/// password managers, or Grain transient clipboard restores).
pub(crate) fn is_excluded_mime(mime: &str) -> bool {
    matches!(
        mime,
        "application/x-slipstream-selection"
            | "x-kde-passwordManagerHint"
            | "application/x-keepassxc"
            | "application/x-grain-transient-v1"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_type_takes_precedence_over_nested_displays() {
        assert!(!prefer_wayland(Some("x11"), true));
        assert!(prefer_wayland(Some("wayland"), false));
        assert!(prefer_wayland(None, true));
        assert!(!prefer_wayland(None, false));
    }

    #[test]
    fn reserved_edges_fall_back_in_shared_order() {
        let (work, edges) =
            output_work_area(Rect::new(0, 0, 1920, 1080), Some(&[0, 32, 1920, 1048]));
        assert_eq!(work, Rect::new(0, 32, 1920, 1048));
        assert!(!edges.allows(Edge::Top));
        assert_eq!(edges.resolve(Edge::Top), Some(Edge::Bottom));
    }

    #[test]
    fn uses_preference_order_and_accepts_empty_offers() {
        assert_eq!(preferred_target(&[1, 3, 2], &[3, 2]), Some(3));
        assert_eq!(preferred_target::<u32>(&[], &[2]), None);
    }

    #[test]
    fn file_uris_round_trip_raw_paths_and_ignore_remote_or_invalid_entries() {
        let path = b"/tmp/a #+%\xff";
        let list = format!(
            "# comment\r\n{}\r\nfile://remote/tmp/a\nfile://localhost/tmp/b\nfile:///tmp/%00",
            encode_file_uri(path)
        );
        assert_eq!(
            decode_file_uri_list(list.as_bytes()),
            vec![path.to_vec(), b"/tmp/b".to_vec()]
        );
    }

    #[test]
    fn gnome_copied_files_round_trips_copy_and_parses_cut() {
        let encoded = encode_gnome_copied_files(&[b"/home/alice/my doc.pdf", b"/tmp/a#1.png"]);
        assert_eq!(
            String::from_utf8(encoded.clone()).unwrap(),
            "copy\nfile:///home/alice/my%20doc.pdf\nfile:///tmp/a%231.png"
        );
        assert_eq!(
            decode_gnome_copied_files(&encoded),
            vec![b"/home/alice/my doc.pdf".to_vec(), b"/tmp/a#1.png".to_vec()]
        );
        assert_eq!(
            decode_gnome_copied_files(b"cut\r\nfile:///tmp/moved.txt\r\n"),
            vec![b"/tmp/moved.txt".to_vec()]
        );
        assert!(decode_gnome_copied_files(b"unknown\nfile:///tmp/a").is_empty());
    }

    #[test]
    fn decodes_utf8_and_utf16_bom_html_payloads() {
        assert_eq!(decode_html_bytes(b"<b>hi</b>").as_deref(), Some("<b>hi</b>"));
        assert_eq!(
            decode_html_bytes(b"\xEF\xBB\xBF<p>caf\xC3\xA9</p>").as_deref(),
            Some("<p>café</p>")
        );
        let mut utf16le = vec![0xFF, 0xFE];
        for u in "<p>hi</p>".encode_utf16() {
            utf16le.extend_from_slice(&u.to_le_bytes());
        }
        assert_eq!(decode_html_bytes(&utf16le).as_deref(), Some("<p>hi</p>"));
        let mut utf16be = vec![0xFE, 0xFF];
        for u in "<i>ok</i>".encode_utf16() {
            utf16be.extend_from_slice(&u.to_be_bytes());
        }
        assert_eq!(decode_html_bytes(&utf16be).as_deref(), Some("<i>ok</i>"));
    }

    #[test]
    fn excluded_mime_covers_own_passwords_and_grain_transient() {
        assert!(is_excluded_mime("application/x-slipstream-selection"));
        assert!(is_excluded_mime("x-kde-passwordManagerHint"));
        assert!(is_excluded_mime("application/x-keepassxc"));
        assert!(is_excluded_mime("application/x-grain-transient-v1"));
        assert!(!is_excluded_mime("application/x-grain-dictation-v1"));
        assert!(!is_excluded_mime("text/plain;charset=utf-8"));
    }
}

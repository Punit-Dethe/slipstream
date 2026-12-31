use crate::{Edge, Rect};

pub(crate) fn prefer_wayland(session: Option<&str>, wayland_available: bool) -> bool {
    match session {
        Some("wayland") => true,
        Some("x11") => false,
        _ => wayland_available,
    }
}

fn overlap(a: Rect, b: Rect) -> Option<Rect> {
    let x = a.x.max(b.x);
    let y = a.y.max(b.y);
    let width = a.right().min(b.right()) - i64::from(x);
    let height = a.bottom().min(b.bottom()) - i64::from(y);
    (width > 0 && height > 0).then(|| Rect::new(x, y, width as u32, height as u32))
}

/// The part of `output` that panels and docks leave free. `areas` are the x, y, width, height
/// quadruples of `_GTK_WORKAREAS_D<n>` (one per monitor) or `_NET_WORKAREA` (one for the whole
/// desktop). Without a usable one it is the whole output.
pub(crate) fn output_work_area(output: Rect, areas: &[u32]) -> Rect {
    areas
        .chunks_exact(4)
        .filter_map(|area| {
            overlap(output, Rect::new(area[0] as i32, area[1] as i32, area[2], area[3]))
        })
        .max_by_key(|area| u64::from(area.width) * u64::from(area.height))
        .unwrap_or(output)
}

/// Where a shelf on `edge` is mounted. At the top it covers a panel and is centred on the screen,
/// as it covers the menu bar on a Mac. On the other edges it stands next to a panel or dock.
pub(crate) fn dock_area(monitor: Rect, work: Rect, edge: Edge) -> Rect {
    if edge == Edge::Top {
        let height = (work.bottom() - i64::from(monitor.y)).max(0) as u32;
        Rect::new(monitor.x, monitor.y, monitor.width, height)
    } else {
        work
    }
}

/// The invisible strip that feels the pointer at the shelf's edge on a Wayland desktop. It is as
/// long as the hover band and one pixel deep (two next to a panel), because it takes the clicks
/// on those pixels. On an enlarged screen the pointer moves in larger steps and stops before the
/// last pixels.
pub(crate) fn edge_strip_rect(band: Rect, edge: Edge, physical: bool, scale: f32) -> Rect {
    let step = scale.clamp(1.0, 4.0).ceil() as u32;
    let depth = if physical { step } else { 2 * step };
    match edge {
        Edge::Top => Rect::new(band.x, band.y, band.width, depth),
        Edge::Bottom => Rect::new(
            band.x,
            (band.bottom() - i64::from(depth)) as i32,
            band.width,
            depth,
        ),
        Edge::Left => Rect::new(band.x, band.y, depth, band.height),
        Edge::Right => Rect::new(
            (band.right() - i64::from(depth)) as i32,
            band.y,
            depth,
            band.height,
        ),
    }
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

/// Whether `text` only repeats the copied `files`: one path or `file://` address per line.
pub(crate) fn text_names_files(text: &str, files: &[std::path::PathBuf]) -> bool {
    let mut lines = text.lines().map(str::trim_end).filter(|line| !line.is_empty()).peekable();
    !files.is_empty()
        && lines.peek().is_some()
        && lines.all(|line| {
            let decoded = decode_file_uri_list(line.as_bytes()).pop();
            let decoded = decoded.as_deref().map(String::from_utf8_lossy);
            files.iter().any(|file| {
                let path = file.to_string_lossy();
                path == line || decoded.as_deref() == Some(&*path)
            })
        })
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

/// Parse `Xft.dpi` from the X11 root window `RESOURCE_MANAGER` property string.
pub(crate) fn parse_xft_dpi(resource_manager: &str) -> Option<f32> {
    let mut found = None;
    for line in resource_manager.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('!') || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        if key == "Xft.dpi" || key == "*.dpi" || key == "*dpi" {
            if let Ok(dpi) = value.trim().parse::<f32>() {
                if dpi.is_finite() && dpi >= 24.0 && dpi <= 960.0 {
                    // Prefer an explicit `Xft.dpi` entry over wildcards.
                    if key == "Xft.dpi" {
                        return Some(dpi);
                    }
                    found = Some(dpi);
                }
            }
        }
    }
    found
}

fn parse_positive_scale(raw: &str) -> Option<f32> {
    let v = raw.trim().parse::<f32>().ok()?;
    (v.is_finite() && (0.25..=10.0).contains(&v)).then_some(v)
}

/// Resolve the effective X11 DPI scale factor using the same precedence as winit 0.30 plus a
/// `GDK_SCALE` fallback when neither `WINIT_X11_SCALE_FACTOR` nor `Xft.dpi` is configured.
pub(crate) fn resolve_x11_scale(
    winit_env: Option<&str>,
    xft_dpi: Option<f32>,
    gdk_scale: Option<&str>,
) -> f32 {
    if let Some(raw) = winit_env.map(str::trim).filter(|s| !s.is_empty()) {
        if !raw.eq_ignore_ascii_case("randr") {
            if let Some(scale) = parse_positive_scale(raw) {
                return scale;
            }
        }
    }
    if let Some(dpi) = xft_dpi.filter(|dpi| dpi.is_finite() && *dpi >= 24.0 && *dpi <= 960.0) {
        return (dpi / 96.0).clamp(0.25, 10.0);
    }
    if let Some(scale) = gdk_scale.and_then(parse_positive_scale) {
        return scale;
    }
    1.0
}

/// Return a scale factor to propagate to `WINIT_X11_SCALE_FACTOR` when a user configured
/// `GDK_SCALE` on X11 without `Xft.dpi` or `WINIT_X11_SCALE_FACTOR` (winit 0.30 ignores
/// `GDK_SCALE` natively). Returns `None` if `WINIT_X11_SCALE_FACTOR` or `Xft.dpi` is already set
/// so GNOME/XFCE setups that export both `Xft.dpi: 192` and `GDK_SCALE=2` are never double-scaled.
pub(crate) fn gdk_scale_fallback_for_winit(
    winit_env: Option<&str>,
    xft_dpi: Option<f32>,
    gdk_scale: Option<&str>,
) -> Option<f32> {
    if winit_env.map(str::trim).is_some_and(|s| !s.is_empty()) {
        return None;
    }
    if xft_dpi.is_some_and(|dpi| dpi.is_finite() && dpi > 0.0) {
        return None;
    }
    gdk_scale
        .and_then(parse_positive_scale)
        .filter(|scale| (*scale - 1.0).abs() > f32::EPSILON)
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
    fn edge_strip_is_as_deep_as_a_step_of_the_pointer() {
        let band = Rect::new(100, 1700, 600, 100);
        let strip = |physical, scale| edge_strip_rect(band, Edge::Bottom, physical, scale);
        assert_eq!(strip(true, 1.0), Rect::new(100, 1799, 600, 1));
        assert_eq!(strip(true, 1.5), Rect::new(100, 1798, 600, 2));
        assert_eq!(strip(false, 2.0), Rect::new(100, 1796, 600, 4));
    }

    #[test]
    fn text_that_repeats_the_files_is_recognised() {
        let files = [std::path::PathBuf::from("/h/a b.txt"), std::path::PathBuf::from("/h/ü.png")];
        assert!(text_names_files("/h/a b.txt\n/h/ü.png", &files));
        assert!(text_names_files("file:///h/a%20b.txt\r\nfile:///h/%C3%BC.png\r\n", &files));
        assert!(!text_names_files("see /h/a b.txt", &files));
        assert!(!text_names_files("/h/a b.txt\nnotes", &files));
        assert!(!text_names_files("", &files));
        assert!(!text_names_files("/h/a b.txt", &[]));
    }

    #[test]
    fn session_type_takes_precedence_over_nested_displays() {
        assert!(!prefer_wayland(Some("x11"), true));
        assert!(prefer_wayland(Some("wayland"), false));
        assert!(prefer_wayland(None, true));
        assert!(!prefer_wayland(None, false));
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

    #[test]
    fn work_area_is_the_free_part_of_this_monitor() {
        let left = Rect::new(0, 0, 1920, 1080);
        let right = Rect::new(1920, 0, 2560, 1440);
        assert_eq!(output_work_area(left, &[]), left);
        assert_eq!(output_work_area(left, &[0, 0, 0, 0]), left);
        // One area for the whole desktop.
        assert_eq!(
            output_work_area(left, &[0, 32, 1920, 1048]),
            Rect::new(0, 32, 1920, 1048)
        );
        // GNOME gives one per monitor: only the first has the top bar and the dock.
        let areas = [66, 32, 1854, 1048, 1920, 0, 2560, 1440];
        assert_eq!(output_work_area(left, &areas), Rect::new(66, 32, 1854, 1048));
        assert_eq!(output_work_area(right, &areas), right);
    }

    #[test]
    fn a_top_shelf_covers_the_panel_and_the_others_stand_next_to_it() {
        let monitor = Rect::new(1920, 0, 1920, 1080);
        let work = Rect::new(1986, 32, 1854, 1000);
        assert_eq!(dock_area(monitor, work, Edge::Top), Rect::new(1920, 0, 1920, 1032));
        for edge in [Edge::Bottom, Edge::Left, Edge::Right] {
            assert_eq!(dock_area(monitor, work, edge), work);
        }
    }

    #[test]
    fn the_strip_lies_on_the_outermost_pixels() {
        let strip = |band, edge, physical| edge_strip_rect(band, edge, physical, 1.0);
        assert_eq!(strip(Rect::new(810, 0, 300, 3), Edge::Top, true), Rect::new(810, 0, 300, 1));
        assert_eq!(
            strip(Rect::new(810, 1077, 300, 3), Edge::Bottom, true),
            Rect::new(810, 1079, 300, 1)
        );
        assert_eq!(strip(Rect::new(66, 300, 8, 300), Edge::Left, false), Rect::new(66, 300, 2, 300));
        assert_eq!(
            strip(Rect::new(1917, 300, 3, 300), Edge::Right, true),
            Rect::new(1919, 300, 1, 300)
        );
    }

    #[test]
    fn parses_xft_dpi_and_resolves_x11_scale_precedence() {
        let rm = "! comment\nXcursor.size:\t24\nXft.dpi:\t144\nXft.antialias:\t1\n";
        assert_eq!(parse_xft_dpi(rm), Some(144.0));
        assert_eq!(parse_xft_dpi("Xft.dpi: 192.0\n"), Some(192.0));
        assert_eq!(parse_xft_dpi("Xft.dpi: bogus\n"), None);
        assert_eq!(parse_xft_dpi(""), None);

        // Precedence: WINIT_X11_SCALE_FACTOR > Xft.dpi > GDK_SCALE > 1.0.
        assert_eq!(resolve_x11_scale(Some("1.75"), Some(144.0), Some("2")), 1.75);
        assert_eq!(resolve_x11_scale(None, Some(120.0), Some("2")), 1.25);
        assert_eq!(resolve_x11_scale(None, Some(144.0), Some("2")), 1.5);
        assert_eq!(resolve_x11_scale(None, Some(192.0), Some("2")), 2.0);
        assert_eq!(resolve_x11_scale(None, None, Some("2")), 2.0);
        assert_eq!(resolve_x11_scale(None, None, None), 1.0);
        assert_eq!(resolve_x11_scale(Some("randr"), Some(144.0), None), 1.5);

        // GDK_SCALE bridge only fires when WINIT_X11_SCALE_FACTOR and Xft.dpi are absent.
        assert_eq!(gdk_scale_fallback_for_winit(None, None, Some("2")), Some(2.0));
        assert_eq!(gdk_scale_fallback_for_winit(None, None, Some("1")), None);
        assert_eq!(gdk_scale_fallback_for_winit(None, Some(192.0), Some("2")), None);
        assert_eq!(gdk_scale_fallback_for_winit(Some("1.5"), None, Some("2")), None);
    }
}

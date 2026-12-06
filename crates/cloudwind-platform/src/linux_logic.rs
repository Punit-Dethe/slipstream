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
}

const MAX_GRAIN_MARKER_BYTES: usize = 1023;

pub(crate) fn parse_grain_marker(bytes: &[u8]) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Marker {
        v: u32,
        id: String,
        #[serde(rename = "ts")]
        _finished_at_ms: u64,
    }

    // GlobalSize can include zero padding beyond the producer's requested allocation.
    let end = bytes.iter().rposition(|&byte| byte != 0)? + 1;
    if end > MAX_GRAIN_MARKER_BYTES {
        return None;
    }
    let mut marker: Marker = serde_json::from_slice(&bytes[..end]).ok()?;
    let id = marker.id.as_bytes();
    let valid_uuid = id.len() == 36
        && id.iter().enumerate().all(|(i, byte)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                *byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        });
    if marker.v != 1 || !valid_uuid {
        return None;
    }
    marker.id.make_ascii_lowercase();
    Some(marker.id)
}

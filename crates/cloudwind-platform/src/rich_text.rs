//! Pure, OS-free helpers for rich clipboard formats (`CF_HTML`, `CF_RTF`) and size bounds.

/// Maximum byte length captured per rich format (`html` or `rtf`) so giant Word/browser copies
/// never bloat SQLite or clipboard queues (2 MiB).
pub const MAX_RICH_FORMAT_BYTES: usize = 2 * 1024 * 1024;

const START_FRAGMENT_MARKER: &[u8] = b"<!--StartFragment-->";
const END_FRAGMENT_MARKER: &[u8] = b"<!--EndFragment-->";
const HTML_PREFIX: &[u8] = b"<html><body><!--StartFragment-->";
const HTML_SUFFIX: &[u8] = b"<!--EndFragment--></body></html>";

/// Length of the 5-line CF_HTML header with 10-digit zero-padded offsets:
/// `Version:0.9\r\n` (13) + `StartHTML:0000000000\r\n` (22) + `EndHTML:0000000000\r\n` (20)
/// + `StartFragment:0000000000\r\n` (26) + `EndFragment:0000000000\r\n` (24) = 105 bytes.
const CF_HTML_HEADER_LEN: usize = 105;

/// Trim any trailing NUL bytes from a raw Win32 clipboard buffer.
pub fn trim_trailing_nuls(mut bytes: &[u8]) -> &[u8] {
    while let Some(&0) = bytes.last() {
        bytes = &bytes[..bytes.len() - 1];
    }
    bytes
}

/// Format an HTML payload into a NUL-terminated Windows `CF_HTML` (`HTML Format`) buffer.
///
/// - If `raw` already begins with a valid `CF_HTML` header (`Version:` with valid in-bounds
///   `StartHTML`/`EndHTML`/`StartFragment`/`EndFragment` byte offsets), it is preserved verbatim
///   with a single trailing NUL byte.
/// - If `raw` is an unframed HTML document containing `<!--StartFragment-->` and
///   `<!--EndFragment-->`, a valid `CF_HTML` header is prepended with exact byte offsets.
/// - Otherwise `raw` is wrapped in `<html><body><!--StartFragment-->...<!--EndFragment--></body></html>`
///   with a valid `CF_HTML` header.
pub fn format_cf_html(raw: &[u8]) -> Vec<u8> {
    let trimmed = trim_trailing_nuls(raw);
    if is_valid_cf_html(trimmed) {
        let mut out = Vec::with_capacity(trimmed.len() + 1);
        out.extend_from_slice(trimmed);
        out.push(0);
        return out;
    }

    // Remove any stray embedded NULs so Win32 consumers never truncate early.
    let cleaned: std::borrow::Cow<'_, [u8]> = if trimmed.contains(&0) {
        std::borrow::Cow::Owned(trimmed.iter().copied().filter(|&b| b != 0).collect())
    } else {
        std::borrow::Cow::Borrowed(trimmed)
    };

    if let Some((sf_end, ef_start)) = find_fragment_markers(&cleaned) {
        let start_html = CF_HTML_HEADER_LEN;
        let end_html = start_html + cleaned.len();
        let start_frag = start_html + sf_end;
        let end_frag = start_html + ef_start;
        let header = build_cf_html_header(start_html, end_html, start_frag, end_frag);
        debug_assert_eq!(header.len(), CF_HTML_HEADER_LEN);
        let mut out = Vec::with_capacity(header.len() + cleaned.len() + 1);
        out.extend_from_slice(header.as_bytes());
        out.extend_from_slice(&cleaned);
        out.push(0);
        return out;
    }

    let start_html = CF_HTML_HEADER_LEN;
    let start_frag = start_html + HTML_PREFIX.len();
    let end_frag = start_frag + cleaned.len();
    let end_html = end_frag + HTML_SUFFIX.len();
    let header = build_cf_html_header(start_html, end_html, start_frag, end_frag);
    debug_assert_eq!(header.len(), CF_HTML_HEADER_LEN);

    let mut out = Vec::with_capacity(end_html + 1);
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(HTML_PREFIX);
    out.extend_from_slice(&cleaned);
    out.extend_from_slice(HTML_SUFFIX);
    out.push(0);
    out
}

/// Format an RTF payload into a NUL-terminated Windows `CF_RTF` (`Rich Text Format`) buffer.
pub fn format_cf_rtf(raw: &[u8]) -> Vec<u8> {
    let trimmed = trim_trailing_nuls(raw);
    let mut out = Vec::with_capacity(trimmed.len() + 1);
    out.extend_from_slice(trimmed);
    out.push(0);
    out
}

fn build_cf_html_header(
    start_html: usize,
    end_html: usize,
    start_frag: usize,
    end_frag: usize,
) -> String {
    format!(
        "Version:0.9\r\n\
         StartHTML:{start_html:010}\r\n\
         EndHTML:{end_html:010}\r\n\
         StartFragment:{start_frag:010}\r\n\
         EndFragment:{end_frag:010}\r\n"
    )
}

fn find_fragment_markers(bytes: &[u8]) -> Option<(usize, usize)> {
    let start_pos = find_subslice(bytes, START_FRAGMENT_MARKER)?;
    let sf_end = start_pos + START_FRAGMENT_MARKER.len();
    let rel_end = find_subslice(&bytes[sf_end..], END_FRAGMENT_MARKER)?;
    Some((sf_end, sf_end + rel_end))
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn is_valid_cf_html(bytes: &[u8]) -> bool {
    cf_html_document(bytes).is_some()
}

/// Extract the HTML document without Windows' clipboard format header or SourceURL.
pub fn cf_html_document(bytes: &[u8]) -> Option<&[u8]> {
    let s = std::str::from_utf8(bytes).ok()?;
    if !s.starts_with("Version:") { return None; }
    let mut start_html: Option<usize> = None;
    let mut end_html: Option<usize> = None;
    let mut start_frag: Option<usize> = None;
    let mut end_frag: Option<usize> = None;

    for line in s.lines().take(16) {
        let trimmed = line.trim();
        if trimmed.starts_with('<') || trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let parsed = v.trim().parse::<usize>().ok();
            match k.trim() {
                "StartHTML" => start_html = parsed,
                "EndHTML" => end_html = parsed,
                "StartFragment" => start_frag = parsed,
                "EndFragment" => end_frag = parsed,
                _ => {}
            }
        }
    }

    match (start_html, end_html, start_frag, end_frag) {
        (Some(sh), Some(eh), Some(sf), Some(ef)) => {
            (sh <= sf && sf <= ef && ef <= eh && eh <= bytes.len()).then(|| &bytes[sh..eh])
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_offset(text: &str, key: &str) -> usize {
        for line in text.lines() {
            if let Some((k, v)) = line.split_once(':') {
                if k == key {
                    return v.trim().parse().unwrap();
                }
            }
        }
        panic!("missing {key} in:\n{text}");
    }

    #[test]
    fn frames_raw_html_fragment_with_exact_utf8_byte_offsets() {
        let fragment = "<b>Hello café 🎉</b>";
        let framed = format_cf_html(fragment.as_bytes());
        assert_eq!(framed.last(), Some(&0));
        let text = std::str::from_utf8(&framed[..framed.len() - 1]).unwrap();
        assert!(text.starts_with("Version:0.9\r\n"));

        let sh = parse_offset(text, "StartHTML");
        let eh = parse_offset(text, "EndHTML");
        let sf = parse_offset(text, "StartFragment");
        let ef = parse_offset(text, "EndFragment");

        assert_eq!(eh, text.len());
        assert_eq!(&text[sh..eh], format!("<html><body><!--StartFragment-->{fragment}<!--EndFragment--></body></html>"));
        assert_eq!(&text[sf..ef], fragment);
    }

    #[test]
    fn preserves_already_valid_cf_html_verbatim() {
        let original = format_cf_html(b"<p>One <i>two</i></p>");
        let without_nul = &original[..original.len() - 1];
        let reframed = format_cf_html(without_nul);
        assert_eq!(reframed, original);
    }

    #[test]
    fn frames_unframed_document_that_already_has_fragment_markers() {
        let doc = "<html><head></head><body><!--StartFragment--><a href=\"https://x.com\">Link</a><!--EndFragment--></body></html>";
        let framed = format_cf_html(doc.as_bytes());
        let text = std::str::from_utf8(&framed[..framed.len() - 1]).unwrap();
        let sh = parse_offset(text, "StartHTML");
        let eh = parse_offset(text, "EndHTML");
        let sf = parse_offset(text, "StartFragment");
        let ef = parse_offset(text, "EndFragment");
        assert_eq!(&text[sh..eh], doc);
        assert_eq!(&text[sf..ef], "<a href=\"https://x.com\">Link</a>");
    }

    #[test]
    fn format_cf_rtf_adds_single_trailing_nul() {
        let rtf = b"{\\rtf1\\ansi Hello}\\0\0";
        let out = format_cf_rtf(rtf);
        assert_eq!(out, b"{\\rtf1\\ansi Hello}\\0\0");
        let out2 = format_cf_rtf(b"{\\rtf1\\ansi Hi}");
        assert_eq!(out2, b"{\\rtf1\\ansi Hi}\0");
    }
}

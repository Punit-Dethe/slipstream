//! Pure kind detection for text-like content.

use crate::library::looks_like_code;
use crate::model::Kind;

const MAX_SHARED_URL_SURROUNDING_CHARS: usize = 300;
const MAX_SHARED_URL_SURROUNDING_LINES: usize = 3;

/// Classify a piece of text (clipboard text, a received text message, a dropped string).
///
/// - `#RGB`, `#RRGGBB`, `#RRGGBBAA` or integer `rgb(...)` => [`Kind::Color`]
/// - a single `http://` or `https://` token (scheme case-insensitive, surrounding whitespace ignored,
///   no inner whitespace, something after `://`) => [`Kind::Link`]
/// - anything else (including a URL followed by other words) => [`Kind::Text`]
pub fn detect_kind(s: &str) -> Kind {
    if normalize_color(s).is_some() {
        return Kind::Color;
    }
    if is_single_http_url(s.trim()) {
        return Kind::Link;
    }
    Kind::Text
}

/// Extract a single `http://` or `https://` URL from text shared by a mobile browser or app
/// (for example `"https://example.com"` or Chrome's `"Page Title\nhttps://example.com"`).
///
/// Returns `Some(url)` only when the text contains exactly one valid `http://`/`https://` URL
/// and either:
/// - the whole trimmed text is that URL (optionally wrapped in `<…>`, `(…)`, or quotes), or
/// - the text does not look like code and the surrounding text is short share-wrapper text
///   (at most 3 non-empty lines and 300 characters).
pub fn extract_shared_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if is_valid_http_url(trimmed) {
        return Some(trimmed.to_owned());
    }

    let mut found: Option<(usize, usize, String)> = None;
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        // ASCII prefixes can only start on a UTF-8 char boundary.
        let scheme_len = if bytes[i..].get(..8).is_some_and(|s| s.eq_ignore_ascii_case(b"https://")) {
            8
        } else if bytes[i..].get(..7).is_some_and(|s| s.eq_ignore_ascii_case(b"http://")) {
            7
        } else {
            i += 1;
            continue;
        };

        let preceded_by_word = raw[..i]
            .chars()
            .next_back()
            .is_some_and(char::is_alphanumeric);
        if preceded_by_word {
            i += scheme_len;
            continue;
        }

        let mut end = i + scheme_len;
        for (rel, ch) in raw[i + scheme_len..].char_indices() {
            if is_url_stop(ch) {
                end = i + scheme_len + rel;
                break;
            }
            end = i + scheme_len + rel + ch.len_utf8();
        }

        let candidate = trim_trailing_url_punct(&raw[i..end]);
        if is_valid_http_url(candidate) {
            if found.is_some() {
                // Multiple URLs: keep as plain text so nothing is lost.
                return None;
            }
            let cand_end = i + candidate.len();
            found = Some((i, cand_end, candidate.to_owned()));
        }
        i = end.max(i + scheme_len);
    }

    let (start, end, url) = found?;
    let before = raw[..start].trim();
    let after = raw[end..].trim();
    if is_simple_url_wrapper(before, after) {
        return Some(url);
    }
    if looks_like_code(raw) {
        return None;
    }
    let non_empty_lines = before
        .lines()
        .chain(after.lines())
        .filter(|l| !l.trim().is_empty())
        .count();
    let surrounding_chars = before.chars().count() + after.chars().count();
    if non_empty_lines <= MAX_SHARED_URL_SURROUNDING_LINES
        && surrounding_chars <= MAX_SHARED_URL_SURROUNDING_CHARS
    {
        Some(url)
    } else {
        None
    }
}

fn starts_with_ignore_ascii_case(s: &str, prefix: &str) -> bool {
    s.len() >= prefix.len()
        && s.is_char_boundary(prefix.len())
        && s[..prefix.len()].eq_ignore_ascii_case(prefix)
}

fn is_url_stop(ch: char) -> bool {
    ch.is_whitespace()
        || ch.is_control()
        || matches!(ch, '<' | '>' | '"' | '`' | '{' | '}' | '|' | '^' | '\\')
}

fn trim_trailing_url_punct(mut s: &str) -> &str {
    loop {
        let Some(last) = s.chars().next_back() else {
            break;
        };
        let strip = match last {
            '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '"' | '>' | '}' | '…' | '”' | '’' | '»'
            | '›' => true,
            ')' => s.matches(')').count() > s.matches('(').count(),
            ']' => s.matches(']').count() > s.matches('[').count(),
            _ => false,
        };
        if strip {
            s = &s[..s.len() - last.len_utf8()];
        } else {
            break;
        }
    }
    s
}

fn is_simple_url_wrapper(before: &str, after: &str) -> bool {
    matches!(
        (before, after),
        ("", "")
            | ("<", ">")
            | ("(", ")")
            | ("[", "]")
            | ("\"", "\"")
            | ("'", "'")
            | ("“", "”")
    )
}

fn is_valid_http_url(t: &str) -> bool {
    if !is_single_http_url(t) {
        return false;
    }
    let rest = if starts_with_ignore_ascii_case(t, "https://") {
        &t[8..]
    } else {
        &t[7..]
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or("");
    let host = if host_port.starts_with('[') {
        host_port.split(']').next().unwrap_or("").trim_start_matches('[')
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    !host.is_empty()
        && !host.starts_with('.')
        && !host.ends_with('.')
        && host.bytes().any(|b| b.is_ascii_alphanumeric())
}

fn is_single_http_url(t: &str) -> bool {
    if t.is_empty() || t.chars().any(char::is_whitespace) {
        return false;
    }
    let lower_prefix = |p: &str| {
        t.len() > p.len() && t.is_char_boundary(p.len()) && t[..p.len()].eq_ignore_ascii_case(p)
    };
    let rest = if lower_prefix("https://") {
        &t[8..]
    } else if lower_prefix("http://") {
        &t[7..]
    } else {
        return false;
    };
    // Needs a host: the part before any '/', '?' or '#' must be non-empty.
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    !host.is_empty()
}

/// Normalise a hex color: `#RGB` -> `#RRGGBB`, `#RRGGBB` / `#RRGGBBAA` kept; always uppercase.
/// Surrounding whitespace is ignored. Returns `None` if `s` is not one of those forms.
pub fn normalize_hex(s: &str) -> Option<String> {
    let t = s.trim();
    let digits = t.strip_prefix('#')?;
    if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let up = digits.to_ascii_uppercase();
    match up.len() {
        3 => {
            let mut out = String::with_capacity(7);
            out.push('#');
            for c in up.chars() {
                out.push(c);
                out.push(c);
            }
            Some(out)
        }
        6 | 8 => Some(format!("#{up}")),
        _ => None,
    }
}

/// Normalise a category pill colour to `#RRGGBB` (uppercase). Accepts `#RGB` or `#RRGGBB`
/// (ignoring surrounding whitespace) and rejects alpha channels or invalid input so stored
/// values stay compatible with shared-category sync.
pub fn normalize_category_color(s: &str) -> Option<String> {
    let hex = normalize_hex(s)?;
    (hex.len() == 7).then_some(hex)
}

pub(crate) fn normalize_color(s: &str) -> Option<String> {
    normalize_hex(s).or_else(|| {
        let [r, g, b] = parse_rgb(s.trim())?;
        Some(format!("#{r:02X}{g:02X}{b:02X}"))
    })
}

/// Preserve the user's copied colour format: hex inputs normalise to uppercase `#RRGGBB` /
/// `#RRGGBBAA`, while `rgb(...)` inputs keep their trimmed RGB string verbatim.
pub(crate) fn preserve_color_text(s: &str) -> Option<String> {
    if let Some(hex) = normalize_hex(s) {
        return Some(hex);
    }
    let trimmed = s.trim();
    parse_rgb(trimmed)?;
    Some(trimmed.to_owned())
}

fn parse_rgb(s: &str) -> Option<[u8; 3]> {
    let body = s.strip_prefix("rgb(")?.strip_suffix(')')?;
    fn channels<'a>(mut parts: impl Iterator<Item = &'a str>) -> Option<[u8; 3]> {
        let mut rgb = [0; 3];
        for channel in &mut rgb {
            *channel = parts.next()?.parse().ok()?;
        }
        parts.next().is_none().then_some(rgb)
    }
    if body.contains(',') {
        channels(body.split(',').map(str::trim))
    } else {
        channels(body.split_ascii_whitespace())
    }
}

// Join independent phrases using the same field separator as SQLite search. Each
// modifier can be searched on its own or immediately followed by a family name.
pub(crate) const SEARCH_SEP: char = '\u{1f}';

/// Minimum perceptual confidence for a color family to be indexed in `search_body`.
const MIN_FAMILY_CONFIDENCE: f32 = 0.25;

/// Composite ranking weights for color search queries (confidence, last-used, last-added).
pub const COLOR_WEIGHT_CONFIDENCE: f32 = 0.70;
pub const COLOR_WEIGHT_LAST_USED: f32 = 0.20;
pub const COLOR_WEIGHT_LAST_ADDED: f32 = 0.10;

/// Parsed color search query (e.g. `"green"`, `"light green"`, `"neon blue"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColorQuery {
    pub family: ColorFamily,
    pub modifier: Option<ColorModifier>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorFamily {
    Black, White, Grey, Brown, Red, Orange, Yellow, Lime, Green, Teal, Cyan, Blue, Purple, Pink,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorModifier {
    Light, Dark, Pale, Pastel, Vivid, Neon,
}

const FAMILY_ALIASES: &[(ColorFamily, &[&str])] = &[
    (ColorFamily::Black, &["black"]),
    (ColorFamily::White, &["white"]),
    (ColorFamily::Grey, &["grey", "gray"]),
    (ColorFamily::Brown, &["brown"]),
    (ColorFamily::Red, &["red"]),
    (ColorFamily::Orange, &["orange"]),
    (ColorFamily::Yellow, &["yellow"]),
    (ColorFamily::Lime, &["lime"]),
    (ColorFamily::Green, &["green"]),
    (ColorFamily::Teal, &["teal"]),
    (ColorFamily::Cyan, &["cyan", "aqua"]),
    (ColorFamily::Blue, &["blue"]),
    (ColorFamily::Purple, &["purple", "violet"]),
    (ColorFamily::Pink, &["pink", "magenta"]),
];

impl ColorFamily {
    fn aliases(self) -> &'static [&'static str] {
        FAMILY_ALIASES[self as usize].1
    }

    fn parse(token: &str) -> Option<Self> {
        let t = token.trim();
        if t.is_empty() {
            return None;
        }
        if let Some((fam, _)) = FAMILY_ALIASES.iter().find(|(_, a)| a.contains(&t)) {
            return Some(*fam);
        }
        if t.len() >= 3 {
            let mut hits = FAMILY_ALIASES
                .iter()
                .filter(|(_, a)| a.iter().any(|name| name.starts_with(t)))
                .map(|(fam, _)| *fam);
            let first = hits.next()?;
            return hits.next().is_none().then_some(first);
        }
        None
    }
}

/// Parse a search query if it names a color (optionally preceded by a shade/intensity modifier).
pub fn parse_color_query(query: &str) -> Option<ColorQuery> {
    let lower = query.trim().to_ascii_lowercase();
    let mut parts = lower.split_ascii_whitespace();
    let first = parts.next()?;
    match (parts.next(), parts.next()) {
        (None, None) => Some(ColorQuery { family: ColorFamily::parse(first)?, modifier: None }),
        (Some(second), None) => Some(ColorQuery {
            modifier: Some(match first {
                "light" => ColorModifier::Light,
                "dark" => ColorModifier::Dark,
                "pale" => ColorModifier::Pale,
                "pastel" => ColorModifier::Pastel,
                "vivid" => ColorModifier::Vivid,
                "neon" | "bright" => ColorModifier::Neon,
                _ => return None,
            }),
            family: ColorFamily::parse(second)?,
        }),
        _ => None,
    }
}

struct HslMetrics {
    max: f32,
    min: f32,
    chroma: f32,
    hue: f32,
    saturation: f32,
    lightness: f32,
}

/// Zero-allocation RGB parser for `#RGB`/`#RRGGBB`/`#RRGGBBAA` (falling back to `normalize_color` for `rgb(...)`).
fn parse_rgb_fast(value: &str) -> Option<(u8, u8, u8)> {
    let s = value.trim();
    if let Some(hex) = s.strip_prefix('#') {
        let b = hex.as_bytes();
        let hex_nibble = |c: u8| match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        };
        return match b.len() {
            3 => Some((
                hex_nibble(b[0])? * 17,
                hex_nibble(b[1])? * 17,
                hex_nibble(b[2])? * 17,
            )),
            6 | 8 => Some((
                (hex_nibble(b[0])? << 4) | hex_nibble(b[1])?,
                (hex_nibble(b[2])? << 4) | hex_nibble(b[3])?,
                (hex_nibble(b[4])? << 4) | hex_nibble(b[5])?,
            )),
            _ => None,
        };
    }
    let norm = normalize_color(s)?;
    let ch = |i| u8::from_str_radix(&norm[i..i + 2], 16).ok();
    Some((ch(1)?, ch(3)?, ch(5)?))
}

fn hsl_metrics(value: &str) -> Option<HslMetrics> {
    let (r, g, b) = parse_rgb_fast(value)?;
    let (r, g, b) = (r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0);
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let chroma = max - min;
    let lightness = (max + min) * 0.5;
    let saturation = if chroma == 0.0 { 0.0 } else { chroma / (1.0 - (2.0 * lightness - 1.0).abs()) };
    let hue = if chroma == 0.0 {
        0.0
    } else if max == r {
        ((g - b) / chroma).rem_euclid(6.0) * 60.0
    } else if max == g {
        ((b - r) / chroma + 2.0) * 60.0
    } else {
        ((r - g) / chroma + 4.0) * 60.0
    };
    Some(HslMetrics { max, min, chroma, hue, saturation, lightness })
}

#[inline]
fn ramp(v: f32, lo: f32, hi: f32) -> f32 {
    ((v - lo) / (hi - lo)).clamp(0.0, 1.0)
}

/// Trapezoidal membership on the 360° hue circle (`1.0` in `[core_lo, core_hi]`, linear falloff to `soft_*`).
fn hue_band(hue: f32, soft_lo: f32, core_lo: f32, core_hi: f32, soft_hi: f32) -> f32 {
    let cw = |from: f32, to: f32| (to - from).rem_euclid(360.0);
    if cw(core_lo, hue) <= cw(core_lo, core_hi) {
        return 1.0;
    }
    let left = cw(soft_lo, core_lo);
    if left > 0.0 && cw(soft_lo, hue) <= left {
        return (cw(soft_lo, hue) / left).clamp(0.0, 1.0);
    }
    let right = cw(core_hi, soft_hi);
    if right > 0.0 && cw(core_hi, hue) <= right {
        return (1.0 - cw(core_hi, hue) / right).clamp(0.0, 1.0);
    }
    0.0
}

fn family_confidence(m: &HslMetrics, family: ColorFamily) -> f32 {
    match family {
        ColorFamily::Black => return if m.max <= 0.10 { 1.0 } else if m.max < 0.22 { 0.25 + 0.75 * (1.0 - ramp(m.max, 0.10, 0.22)) } else { 0.0 },
        ColorFamily::White => return if m.min >= 0.93 { 1.0 } else if m.min > 0.82 { 0.25 + 0.75 * ramp(m.min, 0.82, 0.93) } else { 0.0 },
        ColorFamily::Grey => {
            if m.max <= 0.10 || m.min >= 0.93 { return 0.0; }
            return if m.chroma <= 0.055 || m.saturation <= 0.12 { 1.0 } else if m.saturation < 0.20 { 0.25 + 0.60 * (1.0 - ramp(m.saturation, 0.12, 0.20)) } else { 0.0 };
        }
        _ => {}
    }
    if m.max <= 0.10 || m.min >= 0.93 || m.chroma <= 0.055 || m.saturation <= 0.12 {
        return 0.0;
    }
    let sat_gate = 0.55 + 0.45 * ramp(m.saturation, 0.12, 0.22);
    let raw = match family {
        ColorFamily::Brown => hue_band(m.hue, 8.0, 14.0, 45.0, 56.0) * (1.0 - ramp(m.lightness, 0.38, 0.48)),
        ColorFamily::Red => hue_band(m.hue, 326.0, 346.0, 14.0, 32.0) * if m.lightness >= 0.72 { 0.55 } else { 1.0 },
        ColorFamily::Orange => hue_band(m.hue, 8.0, 18.0, 42.0, 54.0) * if m.lightness < 0.38 { 0.55 } else { 1.0 },
        ColorFamily::Yellow => hue_band(m.hue, 35.0, 46.0, 66.0, 92.0) * if m.lightness < 0.38 { 0.50 } else { 1.0 },
        ColorFamily::Lime => hue_band(m.hue, 56.0, 70.0, 108.0, 132.0) * if m.lightness < 0.30 { 0.65 } else { 1.0 },
        ColorFamily::Green => hue_band(m.hue, 62.0, 86.0, 154.0, 194.0),
        ColorFamily::Teal => hue_band(m.hue, 140.0, 156.0, 188.0, 204.0) * if m.lightness < 0.52 { 1.0 } else { 0.70 },
        ColorFamily::Cyan => hue_band(m.hue, 155.0, 172.0, 198.0, 218.0) * if m.lightness >= 0.35 { 1.0 } else { 0.70 },
        ColorFamily::Blue => hue_band(m.hue, 172.0, 198.0, 254.0, 278.0),
        ColorFamily::Purple => hue_band(m.hue, 238.0, 258.0, 308.0, 328.0),
        ColorFamily::Pink => hue_band(m.hue, 296.0, 312.0, 346.0, 12.0)
            .max(hue_band(m.hue, 336.0, 346.0, 14.0, 24.0) * ramp(m.lightness, 0.65, 0.75)),
        ColorFamily::Black | ColorFamily::White | ColorFamily::Grey => unreachable!(),
    };
    (raw * sat_gate).clamp(0.0, 1.0)
}

fn modifier_fit(m: &HslMetrics, modifier: ColorModifier) -> f32 {
    match modifier {
        ColorModifier::Light => 0.25 + 0.75 * ramp(m.lightness, 0.45, 0.65),
        ColorModifier::Dark => 0.25 + 0.75 * (1.0 - ramp(m.lightness, 0.36, 0.55)),
        ColorModifier::Pale | ColorModifier::Pastel => 0.25 + 0.75 * ramp(m.lightness, 0.55, 0.70),
        ColorModifier::Vivid | ColorModifier::Neon => {
            if m.saturation >= 0.72 && (0.35..=0.75).contains(&m.lightness) {
                1.0
            } else {
                0.25 + 0.75 * ramp(m.saturation, 0.45, 0.72)
            }
        }
    }
}

/// Perceptual confidence `[0.0, 1.0]` that `value` matches `query`.
pub fn color_query_confidence(value: &str, query: ColorQuery) -> f32 {
    let Some(m) = hsl_metrics(value) else { return 0.0 };
    let fam = family_confidence(&m, query.family);
    if fam < MIN_FAMILY_CONFIDENCE {
        return 0.0;
    }
    query.modifier.map_or(fam, |mod_| fam * modifier_fit(&m, mod_))
}

/// Blend a `[0, 1]` confidence score with last-used (20%, 24h half-life) and last-added (10%, 72h half-life).
pub fn blend_color_rank(confidence: f32, created_at: u64, last_used_at: Option<u64>, now: u64) -> f32 {
    let used = last_used_at.map_or(0.0, |t| 1.0 / (1.0 + now.saturating_sub(t) as f32 / 86_400.0));
    let added = 1.0 / (1.0 + now.saturating_sub(created_at) as f32 / 259_200.0);
    COLOR_WEIGHT_CONFIDENCE * confidence + COLOR_WEIGHT_LAST_USED * used + COLOR_WEIGHT_LAST_ADDED * added
}

/// Composite ranking score for a colour item matching `query`.
pub fn color_search_rank(value: &str, query: ColorQuery, created_at: u64, last_used_at: Option<u64>, now: u64) -> f32 {
    blend_color_rank(color_query_confidence(value, query), created_at, last_used_at, now)
}

pub(crate) fn color_search_terms(value: &str) -> Option<String> {
    let m = hsl_metrics(value)?;
    let mut buf = [(ColorFamily::Black, 0.0f32); 14];
    let mut len = 0usize;
    for &(fam, _) in FAMILY_ALIASES {
        let conf = family_confidence(&m, fam);
        if conf >= MIN_FAMILY_CONFIDENCE {
            buf[len] = (fam, conf);
            len += 1;
        }
    }
    if len == 0 {
        return None;
    }
    let matched = &mut buf[..len];
    matched.sort_by(|a, b| b.1.total_cmp(&a.1));

    let primary = matched[0].0;
    let is_extreme_neutral = matches!(primary, ColorFamily::Black | ColorFamily::White);
    let shade = if is_extreme_neutral {
        ""
    } else if m.lightness >= 0.69 {
        "light"
    } else if m.lightness <= 0.35 {
        "dark"
    } else {
        ""
    };
    let intensity: &[&str] = if is_extreme_neutral || matches!(primary, ColorFamily::Grey) {
        &[]
    } else if m.lightness >= 0.72 {
        &["pale", "pastel"]
    } else if m.saturation >= 0.72 && m.lightness >= 0.35 {
        &["vivid", "neon"]
    } else {
        &[]
    };

    let mut terms = String::new();
    for &(fam, _) in matched.iter() {
        for alias in fam.aliases() {
            for modifier in std::iter::once(shade).chain(intensity.iter().copied()) {
                if !terms.is_empty() {
                    terms.push(SEARCH_SEP);
                }
                if !modifier.is_empty() {
                    terms.push_str(modifier);
                    terms.push(' ');
                }
                terms.push_str(alias);
            }
        }
    }
    Some(terms)
}

/// Kind of a file-backed item from its MIME type, falling back to the file extension.
pub fn kind_for_file(mime: &str, name: &str) -> Kind {
    let mime = mime.trim().to_ascii_lowercase();
    if mime.starts_with("image/") {
        return Kind::Image;
    }
    if mime.starts_with("video/") {
        return Kind::Video;
    }
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp" | "heic" | "heif" | "avif" | "tif"
        | "tiff" => Kind::Image,
        "mp4" | "mov" | "m4v" | "mkv" | "webm" | "avi" | "3gp" | "wmv" => Kind::Video,
        _ => Kind::File,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_search_families_and_modifiers() {
        for (value, required) in [
            ("#000", &["black"][..]),
            ("#fff", &["white"][..]),
            ("#808080", &["grey", "gray"][..]),
            ("#d3d3d3", &["light grey", "light gray"][..]),
            ("#ff0000", &["red", "vivid red"][..]),
            ("#00008b", &["dark blue"][..]),
            ("#98fb98", &["light green", "pale green", "pastel green"][..]),
            ("#008080", &["dark teal", "dark green", "dark blue"][..]),
            ("#ffa500", &["orange", "vivid orange"][..]),
            ("#8b4513", &["dark brown"][..]),
            ("#1e1e2e", &["dark blue"][..]),
            ("rgb(211, 211, 211)", &["light grey", "light gray"][..]),
        ] {
            let terms = color_search_terms(value).unwrap();
            let list: Vec<&str> = terms.split(SEARCH_SEP).collect();
            for req in required {
                assert!(list.contains(req), "{value}: expected `{req}` in {list:?}");
            }
        }
        assert_eq!(detect_kind("rgb(211 211 211)"), Kind::Color);
        assert_eq!(detect_kind("rgb(211, 256, 211)"), Kind::Text);
    }

    #[test]
    fn overlapping_color_boundaries_and_composite_ranking() {
        // Lime (~82°) matches green, lime, and yellow.
        let lime = "#A3E635";
        let lime_terms = color_search_terms(lime).unwrap();
        assert!(lime_terms.contains("green"), "lime should match green: {lime_terms}");
        assert!(lime_terms.contains("lime"), "lime should match lime: {lime_terms}");
        assert!(lime_terms.contains("yellow"), "lime should match yellow: {lime_terms}");

        // Neon cyan-blue (~182°) matches blue, cyan, and green.
        let aqua = "#00F5FF";
        let aqua_terms = color_search_terms(aqua).unwrap();
        assert!(aqua_terms.contains("blue"), "aqua should match blue: {aqua_terms}");
        assert!(aqua_terms.contains("green"), "aqua should match green: {aqua_terms}");

        // Ranking: pure green > recently-used lime > unused lime > unused teal.
        let now = 1_800_000_000;
        let q = parse_color_query("green").expect("green is a color query");
        let pure_green = color_search_rank("#22C55E", q, now - 48 * 3600, None, now);
        let used_lime = color_search_rank("#B5E61D", q, now - 24 * 3600, Some(now - 300), now);
        let unused_lime = color_search_rank("#B5E61D", q, now - 24 * 3600, None, now);
        let unused_teal = color_search_rank("#008080", q, now - 24 * 3600, None, now);

        assert!(
            pure_green > used_lime,
            "pure green ({pure_green}) should outrank recently-used lime ({used_lime})"
        );
        assert!(
            used_lime > unused_lime,
            "recently-used lime ({used_lime}) should outrank unused lime ({unused_lime})"
        );
        assert!(
            unused_lime > unused_teal,
            "unused lime ({unused_lime}) should outrank borderline teal ({unused_teal})"
        );
    }

    #[test]
    fn colors() {
        for s in [
            "#fff",
            "#FFF",
            "#0080ff",
            "#0080FF",
            "  #0080ff\n",
            "#11223344",
            "\t#aBc ",
        ] {
            assert_eq!(detect_kind(s), Kind::Color, "{s:?}");
        }
    }

    #[test]
    fn not_colors() {
        for s in [
            "#12345",
            "#1234",
            "#1234567",
            "#123456789",
            "#ggg",
            "0080ff",
            "#",
            "# fff",
            "#fff #000",
            "color #fff",
        ] {
            assert_eq!(detect_kind(s), Kind::Text, "{s:?}");
        }
    }

    #[test]
    fn links() {
        for s in [
            "https://example.com",
            "http://example.com/path?q=1#frag",
            "  https://example.com/a  \n",
            "HTTPS://EXAMPLE.COM",
            "Http://x.y",
            "https://localhost:8080",
        ] {
            assert_eq!(detect_kind(s), Kind::Link, "{s:?}");
        }
    }

    #[test]
    fn not_links() {
        for s in [
            "see https://example.com",
            "https://example.com and more words",
            "https://a.com https://b.com",
            "https://",
            "https:///path",
            "ftp://example.com",
            "example.com",
            "mailto:a@b.c",
            "https:// example.com",
        ] {
            assert_eq!(detect_kind(s), Kind::Text, "{s:?}");
        }
    }

    #[test]
    fn plain_text() {
        for s in ["", "   ", "hello", "hello world", "日本語", "🎉"] {
            assert_eq!(detect_kind(s), Kind::Text, "{s:?}");
        }
    }

    #[test]
    fn normalize() {
        assert_eq!(normalize_hex("#abc").as_deref(), Some("#AABBCC"));
        assert_eq!(normalize_hex(" #0080ff ").as_deref(), Some("#0080FF"));
        assert_eq!(normalize_hex("#11223344").as_deref(), Some("#11223344"));
        assert_eq!(normalize_hex("#aabbccdd").as_deref(), Some("#AABBCCDD"));
        assert_eq!(normalize_hex("#12345"), None);
        assert_eq!(normalize_hex("abc"), None);
        assert_eq!(normalize_hex("#xyz"), None);
        assert_eq!(normalize_hex("#ＡＢＣ"), None); // full-width letters are not hex
    }

    #[test]
    fn file_kinds() {
        assert_eq!(kind_for_file("image/png", "a.bin"), Kind::Image);
        assert_eq!(kind_for_file("Video/MP4", "a"), Kind::Video);
        assert_eq!(
            kind_for_file("application/octet-stream", "clip.MOV"),
            Kind::Video
        );
        assert_eq!(kind_for_file("", "photo.HEIC"), Kind::Image);
        assert_eq!(kind_for_file("application/pdf", "doc.pdf"), Kind::File);
        assert_eq!(kind_for_file("", "noext"), Kind::File);
    }

    #[test]
    fn shared_url_extraction() {
        assert_eq!(
            extract_shared_url("https://example.com/a?b=1#c").as_deref(),
            Some("https://example.com/a?b=1#c")
        );
        assert_eq!(
            extract_shared_url("  HTTPS://EXAMPLE.COM/page  \n").as_deref(),
            Some("HTTPS://EXAMPLE.COM/page")
        );
        assert_eq!(
            extract_shared_url("Article Title\nhttps://example.com/article").as_deref(),
            Some("https://example.com/article")
        );
        assert_eq!(
            extract_shared_url("日本語タイトル 🎉\r\nhttps://example.com/jp").as_deref(),
            Some("https://example.com/jp")
        );
        assert_eq!(
            extract_shared_url("\"Cool Title\" - https://example.com/post.").as_deref(),
            Some("https://example.com/post")
        );
        assert_eq!(
            extract_shared_url("See (https://en.wikipedia.org/wiki/Rust_(programming_language)).").as_deref(),
            Some("https://en.wikipedia.org/wiki/Rust_(programming_language)")
        );
        assert_eq!(
            extract_shared_url("<https://example.com/wrapped>").as_deref(),
            Some("https://example.com/wrapped")
        );
        assert_eq!(
            extract_shared_url("https://example.com/foo\nShared via Chrome").as_deref(),
            Some("https://example.com/foo")
        );

        // Non-links / multi-link / code / long notes stay plain text.
        assert_eq!(extract_shared_url("Remember to buy milk"), None);
        assert_eq!(extract_shared_url("#0080ff"), None);
        assert_eq!(extract_shared_url("Compare https://a.com and https://b.com"), None);
        assert_eq!(extract_shared_url("ftp://example.com"), None);
        assert_eq!(extract_shared_url("https://"), None);
        assert_eq!(extract_shared_url("https://..."), None);
        assert_eq!(extract_shared_url("foohttps://example.com"), None);
        assert_eq!(extract_shared_url("git clone https://example.com/repo.git"), None);
        assert_eq!(
            extract_shared_url("fn main() {\n    // https://example.com\n    let x = 1;\n}"),
            None
        );
        let long_note = format!("{} https://example.com", "word ".repeat(80));
        assert_eq!(extract_shared_url(&long_note), None);
        let many_lines = "line1\nline2\nline3\nline4\nhttps://example.com";
        assert_eq!(extract_shared_url(many_lines), None);
    }
}

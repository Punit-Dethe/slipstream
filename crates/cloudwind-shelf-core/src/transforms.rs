//! Pure, zero-idle-overhead quick transforms for Text, Link, and Color shelf items.

use crate::kind::normalize_hex;
use crate::model::Kind;

/// Available quick transforms exposed in the card context menu ("Transform & copy").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TransformKind {
    // Text transforms
    Uppercase,
    Lowercase,
    TitleCase,
    TrimCleanWhitespace,
    JoinLines,
    // Link transforms
    StripTrackingParams,
    // Color transforms
    ColorHex,
    ColorRgb,
    ColorHsl,
}

impl TransformKind {
    /// Text item transforms in display order.
    pub const TEXT: &'static [Self] = &[
        Self::Uppercase,
        Self::Lowercase,
        Self::TitleCase,
        Self::TrimCleanWhitespace,
        Self::JoinLines,
    ];

    /// Link item transforms in display order.
    pub const LINK: &'static [Self] = &[Self::StripTrackingParams];

    /// Color item transforms in display order.
    pub const COLOR: &'static [Self] = &[Self::ColorHex, Self::ColorRgb, Self::ColorHsl];

    /// Stable string identifier for UI callbacks.
    pub fn id(self) -> &'static str {
        match self {
            Self::Uppercase => "uppercase",
            Self::Lowercase => "lowercase",
            Self::TitleCase => "title_case",
            Self::TrimCleanWhitespace => "trim_whitespace",
            Self::JoinLines => "join_lines",
            Self::StripTrackingParams => "strip_tracking",
            Self::ColorHex => "color_hex",
            Self::ColorRgb => "color_rgb",
            Self::ColorHsl => "color_hsl",
        }
    }

    /// Parse a transform identifier produced by [`Self::id`].
    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            "uppercase" => Some(Self::Uppercase),
            "lowercase" => Some(Self::Lowercase),
            "title_case" => Some(Self::TitleCase),
            "trim_whitespace" => Some(Self::TrimCleanWhitespace),
            "join_lines" => Some(Self::JoinLines),
            "strip_tracking" => Some(Self::StripTrackingParams),
            "color_hex" => Some(Self::ColorHex),
            "color_rgb" => Some(Self::ColorRgb),
            "color_hsl" => Some(Self::ColorHsl),
            _ => None,
        }
    }

    /// Menu row label.
    pub fn label(self) -> &'static str {
        match self {
            Self::Uppercase => "UPPERCASE",
            Self::Lowercase => "lowercase",
            Self::TitleCase => "Title Case",
            Self::TrimCleanWhitespace => "Trim & clean whitespace",
            Self::JoinLines => "Join lines",
            Self::StripTrackingParams => "Strip tracking parameters",
            Self::ColorHex => "Copy as HEX",
            Self::ColorRgb => "Copy as RGB",
            Self::ColorHsl => "Copy as HSL",
        }
    }

    /// Confirmation toast text shown when the transform completes.
    pub fn toast_label(self) -> &'static str {
        match self {
            Self::Uppercase => "Copied UPPERCASE",
            Self::Lowercase => "Copied lowercase",
            Self::TitleCase => "Copied Title Case",
            Self::TrimCleanWhitespace => "Copied trimmed text",
            Self::JoinLines => "Copied joined lines",
            Self::StripTrackingParams => "Copied clean link",
            Self::ColorHex => "Copied as HEX",
            Self::ColorRgb => "Copied as RGB",
            Self::ColorHsl => "Copied as HSL",
        }
    }

    /// Transforms offered for a given item [`Kind`].
    pub fn for_kind(kind: Kind) -> &'static [Self] {
        match kind {
            Kind::Text => Self::TEXT,
            Kind::Link => Self::LINK,
            Kind::Color => Self::COLOR,
            Kind::Image | Kind::Video | Kind::File => &[],
        }
    }

    /// Apply this transform to a text/URL/color string.
    /// Returns `None` only when a color transform receives a non-color string.
    pub fn apply(self, input: &str) -> Option<String> {
        match self {
            Self::Uppercase => Some(to_uppercase(input)),
            Self::Lowercase => Some(to_lowercase(input)),
            Self::TitleCase => Some(to_title_case(input)),
            Self::TrimCleanWhitespace => Some(trim_and_clean_whitespace(input)),
            Self::JoinLines => Some(join_lines(input)),
            Self::StripTrackingParams => Some(strip_tracking_params(input)),
            Self::ColorHex => color_to_hex(input),
            Self::ColorRgb => color_to_rgb(input),
            Self::ColorHsl => color_to_hsl(input),
        }
    }
}

/// Convert text to Unicode uppercase.
pub fn to_uppercase(input: &str) -> String {
    input.to_uppercase()
}

/// Convert text to Unicode lowercase.
pub fn to_lowercase(input: &str) -> String {
    input.to_lowercase()
}

/// Convert text to Unicode Title Case.
///
/// Capitalizes the first alphanumeric character of each word and lowercases the rest of the word.
/// Internal apostrophes (`'` / `’`) keep the current word alive so contractions like `don't`
/// become `Don't` instead of `Don'T`.
pub fn to_title_case(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_word = false;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        if ch.is_alphanumeric() {
            if !in_word {
                for up in ch.to_uppercase() {
                    out.push(up);
                }
                in_word = true;
            } else {
                for lo in ch.to_lowercase() {
                    out.push(lo);
                }
            }
        } else {
            out.push(ch);
            // Keep contractions/possessives (`don't`, `user’s`) inside the same word when
            // followed immediately by a letter.
            let is_inner_apostrophe = in_word
                && matches!(ch, '\'' | '\u{2019}')
                && chars.peek().is_some_and(|next| next.is_alphabetic());
            if !is_inner_apostrophe {
                in_word = false;
            }
        }
    }

    out
}

/// Trim leading/trailing whitespace, normalize line endings to `\n`, trim trailing whitespace on
/// each line, and collapse runs of 2+ blank lines into a single blank line.
pub fn trim_and_clean_whitespace(input: &str) -> String {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    let mut out = String::with_capacity(trimmed.len());
    let mut blank_run = 0usize;
    let mut first = true;

    for raw_line in trimmed.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line).trim_end();
        if line.is_empty() {
            blank_run += 1;
            if blank_run == 1 {
                out.push('\n');
            }
            continue;
        }
        blank_run = 0;
        if !first {
            out.push('\n');
        }
        first = false;
        out.push_str(line);
    }

    out
}

/// Join multi-line text into a single space-separated line, trimming each line and dropping blank
/// lines.
pub fn join_lines(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for line in input.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(trimmed);
    }
    out
}

/// Strip common tracking query parameters from an HTTP(S) URL while preserving functional query
/// parameters (such as YouTube `v=` / `t=`, search `q=`, `page=`, `id=`) and any `#fragment`.
///
/// Returns the trimmed input unchanged when it has no query string or no matching tracking params.
pub fn strip_tracking_params(url: &str) -> String {
    let trimmed = url.trim();
    let (before_frag, fragment) = match trimmed.split_once('#') {
        Some((before, frag)) => (before, Some(frag)),
        None => (trimmed, None),
    };
    let Some((base, query)) = before_frag.split_once('?') else {
        return trimmed.to_owned();
    };
    if query.is_empty() {
        return trimmed.to_owned();
    }

    let host = extract_lowercase_host(base);
    let mut kept = Vec::new();
    let mut removed_any = false;

    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let key = pair.split_once('=').map_or(pair, |(k, _)| k);
        if is_tracking_param(host.as_deref(), key) {
            removed_any = true;
        } else {
            kept.push(pair);
        }
    }

    if !removed_any {
        return trimmed.to_owned();
    }

    let mut out = String::with_capacity(trimmed.len());
    out.push_str(base);
    if !kept.is_empty() {
        out.push('?');
        for (i, pair) in kept.iter().enumerate() {
            if i > 0 {
                out.push('&');
            }
            out.push_str(pair);
        }
    }
    if let Some(frag) = fragment {
        out.push('#');
        out.push_str(frag);
    }
    out
}

fn extract_lowercase_host(base: &str) -> Option<String> {
    let rest = base
        .split_once("://")
        .map(|(_, after)| after)
        .unwrap_or(base);
    let authority = rest.split('/').next()?;
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    let host = if host_port.starts_with('[') {
        host_port.split(']').next()?.trim_start_matches('[')
    } else {
        host_port.split(':').next()?
    };
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

fn is_tracking_param(host: Option<&str>, key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    if lower.starts_with("utm_") {
        return true;
    }
    if matches!(
        lower.as_str(),
        "fbclid"
            | "gclid"
            | "gbraid"
            | "wbraid"
            | "dclid"
            | "msclkid"
            | "mc_cid"
            | "mc_eid"
            | "igshid"
            | "igsh"
            | "si"
            | "ref"
            | "ref_src"
            | "ref_url"
            | "_hsenc"
            | "_hsmi"
            | "yclid"
            | "wickedid"
            | "oly_anon_id"
            | "oly_enc_id"
            | "vero_id"
            | "mkt_tok"
            | "twclid"
            | "li_fat_id"
            | "ttclid"
            | "sccid"
            | "s_cid"
            | "fb_action_ids"
            | "fb_action_types"
            | "fb_source"
            | "fb_ref"
    ) {
        return true;
    }

    // Host-scoped short tracker keys (`s`, `t` on Twitter/X; avoid stripping functional `t=` on
    // YouTube timestamps or `s=` on search pages).
    if let Some(h) = host {
        let is_twitter = h == "twitter.com"
            || h.ends_with(".twitter.com")
            || h == "x.com"
            || h.ends_with(".x.com");
        if is_twitter && matches!(lower.as_str(), "s" | "t") {
            return true;
        }
    }

    false
}

/// Parse `#RGB`, `#RRGGBB`, `#RRGGBBAA`, or integer `rgb(r, g, b)` into `(r, g, b, a)`.
pub fn parse_color_rgba(input: &str) -> Option<(u8, u8, u8, u8)> {
    let hex = crate::kind::normalize_color(input)?;
    let r = u8::from_str_radix(&hex[1..3], 16).ok()?;
    let g = u8::from_str_radix(&hex[3..5], 16).ok()?;
    let b = u8::from_str_radix(&hex[5..7], 16).ok()?;
    let a = if hex.len() == 9 {
        u8::from_str_radix(&hex[7..9], 16).ok()?
    } else {
        255
    };
    Some((r, g, b, a))
}

/// Format a color as uppercase `#RRGGBB` (or `#RRGGBBAA` when non-opaque).
pub fn color_to_hex(input: &str) -> Option<String> {
    if let Some(hex) = normalize_hex(input) {
        return Some(hex);
    }
    let (r, g, b, a) = parse_color_rgba(input)?;
    if a == 255 {
        Some(format!("#{r:02X}{g:02X}{b:02X}"))
    } else {
        Some(format!("#{r:02X}{g:02X}{b:02X}{a:02X}"))
    }
}

/// Format a color as `rgb(r, g, b)` (or `rgba(r, g, b, a)` when non-opaque).
pub fn color_to_rgb(input: &str) -> Option<String> {
    let (r, g, b, a) = parse_color_rgba(input)?;
    if a == 255 {
        Some(format!("rgb({r}, {g}, {b})"))
    } else {
        let alpha = format_css_alpha(a);
        Some(format!("rgba({r}, {g}, {b}, {alpha})"))
    }
}

/// Format a color as `hsl(h, s%, l%)` (or `hsla(h, s%, l%, a)` when non-opaque).
pub fn color_to_hsl(input: &str) -> Option<String> {
    let (r, g, b, a) = parse_color_rgba(input)?;
    let (h, s, l) = rgb_to_hsl(r, g, b);
    if a == 255 {
        Some(format!("hsl({h}, {s}%, {l}%)"))
    } else {
        let alpha = format_css_alpha(a);
        Some(format!("hsla({h}, {s}%, {l}%, {alpha})"))
    }
}

/// Convert 8-bit RGB to rounded `(hue_deg 0..360, sat_pct 0..=100, light_pct 0..=100)`.
pub fn rgb_to_hsl(r: u8, g: u8, b: u8) -> (u16, u8, u8) {
    let rf = f64::from(r) / 255.0;
    let gf = f64::from(g) / 255.0;
    let bf = f64::from(b) / 255.0;

    let max = rf.max(gf).max(bf);
    let min = rf.min(gf).min(bf);
    let delta = max - min;
    let l = (max + min) / 2.0;

    let s = if delta == 0.0 {
        0.0
    } else {
        delta / (1.0 - (2.0 * l - 1.0).abs())
    };

    let h = if delta == 0.0 {
        0.0
    } else if (max - rf).abs() < f64::EPSILON {
        60.0 * (((gf - bf) / delta).rem_euclid(6.0))
    } else if (max - gf).abs() < f64::EPSILON {
        60.0 * (((bf - rf) / delta) + 2.0)
    } else {
        60.0 * (((rf - gf) / delta) + 4.0)
    };

    let h_deg = (h.round() as i32).rem_euclid(360) as u16;
    let s_pct = (s * 100.0).round().clamp(0.0, 100.0) as u8;
    let l_pct = (l * 100.0).round().clamp(0.0, 100.0) as u8;
    (h_deg, s_pct, l_pct)
}

/// Format opacity with enough precision to recover the original 8-bit alpha.
pub fn format_css_alpha(a: u8) -> String {
    let v = f64::from(a) / 255.0;
    let s = format!("{v:.3}");
    s.trim_end_matches('0').trim_end_matches('.').to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_transforms_ascii_and_unicode() {
        assert_eq!(to_uppercase("hello café ß"), "HELLO CAFÉ SS");
        assert_eq!(to_lowercase("HELLO CAFÉ ÜBER"), "hello café über");
        assert_eq!(to_title_case("hello world"), "Hello World");
        assert_eq!(to_title_case("hELLo  wORLd"), "Hello  World");
        assert_eq!(to_title_case("don't stop — café-au-lait"), "Don't Stop — Café-Au-Lait");
        assert_eq!(to_title_case("it’s über cool"), "It’s Über Cool");
        assert_eq!(to_title_case("line one\nline two"), "Line One\nLine Two");

        assert_eq!(
            trim_and_clean_whitespace("  \n\n  hello world  \r\n\r\n\r\n  second line \t \n\n\n\nthird  \n  "),
            "hello world\n\n  second line\n\nthird"
        );
        assert_eq!(trim_and_clean_whitespace("   \n\t  "), "");

        assert_eq!(
            join_lines("  first line \n\n  second line\r\n\tthird line  "),
            "first line second line third line"
        );
        assert_eq!(join_lines("   \n\n  "), "");
    }

    #[test]
    fn strip_tracking_preserves_functional_params_and_fragments() {
        // YouTube: strips `si`, preserves `v` and `t` (timestamp!) and fragment.
        assert_eq!(
            strip_tracking_params(
                "https://www.youtube.com/watch?v=dQw4w9WgXcQ&si=abc123&t=42&utm_source=share#comments"
            ),
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=42#comments"
        );

        // Search + pagination preserved, multiple trackers removed.
        assert_eq!(
            strip_tracking_params(
                "https://example.com/search?q=rust+lang&page=2&utm_medium=email&fbclid=xyz&gclid=123&mc_cid=m1&mc_eid=m2&_hsenc=h1&_hsmi=h2&mkt_tok=tok#top"
            ),
            "https://example.com/search?q=rust+lang&page=2#top"
        );

        // All params were trackers -> removes `?` cleanly while keeping `#frag`.
        assert_eq!(
            strip_tracking_params("https://example.com/post?utm_source=x&fbclid=y&igshid=z#sec"),
            "https://example.com/post#sec"
        );

        // Twitter / X: `s` and `t` are trackers on x.com / twitter.com.
        assert_eq!(
            strip_tracking_params("https://x.com/rustlang/status/123456?s=20&t=abcdef"),
            "https://x.com/rustlang/status/123456"
        );
        assert_eq!(
            strip_tracking_params("https://twitter.com/user/status/99?s=46&t=xyz&lang=en"),
            "https://twitter.com/user/status/99?lang=en"
        );

        // Non-Twitter site: `s=` (WordPress search) and `t=` are preserved!
        assert_eq!(
            strip_tracking_params("https://blog.example.org/?s=slipstream&t=2026&id=7"),
            "https://blog.example.org/?s=slipstream&t=2026&id=7"
        );

        // Additional trackers listed in spec.
        assert_eq!(
            strip_tracking_params(
                "https://shop.example.com/item?id=42&dclid=1&msclkid=2&ref=home&ref_src=twsrc&yclid=3&wickedid=4&oly_anon_id=5&oly_enc_id=6&vero_id=7"
            ),
            "https://shop.example.com/item?id=42"
        );

        // Clean URL with no trackers is an exact no-op.
        assert_eq!(
            strip_tracking_params("https://docs.rs/rusqlite/latest/rusqlite/?search=prepare#items"),
            "https://docs.rs/rusqlite/latest/rusqlite/?search=prepare#items"
        );
        assert_eq!(
            strip_tracking_params("https://example.com/clean#frag"),
            "https://example.com/clean#frag"
        );
    }

    #[test]
    fn color_transforms_hex_rgb_hsl() {
        // Primary & secondary colors + black/white/gray.
        assert_eq!(color_to_hex("#ff0000").as_deref(), Some("#FF0000"));
        assert_eq!(color_to_rgb("#FF0000").as_deref(), Some("rgb(255, 0, 0)"));
        assert_eq!(color_to_hsl("#FF0000").as_deref(), Some("hsl(0, 100%, 50%)"));

        assert_eq!(color_to_rgb("#00FF00").as_deref(), Some("rgb(0, 255, 0)"));
        assert_eq!(color_to_hsl("#00FF00").as_deref(), Some("hsl(120, 100%, 50%)"));

        assert_eq!(color_to_rgb("#0000FF").as_deref(), Some("rgb(0, 0, 255)"));
        assert_eq!(color_to_hsl("#0000FF").as_deref(), Some("hsl(240, 100%, 50%)"));

        assert_eq!(color_to_hsl("#FFFF00").as_deref(), Some("hsl(60, 100%, 50%)"));
        assert_eq!(color_to_hsl("#00FFFF").as_deref(), Some("hsl(180, 100%, 50%)"));
        assert_eq!(color_to_hsl("#FF00FF").as_deref(), Some("hsl(300, 100%, 50%)"));

        assert_eq!(color_to_rgb("#000000").as_deref(), Some("rgb(0, 0, 0)"));
        assert_eq!(color_to_hsl("#000000").as_deref(), Some("hsl(0, 0%, 0%)"));

        assert_eq!(color_to_rgb("#FFFFFF").as_deref(), Some("rgb(255, 255, 255)"));
        assert_eq!(color_to_hsl("#FFFFFF").as_deref(), Some("hsl(0, 0%, 100%)"));

        assert_eq!(color_to_rgb("#808080").as_deref(), Some("rgb(128, 128, 128)"));
        assert_eq!(color_to_hsl("#808080").as_deref(), Some("hsl(0, 0%, 50%)"));

        // Short hex and alpha edge cases.
        assert_eq!(color_to_hex("#0af").as_deref(), Some("#00AAFF"));
        assert_eq!(color_to_rgb("#0af").as_deref(), Some("rgb(0, 170, 255)"));
        assert_eq!(color_to_hsl("#0af").as_deref(), Some("hsl(200, 100%, 50%)"));
        assert_eq!(color_to_rgb("#FF000080").as_deref(), Some("rgba(255, 0, 0, 0.502)"));
        assert_eq!(color_to_hsl("#FF000080").as_deref(), Some("hsla(0, 100%, 50%, 0.502)"));
        assert_eq!(color_to_hex("#FF000080").as_deref(), Some("#FF000080"));

        // Non-color rejected cleanly.
        assert_eq!(color_to_rgb("not-a-color"), None);
        assert_eq!(color_to_hsl("not-a-color"), None);
    }

    #[test]
    fn css_alpha_round_trips_every_byte() {
        for alpha in 0..=u8::MAX {
            let css = format_css_alpha(alpha);
            assert_eq!((css.parse::<f64>().unwrap() * 255.0).round() as u8, alpha, "{css}");
        }
    }

    #[test]
    fn transform_kind_roundtrip_and_dispatch() {
        for kind in [Kind::Text, Kind::Link, Kind::Color, Kind::File, Kind::Image, Kind::Video] {
            for &t in TransformKind::for_kind(kind) {
                assert_eq!(TransformKind::from_id(t.id()), Some(t));
                assert!(!t.label().is_empty());
                assert!(!t.toast_label().is_empty());
            }
        }
        assert_eq!(
            TransformKind::Uppercase.apply("abc").as_deref(),
            Some("ABC")
        );
        assert_eq!(
            TransformKind::ColorRgb.apply("#3B82F6").as_deref(),
            Some("rgb(59, 130, 246)")
        );
    }
}

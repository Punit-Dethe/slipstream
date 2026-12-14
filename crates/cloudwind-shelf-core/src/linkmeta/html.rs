//! A tiny, forgiving extractor for the few `<head>` tags link previews need.
//!
//! Not an HTML parser: it scans tags left to right, skips comments and raw-text elements
//! (`<script>`, `<style>`, ...), and stops at `</head>` or `<body>`. It handles attribute order,
//! single/double/unquoted values, case-insensitive tag and attribute names, and the common
//! character references. Input is assumed to be UTF-8 (invalid bytes become U+FFFD).

/// Longest title kept (in chars); longer ones are cut and end with an ellipsis.
pub const MAX_TITLE_CHARS: usize = 300;
/// Longest attribute value considered for an image URL (bytes).
const MAX_URL_LEN: usize = 4096;
/// Maximum number of `<link rel="*icon*">` entries retained per document `<head>`.
const MAX_ICONS: usize = 16;

/// Color-scheme preference declared via `<link media="(prefers-color-scheme: ...)">`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconScheme {
    /// No explicit color-scheme media query (applies to both light and dark).
    Any,
    /// Explicit `prefers-color-scheme: light`.
    Light,
    /// Explicit `prefers-color-scheme: dark`.
    Dark,
}

/// One icon `<link>` candidate discovered in `<head>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HtmlIcon {
    pub href: String,
    pub scheme: IconScheme,
    /// Best parsed pixel side from `sizes` (e.g. `32` for `"32x32"`), or `None` if unsized.
    pub size: Option<u32>,
    /// `apple-touch-icon` / `apple-touch-icon-precomposed`.
    pub is_apple_touch: bool,
    /// SVG icon (`type="image/svg+xml"`, `.svg` path, or `data:image/svg`).
    pub is_svg: bool,
}

/// What the extractor found in a page's `<head>`. Every scalar field is the first occurrence.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HtmlMeta {
    /// `<title>` text, decoded and whitespace-collapsed.
    pub title: Option<String>,
    pub og_title: Option<String>,
    pub twitter_title: Option<String>,
    pub description: Option<String>,
    pub og_description: Option<String>,
    pub twitter_description: Option<String>,
    pub og_image: Option<String>,
    pub og_image_secure_url: Option<String>,
    pub og_image_url: Option<String>,
    pub twitter_image: Option<String>,
    /// First declared raster `<link rel="icon">` (or first icon if only SVG was declared).
    pub icon: Option<String>,
    /// All declared icon links (`icon`, `shortcut icon`, `alternate icon`, `apple-touch-icon`)
    /// with their color-scheme media query and declared pixel sizes.
    pub icons: Vec<HtmlIcon>,
    /// `<base href>`, for resolving relative URLs.
    pub base_href: Option<String>,
}

impl HtmlMeta {
    /// `og:title`, else `<title>`, else `twitter:title`.
    pub fn best_title(&self) -> Option<&str> {
        self.og_title
            .as_deref()
            .or(self.title.as_deref())
            .or(self.twitter_title.as_deref())
    }

    pub fn best_description(&self) -> Option<&str> {
        self.og_description.as_deref()
            .or(self.twitter_description.as_deref())
            .or(self.description.as_deref())
    }

    /// `og:image`, else `og:image:secure_url`, else `og:image:url`, else `twitter:image`
    /// (unresolved; may be relative).
    pub fn best_image(&self) -> Option<&str> {
        self.og_image
            .as_deref()
            .or(self.og_image_secure_url.as_deref())
            .or(self.og_image_url.as_deref())
            .or(self.twitter_image.as_deref())
    }

    /// Fetchable raster icon URLs ordered from best to worst for `scheme` (skipping SVG and
    /// inline `data:` URLs).
    ///
    /// - `IconScheme::Dark`: returns ONLY explicit `prefers-color-scheme: dark` icons (so callers
    ///   know whether the site actually ships a dedicated dark-mode icon).
    /// - `IconScheme::Light` / `IconScheme::Any`: prefers explicit `light` icons, then scheme-agnostic
    ///   icons, excluding explicit `dark`-only icons.
    pub fn ranked_icons(&self, scheme: IconScheme) -> Vec<&str> {
        let mut scored: Vec<(i32, usize, &str)> = self
            .icons
            .iter()
            .enumerate()
            .filter(|(_, icon)| !icon.is_svg && is_fetchable_icon_href(&icon.href))
            .filter(|(_, icon)| match scheme {
                IconScheme::Dark => icon.scheme == IconScheme::Dark,
                IconScheme::Light | IconScheme::Any => icon.scheme != IconScheme::Dark,
            })
            .map(|(idx, icon)| {
                let mut score: i32 = 0;
                if scheme == IconScheme::Light && icon.scheme == IconScheme::Light {
                    score += 1000;
                }
                score += match (icon.is_apple_touch, icon.size) {
                    // Ideal crisp raster icon for 36dp (72–108px @ 2-3x) cards: 48..=192px.
                    (false, Some(sz @ 48..=192)) => 500 + (192 - sz.abs_diff(96) as i32),
                    (false, Some(sz @ 32..=47)) => 420 + sz as i32,
                    (false, Some(193..=512)) => 390,
                    // Apple touch icons are usually high-res (120–180px PNG), crisp fallback.
                    (true, Some(sz)) if sz >= 32 => 360 + (180 - sz.abs_diff(180).min(180) as i32) / 4,
                    (true, None) => 350,
                    // Unsized standard icons are often 32px PNGs or multi-size `.ico` bundles.
                    (false, None) => 300,
                    (false, Some(sz)) if sz < 32 => 200 + sz as i32,
                    (false, Some(_)) => 150,
                    (true, Some(sz)) => 180 + sz as i32,
                };
                if icon_prefers_png_or_webp(&icon.href) {
                    score += 20;
                }
                (score, idx, icon.href.as_str())
            })
            .collect();

        // Higher score first; tie-break by earlier document order.
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

        let mut out = Vec::with_capacity(scored.len());
        for (_, _, href) in scored {
            if !out.contains(&href) {
                out.push(href);
            }
        }
        out
    }
}

/// Extract preview metadata from (the start of) an HTML document.
pub fn extract(html: &[u8]) -> HtmlMeta {
    let text = String::from_utf8_lossy(html);
    let s: &str = &text;
    let mut meta = HtmlMeta::default();
    let mut i = 0;
    while let Some(off) = s[i..].find('<') {
        let p = i + off;
        let rest = &s[p..];
        if rest.starts_with("<!--") {
            i = match s[p + 4..].find("-->") {
                Some(e) => p + 4 + e + 3,
                None => break,
            };
            continue;
        }
        if rest.starts_with("<!") || rest.starts_with("<?") {
            i = skip_past_gt(s, p + 2);
            continue;
        }
        if let Some(after) = rest.strip_prefix("</") {
            let name = tag_name(after);
            if name == "head" {
                break;
            }
            i = skip_past_gt(s, p + 2);
            continue;
        }
        let name = tag_name(&rest[1..]);
        if name.is_empty() {
            i = p + 1;
            continue;
        }
        let (attrs, end) = parse_attrs(s, p + 1 + name.len());
        i = end;
        match name.as_str() {
            "body" => break,
            "title" => {
                let (inner, next) = raw_text(s, end, "title");
                if meta.title.is_none() {
                    meta.title = clean_text(&decode_entities(inner));
                }
                i = next;
            }
            "script" | "style" | "template" | "textarea" | "xmp" | "noframes" => {
                i = raw_text(s, end, &name).1;
            }
            "meta" => apply_meta(&mut meta, &attrs),
            "link" => apply_link(&mut meta, &attrs),
            "base" if meta.base_href.is_none() => {
                meta.base_href = attr(&attrs, "href").and_then(clean_url);
            }
            _ => {}
        }
    }
    meta
}

fn apply_meta(meta: &mut HtmlMeta, attrs: &[(String, String)]) {
    if let Some(itemprop) = attr(attrs, "itemprop") {
        if itemprop.trim().eq_ignore_ascii_case("image") {
            if let Some(href) = attr(attrs, "content").and_then(clean_url) {
                push_meta_icon(meta, href);
            }
        }
    }
    let Some(key) = attr(attrs, "property").or_else(|| attr(attrs, "name")) else {
        return;
    };
    let Some(content) = attr(attrs, "content") else {
        return;
    };
    let key = key.trim().to_ascii_lowercase();
    if key == "msapplication-tileimage" {
        if let Some(href) = clean_url(content) {
            push_meta_icon(meta, href);
        }
        return;
    }
    let (slot, is_url) = match key.as_str() {
        "og:title" => (&mut meta.og_title, false),
        "twitter:title" => (&mut meta.twitter_title, false),
        "description" => (&mut meta.description, false),
        "og:description" => (&mut meta.og_description, false),
        "twitter:description" => (&mut meta.twitter_description, false),
        "og:image" => (&mut meta.og_image, true),
        "og:image:secure_url" => (&mut meta.og_image_secure_url, true),
        "og:image:url" => (&mut meta.og_image_url, true),
        "twitter:image" | "twitter:image:src" => (&mut meta.twitter_image, true),
        _ => return,
    };
    if slot.is_none() {
        *slot = if is_url {
            clean_url(content)
        } else {
            clean_text(content)
        };
    }
}

fn push_meta_icon(meta: &mut HtmlMeta, href: String) {
    let is_svg = is_svg_icon(&href, None);
    if meta.icons.len() < MAX_ICONS {
        meta.icons.push(HtmlIcon {
            href,
            scheme: IconScheme::Any,
            size: None,
            is_apple_touch: true,
            is_svg,
        });
    }
}

fn apply_link(meta: &mut HtmlMeta, attrs: &[(String, String)]) {
    let Some(rel) = attr(attrs, "rel") else {
        return;
    };
    let mut is_icon = false;
    let mut is_apple_touch = false;
    for token in rel.split_ascii_whitespace() {
        if token.eq_ignore_ascii_case("icon") {
            is_icon = true;
        } else if token.eq_ignore_ascii_case("apple-touch-icon")
            || token.eq_ignore_ascii_case("apple-touch-icon-precomposed")
            || token.eq_ignore_ascii_case("fluid-icon")
        {
            is_apple_touch = true;
        }
    }
    if !is_icon && !is_apple_touch {
        return;
    }
    let Some(href) = attr(attrs, "href").and_then(clean_url) else {
        return;
    };
    let mime = attr(attrs, "type");
    let is_svg = is_svg_icon(&href, mime);
    let scheme = attr(attrs, "media").map_or(IconScheme::Any, parse_icon_scheme);
    let size = attr(attrs, "sizes").and_then(parse_icon_size);

    if is_icon {
        let should_set_legacy = match meta.icon.as_deref() {
            None => true,
            Some(prev) => {
                // Upgrade legacy `meta.icon` if the earlier entry was an unfetchable SVG/data URI
                // and this one is a raster icon.
                (is_svg_icon(prev, None) || !is_fetchable_icon_href(prev))
                    && !is_svg
                    && is_fetchable_icon_href(&href)
            }
        };
        if should_set_legacy {
            meta.icon = Some(href.clone());
        }
    }

    if meta.icons.len() < MAX_ICONS {
        meta.icons.push(HtmlIcon {
            href,
            scheme,
            size,
            is_apple_touch,
            is_svg,
        });
    }
}

fn is_fetchable_icon_href(href: &str) -> bool {
    let lower = href.trim_start().to_ascii_lowercase();
    !lower.starts_with("data:") && !lower.starts_with("javascript:") && !lower.starts_with("blob:")
}

fn is_svg_icon(href: &str, mime: Option<&str>) -> bool {
    if mime.is_some_and(|m| m.to_ascii_lowercase().contains("svg")) {
        return true;
    }
    let trimmed = href.trim();
    if trimmed.len() >= 14 && trimmed[..14].eq_ignore_ascii_case("data:image/svg") {
        return true;
    }
    let path = trimmed
        .split_once('#')
        .map_or(trimmed, |(p, _)| p)
        .split_once('?')
        .map_or(trimmed, |(p, _)| p);
    path.len() >= 4 && path[path.len() - 4..].eq_ignore_ascii_case(".svg")
}

fn icon_prefers_png_or_webp(href: &str) -> bool {
    let path = href
        .split_once('#')
        .map_or(href, |(p, _)| p)
        .split_once('?')
        .map_or(href, |(p, _)| p);
    (path.len() >= 4 && path[path.len() - 4..].eq_ignore_ascii_case(".png"))
        || (path.len() >= 5 && path[path.len() - 5..].eq_ignore_ascii_case(".webp"))
}

fn parse_icon_scheme(media: &str) -> IconScheme {
    let lower = media.to_ascii_lowercase();
    let Some(pos) = lower.find("prefers-color-scheme") else {
        return IconScheme::Any;
    };
    let rest = lower[pos + "prefers-color-scheme".len()..].trim_start();
    let Some(rest) = rest.strip_prefix(':') else {
        return IconScheme::Any;
    };
    let val = rest.trim_start();
    if val.starts_with("dark") {
        IconScheme::Dark
    } else if val.starts_with("light") {
        IconScheme::Light
    } else {
        IconScheme::Any
    }
}

fn parse_icon_size(sizes: &str) -> Option<u32> {
    let mut best: Option<u32> = None;
    for token in sizes.split_ascii_whitespace() {
        let Some((w, h)) = token.split_once(['x', 'X']) else {
            continue;
        };
        let (Ok(w), Ok(h)) = (w.parse::<u32>(), h.parse::<u32>()) else {
            continue;
        };
        if w == 0 || h == 0 {
            continue;
        }
        let dim = w.min(h);
        best = match best {
            None => Some(dim),
            Some(prev) => {
                // Prefer sizes inside the crisp 48..=192 range (closest to 96), else larger.
                let in_ideal = |d: u32| (48..=192).contains(&d);
                let pick_new = match (in_ideal(prev), in_ideal(dim)) {
                    (false, true) => true,
                    (true, false) => false,
                    (true, true) => dim.abs_diff(96) < prev.abs_diff(96),
                    (false, false) => dim > prev,
                };
                Some(if pick_new { dim } else { prev })
            }
        };
    }
    best
}

fn attr<'a>(attrs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_str())
}

/// Lower-cased tag name at the start of `s` (`[A-Za-z][A-Za-z0-9:-]*`), or empty.
fn tag_name(s: &str) -> String {
    let b = s.as_bytes();
    if b.first().is_none_or(|c| !c.is_ascii_alphabetic()) {
        return String::new();
    }
    let n = b
        .iter()
        .take_while(|c| c.is_ascii_alphanumeric() || **c == b'-' || **c == b':')
        .count();
    s[..n].to_ascii_lowercase()
}

/// Index just past the next `>` at or after `from` (or the end of input).
fn skip_past_gt(s: &str, from: usize) -> usize {
    s[from..].find('>').map_or(s.len(), |e| from + e + 1)
}

/// Parse attributes from `from` up to the closing `>`; values are entity-decoded, names are
/// lower-cased. Returns the attributes and the index just past `>`.
fn parse_attrs(s: &str, from: usize) -> (Vec<(String, String)>, usize) {
    let b = s.as_bytes();
    let mut attrs = Vec::new();
    let mut i = from;
    loop {
        while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b'/') {
            i += 1;
        }
        if i >= b.len() {
            return (attrs, b.len());
        }
        if b[i] == b'>' {
            return (attrs, i + 1);
        }
        let start = i;
        while i < b.len() && !b[i].is_ascii_whitespace() && !matches!(b[i], b'=' | b'>' | b'/') {
            i += 1;
        }
        let name = s[start..i].to_ascii_lowercase();
        let mut j = i;
        while j < b.len() && b[j].is_ascii_whitespace() {
            j += 1;
        }
        let mut value = String::new();
        if j < b.len() && b[j] == b'=' {
            j += 1;
            while j < b.len() && b[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < b.len() && (b[j] == b'"' || b[j] == b'\'') {
                let q = b[j];
                let vs = j + 1;
                let ve = b[vs..]
                    .iter()
                    .position(|c| *c == q)
                    .map_or(b.len(), |e| vs + e);
                value = decode_entities(&s[vs..ve]);
                j = (ve + 1).min(b.len());
            } else {
                let vs = j;
                while j < b.len() && !b[j].is_ascii_whitespace() && b[j] != b'>' {
                    j += 1;
                }
                value = decode_entities(&s[vs..j]);
            }
            i = j;
        }
        if !name.is_empty() && attrs.len() < 64 {
            attrs.push((name, value));
        }
    }
}

/// Text from `from` up to `</name` (case-insensitive), and the index past that end tag.
fn raw_text<'a>(s: &'a str, from: usize, name: &str) -> (&'a str, usize) {
    let needle = format!("</{name}");
    match find_ci(s.as_bytes(), from, needle.as_bytes()) {
        Some(e) => (&s[from..e], skip_past_gt(s, e + needle.len())),
        None => (&s[from..], s.len()),
    }
}

/// Case-insensitive search for an ASCII, lower-case `needle` in `hay[from..]`. Matches always
/// start on a char boundary because ASCII bytes never occur inside multi-byte UTF-8 sequences.
pub(crate) fn find_ci(hay: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    (from..=hay.len() - needle.len()).find(|&k| {
        hay[k..k + needle.len()]
            .iter()
            .zip(needle)
            .all(|(a, b)| a.to_ascii_lowercase() == *b)
    })
}

/// Collapse runs of whitespace to one space, trim, cap the length; `None` if empty.
pub(super) fn clean_text(s: &str) -> Option<String> {
    let mut collapsed: String = s
        .split_whitespace()
        .enumerate()
        .flat_map(|(index, word)| (index > 0).then_some(' ').into_iter().chain(word.chars()))
        .take(MAX_TITLE_CHARS + 1)
        .collect();
    if collapsed.is_empty() {
        return None;
    }
    if collapsed.chars().count() > MAX_TITLE_CHARS {
        collapsed.pop();
        collapsed.pop();
        collapsed.push('…');
    }
    Some(collapsed)
}

/// Trim a URL-ish attribute value; `None` if empty or absurdly long.
fn clean_url(s: &str) -> Option<String> {
    let t = s.trim();
    (!t.is_empty() && t.len() <= MAX_URL_LEN).then(|| t.to_owned())
}

/// Decode `&amp; &lt; &gt; &quot; &apos; &nbsp;` and numeric references (`&#39;`, `&#x27;`).
/// Unknown or unterminated references are kept as written.
pub fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(p) = rest.find('&') {
        out.push_str(&rest[..p]);
        let tail = &rest[p..];
        let semi = tail.as_bytes().iter().take(12).position(|c| *c == b';');
        let decoded = semi.and_then(|e| decode_one(&tail[1..e]).map(|c| (c, e + 1)));
        match decoded {
            Some((c, used)) => {
                out.push(c);
                rest = &tail[used..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn decode_one(name: &str) -> Option<char> {
    if let Some(num) = name.strip_prefix('#') {
        let code = match num.strip_prefix(['x', 'X']) {
            Some(hex) => u32::from_str_radix(hex, 16).ok()?,
            None => num.parse::<u32>().ok()?,
        };
        return Some(match char::from_u32(code) {
            Some(c) if code != 0 => c,
            _ => char::REPLACEMENT_CHARACTER,
        });
    }
    Some(match name {
        "amp" | "AMP" => '&',
        "lt" | "LT" => '<',
        "gt" | "GT" => '>',
        "quot" | "QUOT" => '"',
        "apos" => '\'',
        "nbsp" => '\u{a0}',
        _ => return None,
    })
}

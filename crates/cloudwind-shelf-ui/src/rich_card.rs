//! Lightweight HTML / RTF parser for formatted Rich Text shelf card previews.
//!
//! Produces up to 4 bottom-aligned styled lines (bold, italic, underline, inline links,
//! headings, bullet lists, and editorial serif fonts) matching the Figma card catalog.
//! Input is strictly bounded to the first 16 KiB and cached in a small LRU (max 32 entries)
//! that is cleared whenever the shelf hides.

use std::collections::HashMap;

use cloudwind_shelf_core::{ItemId, RichFormats};

const MAX_RICH_PARSE_BYTES: usize = 16 * 1024;
const MAX_RICH_LINES: usize = 4;
const MAX_CACHED_RICH: usize = 32;

/// Visual line width budget in proportional character units for a Default (188px) card's
/// 166px content column.
const BODY_LINE_UNITS: f32 = 24.5;
const HEADING_LINE_UNITS: f32 = 18.5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct InlineStyle {
    bold: bool,
    italic: bool,
    underline: bool,
    is_link: bool,
    serif: bool,
    heading: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RichSpanData {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub is_link: bool,
    pub serif: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RichLineData {
    pub is_heading: bool,
    pub is_serif: bool,
    pub spans: Vec<RichSpanData>,
}

#[derive(Debug, Clone)]
struct ParsedBlock {
    is_heading: bool,
    is_bullet: bool,
    spans: Vec<RichSpanData>,
}

/// Bounded LRU cache of parsed rich-text card previews. Cleared when the shelf hides.
#[derive(Default)]
pub struct RichPreviewCache {
    entries: HashMap<ItemId, (u64, Option<Vec<RichLineData>>)>,
    seq: u64,
}

impl RichPreviewCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.seq = 0;
    }

    pub fn invalidate(&mut self, id: &ItemId) {
        self.entries.remove(id);
    }

    pub fn get_or_parse<F>(&mut self, id: &ItemId, load_formats: F) -> Option<&[RichLineData]>
    where
        F: FnOnce() -> Option<RichFormats>,
    {
        if self.entries.contains_key(id) {
            self.seq += 1;
            let seq = self.seq;
            if let Some(entry) = self.entries.get_mut(id) {
                entry.0 = seq;
            }
            return self.entries.get(id).and_then(|(_, v)| v.as_deref());
        }
        let parsed = load_formats().and_then(|f| parse_rich_preview(&f));
        if self.entries.len() >= MAX_CACHED_RICH {
            if let Some(oldest_key) = self
                .entries
                .iter()
                .min_by_key(|(_, (used, _))| *used)
                .map(|(k, _)| k.clone())
            {
                self.entries.remove(&oldest_key);
            }
        }
        self.seq += 1;
        self.entries.insert(id.clone(), (self.seq, parsed));
        self.entries.get(id).and_then(|(_, v)| v.as_deref())
    }
}

/// Parse HTML (preferred) or RTF from [`RichFormats`] into up to 4 formatted visual lines.
///
/// Returns `None` when the payload has no meaningful rich formatting (so plain unstyled HTML
/// wrappers fall back to native Slint word-wrap rendering).
pub fn parse_rich_preview(formats: &RichFormats) -> Option<Vec<RichLineData>> {
    parse_rich_preview_with_budget(formats, MAX_RICH_LINES, BODY_LINE_UNITS, HEADING_LINE_UNITS)
}

/// Parse HTML or RTF into up to `max_lines` formatted visual lines using custom width budgets
/// (used by the Quick Look preview panel with a wider column than shelf cards).
pub fn parse_rich_preview_with_budget(
    formats: &RichFormats,
    max_lines: usize,
    body_units: f32,
    heading_units: f32,
) -> Option<Vec<RichLineData>> {
    if let Some(html_bytes) = formats.html.as_deref() {
        let slice = truncate_utf8_prefix(html_bytes, MAX_RICH_PARSE_BYTES);
        let html = String::from_utf8_lossy(slice);
        if let Some(lines) = parse_html_preview_with_budget(&html, max_lines, body_units, heading_units) {
            return Some(lines);
        }
    }
    if let Some(rtf_bytes) = formats.rtf.as_deref() {
        let slice = &rtf_bytes[..rtf_bytes.len().min(MAX_RICH_PARSE_BYTES)];
        let rtf = String::from_utf8_lossy(slice);
        if let Some(lines) = parse_rtf_preview_with_budget(&rtf, max_lines, body_units, heading_units) {
            return Some(lines);
        }
    }
    None
}

fn truncate_utf8_prefix(bytes: &[u8], max_len: usize) -> &[u8] {
    if bytes.len() <= max_len {
        return bytes;
    }
    let mut end = max_len;
    while end > 0 && (bytes[end] & 0b1100_0000) == 0b1000_0000 {
        end -= 1;
    }
    &bytes[..end]
}

/// Extract the body fragment from Windows `CF_HTML` or regular HTML.
fn extract_html_fragment(raw: &str) -> &str {
    // Windows CF_HTML wraps the selection with <!--StartFragment--> ... <!--EndFragment-->.
    if let Some(start_pos) = find_ascii_ci(raw, "<!--startfragment-->") {
        let after = &raw[start_pos + "<!--startfragment-->".len()..];
        if let Some(end_pos) = find_ascii_ci(after, "<!--endfragment-->") {
            return &after[..end_pos];
        }
        return after;
    }
    // Strip CF_HTML header lines if present without fragment comments.
    if raw.starts_with("Version:") {
        if let Some(lt) = raw.find('<') {
            return &raw[lt..];
        }
    }
    raw
}

fn find_ascii_ci(haystack: &str, needle_lower: &str) -> Option<usize> {
    let h = haystack.as_bytes();
    let n = needle_lower.as_bytes();
    if n.is_empty() || h.len() < n.len() {
        return None;
    }
    for i in 0..=(h.len() - n.len()) {
        if h[i..i + n.len()]
            .iter()
            .zip(n.iter())
            .all(|(a, b)| a.to_ascii_lowercase() == *b)
        {
            return Some(i);
        }
    }
    None
}

fn parse_html_preview_with_budget(
    raw: &str,
    max_lines: usize,
    body_units: f32,
    heading_units: f32,
) -> Option<Vec<RichLineData>> {
    let frag = extract_html_fragment(raw);
    let bytes = frag.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    let mut style_stack: Vec<(String, InlineStyle)> = vec![(String::new(), InlineStyle::default())];
    let mut blocks: Vec<ParsedBlock> = Vec::new();
    let mut current = ParsedBlock {
        is_heading: false,
        is_bullet: false,
        spans: Vec::new(),
    };
    let mut skip_tag: Option<String> = None;

    let flush_block = |blocks: &mut Vec<ParsedBlock>, cur: &mut ParsedBlock| {
        trim_block_edges(cur);
        if !cur.spans.is_empty() {
            blocks.push(cur.clone());
        }
        cur.is_heading = false;
        cur.is_bullet = false;
        cur.spans.clear();
    };

    while i < len && blocks.len() < max_lines + 4 {
        if bytes[i] == b'<' {
            // HTML comment: <!-- ... -->
            if frag[i..].starts_with("<!--") {
                if let Some(end) = frag[i + 4..].find("-->") {
                    i += 4 + end + 3;
                    continue;
                } else {
                    break;
                }
            }
            // Find closing `>` respecting quoted attribute strings
            let Some(close_rel) = find_tag_close(&frag[i..]) else {
                break;
            };
            let tag_inner = frag[i + 1..i + close_rel].trim();
            i += close_rel + 1;

            if tag_inner.is_empty() || tag_inner.starts_with('!') || tag_inner.starts_with('?') {
                continue;
            }

            let is_closing = tag_inner.starts_with('/');
            let is_self_closing = tag_inner.ends_with('/');
            let body = tag_inner
                .trim_start_matches('/')
                .trim_end_matches('/')
                .trim();
            let name_end = body
                .find(|c: char| c.is_ascii_whitespace() || c == '/')
                .unwrap_or(body.len());
            let tag_name = body[..name_end].to_ascii_lowercase();
            let attrs = body[name_end..].trim();

            if let Some(ref skipping) = skip_tag {
                if is_closing && tag_name == *skipping {
                    skip_tag = None;
                }
                continue;
            }

            if !is_closing
                && !is_self_closing
                && matches!(
                    tag_name.as_str(),
                    "style" | "script" | "head" | "noscript" | "svg" | "title"
                )
            {
                skip_tag = Some(tag_name);
                continue;
            }

            if tag_name == "br" {
                flush_block(&mut blocks, &mut current);
                continue;
            }

            let is_block = matches!(
                tag_name.as_str(),
                "p" | "div"
                    | "h1"
                    | "h2"
                    | "h3"
                    | "h4"
                    | "h5"
                    | "h6"
                    | "li"
                    | "blockquote"
                    | "pre"
                    | "tr"
                    | "section"
                    | "article"
                    | "header"
                    | "footer"
                    | "hr"
                    | "ul"
                    | "ol"
            );

            if is_closing {
                if is_block {
                    flush_block(&mut blocks, &mut current);
                }
                if let Some(pos) = style_stack
                    .iter()
                    .rposition(|(name, _)| *name == tag_name)
                {
                    if pos > 0 {
                        style_stack.truncate(pos);
                    }
                }
                continue;
            }

            if is_block {
                flush_block(&mut blocks, &mut current);
            }

            let mut next_style = style_stack.last().map(|(_, s)| *s).unwrap_or_default();
            match tag_name.as_str() {
                "b" | "strong" => next_style.bold = true,
                "i" | "em" | "cite" => next_style.italic = true,
                "u" | "ins" => next_style.underline = true,
                "a" => {
                    next_style.is_link = true;
                    next_style.underline = true;
                }
                "h1" | "h2" | "h3" => {
                    next_style.heading = true;
                    next_style.bold = true;
                    current.is_heading = true;
                }
                "h4" | "h5" | "h6" => {
                    next_style.bold = true;
                }
                "li" => {
                    current.is_bullet = true;
                }
                _ => {}
            }

            apply_html_attrs(&tag_name, attrs, &mut next_style);
            if next_style.heading && current.spans.is_empty() {
                current.is_heading = true;
            }

            if !is_self_closing {
                style_stack.push((tag_name, next_style));
            }
            continue;
        }

        // Plain text segment until next `<`
        let next_lt = frag[i..].find('<').map_or(len, |rel| i + rel);
        if skip_tag.is_none() {
            let raw_text = &frag[i..next_lt];
            let decoded = decode_html_entities(raw_text);
            let collapsed = collapse_html_ws(&decoded);
            if !collapsed.is_empty() {
                let st = style_stack.last().map(|(_, s)| *s).unwrap_or_default();
                if st.heading && current.spans.is_empty() {
                    current.is_heading = true;
                }
                push_block_text(&mut current, &collapsed, st);
            }
        }
        i = next_lt;
    }

    flush_block(&mut blocks, &mut current);
    finalize_blocks(blocks, max_lines, body_units, heading_units)
}

fn find_tag_close(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut quote: Option<u8> = None;
    for (idx, &b) in bytes.iter().enumerate().skip(1) {
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'>' {
            return Some(idx);
        }
    }
    None
}

fn apply_html_attrs(tag_name: &str, attrs: &str, style: &mut InlineStyle) {
    if attrs.is_empty() {
        return;
    }
    if tag_name == "font" {
        if let Some(face) = extract_attr(attrs, "face") {
            if is_serif_font_family(&face) {
                style.serif = true;
            }
        }
    }
    if let Some(css) = extract_attr(attrs, "style") {
        for decl in css.split(';') {
            let Some((prop, val)) = decl.split_once(':') else {
                continue;
            };
            let prop = prop.trim().to_ascii_lowercase();
            let val = val.trim().to_ascii_lowercase();
            match prop.as_str() {
                "font-weight" => {
                    if val.contains("bold")
                        || val
                            .trim_end_matches("!important")
                            .trim()
                            .parse::<u16>()
                            .is_ok_and(|w| w >= 600)
                    {
                        style.bold = true;
                    } else if val.contains("normal")
                        || val
                            .trim_end_matches("!important")
                            .trim()
                            .parse::<u16>()
                            .is_ok_and(|w| w <= 450)
                    {
                        style.bold = false;
                    }
                }
                "font-style" => {
                    if val.contains("italic") || val.contains("oblique") {
                        style.italic = true;
                    } else if val.contains("normal") {
                        style.italic = false;
                    }
                }
                "text-decoration" | "text-decoration-line" => {
                    if val.contains("underline") {
                        style.underline = true;
                    } else if val.contains("none") {
                        style.underline = false;
                    }
                }
                "font-family" => {
                    if is_serif_font_family(&val) {
                        style.serif = true;
                    }
                }
                "font-size" => {
                    let clean = val.trim_end_matches("!important").trim();
                    if let Some(px) = clean.strip_suffix("px").and_then(|n| n.trim().parse::<f32>().ok()) {
                        if px >= 15.0 {
                            style.heading = true;
                        }
                    } else if let Some(pt) = clean.strip_suffix("pt").and_then(|n| n.trim().parse::<f32>().ok()) {
                        if pt >= 12.0 {
                            style.heading = true;
                        }
                    } else if let Some(em) = clean
                        .strip_suffix("rem")
                        .or_else(|| clean.strip_suffix("em"))
                        .and_then(|n| n.trim().parse::<f32>().ok())
                    {
                        if em >= 1.15 {
                            style.heading = true;
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

fn is_serif_font_family(val: &str) -> bool {
    let lower = val.to_ascii_lowercase().replace("sans-serif", "");
    lower.contains("georgia")
        || lower.contains("times")
        || lower.contains("garamond")
        || lower.contains("baskerville")
        || lower.contains("palatino")
        || lower.contains("cambria")
        || lower.contains("playfair")
        || lower.contains("merriweather")
        || lower.contains("lora")
        || lower.contains("bookman")
        || lower.contains("serif")
}

fn extract_attr(attrs: &str, target: &str) -> Option<String> {
    let bytes = attrs.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    while i < len {
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let name_start = i;
        while i < len && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' {
            i += 1;
        }
        let name = &attrs[name_start..i];
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len {
            break;
        }
        let val = if bytes[i] == b'"' || bytes[i] == b'\'' {
            let q = bytes[i];
            i += 1;
            let val_start = i;
            while i < len && bytes[i] != q {
                i += 1;
            }
            let v = &attrs[val_start..i];
            if i < len {
                i += 1;
            }
            v
        } else {
            let val_start = i;
            while i < len && !bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            &attrs[val_start..i]
        };
        if name.eq_ignore_ascii_case(target) {
            return Some(decode_html_entities(val));
        }
    }
    None
}

fn decode_html_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp + 1..];
        if let Some(semi) = rest.find(';').filter(|&p| p <= 12) {
            let entity = &rest[..semi];
            let decoded = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" | "#39" | "#x27" => Some('\''),
                "nbsp" => Some(' '),
                "bull" => Some('•'),
                "mdash" => Some('—'),
                "ndash" => Some('–'),
                "hellip" => Some('…'),
                "rsquo" => Some('’'),
                "lsquo" => Some('‘'),
                "rdquo" => Some('”'),
                "ldquo" => Some('“'),
                _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                    u32::from_str_radix(&entity[2..], 16).ok().and_then(char::from_u32)
                }
                _ if entity.starts_with('#') => {
                    entity[1..].parse::<u32>().ok().and_then(char::from_u32)
                }
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push(ch);
                rest = &rest[semi + 1..];
                continue;
            }
        }
        out.push('&');
    }
    out.push_str(rest);
    out
}

fn collapse_html_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_ws = false;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    out
}

fn push_block_text(block: &mut ParsedBlock, text: &str, style: InlineStyle) {
    if text.is_empty() {
        return;
    }
    // Avoid leading whitespace at the very start of a block, and collapse duplicate spaces across spans.
    let mut slice = text;
    if block.spans.is_empty() {
        slice = slice.trim_start();
    } else if block
        .spans
        .last()
        .is_some_and(|s| s.text.ends_with(' '))
    {
        slice = slice.trim_start();
    }
    if slice.is_empty() {
        return;
    }
    if let Some(last) = block.spans.last_mut() {
        if last.bold == style.bold
            && last.italic == style.italic
            && last.underline == style.underline
            && last.is_link == style.is_link
            && last.serif == style.serif
        {
            last.text.push_str(slice);
            return;
        }
    }
    block.spans.push(RichSpanData {
        text: slice.to_owned(),
        bold: style.bold,
        italic: style.italic,
        underline: style.underline,
        is_link: style.is_link,
        serif: style.serif,
    });
}

fn trim_block_edges(block: &mut ParsedBlock) {
    while let Some(first) = block.spans.first_mut() {
        let trimmed = first.text.trim_start();
        if trimmed.is_empty() {
            block.spans.remove(0);
        } else {
            if trimmed.len() != first.text.len() {
                first.text = trimmed.to_owned();
            }
            break;
        }
    }
    while let Some(last) = block.spans.last_mut() {
        let trimmed = last.text.trim_end();
        if trimmed.is_empty() {
            block.spans.pop();
        } else {
            if trimmed.len() != last.text.len() {
                last.text = trimmed.to_owned();
            }
            break;
        }
    }
}

/// Basic RTF parser for rich-text clips that only carry RTF (no HTML).
fn parse_rtf_preview_with_budget(
    rtf: &str,
    max_lines: usize,
    body_units: f32,
    heading_units: f32,
) -> Option<Vec<RichLineData>> {
    if !rtf.trim_start().starts_with("{\\rtf") {
        return None;
    }
    let bytes = rtf.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    let mut stack: Vec<(InlineStyle, bool)> = vec![(InlineStyle::default(), false)];
    let mut blocks: Vec<ParsedBlock> = Vec::new();
    let mut current = ParsedBlock {
        is_heading: false,
        is_bullet: false,
        spans: Vec::new(),
    };

    let flush_block = |blocks: &mut Vec<ParsedBlock>, cur: &mut ParsedBlock| {
        trim_block_edges(cur);
        if !cur.spans.is_empty() {
            blocks.push(cur.clone());
        }
        cur.is_heading = false;
        cur.is_bullet = false;
        cur.spans.clear();
    };

    while i < len && blocks.len() < max_lines + 4 {
        let (mut style, skipping) = *stack.last().unwrap();
        match bytes[i] {
            b'{' => {
                stack.push((style, skipping));
                i += 1;
            }
            b'}' => {
                if stack.len() > 1 {
                    stack.pop();
                }
                i += 1;
            }
            b'\\' => {
                i += 1;
                if i >= len {
                    break;
                }
                match bytes[i] {
                    b'\\' | b'{' | b'}' => {
                        if !skipping {
                            let ch = bytes[i] as char;
                            push_block_text(&mut current, &ch.to_string(), style);
                        }
                        i += 1;
                    }
                    b'*' => {
                        if let Some(top) = stack.last_mut() {
                            top.1 = true;
                        }
                        i += 1;
                    }
                    b'~' => {
                        if !skipping {
                            push_block_text(&mut current, " ", style);
                        }
                        i += 1;
                    }
                    b'\'' if i + 2 < len => {
                        if !skipping {
                            if let Ok(hex) = u8::from_str_radix(&rtf[i + 1..i + 3], 16) {
                                let ch = char::from(hex);
                                push_block_text(&mut current, &ch.to_string(), style);
                            }
                        }
                        i += 3;
                    }
                    b if b.is_ascii_alphabetic() => {
                        let start = i;
                        while i < len && bytes[i].is_ascii_alphabetic() {
                            i += 1;
                        }
                        let word = &rtf[start..i];
                        let num_start = i;
                        if i < len && bytes[i] == b'-' {
                            i += 1;
                        }
                        while i < len && bytes[i].is_ascii_digit() {
                            i += 1;
                        }
                        let param: Option<i32> = if i > num_start {
                            rtf[num_start..i].parse().ok()
                        } else {
                            None
                        };
                        if i < len && bytes[i] == b' ' {
                            i += 1;
                        }

                        if matches!(
                            word,
                            "fonttbl"
                                | "colortbl"
                                | "stylesheet"
                                | "info"
                                | "pict"
                                | "header"
                                | "footer"
                                | "listtable"
                                | "listoverridetable"
                                | "generator"
                        ) {
                            if let Some(top) = stack.last_mut() {
                                top.1 = true;
                            }
                            continue;
                        }
                        if skipping {
                            continue;
                        }
                        match word {
                            "b" => style.bold = param != Some(0),
                            "i" => style.italic = param != Some(0),
                            "ul" => style.underline = param != Some(0),
                            "ulnone" => style.underline = false,
                            "plain" => {
                                style.bold = false;
                                style.italic = false;
                                style.underline = false;
                                style.heading = false;
                            }
                            "fs" => {
                                if let Some(hp) = param {
                                    style.heading = hp >= 28;
                                }
                            }
                            "par" | "line" => {
                                flush_block(&mut blocks, &mut current);
                            }
                            "tab" => push_block_text(&mut current, " ", style),
                            "bullet" => push_block_text(&mut current, "• ", style),
                            "u" => {
                                if let Some(code) = param {
                                    let cp = if code < 0 {
                                        (code + 65536) as u32
                                    } else {
                                        code as u32
                                    };
                                    if let Some(ch) = char::from_u32(cp) {
                                        push_block_text(&mut current, &ch.to_string(), style);
                                    }
                                }
                                // Skip replacement fallback char after `\uN` if present
                                if i < len && bytes[i] == b'?' {
                                    i += 1;
                                }
                            }
                            _ => {}
                        }
                        if let Some(top) = stack.last_mut() {
                            top.0 = style;
                        }
                    }
                    _ => {
                        i += 1;
                    }
                }
            }
            b'\r' | b'\n' => {
                i += 1;
            }
            _ => {
                let start = i;
                while i < len && !matches!(bytes[i], b'{' | b'}' | b'\\' | b'\r' | b'\n') {
                    i += 1;
                }
                if !skipping {
                    if style.heading && current.spans.is_empty() {
                        current.is_heading = true;
                    }
                    push_block_text(&mut current, &rtf[start..i], style);
                }
            }
        }
    }

    flush_block(&mut blocks, &mut current);
    finalize_blocks(blocks, max_lines, body_units, heading_units)
}

/// Wrap parsed blocks into at most `max_lines` visual lines and check whether the clip
/// carries meaningful rich formatting worth rendering over plain text.
fn finalize_blocks(
    blocks: Vec<ParsedBlock>,
    max_lines: usize,
    body_units: f32,
    heading_units: f32,
) -> Option<Vec<RichLineData>> {
    if blocks.is_empty() {
        return None;
    }

    let mut lines: Vec<RichLineData> = Vec::with_capacity(max_lines.min(64));
    let mut overflowed = false;

    for block in blocks {
        if lines.len() >= max_lines {
            overflowed = true;
            break;
        }
        let mut block_spans = block.spans;
        if block.is_bullet {
            let already_bulleted = block_spans
                .first()
                .is_some_and(|s| s.text.starts_with("•") || s.text.starts_with("- "));
            if !already_bulleted {
                block_spans.insert(
                    0,
                    RichSpanData {
                        text: "• ".to_owned(),
                        bold: false,
                        italic: false,
                        underline: false,
                        is_link: false,
                        serif: false,
                    },
                );
            }
        }

        let budget = if block.is_heading {
            heading_units
        } else {
            body_units
        };
        let wrapped = wrap_spans_into_lines(block_spans, budget);
        for spans in wrapped {
            if lines.len() >= max_lines {
                overflowed = true;
                break;
            }
            let is_heading = block.is_heading;
            let is_serif = !spans.is_empty() && spans.iter().all(|s| s.serif);
            lines.push(RichLineData {
                is_heading,
                is_serif,
                spans,
            });
        }
    }

    if lines.is_empty() {
        return None;
    }

    if overflowed {
        append_ellipsis(lines.last_mut().unwrap());
    }

    // Only activate the rich card layout when at least one visual style is present
    // (bold, italic, underline, hyperlink, heading, serif font, or bullet list).
    let has_formatting = lines.iter().any(|l| {
        l.is_heading
            || l.is_serif
            || l.spans.iter().any(|s| {
                s.bold
                    || s.italic
                    || s.underline
                    || s.is_link
                    || s.serif
                    || s.text.starts_with("• ")
            })
    });
    if !has_formatting {
        return None;
    }

    Some(lines)
}

fn char_units(ch: char, bold: bool) -> f32 {
    let base = match ch {
        ' ' => 0.48,
        'i' | 'l' | 't' | 'f' | 'r' | 'j' | '.' | ',' | ':' | ';' | '!' | '\'' | '|' => 0.55,
        'I' | '1' | '-' | '(' | ')' => 0.65,
        'm' | 'w' | 'M' | 'W' => 1.42,
        '•' => 0.80,
        c if c.is_ascii_uppercase() => 1.12,
        _ => 0.96,
    };
    if bold {
        base * 1.06
    } else {
        base
    }
}

fn str_units(s: &str, bold: bool) -> f32 {
    s.chars().map(|c| char_units(c, bold)).sum()
}

/// Word-wrap styled spans into visual lines that fit within `max_units`.
fn wrap_spans_into_lines(spans: Vec<RichSpanData>, max_units: f32) -> Vec<Vec<RichSpanData>> {
    // Split spans into word + trailing-space tokens preserving style.
    let mut tokens: Vec<RichSpanData> = Vec::new();
    for span in spans {
        let mut start = 0usize;
        let chars: Vec<(usize, char)> = span.text.char_indices().collect();
        let mut idx = 0;
        while idx < chars.len() {
            while idx < chars.len() && chars[idx].1 != ' ' {
                idx += 1;
            }
            while idx < chars.len() && chars[idx].1 == ' ' {
                idx += 1;
            }
            let end = if idx < chars.len() {
                chars[idx].0
            } else {
                span.text.len()
            };
            if end > start {
                tokens.push(RichSpanData {
                    text: span.text[start..end].to_owned(),
                    bold: span.bold,
                    italic: span.italic,
                    underline: span.underline,
                    is_link: span.is_link,
                    serif: span.serif,
                });
            }
            start = end;
        }
    }

    let mut out: Vec<Vec<RichSpanData>> = Vec::new();
    let mut cur_line: Vec<RichSpanData> = Vec::new();
    let mut cur_units = 0.0f32;

    for mut tok in tokens {
        if cur_line.is_empty() {
            let trimmed = tok.text.trim_start();
            if trimmed.is_empty() {
                continue;
            }
            if trimmed.len() != tok.text.len() {
                tok.text = trimmed.to_owned();
            }
        }
        let tok_visible_units = str_units(tok.text.trim_end(), tok.bold);
        if !cur_line.is_empty() && cur_units + tok_visible_units > max_units {
            trim_trailing_space(&mut cur_line);
            out.push(cur_line);
            cur_line = Vec::new();
            cur_units = 0.0;
            let trimmed = tok.text.trim_start();
            if trimmed.is_empty() {
                continue;
            }
            if trimmed.len() != tok.text.len() {
                tok.text = trimmed.to_owned();
            }
        }
        let tok_trimmed = tok.text.trim_end();
        let tok_visible_units = str_units(tok_trimmed, tok.bold);
        let tok_full_units = str_units(&tok.text, tok.bold);

        // If a single token is wider than the whole line (e.g. a long URL), hard-clip it cleanly.
        if cur_line.is_empty() && tok_visible_units > max_units {
            let mut clipped = String::new();
            let mut u = 0.0f32;
            for ch in tok_trimmed.chars() {
                let cu = char_units(ch, tok.bold);
                if u + cu > max_units - 1.0 {
                    clipped.push('…');
                    break;
                }
                clipped.push(ch);
                u += cu;
            }
            push_rich_span(
                &mut cur_line,
                RichSpanData {
                    text: clipped,
                    ..tok
                },
            );
            cur_units = max_units;
            continue;
        }

        cur_units += tok_full_units;
        push_rich_span(&mut cur_line, tok);
    }

    if !cur_line.is_empty() {
        trim_trailing_space(&mut cur_line);
        if !cur_line.is_empty() {
            out.push(cur_line);
        }
    }

    out
}

fn push_rich_span(line: &mut Vec<RichSpanData>, span: RichSpanData) {
    if span.text.is_empty() {
        return;
    }
    if let Some(last) = line.last_mut() {
        if last.bold == span.bold
            && last.italic == span.italic
            && last.underline == span.underline
            && last.is_link == span.is_link
            && last.serif == span.serif
        {
            last.text.push_str(&span.text);
            return;
        }
    }
    line.push(span);
}

fn trim_trailing_space(line: &mut Vec<RichSpanData>) {
    while let Some(last) = line.last_mut() {
        let trimmed = last.text.trim_end();
        if trimmed.is_empty() {
            line.pop();
        } else {
            if trimmed.len() != last.text.len() {
                last.text = trimmed.to_owned();
            }
            break;
        }
    }
}

fn append_ellipsis(line: &mut RichLineData) {
    if let Some(last) = line.spans.last_mut() {
        if !last.text.ends_with('…') {
            last.text = last.text.trim_end_matches([' ', '.', ',', ';', ':']).to_owned();
            last.text.push('…');
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn html(s: &str) -> RichFormats {
        RichFormats {
            html: Some(s.as_bytes().to_vec()),
            rtf: None,
        }
    }

    fn rtf(s: &str) -> RichFormats {
        RichFormats {
            html: None,
            rtf: Some(s.as_bytes().to_vec()),
        }
    }

    #[test]
    fn parses_short_bold_clip() {
        let lines = parse_rich_preview(&html("<b>Approved for release</b>")).unwrap();
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].spans.len(), 1);
        assert_eq!(lines[0].spans[0].text, "Approved for release");
        assert!(lines[0].spans[0].bold);
    }

    #[test]
    fn parses_windows_cf_html_fragment() {
        let cf = "Version:0.9\r\nStartHTML:00000097\r\nEndHTML:00000240\r\n\
            <html><head><style>b{color:red}</style></head><body>\
            <!--StartFragment--><h2>Project brief</h2><p>A faster way to work.</p><!--EndFragment-->\
            </body></html>";
        let lines = parse_rich_preview(&html(cf)).unwrap();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].is_heading);
        assert_eq!(lines[0].spans[0].text, "Project brief");
        assert!(!lines[1].is_heading);
        assert_eq!(lines[1].spans[0].text, "A faster way to work.");
    }

    #[test]
    fn wrapped_heading_preserves_heading_style_on_all_lines() {
        let doc = "<h1>A long heading title that wraps onto two lines</h1><p>Body paragraph</p>";
        let lines = parse_rich_preview(&html(doc)).unwrap();
        assert!(lines.len() >= 3, "expected heading to wrap across 2+ lines plus body, got {lines:?}");
        assert!(lines[0].is_heading);
        assert!(lines[1].is_heading, "wrapped continuation line of a heading must stay a heading");
        assert!(!lines.last().unwrap().is_heading);
    }

    #[test]
    fn parses_inline_link_and_emphasis() {
        let doc = "<p><strong>Design review</strong><br>\
            <a href=\"https://example.com\">Read the full guidelines</a><br>\
            before the next release.<br>\
            <b>Important:</b> retain formats</p>";
        let lines = parse_rich_preview(&html(doc)).unwrap();
        assert_eq!(lines.len(), 4);
        assert!(lines[0].spans[0].bold);
        assert!(lines[1].spans[0].is_link);
        assert!(lines[1].spans[0].underline);
        assert_eq!(lines[3].spans.len(), 2);
        assert_eq!(lines[3].spans[0].text, "Important:");
        assert!(lines[3].spans[0].bold);
        assert_eq!(lines[3].spans[1].text, " retain formats");
        assert!(!lines[3].spans[1].bold);
    }

    #[test]
    fn parses_bullet_list_and_editorial_serif() {
        let bullets = "<p><b>Release checklist</b></p><ul><li>Review keyboard flow</li><li>Check visual contrast</li><li>Verify copied formats</li></ul>";
        let lines = parse_rich_preview(&html(bullets)).unwrap();
        assert_eq!(lines.len(), 4);
        assert!(lines[1].spans[0].text.starts_with("• "));

        let editorial = "<p style=\"font-family: Georgia, serif; font-size: 16px\">The art of attention</p><p>Less noise. More meaning.</p>";
        let lines = parse_rich_preview(&html(editorial)).unwrap();
        assert!(lines[0].is_heading);
        assert!(lines[0].is_serif);
        assert!(!lines[1].is_serif);
    }

    #[test]
    fn ignores_unstyled_html_wrapper_and_parses_rtf() {
        assert!(parse_rich_preview(&html("<span>just plain text</span>")).is_none());

        let doc = r"{\rtf1\ansi {\fonttbl{\f0 Arial;}} {\i Best regards,}\par {\b Alex Morgan}\par Product Designer}";
        let lines = parse_rich_preview(&rtf(doc)).unwrap();
        assert_eq!(lines.len(), 3);
        assert!(lines[0].spans[0].italic);
        assert_eq!(lines[0].spans[0].text, "Best regards,");
        assert!(lines[1].spans[0].bold);
        assert_eq!(lines[1].spans[0].text, "Alex Morgan");
        assert_eq!(lines[2].spans[0].text, "Product Designer");
    }

    #[test]
    fn caps_at_four_lines_with_ellipsis() {
        let doc = "<p><b>Line one</b></p><p>Line two</p><p>Line three</p><p>Line four</p><p>Line five</p>";
        let lines = parse_rich_preview(&html(doc)).unwrap();
        assert_eq!(lines.len(), 4);
        assert!(lines[3].spans.last().unwrap().text.ends_with('…'));
    }
}

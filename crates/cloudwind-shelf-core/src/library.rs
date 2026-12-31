//! Library queries for the desktop app (WP-D1): one tab, one type filter and a search box at once.
//!
//! [`crate::Query`] answers one of those at a time (what the shelf needs); the Library combines
//! them. The SQLite implementation lives in `sqlite/library.rs`.

use serde::{Deserialize, Serialize};

use crate::model::{CategoryId, Item, Kind, Lane, Payload};

/// Which tab of the Library is shown.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum LibraryTab {
    /// Clipboard lane ("History").
    #[default]
    History,
    Favorites,
    All,
    QuickSend,
    Category(CategoryId),
}

impl LibraryTab {
    /// Parse the tab parameter used by the agent API: `history`, `favorites`, `all`,
    /// `quick_send`, or `cat:<id>`.
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "" | "history" => LibraryTab::History,
            "favorites" => LibraryTab::Favorites,
            "all" => LibraryTab::All,
            "quick_send" => LibraryTab::QuickSend,
            other => LibraryTab::Category(CategoryId(other.strip_prefix("cat:")?.to_owned())),
        })
    }

    pub fn matches(&self, item: &Item) -> bool {
        if item.lane == Lane::Locked {
            return false;
        }
        match self {
            LibraryTab::History => item.lane == Lane::Clipboard && !item.hidden_from_history,
            LibraryTab::Favorites => item.favorite,
            LibraryTab::All => true,
            LibraryTab::QuickSend => item.lane == Lane::QuickSend,
            LibraryTab::Category(c) => item.has_category(c),
        }
    }
}

/// The Library's type filter. Derived from the item kind; `Code` is text that looks like code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TypeFilter {
    /// Every text item (code included).
    Text,
    Link,
    /// Still images.
    Image,
    /// Videos (`Kind::Video`, same MIME/extension rules as the phone's `ShelfClipType.kt`).
    Video,
    File,
    Color,
    /// Text items that [`looks_like_code`].
    Code,
}

impl TypeFilter {
    pub const ALL: [TypeFilter; 7] = [
        TypeFilter::Text,
        TypeFilter::Link,
        TypeFilter::Image,
        TypeFilter::Video,
        TypeFilter::File,
        TypeFilter::Color,
        TypeFilter::Code,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            TypeFilter::Text => "text",
            TypeFilter::Link => "link",
            TypeFilter::Image => "image",
            TypeFilter::Video => "video",
            TypeFilter::File => "file",
            TypeFilter::Color => "color",
            TypeFilter::Code => "code",
        }
    }

    /// User-visible plural/category label used in filter pills.
    pub fn label(self) -> &'static str {
        match self {
            TypeFilter::Text => "Text",
            TypeFilter::Link => "Links",
            TypeFilter::Image => "Images",
            TypeFilter::Video => "Videos",
            TypeFilter::File => "Files",
            TypeFilter::Color => "Colors",
            TypeFilter::Code => "Code",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "text" => TypeFilter::Text,
            "link" => TypeFilter::Link,
            "image" => TypeFilter::Image,
            "video" => TypeFilter::Video,
            "file" => TypeFilter::File,
            "color" => TypeFilter::Color,
            "code" => TypeFilter::Code,
            _ => return None,
        })
    }

    /// Item kinds this filter selects before the code check.
    pub fn kinds(self) -> &'static [Kind] {
        match self {
            TypeFilter::Text | TypeFilter::Code => &[Kind::Text],
            TypeFilter::Link => &[Kind::Link],
            TypeFilter::Image => &[Kind::Image],
            TypeFilter::Video => &[Kind::Video],
            TypeFilter::File => &[Kind::File],
            TypeFilter::Color => &[Kind::Color],
        }
    }

    pub fn matches(self, item: &Item) -> bool {
        self.kinds().contains(&item.kind)
            && (self != TypeFilter::Code
                || matches!(&item.payload, Payload::Text(t) if looks_like_code(t)))
    }
}

/// Tab + structured facets (type, app, date, domain, device) + free-text search, combined with AND.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LibraryFilter {
    pub tab: LibraryTab,
    pub kind: Option<TypeFilter>,
    /// Case-insensitive source app name filter (e.g. `"Firefox"`). Never matches concealed secrets.
    pub app: Option<String>,
    /// Relative creation time window (evaluated against `now`, falling back to `now_secs()`).
    pub date: Option<crate::DateFilter>,
    /// URL domain filter for links (e.g. `"github.com"`). Never matches concealed secrets.
    pub domain: Option<String>,
    /// Case-insensitive origin device filter (e.g. `"Pixel 8"` or `"pc"`). Never matches concealed secrets.
    pub device: Option<String>,
    /// `Some(true)`: only files whose content is not on this device yet; `Some(false)`: only
    /// what is here.
    pub pending: Option<bool>,
    /// Optional clock override (Unix seconds) used for deterministic date filtering & ranking.
    pub now: Option<u64>,
    /// Multi-word AND / typo-tolerant search query (same semantics as [`crate::Query::Search`]).
    pub search: String,
}

impl LibraryFilter {
    /// True when any structured facet chip (other than the tab itself) is active.
    pub fn has_structured_facets(&self) -> bool {
        self.kind.is_some()
            || self.app.is_some()
            || self.date.is_some()
            || self.domain.is_some()
            || self.device.is_some()
            || self.pending.is_some()
    }

    /// Reference clock for date bounds and recency ranking.
    pub fn effective_now(&self) -> u64 {
        self.now.unwrap_or_else(crate::now_secs)
    }

    /// Copy of this filter with free-text `search` cleared (for scoped facet discovery).
    pub fn without_search(&self) -> Self {
        Self {
            search: String::new(),
            ..self.clone()
        }
    }

    /// True if `item` satisfies the tab and all structured facets (ignoring free-text `search`).
    pub fn matches_facets(&self, item: &Item) -> bool {
        if !self.tab.matches(item) {
            return false;
        }
        if let Some(k) = self.kind {
            if !k.matches(item) {
                return false;
            }
        }
        if let Some(app) = self.app.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if item.secret_concealed {
                return false;
            }
            if !item
                .origin
                .app
                .as_ref()
                .is_some_and(|a| a.name.eq_ignore_ascii_case(app))
            {
                return false;
            }
        }
        if let Some(df) = self.date {
            if !df.matches_timestamp(item.created_at, self.effective_now()) {
                return false;
            }
        }
        if let Some(domain) = self.domain.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if item.secret_concealed || item.kind != Kind::Link {
                return false;
            }
            let matched = match &item.payload {
                Payload::Url(u) => crate::search::url_matches_domain(u, domain),
                _ => false,
            };
            if !matched {
                return false;
            }
        }
        if let Some(dev) = self.device.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if item.secret_concealed || !item.origin.device.eq_ignore_ascii_case(dev) {
                return false;
            }
        }
        self.pending.is_none_or(|pending| item.payload.is_pending() == pending)
    }

    /// Reference semantics (the SQLite store must agree).
    pub fn matches(&self, item: &Item) -> bool {
        self.matches_facets(item) && crate::store::search_matches(item, &self.search)
    }
}

/// One page of Library results plus the total number of matches.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LibraryPage {
    pub total: usize,
    pub items: Vec<Item>,
}

/// Cheap heuristic: does this clipboard text look like source code, structured data (JSON/CSS/HTML/SQL),
/// or a shell command?
pub fn looks_like_code(text: &str) -> bool {
    const LINE_STARTS: &[&str] = &[
        "fn ", "pub ", "let ", "const ", "var ", "def ", "class ", "import ", "use ",
        "function ", "func ", "return ", "if (", "if !", "for (", "while (", "match ",
        "#include", "#define", "#[", "#![", "package ", "namespace ", "using ",
        "public ", "private ", "protected ", "struct ", "enum ", "impl ", "trait ",
        "interface ", "type ", "async ", "await ", "export ", "defer ", "elif ",
        "except ", "catch ", "finally", "try:", "else:", "SELECT ", "INSERT ", "UPDATE ",
        "DELETE ", "CREATE ", "ALTER ", "WITH ", "$ ", "git ", "cargo ", "npm ", "npx ",
        "pnpm ", "yarn ", "pip ", "uv ", "docker ", "kubectl ", "curl ", "ssh ", "cd ",
        "sudo ", "<?php", "<!DOCTYPE", "<!doctype", "@media", "@import", "@keyframes", "#!/",
    ];
    const SQL_VERBS: &[&str] = &[
        "SELECT ", "INSERT ", "UPDATE ", "DELETE ", "CREATE ", "ALTER ", "WITH ",
    ];
    const SQL_CLAUSES: &[&str] = &[
        "FROM ", "WHERE ", "JOIN ", "LEFT ", "RIGHT ", "INNER ", "OUTER ", "ON ",
        "GROUP BY", "ORDER BY", "HAVING ", "LIMIT ", "OFFSET ", "VALUES", "SET ",
        "AND ", "OR ", "UNION",
    ];

    let text = text.trim();
    if text.is_empty() || text.len() > 200_000 {
        return false;
    }

    // Fast path: JSON object or array (single-line or pretty-printed).
    if ((text.starts_with('{') && text.ends_with('}'))
        || (text.starts_with('[') && text.ends_with(']')))
        && (text.contains("\":") || text.contains("\" :"))
    {
        return true;
    }

    let first_non_empty = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    let first_upper: String = first_non_empty.chars().take(16).collect::<String>().to_ascii_uppercase();
    let starts_with_sql = SQL_VERBS.iter().any(|v| first_upper.starts_with(v));

    let mut line_count = 0usize;
    let mut score = 0usize;
    let mut strong_lines = 0usize;
    for line in text.lines().filter(|l| !l.trim().is_empty()).take(200) {
        line_count += 1;
        let t = line.trim();
        let mut line_score = 0usize;

        if LINE_STARTS.iter().any(|p| t.starts_with(p))
            || (t.starts_with("from ") && t.contains(" import "))
            || (t.starts_with("select ") && t.to_ascii_lowercase().contains(" from "))
        {
            line_score += 2;
        }
        if starts_with_sql {
            let up: String = t.chars().take(12).collect::<String>().to_ascii_uppercase();
            if SQL_VERBS.iter().any(|v| up.starts_with(v))
                || SQL_CLAUSES.iter().any(|c| up.starts_with(c))
            {
                line_score += 2;
            }
        }
        if t.ends_with(';')
            || t.ends_with('{')
            || t.ends_with("};")
            || t.ends_with("},")
            || t.ends_with("=>")
            || matches!(t, "}" | "]" | "]," | ")" | ");" | "),")
        {
            line_score += 2;
        }
        // Python / block header lines ending with `:` (avoid plain prose like "Note:")
        if t.ends_with(':')
            && (t.starts_with("def ")
                || t.starts_with("class ")
                || t.starts_with("if ")
                || t.starts_with("elif ")
                || t.starts_with("for ")
                || t.starts_with("while ")
                || t.starts_with("with ")
                || t.starts_with("except")
                || t == "try:"
                || t == "else:"
                || t == "finally:")
        {
            line_score += 2;
        }
        // JSON / object property line (`"key": value`)
        if t.starts_with('"') && (t.contains("\":") || t.contains("\" :")) {
            line_score += 2;
        }
        if t.starts_with("//")
            || t.starts_with("/*")
            || (t.starts_with('<') && t.ends_with('>') && !t.starts_with("<http"))
        {
            line_score += 2;
        }
        if line.starts_with("  ") || line.starts_with('\t') {
            line_score += 1;
        }
        if t.contains("();")
            || t.contains(") {")
            || t.contains("->")
            || t.contains("::")
            || t.contains(":=")
            || t.contains("!=")
            || t.contains("==")
            || t.contains("=>")
            || t.contains("&&")
            || t.contains("||")
        {
            line_score += 1;
        }
        // Assignment or method/function call (`x = y`, `obj.save()`, `foo(bar)`)
        if (t.contains(" = ") && !t.ends_with('.')) || has_code_call(t) {
            line_score += 1;
        }

        if line_score >= 2 {
            strong_lines += 1;
        }
        score += line_score;
    }
    if line_count <= 1 {
        score >= 2
    } else {
        // Require solid overall signal AND at least one unambiguous syntax line so
        // indented prose or bullet lists never trigger Code mode.
        strong_lines >= 1 && score * 2 >= line_count * 3
    }
}

/// True if `line` contains an identifier immediately followed by `(` (like `c.save()`, `useState(false)`),
/// excluding prose parentheticals that have a space before `(`.
fn has_code_call(line: &str) -> bool {
    let bytes = line.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'(' && i > 0 {
            let prev = bytes[i - 1];
            if prev.is_ascii_alphanumeric() || prev == b'_' || prev == b'!' {
                // Exclude URLs and simple single-word parentheticals like "1)" or "v2(" without close.
                if !line.contains("://") && bytes[i + 1..].contains(&b')') {
                    return true;
                }
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Video has its own filter, classified like the phone (`ShelfClipType.kt`): a `video/` MIME
    /// type wins, then the extension; images and other files never land in it.
    #[test]
    fn video_filter_is_separate_from_images() {
        use crate::{kind_for_file, ItemId, Lane, NewItem, Origin};
        assert_eq!(TypeFilter::parse("video"), Some(TypeFilter::Video));
        assert_eq!(TypeFilter::Video.as_str(), "video");
        assert_eq!(TypeFilter::Video.label(), "Videos");
        assert!(TypeFilter::ALL.contains(&TypeFilter::Video));
        for (mime, name, video) in [
            ("video/mp4", "clip.bin", true),
            ("VIDEO/quicktime", "", true),
            ("", "Holiday.MKV", true),
            ("application/octet-stream", "a.webm", true),
            ("", "x.3gp", true),
            ("", "x.wmv", true),
            ("image/png", "clip.mp4", false),
            ("", "photo.heic", false),
            ("", "song.mp3", false),
            ("application/pdf", "doc.pdf", false),
        ] {
            let item = Item::from_new(
                ItemId("v".into()),
                NewItem::from_file(Lane::Clipboard, name, 1, mime, None, Origin::pc(None), 1),
            );
            assert_eq!(item.kind, kind_for_file(mime, name), "{mime} {name}");
            assert_eq!(TypeFilter::Video.matches(&item), video, "{mime} {name}");
            if video {
                assert!(!TypeFilter::Image.matches(&item), "{mime} {name}");
                assert!(!TypeFilter::File.matches(&item), "{mime} {name}");
            }
        }
    }

    #[test]
    fn code_heuristic() {
        assert!(looks_like_code("fn main() {\n    println!(\"hi\");\n}"));
        assert!(looks_like_code("const x = foo();"));
        assert!(looks_like_code("git commit -m \"wip\""));
        assert!(looks_like_code("<div class=\"a\">\n  <span>x</span>\n</div>"));
        // Python, JSON, SQL, Go, and 2-space TypeScript without semicolons
        assert!(looks_like_code("def protect(clip):\n    if not clip.starred:\n        clip.starred = True\n        clip.save()"));
        assert!(looks_like_code("{\n  \"name\": \"slipstream\",\n  \"version\": \"1.0.0\",\n  \"private\": true\n}"));
        assert!(looks_like_code("SELECT id, title\nFROM items\nWHERE favorite = 1\nORDER BY created_at DESC"));
        assert!(looks_like_code("func main() {\n  fmt.Println(\"hello\")\n  x := compute(42)\n}"));
        assert!(looks_like_code("export function Card({ title }: Props) {\n  const [open, setOpen] = useState(false)\n  return (\n    <div>{title}</div>\n  )\n}"));
        // Prose, lists, email signatures, and URLs stay Text
        assert!(!looks_like_code("Hello there, see you at 5."));
        assert!(!looks_like_code("Shopping list\nmilk\neggs\nbread"));
        assert!(!looks_like_code("Design review\nRead the full guidelines\nbefore the next release.\nImportant: retain formats"));
        assert!(!looks_like_code("Best regards,\nAlex Morgan\nProduct Designer\nStudio North"));
        assert!(!looks_like_code("from the desk of Alex\nplease review today"));
        assert!(!looks_like_code("https://example.com"));
        assert!(!looks_like_code(""));
    }

    #[test]
    fn parse_tabs_and_types() {
        assert_eq!(LibraryTab::parse("history"), Some(LibraryTab::History));
        assert_eq!(LibraryTab::parse("quick_send"), Some(LibraryTab::QuickSend));
        assert_eq!(LibraryTab::parse("cat:abc"), Some(LibraryTab::Category("abc".into())));
        assert_eq!(LibraryTab::parse("nope"), None);
        assert_eq!(TypeFilter::parse("code"), Some(TypeFilter::Code));
        assert_eq!(TypeFilter::parse("audio"), None);
    }
}

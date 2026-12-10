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
        match self {
            LibraryTab::History => item.lane == Lane::Clipboard && !item.hidden_from_history,
            LibraryTab::Favorites => item.favorite,
            LibraryTab::All => true,
            LibraryTab::QuickSend => item.lane == Lane::QuickSend,
            LibraryTab::Category(c) => item.category.as_ref() == Some(c),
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

/// Tab + type + search, combined with AND.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LibraryFilter {
    pub tab: LibraryTab,
    pub kind: Option<TypeFilter>,
    /// Case-insensitive substring search (same semantics as [`crate::Query::Search`]).
    pub search: String,
}

impl LibraryFilter {
    /// Reference semantics (the SQLite store must agree).
    pub fn matches(&self, item: &Item) -> bool {
        self.tab.matches(item)
            && self.kind.is_none_or(|k| k.matches(item))
            && crate::store::search_matches(item, &self.search)
    }
}

/// One page of Library results plus the total number of matches.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LibraryPage {
    pub total: usize,
    pub items: Vec<Item>,
}

/// Cheap heuristic: does this clipboard text look like source code or a shell command?
pub fn looks_like_code(text: &str) -> bool {
    const LINE_STARTS: &[&str] = &[
        "fn ", "pub ", "let ", "const ", "var ", "def ", "class ", "import ", "from ", "use ",
        "function ", "return ", "if (", "for (", "while (", "#include", "#define", "package ",
        "public ", "private ", "struct ", "impl ", "async ", "export ", "SELECT ", "select ",
        "$ ", "git ", "cargo ", "npm ", "npx ", "pip ", "cd ", "sudo ", "<?php", "<!DOCTYPE",
        "@media", "#!/",
    ];
    let text = text.trim();
    if text.is_empty() || text.len() > 200_000 {
        return false;
    }
    let mut line_count = 0usize;
    let mut score = 0usize;
    for line in text.lines().filter(|l| !l.trim().is_empty()).take(200) {
        line_count += 1;
        let t = line.trim();
        if LINE_STARTS.iter().any(|p| t.starts_with(p)) {
            score += 2;
        }
        if t.ends_with(';') || t.ends_with('{') || t == "}" || t.ends_with("};") || t.ends_with("=>") {
            score += 2;
        }
        if t.starts_with("//") || t.starts_with("/*") || (t.starts_with('<') && t.ends_with('>')) {
            score += 2;
        }
        if line.starts_with("    ") || line.starts_with('\t') {
            score += 1;
        }
        if t.contains("();") || t.contains(") {") || t.contains("->") || t.contains("::") || t.contains("!=") || t.contains("==") {
            score += 1;
        }
    }
    if line_count <= 1 {
        score >= 2
    } else {
        // Most lines need some signal; prose with an occasional semicolon stays text.
        score * 2 >= line_count * 3
    }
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
        assert!(!looks_like_code("Hello there, see you at 5."));
        assert!(!looks_like_code("Shopping list\nmilk\neggs\nbread"));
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

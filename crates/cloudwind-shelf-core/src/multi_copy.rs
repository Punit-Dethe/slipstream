//! Several shelf items copied as one clipboard entry (roadmap S11, `docs/research/MULTI_PASTE.md`).
//!
//! Text, links and colours are joined with line breaks; files, images and videos become one file
//! list. A mixed selection carries both, so the target app takes the format it understands.

use std::path::PathBuf;

use crate::{Item, ItemId, Payload, Result, ShelfError};

/// Line break between joined text items (the Windows clipboard convention).
pub const MULTI_COPY_SEPARATOR: &str = "\r\n";

/// Joined text above this size is refused rather than handed to the clipboard.
pub const MAX_MULTI_COPY_TEXT_BYTES: usize = 16 * 1024 * 1024;

/// What one combined copy puts on the clipboard.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CombinedClip {
    /// Text items joined by [`MULTI_COPY_SEPARATOR`], in the given order.
    pub text: Option<String>,
    /// File-backed items, in the given order.
    pub files: Vec<PathBuf>,
}

/// Build the combined clipboard payload for `items` (already in on-screen order).
///
/// Expired items and files that `resolve_file` can't find are skipped. Fails when nothing is
/// left or the joined text is too large.
pub fn combine_for_clipboard(
    items: &[Item],
    now: u64,
    mut resolve_file: impl FnMut(&ItemId, &std::path::Path) -> Option<PathBuf>,
) -> Result<CombinedClip> {
    let mut texts: Vec<&str> = Vec::new();
    let mut files = Vec::new();
    for item in items {
        if item.secret_concealed {
            continue;
        }
        if item.effective_expires_at().is_some_and(|at| at <= now) {
            continue;
        }
        match &item.payload {
            Payload::PendingFile { .. } => continue,
            Payload::File { path, .. } => files.extend(resolve_file(&item.id, path)),
            Payload::Text(t) | Payload::Url(t) | Payload::Hex(t) => texts.push(t),
        }
    }
    if texts.is_empty() && files.is_empty() {
        return Err(ShelfError::Other(anyhow::anyhow!("Items are unavailable")));
    }
    let text_len = texts.iter().map(|t| t.len()).sum::<usize>()
        + MULTI_COPY_SEPARATOR.len() * texts.len().saturating_sub(1);
    if text_len > MAX_MULTI_COPY_TEXT_BYTES {
        return Err(ShelfError::Other(anyhow::anyhow!(
            "Too much text to copy at once"
        )));
    }
    Ok(CombinedClip {
        text: (!texts.is_empty()).then(|| texts.join(MULTI_COPY_SEPARATOR)),
        files,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Lane, NewItem, Origin};
    use std::path::Path;

    fn text(id: &str, t: &str) -> Item {
        Item::from_new(
            ItemId(id.into()),
            NewItem::from_text(Lane::Clipboard, t, Origin::pc(None), 1),
        )
    }

    fn file(id: &str, path: &str) -> Item {
        let mut item = text(id, "x");
        item.kind = crate::Kind::File;
        item.payload = Payload::File {
            path: path.into(),
            name: path.into(),
            size: 1,
            mime: String::new(),
            sha256: None,
        };
        item
    }

    fn keep(_: &ItemId, p: &Path) -> Option<PathBuf> {
        Some(p.to_path_buf())
    }

    #[test]
    fn text_items_join_with_line_breaks_in_order() {
        let items = [
            text("a", "first"),
            text("b", "https://example.org/"),
            text("c", "#FF0000"),
        ];
        let clip = combine_for_clipboard(&items, 10, keep).unwrap();
        assert_eq!(
            clip.text.as_deref(),
            Some("first\r\nhttps://example.org/\r\n#FF0000")
        );
        assert!(clip.files.is_empty());
    }

    #[test]
    fn files_become_one_list_in_order() {
        let items = [file("a", "C:\\b.png"), file("b", "C:\\a.mp4")];
        let clip = combine_for_clipboard(&items, 10, keep).unwrap();
        assert_eq!(clip.text, None);
        assert_eq!(
            clip.files,
            [PathBuf::from("C:\\b.png"), PathBuf::from("C:\\a.mp4")]
        );
    }

    #[test]
    fn mixed_selection_carries_both_formats() {
        let items = [
            text("a", "note"),
            file("b", "C:\\doc.pdf"),
            text("c", "more"),
        ];
        let clip = combine_for_clipboard(&items, 10, keep).unwrap();
        assert_eq!(clip.text.as_deref(), Some("note\r\nmore"));
        assert_eq!(clip.files, [PathBuf::from("C:\\doc.pdf")]);
    }

    #[test]
    fn expired_and_missing_items_are_skipped() {
        let mut expired = text("a", "old");
        expired.expires_at = Some(5);
        let items = [expired, file("b", "C:\\gone.txt"), text("c", "kept")];
        let clip = combine_for_clipboard(&items, 10, |_, _| None).unwrap();
        assert_eq!(clip.text.as_deref(), Some("kept"));
        assert!(clip.files.is_empty());

        let err = combine_for_clipboard(&items[..2], 10, |_, _| None).unwrap_err();
        assert!(err.to_string().contains("unavailable"));
    }

    #[test]
    fn oversized_text_is_refused() {
        let big = "x".repeat(MAX_MULTI_COPY_TEXT_BYTES / 2 + 1);
        let items = [text("a", &big), text("b", &big)];
        assert!(combine_for_clipboard(&items, 10, keep).is_err());
    }
}

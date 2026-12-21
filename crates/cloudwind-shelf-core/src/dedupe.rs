//! De-duplication (SHELF_PLAN 5): the same file hash or the same text within
//! [`DEDUPE_WINDOW_SECS`] seconds is one item. Uncategorized History is stricter: copying an
//! item that is already in History again (at any age) moves that item to the top instead of
//! adding a second entry, like Ditto, CopyQ and Maccy ([`is_history_recopy`]).

use sha2::{Digest, Sha256};

use crate::model::{Item, Lane, NewItem, Payload};

/// Two inserts with the same [`dedupe_key`] whose `created_at` differ by at most this many seconds
/// (inclusive) are duplicates.
pub const DEDUPE_WINDOW_SECS: u64 = 2;

/// The identity used for de-duplication:
/// - files with a known SHA-256: `"sha256:<lowercase hex>"`,
/// - text, links and colors: `"text:<sha256 of the UTF-8 string>"` (links and colors are already
///   normalised by [`NewItem::from_text`], so `" #fff"` and `"#FFFFFF"` collide),
/// - files without a hash: `None` (never de-duplicated).
pub fn dedupe_key(p: &Payload) -> Option<String> {
    match p {
        Payload::File {
            sha256: Some(h), ..
        } => Some(format!("sha256:{}", h.to_ascii_lowercase())),
        Payload::File { sha256: None, .. } | Payload::PendingFile { .. } => None,
        Payload::Text(s) | Payload::Url(s) | Payload::Hex(s) => {
            let digest = Sha256::digest(s.as_bytes());
            let mut out = String::with_capacity(5 + 64);
            out.push_str("text:");
            for b in digest {
                out.push_str(&format!("{b:02x}"));
            }
            Some(out)
        }
    }
}

/// Whether inserting `new` would duplicate the already stored `existing`.
pub fn is_duplicate(new: &NewItem, existing: &Item) -> bool {
    same_identity(new, existing)
        && new.created_at.abs_diff(existing.created_at) <= DEDUPE_WINDOW_SECS
}

/// Whether `new` is a copy of an item already in uncategorized History, regardless of age.
/// Callers move `existing` to the top instead of inserting `new`.
pub fn is_history_recopy(new: &NewItem, existing: &Item) -> bool {
    new.lane == Lane::Clipboard && new.category.is_none() && same_identity(new, existing)
}

/// Same lane, collection, origin, file name and content key; ignores time.
fn same_identity(new: &NewItem, existing: &Item) -> bool {
    if new.lane != existing.lane
        || new.category != existing.category
        || new.origin.device != existing.origin.device
    {
        return false;
    }
    if let (Payload::File { name: a, .. }, Payload::File { name: b, .. }) =
        (&new.payload, &existing.payload)
    {
        if a != b {
            return false;
        }
    }
    match (dedupe_key(&new.payload), dedupe_key(&existing.payload)) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

/// The first item in `items` that `new` duplicates, if any.
pub fn find_duplicate<'a>(
    new: &NewItem,
    items: impl IntoIterator<Item = &'a Item>,
) -> Option<&'a Item> {
    items.into_iter().find(|it| is_duplicate(new, it))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ItemId, Origin};

    fn text(s: &str, at: u64) -> NewItem {
        NewItem::from_text(Lane::Clipboard, s, Origin::pc(None), at)
    }

    fn file(sha: Option<&str>, at: u64) -> NewItem {
        NewItem::from_file(
            Lane::QuickSend,
            "/x/a.png",
            1,
            "image/png",
            sha.map(str::to_owned),
            Origin::device("p"),
            at,
        )
    }

    fn stored(n: NewItem) -> Item {
        Item::from_new(ItemId("x".into()), n)
    }

    #[test]
    fn text_within_window() {
        let e = stored(text("hello", 100));
        assert!(is_duplicate(&text("hello", 100), &e));
        assert!(is_duplicate(&text("hello", 102), &e));
        assert!(is_duplicate(&text("hello", 98), &e));
        assert!(!is_duplicate(&text("hello", 103), &e));
        assert!(!is_duplicate(&text("hello!", 100), &e));
    }

    #[test]
    fn history_recopy_ignores_age_but_not_lane_or_content() {
        let e = stored(text("hello", 100));
        assert!(is_history_recopy(&text("hello", 10_000), &e));
        assert!(!is_history_recopy(&text("hello!", 10_000), &e));
        let mut quick = text("hello", 10_000);
        quick.lane = Lane::QuickSend;
        assert!(!is_history_recopy(&quick, &stored(quick.clone())));
    }

    #[test]
    fn colors_normalised_before_compare() {
        let e = stored(text("#fff", 100));
        assert!(is_duplicate(&text(" #FFFFFF ", 101), &e));
    }

    #[test]
    fn files_by_hash() {
        let e = stored(file(Some("ABCD"), 100));
        assert!(is_duplicate(&file(Some("abcd"), 101), &e));
        assert!(!is_duplicate(&file(Some("abce"), 101), &e));
        assert!(!is_duplicate(&file(None, 100), &stored(file(None, 100))));
    }

    #[test]
    fn text_and_file_never_collide_and_find() {
        let items = [stored(file(Some("aa"), 100)), stored(text("aa", 100))];
        assert!(find_duplicate(&text("aa", 100), &items)
            .is_some_and(|i| i.payload == Payload::Text("aa".into())));
        assert!(find_duplicate(&text("bb", 100), &items).is_none());
        assert_eq!(dedupe_key(&Payload::Text(String::new())).unwrap().len(), 69);
    }
}

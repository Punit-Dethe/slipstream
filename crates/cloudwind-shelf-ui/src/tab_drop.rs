//! Dropping onto a tab pill: a dragged shelf card, or something dragged in from another app.
//!
//! The card drag is a real OLE drag (so it can also leave the shelf). While it is over the
//! shelf's own window, the shelf drop target asks [`tab_at`] which pill is under the pointer,
//! using pill geometry the Slint tab row reports, and [`resolve`] turns that pill into the
//! action the card menu would run.
//!
//! While something from another app is dragged over the shelf (drag mode), the same geometry
//! answers [`import_target_at`] instead: History or a collection pill.

use cloudwind_shelf_core::{CategoryId, Item, Lane};

/// Pseudo-tab id of the Favorites (star) pill.
pub const FAVORITES_TAB: &str = "favorites";
/// Tab id of the History lane pill (labeled "All" in the shelf UI).
pub const HISTORY_TAB: &str = "history";

/// A pill in the tab row, in logical pixels relative to the tab row's origin.
#[derive(Debug, Clone, PartialEq)]
pub struct PillRect {
    pub id: String,
    pub x: f32,
    pub width: f32,
}

/// The tab row's on-window geometry in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RowGeometry {
    /// Window position of the row's origin (already includes the row's scroll offset).
    pub origin_x: f32,
    pub origin_y: f32,
    /// Pill height.
    pub height: f32,
    /// Visible (clipped) horizontal span of the row in window coordinates.
    pub clip_left: f32,
    pub clip_right: f32,
}

/// Tabs that accept cards from any lane. All is checked separately for Quick Send.
pub fn is_droppable(tab_id: &str, categories: &[CategoryId]) -> bool {
    tab_id == FAVORITES_TAB || categories.iter().any(|c| c.as_str() == tab_id)
}

/// Which tabs accept something dragged in from another app: All (the History lane, saved with
/// no category) and every collection. Favorites, the type-filter toggle, and the Quick Send
/// lane pill are not import targets; the Quick Send box beside the drop zone is.
pub fn accepts_import(tab_id: &str, categories: &[CategoryId]) -> bool {
    tab_id == HISTORY_TAB || categories.iter().any(|c| c.as_str() == tab_id)
}

/// The droppable pill under the window point `(x, y)`, if any.
pub fn tab_at<'a>(
    row: &RowGeometry,
    pills: &'a [PillRect],
    categories: &[CategoryId],
    x: f32,
    y: f32,
) -> Option<&'a str> {
    pill_at(row, pills, x, y, |id| is_droppable(id, categories))
}

/// The pill under `(x, y)` that accepts a drop from another app, if any.
pub fn import_target_at<'a>(
    row: &RowGeometry,
    pills: &'a [PillRect],
    categories: &[CategoryId],
    x: f32,
    y: f32,
) -> Option<&'a str> {
    pill_at(row, pills, x, y, |id| accepts_import(id, categories))
}

fn pill_at<'a>(
    row: &RowGeometry,
    pills: &'a [PillRect],
    x: f32,
    y: f32,
    accepts: impl Fn(&str) -> bool,
) -> Option<&'a str> {
    if x < row.clip_left
        || x >= row.clip_right
        || y < row.origin_y
        || y >= row.origin_y + row.height
    {
        return None;
    }
    let local = x - row.origin_x;
    pills
        .iter()
        .find(|p| p.width > 0.0 && local >= p.x && local < p.x + p.width && accepts(&p.id))
        .map(|p| p.id.as_str())
}

/// What dropping `item` on `tab_id` does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CardDrop {
    /// Star the item (it is not starred yet).
    Favorite,
    /// Save a permanent library copy.
    Promote,
    /// Add the item to this category (it is not in it yet).
    Category(CategoryId),
}

/// Resolve a drop to an action, or `None` when the drop is a no-op (the item is already
/// starred / already in that category, or the tab does not accept drops).
pub fn resolve(tab_id: &str, item: &Item, categories: &[CategoryId]) -> Option<CardDrop> {
    if tab_id == HISTORY_TAB {
        return (item.lane == Lane::QuickSend && item.expires_at.is_some())
            .then_some(CardDrop::Promote);
    }
    if !is_droppable(tab_id, categories) {
        return None;
    }
    if tab_id == FAVORITES_TAB {
        return (item.lane != Lane::QuickSend && !item.favorite).then_some(CardDrop::Favorite);
    }
    if item.has_category(&CategoryId(tab_id.to_owned())) {
        return None;
    }
    Some(CardDrop::Category(CategoryId(tab_id.to_owned())))
}

/// The pill under `(x, y)` that dropping `item` would change. Pills the item already belongs
/// to are not targets, so they are neither highlighted nor accepted.
pub fn drop_target_at<'a>(
    row: &RowGeometry,
    pills: &'a [PillRect],
    categories: &[CategoryId],
    item: &Item,
    x: f32,
    y: f32,
) -> Option<&'a str> {
    pill_at(row, pills, x, y, |tab| resolve(tab, item, categories).is_some())
}

/// Drop target id of the Quick Send box that appears while a shelf card is dragged.
pub const CARD_SEND_TARGET: &str = "quick-send";
/// Before a device id: that device, once Quick Send has opened into its devices.
const SEND_TO: &str = "quick-send:";
/// All of them at once.
pub const SEND_TO_ALL: &str = "*";
/// The ones that don't fit beside each other: pick one after the drop.
pub const SEND_TO_MORE: &str = "?";

pub fn send_target(device: &str) -> String {
    format!("{SEND_TO}{device}")
}

/// The device a target names (`""` for Quick Send itself), `None` when it isn't a send target.
pub fn send_target_device(target: &str) -> Option<&str> {
    if target == CARD_SEND_TARGET {
        return Some("");
    }
    target.strip_prefix(SEND_TO)
}

/// Where the in-shelf Quick Send box goes while a card is dragged: `true` for the start of the
/// card row (left, or top in a column shelf), `false` for the end. It takes the side farther
/// from the dragged card, so it never covers it; an exact tie goes to the end (right).
///
/// `card_start` is the card's offset from the start of the visible row, `card_len` its length
/// along the row and `viewport_len` the visible row's length (all logical pixels).
pub fn send_zone_at_start(card_start: f32, card_len: f32, viewport_len: f32) -> bool {
    let center = card_start + card_len / 2.0;
    // Farther from the start edge than from the end edge: the box goes at the start.
    center > viewport_len - center
}

#[cfg(test)]
mod tests {
    use super::*;
    use cloudwind_shelf_core::{ItemId, NewItem, Origin};

    #[test]
    fn send_zone_takes_the_side_farther_from_the_card() {
        // A card at the left edge: the box goes right.
        assert!(!send_zone_at_start(0.0, 150.0, 900.0));
        assert!(!send_zone_at_start(300.0, 150.0, 900.0));
        // A card at the right edge: the box goes left.
        assert!(send_zone_at_start(750.0, 150.0, 900.0));
        assert!(send_zone_at_start(400.0, 150.0, 900.0));
        // Exactly centred: right.
        assert!(!send_zone_at_start(375.0, 150.0, 900.0));
        // Partly scrolled out on either side.
        assert!(!send_zone_at_start(-100.0, 150.0, 900.0));
        assert!(send_zone_at_start(850.0, 150.0, 900.0));
    }

    fn row() -> RowGeometry {
        RowGeometry {
            origin_x: 100.0,
            origin_y: 40.0,
            height: 26.0,
            clip_left: 100.0,
            clip_right: 400.0,
        }
    }

    fn pills() -> Vec<PillRect> {
        let p = |id: &str, x: f32, width: f32| PillRect {
            id: id.into(),
            x,
            width,
        };
        // Top/bottom row: Star (40), Grid filter toggle (28, not in pills), Quick Send (95, not in pills),
        // All/history (45), categories.
        vec![
            p("favorites", 0.0, 40.0),
            p("history", 178.0, 45.0),
            p("cat-a", 228.0, 60.0),
            p("cat-b", 293.0, 60.0),
        ]
    }

    fn side_pills() -> Vec<PillRect> {
        let p = |id: &str, x: f32, width: f32| PillRect {
            id: id.into(),
            x,
            width,
        };
        // Side-column row: Star (28), Grid filter toggle (28), icon-only Quick Send (28),
        // All/history (45) starts at 99px instead of 178px, freeing space for collections.
        vec![
            p("favorites", 0.0, 28.0),
            p("history", 99.0, 45.0),
            p("cat-a", 149.0, 60.0),
            p("cat-b", 214.0, 60.0),
        ]
    }

    fn cats() -> Vec<CategoryId> {
        vec![CategoryId("cat-a".into()), CategoryId("cat-b".into())]
    }

    fn item(favorite: bool, category: Option<&str>) -> Item {
        let mut item = Item::from_new(
            ItemId("i1".into()),
            NewItem::from_text(Lane::Clipboard, "hi", Origin::device("pc"), 0),
        );
        item.favorite = favorite;
        item.category = category.map(|c| CategoryId(c.into()));
        item.categories = item.category.iter().cloned().collect();
        item
    }

    #[test]
    fn hits_favorites_and_categories() {
        let (row, pills, cats) = (row(), pills(), cats());
        assert_eq!(tab_at(&row, &pills, &cats, 110.0, 50.0), Some("favorites"));
        assert_eq!(tab_at(&row, &pills, &cats, 328.0, 40.0), Some("cat-a"));
        // Right edge of a pill is exclusive (228 + 60 = 288 -> window 388).
        assert_eq!(tab_at(&row, &pills, &cats, 388.0, 50.0), None);
    }

    #[test]
    fn quick_send_can_be_promoted_but_cannot_be_starred() {
        let mut item = item(false, None);
        item.lane = Lane::QuickSend;
        item.expires_at = Some(100);
        assert_eq!(resolve("favorites", &item, &cats()), None);
        assert_eq!(resolve("history", &item, &cats()), Some(CardDrop::Promote));
        assert_eq!(resolve("cat-a", &item, &cats()), Some(CardDrop::Category("cat-a".into())));
    }

    #[test]
    fn side_layout_icon_only_quick_send_shifts_targets_left() {
        let (row, pills, cats) = (row(), side_pills(), cats());
        // Grid toggle (local 33..61) and icon-only Quick Send (local 66..94) are never targets.
        for x in [140.0, 175.0] {
            assert_eq!(tab_at(&row, &pills, &cats, x, 50.0), None, "card drop x={x}");
            assert_eq!(
                import_target_at(&row, &pills, &cats, x, 50.0),
                None,
                "import x={x}"
            );
        }
        // "All" (history) sits at local 99..144 -> window 199..244.
        assert_eq!(import_target_at(&row, &pills, &cats, 210.0, 50.0), Some("history"));
        assert_eq!(tab_at(&row, &pills, &cats, 210.0, 50.0), None);
        // cat-a sits at local 149..209 -> window 249..309.
        assert_eq!(tab_at(&row, &pills, &cats, 260.0, 50.0), Some("cat-a"));
        assert_eq!(import_target_at(&row, &pills, &cats, 260.0, 50.0), Some("cat-a"));
    }

    #[test]
    fn views_and_gaps_are_not_targets() {
        let (row, pills, cats) = (row(), pills(), cats());
        for x in [150.0, 200.0, 290.0, 143.0] {
            assert_eq!(tab_at(&row, &pills, &cats, x, 50.0), None, "x={x}");
        }
    }

    #[test]
    fn outside_row_or_clip_misses() {
        let (row, pills, cats) = (row(), pills(), cats());
        assert_eq!(tab_at(&row, &pills, &cats, 110.0, 39.0), None);
        assert_eq!(tab_at(&row, &pills, &cats, 110.0, 66.0), None);
        // cat-b at 393..453 is clipped past clip_right (400).
        assert_eq!(tab_at(&row, &pills, &cats, 410.0, 50.0), None);
    }

    #[test]
    fn honours_scroll_offset() {
        let (pills, cats) = (pills(), cats());
        let scrolled = RowGeometry {
            origin_x: 100.0 - 150.0,
            ..row()
        };
        // cat-b's local 293..353 now sits at window 243..303.
        assert_eq!(tab_at(&scrolled, &pills, &cats, 250.0, 50.0), Some("cat-b"));
        // favorites scrolled out to the left of the clip.
        assert_eq!(tab_at(&scrolled, &pills, &cats, 90.0, 50.0), None);
    }

    #[test]
    fn stale_or_deleted_categories_are_ignored() {
        let (row, pills) = (row(), pills());
        let only_b = vec![CategoryId("cat-b".into())];
        assert_eq!(tab_at(&row, &pills, &only_b, 330.0, 50.0), None);
    }

    #[test]
    fn zero_width_pills_are_ignored() {
        let mut pills = pills();
        pills[0].width = 0.0;
        assert_eq!(tab_at(&row(), &pills, &cats(), 110.0, 50.0), None);
    }

    #[test]
    fn imports_target_history_and_collections_only() {
        let (row, pills, cats) = (row(), pills(), cats());
        assert_eq!(import_target_at(&row, &pills, &cats, 290.0, 50.0), Some("history"));
        assert_eq!(import_target_at(&row, &pills, &cats, 330.0, 50.0), Some("cat-a"));
        // Favorites, Grid filter toggle, and the Quick Send lane pill are not import targets.
        for x in [110.0, 150.0, 200.0] {
            assert_eq!(import_target_at(&row, &pills, &cats, x, 50.0), None, "x={x}");
        }
        // Clipped and off-row points miss.
        assert_eq!(import_target_at(&row, &pills, &cats, 410.0, 50.0), None);
        assert_eq!(import_target_at(&row, &pills, &cats, 290.0, 70.0), None);
    }

    #[test]
    fn resolves_category_and_favorite() {
        let cats = cats();
        assert_eq!(
            resolve("cat-a", &item(false, None), &cats),
            Some(CardDrop::Category(CategoryId("cat-a".into())))
        );
        assert_eq!(
            resolve("cat-a", &item(false, Some("cat-b")), &cats),
            Some(CardDrop::Category(CategoryId("cat-a".into())))
        );
        assert_eq!(
            resolve("favorites", &item(false, None), &cats),
            Some(CardDrop::Favorite)
        );
    }

    #[test]
    fn current_category_and_starred_pills_are_not_targets() {
        let (row, pills, cats) = (row(), pills(), cats());
        let in_a = item(true, Some("cat-a"));
        assert_eq!(
            drop_target_at(&row, &pills, &cats, &in_a, 330.0, 50.0),
            None
        );
        assert_eq!(
            drop_target_at(&row, &pills, &cats, &in_a, 110.0, 50.0),
            None
        );
        let plain = item(false, None);
        assert_eq!(
            drop_target_at(&row, &pills, &cats, &plain, 330.0, 50.0),
            Some("cat-a")
        );
        assert_eq!(
            drop_target_at(&row, &pills, &cats, &plain, 110.0, 50.0),
            Some("favorites")
        );
    }

    #[test]
    fn redundant_drops_are_noops() {
        let cats = cats();
        assert_eq!(resolve("cat-a", &item(false, Some("cat-a")), &cats), None);
        assert_eq!(resolve("favorites", &item(true, None), &cats), None);
        assert_eq!(resolve("history", &item(false, Some("cat-a")), &cats), None);
        assert_eq!(resolve("all", &item(false, None), &cats), None);
        assert_eq!(resolve("filter", &item(false, None), &cats), None);
        assert_eq!(resolve("quick-send", &item(false, None), &cats), None);
        assert_eq!(resolve("gone", &item(false, None), &cats), None);
    }
}

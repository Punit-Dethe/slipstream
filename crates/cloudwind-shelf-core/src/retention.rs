//! Pure retention rules (SHELF_PLAN 2.2). Store implementations call [`items_to_expire`] from
//! their `sweep()` so the policy lives in exactly one place.
//!
//! Rules:
//! - Favorites and concealed secrets stay. Collection membership prevents expiration of the file.
//! - All has its own age and count limits, including items that also belong to collections.
//! - The size limit is about the disk. It covers only files that Slipstream keeps for All alone:
//!   not text, not files in collections, not copied files that stay where they were.
//! - Any non-exempt item whose `expires_at <= now` expires. Quick Send items get `expires_at` from
//!   the Quick Send TTL at insert time ([`quick_send_expires_at`]); `None` means permanent ("Saved").
//! - **Clipboard lane** (non-exempt only): an item survives only if it is among the newest
//!   `clipboard_max_items` **and** younger than `clipboard_max_age_secs` (age `>= max_age` expires).
//!   Text, links and colours are small, so their age does not count, unless a history shorter than
//!   the default was chosen ([`RetentionPolicy::text_ages`]).
//!   Exempt items do not count toward the item limit. "Newest" orders by `created_at` descending,
//!   ties broken by id descending so the result is deterministic.

use serde::{Deserialize, Serialize};

use crate::model::{Item, ItemId, Lane, Payload};

pub const DEFAULT_QUICK_SEND_TTL_SECS: u64 = 24 * 3600;
pub const DEFAULT_CLIPBOARD_MAX_ITEMS: usize = 1_000;
pub const DEFAULT_CLIPBOARD_MAX_AGE_SECS: u64 = 15 * 86_400;
pub const DEFAULT_CLIPBOARD_MAX_BYTES: u64 = 512 * 1024 * 1024;
pub const DEFAULT_PREVIEW_MAX_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RetentionPolicy {
    /// Quick Send TTL used to compute `expires_at` for new Quick Send items.
    pub quick_send_ttl_secs: u64,
    /// Clipboard lane: keep at most this many (non-exempt) items.
    pub clipboard_max_items: usize,
    /// Clipboard lane: drop (non-exempt) items at least this old.
    pub clipboard_max_age_secs: u64,
    /// Total bytes of the files stored only for History.
    pub clipboard_max_bytes: u64,
    /// Total bytes of rebuildable thumbnails and link preview images.
    pub preview_max_bytes: u64,
}

impl Default for RetentionPolicy {
    fn default() -> Self {
        Self {
            quick_send_ttl_secs: DEFAULT_QUICK_SEND_TTL_SECS,
            clipboard_max_items: DEFAULT_CLIPBOARD_MAX_ITEMS,
            clipboard_max_age_secs: DEFAULT_CLIPBOARD_MAX_AGE_SECS,
            clipboard_max_bytes: DEFAULT_CLIPBOARD_MAX_BYTES,
            preview_max_bytes: DEFAULT_PREVIEW_MAX_BYTES,
        }
    }
}

/// Smallest History limits: at least one item, kept for at least one day.
pub const MIN_CLIPBOARD_MAX_ITEMS: usize = 1;
pub const MIN_CLIPBOARD_MAX_AGE_SECS: u64 = 86_400;

impl RetentionPolicy {
    /// Whether text goes by age too. Somebody who asks for a short history wants that for everything.
    pub fn text_ages(&self) -> bool {
        text_ages(self.clipboard_max_age_secs)
    }

    /// The policy with History limits raised to their minimums, so a stored or sent `0` can never
    /// wipe all of History.
    pub fn normalized(mut self) -> Self {
        self.clipboard_max_items = self.clipboard_max_items.max(MIN_CLIPBOARD_MAX_ITEMS);
        self.clipboard_max_age_secs = self.clipboard_max_age_secs.max(MIN_CLIPBOARD_MAX_AGE_SECS);
        self
    }
}

pub(crate) fn text_ages(max_age_secs: u64) -> bool {
    max_age_secs < DEFAULT_CLIPBOARD_MAX_AGE_SECS
}

/// Favorites, categorized items and concealed secrets are exempt from expiry of the file.
pub fn is_exempt(item: &Item) -> bool {
    item.favorite || item.is_categorized() || item.secret_concealed
}

/// `expires_at` for a Quick Send item created at `created_at`.
pub fn quick_send_expires_at(created_at: u64, policy: &RetentionPolicy) -> u64 {
    created_at.saturating_add(policy.quick_send_ttl_secs)
}

/// Ids of the items that should be removed at `now` under `policy`. Order: TTL expiries first in
/// input order, then clipboard evictions oldest-first. Never contains duplicates.
/// Concealed secrets stay protected until explicitly deleted.
pub fn items_to_expire(items: &[Item], now: u64, policy: &RetentionPolicy) -> Vec<ItemId> {
    let policy = &policy.normalized();
    let mut out: Vec<ItemId> = Vec::new();
    let mut clip: Vec<&Item> = Vec::new();
    for it in items {
        if !is_exempt(it) && it.expires_at.is_some_and(|t| t <= now) {
            out.push(it.id.clone());
        } else if it.lane == Lane::Clipboard
            && !it.favorite
            && !it.secret_concealed
            && !it.hidden_from_history
        {
            clip.push(it);
        }
    }
    sort_newest_first(&mut clip);
    let keep = clipboard_kept(&clip, now, policy);
    out.extend(
        clip.iter()
            .zip(keep)
            .rev()
            .filter(|(_, keep)| !keep)
            .map(|(it, _)| it.id.clone()),
    );
    out
}

/// The clipboard-lane, non-exempt items that survive (newest first). Mostly for tests and for
/// stores that want to show "will be kept" counts.
pub fn clipboard_survivors<'a>(
    items: &'a [Item],
    now: u64,
    policy: &RetentionPolicy,
) -> Vec<&'a Item> {
    let mut clip: Vec<&Item> = items
        .iter()
        .filter(|it| {
            !it.secret_concealed
                && it.lane == Lane::Clipboard
                && !it.favorite
                && !it.hidden_from_history
                && (it.is_categorized() || it.expires_at.is_none_or(|t| t > now))
        })
        .collect();
    sort_newest_first(&mut clip);
    let keep = clipboard_kept(&clip, now, policy);
    clip.into_iter()
        .zip(keep)
        .filter_map(|(it, keep)| keep.then_some(it))
        .collect()
}

fn sort_newest_first(v: &mut [&Item]) {
    v.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| b.id.cmp(&a.id))
    });
}

/// Which of `v`, sorted newest first, stay: young enough or text, within the count, and for files
/// that are here only for History also within the size. The newest of those always stays.
fn clipboard_kept(v: &[&Item], now: u64, policy: &RetentionPolicy) -> Vec<bool> {
    let mut left = policy.clipboard_max_bytes;
    let mut newest = true;
    v.iter()
        .enumerate()
        .map(|(rank, item)| {
            let is_file = matches!(
                item.payload,
                Payload::File { .. } | Payload::PendingFile { .. }
            );
            let aged = (is_file || policy.text_ages())
                && now.saturating_sub(item.created_at) >= policy.clipboard_max_age_secs;
            if aged || rank >= policy.clipboard_max_items {
                return false;
            }
            if !is_file || item.is_categorized() || std::mem::take(&mut newest) {
                return true;
            }
            let rest = left.checked_sub(item.payload.size());
            left = rest.unwrap_or(left);
            rest.is_some()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{CategoryId, NewItem, Origin};

    const DAY: u64 = 86_400;
    const NOW: u64 = 100 * DAY;

    fn clip(id: usize, created_at: u64) -> Item {
        Item::from_new(
            ItemId(format!("c{id:04}")),
            NewItem::from_text(
                Lane::Clipboard,
                format!("text {id}"),
                Origin::pc(None),
                created_at,
            ),
        )
    }

    fn picture(id: usize, created_at: u64) -> Item {
        let mut item = clip(id, created_at);
        item.payload = Payload::File {
            path: "a.png".into(),
            name: "a.png".into(),
            mime: "image/png".into(),
            size: 1,
            sha256: None,
        };
        item
    }

    fn quick(id: &str, created_at: u64, expires_at: Option<u64>) -> Item {
        Item::from_new(
            ItemId(id.into()),
            NewItem::from_text(Lane::QuickSend, "hi", Origin::device("Pixel"), created_at)
                .expiring_at(expires_at),
        )
    }

    fn p() -> RetentionPolicy {
        RetentionPolicy::default()
    }

    #[test]
    fn defaults() {
        let p = p();
        assert_eq!(p.clipboard_max_items, 1_000);
        assert_eq!(p.clipboard_max_age_secs, 15 * DAY);
        assert_eq!(p.quick_send_ttl_secs, 24 * 3600);
        assert_eq!(quick_send_expires_at(10, &p), 10 + 24 * 3600);
        assert_eq!(quick_send_expires_at(u64::MAX, &p), u64::MAX);
    }

    #[test]
    fn exactly_1000_kept() {
        let items: Vec<Item> = (0..1000).map(|i| clip(i, NOW - i as u64)).collect();
        assert!(items_to_expire(&items, NOW, &p()).is_empty());
        assert_eq!(clipboard_survivors(&items, NOW, &p()).len(), 1000);
    }

    #[test]
    fn item_1001_evicts_oldest() {
        let items: Vec<Item> = (0..1001).map(|i| clip(i, NOW - i as u64)).collect();
        assert_eq!(
            items_to_expire(&items, NOW, &p()),
            vec![ItemId("c1000".into())]
        );
    }

    #[test]
    fn overflow_evicted_oldest_first_and_ties_deterministic() {
        // 1003 items all created at the same second: the three with the smallest ids go.
        let items: Vec<Item> = (0..1003).map(|i| clip(i, NOW)).collect();
        let gone = items_to_expire(&items, NOW, &p());
        assert_eq!(
            gone,
            vec![
                ItemId("c0000".into()),
                ItemId("c0001".into()),
                ItemId("c0002".into())
            ]
        );
    }

    #[test]
    fn fifteen_day_boundary() {
        let max = 15 * DAY;
        let items = vec![
            picture(1, NOW - max + 1),
            picture(2, NOW - max),
            clip(4, NOW - max),
            picture(3, NOW - max - 1),
        ];
        let gone = items_to_expire(&items, NOW, &p());
        assert_eq!(gone, vec![ItemId("c0003".into()), ItemId("c0002".into())]);
        assert_eq!(clipboard_survivors(&items, NOW, &p()).len(), 2);

        // A shorter history than usual was chosen on purpose, so it covers text.
        let week = RetentionPolicy {
            clipboard_max_age_secs: 7 * DAY,
            ..p()
        };
        assert_eq!(items_to_expire(&items, NOW, &week).len(), 4);
    }

    #[test]
    fn retention_expires_all_membership_without_touching_categories() {
        let mut fav_old = clip(1, NOW - 40 * DAY);
        fav_old.favorite = true;
        let mut cat_old = picture(2, NOW - 40 * DAY);
        cat_old.category = Some(CategoryId("prompts".into()));
        let mut items = vec![fav_old, cat_old];
        // 500 newer regular items: exempt ones do not count toward the limit.
        items.extend((0..500).map(|i| clip(100 + i, NOW - i as u64)));
        assert_eq!(items_to_expire(&items, NOW, &p()), [items[1].id.clone()]);

        let mut q = quick("q", 0, Some(10));
        q.favorite = true;
        let mut qc = quick("qc", 0, Some(10));
        qc.category = Some(CategoryId("assets".into()));
        assert!(items_to_expire(&[q.clone(), qc], NOW, &p()).is_empty());
        assert_eq!(q.effective_expires_at(), None);
    }

    #[test]
    fn quick_send_ttl() {
        let items = vec![
            quick("past", 0, Some(NOW - 1)),
            quick("now", 0, Some(NOW)),
            quick("future", 0, Some(NOW + 1)),
            quick("saved", 0, None),
        ];
        let gone = items_to_expire(&items, NOW, &p());
        assert_eq!(gone, vec![ItemId("past".into()), ItemId("now".into())]);
    }

    #[test]
    fn quick_send_not_subject_to_clipboard_limits() {
        let items: Vec<Item> = (0..600).map(|i| quick(&format!("q{i}"), 0, None)).collect();
        assert!(items_to_expire(&items, NOW, &p()).is_empty());
    }

    #[test]
    fn custom_policy_and_combined() {
        let pol = RetentionPolicy {
            clipboard_max_items: 2,
            clipboard_max_age_secs: 10 * DAY,
            ..p()
        };
        let items = vec![
            clip(1, NOW),            // kept
            clip(2, NOW - 5 * DAY),  // kept
            clip(3, NOW - 6 * DAY),  // over the count
            clip(4, NOW - 50 * DAY), // too old
        ];
        assert_eq!(
            items_to_expire(&items, NOW, &pol),
            vec![ItemId("c0004".into()), ItemId("c0003".into())]
        );
        let zero = RetentionPolicy {
            clipboard_max_items: 0,
            ..p()
        };
        // 0 is raised to the 1-item minimum: the newest History item always survives.
        assert_eq!(items_to_expire(&items, NOW, &zero).len(), 3);
    }

    #[test]
    fn clipboard_with_explicit_expiry_counted_once() {
        let mut c = picture(1, NOW - 20 * DAY);
        c.expires_at = Some(NOW - 1);
        assert_eq!(
            items_to_expire(&[c], NOW, &p()),
            vec![ItemId("c0001".into())]
        );
    }
}

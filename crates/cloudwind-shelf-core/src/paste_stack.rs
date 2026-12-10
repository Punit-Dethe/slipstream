//! Pure, OS-agnostic Paste Stack state machine for sequential `Ctrl+V` / `Cmd+V` pasting.
//!
//! Users enqueue shelf items in order (`1`, `2`, `3`…), arm the stack targeting the foreground
//! app, and press normal `Ctrl+V` / `Cmd+V` repeatedly:
//! - [`PasteStack::arm`] returns the first item to stage onto the clipboard.
//! - Each [`PasteStack::on_paste_triggered`] pops the just-pasted front item and returns the next
//!   item to pre-stage onto the clipboard, auto-disarming once the queue empties.
//! - [`PasteStack::on_foreground_app_changed`] auto-disarms immediately if the user switches to a
//!   different app/window so the stack never pastes into the wrong target.
//!
//! **Collect mode** (the Paste-app model, docs/research/MULTI_PASTE.md): [`PasteStack::start_collecting`]
//! arms the stack for *any* app. Every clipboard copy is appended ([`PasteStack::on_copied`]),
//! every `Ctrl+V` / `Cmd+V` pops the front item first-copied-first ([`PasteStack::on_collect_paste`]),
//! and pasting the last item ends the mode.

use std::collections::VecDeque;

use crate::ItemId;

/// The armed target while collecting: whichever app is in front.
pub const ANY_APP_TARGET: &str = "*";

/// What a `Ctrl+V` / `Cmd+V` did to a collecting stack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CollectPaste {
    /// Not collecting: nothing changes.
    Ignored,
    /// Collecting but empty: what was pasted did not come from the stack.
    Empty,
    /// The front item was pasted and removed; this one is next and goes on the clipboard.
    Next(ItemId),
    /// The last item was pasted: the stack is empty and collect mode has ended.
    Finished,
}

/// Ordered queue of items staged for sequential paste.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PasteStack {
    queue: VecDeque<ItemId>,
    armed_target: Option<String>,
    collecting: bool,
    plain_text: bool,
}

impl PasteStack {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.queue.len()
    }

    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    pub fn is_armed(&self) -> bool {
        self.armed_target.is_some()
    }

    pub fn armed_target(&self) -> Option<&str> {
        self.armed_target.as_deref()
    }

    pub fn front(&self) -> Option<&ItemId> {
        self.queue.front()
    }

    pub fn items(&self) -> impl Iterator<Item = &ItemId> {
        self.queue.iter()
    }

    /// 1-based badge number for `id`, or `None` if not queued.
    pub fn position_of(&self, id: &ItemId) -> Option<usize> {
        self.queue.iter().position(|it| it == id).map(|i| i + 1)
    }

    /// Append an item to the back of the stack and return its 1-based position.
    pub fn enqueue(&mut self, id: ItemId) -> usize {
        self.queue.push_back(id);
        self.queue.len()
    }

    /// Toggle an item in the stack: removes it if already queued, otherwise appends it.
    /// Returns `Some(1-based pos)` if added, or `None` if removed.
    pub fn toggle(&mut self, id: ItemId) -> Option<usize> {
        if let Some(idx) = self.queue.iter().position(|it| it == &id) {
            self.remove(idx);
            None
        } else {
            Some(self.enqueue(id))
        }
    }

    /// Remove the item at 0-based index `idx`. Auto-disarms if the stack becomes empty.
    pub fn remove(&mut self, idx: usize) -> Option<ItemId> {
        let removed = self.queue.remove(idx)?;
        if self.queue.is_empty() && !self.collecting {
            self.armed_target = None;
        }
        Some(removed)
    }

    /// Remove all occurrences of `id` (e.g. if the underlying item was deleted).
    /// Auto-disarms if the stack becomes empty. Returns whether any entry was removed.
    pub fn remove_item(&mut self, id: &ItemId) -> bool {
        let before = self.queue.len();
        self.queue.retain(|it| it != id);
        if self.queue.is_empty() && !self.collecting {
            self.armed_target = None;
        }
        self.queue.len() != before
    }

    /// Move the item at index `from` to index `to`. Returns `false` if either index is out of range.
    pub fn move_item(&mut self, from: usize, to: usize) -> bool {
        let len = self.queue.len();
        if from >= len || to >= len {
            return false;
        }
        if from == to {
            return true;
        }
        if let Some(item) = self.queue.remove(from) {
            self.queue.insert(to, item);
            true
        } else {
            false
        }
    }

    /// Empty the stack and disarm it immediately (ending collect mode too).
    pub fn clear(&mut self) {
        self.queue.clear();
        self.armed_target = None;
        self.collecting = false;
        self.plain_text = false;
    }

    /// Whether the stack should stage text items as plain text (stripping HTML/RTF formatting).
    pub fn plain_text(&self) -> bool {
        self.plain_text
    }

    /// Toggle plain-text staging mode and return the new state.
    pub fn toggle_plain_text(&mut self) -> bool {
        self.plain_text = !self.plain_text;
        self.plain_text
    }

    /// Flip the order of all queued items (FIFO <-> LIFO) and return the new front item, if any.
    pub fn reverse(&mut self) -> Option<ItemId> {
        self.queue.make_contiguous().reverse();
        self.queue.front().cloned()
    }

    /// Arm the stack for `target_app_id` and return the first item to stage onto the clipboard.
    /// Returns `None` (and leaves the stack disarmed) if the stack is empty.
    pub fn arm(&mut self, target_app_id: impl Into<String>) -> Option<ItemId> {
        let first = self.queue.front()?.clone();
        self.armed_target = Some(target_app_id.into());
        Some(first)
    }

    /// Disarm the stack while keeping any remaining queued items (ending collect mode too).
    /// Returns `true` if the stack was armed.
    pub fn disarm(&mut self) -> bool {
        self.collecting = false;
        self.armed_target.take().is_some()
    }

    /// Whether collect mode is on: copies append and pastes in any app pop the front.
    pub fn is_collecting(&self) -> bool {
        self.collecting
    }

    /// Start collect mode (armed for any app). Returns the front item to put on the clipboard,
    /// or `None` while the stack is empty (the next copy becomes the front).
    pub fn start_collecting(&mut self) -> Option<ItemId> {
        self.collecting = true;
        self.armed_target = Some(ANY_APP_TARGET.to_owned());
        self.queue.front().cloned()
    }

    /// End collect mode, keeping the queued items. Returns whether it was on.
    pub fn stop_collecting(&mut self) -> bool {
        let was = self.collecting;
        if was {
            self.collecting = false;
            self.armed_target = None;
        }
        was
    }

    /// The user copied `ids` (one clipboard change; several for a multi-file copy) while
    /// collecting: append them in order. Returns the front item when the copy displaced it from
    /// the clipboard and it must be put back, so the next paste is still first-copied-first.
    /// `None` when not collecting or when the copy itself is the (only) front item.
    pub fn on_copied(&mut self, ids: &[ItemId]) -> Option<ItemId> {
        if !self.collecting || ids.is_empty() {
            return None;
        }
        let was_empty = self.queue.is_empty();
        self.queue.extend(ids.iter().cloned());
        if was_empty && ids.len() == 1 {
            None
        } else {
            self.queue.front().cloned()
        }
    }

    /// A paste happened while collecting: pop the front item (it was on the clipboard).
    pub fn on_collect_paste(&mut self) -> CollectPaste {
        if !self.collecting {
            return CollectPaste::Ignored;
        }
        if self.queue.pop_front().is_none() {
            return CollectPaste::Empty;
        }
        match self.queue.front() {
            Some(next) => CollectPaste::Next(next.clone()),
            None => {
                self.collecting = false;
                self.armed_target = None;
                self.plain_text = false;
                CollectPaste::Finished
            }
        }
    }

    /// Record that the user pasted the current front item into the target app.
    ///
    /// Pops the front item and returns the *next* item to pre-stage onto the clipboard.
    /// When the popped item was the last one, auto-disarms and returns `None`.
    /// No-op returning `None` when not armed.
    pub fn on_paste_triggered(&mut self) -> Option<ItemId> {
        if !self.is_armed() {
            return None;
        }
        self.queue.pop_front();
        match self.queue.front() {
            Some(next) => Some(next.clone()),
            None => {
                self.armed_target = None;
                None
            }
        }
    }

    /// Notify that the foreground window/app changed to `app_id`.
    ///
    /// Auto-disarms immediately if the stack was armed for a different app, returning `true`
    /// so the host tears down its OS paste hook right away.
    pub fn on_foreground_app_changed(&mut self, app_id: &str) -> bool {
        match self.armed_target.as_deref() {
            Some(target) if target != app_id && target != ANY_APP_TARGET => {
                self.armed_target = None;
                true
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(s: &str) -> ItemId {
        ItemId(s.to_owned())
    }

    #[test]
    fn enqueue_reorder_remove_and_positions() {
        let mut s = PasteStack::new();
        assert!(s.is_empty());
        assert_eq!(s.enqueue(id("a")), 1);
        assert_eq!(s.enqueue(id("b")), 2);
        assert_eq!(s.enqueue(id("c")), 3);
        assert_eq!(s.position_of(&id("a")), Some(1));
        assert_eq!(s.position_of(&id("b")), Some(2));
        assert_eq!(s.position_of(&id("c")), Some(3));
        assert_eq!(s.position_of(&id("missing")), None);

        assert!(s.move_item(2, 0));
        let order: Vec<_> = s.items().cloned().collect();
        assert_eq!(order, vec![id("c"), id("a"), id("b")]);
        assert!(!s.move_item(9, 0));
        assert!(!s.move_item(0, 9));

        assert_eq!(s.remove(1), Some(id("a")));
        assert_eq!(s.remove(99), None);
        let order: Vec<_> = s.items().cloned().collect();
        assert_eq!(order, vec![id("c"), id("b")]);
        assert_eq!(s.position_of(&id("c")), Some(1));
        assert_eq!(s.position_of(&id("b")), Some(2));
    }

    #[test]
    fn arm_sequential_pop_and_auto_disarm_on_empty() {
        let mut s = PasteStack::new();
        assert_eq!(s.arm("hwnd:100"), None);
        assert!(!s.is_armed());

        s.enqueue(id("first"));
        s.enqueue(id("second"));
        s.enqueue(id("third"));

        assert_eq!(s.arm("hwnd:100"), Some(id("first")));
        assert!(s.is_armed());
        assert_eq!(s.armed_target(), Some("hwnd:100"));
        assert_eq!(s.len(), 3);

        // User pastes #1 -> next staged is #2
        assert_eq!(s.on_paste_triggered(), Some(id("second")));
        assert!(s.is_armed());
        assert_eq!(s.len(), 2);

        // User pastes #2 -> next staged is #3
        assert_eq!(s.on_paste_triggered(), Some(id("third")));
        assert!(s.is_armed());
        assert_eq!(s.len(), 1);

        // User pastes #3 -> empty & auto-disarmed
        assert_eq!(s.on_paste_triggered(), None);
        assert!(!s.is_armed());
        assert!(s.is_empty());
        assert_eq!(s.armed_target(), None);

        // Further triggers are no-ops
        assert_eq!(s.on_paste_triggered(), None);
    }

    #[test]
    fn auto_disarms_on_foreground_app_switch() {
        let mut s = PasteStack::new();
        s.enqueue(id("a"));
        s.enqueue(id("b"));
        assert_eq!(s.arm("hwnd:42"), Some(id("a")));

        // Same app stays armed
        assert!(!s.on_foreground_app_changed("hwnd:42"));
        assert!(s.is_armed());

        // Switching app disarms immediately while preserving remaining items
        assert!(s.on_foreground_app_changed("hwnd:99"));
        assert!(!s.is_armed());
        assert_eq!(s.len(), 2);

        // Paste triggers while disarmed do nothing
        assert_eq!(s.on_paste_triggered(), None);
        assert_eq!(s.len(), 2);

        // Subsequent app switches report false (already disarmed)
        assert!(!s.on_foreground_app_changed("hwnd:77"));
    }

    #[test]
    fn disarm_clear_and_remove_cleanup() {
        let mut s = PasteStack::new();
        s.enqueue(id("x"));
        s.enqueue(id("y"));
        assert_eq!(s.arm("pid:7"), Some(id("x")));

        assert!(s.disarm());
        assert!(!s.is_armed());
        assert!(!s.disarm());
        assert_eq!(s.len(), 2);

        assert_eq!(s.arm("pid:7"), Some(id("x")));
        assert!(s.remove_item(&id("x")));
        assert!(s.is_armed());
        assert!(s.remove_item(&id("y")));
        // Emptying via remove auto-disarms
        assert!(!s.is_armed());

        s.enqueue(id("z"));
        s.arm("pid:7");
        s.clear();
        assert!(s.is_empty());
        assert!(!s.is_armed());
    }

    #[test]
    fn toggle_adds_and_removes() {
        let mut s = PasteStack::new();
        assert_eq!(s.toggle(id("a")), Some(1));
        assert_eq!(s.toggle(id("b")), Some(2));
        assert_eq!(s.toggle(id("a")), None);
        assert_eq!(s.position_of(&id("b")), Some(1));
    }

    #[test]
    fn collect_appends_copies_and_restages_the_front() {
        let mut s = PasteStack::new();
        // Copies before collect mode are ignored.
        assert_eq!(s.on_copied(&[id("early")]), None);
        assert!(s.is_empty());

        assert_eq!(s.start_collecting(), None);
        assert!(s.is_collecting());
        assert!(s.is_armed());
        assert_eq!(s.armed_target(), Some(ANY_APP_TARGET));

        // First copy is the front and already on the clipboard: nothing to restage.
        assert_eq!(s.on_copied(&[id("a")]), None);
        // Later copies displace the front from the clipboard: put it back.
        assert_eq!(s.on_copied(&[id("b")]), Some(id("a")));
        assert_eq!(s.on_copied(&[id("c")]), Some(id("a")));
        let order: Vec<_> = s.items().cloned().collect();
        assert_eq!(order, vec![id("a"), id("b"), id("c")]);
        // Any-app collect mode never disarms on a foreground switch.
        assert!(!s.on_foreground_app_changed("hwnd:5"));
        assert!(s.is_collecting());

        // A multi-file copy appends every item in order and restages the front.
        let mut t = PasteStack::new();
        t.start_collecting();
        assert_eq!(t.on_copied(&[id("f1"), id("f2")]), Some(id("f1")));
        assert_eq!(t.len(), 2);
    }

    #[test]
    fn collect_pastes_fifo_and_finishes_on_the_last_item() {
        let mut s = PasteStack::new();
        assert_eq!(s.on_collect_paste(), CollectPaste::Ignored);
        s.start_collecting();
        // Pasting with an empty stack pastes something else: the mode stays on.
        assert_eq!(s.on_collect_paste(), CollectPaste::Empty);
        assert!(s.is_collecting());

        s.on_copied(&[id("1")]);
        s.on_copied(&[id("2")]);
        s.on_copied(&[id("3")]);
        assert_eq!(s.on_collect_paste(), CollectPaste::Next(id("2")));
        // Copying while armed appends at the end and does not paste.
        assert_eq!(s.on_copied(&[id("4")]), Some(id("2")));
        assert_eq!(s.on_collect_paste(), CollectPaste::Next(id("3")));
        assert_eq!(s.on_collect_paste(), CollectPaste::Next(id("4")));
        assert_eq!(s.on_collect_paste(), CollectPaste::Finished);
        // Auto-close on empty: collect mode and arming are over.
        assert!(s.is_empty());
        assert!(!s.is_collecting());
        assert!(!s.is_armed());
        assert_eq!(s.on_collect_paste(), CollectPaste::Ignored);
        assert_eq!(s.on_copied(&[id("late")]), None);
        assert!(s.is_empty());
    }

    #[test]
    fn collect_clear_stop_and_selection_seed() {
        // Selection -> stack: queued items become the front, staged at once.
        let mut s = PasteStack::new();
        s.enqueue(id("sel1"));
        s.enqueue(id("sel2"));
        assert_eq!(s.start_collecting(), Some(id("sel1")));
        assert_eq!(s.on_copied(&[id("copied")]), Some(id("sel1")));
        let order: Vec<_> = s.items().cloned().collect();
        assert_eq!(order, vec![id("sel1"), id("sel2"), id("copied")]);

        // Deleting every item keeps collecting (the next copy starts over).
        s.remove_item(&id("sel1"));
        s.remove_item(&id("sel2"));
        s.remove_item(&id("copied"));
        assert!(s.is_collecting());
        assert!(s.is_armed());

        // Stop (shortcut again / pause) keeps the items; the x clears and ends.
        s.on_copied(&[id("k")]);
        assert!(s.stop_collecting());
        assert!(!s.stop_collecting());
        assert!(!s.is_armed());
        assert_eq!(s.len(), 1);
        s.start_collecting();
        s.clear();
        assert!(s.is_empty());
        assert!(!s.is_collecting());
        assert!(!s.is_armed());
        // Pause (disarm) ends collect mode too.
        s.start_collecting();
        assert!(s.disarm());
        assert!(!s.is_collecting());
    }

    #[test]
    fn reverse_and_plain_text() {
        let mut s = PasteStack::new();
        s.enqueue(id("a"));
        s.enqueue(id("b"));
        s.enqueue(id("c"));
        s.start_collecting();

        // Reverse flips FIFO -> LIFO and returns the new front.
        assert_eq!(s.reverse(), Some(id("c")));
        assert_eq!(s.items().cloned().collect::<Vec<_>>(), vec![id("c"), id("b"), id("a")]);

        // Plain-text toggle resets when cleared.
        assert!(!s.plain_text());
        assert!(s.toggle_plain_text());
        assert!(s.plain_text());

        s.clear();
        assert!(s.is_empty());
        assert!(!s.is_collecting());
        assert!(!s.is_armed());
        assert!(!s.plain_text());
    }
}

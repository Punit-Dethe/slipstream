//! Pure, OS-agnostic Paste Stack state machine for sequential `Ctrl+V` / `Cmd+V` pasting.
//!
//! Users enqueue shelf items in order (`1`, `2`, `3`…), arm the stack targeting the foreground
//! app, and press normal `Ctrl+V` / `Cmd+V` repeatedly:
//! - [`PasteStack::arm`] returns the first item to stage onto the clipboard.
//! - Each [`PasteStack::on_paste_triggered`] pops the just-pasted front item and returns the next
//!   item to pre-stage onto the clipboard, auto-disarming once the queue empties.
//! - [`PasteStack::on_foreground_app_changed`] auto-disarms immediately if the user switches to a
//!   different app/window so the stack never pastes into the wrong target.

use std::collections::VecDeque;

use crate::ItemId;

/// Ordered queue of items staged for sequential paste.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PasteStack {
    queue: VecDeque<ItemId>,
    armed_target: Option<String>,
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
        if self.queue.is_empty() {
            self.armed_target = None;
        }
        Some(removed)
    }

    /// Remove all occurrences of `id` (e.g. if the underlying item was deleted).
    /// Auto-disarms if the stack becomes empty. Returns whether any entry was removed.
    pub fn remove_item(&mut self, id: &ItemId) -> bool {
        let before = self.queue.len();
        self.queue.retain(|it| it != id);
        if self.queue.is_empty() {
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

    /// Empty the stack and disarm it immediately.
    pub fn clear(&mut self) {
        self.queue.clear();
        self.armed_target = None;
    }

    /// Arm the stack for `target_app_id` and return the first item to stage onto the clipboard.
    /// Returns `None` (and leaves the stack disarmed) if the stack is empty.
    pub fn arm(&mut self, target_app_id: impl Into<String>) -> Option<ItemId> {
        let first = self.queue.front()?.clone();
        self.armed_target = Some(target_app_id.into());
        Some(first)
    }

    /// Disarm the stack while keeping any remaining queued items.
    /// Returns `true` if the stack was armed.
    pub fn disarm(&mut self) -> bool {
        self.armed_target.take().is_some()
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
            Some(target) if target != app_id => {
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
}

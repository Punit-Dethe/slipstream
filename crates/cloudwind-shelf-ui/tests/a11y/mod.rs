//! Reads the accessibility tree the way a screen reader's bridge does.

use super::slint::{
    self,
    platform::{Key, WindowEvent},
    ComponentHandle, SharedString,
};
use i_slint_core::{
    accessibility::{AccessibilityAction, AccessibleStringProperty},
    item_tree::ItemRc,
    items::AccessibleRole,
    window::WindowInner,
};

pub struct Node {
    pub item: ItemRc,
    pub role: AccessibleRole,
    pub label: String,
}

impl Node {
    pub fn get(&self, what: AccessibleStringProperty) -> String {
        self.item
            .accessible_string_property(what)
            .map(|s| s.to_string())
            .unwrap_or_default()
    }
    #[allow(dead_code)]
    pub fn index(&self) -> i32 {
        self.get(AccessibleStringProperty::ItemIndex)
            .parse()
            .unwrap_or(-1)
    }
    pub fn is(&self, what: AccessibleStringProperty) -> bool {
        self.get(what) == "true"
    }
    #[allow(dead_code)]
    pub fn press(&self) {
        self.item.accessible_action(&AccessibilityAction::Default);
    }
}

fn walk(item: ItemRc, out: &mut Vec<Node>) {
    if !item.is_visible() {
        return;
    }
    let role = item.accessible_role();
    if role != AccessibleRole::None {
        let label = item
            .accessible_string_property(AccessibleStringProperty::Label)
            .map(|s| s.to_string())
            .unwrap_or_default();
        out.push(Node {
            item: item.clone(),
            role,
            label,
        });
    }
    let mut child = item.first_child();
    while let Some(next) = child {
        child = next.next_sibling();
        walk(next, out);
    }
}

/// Every visible element with a role, in reading order.
pub fn tree(window: &slint::Window) -> Vec<Node> {
    slint::platform::update_timers_and_animations();
    let mut out = Vec::new();
    walk(
        ItemRc::new_root(WindowInner::from_pub(window).component()),
        &mut out,
    );
    out
}

/// Controls nobody could name, use or tell apart. Empty when all is well.
pub fn problems(window: &slint::Window) -> Vec<String> {
    let mut bad = Vec::new();
    for node in tree(window) {
        let control = matches!(
            node.role,
            AccessibleRole::Button
                | AccessibleRole::Checkbox
                | AccessibleRole::Combobox
                | AccessibleRole::ListItem
                | AccessibleRole::RadioButton
                | AccessibleRole::Slider
                | AccessibleRole::Spinbox
                | AccessibleRole::Switch
                | AccessibleRole::Tab
                | AccessibleRole::TextInput
                | AccessibleRole::ProgressIndicator
                | AccessibleRole::Image
        );
        if control && node.label.trim().is_empty() {
            let at = node.item.map_to_window(Default::default());
            bad.push(format!("{:?} without a name at {at:?}", node.role));
        }
        let acts = !matches!(
            node.role,
            AccessibleRole::TextInput
                | AccessibleRole::Slider
                | AccessibleRole::ProgressIndicator
                | AccessibleRole::Image
        );
        if control
            && acts
            && !node
                .item
                .supported_accessibility_actions()
                .contains(i_slint_core::accessibility::SupportedAccessibilityAction::Default)
        {
            bad.push(format!(
                "{:?} \"{}\" can't be pressed",
                node.role, node.label
            ));
        }
        if !node.get(AccessibleStringProperty::Checked).is_empty()
            && node.is(AccessibleStringProperty::Checked)
            && !node.is(AccessibleStringProperty::Checkable)
        {
            bad.push(format!("\"{}\" hides that it is checked", node.label));
        }
        if node.role == AccessibleRole::Slider
            && node
                .get(AccessibleStringProperty::Value)
                .parse::<f32>()
                .is_err()
        {
            bad.push(format!("slider \"{}\" has no number", node.label));
        }
    }
    bad
}

/// All words a screen reader could get at.
#[allow(dead_code)]
pub fn everything_spoken(window: &slint::Window) -> String {
    use AccessibleStringProperty as P;
    tree(window)
        .iter()
        .flat_map(|n| {
            [
                P::Label,
                P::Value,
                P::Description,
                P::PlaceholderText,
                P::Id,
            ]
            .map(|p| n.get(p))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn key<C: ComponentHandle>(ui: &C, key: impl Into<SharedString>) {
    let text: SharedString = key.into();
    ui.window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    ui.window()
        .dispatch_event(WindowEvent::KeyReleased { text });
    slint::platform::update_timers_and_animations();
}

#[allow(dead_code)]
pub fn chord<C: ComponentHandle>(ui: &C, modifier: Key, with: impl Into<SharedString>) {
    let modifier: SharedString = modifier.into();
    ui.window().dispatch_event(WindowEvent::KeyPressed {
        text: modifier.clone(),
    });
    key(ui, with);
    ui.window()
        .dispatch_event(WindowEvent::KeyReleased { text: modifier });
    slint::platform::update_timers_and_animations();
}

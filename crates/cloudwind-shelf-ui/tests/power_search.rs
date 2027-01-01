//! End-to-end verification of Paste-style Power Search in the Shelf UI:
//! - Zero-syntax inline suggestions (typing "lin" suggests Links without `type:`).
//! - Tab promotes the top suggestion into an inline removable chip, clears draft text, and
//!   surfaces progressive narrowed contextual suggestions (no zero-result dead ends).
//! - Stacking multiple chips (Type + App + Date/Domain) + free-text + typo tolerance.
//! - Arrow navigation + Enter in suggestions vs Enter focusing cards.
//! - Backspace on empty input pops the rightmost chip; X removes a specific chip.
//! - Layered Escape: dismisses dropdown -> clears search & chips -> closes shelf.
//! - Context recovery (`Ctrl+G` / `show_in_context`): jumps from search results straight to the
//!   item's chronological slot in All / Drop and focuses it.

use std::{rc::Rc, sync::Arc};

use cloudwind_shelf_core::{
    fake::FakeShelfApi, DateFilter, ItemId, Lane, NewItem, Origin, SearchToken, ShelfApi,
    SourceApp, TypeFilter,
};
use cloudwind_shelf_ui::{
    slint::{
        self,
        platform::{
            software_renderer::MinimalSoftwareWindow, Key, Platform, WindowAdapter, WindowEvent,
        },
        ComponentHandle, Model,
    },
    CardKind, ShelfController, ShelfWindow,
};

const NOW: u64 = 1_800_000_000;

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(
            slint::platform::software_renderer::RepaintBufferType::NewBuffer,
        ))
    }
}

fn press(w: &ShelfWindow, key: Key) {
    w.window()
        .dispatch_event(WindowEvent::KeyPressed { text: key.into() });
    w.window()
        .dispatch_event(WindowEvent::KeyReleased { text: key.into() });
}

fn suggestion_labels(w: &ShelfWindow) -> Vec<String> {
    w.get_search_suggestions()
        .iter()
        .map(|s| s.label.to_string())
        .collect()
}

fn token_labels(w: &ShelfWindow) -> Vec<String> {
    w.get_search_tokens()
        .iter()
        .map(|t| t.label.to_string())
        .collect()
}

#[test]
fn power_search_inline_chips_progressive_narrowing_keyboard_loop_and_context_recovery() {
    slint::platform::set_platform(Box::new(Headless)).expect("headless platform");

    let api = Arc::new(FakeShelfApi::with_now(NOW));
    // Add a distinctive recent link from Antigravity so we can test progressive narrowing + domain
    // + typo tolerance + context recovery deterministically.
    let target_link = api
        .store()
        .insert(
            NewItem::from_text(
                Lane::Clipboard,
                "https://github.com/cloudwind/power-search-spec",
                Origin::pc(Some(SourceApp {
                    name: "Antigravity".into(),
                    key: None,
                    icon_png: None,
                })),
                NOW - 5_000,
            )
            .with_custom_title(Some("Power Search Architecture".into())),
        )
        .unwrap();
    // Add a text-only clip from an app ("Obsidian") that has NO links, to verify progressive
    // narrowing excludes apps with zero matching links.
    api.store()
        .insert(NewItem::from_text(
            Lane::Clipboard,
            "Daily standup checklist",
            Origin::pc(Some(SourceApp {
                name: "Obsidian".into(),
                key: None,
                icon_png: None,
            })),
            NOW - 10,
        ))
        .unwrap();

    let ctrl = ShelfController::attach_deterministic(
        ShelfWindow::new().expect("window"),
        api.clone() as Arc<dyn ShelfApi>,
        NOW,
    );
    ctrl.set_reduced_motion(true);
    let w = ctrl.window();
    w.window().set_size(slint::LogicalSize::new(
        w.get_shelf_canvas_width(),
        w.get_shelf_canvas_height(),
    ));
    w.show().unwrap();
    w.window().dispatch_event(WindowEvent::WindowActiveChanged(true));

    // 1. Zero-syntax autocomplete: typing "lin" opens suggestions with "Links" first!
    ctrl.select_tab("history");
    let total_history = w.get_total_card_count();
    w.invoke_focus_search();
    ctrl.set_search("lin");
    assert!(w.get_search_suggestions_open(), "typing 'lin' opens suggestions");
    assert_eq!(
        suggestion_labels(w).first().map(String::as_str),
        Some("Links"),
        "Links should be the top zero-syntax suggestion: {:?}",
        suggestion_labels(w)
    );

    // A top shelf shows them in the collections row, which moves along.
    assert!(w.get_suggestions_in_row());
    let top = w.get_search_suggestions().iter().next().unwrap();
    assert_eq!((top.typed.as_str(), top.ending.as_str()), ("Lin", "ks"));
    let row_x = || {
        let _ = w.get_tab_row_x(); // starts the move, which the next tick ends
        slint::platform::update_timers_and_animations();
        w.get_tab_row_x()
    };
    let shifted = row_x();
    w.invoke_dismiss_search_suggestions();
    assert!(row_x() < shifted, "the collections go back to the start");
    ctrl.set_search("lin");

    // 2. Pressing Tab promotes "Links" into an inline chip, clears draft text, filters to Links,
    //    and immediately offers progressive narrowed contextual suggestions (ONLY apps/domains with links!).
    press(w, Key::Tab);
    assert_eq!(token_labels(w), vec!["Links"]);
    assert_eq!(ctrl.search_tokens(), vec![SearchToken::Kind(TypeFilter::Link)]);
    assert_eq!(w.get_search_query().as_str(), "");
    assert!(w.get_total_card_count() > 0 && w.get_total_card_count() < total_history);
    assert!(w
        .get_visible_cards()
        .iter()
        .all(|c| c.kind == CardKind::Link));
    assert!(
        w.get_search_suggestions_open(),
        "progressive next-step suggestions stay open after promoting a chip"
    );
    assert!(
        !suggestion_labels(w).iter().any(|l| l == "Obsidian"),
        "Obsidian has no links and must never appear in narrowed link suggestions: {:?}",
        suggestion_labels(w)
    );

    // 3. Stack a second chip: type "anti" -> suggests "Antigravity" -> Tab stacks [Links] [Antigravity]!
    ctrl.set_search("anti");
    assert_eq!(
        suggestion_labels(w).first().map(String::as_str),
        Some("Antigravity")
    );
    press(w, Key::Tab);
    assert_eq!(token_labels(w), vec!["Links", "Antigravity"]);
    assert_eq!(w.get_total_card_count(), 1);
    assert_eq!(
        w.get_visible_cards().row_data(0).unwrap().id.as_str(),
        target_link.id.0.as_str()
    );

    // 4. Stack a third chip (Date: Today) using DownArrow + Enter!
    ctrl.set_search("tod");
    assert_eq!(suggestion_labels(w).first().map(String::as_str), Some("Today"));
    press(w, Key::DownArrow);
    assert!(w.get_search_suggestion_navigated());
    press(w, Key::Return);
    assert_eq!(token_labels(w), vec!["Links", "Antigravity", "Today"]);
    assert_eq!(
        ctrl.search_tokens(),
        vec![
            SearchToken::Kind(TypeFilter::Link),
            SearchToken::App("Antigravity".into()),
            SearchToken::Date(DateFilter::Today),
        ]
    );

    // 5. Free-text + typo tolerance inside stacked chips ("archtecture" matches "Architecture")!
    ctrl.set_search("archtecture");
    assert_eq!(w.get_total_card_count(), 1);
    assert_eq!(
        w.get_visible_cards().row_data(0).unwrap().id.as_str(),
        target_link.id.0.as_str()
    );

    // 6. Backspace on empty search pops the rightmost chip ([Today]).
    ctrl.set_search("");
    w.invoke_focus_search();
    press(w, Key::Backspace);
    assert_eq!(token_labels(w), vec!["Links", "Antigravity"]);

    // 7. Removing a specific chip by X removes only that chip.
    w.invoke_search_token_removed("type:link".into());
    assert_eq!(token_labels(w), vec!["Antigravity"]);

    // 8. Layered Escape: 1st Esc dismisses dropdown (keeps chip), 2nd Esc clears chips & search.
    assert!(w.get_search_suggestions_open());
    press(w, Key::Escape);
    assert!(!w.get_search_suggestions_open(), "1st Esc dismisses dropdown");
    assert_eq!(token_labels(w), vec!["Antigravity"], "1st Esc preserves chips");
    press(w, Key::Escape);
    assert!(token_labels(w).is_empty(), "2nd Esc clears chips");
    assert_eq!(w.get_total_card_count(), total_history);

    // 9. Context recovery (Show in All / Ctrl+G):
    //    Filter down to `target_link`, then invoke `show_in_context` -> clears filters, returns to
    //    full History, and focuses `target_link` at its real chronological index (> 0, since
    //    Obsidian note is newer!).
    ctrl.add_search_token(SearchToken::App("Antigravity".into()));
    assert_eq!(w.get_total_card_count(), 1);
    assert!(ctrl.show_in_context(None));
    assert!(ctrl.search_tokens().is_empty());
    assert_eq!(w.get_search_query().as_str(), "");
    assert_eq!(w.get_active_tab_id().as_str(), "history");
    assert_eq!(w.get_total_card_count(), total_history);
    let focused_idx = w.get_focused_card_index();
    assert!(
        focused_idx > 0,
        "target_link is chronologically behind newer clips, got index {focused_idx}"
    );
    let focused_card = w
        .get_visible_cards()
        .iter()
        .find(|c| c.model_index == focused_idx)
        .expect("focused card must be visible after show_in_context");
    assert_eq!(focused_card.id.as_str(), target_link.id.0.as_str());
    assert!(focused_card.focused);

    // 10. Quick Send isolation: searching "Boarding pass" in History never leaks Quick Send items,
    //     and History facets never suggest Quick Send-only devices.
    ctrl.set_search("Boarding pass");
    assert_eq!(w.get_total_card_count(), 0);
    ctrl.clear_search_all();
    ctrl.select_tab("quick-send");
    ctrl.set_search("pixel");
    assert!(
        suggestion_labels(w).iter().any(|l| l.contains("Pixel")),
        "Quick Send surfaces peer device suggestions: {:?}",
        suggestion_labels(w)
    );
    // 11. Smart dismissal: dropdown gets out of the way immediately on RightArrow in empty search,
    //     on losing window keyboard focus, and on interacting with cards.
    ctrl.select_tab("history");
    w.invoke_focus_search();
    ctrl.add_search_token(SearchToken::Kind(TypeFilter::Link));
    assert!(w.get_search_suggestions_open());
    press(w, Key::RightArrow);
    assert!(
        !w.get_search_suggestions_open(),
        "RightArrow on empty search dismisses suggestions and jumps to cards"
    );

    w.invoke_focus_search();
    ctrl.open_search_suggestions();
    assert!(w.get_search_suggestions_open());
    w.set_keyboard_active(true);
    slint::platform::update_timers_and_animations();
    w.set_keyboard_active(false);
    slint::platform::update_timers_and_animations();
    assert!(
        !w.get_search_suggestions_open(),
        "losing shelf keyboard-active dismisses suggestions"
    );

    let _ = ItemId("unused".into());
}

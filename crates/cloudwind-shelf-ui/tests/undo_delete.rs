//! Delete waits out an Undo window: the card hides at once, Undo (or Ctrl+Z) brings it back,
//! and the store only loses the item when the window ends or the shelf hides. Also checks the
//! card size setting re-lays out the shelf. Runs on Slint's headless software renderer.

use std::{rc::Rc, sync::Arc};

use cloudwind_shelf_core::{fake::FakeShelfApi, CardSize, ItemId, ShelfApi};
use cloudwind_shelf_ui::{
    slint::{
        self,
        platform::{software_renderer::MinimalSoftwareWindow, Platform, WindowAdapter},
        Model,
    },
    ShelfController, ShelfWindow, ToastKind,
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

fn first_card_id(ctrl: &ShelfController) -> String {
    ctrl.window()
        .get_visible_cards()
        .row_data(0)
        .expect("a card")
        .id
        .to_string()
}

#[test]
fn delete_undo_and_card_size() {
    slint::platform::set_platform(Box::new(Headless)).expect("headless platform");
    let api = Arc::new(FakeShelfApi::with_now(NOW));
    let ctrl = ShelfController::attach_deterministic(
        ShelfWindow::new().expect("window"),
        api.clone() as Arc<dyn ShelfApi>,
        NOW,
    );
    ctrl.select_tab("history");
    let w = ctrl.window();
    let total = w.get_total_card_count();
    let history = w.get_history_count();

    // Delete: hidden and discounted at once, still in the store, Undo offered.
    let id = first_card_id(&ctrl);
    w.invoke_card_delete(id.clone().into());
    assert!(ctrl.undo_pending());
    assert_eq!(w.get_total_card_count(), total - 1);
    assert_eq!(w.get_history_count(), history - 1, "tab count follows the hidden card");
    assert!(api.store().get(&ItemId(id.clone())).is_some());
    assert!(w.get_toast_shown());
    assert_eq!(w.get_toast_kind().as_str(), "deleted");
    assert_eq!(w.get_toast_action().as_str(), "Undo");

    // Undo: back in place, toast gone.
    w.invoke_toast_action_clicked();
    assert!(!ctrl.undo_pending());
    assert!(!w.get_toast_shown());
    assert_eq!(w.get_total_card_count(), total);
    assert_eq!(first_card_id(&ctrl), id);

    // Routine feedback keeps Ctrl+Z available. Only the newest notice follows Undo.
    w.invoke_card_delete(id.clone().into());
    ctrl.show_toast("First notice");
    ctrl.show_toast_kind(ToastKind::Success, "Saved");
    assert_eq!(w.get_toast_action().as_str(), "Undo");
    assert_eq!(w.get_toast_kind().as_str(), "deleted");
    w.invoke_toast_action_clicked();
    assert!(w.get_toast_shown());
    assert_eq!(w.get_toast_text().as_str(), "Saved");
    assert_eq!(w.get_toast_kind().as_str(), "success");
    assert!(w.get_toast_action().is_empty());

    // Delete again and let the window end: now it's gone from the store.
    w.invoke_card_delete(id.clone().into());
    ctrl.show_toast("Queued until expiry");
    ctrl.commit_pending_delete();
    assert_eq!(w.get_toast_text().as_str(), "Queued until expiry");
    assert!(w.get_toast_action().is_empty());
    assert!(!ctrl.undo_pending());
    assert!(api.store().get(&ItemId(id.clone())).is_none());
    assert_eq!(w.get_total_card_count(), total - 1);

    // Consecutive deletes stack in the Undo window without dropping earlier deletes;
    // pressing Undo repeatedly restores each one in LIFO order while keeping the toast up.
    let count_before = w.get_total_card_count();
    let a = first_card_id(&ctrl);
    w.invoke_card_delete(a.clone().into());
    assert_eq!(w.get_toast_text().as_str(), "Deleted");
    assert!(w.get_toast_shown());
    let b = first_card_id(&ctrl);
    w.invoke_card_delete(b.clone().into());
    assert_eq!(w.get_toast_text().as_str(), "2 deleted");
    assert!(w.get_toast_shown());
    let c = first_card_id(&ctrl);
    w.invoke_card_delete(c.clone().into());
    assert_eq!(w.get_toast_text().as_str(), "3 deleted");
    assert!(w.get_toast_shown());
    assert_eq!(w.get_toast_action().as_str(), "Undo");
    assert_eq!(w.get_total_card_count(), count_before - 3);
    assert!(api.store().get(&ItemId(a.clone())).is_some(), "a still undoable");
    assert!(api.store().get(&ItemId(b.clone())).is_some(), "b still undoable");
    assert!(api.store().get(&ItemId(c.clone())).is_some(), "c still undoable");

    // Undo 1: restores c, toast stays visible for the remaining 2.
    w.invoke_toast_action_clicked();
    assert!(ctrl.undo_pending());
    assert!(w.get_toast_shown());
    assert_eq!(w.get_toast_text().as_str(), "2 deleted");
    assert_eq!(w.get_toast_action().as_str(), "Undo");
    assert_eq!(w.get_total_card_count(), count_before - 2);

    // Undo 2: restores b, toast stays visible for the remaining 1.
    w.invoke_toast_action_clicked();
    assert!(ctrl.undo_pending());
    assert!(w.get_toast_shown());
    assert_eq!(w.get_toast_text().as_str(), "Deleted");
    assert_eq!(w.get_toast_action().as_str(), "Undo");
    assert_eq!(w.get_total_card_count(), count_before - 1);

    // Undo 3: restores a, stack is empty and toast hides.
    w.invoke_toast_action_clicked();
    assert!(!ctrl.undo_pending());
    assert!(!w.get_toast_shown());
    assert_eq!(w.get_total_card_count(), count_before);
    assert_eq!(first_card_id(&ctrl), a);

    // Hiding the shelf commits all stacked pending deletes at once.
    w.invoke_card_delete(a.clone().into());
    w.invoke_card_delete(b.clone().into());
    ctrl.show_toast("Discard on hide");
    ctrl.suspend();
    assert!(api.store().get(&ItemId(a)).is_none(), "hiding commits stacked delete a");
    assert!(api.store().get(&ItemId(b)).is_none(), "hiding commits stacked delete b");
    assert!(!ctrl.undo_pending());
    ctrl.resume();

    // Favoriting shows no toast: the star fills in place.
    let fav = first_card_id(&ctrl);
    w.invoke_card_favorite(fav.clone().into());
    assert!(!w.get_toast_shown());

    // Starred items cannot be deleted until unstarred.
    let count_with_fav = w.get_total_card_count();
    w.invoke_card_delete(fav.clone().into());
    assert!(!ctrl.undo_pending(), "starred item must not be soft-deleted");
    assert_eq!(w.get_total_card_count(), count_with_fav);
    assert!(api.store().get(&ItemId(fav.clone())).is_some());
    assert!(w.get_toast_shown());
    assert_eq!(w.get_toast_text().as_str(), "Unstar to delete");

    // Multi-select delete skips starred items and only deletes unstarred ones.
    let second = w
        .get_visible_cards()
        .row_data(1)
        .expect("a second card")
        .id
        .to_string();
    w.invoke_card_clicked(fav.clone().into(), 0, true, false);
    w.invoke_card_clicked(second.clone().into(), 1, true, false);
    w.invoke_delete_selected_clicked();
    assert!(ctrl.undo_pending());
    assert_eq!(w.get_total_card_count(), count_with_fav - 1);
    assert_eq!(first_card_id(&ctrl), fav, "starred item remains visible");
    assert_eq!(w.get_toast_text().as_str(), "Deleted · starred kept");
    w.invoke_toast_action_clicked();
    assert_eq!(w.get_total_card_count(), count_with_fav);

    // Unstarring allows deletion again.
    w.invoke_card_favorite(fav.clone().into());
    w.invoke_card_delete(fav.clone().into());
    assert!(ctrl.undo_pending());
    assert_eq!(w.get_total_card_count(), count_with_fav - 1);
    w.invoke_toast_action_clicked();
    assert_eq!(w.get_total_card_count(), count_with_fav);

    // Categorized item deleted from All is hidden from All but stays inside its category.
    let cat_id = api
        .store()
        .categories()
        .first()
        .expect("a seed category")
        .id
        .clone();
    let cat_tab = cat_id.0.clone();
    let cat_item = first_card_id(&ctrl);
    api.set_category(&ItemId(cat_item.clone()), Some(cat_id.clone()))
        .unwrap();
    ctrl.refresh();
    let hist_before = w.get_history_count();
    let cat_before = api.store().counts().category(&cat_id);

    w.invoke_card_delete(cat_item.clone().into());
    assert!(ctrl.undo_pending());
    assert_eq!(w.get_toast_text().as_str(), "Removed from All · kept in its collection");
    assert_eq!(w.get_history_count(), hist_before - 1);
    // Even during Undo window, switching to the category still shows the item.
    ctrl.select_tab(&cat_tab);
    assert_eq!(w.get_total_card_count(), cat_before as i32);
    // Undo restores it back to All.
    w.invoke_toast_action_clicked();
    ctrl.select_tab("history");
    assert_eq!(w.get_history_count(), hist_before);

    // Deleting from All and committing hides it from All while preserving it in its category.
    w.invoke_card_delete(cat_item.clone().into());
    ctrl.commit_pending_delete();
    assert_eq!(w.get_history_count(), hist_before - 1);
    let stored = api.store().get(&ItemId(cat_item.clone())).expect("kept in store");
    assert!(stored.hidden_from_history);
    assert_eq!(stored.category.as_ref(), Some(&cat_id));

    // Inside the category: starring blocks deletion; unstarring lets Delete remove it completely.
    ctrl.select_tab(&cat_tab);
    assert_eq!(w.get_total_card_count(), cat_before as i32);
    w.invoke_card_favorite(cat_item.clone().into());
    w.invoke_card_delete(cat_item.clone().into());
    assert!(!ctrl.undo_pending(), "starred item inside category must not delete");
    assert_eq!(w.get_toast_text().as_str(), "Unstar to delete");
    assert_eq!(w.get_total_card_count(), cat_before as i32);

    w.invoke_card_favorite(cat_item.clone().into());
    w.invoke_card_delete(cat_item.clone().into());
    assert!(ctrl.undo_pending());
    assert_eq!(w.get_toast_text().as_str(), "Deleted");
    ctrl.show_toast("Stale success");
    ctrl.show_toast_kind(ToastKind::Error, "Failed");
    assert_eq!(w.get_toast_kind().as_str(), "error");
    ctrl.commit_pending_delete();
    assert_eq!(w.get_toast_text().as_str(), "Failed");
    assert!(api.store().get(&ItemId(cat_item)).is_none(), "deleted from category");
    ctrl.select_tab("history");

    // Delete everywhere uses the same Undo window even when the item is visible in two places.
    use cloudwind_shelf_core::{Lane, NewItem, Origin};
    let shared_item = api
        .store()
        .insert(
            NewItem::from_text(Lane::Clipboard, "Two places", Origin::pc(None), NOW)
                .in_category(Some(cat_id.clone())),
        )
        .unwrap();
    ctrl.select_tab(cat_id.as_str());
    w.invoke_menu_delete_everywhere(shared_item.id.0.clone().into());
    assert!(ctrl.undo_pending());
    w.invoke_toast_action_clicked();
    assert!(api.store().get(&shared_item.id).is_some());
    w.invoke_menu_delete_everywhere(shared_item.id.0.clone().into());
    ctrl.commit_pending_delete();
    assert!(api.store().get(&shared_item.id).is_none());
    ctrl.select_tab("history");

    // A search in All also finds items that are only in a category. Delete works on them too.
    let filed = api
        .store()
        .insert(
            NewItem::from_text(Lane::Clipboard, "Only filed", Origin::pc(None), NOW)
                .in_category(Some(cat_id.clone())),
        )
        .unwrap();
    api.set_hidden_from_history(&filed.id, true).unwrap();
    w.invoke_card_delete(filed.id.0.clone().into());
    assert!(ctrl.undo_pending());
    assert_eq!(w.get_toast_text().as_str(), "Deleted");
    ctrl.commit_pending_delete();
    assert!(api.store().get(&filed.id).is_none());

    // Card size: the card row and the shelf grow and shrink across all three sizes.
    assert_eq!(ctrl.card_size(), CardSize::Default);
    let default = (w.get_card_width(), w.get_shelf_height());
    ctrl.set_card_size(CardSize::Large);
    assert_eq!(ctrl.card_size(), CardSize::Large);
    let large = (w.get_card_width(), w.get_shelf_height());
    assert!(large.0 > default.0 && large.1 > default.1);
    ctrl.set_card_size(CardSize::Small);
    assert_eq!(ctrl.card_size(), CardSize::Small);
    let small = (w.get_card_width(), w.get_shelf_height());
    assert!(small.0 < default.0 && small.1 < default.1);
    ctrl.set_card_size(CardSize::Default);
    assert_eq!((w.get_card_width(), w.get_shelf_height()), default);
}

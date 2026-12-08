//! End-to-end headless UI tests for secret cards, rename/search, preview reveal flow,
//! 60-second reveal window, copy-without-revealing, Keep toggle, and OS-auth focus hooks.

use std::{
    cell::Cell,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use cloudwind_shelf_core::{
    fake::{FakeCall, FakeShelfApi, FakeStore},
    ItemStore, Lane, NewItem, Origin, RetentionPolicy, SecretKind, ShelfApi,
};
use cloudwind_shelf_ui::{
    slint::{
        self,
        platform::{software_renderer::MinimalSoftwareWindow, Platform, WindowAdapter},
        ComponentHandle, LogicalSize, Model,
    },
    ShelfController, ShelfWindow,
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

fn secret_item(value: &str, kind: SecretKind, created_at: u64, expires_at: Option<u64>) -> NewItem {
    let mut item = NewItem::from_text(Lane::Clipboard, value, Origin::pc(None), created_at);
    item.secret_kind = Some(kind);
    item.secret_concealed = true;
    item.expires_at = expires_at;
    item
}

#[test]
fn secret_card_title_rename_search_reveal_window_keep_and_auth_hooks() {
    slint::platform::set_platform(Box::new(Headless)).expect("headless platform");

    let store = Arc::new(FakeStore::new());
    let fake_api_val = "sk-test-XXXX-0000-FAKE-API-KEY-1234";
    let fake_pw_val = "FakeTestPw!9988#NotReal";
    let fake_tok_val = "ghp_test_XXXX0000FAKETOKEN1234567890";

    // Newest first: index 0 = API key, 1 = Password, 2 = Auth token, 3 = normal text.
    let normal = store
        .insert(NewItem::from_text(
            Lane::Clipboard,
            "Plain meeting notes for Q4",
            Origin::pc(None),
            NOW - 120,
        ))
        .unwrap();
    let tok = store
        .insert(secret_item(
            fake_tok_val,
            SecretKind::AuthToken,
            NOW - 90,
            Some(NOW + 3510),
        ))
        .unwrap();
    let pw = store
        .insert(secret_item(
            fake_pw_val,
            SecretKind::Password,
            NOW - 60,
            Some(NOW + 3540),
        ))
        .unwrap();
    let api_key = store
        .insert(secret_item(
            fake_api_val,
            SecretKind::ApiKey,
            NOW - 10,
            Some(NOW + 3590),
        ))
        .unwrap();

    let api = Arc::new(FakeShelfApi::with_store(store.clone(), vec![]));
    let ui = ShelfWindow::new().unwrap();
    ui.window().set_size(LogicalSize::new(
        ui.get_shelf_canvas_width(),
        ui.get_shelf_canvas_height(),
    ));

    let auth_starts = Rc::new(Cell::new(0u32));
    let auth_finishes = Rc::new(Cell::new(0u32));
    let last_keep_open = Rc::new(Cell::new(false));
    {
        let starts = Rc::clone(&auth_starts);
        ui.on_secret_auth_started(move || starts.set(starts.get() + 1));
    }
    {
        let finishes = Rc::clone(&auth_finishes);
        let keep_open = Rc::clone(&last_keep_open);
        ui.on_secret_auth_finished(move |ko| {
            finishes.set(finishes.get() + 1);
            keep_open.set(ko);
        });
    }

    let ctrl = ShelfController::attach_deterministic(ui, api.clone() as Arc<dyn ShelfApi>, NOW);
    // Back-to-back eye clicks in one test would otherwise count as a double-click.
    ctrl.set_preview_double_click_interval(Duration::ZERO);
    ctrl.set_reduced_motion(true);
    ctrl.set_preview_double_click_interval(Duration::ZERO);
    ctrl.select_tab("history");

    // 1. Card titles are detected types; secret value and masked bullets never appear on cards.
    let cards = ctrl.window().get_visible_cards();
    assert_eq!(cards.row_count(), 4);
    let c0 = cards.row_data(0).unwrap();
    assert!(c0.secret_concealed);
    assert_eq!(c0.title.as_str(), "API key");
    assert_eq!(c0.secret_label.as_str(), "API key");
    assert_eq!(c0.body_text.as_str(), "");
    assert!(!c0.title.contains("sk-test") && !c0.title.contains('•'));
    assert!(!c0.secret_kept);
    assert!(c0.ttl_text.contains("Expires in"));

    let c1 = cards.row_data(1).unwrap();
    assert_eq!(c1.title.as_str(), "Password");
    assert_eq!(c1.secret_label.as_str(), "Password");
    assert_eq!(c1.body_text.as_str(), "");

    let c2 = cards.row_data(2).unwrap();
    assert_eq!(c2.title.as_str(), "Auth token");
    assert_eq!(c2.secret_label.as_str(), "Auth token");

    // 2. Rename works for concealed secrets: the preview editor opens title-only (no editable
    //    body, value never loaded) and titles (both custom and default type titles) are
    //    searchable, never the secret value.
    ctrl.window().invoke_open_edit_clip(api_key.id.0.as_str().into());
    let p = ctrl.window().get_preview();
    assert!(p.editing && !p.edit_is_new);
    assert!(!p.edit_body_editable);
    assert_eq!(p.kind.as_str(), "secret");
    assert_eq!(p.type_label.as_str(), "API key");
    assert_eq!(p.body_text.as_str(), "");
    assert_eq!(ctrl.window().get_preview_edit_body().as_str(), "");
    assert!(!p.edit_body_notice.contains("sk-test"));
    ctrl.window().set_preview_edit_title("Google API key".into());
    ctrl.window().invoke_try_preview_edit_save();
    assert!(!ctrl.window().get_preview().editing);
    let renamed_card = ctrl.window().get_visible_cards().row_data(0).unwrap();
    assert_eq!(renamed_card.custom_title.as_str(), "Google API key");
    assert_eq!(renamed_card.secret_label.as_str(), "API key");

    ctrl.window().invoke_search_changed("google".into());
    assert_eq!(ctrl.window().get_visible_cards().row_count(), 1);
    assert_eq!(ctrl.window().get_visible_cards().row_data(0).unwrap().id.as_str(), api_key.id.0);

    ctrl.window().invoke_search_changed("api key".into());
    assert_eq!(ctrl.window().get_visible_cards().row_count(), 1);
    assert_eq!(ctrl.window().get_visible_cards().row_data(0).unwrap().id.as_str(), api_key.id.0);

    ctrl.window().invoke_search_changed("password".into());
    assert_eq!(ctrl.window().get_visible_cards().row_count(), 1);
    assert_eq!(ctrl.window().get_visible_cards().row_data(0).unwrap().id.as_str(), pw.id.0);

    // Secret plaintext must NEVER match search.
    ctrl.window().invoke_search_changed("sk-test-XXXX".into());
    assert_eq!(ctrl.window().get_visible_cards().row_count(), 0);
    ctrl.window().invoke_search_changed("FakeTestPw".into());
    assert_eq!(ctrl.window().get_visible_cards().row_count(), 0);
    ctrl.window().invoke_search_changed("".into());
    assert_eq!(ctrl.window().get_visible_cards().row_count(), 4);

    // 3. The eye icon on a secret card opens the preview in HIDDEN state (no auth yet!).
    ctrl.preview_card(0);
    assert!(ctrl.preview_open());
    let pv = ctrl.window().get_preview();
    assert_eq!(pv.kind.as_str(), "secret");
    assert_eq!(pv.type_label.as_str(), "API key");
    assert_eq!(pv.title.as_str(), "Google API key");
    assert!(!pv.secret_revealed);
    assert_eq!(pv.body_text.as_str(), "");
    assert_eq!(auth_starts.get(), 0);
    assert!(!api
        .calls()
        .iter()
        .any(|c| matches!(c, FakeCall::RevealSecret(_))));

    // Preview-title click (`focus_title = true`) also stays title-only with no auth/plaintext.
    ctrl.window().invoke_preview_edit(true);
    let p_title = ctrl.window().get_preview();
    assert!(p_title.editing && !p_title.edit_body_editable);
    assert_eq!(ctrl.window().get_preview_edit_body().as_str(), "");
    assert_eq!(auth_starts.get(), 0);
    ctrl.window().invoke_preview_edit_cancel();

    // 4. Reveal flow + 60-second window (persist across close/reopen and switching items).
    let t0 = Instant::now();
    ctrl.reveal_secret_for_test(&api_key.id, fake_api_val.to_owned(), t0);
    let pv = ctrl.window().get_preview();
    assert!(pv.secret_revealed);
    assert_eq!(pv.body_text.as_str(), fake_api_val);
    assert!(pv.secret_countdown.starts_with("Hides in "));
    assert!(ctrl.is_secret_revealed_at(&api_key.id, t0));

    // Close preview and reopen within 60s -> stays revealed without re-auth!
    ctrl.close_preview();
    assert!(!ctrl.preview_open());
    assert!(ctrl.is_secret_revealed_at(&api_key.id, t0 + Duration::from_secs(10)));
    ctrl.preview_card(0);
    let pv = ctrl.window().get_preview();
    assert!(pv.secret_revealed);
    assert_eq!(pv.body_text.as_str(), fake_api_val);
    assert_eq!(auth_starts.get(), 0, "reopening within 60s must not re-auth");

    // Click a normal text card (the open preview follows), then back to the secret within 60s -> still revealed!
    ctrl.click_card(3);
    assert_eq!(ctrl.window().get_preview().id.as_str(), normal.id.0);
    assert_eq!(ctrl.window().get_preview().kind.as_str(), "text");
    ctrl.click_card(0);
    let pv = ctrl.window().get_preview();
    assert_eq!(pv.id.as_str(), api_key.id.0);
    assert!(pv.secret_revealed);
    assert_eq!(pv.body_text.as_str(), fake_api_val);

    // Countdown updates cleanly mid-window (at +15s -> "Hides in 45s").
    ctrl.advance_secret_reveal_at(t0 + Duration::from_secs(15));
    let pv = ctrl.window().get_preview();
    assert!(pv.secret_revealed);
    assert_eq!(pv.secret_countdown.as_str(), "Hides in 45s");

    // After 60s -> auto-hides and wipes plaintext from preview and cache.
    ctrl.advance_secret_reveal_at(t0 + Duration::from_secs(60));
    let pv = ctrl.window().get_preview();
    assert!(!pv.secret_revealed);
    assert_eq!(pv.body_text.as_str(), "");
    assert!(!ctrl.is_secret_revealed_at(&api_key.id, t0 + Duration::from_secs(60)));

    // Manual Hide button also ends reveal window immediately.
    let t1 = Instant::now();
    ctrl.reveal_secret_for_test(&api_key.id, fake_api_val.to_owned(), t1);
    assert!(ctrl.window().get_preview().secret_revealed);
    ctrl.window().invoke_preview_hide_secret();
    assert!(!ctrl.window().get_preview().secret_revealed);
    assert_eq!(ctrl.window().get_preview().body_text.as_str(), "");
    assert!(!ctrl.is_secret_revealed_at(&api_key.id, t1));

    // Auth-in-flight hooks fire cleanly when simulating auth completion (both error and success).
    ctrl.window().set_secret_auth_in_flight(true);
    ctrl.window().invoke_card_secret_reveal_finished(
        api_key.id.0.as_str().into(),
        "".into(),
        "Authentication cancelled".into(),
    );
    assert!(!ctrl.window().get_secret_auth_in_flight());
    assert_eq!(auth_finishes.get(), 1);
    assert!(last_keep_open.get());
    assert!(!ctrl.window().get_preview().secret_revealed);

    // 4b. Preview Edit button (`focus_title = false`) on a concealed text secret requires OS auth,
    //     opens with the decrypted fake value, re-seals on Save, and clears the editor copy on
    //     Save and Cancel.
    let rotated_api_val = "sk-test-XXXX-0000-FAKE-ROTATED-5678";
    let starts_before_edit = auth_starts.get();
    ctrl.window().invoke_preview_edit(false);
    assert!(ctrl.window().get_secret_auth_in_flight());
    assert_eq!(auth_starts.get(), starts_before_edit + 1);
    assert!(!ctrl.window().get_preview().editing);
    ctrl.window().invoke_card_secret_reveal_finished(
        api_key.id.0.as_str().into(),
        fake_api_val.into(),
        "".into(),
    );
    assert!(!ctrl.window().get_secret_auth_in_flight());
    let pe = ctrl.window().get_preview();
    assert!(pe.editing && !pe.edit_is_new && pe.edit_body_editable);
    assert_eq!(ctrl.window().get_preview_edit_body().as_str(), fake_api_val);
    ctrl.window().set_preview_edit_body(rotated_api_val.into());
    ctrl.window().invoke_try_preview_edit_save();
    assert!(!ctrl.window().get_preview().editing);
    assert_eq!(
        ctrl.window().get_preview_edit_body().as_str(),
        "",
        "Save must clear the editor copy of the secret"
    );
    assert_eq!(
        store.unseal_secret(&api_key.id).unwrap().as_deref(),
        Some(rotated_api_val),
        "Save must re-seal the edited secret value"
    );
    // Cancel also clears the editor's copy.
    ctrl.edit_secret_for_test(&api_key.id, rotated_api_val.to_owned());
    assert_eq!(ctrl.window().get_preview_edit_body().as_str(), rotated_api_val);
    ctrl.window().invoke_preview_edit_cancel();
    assert_eq!(
        ctrl.window().get_preview_edit_body().as_str(),
        "",
        "Cancel must clear the editor copy of the secret"
    );

    // 5. Copy without revealing invokes copy path and never populates the reveal cache.
    ctrl.close_preview();
    ctrl.window()
        .invoke_card_secret_copy_finished(pw.id.0.as_str().into(), "".into());
    assert!(!ctrl.preview_open());
    assert!(!ctrl.is_secret_revealed_at(&pw.id, Instant::now()));

    // 6. Keep (don't expire) toggles on and off, updates indicator + preview, and survives sweep.
    ctrl.window()
        .invoke_card_secret_keep(api_key.id.0.as_str().into(), true);
    let kept_card = ctrl.window().get_visible_cards().row_data(0).unwrap();
    assert!(kept_card.secret_kept);
    assert_eq!(kept_card.ttl_text.as_str(), "");
    // Sweep far past the original expiry: kept secret stays, unkept secrets expire.
    assert_eq!(store.sweep(NOW + 7200, &RetentionPolicy::default()), 2);
    assert!(store.get(&api_key.id).is_some(), "kept secret must survive expiry");
    assert!(store.get(&pw.id).is_none());
    assert!(store.get(&tok.id).is_none());

    // Toggle Keep back off restores auto-expiry.
    ctrl.window()
        .invoke_card_secret_keep(api_key.id.0.as_str().into(), false);
    let unkept_card = ctrl.window().get_visible_cards().row_data(0).unwrap();
    assert!(!unkept_card.secret_kept);
    assert!(store.get(&api_key.id).unwrap().expires_at.is_some());

    // 7. Closing the shelf ends an active reveal window early.
    let t2 = Instant::now();
    ctrl.preview_card(0);
    ctrl.reveal_secret_for_test(&api_key.id, fake_api_val.to_owned(), t2);
    assert!(ctrl.is_secret_revealed_at(&api_key.id, t2));
    ctrl.begin_hide();
    assert!(
        !ctrl.is_secret_revealed_at(&api_key.id, t2),
        "closing the shelf must end the reveal window early"
    );
    assert_eq!(ctrl.window().get_preview().body_text.as_str(), "");
}

//! End-to-end headless UI tests for secret cards, rename/search, preview reveal flow,
//! 60-second reveal window, copy-without-revealing, Keep toggle, and OS-auth focus hooks.

use std::{
    cell::Cell,
    rc::Rc,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc, Arc, Mutex, OnceLock,
    },
    time::{Duration, Instant},
};

use cloudwind_platform::DragPayload;
use cloudwind_shelf_core::{
    fake::{FakeCall, FakeShelfApi, FakeStore},
    Category, CategoryId, Device, DeviceId, DeviceType, EventWake, ItemId, ItemStore, Lane,
    NewItem, Origin, Payload, Result as ShelfResult, RetentionPolicy, SecretKind, SecretSessions,
    SendHandle, SendProgress, ShelfApi, ShelfError, ShelfSettings, SECRET_SESSION_WINDOW,
};
use cloudwind_shelf_ui::{
    slint::{
        self,
        platform::{
            software_renderer::MinimalSoftwareWindow, EventLoopProxy, Platform, WindowAdapter,
        },
        ComponentHandle, LogicalSize, Model,
    },
    tab_drop::CARD_SEND_TARGET,
    ShelfController, ShelfWindow,
};

const NOW: u64 = 1_800_000_000;

type UiCallback = Box<dyn FnOnce() + Send>;

static EVENT_RX: OnceLock<Mutex<mpsc::Receiver<UiCallback>>> = OnceLock::new();

#[derive(Clone)]
struct EventQueue(mpsc::Sender<UiCallback>);

impl EventLoopProxy for EventQueue {
    fn quit_event_loop(&self) -> std::result::Result<(), slint::EventLoopError> {
        Ok(())
    }

    fn invoke_from_event_loop(
        &self,
        callback: UiCallback,
    ) -> std::result::Result<(), slint::EventLoopError> {
        self.0
            .send(callback)
            .map_err(|_| slint::EventLoopError::EventLoopTerminated)
    }
}

struct Headless(EventQueue);

impl Platform for Headless {
    fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
        Some(Box::new(self.0.clone()))
    }

    fn create_window_adapter(&self) -> std::result::Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(
            slint::platform::software_renderer::RepaintBufferType::NewBuffer,
        ))
    }
}

#[test]
fn secret_ux() {
    // Slint binds its platform to this thread. Run all scenarios on that thread.
    let (tx, rx) = mpsc::channel();
    assert!(EVENT_RX.set(Mutex::new(rx)).is_ok());
    slint::platform::set_platform(Box::new(Headless(EventQueue(tx)))).expect("headless platform");
    secret_card_title_rename_search_reveal_window_keep_and_auth_hooks();
    reveal_close_preview_double_click_prompts_once_and_preserves_scoping();
    drain_pending_events();
    unlocked_secret_drag_to_category_and_quick_send_keeps_locked_protected();
}

fn drain_pending_events() {
    if let Some(rx) = EVENT_RX.get() {
        loop {
            let next = rx.lock().unwrap_or_else(|e| e.into_inner()).try_recv().ok();
            match next {
                Some(cb) => cb(),
                None => break,
            }
        }
    }
}

fn pump_until_auth_done(w: &ShelfWindow) {
    assert!(
        w.get_secret_auth_in_flight(),
        "expected async secret worker to be in flight"
    );
    let rx = EVENT_RX.get().expect("headless platform initialized");
    let deadline = Instant::now() + Duration::from_secs(5);
    while w.get_secret_auth_in_flight() {
        let rem = deadline.saturating_duration_since(Instant::now());
        assert!(!rem.is_zero(), "timed out waiting for secret auth worker");
        let cb = rx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .recv_timeout(rem)
            .expect("background secret worker callback");
        cb();
    }
}

/// `ShelfApi` wrapper backed by `FakeShelfApi` + real `SecretSessions`, a fake authenticator
/// counter, and a controllable clock so tests can exercise the unified reveal -> close preview ->
/// double-click copy flow without real Windows Hello or clipboard writes.
struct SessionFakeApi {
    inner: Arc<FakeShelfApi>,
    sessions: SecretSessions,
    prompts: AtomicUsize,
    clock_offset: Mutex<Duration>,
}

impl SessionFakeApi {
    fn new(inner: Arc<FakeShelfApi>) -> Self {
        Self {
            inner,
            sessions: SecretSessions::default(),
            prompts: AtomicUsize::new(0),
            clock_offset: Mutex::new(Duration::ZERO),
        }
    }

    fn now(&self) -> Instant {
        Instant::now() + *self.clock_offset.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn advance(&self, delta: Duration) {
        let mut offset = self.clock_offset.lock().unwrap_or_else(|e| e.into_inner());
        *offset += delta;
    }

    fn prompt_count(&self) -> usize {
        self.prompts.load(Ordering::SeqCst)
    }

    fn authorize(&self, ids: &[ItemId]) -> ShelfResult<()> {
        self.sessions.authorize(
            ids,
            true,
            || self.now(),
            || {
                self.prompts.fetch_add(1, Ordering::SeqCst);
                Ok(true)
            },
        )
    }
}

impl ShelfApi for SessionFakeApi {
    fn store(&self) -> Arc<dyn ItemStore> {
        self.inner.store()
    }

    fn devices(&self) -> Vec<Device> {
        self.inner.devices()
    }

    fn subscribe_devices_with_wake(&self, wake: EventWake) -> mpsc::Receiver<()> {
        self.inner.subscribe_devices_with_wake(wake)
    }

    fn send_to_device(&self, dev: &DeviceId, items: &[ItemId]) -> ShelfResult<SendHandle> {
        self.inner.send_to_device(dev, items)
    }

    fn send_unlocked_to_device(&self, dev: &DeviceId, items: &[ItemId]) -> ShelfResult<SendHandle> {
        self.inner.send_unlocked_to_device(dev, items)
    }

    fn send_progress(&self, h: &SendHandle) -> SendProgress {
        self.inner.send_progress(h)
    }

    fn cancel_send(&self, h: &SendHandle) -> ShelfResult<()> {
        self.inner.cancel_send(h)
    }

    fn promote(&self, id: &ItemId) -> ShelfResult<()> {
        self.inner.promote(id)
    }

    fn delete(&self, id: &ItemId) -> ShelfResult<()> {
        if let Some(item) = self.inner.store().get(id) {
            if !self
                .protection_state(&item)
                .allows(cloudwind_shelf_core::ItemAction::Delete)
            {
                return Err(ShelfError::InvalidInput(
                    "Unlock this secret before deleting it".into(),
                ));
            }
        }
        self.sessions.forget(id);
        self.inner.store().delete(id)
    }

    fn settings(&self) -> ShelfSettings {
        self.inner.settings()
    }

    fn open(&self, id: &ItemId) -> cloudwind_shelf_core::Result<()> {
        self.inner.open(id)
    }

    fn reveal(&self, id: &ItemId) {
        self.inner.reveal(id)
    }

    fn copy_to_clipboard(&self, id: &ItemId) -> ShelfResult<()> {
        self.copy_items_to_clipboard(std::slice::from_ref(id))
    }

    fn copy_as_plain_text(&self, id: &ItemId) -> ShelfResult<()> {
        self.copy_items_to_clipboard(std::slice::from_ref(id))
    }

    fn copy_items_to_clipboard(&self, ids: &[ItemId]) -> ShelfResult<()> {
        let store = self.inner.store();
        let concealed: Vec<ItemId> = ids
            .iter()
            .filter(|id| store.get(id).is_some_and(|it| it.secret_concealed))
            .cloned()
            .collect();
        self.authorize(&concealed)?;
        self.inner.copy_items_to_clipboard(ids)
    }

    fn reveal_secret(&self, id: &ItemId) -> ShelfResult<String> {
        if self.inner.store().get(id).is_some_and(|it| it.secret_concealed) {
            self.authorize(std::slice::from_ref(id))?;
        }
        self.inner.reveal_secret(id)
    }

    fn secret_unlocked(&self, id: &ItemId) -> bool {
        self.sessions.is_unlocked(id, self.now())
    }

    fn secret_unlock_remaining(&self, id: &ItemId) -> Option<Duration> {
        self.sessions.remaining(id, self.now())
    }

    fn has_unlocked_secrets(&self) -> bool {
        self.sessions.has_active(self.now())
    }

    fn unlock_secrets(&self, ids: &[ItemId]) -> ShelfResult<()> {
        self.authorize(ids)
    }

    fn lock_secret(&self, id: &ItemId) {
        self.sessions.lock(id);
    }

    fn end_secret_sessions(&self) {
        self.sessions.end_all();
    }
}

fn secret_item(value: &str, kind: SecretKind, created_at: u64, expires_at: Option<u64>) -> NewItem {
    let mut item = NewItem::from_text(Lane::Clipboard, value, Origin::pc(None), created_at);
    item.secret_kind = Some(kind);
    item.secret_concealed = true;
    item.expires_at = expires_at;
    item
}

fn secret_card_title_rename_search_reveal_window_keep_and_auth_hooks() {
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
    assert_eq!(c0.ttl_text.as_str(), "", "secrets never display auto-expiry countdowns");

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
    assert!(pv.secret_countdown.starts_with("Hiding in "));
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
    assert_eq!(pv.secret_countdown.as_str(), "Hiding in 45s");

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
        cloudwind_shelf_core::CANCELLED.into(),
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

    // 6. Concealed secrets never auto-expire: with a short history, in which text goes by age too,
    //    only the 1 ordinary clipboard item is evicted.
    let week = RetentionPolicy {
        clipboard_max_age_secs: 7 * 86_400,
        ..Default::default()
    };
    assert_eq!(store.sweep(NOW + 30 * 86_400, &week), 1);
    assert!(store.get(&api_key.id).is_some(), "secret must never auto-expire");
    assert!(store.get(&pw.id).is_some(), "secret must never auto-expire");
    assert!(store.get(&tok.id).is_some(), "secret must never auto-expire");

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
    drain_pending_events();
}

fn reveal_close_preview_double_click_prompts_once_and_preserves_scoping() {
    let store = Arc::new(FakeStore::new());
    let fake_c_val = "ghp_test_XXXX0000FAKETOKEN3333";
    let fake_b_val = "FakeTestPw!2222#NotReal";
    let fake_a_val = "sk-test-XXXX-0000-FAKE-API-KEY-1111";

    // Newest first: index 0 = secret A, 1 = secret B, 2 = secret C.
    let secret_c = store
        .insert(secret_item(
            fake_c_val,
            SecretKind::AuthToken,
            NOW - 90,
            Some(NOW + 3510),
        ))
        .unwrap();
    let secret_b = store
        .insert(secret_item(
            fake_b_val,
            SecretKind::Password,
            NOW - 60,
            Some(NOW + 3540),
        ))
        .unwrap();
    let secret_a = store
        .insert(secret_item(
            fake_a_val,
            SecretKind::ApiKey,
            NOW - 10,
            Some(NOW + 3590),
        ))
        .unwrap();

    let inner = Arc::new(FakeShelfApi::with_store(store.clone(), vec![]));
    let api = Arc::new(SessionFakeApi::new(inner.clone()));
    let ui = ShelfWindow::new().unwrap();
    ui.window().set_size(LogicalSize::new(
        ui.get_shelf_canvas_width(),
        ui.get_shelf_canvas_height(),
    ));

    let last_keep_open = Rc::new(Cell::new(false));
    let auth_finishes = Rc::new(Cell::new(0u32));
    {
        let keep_open = Rc::clone(&last_keep_open);
        let finishes = Rc::clone(&auth_finishes);
        ui.on_secret_auth_finished(move |ko| {
            keep_open.set(ko);
            finishes.set(finishes.get() + 1);
        });
    }

    let ctrl = ShelfController::attach_deterministic(ui, api.clone() as Arc<dyn ShelfApi>, NOW);
    ctrl.set_reduced_motion(true);
    ctrl.set_preview_double_click_interval(Duration::ZERO);
    ctrl.set_card_double_click_interval(Duration::from_secs(5));
    ctrl.select_tab("history");
    let w = ctrl.window();

    // 1. Open preview on secret A (no prompt yet), then click Reveal -> exactly 1 prompt.
    ctrl.preview_card(0);
    assert!(ctrl.preview_open());
    assert!(!w.get_preview().secret_revealed);
    assert_eq!(api.prompt_count(), 0);

    w.invoke_preview_reveal_secret();
    pump_until_auth_done(w);
    assert_eq!(api.prompt_count(), 1, "reveal in preview must prompt once");
    assert!(api.secret_unlocked(&secret_a.id));
    assert!(!api.secret_unlocked(&secret_b.id));
    assert!(w.get_preview().secret_revealed);
    assert_eq!(w.get_preview().body_text.as_str(), fake_a_val);
    assert!(last_keep_open.get(), "reveal keeps shelf open");

    // 2. Close ONLY the preview (not the shelf), then double-click card A -> still 1 prompt total!
    w.invoke_preview_close();
    assert!(!ctrl.preview_open());
    assert!(
        api.secret_unlocked(&secret_a.id),
        "closing only the preview must preserve the 60-second unlock"
    );

    w.invoke_card_clicked(secret_a.id.0.as_str().into(), 0, false, false);
    w.invoke_card_clicked(secret_a.id.0.as_str().into(), 0, false, false);
    pump_until_auth_done(w);
    assert_eq!(
        api.prompt_count(),
        1,
        "reveal -> close preview -> double-click same card must prompt exactly once"
    );
    assert_eq!(
        inner.calls().last(),
        Some(&FakeCall::CopyToClipboard(secret_a.id.clone()))
    );
    assert!(!last_keep_open.get(), "normal double-click passes keep_open = false");

    // 3. Alt+Enter (keep-open) on unlocked secret A passes keep_open = true and prompts 0 more times.
    w.invoke_key_enter_keep_open();
    pump_until_auth_done(w);
    assert_eq!(api.prompt_count(), 1);
    assert!(
        last_keep_open.get(),
        "Alt+Enter on a secret must report keep_open = true to the native host"
    );
    assert!(api.secret_unlocked(&secret_a.id));

    // 4. Per-item scoping: double-clicking a different locked secret B prompts once (total = 2).
    w.invoke_card_clicked(secret_b.id.0.as_str().into(), 1, false, false);
    w.invoke_card_clicked(secret_b.id.0.as_str().into(), 1, false, false);
    pump_until_auth_done(w);
    assert_eq!(api.prompt_count(), 2, "auth must be scoped per secret item");
    assert!(api.secret_unlocked(&secret_b.id));
    assert!(!api.secret_unlocked(&secret_c.id));

    // 5. Multi-select: copying already-unlocked [A, B] prompts 0 more times; adding locked C
    //    prompts once (total = 3) and unlocks C.
    w.invoke_clear_selection_clicked();
    w.invoke_card_clicked(secret_a.id.0.as_str().into(), 0, true, false);
    w.invoke_card_clicked(secret_b.id.0.as_str().into(), 1, true, false);
    w.invoke_key_enter();
    pump_until_auth_done(w);
    assert_eq!(api.prompt_count(), 2);
    assert_eq!(
        inner.calls().last(),
        Some(&FakeCall::CopyItemsToClipboard(vec![
            secret_a.id.clone(),
            secret_b.id.clone(),
        ]))
    );

    w.invoke_card_clicked(secret_c.id.0.as_str().into(), 2, true, false);
    w.invoke_key_enter();
    pump_until_auth_done(w);
    assert_eq!(api.prompt_count(), 3);
    assert!(api.secret_unlocked(&secret_c.id));

    // 6. Configured 60s timeout: advancing past SECRET_SESSION_WINDOW expires unlock and re-prompts.
    api.advance(SECRET_SESSION_WINDOW + Duration::from_secs(1));
    assert!(!api.secret_unlocked(&secret_a.id));
    w.invoke_card_clicked(secret_a.id.0.as_str().into(), 0, false, false);
    w.invoke_card_clicked(secret_a.id.0.as_str().into(), 0, false, false);
    pump_until_auth_done(w);
    assert_eq!(api.prompt_count(), 4, "expired grant must prompt again");

    // 7. Shelf hide (`suspend()`) wipes frontend preview plaintext while keeping the backend's
    //    60 s unlock timer active across hide/show — reopening preview shows the exact remaining
    //    backend time (no re-prompt, no fresh 60 s reset!).
    api.advance(Duration::from_secs(20));
    ctrl.suspend();
    assert!(
        api.secret_unlocked(&secret_a.id),
        "backend 60 s unlock timer must survive shelf hide/show"
    );
    ctrl.resume();
    // Opening preview on already-unlocked secret A immediately displays plaintext + remaining
    // backend countdown (~40s) with ZERO extra OS prompts.
    w.invoke_card_preview_clicked(secret_a.id.0.as_str().into(), 0);
    assert!(w.get_preview().secret_revealed);
    assert_eq!(w.get_preview().body_text.as_str(), fake_a_val);
    assert!(
        w.get_preview().secret_remaining_frac < 0.75,
        "preview must display backend remaining time, not a fresh 60 s timer (got {})",
        w.get_preview().secret_remaining_frac
    );
    assert_eq!(api.prompt_count(), 4);

    // 8. Deleting a locked secret (B) is blocked; deleting an unlocked secret (A) is allowed;
    //    explicitly clicking Hide/Lock locks the backend state immediately.
    w.invoke_card_delete(secret_b.id.0.as_str().into());
    assert!(
        !ctrl.undo_pending(),
        "locked secret must not be deletable without unlocking"
    );
    assert!(store.get(&secret_b.id).is_some());

    // Explicitly lock A from preview -> backend state returns to Locked immediately.
    w.invoke_preview_hide_secret();
    assert!(
        !api.secret_unlocked(&secret_a.id),
        "Hide/Lock must immediately lock the backend state"
    );
    assert!(!w.get_preview().secret_revealed);
    // Now deleting A is blocked too until unlocked again.
    w.invoke_card_delete(secret_a.id.0.as_str().into());
    assert!(!ctrl.undo_pending());
    // Explicit Unlock via card menu unlocks A -> now Delete is enabled!
    w.invoke_card_unlock(secret_a.id.0.as_str().into());
    pump_until_auth_done(w);
    assert_eq!(api.prompt_count(), 5);
    assert!(api.secret_unlocked(&secret_a.id));
    w.invoke_card_delete(secret_a.id.0.as_str().into());
    assert!(ctrl.undo_pending(), "unlocked secret must be deletable");
    assert!(auth_finishes.get() >= 7);
}

fn unlocked_secret_drag_to_category_and_quick_send_keeps_locked_protected() {
    let store = Arc::new(FakeStore::new());
    store
        .upsert_category(Category {
            id: CategoryId("work".into()),
            name: "Work".into(),
            position: 0,
            color: None,
        })
        .unwrap();
    store
        .upsert_category(Category {
            id: CategoryId("personal".into()),
            name: "Personal".into(),
            position: 1,
            color: None,
        })
        .unwrap();
    let secret_plaintext = "sk-test-XXXX-drag-secret-9999";
    let secret = store
        .insert(secret_item(
            secret_plaintext,
            SecretKind::ApiKey,
            NOW - 10,
            Some(NOW + 3590),
        ))
        .unwrap();
    let mut protected_file_new = NewItem::from_file(
        Lane::Clipboard,
        std::path::PathBuf::from("vault.key"),
        64,
        "application/octet-stream",
        None,
        Origin::pc(None),
        NOW - 12,
    );
    protected_file_new.secret_concealed = true;
    protected_file_new.secret_kind = Some(SecretKind::ProtectedFile);
    let protected_file = store.insert(protected_file_new).unwrap();
    let normal = store
        .insert(NewItem::from_text(
            Lane::Clipboard,
            "Ordinary note",
            Origin::pc(None),
            NOW - 15,
        ))
        .unwrap();
    let qs_item = store
        .insert(
            NewItem::from_text(
                Lane::QuickSend,
                "Received note from phone",
                Origin::device("Fake Pixel"),
                NOW - 5,
            )
            .expiring_at(Some(NOW + 3600)),
        )
        .unwrap();

    let dev_a = DeviceId("fake-phone-1".into());
    let dev_b = DeviceId("fake-phone-2".into());
    let devices = vec![
        Device {
            id: dev_a.clone(),
            alias: "Fake Pixel".into(),
            device_type: DeviceType::Mobile,
            online: true,
            queues_offline: true,
        },
        Device {
            id: dev_b.clone(),
            alias: "Fake iPad".into(),
            device_type: DeviceType::Mobile,
            online: true,
            queues_offline: true,
        },
    ];
    let allow_auth = Arc::new(AtomicBool::new(false));
    let auth_prompts = Arc::new(AtomicUsize::new(0));
    let api = Arc::new(
        FakeShelfApi::with_store(store.clone(), devices).with_drag_authorizer({
            let allow = Arc::clone(&allow_auth);
            let prompts = Arc::clone(&auth_prompts);
            move |_ids| {
                prompts.fetch_add(1, Ordering::SeqCst);
                if allow.load(Ordering::SeqCst) {
                    Ok(())
                } else {
                    Err(ShelfError::Cancelled)
                }
            }
        }),
    );
    let ui = ShelfWindow::new().unwrap();
    ui.window().set_size(LogicalSize::new(
        ui.get_shelf_canvas_width(),
        ui.get_shelf_canvas_height(),
    ));
    let ctrl = ShelfController::attach_deterministic(ui, api.clone() as Arc<dyn ShelfApi>, NOW);
    ctrl.set_reduced_motion(true);
    ctrl.select_tab("history");
    let w = ctrl.window();

    // 1. Any locked concealed secret (text or protected file) begins a drag immediately using an
    //    opaque ID token — zero plaintext, zero file path, and zero OS auth prompt on drag start.
    assert!(!api.secret_unlocked(&secret.id));
    assert!(!api.secret_unlocked(&protected_file.id));
    match ctrl.drag_payload_for_test(&secret.id) {
        Some(DragPayload::Opaque(token)) => {
            assert_eq!(token, secret.id.0);
            assert!(!token.contains(secret_plaintext));
        }
        other => panic!("expected opaque drag payload for locked secret, got {other:?}"),
    }
    match ctrl.drag_payload_for_test(&protected_file.id) {
        Some(DragPayload::Opaque(token)) => {
            assert_eq!(token, protected_file.id.0);
            assert!(!token.contains("vault.key"));
        }
        other => panic!("expected opaque drag payload for locked protected file, got {other:?}"),
    }
    assert_eq!(auth_prompts.load(Ordering::SeqCst), 0, "drag start must never prompt");
    w.invoke_card_drag_started(secret.id.0.as_str().into());
    assert!(ctrl.is_dragging(), "locked concealed secret must be draggable");
    assert_eq!(ctrl.dragged_items(), vec![secret.id.clone()]);
    assert_eq!(auth_prompts.load(Ordering::SeqCst), 0, "starting drag must not prompt");
    ctrl.set_dragged_card_for_test(None);

    // 2. Invalid / nonexistent category drop leaves item unchanged and NEVER prompts.
    ctrl.drop_cards_on_target(std::slice::from_ref(&secret.id), "nonexistent-cat");
    assert_eq!(auth_prompts.load(Ordering::SeqCst), 0);
    assert_eq!(store.get(&secret.id).unwrap().category, None);

    // 3. Moving a locked secret or protected file into a collection NEVER prompts for auth and
    //    leaves the item sealed and unreadable in the collection view:
    //    - Drag onto a collection tab (with auth denied to prove the auth hook is never invoked).
    allow_auth.store(false, Ordering::SeqCst);
    ctrl.drop_cards_on_target(std::slice::from_ref(&secret.id), "work");
    assert!(!w.get_secret_auth_in_flight());
    assert_eq!(auth_prompts.load(Ordering::SeqCst), 0, "category drag must never prompt");
    assert!(!api.secret_unlocked(&secret.id));
    let moved = store.get(&secret.id).unwrap();
    assert_eq!(moved.category, Some(CategoryId("work".into())));
    assert!(moved.secret_concealed, "category move must keep secret sealed");
    assert_eq!(moved.payload, Payload::Text(String::new()));
    assert!(
        !api.calls().iter().any(|c| matches!(c, FakeCall::RevealSecret(_))),
        "category move must never unseal the secret"
    );

    //    - Dragging a locked protected file onto a collection tab also works without auth.
    ctrl.drop_cards_on_target(std::slice::from_ref(&protected_file.id), "work");
    assert!(!w.get_secret_auth_in_flight());
    assert_eq!(auth_prompts.load(Ordering::SeqCst), 0);
    assert!(!api.secret_unlocked(&protected_file.id));
    let moved_file = store.get(&protected_file.id).unwrap();
    assert_eq!(moved_file.category, Some(CategoryId("work".into())));
    assert!(moved_file.secret_concealed);

    //    - Viewing the collection shows both secrets still concealed with no plaintext loaded.
    ctrl.select_tab("work");
    let work_cards = w.get_visible_cards();
    assert_eq!(work_cards.row_count(), 2);
    for i in 0..work_cards.row_count() {
        let card = work_cards.row_data(i).unwrap();
        assert!(card.secret_concealed, "secret must remain concealed in collection view");
        assert!(card.body_text.is_empty(), "plaintext must never load into collection view");
    }
    assert!(
        !api.calls().iter().any(|c| matches!(c, FakeCall::RevealSecret(_))),
        "viewing collection must never unseal secrets"
    );

    //    - Right-click category toggle and multi-select drag work without auth too
    //      (adding to another collection preserves existing collection memberships).
    ctrl.select_tab("history");
    w.invoke_card_move_to_category(secret.id.0.as_str().into(), "personal".into());
    assert_eq!(auth_prompts.load(Ordering::SeqCst), 0);
    let toggled = store.get(&secret.id).unwrap();
    assert!(toggled.has_category(&CategoryId("personal".into())));
    assert!(toggled.has_category(&CategoryId("work".into())));
    assert!(!api.secret_unlocked(&secret.id));

    ctrl.drop_cards_on_target(
        &[secret.id.clone(), protected_file.id.clone(), normal.id.clone()],
        "work",
    );
    assert_eq!(auth_prompts.load(Ordering::SeqCst), 0);
    assert!(store.get(&secret.id).unwrap().has_category(&CategoryId("work".into())));
    assert!(store.get(&protected_file.id).unwrap().has_category(&CategoryId("work".into())));
    assert!(store.get(&normal.id).unwrap().has_category(&CategoryId("work".into())));
    assert!(!api.secret_unlocked(&secret.id));
    assert!(!api.secret_unlocked(&protected_file.id));

    // 4. Deliberate Quick Send drop still requires OS auth:
    //    - Non-drop `send_to_device` continues to refuse secrets.
    assert!(
        api.send_to_device(&dev_a, std::slice::from_ref(&secret.id))
            .is_err(),
        "non-drop send_to_device must still reject secrets"
    );
    //    - Cancelled auth on Quick Send drop sends nothing.
    let sends_before = api
        .calls()
        .iter()
        .filter(|c| matches!(c, FakeCall::Send(_, _)))
        .count();
    allow_auth.store(false, Ordering::SeqCst);
    ctrl.drop_cards_on_target(std::slice::from_ref(&secret.id), CARD_SEND_TARGET);
    pump_until_auth_done(w);
    assert_eq!(auth_prompts.load(Ordering::SeqCst), 1);
    assert_eq!(
        api.calls()
            .iter()
            .filter(|c| matches!(c, FakeCall::Send(_, _)))
            .count(),
        sends_before,
        "cancelled auth on Quick Send drop must never send"
    );

    //    - Approved auth dispatches to the SNAPSHOTTED device even if selected_device changes while
    //      the auth dialog is open, and grants the 60 s session.
    allow_auth.store(true, Ordering::SeqCst);
    w.invoke_select_device(dev_a.0.as_str().into());
    ctrl.drop_cards_on_target(std::slice::from_ref(&secret.id), CARD_SEND_TARGET);
    assert!(w.get_secret_auth_in_flight());
    w.invoke_select_device(dev_b.0.as_str().into());
    pump_until_auth_done(w);
    assert_eq!(auth_prompts.load(Ordering::SeqCst), 2);
    assert!(api.secret_unlocked(&secret.id));
    assert_eq!(
        api.calls().last(),
        Some(&FakeCall::Send(dev_a.clone(), vec![secret.id.clone()])),
        "Quick Send drop must send to the snapshotted target device chosen at drop time"
    );

    //    - Non-drop `send_to_device` STILL refuses even unlocked secrets.
    assert!(
        api.send_to_device(&dev_a, std::slice::from_ref(&secret.id))
            .is_err(),
        "non-drop send_to_device must still reject unlocked secrets"
    );

    //    - Within the 60 s grant, another Quick Send drop dispatches immediately with 0 new prompts.
    w.invoke_select_device(dev_a.0.as_str().into());
    ctrl.drop_cards_on_target(std::slice::from_ref(&secret.id), CARD_SEND_TARGET);
    assert!(!w.get_secret_auth_in_flight());
    assert_eq!(auth_prompts.load(Ordering::SeqCst), 2);
    assert_eq!(
        api.calls().last(),
        Some(&FakeCall::Send(dev_a.clone(), vec![secret.id.clone()]))
    );

    // 5. Revoking/expiring the grant requires drop-time auth again for Quick Send.
    api.lock_secret_for_test(&secret.id);
    assert!(!api.secret_unlocked(&secret.id));
    allow_auth.store(false, Ordering::SeqCst);
    let sends_before = api
        .calls()
        .iter()
        .filter(|c| matches!(c, FakeCall::Send(_, _)))
        .count();
    ctrl.drop_cards_on_target(std::slice::from_ref(&secret.id), CARD_SEND_TARGET);
    pump_until_auth_done(w);
    assert_eq!(auth_prompts.load(Ordering::SeqCst), 3);
    assert_eq!(
        api.calls()
            .iter()
            .filter(|c| matches!(c, FakeCall::Send(_, _)))
            .count(),
        sends_before,
        "expired/locked secret Quick Send drop must re-prompt and refuse on cancel"
    );

    // 6. Multi-drag mixing a locked secret and an ordinary item stays opaque (no plaintext leak).
    api.lock_secret_for_test(&secret.id);
    w.invoke_clear_selection_clicked();
    ctrl.click_card(0); // secret
    w.invoke_card_clicked(normal.id.0.as_str().into(), 2, true, false);
    assert!(matches!(
        ctrl.drag_payload_for_test(&secret.id),
        Some(DragPayload::Opaque(_))
    ));
    w.invoke_clear_selection_clicked();

    // 7. Quick Send card Delete + Undo reuses the standard soft-delete path.
    ctrl.select_tab("quick-send");
    assert_eq!(w.get_visible_cards().row_count(), 1);
    w.invoke_card_delete(qs_item.id.0.as_str().into());
    assert!(ctrl.undo_pending());
    assert_eq!(w.get_visible_cards().row_count(), 0);
    assert!(store.get(&qs_item.id).is_some());
    w.invoke_toast_action_clicked();
    assert!(!ctrl.undo_pending());
    assert_eq!(w.get_visible_cards().row_count(), 1);
}

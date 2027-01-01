//! Locked collections in the shelf: their menu and what an empty tab offers to do.

use cloudwind_shelf_core::CollectionLock;

use super::*;

/// What the button in an empty tab does.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum EmptyAction {
    #[default]
    None,
    Unlock,
    TurnOnHistory,
}

impl EmptyAction {
    fn label(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Unlock => "Unlock",
            Self::TurnOnHistory => "Turn on clipboard history",
        }
    }
}

#[derive(Default)]
pub(super) struct Locks {
    empty_action: EmptyAction,
}

fn unlock_name() -> &'static str {
    if cfg!(target_os = "macos") {
        "Touch ID or your password"
    } else if cfg!(windows) {
        "Windows Hello"
    } else {
        "your password"
    }
}

pub(super) fn lock_number(lock: CollectionLock) -> i32 {
    match lock {
        CollectionLock::None => 0,
        CollectionLock::Closed => 1,
        CollectionLock::Open => 2,
        CollectionLock::NoKey => 3,
    }
}

impl ControllerState {
    pub(super) fn active_lock(&self) -> CollectionLock {
        match &self.active_tab {
            ActiveTab::Category(id) => self.api.collection_lock(&CategoryId(id.clone())),
            _ => CollectionLock::None,
        }
    }

    fn collection_name(&self, id: &str) -> String {
        self.categories
            .iter()
            .find(|category| category.id.as_str() == id)
            .map(|category| category.name.clone())
            .unwrap_or_else(|| "This collection".into())
    }

    /// Title, explanation and button of a tab without cards.
    pub(super) fn sync_empty_state(&mut self, window: &ShelfWindow) {
        let lock = self.active_lock();
        let searching = !self.search_query.trim().is_empty()
            || !self.search_tokens.is_empty()
            || self.type_filter.is_some();
        let (title, text, action) = match lock {
            CollectionLock::Closed => (
                format!(
                    "{} is locked",
                    self.collection_name(&self.active_tab.tab_id())
                ),
                format!(
                    "Open it with {}. It locks again when you close the Shelf.",
                    unlock_name()
                ),
                EmptyAction::Unlock,
            ),
            CollectionLock::NoKey => (
                format!(
                    "{} is locked",
                    self.collection_name(&self.active_tab.tab_id())
                ),
                "Its key is still on the way from your other devices. It comes with the next sync."
                    .to_owned(),
                EmptyAction::None,
            ),
            _ if self.active_tab == ActiveTab::History
                && !searching
                && !self.api.settings().clipboard_capture =>
            {
                (
                    "Clipboard history is off".to_owned(),
                    "Turn it on to find what you copy here again. It stays on your own devices."
                        .to_owned(),
                    EmptyAction::TurnOnHistory,
                )
            }
            _ => {
                let (title, text) = empty_state_copy_with_tokens(
                    &self.active_tab,
                    self.type_filter,
                    &self.search_tokens,
                    &self.search_query,
                    &self.categories,
                );
                (title, text, EmptyAction::None)
            }
        };
        window.set_empty_title(title.into());
        window.set_empty_subtitle(text.into());
        self.set_empty_action(window, action);
    }

    pub(super) fn set_empty_action(&mut self, window: &ShelfWindow, action: EmptyAction) {
        self.locks.empty_action = action;
        if window.get_empty_action().as_str() != action.label() {
            window.set_empty_action(action.label().into());
        }
    }

    pub(super) fn resume_locks(&self, window: &ShelfWindow) {
        window.set_unlock_name(unlock_name().into());
    }

    /// The shelf closes: everything locks again.
    pub(super) fn suspend_locks(&self) {
        self.api.close_locked_collections();
    }

    fn lock_now(&mut self, window: &ShelfWindow) {
        self.api.close_locked_collections();
        // Pictures and text of what was open must not stay in memory.
        let is_light = self.theme == ThemeMode::Light;
        self.thumbs = ThumbnailCache::new();
        self.thumbs.set_light_theme(is_light);
        if let Some(events) = &self.open_events {
            self.thumbs.enable_async(Arc::clone(&events.wake));
        }
        self.rich_cache = rich_card::RichPreviewCache::new();
        self.invalidate_search_facets();
        self.reload_all(window);
    }

    /// Everything that may ask the system for the unlock runs off the UI thread and ends in
    /// `lock-finished`.
    pub(super) fn lock_action(&mut self, window: &ShelfWindow, action: &str, id: &str) {
        if action == "close" {
            return self.lock_now(window);
        }
        if self.secret_in_flight {
            return;
        }
        if matches!(action, "delete" | "clear" | "clear-everywhere") {
            // Undo could not bring them back once the collection is gone.
            self.commit_pending_delete(window);
        }
        self.secret_in_flight = true;
        window.set_secret_auth_in_flight(true);
        window.invoke_secret_auth_started();
        let (api, weak) = (Arc::clone(&self.api), window.as_weak());
        let (action, id) = (action.to_owned(), id.to_owned());
        std::thread::spawn(move || {
            let collection = CategoryId(id.clone());
            let mut action = action;
            let result = match action.as_str() {
                "clear" | "clear-everywhere" => {
                    let everywhere = action == "clear-everywhere";
                    api.clear_category(&collection, everywhere).map(|kept| {
                        action = if kept > 0 { "clear-kept" } else { "clear" }.to_owned();
                    })
                }
                "lock" => api.lock_collection(&collection),
                "open" => api.open_locked_collections(),
                "remove" => api.remove_collection_lock(&collection),
                _ => api.delete_category(&collection),
            };
            let error = result.map_or_else(|err| err.user_message(), |()| String::new());
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(w) = weak.upgrade() {
                    w.invoke_lock_finished(action.into(), id.into(), error.into());
                }
            });
        });
    }

    fn lock_finished(&mut self, w: &ShelfWindow, action: &str, error: &str) {
        self.secret_in_flight = false;
        w.set_secret_auth_in_flight(false);
        w.invoke_secret_auth_finished(true);
        if self.suspended {
            // The shelf closed meanwhile, so what was opened for it closes too.
            self.api.close_locked_collections();
            return;
        }
        if !error.is_empty() {
            return self.show_error(w, error);
        }
        self.invalidate_search_facets();
        self.reload_all(w);
        match action {
            "lock" => self.toast(w, ToastKind::Success, "Locked"),
            "remove" => self.toast(w, ToastKind::Success, "Lock removed"),
            "delete" => self.toast(w, ToastKind::Success, "Collection deleted"),
            "clear" => self.toast(w, ToastKind::Success, "Cleared"),
            "clear-kept" => self.toast(w, ToastKind::Success, "Cleared · starred kept"),
            _ => {}
        }
    }
}

pub(super) fn wire(window: &ShelfWindow, state: &Rc<RefCell<ControllerState>>) {
    let with = {
        let (state, weak) = (Rc::clone(state), window.as_weak());
        move |run: &dyn Fn(&mut ControllerState, &ShelfWindow)| {
            if let Some(window) = weak.upgrade() {
                run(&mut state.borrow_mut(), &window);
            }
        }
    };
    let on = with.clone();
    window.on_lock_action(move |id, action| on(&|s, w| s.lock_action(w, &action, &id)));
    let (on, weak) = (with.clone(), window.as_weak());
    window.on_lock_finished(move |action, _, error| {
        on(&|s, w| s.lock_finished(w, &action, &error));
        // Scrolling asks the controller for cards, so it must be free again.
        if let (Some(w), "open", "") = (weak.upgrade(), action.as_str(), error.as_str()) {
            w.invoke_reset_scroll();
        }
    });
    window.on_empty_action_clicked(move || {
        with(&|s, w| match s.locks.empty_action {
            EmptyAction::None => {}
            EmptyAction::Unlock => s.lock_action(w, "open", ""),
            EmptyAction::TurnOnHistory => match s.api.turn_on_clipboard_history() {
                Ok(()) => s.reload_all(w),
                Err(err) => s.show_error(w, err.user_message()),
            },
        })
    });
}

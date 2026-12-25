//! Global shortcuts (docs/research/FAST_CAPTURE_RETRIEVE.md §1, §4): open the shelf, pause
//! capture, capture the selection, take a screenshot and open a collection.
//!
//! Every binding shares one OS listener per platform (Windows: one message-only window; macOS:
//! one Carbon handler; X11: the existing input worker). [`ShelfShortcuts`] registers the set the
//! settings ask for on the UI thread and keeps the guards; changing one shortcut re-registers only
//! that one. Settings changes are trial-registered before they are saved, so a chord another app
//! owns is reported instead of silently dropped.

use std::sync::Arc;

use cloudwind_platform::HotkeySpec;
use cloudwind_shelf_core::{
    CategoryId, ShelfSettings, ShortcutAction, DEFAULT_PAUSE_HOTKEY,
};

use crate::{
    runtime::Runtime,
    shelf_runtime::{ShelfUiHandle, ShowReason},
};

/// What a registered chord does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Binding {
    OpenShelf,
    Pause,
    Action(ShortcutAction),
}

/// One chord the settings ask for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Wanted {
    pub(crate) spec: HotkeySpec,
    pub(crate) binding: Binding,
}

/// The chords `settings` asks for, in priority order (open, pause, capture / screenshot defaults,
/// then collections). A chord listed twice keeps its first use; the later ones are returned as
/// conflict messages, as are specs that do not parse.
pub(crate) fn wanted(
    settings: &ShelfSettings,
    include_pause: bool,
    name_of: impl Fn(&CategoryId) -> String,
) -> (Vec<Wanted>, Vec<String>) {
    let mut out: Vec<Wanted> = Vec::new();
    let mut problems = Vec::new();
    if !settings.enabled {
        return (out, problems);
    }
    let mut requests = vec![(settings.hotkey.clone(), Binding::OpenShelf)];
    if include_pause && settings.clipboard_capture {
        requests.push((DEFAULT_PAUSE_HOTKEY.to_owned(), Binding::Pause));
    }
    requests.extend(
        settings
            .shortcut_bindings()
            .into_iter()
            .map(|(spec, action)| (spec, Binding::Action(action))),
    );
    for (spec, binding) in requests {
        let label = || describe(&binding, &name_of);
        let parsed = match cloudwind_platform::parse_hotkey(&spec) {
            Ok(parsed) if parsed.modifiers.any() => parsed,
            Ok(_) => {
                problems.push(format!("{}: {spec} needs a modifier key", label()));
                continue;
            }
            Err(error) => {
                problems.push(format!("{}: {error}", label()));
                continue;
            }
        };
        if let Some(first) = out.iter().find(|wanted| wanted.spec == parsed) {
            problems.push(format!(
                "{parsed} is used by both {} and {}",
                describe(&first.binding, &name_of),
                label()
            ));
            continue;
        }
        out.push(Wanted {
            spec: parsed,
            binding,
        });
    }
    (out, problems)
}

pub(crate) fn describe(binding: &Binding, name_of: impl Fn(&CategoryId) -> String) -> String {
    match binding {
        Binding::OpenShelf => "Open Shelf".into(),
        Binding::Pause => "Pause capture".into(),
        Binding::Action(action) => action.describe(name_of),
    }
}

/// Collection names for messages and feedback.
pub(crate) fn collection_name(runtime: &Runtime, id: &CategoryId) -> Option<String> {
    let api = runtime.shelf_api()?;
    let store = cloudwind_shelf_core::ShelfApi::store(&*api);
    store
        .categories()
        .into_iter()
        .find(|category| &category.id == id)
        .map(|category| category.name)
}

#[cfg(any(windows, target_os = "macos"))]
fn namer(runtime: &Runtime) -> impl Fn(&CategoryId) -> String + '_ {
    |id| collection_name(runtime, id).unwrap_or_else(|| "a deleted collection".into())
}

/// Run a binding. Called on the thread that owns the listener (the UI thread on Windows and
/// macOS, the X11 / portal worker on Linux); slow work moves to a short-lived thread.
pub(crate) fn run(
    binding: &Binding,
    spec: &HotkeySpec,
    runtime: &Arc<Runtime>,
    ui: &Arc<dyn ShelfUiHandle>,
) {
    if !runtime.with_shelf_settings(|s| s.enabled) {
        return;
    }
    match binding {
        Binding::OpenShelf => ui.show(ShowReason::Hotkey),
        Binding::Pause => {
            crate::shelf_services::toggle_capture_pause();
        }
        Binding::Action(ShortcutAction::Open(None)) => {
            ui.show(ShowReason::Collection(None));
        }
        Binding::Action(ShortcutAction::Open(Some(id))) => {
            if collection_name(runtime, id).is_some() {
                ui.show(ShowReason::Collection(Some(id.clone())));
            }
        }
        Binding::Action(ShortcutAction::OpenDrop) => {
            ui.show(ShowReason::Drop);
        }
        Binding::Action(ShortcutAction::Capture(Some(id)) | ShortcutAction::Screenshot(Some(id)))
            if collection_name(runtime, id).is_none() =>
        {
            ui.capture_feedback(crate::shelf_runtime::CaptureFeedback {
                target: None,
                target_name: String::new(),
                result: crate::shelf_runtime::CaptureResult::Failed(
                    "This collection was deleted".into(),
                ),
            });
        }
        Binding::Action(ShortcutAction::Capture(target)) => {
            crate::capture_flow::capture_selection(runtime, ui, target.clone(), spec.modifiers)
        }
        Binding::Action(ShortcutAction::Screenshot(target)) => {
            crate::capture_flow::screenshot(runtime, ui, target.clone())
        }
        Binding::Action(ShortcutAction::PasteStack) => ui.toggle_paste_stack(),
        Binding::Action(ShortcutAction::PastePlainText) => crate::capture_flow::paste_action(
            runtime,
            crate::capture_flow::PasteActionKind::PlainText,
            spec.modifiers,
            ui,
        ),
        Binding::Action(ShortcutAction::PastePrimaryType) => crate::capture_flow::paste_action(
            runtime,
            crate::capture_flow::PasteActionKind::PrimaryType,
            spec.modifiers,
            ui,
        ),
        Binding::Action(ShortcutAction::PasteLatestLocal) => crate::capture_flow::paste_action(
            runtime,
            crate::capture_flow::PasteActionKind::LatestLocal,
            spec.modifiers,
            ui,
        ),
        Binding::Action(ShortcutAction::PasteLatestRemote) => crate::capture_flow::paste_action(
            runtime,
            crate::capture_flow::PasteActionKind::LatestRemote,
            spec.modifiers,
            ui,
        ),
    }
}

/// The registered global shortcuts of the Windows / macOS hosts (UI thread).
#[cfg(any(windows, target_os = "macos"))]
#[derive(Default)]
pub(crate) struct ShelfShortcuts {
    active: Vec<(Wanted, cloudwind_platform::HotkeyGuard)>,
    /// What the last [`Self::apply`] asked for (including chords that failed to register).
    requested: Option<Vec<Wanted>>,
    /// Temporarily true while Settings is recording a new shortcut chord so pressing an
    /// already-bound Slipstream shortcut does not trigger its action instead of being captured.
    suspended: bool,
}

#[cfg(any(windows, target_os = "macos"))]
impl ShelfShortcuts {
    /// Temporarily release (or restore) all registered OS global hotkeys.
    pub(crate) fn set_suspended(
        &mut self,
        suspended: bool,
        runtime: &Arc<Runtime>,
        ui: &Arc<dyn ShelfUiHandle>,
    ) {
        if self.suspended == suspended {
            return;
        }
        self.suspended = suspended;
        if suspended {
            self.active.clear();
        } else {
            let next = self.requested.clone().unwrap_or_else(|| {
                let settings = runtime.with_shelf_settings(Clone::clone);
                wanted(&settings, true, namer(runtime)).0
            });
            let failures = self.sync(&next, runtime, ui);
            self.requested = Some(next);
            for (_, failure) in failures {
                runtime.record_error(failure);
            }
        }
    }

    /// The new set when `settings` changed what should be registered.
    pub(crate) fn change(&self, runtime: &Runtime, settings: &ShelfSettings) -> Option<Vec<Wanted>> {
        let (next, _) = wanted(settings, true, namer(runtime));
        (self.requested.as_ref() != Some(&next)).then_some(next)
    }

    pub(crate) fn apply(
        &mut self,
        change: Option<Vec<Wanted>>,
        runtime: &Arc<Runtime>,
        ui: &Arc<dyn ShelfUiHandle>,
    ) {
        let Some(next) = change else { return };
        if self.suspended {
            self.requested = Some(next);
            return;
        }
        let failures = self.sync(&next, runtime, ui);
        self.requested = Some(next);
        if let Some((spec, _)) = failures.first() {
            ui.capture_feedback(crate::shelf_runtime::CaptureFeedback {
                target: None,
                target_name: String::new(),
                result: crate::shelf_runtime::CaptureResult::Failed(format!(
                    "Another app already uses {spec}"
                )),
            });
        }
        for (_, failure) in failures {
            runtime.record_error(failure);
        }
    }

    /// Keep registrations that are still wanted, drop the rest first (freeing their chords),
    /// then register the new ones. Returns the taken shortcuts, with a text for the log.
    fn sync(
        &mut self,
        next: &[Wanted],
        runtime: &Arc<Runtime>,
        ui: &Arc<dyn ShelfUiHandle>,
    ) -> Vec<(HotkeySpec, String)> {
        self.active.retain(|(wanted, _)| next.contains(wanted));
        let mut failures = Vec::new();
        for wanted in next {
            if self.active.iter().any(|(active, _)| active == wanted) {
                continue;
            }
            match register(wanted, runtime, ui) {
                Ok(guard) => self.active.push((wanted.clone(), guard)),
                Err(error) => failures.push((
                    wanted.spec.clone(),
                    format!(
                        "{} shortcut unavailable: {error}",
                        describe(&wanted.binding, namer(runtime))
                    ),
                )),
            }
        }
        failures
    }

    /// Save a settings patch after checking its shortcuts: no chord used twice, and every chord
    /// not already ours can be registered (no other app owns it).
    pub(crate) fn update_settings(
        &mut self,
        runtime: &Arc<Runtime>,
        patch: crate::runtime::SettingsPatch,
    ) -> anyhow::Result<crate::runtime::SettingsSnapshot> {
        let ui = runtime
            .shelf_ui
            .get()
            .ok_or_else(|| anyhow::anyhow!("Slipstream is still starting. Try again in a moment"))?
            .clone();
        let snapshot = runtime.update_settings_checked(patch, |next| {
            let mut probe = next.clone();
            // Check every shortcut even while the shelf is off, so Settings reports conflicts.
            probe.enabled = true;
            let (wanted, problems) = wanted(&probe, true, namer(runtime));
            if let Some(problem) = problems.into_iter().next() {
                anyhow::bail!(problem);
            }
            for wanted in &wanted {
                if apple_reserved(&wanted.spec) {
                    anyhow::bail!(
                        "macOS keeps {} for itself. Choose another shortcut for {}",
                        wanted.spec,
                        describe(&wanted.binding, namer(runtime))
                    );
                }
                if self.active.iter().any(|(active, _)| active.spec == wanted.spec) {
                    continue;
                }
                // Registered and released at once: only whether the chord is free matters.
                let _trial = cloudwind_platform::register_global_hotkey(
                    &wanted.spec.to_string(),
                    Box::new(|| {}),
                )
                    .map_err(|_| {
                        anyhow::anyhow!(
                            "Another app already uses {}. Choose another shortcut for {}",
                            wanted.spec,
                            describe(&wanted.binding, namer(runtime))
                        )
                    })?;
            }
            Ok(())
        })?;
        let change = runtime.with_shelf_settings(|s| self.change(runtime, s));
        self.apply(change, runtime, &ui);
        Ok(snapshot)
    }
}

#[cfg(any(windows, target_os = "macos"))]
/// Chords macOS keeps for itself (Spotlight, app switching, screenshots): Carbon would register
/// them without complaint and never fire.
fn apple_reserved(spec: &HotkeySpec) -> bool {
    let m = spec.modifiers;
    let key = spec.key.to_ascii_lowercase();
    cfg!(target_os = "macos")
        && m.win
        && !m.ctrl
        && !m.alt
        && ((!m.shift && matches!(key.as_str(), "space" | "tab"))
            || (m.shift && matches!(key.as_str(), "3" | "4" | "5")))
}

#[cfg(any(windows, target_os = "macos"))]
fn register(
    wanted: &Wanted,
    runtime: &Arc<Runtime>,
    ui: &Arc<dyn ShelfUiHandle>,
) -> anyhow::Result<cloudwind_platform::HotkeyGuard> {
    let runtime = runtime.clone();
    let ui = ui.clone();
    let binding = wanted.binding.clone();
    let spec = wanted.spec.clone();
    cloudwind_platform::register_global_hotkey(
        &wanted.spec.to_string(),
        Box::new(move || run(&binding, &spec, &runtime, &ui)),
    )
    .map_err(|error| {
        anyhow::anyhow!(
            "could not register {}. It may already be in use or contain a key this system does not support. ({error})",
            wanted.spec
        )
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use cloudwind_shelf_core::CollectionShortcuts;

    use super::*;

    fn names(id: &CategoryId) -> String {
        format!("#{}", id.0)
    }

    #[test]
    fn wanted_orders_dedupes_and_reports_conflicts() {
        let mut settings = ShelfSettings {
            clipboard_capture: true,
            ..ShelfSettings::default()
        };
        let mut keys = CollectionShortcuts::default();
        keys.open = Some("Ctrl+Alt+1".into());
        // Same chord as the default capture shortcut: reported, the default keeps it.
        keys.capture = Some(settings.capture_hotkey.clone());
        // Same chord as the default screenshot shortcut: also reported.
        keys.screenshot = Some(settings.screenshot_hotkey.clone());
        settings.collection_shortcuts = BTreeMap::from([("insp".into(), keys)]);

        let (list, problems) = wanted(&settings, true, names);
        let bindings: Vec<_> = list.iter().map(|w| w.binding.clone()).collect();
        assert_eq!(
            bindings,
            vec![
                Binding::OpenShelf,
                Binding::Pause,
                Binding::Action(ShortcutAction::Capture(None)),
                Binding::Action(ShortcutAction::Screenshot(None)),
                Binding::Action(ShortcutAction::PasteStack),
                Binding::Action(ShortcutAction::Open(Some(CategoryId("insp".into())))),
            ]
        );
        assert_eq!(problems.len(), 2);
        assert!(problems[0].contains("Capture to All"));
        assert!(problems[0].contains("Capture to #insp"));
        assert!(problems[1].contains("Screenshot to All"));
        assert!(problems[1].contains("Screenshot to #insp"));

        // Pause only while capture is on (and only where the host asks for it).
        settings.clipboard_capture = false;
        assert!(!wanted(&settings, true, names)
            .0
            .iter()
            .any(|w| w.binding == Binding::Pause));
        settings.clipboard_capture = true;
        assert!(!wanted(&settings, false, names)
            .0
            .iter()
            .any(|w| w.binding == Binding::Pause));

        // Turned-off defaults are skipped; a disabled shelf registers nothing.
        settings.capture_hotkey.clear();
        settings.screenshot_hotkey.clear();
        assert_eq!(wanted(&settings, false, names).0.len(), 5);
        settings.paste_stack_hotkey.clear();
        assert_eq!(wanted(&settings, false, names).0.len(), 4);
        settings.enabled = false;
        assert!(wanted(&settings, true, names).0.is_empty());
    }

    #[test]
    fn wanted_rejects_paste_stack_conflict() {
        let mut settings = ShelfSettings::default();
        settings.paste_stack_hotkey.clone_from(&settings.hotkey);
        let (list, problems) = wanted(&settings, true, names);
        assert!(!list.iter().any(|w| w.binding == Binding::Action(ShortcutAction::PasteStack)));
        assert_eq!(problems.len(), 1);
        assert!(problems[0].contains("Open Shelf and Paste stack"));
    }

    #[test]
    fn wanted_rejects_chords_without_modifiers() {
        let settings = ShelfSettings {
            capture_hotkey: "F9".into(),
            ..ShelfSettings::default()
        };
        let (list, problems) = wanted(&settings, false, names);
        assert!(!list
            .iter()
            .any(|w| w.binding == Binding::Action(ShortcutAction::Capture(None))));
        assert_eq!(problems, vec!["Capture to All: F9 needs a modifier key".to_owned()]);
    }
}

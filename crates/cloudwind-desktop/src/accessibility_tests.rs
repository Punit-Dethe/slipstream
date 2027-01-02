//! The desktop app without a mouse and through the accessibility tree: every control has a name
//! and a place in the Tab order, Esc closes one layer, the focus never gets lost, and every text
//! and mark stands out from what is painted behind it.

#[path = "../../cloudwind-shelf-ui/tests/a11y/mod.rs"]
mod a11y;

use std::{cell::Cell, collections::BTreeSet, rc::Rc};

use i_slint_core::{
    accessibility::AccessibleStringProperty as Prop, item_tree::ParentItemTraversalMode,
    items::AccessibleRole as Role, window::WindowInner,
};
use slint::{
    platform::{
        software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
        Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
    },
    Color, ComponentHandle, LogicalPosition, LogicalSize, Model, ModelRc, VecModel,
};

pub(crate) use self::a11y::{chord, key};
use self::a11y::{problems, tree, Node};
use crate::{
    ActivityView, ComputersState, LibSyncRow, LibraryState, SyncState, DesktopTheme, DeviceView, DevicesState, MainWindow,
    OutgoingItemView, SendState, SettingsState, ShortcutRowView, WelcomeState,
};

/// The helpers are shared with the Shelf's tests, which reach Slint through their own crate.
use ::slint;

pub(crate) struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
}

fn list<T: Clone + 'static>(rows: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(rows))
}

/// Tall enough that nothing needs scrolling.
const TALL: LogicalSize = LogicalSize::new(820.0, 2400.0);

fn app(size: LogicalSize) -> MainWindow {
    let _ = slint::platform::set_platform(Box::new(Headless));
    let ui = MainWindow::new().expect("window");
    let device = |id: &str, kind: &str| DeviceView {
        id: id.into(),
        kind: kind.into(),
        name: id.into(),
        status: "Connected".into(),
        connected: true,
        can_remove: true,
        target: id.into(),
        ..Default::default()
    };
    let c = ui.global::<ComputersState>();
    c.set_available(true);
    c.set_this_name("Studio PC".into());
    c.set_can_leave(true);
    c.set_has_other_computers(true);
    c.set_syncs_collections(true);
    c.set_devices(list(vec![
        device("Studio Mac", "computer"),
        device("Pixel", "phone"),
    ]));
    let weak = ui.as_weak();
    c.on_select_device(move |id| {
        weak.unwrap()
            .global::<ComputersState>()
            .set_selected_device_id(id);
    });
    let weak = ui.as_weak();
    c.on_toggle_add(move || {
        weak.unwrap()
            .global::<ComputersState>()
            .set_add_mode("show".into());
    });
    let weak = ui.as_weak();
    c.on_open_code(move || {
        let ui = weak.unwrap();
        let c = ui.global::<ComputersState>();
        c.set_step("code".into());
        c.set_add_mode("enter".into());
    });
    let weak = ui.as_weak();
    c.on_close_add(move || {
        let ui = weak.unwrap();
        let c = ui.global::<ComputersState>();
        c.set_add_mode("".into());
        c.set_pair_confirm(false);
    });

    let d = ui.global::<DevicesState>();
    d.set_pc_name("Studio PC".into());
    d.set_pair_available(true);
    d.set_pair_display_code("K7MP-4XQ2".into());

    ui.global::<SendState>()
        .set_outgoing(list(vec![OutgoingItemView {
            id: "out".into(),
            title: "deck.pdf".into(),
            target_name: "Pixel".into(),
            size_text: "14 MB".into(),
            status_text: "Sending".into(),
            sending: true,
            progress: 0.64,
            ..Default::default()
        }]));

    let s = ui.global::<SettingsState>();
    s.set_supports_install(true);
    s.set_supports_drag_zone(true);
    s.set_supports_hover(true);
    s.set_hover_open_enabled(true);
    s.set_hover_open_delay_ms(200.0);
    s.set_shelf_available(true);
    s.set_shelf_enabled(true);
    s.set_hotkey_label("Ctrl+Shift+V".into());
    s.set_clipboard_capture(true);
    s.set_clipboard_max_items("500".into());
    s.set_clipboard_max_days("15".into());
    s.set_advanced_open(true);
    s.set_ui_port("47616".into());
    s.set_excluded_apps(list(vec!["KeePass.exe".into(), "1Password.exe".into()]));
    s.set_activity(list(vec![ActivityView {
        kind: "info".into(),
        message: "Paired a new phone".into(),
        ago: "1 h ago".into(),
    }]));
    s.set_collection_shortcuts(list(vec![ShortcutRowView {
        id: "work".into(),
        name: "Work".into(),
        open: "Alt+W".into(),
        ..Default::default()
    }]));
    s.set_cloud_account("signed_in".into());
    s.set_cloud_email("alex@example.com".into());
    s.set_cloud_enabled(true);
    s.set_cloud_toggle(true);
    s.set_cloud_can_sync(true);
    let row = |id: &str, label: &str, locked: bool| LibSyncRow {
        id: id.into(),
        label: label.into(),
        shared: true,
        cloud: true,
        locked,
        ..Default::default()
    };
    ui.global::<LibraryState>()
        .set_sync_rows(list(vec![row("history", "All", false), row("cat:work", "Work", false), row("cat:safe", "Safe", true)]));
    let open = ui.global::<SyncState>();
    open.set_sync_panel("what".into());
    open.set_drive_panel("what".into());
    open.set_clipboard_open(true);

    ui.show().expect("show");
    ui.window().set_size(size);
    slint::platform::update_timers_and_animations();
    ui
}

fn open(ui: &MainWindow, page: &str) {
    if page == "Send" {
        ui.set_page("send".into());
    } else {
        ui.set_page("settings".into());
        ui.global::<SettingsState>().set_category(page.into());
    }
    settle(ui);
}

fn name(node: &Node) -> String {
    format!("{:?} {}", node.role, node.label)
}

/// The control with the keyboard focus.
fn focused(ui: &MainWindow) -> Option<Node> {
    let mut item = WindowInner::from_pub(ui.window())
        .focus_item
        .borrow()
        .upgrade();
    while let Some(at) = item {
        let role = at.accessible_role();
        if role != Role::None {
            let label = at
                .accessible_string_property(Prop::Label)
                .map(|l| l.to_string())
                .unwrap_or_default();
            return Some(Node {
                item: at,
                role,
                label,
            });
        }
        item = at.parent_item(ParentItemTraversalMode::FindAllParents);
    }
    None
}

pub(crate) fn focus_name(ui: &MainWindow) -> String {
    focused(ui).map_or("nothing".into(), |n| name(&n))
}

/// Tab until the focus is on `target`.
pub(crate) fn tab_to(ui: &MainWindow, target: &str) {
    for _ in 0..80 {
        if focus_name(ui) == target {
            return;
        }
        key(ui, Key::Tab);
    }
    panic!("Tab never reaches {target}");
}

fn find(ui: &MainWindow, target: &str) -> Node {
    tree(ui.window())
        .into_iter()
        .find(|n| name(n) == target)
        .unwrap_or_else(|| {
            panic!(
                "no {target} in {:?}",
                tree(ui.window()).iter().map(name).collect::<Vec<_>>()
            )
        })
}

pub(crate) fn settle(ui: &MainWindow) {
    // More than once, for what the first round created.
    for _ in 0..3 {
        WindowInner::from_pub(ui.window()).ensure_tree_instantiated();
        slint::platform::update_timers_and_animations();
    }
}

const PAGES: [&str; 5] = [
    "Send",
    "Shelf",
    "Clipboard",
    "Shortcuts",
    "About",
];

/// Everything on screen has a name, and Tab stops at each control exactly once.
pub(crate) fn audit(ui: &MainWindow, page: &str) {
    settle(ui);
    assert_eq!(problems(ui.window()), Vec::<String>::new(), "{page}");

    let caption = ["Minimize", "Maximize", "Restore", "Close"];
    let controls: BTreeSet<String> = tree(ui.window())
        .iter()
        .filter(|n| {
            matches!(
                n.role,
                Role::Button
                    | Role::Checkbox
                    | Role::Combobox
                    | Role::RadioButton
                    | Role::Slider
                    | Role::Switch
                    | Role::Tab
                    | Role::TextInput
            ) && n.get(Prop::Enabled) != "false"
                && !caption.contains(&n.label.as_str())
        })
        .map(name)
        .collect();
    let mut reached = BTreeSet::new();
    for _ in 0..controls.len() * 2 + 4 {
        key(ui, Key::Tab);
        let at = focus_name(ui);
        // The cards and the preview take the arrow keys as one.
        if !at.starts_with("List ") && !at.starts_with("Groupbox ") {
            reached.insert(at);
        }
    }
    assert_eq!(
        controls.symmetric_difference(&reached).collect::<Vec<_>>(),
        Vec::<&String>::new(),
        "{page}: controls Tab does not reach, or stops without a name"
    );
}

#[test]
fn every_control_on_every_page_has_a_name_and_a_tab_stop() {
    let ui = app(TALL);
    for page in PAGES {
        open(&ui, page);
        audit(&ui, page);
    }

    let c = ui.global::<ComputersState>();
    open(&ui, "Send");
    c.set_selected_device_id("Studio Mac".into());
    audit(&ui, "a selected computer");
    c.set_confirm_remove_id("Studio Mac".into());
    audit(&ui, "the question before a device is removed");
    c.set_confirm_remove_id("".into());
    c.set_selected_device_id("this".into());
    audit(&ui, "this computer");
    c.set_confirm_leave(true);
    audit(&ui, "the question before leaving");
    c.set_confirm_leave(false);
    c.set_add_mode("show".into());
    audit(&ui, "adding a device");
    c.set_add_mode("enter".into());
    c.set_step("code".into());
    audit(&ui, "entering a code");
    c.set_pair_name("Studio Mac".into());
    c.set_pair_confirm(true);
    c.set_pair_action("Join".into());
    audit(&ui, "the question before joining");
    c.set_pair_confirm(false);
    c.set_step("address".into());
    c.set_address("192.168.1.20".into());
    audit(&ui, "entering an address");
    c.set_add_mode("".into());

    let s = ui.global::<SettingsState>();
    ui.global::<SyncState>().invoke_ask("cat:work".into());
    audit(&ui, "the question before a backup stops");
    ui.global::<SyncState>().invoke_close_question();
    s.set_cloud_confirming(true);
    audit(&ui, "the question before signing out of Google");
    s.set_cloud_confirming(false);
    s.set_cloud_editing(true);
    audit(&ui, "the backup limits");
    s.set_cloud_editing(false);
    s.set_cloud_account("signed_out".into());
    audit(&ui, "signed out of Google");

    ui.set_agent_offline(true);
    audit(&ui, "Perch not running");
}

#[test]
fn the_smallest_window_scrolls_to_the_focus() {
    // 1280x720 at 200 %, and the usual smallest size.
    for size in [
        LogicalSize::new(640.0, 312.0),
        LogicalSize::new(720.0, 500.0),
    ] {
        let ui = app(size);
        ui.set_least_width(400.0);
        ui.set_least_height(300.0);
        ui.window().set_size(size);
        for page in PAGES {
            open(&ui, page);
            for _ in 0..70 {
                key(&ui, Key::Tab);
                settle(&ui);
                in_sight(&ui, page, size);
            }
        }
    }
}

/// The control with the focus is inside the window.
fn in_sight(ui: &MainWindow, page: &str, size: LogicalSize) {
    let Some(node) = focused(ui) else {
        panic!("{page}: focus lost");
    };
    let area = node.item.geometry();
    let place = || node.item.map_to_window(area.origin);
    let seen = || {
        let at = place();
        at.y >= 0.0
            && at.x >= 0.0
            && at.y + area.height() <= size.height + 0.5
            && at.x + area.width() <= size.width + 0.5
            && node.item.is_visible()
    };
    // The page can still be on its way there.
    let start = std::time::Instant::now();
    while !seen() && start.elapsed().as_secs() < 2 {
        std::thread::sleep(std::time::Duration::from_millis(10));
        settle(ui);
    }
    assert!(seen(), "{page} {size:?}: {} is out of sight at {:?} {area:?}", name(&node), place());
}

#[test]
fn the_setup_works_with_keys_in_any_size() {
    for size in [LogicalSize::new(440.0, 600.0), LogicalSize::new(660.0, 400.0), LogicalSize::new(600.0, 340.0), LogicalSize::new(380.0, 460.0)] {
        let ui = app(size);
        ui.set_least_width(380.0);
        ui.set_least_height(340.0);
        ui.window().set_size(size);
        ui.global::<ComputersState>().set_devices(list(vec![]));
        ui.global::<SettingsState>().set_cloud_account("signed_out".into());
        ui.global::<SettingsState>().set_settings_loaded(true);
        ui.set_page("welcome".into());
        let w = ui.global::<WelcomeState>();
        let skipped = Rc::new(Cell::new(0));
        let count = skipped.clone();
        w.on_skip_show(move || count.set(count.get() + 1));
        settle(&ui);
        key(&ui, Key::Return);
        assert_eq!(skipped.get(), 1, "a key ends the light show");
        w.set_landed(true);

        for step in 0..=5 {
            let page = format!("step {step} of the setup");
            assert_eq!(w.get_step(), step);
            // The list of controls has only those in sight, so it is complete in the usual size.
            let whole = size.height >= 600.0;
            if whole {
                audit(&ui, &page);
            }
            for _ in 0..12 {
                key(&ui, Key::Tab);
                settle(&ui);
                in_sight(&ui, &page, size);
            }
            if step == 4 {
                let c = ui.global::<ComputersState>();
                for (mode, says) in [("show", "the code in the setup"), ("enter", "entering a code in the setup")] {
                    c.set_step("code".into());
                    c.set_add_mode(mode.into());
                    settle(&ui);
                    if whole {
                        audit(&ui, says);
                    }
                    tab_to(&ui, "Button Back");
                    key(&ui, Key::Return);
                    settle(&ui);
                    assert_eq!((c.get_add_mode().as_str(), w.get_step()), ("", 4), "back closes only {says}");
                }
            }
            if step < 5 {
                tab_to(&ui, ["Button Set it up", "Button Continue", "Button Continue", "Button Continue", "Button Not now"][step as usize]);
                key(&ui, Key::Return);
                settle(&ui);
            }
        }
        let ended = Rc::new(Cell::new(None));
        let how = ended.clone();
        w.on_finish(move |library| how.set(Some(library)));
        tab_to(&ui, "Button Done");
        key(&ui, Key::Return);
        assert_eq!(ended.get(), Some(false));
    }
}

#[test]
fn escape_closes_one_layer_and_the_focus_goes_back() {
    let ui = app(TALL);
    open(&ui, "Send");
    let c = ui.global::<ComputersState>();

    // Adding a device.
    tab_to(&ui, "Button Add a device");
    key(&ui, Key::Return);
    settle(&ui);
    assert_eq!(focus_name(&ui), "Button Done");
    key(&ui, Key::Escape);
    settle(&ui);
    assert_eq!(c.get_add_mode(), "");
    assert_eq!(focus_name(&ui), "Button Add a device");

    // Entering a code: the field takes the keyboard, and the question that replaces it does too.
    tab_to(&ui, "Button Enter a code");
    key(&ui, " ");
    settle(&ui);
    assert_eq!(focus_name(&ui), "TextInput Device code");
    c.set_pair_name("Studio Mac".into());
    c.set_pair_action("Join".into());
    c.set_pair_confirm(true);
    settle(&ui);
    assert_eq!(focus_name(&ui), "Button Cancel");
    key(&ui, Key::Escape);
    settle(&ui);
    assert_eq!(c.get_add_mode(), "");
    assert_eq!(focus_name(&ui), "Button Enter a code");

    // Leaving, and removing a device.
    tab_to(&ui, "Button Studio PC");
    key(&ui, Key::Return);
    settle(&ui);
    tab_to(&ui, "Button Leave your devices");
    key(&ui, Key::Return);
    settle(&ui);
    assert!(c.get_confirm_leave());
    assert_eq!(focus_name(&ui), "Button Cancel");
    key(&ui, Key::Escape);
    settle(&ui);
    assert!(!c.get_confirm_leave());
    assert_eq!(focus_name(&ui), "Button Leave your devices");
    tab_to(&ui, "Button Studio Mac");
    key(&ui, Key::Return);
    settle(&ui);
    tab_to(&ui, "Button Remove Studio Mac");
    key(&ui, Key::Return);
    settle(&ui);
    assert_eq!(focus_name(&ui), "Button Cancel");
    key(&ui, Key::Return);
    settle(&ui);
    assert_eq!(c.get_confirm_remove_id(), "");
    assert_eq!(focus_name(&ui), "Button Remove Studio Mac");
    key(&ui, Key::Return);
    settle(&ui);
    key(&ui, Key::Tab);
    assert_eq!(focus_name(&ui), "Button Remove");
    let removed = Rc::new(Cell::new(false));
    c.on_confirm_remove({
        let (removed, weak) = (removed.clone(), ui.as_weak());
        move |_, _| {
            removed.set(true);
            weak.unwrap()
                .global::<ComputersState>()
                .set_confirm_remove_id("".into());
        }
    });
    key(&ui, Key::Return);
    settle(&ui);
    assert!(removed.get());
    assert_eq!(focus_name(&ui), "Tab Devices");

    // Google Drive backup.
    let s = ui.global::<SettingsState>();
    s.set_cloud_restore_confirming(false);
    ui.global::<SyncState>().set_drive_panel("more".into());
    for (button, opened, back) in [
        ("Button Sign out", "Button Cancel", "Button Sign out"),
        (
            "Button Limits…",
            "TextInput Maximum per file (GB)",
            "Button Limits…",
        ),
        (
            "Switch Back up to Google Drive",
            "Button Cancel",
            "Switch Back up to Google Drive",
        ),
    ] {
        tab_to(&ui, button);
        key(&ui, Key::Return);
        settle(&ui);
        assert_eq!(focus_name(&ui), opened, "after {button}");
        key(&ui, Key::Escape);
        settle(&ui);
        assert!(!s.get_cloud_confirming() && !s.get_cloud_editing());
        assert_eq!(focus_name(&ui), back);
    }

    // A collection leaves the backup only once the question is answered.
    let library = ui.global::<LibraryState>();
    let told = Rc::new(Cell::new(None));
    library.on_set_backed_up({
        let told = told.clone();
        move |id, on, remove| told.set(Some((id == "cat:work", on, remove)))
    });
    ui.global::<SyncState>().set_drive_panel("what".into());
    let switch = "Switch Back up Work to Google Drive";
    tab_to(&ui, switch);
    key(&ui, " ");
    settle(&ui);
    assert_eq!(focus_name(&ui), "Button Keep what's in Drive");
    assert!(library.get_sync_rows().row_data(1).unwrap().cloud && told.get().is_none());
    key(&ui, Key::Escape);
    settle(&ui);
    assert_eq!(focus_name(&ui), switch);
    key(&ui, " ");
    settle(&ui);
    key(&ui, Key::Tab);
    key(&ui, Key::Return);
    settle(&ui);
    assert_eq!((told.get(), focus_name(&ui).as_str()), (Some((true, false, true)), switch));
}

#[test]
fn a_drop_goes_to_the_row_under_the_pointer() {
    let ui = app(TALL);
    let send = ui.global::<SendState>();
    send.set_target_ids(list(vec!["Studio Mac".into(), "Pixel".into(), "all-phones".into()]));
    send.set_selected_target_id("Studio Mac".into());
    let weak = ui.as_weak();
    send.on_select_target(move |id| weak.unwrap().global::<SendState>().set_selected_target_id(id));
    open(&ui, "Send");
    send.set_drag_active(true);
    settle(&ui);
    for (row, target) in [("Pixel", "Pixel"), ("Studio Mac", "Studio Mac"), ("All phones", "all-phones")] {
        let node = find(&ui, &format!("Button {row}"));
        let area = node.item.geometry();
        send.set_drag_y(node.item.map_to_window(area.origin).y + area.height() / 2.0);
        settle(&ui);
        assert_eq!(send.get_selected_target_id(), target);
    }
    // Next to the rows it stays with the last one.
    send.set_drag_y(1500.0);
    settle(&ui);
    assert_eq!(send.get_selected_target_id(), "all-phones");
}

#[test]
fn sliders_menus_and_choices_work_with_keys() {
    let ui = app(TALL);
    open(&ui, "Shelf");
    let s = ui.global::<SettingsState>();
    let slider = "Slider Hover delay";
    tab_to(&ui, slider);
    let value = || find(&ui, slider).get(Prop::Value).parse::<f32>().unwrap();
    let before = value();
    key(&ui, Key::RightArrow);
    let step = value() - before;
    assert!(step > 0.0);
    key(&ui, Key::LeftArrow);
    assert_eq!(value(), before);
    key(&ui, Key::Home);
    assert_eq!(
        value().to_string(),
        find(&ui, slider).get(Prop::ValueMinimum)
    );
    key(&ui, Key::End);
    assert_eq!(
        value().to_string(),
        find(&ui, slider).get(Prop::ValueMaximum)
    );
    assert_eq!(
        s.get_hover_open_delay_ms(),
        value(),
        "kept as well as shown"
    );

    // The side of the screen is a choice of radio buttons.
    let choices: Vec<String> = tree(ui.window())
        .iter()
        .filter(|n| n.role == Role::RadioButton)
        .map(name)
        .collect();
    assert!(
        choices.contains(&"RadioButton Top".to_string()),
        "{choices:?}"
    );

    // A menu takes the keys while it is open and gives the focus back.
    open(&ui, "Send");
    let c = ui.global::<ComputersState>();
    c.set_max_file_mb(512);
    let picked = Rc::new(Cell::new(0));
    c.on_set_max_file({
        let picked = picked.clone();
        move |mb| picked.set(mb)
    });
    ui.global::<SyncState>().set_sync_panel("more".into());
    tab_to(&ui, "Combobox Largest file");
    key(&ui, Key::Return);
    settle(&ui);
    key(&ui, Key::Tab);
    key(&ui, Key::Escape);
    settle(&ui);
    assert_eq!(picked.get(), 0);
    assert_eq!(focus_name(&ui), "Combobox Largest file");
    key(&ui, " ");
    settle(&ui);
    key(&ui, Key::End);
    key(&ui, Key::Return);
    settle(&ui);
    assert_eq!(picked.get(), 4096);
    assert_eq!(focus_name(&ui), "Combobox Largest file");

    // Light and dark.
    let theme = ui.global::<DesktopTheme>();
    tab_to(&ui, "Button Dark look");
    key(&ui, " ");
    settle(&ui);
    assert!(theme.get_dark());
    assert_eq!(focus_name(&ui), "Button Light look");
    key(&ui, " ");
    assert!(!theme.get_dark());
    chord(&ui, Key::Shift, Key::Backtab);
    assert_ne!(focus_name(&ui), "Button Dark look");
}

#[test]
fn a_shortcut_is_recorded_and_removed_without_a_mouse() {
    let ui = app(TALL);
    open(&ui, "Shortcuts");
    let s = ui.global::<SettingsState>();
    let recording = Rc::new(Cell::new(false));
    s.on_set_recording({
        let recording = recording.clone();
        move |on| recording.set(on)
    });
    tab_to(&ui, "Button Open Work, shortcut");
    assert_eq!(
        find(&ui, "Button Open Work, shortcut").get(Prop::Description),
        "Alt+W"
    );
    key(&ui, Key::Return);
    assert!(recording.get());
    assert_eq!(s.get_recording_target(), "open:work");
    recording.set(false);

    let rows = s.get_collection_shortcuts();
    s.on_clear_shortcut(move |target| {
        assert_eq!(target, "open:work");
        let mut row = rows.row_data(0).unwrap();
        row.open = "".into();
        rows.set_row_data(0, row);
    });
    key(&ui, Key::Tab);
    assert_eq!(focus_name(&ui), "Button Remove shortcut for Open Work");
    key(&ui, " ");
    settle(&ui);
    assert_eq!(focus_name(&ui), "Button Open Work, shortcut");
}

#[test]
fn a_mouse_click_leaves_no_focus_ring() {
    let ui = app(TALL);
    open(&ui, "Send");
    let button = find(&ui, "Button Add a device");
    let at = button.item.map_to_window(button.item.geometry().origin);
    let position = LogicalPosition::new(at.x + 10.0, at.y + 10.0);
    for event in [
        WindowEvent::PointerMoved { position },
        WindowEvent::PointerPressed {
            position,
            button: PointerEventButton::Left,
        },
        WindowEvent::PointerReleased {
            position,
            button: PointerEventButton::Left,
        },
    ] {
        ui.window().dispatch_event(event);
    }
    settle(&ui);
    assert_eq!(ui.global::<ComputersState>().get_add_mode(), "show");
    // The focus is ready for the keyboard, without a sign of it.
    assert_eq!(focus_name(&ui), "Button Done");
    assert!(!ui.global::<crate::FocusSpot>().get_keyboard());
}

type Rgb = [f64; 3];

fn over(below: Rgb, paint: Color) -> Rgb {
    let a = f64::from(paint.alpha()) / 255.0;
    let c = [paint.red(), paint.green(), paint.blue()].map(f64::from);
    std::array::from_fn(|i| c[i] * a + below[i] * (1.0 - a))
}

fn luminance(c: Rgb) -> f64 {
    let lin = c.map(|v| {
        let v = v / 255.0;
        if v <= 0.040_45 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    });
    0.2126 * lin[0] + 0.7152 * lin[1] + 0.0722 * lin[2]
}

fn ratio(ink: Color, layers: &[Color]) -> f64 {
    let ground = layers.iter().fold([0.0; 3], |below, l| over(below, *l));
    let (a, b) = (luminance(over(ground, ink)), luminance(ground));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// 4.5:1 for text, 3:1 for marks and the edges that tell a control's state.
#[test]
fn text_and_marks_stand_out_from_what_is_behind_them() {
    let ui = app(TALL);
    let t = ui.global::<DesktopTheme>();
    let mut short = Vec::new();
    for dark in [false, true] {
        t.set_dark(dark);
        let theme = if dark { "dark" } else { "light" };
        let mut check = |name: &str, needs: f64, ink: Color, layers: &[Color]| {
            let got = ratio(ink, layers);
            if got < needs {
                short.push(format!("{theme} {name}: {got:.2} (needs {needs})"));
            }
        };
        let (canvas, card, side) = (t.get_canvas_bg(), t.get_card_bg(), t.get_sidebar_bg());
        let white = Color::from_rgb_u8(255, 255, 255);
        let (text, mark) = (4.5, 3.0);

        for (place, ground) in [("page", canvas), ("group", card)] {
            check(&format!("title on {place}"), text, t.get_ink(), &[ground]);
            check(&format!("note on {place}"), text, t.get_ink_2(), &[ground]);
            check(
                &format!("faint text on {place}"),
                text,
                t.get_ink_3(),
                &[ground],
            );
            check(
                &format!("error on {place}"),
                text,
                t.get_danger_fg(),
                &[ground],
            );
            check(
                &format!("green dot on {place}"),
                mark,
                t.get_green(),
                &[ground],
            );
            check(
                &format!("focus ring on {place}"),
                mark,
                t.get_focus(),
                &[ground],
            );
            check(
                &format!("switch off on {place}"),
                mark,
                t.get_toggle_off(),
                &[ground],
            );
            check(
                &format!("switch on on {place}"),
                mark,
                t.get_accent(),
                &[ground],
            );
            check(
                &format!("slider mark on {place}"),
                mark,
                t.get_slider_tick_center(),
                &[ground],
            );
            let hovered = [ground, t.get_nav_hover_bg()];
            check(
                &format!("note on hovered {place}"),
                text,
                t.get_ink_2(),
                &hovered,
            );
            check(
                &format!("ghost button pressed on {place}"),
                text,
                t.get_ink_2(),
                &[ground, t.get_nav_pressed_bg()],
            );
        }
        for (place, ground) in [("card", t.get_tile_bg()), ("hovered card", t.get_tile_hover())] {
            check(&format!("text on a {place}"), text, t.get_ink(), &[canvas, ground]);
            check(&format!("source on a {place}"), text, t.get_ink_3(), &[canvas, ground]);
        }
        check("search hint", text, t.get_ink_3(), &[canvas, t.get_search_bg()]);
        check("count in the sidebar", text, t.get_ink_3(), &[side]);
        check("count of the open collection", text, t.get_ink_2(), &[side, t.get_nav_active_bg()]);
        check("back from the preview", text, t.get_ink_2(), &[t.get_stage_bg()]);
        // Over the brightest picture there can be.
        for (state, glass) in [("", t.get_glass()), (" hovered", t.get_glass_hover())] {
            check(&format!("button on a picture{state}"), text, white, &[white, glass]);
        }
        check("idle dot in a group", mark, t.get_toggle_off(), &[card]);
        check(
            "idle dot on a picked tile",
            mark,
            t.get_toggle_off(),
            &[t.get_raised_bg()],
        );
        check(
            "green dot on a picked tile",
            mark,
            t.get_green(),
            &[t.get_raised_bg()],
        );
        check(
            "note on a picked tile",
            text,
            t.get_ink_2(),
            &[t.get_raised_bg()],
        );
        // The edge is painted on the white knob; in dark the knob itself stands out.
        let edge = over([255.0; 3], t.get_slider_knob_edge()).map(|c| c.round() as u8);
        let edge = Color::from_rgb_u8(edge[0], edge[1], edge[2]);
        check("slider knob", mark, edge, &[card]);
        check("switch knob, off", mark, white, &[card, t.get_toggle_off()]);
        check(
            "switch knob, on",
            mark,
            t.get_on_accent(),
            &[t.get_accent()],
        );
        for (state, fill) in [
            ("", t.get_btn_bg()),
            (" hovered", t.get_btn_hover()),
            (" pressed", t.get_btn_pressed()),
        ] {
            check(&format!("button{state}"), text, t.get_ink(), &[card, fill]);
            check(
                &format!("menu arrows{state}"),
                mark,
                t.get_ink_2(),
                &[card, fill],
            );
        }
        check("choice", text, t.get_ink_2(), &[card, t.get_btn_bg()]);
        check(
            "choice hovered",
            text,
            t.get_ink_2(),
            &[card, t.get_btn_hover()],
        );
        for (state, fill) in [
            ("", t.get_accent()),
            (" hovered", t.get_accent_hover()),
            (" pressed", t.get_accent_pressed()),
        ] {
            check(
                &format!("main button{state}"),
                text,
                t.get_on_accent(),
                &[fill],
            );
        }
        for (state, fill) in [
            ("", t.get_danger_fill()),
            (" hovered", t.get_danger_fill_hover()),
            (" pressed", t.get_danger_fill_pressed()),
        ] {
            check(&format!("delete button{state}"), text, white, &[fill]);
        }
        for ground in [canvas, card] {
            check(
                "error note",
                text,
                t.get_danger_fg(),
                &[ground, t.get_danger_bg()],
            );
        }
        check("field text", text, t.get_ink(), &[card, t.get_field_bg()]);
        check("field hint", text, t.get_ink_3(), &[card, t.get_field_bg()]);
        check("field with the cursor", mark, t.get_focus(), &[card]);
        check(
            "choice track, picked",
            text,
            t.get_ink(),
            &[card, t.get_recessed_bg(), t.get_seg_thumb()],
        );
        check(
            "choice track, other",
            text,
            t.get_ink_2(),
            &[card, t.get_recessed_bg()],
        );
        check(
            "getting code",
            text,
            t.get_ink_2(),
            &[card, t.get_recessed_bg()],
        );
        check("keys", text, t.get_keycap_ink(), &[card, t.get_keycap_bg()]);
        check(
            "keys hovered",
            text,
            t.get_keycap_ink(),
            &[card, t.get_keycap_hover()],
        );
        check("press keys", text, t.get_focus(), &[card, t.get_field_bg()]);
        check("no keys yet", text, t.get_ink_3(), &[card]);
        check(
            "no keys yet, hovered",
            text,
            t.get_ink_3(),
            &[card, t.get_keycap_bg()],
        );
        check(
            "menu row",
            text,
            t.get_ink(),
            &[t.get_raised_bg(), t.get_nav_hover_bg()],
        );
        check("message close", mark, t.get_ink_2(), &[t.get_raised_bg()]);
        check(
            "message close on an error",
            mark,
            t.get_ink_2(),
            &[t.get_danger_bg()],
        );

        check("page name", text, t.get_nav_ink(), &[side]);
        check("page icon", mark, t.get_nav_icon(), &[side]);
        check(
            "page icon hovered",
            mark,
            t.get_nav_icon(),
            &[side, t.get_nav_hover_bg()],
        );
        check(
            "open page",
            text,
            t.get_nav_active_fg(),
            &[side, t.get_nav_active_bg()],
        );
        check("focus ring in the sidebar", mark, t.get_focus(), &[side]);
        check(
            "focus ring on the open page",
            mark,
            t.get_focus(),
            &[side, t.get_nav_active_bg()],
        );
        check(
            "light and dark, other",
            text,
            t.get_ink_2(),
            &[side, t.get_recessed_bg()],
        );
        check("window buttons", mark, t.get_caption_glyph(), &[canvas]);
        check(
            "window close, hovered",
            mark,
            white,
            &[Color::from_rgb_u8(0xc4, 0x2b, 0x1c)],
        );
    }
    assert!(
        short.is_empty(),
        "{} fall short:\n{}",
        short.len(),
        short.join("\n")
    );
}

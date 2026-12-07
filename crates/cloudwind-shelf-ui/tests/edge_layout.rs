//! The shelf mounted on each screen edge, against the real Slint layout on the native Win32
//! platform: the canvas always fits the work area it was sized for, left/right use a column
//! (full-width cards, up/down keys), and drag mode in a column keeps every drop target working
//! (drop zone above, Quick Send box at the bottom, tab pills).

#![cfg(windows)]

use std::sync::Arc;

use cloudwind_platform::ShelfWindowHandle;
use cloudwind_shelf_core::{
    fake::FakeShelfApi, CardSize, SendProgress, SendState, ShelfApi, ShelfEdge, ShelfSize,
};
use cloudwind_shelf_ui::{
    configure_status_notch, configure_status_notch_appearance,
    slint::{
        platform::{Key, PointerEventButton, WindowEvent},
        ComponentHandle, LogicalPosition, LogicalSize, Model,
    },
    windows::{select_notch_backend, NotchSurface},
    NotchEdge, ShelfController, ShelfMode, ShelfWindow, StatusNotch, StatusNotice, ThemeMode,
};

const NOW: u64 = 1_800_000_000;
const EDGES: [ShelfEdge; 4] = [
    ShelfEdge::Top,
    ShelfEdge::Bottom,
    ShelfEdge::Left,
    ShelfEdge::Right,
];

/// Work areas in logical px as (width, height): 1080p with a bottom taskbar, 1366 x 768 at
/// 150% (911 x 480), 1366 x 768 at 125% with a left taskbar, and 4K at 100%.
const WORK_AREAS: [(f32, f32); 4] = [
    (1920.0, 1032.0),
    (910.67, 480.0),
    (1054.0, 614.4),
    (3840.0, 2112.0),
];

fn mount(ctrl: &ShelfController, surface: &NotchSurface, edge: ShelfEdge, work: (f32, f32)) {
    let (along, depth) = if edge.is_vertical() {
        (work.1, work.0)
    } else {
        (work.0, work.1)
    };
    ctrl.set_position(edge, along, depth);
    let w = ctrl.window();
    w.window().set_size(LogicalSize::new(
        w.get_shelf_canvas_width(),
        w.get_shelf_canvas_height(),
    ));
    surface.present(w.window()).expect("present");
}

fn focused_index(w: &ShelfWindow) -> Option<i32> {
    w.get_visible_cards()
        .iter()
        .find(|card| card.focused)
        .map(|card| card.model_index)
}

fn press(w: &ShelfWindow, key: Key) {
    w.window()
        .dispatch_event(WindowEvent::KeyPressed { text: key.into() });
    w.window()
        .dispatch_event(WindowEvent::KeyReleased { text: key.into() });
}

#[test]
fn every_edge_fits_its_work_area_and_columns_behave() {
    select_notch_backend().expect("install Win32 platform");

    let api = Arc::new(FakeShelfApi::with_now(NOW));
    let ui = ShelfWindow::new().expect("create ShelfWindow");
    ui.window().set_size(LogicalSize::new(
        ui.get_shelf_canvas_width(),
        ui.get_shelf_canvas_height(),
    ));
    ui.set_layered_preview(true);
    let native =
        ShelfWindowHandle::from_window(&ui.window().window_handle()).expect("Win32 window handle");
    let surface = NotchSurface::attach(&ui, &native, |err| panic!("render error: {err:#}"))
        .expect("attach NotchSurface");
    let ctrl = ShelfController::attach_deterministic(ui, api.clone() as Arc<dyn ShelfApi>, NOW);
    ctrl.set_reduced_motion(true);
    surface.present(ctrl.window().window()).expect("present");
    ctrl.window().show().expect("show window");
    let w = ctrl.window();

    // The default (top) canvas: 992 x 258 (110 px chrome + a 132 px Default card + 16 px).
    assert_eq!(w.get_edge(), NotchEdge::Top);
    assert_eq!(ctrl.card_size(), CardSize::Default);
    assert_eq!(
        (w.get_shelf_canvas_width(), w.get_shelf_canvas_height()),
        (992.0, 258.0)
    );

    // 1. The canvas fits every work area on every edge, so placement never has to clip it.
    for work in WORK_AREAS {
        for edge in EDGES {
            mount(&ctrl, &surface, edge, work);
            let (cw, ch) = (w.get_shelf_canvas_width(), w.get_shelf_canvas_height());
            assert!(
                cw <= work.0 && ch <= work.1,
                "{edge:?} canvas {cw} x {ch} exceeds work area {work:?}"
            );
            assert_eq!(w.get_vertical(), edge.is_vertical());
            if edge.is_vertical() {
                let side = w.get_side_width();
                assert!((160.0..=260.0).contains(&side), "side width {side}");
                assert_eq!(w.get_card_width(), side - 24.0, "cards span the column");
                // The column fills the work area's height minus margins.
                assert!(work.1 - ch <= 72.0 + 1.0 || w.get_side_length() >= 1100.0);
                assert_eq!(w.get_shelf_along(), w.get_side_length());
            } else {
                assert_eq!(w.get_shelf_along(), w.get_shelf_width());
                assert_eq!((w.get_card_width(), w.get_card_height()), (188.0, 132.0));
            }
        }
    }

    // 2. Keyboard follows the card axis.
    mount(&ctrl, &surface, ShelfEdge::Left, (1920.0, 1032.0));
    ctrl.select_tab("history");
    w.invoke_focus_cards();
    let start = focused_index(w);
    press(w, Key::RightArrow);
    assert_eq!(focused_index(w), start, "left/right do nothing in a column");
    press(w, Key::DownArrow);
    let down = focused_index(w);
    assert_ne!(down, start, "down moves to the next card in a column");
    press(w, Key::UpArrow);
    assert_eq!(focused_index(w), start, "up moves back");

    mount(&ctrl, &surface, ShelfEdge::Bottom, (1920.0, 1032.0));
    w.invoke_focus_cards();
    let start = focused_index(w);
    press(w, Key::DownArrow);
    assert_eq!(focused_index(w), start, "up/down do nothing in a row");
    press(w, Key::RightArrow);
    assert_ne!(focused_index(w), start, "right moves in a row");

    // 3. Drag mode in a column: the zone fills the column, Quick Send sits at the bottom
    // spanning its width, and the tab pills stay drop targets. Also verify Quick Send is
    // icon-only on left/right edges, shifting the "All" (history) pill left to free room.
    mount(&ctrl, &surface, ShelfEdge::Top, (1920.0, 1032.0));
    ctrl.set_mode(ShelfMode::Drag);
    surface.present(w.window()).expect("present top drag mode");
    let top_row_y = w.get_tab_row_y() + w.get_tab_row_height() / 2.0;
    let top_clip_x = w.get_tab_clip_x();
    let mut top_history_offset = None;
    let mut scan_x = top_clip_x;
    while scan_x < top_clip_x + w.get_tab_clip_width() {
        if ctrl.drop_target_at(scan_x, top_row_y) == "history" {
            top_history_offset = Some(scan_x - top_clip_x);
            break;
        }
        scan_x += 1.0;
    }
    let top_history_offset = top_history_offset.expect("All (history) pill found on top edge");
    ctrl.set_mode(ShelfMode::Normal);

    for edge in [ShelfEdge::Left, ShelfEdge::Right] {
        mount(&ctrl, &surface, edge, (1920.0, 1032.0));
        ctrl.select_tab("history");
        ctrl.set_mode(ShelfMode::Drag);
        surface.present(w.window()).expect("present drag mode");
        let canvas_w = w.get_shelf_canvas_width();
        let side = w.get_side_width();
        let left = if edge == ShelfEdge::Left { 0.0 } else { canvas_w - side };
        let top = (w.get_shelf_canvas_height() - w.get_side_length()) / 2.0;
        let bottom = top + w.get_side_length();
        let center = left + side / 2.0;
        let tabs_bottom = w.get_tab_row_y() + w.get_tab_row_height();

        assert_eq!(ctrl.drop_target_at(center, tabs_bottom + 120.0), "history", "{edge:?}");
        assert_eq!(ctrl.drop_target_at(center, (tabs_bottom + bottom) / 2.0), "history");
        // Quick Send box: 116 px tall, 12 px above the column's bottom, full width.
        let qs_y = bottom - 12.0 - 58.0;
        for x in [left + 20.0, center, left + side - 20.0] {
            assert_eq!(ctrl.drop_target_at(x, qs_y), "quick-send", "{edge:?} x={x}");
        }
        // Between the zone and the box, and outside the column, nothing.
        assert_eq!(ctrl.drop_target_at(center, bottom - 12.0 - 116.0 - 5.0), "");
        assert_eq!(ctrl.drop_target_at(center, bottom + 4.0), "");
        // A pill in the (scrollable) tab row still takes the drop; in a narrow column the
        // leading view pills can push History past the clip edge until the row auto-scrolls.
        let row_y = w.get_tab_row_y() + w.get_tab_row_height() / 2.0;
        let side_clip_x = w.get_tab_clip_x();
        let scan_row = || {
            let mut hits = Vec::new();
            let mut history_offset = None;
            let mut x = side_clip_x;
            while x < side_clip_x + w.get_tab_clip_width() {
                let target = ctrl.drop_target_at(x, row_y);
                if !target.is_empty() {
                    if target == "history" && history_offset.is_none() {
                        history_offset = Some(x - side_clip_x);
                    }
                    if !hits.contains(&target) {
                        hits.push(target);
                    }
                }
                x += 1.0;
            }
            (hits, history_offset)
        };
        let (mut hits, side_history_offset) = scan_row();
        let mut scrolled = false;
        if hits.is_empty() {
            // In the narrowest column the leading pills can push All past the clip edge until
            // the row auto-scrolls.
            let scroll_x = side_clip_x + w.get_tab_clip_width() - 8.0;
            for _ in 0..16 {
                w.invoke_scroll_drop_targets(scroll_x, row_y);
            }
            surface.present(w.window()).expect("present scrolled tab row");
            hits = scan_row().0;
            scrolled = true;
        }
        assert_eq!(hits.first().map(String::as_str), Some("history"), "{edge:?} {hits:?}");
        if !scrolled {
            let side_history_offset =
                side_history_offset.expect("All (history) pill found on side edge");
            assert!(
                side_history_offset + 50.0 < top_history_offset,
                "icon-only Quick Send on {edge:?} must free >50px (side={side_history_offset}, top={top_history_offset})"
            );
        }
        ctrl.set_mode(ShelfMode::Normal);

        // Two pill rows: type filters, Quick Send and Favorites on top with "+" at the right
        // end; All and the collections (the scrolling row) below.
        surface.present(w.window()).expect("present normal mode");
        let row_h = w.get_tab_row_height();
        let fav_y = w.get_fav_pill_window_y();
        assert!(fav_y + row_h <= w.get_tab_row_y(), "{edge:?}: Favorites above the collections row");
        assert!(w.get_add_input_pinned(), "{edge:?}: + pinned");
        let plus_right = w.get_add_pill_x() + w.get_add_pill_width();
        let clip_right = w.get_tab_clip_x() + w.get_tab_clip_width();
        assert!((plus_right - clip_right).abs() < 0.5, "{edge:?}: + at the right end ({plus_right} vs {clip_right})");
        assert_eq!(w.get_tab_pinned_cover(), 0.0, "{edge:?}: nothing covers the collections row");
        // A card dragged onto Favorites (upper row) stars it; the row below is not Favorites.
        let card = w.get_visible_cards().iter().find(|c| !c.favorite).expect("an unstarred card");
        let id = cloudwind_shelf_core::ItemId(card.id.to_string());
        ctrl.set_dragged_card_for_test(Some(&id));
        let fav_x = w.get_fav_pill_window_x() + w.get_fav_pill_width() / 2.0;
        assert_eq!(ctrl.card_drop_tab_at(fav_x, fav_y + row_h / 2.0).as_deref(), Some("favorites"), "{edge:?}");
        assert_ne!(ctrl.card_drop_tab_at(fav_x, w.get_tab_row_y() + 4.0).as_deref(), Some("favorites"), "{edge:?}");
        ctrl.set_dragged_card_for_test(None);
    }

    // 4. Card sizes (Small / Medium / Default / Large) visibly scale column width, card width,
    // card height and canvas width on left/right edges, keeping near-square card proportions and
    // working drag-mode hit-testing at every size.
    for edge in [ShelfEdge::Left, ShelfEdge::Right] {
        mount(&ctrl, &surface, edge, (1920.0, 1032.0));
        let mut dims = Vec::new();
        for size in [
            CardSize::Small,
            CardSize::Medium,
            CardSize::Default,
            CardSize::Large,
        ] {
            ctrl.set_card_size(size);
            w.window().set_size(LogicalSize::new(
                w.get_shelf_canvas_width(),
                w.get_shelf_canvas_height(),
            ));
            surface.present(w.window()).expect("present resized column");
            let side = w.get_side_width();
            let cw = w.get_card_width();
            let ch = w.get_card_height();
            let canvas_w = w.get_shelf_canvas_width();
            assert_eq!(cw, side - 24.0);
            assert_eq!(canvas_w, side + 16.0);
            let ratio = cw / ch;
            assert!(
                (1.2..=1.55).contains(&ratio),
                "{edge:?} {size:?} card ratio {ratio:.2} ({cw} x {ch}) should stay close to top/bottom"
            );
            dims.push((side, cw, ch, canvas_w));

            // Drag mode stays valid even in the narrowest Small column.
            ctrl.set_mode(ShelfMode::Drag);
            surface.present(w.window()).expect("present column drag mode");
            let left = if edge == ShelfEdge::Left { 0.0 } else { canvas_w - side };
            let top = (w.get_shelf_canvas_height() - w.get_side_length()) / 2.0;
            let bottom = top + w.get_side_length();
            let center = left + side / 2.0;
            assert_eq!(ctrl.drop_target_at(center, (top + bottom) / 2.0), "history");
            assert_eq!(ctrl.drop_target_at(center, bottom - 12.0 - 58.0), "quick-send");
            ctrl.set_mode(ShelfMode::Normal);
        }
        for pair in dims.windows(2) {
            assert!(pair[0].0 < pair[1].0, "side width scales: {dims:?}");
            assert!(pair[0].1 < pair[1].1, "card width scales: {dims:?}");
            assert!(pair[0].2 < pair[1].2, "card height scales: {dims:?}");
            assert!(pair[0].3 < pair[1].3, "canvas width scales: {dims:?}");
        }
    }

    // 5. One card footprint per size on every edge: top/bottom cards are exactly the side
    // cards (CardMetrics), the row shelf is 110 px of chrome plus one card, and drag mode's
    // drop zone and Quick Send box stay inside the body at every size.
    const SIZES: [(CardSize, f32, f32); 4] = [
        (CardSize::Small, 156.0, 112.0),
        (CardSize::Medium, 172.0, 122.0),
        (CardSize::Default, 188.0, 132.0),
        (CardSize::Large, 228.0, 164.0),
    ];
    for edge in EDGES {
        mount(&ctrl, &surface, edge, (1920.0, 1032.0));
        for (size, card_w, card_h) in SIZES {
            ctrl.set_card_size(size);
            w.window().set_size(LogicalSize::new(
                w.get_shelf_canvas_width(),
                w.get_shelf_canvas_height(),
            ));
            surface.present(w.window()).expect("present resized shelf");
            assert_eq!(
                (w.get_card_width(), w.get_card_height()),
                (card_w, card_h),
                "{edge:?} {size:?} card footprint"
            );
            if edge.is_vertical() {
                assert_eq!(w.get_side_width(), card_w + 24.0, "{edge:?} {size:?} column");
                continue;
            }
            let shelf_h = w.get_shelf_height();
            assert_eq!(shelf_h, 110.0 + card_h, "{edge:?} {size:?} shelf height");
            assert_eq!(w.get_shelf_canvas_height(), shelf_h + 16.0);

            ctrl.set_mode(ShelfMode::Drag);
            surface.present(w.window()).expect("present row drag mode");
            let canvas_w = w.get_shelf_canvas_width();
            let canvas_h = w.get_shelf_canvas_height();
            let body_left = (canvas_w - w.get_shelf_width()) / 2.0;
            let body_right = body_left + w.get_shelf_width();
            let (body_top, body_bottom) = if edge == ShelfEdge::Top {
                (0.0, shelf_h)
            } else {
                (canvas_h - shelf_h, canvas_h)
            };
            let below_tabs = w.get_tab_row_y() + w.get_tab_row_height();
            let mut boxes: Vec<(&str, [f32; 4])> = vec![
                ("history", [f32::MAX, f32::MAX, f32::MIN, f32::MIN]),
                ("quick-send", [f32::MAX, f32::MAX, f32::MIN, f32::MIN]),
            ];
            let mut y = below_tabs;
            while y < canvas_h {
                let mut x = 0.0;
                while x < canvas_w {
                    let target = ctrl.drop_target_at(x, y);
                    if let Some((_, b)) = boxes.iter_mut().find(|(id, _)| *id == target) {
                        b[0] = b[0].min(x);
                        b[1] = b[1].min(y);
                        b[2] = b[2].max(x);
                        b[3] = b[3].max(y);
                    }
                    x += 4.0;
                }
                y += 3.0;
            }
            for (id, [x0, y0, x1, y1]) in &boxes {
                assert!(x0 <= x1, "{edge:?} {size:?}: no {id} target in drag mode");
                assert!(
                    *x0 >= body_left && *x1 <= body_right && *y0 >= body_top && *y1 <= body_bottom,
                    "{edge:?} {size:?}: {id} target ({x0},{y0})-({x1},{y1}) leaves the body \
                     ({body_left},{body_top})-({body_right},{body_bottom})"
                );
            }
            let history = boxes[0].1;
            let quick_send = boxes[1].1;
            assert_eq!(
                (quick_send[1], quick_send[3]),
                (history[1], history[3]),
                "{edge:?} {size:?}: Quick Send should match the history drop zone vertically"
            );
            let quick_width = quick_send[2] - quick_send[0];
            let quick_height = quick_send[3] - quick_send[1];
            // The hit test samples every 4 px horizontally and 3 px vertically.
            assert!(
                (quick_width - quick_height).abs() <= 7.0,
                "{edge:?} {size:?}: Quick Send should be square, sampled {quick_width} × {quick_height}"
            );
            ctrl.set_mode(ShelfMode::Normal);
        }
    }

    // 6. SendStatusPill sizes to its text up to max width (210 px on row mounts, capped to the
    // column on side mounts), grows leftward from its right edge, and keeps its close X pinned
    // and clickable at the same coordinates regardless of text length on every edge.
    ctrl.set_card_size(CardSize::Default);
    let sending = SendProgress {
        state: SendState::Sending,
        bytes_sent: 1_000,
        bytes_total: 4_000,
        items_done: 0,
        items_total: 1,
    };
    let failed = SendProgress {
        state: SendState::Failed("connection refused".into()),
        bytes_sent: 0,
        bytes_total: 4_000,
        items_done: 0,
        items_total: 1,
    };
    let long_alias = "Living Room Samsung Galaxy S24 Ultra (Work Profile)";
    for edge in EDGES {
        mount(&ctrl, &surface, edge, (1920.0, 1032.0));
        let max_w = if edge.is_vertical() {
            (w.get_side_width() - 24.0).clamp(120.0, 210.0)
        } else {
            210.0
        };

        // Short closable pill ("Sending…").
        ctrl.set_send_progress("", Some(&sending));
        surface.present(w.window()).expect("present short pill");
        let short_x = w.get_send_pill_x();
        let short_y = w.get_send_pill_y();
        let short_w = w.get_send_pill_width();
        let short_h = w.get_send_pill_height();
        let short_right = short_x + short_w;
        assert!(
            short_w > 40.0 && short_w < max_w - 20.0,
            "{edge:?}: short pill width {short_w} should shrink below max {max_w}"
        );

        // Longer closable pill ("Sending to Pixel 8…"): wider than short, same right edge.
        ctrl.set_send_progress("Pixel 8", Some(&sending));
        surface.present(w.window()).expect("present medium pill");
        let mid_x = w.get_send_pill_x();
        let mid_w = w.get_send_pill_width();
        let mid_right = mid_x + mid_w;
        assert!(
            mid_w > short_w && mid_w <= max_w,
            "{edge:?}: medium pill width {mid_w} should grow past {short_w} (max {max_w})"
        );
        assert!(
            (mid_right - short_right).abs() < 1.0,
            "{edge:?}: pill must grow leftward (right {short_right} -> {mid_right})"
        );
        assert!(mid_x < short_x, "{edge:?}: left edge moves left ({short_x} -> {mid_x})");

        // Overflowing error pill: clamps at max_w, right edge still identical.
        ctrl.set_send_progress(long_alias, Some(&failed));
        surface.present(w.window()).expect("present long pill");
        let long_x = w.get_send_pill_x();
        let long_w = w.get_send_pill_width();
        let long_right = long_x + long_w;
        assert!(
            (long_w - max_w).abs() < 1.0,
            "{edge:?}: overflowing pill width {long_w} must clamp at max {max_w}"
        );
        assert!(
            (long_right - short_right).abs() < 1.0,
            "{edge:?}: overflowing pill right edge {long_right} must match {short_right}"
        );

        // Close X sits pinned 4 px from the pill's right edge (18 px button -> center at right - 13).
        // Clicking that same coordinate dismisses both the long error pill and a short pill.
        let close_pos = LogicalPosition::new(short_right - 13.0, short_y + short_h / 2.0);
        w.window().dispatch_event(WindowEvent::PointerMoved { position: close_pos });
        w.window().dispatch_event(WindowEvent::PointerPressed {
            position: close_pos,
            button: PointerEventButton::Left,
        });
        w.window().dispatch_event(WindowEvent::PointerReleased {
            position: close_pos,
            button: PointerEventButton::Left,
        });
        assert!(
            !w.get_send_status().active,
            "{edge:?}: clicking pinned close X at {close_pos:?} must dismiss long pill"
        );

        ctrl.set_send_progress("", Some(&failed));
        surface.present(w.window()).expect("present short error pill");
        w.window().dispatch_event(WindowEvent::PointerMoved { position: close_pos });
        w.window().dispatch_event(WindowEvent::PointerPressed {
            position: close_pos,
            button: PointerEventButton::Left,
        });
        w.window().dispatch_event(WindowEvent::PointerReleased {
            position: close_pos,
            button: PointerEventButton::Left,
        });
        assert!(
            !w.get_send_status().active,
            "{edge:?}: clicking same close X at {close_pos:?} must dismiss short pill"
        );
    }

    ctrl.set_card_size(CardSize::Default);

    // 7. Floating style on all 4 edges: canvas grows by `near-offset` along depth, hover keep-open
    // bounds include the floating gap so moving across the gap never closes the shelf, and drag
    // drop targets shift cleanly with the floating panel.
    for edge in EDGES {
        mount(&ctrl, &surface, edge, (1920.0, 1032.0));
        ctrl.set_shelf_style(false, 0.0);
        let docked_w = w.get_shelf_canvas_width();
        let docked_h = w.get_shelf_canvas_height();
        let docked_hover_w = w.get_hover_width();
        let docked_hover_h = w.get_hover_height();

        ctrl.set_shelf_style(true, 12.0);
        w.window().set_size(LogicalSize::new(
            w.get_shelf_canvas_width(),
            w.get_shelf_canvas_height(),
        ));
        surface.present(w.window()).expect("present floating shelf");
        assert_eq!(w.get_near_offset(), 12.0);
        if edge.is_vertical() {
            assert_eq!(w.get_shelf_canvas_width(), docked_w + 12.0, "{edge:?} floating canvas w");
            assert_eq!(w.get_shelf_canvas_height(), docked_h, "{edge:?} floating canvas h");
            assert!(
                (w.get_hover_width() - (docked_hover_w + 12.0)).abs() < 0.5,
                "{edge:?} floating hover width must bridge the 12px gap"
            );
        } else {
            assert_eq!(w.get_shelf_canvas_width(), docked_w, "{edge:?} floating canvas w");
            assert_eq!(w.get_shelf_canvas_height(), docked_h + 12.0, "{edge:?} floating canvas h");
            assert!(
                (w.get_hover_height() - (docked_hover_h + 12.0)).abs() < 0.5,
                "{edge:?} floating hover height must bridge the 12px gap"
            );
        }
        // Wayland floating (edge_gap == 0.0) reserves a symmetric 16px shadow gutter.
        ctrl.set_shelf_style(true, 0.0);
        assert_eq!(w.get_near_offset(), 16.0);
        ctrl.set_shelf_style(false, 0.0);
    }

    // 8. Five shelf size tiers (XS .. XL) scale monotonically on 1080p and clamp cleanly to fit
    // inside a 1366x768 laptop work area (1366x728 at 100%, 910.67x480 at 150%) in both docked
    // and floating styles.
    let all_tiers = [
        ShelfSize::ExtraSmall,
        ShelfSize::Small,
        ShelfSize::Medium,
        ShelfSize::Large,
        ShelfSize::ExtraLarge,
    ];
    mount(&ctrl, &surface, ShelfEdge::Top, (1920.0, 1032.0));
    ctrl.set_mode(ShelfMode::Drag); // ensures shelf-width reaches tier max width
    let mut row_dims = Vec::new();
    for tier in all_tiers {
        ctrl.set_shelf_size(tier);
        row_dims.push((w.get_shelf_width(), w.get_shelf_height()));
    }
    ctrl.set_mode(ShelfMode::Normal);
    for pair in row_dims.windows(2) {
        assert!(pair[0].0 < pair[1].0, "row tier widths must strictly increase: {row_dims:?}");
        assert!(pair[0].1 < pair[1].1, "row tier heights must strictly increase: {row_dims:?}");
    }
    // Medium matches exact historical dimensions.
    assert_eq!(row_dims[2], (920.0, 242.0));

    mount(&ctrl, &surface, ShelfEdge::Left, (1920.0, 1032.0));
    let mut side_widths = Vec::new();
    for tier in all_tiers {
        ctrl.set_shelf_size(tier);
        side_widths.push(w.get_side_width());
    }
    for pair in side_widths.windows(2) {
        assert!(pair[0] < pair[1], "side tier widths must strictly increase: {side_widths:?}");
    }
    assert_eq!(side_widths[2], 212.0);

    for work in [(1366.0, 728.0), (910.67, 480.0)] {
        for floating in [false, true] {
            ctrl.set_shelf_style(floating, if floating { 12.0 } else { 0.0 });
            for edge in EDGES {
                for tier in all_tiers {
                    ctrl.set_shelf_size(tier);
                    mount(&ctrl, &surface, edge, work);
                    let (cw, ch) = (w.get_shelf_canvas_width(), w.get_shelf_canvas_height());
                    assert!(
                        cw <= work.0 + 0.5 && ch <= work.1 + 0.5,
                        "tier={tier:?} floating={floating} {edge:?} canvas {cw}x{ch} exceeds {work:?}"
                    );
                }
            }
        }
    }
    ctrl.set_shelf_style(false, 0.0);
    ctrl.set_shelf_size(ShelfSize::Medium);

    // 9. StatusNotch supports light mode and floating gap cleanly on every edge.
    let notch = StatusNotch::new().expect("create StatusNotch");
    for edge in EDGES {
        configure_status_notch(&notch, StatusNotice::Received, "Pixel 8", edge, true);
        configure_status_notch_appearance(&notch, ThemeMode::Light, false, 0.0);
        let dw = notch.get_canvas_width();
        let dh = notch.get_canvas_height();
        configure_status_notch_appearance(&notch, ThemeMode::Light, true, 12.0);
        if edge.is_vertical() {
            assert_eq!(notch.get_canvas_width(), dw + 12.0);
            assert_eq!(notch.get_canvas_height(), dh);
        } else {
            assert_eq!(notch.get_canvas_width(), dw);
            assert_eq!(notch.get_canvas_height(), dh + 12.0);
        }
    }
}

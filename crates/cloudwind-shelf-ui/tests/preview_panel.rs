//! The preview panel: a click opens it, another card switches it, the same card or Esc closes
//! it, cards without a preview only select, Space toggles it, and hiding the shelf (or turning
//! previews off) frees the raster and the extra canvas. Images decode at panel size, never at
//! their full resolution. Runs on Slint's headless software renderer with inline loading.

use std::{
    fs::File,
    io::BufWriter,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use cloudwind_shelf_core::{
    fake::{FakeShelfApi, FakeStore},
    sqlite::{SqliteStore, DB_FILE_NAME, SHELF_DIR_NAME},
    ItemStore, Lane, NewItem, Origin, Payload, ShelfApi,
};
use cloudwind_shelf_ui::{
    preview::{CLOSE_MS, MAX_PREVIEW_CHARS, OPEN_MS},
    slint::{
        self,
        platform::{software_renderer::MinimalSoftwareWindow, Key, Platform, WindowAdapter, WindowEvent},
        ComponentHandle, LogicalPosition, LogicalSize, Model,
    },
    ShelfController, ShelfWindow,
};

const NOW: u64 = 1_800_000_000;

fn ensure_headless_platform() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = slint::platform::set_platform(Box::new(Headless));
    });
}

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(
            slint::platform::software_renderer::RepaintBufferType::NewBuffer,
        ))
    }
}

fn write_png(path: &Path, w: u32, h: u32) {
    let mut enc = png::Encoder::new(BufWriter::new(File::create(path).unwrap()), w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let row: Vec<u8> = (0..w).flat_map(|x| [(x % 251) as u8, 90, 160, 255]).collect();
    let mut writer = enc.write_header().unwrap().into_stream_writer().unwrap();
    use std::io::Write;
    for _ in 0..h {
        writer.write_all(&row).unwrap();
    }
    writer.finish().unwrap();
}

fn file_item(path: &Path, mime: &str, at: u64) -> NewItem {
    let size = std::fs::metadata(path).unwrap().len();
    NewItem::from_file(Lane::Clipboard, path.to_path_buf(), size, mime, None, Origin::pc(None), at)
}

fn text_item(text: &str, at: u64) -> NewItem {
    NewItem::from_text(Lane::Clipboard, text, Origin::pc(None), at)
}

fn scratch_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("cloudwind-preview-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn fit(ctrl: &ShelfController) {
    let ui = ctrl.window();
    ui.window().set_size(LogicalSize::new(
        ui.get_shelf_canvas_width(),
        ui.get_shelf_canvas_height(),
    ));
}

#[test]
fn preview_panel_state_machine() {
    ensure_headless_platform();
    let dir = scratch_dir();
    let big = dir.join("photo-4k.png");
    write_png(&big, 3840, 2160);
    let tall = dir.join("portrait.png");
    write_png(&tall, 600, 1800);
    let pdf = dir.join("report.pdf");
    std::fs::write(&pdf, b"%PDF-1.4 not really").unwrap();

    let store = Arc::new(FakeStore::new());
    // Newest first: index 0 = 4K image, 1 = portrait, 2 = text, 3 = colour, 4 = SVG, 5 = PDF,
    // 6 = link.
    let items = [
        file_item(&big, "image/png", NOW - 1),
        file_item(&tall, "image/png", NOW - 2),
        text_item("Line one\nLine two\nLine three", NOW - 3),
        text_item("#C19AFA", NOW - 4),
        text_item(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M4 4h16v16H4z" fill="black"/></svg>"#,
            NOW - 5,
        ),
        file_item(&pdf, "application/pdf", NOW - 6),
        text_item("https://example.com/page", NOW - 7),
    ];
    for item in items {
        store.insert(item).unwrap();
    }
    // 7 = link with a page preview (1200 x 630 og:image) and a description, 8 = link with only a
    // favicon.
    let og = dir.join("link-og.png");
    write_png(&og, 1200, 630);
    let favicon = dir.join("link-favicon.png");
    write_png(&favicon, 64, 64);
    use cloudwind_shelf_core::LinkImageKind;
    let og_description = "A soft gradient landscape print. Second sentence that is long enough to wrap onto a second line in the panel, and then a lot more words that must be clamped away.";
    for (url, image, title, description, image_kind, at) in [
        ("https://dribbble.com/shots/1-hills", &og, "Rolling hills poster", Some(og_description), LinkImageKind::Preview, NOW - 8),
        ("https://docs.rs/slint/latest/slint/", &favicon, "slint - Rust", None, LinkImageKind::Favicon, NOW - 9),
    ] {
        let it = store.insert(text_item(url, at)).unwrap();
        store
            .set_link_meta(
                &it.id,
                Some(cloudwind_shelf_core::LinkMeta {
                    title: Some(title.into()),
                    description: description.map(str::to_owned),
                    image: Some(image.clone()),
                    image_kind,
                    fetched_at: NOW,
                    ..cloudwind_shelf_core::LinkMeta::default()
                }),
            )
            .unwrap();
    }
    let api = Arc::new(FakeShelfApi::with_store(store, vec![]));
    let ctrl = ShelfController::attach_deterministic(
        ShelfWindow::new().expect("window"),
        api.clone() as Arc<dyn ShelfApi>,
        NOW,
    );
    ctrl.set_reduced_motion(true);
    ctrl.set_preview_double_click_interval(Duration::ZERO);
    ctrl.select_tab("history");
    fit(&ctrl);
    ctrl.window().show().unwrap();
    let w = ctrl.window();
    let base_height = w.get_shelf_canvas_height();
    assert_eq!(w.get_total_card_count(), 9);

    // Click the 4K image: open, decoded at panel size, canvas grows by the reserve.
    ctrl.preview_card(0);
    assert!(ctrl.preview_open());
    let preview = w.get_preview();
    assert!(preview.active);
    assert_eq!(preview.kind.as_str(), "image");
    assert!(preview.can_copy && preview.can_open && preview.can_reveal);
    assert_eq!(preview.dims_text.as_str(), "3840 × 2160");
    assert!(preview.has_image);
    let size = preview.image.size();
    let panel_w = w.get_preview_panel_width();
    let body_w = (panel_w - 32.0).ceil() as u32;
    assert!(size.width <= body_w, "decoded {size:?} wider than the {body_w} px body");
    assert!(size.width >= body_w - 2, "decoded at panel size, not a small thumbnail: {size:?}");
    assert_eq!(ctrl.preview_held_bytes(), (size.width * size.height * 4) as usize);
    assert!(
        ctrl.preview_held_bytes() < 3840 * 2160 * 4 / 10,
        "far below the full-resolution raster"
    );
    let reserve = ctrl.preview_reserve();
    assert!(reserve > 0.0);
    assert_eq!(w.get_shelf_canvas_height(), base_height + reserve);
    assert!(w.get_hover_height() > w.get_visible_notch_height());
    // Landscape 16:9 on a ~900 px panel: the body follows the aspect ratio.
    let landscape_h = w.get_preview_panel_height();

    let image_point = slint::LogicalPosition::new(
        w.get_shelf_canvas_width() / 2.0,
        w.get_shelf_depth() + 8.0 + landscape_h / 2.0,
    );
    w.window().dispatch_event(WindowEvent::PointerScrolled {
        position: image_point,
        delta_x: 0.0,
        delta_y: 60.0,
    });
    let sharpened = w.get_preview().image.size();
    assert!(sharpened.width > size.width);
    assert!(sharpened.width.max(sharpened.height) <= 2560);
    assert!(sharpened.width <= 3840 && sharpened.height <= 2160);
    assert_eq!(ctrl.preview_held_bytes(), (sharpened.width * sharpened.height * 4) as usize);

    // Zooming back out to 1x restores the crisp 1:1 panel-size raster (no nearest-neighbor blur).
    w.window().dispatch_event(WindowEvent::PointerScrolled {
        position: image_point,
        delta_x: 0.0,
        delta_y: -120.0,
    });
    let restored = w.get_preview().image.size();
    assert_eq!(restored, size, "zooming back to 1x must restore the exact 1:1 panel raster");
    assert_eq!(ctrl.preview_held_bytes(), (restored.width * restored.height * 4) as usize);

    // Entering Edit mode from a zoomed preview re-decodes down to the shorter Edit media box
    // instead of keeping the oversized zoomed raster in memory.
    w.window().dispatch_event(WindowEvent::PointerScrolled {
        position: image_point,
        delta_x: 0.0,
        delta_y: 120.0,
    });
    let zoomed_before_edit = w.get_preview().image.size();
    assert!(zoomed_before_edit.width > size.width);
    w.invoke_preview_edit(true);
    let edit_img = w.get_preview().image.size();
    assert!(
        edit_img.width < zoomed_before_edit.width && edit_img.height <= size.height,
        "edit mode must re-decode oversized zoomed raster to fit Edit box: {edit_img:?} vs {zoomed_before_edit:?}"
    );
    assert_eq!(ctrl.preview_held_bytes(), (edit_img.width * edit_img.height * 4) as usize);
    w.invoke_preview_edit_cancel();

    // Another card switches: one raster, portrait clamped cleanly inside work area.
    ctrl.preview_card(1);
    assert_eq!(ctrl.preview_item().unwrap(), api.store().list(&cloudwind_shelf_core::Query::All, 2, 0)[1].id);
    let portrait_h = w.get_preview_panel_height();
    assert!(portrait_h >= landscape_h, "portrait {portrait_h} vs landscape {landscape_h}");
    let held = ctrl.preview_held_bytes();
    let img = w.get_preview().image.size();
    assert_eq!(held, (img.width * img.height * 4) as usize, "only the shown raster is held");
    assert!(w.get_shelf_canvas_height() <= w.get_work_depth());

    // Clicking the previewed card again closes and frees.
    ctrl.preview_card(1);
    assert!(!ctrl.preview_open());
    assert!(ctrl.preview_closed());
    assert_eq!(ctrl.preview_held_bytes(), 0);
    assert_eq!(ctrl.preview_reserve(), 0.0);
    assert_eq!(w.get_shelf_canvas_height(), base_height);
    assert!(!w.get_preview().active);

    // Text, colour and SVG previews.
    ctrl.preview_card(2);
    let p = w.get_preview();
    assert_eq!(p.kind.as_str(), "text");
    assert!(p.can_copy && !p.can_open);
    assert!(p.body_text.contains("Line two"));
    assert_eq!(p.dims_text.as_str(), "3 lines");
    assert_eq!(ctrl.preview_held_bytes(), 0, "text holds no raster");
    ctrl.preview_card(3);
    let p = w.get_preview();
    assert_eq!(p.kind.as_str(), "color");
    assert!(p.can_copy && !p.can_open);
    let rows: Vec<(String, String)> = slint::Model::iter(&p.color_rows)
        .map(|r| (r.label.to_string(), r.value.to_string()))
        .collect();
    assert_eq!(
        rows,
        [
            ("HEX".to_owned(), "#C19AFA".to_owned()),
            ("RGB".to_owned(), "193, 154, 250".to_owned()),
            ("HSL".to_owned(), "264°, 91%, 79%".to_owned()),
        ]
    );
    ctrl.preview_card(4);
    let p = w.get_preview();
    assert_eq!(p.kind.as_str(), "svg");
    assert!(p.can_copy && !p.can_open, "copied SVG has no file to open");
    assert!(p.has_image, "SVG rasterized");
    assert!(p.body_text.starts_with("<svg"));

    // A PDF file previews as a compact Figma Quick Look File identity card.
    ctrl.preview_card(5);
    assert!(ctrl.preview_open());
    let p = w.get_preview();
    assert_eq!(p.kind.as_str(), "file");
    assert_eq!(p.type_label.as_str(), "File");
    assert_eq!(p.file_ext.as_str(), "PDF");
    assert_eq!(w.get_focused_card_index(), 5);

    // A link without fetched metadata: the compact view (globe, host, URL).
    ctrl.preview_card(6);
    assert!(ctrl.preview_open());
    let p = w.get_preview();
    assert_eq!(p.kind.as_str(), "link");
    assert!(!p.link_thumb && !p.has_image);
    assert_eq!(p.title.as_str(), "example.com");
    assert_eq!(p.link_url.as_str(), "https://example.com/page");
    assert!(p.can_copy && p.can_open && !p.can_reveal);
    let compact_h = w.get_preview_panel_height();

    // A link with a page preview: decoded to fit the link thumbnail box, title, two description lines.
    ctrl.preview_card(7);
    let p = w.get_preview();
    assert_eq!(p.kind.as_str(), "link");
    assert!(p.link_thumb && p.has_image);
    assert!(p.can_open);
    assert_eq!(p.title.as_str(), "Rolling hills poster");
    assert_eq!(p.link_host.as_str(), "dribbble.com");
    assert_eq!(p.link_desc_lines, 2);
    let img = p.image.size();
    let link_body_w = (w.get_preview_panel_width() - 32.0).ceil() as u32;
    assert!(img.width <= link_body_w && img.height <= 222, "bounded thumbnail decode: {img:?}");
    assert!(w.get_preview_panel_height() > compact_h + 180.0);

    // Non-preview link with a favicon: compact view, shows small site favicon beside domain.
    ctrl.preview_card(8);
    let p = w.get_preview();
    assert!(!p.link_thumb, "favicon is not shown big");
    assert!(p.can_open);
    assert!(!p.has_image, "favicon does not occupy the big preview image slot");
    assert!(p.has_link_favicon, "favicon is decoded for the domain row");
    assert!(p.link_favicon.size().width > 0 && p.link_favicon.size().width <= 64);
    assert_eq!(p.link_desc_lines, 0);
    assert_eq!(w.get_preview_panel_height(), compact_h);
    ctrl.preview_card(8);
    assert!(!ctrl.preview_open());
    assert_eq!(ctrl.preview_held_bytes(), 0, "closing frees favicon raster too");

    // Space toggles the clicked (selected) card's preview. A plain click only selects.
    ctrl.click_card(5);
    assert!(!ctrl.preview_open(), "a click never opens the preview");
    w.invoke_key_preview_toggle();
    assert!(ctrl.preview_open(), "PDF opens the Figma File Quick Look preview");
    w.invoke_key_preview_toggle();
    assert!(!ctrl.preview_open());
    ctrl.click_card(3);
    assert!(!ctrl.preview_open(), "a click never opens the preview");
    assert_eq!(w.get_focused_card_index(), 3);
    w.invoke_key_preview_toggle();
    assert!(ctrl.preview_open());
    assert_eq!(
        ctrl.preview_item().unwrap(),
        api.store().list(&cloudwind_shelf_core::Query::All, 4, 0)[3].id
    );
    // An open preview follows a plain click to another card, as it follows the arrows.
    ctrl.click_card(2);
    assert_eq!(
        ctrl.preview_item().unwrap(),
        api.store().list(&cloudwind_shelf_core::Query::All, 3, 0)[2].id
    );
    ctrl.click_card(3);
    w.invoke_key_preview_toggle();
    assert!(!ctrl.preview_open());

    // Esc closes the preview first, then would close the shelf.
    ctrl.preview_card(0);
    w.invoke_focus_cards();
    w.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Escape.into(),
    });
    assert!(!ctrl.preview_open(), "Esc closed the preview");
    assert!(w.window().is_visible(), "and not the shelf");

    // Keyboard focus moves follow an open preview.
    ctrl.preview_card(0);
    w.invoke_key_navigate(1);
    assert_eq!(
        ctrl.preview_item().unwrap(),
        api.store().list(&cloudwind_shelf_core::Query::All, 2, 0)[1].id
    );

    // The shelf takes over a panel close in progress. Its frame and canvas stay
    // unchanged through the fade, even if the preview's own close time elapses.
    let held = ctrl.preview_held_bytes();
    let reserve = ctrl.preview_reserve();
    ctrl.set_reduced_motion(false);
    ctrl.close_preview();
    ctrl.step_preview(Duration::from_millis(16));
    let reveal = w.get_preview_reveal();
    assert!(ctrl.begin_hide());
    w.set_notch_opacity(0.5);
    assert!(!ctrl.step_preview(Duration::from_millis(CLOSE_MS as u64)));
    assert_eq!(w.get_preview_reveal(), reveal);
    assert_eq!(ctrl.preview_held_bytes(), held);
    assert_eq!(ctrl.preview_reserve(), reserve);

    // Finishing the hide frees everything, and showing again starts empty.
    ctrl.suspend();
    assert!(!ctrl.preview_open());
    assert_eq!(ctrl.preview_held_bytes(), 0);
    assert_eq!(ctrl.preview_reserve(), 0.0);
    assert!(!w.get_preview().has_image);
    assert_eq!(w.get_preview_reserve(), 0.0);
    w.set_notch_opacity(1.0);
    ctrl.set_reduced_motion(true);
    ctrl.resume();
    assert!(!w.get_preview().active);

    // Turning previews off closes an open one and makes clicks select only.
    ctrl.preview_card(0);
    assert!(ctrl.preview_open());
    ctrl.set_previews_enabled(false);
    assert!(!ctrl.preview_open());
    assert_eq!(ctrl.preview_held_bytes(), 0);
    ctrl.preview_card(0);
    assert!(!ctrl.preview_open());
    ctrl.set_previews_enabled(true);

    // With motion: the panel slides out, the switch cross-fades, and close frees only once
    // it has slid away.
    ctrl.set_reduced_motion(false);
    ctrl.preview_card(0);
    assert!(ctrl.step_preview(Duration::from_millis(16)));
    let mid = w.get_preview_reveal();
    assert!(mid > 0.0 && mid < 1.0, "mid-open reveal {mid}");
    while ctrl.step_preview(Duration::from_millis(16)) {}
    assert_eq!(w.get_preview_reveal(), 1.0);
    assert_eq!(w.get_preview_content(), 1.0);
    ctrl.preview_card(1);
    ctrl.step_preview(Duration::from_millis(30));
    assert!(w.get_preview_content() < 1.0, "old body fading out");
    while ctrl.step_preview(Duration::from_millis(16)) {}
    assert_eq!(w.get_preview_content(), 1.0);
    ctrl.close_preview();
    ctrl.step_preview(Duration::from_millis((CLOSE_MS / 2.0) as u64));
    assert!(ctrl.preview_held_bytes() > 0, "content stays while sliding away");
    assert!(w.get_preview_reserve() > 0.0);
    ctrl.step_preview(Duration::from_millis(CLOSE_MS as u64));
    assert!(ctrl.preview_closed());
    assert_eq!(ctrl.preview_held_bytes(), 0);
    assert_eq!(w.get_preview_reserve(), 0.0);
    let _ = OPEN_MS;

    // A double-click on a card never opens an external app, copies, or hides the shelf,
    // and its second rapid click does not toggle the preview back off.
    let picked = Rc::new(std::cell::Cell::new(0usize));
    {
        let picked = picked.clone();
        w.on_item_picked(move || picked.set(picked.get() + 1));
    }
    ctrl.set_reduced_motion(true);
    ctrl.set_preview_double_click_interval(Duration::from_secs(5));
    let calls_before = api.calls().len();
    ctrl.preview_card(2);
    ctrl.preview_card(2);
    assert!(ctrl.preview_open(), "second click of a double-click is ignored");
    assert_eq!(api.calls().len(), calls_before, "double-click must not copy or open");
    assert_eq!(picked.get(), 0, "double-click must not pick/hide");

    // A real pointer double-click on the first card (4K image) selects on click 1 and copies
    // on click 2 via the Enter path (pick_from_keyboard = true), never opening preview or external app.
    ctrl.close_preview();
    ctrl.set_card_double_click_interval(Duration::from_secs(5));
    fit(&ctrl);
    let card0_point = slint::LogicalPosition::new(
        w.get_list_pad() + w.get_card_width() / 2.0,
        w.get_tab_row_y() + w.get_tab_row_height() + 20.0 + w.get_card_height() / 2.0,
    );
    w.window().dispatch_event(WindowEvent::PointerPressed {
        position: card0_point,
        button: slint::platform::PointerEventButton::Left,
    });
    w.window().dispatch_event(WindowEvent::PointerReleased {
        position: card0_point,
        button: slint::platform::PointerEventButton::Left,
    });
    assert!(!ctrl.preview_open(), "first click never opens the preview");
    assert_eq!(w.get_focused_card_index(), 0);
    assert_eq!(w.get_selected_count(), 1);
    assert_eq!(api.calls().len(), calls_before, "single click must not copy or open");
    assert_eq!(picked.get(), 0);

    w.window().dispatch_event(WindowEvent::PointerPressed {
        position: card0_point,
        button: slint::platform::PointerEventButton::Left,
    });
    w.window().dispatch_event(WindowEvent::PointerReleased {
        position: card0_point,
        button: slint::platform::PointerEventButton::Left,
    });
    assert!(!ctrl.preview_open(), "double-click never opens the preview");
    assert!(
        matches!(
            api.calls().last(),
            Some(cloudwind_shelf_core::fake::FakeCall::CopyToClipboard(_))
        ),
        "double-click copies the card rather than opening externally"
    );
    assert!(w.get_pick_from_keyboard(), "double-click uses the Enter auto-paste path");
    assert!(!w.get_pick_keep_open(), "double-click uses the Enter close path");
    assert_eq!(picked.get(), 1, "double-click picks once");
    assert!(!w.get_copied_card_id().is_empty(), "double-click flashes Copied feedback");
    ctrl.preview_card(0);
    assert!(ctrl.preview_open(), "the eye icon opens it");

    // The preview header's Open button and Enter still open/copy and pick as expected.
    w.invoke_preview_open();
    assert!(matches!(
        api.calls().last(),
        Some(cloudwind_shelf_core::fake::FakeCall::Open(_))
    ));
    assert_eq!(picked.get(), 2);
    w.invoke_key_enter();
    assert!(matches!(
        api.calls().last(),
        Some(cloudwind_shelf_core::fake::FakeCall::CopyToClipboard(_))
    ));
    assert_eq!(picked.get(), 3);

    // Hover and hotkey reveals use the same deferred search focus. Printable
    // keys reach the search query even before the notch exposes the input.
    ctrl.close_preview();
    w.set_notch_reveal(0.2);
    w.invoke_focus_cards();
    w.invoke_focus_search();
    w.window().dispatch_event(WindowEvent::KeyPressed { text: "a".into() });
    assert_eq!(w.get_search_query().as_str(), "a");
    w.set_notch_reveal(1.0);
    slint::platform::update_timers_and_animations();
    w.window().dispatch_event(WindowEvent::KeyPressed { text: "b".into() });
    assert_eq!(w.get_search_query().as_str(), "ab");

    // Dragging an unzoomed preview leaves it open and never dispatches a native drag.
    w.set_search_query("".into());
    w.invoke_search_changed("".into());
    ctrl.set_preview_double_click_interval(Duration::ZERO);
    ctrl.preview_card(0);
    fit(&ctrl);
    w.window().dispatch_event(WindowEvent::PointerPressed {
        position: image_point,
        button: slint::platform::PointerEventButton::Left,
    });
    w.window().dispatch_event(WindowEvent::PointerMoved {
        position: slint::LogicalPosition::new(image_point.x + 16.0, image_point.y),
    });
    w.window().dispatch_event(WindowEvent::PointerReleased {
        position: slint::LogicalPosition::new(image_point.x + 16.0, image_point.y),
        button: slint::platform::PointerEventButton::Left,
    });
    assert!(!ctrl.is_dragging());
    assert!(ctrl.preview_open());
    assert!(ctrl.preview_held_bytes() > 0);

    let _ = std::fs::remove_dir_all(&dir);
    preview_sqlite_large_html_full_fetch_rich_badge_and_preview_editing();
}

struct SqliteTestApi {
    store: Arc<dyn ItemStore>,
    inner: FakeShelfApi,
    plain_copies: std::sync::Mutex<Vec<cloudwind_shelf_core::ItemId>>,
}

impl SqliteTestApi {
    fn new(store: Arc<dyn ItemStore>) -> Self {
        Self {
            store,
            inner: FakeShelfApi::with_store(Arc::new(FakeStore::new()), vec![]),
            plain_copies: std::sync::Mutex::new(Vec::new()),
        }
    }
}

impl ShelfApi for SqliteTestApi {
    fn store(&self) -> Arc<dyn ItemStore> {
        Arc::clone(&self.store)
    }
    fn devices(&self) -> Vec<cloudwind_shelf_core::Device> {
        vec![]
    }
    fn subscribe_devices_with_wake(
        &self,
        wake: cloudwind_shelf_core::EventWake,
    ) -> std::sync::mpsc::Receiver<()> {
        self.inner.subscribe_devices_with_wake(wake)
    }
    fn send_to_device(
        &self,
        dev: &cloudwind_shelf_core::DeviceId,
        items: &[cloudwind_shelf_core::ItemId],
    ) -> cloudwind_shelf_core::Result<cloudwind_shelf_core::SendHandle> {
        self.inner.send_to_device(dev, items)
    }
    fn send_progress(&self, h: &cloudwind_shelf_core::SendHandle) -> cloudwind_shelf_core::SendProgress {
        self.inner.send_progress(h)
    }
    fn cancel_send(&self, h: &cloudwind_shelf_core::SendHandle) -> cloudwind_shelf_core::Result<()> {
        self.inner.cancel_send(h)
    }
    fn promote(&self, id: &cloudwind_shelf_core::ItemId) -> cloudwind_shelf_core::Result<()> {
        self.inner.promote(id)
    }
    fn delete(&self, id: &cloudwind_shelf_core::ItemId) -> cloudwind_shelf_core::Result<()> {
        self.store.delete(id)
    }
    fn copy_to_clipboard(&self, id: &cloudwind_shelf_core::ItemId) -> cloudwind_shelf_core::Result<()> {
        self.inner.copy_to_clipboard(id)
    }
    fn copy_as_plain_text(&self, id: &cloudwind_shelf_core::ItemId) -> cloudwind_shelf_core::Result<()> {
        self.plain_copies.lock().unwrap().push(id.clone());
        Ok(())
    }
    fn open(&self, id: &cloudwind_shelf_core::ItemId) -> cloudwind_shelf_core::Result<()> {
        self.inner.open(id)
    }
    fn reveal(&self, id: &cloudwind_shelf_core::ItemId) {
        self.inner.reveal(id)
    }
    fn settings(&self) -> cloudwind_shelf_core::ShelfSettings {
        self.inner.settings()
    }
}

fn preview_sqlite_large_html_full_fetch_rich_badge_and_preview_editing() {
    let dir = tempfile::tempdir().unwrap();
    let store: Arc<dyn ItemStore> = Arc::new(
        SqliteStore::open(&dir.path().join(DB_FILE_NAME), &dir.path().join(SHELF_DIR_NAME))
            .unwrap(),
    );

    // 1. Large HTML rich clip (> 1,024 bytes so SQLite CARD_COLS truncates the card stub,
    //    and > 20,000 chars so preview caps & chunks cleanly).
    let long_html_plain: String = (1..=350)
        .map(|i| format!("Section {i:03}: Quarterly launch highlights and rich-text layout verification paragraph."))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(long_html_plain.len() > 25_000);
    let html_item = store
        .insert(NewItem::from_text(
            Lane::Clipboard,
            long_html_plain.clone(),
            Origin::pc(None),
            NOW - 1,
        ))
        .unwrap();
    store
        .set_rich_formats(
            &html_item.id,
            Some(b"<h1>Quarterly launch</h1><p><b>Bold</b> and <i>italic</i></p>"),
            None,
        )
        .unwrap();

    // 2. RTF-only clip and HTML+RTF clip.
    let rtf_item = store
        .insert(NewItem::from_text(
            Lane::Clipboard,
            "Formatted memo from WordPad",
            Origin::pc(None),
            NOW - 2,
        ))
        .unwrap();
    store
        .set_rich_formats(&rtf_item.id, None, Some(br"{\rtf1\ansi {\b Bold} memo}"))
        .unwrap();

    // 3. Link clip (body URL + custom title editable in preview).
    let link_item = store
        .insert(NewItem::from_text(
            Lane::Clipboard,
            "https://slipstream.example.com/docs",
            Origin::pc(None),
            NOW - 3,
        ))
        .unwrap();

    // 4. Non-previewable audio/PDF file (renameable via right-click -> preview editor).
    let audio_path = dir.path().join("voice-note.mp3");
    std::fs::write(&audio_path, b"ID3fakeaudio").unwrap();
    let audio_item = store
        .insert(NewItem::from_file(
            Lane::Clipboard,
            audio_path,
            12,
            "audio/mpeg",
            None,
            Origin::pc(None),
            NOW - 4,
        ))
        .unwrap();

    // 5. Image with custom title (title renders above media in preview).
    let photo_path = dir.path().join("sunset.png");
    write_png(&photo_path, 800, 600);
    let photo_item = store
        .insert(
            NewItem::from_file(
                Lane::Clipboard,
                photo_path,
                4096,
                "image/png",
                None,
                Origin::pc(None),
                NOW - 5,
            )
            .with_custom_title(Some("Golden Hour".into())),
        )
        .unwrap();

    let api = Arc::new(SqliteTestApi::new(store.clone()));
    let ctrl = ShelfController::attach_deterministic(
        ShelfWindow::new().expect("window"),
        api.clone() as Arc<dyn ShelfApi>,
        NOW,
    );
    ctrl.set_reduced_motion(true);
    ctrl.set_preview_double_click_interval(Duration::ZERO);
    ctrl.select_tab("history");
    fit(&ctrl);
    let w = ctrl.window();
    w.show().unwrap();

    // Open the large HTML clip (index 0) with the eye icon: must fetch FULL text past SQLite's
    // 1,024-byte card stub, cap at MAX_PREVIEW_CHARS, chunk into multiple Text items, and display "HTML" rich badge.
    ctrl.preview_card(0);
    let p = w.get_preview();
    assert!(p.active && !p.editing);
    assert_eq!(p.kind.as_str(), "text");
    assert!(p.has_rich);
    assert_eq!(p.rich_label.as_str(), "HTML");
    assert!(p.can_edit);
    assert_eq!(
        p.body_text.chars().count(),
        MAX_PREVIEW_CHARS,
        "preview must fetch full text from SQLite, not the 1,024-byte card stub"
    );
    assert!(
        p.text_chunks.row_count() >= 10,
        "large preview text must be split into bounded chunks, got {}",
        p.text_chunks.row_count()
    );
    assert!(p.note.contains("20,000"), "truncation note: {}", p.note);

    // Clicking "Paste as plain text" in the preview header invokes card_copy_plain.
    w.invoke_preview_copy_plain();
    assert_eq!(
        api.plain_copies.lock().unwrap().last(),
        Some(&html_item.id)
    );

    // Wheel scrolling inside the large HTML preview executes without error or panic.
    fit(&ctrl);
    let body_pt = LogicalPosition::new(
        w.get_shelf_canvas_width() / 2.0,
        w.get_shelf_depth() + 8.0 + w.get_preview_panel_height() * 0.55,
    );
    for _ in 0..6 {
        w.window().dispatch_event(WindowEvent::PointerScrolled {
            position: body_pt,
            delta_x: 0.0,
            delta_y: -120.0,
        });
    }
    assert!(ctrl.preview_open());

    // Enter Edit mode from the preview header -> rename ONLY preserves rich HTML formatting!
    w.invoke_preview_edit(true);
    assert!(w.get_preview().editing);
    assert!(w.get_preview().edit_body_editable);
    assert_eq!(w.get_preview_edit_body().as_str(), long_html_plain.as_str());
    w.set_preview_edit_title("Launch Notes".into());
    w.invoke_try_preview_edit_save();
    // Returned to view mode with updated title and preserved HTML badge!
    let p = w.get_preview();
    assert!(p.active && !p.editing);
    assert_eq!(p.title.as_str(), "Launch Notes");
    assert!(p.has_rich, "rename-only must preserve rich HTML format");
    assert_eq!(p.rich_label.as_str(), "HTML");

    // Now edit the body text of the RTF clip (index 1): rich formatting is cleared cleanly.
    ctrl.click_card(1);
    let p = w.get_preview();
    assert_eq!(p.rich_label.as_str(), "RTF");
    w.invoke_preview_edit(false);
    assert!(w.get_preview().editing);
    w.set_preview_edit_body("Edited plain memo".into());
    w.invoke_try_preview_edit_save();
    let p = w.get_preview();
    assert!(p.active && !p.editing);
    assert!(!p.has_rich, "editing body text must clear rich formatting");
    assert_eq!(p.body_text.as_str(), "Edited plain memo");

    // Edit a Link clip's URL and title inside the preview panel.
    ctrl.click_card(2);
    assert_eq!(w.get_preview().kind.as_str(), "link");
    w.invoke_preview_edit(false);
    assert!(w.get_preview().editing);
    assert!(w.get_preview().edit_body_editable);
    assert_eq!(
        w.get_preview_edit_body().as_str(),
        "https://slipstream.example.com/docs"
    );
    w.set_preview_edit_title("Slipstream Docs".into());
    w.set_preview_edit_body("https://slipstream.example.com/v2/docs".into());
    w.invoke_try_preview_edit_save();
    let updated_link = store.get(&link_item.id).unwrap();
    assert_eq!(updated_link.custom_title.as_deref(), Some("Slipstream Docs"));
    assert_eq!(
        updated_link.payload,
        Payload::Url("https://slipstream.example.com/v2/docs".into())
    );
    assert_eq!(w.get_preview().title.as_str(), "Slipstream Docs");

    // Rename a non-previewable audio file via right-click -> open_edit_clip (works even if previews are off!).
    ctrl.set_previews_enabled(false);
    w.invoke_open_edit_clip(audio_item.id.as_str().into());
    let p = w.get_preview();
    assert!(p.editing);
    assert!(!p.edit_body_editable);
    assert_eq!(p.kind.as_str(), "file");
    assert_eq!(p.type_label.as_str(), "Audio");
    w.set_preview_edit_title("Standup Recording".into());
    w.invoke_try_preview_edit_save();
    assert!(!w.get_preview().editing);
    assert!(!ctrl.preview_open(), "non-previewable file closes preview after rename");
    assert_eq!(
        store.get(&audio_item.id).unwrap().custom_title.as_deref(),
        Some("Standup Recording")
    );
    ctrl.set_previews_enabled(true);

    // Image custom title displays in preview (above media) and can be renamed from preview.
    ctrl.preview_card(4);
    assert_eq!(w.get_preview().kind.as_str(), "image");
    assert_eq!(w.get_preview().title.as_str(), "Golden Hour");
    w.invoke_preview_edit(true);
    assert!(w.get_preview().editing);
    assert!(!w.get_preview().edit_body_editable);
    w.set_preview_edit_title("Sunset Panorama".into());
    w.invoke_try_preview_edit_save();
    assert!(!w.get_preview().editing);
    assert_eq!(w.get_preview().title.as_str(), "Sunset Panorama");
    assert_eq!(
        store.get(&photo_item.id).unwrap().custom_title.as_deref(),
        Some("Sunset Panorama")
    );
}

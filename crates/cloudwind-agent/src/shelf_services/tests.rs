use std::{
    sync::atomic::AtomicUsize,
    time::{Duration, Instant},
};

use cloudwind_shelf_core::{
    capture::{encode_rgba_to_png, SkipReason},
    Kind, Lane, NewItem, Origin, ShelfSettings,
};

use super::*;

fn runtime(dir: &Path) -> Arc<Runtime> {
    Arc::new(Runtime::new(
        None,
        dir.join("received"),
        3600,
        0,
        0,
        String::new(),
        None,
        String::new(),
    ))
}

fn settings(update: impl FnOnce(&mut ShelfSettings)) -> ShelfSettings {
    let mut settings = ShelfSettings::default();
    update(&mut settings);
    settings
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(20));
    }
}

fn fake_thumbnailer() -> Thumbnailer {
    Box::new(|path, _max| {
        if path.extension().is_some_and(|e| e == "bin") {
            anyhow::bail!("no thumbnail provider");
        }
        Ok(Thumbnail::from_raw(4, 3, vec![255; 4 * 3 * 4]).unwrap())
    })
}

#[test]
fn capture_thumbnail_preserves_straight_alpha() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("alpha.png");
    let rgba = vec![158, 154, 180, 166];
    let png = encode_rgba_to_png(&CaptureImage {
        width: 1,
        height: 1,
        rgba: rgba.clone(),
    })
    .unwrap();
    std::fs::write(&path, png).unwrap();

    let image = (ServiceOptions::default().thumbnailer)(
        &path,
        cloudwind_shelf_core::thumbs::MAX_THUMBNAIL_DIMENSION,
    )
    .unwrap();
    assert_eq!(image.dimensions(), (1, 1));
    assert_eq!(image.into_raw(), rgba);
}

fn options(link_config: LinkPreviewConfig) -> ServiceOptions {
    ServiceOptions {
        thumbnailer: fake_thumbnailer(),
        link_config,
        os_clipboard: false,
    }
}

fn text_input(text: &str) -> CaptureInput {
    CaptureInput {
        sequence: 1,
        text: Some(text.into()),
        ..CaptureInput::default()
    }
}

#[test]
fn grain_snapshot_captures_privately_and_skips_restore() {
    let dir = tempfile::tempdir().unwrap();
    let rt = runtime(dir.path());
    let store = Arc::new(SqliteStore::open_in_state_dir(dir.path()).unwrap());
    rt.load_shelf_settings(settings(|s| s.clipboard_capture = true));
    let services = ShelfServices::start_with(rt, store.clone(), options(Default::default()));
    let id = "3f2b9c1e-1b14-4ccd-8d6f-9bb73fdf4cf9";
    let dictation = capture_input(ClipboardSnapshot {
        sequence: 1,
        text: Some("A dictated sentence.".into()),
        grain_dictation_id: Some(id.into()),
        ..Default::default()
    });
    let Some(CaptureOutcome::Stored(items)) = services.capture(&dictation) else {
        panic!("expected a captured dictation");
    };
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].item.origin.grain_dictation_id.as_deref(), Some(id));
    let categories = store.sync_categories();
    assert_eq!(categories.len(), 1);
    assert!(!categories[0].shared);
    let page = store.library_changes(None, 500).unwrap();
    assert!(page.collections.is_empty() && page.items.is_empty());
    assert_eq!(categories[0].name, "Grain");
    assert_eq!(items[0].item.category.as_ref(), Some(&categories[0].id));
    assert_eq!(
        services.capture(&dictation),
        Some(CaptureOutcome::Skipped(SkipReason::DuplicateGrainDictation))
    );
    let restore = capture_input(ClipboardSnapshot {
        sequence: 2,
        excluded: true,
        text: Some("Previous clipboard".into()),
        ..Default::default()
    });
    assert_eq!(
        services.capture(&restore),
        Some(CaptureOutcome::Skipped(SkipReason::ExcludedByFormat))
    );
    assert_eq!(store.list(&Query::All, 10, 0).len(), 1);
}

#[test]
fn clipboard_capture_follows_settings_and_pause() {
    let dir = tempfile::tempdir().unwrap();
    let rt = runtime(dir.path());
    let store = Arc::new(SqliteStore::open_in_state_dir(dir.path()).unwrap());
    let services =
        ShelfServices::start_with(rt.clone(), store.clone(), options(Default::default()));

    // Off by default.
    assert_eq!(
        services.capture(&text_input("hello")),
        Some(CaptureOutcome::Skipped(SkipReason::Disabled))
    );

    rt.load_shelf_settings(settings(|s| s.clipboard_capture = true));
    for (text, kind) in [
        ("hello from notepad", Kind::Text),
        ("https://example.com/page", Kind::Link),
        ("#0080ff", Kind::Color),
    ] {
        let Some(CaptureOutcome::Stored(stored)) = services.capture(&text_input(text)) else {
            panic!("expected {kind:?} to be stored");
        };
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].item.kind, kind);
        assert_eq!(stored[0].item.lane, Lane::Clipboard);
    }
    assert_eq!(store.list(&Query::Lane(Lane::Clipboard), 10, 0).len(), 3);

    // Privacy exclusions and the blocklist come from the shared capture policy.
    let excluded = CaptureInput {
        excluded: true,
        ..text_input("secret")
    };
    assert_eq!(
        services.capture(&excluded),
        Some(CaptureOutcome::Skipped(SkipReason::ExcludedByFormat))
    );
    let password_manager = CaptureInput {
        source: Some(cloudwind_shelf_core::SourceApp {
            name: "KeePassXC.exe".into(),
            key: None,
            icon_png: None,
        }),
        ..text_input("hunter2")
    };
    assert!(matches!(
        services.capture(&password_manager),
        Some(CaptureOutcome::Skipped(SkipReason::BlocklistedApp(_)))
    ));

    assert!(services.toggle_capture_pause());
    assert_eq!(
        services.capture(&text_input("while paused")),
        Some(CaptureOutcome::Skipped(SkipReason::Paused))
    );
    assert!(!services.toggle_capture_pause());

    // The shelf master switch also stops capture.
    rt.load_shelf_settings(settings(|s| {
        s.clipboard_capture = true;
        s.enabled = false;
    }));
    assert_eq!(
        services.capture(&text_input("shelf disabled")),
        Some(CaptureOutcome::Skipped(SkipReason::Disabled))
    );
    assert_eq!(store.list(&Query::Lane(Lane::Clipboard), 10, 0).len(), 3);

    // Activity events never carry clipboard content.
    let feed = serde_json::to_string(&rt.snapshot(0, Vec::new()).recent).unwrap();
    for secret in ["hello from notepad", "hunter2", "secret", "example.com"] {
        assert!(
            !feed.contains(secret),
            "activity feed leaked clipboard content"
        );
    }
}

#[test]
fn thumbnails_for_existing_and_new_file_items() {
    let dir = tempfile::tempdir().unwrap();
    let rt = runtime(dir.path());
    let store = Arc::new(SqliteStore::open_in_state_dir(dir.path()).unwrap());
    let file_item = |name: &str| {
        let path = dir.path().join(name);
        std::fs::write(&path, b"not really an image").unwrap();
        store
            .insert(NewItem::from_file(
                Lane::Clipboard,
                &path,
                19,
                "image/png",
                None,
                Origin::pc(None),
                now_secs(),
            ))
            .unwrap()
    };
    let existing = file_item("existing.png");
    let no_provider = file_item("unknown.bin");
    let text = store
        .insert(NewItem::from_text(
            Lane::Clipboard,
            "plain",
            Origin::pc(None),
            now_secs(),
        ))
        .unwrap();

    let services = ShelfServices::start_with(rt, store.clone(), options(Default::default()));
    let thumb_of = |id: &ItemId| store.get(id).and_then(|i| i.thumb).filter(|p| p.is_file());
    wait_for("startup thumbnail", || thumb_of(&existing.id).is_some());

    let added = file_item("added.jpg");
    wait_for("thumbnail for a new item", || thumb_of(&added.id).is_some());
    let thumb = thumb_of(&added.id).unwrap();
    assert!(thumb.starts_with(store.thumbs_dir()));

    // A file without a thumbnail keeps its placeholder; text never gets one.
    thread::sleep(Duration::from_millis(200));
    assert!(store.get(&no_provider.id).unwrap().thumb.is_none());
    assert!(store.get(&text.id).unwrap().thumb.is_none());

    // Deleting the item deletes its cached PNG.
    store.delete(&added.id).unwrap();
    assert!(!thumb.exists());
    drop(services);
}

#[test]
fn idle_services_wake_at_once_for_store_events_and_shutdown() {
    let dir = tempfile::tempdir().unwrap();
    let rt = runtime(dir.path());
    let store = Arc::new(SqliteStore::open_in_state_dir(dir.path()).unwrap());
    let services = ShelfServices::start_with(rt, store.clone(), options(Default::default()));
    // Let the thread settle into its idle wait (IDLE_WAIT, far longer than this test allows).
    thread::sleep(Duration::from_millis(100));

    let path = dir.path().join("late.png");
    std::fs::write(&path, b"not really an image").unwrap();
    let added = Instant::now();
    let item = store
        .insert(NewItem::from_file(
            Lane::Clipboard,
            &path,
            19,
            "image/png",
            None,
            Origin::pc(None),
            now_secs(),
        ))
        .unwrap();
    let deadline = added + IDLE_WAIT / 2;
    while store.get(&item.id).and_then(|i| i.thumb).is_none() {
        assert!(
            Instant::now() < deadline,
            "store event did not wake the services thread"
        );
        thread::sleep(Duration::from_millis(5));
    }

    let stopping = Instant::now();
    drop(services);
    assert!(
        stopping.elapsed() < IDLE_WAIT / 2,
        "shutdown waited for the idle timeout"
    );
}

#[test]
fn thumbnail_completion_preserves_concurrent_user_edits_and_drops_deleted_thumb() {
    use cloudwind_shelf_core::Category;
    use std::sync::mpsc;

    let dir = tempfile::tempdir().unwrap();
    let rt = runtime(dir.path());
    let store = Arc::new(SqliteStore::open_in_state_dir(dir.path()).unwrap());
    store
        .upsert_category(Category {
            id: "assets".into(),
            name: "Assets".into(),
            position: 0,
            color: None,
        })
        .unwrap();

    let (started_tx, started_rx) = mpsc::channel::<PathBuf>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let thumbnailer: Thumbnailer = Box::new(move |path, _max| {
        let _ = started_tx.send(path.to_path_buf());
        let _ = release_rx.recv_timeout(Duration::from_secs(10));
        Ok(Thumbnail::from_raw(4, 3, vec![255; 4 * 3 * 4]).unwrap())
    });

    let services = ShelfServices::start_with(
        rt,
        store.clone(),
        ServiceOptions {
            thumbnailer,
            link_config: LinkPreviewConfig::default(),
            os_clipboard: false,
        },
    );

    // 1. User favorites, categorizes, and saves a Quick Send item while its thumbnail generates.
    let edited_path = dir.path().join("edited.png");
    std::fs::write(&edited_path, b"img").unwrap();
    let edited = store
        .insert(
            NewItem::from_file(
                Lane::QuickSend,
                &edited_path,
                3,
                "image/png",
                None,
                Origin::device("Phone"),
                now_secs(),
            )
            .expiring_at(Some(now_secs() + 3600)),
        )
        .unwrap();
    assert_eq!(
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        edited_path
    );
    store.set_favorite(&edited.id, true).unwrap();
    store
        .set_category(&edited.id, Some("assets".into()))
        .unwrap();
    store.set_expires_at(&edited.id, None).unwrap();
    release_tx.send(()).unwrap();

    wait_for("thumbnail written for edited item", || {
        store
            .get(&edited.id)
            .and_then(|i| i.thumb)
            .is_some_and(|p| p.is_file())
    });
    let after = store.get(&edited.id).unwrap();
    assert!(after.thumb.as_ref().is_some_and(|p| p.is_file()));
    assert!(after.favorite);
    assert_eq!(after.category, Some("assets".into()));
    assert_eq!(after.expires_at, None);

    // 2. Item deleted while thumbnailing: no resurrection and generated PNG is dropped.
    let deleted_path = dir.path().join("deleted.png");
    std::fs::write(&deleted_path, b"img").unwrap();
    let deleted = store
        .insert(NewItem::from_file(
            Lane::Clipboard,
            &deleted_path,
            3,
            "image/png",
            None,
            Origin::pc(None),
            now_secs(),
        ))
        .unwrap();
    assert_eq!(
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        deleted_path
    );
    store.delete(&deleted.id).unwrap();
    release_tx.send(()).unwrap();
    drop(services);

    assert!(store.get(&deleted.id).is_none());
    let orphan = store.thumbs_dir().join(format!("{}.png", deleted.id.0));
    wait_for("orphan thumbnail PNG removed", || !orphan.exists());
}

/// A loopback page with a title and an `og:image`, counting requests.
struct PreviewServer {
    url: String,
    hits: Arc<AtomicUsize>,
    server: Arc<tiny_http::Server>,
    thread: Option<JoinHandle<()>>,
}

impl PreviewServer {
    fn start() -> Self {
        let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
        let port = server.server_addr().to_ip().unwrap().port();
        let hits = Arc::new(AtomicUsize::new(0));
        let png = encode_rgba_to_png(&CaptureImage {
            width: 2,
            height: 2,
            rgba: vec![255; 16],
        })
        .unwrap();
        // An ICO directory with one 2x2 PNG image at byte 22.
        let mut ico = vec![0, 0, 1, 0, 1, 0, 2, 2, 0, 0, 1, 0, 32, 0];
        ico.extend_from_slice(&(png.len() as u32).to_le_bytes());
        ico.extend_from_slice(&22u32.to_le_bytes());
        ico.extend_from_slice(&png);
        let thread = {
            let server = server.clone();
            let hits = hits.clone();
            thread::spawn(move || {
                let mut retry_hits = 0;
                for request in server.incoming_requests() {
                    hits.fetch_add(1, Ordering::SeqCst);
                    if request.url() == "/retry" {
                        retry_hits += 1;
                        if retry_hits == 1 {
                            let _ = request.respond(tiny_http::Response::empty(503));
                            continue;
                        }
                    }
                    let (body, kind) = match request.url() {
                        "/img.png" => (png.clone(), "image/png"),
                        "/favicon.ico" => (ico.clone(), "image/x-icon"),
                        path => {
                            let social_image = if path == "/icon-only" {
                                ""
                            } else {
                                r#"<meta property="og:image" content="/img.png">"#
                            };
                            (
                                format!(
                                    r#"<html><head><meta property="og:title" content="Loopback Page">
                                    {social_image}<link rel="shortcut icon" href="/favicon.ico"></head></html>"#
                                ).into_bytes(),
                                "text/html; charset=utf-8",
                            )
                        }
                    };
                    let header =
                        tiny_http::Header::from_bytes(&b"Content-Type"[..], kind.as_bytes())
                            .unwrap();
                    let _ =
                        request.respond(tiny_http::Response::from_data(body).with_header(header));
                }
            })
        };
        Self {
            url: format!("http://127.0.0.1:{port}"),
            hits,
            server,
            thread: Some(thread),
        }
    }
}

impl Drop for PreviewServer {
    fn drop(&mut self) {
        self.server.unblock();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[test]
fn link_previews_are_opt_in_and_stored() {
    let server = PreviewServer::start();
    let dir = tempfile::tempdir().unwrap();
    let rt = runtime(dir.path());
    let store = Arc::new(SqliteStore::open_in_state_dir(dir.path()).unwrap());
    // Loopback test server only: the SSRF guard must be off to reach 127.0.0.1.
    let config = LinkPreviewConfig {
        allow_non_public_targets: true,
        ..LinkPreviewConfig::default()
    };
    let services = ShelfServices::start_with(rt.clone(), store.clone(), options(config));
    let link = |path: &str| {
        store
            .insert(NewItem::from_text(
                Lane::Clipboard,
                format!("{}/{path}", server.url),
                Origin::pc(None),
                now_secs(),
            ))
            .unwrap()
    };

    // Off by default: nothing is fetched.
    let before = link("before");
    assert_eq!(before.kind, Kind::Link);
    thread::sleep(Duration::from_millis(300));
    assert_eq!(server.hits.load(Ordering::SeqCst), 0);
    assert!(store.get(&before.id).unwrap().link_meta.is_none());

    // Turning it on backfills recent links and fetches new ones.
    rt.load_shelf_settings(settings(|s| s.link_preview_opt_in = true));
    let meta_of = |id: &ItemId| store.get(id).and_then(|i| i.link_meta);
    wait_for("backfilled preview", || meta_of(&before.id).is_some());
    let after = link("after");
    wait_for("preview for a new link", || meta_of(&after.id).is_some());
    let meta = meta_of(&after.id).unwrap();
    assert_eq!(meta.title.as_deref(), Some("Loopback Page"));
    let image = meta.image.expect("og:image stored");
    assert!(image.is_file());
    assert!(image.starts_with(store.thumbs_dir()));

    // Deleting the item deletes its preview image.
    store.delete(&after.id).unwrap();
    assert!(!image.exists());

    // Turning it off stops fetching.
    rt.load_shelf_settings(settings(|s| s.link_preview_opt_in = false));
    thread::sleep(Duration::from_millis(200));
    let hits = server.hits.load(Ordering::SeqCst);
    let off = link("off");
    thread::sleep(Duration::from_millis(300));
    assert_eq!(server.hits.load(Ordering::SeqCst), hits);
    assert!(meta_of(&off.id).is_none());
    drop(services);
}

#[test]
fn captured_history_links_fetch_and_retry_previews() {
    let server = PreviewServer::start();
    let dir = tempfile::tempdir().unwrap();
    let rt = runtime(dir.path());
    rt.load_shelf_settings(settings(|s| {
        s.clipboard_capture = true;
        s.link_preview_opt_in = true;
    }));
    let store = Arc::new(SqliteStore::open_in_state_dir(dir.path()).unwrap());
    let services = ShelfServices::start_with(
        rt,
        store.clone(),
        options(LinkPreviewConfig {
            allow_non_public_targets: true,
            ..LinkPreviewConfig::default()
        }),
    );
    wait_for("preview worker", || services.shared.previewer().is_some());
    let events = store.subscribe();
    let copy = |path: &str| {
        let input = capture_input(ClipboardSnapshot {
            text: Some(format!("{}{path}", server.url)),
            ..ClipboardSnapshot::default()
        });
        let Some(CaptureOutcome::Stored(mut items)) = services.capture(&input) else {
            panic!("expected a captured link");
        };
        let captured = items.remove(0);
        assert_eq!(captured.item.kind, Kind::Link);
        assert_eq!(captured.item.lane, Lane::Clipboard);
        captured
    };
    let assert_preview = |id: &ItemId, format: &str| {
        wait_for("preview change event", || {
            store.get(id).is_some_and(|item| item.link_meta.is_some())
                && events
                    .try_iter()
                    .any(|event| event == ShelfEvent::Changed(id.clone()))
        });
        let meta = store.get(id).unwrap().link_meta.unwrap();
        assert_eq!(meta.title.as_deref(), Some("Loopback Page"));
        let image = meta.image.unwrap();
        assert!(image.starts_with(store.thumbs_dir()));
        assert_eq!(image.extension().and_then(|ext| ext.to_str()), Some(format));
        assert!(cloudwind_shelf_core::thumbs::decode_thumbnail(&image, 16).is_ok());
    };

    let failed = copy("/retry");
    // The preview worker is serial. Its next result confirms the first request has failed.
    assert_preview(&copy("/social-image").item.id, "png");
    assert!(store.get(&failed.item.id).unwrap().link_meta.is_none());
    let retried = copy("/retry");
    assert!(!retried.inserted);
    assert_eq!(retried.item.id, failed.item.id);
    assert_preview(&retried.item.id, "png");
    assert_preview(&copy("/icon-only").item.id, "ico");
}

#[test]
fn phone_quick_send_link_triggers_link_preview() {
    let server = PreviewServer::start();
    let dir = tempfile::tempdir().unwrap();
    let rt = runtime(dir.path());
    rt.load_shelf_settings(settings(|s| s.link_preview_opt_in = true));
    let store = Arc::new(SqliteStore::open_in_state_dir(dir.path()).unwrap());
    let config = LinkPreviewConfig {
        allow_non_public_targets: true,
        ..LinkPreviewConfig::default()
    };
    let services = ShelfServices::start_with(rt, store.clone(), options(config));

    let url = format!("{}/from-phone", server.url);
    let (item, created) = store
        .insert_external(
            "quick:dev-1:cid-phone-link",
            NewItem::from_text(Lane::QuickSend, url, Origin::device("Pixel 9"), now_secs())
                .expiring_at(Some(now_secs() + 3600)),
        )
        .unwrap();
    assert!(created);
    assert_eq!(item.kind, Kind::Link);
    assert_eq!(item.lane, Lane::QuickSend);

    let meta_of = |id: &ItemId| store.get(id).and_then(|i| i.link_meta);
    wait_for("phone link preview", || meta_of(&item.id).is_some());
    let meta = meta_of(&item.id).unwrap();
    assert_eq!(meta.title.as_deref(), Some("Loopback Page"));
    assert!(meta.image.is_some_and(|p| p.is_file()));
    drop(services);
}

#[test]
fn snapshot_converts_to_capture_input() {
    let input = capture_input(ClipboardSnapshot {
        remote_clipboard: false,
        sequence: 7,
        grain_dictation_id: None,
        text: Some("t".into()),
        html: Some("<b>t</b>".into()),
        rtf: Some(b"{\\rtf1 t}".to_vec()),
        files: vec![PathBuf::from("missing-file.txt")],
        image: Some(cloudwind_platform::Image::new(1, 1, vec![1, 2, 3, 4]).unwrap()),
        source: None,
        excluded: true,
    });
    assert_eq!(input.sequence, 7);
    assert_eq!(input.html.as_deref(), Some("<b>t</b>"));
    assert_eq!(input.rtf.as_deref(), Some(&b"{\\rtf1 t}"[..]));
    assert_eq!(input.files.len(), 1);
    assert_eq!(input.image.unwrap().rgba, vec![1, 2, 3, 4]);
    assert!(input.excluded);
}

/// Copy from the shelf must not come back as a new clipboard item. Uses the real clipboard
/// (text is saved and restored) and PowerShell for the "external app" copy.
#[cfg(windows)]
#[test]
#[ignore = "uses the real Windows clipboard; run manually with --ignored"]
fn live_copy_from_shelf_is_not_captured() {
    use std::process::Command;

    use crate::{drops::DropStore, shelf_api::AgentShelfApi, shelf_bridge::ShelfBridge};
    use cloudwind_shelf_core::ShelfApi;

    let powershell = |script: &str| {
        Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .output()
            .unwrap()
    };
    let saved = powershell("Get-Clipboard -Raw");
    let saved = String::from_utf8_lossy(&saved.stdout)
        .trim_end_matches(['\r', '\n'])
        .to_owned();
    struct Restore(String);
    impl Drop for Restore {
        fn drop(&mut self) {
            if !self.0.is_empty() {
                let _ = cloudwind_platform::set_clipboard_text(&self.0);
            }
        }
    }
    let _restore = Restore(saved);

    let dir = tempfile::tempdir().unwrap();
    let rt = runtime(dir.path());
    let store = Arc::new(SqliteStore::open_in_state_dir(dir.path()).unwrap());
    let drops = Arc::new(DropStore::load(dir.path()).unwrap());
    let bridge = Arc::new(ShelfBridge::new(store.clone(), 3600));
    let api = AgentShelfApi::new(rt.clone(), drops, bridge);
    rt.load_shelf_settings(settings(|s| s.clipboard_capture = true));
    let services = ShelfServices::start_with(
        rt,
        store.clone(),
        ServiceOptions {
            os_clipboard: true,
            ..options(Default::default())
        },
    );
    thread::sleep(Duration::from_millis(500));
    let clipboard_texts = || {
        store
            .list(&Query::Lane(Lane::Clipboard), 50, 0)
            .into_iter()
            .filter_map(|i| i.payload.as_text().map(str::to_owned))
            .collect::<Vec<_>>()
    };

    let nonce = now_secs();
    let external = format!("cloudwind-external-{nonce}");
    let out = powershell(&format!("Set-Clipboard -Value '{external}'"));
    assert!(out.status.success());
    wait_for("external copy to be captured", || {
        clipboard_texts().iter().any(|t| t.trim() == external)
    });

    let from_shelf = format!("cloudwind-from-shelf-{nonce}");
    let item = store
        .insert(NewItem::from_text(
            Lane::QuickSend,
            &from_shelf,
            Origin::device("Phone"),
            now_secs(),
        ))
        .unwrap();
    for _ in 0..3 {
        api.copy_to_clipboard(&item.id).unwrap();
        thread::sleep(Duration::from_millis(400));
    }
    assert!(
        !clipboard_texts().iter().any(|t| t.trim() == from_shelf),
        "copy from the shelf was captured as a new clipboard item"
    );
    drop(services);
}

#[test]
fn shortcut_capture_files_into_a_collection_without_a_duplicate_in_all() {
    let dir = tempfile::tempdir().unwrap();
    let rt = runtime(dir.path());
    let store = Arc::new(SqliteStore::open_in_state_dir(dir.path()).unwrap());
    let services =
        ShelfServices::start_with(rt.clone(), store.clone(), options(Default::default()));
    let id = cloudwind_shelf_core::CategoryId("insp".into());
    store
        .upsert_category(cloudwind_shelf_core::Category {
            id: id.clone(),
            name: "Inspiration".into(),
            position: 0,
            color: None,
        })
        .unwrap();
    // Automatic capture on: the watcher would also see the synthetic copy.
    rt.load_shelf_settings(settings(|s| s.clipboard_capture = true));
    let shared = services.shared.clone();
    assert!(!shared.gate.busy.swap(true, Ordering::AcqRel));
    let shortcut = ShortcutCapture {
        shared: shared.clone(),
    };
    // While the shortcut runs, the watcher skips everything.
    assert!(shared.gate.suppresses(&text_input("anything")));

    let Ok(CaptureOutcome::Stored(stored)) =
        shortcut.capture(text_input("a quote worth keeping"), Some(id.clone()))
    else {
        panic!("expected the shortcut capture to be stored");
    };
    assert_eq!(stored[0].item.category, Some(id.clone()));
    drop(shortcut);
    assert!(!shared.gate.busy.load(Ordering::Acquire));

    // A late watcher snapshot of the same copy is skipped; other content is captured as usual.
    assert!(shared.gate.suppresses(&text_input("a quote worth keeping")));
    assert!(!shared.gate.suppresses(&text_input("something else")));
    assert_eq!(store.list(&Query::Category(id), 10, 0).len(), 1);
    assert_eq!(store.list(&Query::Lane(Lane::Clipboard), 10, 0).len(), 1);

    // Capture off and paused: the shortcut still works and still honours the blocklist.
    rt.load_shelf_settings(settings(|s| s.clipboard_capture = false));
    shared.capture_paused.store(true, Ordering::SeqCst);
    let shortcut = ShortcutCapture {
        shared: shared.clone(),
    };
    assert!(matches!(
        shortcut.capture(text_input("captured while off"), None),
        Ok(CaptureOutcome::Stored(_))
    ));
    let blocked = CaptureInput {
        source: Some(cloudwind_shelf_core::SourceApp {
            name: "1Password.exe".into(),
            key: None,
            icon_png: None,
        }),
        ..text_input("hunter2")
    };
    assert!(matches!(
        shortcut.capture(blocked, None),
        Ok(CaptureOutcome::Skipped(SkipReason::BlocklistedApp(_)))
    ));

    // An armed screenshot leaves images (only) to the shortcut.
    shared.gate.screenshot_armed.store(true, Ordering::Release);
    let image = CaptureInput {
        image: Some(CaptureImage {
            width: 1,
            height: 1,
            rgba: vec![1, 2, 3, 255],
        }),
        ..CaptureInput::default()
    };
    drop(shortcut);
    assert!(shared.gate.suppresses(&image));
    assert!(!shared.gate.suppresses(&text_input("plain text copy")));
}

#[test]
fn stack_collect_mode_appends_copies_even_with_capture_off() {
    let dir = tempfile::tempdir().unwrap();
    let rt = runtime(dir.path());
    let store = Arc::new(SqliteStore::open_in_state_dir(dir.path()).unwrap());
    let services =
        ShelfServices::start_with(rt.clone(), store.clone(), options(Default::default()));
    let got: Arc<Mutex<Vec<ItemId>>> = Arc::default();
    let sink = Arc::clone(&got);
    services
        .shared
        .set_stack_collector(Some(Arc::new(move |_, ids| {
            sink.lock().unwrap().extend(ids);
        })));

    // Clipboard capture is off by default: collect mode is an explicit request to save.
    let Some(CaptureOutcome::Stored(first)) = services.capture(&text_input("first copy")) else {
        panic!("collect mode should store the copy");
    };
    let Some(CaptureOutcome::Stored(second)) = services.capture(&text_input("second copy")) else {
        panic!("collect mode should store the copy");
    };
    assert_eq!(
        *got.lock().unwrap(),
        vec![first[0].item.id.clone(), second[0].item.id.clone()]
    );

    // Excluded content and the pause still apply: nothing reaches the stack.
    let excluded = CaptureInput {
        excluded: true,
        ..text_input("private")
    };
    assert!(matches!(
        services.capture(&excluded),
        Some(CaptureOutcome::Skipped(_))
    ));
    assert!(services.toggle_capture_pause());
    assert!(matches!(
        services.capture(&text_input("while paused")),
        Some(CaptureOutcome::Skipped(SkipReason::Paused))
    ));
    assert!(!services.toggle_capture_pause());
    assert_eq!(got.lock().unwrap().len(), 2);

    // Ending collect mode restores the user's capture setting (off).
    services.shared.set_stack_collector(None);
    assert_eq!(
        services.capture(&text_input("after")),
        Some(CaptureOutcome::Skipped(SkipReason::Disabled))
    );
    assert_eq!(got.lock().unwrap().len(), 2);
}

#[test]
fn collection_keep_out_of_all_hides_shortcut_captures_from_history() {
    let dir = tempfile::tempdir().unwrap();
    let rt = runtime(dir.path());
    let store = Arc::new(SqliteStore::open_in_state_dir(dir.path()).unwrap());
    let services =
        ShelfServices::start_with(rt.clone(), store.clone(), options(Default::default()));
    let hidden_cat = cloudwind_shelf_core::CategoryId("private-shots".into());
    let normal_cat = cloudwind_shelf_core::CategoryId("shared-notes".into());
    store
        .upsert_category(cloudwind_shelf_core::Category {
            id: hidden_cat.clone(),
            name: "Screenshots".into(),
            position: 0,
            color: None,
        })
        .unwrap();
    store
        .upsert_category(cloudwind_shelf_core::Category {
            id: normal_cat.clone(),
            name: "Notes".into(),
            position: 1,
            color: None,
        })
        .unwrap();
    rt.load_shelf_settings(settings(|s| {
        s.collection_shortcuts.insert(
            hidden_cat.0.clone(),
            cloudwind_shelf_core::CollectionShortcuts {
                keep_out_of_all: true,
                ..Default::default()
            },
        );
    }));

    let shared = services.shared.clone();
    assert!(!shared.gate.busy.swap(true, Ordering::AcqRel));
    let shortcut = ShortcutCapture {
        shared: shared.clone(),
    };

    // Capture into the keep_out_of_all collection -> present ONLY in that collection, NOT in All.
    let Ok(CaptureOutcome::Stored(hidden_res)) = shortcut.capture(
        text_input("secret screenshot note"),
        Some(hidden_cat.clone()),
    ) else {
        panic!("capture into hidden collection failed");
    };
    assert!(hidden_res[0].item.hidden_from_history);
    let in_cat = store.list(&Query::Category(hidden_cat.clone()), 10, 0);
    assert_eq!(in_cat.len(), 1);
    assert_eq!(in_cat[0].id, hidden_res[0].item.id);
    assert!(
        store.list(&Query::Lane(Lane::Clipboard), 10, 0).is_empty(),
        "keep_out_of_all capture must not appear in All (History)"
    );

    // Capture into a normal collection -> present in BOTH that collection and All.
    let Ok(CaptureOutcome::Stored(normal_res)) =
        shortcut.capture(text_input("normal note"), Some(normal_cat.clone()))
    else {
        panic!("capture into normal collection failed");
    };
    assert!(!normal_res[0].item.hidden_from_history);
    assert_eq!(store.list(&Query::Category(normal_cat), 10, 0).len(), 1);
    let in_all = store.list(&Query::Lane(Lane::Clipboard), 10, 0);
    assert_eq!(in_all.len(), 1);
    assert_eq!(in_all[0].id, normal_res[0].item.id);
    drop(shortcut);
}

#[test]
fn a_copy_that_stays_behind_is_named_and_others_are_not() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("Holiday");
    std::fs::create_dir(&folder).unwrap();
    let small = dir.path().join("small.txt");
    std::fs::write(&small, b"small").unwrap();
    let store = SqliteStore::open_in_state_dir(dir.path()).unwrap();
    let policy = CapturePolicy { enabled: true, max_text_bytes: 16, ..Default::default() };
    let capture = |input| execute_owned_capture(&store, &store, input, &policy, now_secs()).unwrap();
    let files = |path: &Path| CaptureInput {
        files: vec![CaptureFile::from_disk(path)],
        ..Default::default()
    };
    let mut sync = cloudwind_shelf_core::DeviceSyncSettings { enabled: true, ..Default::default() };

    let long = capture(text_input("longer than sixteen bytes"));
    assert_eq!(LeftOut::of(&long, &sync, || false), Some(LeftOut::Text));
    let (holiday, text) = (capture(files(&folder)), capture(files(&small)));
    assert_eq!(LeftOut::of(&holiday, &sync, || true), Some(LeftOut::Folder));
    assert_eq!(LeftOut::of(&holiday, &sync, || false), None);
    assert_eq!(LeftOut::of(&text, &sync, || panic!("only asked when needed")), None);
    let mut large = text.clone();
    let CaptureOutcome::Stored(items) = &mut large else { panic!("stored") };
    let Payload::File { size, .. } = &mut items[0].item.payload else { panic!("file") };
    *size = sync.max_file_bytes() + 1;
    assert_eq!(LeftOut::of(&large, &sync, || true), Some(LeftOut::File));
    // Somebody who keeps files here on purpose is not told about it.
    sync.files = false;
    assert_eq!(LeftOut::of(&holiday, &sync, || true), None);
}

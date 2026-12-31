//! Headless screenshots of the Library page with fake data, rendered by Slint's software
//! renderer into `docs/screenshots/desktop/`. The real controller (`src/library.rs`) drives the
//! UI; only the agent is replaced by canned JSON.
//!
//! Usage: `cargo run -p cloudwind-desktop --example library_screenshots`. `CLOUDWIND_SHOTS_DIR`: where
//! they go; `CLOUDWIND_SHOT_PHOTOS_DIR`: real pictures (1.jpg, 2.jpg …) in place of drawn ones.

#[allow(dead_code, unused_imports)]
#[allow(dead_code)]
#[path = "../src/api.rs"]
mod api;
#[allow(dead_code, unused_imports)]
#[path = "../src/library.rs"]
mod library;
#[path = "../src/notifications.rs"]
mod notifications;

#[path = "../src/brand.rs"]
mod brand;

slint::include_modules!();

use std::{
    cell::RefCell,
    collections::HashMap,
    io::Cursor,
    path::PathBuf,
    rc::Rc,
    sync::{mpsc, Arc, Mutex},
    time::Duration,
};

use anyhow::{anyhow, Result};
use serde_json::{json, Value};
use slint::{
    platform::{
        software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType},
        Platform, PlatformError, PointerEventButton, WindowAdapter, WindowEvent,
    },
    ComponentHandle, LogicalPosition, LogicalSize,
};

const SCALE: f32 = 1.5;
const DAY: u64 = 86_400;

thread_local! {
    static WINDOW: RefCell<Option<Rc<MinimalSoftwareWindow>>> = const { RefCell::new(None) };
}

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        let win = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        win.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: SCALE });
        WINDOW.with(|w| *w.borrow_mut() = Some(win.clone()));
        Ok(win)
    }
}

// ---- fake agent -------------------------------------------------------------------------------

struct Fake {
    items: Vec<Value>,
    images: HashMap<String, Vec<u8>>,
    icons: HashMap<String, Vec<u8>>,
}

fn art(w: u32, h: u32, a: [u8; 3], b: [u8; 3], seed: u32) -> Vec<u8> {
    let mut img = image::RgbaImage::new(w, h);
    let (cx, cy) = (w as f32 * (0.3 + (seed % 5) as f32 * 0.1), h as f32 * 0.42);
    let r = w.min(h) as f32 * 0.22;
    for (x, y, p) in img.enumerate_pixels_mut() {
        let t = (x as f32 / w as f32 * 0.6 + y as f32 / h as f32 * 0.4).clamp(0.0, 1.0);
        let mut c = [0f32; 3];
        for i in 0..3 {
            c[i] = a[i] as f32 + (b[i] as f32 - a[i] as f32) * t;
        }
        let d = ((x as f32 - cx).powi(2) + (y as f32 - cy).powi(2)).sqrt();
        let glow = (1.0 - (d / r - 0.9).clamp(0.0, 1.0)).clamp(0.0, 1.0);
        for v in &mut c {
            *v += (250.0 - *v) * glow * 0.85;
        }
        // horizon band
        if y as f32 > h as f32 * 0.68 {
            for v in &mut c {
                *v *= 0.72;
            }
        }
        *p = image::Rgba([c[0] as u8, c[1] as u8, c[2] as u8, 255]);
    }
    let mut out = Vec::new();
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
        .unwrap();
    out
}

impl Fake {
    fn new() -> Self {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let mut items = Vec::new();
        let mut images = HashMap::new();
        let mut icons = HashMap::new();
        let icon_dir = std::env::var_os("CLOUDWIND_SHOT_ICONS_DIR").map(PathBuf::from);
        let mut add = |kind: &str, text: &str, ago: u64, app: Option<&str>, extra: Value| {
            let id = format!("it-{:03}", items.len() + 1);
            let mut v = json!({
                "id": id, "kind": kind, "lane": "clipboard", "created_at": now - ago,
                "expires_at": null, "favorite": false, "category": null, "text": text,
                "size": text.len(), "link_title": null, "has_thumb": false, "mime": null,
                "source_app": app, "has_icon": false, "source_device": "pc",
            });
            for (k, val) in extra.as_object().unwrap() {
                v[k] = val.clone();
            }
            if let Some(bytes) = app.and_then(|app| std::fs::read(icon_dir.as_ref()?.join(format!("{app}.png"))).ok()) {
                icons.insert(id.clone(), bytes);
                v["has_icon"] = json!(true);
            }
            items.push(v);
            id
        };
        let photos = std::env::var_os("CLOUDWIND_SHOT_PHOTOS_DIR").map(PathBuf::from);
        let mut drawn = 0u32;
        let mut photo = |w: u32, h: u32| {
            drawn += 1;
            let hues = [([255, 140, 70], [200, 60, 120]), ([30, 80, 200], [120, 60, 220]), ([16, 160, 130], [14, 120, 220])];
            let (a, b) = hues[drawn as usize % hues.len()];
            photos
                .as_ref()
                .and_then(|dir| std::fs::read(dir.join(format!("{drawn}.jpg"))).ok())
                .unwrap_or_else(|| art(w, h, a, b, drawn))
        };
        let mut picture = |name: &str, ago: u64, app: Option<&str>, extra: Value, add: &mut dyn FnMut(&str, &str, u64, Option<&str>, Value) -> String| {
            let mut v = json!({"has_thumb": true, "size": 1_482_133, "mime": "image/jpeg"});
            for (key, val) in extra.as_object().unwrap() {
                v[key] = val.clone();
            }
            let kind = if name.ends_with(".mp4") { "video" } else { "image" };
            let id = add(kind, name, ago, app, v);
            images.insert(id, photo(1200, 800));
        };
        picture("sunset-ridge.jpg", 60 * 4, Some("Microsoft Edge"), json!({"categories": ["c2"], "favorite": true}), &mut add);
        add("text", "Make it feel inevitable.", 60 * 11, Some("Notion"), json!({}));
        add("code", "fn main() {\n    let items = load_shelf();\n    for item in items.iter().filter(|i| i.favorite) {\n        println!(\"{}\", item.title);\n    }\n}", 60 * 20, Some("Visual Studio Code"), json!({"categories": ["c1"]}));
        add("color", "#D9613A", 60 * 25, Some("Figma"), json!({"categories": ["c3"]}));
        picture("https://www.nasa.gov/webb", 60 * 40, Some("Microsoft Edge"), json!({"kind": "link", "link_title": "Webb's view of the Carina Nebula", "mime": null}), &mut add);
        add("text", "Hi Sam,\n\nJust following up on my last message about the quarterly review. Could we move it to Thursday afternoon? I have the numbers ready and would like to go through them with everybody in the room.", 3_600, Some("Outlook"), json!({"favorite": true}));
        picture("kyoto-morning.jpg", 3_600 * 2, None, json!({"source_device": "Pixel 8"}), &mut add);
        add("file", "Quarterly report.pdf", 3_600 * 3, None, json!({"size": 3_670_016, "mime": "application/pdf", "source_device": "Pixel 8", "categories": ["c1"]}));
        add("text", "East entrance, next to the bike racks. Bring the blue bag.", 3_600 * 4, Some("Maps"), json!({}));
        picture("court-at-night.mp4", 3_600 * 5, None, json!({"pending_file": true, "size": 68_204_551, "source_device": "Work laptop"}), &mut add);
        add("code", "cargo test -p cloudwind-agent --features shelf", 3_600 * 6, Some("Windows Terminal"), json!({}));
        add("secret", "", 3_600 * 7, Some("Bitwarden"), json!({"kind": "text", "secret_concealed": true, "secret_label": "API key"}));
        add("link", "https://github.com/slint-ui/slint/releases", 3_600 * 8, Some("Microsoft Edge"), json!({}));
        picture("window-seat.jpg", 3_600 * 9, Some("Snipping Tool"), json!({"categories": ["c2"]}), &mut add);
        add("color", "#2F5D50", 3_600 * 12, Some("Figma"), json!({"categories": ["c3"]}));
        add("file", "Design notes with a rather long name for a document.docx", DAY, Some("File Explorer"), json!({"size": 48_211}));
        picture("harbour.jpg", DAY + 100, None, json!({"source_device": "Pixel 8"}), &mut add);
        add("text", "Milk, eggs, coffee beans, and a new phone charger", DAY + 900, Some("Notepad"), json!({"custom_title": "Shopping"}));
        picture("feather.jpg", DAY * 2, Some("Microsoft Edge"), json!({"categories": ["c2"]}), &mut add);
        add("color", "#F2D8B4", DAY * 3, Some("Figma"), json!({"categories": ["c3"]}));
        for i in 0..40 {
            add("text", &format!("Clipboard note {i}: the quick brown fox jumps over the lazy dog."), DAY * 4 + i * 600, Some("Notepad"), json!({}));
        }
        drop(picture);
        drop(photo);
        Self { items, images, icons }
    }

    fn query<'a>(q: &'a str, key: &str) -> Option<&'a str> {
        q.split('&').find_map(|kv| kv.strip_prefix(key)?.strip_prefix('='))
    }
}

impl library::Backend for Fake {
    fn get(&self, path: &str) -> Result<Vec<u8>> {
        let (path, q) = path.split_once('?').unwrap_or((path, ""));
        let v = match path {
            "/api/settings" => json!({ "shelf": { "clipboard_capture": true } }),
            "/api/shelf/devices" => json!([
                { "id": "phone", "alias": "Pixel 8", "online": true, "can_send": true },
                { "id": "laptop", "alias": "Work laptop", "online": false, "can_send": false },
            ]),
            "/api/shelf/overview" => json!({
                "rev": 1,
                "counts": { "history": self.items.len(), "favorites": 2, "all": self.items.len(), "quick_send": 2 },
                "categories": [
                    { "id": "c1", "name": "Project files", "count": 4, "shared": true, "cloud": true, "color": "#1A2B45" },
                    { "id": "c2", "name": "Reference photos", "count": 26, "shared": true, "cloud": true, "color": "#3E1D24" },
                    { "id": "c3", "name": "Palette", "count": 6, "shared": true, "cloud": false, "color": "#1B3328" },
                    { "id": "c4", "name": "Draft replies", "count": 3, "shared": false, "cloud": false },
                    { "id": "c5", "name": "Private", "count": 0, "shared": true, "cloud": true, "color": "#282442", "lock": "closed" },
                ],
                "colors": [
                    { "name": "Navy", "hex": "#1A2B45" }, { "name": "Wine", "hex": "#3E1D24" },
                    { "name": "Pine", "hex": "#1B3328" }, { "name": "Teal", "hex": "#18353B" },
                    { "name": "Slate", "hex": "#262F3D" }, { "name": "Indigo", "hex": "#282442" },
                    { "name": "Rose", "hex": "#3D2433" }, { "name": "Terracotta", "hex": "#40271E" },
                    { "name": "Ochre", "hex": "#3A2E1B" }, { "name": "Olive", "hex": "#2B3321" },
                ],
            }),
            "/api/shelf/items" => {
                let kind = Self::query(q, "type").unwrap_or("");
                let tab = Self::query(q, "tab").unwrap_or("").replace("%3A", ":");
                let search = Self::query(q, "q").unwrap_or("").to_lowercase();
                let matches: Vec<&Value> = self
                    .items
                    .iter()
                    .filter(|i| kind.is_empty() || i["kind"] == kind || (kind == "text" && i["kind"] == "code"))
                    .filter(|i| match tab.strip_prefix("cat:") {
                        Some(id) => i["categories"].as_array().is_some_and(|all| all.iter().any(|c| c == id)),
                        None => tab != "favorites" || i["favorite"] == true,
                    })
                    .filter(|i| match Self::query(q, "where") {
                        Some("away") => i["pending_file"] == true,
                        Some("here") => i["pending_file"] != true,
                        _ => true,
                    })
                    .filter(|i| search.is_empty() || i["text"].as_str().unwrap().to_lowercase().contains(&search))
                    .collect();
                let offset: usize = Self::query(q, "offset").and_then(|v| v.parse().ok()).unwrap_or(0);
                let limit: usize = Self::query(q, "limit").and_then(|v| v.parse().ok()).unwrap_or(100);
                let page: Vec<&Value> = matches.iter().skip(offset).take(limit).copied().collect();
                json!({ "rev": 1, "total": matches.len(), "offset": offset, "items": page })
            }
            p => {
                let rest = p.strip_prefix("/api/shelf/items/").ok_or_else(|| anyhow!("404"))?;
                let (id, sub) = rest.split_once('/').unwrap_or((rest, ""));
                let item = self.items.iter().find(|i| i["id"] == id).ok_or_else(|| anyhow!("404"))?;
                match sub {
                    "" => {
                        let mut d = item.clone();
                        d["full_text"] = item["text"].clone();
                        d["truncated"] = json!(false);
                        let file = matches!(item["kind"].as_str(), Some("image" | "file" | "video"));
                        d["path"] = if file { json!(format!("C:\\Users\\you\\Downloads\\Cloudwind\\{}", item["text"].as_str().unwrap())) } else { Value::Null };
                        d["file_exists"] = json!(file);
                        if item["kind"] == "image" {
                            d["pixels"] = json!([1800, 1200]);
                            d["drive"] = json!("backed_up");
                        }
                        d
                    }
                    "icon" => return self.icons.get(id).cloned().ok_or_else(|| anyhow!("404")),
                    "thumb" | "preview" => return self.images.get(id).cloned().ok_or_else(|| anyhow!("404")),
                    _ => return Err(anyhow!("404")),
                }
            }
        };
        Ok(serde_json::to_vec(&v)?)
    }

    fn post(&self, _path: &str, _body: &Value) -> Result<Vec<u8>> {
        Ok(b"{\"ok\":true}".to_vec())
    }

    fn wait_events(&self, since: u64) -> Result<u64> {
        if since == 0 {
            return Ok(1);
        }
        loop {
            std::thread::sleep(Duration::from_secs(3600));
        }
    }
}

// ---- rendering ---------------------------------------------------------------------------------

type Queue = Arc<Mutex<mpsc::Sender<Box<dyn FnOnce() + Send>>>>;

/// Run posted UI work until the controller and its workers go quiet.
fn pump(rx: &mpsc::Receiver<Box<dyn FnOnce() + Send>>) {
    loop {
        slint::platform::update_timers_and_animations();
        match rx.recv_timeout(Duration::from_millis(160)) {
            Ok(job) => job(),
            Err(_) => break,
        }
    }
    // Let animations (detail panel, scroll easing, toast) settle.
    for _ in 0..12 {
        std::thread::sleep(Duration::from_millis(30));
        slint::platform::update_timers_and_animations();
        while let Ok(job) = rx.try_recv() {
            job();
        }
    }
}

fn draw() -> (u32, u32, Vec<PremultipliedRgbaColor>) {
    slint::platform::update_timers_and_animations();
    let win = WINDOW.with(|w| w.borrow().clone()).expect("window");
    let size = win.size();
    win.request_redraw();
    let mut buf = vec![PremultipliedRgbaColor::default(); (size.width * size.height) as usize];
    win.draw_if_needed(|r| {
        r.render(&mut buf, size.width as usize);
    });
    (size.width, size.height, buf)
}

fn save(path: &PathBuf) -> Result<()> {
    let (w, h, buf) = draw();
    let rgba = buf.iter().flat_map(|p| [p.red, p.green, p.blue, 255]).collect();
    image::RgbaImage::from_raw(w, h, rgba).ok_or_else(|| anyhow!("buffer"))?.save(path)?;
    println!("Saved {}", path.display());
    Ok(())
}

fn click(x: f32, y: f32, button: PointerEventButton) {
    let win = WINDOW.with(|w| w.borrow().clone()).expect("window");
    let position = LogicalPosition::new(x, y);
    win.dispatch_event(WindowEvent::PointerMoved { position });
    win.dispatch_event(WindowEvent::PointerPressed { position, button });
    win.dispatch_event(WindowEvent::PointerReleased { position, button });
}

fn main() -> Result<()> {
    slint::platform::set_platform(Box::new(Headless)).map_err(|e| anyhow!("{e}"))?;
    let out = std::env::var_os("CLOUDWIND_SHOTS_DIR").map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/screenshots/desktop"));
    std::fs::create_dir_all(&out)?;

    let window = MainWindow::new()?;
    brand::attach(&window);
    notifications::attach(&window);
    window.window().set_size(LogicalSize::new(1180.0, 760.0));
    let settings = window.global::<SettingsState>();
    settings.set_cloud_account("signed_in".into());
    settings.set_cloud_enabled(true);
    settings.set_cloud_activity("Up to date · 2 min ago".into());
    settings.set_shelf_available(true);
    let (tx, rx) = mpsc::channel::<Box<dyn FnOnce() + Send>>();
    let queue: Queue = Arc::new(Mutex::new(tx));
    let poster: library::Poster = Arc::new(move |f| queue.lock().unwrap().send(f).is_ok());
    let _lib = library::install(&window, Arc::new(Fake::new()), poster);
    window.show()?;
    pump(&rx);
    let theme = window.global::<DesktopTheme>();
    let state = window.global::<LibraryState>();
    let shot = |name: &str| -> Result<()> {
        // The page reports its size during the first layout pass; render once so it does.
        draw();
        pump(&rx);
        save(&out.join(format!("library-{name}.png")))
    };
    let picture = "it-001";

    shot("grid")?;
    anyhow::ensure!(
        slint::Model::iter(&state.get_cards()).any(|card| !card.id.is_empty()),
        "Library grid did not populate after layout"
    );
    theme.set_dark(true);
    shot("grid-dark")?;

    // The pointer on a picture, and several chosen cards.
    let card = LogicalPosition::new(212.0 + 28.0 + 100.0, 36.0 + 92.0 + 90.0);
    WINDOW.with(|w| w.borrow().clone()).expect("window").dispatch_event(WindowEvent::PointerMoved { position: card });
    state.invoke_card_clicked("it-002".into(), true, false);
    state.invoke_card_clicked("it-003".into(), true, false);
    state.invoke_card_clicked("it-007".into(), true, false);
    shot("selection-dark")?;
    theme.set_dark(false);
    shot("selection")?;
    state.invoke_clear_selection();

    // The menu of a card, and the collections in it.
    click(card.x, card.y, PointerEventButton::Right);
    shot("menu")?;
    state.invoke_pick_menu("page:add".into());
    shot("menu-collections")?;
    state.invoke_close_menu();
    click(100.0, 262.0, PointerEventButton::Right);
    shot("menu-collection")?;
    state.invoke_pick_menu("page:color".into());
    shot("menu-color")?;
    state.invoke_close_menu();

    // One item, large.
    for (name, id) in [
        ("picture", picture),
        ("text", "it-006"),
        ("code", "it-003"),
        ("link", "it-005"),
        ("file", "it-008"),
        ("color", "it-004"),
        ("away", "it-010"),
        ("secret", "it-012"),
    ] {
        state.invoke_open_preview(id.into());
        shot(&format!("preview-{name}"))?;
        if matches!(name, "picture" | "text" | "code") {
            theme.set_dark(true);
            shot(&format!("preview-{name}-dark"))?;
            theme.set_dark(false);
        }
    }
    state.invoke_close_preview();

    // Filters, search and what an empty page says.
    state.invoke_select_type("color".into());
    shot("colors")?;
    state.invoke_select_type("".into());
    state.set_search("zzz".into());
    state.invoke_search_edited("zzz".into());
    std::thread::sleep(Duration::from_millis(200));
    shot("no-matches")?;
    state.invoke_select_tab("cat:c2".into());
    shot("collection")?;
    state.invoke_select_tab("cat:c5".into());
    shot("locked")?;
    state.invoke_select_tab("history".into());
    state.invoke_open_new_clip();
    shot("new-note")?;
    state.invoke_cancel_editor();

    // Only the icons, and the smallest window.
    window.global::<SidebarState>().set_compact(true);
    shot("compact")?;
    theme.set_dark(true);
    shot("compact-dark")?;
    theme.set_dark(false);
    window.window().set_size(LogicalSize::new(720.0, 500.0));
    shot("compact-narrow")?;
    window.global::<SidebarState>().set_compact(false);
    shot("narrow")?;
    state.invoke_open_preview(picture.into());
    shot("narrow-preview")?;
    Ok(())
}

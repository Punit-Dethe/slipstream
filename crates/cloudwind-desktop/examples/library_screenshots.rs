//! Headless screenshots of the Library page with fake data, rendered by Slint's software
//! renderer into `docs/screenshots/desktop/`. The real controller (`src/library.rs`) drives the
//! UI; only the agent is replaced by canned JSON.
//!
//! Usage: `cargo run -p cloudwind-desktop --example library_screenshots`

#[allow(dead_code, unused_imports)]
#[path = "../src/library.rs"]
mod library;
#[path = "../src/notifications.rs"]
mod notifications;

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
        add("text", "Hi Sam,\n\nJust following up on my last message about the quarterly review. Could we move it to Thursday afternoon?", 60 * 4, Some("Outlook"), json!({}));
        let p1 = add("image", "sunset-ridge.png", 60 * 11, Some("Microsoft Edge"), json!({"has_thumb": true, "size": 482_133, "mime": "image/png"}));
        add("color", "#F5A353", 60 * 25, Some("Figma"), json!({}));
        add("link", "https://www.rust-lang.org/learn", 60 * 40, Some("Microsoft Edge"), json!({"link_title": "Learn Rust"}));
        add("code", "fn main() {\n    let items = load_shelf();\n    for item in items.iter().filter(|i| i.favorite) {\n        println!(\"{}\", item.title);\n    }\n}", 3_600, Some("Visual Studio Code"), json!({"favorite": true}));
        let p2 = add("image", "Screenshot 2026-12-04.png", 3_600 * 2, Some("Snipping Tool"), json!({"has_thumb": true, "size": 1_204_551, "mime": "image/png"}));
        add("file", "Quarterly report.pdf", 3_600 * 3, None, json!({"size": 3_670_016, "mime": "application/pdf", "lane": "quick_send", "source_device": "Pixel 8", "expires_at": now + 3_600 * 20}));
        add("color", "#C83B79", 3_600 * 4, Some("Figma"), json!({}));
        add("text", "Meet at the east entrance, next to the bike racks.", 3_600 * 5, Some("Maps"), json!({}));
        add("link", "https://github.com/slint-ui/slint/releases", 3_600 * 6, Some("Microsoft Edge"), json!({}));
        add("code", "cargo test -p cloudwind-agent --features shelf", 3_600 * 7, Some("Windows Terminal"), json!({}));
        let p3 = add("image", "IMG_2031.jpg", 3_600 * 9, None, json!({"has_thumb": true, "size": 2_811_002, "mime": "image/jpeg", "lane": "quick_send", "source_device": "Pixel 8", "expires_at": now + 3_600 * 5}));
        add("color", "#3478F6", 3_600 * 12, Some("Figma"), json!({}));
        add("text", "Remember to buy: milk, eggs, coffee beans, and a new phone charger.", 86_400 + 100, Some("Notepad"), json!({}));
        add("file", "design-notes.docx", 86_400 * 2, Some("File Explorer"), json!({"size": 48_211, "mime": "application/vnd.openxmlformats-officedocument.wordprocessingml.document"}));
        add("color", "#30D158", 86_400 * 3, Some("Figma"), json!({}));
        for i in 0..40 {
            add("text", &format!("Clipboard note {i}: the quick brown fox jumps over the lazy dog."), 86_400 * 4 + i * 600, Some("Notepad"), json!({}));
        }
        images.insert(p1, art(900, 600, [255, 140, 70], [200, 60, 120], 1));
        images.insert(p2, art(1200, 760, [30, 80, 200], [120, 60, 220], 3));
        images.insert(p3, art(700, 900, [16, 160, 130], [14, 120, 220], 0));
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
                "counts": { "history": self.items.len(), "favorites": 1, "all": self.items.len(), "quick_send": 2 },
                "categories": [
                    { "id": "c1", "name": "Project files", "count": 4, "shared": true },
                    { "id": "c2", "name": "Palette", "count": 6, "shared": true, "cloud": false },
                    { "id": "c3", "name": "Draft replies", "count": 3, "shared": false },
                ],
            }),
            "/api/shelf/items" => {
                let kind = Self::query(q, "type").unwrap_or("");
                let search = Self::query(q, "q").unwrap_or("").to_lowercase();
                let matches: Vec<&Value> = self
                    .items
                    .iter()
                    .filter(|i| kind.is_empty() || i["kind"] == kind || (kind == "text" && i["kind"] == "code"))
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
        match rx.recv_timeout(Duration::from_millis(400)) {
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

fn save(path: &PathBuf) -> Result<()> {
    slint::platform::update_timers_and_animations();
    let win = WINDOW.with(|w| w.borrow().clone()).expect("window");
    let size = win.size();
    win.request_redraw();
    let mut buf = vec![PremultipliedRgbaColor::default(); (size.width * size.height) as usize];
    win.draw_if_needed(|r| {
        r.render(&mut buf, size.width as usize);
    });
    let mut rgba = Vec::with_capacity(buf.len() * 4);
    for p in buf {
        rgba.extend_from_slice(&[p.red, p.green, p.blue, 255]);
    }
    let img = image::RgbaImage::from_raw(size.width, size.height, rgba).ok_or_else(|| anyhow!("buffer"))?;
    img.save(path)?;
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
    notifications::attach(&window);
    window.window().set_size(LogicalSize::new(1180.0, 760.0));
    let (tx, rx) = mpsc::channel::<Box<dyn FnOnce() + Send>>();
    let queue: Queue = Arc::new(Mutex::new(tx));
    let poster: library::Poster = Arc::new(move |f| queue.lock().unwrap().send(f).is_ok());
    let _lib = library::install(&window, Arc::new(Fake::new()), poster);
    window.set_page("library".into());
    window.show()?;
    pump(&rx);
    // The grid reports its size during the first layout pass; render once so it does.
    save(&out.join("library-grid.png"))?;
    pump(&rx);
    let state = window.global::<LibraryState>();
    anyhow::ensure!(
        slint::Model::iter(&state.get_cards()).any(|card| !card.id.is_empty()),
        "Library grid did not populate after layout"
    );
    save(&out.join("library-grid.png"))?;

    // Text item selected: detail panel with the full text.
    state.invoke_card_clicked("it-001".into(), 0);
    pump(&rx);
    save(&out.join("library-detail-text.png"))?;

    // Image with preview.
    state.invoke_card_clicked("it-002".into(), 1);
    pump(&rx);
    save(&out.join("library-detail-image.png"))?;

    // Link and colour.
    state.invoke_card_clicked("it-004".into(), 3);
    pump(&rx);
    save(&out.join("library-detail-link.png"))?;
    state.invoke_card_clicked("it-003".into(), 2);
    pump(&rx);
    save(&out.join("library-detail-color.png"))?;

    // Right-click menu on the first card (grid starts at sidebar 200 + padding 16, below the
    // search and tab rows).
    state.invoke_close_detail();
    pump(&rx);
    click(320.0, 210.0, PointerEventButton::Right);
    pump(&rx);
    save(&out.join("library-menu.png"))?;
    click(1100.0, 700.0, PointerEventButton::Left); // close the menu
    pump(&rx);

    // Show the category switches in the private and Wi-Fi-only states.
    click(830.0, 111.0, PointerEventButton::Right);
    pump(&rx);
    save(&out.join("library-category-menu.png"))?;
    click(860.0, 254.0, PointerEventButton::Left);
    pump(&rx);
    save(&out.join("library-category-delete.png"))?;
    click(1100.0, 700.0, PointerEventButton::Left);
    pump(&rx);

    click(725.0, 111.0, PointerEventButton::Right);
    pump(&rx);
    save(&out.join("library-category-cloud-off.png"))?;
    click(1100.0, 700.0, PointerEventButton::Left);
    pump(&rx);

    // Type filter + search.
    state.invoke_select_type("color".into());
    pump(&rx);
    save(&out.join("library-filter-colors.png"))?;
    state.invoke_select_type("".into());
    state.set_search("zzz".into());
    state.invoke_search_edited("zzz".into());
    std::thread::sleep(Duration::from_millis(200));
    pump(&rx);
    save(&out.join("library-no-matches.png"))?;
    state.set_search("".into());
    state.invoke_search_edited("".into());
    std::thread::sleep(Duration::from_millis(200));
    pump(&rx);

    // Narrow window: the grid reflows to fewer columns.
    window.window().set_size(LogicalSize::new(760.0, 640.0));
    pump(&rx);
    save(&out.join("library-narrow.png"))?;
    Ok(())
}

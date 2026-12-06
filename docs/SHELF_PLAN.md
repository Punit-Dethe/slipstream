# Cloudwind Shelf: orchestration plan

This document is self-contained. It is written for an orchestrator that has **no prior context** and will split the
work across parallel agents. Read sections 0 to 5 fully, then execute the work packages in section 6 in the order given
by the waves in section 7.

---

## 0. Rules for the orchestrator and every agent

1. **Read first:** `README.md`, `docs/DIRECTION.md`, `docs/TESTING.md`. Then the files named in section 1.
2. **Branching:** all work lands on the designated development branch (`claude/clever-noether-4ty5oc`). Parallel agents
   should use isolated git worktrees and the orchestrator merges them into that branch. Do not push any other branch and
   do not open pull requests unless the user asks.
3. **File ownership:** each work package (WP) owns the files listed under "Owns". Do not edit files owned by another WP.
   If you need a change in a file you do not own, add it to your report as a request and keep going. Only the
   orchestrator edits the shared contracts in `cloudwind-shelf-core` after Wave 0.
4. **Do not regress existing behavior.** `cargo test --workspace` must pass before and after every WP. Keep the release
   profile in the root `Cargo.toml` (`opt-level = "s"`, thin LTO, strip). Memory and binary size matter for this project.
5. **The container is Linux.** Windows-only code (`#[cfg(windows)]`) cannot be run here. For every Windows-only WP:
   keep the OS calls in thin functions, put all decision logic in pure functions that are unit-tested on Linux, make the
   crate compile on Linux with stubs, and deliver a **manual test checklist** the user runs on their Windows PC. Try
   `cargo check --target x86_64-pc-windows-msvc` or `-gnu` if the target can be installed; report honestly if it cannot.
   Never claim a Windows behavior works unless it was run on Windows.
6. **Security and privacy are part of done.** See section 9. No secrets in the repo. No network calls that the user did
   not opt in to.
7. **Report format for each WP:** what changed (files), how it was verified (commands and output summary), what was not
   verified, open questions. Be explicit about anything skipped.

---

## 1. What exists today (repo map)

```
Cargo.toml                       Rust workspace
crates/cloudwind-core/           crypto + file format (XChaCha20-Poly1305, library key, SHA-256 helpers)
crates/cloudwind-agent/          the PC agent (Rust, std threads, no async runtime)
  src/lib.rs                     CLI (clap), daemon(), run_desktop_app() (the tray app entry), run_cli()
  src/bin/cloudwind-app.rs       Windows GUI-subsystem binary: calls run_desktop_app()
  src/lan.rs                     direct phone->PC receiver: rustls, port 47615, pinned self-signed cert,
                                 plan/receive protocol, resume, SHA-256 verification
  src/drops.rs                   Send-to-PC: DropStore (drops.json), DropItem{id,name,path,size,sha256,mode,source,
                                 received_at,saved_at}, DropMode{Save,Quick}, place/promote/delete_quick/
                                 sweep_expired/snapshot. Quick Send files live in <receive_dir>/Temp with a TTL
                                 (default 24h, min 5 min, max 30 days). Save files are permanent in <receive_dir>.
  src/web.rs                     local dashboard HTTP API on 127.0.0.1:47616 (GET /, /api/status, /api/drops, POST
                                 /api/drops/{save,delete,open,reveal}, /api/settings, /api/pair, ...)
  src/ui.html                    (retired 2026-12: the desktop app replaced the browser dashboard; see DASHBOARD_RETIREMENT.md)
  src/runtime.rs                 shared live state: Runtime (recent activity, settings, shutdown, trim_memory(),
                                 open_target(), reveal_in_folder())
  src/tray.rs                    Windows-only system tray (tray-icon + windows-sys Win32 message loop)
  src/state.rs, install.rs, autostart.rs  LAN transfer staging and Windows setup
worker/                          Cloudflare Worker (TypeScript) + D1 + R2: standalone cloud storage service
android/                         Kotlin / Jetpack Compose app (do not touch unless a WP says so)
```

Facts that matter:
- The agent already ships a **MIT OR Apache-2.0** license (`workspace.package.license`).
- Dependencies are deliberately light (`tiny_http`, `ureq`, `serde`, `rcgen`, `if-addrs`; `tray-icon` + `windows-sys` on
  Windows). **There is no tokio.** New code should follow that style (blocking I/O on threads) unless a WP justifies
  otherwise.
- Existing ports: 47615 (direct receiver, pinned cert), 47616 (local JSON API for the desktop app, loopback only; the browser dashboard is retired).
- Windows is the only platform with prebuilt releases. Linux and macOS build from source.

---

## 2. Product vision

Cloudwind combines two features in one small desktop app:
1. **A shelf**: a floating, Supaste-style window (a wide dropdown "notch/island" at the top-center of the screen) that
   holds everything you send, copy, or drop, with drag-in and drag-out.
2. **AirDrop-style two-way sending**: drop something on the shelf's Quick Send box and it goes to your phone or another
   device. Items from the phone appear on the shelf instantly.

Later (not part of this plan's milestones): a clipboard-manager feature set (category organization, search) and semantic
search over files already on the PC. Everything clipboard/search related stays **local to the PC**.

### 2.1 Reference UX (Supaste, a macOS notch clipboard manager)
The user will attach a screenshot separately. In words:
- A dark, rounded, translucent panel drops from the top-center of the screen (wide, not a hardware notch).
- Top row: a **search field**. Below it a row of **tabs/chips**: star (favorites), a grid icon, a "new" icon, then
  `History 24`, `Prompts 24`, `Colors 24`, `Assets 24`, `Inspirations 24`, and a `+` to add a category. Chips show counts.
  The selected chip is white with dark text.
- Below the tabs: a **horizontal row of cards** (about 130 by 100 px, rounded). Card types seen:
  - **Link:** page preview image as background, title text, source-app icon and relative time ("23 min ago").
  - **Image:** the image fills the card, source-app icon, time and size ("3,5 MB").
  - **Text:** dark card, the text, source-app icon and time.
  - **Color:** a solid fill with the hex value (`#0080FF`) and source-app icon.
  - Videos behave like images (first-frame poster).
- A matching phone layout exists (not part of this plan).

### 2.2 Cloudwind shelf behaviors (locked)
**Opening the shelf:** a global hotkey, hovering the top-center edge of the screen, and auto-reveal when an item
arrives. It also opens in **drag mode** (below). It closes on Esc, click-outside, or after a short idle when it was
auto-revealed. It must **not steal keyboard focus** from the app the user is working in (so paste-targets keep focus).

**Two item lanes with different life cycles** (the cards look the same):
- **Quick Send lane:** temporary items from the phone or another device. Sends follow the Quick Send TTL
  (24h by default). Saving creates a permanent copy in the library while the original keeps its timer.
- **Clipboard lane ("All"):** clipboard history and permanent library copies. Ordinary history keeps the last
  **500 items or 15 days, whichever comes first** (both configurable). Favorites, categorized items and
  permanent copies are exempt from History limits.
- **Categories** (user-created, e.g. Prompts, Colors, Assets, Inspirations): a tag on library items.
  Dropping a Quick Send card on a category saves a copy with that tag. The copy also appears in All.

**Drag-out rules (what the drop target receives):**

| Item kind | Dragged out as |
|---|---|
| image, video, file | the real file (a file list, so Explorer/chat apps receive a file) |
| text | **plain text** only (never a `.txt` file) |
| link | the URL as plain text |
| color | the hex string as plain text |

**Drag mode** (new): while the user is dragging something from any app (a file, image, selected text, a link), moving the
cursor to the top-center hot zone (or over an open shelf) switches the shelf to drag mode. The search row and the tab
pills stay exactly as they are; only the card row changes (redesigned 2026-12-05):
- the cards give way to a large **dashed drop zone** ("Drop files here", "Or drop onto a collection above"). Dropping
  there saves to **History** (the clipboard lane, no category);
- the **History and collection pills** in the tab row become drop targets. Hovering one highlights it and the zone
  reads "Drop to add to collection"; dropping saves into that collection. Pills reach every collection at once (square
  drop cards only showed a few), and the row auto-scrolls while a drag holds near either end; and
- on the right a **fixed Quick Send box**: dropping there sends the item to the connected device (the phone, or
  another paired phone). If several devices are connected, the box shows device chips to choose from.
Dropping on a collection pill saves the item into it. Dropping on Quick Send sends it. Dropping elsewhere or pressing
Esc cancels. When the drag leaves without a drop, a shelf the drag opened closes, and a shelf that was already open
goes back to its cards.

**Opening to the shelf from the phone:** the shelf appears and the new card animates in. On the phone side a notification
with "Open file" and "Show folder" actions (Android has no Dynamic Island).

### 2.3 Non-goals for this plan
macOS and Linux shelf (a later milestone), iOS, semantic search, cloud-relayed PC-to-phone delivery, and phone clipboard sync.

---

## 3. Decisions already made (do not re-open)

| Topic | Decision |
|---|---|
| Shelf UI toolkit | **Slint** (1.19.x; latest checked 1.19.1, 2026-11-24). GPUI rejected (no RAM benefit, pre-1.0). Tauri/webview rejected (RAM). Qt/QML rejected (size). Rune rejected (pre-release). Native-twice rejected for now; the Rust core must stay UI-agnostic so a native macOS shell can replace Slint later. |
| Slint license | Use the **Royalty-Free** option: show the `AboutSlint` widget in an About screen **or** the Slint badge on the download page. Our own source stays MIT/Apache-2.0. |
| Process model | The shelf runs **inside the agent process** (no localhost HTTP between them). |
| Dashboard | ~~Stays **web** (`ui.html`)~~ Retired 2026-12: the on-demand desktop app (`cloudwind-desktop`) is the only UI; see [DASHBOARD_RETIREMENT.md](DASHBOARD_RETIREMENT.md). |
| First platform | **Windows only** for the first milestones. macOS later. |
| LAN protocol | Quick Send uses the Cloudwind LAN connection between the PC and its paired phones. |
| Item kinds | image, video, file, text, link, color. Build order: image, file, video, text, color, link. |
| Videos | The first frame (or whatever the OS thumbnail returns) is enough. |
| Retention | Quick Send: existing TTL. Clipboard: 500 items or 15 days. Categorized: permanent. |
| Link previews | Opt-in only (they need a network request from the PC). |
| Tray | Keep the existing `tray-icon`/Win32 tray on Windows for now; Slint's `SystemTrayIcon` is a later evaluation. |

Slint facts relevant to the design (checked against the Slint changelog/FAQ, late 2026):
- Shipped: `SystemTrayIcon`, multiple windows, popup windows, transparent and frameless windows (transparency fixes for
  Skia and FemtoVG-WGPU in 1.19.0), `Rectangle.backdrop-blur` (blurs content **inside the window only**, Skia and FemtoVG
  renderers), a `renderer-skia-software` CPU renderer feature, a `winit` accessor for raw window handles.
- **Not found:** OS-level drag and drop (drag out to Explorer, accept drops from Explorer), OS-level window blur/acrylic,
  non-activating windows. These are implemented by us in the platform crate (WP-C, WP-D).

---

## 4. Target architecture

### 4.1 New crates (all in the existing workspace)

```
crates/cloudwind-shelf-core/   no UI, no OS code. Item model, ItemStore trait, categories, retention rules,
                               kind detection, events, the ShelfApi trait. SQLite impl lives here behind a feature.
crates/cloudwind-platform/     OS bindings. Windows implementation; compiling stubs on Linux/macOS.
crates/cloudwind-shelf-ui/     Slint UI (.slint files + Rust glue). Depends on shelf-core and platform.
```
`cloudwind-agent` gains an optional cargo feature `shelf` (on for Windows release builds) that depends on `shelf-ui`,
and `shelf-core` and wires them in `daemon()`. The agent must still build and pass tests with `--no-default-features`.
Dependency direction is strictly: `shelf-ui` -> {`shelf-core`, `platform`}; `agent` -> everything; nothing depends on `agent`.

### 4.2 Contracts (WP-A defines these; every other WP codes against them)

```rust
// cloudwind-shelf-core
pub enum Kind { Image, Video, File, Text, Link, Color }
pub enum Lane { QuickSend, Clipboard }
pub struct ItemId(pub String);
pub struct CategoryId(pub String);

pub enum Payload {
    File { path: PathBuf, name: String, size: u64, mime: String, sha256: Option<String> }, // image/video/file
    Text(String),   // Kind::Text
    Url(String),    // Kind::Link
    Hex(String),    // Kind::Color, normalised "#RRGGBB" or "#RRGGBBAA"
}
pub struct Origin { pub device: String /* "pc" or peer alias */, pub app: Option<SourceApp> }
pub struct SourceApp { pub name: String, pub icon_png: Option<Vec<u8>> }
pub struct Item {
    pub id: ItemId, pub kind: Kind, pub lane: Lane, pub payload: Payload, pub origin: Origin,
    pub created_at: u64, pub expires_at: Option<u64>, // None = permanent
    pub favorite: bool, pub category: Option<CategoryId>,
    pub thumb: Option<PathBuf>,                        // cached thumbnail file, if any
    pub link_meta: Option<LinkMeta>,                   // title + preview image, only if the user opted in
}
pub struct Category { pub id: CategoryId, pub name: String, pub position: u32 }

pub enum Query { Lane(Lane), Category(CategoryId), Favorites, All, Search(String) }
pub trait ItemStore: Send + Sync {
    fn list(&self, q: &Query, limit: usize, offset: usize) -> Vec<Item>;
    fn counts(&self) -> Counts;                        // per lane / per category, for tab badges
    fn get(&self, id: &ItemId) -> Option<Item>;
    fn insert(&self, item: NewItem) -> Result<Item>;   // dedupes by (sha256|text hash) within a window
    fn set_category(&self, id: &ItemId, c: Option<CategoryId>) -> Result<()>;
    fn set_favorite(&self, id: &ItemId, fav: bool) -> Result<()>;
    fn delete(&self, id: &ItemId) -> Result<()>;
    fn categories(&self) -> Vec<Category>;
    fn upsert_category(&self, c: Category) -> Result<()>;
    fn sweep(&self, now: u64, policy: &RetentionPolicy) -> usize;   // applies TTL + clipboard 500/15d
    fn subscribe(&self) -> Receiver<ShelfEvent>;
}
pub enum ShelfEvent { Added(ItemId), Removed(ItemId), Changed(ItemId), CountsChanged, DevicesChanged }

// What the UI needs from the rest of the agent (implemented by the agent, faked in UI tests)
pub trait ShelfApi: Send + Sync {
    fn store(&self) -> Arc<dyn ItemStore>;
    fn devices(&self) -> Vec<Device>;                  // paired/discovered send targets
    fn send_to_device(&self, dev: &DeviceId, items: &[ItemId]) -> Result<SendHandle>;
    fn send_progress(&self, h: &SendHandle) -> SendProgress;
    fn settings(&self) -> ShelfSettings;               // hotkey, retention, opt-ins, enabled
    fn open(&self, id: &ItemId); fn reveal(&self, id: &ItemId);
    fn copy_to_clipboard(&self, id: &ItemId);          // text/url/hex as text; files as CF_HDROP
}
```
Kind detection (`detect_kind(&str) -> Kind`, pure, unit-tested): a single `http(s)://` token is a Link; `#RGB`, `#RRGGBB`,
`#RRGGBBAA` (case-insensitive, surrounding whitespace ignored) is a Color; everything else is Text.

```rust
// cloudwind-platform (Windows impl; stubs elsewhere)
pub struct ShelfWindowHandle(/* raw-window-handle */);
pub fn apply_shelf_window_style(h: &ShelfWindowHandle, opts: StyleOpts) -> Result<()>;
    // WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW (no taskbar entry), always-on-top, acrylic/mica blur, rounded corners
pub fn place_top_center(h: &ShelfWindowHandle, size: Size, monitor: MonitorChoice) -> Result<()>; // DPI-aware
pub enum DragPayload { Files(Vec<PathBuf>), Text(String) }
pub fn start_drag(h: &ShelfWindowHandle, p: DragPayload, preview: Option<Image>) -> Result<DragOutcome>;
pub trait DropSink: Send { fn on_enter(&self, p: IncomingDrag); fn on_over(&self, pos: Point);
                            fn on_leave(&self); fn on_drop(&self, p: IncomingDrag, pos: Point); }
pub fn register_drop_target(h: &ShelfWindowHandle, sink: Arc<dyn DropSink>) -> Result<DropGuard>;
pub struct HotZone { /* thin always-present drop-target strip at a screen edge */ }
pub fn create_hot_zone(edge: Edge, thickness_px: u32, on_drag_enter: Box<dyn Fn() + Send>) -> Result<HotZone>;
pub fn register_global_hotkey(spec: &str, cb: Box<dyn Fn() + Send>) -> Result<HotkeyGuard>;
pub fn shell_thumbnail(path: &Path, max: u32) -> Result<Image>;       // IShellItemImageFactory on Windows
pub fn watch_clipboard(cb: Box<dyn Fn(ClipboardSnapshot) + Send>) -> Result<ClipGuard>; // WP-I
pub fn foreground_app() -> Option<SourceApp>;                           // for "source app" on clips
```
`IncomingDrag` exposes what is being dragged without reading large data eagerly (file paths, text, URL, formats).

### 4.3 Storage
- Files live on disk (Quick Send: `<receive_dir>/Temp`; clipboard images and category copies: an app-owned
  `<state_dir>/shelf/` folder). Metadata lives in a SQLite database `<state_dir>/shelf.db` (bundled `rusqlite`).
- **The existing `DropStore` keeps moving files and sweeping Quick Send TTLs** (zero regression risk). It calls the new store
  on place/promote/delete/sweep so `shelf.db` is the single index the UI reads. On first run, import `drops.json` once.
- Thumbnails are cached under `<state_dir>/shelf/thumbs/` and deleted with their item.

### 4.4 Threading
Slint needs one UI thread with an event loop. Today `tray.rs` owns a Win32 message loop. **WP-S1 must establish how the two
coexist** (preferred: create the tray on the Slint/main thread so one loop pumps both; alternative: the shelf on its own
thread). Everything else (receiver, store sweeps, clipboard watcher) stays on std threads and talks to the UI through the
store's `subscribe()` channel and `slint::invoke_from_event_loop`.

### 4.5 Memory goals (proposed, confirm in the spike)
Shelf hidden: add **under 30 MB** private working set to the agent. Shelf visible with 50 cards: **under 90 MB** total
added. When the shelf hides, drop image textures and call the existing `runtime::trim_memory()`. The spike measures three
renderers (software, FemtoVG, Skia) and picks the smallest that renders blur and rounded corners acceptably.

---

## 5. Cross-cutting requirements
- **Item detection and de-duplication:** same file hash or same text within 2 seconds is one item.
- **Accessibility and input:** keyboard navigation of cards (arrows, Enter to copy, Delete to remove, Esc to close);
  respect Windows high-contrast and reduced-motion where Slint allows.
- **Multi-monitor and DPI:** place on the monitor with the cursor (drag mode) or the primary monitor (hotkey); handle
  125/150/200 percent scaling.
- **Fullscreen apps:** hot zone and auto-reveal must not trigger over fullscreen games/video (detect and suppress).
- **Settings** (persisted in the existing config): shelf enabled, hotkey, hot-zone edge/enabled, auto-reveal on arrival,
  clipboard capture enabled, retention numbers, link-preview opt-in, trusted devices.
- **Logging:** use the existing `Runtime::record_info/record_error` activity feed for user-visible events.

---

## 6. Work packages

Each WP lists: goal, **Owns** (files/dirs), inputs, deliverables, acceptance criteria, how it is verified.

### WP-A: Contracts and scaffolding (Wave 0, serial, orchestrator or one agent)
- Goal: create the four crates with the types/traits from section 4.2, compiling on Linux, with fakes and unit tests for
  `detect_kind`, retention math and counts. Add the `shelf` feature to the agent (empty wiring). Add the Linux CI-style
  command list to `docs/TESTING.md`.
- Owns: `crates/cloudwind-shelf-core/**`, new crate skeletons, workspace `Cargo.toml`, agent `Cargo.toml` (feature only).
- Done when: `cargo test --workspace` passes; `cargo build -p cloudwind-agent --no-default-features` still builds; a
  `FakeStore` and `FakeShelfApi` with ~30 sample items of every kind exist for the UI work.

### WP-S1: Windows platform + Slint feasibility spike (Wave 1, GATE G1)
Goal: prove or kill the Slint plan on Windows. Split into three sub-agents that share the spike crate `crates/cloudwind-shelf-ui/examples/spike.rs`:
- **S1a window:** frameless transparent Slint window; no-activation (typing continues in another app while it is shown),
  tool-window (no taskbar), always-on-top, top-center placement with DPI, OS acrylic/mica blur via `window-vibrancy`
  (or direct DWM calls), rounded corners, show/hide with animation, global hotkey, coexisting with `tray.rs` (section 4.4),
  memory measurement for the three renderers (hidden and visible).
- **S1b drag-out:** a Slint card that on mouse-drag starts a native OLE drag: (1) a real file that Explorer and a chat
  app accept; (2) plain text that a text box receives as **text, not a file**. Include a drag preview image.
- **S1c drag-in and drag detection:** register the shelf as an OLE drop target (accept files, text, URLs, bitmaps). Build
  the **hot zone**: a thin always-on-top strip at the top-center that is itself a drop target, so `DragEnter` is the signal
  that a drag is in progress. Verify: dragging a window by its title bar to the top edge (Aero Snap) does **not** open the
  shelf; normal clicks on the top pixel row of maximized windows still work; fullscreen suppression works. If the strip
  approach fails, evaluate a low-level mouse hook plus `GetAsyncKeyState(VK_LBUTTON)` heuristic and report false positives.
- **Gate G1 (pass criteria):** (1) window never takes focus; (2) blur works on Windows 10 and 11 (or a documented fallback);
  (3) file drag-out and text drag-out both work into Explorer, a browser text box and a chat app; (4) file drop-in works;
  (5) drag detection works with no Snap false positives; (6) memory within the section 4.5 goals or a documented new number.
  **On fail:** switch the shelf UI to GPUI + gpui-component using the same `cloudwind-platform` crate, and tell the user.
- Owns: `crates/cloudwind-platform/src/windows/**`, `crates/cloudwind-shelf-ui/examples/**`. Deliverable also includes
  `docs/SPIKE_RESULTS.md` and a Windows manual test checklist.
- Verification: unit tests for geometry/DPI and hot-zone decision logic on Linux; everything else on the user's Windows PC.

### WP-E: Slint shelf UI on fake data (Wave 1, depends on WP-A only)
- Goal: the whole visual design, driven by `FakeShelfApi`, so UI work does not wait for the OS or the network.
- Scope: pill/panel window; search field; tab chips with counts and the `+` add-category flow; horizontal card list
  (virtualized) with six card designs (image, video with play badge, file with extension icon and size, text, link with
  preview image and title, color swatch with hex); source-app icon, relative time, size; hover actions (copy, favorite,
  delete, "move to category", "send to device"); selection and multi-select; empty states; **drag-mode layout** (category drop
  targets in a horizontal scroller with History first, a fixed Quick Send box on the right with device chips and send
  progress); Quick Send TTL countdown on cards; an About screen with the `AboutSlint` widget; light/dark/OLED-dark theme
  tokens matching the app's existing OLED dark palette (see `ui.html` CSS variables).
- Owns: `crates/cloudwind-shelf-ui/ui/**`, `crates/cloudwind-shelf-ui/src/**` (except `examples/`).
- Acceptance: headless screenshots (Slint software renderer or `take_snapshot`) of every state saved under
  `docs/screenshots/shelf/` and reviewed; callbacks are wired to `ShelfApi`; no OS-specific code in this crate except
  through `cloudwind-platform` traits.
- Verification: runs on Linux (screenshots). Interaction timing, blur and drag are verified later on Windows (WP-M).

### WP-F: Item store, categories, retention (Wave 1, depends on WP-A)
- Goal: SQLite `ItemStore` (`rusqlite` bundled, WAL off for simplicity unless needed) with migrations, FTS5 for `Search`,
  counts, categories, favorites, de-duplication, and `sweep()` implementing Quick Send TTL (read from settings) and the
  clipboard policy (500 items or 15 days, exempting favorites and categorized items).
- Also: the `DropStore` bridge (section 4.3) and the one-time `drops.json` import; deleting an item removes its files and
  thumbnails; crash-safe (a half-written file never appears as an item).
- Owns: `crates/cloudwind-shelf-core/src/sqlite/**`, `crates/cloudwind-agent/src/drops.rs` (additive hooks only; keep every
  existing public method and test).
- Acceptance: property/unit tests for retention edge cases (exactly 500 items, 15-day boundary, favorites/categorized exempt),
  concurrency test (insert while sweeping), migration test from a real `drops.json` fixture; `cargo test --workspace` green.

### WP-K: Dashboard redesign (any wave, independent)
- Goal: redesign `ui.html` Overview: a **pipeline** view (Phone -> Cloud (in transit, not storage) -> PC) with counts per
  stage, a throughput-over-time chart, "left to sync", and a **Quick Send / Shelf** section (recent items from the store).
  Keep it a single embedded HTML file, no new runtime dependencies, charts as inline SVG. Keep the existing API
  (`/api/status`, `/api/drops`, `/api/settings`) backward compatible; add endpoints only if needed and test them in `web.rs`.
- Owns: `crates/cloudwind-agent/src/ui.html`, `crates/cloudwind-agent/src/web.rs` (additive).
- Acceptance: screenshots with Playwright (available in the container) at 1280 px and 390 px widths in dark and light, no
  console errors, existing web tests pass.

### WP-G: Thumbnails (Wave 2, depends on WP-A, WP-S1a)
- Goal: `shell_thumbnail` (Windows `IShellItemImageFactory`, covers images and video first frames) with an `image`-crate
  fallback for images on Linux/tests; an async-ish cache (worker thread) writing WebP/PNG to the thumbs folder; placeholder
  until ready. No ffmpeg.
- Owns: `crates/cloudwind-platform/src/windows/thumbs.rs`, `crates/cloudwind-shelf-core/src/thumbs.rs`.

### WP-M: M1 integration (Wave 2, depends on WP-S1 passing G1, WP-E, WP-F, WP-G)
- Goal: wire it all: `daemon()` starts the shelf behind the `shelf` feature; real `ShelfApi` implementation; hotkey, hot zone,
  auto-reveal on arrival; drag-out of every kind per the section 2.2 table; drop-in to categories and History; delete/save/
  promote; Quick Send TTL countdown; settings plumbing; tray menu entry "Open shelf"; Windows release packaging (zip) and the
  Slint attribution on the README/download page; docs (README section, `docs/TESTING.md` manual checklist).
- Owns: `crates/cloudwind-agent/src/lib.rs` shelf wiring, `crates/cloudwind-agent/src/shelf_api.rs` (new), `tray.rs` (menu
  item only), `README.md`, `docs/**`.
- Acceptance: the full manual checklist passes on Windows; the existing receiver and tests are unaffected.

### WP-H: Sending from the PC (Wave 3, depends on WP-M)
- Queue Quick Send items in the agent outbox for delivery over Cloudwind LAN to a paired phone.
- Show progress and allow cancellation. Keep offline transfers queued until the phone checks in.

### WP-L: Android notification for received items (Wave 3, touches `android/`)
- Show a notification after a transfer arrives, with actions appropriate to its type.

### WP-I: Clipboard lane (Wave 3, depends on WP-M)
- Goal: Windows clipboard listener (`AddClipboardFormatListener`), capture text/html-as-text/images (`CF_DIB`/PNG)/file lists
  (`CF_HDROP`), run `detect_kind`, record the source app (`foreground_app`), cache app icons, de-duplicate, **privacy exclusions**
  (honor `ExcludeClipboardContentFromMonitorProcessing` and `CanIncludeInClipboardHistory = 0`, an app blocklist for password
  managers, a pause toggle and hotkey), store images as PNG files in the app folder; for copied file lists store references if
  larger than 50 MB, otherwise copy (confirm default with the user). Settings to enable/disable. Everything local.
- Owns: `crates/cloudwind-platform/src/windows/clipboard.rs`, `crates/cloudwind-shelf-core/src/capture.rs`.
- Acceptance: unit tests for capture-to-item mapping on Linux with synthetic snapshots; manual Windows checklist including a
  password manager copy that must not be captured.

### WP-J: Link previews (Wave 3, opt-in)
- Goal: when enabled, fetch the page title and `og:image` for Link items with a short timeout, size caps, no cookies, no
  redirects off-https, and store `LinkMeta`; failures are silent. A visible per-item "fetching" state and a kill switch.
- Owns: `crates/cloudwind-shelf-core/src/linkmeta.rs`.

### WP-N: macOS port (Wave 4, later)
- `cloudwind-platform/src/macos/**` (non-activating `NSPanel`, vibrancy, `NSDraggingSource`/pasteboard, Quick Look thumbnails)
  and a re-run of the S1 spike criteria on macOS. Out of scope until the user starts it.

### WP-Q: QA and docs (continuous)
- Maintain `docs/TESTING.md` with Linux commands and the Windows manual checklists from each WP; keep `README.md` accurate;
  review each merged WP against section 9.

---

## 7. Waves and dependencies

```
Wave 0:  WP-A                                   (contracts; everything else waits for this)
Wave 1:  WP-S1 (a,b,c)   WP-E   WP-F   WP-K        all parallel
Wave 2:  WP-G   WP-M (needs G1, E, F, G)
Wave 3:  WP-H   WP-I   WP-J   WP-L
Wave 4:  WP-N (macOS)
```
Run Wave 1's four packages concurrently. WP-E, WP-F and WP-K never need Windows. WP-S1's final proof needs the user's
hardware; the orchestrator should prepare the checklists early so the user can test while other work continues.

---

## 8. Definition of done (milestones)

- **M0 (Wave 1):** G1 passes or a documented fallback is chosen; `docs/SPIKE_RESULTS.md` written.
- **M1 (Wave 2):** on Windows, items sent from the phone via the Cloudwind app appear on the shelf; every kind
  renders; file/text/link/color drag-out behaves per the table; drag mode shows categories and the Quick Send box;
  items persist in categories; Quick Send TTL works; dashboard redesigned; memory goals met.
- **M2 (Wave 3 H):** dropping on the Quick Send box delivers to the phone (via the Cloudwind app) with progress.
- **M3 (Wave 3 I, J):** clipboard capture with privacy exclusions; retention 500/15 days; opt-in link previews.

---

## 9. Security, privacy and licensing checklist (applies to every WP)

- Authorize Cloudwind LAN requests using per-phone pairing credentials.
- Sanitize every incoming file name, reject path traversal, enforce size and count caps, clean up partial files, always verify
  SHA-256 locally.
- Clipboard capture is local only, honors Windows' exclusion formats, has a blocklist and a pause control, and is **never**
  synced to another device automatically. Clipboard text is never logged.
- Link previews and any other outbound request from the PC are opt-in and documented in the README.
- Slint: Royalty-Free option, attribution via `AboutSlint` or the download-page badge, no change to our MIT/Apache-2.0 source
  license; record third-party licenses (`cargo about` or a hand-written NOTICE) in the Windows release zip.


---

## 10. Risks and fallbacks

| Risk | Fallback |
|---|---|
| Slint cannot do a no-focus window, OS blur, or native drag cleanly | GPUI + gpui-component with the same `cloudwind-platform` crate (Windows is first-class there; pre-1.0 API) |
| Hot-zone detection conflicts with Aero Snap or maximized windows | Mouse-hook heuristic, or hotkey/edge-hover only with no drag mode |
| Tray message loop and Slint event loop fight | One loop on the main thread, or run the shelf on its own thread |
| Router AP isolation blocks device-to-device traffic | Detect and show a clear message |
| Memory budget missed | Hide releases textures; smaller renderer; lazy-create the window on first use |
| WinUI/SwiftUI would be nicer later | The core stays UI-agnostic; a native shell can replace `shelf-ui` |

---

## 11. Open items to confirm with the user (defaults in brackets)

1. Clipboard file lists: copy into app storage or keep references? [copy if 50 MB or less, reference above that]
2. Default hotkey. [Ctrl+Shift+V, configurable]
3. Quick Send box target when several devices are online. [last used, with device chips to change]
4. Shelf on all monitors or the cursor monitor? [cursor monitor]
5. Should Quick Send items that arrive while the PC is locked auto-reveal when unlocked? [no, badge on tray only]
6. Memory budget numbers in 4.5. [as proposed]

---

## Appendix: existing behaviors to preserve
- Quick Send TTL defaults to 24h and can be set from 5 minutes to 30 days. Drag a temporary card to All or a
  collection, use Save to device, or star it to save a permanent library copy. The temporary card still counts down.
  The copy is exempt from History limits and its files use the shelf's owned storage. `DropStore` is idempotent for
  cloud IDs (`find_cloud_id`).
- Direct receiver semantics (`lan.rs`): the PC is the arbiter, resumable by byte offset, SHA-256 verified before placement.
- The tray menu and `Runtime` shutdown coordination must keep working; `daemon()` single-instance enforcement stays.

## Keyboard search and link previews

Ctrl+Shift+V gives the shelf foreground focus and starts on the cards. The first printable key
starts a search, and the text field handles subsequent input. Card shortcuts are available from
card focus. Hover stays non-activating, so passing through the hot zone while typing leaves input
with the foreground app. To type after a hover open, press Ctrl+F or click the search field. Those
explicit actions use the existing focus handoff and paste-back restoration.

Windows sends keystrokes to the foreground thread. Activating on hover would redirect in-progress
typing where foreground activation succeeds, and Windows may deny activation on pointer movement
alone. A hook installed only over the open shelf would still see keys intended for other apps and
would have to swallow keys or risk delivering them to both apps. It would also add global input
observation, keyboard-layout and IME edge cases, and a hook timeout Windows can remove silently.
The explicit handoff preserves non-activating hover and needs no global keyboard hook.
[Keyboard input](https://learn.microsoft.com/en-us/windows/win32/inputdev/about-keyboard-input),
[foreground activation](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-setforegroundwindow),
[low-level hooks](https://learn.microsoft.com/en-us/windows/win32/winmsg/lowlevelkeyboardproc).

For eligible YouTube links, the existing opt-in preview worker sends a canonical video or playlist
URL to YouTube oEmbed. When YouTube supplies a thumbnail, the worker goes straight to that image.
Videos can fall back to the static `i.ytimg.com/vi/<id>/hqdefault.jpg` thumbnail. The bounded HTML
metadata reader handles remaining fallbacks, including playlist pages that supply social artwork.
Playlist coverage depends on YouTube's public responses. oEmbed is capped at 16 KiB and retries
share the existing page and image time budgets. All image routes use the same guarded fetch, image
writer, downscale, and disk budget.
[oEmbed specification](https://oembed.com/),
[YouTube provider routes](https://github.com/iamcal/oembed/blob/master/providers/youtube.yml),
[Open Graph protocol](https://ogp.me/).

The worker records imagery as `preview` or `favicon` and stores up to 300 characters of normalized
description when supplied by the metadata response. Cards place favicons in a small logo tile.
Legacy images default to `preview`.

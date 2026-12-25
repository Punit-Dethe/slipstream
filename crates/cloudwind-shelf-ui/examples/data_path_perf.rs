//! Session C data-path performance & memory benchmark (headless software renderer + real SQLite).
//!
//! Uses a counting global allocator + Win32 process memory / working-set / CPU / thread counters
//! on disposable SQLite profiles under `%TEMP%`. Never touches the real user profile or steals focus.
//!
//! Usage:
//!   cargo run --release -p cloudwind-shelf-ui --example data_path_perf -- [500|5000|preview|idle|all]

#[cfg(not(windows))]
fn main() {
    eprintln!("data_path_perf measures Windows process memory and timing.");
}

#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    bench::run()
}

#[cfg(windows)]
mod bench {
    use std::{
        alloc::{GlobalAlloc, Layout, System},
        cell::RefCell,
        fs::File,
        io::{BufWriter, Write},
        mem,
        path::{Path, PathBuf},
        rc::Rc,
        sync::{
            atomic::{AtomicUsize, Ordering},
            mpsc, Arc,
        },
        time::{Duration, Instant},
    };

    use cloudwind_shelf_core::{
        sqlite::SqliteStore, CardSize, Category, CategoryId, Device, DeviceId, DeviceType, ItemId,
        ItemStore, Lane, LinkImageKind, LinkMeta, NewItem, Origin, Result as ShelfResult,
        SendHandle, SendProgress, SendState, ShelfApi, ShelfEdge, ShelfSettings, SourceApp,
        TypeFilter,
    };
    use cloudwind_shelf_ui::{CardMetrics, ShelfController, ShelfWindow, ThemeMode};
    use slint::{
        platform::{
            software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType},
            Platform, PlatformError, WindowAdapter, WindowEvent,
        },
        ComponentHandle, LogicalPosition, LogicalSize,
    };
    use windows_sys::Win32::{
        Foundation::{CloseHandle, FILETIME, INVALID_HANDLE_VALUE},
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD,
                THREADENTRY32,
            },
            Memory::{GetProcessHeap, HeapCompact, SetProcessWorkingSetSizeEx},
            ProcessStatus::{
                GetProcessMemoryInfo, QueryWorkingSet, PROCESS_MEMORY_COUNTERS_EX,
                PSAPI_WORKING_SET_INFORMATION,
            },
            Threading::{GetCurrentProcess, GetCurrentProcessId, GetProcessTimes},
        },
    };

    const NOW: u64 = 1_800_000_000;

    // ── Counting global allocator ────────────────────────────────────────────────────────────────

    struct CountingAlloc;

    static LIVE_BYTES: AtomicUsize = AtomicUsize::new(0);
    static PEAK_BYTES: AtomicUsize = AtomicUsize::new(0);
    static ALLOC_COUNT: AtomicUsize = AtomicUsize::new(0);
    static ALLOC_BYTES: AtomicUsize = AtomicUsize::new(0);

    #[global_allocator]
    static GLOBAL: CountingAlloc = CountingAlloc;

    fn update_peak(now: usize) {
        let mut prev = PEAK_BYTES.load(Ordering::Relaxed);
        while now > prev {
            match PEAK_BYTES.compare_exchange_weak(
                prev,
                now,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(p) => prev = p,
            }
        }
    }

    unsafe impl GlobalAlloc for CountingAlloc {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            let ptr = System.alloc(layout);
            if !ptr.is_null() {
                let sz = layout.size();
                let live = LIVE_BYTES.fetch_add(sz, Ordering::Relaxed) + sz;
                update_peak(live);
                ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
                ALLOC_BYTES.fetch_add(sz, Ordering::Relaxed);
            }
            ptr
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            LIVE_BYTES.fetch_sub(layout.size(), Ordering::Relaxed);
            System.dealloc(ptr, layout);
        }

        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            let new_ptr = System.realloc(ptr, layout, new_size);
            if !new_ptr.is_null() {
                let old_size = layout.size();
                if new_size >= old_size {
                    let delta = new_size - old_size;
                    let live = LIVE_BYTES.fetch_add(delta, Ordering::Relaxed) + delta;
                    update_peak(live);
                } else {
                    LIVE_BYTES.fetch_sub(old_size - new_size, Ordering::Relaxed);
                }
                ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
                ALLOC_BYTES.fetch_add(new_size, Ordering::Relaxed);
            }
            new_ptr
        }
    }

    #[derive(Clone, Copy)]
    struct AllocMark {
        live: usize,
        count: usize,
        bytes: usize,
    }

    fn alloc_mark() -> AllocMark {
        let live = LIVE_BYTES.load(Ordering::Relaxed);
        PEAK_BYTES.store(live, Ordering::Relaxed);
        AllocMark {
            live,
            count: ALLOC_COUNT.load(Ordering::Relaxed),
            bytes: ALLOC_BYTES.load(Ordering::Relaxed),
        }
    }

    #[derive(Clone, Copy)]
    struct AllocDelta {
        live_delta: isize,
        peak_over_start: usize,
        allocs: usize,
        bytes_churned: usize,
    }

    fn alloc_since(m: AllocMark) -> AllocDelta {
        let live = LIVE_BYTES.load(Ordering::Relaxed);
        let peak = PEAK_BYTES.load(Ordering::Relaxed);
        AllocDelta {
            live_delta: live as isize - m.live as isize,
            peak_over_start: peak.saturating_sub(m.live),
            allocs: ALLOC_COUNT.load(Ordering::Relaxed).saturating_sub(m.count),
            bytes_churned: ALLOC_BYTES.load(Ordering::Relaxed).saturating_sub(m.bytes),
        }
    }

    // ── Win32 process metrics ────────────────────────────────────────────────────────────────────

    #[derive(Clone, Copy, Debug)]
    struct ProcMem {
        private_bytes: usize,
        private_ws: usize,
        total_ws: usize,
        peak_ws: usize,
        rust_live: usize,
        threads: u32,
    }

    fn query_private_ws() -> usize {
        // QueryWorkingSet returns an array of PSAPI_WORKING_SET_BLOCK (1 usize each).
        // Bit 8 (0x100) is `Shared` (1 = shared, 0 = private).
        let proc = unsafe { GetCurrentProcess() };
        let mut cap = 16_384usize;
        for _ in 0..5 {
            let mut buf = vec![0usize; cap + 1];
            let byte_size = (buf.len() * mem::size_of::<usize>()) as u32;
            let ok = unsafe { QueryWorkingSet(proc, buf.as_mut_ptr().cast(), byte_size) };
            let count = unsafe { (*(buf.as_ptr() as *const PSAPI_WORKING_SET_INFORMATION)).NumberOfEntries };
            if ok != 0 {
                let blocks = &buf[1..=count.min(cap)];
                let private_pages = blocks.iter().filter(|&&b| (b & 0x100) == 0).count();
                return private_pages * 4096;
            }
            cap = (count + 4096).max(cap * 2);
        }
        0
    }

    fn thread_count() -> u32 {
        unsafe {
            let pid = GetCurrentProcessId();
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
            if snap == INVALID_HANDLE_VALUE {
                return 0;
            }
            let mut entry = THREADENTRY32 {
                dwSize: mem::size_of::<THREADENTRY32>() as u32,
                ..mem::zeroed()
            };
            let mut count = 0u32;
            if Thread32First(snap, &mut entry) != 0 {
                loop {
                    if entry.th32OwnerProcessID == pid {
                        count += 1;
                    }
                    if Thread32Next(snap, &mut entry) == 0 {
                        break;
                    }
                }
            }
            CloseHandle(snap);
            count
        }
    }

    fn cpu_time_us() -> u64 {
        unsafe {
            let mut creation = FILETIME::default();
            let mut exit = FILETIME::default();
            let mut kernel = FILETIME::default();
            let mut user = FILETIME::default();
            if GetProcessTimes(
                GetCurrentProcess(),
                &mut creation,
                &mut exit,
                &mut kernel,
                &mut user,
            ) == 0
            {
                return 0;
            }
            let to_u64 = |ft: FILETIME| ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64);
            (to_u64(kernel) + to_u64(user)) / 10
        }
    }

    fn proc_mem() -> ProcMem {
        let mut c = PROCESS_MEMORY_COUNTERS_EX::default();
        let size = mem::size_of_val(&c) as u32;
        c.cb = size;
        unsafe { GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut c).cast(), size) };
        let rust_live = LIVE_BYTES.load(Ordering::Relaxed);
        let private_ws = query_private_ws();
        let threads = thread_count();
        ProcMem {
            private_bytes: c.PrivateUsage,
            private_ws,
            total_ws: c.WorkingSetSize,
            peak_ws: c.PeakWorkingSetSize,
            rust_live,
            threads,
        }
    }

    fn trim_memory() {
        unsafe {
            let heap = GetProcessHeap();
            if !heap.is_null() {
                HeapCompact(heap, 0);
            }
            SetProcessWorkingSetSizeEx(GetCurrentProcess(), usize::MAX, usize::MAX, 0);
        }
    }

    fn mib(b: usize) -> f64 {
        b as f64 / (1024.0 * 1024.0)
    }

    fn kib(b: usize) -> f64 {
        b as f64 / 1024.0
    }

    fn signed_kib(b: isize) -> f64 {
        b as f64 / 1024.0
    }

    fn median_p95(mut v: Vec<u64>) -> (u64, u64, u64, u64) {
        if v.is_empty() {
            return (0, 0, 0, 0);
        }
        v.sort_unstable();
        let n = v.len();
        let med = v[n / 2];
        let p95 = v[((n * 95) / 100).min(n - 1)];
        (med, p95, v[0], v[n - 1])
    }

    // ── Headless Slint platform ──────────────────────────────────────────────────────────────────

    thread_local! {
        static WINDOW: RefCell<Option<Rc<MinimalSoftwareWindow>>> = const { RefCell::new(None) };
        static FRAME: RefCell<Vec<PremultipliedRgbaColor>> = const { RefCell::new(Vec::new()) };
    }

    type UiCallback = Box<dyn FnOnce() + Send>;

    #[derive(Clone)]
    struct EventQueue(mpsc::Sender<UiCallback>);

    impl slint::platform::EventLoopProxy for EventQueue {
        fn quit_event_loop(&self) -> Result<(), slint::EventLoopError> {
            Ok(())
        }

        fn invoke_from_event_loop(&self, callback: UiCallback) -> Result<(), slint::EventLoopError> {
            self.0.send(callback).map_err(|_| slint::EventLoopError::EventLoopTerminated)
        }
    }

    struct Headless(f32, EventQueue);

    impl Platform for Headless {
        fn new_event_loop_proxy(&self) -> Option<Box<dyn slint::platform::EventLoopProxy>> {
            Some(Box::new(self.1.clone()))
        }

        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
            let win = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
            win.dispatch_event(WindowEvent::ScaleFactorChanged {
                scale_factor: self.0,
            });
            WINDOW.with(|slot| *slot.borrow_mut() = Some(win.clone()));
            Ok(win)
        }
    }

    fn render(ctrl: &ShelfController) {
        let ui = ctrl.window();
        ui.window().set_size(LogicalSize::new(
            ui.get_shelf_canvas_width(),
            ui.get_shelf_canvas_height(),
        ));
        slint::platform::update_timers_and_animations();
        let win = WINDOW.with(|w| w.borrow().clone()).expect("window");
        let size = win.size();
        let len = (size.width * size.height) as usize;
        FRAME.with(|frame| {
            let mut frame = frame.borrow_mut();
            if frame.len() != len {
                *frame = Vec::new();
                *frame = vec![PremultipliedRgbaColor::default(); len];
            }
            win.request_redraw();
            win.draw_if_needed(|r| {
                r.render(&mut frame, size.width as usize);
            });
        });
    }

    // ── SqliteShelfApi adapter ───────────────────────────────────────────────────────────────────

    struct SqliteShelfApi {
        store: Arc<SqliteStore>,
        devices: Vec<Device>,
    }

    impl SqliteShelfApi {
        fn new(store: Arc<SqliteStore>) -> Self {
            Self {
                store,
                devices: vec![Device {
                    id: DeviceId("dev-pixel".into()),
                    alias: "Pixel 8".into(),
                    device_type: DeviceType::Mobile,
                    online: true,
                    queues_offline: true,
                }],
            }
        }
    }

    impl ShelfApi for SqliteShelfApi {
        fn store(&self) -> Arc<dyn ItemStore> {
            self.store.clone()
        }
        fn devices(&self) -> Vec<Device> {
            self.devices.clone()
        }
        fn subscribe_devices_with_wake(&self, _wake: cloudwind_shelf_core::EventWake) -> mpsc::Receiver<()> {
            let (_tx, rx) = mpsc::channel();
            rx
        }
        fn send_to_device(&self, _dev: &DeviceId, _items: &[ItemId]) -> ShelfResult<SendHandle> {
            Ok(SendHandle("h1".into()))
        }
        fn send_progress(&self, _h: &SendHandle) -> SendProgress {
            SendProgress {
                state: SendState::Done,
                bytes_sent: 1,
                bytes_total: 1,
                items_done: 1,
                items_total: 1,
            }
        }
        fn cancel_send(&self, _h: &SendHandle) -> ShelfResult<()> {
            Ok(())
        }
        fn promote(&self, id: &ItemId) -> ShelfResult<()> {
            self.store.set_expires_at(id, None)
        }
        fn delete(&self, id: &ItemId) -> ShelfResult<()> {
            self.store.delete(id)
        }
        fn settings(&self) -> ShelfSettings {
            ShelfSettings::default()
        }
        fn open(&self, _id: &ItemId) -> cloudwind_shelf_core::Result<()> { Ok(()) }
        fn reveal(&self, _id: &ItemId) {}
        fn copy_to_clipboard(&self, _id: &ItemId) -> ShelfResult<()> {
            Ok(())
        }
    }

    // ── Fixture generation ───────────────────────────────────────────────────────────────────────

    fn make_png_bytes(w: u32, h: u32, seed: u32) -> Vec<u8> {
        let mut pixels = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                let n = (x.wrapping_mul(2_654_435_761) ^ y.wrapping_mul(40_503) ^ seed) >> 24;
                pixels[i] = ((x * 255 / w.max(1)) as u8).wrapping_add(n as u8);
                pixels[i + 1] = ((y * 255 / h.max(1)) as u8).wrapping_add((seed & 0xff) as u8);
                pixels[i + 2] = 120u8.wrapping_add(n as u8);
                pixels[i + 3] = 255;
            }
        }
        let mut out = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut out, w, h);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            enc.write_header().unwrap().write_image_data(&pixels).unwrap();
        }
        out
    }

    fn write_png_file(path: &Path, w: u32, h: u32, seed: u32) -> anyhow::Result<()> {
        let mut enc = png::Encoder::new(BufWriter::new(File::create(path)?), w, h);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header()?.into_stream_writer()?;
        let mut row = vec![0u8; (w * 3) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = (x * 3) as usize;
                let n = (x.wrapping_mul(2_654_435_761) ^ y.wrapping_mul(40_503) ^ seed) >> 27;
                row[i] = ((x * 255 / w.max(1)) as u8).wrapping_add(n as u8);
                row[i + 1] = ((y * 255 / h.max(1)) as u8).wrapping_add((seed & 0x3f) as u8);
                row[i + 2] = 140u8.wrapping_add(n as u8);
            }
            writer.write_all(&row)?;
        }
        writer.finish()?;
        Ok(())
    }

    struct SeededFixture {
        _dir: PathBuf,
        store: Arc<SqliteStore>,
        offscreen_image_id: ItemId,
        visible_image_id: ItemId,
        alt_thumb: PathBuf,
    }

    fn seed_sqlite(root: &Path, count: usize) -> anyhow::Result<SeededFixture> {
        let state_dir = root.join(format!("db-{count}"));
        let _ = std::fs::remove_dir_all(&state_dir);
        std::fs::create_dir_all(&state_dir)?;
        let store = Arc::new(SqliteStore::open_in_state_dir(&state_dir)?);

        // Categories (including 4 standard ones)
        let cats = [
            ("cat-prompts", "Prompts", Some("#1A2B45")),
            ("cat-colors", "Colors", Some("#3E1D24")),
            ("cat-assets", "Assets", Some("#1B3526")),
            ("cat-inspo", "Inspirations", Some("#2E2042")),
        ];
        for (pos, (id, name, color)) in cats.iter().enumerate() {
            store.upsert_category(Category {
                id: CategoryId((*id).into()),
                name: (*name).into(),
                position: pos as u32,
                color: color.map(str::to_owned),
            })?;
        }

        // Prepare 32 distinct 256x256 PNG thumbnails on disk + 1 alt thumb
        let thumbs_dir = state_dir.join("thumbs_src");
        std::fs::create_dir_all(&thumbs_dir)?;
        let mut thumb_paths = Vec::with_capacity(32);
        for i in 0..32u32 {
            let p = thumbs_dir.join(format!("thumb-{i}.png"));
            write_png_file(&p, 256, 256, i + 1)?;
            thumb_paths.push(p);
        }
        let alt_thumb = thumbs_dir.join("alt-thumb.png");
        write_png_file(&alt_thumb, 256, 256, 999)?;

        // 4 distinct 32x32 RGBA source icons (~4 KiB each), shared across rows like real captures
        let app_icons: Vec<(String, String, Arc<[u8]>)> = [
            ("Visual Studio Code", "exe:vscode"),
            ("Firefox", "exe:firefox"),
            ("Figma", "exe:figma"),
            ("Windows Terminal", "exe:wt"),
        ]
        .iter()
        .enumerate()
        .map(|(i, (name, key))| {
            let bytes = make_png_bytes(32, 32, (i as u32 + 1) * 77);
            ((*name).to_owned(), (*key).to_owned(), Arc::from(bytes))
        })
        .collect();

        // Build ~16 KiB base text templates so rows match MEMORY_STORAGE_AUDIT.md
        let filler_prose = "Slipstream keeps your clipboard history local, fast, and searchable without cloud bloat. ".repeat(185);
        let filler_code = "pub fn compute_hash(input: &[u8]) -> u64 {\n    let mut h = 0xcbf29ce484222325u64;\n    for &b in input { h ^= b as u64; h = h.wrapping_mul(0x100000001b3); }\n    h\n}\n".repeat(95);

        let mut visible_image_id = ItemId("".into());
        let mut offscreen_image_id = ItemId("".into());

        // Insert items oldest -> newest so newest-first index 0 is i = count-1.
        for i in 0..count {
            let at = NOW - (count - i) as u64;
            let (app_name, app_key, app_icon) = &app_icons[i % app_icons.len()];
            let origin = Origin::pc(Some(SourceApp {
                name: app_name.clone(),
                key: Some(app_key.clone()),
                icon_png: Some(Arc::clone(app_icon)),
            }));
            let fav = i % 25 == 0;
            let cat = if i % 7 == 0 {
                Some(CategoryId(cats[(i / 7) % cats.len()].0.into()))
            } else {
                None
            };

            let mod10 = i % 10;
            let mut new_item = if mod10 == 0 || mod10 == 5 {
                // 20% thumbnail-backed images
                let tp = thumb_paths[i % thumb_paths.len()].clone();
                let mut n = NewItem::from_file(
                    Lane::Clipboard,
                    tp.clone(),
                    65_536 + (i as u64 * 13),
                    "image/png",
                    Some(format!("sha-{i:08x}")),
                    origin,
                    at,
                );
                n.thumb = Some(tp);
                n
            } else if mod10 == 1 || mod10 == 6 {
                // 20% links
                NewItem::from_text(
                    Lane::Clipboard,
                    format!("https://docs.example.org/guides/slipstream-item-{i}/overview?ref=bench"),
                    origin,
                    at,
                )
            } else if mod10 == 2 {
                // 10% colors
                NewItem::from_text(
                    Lane::Clipboard,
                    format!("#{:02X}{:02X}{:02X}", (i * 53) & 0xff, (i * 97) & 0xff, (i * 151) & 0xff),
                    origin,
                    at,
                )
            } else if mod10 == 3 {
                // Code text (~16 KiB)
                let kw = if i % 20 == 3 { "algorithm_target " } else { "" };
                NewItem::from_text(
                    Lane::Clipboard,
                    format!("// snippet {i} {kw}\n{filler_code}"),
                    origin,
                    at,
                )
            } else {
                // Plain text (~16 KiB)
                let kw = if i % 40 == 4 { "algorithm_needle " } else { "" };
                NewItem::from_text(
                    Lane::Clipboard,
                    format!("Document #{i} {kw}summary note for clipboard shelf.\n{filler_prose}"),
                    origin,
                    at,
                )
            };
            new_item.favorite = fav;
            new_item.category = cat;
            let stored = store.insert(new_item)?;
            if (mod10 == 0 || mod10 == 5) && i + 20 >= count && visible_image_id.0.is_empty() {
                // Pick an image that sits in the top 5 cards
                if count - 1 - i < 5 {
                    visible_image_id = stored.id.clone();
                }
            }
            if (mod10 == 0 || mod10 == 5) && i == 10 {
                offscreen_image_id = stored.id.clone();
            }
            if mod10 == 1 && i % 20 == 1 {
                let _ = store.set_link_meta(
                    &stored.id,
                    Some(LinkMeta {
                        title: Some(format!("Slipstream Guide {i}")),
                        description: Some("A short description for link preview card.".into()),
                        image: Some(thumb_paths[i % thumb_paths.len()].clone()),
                        image_kind: if i % 40 == 1 {
                            LinkImageKind::Preview
                        } else {
                            LinkImageKind::Favicon
                        },
                        favicon: None,
                        fetched_at: at,
                    }),
                );
            }
        }
        // Fallback if count is tiny
        if visible_image_id.0.is_empty() {
            visible_image_id = offscreen_image_id.clone();
        }
        Ok(SeededFixture {
            _dir: state_dir,
            store,
            offscreen_image_id,
            visible_image_id,
            alt_thumb,
        })
    }

    // ── Benchmark suites ─────────────────────────────────────────────────────────────────────────

    fn run_library_suite(root: &Path, count: usize, runs: usize) -> anyhow::Result<()> {
        println!("\n======================================================================");
        println!("SCENARIO: {count} items ({runs} runs, scale=1.5)");
        println!("======================================================================");

        let fixture = seed_sqlite(root, count)?;
        let api: Arc<dyn ShelfApi> = Arc::new(SqliteShelfApi::new(fixture.store.clone()));

        let ui = ShelfWindow::new()?;
        ui.global::<CardMetrics>().set_size(2);
        let _ = CardSize::Default;
        let ctrl = ShelfController::attach_deterministic(ui, api.clone(), NOW);
        ctrl.set_reduced_motion(true);
        ctrl.set_theme(ThemeMode::Dark);
        ctrl.set_preview_double_click_interval(Duration::ZERO);
        ctrl.set_position(ShelfEdge::Top, 1920.0 / 1.5, 1032.0 / 1.5);
        ctrl.window().show()?;

        // Warmup once, then suspend + trim so we measure steady state cleanly.
        ctrl.resume();
        render(&ctrl);
        ctrl.suspend();
        trim_memory();

        let closed_mem = proc_mem();
        println!(
            "Closed (trimmed): Priv={:.2} MiB | PrivWS={:.2} MiB | WS={:.2} MiB | RustLive={:.2} MiB | Threads={}",
            mib(closed_mem.private_bytes),
            mib(closed_mem.private_ws),
            mib(closed_mem.total_ws),
            mib(closed_mem.rust_live),
            closed_mem.threads,
        );

        // 1. Open latency + open memory (across `runs`)
        let mut open_us = Vec::with_capacity(runs);
        let mut open_cpu_us = Vec::with_capacity(runs);
        let mut open_allocs = Vec::with_capacity(runs);
        let mut open_churn = Vec::with_capacity(runs);
        let mut open_live_delta = Vec::with_capacity(runs);
        let mut open_mem = closed_mem;

        for _ in 0..runs {
            ctrl.suspend();
            trim_memory();
            let am = alloc_mark();
            let c0 = cpu_time_us();
            let t0 = Instant::now();
            ctrl.resume();
            render(&ctrl);
            let dt = t0.elapsed().as_micros() as u64;
            let dc = cpu_time_us().saturating_sub(c0);
            let ad = alloc_since(am);
            open_us.push(dt);
            open_cpu_us.push(dc);
            open_allocs.push(ad.allocs as u64);
            open_churn.push(ad.bytes_churned as u64);
            open_live_delta.push(ad.live_delta.max(0) as u64);
            open_mem = proc_mem();
        }
        let (med_o, p95_o, min_o, max_o) = median_p95(open_us);
        let (med_oc, _, _, _) = median_p95(open_cpu_us);
        let (med_oa, _, _, _) = median_p95(open_allocs);
        let (med_ob, _, _, _) = median_p95(open_churn);
        let (med_ol, _, _, _) = median_p95(open_live_delta);
        println!(
            "Open (resume+render): med={}us p95={}us [{}-{}us] | CPU={}us | allocs={} churn={:.1} KiB | RustLiveDelta=+{:.1} KiB",
            med_o, p95_o, min_o, max_o, med_oc, med_oa, kib(med_ob as usize), kib(med_ol as usize),
        );
        println!(
            "Open memory:      Priv={:.2} MiB | PrivWS={:.2} MiB | WS={:.2} MiB | PeakWS={:.2} MiB | RustLive={:.2} MiB | Threads={}",
            mib(open_mem.private_bytes),
            mib(open_mem.private_ws),
            mib(open_mem.total_ws),
            mib(open_mem.peak_ws),
            mib(open_mem.rust_live),
            open_mem.threads,
        );

        // 2. Scroll across 20 steps (2 cards per step = 40 cards traversed, cold thumbs then warm)
        let stride = ctrl.window().get_card_stride();
        let mut scroll_cold_us = Vec::new();
        let (scroll_cold_allocs, scroll_cold_churn) = {
            let am = alloc_mark();
            for step in 1..=20 {
                let t0 = Instant::now();
                ctrl.window().set_card_scroll_target((step * 2) as f32 * stride);
                render(&ctrl);
                scroll_cold_us.push(t0.elapsed().as_micros() as u64);
            }
            let ad = alloc_since(am);
            (ad.allocs, ad.bytes_churned)
        };
        let (sc_med, sc_p95, sc_min, sc_max) = median_p95(scroll_cold_us);
        println!(
            "Scroll 20 steps (cold thumbs): med={}us p95={}us [{}-{}us] | total allocs={} churn={:.1} KiB",
            sc_med, sc_p95, sc_min, sc_max, scroll_cold_allocs, kib(scroll_cold_churn),
        );

        // Scroll back 20 steps (warm thumb cache)
        let mut scroll_warm_us = Vec::new();
        let am = alloc_mark();
        for step in (0..20).rev() {
            let t0 = Instant::now();
            ctrl.window().set_card_scroll_target((step * 2) as f32 * stride);
            render(&ctrl);
            scroll_warm_us.push(t0.elapsed().as_micros() as u64);
        }
        let ad = alloc_since(am);
        let (sw_med, sw_p95, sw_min, sw_max) = median_p95(scroll_warm_us);
        println!(
            "Scroll 20 steps (warm thumbs): med={}us p95={}us [{}-{}us] | total allocs={} churn={:.1} KiB",
            sw_med, sw_p95, sw_min, sw_max, ad.allocs, kib(ad.bytes_churned),
        );

        // 3. Click (Ctrl-select) & Keyboard nav (20 steps)
        ctrl.window().set_card_scroll_target(0.0);
        render(&ctrl);
        let mut nav_us = Vec::new();
        let am = alloc_mark();
        for i in 0..20 {
            let t0 = Instant::now();
            ctrl.window().invoke_key_navigate(if i % 2 == 0 { 1 } else { -1 });
            render(&ctrl);
            nav_us.push(t0.elapsed().as_micros() as u64);
        }
        let ad_nav = alloc_since(am);
        let (nav_med, nav_p95, _, _) = median_p95(nav_us);
        println!(
            "Key navigate x20: med={}us p95={}us | total allocs={} churn={:.1} KiB (per step {:.1} KiB)",
            nav_med,
            nav_p95,
            ad_nav.allocs,
            kib(ad_nav.bytes_churned),
            kib(ad_nav.bytes_churned) / 20.0,
        );

        let mut click_us = Vec::new();
        let am = alloc_mark();
        for i in 0..20usize {
            let slot = i % 5;
            let t0 = Instant::now();
            ctrl.window().invoke_card_clicked(
                format!("dummy-{slot}").into(),
                slot as i32,
                true,
                false,
            );
            render(&ctrl);
            click_us.push(t0.elapsed().as_micros() as u64);
        }
        let ad_clk = alloc_since(am);
        ctrl.window().invoke_clear_selection_clicked();
        let (clk_med, clk_p95, _, _) = median_p95(click_us);
        println!(
            "Ctrl+click x20:   med={}us p95={}us | total allocs={} churn={:.1} KiB (per click {:.1} KiB)",
            clk_med,
            clk_p95,
            ad_clk.allocs,
            kib(ad_clk.bytes_churned),
            kib(ad_clk.bytes_churned) / 20.0,
        );

        // 4. Time event application and rendering after each committed store mutation.
        {
            // Insert 1 new clipboard text item and refresh via store event handling
            let mut add_us = Vec::new();
            let am = alloc_mark();
            let mut added_ids = Vec::new();
            for k in 0..runs {
                let it = fixture.store.insert(NewItem::from_text(
                    Lane::Clipboard,
                    format!("Fresh capture #{k} at {}", NOW + 100 + k as u64),
                    Origin::pc(None),
                    NOW + 100 + k as u64,
                ))?;
                added_ids.push(it.id.clone());
                let t0 = Instant::now();
                ctrl.process_store_events_for_bench(&[cloudwind_shelf_core::ShelfEvent::Added(
                    it.id,
                ), cloudwind_shelf_core::ShelfEvent::CountsChanged]);
                render(&ctrl);
                add_us.push(t0.elapsed().as_micros() as u64);
            }
            let ad = alloc_since(am);
            let (m, p95, _, _) = median_p95(add_us);
            println!(
                "Store Added (open): med={}us p95={}us | avg allocs={} avg churn={:.1} KiB",
                m,
                p95,
                ad.allocs / runs,
                kib(ad.bytes_churned) / runs as f64,
            );
            for id in added_ids {
                let _ = fixture.store.delete(&id);
            }
            ctrl.refresh();
            render(&ctrl);
        }

        {
            // set_thumb on OFF-SCREEN item (Changed only, no CountsChanged)
            let mut off_us = Vec::new();
            let am = alloc_mark();
            for k in 0..runs {
                let p = if k % 2 == 0 {
                    Some(fixture.alt_thumb.as_path())
                } else {
                    None
                };
                fixture.store.set_thumb(&fixture.offscreen_image_id, p)?;
                let t0 = Instant::now();
                ctrl.process_store_events_for_bench(&[cloudwind_shelf_core::ShelfEvent::Changed(
                    fixture.offscreen_image_id.clone(),
                )]);
                render(&ctrl);
                off_us.push(t0.elapsed().as_micros() as u64);
            }
            let ad = alloc_since(am);
            let (m, p95, _, _) = median_p95(off_us);
            println!(
                "Store set_thumb offscreen (open): med={}us p95={}us | avg allocs={} avg churn={:.1} KiB",
                m,
                p95,
                ad.allocs / runs,
                kib(ad.bytes_churned) / runs as f64,
            );
        }

        {
            // set_thumb on VISIBLE item
            let mut vis_us = Vec::new();
            let am = alloc_mark();
            for k in 0..runs {
                let p = if k % 2 == 0 {
                    Some(fixture.alt_thumb.as_path())
                } else {
                    None
                };
                fixture.store.set_thumb(&fixture.visible_image_id, p)?;
                let t0 = Instant::now();
                ctrl.process_store_events_for_bench(&[cloudwind_shelf_core::ShelfEvent::Changed(
                    fixture.visible_image_id.clone(),
                )]);
                render(&ctrl);
                vis_us.push(t0.elapsed().as_micros() as u64);
            }
            let ad = alloc_since(am);
            let (m, p95, _, _) = median_p95(vis_us);
            println!(
                "Store set_thumb visible (open):   med={}us p95={}us | avg allocs={} avg churn={:.1} KiB",
                m,
                p95,
                ad.allocs / runs,
                kib(ad.bytes_churned) / runs as f64,
            );
        }

        // 5. Search & Filter switching
        for (label, query) in [
            ("Search 1-char 'a'", "a"),
            ("Search 2-char 'al'", "al"),
            ("Search 3-char 'alg' (FTS)", "alg"),
            ("Search 9-char 'algorithm' (FTS)", "algorithm"),
            ("Search clear ''", ""),
        ] {
            let mut times = Vec::with_capacity(runs);
            let mut total_allocs = 0usize;
            let mut total_churn = 0usize;
            for _ in 0..runs {
                if !query.is_empty() {
                    ctrl.set_search("");
                } else {
                    ctrl.set_search("alg");
                }
                let am = alloc_mark();
                let t0 = Instant::now();
                ctrl.set_search(query);
                render(&ctrl);
                times.push(t0.elapsed().as_micros() as u64);
                let ad = alloc_since(am);
                total_allocs += ad.allocs;
                total_churn += ad.bytes_churned;
            }
            let (m, p95, _, _) = median_p95(times);
            println!(
                "{label:<33} med={}us p95={}us | avg allocs={} avg churn={:.1} KiB | matches={}",
                m,
                p95,
                total_allocs / runs,
                kib(total_churn) / runs as f64,
                ctrl.window().get_total_card_count(),
            );
        }

        // Tab switch & type-filter pill clicks
        {
            let mut tab_us = Vec::with_capacity(runs);
            let am = alloc_mark();
            for _ in 0..runs {
                let t0 = Instant::now();
                ctrl.select_tab("cat-prompts");
                render(&ctrl);
                ctrl.select_tab("favorites");
                render(&ctrl);
                ctrl.select_tab("history");
                render(&ctrl);
                tab_us.push((t0.elapsed().as_micros() / 3) as u64);
            }
            let ad = alloc_since(am);
            let (m, p95, _, _) = median_p95(tab_us);
            println!(
                "Tab switch (avg of 3 tabs):       med={}us p95={}us | avg allocs={} avg churn={:.1} KiB",
                m,
                p95,
                ad.allocs / (runs * 3),
                kib(ad.bytes_churned) / (runs * 3) as f64,
            );
        }

        {
            ctrl.set_filter_mode(true);
            render(&ctrl);
            let mut filt_us = Vec::with_capacity(runs);
            let am = alloc_mark();
            for _ in 0..runs {
                let t0 = Instant::now();
                ctrl.select_type_filter(Some(TypeFilter::Code));
                render(&ctrl);
                ctrl.select_type_filter(Some(TypeFilter::Image));
                render(&ctrl);
                ctrl.select_type_filter(None);
                render(&ctrl);
                filt_us.push((t0.elapsed().as_micros() / 3) as u64);
            }
            let ad = alloc_since(am);
            let (m, p95, _, _) = median_p95(filt_us);
            println!(
                "Type-filter click (avg of 3):     med={}us p95={}us | avg allocs={} avg churn={:.1} KiB",
                m,
                p95,
                ad.allocs / (runs * 3),
                kib(ad.bytes_churned) / (runs * 3) as f64,
            );
            ctrl.set_filter_mode(false);
            render(&ctrl);
        }

        // 6. 200 captures while CLOSED
        ctrl.suspend();
        trim_memory();
        let before_cap = proc_mem();
        let t0 = Instant::now();
        let mut cap_ids = Vec::with_capacity(200);
        for k in 0..200u64 {
            let it = fixture.store.insert(NewItem::from_text(
                Lane::Clipboard,
                format!("Background capture #{k} with some payload text"),
                Origin::pc(None),
                NOW + 1000 + k,
            ))?;
            cap_ids.push(it.id);
        }
        let cap_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let after_cap = proc_mem();
        println!(
            "200 captures while closed: {:.1}ms | Priv {:.2}->{:.2} MiB | PrivWS {:.2}->{:.2} MiB",
            cap_ms,
            mib(before_cap.private_bytes),
            mib(after_cap.private_bytes),
            mib(before_cap.private_ws),
            mib(after_cap.private_ws),
        );
        for id in cap_ids {
            let _ = fixture.store.delete(&id);
        }

        // 7. 20 open/close cycles
        let t0 = Instant::now();
        for _ in 0..20 {
            ctrl.resume();
            render(&ctrl);
            ctrl.suspend();
        }
        trim_memory();
        let cyc_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let after_20 = proc_mem();
        println!(
            "After 20 open/close cycles ({:.1}ms): Priv={:.2} MiB | PrivWS={:.2} MiB | WS={:.2} MiB | PeakWS={:.2} MiB | RustLive={:.2} MiB | Threads={}",
            cyc_ms,
            mib(after_20.private_bytes),
            mib(after_20.private_ws),
            mib(after_20.total_ws),
            mib(after_20.peak_ws),
            mib(after_20.rust_live),
            after_20.threads,
        );

        Ok(())
    }

    fn run_preview_suite(root: &Path, runs: usize) -> anyhow::Result<()> {
        println!("\n======================================================================");
        println!("SCENARIO: Preview panel (4K PNG, zoom, zoom-out, 190KB text, SVG, video; {runs} runs, scale=1.5)");
        println!("======================================================================");

        let dir = root.join("preview");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;

        let photo = dir.join("photo-3840x2160.png");
        write_png_file(&photo, 3840, 2160, 1)?;
        let video = dir.join("clip.mp4");
        write_png_file(&video, 1920, 1080, 2)?;

        let paragraph = "Shelf previews keep one decoded body at a time and free it on close. ";
        let long_text: String = (0..2_800)
            .map(|i| {
                if i % 12 == 11 {
                    format!("{paragraph}\n\n")
                } else {
                    paragraph.to_owned()
                }
            })
            .collect();
        let svg = {
            let mut s = String::from(
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 400 300">"#,
            );
            for i in 0..400 {
                let (x, y) = ((i * 37) % 400, (i * 53) % 300);
                s.push_str(&format!(
                    r##"<circle cx="{x}" cy="{y}" r="{}" fill="#{:06x}" fill-opacity="0.6"/>"##,
                    4 + i % 20,
                    (i * 2_654_435) & 0xff_ffff
                ));
            }
            s.push_str("</svg>");
            s
        };

        let store = Arc::new(SqliteStore::open_in_state_dir(&dir)?);
        let file = |path: &Path, mime: &str, at: u64| -> anyhow::Result<()> {
            let size = std::fs::metadata(path)?.len();
            store.insert(NewItem::from_file(
                Lane::Clipboard,
                path.to_path_buf(),
                size,
                mime,
                None,
                Origin::pc(None),
                at,
            ))?;
            Ok(())
        };
        file(&photo, "image/png", NOW - 1)?;
        store.insert(NewItem::from_text(Lane::Clipboard, &long_text, Origin::pc(None), NOW - 2))?;
        store.insert(NewItem::from_text(Lane::Clipboard, &svg, Origin::pc(None), NOW - 3))?;
        file(&video, "video/mp4", NOW - 4)?;

        let api: Arc<dyn ShelfApi> = Arc::new(SqliteShelfApi::new(store));
        let ui = ShelfWindow::new()?;
        ui.global::<CardMetrics>().set_size(2);
        let ctrl = ShelfController::attach_deterministic(ui, api, NOW);
        ctrl.set_reduced_motion(true);
        ctrl.set_theme(ThemeMode::Dark);
        ctrl.set_preview_double_click_interval(Duration::ZERO);
        ctrl.set_position(ShelfEdge::Top, 1920.0 / 1.5, 1032.0 / 1.5);
        ctrl.window().show()?;
        ctrl.select_tab("history");

        // Warmup all 4 kinds once
        for i in 0..4 {
            ctrl.preview_card(i);
            render(&ctrl);
            ctrl.preview_card(i);
            render(&ctrl);
        }

        let names = ["4K PNG (3840x2160)", "Long text (190 KB)", "SVG (400 shapes)", "Video poster"];
        for (i, name) in names.iter().enumerate() {
            let mut open_us = Vec::with_capacity(runs);
            let mut peak_heap = Vec::with_capacity(runs);
            let mut held_open = 0usize;
            let mut live_open = 0isize;
            let mut live_after_close = 0isize;
            let mut priv_delta_open = 0isize;
            let mut priv_delta_close = 0isize;

            for _ in 0..runs {
                let base_mem = proc_mem();
                let am = alloc_mark();
                let t0 = Instant::now();
                ctrl.preview_card(i);
                render(&ctrl);
                open_us.push(t0.elapsed().as_micros() as u64);
                let ad_open = alloc_since(am);
                let m_open = proc_mem();
                held_open = ctrl.preview_held_bytes();
                live_open = ad_open.live_delta;
                peak_heap.push(ad_open.peak_over_start as u64);
                priv_delta_open = m_open.private_bytes as isize - base_mem.private_bytes as isize;

                ctrl.preview_card(i);
                render(&ctrl);
                let ad_close = alloc_since(am);
                let m_close = proc_mem();
                live_after_close = ad_close.live_delta;
                priv_delta_close = m_close.private_bytes as isize - base_mem.private_bytes as isize;
            }
            let (m_us, p95_us, _, _) = median_p95(open_us);
            let (m_pk, _, _, _) = median_p95(peak_heap);
            println!(
                "{name:<20} open med={}us p95={}us | peakHeap=+{:.1} KiB | liveOpen={:+.1} KiB | raster={:.2} MiB | privOpen={:+.2} MiB | afterClose live={:+.1} KiB priv={:+.2} MiB",
                m_us,
                p95_us,
                kib(m_pk as usize),
                signed_kib(live_open),
                mib(held_open),
                priv_delta_open as f64 / (1024.0 * 1024.0),
                signed_kib(live_after_close),
                priv_delta_close as f64 / (1024.0 * 1024.0),
            );
        }

        // Zoom in + zoom out on 4K PNG
        {
            let base_mem = proc_mem();
            let am = alloc_mark();
            ctrl.preview_card(0);
            render(&ctrl);
            let raster_1x = ctrl.preview_held_bytes();
            let w = ctrl.window();
            let pt = LogicalPosition::new(
                w.get_shelf_canvas_width() / 2.0,
                w.get_shelf_depth() + 8.0 + w.get_preview_panel_height() / 2.0,
            );
            let am_z = alloc_mark();
            let t0 = Instant::now();
            w.window().dispatch_event(WindowEvent::PointerScrolled {
                position: pt,
                delta_x: 0.0,
                delta_y: 60.0,
            });
            render(&ctrl);
            let zoom_in_us = t0.elapsed().as_micros();
            let ad_z = alloc_since(am_z);
            let raster_zoomed = ctrl.preview_held_bytes();
            let m_zoomed = proc_mem();

            // Zoom back out to 1.0x
            for _ in 0..5 {
                w.window().dispatch_event(WindowEvent::PointerScrolled {
                    position: pt,
                    delta_x: 0.0,
                    delta_y: -120.0,
                });
            }
            render(&ctrl);
            let raster_reset = ctrl.preview_held_bytes();
            let m_reset = proc_mem();

            ctrl.preview_card(0);
            render(&ctrl);
            let ad_end = alloc_since(am);
            let m_end = proc_mem();
            println!(
                "4K PNG zoom flow:    1x raster={:.2} MiB -> zoomIn({}us, peakHeap=+{:.2} MiB) raster={:.2} MiB (Priv {:+.2} MiB) -> zoomOut1x raster={:.2} MiB (Priv {:+.2} MiB) -> closed live={:+.1} KiB (Priv {:+.2} MiB)",
                mib(raster_1x),
                zoom_in_us,
                mib(ad_z.peak_over_start),
                mib(raster_zoomed),
                (m_zoomed.private_bytes as isize - base_mem.private_bytes as isize) as f64 / (1024.0 * 1024.0),
                mib(raster_reset),
                (m_reset.private_bytes as isize - base_mem.private_bytes as isize) as f64 / (1024.0 * 1024.0),
                signed_kib(ad_end.live_delta),
                (m_end.private_bytes as isize - base_mem.private_bytes as isize) as f64 / (1024.0 * 1024.0),
            );
        }

        // Pair the production preview and the former Shell path on the exact same file.
        let mut decode_us = [Vec::with_capacity(runs), Vec::with_capacity(runs)];
        let mut decode_peak = [Vec::with_capacity(runs), Vec::with_capacity(runs)];
        for run in 0..runs {
            for decoder in [run % 2, 1 - run % 2] {
                let am = alloc_mark();
                let started = Instant::now();
                let bytes = if decoder == 0 {
                    cloudwind_platform::shell_thumbnail(&photo, 1200)?.rgba
                } else {
                    cloudwind_shelf_ui::preview::decode_bounded(&photo, 1200)?.into_raw()
                };
                decode_us[decoder].push(started.elapsed().as_micros() as u64);
                decode_peak[decoder].push(alloc_since(am).peak_over_start as u64);
                std::hint::black_box(bytes);
            }
        }
        for (decoder, name) in ["Shell", "Preview"].into_iter().enumerate() {
            let (median, p95, min, max) = median_p95(std::mem::take(&mut decode_us[decoder]));
            let (peak, _, _, _) = median_p95(std::mem::take(&mut decode_peak[decoder]));
            println!("{name} 4K PNG → 1200 px: median {median} us, p95 {p95} us, range {min}–{max} us | median peak Rust heap +{:.2} MiB", mib(peak as usize));
        }

        Ok(())
    }

    fn pump_ui(events: &mpsc::Receiver<UiCallback>, deadline: Instant) -> bool {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let timer = slint::platform::duration_until_next_timer_update();
        let wait = timer.map_or(remaining, |delay| delay.min(remaining));
        if let Ok(callback) = events.recv_timeout(wait) {
            callback();
        } else if timer.is_none_or(|delay| delay >= remaining) {
            return false;
        }
        slint::platform::update_timers_and_animations();
        true
    }

    fn run_idle_suite(events: &mpsc::Receiver<UiCallback>, runs: usize) -> anyhow::Result<()> {
        use cloudwind_shelf_core::fake::{FakeShelfApi, FakeStore};
        use std::thread;

        let store = Arc::new(FakeStore::new());
        let api = Arc::new(FakeShelfApi::with_store(store.clone(), Vec::new()));
        let ctrl = ShelfController::attach(ShelfWindow::new()?, api.clone());
        render(&ctrl);

        let mut idle_wakes = Vec::new();
        for _ in 0..runs {
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut wakes = 0;
            while pump_ui(events, deadline) {
                wakes += 1;
            }
            idle_wakes.push(wakes);
        }
        println!("Idle UI-loop wakes per 10 s: {idle_wakes:?}");

        let mut captures = Vec::new();
        let mut devices = Vec::new();
        for i in 0..20 {
            let alias = format!("phone-{i}");
            let publish = {
                let api = api.clone();
                let store = store.clone();
                let alias = alias.clone();
                thread::spawn(move || {
                    thread::sleep(Duration::from_millis((i * 53 + 17) % 120));
                    let capture_at = Instant::now();
                    store.insert(NewItem::from_text(
                        Lane::Clipboard, format!("test capture {i}"), Origin::pc(None), NOW + i,
                    )).unwrap();
                    let device_at = Instant::now();
                    api.set_devices(vec![Device {
                        id: DeviceId("test-phone".into()),
                        alias,
                        device_type: DeviceType::Mobile,
                        online: true,
                        queues_offline: true,
                    }]);
                    (capture_at, device_at)
                })
            };
            let deadline = Instant::now() + Duration::from_secs(2);
            let mut captured_at = None;
            let mut updated_at = None;
            while (captured_at.is_none() || updated_at.is_none()) && pump_ui(events, deadline) {
                if ctrl.window().get_total_card_count() == i as i32 + 1 {
                    captured_at.get_or_insert_with(Instant::now);
                }
                if ctrl.window().get_selected_device_alias().as_str() == alias {
                    updated_at.get_or_insert_with(Instant::now);
                }
            }
            let (capture_at, device_at) = publish.join().unwrap();
            captures.push(captured_at.ok_or_else(|| anyhow::anyhow!("missing capture"))?
                .duration_since(capture_at).as_micros() as u64);
            devices.push(updated_at.ok_or_else(|| anyhow::anyhow!("missing device update"))?
                .duration_since(device_at).as_micros() as u64);
        }
        for (label, values) in [("Capture", captures), ("Device", devices)] {
            let (med, p95, min, max) = median_p95(values);
            println!("{label} to UI model: med={med}us p95={p95}us [{min}-{max}us]");
        }
        ctrl.suspend();
        Ok(())
    }

    pub fn run() -> anyhow::Result<()> {
        let mode = std::env::args().nth(1).unwrap_or_else(|| "all".into());
        let runs: usize = std::env::args()
            .nth(2)
            .and_then(|s| s.parse().ok())
            .unwrap_or(5);

        let (tx, rx) = mpsc::channel();
        slint::platform::set_platform(Box::new(Headless(1.5, EventQueue(tx))))
            .map_err(|e| anyhow::anyhow!("{e}"))?;

        let root = std::env::temp_dir().join(format!("cloudwind-session-c-perf-{}", std::process::id()));
        std::fs::create_dir_all(&root)?;

        let res = (|| -> anyhow::Result<()> {
            match mode.as_str() {
                "500" => run_library_suite(&root, 500, runs)?,
                "5000" => run_library_suite(&root, 5_000, runs)?,
                "preview" => run_preview_suite(&root, runs)?,
                "idle" => run_idle_suite(&rx, runs)?,
                _ => {
                    run_library_suite(&root, 500, runs)?;
                    run_library_suite(&root, 5_000, runs)?;
                    run_preview_suite(&root, runs)?;
                }
            }
            Ok(())
        })();

        let _ = std::fs::remove_dir_all(&root);
        res
    }
}

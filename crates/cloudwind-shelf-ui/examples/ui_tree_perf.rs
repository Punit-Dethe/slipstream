//! Reproducible Slint UI tree benchmark for Session D:
//! measures heap allocations (counting global allocator), Windows process memory
//! (private bytes, private WS, total WS, peak WS, CPU time), idle wakeups/redraws
//! while open and while closed, and median/p95/p99 frame & interaction latencies.
//!
//! Usage:
//!   cargo run --release -p cloudwind-shelf-ui --example ui_tree_perf -- [--idle-secs N]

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
        Arc,
    },
    time::{Duration, Instant},
};

use cloudwind_shelf_core::{
    fake::{FakeShelfApi, FakeStore},
    CardSize, Category, CategoryId, Device, DeviceId, DeviceType, ItemStore, Lane, LinkImageKind,
    LinkMeta, NewItem, Origin, ShelfApi, ShelfEdge, SourceApp,
};
use cloudwind_shelf_ui::{
    configure_status_notch, CardMetrics, ShelfController, ShelfMode, ShelfWindow, StatusNotch,
    StatusNotice, ThemeMode,
};
use slint::{
    platform::{
        software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType},
        Platform, PlatformError, WindowAdapter, WindowEvent,
    },
    ComponentHandle, LogicalSize,
};

// ---------------------------------------------------------------------------
// Counting Global Allocator
// ---------------------------------------------------------------------------

struct CountingAlloc;

static LIVE_BYTES: AtomicUsize = AtomicUsize::new(0);
static LIVE_ALLOCS: AtomicUsize = AtomicUsize::new(0);
static PEAK_BYTES: AtomicUsize = AtomicUsize::new(0);
static TOTAL_ALLOCS: AtomicUsize = AtomicUsize::new(0);
static TOTAL_BYTES: AtomicUsize = AtomicUsize::new(0);

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc;

unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            let sz = layout.size();
            let live = LIVE_BYTES.fetch_add(sz, Ordering::Relaxed) + sz;
            LIVE_ALLOCS.fetch_add(1, Ordering::Relaxed);
            TOTAL_ALLOCS.fetch_add(1, Ordering::Relaxed);
            TOTAL_BYTES.fetch_add(sz, Ordering::Relaxed);
            PEAK_BYTES.fetch_max(live, Ordering::Relaxed);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) };
        LIVE_BYTES.fetch_sub(layout.size(), Ordering::Relaxed);
        LIVE_ALLOCS.fetch_sub(1, Ordering::Relaxed);
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let new_ptr = unsafe { System.realloc(ptr, layout, new_size) };
        if !new_ptr.is_null() {
            let old_size = layout.size();
            if new_size >= old_size {
                let diff = new_size - old_size;
                let live = LIVE_BYTES.fetch_add(diff, Ordering::Relaxed) + diff;
                TOTAL_BYTES.fetch_add(diff, Ordering::Relaxed);
                PEAK_BYTES.fetch_max(live, Ordering::Relaxed);
            } else {
                LIVE_BYTES.fetch_sub(old_size - new_size, Ordering::Relaxed);
            }
            TOTAL_ALLOCS.fetch_add(1, Ordering::Relaxed);
        }
        new_ptr
    }
}

#[derive(Clone, Copy, Default)]
struct HeapSnap {
    live_bytes: usize,
    live_allocs: usize,
    peak_bytes: usize,
    total_allocs: usize,
    total_bytes: usize,
}

fn heap_snap() -> HeapSnap {
    HeapSnap {
        live_bytes: LIVE_BYTES.load(Ordering::Relaxed),
        live_allocs: LIVE_ALLOCS.load(Ordering::Relaxed),
        peak_bytes: PEAK_BYTES.load(Ordering::Relaxed),
        total_allocs: TOTAL_ALLOCS.load(Ordering::Relaxed),
        total_bytes: TOTAL_BYTES.load(Ordering::Relaxed),
    }
}

// ---------------------------------------------------------------------------
// Windows process memory & CPU counters
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Default)]
struct ProcSnap {
    private_bytes: usize,
    private_ws: usize,
    total_ws: usize,
    peak_ws: usize,
    cpu_us: u64,
}

#[cfg(windows)]
fn proc_snap() -> ProcSnap {
    use windows_sys::Win32::{
        Foundation::FILETIME,
        System::{
            ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX},
            Threading::{GetCurrentProcess, GetProcessTimes},
        },
    };

    #[repr(C)]
    #[derive(Default)]
    struct ProcessMemoryCountersEx2 {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
        private_usage: usize,
        private_working_set_size: usize,
        shared_commit_usage: u64,
    }

    let proc = unsafe { GetCurrentProcess() };
    let mut c2 = ProcessMemoryCountersEx2 {
        cb: mem::size_of::<ProcessMemoryCountersEx2>() as u32,
        ..Default::default()
    };
    let ok2 = unsafe {
        GetProcessMemoryInfo(
            proc,
            (&raw mut c2).cast(),
            mem::size_of::<ProcessMemoryCountersEx2>() as u32,
        )
    };
    let (private_bytes, private_ws, total_ws, peak_ws) = if ok2 != 0 {
        (
            c2.private_usage,
            c2.private_working_set_size,
            c2.working_set_size,
            c2.peak_working_set_size,
        )
    } else {
        let mut c = PROCESS_MEMORY_COUNTERS_EX {
            cb: mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            ..Default::default()
        };
        unsafe {
            GetProcessMemoryInfo(
                proc,
                (&raw mut c).cast(),
                mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            );
        }
        (c.PrivateUsage, 0, c.WorkingSetSize, c.PeakWorkingSetSize)
    };

    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    unsafe { GetProcessTimes(proc, &mut creation, &mut exit, &mut kernel, &mut user) };
    let ft_to_us = |ft: FILETIME| -> u64 {
        (((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)) / 10
    };
    ProcSnap {
        private_bytes,
        private_ws,
        total_ws,
        peak_ws,
        cpu_us: ft_to_us(kernel) + ft_to_us(user),
    }
}

#[cfg(not(windows))]
fn proc_snap() -> ProcSnap {
    ProcSnap::default()
}

// ---------------------------------------------------------------------------
// Headless Slint platform (ReusedBuffer, matching production layered window)
// ---------------------------------------------------------------------------

thread_local! {
    static CURRENT_WINDOW: RefCell<Option<Rc<MinimalSoftwareWindow>>> = const { RefCell::new(None) };
    static FRAME_BUF: RefCell<Vec<PremultipliedRgbaColor>> = const { RefCell::new(Vec::new()) };
}

struct BenchPlatform {
    start: Instant,
    scale: f32,
}

impl Platform for BenchPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        let win = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
        win.dispatch_event(WindowEvent::ScaleFactorChanged {
            scale_factor: self.scale,
        });
        CURRENT_WINDOW.with(|slot| *slot.borrow_mut() = Some(win.clone()));
        Ok(win)
    }

    fn duration_since_start(&self) -> Duration {
        self.start.elapsed()
    }
}

fn render_window(win: &Rc<MinimalSoftwareWindow>, force_full: bool) -> bool {
    slint::platform::update_timers_and_animations();
    let size = win.size();
    let len = (size.width as usize) * (size.height as usize);
    if len == 0 {
        return false;
    }
    if force_full {
        win.request_redraw();
    }
    FRAME_BUF.with(|frame| {
        let mut frame = frame.borrow_mut();
        if frame.len() != len {
            *frame = Vec::new();
            *frame = vec![PremultipliedRgbaColor::default(); len];
        }
        win.draw_if_needed(|r| {
            r.render(&mut frame, size.width as usize);
        })
    })
}

fn fit_and_render(ui: &ShelfWindow, win: &Rc<MinimalSoftwareWindow>, force_full: bool) -> bool {
    let target = LogicalSize::new(ui.get_shelf_canvas_width(), ui.get_shelf_canvas_height());
    ui.window().set_size(target);
    render_window(win, force_full)
}

// ---------------------------------------------------------------------------
// Fixture data (500 realistic items in %TEMP%)
// ---------------------------------------------------------------------------

fn write_png(path: &Path, w: u32, h: u32, seed: u32) -> anyhow::Result<()> {
    let mut enc = png::Encoder::new(BufWriter::new(File::create(path)?), w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc.write_header()?.into_stream_writer()?;
    let mut row = vec![0u8; (w * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let i = (x * 4) as usize;
            row[i] = ((x.wrapping_add(seed * 17)) & 0xff) as u8;
            row[i + 1] = ((y.wrapping_add(seed * 31)) & 0xff) as u8;
            row[i + 2] = ((x ^ y ^ seed) & 0xff) as u8;
            row[i + 3] = 255;
        }
        writer.write_all(&row)?;
    }
    writer.finish()?;
    Ok(())
}

fn make_source_icon_png() -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, 32, 32);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut w = enc.write_header().unwrap();
        let px = vec![120u8; 32 * 32 * 4];
        w.write_image_data(&px).unwrap();
    }
    out
}

fn seed_store(dir: &Path, now: u64) -> anyhow::Result<Arc<FakeStore>> {
    let store = Arc::new(FakeStore::new());
    let cat_names = [
        ("cat-prompts", "Prompts", Some("#5c9dff")),
        ("cat-colors", "Colors", Some("#ff9a52")),
        ("cat-assets", "Assets", Some("#45c27f")),
        ("cat-inspo", "Inspirations", Some("#c486ff")),
        ("cat-work", "Work", None),
        ("cat-docs", "Docs", Some("#ff6f61")),
        ("cat-clips", "Clips", None),
        ("cat-grain", "Grain", Some("#e3b64f")),
    ];
    for (pos, (id, name, color)) in cat_names.iter().enumerate() {
        store.upsert_category(Category {
            id: CategoryId((*id).to_owned()),
            name: (*name).to_owned(),
            position: pos as u32,
            color: color.map(str::to_owned),
        })?;
    }

    let thumb_paths: Vec<PathBuf> = (0..12)
        .map(|i| {
            let p = dir.join(format!("thumb_{i}.png"));
            write_png(&p, 256, 256, i as u32).unwrap();
            p
        })
        .collect();
    let shared_icon: Arc<[u8]> = make_source_icon_png().into();

    let file_exts = [
        ("report.pdf", "application/pdf"),
        ("spec.docx", "application/vnd.openxmlformats-officedocument.wordprocessingml.document"),
        ("budget.xlsx", "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"),
        ("deck.pptx", "application/vnd.openxmlformats-officedocument.presentationml.presentation"),
        ("archive.zip", "application/zip"),
        ("track.mp3", "audio/mpeg"),
        ("main.rs", "text/x-rust"),
        ("setup.exe", "application/octet-stream"),
    ];

    // Insert 500 items; ensure the first 8 (newest, visible on initial open) are a realistic mix
    // of Image, File, Link, Text, Color, Video, File, Image.
    for i in 0..500usize {
        let ts = now - (500 - i) as u64 * 13;
        let app = if i % 3 == 0 {
            Some(SourceApp {
                name: "Chrome".to_owned(),
                key: Some("exe:chrome.exe".to_owned()),
                icon_png: Some(Arc::clone(&shared_icon)),
            })
        } else {
            None
        };
        let origin = Origin::pc(app);
        let lane = if i % 15 == 0 {
            Lane::QuickSend
        } else {
            Lane::Clipboard
        };

        let mut item = match i % 10 {
            0 | 7 => {
                let tp = &thumb_paths[i % thumb_paths.len()];
                let mut ni = NewItem::from_file(
                    lane,
                    tp.clone(),
                    42_000 + (i as u64 * 111),
                    "image/png",
                    None,
                    origin,
                    ts,
                );
                ni.thumb = Some(tp.clone());
                ni
            }
            1 | 6 => {
                let (fname, mime) = file_exts[i % file_exts.len()];
                let fp = dir.join(format!("file_{i}_{fname}"));
                NewItem::from_file(lane, fp, 128_000 + i as u64 * 512, mime, None, origin, ts)
            }
            2 => NewItem::from_text(
                lane,
                &format!("https://example.com/articles/perf-study-{i}/details"),
                origin,
                ts,
            ),
            3 => NewItem::from_text(lane, &format!("#{:02X}{:02X}{:02X}", (i * 47) & 0xff, (i * 83) & 0xff, (i * 19) & 0xff), origin, ts),
            4 => {
                let tp = &thumb_paths[i % thumb_paths.len()];
                let mut ni = NewItem::from_file(
                    lane,
                    dir.join(format!("clip_{i}.mp4")),
                    4_500_000,
                    "video/mp4",
                    None,
                    origin,
                    ts,
                );
                ni.thumb = Some(tp.clone());
                ni
            }
            _ => NewItem::from_text(
                lane,
                &format!("Clipboard snippet #{i}: measuring Slint UI tree memory footprint, instance counts, idle wakeups, and frame rendering speed."),
                origin,
                ts,
            ),
        };
        if i % 4 == 0 {
            item.category = Some(CategoryId(cat_names[i % cat_names.len()].0.to_owned()));
        }
        let inserted = store.insert(item)?;
        if i % 10 == 2 {
            store.set_link_meta(
                &inserted.id,
                Some(LinkMeta {
                    title: Some(format!("Performance Study #{i}")),
                    description: Some("Detailed benchmark methodology and results.".to_owned()),
                    image: if i % 20 == 2 {
                        Some(thumb_paths[i % thumb_paths.len()].clone())
                    } else {
                        None
                    },
                    image_kind: LinkImageKind::Preview,
                    favicon: None,
                    fetched_at: ts,
                }),
            )?;
        }
        if i % 9 == 0 {
            store.set_favorite(&inserted.id, true)?;
        }
    }
    Ok(store)
}

fn make_devices() -> Vec<Device> {
    vec![
        Device {
            id: DeviceId("dev-pixel".to_owned()),
            alias: "Pixel 8".to_owned(),
            device_type: DeviceType::Mobile,
            online: true,
            queues_offline: true,
        },
        Device {
            id: DeviceId("dev-tablet".to_owned()),
            alias: "Tab S9".to_owned(),
            device_type: DeviceType::Mobile,
            online: false,
            queues_offline: true,
        },
    ]
}

fn pct(sorted: &[u128], p: f64) -> u128 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn frame_buf_bytes() -> usize {
    FRAME_BUF.with(|f| f.borrow().capacity() * mem::size_of::<PremultipliedRgbaColor>())
}

fn report_state(label: &str, h: HeapSnap, p: ProcSnap) {
    let fb = frame_buf_bytes();
    let app_live = h.live_bytes.saturating_sub(fb);
    println!(
        "STATE | {:<22} | app_live={:7.1} KiB (fb={:6.1} KiB, {:5} allocs, peak={:7.1} KiB) | priv={:6.2} MiB | pws={:6.2} MiB | ws={:6.2} MiB | peak_ws={:6.2} MiB",
        label,
        app_live as f64 / 1024.0,
        fb as f64 / 1024.0,
        h.live_allocs,
        h.peak_bytes as f64 / 1024.0,
        p.private_bytes as f64 / (1024.0 * 1024.0),
        p.private_ws as f64 / (1024.0 * 1024.0),
        p.total_ws as f64 / (1024.0 * 1024.0),
        p.peak_ws as f64 / (1024.0 * 1024.0),
    );
}

fn bench_us<F: FnMut()>(name: &str, iters: usize, mut f: F) {
    // Warmup 3 iters
    for _ in 0..3 {
        f();
    }
    let mut times = Vec::with_capacity(iters);
    let h0 = heap_snap();
    for _ in 0..iters {
        let t0 = Instant::now();
        f();
        times.push(t0.elapsed().as_micros());
    }
    let h1 = heap_snap();
    times.sort_unstable();
    let allocs_per = (h1.total_allocs.saturating_sub(h0.total_allocs)) as f64 / iters as f64;
    let bytes_per = (h1.total_bytes.saturating_sub(h0.total_bytes)) as f64 / iters as f64;
    println!(
        "SPEED | {:<26} | n={:3} | med={:6} us | p95={:6} us | p99={:6} us | allocs/op={:6.1} ({:6.1} KiB/op)",
        name,
        iters,
        pct(&times, 0.50),
        pct(&times, 0.95),
        pct(&times, 0.99),
        allocs_per,
        bytes_per / 1024.0,
    );
}

fn measure_idle(label: &str, win: &Rc<MinimalSoftwareWindow>, dur: Duration) {
    // Drain any immediate timer/redraw before starting the idle clock.
    slint::platform::update_timers_and_animations();
    render_window(win, false);
    slint::platform::update_timers_and_animations();

    let h0 = heap_snap();
    let p0 = proc_snap();
    let deadline = Instant::now() + dur;
    let mut wakeups: usize = 0;
    let mut redraws: usize = 0;
    let mut min_next: Option<Duration> = None;

    while Instant::now() < deadline {
        let rem = deadline.saturating_duration_since(Instant::now());
        if let Some(next) = slint::platform::duration_until_next_timer_update() {
            min_next = Some(min_next.map_or(next, |m| m.min(next)));
            let sleep = next.min(rem);
            if !sleep.is_zero() {
                std::thread::sleep(sleep);
            }
            if Instant::now() >= deadline {
                break;
            }
            wakeups += 1;
            slint::platform::update_timers_and_animations();
            if render_window(win, false) {
                redraws += 1;
            }
        } else {
            // No Slint timers or animations active at all!
            std::thread::sleep(rem);
            break;
        }
    }

    let h1 = heap_snap();
    let p1 = proc_snap();
    let allocs = h1.total_allocs.saturating_sub(h0.total_allocs);
    let bytes = h1.total_bytes.saturating_sub(h0.total_bytes);
    let cpu_ms = p1.cpu_us.saturating_sub(p0.cpu_us) as f64 / 1000.0;
    println!(
        "IDLE  | {:<22} | dur={:4.1}s | wakeups={:4} | redraws={:4} | allocs={:6} ({:7.1} KiB) | cpu={:5.2} ms | next_timer={:?}",
        label,
        dur.as_secs_f64(),
        wakeups,
        redraws,
        allocs,
        bytes as f64 / 1024.0,
        cpu_ms,
        min_next,
    );
}

fn main() -> anyhow::Result<()> {
    let mut idle_secs: u64 = 10;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if a == "--idle-secs" {
            if let Some(v) = args.next() {
                idle_secs = v.parse().unwrap_or(10);
            }
        }
    }

    let scale = 1.5f32;
    slint::platform::set_platform(Box::new(BenchPlatform {
        start: Instant::now(),
        scale,
    }))
    .map_err(|e| anyhow::anyhow!("{e}"))?;

    let dir = std::env::temp_dir().join(format!("cloudwind-ui-perf-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    let now = 1_800_000_000u64;
    let store = seed_store(&dir, now)?;
    let api = Arc::new(FakeShelfApi::with_store(store, make_devices()));

    println!("=== Slint UI Tree Benchmark (Session D) ===");
    println!("scale={scale}, items=500, categories=8, devices=2, idle_secs={idle_secs}");
    println!();

    // 0. Baseline before creating any Slint window
    report_state("0_before_window", heap_snap(), proc_snap());

    // 1. Pure ShelfWindow::new() (UI tree only, no controller/data)
    let t_new = Instant::now();
    let ui = ShelfWindow::new()?;
    let new_us = t_new.elapsed().as_micros();
    let shelf_win = CURRENT_WINDOW.with(|w| w.borrow().clone()).expect("window");
    ui.global::<CardMetrics>().set_size(2);
    ui.window().set_size(LogicalSize::new(
        ui.get_shelf_canvas_width(),
        ui.get_shelf_canvas_height(),
    ));
    report_state("1_window_new", heap_snap(), proc_snap());
    println!("INFO  | ShelfWindow::new() wall time = {new_us} us");

    // 2. Attach live controller (subscribe_live = true) + 500 items + first render
    let ctrl = ShelfController::attach(ui, api.clone() as Arc<dyn ShelfApi>);
    ctrl.set_reduced_motion(true);
    ctrl.set_theme(ThemeMode::Dark);
    ctrl.set_card_size(CardSize::Default);
    ctrl.set_position(ShelfEdge::Top, 1920.0 / scale, 1032.0 / scale);
    ctrl.set_preview_double_click_interval(Duration::ZERO);
    ctrl.window().show()?;
    ctrl.select_tab("history");
    fit_and_render(ctrl.window(), &shelf_win, true);
    report_state("2_open_500_rendered", heap_snap(), proc_snap());

    // 3. Drag mode
    let h_pre_drag = heap_snap();
    ctrl.set_mode(ShelfMode::Drag);
    fit_and_render(ctrl.window(), &shelf_win, true);
    let h_drag = heap_snap();
    report_state("3_drag_mode", h_drag, proc_snap());
    ctrl.set_mode(ShelfMode::Normal);
    fit_and_render(ctrl.window(), &shelf_win, true);
    report_state("4_back_normal", heap_snap(), proc_snap());
    println!(
        "DELTA | drag_mode_live = {:+.1} KiB ({:+} allocs)",
        (h_drag.live_bytes as isize - h_pre_drag.live_bytes as isize) as f64 / 1024.0,
        h_drag.live_allocs as isize - h_pre_drag.live_allocs as isize
    );

    // 5. Card drag-to-send zone
    let h_pre_cs = heap_snap();
    ctrl.window().set_card_dragging(true);
    ctrl.window().set_card_send_reveal(1.0);
    fit_and_render(ctrl.window(), &shelf_win, true);
    let h_cs = heap_snap();
    report_state("5_card_send_open", h_cs, proc_snap());
    ctrl.window().set_card_send_reveal(0.0);
    ctrl.window().set_card_dragging(false);
    fit_and_render(ctrl.window(), &shelf_win, true);
    println!(
        "DELTA | card_send_live = {:+.1} KiB ({:+} allocs)",
        (h_cs.live_bytes as isize - h_pre_cs.live_bytes as isize) as f64 / 1024.0,
        h_cs.live_allocs as isize - h_pre_cs.live_allocs as isize
    );

    // 6. Card menu (open on first Image card slot -> categories page -> close)
    let img_slot = {
        use slint::Model;
        let vc = ctrl.window().get_visible_cards();
        (0..vc.row_count())
            .find(|&i| {
                vc.row_data(i)
                    .is_some_and(|c| c.kind == cloudwind_shelf_ui::CardKind::Image)
            })
            .unwrap_or(0) as i32
    };
    let h_pre_cm = heap_snap();
    let fb_pre_cm = frame_buf_bytes();
    ctrl.window().invoke_open_menu_for_slot(img_slot, 120.0, 140.0);
    fit_and_render(ctrl.window(), &shelf_win, true);
    let h_cm_main = heap_snap();
    let fb_cm_main = frame_buf_bytes();
    ctrl.window().set_category_menu_page("categories".into());
    fit_and_render(ctrl.window(), &shelf_win, true);
    let h_cm_cats = heap_snap();
    let fb_cm_cats = frame_buf_bytes();
    report_state("6_card_menu_open", h_cm_cats, proc_snap());
    ctrl.window().set_category_menu_open(false);
    fit_and_render(ctrl.window(), &shelf_win, true);
    let h_cm_closed = heap_snap();
    let fb_cm_closed = frame_buf_bytes();
    report_state("7_card_menu_closed", h_cm_closed, proc_snap());
    let menu_card_thumb_px = {
        let img = ctrl.window().get_menu_card().thumbnail;
        let sz = img.size();
        (sz.width, sz.height)
    };
    let app_live_of = |h: HeapSnap, fb: usize| h.live_bytes.saturating_sub(fb) as isize;
    let base_cm = app_live_of(h_pre_cm, fb_pre_cm);
    println!(
        "DELTA | card_menu(slot={img_slot}) main={:+.1} KiB, cats={:+.1} KiB, after_close={:+.1} KiB | retained menu_card.thumbnail={}x{}",
        (app_live_of(h_cm_main, fb_cm_main) - base_cm) as f64 / 1024.0,
        (app_live_of(h_cm_cats, fb_cm_cats) - base_cm) as f64 / 1024.0,
        (app_live_of(h_cm_closed, fb_cm_closed) - base_cm) as f64 / 1024.0,
        menu_card_thumb_px.0,
        menu_card_thumb_px.1,
    );

    // 8. Pill menu (open -> expand color swatches -> close)
    let h_pre_pm = heap_snap();
    ctrl.window().invoke_open_pill_menu_for_slot(1, 200.0, 78.0);
    fit_and_render(ctrl.window(), &shelf_win, true);
    let h_pm_main = heap_snap();
    ctrl.window().set_pill_menu_color_expanded(true);
    fit_and_render(ctrl.window(), &shelf_win, true);
    let h_pm_sw = heap_snap();
    report_state("8_pill_menu_open", h_pm_sw, proc_snap());
    ctrl.window().set_pill_menu_open(false);
    fit_and_render(ctrl.window(), &shelf_win, true);
    report_state("9_pill_menu_closed", heap_snap(), proc_snap());
    println!(
        "DELTA | pill_menu main={:+.1} KiB, swatches={:+.1} KiB",
        (h_pm_main.live_bytes as isize - h_pre_pm.live_bytes as isize) as f64 / 1024.0,
        (h_pm_sw.live_bytes as isize - h_pre_pm.live_bytes as isize) as f64 / 1024.0,
    );

    // 10. Add category
    let h_pre_add = heap_snap();
    ctrl.window().invoke_start_add_category();
    fit_and_render(ctrl.window(), &shelf_win, true);
    let h_add = heap_snap();
    ctrl.window().invoke_cancel_add_category();
    fit_and_render(ctrl.window(), &shelf_win, true);
    println!(
        "DELTA | add_category_live = {:+.1} KiB ({:+} allocs)",
        (h_add.live_bytes as isize - h_pre_add.live_bytes as isize) as f64 / 1024.0,
        h_add.live_allocs as isize - h_pre_add.live_allocs as isize
    );

    // 11. About overlay
    let h_pre_ab = heap_snap();
    ctrl.window().set_show_about(true);
    fit_and_render(ctrl.window(), &shelf_win, true);
    let h_ab = heap_snap();
    ctrl.window().set_show_about(false);
    fit_and_render(ctrl.window(), &shelf_win, true);
    let h_ab_closed = heap_snap();
    println!(
        "DELTA | about_open={:+.1} KiB ({:+} allocs), after_close={:+.1} KiB",
        (h_ab.live_bytes as isize - h_pre_ab.live_bytes as isize) as f64 / 1024.0,
        h_ab.live_allocs as isize - h_pre_ab.live_allocs as isize,
        (h_ab_closed.live_bytes as isize - h_pre_ab.live_bytes as isize) as f64 / 1024.0,
    );

    // 12. Filter mode
    let h_pre_fm = heap_snap();
    ctrl.set_filter_mode(true);
    fit_and_render(ctrl.window(), &shelf_win, true);
    let h_fm = heap_snap();
    ctrl.set_filter_mode(false);
    fit_and_render(ctrl.window(), &shelf_win, true);
    println!(
        "DELTA | filter_mode_live = {:+.1} KiB ({:+} allocs)",
        (h_fm.live_bytes as isize - h_pre_fm.live_bytes as isize) as f64 / 1024.0,
        h_fm.live_allocs as isize - h_pre_fm.live_allocs as isize,
    );

    // 13. Toast
    let h_pre_toast = heap_snap();
    ctrl.show_toast("Moved to Prompts");
    fit_and_render(ctrl.window(), &shelf_win, true);
    let h_toast = heap_snap();
    ctrl.window().set_toast_shown(false);
    fit_and_render(ctrl.window(), &shelf_win, true);
    println!(
        "DELTA | toast_live = {:+.1} KiB ({:+} allocs)",
        (h_toast.live_bytes as isize - h_pre_toast.live_bytes as isize) as f64 / 1024.0,
        h_toast.live_allocs as isize - h_pre_toast.live_allocs as isize,
    );

    // 14. Idle while OPEN (re-suspend/resume first so no transient toast timer is pending)
    ctrl.suspend();
    ctrl.resume();
    ctrl.window().invoke_focus_cards();
    fit_and_render(ctrl.window(), &shelf_win, true);
    measure_idle("open_idle", &shelf_win, Duration::from_secs(idle_secs));

    // 15. Suspend (shelf CLOSED) + idle while CLOSED
    ctrl.suspend();
    // Free frame buffer too (matching production release_surface on hide) so app_live reflects UI tree.
    FRAME_BUF.with(|f| *f.borrow_mut() = Vec::new());
    slint::platform::update_timers_and_animations();
    report_state("15_suspended_closed", heap_snap(), proc_snap());
    let closed_menu_card_thumb_px = {
        let img = ctrl.window().get_menu_card().thumbnail;
        let sz = img.size();
        (sz.width, sz.height)
    };
    println!(
        "INFO  | after_suspend menu_card.thumbnail={}x{}",
        closed_menu_card_thumb_px.0, closed_menu_card_thumb_px.1
    );
    measure_idle("closed_idle", &shelf_win, Duration::from_secs(idle_secs));

    // 16. 20 open/close cycles
    for c in 0..20 {
        ctrl.resume();
        fit_and_render(ctrl.window(), &shelf_win, true);
        ctrl.window().invoke_open_menu_for_slot(img_slot, 120.0, 140.0);
        fit_and_render(ctrl.window(), &shelf_win, false);
        ctrl.window().set_category_menu_open(false);
        ctrl.window().set_card_scroll_target((c % 5) as f32 * 200.0);
        fit_and_render(ctrl.window(), &shelf_win, false);
        ctrl.suspend();
        FRAME_BUF.with(|f| *f.borrow_mut() = Vec::new());
        slint::platform::update_timers_and_animations();
    }
    report_state("16_closed_20_cycles", heap_snap(), proc_snap());

    // Re-open for speed benchmarks
    ctrl.resume();
    ctrl.window().invoke_reset_scroll();
    fit_and_render(ctrl.window(), &shelf_win, true);
    println!();

    // -----------------------------------------------------------------------
    // Speed benchmarks (median / p95 / p99)
    // -----------------------------------------------------------------------
    bench_us("normal_full_frame", 80, || {
        fit_and_render(ctrl.window(), &shelf_win, true);
    });

    bench_us("normal_idle_no_dirty", 100, || {
        render_window(&shelf_win, false);
    });

    let mut scroll_step = 0usize;
    bench_us("scroll_step_frame", 80, || {
        scroll_step = (scroll_step + 1) % 20;
        ctrl.window().set_card_scroll_target(scroll_step as f32 * 96.0);
        fit_and_render(ctrl.window(), &shelf_win, false);
    });
    ctrl.window().invoke_reset_scroll();
    fit_and_render(ctrl.window(), &shelf_win, true);

    let mut hover_idx = 0usize;
    bench_us("hover_card_frame", 80, || {
        hover_idx = (hover_idx + 1) % 6;
        ctrl.set_force_hover_index(Some(hover_idx));
        fit_and_render(ctrl.window(), &shelf_win, false);
    });
    ctrl.set_force_hover_index(None);
    fit_and_render(ctrl.window(), &shelf_win, true);

    bench_us("open_card_menu", 50, || {
        ctrl.window().invoke_open_menu_for_slot(0, 120.0, 140.0);
        fit_and_render(ctrl.window(), &shelf_win, false);
        ctrl.window().set_category_menu_open(false);
        fit_and_render(ctrl.window(), &shelf_win, false);
    });

    bench_us("open_pill_menu", 50, || {
        ctrl.window().invoke_open_pill_menu_for_slot(1, 200.0, 78.0);
        fit_and_render(ctrl.window(), &shelf_win, false);
        ctrl.window().set_pill_menu_open(false);
        fit_and_render(ctrl.window(), &shelf_win, false);
    });

    bench_us("enter_drag_mode", 50, || {
        ctrl.set_mode(ShelfMode::Drag);
        fit_and_render(ctrl.window(), &shelf_win, false);
        ctrl.set_mode(ShelfMode::Normal);
        fit_and_render(ctrl.window(), &shelf_win, false);
    });

    bench_us("enter_card_send", 50, || {
        ctrl.window().set_card_dragging(true);
        ctrl.window().set_card_send_reveal(1.0);
        fit_and_render(ctrl.window(), &shelf_win, false);
        ctrl.window().set_card_send_reveal(0.0);
        ctrl.window().set_card_dragging(false);
        fit_and_render(ctrl.window(), &shelf_win, false);
    });

    bench_us("start_add_category", 50, || {
        ctrl.window().invoke_start_add_category();
        fit_and_render(ctrl.window(), &shelf_win, false);
        ctrl.window().invoke_cancel_add_category();
        fit_and_render(ctrl.window(), &shelf_win, false);
    });

    bench_us("open_about", 50, || {
        ctrl.window().set_show_about(true);
        fit_and_render(ctrl.window(), &shelf_win, false);
        ctrl.window().set_show_about(false);
        fit_and_render(ctrl.window(), &shelf_win, false);
    });

    let mut reveal_step = 0usize;
    bench_us("notch_open_anim_frame", 60, || {
        reveal_step = (reveal_step + 1) % 30;
        let t = (reveal_step as f32 + 1.0) / 30.0;
        ctrl.window().set_notch_reveal(t);
        fit_and_render(ctrl.window(), &shelf_win, false);
    });
    ctrl.window().set_notch_reveal(1.0);
    fit_and_render(ctrl.window(), &shelf_win, true);

    // StatusNotch benchmark
    let h_pre_sn = heap_snap();
    let t_sn = Instant::now();
    let sn = StatusNotch::new()?;
    let sn_new_us = t_sn.elapsed().as_micros();
    let sn_win = CURRENT_WINDOW.with(|w| w.borrow().clone()).expect("sn window");
    configure_status_notch(&sn, StatusNotice::Received, "Pixel 8", false);
    sn.set_motion_driven(true);
    sn.set_driven_progress(1.0);
    sn.set_driven_tick(1.0);
    sn.window().set_size(LogicalSize::new(
        sn.get_canvas_width(),
        sn.get_canvas_height(),
    ));
    render_window(&sn_win, true);
    let h_sn = heap_snap();
    println!(
        "DELTA | status_notch_live = {:+.1} KiB ({:+} allocs) | create={} us",
        (h_sn.live_bytes as isize - h_pre_sn.live_bytes as isize) as f64 / 1024.0,
        h_sn.live_allocs as isize - h_pre_sn.live_allocs as isize,
        sn_new_us,
    );
    let mut sn_step = 0usize;
    bench_us("status_notch_anim_frame", 60, || {
        sn_step = (sn_step + 1) % 30;
        let t = (sn_step as f32 + 1.0) / 30.0;
        sn.set_driven_progress(t);
        sn.set_driven_tick(t);
        render_window(&sn_win, false);
    });
    drop(sn);
    drop(sn_win);

    // Fresh ShelfWindow::new() creation latency (15 runs)
    bench_us("shelf_window_new", 15, || {
        let w = ShelfWindow::new().unwrap();
        let sw = CURRENT_WINDOW.with(|s| s.borrow().clone()).unwrap();
        w.window()
            .set_size(LogicalSize::new(w.get_shelf_canvas_width(), w.get_shelf_canvas_height()));
        render_window(&sw, true);
        drop(w);
        drop(sw);
    });

    // Measure pure ShelfWindow+Controller drop delta to see how much live heap belongs to the window vs Slint globals/fonts
    ctrl.suspend();
    FRAME_BUF.with(|f| *f.borrow_mut() = Vec::new());
    slint::platform::update_timers_and_animations();
    let h_before_drop = heap_snap();
    drop(ctrl);
    drop(shelf_win);
    CURRENT_WINDOW.with(|s| *s.borrow_mut() = None);
    let h_after_drop = heap_snap();
    println!(
        "DELTA | drop(ShelfWindow+Controller) freed = {:.1} KiB ({} allocs) | remaining globals+store = {:.1} KiB",
        (h_before_drop.live_bytes.saturating_sub(h_after_drop.live_bytes)) as f64 / 1024.0,
        h_before_drop.live_allocs.saturating_sub(h_after_drop.live_allocs),
        h_after_drop.live_bytes as f64 / 1024.0,
    );

    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

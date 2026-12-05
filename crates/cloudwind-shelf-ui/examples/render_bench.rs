//! Rasteriser cost of the shelf, per frame, headless (no window is shown).
//!
//! Renders the real `ShelfWindow` with Slint's software renderer into a premultiplied BGRA
//! buffer (the same pixel type and `RepaintBufferType::ReusedBuffer` the Win32 adapter uses), and
//! times each frame of a scripted session: a cold first frame, the notch open spring, pointer
//! hover across the cards, wheel scrolling the card row, an idle redraw, a forced full repaint
//! and the close spring. Prints median / p95 / p99 / max per scenario and the dirty area.
//!
//! ```powershell
//! cargo run --release -p cloudwind-shelf-ui --example render_bench -- [scale] [runs]
//! ```

use std::{cell::RefCell, rc::Rc, sync::Arc, time::Instant};

use cloudwind_shelf_core::{fake::FakeShelfApi, ShelfApi, ShelfEdge};
use cloudwind_shelf_ui::{ShelfController, ShelfWindow, ThemeMode};
use slint::{
    platform::{
        software_renderer::{
            MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType, TargetPixel,
        },
        Platform, PlatformError, WindowAdapter, WindowEvent,
    },
    ComponentHandle, LogicalPosition, LogicalSize,
};

const NOW: u64 = 1_800_000_000;

thread_local! {
    static WINDOW: RefCell<Option<Rc<MinimalSoftwareWindow>>> = const { RefCell::new(None) };
    /// With RENDER_BENCH_HASH: a virtual clock (16 ms per frame) so every frame is deterministic
    /// and two builds can be compared pixel for pixel.
    static CLOCK: std::cell::Cell<Option<std::time::Duration>> = const { std::cell::Cell::new(None) };
}

static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

struct Headless(f32);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        let win = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
        win.dispatch_event(WindowEvent::ScaleFactorChanged {
            scale_factor: self.0,
        });
        WINDOW.with(|slot| *slot.borrow_mut() = Some(win.clone()));
        Ok(win)
    }

    fn duration_since_start(&self) -> std::time::Duration {
        CLOCK.get().unwrap_or_else(|| START.get_or_init(Instant::now).elapsed())
    }
}

/// Same layout and blend as the Win32 adapter's pixel (`windows.rs`).
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Bgra {
    blue: u8,
    green: u8,
    red: u8,
    alpha: u8,
}

impl TargetPixel for Bgra {
    #[inline]
    fn blend(&mut self, color: PremultipliedRgbaColor) {
        if color.alpha == u8::MAX {
            *self = Self { blue: color.blue, green: color.green, red: color.red, alpha: u8::MAX };
            return;
        }
        let a = (u8::MAX - color.alpha) as u16;
        self.blue = (self.blue as u16 * a / 255) as u8 + color.blue;
        self.green = (self.green as u16 * a / 255) as u8 + color.green;
        self.red = (self.red as u16 * a / 255) as u8 + color.red;
        self.alpha = (self.alpha as u16 + color.alpha as u16
            - (self.alpha as u16 * color.alpha as u16) / 255) as u8;
    }

    #[inline]
    fn from_rgb(r: u8, g: u8, b: u8) -> Self {
        Self { blue: b, green: g, red: r, alpha: 255 }
    }

    #[inline]
    fn background() -> Self {
        Self::default()
    }
}

struct Frames {
    buf: Vec<Bgra>,
    /// FNV-1a over every rendered frame (RENDER_BENCH_HASH).
    hash: Option<u64>,
}

impl Frames {
    /// Render one frame; returns (nanoseconds, dirty pixels). `fresh` = full repaint into a new
    /// buffer, like the adapter after a DIB (re)allocation.
    fn frame(&mut self, fresh: bool) -> (u128, u64) {
        if let Some(now) = CLOCK.get() {
            CLOCK.set(Some(now + std::time::Duration::from_millis(16)));
        }
        slint::platform::update_timers_and_animations();
        let win = WINDOW.with(|w| w.borrow().clone()).expect("window");
        let size = win.size();
        let len = (size.width * size.height) as usize;
        let mut fresh = fresh;
        if self.buf.len() != len {
            self.buf = vec![Bgra::default(); len];
            fresh = true;
        }
        let mut out = (0, 0);
        let buf = &mut self.buf;
        win.draw_if_needed(|r| {
            if fresh {
                r.set_repaint_buffer_type(RepaintBufferType::NewBuffer);
            }
            let start = Instant::now();
            let dirty = r.render(buf, size.width as usize);
            let ns = start.elapsed().as_nanos();
            if fresh {
                r.set_repaint_buffer_type(RepaintBufferType::ReusedBuffer);
            }
            let s = dirty.bounding_box_size();
            out = (ns, u64::from(s.width) * u64::from(s.height));
        });
        if let Some(hash) = &mut self.hash {
            for p in &self.buf {
                for b in [p.blue, p.green, p.red, p.alpha] {
                    *hash = (*hash ^ u64::from(b)).wrapping_mul(0x100_0000_01b3);
                }
            }
        }
        out
    }
}

/// x'' + 2ζω x' + ω²(x - target) = 0, same constants as `NotchMotion`.
struct Spring {
    value: f32,
    velocity: f32,
    target: f32,
}

impl Spring {
    fn advance(&mut self, dt: f32, omega: f32, damping: f32) {
        let displacement = self.value - self.target;
        let decay = omega * damping;
        let envelope = (-decay * dt).exp();
        let slope = self.velocity + decay * displacement;
        let (next, derivative) = if damping == 1.0 {
            (displacement + slope * dt, slope)
        } else {
            let frequency = omega * (1.0 - damping * damping).sqrt();
            let (sin, cos) = (frequency * dt).sin_cos();
            (
                displacement * cos + slope * sin / frequency,
                -displacement * frequency * sin + slope * cos,
            )
        };
        self.value = self.target + next * envelope;
        self.velocity = (derivative - decay * next) * envelope;
    }
}

#[derive(Default)]
struct Stats {
    ns: Vec<u128>,
    dirty: Vec<u64>,
}

impl Stats {
    fn push(&mut self, (ns, dirty): (u128, u64)) {
        if dirty > 0 || ns > 0 {
            self.ns.push(ns);
            self.dirty.push(dirty);
        }
    }

    fn row(&mut self, name: &str, canvas: u64) {
        if self.ns.is_empty() {
            println!("{name:<16} (no frames)");
            return;
        }
        self.ns.sort_unstable();
        let pct = |p: f64| {
            let i = ((self.ns.len() as f64 - 1.0) * p).round() as usize;
            self.ns[i] as f64 / 1000.0
        };
        let mean_dirty = self.dirty.iter().sum::<u64>() as f64 / self.dirty.len() as f64;
        println!(
            "{name:<16} n={:>4}  median {:>8.1} us  p95 {:>8.1}  p99 {:>8.1}  max {:>8.1}  dirty {:>5.1}%",
            self.ns.len(),
            pct(0.5),
            pct(0.95),
            pct(0.99),
            pct(1.0),
            100.0 * mean_dirty / canvas as f64,
        );
    }
}

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let scale: f32 = args.next().and_then(|s| s.parse().ok()).unwrap_or(1.5);
    let runs: usize = args.next().and_then(|s| s.parse().ok()).unwrap_or(20);
    slint::platform::set_platform(Box::new(Headless(scale))).map_err(|e| anyhow::anyhow!("{e}"))?;

    let api = Arc::new(FakeShelfApi::with_now(NOW));
    let ui = ShelfWindow::new()?;
    let ctrl = ShelfController::attach_deterministic(ui, api as Arc<dyn ShelfApi>, NOW);
    ctrl.set_reduced_motion(true);
    ctrl.set_theme(ThemeMode::Dark);
    ctrl.set_position(ShelfEdge::Top, 2560.0 / scale, 1392.0 / scale);
    let ui = ctrl.window();
    ui.window()
        .set_size(LogicalSize::new(ui.get_shelf_canvas_width(), ui.get_shelf_canvas_height()));
    ui.show()?;
    ctrl.select_tab("history");
    let win = WINDOW.with(|w| w.borrow().clone()).expect("window");
    let size = win.size();
    let canvas = u64::from(size.width) * u64::from(size.height);
    println!(
        "scale {scale}, canvas {}x{} px, {} runs",
        size.width, size.height, runs
    );

    let hashing = std::env::var_os("RENDER_BENCH_HASH").is_some();
    if hashing {
        CLOCK.set(Some(std::time::Duration::ZERO));
    }
    let mut frames = Frames { buf: Vec::new(), hash: hashing.then_some(0xcbf2_9ce4_8422_2325) };
    let mut cold = Stats::default();
    let mut full = Stats::default();
    let mut open = Stats::default();
    let mut close = Stats::default();
    let mut hover = Stats::default();
    let mut scroll = Stats::default();
    let mut idle = Stats::default();
    let mut first_open = Stats::default();
    let along = ui.get_shelf_along();
    let w = ui.get_shelf_canvas_width();
    let h = ui.get_shelf_height();
    let dt = 1.0 / 60.0;
    #[cfg(windows)]
    let profiler = std::env::var_os("RENDER_BENCH_PROFILE").map(|_| sampler::Profiler::start());
    let total = Instant::now();

    for run in 0..runs {
        // Cold first frame of a freshly allocated buffer, like the first present after show.
        frames.buf = Vec::new();
        win.request_redraw();
        let first = frames.frame(true);
        if run == 0 {
            cold.push(first);
        } else {
            full.push(first);
        }

        // Close then open the notch on the NotchMotion springs.
        let mut reveal = Spring { value: 1.0, velocity: 0.0, target: 0.0 };
        for _ in 0..40 {
            reveal.advance(dt, 36.0, 1.0);
            ui.set_notch_reveal(reveal.value.max(0.0));
            close.push(frames.frame(false));
        }
        ui.set_notch_reveal(0.0);
        frames.frame(false);
        // The first frame of an open: a new buffer (the DIB is released on hide) at reveal 0.
        frames.buf = Vec::new();
        win.request_redraw();
        first_open.push(frames.frame(true));
        let mut reveal = Spring { value: 0.0, velocity: 0.0, target: 1.0 };
        let mut width = Spring { value: along, velocity: 0.0, target: along };
        for _ in 0..40 {
            reveal.advance(dt, 28.0, 0.75);
            width.advance(dt, 28.0, 0.75);
            ui.set_notch_reveal(reveal.value);
            ui.set_notch_width(width.value);
            open.push(frames.frame(false));
        }
        ui.set_notch_reveal(1.0);
        frames.frame(false);

        // Pointer sweep across the card row (hover lift / buttons per card).
        let y = h * 0.62;
        let mut x = (w - along) / 2.0 + 20.0;
        while x < (w + along) / 2.0 - 20.0 {
            win.dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(x, y) });
            hover.push(frames.frame(false));
            x += 12.0;
        }

        // Wheel the card row right then back.
        for i in 0..24 {
            let delta = if i < 12 { -60.0 } else { 60.0 };
            win.dispatch_event(WindowEvent::PointerScrolled {
                position: LogicalPosition::new(w / 2.0, y),
                delta_x: 0.0,
                delta_y: delta,
            });
            scroll.push(frames.frame(false));
            for _ in 0..3 {
                // Let any scroll animation run.
                if !hashing {
                    std::thread::sleep(std::time::Duration::from_millis(4));
                }
                scroll.push(frames.frame(false));
            }
        }
        win.dispatch_event(WindowEvent::PointerExited);
        frames.frame(false);

        // A redraw request with nothing changed.
        for _ in 0..10 {
            win.request_redraw();
            idle.push(frames.frame(false));
        }
    }

    cold.row("cold first", canvas);
    full.row("full repaint", canvas);
    first_open.row("fresh reveal 0", canvas);
    open.row("open spring", canvas);
    close.row("close spring", canvas);
    hover.row("hover sweep", canvas);
    scroll.row("wheel scroll", canvas);
    idle.row("idle redraw", canvas);
    println!("total {:.2} s", total.elapsed().as_secs_f64());
    if let Some(hash) = frames.hash {
        println!("frame hash {hash:016x}");
    }
    #[cfg(windows)]
    if let Some(profiler) = profiler {
        profiler.report();
    }
    Ok(())
}

/// A sampling profiler for the UI thread without ETW (which needs admin): another thread
/// suspends it every ~0.5 ms, unwinds its stack with the x64 unwind tables and counts frames.
/// Symbols come from dbghelp at the end, so build with `--profile profiling` (symbols kept).
#[cfg(windows)]
mod sampler {
    use std::{
        collections::HashMap,
        mem, ptr,
        sync::{
            atomic::{AtomicBool, Ordering},
            Arc, Mutex,
        },
        thread,
        time::Duration,
    };

    use windows_sys::Win32::{
        Foundation::{CloseHandle, HANDLE},
        System::{
            Diagnostics::Debug::{
                GetThreadContext, RtlLookupFunctionEntry, RtlVirtualUnwind, SymFromAddr,
                SymGetLineFromAddr64, SymInitialize, SymSetOptions, IMAGEHLP_LINE64, CONTEXT, CONTEXT_CONTROL_AMD64, SYMBOL_INFO,
                UNW_FLAG_NHANDLER,
            },
            Threading::{
                GetCurrentProcess, GetCurrentThreadId, OpenThread, ResumeThread, SuspendThread,
                THREAD_GET_CONTEXT, THREAD_SUSPEND_RESUME,
            },
        },
    };

    const DEPTH: usize = 48;

    #[repr(C, align(16))]
    struct Ctx(CONTEXT);

    pub struct Profiler {
        stop: Arc<AtomicBool>,
        samples: Arc<Mutex<Vec<[u64; DEPTH]>>>,
        handle: Option<thread::JoinHandle<()>>,
    }

    impl Profiler {
        pub fn start() -> Self {
            let tid = unsafe { GetCurrentThreadId() };
            let stop = Arc::new(AtomicBool::new(false));
            let samples = Arc::new(Mutex::new(Vec::with_capacity(200_000)));
            let (s, out) = (stop.clone(), samples.clone());
            let handle = thread::spawn(move || {
                let thread: HANDLE =
                    unsafe { OpenThread(THREAD_GET_CONTEXT | THREAD_SUSPEND_RESUME, 0, tid) };
                let mut local: Vec<[u64; DEPTH]> = Vec::with_capacity(200_000);
                while !s.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_micros(500));
                    let mut stack = [0u64; DEPTH];
                    if unsafe { SuspendThread(thread) } == u32::MAX {
                        break;
                    }
                    let mut ctx: Ctx = unsafe { mem::zeroed() };
                    ctx.0.ContextFlags = CONTEXT_CONTROL_AMD64 | 0x2 /* INTEGER */;
                    if unsafe { GetThreadContext(thread, &mut ctx.0) } != 0 {
                        // No allocation while the target is suspended (it may hold the heap lock).
                        for slot in stack.iter_mut() {
                            let pc = ctx.0.Rip;
                            if pc == 0 {
                                break;
                            }
                            *slot = pc;
                            let mut base = 0u64;
                            let entry =
                                unsafe { RtlLookupFunctionEntry(pc, &mut base, ptr::null_mut()) };
                            if entry.is_null() {
                                // Leaf function: return address is at RSP.
                                ctx.0.Rip = unsafe { *(ctx.0.Rsp as *const u64) };
                                ctx.0.Rsp += 8;
                            } else {
                                let mut data = ptr::null_mut();
                                let mut frame = 0u64;
                                unsafe {
                                    RtlVirtualUnwind(
                                        UNW_FLAG_NHANDLER,
                                        base,
                                        pc,
                                        entry,
                                        &mut ctx.0,
                                        &mut data,
                                        &mut frame,
                                        ptr::null_mut(),
                                    )
                                };
                            }
                        }
                    }
                    unsafe { ResumeThread(thread) };
                    if stack[0] != 0 {
                        local.push(stack);
                    }
                }
                unsafe { CloseHandle(thread) };
                *out.lock().unwrap() = local;
            });
            Self {
                stop,
                samples,
                handle: Some(handle),
            }
        }

        pub fn report(mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
            let samples = mem::take(&mut *self.samples.lock().unwrap());
            let process = unsafe { GetCurrentProcess() };
            unsafe {
                SymSetOptions(0x2 /* UNDNAME */ | 0x4 /* DEFERRED_LOADS */);
                // Look for the PDB next to the exe.
                let dir = format!(
                    "{}\0",
                    std::env::current_exe().unwrap().parent().unwrap().display()
                );
                SymInitialize(process, dir.as_ptr(), 1);
            }
            let mut names: HashMap<u64, String> = HashMap::new();
            let mut name_of = |pc: u64| -> String {
                names
                    .entry(pc)
                    .or_insert_with(|| {
                        #[repr(C, align(8))]
                        struct Buf([u8; mem::size_of::<SYMBOL_INFO>() + 512]);
                        let mut buf = Buf([0; mem::size_of::<SYMBOL_INFO>() + 512]);
                        let info = buf.0.as_mut_ptr().cast::<SYMBOL_INFO>();
                        unsafe {
                            (*info).SizeOfStruct = mem::size_of::<SYMBOL_INFO>() as u32;
                            (*info).MaxNameLen = 500;
                        }
                        let mut disp = 0u64;
                        if unsafe { SymFromAddr(process, pc, &mut disp, info) } != 0 {
                            let len = unsafe { (*info).NameLen } as usize;
                            let name = unsafe {
                                std::slice::from_raw_parts((*info).Name.as_ptr().cast::<u8>(), len)
                            };
                            String::from_utf8_lossy(name).into_owned()
                        } else {
                            format!("?{pc:#x} e{}", unsafe { windows_sys::Win32::Foundation::GetLastError() })
                        }
                    })
                    .clone()
            };
            let mut lines: HashMap<String, usize> = HashMap::new();
            for stack in &samples {
                let mut line = IMAGEHLP_LINE64 { SizeOfStruct: mem::size_of::<IMAGEHLP_LINE64>() as u32, ..Default::default() };
                let mut d = 0u32;
                let key = if unsafe { SymGetLineFromAddr64(process, stack[0], &mut d, &mut line) } != 0 {
                    let file = unsafe { std::ffi::CStr::from_ptr(line.FileName.cast()) }.to_string_lossy().into_owned();
                    let short = file.rsplit(['\\', '/']).take(2).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("/");
                    format!("{short}:{}", line.LineNumber)
                } else { "?".into() };
                *lines.entry(key).or_default() += 1;
            }
            let mut leaf: HashMap<String, usize> = HashMap::new();
            let mut incl: HashMap<String, usize> = HashMap::new();
            for stack in &samples {
                let mut seen = std::collections::HashSet::new();
                for (i, pc) in stack.iter().take_while(|pc| **pc != 0).enumerate() {
                    // Return addresses point after the call.
                    let name = name_of(if i == 0 { *pc } else { pc - 1 });
                    if i == 0 {
                        *leaf.entry(name.clone()).or_default() += 1;
                    }
                    if seen.insert(name.clone()) {
                        *incl.entry(name).or_default() += 1;
                    }
                }
            }
            let total = samples.len().max(1) as f64;
            let print = |title: &str, map: &HashMap<String, usize>, n: usize| {
                let mut rows: Vec<_> = map.iter().collect();
                rows.sort_by(|a, b| b.1.cmp(a.1));
                println!("\n{title} ({} samples)", samples.len());
                for (name, count) in rows.into_iter().take(n) {
                    let mut name = name.clone();
                    name.truncate(150);
                    println!("{:>6.2}%  {name}", 100.0 * *count as f64 / total);
                }
            };
            print("self time", &leaf, 45);
            // Who calls the hottest non-wait functions (first frame outside the leaf's module
            // helpers): pass RENDER_BENCH_CALLERS=name1,name2.
            if let Some(list) = std::env::var_os("RENDER_BENCH_CALLERS") {
                for want in list.to_string_lossy().split(',') {
                    let mut callers: HashMap<String, usize> = HashMap::new();
                    for stack in &samples {
                        let frames: Vec<String> = stack
                            .iter()
                            .take_while(|pc| **pc != 0)
                            .enumerate()
                            .map(|(i, pc)| name_of(if i == 0 { *pc } else { pc - 1 }))
                            .collect();
                        if let Some(pos) = frames.iter().position(|f| f.contains(want)) {
                            let chain = frames[pos + 1..]
                                .iter()
                                .take(4)
                                .map(|s| s.chars().take(70).collect::<String>())
                                .collect::<Vec<_>>()
                                .join(" < ");
                            *callers.entry(chain).or_default() += 1;
                        }
                    }
                    print(&format!("callers of {want}"), &callers, 8);
                }
            }
            print("inclusive", &incl, 70);
            print("self by line", &lines, 40);
        }
    }
}

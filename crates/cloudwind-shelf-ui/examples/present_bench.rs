//! Frame cost and pacing of the real shelf render pipeline: the native Win32 platform, the
//! layered DIB, `UpdateLayeredWindowIndirect` and the compositor-clocked `NotchMotion`.
//!
//! The shelf window is parked far off-screen (x = -20000) and shown without activation, so it
//! never appears on the desktop or takes focus. Input is posted to the shelf's own HWND. Each
//! cycle: open spring, pointer sweep over the cards, wheel scrolling, idle, close spring. The
//! frame trace (`CLOUDWIND_SHELF_FRAME_TRACE`) records per present: render time, ULW time and
//! dirty area; this example summarises it per phase, with present intervals against the
//! compositor refresh period.
//!
//! ```powershell
//! cargo run --release -p cloudwind-shelf-ui --example present_bench -- [cycles]
//! ```

#[cfg(not(windows))]
fn main() {
    eprintln!("present_bench measures the Win32 layered-window pipeline.");
}

#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    bench::run()
}

#[cfg(windows)]
mod bench {
    use std::{
        cell::{Cell, RefCell},
        rc::Rc,
        sync::Arc,
        time::{Duration, Instant},
    };

    use cloudwind_platform::{Rect, ShelfWindowHandle};
    use cloudwind_shelf_core::{fake::FakeShelfApi, ShelfApi, ShelfEdge};
    use cloudwind_shelf_ui::{
        slint::{self, ComponentHandle, Timer, TimerMode},
        windows::{select_notch_backend, NotchSurface},
        NotchMotion, ShelfController, ShelfWindow, ThemeMode,
    };
    use windows_sys::Win32::{
        Foundation::HWND,
        Graphics::Dwm::{DwmGetCompositionTimingInfo, DWM_TIMING_INFO},
        System::{
            ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX},
            Threading::{GetCurrentProcess, GetProcessTimes},
        },
        UI::WindowsAndMessaging::{PostMessageW, WM_MOUSEMOVE, WM_MOUSEWHEEL},
    };

    const OFFSCREEN: i32 = -20_000;
    const PHASES: [&str; 5] = ["open", "hover", "scroll", "idle", "close"];
    const PHASE_MS: [u64; 5] = [700, 400, 500, 1000, 500];

    fn refresh_period() -> f64 {
        let mut t = DWM_TIMING_INFO {
            cbSize: std::mem::size_of::<DWM_TIMING_INFO>() as u32,
            ..Default::default()
        };
        if unsafe { DwmGetCompositionTimingInfo(std::ptr::null_mut(), &mut t) } >= 0
            && t.rateRefresh.uiNumerator != 0
        {
            1000.0 * f64::from(t.rateRefresh.uiDenominator) / f64::from(t.rateRefresh.uiNumerator)
        } else {
            1000.0 / 60.0
        }
    }

    fn cpu_ms() -> f64 {
        let (mut c, mut e, mut k, mut u) = Default::default();
        unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u) };
        let t = |f: windows_sys::Win32::Foundation::FILETIME| {
            (u64::from(f.dwHighDateTime) << 32 | u64::from(f.dwLowDateTime)) as f64 / 10_000.0
        };
        t(k) + t(u)
    }

    fn mem() -> (f64, f64) {
        let mut c = PROCESS_MEMORY_COUNTERS_EX::default();
        let size = std::mem::size_of_val(&c) as u32;
        c.cb = size;
        unsafe { GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut c).cast(), size) };
        let mib = |b: usize| b as f64 / 1048576.0;
        (mib(c.PrivateUsage), mib(c.WorkingSetSize))
    }

    fn lparam(x: i32, y: i32) -> isize {
        ((x as u16 as usize) | ((y as u16 as usize) << 16)) as isize
    }

    struct Frame {
        at_ms: f64,
        render_us: f64,
        ulw_us: f64,
        dirty: f64,
    }

    fn pct(v: &mut [f64], p: f64) -> f64 {
        if v.is_empty() {
            return f64::NAN;
        }
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        v[((v.len() as f64 - 1.0) * p).round() as usize]
    }

    pub fn run() -> anyhow::Result<()> {
        let cycles: usize = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(10);
        clock_jitter();
        let trace = std::env::temp_dir().join(format!("cw-present-bench-{}.csv", std::process::id()));
        std::env::set_var("CLOUDWIND_SHELF_FRAME_TRACE", &trace);
        select_notch_backend()?;

        let api: Arc<dyn ShelfApi> = Arc::new(FakeShelfApi::with_now(1_800_000_000));
        let ui = ShelfWindow::new()?;
        ui.set_native_host(true);
        let native = ShelfWindowHandle::from_window(&ui.window().window_handle())?;
        let hwnd = native.hwnd().expect("HWND") as HWND;
        let surface = NotchSurface::attach(&ui, &native, |e| eprintln!("render error: {e:#}"))?;
        // The frame trace clock starts inside `attach`; start ours right after so trace times
        // are never earlier than the bench marks they follow.
        let base = Instant::now();
        let motion = NotchMotion::new(&ui, surface.clone(), || {});
        let ctrl = ShelfController::attach_deterministic(ui, api, 1_800_000_000);
        ctrl.set_theme(ThemeMode::Dark);
        let scale = ctrl.window().window().scale_factor();
        ctrl.set_position(ShelfEdge::Top, 2560.0 / scale, 1392.0 / scale);
        ctrl.select_tab("history");
        let place = {
            let surface = surface.clone();
            move |ui: &ShelfWindow| {
                let w = (ui.get_shelf_canvas_width() * scale).ceil() as u32;
                let h = (ui.get_shelf_canvas_height() * scale).ceil() as u32;
                surface.set_bounds(Rect::new(OFFSCREEN, OFFSCREEN, w, h));
            }
        };
        place(ctrl.window());
        let (pb0, ws0) = mem();

        // Phase boundaries (ms since `base`) and the open-call times for first-frame latency.
        let marks: Rc<RefCell<Vec<(usize, f64)>>> = Rc::default();
        let opens: Rc<RefCell<Vec<f64>>> = Rc::default();
        let step = Rc::new(Cell::new(0usize));
        let phase_start = Rc::new(Cell::new(Instant::now()));
        let tick = Rc::new(Cell::new(0u32));
        let cpu_start = cpu_ms();
        let timer = Timer::default();
        let ctrl = Rc::new(ctrl);
        {
            let (marks, opens, step, phase_start, tick, motion, ctrl) = (
                marks.clone(),
                opens.clone(),
                step.clone(),
                phase_start.clone(),
                tick.clone(),
                motion.clone(),
                ctrl.clone(),
            );
            let mut shown = false;
            timer.start(TimerMode::Repeated, Duration::from_millis(8), move || {
                let s = step.get();
                if s >= cycles * PHASES.len() {
                    let _ = slint::quit_event_loop();
                    return;
                }
                let phase = s % PHASES.len();
                let ui = ctrl.window();
                let w = ui.get_shelf_canvas_width();
                let along = ui.get_shelf_along();
                let h = ui.get_shelf_height();
                let t = tick.get();
                tick.set(t + 1);
                if t == 0 {
                    marks.borrow_mut().push((phase, base.elapsed().as_secs_f64() * 1000.0));
                    match PHASES[phase] {
                        "open" => {
                            ctrl.resume();
                            opens.borrow_mut().push(base.elapsed().as_secs_f64() * 1000.0);
                            motion.open(false);
                            if !shown {
                                ui.show().expect("show");
                                shown = true;
                            } else {
                                ui.show().expect("show");
                            }
                        }
                        "close" => motion.close(),
                        _ => {}
                    }
                }
                let y = (h * 0.62 * scale) as i32;
                match PHASES[phase] {
                    "hover" => {
                        let left = (w - along) / 2.0 + 20.0;
                        let x = left + (t as f32 * 9.0) % (along - 40.0);
                        unsafe { PostMessageW(hwnd, WM_MOUSEMOVE, 0, lparam((x * scale) as i32, y)) };
                    }
                    "scroll" if t % 4 == 0 => {
                        let delta: i16 = if (t / 4) % 12 < 6 { -120 } else { 120 };
                        let x = OFFSCREEN + (w * scale / 2.0) as i32;
                        unsafe {
                            PostMessageW(
                                hwnd,
                                WM_MOUSEWHEEL,
                                ((delta as u16 as usize) << 16) as usize,
                                lparam(x, OFFSCREEN + y),
                            )
                        };
                    }
                    _ => {}
                }
                if phase_start.get().elapsed() >= Duration::from_millis(PHASE_MS[phase]) {
                    if PHASES[phase] == "close" {
                        let _ = ui.hide();
                        surface_release(&ctrl);
                    }
                    step.set(s + 1);
                    tick.set(0);
                    phase_start.set(Instant::now());
                }
            });
        }
        // Keep `surface` alive and give the timer closure a way to release the DIB on hide.
        SURFACE.with(|s| *s.borrow_mut() = Some(surface.clone()));
        slint::run_event_loop_until_quit()?;
        let cpu = cpu_ms() - cpu_start;
        let (pb1, ws1) = mem();
        drop(timer);

        let period = refresh_period();
        let text = std::fs::read_to_string(&trace)?;
        let _ = std::fs::remove_file(&trace);
        let frames: Vec<Frame> = text
            .lines()
            .skip(1)
            .filter_map(|l| {
                let v: Vec<f64> = l.split(',').filter_map(|x| x.parse().ok()).collect();
                (v.len() == 5).then(|| Frame {
                    at_ms: v[0] / 1e6,
                    render_us: v[1] / 1e3,
                    ulw_us: v[2] / 1e3,
                    dirty: v[3] / v[4],
                })
            })
            .collect();
        let marks = marks.borrow();
        let phase_of = |at: f64| -> Option<(usize, usize)> {
            let i = marks.iter().rposition(|(_, start)| *start <= at)?;
            Some((marks[i].0, i))
        };
        println!(
            "scale {scale}, refresh period {period:.2} ms, {cycles} cycles, {} presents, CPU {cpu:.0} ms",
            frames.len()
        );
        println!(
            "memory: private {pb0:.2} -> {pb1:.2} MiB, WS {ws0:.2} -> {ws1:.2} MiB (end: hidden, DIB released)"
        );
        println!(
            "{:<7} {:>5} {:>21} {:>21} {:>8} {:>26} {:>6}",
            "phase", "n", "render med/p95/p99 us", "ULW med/p95/p99 us", "dirty%", "interval med/p95/max ms", "late"
        );
        for (pi, name) in PHASES.iter().enumerate() {
            let mut render = Vec::new();
            let mut ulw = Vec::new();
            let mut dirty = 0.0;
            let mut intervals = Vec::new();
            let mut late = 0;
            let mut prev: Option<(usize, f64)> = None;
            for f in &frames {
                let Some((p, inst)) = phase_of(f.at_ms) else { continue };
                if p != pi {
                    prev = None;
                    continue;
                }
                render.push(f.render_us);
                ulw.push(f.ulw_us);
                dirty += f.dirty;
                if let Some((pinst, pat)) = prev {
                    if pinst == inst && (*name == "open" || *name == "close") {
                        let d = f.at_ms - pat;
                        if d > period * 1.5 {
                            late += 1;
                        }
                        intervals.push(d);
                    }
                }
                prev = Some((inst, f.at_ms));
            }
            let n = render.len();
            println!(
                "{name:<7} {n:>5} {:>7.0}/{:>6.0}/{:>6.0} {:>7.0}/{:>6.0}/{:>6.0} {:>8.1} {:>8.2}/{:>8.2}/{:>8.2} {late:>6}",
                pct(&mut render, 0.5),
                pct(&mut render, 0.95),
                pct(&mut render, 0.99),
                pct(&mut ulw, 0.5),
                pct(&mut ulw, 0.95),
                pct(&mut ulw, 0.99),
                100.0 * dirty / n.max(1) as f64,
                pct(&mut intervals, 0.5),
                pct(&mut intervals, 0.95),
                pct(&mut intervals, 1.0),
            );
        }
        let settled = frames
            .iter()
            .filter(|f| matches!(phase_of(f.at_ms), Some((3, i)) if f.at_ms - marks[i].1 > 450.0))
            .count();
        println!("idle: presents more than 450 ms after the last wheel: {settled}");
        // First present after each open() call (cycle 0 is the cold open).
        let opens = opens.borrow();
        let latency: Vec<f64> = opens
            .iter()
            .filter_map(|o| frames.iter().find(|f| f.at_ms >= *o).map(|f| f.at_ms - o))
            .collect();
        let first: Vec<(f64, f64)> = opens
            .iter()
            .filter_map(|o| frames.iter().find(|f| f.at_ms >= *o).map(|f| (f.render_us, f.ulw_us)))
            .collect();
        if let Some(((cr, cu), warm)) = first.split_first() {
            let mut wr: Vec<f64> = warm.iter().map(|w| w.0).collect();
            let mut wu: Vec<f64> = warm.iter().map(|w| w.1).collect();
            println!(
                "first frame of an open: render cold {cr:.0} us, warm median {:.0} us; ULW cold {cu:.0} us, warm median {:.0} us",
                pct(&mut wr, 0.5),
                pct(&mut wu, 0.5)
            );
        }
        if let Some((cold, warm)) = latency.split_first() {
            let mut warm = warm.to_vec();
            println!(
                "open() -> first present: cold {cold:.2} ms, warm median {:.2} / max {:.2} ms",
                pct(&mut warm, 0.5),
                pct(&mut warm, 1.0)
            );
        }
        Ok(())
    }

    /// How evenly the frame clock that drives the springs advances: the wake time after each
    /// compositor tick, which is what `wait_for_compositor_frame` returns. (DWM's `qpcVBlank`
    /// is no alternative: it stops advancing while nothing on screen changes.)
    fn clock_jitter() {
        let mut wake = Vec::new();
        for _ in 0..240 {
            wake.push(cloudwind_platform::wait_for_compositor_frame());
        }
        let mut steps: Vec<f64> =
            wake.windows(2).map(|w| (w[1] - w[0]).as_secs_f64() * 1000.0).collect();
        let mean = steps.iter().sum::<f64>() / steps.len() as f64;
        let mut dev: Vec<f64> = steps.iter().map(|x| (x - mean).abs()).collect();
        println!(
            "frame clock: mean step {mean:.3} ms, |step - mean| median {:.3} p95 {:.3} max {:.3} ms, min/max step {:.3}/{:.3} ms",
            pct(&mut dev, 0.5),
            pct(&mut dev, 0.95),
            pct(&mut dev, 1.0),
            pct(&mut steps, 0.0),
            pct(&mut steps, 1.0),
        );
    }

    thread_local! {
        static SURFACE: RefCell<Option<Rc<NotchSurface>>> = const { RefCell::new(None) };
    }

    fn surface_release(ctrl: &ShelfController) {
        ctrl.suspend();
        SURFACE.with(|s| {
            if let Some(s) = s.borrow().as_ref() {
                s.release_buffer();
            }
        });
    }
}

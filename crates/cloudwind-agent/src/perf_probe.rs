//! Perf probe for the whole-process shelf harness (`examples/shelf_perf.rs`,
//! docs/perf/HARNESS.md).
//!
//! Only exists when `CLOUDWIND_PERF_PROBE=<dir>` is set: a message-only window on the UI thread
//! that the harness drives with `SendMessageTimeoutW` (the probe writes its HWND to
//! `<dir>/probe.hwnd`). Commands go through the same `Host` paths the tray, hotkey and arrival
//! use, so nothing is simulated except the trigger. Without the variable nothing is created.

use std::{
    cell::RefCell,
    fmt::Write as _,
    path::PathBuf,
    ptr,
    sync::Arc,
    time::{Duration, Instant},
};

use cloudwind_shelf_ui::{perf, slint, StatusNotice};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HWND, LPARAM, LRESULT, RECT, WPARAM},
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
        },
        LibraryLoader::{GetModuleHandleW, GetProcAddress},
        Memory::{
            GetProcessHeap, GetProcessHeaps, HeapLock, HeapUnlock, HeapWalk, VirtualQuery,
            MEMORY_BASIC_INFORMATION, MEM_COMMIT, MEM_IMAGE, MEM_MAPPED, MEM_PRIVATE, PAGE_GUARD,
            PROCESS_HEAP_ENTRY,
        },
        ProcessStatus::{K32QueryWorkingSetEx, PSAPI_WORKING_SET_EX_INFORMATION},
        Threading::{
            GetCurrentProcess, GetCurrentProcessId, GetThreadDescription, OpenThread,
            THREAD_QUERY_INFORMATION,
        },
    },
    UI::Input::KeyboardAndMouse::{GetFocus, SetActiveWindow, SetFocus},
    UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, GetForegroundWindow, GetWindowRect, PostMessageW,
        RegisterClassExW, HWND_MESSAGE, WM_APP, WM_CHAR, WM_MOUSEWHEEL, WNDCLASSEXW,
    },
};

use super::{with_host, with_window, Host, Reveal};
use crate::runtime::Runtime;

pub(super) const ENV: &str = "CLOUDWIND_PERF_PROBE";

const PROCESS_HEAP_REGION: u16 = 0x1;
const PROCESS_HEAP_UNCOMMITTED_RANGE: u16 = 0x2;
const PROCESS_HEAP_ENTRY_BUSY: u16 = 0x4;

/// Commands (`WM_APP + 0x200 + n`). Keep in sync with `examples/shelf_perf.rs`.
const BASE: u32 = WM_APP + 0x200;
const PING: u32 = BASE;
const OPEN: u32 = BASE + 1;
const HIDE: u32 = BASE + 2;
const STATUS: u32 = BASE + 3;
const WHEEL: u32 = BASE + 4;
const FOCUS_SEARCH: u32 = BASE + 5;
const CHAR: u32 = BASE + 6;
const CLEAR_SEARCH: u32 = BASE + 7;
const PREVIEW: u32 = BASE + 8;
const PREVIEW_CLOSE: u32 = BASE + 9;
const NOTCH: u32 = BASE + 10;
const TRACE: u32 = BASE + 11;
const MEMDUMP: u32 = BASE + 12;
const QUIT: u32 = BASE + 13;
const MARK: u32 = BASE + 14;
/// Ablation: drop the hidden shelf window (Slint tree, controller, surface); the next open
/// recreates it.
const DROP_WINDOW: u32 = BASE + 15;
/// Run the production `trim_memory` now.
const TRIM: u32 = BASE + 16;
const QUERY_UNIT: u32 = BASE + 17;
/// Locally activate and focus the shelf window (see `ACTIVATE` in `wnd_proc`).
const ACTIVATE: u32 = BASE + 18;
const PAGE_SCROLL: u32 = BASE + 19;
const SCROLL_OFFSET: u32 = BASE + 20;
const CARD_COUNT: u32 = BASE + 21;
const CARD_STRIDE: u32 = BASE + 22;
const VIEWPORT_EXTENT: u32 = BASE + 23;
/// First card index under the scroll offset (low 32 bits) and total cards (high 32 bits).
const SCROLL_INFO: u32 = BASE + 24;
/// Sum over every process heap: busy (live) KiB in the low 32 bits, committed KiB in the high.
const HEAP_STAT: u32 = BASE + 25;
/// Keyboard navigation step through the card row's `key-navigate` callback (wParam = delta).
const KEY_NAV: u32 = BASE + 26;
/// Inject a realistic closed-state capture burst (text, links, images) through the production
/// capture pipeline into the shelf store (`wparam` = item count, default 20).
const CAPTURE_BURST: u32 = BASE + 27;
/// Play or pause the previewed video (its Play button / Space).
const VIDEO_TOGGLE: u32 = BASE + 28;
/// The previewed video's state: 0 none, 1 idle, 2 loading, 3 paused, 4 playing, 5 ended,
/// 6 unsupported.
const VIDEO_STATE: u32 = BASE + 29;
/// Exercise closed-state hover/hot-zone Win32 paths on the private desktop without moving the
/// real mouse: 0 = monitor_metrics (SHAppBarMessage), 1 = suppression (SHQueryUserNotificationState
/// + DwmGetWindowAttribute), 2 = hot-zone layered strip show/hide cycle.
const SIM_HOVER_POLL: u32 = BASE + 30;
/// Exercise clipboard source-app icon resolution (0) or excluded capture (1) without touching
/// the real OS clipboard.
const SIM_CLIPBOARD_SOURCE: u32 = BASE + 31;
/// Register a scratch paired device for loopback LAN heartbeat testing; writes port + token to
/// `<probe_dir>/lan_test.txt`.
const PAIR_TEST_DEVICE: u32 = BASE + 32;
/// Card counter `wparam` of `ShelfController::perf_card_counters` (materialised cards, Rust card
/// window rows, cached artwork rasters, their bytes, cached source icons); -1 while no window.
const CARD_COUNTERS: u32 = BASE + 33;
const LAST: u32 = CARD_COUNTERS;

struct Probe {
    dir: PathBuf,
    epoch: Instant,
    events: Vec<(Instant, &'static str, i64)>,
    runtime: Arc<Runtime>,
}

thread_local! {
    static PROBE: RefCell<Option<Probe>> = const { RefCell::new(None) };
}

/// Install the probe when `CLOUDWIND_PERF_PROBE` is set. Runs on the UI thread.
pub(super) fn install(runtime: Arc<Runtime>) {
    let Some(dir) = std::env::var_os(ENV).map(PathBuf::from) else {
        return;
    };
    let _ = std::fs::create_dir_all(&dir);
    perf::enable();
    let class = windows_sys::w!("SlipstreamPerfProbe");
    let hwnd = unsafe {
        let hinstance = GetModuleHandleW(ptr::null());
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance,
            lpszClassName: class,
            ..std::mem::zeroed()
        };
        RegisterClassExW(&wc);
        CreateWindowExW(
            0,
            class,
            ptr::null(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            ptr::null_mut(),
            hinstance,
            ptr::null(),
        )
    };
    if hwnd.is_null() {
        return;
    }
    PROBE.with_borrow_mut(|probe| {
        *probe = Some(Probe {
            dir: dir.clone(),
            epoch: Instant::now(),
            events: Vec::with_capacity(4096),
            runtime,
        })
    });
    let _ = std::fs::write(
        dir.join("probe.hwnd"),
        format!("{} {}", hwnd as isize, std::process::id()),
    );
}

pub(super) fn event(name: &'static str, arg: i64) {
    #[cfg(feature = "exp-alloc-trace")]
    crate::alloc_trace::set_phase(name);
    PROBE.with_borrow_mut(|probe| {
        if let Some(probe) = probe {
            probe.events.push((Instant::now(), name, arg));
        }
    });
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if !(BASE..=LAST).contains(&msg) {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    match msg {
        PING => 1,
        OPEN => {
            event("open", wparam as i64);
            with_host(|host| {
                let reason = if wparam == 0 {
                    Reveal::Browse { open_drop: false }
                } else {
                    Reveal::Hover {
                        point: cloudwind_platform::Point { x: 0, y: 0 },
                        open_drop: false,
                    }
                };
                host.reveal(reason);
            });
            1
        }
        ACTIVATE => {
            // What a successful hover `SetForegroundWindow` does on the input desktop. The private
            // desktop refuses foreground changes, but local activation and focus still run the
            // same WM_ACTIVATE / WM_SETFOCUS / WM_IME_SETCONTEXT path on the UI thread.
            with_window(|window| unsafe {
                SetActiveWindow(window.hwnd());
                SetFocus(window.hwnd());
            });
            1
        }
        HIDE => {
            event("hide", 0);
            with_host(Host::hide);
            1
        }
        STATUS => status(),
        WHEEL => {
            event("wheel", wparam as i64);
            wheel(wparam as i32);
            1
        }
        PAGE_SCROLL => with_window(|window| {
            let ui = window.ui();
            let extent = ui.get_card_viewport_extent();
            let end = (ui.get_total_card_count() as f32 * ui.get_card_stride() - ui.get_card_gap()
                + 2.0 * ui.get_list_pad()
                - extent)
                .max(0.0);
            let direction = if wparam == 0 { -1.0 } else { 1.0 };
            let target = (ui.get_card_scroll_target() + direction * extent).clamp(0.0, end);
            ui.set_card_scroll_target(target);
            (target * 10.0).round() as isize
        })
        .unwrap_or(-1),
        SCROLL_OFFSET => {
            with_window(|window| (window.ui().get_card_scroll_x() * 10.0).round() as isize)
                .unwrap_or(-1)
        }
        CARD_COUNT => {
            with_window(|window| window.ui().get_total_card_count() as isize).unwrap_or(-1)
        }
        CARD_STRIDE => {
            with_window(|window| (window.ui().get_card_stride() * 10.0).round() as isize)
                .unwrap_or(-1)
        }
        VIEWPORT_EXTENT => {
            with_window(|window| (window.ui().get_card_viewport_extent() * 10.0).round() as isize)
                .unwrap_or(-1)
        }
        FOCUS_SEARCH => {
            event("focus_search", 0);
            with_window(|window| window.ui().invoke_focus_search());
            1
        }
        CHAR => {
            event("char", wparam as i64);
            if let Some(shelf) = with_window(|window| window.hwnd()) {
                unsafe { PostMessageW(shelf, WM_CHAR, wparam, 1) };
            }
            1
        }
        CLEAR_SEARCH => {
            event("clear_search", 0);
            with_window(|window| window.controller.set_search(""));
            1
        }
        QUERY_UNIT => with_window(|window| {
            window
                .ui()
                .get_search_query()
                .encode_utf16()
                .nth(wparam)
                .map_or(0, |unit| unit as isize)
        })
        .unwrap_or(-1),
        PREVIEW => {
            event("preview", wparam as i64);
            with_window(|window| window.controller.preview_card(wparam));
            1
        }
        VIDEO_TOGGLE => {
            event("video_toggle", 0);
            with_window(|window| window.controller.toggle_preview_video());
            1
        }
        VIDEO_STATE => {
            with_window(
                |window| match window.controller.preview_video_state().as_str() {
                    "idle" => 1,
                    "loading" => 2,
                    "paused" => 3,
                    "playing" => 4,
                    "ended" => 5,
                    "unsupported" => 6,
                    _ => 0,
                },
            )
            .unwrap_or(0)
        }
        PREVIEW_CLOSE => {
            event("preview_close", 0);
            with_window(|window| window.controller.close_preview());
            1
        }
        NOTCH => {
            event("notch", 0);
            with_host(|host| host.show_notch(StatusNotice::Received, "Perf phone", None));
            1
        }
        SCROLL_INFO => with_window(|window| {
            let ui = window.ui();
            let stride = ui.get_card_stride().max(1.0);
            let first = (ui.get_card_scroll_x() / stride).round().max(0.0) as isize;
            first | ((ui.get_total_card_count().max(0) as isize) << 32)
        })
        .unwrap_or(-1),
        HEAP_STAT => heap_stat(),
        KEY_NAV => {
            event("key_nav", wparam as i32 as i64);
            with_window(|window| window.ui().invoke_key_navigate(wparam as i32));
            1
        }
        TRACE => write_trace(wparam) as LRESULT,
        MEMDUMP => write_memdump(wparam) as LRESULT,
        DROP_WINDOW => {
            event("drop_window", 0);
            let dropped = with_host(|host| {
                let hidden = host
                    .window
                    .borrow()
                    .as_ref()
                    .is_some_and(|w| !w.visibility.is_mapped());
                let window = if hidden {
                    host.window.borrow_mut().take()
                } else {
                    None
                };
                let dropped = window.is_some();
                drop(window);
                if dropped {
                    host.refresh_inputs();
                }
                dropped
            });
            crate::runtime::trim_memory();
            LRESULT::from(dropped == Some(true))
        }
        TRIM => {
            crate::runtime::trim_memory();
            1
        }
        MARK => {
            event("mark", wparam as i64);
            1
        }
        CAPTURE_BURST => {
            event("capture_burst", wparam as i64);
            inject_capture_burst(wparam) as LRESULT
        }
        SIM_HOVER_POLL => sim_hover_poll(wparam) as LRESULT,
        SIM_CLIPBOARD_SOURCE => sim_clipboard_source(wparam) as LRESULT,
        PAIR_TEST_DEVICE => pair_test_device() as LRESULT,
        CARD_COUNTERS => with_window(|window| {
            window
                .controller
                .perf_card_counters()
                .get(wparam)
                .copied()
                .unwrap_or(0) as isize
        })
        .unwrap_or(-1),
        QUIT => {
            event("quit", 0);
            PROBE.with_borrow(|probe| {
                if let Some(probe) = probe {
                    probe.runtime.request_shutdown();
                }
            });
            let _ = slint::quit_event_loop();
            1
        }
        _ => 0,
    }
}

/// Bits: 1 shown, 2 mapped, 4 preview open, 8 status notch up, 16 shelf window exists,
/// 32 creating, 64 the shelf is the foreground window, 128 the shelf has keyboard focus,
/// 256 `msctf.dll` loaded, 512 `TextInputFramework.dll` loaded. Bits 16.. hold milliseconds
/// since the last presented frame (capped).
fn status() -> LRESULT {
    let mut bits = 0isize;
    with_host(|host| {
        if host.creating.get() || host.pending.borrow().is_some() {
            bits |= 32;
        }
        if host.notch.borrow().is_some() {
            bits |= 8;
        }
        if let Some(window) = host.window.borrow().as_ref() {
            bits |= 16;
            let hwnd = window.hwnd();
            if unsafe { GetForegroundWindow() } == hwnd {
                bits |= 64;
            }
            if unsafe { GetFocus() } == hwnd {
                bits |= 128;
            }
            if window.visibility.is_open() {
                bits |= 1;
            }
            if window.visibility.is_mapped() {
                bits |= 2;
            }
            if window.controller.preview_open() {
                bits |= 4;
            }
        }
    });
    let loaded = |name: &str| {
        let name: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        !unsafe { GetModuleHandleW(name.as_ptr()) }.is_null()
    };
    if loaded("msctf.dll") {
        bits |= 256;
    }
    if loaded("TextInputFramework.dll") {
        bits |= 512;
    }
    let idle = perf::last_frame_end()
        .map(|end| end.elapsed().min(Duration::from_millis(60_000)).as_millis() as isize)
        .unwrap_or(60_000);
    bits | (idle << 16)
}

/// Live (busy) and committed bytes summed over every heap, as KiB (see `HEAP_STAT`).
fn heap_stat() -> LRESULT {
    let mut heaps = [ptr::null_mut(); 64];
    let count = unsafe { GetProcessHeaps(heaps.len() as u32, heaps.as_mut_ptr()) as usize };
    let (mut busy, mut committed) = (0usize, 0usize);
    for &heap in heaps.iter().take(count.min(heaps.len())) {
        unsafe {
            if HeapLock(heap) == 0 {
                continue;
            }
            let mut entry: PROCESS_HEAP_ENTRY = std::mem::zeroed();
            while HeapWalk(heap, &mut entry) != 0 {
                let flags = entry.wFlags;
                if flags & PROCESS_HEAP_REGION != 0 {
                    committed += entry.Anonymous.Region.dwCommittedSize as usize;
                } else if flags & PROCESS_HEAP_ENTRY_BUSY != 0 {
                    busy += entry.cbData as usize;
                }
            }
            HeapUnlock(heap);
        }
    }
    ((busy / 1024) as isize & 0xFFFF_FFFF) | (((committed / 1024) as isize) << 32)
}

/// A wheel notch over the card row, through the real `WM_MOUSEWHEEL` path (screen point in
/// `lParam`, as Windows sends it). The pointer itself never moves.
fn wheel(delta: i32) {
    let Some(shelf) = with_window(|window| window.hwnd()) else {
        return;
    };
    let mut rect = RECT::default();
    unsafe { GetWindowRect(shelf, &mut rect) };
    let x = (rect.left + rect.right) / 2;
    let y = (rect.top + rect.bottom) / 2;
    let lparam = ((y as u32 & 0xFFFF) << 16) | (x as u32 & 0xFFFF);
    let wparam = ((delta as u32 & 0xFFFF) << 16) as usize;
    unsafe { PostMessageW(shelf, WM_MOUSEWHEEL, wparam, lparam as isize) };
}

/// Append events and frames since the last call to `<dir>/trace-<tag>.txt`. Returns lines written.
fn write_trace(tag: usize) -> usize {
    PROBE.with_borrow_mut(|probe| {
        let Some(probe) = probe else { return 0 };
        let us = |t: Instant| t.saturating_duration_since(probe.epoch).as_micros();
        let mut out = String::new();
        let mut events = std::mem::take(&mut probe.events);
        events.extend(
            perf::take_marks()
                .into_iter()
                .map(|(at, name)| (at, name, 0)),
        );
        events.sort_by_key(|event| event.0);
        for (at, name, arg) in &events {
            let _ = writeln!(out, "E {} {name} {arg}", us(*at));
        }
        let frames = perf::take_frames();
        for frame in &frames {
            let _ = writeln!(
                out,
                "F {} {} {}",
                frame.hwnd,
                us(frame.start),
                us(frame.end)
            );
        }
        let _ = std::fs::write(probe.dir.join(format!("trace-{tag}.txt")), out);
        events.len() + frames.len()
    })
}

type NtQueryInformationThread =
    unsafe extern "system" fn(isize, u32, *mut std::ffi::c_void, u32, *mut u32) -> i32;

#[repr(C)]
#[derive(Default)]
struct ThreadBasicInformation {
    exit_status: i32,
    teb: usize,
    client_id: [usize; 2],
    affinity: usize,
    priority: i32,
    base_priority: i32,
}

#[derive(Default, Clone, Copy)]
struct HeapStats {
    committed: usize,
    uncommitted: usize,
    busy_count: usize,
    busy_bytes: usize,
    overhead: usize,
    free_bytes: usize,
    /// Busy allocations by size: <=64, <=256, <=1K, <=4K, <=16K, <=64K, <=256K, <=1M, >1M.
    hist_count: [usize; 9],
    hist_bytes: [usize; 9],
}

fn bucket(size: usize) -> usize {
    [64, 256, 1024, 4096, 16384, 65536, 262_144, 1_048_576]
        .iter()
        .position(|&limit| size <= limit)
        .unwrap_or(8)
}

/// Inject a realistic burst of clipboard captures (text, links, images) through the production
/// capture path while the shelf is closed, exercising SQLite writes, retention sweep, and thumbnail
/// generation.
fn inject_capture_burst(count: usize) -> usize {
    use cloudwind_shelf_core::{
        capture::{execute_owned_capture, CaptureImage, CaptureInput},
        now_secs, CapturePolicy,
    };

    let count = if count == 0 { 20 } else { count };
    let (runtime, store) = match PROBE.with_borrow(|probe| {
        let probe = probe.as_ref()?;
        let store = probe.runtime.shelf_bridge.get()?.store().clone();
        Some((Arc::clone(&probe.runtime), store))
    }) {
        Some(pair) => pair,
        None => return 0,
    };
    let _work = runtime.begin_background_work();
    let policy = CapturePolicy {
        enabled: true,
        paused: false,
        ..CapturePolicy::default()
    };
    let now = now_secs();
    let mut stored = 0usize;
    for i in 0..count {
        let mut input = CaptureInput {
            remote_clipboard: false,
            sequence: 100_000 + i as u32,
            grain_dictation_id: None,
            text: None,
            html: None,
            rtf: None,
            files: Vec::new(),
            image: None,
            source: None,
            excluded: false,
        };
        match i % 4 {
            0 => {
                // 640x400 RGBA clipboard image -> writes PNG + triggers thumbnail worker.
                let (w, h) = (640u32, 400u32);
                let mut rgba = vec![255u8; (w * h * 4) as usize];
                for y in 0..h {
                    for x in 0..w {
                        let idx = ((y * w + x) * 4) as usize;
                        rgba[idx] = ((x + i as u32 * 37) % 256) as u8;
                        rgba[idx + 1] = ((y + i as u32 * 71) % 256) as u8;
                        rgba[idx + 2] = (((x ^ y) + i as u32 * 13) % 256) as u8;
                    }
                }
                input.image = Some(CaptureImage {
                    width: w,
                    height: h,
                    rgba,
                });
            }
            1 => {
                input.text = Some(format!("https://example.com/burst/item-{i}"));
            }
            _ => {
                let repeat = if i == 10 { 200 } else { 4 };
                input.text = Some(format!("capture burst note {i} ").repeat(repeat));
            }
        }
        if execute_owned_capture(&*store, &*store, input, &policy, now + i as u64).is_ok() {
            stored += 1;
        }
    }
    stored
}

/// Exercise hover-zone / hot-zone Win32 paths while closed without touching the real mouse.
fn sim_hover_poll(mode: usize) -> usize {
    use windows_sys::Win32::{
        Foundation::RECT,
        Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS},
        UI::{
            Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON},
            Shell::SHQueryUserNotificationState,
            WindowsAndMessaging::{
                SetLayeredWindowAttributes, SetWindowPos, ShowWindow, HWND_TOPMOST, LWA_ALPHA,
                SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE, WS_EX_LAYERED, WS_EX_NOACTIVATE,
                WS_EX_TOOLWINDOW, WS_POPUP,
            },
        },
    };
    thread_local! {
        static STRIP_HWND: std::cell::Cell<HWND> = const { std::cell::Cell::new(ptr::null_mut()) };
    }
    match mode {
        0 => usize::from(
            cloudwind_platform::shelf_monitor(cloudwind_platform::MonitorChoice::Primary).is_ok(),
        ),
        1 => unsafe {
            let mut state = 0;
            let _ = SHQueryUserNotificationState(&mut state);
            let fg = GetForegroundWindow();
            let mut rc = RECT::default();
            if !fg.is_null() {
                let _ = DwmGetWindowAttribute(
                    fg,
                    DWMWA_EXTENDED_FRAME_BOUNDS as u32,
                    ptr::from_mut(&mut rc).cast(),
                    std::mem::size_of::<RECT>() as u32,
                );
            }
            let _ = GetAsyncKeyState(i32::from(VK_LBUTTON));
            1
        },
        2 => {
            let _ = cloudwind_platform::shelf_monitor(cloudwind_platform::MonitorChoice::Primary);
            let _ = sim_hover_poll(1);
            let hwnd = STRIP_HWND.with(|slot| {
                let mut h = slot.get();
                if h.is_null() {
                    h = unsafe {
                        let w = CreateWindowExW(
                            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
                            windows_sys::w!("STATIC"),
                            ptr::null(),
                            WS_POPUP,
                            0,
                            0,
                            1,
                            1,
                            ptr::null_mut(),
                            ptr::null_mut(),
                            GetModuleHandleW(ptr::null()),
                            ptr::null(),
                        );
                        if !w.is_null() {
                            let _ = SetLayeredWindowAttributes(w, 0, 1, LWA_ALPHA);
                        }
                        w
                    };
                    slot.set(h);
                }
                h
            });
            if hwnd.is_null() {
                return 0;
            }
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    HWND_TOPMOST,
                    0,
                    0,
                    320,
                    16,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            1
        }
        _ => 0,
    }
}

/// Exercise clipboard source-app Shell icon resolution (0) or an excluded clipboard event (1).
fn sim_clipboard_source(mode: usize) -> usize {
    match mode {
        0 => {
            let Ok(exe) = std::env::current_exe() else {
                return 0;
            };
            usize::from(cloudwind_platform::source_app_icon_for_path(&exe).is_some())
        }
        1 => {
            use cloudwind_shelf_core::{
                capture::{execute_owned_capture, CaptureInput},
                now_secs, CapturePolicy,
            };
            let (runtime, store) = match PROBE.with_borrow(|probe| {
                let probe = probe.as_ref()?;
                let store = probe.runtime.shelf_bridge.get()?.store().clone();
                Some((Arc::clone(&probe.runtime), store))
            }) {
                Some(pair) => pair,
                None => return 0,
            };
            let _work = runtime.begin_background_work();
            let input = CaptureInput {
                sequence: 999_999,
                excluded: true,
                ..CaptureInput::default()
            };
            let policy = CapturePolicy {
                enabled: true,
                paused: false,
                ..CapturePolicy::default()
            };
            usize::from(execute_owned_capture(&*store, &*store, input, &policy, now_secs()).is_ok())
        }
        _ => 0,
    }
}

/// Pair a scratch phone device on the running agent and write `<lan_port> <token>` to
/// `<probe_dir>/lan_test.txt`.
fn pair_test_device() -> usize {
    PROBE.with_borrow(|probe| {
        let Some(probe) = probe else { return 0 };
        let Some(pd) = probe.runtime.paired_devices() else {
            return 0;
        };
        let now = crate::paired_devices::now_secs();
        let Ok((_dev, token)) = pd.insert_device(Some("Perf Phone"), now) else {
            return 0;
        };
        let _ = std::fs::write(
            probe.dir.join("lan_test.txt"),
            format!("{} {token}\n", probe.runtime.lan_port),
        );
        1
    })
}

/// Query resident `(private_ws_bytes, total_ws_bytes)` for a committed virtual memory range
/// without touching any pages in that range.
fn query_range_ws(
    base: usize,
    size: usize,
    ws_buf: &mut Vec<PSAPI_WORKING_SET_EX_INFORMATION>,
) -> (usize, usize) {
    const PAGE: usize = 4096;
    const CHUNK: usize = 4096;
    const VALID_BIT: usize = 0x1;
    const SHARED_BIT: usize = 1 << 15;
    let process = unsafe { GetCurrentProcess() };
    let pages = (size + PAGE - 1) / PAGE;
    let mut private_ws = 0usize;
    let mut total_ws = 0usize;
    let mut offset = 0usize;
    while offset < pages {
        let n = (pages - offset).min(CHUNK);
        ws_buf.clear();
        for p in 0..n {
            ws_buf.push(PSAPI_WORKING_SET_EX_INFORMATION {
                VirtualAddress: (base + (offset + p) * PAGE) as *mut _,
                VirtualAttributes: unsafe { std::mem::zeroed() },
            });
        }
        let cb = (ws_buf.len() * std::mem::size_of::<PSAPI_WORKING_SET_EX_INFORMATION>()) as u32;
        if unsafe { K32QueryWorkingSetEx(process, ws_buf.as_mut_ptr().cast(), cb) } != 0 {
            for entry in ws_buf.iter() {
                let flags = unsafe { entry.VirtualAttributes.Flags };
                if flags & VALID_BIT != 0 {
                    total_ws += PAGE;
                    if flags & SHARED_BIT == 0 {
                        private_ws += PAGE;
                    }
                }
            }
        }
        offset += n;
    }
    (private_ws, total_ws)
}

/// Write a heap walk, a VirtualQuery + QueryWorkingSetEx breakdown of committed and resident
/// memory, and per-thread stacks to `<dir>/mem-<tag>.txt`. Slow; never use it in timing runs.
fn write_memdump(tag: usize) -> usize {
    struct Region {
        base: usize,
        size: usize,
        alloc: usize,
        kind: u32,
        protect: u32,
        pws: usize,
        ws: usize,
    }

    // 1. Snapshot VirtualQuery + QueryWorkingSetEx BEFORE HeapWalk so walking heaps does not
    //    fault trimmed heap pages back into the working set.
    let mut regions: Vec<Region> = Vec::with_capacity(2048);
    let mut ws_buf: Vec<PSAPI_WORKING_SET_EX_INFORMATION> = Vec::with_capacity(4096);
    let mut at = 0usize;
    loop {
        let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe {
            VirtualQuery(
                at as *const _,
                &mut mbi,
                std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        } == 0
        {
            break;
        }
        let base = mbi.BaseAddress as usize;
        let size = mbi.RegionSize;
        if mbi.State == MEM_COMMIT {
            let (pws, ws) = query_range_ws(base, size, &mut ws_buf);
            regions.push(Region {
                base,
                size,
                alloc: mbi.AllocationBase as usize,
                kind: mbi.Type,
                protect: mbi.Protect,
                pws,
                ws,
            });
        }
        let next = base.wrapping_add(size);
        if next <= at {
            break;
        }
        at = next;
    }
    drop(ws_buf);

    let mut out = String::with_capacity(24 * 1024);
    let mut heaps = [ptr::null_mut(); 64];
    let count = unsafe { GetProcessHeaps(heaps.len() as u32, heaps.as_mut_ptr()) as usize };
    let process_heap = unsafe { GetProcessHeap() };
    // Region bases of every heap, to attribute VirtualQuery regions.
    let mut heap_ranges: Vec<(usize, usize)> = Vec::with_capacity(1024);
    let mut stats = vec![HeapStats::default(); count.min(heaps.len())];
    for (index, &heap) in heaps.iter().take(stats.len()).enumerate() {
        let mut ranges = [(0usize, 0usize); 512];
        let mut range_count = 0;
        let mut s = HeapStats::default();
        unsafe {
            if HeapLock(heap) == 0 {
                continue;
            }
            let mut entry: PROCESS_HEAP_ENTRY = std::mem::zeroed();
            while HeapWalk(heap, &mut entry) != 0 {
                let flags = entry.wFlags as u32;
                if flags & PROCESS_HEAP_REGION as u32 != 0 {
                    let region = entry.Anonymous.Region;
                    s.committed += region.dwCommittedSize as usize;
                    s.uncommitted += region.dwUnCommittedSize as usize;
                    if range_count < ranges.len() {
                        let start = region.lpFirstBlock as usize;
                        let end = region.lpLastBlock as usize;
                        ranges[range_count] = (start, end);
                        range_count += 1;
                    }
                } else if flags & PROCESS_HEAP_UNCOMMITTED_RANGE as u32 != 0 {
                } else if flags & PROCESS_HEAP_ENTRY_BUSY as u32 != 0 {
                    let size = entry.cbData as usize;
                    s.busy_count += 1;
                    s.busy_bytes += size;
                    s.overhead += entry.cbOverhead as usize;
                    let b = bucket(size);
                    s.hist_count[b] += 1;
                    s.hist_bytes[b] += size;
                } else {
                    s.free_bytes += entry.cbData as usize;
                }
            }
            HeapUnlock(heap);
        }
        heap_ranges.extend_from_slice(&ranges[..range_count]);
        stats[index] = s;
    }
    let kib = |b: usize| b as f64 / 1024.0;
    let _ = writeln!(out, "# heaps ({count})");
    for (index, s) in stats.iter().enumerate() {
        let _ = writeln!(
            out,
            "heap {index}{} committed_kib={:.1} uncommitted_kib={:.1} busy={} busy_kib={:.1} overhead_kib={:.1} free_kib={:.1}",
            if heaps[index] == process_heap { " (process)" } else { "" },
            kib(s.committed),
            kib(s.uncommitted),
            s.busy_count,
            kib(s.busy_bytes),
            kib(s.overhead),
            kib(s.free_bytes),
        );
        let labels = [
            "<=64", "<=256", "<=1K", "<=4K", "<=16K", "<=64K", "<=256K", "<=1M", ">1M",
        ];
        let mut line = String::from("  sizes");
        for (b, label) in labels.iter().enumerate() {
            if s.hist_count[b] > 0 {
                let _ = write!(
                    line,
                    " {label}:{}/{:.1}K",
                    s.hist_count[b],
                    kib(s.hist_bytes[b])
                );
            }
        }
        let _ = writeln!(out, "{line}");
    }

    // Per-thread stacks (reserve, commit, and resident Private WS), by name.
    let mut stacks: Vec<(usize, usize)> = Vec::new();
    let _ = writeln!(out, "# threads");
    unsafe {
        let ntdll = GetModuleHandleW(windows_sys::w!("ntdll.dll"));
        let query: Option<NtQueryInformationThread> =
            GetProcAddress(ntdll, c"NtQueryInformationThread".as_ptr().cast())
                .map(|f| std::mem::transmute::<_, NtQueryInformationThread>(f));
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        let pid = GetCurrentProcessId();
        let mut entry: THREADENTRY32 = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
        let mut ok = Thread32First(snapshot, &mut entry) != 0;
        while ok {
            if entry.th32OwnerProcessID == pid {
                let thread = OpenThread(THREAD_QUERY_INFORMATION, 0, entry.th32ThreadID);
                let mut name = String::new();
                let mut reserve = 0usize;
                let mut commit = 0usize;
                let mut stack_pws = 0usize;
                let mut module = String::new();
                if !thread.is_null() {
                    let mut description = ptr::null_mut();
                    if GetThreadDescription(thread, &mut description) >= 0 && !description.is_null()
                    {
                        let mut len = 0;
                        while *description.add(len) != 0 {
                            len += 1;
                        }
                        name =
                            String::from_utf16_lossy(std::slice::from_raw_parts(description, len));
                        windows_sys::Win32::Foundation::LocalFree(description.cast());
                    }
                    let mut info = ThreadBasicInformation::default();
                    if let Some(query) = query {
                        if query(
                            thread as isize,
                            0,
                            (&raw mut info).cast(),
                            std::mem::size_of::<ThreadBasicInformation>() as u32,
                            ptr::null_mut(),
                        ) >= 0
                            && info.teb != 0
                        {
                            // x64 TEB: NT_TIB.StackBase at 0x8, DeallocationStack at 0x1478.
                            let base = *((info.teb + 0x8) as *const usize);
                            let dealloc = *((info.teb + 0x1478) as *const usize);
                            reserve = base.saturating_sub(dealloc);
                            for r in &regions {
                                if r.base >= dealloc && r.base < base {
                                    commit += r.size;
                                    stack_pws += r.pws;
                                }
                            }
                            stacks.push((dealloc, base));
                        }
                    }
                    if let Some(query) = query {
                        let mut start = 0usize;
                        // ThreadQuerySetWin32StartAddress: the module that started the thread.
                        if query(
                            thread as isize,
                            9,
                            (&raw mut start).cast(),
                            8,
                            ptr::null_mut(),
                        ) >= 0
                        {
                            module = module_of(start);
                        }
                    }
                    CloseHandle(thread);
                }
                let _ = writeln!(
                    out,
                    "thread {} name={:?} start={module} stack_reserve_kib={:.0} stack_commit_kib={:.0} stack_pws_kib={:.0}",
                    entry.th32ThreadID,
                    name,
                    kib(reserve),
                    kib(commit),
                    kib(stack_pws)
                );
            }
            ok = Thread32Next(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
    }

    // Committed and resident memory by kind (from the pre-HeapWalk snapshot).
    let mut image_private = 0usize;
    let mut image_wc = 0usize;
    let mut image_total = 0usize;
    let mut image_pws = 0usize;
    let mut image_ws = 0usize;
    let mut mapped = 0usize;
    let mut mapped_pws = 0usize;
    let mut mapped_ws = 0usize;
    let mut private_heap = 0usize;
    let mut private_heap_pws = 0usize;
    let mut private_stack = 0usize;
    let mut private_stack_pws = 0usize;
    let mut private_other = 0usize;
    let mut private_other_pws = 0usize;
    let mut others: Vec<(usize, usize, u32, usize, usize)> = Vec::new();
    // (image base, committed bytes, read-write bytes, private_ws, total_ws)
    let mut modules: Vec<(usize, usize, usize, usize, usize)> = Vec::new();
    for r in &regions {
        match r.kind {
            MEM_IMAGE => {
                image_total += r.size;
                image_pws += r.pws;
                image_ws += r.ws;
                let module = match modules.iter_mut().find(|m| m.0 == r.alloc) {
                    Some(m) => m,
                    None => {
                        modules.push((r.alloc, 0, 0, 0, 0));
                        modules.last_mut().unwrap()
                    }
                };
                module.1 += r.size;
                module.3 += r.pws;
                module.4 += r.ws;
                // Written copy-on-write pages are private (charged commit); WRITECOPY sections
                // (0x08 / 0x80) are also charged to PrivateUsage commit even before first write.
                if r.protect & 0x04 != 0 || r.protect & 0x40 != 0 {
                    image_private += r.size;
                    module.2 += r.size;
                } else if r.protect & 0x08 != 0 || r.protect & 0x80 != 0 {
                    image_wc += r.size;
                    module.2 += r.size;
                }
            }
            MEM_MAPPED => {
                mapped += r.size;
                mapped_pws += r.pws;
                mapped_ws += r.ws;
            }
            MEM_PRIVATE => {
                if stacks.iter().any(|&(lo, hi)| r.base >= lo && r.base < hi)
                    || r.protect & PAGE_GUARD != 0
                {
                    private_stack += r.size;
                    private_stack_pws += r.pws;
                } else if heap_ranges
                    .iter()
                    .any(|&(lo, hi)| (r.base <= hi && r.base + r.size > lo) || r.alloc == lo)
                {
                    private_heap += r.size;
                    private_heap_pws += r.pws;
                } else {
                    private_other += r.size;
                    private_other_pws += r.pws;
                    others.push((r.base, r.size, r.protect, r.alloc, r.pws));
                }
            }
            _ => {}
        }
    }
    let _ = writeln!(out, "# committed");
    let _ = writeln!(
        out,
        "private_heap_kib={:.0} private_stack_kib={:.0} private_other_kib={:.0} image_rw_kib={:.0} image_wc_kib={:.0} image_total_kib={:.0} mapped_kib={:.0}",
        kib(private_heap),
        kib(private_stack),
        kib(private_other),
        kib(image_private),
        kib(image_wc),
        kib(image_total),
        kib(mapped)
    );
    let _ = writeln!(
        out,
        "pws_heap_kib={:.0} pws_stack_kib={:.0} pws_other_kib={:.0} pws_image_kib={:.0} pws_mapped_kib={:.0} pws_total_kib={:.0} ws_image_kib={:.0} ws_mapped_kib={:.0}",
        kib(private_heap_pws),
        kib(private_stack_pws),
        kib(private_other_pws),
        kib(image_pws),
        kib(mapped_pws),
        kib(private_heap_pws + private_stack_pws + private_other_pws + image_pws + mapped_pws),
        kib(image_ws),
        kib(mapped_ws),
    );
    // Group "other private" by allocation base (non-heap allocators, renderer buffers, ...).
    others.sort_by_key(|&(_, _, _, alloc, _)| alloc);
    let mut grouped: Vec<(usize, usize, u32, usize)> = Vec::new();
    for (_, size, protect, alloc, pws) in others {
        match grouped.last_mut() {
            Some(last) if last.0 == alloc => {
                last.1 += size;
                last.3 += pws;
            }
            _ => grouped.push((alloc, size, protect, pws)),
        }
    }
    grouped.sort_by(|a, b| b.1.cmp(&a.1));
    for (alloc, size, protect, pws) in grouped.iter().take(24) {
        let _ = writeln!(
            out,
            "other {alloc:#x} kib={:.0} pws_kib={:.0} protect={protect:#x}",
            kib(*size),
            kib(*pws)
        );
    }
    let _ = writeln!(out, "# modules ({})", modules.len());
    modules.sort_by(|a, b| {
        b.2.cmp(&a.2)
            .then_with(|| b.3.cmp(&a.3))
            .then_with(|| b.1.cmp(&a.1))
    });
    for (base, size, rw, pws, ws) in &modules {
        let _ = writeln!(
            out,
            "module {} committed_kib={:.0} rw_kib={:.0} pws_kib={:.0} ws_kib={:.0}",
            module_of(*base),
            kib(*size),
            kib(*rw),
            kib(*pws),
            kib(*ws)
        );
    }
    #[cfg(feature = "exp-alloc-trace")]
    if let Err(panic) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        crate::alloc_trace::report(&mut out)
    })) {
        let _ = writeln!(
            out,
            "alloc_trace panicked: {:?}",
            panic
                .downcast_ref::<String>()
                .map(String::as_str)
                .or(panic.downcast_ref::<&str>().copied())
        );
    }
    let lines = out.lines().count();
    PROBE.with_borrow(|probe| {
        if let Some(probe) = probe {
            let _ = std::fs::write(probe.dir.join(format!("mem-{tag}.txt")), &out);
        }
    });
    lines
}

/// The file name of the module containing `address` (empty if none).
fn module_of(address: usize) -> String {
    use windows_sys::Win32::System::LibraryLoader::{
        GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
        GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    };
    let mut module = ptr::null_mut();
    let mut name = [0u16; 260];
    unsafe {
        if GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            address as *const u16,
            &mut module,
        ) == 0
        {
            return String::new();
        }
        let len = GetModuleFileNameW(module, name.as_mut_ptr(), name.len() as u32) as usize;
        let path = String::from_utf16_lossy(&name[..len]);
        path.rsplit(['\\', '/'])
            .next()
            .unwrap_or_default()
            .to_owned()
    }
}

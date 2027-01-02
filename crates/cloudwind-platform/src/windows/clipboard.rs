//! Event-driven clipboard acquisition and bounded FIFO capture.

use crate::grain::parse_grain_marker;

use std::{
    cell::Cell,
    collections::VecDeque,
    ffi::OsString,
    io::{Cursor, Write},
    os::windows::ffi::OsStringExt,
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc, Arc, Condvar, Mutex, OnceLock,
    },
    thread,
    time::{Duration, Instant},
};

use windows::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::{
            GetLastError, ERROR_CLASS_ALREADY_EXISTS, HGLOBAL, HWND, LPARAM, LRESULT,
            WPARAM,
        },
        Graphics::Gdi::{BI_BITFIELDS, BI_RGB},
        System::{
            DataExchange::{
                AddClipboardFormatListener, CloseClipboard, GetClipboardData, GetClipboardOwner,
                GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard,
                RegisterClipboardFormatW, RemoveClipboardFormatListener,
            },
            LibraryLoader::GetModuleHandleW,
            Memory::{GlobalLock, GlobalSize, GlobalUnlock},
            Ole::{CF_DIB, CF_DIBV5, CF_HDROP, CF_UNICODETEXT},
            Threading::GetCurrentProcessId,
        },
        UI::{
            Shell::{DragQueryFileW, HDROP},
            WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
                GetForegroundWindow, GetMessageW, GetWindowLongPtrW,
                PostMessageW, PostQuitMessage, RegisterClassExW, SetWindowLongPtrW,
                TranslateMessage, GWLP_USERDATA, HWND_MESSAGE, MSG, WINDOW_EX_STYLE, WINDOW_STYLE,
                WM_APP, WM_CLIPBOARDUPDATE, WM_CLOSE, WM_DESTROY, WNDCLASSEXW,
            },
        },
    },
};

use super::app_source::{
    foreground_hosts_pid, same_app_identity, window_pid, AppMatch, SourceProcess,
};
use super::ole::{ffi, os_error};
use crate::{ClipboardSnapshot, Image, PlatformError, Result, SourceApp};

const CLASS_NAME: PCWSTR = w!("CloudwindClipboardListener");
const GRAIN_DICTATION_FORMAT: PCWSTR = w!("Grain.Dictation.v1");
const MAX_GRAIN_ALLOCATION_BYTES: usize = 2048;
const WM_STOP: u32 = WM_APP + 1;

/// Retry policy when `OpenClipboard` fails because another process holds the clipboard.
const OPEN_CLIPBOARD_ATTEMPTS: u64 = 10;

/// Platform-layer memory caps (protect against OOM / decompression bombs before `capture.rs`
/// applies its user-configurable policy limits).
const MAX_TEXT_RAW_BYTES: usize = 16 * 1024 * 1024;
const MAX_HTML_RAW_BYTES: usize = 16 * 1024 * 1024;
pub(super) const MAX_IMAGE_RAW_BYTES: usize = 64 * 1024 * 1024;
const MAX_IMAGE_DIM: u32 = 16_384;
const MAX_IMAGE_PIXELS: usize = 25_000_000;
const MAX_CLIPBOARD_FILES: usize = 4096;

static CLASS_REGISTERED: OnceLock<std::result::Result<(), i64>> = OnceLock::new();

pub(super) const SELF_WRITE_MARKER: PCWSTR = w!("Cloudwind Clipboard Write");

const MAX_QUEUE_JOBS: usize = 8;
const MAX_QUEUE_BYTES: usize = 80 * 1024 * 1024;

#[derive(Default)]
struct SnapshotQueue {
    state: Mutex<QueueState>,
    ready: Condvar,
    dropped: AtomicU64,
}

#[derive(Default)]
struct QueueState {
    jobs: VecDeque<RawSnapshot>,
    bytes: usize,
    stopped: bool,
}

impl SnapshotQueue {
    fn drop_capture(&self, reason: &str) {
        let count = self.dropped.fetch_add(1, Ordering::Relaxed) + 1;
        if count.is_power_of_two() {
            let _ = writeln!(
                std::io::stderr(),
                "[clipboard] dropped {count} updates ({reason})"
            );
        }
    }

    fn push(&self, job: RawSnapshot) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.stopped {
            return;
        }
        let bytes = job.bytes();
        if state.jobs.len() >= MAX_QUEUE_JOBS || bytes > MAX_QUEUE_BYTES - state.bytes {
            drop(state);
            self.drop_capture("capture queue full");
            return;
        }
        state.bytes += bytes;
        state.jobs.push_back(job);
        self.ready.notify_one();
    }

    /// The next write, waiting for one until `until` (or for as long as it takes).
    fn next(&self, until: Option<Instant>) -> Next {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let idle = |s: &mut QueueState| !s.stopped && s.jobs.is_empty();
        let mut state = match until {
            None => self.ready.wait_while(state, idle).unwrap_or_else(|e| e.into_inner()),
            Some(until) => {
                let left = until.saturating_duration_since(Instant::now());
                self.ready
                    .wait_timeout_while(state, left, idle)
                    .unwrap_or_else(|e| e.into_inner())
                    .0
            }
        };
        if let Some(job) = state.jobs.pop_front() {
            state.bytes -= job.bytes();
            return Next::Job(job);
        }
        if state.stopped {
            Next::Stopped
        } else {
            Next::TimedOut
        }
    }

    fn stop(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.stopped = true;
        state.jobs.clear();
        state.bytes = 0;
        self.ready.notify_one();
    }

    fn stopped(&self) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).stopped
    }
}

pub(crate) struct ClipGuardInner {
    hwnd: isize,
    queue: Arc<SnapshotQueue>,
}

impl Drop for ClipGuardInner {
    fn drop(&mut self) {
        self.queue.stop();
        // GetClipboardData can synchronously wait for a foreign owner. A callback can also
        // be blocked by file I/O. Never join either thread from runtime teardown.
        let _ = unsafe { PostMessageW(Some(HWND(self.hwnd as _)), WM_STOP, WPARAM(0), LPARAM(0)) };
    }
}

pub(crate) fn watch_clipboard(cb: Box<dyn Fn(ClipboardSnapshot) + Send>) -> Result<ClipGuardInner> {
    let (tx, rx) = mpsc::sync_channel::<Result<isize>>(1);
    let queue = Arc::new(SnapshotQueue::default());
    let listener_queue = queue.clone();
    thread::Builder::new()
        .name("cloudwind-clipboard".into())
        .spawn(move || watcher_thread(listener_queue, tx))?;
    let hwnd = rx.recv().map_err(|_| PlatformError::Os {
        op: "watch_clipboard (watcher startup)",
        code: 0,
    })??;
    let guard = ClipGuardInner {
        hwnd,
        queue: queue.clone(),
    };
    thread::Builder::new()
        .name("cloudwind-capture".into())
        .spawn(move || {
            pass_through::run(&queue, pass_through::PUT_BACK, |raw| {
                let snapshot = raw.decode();
                if !queue.stopped() {
                    ffi(|| (), || cb(snapshot));
                }
            });
        })?;
    Ok(guard)
}

struct ClipboardFormats {
    exclude_monitor: u32,
    can_include_history: u32,
    can_upload_cloud: u32,
    viewer_ignore: u32,
    own: u32,
    html: u32,
    rtf: u32,
    png: u32,
    grain_dictation: u32,
}

impl ClipboardFormats {
    fn register() -> Self {
        unsafe {
            Self {
                exclude_monitor: RegisterClipboardFormatW(w!(
                    "ExcludeClipboardContentFromMonitorProcessing"
                )),
                can_include_history: RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory")),
                can_upload_cloud: RegisterClipboardFormatW(w!("CanUploadToCloudClipboard")),
                viewer_ignore: RegisterClipboardFormatW(w!("Clipboard Viewer Ignore")),
                own: RegisterClipboardFormatW(SELF_WRITE_MARKER),
                html: RegisterClipboardFormatW(w!("HTML Format")),
                rtf: RegisterClipboardFormatW(w!("Rich Text Format")),
                png: RegisterClipboardFormatW(w!("PNG")),
                grain_dictation: RegisterClipboardFormatW(GRAIN_DICTATION_FORMAT),
            }
        }
    }
}

struct WatcherState {
    queue: Arc<SnapshotQueue>,
    formats: ClipboardFormats,
    current_pid: u32,
    last_sequence: Cell<Option<u32>>,
    listener_added: Cell<bool>,
}

fn ensure_window_class() -> Result<()> {
    let res = CLASS_REGISTERED.get_or_init(|| unsafe {
        let hinstance = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        if RegisterClassExW(&wc) == 0 {
            let err = GetLastError();
            if err != ERROR_CLASS_ALREADY_EXISTS {
                return Err(i64::from(err.0));
            }
        }
        Ok(())
    });
    res.map_err(|code| PlatformError::Os {
        op: "RegisterClassExW (clipboard)",
        code,
    })
}

fn watcher_thread(queue: Arc<SnapshotQueue>, startup: mpsc::SyncSender<Result<isize>>) {
    if let Err(err) = ensure_window_class() {
        let _ = startup.send(Err(err));
        return;
    }

    let hinstance = unsafe { GetModuleHandleW(None) }.unwrap_or_default();
    let hwnd = match unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS_NAME,
            w!(""),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(hinstance.into()),
            None,
        )
    } {
        Ok(h) => h,
        Err(err) => {
            let _ = startup.send(Err(os_error("CreateWindowExW (clipboard)")(err)));
            return;
        }
    };

    let state = Box::new(WatcherState {
        queue,
        formats: ClipboardFormats::register(),
        current_pid: unsafe { GetCurrentProcessId() },
        last_sequence: Cell::new(None),
        listener_added: Cell::new(false),
    });

    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&raw const *state) as isize);
    }

    let register = || {
        for delay in [10, 20, 40, 80, 160] {
            if unsafe { AddClipboardFormatListener(hwnd) }.is_ok() {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(delay));
        }
        unsafe { AddClipboardFormatListener(hwnd) }
    };
    if let Err(err) = register() {
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(hwnd);
        }
        let _ = startup.send(Err(os_error("AddClipboardFormatListener")(err)));
        return;
    }
    state.listener_added.set(true);

    if startup.send(Ok(hwnd.0 as isize)).is_err() {
        let _ = unsafe { DestroyWindow(hwnd) };
        return;
    }

    let mut msg = MSG::default();
    loop {
        let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) }.0;
        if ret <= 0 {
            break;
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    // Defensive cleanup if the loop exited without WM_STOP/WM_DESTROY.
    if state.listener_added.replace(false) {
        unsafe {
            let _ = RemoveClipboardFormatListener(hwnd);
        }
    }
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
    }
    state.queue.stop();
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CLIPBOARDUPDATE => {
            crate::input_trace::mark("clipboard-update", hwnd.0 as usize);
            ffi(
                || (),
                || {
                    let ptr =
                        unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const WatcherState;
                    if !ptr.is_null() {
                        let state = unsafe { &*ptr };
                        handle_clipboard_update(hwnd, state);
                    }
                },
            );
            LRESULT(0)
        }
        WM_STOP | WM_CLOSE => {
            ffi(
                || (),
                || {
                    let ptr =
                        unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const WatcherState;
                    if !ptr.is_null() {
                        let state = unsafe { &*ptr };
                        if state.listener_added.replace(false) {
                            let _ = unsafe { RemoveClipboardFormatListener(hwnd) };
                        }
                    }
                    let _ = unsafe { DestroyWindow(hwnd) };
                },
            );
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[derive(Default)]
struct RawSnapshot {
    sequence: u32,
    source: Option<(SourceProcess, bool)>,
    excluded: bool,
    /// Written by this app itself: never captured.
    own: bool,
    files: Vec<PathBuf>,
    text: Vec<u8>,
    image: Option<(bool, Vec<u8>)>,
    html: Vec<u8>,
    rtf: Vec<u8>,
    grain_marker: Vec<u8>,
}

impl RawSnapshot {
    fn bytes(&self) -> usize {
        self.text.capacity()
            + self.html.capacity()
            + self.rtf.capacity()
            + self.grain_marker.capacity()
            + self.image.as_ref().map_or(0, |(_, v)| v.capacity())
            + self.files.capacity() * size_of::<PathBuf>()
            + self.files.iter().map(|p| p.capacity()).sum::<usize>()
    }

    fn decode(self) -> ClipboardSnapshot {
        let text = (!self.text.is_empty())
            .then(|| parse_unicode_text(&self.text))
            .flatten();
        let image = self.image.and_then(|(png, bytes)| {
            if png {
                decode_png(&bytes)
            } else {
                decode_dib(&bytes)
            }
        });
        let rtf = if self.rtf.is_empty() {
            None
        } else {
            let slice = crate::rich_text::trim_trailing_nuls(&self.rtf);
            (!slice.is_empty() && slice.len() <= crate::MAX_RICH_FORMAT_BYTES)
                .then(|| slice.to_vec())
        };
        ClipboardSnapshot {
            remote_clipboard: false,
            sequence: self.sequence,
            grain_dictation_id: text.as_ref().and_then(|_| parse_grain_marker(&self.grain_marker)),
            text,
            files: self.files,
            html: (!self.html.is_empty())
                .then(|| parse_utf8_nul(&self.html))
                .flatten(),
            rtf,
            image,
            source: self
                .source
                .and_then(|(process, hosted)| process.resolve_with_package_requirement(hosted))
                .or_else(|| {
                    (!self.excluded).then(|| SourceApp {
                        name: "Clipboard".into(),
                        key: None,
                        icon_png: None,
                    })
                }),
            excluded: self.excluded,
        }
    }
}

fn handle_clipboard_update(hwnd: HWND, state: &WatcherState) {
    if state.queue.stopped() {
        return;
    }
    let notified_sequence = unsafe { GetClipboardSequenceNumber() };
    let notified_owner_pid = window_pid(unsafe { GetClipboardOwner() }.unwrap_or_default());
    let foreground_before = unsafe { GetForegroundWindow() };
    let foreground_before_pid = window_pid(foreground_before);
    let Some(open_guard) = open_clipboard_with_retry(hwnd) else {
        state.queue.drop_capture("clipboard busy");
        return;
    };

    // A writer (or an OLE OleFlushClipboard / delayed-render call by the same writer) can
    // advance the clipboard sequence number while we retry OpenClipboard.
    let sequence = unsafe { GetClipboardSequenceNumber() };
    let superseded = notified_sequence != 0 && sequence != notified_sequence;
    let owner_pid = window_pid(unsafe { GetClipboardOwner() }.unwrap_or_default());
    let foreground_after = unsafe { GetForegroundWindow() };
    let foreground_after_pid = window_pid(foreground_after);
    if sequence != 0 && state.last_sequence.get() == Some(sequence) {
        return;
    }
    if is_own_update(available(state.formats.own), owner_pid, state.current_pid) {
        // Not captured; only what the clipboard holds now (see `pass_through`).
        state.queue.push(RawSnapshot {
            own: true,
            text: read_raw(CF_UNICODETEXT.0.into(), MAX_TEXT_RAW_BYTES),
            ..Default::default()
        });
        return;
    }

    let excluded = is_excluded_by_privacy(read_privacy_signals(&state.formats));
    let sample = AttributionSample {
        notified_sequence,
        sequence,
        notified_owner_pid,
        owner_pid,
        foreground_before_pid,
        foreground_after_pid,
        excluded,
    };
    let same_owner_across_open =
        notified_owner_pid.is_some() && notified_owner_pid == owner_pid;
    let source = resolve_clipboard_source(
        sample,
        foreground_before,
        foreground_after,
    );
    let mut job = RawSnapshot {
        sequence,
        source,
        excluded,
        ..Default::default()
    };
    let missed_files = if excluded {
        0
    } else {
        read_payload(&state.formats, &mut job)
    };
    let rendered_seq = unsafe { GetClipboardSequenceNumber() };
    job.sequence = rendered_seq;
    state
        .last_sequence
        .set((rendered_seq != 0).then_some(rendered_seq));
    drop(open_guard);
    if superseded && !same_owner_across_open {
        state
            .queue
            .drop_capture("clipboard was replaced during open");
    }

    if missed_files != 0 {
        state.queue.drop_capture("clipboard file list incomplete");
    }
    state.queue.push(job);
}

/// Read the content formats of the open clipboard into `job` in capture priority order (files,
/// then non-blank text with its Grain marker, then image and HTML). Returns how many listed files
/// could not be read.
fn read_payload(formats: &ClipboardFormats, job: &mut RawSnapshot) -> usize {
    let missed_files;
    (job.files, missed_files) = read_hdrop();
    if missed_files == 0 {
        job.text = read_raw(CF_UNICODETEXT.0.into(), MAX_TEXT_RAW_BYTES);
        let units = job
            .text
            .chunks_exact(2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
            .take_while(|&u| u != 0);
        let has_text = char::decode_utf16(units)
            .any(|c| !c.unwrap_or(char::REPLACEMENT_CHARACTER).is_whitespace());
        if has_text {
            job.grain_marker = read_raw(formats.grain_dictation, MAX_GRAIN_ALLOCATION_BYTES);
            job.html = read_raw(formats.html, crate::MAX_RICH_FORMAT_BYTES);
            job.rtf = read_raw(formats.rtf, crate::MAX_RICH_FORMAT_BYTES);
        } else if job.files.is_empty() {
            let budget = MAX_IMAGE_RAW_BYTES
                .min(MAX_QUEUE_BYTES - job.text.capacity() - MAX_HTML_RAW_BYTES);
            for (png, format) in [
                (true, formats.png),
                (false, CF_DIBV5.0.into()),
                (false, CF_DIB.0.into()),
            ] {
                let bytes = read_raw(format, budget);
                if (!png && !bytes.is_empty()) || bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
                    job.image = Some((png, bytes));
                    break;
                }
            }
            job.html = read_raw(formats.html, MAX_HTML_RAW_BYTES);
        }
    }
    missed_files
}

mod now;
mod pass_through;
use pass_through::Next;
pub(crate) use now::read_now;

fn available(format: u32) -> bool {
    format != 0 && unsafe { IsClipboardFormatAvailable(format) }.is_ok()
}

fn is_own_update(marker: bool, owner_pid: Option<u32>, current_pid: u32) -> bool {
    marker || is_self_owned(owner_pid, current_pid)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AttributionSample {
    notified_sequence: u32,
    sequence: u32,
    notified_owner_pid: Option<u32>,
    owner_pid: Option<u32>,
    foreground_before_pid: Option<u32>,
    foreground_after_pid: Option<u32>,
    excluded: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CorroborationTarget {
    Neutral,
    Before(u32),
    After(u32),
}

/// Pure decision function: choose which foreground sample can corroborate the clipboard owner.
///
/// - When the sequence number is unchanged (`!superseded`), corroborate against the foreground
///   window sampled at `WM_CLIPBOARDUPDATE` time.
/// - When the sequence number advanced during `OpenClipboard` retry **while the owner stayed the
///   same process** — as happens on Windows 11 22H2+ when Gecko (Firefox / Zen) calls
///   `OleSetClipboard` followed immediately by `OleFlushClipboard`, or when another listener
///   triggers OLE delayed rendering (`WM_RENDERFORMAT`) — the writer was not replaced, so
///   corroborate against `foreground_before` (falling back to `foreground_after` only if
///   `foreground_before` was absent).
/// - When a *different* writer replaced the clipboard during retry (`superseded` and owner
///   changed), corroborate only against `foreground_after` so a background replacement cannot
///   borrow the previously focused app's identity.
fn choose_corroboration(sample: AttributionSample) -> CorroborationTarget {
    if sample.excluded || sample.owner_pid.is_none() || sample.sequence == 0 {
        return CorroborationTarget::Neutral;
    }
    let superseded = sample.notified_sequence != 0 && sample.sequence != sample.notified_sequence;
    let same_owner_across_open =
        sample.notified_owner_pid.is_some() && sample.notified_owner_pid == sample.owner_pid;

    if !superseded || same_owner_across_open {
        if let Some(pid) = sample.foreground_before_pid {
            CorroborationTarget::Before(pid)
        } else if let Some(pid) = sample.foreground_after_pid {
            CorroborationTarget::After(pid)
        } else {
            CorroborationTarget::Neutral
        }
    } else if let Some(pid) = sample.foreground_after_pid {
        CorroborationTarget::After(pid)
    } else {
        CorroborationTarget::Neutral
    }
}

fn resolve_clipboard_source(
    sample: AttributionSample,
    foreground_before: HWND,
    foreground_after: HWND,
) -> Option<(SourceProcess, bool)> {
    let owner_pid = sample.owner_pid?;
    let (fg_hwnd, fg_pid) = match choose_corroboration(sample) {
        CorroborationTarget::Neutral => return None,
        CorroborationTarget::Before(pid) => (foreground_before, pid),
        CorroborationTarget::After(pid) => (foreground_after, pid),
    };

    if owner_pid == fg_pid {
        return SourceProcess::open(owner_pid).map(|process| (process, false));
    }

    if fg_hwnd == unsafe { GetForegroundWindow() } && foreground_hosts_pid(fg_hwnd, owner_pid) {
        return SourceProcess::open(owner_pid).map(|process| (process, true));
    }

    let owner_proc = SourceProcess::open(owner_pid)?;
    let fg_proc = SourceProcess::open(fg_pid)?;
    let owner_id = owner_proc.identity(owner_pid)?;
    let fg_id = fg_proc.identity(fg_pid)?;
    match same_app_identity(&owner_id, &fg_id) {
        AppMatch::Owner => Some((owner_proc, false)),
        AppMatch::Foreground => Some((fg_proc, false)),
        AppMatch::None => None,
    }
}

#[test]
fn attribution_handles_ole_flush_and_rejects_background_writers() {
    // Normal foreground copy.
    assert_eq!(
        choose_corroboration(AttributionSample {
            notified_sequence: 100,
            sequence: 100,
            notified_owner_pid: Some(10),
            owner_pid: Some(10),
            foreground_before_pid: Some(10),
            foreground_after_pid: Some(10),
            excluded: false,
        }),
        CorroborationTarget::Before(10)
    );

    // Gecko (Zen/Firefox) OleSetClipboard + immediate OleFlushClipboard on Win11 22H2+:
    // sequence advances while OpenClipboard retries, but owner PID is unchanged.
    assert_eq!(
        choose_corroboration(AttributionSample {
            notified_sequence: 642,
            sequence: 644,
            notified_owner_pid: Some(18892),
            owner_pid: Some(18892),
            foreground_before_pid: Some(18892),
            foreground_after_pid: Some(18892),
            excluded: false,
        }),
        CorroborationTarget::Before(18892)
    );

    // Same-owner flush followed by an immediate Alt+Tab away from Zen still attributes to Zen.
    assert_eq!(
        choose_corroboration(AttributionSample {
            notified_sequence: 642,
            sequence: 644,
            notified_owner_pid: Some(18892),
            owner_pid: Some(18892),
            foreground_before_pid: Some(18892),
            foreground_after_pid: Some(9999),
            excluded: false,
        }),
        CorroborationTarget::Before(18892)
    );

    // Background writer replaced clipboard during retry: corroborates only against
    // foreground_after (10), which does not match owner (30), so it stays Neutral ("Clipboard").
    assert_eq!(
        choose_corroboration(AttributionSample {
            notified_sequence: 100,
            sequence: 102,
            notified_owner_pid: Some(10),
            owner_pid: Some(30),
            foreground_before_pid: Some(10),
            foreground_after_pid: Some(10),
            excluded: false,
        }),
        CorroborationTarget::After(10)
    );

    // User switched to app 20 and copied in app 20 during retry: corroborates against After(20).
    assert_eq!(
        choose_corroboration(AttributionSample {
            notified_sequence: 100,
            sequence: 102,
            notified_owner_pid: Some(10),
            owner_pid: Some(20),
            foreground_before_pid: Some(10),
            foreground_after_pid: Some(20),
            excluded: false,
        }),
        CorroborationTarget::After(20)
    );

    // Ownerless writer (OpenClipboard(NULL)) and privacy-excluded snapshots stay Neutral.
    assert_eq!(
        choose_corroboration(AttributionSample {
            notified_sequence: 100,
            sequence: 100,
            notified_owner_pid: None,
            owner_pid: None,
            foreground_before_pid: Some(10),
            foreground_after_pid: Some(10),
            excluded: false,
        }),
        CorroborationTarget::Neutral
    );
    assert_eq!(
        choose_corroboration(AttributionSample {
            notified_sequence: 100,
            sequence: 100,
            notified_owner_pid: Some(10),
            owner_pid: Some(10),
            foreground_before_pid: Some(10),
            foreground_after_pid: Some(10),
            excluded: true,
        }),
        CorroborationTarget::Neutral
    );
}

struct ClipboardOpenGuard;

impl Drop for ClipboardOpenGuard {
    fn drop(&mut self) {
        let _ = unsafe { CloseClipboard() };
    }
}

fn open_clipboard_with_retry(hwnd: HWND) -> Option<ClipboardOpenGuard> {
    for attempt in 0..OPEN_CLIPBOARD_ATTEMPTS {
        if unsafe { OpenClipboard(Some(hwnd)) }.is_ok() {
            return Some(ClipboardOpenGuard);
        }
        thread::sleep(Duration::from_millis(10 + attempt * 5));
    }
    None
}

/// Pure helper: returns `true` when the clipboard owner PID matches our own process.
pub(crate) fn is_self_owned(owner_pid: Option<u32>, current_pid: u32) -> bool {
    owner_pid.is_some_and(|pid| pid != 0 && pid == current_pid)
}

/// Privacy format signals observed on the open clipboard.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct PrivacySignals {
    /// `ExcludeClipboardContentFromMonitorProcessing` is present.
    pub exclude_from_monitor: bool,
    /// `Clipboard Viewer Ignore` is present.
    pub viewer_ignore: bool,
    /// `CanIncludeInClipboardHistory` DWORD value when present.
    pub can_include_in_history: Option<u32>,
    /// `CanUploadToCloudClipboard` DWORD value when present.
    pub can_upload_to_cloud: Option<u32>,
}

/// Pure privacy-exclusion rule:
/// - `ExcludeClipboardContentFromMonitorProcessing` present => excluded.
/// - `Clipboard Viewer Ignore` present => excluded.
/// - `CanIncludeInClipboardHistory` present => excluded iff value == 0 (if non-zero, local history
///   is explicitly allowed, overriding `CanUploadToCloudClipboard = 0` since Cloudwind is strictly
///   local and never uploads clipboard contents).
/// - `CanUploadToCloudClipboard` == 0 (with `CanIncludeInClipboardHistory` absent) => treated
///   conservatively as a sensitivity hint => excluded.
pub(crate) fn is_excluded_by_privacy(signals: PrivacySignals) -> bool {
    if signals.exclude_from_monitor || signals.viewer_ignore {
        return true;
    }
    if let Some(val) = signals.can_include_in_history {
        return val == 0;
    }
    matches!(signals.can_upload_to_cloud, Some(0))
}

fn read_privacy_signals(formats: &ClipboardFormats) -> PrivacySignals {
    let exclude_from_monitor = available(formats.exclude_monitor);
    let viewer_ignore = available(formats.viewer_ignore);
    if exclude_from_monitor || viewer_ignore {
        return PrivacySignals {
            exclude_from_monitor,
            viewer_ignore,
            ..Default::default()
        };
    }
    let can_include_in_history = if available(formats.can_include_history) {
        // Fail closed (0) if the format is registered but unreadable.
        Some(read_privacy_dword(formats.can_include_history).unwrap_or(0))
    } else {
        None
    };
    let can_upload_to_cloud = if available(formats.can_upload_cloud) {
        Some(read_privacy_dword(formats.can_upload_cloud).unwrap_or(0))
    } else {
        None
    };
    PrivacySignals {
        exclude_from_monitor,
        viewer_ignore,
        can_include_in_history,
        can_upload_to_cloud,
    }
}

fn read_privacy_dword(format: u32) -> Option<u32> {
    read_clipboard_bytes(format, 64, parse_privacy_dword)
}

fn parse_privacy_dword(bytes: &[u8]) -> Option<u32> {
    if bytes.len() >= 4 {
        Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    } else if !bytes.is_empty() {
        Some(u32::from(bytes.iter().any(|&b| b != 0)))
    } else {
        None
    }
}

fn read_clipboard_bytes<T>(
    format: u32,
    max_bytes: usize,
    f: impl FnOnce(&[u8]) -> Option<T>,
) -> Option<T> {
    let handle = unsafe { GetClipboardData(format) }.ok()?;
    if handle.0.is_null() {
        return None;
    }
    let hglobal = HGLOBAL(handle.0);
    let size = unsafe { GlobalSize(hglobal) };
    if size == 0 || size > max_bytes {
        return None;
    }
    let ptr = unsafe { GlobalLock(hglobal) }.cast::<u8>();
    if ptr.is_null() {
        return None;
    }
    let result = f(unsafe { std::slice::from_raw_parts(ptr, size) });
    let _ = unsafe { GlobalUnlock(hglobal) };
    result
}

fn read_raw(format: u32, max: usize) -> Vec<u8> {
    if max != 0 && available(format) {
        read_clipboard_bytes(format, max, |bytes| Some(bytes.to_vec())).unwrap_or_default()
    } else {
        Vec::new()
    }
}

fn parse_unicode_text(bytes: &[u8]) -> Option<String> {
    let units = bytes
        .chunks_exact(2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
        .take_while(|&u| u != 0);
    Some(
        char::decode_utf16(units)
            .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
            .collect(),
    )
}

fn parse_utf8_nul(bytes: &[u8]) -> Option<String> {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    Some(String::from_utf8_lossy(&bytes[..end]).into_owned())
}

fn read_hdrop() -> (Vec<PathBuf>, usize) {
    if !available(CF_HDROP.0.into()) {
        return (Vec::new(), 0);
    }
    let Ok(handle) = (unsafe { GetClipboardData(u32::from(CF_HDROP.0)) }) else {
        return (Vec::new(), 1);
    };
    if handle.0.is_null() {
        return (Vec::new(), 1);
    }
    if unsafe { GlobalSize(HGLOBAL(handle.0)) } > 1024 * 1024 {
        return (Vec::new(), 1);
    }
    let hdrop = HDROP(handle.0);
    let count = unsafe { DragQueryFileW(hdrop, u32::MAX, None) } as usize;
    let take = count.min(MAX_CLIPBOARD_FILES);
    let mut paths = Vec::with_capacity(take);
    for i in 0..take {
        let len = unsafe { DragQueryFileW(hdrop, i as u32, None) } as usize;
        if len == 0 {
            continue;
        }
        let mut buf = vec![0u16; len + 1];
        let copied = unsafe { DragQueryFileW(hdrop, i as u32, Some(&mut buf)) } as usize;
        if copied > 0 {
            paths.push(PathBuf::from(OsString::from_wide(&buf[..copied])));
        }
    }
    let missed = count.saturating_sub(paths.len());
    (paths, missed)
}

fn check_image_dims(width: u32, height: u32) -> Option<usize> {
    if width == 0 || height == 0 || width > MAX_IMAGE_DIM || height > MAX_IMAGE_DIM {
        return None;
    }
    let pixels = (width as usize).checked_mul(height as usize)?;
    if pixels > MAX_IMAGE_PIXELS {
        return None;
    }
    pixels.checked_mul(4)
}

/// Decode a PNG byte slice into an RGBA8 [`Image`], enforcing dimension and pixel caps before
/// allocating the frame buffer.
pub(crate) fn decode_png(bytes: &[u8]) -> Option<Image> {
    decode_png_reader(Cursor::new(bytes))
}

pub(super) fn decode_png_reader(reader: impl std::io::BufRead + std::io::Seek) -> Option<Image> {
    let mut decoder = png::Decoder::new(reader);
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let info = reader.info();
    let width = info.width;
    let height = info.height;
    let rgba_len = check_image_dims(width, height)?;
    let out_buf_size = reader.output_buffer_size()?;
    if out_buf_size > rgba_len {
        return None;
    }
    let mut buf = vec![0u8; out_buf_size];
    let frame = reader.next_frame(&mut buf).ok()?;
    let data = &buf[..frame.buffer_size()];

    let rgba = match frame.color_type {
        png::ColorType::Rgba => {
            if data.len() != rgba_len {
                return None;
            }
            buf.truncate(rgba_len);
            buf
        }
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity(rgba_len);
            for px in data.chunks_exact(3) {
                out.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
            out
        }
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity(rgba_len);
            for &g in data {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity(rgba_len);
            for px in data.chunks_exact(2) {
                out.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
            }
            out
        }
        png::ColorType::Indexed => return None,
    };

    Image::new(width, height, rgba).ok()
}

/// Decode a Windows `CF_DIB` or `CF_DIBV5` buffer (`BITMAPINFOHEADER` / `BITMAPV4HEADER` /
/// `BITMAPV5HEADER` + optional masks/palette + pixel bits) into top-down RGBA8 [`Image`].
pub(crate) fn decode_dib(bytes: &[u8]) -> Option<Image> {
    if bytes.len() < 40 {
        return None;
    }
    let header_size = u32_le(bytes, 0)? as usize;
    if header_size < 40 || header_size > bytes.len() {
        return None;
    }
    let raw_w = i32_le(bytes, 4)?;
    let raw_h = i32_le(bytes, 8)?;
    if raw_w <= 0 || raw_h == 0 || raw_h == i32::MIN {
        return None;
    }
    let width = raw_w as u32;
    let height = raw_h.unsigned_abs();
    let top_down = raw_h < 0;
    let rgba_len = check_image_dims(width, height)?;

    let planes = u16_le(bytes, 12)?;
    if planes != 1 {
        return None;
    }
    let bpp = u16_le(bytes, 14)?;
    let compression = u32_le(bytes, 16)?;
    let clr_used = u32_le(bytes, 32)? as usize;

    let mut offset = header_size;
    let (r_mask, g_mask, b_mask, a_mask, has_explicit_alpha) = if compression == BI_BITFIELDS.0 {
        if header_size >= 56 {
            let r = u32_le(bytes, 40)?;
            let g = u32_le(bytes, 44)?;
            let b = u32_le(bytes, 48)?;
            let a = u32_le(bytes, 52)?;
            (r, g, b, a, a != 0)
        } else if header_size >= 52 {
            let r = u32_le(bytes, 40)?;
            let g = u32_le(bytes, 44)?;
            let b = u32_le(bytes, 48)?;
            (r, g, b, 0, false)
        } else {
            // Plain 40-byte BITMAPINFOHEADER: 3 DWORD masks follow immediately.
            let r = u32_le(bytes, offset)?;
            let g = u32_le(bytes, offset + 4)?;
            let b = u32_le(bytes, offset + 8)?;
            offset = offset.checked_add(12)?;
            (r, g, b, 0, false)
        }
    } else if compression == BI_RGB.0 {
        if header_size >= 56 {
            let a = u32_le(bytes, 52)?;
            (0x00FF_0000, 0x0000_FF00, 0x0000_00FF, a, a != 0)
        } else {
            (0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000, false)
        }
    } else {
        return None;
    };

    // Color table (palette) offset for paletted formats or explicit biClrUsed.
    let palette_entries = if bpp <= 8 {
        if clr_used == 0 {
            1usize << bpp
        } else {
            clr_used.min(256)
        }
    } else {
        clr_used
    };
    let palette_bytes = palette_entries.checked_mul(4)?;
    let palette_end = offset.checked_add(palette_bytes)?;
    if palette_end > bytes.len() {
        return None;
    }
    let palette = &bytes[offset..palette_end];
    let pixel_data = &bytes[palette_end..];

    let row_bits = (width as usize).checked_mul(usize::from(bpp))?;
    let stride = row_bits.checked_add(31)? / 32 * 4;
    let required = stride.checked_mul(height as usize)?;
    if pixel_data.len() < required {
        return None;
    }

    let mut rgba = vec![0u8; rgba_len];
    let w = width as usize;
    let h = height as usize;

    match bpp {
        32 => {
            let mut any_alpha = false;
            for dst_y in 0..h {
                let src_y = if top_down { dst_y } else { h - 1 - dst_y };
                let row = &pixel_data[src_y * stride..src_y * stride + w * 4];
                let dst_row = &mut rgba[dst_y * w * 4..(dst_y + 1) * w * 4];
                if compression == BI_RGB.0 {
                    for (src_px, dst_px) in row.chunks_exact(4).zip(dst_row.chunks_exact_mut(4)) {
                        let a = if header_size >= 56 && !has_explicit_alpha {
                            255
                        } else {
                            if src_px[3] != 0 {
                                any_alpha = true;
                            }
                            src_px[3]
                        };
                        dst_px[0] = src_px[2];
                        dst_px[1] = src_px[1];
                        dst_px[2] = src_px[0];
                        dst_px[3] = a;
                    }
                } else {
                    for (src_px, dst_px) in row.chunks_exact(4).zip(dst_row.chunks_exact_mut(4)) {
                        let val = u32::from_le_bytes([src_px[0], src_px[1], src_px[2], src_px[3]]);
                        dst_px[0] = extract_masked_channel(val, r_mask);
                        dst_px[1] = extract_masked_channel(val, g_mask);
                        dst_px[2] = extract_masked_channel(val, b_mask);
                        dst_px[3] = if a_mask != 0 {
                            let a = extract_masked_channel(val, a_mask);
                            if a != 0 {
                                any_alpha = true;
                            }
                            a
                        } else {
                            255
                        };
                    }
                }
            }
            // Many Windows apps (Paint, Snipping Tool, browsers) write 32-bpp DIBs with all alpha
            // bytes zeroed to mean opaque XRGB. Upgrade all-zero alpha to 255.
            if (compression == BI_RGB.0 && (header_size < 56 || has_explicit_alpha) && !any_alpha)
                || (compression == BI_BITFIELDS.0 && a_mask != 0 && !any_alpha)
            {
                for px in rgba.chunks_exact_mut(4) {
                    px[3] = 255;
                }
            }
        }
        24 => {
            if compression != BI_RGB.0 {
                return None;
            }
            for dst_y in 0..h {
                let src_y = if top_down { dst_y } else { h - 1 - dst_y };
                let row = &pixel_data[src_y * stride..src_y * stride + w * 3];
                let dst_row = &mut rgba[dst_y * w * 4..(dst_y + 1) * w * 4];
                for (src_px, dst_px) in row.chunks_exact(3).zip(dst_row.chunks_exact_mut(4)) {
                    dst_px[0] = src_px[2];
                    dst_px[1] = src_px[1];
                    dst_px[2] = src_px[0];
                    dst_px[3] = 255;
                }
            }
        }
        16 => {
            let (rm, gm, bm) = if compression == BI_BITFIELDS.0 {
                (r_mask, g_mask, b_mask)
            } else {
                // Default 16-bpp BI_RGB is 5-5-5.
                (0x7C00, 0x03E0, 0x001F)
            };
            for dst_y in 0..h {
                let src_y = if top_down { dst_y } else { h - 1 - dst_y };
                let row = &pixel_data[src_y * stride..src_y * stride + w * 2];
                let dst_row = &mut rgba[dst_y * w * 4..(dst_y + 1) * w * 4];
                for (src_px, dst_px) in row.chunks_exact(2).zip(dst_row.chunks_exact_mut(4)) {
                    let val = u32::from(u16::from_le_bytes([src_px[0], src_px[1]]));
                    dst_px[0] = extract_masked_channel(val, rm);
                    dst_px[1] = extract_masked_channel(val, gm);
                    dst_px[2] = extract_masked_channel(val, bm);
                    dst_px[3] = 255;
                }
            }
        }
        8 => {
            if compression != BI_RGB.0 || palette.is_empty() {
                return None;
            }
            for dst_y in 0..h {
                let src_y = if top_down { dst_y } else { h - 1 - dst_y };
                let row = &pixel_data[src_y * stride..src_y * stride + w];
                let dst_row = &mut rgba[dst_y * w * 4..(dst_y + 1) * w * 4];
                for (&idx, dst_px) in row.iter().zip(dst_row.chunks_exact_mut(4)) {
                    let base = usize::from(idx) * 4;
                    if base + 3 >= palette.len() {
                        return None;
                    }
                    dst_px[0] = palette[base + 2];
                    dst_px[1] = palette[base + 1];
                    dst_px[2] = palette[base];
                    dst_px[3] = 255;
                }
            }
        }
        _ => return None,
    }

    Image::new(width, height, rgba).ok()
}

fn extract_masked_channel(value: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let bits = mask.count_ones();
    let raw = u64::from((value & mask) >> shift);
    if bits == 8 {
        raw as u8
    } else {
        let max_val = (1u64 << bits) - 1;
        (raw * 255 + max_val / 2)
            .checked_div(max_val)
            .unwrap_or(0) as u8
    }
}

fn u16_le(bytes: &[u8], off: usize) -> Option<u16> {
    let s = bytes.get(off..off + 2)?;
    Some(u16::from_le_bytes([s[0], s[1]]))
}

fn u32_le(bytes: &[u8], off: usize) -> Option<u32> {
    let s = bytes.get(off..off + 4)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn i32_le(bytes: &[u8], off: usize) -> Option<i32> {
    let s = bytes.get(off..off + 4)?;
    Some(i32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

#[cfg(test)]
mod tests {
    const DICTATION_ID: &str = "3f2b9c1e-1b14-4ccd-8d6f-9bb73fdf4cf9";
    const DICTATION_MARKER: &[u8] =
        br#"{"v":1,"id":"3f2b9c1e-1b14-4ccd-8d6f-9bb73fdf4cf9","ts":1765000000000}"#;

    #[test]
    fn grain_marker_version_and_required_fields() {
        assert_eq!(parse_grain_marker(DICTATION_MARKER).as_deref(), Some(DICTATION_ID));
        let with_extra = br#"{"v":1,"id":"3F2B9C1E-1B14-4CCD-8D6F-9BB73FDF4CF9","ts":1,"future":{"a":true}}"#;
        assert_eq!(parse_grain_marker(with_extra).as_deref(), Some(DICTATION_ID));
        for invalid in [
            &b""[..],
            b"not JSON",
            br#"{"v":1,"id":"3f2b9c1e-1b14-4ccd-8d6f-9bb73fdf4cf9"}"#,
            br#"{"v":1,"id":"invalid","ts":1}"#,
            br#"{"v":2,"id":"3f2b9c1e-1b14-4ccd-8d6f-9bb73fdf4cf9","ts":1}"#,
        ] {
            assert_eq!(parse_grain_marker(invalid), None);
        }
        let mut padded = DICTATION_MARKER.to_vec();
        padded.resize(128, 0);
        assert_eq!(parse_grain_marker(&padded).as_deref(), Some(DICTATION_ID));
    }

    #[test]
    fn grain_text_snapshot_and_restore_exclusion() {
        let dictation = RawSnapshot {
            text: encode_utf16_nul("A dictation"),
            grain_marker: DICTATION_MARKER.to_vec(),
            ..Default::default()
        }.decode();
        assert_eq!(dictation.text.as_deref(), Some("A dictation"));
        assert_eq!(dictation.grain_dictation_id.as_deref(), Some(DICTATION_ID));

        for signals in [
            PrivacySignals { exclude_from_monitor: true, ..Default::default() },
            PrivacySignals { can_include_in_history: Some(0), ..Default::default() },
        ] {
            let restore = RawSnapshot {
                excluded: is_excluded_by_privacy(signals),
                ..Default::default()
            }.decode();
            assert!(restore.excluded);
            assert!(restore.text.is_none() && restore.grain_dictation_id.is_none());
        }
    }

    use super::super::ole::last_error;
    use super::*;
    use std::sync::Mutex;
    use windows::Win32::{
        Foundation::HANDLE,
        System::{
            DataExchange::{EmptyClipboard, SetClipboardData},
            Memory::{GlobalAlloc, GMEM_MOVEABLE, GMEM_ZEROINIT},
        },
        UI::Shell::DROPFILES,
    };

    // Serialize ignored tests that touch the real Windows clipboard.
    static CLIPBOARD_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn encode_test_png(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut out, w, h);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut writer = enc.write_header().unwrap();
            writer.write_image_data(rgba).unwrap();
        }
        out
    }

    fn make_dib_32(w: i32, h: i32, bgra_rows: &[u8]) -> Vec<u8> {
        let mut buf = vec![0u8; 40];
        buf[0..4].copy_from_slice(&40u32.to_le_bytes());
        buf[4..8].copy_from_slice(&w.to_le_bytes());
        buf[8..12].copy_from_slice(&h.to_le_bytes());
        buf[12..14].copy_from_slice(&1u16.to_le_bytes());
        buf[14..16].copy_from_slice(&32u16.to_le_bytes());
        buf[16..20].copy_from_slice(&BI_RGB.0.to_le_bytes());
        buf.extend_from_slice(bgra_rows);
        buf
    }

    // ---- Pure unit tests (run during normal `cargo test --workspace`) ----

    #[test]
    fn privacy_exclusion_rules() {
        assert!(!is_excluded_by_privacy(PrivacySignals::default()));
        assert!(is_excluded_by_privacy(PrivacySignals {
            exclude_from_monitor: true,
            ..Default::default()
        }));
        assert!(is_excluded_by_privacy(PrivacySignals {
            viewer_ignore: true,
            ..Default::default()
        }));
        assert!(is_excluded_by_privacy(PrivacySignals {
            can_include_in_history: Some(0),
            ..Default::default()
        }));
        assert!(!is_excluded_by_privacy(PrivacySignals {
            can_include_in_history: Some(1),
            ..Default::default()
        }));
        // Cloud hint alone (history format absent) conservatively excludes.
        assert!(is_excluded_by_privacy(PrivacySignals {
            can_upload_to_cloud: Some(0),
            ..Default::default()
        }));
        // Explicit CanIncludeInClipboardHistory = 1 overrides CanUploadToCloudClipboard = 0.
        assert!(!is_excluded_by_privacy(PrivacySignals {
            can_include_in_history: Some(1),
            can_upload_to_cloud: Some(0),
            ..Default::default()
        }));
        // Monitor exclusion still wins even if CanIncludeInClipboardHistory = 1.
        assert!(is_excluded_by_privacy(PrivacySignals {
            exclude_from_monitor: true,
            can_include_in_history: Some(1),
            ..Default::default()
        }));
    }

    #[test]
    fn unicode_text_preserves_crlf() {
        let units = "one\r\ntwo\r\n\0ignored"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>();
        assert_eq!(
            parse_unicode_text(&units).as_deref(),
            Some("one\r\ntwo\r\n")
        );
    }

    #[test]
    fn foreign_copy_after_marked_write_is_admitted() {
        assert!(is_own_update(true, None, 123));
        assert!(!is_own_update(false, Some(456), 123));
        assert!(!is_own_update(false, None, 123));
    }

    #[test]
    fn queue_preserves_fifo_and_rejects_count_and_byte_overflow() {
        let queue = SnapshotQueue::default();
        queue.push(RawSnapshot {
            text: Vec::with_capacity(MAX_QUEUE_BYTES + 1),
            ..Default::default()
        });
        for seq in 0..=MAX_QUEUE_JOBS as u32 {
            queue.push(RawSnapshot {
                sequence: seq,
                ..Default::default()
            });
        }
        assert_eq!(queue.dropped.load(Ordering::Relaxed), 2);
        for seq in 0..MAX_QUEUE_JOBS as u32 {
            assert!(matches!(queue.next(None), Next::Job(job) if job.sequence == seq));
        }
        queue.stop();
        assert!(matches!(queue.next(None), Next::Stopped));
    }

    #[test]
    fn self_owned_detection() {
        assert!(is_self_owned(Some(1234), 1234));
        assert!(!is_self_owned(Some(5678), 1234));
        assert!(!is_self_owned(None, 1234));
        assert!(!is_self_owned(Some(0), 0));
    }

    #[test]
    fn parse_text_and_privacy_dword() {
        let wide: Vec<u8> = "Hi 雲\0ignored"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(parse_unicode_text(&wide).as_deref(), Some("Hi 雲"));
        assert_eq!(parse_utf8_nul(b"<html>ok</html>\0tail").as_deref(), Some("<html>ok</html>"));
        assert_eq!(parse_privacy_dword(&0u32.to_le_bytes()), Some(0));
        assert_eq!(parse_privacy_dword(&1u32.to_le_bytes()), Some(1));
        assert_eq!(parse_privacy_dword(&[0]), Some(0));
        assert_eq!(parse_privacy_dword(&[1]), Some(1));
        assert_eq!(parse_privacy_dword(&[]), None);
    }

    #[test]
    fn decode_png_roundtrip_and_invalid() {
        let rgba = vec![
            255, 0, 0, 255, 0, 255, 0, 128, // row 0
            0, 0, 255, 255, 255, 255, 0, 0, // row 1
        ];
        let bytes = encode_test_png(2, 2, &rgba);
        let img = decode_png(&bytes).unwrap();
        assert_eq!(img.width, 2);
        assert_eq!(img.height, 2);
        assert_eq!(img.rgba, rgba);
        assert!(decode_png(b"not a png").is_none());
    }

    #[test]
    fn decode_dib_32bpp_bottom_up_and_top_down_and_zero_alpha() {
        // Bottom-up 2x2 with all-zero alpha (standard Snipping Tool / Paint XRGB).
        // Row 0 in DIB is bottom row; Row 1 in DIB is top row.
        let bgra = vec![
            // bottom row: blue, white
            255, 0, 0, 0, 255, 255, 255, 0,
            // top row: red, green
            0, 0, 255, 0, 0, 255, 0, 0,
        ];
        let dib = make_dib_32(2, 2, &bgra);
        let img = decode_dib(&dib).unwrap();
        assert_eq!(img.width, 2);
        assert_eq!(img.height, 2);
        assert_eq!(
            img.rgba,
            vec![
                255, 0, 0, 255, 0, 255, 0, 255, // top row: red, green (alpha upgraded to 255)
                0, 0, 255, 255, 255, 255, 255, 255, // bottom row: blue, white
            ]
        );

        // Top-down with mixed zero and nonzero alpha.
        let bgra_alpha = vec![
            0, 0, 255, 0, 0, 255, 0, 200, // row 0
        ];
        let dib_td = make_dib_32(2, -1, &bgra_alpha);
        let img_td = decode_dib(&dib_td).unwrap();
        assert_eq!(img_td.rgba, vec![255, 0, 0, 0, 0, 255, 0, 200]);
    }

    #[test]
    fn decode_dib_24bpp_with_padding_and_malformed_rejected() {
        // 1x2 24-bpp bottom-up: each row is 3 bytes + 1 padding byte = 4 bytes stride.
        let mut buf = vec![0u8; 40];
        buf[0..4].copy_from_slice(&40u32.to_le_bytes());
        buf[4..8].copy_from_slice(&1i32.to_le_bytes());
        buf[8..12].copy_from_slice(&2i32.to_le_bytes());
        buf[12..14].copy_from_slice(&1u16.to_le_bytes());
        buf[14..16].copy_from_slice(&24u16.to_le_bytes());
        buf[16..20].copy_from_slice(&BI_RGB.0.to_le_bytes());
        // bottom pixel: B=10, G=20, R=30 + pad
        buf.extend_from_slice(&[10, 20, 30, 0]);
        // top pixel: B=40, G=50, R=60 + pad
        buf.extend_from_slice(&[40, 50, 60, 0]);

        let img = decode_dib(&buf).unwrap();
        assert_eq!(img.width, 1);
        assert_eq!(img.height, 2);
        assert_eq!(img.rgba, vec![60, 50, 40, 255, 30, 20, 10, 255]);

        // Truncated & oversized rejected safely.
        assert!(decode_dib(&buf[..30]).is_none());
        assert!(decode_dib(&buf[..44]).is_none());
        let mut huge = buf.clone();
        huge[4..8].copy_from_slice(&100_000i32.to_le_bytes());
        assert!(decode_dib(&huge).is_none());
    }

    #[test]
    fn decode_dib_v5_bitfields_and_8bpp_palette() {
        // BITMAPV5HEADER (124 bytes), 1x1 top-down, 32-bpp BI_BITFIELDS with RGBA masks.
        let mut v5 = vec![0u8; 124];
        v5[0..4].copy_from_slice(&124u32.to_le_bytes());
        v5[4..8].copy_from_slice(&1i32.to_le_bytes());
        v5[8..12].copy_from_slice(&(-1i32).to_le_bytes());
        v5[12..14].copy_from_slice(&1u16.to_le_bytes());
        v5[14..16].copy_from_slice(&32u16.to_le_bytes());
        v5[16..20].copy_from_slice(&BI_BITFIELDS.0.to_le_bytes());
        v5[40..44].copy_from_slice(&0x00FF_0000u32.to_le_bytes()); // R
        v5[44..48].copy_from_slice(&0x0000_FF00u32.to_le_bytes()); // G
        v5[48..52].copy_from_slice(&0x0000_00FFu32.to_le_bytes()); // B
        v5[52..56].copy_from_slice(&0xFF00_0000u32.to_le_bytes()); // A
        // Pixel: A=0x80, R=0x11, G=0x22, B=0x33 -> 0x8011_2233
        v5.extend_from_slice(&0x8011_2233u32.to_le_bytes());
        let img = decode_dib(&v5).unwrap();
        assert_eq!(img.rgba, vec![0x11, 0x22, 0x33, 0x80]);

        // 8-bpp paletted 2x1 top-down (2 entries).
        let mut p8 = vec![0u8; 40];
        p8[0..4].copy_from_slice(&40u32.to_le_bytes());
        p8[4..8].copy_from_slice(&2i32.to_le_bytes());
        p8[8..12].copy_from_slice(&(-1i32).to_le_bytes());
        p8[12..14].copy_from_slice(&1u16.to_le_bytes());
        p8[14..16].copy_from_slice(&8u16.to_le_bytes());
        p8[16..20].copy_from_slice(&BI_RGB.0.to_le_bytes());
        p8[32..36].copy_from_slice(&2u32.to_le_bytes()); // biClrUsed = 2
        // Palette: idx 0 = BGR(1,2,3), idx 1 = BGR(4,5,6)
        p8.extend_from_slice(&[1, 2, 3, 0, 4, 5, 6, 0]);
        // Pixel row (padded to 4 bytes): [0, 1, 0, 0]
        p8.extend_from_slice(&[0, 1, 0, 0]);
        let img8 = decode_dib(&p8).unwrap();
        assert_eq!(img8.rgba, vec![3, 2, 1, 255, 6, 5, 4, 255]);
    }

    // ---- Windows live clipboard integration tests (#[ignore] to avoid clobbering user clipboard) ----

    struct ClipboardBackup {
        saved_text: Option<String>,
    }

    impl ClipboardBackup {
        fn capture() -> Self {
            let saved_text = open_test_clipboard(None).and_then(|_g| {
                let raw = read_raw(CF_UNICODETEXT.0.into(), MAX_TEXT_RAW_BYTES);
                (!raw.is_empty()).then(|| parse_unicode_text(&raw)).flatten()
            });
            Self { saved_text }
        }
    }

    impl Drop for ClipboardBackup {
        fn drop(&mut self) {
            if let Some(text) = &self.saved_text {
                let _ = set_clipboard_formats(None, &[(u32::from(CF_UNICODETEXT.0), encode_utf16_nul(text))]);
            }
        }
    }

    fn open_test_clipboard(owner: Option<HWND>) -> Option<ClipboardOpenGuard> {
        for attempt in 0..20u64 {
            if unsafe { OpenClipboard(owner) }.is_ok() {
                return Some(ClipboardOpenGuard);
            }
            thread::sleep(Duration::from_millis(10 + attempt * 5));
        }
        None
    }

    fn encode_utf16_nul(s: &str) -> Vec<u8> {
        s.encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect()
    }

    fn encode_hdrop(paths: &[PathBuf]) -> Vec<u8> {
        use std::os::windows::ffi::OsStrExt;
        let header_size = size_of::<DROPFILES>();
        let mut bytes = vec![0u8; header_size];
        bytes[..4].copy_from_slice(&(header_size as u32).to_le_bytes());
        bytes[16] = 1; // fWide = TRUE
        for p in paths {
            for u in p.as_os_str().encode_wide() {
                bytes.extend_from_slice(&u.to_le_bytes());
            }
            bytes.extend_from_slice(&[0, 0]);
        }
        bytes.extend_from_slice(&[0, 0]);
        bytes
    }

    fn set_clipboard_formats(owner: Option<HWND>, items: &[(u32, Vec<u8>)]) -> Result<()> {
        let _guard = open_test_clipboard(owner).ok_or_else(|| last_error("OpenClipboard (test)"))?;
        unsafe { EmptyClipboard() }.map_err(os_error("EmptyClipboard (test)"))?;
        for (format, data) in items {
            let hglobal = unsafe { GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, data.len().max(1)) }
                .map_err(os_error("GlobalAlloc (test)"))?;
            let ptr = unsafe { GlobalLock(hglobal) }.cast::<u8>();
            if ptr.is_null() {
                return Err(last_error("GlobalLock (test)"));
            }
            if !data.is_empty() {
                unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len()) };
            }
            let _ = unsafe { GlobalUnlock(hglobal) };
            unsafe { SetClipboardData(*format, Some(HANDLE(hglobal.0))) }
                .map_err(os_error("SetClipboardData (test)"))?;
        }
        Ok(())
    }

    #[test]
    #[ignore = "writes to the real Windows clipboard (saves/restores text); run manually with --ignored"]
    fn windows_watcher_captures_text() {
        let _lock = CLIPBOARD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _backup = ClipboardBackup::capture();

        let (tx, rx) = mpsc::channel();
        let guard = watch_clipboard(Box::new(move |snap| {
            let _ = tx.send(snap);
        }))
        .unwrap();

        let expected = "cloudwind-wp-i-text-test-42";
        set_clipboard_formats(
            None,
            &[(u32::from(CF_UNICODETEXT.0), encode_utf16_nul(expected))],
        )
        .unwrap();

        let snap = rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(!snap.excluded);
        assert_eq!(snap.text.as_deref(), Some(expected));
        assert!(snap.sequence != 0);
        drop(guard);
    }

    #[test]
    #[ignore = "writes to the real Windows clipboard (saves/restores text); run manually with --ignored"]
    fn windows_watcher_honors_exclude_from_monitor_without_reading_content() {
        let _lock = CLIPBOARD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _backup = ClipboardBackup::capture();

        let (tx, rx) = mpsc::channel();
        let guard = watch_clipboard(Box::new(move |snap| {
            let _ = tx.send(snap);
        }))
        .unwrap();

        let exclude_fmt =
            unsafe { RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing")) };
        assert_ne!(exclude_fmt, 0);

        set_clipboard_formats(
            None,
            &[
                (
                    u32::from(CF_UNICODETEXT.0),
                    encode_utf16_nul("must-not-be-read"),
                ),
                (exclude_fmt, vec![1, 0, 0, 0]),
            ],
        )
        .unwrap();

        let snap = rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(snap.excluded);
        assert!(snap.text.is_none());
        assert!(snap.html.is_none());
        assert!(snap.files.is_empty());
        assert!(snap.image.is_none());
        drop(guard);
    }

    #[test]
    #[ignore = "writes to the real Windows clipboard (saves/restores text); run manually with --ignored"]
    fn windows_watcher_captures_hdrop_files() {
        let _lock = CLIPBOARD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _backup = ClipboardBackup::capture();

        let (tx, rx) = mpsc::channel();
        let guard = watch_clipboard(Box::new(move |snap| {
            let _ = tx.send(snap);
        }))
        .unwrap();

        let paths = vec![
            PathBuf::from(r"C:\Windows\notepad.exe"),
            PathBuf::from(r"C:\Windows\win.ini"),
        ];
        set_clipboard_formats(None, &[(u32::from(CF_HDROP.0), encode_hdrop(&paths))]).unwrap();

        let snap = rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(!snap.excluded);
        assert_eq!(snap.files, paths);
        drop(guard);
    }

    #[test]
    #[ignore = "writes to the real Windows clipboard (saves/restores text); run manually with --ignored"]
    fn windows_watcher_captures_png_and_dib_images() {
        let _lock = CLIPBOARD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _backup = ClipboardBackup::capture();

        let (tx, rx) = mpsc::channel();
        let guard = watch_clipboard(Box::new(move |snap| {
            let _ = tx.send(snap);
        }))
        .unwrap();

        // 1. Registered "PNG" format (3x2).
        let png_fmt = unsafe { RegisterClipboardFormatW(w!("PNG")) };
        assert_ne!(png_fmt, 0);
        let rgba_png = vec![200u8; 3 * 2 * 4];
        let png_bytes = encode_test_png(3, 2, &rgba_png);
        set_clipboard_formats(None, &[(png_fmt, png_bytes)]).unwrap();

        let snap_png = rx.recv_timeout(Duration::from_secs(3)).unwrap();
        let img_png = snap_png.image.expect("expected PNG image");
        assert_eq!((img_png.width, img_png.height), (3, 2));
        assert_eq!(img_png.rgba, rgba_png);

        // 2. CF_DIB format (4x3, 32-bpp).
        let bgra_dib = vec![0x33u8; 4 * 3 * 4];
        let dib_bytes = make_dib_32(4, 3, &bgra_dib);
        set_clipboard_formats(None, &[(u32::from(CF_DIB.0), dib_bytes)]).unwrap();

        let snap_dib = rx.recv_timeout(Duration::from_secs(3)).unwrap();
        let img_dib = snap_dib.image.expect("expected DIB image");
        assert_eq!((img_dib.width, img_dib.height), (4, 3));

        drop(guard);
    }

    #[test]
    #[ignore = "writes to the real Windows clipboard (saves/restores text); run manually with --ignored"]
    fn windows_watcher_ignores_self_originated_updates() {
        let _lock = CLIPBOARD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _backup = ClipboardBackup::capture();

        let (tx, rx) = mpsc::channel();
        let guard = watch_clipboard(Box::new(move |snap| {
            let _ = tx.send(snap);
        }))
        .unwrap();

        // Create a temporary message-only window owned by THIS process to act as clipboard owner.
        let self_hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!(""),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
        }
        .unwrap();

        set_clipboard_formats(
            Some(self_hwnd),
            &[(
                u32::from(CF_UNICODETEXT.0),
                encode_utf16_nul("self-originated-must-ignore"),
            )],
        )
        .unwrap();

        // Watcher must ignore the self-owned clipboard update.
        assert!(
            rx.recv_timeout(Duration::from_millis(350)).is_err(),
            "expected self-originated update to be ignored"
        );

        let _ = unsafe { DestroyWindow(self_hwnd) };

        // Prove the watcher is still active by posting an external (NULL-owner) update.
        let sentinel = "external-after-self-ignore";
        set_clipboard_formats(
            None,
            &[(u32::from(CF_UNICODETEXT.0), encode_utf16_nul(sentinel))],
        )
        .unwrap();
        let snap = rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(snap.text.as_deref(), Some(sentinel));

        drop(guard);
    }

    /// The shelf's "Copy" path (`set_clipboard_text` / `set_clipboard_files`) destroys its
    /// temporary owner window before the watcher sees `WM_CLIPBOARDUPDATE`; the marker
    /// stays in the clipboard until the next write.
    #[test]
    #[ignore = "writes to the real Windows clipboard (saves/restores text); run manually with --ignored"]
    fn windows_watcher_ignores_copy_from_shelf() {
        use super::super::clipboard_write::{set_clipboard_files, set_clipboard_text};

        let _lock = CLIPBOARD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _backup = ClipboardBackup::capture();

        const BUSY: &str = "external-keeps-watcher-busy";
        let (tx, rx) = mpsc::channel();
        let guard = watch_clipboard(Box::new(move |snap| {
            // Hold the worker while the listener admits snapshots from the shelf
            // writer has already destroyed its temporary owner window (the real-world race).
            let busy = snap.text.as_deref() == Some(BUSY);
            let _ = tx.send(snap);
            if busy {
                thread::sleep(Duration::from_millis(400));
            }
        }))
        .unwrap();

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("from-shelf.txt");
        std::fs::write(&file, "x").unwrap();
        for round in 0..3 {
            set_clipboard_formats(
                None,
                &[(u32::from(CF_UNICODETEXT.0), encode_utf16_nul(BUSY))],
            )
            .unwrap();
            let snap = rx.recv_timeout(Duration::from_secs(3)).unwrap();
            assert_eq!(snap.text.as_deref(), Some(BUSY));
            if round == 2 {
                set_clipboard_files(std::slice::from_ref(&file)).unwrap();
            } else {
                set_clipboard_text(&format!("copied-from-shelf-{round}")).unwrap();
            }
            if let Ok(snap) = rx.recv_timeout(Duration::from_millis(800)) {
                panic!("copy from the shelf was captured (sequence {})", snap.sequence);
            }
        }

        let sentinel = "external-after-shelf-copy";
        set_clipboard_formats(
            None,
            &[(u32::from(CF_UNICODETEXT.0), encode_utf16_nul(sentinel))],
        )
        .unwrap();
        let snap = rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(snap.text.as_deref(), Some(sentinel));
        drop(guard);
    }

    #[test]
    fn raw_snapshot_decodes_rich_html_and_rtf_with_size_cap() {
        let html = crate::format_cf_html(b"<b>Rich</b>");
        let rtf = crate::rich_text::format_cf_rtf(b"{\\rtf1\\ansi {\\b Rich}}");
        let raw = RawSnapshot {
            sequence: 7,
            text: encode_utf16_nul("Rich"),
            html: html.clone(),
            rtf,
            ..Default::default()
        };
        let snap = raw.decode();
        assert_eq!(snap.text.as_deref(), Some("Rich"));
        assert_eq!(
            snap.html.as_deref(),
            Some(std::str::from_utf8(&html[..html.len() - 1]).unwrap())
        );
        assert_eq!(snap.rtf.as_deref(), Some(&b"{\\rtf1\\ansi {\\b Rich}}"[..]));

        // Oversized RTF above MAX_RICH_FORMAT_BYTES is dropped cleanly.
        let oversized = RawSnapshot {
            sequence: 8,
            text: encode_utf16_nul("Big"),
            rtf: vec![b'a'; crate::MAX_RICH_FORMAT_BYTES + 1],
            ..Default::default()
        };
        let snap_big = oversized.decode();
        assert_eq!(snap_big.text.as_deref(), Some("Big"));
        assert!(snap_big.rtf.is_none());
    }
}

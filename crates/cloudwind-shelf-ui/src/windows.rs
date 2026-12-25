//! Native Win32 layered-window Slint platform and software renderer (no winit).
//!
//! Renders Slint's software renderer directly into `LayeredSurface`'s premultiplied BGRA DIB and
//! presents with `UpdateLayeredWindow`, while running a standard Win32 message loop so the tray,
//! global hotkeys, hot zone, OLE drag-and-drop, and the shelf HWND share one UI thread.

use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    ffi::OsStr,
    mem,
    num::NonZeroIsize,
    os::windows::ffi::OsStrExt,
    ptr,
    rc::{Rc, Weak},
    slice,
    sync::{
        atomic::{AtomicBool, AtomicIsize, Ordering},
        mpsc::{self, SyncSender},
        Arc, Mutex, Once,
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{anyhow, Context};
use i_slint_core::{
    cursor::{MouseCursorHandling, MouseCursorInner},
    input::{InternalKeyEvent, KeyEventType},
    items::BuiltInMouseCursor,
    window::{InputMethodRequest, WindowAdapterInternal},
    InternalToken,
};
use cloudwind_platform::{wait_for_compositor_frame, LayeredSurface, Rect, ShelfWindowHandle, Size};
use raw_window_handle::{
    DisplayHandle, HandleError, RawDisplayHandle, RawWindowHandle, Win32WindowHandle,
    WindowHandle, WindowsDisplayHandle,
};
use slint::{
    platform::{
        software_renderer::{
            PremultipliedRgbaColor, RepaintBufferType, SoftwareRenderer, TargetPixel,
        },
        Clipboard, EventLoopProxy, Key, Platform, PlatformError, PointerEventButton, WindowAdapter,
        WindowEvent,
    },
    ComponentHandle, EventLoopError, LogicalPosition, LogicalSize, PhysicalPosition, PhysicalSize, SharedString, Window,
    WindowPosition, WindowSize,
};
use windows_sys::core::PCWSTR;
use windows_sys::Win32::{
    Foundation::{GlobalFree, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
    Graphics::Gdi::ScreenToClient,
    System::{
        DataExchange::{
            CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
        },
        LibraryLoader::GetModuleHandleW,
        Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE},
    },
    UI::{
        HiDpi::GetDpiForWindow,
        Input::Ime::{
            ImmAssociateContextEx, ImmGetCompositionStringW, ImmGetContext, ImmNotifyIME,
            ImmReleaseContext, ImmSetCandidateWindow, ImmSetCompositionWindow, CANDIDATEFORM,
            CFS_EXCLUDE, CFS_POINT, COMPOSITIONFORM, CPS_CANCEL, GCS_COMPSTR, GCS_CURSORPOS,
            GCS_RESULTSTR, HIMC, IACE_DEFAULT, IME_COMPOSITION_STRING, ISC_SHOWUICOMPOSITIONWINDOW,
            NI_COMPOSITIONSTR,
        },
        Input::KeyboardAndMouse::{
            GetCapture, GetKeyState, MapVirtualKeyW, ReleaseCapture, SetCapture, TrackMouseEvent,
            MAPVK_VK_TO_CHAR, MAPVK_VSC_TO_VK_EX, TME_LEAVE, TRACKMOUSEEVENT, VK_APPS, VK_BACK, VK_CONTROL,
            VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_F10, VK_F11, VK_F12, VK_F13, VK_F14,
            VK_F15, VK_F16, VK_F17, VK_F18, VK_F19, VK_F2, VK_F20, VK_F21, VK_F22, VK_F23, VK_F24,
            VK_F3, VK_F4, VK_F5, VK_F6, VK_F7, VK_F8, VK_F9, VK_HOME, VK_INSERT, VK_LCONTROL,
            VK_LEFT, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_NEXT, VK_PRIOR, VK_RCONTROL,
            VK_RETURN, VK_RIGHT, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT, VK_TAB, VK_UP,
        },
        Shell::ShellExecuteW,
        WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect,
            GetForegroundWindow, GetWindowRect, IsWindowVisible, LoadCursorW,
            MsgWaitForMultipleObjectsEx, PeekMessageW,
            PostMessageW, RegisterClassExW, SetCursor, SetWindowPos, SetWindowTextW, ShowWindow, SystemParametersInfoW,
            TranslateMessage, CW_USEDEFAULT, HWND_MESSAGE, HWND_TOPMOST, HTCLIENT, IDC_APPSTARTING, IDC_ARROW, IDC_CROSS, IDC_HAND, IDC_HELP, IDC_IBEAM, IDC_NO,
            IDC_SIZEALL, IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE, IDC_WAIT, MSG,
            GetCursorPos, WindowFromPoint, WM_IME_COMPOSITION, WM_IME_ENDCOMPOSITION,
            WM_IME_SETCONTEXT, WM_IME_STARTCOMPOSITION,
            MWMO_INPUTAVAILABLE, PM_REMOVE, QS_ALLINPUT, SPI_GETWHEELSCROLLLINES, SPI_SETWORKAREA,
            SWP_HIDEWINDOW, SW_HIDE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
            SWP_SHOWWINDOW, SW_SHOWNORMAL, WM_APP, WM_CAPTURECHANGED, WM_CHAR, WM_CLOSE,
            WM_DISPLAYCHANGE, WM_DPICHANGED, WM_IME_CHAR, WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS,
            WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL,
            WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_QUIT, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETCURSOR,
            WM_SETFOCUS, WM_SETTINGCHANGE, WM_SIZE, WM_SYSCHAR, WM_SYSKEYDOWN, WM_SYSKEYUP,
            WNDCLASSEXW,
            WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
        },
    },
};

use crate::{notch_motion::FrameDriver, NotchMotion, ShelfWindow};

const WM_APP_WAKE: u32 = WM_APP + 1;
const WM_MOUSELEAVE: u32 = 0x02A3;
const CF_UNICODETEXT: u32 = 13;
const WHEEL_DELTA: f32 = 120.0;
const PIXELS_PER_SCROLL_LINE: f32 = 60.0;

const MOD_SHIFT_L: u8 = 1 << 0;
const MOD_SHIFT_R: u8 = 1 << 1;
const MOD_CTRL_L: u8 = 1 << 2;
const MOD_CTRL_R: u8 = 1 << 3;
const MOD_ALT_L: u8 = 1 << 4;
const MOD_ALT_GR: u8 = 1 << 5;
const MOD_META_L: u8 = 1 << 6;
const MOD_META_R: u8 = 1 << 7;
const MK_SHIFT_FLAG: usize = 0x0004;
const MK_CONTROL_FLAG: usize = 0x0008;
const BTN_LEFT: u8 = 1 << 0;
const BTN_RIGHT: u8 = 1 << 1;
const BTN_MIDDLE: u8 = 1 << 2;

static REGISTER_CLASSES: Once = Once::new();

thread_local! {
    static WINDOWS: RefCell<Vec<Weak<Win32WindowAdapter>>> = const { RefCell::new(Vec::new()) };
    /// Non-null while `Win32Platform::run_event_loop` is running on this thread, allowing
    /// Win32 modal loops (such as OLE `DoDragDrop`) to keep pumping compositor-clocked frames.
    static ACTIVE_PLATFORM: Cell<*const Win32Platform> = const { Cell::new(ptr::null()) };
    static MODAL_FRAMES_DEPTH: Cell<u32> = const { Cell::new(0) };
    static IN_MODAL_FRAME: Cell<bool> = const { Cell::new(false) };
}

/// Install the native Win32 layered-window Slint platform.
pub fn select_notch_backend() -> anyhow::Result<()> {
    let platform = Win32Platform::new()?;
    slint::platform::set_platform(Box::new(platform))
        .map_err(|err| anyhow!("failed to install Win32 Slint platform: {err}"))?;
    Ok(())
}

/// Premultiplied BGRA8 pixel matching Win32 `DIB_RGB_COLORS` + `AC_SRC_ALPHA` layout directly.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct PremultipliedBgra {
    blue: u8,
    green: u8,
    red: u8,
    alpha: u8,
}

impl TargetPixel for PremultipliedBgra {
    #[inline]
    fn blend(&mut self, color: PremultipliedRgbaColor) {
        // An opaque source replaces the pixel: with `a == 0` the general formula below reduces
        // to exactly this, so the result is bit-identical. Slint's path renderer blends every
        // covered pixel of a path one by one (the notch body is one large path), and this skips
        // the per-channel multiply/divide for its fully covered interior.
        if color.alpha == u8::MAX {
            *self = Self {
                blue: color.blue,
                green: color.green,
                red: color.red,
                alpha: u8::MAX,
            };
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
        Self {
            blue: b,
            green: g,
            red: r,
            alpha: 255,
        }
    }

    #[inline]
    fn background() -> Self {
        Self {
            blue: 0,
            green: 0,
            red: 0,
            alpha: 0,
        }
    }
}

/// Handle to the Win32 layered surface backing a Slint `ShelfWindow`.
pub struct NotchSurface {
    adapter: Weak<Win32WindowAdapter>,
}

impl NotchSurface {
    pub fn attach(
        ui: &ShelfWindow,
        native: &ShelfWindowHandle,
        on_error: impl Fn(anyhow::Error) + 'static,
    ) -> anyhow::Result<Rc<Self>> {
        let target_hwnd = native
            .hwnd()
            .ok_or_else(|| anyhow!("expected a Win32 HWND for NotchSurface"))?
            as HWND;
        let adapter = find_window(target_hwnd)
            .ok_or_else(|| anyhow!("no Win32 Slint window registered for HWND"))?;
        let surface = LayeredSurface::new(native)?;
        *adapter.surface.borrow_mut() = Some(surface);
        adapter.ui.replace(ui.as_weak());
        *adapter.on_error.borrow_mut() = Some(Box::new(on_error));
        Ok(Rc::new(Self {
            adapter: Rc::downgrade(&adapter),
        }))
    }

    pub fn present(&self, _window: &Window) -> anyhow::Result<()> {
        if let Some(adapter) = self.adapter.upgrade() {
            adapter.present()?;
        }
        Ok(())
    }

    pub(crate) fn set_motion(&self, motion: Weak<NotchMotion>) {
        if let Some(adapter) = self.adapter.upgrade() {
            adapter.add_driver(motion);
        }
    }

    pub(crate) fn request_frame(&self) {
        if let Some(adapter) = self.adapter.upgrade() {
            adapter.request_redraw();
        }
    }

    /// Register a callback invoked when Windows broadcasts `WM_SETTINGCHANGE` for
    /// `"ImmersiveColorSet"` (OS Light/Dark appearance toggle). Lets "Match system" update live
    /// without a background polling thread.
    pub fn set_on_system_theme_changed(&self, callback: impl Fn() + 'static) {
        if let Some(adapter) = self.adapter.upgrade() {
            *adapter.on_system_theme_changed.borrow_mut() = Some(Box::new(callback));
        }
    }

    /// The Win32 cursor the shelf shows over its client area (`"arrow"`, `"hand"`, `"ibeam"`
    /// or `"other"`). Used by the platform tests.
    #[doc(hidden)]
    pub fn cursor_name(&self) -> &'static str {
        let Some(adapter) = self.adapter.upgrade() else {
            return "arrow";
        };
        match adapter.cursor.get() {
            id if id == IDC_ARROW => "arrow",
            id if id == IDC_HAND => "hand",
            id if id == IDC_IBEAM => "ibeam",
            _ => "other",
        }
    }

    /// Whether the shelf HWND currently has an input-method context attached.
    #[doc(hidden)]
    pub fn ime_enabled(&self) -> bool {
        let Some(adapter) = self.adapter.upgrade() else {
            return false;
        };
        let himc = unsafe { ImmGetContext(adapter.hwnd) };
        if himc.is_null() {
            return false;
        }
        unsafe { ImmReleaseContext(adapter.hwnd, himc) };
        true
    }

    /// Bring a visible shelf back above every other window, including always-on-top windows
    /// raised after it was shown. Never activates it. Does nothing while hidden.
    pub fn raise(&self) {
        if let Some(adapter) = self.adapter.upgrade() {
            if adapter.is_visible() {
                adapter.raise();
            }
        }
    }

    /// Move and resize the shelf canvas to `bounds` (physical screen px). While the shelf is
    /// visible this happens with the next frame, in one `UpdateLayeredWindowIndirect`, so a
    /// canvas growing away from a bottom or right edge (the preview panel) never flickers.
    pub fn set_bounds(&self, bounds: Rect) {
        if let Some(adapter) = self.adapter.upgrade() {
            adapter.set_bounds(bounds);
        }
    }

    /// Register a callback invoked (coalesced, queued off WndProc) when monitor DPI, display
    /// topology (`WM_DISPLAYCHANGE`), or the work area (`WM_SETTINGCHANGE`/`SPI_SETWORKAREA`)
    /// changes.
    pub fn on_display_change(&self, cb: impl Fn() + 'static) {
        if let Some(adapter) = self.adapter.upgrade() {
            *adapter.on_display_change.borrow_mut() = Some(Box::new(cb));
        }
    }

    pub fn release_buffer(&self) {
        if let Some(adapter) = self.adapter.upgrade() {
            if let Some(surface) = adapter.surface.borrow_mut().as_mut() {
                surface.release_buffer();
            }
        }
    }
}

struct EventLoopShared {
    queue: Mutex<VecDeque<Box<dyn FnOnce() + Send>>>,
    quit: AtomicBool,
    wake_hwnd: AtomicIsize,
    frame: Mutex<Option<Instant>>,
}

impl EventLoopShared {
    fn wake(&self) {
        let hwnd = self.wake_hwnd.load(Ordering::Acquire) as HWND;
        if !hwnd.is_null() {
            unsafe { PostMessageW(hwnd, WM_APP_WAKE, 0, 0) };
        }
    }
}

struct Win32EventLoopProxy {
    shared: Arc<EventLoopShared>,
}

impl EventLoopProxy for Win32EventLoopProxy {
    fn quit_event_loop(&self) -> Result<(), EventLoopError> {
        self.shared.quit.store(true, Ordering::Release);
        self.shared.wake();
        Ok(())
    }

    fn invoke_from_event_loop(
        &self,
        event: Box<dyn FnOnce() + Send>,
    ) -> Result<(), EventLoopError> {
        self.shared
            .queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back(event);
        self.shared.wake();
        Ok(())
    }
}

struct Win32Platform {
    shared: Arc<EventLoopShared>,
    hinstance: HINSTANCE,
    wake_hwnd: HWND,
    frame_pending: Cell<bool>,
    clock: Option<SyncSender<()>>,
}

impl Win32Platform {
    fn new() -> anyhow::Result<Self> {
        let hinstance = unsafe { GetModuleHandleW(ptr::null()) };
        register_window_classes(hinstance)?;
        let wake_hwnd = unsafe {
            CreateWindowExW(
                0,
                wake_class_name().as_ptr(),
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
        if wake_hwnd.is_null() {
            return Err(std::io::Error::last_os_error()).context("CreateWindowExW (message wake)");
        }
        let shared = Arc::new(EventLoopShared {
            queue: Mutex::new(VecDeque::new()),
            quit: AtomicBool::new(false),
            wake_hwnd: AtomicIsize::new(wake_hwnd as isize),
            frame: Mutex::new(None),
        });
        let (clock, requests) = mpsc::sync_channel(1);
        let frame_loop = Arc::clone(&shared);
        // Detached: it exits once `clock` is dropped (see `Drop`).
        if let Err(error) = thread::Builder::new()
            .name("shelf-compositor".into())
            .spawn(move || {
                while requests.recv().is_ok() {
                    let now = wait_for_compositor_frame();
                    *frame_loop.frame.lock().unwrap_or_else(|e| e.into_inner()) = Some(now);
                    frame_loop.wake();
                }
            })
        {
            unsafe { DestroyWindow(wake_hwnd) };
            return Err(error).context("starting shelf compositor clock");
        }
        Ok(Self {
            shared,
            hinstance,
            wake_hwnd,
            frame_pending: Cell::new(false),
            clock: Some(clock),
        })
    }

    fn drain_callbacks(&self) {
        loop {
            let task = self
                .shared
                .queue
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .pop_front();
            match task {
                Some(cb) => cb(),
                None => break,
            }
        }
    }

    fn update_frames(&self) {
        self.update_frames_inner(false);
    }

    fn update_frames_inner(&self, modal: bool) {
        let frame = self.shared.frame.lock().unwrap_or_else(|e| e.into_inner()).take();
        if frame.is_none() && self.frame_pending.get() {
            return;
        }
        self.frame_pending.set(false);
        let windows: Vec<Rc<Win32WindowAdapter>> = WINDOWS.with(|list| {
            let mut list = list.borrow_mut();
            list.retain(|w| w.strong_count() > 0);
            list.iter().filter_map(Weak::upgrade).collect()
        });
        let needs = |win: &Win32WindowAdapter| {
            if modal {
                win.needs_modal_frame()
            } else {
                win.needs_frame()
            }
        };
        // Ask for the next compositor tick before rendering this one, so the clock thread waits
        // for it while this frame renders. Asking only after the present made every frame
        // interval one period plus the render time, and a frame that rendered for just over a
        // period waited for a second tick (half rate) instead of presenting late by a little.
        if frame.is_some() && windows.iter().any(|win| needs(win)) {
            self.request_compositor_frame();
        }
        if let Some(now) = frame {
            for win in &windows {
                if needs(win) {
                    let active: Vec<Rc<dyn FrameDriver>> = {
                        let mut drivers = win.drivers.borrow_mut();
                        drivers.retain(|d| d.strong_count() > 0);
                        drivers.iter().filter_map(Weak::upgrade).collect()
                    };
                    for driver in active {
                        if driver.is_running() {
                            driver.advance_frame(now);
                        }
                    }
                    if win.is_visible() {
                        if let Err(err) = win.present() {
                            if let Some(on_error) = win.on_error.borrow().as_ref() {
                                on_error(err);
                            }
                        }
                    }
                }
            }
        }
        if !self.frame_pending.get() && windows.iter().any(|win| needs(win)) {
            self.request_compositor_frame();
        }
    }

    /// Queue one compositor tick. A request already in the channel counts as pending.
    fn request_compositor_frame(&self) {
        if let Some(clock) = &self.clock {
            let pending = !matches!(clock.try_send(()), Err(mpsc::TrySendError::Disconnected(_)));
            self.frame_pending.set(pending);
        }
    }
}

impl Drop for Win32Platform {
    fn drop(&mut self) {
        self.shared.wake_hwnd.store(0, Ordering::Release);
        // Closing the channel ends the clock thread on its own; it owns nothing that needs it
        // joined. Never join here: Slint keeps the platform in a thread-local, so this runs from
        // the main thread's TLS destructors at process exit, after Windows has already killed every
        // other thread. Joining a killed thread panics ("threads should not terminate
        // unexpectedly"), and a panic in a TLS destructor aborts the process.
        self.clock.take();
        if !self.wake_hwnd.is_null() {
            unsafe { DestroyWindow(self.wake_hwnd) };
        }
    }
}

impl Platform for Win32Platform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        let adapter = Win32WindowAdapter::new(self.hinstance, Arc::clone(&self.shared))
            .map_err(|err| PlatformError::Other(format!("{err:#}")))?;
        WINDOWS.with(|list| list.borrow_mut().push(Rc::downgrade(&adapter)));
        Ok(adapter)
    }

    fn run_event_loop(&self) -> Result<(), PlatformError> {
        struct PlatformGuard(*const Win32Platform);
        impl Drop for PlatformGuard {
            fn drop(&mut self) {
                ACTIVE_PLATFORM.set(self.0);
            }
        }
        let _platform_guard = PlatformGuard(ACTIVE_PLATFORM.replace(self as *const Self));
        self.shared.quit.store(false, Ordering::Release);
        loop {
            self.drain_callbacks();
            if self.shared.quit.load(Ordering::Acquire) {
                break;
            }

            slint::platform::update_timers_and_animations();
            self.update_frames();

            let mut msg: MSG = unsafe { mem::zeroed() };
            let mut got_quit = false;
            while unsafe { PeekMessageW(&mut msg, ptr::null_mut(), 0, 0, PM_REMOVE) } != 0 {
                if msg.message == WM_QUIT {
                    got_quit = true;
                    break;
                }
                unsafe {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                if self.shared.quit.load(Ordering::Acquire) {
                    break;
                }
            }
            if got_quit || self.shared.quit.load(Ordering::Acquire) {
                break;
            }

            self.drain_callbacks();
            if self.shared.quit.load(Ordering::Acquire) {
                break;
            }
            slint::platform::update_timers_and_animations();
            self.update_frames();

            let has_queued = !self
                .shared
                .queue
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty();
            if has_queued {
                continue;
            }

            let timeout_ms = match slint::platform::duration_until_next_timer_update() {
                Some(dur) => dur.as_nanos().div_ceil(1_000_000).min(u32::MAX as u128 - 1) as u32,
                None => u32::MAX, // INFINITE
            };
            unsafe {
                MsgWaitForMultipleObjectsEx(
                    0,
                    ptr::null(),
                    timeout_ms,
                    QS_ALLINPUT,
                    MWMO_INPUTAVAILABLE,
                );
            }
        }
        Ok(())
    }

    fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
        Some(Box::new(Win32EventLoopProxy {
            shared: Arc::clone(&self.shared),
        }))
    }

    fn set_clipboard_text(&self, text: &str, clipboard: Clipboard) {
        if clipboard == Clipboard::DefaultClipboard {
            write_win32_clipboard(text);
        }
    }

    fn clipboard_text(&self, clipboard: Clipboard) -> Option<String> {
        if clipboard == Clipboard::DefaultClipboard {
            read_win32_clipboard()
        } else {
            None
        }
    }

    fn open_url(&self, url: &str) -> Result<(), PlatformError> {
        let verb = wide("open");
        let target = wide(url);
        let res = unsafe {
            ShellExecuteW(
                ptr::null_mut(),
                verb.as_ptr(),
                target.as_ptr(),
                ptr::null(),
                ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        if (res as isize) <= 32 {
            return Err(PlatformError::Other(format!("ShellExecuteW failed for {url}")));
        }
        Ok(())
    }

    fn click_interval(&self) -> Duration {
        Duration::from_millis(500)
    }
}

type ErrorHandler = Box<dyn Fn(anyhow::Error)>;
type ThemeChangeHandler = Box<dyn Fn()>;

struct Win32WindowAdapter {
    window: Window,
    renderer: SoftwareRenderer,
    hwnd: HWND,
    hinstance: HINSTANCE,
    shared: Arc<EventLoopShared>,
    size: Cell<PhysicalSize>,
    scale: Cell<f32>,
    redraw_needed: Cell<bool>,
    drivers: RefCell<Vec<Weak<dyn FrameDriver>>>,
    ui: RefCell<slint::Weak<ShelfWindow>>,
    /// Last cursor Slint requested through `WindowAdapterInternal::set_mouse_cursor`.
    cursor: Cell<PCWSTR>,
    /// Caret rectangle of the focused text input, in logical window coordinates.
    ime_caret: Cell<Option<(LogicalPosition, LogicalSize)>>,
    ime_composing: Cell<bool>,
    tracking_mouse: Cell<bool>,
    mouse_buttons_down: Cell<u8>,
    high_surrogate: Cell<u16>,
    pressed_modifiers: Cell<u8>,
    surface: RefCell<Option<LayeredSurface>>,
    on_error: RefCell<Option<ErrorHandler>>,
    on_system_theme_changed: RefCell<Option<ThemeChangeHandler>>,
    on_display_change: RefCell<Option<Box<dyn Fn()>>>,
    display_change_queued: Cell<bool>,
    /// Screen bounds (physical) the next frame moves and resizes the window to, in the same
    /// `UpdateLayeredWindowIndirect` call (see [`NotchSurface::set_bounds`]).
    pending_bounds: Cell<Option<Rect>>,
}

impl Win32WindowAdapter {
    fn new(hinstance: HINSTANCE, shared: Arc<EventLoopShared>) -> anyhow::Result<Rc<Self>> {
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
                shelf_class_name().as_ptr(),
                wide("Slipstream Shelf").as_ptr(),
                WS_POPUP,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                992,
                238,
                ptr::null_mut(),
                ptr::null_mut(),
                hinstance,
                ptr::null(),
            )
        };
        if hwnd.is_null() {
            return Err(std::io::Error::last_os_error()).context("CreateWindowExW (shelf window)");
        }
        // No input context until Slint enables one for a focused text input.
        unsafe { ImmAssociateContextEx(hwnd, ptr::null_mut(), 0) };
        let dpi = unsafe { GetDpiForWindow(hwnd) };
        let scale = if dpi > 0 { dpi as f32 / 96.0 } else { 1.0 };
        let mut rect = RECT::default();
        unsafe { GetClientRect(hwnd, &mut rect) };
        let width = (rect.right - rect.left).max(1) as u32;
        let height = (rect.bottom - rect.top).max(1) as u32;

        let adapter = Rc::new_cyclic(|weak| Self {
            window: Window::new(weak.clone() as Weak<dyn WindowAdapter>),
            renderer: SoftwareRenderer::new_with_repaint_buffer_type(RepaintBufferType::ReusedBuffer),
            hwnd,
            hinstance,
            shared,
            size: Cell::new(PhysicalSize::new(width, height)),
            scale: Cell::new(scale),
            redraw_needed: Cell::new(true),
            drivers: RefCell::new(Vec::new()),
            ui: RefCell::new(slint::Weak::default()),
            cursor: Cell::new(IDC_ARROW),
            ime_caret: Cell::new(None),
            ime_composing: Cell::new(false),
            tracking_mouse: Cell::new(false),
            mouse_buttons_down: Cell::new(0),
            high_surrogate: Cell::new(0),
            pressed_modifiers: Cell::new(0),
            surface: RefCell::new(None),
            on_error: RefCell::new(None),
            on_system_theme_changed: RefCell::new(None),
            on_display_change: RefCell::new(None),
            display_change_queued: Cell::new(false),
            pending_bounds: Cell::new(None),
        });
        adapter
            .window
            .dispatch_event(WindowEvent::ScaleFactorChanged {
                scale_factor: scale,
            });
        adapter.window.dispatch_event(WindowEvent::Resized {
            size: PhysicalSize::new(width, height).to_logical(scale),
        });
        Ok(adapter)
    }

    fn is_visible(&self) -> bool {
        unsafe { IsWindowVisible(self.hwnd) != 0 }
    }

    /// Show the shelf at the top of the topmost band without activating it.
    fn raise(&self) {
        unsafe {
            SetWindowPos(
                self.hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_SHOWWINDOW | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
            );
        }
    }

    fn add_driver(&self, driver: Weak<dyn FrameDriver>) {
        let mut drivers = self.drivers.borrow_mut();
        drivers.retain(|d| d.strong_count() > 0);
        drivers.push(driver);
    }

    fn has_running_driver(&self) -> bool {
        self.drivers
            .borrow()
            .iter()
            .any(|d| d.upgrade().is_some_and(|d| d.is_running()))
    }

    fn needs_frame(&self) -> bool {
        self.is_visible()
            && (self.redraw_needed.get()
                || self.window.has_active_animations()
                || self.has_running_driver())
    }

    fn needs_modal_frame(&self) -> bool {
        self.is_visible() && (self.redraw_needed.get() || self.has_running_driver())
    }

    fn sync_dpi(&self) -> f32 {
        let dpi = unsafe { GetDpiForWindow(self.hwnd) };
        if dpi > 0 {
            let new_scale = dpi as f32 / 96.0;
            if (new_scale - self.scale.get()).abs() > f32::EPSILON {
                self.scale.set(new_scale);
                self.window
                    .dispatch_event(WindowEvent::ScaleFactorChanged {
                        scale_factor: new_scale,
                    });
                self.position_ime();
            }
        }
        self.scale.get()
    }

    fn notify_display_change(&self) {
        if self.display_change_queued.replace(true) {
            return;
        }
        let hwnd = self.hwnd as isize;
        self.shared
            .queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back(Box::new(move || {
                if let Some(win) = find_window(hwnd as HWND) {
                    win.display_change_queued.set(false);
                    if let Some(cb) = win.on_display_change.borrow().as_ref() {
                        cb();
                    }
                }
            }));
        self.shared.wake();
    }

    fn sync_client_geometry(&self) -> PhysicalSize {
        let scale = self.sync_dpi();
        let mut rect = RECT::default();
        unsafe { GetClientRect(self.hwnd, &mut rect) };
        let width = (rect.right - rect.left).max(0) as u32;
        let height = (rect.bottom - rect.top).max(0) as u32;
        let current = PhysicalSize::new(width, height);
        if width > 0 && height > 0 && current != self.size.get() {
            self.size.set(current);
            self.window.dispatch_event(WindowEvent::Resized {
                size: current.to_logical(scale),
            });
        }
        self.size.get()
    }

    fn present(&self) -> anyhow::Result<()> {
        let _trace = crate::perf::FrameTrace::begin(self.hwnd as isize);
        // A pending move/resize: Slint already has the new size; the window takes it, its new
        // origin and the new frame in one UpdateLayeredWindowIndirect below.
        let pending = self.pending_bounds.take();
        let phys = match pending {
            Some(bounds) => {
                let scale = self.sync_dpi();
                let phys = PhysicalSize::new(bounds.width, bounds.height);
                if phys != self.size.get() {
                    self.size.set(phys);
                    self.window.dispatch_event(WindowEvent::Resized {
                        size: phys.to_logical(scale),
                    });
                }
                phys
            }
            None => self.sync_client_geometry(),
        };
        if phys.width == 0 || phys.height == 0 {
            return Ok(());
        }
        let Ok(mut slot) = self.surface.try_borrow_mut() else {
            return Ok(());
        };
        if slot.is_none() {
            let handle = ShelfWindowHandle::from_window(&self.window.window_handle())?;
            *slot = Some(LayeredSurface::new(&handle)?);
        }
        let Some(surface) = slot.as_mut() else {
            return Ok(());
        };
        self.redraw_needed.set(false);
        let width = phys.width as usize;
        let origin = pending.map(|bounds| cloudwind_platform::Point {
            x: bounds.x,
            y: bounds.y,
        });
        let presented = surface.present_premultiplied_bgra_at(
            origin,
            Size {
                width: phys.width,
                height: phys.height,
            },
            |bytes, fresh| {
                if fresh {
                    self.renderer.set_repaint_buffer_type(RepaintBufferType::NewBuffer);
                }
                // Safety: `PremultipliedBgra` is #[repr(C)] with 4 u8 fields, align 1, size 4,
                // and `bytes.len() == width * height * 4`.
                let pixels = unsafe {
                    slice::from_raw_parts_mut(
                        bytes.as_mut_ptr().cast::<PremultipliedBgra>(),
                        bytes.len() / 4,
                    )
                };
                let dirty = self.renderer.render(pixels, width);
                if fresh {
                    self.renderer.set_repaint_buffer_type(RepaintBufferType::ReusedBuffer);
                }
                let origin = dirty.bounding_box_origin();
                let size = dirty.bounding_box_size();
                Rect::new(origin.x, origin.y, size.width, size.height)
            },
        );
        if let (Err(_), Some(bounds)) = (&presented, pending) {
            // Still land on the requested bounds; the next frame repaints in place.
            self.move_to(bounds);
        }
        presented?;
        Ok(())
    }

    fn move_to(&self, bounds: Rect) {
        unsafe {
            SetWindowPos(
                self.hwnd,
                ptr::null_mut(),
                bounds.x,
                bounds.y,
                bounds.width as i32,
                bounds.height as i32,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    /// Move and resize to `bounds` (physical screen px). While visible the change is deferred to
    /// the next frame, which applies it atomically with the new pixels.
    fn set_bounds(&self, bounds: Rect) {
        if bounds.width == 0 || bounds.height == 0 {
            return;
        }
        let phys = PhysicalSize::new(bounds.width, bounds.height);
        if self.is_visible() {
            self.pending_bounds.set(Some(bounds));
        } else {
            self.pending_bounds.set(None);
            self.move_to(bounds);
        }
        if phys != self.size.get() {
            self.size.set(phys);
            self.window.dispatch_event(WindowEvent::Resized {
                size: phys.to_logical(self.scale.get()),
            });
        }
        self.request_redraw();
    }

    fn logical_pos(&self, x: i32, y: i32) -> LogicalPosition {
        let scale = self.scale.get();
        LogicalPosition::new(x as f32 / scale, y as f32 / scale)
    }

    fn apply_cursor(&self) {
        unsafe { SetCursor(LoadCursorW(ptr::null_mut(), self.cursor.get())) };
    }

    /// Whether the pointer is currently over this HWND's client area, so a cursor change from
    /// Slint may be shown immediately instead of waiting for the next `WM_SETCURSOR`.
    fn pointer_inside(&self) -> bool {
        let mut point = POINT::default();
        if unsafe { GetCursorPos(&mut point) } == 0 {
            return false;
        }
        unsafe { WindowFromPoint(point) == self.hwnd || GetCapture() == self.hwnd }
    }

    fn with_ime_context(&self, f: impl FnOnce(HIMC)) {
        let himc = unsafe { ImmGetContext(self.hwnd) };
        if !himc.is_null() {
            f(himc);
            unsafe { ImmReleaseContext(self.hwnd, himc) };
        }
    }

    /// Keep the IME candidate list next to the search caret instead of the window origin.
    fn position_ime(&self) {
        let Some((origin, size)) = self.ime_caret.get() else {
            return;
        };
        let scale = self.scale.get();
        let left = (origin.x * scale).round() as i32;
        let top = (origin.y * scale).round() as i32;
        let right = left + (size.width * scale).round().max(1.0) as i32;
        let bottom = top + (size.height * scale).round().max(1.0) as i32;
        self.with_ime_context(|himc| unsafe {
            let composition = COMPOSITIONFORM {
                dwStyle: CFS_POINT,
                ptCurrentPos: POINT { x: left, y: top },
                rcArea: RECT::default(),
            };
            ImmSetCompositionWindow(himc, &composition);
            let candidate = CANDIDATEFORM {
                dwIndex: 0,
                dwStyle: CFS_EXCLUDE,
                ptCurrentPos: POINT { x: left, y: bottom },
                rcArea: RECT {
                    left,
                    top,
                    right,
                    bottom,
                },
            };
            ImmSetCandidateWindow(himc, &candidate);
        });
    }

    fn ime_string(&self, himc: HIMC, kind: IME_COMPOSITION_STRING) -> Option<Vec<u16>> {
        let bytes = unsafe { ImmGetCompositionStringW(himc, kind, ptr::null_mut(), 0) };
        if bytes < 0 {
            return None;
        }
        let mut units = vec![0u16; bytes as usize / 2];
        if !units.is_empty() {
            let read = unsafe {
                ImmGetCompositionStringW(himc, kind, units.as_mut_ptr().cast(), bytes as u32)
            };
            if read < 0 {
                return None;
            }
            units.truncate(read as usize / 2);
        }
        Some(units)
    }

    fn dispatch_ime(&self, event: InternalKeyEvent) {
        self.window.dispatch_event(WindowEvent::internal(event));
    }

    /// Inline composition: Slint draws the pre-edit text in the focused `TextInput`, and the
    /// committed result replaces it. Returning without `DefWindowProc` avoids duplicate
    /// `WM_IME_CHAR` messages for the same result string.
    fn handle_ime_composition(&self, lparam: LPARAM) {
        let flags = lparam as u32;
        let mut result = None;
        let mut preedit = None;
        self.with_ime_context(|himc| {
            if flags & GCS_RESULTSTR != 0 {
                result = self.ime_string(himc, GCS_RESULTSTR);
            }
            if flags & GCS_COMPSTR != 0 {
                let cursor = if flags & GCS_CURSORPOS != 0 {
                    unsafe { ImmGetCompositionStringW(himc, GCS_CURSORPOS, ptr::null_mut(), 0) }
                } else {
                    -1
                };
                preedit = self.ime_string(himc, GCS_COMPSTR).map(|units| (units, cursor));
            }
        });
        if let Some(units) = result {
            let mut key_event = i_slint_core::input::KeyEvent::default();
            key_event.text = String::from_utf16_lossy(&units).into();
            self.ime_composing.set(false);
            self.dispatch_ime(InternalKeyEvent {
                event_type: KeyEventType::CommitComposition,
                key_event,
                ..Default::default()
            });
        }
        if let Some((units, cursor)) = preedit {
            let text = String::from_utf16_lossy(&units);
            let caret = if cursor < 0 {
                text.len()
            } else {
                String::from_utf16_lossy(&units[..(cursor as usize).min(units.len())]).len()
            } as i32;
            self.ime_composing.set(!text.is_empty());
            self.dispatch_ime(InternalKeyEvent {
                event_type: KeyEventType::UpdateComposition,
                preedit_text: text.into(),
                preedit_selection: Some(caret..caret),
                ..Default::default()
            });
        }
    }

    fn end_ime_composition(&self) {
        if self.ime_composing.replace(false) {
            self.dispatch_ime(InternalKeyEvent {
                event_type: KeyEventType::UpdateComposition,
                ..Default::default()
            });
        }
    }

    fn set_modifier(&self, bit: u8, key: Key, down: bool) {
        let prev = self.pressed_modifiers.get();
        if down {
            self.pressed_modifiers.set(prev | bit);
            if prev & bit == 0 {
                self.window.dispatch_event(WindowEvent::KeyPressed {
                    text: key.into(),
                });
            }
        } else {
            self.pressed_modifiers.set(prev & !bit);
            if prev & bit != 0 {
                self.window.dispatch_event(WindowEvent::KeyReleased {
                    text: key.into(),
                });
            }
        }
    }

    fn release_all_modifiers(&self) {
        for (bit, key) in [
            (MOD_SHIFT_L, Key::Shift),
            (MOD_SHIFT_R, Key::ShiftR),
            (MOD_CTRL_L, Key::Control),
            (MOD_CTRL_R, Key::ControlR),
            (MOD_ALT_L, Key::Alt),
            (MOD_ALT_GR, Key::AltGr),
            (MOD_META_L, Key::Meta),
            (MOD_META_R, Key::MetaR),
        ] {
            self.set_modifier(bit, key, false);
        }
    }

    /// Reconcile tracked modifier state (and Slint's internal modifier flags) against the OS
    /// keyboard state so missed keyups, global hotkeys, or Alt/Shift side mismatches never leave
    /// Shift stuck (which turns plain clicks into range selections) or Alt/Ctrl desynced (which
    /// breaks Ctrl+Arrow / Ctrl+Backspace / Ctrl+A/C/V/X/Z/Y).
    fn sync_modifiers_from_os(&self) {
        for (vk, bit, key) in [
            (VK_LSHIFT, MOD_SHIFT_L, Key::Shift),
            (VK_RSHIFT, MOD_SHIFT_R, Key::ShiftR),
            (VK_LCONTROL, MOD_CTRL_L, Key::Control),
            (VK_RCONTROL, MOD_CTRL_R, Key::ControlR),
            (VK_LMENU, MOD_ALT_L, Key::Alt),
            (VK_RMENU, MOD_ALT_GR, Key::AltGr),
            (VK_LWIN, MOD_META_L, Key::Meta),
            (VK_RWIN, MOD_META_R, Key::MetaR),
        ] {
            let down = (unsafe { GetKeyState(i32::from(vk)) } as u16 & 0x8000) != 0;
            self.set_modifier(bit, key, down);
        }
    }

    /// Reconcile Shift and Ctrl against the mouse message's own `wparam` (`MK_SHIFT`/`MK_CONTROL`)
    /// so a plain mouse click inside a `TextInput` can never inherit a stale Shift modifier and
    /// accidentally select from the previous caret position.
    fn sync_mouse_modifiers(&self, wparam: WPARAM) {
        let shift_down = (wparam & MK_SHIFT_FLAG) != 0;
        let ctrl_down = (wparam & MK_CONTROL_FLAG) != 0;
        if !shift_down {
            self.set_modifier(MOD_SHIFT_L, Key::Shift, false);
            self.set_modifier(MOD_SHIFT_R, Key::ShiftR, false);
        } else if (self.pressed_modifiers.get() & (MOD_SHIFT_L | MOD_SHIFT_R)) == 0 {
            self.set_modifier(MOD_SHIFT_L, Key::Shift, true);
        }
        if !ctrl_down {
            self.set_modifier(MOD_CTRL_L, Key::Control, false);
            self.set_modifier(MOD_CTRL_R, Key::ControlR, false);
        } else if (self.pressed_modifiers.get() & (MOD_CTRL_L | MOD_CTRL_R)) == 0 {
            self.set_modifier(MOD_CTRL_L, Key::Control, true);
        }
    }

    fn handle_key(&self, wparam: WPARAM, lparam: LPARAM, down: bool) {
        let vk = wparam as u16;
        let scancode = ((lparam >> 16) & 0xFF) as u32;
        let extended = (lparam & (1 << 24)) != 0;
        let repeated = down && (lparam & (1 << 30)) != 0;

        match vk {
            VK_SHIFT => {
                let exact = unsafe { MapVirtualKeyW(scancode, MAPVK_VSC_TO_VK_EX) } as u16;
                if exact == VK_RSHIFT {
                    self.set_modifier(MOD_SHIFT_R, Key::ShiftR, down);
                } else {
                    self.set_modifier(MOD_SHIFT_L, Key::Shift, down);
                }
                if !down && scancode != 0 {
                    if (unsafe { GetKeyState(i32::from(VK_LSHIFT)) } as u16 & 0x8000) == 0 {
                        self.set_modifier(MOD_SHIFT_L, Key::Shift, false);
                    }
                    if (unsafe { GetKeyState(i32::from(VK_RSHIFT)) } as u16 & 0x8000) == 0 {
                        self.set_modifier(MOD_SHIFT_R, Key::ShiftR, false);
                    }
                }
                return;
            }
            VK_CONTROL => {
                if extended {
                    self.set_modifier(MOD_CTRL_R, Key::ControlR, down);
                } else {
                    self.set_modifier(MOD_CTRL_L, Key::Control, down);
                }
                if !down && scancode != 0 {
                    if (unsafe { GetKeyState(i32::from(VK_LCONTROL)) } as u16 & 0x8000) == 0 {
                        self.set_modifier(MOD_CTRL_L, Key::Control, false);
                    }
                    if (unsafe { GetKeyState(i32::from(VK_RCONTROL)) } as u16 & 0x8000) == 0 {
                        self.set_modifier(MOD_CTRL_R, Key::ControlR, false);
                    }
                }
                return;
            }
            VK_MENU => {
                if extended {
                    self.set_modifier(MOD_ALT_GR, Key::AltGr, down);
                } else {
                    self.set_modifier(MOD_ALT_L, Key::Alt, down);
                }
                if !down && scancode != 0 {
                    if (unsafe { GetKeyState(i32::from(VK_LMENU)) } as u16 & 0x8000) == 0 {
                        self.set_modifier(MOD_ALT_L, Key::Alt, false);
                    }
                    if (unsafe { GetKeyState(i32::from(VK_RMENU)) } as u16 & 0x8000) == 0 {
                        self.set_modifier(MOD_ALT_GR, Key::AltGr, false);
                    }
                }
                return;
            }
            VK_LWIN => {
                self.set_modifier(MOD_META_L, Key::Meta, down);
                return;
            }
            VK_RWIN => {
                self.set_modifier(MOD_META_R, Key::MetaR, down);
                return;
            }
            _ => {}
        }

        // For real hardware key events (non-zero scancode), reconcile modifiers with Windows before
        // dispatching so Ctrl+Arrow, Ctrl+Backspace, Shift+Arrow, and Ctrl+A/C/V/X/Z/Y always see
        // the true live modifier state even after global hotkeys or focus transitions.
        if down && scancode != 0 {
            self.sync_modifiers_from_os();
        }

        if let Some(key) = map_special_vk(vk) {
            let text: SharedString = key.into();
            let event = if !down {
                WindowEvent::KeyReleased { text }
            } else if repeated {
                WindowEvent::KeyPressRepeated { text }
            } else {
                WindowEvent::KeyPressed { text }
            };
            self.window.dispatch_event(event);
            return;
        }

        // Shortcuts with Ctrl or Alt (without AltGr) do not produce printable WM_CHAR values.
        let modifiers = self.pressed_modifiers.get();
        let ctrl = modifiers & (MOD_CTRL_L | MOD_CTRL_R) != 0;
        let alt = modifiers & (MOD_ALT_L | MOD_ALT_GR) != 0;
        let altgr = ctrl && alt;
        if (ctrl || alt) && !altgr {
            let mapped = unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_CHAR) } & 0xFFFF;
            if let Some(ch) = char::from_u32(mapped) {
                if !ch.is_control() {
                    let shift = modifiers & (MOD_SHIFT_L | MOD_SHIFT_R) != 0;
                    let text: SharedString = if shift {
                        ch.to_uppercase().to_string().into()
                    } else {
                        ch.to_lowercase().to_string().into()
                    };
                    let event = if !down {
                        WindowEvent::KeyReleased { text }
                    } else if repeated {
                        WindowEvent::KeyPressRepeated { text }
                    } else {
                        WindowEvent::KeyPressed { text }
                    };
                    self.window.dispatch_event(event);
                }
            }
        }
    }

    fn handle_char(&self, wparam: WPARAM, lparam: LPARAM) {
        let unit = (wparam & 0xFFFF) as u16;
        if (0xD800..=0xDBFF).contains(&unit) {
            self.high_surrogate.set(unit);
            return;
        }
        let ch = if (0xDC00..=0xDFFF).contains(&unit) {
            let high = self.high_surrogate.replace(0);
            if high == 0 {
                return;
            }
            let codepoint =
                0x10000 + (((u32::from(high) - 0xD800) << 10) | (u32::from(unit) - 0xDC00));
            match char::from_u32(codepoint) {
                Some(c) => c,
                None => return,
            }
        } else {
            self.high_surrogate.set(0);
            match char::from_u32(u32::from(unit)) {
                Some(c) => c,
                None => return,
            }
        };
        if ch.is_control() {
            return;
        }
        let repeated = (lparam & (1 << 30)) != 0;
        let text: SharedString = ch.to_string().into();
        if repeated {
            self.window
                .dispatch_event(WindowEvent::KeyPressRepeated { text: text.clone() });
        } else {
            self.window
                .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        }
        self.window.dispatch_event(WindowEvent::KeyReleased { text });
    }
}

impl Drop for Win32WindowAdapter {
    fn drop(&mut self) {
        self.surface.borrow_mut().take();
        if !self.hwnd.is_null() {
            unsafe { DestroyWindow(self.hwnd) };
        }
    }
}

impl WindowAdapter for Win32WindowAdapter {
    fn window(&self) -> &Window {
        &self.window
    }

    fn set_visible(&self, visible: bool) -> Result<(), PlatformError> {
        if visible {
            self.present().map_err(|err| PlatformError::Other(format!("{err:#}")))?;
        }
        if visible {
            // Showing must also raise. `WS_EX_TOPMOST` only puts the shelf in the topmost band;
            // any always-on-top window shown since (another app, an overlay, a shell surface)
            // stays above it unless the shelf moves to the top of that band.
            self.raise();
        } else if unsafe { GetForegroundWindow() } == self.hwnd {
            // Let Windows pick the next active window when the shelf owns focus.
            unsafe { ShowWindow(self.hwnd, SW_HIDE) };
        } else {
            // The shelf may have opened in drag mode or lost focus during its closing animation.
            unsafe {
                SetWindowPos(
                    self.hwnd,
                    ptr::null_mut(),
                    0,
                    0,
                    0,
                    0,
                    SWP_HIDEWINDOW | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER,
                );
            }
        }
        Ok(())
    }

    fn position(&self) -> Option<PhysicalPosition> {
        let mut rect = RECT::default();
        if unsafe { GetWindowRect(self.hwnd, &mut rect) } != 0 {
            Some(PhysicalPosition::new(rect.left, rect.top))
        } else {
            None
        }
    }

    fn set_position(&self, position: WindowPosition) {
        let phys = position.to_physical(self.scale.get());
        unsafe {
            SetWindowPos(
                self.hwnd,
                ptr::null_mut(),
                phys.x,
                phys.y,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    fn set_size(&self, size: WindowSize) {
        let phys = size.to_physical(self.scale.get());
        if phys.width == 0 || phys.height == 0 {
            return;
        }
        self.size.set(phys);
        unsafe {
            SetWindowPos(
                self.hwnd,
                ptr::null_mut(),
                0,
                0,
                phys.width as i32,
                phys.height as i32,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        self.window.dispatch_event(WindowEvent::Resized {
            size: phys.to_logical(self.scale.get()),
        });
        self.request_redraw();
    }

    fn size(&self) -> PhysicalSize {
        self.size.get()
    }

    fn request_redraw(&self) {
        if !self.redraw_needed.replace(true) {
            self.shared.wake();
        }
    }

    fn renderer(&self) -> &dyn slint::platform::Renderer {
        &self.renderer
    }

    fn update_window_properties(&self, properties: slint::platform::WindowProperties<'_>) {
        let title = wide(&properties.title());
        unsafe { SetWindowTextW(self.hwnd, title.as_ptr()) };
    }

    fn window_handle_06(&self) -> Result<WindowHandle<'_>, HandleError> {
        let hwnd = NonZeroIsize::new(self.hwnd as isize).ok_or(HandleError::Unavailable)?;
        let mut handle = Win32WindowHandle::new(hwnd);
        handle.hinstance = NonZeroIsize::new(self.hinstance as isize);
        // Safety: `self.hwnd` stays valid for the lifetime of `&self`.
        Ok(unsafe { WindowHandle::borrow_raw(RawWindowHandle::Win32(handle)) })
    }

    fn display_handle_06(&self) -> Result<DisplayHandle<'_>, HandleError> {
        // Safety: Windows display handle has no OS lifetime constraints.
        Ok(unsafe {
            DisplayHandle::borrow_raw(RawDisplayHandle::Windows(WindowsDisplayHandle::new()))
        })
    }

    fn internal(&self, _: InternalToken) -> Option<&dyn WindowAdapterInternal> {
        Some(self)
    }
}

impl WindowAdapterInternal for Win32WindowAdapter {
    fn set_mouse_cursor(&self, cursor: MouseCursorInner) -> MouseCursorHandling {
        let id = match cursor {
            MouseCursorInner::BuiltIn(cursor) => match cursor {
                BuiltInMouseCursor::Pointer => IDC_HAND,
                BuiltInMouseCursor::Text => IDC_IBEAM,
                BuiltInMouseCursor::Help => IDC_HELP,
                BuiltInMouseCursor::Progress => IDC_APPSTARTING,
                BuiltInMouseCursor::Wait => IDC_WAIT,
                BuiltInMouseCursor::Crosshair => IDC_CROSS,
                BuiltInMouseCursor::Move | BuiltInMouseCursor::Grabbing => IDC_SIZEALL,
                BuiltInMouseCursor::NoDrop | BuiltInMouseCursor::NotAllowed => IDC_NO,
                BuiltInMouseCursor::EwResize
                | BuiltInMouseCursor::ColResize
                | BuiltInMouseCursor::EResize
                | BuiltInMouseCursor::WResize => IDC_SIZEWE,
                BuiltInMouseCursor::NsResize
                | BuiltInMouseCursor::RowResize
                | BuiltInMouseCursor::NResize
                | BuiltInMouseCursor::SResize => IDC_SIZENS,
                BuiltInMouseCursor::NeswResize
                | BuiltInMouseCursor::NeResize
                | BuiltInMouseCursor::SwResize => IDC_SIZENESW,
                BuiltInMouseCursor::NwseResize
                | BuiltInMouseCursor::NwResize
                | BuiltInMouseCursor::SeResize => IDC_SIZENWSE,
                _ => IDC_ARROW,
            },
            // The shelf only uses built-in cursors.
            _ => IDC_ARROW,
        };
        if self.cursor.replace(id) != id && self.pointer_inside() {
            self.apply_cursor();
        }
        MouseCursorHandling::Platform
    }

    fn input_method_request(&self, request: InputMethodRequest) {
        match request {
            InputMethodRequest::Enable(props) | InputMethodRequest::Update(props) => {
                if self.ime_caret.get().is_none() {
                    unsafe { ImmAssociateContextEx(self.hwnd, ptr::null_mut(), IACE_DEFAULT) };
                }
                self.ime_caret
                    .set(Some((props.cursor_rect_origin, props.cursor_rect_size)));
                self.position_ime();
            }
            InputMethodRequest::Disable => {
                self.ime_caret.set(None);
                if self.ime_composing.get() {
                    self.with_ime_context(|himc| unsafe {
                        ImmNotifyIME(himc, NI_COMPOSITIONSTR, CPS_CANCEL, 0);
                    });
                    self.end_ime_composition();
                }
                // Detach the input context so keystrokes outside a text field never compose.
                unsafe { ImmAssociateContextEx(self.hwnd, ptr::null_mut(), 0) };
            }
            _ => {}
        }
    }
}

/// Attach a compositor-clocked [`FrameDriver`] to the Win32 layered window for `handle`.
/// Returns `true` when backed by `Win32WindowAdapter` (headless test windows return `false`).
pub(crate) fn register_frame_driver(
    handle: &ShelfWindowHandle,
    driver: Weak<dyn FrameDriver>,
) -> bool {
    let Some(adapter) = handle.hwnd().and_then(|hwnd| find_window(hwnd as HWND)) else {
        return false;
    };
    adapter.add_driver(driver);
    true
}

/// Request a compositor frame for the Win32 layered window owning `handle`.
pub(crate) fn request_frame_for_handle(handle: &ShelfWindowHandle) {
    if let Some(adapter) = handle.hwnd().and_then(|hwnd| find_window(hwnd as HWND)) {
        adapter.request_redraw();
    }
}

/// Present any pending window updates before entering an OLE modal loop.
pub(crate) fn present_before_drag(handle: &ShelfWindowHandle) {
    if let Some(window) = handle.hwnd().and_then(|hwnd| find_window(hwnd as HWND)) {
        if window.is_visible() {
            if let Err(err) = window.present() {
                if let Some(on_error) = window.on_error.borrow().as_ref() {
                    on_error(err);
                }
            }
        }
    }
}

/// Present the initial drag-start frame, arm the compositor clock for any active frame drivers
/// (such as the Quick Send box fade-in), and keep pumping compositor frames while `f` runs an
/// OLE modal loop (`DoDragDrop`).
pub(crate) fn with_modal_frames<R>(handle: &ShelfWindowHandle, f: impl FnOnce() -> R) -> R {
    present_before_drag(handle);
    let platform = ACTIVE_PLATFORM.get();
    if !platform.is_null() {
        // Safety: ACTIVE_PLATFORM is valid while `run_event_loop` is active on this thread.
        unsafe { (*platform).update_frames_inner(true) };
    }
    struct ModalGuard;
    impl Drop for ModalGuard {
        fn drop(&mut self) {
            MODAL_FRAMES_DEPTH.set(MODAL_FRAMES_DEPTH.get().saturating_sub(1));
        }
    }
    MODAL_FRAMES_DEPTH.set(MODAL_FRAMES_DEPTH.get() + 1);
    let _guard = ModalGuard;
    f()
}

unsafe extern "system" fn wake_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_APP_WAKE
        && MODAL_FRAMES_DEPTH.get() > 0
        && !IN_MODAL_FRAME.replace(true)
    {
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                IN_MODAL_FRAME.set(false);
            }
        }
        let _reset = Reset;
        let platform = ACTIVE_PLATFORM.get();
        if !platform.is_null() {
            // Safety: ACTIVE_PLATFORM is valid while `run_event_loop` is active on this thread.
            unsafe { (*platform).update_frames_inner(true) };
        }
        return 0;
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn find_window(hwnd: HWND) -> Option<Rc<Win32WindowAdapter>> {
    WINDOWS.with(|list| {
        list.borrow()
            .iter()
            .filter_map(Weak::upgrade)
            .find(|w| w.hwnd == hwnd)
    })
}

fn shelf_class_name() -> Vec<u16> {
    wide("CloudwindShelfWindowClass")
}

fn wake_class_name() -> Vec<u16> {
    wide("CloudwindShelfWakeClass")
}

fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

fn register_window_classes(hinstance: HINSTANCE) -> anyhow::Result<()> {
    let mut err: Option<std::io::Error> = None;
    REGISTER_CLASSES.call_once(|| {
        let shelf_name = shelf_class_name();
        let shelf_cls = WNDCLASSEXW {
            cbSize: mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(shelf_wnd_proc),
            hInstance: hinstance,
            hCursor: unsafe { LoadCursorW(ptr::null_mut(), IDC_ARROW) },
            lpszClassName: shelf_name.as_ptr(),
            ..unsafe { mem::zeroed() }
        };
        if unsafe { RegisterClassExW(&shelf_cls) } == 0 {
            err = Some(std::io::Error::last_os_error());
            return;
        }
        let wake_name = wake_class_name();
        let wake_cls = WNDCLASSEXW {
            cbSize: mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wake_wnd_proc),
            hInstance: hinstance,
            lpszClassName: wake_name.as_ptr(),
            ..unsafe { mem::zeroed() }
        };
        if unsafe { RegisterClassExW(&wake_cls) } == 0 {
            err = Some(std::io::Error::last_os_error());
        }
    });
    if let Some(e) = err {
        return Err(e).context("RegisterClassExW");
    }
    Ok(())
}

fn wheel_scroll_lines() -> f32 {
    let mut lines: u32 = 3;
    unsafe {
        SystemParametersInfoW(
            SPI_GETWHEELSCROLLLINES,
            0,
            (&raw mut lines).cast(),
            0,
        );
    }
    if lines == u32::MAX {
        3.0
    } else {
        lines.max(1) as f32
    }
}

fn lparam_point(lparam: LPARAM) -> (i32, i32) {
    let x = (lparam & 0xFFFF) as i16 as i32;
    let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
    (x, y)
}

unsafe extern "system" fn shelf_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let Some(win) = find_window(hwnd) else {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };

    match msg {
        WM_SETCURSOR if (lparam & 0xFFFF) as u32 == HTCLIENT => {
            win.apply_cursor();
            return 1;
        }
        WM_MOUSEMOVE => {
            if !win.tracking_mouse.replace(true) {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                unsafe { TrackMouseEvent(&mut tme) };
            }
            let (x, y) = lparam_point(lparam);
            win.window.dispatch_event(WindowEvent::PointerMoved {
                position: win.logical_pos(x, y),
            });
            return 0;
        }
        WM_MOUSELEAVE => {
            win.tracking_mouse.set(false);
            win.window.dispatch_event(WindowEvent::PointerExited);
            return 0;
        }
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN => {
            unsafe { SetCapture(hwnd) };
            win.sync_mouse_modifiers(wparam);
            let (x, y) = lparam_point(lparam);
            let (button, btn_bit) = match msg {
                WM_LBUTTONDOWN => (PointerEventButton::Left, BTN_LEFT),
                WM_RBUTTONDOWN => (PointerEventButton::Right, BTN_RIGHT),
                _ => (PointerEventButton::Middle, BTN_MIDDLE),
            };
            win.mouse_buttons_down
                .set(win.mouse_buttons_down.get() | btn_bit);
            win.window.dispatch_event(WindowEvent::PointerPressed {
                position: win.logical_pos(x, y),
                button,
            });
            return 0;
        }
        WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP => {
            let (x, y) = lparam_point(lparam);
            let (button, btn_bit) = match msg {
                WM_LBUTTONUP => (PointerEventButton::Left, BTN_LEFT),
                WM_RBUTTONUP => (PointerEventButton::Right, BTN_RIGHT),
                _ => (PointerEventButton::Middle, BTN_MIDDLE),
            };
            let remaining = win.mouse_buttons_down.get() & !btn_bit;
            win.mouse_buttons_down.set(remaining);
            if remaining == 0 && unsafe { GetCapture() } == hwnd {
                unsafe { ReleaseCapture() };
            }
            win.window.dispatch_event(WindowEvent::PointerReleased {
                position: win.logical_pos(x, y),
                button,
            });
            return 0;
        }
        WM_CAPTURECHANGED => {
            // OLE DoDragDrop takes capture during drag-out; ShelfController explicitly releases
            // Slint's pointer state after DoDragDrop finishes. Outside of OLE drag, losing capture
            // while a button was down (e.g. IME popup or focus steal) would otherwise leave
            // TextInput's drag-selection flag stuck.
            if MODAL_FRAMES_DEPTH.get() == 0 && win.mouse_buttons_down.replace(0) != 0 {
                win.window.dispatch_event(WindowEvent::PointerExited);
            }
            return 0;
        }
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
            let (sx, sy) = lparam_point(lparam);
            let mut pt = POINT { x: sx, y: sy };
            unsafe { ScreenToClient(hwnd, &mut pt) };
            let raw = ((wparam >> 16) & 0xFFFF) as i16 as f32;
            let notches = raw / WHEEL_DELTA;
            let step = notches * wheel_scroll_lines() * PIXELS_PER_SCROLL_LINE;
            let (delta_x, delta_y) = if msg == WM_MOUSEWHEEL {
                (0.0, step)
            } else {
                (-step, 0.0)
            };
            win.window.dispatch_event(WindowEvent::PointerScrolled {
                position: win.logical_pos(pt.x, pt.y),
                delta_x,
                delta_y,
            });
            return 0;
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            cloudwind_platform::input_trace::mark("key-down", hwnd as usize);
            win.handle_key(wparam, lparam, true);
            // F10 would open the window menu the Shelf doesn't have and swallow the next keys.
            if msg == WM_KEYDOWN || wparam as u16 == VK_F10 {
                return 0;
            }
        }
        WM_KEYUP | WM_SYSKEYUP => {
            win.handle_key(wparam, lparam, false);
            if msg == WM_KEYUP || wparam as u16 == VK_F10 {
                return 0;
            }
        }
        // Alt+key reaches Slint as a key press (e.g. Alt+S for the Paste Stack).
        // The shelf has no menu, so the default mnemonic lookup would only beep.
        WM_SYSCHAR => return 0,
        // Composition is drawn inline by Slint; the IME keeps its own candidate list.
        WM_IME_SETCONTEXT => {
            let lparam = (lparam as u32 & !ISC_SHOWUICOMPOSITIONWINDOW) as LPARAM;
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        }
        WM_IME_STARTCOMPOSITION => {
            win.position_ime();
            return 0;
        }
        WM_IME_COMPOSITION => {
            win.handle_ime_composition(lparam);
            return 0;
        }
        WM_IME_ENDCOMPOSITION => {
            win.end_ime_composition();
            return 0;
        }
        // WM_IME_CHAR only arrives from IMEs that bypass WM_IME_COMPOSITION results. The emoji
        // panel and Unicode input send surrogate pairs through WM_CHAR.
        WM_CHAR | WM_IME_CHAR => {
            cloudwind_platform::input_trace::mark("text-input", hwnd as usize);
            win.handle_char(wparam, lparam);
            return 0;
        }
        WM_SETFOCUS => {
            win.sync_modifiers_from_os();
            win.window
                .dispatch_event(WindowEvent::WindowActiveChanged(true));
            return 0;
        }
        WM_KILLFOCUS => {
            win.high_surrogate.set(0);
            win.end_ime_composition();
            win.release_all_modifiers();
            win.window
                .dispatch_event(WindowEvent::WindowActiveChanged(false));
            return 0;
        }
        WM_DPICHANGED => {
            let dpi = (wparam & 0xFFFF) as u32;
            if dpi > 0 {
                let scale = dpi as f32 / 96.0;
                win.scale.set(scale);
                win.window
                    .dispatch_event(WindowEvent::ScaleFactorChanged {
                        scale_factor: scale,
                    });
                win.position_ime();
                win.notify_display_change();
                win.request_redraw();
            }
            return 0;
        }
        WM_DISPLAYCHANGE => {
            win.notify_display_change();
            return 0;
        }
        WM_SETTINGCHANGE => {
            if is_immersive_color_set(lparam) {
                if let Some(cb) = win.on_system_theme_changed.borrow().as_ref() {
                    cb();
                }
            } else if wparam == SPI_SETWORKAREA as usize || wparam == 0 {
                win.notify_display_change();
            }
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        }
        WM_SIZE => {
            let width = (lparam & 0xFFFF) as u32;
            let height = ((lparam >> 16) & 0xFFFF) as u32;
            if width > 0 && height > 0 {
                let phys = PhysicalSize::new(width, height);
                win.size.set(phys);
                win.window.dispatch_event(WindowEvent::Resized {
                    size: phys.to_logical(win.scale.get()),
                });
                win.request_redraw();
            }
            return 0;
        }
        WM_CLOSE => {
            win.window.dispatch_event(WindowEvent::CloseRequested);
            return 0;
        }
        _ => {}
    }

    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn map_special_vk(vk: u16) -> Option<Key> {
    Some(match vk {
        VK_BACK => Key::Backspace,
        VK_TAB => Key::Tab,
        VK_RETURN => Key::Return,
        VK_ESCAPE => Key::Escape,
        VK_DELETE => Key::Delete,
        VK_LEFT => Key::LeftArrow,
        VK_RIGHT => Key::RightArrow,
        VK_UP => Key::UpArrow,
        VK_DOWN => Key::DownArrow,
        VK_HOME => Key::Home,
        VK_END => Key::End,
        VK_PRIOR => Key::PageUp,
        VK_NEXT => Key::PageDown,
        VK_INSERT => Key::Insert,
        VK_APPS => Key::Menu,
        VK_F1 => Key::F1,
        VK_F2 => Key::F2,
        VK_F3 => Key::F3,
        VK_F4 => Key::F4,
        VK_F5 => Key::F5,
        VK_F6 => Key::F6,
        VK_F7 => Key::F7,
        VK_F8 => Key::F8,
        VK_F9 => Key::F9,
        VK_F10 => Key::F10,
        VK_F11 => Key::F11,
        VK_F12 => Key::F12,
        VK_F13 => Key::F13,
        VK_F14 => Key::F14,
        VK_F15 => Key::F15,
        VK_F16 => Key::F16,
        VK_F17 => Key::F17,
        VK_F18 => Key::F18,
        VK_F19 => Key::F19,
        VK_F20 => Key::F20,
        VK_F21 => Key::F21,
        VK_F22 => Key::F22,
        VK_F23 => Key::F23,
        VK_F24 => Key::F24,
        _ => return None,
    })
}

fn read_win32_clipboard() -> Option<String> {
    unsafe {
        if OpenClipboard(ptr::null_mut()) == 0 {
            return None;
        }
        let result = (|| {
            let handle = GetClipboardData(CF_UNICODETEXT);
            if handle.is_null() {
                return None;
            }
            let ptr = GlobalLock(handle) as *const u16;
            if ptr.is_null() {
                return None;
            }
            let mut len = 0usize;
            while *ptr.add(len) != 0 {
                len += 1;
            }
            let text = String::from_utf16_lossy(slice::from_raw_parts(ptr, len));
            GlobalUnlock(handle);
            Some(text)
        })();
        CloseClipboard();
        result
    }
}

fn write_win32_clipboard(text: &str) {
    let utf16: Vec<u16> = OsStr::new(text).encode_wide().chain(Some(0)).collect();
    let bytes = utf16.len() * mem::size_of::<u16>();
    unsafe {
        if OpenClipboard(ptr::null_mut()) == 0 {
            return;
        }
        if EmptyClipboard() != 0 {
            let mem = GlobalAlloc(GMEM_MOVEABLE, bytes);
            if !mem.is_null() {
                let dst = GlobalLock(mem) as *mut u16;
                if !dst.is_null() {
                    ptr::copy_nonoverlapping(utf16.as_ptr(), dst, utf16.len());
                    GlobalUnlock(mem);
                    if SetClipboardData(CF_UNICODETEXT, mem).is_null() {
                        GlobalFree(mem);
                    }
                } else {
                    GlobalFree(mem);
                }
            }
        }
        CloseClipboard();
    }
}

fn is_immersive_color_set(lparam: LPARAM) -> bool {
    if lparam == 0 {
        return false;
    }
    const TARGET: &[u8] = b"ImmersiveColorSet";
    let ptr = lparam as *const u16;
    for (i, &ch) in TARGET.iter().enumerate() {
        let code = unsafe { *ptr.add(i) };
        if code != u16::from(ch) {
            return false;
        }
    }
    unsafe { *ptr.add(TARGET.len()) == 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The general premultiplied "over" formula the fast path must match.
    fn blend_reference(dst: PremultipliedBgra, color: PremultipliedRgbaColor) -> [u8; 4] {
        let a = (u8::MAX - color.alpha) as u16;
        [
            (dst.blue as u16 * a / 255) as u8 + color.blue,
            (dst.green as u16 * a / 255) as u8 + color.green,
            (dst.red as u16 * a / 255) as u8 + color.red,
            (dst.alpha as u16 + color.alpha as u16 - (dst.alpha as u16 * color.alpha as u16) / 255)
                as u8,
        ]
    }

    #[test]
    fn opaque_blend_fast_path_is_bit_identical() {
        // Every channel is independent, so all destination values x all source values of one
        // channel (with the others varied alongside) covers the whole input space for alpha 255.
        for d in 0..=255u8 {
            for s in 0..=255u8 {
                let dst = PremultipliedBgra { blue: d, green: 255 - d, red: d / 2, alpha: d };
                let color = PremultipliedRgbaColor {
                    red: s,
                    green: 255 - s,
                    blue: s / 3,
                    alpha: 255,
                };
                let mut out = dst;
                out.blend(color);
                assert_eq!([out.blue, out.green, out.red, out.alpha], blend_reference(dst, color));
            }
        }
    }
}

use std::ffi::c_void;

use objc2::{rc::Retained, runtime::AnyObject, MainThreadMarker};
use objc2_app_kit::{
    NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSApplication, NSEvent, NSEventMask,
    NSPopUpMenuWindowLevel, NSScreen, NSView, NSWindow, NSWindowCollectionBehavior, NSWorkspace,
};
use objc2_foundation::{NSArray, NSPoint, NSRect, NSSize};
use raw_window_handle::RawWindowHandle;

use crate::{
    cocoa_point_to_top_down, cocoa_rect_to_top_down, edge_rect, resolve_screen_and_point,
    screen_top_cutout, top_shelf_layout, Edge, EdgeCapabilities, MonitorChoice, PlatformError,
    Point, Rect, Result, ShelfWindowHandle, Size, StyleOpts,
};

mod clipboard;
pub(crate) use clipboard::{clipboard_token, write_peer_clipboard};
mod drag;
mod hotkey;
mod paste_watch;
mod secrets;

pub(crate) use crate::stub::{
    create_hot_zone, create_hover_zone, media_info, open_video, run_video_helper, shell_thumbnail,
    watch_clipboard, ClipGuardInner, HotZoneInner, HoverZoneInner,
};
pub(crate) use paste_watch::{
    current_foreground_target_id, watch_paste_advance, PasteWatchGuardInner,
};
pub use clipboard::{clipboard_change_count, read_clipboard};
pub(crate) use clipboard::{
    foreground_app, set_clipboard_files, set_clipboard_mixed, set_clipboard_secret_mixed,
    set_clipboard_text, write_rich_text,
};
pub(crate) use secrets::{authenticate_secret_access, seal_secret, unseal_secret};
pub use drag::drag_in_progress;
pub(crate) use drag::{register_drop_target, start_drag, DropGuardInner};
pub(crate) use hotkey::register_global_hotkey;
pub(crate) use hotkey::HotkeyGuardInner;

/// "Reduce motion" in System Settings > Accessibility > Display.
pub fn reduce_motion() -> bool {
    NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
}

pub struct Screen {
    pub frame: Rect,
    pub work: Rect,
    pub cutout: Option<Rect>,
    pub edges: EdgeCapabilities,
    pub scale: f32,
}

impl Screen {
    /// Placement bounds and top hardware cutout inset for `edge`.
    ///
    /// Docked top overlays the menu bar from the physical screen top (with a hardware camera
    /// cutout inset on notched MacBooks). Floating top—and all other edges—stay inside the
    /// display's visible frame so a detached panel never covers the menu bar, notch, or Dock.
    pub fn layout(&self, edge: Edge, floating: bool) -> (Rect, u32) {
        if edge == Edge::Top && !floating {
            let overlay = top_shelf_layout(self.frame, self.work, self.cutout);
            (overlay.bounds, overlay.top_inset)
        } else {
            (self.work, 0)
        }
    }
}

fn rect(value: NSRect) -> Rect {
    cocoa_rect_to_top_down(
        value.origin.x,
        value.origin.y,
        value.size.width,
        value.size.height,
    )
}

pub fn pointer() -> Point {
    let point = NSEvent::mouseLocation();
    cocoa_point_to_top_down(point.x, point.y)
}

pub fn screen(mtm: MainThreadMarker, point: Point) -> Option<Screen> {
    screen_and_point(mtm, point).map(|(screen, _)| screen)
}

pub fn screen_and_point(mtm: MainThreadMarker, point: Point) -> Option<(Screen, Point)> {
    let screens = NSScreen::screens(mtm);
    let frames: Vec<Rect> = screens.iter().map(|s| rect(s.frame())).collect();
    let (idx, resolved_point) = resolve_screen_and_point(&frames, point)?;
    let screen = screens.objectAtIndex(idx);
    let frame = frames[idx];
    let work = rect(screen.visibleFrame());
    let backing = screen.backingScaleFactor() as f32;
    let scale = if backing.is_finite() && backing > 0.0 {
        backing
    } else {
        1.0
    };
    use objc2::sel;
    use objc2_foundation::NSObjectProtocol;
    let cutout = if screen.respondsToSelector(sel!(safeAreaInsets)) {
        let safe_top = screen.safeAreaInsets().top;
        let left = screen.auxiliaryTopLeftArea();
        let right = screen.auxiliaryTopRightArea();
        screen_top_cutout(
            frame,
            safe_top,
            (left.origin.x, left.size.width),
            (right.origin.x, right.size.width),
        )
    } else {
        None
    };
    let edges = if work.width == 0 || work.height == 0 {
        EdgeCapabilities::NONE
    } else {
        EdgeCapabilities::ALL
    };
    Some((
        Screen {
            frame,
            work,
            cutout,
            edges,
            scale,
        },
        resolved_point,
    ))
}

fn view(handle: &ShelfWindowHandle) -> Result<&NSView> {
    let RawWindowHandle::AppKit(h) = handle.raw() else {
        return Err(PlatformError::InvalidArgument(
            "expected an AppKit view".into(),
        ));
    };
    MainThreadMarker::new().ok_or(PlatformError::Unsupported("AppKit off main thread"))?;
    // The caller owns the live Slint/winit window on this thread.
    Ok(unsafe { h.ns_view.cast::<NSView>().as_ref() })
}

fn window(handle: &ShelfWindowHandle) -> Result<Retained<NSWindow>> {
    view(handle)?
        .window()
        .ok_or(PlatformError::Unsupported("detached AppKit view"))
}

pub fn primary_top(mtm: MainThreadMarker) -> i32 {
    NSScreen::screens(mtm)
        .firstObject()
        .map_or(0, |s| rect(s.frame()).y)
}

pub fn place(handle: &ShelfWindowHandle, bounds: Rect) -> Result<()> {
    window(handle)?.setFrame_display(
        NSRect::new(
            NSPoint::new(f64::from(bounds.x), -(bounds.bottom() as f64)),
            NSSize::new(f64::from(bounds.width), f64::from(bounds.height)),
        ),
        true,
    );
    Ok(())
}

pub(crate) fn place_top_center(
    handle: &ShelfWindowHandle,
    size: Size,
    monitor: MonitorChoice,
) -> Result<()> {
    let mtm =
        MainThreadMarker::new().ok_or(PlatformError::Unsupported("AppKit off main thread"))?;
    let point = match monitor {
        MonitorChoice::Primary => NSScreen::screens(mtm)
            .firstObject()
            .map_or_else(pointer, |s| {
                let r = rect(s.frame());
                Point { x: r.x, y: r.y }
            }),
        MonitorChoice::UnderCursor => pointer(),
        MonitorChoice::ContainingPoint(point) => point,
    };
    let screen = screen(mtm, point).ok_or(PlatformError::Unsupported("no AppKit screen"))?;
    place(
        handle,
        edge_rect(screen.layout(Edge::Top, false).0, size, 1.0, Edge::Top),
    )
}

pub(crate) fn apply_shelf_window_style(handle: &ShelfWindowHandle, opts: StyleOpts) -> Result<()> {
    let window = window(handle)?;
    window.setHidesOnDeactivate(false);
    window.setHasShadow(false);
    window.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::Transient
            | NSWindowCollectionBehavior::IgnoresCycle,
    );
    if opts.always_on_top {
        // Above NSMainMenuWindowLevel (24) and NSStatusWindowLevel (25) so the top shelf
        // overlays both the menu bar and status items cleanly across all Spaces and fullscreen.
        window.setLevel(NSPopUpMenuWindowLevel);
    }
    Ok(())
}

pub fn order_front(handle: &ShelfWindowHandle) -> Result<()> {
    window(handle)?.orderFrontRegardless();
    Ok(())
}

pub fn focus(handle: &ShelfWindowHandle, mtm: MainThreadMarker) -> Result<()> {
    #[allow(deprecated)]
    NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
    window(handle)?.makeKeyAndOrderFront(None);
    Ok(())
}

pub fn frontmost_pid() -> Option<i32> {
    NSWorkspace::sharedWorkspace()
        .frontmostApplication()
        .map(|app| app.processIdentifier())
}

pub struct PointerMonitor {
    global: Retained<AnyObject>,
    local: Option<Retained<AnyObject>>,
}

impl PointerMonitor {
    pub fn start(_mtm: MainThreadMarker, callback: fn()) -> Result<Self> {
        let mask = NSEventMask::MouseMoved
            | NSEventMask::LeftMouseDown
            | NSEventMask::RightMouseDown
            | NSEventMask::OtherMouseDown
            | NSEventMask::LeftMouseDragged
            | NSEventMask::RightMouseDragged
            | NSEventMask::OtherMouseDragged;
        let global = block2::RcBlock::new(move |_: std::ptr::NonNull<NSEvent>| callback());
        let global = NSEvent::addGlobalMonitorForEventsMatchingMask_handler(mask, &global)
            .ok_or(PlatformError::Unsupported("global pointer monitor"))?;
        let local = block2::RcBlock::new(move |event: std::ptr::NonNull<NSEvent>| {
            callback();
            event.as_ptr()
        });
        let local = unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(mask, &local) };
        Ok(Self { global, local })
    }
}

impl Drop for PointerMonitor {
    fn drop(&mut self) {
        // AppKit monitor tokens are removed exactly once on the registering thread.
        unsafe {
            NSEvent::removeMonitor(&self.global);
            if let Some(local) = &self.local {
                NSEvent::removeMonitor(local);
            }
        }
    }
}

mod paste;
pub(crate) mod selection;
pub use paste::{accessibility_granted, paste_into_previous_app, restore_previous_app};

pub fn mouse_button_down() -> bool {
    NSEvent::pressedMouseButtons() != 0
}

pub(crate) fn system_prefers_light() -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    let appearance = NSApplication::sharedApplication(mtm).effectiveAppearance();
    let (aqua, dark) = unsafe { (NSAppearanceNameAqua, NSAppearanceNameDarkAqua) };
    let names = NSArray::from_slice(&[aqua, dark]);
    appearance
        .bestMatchFromAppearancesWithNames(&names)
        .is_some_and(|matched| &*matched == aqua)
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    static kCGWindowLayer: *const c_void;
    static kCGWindowOwnerPID: *const c_void;
    fn CGWindowListCopyWindowInfo(option: u32, relative_to_window: u32) -> *const c_void;
    fn CGEventSourceKeyState(state_id: i32, key: u16) -> bool;
}

/// Whether Command (⌘) is held alone (without Control or Option), queried globally via
/// `+[NSEvent modifierFlags]` so it works even without window focus or during an OS drag.
pub fn command_modifier_down() -> bool {
    use objc2::{msg_send, ClassType};
    const FLAG_CONTROL: usize = 1 << 18;
    const FLAG_OPTION: usize = 1 << 19;
    const FLAG_COMMAND: usize = 1 << 20;
    let flags: usize = unsafe { msg_send![NSEvent::class(), modifierFlags] };
    (flags & FLAG_COMMAND) != 0 && (flags & (FLAG_CONTROL | FLAG_OPTION)) == 0
}

/// Bitmask of currently pressed digits `1..=9` (bit 0 = '1' .. bit 8 = '9', main row or keypad)
/// sampled from CoreGraphics combined session HID state.
pub fn pressed_digit_mask() -> u16 {
    const K_CG_EVENT_SOURCE_STATE_COMBINED_SESSION: i32 = 0;
    // HIToolbox virtual keycodes for ANSI 1..=9 and Keypad 1..=9.
    const MAIN: [u16; 9] = [18, 19, 20, 21, 23, 22, 26, 28, 25];
    const PAD: [u16; 9] = [83, 84, 85, 86, 87, 88, 89, 91, 92];
    let mut mask = 0u16;
    for i in 0..9 {
        let down = unsafe {
            CGEventSourceKeyState(K_CG_EVENT_SOURCE_STATE_COMBINED_SESSION, MAIN[i])
                || CGEventSourceKeyState(K_CG_EVENT_SOURCE_STATE_COMBINED_SESSION, PAD[i])
        };
        if down {
            mask |= 1 << i;
        }
    }
    mask
}

/// Whether the AppKit window backing `handle` currently has keyboard focus (`isKeyWindow`).
pub fn is_key_window(handle: &ShelfWindowHandle) -> bool {
    use objc2::msg_send;
    window(handle).is_ok_and(|win| unsafe { msg_send![&*win, isKeyWindow] })
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFArrayGetCount(array: *const c_void) -> isize;
    fn CFArrayGetValueAtIndex(array: *const c_void, idx: isize) -> *const c_void;
    fn CFDictionaryGetValue(dict: *const c_void, key: *const c_void) -> *const c_void;
    fn CFNumberGetValue(number: *const c_void, the_type: isize, value_ptr: *mut c_void) -> bool;
    fn CFRelease(value: *const c_void);
}

/// Best-effort check for an open menu-bar dropdown, context menu, or popup menu owned by
/// another process (window layer == `NSPopUpMenuWindowLevel`). Does not require Screen
/// Recording permission; call only while the pointer is in/dwelling in the top hover band.
pub fn menu_open() -> bool {
    const K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY: u32 = 1;
    const K_CF_NUMBER_SINT32_TYPE: isize = 3;
    let my_pid = std::process::id() as i32;
    let menu_layer = NSPopUpMenuWindowLevel as i32;
    unsafe {
        let list = CGWindowListCopyWindowInfo(K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY, 0);
        if list.is_null() {
            return false;
        }
        let mut found = false;
        let count = CFArrayGetCount(list);
        for i in 0..count {
            let dict = CFArrayGetValueAtIndex(list, i);
            if dict.is_null() {
                continue;
            }
            let layer_ref = CFDictionaryGetValue(dict, kCGWindowLayer);
            let pid_ref = CFDictionaryGetValue(dict, kCGWindowOwnerPID);
            if layer_ref.is_null() || pid_ref.is_null() {
                continue;
            }
            let mut layer: i32 = 0;
            let mut pid: i32 = 0;
            if CFNumberGetValue(
                layer_ref,
                K_CF_NUMBER_SINT32_TYPE,
                (&raw mut layer).cast(),
            ) && CFNumberGetValue(pid_ref, K_CF_NUMBER_SINT32_TYPE, (&raw mut pid).cast())
                && pid != my_pid
                && layer == menu_layer
            {
                found = true;
                break;
            }
        }
        CFRelease(list);
        found
    }
}

/// The user's double-click interval (System Settings > Accessibility > Pointer Control).
#[allow(unused_unsafe)]
pub(crate) fn double_click_time() -> std::time::Duration {
    let secs = unsafe { NSEvent::doubleClickInterval() };
    if secs.is_finite() && secs > 0.0 {
        std::time::Duration::from_secs_f64(secs)
    } else {
        std::time::Duration::from_millis(500)
    }
}

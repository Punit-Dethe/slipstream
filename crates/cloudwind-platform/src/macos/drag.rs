use std::cell::{Cell, RefCell};

use objc2::{
    define_class, rc::Retained, runtime::ProtocolObject, AnyThread, DefinedClass, MainThreadMarker,
    MainThreadOnly, Message,
};
use objc2_app_kit::{
    NSDragOperation, NSDraggingContext, NSDraggingItem, NSDraggingSession, NSDraggingSource,
    NSEvent, NSEventType, NSPasteboardItem, NSPasteboardWriting, NSWorkspace,
};
use objc2_foundation::{
    ns_string, NSArray, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString,
};

use crate::{DragOutcome, DragPayload, Image, PlatformError, Result, ShelfWindowHandle};

const OPAQUE_PASTEBOARD_TYPE: &str = "app.slipstream.opaque-drag";

thread_local! {
    static SOURCE: RefCell<Option<Retained<DragSource>>> = const { RefCell::new(None) };
    static SOURCE_OPAQUE: Cell<bool> = const { Cell::new(false) };
}

pub fn drag_in_progress() -> bool {
    SOURCE.with_borrow(|source| source.is_some())
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    struct DragSource;

    unsafe impl NSObjectProtocol for DragSource {}

    unsafe impl NSDraggingSource for DragSource {
        #[unsafe(method(draggingSession:sourceOperationMaskForDraggingContext:))]
        fn operation(&self, _: &NSDraggingSession, context: NSDraggingContext) -> NSDragOperation {
            if SOURCE_OPAQUE.get() {
                // Opaque concealed-secret drags only target Slipstream's own shelf drop zones;
                // external apps never receive plaintext or a drop cursor.
                if context == NSDraggingContext::WithinApplication {
                    NSDragOperation::Copy
                } else {
                    NSDragOperation::None
                }
            } else {
                NSDragOperation::Copy
            }
        }

        #[unsafe(method(draggingSession:endedAtPoint:operation:))]
        fn ended(&self, _: &NSDraggingSession, _: NSPoint, _: NSDragOperation) {
            let _keep_alive = self.retain();
            SOURCE_OPAQUE.set(false);
            SOURCE.with_borrow_mut(Option::take);
        }
    }
);

pub(crate) fn start_drag(
    handle: &ShelfWindowHandle,
    payload: DragPayload,
    _: Option<Image>,
) -> Result<DragOutcome> {
    let mtm =
        MainThreadMarker::new().ok_or(PlatformError::Unsupported("AppKit off main thread"))?;
    let view = super::view(handle)?;
    let window = super::window(handle)?;
    let Some(event) = window.currentEvent().filter(|event| {
        matches!(
            event.r#type(),
            NSEventType::LeftMouseDown | NSEventType::LeftMouseDragged
        ) && NSEvent::pressedMouseButtons() & 1 != 0
    }) else {
        return Ok(DragOutcome::Cancelled);
    };
    if drag_in_progress() {
        return Ok(DragOutcome::Cancelled);
    }
    let (pb_items, opaque) = match payload {
        DragPayload::Files(files) => (super::clipboard::items(None, &files, false)?, false),
        DragPayload::Text(text) => (super::clipboard::items(Some(&text), &[], false)?, false),
        DragPayload::Mixed { files, text } => {
            (super::clipboard::items(Some(&text), &files, false)?, false)
        }
        DragPayload::Opaque(token) => {
            let item = NSPasteboardItem::new();
            let value = if token.is_empty() {
                "opaque"
            } else {
                token.as_str()
            };
            item.setString_forType(&NSString::from_str(value), ns_string!("app.slipstream.opaque-drag"));
            (vec![item], true)
        }
    };
    let position = view.convertPoint_fromView(event.locationInWindow(), None);
    let frame = NSRect::new(position, NSSize::new(32.0, 32.0));
    #[allow(deprecated)]
    let icon = NSWorkspace::sharedWorkspace().iconForFileType(ns_string!("public.item"));
    let items: Vec<_> = pb_items
        .iter()
        .map(|item| {
            let writer: &ProtocolObject<dyn NSPasteboardWriting> =
                ProtocolObject::from_ref(&**item);
            let dragging =
                NSDraggingItem::initWithPasteboardWriter(NSDraggingItem::alloc(), writer);
            unsafe {
                dragging.setDraggingFrame_contents(frame, Some(&icon));
            }
            dragging
        })
        .collect();
    if items.is_empty() {
        return Ok(DragOutcome::Cancelled);
    }
    let source = unsafe { objc2::msg_send![DragSource::alloc(mtm), init] };
    SOURCE_OPAQUE.set(opaque);
    SOURCE.with_borrow_mut(|slot| *slot = Some(Retained::clone(&source)));
    view.beginDraggingSessionWithItems_event_source(
        &NSArray::from_retained_slice(&items),
        &event,
        ProtocolObject::from_ref(&*source),
    );
    Ok(DragOutcome::Started)
}

use crate::{DropSink, IncomingDrag, Point};
use objc2_app_kit::{
    NSAutoresizingMaskOptions, NSDraggingDestination, NSDraggingInfo, NSPasteboardType, NSView,
    NSWindow, NSWindowOrderingMode,
};
use std::sync::Arc;

define_class!(
    #[unsafe(super(NSView, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Arc<dyn DropSink>]
    struct DropView;

    unsafe impl NSObjectProtocol for DropView {}

    unsafe impl NSDraggingDestination for DropView {
        #[unsafe(method(draggingEntered:))]
        fn entered(&self, info: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
            self.ivars().on_enter(IncomingDrag::default());
            self.drag_operation(info)
        }

        #[unsafe(method(draggingUpdated:))]
        fn updated(&self, info: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
            self.drag_operation(info)
        }

        #[unsafe(method(draggingExited:))]
        fn exited(&self, _: Option<&ProtocolObject<dyn NSDraggingInfo>>) {
            self.ivars().on_leave();
        }

        #[unsafe(method(performDragOperation:))]
        fn perform(&self, info: &ProtocolObject<dyn NSDraggingInfo>) -> bool {
            let point = self.drop_point(info);
            if !self.ivars().accepts_drop_at(point) {
                return false.into();
            }
            let board = info.draggingPasteboard();
            let opaque = board.types().is_some_and(|types| {
                types
                    .iter()
                    .any(|kind| kind.to_string() == OPAQUE_PASTEBOARD_TYPE)
            });
            let mut payload = super::clipboard::read_payload(&board);
            if opaque {
                payload.formats.push(OPAQUE_PASTEBOARD_TYPE.to_owned());
            }
            if payload.is_empty() && !opaque {
                return false.into();
            }
            self.ivars().on_drop(payload, point);
            true
        }
    }
);

impl DropView {
    fn drag_operation(&self, info: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
        let point = self.drop_point(info);
        self.ivars().on_over(point);
        if info
            .draggingSourceOperationMask()
            .contains(NSDragOperation::Copy)
            && self.ivars().accepts_drop_at(point)
        {
            NSDragOperation::Copy
        } else {
            NSDragOperation::None
        }
    }

    fn drop_point(&self, info: &ProtocolObject<dyn NSDraggingInfo>) -> Point {
        let point = self.convertPoint_fromView(info.draggingLocation(), None);
        let scale = self
            .window()
            .map_or(1.0, |window| window.backingScaleFactor());
        Point {
            x: (point.x * scale).round() as i32,
            y: ((self.bounds().size.height - point.y) * scale).round() as i32,
        }
    }
}

pub(crate) struct DropGuardInner {
    window: Retained<NSWindow>,
    drop_view: Retained<DropView>,
    previous_view_types: Retained<NSArray<NSPasteboardType>>,
    view: Retained<NSView>,
}

impl Drop for DropGuardInner {
    fn drop(&mut self) {
        self.drop_view.unregisterDraggedTypes();
        self.drop_view.removeFromSuperview();
        if !self.previous_view_types.is_empty() {
            self.view.registerForDraggedTypes(&self.previous_view_types);
        }
        let _ = &self.window;
    }
}

pub(crate) fn register_drop_target(
    handle: &ShelfWindowHandle,
    sink: Arc<dyn DropSink>,
) -> Result<DropGuardInner> {
    let mtm =
        MainThreadMarker::new().ok_or(PlatformError::Unsupported("AppKit off main thread"))?;
    let window = super::window(handle)?;
    let view = super::view(handle)?.retain();
    // Never replace `window.contentView()`: winit's `WinitWindowDelegate::view()` unconditionally
    // casts `contentView` to `WinitView` on resize/focus events. Instead, attach `DropView` to
    // the frame superview behind `WinitView` so normal mouse events hit `WinitView` directly while
    // AppKit dispatches registered drag-and-drop types to `DropView`.
    let superview = unsafe { view.superview() }
        .ok_or(PlatformError::Unsupported("detached AppKit content view"))?;
    let previous_view_types = view.registeredDraggedTypes();
    window.unregisterDraggedTypes();
    view.unregisterDraggedTypes();
    let drop_view: Retained<DropView> = unsafe {
        objc2::msg_send![super(DropView::alloc(mtm).set_ivars(sink)), initWithFrame: view.frame()]
    };
    drop_view.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
    );
    drop_view.registerForDraggedTypes(&NSArray::from_slice(&[
        ns_string!("public.file-url"),
        ns_string!("public.url"),
        ns_string!("public.utf8-plain-text"),
        ns_string!("public.png"),
        ns_string!("public.tiff"),
        ns_string!("app.slipstream.opaque-drag"),
    ]));
    superview.addSubview_positioned_relativeTo(
        &drop_view,
        NSWindowOrderingMode::Below,
        Some(&*view),
    );
    Ok(DropGuardInner {
        window,
        drop_view,
        previous_view_types,
        view,
    })
}

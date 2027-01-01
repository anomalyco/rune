//! `NSDraggingSource` for [`super::begin`]. The session starts inside winit's `mouseDragged:`
//! (which dispatches `CursorMoved` synchronously), so `NSApp.currentEvent` is the drag event.
//! Pasteboard types follow what Finder and System Settings' privacy lists accept for a file.

#![allow(unsafe_code)]

mod escape;
mod pasteboard;
mod promise;
mod session;
mod uti;

#[cfg(test)]
mod panel_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod url_tests;

pub use escape::consume_escape;

use self::escape::{install_escape_monitor, primary_mouse_button_down, reset_escape_state};
use self::pasteboard::dragging_writers;
use self::session::{
    Done, Ivars, LIVE, PanelPassthrough, SessionPhase, Source, hold_mouse_passthrough_on, mask,
    report,
};
use super::{DragImage, DragOutStart, DragOutcome, path_text};
use rune_objc::app_kit::{
    NSApplication, NSDraggingFormation, NSDraggingItem, NSEvent, NSEventModifierFlags,
    NSEventType, NSGraphicsContext, NSImage, NSView, NSWindow, NSWindowStyleMask, NSWorkspace,
};
use rune_objc::foundation::{NSArray, NSData, NSThread};
use rune_objc::{
    AnyObject, BOOL, NSInteger, NSPoint, NSRect, NSSize, NSString, NSUInteger, RcBlock, Retained,
    class,
    from_objc_bool, msg_send, sel,
};
use std::cell::{Cell, RefCell};
use std::ptr;
use std::sync::{Arc, atomic::AtomicBool};

pub(self) type Muted = Vec<(Retained<NSWindow>, Retained<NSArray>)>;

/// winit's windows accept any file drag and answer Copy whatever the source offers, ignoring an
/// empty mask, so a drag let go over the app would end Copied without sliding back (and hand
/// the app its own file). The app's drop-taking windows stop taking drops for the session.
fn mute() -> Muted {
    let winit_types = || {
        let ty = NSString::from_str("NSFilenamesPboardType");
        // SAFETY: `ty` is a live `NSString` retained by the new `NSArray`.
        unsafe { NSArray::from_ptrs(&[ty.as_objc_ptr()]) }
    };
    // SAFETY: caller (`begin_in`) verified the macOS main thread.
    let app = unsafe { NSApplication::shared_application() };
    let win_cls = class!(NSWindow);
    app.windows()
        .to_vec()
        .into_iter()
        .filter_map(|obj| {
            // SAFETY: `obj` is a live element of `NSApplication.windows`.
            let is_win: BOOL = unsafe { msg_send![&obj, isKindOfClass: ptr::from_ref(win_cls)] };
            from_objc_bool(is_win).then(|| {
                // SAFETY: verified `isKindOfClass: NSWindow` above.
                unsafe { obj.cast::<NSWindow>() }
            })
        })
        .filter(|w| {
            w.delegate().is_some_and(|d| {
                // SAFETY: `d` is a live window delegate object on the main thread.
                let ok: BOOL =
                    unsafe { msg_send![&d, respondsToSelector: sel!(draggingEntered:)] };
                from_objc_bool(ok)
            })
        })
        .filter_map(|w| {
            // `NSWindow` answers `registeredDraggedTypes` like `NSView`, though only `NSView`
            // declares it; without it, the types are winit's.
            let types = if w.responds_to_selector(sel!(registeredDraggedTypes)) {
                // SAFETY: verified above that `w` responds to `registeredDraggedTypes`, which
                // returns an autoreleased `NSArray<NSPasteboardType> *` or nil.
                unsafe {
                    let raw: *mut NSArray = msg_send![&w, registeredDraggedTypes];
                    Retained::retain_raw(raw)
                }
                .unwrap_or_else(winit_types)
            } else {
                winit_types()
            };
            if types.is_empty() {
                return None;
            }
            // SAFETY: `w` is a live `NSWindow` on the main thread.
            unsafe {
                let (): () = msg_send![&w, unregisterDraggedTypes];
            }
            Some((w, types))
        })
        .collect()
}

/// Gives the windows back exactly the drag types they had.
pub(self) fn unmute(windows: Muted) {
    // `muted` is only filled on the main thread, and its owner, a main-thread-only source,
    // drops there.
    for (w, types) in windows {
        // SAFETY: `w` is a live `NSWindow` on the main thread and `types` is the `NSArray` of
        // `NSPasteboardType` (`NSString`) values captured in `mute`.
        unsafe {
            let (): () = msg_send![&w, registerForDraggedTypes: types.as_ptr()];
        }
    }
}

/// Whether an outgoing drag session should temporarily set `ignoresMouseEvents = true` on its
/// source window so macOS's ~0.75 s drag-hover auto-raise does not bring a non-activating panel's
/// app to the front during a slow drag.
///
/// `within_app` drags stay hit-testable because the user may drop back onto the panel itself.
/// Windows that already ignore mouse events are left untouched so settling the drag never flips
/// them hit-testable.
fn should_pass_through_panel(
    phase: SessionPhase,
    style_mask: NSWindowStyleMask,
    within_app: bool,
    already_ignores_mouse: bool,
) -> bool {
    phase != SessionPhase::Ended
        && !within_app
        && !already_ignores_mouse
        && style_mask.contains(NSWindowStyleMask::NonactivatingPanel)
}

fn window_ignores_mouse_events(window: &NSWindow) -> bool {
    // SAFETY: `window` is a live `NSWindow` on the macOS main thread; `ignoresMouseEvents`
    // returns `BOOL`.
    let ignores: BOOL = unsafe { msg_send![window, ignoresMouseEvents] };
    from_objc_bool(ignores)
}

fn arm_panel_passthrough(
    window: Retained<NSWindow>,
    phase: SessionPhase,
    within_app: bool,
) -> Option<PanelPassthrough> {
    if !should_pass_through_panel(
        phase,
        window.style_mask(),
        within_app,
        window_ignores_mouse_events(&window),
    ) {
        return None;
    }
    window.set_ignores_mouse_events(true);
    Some(PanelPassthrough::new(window))
}

/// Returns `true` when the active outgoing drag session is holding `window` with
/// `ignoresMouseEvents = true` so macOS's drag-hover auto-raise cannot bring a non-activating
/// panel's app forward. Records `desired_ignore` as the value to restore when the session ends.
pub fn hold_mouse_passthrough(window: &NSWindow, desired_ignore: bool) -> bool {
    if !NSThread::is_main_thread() {
        return false;
    }
    LIVE.with(|live| hold_mouse_passthrough_on(live, window, desired_ignore))
}

/// `begin` with the window's content view looked up by `content_view`, on the main thread only.
/// It runs inside winit's `mouseDragged:`, so every way out reports through `report`: an end
/// callback that panics must not unwind into AppKit.
pub fn begin_in(
    content_view: impl FnOnce() -> Option<Retained<NSView>>,
    start: DragOutStart,
    picture: Option<DragImage>,
    done: Done,
) {
    // The previous source settles and drops first (reporting if it never ended, removing its
    // monitor, suppressing unfulfilled promises, and giving back the drag types it took), so this
    // session's muting and monitor aren't undone. Outside the borrow: it reports.
    let previous = LIVE.with(|live| live.take());
    if let Some(previous) = previous {
        previous.ivars().cancel_stale();
    }
    reset_escape_state();
    if !NSThread::is_main_thread() {
        return report(done, DragOutcome::Cancelled);
    }
    let Some(view) = content_view() else {
        return report(done, DragOutcome::Cancelled);
    };
    let Some(event) = drag_event(&view) else {
        return report(done, DragOutcome::Cancelled);
    };
    let (image, frame) = image_and_frame(&start, picture.as_ref());
    let cancelled = Arc::new(AtomicBool::new(false));
    let writers = dragging_writers(&start, &cancelled);
    if writers.is_empty() {
        return report(done, DragOutcome::Cancelled);
    }
    let dragging: Vec<Retained<NSDraggingItem>> = writers
        .iter()
        .enumerate()
        .map(|(i, writer)| {
            // SAFETY: each `writer` is an `NSPasteboardItem` or `NSFilePromiseProvider` conforming
            // to `NSPasteboardWriting`.
            let d = unsafe { NSDraggingItem::with_pasteboard_writer(writer) };
            // Extra files trail a little behind the first, as Finder stacks them.
            let offset = (i.min(4) as f64) * 3.0;
            let f = NSRect::new(
                NSPoint::new(frame.origin.x + offset, frame.origin.y + offset),
                frame.size,
            );
            let contents = image.as_deref().map(NSImage::as_any_object);
            // SAFETY: `contents` is `None` or a live `NSImage` borrowed as `&AnyObject`.
            unsafe { d.set_dragging_frame(f, contents) };
            d
        })
        .collect();
    // A drag the app's windows take leaves their drop registration alone.
    let within_app = start.item.drops_within_app();
    let muted = if within_app { Muted::new() } else { mute() };
    let monitor = install_escape_monitor();
    let source = Source::new(Ivars {
        done: RefCell::new(Some(done)),
        mask: Cell::new(mask(&start.item)),
        within_app: Cell::new(within_app),
        muted: RefCell::new(muted),
        passthrough: RefCell::new(None),
        phase: Cell::new(SessionPhase::Active),
        cancelled,
        monitor: RefCell::new(monitor),
        session: RefCell::new(None),
        origin_view: Cell::new(view.as_objc_ptr().addr()),
        bounds: Cell::new(start.bounds),
        press: Cell::new(start.press),
        backing: Cell::new(start.item.backing()),
    });
    LIVE.with(|live| *live.borrow_mut() = Some(source.clone()));
    let dragging_ptrs: Vec<*const AnyObject> = dragging
        .iter()
        .map(|d| d.as_objc_ptr().cast_const())
        .collect();
    // SAFETY: AppKit calls on the main thread with live `NSDraggingItem`s, `NSEvent`, and a
    // `Source` implementing `NSDraggingSource` that outlives the session through `LIVE`.
    let session = unsafe {
        let items = NSArray::from_ptrs(&dragging_ptrs);
        view.begin_dragging_session(&items, &event, source.as_any_object())
    };
    // A drop nowhere or Escape cancel slides the image back over the element.
    session.set_animates_to_starting_positions_on_cancel_or_fail(true);
    session.set_dragging_formation(NSDraggingFormation::None);
    if source.ivars().phase.get() == SessionPhase::Active {
        *source.ivars().session.borrow_mut() = Some(session);
    }
    // Let the pointer pass through a non-activating source panel for the rest of its own
    // external drag session so lingering over the panel does not trigger macOS's ~0.75 s
    // drag-hover auto-raise and bring the app's windows forward.
    if let Some(passthrough) = view
        .window()
        .and_then(|window| arm_panel_passthrough(window, source.ivars().phase.get(), within_app))
    {
        *source.ivars().passthrough.borrow_mut() = Some(passthrough);
    }
}

/// Computes a dragging item's bottom-left-origin screen-space rect `[x, y, w, h]` anchored to the
/// current `NSDraggingSession.draggingLocation` using the top-left-origin `frame` and `press`
/// returned by [`DragImage::frame`].
pub(super) fn screen_frame_for_location(
    loc: (f64, f64),
    frame: [f32; 4],
    press: (f32, f32),
    idx: usize,
) -> [f64; 4] {
    let [fx, fy, fw, fh] = frame;
    let dx = f64::from(fx - press.0);
    let dy = f64::from(fy - press.1);
    let w = f64::from(fw.max(1.0));
    let h = f64::from(fh.max(1.0));
    // Extra files trail slightly down-right behind the first, matching `begin_in`.
    let offset = (idx.min(4) as f64) * 3.0;
    [loc.0 + dx + offset, loc.1 - (dy + h) - offset, w, h]
}

/// Replaces the picture shown by the active outgoing drag session started from `content_view`,
/// using the public `NSDraggingSession` item-enumeration API. Returns `false` when called off the
/// main thread, when no active session belongs to that view, or when `picture` cannot be decoded.
pub fn set_drag_image(
    content_view: impl FnOnce() -> Option<Retained<NSView>>,
    picture: &DragImage,
) -> bool {
    if !NSThread::is_main_thread() || picture.is_deferred() {
        return false;
    }
    let Some(view) = content_view() else {
        return false;
    };
    let view_addr = view.as_objc_ptr().addr();
    let active = LIVE.with(|live| {
        let borrow = live.borrow();
        let source = borrow.as_ref()?;
        let iv = source.ivars();
        if iv.phase.get() != SessionPhase::Active || iv.origin_view.get() != view_addr {
            return None;
        }
        let session = iv.session.borrow().clone()?;
        Some((session, iv.bounds.get(), iv.press.get(), iv.backing.get()))
    });
    let Some((session, bounds, press, backing)) = active else {
        return false;
    };
    let composited = backing.and_then(|bg| picture.over(bg));
    let pic = composited.as_ref().unwrap_or(picture);
    let Some(image) = NSImage::with_data(&NSData::with_bytes(pic.png_data())) else {
        return false;
    };
    let natural = image.size();
    let frame = pic.frame(bounds, press, (natural.width as f32, natural.height as f32));
    if !frame.iter().all(|v| v.is_finite()) || frame[2] <= 0.0 || frame[3] <= 0.0 {
        return false;
    }
    // SAFETY: `image` is a live `NSImage`; `setSize:` takes `NSSize` and returns `void`.
    unsafe {
        let (): () = msg_send![&image, setSize: NSSize::new(f64::from(frame[2]), f64::from(frame[3]))];
    }
    // SAFETY: `session` is a live `NSDraggingSession` on the main thread; `draggingLocation`
    // returns the current pointer position in screen coordinates (bottom-left origin).
    let loc: NSPoint = unsafe { msg_send![&session, draggingLocation] };
    let img_ptr = image.as_objc_ptr().cast_const();
    let block: RcBlock<dyn Fn(*mut AnyObject, NSInteger, *mut BOOL) + 'static> =
        RcBlock::new(move |item: *mut AnyObject, idx: NSInteger, _stop: *mut BOOL| {
            if item.is_null() {
                return;
            }
            let [x, y, w, h] = screen_frame_for_location(
                (loc.x, loc.y),
                frame,
                press,
                usize::try_from(idx).unwrap_or(0),
            );
            let rect = NSRect::new(NSPoint::new(x, y), NSSize::new(w, h));
            // SAFETY: `item` is a live `NSDraggingItem` yielded synchronously by AppKit on the
            // main thread; `image` stays retained across the `NS_NOESCAPE` enumeration call.
            unsafe {
                let (): () = msg_send![item, setDraggingFrame: rect, contents: img_ptr];
            }
        });
    let cls_ptr = ptr::from_ref(class!(NSPasteboardItem)).cast::<AnyObject>();
    let nil_view: *const AnyObject = ptr::null();
    let enum_opts: NSUInteger = 0;
    // SAFETY: `enumerateDraggingItemsWithOptions:forView:classes:searchOptions:usingBlock:` is a
    // public AppKit API called on the main thread with a non-null `NSArray<Class>` containing
    // `NSPasteboardItem` (which conforms to `NSPasteboardReading`), a non-null empty
    // `NSDictionary`, `forView: nil` (screen coordinates), and a synchronous `NS_NOESCAPE` block.
    unsafe {
        let classes = NSArray::from_ptrs(&[cls_ptr]);
        let search_opts: *mut AnyObject = msg_send![class!(NSDictionary), dictionary];
        if search_opts.is_null() {
            return false;
        }
        let (): () = msg_send![
            &session,
            enumerateDraggingItemsWithOptions: enum_opts,
            forView: nil_view,
            classes: classes.as_objc_ptr(),
            searchOptions: search_opts,
            usingBlock: block.as_ptr()
        ];
    }
    // Keep `image` alive until after the synchronous `NS_NOESCAPE` enumeration returns.
    drop(image);
    true
}

/// The mouse event the session starts from: the event being dispatched when it's a left-button
/// press or drag, else one synthesised at the pointer (an overlay's polled pointer runs outside
/// event dispatch).
fn drag_event(view: &NSView) -> Option<Retained<NSEvent>> {
    // SAFETY: caller (`begin_in`) verified the macOS main thread.
    let current = unsafe { NSApplication::shared_application() }.current_event();
    if let Some(event) = &current
        && matches!(
            event.event_type(),
            NSEventType::LeftMouseDragged | NSEventType::LeftMouseDown
        )
    {
        return current;
    }
    // With the button already up, AppKit would never end the session.
    if !primary_mouse_button_down() {
        return None;
    }
    let window = view.window()?;
    // SAFETY: `window` is a live `NSWindow` on the main thread.
    let at: NSPoint = unsafe { msg_send![&window, mouseLocationOutsideOfEventStream] };
    let time = current.as_ref().map_or(0.0, |e| e.timestamp());
    let ctx: *const NSGraphicsContext = ptr::null();
    let event_number: NSInteger = 0;
    let click_count: NSInteger = 1;
    let pressure: f32 = 1.0;
    // SAFETY: all 9 arguments match AppKit's `mouseEventWithType:location:modifierFlags:timestamp:
    // windowNumber:context:eventNumber:clickCount:pressure:` ABI, returning an autoreleased
    // `NSEvent *` or nil.
    let raw: *mut NSEvent = unsafe {
        msg_send![
            class!(NSEvent),
            mouseEventWithType: NSEventType::LeftMouseDragged,
            location: at,
            modifierFlags: NSEventModifierFlags::empty(),
            timestamp: time,
            windowNumber: window.window_number(),
            context: ctx,
            eventNumber: event_number,
            clickCount: click_count,
            pressure: pressure
        ]
    };
    // SAFETY: `raw` is null or a valid autoreleased `NSEvent *`; retain before returning.
    unsafe { Retained::retain_raw(raw) }
}

/// The drag image and where it starts, in the view's (flipped, top-left) points.
fn image_and_frame(
    start: &DragOutStart,
    picture: Option<&DragImage>,
) -> (Option<Retained<NSImage>>, NSRect) {
    let [x, y, w, h] = start.rect;
    let image = picture.and_then(|p| {
        let image = NSImage::with_data(&NSData::with_bytes(p.png_data()))?;
        let natural = image.size();
        let [fx, fy, fw, fh] = p.frame(
            start.bounds,
            start.press,
            (natural.width as f32, natural.height as f32),
        );
        // The frame's size scales the picture; setting it on the image too keeps a
        // high-resolution snapshot at its point size.
        // SAFETY: `image` is a live `NSImage`; `setSize:` takes `NSSize` and returns `void`.
        unsafe {
            let (): () = msg_send![&image, setSize: NSSize::new(fw as f64, fh as f64)];
        }
        Some((
            image,
            NSRect::new(
                NSPoint::new(fx as f64, fy as f64),
                NSSize::new(fw as f64, fh as f64),
            ),
        ))
    });
    if let Some((image, frame)) = image {
        return (Some(image), frame);
    }
    // No picture: the first file's Finder icon, else the element's outline only.
    let icon = start.item.paths().first().and_then(|path| {
        let workspace = NSWorkspace::shared_workspace();
        let file = NSString::from_str(&path_text(path));
        // SAFETY: `workspace` is a live `NSWorkspace`; `iconForFile:` returns an autoreleased
        // `NSImage *` or nil for the given file path.
        let raw: *mut NSImage = unsafe { msg_send![&workspace, iconForFile: file.as_objc_ptr()] };
        // SAFETY: `raw` is null or a valid `NSImage` instance; retain before sizing.
        let icon = unsafe { Retained::retain_raw(raw) }?;
        // SAFETY: `icon` is a live `NSImage`; `setSize:` takes `NSSize` and returns `void`.
        unsafe {
            let (): () = msg_send![&icon, setSize: NSSize::new(64.0, 64.0)];
        }
        Some(icon)
    });
    match icon {
        Some(icon) => (
            Some(icon),
            NSRect::new(
                NSPoint::new(start.press.0 as f64 - 32.0, start.press.1 as f64 - 32.0),
                NSSize::new(64.0, 64.0),
            ),
        ),
        None => (
            None,
            NSRect::new(
                NSPoint::new(x as f64, y as f64),
                NSSize::new(w.max(1.0) as f64, h.max(1.0) as f64),
            ),
        ),
    }
}

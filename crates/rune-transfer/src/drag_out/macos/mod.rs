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
mod tests;
#[cfg(test)]
mod url_tests;

pub use escape::consume_escape;

use self::escape::{install_escape_monitor, primary_mouse_button_down, reset_escape_state};
use self::pasteboard::dragging_writers;
use self::session::{Done, Ivars, LIVE, SessionPhase, Source, mask, report};
use super::{DragImage, DragOutStart, DragOutcome, path_text};
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, msg_send,
    rc::Retained,
    runtime::{AnyObject, NSObjectProtocol, ProtocolObject},
    sel,
};
use objc2_app_kit::{
    NSApplication, NSDraggingFormation, NSDraggingItem, NSEvent, NSEventModifierFlags, NSEventType,
    NSImage, NSPasteboardType, NSView, NSWindow,
};
use objc2_foundation::{NSArray, NSData, NSPoint, NSRect, NSSize, NSString};
use std::cell::{Cell, RefCell};
use std::sync::{Arc, atomic::AtomicBool};

pub(self) type Muted = Vec<(Retained<NSWindow>, Retained<NSArray<NSPasteboardType>>)>;

/// winit's windows accept any file drag and answer Copy whatever the source offers, ignoring an
/// empty mask, so a drag let go over the app would end Copied without sliding back (and hand
/// the app its own file). The app's drop-taking windows stop taking drops for the session.
fn mute(mtm: MainThreadMarker) -> Muted {
    let winit_types =
        || NSArray::from_retained_slice(&[NSString::from_str("NSFilenamesPboardType")]);
    // SAFETY: window and delegate calls on the main thread. NSWindow answers
    // `registeredDraggedTypes` like NSView, though only NSView declares it; without it, the
    // types are winit's.
    unsafe {
        NSApplication::sharedApplication(mtm)
            .windows()
            .into_iter()
            .filter(|w| {
                w.delegate()
                    .is_some_and(|d| d.respondsToSelector(sel!(draggingEntered:)))
            })
            .filter_map(|w| {
                let types: Retained<NSArray<NSPasteboardType>> =
                    if w.respondsToSelector(sel!(registeredDraggedTypes)) {
                        msg_send![&*w, registeredDraggedTypes]
                    } else {
                        winit_types()
                    };
                if types.is_empty() {
                    return None;
                }
                w.unregisterDraggedTypes();
                Some((w, types))
            })
            .collect()
    }
}

/// Gives the windows back exactly the drag types they had.
pub(self) fn unmute(windows: Muted) {
    // `muted` is only filled on the main thread, and its owner, a main-thread-only source,
    // drops there.
    for (w, types) in windows {
        w.registerForDraggedTypes(&types);
    }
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
    let Some(mtm) = MainThreadMarker::new() else {
        return report(done, DragOutcome::Cancelled);
    };
    let Some(view) = content_view() else {
        return report(done, DragOutcome::Cancelled);
    };
    let Some(event) = drag_event(mtm, &view) else {
        return report(done, DragOutcome::Cancelled);
    };
    // SAFETY: AppKit calls on the main thread with live objects; the source outlives the
    // session through LIVE.
    unsafe {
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
                let d =
                    NSDraggingItem::initWithPasteboardWriter(NSDraggingItem::alloc(), &**writer);
                // Extra files trail a little behind the first, as Finder stacks them.
                let offset = (i.min(4) as f64) * 3.0;
                let f = NSRect::new(
                    NSPoint::new(frame.origin.x + offset, frame.origin.y + offset),
                    frame.size,
                );
                d.setDraggingFrame_contents(f, image.as_deref().map(|i| &**i as &AnyObject));
                d
            })
            .collect();
        // A drag the app's windows take leaves their drop registration alone.
        let within_app = start.item.drops_within_app();
        let muted = if within_app { Muted::new() } else { mute(mtm) };
        let monitor = install_escape_monitor();
        let source = Source::new(
            mtm,
            Ivars {
                done: RefCell::new(Some(done)),
                mask: Cell::new(mask(&start.item)),
                within_app: Cell::new(within_app),
                muted: RefCell::new(muted),
                phase: Cell::new(SessionPhase::Active),
                cancelled,
                monitor: RefCell::new(monitor),
            },
        );
        LIVE.with(|live| *live.borrow_mut() = Some(source.clone()));
        let session = view.beginDraggingSessionWithItems_event_source(
            &NSArray::from_retained_slice(&dragging),
            &event,
            ProtocolObject::from_ref(&*source),
        );
        // A drop nowhere or Escape cancel slides the image back over the element.
        session.setAnimatesToStartingPositionsOnCancelOrFail(true);
        session.setDraggingFormation(NSDraggingFormation::None);
    }
}

/// The mouse event the session starts from: the event being dispatched when it's a left-button
/// press or drag, else one synthesised at the pointer (an overlay's polled pointer runs outside
/// event dispatch).
fn drag_event(mtm: MainThreadMarker, view: &NSView) -> Option<Retained<NSEvent>> {
    let current = NSApplication::sharedApplication(mtm).currentEvent();
    if let Some(event) = &current
        && matches!(
            event.r#type(),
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
    let at = window.mouseLocationOutsideOfEventStream();
    let time = current.as_ref().map_or(0.0, |e| e.timestamp());
    NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        NSEventType::LeftMouseDragged,
        at,
        NSEventModifierFlags::empty(),
        time,
        window.windowNumber(),
        None,
        0,
        1,
        1.0,
    )
}

/// The drag image and where it starts, in the view's (flipped, top-left) points.
fn image_and_frame(
    start: &DragOutStart,
    picture: Option<&DragImage>,
) -> (Option<Retained<NSImage>>, NSRect) {
    // SAFETY: NSImage and NSWorkspace calls on the main thread (`begin`'s only caller context).
    unsafe {
        let [x, y, w, h] = start.rect;
        let image = picture.and_then(|p| {
            let image = NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(p.png_data()))?;
            let natural = image.size();
            let [fx, fy, fw, fh] = p.frame(
                start.bounds,
                start.press,
                (natural.width as f32, natural.height as f32),
            );
            // The frame's size scales the picture; setting it on the image too keeps a
            // high-resolution snapshot at its point size.
            image.setSize(NSSize::new(fw as f64, fh as f64));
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
        let icon = start.item.paths().first().map(|path| {
            let workspace: Retained<AnyObject> =
                msg_send![objc2::class!(NSWorkspace), sharedWorkspace];
            let icon: Retained<NSImage> = msg_send![
                &workspace,
                iconForFile: &*NSString::from_str(&path_text(path))
            ];
            icon.setSize(NSSize::new(64.0, 64.0));
            icon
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
}

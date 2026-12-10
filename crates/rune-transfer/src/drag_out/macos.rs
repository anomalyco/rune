//! `NSDraggingSource` for [`super::begin`]. The session starts inside winit's `mouseDragged:`
//! (which dispatches `CursorMoved` synchronously), so `NSApp.currentEvent` is the drag event.
//! Pasteboard types follow what Finder and System Settings' privacy lists accept for a file.

#![allow(unsafe_code)]

use super::{DragImage, DragItem, DragOperation, DragOutStart, DragOutcome, PromisedFile, path_text};
use std::cell::{Cell, RefCell};
use std::ptr::NonNull;
use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
use objc2::{AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, rc::Retained, sel,
    runtime::{AnyClass, AnyObject, NSObjectProtocol, ProtocolObject}};
use objc2_app_kit::{NSApplication, NSDragOperation, NSDraggingContext, NSDraggingFormation, NSDraggingItem,
    NSDraggingSession, NSDraggingSource, NSEvent, NSEventMask, NSEventModifierFlags, NSEventType,
    NSFilePromiseProvider, NSFilePromiseProviderDelegate, NSImage, NSPasteboardItem,
    NSPasteboardType, NSPasteboardTypeFileURL, NSPasteboardTypePNG, NSPasteboardTypeString,
    NSPasteboardTypeURL, NSPasteboardWriting, NSView, NSWindow};
use objc2_core_foundation::{CFRetained, CFString};
use objc2_foundation::{NSArray, NSCocoaErrorDomain, NSData, NSDictionary, NSError,
    NSLocalizedDescriptionKey, NSObject, NSOperationQueue, NSPOSIXErrorDomain, NSPoint, NSRect,
    NSSize, NSString, NSURL};

type Done = Box<dyn FnOnce(DragOutcome)>;
type Muted = Vec<(Retained<NSWindow>, Retained<NSArray<NSPasteboardType>>)>;

const ESCAPE_KEYCODE: u16 = 53;
/// `NSUserCancelledError` in `NSCocoaErrorDomain`: silent user cancellation in AppKit/Finder.
const NS_USER_CANCELLED_ERROR: isize = 3072;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SessionPhase { Active, Escaped, Ended }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EscapeDecision { PassThrough, Consume { cancel_active: bool } }

#[derive(Default)]
struct EscapeMonitor { token: Option<Retained<AnyObject>> }

impl Drop for EscapeMonitor {
    fn drop(&mut self) {
        if let Some(token) = self.token.take() {
            // SAFETY: `token` came from `NSEvent::addLocalMonitorForEventsMatchingMask_handler`
            // on the main thread and is removed at most once here on the main thread.
            unsafe { NSEvent::removeMonitor(&token) };
        }
    }
}

struct Ivars {
    done: RefCell<Option<Done>>,
    mask: Cell<NSDragOperation>,
    /// The app's own windows are offered the drag too (`DragItem::within_app`).
    within_app: Cell<bool>,
    /// The app's windows that stop taking drops while this session runs, with the types each
    /// had registered.
    muted: RefCell<Muted>,
    /// Explicit lifecycle phase (`Active` -> `Escaped` -> `Ended`).
    phase: Cell<SessionPhase>,
    /// Shared cancellation flag checked by `PromiseDelegate` on its background `NSOperationQueue`
    /// so cancelled sessions never invoke `PromisedFile::fulfill_to`.
    cancelled: Arc<AtomicBool>,
    /// Local `KeyDown` monitor installed while this drag session is live.
    monitor: RefCell<EscapeMonitor>,
}

/// Runs the end callback, which must not unwind into AppKit.
fn report(done: Done, outcome: DragOutcome) {
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| done(outcome))).is_err() {
        eprintln!("rune: drag end callback panicked");
    }
}

impl Ivars {
    fn settle(&self, out: Option<DragOutcome>) {
        let monitor = std::mem::take(&mut *self.monitor.borrow_mut());
        let muted = std::mem::take(&mut *self.muted.borrow_mut());
        let done = self.done.borrow_mut().take();
        drop(monitor);
        unmute(muted);
        if let (Some(done), Some(out)) = (done, out) { report(done, out); }
    }
    fn finish(&self, operation: NSDragOperation) {
        let mut phase = self.phase.get();
        let out = finish_session(&mut phase, operation, &self.cancelled);
        self.phase.set(phase);
        self.settle(out);
    }
    fn cancel_stale(&self) {
        let mut phase = self.phase.get();
        let out = drop_session(&mut phase, &self.cancelled);
        self.phase.set(phase);
        self.settle(out);
    }
}

impl Drop for Ivars {
    /// A session AppKit never ended (say, one started after the button was already up) still
    /// removes its monitor, suppresses unfulfilled file promises, restores muted windows, and
    /// reports `Cancelled` once when the next drag replaces its source.
    fn drop(&mut self) {
        let mut phase = self.phase.get();
        let out = drop_session(&mut phase, &self.cancelled);
        self.phase.set(phase);
        drop(std::mem::take(self.monitor.get_mut()));
        unmute(std::mem::take(self.muted.get_mut()));
        if let (Some(done), Some(out)) = (self.done.get_mut().take(), out) {
            report(done, out);
        }
    }
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RuneDragOutSource"]
    #[ivars = Ivars]
    struct Source;

    // SAFETY: `Source` inherits from `NSObject`, which implements `NSObjectProtocol`.
    unsafe impl NSObjectProtocol for Source {}

    // SAFETY: `Source` is `MainThreadOnly` and each method matches AppKit's `NSDraggingSource` selector ABI.
    unsafe impl NSDraggingSource for Source {
        #[unsafe(method(draggingSession:sourceOperationMaskForDraggingContext:))]
        fn mask(&self, _session: &NSDraggingSession, context: NSDraggingContext) -> NSDragOperation {
            let ivars = self.ivars();
            mask_for(ivars.phase.get(), ivars.mask.get(), context, ivars.within_app.get())
        }
        #[unsafe(method(draggingSession:endedAtPoint:operation:))]
        fn ended(&self, _session: &NSDraggingSession, _point: NSPoint, operation: NSDragOperation) {
            self.ivars().finish(operation);
        }
        #[unsafe(method(ignoreModifierKeysForDraggingSession:))]
        fn ignore_modifiers(&self, _session: &NSDraggingSession) -> bool {
            let ivars = self.ivars();
            ivars.phase.get() != SessionPhase::Active || single(ivars.mask.get())
        }
    }
);

trait AsIvars { fn as_ivars(&self) -> &Ivars; }
impl AsIvars for Retained<Source> { fn as_ivars(&self) -> &Ivars { self.ivars() } }

thread_local! {
    // AppKit's session doesn't document retaining its source; one drag runs at a time, so the
    // newest source is kept until the next drag replaces it.
    static LIVE: RefCell<Option<Retained<Source>>> = const { RefCell::new(None) };
    // Tracks an Escape press that cancelled a live drag so its auto-repeats and release do not
    // leak into app key handlers.
    static EAT_ESCAPE_UP: Cell<bool> = const { Cell::new(false) };
    // Timestamp bits of the cancelling Escape `KeyDown` observed by the local monitor so that
    // exact event is swallowed once if AppKit also forwards it to winit, never a fresh press.
    static CANCEL_EVENT_TIME: Cell<Option<u64>> = const { Cell::new(None) };
}

fn outcome(operation: NSDragOperation) -> DragOutcome {
    if operation.contains(NSDragOperation::Copy) { DragOutcome::Copied }
    else if operation.intersects(NSDragOperation::Move | NSDragOperation::Delete | NSDragOperation::Generic) { DragOutcome::Moved }
    else if operation.contains(NSDragOperation::Link) { DragOutcome::Linked }
    else { DragOutcome::Cancelled }
}

fn cancel_on_escape(phase: &mut SessionPhase, cancelled: &AtomicBool) -> bool {
    if *phase != SessionPhase::Active { return false; }
    *phase = SessionPhase::Escaped;
    cancelled.store(true, Ordering::Release);
    true
}

/// Finalizes a session on `draggingSession:endedAtPoint:operation:`; accepted drops keep
/// `cancelled == false` so async `NSFilePromiseProvider` writes continue on `NSOperationQueue`.
fn finish_session(phase: &mut SessionPhase, operation: NSDragOperation, cancelled: &AtomicBool) -> Option<DragOutcome> {
    if *phase == SessionPhase::Ended { return None; }
    let escaped = *phase == SessionPhase::Escaped;
    *phase = SessionPhase::Ended;
    let result = if escaped { DragOutcome::Cancelled } else { outcome(operation) };
    if result == DragOutcome::Cancelled { cancelled.store(true, Ordering::Release); }
    Some(result)
}

/// Finalizes a dropped source (e.g. replaced before `ended`); leaves `cancelled` untouched if
/// `ended` already settled an accepted drop.
fn drop_session(phase: &mut SessionPhase, cancelled: &AtomicBool) -> Option<DragOutcome> {
    if *phase == SessionPhase::Ended { return None; }
    *phase = SessionPhase::Ended;
    cancelled.store(true, Ordering::Release);
    Some(DragOutcome::Cancelled)
}

fn step_escape_filter(phase: Option<SessionPhase>, eat_escape_up: &mut bool, pressed: bool, repeat: bool) -> EscapeDecision {
    if phase == Some(SessionPhase::Active) {
        if pressed {
            *eat_escape_up = true;
            return EscapeDecision::Consume { cancel_active: true };
        }
        if *eat_escape_up {
            *eat_escape_up = false;
            return EscapeDecision::Consume { cancel_active: false };
        }
        return EscapeDecision::PassThrough;
    }
    // While `Escaped`, `Ended`, or idle, only swallow auto-repeats and the matching latched
    // release of the Escape that cancelled a drag — never a fresh non-repeat Escape press.
    if *eat_escape_up {
        if !pressed { *eat_escape_up = false; return EscapeDecision::Consume { cancel_active: false }; }
        if repeat { return EscapeDecision::Consume { cancel_active: false }; }
        *eat_escape_up = false;
    }
    EscapeDecision::PassThrough
}

/// The operations the source offers: what the item allows, ignoring modifier keys.
/// `DragOperation::Ask` has no AppKit equivalent and is ignored.
fn mask(item: &DragItem) -> NSDragOperation {
    [(DragOperation::Copy, NSDragOperation::Copy), (DragOperation::Move, NSDragOperation::Move), (DragOperation::Link, NSDragOperation::Link)]
        .into_iter().filter(|&(op, _)| item.offers(op)).fold(NSDragOperation::None, |m, (_, ns)| m | ns)
}

/// The app's own windows are offered nothing unless the item lets them take it: Rune windows
/// take no drops from their own drags by default.
fn mask_in(mask: NSDragOperation, context: NSDraggingContext, within_app: bool) -> NSDragOperation {
    if context == NSDraggingContext::WithinApplication && !within_app { NSDragOperation::None } else { mask }
}

fn mask_for(phase: SessionPhase, mask: NSDragOperation, context: NSDraggingContext, within_app: bool) -> NSDragOperation {
    if phase != SessionPhase::Active { NSDragOperation::None } else { mask_in(mask, context, within_app) }
}

/// Modifier keys pick among several offered operations (Cmd+Option for a link in Finder); with
/// one on offer they'd only turn the drop into a refusal.
fn single(mask: NSDragOperation) -> bool { mask.bits().count_ones() <= 1 }

fn is_escape_key_down(ev: &NSEvent) -> bool { ev.r#type() == NSEventType::KeyDown && ev.keyCode() == ESCAPE_KEYCODE }
fn primary_mouse_button_down() -> bool { NSEvent::pressedMouseButtons() & 1 != 0 }
fn event_time_bits(ts: f64) -> Option<u64> { (ts > 0.0).then(|| ts.to_bits()) }
fn current_event_time_bits() -> Option<u64> {
    let mtm = MainThreadMarker::new()?;
    event_time_bits(NSApplication::sharedApplication(mtm).currentEvent()?.timestamp())
}

fn detect_escape_on(
    slot: &RefCell<Option<impl AsIvars + Clone>>,
    eat_escape_up: &Cell<bool>,
    cancel_event_time: &Cell<Option<u64>>,
    event_time: Option<u64>,
    mouse_down: impl FnOnce() -> bool,
) {
    let Some(phase) = slot.borrow().as_ref().map(|s| s.as_ivars().phase.get()) else { return };
    if phase == SessionPhase::Ended { return; }
    if !mouse_down() {
        // Leave `Source` alive in `LIVE` (now `Ended` and inert) until `begin_in` replaces it so
        // AppKit's unretained `NSDraggingSource` delegate stays valid if `ended` fires later
        // (e.g. after a slide-back animation). Clone outside the borrow before `cancel_stale`
        // runs the `done` callback.
        let stale = slot.borrow().as_ref().cloned();
        if phase == SessionPhase::Active { eat_escape_up.set(false); }
        cancel_event_time.set(None);
        if let Some(stale) = stale { stale.as_ivars().cancel_stale(); }
        return;
    }
    if phase == SessionPhase::Active {
        let transitioned = slot.borrow().as_ref().is_some_and(|s| {
            let ivars = s.as_ivars();
            let mut p = ivars.phase.get();
            let t = cancel_on_escape(&mut p, &ivars.cancelled);
            ivars.phase.set(p);
            t
        });
        if transitioned {
            eat_escape_up.set(true);
            cancel_event_time.set(event_time);
        }
    }
}

fn on_escape_detected(event_time: Option<u64>) {
    LIVE.with(|live| EAT_ESCAPE_UP.with(|eat| CANCEL_EVENT_TIME.with(|ts| {
        detect_escape_on(live, eat, ts, event_time, primary_mouse_button_down);
    })));
}

fn install_escape_monitor() -> EscapeMonitor {
    let local = block2::RcBlock::new(|event: NonNull<NSEvent>| -> *mut NSEvent {
        let raw = event.as_ptr();
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // SAFETY: AppKit passes a live `NSEvent` pointer to the local monitor on main.
            let ev = unsafe { event.as_ref() };
            if is_escape_key_down(ev) {
                on_escape_detected((!ev.isARepeat()).then(|| ev.timestamp()).and_then(event_time_bits));
            }
        })).is_err() {
            eprintln!("rune: drag-out local escape monitor panicked");
        }
        raw
    });
    // SAFETY: main thread; `local` returns the live incoming `event` unchanged so AppKit's drag
    // loop still sees Escape; AppKit copies the block and `EscapeMonitor::drop` removes the token.
    let token = unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::KeyDown, &local) };
    EscapeMonitor { token }
}

fn consume_escape_on(
    slot: &RefCell<Option<impl AsIvars + Clone>>,
    eat_escape_up: &Cell<bool>,
    cancel_event_time: &Cell<Option<u64>>,
    event_time: Option<u64>,
    pressed: bool,
    repeat: bool,
    mouse_down: impl FnOnce() -> bool,
) -> bool {
    let mut phase = slot.borrow().as_ref().map(|s| s.as_ivars().phase.get());
    if matches!(phase, Some(SessionPhase::Active | SessionPhase::Escaped)) && !mouse_down() {
        // Leave `Source` alive in `LIVE` (now `Ended` and inert) until `begin_in` replaces it so
        // AppKit's unretained `NSDraggingSource` delegate stays valid if `ended` fires later.
        let stale = slot.borrow().as_ref().cloned();
        if phase == Some(SessionPhase::Active) { eat_escape_up.set(false); }
        if let Some(stale) = stale { stale.as_ivars().cancel_stale(); }
        phase = Some(SessionPhase::Ended);
    }
    let pending_ts = cancel_event_time.take();
    if pressed && !repeat && pending_ts.is_some() && pending_ts == event_time { return true; }
    let mut flag = eat_escape_up.get();
    let decision = step_escape_filter(phase, &mut flag, pressed, repeat);
    eat_escape_up.set(flag);
    match decision {
        EscapeDecision::PassThrough => false,
        EscapeDecision::Consume { cancel_active } => {
            if cancel_active && let Some(s) = slot.borrow().as_ref() {
                let ivars = s.as_ivars();
                let mut p = ivars.phase.get();
                if cancel_on_escape(&mut p, &ivars.cancelled) { ivars.phase.set(p); }
            }
            true
        }
    }
}

/// Intercepts an Escape key event delivered through winit while a macOS drag-out session is live
/// (or swallows the matching auto-repeat / release of an Escape that just cancelled a drag).
pub fn consume_escape(pressed: bool, repeat: bool) -> bool {
    let event_time = current_event_time_bits();
    LIVE.with(|live| EAT_ESCAPE_UP.with(|eat| CANCEL_EVENT_TIME.with(|ts| {
        consume_escape_on(live, eat, ts, event_time, pressed, repeat, primary_mouse_button_down)
    })))
}

/// winit's windows accept any file drag and answer Copy whatever the source offers, ignoring an
/// empty mask, so a drag let go over the app would end Copied without sliding back (and hand
/// the app its own file). The app's drop-taking windows stop taking drops for the session.
fn mute(mtm: MainThreadMarker) -> Muted {
    let winit_types = || NSArray::from_retained_slice(&[NSString::from_str("NSFilenamesPboardType")]);
    // SAFETY: window and delegate calls on the main thread. NSWindow answers
    // `registeredDraggedTypes` like NSView, though only NSView declares it; without it, the
    // types are winit's.
    unsafe {
        NSApplication::sharedApplication(mtm).windows().into_iter()
            .filter(|w| w.delegate().is_some_and(|d| d.respondsToSelector(sel!(draggingEntered:))))
            .filter_map(|w| {
                let types: Retained<NSArray<NSPasteboardType>> = if w.respondsToSelector(sel!(registeredDraggedTypes)) {
                    msg_send![&*w, registeredDraggedTypes]
                } else { winit_types() };
                if types.is_empty() { return None; }
                w.unregisterDraggedTypes();
                Some((w, types))
            })
            .collect()
    }
}

/// Gives the windows back exactly the drag types they had.
fn unmute(windows: Muted) {
    // `muted` is only filled on the main thread, and its owner, a main-thread-only source,
    // drops there.
    for (w, types) in windows { w.registerForDraggedTypes(&types); }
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
    if let Some(previous) = previous { previous.ivars().cancel_stale(); }
    EAT_ESCAPE_UP.with(|eat| eat.set(false));
    CANCEL_EVENT_TIME.with(|ts| ts.set(None));
    let Some(mtm) = MainThreadMarker::new() else { return report(done, DragOutcome::Cancelled) };
    let Some(view) = content_view() else { return report(done, DragOutcome::Cancelled) };
    let Some(event) = drag_event(mtm, &view) else { return report(done, DragOutcome::Cancelled) };
    // SAFETY: AppKit calls on the main thread with live objects; the source outlives the
    // session through LIVE.
    unsafe {
        let (image, frame) = image_and_frame(&start, picture.as_ref());
        let cancelled = Arc::new(AtomicBool::new(false));
        let writers = dragging_writers(&start, &cancelled);
        if writers.is_empty() { return report(done, DragOutcome::Cancelled); }
        let dragging: Vec<Retained<NSDraggingItem>> = writers.iter().enumerate().map(|(i, writer)| {
            let d = NSDraggingItem::initWithPasteboardWriter(NSDraggingItem::alloc(), &**writer);
            // Extra files trail a little behind the first, as Finder stacks them.
            let offset = (i.min(4) as f64) * 3.0;
            let f = NSRect::new(NSPoint::new(frame.origin.x + offset, frame.origin.y + offset), frame.size);
            d.setDraggingFrame_contents(f, image.as_deref().map(|i| &**i as &AnyObject));
            d
        }).collect();
        // A drag the app's windows take leaves their drop registration alone.
        let within_app = start.item.drops_within_app();
        let muted = if within_app { Muted::new() } else { mute(mtm) };
        let monitor = install_escape_monitor();
        let source = mtm.alloc::<Source>().set_ivars(Ivars {
            done: RefCell::new(Some(done)),
            mask: Cell::new(mask(&start.item)),
            within_app: Cell::new(within_app),
            muted: RefCell::new(muted),
            phase: Cell::new(SessionPhase::Active),
            cancelled,
            monitor: RefCell::new(monitor),
        });
        let source: Retained<Source> = msg_send![super(source), init];
        LIVE.with(|live| *live.borrow_mut() = Some(source.clone()));
        let session = view.beginDraggingSessionWithItems_event_source(&NSArray::from_retained_slice(&dragging), &event, ProtocolObject::from_ref(&*source));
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
        && matches!(event.r#type(), NSEventType::LeftMouseDragged | NSEventType::LeftMouseDown)
    {
        return current;
    }
    // With the button already up, AppKit would never end the session.
    if !primary_mouse_button_down() { return None; }
    let window = view.window()?;
    let at = window.mouseLocationOutsideOfEventStream();
    let time = current.as_ref().map_or(0.0, |e| e.timestamp());
    NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        NSEventType::LeftMouseDragged, at, NSEventModifierFlags::empty(), time, window.windowNumber(), None, 0, 1, 1.0)
}

/// The drag image and where it starts, in the view's (flipped, top-left) points.
fn image_and_frame(start: &DragOutStart, picture: Option<&DragImage>) -> (Option<Retained<NSImage>>, NSRect) {
    // SAFETY: NSImage and NSWorkspace calls on the main thread (`begin`'s only caller context).
    unsafe {
        let [x, y, w, h] = start.rect;
        let image = picture.and_then(|p| {
            let image = NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(p.png_data()))?;
            let natural = image.size();
            let [fx, fy, fw, fh] = p.frame(start.bounds, start.press, (natural.width as f32, natural.height as f32));
            // The frame's size scales the picture; setting it on the image too keeps a
            // high-resolution snapshot at its point size.
            image.setSize(NSSize::new(fw as f64, fh as f64));
            Some((image, NSRect::new(NSPoint::new(fx as f64, fy as f64), NSSize::new(fw as f64, fh as f64))))
        });
        if let Some((image, frame)) = image { return (Some(image), frame); }
        // No picture: the first file's Finder icon, else the element's outline only.
        let icon = start.item.paths().first().map(|path| {
            let workspace: Retained<AnyObject> = msg_send![objc2::class!(NSWorkspace), sharedWorkspace];
            let icon: Retained<NSImage> = msg_send![&workspace, iconForFile: &*NSString::from_str(&path_text(path))];
            icon.setSize(NSSize::new(64.0, 64.0));
            icon
        });
        match icon {
            Some(icon) => (Some(icon), NSRect::new(NSPoint::new(start.press.0 as f64 - 32.0, start.press.1 as f64 - 32.0), NSSize::new(64.0, 64.0))),
            None => (None, NSRect::new(NSPoint::new(x as f64, y as f64), NSSize::new(w.max(1.0) as f64, h.max(1.0) as f64))),
        }
    }
}

#[link(name = "CoreServices", kind = "framework")]
unsafe extern "C" {
    static kUTTagClassMIMEType: *const CFString;
    static kUTTagClassFilenameExtension: *const CFString;
    static kUTTypeData: *const CFString;
    fn UTTypeCreatePreferredIdentifierForTag(
        in_tag_class: *const CFString,
        in_tag: *const CFString,
        in_conforming_to_uti: *const CFString,
    ) -> *mut CFString;
}

/// Converts a MIME type string to a macOS Uniform Type Identifier (UTI) conforming to
/// `public.data`, following Chromium's pasteboard mapping: `UniformTypeIdentifiers`
/// `+[UTType typeWithMIMEType:conformingToType:]` when available, falling back to
/// CoreServices `UTTypeCreatePreferredIdentifierForTag(kUTTagClassMIMEType, ..., kUTTypeData)`
/// so unregistered MIME types still receive a deterministic `dyn.*` UTI.
fn mime_to_uti(mime: &str) -> Option<Retained<NSPasteboardType>> {
    mime_to_uti_uttype(mime).or_else(|| mime_to_uti_core_services(mime))
}

fn mime_to_uti_uttype(mime: &str) -> Option<Retained<NSPasteboardType>> {
    let cls = AnyClass::get(c"UTType")?;
    let ns_mime = NSString::from_str(mime);
    let data_id = NSString::from_str("public.data");
    // SAFETY: `UTType` is Apple's `UniformTypeIdentifiers` class; `typeWithIdentifier:` and
    // `typeWithMIMEType:conformingToType:` return a `UTType` or nil, and `identifier` returns
    // an `NSString`.
    unsafe {
        let data_type: Option<Retained<AnyObject>> = msg_send![cls, typeWithIdentifier: &*data_id];
        let ut: Option<Retained<AnyObject>> = msg_send![cls, typeWithMIMEType: &*ns_mime, conformingToType: data_type.as_deref()];
        let ut = ut?;
        let id: Retained<NSString> = msg_send![&ut, identifier];
        (id.length() > 0).then_some(id)
    }
}

fn mime_to_uti_core_services(mime: &str) -> Option<Retained<NSPasteboardType>> {
    let tag = CFString::from_str(mime);
    // SAFETY: `UTTypeCreatePreferredIdentifierForTag` follows the Create Rule, returning either
    // null or a +1 retained `CFString` which `CFRetained` releases on drop.
    let uti = unsafe {
        let raw = UTTypeCreatePreferredIdentifierForTag(
            kUTTagClassMIMEType,
            (&*tag) as *const CFString,
            kUTTypeData,
        );
        CFRetained::from_raw(std::ptr::NonNull::new(raw)?)
    };
    let s = uti.to_string();
    (!s.is_empty()).then(|| NSString::from_str(&s))
}

/// One pasteboard item per file, with PNG, text, and custom MIME data riding on the first (or
/// alone when there are no files). Explicit custom entries take precedence over built-in types
/// that map to the same UTI.
fn pasteboard_items(start: &DragOutStart) -> Vec<Retained<NSPasteboardItem>> {
    // SAFETY: Foundation and AppKit pasteboard calls with live objects; AppKit's type
    // constants are immutable statics.
    unsafe {
        let item = &start.item;
        let custom: Vec<(Retained<NSPasteboardType>, &[u8])> = item
            .custom_data()
            .filter_map(|(mime, bytes)| Some((mime_to_uti(mime)?, bytes)))
            .collect();
        let overrides = |builtin: &NSPasteboardType| custom.iter().any(|(uti, _)| **uti == *builtin);
        let mut out = Vec::new();
        for (i, path) in item.paths().iter().enumerate() {
            let text = path_text(path);
            let ns_path = NSString::from_str(&text);
            let url = NSURL::fileURLWithPath(&ns_path);
            let Some(url) = url.absoluteString() else { continue };
            let p = NSPasteboardItem::new();
            if i > 0 || !overrides(NSPasteboardTypeFileURL) {
                p.setString_forType(&url, NSPasteboardTypeFileURL);
            }
            if i > 0 || !overrides(NSPasteboardTypeURL) {
                p.setString_forType(&url, NSPasteboardTypeURL);
            }
            if item.plain_text().is_none() && (i > 0 || !overrides(NSPasteboardTypeString)) {
                p.setString_forType(&ns_path, NSPasteboardTypeString);
            }
            out.push(p);
        }
        if item.png_data().is_some() || item.plain_text().is_some() || !custom.is_empty() {
            let p = match out.first() {
                Some(p) => p.clone(),
                None => {
                    out.push(NSPasteboardItem::new());
                    out[0].clone()
                }
            };
            if let Some(png) = item.png_data() && !overrides(NSPasteboardTypePNG) {
                p.setData_forType(&NSData::with_bytes(png), NSPasteboardTypePNG);
            }
            if let Some(text) = item.plain_text() && !overrides(NSPasteboardTypeString) {
                p.setString_forType(&NSString::from_str(text), NSPasteboardTypeString);
            }
            for (uti, bytes) in custom {
                p.setData_forType(&NSData::with_bytes(bytes), &uti);
            }
        }
        out
    }
}

struct PromiseDelegateIvars {
    promise: PromisedFile,
    queue: Retained<NSOperationQueue>,
    cancelled: Arc<AtomicBool>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = AnyThread]
    #[name = "RuneFilePromiseDelegate"]
    #[ivars = PromiseDelegateIvars]
    struct PromiseDelegate;

    // SAFETY: `PromiseDelegate` inherits from `NSObject`, which implements `NSObjectProtocol`.
    unsafe impl NSObjectProtocol for PromiseDelegate {}

    // SAFETY: `PromiseDelegate` is `AnyThread` (`PromisedFile`, `NSOperationQueue`, and
    // `Arc<AtomicBool>` are `Send + Sync`), every method matches AppKit's
    // `NSFilePromiseProviderDelegate` selector ABI, and every Rust callback boundary is guarded
    // with `catch_unwind`.
    unsafe impl NSFilePromiseProviderDelegate for PromiseDelegate {
        #[unsafe(method_id(filePromiseProvider:fileNameForType:))]
        fn file_name_for_type(
            &self,
            _provider: &NSFilePromiseProvider,
            _file_type: &NSString,
        ) -> Retained<NSString> {
            let name = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.ivars().promise.name().to_owned()
            }))
            .unwrap_or_else(|_| "file".to_owned());
            NSString::from_str(&name)
        }

        #[unsafe(method(filePromiseProvider:writePromiseToURL:completionHandler:))]
        fn write_promise_to_url(
            &self,
            _provider: &NSFilePromiseProvider,
            url: &NSURL,
            completion_handler: &block2::DynBlock<dyn Fn(*mut NSError)>,
        ) {
            if self.ivars().cancelled.load(Ordering::Acquire) {
                let err = cancelled_nserror();
                completion_handler.call((Retained::as_ptr(&err) as *mut NSError,));
                return;
            }
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let path = url.to_file_path().ok_or_else(|| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "promised file destination URL is not a file path",
                    )
                })?;
                if self.ivars().cancelled.load(Ordering::Acquire) {
                    return Ok(false);
                }
                self.ivars().promise.fulfill_to(&path).map(|()| true)
            }));
            let err = match result {
                Ok(Ok(true)) => None,
                Ok(Ok(false)) => Some(cancelled_nserror()),
                Ok(Err(e)) => Some(io_error_to_nserror(&e)),
                Err(_) => Some(io_error_to_nserror(&std::io::Error::other(
                    "promised file writer panicked",
                ))),
            };
            let ptr = err
                .as_ref()
                .map_or(std::ptr::null_mut(), |e| Retained::as_ptr(e) as *mut NSError);
            completion_handler.call((ptr,));
        }

        #[unsafe(method_id(operationQueueForFilePromiseProvider:))]
        fn operation_queue(
            &self,
            _provider: &NSFilePromiseProvider,
        ) -> Retained<NSOperationQueue> {
            self.ivars().queue.clone()
        }
    }
);

fn cancelled_nserror() -> Retained<NSError> {
    // SAFETY: `NSCocoaErrorDomain` is an immutable Foundation static; passing `None` for
    // `userInfo` creates a standard `NSUserCancelledError` (`3072`) `NSError`.
    unsafe {
        NSError::errorWithDomain_code_userInfo(NSCocoaErrorDomain, NS_USER_CANCELLED_ERROR, None)
    }
}

fn io_error_to_nserror(err: &std::io::Error) -> Retained<NSError> {
    let code = err.raw_os_error().map_or(5isize, |c| c as isize);
    let desc = NSString::from_str(&err.to_string());
    let desc_obj: &AnyObject = &desc;
    // SAFETY: `NSLocalizedDescriptionKey` and `NSPOSIXErrorDomain` are immutable Foundation
    // statics, and `user_info` maps `NSString` key to `NSString` value as documented by Cocoa.
    unsafe {
        let user_info = NSDictionary::from_slices(&[NSLocalizedDescriptionKey], &[desc_obj]);
        NSError::errorWithDomain_code_userInfo(NSPOSIXErrorDomain, code, Some(&user_info))
    }
}

fn ext_to_uti(ext: &str) -> Option<Retained<NSPasteboardType>> {
    ext_to_uti_uttype(ext).or_else(|| ext_to_uti_core_services(ext))
}

fn ext_to_uti_uttype(ext: &str) -> Option<Retained<NSPasteboardType>> {
    let cls = AnyClass::get(c"UTType")?;
    let ns_ext = NSString::from_str(ext);
    let data_id = NSString::from_str("public.data");
    // SAFETY: `UTType` is Apple's `UniformTypeIdentifiers` class; `typeWithIdentifier:` and
    // `typeWithFilenameExtension:conformingToType:` return a `UTType` or nil, and `identifier`
    // returns an `NSString`.
    unsafe {
        let data_type: Option<Retained<AnyObject>> = msg_send![cls, typeWithIdentifier: &*data_id];
        let ut: Option<Retained<AnyObject>> = msg_send![cls, typeWithFilenameExtension: &*ns_ext, conformingToType: data_type.as_deref()];
        let ut = ut?;
        let id: Retained<NSString> = msg_send![&ut, identifier];
        (id.length() > 0).then_some(id)
    }
}

fn ext_to_uti_core_services(ext: &str) -> Option<Retained<NSPasteboardType>> {
    let tag = CFString::from_str(ext);
    // SAFETY: `UTTypeCreatePreferredIdentifierForTag` follows the Create Rule, returning either
    // null or a +1 retained `CFString` which `CFRetained` releases on drop.
    let uti = unsafe {
        let raw = UTTypeCreatePreferredIdentifierForTag(
            kUTTagClassFilenameExtension,
            (&*tag) as *const CFString,
            kUTTypeData,
        );
        CFRetained::from_raw(std::ptr::NonNull::new(raw)?)
    };
    let s = uti.to_string();
    (!s.is_empty()).then(|| NSString::from_str(&s))
}

/// Resolves the AppKit UTI advertised by `NSFilePromiseProvider`: explicit MIME hint first, then
/// the sanitized filename's extension, falling back to `public.data`.
fn promise_uti(promise: &PromisedFile) -> Retained<NSString> {
    if let Some(mime) = promise.mime_type()
        && let Some(uti) = mime_to_uti(mime)
    {
        return uti;
    }
    if let Some(ext) = std::path::Path::new(promise.name()).extension().and_then(|e| e.to_str())
        && !ext.is_empty()
        && let Some(uti) = ext_to_uti(ext)
    {
        return uti;
    }
    NSString::from_str("public.data")
}

fn promise_provider(
    promise: &PromisedFile,
    queue: Retained<NSOperationQueue>,
    cancelled: Arc<AtomicBool>,
) -> Retained<NSFilePromiseProvider> {
    let alloc = PromiseDelegate::alloc().set_ivars(PromiseDelegateIvars {
        promise: promise.clone(),
        queue,
        cancelled,
    });
    // SAFETY: `PromiseDelegate` inherits directly from `NSObject`; `super.init` initializes it.
    let delegate: Retained<PromiseDelegate> = unsafe { msg_send![super(alloc), init] };
    let file_type = promise_uti(promise);
    let proto = ProtocolObject::from_ref(&*delegate);
    let provider = NSFilePromiseProvider::initWithFileType_delegate(
        NSFilePromiseProvider::alloc(),
        &file_type,
        proto,
    );
    // SAFETY: `NSFilePromiseProvider.delegate` is weak while `userInfo` is a strong property.
    // `PromiseDelegate` holds no reference to `provider`, so storing `delegate` in `userInfo`
    // keeps it alive for the full lifetime of the promise (including async writes after
    // `draggingSession:endedAtPoint:operation:`) with no retain cycle.
    unsafe {
        provider.setUserInfo(Some(proto.as_ref()));
    }
    provider
}

/// Pasteboard writers handed to `NSDraggingItem`: eager `NSPasteboardItem`s followed by one lazy
/// `NSFilePromiseProvider` per promised file.
fn dragging_writers(
    start: &DragOutStart,
    cancelled: &Arc<AtomicBool>,
) -> Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> {
    let mut out: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> = pasteboard_items(start)
        .into_iter()
        .map(ProtocolObject::from_retained)
        .collect();
    if !start.item.promises().is_empty() {
        let queue = NSOperationQueue::new();
        for promise in start.item.promises() {
            out.push(ProtocolObject::from_retained(promise_provider(
                promise,
                queue.clone(),
                Arc::clone(cancelled),
            )));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mask_offers_what_the_item_allows() {
        assert_eq!(mask(&DragItem::new()), NSDragOperation::Copy);
        assert_eq!(mask(&DragItem::new().allow_move()), NSDragOperation::Copy | NSDragOperation::Move);
        assert_eq!(mask(&DragItem::new().operation(DragOperation::Move)), NSDragOperation::Move);
        assert_eq!(mask(&DragItem::new().operation(DragOperation::Link).allow(DragOperation::Copy)), NSDragOperation::Link | NSDragOperation::Copy);
        assert_eq!(mask(&DragItem::new().allow(DragOperation::Ask)), NSDragOperation::Copy);
        assert_eq!(mask(&DragItem::new().operation(DragOperation::Ask)), NSDragOperation::None);
    }

    #[test]
    fn nothing_is_offered_to_the_apps_own_windows() {
        let m = NSDragOperation::Copy | NSDragOperation::Link;
        assert_eq!(mask_in(m, NSDraggingContext::OutsideApplication, false), m);
        assert_eq!(mask_in(m, NSDraggingContext::WithinApplication, false), NSDragOperation::None);
        // `DragItem::within_app` offers the app's own windows the same operations.
        assert_eq!(mask_in(m, NSDraggingContext::WithinApplication, true), m);
        assert_eq!(mask_in(m, NSDraggingContext::OutsideApplication, true), m);
    }

    #[test]
    fn modifier_keys_only_count_when_several_operations_are_offered() {
        assert!(single(mask(&DragItem::new())));
        assert!(!single(mask(&DragItem::new().allow(DragOperation::Link))));
        assert!(!single(mask(&DragItem::new().allow_move())));
    }

    #[test]
    fn operations_map_to_outcomes() {
        assert_eq!(outcome(NSDragOperation::Copy), DragOutcome::Copied);
        assert_eq!(outcome(NSDragOperation::Move), DragOutcome::Moved);
        assert_eq!(outcome(NSDragOperation::Delete), DragOutcome::Moved);
        assert_eq!(outcome(NSDragOperation::Generic), DragOutcome::Moved);
        assert_eq!(outcome(NSDragOperation::Link), DragOutcome::Linked);
        assert_eq!(outcome(NSDragOperation::None), DragOutcome::Cancelled);
    }

    impl AsIvars for std::rc::Rc<Ivars> {
        fn as_ivars(&self) -> &Ivars {
            self
        }
    }

    fn ivars(log: &std::rc::Rc<RefCell<Vec<DragOutcome>>>) -> Ivars {
        let log = log.clone();
        Ivars {
            done: RefCell::new(Some(Box::new(move |o| log.borrow_mut().push(o)))),
            mask: Cell::new(NSDragOperation::Copy),
            within_app: Cell::new(false),
            muted: RefCell::default(),
            phase: Cell::new(SessionPhase::Active),
            cancelled: Arc::new(AtomicBool::new(false)),
            monitor: RefCell::default(),
        }
    }

    #[test]
    fn a_session_that_never_ended_reports_cancelled_once_on_drop() {
        let log = std::rc::Rc::default();
        let iv = ivars(&log);
        let cancelled = Arc::clone(&iv.cancelled);
        drop(iv);
        assert_eq!(*log.borrow(), [DragOutcome::Cancelled]);
        assert!(cancelled.load(Ordering::Acquire), "dropped active session suppresses promises");
    }

    #[test]
    fn an_ended_session_does_not_report_again_on_drop() {
        let log = std::rc::Rc::default();
        let iv = ivars(&log);
        let cancelled = Arc::clone(&iv.cancelled);
        let mut phase = iv.phase.get();
        let out = finish_session(&mut phase, NSDragOperation::Copy, &iv.cancelled).unwrap();
        iv.phase.set(phase);
        let done = iv.done.borrow_mut().take().unwrap();
        report(done, out);
        drop(iv);
        assert_eq!(*log.borrow(), [DragOutcome::Copied]);
        assert!(!cancelled.load(Ordering::Acquire), "accepted drop keeps async promises enabled after source drop");
    }

    #[test]
    fn escape_cancels_active_session_clears_mask_and_reports_cancelled_once() {
        let mut phase = SessionPhase::Active;
        let cancelled = AtomicBool::new(false);
        let offered = NSDragOperation::Copy | NSDragOperation::Move;
        assert_eq!(mask_for(phase, offered, NSDraggingContext::OutsideApplication, false), offered);
        assert_eq!(mask_for(phase, offered, NSDraggingContext::WithinApplication, false), NSDragOperation::None);
        assert_eq!(mask_for(phase, offered, NSDraggingContext::WithinApplication, true), offered);

        assert!(cancel_on_escape(&mut phase, &cancelled));
        assert_eq!(phase, SessionPhase::Escaped);
        assert!(cancelled.load(Ordering::Acquire));
        assert!(!cancel_on_escape(&mut phase, &cancelled), "repeat Escape transition is idempotent");

        // Once escaped, no operation is offered to external or in-app destinations.
        assert_eq!(mask_for(phase, offered, NSDraggingContext::OutsideApplication, false), NSDragOperation::None);
        assert_eq!(mask_for(phase, offered, NSDraggingContext::WithinApplication, true), NSDragOperation::None);

        // Even if AppKit reports a non-None operation in a race, Escaped always settles Cancelled once.
        assert_eq!(finish_session(&mut phase, NSDragOperation::Copy, &cancelled), Some(DragOutcome::Cancelled));
        assert_eq!(phase, SessionPhase::Ended);
        assert!(cancelled.load(Ordering::Acquire));
        assert_eq!(finish_session(&mut phase, NSDragOperation::None, &cancelled), None);
        assert_eq!(drop_session(&mut phase, &cancelled), None);
    }

    #[test]
    fn unaccepted_end_cancels_promises_while_accepted_drop_leaves_them_enabled() {
        let mut phase = SessionPhase::Active;
        let cancelled = AtomicBool::new(false);
        assert_eq!(finish_session(&mut phase, NSDragOperation::None, &cancelled), Some(DragOutcome::Cancelled));
        assert!(cancelled.load(Ordering::Acquire));

        let mut ok_phase = SessionPhase::Active;
        let ok_cancelled = AtomicBool::new(false);
        assert_eq!(finish_session(&mut ok_phase, NSDragOperation::Copy, &ok_cancelled), Some(DragOutcome::Copied));
        assert!(!ok_cancelled.load(Ordering::Acquire));
        assert_eq!(drop_session(&mut ok_phase, &ok_cancelled), None);
        assert!(!ok_cancelled.load(Ordering::Acquire));
        assert!(!cancel_on_escape(&mut ok_phase, &ok_cancelled));
        assert!(!ok_cancelled.load(Ordering::Acquire));
    }

    #[test]
    fn escape_filter_swallows_drag_cancel_press_repeats_and_release_only() {
        let mut eat_up = false;
        assert_eq!(step_escape_filter(None, &mut eat_up, true, false), EscapeDecision::PassThrough);
        assert_eq!(step_escape_filter(None, &mut eat_up, false, false), EscapeDecision::PassThrough);

        // Pressing Escape during an active drag consumes and requests cancellation.
        assert_eq!(
            step_escape_filter(Some(SessionPhase::Active), &mut eat_up, true, false),
            EscapeDecision::Consume { cancel_active: true },
        );
        assert!(eat_up);

        // Auto-repeat while still Escaped or after Ended is swallowed; release clears the latch.
        assert_eq!(
            step_escape_filter(Some(SessionPhase::Escaped), &mut eat_up, true, true),
            EscapeDecision::Consume { cancel_active: false },
        );
        assert_eq!(
            step_escape_filter(Some(SessionPhase::Ended), &mut eat_up, true, true),
            EscapeDecision::Consume { cancel_active: false },
        );
        assert_eq!(
            step_escape_filter(Some(SessionPhase::Ended), &mut eat_up, false, false),
            EscapeDecision::Consume { cancel_active: false },
        );
        assert!(!eat_up);

        // Next Escape after the drag ended passes through normally.
        assert_eq!(
            step_escape_filter(Some(SessionPhase::Ended), &mut eat_up, true, false),
            EscapeDecision::PassThrough,
        );

        // Lost KeyUp recovery: a fresh non-repeat Escape press after Ended clears a stale latch.
        eat_up = true;
        assert_eq!(
            step_escape_filter(Some(SessionPhase::Ended), &mut eat_up, true, false),
            EscapeDecision::PassThrough,
        );
        assert!(!eat_up);
    }

    #[test]
    fn escape_filter_passes_fresh_non_repeat_escape_through_while_escaped() {
        let mut eat_up = true;
        // Auto-repeat of the cancelling press is consumed while Escaped.
        assert_eq!(
            step_escape_filter(Some(SessionPhase::Escaped), &mut eat_up, true, true),
            EscapeDecision::Consume { cancel_active: false },
        );
        assert!(eat_up);
        // Matching KeyUp clears the latch and is consumed.
        assert_eq!(
            step_escape_filter(Some(SessionPhase::Escaped), &mut eat_up, false, false),
            EscapeDecision::Consume { cancel_active: false },
        );
        assert!(!eat_up);
        // A fresh non-repeat Escape press while still Escaped must pass through to the app.
        assert_eq!(
            step_escape_filter(Some(SessionPhase::Escaped), &mut eat_up, true, false),
            EscapeDecision::PassThrough,
        );
        assert!(!eat_up);
        // Its repeats and release also pass through once unlatched.
        assert_eq!(
            step_escape_filter(Some(SessionPhase::Escaped), &mut eat_up, true, true),
            EscapeDecision::PassThrough,
        );
        assert_eq!(
            step_escape_filter(Some(SessionPhase::Escaped), &mut eat_up, false, false),
            EscapeDecision::PassThrough,
        );
        // Even if the cancelling KeyUp was lost, a fresh non-repeat press in Escaped clears the
        // stale latch and passes through instead of swallowing future Escapes.
        eat_up = true;
        assert_eq!(
            step_escape_filter(Some(SessionPhase::Escaped), &mut eat_up, true, false),
            EscapeDecision::PassThrough,
        );
        assert!(!eat_up);
    }

    #[test]
    fn stale_drag_auto_cleans_and_passes_escape_through_when_mouse_button_is_up() {
        // 1. Stale Active session encountered via `consume_escape_on` with mouse button up.
        let log = std::rc::Rc::default();
        let kept = std::rc::Rc::new(ivars(&log));
        let slot = RefCell::new(Some(std::rc::Rc::clone(&kept)));
        let eat = Cell::new(false);
        let ts = Cell::new(None);

        assert!(!consume_escape_on(&slot, &eat, &ts, Some(20), true, false, || false));
        assert!(slot.borrow().is_some(), "stale Source must stay alive in LIVE until next drag");
        assert_eq!(kept.phase.get(), SessionPhase::Ended);
        assert!(kept.cancelled.load(Ordering::Acquire));
        assert!(kept.done.borrow().is_none());
        assert!(!eat.get());
        assert_eq!(*log.borrow(), [DragOutcome::Cancelled]);
        assert_eq!(mask_for(kept.phase.get(), NSDragOperation::Copy, NSDraggingContext::OutsideApplication, false), NSDragOperation::None);
        // Late AppKit `ended` callback (e.g. after a slide-back animation) is a safe no-op.
        kept.finish(NSDragOperation::Copy);
        kept.finish(NSDragOperation::None);
        assert_eq!(kept.phase.get(), SessionPhase::Ended);
        assert!(kept.cancelled.load(Ordering::Acquire));
        assert_eq!(*log.borrow(), [DragOutcome::Cancelled]);
        // Subsequent replacement in `begin_in` and drop do not double-report.
        if let Some(prev) = slot.take() { prev.cancel_stale(); }
        drop(kept);
        assert_eq!(*log.borrow(), [DragOutcome::Cancelled], "drop after stale cleanup must not double-report");

        // 2. Stale Active session encountered via `detect_escape_on` (local monitor) with mouse up.
        let log2 = std::rc::Rc::default();
        let kept2 = std::rc::Rc::new(ivars(&log2));
        let slot2 = RefCell::new(Some(std::rc::Rc::clone(&kept2)));
        let eat2 = Cell::new(false);
        let ts2 = Cell::new(None);

        detect_escape_on(&slot2, &eat2, &ts2, Some(30), || false);
        assert!(slot2.borrow().is_some(), "stale Source must stay alive in LIVE until next drag");
        assert_eq!(kept2.phase.get(), SessionPhase::Ended);
        assert!(kept2.cancelled.load(Ordering::Acquire));
        assert!(kept2.done.borrow().is_none());
        assert!(!eat2.get());
        assert_eq!(ts2.get(), None);
        assert_eq!(*log2.borrow(), [DragOutcome::Cancelled]);
        // Late AppKit `ended` callback is a safe no-op while the inert Source stays in LIVE.
        kept2.finish(NSDragOperation::Copy);
        assert_eq!(kept2.phase.get(), SessionPhase::Ended);
        assert!(kept2.cancelled.load(Ordering::Acquire));
        assert_eq!(*log2.borrow(), [DragOutcome::Cancelled]);
        // The same Escape press reaches winit and passes through cleanly.
        assert!(!consume_escape_on(&slot2, &eat2, &ts2, Some(30), true, false, || false));
        if let Some(prev) = slot2.take() { prev.cancel_stale(); }
        drop(kept2);
        assert_eq!(*log2.borrow(), [DragOutcome::Cancelled]);
    }

    #[test]
    fn live_drag_escape_swallows_cancelling_press_and_release_but_passes_fresh_escape() {
        let log = std::rc::Rc::default();
        let kept = std::rc::Rc::new(ivars(&log));
        let slot = RefCell::new(Some(std::rc::Rc::clone(&kept)));
        let eat = Cell::new(false);
        let ts = Cell::new(None);

        // Local monitor observes Escape during a live drag (mouse button down).
        detect_escape_on(&slot, &eat, &ts, Some(10), || true);
        assert_eq!(kept.phase.get(), SessionPhase::Escaped);
        assert!(kept.cancelled.load(Ordering::Acquire));
        assert!(eat.get());
        assert_eq!(ts.get(), Some(10));
        assert!(log.borrow().is_empty(), "live Escaped session waits for ended or mouse-up");

        // If AppKit also forwards that exact cancelling KeyDown to winit, it is swallowed once.
        assert!(consume_escape_on(&slot, &eat, &ts, Some(10), true, false, || true));
        assert_eq!(ts.get(), None);
        assert!(eat.get());

        // Auto-repeat and matching release are swallowed while still Escaped.
        assert!(consume_escape_on(&slot, &eat, &ts, Some(11), true, true, || true));
        assert!(consume_escape_on(&slot, &eat, &ts, Some(12), false, false, || true));
        assert!(!eat.get());

        // A fresh non-repeat Escape press while still Escaped passes through (even with mouse down).
        detect_escape_on(&slot, &eat, &ts, Some(13), || true);
        assert!(!eat.get(), "second Escape in Escaped state must not re-arm latch");
        assert!(!consume_escape_on(&slot, &eat, &ts, Some(13), true, false, || true));

        // Releasing the mouse while Escaped auto-cleans the session on the next Escape event,
        // while still swallowing a latched matching KeyUp if Escape was held across mouse-up.
        eat.set(true);
        assert!(consume_escape_on(&slot, &eat, &ts, Some(14), false, false, || false));
        assert!(slot.borrow().is_some(), "cancelled Source must stay alive in LIVE until next drag");
        assert_eq!(kept.phase.get(), SessionPhase::Ended);
        assert!(kept.cancelled.load(Ordering::Acquire));
        assert!(!eat.get());
        assert_eq!(*log.borrow(), [DragOutcome::Cancelled]);
        // Late AppKit `ended` callback after mouse-up is a safe no-op.
        kept.finish(NSDragOperation::Copy);
        assert_eq!(*log.borrow(), [DragOutcome::Cancelled]);
        assert!(!consume_escape_on(&slot, &eat, &ts, Some(15), true, false, || false));
    }

    #[test]
    fn a_panicking_end_callback_does_not_unwind() {
        report(Box::new(|_| panic!("boom")), DragOutcome::Cancelled);
    }

    #[test]
    fn mime_to_uti_maps_standard_and_custom_types() {
        assert_eq!(mime_to_uti("image/png").map(|s| s.to_string()).as_deref(), Some("public.png"));
        assert_eq!(mime_to_uti("text/html").map(|s| s.to_string()).as_deref(), Some("public.html"));
        let gnome_a = mime_to_uti("x-special/gnome-copied-files").expect("gnome UTI").to_string();
        let gnome_b = mime_to_uti("x-special/gnome-copied-files").expect("deterministic UTI").to_string();
        assert_eq!(gnome_a, gnome_b, "dynamic UTI must be deterministic");
        assert!(gnome_a.starts_with("dyn."), "unregistered MIME should synthesize dyn.* UTI, got {gnome_a}");
        let kde = mime_to_uti("application/x-kde-cutselection").expect("kde UTI").to_string();
        assert!(kde.starts_with("dyn."), "got {kde}");
        assert_ne!(gnome_a, kde);
        let uri_list = mime_to_uti("text/uri-list").expect("uri-list UTI").to_string();
        assert!(!uri_list.is_empty());
    }

    fn start_for(item: DragItem) -> DragOutStart {
        DragOutStart { path: "row".into(), item, rect: [0.0, 0.0, 100.0, 24.0], bounds: [0.0, 0.0, 100.0, 24.0], press: (10.0, 10.0) }
    }

    #[test]
    fn pasteboard_items_round_trip_custom_mime_data_on_private_pasteboard() {
        let Some(pb) = crate::clipboard::macos::test_pasteboard::unique() else { return };
        let item = DragItem::new()
            .data("text/uri-list", "sftp://host/file.txt\r\n")
            .data("x-special/gnome-copied-files", "copy\nsftp://host/file.txt")
            .data("application/x-kde-cutselection", b"0".as_slice())
            .data("application/x-rune-test-id", b"drag-42".as_slice());
        let items = pasteboard_items(&start_for(item));
        assert_eq!(items.len(), 1);
        let objects: Vec<Retained<ProtocolObject<dyn objc2_app_kit::NSPasteboardWriting>>> =
            items.into_iter().map(ProtocolObject::from_retained).collect();
        pb.clearContents();
        assert!(pb.writeObjects(&NSArray::from_retained_slice(&objects)));
        for (mime, expected) in [
            ("text/uri-list", b"sftp://host/file.txt\r\n".as_slice()),
            ("x-special/gnome-copied-files", b"copy\nsftp://host/file.txt".as_slice()),
            ("application/x-kde-cutselection", b"0".as_slice()),
            ("application/x-rune-test-id", b"drag-42".as_slice()),
        ] {
            let uti = mime_to_uti(mime).expect("UTI");
            let got = pb.dataForType(&uti).expect("round-tripped data").to_vec();
            assert_eq!(got, expected, "mismatch for {mime} ({uti})");
        }
    }

    #[test]
    fn pasteboard_items_let_custom_data_override_builtin_png_and_ride_on_first_file() {
        let Some(pb) = crate::clipboard::macos::test_pasteboard::unique() else { return };
        let item = DragItem::new()
            .file("/tmp/first.txt")
            .file("/tmp/second.txt")
            .png(b"builtin-png".as_slice())
            .data("image/png", b"override-png".as_slice())
            .data("application/x-kde-cutselection", b"0".as_slice());
        let items = pasteboard_items(&start_for(item));
        assert_eq!(items.len(), 2);
        let objects: Vec<Retained<ProtocolObject<dyn objc2_app_kit::NSPasteboardWriting>>> =
            items.into_iter().map(ProtocolObject::from_retained).collect();
        pb.clearContents();
        assert!(pb.writeObjects(&NSArray::from_retained_slice(&objects)));
        let written = pb.pasteboardItems().expect("pasteboard items");
        assert_eq!(written.count(), 2);
        let first = written.objectAtIndex(0);
        let second = written.objectAtIndex(1);
        let kde_uti = mime_to_uti("application/x-kde-cutselection").expect("kde UTI");
        // SAFETY: `NSPasteboardTypePNG` and `NSPasteboardTypeFileURL` are immutable AppKit statics.
        unsafe {
            assert_eq!(first.dataForType(NSPasteboardTypePNG).map(|d| d.to_vec()), Some(b"override-png".to_vec()));
            assert!(first.stringForType(NSPasteboardTypeFileURL).is_some());
            assert_eq!(first.dataForType(&kde_uti).map(|d| d.to_vec()), Some(b"0".to_vec()));
            assert!(second.stringForType(NSPasteboardTypeFileURL).is_some());
            assert!(second.dataForType(&kde_uti).is_none(), "custom data rides on the first item only");
        }
    }

    #[test]
    fn promise_uti_resolves_mime_extension_and_fallback() {
        let by_mime = PromisedFile::bytes("blob.bin", || Ok(Vec::new())).mime("application/pdf");
        assert_eq!(promise_uti(&by_mime).to_string(), "com.adobe.pdf");

        let by_ext = PromisedFile::bytes("photo.png", || Ok(Vec::new()));
        assert_eq!(promise_uti(&by_ext).to_string(), "public.png");

        let fallback = PromisedFile::bytes("README", || Ok(Vec::new()));
        assert_eq!(promise_uti(&fallback).to_string(), "public.data");
    }

    #[test]
    fn promise_provider_delegate_selectors_lazy_cancel_write_and_error() {
        use std::sync::{Mutex, atomic::AtomicUsize};

        // 1. Cancelled drag (dropped provider) never invokes writer.
        let cancel_calls = Arc::new(AtomicUsize::new(0));
        let cancel_calls_c = Arc::clone(&cancel_calls);
        let cancel_promise = PromisedFile::bytes("../../never.txt", move || {
            cancel_calls_c.fetch_add(1, Ordering::SeqCst);
            Ok(b"nope".to_vec())
        });
        let queue = NSOperationQueue::new();
        let active = Arc::new(AtomicBool::new(false));
        let provider = promise_provider(&cancel_promise, queue.clone(), Arc::clone(&active));
        let delegate = provider.delegate().expect("delegate retained via userInfo");
        assert!(delegate.respondsToSelector(sel!(filePromiseProvider:fileNameForType:)));
        assert!(delegate.respondsToSelector(sel!(filePromiseProvider:writePromiseToURL:completionHandler:)));
        assert!(delegate.respondsToSelector(sel!(operationQueueForFilePromiseProvider:)));
        let uti = provider.fileType();
        // SAFETY: invoking our own `NSFilePromiseProviderDelegate` selectors with live objects.
        let reported_name: Retained<NSString> = unsafe {
            msg_send![&*delegate, filePromiseProvider: &*provider, fileNameForType: &*uti]
        };
        assert_eq!(reported_name.to_string(), "never.txt");
        drop(delegate);
        drop(provider);
        assert_eq!(cancel_calls.load(Ordering::SeqCst), 0, "cancel must never invoke writer");

        // 2. Write succeeds lazily once and passes null NSError to completionHandler.
        let tmp = std::env::temp_dir().join(format!("rune-mac-promise-ok-{}.txt", std::process::id()));
        std::fs::remove_file(&tmp).ok();
        let write_calls = Arc::new(AtomicUsize::new(0));
        let write_calls_c = Arc::clone(&write_calls);
        let ok_promise = PromisedFile::new("ok.txt", move |dest| {
            write_calls_c.fetch_add(1, Ordering::SeqCst);
            std::fs::write(dest, b"hello mac")
        });
        let provider = promise_provider(&ok_promise, queue.clone(), Arc::clone(&active));
        let delegate = provider.delegate().expect("delegate");
        let dest_url = NSURL::fileURLWithPath(&NSString::from_str(&tmp.to_string_lossy()));
        let got_err: Arc<Mutex<Option<bool>>> = Arc::new(Mutex::new(None));
        let got_err_c = Arc::clone(&got_err);
        let block = block2::RcBlock::new(move |err: *mut NSError| {
            *got_err_c.lock().unwrap() = Some(!err.is_null());
        });
        // SAFETY: calling our delegate's write selector with a live file URL and completion block.
        unsafe {
            let _: () = msg_send![&*delegate, filePromiseProvider: &*provider, writePromiseToURL: &*dest_url, completionHandler: &*block];
        }
        assert_eq!(*got_err.lock().unwrap(), Some(false));
        assert_eq!(write_calls.load(Ordering::SeqCst), 1);
        assert_eq!(std::fs::read(&tmp).unwrap(), b"hello mac");
        std::fs::remove_file(&tmp).ok();

        // 3. Failing writer reports non-null NSError and calls on_error once.
        let err_logged = Arc::new(AtomicUsize::new(0));
        let err_logged_c = Arc::clone(&err_logged);
        let fail_promise = PromisedFile::new("fail.txt", |_| {
            Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied"))
        })
        .on_error(move |_| {
            err_logged_c.fetch_add(1, Ordering::SeqCst);
        });
        let provider = promise_provider(&fail_promise, queue, active);
        let delegate = provider.delegate().expect("delegate");
        let got_err2: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let got_err2_c = Arc::clone(&got_err2);
        let block2 = block2::RcBlock::new(move |err: *mut NSError| {
            // SAFETY: when non-null, `err` points to the live `NSError` created by our delegate.
            let msg = unsafe { err.as_ref().map(|e| e.localizedDescription().to_string()) };
            *got_err2_c.lock().unwrap() = msg;
        });
        // SAFETY: calling our delegate's write selector with a live file URL and completion block.
        unsafe {
            let _: () = msg_send![&*delegate, filePromiseProvider: &*provider, writePromiseToURL: &*dest_url, completionHandler: &*block2];
        }
        assert!(got_err2.lock().unwrap().as_deref().is_some_and(|s| s.contains("denied")));
        assert_eq!(err_logged.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn promise_provider_suppresses_write_when_session_cancelled_by_escape() {
        use std::sync::{Mutex, atomic::AtomicUsize};

        let tmp = std::env::temp_dir().join(format!("rune-mac-promise-esc-{}.txt", std::process::id()));
        std::fs::remove_file(&tmp).ok();

        let write_calls = Arc::new(AtomicUsize::new(0));
        let write_calls_c = Arc::clone(&write_calls);
        let err_calls = Arc::new(AtomicUsize::new(0));
        let err_calls_c = Arc::clone(&err_calls);
        let promise = PromisedFile::new("escaped.txt", move |dest| {
            write_calls_c.fetch_add(1, Ordering::SeqCst);
            std::fs::write(dest, b"should never be written")
        })
        .on_error(move |_| {
            err_calls_c.fetch_add(1, Ordering::SeqCst);
        });

        let queue = NSOperationQueue::new();
        let cancelled = Arc::new(AtomicBool::new(false));
        let provider = promise_provider(&promise, queue, Arc::clone(&cancelled));
        let delegate = provider.delegate().expect("delegate");

        // Escape flips the session's shared cancellation flag before drop fulfillment.
        let mut phase = SessionPhase::Active;
        assert!(cancel_on_escape(&mut phase, &cancelled));

        let dest_url = NSURL::fileURLWithPath(&NSString::from_str(&tmp.to_string_lossy()));
        let seen: Arc<Mutex<Option<(String, isize)>>> = Arc::new(Mutex::new(None));
        let seen_c = Arc::clone(&seen);
        let block = block2::RcBlock::new(move |err: *mut NSError| {
            // SAFETY: `err` is the live `NSError` created by `cancelled_nserror()`.
            let info = unsafe { err.as_ref().map(|e| (e.domain().to_string(), e.code())) };
            *seen_c.lock().unwrap() = info;
        });
        // SAFETY: invoking our delegate's write selector with a live file URL and completion block.
        unsafe {
            let _: () = msg_send![&*delegate, filePromiseProvider: &*provider, writePromiseToURL: &*dest_url, completionHandler: &*block];
        }
        // SAFETY: `NSCocoaErrorDomain` is an immutable Foundation static.
        let expected_domain = unsafe { NSCocoaErrorDomain }.to_string();
        assert_eq!(*seen.lock().unwrap(), Some((expected_domain, NS_USER_CANCELLED_ERROR)));
        assert_eq!(write_calls.load(Ordering::SeqCst), 0, "Escape-cancelled promise must never run writer");
        assert_eq!(err_calls.load(Ordering::SeqCst), 0, "Escape cancel must not fire on_error");
        assert!(!tmp.exists(), "Escape-cancelled promise must not write destination file");
    }

    #[test]
    fn dragging_writers_include_promised_files_alongside_eager_items() {
        let item = DragItem::new()
            .text("caption")
            .promise_bytes("first.pdf", || Ok(b"1".to_vec()))
            .promise_bytes("second.txt", || Ok(b"2".to_vec()));
        let cancelled = Arc::new(AtomicBool::new(false));
        let writers = dragging_writers(&start_for(item), &cancelled);
        assert_eq!(writers.len(), 3, "1 pasteboard item + 2 file promise providers");
    }
}

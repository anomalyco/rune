use super::escape::EscapeMonitor;
use super::{Muted, unmute};
use crate::drag_out::{DragItem, DragOperation, DragOutcome};
use rune_core::color::Color;
use rune_objc::app_kit::{NSDragOperation, NSDraggingContext, NSDraggingSession, NSWindow};
use rune_objc::runtime::objc_getProtocol;
use rune_objc::{
    AnyObject, BOOL, Class, Imp, NSPoint, Retained, Sel, class, ivar_ptr_mut, msg_send,
    msg_send_super, objc_bool, register_once, sel,
};
use std::cell::{Cell, RefCell};
use std::ffi::{CStr, c_void};
use std::mem;
use std::ptr;
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicBool, Ordering},
};

pub(super) type Done = Box<dyn FnOnce(DragOutcome)>;

const IVAR_NAME: &CStr = c"_ivars";
static SOURCE_CLS: OnceLock<&'static Class> = OnceLock::new();

#[cfg(target_arch = "aarch64")]
const IGNORE_MODIFIERS_ENC: &CStr = c"B@:@";
#[cfg(not(target_arch = "aarch64"))]
const IGNORE_MODIFIERS_ENC: &CStr = c"c@:@";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SessionPhase {
    Active,
    Escaped,
    Ended,
}

/// Tracks a window held in `ignoresMouseEvents = true` mode for an outgoing drag session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PassthroughState {
    pub(super) window_addr: usize,
    pub(super) restore_ignores_mouse: bool,
}

impl PassthroughState {
    /// Returns `true` when `phase` is still live and `query_addr` matches this held window,
    /// recording `desired_ignore` as the value to restore when the session settles.
    pub(super) fn hold(
        &mut self,
        phase: SessionPhase,
        query_addr: usize,
        desired_ignore: bool,
    ) -> bool {
        if phase == SessionPhase::Ended || self.window_addr != query_addr {
            return false;
        }
        self.restore_ignores_mouse = desired_ignore;
        true
    }
}

/// A non-activating source panel whose `ignoresMouseEvents` was temporarily set to `true` while
/// an outgoing drag session runs, preventing macOS's ~0.75 s drag-hover auto-raise from bringing
/// the panel's app to the front during a slow drag.
pub(super) struct PanelPassthrough {
    window: Retained<NSWindow>,
    state: PassthroughState,
}

impl PanelPassthrough {
    pub(super) fn new(window: Retained<NSWindow>) -> Self {
        let window_addr = window.as_objc_ptr().addr();
        Self {
            window,
            state: PassthroughState {
                window_addr,
                restore_ignores_mouse: false,
            },
        }
    }

    pub(super) fn hold(
        &mut self,
        phase: SessionPhase,
        window: &NSWindow,
        desired_ignore: bool,
    ) -> bool {
        self.state
            .hold(phase, window.as_objc_ptr().addr(), desired_ignore)
    }

    pub(super) fn restore(self) {
        self.window
            .set_ignores_mouse_events(self.state.restore_ignores_mouse);
    }
}

pub(super) struct Ivars {
    pub(super) done: RefCell<Option<Done>>,
    pub(super) mask: Cell<NSDragOperation>,
    /// The app's own windows are offered the drag too (`DragItem::within_app`).
    pub(super) within_app: Cell<bool>,
    /// The app's windows that stop taking drops while this session runs, with the types each
    /// had registered.
    pub(super) muted: RefCell<Muted>,
    /// Non-activating source panel temporarily ignoring mouse events for this session.
    pub(super) passthrough: RefCell<Option<PanelPassthrough>>,
    /// Explicit lifecycle phase (`Active` -> `Escaped` -> `Ended`).
    pub(super) phase: Cell<SessionPhase>,
    /// Shared cancellation flag checked by `RuneFilePromiseDelegate` on its background
    /// `NSOperationQueue` so cancelled sessions never invoke `PromisedFile::fulfill_to`.
    pub(super) cancelled: Arc<AtomicBool>,
    /// Local `KeyDown` monitor installed while this drag session is live.
    pub(super) monitor: RefCell<EscapeMonitor>,
    /// Live `NSDraggingSession` retained while active so `set_drag_image` can update its items.
    pub(super) session: RefCell<Option<Retained<NSDraggingSession>>>,
    /// Address of the originating `NSView` so updates only affect the owning window's session.
    pub(super) origin_view: Cell<usize>,
    /// Originating element bounds in window points (for `DragImage::frame` on updates).
    pub(super) bounds: Cell<[f32; 4]>,
    /// Originating press location in window points (for `DragImage::frame` on updates).
    pub(super) press: Cell<(f32, f32)>,
    /// Optional opaque backing colour from `DragItem::opaque`.
    pub(super) backing: Cell<Option<Color>>,
}

/// Runs the end callback, which must not unwind into AppKit.
pub(super) fn report(done: Done, outcome: DragOutcome) {
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| done(outcome))).is_err() {
        eprintln!("rune: drag end callback panicked");
    }
}

impl Ivars {
    fn settle(&self, out: Option<DragOutcome>) {
        let monitor = std::mem::take(&mut *self.monitor.borrow_mut());
        let muted = std::mem::take(&mut *self.muted.borrow_mut());
        let passthrough = self.passthrough.borrow_mut().take();
        let _session = self.session.borrow_mut().take();
        let done = self.done.borrow_mut().take();
        drop(monitor);
        unmute(muted);
        if let Some(passthrough) = passthrough {
            passthrough.restore();
        }
        if let (Some(done), Some(out)) = (done, out) {
            report(done, out);
        }
    }

    pub(super) fn finish(&self, operation: NSDragOperation) {
        let mut phase = self.phase.get();
        let out = finish_session(&mut phase, operation, &self.cancelled);
        self.phase.set(phase);
        self.settle(out);
    }

    pub(super) fn cancel_stale(&self) {
        let mut phase = self.phase.get();
        let out = drop_session(&mut phase, &self.cancelled);
        self.phase.set(phase);
        self.settle(out);
    }

    pub(super) fn cancel_active(&self) -> bool {
        let mut phase = self.phase.get();
        let transitioned = cancel_on_escape(&mut phase, &self.cancelled);
        if transitioned {
            self.phase.set(phase);
        }
        transitioned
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
        drop(self.session.get_mut().take());
        if let Some(passthrough) = self.passthrough.get_mut().take() {
            passthrough.restore();
        }
        if let (Some(done), Some(out)) = (self.done.get_mut().take(), out) {
            report(done, out);
        }
    }
}

/// # Safety
///
/// `this` must be a live `RuneDragOutSource` instance accessed on the macOS main thread whose
/// `_ivars` slot was zeroed by `+alloc` or initialized once with a `Box<Ivars>` pointer.
unsafe fn source_ivars<'a>(this: *mut AnyObject) -> Option<&'a Ivars> {
    // SAFETY: caller guarantees `this` is a live `RuneDragOutSource` on the main thread.
    let slot = unsafe { ivar_ptr_mut::<*mut c_void>(this, IVAR_NAME)? };
    // SAFETY: `_ivars` holds null or the `Box<Ivars>` pointer installed in `Source::new`.
    let raw = unsafe { ptr::read(slot) }.cast::<Ivars>();
    // SAFETY: `raw` remains valid until `dealloc` runs at refcount zero.
    unsafe { raw.as_ref() }
}

unsafe extern "C-unwind" fn dragging_mask(
    this: *mut AnyObject,
    _cmd: Sel,
    _session: *mut AnyObject,
    context: NSDraggingContext,
) -> NSDragOperation {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `this` is a live `RuneDragOutSource` invoked by AppKit on the main thread.
        unsafe { source_ivars(this) }.map_or(NSDragOperation::None, |ivars| {
            mask_for(
                ivars.phase.get(),
                ivars.mask.get(),
                context,
                ivars.within_app.get(),
            )
        })
    }))
    .unwrap_or(NSDragOperation::None)
}

unsafe extern "C-unwind" fn dragging_ended(
    this: *mut AnyObject,
    _cmd: Sel,
    _session: *mut AnyObject,
    _point: NSPoint,
    operation: NSDragOperation,
) {
    // Retain `this` across `finish` so a re-entrant `done` callback replacing `LIVE` cannot drop
    // `Ivars` while `settle` is still unwinding its stack frame.
    // SAFETY: `this` is a live `RuneDragOutSource` invoked by AppKit on the main thread.
    let _keep = unsafe { Retained::retain_raw(this) };
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `this` is kept alive by `_keep` for the duration of `finish`.
        if let Some(ivars) = unsafe { source_ivars(this) } {
            ivars.finish(operation);
        }
    }))
    .is_err()
    {
        eprintln!("rune: drag-out ended callback panicked");
    }
}

unsafe extern "C-unwind" fn ignore_modifiers(
    this: *mut AnyObject,
    _cmd: Sel,
    _session: *mut AnyObject,
) -> BOOL {
    let ignore = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `this` is a live `RuneDragOutSource` invoked by AppKit on the main thread.
        unsafe { source_ivars(this) }
            .is_some_and(|ivars| ivars.phase.get() != SessionPhase::Active || single(ivars.mask.get()))
    }))
    .unwrap_or(true);
    objc_bool(ignore)
}

unsafe extern "C-unwind" fn dealloc(this: *mut AnyObject, _cmd: Sel) {
    // SAFETY: `this` is a `RuneDragOutSource` being deallocated; `_ivars` holds null or the
    // `Box::into_raw` pointer installed once in `Source::new`.
    let raw = unsafe {
        ivar_ptr_mut::<*mut c_void>(this, IVAR_NAME)
            .map_or(ptr::null_mut(), |slot| ptr::replace(slot, ptr::null_mut()))
    };
    if !raw.is_null()
        && std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // SAFETY: `raw` was produced by `Box::into_raw` in `Source::new` and taken once.
            unsafe { drop(Box::from_raw(raw.cast::<Ivars>())) };
        }))
        .is_err()
    {
        eprintln!("rune: drag-out source dealloc panicked");
    }
    // SAFETY: `this` is a live `RuneDragOutSource` subclassing `NSObject`.
    unsafe {
        let (): () = msg_send_super![this, class!(NSObject), dealloc];
    }
}

fn source_class() -> &'static Class {
    register_once(&SOURCE_CLS, class!(NSObject), c"RuneDragOutSource", |builder| {
        // SAFETY: `objc_getProtocol` returns null or a `'static` protocol descriptor.
        let proto = unsafe { objc_getProtocol(c"NSDraggingSource".as_ptr()) };
        // SAFETY: non-null protocol descriptors live for `'static`.
        if let Some(proto) = unsafe { proto.as_ref() } {
            builder.add_protocol(proto);
        }
        // SAFETY: `_ivars` stores a raw `*mut c_void` matching Objective-C encoding `^v`.
        assert!(unsafe { builder.add_ivar::<*mut c_void>(IVAR_NAME, c"^v") });
        // SAFETY: each `extern "C-unwind"` function pointer matches its selector's ABI and
        // Objective-C type encoding.
        unsafe {
            let mask_imp = mem::transmute::<
                unsafe extern "C-unwind" fn(
                    *mut AnyObject,
                    Sel,
                    *mut AnyObject,
                    NSDraggingContext,
                ) -> NSDragOperation,
                Imp,
            >(dragging_mask);
            assert!(builder.add_method(
                sel!(draggingSession:sourceOperationMaskForDraggingContext:),
                mask_imp,
                c"Q@:@q",
            ));
            let ended_imp = mem::transmute::<
                unsafe extern "C-unwind" fn(
                    *mut AnyObject,
                    Sel,
                    *mut AnyObject,
                    NSPoint,
                    NSDragOperation,
                ),
                Imp,
            >(dragging_ended);
            assert!(builder.add_method(
                sel!(draggingSession:endedAtPoint:operation:),
                ended_imp,
                c"v@:@{CGPoint=dd}Q",
            ));
            let ignore_imp = mem::transmute::<
                unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> BOOL,
                Imp,
            >(ignore_modifiers);
            assert!(builder.add_method(
                sel!(ignoreModifierKeysForDraggingSession:),
                ignore_imp,
                IGNORE_MODIFIERS_ENC,
            ));
            let dealloc_imp =
                mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel), Imp>(dealloc);
            assert!(builder.add_method(sel!(dealloc), dealloc_imp, c"v@:"));
        }
    })
}

/// Owned main-thread handle to a `RuneDragOutSource` Objective-C instance implementing
/// `NSDraggingSource`.
#[derive(Clone)]
pub(super) struct Source(Retained<AnyObject>);

impl Source {
    /// Allocates and initializes a `RuneDragOutSource` on the macOS main thread.
    pub(super) fn new(ivars: Ivars) -> Self {
        let cls = source_class();
        // SAFETY: `cls` is a registered `NSObject` subclass (`RuneDragOutSource`) whose
        // `+alloc`/`-init` returns an owned `+1` instance on the main thread.
        let raw: *mut AnyObject = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, init]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        let inner = unsafe { Retained::from_retained(raw) }.expect("RuneDragOutSource init failed");
        let boxed = Box::into_raw(Box::new(ivars));
        // SAFETY: `_ivars` is a registered `*mut c_void` ivar on `RuneDragOutSource`, initialized
        // once here on the main thread and freed in `dealloc`.
        unsafe {
            let slot = ivar_ptr_mut::<*mut c_void>(inner.as_ptr(), IVAR_NAME)
                .expect("RuneDragOutSource missing _ivars ivar");
            ptr::write(slot, boxed.cast::<c_void>());
        }
        Self(inner)
    }

    pub(super) fn as_any_object(&self) -> &AnyObject {
        &self.0
    }

    pub(super) fn ivars(&self) -> &Ivars {
        // SAFETY: `self.0` keeps the `RuneDragOutSource` alive on the main thread (`Source` is
        // `!Send`/`!Sync`) and `Source::new` always initializes `_ivars`.
        unsafe { source_ivars(self.0.as_ptr()) }.expect("RuneDragOutSource missing _ivars")
    }
}

pub(super) trait AsIvars {
    fn as_ivars(&self) -> &Ivars;
}

impl AsIvars for Source {
    fn as_ivars(&self) -> &Ivars {
        self.ivars()
    }
}

thread_local! {
    // AppKit's session doesn't document retaining its source; one drag runs at a time, so the
    // newest source is kept until the next drag replaces it.
    pub(super) static LIVE: RefCell<Option<Source>> = const { RefCell::new(None) };
}

pub(super) fn hold_mouse_passthrough_on(
    slot: &RefCell<Option<impl AsIvars>>,
    window: &NSWindow,
    desired_ignore: bool,
) -> bool {
    let Ok(guard) = slot.try_borrow() else {
        return false;
    };
    let Some(source) = guard.as_ref() else {
        return false;
    };
    let ivars = source.as_ivars();
    let Ok(mut passthrough) = ivars.passthrough.try_borrow_mut() else {
        return false;
    };
    passthrough
        .as_mut()
        .is_some_and(|p| p.hold(ivars.phase.get(), window, desired_ignore))
}

pub(super) fn outcome(operation: NSDragOperation) -> DragOutcome {
    if operation.contains(NSDragOperation::Copy) {
        DragOutcome::Copied
    } else if !(operation & (NSDragOperation::Move | NSDragOperation::Delete)).is_empty() {
        DragOutcome::Moved
    } else if operation.contains(NSDragOperation::Generic) {
        DragOutcome::MovedInferred
    } else if operation.contains(NSDragOperation::Link) {
        DragOutcome::Linked
    } else {
        DragOutcome::Cancelled
    }
}

pub(super) fn cancel_on_escape(phase: &mut SessionPhase, cancelled: &AtomicBool) -> bool {
    if *phase != SessionPhase::Active {
        return false;
    }
    *phase = SessionPhase::Escaped;
    cancelled.store(true, Ordering::Release);
    true
}

/// Finalizes a session on `draggingSession:endedAtPoint:operation:`; accepted drops keep
/// `cancelled == false` so async `NSFilePromiseProvider` writes continue on `NSOperationQueue`.
pub(super) fn finish_session(
    phase: &mut SessionPhase,
    operation: NSDragOperation,
    cancelled: &AtomicBool,
) -> Option<DragOutcome> {
    if *phase == SessionPhase::Ended {
        return None;
    }
    let escaped = *phase == SessionPhase::Escaped;
    *phase = SessionPhase::Ended;
    let result = if escaped {
        DragOutcome::Cancelled
    } else {
        outcome(operation)
    };
    if result == DragOutcome::Cancelled {
        cancelled.store(true, Ordering::Release);
    }
    Some(result)
}

/// Finalizes a dropped source (e.g. replaced before `ended`); leaves `cancelled` untouched if
/// `ended` already settled an accepted drop.
pub(super) fn drop_session(
    phase: &mut SessionPhase,
    cancelled: &AtomicBool,
) -> Option<DragOutcome> {
    if *phase == SessionPhase::Ended {
        return None;
    }
    *phase = SessionPhase::Ended;
    cancelled.store(true, Ordering::Release);
    Some(DragOutcome::Cancelled)
}

/// The operations the source offers: what the item allows, ignoring modifier keys.
/// `DragOperation::Ask` has no AppKit equivalent and is ignored.
pub(super) fn mask(item: &DragItem) -> NSDragOperation {
    [
        (DragOperation::Copy, NSDragOperation::Copy),
        (DragOperation::Move, NSDragOperation::Move),
        (DragOperation::Link, NSDragOperation::Link),
    ]
    .into_iter()
    .filter(|&(op, _)| item.offers(op))
    .fold(NSDragOperation::None, |m, (_, ns)| m | ns)
}

/// The app's own windows are offered nothing unless the item lets them take it: Rune windows
/// take no drops from their own drags by default.
pub(super) fn mask_in(
    mask: NSDragOperation,
    context: NSDraggingContext,
    within_app: bool,
) -> NSDragOperation {
    if context == NSDraggingContext::WithinApplication && !within_app {
        NSDragOperation::None
    } else {
        mask
    }
}

pub(super) fn mask_for(
    phase: SessionPhase,
    mask: NSDragOperation,
    context: NSDraggingContext,
    within_app: bool,
) -> NSDragOperation {
    if phase != SessionPhase::Active {
        NSDragOperation::None
    } else {
        mask_in(mask, context, within_app)
    }
}

/// Modifier keys pick among several offered operations (Cmd+Option for a link in Finder); with
/// one on offer they'd only turn the drop into a refusal.
pub(super) fn single(mask: NSDragOperation) -> bool {
    mask.bits().count_ones() <= 1
}

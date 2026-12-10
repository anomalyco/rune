use super::escape::EscapeMonitor;
use super::{Muted, unmute};
use crate::drag_out::{DragItem, DragOperation, DragOutcome};
use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, rc::Retained,
    runtime::NSObjectProtocol,
};
use objc2_app_kit::{NSDragOperation, NSDraggingContext, NSDraggingSession, NSDraggingSource};
use objc2_foundation::{NSObject, NSPoint};
use std::cell::{Cell, RefCell};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

pub(super) type Done = Box<dyn FnOnce(DragOutcome)>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SessionPhase {
    Active,
    Escaped,
    Ended,
}

pub(super) struct Ivars {
    pub(super) done: RefCell<Option<Done>>,
    pub(super) mask: Cell<NSDragOperation>,
    /// The app's own windows are offered the drag too (`DragItem::within_app`).
    pub(super) within_app: Cell<bool>,
    /// The app's windows that stop taking drops while this session runs, with the types each
    /// had registered.
    pub(super) muted: RefCell<Muted>,
    /// Explicit lifecycle phase (`Active` -> `Escaped` -> `Ended`).
    pub(super) phase: Cell<SessionPhase>,
    /// Shared cancellation flag checked by `PromiseDelegate` on its background `NSOperationQueue`
    /// so cancelled sessions never invoke `PromisedFile::fulfill_to`.
    pub(super) cancelled: Arc<AtomicBool>,
    /// Local `KeyDown` monitor installed while this drag session is live.
    pub(super) monitor: RefCell<EscapeMonitor>,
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
        let done = self.done.borrow_mut().take();
        drop(monitor);
        unmute(muted);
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
    pub(super) struct Source;

    // SAFETY: `Source` inherits from `NSObject`, which implements `NSObjectProtocol`.
    unsafe impl NSObjectProtocol for Source {}

    // SAFETY: `Source` is `MainThreadOnly` and each method matches AppKit's `NSDraggingSource` selector ABI.
    unsafe impl NSDraggingSource for Source {
        #[unsafe(method(draggingSession:sourceOperationMaskForDraggingContext:))]
        fn mask(
            &self,
            _session: &NSDraggingSession,
            context: NSDraggingContext,
        ) -> NSDragOperation {
            let ivars = self.ivars();
            mask_for(
                ivars.phase.get(),
                ivars.mask.get(),
                context,
                ivars.within_app.get(),
            )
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

impl Source {
    pub(super) fn new(mtm: MainThreadMarker, ivars: Ivars) -> Retained<Self> {
        let source = mtm.alloc::<Self>().set_ivars(ivars);
        // SAFETY: `Source` inherits directly from `NSObject`; `super.init` initializes it on main.
        unsafe { msg_send![super(source), init] }
    }
}

pub(super) trait AsIvars {
    fn as_ivars(&self) -> &Ivars;
}

impl AsIvars for Retained<Source> {
    fn as_ivars(&self) -> &Ivars {
        self.ivars()
    }
}

thread_local! {
    // AppKit's session doesn't document retaining its source; one drag runs at a time, so the
    // newest source is kept until the next drag replaces it.
    pub(super) static LIVE: RefCell<Option<Retained<Source>>> = const { RefCell::new(None) };
}

pub(super) fn outcome(operation: NSDragOperation) -> DragOutcome {
    if operation.contains(NSDragOperation::Copy) {
        DragOutcome::Copied
    } else if operation
        .intersects(NSDragOperation::Move | NSDragOperation::Delete | NSDragOperation::Generic)
    {
        DragOutcome::Moved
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

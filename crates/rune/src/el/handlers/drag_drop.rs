//! Single-`Rc` type-erased handles and additive `El` setters for external OS/web file & text drop
//! payload handlers (`on_drop_files`, `on_drop_file_handles`, `on_drop_text`, `on_drop_rejected`,
//! `on_drop_rejected_file_handles`, `accepts_drag`) and in-app [`DragPayload`] drag/drop handlers
//! (`on_drag_payload`, `draggable`, `drag_preview`, `accepts_payload`, `on_payload_drag_start`,
//! `on_payload_drag_end`, `on_payload_hover`, `on_payload_drop`).

use std::fmt;
use std::path::PathBuf;
use std::rc::Rc;

use crate::FileHandle;
use crate::app_drag::{
    AcceptsPayloadFn, DragPayload, PayloadBuildFn, PayloadDragEndFn, PayloadDragOutcome,
    PayloadDragStartFn, PayloadDropFn, PayloadHover, PayloadHoverFn, PreviewBuildFn,
};
use crate::el::drop::{AcceptsDragFn, DropFileHandlesFn, DropFilesFn, DropTextFn};
use crate::el::{El, PointerEvent, Tx};
use crate::states::{StateAccess, StateRef, downcast, downcast_ref};

// ── External OS/web file & text drop handles ─────────────────────────────────────────────────

/// Opaque, cheaply cloneable single-`Rc` handler with signature `(&mut S, &[PathBuf], &mut Tx)`.
///
/// Fits [`El::on_drop_files_handler`] and [`El::on_drop_rejected_handler`].
#[derive(Clone)]
pub struct DropFilesHandler(pub(crate) DropFilesFn);

impl DropFilesHandler {
    /// Creates a `DropFilesHandler` that downcasts the active state to `&mut S`.
    #[inline]
    pub fn new<S: 'static>(f: impl Fn(&mut S, &[PathBuf], &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |s, files, tx| f(downcast::<S>(s), files, tx)))
    }

    /// Creates a state-independent `DropFilesHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(&[PathBuf], &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |_, files, tx| f(files, tx)))
    }

    /// Creates a `DropFilesHandler` operating directly on [`StateAccess`].
    #[inline]
    pub fn from_erased(f: impl Fn(StateAccess<'_>, &[PathBuf], &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |s, files, tx| f(StateAccess::new(s), files, tx)))
    }

    /// Invokes this handler using an active [`StateAccess`] (for composing synthesized handlers).
    #[inline]
    pub fn call(&self, state: StateAccess<'_>, files: &[PathBuf], tx: &mut Tx) {
        (self.0)(state.into_inner(), files, tx);
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for DropFilesHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DropFilesHandler").finish_non_exhaustive()
    }
}

/// Opaque, cheaply cloneable single-`Rc` handler with signature
/// `(&mut S, &[FileHandle], &mut Tx)`.
///
/// Fits [`El::on_drop_file_handles_handler`] and [`El::on_drop_rejected_file_handles_handler`].
#[derive(Clone)]
pub struct DropFileHandlesHandler(pub(crate) DropFileHandlesFn);

impl DropFileHandlesHandler {
    /// Creates a `DropFileHandlesHandler` that downcasts the active state to `&mut S`.
    #[inline]
    pub fn new<S: 'static>(f: impl Fn(&mut S, &[FileHandle], &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |s, files, tx| f(downcast::<S>(s), files, tx)))
    }

    /// Creates a state-independent `DropFileHandlesHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(&[FileHandle], &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |_, files, tx| f(files, tx)))
    }

    /// Creates a `DropFileHandlesHandler` operating directly on [`StateAccess`].
    #[inline]
    pub fn from_erased(f: impl Fn(StateAccess<'_>, &[FileHandle], &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |s, files, tx| f(StateAccess::new(s), files, tx)))
    }

    /// Invokes this handler using an active [`StateAccess`] (for composing synthesized handlers).
    #[inline]
    pub fn call(&self, state: StateAccess<'_>, files: &[FileHandle], tx: &mut Tx) {
        (self.0)(state.into_inner(), files, tx);
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for DropFileHandlesHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DropFileHandlesHandler").finish_non_exhaustive()
    }
}

/// Opaque, cheaply cloneable single-`Rc` handler with signature `(&mut S, &str, &mut Tx)`.
///
/// Fits [`El::on_drop_text_handler`].
#[derive(Clone)]
pub struct DropTextHandler(pub(crate) DropTextFn);

impl DropTextHandler {
    /// Creates a `DropTextHandler` that downcasts the active state to `&mut S`.
    #[inline]
    pub fn new<S: 'static>(f: impl Fn(&mut S, &str, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |s, text, tx| f(downcast::<S>(s), text, tx)))
    }

    /// Creates a state-independent `DropTextHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(&str, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |_, text, tx| f(text, tx)))
    }

    /// Creates a `DropTextHandler` operating directly on [`StateAccess`].
    #[inline]
    pub fn from_erased(f: impl Fn(StateAccess<'_>, &str, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |s, text, tx| f(StateAccess::new(s), text, tx)))
    }

    /// Invokes this handler using an active [`StateAccess`] (for composing synthesized handlers).
    #[inline]
    pub fn call(&self, state: StateAccess<'_>, text: &str, tx: &mut Tx) {
        (self.0)(state.into_inner(), text, tx);
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for DropTextHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DropTextHandler").finish_non_exhaustive()
    }
}

/// Opaque, cheaply cloneable single-`Rc` read-only predicate with signature
/// `(&S, &[PathBuf]) -> bool`.
///
/// Fits [`El::accepts_drag_handler`].
#[derive(Clone)]
pub struct AcceptsDragHandler(pub(crate) AcceptsDragFn);

impl AcceptsDragHandler {
    /// Creates an `AcceptsDragHandler` that downcasts the active state to `&S`.
    #[inline]
    pub fn new<S: 'static>(f: impl Fn(&S, &[PathBuf]) -> bool + 'static) -> Self {
        Self(Rc::new(move |s, paths| f(downcast_ref::<S>(s), paths)))
    }

    /// Creates a state-independent `AcceptsDragHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(&[PathBuf]) -> bool + 'static) -> Self {
        Self(Rc::new(move |_, paths| f(paths)))
    }

    /// Creates an `AcceptsDragHandler` operating directly on read-only [`StateRef`].
    #[inline]
    pub fn from_erased(f: impl Fn(StateRef<'_>, &[PathBuf]) -> bool + 'static) -> Self {
        Self(Rc::new(move |s, paths| f(StateRef::new(s), paths)))
    }

    /// Invokes this handler using an active [`StateRef`] (for composing synthesized handlers).
    #[inline]
    pub fn call(&self, state: StateRef<'_>, paths: &[PathBuf]) -> bool {
        (self.0)(state.into_inner(), paths)
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for AcceptsDragHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AcceptsDragHandler").finish_non_exhaustive()
    }
}

// ── In-app DragPayload handles ───────────────────────────────────────────────────────────────

/// Opaque, cheaply cloneable single-`Rc` read-only builder with signature
/// `(&S) -> Option<DragPayload>`.
///
/// Fits [`El::on_drag_payload_handler`] and [`El::draggable_handler`].
#[derive(Clone)]
pub struct DragPayloadHandler(pub(crate) PayloadBuildFn);

impl DragPayloadHandler {
    /// Creates a `DragPayloadHandler` that downcasts the active state to `&S`.
    #[inline]
    pub fn new<S: 'static>(f: impl Fn(&S) -> Option<DragPayload> + 'static) -> Self {
        Self(Rc::new(move |s| f(downcast_ref::<S>(s))))
    }

    /// Creates a state-independent `DragPayloadHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn() -> Option<DragPayload> + 'static) -> Self {
        Self(Rc::new(move |_| f()))
    }

    /// Creates a `DragPayloadHandler` operating directly on read-only [`StateRef`].
    #[inline]
    pub fn from_erased(f: impl Fn(StateRef<'_>) -> Option<DragPayload> + 'static) -> Self {
        Self(Rc::new(move |s| f(StateRef::new(s))))
    }

    /// Invokes this handler using an active [`StateRef`] (for composing synthesized handlers).
    #[inline]
    pub fn call(&self, state: StateRef<'_>) -> Option<DragPayload> {
        (self.0)(state.into_inner())
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for DragPayloadHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DragPayloadHandler").finish_non_exhaustive()
    }
}

/// Opaque, cheaply cloneable single-`Rc` read-only builder with signature `(&S) -> El`.
///
/// Fits [`El::drag_preview_handler`].
#[derive(Clone)]
pub struct DragPreviewHandler(pub(crate) PreviewBuildFn);

impl DragPreviewHandler {
    /// Creates a `DragPreviewHandler` that downcasts the active state to `&S`.
    #[inline]
    pub fn new<S: 'static>(f: impl Fn(&S) -> El + 'static) -> Self {
        Self(Rc::new(move |s| f(downcast_ref::<S>(s))))
    }

    /// Creates a state-independent `DragPreviewHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn() -> El + 'static) -> Self {
        Self(Rc::new(move |_| f()))
    }

    /// Creates a `DragPreviewHandler` operating directly on read-only [`StateRef`].
    #[inline]
    pub fn from_erased(f: impl Fn(StateRef<'_>) -> El + 'static) -> Self {
        Self(Rc::new(move |s| f(StateRef::new(s))))
    }

    /// Invokes this handler using an active [`StateRef`] (for composing synthesized handlers).
    #[inline]
    pub fn call(&self, state: StateRef<'_>) -> El {
        (self.0)(state.into_inner())
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for DragPreviewHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DragPreviewHandler").finish_non_exhaustive()
    }
}

/// Opaque, cheaply cloneable single-`Rc` read-only predicate with signature
/// `(&S, &DragPayload) -> bool`.
///
/// Fits [`El::accepts_payload_handler`].
#[derive(Clone)]
pub struct AcceptsPayloadHandler(pub(crate) AcceptsPayloadFn);

impl AcceptsPayloadHandler {
    /// Creates an `AcceptsPayloadHandler` that downcasts the active state to `&S`.
    #[inline]
    pub fn new<S: 'static>(f: impl Fn(&S, &DragPayload) -> bool + 'static) -> Self {
        Self(Rc::new(move |s, payload| f(downcast_ref::<S>(s), payload)))
    }

    /// Creates a state-independent `AcceptsPayloadHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(&DragPayload) -> bool + 'static) -> Self {
        Self(Rc::new(move |_, payload| f(payload)))
    }

    /// Creates an `AcceptsPayloadHandler` operating directly on read-only [`StateRef`].
    #[inline]
    pub fn from_erased(f: impl Fn(StateRef<'_>, &DragPayload) -> bool + 'static) -> Self {
        Self(Rc::new(move |s, payload| f(StateRef::new(s), payload)))
    }

    /// Invokes this handler using an active [`StateRef`] (for composing synthesized handlers).
    #[inline]
    pub fn call(&self, state: StateRef<'_>, payload: &DragPayload) -> bool {
        (self.0)(state.into_inner(), payload)
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for AcceptsPayloadHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AcceptsPayloadHandler").finish_non_exhaustive()
    }
}

/// Opaque, cheaply cloneable single-`Rc` handler with signature
/// `(&mut S, &DragPayload, &mut Tx)`.
///
/// Fits [`El::on_payload_drag_start_handler`].
#[derive(Clone)]
pub struct PayloadDragStartHandler(pub(crate) PayloadDragStartFn);

impl PayloadDragStartHandler {
    /// Creates a `PayloadDragStartHandler` that downcasts the active state to `&mut S`.
    #[inline]
    pub fn new<S: 'static>(f: impl Fn(&mut S, &DragPayload, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |s, payload, tx| f(downcast::<S>(s), payload, tx)))
    }

    /// Creates a state-independent `PayloadDragStartHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(&DragPayload, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |_, payload, tx| f(payload, tx)))
    }

    /// Creates a `PayloadDragStartHandler` operating directly on [`StateAccess`].
    #[inline]
    pub fn from_erased(f: impl Fn(StateAccess<'_>, &DragPayload, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |s, payload, tx| f(StateAccess::new(s), payload, tx)))
    }

    /// Invokes this handler using an active [`StateAccess`] (for composing synthesized handlers).
    #[inline]
    pub fn call(&self, state: StateAccess<'_>, payload: &DragPayload, tx: &mut Tx) {
        (self.0)(state.into_inner(), payload, tx);
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for PayloadDragStartHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PayloadDragStartHandler").finish_non_exhaustive()
    }
}

/// Opaque, cheaply cloneable single-`Rc` handler with signature
/// `(&mut S, PayloadDragOutcome, &mut Tx)`.
///
/// Fits [`El::on_payload_drag_end_handler`].
#[derive(Clone)]
pub struct PayloadDragEndHandler(pub(crate) PayloadDragEndFn);

impl PayloadDragEndHandler {
    /// Creates a `PayloadDragEndHandler` that downcasts the active state to `&mut S`.
    #[inline]
    pub fn new<S: 'static>(f: impl Fn(&mut S, PayloadDragOutcome, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |s, outcome, tx| f(downcast::<S>(s), outcome, tx)))
    }

    /// Creates a state-independent `PayloadDragEndHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(PayloadDragOutcome, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |_, outcome, tx| f(outcome, tx)))
    }

    /// Creates a `PayloadDragEndHandler` operating directly on [`StateAccess`].
    #[inline]
    pub fn from_erased(f: impl Fn(StateAccess<'_>, PayloadDragOutcome, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |s, outcome, tx| f(StateAccess::new(s), outcome, tx)))
    }

    /// Invokes this handler using an active [`StateAccess`] (for composing synthesized handlers).
    #[inline]
    pub fn call(&self, state: StateAccess<'_>, outcome: PayloadDragOutcome, tx: &mut Tx) {
        (self.0)(state.into_inner(), outcome, tx);
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for PayloadDragEndHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PayloadDragEndHandler").finish_non_exhaustive()
    }
}

/// Opaque, cheaply cloneable single-`Rc` handler with signature
/// `(&mut S, &PayloadHover, &mut Tx)`.
///
/// Fits [`El::on_payload_hover_handler`].
#[derive(Clone)]
pub struct PayloadHoverHandler(pub(crate) PayloadHoverFn);

impl PayloadHoverHandler {
    /// Creates a `PayloadHoverHandler` that downcasts the active state to `&mut S`.
    #[inline]
    pub fn new<S: 'static>(f: impl Fn(&mut S, &PayloadHover, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |s, hover, tx| f(downcast::<S>(s), hover, tx)))
    }

    /// Creates a state-independent `PayloadHoverHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(&PayloadHover, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |_, hover, tx| f(hover, tx)))
    }

    /// Creates a `PayloadHoverHandler` operating directly on [`StateAccess`].
    #[inline]
    pub fn from_erased(f: impl Fn(StateAccess<'_>, &PayloadHover, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |s, hover, tx| f(StateAccess::new(s), hover, tx)))
    }

    /// Invokes this handler using an active [`StateAccess`] (for composing synthesized handlers).
    #[inline]
    pub fn call(&self, state: StateAccess<'_>, hover: &PayloadHover, tx: &mut Tx) {
        (self.0)(state.into_inner(), hover, tx);
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for PayloadHoverHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PayloadHoverHandler").finish_non_exhaustive()
    }
}

/// Opaque, cheaply cloneable single-`Rc` handler with signature
/// `(&mut S, &DragPayload, PointerEvent, &mut Tx)`.
///
/// Fits [`El::on_payload_drop_handler`].
#[derive(Clone)]
pub struct PayloadDropHandler(pub(crate) PayloadDropFn);

impl PayloadDropHandler {
    /// Creates a `PayloadDropHandler` that downcasts the active state to `&mut S`.
    #[inline]
    pub fn new<S: 'static>(
        f: impl Fn(&mut S, &DragPayload, PointerEvent, &mut Tx) + 'static,
    ) -> Self {
        Self(Rc::new(move |s, payload, point, tx| f(downcast::<S>(s), payload, point, tx)))
    }

    /// Creates a state-independent `PayloadDropHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(&DragPayload, PointerEvent, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |_, payload, point, tx| f(payload, point, tx)))
    }

    /// Creates a `PayloadDropHandler` operating directly on [`StateAccess`].
    #[inline]
    pub fn from_erased(
        f: impl Fn(StateAccess<'_>, &DragPayload, PointerEvent, &mut Tx) + 'static,
    ) -> Self {
        Self(Rc::new(move |s, payload, point, tx| f(StateAccess::new(s), payload, point, tx)))
    }

    /// Invokes this handler using an active [`StateAccess`] (for composing synthesized handlers).
    #[inline]
    pub fn call(
        &self,
        state: StateAccess<'_>,
        payload: &DragPayload,
        point: PointerEvent,
        tx: &mut Tx,
    ) {
        (self.0)(state.into_inner(), payload, point, tx);
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for PayloadDropHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PayloadDropHandler").finish_non_exhaustive()
    }
}

// ── Additive El setters ──────────────────────────────────────────────────────────────────────

impl El {
    /// [`El::on_drop_files`] accepting a pre-erased [`DropFilesHandler`] without an extra `Rc`
    /// allocation.
    #[inline]
    pub fn on_drop_files_handler(mut self, handler: DropFilesHandler) -> Self {
        self.handlers.drop.get_or_insert_default().on_drop = Some(handler.0);
        self
    }

    /// [`El::on_drop_file_handles`] accepting a pre-erased [`DropFileHandlesHandler`] without an
    /// extra `Rc` allocation.
    #[inline]
    pub fn on_drop_file_handles_handler(mut self, handler: DropFileHandlesHandler) -> Self {
        self.handlers.drop.get_or_insert_default().on_drop_handles = Some(handler.0);
        self
    }

    /// [`El::on_drop_text`] accepting a pre-erased [`DropTextHandler`] without an extra `Rc`
    /// allocation.
    #[inline]
    pub fn on_drop_text_handler(mut self, handler: DropTextHandler) -> Self {
        self.handlers.drop.get_or_insert_default().on_drop_text = Some(handler.0);
        self
    }

    /// [`El::on_drop_rejected`] accepting a pre-erased [`DropFilesHandler`] without an extra `Rc`
    /// allocation.
    #[inline]
    pub fn on_drop_rejected_handler(mut self, handler: DropFilesHandler) -> Self {
        self.handlers.drop.get_or_insert_default().on_reject = Some(handler.0);
        self
    }

    /// [`El::on_drop_rejected_file_handles`] accepting a pre-erased [`DropFileHandlesHandler`]
    /// without an extra `Rc` allocation.
    #[inline]
    pub fn on_drop_rejected_file_handles_handler(
        mut self,
        handler: DropFileHandlesHandler,
    ) -> Self {
        self.handlers.drop.get_or_insert_default().on_reject_handles = Some(handler.0);
        self
    }

    /// [`El::accepts_drag`] accepting a pre-erased [`AcceptsDragHandler`] without an extra `Rc`
    /// allocation.
    #[inline]
    pub fn accepts_drag_handler(mut self, handler: AcceptsDragHandler) -> Self {
        self.handlers.drop.get_or_insert_default().accepts_drag = Some(handler.0);
        self
    }

    /// [`El::on_drag_payload`] accepting a pre-erased [`DragPayloadHandler`] without an extra `Rc`
    /// allocation.
    #[inline]
    pub fn on_drag_payload_handler(mut self, handler: DragPayloadHandler) -> Self {
        self.handlers.app_drag.get_or_insert_default().payload = Some(handler.0);
        self
    }

    /// Alias for [`El::on_drag_payload_handler`], matching [`El::draggable`].
    #[inline]
    pub fn draggable_handler(self, handler: DragPayloadHandler) -> Self {
        self.on_drag_payload_handler(handler)
    }

    /// [`El::drag_preview`] accepting a pre-erased [`DragPreviewHandler`] without an extra `Rc`
    /// allocation.
    #[inline]
    pub fn drag_preview_handler(mut self, handler: DragPreviewHandler) -> Self {
        self.handlers.app_drag.get_or_insert_default().preview_el = Some(handler.0);
        self
    }

    /// [`El::accepts_payload`] accepting a pre-erased [`AcceptsPayloadHandler`] without an extra
    /// `Rc` allocation.
    #[inline]
    pub fn accepts_payload_handler(mut self, handler: AcceptsPayloadHandler) -> Self {
        self.handlers.app_drop.get_or_insert_default().accepts = Some(handler.0);
        self
    }

    /// [`El::on_payload_drag_start`] accepting a pre-erased [`PayloadDragStartHandler`] without an
    /// extra `Rc` allocation.
    #[inline]
    pub fn on_payload_drag_start_handler(mut self, handler: PayloadDragStartHandler) -> Self {
        self.handlers.app_drag.get_or_insert_default().on_start = Some(handler.0);
        self
    }

    /// [`El::on_payload_drag_end`] accepting a pre-erased [`PayloadDragEndHandler`] without an
    /// extra `Rc` allocation.
    #[inline]
    pub fn on_payload_drag_end_handler(mut self, handler: PayloadDragEndHandler) -> Self {
        self.handlers.app_drag.get_or_insert_default().on_end = Some(handler.0);
        self
    }

    /// [`El::on_payload_hover`] accepting a pre-erased [`PayloadHoverHandler`] without an extra
    /// `Rc` allocation.
    #[inline]
    pub fn on_payload_hover_handler(mut self, handler: PayloadHoverHandler) -> Self {
        self.handlers.app_drop.get_or_insert_default().on_hover = Some(handler.0);
        self
    }

    /// [`El::on_payload_drop`] accepting a pre-erased [`PayloadDropHandler`] without an extra `Rc`
    /// allocation.
    #[inline]
    pub fn on_payload_drop_handler(mut self, handler: PayloadDropHandler) -> Self {
        self.handlers.app_drop.get_or_insert_default().on_drop = Some(handler.0);
        self
    }
}

#[cfg(test)]
#[path = "erased_drag_tests.rs"]
mod erased_drag_tests;

//! In-app drag and drop with typed non-file payloads, drop targets, hover tracking, and
//! cross-window delivery within the same Rune process.
//!
//! Unlike [`crate::drag_out`] (OS drags to external apps) and [`El::on_drop_files`] (OS file
//! drops), in-app drags stay inside the process and carry any `Send + Sync + 'static` value in
//! a [`DragPayload`]. Elements without in-app drag or drop handlers pay zero extra state or
//! per-move lock cost.

use std::any::{Any, TypeId};
use std::cell::RefCell;
use std::num::NonZeroU64;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::el::{El, PointerEvent, Tx};
use crate::states::{States, StatesRef, downcast};

/// Type-erased payload carried by an in-app drag session ([`El::on_drag_payload`],
/// [`El::draggable`], [`El::drag_payload`]) to accepting drop targets ([`El::accepts_payload`],
/// [`El::on_payload_hover`], [`El::on_payload_drop`]).
///
/// Cloning a `DragPayload` is an `Arc` reference-count bump.
///
/// ```
/// use rune::DragPayload;
///
/// #[derive(Debug, PartialEq)]
/// struct TabId(u64);
///
/// let payload = DragPayload::new(TabId(7)).with_tag("app/tab");
/// assert!(payload.is::<TabId>());
/// assert_eq!(payload.downcast_ref::<TabId>(), Some(&TabId(7)));
/// assert_eq!(payload.tag(), Some("app/tab"));
/// assert_eq!(payload.downcast_ref::<String>(), None);
/// ```
#[derive(Clone)]
pub struct DragPayload {
    data: Arc<dyn Any + Send + Sync>,
    type_id: TypeId,
    tag: Option<Arc<str>>,
}

impl DragPayload {
    /// Wraps `value` in a typed in-app drag payload.
    pub fn new<T: Any + Send + Sync + 'static>(value: T) -> Self {
        Self {
            data: Arc::new(value),
            type_id: TypeId::of::<T>(),
            tag: None,
        }
    }

    /// Wraps `value` in a typed payload labelled with `tag` (for example a MIME type or domain tag).
    pub fn tagged<T: Any + Send + Sync + 'static>(tag: impl Into<Arc<str>>, value: T) -> Self {
        Self::new(value).with_tag(tag)
    }

    /// Attaches a string tag or MIME label to this payload.
    pub fn with_tag(mut self, tag: impl Into<Arc<str>>) -> Self {
        self.tag = Some(tag.into());
        self
    }

    /// Returns a reference to the inner value if its concrete type is `T`.
    #[inline]
    pub fn downcast_ref<T: Any + Send + Sync + 'static>(&self) -> Option<&T> {
        self.data.downcast_ref::<T>()
    }

    /// Returns `true` if the inner value has concrete type `T`.
    #[inline]
    pub fn is<T: Any + Send + Sync + 'static>(&self) -> bool {
        self.type_id == TypeId::of::<T>()
    }

    /// Returns the `TypeId` of the inner value.
    #[inline]
    pub fn type_id(&self) -> TypeId {
        self.type_id
    }

    /// Returns the optional string tag or MIME label attached to this payload.
    #[inline]
    pub fn tag(&self) -> Option<&str> {
        self.tag.as_deref()
    }

    /// Returns `true` if both payloads point to the same underlying allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.data, &other.data)
    }
}

impl std::fmt::Debug for DragPayload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DragPayload")
            .field("type_id", &self.type_id)
            .field("tag", &self.tag)
            .finish()
    }
}

/// Monotonic identifier for a single in-app payload drag session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AppDragId(NonZeroU64);

impl AppDragId {
    /// Raw monotonic non-zero integer value of this drag identifier.
    #[inline]
    pub fn raw(self) -> u64 {
        self.0.get()
    }
}

/// Default opacity applied when Rune renders the source element itself as the in-app drag
/// preview (when neither [`El::drag_preview`] nor [`El::drag_preview_label`] is set).
pub const DEFAULT_DRAG_PREVIEW_OPACITY: f32 = 0.85;

/// Optional preview configuration attached to an in-app drag source ([`El::drag_preview`],
/// [`El::drag_preview_label`], [`El::drag_preview_opacity`], [`El::drag_ghost_offset`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AppDragPreview {
    label: Option<String>,
    ghost_offset: [f32; 2],
    opacity: Option<f32>,
}

impl AppDragPreview {
    /// An empty preview with no label, zero ghost offset, and default opacity.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the preview label text.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Sets the ghost offset from the pointer in logical points.
    pub fn ghost_offset(mut self, dx: f32, dy: f32) -> Self {
        self.ghost_offset = [dx, dy];
        self
    }

    /// Sets an explicit opacity override (`0.0..=1.0`) for the rendered drag preview.
    pub fn opacity(mut self, alpha: f32) -> Self {
        if alpha.is_finite() {
            self.opacity = Some(alpha.clamp(0.0, 1.0));
        }
        self
    }

    /// Preview label text, if set.
    #[inline]
    pub fn text(&self) -> Option<&str> {
        self.label.as_deref()
    }

    /// Ghost offset from the pointer in logical points.
    #[inline]
    pub fn offset(&self) -> [f32; 2] {
        self.ghost_offset
    }

    /// Explicit preview opacity override (`0.0..=1.0`), if set.
    #[inline]
    pub fn preview_opacity(&self) -> Option<f32> {
        self.opacity
    }
}

/// How an in-app payload drag ended, reported to [`El::on_payload_drag_end`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum PayloadDragOutcome {
    /// An accepting target received the drop via [`El::on_payload_drop`].
    Dropped,
    /// The drag was released outside every window of this Rune process.
    ///
    /// `screen` carries the release point in physical desktop pixels — the space
    /// `WindowOptions::position`, `AppHandle::set_position`, and `WindowHandle::set_position`
    /// take — when the window's desktop position is known (`None` on Wayland, on the web, or in
    /// headless runs without [`Runtime::set_window_pixels`](crate::Runtime::set_window_pixels)).
    ReleasedOutside {
        /// Release position in physical desktop pixels, when known.
        screen: Option<(i32, i32)>,
    },
    /// The drag handed off to an OS drag-out session ([`El::drag_out`]) after leaving the
    /// app's windows or via [`Tx::handoff_drag_out`].
    ///
    /// The external drag lifecycle continues through [`El::on_drag_start`] and
    /// [`El::on_drag_end`] with its [`crate::DragOutcome`].
    HandedOff,
    /// The drag ended without an accepting drop target (released inside a window over a
    /// non-accepting area, or cancelled by focus loss, a modal, or pointer reset).
    Cancelled,
    /// The user pressed Escape to cancel the drag.
    Escaped,
}

impl PayloadDragOutcome {
    /// Release position in physical desktop pixels for [`Self::ReleasedOutside`], when known.
    #[inline]
    pub fn screen_point(self) -> Option<(i32, i32)> {
        match self {
            Self::ReleasedOutside { screen } => screen,
            _ => None,
        }
    }

    /// `true` when the in-app drag handed off to an OS [`El::drag_out`] session.
    #[inline]
    pub fn handed_off(self) -> bool {
        matches!(self, Self::HandedOff)
    }
}

/// Lifecycle phase of a dragged [`DragPayload`] hovering over an accepting drop target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PayloadHoverPhase {
    /// The drag entered this target.
    Enter,
    /// The drag moved while remaining over this target.
    Over,
    /// The drag left this target, was dropped, or was cancelled.
    Leave,
}

/// Hover event passed to [`El::on_payload_hover`].
#[derive(Clone, Debug)]
pub struct PayloadHover {
    id: AppDragId,
    phase: PayloadHoverPhase,
    point: Option<PointerEvent>,
    payload: DragPayload,
}

impl PayloadHover {
    pub(crate) fn new(
        id: AppDragId,
        phase: PayloadHoverPhase,
        point: Option<PointerEvent>,
        payload: DragPayload,
    ) -> Self {
        Self { id, phase, point, payload }
    }

    /// Monotonic identifier of the active in-app drag session.
    #[inline]
    pub fn drag_id(&self) -> AppDragId {
        self.id
    }

    /// Whether the drag entered, moved over, or left this target.
    #[inline]
    pub fn phase(&self) -> PayloadHoverPhase {
        self.phase
    }

    /// `true` on [`PayloadHoverPhase::Enter`].
    #[inline]
    pub fn entered(&self) -> bool {
        self.phase == PayloadHoverPhase::Enter
    }

    /// `true` while the drag is over this target (`Enter` or `Over`).
    #[inline]
    pub fn over(&self) -> bool {
        matches!(self.phase, PayloadHoverPhase::Enter | PayloadHoverPhase::Over)
    }

    /// `true` on [`PayloadHoverPhase::Leave`].
    #[inline]
    pub fn left(&self) -> bool {
        self.phase == PayloadHoverPhase::Leave
    }

    /// Pointer coordinates local to this target and in window points (`Some` on `Enter`/`Over`,
    /// `None` on `Leave`).
    #[inline]
    pub fn point(&self) -> Option<PointerEvent> {
        self.point
    }

    /// The active dragged [`DragPayload`].
    #[inline]
    pub fn payload(&self) -> &DragPayload {
        &self.payload
    }

    /// Downcasts the active payload to `&T` if it matches.
    #[inline]
    pub fn downcast_ref<T: Any + Send + Sync + 'static>(&self) -> Option<&T> {
        self.payload.downcast_ref::<T>()
    }
}

/// Read-only snapshot of the currently active in-app drag session, returned by
/// [`Runtime::active_app_drag`](crate::Runtime::active_app_drag),
/// [`Cx::active_app_drag`](crate::Cx::active_app_drag), and
/// [`Tx::active_app_drag`](crate::Tx::active_app_drag).
#[derive(Clone, Debug)]
pub struct ActiveAppDragInfo {
    id: AppDragId,
    payload: DragPayload,
    preview: AppDragPreview,
    source_path: String,
    pointer: Option<[f32; 2]>,
    grab_offset: [f32; 2],
    source_size: [f32; 2],
    can_drag_out: bool,
}

impl ActiveAppDragInfo {
    /// Monotonic identifier of the active drag session.
    #[inline]
    pub fn id(&self) -> AppDragId {
        self.id
    }

    /// The dragged payload.
    #[inline]
    pub fn payload(&self) -> &DragPayload {
        &self.payload
    }

    /// Preview metadata configured on the source element.
    #[inline]
    pub fn preview(&self) -> &AppDragPreview {
        &self.preview
    }

    /// Preview label text configured on the source element, if any.
    #[inline]
    pub fn preview_label(&self) -> Option<&str> {
        self.preview.text()
    }

    /// Ghost offset configured on the source element, in logical points.
    #[inline]
    pub fn ghost_offset(&self) -> [f32; 2] {
        self.preview.offset()
    }

    /// Explicit preview opacity configured on the source element, if any.
    #[inline]
    pub fn preview_opacity(&self) -> Option<f32> {
        self.preview.preview_opacity()
    }

    /// Current pointer position in this window's logical points while the pointer is inside the
    /// window, or `None` when outside or unknown.
    #[inline]
    pub fn pointer(&self) -> Option<[f32; 2]> {
        self.pointer
    }

    /// Logical point offset `[press_x - source_x, press_y - source_y]` from the source element's
    /// top-left corner to where the drag press began.
    #[inline]
    pub fn grab_offset(&self) -> [f32; 2] {
        self.grab_offset
    }

    /// Logical `[width, height]` of the source element when the drag began.
    #[inline]
    pub fn source_size(&self) -> [f32; 2] {
        self.source_size
    }

    /// Tree path of the source element that started the drag.
    #[inline]
    pub fn source_path(&self) -> &str {
        &self.source_path
    }

    /// `true` when the drag source also carries [`El::drag_out`] on a host supporting OS drags,
    /// so leaving app windows can hand off to an external OS drag.
    #[inline]
    pub fn can_drag_out(&self) -> bool {
        self.can_drag_out
    }
}

// ── Internal handler specs ───────────────────────────────────────────────────────────────────

pub(crate) type PayloadBuildFn = Rc<dyn Fn(StatesRef<'_>) -> Option<DragPayload>>;
pub(crate) type PreviewBuildFn = Rc<dyn Fn(StatesRef<'_>) -> El>;
pub(crate) type PayloadDragStartFn = Rc<dyn Fn(States<'_>, &DragPayload, &mut Tx)>;
pub(crate) type PayloadDragEndFn = Rc<dyn Fn(States<'_>, PayloadDragOutcome, &mut Tx)>;
pub(crate) type AcceptsPayloadFn = Rc<dyn Fn(StatesRef<'_>, &DragPayload) -> bool>;
pub(crate) type PayloadHoverFn = Rc<dyn Fn(States<'_>, &PayloadHover, &mut Tx)>;
pub(crate) type PayloadDropFn = Rc<dyn Fn(States<'_>, &DragPayload, PointerEvent, &mut Tx)>;

/// Source configuration stored behind `Option<Box<AppDragSourceSpec>>` on `Handlers`.
#[derive(Clone, Default)]
pub(crate) struct AppDragSourceSpec {
    pub payload: Option<PayloadBuildFn>,
    pub preview: AppDragPreview,
    pub preview_el: Option<PreviewBuildFn>,
    pub on_start: Option<PayloadDragStartFn>,
    pub on_end: Option<PayloadDragEndFn>,
}

/// Target configuration stored behind `Option<Box<AppDropSpec>>` on `Handlers`.
#[derive(Clone, Default)]
pub(crate) struct AppDropSpec {
    pub required_type: Option<TypeId>,
    pub accepts: Option<AcceptsPayloadFn>,
    pub on_hover: Option<PayloadHoverFn>,
    pub on_drop: Option<PayloadDropFn>,
}

impl AppDropSpec {
    #[inline]
    pub(crate) fn accepts_for_hover(&self, states: StatesRef<'_>, payload: &DragPayload) -> bool {
        (self.on_drop.is_some() || self.on_hover.is_some()) && self.matches(states, payload)
    }

    #[inline]
    pub(crate) fn accepts_for_drop(&self, states: StatesRef<'_>, payload: &DragPayload) -> bool {
        self.on_drop.is_some() && self.matches(states, payload)
    }

    #[inline]
    fn matches(&self, states: StatesRef<'_>, payload: &DragPayload) -> bool {
        if let Some(ty) = self.required_type
            && payload.type_id() != ty
        {
            return false;
        }
        self.accepts.as_ref().is_none_or(|f| f(states, payload))
    }
}

// ── El builders ──────────────────────────────────────────────────────────────────────────────

impl El {
    /// Makes this element an in-app drag source carrying a typed [`DragPayload`].
    ///
    /// Once a primary press on this element travels past [`El::drag_threshold`] (default
    /// [`crate::drag_out::DRAG_THRESHOLD`]), `f` reads the app state and returns `Some(payload)`
    /// to begin an in-app drag session (or `None` to leave the press as an ordinary press).
    /// Releasing before the threshold still fires [`El::on_press`].
    ///
    /// Active sessions are shared across windows of the same Rune process, so dragging into
    /// another window delivers [`El::on_payload_hover`] and [`El::on_payload_drop`] to its
    /// accepting targets.
    pub fn on_drag_payload<S: 'static>(
        mut self,
        f: impl Fn(&S) -> Option<DragPayload> + 'static,
    ) -> Self {
        self.handlers.app_drag.get_or_insert_default().payload = Some(Rc::new(move |s| {
            f(s.cast::<S>()
                .expect("handler registered for a different state type than the app's"))
        }));
        self
    }

    /// Alias for [`El::on_drag_payload`]: marks this element draggable with a state-derived
    /// [`DragPayload`].
    pub fn draggable<S: 'static>(
        self,
        f: impl Fn(&S) -> Option<DragPayload> + 'static,
    ) -> Self {
        self.on_drag_payload(f)
    }

    /// Marks this element draggable with a fixed typed payload `payload`.
    ///
    /// Equivalent to [`El::on_drag_payload`] returning `Some(DragPayload::new(payload))`, cloning
    /// the `Arc`-backed payload each time a drag begins.
    pub fn drag_payload<T: Any + Send + Sync + 'static>(mut self, payload: T) -> Self {
        let payload = DragPayload::new(payload);
        self.handlers.app_drag.get_or_insert_default().payload =
            Some(Rc::new(move |_| Some(payload.clone())));
        self
    }

    /// Supplies a custom preview element drawn in a raised, non-hit-tested overlay that follows
    /// the pointer during an in-app payload drag from this source.
    ///
    /// Rune preserves the source element's grab point under the pointer (shifted by
    /// [`El::drag_ghost_offset`]) and moves the preview on every presented frame without
    /// intercepting pointer hits or drop targets. Percent widths/heights on the returned element
    /// (such as [`El::w_full`]) resolve against the source element's size.
    ///
    /// When neither `drag_preview` nor [`El::drag_preview_label`] is set, Rune draws a ghost copy
    /// of the source element itself at [`DEFAULT_DRAG_PREVIEW_OPACITY`] (or
    /// [`El::drag_preview_opacity`]).
    pub fn drag_preview<S: 'static>(mut self, f: impl Fn(&S) -> El + 'static) -> Self {
        self.handlers.app_drag.get_or_insert_default().preview_el = Some(Rc::new(move |s| {
            f(s.cast::<S>()
                .expect("handler registered for a different state type than the app's"))
        }));
        self
    }

    /// Sets an optional preview label on this in-app drag source, exposed through
    /// [`ActiveAppDragInfo::preview_label`] and rendered as a compact pill following the pointer
    /// when no custom [`El::drag_preview`] builder is set.
    pub fn drag_preview_label(mut self, label: impl Into<String>) -> Self {
        self.handlers.app_drag.get_or_insert_default().preview.label = Some(label.into());
        self
    }

    /// Sets an optional opacity (`0.0..=1.0`) for the rendered in-app drag preview.
    ///
    /// Overrides the default opacity of the automatic source-element ghost
    /// ([`DEFAULT_DRAG_PREVIEW_OPACITY`]), label pill, or custom [`El::drag_preview`] overlay.
    /// Setting `0.0` suppresses Rune's built-in preview overlay while keeping drag metadata active.
    pub fn drag_preview_opacity(mut self, alpha: f32) -> Self {
        if alpha.is_finite() {
            self.handlers.app_drag.get_or_insert_default().preview.opacity =
                Some(alpha.clamp(0.0, 1.0));
        }
        self
    }

    /// Sets an optional ghost offset (in logical points) added to the preview's position relative
    /// to the pointer, exposed through [`ActiveAppDragInfo::ghost_offset`].
    pub fn drag_ghost_offset(mut self, dx: f32, dy: f32) -> Self {
        self.handlers.app_drag.get_or_insert_default().preview.ghost_offset = [dx, dy];
        self
    }

    /// Called once when an in-app drag from this source begins (after crossing
    /// [`El::drag_threshold`]). Every start is paired with exactly one [`El::on_payload_drag_end`].
    pub fn on_payload_drag_start<S: 'static>(
        mut self,
        f: impl Fn(&mut S, &DragPayload, &mut Tx) + 'static,
    ) -> Self {
        self.handlers.app_drag.get_or_insert_default().on_start =
            Some(Rc::new(move |s, payload, tx| f(downcast::<S>(s), payload, tx)));
        self
    }

    /// Called once when an in-app drag started from this source finishes (dropped, released outside
    /// every window, cancelled, or escaped), including when the drop or Escape happened in
    /// another window or after this source element unmounted.
    pub fn on_payload_drag_end<S: 'static>(
        mut self,
        f: impl Fn(&mut S, PayloadDragOutcome, &mut Tx) + 'static,
    ) -> Self {
        self.handlers.app_drag.get_or_insert_default().on_end =
            Some(Rc::new(move |s, outcome, tx| f(downcast::<S>(s), outcome, tx)));
        self
    }

    /// Restricts which in-app [`DragPayload`]s this drop target accepts, inspecting both app
    /// state `&S` and `&DragPayload`.
    ///
    /// When `f` returns `false`, this element does not receive [`El::on_payload_hover`] or
    /// [`El::on_payload_drop`] for that drag, and hit-testing continues to enclosing ancestor
    /// targets.
    pub fn accepts_payload<S: 'static>(
        mut self,
        f: impl Fn(&S, &DragPayload) -> bool + 'static,
    ) -> Self {
        self.handlers.app_drop.get_or_insert_default().accepts = Some(Rc::new(move |s, payload| {
            f(
                s.cast::<S>()
                    .expect("handler registered for a different state type than the app's"),
                payload,
            )
        }));
        self
    }

    /// Observes an accepted in-app [`DragPayload`] entering, moving over, and leaving this
    /// target, with local pointer coordinates and the dragged payload in [`PayloadHover`].
    ///
    /// On drop, [`El::on_payload_drop`] runs before the terminal [`PayloadHoverPhase::Leave`]
    /// notification (followed by [`El::on_payload_drag_end`]), so hover-tracked target state
    /// remains readable during drop while hover highlights still clear afterward.
    pub fn on_payload_hover<S: 'static>(
        mut self,
        f: impl Fn(&mut S, &PayloadHover, &mut Tx) + 'static,
    ) -> Self {
        self.handlers.app_drop.get_or_insert_default().on_hover =
            Some(Rc::new(move |s, hover, tx| f(downcast::<S>(s), hover, tx)));
        self
    }

    /// Accepts an in-app [`DragPayload`] dropped on this target, delivering the payload and
    /// element-local drop [`PointerEvent`] to `&mut S` and `&mut Tx`.
    ///
    /// Drop targets take no ordinary pointer hits, so placing one around or over interactive
    /// elements leaves clicks, hover, and context menus untouched.
    pub fn on_payload_drop<S: 'static>(
        mut self,
        f: impl Fn(&mut S, &DragPayload, PointerEvent, &mut Tx) + 'static,
    ) -> Self {
        self.handlers.app_drop.get_or_insert_default().on_drop =
            Some(Rc::new(move |s, payload, point, tx| f(downcast::<S>(s), payload, point, tx)));
        self
    }

    /// Typed convenience over [`El::on_payload_drop`] that only accepts payloads of concrete type
    /// `T` (combined with any [`El::accepts_payload`] predicate) and delivers `&T` directly.
    pub fn on_payload_drop_as<S: 'static, T: Any + Send + Sync + 'static>(
        mut self,
        f: impl Fn(&mut S, &T, PointerEvent, &mut Tx) + 'static,
    ) -> Self {
        let spec = self.handlers.app_drop.get_or_insert_default();
        spec.required_type = Some(TypeId::of::<T>());
        spec.on_drop = Some(Rc::new(move |s, payload, point, tx| {
            if let Some(typed) = payload.downcast_ref::<T>() {
                f(downcast::<S>(s), typed, point, tx);
            }
        }));
        self
    }
}

// ── UI-thread cross-window drag session ──────────────────────────────────────────────────────

/// Unique runtime-instance identifier used to route cross-window drag outcomes back to the
/// originating window and clean up on window close.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct AppDragWindowId(NonZeroU64);

#[derive(Clone, Debug)]
pub(crate) struct ActiveAppDrag {
    pub id: AppDragId,
    pub payload: DragPayload,
    pub preview: AppDragPreview,
    pub source_window: AppDragWindowId,
    pub source_path: String,
    pub grab_offset: [f32; 2],
    pub source_size: [f32; 2],
    pub can_drag_out: bool,
    pub prepared: Rc<RefCell<Option<crate::runtime::PreparedDragPreview>>>,
}

impl ActiveAppDrag {
    pub(crate) fn info_at(&self, pointer: Option<[f32; 2]>) -> ActiveAppDragInfo {
        ActiveAppDragInfo {
            id: self.id,
            payload: self.payload.clone(),
            preview: self.preview.clone(),
            source_path: self.source_path.clone(),
            pointer,
            grab_offset: self.grab_offset,
            source_size: self.source_size,
            can_drag_out: self.can_drag_out,
        }
    }
}

struct GlobalAppDrag {
    active: Option<ActiveAppDrag>,
    pending_ends: Vec<(AppDragWindowId, AppDragId, PayloadDragOutcome)>,
}

impl GlobalAppDrag {
    const fn new() -> Self {
        Self { active: None, pending_ends: Vec::new() }
    }
}

static NEXT_WINDOW_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_DRAG_ID: AtomicU64 = AtomicU64::new(1);

// All windows in a Rune event loop share the UI thread, so thread-local storage shares drags
// across every window of the app without mutexes and isolates parallel test threads completely.
thread_local! {
    static APP_DRAG: RefCell<GlobalAppDrag> = const { RefCell::new(GlobalAppDrag::new()) };
}

pub(crate) fn alloc_window_id() -> AppDragWindowId {
    let raw = NEXT_WINDOW_ID.fetch_add(1, Ordering::Relaxed);
    AppDragWindowId(NonZeroU64::new(raw).expect("app drag window id exhausted"))
}

pub(crate) fn alloc_drag_id() -> AppDragId {
    let raw = NEXT_DRAG_ID.fetch_add(1, Ordering::Relaxed);
    AppDragId(NonZeroU64::new(raw).expect("app drag id exhausted"))
}

/// Fast lock-free check used by pointer hot paths on the UI thread.
#[inline]
pub(crate) fn is_globally_active() -> bool {
    APP_DRAG.with(|slot| slot.borrow().active.is_some())
}

/// Fast lock-free check for cross-window end outcomes awaiting delivery to their source window.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
pub(crate) fn has_pending_ends() -> bool {
    APP_DRAG.with(|slot| !slot.borrow().pending_ends.is_empty())
}

pub(crate) fn publish_global(drag: ActiveAppDrag) {
    let prev = APP_DRAG.with(|slot| slot.borrow_mut().active.replace(drag));
    drop(prev);
}

pub(crate) fn peek_global() -> Option<ActiveAppDrag> {
    APP_DRAG.with(|slot| slot.borrow().active.clone())
}

pub(crate) fn active_info_at(pointer: Option<[f32; 2]>) -> Option<ActiveAppDragInfo> {
    peek_global().map(|d| d.info_at(pointer))
}

#[inline]
pub(crate) fn global_id() -> Option<AppDragId> {
    APP_DRAG.with(|slot| slot.borrow().active.as_ref().map(|d| d.id))
}

pub(crate) fn is_global_id(id: AppDragId) -> bool {
    APP_DRAG.with(|slot| slot.borrow().active.as_ref().is_some_and(|d| d.id == id))
}

pub(crate) fn take_global() -> Option<ActiveAppDrag> {
    APP_DRAG.with(|slot| slot.borrow_mut().active.take())
}

pub(crate) fn take_global_if_id(id: AppDragId) -> Option<ActiveAppDrag> {
    APP_DRAG.with(|slot| {
        let mut g = slot.borrow_mut();
        if g.active.as_ref().is_some_and(|d| d.id == id) {
            g.active.take()
        } else {
            None
        }
    })
}

pub(crate) fn clear_global_if_owner(window: AppDragWindowId, id: AppDragId) -> bool {
    let cleared = APP_DRAG.with(|slot| {
        let mut g = slot.borrow_mut();
        if g.active.as_ref().is_some_and(|d| d.source_window == window && d.id == id) {
            g.active.take()
        } else {
            None
        }
    });
    cleared.is_some()
}

pub(crate) fn push_pending_end(
    source_window: AppDragWindowId,
    id: AppDragId,
    outcome: PayloadDragOutcome,
) {
    APP_DRAG.with(|slot| slot.borrow_mut().pending_ends.push((source_window, id, outcome)));
}

pub(crate) fn drain_pending_ends(
    source_window: AppDragWindowId,
) -> Vec<(AppDragId, PayloadDragOutcome)> {
    APP_DRAG.with(|slot| {
        let mut g = slot.borrow_mut();
        let mut out = Vec::new();
        let mut i = 0;
        while i < g.pending_ends.len() {
            if g.pending_ends[i].0 == source_window {
                let (_, id, outcome) = g.pending_ends.remove(i);
                out.push((id, outcome));
            } else {
                i += 1;
            }
        }
        out
    })
}

pub(crate) fn has_pending_ends_for(source_window: AppDragWindowId) -> bool {
    APP_DRAG.with(|slot| slot.borrow().pending_ends.iter().any(|(w, _, _)| *w == source_window))
}

pub(crate) fn clear_pending_ends_for(source_window: AppDragWindowId) {
    APP_DRAG.with(|slot| slot.borrow_mut().pending_ends.retain(|(w, _, _)| *w != source_window));
}

#[cfg(test)]
pub(crate) fn reset_global_for_test() {
    let prev = APP_DRAG.with(|slot| {
        let mut g = slot.borrow_mut();
        g.pending_ends.clear();
        g.active.take()
    });
    drop(prev);
}

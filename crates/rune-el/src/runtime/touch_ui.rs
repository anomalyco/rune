use super::{Cx, layout_read};

/// Which handle of a touch selection is being manipulated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TouchSelectionHandle {
    /// Leading end of a non-empty selection (smaller offset / earlier in tree order).
    Start,
    /// Trailing end of a non-empty selection (larger offset / later in tree order).
    End,
    /// Collapsed caret of an editable focused text field.
    Caret,
}

#[doc(hidden)] pub use self::TouchSelectionHandle as Handle;

/// Where a caret stands at one end of a selection, along with whether it lies inside its
/// enclosing clip rect and viewport.
///
/// Coordinates are in post-zoom window points when returned by
/// [`Runtime::touch_selection_snapshot`](crate::Runtime::touch_selection_snapshot) and in pre-zoom
/// logical view points when returned by
/// [`Cx::touch_selection_snapshot`](crate::Cx::touch_selection_snapshot).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TouchHandleAnchor {
    pub x: f32,
    pub top: f32,
    pub bottom: f32,
    pub visible: bool,
}

#[doc(hidden)] pub use self::TouchHandleAnchor as HandleAnchor;

impl TouchHandleAnchor {
    #[doc(hidden)] pub const fn hidden() -> Self {
        Self { x: 0.0, top: 0.0, bottom: 0.0, visible: false }
    }
}

/// Active touch selection mode exposed to a native host (e.g. Android/iOS handles + toolbar).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TouchSelectionKind {
    /// Editable focused text field with a collapsed caret.
    FieldCaret,
    /// Focused text field (editable or read-only) with a non-empty range selection.
    FieldRange,
    /// `El::selectable` text (or `El::selection_group`) with a non-empty range selection.
    SelectableRange,
}

/// Snapshot of the active selection's clipped handle geometry and toolbar avoidance rect.
///
/// Coordinates (`start`, `end`, and `content_rect`) are in post-zoom window points when returned
/// by [`Runtime::touch_selection_snapshot`](crate::Runtime::touch_selection_snapshot) and in
/// pre-zoom logical view points when returned by
/// [`Cx::touch_selection_snapshot`](crate::Cx::touch_selection_snapshot).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TouchSelectionSnapshot {
    pub kind: TouchSelectionKind,
    /// Start handle for a range, or the caret anchor for `FieldCaret`.
    pub start: HandleAnchor,
    /// End handle for a range, or `None` for `FieldCaret`.
    pub end: Option<HandleAnchor>,
    /// Visible bounding box `[left, top, right, bottom]` of the selection in the snapshot's
    /// coordinate space (post-zoom window points for
    /// [`Runtime::touch_selection_snapshot`](crate::Runtime::touch_selection_snapshot), pre-zoom
    /// view points for [`Cx::touch_selection_snapshot`](crate::Cx::touch_selection_snapshot);
    /// `[0.0; 4]` when clipped completely out of sight).
    pub content_rect: [f32; 4],
    /// Whether the target allows edits (Cut and Paste).
    pub editable: bool,
    /// Whether a non-empty, non-secure selection exists (Copy; and Cut when `editable`).
    pub can_copy: bool,
    /// Whether Select All can select text in the active target.
    pub can_select_all: bool,
    /// Monotonic revision bumped on touch taps / field-menu opens / caret handle releases.
    pub revision: u64,
}

/// The layout-read key [`Cx::touch_selection_snapshot`] reads under (no element key starts with
/// `'\u{1}'`).
#[doc(hidden)] pub const TOUCH_SELECTION: &str = "\u{1}touch_selection";

/// Coordinate tolerance (view points) below which handle geometry is treated as unchanged.
const TOUCH_HANDLE_EPS: f32 = 1e-3;

/// Queued in-tree touch selection handle operation recorded on `TxCold` in call order.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum TouchHandleOp {
    Grab(TouchSelectionHandle, f32, f32),
    Drag(f32, f32),
    Release,
}

#[inline]
fn float_moved(a: f32, b: f32) -> bool {
    (a - b).abs().partial_cmp(&TOUCH_HANDLE_EPS).is_none_or(std::cmp::Ordering::is_gt)
}

#[inline]
fn anchor_moved(a: TouchHandleAnchor, b: TouchHandleAnchor) -> bool {
    a.visible != b.visible
        || float_moved(a.x, b.x)
        || float_moved(a.top, b.top)
        || float_moved(a.bottom, b.bottom)
}

#[inline]
fn rect_moved(a: [f32; 4], b: [f32; 4]) -> bool {
    a.iter().zip(b).any(|(&x, y)| float_moved(x, y))
}

/// Whether two [`TouchSelectionSnapshot`] values differ enough to re-run a view or invalidate a
/// `memo`: `1e-3` pt tolerance on coordinates and exact equality on flags, kind, and revision.
#[doc(hidden)] pub fn touch_selection_moved(
    a: Option<&TouchSelectionSnapshot>,
    b: Option<&TouchSelectionSnapshot>,
) -> bool {
    match (a, b) {
        (None, None) => false,
        (Some(a), Some(b)) => {
            a.kind != b.kind
                || a.editable != b.editable
                || a.can_copy != b.can_copy
                || a.can_select_all != b.can_select_all
                || a.revision != b.revision
                || anchor_moved(a.start, b.start)
                || match (a.end, b.end) {
                    (None, None) => false,
                    (Some(ae), Some(be)) => anchor_moved(ae, be),
                    _ => true,
                }
                || rect_moved(a.content_rect, b.content_rect)
        }
        _ => true,
    }
}

impl<S> Cx<S> {
    /// Clipped handle anchors and toolbar content rect for the active focused text field or
    /// `El::selectable` selection in logical view points (before [`Self::zoom`]), or `None` when
    /// no touch-selectable caret or range is active.
    ///
    /// Participates in layout settling, scroll updates, and [`memo`](crate::memo) invalidation:
    /// views and memos reading this re-run when a handle appears, disappears, clips out of view,
    /// changes kind/flags/revision, or moves past `1e-3` pt. For in-tree handle overlays, mark
    /// each handle element with
    /// [`El::preserve_focus_on_press`](crate::El::preserve_focus_on_press)`(true)` and
    /// [`El::keeps_text_selection`](crate::El::keeps_text_selection)`()` so grabbing a handle
    /// keeps the focused field and active selection intact, and drive drags with
    /// [`Tx::touch_handle_grab`](crate::Tx::touch_handle_grab),
    /// [`Tx::touch_handle_drag`](crate::Tx::touch_handle_drag), and
    /// [`Tx::touch_handle_release`](crate::Tx::touch_handle_release).
    #[cfg_attr(debug_assertions, track_caller)]
    #[inline(always)]
    pub fn touch_selection_snapshot(&self) -> Option<TouchSelectionSnapshot> {
        layout_read::note_read_at(
            &mut self.core.layout_reads.borrow_mut(),
            TOUCH_SELECTION,
            None,
            layout_read::debug_caller(),
        );
        let snap = self.core.layout.touch_selection.as_deref().copied();
        crate::memo::read_touch_selection(snap);
        snap
    }
}

impl crate::Tx {
    /// Starts dragging touch selection handle `handle` at view point `(x, y)` (matching
    /// [`Cx::touch_selection_snapshot`](crate::Cx::touch_selection_snapshot) and
    /// [`Drag::window_point`](crate::Drag::window_point)).
    ///
    /// Mark in-tree handle elements with
    /// [`El::preserve_focus_on_press`](crate::El::preserve_focus_on_press)`(true)` and
    /// [`El::keeps_text_selection`](crate::El::keeps_text_selection)`()` so pressing a handle does
    /// not blur the focused field or clear the selection. Non-finite coordinates are ignored.
    pub fn touch_handle_grab(&mut self, handle: TouchSelectionHandle, x: f32, y: f32) {
        crate::el::used::mark_selection();
        self.cold_mut()
            .touch_handle_ops
            .push(TouchHandleOp::Grab(handle, x, y));
    }

    /// Moves the currently grabbed touch selection handle to view point `(x, y)`, stopping short
    /// of the opposite end and driving viewport edge-scroll near scroll edges. Non-finite
    /// coordinates are ignored.
    pub fn touch_handle_drag(&mut self, x: f32, y: f32) {
        self.cold_mut()
            .touch_handle_ops
            .push(TouchHandleOp::Drag(x, y));
    }

    /// Releases any grabbed touch selection handle and stops edge scroll.
    pub fn touch_handle_release(&mut self) {
        self.cold_mut()
            .touch_handle_ops
            .push(TouchHandleOp::Release);
    }
}

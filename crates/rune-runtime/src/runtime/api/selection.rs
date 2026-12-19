//! Public touch text-selection handle API and pull-based incremental copy forwarders on
//! [`Runtime<S>`].
use super::*;

impl<S: 'static> Runtime<S> {
    /// Clipped handle geometry and toolbar avoidance rect for the active text field or
    /// `El::selectable` selection, in window points (after zoom).
    ///
    /// Endpoints scrolled out of the mounted virtual window or clipped by an ancestor viewport are
    /// reported with `visible: false`. Never builds unmounted virtual rows or collects selected
    /// text.
    #[inline(always)]
    pub fn touch_selection_snapshot(&self) -> Option<TouchSelectionSnapshot> {
        self.core().touch_selection_snapshot()
    }

    /// Starts dragging `handle` at window point `(window_x, window_y)` (after zoom).
    ///
    /// Preserves the exact opposite endpoint (including an unmounted virtual pin or a byte-0
    /// endpoint) and never builds unmounted virtual rows. Returns `true` when an active text field
    /// or `El::selectable` selection accepted the grab.
    #[inline(always)]
    pub fn touch_handle_grab(
        &mut self,
        handle: TouchSelectionHandle,
        window_x: f32,
        window_y: f32,
    ) -> bool {
        self.core_mut().touch_handle_grab(handle, window_x, window_y)
    }

    /// Moves the currently grabbed touch selection handle to window point `(window_x, window_y)`
    /// (after zoom), stopping short of the opposite end and driving viewport edge-scroll when held
    /// near a scroll edge. Returns `true` when the selection or caret moved.
    #[inline(always)]
    pub fn touch_handle_drag(&mut self, window_x: f32, window_y: f32) -> bool {
        self.with_scoped_driver(|core, app| core.touch_handle_drag(app, window_x, window_y))
    }

    /// Releases any grabbed touch selection handle and stops edge scroll.
    #[inline(always)]
    pub fn touch_handle_release(&mut self) {
        self.core_mut().touch_handle_release();
    }

    /// Begins a pull-based, bounded incremental copy of the active non-empty `El::selectable`
    /// selection without building any unmounted virtual rows.
    ///
    /// Drive the returned [`SelectionCopyJob`] with [`Self::step_selection_copy`] between frames.
    /// Returns `None` when no non-empty selectable selection is active.
    #[inline(always)]
    pub fn begin_selection_copy(&self) -> Option<SelectionCopyJob> {
        self.core().begin_selection_copy()
    }

    /// Advances an in-progress [`SelectionCopyJob`] by at most `budget` rows and UTF-8 bytes.
    ///
    /// The job stays valid across `frame()` and scroll commits while both selection endpoints and
    /// the virtual list's row keys within the selected span match. On completion, any enclosing
    /// `El::selection_copy` / `El::selection_copy_html` hooks run.
    #[inline(always)]
    pub fn step_selection_copy(
        &self,
        job: &mut SelectionCopyJob,
        budget: SelectionCopyBudget,
    ) -> SelectionCopyStep {
        let (core, app) = self.split();
        core.step_selection_copy(&app, job, budget)
    }

    /// Clipped hit-test of window point `(window_x, window_y)` (after zoom) to an element-addressed
    /// endpoint `(list_path, row_key, child_path, byte_offset)` inside `El::selection_group(true)`
    /// `group` (key, key path, or full tree path). Returns `None` over no mounted virtual-list
    /// selectable text, clipped-out text, or non-finite coordinates.
    #[inline(always)]
    pub fn virtual_selection_hit_test(
        &self,
        group: &str,
        window_x: f32,
        window_y: f32,
    ) -> Option<VirtualSelectionHit> {
        self.core().virtual_selection_hit_test(group, window_x, window_y)
    }

    /// Compares two virtual-list endpoints in document order without building unmounted rows.
    ///
    /// Orders distinct rows by row index, distinct `child_path`s inside a mounted row by tree
    /// order (returning [`VirtualSelectionQuery::Unmounted`] when that row is unmounted), and
    /// matching `(row_key, child_path)` endpoints by UTF-8 byte offset.
    #[inline(always)]
    pub fn compare_virtual_endpoints(
        &self,
        a: &VirtualSelectionEndpoint,
        b: &VirtualSelectionEndpoint,
    ) -> VirtualSelectionQuery<std::cmp::Ordering> {
        let (core, app) = self.split();
        core.compare_virtual_endpoints_with_app(&app, a, b)
    }

    /// Clipped caret and visual line geometry for `endpoint` in window points (after zoom), with
    /// resolved writing direction and `affinity`. Returns [`VirtualSelectionQuery::Unmounted`]
    /// when the row key exists but is unmounted, or [`VirtualSelectionQuery::Missing`] when the
    /// list, row key, or mounted `child_path` is gone.
    #[inline(always)]
    pub fn virtual_selection_endpoint_geometry(
        &self,
        endpoint: &VirtualSelectionEndpoint,
        affinity: VirtualSelectionAffinity,
    ) -> VirtualSelectionQuery<VirtualEndpointGeometry> {
        let (core, app) = self.split();
        core.virtual_selection_endpoint_geometry(&app, endpoint, affinity)
    }

    /// Clipped selection highlight rectangles for `anchor..focus` in window points (after zoom),
    /// tagging which rectangles hold the logical start/end and reporting each endpoint's mount
    /// status (`Mounted`, `Unmounted`, or `Missing`). Never builds unmounted rows.
    #[inline(always)]
    pub fn virtual_selection_range_geometry(
        &self,
        anchor: &VirtualSelectionEndpoint,
        focus: &VirtualSelectionEndpoint,
    ) -> VirtualRangeGeometry {
        let (core, app) = self.split();
        core.virtual_selection_range_geometry(&app, anchor, focus)
    }

    /// Sets the active host-driven selection from `anchor` to `focus` (preserving backward
    /// selections) without changing keyboard focus and without building or pinning unmounted
    /// virtual rows.
    ///
    /// Mounted endpoints are clamped to valid UTF-8 character boundaries immediately; unmounted
    /// endpoints stay symbolic and clamp on mount or copy. Bumps
    /// [`Self::virtual_selection_revision`] when changed.
    #[inline(always)]
    pub fn set_virtual_selection(
        &mut self,
        anchor: VirtualSelectionEndpoint,
        focus: VirtualSelectionEndpoint,
    ) -> bool {
        let (core, app) = self.split_mut();
        core.set_virtual_selection(&app, anchor, focus)
    }

    /// Reads back the active virtual-list selection (host-driven or user-made) without building
    /// any unmounted rows.
    #[inline(always)]
    pub fn virtual_selection(&self) -> Option<VirtualSelectionRange> {
        self.core().virtual_selection()
    }

    /// Clears the active selectable selection without touching keyboard focus and stops any active
    /// host-driven edge scroll. Returns `true` when a selection was cleared.
    #[inline(always)]
    pub fn clear_virtual_selection(&mut self) -> bool {
        self.core_mut().clear_virtual_selection()
    }

    /// Pollable monotonic revision counter bumped whenever the selectable selection is set,
    /// moved, clamped on mount, cleared, or dropped (e.g. when a `row_key` leaves the list).
    #[inline(always)]
    pub fn virtual_selection_revision(&self) -> u64 {
        self.core().virtual_selection_revision()
    }

    /// Hides or shows Rune's own selectable highlight and selectable `touch_selection_snapshot()`
    /// for selection group `group` while the host draws native selection chrome, without affecting
    /// any focused `text_input`. Returns `true` when `group` resolved to a live selection group.
    #[inline(always)]
    pub fn set_virtual_selection_ui_hidden(&mut self, group: &str, hidden: bool) -> bool {
        self.core_mut().set_virtual_selection_ui_hidden(group, hidden)
    }

    /// Whether Rune's own selectable highlight and touch selection handles are hidden for `group`.
    #[inline(always)]
    pub fn virtual_selection_ui_hidden(&self, group: &str) -> bool {
        self.core().virtual_selection_ui_hidden(group)
    }

    /// Copies the text between `anchor` and `focus` (forward or reversed) in the same virtual list
    /// without modifying the active selection or keyboard focus.
    ///
    /// Uses an enclosing `El::virtual_document_copy` provider when applicable; otherwise builds
    /// unmounted rows on demand bounded by Rune's copy limits with UTF-8 char-boundary clamping.
    #[inline(always)]
    pub fn virtual_selection_text(
        &self,
        anchor: &VirtualSelectionEndpoint,
        focus: &VirtualSelectionEndpoint,
    ) -> Option<String> {
        let (core, app) = self.split();
        core.virtual_selection_text(&app, anchor, focus)
    }

    /// Feeds a host handle drag point (in window points, after zoom) for selection group `group`
    /// into Rune's edge-scroll pump without mutating the selection. Returns the pump status and
    /// consumes any scroll delta accumulated since the previous update/stop.
    #[inline(always)]
    pub fn virtual_selection_edge_scroll_update(
        &mut self,
        group: &str,
        window_x: f32,
        window_y: f32,
    ) -> VirtualEdgeScrollStatus {
        self.core_mut()
            .virtual_selection_edge_scroll_update(group, window_x, window_y)
    }

    /// Non-destructive snapshot of the host edge-scroll pump and accumulated scroll delta.
    #[inline(always)]
    pub fn virtual_selection_edge_scroll_status(&self) -> VirtualEdgeScrollStatus {
        self.core().virtual_selection_edge_scroll_status()
    }

    /// Stops host-driven edge scrolling (call when the native handle drag releases).
    #[inline(always)]
    pub fn virtual_selection_edge_scroll_stop(&mut self) {
        self.core_mut().virtual_selection_edge_scroll_stop();
    }
}
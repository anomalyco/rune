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
}
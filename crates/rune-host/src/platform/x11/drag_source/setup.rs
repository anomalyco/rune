//! Cross-platform X11 XDND drag-source window and pointer/keyboard grab setup contract.
//!
//! X11 rejects `GrabPointer` and `GrabKeyboard` with `NotViewable` unless the grab window is
//! currently mapped (`MapState::VIEWABLE`). Keeping the ordered acquisition and rollback logic
//! here lets unit tests verify the grab target, viewability ordering, and failure cleanup on
//! every host without a live X server.

use crate::Mods;

/// Geometry and class specification for the dedicated X11 XDND source/grab window.
///
/// An off-screen `InputOnly` override-redirect child of root has no pixels or compositor
/// surface, yet becomes `MapState::VIEWABLE` synchronously on `MapWindow` because
/// `override_redirect` bypasses `SubstructureRedirect`. That satisfies X11's viewability
/// requirement for `GrabPointer` and `GrabKeyboard` without flashing a visible window or
/// interfering with drop-target hit testing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct SourceWindowSpec {
    pub x: i16,
    pub y: i16,
    pub width: u16,
    pub height: u16,
    pub input_only: bool,
    pub override_redirect: bool,
}

/// Specification used for the XDND source window created by [`acquire_drag_session`].
#[doc(hidden)] pub const SOURCE_WINDOW_SPEC: SourceWindowSpec = SourceWindowSpec {
    x: -100,
    y: -100,
    width: 1,
    height: 1,
    input_only: true,
    override_redirect: true,
};

/// Outcome of an X11 `GrabPointer` request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum PointerGrabOutcome {
    Success,
    NotViewable,
    AlreadyGrabbed,
    Other,
}

/// Live window, server timestamp, and initial pointer snapshot returned by
/// [`acquire_drag_session`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct AcquiredDragWindow {
    pub source_window: u32,
    pub timestamp: u32,
    pub initial_pointer: (i16, i16, Mods),
}

/// Server operations invoked in order by [`acquire_drag_session`].
#[doc(hidden)] pub trait GrabSessionOps {
    /// Creates the dedicated off-screen XDND source window with `spec`.
    fn create_source_window(&mut self, spec: SourceWindowSpec) -> Option<u32>;
    /// Writes `XdndTypeList`, `XdndActionList`, and `XdndActionDescription` onto `source_window`.
    fn write_xdnd_properties(&mut self, source_window: u32);
    /// Acquires an X server timestamp via `PropertyNotify` on `source_window`.
    fn acquire_timestamp(&mut self, source_window: u32) -> u32;
    /// Claims `XdndSelection` ownership on `source_window` and verifies ownership per ICCCM.
    fn claim_selection(&mut self, source_window: u32, timestamp: u32) -> bool;
    /// Maps `source_window` so it becomes viewable before grabbing the pointer and keyboard.
    fn map_source_window(&mut self, source_window: u32) -> bool;
    /// Releases winit's implicit `ButtonPress` pointer grab before our private connection grabs.
    fn ungrab_origin_pointer(&mut self);
    /// Grabs the pointer on `grab_window`, which must already be mapped and viewable.
    fn grab_pointer(&mut self, grab_window: u32) -> PointerGrabOutcome;
    /// Best-effort keyboard grab on `grab_window` for Escape cancellation and modifier updates.
    fn grab_keyboard(&mut self, grab_window: u32);
    /// Queries root pointer position, modifier state, and whether primary button 1 is pressed.
    fn query_root_pointer(&mut self) -> Option<(i16, i16, Mods, bool)>;
    /// Releases active pointer and keyboard grabs on the drag connection.
    fn ungrab_input(&mut self);
    /// Unmaps and destroys `source_window` and flushes the connection.
    fn destroy_source_window(&mut self, source_window: u32);
}

/// Creates, maps, and acquires the X11 XDND source window plus pointer/keyboard grabs.
///
/// Rolls back grabs and destroys `source_window` cleanly on any failure or early button release.
#[doc(hidden)] pub fn acquire_drag_session(ops: &mut impl GrabSessionOps) -> Option<AcquiredDragWindow> {
    let source_window = ops.create_source_window(SOURCE_WINDOW_SPEC)?;
    ops.write_xdnd_properties(source_window);
    let timestamp = ops.acquire_timestamp(source_window);
    if !ops.claim_selection(source_window, timestamp) {
        ops.destroy_source_window(source_window);
        return None;
    }
    if !ops.map_source_window(source_window) {
        ops.destroy_source_window(source_window);
        return None;
    }
    ops.ungrab_origin_pointer();
    if ops.grab_pointer(source_window) != PointerGrabOutcome::Success {
        ops.destroy_source_window(source_window);
        return None;
    }
    ops.grab_keyboard(source_window);
    let Some((root_x, root_y, mods, button1_down)) = ops.query_root_pointer() else {
        ops.ungrab_input();
        ops.destroy_source_window(source_window);
        return None;
    };
    if !button1_down {
        ops.ungrab_input();
        ops.destroy_source_window(source_window);
        return None;
    }
    Some(AcquiredDragWindow {
        source_window,
        timestamp,
        initial_pointer: (root_x, root_y, mods),
    })
}
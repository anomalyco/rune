//! Cross-window in-app drag target resolution: OS z-order hit-testing on Windows
//! (`WindowFromPoint`) and macOS (`+[NSWindow windowNumberAtPoint:belowWindowWithWindowNumber:]`),
//! with front-to-back focus-order fallback on Wayland, X11, and other platforms.

use std::sync::OnceLock;

use super::AnyHost;

type RouteCrossWindowFn = fn(
    &mut [Option<Box<dyn AnyHost>>],
    &FocusOrder,
    usize,
    DragRouteEvent,
) -> DragRouteOutcome;

static APP_DRAG_ROUTE_HOOK: OnceLock<RouteCrossWindowFn> = OnceLock::new();

#[cold]
#[inline(never)]
fn register_app_drag_hooks_cold() {
    super::host::any_host::register_app_drag_host_hooks();
    APP_DRAG_ROUTE_HOOK.set(route_cross_window_app_drag_impl).ok();
}

#[inline(always)]
fn app_drag_route_hook() -> Option<&'static RouteCrossWindowFn> {
    if let Some(route) = APP_DRAG_ROUTE_HOOK.get() {
        return Some(route);
    }
    if crate::el::used::app_drag_used() {
        register_app_drag_hooks_cold();
        return APP_DRAG_ROUTE_HOOK.get();
    }
    None
}

/// Result of asking the OS which top-level native window is visually frontmost under a screen point.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum OsTopWindow {
    /// OS z-order hit-test is unavailable on this platform or environment: fall back to focus order.
    #[cfg_attr(target_os = "windows", allow(dead_code))]
    Unsupported,
    /// The OS definitively identified native window `id` (belonging to this app or another app) as
    /// frontmost under the point.
    #[cfg_attr(not(any(target_os = "windows", target_os = "macos")), allow(dead_code))]
    Window(u64),
    /// The OS definitively reported that no interactive window lies under the point (desktop,
    /// off-screen, or only click-through surfaces).
    #[cfg_attr(not(any(target_os = "windows", target_os = "macos")), allow(dead_code))]
    None,
}

/// Screen-space drag pointer coordinates paired with the OS frontmost-window probe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct AppDragScreenPoint {
    /// Desktop physical pixels matching [`crate::runtime::RuntimeCore::window_point_from_screen`].
    pub screen: (i32, i32),
    /// OS-queried frontmost native window under the pointer.
    pub os_top: OsTopWindow,
}

/// One window inspected during cross-window in-app drag hit-testing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct DragTargetCandidate {
    /// Slot index in `Windows::hosts`.
    pub slot: usize,
    /// Native OS window handle or window number when known (`HWND` on Windows,
    /// `NSWindow.windowNumber` on macOS).
    pub native_id: Option<u64>,
    /// `true` when the window is currently shown, not minimized, and accepts pointer hit-tests
    /// (neither click-through nor concealed).
    pub visible: bool,
    /// `true` when the window uses `WindowLevel::AlwaysOnTop`.
    pub always_on_top: bool,
    /// `true` when the screen point lies inside the window's content viewport.
    pub contains_point: bool,
}

/// Resolved destination for an active cross-window in-app drag event at a screen point.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum DragTarget {
    /// Deliver to the Rune window at `slot` (either the source window or another window).
    Window(usize),
    /// One of this app's own visible windows is visually frontmost at the point, but the point
    /// falls outside its content viewport (for example on its native titlebar or frame). Clear
    /// hovers and cancel on release without dropping through to a covered window underneath.
    OwnWindowChrome,
    /// No visible window of this app is frontmost at the point (either outside every Rune window
    /// or covered by another application's window). Clear hovers and report `ReleasedOutside` on
    /// release.
    Outside,
}

/// Front-to-back ordering of host slots maintained from window creation, focus, and cleanup.
///
/// Index `0` is the most recently focused or opened window.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct FocusOrder {
    #[doc(hidden)] pub slots: Vec<usize>,
}

impl FocusOrder {
    /// Moves `slot` to the front of the z-order stack (index `0`), deduplicating any prior entry.
    #[doc(hidden)] pub fn promote(&mut self, slot: usize) {
        if let Some(pos) = self.slots.iter().position(|&s| s == slot) {
            if pos > 0 {
                self.slots[..=pos].rotate_right(1);
            }
            return;
        }
        self.slots.insert(0, slot);
    }

    /// Retains only slots for which `keep(slot)` returns `true`, preserving relative order.
    #[doc(hidden)] pub fn retain(&mut self, mut keep: impl FnMut(usize) -> bool) {
        self.slots.retain(|&slot| keep(slot));
    }

    /// Host slots ordered front-to-back.
    #[inline]
    #[doc(hidden)] pub fn slots(&self) -> &[usize] {
        &self.slots
    }
}

/// Whether a host window is eligible to receive cross-window in-app payload drags: shown, not
/// minimized, not click-through, and not concealed.
#[doc(hidden)] pub const fn drag_target_visible(
    shown: bool,
    minimized: bool,
    click_through: bool,
    concealed: bool,
) -> bool {
    shown && !minimized && !click_through && !concealed
}

/// Picks the topmost Rune window under a drag point from `candidates`, preferring the OS z-order
/// probe (`os_top`) when available and falling back to `focus_order` (with `always_on_top` windows
/// above normal windows).
#[doc(hidden)] pub fn resolve_drag_target(
    candidates: &[DragTargetCandidate],
    os_top: OsTopWindow,
    focus_order: &[usize],
) -> DragTarget {
    match os_top {
        OsTopWindow::Window(top_id) => {
            if let Some(candidate) = candidates
                .iter()
                .find(|c| c.visible && c.native_id == Some(top_id))
            {
                if candidate.contains_point {
                    DragTarget::Window(candidate.slot)
                } else {
                    DragTarget::OwnWindowChrome
                }
            } else {
                DragTarget::Outside
            }
        }
        OsTopWindow::None => DragTarget::Outside,
        OsTopWindow::Unsupported => {
            pick_by_focus_order(candidates, focus_order, true)
                .or_else(|| pick_by_focus_order(candidates, focus_order, false))
                .map_or(DragTarget::Outside, DragTarget::Window)
        }
    }
}

fn pick_by_focus_order(
    candidates: &[DragTargetCandidate],
    focus_order: &[usize],
    always_on_top: bool,
) -> Option<usize> {
    let matches = |c: &&DragTargetCandidate| {
        c.visible && c.contains_point && c.always_on_top == always_on_top
    };
    for &slot in focus_order {
        if candidates.iter().any(|c| c.slot == slot && matches(&c)) {
            return Some(slot);
        }
    }
    // Safety net for any live window not yet recorded in `focus_order`: prefer later-created slots.
    candidates.iter().rfind(matches).map(|c| c.slot)
}

/// Drag event kind routed by [`route_cross_window_app_drag`].
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub enum DragRouteEvent {
    Move(winit::dpi::PhysicalPosition<f64>),
    Release,
}

/// Effect of cross-window drag routing on the source window's normal `window_event` dispatch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct DragRouteOutcome {
    /// `true` when cross-window routing already handled or suppressed the source event, so the
    /// caller must not pass this event through to `source_slot.window_event`.
    pub skip_source_event: bool,
    /// `true` when hosts should be checked for pending cross-window drag outcomes or stale hover.
    pub wake_pending: bool,
}

/// Routes a `CursorMoved` or left-button `MouseInput::Released` event arriving on `source_slot`
/// while an in-app drag is globally active, delivering to the visually topmost window under the
/// pointer (including when another window covers `source_slot`'s own viewport).
#[doc(hidden)] pub fn route_cross_window_app_drag(
    hosts: &mut [Option<Box<dyn AnyHost>>],
    focus_order: &FocusOrder,
    source_slot: usize,
    event: DragRouteEvent,
) -> DragRouteOutcome {
    if let Some(route) = app_drag_route_hook() {
        return route(hosts, focus_order, source_slot, event);
    }
    #[cfg(any(test, feature = "test-hooks"))]
    {
        route_cross_window_app_drag_impl(hosts, focus_order, source_slot, event)
    }
    #[cfg(not(any(test, feature = "test-hooks")))]
    {
        let _ = (hosts, focus_order, source_slot, event);
        DragRouteOutcome { skip_source_event: false, wake_pending: false }
    }
}

fn route_cross_window_app_drag_impl(
    hosts: &mut [Option<Box<dyn AnyHost>>],
    focus_order: &FocusOrder,
    source_slot: usize,
    event: DragRouteEvent,
) -> DragRouteOutcome {
    let point = match hosts.get(source_slot).and_then(Option::as_ref) {
        Some(source) => match event {
            DragRouteEvent::Move(pos) => source.app_drag_screen(pos),
            DragRouteEvent::Release => source.app_drag_last_screen(),
        },
        None => None,
    };
    let Some(AppDragScreenPoint { screen: (sx, sy), os_top }) = point else {
        return DragRouteOutcome { skip_source_event: false, wake_pending: false };
    };

    let candidates: Vec<DragTargetCandidate> = hosts
        .iter()
        .enumerate()
        .filter_map(|(slot, host)| host.as_ref()?.app_drag_target_candidate(slot, sx, sy))
        .collect();
    let target = resolve_drag_target(&candidates, os_top, focus_order.slots());

    let keep_slot = match target {
        DragTarget::Window(slot) => Some(slot),
        DragTarget::OwnWindowChrome | DragTarget::Outside => None,
    };
    for (slot, host) in hosts.iter_mut().enumerate() {
        if slot != source_slot
            && Some(slot) != keep_slot
            && let Some(host) = host.as_mut()
        {
            host.clear_cross_window_app_drag_hover();
        }
    }

    match (target, event) {
        (DragTarget::Window(slot), _) if slot == source_slot => {
            DragRouteOutcome { skip_source_event: false, wake_pending: false }
        }
        (DragTarget::Window(remote_slot), DragRouteEvent::Move(pos)) => {
            let delivered = hosts
                .get_mut(remote_slot)
                .and_then(Option::as_mut)
                .is_some_and(|h| h.deliver_cross_window_app_drag(sx, sy, false));
            if let Some(Some(source)) = hosts.get_mut(source_slot) {
                source.note_app_drag_in_app();
                source.track_covered_app_drag_move(pos);
            }
            DragRouteOutcome { skip_source_event: true, wake_pending: delivered }
        }
        (DragTarget::Window(remote_slot), DragRouteEvent::Release) => {
            let delivered = hosts
                .get_mut(remote_slot)
                .and_then(Option::as_mut)
                .is_some_and(|h| h.deliver_cross_window_app_drag(sx, sy, true));
            if !delivered && let Some(Some(source)) = hosts.get_mut(source_slot) {
                let _ = source.finish_covered_app_drag_release(true, Some((sx, sy)));
            }
            DragRouteOutcome { skip_source_event: true, wake_pending: true }
        }
        (DragTarget::OwnWindowChrome, DragRouteEvent::Move(pos)) => {
            if let Some(Some(source)) = hosts.get_mut(source_slot) {
                source.track_covered_app_drag_move(pos);
            }
            DragRouteOutcome { skip_source_event: true, wake_pending: false }
        }
        (DragTarget::Outside, DragRouteEvent::Move(pos)) => {
            let handed_off = hosts
                .get_mut(source_slot)
                .and_then(Option::as_mut)
                .is_some_and(|s| s.handoff_app_drag_to_os(pos));
            if !handed_off && let Some(Some(source)) = hosts.get_mut(source_slot) {
                source.track_covered_app_drag_move(pos);
            }
            DragRouteOutcome { skip_source_event: true, wake_pending: handed_off }
        }
        (DragTarget::OwnWindowChrome, DragRouteEvent::Release) => {
            let finished = hosts
                .get_mut(source_slot)
                .and_then(Option::as_mut)
                .is_some_and(|s| s.finish_covered_app_drag_release(false, None));
            DragRouteOutcome { skip_source_event: finished, wake_pending: finished }
        }
        (DragTarget::Outside, DragRouteEvent::Release) => {
            let finished = hosts
                .get_mut(source_slot)
                .and_then(Option::as_mut)
                .is_some_and(|s| s.finish_covered_app_drag_release(true, Some((sx, sy))));
            DragRouteOutcome { skip_source_event: finished, wake_pending: finished }
        }
    }
}

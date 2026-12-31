//! Per-display Wayland last-pointer and focused-window output tracker.
//!
//! Core Wayland does not let clients query a global pointer position outside their own surfaces.
//! Recording every pointer/touch enter and motion on Rune's Wayland windows and layer-shell
//! overlays (together with the surface's `wl_output` global name) lets `DisplayTarget::UnderPointer`
//! and `OverlayPlacement::AtPointer` open on the pointer's display and compute clamped logical
//! margins, falling back cleanly to the focused Rune window's output and then the primary output
//! when no pointer has ever entered a Rune surface or a tracked output was unplugged.

use std::sync::{Mutex, OnceLock};

use rune_core::fx::FxHashMap;

/// Last pointer location observed on a Wayland Rune surface (a winit window or a layer-shell
/// overlay/catcher).
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct PointerSnapshot {
    /// Registry-global `wl_output` name (`NativeDisplayId::Wayland`).
    pub output_id: u32,
    /// Logical coordinates in display points. For layer-shell overlays and catchers whose
    /// output-local origin is known, these are output-local points; for floating Wayland toplevel
    /// windows (whose output origin Wayland does not expose), these are surface-local logical
    /// points. `None` when only an enter event has been seen on this output without motion yet.
    pub position: Option<(f32, f32)>,
}

/// Identifies a Rune window holding focus on a Wayland display so a blur or close of another
/// window never clears the currently focused window's output.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[doc(hidden)] pub struct FocusOwner(pub u64);

/// Pure per-display pointer and focus-output state for Wayland `DisplayTarget::UnderPointer` and
/// `OverlayPlacement::AtPointer`.
#[derive(Clone, Debug, Default, PartialEq)]
#[doc(hidden)] pub struct Tracker {
    #[doc(hidden)] pub last_pointer: Option<PointerSnapshot>,
    #[doc(hidden)] pub focused_window: Option<(FocusOwner, Option<u32>)>,
}

impl Tracker {
    /// Records that the pointer entered a Rune surface on `output_id` without a coordinate yet.
    /// Keeps an existing coordinate if the pointer was already tracked on the same output, and
    /// clears stale coordinates when switching to a different output.
    #[doc(hidden)] pub fn record_pointer_enter(&mut self, output_id: u32) {
        if let Some(prev) = self.last_pointer
            && prev.output_id == output_id
        {
            return;
        }
        self.last_pointer = Some(PointerSnapshot { output_id, position: None });
    }

    /// Records a pointer or touch position in logical display points on `output_id`. Non-finite
    /// coordinates record only the output (preserving enter semantics without poisoning math).
    #[doc(hidden)] pub fn record_pointer_motion(&mut self, output_id: u32, position: (f32, f32)) {
        if position.0.is_finite() && position.1.is_finite() {
            self.last_pointer = Some(PointerSnapshot { output_id, position: Some(position) });
        } else {
            self.record_pointer_enter(output_id);
        }
    }

    /// Records a focus gain or loss for `owner` on `output_id`.
    #[doc(hidden)] pub fn record_focus(&mut self, owner: FocusOwner, focused: bool, output_id: Option<u32>) {
        if focused {
            self.focused_window = Some((owner, output_id));
        } else if self.focused_window.is_some_and(|(cur, _)| cur == owner) {
            self.focused_window = None;
        }
    }

    /// Updates the tracked output for `owner` if it currently holds focus (for example after the
    /// window moves across monitors).
    #[doc(hidden)] pub fn update_focused_output(&mut self, owner: FocusOwner, output_id: Option<u32>) {
        if let Some((cur, out)) = &mut self.focused_window
            && *cur == owner
        {
            *out = output_id;
        }
    }

    /// Clears `owner` if it currently holds focus (when its window hides, releases, or closes).
    #[doc(hidden)] pub fn clear_focus(&mut self, owner: FocusOwner) {
        if self.focused_window.is_some_and(|(cur, _)| cur == owner) {
            self.focused_window = None;
        }
    }

    /// Last observed pointer snapshot, if any.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn last_pointer(&self) -> Option<PointerSnapshot> {
        self.last_pointer
    }

    /// Output currently occupied by the focused Rune window, if known.
    #[doc(hidden)] pub fn focused_output(&self) -> Option<u32> {
        self.focused_window.and_then(|(_, out)| out)
    }

    /// Resolves `DisplayTarget::UnderPointer` against currently connected `wl_output` IDs in
    /// priority order:
    /// 1. Tracked pointer output (if still connected)
    /// 2. Focused Rune window output (if still connected)
    /// 3. `primary` output (if provided and still connected)
    ///
    /// Returns `None` when none of those match a connected output (letting layer-shell pass
    /// `None` to the compositor or `choose_output_index` fall back to the first output).
    #[doc(hidden)] pub fn resolve_output(&self, connected_outputs: &[u32], primary: Option<u32>) -> Option<u32> {
        self.last_pointer
            .map(|p| p.output_id)
            .filter(|id| connected_outputs.contains(id))
            .or_else(|| self.focused_output().filter(|id| connected_outputs.contains(id)))
            .or_else(|| primary.filter(|id| connected_outputs.contains(id)))
    }

    /// Picks the index inside `connected_outputs` for `DisplayTarget::UnderPointer`:
    /// tracked pointer output -> focused window output -> `primary_index` -> first connected output.
    #[doc(hidden)] pub fn choose_output_index(
        &self,
        connected_outputs: &[u32],
        primary_index: Option<usize>,
    ) -> Option<usize> {
        let primary_id = primary_index.and_then(|i| connected_outputs.get(i).copied());
        if let Some(id) = self.resolve_output(connected_outputs, primary_id)
            && let Some(idx) = connected_outputs.iter().position(|&o| o == id)
        {
            return Some(idx);
        }
        (!connected_outputs.is_empty()).then_some(0)
    }

    /// Returns the last tracked logical pointer coordinates when they belong to `output_id` (or
    /// any output when `output_id` is `None`). Never returns coordinates observed on a different
    /// output.
    #[doc(hidden)] pub fn pointer_position_for(&self, output_id: Option<u32>) -> Option<(f32, f32)> {
        let snap = self.last_pointer?;
        if let Some(want) = output_id
            && snap.output_id != want
        {
            return None;
        }
        snap.position
    }
}

static TRACKERS: OnceLock<Mutex<FxHashMap<usize, Tracker>>> = OnceLock::new();

fn store() -> &'static Mutex<FxHashMap<usize, Tracker>> {
    TRACKERS.get_or_init(|| Mutex::new(FxHashMap::default()))
}

fn with_tracker<R>(display: usize, f: impl FnOnce(&mut Tracker) -> R) -> R {
    let mut map = crate::sync::lock_unpoisoned(store());
    f(map.entry(display).or_default())
}

fn read_tracker<R>(display: Option<usize>, f: impl FnOnce(&Tracker) -> R) -> Option<R> {
    let display = display?;
    let map = crate::sync::lock_unpoisoned(store());
    map.get(&display).map(f)
}

/// Records pointer entry on `output_id` for `display`.
#[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(dead_code))]
#[doc(hidden)] pub fn record_pointer_enter(display: usize, output_id: u32) {
    with_tracker(display, |t| t.record_pointer_enter(output_id));
}

/// Records pointer/touch motion on `output_id` for `display`.
#[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(dead_code))]
#[doc(hidden)] pub fn record_pointer_motion(display: usize, output_id: u32, position: (f32, f32)) {
    with_tracker(display, |t| t.record_pointer_motion(output_id, position));
}

/// Records a window focus change for `owner` on `display`.
#[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(dead_code))]
#[doc(hidden)] pub fn record_focus(display: usize, owner: FocusOwner, focused: bool, output_id: Option<u32>) {
    with_tracker(display, |t| t.record_focus(owner, focused, output_id));
}

/// Updates the output of `owner` on `display` if it currently holds focus.
#[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(dead_code))]
#[doc(hidden)] pub fn update_focused_output(display: usize, owner: FocusOwner, output_id: Option<u32>) {
    with_tracker(display, |t| t.update_focused_output(owner, output_id));
}

/// Clears focus ownership for `owner` on `display`.
#[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(dead_code))]
#[doc(hidden)] pub fn clear_focus(display: usize, owner: FocusOwner) {
    with_tracker(display, |t| t.clear_focus(owner));
}

/// Resolves `DisplayTarget::UnderPointer` to a connected `wl_output` global name for `display`.
#[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(dead_code))]
#[doc(hidden)] pub fn resolve_under_pointer_output(
    display: Option<usize>,
    connected_outputs: &[u32],
    primary: Option<u32>,
) -> Option<u32> {
    read_tracker(display, |t| t.resolve_output(connected_outputs, primary))
        .flatten()
        .or_else(|| primary.filter(|id| connected_outputs.contains(id)))
}

/// Chooses the monitor index inside `connected_outputs` for `DisplayTarget::UnderPointer`.
#[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(dead_code))]
#[doc(hidden)] pub fn choose_under_pointer_index(
    display: Option<usize>,
    connected_outputs: &[u32],
    primary_index: Option<usize>,
) -> Option<usize> {
    if let Some(idx) = read_tracker(display, |t| t.choose_output_index(connected_outputs, primary_index)).flatten() {
        return Some(idx);
    }
    primary_index
        .filter(|&i| i < connected_outputs.len())
        .or_else(|| (!connected_outputs.is_empty()).then_some(0))
}

/// Returns the last tracked logical pointer coordinates for `display` on `output_id`.
#[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(dead_code))]
#[doc(hidden)] pub fn pointer_position_for_output(display: Option<usize>, output_id: Option<u32>) -> Option<(f32, f32)> {
    read_tracker(display, |t| t.pointer_position_for(output_id)).flatten()
}

/// Removes a test display entry from the process-wide tracker store.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn clear_display_for_test(display: usize) {
    crate::sync::lock_unpoisoned(store()).remove(&display);
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub fn display_key(raw: winit::raw_window_handle::RawDisplayHandle) -> Option<usize> {
    match raw {
        winit::raw_window_handle::RawDisplayHandle::Wayland(display) => Some(display.display.as_ptr() as usize),
        _ => None,
    }
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
fn window_wayland_ids(window: &winit::window::Window) -> Option<(usize, FocusOwner)> {
    use winit::platform::wayland::WindowExtWayland;
    let display = window.wayland_display_ptr()?.as_ptr() as usize;
    let surface = window.wayland_surface_ptr()?.as_ptr() as u64;
    Some((display, FocusOwner(surface)))
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
fn window_output_id(window: &winit::window::Window) -> Option<u32> {
    use winit::platform::wayland::MonitorHandleExtWayland;
    window.current_monitor().map(|m| m.native_id())
}

/// Records pointer enter on a winit Wayland window's current output.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub fn note_window_enter(window: &winit::window::Window) {
    let Some((display, _)) = window_wayland_ids(window) else { return };
    if let Some(output_id) = window_output_id(window) {
        record_pointer_enter(display, output_id);
    }
}

/// Records pointer or touch motion on a winit Wayland window, converting physical coordinates into
/// compositor logical points using `window.scale_factor()`.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub fn note_window_motion(window: &winit::window::Window, phys_x: f64, phys_y: f64) {
    let Some((display, _)) = window_wayland_ids(window) else { return };
    let Some(output_id) = window_output_id(window) else { return };
    let scale = window.scale_factor();
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    record_pointer_motion(display, output_id, ((phys_x / scale) as f32, (phys_y / scale) as f32));
}

/// Records focus gain/loss on a winit Wayland window together with its current output.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub fn note_window_focus(window: &winit::window::Window, focused: bool) {
    let Some((display, owner)) = window_wayland_ids(window) else { return };
    let output_id = focused.then(|| window_output_id(window)).flatten();
    record_focus(display, owner, focused, output_id);
}

/// Refreshes the focused window's tracked output when a Wayland window changes monitor/scale.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub fn note_window_output_changed(window: &winit::window::Window) {
    let Some((display, owner)) = window_wayland_ids(window) else { return };
    update_focused_output(display, owner, window_output_id(window));
}

/// Clears focus tracking for a Wayland window that is hiding, releasing, or closing.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub fn clear_window_focus(window: &winit::window::Window) {
    let Some((display, owner)) = window_wayland_ids(window) else { return };
    clear_focus(display, owner);
}

/// Converts a `rune-window` [`winit::platform::stylus::StylusTelemetry`] snapshot into Rune's
/// W3C Pointer Events Level 3 [`crate::el::PointerTelemetry`].
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[inline]
#[doc(hidden)] pub fn stylus_to_pointer_telemetry(
    s: winit::platform::stylus::StylusTelemetry,
) -> crate::el::PointerTelemetry {
    use winit::platform::stylus::StylusToolKind;
    if s.tool == StylusToolKind::Mouse {
        return crate::el::PointerTelemetry::mouse_with_id(s.pointer_id);
    }
    let mut metrics = crate::PointerMetrics::new()
        .with_tilt(s.tilt_x, s.tilt_y)
        .with_twist(s.twist)
        .with_eraser(s.tool == StylusToolKind::Eraser)
        .with_barrel(s.barrel);
    if let Some(p) = s.pressure {
        metrics = metrics.with_pressure(p);
    }
    if let Some(tp) = s.tangential_pressure {
        metrics = metrics.with_tangential_pressure(tp);
    }
    crate::el::PointerTelemetry::pen(s.pointer_id, Some(metrics)).sanitized()
}

/// Returns the converted [`crate::el::PointerTelemetry`] scoped to the Wayland `WindowEvent`
/// currently being dispatched on this thread, or `None` for ordinary mouse/touch events.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[inline]
#[doc(hidden)] pub fn current_stylus_telemetry() -> Option<crate::el::PointerTelemetry> {
    winit::platform::stylus::current_stylus_telemetry().map(stylus_to_pointer_telemetry)
}

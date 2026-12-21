//! Pure-Rust Wayland `xdg_toplevel` configure state, size-constraint normalization,
//! `xdg_surface` geometry guards, occlusion transitions, opaque-region cutouts, pointer-warp
//! bounds checks, and active-touch interactive serial tracking.

use rune_alloc::bitflags;

use crate::dpi::{LogicalPosition, LogicalSize};
use crate::window::{WaylandTiledEdges, WaylandWmCapabilities, WaylandWmState};

/// Negotiated `xdg-decoration` mode.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum XdgDecorationMode {
    #[default]
    Client,
    Server,
}

bitflags! {
    /// `xdg_toplevel::State` bitmask accumulated during an `xdg_toplevel.configure` event.
    #[derive(Default, Clone, Copy, PartialEq, Eq, Hash)]
    pub(crate) struct XdgWindowStates: u16 {
        const MAXIMIZED = 1 << 0;
        const FULLSCREEN = 1 << 1;
        const RESIZING = 1 << 2;
        const ACTIVATED = 1 << 3;
        const TILED_LEFT = 1 << 4;
        const TILED_RIGHT = 1 << 5;
        const TILED_TOP = 1 << 6;
        const TILED_BOTTOM = 1 << 7;
        const SUSPENDED = 1 << 8;
    }
}

crate::impl_flags_debug!(XdgWindowStates);

impl XdgWindowStates {
    pub(crate) const fn is_tiled(self) -> bool {
        self.intersects(
            Self::TILED_LEFT
                .union(Self::TILED_RIGHT)
                .union(Self::TILED_TOP)
                .union(Self::TILED_BOTTOM),
        )
    }

    /// Returns whether `maximized` or `fullscreen` is active.
    #[inline]
    pub(crate) fn is_maximized_or_fullscreen(self) -> bool {
        self.intersects(Self::MAXIMIZED.union(Self::FULLSCREEN))
    }

    /// Returns whether the compositor owns the window geometry or its upper bound (`maximized`,
    /// `fullscreen`, `tiled`, or `resizing`), so omitted axes on a size-less configure preserve
    /// the confirmed extent instead of re-applying client `min`/`max` or `suggested_bounds`.
    #[inline]
    pub(crate) fn preserves_omitted_size(self) -> bool {
        self.is_maximized_or_fullscreen() || self.is_tiled() || self.contains(Self::RESIZING)
    }

    pub(crate) const fn tiled_edges(self) -> WaylandTiledEdges {
        WaylandTiledEdges {
            top: self.contains(Self::TILED_TOP),
            right: self.contains(Self::TILED_RIGHT),
            bottom: self.contains(Self::TILED_BOTTOM),
            left: self.contains(Self::TILED_LEFT),
        }
    }

    /// Parses the raw little-endian `u32` array from `xdg_toplevel::Event::Configure::states`.
    pub(crate) fn from_xdg_bytes(bytes: &[u8]) -> Self {
        let mut out = Self::empty();
        for chunk in bytes.chunks_exact(4) {
            let val = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            match val {
                1 => out.insert(Self::MAXIMIZED),
                2 => out.insert(Self::FULLSCREEN),
                3 => out.insert(Self::RESIZING),
                4 => out.insert(Self::ACTIVATED),
                5 => out.insert(Self::TILED_LEFT),
                6 => out.insert(Self::TILED_RIGHT),
                7 => out.insert(Self::TILED_TOP),
                8 => out.insert(Self::TILED_BOTTOM),
                9 => out.insert(Self::SUSPENDED),
                _ => {}
            }
        }
        out
    }
}

/// Parses the raw little-endian `u32` array from `xdg_toplevel::Event::WmCapabilities`.
pub(crate) fn parse_wm_capabilities(bytes: &[u8]) -> WaylandWmCapabilities {
    let mut caps = WaylandWmCapabilities::empty();
    for chunk in bytes.chunks_exact(4) {
        let val = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        match val {
            1 => caps.insert(WaylandWmCapabilities::WINDOW_MENU),
            2 => caps.insert(WaylandWmCapabilities::MAXIMIZE),
            3 => caps.insert(WaylandWmCapabilities::FULLSCREEN),
            4 => caps.insert(WaylandWmCapabilities::MINIMIZE),
            _ => {}
        }
    }
    caps
}

/// Clamps a logical `u32` bound into Wayland's non-negative `0..=i32::MAX` wire range so casting
/// to `i32` can never wrap negative and trigger a fatal `invalid_size` disconnect.
#[inline]
pub(crate) fn clamp_u32_to_xdg_i32(value: u32) -> i32 {
    value.min(i32::MAX as u32) as i32
}

/// Clamps a logical surface extent into `1..=i32::MAX` for non-zero Wayland geometry and viewport
/// destinations.
#[inline]
pub(crate) fn clamp_xdg_extent(value: u32) -> u32 {
    value.clamp(1, i32::MAX as u32)
}

/// Clamps both axes of a logical window size into `1..=i32::MAX`.
#[inline]
pub(crate) fn clamp_xdg_size(size: LogicalSize<u32>) -> LogicalSize<u32> {
    LogicalSize::new(clamp_xdg_extent(size.width), clamp_xdg_extent(size.height))
}

/// Normalized `xdg_toplevel` `set_min_size` / `set_max_size` bounds in logical coordinates.
///
/// Every component lies in `0..=i32::MAX`, and on each axis either `max == 0` (unbounded) or
/// `min <= max`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct XdgSizeConstraints {
    pub(crate) min: (i32, i32),
    pub(crate) max: (i32, i32),
}

/// Ordered `xdg_toplevel` size-constraint request emitted by [`plan_xdg_size_constraint_ops`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum XdgSizeConstraintOp {
    Min(i32, i32),
    Max(i32, i32),
}

/// Normalizes signed `xdg_toplevel` min/max bounds per axis.
///
/// Negative components are clamped to `0` (unbounded), and whenever `max > 0 && min > max`, `min`
/// is clamped down to `max` so neither `set_min_size`/`set_max_size` nor the subsequent commit
/// raises `invalid_size` or `invalid_surface_state`.
#[inline]
pub(crate) fn normalize_xdg_min_max(min: (i32, i32), max: (i32, i32)) -> XdgSizeConstraints {
    let max_w = max.0.max(0);
    let max_h = max.1.max(0);
    let mut min_w = min.0.max(0);
    let mut min_h = min.1.max(0);
    if max_w > 0 && min_w > max_w {
        min_w = max_w;
    }
    if max_h > 0 && min_h > max_h {
        min_h = max_h;
    }
    XdgSizeConstraints { min: (min_w, min_h), max: (max_w, max_h) }
}

/// Resolves normalized `xdg_toplevel` min/max bounds from window state.
///
/// Fixed-size (`!resizable`) windows pin both min and max to `size` clamped to `1..=i32::MAX`.
/// Resizable windows default missing minimums to `(1, 1)` and missing maximums to `(0, 0)`
/// (unbounded per axis).
pub(crate) fn resolve_xdg_size_constraints(
    resizable: bool,
    size: LogicalSize<u32>,
    min_inner_size: Option<LogicalSize<u32>>,
    max_inner_size: Option<LogicalSize<u32>>,
) -> XdgSizeConstraints {
    if !resizable {
        let fixed = (clamp_xdg_extent(size.width) as i32, clamp_xdg_extent(size.height) as i32);
        return XdgSizeConstraints { min: fixed, max: fixed };
    }
    let min = min_inner_size
        .map_or((1, 1), |s| (clamp_xdg_extent(s.width) as i32, clamp_xdg_extent(s.height) as i32));
    let max = max_inner_size
        .map_or((0, 0), |s| (clamp_u32_to_xdg_i32(s.width), clamp_u32_to_xdg_i32(s.height)));
    normalize_xdg_min_max(min, max)
}

/// Plans the minimal sequence of `set_min_size` / `set_max_size` requests from `prev` to `next`
/// without creating a transient `min > max > 0` state on either axis between requests.
///
/// Pass `prev = None` on a freshly created `xdg_toplevel` (compositor defaults are `(0, 0)`).
pub(crate) fn plan_xdg_size_constraint_ops(
    prev: Option<XdgSizeConstraints>,
    next: XdgSizeConstraints,
) -> ([XdgSizeConstraintOp; 3], usize) {
    let next = normalize_xdg_min_max(next.min, next.max);
    let pad = XdgSizeConstraintOp::Max(0, 0);
    let Some(prev) = prev else {
        return (
            [
                XdgSizeConstraintOp::Min(next.min.0, next.min.1),
                XdgSizeConstraintOp::Max(next.max.0, next.max.1),
                pad,
            ],
            2,
        );
    };
    let prev = normalize_xdg_min_max(prev.min, prev.max);
    if prev == next {
        return ([pad; 3], 0);
    }
    if prev.max == next.max {
        return ([XdgSizeConstraintOp::Min(next.min.0, next.min.1), pad, pad], 1);
    }
    if prev.min == next.min {
        return ([XdgSizeConstraintOp::Max(next.max.0, next.max.1), pad, pad], 1);
    }
    let min_exceeds_prev_max = (prev.max.0 > 0 && next.min.0 > prev.max.0)
        || (prev.max.1 > 0 && next.min.1 > prev.max.1);
    let max_below_prev_min = (next.max.0 > 0 && next.max.0 < prev.min.0)
        || (next.max.1 > 0 && next.max.1 < prev.min.1);
    if min_exceeds_prev_max && max_below_prev_min {
        (
            [
                XdgSizeConstraintOp::Max(0, 0),
                XdgSizeConstraintOp::Min(next.min.0, next.min.1),
                XdgSizeConstraintOp::Max(next.max.0, next.max.1),
            ],
            3,
        )
    } else if min_exceeds_prev_max {
        (
            [
                XdgSizeConstraintOp::Max(next.max.0, next.max.1),
                XdgSizeConstraintOp::Min(next.min.0, next.min.1),
                pad,
            ],
            2,
        )
    } else {
        (
            [
                XdgSizeConstraintOp::Min(next.min.0, next.min.1),
                XdgSizeConstraintOp::Max(next.max.0, next.max.1),
                pad,
            ],
            2,
        )
    }
}

/// Validates an `xdg_surface.set_window_geometry` rectangle before marshalling.
///
/// Returns `None` before the initial `xdg_surface.configure` or whenever `width <= 0 || height <= 0`
/// so the client never triggers `invalid_size` or `invalid_surface_state`.
#[inline]
pub(crate) fn xdg_window_geometry(
    initial_configure_done: bool,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
) -> Option<(i32, i32, i32, i32)> {
    if !initial_configure_done || width <= 0 || height <= 0 {
        return None;
    }
    Some((x, y, width, height))
}

/// Uncommitted configure fields accumulated before `xdg_surface.configure`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PendingConfigure {
    pub(crate) new_size: (Option<u32>, Option<u32>),
    pub(crate) suggested_bounds: Option<(u32, u32)>,
    pub(crate) states: XdgWindowStates,
    pub(crate) decoration_mode: XdgDecorationMode,
    pub(crate) capabilities: WaylandWmCapabilities,
    pub(crate) has_capabilities: bool,
}

impl PendingConfigure {
    /// Captures the pending configure for `xdg_surface.configure` and clears the transient
    /// `new_size` so a later configure cycle that omits `xdg_toplevel.configure` (for example a
    /// decoration-mode or WM-capability update) cannot replay a stale size.
    ///
    /// Latched protocol fields (`suggested_bounds`, `states`, `decoration_mode`, `capabilities`)
    /// remain intact until overwritten by a subsequent event.
    #[inline]
    pub(crate) fn take_for_commit(&mut self) -> Self {
        let snapshot = *self;
        self.new_size = (None, None);
        snapshot
    }
}

/// Confirmed configure snapshot captured on `xdg_surface.configure`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ConfirmedConfigure {
    pub(crate) states: XdgWindowStates,
    pub(crate) decoration_mode: XdgDecorationMode,
    pub(crate) capabilities: WaylandWmCapabilities,
    pub(crate) has_capabilities: bool,
}

impl ConfirmedConfigure {
    pub(crate) fn is_floating(self) -> bool {
        !self.states.contains(XdgWindowStates::MAXIMIZED)
            && !self.states.contains(XdgWindowStates::FULLSCREEN)
            && !self.states.is_tiled()
    }

    /// Returns whether `maximized` or `fullscreen` is active on this confirmed configure.
    #[cfg(test)]
    #[inline]
    pub(crate) fn is_maximized_or_fullscreen(self) -> bool {
        self.states.is_maximized_or_fullscreen()
    }

    pub(crate) fn wm_state(self, xdg_toplevel_version: u32) -> WaylandWmState {
        let server_decorations = self.decoration_mode == XdgDecorationMode::Server;
        let tiled_edges = (xdg_toplevel_version >= 2).then(|| self.states.tiled_edges());
        let capabilities = crate::platform::wayland::gate_wayland_wm_capabilities(
            xdg_toplevel_version,
            self.has_capabilities,
            self.capabilities,
        );
        WaylandWmState { server_decorations, tiled_edges, capabilities }
    }
}

/// Resolves whether a Wayland window currently uses server-side decorations from its latest
/// confirmed configure, falling back to `has_decoration && decorate` only before the initial
/// `xdg_surface.configure` arrives.
#[inline]
pub(crate) const fn resolve_has_server_decorations(
    has_decoration: bool,
    decorate: bool,
    last_configure: Option<ConfirmedConfigure>,
) -> bool {
    match last_configure {
        Some(configure) => matches!(configure.decoration_mode, XdgDecorationMode::Server),
        None => has_decoration && decorate,
    }
}

/// Resolves the effective corner radius in logical points: `0.0` when maximized, fullscreen, or
/// tiled; the host's explicit override when `Some(r)` (preserving `Some(0.0)` as square); or
/// `10.0` when unset (`None`) on a decorated floating window confirmed as
/// [`XdgDecorationMode::Client`].
#[inline]
pub(crate) fn resolve_effective_corner_radius(
    content_corner_radius: Option<f32>,
    decorate: bool,
    last_configure: Option<ConfirmedConfigure>,
) -> f32 {
    if !last_configure.is_none_or(ConfirmedConfigure::is_floating) {
        return 0.0;
    }
    if let Some(radius) = content_corner_radius {
        return radius;
    }
    if decorate && last_configure.is_some_and(|c| c.decoration_mode == XdgDecorationMode::Client) {
        return 10.0;
    }
    0.0
}

/// Outcome of applying a committed `xdg_surface.configure`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ConfigureOutcome {
    pub(crate) resized: bool,
    pub(crate) occluded: Option<bool>,
    /// Whether `xdg_toplevel` size constraints must be resynchronized (for example when a
    /// fixed-size `!resizable` window restores a latched floating target after unmaximizing or
    /// untiling, or changes size while floating).
    pub(crate) resync_size_constraints: bool,
}

/// Computes any `WindowEvent::Occluded` transition implied by `xdg_toplevel` v6+ `SUSPENDED`.
///
/// Compositors below v6 cannot advertise `SUSPENDED`, so this returns `None`. On v6+, an initial
/// configure (`old_state == None`) assumes a newly created window starts visible and emits
/// `Some(true)` only when it starts suspended.
#[inline]
pub(crate) fn suspended_occlusion_transition(
    xdg_toplevel_version: u32,
    old_state: Option<XdgWindowStates>,
    new_state: XdgWindowStates,
) -> Option<bool> {
    if xdg_toplevel_version < 6 {
        return None;
    }
    let was_suspended = old_state.is_some_and(|s| s.contains(XdgWindowStates::SUSPENDED));
    let is_suspended = new_state.contains(XdgWindowStates::SUSPENDED);
    (is_suspended != was_suspended).then_some(is_suspended)
}

/// Evaluates whether a configure transition requires a resize event, occlusion event, and/or
/// fixed-size constraint resynchronization.
pub(crate) fn evaluate_configure(
    xdg_toplevel_version: u32,
    previous: Option<ConfirmedConfigure>,
    next: ConfirmedConfigure,
    resizable: bool,
    current_size: LogicalSize<u32>,
    target_size: LogicalSize<u32>,
) -> ConfigureOutcome {
    let old_states = previous.map(|c| c.states);
    let state_change_requires_resize = previous
        .map(|prev| {
            !prev
                .states
                .symmetric_difference(next.states)
                .difference(XdgWindowStates::ACTIVATED | XdgWindowStates::SUSPENDED)
                .is_empty()
                || prev.decoration_mode != next.decoration_mode
                || prev.has_capabilities != next.has_capabilities
                || prev.capabilities != next.capabilities
        })
        .unwrap_or(true);
    let occluded = suspended_occlusion_transition(xdg_toplevel_version, old_states, next.states);
    let resized = state_change_requires_resize || target_size != current_size;
    let resync_size_constraints = !resizable
        && next.is_floating()
        && (target_size != current_size || previous.is_some_and(|p| !p.is_floating()));
    ConfigureOutcome { resized, occluded, resync_size_constraints }
}

/// Tracks the compositor-configured `RESIZING` upper bounds `(max_width, max_height)`.
///
/// Per `xdg-shell`, while `RESIZING` is set, positive configured dimensions act as maximums the
/// client must not exceed. Omitted (`None` or `0`) axes keep the active `RESIZING` ceiling so a
/// decoration-only or capability-only configure does not drop it; clearing `RESIZING` clears both.
#[inline]
pub(crate) fn resolve_resize_bounds(
    states: XdgWindowStates,
    new_size: (Option<u32>, Option<u32>),
    previous_bounds: (Option<u32>, Option<u32>),
) -> (Option<u32>, Option<u32>) {
    if !states.contains(XdgWindowStates::RESIZING) {
        return (None, None);
    }
    (
        new_size.0.filter(|&v| v > 0).map(clamp_xdg_extent).or(previous_bounds.0),
        new_size.1.filter(|&v| v > 0).map(clamp_xdg_extent).or(previous_bounds.1),
    )
}

/// Resolves a client-requested logical window size against `xdg-shell` state and size constraints.
///
/// Clamps `requested` into `1..=i32::MAX` and, when `resizable` is `true`, against the normalized
/// `(min_inner_size, max_inner_size)` bounds to produce `floating_target`. Fixed-size
/// (`!resizable`) windows may still resize themselves programmatically without clamping to
/// `min_inner_size` / `max_inner_size`.
///
/// Once `initial_configure_done` is `true`, returns `(floating_target, None)` whenever the window
/// is not floating (`maximized`, `fullscreen`, or tiled), because the compositor owns that
/// geometry and a conflicting client resize risks `xdg_wm_base.invalid_surface_state`. Callers may
/// latch `floating_target` so returning to floating with a `(0, 0)` configure restores it.
/// Otherwise returns `(floating_target, Some(accepted))`, additionally clamping `accepted` to any
/// non-zero compositor-configured `RESIZING` ceiling once configured. Before the initial
/// configure, returns `(floating_target, Some(floating_target))`.
#[inline]
pub(crate) fn accept_requested_inner_size(
    requested: LogicalSize<u32>,
    initial_configure_done: bool,
    last_configure: Option<ConfirmedConfigure>,
    configured_resize_size: (Option<u32>, Option<u32>),
    resizable: bool,
    min_inner_size: Option<LogicalSize<u32>>,
    max_inner_size: Option<LogicalSize<u32>>,
) -> (LogicalSize<u32>, Option<LogicalSize<u32>>) {
    let mut floating_target = clamp_xdg_size(requested);
    if resizable {
        let constraints =
            resolve_xdg_size_constraints(true, floating_target, min_inner_size, max_inner_size);
        floating_target.width = floating_target.width.max(constraints.min.0 as u32);
        floating_target.height = floating_target.height.max(constraints.min.1 as u32);
        if constraints.max.0 > 0 {
            floating_target.width = floating_target.width.min(constraints.max.0 as u32);
        }
        if constraints.max.1 > 0 {
            floating_target.height = floating_target.height.min(constraints.max.1 as u32);
        }
    }
    if !initial_configure_done {
        return (floating_target, Some(floating_target));
    }
    if last_configure.is_some_and(|c| !c.is_floating()) {
        return (floating_target, None);
    }
    (
        floating_target,
        Some(clamp_requested_inner_size(floating_target, last_configure, configured_resize_size)),
    )
}

/// Clamps a client-requested logical window size into `1..=i32::MAX` and, while `RESIZING` is
/// active, to any non-zero compositor-configured maximum axis per `xdg-shell`.
#[inline]
pub(crate) fn clamp_requested_inner_size(
    requested: LogicalSize<u32>,
    last_configure: Option<ConfirmedConfigure>,
    configured_resize_size: (Option<u32>, Option<u32>),
) -> LogicalSize<u32> {
    let mut size = clamp_xdg_size(requested);
    if last_configure.is_some_and(|c| c.states.contains(XdgWindowStates::RESIZING)) {
        if let Some(max_w) = configured_resize_size.0.filter(|&v| v > 0) {
            size.width = size.width.min(clamp_xdg_extent(max_w));
        }
        if let Some(max_h) = configured_resize_size.1.filter(|&v| v > 0) {
            size.height = size.height.min(clamp_xdg_extent(max_h));
        }
    }
    size
}

/// Resolves the target logical size for an `xdg_surface.configure` cycle.
///
/// Positive compositor-supplied axes are obeyed directly (clamped only to `1..=i32::MAX`) so
/// client `min`/`max` bounds never override or exceed `maximized`, `fullscreen`, `tiled`, or
/// `resizing` configures and trigger `invalid_surface_state`. While the toplevel stays in one of
/// those compositor-sized states, omitted (`None` or `0`) axes (for example on a decoration-only
/// or capability-only configure) preserve `current_size` without re-applying `suggested_bounds` or
/// client `min`/`max`. Otherwise, omitted axes are client-chosen: they start from `floating_size`
/// (so unmaximizing, exiting fullscreen, or untiling with `(0, 0)` restores the last or latched
/// floating size instead of the compositor-mandated `current_size`) and clamp to
/// `suggested_bounds` and the normalized size constraints.
pub(crate) fn resolve_configure_size(
    pending: PendingConfigure,
    resizable: bool,
    current_size: LogicalSize<u32>,
    floating_size: LogicalSize<u32>,
    min_inner_size: Option<LogicalSize<u32>>,
    max_inner_size: Option<LogicalSize<u32>>,
) -> LogicalSize<u32> {
    if pending.states.preserves_omitted_size() {
        return LogicalSize::new(
            clamp_xdg_extent(pending.new_size.0.filter(|&v| v > 0).unwrap_or(current_size.width)),
            clamp_xdg_extent(pending.new_size.1.filter(|&v| v > 0).unwrap_or(current_size.height)),
        );
    }
    let constraints =
        resolve_xdg_size_constraints(resizable, floating_size, min_inner_size, max_inner_size);
    let (bounds_w, bounds_h) = pending.suggested_bounds.unwrap_or((0, 0));
    LogicalSize::new(
        resolve_configure_axis(
            pending.new_size.0,
            floating_size.width,
            bounds_w,
            constraints.min.0 as u32,
            constraints.max.0 as u32,
        ),
        resolve_configure_axis(
            pending.new_size.1,
            floating_size.height,
            bounds_h,
            constraints.min.1 as u32,
            constraints.max.1 as u32,
        ),
    )
}

#[inline]
fn resolve_configure_axis(
    configured: Option<u32>,
    current: u32,
    suggested_bound: u32,
    min: u32,
    max: u32,
) -> u32 {
    if let Some(axis) = configured.filter(|&v| v > 0) {
        return clamp_xdg_extent(axis);
    }
    let mut axis = clamp_xdg_extent(current);
    if suggested_bound > 0 {
        axis = axis.min(suggested_bound);
    }
    if min > 0 {
        axis = axis.max(min);
    }
    if max > 0 {
        axis = axis.min(max);
    }
    clamp_xdg_extent(axis)
}

/// Consumes `pending`'s transient `new_size`, resolves the confirmed snapshot and target size,
/// and evaluates whether resize or occlusion events are due.
pub(crate) fn commit_pending_configure(
    xdg_toplevel_version: u32,
    pending: &mut PendingConfigure,
    previous: Option<ConfirmedConfigure>,
    resizable: bool,
    current_size: LogicalSize<u32>,
    floating_size: LogicalSize<u32>,
    min_inner_size: Option<LogicalSize<u32>>,
    max_inner_size: Option<LogicalSize<u32>>,
) -> (ConfirmedConfigure, LogicalSize<u32>, ConfigureOutcome) {
    let snapshot = pending.take_for_commit();
    let next = ConfirmedConfigure {
        states: snapshot.states,
        decoration_mode: snapshot.decoration_mode,
        capabilities: snapshot.capabilities,
        has_capabilities: snapshot.has_capabilities,
    };
    let target_size = resolve_configure_size(
        snapshot,
        resizable,
        current_size,
        floating_size,
        min_inner_size,
        max_inner_size,
    );
    let outcome = evaluate_configure(
        xdg_toplevel_version,
        previous,
        next,
        resizable,
        current_size,
        target_size,
    );
    (next, target_size, outcome)
}

/// Active touches on a window `(id, seat, down_serial)` in arrival order.
#[derive(Debug)]
pub(crate) struct ActiveTouches<S> {
    points: Vec<(i32, S, u32)>,
}

impl<S> Default for ActiveTouches<S> {
    fn default() -> Self {
        Self { points: Vec::new() }
    }
}

impl<S: PartialEq> ActiveTouches<S> {
    pub(crate) fn down(&mut self, id: i32, seat: S, serial: u32) {
        self.points.retain(|(i, s, _)| !(*i == id && *s == seat));
        self.points.push((id, seat, serial));
    }

    pub(crate) fn up(&mut self, id: i32, seat: &S) {
        self.points.retain(|(i, s, _)| !(*i == id && s == seat));
    }

    pub(crate) fn clear_seat(&mut self, seat: &S) {
        self.points.retain(|(_, s, _)| s != seat);
    }

    pub(crate) fn latest(&self) -> Option<(&S, u32)> {
        self.points.last().map(|(_, seat, serial)| (seat, *serial))
    }
}

/// Returns whether a surface-local logical coordinate lies inside `[0, width) x [0, height)`.
#[cfg_attr(not(feature = "wayland-full"), allow(dead_code))]
#[inline]
pub(crate) fn position_within_surface(
    position: LogicalPosition<f64>,
    size: LogicalSize<u32>,
) -> bool {
    position.x >= 0.0
        && position.y >= 0.0
        && position.x < f64::from(size.width)
        && position.y < f64::from(size.height)
}

/// Computes `wl_region` rectangles for `wl_surface.set_opaque_region` given a floating 4-corner
/// radius (leaving all four `r x r` rounded corner squares translucent for compositor blend).
pub(crate) fn opaque_region_rects(
    width: i32,
    height: i32,
    corner_radius: f32,
) -> ([(i32, i32, i32, i32); 3], usize) {
    let raw = if corner_radius.is_finite() && corner_radius > 0.0 {
        corner_radius.ceil() as i32
    } else {
        0
    };
    if raw <= 0 || width <= 0 || height <= 0 {
        return ([(0, 0, i32::MAX, i32::MAX), (0, 0, 0, 0), (0, 0, 0, 0)], 1);
    }
    let r = raw.min(width / 2 + width % 2).min(height / 2 + height % 2);
    match (width - r > r, height - r > r) {
        (true, true) => (
            [
                (r, 0, width - 2 * r, r),
                (0, r, width, height - 2 * r),
                (r, height - r, width - 2 * r, r),
            ],
            3,
        ),
        (true, false) => ([(r, 0, width - 2 * r, height), (0, 0, 0, 0), (0, 0, 0, 0)], 1),
        (false, true) => ([(0, r, width, height - 2 * r), (0, 0, 0, 0), (0, 0, 0, 0)], 1),
        (false, false) => ([(0, 0, 0, 0); 3], 0),
    }
}
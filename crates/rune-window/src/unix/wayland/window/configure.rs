//! Pure-Rust Wayland `xdg_toplevel` configure state, occlusion transitions, opaque-region cutouts,
//! pointer-warp bounds checks, and active-touch interactive serial tracking.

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

/// Outcome of applying a committed `xdg_surface.configure`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ConfigureOutcome {
    pub(crate) resized: bool,
    pub(crate) occluded: Option<bool>,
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

/// Evaluates whether a configure transition requires a resize event and/or occlusion event.
pub(crate) fn evaluate_configure(
    xdg_toplevel_version: u32,
    previous: Option<ConfirmedConfigure>,
    next: ConfirmedConfigure,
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
    ConfigureOutcome { resized, occluded }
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
    match (width > 2 * r, height > 2 * r) {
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
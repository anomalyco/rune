//! X11 window-manager state queries (`_NET_FRAME_EXTENTS`, `_GTK_EDGE_CONSTRAINTS`,
//! `_NET_WM_STATE`, `_NET_WM_ALLOWED_ACTIONS`, `_NET_WORKAREA`, and root `_NET_SUPPORTED`).
//!
//! Property decoding lives in pure cross-platform functions tested on every host; only the
//! pipelined `x11rb` round trip runs on Unix X11 targets. Follows Mutter's `src/x11/window-x11.c`
//! and `src/core/window.c`, GTK4's `gdk/x11/gdkdisplay-x11.c`, Chromium's
//! `ui/ozone/platform/x11/x11_window.cc`, and freedesktop EWMH.

use crate::window::wm_state::{DecorationMode, TiledEdges, WindowActions, WindowManagerState};

mod decode;
#[doc(hidden)] pub use decode::*;

/// Axis-aligned rectangle in root X11 pixels (`x`, `y`, `width`, `height`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct PixelRect {
    #[doc(hidden)] pub x: i32,
    #[doc(hidden)] pub y: i32,
    #[doc(hidden)] pub width: u32,
    #[doc(hidden)] pub height: u32,
}

impl PixelRect {
    #[doc(hidden)] pub const fn new(x: i32, y: i32, width: u32, height: u32) -> Self {
        Self { x, y, width, height }
    }

    #[doc(hidden)] pub fn right(self) -> i32 {
        self.x.saturating_add(i32::try_from(self.width).unwrap_or(i32::MAX))
    }

    #[doc(hidden)] pub fn bottom(self) -> i32 {
        self.y.saturating_add(i32::try_from(self.height).unwrap_or(i32::MAX))
    }

    /// Returns the non-empty intersection of two rectangles, or `None` if disjoint.
    #[doc(hidden)] pub fn intersect(self, other: Self) -> Option<Self> {
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = self.right().min(other.right());
        let y1 = self.bottom().min(other.bottom());
        if x1 <= x0 || y1 <= y0 {
            return None;
        }
        Some(Self {
            x: x0,
            y: y0,
            width: u32::try_from(x1 - x0).ok()?,
            height: u32::try_from(y1 - y0).ok()?,
        })
    }
}

/// Interned EWMH/GTK atoms used when decoding `_NET_WM_ALLOWED_ACTIONS`, `_NET_WM_STATE`, and
/// `_NET_SUPPORTED`. `0` represents an atom the X server has not interned.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct ActionAtoms {
    #[doc(hidden)] pub gtk_show_window_menu: u32,
    #[doc(hidden)] pub minimize: u32,
    #[doc(hidden)] pub maximize_horz: u32,
    #[doc(hidden)] pub maximize_vert: u32,
    #[doc(hidden)] pub fullscreen: u32,
    #[doc(hidden)] pub close: u32,
    #[doc(hidden)] pub state_maximized_horz: u32,
    #[doc(hidden)] pub state_maximized_vert: u32,
    #[doc(hidden)] pub state_fullscreen: u32,
}

/// Complete set of EWMH/GTK atoms queried by X11 `wm_state` lookups, cached per X11 connection
/// so interactive resize and move events avoid repeating 16 `InternAtom` round trips.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub struct WmStateAtoms {
    #[doc(hidden)] pub supported: u32,
    #[doc(hidden)] pub frame_extents: u32,
    #[doc(hidden)] pub gtk_edge_constraints: u32,
    #[doc(hidden)] pub allowed_actions: u32,
    #[doc(hidden)] pub wm_state: u32,
    #[doc(hidden)] pub workarea: u32,
    #[doc(hidden)] pub current_desktop: u32,
    #[doc(hidden)] pub action_atoms: ActionAtoms,
}

#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
impl WmStateAtoms {
    /// Whether this atom snapshot may be cached for the lifetime of the X11 connection.
    ///
    /// X11 atom IDs are immutable once interned, while optional GTK atoms may remain `0` on
    /// non-GTK window managers. Requiring `_NET_SUPPORTED != 0` skips caching only if a query ran
    /// before any EWMH window manager interned its core atoms.
    #[inline]
    #[doc(hidden)] pub const fn should_cache(self) -> bool {
        self.supported != 0
    }
}

/// Raw snapshot of X11 window properties and geometry passed into [`decode_wm_state`].
#[derive(Clone, Copy, Debug, Default)]
#[doc(hidden)] pub struct RawX11WmState<'a> {
    #[doc(hidden)] pub frame_extents: Option<&'a [u32]>,
    #[doc(hidden)] pub client_edge_constraints: Option<&'a [u32]>,
    #[doc(hidden)] pub frame_edge_constraints: Option<&'a [u32]>,
    #[doc(hidden)] pub wm_state: Option<&'a [u32]>,
    #[doc(hidden)] pub allowed_actions: Option<&'a [u32]>,
    #[doc(hidden)] pub net_supported: Option<&'a [u32]>,
    #[doc(hidden)] pub gtk_edge_constraints_atom: u32,
    #[doc(hidden)] pub action_atoms: ActionAtoms,
    #[doc(hidden)] pub requested_decorations: bool,
    #[doc(hidden)] pub has_wm_frame: bool,
    #[doc(hidden)] pub is_fullscreen: bool,
    #[doc(hidden)] pub previous_decoration_mode: DecorationMode,
    #[doc(hidden)] pub outer_rect: Option<PixelRect>,
    #[doc(hidden)] pub work_area: Option<PixelRect>,
}

/// Decodes a complete [`WindowManagerState`] from raw X11 property slices and geometry.
#[doc(hidden)] pub fn decode_wm_state(raw: RawX11WmState<'_>) -> WindowManagerState {
    let edges_advertised = raw
        .net_supported
        .is_some_and(|list| super::window_menu::advertised(list, raw.gtk_edge_constraints_atom));
    let wm_managed = raw.wm_state.is_some() || raw.allowed_actions.is_some();
    let is_fullscreen = raw.is_fullscreen
        || raw.wm_state.is_some_and(|list| {
            super::window_menu::advertised(list, raw.action_atoms.state_fullscreen)
        });
    WindowManagerState::from_parts(
        decode_frame_extents(
            raw.frame_extents,
            raw.requested_decorations,
            wm_managed,
            raw.has_wm_frame,
            is_fullscreen,
            raw.previous_decoration_mode,
        ),
        decode_tiled_edges(raw, edges_advertised),
        decode_allowed_actions(raw.allowed_actions, raw.net_supported, raw.action_atoms),
    )
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
mod native {
    use winit::platform::x11::{WindowExtX11, x11_work_area_raw};

    use super::{
        ActionAtoms, DecorationMode, PixelRect, RawX11WmState, WindowManagerState, decode_wm_state,
        resolve_work_area,
    };

    /// Reads X11 window-manager state for `window` directly on `rune-window`'s primary X11
    /// connection. Returns `WindowManagerState::default()` off X11 or if unavailable.
    #[doc(hidden)] pub fn read(
        window: &winit::window::Window,
        previous_decoration_mode: DecorationMode,
    ) -> WindowManagerState {
        let Some(props) = window.read_x11_wm_properties() else {
            return WindowManagerState::default();
        };
        let requested_decorations = window.is_decorated();
        let is_fullscreen = window.fullscreen().is_some();
        let monitor = window.current_monitor().map(|m| {
            let p = m.position();
            let s = m.size();
            PixelRect::new(p.x, p.y, s.width, s.height)
        });
        let work_area =
            resolve_work_area(props.net_workarea.as_deref(), props.current_desktop, monitor);
        let (el, er, et, eb) = match props.frame_extents.as_deref() {
            Some([l, r, t, b]) => (*l, *r, *t, *b),
            _ => (0, 0, 0, 0),
        };
        let outer_rect = Some(PixelRect::new(
            props.root_x.saturating_sub(i32::try_from(el).unwrap_or(0)),
            props.root_y.saturating_sub(i32::try_from(et).unwrap_or(0)),
            props.width.saturating_add(el).saturating_add(er),
            props.height.saturating_add(et).saturating_add(eb),
        ));
        decode_wm_state(RawX11WmState {
            frame_extents: props.frame_extents.as_deref(),
            client_edge_constraints: props.client_edge_constraints.as_deref(),
            frame_edge_constraints: props.frame_edge_constraints.as_deref(),
            wm_state: props.wm_state.as_deref(),
            allowed_actions: props.allowed_actions.as_deref(),
            net_supported: props.net_supported.as_deref(),
            gtk_edge_constraints_atom: props.atom_gtk_edge_constraints,
            action_atoms: ActionAtoms {
                gtk_show_window_menu: props.atom_gtk_show_window_menu,
                minimize: props.atom_action_minimize,
                maximize_horz: props.atom_action_maximize_horz,
                maximize_vert: props.atom_action_maximize_vert,
                fullscreen: props.atom_action_fullscreen,
                close: props.atom_action_close,
                state_maximized_horz: props.atom_state_maximized_horz,
                state_maximized_vert: props.atom_state_maximized_vert,
                state_fullscreen: props.atom_state_fullscreen,
            },
            requested_decorations,
            has_wm_frame: props.has_wm_frame,
            is_fullscreen,
            previous_decoration_mode,
            outer_rect,
            work_area,
        })
    }

    /// Queries root `_NET_WORKAREA` and `_NET_CURRENT_DESKTOP` on `rune-window`'s primary X11
    /// connection and intersects with `(position, size)`.
    #[doc(hidden)] pub fn work_area(
        position: (i32, i32),
        size: (u32, u32),
    ) -> Option<((i32, i32), (u32, u32))> {
        let monitor = PixelRect::new(position.0, position.1, size.0, size.1);
        let (net_workarea, current_desktop) = x11_work_area_raw()?;
        resolve_work_area(Some(&net_workarea), current_desktop, Some(monitor))
            .map(|r| ((r.x, r.y), (r.width, r.height)))
    }
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
#[doc(hidden)] pub use native::{read, work_area};

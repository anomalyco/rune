use crate::platform::x11::window_menu::advertised;

use super::{ActionAtoms, DecorationMode, PixelRect, RawX11WmState, TiledEdges, WindowActions};

/// `_GTK_EDGE_CONSTRAINTS` bit for a tiled top edge (`META_GTK_EDGE_CONSTRAINT_TOP_TILED`, bit 0).
#[doc(hidden)] pub const GTK_EDGE_TOP_TILED: u32 = 1 << 0;
/// `_GTK_EDGE_CONSTRAINTS` bit for a tiled right edge (`META_GTK_EDGE_CONSTRAINT_RIGHT_TILED`, bit 2).
#[doc(hidden)] pub const GTK_EDGE_RIGHT_TILED: u32 = 1 << 2;
/// `_GTK_EDGE_CONSTRAINTS` bit for a tiled bottom edge (`META_GTK_EDGE_CONSTRAINT_BOTTOM_TILED`, bit 4).
#[doc(hidden)] pub const GTK_EDGE_BOTTOM_TILED: u32 = 1 << 4;
/// `_GTK_EDGE_CONSTRAINTS` bit for a tiled left edge (`META_GTK_EDGE_CONSTRAINT_LEFT_TILED`, bit 6).
#[doc(hidden)] pub const GTK_EDGE_LEFT_TILED: u32 = 1 << 6;

/// Pixel tolerance when matching a half-tiled window's outer rect against its monitor work area.
const WORK_AREA_EDGE_TOLERANCE: i32 = 4;

/// Decodes EWMH `_NET_FRAME_EXTENTS` (`CARDINAL[4]`: left, right, top, bottom) into
/// [`DecorationMode`].
///
/// - While full screen, preserves `previous_mode` if already known (Mutter's `mutter-x11-frames`
///   collapses server frame borders to `[0, 0, 0, 0]` in full screen, and Wayland's
///   `xdg-decoration` mode does not change in full screen). A framed titled window that launches
///   straight into full screen with no prior mode stays `Unknown`.
/// - Present with 4 cardinals and any `> 0` -> [`DecorationMode::Server`].
/// - Present with 4 zeroes `[0, 0, 0, 0]`:
///   - If `requested_decorations && has_wm_frame && previous_mode == Server`, preserves
///     [`DecorationMode::Server`] across the asynchronous 1-frame window after leaving full screen
///     while `mutter-x11-frames` restores non-zero `_NET_FRAME_EXTENTS`.
///   - Otherwise -> [`DecorationMode::Client`].
/// - Present with malformed length (`!= 4`) -> [`DecorationMode::Unknown`].
/// - Absent -> [`DecorationMode::Client`] only when the app explicitly asked for no native frame
///   (`!requested_decorations`, e.g. `WindowOptions { borderless: true, .. }`), the window manager
///   is managing the window (`wm_managed`), and the window was not reparented into a WM frame
///   (`!has_wm_frame`). Never infers `Server` from `requested_decorations` alone or from missing
///   actions.
#[doc(hidden)] pub fn decode_frame_extents(
    extents: Option<&[u32]>,
    requested_decorations: bool,
    wm_managed: bool,
    has_wm_frame: bool,
    is_fullscreen: bool,
    previous_mode: DecorationMode,
) -> DecorationMode {
    if is_fullscreen {
        if previous_mode != DecorationMode::Unknown {
            return previous_mode;
        }
        if requested_decorations && has_wm_frame {
            return DecorationMode::Unknown;
        }
    }
    match extents {
        Some([left, right, top, bottom]) => {
            if (*left | *right | *top | *bottom) != 0
                || (requested_decorations && has_wm_frame && previous_mode == DecorationMode::Server)
            {
                DecorationMode::Server
            } else {
                DecorationMode::Client
            }
        }
        Some(_) => DecorationMode::Unknown,
        None => {
            if !requested_decorations && wm_managed && !has_wm_frame {
                DecorationMode::Client
            } else {
                DecorationMode::Unknown
            }
        }
    }
}

/// Decodes `_GTK_EDGE_CONSTRAINTS` (`CARDINAL[1]` bitmask) into `Option<TiledEdges>`.
///
/// - Present with one cardinal: decodes tiled bits 0 (top), 2 (right), 4 (bottom), 6 (left);
///   resizable bits (1, 3, 5, 7) and higher bits are ignored.
/// - Present with a malformed length (0 or more than 1 cardinal): returns `None` (unknown).
/// - Absent on the window while `_GTK_EDGE_CONSTRAINTS` is advertised in root `_NET_SUPPORTED`:
///   returns `Some(TiledEdges::NONE)` (known untiled).
/// - Absent and not advertised: returns `None` (unknown).
#[doc(hidden)] pub fn decode_edge_constraints(values: Option<&[u32]>, advertised: bool) -> Option<TiledEdges> {
    match values {
        Some([mask]) => Some(TiledEdges::new(
            (mask & GTK_EDGE_TOP_TILED) != 0,
            (mask & GTK_EDGE_RIGHT_TILED) != 0,
            (mask & GTK_EDGE_BOTTOM_TILED) != 0,
            (mask & GTK_EDGE_LEFT_TILED) != 0,
        )),
        Some(_) => None,
        None => advertised.then_some(TiledEdges::NONE),
    }
}

/// Extracts the work area for `desktop` from root `_NET_WORKAREA` (`CARDINAL[4 * desktops]`),
/// intersecting with `monitor` when available so multi-monitor setups keep the active monitor's
/// work-area edges (matching GTK4's `gdk_x11_screen_get_work_area`).
#[doc(hidden)] pub fn resolve_work_area(
    net_workarea: Option<&[u32]>,
    current_desktop: Option<u32>,
    monitor: Option<PixelRect>,
) -> Option<PixelRect> {
    let from_prop = net_workarea.and_then(|vals| {
        if vals.len() < 4 || !vals.len().is_multiple_of(4) {
            return None;
        }
        let idx = usize::try_from(current_desktop.unwrap_or(0)).ok()?;
        let base = idx.checked_mul(4)?;
        let slice = vals.get(base..base + 4).or_else(|| vals.get(0..4))?;
        let x = i32::try_from(slice[0]).ok()?;
        let y = i32::try_from(slice[1]).ok()?;
        let w = slice[2];
        let h = slice[3];
        (w > 0 && h > 0).then_some(PixelRect::new(x, y, w, h))
    });
    match (monitor, from_prop) {
        (Some(m), Some(wa)) => m.intersect(wa).or(Some(m)),
        (Some(m), None) => Some(m),
        (None, Some(wa)) => Some(wa),
        (None, None) => None,
    }
}

/// Refines decoded `_GTK_EDGE_CONSTRAINTS` with `_NET_WM_STATE` maximization and work-area edge
/// contact.
///
/// - When Mutter reparents a server-decorated window into `priv->frame->xwindow`, Mutter writes
///   `_GTK_EDGE_CONSTRAINTS` exclusively on the frame window (`src/x11/window-x11.c`), so when
///   `has_wm_frame` is true the frame window's property takes precedence over any stale pre-frame
///   property left on the client window.
/// - When `_NET_WM_STATE` has both `MAXIMIZED_HORZ` and `MAXIMIZED_VERT`, reports
///   `Some(TiledEdges::ALL)`, matching GTK4, Mutter's `update_edge_constraints`, Chromium's
///   `X11Window::GetTiledState`, borderless X11, and Wayland.
/// - When `_NET_WM_STATE` has `MAXIMIZED_VERT` without `MAXIMIZED_HORZ` (and the horizontal
///   twin), checks flush contact against `work_area` so Ubuntu's `ubuntu-tiling-assistant`
///   half-tiles report the side edge without affecting floating vertically-maximized windows.
#[doc(hidden)] pub fn decode_tiled_edges(raw: RawX11WmState<'_>, edges_advertised: bool) -> Option<TiledEdges> {
    let raw_constraints = if raw.has_wm_frame {
        raw.frame_edge_constraints.or(raw.client_edge_constraints)
    } else {
        raw.client_edge_constraints.or(raw.frame_edge_constraints)
    };
    let mut edges = decode_edge_constraints(raw_constraints, edges_advertised);

    let has_vert = raw.wm_state.is_some_and(|list| {
        advertised(list, raw.action_atoms.state_maximized_vert)
    });
    let has_horz = raw.wm_state.is_some_and(|list| {
        advertised(list, raw.action_atoms.state_maximized_horz)
    });

    if has_vert && has_horz {
        return Some(TiledEdges::ALL);
    }

    if let (Some(outer), Some(wa)) = (raw.outer_rect, raw.work_area) {
        let tol = WORK_AREA_EDGE_TOLERANCE;
        let tol_u = u32::try_from(tol).unwrap_or(0);
        if has_vert && !has_horz && outer.width < wa.width.saturating_sub(tol_u) {
            let touches_left = (outer.x - wa.x).abs() <= tol;
            let touches_right = (outer.right() - wa.right()).abs() <= tol;
            if touches_left || touches_right {
                let mut e = edges.unwrap_or(TiledEdges::NONE);
                e.top = true;
                e.bottom = true;
                if touches_left {
                    e.left = true;
                }
                if touches_right {
                    e.right = true;
                }
                edges = Some(e);
            }
        } else if has_horz && !has_vert && outer.height < wa.height.saturating_sub(tol_u) {
            let touches_top = (outer.y - wa.y).abs() <= tol;
            let touches_bottom = (outer.bottom() - wa.bottom()).abs() <= tol;
            if touches_top || touches_bottom {
                let mut e = edges.unwrap_or(TiledEdges::NONE);
                e.left = true;
                e.right = true;
                if touches_top {
                    e.top = true;
                }
                if touches_bottom {
                    e.bottom = true;
                }
                edges = Some(e);
            }
        }
    }

    edges
}

/// Decodes per-window `_NET_WM_ALLOWED_ACTIONS` and root `_NET_SUPPORTED` into [`WindowActions`].
///
/// - `window_menu`: `Some(true/false)` when root `_NET_SUPPORTED` is present (testing
///   `_GTK_SHOW_WINDOW_MENU`), `None` when `_NET_SUPPORTED` is absent.
/// - `minimize`, `maximize` (requiring both `_NET_WM_ACTION_MAXIMIZE_HORZ` and
///   `_NET_WM_ACTION_MAXIMIZE_VERT`), `fullscreen`, and `close`: `Some(true/false)` when
///   per-window `_NET_WM_ALLOWED_ACTIONS` is present, `None` when absent.
#[doc(hidden)] pub fn decode_allowed_actions(
    allowed: Option<&[u32]>,
    supported: Option<&[u32]>,
    atoms: ActionAtoms,
) -> WindowActions {
    let has = |list: &[u32], atom: u32| advertised(list, atom);
    let window_menu = supported.map(|list| has(list, atoms.gtk_show_window_menu));
    let (maximize, minimize, fullscreen, close) = match allowed {
        Some(list) => (
            Some(has(list, atoms.maximize_horz) && has(list, atoms.maximize_vert)),
            Some(has(list, atoms.minimize)),
            Some(has(list, atoms.fullscreen)),
            Some(has(list, atoms.close)),
        ),
        None => (None, None, None, None),
    };
    WindowActions::from_parts(window_menu, maximize, minimize, fullscreen, close)
}

//! X11 `WM_NORMAL_HINTS` DPI math, Motif decoration hints, and EWMH property helpers.

use rune_x11::{
    XcbConn,
    properties::{AspectRatio, WmSizeHints, WmSizeHintsSpecification},
    xproto::{self, ConfigureWindowAux, PropMode},
};

use crate::dpi::{PhysicalPosition, PhysicalSize, Position, Size, validate_scale_factor};
use crate::icon::Icon;
use crate::monitor::MonitorHandle;
use crate::platform::x11::WindowType;
use crate::window::Fullscreen;

use super::atoms::Atoms;
use super::window::inner::clamp_hint_size;
use super::window::{Visibility, X11WindowState, clamp_x11_coord_i16, window_center_point};

#[inline]
fn clamp_logical_hint(value: f64, scale: f64) -> i32 {
    let scaled = value * scale;
    if scaled.is_nan() {
        0
    } else if !scaled.is_finite() {
        if scaled.is_sign_positive() { i32::MAX } else { 0 }
    } else {
        scaled.round().clamp(0.0, f64::from(i32::MAX)) as i32
    }
}

/// Converts a logical or physical [`Size`] into X11 `WM_NORMAL_HINTS` integer `(width, height)`.
#[inline]
pub(crate) fn cast_size_to_hint(size: Size, scale_factor: f64) -> (i32, i32) {
    match size {
        Size::Physical(s) => (
            i32::try_from(s.width).unwrap_or(i32::MAX),
            i32::try_from(s.height).unwrap_or(i32::MAX),
        ),
        Size::Logical(s) => {
            let scale = if validate_scale_factor(scale_factor) { scale_factor } else { 1.0 };
            (clamp_logical_hint(s.width, scale), clamp_logical_hint(s.height, scale))
        }
    }
}

/// Normal-hints constraint tuple computed using the **absolute** `new_scale_factor`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DpiNormalHints {
    pub(crate) max_size: Option<(i32, i32)>,
    pub(crate) min_size: Option<(i32, i32)>,
    pub(crate) size_increment: Option<(i32, i32)>,
    pub(crate) base_size: Option<(i32, i32)>,
}

/// Converts logical/physical size constraints to X11 `WM_NORMAL_HINTS` using the absolute
/// `new_scale_factor` (never the relative ratio `new / old`).
pub(crate) fn dpi_normal_hints(
    max_inner_size: Option<Size>,
    min_inner_size: Option<Size>,
    resize_increments: Option<Size>,
    base_size: Option<Size>,
    new_scale_factor: f64,
) -> DpiNormalHints {
    let adjust = |size: Size| cast_size_to_hint(size, new_scale_factor);
    DpiNormalHints {
        max_size: max_inner_size.map(adjust),
        min_size: min_inner_size.map(adjust),
        size_increment: resize_increments.map(adjust),
        base_size: base_size.map(adjust),
    }
}

/// Scales physical pixel window dimensions by the relative DPI ratio `new / old`, clamped to
/// X11's valid `1..=u16::MAX` drawable extent.
#[inline]
pub(crate) fn adjust_size_for_dpi(
    old_scale_factor: f64,
    new_scale_factor: f64,
    width: u32,
    height: u32,
) -> (u32, u32) {
    let max_dim = u32::from(u16::MAX);
    let fallback = (width.clamp(1, max_dim), height.clamp(1, max_dim));
    if !validate_scale_factor(old_scale_factor) || !validate_scale_factor(new_scale_factor) {
        return fallback;
    }
    let ratio = new_scale_factor / old_scale_factor;
    if !ratio.is_finite() || ratio <= 0.0 {
        return fallback;
    }
    let scale_dim = |dim: u32| -> u32 {
        let scaled = f64::from(dim) * ratio;
        if scaled.is_nan() {
            1
        } else if !scaled.is_finite() {
            if scaled.is_sign_positive() { max_dim } else { 1 }
        } else {
            scaled.round().clamp(1.0, f64::from(max_dim)) as u32
        }
    };
    (scale_dim(width), scale_dim(height))
}

/// Writes `_MOTIF_WM_HINTS` to enable or disable window-manager decorations.
pub(crate) fn set_motif_decorations(
    xcb: &XcbConn,
    atoms: &Atoms,
    xwindow: xproto::Window,
    decorations: bool,
) {
    // flags = MWM_HINTS_DECORATIONS (1 << 1), decorations = 1 or 0
    let hints: [u32; 5] = [2, 0, u32::from(decorations), 0, 0];
    if let Ok(c) = xcb.change_property32(
        PropMode::REPLACE,
        xwindow,
        atoms._MOTIF_WM_HINTS,
        atoms._MOTIF_WM_HINTS,
        &hints,
    ) {
        c.ignore_error();
    }
}

/// Maps [`WindowType`] to its EWMH `_NET_WM_WINDOW_TYPE_*` atom.
pub(crate) fn window_type_atom(atoms: &Atoms, ty: WindowType) -> xproto::Atom {
    match ty {
        WindowType::Desktop => atoms._NET_WM_WINDOW_TYPE_DESKTOP,
        WindowType::Dock => atoms._NET_WM_WINDOW_TYPE_DOCK,
        WindowType::Toolbar => atoms._NET_WM_WINDOW_TYPE_TOOLBAR,
        WindowType::Menu => atoms._NET_WM_WINDOW_TYPE_MENU,
        WindowType::Utility => atoms._NET_WM_WINDOW_TYPE_UTILITY,
        WindowType::Splash => atoms._NET_WM_WINDOW_TYPE_SPLASH,
        WindowType::Dialog => atoms._NET_WM_WINDOW_TYPE_DIALOG,
        WindowType::DropdownMenu => atoms._NET_WM_WINDOW_TYPE_DROPDOWN_MENU,
        WindowType::PopupMenu => atoms._NET_WM_WINDOW_TYPE_POPUP_MENU,
        WindowType::Tooltip => atoms._NET_WM_WINDOW_TYPE_TOOLTIP,
        WindowType::Notification => atoms._NET_WM_WINDOW_TYPE_NOTIFICATION,
        WindowType::Combo => atoms._NET_WM_WINDOW_TYPE_COMBO,
        WindowType::Dnd => atoms._NET_WM_WINDOW_TYPE_DND,
        WindowType::Normal => atoms._NET_WM_WINDOW_TYPE_NORMAL,
    }
}

/// Encodes an [`Icon`] into `_NET_WM_ICON` CARDINAL words (`[width, height, ARGB...]`).
pub(crate) fn pack_net_wm_icon(icon: &Icon) -> Vec<u32> {
    let w = icon.width();
    let h = icon.height();
    let rgba = icon.rgba();
    let mut words = Vec::with_capacity(2 + rgba.len() / 4);
    words.push(w);
    words.push(h);
    for px in rgba.chunks_exact(4) {
        let argb = (u32::from(px[3]) << 24)
            | (u32::from(px[0]) << 16)
            | (u32::from(px[1]) << 8)
            | u32::from(px[2]);
        words.push(argb);
    }
    words
}

/// Builds ICCCM `WM_NORMAL_HINTS` for `st`, emitting `USPosition` before the window is mapped when
/// an explicit position (or fullscreen target monitor) was requested so window managers place it on
/// that monitor before applying `_NET_WM_STATE_FULLSCREEN`.
pub(crate) fn build_normal_hints(st: &X11WindowState) -> WmSizeHints {
    let mut hints = WmSizeHints::new();
    let width = i32::try_from(st.inner_size.width).unwrap_or(i32::MAX);
    let height = i32::try_from(st.inner_size.height).unwrap_or(i32::MAX);
    if st.resizable {
        let computed = dpi_normal_hints(
            st.max_inner_size.map(clamp_hint_size),
            st.min_inner_size.map(clamp_hint_size),
            st.resize_increments.map(clamp_hint_size),
            st.base_size.map(clamp_hint_size),
            st.scale_factor,
        );
        hints.min_size = computed.min_size;
        hints.max_size = computed.max_size;
        hints.size_increment = computed.size_increment;
        hints.base_size = computed.base_size;
    } else {
        let sz = (width, height);
        hints.min_size = Some(sz);
        hints.max_size = Some(sz);
    }
    hints.aspect = st.aspect_ratio.map(|(numerator, denominator)| {
        let pair = AspectRatio { numerator, denominator };
        (pair, pair)
    });
    if st.visibility != Visibility::Yes
        && let Some((x, y)) = st.initial_position
    {
        hints.position = Some((WmSizeHintsSpecification::UserSpecified, x, y));
    }
    hints.size = Some((WmSizeHintsSpecification::ProgramSpecified, width, height));
    hints
}

fn fullscreen_target_monitor(fullscreen: Option<&Fullscreen>) -> Option<MonitorHandle> {
    match fullscreen {
        Some(Fullscreen::Borderless(Some(monitor))) => Some(monitor.clone()),
        Some(Fullscreen::Exclusive(mode)) => Some(mode.monitor()),
        _ => None,
    }
}

fn point_in_monitor(x: i32, y: i32, monitor: &MonitorHandle) -> bool {
    let pos = monitor.position();
    let size = monitor.size();
    let (px, py) = (i64::from(x), i64::from(y));
    let (mx, my) = (i64::from(pos.x), i64::from(pos.y));
    px >= mx && py >= my && px < mx + i64::from(size.width) && py < my + i64::from(size.height)
}

/// Resolves the initial X11 `(x, y)` coordinate from an explicit `position` and/or `fullscreen`
/// target monitor, returning `None` when the window manager should choose placement.
pub(crate) fn initial_x11_position(
    position: Option<Position>,
    fullscreen: Option<&Fullscreen>,
    scale_factor: f64,
) -> Option<(i16, i16)> {
    let clamp = |p: PhysicalPosition<i32>| (clamp_x11_coord_i16(p.x), clamp_x11_coord_i16(p.y));
    let target = fullscreen_target_monitor(fullscreen);
    match (position, target) {
        (Some(p), Some(mon)) => {
            let pp = p.to_physical::<i32>(scale_factor);
            if point_in_monitor(pp.x, pp.y, &mon) {
                Some(clamp(pp))
            } else {
                Some(clamp(mon.position()))
            }
        }
        (Some(p), None) => Some(clamp(p.to_physical::<i32>(scale_factor))),
        (None, Some(mon)) => Some(clamp(mon.position())),
        (None, None) => None,
    }
}

/// Returns the clamped `(x, y)` origin to move a window to before requesting
/// `_NET_WM_STATE_FULLSCREEN` when `fullscreen` names a monitor that does not already contain the
/// window's center.
pub(crate) fn fullscreen_target_move(
    fullscreen: Option<&Fullscreen>,
    current_pos: PhysicalPosition<i32>,
    current_size: PhysicalSize<u32>,
) -> Option<(i16, i16)> {
    let monitor = fullscreen_target_monitor(fullscreen)?;
    let (cx, cy) = window_center_point(current_pos, current_size);
    if point_in_monitor(cx, cy, &monitor) {
        return None;
    }
    let pos = monitor.position();
    Some((clamp_x11_coord_i16(pos.x), clamp_x11_coord_i16(pos.y)))
}

/// Moves `xwindow` onto `fullscreen`'s explicit target monitor when its center lies elsewhere.
pub(crate) fn move_to_fullscreen_monitor(
    xcb: &XcbConn,
    xwindow: xproto::Window,
    fullscreen: Option<&Fullscreen>,
    current_pos: PhysicalPosition<i32>,
    current_size: PhysicalSize<u32>,
) -> Option<(i16, i16)> {
    let (x, y) = fullscreen_target_move(fullscreen, current_pos, current_size)?;
    xcb.configure_window(
        xwindow,
        &ConfigureWindowAux::new().x(i32::from(x)).y(i32::from(y)),
    )
    .ok();
    Some((x, y))
}
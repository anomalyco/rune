//! X11 `WM_NORMAL_HINTS` DPI math, Motif decoration hints, and EWMH property helpers.

use rune_core::linux_x11::{XcbConn, xproto::{self, PropMode}};

use crate::dpi::{Size, validate_scale_factor};
use crate::icon::Icon;
use crate::platform::x11::WindowType;

use super::atoms::Atoms;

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
//! Pure `PopupPlacement -> xdg_positioner` integer wire parameter translation.
//!
//! Coordinate-space contract:
//! - Callers specify `PopupPlacement::anchor_rect` in parent **content-local** logical points
//!   (where `(0, 0)` is the top-left of the client's inner `wl_surface`).
//! - Wayland `xdg_positioner.set_anchor_rect` and `xdg_popup.configure` are expressed relative to
//!   the parent `xdg_surface`'s **window geometry** (`xdg_surface.set_window_geometry(ox, oy, w, h)`).
//!   Under client-side decorations (such as `sctk-adwaita`), `(ox, oy)` is negative (for example
//!   `(0, -35)` above the content origin). Subtracting `(ox, oy)` converts content-local anchors
//!   to window-geometry coordinates; adding `(ox, oy)` converts `xdg_popup.configure` back to
//!   content-local coordinates.
//! - Fractional HiDPI scales (for example `1.25x` or `1.5x`) cannot be represented directly via
//!   core `wl_surface.set_buffer_scale` (which accepts positive integers only). Phase 1 records
//!   the integer ceiling via [`buffer_scale_for_factor`]; Phase 1b GPU surface attachment must
//!   keep `set_buffer_scale(1)` paired with `wp_viewport.set_destination(logical_w, logical_h)`
//!   whenever `scale_factor.fract() != 0.0` so buffer sizes never violate `wl_surface` integer
//!   multiples or raise `xdg_surface::invalid_size`.

use crate::popup::{
    PopupAnchorEdge, PopupConstraintAdjustment, PopupGravity, PopupPlacement,
    sanitize_scale_factor,
};

/// Minimum `xdg_wm_base` / `xdg_positioner` / `xdg_popup` version that supports
/// `set_reactive`, `set_parent_size`, `set_parent_configure`, and `reposition`.
pub(crate) const XDG_SHELL_V3: u32 = 3;

/// Parent `xdg_surface` logical window geometry (`xdg_surface.set_window_geometry`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ParentGeometry {
    /// Window-geometry origin X in parent `wl_surface` logical coordinates (`<= 0` under CSD).
    pub origin_x: i32,
    /// Window-geometry origin Y in parent `wl_surface` logical coordinates (`<= 0` under CSD).
    pub origin_y: i32,
    /// Window-geometry width in logical points (`>= 1`).
    pub width: i32,
    /// Window-geometry height in logical points (`>= 1`).
    pub height: i32,
}

impl ParentGeometry {
    /// Creates a [`ParentGeometry`] from `(origin_x, origin_y, width, height)`, clamping sizes to
    /// `1..=i32::MAX`.
    pub(crate) fn from_raw(origin_x: i32, origin_y: i32, width: u32, height: u32) -> Self {
        Self {
            origin_x,
            origin_y,
            width: width.clamp(1, i32::MAX as u32) as i32,
            height: height.clamp(1, i32::MAX as u32) as i32,
        }
    }

    /// Creates a `(0, 0, width, height)` geometry (used for nested parent popups and SSD windows).
    pub(crate) fn zero_origin(width: i32, height: i32) -> Self {
        Self {
            origin_x: 0,
            origin_y: 0,
            width: width.max(1),
            height: height.max(1),
        }
    }

    /// Converts a window-geometry-relative `xdg_popup.configure` `(x, y)` back into parent
    /// content-local logical coordinates.
    pub(crate) const fn configure_to_content(self, x: i32, y: i32) -> (i32, i32) {
        (x.saturating_add(self.origin_x), y.saturating_add(self.origin_y))
    }
}

/// Integer Wayland `xdg_positioner` request parameters produced from a [`PopupPlacement`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct XdgPositionerParams {
    pub width: i32,
    pub height: i32,
    pub anchor_x: i32,
    pub anchor_y: i32,
    pub anchor_width: i32,
    pub anchor_height: i32,
    pub anchor: PopupAnchorEdge,
    pub gravity: PopupGravity,
    pub constraints: PopupConstraintAdjustment,
    pub offset_x: i32,
    pub offset_y: i32,
    /// Only emitted on `xdg_positioner` v3+.
    pub reactive: bool,
    /// Only emitted on `xdg_positioner` v3+.
    pub parent_size: Option<(i32, i32)>,
    /// Only emitted on `xdg_positioner` v3+.
    pub parent_configure_serial: Option<u32>,
    /// Integer `wl_surface.set_buffer_scale` value (see module docs on `wp_viewport`).
    pub buffer_scale: i32,
    /// True when `scale_factor` has a fractional part requiring `wp_viewport` when presenting.
    pub needs_viewport_scale: bool,
}

/// Converts a logical HiDPI scale factor to a valid positive `wl_surface.set_buffer_scale` integer.
///
/// For integer scales (`1.0`, `2.0`, `3.0`) this returns the exact factor; for fractional scales
/// this returns the integer ceiling (`1.25 -> 2`, `1.5 -> 2`) as an upper-bound scale hint until
/// Phase 1b attaches a `wp_viewport` destination transform (which pairs with `set_buffer_scale(1)`).
pub(crate) fn buffer_scale_for_factor(scale_factor: f32) -> i32 {
    let scale = sanitize_scale_factor(scale_factor);
    (scale.ceil().clamp(1.0, 16.0)) as i32
}

/// True when `scale_factor` is non-integer and requires `wp_viewport` scaling during presentation.
pub(crate) fn requires_viewport_scale(scale_factor: f32) -> bool {
    let scale = sanitize_scale_factor(scale_factor);
    (scale - scale.round()).abs() > 1e-4
}

fn round_i32(value: f32) -> i32 {
    let clamped = value.round().clamp(i32::MIN as f32, i32::MAX as f32);
    clamped as i32
}

fn round_positive_i32(value: f32) -> i32 {
    round_i32(value).max(1)
}

/// Clamps `[start, start + len]` inside `[0, parent_len]` while preserving `min_len`, returning
/// `(new_start, new_len, spill_start, spill_end)` independently so anchors overflowing *both*
/// sides still report the exact clipped delta for whichever edge `anchor` pins to.
fn clamp_anchor_axis(
    start: i32,
    len: i32,
    parent_len: i32,
    min_len: i32,
) -> (i32, i32, i32, i32) {
    let max_len = parent_len.max(min_len);
    let orig_end = start.saturating_add(len);
    let clamped_start = start.clamp(0, max_len);
    let clamped_end = orig_end.clamp(clamped_start, max_len);
    let mut new_len = clamped_end.saturating_sub(clamped_start);
    let mut new_start = clamped_start;
    if new_len < min_len {
        new_len = min_len;
        if new_start.saturating_add(new_len) > max_len {
            new_start = max_len.saturating_sub(new_len).max(0);
        }
    }
    let spill_start = start.saturating_sub(new_start);
    let spill_end = orig_end.saturating_sub(new_start.saturating_add(new_len));
    (new_start, new_len, spill_start, spill_end)
}

impl XdgPositionerParams {
    /// Translates `placement` into protocol-safe `xdg_positioner` integers for `protocol_version`.
    ///
    /// - Translates content-local anchor coordinates by `parent_geometry`'s `(origin_x, origin_y)`.
    /// - Always clamps the inflated anchor rectangle inside the authoritative `parent_geometry`
    ///   (falling back to `placement.get_parent_size()` when `parent_geometry` is absent), spilling
    ///   whichever side's clipped delta corresponds to `placement.get_anchor()` into `offset`.
    /// - On `xdg_shell` v1–v2, enforces `anchor_width >= 1` and `anchor_height >= 1` and omits
    ///   v3-only fields (`reactive`, `parent_size`, `parent_configure_serial`).
    pub(crate) fn from_placement(
        placement: &PopupPlacement,
        scale_factor: f32,
        protocol_version: u32,
        parent_geometry: Option<ParentGeometry>,
    ) -> Option<Self> {
        if !placement.is_valid() {
            return None;
        }
        let (req_w, req_h) = placement.size();
        let width = round_positive_i32(req_w);
        let height = round_positive_i32(req_h);
        let eff = placement.effective_anchor_rect();
        let min_anchor_len = if protocol_version < XDG_SHELL_V3 { 1 } else { 0 };

        let (origin_x, origin_y) = parent_geometry.map_or((0, 0), |g| (g.origin_x, g.origin_y));
        let mut anchor_x = round_i32(eff.x()).saturating_sub(origin_x);
        let mut anchor_y = round_i32(eff.y()).saturating_sub(origin_y);
        let mut anchor_width = round_i32(eff.width()).max(min_anchor_len);
        let mut anchor_height = round_i32(eff.height()).max(min_anchor_len);
        let (off_x_f, off_y_f) = placement.get_offset();
        let mut offset_x = round_i32(off_x_f);
        let mut offset_y = round_i32(off_y_f);

        let explicit_parent_size = placement
            .get_parent_size()
            .map(|(pw, ph)| (round_positive_i32(pw), round_positive_i32(ph)));
        let clamp_bounds = parent_geometry
            .map(|g| (g.width.max(1), g.height.max(1)))
            .or(explicit_parent_size);

        if let Some((pw, ph)) = clamp_bounds {
            let (cx, cw, spill_left, spill_right) =
                clamp_anchor_axis(anchor_x, anchor_width, pw, min_anchor_len);
            let (cy, ch, spill_top, spill_bottom) =
                clamp_anchor_axis(anchor_y, anchor_height, ph, min_anchor_len);
            anchor_x = cx;
            anchor_width = cw;
            anchor_y = cy;
            anchor_height = ch;

            match placement.get_anchor() {
                PopupAnchorEdge::Left | PopupAnchorEdge::TopLeft | PopupAnchorEdge::BottomLeft
                    if spill_left < 0 =>
                {
                    offset_x = offset_x.saturating_add(spill_left);
                }
                PopupAnchorEdge::Right | PopupAnchorEdge::TopRight | PopupAnchorEdge::BottomRight
                    if spill_right > 0 =>
                {
                    offset_x = offset_x.saturating_add(spill_right);
                }
                _ => {}
            }
            match placement.get_anchor() {
                PopupAnchorEdge::Top | PopupAnchorEdge::TopLeft | PopupAnchorEdge::TopRight
                    if spill_top < 0 =>
                {
                    offset_y = offset_y.saturating_add(spill_top);
                }
                PopupAnchorEdge::Bottom | PopupAnchorEdge::BottomLeft | PopupAnchorEdge::BottomRight
                    if spill_bottom > 0 =>
                {
                    offset_y = offset_y.saturating_add(spill_bottom);
                }
                _ => {}
            }
        }

        let v3 = protocol_version >= XDG_SHELL_V3;
        let needs_viewport_scale = requires_viewport_scale(scale_factor);
        Some(Self {
            width,
            height,
            anchor_x,
            anchor_y,
            anchor_width,
            anchor_height,
            anchor: placement.get_anchor(),
            gravity: placement.get_gravity(),
            constraints: placement.get_constraints(),
            offset_x,
            offset_y,
            reactive: v3 && placement.is_reactive(),
            parent_size: if v3 { explicit_parent_size } else { None },
            parent_configure_serial: if v3 {
                placement.get_parent_configure_serial()
            } else {
                None
            },
            buffer_scale: if needs_viewport_scale {
                1
            } else {
                buffer_scale_for_factor(scale_factor)
            },
            needs_viewport_scale,
        })
    }
}
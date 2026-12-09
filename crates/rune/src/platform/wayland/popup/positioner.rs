//! Pure `PopupPlacement -> xdg_positioner` integer wire parameter translation.

use crate::popup::{
    PopupAnchorEdge, PopupConstraintAdjustment, PopupGravity, PopupPlacement,
    sanitize_scale_factor,
};

/// Minimum `xdg_wm_base` / `xdg_positioner` / `xdg_popup` version that supports
/// `set_reactive`, `set_parent_size`, `set_parent_configure`, and `reposition`.
pub(crate) const XDG_SHELL_V3: u32 = 3;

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
    /// Integer `wl_surface.set_buffer_scale` value derived from the parent scale factor.
    pub buffer_scale: i32,
}

/// Converts a logical HiDPI scale factor to a valid positive `wl_surface.set_buffer_scale` integer.
pub(crate) fn buffer_scale_for_factor(scale_factor: f32) -> i32 {
    let scale = sanitize_scale_factor(scale_factor);
    (scale.ceil().clamp(1.0, 16.0)) as i32
}

fn round_i32(value: f32) -> i32 {
    let clamped = value.round().clamp(i32::MIN as f32, i32::MAX as f32);
    clamped as i32
}

fn round_positive_i32(value: f32) -> i32 {
    round_i32(value).max(1)
}

fn clamp_anchor_axis(
    start: i32,
    len: i32,
    parent_len: i32,
    min_len: i32,
) -> (i32, i32, i32) {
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
    (new_start, new_len, if spill_start != 0 { spill_start } else { spill_end })
}

impl XdgPositionerParams {
    /// Translates `placement` into protocol-safe `xdg_positioner` integers for `protocol_version`.
    ///
    /// - Rejects invalid placements (`!placement.is_valid()`).
    /// - Clamps `width` and `height` to `>= 1` (zero/negative raises `invalid_input`).
    /// - Inflates `anchor_rect` outward by `gap` so compositor `flip_x`/`flip_y` preserves the gap
    ///   symmetrically on the opposite edge (because `xdg_positioner` does not negate `set_offset`
    ///   on flip).
    /// - When `parent_size` is provided, clamps the inflated anchor rectangle inside
    ///   `[0, parent_w] x [0, parent_h]` so strict compositors do not reject an anchor extending
    ///   outside the parent surface's window geometry, spilling clipped gap distance into `offset`.
    /// - On `xdg_shell` v1–v2, enforces `anchor_width >= 1` and `anchor_height >= 1` and omits
    ///   v3-only fields (`reactive`, `parent_size`, `parent_configure_serial`).
    pub(crate) fn from_placement(
        placement: &PopupPlacement,
        scale_factor: f32,
        protocol_version: u32,
    ) -> Option<Self> {
        if !placement.is_valid() {
            return None;
        }
        let (req_w, req_h) = placement.size();
        let width = round_positive_i32(req_w);
        let height = round_positive_i32(req_h);
        let eff = placement.effective_anchor_rect();
        let min_anchor_len = if protocol_version < XDG_SHELL_V3 { 1 } else { 0 };

        let mut anchor_x = round_i32(eff.x());
        let mut anchor_y = round_i32(eff.y());
        let mut anchor_width = round_i32(eff.width()).max(min_anchor_len);
        let mut anchor_height = round_i32(eff.height()).max(min_anchor_len);
        let (off_x_f, off_y_f) = placement.get_offset();
        let mut offset_x = round_i32(off_x_f);
        let mut offset_y = round_i32(off_y_f);

        let raw_parent_size = placement
            .get_parent_size()
            .map(|(pw, ph)| (round_positive_i32(pw), round_positive_i32(ph)));

        if let Some((pw, ph)) = raw_parent_size {
            let (cx, cw, spill_x) = clamp_anchor_axis(anchor_x, anchor_width, pw, min_anchor_len);
            let (cy, ch, spill_y) = clamp_anchor_axis(anchor_y, anchor_height, ph, min_anchor_len);
            anchor_x = cx;
            anchor_width = cw;
            anchor_y = cy;
            anchor_height = ch;
            // Only carry clipped gap into offset when the anchor is pinned to that clipped side.
            if matches!(
                placement.get_anchor(),
                PopupAnchorEdge::Left | PopupAnchorEdge::TopLeft | PopupAnchorEdge::BottomLeft
            ) && spill_x < 0
                || matches!(
                    placement.get_anchor(),
                    PopupAnchorEdge::Right | PopupAnchorEdge::TopRight | PopupAnchorEdge::BottomRight
                ) && spill_x > 0
            {
                offset_x = offset_x.saturating_add(spill_x);
            }
            if matches!(
                placement.get_anchor(),
                PopupAnchorEdge::Top | PopupAnchorEdge::TopLeft | PopupAnchorEdge::TopRight
            ) && spill_y < 0
                || matches!(
                    placement.get_anchor(),
                    PopupAnchorEdge::Bottom | PopupAnchorEdge::BottomLeft | PopupAnchorEdge::BottomRight
                ) && spill_y > 0
            {
                offset_y = offset_y.saturating_add(spill_y);
            }
        }

        let v3 = protocol_version >= XDG_SHELL_V3;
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
            parent_size: if v3 { raw_parent_size } else { None },
            parent_configure_serial: if v3 {
                placement.get_parent_configure_serial()
            } else {
                None
            },
            buffer_scale: buffer_scale_for_factor(scale_factor),
        })
    }
}
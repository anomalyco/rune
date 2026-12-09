//! Pure `PopupPlacement -> xdg_positioner` integer wire parameter translation and Wayland popup
//! buffer-size / `wp_viewport` scale computation.
//!
//! Coordinate-space contract:
//! - Callers specify `PopupPlacement::anchor_rect` and `PopupPlacement::parent_size` in parent
//!   **content-local** logical points (where `(0, 0)` is the top-left of the client's inner
//!   `wl_surface`).
//! - Wayland `xdg_positioner.set_anchor_rect`, `xdg_positioner.set_parent_size`, and
//!   `xdg_popup.configure` are expressed relative to the parent `xdg_surface`'s **window
//!   geometry** (`xdg_surface.set_window_geometry(ox, oy, w, h)`). Under client-side decorations
//!   (such as `sctk-adwaita`), `(ox, oy)` is negative (for example `(0, -35)` above the content
//!   origin) and `(w, h)` includes the CSD header and border insets. Subtracting `(ox, oy)`
//!   converts content-local anchors to window-geometry coordinates; adding `(ox, oy)` converts
//!   `xdg_popup.configure` back to content-local coordinates; adding the frame inset converts
//!   content-local `parent_size` hints to full window-geometry dimensions.
//! - Fractional HiDPI scales (for example `1.25x` or `1.5x`) cannot be represented directly via
//!   core `wl_surface.set_buffer_scale` (which accepts positive integers only). When
//!   `wp_viewporter` is available, Rune keeps `wl_surface.set_buffer_scale(1)` paired with
//!   `wp_viewport.set_destination(logical_w, logical_h)`; otherwise [`compute_popup_buffer_layout`]
//!   returns `Err(PopupFallbackReason::UnsupportedFractionalScale)` so `invalid_size` protocol
//!   errors can never fire.

use crate::popup::{
    PopupAnchorEdge, PopupConstraintAdjustment, PopupFallbackReason, PopupGravity, PopupPlacement,
    sanitize_scale_factor,
};

/// Minimum `xdg_wm_base` / `xdg_positioner` / `xdg_popup` version that supports
/// `set_reactive`, `set_parent_size`, `set_parent_configure`, and `reposition`.
pub(crate) const XDG_SHELL_V3: u32 = 3;

/// Denominator defined by `wp_fractional_scale_v1`: `120` represents `1.0x`.
pub(crate) const FRACTIONAL_SCALE_DENOMINATOR: u32 = 120;

/// Parent `xdg_surface` logical window geometry (`xdg_surface.set_window_geometry`) alongside the
/// inner content size so CSD header/border insets are preserved when translating `set_parent_size`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ParentGeometry {
    /// Window-geometry origin X in parent `wl_surface` logical coordinates (`<= 0` under CSD).
    pub origin_x: i32,
    /// Window-geometry origin Y in parent `wl_surface` logical coordinates (`<= 0` under CSD).
    pub origin_y: i32,
    /// Full window-geometry width in logical points (`>= 1`, including CSD borders).
    pub width: i32,
    /// Full window-geometry height in logical points (`>= 1`, including CSD header/borders).
    pub height: i32,
    /// Inner content width in logical points (`>= 1`, excluding CSD borders).
    pub content_width: i32,
    /// Inner content height in logical points (`>= 1`, excluding CSD header/borders).
    pub content_height: i32,
}

impl ParentGeometry {
    /// Creates a [`ParentGeometry`] from `(origin_x, origin_y, width, height)`, deriving inner
    /// content size from negative CSD origin insets and clamping extents to `1..=i32::MAX`.
    pub(crate) fn from_raw(origin_x: i32, origin_y: i32, width: u32, height: u32) -> Self {
        let w = width.clamp(1, i32::MAX as u32) as i32;
        let h = height.clamp(1, i32::MAX as u32) as i32;
        let left_inset = origin_x.saturating_neg().max(0);
        let top_inset = origin_y.saturating_neg().max(0);
        Self {
            origin_x,
            origin_y,
            width: w,
            height: h,
            content_width: w.saturating_sub(left_inset).max(1),
            content_height: h.saturating_sub(top_inset).max(1),
        }
    }

    /// Creates a [`ParentGeometry`] preserving both the full CSD window-geometry `(width, height)`
    /// and the explicit inner `(content_width, content_height)` (capturing right/bottom border
    /// thickness in addition to the negative top-left origin).
    pub(crate) fn from_raw_with_content(
        origin_x: i32,
        origin_y: i32,
        width: u32,
        height: u32,
        content_width: u32,
        content_height: u32,
    ) -> Self {
        let w = width.clamp(1, i32::MAX as u32) as i32;
        let h = height.clamp(1, i32::MAX as u32) as i32;
        let left_inset = origin_x.saturating_neg().max(0);
        let top_inset = origin_y.saturating_neg().max(0);
        let max_cw = w.saturating_sub(left_inset).max(1);
        let max_ch = h.saturating_sub(top_inset).max(1);
        let cw = (content_width.clamp(1, i32::MAX as u32) as i32).min(max_cw);
        let ch = (content_height.clamp(1, i32::MAX as u32) as i32).min(max_ch);
        Self {
            origin_x,
            origin_y,
            width: w,
            height: h,
            content_width: cw,
            content_height: ch,
        }
    }

    /// Creates a `(0, 0, width, height)` geometry (used for nested parent popups and SSD windows).
    pub(crate) fn zero_origin(width: i32, height: i32) -> Self {
        let w = width.max(1);
        let h = height.max(1);
        Self {
            origin_x: 0,
            origin_y: 0,
            width: w,
            height: h,
            content_width: w,
            content_height: h,
        }
    }

    /// Non-negative CSD frame delta `(window_geom_w - content_w, window_geom_h - content_h)`.
    pub(crate) const fn frame_insets(self) -> (i32, i32) {
        let fw = self.width.saturating_sub(self.content_width);
        let fh = self.height.saturating_sub(self.content_height);
        (if fw > 0 { fw } else { 0 }, if fh > 0 { fh } else { 0 })
    }

    /// Inner content size in logical points (excluding CSD header and borders).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) const fn content_size(self) -> (i32, i32) {
        (self.content_width, self.content_height)
    }

    /// Full `xdg_surface.set_window_geometry` size in logical points (including CSD chrome).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) const fn window_geometry_size(self) -> (i32, i32) {
        (self.width, self.height)
    }

    /// Translates a content-local parent size `(content_w, content_h)` into full window-geometry
    /// dimensions for `xdg_positioner.set_parent_size` by preserving this surface's CSD insets.
    pub(crate) fn content_to_window_geometry_size(
        self,
        content_w: i32,
        content_h: i32,
    ) -> (i32, i32) {
        let (fw, fh) = self.frame_insets();
        (
            content_w.max(1).saturating_add(fw),
            content_h.max(1).saturating_add(fh),
        )
    }

    /// Converts a window-geometry-relative `xdg_popup.configure` `(x, y)` back into parent
    /// content-local logical coordinates.
    pub(crate) const fn configure_to_content(self, x: i32, y: i32) -> (i32, i32) {
        (
            x.saturating_add(self.origin_x),
            y.saturating_add(self.origin_y),
        )
    }
}

/// Validated physical buffer dimensions and Wayland scaling parameters for presenting an
/// `xdg_popup` frame without risking `wl_surface::invalid_size` or `xdg_surface::invalid_size`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PopupBufferLayout {
    /// Positive logical width sent to `xdg_surface.set_window_geometry` (`>= 1`).
    pub logical_width: i32,
    /// Positive logical height sent to `xdg_surface.set_window_geometry` (`>= 1`).
    pub logical_height: i32,
    /// Physical pixel width passed to `wgpu::Surface::configure` (`1..=max_dim`).
    pub buffer_width: u32,
    /// Physical pixel height passed to `wgpu::Surface::configure` (`1..=max_dim`).
    pub buffer_height: u32,
    /// Integer `wl_surface.set_buffer_scale` value (`1` whenever `viewport_destination` is set).
    pub buffer_scale: i32,
    /// Logical destination passed to `wp_viewport.set_destination`, when `wp_viewport` is active.
    pub viewport_destination: Option<(i32, i32)>,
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
    /// Full window-geometry parent size (including CSD header/borders) emitted to
    /// `xdg_positioner.set_parent_size` on `xdg_positioner` v3+.
    pub parent_size: Option<(i32, i32)>,
    /// Caller-supplied content-local parent size preserved alongside [`Self::parent_size`].
    #[cfg_attr(not(test), allow(dead_code))]
    pub parent_content_size: Option<(i32, i32)>,
    /// Only emitted on `xdg_positioner` v3+.
    pub parent_configure_serial: Option<u32>,
    /// Integer `wl_surface.set_buffer_scale` value (`1` when [`Self::needs_viewport_scale`]).
    pub buffer_scale: i32,
    /// True when `scale_factor` has a fractional part requiring `wp_viewport` when presenting.
    pub needs_viewport_scale: bool,
}

/// Converts a logical HiDPI scale factor to a valid positive `wl_surface.set_buffer_scale` integer.
///
/// For integer scales (`1.0`, `2.0`, `3.0`) this returns the exact factor; for fractional scales
/// this returns the integer ceiling (`1.25 -> 2`, `1.5 -> 2`). Fractional presentation pairs
/// `set_buffer_scale(1)` with `wp_viewport.set_destination(logical_w, logical_h)`.
pub(crate) fn buffer_scale_for_factor(scale_factor: f32) -> i32 {
    let scale = sanitize_scale_factor(scale_factor);
    (scale.ceil().clamp(1.0, 16.0)) as i32
}

/// True when `scale_factor` is non-integer and requires `wp_viewport` scaling during presentation.
pub(crate) fn requires_viewport_scale(scale_factor: f32) -> bool {
    let scale = sanitize_scale_factor(scale_factor);
    (scale - scale.round()).abs() > 1e-4
}

/// Computes exact physical buffer dimensions and Wayland scale/viewport settings for a popup of
/// logical size `(logical_w, logical_h)` at `scale_factor`.
///
/// - When `has_viewport` is `true`, keeps `buffer_scale = 1` and emits
///   `viewport_destination = Some((logical_w, logical_h))`. If `fractional_120` is `Some(s)` (from
///   `wp_fractional_scale_v1.preferred_scale`) and matches `scale_factor`, pixel dimensions use
///   exact `wp_fractional_scale_v1` integer arithmetic `(logical * s + 60) / 120` (halfway away from
///   zero). Clamping to `max_dim` remains protocol-safe because `wp_viewport` rescales the buffer
///   to `(logical_w, logical_h)`.
/// - When `has_viewport` is `false`, rejects fractional scales (and integer scales `> 1` on
///   `wl_surface` v1–v2 where `set_buffer_scale` does not exist) with
///   [`PopupFallbackReason::UnsupportedFractionalScale`], and rejects integer buffers that would
///   exceed `max_dim` (breaking `buffer_dim == logical_dim * buffer_scale`) with
///   [`PopupFallbackReason::InvalidPlacement`].
pub(crate) fn compute_popup_buffer_layout(
    logical_w: f32,
    logical_h: f32,
    scale_factor: f32,
    fractional_120: Option<u32>,
    has_viewport: bool,
    surface_version: u32,
    max_dim: u32,
) -> Result<PopupBufferLayout, PopupFallbackReason> {
    if !logical_w.is_finite() || !logical_h.is_finite() || logical_w <= 0.0 || logical_h <= 0.0 {
        return Err(PopupFallbackReason::InvalidPlacement);
    }
    let lw = round_positive_i32(logical_w);
    let lh = round_positive_i32(logical_h);
    let scale = sanitize_scale_factor(scale_factor);
    let max_u64 = u64::from(max_dim.max(1));

    if has_viewport {
        let exact_120 = fractional_120.filter(|&s| {
            s > 0
                && (((f64::from(s) / f64::from(FRACTIONAL_SCALE_DENOMINATOR)) as f32) - scale).abs()
                    <= 1e-4
        });
        let scale_dim = |logical: i32| -> u32 {
            let px = if let Some(s120) = exact_120 {
                let half = u64::from(FRACTIONAL_SCALE_DENOMINATOR / 2);
                let denom = u64::from(FRACTIONAL_SCALE_DENOMINATOR);
                (logical as u64)
                    .saturating_mul(u64::from(s120))
                    .saturating_add(half)
                    / denom
            } else {
                let s = f64::from(scale);
                let raw = (f64::from(logical) * s).round();
                if raw.is_finite() && raw >= 1.0 {
                    raw.min(max_u64 as f64) as u64
                } else {
                    1
                }
            };
            px.clamp(1, max_u64) as u32
        };
        return Ok(PopupBufferLayout {
            logical_width: lw,
            logical_height: lh,
            buffer_width: scale_dim(lw),
            buffer_height: scale_dim(lh),
            buffer_scale: 1,
            viewport_destination: Some((lw, lh)),
        });
    }

    if requires_viewport_scale(scale) {
        return Err(PopupFallbackReason::UnsupportedFractionalScale);
    }
    let factor = buffer_scale_for_factor(scale);
    if factor > 1 && surface_version < 3 {
        return Err(PopupFallbackReason::UnsupportedFractionalScale);
    }
    let f = u64::from(factor as u32);
    let raw_w = (lw as u64).saturating_mul(f);
    let raw_h = (lh as u64).saturating_mul(f);
    if raw_w == 0 || raw_h == 0 || raw_w > max_u64 || raw_h > max_u64 {
        return Err(PopupFallbackReason::InvalidPlacement);
    }
    Ok(PopupBufferLayout {
        logical_width: lw,
        logical_height: lh,
        buffer_width: raw_w as u32,
        buffer_height: raw_h as u32,
        buffer_scale: factor,
        viewport_destination: None,
    })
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
fn clamp_anchor_axis(start: i32, len: i32, parent_len: i32, min_len: i32) -> (i32, i32, i32, i32) {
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
    /// - Translates content-local `parent_size` hints into full window-geometry dimensions
    ///   (preserving CSD header and border insets from `parent_geometry`) while retaining the
    ///   original content size in `parent_content_size`.
    /// - Always clamps the inflated anchor rectangle inside the authoritative `parent_geometry`
    ///   (falling back to the translated `parent_size` when `parent_geometry` is absent), spilling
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
        let min_anchor_len = if protocol_version < XDG_SHELL_V3 {
            1
        } else {
            0
        };

        let (origin_x, origin_y) = parent_geometry.map_or((0, 0), |g| (g.origin_x, g.origin_y));
        let mut anchor_x = round_i32(eff.x()).saturating_sub(origin_x);
        let mut anchor_y = round_i32(eff.y()).saturating_sub(origin_y);
        let mut anchor_width = round_i32(eff.width()).max(min_anchor_len);
        let mut anchor_height = round_i32(eff.height()).max(min_anchor_len);
        let (off_x_f, off_y_f) = placement.get_offset();
        let mut offset_x = round_i32(off_x_f);
        let mut offset_y = round_i32(off_y_f);

        let content_parent_size = placement
            .get_parent_size()
            .map(|(pw, ph)| (round_positive_i32(pw), round_positive_i32(ph)));
        let wire_parent_size = content_parent_size.map(|(pw, ph)| {
            parent_geometry.map_or((pw, ph), |g| g.content_to_window_geometry_size(pw, ph))
        });
        let clamp_bounds = parent_geometry
            .map(|g| (g.width.max(1), g.height.max(1)))
            .or(wire_parent_size);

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
                PopupAnchorEdge::Right
                | PopupAnchorEdge::TopRight
                | PopupAnchorEdge::BottomRight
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
                PopupAnchorEdge::Bottom
                | PopupAnchorEdge::BottomLeft
                | PopupAnchorEdge::BottomRight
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
            parent_size: if v3 { wire_parent_size } else { None },
            parent_content_size: if v3 { content_parent_size } else { None },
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

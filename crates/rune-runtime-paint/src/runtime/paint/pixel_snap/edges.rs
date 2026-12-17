//! The edge rounding pixel snapping draws with: a box's edges against the device grid (centred
//! in its parent's where its rest is), a paint-only offset's whole-pixel delta, hairlines and
//! border widths.

#[doc(hidden)] pub use crate::runtime::paint::state::pixel_snap::{
    frames, hairline, line_width, offset_delta_px, offset_snap_rect, resting, snap, snap_with,
    snap_with_shift, snap_with_shift_cap, start,
};

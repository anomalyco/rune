//! Rectangles of the frame pass's target copied into a pooled backdrop.

use super::blit;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CopyRect {
    pub src_x: u32,
    pub src_y: u32,
    pub dst_x: u32,
    pub dst_y: u32,
    pub w: u32,
    pub h: u32,
}

impl CopyRect {
    pub fn area(self) -> u64 {
        u64::from(self.w).saturating_mul(u64::from(self.h))
    }

    pub const fn pack_offset(self) -> Option<u32> {
        let Some([dx, dy]) = blit::texel_offset(self) else { return None };
        blit::pack_texel_offset(dx, dy)
    }

    /// Bounding rectangle covering `self` and `other` when both share the same signed
    /// `(src - dst)` translation offset (guaranteed for every `CopyRect` produced by
    /// [`clamp_copy_rect`] for a single `(origin, bd_origin)` split).
    ///
    /// Endpoints saturate at `u32::MAX`, and `w`/`h` take the narrower of the source and
    /// destination spans so mismatched or saturated inputs never overflow or exceed either rect's
    /// maximum source or destination bound.
    pub fn union(self, other: Self) -> Self {
        let src_x = self.src_x.min(other.src_x);
        let src_y = self.src_y.min(other.src_y);
        let dst_x = self.dst_x.min(other.dst_x);
        let dst_y = self.dst_y.min(other.dst_y);
        let src_x1 = self.src_x.saturating_add(self.w).max(other.src_x.saturating_add(other.w));
        let src_y1 = self.src_y.saturating_add(self.h).max(other.src_y.saturating_add(other.h));
        let dst_x1 = self.dst_x.saturating_add(self.w).max(other.dst_x.saturating_add(other.w));
        let dst_y1 = self.dst_y.saturating_add(self.h).max(other.dst_y.saturating_add(other.h));
        Self {
            src_x,
            src_y,
            dst_x,
            dst_y,
            w: (src_x1 - src_x).min(dst_x1 - dst_x),
            h: (src_y1 - src_y).min(dst_y1 - dst_y),
        }
    }
}

/// Exact power-of-two `f32` bound (`2^60`) well above `u32::MAX + u32::MAX` yet safely below
/// `i64::MAX` so adding a `u32` extent after clamping never overflows `i64`.
const F32_I64_BOUND: f32 = (1i64 << 60) as f32;

#[inline]
fn clamp_axis(
    r_lo: i64,
    r_hi: i64,
    origin: f32,
    src: u32,
    bd_origin: u32,
    bd_size: u32,
) -> Option<(u32, u32, u32)> {
    let src_lo = origin.ceil().clamp(-F32_I64_BOUND, F32_I64_BOUND) as i64;
    let src_hi = src_lo + i64::from(src);
    let bd_lo = i64::from(bd_origin);
    let bd_hi = bd_lo + i64::from(bd_size);
    let lo = r_lo.max(src_lo).max(bd_lo);
    let hi = r_hi.min(src_hi).min(bd_hi);
    if hi <= lo {
        return None;
    }
    Some(((lo - src_lo) as u32, (lo - bd_lo) as u32, (hi - lo) as u32))
}

/// Intersects the full active pass target (at `origin` with size `src_size`) against the pooled
/// backdrop copy (at `bd_origin` with size `bd_size`) in exact `i64` window-pixel coordinates.
pub(super) fn clamp_full_copy_rect(
    origin: [f32; 2],
    src_size: [u32; 2],
    bd_origin: [u32; 2],
    bd_size: [u32; 2],
) -> Option<CopyRect> {
    if src_size[0] == 0
        || src_size[1] == 0
        || bd_size[0] == 0
        || bd_size[1] == 0
        || !origin.iter().all(|v| v.is_finite())
    {
        return None;
    }
    let (src_x, dst_x, w) = clamp_axis(i64::MIN, i64::MAX, origin[0], src_size[0], bd_origin[0], bd_size[0])?;
    let (src_y, dst_y, h) = clamp_axis(i64::MIN, i64::MAX, origin[1], src_size[1], bd_origin[1], bd_size[1])?;
    Some(CopyRect { src_x, src_y, dst_x, dst_y, w, h })
}

/// Clamps window device-pixel rect `r` (`[x0, y0, x1, y1]`) to both the active pass target
/// (at `origin` with size `src_size`) and the pooled backdrop copy (at `bd_origin` with size
/// `bd_size`) in exact `i64` coordinates. Returns `None` when empty or non-finite.
pub fn clamp_copy_rect(
    r: [f32; 4],
    origin: [f32; 2],
    src_size: [u32; 2],
    bd_origin: [u32; 2],
    bd_size: [u32; 2],
) -> Option<CopyRect> {
    if src_size[0] == 0
        || src_size[1] == 0
        || bd_size[0] == 0
        || bd_size[1] == 0
        || !origin.iter().all(|v| v.is_finite())
        || !r.iter().all(|v| v.is_finite())
        || r[2] <= r[0]
        || r[3] <= r[1]
    {
        return None;
    }
    let r_x0 = r[0].floor().clamp(-F32_I64_BOUND, F32_I64_BOUND) as i64;
    let r_x1 = r[2].ceil().clamp(-F32_I64_BOUND, F32_I64_BOUND) as i64;
    let r_y0 = r[1].floor().clamp(-F32_I64_BOUND, F32_I64_BOUND) as i64;
    let r_y1 = r[3].ceil().clamp(-F32_I64_BOUND, F32_I64_BOUND) as i64;
    let (src_x, dst_x, w) = clamp_axis(r_x0, r_x1, origin[0], src_size[0], bd_origin[0], bd_size[0])?;
    let (src_y, dst_y, h) = clamp_axis(r_y0, r_y1, origin[1], src_size[1], bd_origin[1], bd_size[1])?;
    Some(CopyRect { src_x, src_y, dst_x, dst_y, w, h })
}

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

    pub fn union(self, other: Self) -> Self {
        let src_x = self.src_x.min(other.src_x);
        let src_y = self.src_y.min(other.src_y);
        let src_x1 = (self.src_x + self.w).max(other.src_x + other.w);
        let src_y1 = (self.src_y + self.h).max(other.src_y + other.h);
        Self {
            src_x,
            src_y,
            dst_x: self.dst_x.min(other.dst_x),
            dst_y: self.dst_y.min(other.dst_y),
            w: src_x1 - src_x,
            h: src_y1 - src_y,
        }
    }
}

/// Clamps window device-pixel rect `r` (`[x0, y0, x1, y1]`) to both the active pass target
/// (at `origin` with size `src_size`) and the pooled backdrop copy (at `bd_origin` with size
/// `bd_size`). Returns `None` when empty.
pub fn clamp_copy_rect(
    r: [f32; 4],
    origin: [f32; 2],
    src_size: [u32; 2],
    bd_origin: [u32; 2],
    bd_size: [u32; 2],
) -> Option<CopyRect> {
    let span = |lo: f32, hi: f32, o: f32, src: u32, at: u32, dst: u32| {
        let lo = lo.floor().max(o.ceil()).max(at as f32);
        let hi = hi.ceil().min(o + src as f32).min((at + dst) as f32);
        (lo, (hi - lo).max(0.0) as u32)
    };
    let (x, w) = span(r[0], r[2], origin[0], src_size[0], bd_origin[0], bd_size[0]);
    let (y, h) = span(r[1], r[3], origin[1], src_size[1], bd_origin[1], bd_size[1]);
    if w == 0 || h == 0 { return None; }
    Some(CopyRect {
        src_x: (x - origin[0].ceil()) as u32,
        src_y: (y - origin[1].ceil()) as u32,
        dst_x: x as u32 - bd_origin[0],
        dst_y: y as u32 - bd_origin[1],
        w,
        h,
    })
}

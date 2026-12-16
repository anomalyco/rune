//! The target's pixels as the painting threads share them.

use super::super::blend::{self, Src};

/// The target's pixels, shared by the threads: each writes only the tile it holds, and tiles
/// don't overlap.
#[derive(Clone, Copy)]
pub(super) struct Surface {
    pub(super) base: *mut u8,
    pub(super) len: usize,
    pub(super) stride: usize,
}

// SAFETY: `run` hands each tile to one thread; a thread writes only pixels of its tile, and the
// target outlives the scope its threads run in.
#[allow(unsafe_code)]
unsafe impl Send for Surface {}
// SAFETY: as above; `run` partitions the target into disjoint tiles across threads and joins
// before the target borrow ends.
#[allow(unsafe_code)]
unsafe impl Sync for Surface {}

impl Surface {
    #[inline]
    pub(super) fn at(&self, x: u32, y: u32) -> usize { y as usize * self.stride + x as usize * 4 }

    /// `n` pixels of row `y` from `x`, all inside the target and the caller's tile.
    #[inline]
    #[allow(unsafe_code)]
    pub(super) fn row(&mut self, x: u32, y: u32, n: u32) -> &mut [u8] {
        let at = self.at(x, y);
        let len = n as usize * 4;
        assert!(at + len <= self.len);
        // SAFETY: in bounds (checked), and only this tile's thread touches these bytes.
        unsafe { std::slice::from_raw_parts_mut(self.base.add(at), len) }
    }
    /// Writes `px` over `r`.
    pub(super) fn fill(&mut self, r: [u32; 4], px: [u8; 4]) {
        for y in r[1]..r[3] { blend::fill_row(self.row(r[0], y, r[2] - r[0]), px); }
    }

    /// Blends premultiplied RGBA `c` (0..=1) over pixels `x0..x1` of row `y`.
    #[inline]
    pub(super) fn span(&mut self, x0: u32, x1: u32, y: u32, c: [f32; 4]) {
        blend::over_row(self.row(x0, y, x1 - x0), &Src::new(c));
    }

    #[inline]
    pub(super) fn blend(&mut self, x: u32, y: u32, c: [f32; 4]) {
        blend::over_rgba(self.row(x, y, 1), c);
    }

    #[inline]
    pub(super) fn blend_mode(&mut self, x: u32, y: u32, c: [f32; 4], mode: crate::render::BlendMode) {
        blend::blend_rgba(self.row(x, y, 1), c, mode);
    }

    #[inline]
    pub(super) fn lerp(&mut self, x: u32, y: u32, col: [f32; 4], cov: f32) {
        blend::lerp_rgba(self.row(x, y, 1), col, cov);
    }

    /// Writes pixels `x0..x1` of row `y` directly from `sample(idx)` with zero destination reads.
    #[inline]
    pub(super) fn write_opaque_row(&mut self, x0: u32, x1: u32, y: u32, sample: impl FnMut(usize) -> [f32; 4]) {
        blend::write_opaque_row(self.row(x0, y, x1 - x0), sample);
    }

    /// Interpolates pixels `x0..x1` of row `y` toward `sample(idx)` by constant coverage `cov`
    /// using the row-hoisted destination weight `keep = 1.0 - blend::steps(cov) / 255.0`.
    #[inline]
    pub(super) fn lerp_row_const_cov(&mut self, x0: u32, x1: u32, y: u32, cov: f32, keep: f32, sample: impl FnMut(usize) -> [f32; 4]) {
        blend::lerp_row_const_cov(self.row(x0, y, x1 - x0), cov, keep, sample);
    }

    #[inline]
    pub(super) fn blend_lcd(&mut self, x: u32, y: u32, c: [f32; 4], k: [f32; 3]) {
        blend::over_lcd(self.row(x, y, 1), c, k);
    }
}

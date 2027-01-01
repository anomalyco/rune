//! Dirty-span row delta accumulator and 5-tap LCD FIR subpixel flushing for
//! [`super::scan::rasterize_segments`].

#[inline]
pub(super) fn cov_to_u8(cov: f32, crisp: bool, abs_cov: bool) -> u8 {
    let a = if abs_cov { cov.abs().min(1.0) } else { cov.clamp(0.0, 1.0) };
    if crisp { if a >= 0.5 { 255 } else { 0 } } else { (a * 255.0 + 0.5) as u8 }
}

#[inline]
pub(super) fn fir_const_u8(cov: f32, crisp: bool) -> u8 {
    let c = cov.clamp(0.0, 1.0);
    cov_to_u8((c + 4.0 * c + 6.0 * c + 4.0 * c + c) * (1.0 / 16.0), crisp, false)
}

/// Zero-outside-dirty-range row delta accumulator (`buf.len() == grid_w + 1`).
pub(super) struct RowAccum<'a> {
    buf: &'a mut [f32],
    grid_w: usize,
    pub(super) lo: usize,
    pub(super) hi: usize,
}

impl<'a> RowAccum<'a> {
    #[inline]
    pub(super) fn new(buf: &'a mut [f32], grid_w: usize) -> Self {
        Self { buf, grid_w, lo: usize::MAX, hi: 0 }
    }

    #[inline]
    pub(super) fn add_edge(&mut self, x_top: f32, x_bot: f32, sdy: f32) {
        let (xa, xb) = if x_top <= x_bot { (x_top, x_bot) } else { (x_bot, x_top) };
        let grid_w = self.grid_w;
        let grid_w_f = grid_w as f32;
        if xb <= 0.0 {
            self.buf[0] += sdy;
            self.lo = 0;
            return;
        }
        if xa >= grid_w_f {
            return;
        }
        if xa >= 0.0 {
            let ix = xa.floor() as usize;
            if ix < grid_w && xb <= (ix + 1) as f32 {
                let area = sdy * ((ix + 1) as f32 - 0.5 * (xa + xb));
                self.buf[ix] += area;
                self.buf[ix + 1] += sdy - area;
                self.lo = self.lo.min(ix);
                self.hi = self.hi.max(ix + 1);
                return;
            }
        }
        let inv_dx = 1.0 / (xb - xa);
        let mut emitted_dy = 0.0f32;
        let mut cur_x = if xa < 0.0 {
            let y_left = sdy * ((0.0 - xa) * inv_dx);
            self.buf[0] += y_left;
            emitted_dy = y_left;
            0.0
        } else {
            xa
        };
        let end_x = xb.min(grid_w_f);
        let right_clamped = xb > grid_w_f;
        let start_ix = cur_x.floor() as usize;
        let mut ix = start_ix;
        while cur_x < end_x && ix < grid_w {
            let next_x = ((ix + 1) as f32).min(end_x);
            let sub_dy = if !right_clamped && next_x == end_x {
                sdy - emitted_dy
            } else {
                let d = sdy * ((next_x - cur_x) * inv_dx);
                emitted_dy += d;
                d
            };
            let area = sub_dy * ((ix + 1) as f32 - 0.5 * (cur_x + next_x));
            self.buf[ix] += area;
            self.buf[ix + 1] += sub_dy - area;
            cur_x = next_x;
            ix += 1;
        }
        self.lo = self.lo.min(start_ix);
        self.hi = self.hi.max(ix);
    }

    pub(super) fn flush_alpha(
        &mut self,
        dst: &mut [u8],
        cursor: &mut usize,
        cov: &mut f32,
        crisp: bool,
        abs_cov: bool,
    ) {
        if self.lo > self.hi {
            return;
        }
        let len = dst.len();
        let lo = self.lo.min(len);
        let hi = self.hi.saturating_add(1).min(len);
        debug_assert!(*cursor <= lo);
        if *cursor < lo {
            dst[*cursor..lo].fill(cov_to_u8(*cov, crisp, abs_cov));
        }
        let mut c = *cov;
        for (d, slot) in dst[lo..hi].iter_mut().zip(&mut self.buf[lo..hi]) {
            c += *slot;
            *slot = 0.0;
            *d = cov_to_u8(c, crisp, abs_cov);
        }
        *cov = c;
        *cursor = hi;
        if self.hi >= len {
            self.buf[self.grid_w] = 0.0;
        }
        self.lo = usize::MAX;
        self.hi = 0;
    }

    pub(super) fn flush_subpixel(
        &mut self,
        dst: &mut [u8],
        row_cov: &mut [f32],
        cursor: &mut usize,
        cov: &mut f32,
        crisp: bool,
    ) {
        if self.lo > self.hi {
            return;
        }
        let len = dst.len();
        let dst_lo = self.lo.saturating_sub(4).min(len);
        let dst_hi = self.hi.min(len);
        debug_assert!(*cursor <= dst_lo);
        if *cursor < dst_lo {
            dst[*cursor..dst_lo].fill(fir_const_u8(*cov, crisp));
        }
        let cov_hi = dst_hi + 4;
        let mut c = *cov;
        for (rc, slot) in row_cov[dst_lo..cov_hi].iter_mut().zip(&mut self.buf[dst_lo..cov_hi]) {
            c += *slot;
            *slot = 0.0;
            *rc = c.clamp(0.0, 1.0);
        }
        *cov = c;
        if self.hi >= cov_hi {
            self.buf[self.grid_w] = 0.0;
        }
        let raw = &*row_cov;
        for (i, d) in dst[dst_lo..dst_hi].iter_mut().enumerate() {
            let j = dst_lo + i;
            let v = (raw[j] + 4.0 * raw[j + 1] + 6.0 * raw[j + 2] + 4.0 * raw[j + 3] + raw[j + 4])
                * (1.0 / 16.0);
            *d = cov_to_u8(v, crisp, false);
        }
        *cursor = dst_hi;
        self.lo = usize::MAX;
        self.hi = 0;
    }
}

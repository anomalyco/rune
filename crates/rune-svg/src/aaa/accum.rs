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

    /// Writes one alpha row covered by two non-crossing, opposite-winding full-row edges
    /// (`l_top <= r_top` and `l_bot <= r_bot`), bypassing the `f32` delta buffer when both edges
    /// stay inside `[0, dst.len()]`, touch disjoint pixels, and each spans at most two pixels.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn write_pair_alpha(
        &mut self,
        dst: &mut [u8],
        l_top: f32,
        l_bot: f32,
        r_top: f32,
        r_bot: f32,
        crisp: bool,
        span_flush_gap: usize,
    ) {
        let (la, lb) = if l_top <= l_bot { (l_top, l_bot) } else { (l_bot, l_top) };
        let (ra, rb) = if r_top <= r_bot { (r_top, r_bot) } else { (r_bot, r_top) };
        let w = dst.len();
        let w_f = w as f32;
        if rb <= 0.0 || la >= w_f {
            dst.fill(0);
            return;
        }
        if lb <= 0.0 && ra >= w_f {
            dst.fill(255);
            return;
        }
        if la >= 0.0 && ra < w_f && rb <= w_f {
            let l0 = la as usize;
            let r0 = ra as usize;
            let l1_f = (l0 + 1) as f32;
            let l2_f = (l0 + 2) as f32;
            let r1_f = (r0 + 1) as f32;
            let r2_f = (r0 + 2) as f32;
            if lb <= l2_f && rb <= r2_f {
                let l_two = lb > l1_f;
                let r_two = rb > r1_f;
                let l_end = l0 + 1 + usize::from(l_two);
                let r_end = r0 + 1 + usize::from(r_two);
                if l_end <= r0 && r_end <= w {
                    dst[..l0].fill(0);
                    let (l_cov, l_tail) = if !l_two {
                        let a0 = l1_f - 0.5 * (la + lb);
                        dst[l0] = cov_to_u8(a0, crisp, false);
                        (a0, 1.0 - a0)
                    } else {
                        let d0 = (l1_f - la) * (1.0 / (lb - la));
                        let a0 = d0 * (l1_f - 0.5 * (la + l1_f));
                        let d1 = 1.0 - d0;
                        let a1 = d1 * (l2_f - 0.5 * (l1_f + lb));
                        let c1 = a0 + ((d0 - a0) + a1);
                        dst[l0] = cov_to_u8(a0, crisp, false);
                        dst[l0 + 1] = cov_to_u8(c1, crisp, false);
                        (c1, d1 - a1)
                    };
                    let adjacent = l_end == r0;
                    if !adjacent {
                        dst[l_end..r0].fill(255);
                    }
                    if !r_two {
                        let ra0 = -(r1_f - 0.5 * (ra + rb));
                        let rc0 = if adjacent {
                            l_cov + (l_tail + ra0)
                        } else {
                            (l_cov + l_tail) + ra0
                        };
                        dst[r0] = cov_to_u8(rc0, crisp, false);
                    } else {
                        let rd0 = -((r1_f - ra) * (1.0 / (rb - ra)));
                        let ra0 = rd0 * (r1_f - 0.5 * (ra + r1_f));
                        let rd1 = -1.0 - rd0;
                        let ra1 = rd1 * (r2_f - 0.5 * (r1_f + rb));
                        let rc0 = if adjacent {
                            l_cov + (l_tail + ra0)
                        } else {
                            (l_cov + l_tail) + ra0
                        };
                        let rc1 = rc0 + ((rd0 - ra0) + ra1);
                        dst[r0] = cov_to_u8(rc0, crisp, false);
                        dst[r0 + 1] = cov_to_u8(rc1, crisp, false);
                    }
                    dst[r_end..].fill(0);
                    return;
                }
            }
        }
        self.add_edge(l_top, l_bot, 1.0);
        let (mut cursor, mut cov) = (0usize, 0.0f32);
        if self.lo <= self.hi && ra > 0.0 {
            let next_lo = (ra.floor() as usize).min(self.grid_w);
            if next_lo > self.hi.saturating_add(span_flush_gap) {
                self.flush_alpha(dst, &mut cursor, &mut cov, crisp, false);
            }
        }
        self.add_edge(r_top, r_bot, -1.0);
        self.flush_alpha(dst, &mut cursor, &mut cov, crisp, false);
        if cursor < w {
            dst[cursor..].fill(cov_to_u8(cov, crisp, false));
        }
    }

    /// Rasterizes consecutive alpha rows starting at `row` while the same two opposite-winding,
    /// non-crossing edges span each full row and no new edge enters from `bucket_heads`.
    ///
    /// Returns the first row not consumed (equal to `row` if the edges cross inside `row`, or `h`
    /// if the output buffer ends early).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn rasterize_two_edge_run(
        &mut self,
        (i0, e0): (u32, super::scan::ClipEdge),
        (i1, e1): (u32, super::scan::ClipEdge),
        min_by: f32,
        mut row: usize,
        h: usize,
        bucket_heads: &[u32],
        active: &mut [u32],
        buffer: &mut [u8],
        out_stride: usize,
        row_bytes: usize,
        crisp: bool,
        span_flush_gap: usize,
    ) -> usize {
        let row_f = row as f32;
        let row1_f = (row + 1) as f32;
        let (x0, x1) = (e0.x_at(row_f), e1.x_at(row_f));
        let (b0, b1) = (e0.x_at(row1_f), e1.x_at(row1_f));
        let (il, el, ir, er, mut l_top, mut l_bot, mut r_top, mut r_bot) =
            if x0 < x1 || (x0 == x1 && b0 <= b1) {
                (i0, e0, i1, e1, x0, b0, x1, b1)
            } else {
                (i1, e1, i0, e0, x1, b1, x0, b0)
            };
        if l_top > r_top || l_bot > r_bot {
            return row;
        }
        let by_end = (min_by.floor() as usize).min(h);
        loop {
            let Some(dst) = row
                .checked_mul(out_stride)
                .and_then(|s| s.checked_add(row_bytes).map(|e| s..e))
                .and_then(|range| buffer.get_mut(range))
            else {
                return h;
            };
            self.write_pair_alpha(dst, l_top, l_bot, r_top, r_bot, crisp, span_flush_gap);
            row += 1;
            if row >= by_end || bucket_heads[row] != u32::MAX {
                break;
            }
            let next_y = (row + 1) as f32;
            if next_y > min_by {
                break;
            }
            l_top = l_bot;
            r_top = r_bot;
            l_bot = el.x_at(next_y);
            r_bot = er.x_at(next_y);
            if l_bot > r_bot {
                break;
            }
        }
        active[0] = il;
        active[1] = ir;
        row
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

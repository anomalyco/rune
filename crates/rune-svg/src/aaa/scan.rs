//! Exact analytic winding scan-conversion and 5-tap LCD FIR subpixel filtering
//! for [`super::Mask`].

use rune_core::sort::{f32_sort_key, small_sort_unstable_by};

use crate::geom::{Fill, Format, Origin, Placement};
/// Cap on distinct Y-crossing events per pixel row to bound pathological self-intersections.
const MAX_ROW_Y_EVENTS: usize = 64;
/// Cap on backward active-edge crossing probes per x-group to bound worst-case `O(n^2)` scans.
const MAX_ROW_CROSSING_PROBES: usize = 4_096;
/// Inline capacity for unmatched interior edge-endpoint Y heights while splitting a row into
/// winding-independent x-groups. Overflowing keeps the remainder of the row in one group.
const MAX_OPEN_Y: usize = 32;
/// Uniform sub-row count used when a single overlapping x-group has too many edges and Y slabs
/// to resolve every slab analytically. Power of two so `1 / N` is exact in `f32`.
const DENSE_GROUP_SLABS: usize = 16;
/// Product `edges * slabs` above which a group with more than [`DENSE_GROUP_SLABS`] slabs falls
/// back to [`DENSE_GROUP_SLABS`] uniform sub-rows, keeping dense rows `O(n log n)`.
const MAX_EXACT_GROUP_WORK: usize = 1_024;
/// Minimum untouched-cell gap before flushing a dirty accumulator span and filling the gap with
/// a constant coverage byte. Must exceed the 5-tap subpixel FIR width (4) so adjacent subpixel
/// flushes never overlap.
const SPAN_FLUSH_GAP: usize = 8;
/// Maximum scanline accumulator / subpixel coverage length kept inline on the stack before
/// spilling to [`ScanScratch::row_accum`] / [`ScanScratch::row_cov`].
pub(super) const STACK_ROW_ACCUM: usize = 256;

pub(super) struct RenderPlan {
    pub(super) placement: Placement,
    pub(super) format: Format,
    pub(super) origin: Origin,
    pub(super) fill: Fill,
    pub(super) shift_x: f32,
    pub(super) shift_y: f32,
    pub(super) crisp_edges: bool,
    pub(super) embolden_aux: bool,
    pub(super) cell_accumulation: bool,
}

#[derive(Copy, Clone, Debug)]
struct ClipEdge {
    ay: f32,
    by: f32,
    ax: f32,
    dx_dy: f32,
    dir: i8,
}

impl ClipEdge {
    #[inline]
    fn x_at(&self, y: f32) -> f32 {
        self.ax + (y - self.ay) * self.dx_dy
    }
}

#[derive(Copy, Clone, Debug)]
struct RowEdge {
    edge_idx: u32,
    x_min: f32,
    x_max: f32,
}

#[derive(Copy, Clone, Debug)]
struct SlabEdge {
    x_top: f32,
    x_bot: f32,
    x_mid: f32,
    dir: i8,
}

/// Reusable scanline buffers kept inside [`super::Scratch`].
#[derive(Default, Debug)]
pub(super) struct ScanScratch {
    edges: Vec<ClipEdge>,
    bucket_heads: Vec<u32>,
    edge_next: Vec<u32>,
    active: Vec<u32>,
    row_edges: Vec<RowEdge>,
    slab_ys: Vec<f32>,
    slab_edges: Vec<SlabEdge>,
    row_accum: Vec<f32>,
    row_cov: Vec<f32>,
}

impl ScanScratch {
    pub(super) fn clear(&mut self) {
        self.edges.clear();
        self.bucket_heads.clear();
        self.edge_next.clear();
        self.active.clear();
        self.row_edges.clear();
        self.slab_ys.clear();
        self.slab_edges.clear();
        self.row_accum.clear();
        self.row_cov.clear();
    }

    pub(super) fn heap_bytes(&self) -> usize {
        use std::mem::size_of;
        [
            (self.edges.capacity(), size_of::<ClipEdge>()),
            (self.bucket_heads.capacity(), size_of::<u32>()),
            (self.edge_next.capacity(), size_of::<u32>()),
            (self.active.capacity(), size_of::<u32>()),
            (self.row_edges.capacity(), size_of::<RowEdge>()),
            (self.slab_ys.capacity(), size_of::<f32>()),
            (self.slab_edges.capacity(), size_of::<SlabEdge>()),
            (self.row_accum.capacity(), size_of::<f32>()),
            (self.row_cov.capacity(), size_of::<f32>()),
        ]
        .into_iter()
        .fold(0usize, |acc, (cap, sz)| acc.saturating_add(cap.saturating_mul(sz)))
    }
}

pub(super) fn clear_surface(
    buffer: &mut [u8],
    w: u32,
    h: u32,
    channels: usize,
    pitch: Option<usize>,
) {
    let Some(row_bytes) = (w as usize).checked_mul(channels) else {
        return;
    };
    let stride = pitch.unwrap_or(row_bytes).max(row_bytes);
    for row in 0..h as usize {
        let Some(start) = row.checked_mul(stride) else {
            break;
        };
        let Some(end) = start.checked_add(row_bytes) else {
            break;
        };
        let Some(dst) = buffer.get_mut(start..end) else {
            break;
        };
        dst.fill(0);
    }
}

#[inline]
fn cov_to_u8(cov: f32, crisp: bool, abs_cov: bool) -> u8 {
    let a = if abs_cov { cov.abs().min(1.0) } else { cov.clamp(0.0, 1.0) };
    if crisp { if a >= 0.5 { 255 } else { 0 } } else { (a * 255.0 + 0.5) as u8 }
}

#[inline]
fn fir_const_u8(cov: f32, crisp: bool) -> u8 {
    let c = cov.clamp(0.0, 1.0);
    cov_to_u8((c + 4.0 * c + 6.0 * c + 4.0 * c + c) * (1.0 / 16.0), crisp, false)
}

/// Zero-outside-dirty-range row delta accumulator (`buf.len() == grid_w + 1`).
struct RowAccum<'a> {
    buf: &'a mut [f32],
    grid_w: usize,
    lo: usize,
    hi: usize,
}

impl<'a> RowAccum<'a> {
    #[inline]
    fn new(buf: &'a mut [f32], grid_w: usize) -> Self {
        Self { buf, grid_w, lo: usize::MAX, hi: 0 }
    }

    #[inline]
    fn add_edge(&mut self, x_top: f32, x_bot: f32, sdy: f32) {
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

    fn flush_alpha(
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

    fn flush_subpixel(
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

#[inline]
fn fill_inside(fill: Fill, winding: i32) -> bool {
    match fill {
        Fill::NonZero => winding != 0,
        Fill::EvenOdd => (winding & 1) != 0,
    }
}

#[inline]
fn record_open_y(
    open_y: &mut [(u32, i32); MAX_OPEN_Y],
    open_len: &mut usize,
    overflow: &mut bool,
    y: f32,
    delta: i32,
) {
    if *overflow {
        return;
    }
    let bits = y.to_bits();
    for i in 0..*open_len {
        if open_y[i].0 == bits {
            open_y[i].1 += delta;
            if open_y[i].1 == 0 {
                *open_len -= 1;
                open_y[i] = open_y[*open_len];
            }
            return;
        }
    }
    if *open_len < MAX_OPEN_Y {
        open_y[*open_len] = (bits, delta);
        *open_len += 1;
    } else {
        *overflow = true;
    }
}

fn sort_dedup_slab_ys(slab_ys: &mut Vec<f32>, row1_f: f32) {
    small_sort_unstable_by(slab_ys, |&a, &b| f32_sort_key(a) < f32_sort_key(b));
    let mut unique_len = 0usize;
    for i in 0..slab_ys.len() {
        let y = slab_ys[i];
        if unique_len == 0 || y - slab_ys[unique_len - 1] > 1e-5 {
            slab_ys[unique_len] = y;
            unique_len += 1;
        }
    }
    slab_ys.truncate(unique_len);
    if let Some(last) = slab_ys.last_mut() {
        *last = row1_f;
    }
}

#[allow(clippy::too_many_arguments)]
fn rasterize_row_group(
    edges: &[ClipEdge],
    group: &[RowEdge],
    row_f: f32,
    row1_f: f32,
    fill: Fill,
    base_winding: i32,
    is_last_group: bool,
    slab_ys: &mut Vec<f32>,
    slab_edges: &mut Vec<SlabEdge>,
    acc: &mut RowAccum<'_>,
) {
    slab_ys.clear();
    slab_ys.push(row_f);
    slab_ys.push(row1_f);
    for re in group {
        let e = edges[re.edge_idx as usize];
        if e.ay > row_f && e.ay < row1_f {
            slab_ys.push(e.ay);
        }
        if e.by > row_f && e.by < row1_f {
            slab_ys.push(e.by);
        }
    }
    if slab_ys.len() > 2 {
        sort_dedup_slab_ys(slab_ys, row1_f);
    }

    let is_dense = |ys_len: usize| {
        ys_len > DENSE_GROUP_SLABS + 1
            && group.len().saturating_mul(ys_len - 1) > MAX_EXACT_GROUP_WORK
    };
    let mut use_uniform = is_dense(slab_ys.len());

    if !use_uniform {
        let mut max_x_max = f32::NEG_INFINITY;
        let mut crossing_events = 0usize;
        let mut probes = 0usize;
        for j in 0..group.len() {
            if crossing_events >= MAX_ROW_Y_EVENTS || probes >= MAX_ROW_CROSSING_PROBES {
                break;
            }
            let rj = group[j];
            if rj.x_min < max_x_max {
                let ej = edges[rj.edge_idx as usize];
                for i in (0..j).rev() {
                    if probes >= MAX_ROW_CROSSING_PROBES {
                        break;
                    }
                    probes += 1;
                    let ri = group[i];
                    if ri.x_max <= rj.x_min {
                        continue;
                    }
                    let ei = edges[ri.edge_idx as usize];
                    let y_lo = ei.ay.max(ej.ay).max(row_f);
                    let y_hi = ei.by.min(ej.by).min(row1_f);
                    if y_hi <= y_lo {
                        continue;
                    }
                    let d_lo = ej.x_at(y_lo) - ei.x_at(y_lo);
                    let d_hi = ej.x_at(y_hi) - ei.x_at(y_hi);
                    if (d_lo < 0.0 && d_hi > 0.0) || (d_lo > 0.0 && d_hi < 0.0) {
                        let y_x = y_lo + (d_lo / (d_lo - d_hi)) * (y_hi - y_lo);
                        if y_x > y_lo && y_x < y_hi {
                            slab_ys.push(y_x);
                            crossing_events += 1;
                            if crossing_events >= MAX_ROW_Y_EVENTS {
                                break;
                            }
                        }
                    }
                }
            }
            max_x_max = max_x_max.max(rj.x_max);
        }
        if crossing_events > 0 {
            sort_dedup_slab_ys(slab_ys, row1_f);
            use_uniform = is_dense(slab_ys.len());
        }
    }

    if use_uniform {
        slab_ys.clear();
        let step = 1.0 / DENSE_GROUP_SLABS as f32;
        for i in 0..DENSE_GROUP_SLABS {
            slab_ys.push(row_f + i as f32 * step);
        }
        slab_ys.push(row1_f);
    }

    let base_inside = fill_inside(fill, base_winding);
    for s in 0..slab_ys.len().saturating_sub(1) {
        let ya = slab_ys[s];
        let yb = slab_ys[s + 1];
        let dy = yb - ya;
        if dy <= 1e-6 {
            continue;
        }
        let ym = 0.5 * (ya + yb);
        slab_edges.clear();
        for re in group {
            let e = edges[re.edge_idx as usize];
            if e.ay <= ym && e.by > ym {
                let x_top = e.x_at(ya.max(e.ay));
                let x_bot = e.x_at(yb.min(e.by));
                let x_mid = if use_uniform { e.x_at(ym) } else { 0.5 * (x_top + x_bot) };
                slab_edges.push(SlabEdge { x_top, x_bot, x_mid, dir: e.dir });
            }
        }
        if slab_edges.is_empty() {
            continue;
        }
        small_sort_unstable_by(slab_edges, |a, b| {
            (f32_sort_key(a.x_mid), f32_sort_key(a.x_top))
                < (f32_sort_key(b.x_mid), f32_sort_key(b.x_top))
        });

        let mut winding = base_winding;
        let mut inside = base_inside;
        let mut has_left = false;
        let mut left_top = 0.0f32;
        let mut left_bot = 0.0f32;
        for se in slab_edges.iter() {
            winding += i32::from(se.dir);
            let now_inside = fill_inside(fill, winding);
            if !inside && now_inside {
                inside = true;
                has_left = true;
                left_top = se.x_top;
                left_bot = se.x_bot;
            } else if inside && !now_inside {
                inside = false;
                if has_left {
                    acc.add_edge(left_top, left_bot, dy);
                    has_left = false;
                }
                acc.add_edge(se.x_top, se.x_bot, -dy);
            }
        }
        if has_left && !is_last_group {
            acc.add_edge(left_top, left_bot, dy);
        }
    }
}

pub(super) fn rasterize_segments(
    segments: &[[f32; 4]],
    plan: &RenderPlan,
    scan: &mut ScanScratch,
    buffer: &mut [u8],
    pitch: Option<usize>,
) {
    let w = plan.placement.width as usize;
    let h = plan.placement.height as usize;
    if w == 0 || h == 0 {
        return;
    }
    let channels = plan.format.channels();
    let Some(row_bytes) = w.checked_mul(channels) else {
        return;
    };
    let subpixel = plan.format == Format::Subpixel;
    let x_pad = if subpixel { 2usize } else { 0usize };
    let Some(padded_grid_w) = row_bytes.checked_add(x_pad * 2) else {
        return;
    };
    let Some(accum_len) = padded_grid_w.checked_add(1) else {
        return;
    };
    let out_stride = pitch.unwrap_or(row_bytes).max(row_bytes);
    let x_scale = channels as f32;
    let x_pad_f = x_pad as f32;
    let y_flip = plan.origin == Origin::BottomLeft;
    let h_f = h as f32;

    scan.edges.clear();
    scan.edge_next.clear();
    scan.bucket_heads.clear();
    scan.bucket_heads.resize(h, u32::MAX);
    scan.active.clear();
    let mut accum_stack = [0.0f32; STACK_ROW_ACCUM];
    let accum_buf: &mut [f32] = if accum_len <= STACK_ROW_ACCUM {
        &mut accum_stack[..accum_len]
    } else {
        if scan.row_accum.len() < accum_len {
            scan.row_accum.resize(accum_len, 0.0);
        }
        let slice = &mut scan.row_accum[..accum_len];
        slice.fill(0.0);
        slice
    };
    let mut acc = RowAccum::new(accum_buf, padded_grid_w);
    let mut cov_stack = [0.0f32; STACK_ROW_ACCUM];
    let row_cov: &mut [f32] = if !subpixel {
        &mut []
    } else if padded_grid_w <= STACK_ROW_ACCUM {
        &mut cov_stack[..padded_grid_w]
    } else {
        if scan.row_cov.len() < padded_grid_w {
            scan.row_cov.resize(padded_grid_w, 0.0);
        }
        &mut scan.row_cov[..padded_grid_w]
    };

    for &[sx0, sy0, sx1, sy1] in segments {
        let x0 = (sx0 + plan.shift_x) * x_scale + x_pad_f;
        let x1 = (sx1 + plan.shift_x) * x_scale + x_pad_f;
        let (y0, y1) = if y_flip {
            (plan.shift_y - sy0, plan.shift_y - sy1)
        } else {
            (sy0 + plan.shift_y, sy1 + plan.shift_y)
        };
        if y0 == y1 {
            continue;
        }
        let (mut ax, mut ay, mut bx, mut by, dir) = if y0 < y1 {
            (x0, y0, x1, y1, 1i8)
        } else {
            (x1, y1, x0, y0, -1i8)
        };
        if by <= 0.0 || ay >= h_f {
            continue;
        }
        let dx_dy = (f64::from(bx) - f64::from(ax)) / (f64::from(by) - f64::from(ay));
        if ay < 0.0 {
            ax = (f64::from(ax) + (0.0 - f64::from(ay)) * dx_dy) as f32;
            ay = 0.0;
        }
        if by > h_f {
            bx = (f64::from(ax) + (f64::from(h_f) - f64::from(ay)) * dx_dy) as f32;
            by = h_f;
        }
        let dx_dy_f32 = dx_dy as f32;
        if !(ax.is_finite() && bx.is_finite() && dx_dy_f32.is_finite() && by > ay) {
            continue;
        }
        let row_start = (ay.floor() as usize).min(h - 1);
        let idx = scan.edges.len() as u32;
        scan.edges.push(ClipEdge {
            ay,
            by,
            ax,
            dx_dy: dx_dy_f32,
            dir,
        });
        scan.edge_next.push(scan.bucket_heads[row_start]);
        scan.bucket_heads[row_start] = idx;
    }

    for row in 0..h {
        let Some(start) = row.checked_mul(out_stride) else {
            break;
        };
        let Some(end) = start.checked_add(row_bytes) else {
            break;
        };
        let Some(dst) = buffer.get_mut(start..end) else {
            break;
        };
        let row_f = row as f32;
        let row1_f = (row + 1) as f32;

        scan.active.retain(|&idx| scan.edges[idx as usize].by > row_f);
        let mut head = scan.bucket_heads[row];
        while head != u32::MAX {
            scan.active.push(head);
            head = scan.edge_next[head as usize];
        }
        if scan.active.is_empty() {
            dst.fill(0);
            continue;
        }

        if plan.cell_accumulation && !subpixel {
            for &idx in &scan.active {
                let e = scan.edges[idx as usize];
                let ry0 = e.ay.max(row_f);
                let ry1 = e.by.min(row1_f);
                let dy = ry1 - ry0;
                if dy > 0.0 {
                    acc.add_edge(e.x_at(ry0), e.x_at(ry1), f32::from(e.dir) * dy);
                }
            }
            let (mut cursor, mut cov) = (0usize, 0.0f32);
            acc.flush_alpha(dst, &mut cursor, &mut cov, plan.crisp_edges, true);
            if cursor < row_bytes {
                dst[cursor..].fill(cov_to_u8(cov, plan.crisp_edges, true));
            }
            continue;
        }

        scan.row_edges.clear();
        let mut row_top_winding: i32 = 0;
        let mut row_bot_winding: i32 = 0;
        for &idx in &scan.active {
            let e = scan.edges[idx as usize];
            let ry0 = e.ay.max(row_f);
            let ry1 = e.by.min(row1_f);
            if ry1 <= ry0 {
                continue;
            }
            if e.ay <= row_f {
                row_top_winding += i32::from(e.dir);
            }
            if e.by >= row1_f {
                row_bot_winding += i32::from(e.dir);
            }
            let xa = e.x_at(ry0);
            let xb = e.x_at(ry1);
            let (x_min, x_max) = if xa <= xb { (xa, xb) } else { (xb, xa) };
            scan.row_edges.push(RowEdge {
                edge_idx: idx,
                x_min,
                x_max,
            });
        }
        small_sort_unstable_by(&mut scan.row_edges, |a, b| {
            (f32_sort_key(a.x_min), f32_sort_key(a.x_max))
                < (f32_sort_key(b.x_min), f32_sort_key(b.x_max))
        });

        // Split the row into x-disjoint groups whose net winding is constant across `[row_f,
        // row1_f]` so interior edge endpoints and crossings only slice their own group, flushing
        // dirty accumulator spans across wide gaps with a constant fill.
        let grid_w_f = padded_grid_w as f32;
        let row_balanced = row_top_winding == 0 && row_bot_winding == 0;
        let n_edges = scan.row_edges.len();
        let (mut base_winding, mut g_start) = (0i32, 0usize);
        let (mut cursor, mut cov) = (0usize, 0.0f32);
        while g_start < n_edges {
            let g_x_min = scan.row_edges[g_start].x_min;
            if g_x_min >= grid_w_f {
                break;
            }
            if acc.lo <= acc.hi && g_x_min > 0.0 {
                let next_lo = (g_x_min.floor() as usize).min(padded_grid_w);
                if next_lo > acc.hi.saturating_add(SPAN_FLUSH_GAP) {
                    if subpixel {
                        acc.flush_subpixel(dst, row_cov, &mut cursor, &mut cov, plan.crisp_edges);
                    } else {
                        acc.flush_alpha(dst, &mut cursor, &mut cov, plan.crisp_edges, false);
                    }
                }
            }
            let mut g_end = g_start;
            let mut group_top_delta: i32 = 0;
            if !row_balanced {
                g_end = n_edges;
            } else {
                let mut group_x_max = f32::NEG_INFINITY;
                let mut open_y = [(0u32, 0i32); MAX_OPEN_Y];
                let mut open_len = 0usize;
                let mut open_overflow = false;
                while g_end < n_edges {
                    let re = scan.row_edges[g_end];
                    if g_end > g_start && re.x_min > group_x_max && open_len == 0 {
                        break;
                    }
                    let e = scan.edges[re.edge_idx as usize];
                    let dir = i32::from(e.dir);
                    if e.ay <= row_f {
                        group_top_delta += dir;
                    } else {
                        record_open_y(&mut open_y, &mut open_len, &mut open_overflow, e.ay, dir);
                    }
                    if e.by < row1_f {
                        record_open_y(&mut open_y, &mut open_len, &mut open_overflow, e.by, -dir);
                    }
                    group_x_max = group_x_max.max(re.x_max);
                    g_end += 1;
                    if open_overflow {
                        g_end = n_edges;
                        break;
                    }
                }
            }

            let is_last_group = g_end == n_edges;
            let group = &scan.row_edges[g_start..g_end];
            if group.len() == 1 {
                let e = scan.edges[group[0].edge_idx as usize];
                if e.ay <= row_f && e.by >= row1_f {
                    let was_inside = fill_inside(plan.fill, base_winding);
                    let next_winding = base_winding + i32::from(e.dir);
                    let now_inside = fill_inside(plan.fill, next_winding);
                    if was_inside != now_inside && (!now_inside || !is_last_group) {
                        let sdy = if now_inside { 1.0 } else { -1.0 };
                        acc.add_edge(e.x_at(row_f), e.x_at(row1_f), sdy);
                    }
                    base_winding = next_winding;
                    g_start = g_end;
                    continue;
                }
            }

            rasterize_row_group(
                &scan.edges,
                group,
                row_f,
                row1_f,
                plan.fill,
                base_winding,
                is_last_group,
                &mut scan.slab_ys,
                &mut scan.slab_edges,
                &mut acc,
            );
            base_winding += group_top_delta;
            g_start = g_end;
        }

        if subpixel {
            acc.flush_subpixel(dst, row_cov, &mut cursor, &mut cov, plan.crisp_edges);
            if cursor < row_bytes {
                dst[cursor..].fill(fir_const_u8(cov, plan.crisp_edges));
            }
        } else {
            acc.flush_alpha(dst, &mut cursor, &mut cov, plan.crisp_edges, false);
            if cursor < row_bytes {
                dst[cursor..].fill(cov_to_u8(cov, plan.crisp_edges, false));
            }
        }
    }
}
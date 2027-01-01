//! Exact analytic winding scan-conversion and 5-tap LCD FIR subpixel filtering
//! for [`super::Mask`].

use rune_core::sort::{f32_sort_key, small_sort_unstable_by};

use super::accum::{RowAccum, cov_to_u8, fir_const_u8};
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
/// Smaller inline row accumulator for narrow masks so tiny strokes avoid zeroing a full 1 KiB.
const SMALL_ROW_ACCUM: usize = 32;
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
pub(super) struct ClipEdge {
    ay: f32,
    by: f32,
    ax: f32,
    dx_dy: f32,
    dir: i8,
}

impl ClipEdge {
    #[inline]
    pub(super) fn x_at(&self, y: f32) -> f32 {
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
    new_edges: Vec<RowEdge>,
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
        self.new_edges.clear();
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
            (self.new_edges.capacity(), size_of::<RowEdge>()),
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
fn row_edge_lt(a: &RowEdge, b: &RowEdge) -> bool {
    let ka = f32_sort_key(a.x_min);
    let kb = f32_sort_key(b.x_min);
    ka < kb || (ka == kb && f32_sort_key(a.x_max) < f32_sort_key(b.x_max))
}

#[inline]
fn slab_edge_lt(a: &SlabEdge, b: &SlabEdge) -> bool {
    let ka = f32_sort_key(a.x_mid);
    let kb = f32_sort_key(b.x_mid);
    ka < kb || (ka == kb && f32_sort_key(a.x_top) < f32_sort_key(b.x_top))
}

/// Insertion sort for small or nearly-sorted slices, falling back to [`small_sort_unstable_by`]
/// once shifts exceed `8 * len` so worst-case work stays `O(n log n)` with minimal code size.
fn nearly_sorted_sort_by<T: Copy>(v: &mut [T], mut lt: impl FnMut(&T, &T) -> bool) {
    let len = v.len();
    if len <= 1 {
        return;
    }
    let budget = len.saturating_mul(8);
    let mut moves = 0usize;
    for i in 1..len {
        if !lt(&v[i], &v[i - 1]) {
            continue;
        }
        let x = v[i];
        let mut j = i;
        loop {
            v[j] = v[j - 1];
            j -= 1;
            if j == 0 || !lt(&x, &v[j - 1]) {
                break;
            }
        }
        v[j] = x;
        moves += i - j;
        if len > 20 && moves > budget {
            small_sort_unstable_by(v, lt);
            return;
        }
    }
}

/// Merges sorted `src` into sorted `dst` in place from the back in `O(dst.len() + src.len())`.
fn merge_sorted_row_edges(dst: &mut Vec<RowEdge>, src: &[RowEdge]) {
    let mut j = src.len();
    if j == 0 {
        return;
    }
    let mut i = dst.len();
    dst.extend_from_slice(src);
    if i == 0 || !row_edge_lt(&src[0], &dst[i - 1]) {
        return;
    }
    let mut out = i + j;
    while j > 0 {
        out -= 1;
        if i > 0 && row_edge_lt(&src[j - 1], &dst[i - 1]) {
            i -= 1;
            dst[out] = dst[i];
        } else {
            j -= 1;
            dst[out] = src[j];
        }
    }
}

#[inline]
fn push_row_edge(
    e: ClipEdge,
    edge_idx: u32,
    row_f: f32,
    row1_f: f32,
    row_top_winding: &mut i32,
    row_bot_winding: &mut i32,
    out: &mut Vec<RowEdge>,
) {
    let ry0 = e.ay.max(row_f);
    let ry1 = e.by.min(row1_f);
    if ry1 <= ry0 {
        return;
    }
    if e.ay <= row_f {
        *row_top_winding += i32::from(e.dir);
    }
    if e.by >= row1_f {
        *row_bot_winding += i32::from(e.dir);
    }
    let xa = e.x_at(ry0);
    let xb = e.x_at(ry1);
    let (x_min, x_max) = if xa <= xb { (xa, xb) } else { (xb, xa) };
    out.push(RowEdge { edge_idx, x_min, x_max });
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
    nearly_sorted_sort_by(slab_ys, |&a, &b| f32_sort_key(a) < f32_sort_key(b));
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
        nearly_sorted_sort_by(slab_edges, slab_edge_lt);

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
    let mut accum_small;
    let mut accum_stack;
    let accum_buf: &mut [f32] = if accum_len <= SMALL_ROW_ACCUM {
        accum_small = [0.0f32; SMALL_ROW_ACCUM];
        &mut accum_small[..accum_len]
    } else if accum_len <= STACK_ROW_ACCUM {
        accum_stack = [0.0f32; STACK_ROW_ACCUM];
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
    let mut cov_stack;
    let row_cov: &mut [f32] = if !subpixel {
        &mut []
    } else if padded_grid_w <= STACK_ROW_ACCUM {
        cov_stack = [0.0f32; STACK_ROW_ACCUM];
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

    let mut open_y = [(0u32, 0i32); MAX_OPEN_Y];
    let mut next_row = 0usize;
    while next_row < h {
        let row = next_row;
        let row_f = row as f32;
        let row1_f = (row + 1) as f32;
        let mut head = scan.bucket_heads[row];
        if !subpixel && head == u32::MAX && scan.active.len() == 2 {
            let (i0, i1) = (scan.active[0], scan.active[1]);
            let (e0, e1) = (scan.edges[i0 as usize], scan.edges[i1 as usize]);
            let min_by = e0.by.min(e1.by);
            if e0.dir != e1.dir && e0.ay <= row_f && e1.ay <= row_f && min_by >= row1_f {
                let after = acc.rasterize_two_edge_run(
                    (i0, e0),
                    (i1, e1),
                    min_by,
                    row,
                    h,
                    &scan.bucket_heads,
                    &mut scan.active,
                    buffer,
                    out_stride,
                    row_bytes,
                    plan.crisp_edges,
                    SPAN_FLUSH_GAP,
                );
                if after > row {
                    next_row = after;
                    continue;
                }
            }
        }
        next_row = row + 1;
        let Some(start) = row.checked_mul(out_stride) else {
            break;
        };
        let Some(end) = start.checked_add(row_bytes) else {
            break;
        };
        let Some(dst) = buffer.get_mut(start..end) else {
            break;
        };
        if plan.cell_accumulation && !subpixel {
            scan.active.retain(|&idx| scan.edges[idx as usize].by > row_f);
            while head != u32::MAX {
                scan.active.push(head);
                head = scan.edge_next[head as usize];
            }
            if scan.active.is_empty() {
                dst.fill(0);
                continue;
            }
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

        if scan.active.is_empty() && head == u32::MAX {
            dst.fill(0);
            continue;
        }

        // Surviving edges stay nearly sorted from the previous row; sort newly entering edges
        // separately and merge them in so bursts of new edges (such as round joins) do not force
        // a full re-sort of the active list.
        scan.row_edges.clear();
        let mut row_top_winding: i32 = 0;
        let mut row_bot_winding: i32 = 0;
        for &idx in &scan.active {
            let e = scan.edges[idx as usize];
            if e.by <= row_f {
                continue;
            }
            push_row_edge(
                e,
                idx,
                row_f,
                row1_f,
                &mut row_top_winding,
                &mut row_bot_winding,
                &mut scan.row_edges,
            );
        }
        nearly_sorted_sort_by(&mut scan.row_edges, row_edge_lt);

        if head != u32::MAX {
            scan.new_edges.clear();
            while head != u32::MAX {
                let e = scan.edges[head as usize];
                push_row_edge(
                    e,
                    head,
                    row_f,
                    row1_f,
                    &mut row_top_winding,
                    &mut row_bot_winding,
                    &mut scan.new_edges,
                );
                head = scan.edge_next[head as usize];
            }
            if !scan.new_edges.is_empty() {
                nearly_sorted_sort_by(&mut scan.new_edges, row_edge_lt);
                merge_sorted_row_edges(&mut scan.row_edges, &scan.new_edges);
            }
        }

        scan.active.clear();
        if scan.row_edges.is_empty() {
            dst.fill(0);
            continue;
        }
        if row + 1 < h {
            let edges = &scan.edges;
            scan.active.extend(
                scan.row_edges
                    .iter()
                    .map(|re| re.edge_idx)
                    .filter(|&idx| edges[idx as usize].by > row1_f),
            );
        }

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
//! Non-zero-winding overlap resolution for macOS font smoothing.
//!
//! Variable fonts and multi-part glyphs can overlap in the same winding direction (`|w| > 1`,
//! including self-overlapping single contours such as `e`), overlap in opposite directions (`+`
//! and `-` filled regions), or leave counters collapsed to zero area. CoreText still dilates each
//! contour by its own direction (so reversed parts grow thinner), so callers drop collapsed
//! contours before dilation to avoid phantom slivers and build the non-zero-winding union after
//! dilation, hinting, and flattening so signed per-pixel coverage neither cancels along `+`/`-`
//! seams nor double-counts shared stroke regions.
//!
//! Ordinary non-overlapping glyphs (all filled regions at winding `+1` or all at `-1`, with no
//! collapsed contours) are left completely untouched so their curves and masks stay bit-exact.

use std::ops::Range;

use super::{Cmd, Path, Point, SmoothingScratch, curve_area, flatten, lerp};

#[path = "overlap_touch.rs"]
mod touch;

/// Threshold on `2 * signed_area` (device px^2) below which a contour is treated as zero-area.
const AREA_EPS: f64 = 1e-9;
/// Vertical tolerance (device px) for deduplicating slab boundaries.
const Y_EPS: f64 = 1e-6;
/// Horizontal tolerance (device px) for grouping coincident edges and clustering slab endpoints.
const X_EPS: f64 = 1e-5;
/// Minimum horizontal span width (device px) counted as a genuine filled winding region.
const SPAN_EPS: f64 = 1e-4;
/// Maximum perpendicular deviation (device px) when merging consecutive collinear loop edges.
const COLLINEAR_EPS: f64 = 1e-6;
/// Hard cap on flattened non-horizontal segments resolved into a union.
const MAX_UNION_SEGMENTS: usize = 4_096;
/// Hard cap on horizontal slab boundaries (including edge-crossing y coordinates).
const MAX_SLABS: usize = 16_384;
/// Hard cap on active-edge pair checks across all slabs.
const MAX_PAIR_CHECKS: usize = 1_000_000;

#[derive(Clone, Copy)]
struct Seg {
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
    /// `+1` when the original directed edge ran upward (`y` increasing), `-1` when downward.
    dir: i8,
    contour: u32,
}

impl Seg {
    #[inline]
    fn x_at(self, y: f64) -> f64 {
        let dy = self.y1 - self.y0;
        if dy <= 0.0 {
            return self.x0;
        }
        let t = ((y - self.y0) / dy).clamp(0.0, 1.0);
        (self.x1 - self.x0).mul_add(t, self.x0)
    }
}

#[derive(Clone, Copy)]
struct Trap {
    lx0: f64,
    rx0: f64,
    lx1: f64,
    rx1: f64,
}

#[derive(Clone, Copy, Default)]
struct ContourStats {
    area2: f64,
    min_x: f64,
    max_x: f64,
    min_y: f64,
    max_y: f64,
    seg_count: usize,
    has_seg: bool,
    has_curve: bool,
    finite: bool,
}

impl ContourStats {
    fn new(p: Point) -> Self {
        Self {
            area2: 0.0,
            min_x: p[0],
            max_x: p[0],
            min_y: p[1],
            max_y: p[1],
            seg_count: 0,
            has_seg: false,
            has_curve: false,
            finite: p[0].is_finite() && p[1].is_finite(),
        }
    }

    #[inline]
    fn include(&mut self, p: Point) {
        self.finite &= p[0].is_finite() && p[1].is_finite();
        self.min_x = self.min_x.min(p[0]);
        self.max_x = self.max_x.max(p[0]);
        self.min_y = self.min_y.min(p[1]);
        self.max_y = self.max_y.max(p[1]);
    }
}

fn for_each_contour(path: &[Cmd], mut f: impl FnMut(Range<usize>, ContourStats)) {
    let mut start_idx = 0usize;
    let mut first = [0.0; 2];
    let mut prev = [0.0; 2];
    let mut stats = ContourStats { finite: true, ..ContourStats::default() };
    let mut open = false;

    for (i, &c) in path.iter().enumerate() {
        match c {
            Cmd::Move(p) => {
                if open {
                    stats.area2 += prev[0] * first[1] - first[0] * prev[1];
                    f(start_idx..i, stats);
                }
                start_idx = i;
                first = p;
                prev = p;
                stats = ContourStats::new(p);
                open = true;
            }
            Cmd::Line(p) => {
                if !open {
                    start_idx = i;
                    stats = ContourStats::new(prev);
                    open = true;
                }
                stats.include(p);
                stats.area2 += prev[0] * p[1] - p[0] * prev[1];
                stats.seg_count += 1;
                stats.has_seg = true;
                prev = p;
            }
            Cmd::Quad(q, p) => {
                if !open {
                    start_idx = i;
                    stats = ContourStats::new(prev);
                    open = true;
                }
                stats.include(q);
                stats.include(p);
                stats.area2 += curve_area([prev, lerp(prev, q, 2.0 / 3.0), lerp(p, q, 2.0 / 3.0), p]);
                stats.seg_count += 1;
                stats.has_seg = true;
                stats.has_curve = true;
                prev = p;
            }
            Cmd::Cubic(a, b, p) => {
                if !open {
                    start_idx = i;
                    stats = ContourStats::new(prev);
                    open = true;
                }
                stats.include(a);
                stats.include(b);
                stats.include(p);
                stats.area2 += curve_area([prev, a, b, p]);
                stats.seg_count += 1;
                stats.has_seg = true;
                stats.has_curve = true;
                prev = p;
            }
            Cmd::Close => {
                if open {
                    stats.area2 += prev[0] * first[1] - first[0] * prev[1];
                    f(start_idx..i + 1, stats);
                    open = false;
                }
                prev = first;
            }
        }
    }
    if open {
        stats.area2 += prev[0] * first[1] - first[0] * prev[1];
        f(start_idx..path.len(), stats);
    }
}

#[derive(Clone, Copy, Default)]
struct WindingScan {
    pos: bool,
    neg: bool,
    multi: bool,
    shared: f64,
}

impl WindingScan {
    #[inline]
    fn needs_union(self) -> bool {
        (self.pos && self.neg) || self.multi
    }

    #[inline]
    fn any(self) -> bool {
        self.pos || self.neg
    }

    #[inline]
    fn merge(&mut self, other: Self) {
        self.pos |= other.pos;
        self.neg |= other.neg;
        self.multi |= other.multi;
        self.shared = self.shared.max(other.shared);
    }
}

/// Drops collapsed zero-area contours and, when `unite` is `true`, replaces overlapping
/// (`|w| > 1`) or mixed-winding contours in `scratch.path_a` with their non-zero-winding union.
///
/// When `unite` is `false`, this only drops collapsed contours and returns `false` if the outline
/// overlaps, shares an edge across distinct contours, or has mixed winding (or exceeds a
/// complexity cap), leaving contour directions intact
/// for dilation. When `unite` is `true`, returns `true` when the resulting outline is safe for
/// signed `cell_accumulation(true)` rasterization, or `false` if it could not be resolved within
/// the complexity caps (callers should then rasterize with `cell_accumulation(false)`).
pub(super) fn resolve_into(scratch: &mut SmoothingScratch, unite: bool) -> bool {
    if scratch.path_a.is_empty() {
        return true;
    }
    let (mut has_zero, mut has_curve, mut all_finite) = (false, false, true);
    let (mut contours, mut total_segs) = (0usize, 0usize);
    for_each_contour(&scratch.path_a, |_, s| {
        all_finite &= s.finite && s.area2.is_finite();
        if !s.has_seg {
            return;
        }
        contours += 1;
        total_segs += s.seg_count;
        has_curve |= s.has_curve;
        has_zero |= s.area2.abs() <= AREA_EPS;
    });
    if !all_finite || contours == 0 {
        return true;
    }
    // A single non-degenerate straight-line triangle (<= 2 explicit edges + close) cannot overlap.
    if !has_zero && !has_curve && contours == 1 && total_segs <= 2 {
        return true;
    }

    let mut segs = if has_curve {
        flatten::flatten_into(&scratch.path_a, &mut scratch.path_b);
        if scratch.path_b.is_empty() {
            return true;
        }
        extract_segs(&scratch.path_b)
    } else {
        extract_segs(&scratch.path_a)
    };
    if segs.is_empty() {
        if has_zero {
            drop_collapsed_contours(scratch);
        }
        return true;
    }
    if segs.len() > MAX_UNION_SEGMENTS {
        return false;
    }
    segs.sort_unstable_by(|a, b| a.y0.total_cmp(&b.y0));

    let mut ys = collect_endpoint_ys(&segs);
    if ys.len() < 2 {
        if has_zero {
            drop_collapsed_contours(scratch);
        }
        return true;
    }
    if ys.len() > MAX_SLABS {
        return false;
    }

    let mut extra_ys = Vec::new();
    let Some(mut scan) = scan_slabs(&segs, &ys, Some(&mut extra_ys), !unite) else {
        return false;
    };
    if !extra_ys.is_empty() && (unite || !scan.needs_union()) {
        ys.extend_from_slice(&extra_ys);
        sort_dedup_ys(&mut ys);
        if ys.len() > MAX_SLABS {
            return false;
        }
        if !scan.needs_union() {
            let Some(more) = scan_slabs(&segs, &ys, None, true) else {
                return false;
            };
            scan.merge(more);
        }
    }

    if !scan.needs_union() {
        let flat = if has_curve { &scratch.path_b } else { &scratch.path_a };
        let touching = !unite && contours > 1 && (scan.shared >= touch::SHARED_MIN || touch::shares_level_edge(flat));
        let before = scratch.path_a.len();
        if has_zero {
            drop_collapsed_contours(scratch);
        }
        if touching {
            // A dropped zero-area contour may have been the one touching a neighbour.
            return scratch.path_a.len() < before && resolve_into(scratch, false);
        }
        return true;
    }

    if !unite {
        if has_zero {
            drop_collapsed_contours(scratch);
        }
        return false;
    }

    scratch.path_b.clear();
    if build_union(&segs, &ys, &mut scratch.path_b) {
        std::mem::swap(&mut scratch.path_a, &mut scratch.path_b);
        true
    } else {
        false
    }
}

fn extract_segs(flat: &[Cmd]) -> Vec<Seg> {
    let mut segs = Vec::with_capacity(flat.len());
    let (mut first, mut cur, mut open, mut contour) = ([0.0; 2], [0.0; 2], false, 0u32);
    let push = |segs: &mut Vec<Seg>, a: Point, b: Point, contour: u32| {
        if a[1] < b[1] {
            segs.push(Seg { x0: a[0], y0: a[1], x1: b[0], y1: b[1], dir: 1, contour });
        } else if b[1] < a[1] {
            segs.push(Seg { x0: b[0], y0: b[1], x1: a[0], y1: a[1], dir: -1, contour });
        }
    };
    for &c in flat {
        match c {
            Cmd::Move(p) => {
                if open {
                    push(&mut segs, cur, first, contour);
                }
                contour = contour.saturating_add(1);
                (first, cur, open) = (p, p, true);
            }
            Cmd::Line(p) => {
                if open {
                    push(&mut segs, cur, p, contour);
                }
                cur = p;
            }
            Cmd::Close => {
                if open {
                    push(&mut segs, cur, first, contour);
                    open = false;
                }
                cur = first;
            }
            Cmd::Quad(_, p) | Cmd::Cubic(_, _, p) => cur = p,
        }
    }
    if open {
        push(&mut segs, cur, first, contour);
    }
    segs
}

fn sort_dedup_ys(ys: &mut Vec<f64>) {
    ys.sort_unstable_by(f64::total_cmp);
    let mut write = 0usize;
    for read in 0..ys.len() {
        let y = ys[read];
        if write == 0 || y - ys[write - 1] > Y_EPS {
            ys[write] = y;
            write += 1;
        }
    }
    ys.truncate(write);
}

fn collect_endpoint_ys(segs: &[Seg]) -> Vec<f64> {
    let mut ys = Vec::with_capacity(segs.len().saturating_mul(2));
    for s in segs {
        ys.push(s.y0);
        ys.push(s.y1);
    }
    sort_dedup_ys(&mut ys);
    ys
}

/// Sweeps horizontal slabs, reporting positive, negative, and `|w| > 1` filled spans and
/// optionally collecting interior edge-crossing y coordinates into `extra_ys`. Returns `None` if a
/// complexity cap is exceeded.
fn scan_slabs(
    segs: &[Seg],
    ys: &[f64],
    mut extra_ys: Option<&mut Vec<f64>>,
    stop_early: bool,
) -> Option<WindingScan> {
    let mut active: Vec<usize> = Vec::new();
    let mut row: Vec<(f64, f64, f64, i8, u32)> = Vec::new();
    let mut next_seg = 0usize;
    let mut scan = WindingScan::default();
    let mut pair_checks = 0usize;

    for win in ys.windows(2) {
        let (y0, y1) = (win[0], win[1]);
        let ym = 0.5 * (y0 + y1);
        active.retain(|&i| segs[i].y1 > ym);
        while next_seg < segs.len() && segs[next_seg].y0 <= ym {
            if segs[next_seg].y1 > ym {
                active.push(next_seg);
            }
            next_seg += 1;
        }
        if active.is_empty() {
            continue;
        }
        row.clear();
        for &i in &active {
            let s = segs[i];
            row.push((s.x_at(ym), s.x_at(y0), s.x_at(y1), s.dir, s.contour));
        }
        row.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        scan.shared += touch::row_shared_len(&row, y1 - y0);

        let mut w = 0i32;
        let mut idx = 0usize;
        while idx < row.len() {
            let gx = row[idx].0;
            let mut sum = 0i32;
            let mut gx_end = gx;
            while idx < row.len() && row[idx].0 - gx <= X_EPS {
                sum += i32::from(row[idx].3);
                gx_end = row[idx].0;
                idx += 1;
            }
            w += sum;
            if idx < row.len() && row[idx].0 - gx_end > SPAN_EPS {
                scan.pos |= w > 0;
                scan.neg |= w < 0;
                scan.multi |= w.unsigned_abs() > 1;
            }
        }

        if stop_early && scan.needs_union() {
            return Some(scan);
        }
        if let Some(extra) = extra_ys.as_deref_mut() {
            let n = row.len();
            pair_checks = pair_checks.saturating_add(n.saturating_mul(n.saturating_sub(1)) / 2);
            if pair_checks > MAX_PAIR_CHECKS {
                return None;
            }
            for i in 0..n {
                for j in (i + 1)..n {
                    let d0 = row[i].1 - row[j].1;
                    let d1 = row[i].2 - row[j].2;
                    if (d0 < -X_EPS && d1 > X_EPS) || (d0 > X_EPS && d1 < -X_EPS) {
                        let t = d0 / (d0 - d1);
                        let yc = (y1 - y0).mul_add(t, y0);
                        if yc > y0 + Y_EPS && yc < y1 - Y_EPS {
                            if ys.len().saturating_add(extra.len()) >= MAX_SLABS {
                                return None;
                            }
                            extra.push(yc);
                        }
                    }
                }
            }
        }
    }
    Some(scan)
}

fn contour_has_filled_span(contour: &[Cmd], flat: &mut Path) -> bool {
    flatten::flatten_into(contour, flat);
    let mut segs = extract_segs(flat);
    if segs.is_empty() {
        return false;
    }
    if segs.len() > MAX_UNION_SEGMENTS {
        return true;
    }
    segs.sort_unstable_by(|a, b| a.y0.total_cmp(&b.y0));
    let mut ys = collect_endpoint_ys(&segs);
    if ys.len() < 2 {
        return false;
    }
    let mut extra = Vec::new();
    let Some(scan) = scan_slabs(&segs, &ys, Some(&mut extra), true) else {
        return true;
    };
    if scan.any() {
        return true;
    }
    if extra.is_empty() {
        return false;
    }
    ys.extend_from_slice(&extra);
    sort_dedup_ys(&mut ys);
    scan_slabs(&segs, &ys, None, true).is_none_or(WindingScan::any)
}

fn drop_collapsed_contours(scratch: &mut SmoothingScratch) {
    let mut kept = std::mem::take(&mut scratch.path_b);
    kept.clear();
    let mut flat = Path::new();
    let mut dropped = false;
    for_each_contour(&scratch.path_a, |range, s| {
        if s.has_seg && s.area2.abs() <= AREA_EPS {
            let degenerate_box = (s.max_x - s.min_x) <= X_EPS || (s.max_y - s.min_y) <= Y_EPS;
            if degenerate_box || !contour_has_filled_span(&scratch.path_a[range.clone()], &mut flat) {
                dropped = true;
                return;
            }
        }
        kept.extend_from_slice(&scratch.path_a[range]);
    });
    scratch.path_b = kept;
    if dropped {
        std::mem::swap(&mut scratch.path_a, &mut scratch.path_b);
    }
}

/// Builds the non-zero-winding union boundary of `segs` across crossing-free slabs `ys`, writing
/// CCW outer contours and CW hole contours (y-up) into `out`.
fn build_union(segs: &[Seg], ys: &[f64], out: &mut Path) -> bool {
    let num_slabs = ys.len() - 1;
    let mut traps: Vec<Trap> = Vec::new();
    let mut slab_ranges: Vec<Range<usize>> = Vec::with_capacity(num_slabs);
    let mut active: Vec<usize> = Vec::new();
    let mut row: Vec<(f64, f64, f64, i8)> = Vec::new();
    let mut next_seg = 0usize;

    for win in ys.windows(2) {
        let (y0, y1) = (win[0], win[1]);
        let ym = 0.5 * (y0 + y1);
        active.retain(|&i| segs[i].y1 > ym);
        while next_seg < segs.len() && segs[next_seg].y0 <= ym {
            if segs[next_seg].y1 > ym {
                active.push(next_seg);
            }
            next_seg += 1;
        }
        let start = traps.len();
        if !active.is_empty() {
            row.clear();
            for &i in &active {
                let s = segs[i];
                row.push((s.x_at(ym), s.x_at(y0), s.x_at(y1), s.dir));
            }
            row.sort_unstable_by(|a, b| {
                a.0.total_cmp(&b.0)
                    .then_with(|| a.1.total_cmp(&b.1))
                    .then_with(|| a.2.total_cmp(&b.2))
            });
            let mut w = 0i32;
            let mut left: Option<(f64, f64)> = None;
            let mut idx = 0usize;
            while idx < row.len() {
                let gx = row[idx].0;
                let (mut min_x0, mut max_x0) = (row[idx].1, row[idx].1);
                let (mut min_x1, mut max_x1) = (row[idx].2, row[idx].2);
                let mut sum = 0i32;
                while idx < row.len() && row[idx].0 - gx <= X_EPS {
                    min_x0 = min_x0.min(row[idx].1);
                    max_x0 = max_x0.max(row[idx].1);
                    min_x1 = min_x1.min(row[idx].2);
                    max_x1 = max_x1.max(row[idx].2);
                    sum += i32::from(row[idx].3);
                    idx += 1;
                }
                let prev_w = w;
                w += sum;
                if prev_w == 0 && w != 0 {
                    left = Some((min_x0, min_x1));
                } else if prev_w != 0 && w == 0
                    && let Some((lx0, lx1)) = left.take()
                {
                    traps.push(Trap { lx0, rx0: max_x0, lx1, rx1: max_x1 });
                }
            }
            let (mut prev0, mut prev1) = (f64::NEG_INFINITY, f64::NEG_INFINITY);
            for t in &mut traps[start..] {
                t.lx0 = t.lx0.max(prev0);
                t.rx0 = t.rx0.max(t.lx0);
                prev0 = t.rx0;
                t.lx1 = t.lx1.max(prev1);
                t.rx1 = t.rx1.max(t.lx1);
                prev1 = t.rx1;
            }
        }
        slab_ranges.push(start..traps.len());
    }

    let mut verts: Vec<Point> = Vec::new();
    let mut edges: Vec<(u32, u32)> = Vec::new();
    let mut xs: Vec<f64> = Vec::new();
    let mut clusters: Vec<f64> = Vec::new();
    let mut delta: Vec<i32> = Vec::new();
    let mut prev_bot_ids: Vec<(u32, u32)> = Vec::new();
    let mut cur_bot_ids: Vec<(u32, u32)> = Vec::new();

    for (k, &y) in ys.iter().enumerate() {
        let below = if k > 0 { &traps[slab_ranges[k - 1].clone()] } else { &[] };
        let above = if k < num_slabs { &traps[slab_ranges[k].clone()] } else { &[] };
        if below.is_empty() && above.is_empty() {
            prev_bot_ids.clear();
            continue;
        }
        xs.clear();
        for t in below {
            xs.push(t.lx1);
            xs.push(t.rx1);
        }
        for t in above {
            xs.push(t.lx0);
            xs.push(t.rx0);
        }
        xs.sort_unstable_by(f64::total_cmp);
        clusters.clear();
        for &x in &xs {
            if clusters.last().is_none_or(|&rep| x - rep > X_EPS) {
                clusters.push(x);
            }
        }
        let Ok(base_v) = u32::try_from(verts.len()) else {
            return false;
        };
        if u32::try_from(verts.len().saturating_add(clusters.len())).is_err() {
            return false;
        }
        for &cx in &clusters {
            verts.push([cx, y]);
        }
        let cluster_of = |x: f64| -> usize { clusters.partition_point(|&rep| rep <= x) - 1 };

        delta.clear();
        delta.resize(clusters.len(), 0);

        for (t, &(bl, br)) in below.iter().zip(&prev_bot_ids) {
            let (tl, tr) = (cluster_of(t.lx1), cluster_of(t.rx1));
            edges.push((base_v + tl as u32, bl)); // left boundary runs down
            edges.push((br, base_v + tr as u32)); // right boundary runs up
            if tl < tr {
                delta[tl] -= 1;
                delta[tr] += 1;
            }
        }

        cur_bot_ids.clear();
        for t in above {
            let (bl, br) = (cluster_of(t.lx0), cluster_of(t.rx0));
            cur_bot_ids.push((base_v + bl as u32, base_v + br as u32));
            if bl < br {
                delta[bl] += 1;
                delta[br] -= 1;
            }
        }

        let mut h = 0i32;
        for i in 0..clusters.len().saturating_sub(1) {
            h += delta[i];
            let (a, b) = (base_v + i as u32, base_v + i as u32 + 1);
            if h > 0 {
                for _ in 0..h {
                    edges.push((a, b)); // bottom boundary runs right
                }
            } else if h < 0 {
                for _ in 0..(-h) {
                    edges.push((b, a)); // top boundary runs left
                }
            }
        }
        std::mem::swap(&mut prev_bot_ids, &mut cur_bot_ids);
    }

    chain_loops(&verts, &edges, out)
}

fn chain_loops(verts: &[Point], edges: &[(u32, u32)], out: &mut Path) -> bool {
    if edges.is_empty() {
        return true;
    }
    if u32::try_from(edges.len()).is_err() {
        return false;
    }
    let mut head = vec![u32::MAX; verts.len()];
    let mut next = vec![u32::MAX; edges.len()];
    for (ei, &(from, _)) in edges.iter().enumerate() {
        let u = from as usize;
        next[ei] = head[u];
        head[u] = ei as u32;
    }
    let mut used = vec![false; edges.len()];
    let mut ring: Vec<Point> = Vec::new();
    let mut slim: Vec<Point> = Vec::new();

    for e0 in 0..edges.len() {
        if used[e0] {
            continue;
        }
        used[e0] = true;
        let (start, mut cur) = edges[e0];
        let mut prev = start;
        ring.clear();
        ring.push(verts[start as usize]);
        while cur != start {
            let p_cur = verts[cur as usize];
            let p_prev = verts[prev as usize];
            ring.push(p_cur);
            let d_in = [p_cur[0] - p_prev[0], p_cur[1] - p_prev[1]];
            let mut best = u32::MAX;
            let mut best_angle = f64::NEG_INFINITY;
            let mut ei = head[cur as usize];
            while ei != u32::MAX {
                let idx = ei as usize;
                if !used[idx] {
                    if best == u32::MAX && next[idx] == u32::MAX {
                        best = ei;
                        break;
                    }
                    let p_to = verts[edges[idx].1 as usize];
                    let d_out = [p_to[0] - p_cur[0], p_to[1] - p_cur[1]];
                    let cross = d_in[0] * d_out[1] - d_in[1] * d_out[0];
                    let dot = d_in[0] * d_out[0] + d_in[1] * d_out[1];
                    let angle = cross.atan2(dot);
                    if best == u32::MAX || angle > best_angle {
                        best = ei;
                        best_angle = angle;
                    }
                }
                ei = next[idx];
            }
            if best == u32::MAX {
                return false;
            }
            used[best as usize] = true;
            prev = cur;
            cur = edges[best as usize].1;
        }
        emit_simplified_ring(&ring, &mut slim, out);
    }
    true
}

#[inline]
fn is_collinear_mid(a: Point, b: Point, c: Point) -> bool {
    let ab = [b[0] - a[0], b[1] - a[1]];
    let bc = [c[0] - b[0], c[1] - b[1]];
    if ab[0] * bc[0] + ab[1] * bc[1] < 0.0 {
        return false;
    }
    let ac = [c[0] - a[0], c[1] - a[1]];
    let len = ac[0].hypot(ac[1]);
    let cross = (ab[0] * ac[1] - ab[1] * ac[0]).abs();
    cross <= COLLINEAR_EPS * len
}

fn emit_simplified_ring(ring: &[Point], slim: &mut Vec<Point>, out: &mut Path) {
    slim.clear();
    for &p in ring {
        if slim.last().is_some_and(|&last| last == p) {
            continue;
        }
        while slim.len() >= 2 && is_collinear_mid(slim[slim.len() - 2], slim[slim.len() - 1], p) {
            slim.pop();
        }
        slim.push(p);
    }
    while slim.len() >= 3 && is_collinear_mid(slim[slim.len() - 2], slim[slim.len() - 1], slim[0]) {
        slim.pop();
    }
    while slim.len() >= 3 && is_collinear_mid(slim[slim.len() - 1], slim[0], slim[1]) {
        slim.remove(0);
    }
    if slim.len() < 3 {
        return;
    }
    out.push(Cmd::Move(slim[0]));
    for &p in &slim[1..] {
        out.push(Cmd::Line(p));
    }
    out.push(Cmd::Close);
}

#[cfg(test)]
#[path = "overlap_tests.rs"]
mod tests;

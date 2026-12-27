//! Rectangle algebra for damage rects: union, nearness merging, minimum-waste coalescing and
//! padded gathering.

use super::MAX_RECTS;

pub fn rect_empty(b: &[i32; 4]) -> bool {
    b[2] <= b[0] || b[3] <= b[1]
}

pub fn rect_union(a: [i32; 4], b: [i32; 4]) -> [i32; 4] {
    if rect_empty(&a) {
        b
    } else if rect_empty(&b) {
        a
    } else {
        [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
    }
}

/// Whether two `[x0, y0, x1, y1)` rectangles overlap or lie within 8 px of each other.
/// Uses saturating addition so coordinates near `i32::MAX` never overflow.
#[inline]
fn rect_near(a: &[i32; 4], b: &[i32; 4]) -> bool {
    a[0] <= b[2].saturating_add(8)
        && b[0] <= a[2].saturating_add(8)
        && a[1] <= b[3].saturating_add(8)
        && b[1] <= a[3].saturating_add(8)
}

#[inline]
pub fn rect_contains(outer: &[i32; 4], inner: &[i32; 4]) -> bool {
    outer[0] <= inner[0] && outer[1] <= inner[1] && inner[2] <= outer[2] && inner[3] <= outer[3]
}

/// Inserts `r` into `rects`, transitively absorbing any existing rectangle within 8 px.
pub fn push_near_rect(rects: &mut Vec<[i32; 4]>, mut r: [i32; 4]) {
    while let Some(k) = rects.iter().position(|q| rect_near(q, &r)) {
        r = rect_union(r, rects.swap_remove(k));
    }
    rects.push(r);
}

/// Exact pixel area of `[x0, y0, x1, y1)` in `u64` (`0` for empty or inverted rectangles).
/// Uses `abs_diff` so full-range `[i32::MIN, i32::MAX]` spans never overflow `i32` or `u64`
/// (`(2^32 - 1)^2 < u64::MAX`).
#[inline]
pub fn rect_area(r: &[i32; 4]) -> u64 {
    if rect_empty(r) {
        return 0;
    }
    u64::from(r[2].abs_diff(r[0])) * u64::from(r[3].abs_diff(r[1]))
}

/// Exact merge cost `(waste, union_area)` for replacing `{a, b}` with `union(a, b)`, where
/// `waste = area(union(a, b)) - area(a) - area(b)` in signed `i128` pixels. Negative `waste`
/// prefers merging overlapping/duplicate rectangles first and never overflows even when
/// `area(a) + area(b) > u64::MAX`; ties break toward the smaller union box.
#[inline]
fn merge_cost(a: [i32; 4], b: [i32; 4], area_a: u64, area_b: u64) -> (i128, u64) {
    let union_area = rect_area(&rect_union(a, b));
    let waste = i128::from(union_area) - i128::from(area_a) - i128::from(area_b);
    (waste, union_area)
}

const PREBIN_GRID: usize = 8;
const PREBIN_CELLS: usize = PREBIN_GRID * PREBIN_GRID;

/// Pre-bins more than `PREBIN_CELLS` (64) non-empty rectangles into an `8 × 8` stack grid over
/// their overall bounding box by rectangle center, unioning each cell so the subsequent exact
/// pairwise minimum-waste merge always operates on `<= 64` boxes (`O(N)` pre-pass, zero heap
/// allocation, 100% input coverage). Uses `abs_diff` + `u128` doubled offsets so negative and
/// full-range `[i32::MIN, i32::MAX]` coordinates and degenerate zero-span axes never overflow.
fn prebin_grid(rects: &mut Vec<[i32; 4]>) {
    let Some(&first) = rects.first() else { return };
    let mut bounds = first;
    for &r in &rects[1..] {
        bounds = [
            bounds[0].min(r[0]),
            bounds[1].min(r[1]),
            bounds[2].max(r[2]),
            bounds[3].max(r[3]),
        ];
    }
    let span_x2 = u128::from(bounds[2].abs_diff(bounds[0])) * 2;
    let span_y2 = u128::from(bounds[3].abs_diff(bounds[1])) * 2;
    let bin = |lo: i32, hi: i32, min: i32, span2: u128| -> usize {
        if span2 == 0 {
            return 0;
        }
        let offset2 = u128::from(lo.abs_diff(min)) + u128::from(hi.abs_diff(min));
        ((offset2 * PREBIN_GRID as u128) / span2).min((PREBIN_GRID - 1) as u128) as usize
    };
    let mut buckets: [Option<[i32; 4]>; PREBIN_CELLS] = [None; PREBIN_CELLS];
    for &r in rects.iter() {
        let bx = bin(r[0], r[2], bounds[0], span_x2);
        let by = bin(r[1], r[3], bounds[1], span_y2);
        let slot = &mut buckets[by * PREBIN_GRID + bx];
        *slot = Some(slot.map_or(r, |b| rect_union(b, r)));
    }
    rects.clear();
    rects.extend(buckets.into_iter().flatten());
}

/// Coalesces `rects` down to at most `max` non-empty rectangles by repeatedly merging the pair
/// with the smallest wasted-area delta `area(union(a, b)) - area(a) - area(b)`. When more than
/// `64` rectangles must be reduced (`rects.len() > 64 && rects.len() > max`), `prebin_grid` first
/// bounds the pairwise loop to `<= 64` spatial buckets to prevent `O(K^3)` frame stalls. Any
/// remaining rectangle completely contained inside a newly merged union is absorbed at zero area
/// cost.
pub fn merge_min_waste(rects: &mut Vec<[i32; 4]>, max: usize) {
    rects.retain(|r| !rect_empty(r));
    if max == 0 {
        rects.clear();
        return;
    }
    if rects.len() > PREBIN_CELLS && rects.len() > max {
        prebin_grid(rects);
    }
    while rects.len() > max {
        // A pass holds at most `PREBIN_CELLS` rectangles (`prebin_grid` bounds larger inputs), so
        // each area is computed once per pass into a stack table instead of once per pair.
        let n = rects.len();
        debug_assert!(n <= PREBIN_CELLS);
        let mut areas = [0u64; PREBIN_CELLS];
        for (slot, r) in areas.iter_mut().zip(rects.iter()) {
            *slot = rect_area(r);
        }
        let mut best_a = 0usize;
        let mut best_b = 1usize;
        let mut best_cost = (i128::MAX, u64::MAX);
        for a in 0..n {
            let (ra, area_a) = (rects[a], areas[a]);
            for b in a + 1..n {
                let cost = merge_cost(ra, rects[b], area_a, areas[b]);
                if cost < best_cost {
                    best_cost = cost;
                    best_a = a;
                    best_b = b;
                }
            }
        }
        // `best_a < best_b`, so swap-removing `best_b` first leaves `best_a` valid.
        let rb = rects.swap_remove(best_b);
        let ra = rects.swap_remove(best_a);
        let merged = rect_union(ra, rb);
        rects.retain(|q| !rect_contains(&merged, q));
        rects.push(merged);
    }
}

/// The pixels `bounds` draw on, each 2 px wider (clamped to `size`), merged with those it comes
/// within 8 px of, then coalesced by minimum wasted area down to at most `MAX_RECTS` rectangles
/// `[x0, y0, x1, y1)`.
pub fn gather_bounds(bounds: impl Iterator<Item = [i32; 4]>, size: (u32, u32)) -> Vec<[i32; 4]> {
    let w = size.0.min(i32::MAX as u32) as i32;
    let h = size.1.min(i32::MAX as u32) as i32;
    if w == 0 || h == 0 {
        return Vec::new();
    }
    let mut rects: Vec<[i32; 4]> = Vec::new();
    for b in bounds {
        push_padded_bound(&mut rects, b, w, h);
    }
    merge_min_waste(&mut rects, MAX_RECTS);
    rects
}

/// Non-generic per-bound body of [`gather_bounds`], so each `bounds` iterator type only
/// instantiates the loop above: pads `b` by 2 px, clamps it to `w` × `h`, and merges it in.
///
/// Once more than `PREBIN_CELLS` (64) disjoint rectangles accumulate, `merge_min_waste` will
/// collapse them with `prebin_grid` anyway, so skip `push_near_rect`'s linear scan and
/// periodically flush through `prebin_grid` to keep `gather_bounds` strictly `O(N)` time and
/// bounded memory.
fn push_padded_bound(rects: &mut Vec<[i32; 4]>, b: [i32; 4], w: i32, h: i32) {
    const PREBIN_FLUSH: usize = PREBIN_CELLS * 16;
    if rect_empty(&b) {
        return;
    }
    let padded = [
        b[0].saturating_sub(2).max(0),
        b[1].saturating_sub(2).max(0),
        b[2].saturating_add(2).min(w),
        b[3].saturating_add(2).min(h),
    ];
    if rect_empty(&padded) {
        return;
    }
    if rects.len() > PREBIN_CELLS {
        rects.push(padded);
        if rects.len() >= PREBIN_FLUSH {
            prebin_grid(rects);
        }
        return;
    }
    push_near_rect(rects, padded);
}

#[inline]
pub fn rect_to_u32(r: &[i32; 4]) -> [u32; 4] {
    [r[0] as u32, r[1] as u32, (r[2] - r[0]) as u32, (r[3] - r[1]) as u32]
}

/// Converts `[x, y, width, height]` (`u32`) to half-open `[x0, y0, x1, y1)` (`i32`) without overflow.
#[inline]
pub fn u32_rect_to_i32([x, y, w, h]: [u32; 4]) -> [i32; 4] {
    [
        x.min(i32::MAX as u32) as i32,
        y.min(i32::MAX as u32) as i32,
        x.saturating_add(w).min(i32::MAX as u32) as i32,
        y.saturating_add(h).min(i32::MAX as u32) as i32,
    ]
}

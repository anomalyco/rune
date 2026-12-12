//! Coalesce loop damage into inline present rectangles.

use super::{MAX_RECTS, RectList, gather_bounds};

/// Stack-backed equivalent of [`gather_bounds`] for `<= 64` non-near rectangles (zero heap
/// allocations on steady frames), falling back to [`gather_bounds`] only when `> 64` disjoint
/// rectangles accumulate before min-waste coalescing.
pub fn gather_bounds_inline<I: Iterator<Item = [i32; 4]>>(
    make_bounds: impl Fn() -> I,
    size: (u32, u32),
) -> Option<RectList<[i32; 4]>> {
    const STACK_CAP: usize = 64;
    let w = size.0.min(i32::MAX as u32) as i32;
    let h = size.1.min(i32::MAX as u32) as i32;
    if w == 0 || h == 0 {
        return Some(RectList::new());
    }
    let mut buf = [[0i32; 4]; STACK_CAP];
    let mut len = 0usize;
    for b in make_bounds() {
        if b[2] <= b[0] || b[3] <= b[1] {
            continue;
        }
        let mut r = [
            b[0].saturating_sub(2).max(0),
            b[1].saturating_sub(2).max(0),
            b[2].saturating_add(2).min(w),
            b[3].saturating_add(2).min(h),
        ];
        if r[2] <= r[0] || r[3] <= r[1] {
            continue;
        }
        while let Some(k) = buf[..len].iter().position(|q| {
            q[0] <= r[2].saturating_add(8)
                && r[0] <= q[2].saturating_add(8)
                && q[1] <= r[3].saturating_add(8)
                && r[1] <= q[3].saturating_add(8)
        }) {
            len -= 1;
            let q = buf[k];
            buf[k] = buf[len];
            r = [
                r[0].min(q[0]),
                r[1].min(q[1]),
                r[2].max(q[2]),
                r[3].max(q[3]),
            ];
        }
        if len == STACK_CAP {
            return RectList::try_from_slice(&gather_bounds(make_bounds(), size));
        }
        buf[len] = r;
        len += 1;
    }
    let rect_area = |r: [i32; 4]| -> u64 {
        if r[2] <= r[0] || r[3] <= r[1] {
            0
        } else {
            u64::from(r[2].abs_diff(r[0])) * u64::from(r[3].abs_diff(r[1]))
        }
    };
    while len > MAX_RECTS {
        let mut areas = [0u64; STACK_CAP];
        for (slot, &r) in areas.iter_mut().zip(&buf[..len]) {
            *slot = rect_area(r);
        }
        let (mut best_a, mut best_b) = (0usize, 1usize);
        let mut best_cost = (i128::MAX, u64::MAX);
        for a in 0..len {
            let (ra, area_a) = (buf[a], areas[a]);
            for b in a + 1..len {
                let rb = buf[b];
                let u = [
                    ra[0].min(rb[0]),
                    ra[1].min(rb[1]),
                    ra[2].max(rb[2]),
                    ra[3].max(rb[3]),
                ];
                let union_area = rect_area(u);
                let waste = i128::from(union_area) - i128::from(area_a) - i128::from(areas[b]);
                let cost = (waste, union_area);
                if cost < best_cost {
                    best_cost = cost;
                    best_a = a;
                    best_b = b;
                }
            }
        }
        len -= 1;
        let rb = buf[best_b];
        buf[best_b] = buf[len];
        len -= 1;
        let ra = buf[best_a];
        buf[best_a] = buf[len];
        let merged = [
            ra[0].min(rb[0]),
            ra[1].min(rb[1]),
            ra[2].max(rb[2]),
            ra[3].max(rb[3]),
        ];
        let mut write = 0usize;
        for read in 0..len {
            let q = buf[read];
            let contained =
                merged[0] <= q[0] && merged[1] <= q[1] && q[2] <= merged[2] && q[3] <= merged[3];
            if !contained {
                buf[write] = q;
                write += 1;
            }
        }
        buf[write] = merged;
        len = write + 1;
    }
    RectList::try_from_slice(&buf[..len])
}

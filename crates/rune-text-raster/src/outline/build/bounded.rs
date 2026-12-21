//! Budget checks and packing for closed diagram outlines.

use std::cell::{RefCell, RefMut};
use std::ops::Range;

use rune_shape::{DiagramPathSpec, PathBudget, PathFallbackReason};
use rune_svg::Command;

use super::{
    BoundedBuilt, Built, DiagramBuildStats, Element, MAX_BANDS, Quad, SORT_MIN, TARGET_PER_BAND,
    code, cubic_quad_error, cubic_quads_step, monotone_array, reverse_contours, signed_area_quads,
};

/// Hard upper bound on raw input commands scanned per diagram path even under huge custom budgets.
const HARD_MAX_RAW_SEGMENTS: usize = 4_096;
/// Post-call retained element capacity cap for pooled bounded outline scratch buffers.
const DROP_TRIM_CAP: usize = 4_096;
/// Active soft-trim retained element capacity floor for pooled bounded outline scratch buffers.
const ACTIVE_TRIM_CAP: usize = 1_024;

/// Reusable thread-local buffers for [`build_bounded_closed`], keeping contour quads, monotone
/// elements, CSR band refs, and self-intersection sweep vectors flat across diagram builds.
struct BoundedBuildScratch {
    quads: Vec<Quad>,
    contour_ranges: Vec<Range<usize>>,
    elements: Vec<Element>,
    band_counts: [u32; MAX_BANDS],
    band_offsets: [u32; MAX_BANDS + 1],
    band_items: Vec<u32>,
    segs: Vec<Seg>,
    contour_lens: Vec<usize>,
    hooks_registered: bool,
}

impl BoundedBuildScratch {
    const fn new() -> Self {
        Self {
            quads: Vec::new(),
            contour_ranges: Vec::new(),
            elements: Vec::new(),
            band_counts: [0; MAX_BANDS],
            band_offsets: [0; MAX_BANDS + 1],
            band_items: Vec::new(),
            segs: Vec::new(),
            contour_lens: Vec::new(),
            hooks_registered: false,
        }
    }

    fn clear(&mut self) {
        self.quads.clear();
        self.contour_ranges.clear();
        self.elements.clear();
        self.band_items.clear();
        self.segs.clear();
        self.contour_lens.clear();
    }

    fn trim_to(&mut self, cap: usize) {
        shrink_clear(&mut self.quads, cap);
        shrink_clear(&mut self.contour_ranges, cap);
        shrink_clear(&mut self.elements, cap);
        shrink_clear(&mut self.band_items, cap);
        shrink_clear(&mut self.segs, cap);
        shrink_clear(&mut self.contour_lens, cap);
    }
}

impl Default for BoundedBuildScratch {
    fn default() -> Self {
        Self::new()
    }
}

fn shrink_clear<T>(v: &mut Vec<T>, cap: usize) {
    v.clear();
    if v.capacity() > cap {
        v.shrink_to(cap);
    }
}

rune_core::tls::thread_local! {
    static BOUNDED_SCRATCH: RefCell<BoundedBuildScratch> =
        const { RefCell::new(BoundedBuildScratch::new()) };
}

fn trim_bounded_scratch() {
    BOUNDED_SCRATCH
        .try_with(|cell| {
            if let Ok(mut scratch) = cell.try_borrow_mut() {
                scratch.trim_to(ACTIVE_TRIM_CAP);
            }
        })
        .ok();
}

fn rest_bounded_scratch() {
    BOUNDED_SCRATCH
        .try_with(|cell| {
            if let Ok(mut scratch) = cell.try_borrow_mut() {
                scratch.trim_to(0);
            }
        })
        .ok();
}

struct BoundedScratchGuard<'a>(RefMut<'a, BoundedBuildScratch>);

impl Drop for BoundedScratchGuard<'_> {
    fn drop(&mut self) {
        self.0.trim_to(DROP_TRIM_CAP);
    }
}

fn with_bounded_scratch<R>(f: impl FnOnce(&mut BoundedBuildScratch) -> R) -> R {
    let mut task = Some(f);
    let result = BOUNDED_SCRATCH.try_with(|cell| {
        let run = task.take().expect("bounded scratch closure invoked once");
        let Ok(mut borrowed) = cell.try_borrow_mut() else {
            let mut fallback = BoundedBuildScratch::default();
            return run(&mut fallback);
        };
        if !borrowed.hooks_registered {
            borrowed.hooks_registered = true;
            rune_core::rest_hooks::register_thread_trim_hook(trim_bounded_scratch);
            rune_core::rest_hooks::register_thread_rest_hook(rest_bounded_scratch);
        }
        borrowed.clear();
        let mut guard = BoundedScratchGuard(borrowed);
        run(&mut guard.0)
    });
    match result {
        Ok(out) => out,
        Err(_) => {
            let mut fallback = BoundedBuildScratch::default();
            task.expect("bounded scratch closure retained on TLS error")(&mut fallback)
        }
    }
}

/// Builds a strictly closed, non-self-intersecting, budget-bounded quadratic outline record from
/// y-up `rune_svg::Command`s for opt-in monochrome solid diagram fills.
///
/// Unlike font glyph [`super::build`], open contours are rejected rather than implicitly closed,
/// CoreGraphics dilation connectors are omitted (`radius == 0`), cubic error is bounded by
/// `tolerance` without silent truncation, every row band is capped at
/// `budget.max_curves_per_band`, and record texel length is capped at
/// `budget.effective_max_record_texels()` (`<= u16::MAX`).
pub fn build_bounded_closed(
    commands: impl Iterator<Item = Command>,
    tolerance: f64,
    scale: f32,
    budget: &PathBudget,
) -> Result<BoundedBuilt, PathFallbackReason> {
    if !tolerance.is_finite() || tolerance <= 0.0 {
        return Err(PathFallbackReason::NonFiniteGeometry);
    }
    with_bounded_scratch(|scratch| {
        build_bounded_closed_with_scratch(commands, tolerance, scale, budget, scratch)
    })
}

fn build_bounded_closed_with_scratch(
    commands: impl Iterator<Item = Command>,
    tolerance: f64,
    scale: f32,
    budget: &PathBudget,
    scratch: &mut BoundedBuildScratch,
) -> Result<BoundedBuilt, PathFallbackReason> {
    let max_raw = budget.max_total_curves.saturating_mul(4).clamp(16, HARD_MAX_RAW_SEGMENTS);
    contours_bounded_into(commands, tolerance, max_raw, &mut scratch.quads, &mut scratch.contour_ranges)?;
    let area = signed_area_quads(&scratch.quads);
    if !area.is_finite() {
        return Err(PathFallbackReason::NonFiniteGeometry);
    }
    if area < 0.0 {
        reverse_contours(&mut scratch.quads, &scratch.contour_ranges);
    }

    let neutral = code(0, 0) | (code(0, 0) << 4);
    scratch.elements.clear();
    scratch.elements.reserve(scratch.quads.len().min(budget.max_total_curves));
    for q in &scratch.quads {
        if q[0] == q[2] && q[0] == q[4] && q[1] == q[3] && q[1] == q[5] {
            continue;
        }
        let (split, len) = monotone_array(q);
        for &s in &split[..len] {
            if s[1] != s[3] || s[1] != s[5] {
                if scratch.elements.len() >= budget.max_total_curves {
                    return Err(PathFallbackReason::TotalCurveBudgetExceeded);
                }
                scratch.elements.push(Element { q: s, code: neutral });
            }
        }
    }
    if scratch.elements.is_empty() {
        return Err(PathFallbackReason::EmptyPath);
    }
    let bbox = scratch.elements.iter().fold([f64::MAX, f64::MAX, f64::MIN, f64::MIN], |b, e| {
        let q = e.q;
        [
            b[0].min(q[0]).min(q[2]).min(q[4]),
            b[1].min(q[1]).min(q[3]).min(q[5]),
            b[2].max(q[0]).max(q[2]).max(q[4]),
            b[3].max(q[1]).max(q[3]).max(q[5]),
        ]
    });
    if !bbox.iter().all(|v| v.is_finite()) {
        return Err(PathFallbackReason::NonFiniteGeometry);
    }
    let bbox_f32 = bbox.map(|v| v as f32);
    if !bbox_f32.iter().all(|v| v.is_finite()) {
        return Err(PathFallbackReason::NonFiniteGeometry);
    }
    if bbox[2] <= bbox[0] || bbox[3] <= bbox[1] || bbox_f32[2] <= bbox_f32[0] || bbox_f32[3] <= bbox_f32[1] {
        return Err(PathFallbackReason::EmptyPath);
    }
    let area_px = DiagramPathSpec::projected_quad_area_px(bbox_f32, scale);
    if !area_px.is_finite() || !budget.max_projected_area_px.is_finite() || area_px > budget.max_projected_area_px {
        return Err(PathFallbackReason::ProjectedAreaBudgetExceeded);
    }
    let (r, inv_h, max_curves_in_band, texel_count) =
        bin_bands_bounded(scratch, bbox[1], bbox[3], budget)?;
    if has_self_intersection(
        &scratch.quads,
        &scratch.contour_ranges,
        &mut scratch.segs,
        &mut scratch.contour_lens,
    ) {
        return Err(PathFallbackReason::SelfIntersecting);
    }
    if area.abs() <= 1.0e-9 {
        return Err(PathFallbackReason::EmptyPath);
    }
    let f = |v: f64| (v as f32).to_bits();
    let mut texels = Vec::with_capacity(texel_count);
    texels.push([1, r as u32, f(bbox[1]), (inv_h as f32).to_bits()]);
    texels.resize(1 + r, [0; 4]);
    let elements = &scratch.elements;
    let band_offsets = &scratch.band_offsets;
    let band_items = &mut scratch.band_items;
    for (b, span) in band_offsets[..=r].windows(2).enumerate() {
        let bucket = &mut band_items[span[0] as usize..span[1] as usize];
        if bucket.len() > SORT_MIN {
            rune_core::sort::small_sort_unstable_by(bucket, |&a, &c| {
                elements[c as usize]
                    .x_max()
                    .total_cmp(&elements[a as usize].x_max())
                    .then_with(|| a.cmp(&c))
                    .is_lt()
            });
        }
        texels[1 + b] = [texels.len() as u32, bucket.len() as u32, 0, 0];
        for &k in bucket.iter() {
            let e = &elements[k as usize];
            texels.push([f(e.q[0]), f(e.q[1]), f(e.q[2]), f(e.q[3])]);
            texels.push([f(e.q[4]), f(e.q[5]), e.code, f(e.x_max())]);
        }
    }
    debug_assert_eq!(texels.len(), texel_count);
    debug_assert!(u16::try_from(texels.len()).is_ok());
    Ok(BoundedBuilt {
        built: Built { texels, bbox: bbox_f32, upem: 0.0 },
        stats: DiagramBuildStats {
            band_count: r as u32,
            total_curves: elements.len(),
            max_curves_in_band,
            texel_count,
        },
    })
}

fn finite_point(v: rune_svg::Point) -> Result<[f64; 2], PathFallbackReason> {
    if v.x.is_finite() && v.y.is_finite() {
        Ok([f64::from(v.x), f64::from(v.y)])
    } else {
        Err(PathFallbackReason::NonFiniteGeometry)
    }
}

fn contours_bounded_into(
    commands: impl Iterator<Item = Command>,
    tolerance: f64,
    max_raw: usize,
    quads: &mut Vec<Quad>,
    contour_ranges: &mut Vec<Range<usize>>,
) -> Result<(), PathFallbackReason> {
    quads.clear();
    contour_ranges.clear();
    let (mut cur, mut start, mut open, mut has_seg) = ([0.0; 2], [0.0; 2], false, false);
    let mut contour_start = 0usize;
    let mut raw_total = 0usize;
    let count_raw = |raw: &mut usize| -> Result<(), PathFallbackReason> {
        if *raw >= max_raw {
            return Err(PathFallbackReason::TotalCurveBudgetExceeded);
        }
        *raw += 1;
        Ok(())
    };
    let push_line = |quads: &mut Vec<Quad>, raw: &mut usize, a: [f64; 2], b: [f64; 2], count_zero: bool| -> Result<(), PathFallbackReason> {
        if a == b {
            return if count_zero { count_raw(raw) } else { Ok(()) };
        }
        count_raw(raw)?;
        quads.push([a[0], a[1], (a[0] + b[0]) * 0.5, (a[1] + b[1]) * 0.5, b[0], b[1]]);
        Ok(())
    };
    for command in commands {
        match command {
            Command::MoveTo(a) => {
                if open && has_seg {
                    return Err(PathFallbackReason::OpenContour);
                }
                let a = finite_point(a)?;
                if open {
                    count_raw(&mut raw_total)?;
                } else {
                    contour_start = quads.len();
                }
                (cur, start, open, has_seg) = (a, a, true, false);
            }
            Command::LineTo(a) => {
                if !open {
                    return Err(PathFallbackReason::OpenContour);
                }
                let a = finite_point(a)?;
                has_seg = true;
                push_line(quads, &mut raw_total, cur, a, true)?;
                cur = a;
            }
            Command::QuadTo(c1, a) => {
                if !open {
                    return Err(PathFallbackReason::OpenContour);
                }
                let (c1, a) = (finite_point(c1)?, finite_point(a)?);
                has_seg = true;
                count_raw(&mut raw_total)?;
                if a != cur || c1 != cur {
                    quads.push([cur[0], cur[1], c1[0], c1[1], a[0], a[1]]);
                }
                cur = a;
            }
            Command::CurveTo(c1, c2, a) => {
                if !open {
                    return Err(PathFallbackReason::OpenContour);
                }
                let (c1, c2, a) = (finite_point(c1)?, finite_point(c2)?, finite_point(a)?);
                has_seg = true;
                if a == cur && c1 == cur && c2 == cur {
                    count_raw(&mut raw_total)?;
                } else {
                    cubic_quads_bounded([cur, c1, c2, a], tolerance, max_raw, &mut raw_total, quads)?;
                }
                cur = a;
            }
            Command::Close => {
                if open && has_seg {
                    push_line(quads, &mut raw_total, cur, start, false)?;
                }
                if open && quads.len() > contour_start {
                    contour_ranges.push(contour_start..quads.len());
                }
                (cur, open, has_seg) = (start, false, false);
            }
        }
    }
    if open && has_seg {
        return Err(PathFallbackReason::OpenContour);
    }
    if contour_ranges.is_empty() {
        return Err(PathFallbackReason::EmptyPath);
    }
    Ok(())
}

fn cubic_quads_bounded(
    p: [[f64; 2]; 4],
    tolerance: f64,
    max_raw: usize,
    raw_total: &mut usize,
    out: &mut Vec<Quad>,
) -> Result<(), PathFallbackReason> {
    let err = cubic_quad_error(p);
    if !err.is_finite() {
        return Err(PathFallbackReason::NonFiniteGeometry);
    }
    let needed = (err / tolerance).cbrt().ceil();
    if !needed.is_finite() {
        return Err(PathFallbackReason::NonFiniteGeometry);
    }
    if needed > max_raw as f64 {
        return Err(PathFallbackReason::TotalCurveBudgetExceeded);
    }
    let n = (needed as usize).max(1);
    if raw_total.saturating_add(n) > max_raw {
        return Err(PathFallbackReason::TotalCurveBudgetExceeded);
    }
    *raw_total += n;
    cubic_quads_step(p, n, out);
    Ok(())
}

fn bin_bands_bounded(
    scratch: &mut BoundedBuildScratch,
    y0: f64,
    y1: f64,
    budget: &PathBudget,
) -> Result<(usize, f64, usize, usize), PathFallbackReason> {
    let max_per_band = budget.max_curves_per_band;
    if max_per_band == 0 {
        return Err(PathFallbackReason::BandCurveBudgetExceeded);
    }
    let elements = &scratch.elements;
    let band_counts = &mut scratch.band_counts;
    let band_offsets = &mut scratch.band_offsets;
    let band_items = &mut scratch.band_items;
    let n = elements.len();
    if u32::try_from(n).is_err() {
        return Err(PathFallbackReason::TotalCurveBudgetExceeded);
    }
    let r = if n <= TARGET_PER_BAND { 1 } else { n.div_ceil(TARGET_PER_BAND).min(MAX_BANDS) };
    let raw_inv_h = if r > 1 && y1 > y0 { r as f64 / (y1 - y0) } else { 0.0 };
    let (r, inv_h) = if raw_inv_h == 0.0 || !raw_inv_h.is_finite() || !(raw_inv_h as f32).is_finite() {
        (1, 0.0)
    } else {
        (r, raw_inv_h)
    };
    let band = |y: f64| {
        if r == 1 {
            0
        } else {
            (((y - y0) * inv_h).floor().max(0.0) as usize).min(r - 1)
        }
    };
    // Pass 1: count per-band references and reject budget overflows before scattering into CSR.
    band_counts[..r].fill(0);
    let mut max_in_band = 0usize;
    let mut total_refs = 0usize;
    for e in elements {
        let (lo, hi) = e.y_range();
        for count in &mut band_counts[band(lo)..=band(hi)] {
            if *count as usize >= max_per_band {
                return Err(PathFallbackReason::BandCurveBudgetExceeded);
            }
            let next = count
                .checked_add(1)
                .ok_or(PathFallbackReason::BandCurveBudgetExceeded)?;
            *count = next;
            max_in_band = max_in_band.max(next as usize);
            total_refs = total_refs.saturating_add(1);
        }
    }
    let texel_count = 1usize.saturating_add(r).saturating_add(total_refs.saturating_mul(2));
    if texel_count > budget.effective_max_record_texels() {
        return Err(PathFallbackReason::RecordOffsetOverflow);
    }
    let mut cursor = 0u32;
    band_offsets[0] = 0;
    for (slot, &count) in band_offsets[1..=r].iter_mut().zip(&band_counts[..r]) {
        cursor = cursor
            .checked_add(count)
            .ok_or(PathFallbackReason::RecordOffsetOverflow)?;
        *slot = cursor;
    }
    // Pass 2: scatter element indices in ascending insertion order into the flat CSR buffer.
    let mut write = [0u32; MAX_BANDS];
    write[..r].copy_from_slice(&band_offsets[..r]);
    band_items.clear();
    band_items.resize(total_refs, 0);
    for (k, e) in elements.iter().enumerate() {
        let idx = k as u32;
        let (lo, hi) = e.y_range();
        for pos in &mut write[band(lo)..=band(hi)] {
            band_items[*pos as usize] = idx;
            *pos += 1;
        }
    }
    Ok((r, inv_h, max_in_band, texel_count))
}

struct Seg {
    a: [f64; 2],
    b: [f64; 2],
    bbox: [f64; 4],
    contour: usize,
    index: usize,
}

/// Detects crossing edges, non-adjacent vertex pinches (e.g. hourglasses) and exact 180° retraces
/// across closed quadratic contours using x-sorted sweep-and-prune (`O(N log N + K)`). Runs only
/// after curve-count, projected-area and band budgets pass.
fn has_self_intersection(
    quads: &[Quad],
    contour_ranges: &[Range<usize>],
    segs: &mut Vec<Seg>,
    contour_lens: &mut Vec<usize>,
) -> bool {
    const MIN_LEN: f64 = 1.0e-9;
    const EPS: f64 = 1.0e-7;
    const CURVE_SUBDIVS: usize = 4;

    segs.clear();
    segs.reserve(quads.len());
    contour_lens.clear();
    contour_lens.reserve(contour_ranges.len());

    let push_seg =
        |segs: &mut Vec<Seg>, contour: usize, count: &mut usize, a: [f64; 2], b: [f64; 2]| {
            if (b[0] - a[0]).hypot(b[1] - a[1]) <= MIN_LEN {
                return;
            }
            let bbox = [a[0].min(b[0]), a[1].min(b[1]), a[0].max(b[0]), a[1].max(b[1])];
            segs.push(Seg { a, b, bbox, contour, index: *count });
            *count += 1;
        };

    for (ci, range) in contour_ranges.iter().enumerate() {
        let mut count = 0usize;
        for q in &quads[range.clone()] {
            let mid = [(q[0] + q[4]) * 0.5, (q[1] + q[5]) * 0.5];
            let linear = (q[2] - mid[0]).hypot(q[3] - mid[1]) <= MIN_LEN;
            if linear {
                push_seg(segs, ci, &mut count, [q[0], q[1]], [q[4], q[5]]);
            } else {
                let mut prev = [q[0], q[1]];
                for step in 1..=CURVE_SUBDIVS {
                    let t = step as f64 / CURVE_SUBDIVS as f64;
                    let u = 1.0 - t;
                    let cur = [
                        u * u * q[0] + 2.0 * u * t * q[2] + t * t * q[4],
                        u * u * q[1] + 2.0 * u * t * q[3] + t * t * q[5],
                    ];
                    push_seg(segs, ci, &mut count, prev, cur);
                    prev = cur;
                }
            }
        }
        contour_lens.push(count);
    }

    rune_core::sort::small_sort_unstable_by(segs, |x, y| x.bbox[0].total_cmp(&y.bbox[0]).is_lt());

    let n = segs.len();
    for i in 0..n {
        let si = &segs[i];
        let mi = contour_lens[si.contour];
        let max_x = si.bbox[2] + EPS;
        for sj in &segs[i + 1..n] {
            if sj.bbox[0] > max_x {
                break;
            }
            if si.bbox[3] + EPS < sj.bbox[1] || sj.bbox[3] + EPS < si.bbox[1] {
                continue;
            }
            if si.contour == sj.contour && mi > 1 {
                let adj_fwd = (si.index + 1) % mi == sj.index;
                let adj_rev = (sj.index + 1) % mi == si.index;
                if adj_fwd || adj_rev {
                    let (first, second) = if adj_fwd { (si, sj) } else { (sj, si) };
                    if is_retrace(first.a, first.b, second.b, EPS) {
                        return true;
                    }
                    continue;
                }
            }
            if segments_intersect(si.a, si.b, sj.a, sj.b, EPS) {
                return true;
            }
        }
    }
    false
}

#[inline]
fn cross2(o: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0])
}

#[inline]
fn is_retrace(a: [f64; 2], b: [f64; 2], c: [f64; 2], eps: f64) -> bool {
    let (u, v) = ([b[0] - a[0], b[1] - a[1]], [c[0] - b[0], c[1] - b[1]]);
    let prod = u[0].hypot(u[1]) * v[0].hypot(v[1]);
    if prod <= 1.0e-18 {
        return false;
    }
    let cross = (u[0] * v[1] - u[1] * v[0]).abs();
    let dot = u[0] * v[0] + u[1] * v[1];
    cross <= eps * prod && dot < -eps * prod
}

#[inline]
fn point_on_segment(p: [f64; 2], a: [f64; 2], b: [f64; 2], eps: f64) -> bool {
    if p[0] < a[0].min(b[0]) - eps
        || p[0] > a[0].max(b[0]) + eps
        || p[1] < a[1].min(b[1]) - eps
        || p[1] > a[1].max(b[1]) + eps
    {
        return false;
    }
    let len = (b[0] - a[0]).hypot(b[1] - a[1]);
    if len <= eps {
        (p[0] - a[0]).hypot(p[1] - a[1]) <= eps
    } else {
        cross2(a, b, p).abs() <= eps * len
    }
}

fn segments_intersect(a: [f64; 2], b: [f64; 2], c: [f64; 2], d: [f64; 2], eps: f64) -> bool {
    let (tab, tcd) = (
        eps * (b[0] - a[0]).hypot(b[1] - a[1]),
        eps * (d[0] - c[0]).hypot(d[1] - c[1]),
    );
    let (o1, o2) = (cross2(a, b, c), cross2(a, b, d));
    let (o3, o4) = (cross2(c, d, a), cross2(c, d, b));
    if ((o1 > tab && o2 < -tab) || (o1 < -tab && o2 > tab))
        && ((o3 > tcd && o4 < -tcd) || (o3 < -tcd && o4 > tcd))
    {
        return true;
    }
    point_on_segment(c, a, b, eps)
        || point_on_segment(d, a, b, eps)
        || point_on_segment(a, c, d, eps)
        || point_on_segment(b, c, d, eps)
}

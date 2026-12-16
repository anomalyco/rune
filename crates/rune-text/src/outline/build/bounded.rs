//! Budget checks and packing for closed diagram outlines.

use rune_core::shape::{DiagramPathSpec, PathBudget, PathFallbackReason};
use rune_svg::Command;

use super::{
    BoundedBuilt, Built, DiagramBuildStats, Element, MAX_BANDS, Quad, SORT_MIN, TARGET_PER_BAND,
    code, cubic_quad_error, cubic_quads_step, monotone, reverse, signed_area,
};

/// Hard upper bound on raw input commands scanned per diagram path even under huge custom budgets.
const HARD_MAX_RAW_SEGMENTS: usize = 4_096;

/// Builds a strictly closed, non-self-intersecting, budget-bounded quadratic outline record from
/// y-up `rune_svg::Command`s for opt-in monochrome solid diagram fills.
///
/// Unlike font glyph [`super::build`], open contours are rejected rather than implicitly closed,
/// CoreGraphics dilation connectors are omitted (`radius == 0`), cubic error is bounded by
/// `tolerance` without silent truncation, every row band is capped at
/// `budget.max_curves_per_band`, and record texel length is capped at
/// `budget.effective_max_record_texels()` (`<= u16::MAX`).
pub(crate) fn build_bounded_closed(
    commands: impl Iterator<Item = Command>,
    tolerance: f64,
    scale: f32,
    budget: &PathBudget,
) -> Result<BoundedBuilt, PathFallbackReason> {
    if !tolerance.is_finite() || tolerance <= 0.0 {
        return Err(PathFallbackReason::NonFiniteGeometry);
    }
    let max_raw = budget.max_total_curves.saturating_mul(4).clamp(16, HARD_MAX_RAW_SEGMENTS);
    let contours = contours_bounded(commands, tolerance, max_raw)?;
    let area = signed_area(&contours);
    if !area.is_finite() {
        return Err(PathFallbackReason::NonFiniteGeometry);
    }
    let contours = if area < 0.0 { reverse(contours) } else { contours };

    let neutral = code(0, 0) | (code(0, 0) << 4);
    let total_quads: usize = contours.iter().map(Vec::len).sum();
    let mut elements = Vec::with_capacity(total_quads.min(budget.max_total_curves));
    let mut split = Vec::with_capacity(3);
    for contour in &contours {
        for q in contour {
            if q[0] == q[2] && q[0] == q[4] && q[1] == q[3] && q[1] == q[5] {
                continue;
            }
            split.clear();
            monotone(q, &mut split);
            for &s in &split {
                if s[1] != s[3] || s[1] != s[5] {
                    if elements.len() >= budget.max_total_curves {
                        return Err(PathFallbackReason::TotalCurveBudgetExceeded);
                    }
                    elements.push(Element { q: s, code: neutral });
                }
            }
        }
    }
    if elements.is_empty() {
        return Err(PathFallbackReason::EmptyPath);
    }
    let bbox = elements.iter().fold([f64::MAX, f64::MAX, f64::MIN, f64::MIN], |b, e| {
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
    let (r, inv_h, mut buckets, max_curves_in_band, texel_count) =
        bin_bands_bounded(&elements, bbox[1], bbox[3], budget)?;
    if has_self_intersection(&contours) {
        return Err(PathFallbackReason::SelfIntersecting);
    }
    if area.abs() <= 1.0e-9 {
        return Err(PathFallbackReason::EmptyPath);
    }
    let f = |v: f64| (v as f32).to_bits();
    let mut texels = Vec::with_capacity(texel_count);
    texels.push([1, r as u32, f(bbox[1]), (inv_h as f32).to_bits()]);
    texels.resize(1 + r, [0; 4]);
    for (b, bucket) in buckets.iter_mut().enumerate() {
        if bucket.len() > SORT_MIN {
            rune_core::sort::small_sort_unstable_by(bucket, |&a, &c| {
                elements[c].x_max().total_cmp(&elements[a].x_max()).then_with(|| a.cmp(&c)).is_lt()
            });
        }
        texels[1 + b] = [texels.len() as u32, bucket.len() as u32, 0, 0];
        for &k in bucket.iter() {
            let e = &elements[k];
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

fn contours_bounded(
    commands: impl Iterator<Item = Command>,
    tolerance: f64,
    max_raw: usize,
) -> Result<Vec<Vec<Quad>>, PathFallbackReason> {
    let mut out: Vec<Vec<Quad>> = Vec::new();
    let (mut cur, mut start, mut open, mut has_seg) = ([0.0; 2], [0.0; 2], false, false);
    let mut raw_total = 0usize;
    let count_raw = |raw: &mut usize| -> Result<(), PathFallbackReason> {
        if *raw >= max_raw {
            return Err(PathFallbackReason::TotalCurveBudgetExceeded);
        }
        *raw += 1;
        Ok(())
    };
    let push_line = |out: &mut [Vec<Quad>], raw: &mut usize, a: [f64; 2], b: [f64; 2], count_zero: bool| -> Result<(), PathFallbackReason> {
        if a == b {
            return if count_zero { count_raw(raw) } else { Ok(()) };
        }
        count_raw(raw)?;
        if let Some(c) = out.last_mut() {
            c.push([a[0], a[1], (a[0] + b[0]) * 0.5, (a[1] + b[1]) * 0.5, b[0], b[1]]);
        }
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
                    out.push(Vec::new());
                }
                (cur, start, open, has_seg) = (a, a, true, false);
            }
            Command::LineTo(a) => {
                if !open {
                    return Err(PathFallbackReason::OpenContour);
                }
                let a = finite_point(a)?;
                has_seg = true;
                push_line(&mut out, &mut raw_total, cur, a, true)?;
                cur = a;
            }
            Command::QuadTo(c1, a) => {
                if !open {
                    return Err(PathFallbackReason::OpenContour);
                }
                let (c1, a) = (finite_point(c1)?, finite_point(a)?);
                has_seg = true;
                count_raw(&mut raw_total)?;
                if (a != cur || c1 != cur)
                    && let Some(c) = out.last_mut()
                {
                    c.push([cur[0], cur[1], c1[0], c1[1], a[0], a[1]]);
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
                } else if let Some(c) = out.last_mut() {
                    cubic_quads_bounded([cur, c1, c2, a], tolerance, max_raw, &mut raw_total, c)?;
                }
                cur = a;
            }
            Command::Close => {
                if open && has_seg {
                    push_line(&mut out, &mut raw_total, cur, start, false)?;
                }
                (cur, open, has_seg) = (start, false, false);
            }
        }
    }
    if open && has_seg {
        return Err(PathFallbackReason::OpenContour);
    }
    out.retain(|c| !c.is_empty());
    if out.is_empty() {
        return Err(PathFallbackReason::EmptyPath);
    }
    Ok(out)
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

#[allow(clippy::type_complexity)]
fn bin_bands_bounded(
    elements: &[Element],
    y0: f64,
    y1: f64,
    budget: &PathBudget,
) -> Result<(usize, f64, Vec<Vec<usize>>, usize, usize), PathFallbackReason> {
    if budget.max_curves_per_band == 0 {
        return Err(PathFallbackReason::BandCurveBudgetExceeded);
    }
    let n = elements.len();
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
    let mut buckets: Vec<Vec<usize>> = vec![Vec::new(); r];
    let mut max_in_band = 0usize;
    let mut total_refs = 0usize;
    for (k, e) in elements.iter().enumerate() {
        let (lo, hi) = e.y_range();
        for bucket in &mut buckets[band(lo)..=band(hi)] {
            if bucket.len() >= budget.max_curves_per_band {
                return Err(PathFallbackReason::BandCurveBudgetExceeded);
            }
            bucket.push(k);
            max_in_band = max_in_band.max(bucket.len());
            total_refs += 1;
        }
    }
    let texel_count = 1usize.saturating_add(r).saturating_add(total_refs.saturating_mul(2));
    if texel_count > budget.effective_max_record_texels() {
        return Err(PathFallbackReason::RecordOffsetOverflow);
    }
    Ok((r, inv_h, buckets, max_in_band, texel_count))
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
fn has_self_intersection(contours: &[Vec<Quad>]) -> bool {
    const MIN_LEN: f64 = 1.0e-9;
    const EPS: f64 = 1.0e-7;
    const CURVE_SUBDIVS: usize = 4;

    let mut segs: Vec<Seg> = Vec::with_capacity(contours.iter().map(Vec::len).sum());
    let mut contour_lens: Vec<usize> = Vec::with_capacity(contours.len());

    let push_seg =
        |segs: &mut Vec<Seg>, contour: usize, count: &mut usize, a: [f64; 2], b: [f64; 2]| {
            if (b[0] - a[0]).hypot(b[1] - a[1]) <= MIN_LEN {
                return;
            }
            let bbox = [a[0].min(b[0]), a[1].min(b[1]), a[0].max(b[0]), a[1].max(b[1])];
            segs.push(Seg { a, b, bbox, contour, index: *count });
            *count += 1;
        };

    for (ci, contour) in contours.iter().enumerate() {
        let mut count = 0usize;
        for q in contour {
            let mid = [(q[0] + q[4]) * 0.5, (q[1] + q[5]) * 0.5];
            let linear = (q[2] - mid[0]).hypot(q[3] - mid[1]) <= MIN_LEN;
            if linear {
                push_seg(&mut segs, ci, &mut count, [q[0], q[1]], [q[4], q[5]]);
            } else {
                let mut prev = [q[0], q[1]];
                for step in 1..=CURVE_SUBDIVS {
                    let t = step as f64 / CURVE_SUBDIVS as f64;
                    let u = 1.0 - t;
                    let cur = [
                        u * u * q[0] + 2.0 * u * t * q[2] + t * t * q[4],
                        u * u * q[1] + 2.0 * u * t * q[3] + t * t * q[5],
                    ];
                    push_seg(&mut segs, ci, &mut count, prev, cur);
                    prev = cur;
                }
            }
        }
        contour_lens.push(count);
    }

    rune_core::sort::small_sort_unstable_by(&mut segs, |x, y| x.bbox[0].total_cmp(&y.bbox[0]).is_lt());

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

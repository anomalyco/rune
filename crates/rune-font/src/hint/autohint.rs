//! Light vertical-only stem and blue-zone autohinter.
//!
//! Matches FreeType/skrifa `Target::Smooth { mode: Light }`: horizontal coordinates (`x`), linear
//! advances, and side bearings stay untouched while vertical blue zones and dominant horizontal
//! stems snap to integer pixels with monotone interpolation between aligned anchors.

use alloc::vec::Vec;

use crate::be::{F2Dot14, GlyphId, round_f32, vec_bytes};
use crate::error::FontError;
use crate::glyf::GlyphScratch;
use crate::hint::HintError;
use crate::hint::record::{RecordSink, RecordedOutline, emit_recorded, try_push};
use crate::outline::{GlyphMetrics, OutlineSink, outline_glyph_scaled};
use crate::sfnt::FontRef;

pub use crate::hint::blues::{AutoHintMetrics, BlueZone, MAX_BLUE_ZONES};

const FLAT_TOL_Y: f32 = 0.05;
const HORIZ_SLOPE: f32 = 0.125;
const MIN_SEG_LEN_X: f32 = 0.1;
const EDGE_MERGE_TOL: f32 = 0.125;
const MIN_STEM_PX: f32 = 0.05;
const MAX_STEM_EM_FRAC: f32 = 0.35;
const EXTREMUM_HALF_PAD: f32 = 0.25;
const MAX_SEGMENTS: usize = 512;
const MAX_EDGES: usize = 64;
const MAX_STEMS: usize = 32;

#[derive(Clone, Copy, Debug)]
struct HSegment {
    y: f32,
    x_min: f32,
    x_max: f32,
    is_top: bool,
    is_extremum: bool,
    edge_idx: u16,
}

#[derive(Clone, Copy, Debug, Default)]
struct HEdge {
    orig_y: f32,
    min_y: f32,
    max_y: f32,
    weight_sum: f32,
    y_weighted: f32,
    fitted_y: f32,
    is_top: bool,
    aligned: bool,
    blue_snapped: bool,
}

#[derive(Clone, Copy, Debug, Default)]
struct HStem {
    bottom: usize,
    top: usize,
    weight: f32,
}

#[derive(Clone, Copy, Debug, Default)]
struct Anchor {
    orig_y: f32,
    fitted_y: f32,
    blue_snapped: bool,
}

#[derive(Clone, Debug, Default)]
struct WorkScratch {
    contour_buf: Vec<usize>,
    segments: Vec<HSegment>,
}

/// Reusable scratch storage embedded inside [`crate::hint::HintScratch`] for light autohinting.
#[derive(Clone, Debug, Default)]
pub(crate) struct AutoHintScratch {
    recorded: RecordedOutline,
    work: WorkScratch,
}

impl AutoHintScratch {
    #[inline]
    pub(crate) const fn new() -> Self {
        Self {
            recorded: RecordedOutline::new(),
            work: WorkScratch {
                contour_buf: Vec::new(),
                segments: Vec::new(),
            },
        }
    }

    #[inline]
    pub(crate) fn allocated_bytes(&self) -> usize {
        let Self { recorded, work } = self;
        let WorkScratch {
            contour_buf,
            segments,
        } = work;
        recorded
            .allocated_bytes()
            .saturating_add(vec_bytes(contour_buf))
            .saturating_add(vec_bytes(segments))
    }
}

/// Emits a scaled glyph outline with light vertical-only autohinting for `glyf` and `CFF`/`CFF2`.
pub(crate) fn outline_glyph_autohinted(
    font: &FontRef<'_>,
    ppem: f32,
    upem: u16,
    coords: &[F2Dot14],
    metrics: &AutoHintMetrics,
    gid: GlyphId,
    scratch: &mut GlyphScratch,
    sink: &mut dyn OutlineSink,
) -> Result<GlyphMetrics, HintError> {
    let scale = ppem / f32::from(upem.max(1));
    let mut auto = core::mem::take(&mut scratch.hint.auto);
    let mut rec = RecordSink::new(&mut auto.recorded);
    let res = outline_glyph_scaled(font, gid, coords, scale, scratch, &mut rec);
    rec.flush();
    let oom = rec.oom;
    let out = match (oom, res) {
        (true, _) => Err(FontError::OutOfMemory.into()),
        (false, Err(e)) => Err(HintError::Font(e)),
        (false, Ok(mut gm)) => {
            apply_autohint(
                metrics,
                &mut auto.recorded.points,
                &auto.recorded.on_curve,
                &auto.recorded.contours,
                &mut auto.work,
            )
            .map_err(HintError::Font)?;
            gm.bbox = emit_recorded(&auto.recorded, sink);
            Ok(gm)
        }
    };
    scratch.hint.auto = auto;
    out
}

/// Applies vertical-only light autohinting in place to scaled `(x, y)` `points` grouped by
/// `(start, end)` `contours`, leaving all `x` coordinates untouched.
pub fn autohint_points(
    metrics: &AutoHintMetrics,
    points: &mut [(f32, f32)],
    on_curve: &[bool],
    contours: &[(usize, usize)],
) {
    let mut work = WorkScratch::default();
    if apply_autohint(metrics, points, on_curve, contours, &mut work).is_err() {
        work.segments.clear();
    }
}

fn apply_autohint(
    metrics: &AutoHintMetrics,
    points: &mut [(f32, f32)],
    on_curve: &[bool],
    contours: &[(usize, usize)],
    work: &mut WorkScratch,
) -> Result<(), FontError> {
    let ppem = metrics.ppem();
    let area = signed_area(points, contours);
    if points.len() < 2
        || !ppem.is_finite()
        || ppem <= 0.0
        || !area.is_finite()
        || area.abs() <= 1e-4
    {
        return Ok(());
    }
    work.segments.clear();
    for &(start, end) in contours {
        collect_segments(points, on_curve, start, end, area < 0.0, work)?;
    }
    let mut edges = [HEdge::default(); MAX_EDGES];
    let mut stems = [HStem::default(); MAX_STEMS];
    let mut anchors = [Anchor::default(); MAX_EDGES];
    let n_edges = cluster_edges(&mut work.segments, &mut edges);
    let n_stems = pair_stems(&work.segments, &edges[..n_edges], ppem, &mut stems);
    align_edges_and_stems(metrics, &mut edges[..n_edges], &mut stems[..n_stems]);
    let n_anchors = build_anchors(&edges[..n_edges], &stems[..n_stems], &mut anchors);
    if n_anchors > 0 {
        for pt in points.iter_mut().filter(|p| p.1.is_finite()) {
            pt.1 = map_y(pt.1, &anchors[..n_anchors]);
        }
    }
    Ok(())
}

fn signed_area(points: &[(f32, f32)], contours: &[(usize, usize)]) -> f32 {
    let mut sum = 0.0_f64;
    for &(start, end) in contours {
        let hi = end.min(points.len());
        if hi.saturating_sub(start) < 3 {
            continue;
        }
        for i in start..hi {
            let ((x0, y0), (x1, y1)) = (points[i], points[if i + 1 == hi { start } else { i + 1 }]);
            if x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite() {
                sum += f64::from(x0) * f64::from(y1) - f64::from(x1) * f64::from(y0);
            }
        }
    }
    sum as f32
}

#[inline]
fn same_pt(a: (f32, f32), b: (f32, f32)) -> bool {
    (a.0 - b.0).abs() <= 1e-5 && (a.1 - b.1).abs() <= 1e-5
}

fn push_seg(
    segs: &mut Vec<HSegment>,
    y: f32,
    x0: f32,
    x1: f32,
    is_top: bool,
    is_extremum: bool,
) -> Result<(), FontError> {
    if segs.len() < MAX_SEGMENTS {
        try_push(
            segs,
            HSegment {
                y,
                x_min: x0.min(x1),
                x_max: x0.max(x1),
                is_top,
                is_extremum,
                edge_idx: 0,
            },
        )?;
    }
    Ok(())
}

fn collect_segments(
    points: &[(f32, f32)],
    on_curve: &[bool],
    start: usize,
    end: usize,
    cw_outer: bool,
    work: &mut WorkScratch,
) -> Result<(), FontError> {
    if work.segments.len() >= MAX_SEGMENTS {
        return Ok(());
    }
    work.contour_buf.clear();
    for i in start..end.min(points.len()) {
        let p = points[i];
        if p.0.is_finite()
            && p.1.is_finite()
            && !work
                .contour_buf
                .last()
                .is_some_and(|&pi| same_pt(p, points[pi]))
        {
            try_push(&mut work.contour_buf, i)?;
        }
    }
    while work.contour_buf.len() >= 2
        && same_pt(
            points[work.contour_buf[0]],
            points[*work.contour_buf.last().unwrap_or(&0)],
        )
    {
        work.contour_buf.pop();
    }
    let n = work.contour_buf.len();
    for k in 0..n {
        if n < 2 || work.segments.len() >= MAX_SEGMENTS {
            break;
        }
        let (i0, i1) = (work.contour_buf[k], work.contour_buf[(k + 1) % n]);
        let (p0, p1) = (points[i0], points[i1]);
        let (dx, dy) = (p1.0 - p0.0, p1.1 - p0.1);
        if dx.abs() > MIN_SEG_LEN_X
            && (dy.abs() <= FLAT_TOL_Y || dy.abs() <= dx.abs() * HORIZ_SLOPE)
        {
            let y = if dy.abs() <= 1e-6 {
                p0.1
            } else {
                0.5 * (p0.1 + p1.1)
            };
            push_seg(
                &mut work.segments,
                y,
                p0.0,
                p1.0,
                (dx > 0.0) == cw_outer,
                false,
            )?;
        }
        if n >= 3 && on_curve.get(i0).copied().unwrap_or(true) {
            let prev = points[work.contour_buf[(k + n - 1) % n]];
            let ext = (p0.1 > prev.1 + 1e-4 && p0.1 > p1.1 + 1e-4)
                || (p0.1 < prev.1 - 1e-4 && p0.1 < p1.1 - 1e-4);
            let span_dx = p1.0 - prev.0;
            if ext && span_dx.abs() > 1e-4 {
                push_seg(
                    &mut work.segments,
                    p0.1,
                    p0.0 - EXTREMUM_HALF_PAD,
                    p0.0 + EXTREMUM_HALF_PAD,
                    (span_dx > 0.0) == cw_outer,
                    true,
                )?;
            }
        }
    }
    Ok(())
}

fn cluster_edges(segments: &mut [HSegment], edges: &mut [HEdge; MAX_EDGES]) -> usize {
    let mut count = 0usize;
    for seg in segments.iter_mut() {
        let w = (seg.x_max - seg.x_min).max(0.25);
        let (mut found, mut best) = (None, EDGE_MERGE_TOL);
        for (ei, e) in edges[..count].iter().enumerate() {
            let diff = (seg.y - e.orig_y).abs();
            if e.is_top == seg.is_top && diff <= best {
                best = diff;
                found = Some(ei);
            }
        }
        if let Some(ei) = found {
            let e = &mut edges[ei];
            e.min_y = e.min_y.min(seg.y);
            e.max_y = e.max_y.max(seg.y);
            e.weight_sum += w;
            e.y_weighted += seg.y * w;
            e.orig_y = if e.max_y - e.min_y <= 1e-6 {
                e.min_y
            } else {
                e.y_weighted / e.weight_sum
            };
            seg.edge_idx = ei as u16;
        } else if count < MAX_EDGES {
            edges[count] = HEdge {
                orig_y: seg.y,
                min_y: seg.y,
                max_y: seg.y,
                weight_sum: w,
                y_weighted: seg.y * w,
                fitted_y: seg.y,
                is_top: seg.is_top,
                ..HEdge::default()
            };
            seg.edge_idx = count as u16;
            count += 1;
        } else {
            seg.edge_idx = u16::MAX;
        }
    }
    count
}

fn edges_overlap(segments: &[HSegment], bot: usize, top: usize) -> f32 {
    let (mut best, mut any_ext) = (f32::NEG_INFINITY, false);
    for sb in segments.iter().filter(|s| usize::from(s.edge_idx) == bot) {
        for st in segments.iter().filter(|s| usize::from(s.edge_idx) == top) {
            let ov = sb.x_max.min(st.x_max) - sb.x_min.max(st.x_min);
            if ov > best {
                best = ov;
                any_ext = sb.is_extremum || st.is_extremum;
            }
        }
    }
    if best > if any_ext { -0.25 } else { 0.05 } {
        best
    } else {
        -1.0
    }
}

fn pair_stems(
    segments: &[HSegment],
    edges: &[HEdge],
    ppem: f32,
    stems: &mut [HStem; MAX_STEMS],
) -> usize {
    let max_stem = (ppem * MAX_STEM_EM_FRAC).max(3.0);
    let (mut used, mut count) = ([false; MAX_EDGES], 0usize);
    while count < MAX_STEMS {
        let (mut best_pair, mut best_score) = (None, f32::INFINITY);
        for b in 0..edges.len() {
            if used[b] || edges[b].is_top {
                continue;
            }
            for t in 0..edges.len() {
                let dist = edges[t].orig_y - edges[b].orig_y;
                if used[t] || !edges[t].is_top || dist <= MIN_STEM_PX || dist > max_stem {
                    continue;
                }
                let ov = edges_overlap(segments, b, t);
                let score = dist - 0.1 * ov.max(0.0);
                if ov >= -0.5 && score < best_score {
                    best_score = score;
                    best_pair = Some((b, t));
                }
            }
        }
        let Some((b, t)) = best_pair else {
            break;
        };
        (used[b], used[t]) = (true, true);
        stems[count] = HStem {
            bottom: b,
            top: t,
            weight: edges[b].weight_sum + edges[t].weight_sum,
        };
        count += 1;
    }
    count
}

fn align_edges_and_stems(metrics: &AutoHintMetrics, edges: &mut [HEdge], stems: &mut [HStem]) {
    for e in edges.iter_mut() {
        if let Some(target) = metrics.snap_blue(e.orig_y, e.is_top) {
            (e.fitted_y, e.aligned, e.blue_snapped) = (target, true, true);
        }
    }
    rune_alloc::sort::small_sort_unstable_by(stems, |a, b| {
        let ab = u8::from(edges[a.bottom].blue_snapped) + u8::from(edges[a.top].blue_snapped);
        let bb = u8::from(edges[b.bottom].blue_snapped) + u8::from(edges[b.top].blue_snapped);
        bb.cmp(&ab)
            .then_with(|| b.weight.total_cmp(&a.weight))
            .then_with(|| edges[a.bottom].orig_y.total_cmp(&edges[b.bottom].orig_y))
            .is_lt()
    });
    for stem in stems.iter() {
        let (b, t) = (stem.bottom, stem.top);
        let orig_w = edges[t].orig_y - edges[b].orig_y;
        let target_w = round_f32(orig_w).max(1.0);
        match (edges[b].aligned, edges[t].aligned) {
            (true, true) if edges[t].fitted_y - edges[b].fitted_y < 1.0 => {
                if edges[b].orig_y.abs() <= 0.25 || !edges[t].blue_snapped || edges[b].blue_snapped
                {
                    edges[t].fitted_y = edges[b].fitted_y + 1.0;
                } else {
                    edges[b].fitted_y = edges[t].fitted_y - 1.0;
                }
            }
            (true, false) => {
                (edges[t].fitted_y, edges[t].aligned) = (edges[b].fitted_y + target_w, true);
            }
            (false, true) => {
                (edges[b].fitted_y, edges[b].aligned) = (edges[t].fitted_y - target_w, true);
            }
            (false, false) => {
                let ref_b = interpolate_aligned(edges[b].orig_y, edges);
                let ref_mid = ref_b + 0.5 * orig_w;
                let (fb_a, ft_b) = (round_f32(ref_b), round_f32(ref_b + orig_w));
                let (fb, ft) = if (fb_a + 0.5 * target_w - ref_mid).abs()
                    <= (ft_b - 0.5 * target_w - ref_mid).abs()
                {
                    (fb_a, fb_a + target_w)
                } else {
                    (ft_b - target_w, ft_b)
                };
                edges[b].fitted_y = fb;
                edges[b].aligned = true;
                edges[t].fitted_y = ft;
                edges[t].aligned = true;
            }
            (true, true) => {}
        }
    }
}

fn interpolate_aligned(y: f32, edges: &[HEdge]) -> f32 {
    let (mut below, mut above): (Option<(f32, f32)>, Option<(f32, f32)>) = (None, None);
    for e in edges.iter().filter(|e| e.aligned) {
        if e.orig_y <= y && below.is_none_or(|b| e.orig_y > b.0) {
            below = Some((e.orig_y, e.fitted_y));
        }
        if e.orig_y >= y && above.is_none_or(|a| e.orig_y < a.0) {
            above = Some((e.orig_y, e.fitted_y));
        }
    }
    match (below, above) {
        (Some(b), Some(a)) if a.0 - b.0 > 1e-6 => b.1 + (y - b.0) / (a.0 - b.0) * (a.1 - b.1),
        (Some(b), _) => y + (b.1 - b.0),
        (None, Some(a)) => y + (a.1 - a.0),
        (None, None) => y,
    }
}

fn build_anchors(edges: &[HEdge], stems: &[HStem], anchors: &mut [Anchor; MAX_EDGES]) -> usize {
    let (mut order, mut n) = ([0u8; MAX_EDGES], 0usize);
    for (ei, e) in edges.iter().enumerate() {
        if e.aligned && e.orig_y.is_finite() && e.fitted_y.is_finite() {
            order[n] = ei as u8;
            n += 1;
        }
    }
    rune_alloc::sort::small_sort_unstable_by(&mut order[..n], |&a, &b| {
        edges[usize::from(a)]
            .orig_y
            .total_cmp(&edges[usize::from(b)].orig_y)
            .is_lt()
    });
    let (mut edge_to_anchor, mut write) = ([u8::MAX; MAX_EDGES], 0usize);
    for &ei_u8 in &order[..n] {
        let ei = usize::from(ei_u8);
        let e = edges[ei];
        if write > 0 && e.orig_y - anchors[write - 1].orig_y <= 1e-4 {
            let prev = &mut anchors[write - 1];
            if e.blue_snapped && !prev.blue_snapped {
                (prev.fitted_y, prev.blue_snapped) = (e.fitted_y, true);
            } else if e.blue_snapped == prev.blue_snapped {
                prev.fitted_y = 0.5 * (prev.fitted_y + e.fitted_y);
            }
            edge_to_anchor[ei] = (write - 1) as u8;
        } else {
            anchors[write] = Anchor {
                orig_y: e.orig_y,
                fitted_y: e.fitted_y,
                blue_snapped: e.blue_snapped,
            };
            edge_to_anchor[ei] = write as u8;
            write += 1;
        }
    }
    let mut stem_bot = [u8::MAX; MAX_EDGES];
    for s in stems {
        let (ab, at) = (edge_to_anchor[s.bottom], edge_to_anchor[s.top]);
        if ab != u8::MAX && at != u8::MAX && ab < at {
            let slot = &mut stem_bot[usize::from(at)];
            if *slot == u8::MAX || ab > *slot {
                *slot = ab;
            }
        }
    }
    for i in 1..write {
        let mut y = anchors[i].fitted_y.max(anchors[i - 1].fitted_y);
        if stem_bot[i] != u8::MAX {
            y = y.max(anchors[usize::from(stem_bot[i])].fitted_y + 1.0);
        }
        anchors[i].fitted_y = y;
    }
    write
}

fn map_y(y: f32, anchors: &[Anchor]) -> f32 {
    let idx = anchors.partition_point(|a| a.orig_y < y);
    if idx == 0 {
        y + (anchors[0].fitted_y - anchors[0].orig_y)
    } else if idx >= anchors.len() {
        let last = anchors[anchors.len() - 1];
        y + (last.fitted_y - last.orig_y)
    } else {
        let (a0, a1) = (anchors[idx - 1], anchors[idx]);
        let span = a1.orig_y - a0.orig_y;
        if span <= 1e-6 {
            a0.fitted_y
        } else {
            a0.fitted_y + (y - a0.orig_y) / span * (a1.fitted_y - a0.fitted_y)
        }
    }
}

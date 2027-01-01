//! Emits solid triangles, linear strips, and radial rings for a gradient-filled mesh.

use std::f32::consts::{PI, TAU};

use super::{
    AREA_EPS, BandFill, ClipPoly, ClipVert, GradientScratch, MAX_CACHED_BANDS, MAX_LINEAR_CUTS,
    MAX_RADIAL_RINGS, MAX_RADIAL_SECTORS, MIN_RADIAL_SECTORS, PolyClip, PolyVert,
    clip_poly_halfplane_poly,
    clip_poly_t, coincident, max_channel_diff, origin_dist_to_tri, sample_premul,
};
use crate::render::{Instance, KIND_TRIANGLE};

#[inline]
#[allow(clippy::too_many_arguments)]
fn emit_tri(out: &mut Vec<Instance>, a: [f32; 2], b: [f32; 2], c: [f32; 2], aa: u32, fill: [f32; 4], clip: [f32; 4], packed_fade: [u32; 4]) {
    if fill[3] <= 0.0005 { return; }
    let area2 = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
    if !area2.is_finite() || area2.abs() < AREA_EPS { return; }
    let (x0, y0) = (a[0].min(b[0]).min(c[0]), a[1].min(b[1]).min(c[1]));
    let (x1, y1) = (a[0].max(b[0]).max(c[0]), a[1].max(b[1]).max(c[1]));
    out.push(Instance {
        rect: [x0, y0, x1 - x0, y1 - y0],
        radii: [a[0], a[1], b[0], b[1]],
        fill,
        border: [0.0; 4],
        params: [aa as f32, KIND_TRIANGLE, 0.0, 1.0],
        uv: [c[0], c[1], 0.0, 0.0],
        clip,
        fade: packed_fade,
    });
}

#[doc(hidden)] pub fn emit_solid_mesh(out: &mut Vec<Instance>, pts_px: &[[f32; 2]], tris: &[([usize; 3], u32)], fill: [f32; 4], clip: [f32; 4], packed_fade: [u32; 4]) {
    if fill[3] <= 0.0005 { return; }
    for &([ia, ib, ic], aa) in tris {
        emit_tri(out, pts_px[ia], pts_px[ib], pts_px[ic], aa, fill, clip, packed_fade);
    }
}

#[allow(clippy::too_many_arguments)]
fn build_cuts_into(stops: &[(f32, [f32; 4])], span_px: f32, max_cuts: usize, min_band_px: f32, color_res: f32, prepend_zero: bool, raw_steps: &mut Vec<usize>, cuts: &mut Vec<f32>) {
    raw_steps.clear();
    raw_steps.reserve(stops.len().saturating_sub(1));
    let mut total_steps = 0usize;
    for w in stops.windows(2) {
        let (t0, c0) = w[0];
        let (t1, c1) = w[1];
        let dt = t1 - t0;
        if dt <= 1e-6 {
            raw_steps.push(0usize);
            continue;
        }
        let diff = max_channel_diff(c0, c1);
        let steps = if diff <= 1e-4 {
            1
        } else {
            let by_color = (diff * color_res).ceil() as usize;
            let by_px = ((dt * span_px) / min_band_px).ceil() as usize;
            by_color.min(by_px).clamp(1, max_cuts)
        };
        total_steps += steps;
        raw_steps.push(steps);
    }
    let scale = if total_steps > max_cuts { max_cuts as f32 / total_steps as f32 } else { 1.0 };
    cuts.clear();
    let emit_zero = prepend_zero && stops.first().is_some_and(|s| s.0 > 1e-6);
    cuts.reserve(total_steps.min(max_cuts) + stops.len() + 2 + usize::from(emit_zero));
    if emit_zero {
        cuts.push(0.0);
    }
    cuts.push(stops[0].0);
    for (w, &steps) in stops.windows(2).zip(raw_steps.iter()) {
        let (t0, t1) = (w[0].0, w[1].0);
        if steps == 0 {
            continue;
        }
        let n = ((steps as f32 * scale).round() as usize).max(1);
        for j in 1..=n {
            let v = t0 + (t1 - t0) * (j as f32 / n as f32);
            if cuts.last().is_none_or(|&prev| v > prev + 1e-6) {
                cuts.push(v);
            }
        }
    }
    let last_t = stops[stops.len() - 1].0;
    if cuts.last().is_none_or(|&prev| last_t > prev + 1e-6) {
        cuts.push(last_t);
    }
}

fn emit_clip_fan(out: &mut Vec<Instance>, poly: &[ClipVert], fill: [f32; 4], clip: [f32; 4], packed_fade: [u32; 4]) {
    if poly.len() < 3 || fill[3] <= 0.0005 { return; }
    let last = poly.len() - 1;
    for j in 1..last {
        let aa = ((j == 1 && poly[0].edge_aa) as u32)
            | ((poly[j].edge_aa as u32) << 1)
            | (((j + 1 == last && poly[last].edge_aa) as u32) << 2);
        emit_tri(out, poly[0].p, poly[j].p, poly[j + 1].p, aa, fill, clip, packed_fade);
    }
}

#[inline]
fn sample_linear_band(stops: &[(f32, [f32; 4])], lo: f32, hi: f32, k: usize, band_fills: &mut [BandFill]) -> Option<[f32; 4]> {
    if let Some(slot) = band_fills.get_mut(k) {
        return match *slot {
            BandFill::Visible(fill) => Some(fill),
            BandFill::Transparent => None,
            BandFill::Uncomputed => {
                let fill = sample_premul(stops, (lo + hi) * 0.5);
                if fill[3] <= 0.0005 { *slot = BandFill::Transparent; None } else { *slot = BandFill::Visible(fill); Some(fill) }
            }
        };
    }
    let fill = sample_premul(stops, (lo + hi) * 0.5);
    if fill[3] <= 0.0005 { None } else { Some(fill) }
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn push_linear(out: &mut Vec<Instance>, scratch: &mut GradientScratch, tris: &[([usize; 3], u32)], p0: [f32; 2], p1: [f32; 2], stops: &[(f32, [f32; 4])], clip: [f32; 4], packed_fade: [u32; 4]) {
    let pts_px = scratch.pts_px.as_slice();
    let axis = [p1[0] - p0[0], p1[1] - p0[1]];
    let len_sq = axis[0] * axis[0] + axis[1] * axis[1];
    if !len_sq.is_finite() || len_sq <= 1e-8 {
        emit_solid_mesh(out, pts_px, tris, stops[stops.len() - 1].1, clip, packed_fade);
        return;
    }
    let len_px = len_sq.sqrt();
    let inv_len_sq = 1.0 / len_sq;
    scratch.t_vals.clear();
    scratch.t_vals.reserve(pts_px.len());
    scratch.t_vals.extend(
        pts_px.iter().map(|&p| ((p[0] - p0[0]) * axis[0] + (p[1] - p0[1]) * axis[1]) * inv_len_sq),
    );
    build_cuts_into(stops, len_px, MAX_LINEAR_CUTS, 2.0, 96.0, false, &mut scratch.raw_steps, &mut scratch.cuts);
    let t_vals = scratch.t_vals.as_slice();
    let cuts = scratch.cuts.as_slice();
    let t_first = cuts[0];
    let t_last = cuts[cuts.len() - 1];
    let first_fill = stops[0].1;
    let last_fill = stops[stops.len() - 1].1;
    let first_transparent = first_fill[3] <= 0.0005;
    let last_transparent = last_fill[3] <= 0.0005;
    let band_count = cuts.len().saturating_sub(1);
    let band_fills = &mut scratch.band_fills;
    band_fills.clear();
    let cache_bands = if tris.len() > 1 { band_count.min(MAX_CACHED_BANDS) } else { 0 };

    let mut buf_a = ClipPoly::new();
    let mut buf_b = ClipPoly::new();

    for &([ia, ib, ic], aa) in tris {
        let (a, b, c) = (pts_px[ia], pts_px[ib], pts_px[ic]);
        let (ta, tb, tc) = (t_vals[ia], t_vals[ib], t_vals[ic]);
        if !ta.is_finite() || !tb.is_finite() || !tc.is_finite() { continue; }
        let t_min = ta.min(tb).min(tc);
        let t_max = ta.max(tb).max(tc);
        if t_max <= t_first {
            emit_tri(out, a, b, c, aa, first_fill, clip, packed_fade);
            continue;
        }
        if t_min >= t_last {
            emit_tri(out, a, b, c, aa, last_fill, clip, packed_fade);
            continue;
        }
        let base = [
            ClipVert { p: a, t: ta, edge_aa: (aa & 1) != 0 },
            ClipVert { p: b, t: tb, edge_aa: (aa & 2) != 0 },
            ClipVert { p: c, t: tc, edge_aa: (aa & 4) != 0 },
        ];
        let base_clean = !coincident(a, b) && !coincident(b, c) && !coincident(c, a);
        if t_min < t_first && !first_transparent {
            clip_poly_t(&base, &mut buf_a, t_first, false);
            emit_clip_fan(out, buf_a.as_slice(), first_fill, clip, packed_fade);
        }
        if cache_bands > 0 && band_fills.is_empty() {
            band_fills.resize(cache_bands, BandFill::Uncomputed);
        }
        let start_seg = cuts.partition_point(|&v| v <= t_min).saturating_sub(1);
        for k in start_seg..band_count {
            let lo = cuts[k];
            let hi = cuts[k + 1];
            if lo >= t_max { break; }
            if hi <= t_min { continue; }
            let Some(fill) = sample_linear_band(stops, lo, hi, k, band_fills) else { continue; };
            let within_hi = t_max <= hi && lo <= hi;
            if t_min >= lo && base_clean {
                if within_hi {
                    emit_tri(out, a, b, c, aa & 7, fill, clip, packed_fade);
                    break;
                }
                clip_poly_t(&base, &mut buf_b, hi, false);
                emit_clip_fan(out, buf_b.as_slice(), fill, clip, packed_fade);
            } else {
                let lo_clean = clip_poly_t(&base, &mut buf_a, lo, true);
                if buf_a.as_slice().len() < 3 {
                    if within_hi { break; }
                    continue;
                }
                if within_hi && lo_clean {
                    emit_clip_fan(out, buf_a.as_slice(), fill, clip, packed_fade);
                    break;
                }
                clip_poly_t(buf_a.as_slice(), &mut buf_b, hi, false);
                emit_clip_fan(out, buf_b.as_slice(), fill, clip, packed_fade);
            }
        }
        if t_max > t_last && !last_transparent {
            clip_poly_t(&base, &mut buf_a, t_last, true);
            emit_clip_fan(out, buf_a.as_slice(), last_fill, clip, packed_fade);
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn push_radial(out: &mut Vec<Instance>, scratch: &mut GradientScratch, tris: &[([usize; 3], u32)], center_px: [f32; 2], u_px: [f32; 2], v_px: [f32; 2], stops: &[(f32, [f32; 4])], clip: [f32; 4], packed_fade: [u32; 4]) {
    push_radial_focal(out, scratch, tris, center_px, None, u_px, v_px, stops, clip, packed_fade);
}

#[allow(clippy::too_many_arguments)]
pub(super) fn push_radial_focal(out: &mut Vec<Instance>, scratch: &mut GradientScratch, tris: &[([usize; 3], u32)], center_px: [f32; 2], focal_px: Option<[f32; 2]>, u_px: [f32; 2], v_px: [f32; 2], stops: &[(f32, [f32; 4])], clip: [f32; 4], packed_fade: [u32; 4]) {
    let pts_px = scratch.pts_px.as_slice();
    let det = u_px[0] * v_px[1] - u_px[1] * v_px[0];
    if !det.is_finite() || det.abs() <= 1e-6 {
        emit_solid_mesh(out, pts_px, tris, stops[stops.len() - 1].1, clip, packed_fade);
        return;
    }
    let inv_det = 1.0 / det;
    let to_norm = |p: [f32; 2]| -> [f32; 2] {
        let dx = p[0] - center_px[0];
        let dy = p[1] - center_px[1];
        [(v_px[1] * dx - v_px[0] * dy) * inv_det, (-u_px[1] * dx + u_px[0] * dy) * inv_det]
    };
    scratch.norm_pts.clear();
    scratch.norm_pts.reserve(pts_px.len());
    scratch.norm_pts.extend(pts_px.iter().map(|&p| to_norm(p)));
    let norm_pts = scratch.norm_pts.as_slice();
    let max_r = norm_pts
        .iter()
        .map(|&q| q[0].hypot(q[1]))
        .filter(|r| r.is_finite())
        .fold(0.0f32, f32::max);

    let radius_px = u_px[0].hypot(u_px[1]).max(v_px[0].hypot(v_px[1]));
    let sectors = ((radius_px * 0.4).ceil() as usize).clamp(MIN_RADIAL_SECTORS, MAX_RADIAL_SECTORS);
    let inv_cos_half = 1.0 / (PI / sectors as f32).cos();

    build_cuts_into(stops, radius_px, MAX_RADIAL_RINGS, 3.0, 48.0, true, &mut scratch.raw_steps, &mut scratch.cuts);
    let inner_end = scratch.cuts[scratch.cuts.len() - 1];
    if max_r > inner_end {
        scratch.cuts.push((max_r * inv_cos_half) * 1.02 + 1.0);
    }
    let cuts = scratch.cuts.as_slice();

    let mut dirs = [[0.0f32; 2]; MAX_RADIAL_SECTORS];
    for (j, dir) in dirs[..sectors].iter_mut().enumerate() {
        let a = TAU * (j as f32 / sectors as f32);
        let (s, c) = a.sin_cos();
        *dir = [c * u_px[0] + s * v_px[0], c * u_px[1] + s * v_px[1]];
    }
    let (focal_origin, has_focal) = match focal_px {
        Some(fp) if fp[0].is_finite() && fp[1].is_finite() => {
            let mut fn_pt = to_norm(fp);
            let flen = fn_pt[0].hypot(fn_pt[1]);
            if flen > 1e-4 && flen.is_finite() {
                if flen > 0.99 {
                    let s = 0.99 / flen;
                    fn_pt = [fn_pt[0] * s, fn_pt[1] * s];
                }
                ([
                    center_px[0] + fn_pt[0] * u_px[0] + fn_pt[1] * v_px[0],
                    center_px[1] + fn_pt[0] * u_px[1] + fn_pt[1] * v_px[1],
                ], true)
            } else {
                (center_px, false)
            }
        }
        _ => (center_px, false),
    };
    let ring_pt = |r: f32, j: usize| -> [f32; 2] {
        let d = dirs[j];
        if has_focal && r < 1.0 {
            let fw = 1.0 - r;
            let cx = center_px[0] + (focal_origin[0] - center_px[0]) * fw;
            let cy = center_px[1] + (focal_origin[1] - center_px[1]) * fw;
            [cx + r * d[0], cy + r * d[1]]
        } else {
            [center_px[0] + r * d[0], center_px[1] + r * d[1]]
        }
    };

    let last_fill = stops[stops.len() - 1].1;
    let mut buf_a = PolyClip::new();
    let mut buf_b = PolyClip::new();

    for &([ia, ib, ic], aa) in tris {
        let (a, mut b, mut c) = (pts_px[ia], pts_px[ib], pts_px[ic]);
        let (qa, qb, qc) = (norm_pts[ia], norm_pts[ib], norm_pts[ic]);
        let area2 = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
        if !area2.is_finite() || area2.abs() < AREA_EPS {
            continue;
        }
        // Orient triangle CCW in pixel space (positive cross product) for consistent half-planes.
        let (aa_ab, aa_bc, aa_ca) = if area2 < 0.0 {
            std::mem::swap(&mut b, &mut c);
            ((aa & 4) != 0, (aa & 2) != 0, (aa & 1) != 0)
        } else {
            ((aa & 1) != 0, (aa & 2) != 0, (aa & 4) != 0)
        };
        let tri_r_min = origin_dist_to_tri(qa, qb, qc);
        if tri_r_min >= (if has_focal { inner_end.max(1.0) } else { inner_end }) {
            let tri_aa = (aa_ab as u32) | ((aa_bc as u32) << 1) | ((aa_ca as u32) << 2);
            emit_tri(out, a, b, c, tri_aa, last_fill, clip, packed_fade);
            continue;
        }
        let tri_r_max = qa[0].hypot(qa[1]).max(qb[0].hypot(qb[1])).max(qc[0].hypot(qc[1]));
        let (tx0, ty0) = (a[0].min(b[0]).min(c[0]), a[1].min(b[1]).min(c[1]));
        let (tx1, ty1) = (a[0].max(b[0]).max(c[0]), a[1].max(b[1]).max(c[1]));

        for m in 0..cuts.len() - 1 {
            let r_in = cuts[m];
            let r_out = cuts[m + 1];
            if !has_focal && (tri_r_max < r_in || tri_r_min > r_out * inv_cos_half) {
                continue;
            }
            let fill = if r_in >= inner_end { last_fill } else { sample_premul(stops, (r_in + r_out) * 0.5) };
            if fill[3] <= 0.0005 {
                continue;
            }
            for j in 0..sectors {
                let jn = (j + 1) % sectors;
                let (cell_buf, cell_len) = if r_in <= 1e-6 {
                    (
                        [
                            PolyVert { p: focal_origin, edge_aa: false },
                            PolyVert { p: ring_pt(r_out, j), edge_aa: false },
                            PolyVert { p: ring_pt(r_out, jn), edge_aa: false },
                            PolyVert::default(),
                        ],
                        3,
                    )
                } else {
                    (
                        [
                            PolyVert { p: ring_pt(r_in, j), edge_aa: false },
                            PolyVert { p: ring_pt(r_out, j), edge_aa: false },
                            PolyVert { p: ring_pt(r_out, jn), edge_aa: false },
                            PolyVert { p: ring_pt(r_in, jn), edge_aa: false },
                        ],
                        4,
                    )
                };
                let cell = &cell_buf[..cell_len];
                let (mut cx0, mut cy0, mut cx1, mut cy1) =
                    (f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
                for v in cell {
                    cx0 = cx0.min(v.p[0]);
                    cy0 = cy0.min(v.p[1]);
                    cx1 = cx1.max(v.p[0]);
                    cy1 = cy1.max(v.p[1]);
                }
                if cx1 < tx0 || cx0 > tx1 || cy1 < ty0 || cy0 > ty1 {
                    continue;
                }
                clip_poly_halfplane_poly(cell, &mut buf_a, a, b, aa_ab);
                if buf_a.as_slice().len() < 3 {
                    continue;
                }
                clip_poly_halfplane_poly(buf_a.as_slice(), &mut buf_b, b, c, aa_bc);
                if buf_b.as_slice().len() < 3 {
                    continue;
                }
                clip_poly_halfplane_poly(buf_b.as_slice(), &mut buf_a, c, a, aa_ca);
                let clipped = buf_a.as_slice();
                if clipped.len() < 3 {
                    continue;
                }
                let last = clipped.len() - 1;
                for k in 1..last {
                    let tri_aa = ((k == 1 && clipped[0].edge_aa) as u32)
                        | ((clipped[k].edge_aa as u32) << 1)
                        | (((k + 1 == last && clipped[last].edge_aa) as u32) << 2);
                    emit_tri(out, clipped[0].p, clipped[k].p, clipped[k + 1].p, tri_aa, fill, clip, packed_fade);
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "mesh_tests.rs"]
mod tests;

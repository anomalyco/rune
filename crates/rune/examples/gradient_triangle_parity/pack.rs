//! Experimental 128-byte banded 2-stop gradient `Instance` packing and hybrid emitter.

use std::collections::HashMap;
use std::mem::size_of;

use rune::render::{Instance, KIND_TRIANGLE};
use rune::shape::{Op, Shape, triangulate};

use crate::classify::{
    RejectCounts, RejectReason, classify_ear, cut_precision_tol_px, segment_hits_pixel_center,
};
use crate::legacy::{
    AREA_EPS, MAX_LINEAR_CUTS, build_linear_cuts, emit_legacy_ear, emit_solid_tri,
    max_channel_diff, premul, quantize_px, resolve_linear_axis, tri_area2,
};

const BANDED_MODE_BIT: u32 = 1 << 3;
const BANDED_OUTER_CLAMP_BIT: u32 = 1 << 4;
const BANDED_CONTINUOUS_BIT: u32 = 1 << 5;
const BANDED_COUNT_SHIFT: u32 = 6;

const _: () = {
    assert!(size_of::<Instance>() == 128);
    let max_encoded = ((MAX_LINEAR_CUTS as u32) << BANDED_COUNT_SHIFT) | 0x3F;
    assert!(max_encoded < (1 << 24), "params.x encoding must be exact in f32");
};

/// Encodes AA mask (bits 0..3), experimental mode bit (bit 3), outer-stop clamp bit (bit 4),
/// continuous control bit (bit 5), and band count `1..=256` (bits 6..15) into an exact `f32`.
/// Ordinary legacy solid triangles keep `params.x` in `0.0..=7.0` (mode bit 0).
#[inline]
pub fn encode_banded_params(aa: u32, bands: usize, outer_clamp: bool, continuous: bool) -> f32 {
    let clamped_bands = bands.clamp(1, MAX_LINEAR_CUTS) as u32;
    let bits = (aa & 7)
        | BANDED_MODE_BIT
        | (u32::from(outer_clamp) * BANDED_OUTER_CLAMP_BIT)
        | (u32::from(continuous) * BANDED_CONTINUOUS_BIT)
        | (clamped_bands << BANDED_COUNT_SHIFT);
    bits as f32
}

/// Emission mode for the parity harness.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EmitMode {
    /// Conservative eligibility gate: eligible ears emit 1 banded `Instance`; ineligible ears
    /// route to exact legacy CPU-banded `Instance`s in original painter order.
    GatedHybrid,
    /// Diagnostic ungated probe: force every non-degenerate 2-stop linear ear onto 1 banded
    /// `Instance` to expose which stress geometries require the conservative gate.
    UngatedAll,
    /// Continuous gradient control (`u = clamp(t, 0, 1)`): diverges from legacy CPU banding
    /// (`0.125` vs `0.0625` on the 8 px black-to-white ramp) to verify the diff oracle fires.
    ContinuousControl,
}

/// Statistics produced while packing a shape or batch of shapes.
#[derive(Clone, Copy, Debug, Default)]
pub struct EmitStats {
    /// Total non-degenerate triangulated ears inspected.
    pub ears_total: usize,
    /// Ears eligible for 1-instance banded GPU rendering.
    pub ears_eligible: usize,
    /// Ears lying completely outside `[0, 1]` that already emit <= 1 solid triangle in legacy.
    pub ears_solid_outer: usize,
    /// Ears routed to legacy CPU-banded fallback.
    pub ears_fallback: usize,
    /// Legacy triangle count computed for the eligible ears alone (`T_eligible_legacy`).
    pub legacy_tris_for_eligible: usize,
    /// Legacy triangle count across all ears (`T_legacy_check`).
    pub legacy_tris_total: usize,
    /// Fallback triangle instances emitted for ineligible ears.
    pub fallback_tris_emitted: usize,
    /// Total instances emitted into the candidate stream (`E_eligible + solid_outer + fallback`).
    pub emitted_total: usize,
    /// Rejection breakdown for ineligible ears.
    pub rejects: RejectCounts,
}

impl EmitStats {
    pub fn add_assign(&mut self, other: &Self) {
        self.ears_total += other.ears_total;
        self.ears_eligible += other.ears_eligible;
        self.ears_solid_outer += other.ears_solid_outer;
        self.ears_fallback += other.ears_fallback;
        self.legacy_tris_for_eligible += other.legacy_tris_for_eligible;
        self.legacy_tris_total += other.legacy_tris_total;
        self.fallback_tris_emitted += other.fallback_tris_emitted;
        self.emitted_total += other.emitted_total;
        self.rejects.add_assign(&other.rejects);
    }

    pub fn eligible_pct(&self) -> f64 {
        let denom = self.ears_eligible + self.ears_fallback;
        if denom == 0 { 100.0 } else { (self.ears_eligible as f64 / denom as f64) * 100.0 }
    }
}

#[inline]
fn emit_banded_tri(
    out: &mut Vec<Instance>,
    a: [f32; 2],
    b: [f32; 2],
    c: [f32; 2],
    aa: u32,
    c0: [f32; 4],
    c1: [f32; 4],
    p0: [f32; 2],
    axis: [f32; 2],
    bands: usize,
    outer_clamp: bool,
    continuous: bool,
    clip: [f32; 4],
    packed_fade: [u32; 4],
) {
    let area2 = tri_area2(a, b, c);
    if !area2.is_finite() || area2.abs() < AREA_EPS {
        return;
    }
    let (x0, y0) = (a[0].min(b[0]).min(c[0]), a[1].min(b[1]).min(c[1]));
    let (x1, y1) = (a[0].max(b[0]).max(c[0]), a[1].max(b[1]).max(c[1]));
    out.push(Instance {
        rect: [x0, y0, x1 - x0, y1 - y0],
        radii: [a[0], a[1], b[0], b[1]],
        fill: c0,
        border: c1,
        params: [encode_banded_params(aa, bands, outer_clamp, continuous), KIND_TRIANGLE, axis[0], axis[1]],
        uv: [c[0], c[1], p0[0], p0[1]],
        clip,
        fade: packed_fade,
    });
}

/// Packs all `Op::FillGradient` operations in `shape` into `out` under `mode`, returning
/// exact ear eligibility, triangle reduction, and fallback statistics.
pub fn emit_shape_banded(
    out: &mut Vec<Instance>,
    shape: &Shape,
    origin: [f32; 2],
    k: [f32; 2],
    quantize: bool,
    opacity: f32,
    srgb: bool,
    clip: [f32; 4],
    packed_fade: [u32; 4],
    mode: EmitMode,
) -> EmitStats {
    let mut stats = EmitStats::default();
    let at = |p: [f32; 2]| {
        if quantize {
            [origin[0] + quantize_px(p[0] * k[0]), origin[1] + quantize_px(p[1] * k[1])]
        } else {
            [origin[0] + p[0] * k[0], origin[1] + p[1] * k[1]]
        }
    };

    for op in &shape.ops {
        let Op::FillGradient { points, gradient } = op else { continue };
        let gradient = shape.gradient(*gradient);
        if points.len() < 3 || gradient.is_empty() {
            continue;
        }
        let tris = triangulate(points);
        if tris.is_empty() {
            continue;
        }
        let stops: Vec<(f32, [f32; 4])> =
            gradient.stops().iter().map(|&(t, c)| (t, premul(c, opacity, srgb))).collect();
        if stops.iter().all(|(_, c)| c[3] <= 0.0005) {
            continue;
        }
        let pts_px: Vec<[f32; 2]> = points.iter().map(|&p| at(p)).collect();
        let uniform = stops.windows(2).all(|w| max_channel_diff(w[0].1, w[1].1) <= 1e-4);
        if uniform {
            for &([ia, ib, ic], aa) in &tris {
                let before = out.len();
                emit_solid_tri(out, pts_px[ia], pts_px[ib], pts_px[ic], aa, stops[0].1, clip, packed_fade);
                let added = out.len() - before;
                stats.ears_total += 1;
                stats.ears_solid_outer += 1;
                stats.legacy_tris_total += added;
                stats.emitted_total += added;
            }
            continue;
        }

        let Some((p0, p1)) = resolve_linear_axis(points, &at, gradient) else {
            for _ in &tris {
                stats.ears_total += 1;
                stats.ears_fallback += 1;
                stats.rejects.bump(RejectReason::NotLinear);
            }
            continue;
        };
        let axis = [p1[0] - p0[0], p1[1] - p0[1]];
        let len_sq = axis[0] * axis[0] + axis[1] * axis[1];
        if !len_sq.is_finite() || len_sq <= 1e-8 || !p0[0].is_finite() || !p0[1].is_finite() {
            let last_fill = stops[stops.len() - 1].1;
            for &([ia, ib, ic], aa) in &tris {
                let before = out.len();
                emit_solid_tri(out, pts_px[ia], pts_px[ib], pts_px[ic], aa, last_fill, clip, packed_fade);
                let added = out.len() - before;
                stats.ears_total += 1;
                stats.ears_fallback += 1;
                stats.rejects.bump(RejectReason::DegenerateAxis);
                stats.legacy_tris_total += added;
                stats.fallback_tris_emitted += added;
                stats.emitted_total += added;
            }
            continue;
        }

        let len_px = len_sq.sqrt();
        let inv_len_sq = 1.0 / len_sq;
        let t_vals: Vec<f32> = pts_px
            .iter()
            .map(|&p| ((p[0] - p0[0]) * axis[0] + (p[1] - p0[1]) * axis[1]) * inv_len_sq)
            .collect();
        let cuts = build_linear_cuts(&stops, len_px);
        let bands = cuts.len().saturating_sub(1);
        let two_stop_01 = stops.len() == 2
            && stops[0].0 == 0.0
            && stops[1].0 == 1.0
            && stops[0].1.iter().all(|v| v.is_finite())
            && stops[1].1.iter().all(|v| v.is_finite())
            && bands >= 1
            && bands <= MAX_LINEAR_CUTS;

        #[derive(Clone, Copy)]
        enum EarPlan {
            Skip,
            SolidOuter([f32; 4]),
            Eligible { outer_clamp: bool },
            Fallback(RejectReason),
        }

        let mut plans = Vec::with_capacity(tris.len());
        for &([ia, ib, ic], aa) in &tris {
            let (a, b, c) = (pts_px[ia], pts_px[ib], pts_px[ic]);
            let (ta, tb, tc) = (t_vals[ia], t_vals[ib], t_vals[ic]);
            let area2 = tri_area2(a, b, c);
            if !ta.is_finite() || !tb.is_finite() || !tc.is_finite() || !area2.is_finite() || area2.abs() < AREA_EPS {
                plans.push(EarPlan::Skip);
                continue;
            }
            stats.ears_total += 1;
            let t_min = ta.min(tb).min(tc);
            let t_max = ta.max(tb).max(tc);
            let t_first = cuts[0];
            let t_last = cuts[cuts.len() - 1];
            if t_max <= t_first {
                plans.push(EarPlan::SolidOuter(stops[0].1));
                continue;
            }
            if t_min >= t_last {
                plans.push(EarPlan::SolidOuter(stops[stops.len() - 1].1));
                continue;
            }
            if !two_stop_01 {
                plans.push(EarPlan::Fallback(RejectReason::StopLayout));
                continue;
            }
            match mode {
                EmitMode::UngatedAll | EmitMode::ContinuousControl => {
                    plans.push(EarPlan::Eligible { outer_clamp: t_min < 0.0 || t_max > 1.0 });
                }
                EmitMode::GatedHybrid => {
                    match classify_ear(a, b, c, aa, ta, tb, tc, p0, axis, len_sq, len_px, &cuts, &stops) {
                        Ok(()) => plans.push(EarPlan::Eligible { outer_clamp: false }),
                        Err(reason) => plans.push(EarPlan::Fallback(reason)),
                    }
                }
            }
        }

        // Mixed-boundary shared-hard-edge check (GatedHybrid only): if a cut-crossing hard edge
        // shared between an eligible ear and a fallback ear passes within the ULP-scaled precision
        // tolerance of a pixel centre, demote the eligible partner to prevent `owns(A,C)` vs
        // `owns(A,M)` drift.
        if mode == EmitMode::GatedHybrid && cuts.len() > 2 {
            let interior_cuts = &cuts[1..cuts.len() - 1];
            loop {
                let mut hard_edges: HashMap<(usize, usize), (bool, bool)> = HashMap::new();
                for (&([ia, ib, ic], aa), &plan) in tris.iter().zip(plans.iter()) {
                    let is_elig = matches!(plan, EarPlan::Eligible { .. });
                    let is_fb = matches!(plan, EarPlan::Fallback(_));
                    if !is_elig && !is_fb {
                        continue;
                    }
                    for (u, v, bit) in [(ia, ib, 1u32), (ib, ic, 2u32), (ic, ia, 4u32)] {
                        if (aa & bit) != 0 {
                            continue;
                        }
                        let key = if u < v { (u, v) } else { (v, u) };
                        let entry = hard_edges.entry(key).or_insert((false, false));
                        entry.0 |= is_elig;
                        entry.1 |= is_fb;
                    }
                }
                let mut demoted = false;
                for (&([ia, ib, ic], aa), plan) in tris.iter().zip(plans.iter_mut()) {
                    if !matches!(*plan, EarPlan::Eligible { .. }) {
                        continue;
                    }
                    let seam_tol = cut_precision_tol_px(pts_px[ia], pts_px[ib], pts_px[ic], p0, axis, len_px);
                    for (u, v, bit) in [(ia, ib, 1u32), (ib, ic, 2u32), (ic, ia, 4u32)] {
                        if (aa & bit) != 0 {
                            continue;
                        }
                        let key = if u < v { (u, v) } else { (v, u) };
                        if let Some(&(true, true)) = hard_edges.get(&key) {
                            let lo = t_vals[u].min(t_vals[v]);
                            let hi = t_vals[u].max(t_vals[v]);
                            if interior_cuts.iter().any(|&cut| lo < cut && cut < hi)
                                && segment_hits_pixel_center(pts_px[u], pts_px[v], seam_tol)
                            {
                                *plan = EarPlan::Fallback(RejectReason::MixedHardEdgeSeam);
                                demoted = true;
                                break;
                            }
                        }
                    }
                }
                if !demoted {
                    break;
                }
            }
        }

        // Emit in original painter order and record exact legacy vs candidate counts.
        let mut scratch_legacy = Vec::new();
        for (&([ia, ib, ic], aa), plan) in tris.iter().zip(plans) {
            let (a, b, c) = (pts_px[ia], pts_px[ib], pts_px[ic]);
            let (ta, tb, tc) = (t_vals[ia], t_vals[ib], t_vals[ic]);
            match plan {
                EarPlan::Skip => {}
                EarPlan::SolidOuter(fill) => {
                    let before = out.len();
                    emit_solid_tri(out, a, b, c, aa, fill, clip, packed_fade);
                    let added = out.len() - before;
                    stats.ears_solid_outer += 1;
                    stats.legacy_tris_total += added;
                    stats.emitted_total += added;
                }
                EarPlan::Eligible { outer_clamp } => {
                    scratch_legacy.clear();
                    emit_legacy_ear(&mut scratch_legacy, a, b, c, aa, ta, tb, tc, &cuts, &stops, clip, packed_fade);
                    let leg_n = scratch_legacy.len();
                    let before = out.len();
                    emit_banded_tri(
                        out,
                        a,
                        b,
                        c,
                        aa,
                        stops[0].1,
                        stops[1].1,
                        p0,
                        axis,
                        bands,
                        outer_clamp,
                        mode == EmitMode::ContinuousControl,
                        clip,
                        packed_fade,
                    );
                    let added = out.len() - before;
                    stats.ears_eligible += 1;
                    stats.legacy_tris_for_eligible += leg_n;
                    stats.legacy_tris_total += leg_n;
                    stats.emitted_total += added;
                }
                EarPlan::Fallback(reason) => {
                    let before = out.len();
                    emit_legacy_ear(out, a, b, c, aa, ta, tb, tc, &cuts, &stops, clip, packed_fade);
                    let added = out.len() - before;
                    stats.ears_fallback += 1;
                    stats.rejects.bump(reason);
                    stats.legacy_tris_total += added;
                    stats.fallback_tris_emitted += added;
                    stats.emitted_total += added;
                }
            }
        }
    }

    stats
}
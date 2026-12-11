//! Hollow stage attribution donut ring builder and stage-slice extraction helpers.

use std::f32::consts::{FRAC_PI_2, TAU};

use rune::Shape;

use crate::ui::charts::{ChartOpts, STAGE_DEFS, StageMode, StageSlice, TapeStageSummary};
use crate::ui::format::{group_label, stage_pretty_label, stage_to_group_key};
use crate::ui::snapshot::{FrameDetail, StageBreakdown, VerdictKind, WindowMetrics};
use crate::ui::theme::PerfTheme;

const RESIDUAL_EPS_MS: f64 = 0.05;
const RING_FULL_STEPS: usize = 144;
const RING_STEP_DEG: f32 = 2.5;
const RING_KERF_DEG: f32 = 1.5;

/// Extracts sorted non-zero stage slices plus residual `Other` and `Unattributed` buckets when
/// present. Includes `Pacing` only when contained inside `ref_work_ms` so post-encode waits do not
/// push percentages past 100%.
pub fn extract_stage_slices(
    stages: &StageBreakdown,
    ref_work_ms: Option<f64>,
) -> (Vec<StageSlice>, f64) {
    let ref_work = ref_work_ms.filter(|v| v.is_finite());
    let mut slices = Vec::with_capacity(9);
    let mut known_sum = 0.0f64;
    for (key, label, ramp) in STAGE_DEFS {
        let ms = stages.group_lookup(key);
        known_sum += ms;
        // Keep only positive slices here; every residual pushed below is already positive, so no
        // trailing `retain` pass is needed (`> 0.0` also drops NaN, as the `retain` did).
        if ms > 0.0 {
            slices.push(StageSlice {
                key,
                label,
                ramp,
                ms,
            });
        }
    }
    let explicit_other = stages.group_lookup("other");
    let raw_pacing = stages.group_lookup("pacing");
    let mut pacing_ms = 0.0f64;
    if raw_pacing >= 0.005
        && let Some(rw) = ref_work
        && known_sum + explicit_other + raw_pacing <= rw + RESIDUAL_EPS_MS
    {
        pacing_ms = raw_pacing;
        slices.push(StageSlice {
            key: "pacing",
            label: "Pacing",
            ramp: 6,
            ms: pacing_ms,
        });
    }
    slices.sort_by(|a, b| b.ms.total_cmp(&a.ms));

    let measured_sum = known_sum + pacing_ms + explicit_other;
    let mut total = known_sum + pacing_ms;
    if explicit_other >= 0.005 {
        slices.push(StageSlice {
            key: "other",
            label: "Other",
            ramp: 7,
            ms: explicit_other,
        });
        total += explicit_other;
    }
    if measured_sum > 0.0
        && let Some(rw) = ref_work
        && rw > 0.0
    {
        let unattributed = (rw - total).max(0.0);
        if unattributed >= RESIDUAL_EPS_MS {
            slices.push(StageSlice {
                key: "unattributed",
                label: "Unattributed",
                ramp: 8,
                ms: unattributed,
            });
            total += unattributed;
        }
    }
    (slices, total)
}

/// Chooses the heavier frame detail between `held_peak` and `worst`.
pub(crate) fn pick_worst_spike(win: &WindowMetrics) -> Option<&FrameDetail> {
    match (win.held_peak.as_ref(), win.worst.as_ref()) {
        (None, b) => b,
        (a, None) => a,
        (Some(a), Some(b)) => {
            let aw = a.point.work_ms.filter(|v| v.is_finite()).unwrap_or(-1.0);
            let bw = b.point.work_ms.filter(|v| v.is_finite()).unwrap_or(-1.0);
            if bw > aw {
                Some(b)
            } else if aw > bw || a.stages.is_some() {
                Some(a)
            } else {
                Some(b)
            }
        }
    }
}

/// Resolves `(slices, total_ms, center_ms)` for `mode`.
pub(crate) fn resolve_stage_slices(
    win: &WindowMetrics,
    mode: StageMode,
) -> Option<(Vec<StageSlice>, f64, f64)> {
    match mode {
        StageMode::Spike => pick_worst_spike(win).and_then(|frame| {
            let ref_work = frame.point.work_ms.filter(|v| v.is_finite());
            let (slices, total) = extract_stage_slices(frame.stages.as_ref()?, ref_work);
            Some((slices, total, ref_work.unwrap_or(total)))
        }),
        StageMode::Avg => win.mean_stages.as_ref().map(|stages| {
            let ref_work = win.latency.mean_ms.filter(|v| v.is_finite());
            let (slices, total) = extract_stage_slices(stages, ref_work);
            let center = if total > 0.0 {
                total
            } else {
                ref_work.unwrap_or(0.0)
            };
            (slices, total, center)
        }),
    }
}

/// Computes the compact single-line stage label shown in `BottomTape` and `RightTape`.
pub(crate) fn tape_stage_summary(win: &WindowMetrics) -> TapeStageSummary {
    let is_breach = win.latency.verdict == VerdictKind::Breach;
    let mean_ms = win.latency.mean_ms.filter(|v| v.is_finite());
    let (slices, total) = win
        .mean_stages
        .as_ref()
        .map(|st| extract_stage_slices(st, mean_ms))
        .unwrap_or_else(|| (Vec::new(), 0.0));

    if is_breach && let Some(stage) = win.dominant_breach_stage {
        let grp_key = stage_to_group_key(stage);
        let grp_name = group_label(grp_key);
        if total > 0.0
            && let Some(found) = slices.iter().find(|s| s.key == grp_key && s.ms > 0.0)
        {
            let pct = ((found.ms / total) * 100.0).round() as u32;
            return TapeStageSummary {
                label: format!("{grp_name} {pct}%"),
                short_label: grp_name,
                short_pct: format!("{pct}%"),
                highlight: true,
            };
        }
        let pretty = stage_pretty_label(stage);
        return TapeStageSummary {
            label: pretty.to_owned(),
            short_label: pretty,
            short_pct: String::new(),
            highlight: true,
        };
    }

    if total > 0.0
        && let Some(top) = slices.first().filter(|s| s.ms > 0.0)
    {
        let pct = ((top.ms / total) * 100.0).round() as u32;
        return TapeStageSummary {
            label: format!("{} {pct}%", top.label),
            short_label: top.label,
            short_pct: format!("{pct}%"),
            highlight: false,
        };
    }

    TapeStageSummary {
        label: "—".to_owned(),
        short_label: "—",
        short_pct: String::new(),
        highlight: false,
    }
}

fn annulus_closed(cx: f32, cy: f32, r_in: f32, r_out: f32) -> Vec<[f32; 2]> {
    let pt = |i: usize| {
        let (s, c) = ((i as f32 / RING_FULL_STEPS as f32) * TAU - FRAC_PI_2).sin_cos();
        (
            [cx + r_in * c, cy + r_in * s],
            [cx + r_out * c, cy + r_out * s],
        )
    };
    let mut pts = Vec::with_capacity(RING_FULL_STEPS * 6);
    let first = pt(0);
    let (mut i0, mut o0) = first;
    for i in 1..RING_FULL_STEPS {
        let (i1, o1) = pt(i);
        pts.extend_from_slice(&[i0, o0, o1, i0, o1, i1]);
        (i0, o0) = (i1, o1);
    }
    let (i1, o1) = first;
    pts.extend_from_slice(&[i0, o0, o1, i0, o1, i1]);
    pts
}

fn annulus_arc(cx: f32, cy: f32, r_in: f32, r_out: f32, a0_deg: f32, a1_deg: f32) -> Vec<[f32; 2]> {
    let sweep = (a1_deg - a0_deg).max(0.0);
    let steps = (sweep / RING_STEP_DEG).ceil().max(1.0) as usize;
    let mut pts = Vec::with_capacity(steps * 6);
    let pt = |deg: f32| {
        let (s, c) = (deg.to_radians() - FRAC_PI_2).sin_cos();
        (
            [cx + r_in * c, cy + r_in * s],
            [cx + r_out * c, cy + r_out * s],
        )
    };
    let (mut pi, mut po) = pt(a0_deg);
    for step in 1..=steps {
        let (ci, co) = pt(a0_deg + sweep * (step as f32 / steps as f32));
        pts.extend_from_slice(&[pi, po, co, pi, co, ci]);
        pi = ci;
        po = co;
    }
    pts
}

pub(crate) fn build_stage_ring(
    win: &WindowMetrics,
    theme: &PerfTheme,
    w: f32,
    h: f32,
    opts: &ChartOpts,
) -> Shape {
    if !(w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0) {
        return Shape::new();
    }
    let s = w.min(h);
    let sw = opts
        .stroke_width
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(6.5)
        .min(s * 0.5);
    let half_free = ((s - sw) * 0.5).max(0.0);
    let r = (half_free - 1.0).max(8.0f32.min(half_free));
    let (r_in, r_out) = ((r - sw * 0.5).max(0.0), r + sw * 0.5);
    if !(r_in.is_finite() && r_out.is_finite() && r_out > r_in) {
        return Shape::new();
    }
    let (cx, cy) = (w * 0.5, h * 0.5);

    let Some((slices, _, center_ms)) = resolve_stage_slices(win, opts.stage_mode) else {
        return Shape::new().triangles(annulus_closed(cx, cy, r_in, r_out), [theme.ring_track]);
    };
    let slice_sum: f64 = slices.iter().map(|sl| sl.ms).sum();
    let denom = if center_ms.is_finite() && center_ms > slice_sum {
        center_ms
    } else {
        slice_sum
    };
    if slices.is_empty() || !denom.is_finite() || denom <= 0.0 {
        return Shape::new().triangles(annulus_closed(cx, cy, r_in, r_out), [theme.ring_track]);
    }

    let kerf = if slices.len() > 1 { RING_KERF_DEG } else { 0.0 };
    let mut angle = 0.0f32;
    let mut arcs = Vec::with_capacity(slices.len());
    for sl in &slices {
        if !sl.ms.is_finite() || sl.ms <= 0.0 {
            continue;
        }
        let sweep = ((sl.ms / denom) * 360.0) as f32;
        if !sweep.is_finite() || sweep <= 0.0 {
            continue;
        }
        let draw = (sweep - kerf).max(0.0);
        if draw >= 0.4 {
            let col = if opts.culprit_key == Some(sl.key) {
                theme.vermilion
            } else {
                theme.stages.get(sl.ramp).copied().unwrap_or(theme.bar_calm)
            };
            let a0 = angle + kerf * 0.5;
            arcs.push((a0, a0 + draw, col, draw >= 359.5));
        }
        angle += sweep;
    }

    if arcs.len() == 1 && arcs[0].3 {
        return Shape::new().triangles(annulus_closed(cx, cy, r_in, r_out), [arcs[0].2]);
    }
    let mut shape = Shape::new().triangles(annulus_closed(cx, cy, r_in, r_out), [theme.ring_track]);
    for (a0, a1, col, _) in arcs {
        shape = shape.triangles(annulus_arc(cx, cy, r_in, r_out, a0, a1), [col]);
    }
    shape
}

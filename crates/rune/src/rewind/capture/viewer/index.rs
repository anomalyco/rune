//! Single-pass timeline checkpoint builder, suspicious-frame collector, and delta classifier for
//! [`super::analysis::CaptureAnalysis`].

use std::collections::BTreeMap;

use crate::rewind::Shot;
use crate::rewind::capture::{
    BadFrameFinding, BadFrameReason, CaptureSummary, IDLE_GAP_THRESHOLD_MS, Runecap,
};

use super::analysis::{
    DEFAULT_CHECKPOINT_STRIDE, DeltaKind, ElementDelta, InitialFocus, MAX_CHECKPOINT_BYTES, Q5,
    SuspiciousFrame, SuspiciousKind, shot_from_q5, shot_from_semantic,
};

/// Approximate byte footprint of one `(u32, Q5)` checkpoint entry.
const CHECKPOINT_ENTRY_BYTES: usize = std::mem::size_of::<(u32, Q5)>();

pub(super) struct TimelineIndex {
    pub checkpoints: Vec<(usize, Vec<(u32, Q5)>)>,
    pub checkpoint_stride: usize,
    pub checkpoint_bytes: usize,
    pub frame_activity: Vec<f32>,
    pub frame_has_jump: Vec<bool>,
    pub jump_findings: Vec<SuspiciousFrame>,
}

/// Applies one `.runecap` v1 [`crate::rewind::capture::TimelineDelta`] in place: replaces only
/// mask-selected fields (`[x, y, w, h, opacity]`), or removes the element when `mask == 0`.
pub(super) fn apply_delta(state: &mut BTreeMap<u32, Q5>, id: u32, mask: u8, values: Q5) {
    if mask == 0 {
        state.remove(&id);
        return;
    }
    let mut q = state.get(&id).copied().unwrap_or([0; 5]);
    for (bit, slot) in q.iter_mut().enumerate() {
        if mask & (1 << bit) != 0 {
            *slot = values[bit];
        }
    }
    state.insert(id, q);
}

/// Builds a typed [`ElementDelta`] from optional pre- and post-frame [`Shot`]s.
pub(super) fn build_element_delta(
    id: u32,
    static_name: Option<String>,
    before: Option<Shot>,
    after: Option<Shot>,
    jump: bool,
) -> ElementDelta {
    match (before, after) {
        (None, Some(a)) => ElementDelta {
            id,
            static_name,
            before: None,
            after: Some(a),
            dx: 0.0,
            dy: 0.0,
            dw: 0.0,
            dh: 0.0,
            d_opacity: a.opacity,
            distance_pt: 0.0,
            kind: DeltaKind::Appeared,
            jump,
        },
        (Some(b), None) => ElementDelta {
            id,
            static_name,
            before: Some(b),
            after: None,
            dx: 0.0,
            dy: 0.0,
            dw: 0.0,
            dh: 0.0,
            d_opacity: -b.opacity,
            distance_pt: 0.0,
            kind: DeltaKind::Disappeared,
            jump,
        },
        (Some(b), Some(a)) => {
            let dx = a.rect[0] - b.rect[0];
            let dy = a.rect[1] - b.rect[1];
            let dw = a.rect[2] - b.rect[2];
            let dh = a.rect[3] - b.rect[3];
            let d_opacity = a.opacity - b.opacity;
            let moved = dx.abs() >= 0.005 || dy.abs() >= 0.005;
            let resized = dw.abs() >= 0.005 || dh.abs() >= 0.005;
            let kind = match (moved, resized) {
                (true, true) => DeltaKind::MovedAndResized,
                (true, false) => DeltaKind::Moved,
                (false, true) => DeltaKind::Resized,
                (false, false) => DeltaKind::Faded,
            };
            ElementDelta {
                id,
                static_name,
                before: Some(b),
                after: Some(a),
                dx,
                dy,
                dw,
                dh,
                d_opacity,
                distance_pt: b.distance(&a),
                kind,
                jump,
            }
        }
        (None, None) => ElementDelta {
            id,
            static_name,
            before: None,
            after: None,
            dx: 0.0,
            dy: 0.0,
            dw: 0.0,
            dh: 0.0,
            d_opacity: 0.0,
            distance_pt: 0.0,
            kind: DeltaKind::Disappeared,
            jump,
        },
    }
}

/// Runs one forward pass over `runecap.timeline_frames` to construct byte-bounded checkpoints,
/// per-frame movement activity, and geometry-jump findings.
pub(super) fn build_timeline_index(runecap: &Runecap) -> TimelineIndex {
    let mut state: BTreeMap<u32, Q5> = runecap
        .timeline_elements
        .iter()
        .filter_map(|e| e.initial_q.map(|q| (e.id, q)))
        .collect();

    let n = runecap.timeline_frames.len();
    let initial_entries: Vec<(u32, Q5)> = state.iter().map(|(&id, &q)| (id, q)).collect();
    let mut checkpoint_bytes = initial_entries.len().saturating_mul(CHECKPOINT_ENTRY_BYTES);
    let mut checkpoints = vec![(0usize, initial_entries)];

    let mut stride = DEFAULT_CHECKPOINT_STRIDE;
    let est_per_cp = state.len().max(1).saturating_mul(CHECKPOINT_ENTRY_BYTES);
    if n > stride {
        let max_cps = (MAX_CHECKPOINT_BYTES / est_per_cp.max(1)).max(1);
        let needed_stride = n.div_ceil(max_cps);
        if needed_stride > stride {
            stride = needed_stride;
        }
    }

    let mut frame_activity = Vec::with_capacity(n);
    let mut frame_has_jump = Vec::with_capacity(n);
    let mut jump_findings = Vec::new();
    let base_obs = runecap.coverage.dropped_oldest_frames;

    for (k, frame) in runecap.timeline_frames.iter().enumerate() {
        if k > 0 && k % stride == 0 {
            let need = state.len().saturating_mul(CHECKPOINT_ENTRY_BYTES);
            if checkpoint_bytes.saturating_add(need) <= MAX_CHECKPOINT_BYTES {
                let entries: Vec<(u32, Q5)> = state.iter().map(|(&id, &q)| (id, q)).collect();
                checkpoint_bytes = checkpoint_bytes.saturating_add(need);
                checkpoints.push((k, entries));
            } else {
                stride = stride.saturating_mul(2).max(1);
            }
        }

        let mut max_dist = 0.0f32;
        let mut faded = false;
        let mut max_jump = 0.0f32;
        let mut jump_ids = Vec::new();

        for d in &frame.deltas {
            let before = state.get(&d.id).copied();
            apply_delta(&mut state, d.id, d.mask, d.values);
            if d.mask == 0 {
                continue;
            }
            if let (Some(prev), Some(&next)) = (before, state.get(&d.id)) {
                let dist = shot_from_q5(prev).distance(&shot_from_q5(next));
                if dist > max_dist {
                    max_dist = dist;
                }
                if prev[4] != next[4] {
                    faded = true;
                }
                if d.jump {
                    max_jump = max_jump.max(dist);
                }
            }
            if d.jump && !jump_ids.contains(&d.id) {
                jump_ids.push(d.id);
            }
        }

        let has_jump = !jump_ids.is_empty();
        frame_activity.push(if max_dist == 0.0 && faded {
            0.25
        } else {
            max_dist
        });
        frame_has_jump.push(has_jump);
        if has_jump {
            jump_findings.push(SuspiciousFrame {
                observed_frame: base_obs.saturating_add(k as u64),
                retained_frame: Some(k),
                rel_ms: Some(frame.rel_ms),
                kind: SuspiciousKind::GeometryJump {
                    max_jump_pt: max_jump,
                    element_ids: jump_ids,
                },
            });
        }
    }

    TimelineIndex {
        checkpoints,
        checkpoint_stride: stride,
        checkpoint_bytes,
        frame_activity,
        frame_has_jump,
        jump_findings,
    }
}

/// Merges geometry jumps, active frame-interval spikes, and perf observations on observed frame
/// indices, aligned with [`Runecap::first_bad_frame`].
pub(super) fn collect_suspicious_frames(
    runecap: &Runecap,
    summary: &CaptureSummary,
    mut findings: Vec<SuspiciousFrame>,
) -> Vec<SuspiciousFrame> {
    let base_obs = runecap.coverage.dropped_oldest_frames;
    let map_local = |obs: u64| -> (Option<usize>, Option<f64>) {
        let local = obs
            .checked_sub(base_obs)
            .and_then(|d| usize::try_from(d).ok())
            .filter(|&i| i < runecap.timeline_frames.len());
        let rel = local.and_then(|i| runecap.timeline_frames.get(i).map(|f| f.rel_ms));
        (local, rel)
    };

    if let Some(median) = summary.median_interval_ms {
        let threshold = (median * 2.5).max(25.0);
        for s in &runecap.frame_intervals {
            if s.dt_ms.is_finite() && s.dt_ms < IDLE_GAP_THRESHOLD_MS && s.dt_ms > threshold {
                let (retained_frame, rel_ms) = map_local(s.frame_index);
                findings.push(SuspiciousFrame {
                    observed_frame: s.frame_index,
                    retained_frame,
                    rel_ms,
                    kind: SuspiciousKind::IntervalSpike {
                        interval_ms: s.dt_ms,
                        median_ms: median,
                    },
                });
            }
        }
    }

    for obs in &runecap.perf_observations {
        let obs_idx = u64::from(obs.frame_index);
        let (retained_frame, rel_ms) = map_local(obs_idx);
        findings.push(SuspiciousFrame {
            observed_frame: obs_idx,
            retained_frame,
            rel_ms,
            kind: SuspiciousKind::PerfObservation {
                kind: obs.kind.clone(),
                value_ms: obs.value_ms,
                detail_code: obs.detail_code.clone(),
            },
        });
    }

    findings.sort_by(|a, b| {
        a.observed_frame
            .cmp(&b.observed_frame)
            .then_with(|| a.kind.sort_priority().cmp(&b.kind.sort_priority()))
    });

    if let Some(BadFrameFinding {
        frame_index,
        reason,
        ..
    }) = &summary.first_bad_frame
        && let Some(pos) = findings
            .iter()
            .position(|f| f.observed_frame == *frame_index && matches_bad_reason(&f.kind, reason))
        && pos > 0
    {
        let first = findings.remove(pos);
        findings.insert(0, first);
    }

    findings
}

fn matches_bad_reason(kind: &SuspiciousKind, reason: &BadFrameReason) -> bool {
    matches!(
        (kind, reason),
        (
            SuspiciousKind::GeometryJump { .. },
            BadFrameReason::GeometryJump { .. }
        ) | (
            SuspiciousKind::IntervalSpike { .. },
            BadFrameReason::FrameIntervalSpike { .. }
        ) | (
            SuspiciousKind::PerfObservation { .. },
            BadFrameReason::PerfObservation { .. }
        )
    )
}

/// Computes the automatic initial landing frame and explicit geometry-gap status.
pub(super) fn compute_initial_focus(
    runecap: &Runecap,
    activity: &[f32],
    suspicious: &[SuspiciousFrame],
) -> InitialFocus {
    if let Some(first) = suspicious.first().cloned() {
        let geometry_gap = first.retained_frame.is_none();
        let landing_frame = first
            .retained_frame
            .or_else(|| (!runecap.timeline_frames.is_empty()).then_some(0));
        return InitialFocus {
            target: Some(first),
            landing_frame,
            geometry_gap,
        };
    }

    let landing_frame = if runecap.timeline_frames.is_empty() {
        None
    } else {
        activity
            .iter()
            .rposition(|&a| a > 0.0)
            .or_else(|| runecap.timeline_frames.len().checked_sub(1))
    };
    InitialFocus {
        target: None,
        landing_frame,
        geometry_gap: false,
    }
}

/// Resolves the logical viewport size in points, falling back to recorded box extents or 800×600.
pub(super) fn resolve_viewport(runecap: &Runecap) -> [f32; 2] {
    let vp = runecap.identity.viewport_pt;
    if vp[0].is_finite() && vp[0] > 0.0 && vp[1].is_finite() && vp[1] > 0.0 {
        return vp;
    }
    let mut max_x = 0.0f32;
    let mut max_y = 0.0f32;
    for el in &runecap.timeline_elements {
        if let Some(q) = el.initial_q {
            let s = shot_from_q5(q);
            max_x = max_x.max(s.rect[0] + s.rect[2]);
            max_y = max_y.max(s.rect[1] + s.rect[3]);
        }
    }
    for n in &runecap.semantic.nodes {
        let s = shot_from_semantic(n);
        max_x = max_x.max(s.rect[0] + s.rect[2]);
        max_y = max_y.max(s.rect[1] + s.rect[3]);
    }
    [
        if max_x > 1.0 { max_x } else { 800.0 },
        if max_y > 1.0 { max_y } else { 600.0 },
    ]
}

//! Single-pass timeline checkpoint builder, suspicious-frame collector, and delta classifier for
//! [`super::analysis::CaptureAnalysis`].

use std::collections::BTreeMap;

use crate::rewind::Shot;
use crate::rewind::capture::{
    BadFrameFinding, BadFrameReason, CaptureSummary, IDLE_GAP_THRESHOLD_MS, MAX_CAPTURE_ELEMENTS,
    Runecap,
};
use crate::runtime::HashSet;

use super::analysis::{
    DEFAULT_CHECKPOINT_STRIDE, DeltaKind, ElementDelta, InitialFocus, MAX_CHECKPOINT_BYTES,
    MIN_HIT_SLOP_PT, Q5, SuspiciousFrame, SuspiciousKind, shot_from_q5, shot_from_semantic,
};

/// Aspect-ratio-preserving projection from captured viewport coordinates to stage widget points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StageTransform {
    pub viewport_w: f32,
    pub viewport_h: f32,
    pub scale: f32,
    pub offset_x: f32,
    pub offset_y: f32,
}

impl StageTransform {
    /// Fits `viewport` inside `stage` with `pad` points of margin on every edge.
    pub fn fit(viewport: [f32; 2], stage: [f32; 2], pad: f32) -> Self {
        let vw = if viewport[0].is_finite() && viewport[0] > 0.0 {
            viewport[0]
        } else {
            800.0
        };
        let vh = if viewport[1].is_finite() && viewport[1] > 0.0 {
            viewport[1]
        } else {
            600.0
        };
        let avail_w = (stage[0] - pad * 2.0).max(1.0);
        let avail_h = (stage[1] - pad * 2.0).max(1.0);
        let scale = (avail_w / vw).min(avail_h / vh).max(0.01);
        let draw_w = vw * scale;
        let draw_h = vh * scale;
        Self {
            viewport_w: vw,
            viewport_h: vh,
            scale,
            offset_x: (stage[0] - draw_w) * 0.5,
            offset_y: (stage[1] - draw_h) * 0.5,
        }
    }

    /// Maps a viewport rect `[x, y, w, h]` into stage points `[x, y, w, h]`.
    #[inline]
    pub fn viewport_to_stage(&self, rect: [f32; 4]) -> [f32; 4] {
        [
            self.offset_x + rect[0] * self.scale,
            self.offset_y + rect[1] * self.scale,
            rect[2] * self.scale,
            rect[3] * self.scale,
        ]
    }

    /// Maps a viewport point `(vx, vy)` into stage points.
    #[inline]
    pub fn point_to_stage(&self, vx: f32, vy: f32) -> [f32; 2] {
        [
            self.offset_x + vx * self.scale,
            self.offset_y + vy * self.scale,
        ]
    }

    /// Maps a stage-local point `(sx, sy)` back into viewport points, or `None` outside the
    /// captured viewport frame.
    pub fn stage_to_viewport(&self, sx: f32, sy: f32) -> Option<[f32; 2]> {
        if !self.scale.is_finite() || self.scale <= 0.0 || !sx.is_finite() || !sy.is_finite() {
            return None;
        }
        let vx = (sx - self.offset_x) / self.scale;
        let vy = (sy - self.offset_y) / self.scale;
        if !vx.is_finite() || !vy.is_finite() {
            return None;
        }
        let margin = MIN_HIT_SLOP_PT;
        if vx < -margin
            || vy < -margin
            || vx > self.viewport_w + margin
            || vy > self.viewport_h + margin
        {
            return None;
        }
        Some([vx, vy])
    }

    /// The outer viewport border rect in stage coordinates.
    #[inline]
    pub fn viewport_stage_rect(&self) -> [f32; 4] {
        self.viewport_to_stage([0.0, 0.0, self.viewport_w, self.viewport_h])
    }
}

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
    if let Some(q) = state.get_mut(&id) {
        for (bit, slot) in q.iter_mut().enumerate() {
            if mask & (1 << bit) != 0 {
                *slot = values[bit];
            }
        }
        return;
    }
    if state.len() >= MAX_CAPTURE_ELEMENTS as usize {
        return;
    }
    let mut q = [0; 5];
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
    let mut jump_seen: HashSet<u32> = HashSet::default();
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
        let mut topology_changed = false;
        let mut max_jump = 0.0f32;
        let mut jump_ids = Vec::new();
        if !jump_seen.is_empty() {
            jump_seen.clear();
        }

        for d in &frame.deltas {
            let before = state.get(&d.id).copied();
            apply_delta(&mut state, d.id, d.mask, d.values);
            if d.mask == 0 {
                if before.is_some() {
                    topology_changed = true;
                }
                continue;
            }
            match (before, state.get(&d.id)) {
                (Some(prev), Some(&next)) => {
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
                (None, Some(_)) => {
                    topology_changed = true;
                }
                _ => {}
            }
            if d.jump && jump_seen.insert(d.id) {
                jump_ids.push(d.id);
            }
        }

        let has_jump = !jump_ids.is_empty();
        let activity = if max_dist > 0.0 {
            max_dist
        } else if topology_changed {
            0.35
        } else if faded {
            0.25
        } else {
            0.0
        };
        frame_activity.push(activity);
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

    findings.reserve(runecap.perf_observations.len());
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
        findings[..=pos].rotate_right(1);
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

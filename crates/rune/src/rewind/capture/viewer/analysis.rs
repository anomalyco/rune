//! Pure, deterministic offline `.runecap` v1 analyzer and byte-bounded checkpoint seek engine.
//!
//! Decodes untrusted `.runecap` v1 bundles through the canonical bounded decoder
//! ([`decode_runecap`] / [`decode_runecap_with_limit`]), computes byte-bounded checkpoints for
//! random-access frame seeking, extracts per-frame geometry/opacity deltas and element motion
//! trails, maps observed suspicious frames (`first_bad_frame` and all jumps/spikes/perf records)
//! onto retained timeline indices with explicit geometry-gap reporting, and provides stage
//! projection + recorded-box hit-testing.

use std::collections::BTreeMap;

use crate::rewind::Shot;
use crate::rewind::capture::{
    CaptureError, CaptureSummary, Runecap, SemanticNode, decode_runecap, decode_runecap_with_limit,
};
use crate::runtime::HashMap;

use super::index::{
    apply_delta, build_element_delta, build_timeline_index, collect_suspicious_frames,
    compute_initial_focus, resolve_viewport,
};

/// Default checkpoint spacing (in retained timeline frames) before adaptive memory throttling.
pub const DEFAULT_CHECKPOINT_STRIDE: usize = 64;

/// Hard heap-byte budget for the checkpoint table so large captures (up to 16,384 frames ×
/// 32,768 elements) never materialize a full scene copy per frame.
pub const MAX_CHECKPOINT_BYTES: usize = 2 * 1024 * 1024;

/// Minimum hit-test margin in viewport points so hairline or 1 pt boxes stay selectable.
const MIN_HIT_SLOP_PT: f32 = 2.0;

/// Quantized `[x, y, w, h, opacity]` state matching `.runecap` v1 (`1/100 pt`, `1/1000` opacity).
pub(super) type Q5 = [i32; 5];

/// Converts `.runecap` v1 quantized `[x, y, w, h, opacity]` (`1/100 pt`, `1/1000` opacity) into
/// a [`Shot`].
#[inline]
pub fn shot_from_q5(q: Q5) -> Shot {
    Shot {
        rect: [
            q[0] as f32 / 100.0,
            q[1] as f32 / 100.0,
            q[2] as f32 / 100.0,
            q[3] as f32 / 100.0,
        ],
        opacity: q[4] as f32 / 1000.0,
    }
}

/// Converts a [`SemanticNode`]'s quantized rect and opacity into a [`Shot`].
#[inline]
pub fn shot_from_semantic(node: &SemanticNode) -> Shot {
    shot_from_q5([
        node.rect_q[0],
        node.rect_q[1],
        node.rect_q[2],
        node.rect_q[3],
        node.opacity_q,
    ])
}

/// One element reconstructed at a single frame (or freeze-time semantic snapshot).
#[derive(Clone, Debug, PartialEq)]
pub struct ElementState {
    pub id: u32,
    pub static_name: Option<String>,
    pub shot: Shot,
}

impl ElementState {
    /// Human-readable label showing the capture-local ID and optional static/allowlisted name.
    pub fn display_name(&self) -> String {
        match &self.static_name {
            Some(name) if !name.is_empty() => format!("#{} {name}", self.id),
            _ => format!("#{} <anonymous>", self.id),
        }
    }
}

/// Classification of an element's change within a single timeline frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeltaKind {
    Appeared,
    Disappeared,
    Moved,
    Resized,
    MovedAndResized,
    Faded,
}

impl DeltaKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Appeared => "appeared",
            Self::Disappeared => "disappeared",
            Self::Moved => "moved",
            Self::Resized => "resized",
            Self::MovedAndResized => "moved+resized",
            Self::Faded => "faded",
        }
    }
}

/// Per-element geometry and opacity delta between frame `k - 1` (or `initial_q`) and frame `k`.
#[derive(Clone, Debug, PartialEq)]
pub struct ElementDelta {
    pub id: u32,
    pub static_name: Option<String>,
    pub before: Option<Shot>,
    pub after: Option<Shot>,
    pub dx: f32,
    pub dy: f32,
    pub dw: f32,
    pub dh: f32,
    pub d_opacity: f32,
    /// Largest change across left, top, right, and bottom edges in points (0 on appear/disappear).
    pub distance_pt: f32,
    pub kind: DeltaKind,
    /// True when the capture's single-frame displacement heuristic flagged this delta as a jump.
    pub jump: bool,
}

impl ElementDelta {
    /// Human-readable label showing ID and optional static/allowlisted name.
    pub fn display_name(&self) -> String {
        match &self.static_name {
            Some(name) if !name.is_empty() => format!("#{} {name}", self.id),
            _ => format!("#{} <anonymous>", self.id),
        }
    }

    /// Compact delta summary string (e.g. `dx +12.0 dy -4.5`, `appears`, `disappears`).
    pub fn delta_summary(&self) -> String {
        match self.kind {
            DeltaKind::Appeared => "appears".to_owned(),
            DeltaKind::Disappeared => "disappears".to_owned(),
            _ => {
                let mut parts = Vec::new();
                if self.dx.abs() >= 0.005 {
                    parts.push(format!("dx {:+.1}", self.dx));
                }
                if self.dy.abs() >= 0.005 {
                    parts.push(format!("dy {:+.1}", self.dy));
                }
                if self.dw.abs() >= 0.005 {
                    parts.push(format!("dw {:+.1}", self.dw));
                }
                if self.dh.abs() >= 0.005 {
                    parts.push(format!("dh {:+.1}", self.dh));
                }
                if self.d_opacity.abs() >= 0.0005 {
                    parts.push(format!("op {:+.2}", self.d_opacity));
                }
                if parts.is_empty() {
                    "unchanged".to_owned()
                } else {
                    parts.join("  ")
                }
            }
        }
    }
}

/// One position sample along an element's motion trail across neighboring timeline frames.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrailSample {
    pub local_frame: usize,
    pub observed_frame: u64,
    pub shot: Shot,
    pub jump: bool,
}

/// Why an observed frame was flagged as suspicious during offline analysis.
#[derive(Clone, Debug, PartialEq)]
pub enum SuspiciousKind {
    GeometryJump {
        max_jump_pt: f32,
        element_ids: Vec<u32>,
    },
    IntervalSpike {
        interval_ms: f32,
        median_ms: f32,
    },
    PerfObservation {
        kind: String,
        value_ms: Option<f32>,
        detail_code: String,
    },
}

impl SuspiciousKind {
    pub(super) fn sort_priority(&self) -> u8 {
        match self {
            Self::GeometryJump { .. } => 0,
            Self::IntervalSpike { .. } => 1,
            Self::PerfObservation { .. } => 2,
        }
    }

    pub fn short_label(&self) -> String {
        match self {
            Self::GeometryJump {
                max_jump_pt,
                element_ids,
            } => format!("jump {:.1} pt ({} el)", max_jump_pt, element_ids.len()),
            Self::IntervalSpike {
                interval_ms,
                median_ms,
            } => format!("spike {:.1} ms (med {:.1} ms)", interval_ms, median_ms),
            Self::PerfObservation { kind, value_ms, .. } => match value_ms {
                Some(ms) => format!("perf {kind} ({ms:.1} ms)"),
                None => format!("perf {kind}"),
            },
        }
    }
}

/// One suspicious observed frame mapped onto the retained timeline (when still present).
#[derive(Clone, Debug, PartialEq)]
pub struct SuspiciousFrame {
    pub observed_frame: u64,
    /// Retained index inside `Runecap::timeline_frames`, or `None` when trimmed / Rewind disabled.
    pub retained_frame: Option<usize>,
    pub rel_ms: Option<f64>,
    pub kind: SuspiciousKind,
}

/// Automatic initial landing decision when opening a `.runecap` bundle offline.
#[derive(Clone, Debug, PartialEq)]
pub struct InitialFocus {
    /// Earliest suspicious frame across geometry jumps, interval spikes, and perf records.
    pub target: Option<SuspiciousFrame>,
    /// Retained frame index to open on, or `None` when `timeline_frames` is empty.
    pub landing_frame: Option<usize>,
    /// True when `target` exists on an observed frame whose geometry was dropped or not recorded.
    pub geometry_gap: bool,
}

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
        if self.scale <= 0.0 {
            return None;
        }
        let vx = (sx - self.offset_x) / self.scale;
        let vy = (sy - self.offset_y) / self.scale;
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

/// Offline analysis index built once when opening a `.runecap` v1 bundle.
#[derive(Clone, Debug)]
pub struct CaptureAnalysis {
    runecap: Runecap,
    summary: CaptureSummary,
    viewport_pt: [f32; 2],
    names_by_id: HashMap<u32, Option<String>>,
    semantic_by_id: HashMap<u32, usize>,
    interval_by_observed: HashMap<u64, f32>,
    checkpoints: Vec<(usize, Vec<(u32, Q5)>)>,
    checkpoint_stride: usize,
    checkpoint_bytes: usize,
    frame_activity: Vec<f32>,
    frame_has_jump: Vec<bool>,
    suspicious_frames: Vec<SuspiciousFrame>,
    initial_focus: InitialFocus,
}

impl CaptureAnalysis {
    /// Decodes an untrusted `.runecap` v1 byte slice with the canonical 16 MiB cap and builds
    /// the offline analysis index.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, CaptureError> {
        let cap = decode_runecap(bytes)?;
        Ok(Self::from_runecap(cap))
    }

    /// Decodes an untrusted `.runecap` v1 byte slice with an explicit caller byte ceiling and
    /// builds the offline analysis index.
    pub fn from_bytes_with_limit(bytes: &[u8], max_bytes: usize) -> Result<Self, CaptureError> {
        let cap = decode_runecap_with_limit(bytes, max_bytes)?;
        Ok(Self::from_runecap(cap))
    }

    /// Analyzes an already-decoded [`Runecap`] v1 bundle with byte-bounded checkpoints.
    pub fn from_runecap(runecap: Runecap) -> Self {
        let summary = runecap.summarize();
        let names_by_id: HashMap<u32, Option<String>> = runecap
            .timeline_elements
            .iter()
            .map(|el| (el.id, el.static_name.clone()))
            .collect();
        let semantic_by_id: HashMap<u32, usize> = runecap
            .semantic
            .nodes
            .iter()
            .enumerate()
            .map(|(idx, node)| (node.id, idx))
            .collect();
        let interval_by_observed: HashMap<u64, f32> = runecap
            .frame_intervals
            .iter()
            .filter(|s| s.dt_ms.is_finite() && s.dt_ms >= 0.0)
            .map(|s| (s.frame_index, s.dt_ms))
            .collect();

        let index = build_timeline_index(&runecap);
        let suspicious_frames = collect_suspicious_frames(&runecap, &summary, index.jump_findings);
        let initial_focus =
            compute_initial_focus(&runecap, &index.frame_activity, &suspicious_frames);
        let viewport_pt = resolve_viewport(&runecap);

        Self {
            runecap,
            summary,
            viewport_pt,
            names_by_id,
            semantic_by_id,
            interval_by_observed,
            checkpoints: index.checkpoints,
            checkpoint_stride: index.checkpoint_stride,
            checkpoint_bytes: index.checkpoint_bytes,
            frame_activity: index.frame_activity,
            frame_has_jump: index.frame_has_jump,
            suspicious_frames,
            initial_focus,
        }
    }

    #[inline]
    pub fn runecap(&self) -> &Runecap {
        &self.runecap
    }

    #[inline]
    pub fn summary(&self) -> &CaptureSummary {
        &self.summary
    }

    #[inline]
    pub fn viewport_pt(&self) -> [f32; 2] {
        self.viewport_pt
    }

    #[inline]
    pub fn initial_focus(&self) -> &InitialFocus {
        &self.initial_focus
    }

    #[inline]
    pub fn suspicious_frames(&self) -> &[SuspiciousFrame] {
        &self.suspicious_frames
    }

    #[inline]
    pub fn retained_frame_count(&self) -> usize {
        self.runecap.timeline_frames.len()
    }

    #[inline]
    pub fn is_rewind_disabled(&self) -> bool {
        self.runecap.timeline_frames.is_empty()
    }

    #[inline]
    pub fn checkpoint_count(&self) -> usize {
        self.checkpoints.len()
    }

    #[inline]
    pub fn checkpoint_stride(&self) -> usize {
        self.checkpoint_stride
    }

    #[inline]
    pub fn checkpoint_bytes(&self) -> usize {
        self.checkpoint_bytes
    }

    /// Maps a retained timeline index `local_frame` to its true observed frame index.
    #[inline]
    pub fn observed_frame_index(&self, local_frame: usize) -> u64 {
        self.runecap
            .coverage
            .dropped_oldest_frames
            .saturating_add(local_frame as u64)
    }

    /// Maps an observed frame index onto `timeline_frames`, or `None` if it was dropped/missing.
    pub fn local_frame_index(&self, observed_frame: u64) -> Option<usize> {
        let local = observed_frame.checked_sub(self.runecap.coverage.dropped_oldest_frames)?;
        let idx = usize::try_from(local).ok()?;
        (idx < self.runecap.timeline_frames.len()).then_some(idx)
    }

    /// Observed interval (`dt_ms`) for retained `local_frame`, when recorded.
    pub fn frame_interval_ms(&self, local_frame: usize) -> Option<f32> {
        let obs = self.observed_frame_index(local_frame);
        self.interval_by_observed.get(&obs).copied()
    }

    /// Observed interval (`dt_ms`) for an arbitrary observed frame index.
    pub fn observed_interval_ms(&self, observed_frame: u64) -> Option<f32> {
        self.interval_by_observed.get(&observed_frame).copied()
    }

    /// Largest edge movement (pt) in `local_frame` (`0.25` when only opacity changed).
    #[inline]
    pub fn frame_activity(&self, local_frame: usize) -> f32 {
        self.frame_activity.get(local_frame).copied().unwrap_or(0.0)
    }

    /// Whether any element in `local_frame` had `delta.jump == true`.
    #[inline]
    pub fn frame_has_jump(&self, local_frame: usize) -> bool {
        self.frame_has_jump
            .get(local_frame)
            .copied()
            .unwrap_or(false)
    }

    /// Returns suspicious findings matching a specific retained frame index.
    pub fn suspicious_at_retained(&self, local_frame: usize) -> Vec<&SuspiciousFrame> {
        self.suspicious_frames
            .iter()
            .filter(|s| s.retained_frame == Some(local_frame))
            .collect()
    }

    /// Finds the next retained suspicious frame from `current_local` in direction `dir` (`-1` or
    /// `+1`), wrapping cleanly around the suspicious list if needed.
    pub fn next_suspicious_retained(&self, current_local: usize, dir: isize) -> Option<usize> {
        let mut retained: Vec<usize> = self
            .suspicious_frames
            .iter()
            .filter_map(|s| s.retained_frame)
            .collect();
        retained.sort_unstable();
        retained.dedup();
        if retained.is_empty() {
            return None;
        }
        if dir >= 0 {
            retained
                .iter()
                .copied()
                .find(|&f| f > current_local)
                .or_else(|| retained.first().copied())
        } else {
            retained
                .iter()
                .rev()
                .copied()
                .find(|&f| f < current_local)
                .or_else(|| retained.last().copied())
        }
    }

    /// Looks up an element's optional static/allowlisted name across timeline and semantics.
    pub fn element_name(&self, id: u32) -> Option<&str> {
        self.names_by_id
            .get(&id)
            .and_then(|o| o.as_deref())
            .or_else(|| {
                self.semantic_node(id)
                    .and_then(|n| n.static_name.as_deref())
            })
    }

    /// Looks up the freeze-time [`SemanticNode`] for `capture_id`, when present.
    pub fn semantic_node(&self, capture_id: u32) -> Option<&SemanticNode> {
        let &idx = self.semantic_by_id.get(&capture_id)?;
        self.runecap.semantic.nodes.get(idx)
    }

    /// Reconstructs all elements present on screen after `local_frame` using the nearest
    /// byte-bounded checkpoint.
    pub fn frame_elements(&self, local_frame: usize) -> Vec<ElementState> {
        if self.runecap.timeline_frames.is_empty() {
            return Vec::new();
        }
        let target = local_frame.min(self.runecap.timeline_frames.len() - 1);
        self.reconstruct_after(target)
            .into_iter()
            .map(|(id, q)| ElementState {
                id,
                static_name: self.element_name(id).map(str::to_owned),
                shot: shot_from_q5(q),
            })
            .collect()
    }

    /// Computes the exact element delta table (`dx`, `dy`, `dw`, `dh`, `d_opacity`, appeared,
    /// disappeared, jump) for `local_frame`, sorted with jumps first then furthest moved.
    pub fn frame_deltas(&self, local_frame: usize) -> Vec<ElementDelta> {
        let Some(frame) = self.runecap.timeline_frames.get(local_frame) else {
            return Vec::new();
        };
        let mut state = self.reconstruct_before(local_frame);
        let before_frame = state.clone();
        let mut touched: BTreeMap<u32, bool> = BTreeMap::new();

        for d in &frame.deltas {
            apply_delta(&mut state, d.id, d.mask, d.values);
            let entry = touched.entry(d.id).or_insert(false);
            *entry |= d.jump;
        }

        let mut out = Vec::with_capacity(touched.len());
        for (id, jump) in touched {
            let before = before_frame.get(&id).copied().map(shot_from_q5);
            let after = state.get(&id).copied().map(shot_from_q5);
            out.push(build_element_delta(
                id,
                self.element_name(id).map(str::to_owned),
                before,
                after,
                jump,
            ));
        }

        out.sort_by(|a, b| {
            b.jump
                .cmp(&a.jump)
                .then_with(|| b.distance_pt.total_cmp(&a.distance_pt))
                .then_with(|| a.id.cmp(&b.id))
        });
        out
    }

    /// Extracts an element's motion trail across `center_frame ± half_window` retained frames.
    pub fn element_trail(
        &self,
        id: u32,
        center_frame: usize,
        half_window: usize,
    ) -> Vec<TrailSample> {
        let len = self.runecap.timeline_frames.len();
        if len == 0 {
            return Vec::new();
        }
        let center = center_frame.min(len - 1);
        let start = center.saturating_sub(half_window);
        let end = (center.saturating_add(half_window).saturating_add(1)).min(len);
        let mut state = self.reconstruct_before(start);
        let mut trail = Vec::new();

        for k in start..end {
            let frame = &self.runecap.timeline_frames[k];
            let mut jumped = false;
            for d in &frame.deltas {
                apply_delta(&mut state, d.id, d.mask, d.values);
                if d.id == id && d.jump {
                    jumped = true;
                }
            }
            if let Some(&q) = state.get(&id) {
                trail.push(TrailSample {
                    local_frame: k,
                    observed_frame: self.observed_frame_index(k),
                    shot: shot_from_q5(q),
                    jump: jumped,
                });
            }
        }
        trail
    }

    /// Exposes freeze-time semantic node rects as [`ElementState`] entries (labeled separately
    /// from historical timeline geometry; especially useful when Rewind was disabled and
    /// `timeline_frames` is empty).
    pub fn freeze_time_boxes(&self) -> Vec<ElementState> {
        self.runecap
            .semantic
            .nodes
            .iter()
            .map(|n| ElementState {
                id: n.id,
                static_name: n.static_name.clone(),
                shot: shot_from_semantic(n),
            })
            .collect()
    }

    /// Hit-tests recorded boxes at stage point `(stage_x, stage_y)`, returning every overlapping
    /// capture-local ID sorted smallest-area first (tie-broken by ID).
    ///
    /// Note: recorded box overlap indicates elements whose rects contain that coordinate, NOT
    /// proof that a particular element painted that pixel (`.runecap` v1 stores no framebuffer or
    /// draw order).
    pub fn hit_test_stage(
        &self,
        local_frame: Option<usize>,
        stage_x: f32,
        stage_y: f32,
        transform: StageTransform,
    ) -> Vec<u32> {
        let Some([vx, vy]) = transform.stage_to_viewport(stage_x, stage_y) else {
            return Vec::new();
        };
        let boxes = match local_frame {
            Some(k) if !self.runecap.timeline_frames.is_empty() => self.frame_elements(k),
            _ => self.freeze_time_boxes(),
        };
        let mut hits: Vec<(f32, u32)> = boxes
            .into_iter()
            .filter_map(|el| {
                let [x, y, w, h] = el.shot.rect;
                let w_eff = w.max(0.0);
                let h_eff = h.max(0.0);
                let slop_x = if w_eff < MIN_HIT_SLOP_PT * 2.0 {
                    MIN_HIT_SLOP_PT
                } else {
                    0.0
                };
                let slop_y = if h_eff < MIN_HIT_SLOP_PT * 2.0 {
                    MIN_HIT_SLOP_PT
                } else {
                    0.0
                };
                if vx >= x - slop_x
                    && vx <= x + w_eff + slop_x
                    && vy >= y - slop_y
                    && vy <= y + h_eff + slop_y
                {
                    Some((w_eff * h_eff, el.id))
                } else {
                    None
                }
            })
            .collect();
        hits.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        hits.into_iter().map(|(_, id)| id).collect()
    }

    fn reconstruct_before(&self, local_frame: usize) -> BTreeMap<u32, Q5> {
        let mut state = self.seed_from_checkpoint(local_frame);
        let start = self.checkpoint_frame_for(local_frame);
        for k in start..local_frame.min(self.runecap.timeline_frames.len()) {
            for d in &self.runecap.timeline_frames[k].deltas {
                apply_delta(&mut state, d.id, d.mask, d.values);
            }
        }
        state
    }

    fn reconstruct_after(&self, local_frame: usize) -> BTreeMap<u32, Q5> {
        let mut state = self.seed_from_checkpoint(local_frame);
        let start = self.checkpoint_frame_for(local_frame);
        let end = local_frame
            .saturating_add(1)
            .min(self.runecap.timeline_frames.len());
        for k in start..end {
            for d in &self.runecap.timeline_frames[k].deltas {
                apply_delta(&mut state, d.id, d.mask, d.values);
            }
        }
        state
    }

    fn checkpoint_index_for(&self, local_frame: usize) -> usize {
        match self
            .checkpoints
            .binary_search_by_key(&local_frame, |(f, _)| *f)
        {
            Ok(idx) => idx,
            Err(idx) => idx.saturating_sub(1),
        }
    }

    fn checkpoint_frame_for(&self, local_frame: usize) -> usize {
        self.checkpoints
            .get(self.checkpoint_index_for(local_frame))
            .map_or(0, |(f, _)| *f)
    }

    fn seed_from_checkpoint(&self, local_frame: usize) -> BTreeMap<u32, Q5> {
        let mut state = BTreeMap::new();
        if let Some((_, entries)) = self.checkpoints.get(self.checkpoint_index_for(local_frame)) {
            for &(id, q) in entries {
                state.insert(id, q);
            }
        }
        state
    }
}

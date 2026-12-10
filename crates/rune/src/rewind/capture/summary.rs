//! Offline semantic diffing, first-bad-frame detection, and Markdown/text diagnostic summary
//! formatting for `.runecap` bundles.
//!
//! Keep the `.runecap` v1 interval-spike / idle-gap heuristic synchronized with
//! `crates/rune-cli/src/capture.rs` (which intentionally avoids depending on `rune` / `wgpu`).

use std::fmt::{self, Write as _};

use crate::runtime::{HashMap, HashSet};

use super::{
    BadFrameFinding, BadFrameReason, CaptureSummary, IDLE_GAP_THRESHOLD_MS, MAX_CAPTURE_ELEMENTS,
    Runecap, SemanticDelta, SemanticDivergence, SemanticNode, SemanticNodeUpdate, SemanticSnapshot,
};

struct EscapedControl<'a>(&'a str);

impl fmt::Display for EscapedControl<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !self.0.chars().any(char::is_control) {
            return f.write_str(self.0);
        }
        for ch in self.0.chars() {
            if ch.is_control() {
                fmt::Display::fmt(&ch.escape_default(), f)?;
            } else {
                f.write_char(ch)?;
            }
        }
        Ok(())
    }
}

/// Computes the exact incremental semantic delta transforming `base` into `next`.
pub fn diff_semantic_snapshots(base: &SemanticSnapshot, next: &SemanticSnapshot) -> SemanticDelta {
    let mut base_map: HashMap<u32, &SemanticNode> = HashMap::default();
    base_map.reserve(base.nodes.len());
    for n in &base.nodes {
        base_map.insert(n.id, n);
    }
    let mut next_ids: HashSet<u32> = HashSet::default();
    next_ids.reserve(next.nodes.len());
    for n in &next.nodes {
        next_ids.insert(n.id);
    }

    let mut added = Vec::new();
    let mut updated = Vec::new();
    let mut removed = Vec::new();

    for node in &next.nodes {
        match base_map.get(&node.id) {
            None => added.push(node.clone()),
            Some(prev) => {
                let changed = changed_node_fields(prev, node);
                if !changed.is_empty() {
                    updated.push(SemanticNodeUpdate {
                        node: node.clone(),
                        changed_fields: changed,
                    });
                }
            }
        }
    }
    for node in &base.nodes {
        if !next_ids.contains(&node.id) {
            removed.push(node.id);
        }
    }

    SemanticDelta {
        base_revision: base.revision,
        revision: next.revision,
        added,
        updated,
        removed,
    }
}

/// Lists every semantic field that changed between `a` and `b`.
pub(crate) fn changed_node_fields(a: &SemanticNode, b: &SemanticNode) -> Vec<String> {
    let mut out = Vec::new();
    if a.parent != b.parent {
        out.push("parent".into());
    }
    if a.role != b.role {
        out.push("role".into());
    }
    if a.static_name != b.static_name {
        out.push("static_name".into());
    }
    if a.rect_q != b.rect_q {
        out.push("rect".into());
    }
    if a.opacity_q != b.opacity_q {
        out.push("opacity".into());
    }
    if a.flags != b.flags {
        out.push("flags".into());
    }
    out
}

/// Returns the first structural/semantic difference between `expected` and `actual`, or `None`
/// when their allowlisted nodes match identically.
pub fn first_semantic_divergence(
    expected: &SemanticSnapshot,
    actual: &SemanticSnapshot,
) -> Option<SemanticDivergence> {
    let delta = diff_semantic_snapshots(expected, actual);
    if let Some(id) = delta.removed.first().copied() {
        let name = expected
            .nodes
            .iter()
            .find(|n| n.id == id)
            .and_then(|n| n.static_name.clone());
        return Some(SemanticDivergence {
            expected_revision: expected.revision,
            actual_revision: actual.revision,
            kind: "removed".into(),
            capture_id: id,
            static_name: name,
            changed_fields: Vec::new(),
            detail: format!("capture node #{id} present in expected snapshot is missing"),
        });
    }
    if let Some(node) = delta.added.into_iter().next() {
        let detail = format!(
            "unexpected capture node #{} (role {:?}) added",
            node.id, node.role
        );
        return Some(SemanticDivergence {
            expected_revision: expected.revision,
            actual_revision: actual.revision,
            kind: "added".into(),
            capture_id: node.id,
            static_name: node.static_name,
            changed_fields: Vec::new(),
            detail,
        });
    }
    if let Some(upd) = delta.updated.into_iter().next() {
        let detail = format!(
            "capture node #{} changed fields: {}",
            upd.node.id,
            upd.changed_fields.join(", ")
        );
        return Some(SemanticDivergence {
            expected_revision: expected.revision,
            actual_revision: actual.revision,
            kind: "updated".into(),
            capture_id: upd.node.id,
            static_name: upd.node.static_name,
            changed_fields: upd.changed_fields,
            detail,
        });
    }
    None
}

fn edge_distance_pt(a: [i32; 5], b: [i32; 5]) -> f32 {
    let edges = |q: [i32; 5]| {
        [
            q[0],
            q[1],
            q[0].saturating_add(q[2]),
            q[1].saturating_add(q[3]),
        ]
    };
    let ea = edges(a);
    let eb = edges(b);
    ea.iter()
        .zip(eb.iter())
        .map(|(x, y)| x.abs_diff(*y) as f32 / 100.0)
        .fold(0.0, f32::max)
}

impl Runecap {
    /// Returns the median and maximum **active** observed frame intervals (ms), excluding resting
    /// idle pauses (`>= IDLE_GAP_THRESHOLD_MS`).
    pub fn interval_stats_ms(&self) -> Option<(f32, f32)> {
        let mut active = Vec::with_capacity(self.frame_intervals.len());
        let mut max = f32::NEG_INFINITY;
        for s in &self.frame_intervals {
            let v = s.dt_ms;
            if v.is_finite() && v >= 0.0 && v < IDLE_GAP_THRESHOLD_MS {
                active.push(v);
                if v.total_cmp(&max).is_gt() {
                    max = v;
                }
            }
        }
        if active.is_empty() {
            return None;
        }
        let mid = active.len() / 2;
        let median = *active.select_nth_unstable_by(mid, f32::total_cmp).1;
        Some((median, max))
    }

    /// Counts observed intervals at or above [`IDLE_GAP_THRESHOLD_MS`] (resting window pauses).
    pub fn idle_gap_count(&self) -> usize {
        self.frame_intervals
            .iter()
            .filter(|s| s.dt_ms.is_finite() && s.dt_ms >= IDLE_GAP_THRESHOLD_MS)
            .count()
    }

    fn rel_ms_for_observed_frame(&self, observed_index: u64) -> Option<f64> {
        let local = observed_index.checked_sub(self.coverage.dropped_oldest_frames)?;
        let idx = usize::try_from(local).ok()?;
        self.timeline_frames.get(idx).map(|f| f.rel_ms)
    }

    /// Identifies the earliest observed anomalous frame across geometry jumps, active
    /// frame-interval spikes (`> 2.5x` active median, `>= 25 ms`, and `< IDLE_GAP_THRESHOLD_MS`),
    /// and recorded perf/watchdog observations, all compared on true observed frame indices.
    pub fn first_bad_frame(&self) -> Option<BadFrameFinding> {
        let base_frame = self.coverage.dropped_oldest_frames;
        let mut best: Option<BadFrameFinding> = None;
        let mut consider = |finding: BadFrameFinding| {
            if best
                .as_ref()
                .is_none_or(|p| finding.frame_index < p.frame_index)
            {
                best = Some(finding);
            }
        };

        // 1. Earliest geometry jump in the retained rewind timeline.
        let mut state: HashMap<u32, [i32; 5]> = HashMap::default();
        state.reserve(self.timeline_elements.len());
        for e in &self.timeline_elements {
            if let Some(q) = e.initial_q {
                state.insert(e.id, q);
            }
        }
        for (idx, frame) in self.timeline_frames.iter().enumerate() {
            let mut jump_ids = Vec::new();
            let mut jump_seen: HashSet<u32> = HashSet::default();
            let mut max_jump = 0.0f32;
            for d in &frame.deltas {
                let before = state.get(&d.id).copied();
                if d.mask == 0 {
                    state.remove(&d.id);
                    continue;
                }
                if before.is_none() && state.len() >= MAX_CAPTURE_ELEMENTS as usize {
                    continue;
                }
                let mut next = before.unwrap_or([0; 5]);
                for (bit, slot) in next.iter_mut().enumerate() {
                    if d.mask & (1 << bit) != 0 {
                        *slot = d.values[bit];
                    }
                }
                state.insert(d.id, next);
                if d.jump {
                    if jump_seen.insert(d.id) {
                        jump_ids.push(d.id);
                    }
                    if let Some(prev) = before {
                        max_jump = max_jump.max(edge_distance_pt(prev, next));
                    }
                }
            }
            if !jump_ids.is_empty() {
                consider(BadFrameFinding {
                    frame_index: base_frame.saturating_add(idx as u64),
                    rel_ms: Some(frame.rel_ms),
                    reason: BadFrameReason::GeometryJump {
                        max_jump_pt: max_jump,
                        element_ids: jump_ids,
                    },
                });
                break;
            }
        }

        // 2. Earliest observed active frame-interval spike (idle gaps excluded).
        if let Some((median, _)) = self.interval_stats_ms() {
            let threshold = (median * 2.5).max(25.0);
            if let Some(sample) = self
                .frame_intervals
                .iter()
                .filter(|s| s.dt_ms < IDLE_GAP_THRESHOLD_MS && s.dt_ms > threshold)
                .min_by_key(|s| s.frame_index)
            {
                consider(BadFrameFinding {
                    frame_index: sample.frame_index,
                    rel_ms: self.rel_ms_for_observed_frame(sample.frame_index),
                    reason: BadFrameReason::FrameIntervalSpike {
                        interval_ms: sample.dt_ms,
                        median_ms: median,
                    },
                });
            }
        }

        // 3. Earliest recorded perf/watchdog observation.
        if let Some(obs) = self.perf_observations.iter().min_by_key(|p| p.frame_index) {
            let frame_idx = u64::from(obs.frame_index);
            consider(BadFrameFinding {
                frame_index: frame_idx,
                rel_ms: self.rel_ms_for_observed_frame(frame_idx),
                reason: BadFrameReason::PerfObservation {
                    kind: obs.kind.clone(),
                    value_ms: obs.value_ms,
                    detail_code: obs.detail_code.clone(),
                },
            });
        }

        best
    }

    /// Compares this capture's final allowlisted semantic snapshot against `other`.
    pub fn compare_semantic(&self, other: &Runecap) -> Option<SemanticDivergence> {
        first_semantic_divergence(&self.semantic, &other.semantic)
    }

    /// Produces a structured summary suitable for CLI or JSON display.
    pub fn summarize(&self) -> CaptureSummary {
        let stats = self.interval_stats_ms();
        let jump_frame_count = self
            .timeline_frames
            .iter()
            .filter(|f| f.deltas.iter().any(|d| d.jump))
            .count();
        CaptureSummary {
            retained_frames: self.timeline_frames.len(),
            dropped_frames: self.coverage.dropped_oldest_frames,
            timeline_elements: self.timeline_elements.len(),
            semantic_nodes: self.semantic.nodes.len(),
            semantic_revision: self.semantic.revision,
            truncated: self.truncation.truncated,
            median_interval_ms: stats.map(|s| s.0),
            max_interval_ms: stats.map(|s| s.1),
            idle_gap_count: self.idle_gap_count(),
            jump_frame_count,
            unsupported_feature_count: self.unsupported_features.len(),
            first_bad_frame: self.first_bad_frame(),
        }
    }

    /// Formats a concise offline Markdown diagnostic report with explicit privacy, coverage,
    /// truncation, and non-replay scope disclosures.
    pub fn format_summary(&self) -> String {
        let sum = self.summarize();
        let mut out = String::with_capacity(1024);
        writeln!(
            out,
            "# Observed Diagnostic Capture (.runecap v{})",
            self.schema_version
        )
        .ok();
        writeln!(
            out,
            "- Kind: `{}` (exact arbitrary-process replay: `{}`)",
            EscapedControl(&self.capture_kind),
            self.exact_replay_supported
        )
        .ok();
        writeln!(
            out,
            "- Build: rune {} on {}/{} (build_id: {})",
            EscapedControl(&self.identity.rune_version),
            EscapedControl(&self.identity.target_os),
            EscapedControl(&self.identity.target_arch),
            EscapedControl(self.identity.build_id.as_deref().unwrap_or("none"))
        )
        .ok();
        writeln!(
            out,
            "- Viewport: {:.1}x{:.1} pt @ {:.2}x scale | frame {} | semantic revision {}",
            self.identity.viewport_pt[0],
            self.identity.viewport_pt[1],
            self.identity.device_scale,
            self.identity.presented_frame,
            self.identity.commit_revision
        )
        .ok();
        writeln!(
            out,
            "- Privacy: `{}` (raw text excluded: {}, dynamic keys excluded: {}, secure input excluded: {}, IME/key events excluded: {}, external effects excluded: {})",
            EscapedControl(&self.privacy.mode),
            self.privacy.raw_text_excluded,
            self.privacy.dynamic_keys_excluded,
            self.privacy.secure_input_excluded,
            self.privacy.ime_text_events_excluded,
            self.privacy.external_effects_excluded
        )
        .ok();
        writeln!(
            out,
            "- Omitted at ingestion: {} unmarked keys, {} IME events, {} key events, {} secure events, {} secure nodes, {} external payloads",
            self.privacy.omitted.unmarked_keys,
            self.privacy.omitted.ime_text_events,
            self.privacy.omitted.key_events,
            self.privacy.omitted.secure_events,
            self.privacy.omitted.secure_nodes,
            self.privacy.omitted.external_payloads
        )
        .ok();
        if self.truncation.truncated {
            write!(
                out,
                "- TRUNCATED: yes ({} / {} bytes; reasons: ",
                self.truncation.encoded_bytes, self.truncation.byte_budget
            )
            .ok();
            for (i, r) in self.truncation.reasons.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                out.push_str(r.as_str());
            }
            out.push_str(")\n");
        } else {
            writeln!(
                out,
                "- Truncated: no ({} / {} bytes)",
                self.truncation.encoded_bytes, self.truncation.byte_budget
            )
            .ok();
        }
        writeln!(
            out,
            "- Coverage: {}/{} timeline frames ({} dropped oldest), {}/{} semantic nodes, {}/{} deltas",
            self.coverage.retained_frames,
            self.coverage.observed_frames,
            self.coverage.dropped_oldest_frames,
            self.coverage.retained_semantic_nodes,
            self.coverage.observed_semantic_nodes,
            self.coverage.retained_semantic_deltas,
            self.coverage.observed_semantic_deltas
        )
        .ok();
        if let (Some(med), Some(max)) = (sum.median_interval_ms, sum.max_interval_ms) {
            writeln!(
                out,
                "- Observed active frame intervals (not a rerun promise): median {med:.2} ms, max {max:.2} ms ({} samples, {} idle gaps >= {IDLE_GAP_THRESHOLD_MS:.0} ms)",
                self.frame_intervals.len(),
                sum.idle_gap_count
            )
            .ok();
        }
        match &sum.first_bad_frame {
            Some(bad) => match bad.rel_ms {
                Some(ms) => {
                    writeln!(
                        out,
                        "- First observed bad frame: #{} ({ms:.2} ms) — {:?}",
                        bad.frame_index, bad.reason
                    )
                    .ok();
                }
                None => {
                    writeln!(
                        out,
                        "- First observed bad frame: #{} (evicted) — {:?}",
                        bad.frame_index, bad.reason
                    )
                    .ok();
                }
            },
            None => {
                writeln!(out, "- First observed bad frame: none detected").ok();
            }
        }
        if !self.unsupported_features.is_empty() {
            writeln!(out, "- Unsupported/GPU-specific features observed:").ok();
            for u in &self.unsupported_features {
                let feat = EscapedControl(&u.feature);
                match u.sample_capture_id {
                    Some(id) => {
                        writeln!(out, "  - `{feat}` (count: {}, sample node #{id})", u.count).ok()
                    }
                    None => writeln!(out, "  - `{feat}` (count: {})", u.count).ok(),
                };
            }
        }
        out
    }
}

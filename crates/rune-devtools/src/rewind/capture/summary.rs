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

#[doc(hidden)] pub struct EscapedControl<'a>(&'a str);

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
    let base_map: HashMap<u32, &SemanticNode> = base.nodes.iter().map(|n| (n.id, n)).collect();
    let next_ids: HashSet<u32> = next.nodes.iter().map(|n| n.id).collect();
    let mut added = Vec::new();
    let mut updated = Vec::new();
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
    let removed = base
        .nodes
        .iter()
        .map(|n| n.id)
        .filter(|id| !next_ids.contains(id))
        .collect();

    SemanticDelta {
        base_revision: base.revision,
        revision: next.revision,
        added,
        updated,
        removed,
    }
}

/// Lists every semantic field that changed between `a` and `b`.
#[doc(hidden)] pub fn changed_node_fields(a: &SemanticNode, b: &SemanticNode) -> Vec<String> {
    [
        (a.parent != b.parent, "parent"),
        (a.role != b.role, "role"),
        (a.static_name != b.static_name, "static_name"),
        (a.rect_q != b.rect_q, "rect"),
        (a.opacity_q != b.opacity_q, "opacity"),
        (a.flags != b.flags, "flags"),
    ]
    .into_iter()
    .filter(|&(changed, _)| changed)
    .map(|(_, field)| field.into())
    .collect()
}

/// Returns the first structural/semantic difference between `expected` and `actual`, or `None`
/// when their allowlisted nodes match identically.
pub fn first_semantic_divergence(
    expected: &SemanticSnapshot,
    actual: &SemanticSnapshot,
) -> Option<SemanticDivergence> {
    let delta = diff_semantic_snapshots(expected, actual);
    let diverge =
        |kind: &str, capture_id, static_name, changed_fields, detail| SemanticDivergence {
            expected_revision: expected.revision,
            actual_revision: actual.revision,
            kind: kind.into(),
            capture_id,
            static_name,
            changed_fields,
            detail,
        };
    if let Some(id) = delta.removed.first().copied() {
        let name = expected
            .nodes
            .iter()
            .find(|n| n.id == id)
            .and_then(|n| n.static_name.clone());
        let detail = format!("capture node #{id} present in expected snapshot is missing");
        return Some(diverge("removed", id, name, Vec::new(), detail));
    }
    if let Some(node) = delta.added.into_iter().next() {
        let detail = format!(
            "unexpected capture node #{} (role {:?}) added",
            node.id, node.role
        );
        let (id, name) = (node.id, node.static_name);
        return Some(diverge("added", id, name, Vec::new(), detail));
    }
    let upd = delta.updated.into_iter().next()?;
    let detail = format!(
        "capture node #{} changed fields: {}",
        upd.node.id,
        upd.changed_fields.join(", ")
    );
    let (id, name) = (upd.node.id, upd.node.static_name);
    Some(diverge("updated", id, name, upd.changed_fields, detail))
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
    edges(a)
        .into_iter()
        .zip(edges(b))
        .map(|(x, y)| x.abs_diff(y) as f32 / 100.0)
        .fold(0.0, f32::max)
}

impl Runecap {
    /// Returns the median and maximum **active** observed frame intervals (ms), excluding resting
    /// idle pauses (`>= IDLE_GAP_THRESHOLD_MS`).
    pub fn interval_stats_ms(&self) -> Option<(f32, f32)> {
        let mut active: Vec<f32> = self
            .frame_intervals
            .iter()
            .map(|s| s.dt_ms)
            .filter(|v| v.is_finite() && *v >= 0.0 && *v < IDLE_GAP_THRESHOLD_MS)
            .collect();
        let max = active.iter().copied().max_by(f32::total_cmp)?;
        let mid = active.len() / 2;
        rune_core::sort::small_sort_unstable_by(&mut active, |&a, &b| {
            rune_core::sort::f32_sort_key(a) < rune_core::sort::f32_sort_key(b)
        });
        let median = active[mid];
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
        let mut state: HashMap<u32, [i32; 5]> = self
            .timeline_elements
            .iter()
            .filter_map(|e| Some((e.id, e.initial_q?)))
            .collect();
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
        let mut out = String::with_capacity(1024);
        self.write_summary(&mut out).ok();
        out
    }

    fn write_summary(&self, out: &mut String) -> fmt::Result {
        let sum = self.summarize();
        writeln!(
            out,
            "# Observed Diagnostic Capture (.runecap v{})\n\
             - Kind: `{}` (exact arbitrary-process replay: `{}`)\n\
             - Build: rune {} on {}/{} (build_id: {})\n\
             - Viewport: {:.1}x{:.1} pt @ {:.2}x scale | frame {} | semantic revision {}",
            self.schema_version,
            EscapedControl(&self.capture_kind),
            self.exact_replay_supported,
            EscapedControl(&self.identity.rune_version),
            EscapedControl(&self.identity.target_os),
            EscapedControl(&self.identity.target_arch),
            EscapedControl(self.identity.build_id.as_deref().unwrap_or("none")),
            self.identity.viewport_pt[0],
            self.identity.viewport_pt[1],
            self.identity.device_scale,
            self.identity.presented_frame,
            self.identity.commit_revision
        )?;
        writeln!(
            out,
            "- Privacy: `{}` (raw text excluded: {}, dynamic keys excluded: {}, secure input excluded: {}, IME/key events excluded: {}, external effects excluded: {})\n\
             - Omitted at ingestion: {} unmarked keys, {} IME events, {} key events, {} secure events, {} secure nodes, {} external payloads",
            EscapedControl(&self.privacy.mode),
            self.privacy.raw_text_excluded,
            self.privacy.dynamic_keys_excluded,
            self.privacy.secure_input_excluded,
            self.privacy.ime_text_events_excluded,
            self.privacy.external_effects_excluded,
            self.privacy.omitted.unmarked_keys,
            self.privacy.omitted.ime_text_events,
            self.privacy.omitted.key_events,
            self.privacy.omitted.secure_events,
            self.privacy.omitted.secure_nodes,
            self.privacy.omitted.external_payloads
        )?;
        if self.truncation.truncated {
            write!(
                out,
                "- TRUNCATED: yes ({} / {} bytes; reasons: ",
                self.truncation.encoded_bytes, self.truncation.byte_budget
            )?;
            for (i, r) in self.truncation.reasons.iter().enumerate() {
                out.push_str(if i > 0 { ", " } else { "" });
                out.push_str(r.as_str());
            }
            out.push_str(")\n");
        } else {
            writeln!(
                out,
                "- Truncated: no ({} / {} bytes)",
                self.truncation.encoded_bytes, self.truncation.byte_budget
            )?;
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
        )?;
        if let (Some(med), Some(max)) = (sum.median_interval_ms, sum.max_interval_ms) {
            writeln!(
                out,
                "- Observed active frame intervals (not a rerun promise): median {med:.2} ms, max {max:.2} ms ({} samples, {} idle gaps >= {IDLE_GAP_THRESHOLD_MS:.0} ms)",
                self.frame_intervals.len(),
                sum.idle_gap_count
            )?;
        }
        match &sum.first_bad_frame {
            Some(bad) => {
                write!(out, "- First observed bad frame: #{} (", bad.frame_index)?;
                match bad.rel_ms {
                    Some(ms) => write!(out, "{ms:.2} ms")?,
                    None => out.push_str("evicted"),
                }
                writeln!(out, ") — {:?}", bad.reason)?;
            }
            None => writeln!(out, "- First observed bad frame: none detected")?,
        }
        if !self.unsupported_features.is_empty() {
            writeln!(out, "- Unsupported/GPU-specific features observed:")?;
            for u in &self.unsupported_features {
                let feat = EscapedControl(&u.feature);
                write!(out, "  - `{feat}` (count: {}", u.count)?;
                if let Some(id) = u.sample_capture_id {
                    write!(out, ", sample node #{id}")?;
                }
                out.push_str(")\n");
            }
        }
        Ok(())
    }
}

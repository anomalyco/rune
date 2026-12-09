//! Privacy-safe ingestion of already-materialized runtime and rewind observations into a `.runecap`.
//!
//! Raw text, element labels, tooltips, descriptions, selected text, dynamic/unmarked keys, full
//! element paths, secure input values, pre-routing IME/keyboard [`WindowEvent`]s, and external
//! network payloads are dropped at ingestion rather than logged and stripped later.

use std::collections::{BTreeMap, VecDeque};

use rune_motion::NodeId;

use crate::input::window_event::WindowEvent;
use crate::rewind::clip::Clip;
use crate::rewind::tape::{Tape, quantize};
use crate::runtime::{HashMap, Runtime, RuntimeCore};

use super::format::encode_runecap;
use super::summary::diff_semantic_snapshots;
use super::{
    CaptureError, CaptureIdentity, CaptureOptions, CoverageReport, MAX_CAPTURE_ELEMENTS,
    MAX_FRAME_INTERVALS, MAX_OBSERVED_EVENTS, MAX_PERF_OBSERVATIONS, MAX_SEMANTIC_DELTAS,
    MAX_UNSUPPORTED_FEATURES, ObservedEvent, ObservedEventKind, ObservedSurfaceCounts,
    OmittedInputs, PerfObservation, PrivacyPolicy, PrivacyReport, RUNECAP_VERSION, Runecap,
    SemanticDelta, SemanticFlags, SemanticNode, SemanticSnapshot, TimelineDelta, TimelineElement,
    TimelineFrame, TruncationReason, TruncationReport, UnsupportedFeature,
};

/// Monotonic mapping from runtime `NodeId` values to capture-local `1..=N` integer IDs.
///
/// Ensures raw internal node IDs, memory addresses, and dynamic path strings never leak into
/// `.runecap` files or privacy-safe `tree.diff` responses.
#[derive(Clone, Debug, Default)]
pub struct CaptureIdTable {
    next_id: u32,
    node_to_local: HashMap<u64, u32>,
}

impl CaptureIdTable {
    /// Returns the existing capture-local ID for `node_id`, or allocates the next `1..=N` ID.
    pub fn intern(&mut self, node_id: u64) -> u32 {
        if let Some(&id) = self.node_to_local.get(&node_id) {
            return id;
        }
        self.next_id = self.next_id.saturating_add(1).max(1);
        let id = self.next_id;
        self.node_to_local.insert(node_id, id);
        id
    }

    /// Looks up the capture-local ID for `node_id` without inserting.
    pub fn get(&self, node_id: u64) -> Option<u32> {
        self.node_to_local.get(&node_id).copied()
    }

    /// Clears the table and shrinks backing storage when it grew large.
    pub fn clear(&mut self) {
        self.next_id = 0;
        self.node_to_local.clear();
        if self.node_to_local.capacity() > 256 {
            self.node_to_local.shrink_to(64);
        }
    }
}

/// Bounded ring recorder collecting privacy-safe frame observations alongside [`crate::rewind::Rewind`].
#[derive(Clone, Debug)]
pub struct CaptureRecorder {
    policy: PrivacyPolicy,
    ids: CaptureIdTable,
    intervals_ms: VecDeque<f32>,
    observed_intervals: u64,
    dropped_intervals: u64,
    perf: VecDeque<PerfObservation>,
    observed_perf: u64,
    dropped_perf: u64,
    events: VecDeque<ObservedEvent>,
    observed_events: u64,
    dropped_events: u64,
    last_semantic: Option<SemanticSnapshot>,
    deltas: VecDeque<SemanticDelta>,
    observed_deltas: u64,
    dropped_deltas: u64,
    omitted: OmittedInputs,
    max_intervals: usize,
    max_perf: usize,
    max_events: usize,
    max_deltas: usize,
}

impl Default for CaptureRecorder {
    fn default() -> Self {
        Self::new(PrivacyPolicy::Strict)
    }
}

impl CaptureRecorder {
    /// Creates a bounded recorder enforcing `policy` at ingestion time.
    pub fn new(policy: PrivacyPolicy) -> Self {
        Self {
            policy,
            ids: CaptureIdTable::default(),
            intervals_ms: VecDeque::new(),
            observed_intervals: 0,
            dropped_intervals: 0,
            perf: VecDeque::new(),
            observed_perf: 0,
            dropped_perf: 0,
            events: VecDeque::new(),
            observed_events: 0,
            dropped_events: 0,
            last_semantic: None,
            deltas: VecDeque::new(),
            observed_deltas: 0,
            dropped_deltas: 0,
            omitted: OmittedInputs::default(),
            max_intervals: MAX_FRAME_INTERVALS,
            max_perf: MAX_PERF_OBSERVATIONS,
            max_events: MAX_OBSERVED_EVENTS,
            max_deltas: 64.min(MAX_SEMANTIC_DELTAS as usize),
        }
    }

    /// Overrides the frame interval ring capacity (clamped to [`MAX_FRAME_INTERVALS`]).
    pub fn with_max_intervals(mut self, cap: usize) -> Self {
        self.max_intervals = cap.min(MAX_FRAME_INTERVALS);
        self
    }

    /// Records one observed frame interval in milliseconds (quantized to 0.01 ms).
    pub fn record_frame_interval_ms(&mut self, ms: f32) {
        if !ms.is_finite() || ms < 0.0 {
            return;
        }
        self.observed_intervals = self.observed_intervals.saturating_add(1);
        if self.max_intervals == 0 {
            self.dropped_intervals = self.dropped_intervals.saturating_add(1);
            return;
        }
        if self.intervals_ms.len() >= self.max_intervals {
            self.intervals_ms.pop_front();
            self.dropped_intervals = self.dropped_intervals.saturating_add(1);
        }
        let q = (ms * 100.0).round() / 100.0;
        self.intervals_ms.push_back(q);
    }

    /// Records one observed watchdog or performance marker (code/number only; no paths or text).
    pub fn record_perf_observation(
        &mut self,
        frame_index: u32,
        kind: impl Into<String>,
        value_ms: Option<f32>,
        detail_code: impl Into<String>,
    ) {
        self.observed_perf = self.observed_perf.saturating_add(1);
        if self.max_perf == 0 {
            self.dropped_perf = self.dropped_perf.saturating_add(1);
            return;
        }
        if self.perf.len() >= self.max_perf {
            self.perf.pop_front();
            self.dropped_perf = self.dropped_perf.saturating_add(1);
        }
        let clean_ms = value_ms
            .filter(|v| v.is_finite() && *v >= 0.0)
            .map(|v| (v * 100.0).round() / 100.0);
        self.perf.push_back(PerfObservation {
            frame_index,
            kind: kind.into(),
            value_ms: clean_ms,
            detail_code: detail_code.into(),
        });
    }

    /// Classifies a pre-routing [`WindowEvent`] at ingestion time without persisting text, key
    /// codes, or IME payloads.
    ///
    /// Both `WindowEvent::Ime` and `WindowEvent::Key` are dropped immediately so drop-time
    /// zeroization of typed characters is never undone by capture logs.
    pub fn record_window_event(
        &mut self,
        frame_index: u32,
        event: &WindowEvent,
        secure_focus: bool,
    ) {
        let kind = match event {
            WindowEvent::Ime(_) => {
                self.omitted.ime_text_events = self.omitted.ime_text_events.saturating_add(1);
                return;
            }
            WindowEvent::Key(_) => {
                self.omitted.key_events = self.omitted.key_events.saturating_add(1);
                if secure_focus {
                    self.omitted.secure_events = self.omitted.secure_events.saturating_add(1);
                }
                return;
            }
            WindowEvent::PointerButton { pressed, .. } => {
                if secure_focus {
                    self.omitted.secure_events = self.omitted.secure_events.saturating_add(1);
                    return;
                }
                ObservedEventKind::PointerButton { pressed: *pressed }
            }
            WindowEvent::PointerMoved { .. }
            | WindowEvent::PointerEntered { .. }
            | WindowEvent::PointerLeft { .. } => {
                if secure_focus {
                    self.omitted.secure_events = self.omitted.secure_events.saturating_add(1);
                    return;
                }
                ObservedEventKind::PointerMove
            }
            WindowEvent::Wheel { .. } => ObservedEventKind::Wheel,
            WindowEvent::Touch { .. } => {
                if secure_focus {
                    self.omitted.secure_events = self.omitted.secure_events.saturating_add(1);
                    return;
                }
                ObservedEventKind::Touch
            }
            WindowEvent::PinchGesture { .. }
            | WindowEvent::RotationGesture { .. }
            | WindowEvent::DoubleTapGesture { .. } => ObservedEventKind::Gesture,
            WindowEvent::Focused(v) => ObservedEventKind::Focused(*v),
            WindowEvent::Occluded(v) => ObservedEventKind::Occluded(*v),
            WindowEvent::Resized { width, height } => ObservedEventKind::Resized {
                width: *width,
                height: *height,
            },
            WindowEvent::ScaleFactorChanged { scale_factor } => {
                let q = if scale_factor.is_finite() && *scale_factor > 0.0 {
                    (*scale_factor * 1000.0).round().clamp(1.0, u32::MAX as f64) as u32
                } else {
                    1000
                };
                ObservedEventKind::ScaleFactorChanged { scale_q: q }
            }
            WindowEvent::CloseRequested => ObservedEventKind::CloseRequested,
            WindowEvent::Moved { .. } => return,
            WindowEvent::ModifiersChanged(_) => {
                self.omitted.key_events = self.omitted.key_events.saturating_add(1);
                return;
            }
        };

        self.observed_events = self.observed_events.saturating_add(1);
        if self.max_events == 0 {
            self.dropped_events = self.dropped_events.saturating_add(1);
            return;
        }
        if self.events.len() >= self.max_events {
            self.events.pop_front();
            self.dropped_events = self.dropped_events.saturating_add(1);
        }
        self.events.push_back(ObservedEvent { frame_index, kind });
    }

    /// Notes that an external network/IPC payload occurred without ever accepting its bytes.
    pub fn note_external_payload_omitted(&mut self) {
        self.omitted.external_payloads = self.omitted.external_payloads.saturating_add(1);
    }

    /// Snapshots the currently materialized semantic tree and appends a delta when `revision`
    /// moved since the previous recorded snapshot.
    pub fn record_semantic<S: 'static>(&mut self, rt: &Runtime<S>) {
        self.record_semantic_core(rt.core());
    }

    /// Records a semantic delta directly from [`RuntimeCore`].
    pub(crate) fn record_semantic_core(&mut self, rt: &RuntimeCore) {
        let (snap, _id_map, unmarked, secure_nodes) =
            snapshot_semantic_core(rt, &mut self.ids, &self.policy);
        self.omitted.unmarked_keys = self.omitted.unmarked_keys.max(unmarked);
        self.omitted.secure_nodes = self.omitted.secure_nodes.max(secure_nodes);
        if let Some(prev) = &self.last_semantic {
            if prev.revision == snap.revision {
                return;
            }
            let delta = diff_semantic_snapshots(prev, &snap);
            if !delta.added.is_empty() || !delta.updated.is_empty() || !delta.removed.is_empty() {
                self.observed_deltas = self.observed_deltas.saturating_add(1);
                if self.max_deltas == 0 {
                    self.dropped_deltas = self.dropped_deltas.saturating_add(1);
                } else {
                    if self.deltas.len() >= self.max_deltas {
                        self.deltas.pop_front();
                        self.dropped_deltas = self.dropped_deltas.saturating_add(1);
                    }
                    self.deltas.push_back(delta);
                }
            }
        }
        self.last_semantic = Some(snap);
    }

    /// Counts of omitted private inputs recorded so far.
    pub const fn omitted(&self) -> OmittedInputs {
        self.omitted
    }

    /// Retained coarse observed events.
    pub fn observed_events(&self) -> &VecDeque<ObservedEvent> {
        &self.events
    }
}

/// Builds a privacy-safe allowlisted [`SemanticSnapshot`] from already-materialized runtime state.
///
/// Does not advance a frame, mutate layout, or include text content, element labels, tooltips,
/// descriptions, selected text, caret text offsets, dynamic paths, or unlisted dynamic keys.
/// Returns `(snapshot, local_to_runtime_node_ids, unmarked_keys_omitted, secure_nodes_seen)`.
pub(crate) fn snapshot_semantic_core(
    rt: &RuntimeCore,
    ids: &mut CaptureIdTable,
    policy: &PrivacyPolicy,
) -> (SemanticSnapshot, Vec<(u32, NodeId)>, u64, u64) {
    let mut path_to_node: HashMap<&str, (usize, NodeId)> = HashMap::default();
    path_to_node.reserve(rt.tree.nodes.len());
    for (idx, node) in rt.tree.nodes.iter().enumerate() {
        path_to_node.insert(node.path.as_str(), (idx, node.id));
    }

    let elements = rt.elements();
    let mut index_to_local: Vec<u32> = Vec::with_capacity(elements.len());
    let mut local_to_node: Vec<(u32, NodeId)> = Vec::with_capacity(elements.len());
    let mut synth_counter = 0u64;

    for e in &elements {
        let local_id = if let Some(&(_node_idx, node_id)) = path_to_node.get(e.path.as_str()) {
            let lid = ids.intern(node_id.0);
            local_to_node.push((lid, node_id));
            lid
        } else {
            // Synthetic flying element outside `tree.nodes`: assign deterministic high-bit key.
            synth_counter = synth_counter.saturating_add(1);
            ids.intern((1u64 << 63) | synth_counter)
        };
        index_to_local.push(local_id);
    }

    let mut nodes = Vec::with_capacity(elements.len());
    let mut unmarked_keys = 0u64;
    let mut secure_nodes = 0u64;
    for (idx, e) in elements.iter().enumerate() {
        let secure = path_to_node
            .get(e.path.as_str())
            .is_some_and(|&(ni, _)| rt.tree.nodes[ni].is_secure())
            || rt.tree.element_is_secure(&e.path);
        if secure {
            secure_nodes = secure_nodes.saturating_add(1);
        }
        let (static_name, omitted_key) = policy.filter_name(secure, e.trace_name, e.key.as_deref());
        if omitted_key {
            unmarked_keys = unmarked_keys.saturating_add(1);
        }
        let q = quantize(e.rect, e.opacity);
        let parent = e.parent.and_then(|pi| index_to_local.get(pi).copied());
        nodes.push(SemanticNode {
            id: index_to_local[idx],
            parent,
            role: e.role.to_owned(),
            static_name,
            rect_q: [q[0], q[1], q[2], q[3]],
            opacity_q: q[4],
            flags: SemanticFlags {
                focusable: e.focusable,
                focused: e.focused,
                focus_visible: e.focus_visible,
                inert: e.inert,
                exiting: e.exiting,
                moving: e.moving,
                clips: e.clips,
                scrolling: e.scrolling,
                item_selected: e.item_selected,
                busy: e.busy,
                secure,
                expanded: e.expanded,
                level: e.level,
                scroll_axes: e.scroll_axes,
                material_fallback: e.material_fallback,
                has_blur: e.blur > 0.0,
                has_backdrop_blur: e.backdrop_blur > 0.0,
            },
        });
    }

    (
        SemanticSnapshot {
            revision: rt.commit.commits,
            nodes,
        },
        local_to_node,
        unmarked_keys,
        secure_nodes,
    )
}

/// Scans already-materialized runtime nodes for GPU-specific or unsupported capture features.
///
/// Only reads existing fields without triggering `Cold::DerefMut` allocations or advancing a frame.
pub(crate) fn collect_unsupported_features(
    rt: &RuntimeCore,
    ids: &mut CaptureIdTable,
    extra: &[String],
) -> Vec<UnsupportedFeature> {
    let mut counts: BTreeMap<String, (u32, Option<u32>)> = BTreeMap::new();
    let mut bump = |feature: &str, capture_id: Option<u32>| {
        let entry = counts.entry(feature.to_owned()).or_insert((0, None));
        entry.0 = entry.0.saturating_add(1);
        if entry.1.is_none() {
            entry.1 = capture_id;
        }
    };

    for n in &rt.tree.nodes {
        let cid = ids.get(n.id.0);
        if n.vis.backdrop_blur > 0.0 {
            bump("backdrop_blur", cid);
        }
        if n.vis.blur > 0.0 {
            bump("layer_blur", cid);
        }
        if n.vis.shader.is_some() {
            bump("shader", cid);
        }
        if n.vis.effect.is_some() {
            bump("effect_slot", cid);
        }
        if n.vis.pixels.is_some() || n.vis.web_image.is_some() {
            bump("image", cid);
        }
        if let Some((surf, _)) = &n.vis.surface {
            if let Some(video) = surf.video() {
                match video.snapshot().kind {
                    crate::video::Kind::Video => bump("video", cid),
                    crate::video::Kind::Audio => bump("audio", cid),
                }
            } else {
                bump("native_surface", cid);
            }
        }
        if n.vis.clip.is_some() {
            bump("soft_clip", cid);
        }
        if n.native_view.is_some() {
            bump("native_view", cid);
        }
    }

    for feat in extra {
        if !feat.is_empty() {
            bump(feat, None);
        }
    }

    counts
        .into_iter()
        .take(MAX_UNSUPPORTED_FEATURES)
        .map(|(feature, (count, sample_capture_id))| UnsupportedFeature {
            feature,
            count,
            sample_capture_id,
        })
        .collect()
}

/// Freezes and encodes a bounded, privacy-safe `.runecap` directly from a [`Runtime<S>`].
///
/// Uses the runtime's attached [`crate::rewind::Rewind`] (if any) without pausing or advancing it.
pub fn freeze_from_runtime<S: 'static>(
    rt: &Runtime<S>,
    recorder: Option<&CaptureRecorder>,
    presented_frame: u64,
    opts: &CaptureOptions,
) -> Result<(Runecap, Vec<u8>), CaptureError> {
    let clip = rt.rewind().map(crate::rewind::Rewind::snapshot_clip);
    freeze_runecap_core(
        rt.core(),
        clip.as_ref(),
        recorder,
        None,
        None,
        presented_frame,
        opts,
    )
}

/// Freezes and encodes a bounded, privacy-safe `.runecap` from already-materialized [`RuntimeCore`]
/// observations, optional rewind [`Clip`], optional [`CaptureRecorder`], optional external semantic
/// deltas, and optional [`ObservedSurfaceCounts`].
pub(crate) fn freeze_runecap_core(
    rt: &RuntimeCore,
    clip: Option<&Clip>,
    recorder: Option<&CaptureRecorder>,
    extra_deltas: Option<&[SemanticDelta]>,
    surface_counts: Option<ObservedSurfaceCounts>,
    presented_frame: u64,
    opts: &CaptureOptions,
) -> Result<(Runecap, Vec<u8>), CaptureError> {
    let mut ids = CaptureIdTable::default();
    let (semantic, _local_map, unmarked_sem, secure_nodes) =
        snapshot_semantic_core(rt, &mut ids, &opts.privacy);

    let mut omitted = recorder.map_or_else(OmittedInputs::default, CaptureRecorder::omitted);
    omitted.unmarked_keys = omitted.unmarked_keys.saturating_add(unmarked_sem);
    omitted.secure_nodes = omitted.secure_nodes.max(secure_nodes);

    let mut truncation_reasons = Vec::new();
    let mut timeline_elements = Vec::new();
    let mut timeline_frames = Vec::new();
    let mut observed_frames = 0u64;
    let mut dropped_oldest_frames = 0u64;
    let mut observed_window_secs = 0.0f64;
    let mut observed_elements = 0u64;
    let mut derived_intervals = Vec::new();

    if let Some(clip) = clip {
        omitted.unmarked_keys = omitted
            .unmarked_keys
            .saturating_add(clip.omitted_dynamic_names);
        dropped_oldest_frames = clip.evicted_frames;
        observed_frames = (clip.len() as u64).saturating_add(clip.evicted_frames);
        observed_window_secs = clip.duration();
        if clip.evicted_frames > 0 {
            truncation_reasons.push(TruncationReason::RewindRingEvicted);
        }

        let initial_map: HashMap<u32, [i32; 5]> =
            clip.initial_quantized().iter().copied().collect();
        let el_total = clip.names.len();
        observed_elements = el_total as u64;
        let el_cap = el_total.min(MAX_CAPTURE_ELEMENTS as usize);
        let mut clip_id_to_local: HashMap<u32, u32> = HashMap::default();
        for raw_id in 0..el_cap {
            let cid = raw_id as u32;
            let raw_name = clip.name(cid);
            let is_static = clip.is_static_name(cid);
            let (static_name, suppressed) = if raw_name.is_empty() {
                (None, false)
            } else if is_static {
                (Some(raw_name.to_owned()), false)
            } else if opts.privacy.allows_key(raw_name) {
                (Some(raw_name.to_owned()), false)
            } else {
                (None, true)
            };
            if suppressed {
                omitted.unmarked_keys = omitted.unmarked_keys.saturating_add(1);
            }
            let local_id = (raw_id as u32).saturating_add(1);
            clip_id_to_local.insert(cid, local_id);
            timeline_elements.push(TimelineElement {
                id: local_id,
                static_name,
                initial_q: initial_map.get(&cid).copied(),
            });
        }
        if el_total > el_cap {
            truncation_reasons.push(TruncationReason::TimelineBudget);
        }

        for k in 0..clip.len() {
            let rel_ms = ((clip.time(k) * 1000.0) * 100.0).round() / 100.0;
            let jumps = clip.frame_jumps(k);
            let mut deltas = Vec::new();
            Tape::decode(clip.frame_words(k), |raw_id, mask, values| {
                if let Some(&local_id) = clip_id_to_local.get(&raw_id) {
                    deltas.push(TimelineDelta {
                        id: local_id,
                        mask: (mask & 0x1F) as u8,
                        values: *values,
                        jump: jumps.contains(&raw_id),
                    });
                }
            });
            timeline_frames.push(TimelineFrame { rel_ms, deltas });
        }

        // Derive observed intervals from rewind frame timestamps when no explicit recorder list exists.
        if recorder.is_none_or(|r| r.intervals_ms.is_empty()) {
            let raw = clip.raw_times();
            for pair in raw.windows(2) {
                let dt_ms = (pair[1] - pair[0]) * 1000.0;
                if dt_ms.is_finite() && dt_ms >= 0.0 {
                    derived_intervals.push(((dt_ms as f32) * 100.0).round() / 100.0);
                }
            }
            if derived_intervals.len() > MAX_FRAME_INTERVALS {
                let drop_n = derived_intervals.len() - MAX_FRAME_INTERVALS;
                derived_intervals.drain(..drop_n);
            }
        }
    }

    let (frame_intervals_ms, observed_intervals, dropped_intervals) = match recorder {
        Some(r) if !r.intervals_ms.is_empty() => (
            r.intervals_ms.iter().copied().collect(),
            r.observed_intervals,
            r.dropped_intervals,
        ),
        _ => {
            let n = derived_intervals.len() as u64;
            (derived_intervals, n, 0)
        }
    };

    let (perf_observations, observed_perf, dropped_perf) = match recorder {
        Some(r) => (
            r.perf.iter().cloned().collect(),
            r.observed_perf,
            r.dropped_perf,
        ),
        None => (Vec::new(), 0, 0),
    };
    let (observed_events, total_events, dropped_events) = match recorder {
        Some(r) => (
            r.events.iter().cloned().collect(),
            r.observed_events,
            r.dropped_events,
        ),
        None => (Vec::new(), 0, 0),
    };
    let (semantic_deltas, observed_deltas, dropped_deltas) = if let Some(ext) = extra_deltas {
        let take_n = ext.len().min(MAX_SEMANTIC_DELTAS as usize);
        let skip = ext.len() - take_n;
        (ext[skip..].to_vec(), ext.len() as u64, skip as u64)
    } else if let Some(r) = recorder {
        (
            r.deltas.iter().cloned().collect(),
            r.observed_deltas,
            r.dropped_deltas,
        )
    } else {
        (Vec::new(), 0, 0)
    };

    let mut unsupported_features =
        collect_unsupported_features(rt, &mut ids, &opts.extra_unsupported);
    let fallback_count = semantic
        .nodes
        .iter()
        .filter(|n| n.flags.material_fallback)
        .count() as u32;
    if fallback_count > 0
        && !unsupported_features
            .iter()
            .any(|u| u.feature == "system_material_fallback")
    {
        let sample_id = semantic
            .nodes
            .iter()
            .find(|n| n.flags.material_fallback)
            .map(|n| n.id);
        unsupported_features.push(UnsupportedFeature {
            feature: "system_material_fallback".into(),
            count: fallback_count,
            sample_capture_id: sample_id,
        });
    }

    if dropped_intervals > 0 && !truncation_reasons.contains(&TruncationReason::IntervalsBudget) {
        truncation_reasons.push(TruncationReason::IntervalsBudget);
    }
    if dropped_perf > 0 && !truncation_reasons.contains(&TruncationReason::PerfObservationsBudget) {
        truncation_reasons.push(TruncationReason::PerfObservationsBudget);
    }
    if dropped_events > 0 && !truncation_reasons.contains(&TruncationReason::EventsBudget) {
        truncation_reasons.push(TruncationReason::EventsBudget);
    }
    if dropped_deltas > 0 && !truncation_reasons.contains(&TruncationReason::SemanticDeltasBudget) {
        truncation_reasons.push(TruncationReason::SemanticDeltasBudget);
    }

    let truncated = !truncation_reasons.is_empty();
    let observed_semantic_nodes = semantic.nodes.len() as u64;
    let mut cap = Runecap {
        schema_version: RUNECAP_VERSION,
        capture_kind: "observed_diagnostic".into(),
        exact_replay_supported: false,
        identity: CaptureIdentity {
            rune_version: env!("CARGO_PKG_VERSION").into(),
            target_os: std::env::consts::OS.into(),
            target_arch: std::env::consts::ARCH.into(),
            viewport_pt: [rt.viewport.0, rt.viewport.1],
            device_scale: rt.env.scale,
            dark_system: rt.env.system_dark,
            reduced_motion: rt.reduced_motion,
            commit_revision: rt.commit.commits,
            presented_frame,
            window_label: opts.window_label.clone(),
            build_id: opts.build_id.clone(),
        },
        privacy: PrivacyReport {
            mode: opts.privacy.mode_str().into(),
            raw_text_excluded: true,
            dynamic_keys_excluded: matches!(opts.privacy, PrivacyPolicy::Strict),
            secure_input_excluded: true,
            ime_text_events_excluded: true,
            external_effects_excluded: true,
            omitted,
        },
        coverage: CoverageReport {
            observed_frames,
            retained_frames: timeline_frames.len() as u32,
            dropped_oldest_frames,
            observed_window_secs,
            retained_window_secs: 0.0,
            observed_elements,
            retained_elements: timeline_elements.len() as u32,
            observed_semantic_nodes,
            retained_semantic_nodes: semantic.nodes.len() as u32,
            dropped_semantic_nodes: 0,
            observed_semantic_deltas: observed_deltas,
            retained_semantic_deltas: semantic_deltas.len() as u32,
            dropped_semantic_deltas: dropped_deltas,
            observed_intervals,
            retained_intervals: frame_intervals_ms.len() as u32,
            dropped_intervals,
            observed_perf_observations: observed_perf,
            retained_perf_observations: perf_observations.len() as u32,
            dropped_perf_observations: dropped_perf,
            observed_events: total_events,
            retained_events: observed_events.len() as u32,
            dropped_events,
        },
        truncation: TruncationReport {
            truncated,
            byte_budget: opts.max_bytes,
            encoded_bytes: 0,
            reasons: truncation_reasons,
        },
        timeline_elements,
        timeline_frames,
        semantic,
        semantic_deltas,
        frame_intervals_ms,
        surface_counts,
        perf_observations,
        observed_events,
        unsupported_features,
    };

    let bytes = encode_runecap(&mut cap, opts.max_bytes)?;
    Ok((cap, bytes))
}

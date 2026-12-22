//! Capture-local ID table and bounded privacy-safe ring recorder for `.runecap` ingestion.

use std::collections::VecDeque;

use crate::input::window_event::WindowEvent;
use crate::rewind::StableKey;
use crate::runtime::{HashMap, HashSet, Runtime, RuntimeCore};

use super::ingest::snapshot_semantic_core;
use super::summary::diff_semantic_snapshots;
use super::{
    FrameIntervalSample, MAX_FRAME_INTERVALS, MAX_ID_TABLE_ENTRIES, MAX_OBSERVED_EVENTS,
    MAX_PERF_OBSERVATIONS, MAX_SEMANTIC_DELTAS, ObservedEvent, ObservedEventKind, OmittedInputs,
    PerfObservation, PrivacyPolicy, SemanticDelta, SemanticNode, SemanticSnapshot,
};

/// Monotonic mapping from runtime `NodeId` values to capture-local `1..=N` integer IDs.
///
/// Ensures raw internal node IDs, memory addresses, and dynamic path strings never leak into
/// `.runecap` files or privacy-safe `tree.diff` responses, while keeping IDs unified across
/// semantic snapshots, semantic deltas, and rewind timeline elements.
#[derive(Clone, Debug, Default)]
pub struct CaptureIdTable {
    next_id: u32,
    node_to_local: HashMap<StableKey, u32>,
}

impl CaptureIdTable {
    /// Returns the existing capture-local ID for `node_id`, or allocates the next `1..=N` ID.
    ///
    /// Caps live map entries at [`MAX_ID_TABLE_ENTRIES`] so long-running sessions never grow
    /// without bound even before pruning runs.
    pub fn intern(&mut self, node_id: u64) -> u32 {
        self.intern_key(StableKey::from_raw_node(node_id))
    }

    /// Looks up the capture-local ID for `node_id` without inserting.
    pub fn get(&self, node_id: u64) -> Option<u32> {
        self.get_key(StableKey::from_raw_node(node_id))
    }

    /// Returns the existing capture-local ID for stable element identity `key`, or allocates the
    /// next `1..=N` ID so semantic snapshots, historical semantic deltas, and rewind timeline
    /// elements keep the same capture-local ID even across remounts that mint fresh `NodeId`s.
    #[doc(hidden)] pub fn intern_key(&mut self, key: StableKey) -> u32 {
        if let Some(&id) = self.node_to_local.get(&key) {
            return id;
        }
        self.next_id = self.next_id.saturating_add(1).max(1);
        let id = self.next_id;
        if self.node_to_local.len() < MAX_ID_TABLE_ENTRIES {
            self.node_to_local.insert(key, id);
        }
        id
    }

    /// Looks up the capture-local ID for stable element identity `key` without inserting.
    #[doc(hidden)] pub fn get_key(&self, key: StableKey) -> Option<u32> {
        self.node_to_local.get(&key).copied()
    }

    /// Retains only mappings whose capture-local ID is present in `keep_local_ids`, shrinking the
    /// backing map with 4x/2x hysteresis.
    pub fn retain_ids(&mut self, keep_local_ids: &HashSet<u32>) {
        self.node_to_local
            .retain(|_, lid| keep_local_ids.contains(lid));
        let cap = self.node_to_local.capacity();
        let len = self.node_to_local.len();
        if cap > 256 && len.saturating_mul(4) <= cap {
            self.node_to_local.shrink_to(len.saturating_mul(2).max(64));
        }
    }

    /// Number of active node-to-local mappings held.
    pub fn len(&self) -> usize {
        self.node_to_local.len()
    }

    /// Whether the mapping table is empty.
    pub fn is_empty(&self) -> bool {
        self.node_to_local.is_empty()
    }

    /// Approximate heap bytes retained by the table.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn approx_bytes(&self) -> usize {
        self.node_to_local
            .capacity()
            .saturating_mul(std::mem::size_of::<(StableKey, u32)>() + 4)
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
    #[doc(hidden)] pub policy: PrivacyPolicy,
    ids: CaptureIdTable,
    #[doc(hidden)] pub intervals: VecDeque<FrameIntervalSample>,
    next_interval_frame: u64,
    #[doc(hidden)] pub observed_intervals: u64,
    #[doc(hidden)] pub dropped_intervals: u64,
    #[doc(hidden)] pub perf: VecDeque<PerfObservation>,
    #[doc(hidden)] pub observed_perf: u64,
    #[doc(hidden)] pub dropped_perf: u64,
    #[doc(hidden)] pub events: VecDeque<ObservedEvent>,
    #[doc(hidden)] pub observed_events: u64,
    #[doc(hidden)] pub dropped_events: u64,
    last_semantic: Option<SemanticSnapshot>,
    #[doc(hidden)] pub deltas: VecDeque<SemanticDelta>,
    #[doc(hidden)] pub observed_deltas: u64,
    #[doc(hidden)] pub dropped_deltas: u64,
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
            intervals: VecDeque::new(),
            next_interval_frame: 1,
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

    /// Records one observed frame interval (ms, quantized to 0.01 ms) using a monotonic frame index.
    pub fn record_frame_interval_ms(&mut self, ms: f32) {
        let idx = self.next_interval_frame;
        self.next_interval_frame = self.next_interval_frame.saturating_add(1);
        self.record_frame_interval_at(idx, ms);
    }

    /// Records one observed frame interval (ms) anchored to an explicit observed `frame_index`.
    pub fn record_frame_interval_at(&mut self, frame_index: u64, ms: f32) {
        if !ms.is_finite() || ms < 0.0 {
            return;
        }
        self.next_interval_frame = self.next_interval_frame.max(frame_index.saturating_add(1));
        self.observed_intervals = self.observed_intervals.saturating_add(1);
        if self.max_intervals == 0 {
            self.dropped_intervals = self.dropped_intervals.saturating_add(1);
            return;
        }
        if self.intervals.len() >= self.max_intervals {
            self.intervals.pop_front();
            self.dropped_intervals = self.dropped_intervals.saturating_add(1);
        }
        let q = (ms * 100.0).round() / 100.0;
        self.intervals.push_back(FrameIntervalSample {
            frame_index,
            dt_ms: q,
        });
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
            _ => return,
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
    #[doc(hidden)] pub fn record_semantic_core(&mut self, rt: &RuntimeCore) {
        // `snapshot_semantic_core` anchors `revision` to `rt.commit.commits`, and `CaptureRecorder`
        // only appends a delta when `revision` advances (`policy` is fixed in `Self::new`, and
        // `prepare_runecap_core` takes a fresh snapshot at export time). Skip building a full
        // snapshot when no commit landed since the last recorded one; keeping `last_semantic` also
        // preserves any intermediate same-commit field changes in the next commit's delta.
        if self
            .last_semantic
            .as_ref()
            .is_some_and(|prev| prev.revision == rt.commit.commits)
        {
            return;
        }
        let (snap, _id_map, unmarked, secure_nodes) =
            snapshot_semantic_core(rt, &mut self.ids, &self.policy);
        self.omitted.unmarked_keys = self.omitted.unmarked_keys.max(unmarked);
        self.omitted.secure_nodes = self.omitted.secure_nodes.max(secure_nodes);
        let mut evicted_removed = false;
        if let Some(prev) = &self.last_semantic {
            let delta = diff_semantic_snapshots(prev, &snap);
            if !delta.added.is_empty() || !delta.updated.is_empty() || !delta.removed.is_empty() {
                self.observed_deltas = self.observed_deltas.saturating_add(1);
                if self.max_deltas == 0 {
                    self.dropped_deltas = self.dropped_deltas.saturating_add(1);
                    evicted_removed = !delta.removed.is_empty();
                } else {
                    if self.deltas.len() >= self.max_deltas {
                        evicted_removed = self
                            .deltas
                            .pop_front()
                            .is_some_and(|old| !old.removed.is_empty());
                        self.dropped_deltas = self.dropped_deltas.saturating_add(1);
                    }
                    self.deltas.push_back(delta);
                }
            }
        }
        self.last_semantic = Some(snap);
        // Every interned ID remains referenced by `last_semantic` or a retained delta until a
        // dropped/evicted delta contains removals.
        if evicted_removed {
            self.prune_ids();
        }
    }

    fn prune_ids(&mut self) {
        let mut keep = HashSet::default();
        if let Some(s) = &self.last_semantic {
            keep.reserve(s.nodes.len());
            for n in &s.nodes {
                keep.insert(n.id);
            }
        }
        for d in &self.deltas {
            for n in &d.added {
                keep.insert(n.id);
            }
            for u in &d.updated {
                keep.insert(u.node.id);
            }
            for &id in &d.removed {
                keep.insert(id);
            }
        }
        self.ids.retain_ids(&keep);
    }

    /// Returns a read-only view of the unified capture-local ID table.
    pub fn id_table(&self) -> &CaptureIdTable {
        &self.ids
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

/// Strips any key names that were only permitted under `recorded` and are disallowed under `target`.
#[doc(hidden)] pub fn sanitize_delta_for_policy(
    delta: &SemanticDelta,
    recorded: &PrivacyPolicy,
    target: &PrivacyPolicy,
) -> SemanticDelta {
    let mut out = delta.clone();
    if let PrivacyPolicy::Allowlist { keys } = recorded
        && !keys.is_empty()
    {
        let strip = |node: &mut SemanticNode| {
            if let Some(name) = node.static_name.as_deref()
                && keys.iter().any(|k| k == name)
                && !target.allows_key(name)
            {
                node.static_name = None;
            }
        };
        for n in &mut out.added {
            strip(n);
        }
        for u in &mut out.updated {
            strip(&mut u.node);
        }
    }
    out
}

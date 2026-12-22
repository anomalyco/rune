//! Privacy-safe snapshot and capture assembly from already-materialized runtime observations.

use std::collections::BTreeMap;

use rune_motion::NodeId;

use crate::rewind::clip::Clip;
use crate::rewind::tape::{StableKey, Tape, quantize};
use crate::runtime::{HashMap, HashSet, Runtime, RuntimeCore};

use super::encode::encode_runecap;
use super::recorder::{CaptureIdTable, CaptureRecorder, sanitize_delta_for_policy};
use super::{
    CaptureError, CaptureIdentity, CaptureOptions, CoverageReport, FrameIntervalSample,
    MAX_CAPTURE_ELEMENTS, MAX_FRAME_INTERVALS, MAX_SEMANTIC_DELTAS, MAX_UNSUPPORTED_FEATURES,
    ObservedSurfaceCounts, OmittedInputs, PrivacyPolicy, PrivacyReport, RUNECAP_VERSION, Runecap,
    SemanticDelta, SemanticFlags, SemanticNode, SemanticSnapshot, TimelineDelta, TimelineElement,
    TimelineFrame, TruncationReason, TruncationReport, UnsupportedFeature,
};

/// Builds a privacy-safe allowlisted [`SemanticSnapshot`] from already-materialized runtime state.
#[doc(hidden)] pub fn snapshot_semantic_core(
    rt: &RuntimeCore,
    ids: &mut CaptureIdTable,
    policy: &PrivacyPolicy,
) -> (SemanticSnapshot, Vec<(u32, NodeId)>, u64, u64) {
    let mut path_to_node: HashMap<&str, (usize, NodeId)> = HashMap::default();
    path_to_node.reserve(rt.tree.live_len());
    let mut has_dup_paths = false;
    for (idx, node) in rt.tree.walk_nodes() {
        has_dup_paths |= path_to_node.insert(node.path.as_str(), (idx, node.id)).is_some();
    }

    let elements = rt.elements();
    let mut index_to_local: Vec<u32> = Vec::with_capacity(elements.len());
    let mut local_to_node: Vec<(u32, NodeId)> = Vec::with_capacity(elements.len());
    let mut synth_counter = 0u64;

    for e in &elements {
        let local_id = if let Some(&(_node_idx, node_id)) = path_to_node.get(e.path.as_str()) {
            let lid = ids.intern_key(StableKey::for_path(e.path.as_str(), node_id.0));
            local_to_node.push((lid, node_id));
            lid
        } else {
            synth_counter = synth_counter.saturating_add(1);
            ids.intern_key(StableKey::synthetic(synth_counter))
        };
        index_to_local.push(local_id);
    }

    let mut nodes = Vec::with_capacity(elements.len());
    let mut unmarked_keys = 0u64;
    let mut secure_nodes = 0u64;
    for (idx, e) in elements.iter().enumerate() {
        // When live node paths are unique, `find_path` inside `element_is_secure` resolves to the
        // same slot `ni`. Only consult `element_is_secure` when the path is absent (synthetic
        // entries such as `#link-` / `#mark-`) or when duplicate paths exist (where `path_to_node`
        // keeps the last slot while `find_path` returns the first).
        let secure = match path_to_node.get(e.path.as_str()) {
            Some(&(ni, _)) => {
                rt.tree.node_is_secure(ni)
                    || (has_dup_paths && rt.tree.element_is_secure(&e.path))
            }
            None => rt.tree.element_is_secure(&e.path),
        };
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

fn collect_unsupported_features<'a>(
    rt: &RuntimeCore,
    ids: &CaptureIdTable,
    extra: &'a [String],
) -> Vec<UnsupportedFeature> {
    let mut counts: BTreeMap<&'a str, (u32, Option<u32>)> = BTreeMap::new();
    let mut bump = |feature: &'a str, capture_id: Option<u32>| {
        let entry = counts.entry(feature).or_insert((0, None));
        entry.0 = entry.0.saturating_add(1);
        if entry.1.is_none() {
            entry.1 = capture_id;
        }
    };

    for (_, n) in rt.tree.walk_nodes() {
        let cid = ids.get_key(StableKey::for_path(n.path.as_str(), n.id.0));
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
        #[cfg(feature = "media")]
        if let Some((surf, _)) = &n.vis.surface {
            if let Some(video) =
                surf.downcast_ref::<crate::NativeSurface>().and_then(crate::NativeSurface::video)
            {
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
            feature: feature.to_owned(),
            count,
            sample_capture_id,
        })
        .collect()
}

/// Snapshots an in-memory, privacy-filtered [`Runecap`] from already-materialized
/// [`Runtime<S>`] state without running JSON encoding, BLAKE3 hashing, or byte-budget trimming.
///
/// All [`PrivacyPolicy`] filtering runs synchronously here so no raw text, labels, tooltips,
/// descriptions, dynamic keys, element paths, secure names, or pre-routing IME/key events enter
/// the returned `Send + 'static` [`Runecap`]. Callers in a UI frame hook (such as
/// [`crate::App::on_frame_drawn`]) can move the returned [`Runecap`] to a worker thread and call
/// [`encode_runecap`] off the UI thread.
pub fn prepare_from_runtime<S: 'static>(
    rt: &Runtime<S>,
    recorder: Option<&CaptureRecorder>,
    presented_frame: u64,
    opts: &CaptureOptions,
) -> Runecap {
    let clip = rt.rewind().map(crate::rewind::Rewind::snapshot_clip);
    prepare_runecap_core(
        rt.core(),
        clip.as_ref(),
        recorder,
        recorder.map(CaptureRecorder::id_table),
        None,
        None,
        presented_frame,
        opts,
    )
}

/// Freezes and encodes a bounded, privacy-safe `.runecap` directly from a [`Runtime<S>`].
///
/// Equivalent to [`prepare_from_runtime`] followed by [`encode_runecap`]. Prefer calling
/// [`prepare_from_runtime`] on the UI thread and [`encode_runecap`] on a worker thread when
/// capturing from a live frame loop.
pub fn freeze_from_runtime<S: 'static>(
    rt: &Runtime<S>,
    recorder: Option<&CaptureRecorder>,
    presented_frame: u64,
    opts: &CaptureOptions,
) -> Result<(Runecap, Vec<u8>), CaptureError> {
    let mut cap = prepare_from_runtime(rt, recorder, presented_frame, opts);
    let bytes = encode_runecap(&mut cap, opts.max_bytes)?;
    Ok((cap, bytes))
}

/// Captures an in-memory [`Runecap`] from already-materialized [`RuntimeCore`] state without
/// performing JSON encoding, BLAKE3 hashing, byte-budget trimming, or disk I/O (safe to call on
/// the UI thread before handing the `Runecap` to a background encoder thread).
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn prepare_runecap_core(
    rt: &RuntimeCore,
    clip: Option<&Clip>,
    recorder: Option<&CaptureRecorder>,
    seed_ids: Option<&CaptureIdTable>,
    extra_deltas: Option<&[SemanticDelta]>,
    surface_counts: Option<ObservedSurfaceCounts>,
    presented_frame: u64,
    opts: &CaptureOptions,
) -> Runecap {
    // One unified CaptureIdTable across semantic snapshot, semantic deltas, timeline, and features.
    let mut ids = seed_ids.cloned().unwrap_or_default();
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
    let mut derived_observed_iv = 0u64;
    let mut derived_dropped_iv = 0u64;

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

        let mut secure_local_ids: HashSet<u32> = HashSet::default();
        for n in &semantic.nodes {
            if n.flags.secure {
                secure_local_ids.insert(n.id);
            }
        }
        let mut secure_keys: HashSet<StableKey> = HashSet::default();
        for (ni, n) in rt.tree.walk_nodes() {
            if rt.tree.node_is_secure(ni) {
                secure_keys.insert(StableKey::for_path(n.path.as_str(), n.id.0));
            }
        }
        let el_total = clip.names.len();
        observed_elements = el_total as u64;
        let el_cap = el_total.min(MAX_CAPTURE_ELEMENTS as usize);
        let mut initial_by_id: Vec<Option<[i32; 5]>> = vec![None; el_cap];
        for &(cid, q) in clip.initial_quantized() {
            if let Some(slot) = initial_by_id.get_mut(cid as usize) {
                *slot = Some(q);
            }
        }
        timeline_elements.reserve(el_cap);
        let mut clip_id_to_local: Vec<u32> = Vec::with_capacity(el_cap);
        for (raw_id, initial_q) in initial_by_id.into_iter().enumerate() {
            let cid = raw_id as u32;
            let stable_key = clip.stable_key(cid);
            let local_id = match stable_key {
                Some(key) => ids.intern_key(key),
                None => ids.intern_key(StableKey::synthetic((1u64 << 61) | u64::from(cid))),
            };
            let is_secure = secure_local_ids.contains(&local_id)
                || stable_key.is_some_and(|key| secure_keys.contains(&key));
            let raw_name = clip.name(cid);
            let is_static = clip.is_static_name(cid);
            let (static_name, suppressed) = if raw_name.is_empty() {
                (None, false)
            } else if is_secure {
                (None, true)
            } else if is_static || opts.privacy.allows_key(raw_name) {
                (Some(raw_name.to_owned()), false)
            } else {
                (None, true)
            };
            if suppressed {
                omitted.unmarked_keys = omitted.unmarked_keys.saturating_add(1);
            }
            clip_id_to_local.push(local_id);
            timeline_elements.push(TimelineElement {
                id: local_id,
                static_name,
                initial_q,
            });
        }
        if el_total > el_cap {
            truncation_reasons.push(TruncationReason::TimelineBudget);
        }

        timeline_frames.reserve(clip.len());
        for k in 0..clip.len() {
            let rel_ms = ((clip.time(k) * 1000.0) * 100.0).round() / 100.0;
            let jumps = clip.frame_jumps(k);
            let mut deltas = Vec::new();
            Tape::decode(clip.frame_words(k), |raw_id, mask, values| {
                if let Some(&local_id) = clip_id_to_local.get(raw_id as usize) {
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

        if recorder.is_none_or(|r| r.intervals.is_empty()) {
            let raw = clip.raw_times();
            derived_intervals.reserve(raw.len().saturating_sub(1));
            for (k, pair) in raw.windows(2).enumerate() {
                let dt_ms = (pair[1] - pair[0]) * 1000.0;
                if dt_ms.is_finite() && dt_ms >= 0.0 {
                    derived_intervals.push(FrameIntervalSample {
                        frame_index: dropped_oldest_frames.saturating_add(k as u64 + 1),
                        dt_ms: ((dt_ms as f32) * 100.0).round() / 100.0,
                    });
                }
            }
            derived_observed_iv = derived_intervals.len() as u64;
            if derived_intervals.len() > MAX_FRAME_INTERVALS {
                let drop_n = derived_intervals.len() - MAX_FRAME_INTERVALS;
                derived_intervals.drain(..drop_n);
                derived_dropped_iv = drop_n as u64;
            }
        }
    }

    let (frame_intervals, observed_intervals, dropped_intervals) = match recorder {
        Some(r) if !r.intervals.is_empty() => (
            r.intervals.iter().copied().collect(),
            r.observed_intervals,
            r.dropped_intervals,
        ),
        _ => (derived_intervals, derived_observed_iv, derived_dropped_iv),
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
        let sanitized: Vec<SemanticDelta> = r
            .deltas
            .iter()
            .map(|d| sanitize_delta_for_policy(d, &r.policy, &opts.privacy))
            .collect();
        (sanitized, r.observed_deltas, r.dropped_deltas)
    } else {
        (Vec::new(), 0, 0)
    };

    let mut unsupported_features = collect_unsupported_features(rt, &ids, &opts.extra_unsupported);
    let mut fallback_count = 0u32;
    let mut fallback_sample_id = None;
    for n in &semantic.nodes {
        if n.flags.material_fallback {
            fallback_count += 1;
            fallback_sample_id.get_or_insert(n.id);
        }
    }
    if fallback_count > 0
        && !unsupported_features
            .iter()
            .any(|u| u.feature == "system_material_fallback")
    {
        unsupported_features.push(UnsupportedFeature {
            feature: "system_material_fallback".into(),
            count: fallback_count,
            sample_capture_id: fallback_sample_id,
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

    let is_strict = opts.privacy.is_strict();
    // Always omit window_label in strict mode so dynamic window keys never leak.
    let window_label = if is_strict {
        None
    } else {
        opts.window_label.clone()
    };

    let truncated = !truncation_reasons.is_empty();
    let observed_semantic_nodes = semantic.nodes.len() as u64;
    Runecap {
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
            window_label,
            build_id: opts.build_id.clone(),
        },
        privacy: PrivacyReport {
            mode: opts.privacy.mode_str().into(),
            raw_text_excluded: true,
            dynamic_keys_excluded: is_strict,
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
            retained_intervals: frame_intervals.len() as u32,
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
        frame_intervals,
        surface_counts,
        perf_observations,
        observed_events,
        unsupported_features,
    }
}

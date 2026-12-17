//! Section-level zero-DOM JSON parsers for `.runecap` v1 metadata and semantic blocks.

use super::invalid;
use super::scan::{JsonCursor, req, set_once};
use super::super::{
    CaptureIdentity, CoverageReport, MAX_SEMANTIC_NODES, ObservedSurfaceCounts, OmittedInputs,
    PerfObservation, PrivacyReport, SemanticDelta, SemanticFlags, SemanticNode, SemanticNodeUpdate,
    SemanticSnapshot, TruncationReason, TruncationReport, UnsupportedFeature,
};

#[doc(hidden)] pub fn parse_i32_array<const N: usize>(
    cur: &mut JsonCursor<'_>,
    ctx: &str,
) -> Result<[i32; N], String> {
    let mut out = [0i32; N];
    let n = cur.parse_array_bounded(ctx, N, |c, i| {
        out[i] = c.parse_i32()?;
        Ok(())
    })?;
    if n != N {
        return Err(invalid(format_args!("{ctx} expected {N} integers, got {n}")));
    }
    Ok(out)
}

fn parse_opt_u32(cur: &mut JsonCursor<'_>) -> Result<Option<u32>, String> {
    if cur.parse_null()? {
        Ok(None)
    } else {
        Ok(Some(cur.parse_u32()?))
    }
}

fn parse_opt_bool(cur: &mut JsonCursor<'_>) -> Result<Option<bool>, String> {
    if cur.parse_null()? {
        Ok(None)
    } else {
        Ok(Some(cur.parse_bool()?))
    }
}

fn parse_opt_f32(cur: &mut JsonCursor<'_>) -> Result<Option<f32>, String> {
    if cur.parse_null()? {
        Ok(None)
    } else {
        Ok(Some(cur.parse_f32()?))
    }
}

fn parse_semantic_flags(cur: &mut JsonCursor<'_>) -> Result<SemanticFlags, String> {
    let mut bits: Option<u32> = None;
    let mut expanded: Option<Option<bool>> = None;
    let mut level: Option<Option<u32>> = None;

    cur.parse_object("semanticNode.f", |c, key| match key {
        "b" => set_once(&mut bits, c.parse_u32()?, "semanticNode.f.b"),
        "exp" => set_once(&mut expanded, parse_opt_bool(c)?, "semanticNode.f.exp"),
        "lvl" => set_once(&mut level, parse_opt_u32(c)?, "semanticNode.f.lvl"),
        _ => c.skip_value(),
    })?;

    let bits = req(bits, "semanticNode.f.b")?;
    Ok(SemanticFlags {
        focusable: bits & (1 << 0) != 0,
        focused: bits & (1 << 1) != 0,
        focus_visible: bits & (1 << 2) != 0,
        inert: bits & (1 << 3) != 0,
        exiting: bits & (1 << 4) != 0,
        moving: bits & (1 << 5) != 0,
        clips: bits & (1 << 6) != 0,
        scrolling: bits & (1 << 7) != 0,
        item_selected: bits & (1 << 8) != 0,
        busy: bits & (1 << 9) != 0,
        secure: bits & (1 << 10) != 0,
        scroll_axes: [bits & (1 << 11) != 0, bits & (1 << 12) != 0],
        material_fallback: bits & (1 << 13) != 0,
        has_blur: bits & (1 << 14) != 0,
        has_backdrop_blur: bits & (1 << 15) != 0,
        expanded: expanded.flatten(),
        level: level.flatten(),
    })
}

fn parse_semantic_node(cur: &mut JsonCursor<'_>) -> Result<SemanticNode, String> {
    let mut id: Option<u32> = None;
    let mut parent: Option<Option<u32>> = None;
    let mut role: Option<String> = None;
    let mut static_name: Option<Option<String>> = None;
    let mut rect_q: Option<[i32; 4]> = None;
    let mut opacity_q: Option<i32> = None;
    let mut flags: Option<SemanticFlags> = None;

    cur.parse_object("semanticNode", |c, key| match key {
        "id" => set_once(&mut id, c.parse_u32()?, "semanticNode.id"),
        "p" => set_once(&mut parent, parse_opt_u32(c)?, "semanticNode.p"),
        "role" => set_once(&mut role, c.parse_string()?, "semanticNode.role"),
        "name" => set_once(&mut static_name, c.parse_opt_string()?, "semanticNode.name"),
        "r" => set_once(
            &mut rect_q,
            parse_i32_array::<4>(c, "semanticNode.r")?,
            "semanticNode.r",
        ),
        "o" => set_once(&mut opacity_q, c.parse_i32()?, "semanticNode.o"),
        "f" => set_once(&mut flags, parse_semantic_flags(c)?, "semanticNode.f"),
        _ => c.skip_value(),
    })?;

    Ok(SemanticNode {
        id: req(id, "semanticNode.id")?,
        parent: parent.flatten(),
        role: req(role, "semanticNode.role")?,
        static_name: static_name.flatten(),
        rect_q: req(rect_q, "semanticNode.r")?,
        opacity_q: req(opacity_q, "semanticNode.o")?,
        flags: req(flags, "semanticNode.f")?,
    })
}

#[doc(hidden)] pub fn parse_semantic_snapshot(cur: &mut JsonCursor<'_>) -> Result<SemanticSnapshot, String> {
    let mut revision: Option<u64> = None;
    let mut nodes: Option<Vec<SemanticNode>> = None;

    cur.parse_object("semantic", |c, key| match key {
        "revision" => set_once(&mut revision, c.parse_u64()?, "semantic.revision"),
        "nodes" => {
            let mut list = Vec::new();
            c.parse_array_bounded("semantic.nodes", MAX_SEMANTIC_NODES as usize, |ac, _| {
                list.push(parse_semantic_node(ac)?);
                Ok(())
            })?;
            set_once(&mut nodes, list, "semantic.nodes")
        }
        _ => c.skip_value(),
    })?;

    Ok(SemanticSnapshot {
        revision: req(revision, "semantic.revision")?,
        nodes: req(nodes, "semantic.nodes")?,
    })
}

fn parse_semantic_node_update(cur: &mut JsonCursor<'_>) -> Result<SemanticNodeUpdate, String> {
    let mut node: Option<SemanticNode> = None;
    let mut changed_fields: Option<Vec<String>> = None;

    cur.parse_object("delta.updated[]", |c, key| match key {
        "node" => set_once(&mut node, parse_semantic_node(c)?, "updated.node"),
        "changedFields" => {
            let mut fields = Vec::new();
            c.parse_array_bounded("updated.changedFields", 16, |ac, _| {
                fields.push(ac.parse_string()?);
                Ok(())
            })?;
            set_once(&mut changed_fields, fields, "updated.changedFields")
        }
        _ => c.skip_value(),
    })?;

    Ok(SemanticNodeUpdate {
        node: req(node, "updated.node")?,
        changed_fields: req(changed_fields, "updated.changedFields")?,
    })
}

#[doc(hidden)] pub fn parse_semantic_delta(cur: &mut JsonCursor<'_>) -> Result<SemanticDelta, String> {
    let mut base_revision: Option<u64> = None;
    let mut revision: Option<u64> = None;
    let mut added: Option<Vec<SemanticNode>> = None;
    let mut updated: Option<Vec<SemanticNodeUpdate>> = None;
    let mut removed: Option<Vec<u32>> = None;

    cur.parse_object("semanticDelta", |c, key| match key {
        "baseRevision" => set_once(&mut base_revision, c.parse_u64()?, "semanticDelta.baseRevision"),
        "revision" => set_once(&mut revision, c.parse_u64()?, "semanticDelta.revision"),
        "added" => {
            let mut list = Vec::new();
            c.parse_array_bounded("delta.added", MAX_SEMANTIC_NODES as usize, |ac, _| {
                list.push(parse_semantic_node(ac)?);
                Ok(())
            })?;
            set_once(&mut added, list, "delta.added")
        }
        "updated" => {
            let mut list = Vec::new();
            c.parse_array_bounded("delta.updated", MAX_SEMANTIC_NODES as usize, |ac, _| {
                list.push(parse_semantic_node_update(ac)?);
                Ok(())
            })?;
            set_once(&mut updated, list, "delta.updated")
        }
        "removed" => {
            let mut list = Vec::new();
            c.parse_array_bounded("delta.removed", MAX_SEMANTIC_NODES as usize, |ac, _| {
                list.push(ac.parse_u32()?);
                Ok(())
            })?;
            set_once(&mut removed, list, "delta.removed")
        }
        _ => c.skip_value(),
    })?;

    Ok(SemanticDelta {
        base_revision: req(base_revision, "semanticDelta.baseRevision")?,
        revision: req(revision, "semanticDelta.revision")?,
        added: req(added, "delta.added")?,
        updated: req(updated, "delta.updated")?,
        removed: req(removed, "delta.removed")?,
    })
}

#[doc(hidden)] pub fn parse_identity(cur: &mut JsonCursor<'_>) -> Result<CaptureIdentity, String> {
    let mut rune_version: Option<String> = None;
    let mut target_os: Option<String> = None;
    let mut target_arch: Option<String> = None;
    let mut viewport_pt: Option<[f32; 2]> = None;
    let mut device_scale: Option<f32> = None;
    let mut dark_system: Option<bool> = None;
    let mut reduced_motion: Option<bool> = None;
    let mut commit_revision: Option<u64> = None;
    let mut presented_frame: Option<u64> = None;
    let mut window_label: Option<Option<String>> = None;
    let mut build_id: Option<Option<String>> = None;

    cur.parse_object("identity", |c, key| match key {
        "runeVersion" => set_once(&mut rune_version, c.parse_string()?, "identity.runeVersion"),
        "targetOs" => set_once(&mut target_os, c.parse_string()?, "identity.targetOs"),
        "targetArch" => set_once(&mut target_arch, c.parse_string()?, "identity.targetArch"),
        "viewportPt" => {
            let mut vp = [0.0f32; 2];
            let n = c.parse_array_bounded("identity.viewportPt", 2, |ac, i| {
                vp[i] = ac.parse_f32()?;
                Ok(())
            })?;
            if n != 2 {
                return Err("viewportPt must have 2 elements".to_owned());
            }
            set_once(&mut viewport_pt, vp, "identity.viewportPt")
        }
        "deviceScale" => set_once(&mut device_scale, c.parse_f32()?, "identity.deviceScale"),
        "darkSystem" => set_once(&mut dark_system, c.parse_bool()?, "identity.darkSystem"),
        "reducedMotion" => set_once(&mut reduced_motion, c.parse_bool()?, "identity.reducedMotion"),
        "commitRevision" => set_once(&mut commit_revision, c.parse_u64()?, "identity.commitRevision"),
        "presentedFrame" => set_once(&mut presented_frame, c.parse_u64()?, "identity.presentedFrame"),
        "windowLabel" => set_once(&mut window_label, c.parse_opt_string()?, "identity.windowLabel"),
        "buildId" => set_once(&mut build_id, c.parse_opt_string()?, "identity.buildId"),
        _ => c.skip_value(),
    })?;

    Ok(CaptureIdentity {
        rune_version: req(rune_version, "identity.runeVersion")?,
        target_os: req(target_os, "identity.targetOs")?,
        target_arch: req(target_arch, "identity.targetArch")?,
        viewport_pt: req(viewport_pt, "identity.viewportPt")?,
        device_scale: req(device_scale, "identity.deviceScale")?,
        dark_system: req(dark_system, "identity.darkSystem")?,
        reduced_motion: req(reduced_motion, "identity.reducedMotion")?,
        commit_revision: req(commit_revision, "identity.commitRevision")?,
        presented_frame: req(presented_frame, "identity.presentedFrame")?,
        window_label: window_label.flatten(),
        build_id: build_id.flatten(),
    })
}

fn parse_omitted(cur: &mut JsonCursor<'_>) -> Result<OmittedInputs, String> {
    let mut ime_text_events: Option<u64> = None;
    let mut key_events: Option<u64> = None;
    let mut secure_events: Option<u64> = None;
    let mut unmarked_keys: Option<u64> = None;
    let mut secure_nodes: Option<u64> = None;
    let mut external_payloads: Option<u64> = None;

    cur.parse_object("privacy.omitted", |c, key| match key {
        "imeTextEvents" => set_once(&mut ime_text_events, c.parse_u64()?, "imeTextEvents"),
        "keyEvents" => set_once(&mut key_events, c.parse_u64()?, "keyEvents"),
        "secureEvents" => set_once(&mut secure_events, c.parse_u64()?, "secureEvents"),
        "unmarkedKeys" => set_once(&mut unmarked_keys, c.parse_u64()?, "unmarkedKeys"),
        "secureNodes" => set_once(&mut secure_nodes, c.parse_u64()?, "secureNodes"),
        "externalPayloads" => set_once(&mut external_payloads, c.parse_u64()?, "externalPayloads"),
        _ => c.skip_value(),
    })?;

    Ok(OmittedInputs {
        ime_text_events: req(ime_text_events, "privacy.omitted.imeTextEvents")?,
        key_events: req(key_events, "privacy.omitted.keyEvents")?,
        secure_events: req(secure_events, "privacy.omitted.secureEvents")?,
        unmarked_keys: req(unmarked_keys, "privacy.omitted.unmarkedKeys")?,
        secure_nodes: req(secure_nodes, "privacy.omitted.secureNodes")?,
        external_payloads: req(external_payloads, "privacy.omitted.externalPayloads")?,
    })
}

#[doc(hidden)] pub fn parse_privacy(cur: &mut JsonCursor<'_>) -> Result<PrivacyReport, String> {
    let mut mode: Option<String> = None;
    let mut raw_text_excluded: Option<bool> = None;
    let mut dynamic_keys_excluded: Option<bool> = None;
    let mut secure_input_excluded: Option<bool> = None;
    let mut ime_text_events_excluded: Option<bool> = None;
    let mut external_effects_excluded: Option<bool> = None;
    let mut omitted: Option<OmittedInputs> = None;

    cur.parse_object("privacy", |c, key| match key {
        "mode" => set_once(&mut mode, c.parse_string()?, "privacy.mode"),
        "rawTextExcluded" => set_once(&mut raw_text_excluded, c.parse_bool()?, "rawTextExcluded"),
        "dynamicKeysExcluded" => set_once(&mut dynamic_keys_excluded, c.parse_bool()?, "dynamicKeysExcluded"),
        "secureInputExcluded" => set_once(&mut secure_input_excluded, c.parse_bool()?, "secureInputExcluded"),
        "imeTextEventsExcluded" => set_once(&mut ime_text_events_excluded, c.parse_bool()?, "imeTextEventsExcluded"),
        "externalEffectsExcluded" => set_once(&mut external_effects_excluded, c.parse_bool()?, "externalEffectsExcluded"),
        "omitted" => set_once(&mut omitted, parse_omitted(c)?, "privacy.omitted"),
        _ => c.skip_value(),
    })?;

    Ok(PrivacyReport {
        mode: req(mode, "privacy.mode")?,
        raw_text_excluded: req(raw_text_excluded, "privacy.rawTextExcluded")?,
        dynamic_keys_excluded: req(dynamic_keys_excluded, "privacy.dynamicKeysExcluded")?,
        secure_input_excluded: req(secure_input_excluded, "privacy.secureInputExcluded")?,
        ime_text_events_excluded: req(ime_text_events_excluded, "privacy.imeTextEventsExcluded")?,
        external_effects_excluded: req(external_effects_excluded, "privacy.externalEffectsExcluded")?,
        omitted: req(omitted, "privacy.omitted")?,
    })
}

#[doc(hidden)] pub fn parse_coverage(cur: &mut JsonCursor<'_>) -> Result<CoverageReport, String> {
    let mut observed_frames: Option<u64> = None;
    let mut retained_frames: Option<u32> = None;
    let mut dropped_oldest_frames: Option<u64> = None;
    let mut observed_window_secs: Option<f64> = None;
    let mut retained_window_secs: Option<f64> = None;
    let mut observed_elements: Option<u64> = None;
    let mut retained_elements: Option<u32> = None;
    let mut observed_semantic_nodes: Option<u64> = None;
    let mut retained_semantic_nodes: Option<u32> = None;
    let mut dropped_semantic_nodes: Option<u64> = None;
    let mut observed_semantic_deltas: Option<u64> = None;
    let mut retained_semantic_deltas: Option<u32> = None;
    let mut dropped_semantic_deltas: Option<u64> = None;
    let mut observed_intervals: Option<u64> = None;
    let mut retained_intervals: Option<u32> = None;
    let mut dropped_intervals: Option<u64> = None;
    let mut observed_perf_observations: Option<u64> = None;
    let mut retained_perf_observations: Option<u32> = None;
    let mut dropped_perf_observations: Option<u64> = None;
    let mut observed_events: Option<u64> = None;
    let mut retained_events: Option<u32> = None;
    let mut dropped_events: Option<u64> = None;

    cur.parse_object("coverage", |c, key| match key {
        "observedFrames" => set_once(&mut observed_frames, c.parse_u64()?, "observedFrames"),
        "retainedFrames" => set_once(&mut retained_frames, c.parse_u32()?, "retainedFrames"),
        "droppedOldestFrames" => set_once(&mut dropped_oldest_frames, c.parse_u64()?, "droppedOldestFrames"),
        "observedWindowSecs" => set_once(&mut observed_window_secs, c.parse_f64()?, "observedWindowSecs"),
        "retainedWindowSecs" => set_once(&mut retained_window_secs, c.parse_f64()?, "retainedWindowSecs"),
        "observedElements" => set_once(&mut observed_elements, c.parse_u64()?, "observedElements"),
        "retainedElements" => set_once(&mut retained_elements, c.parse_u32()?, "retainedElements"),
        "observedSemanticNodes" => set_once(&mut observed_semantic_nodes, c.parse_u64()?, "observedSemanticNodes"),
        "retainedSemanticNodes" => set_once(&mut retained_semantic_nodes, c.parse_u32()?, "retainedSemanticNodes"),
        "droppedSemanticNodes" => set_once(&mut dropped_semantic_nodes, c.parse_u64()?, "droppedSemanticNodes"),
        "observedSemanticDeltas" => set_once(&mut observed_semantic_deltas, c.parse_u64()?, "observedSemanticDeltas"),
        "retainedSemanticDeltas" => set_once(&mut retained_semantic_deltas, c.parse_u32()?, "retainedSemanticDeltas"),
        "droppedSemanticDeltas" => set_once(&mut dropped_semantic_deltas, c.parse_u64()?, "droppedSemanticDeltas"),
        "observedIntervals" => set_once(&mut observed_intervals, c.parse_u64()?, "observedIntervals"),
        "retainedIntervals" => set_once(&mut retained_intervals, c.parse_u32()?, "retainedIntervals"),
        "droppedIntervals" => set_once(&mut dropped_intervals, c.parse_u64()?, "droppedIntervals"),
        "observedPerfObservations" => set_once(&mut observed_perf_observations, c.parse_u64()?, "observedPerfObservations"),
        "retainedPerfObservations" => set_once(&mut retained_perf_observations, c.parse_u32()?, "retainedPerfObservations"),
        "droppedPerfObservations" => set_once(&mut dropped_perf_observations, c.parse_u64()?, "droppedPerfObservations"),
        "observedEvents" => set_once(&mut observed_events, c.parse_u64()?, "observedEvents"),
        "retainedEvents" => set_once(&mut retained_events, c.parse_u32()?, "retainedEvents"),
        "droppedEvents" => set_once(&mut dropped_events, c.parse_u64()?, "droppedEvents"),
        _ => c.skip_value(),
    })?;

    Ok(CoverageReport {
        observed_frames: req(observed_frames, "coverage.observedFrames")?,
        retained_frames: req(retained_frames, "coverage.retainedFrames")?,
        dropped_oldest_frames: req(dropped_oldest_frames, "coverage.droppedOldestFrames")?,
        observed_window_secs: req(observed_window_secs, "coverage.observedWindowSecs")?,
        retained_window_secs: req(retained_window_secs, "coverage.retainedWindowSecs")?,
        observed_elements: req(observed_elements, "coverage.observedElements")?,
        retained_elements: req(retained_elements, "coverage.retainedElements")?,
        observed_semantic_nodes: req(observed_semantic_nodes, "coverage.observedSemanticNodes")?,
        retained_semantic_nodes: req(retained_semantic_nodes, "coverage.retainedSemanticNodes")?,
        dropped_semantic_nodes: req(dropped_semantic_nodes, "coverage.droppedSemanticNodes")?,
        observed_semantic_deltas: req(observed_semantic_deltas, "coverage.observedSemanticDeltas")?,
        retained_semantic_deltas: req(retained_semantic_deltas, "coverage.retainedSemanticDeltas")?,
        dropped_semantic_deltas: req(dropped_semantic_deltas, "coverage.droppedSemanticDeltas")?,
        observed_intervals: req(observed_intervals, "coverage.observedIntervals")?,
        retained_intervals: req(retained_intervals, "coverage.retainedIntervals")?,
        dropped_intervals: req(dropped_intervals, "coverage.droppedIntervals")?,
        observed_perf_observations: req(observed_perf_observations, "coverage.observedPerfObservations")?,
        retained_perf_observations: req(retained_perf_observations, "coverage.retainedPerfObservations")?,
        dropped_perf_observations: req(dropped_perf_observations, "coverage.droppedPerfObservations")?,
        observed_events: req(observed_events, "coverage.observedEvents")?,
        retained_events: req(retained_events, "coverage.retainedEvents")?,
        dropped_events: req(dropped_events, "coverage.droppedEvents")?,
    })
}

#[doc(hidden)] pub fn parse_truncation(cur: &mut JsonCursor<'_>) -> Result<TruncationReport, String> {
    let mut truncated: Option<bool> = None;
    let mut byte_budget: Option<usize> = None;
    let mut encoded_bytes: Option<usize> = None;
    let mut reasons: Option<Vec<TruncationReason>> = None;

    cur.parse_object("truncation", |c, key| match key {
        "truncated" => set_once(&mut truncated, c.parse_bool()?, "truncation.truncated"),
        "byteBudget" => {
            let v = usize::try_from(c.parse_u64()?)
                .map_err(|_| "truncation.byteBudget overflows usize".to_owned())?;
            set_once(&mut byte_budget, v, "truncation.byteBudget")
        }
        "encodedBytes" => {
            let v = usize::try_from(c.parse_u64()?)
                .map_err(|_| "truncation.encodedBytes overflows usize".to_owned())?;
            set_once(&mut encoded_bytes, v, "truncation.encodedBytes")
        }
        "reasons" => {
            let mut list = Vec::new();
            c.parse_array_bounded("truncation.reasons", 16, |ac, _| {
                let code = ac.parse_str_cow()?;
                let r = TruncationReason::from_str_code(&code)
                    .ok_or_else(|| invalid(format_args!("unknown truncation reason {code:?}")))?;
                list.push(r);
                Ok(())
            })?;
            set_once(&mut reasons, list, "truncation.reasons")
        }
        _ => c.skip_value(),
    })?;

    Ok(TruncationReport {
        truncated: req(truncated, "truncation.truncated")?,
        byte_budget: req(byte_budget, "truncation.byteBudget")?,
        encoded_bytes: req(encoded_bytes, "truncation.encodedBytes")?,
        reasons: req(reasons, "truncation.reasons")?,
    })
}

#[doc(hidden)] pub fn parse_surface_counts(
    cur: &mut JsonCursor<'_>,
) -> Result<ObservedSurfaceCounts, String> {
    let mut redraws: Option<u64> = None;
    let mut unpaced: Option<u64> = None;
    let mut presents: Option<u64> = None;
    let mut skipped: Option<u64> = None;
    let mut occluded: Option<u64> = None;
    let mut timeouts: Option<u64> = None;
    let mut outdated: Option<u64> = None;
    let mut configures: Option<u64> = None;

    cur.parse_object("surfaceCounts", |c, key| match key {
        "redraws" => set_once(&mut redraws, c.parse_u64()?, "surfaceCounts.redraws"),
        "unpaced" => set_once(&mut unpaced, c.parse_u64()?, "surfaceCounts.unpaced"),
        "presents" => set_once(&mut presents, c.parse_u64()?, "surfaceCounts.presents"),
        "skipped" => set_once(&mut skipped, c.parse_u64()?, "surfaceCounts.skipped"),
        "occluded" => set_once(&mut occluded, c.parse_u64()?, "surfaceCounts.occluded"),
        "timeouts" => set_once(&mut timeouts, c.parse_u64()?, "surfaceCounts.timeouts"),
        "outdated" => set_once(&mut outdated, c.parse_u64()?, "surfaceCounts.outdated"),
        "configures" => set_once(&mut configures, c.parse_u64()?, "surfaceCounts.configures"),
        _ => c.skip_value(),
    })?;

    Ok(ObservedSurfaceCounts {
        redraws: req(redraws, "surfaceCounts.redraws")?,
        unpaced: req(unpaced, "surfaceCounts.unpaced")?,
        presents: req(presents, "surfaceCounts.presents")?,
        skipped: req(skipped, "surfaceCounts.skipped")?,
        occluded: req(occluded, "surfaceCounts.occluded")?,
        timeouts: req(timeouts, "surfaceCounts.timeouts")?,
        outdated: req(outdated, "surfaceCounts.outdated")?,
        configures: req(configures, "surfaceCounts.configures")?,
    })
}

#[doc(hidden)] pub fn parse_perf_observation(cur: &mut JsonCursor<'_>) -> Result<PerfObservation, String> {
    let mut frame_index: Option<u32> = None;
    let mut kind: Option<String> = None;
    let mut value_ms: Option<Option<f32>> = None;
    let mut detail_code: Option<String> = None;

    cur.parse_object("perfObservation", |c, key| match key {
        "f" => set_once(&mut frame_index, c.parse_u32()?, "perfObservation.f"),
        "k" => set_once(&mut kind, c.parse_string()?, "perfObservation.k"),
        "ms" => set_once(&mut value_ms, parse_opt_f32(c)?, "perfObservation.ms"),
        "d" => set_once(&mut detail_code, c.parse_string()?, "perfObservation.d"),
        _ => c.skip_value(),
    })?;

    Ok(PerfObservation {
        frame_index: req(frame_index, "perfObservation.f")?,
        kind: req(kind, "perfObservation.k")?,
        value_ms: value_ms.flatten(),
        detail_code: req(detail_code, "perfObservation.d")?,
    })
}

#[doc(hidden)] pub fn parse_unsupported_feature(
    cur: &mut JsonCursor<'_>,
) -> Result<UnsupportedFeature, String> {
    let mut feature: Option<String> = None;
    let mut count: Option<u32> = None;
    let mut sample_capture_id: Option<Option<u32>> = None;

    cur.parse_object("unsupportedFeature", |c, key| match key {
        "feature" => set_once(&mut feature, c.parse_string()?, "unsupportedFeature.feature"),
        "count" => set_once(&mut count, c.parse_u32()?, "unsupportedFeature.count"),
        "sampleId" => set_once(&mut sample_capture_id, parse_opt_u32(c)?, "unsupportedFeature.sampleId"),
        _ => c.skip_value(),
    })?;

    Ok(UnsupportedFeature {
        feature: req(feature, "unsupportedFeature.feature")?,
        count: req(count, "unsupportedFeature.count")?,
        sample_capture_id: sample_capture_id.flatten(),
    })
}

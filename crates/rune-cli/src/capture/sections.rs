//! Section-level zero-DOM JSON parsers for `rune-cli` `.runecap` decoding.

use super::MAX_SEMANTIC_NODES;
use super::scan::{JsonCursor, req, set_once};
use super::types::{
    CliCoverage, CliIdentity, CliOmitted, CliPrivacy, CliSemanticFlags, CliSemanticNode,
    CliTruncation,
};

fn is_valid_truncation_reason(code: &str) -> bool {
    matches!(
        code,
        "rewind_ring_evicted"
            | "timeline_budget"
            | "intervals_budget"
            | "perf_observations_budget"
            | "events_budget"
            | "semantic_deltas_budget"
            | "semantic_nodes_budget"
    )
}

pub(super) fn parse_i32_array<const N: usize>(
    cur: &mut JsonCursor<'_>,
    ctx: &str,
) -> Result<[i32; N], String> {
    let mut out = [0i32; N];
    let n = cur.parse_array_bounded(ctx, N, |c, i| {
        out[i] = c.parse_i32()?;
        Ok(())
    })?;
    if n != N {
        return Err(int_count_mismatch(ctx, N, n));
    }
    Ok(out)
}

/// The arity error for [`parse_i32_array`], outlined so each `N` instantiation doesn't carry
/// its own copy of the formatting code.
#[cold]
#[inline(never)]
fn int_count_mismatch(ctx: &str, want: usize, got: usize) -> String {
    format!("{ctx} expected {want} integers, got {got}")
}

#[cold]
#[inline(never)]
fn surface_count_error(kind: &str, name: &str) -> String {
    format!("{kind} field \"surfaceCounts.{name}\"")
}

#[cold]
#[inline(never)]
fn unknown_reason_err(code: &str) -> String {
    format!("unknown truncation reason {code:?}")
}

#[cold]
#[inline(never)]
fn unknown_event_kind_err(kind: &str) -> String {
    format!("unknown observedEvent kind {kind:?}")
}

pub(super) fn parse_opt_u32(cur: &mut JsonCursor<'_>) -> Result<Option<u32>, String> {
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

pub(super) fn parse_opt_f32(cur: &mut JsonCursor<'_>) -> Result<Option<f32>, String> {
    if cur.parse_null()? {
        Ok(None)
    } else {
        Ok(Some(cur.parse_f32()?))
    }
}

fn parse_semantic_flags(cur: &mut JsonCursor<'_>) -> Result<CliSemanticFlags, String> {
    let mut bits: Option<u32> = None;
    let mut expanded: Option<Option<bool>> = None;
    let mut level: Option<Option<u32>> = None;
    cur.parse_object("semanticNode.f", |c, key| match key {
        "b" => set_once(&mut bits, c.parse_u32()?, "semanticNode.f.b"),
        "exp" => set_once(&mut expanded, parse_opt_bool(c)?, "semanticNode.f.exp"),
        "lvl" => set_once(&mut level, parse_opt_u32(c)?, "semanticNode.f.lvl"),
        _ => c.skip_value(),
    })?;
    Ok(CliSemanticFlags {
        bits: req(bits, "semanticNode.f.b")?,
        expanded: expanded.flatten(),
        level: level.flatten(),
    })
}

pub(super) fn parse_semantic_node(cur: &mut JsonCursor<'_>) -> Result<CliSemanticNode, String> {
    let mut id: Option<u32> = None;
    let mut parent: Option<Option<u32>> = None;
    let mut role: Option<String> = None;
    let mut static_name: Option<Option<String>> = None;
    let mut rect_q: Option<[i32; 4]> = None;
    let mut opacity_q: Option<i32> = None;
    let mut flags: Option<CliSemanticFlags> = None;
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
    Ok(CliSemanticNode {
        id: req(id, "semanticNode.id")?,
        parent: parent.flatten(),
        role: req(role, "semanticNode.role")?,
        static_name: static_name.flatten(),
        rect_q: req(rect_q, "semanticNode.r")?,
        opacity_q: req(opacity_q, "semanticNode.o")?,
        flags: req(flags, "semanticNode.f")?,
    })
}

pub(super) fn validate_semantic_delta(cur: &mut JsonCursor<'_>) -> Result<(), String> {
    let mut base_revision: Option<u64> = None;
    let mut revision: Option<u64> = None;
    let mut added: Option<()> = None;
    let mut updated: Option<()> = None;
    let mut removed: Option<()> = None;
    cur.parse_object("semanticDelta", |c, key| match key {
        "baseRevision" => set_once(&mut base_revision, c.parse_u64()?, "semanticDelta.baseRevision"),
        "revision" => set_once(&mut revision, c.parse_u64()?, "semanticDelta.revision"),
        "added" => {
            c.parse_array_bounded("delta.added", MAX_SEMANTIC_NODES as usize, |ac, _| {
                let _node = parse_semantic_node(ac)?;
                Ok(())
            })?;
            set_once(&mut added, (), "delta.added")
        }
        "updated" => {
            c.parse_array_bounded("delta.updated", MAX_SEMANTIC_NODES as usize, |ac, _| {
                let mut has_node: Option<()> = None;
                let mut has_fields: Option<()> = None;
                ac.parse_object("delta.updated[]", |uc, uk| match uk {
                    "node" => {
                        let _node = parse_semantic_node(uc)?;
                        set_once(&mut has_node, (), "updated.node")
                    }
                    "changedFields" => {
                        uc.parse_array_bounded("updated.changedFields", 16, |fc, _| {
                            let _s = fc.parse_string()?;
                            Ok(())
                        })?;
                        set_once(&mut has_fields, (), "updated.changedFields")
                    }
                    _ => uc.skip_value(),
                })?;
                req(has_node, "updated.node")?;
                req(has_fields, "updated.changedFields")?;
                Ok(())
            })?;
            set_once(&mut updated, (), "delta.updated")
        }
        "removed" => {
            c.parse_array_bounded("delta.removed", MAX_SEMANTIC_NODES as usize, |ac, _| {
                let _id = ac.parse_u32()?;
                Ok(())
            })?;
            set_once(&mut removed, (), "delta.removed")
        }
        _ => c.skip_value(),
    })?;
    req(base_revision, "semanticDelta.baseRevision")?;
    req(revision, "semanticDelta.revision")?;
    req(added, "delta.added")?;
    req(updated, "delta.updated")?;
    req(removed, "delta.removed")?;
    Ok(())
}

pub(super) fn parse_identity(cur: &mut JsonCursor<'_>) -> Result<CliIdentity, String> {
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

    Ok(CliIdentity {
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

pub(super) fn parse_privacy(cur: &mut JsonCursor<'_>) -> Result<CliPrivacy, String> {
    let mut mode: Option<String> = None;
    let mut raw_text_excluded: Option<bool> = None;
    let mut dynamic_keys_excluded: Option<bool> = None;
    let mut secure_input_excluded: Option<bool> = None;
    let mut ime_text_events_excluded: Option<bool> = None;
    let mut external_effects_excluded: Option<bool> = None;
    let mut omitted: Option<CliOmitted> = None;

    cur.parse_object("privacy", |c, key| match key {
        "mode" => set_once(&mut mode, c.parse_string()?, "privacy.mode"),
        "rawTextExcluded" => set_once(&mut raw_text_excluded, c.parse_bool()?, "rawTextExcluded"),
        "dynamicKeysExcluded" => set_once(&mut dynamic_keys_excluded, c.parse_bool()?, "dynamicKeysExcluded"),
        "secureInputExcluded" => set_once(&mut secure_input_excluded, c.parse_bool()?, "secureInputExcluded"),
        "imeTextEventsExcluded" => set_once(&mut ime_text_events_excluded, c.parse_bool()?, "imeTextEventsExcluded"),
        "externalEffectsExcluded" => set_once(&mut external_effects_excluded, c.parse_bool()?, "externalEffectsExcluded"),
        "omitted" => {
            let mut ime_text_events: Option<u64> = None;
            let mut key_events: Option<u64> = None;
            let mut secure_events: Option<u64> = None;
            let mut unmarked_keys: Option<u64> = None;
            let mut secure_nodes: Option<u64> = None;
            let mut external_payloads: Option<u64> = None;
            c.parse_object("privacy.omitted", |oc, ok| match ok {
                "imeTextEvents" => set_once(&mut ime_text_events, oc.parse_u64()?, "imeTextEvents"),
                "keyEvents" => set_once(&mut key_events, oc.parse_u64()?, "keyEvents"),
                "secureEvents" => set_once(&mut secure_events, oc.parse_u64()?, "secureEvents"),
                "unmarkedKeys" => set_once(&mut unmarked_keys, oc.parse_u64()?, "unmarkedKeys"),
                "secureNodes" => set_once(&mut secure_nodes, oc.parse_u64()?, "secureNodes"),
                "externalPayloads" => set_once(&mut external_payloads, oc.parse_u64()?, "externalPayloads"),
                _ => oc.skip_value(),
            })?;
            set_once(
                &mut omitted,
                CliOmitted {
                    ime_text_events: req(ime_text_events, "privacy.omitted.imeTextEvents")?,
                    key_events: req(key_events, "privacy.omitted.keyEvents")?,
                    secure_events: req(secure_events, "privacy.omitted.secureEvents")?,
                    unmarked_keys: req(unmarked_keys, "privacy.omitted.unmarkedKeys")?,
                    secure_nodes: req(secure_nodes, "privacy.omitted.secureNodes")?,
                    external_payloads: req(external_payloads, "privacy.omitted.externalPayloads")?,
                },
                "privacy.omitted",
            )
        }
        _ => c.skip_value(),
    })?;

    Ok(CliPrivacy {
        mode: req(mode, "privacy.mode")?,
        raw_text_excluded: req(raw_text_excluded, "privacy.rawTextExcluded")?,
        dynamic_keys_excluded: req(dynamic_keys_excluded, "privacy.dynamicKeysExcluded")?,
        secure_input_excluded: req(secure_input_excluded, "privacy.secureInputExcluded")?,
        ime_text_events_excluded: req(ime_text_events_excluded, "privacy.imeTextEventsExcluded")?,
        external_effects_excluded: req(external_effects_excluded, "privacy.externalEffectsExcluded")?,
        omitted: req(omitted, "privacy.omitted")?,
    })
}

pub(super) fn parse_coverage(cur: &mut JsonCursor<'_>) -> Result<CliCoverage, String> {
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

    Ok(CliCoverage {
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

pub(super) fn parse_truncation(cur: &mut JsonCursor<'_>) -> Result<CliTruncation, String> {
    let mut truncated: Option<bool> = None;
    let mut byte_budget: Option<usize> = None;
    let mut encoded_bytes: Option<usize> = None;
    let mut reasons: Option<Vec<String>> = None;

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
                let code = ac.parse_string()?;
                if !is_valid_truncation_reason(&code) {
                    return Err(unknown_reason_err(&code));
                }
                list.push(code);
                Ok(())
            })?;
            set_once(&mut reasons, list, "truncation.reasons")
        }
        _ => c.skip_value(),
    })?;

    Ok(CliTruncation {
        truncated: req(truncated, "truncation.truncated")?,
        byte_budget: req(byte_budget, "truncation.byteBudget")?,
        encoded_bytes: req(encoded_bytes, "truncation.encodedBytes")?,
        reasons: req(reasons, "truncation.reasons")?,
    })
}

pub(super) fn validate_surface_counts(cur: &mut JsonCursor<'_>) -> Result<(), String> {
    if cur.parse_null()? {
        return Ok(());
    }
    let mut seen = [false; 8];
    const NAMES: [&str; 8] = [
        "redraws",
        "unpaced",
        "presents",
        "skipped",
        "occluded",
        "timeouts",
        "outdated",
        "configures",
    ];
    cur.parse_object("surfaceCounts", |c, key| {
        if let Some(pos) = NAMES.iter().position(|&k| k == key) {
            if seen[pos] {
                return Err(surface_count_error("duplicate", key));
            }
            let _v = c.parse_u64()?;
            seen[pos] = true;
            Ok(())
        } else {
            c.skip_value()
        }
    })?;
    for (&present, name) in seen.iter().zip(NAMES) {
        if !present {
            return Err(surface_count_error("missing", name));
        }
    }
    Ok(())
}

pub(super) fn validate_observed_event(cur: &mut JsonCursor<'_>) -> Result<(), String> {
    let mut tag: Option<String> = None;
    let mut arg0: Option<i64> = None;
    let mut arg1: Option<i64> = None;
    let n = cur.parse_array_bounded("observedEvent", 4, |c, idx| match idx {
        0 => {
            let _f = c.parse_u32()?;
            Ok(())
        }
        1 => {
            tag = Some(c.parse_string()?);
            Ok(())
        }
        2 => {
            arg0 = Some(c.parse_i64()?);
            Ok(())
        }
        3 => {
            arg1 = Some(c.parse_i64()?);
            Ok(())
        }
        _ => unreachable!(),
    })?;
    if n != 4 {
        return Err("observedEvent must have 4 fields".to_owned());
    }
    let tag_s = req(tag, "observedEvent.kind")?;
    let a = req(arg0, "observedEvent.arg0")?;
    let b = req(arg1, "observedEvent.arg1")?;
    match tag_s.as_str() {
        "ptr_btn" | "ptr_move" | "wheel" | "touch" | "gesture" | "focused" | "occluded"
        | "close_req" => Ok(()),
        "resized" => {
            u32::try_from(a).map_err(|_| "bad resized width".to_owned())?;
            u32::try_from(b).map_err(|_| "bad resized height".to_owned())?;
            Ok(())
        }
        "scale" => {
            u32::try_from(a).map_err(|_| "bad scale_q".to_owned())?;
            Ok(())
        }
        other => Err(unknown_event_kind_err(other)),
    }
}

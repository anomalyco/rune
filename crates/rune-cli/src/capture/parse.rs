//! Top-level zero-DOM streaming JSON decoder for `rune-cli` `.runecap` v1 payloads.

use std::collections::HashSet;

use super::scan::{JsonCursor, ensure_unset, req, set_once};
use super::sections::{
    parse_coverage, parse_i32_array, parse_identity, parse_opt_f32, parse_opt_u32, parse_privacy,
    parse_semantic_node, parse_truncation, validate_observed_event, validate_semantic_delta,
    validate_surface_counts,
};
use super::types::{
    CliCoverage, CliFirstJump, CliIdentity, CliPerfObservation, CliPrivacy, CliSemanticNode,
    CliSemanticSnapshot, CliTruncation, CliUnsupportedFeature, RunecapPayload,
};
use super::{
    MAX_CAPTURE_ELEMENTS, MAX_CAPTURE_FRAMES, MAX_FRAME_INTERVALS, MAX_OBSERVED_EVENTS,
    MAX_PERF_OBSERVATIONS, MAX_SEMANTIC_DELTAS, MAX_SEMANTIC_NODES, MAX_UNSUPPORTED_FEATURES,
    RUNECAP_VERSION,
};

/// Decodes a validated `.runecap` v1 JSON payload into a bounded [`RunecapPayload`].
pub(super) fn decode_payload(bytes: &[u8]) -> Result<RunecapPayload, String> {
    let mut cur = JsonCursor::new(bytes)?;

    let mut schema_version: Option<u16> = None;
    let mut capture_kind: Option<String> = None;
    let mut exact_replay_supported: Option<bool> = None;
    let mut identity: Option<CliIdentity> = None;
    let mut privacy: Option<CliPrivacy> = None;
    let mut coverage: Option<CliCoverage> = None;
    let mut truncation: Option<CliTruncation> = None;
    let mut element_count: Option<usize> = None;
    let mut element_ids: Option<HashSet<u32>> = None;
    let mut pending_delta_ids: HashSet<u32> = HashSet::new();
    let mut frame_rel_ms: Option<Vec<f64>> = None;
    let mut first_jump: Option<CliFirstJump> = None;
    let mut semantic: Option<CliSemanticSnapshot> = None;
    let mut semantic_delta_count: Option<usize> = None;
    let mut frame_intervals: Option<Vec<(u64, f64)>> = None;
    let mut has_surface_counts: Option<()> = None;
    let mut perf_observations: Option<Vec<CliPerfObservation>> = None;
    let mut has_observed_events: Option<()> = None;
    let mut unsupported_features: Option<Vec<CliUnsupportedFeature>> = None;

    cur.parse_object("root", |c, key| match key {
        "schemaVersion" => {
            let v = u16::try_from(c.parse_u64()?)
                .map_err(|_| "schemaVersion overflows u16".to_owned())?;
            set_once(&mut schema_version, v, "schemaVersion")
        }
        "captureKind" => set_once(&mut capture_kind, c.parse_string()?, "captureKind"),
        "exactReplaySupported" => set_once(
            &mut exact_replay_supported,
            c.parse_bool()?,
            "exactReplaySupported",
        ),
        "identity" => set_once(&mut identity, parse_identity(c)?, "identity"),
        "privacy" => set_once(&mut privacy, parse_privacy(c)?, "privacy"),
        "coverage" => set_once(&mut coverage, parse_coverage(c)?, "coverage"),
        "truncation" => set_once(&mut truncation, parse_truncation(c)?, "truncation"),
        "timelineElements" => {
            ensure_unset(&element_count, "timelineElements")?;
            let mut ids = HashSet::new();
            let count = c.parse_array_bounded(
                "timelineElements",
                MAX_CAPTURE_ELEMENTS as usize,
                |ec, _| {
                    let mut id: Option<u32> = None;
                    let mut has_name: Option<()> = None;
                    let mut has_q: Option<()> = None;
                    ec.parse_object("timelineElement", |oc, ok| match ok {
                        "id" => set_once(&mut id, oc.parse_u32()?, "timelineElement.id"),
                        "name" => {
                            let _s = oc.parse_opt_string()?;
                            set_once(&mut has_name, (), "timelineElement.name")
                        }
                        "q" => {
                            if !oc.parse_null()? {
                                let _q = parse_i32_array::<5>(oc, "timelineElement.q")?;
                            }
                            set_once(&mut has_q, (), "timelineElement.q")
                        }
                        _ => oc.skip_value(),
                    })?;
                    ids.insert(req(id, "timelineElement.id")?);
                    Ok(())
                },
            )?;
            element_count = Some(count);
            element_ids = Some(ids);
            Ok(())
        }
        "timelineFrames" => {
            ensure_unset(&frame_rel_ms, "timelineFrames")?;
            let mut rels = Vec::new();
            let known = element_ids.as_ref();
            c.parse_array_bounded(
                "timelineFrames",
                MAX_CAPTURE_FRAMES as usize,
                |fc, frame_idx| {
                    let mut rel_ms: Option<f64> = None;
                    let mut jump_ids = Vec::new();
                    let mut jump_seen: HashSet<u32> = HashSet::new();
                    let need_jump = first_jump.is_none();
                    let n = fc.parse_array_bounded("timelineFrame", 2, |ic, idx| match idx {
                        0 => {
                            rel_ms = Some(ic.parse_f64()?);
                            Ok(())
                        }
                        1 => {
                            ic.parse_array_bounded(
                                "timelineFrame.deltas",
                                MAX_CAPTURE_ELEMENTS as usize,
                                |dc, _| {
                                    let mut id: Option<u32> = None;
                                    let mut mask: Option<u8> = None;
                                    let mut jump = false;
                                    let dn = dc.parse_array_bounded("timelineDelta", 4, |tc, ti| {
                                        match ti {
                                            0 => {
                                                let eid = tc.parse_u32()?;
                                                if let Some(ids) = known {
                                                    if !ids.contains(&eid) {
                                                        return Err(format!(
                                                            "timelineDelta id {eid} not declared in timelineElements"
                                                        ));
                                                    }
                                                } else if !pending_delta_ids.contains(&eid) {
                                                    if pending_delta_ids.len()
                                                        >= MAX_CAPTURE_ELEMENTS as usize
                                                    {
                                                        return Err(format!(
                                                            "distinct timelineDelta ids exceed MAX_CAPTURE_ELEMENTS ({MAX_CAPTURE_ELEMENTS})"
                                                        ));
                                                    }
                                                    pending_delta_ids.insert(eid);
                                                }
                                                id = Some(eid);
                                                Ok(())
                                            }
                                            1 => {
                                                let raw = tc.parse_u64()?;
                                                if raw > 0x1F {
                                                    return Err("delta mask exceeds 5 bits".to_owned());
                                                }
                                                mask = Some(raw as u8);
                                                Ok(())
                                            }
                                            2 => {
                                                jump = tc.parse_u64()? != 0;
                                                Ok(())
                                            }
                                            3 => {
                                                let m = mask.ok_or_else(|| {
                                                    "missing delta mask".to_owned()
                                                })?;
                                                let need = m.count_ones() as usize;
                                                let vc = tc.parse_array_bounded(
                                                    "timelineDelta.values",
                                                    need,
                                                    |valc, _| {
                                                        let _v = valc.parse_i32()?;
                                                        Ok(())
                                                    },
                                                )?;
                                                if vc != need {
                                                    return Err(
                                                        "timelineDelta value count does not match mask popcount"
                                                            .to_owned(),
                                                    );
                                                }
                                                Ok(())
                                            }
                                            _ => unreachable!(),
                                        }
                                    })?;
                                    if dn != 4 {
                                        return Err("timelineDelta must have 4 fields".to_owned());
                                    }
                                    if need_jump && jump {
                                        let eid = req(id, "timelineDelta.id")?;
                                        if jump_seen.insert(eid) {
                                            jump_ids.push(eid);
                                        }
                                    }
                                    Ok(())
                                },
                            )?;
                            Ok(())
                        }
                        _ => unreachable!(),
                    })?;
                    if n != 2 {
                        return Err("timelineFrame must be [relMs, deltas]".to_owned());
                    }
                    let ms = req(rel_ms, "timelineFrame.relMs")?;
                    rels.push(ms);
                    if need_jump && !jump_ids.is_empty() {
                        first_jump = Some(CliFirstJump {
                            local_frame: frame_idx,
                            rel_ms: ms,
                            element_ids: jump_ids,
                        });
                    }
                    Ok(())
                },
            )?;
            frame_rel_ms = Some(rels);
            Ok(())
        }
        "semantic" => {
            ensure_unset(&semantic, "semantic")?;
            let mut revision: Option<u64> = None;
            let mut nodes: Option<Vec<CliSemanticNode>> = None;
            c.parse_object("semantic", |sc, sk| match sk {
                "revision" => set_once(&mut revision, sc.parse_u64()?, "semantic.revision"),
                "nodes" => {
                    let mut list = Vec::new();
                    sc.parse_array_bounded("semantic.nodes", MAX_SEMANTIC_NODES as usize, |ac, _| {
                        list.push(parse_semantic_node(ac)?);
                        Ok(())
                    })?;
                    set_once(&mut nodes, list, "semantic.nodes")
                }
                _ => sc.skip_value(),
            })?;
            semantic = Some(CliSemanticSnapshot {
                revision: req(revision, "semantic.revision")?,
                nodes: req(nodes, "semantic.nodes")?,
            });
            Ok(())
        }
        "semanticDeltas" => {
            ensure_unset(&semantic_delta_count, "semanticDeltas")?;
            let count = c.parse_array_bounded(
                "semanticDeltas",
                MAX_SEMANTIC_DELTAS as usize,
                |ac, _| validate_semantic_delta(ac),
            )?;
            semantic_delta_count = Some(count);
            Ok(())
        }
        "frameIntervals" => {
            ensure_unset(&frame_intervals, "frameIntervals")?;
            let mut list = Vec::new();
            c.parse_array_bounded("frameIntervals", MAX_FRAME_INTERVALS, |ac, _| {
                let mut frame_index: Option<u64> = None;
                let mut dt_ms: Option<f64> = None;
                let n = ac.parse_array_bounded("frameInterval", 2, |ic, idx| match idx {
                    0 => {
                        frame_index = Some(ic.parse_u64()?);
                        Ok(())
                    }
                    1 => {
                        let dt = ic.parse_f32()?;
                        if dt < 0.0 {
                            return Err("invalid negative frameInterval dtMs".to_owned());
                        }
                        dt_ms = Some(f64::from(dt));
                        Ok(())
                    }
                    _ => unreachable!(),
                })?;
                if n != 2 {
                    return Err("frameInterval must be [frameIndex, dtMs]".to_owned());
                }
                list.push((
                    req(frame_index, "frameInterval.frameIndex")?,
                    req(dt_ms, "frameInterval.dtMs")?,
                ));
                Ok(())
            })?;
            frame_intervals = Some(list);
            Ok(())
        }
        "surfaceCounts" => {
            validate_surface_counts(c)?;
            set_once(&mut has_surface_counts, (), "surfaceCounts")
        }
        "perfObservations" => {
            ensure_unset(&perf_observations, "perfObservations")?;
            let mut list = Vec::new();
            c.parse_array_bounded("perfObservations", MAX_PERF_OBSERVATIONS, |ac, _| {
                let mut frame_index: Option<u32> = None;
                let mut kind: Option<String> = None;
                let mut value_ms: Option<Option<f32>> = None;
                let mut detail_code: Option<String> = None;
                ac.parse_object("perfObservation", |pc, pk| match pk {
                    "f" => set_once(&mut frame_index, pc.parse_u32()?, "perfObservation.f"),
                    "k" => set_once(&mut kind, pc.parse_string()?, "perfObservation.k"),
                    "ms" => set_once(&mut value_ms, parse_opt_f32(pc)?, "perfObservation.ms"),
                    "d" => set_once(&mut detail_code, pc.parse_string()?, "perfObservation.d"),
                    _ => pc.skip_value(),
                })?;
                list.push(CliPerfObservation {
                    frame_index: req(frame_index, "perfObservation.f")?,
                    kind: req(kind, "perfObservation.k")?,
                    value_ms: value_ms.flatten(),
                    detail_code: req(detail_code, "perfObservation.d")?,
                });
                Ok(())
            })?;
            perf_observations = Some(list);
            Ok(())
        }
        "observedEvents" => {
            ensure_unset(&has_observed_events, "observedEvents")?;
            c.parse_array_bounded("observedEvents", MAX_OBSERVED_EVENTS, |ac, _| {
                validate_observed_event(ac)
            })?;
            has_observed_events = Some(());
            Ok(())
        }
        "unsupportedFeatures" => {
            ensure_unset(&unsupported_features, "unsupportedFeatures")?;
            let mut list = Vec::new();
            c.parse_array_bounded("unsupportedFeatures", MAX_UNSUPPORTED_FEATURES, |ac, _| {
                let mut feature: Option<String> = None;
                let mut count: Option<u32> = None;
                let mut sample_id: Option<Option<u32>> = None;
                ac.parse_object("unsupportedFeature", |uc, uk| match uk {
                    "feature" => set_once(&mut feature, uc.parse_string()?, "unsupportedFeature.feature"),
                    "count" => set_once(&mut count, uc.parse_u32()?, "unsupportedFeature.count"),
                    "sampleId" => {
                        set_once(&mut sample_id, parse_opt_u32(uc)?, "unsupportedFeature.sampleId")
                    }
                    _ => uc.skip_value(),
                })?;
                list.push(CliUnsupportedFeature {
                    feature: req(feature, "unsupportedFeature.feature")?,
                    count: req(count, "unsupportedFeature.count")?,
                    sample_id: sample_id.flatten(),
                });
                Ok(())
            })?;
            unsupported_features = Some(list);
            Ok(())
        }
        _ => c.skip_value(),
    })?;

    cur.finish()?;

    let sv = req(schema_version, "schemaVersion")?;
    if sv != RUNECAP_VERSION {
        return Err(format!(
            "unsupported .runecap schemaVersion {sv} (supported: {RUNECAP_VERSION})"
        ));
    }

    let element_count = req(element_count, "timelineElements")?;
    let frame_rel_ms = req(frame_rel_ms, "timelineFrames")?;
    if !pending_delta_ids.is_empty() {
        let known = element_ids.as_ref();
        for id in &pending_delta_ids {
            if !known.is_some_and(|set| set.contains(id)) {
                return Err(format!(
                    "timelineDelta id {id} not declared in timelineElements"
                ));
            }
        }
    }
    req(has_observed_events, "observedEvents")?;

    Ok(RunecapPayload {
        capture_kind: req(capture_kind, "captureKind")?,
        exact_replay_supported: req(exact_replay_supported, "exactReplaySupported")?,
        identity: req(identity, "identity")?,
        privacy: req(privacy, "privacy")?,
        coverage: req(coverage, "coverage")?,
        truncation: req(truncation, "truncation")?,
        element_count,
        frame_rel_ms,
        first_jump,
        semantic: req(semantic, "semantic")?,
        semantic_delta_count: req(semantic_delta_count, "semanticDeltas")?,
        frame_intervals: req(frame_intervals, "frameIntervals")?,
        perf_observations: req(perf_observations, "perfObservations")?,
        unsupported_features: req(unsupported_features, "unsupportedFeatures")?,
    })
}

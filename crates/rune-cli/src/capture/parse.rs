//! Top-level zero-DOM streaming JSON decoder for `rune-cli` `.runecap` v1 payloads.

use std::collections::HashSet;

use super::scan::{JsonCursor, ensure_unset, req, set_once};
use super::sections::{
    parse_coverage, parse_i32_array, parse_identity, parse_opt_f32, parse_opt_u32, parse_privacy,
    parse_semantic_node, parse_truncation, validate_observed_event, validate_semantic_delta,
    validate_surface_counts,
};
use super::types::{
    CliFirstJump, CliPerfObservation, CliSemanticSnapshot, CliUnsupportedFeature, RunecapPayload,
};
use super::{
    MAX_CAPTURE_ELEMENTS, MAX_CAPTURE_FRAMES, MAX_FRAME_INTERVALS, MAX_OBSERVED_EVENTS,
    MAX_PERF_OBSERVATIONS, MAX_SEMANTIC_DELTAS, MAX_SEMANTIC_NODES, MAX_UNSUPPORTED_FEATURES,
    RUNECAP_VERSION,
};

type Res<T> = Result<T, String>;

/// Decodes `field` into `slot` once, rejecting a duplicate before its value is read.
fn fill<T>(slot: &mut Option<T>, field: &str, val: impl FnOnce() -> Res<T>) -> Res<()> {
    ensure_unset(slot, field)?;
    *slot = Some(val()?);
    Ok(())
}

/// Parses a bounded array whose items each decode to one `T`.
fn parse_list<T>(
    c: &mut JsonCursor<'_>,
    ctx: &str,
    max: usize,
    mut item: impl FnMut(&mut JsonCursor<'_>) -> Res<T>,
) -> Res<Vec<T>> {
    let mut list = Vec::new();
    c.parse_array_bounded(ctx, max, |ic, _| item(ic).map(|v| list.push(v)))?;
    Ok(list)
}

/// Parses one `timelineElements` entry and returns its id.
fn parse_timeline_element(c: &mut JsonCursor<'_>) -> Res<u32> {
    let (mut id, mut has_name, mut has_q) = (None, None, None);
    c.parse_object("timelineElement", |oc, ok| match ok {
        "id" => set_once(&mut id, oc.parse_u32()?, "timelineElement.id"),
        "name" => {
            oc.parse_opt_string()?;
            set_once(&mut has_name, (), "timelineElement.name")
        }
        "q" => {
            if !oc.parse_null()? {
                parse_i32_array::<5>(oc, "timelineElement.q")?;
            }
            set_once(&mut has_q, (), "timelineElement.q")
        }
        _ => oc.skip_value(),
    })?;
    req(id, "timelineElement.id")
}

/// The error for a delta id that `timelineElements` never declared (shared by the in-loop and
/// end-of-payload checks; outlined so the hot per-delta loop carries no formatting code).
#[cold]
#[inline(never)]
fn undeclared_delta_id(id: u32) -> String {
    format!("timelineDelta id {id} not declared in timelineElements")
}

#[cold]
#[inline(never)]
fn too_many_delta_ids() -> String {
    format!("distinct timelineDelta ids exceed MAX_CAPTURE_ELEMENTS ({MAX_CAPTURE_ELEMENTS})")
}

/// Validates one `[id, mask, jump, values]` timeline delta and returns its id and jump flag.
fn parse_timeline_delta(
    c: &mut JsonCursor<'_>,
    known: Option<&HashSet<u32>>,
    pending: &mut HashSet<u32>,
) -> Res<(Option<u32>, bool)> {
    let (mut id, mut mask, mut jump) = (None, None::<u8>, false);
    let n = c.parse_array_bounded("timelineDelta", 4, |tc, ti| {
        match ti {
            0 => {
                let eid = tc.parse_u32()?;
                if known.is_some_and(|ids| !ids.contains(&eid)) {
                    return Err(undeclared_delta_id(eid));
                }
                // Before `timelineElements`, ids wait in `pending`, at most MAX_CAPTURE_ELEMENTS.
                let fresh = known.is_none() && pending.insert(eid);
                if fresh && pending.len() > MAX_CAPTURE_ELEMENTS as usize {
                    return Err(too_many_delta_ids());
                }
                id = Some(eid);
            }
            1 => {
                let raw = tc.parse_u64()?;
                if raw > 0x1F {
                    return Err("delta mask exceeds 5 bits".to_owned());
                }
                mask = Some(raw as u8);
            }
            2 => jump = tc.parse_u64()? != 0,
            3 => {
                let need = mask.ok_or("missing delta mask")?.count_ones() as usize;
                let vc = tc.parse_array_bounded("timelineDelta.values", need, |valc, _| {
                    valc.parse_i32().map(drop)
                })?;
                if vc != need {
                    return Err("timelineDelta value count does not match mask popcount".to_owned());
                }
            }
            _ => unreachable!(),
        }
        Ok(())
    })?;
    if n != 4 {
        return Err("timelineDelta must have 4 fields".to_owned());
    }
    Ok((id, jump))
}

/// Parses one `[relMs, deltas]` timeline frame and returns its `relMs` and first-jump ids.
fn parse_timeline_frame(
    c: &mut JsonCursor<'_>,
    known: Option<&HashSet<u32>>,
    pending: &mut HashSet<u32>,
    need_jump: bool,
) -> Res<(f64, Vec<u32>)> {
    let (mut rel_ms, mut jump_ids, mut jump_seen) = (None, Vec::new(), HashSet::new());
    let n = c.parse_array_bounded("timelineFrame", 2, |ic, idx| {
        if idx == 0 {
            rel_ms = Some(ic.parse_f64()?);
            return Ok(());
        }
        let max = MAX_CAPTURE_ELEMENTS as usize;
        ic.parse_array_bounded("timelineFrame.deltas", max, |dc, _| {
            let (id, jump) = parse_timeline_delta(dc, known, pending)?;
            if need_jump && jump {
                let eid = req(id, "timelineDelta.id")?;
                if jump_seen.insert(eid) {
                    jump_ids.push(eid);
                }
            }
            Ok(())
        })
        .map(drop)
    })?;
    if n != 2 {
        return Err("timelineFrame must be [relMs, deltas]".to_owned());
    }
    Ok((req(rel_ms, "timelineFrame.relMs")?, jump_ids))
}

/// Parses the `semantic` snapshot object.
fn parse_semantic(c: &mut JsonCursor<'_>) -> Res<CliSemanticSnapshot> {
    let (mut revision, mut nodes) = (None, None);
    c.parse_object("semantic", |sc, sk| match sk {
        "revision" => set_once(&mut revision, sc.parse_u64()?, "semantic.revision"),
        "nodes" => {
            let max = MAX_SEMANTIC_NODES as usize;
            let list = parse_list(sc, "semantic.nodes", max, parse_semantic_node)?;
            set_once(&mut nodes, list, "semantic.nodes")
        }
        _ => sc.skip_value(),
    })?;
    Ok(CliSemanticSnapshot {
        revision: req(revision, "semantic.revision")?,
        nodes: req(nodes, "semantic.nodes")?,
    })
}

/// Parses one `[frameIndex, dtMs]` frame interval.
fn parse_frame_interval(c: &mut JsonCursor<'_>) -> Res<(u64, f64)> {
    let (mut frame_index, mut dt_ms) = (None, None);
    let n = c.parse_array_bounded("frameInterval", 2, |ic, idx| {
        if idx == 0 {
            frame_index = Some(ic.parse_u64()?);
            return Ok(());
        }
        let dt = ic.parse_f32()?;
        if dt < 0.0 {
            return Err("invalid negative frameInterval dtMs".to_owned());
        }
        dt_ms = Some(f64::from(dt));
        Ok(())
    })?;
    if n != 2 {
        return Err("frameInterval must be [frameIndex, dtMs]".to_owned());
    }
    let frame_index = req(frame_index, "frameInterval.frameIndex")?;
    Ok((frame_index, req(dt_ms, "frameInterval.dtMs")?))
}

/// Parses one `perfObservations` entry.
fn parse_perf_observation(c: &mut JsonCursor<'_>) -> Res<CliPerfObservation> {
    let (mut frame_index, mut kind, mut value_ms, mut detail_code) = (None, None, None, None);
    c.parse_object("perfObservation", |pc, pk| match pk {
        "f" => set_once(&mut frame_index, pc.parse_u32()?, "perfObservation.f"),
        "k" => set_once(&mut kind, pc.parse_string()?, "perfObservation.k"),
        "ms" => set_once(&mut value_ms, parse_opt_f32(pc)?, "perfObservation.ms"),
        "d" => set_once(&mut detail_code, pc.parse_string()?, "perfObservation.d"),
        _ => pc.skip_value(),
    })?;
    Ok(CliPerfObservation {
        frame_index: req(frame_index, "perfObservation.f")?,
        kind: req(kind, "perfObservation.k")?,
        value_ms: value_ms.flatten(),
        detail_code: req(detail_code, "perfObservation.d")?,
    })
}

/// Parses one `unsupportedFeatures` entry.
fn parse_unsupported_feature(c: &mut JsonCursor<'_>) -> Res<CliUnsupportedFeature> {
    let (mut name, mut count, mut id) = (None, None, None::<Option<u32>>);
    c.parse_object("unsupportedFeature", |uc, uk| match uk {
        "feature" => set_once(&mut name, uc.parse_string()?, "unsupportedFeature.feature"),
        "count" => set_once(&mut count, uc.parse_u32()?, "unsupportedFeature.count"),
        "sampleId" => set_once(&mut id, parse_opt_u32(uc)?, "unsupportedFeature.sampleId"),
        _ => uc.skip_value(),
    })?;
    Ok(CliUnsupportedFeature {
        feature: req(name, "unsupportedFeature.feature")?,
        count: req(count, "unsupportedFeature.count")?,
        sample_id: id.flatten(),
    })
}

/// Decodes a validated `.runecap` v1 JSON payload into a bounded [`RunecapPayload`].
pub(super) fn decode_payload(bytes: &[u8]) -> Result<RunecapPayload, String> {
    let mut cur = JsonCursor::new(bytes)?;

    // Every field is set at most once; the slots' types follow from what each key decodes.
    let (mut schema_version, mut capture_kind, mut exact_replay_supported) = (None, None, None);
    let (mut identity, mut privacy, mut coverage, mut truncation) = (None, None, None, None);
    let (mut element_count, mut element_ids, mut frame_rel_ms) = (None, None, None);
    let (mut pending_delta_ids, mut first_jump) = (HashSet::new(), None);
    let (mut semantic, mut semantic_delta_count, mut frame_intervals) = (None, None, None);
    let (mut has_surface_counts, mut perf_observations) = (None, None);
    let (mut has_observed_events, mut unsupported_features) = (None, None);

    cur.parse_object("root", |c, key| match key {
        "schemaVersion" => {
            let v = u16::try_from(c.parse_u64()?)
                .map_err(|_| "schemaVersion overflows u16".to_owned())?;
            set_once(&mut schema_version, v, key)
        }
        "captureKind" => set_once(&mut capture_kind, c.parse_string()?, key),
        "exactReplaySupported" => set_once(&mut exact_replay_supported, c.parse_bool()?, key),
        "identity" => set_once(&mut identity, parse_identity(c)?, key),
        "privacy" => set_once(&mut privacy, parse_privacy(c)?, key),
        "coverage" => set_once(&mut coverage, parse_coverage(c)?, key),
        "truncation" => set_once(&mut truncation, parse_truncation(c)?, key),
        "timelineElements" => {
            ensure_unset(&element_count, key)?;
            let max = MAX_CAPTURE_ELEMENTS as usize;
            let ids = parse_list(c, key, max, parse_timeline_element)?;
            element_count = Some(ids.len());
            element_ids = Some(ids.into_iter().collect::<HashSet<_>>());
            Ok(())
        }
        "timelineFrames" => fill(&mut frame_rel_ms, key, || {
            let (mut rels, known) = (Vec::new(), element_ids.as_ref());
            c.parse_array_bounded(key, MAX_CAPTURE_FRAMES as usize, |fc, local_frame| {
                let need_jump = first_jump.is_none();
                let pending = &mut pending_delta_ids;
                let (rel_ms, ids) = parse_timeline_frame(fc, known, pending, need_jump)?;
                rels.push(rel_ms);
                if need_jump && !ids.is_empty() {
                    first_jump = Some(CliFirstJump {
                        local_frame,
                        rel_ms,
                        element_ids: ids,
                    });
                }
                Ok(())
            })?;
            Ok(rels)
        }),
        "semantic" => fill(&mut semantic, key, || parse_semantic(c)),
        "semanticDeltas" => fill(&mut semantic_delta_count, key, || {
            let max = MAX_SEMANTIC_DELTAS as usize;
            c.parse_array_bounded(key, max, |ac, _| validate_semantic_delta(ac))
        }),
        "frameIntervals" => fill(&mut frame_intervals, key, || {
            parse_list(c, key, MAX_FRAME_INTERVALS, parse_frame_interval)
        }),
        "surfaceCounts" => {
            validate_surface_counts(c)?;
            set_once(&mut has_surface_counts, (), key)
        }
        "perfObservations" => fill(&mut perf_observations, key, || {
            parse_list(c, key, MAX_PERF_OBSERVATIONS, parse_perf_observation)
        }),
        "observedEvents" => fill(&mut has_observed_events, key, || {
            c.parse_array_bounded(key, MAX_OBSERVED_EVENTS, |a, _| validate_observed_event(a))
        }),
        "unsupportedFeatures" => fill(&mut unsupported_features, key, || {
            parse_list(c, key, MAX_UNSUPPORTED_FEATURES, parse_unsupported_feature)
        }),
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
    let known = element_ids.unwrap_or_default();
    if let Some(&id) = pending_delta_ids.difference(&known).next() {
        return Err(undeclared_delta_id(id));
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

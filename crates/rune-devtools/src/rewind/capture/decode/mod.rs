//! Strictly bounds-checked zero-DOM streaming JSON payload parser for `.runecap` v1 bundles.
//!
//! Decodes typed `.runecap` structures directly from the validated UTF-8 payload slice without
//! allocating an intermediate `rune_json::Value` tree, skips unknown keys with zero heap
//! allocations, enforces per-array hard caps during parsing, and rejects timeline deltas that
//! reference element IDs absent from `timelineElements`.

#[doc(hidden)] pub mod scan;
#[doc(hidden)] pub mod sections;

use std::borrow::Cow;

use crate::runtime::HashSet;

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use scan::MAX_JSON_DEPTH;
use scan::{JsonCursor, ensure_unset, req, set_once};
use sections::{
    parse_coverage, parse_i32_array, parse_identity, parse_perf_observation, parse_privacy,
    parse_semantic_delta, parse_semantic_snapshot, parse_surface_counts, parse_truncation,
    parse_unsupported_feature,
};

use super::{
    CaptureError, CaptureIdentity, CoverageReport, FrameIntervalSample, MAX_CAPTURE_ELEMENTS,
    MAX_CAPTURE_FRAMES, MAX_FRAME_INTERVALS, MAX_OBSERVED_EVENTS, MAX_PERF_OBSERVATIONS,
    MAX_SEMANTIC_DELTAS, MAX_UNSUPPORTED_FEATURES, ObservedEvent, ObservedEventKind,
    ObservedSurfaceCounts, PerfObservation, PrivacyReport, RUNECAP_VERSION, Runecap,
    SemanticDelta, SemanticSnapshot, TimelineDelta, TimelineElement, TimelineFrame,
    TruncationReport, UnsupportedFeature,
};

#[cold]
#[inline(never)]
fn invalid(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}

fn parse_timeline_elements(
    cur: &mut JsonCursor<'_>,
) -> Result<(Vec<TimelineElement>, HashSet<u32>), String> {
    let mut elements = Vec::new();
    let mut ids = HashSet::default();
    cur.parse_array_bounded("timelineElements", MAX_CAPTURE_ELEMENTS as usize, |c, _| {
        let mut id: Option<u32> = None;
        let mut static_name: Option<Option<String>> = None;
        let mut initial_q: Option<Option<[i32; 5]>> = None;
        c.parse_object("timelineElement", |oc, key| match key {
            "id" => set_once(&mut id, oc.parse_u32()?, "timelineElement.id"),
            "name" => set_once(
                &mut static_name,
                oc.parse_opt_string()?,
                "timelineElement.name",
            ),
            "q" => {
                let q = if oc.parse_null()? {
                    None
                } else {
                    Some(parse_i32_array::<5>(oc, "timelineElement.q")?)
                };
                set_once(&mut initial_q, q, "timelineElement.q")
            }
            _ => oc.skip_value(),
        })?;
        let elem_id = req(id, "timelineElement.id")?;
        ids.insert(elem_id);
        elements.push(TimelineElement {
            id: elem_id,
            static_name: static_name.flatten(),
            initial_q: initial_q.flatten(),
        });
        Ok(())
    })?;
    Ok((elements, ids))
}

fn parse_timeline_delta(
    cur: &mut JsonCursor<'_>,
    declared_ids: Option<&HashSet<u32>>,
    pending_ids: &mut HashSet<u32>,
) -> Result<TimelineDelta, String> {
    let mut id: Option<u32> = None;
    let mut mask: Option<u8> = None;
    let mut jump: Option<bool> = None;
    let mut values = [0i32; 5];

    let n = cur.parse_array_bounded("timelineDelta", 4, |c, idx| match idx {
        0 => {
            let elem_id = c.parse_u32()?;
            if let Some(known) = declared_ids {
                if !known.contains(&elem_id) {
                    return Err(invalid(format_args!(
                        "timelineDelta id {elem_id} not declared in timelineElements"
                    )));
                }
            } else if !pending_ids.contains(&elem_id) {
                if pending_ids.len() >= MAX_CAPTURE_ELEMENTS as usize {
                    return Err(invalid(format_args!(
                        "distinct timelineDelta ids exceed MAX_CAPTURE_ELEMENTS ({MAX_CAPTURE_ELEMENTS})"
                    )));
                }
                pending_ids.insert(elem_id);
            }
            id = Some(elem_id);
            Ok(())
        }
        1 => {
            let raw = c.parse_u64()?;
            if raw > 0x1F {
                return Err("delta mask exceeds 5 bits".to_owned());
            }
            mask = Some(raw as u8);
            Ok(())
        }
        2 => {
            jump = Some(c.parse_u64()? != 0);
            Ok(())
        }
        3 => {
            let m = mask.ok_or_else(|| "missing delta mask".to_owned())?;
            let need = m.count_ones() as usize;
            let mut bit = 0usize;
            let count = c.parse_array_bounded("timelineDelta.values", need, |vc, _| {
                while bit < 5 && (m & (1 << bit)) == 0 {
                    bit += 1;
                }
                values[bit] = vc.parse_i32()?;
                bit += 1;
                Ok(())
            })?;
            if count != need {
                return Err("timelineDelta value count does not match mask popcount".to_owned());
            }
            Ok(())
        }
        _ => unreachable!(),
    })?;
    if n != 4 {
        return Err("timelineDelta must have 4 fields".to_owned());
    }
    Ok(TimelineDelta {
        id: req(id, "timelineDelta.id")?,
        mask: req(mask, "timelineDelta.mask")?,
        values,
        jump: req(jump, "timelineDelta.jump")?,
    })
}

fn parse_timeline_frames(
    cur: &mut JsonCursor<'_>,
    declared_ids: Option<&HashSet<u32>>,
    pending_ids: &mut HashSet<u32>,
) -> Result<Vec<TimelineFrame>, String> {
    let mut frames = Vec::new();
    cur.parse_array_bounded("timelineFrames", MAX_CAPTURE_FRAMES as usize, |c, _| {
        let mut rel_ms: Option<f64> = None;
        let mut deltas: Option<Vec<TimelineDelta>> = None;
        let n = c.parse_array_bounded("timelineFrame", 2, |fc, idx| match idx {
            0 => {
                rel_ms = Some(fc.parse_f64()?);
                Ok(())
            }
            1 => {
                let mut list = Vec::new();
                fc.parse_array_bounded(
                    "timelineFrame.deltas",
                    MAX_CAPTURE_ELEMENTS as usize,
                    |dc, _| {
                        list.push(parse_timeline_delta(dc, declared_ids, pending_ids)?);
                        Ok(())
                    },
                )?;
                deltas = Some(list);
                Ok(())
            }
            _ => unreachable!(),
        })?;
        if n != 2 {
            return Err("timelineFrame must be [relMs, deltas]".to_owned());
        }
        frames.push(TimelineFrame {
            rel_ms: req(rel_ms, "timelineFrame.relMs")?,
            deltas: req(deltas, "timelineFrame.deltas")?,
        });
        Ok(())
    })?;
    Ok(frames)
}

fn parse_observed_event<'a>(cur: &mut JsonCursor<'a>) -> Result<ObservedEvent, String> {
    let mut frame_index: Option<u32> = None;
    let mut tag: Option<Cow<'a, str>> = None;
    let mut arg0: Option<i64> = None;
    let mut arg1: Option<i64> = None;

    let n = cur.parse_array_bounded("observedEvent", 4, |c, idx| match idx {
        0 => {
            frame_index = Some(c.parse_u32()?);
            Ok(())
        }
        1 => {
            tag = Some(c.parse_str_cow()?);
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
    let kind = match tag_s.as_ref() {
        "ptr_btn" => ObservedEventKind::PointerButton { pressed: a != 0 },
        "ptr_move" => ObservedEventKind::PointerMove,
        "wheel" => ObservedEventKind::Wheel,
        "touch" => ObservedEventKind::Touch,
        "gesture" => ObservedEventKind::Gesture,
        "focused" => ObservedEventKind::Focused(a != 0),
        "occluded" => ObservedEventKind::Occluded(a != 0),
        "resized" => ObservedEventKind::Resized {
            width: u32::try_from(a).map_err(|_| "bad resized width".to_owned())?,
            height: u32::try_from(b).map_err(|_| "bad resized height".to_owned())?,
        },
        "scale" => ObservedEventKind::ScaleFactorChanged {
            scale_q: u32::try_from(a).map_err(|_| "bad scale_q".to_owned())?,
        },
        "close_req" => ObservedEventKind::CloseRequested,
        other => return Err(invalid(format_args!("unknown observedEvent kind {other:?}"))),
    };
    Ok(ObservedEvent {
        frame_index: req(frame_index, "observedEvent.frameIndex")?,
        kind,
    })
}

/// Decodes a validated `.runecap` v1 JSON payload directly into a typed [`Runecap`].
#[doc(hidden)] pub fn decode_runecap_payload(bytes: &[u8]) -> Result<Runecap, CaptureError> {
    let mut cur = JsonCursor::new(bytes).map_err(CaptureError::InvalidPayload)?;

    let mut schema_version: Option<u16> = None;
    let mut capture_kind: Option<String> = None;
    let mut exact_replay_supported: Option<bool> = None;
    let mut identity: Option<CaptureIdentity> = None;
    let mut privacy: Option<PrivacyReport> = None;
    let mut coverage: Option<CoverageReport> = None;
    let mut truncation: Option<TruncationReport> = None;
    let mut timeline_elements: Option<Vec<TimelineElement>> = None;
    let mut element_ids: Option<HashSet<u32>> = None;
    let mut pending_delta_ids: HashSet<u32> = HashSet::default();
    let mut timeline_frames: Option<Vec<TimelineFrame>> = None;
    let mut semantic: Option<SemanticSnapshot> = None;
    let mut semantic_deltas: Option<Vec<SemanticDelta>> = None;
    let mut frame_intervals: Option<Vec<FrameIntervalSample>> = None;
    let mut surface_counts: Option<Option<ObservedSurfaceCounts>> = None;
    let mut perf_observations: Option<Vec<PerfObservation>> = None;
    let mut observed_events: Option<Vec<ObservedEvent>> = None;
    let mut unsupported_features: Option<Vec<UnsupportedFeature>> = None;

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
            ensure_unset(&timeline_elements, "timelineElements")?;
            let (els, ids) = parse_timeline_elements(c)?;
            timeline_elements = Some(els);
            element_ids = Some(ids);
            Ok(())
        }
        "timelineFrames" => {
            ensure_unset(&timeline_frames, "timelineFrames")?;
            let frames = parse_timeline_frames(c, element_ids.as_ref(), &mut pending_delta_ids)?;
            timeline_frames = Some(frames);
            Ok(())
        }
        "semantic" => {
            ensure_unset(&semantic, "semantic")?;
            semantic = Some(parse_semantic_snapshot(c)?);
            Ok(())
        }
        "semanticDeltas" => {
            ensure_unset(&semantic_deltas, "semanticDeltas")?;
            let mut list = Vec::new();
            c.parse_array_bounded("semanticDeltas", MAX_SEMANTIC_DELTAS as usize, |ac, _| {
                list.push(parse_semantic_delta(ac)?);
                Ok(())
            })?;
            semantic_deltas = Some(list);
            Ok(())
        }
        "frameIntervals" => {
            ensure_unset(&frame_intervals, "frameIntervals")?;
            let mut list = Vec::new();
            c.parse_array_bounded("frameIntervals", MAX_FRAME_INTERVALS, |ac, _| {
                let mut frame_index: Option<u64> = None;
                let mut dt_ms: Option<f32> = None;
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
                        dt_ms = Some(dt);
                        Ok(())
                    }
                    _ => unreachable!(),
                })?;
                if n != 2 {
                    return Err("frameInterval must be [frameIndex, dtMs]".to_owned());
                }
                list.push(FrameIntervalSample {
                    frame_index: req(frame_index, "frameInterval.frameIndex")?,
                    dt_ms: req(dt_ms, "frameInterval.dtMs")?,
                });
                Ok(())
            })?;
            frame_intervals = Some(list);
            Ok(())
        }
        "surfaceCounts" => {
            let sc = if c.parse_null()? {
                None
            } else {
                Some(parse_surface_counts(c)?)
            };
            set_once(&mut surface_counts, sc, "surfaceCounts")
        }
        "perfObservations" => {
            ensure_unset(&perf_observations, "perfObservations")?;
            let mut list = Vec::new();
            c.parse_array_bounded("perfObservations", MAX_PERF_OBSERVATIONS, |ac, _| {
                list.push(parse_perf_observation(ac)?);
                Ok(())
            })?;
            perf_observations = Some(list);
            Ok(())
        }
        "observedEvents" => {
            ensure_unset(&observed_events, "observedEvents")?;
            let mut list = Vec::new();
            c.parse_array_bounded("observedEvents", MAX_OBSERVED_EVENTS, |ac, _| {
                list.push(parse_observed_event(ac)?);
                Ok(())
            })?;
            observed_events = Some(list);
            Ok(())
        }
        "unsupportedFeatures" => {
            ensure_unset(&unsupported_features, "unsupportedFeatures")?;
            let mut list = Vec::new();
            c.parse_array_bounded("unsupportedFeatures", MAX_UNSUPPORTED_FEATURES, |ac, _| {
                list.push(parse_unsupported_feature(ac)?);
                Ok(())
            })?;
            unsupported_features = Some(list);
            Ok(())
        }
        _ => c.skip_value(),
    })
    .map_err(CaptureError::InvalidPayload)?;

    cur.finish().map_err(CaptureError::InvalidPayload)?;

    let schema_version =
        req(schema_version, "schemaVersion").map_err(CaptureError::InvalidPayload)?;
    if schema_version != RUNECAP_VERSION {
        return Err(CaptureError::UnsupportedVersion {
            found: schema_version,
            supported: RUNECAP_VERSION,
        });
    }

    let timeline_elements =
        req(timeline_elements, "timelineElements").map_err(CaptureError::InvalidPayload)?;
    let timeline_frames =
        req(timeline_frames, "timelineFrames").map_err(CaptureError::InvalidPayload)?;
    if !pending_delta_ids.is_empty() {
        let known = element_ids.as_ref();
        for id in &pending_delta_ids {
            if !known.is_some_and(|set| set.contains(id)) {
                return Err(CaptureError::InvalidPayload(invalid(format_args!(
                    "timelineDelta id {id} not declared in timelineElements"
                ))));
            }
        }
    }

    Ok(Runecap {
        schema_version,
        capture_kind: req(capture_kind, "captureKind").map_err(CaptureError::InvalidPayload)?,
        exact_replay_supported: req(exact_replay_supported, "exactReplaySupported")
            .map_err(CaptureError::InvalidPayload)?,
        identity: req(identity, "identity").map_err(CaptureError::InvalidPayload)?,
        privacy: req(privacy, "privacy").map_err(CaptureError::InvalidPayload)?,
        coverage: req(coverage, "coverage").map_err(CaptureError::InvalidPayload)?,
        truncation: req(truncation, "truncation").map_err(CaptureError::InvalidPayload)?,
        timeline_elements,
        timeline_frames,
        semantic: req(semantic, "semantic").map_err(CaptureError::InvalidPayload)?,
        semantic_deltas: req(semantic_deltas, "semanticDeltas")
            .map_err(CaptureError::InvalidPayload)?,
        frame_intervals: req(frame_intervals, "frameIntervals")
            .map_err(CaptureError::InvalidPayload)?,
        surface_counts: surface_counts.flatten(),
        perf_observations: req(perf_observations, "perfObservations")
            .map_err(CaptureError::InvalidPayload)?,
        observed_events: req(observed_events, "observedEvents")
            .map_err(CaptureError::InvalidPayload)?,
        unsupported_features: req(unsupported_features, "unsupportedFeatures")
            .map_err(CaptureError::InvalidPayload)?,
    })
}

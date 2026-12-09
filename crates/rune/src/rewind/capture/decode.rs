//! Strictly bounds-checked JSON payload parser for `.runecap` v1 bundles.

use serde_json::{Map, Value};

use super::{
    CaptureError, CaptureIdentity, CoverageReport, FrameIntervalSample, MAX_CAPTURE_ELEMENTS,
    MAX_CAPTURE_FRAMES, MAX_FRAME_INTERVALS, MAX_OBSERVED_EVENTS, MAX_PERF_OBSERVATIONS,
    MAX_SEMANTIC_DELTAS, MAX_SEMANTIC_NODES, MAX_UNSUPPORTED_FEATURES, ObservedEvent,
    ObservedEventKind, ObservedSurfaceCounts, OmittedInputs, PerfObservation, PrivacyReport,
    RUNECAP_VERSION, Runecap, SemanticDelta, SemanticFlags, SemanticNode, SemanticNodeUpdate,
    SemanticSnapshot, TimelineDelta, TimelineElement, TimelineFrame, TruncationReason,
    TruncationReport, UnsupportedFeature,
};

fn req_obj<'a>(v: &'a Value, ctx: &str) -> Result<&'a Map<String, Value>, CaptureError> {
    v.as_object()
        .ok_or_else(|| CaptureError::InvalidPayload(format!("{ctx} must be an object")))
}

fn req_arr<'a>(v: &'a Value, ctx: &str, max: usize) -> Result<&'a [Value], CaptureError> {
    let arr = v
        .as_array()
        .ok_or_else(|| CaptureError::InvalidPayload(format!("{ctx} must be an array")))?;
    if arr.len() > max {
        return Err(CaptureError::InvalidPayload(format!(
            "{ctx} length {} exceeds limit {max}",
            arr.len()
        )));
    }
    Ok(arr)
}

fn req_str(m: &Map<String, Value>, k: &str) -> Result<String, CaptureError> {
    m.get(k)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| CaptureError::InvalidPayload(format!("missing string field {k:?}")))
}

fn opt_str(m: &Map<String, Value>, k: &str) -> Result<Option<String>, CaptureError> {
    match m.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(CaptureError::InvalidPayload(format!(
            "field {k:?} must be string or null"
        ))),
    }
}

fn req_u64(m: &Map<String, Value>, k: &str) -> Result<u64, CaptureError> {
    m.get(k)
        .and_then(Value::as_u64)
        .ok_or_else(|| CaptureError::InvalidPayload(format!("missing integer field {k:?}")))
}

fn req_u32(m: &Map<String, Value>, k: &str) -> Result<u32, CaptureError> {
    let v = req_u64(m, k)?;
    u32::try_from(v).map_err(|_| CaptureError::InvalidPayload(format!("field {k:?} overflows u32")))
}

fn req_bool(m: &Map<String, Value>, k: &str) -> Result<bool, CaptureError> {
    m.get(k)
        .and_then(Value::as_bool)
        .ok_or_else(|| CaptureError::InvalidPayload(format!("missing bool field {k:?}")))
}

fn req_f64(m: &Map<String, Value>, k: &str) -> Result<f64, CaptureError> {
    m.get(k)
        .and_then(Value::as_f64)
        .filter(|n| n.is_finite())
        .ok_or_else(|| CaptureError::InvalidPayload(format!("missing finite number field {k:?}")))
}

fn parse_i32_array<const N: usize>(v: &Value, ctx: &str) -> Result<[i32; N], CaptureError> {
    let arr = req_arr(v, ctx, N)?;
    if arr.len() != N {
        return Err(CaptureError::InvalidPayload(format!(
            "{ctx} expected {N} integers"
        )));
    }
    let mut out = [0i32; N];
    for (slot, item) in out.iter_mut().zip(arr) {
        let raw = item
            .as_i64()
            .ok_or_else(|| CaptureError::InvalidPayload(format!("{ctx} entry must be integer")))?;
        *slot = i32::try_from(raw)
            .map_err(|_| CaptureError::InvalidPayload(format!("{ctx} entry overflows i32")))?;
    }
    Ok(out)
}

fn semantic_node_from_json(v: &Value) -> Result<SemanticNode, CaptureError> {
    let m = req_obj(v, "semanticNode")?;
    let id = req_u32(m, "id")?;
    let parent =
        match m.get("p") {
            None | Some(Value::Null) => None,
            Some(val) => {
                let n = val.as_u64().ok_or_else(|| {
                    CaptureError::InvalidPayload("semanticNode.p must be u32".into())
                })?;
                Some(u32::try_from(n).map_err(|_| {
                    CaptureError::InvalidPayload("semanticNode.p overflows u32".into())
                })?)
            }
        };
    let role = req_str(m, "role")?;
    let static_name = opt_str(m, "name")?;
    let rect_q = parse_i32_array::<4>(
        m.get("r")
            .ok_or_else(|| CaptureError::InvalidPayload("missing semanticNode.r".into()))?,
        "semanticNode.r",
    )?;
    let opacity_raw = m
        .get("o")
        .and_then(Value::as_i64)
        .ok_or_else(|| CaptureError::InvalidPayload("missing semanticNode.o".into()))?;
    let opacity_q = i32::try_from(opacity_raw)
        .map_err(|_| CaptureError::InvalidPayload("semanticNode.o overflows i32".into()))?;
    let fm = req_obj(
        m.get("f")
            .ok_or_else(|| CaptureError::InvalidPayload("missing semanticNode.f".into()))?,
        "semanticNode.f",
    )?;
    let bits = req_u32(fm, "b")?;
    let expanded = match fm.get("exp") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(b)) => Some(*b),
        Some(_) => {
            return Err(CaptureError::InvalidPayload(
                "semanticNode.f.exp must be bool".into(),
            ));
        }
    };
    let level = match fm.get("lvl") {
        None | Some(Value::Null) => None,
        Some(val) => {
            let n = val.as_u64().ok_or_else(|| {
                CaptureError::InvalidPayload("semanticNode.f.lvl must be u32".into())
            })?;
            Some(u32::try_from(n).map_err(|_| {
                CaptureError::InvalidPayload("semanticNode.f.lvl overflows u32".into())
            })?)
        }
    };
    let flags = SemanticFlags {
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
        expanded,
        level,
    };
    Ok(SemanticNode {
        id,
        parent,
        role,
        static_name,
        rect_q,
        opacity_q,
        flags,
    })
}

fn semantic_snapshot_from_json(v: &Value) -> Result<SemanticSnapshot, CaptureError> {
    let m = req_obj(v, "semantic")?;
    let revision = req_u64(m, "revision")?;
    let arr = req_arr(
        m.get("nodes")
            .ok_or_else(|| CaptureError::InvalidPayload("missing semantic.nodes".into()))?,
        "semantic.nodes",
        MAX_SEMANTIC_NODES as usize,
    )?;
    let mut nodes = Vec::with_capacity(arr.len());
    for item in arr {
        nodes.push(semantic_node_from_json(item)?);
    }
    Ok(SemanticSnapshot { revision, nodes })
}

fn semantic_delta_from_json(v: &Value) -> Result<SemanticDelta, CaptureError> {
    let m = req_obj(v, "semanticDelta")?;
    let base_revision = req_u64(m, "baseRevision")?;
    let revision = req_u64(m, "revision")?;
    let added_arr = req_arr(
        m.get("added")
            .ok_or_else(|| CaptureError::InvalidPayload("missing delta.added".into()))?,
        "delta.added",
        MAX_SEMANTIC_NODES as usize,
    )?;
    let mut added = Vec::with_capacity(added_arr.len());
    for item in added_arr {
        added.push(semantic_node_from_json(item)?);
    }
    let upd_arr = req_arr(
        m.get("updated")
            .ok_or_else(|| CaptureError::InvalidPayload("missing delta.updated".into()))?,
        "delta.updated",
        MAX_SEMANTIC_NODES as usize,
    )?;
    let mut updated = Vec::with_capacity(upd_arr.len());
    for item in upd_arr {
        let um = req_obj(item, "delta.updated[]")?;
        let node = semantic_node_from_json(
            um.get("node")
                .ok_or_else(|| CaptureError::InvalidPayload("missing updated.node".into()))?,
        )?;
        let cf_arr = req_arr(
            um.get("changedFields").ok_or_else(|| {
                CaptureError::InvalidPayload("missing updated.changedFields".into())
            })?,
            "updated.changedFields",
            16,
        )?;
        let mut changed_fields = Vec::with_capacity(cf_arr.len());
        for s in cf_arr {
            changed_fields.push(
                s.as_str()
                    .ok_or_else(|| {
                        CaptureError::InvalidPayload("changedFields must be strings".into())
                    })?
                    .to_owned(),
            );
        }
        updated.push(SemanticNodeUpdate {
            node,
            changed_fields,
        });
    }
    let rem_arr = req_arr(
        m.get("removed")
            .ok_or_else(|| CaptureError::InvalidPayload("missing delta.removed".into()))?,
        "delta.removed",
        MAX_SEMANTIC_NODES as usize,
    )?;
    let mut removed = Vec::with_capacity(rem_arr.len());
    for item in rem_arr {
        let n = item.as_u64().ok_or_else(|| {
            CaptureError::InvalidPayload("delta.removed entry must be u32".into())
        })?;
        removed.push(
            u32::try_from(n)
                .map_err(|_| CaptureError::InvalidPayload("delta.removed overflows u32".into()))?,
        );
    }
    Ok(SemanticDelta {
        base_revision,
        revision,
        added,
        updated,
        removed,
    })
}

pub(super) fn runecap_from_json(v: &Value) -> Result<Runecap, CaptureError> {
    let root = req_obj(v, "root")?;
    let schema_ver_u64 = req_u64(root, "schemaVersion")?;
    let schema_version = u16::try_from(schema_ver_u64)
        .map_err(|_| CaptureError::InvalidPayload("schemaVersion overflows u16".into()))?;
    if schema_version != RUNECAP_VERSION {
        return Err(CaptureError::UnsupportedVersion {
            found: schema_version,
            supported: RUNECAP_VERSION,
        });
    }
    let capture_kind = req_str(root, "captureKind")?;
    let exact_replay_supported = req_bool(root, "exactReplaySupported")?;

    let idm = req_obj(
        root.get("identity")
            .ok_or_else(|| CaptureError::InvalidPayload("missing identity".into()))?,
        "identity",
    )?;
    let vp_arr = req_arr(
        idm.get("viewportPt")
            .ok_or_else(|| CaptureError::InvalidPayload("missing identity.viewportPt".into()))?,
        "identity.viewportPt",
        2,
    )?;
    if vp_arr.len() != 2 {
        return Err(CaptureError::InvalidPayload(
            "viewportPt must have 2 elements".into(),
        ));
    }
    let vw = vp_arr[0]
        .as_f64()
        .filter(|n| n.is_finite())
        .ok_or_else(|| CaptureError::InvalidPayload("invalid viewportPt[0]".into()))?
        as f32;
    let vh = vp_arr[1]
        .as_f64()
        .filter(|n| n.is_finite())
        .ok_or_else(|| CaptureError::InvalidPayload("invalid viewportPt[1]".into()))?
        as f32;
    let identity = CaptureIdentity {
        rune_version: req_str(idm, "runeVersion")?,
        target_os: req_str(idm, "targetOs")?,
        target_arch: req_str(idm, "targetArch")?,
        viewport_pt: [vw, vh],
        device_scale: req_f64(idm, "deviceScale")? as f32,
        dark_system: req_bool(idm, "darkSystem")?,
        reduced_motion: req_bool(idm, "reducedMotion")?,
        commit_revision: req_u64(idm, "commitRevision")?,
        presented_frame: req_u64(idm, "presentedFrame")?,
        window_label: opt_str(idm, "windowLabel")?,
        build_id: opt_str(idm, "buildId")?,
    };

    let pm = req_obj(
        root.get("privacy")
            .ok_or_else(|| CaptureError::InvalidPayload("missing privacy".into()))?,
        "privacy",
    )?;
    let om = req_obj(
        pm.get("omitted")
            .ok_or_else(|| CaptureError::InvalidPayload("missing privacy.omitted".into()))?,
        "privacy.omitted",
    )?;
    let privacy = PrivacyReport {
        mode: req_str(pm, "mode")?,
        raw_text_excluded: req_bool(pm, "rawTextExcluded")?,
        dynamic_keys_excluded: req_bool(pm, "dynamicKeysExcluded")?,
        secure_input_excluded: req_bool(pm, "secureInputExcluded")?,
        ime_text_events_excluded: req_bool(pm, "imeTextEventsExcluded")?,
        external_effects_excluded: req_bool(pm, "externalEffectsExcluded")?,
        omitted: OmittedInputs {
            ime_text_events: req_u64(om, "imeTextEvents")?,
            key_events: req_u64(om, "keyEvents")?,
            secure_events: req_u64(om, "secureEvents")?,
            unmarked_keys: req_u64(om, "unmarkedKeys")?,
            secure_nodes: req_u64(om, "secureNodes")?,
            external_payloads: req_u64(om, "externalPayloads")?,
        },
    };

    let cm = req_obj(
        root.get("coverage")
            .ok_or_else(|| CaptureError::InvalidPayload("missing coverage".into()))?,
        "coverage",
    )?;
    let coverage = CoverageReport {
        observed_frames: req_u64(cm, "observedFrames")?,
        retained_frames: req_u32(cm, "retainedFrames")?,
        dropped_oldest_frames: req_u64(cm, "droppedOldestFrames")?,
        observed_window_secs: req_f64(cm, "observedWindowSecs")?,
        retained_window_secs: req_f64(cm, "retainedWindowSecs")?,
        observed_elements: req_u64(cm, "observedElements")?,
        retained_elements: req_u32(cm, "retainedElements")?,
        observed_semantic_nodes: req_u64(cm, "observedSemanticNodes")?,
        retained_semantic_nodes: req_u32(cm, "retainedSemanticNodes")?,
        dropped_semantic_nodes: req_u64(cm, "droppedSemanticNodes")?,
        observed_semantic_deltas: req_u64(cm, "observedSemanticDeltas")?,
        retained_semantic_deltas: req_u32(cm, "retainedSemanticDeltas")?,
        dropped_semantic_deltas: req_u64(cm, "droppedSemanticDeltas")?,
        observed_intervals: req_u64(cm, "observedIntervals")?,
        retained_intervals: req_u32(cm, "retainedIntervals")?,
        dropped_intervals: req_u64(cm, "droppedIntervals")?,
        observed_perf_observations: req_u64(cm, "observedPerfObservations")?,
        retained_perf_observations: req_u32(cm, "retainedPerfObservations")?,
        dropped_perf_observations: req_u64(cm, "droppedPerfObservations")?,
        observed_events: req_u64(cm, "observedEvents")?,
        retained_events: req_u32(cm, "retainedEvents")?,
        dropped_events: req_u64(cm, "droppedEvents")?,
    };

    let tm = req_obj(
        root.get("truncation")
            .ok_or_else(|| CaptureError::InvalidPayload("missing truncation".into()))?,
        "truncation",
    )?;
    let reasons_arr = req_arr(
        tm.get("reasons")
            .ok_or_else(|| CaptureError::InvalidPayload("missing truncation.reasons".into()))?,
        "truncation.reasons",
        16,
    )?;
    let mut reasons = Vec::with_capacity(reasons_arr.len());
    for item in reasons_arr {
        let code = item.as_str().ok_or_else(|| {
            CaptureError::InvalidPayload("truncation reason must be string".into())
        })?;
        let r = TruncationReason::from_str_code(code).ok_or_else(|| {
            CaptureError::InvalidPayload(format!("unknown truncation reason {code:?}"))
        })?;
        reasons.push(r);
    }
    let truncation = TruncationReport {
        truncated: req_bool(tm, "truncated")?,
        byte_budget: usize::try_from(req_u64(tm, "byteBudget")?).map_err(|_| {
            CaptureError::InvalidPayload("truncation.byteBudget overflows usize".into())
        })?,
        encoded_bytes: usize::try_from(req_u64(tm, "encodedBytes")?).map_err(|_| {
            CaptureError::InvalidPayload("truncation.encodedBytes overflows usize".into())
        })?,
        reasons,
    };

    let els_arr = req_arr(
        root.get("timelineElements")
            .ok_or_else(|| CaptureError::InvalidPayload("missing timelineElements".into()))?,
        "timelineElements",
        MAX_CAPTURE_ELEMENTS as usize,
    )?;
    let mut timeline_elements = Vec::with_capacity(els_arr.len());
    for item in els_arr {
        let em = req_obj(item, "timelineElement")?;
        let initial_q = match em.get("q") {
            None | Some(Value::Null) => None,
            Some(qv) => Some(parse_i32_array::<5>(qv, "timelineElement.q")?),
        };
        timeline_elements.push(TimelineElement {
            id: req_u32(em, "id")?,
            static_name: opt_str(em, "name")?,
            initial_q,
        });
    }

    let fr_arr = req_arr(
        root.get("timelineFrames")
            .ok_or_else(|| CaptureError::InvalidPayload("missing timelineFrames".into()))?,
        "timelineFrames",
        MAX_CAPTURE_FRAMES as usize,
    )?;
    let mut timeline_frames = Vec::with_capacity(fr_arr.len());
    for item in fr_arr {
        let pair = req_arr(item, "timelineFrame", 2)?;
        if pair.len() != 2 {
            return Err(CaptureError::InvalidPayload(
                "timelineFrame must be [relMs, deltas]".into(),
            ));
        }
        let rel_ms = pair[0]
            .as_f64()
            .filter(|n| n.is_finite())
            .ok_or_else(|| CaptureError::InvalidPayload("invalid timelineFrame relMs".into()))?;
        let d_arr = req_arr(
            &pair[1],
            "timelineFrame.deltas",
            MAX_CAPTURE_ELEMENTS as usize,
        )?;
        let mut deltas = Vec::with_capacity(d_arr.len());
        for d in d_arr {
            let tuple = req_arr(d, "timelineDelta", 4)?;
            if tuple.len() != 4 {
                return Err(CaptureError::InvalidPayload(
                    "timelineDelta must have 4 fields".into(),
                ));
            }
            let id = u32::try_from(
                tuple[0]
                    .as_u64()
                    .ok_or_else(|| CaptureError::InvalidPayload("delta id must be u32".into()))?,
            )
            .map_err(|_| CaptureError::InvalidPayload("delta id overflows u32".into()))?;
            let mask_u64 = tuple[1]
                .as_u64()
                .ok_or_else(|| CaptureError::InvalidPayload("delta mask must be u8".into()))?;
            if mask_u64 > 0x1F {
                return Err(CaptureError::InvalidPayload(
                    "delta mask exceeds 5 bits".into(),
                ));
            }
            let mask = mask_u64 as u8;
            let jump = tuple[2]
                .as_u64()
                .ok_or_else(|| CaptureError::InvalidPayload("delta jump must be 0 or 1".into()))?
                != 0;
            let packed = req_arr(&tuple[3], "timelineDelta.values", 5)?;
            if packed.len() != mask.count_ones() as usize {
                return Err(CaptureError::InvalidPayload(
                    "timelineDelta value count does not match mask popcount".into(),
                ));
            }
            let mut values = [0i32; 5];
            let mut pi = 0usize;
            for (bit, slot) in values.iter_mut().enumerate() {
                if mask & (1 << bit) != 0 {
                    let raw = packed[pi].as_i64().ok_or_else(|| {
                        CaptureError::InvalidPayload("timelineDelta value must be integer".into())
                    })?;
                    *slot = i32::try_from(raw).map_err(|_| {
                        CaptureError::InvalidPayload("timelineDelta value overflows i32".into())
                    })?;
                    pi += 1;
                }
            }
            deltas.push(TimelineDelta {
                id,
                mask,
                values,
                jump,
            });
        }
        timeline_frames.push(TimelineFrame { rel_ms, deltas });
    }

    let semantic = semantic_snapshot_from_json(
        root.get("semantic")
            .ok_or_else(|| CaptureError::InvalidPayload("missing semantic".into()))?,
    )?;
    let sd_arr = req_arr(
        root.get("semanticDeltas")
            .ok_or_else(|| CaptureError::InvalidPayload("missing semanticDeltas".into()))?,
        "semanticDeltas",
        MAX_SEMANTIC_DELTAS as usize,
    )?;
    let mut semantic_deltas = Vec::with_capacity(sd_arr.len());
    for item in sd_arr {
        semantic_deltas.push(semantic_delta_from_json(item)?);
    }

    let iv_arr = req_arr(
        root.get("frameIntervals")
            .ok_or_else(|| CaptureError::InvalidPayload("missing frameIntervals".into()))?,
        "frameIntervals",
        MAX_FRAME_INTERVALS,
    )?;
    let mut frame_intervals = Vec::with_capacity(iv_arr.len());
    for item in iv_arr {
        let pair = req_arr(item, "frameInterval", 2)?;
        if pair.len() != 2 {
            return Err(CaptureError::InvalidPayload(
                "frameInterval must be [frameIndex, dtMs]".into(),
            ));
        }
        let frame_index = pair[0].as_u64().ok_or_else(|| {
            CaptureError::InvalidPayload("frameInterval frameIndex must be u64".into())
        })?;
        let dt = pair[1]
            .as_f64()
            .filter(|n| n.is_finite() && *n >= 0.0)
            .ok_or_else(|| CaptureError::InvalidPayload("invalid frameInterval dtMs".into()))?;
        frame_intervals.push(FrameIntervalSample {
            frame_index,
            dt_ms: dt as f32,
        });
    }

    let surface_counts = match root.get("surfaceCounts") {
        None | Some(Value::Null) => None,
        Some(sv) => {
            let sm = req_obj(sv, "surfaceCounts")?;
            Some(ObservedSurfaceCounts {
                redraws: req_u64(sm, "redraws")?,
                unpaced: req_u64(sm, "unpaced")?,
                presents: req_u64(sm, "presents")?,
                skipped: req_u64(sm, "skipped")?,
                occluded: req_u64(sm, "occluded")?,
                timeouts: req_u64(sm, "timeouts")?,
                outdated: req_u64(sm, "outdated")?,
                configures: req_u64(sm, "configures")?,
            })
        }
    };

    let po_arr = req_arr(
        root.get("perfObservations")
            .ok_or_else(|| CaptureError::InvalidPayload("missing perfObservations".into()))?,
        "perfObservations",
        MAX_PERF_OBSERVATIONS,
    )?;
    let mut perf_observations = Vec::with_capacity(po_arr.len());
    for item in po_arr {
        let pm = req_obj(item, "perfObservation")?;
        let value_ms =
            match pm.get("ms") {
                None | Some(Value::Null) => None,
                Some(mv) => Some(mv.as_f64().filter(|n| n.is_finite()).ok_or_else(|| {
                    CaptureError::InvalidPayload("invalid perfObservation.ms".into())
                })? as f32),
            };
        perf_observations.push(PerfObservation {
            frame_index: req_u32(pm, "f")?,
            kind: req_str(pm, "k")?,
            value_ms,
            detail_code: req_str(pm, "d")?,
        });
    }

    let ev_arr = req_arr(
        root.get("observedEvents")
            .ok_or_else(|| CaptureError::InvalidPayload("missing observedEvents".into()))?,
        "observedEvents",
        MAX_OBSERVED_EVENTS,
    )?;
    let mut observed_events = Vec::with_capacity(ev_arr.len());
    for item in ev_arr {
        let tuple = req_arr(item, "observedEvent", 4)?;
        if tuple.len() != 4 {
            return Err(CaptureError::InvalidPayload(
                "observedEvent must have 4 fields".into(),
            ));
        }
        let frame_index =
            u32::try_from(tuple[0].as_u64().ok_or_else(|| {
                CaptureError::InvalidPayload("event frameIndex must be u32".into())
            })?)
            .map_err(|_| CaptureError::InvalidPayload("event frameIndex overflows u32".into()))?;
        let tag = tuple[1]
            .as_str()
            .ok_or_else(|| CaptureError::InvalidPayload("event kind must be string".into()))?;
        let a = tuple[2]
            .as_i64()
            .ok_or_else(|| CaptureError::InvalidPayload("event arg0 must be integer".into()))?;
        let b = tuple[3]
            .as_i64()
            .ok_or_else(|| CaptureError::InvalidPayload("event arg1 must be integer".into()))?;
        let kind = match tag {
            "ptr_btn" => ObservedEventKind::PointerButton { pressed: a != 0 },
            "ptr_move" => ObservedEventKind::PointerMove,
            "wheel" => ObservedEventKind::Wheel,
            "touch" => ObservedEventKind::Touch,
            "gesture" => ObservedEventKind::Gesture,
            "focused" => ObservedEventKind::Focused(a != 0),
            "occluded" => ObservedEventKind::Occluded(a != 0),
            "resized" => ObservedEventKind::Resized {
                width: u32::try_from(a)
                    .map_err(|_| CaptureError::InvalidPayload("bad resized width".into()))?,
                height: u32::try_from(b)
                    .map_err(|_| CaptureError::InvalidPayload("bad resized height".into()))?,
            },
            "scale" => ObservedEventKind::ScaleFactorChanged {
                scale_q: u32::try_from(a)
                    .map_err(|_| CaptureError::InvalidPayload("bad scale_q".into()))?,
            },
            "close_req" => ObservedEventKind::CloseRequested,
            other => {
                return Err(CaptureError::InvalidPayload(format!(
                    "unknown observedEvent kind {other:?}"
                )));
            }
        };
        observed_events.push(ObservedEvent { frame_index, kind });
    }

    let uf_arr = req_arr(
        root.get("unsupportedFeatures")
            .ok_or_else(|| CaptureError::InvalidPayload("missing unsupportedFeatures".into()))?,
        "unsupportedFeatures",
        MAX_UNSUPPORTED_FEATURES,
    )?;
    let mut unsupported_features = Vec::with_capacity(uf_arr.len());
    for item in uf_arr {
        let um = req_obj(item, "unsupportedFeature")?;
        let sample_capture_id =
            match um.get("sampleId") {
                None | Some(Value::Null) => None,
                Some(sv) => {
                    let n = sv.as_u64().ok_or_else(|| {
                        CaptureError::InvalidPayload("sampleId must be u32".into())
                    })?;
                    Some(u32::try_from(n).map_err(|_| {
                        CaptureError::InvalidPayload("sampleId overflows u32".into())
                    })?)
                }
            };
        unsupported_features.push(UnsupportedFeature {
            feature: req_str(um, "feature")?,
            count: req_u32(um, "count")?,
            sample_capture_id,
        });
    }

    Ok(Runecap {
        schema_version,
        capture_kind,
        exact_replay_supported,
        identity,
        privacy,
        coverage,
        truncation,
        timeline_elements,
        timeline_frames,
        semantic,
        semantic_deltas,
        frame_intervals,
        surface_counts,
        perf_observations,
        observed_events,
        unsupported_features,
    })
}

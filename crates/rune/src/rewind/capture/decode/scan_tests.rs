use super::tests::make_runtime;
use super::*;

fn pack_raw_runecap_for_test(
    raw: &[u8],
    flags: u16,
    frame_count: u32,
    element_count: u32,
    semantic_node_count: u32,
    semantic_delta_count: u32,
) -> Vec<u8> {
    let mut prefix = [0u8; 36];
    prefix[0..8].copy_from_slice(RUNECAP_MAGIC);
    prefix[8..10].copy_from_slice(&RUNECAP_VERSION.to_le_bytes());
    prefix[10..12].copy_from_slice(&flags.to_le_bytes());
    prefix[12..16].copy_from_slice(&(raw.len() as u32).to_le_bytes());
    prefix[16..20].copy_from_slice(&frame_count.to_le_bytes());
    prefix[20..24].copy_from_slice(&element_count.to_le_bytes());
    prefix[24..28].copy_from_slice(&semantic_node_count.to_le_bytes());
    prefix[28..32].copy_from_slice(&semantic_delta_count.to_le_bytes());
    let mut hasher = rune_core::blake3::Hasher::new();
    hasher.update(&prefix);
    hasher.update(raw);
    let mut out = Vec::with_capacity(RUNECAP_HEADER_LEN + raw.len());
    out.extend_from_slice(&prefix);
    out.extend_from_slice(hasher.finalize().as_bytes());
    out.extend_from_slice(raw);
    out
}

#[test]
fn decode_rejects_crafted_payloads_and_skips_unknown_keys_without_dom() {
    let mut rt = make_runtime(true);
    rt.update(|s, tx| {
        s.y = 48.0;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);

    let (orig_cap, valid_bytes) =
        freeze_from_runtime(&rt, None, 2, &CaptureOptions::default()).expect("freeze");
    let header = read_header(&valid_bytes, MAX_DECODE_BYTES).expect("header");
    let base_json = std::str::from_utf8(&valid_bytes[RUNECAP_HEADER_LEN..]).expect("utf8");

    // 1. Huge unknown array is skipped cleanly with zero DOM tree allocation.
    let mut with_extra = String::with_capacity(base_json.len() + 220_000);
    with_extra.push_str(&base_json[..base_json.len() - 1]);
    with_extra.push_str(",\"unknownJunk\":[");
    for i in 0..100_000 {
        if i > 0 {
            with_extra.push(',');
        }
        with_extra.push('0');
    }
    with_extra.push_str("]}");
    let extra_packed = pack_raw_runecap_for_test(
        with_extra.as_bytes(),
        header.flags,
        header.frame_count,
        header.element_count,
        header.semantic_node_count,
        header.semantic_delta_count,
    );
    assert_eq!(
        decode_runecap(&extra_packed).expect("skip unknown array"),
        orig_cap
    );

    // 2. Deeply nested unknown value exceeding MAX_JSON_DEPTH is rejected.
    let mut deep = String::from(&base_json[..base_json.len() - 1]);
    deep.push_str(",\"deep\":");
    for _ in 0..=decode::MAX_JSON_DEPTH {
        deep.push('[');
    }
    for _ in 0..=decode::MAX_JSON_DEPTH {
        deep.push(']');
    }
    deep.push('}');
    let deep_packed = pack_raw_runecap_for_test(
        deep.as_bytes(),
        header.flags,
        header.frame_count,
        header.element_count,
        header.semantic_node_count,
        header.semantic_delta_count,
    );
    match decode_runecap(&deep_packed) {
        Err(CaptureError::InvalidPayload(msg)) => {
            assert!(msg.contains("nesting depth"), "unexpected message: {msg}");
        }
        other => panic!("expected InvalidPayload(nesting depth), got {other:?}"),
    }

    // 3. Delta referencing an element ID outside timelineElements is rejected in both key orders.
    let mut val: serde_json::Value = serde_json::from_str(base_json).expect("json");
    val["timelineFrames"] = serde_json::json!([[0.0, [[999_999, 1, 0, [42]]]]]);
    let bad_delta_raw = serde_json::to_vec(&val).expect("serialize");
    let bad_delta_packed = pack_raw_runecap_for_test(
        &bad_delta_raw,
        header.flags,
        1,
        header.element_count,
        header.semantic_node_count,
        header.semantic_delta_count,
    );
    match decode_runecap(&bad_delta_packed) {
        Err(CaptureError::InvalidPayload(msg)) => {
            assert!(
                msg.contains("not declared in timelineElements"),
                "unexpected message: {msg}"
            );
        }
        other => panic!("expected InvalidPayload(undeclared id), got {other:?}"),
    }

    // Reversed key order: `timelineFrames` precedes `timelineElements`.
    let mut obj = val.as_object().expect("obj").clone();
    obj.remove("timelineFrames");
    let rest_raw = serde_json::to_string(&serde_json::Value::Object(obj)).expect("rest");
    let reversed = format!(
        "{{\"timelineFrames\":[[0.0,[[999999,1,0,[42]]]]],{}",
        &rest_raw[1..]
    );
    let rev_packed = pack_raw_runecap_for_test(
        reversed.as_bytes(),
        header.flags,
        1,
        header.element_count,
        header.semantic_node_count,
        header.semantic_delta_count,
    );
    match decode_runecap(&rev_packed) {
        Err(CaptureError::InvalidPayload(msg)) => {
            assert!(
                msg.contains("not declared in timelineElements"),
                "unexpected message: {msg}"
            );
        }
        other => panic!("expected InvalidPayload(undeclared id reversed), got {other:?}"),
    }

    // 4. Oversized frameIntervals (> MAX_FRAME_INTERVALS) is rejected during streaming parse.
    let mut over_iv: serde_json::Value = serde_json::from_str(base_json).expect("json");
    let ivs: Vec<serde_json::Value> = (0..=MAX_FRAME_INTERVALS)
        .map(|i| serde_json::json!([i, 16.6]))
        .collect();
    over_iv["frameIntervals"] = serde_json::Value::Array(ivs);
    let over_iv_raw = serde_json::to_vec(&over_iv).expect("serialize");
    let over_iv_packed = pack_raw_runecap_for_test(
        &over_iv_raw,
        header.flags,
        header.frame_count,
        header.element_count,
        header.semantic_node_count,
        header.semantic_delta_count,
    );
    assert!(matches!(
        decode_runecap(&over_iv_packed),
        Err(CaptureError::InvalidPayload(_))
    ));

    // 5. Non-finite f64 (`1e400`) and f32 overflow (`1e300`) are rejected.
    let inf_f64 = base_json.replacen("\"observedWindowSecs\":", "\"observedWindowSecs\":1e400,\"_ignored\":", 1);
    let inf_f64_packed = pack_raw_runecap_for_test(
        inf_f64.as_bytes(),
        header.flags,
        header.frame_count,
        header.element_count,
        header.semantic_node_count,
        header.semantic_delta_count,
    );
    assert!(matches!(
        decode_runecap(&inf_f64_packed),
        Err(CaptureError::InvalidPayload(_))
    ));

    let inf_f32 = base_json.replacen("\"deviceScale\":", "\"deviceScale\":1e300,\"_ignored\":", 1);
    let inf_f32_packed = pack_raw_runecap_for_test(
        inf_f32.as_bytes(),
        header.flags,
        header.frame_count,
        header.element_count,
        header.semantic_node_count,
        header.semantic_delta_count,
    );
    assert!(matches!(
        decode_runecap(&inf_f32_packed),
        Err(CaptureError::InvalidPayload(_))
    ));

    // 6. Duplicate object key is rejected.
    let dup = format!(
        "{},\"captureKind\":\"observed_diagnostic\"}}",
        &base_json[..base_json.len() - 1]
    );
    let dup_packed = pack_raw_runecap_for_test(
        dup.as_bytes(),
        header.flags,
        header.frame_count,
        header.element_count,
        header.semantic_node_count,
        header.semantic_delta_count,
    );
    assert!(matches!(
        decode_runecap(&dup_packed),
        Err(CaptureError::InvalidPayload(_))
    ));

    // 7. `format_summary` escapes terminal control characters from untrusted metadata fields.
    let mut ctrl_cap = orig_cap;
    ctrl_cap.capture_kind = "obs\x1b[31m".into();
    ctrl_cap.identity.build_id = Some("rev\u{9b}2J\r\nforged".into());
    let summary = ctrl_cap.format_summary();
    for forbidden in ['\x1b', '\u{9b}', '\r'] {
        assert!(
            !summary.contains(forbidden),
            "format_summary leaked control char {forbidden:?}"
        );
    }
    assert!(summary.contains("\\u{1b}"));
    assert!(summary.contains("\\u{9b}"));
}

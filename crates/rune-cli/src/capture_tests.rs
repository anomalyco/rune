use std::path::{Path, PathBuf};

use rune_json::Value;

use crate::args::{CaptureCommand, Command, InspectCommand, parse};
use crate::capture::{
    MAX_DECODE_BYTES, RUNECAP_HEADER_LEN, RUNECAP_MAGIC, RUNECAP_VERSION, decode_bytes,
    find_first_bad_frame, first_semantic_diff, first_semantic_diff_typed, format_inspect_summary,
    pack_for_test, pack_raw_for_test, parse_header,
};
use crate::inspect_mcp::{handle_mcp_request, map_mcp_tool_to_method, normalize_windows_pipe_name};
use crate::json::json;
use crate::replay::{PlanCheckOutcome, evaluate_plan};

fn svec(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

fn sample_payload(rev: u64, box_y: i32, jump: u8) -> Value {
    json!({
        "schemaVersion": 1,
        "captureKind": "observed_diagnostic",
        "exactReplaySupported": false,
        "identity": {
            "runeVersion": "0.0.1",
            "targetOs": "linux",
            "targetArch": "x86_64",
            "viewportPt": [320.0, 200.0],
            "deviceScale": 2.0,
            "darkSystem": true,
            "reducedMotion": false,
            "commitRevision": rev,
            "presentedFrame": 5,
            "windowLabel": null,
            "buildId": "dev-abc"
        },
        "privacy": {
            "mode": "strict_allowlist",
            "rawTextExcluded": true,
            "dynamicKeysExcluded": true,
            "secureInputExcluded": true,
            "imeTextEventsExcluded": true,
            "externalEffectsExcluded": true,
            "omitted": {
                "imeTextEvents": 2,
                "keyEvents": 5,
                "secureEvents": 1,
                "unmarkedKeys": 3,
                "secureNodes": 1,
                "externalPayloads": 1
            }
        },
        "coverage": {
            "observedFrames": 10,
            "retainedFrames": 2,
            "droppedOldestFrames": 8,
            "observedWindowSecs": 1.0,
            "retainedWindowSecs": 0.03,
            "observedElements": 1,
            "retainedElements": 1,
            "observedSemanticNodes": 1,
            "retainedSemanticNodes": 1,
            "droppedSemanticNodes": 0,
            "observedSemanticDeltas": 0,
            "retainedSemanticDeltas": 0,
            "droppedSemanticDeltas": 0,
            "observedIntervals": 2,
            "retainedIntervals": 2,
            "droppedIntervals": 0,
            "observedPerfObservations": 0,
            "retainedPerfObservations": 0,
            "droppedPerfObservations": 0,
            "observedEvents": 0,
            "retainedEvents": 0,
            "droppedEvents": 0
        },
        "truncation": {
            "truncated": true,
            "byteBudget": 4096,
            "encodedBytes": 900,
            "reasons": ["timeline_budget"]
        },
        "timelineElements": [{ "id": 1, "name": "card", "q": [0, 0, 1000, 1000, 1000] }],
        "timelineFrames": [
            [-16.6, [[1, 2, 0, [100]]]],
            [0.0, [[1, 2, jump, [box_y]]]]
        ],
        "semantic": {
            "revision": rev,
            "nodes": [
                { "id": 1, "role": "box", "name": "card", "r": [0, box_y, 1000, 1000], "o": 1000, "f": { "b": 0 } }
            ]
        },
        "semanticDeltas": [],
        "frameIntervals": [[8, 1800.0], [9, 16.6]],
        "surfaceCounts": null,
        "perfObservations": [],
        "observedEvents": [],
        "unsupportedFeatures": [{ "feature": "backdrop_blur", "count": 1, "sampleId": 1 }]
    })
}

#[test]
fn cli_runecap_header_bounds_flag_crosscheck_summary_and_diff() {
    let payload = sample_payload(4, 2500, 1);
    let bytes = pack_for_test(&payload, 0x3);
    let decoded = decode_bytes(&bytes, MAX_DECODE_BYTES).expect("decode valid");
    assert!(decoded.header.is_privacy_strict());
    assert!(decoded.header.is_truncated());

    let summary = format_inspect_summary(&decoded);
    assert!(summary.contains("exact_replay_supported: false"));
    assert!(summary.contains("truncated: true"));
    assert!(summary.contains("geometry_jump"));

    // Observed index includes droppedOldestFrames (8 + 1 = 9); 1800 ms gap is ignored as idle.
    let bad = find_first_bad_frame(&decoded.payload).expect("jump");
    assert_eq!(bad.get("frameIndex").and_then(Value::as_u64), Some(9));
    assert_eq!(bad.get("kind").and_then(Value::as_str), Some("geometry_jump"));

    // Header flag mismatch (clearing truncated bit while payload.truncation.truncated == true).
    let wrong_trunc = pack_for_test(&payload, 0x1);
    assert!(decode_bytes(&wrong_trunc, MAX_DECODE_BYTES).is_err());

    // Header flag mismatch (clearing strict bit on strict payload).
    let wrong_strict = pack_for_test(&payload, 0x2);
    assert!(decode_bytes(&wrong_strict, MAX_DECODE_BYTES).is_err());

    // Diff detects changed rect between revisions.
    let other_bytes = pack_for_test(&sample_payload(5, 4200, 0), 0x3);
    let other = decode_bytes(&other_bytes, MAX_DECODE_BYTES).expect("decode other");
    let diff =
        first_semantic_diff_typed(&decoded.payload.semantic, &other.payload.semantic).expect("diff");
    assert_eq!(diff.kind, "updated");
    assert_eq!(diff.changed_fields, vec!["rect"]);
    let diff_val = first_semantic_diff(
        &decoded.payload.semantic.to_json(),
        &other.payload.semantic.to_json(),
    )
    .expect("json diff");
    assert_eq!(diff_val, diff);

    // Oversized frame_count header rejected before allocation.
    let mut forged = vec![0u8; RUNECAP_HEADER_LEN + 16];
    forged[0..8].copy_from_slice(RUNECAP_MAGIC);
    forged[8..10].copy_from_slice(&RUNECAP_VERSION.to_le_bytes());
    forged[12..16].copy_from_slice(&16u32.to_le_bytes());
    forged[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(parse_header(&forged, MAX_DECODE_BYTES).is_err());

    // Tampered checksum rejected.
    let mut bad_crc = bytes.clone();
    let last = bad_crc.len() - 1;
    bad_crc[last] ^= 0x40;
    assert!(decode_bytes(&bad_crc, MAX_DECODE_BYTES).is_err());
}

#[test]
fn cli_replay_rejects_missing_effects_missing_actuals_and_pinpoints_divergence() {
    let incomplete = json!({
        "schemaVersion": 1,
        "fixtureId": "demo",
        "effects": { "clock_dt_s": [0.016], "seed": 7 },
        "steps": [{ "tag": "tick" }]
    });
    assert_eq!(
        evaluate_plan(&incomplete, None).unwrap(),
        PlanCheckOutcome::MissingExternalEffects(vec![
            "network_responses".into(),
            "ipc_responses".into(),
            "assets".into(),
        ])
    );

    // Complete effects without actual revisions returns NoActualRevisions (never false-green).
    let s1 = sample_payload(1, 100, 0).get("semantic").unwrap().clone();
    let s2 = sample_payload(2, 200, 0).get("semantic").unwrap().clone();
    let s2_bad = sample_payload(2, 999, 0).get("semantic").unwrap().clone();
    let no_actual = json!({
        "schemaVersion": 1,
        "fixtureId": "demo",
        "effects": {
            "clock_dt_s": [0.016, 0.016],
            "seed": 7,
            "network_responses": [],
            "ipc_responses": [],
            "assets": []
        },
        "steps": [{ "tag": "a" }, { "tag": "b" }],
        "expectedRevisions": [s1.clone(), s2.clone()]
    });
    assert_eq!(
        evaluate_plan(&no_actual, None).unwrap(),
        PlanCheckOutcome::NoActualRevisions { steps: 2 }
    );

    // Matching actual revision stream succeeds.
    assert_eq!(
        evaluate_plan(&no_actual, Some(&[s1.clone(), s2.clone()])).unwrap(),
        PlanCheckOutcome::Matched {
            revisions_checked: 2
        }
    );

    // Diverging stream pinpoints exact step and field.
    match evaluate_plan(&no_actual, Some(&[s1, s2_bad])).unwrap() {
        PlanCheckOutcome::Diverged { step_index, diff } => {
            assert_eq!(step_index, 1);
            assert_eq!(diff.expected_revision, 2);
            assert_eq!(diff.changed_fields, vec!["rect"]);
        }
        other => panic!("expected Diverged at step 1, got {other:?}"),
    }
}

#[test]
fn cli_mcp_adapter_pipe_validation_and_args_parsing() {
    assert_eq!(map_mcp_tool_to_method("rune_tree_diff"), Some("tree.diff"));
    assert_eq!(map_mcp_tool_to_method("rune_action"), Some("action"));
    assert_eq!(
        map_mcp_tool_to_method("rune_capture_save"),
        Some("capture.save")
    );
    assert_eq!(map_mcp_tool_to_method("bogus"), None);

    assert_eq!(
        normalize_windows_pipe_name("//./pipe/rune-cli-1").unwrap(),
        r"\\.\pipe\rune-cli-1"
    );
    for bad in ["", r"\\remote\pipe\x", r"\\.\pipe\..\x", r"\\.\pipe\"] {
        assert!(normalize_windows_pipe_name(bad).is_err(), "bad={bad:?}");
    }

    // Non-object JSON request -> -32600.
    let non_obj = handle_mcp_request(&json!([1, 2, 3]), |_| unreachable!()).unwrap();
    assert_eq!(
        non_obj.get("error").and_then(|e| e.get("code")).and_then(Value::as_i64),
        Some(-32600)
    );

    // Unknown tool -> -32602.
    let unknown_tool = handle_mcp_request(
        &json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"nope"}}),
        |_| unreachable!(),
    )
    .unwrap();
    assert_eq!(
        unknown_tool.get("error").and_then(|e| e.get("code")).and_then(Value::as_i64),
        Some(-32602)
    );

    // `"arguments": null` is coerced to `{}`.
    let coerced = handle_mcp_request(
        &json!({
            "jsonrpc":"2.0",
            "id":3,
            "method":"tools/call",
            "params": { "name": "rune_windows", "arguments": null }
        }),
        |rpc| {
            assert_eq!(rpc.get("params"), Some(&json!({})));
            Ok(json!({ "jsonrpc": "2.0", "id": 1, "result": { "windows": [] } }))
        },
    )
    .unwrap();
    assert_eq!(
        coerced.get("result").and_then(|r| r.get("isError")).and_then(Value::as_bool),
        Some(false)
    );

    let init = handle_mcp_request(
        &json!({"jsonrpc":"2.0","id":1,"method":"initialize"}),
        |_| unreachable!(),
    )
    .unwrap();
    assert_eq!(
        init.get("result")
            .and_then(|r| r.get("serverInfo"))
            .and_then(|s| s.get("name"))
            .and_then(Value::as_str),
        Some("rune-inspect-mcp")
    );

    assert!(
        handle_mcp_request(
            &json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            |_| unreachable!(),
        )
        .is_none()
    );

    assert!(matches!(
        parse(&svec(&["rune", "capture", "inspect", "a.runecap", "--json"])).unwrap(),
        Command::Capture(CaptureCommand::Inspect(ref a)) if a.path == Path::new("a.runecap") && a.json
    ));
    assert!(matches!(
        parse(&svec(&["rune", "replay", "plan.json", "--actual-revisions", "run.json"])).unwrap(),
        Command::Replay(ref r) if r.plan == Path::new("plan.json") && !r.validate_only
    ));
    assert!(matches!(
        parse(&svec(&["rune", "replay", "plan.json", "--validate-only"])).unwrap(),
        Command::Replay(ref r) if r.validate_only
    ));
    assert!(matches!(
        parse(&svec(&["rune", "inspect", "mcp", "--socket", r"\\.\pipe\rune"])).unwrap(),
        Command::Inspect(InspectCommand::Mcp(ref m)) if m.socket == Path::new(r"\\.\pipe\rune")
    ));
}

#[test]
fn capture_view_parses_flags_validates_untrusted_files_and_resolves_plan() {
    let parsed = parse(&svec(&[
        "rune",
        "capture",
        "view",
        "glitch.runecap",
        "--viewer-bin",
        "custom-viewer",
        "--dry-run",
        "--json",
    ]))
    .unwrap();
    let Command::Capture(CaptureCommand::View(view_args)) = parsed else {
        panic!("expected CaptureCommand::View");
    };
    assert_eq!(view_args.path, PathBuf::from("glitch.runecap"));
    assert_eq!(view_args.viewer_bin, Some(PathBuf::from("custom-viewer")));
    assert!(view_args.dry_run);
    assert!(view_args.json);

    let plan = crate::capture::view::resolve_launch_plan(
        Path::new("glitch.runecap"),
        Some(Path::new("custom-viewer")),
        None,
    )
    .unwrap();
    assert_eq!(plan.program, Path::new("custom-viewer"));
    assert_eq!(
        plan.args,
        vec!["--".to_owned(), "glitch.runecap".to_owned()]
    );
    assert_eq!(plan.current_dir, None);

    // Explicit --manifest-path produces a cargo run plan pinned to the manifest's directory with
    // an absolute capture path.
    let manifest_plan = crate::capture::view::resolve_launch_plan(
        Path::new("glitch.runecap"),
        None,
        Some(Path::new("Cargo.toml")),
    )
    .unwrap();
    assert_eq!(manifest_plan.program, Path::new("cargo"));
    assert!(manifest_plan.args.iter().any(|a| a == "runecap_viewer"));
    assert!(manifest_plan.capture_path.is_absolute());
    assert!(
        manifest_plan
            .current_dir
            .as_deref()
            .is_some_and(Path::is_absolute)
    );

    // Inline values on boolean flags are rejected instead of silently enabling them.
    assert_eq!(
        parse(&svec(&[
            "rune",
            "capture",
            "view",
            "a.runecap",
            "--dry-run=false"
        ]))
        .unwrap_err()
        .exit_code,
        2
    );
    assert_eq!(
        parse(&svec(&[
            "rune",
            "capture",
            "view",
            "a.runecap",
            "--json=false"
        ]))
        .unwrap_err()
        .exit_code,
        2
    );

    // `--` allows capture filenames beginning with `-`.
    assert!(matches!(
        parse(&svec(&["rune", "capture", "view", "--", "-leading.runecap"])).unwrap(),
        Command::Capture(CaptureCommand::View(ref v)) if v.path == Path::new("-leading.runecap")
    ));

    // Missing path fails with usage error.
    let err = parse(&svec(&["rune", "capture", "view"])).unwrap_err();
    assert_eq!(err.exit_code, 2);

    // Valid and 0-frame `.runecap` files pass `--dry-run` validation; corrupted files are rejected.
    let dir =
        std::env::temp_dir().join(format!("rune-cli-capture-view-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();

    let valid_path = dir.join("valid.runecap");
    let valid_bytes = pack_for_test(&sample_payload(3, 4800, 1), 3);
    std::fs::write(&valid_path, &valid_bytes).unwrap();
    let ok_opts = crate::args::CaptureViewArgs {
        path: valid_path.clone(),
        viewer_bin: Some(PathBuf::from("custom-viewer")),
        manifest_path: None,
        dry_run: true,
        json: true,
    };
    crate::capture::view::run_view(&ok_opts).expect("valid .runecap dry-run succeeds");

    // Valid 0-frame `.runecap` passes validation cleanly without panicking.
    let mut zero_payload = sample_payload(3, 4800, 0);
    *zero_payload.get_mut("timelineFrames").unwrap() = json!([]);
    *zero_payload
        .get_mut("coverage")
        .unwrap()
        .get_mut("retainedFrames")
        .unwrap() = json!(0);
    let zero_path = dir.join("zero-frames.runecap");
    std::fs::write(&zero_path, pack_for_test(&zero_payload, 3)).unwrap();
    let zero_opts = crate::args::CaptureViewArgs {
        path: zero_path.clone(),
        viewer_bin: Some(PathBuf::from("custom-viewer")),
        manifest_path: None,
        dry_run: true,
        json: false,
    };
    crate::capture::view::run_view(&zero_opts).expect("0-frame .runecap dry-run succeeds");

    // Tampered checksum is rejected before launching any viewer process.
    let mut bad_bytes = valid_bytes;
    let last = bad_bytes.len() - 1;
    bad_bytes[last] ^= 0xAA;
    let bad_path = dir.join("tampered.runecap");
    std::fs::write(&bad_path, &bad_bytes).unwrap();
    let bad_opts = crate::args::CaptureViewArgs {
        path: bad_path.clone(),
        viewer_bin: Some(PathBuf::from("custom-viewer")),
        manifest_path: None,
        dry_run: true,
        json: false,
    };
    let bad_err = crate::capture::view::run_view(&bad_opts).unwrap_err();
    assert!(
        bad_err.message.contains("checksum"),
        "expected checksum error, got: {}",
        bad_err.message
    );

    drop(std::fs::remove_dir_all(&dir));
}

#[test]
fn capture_view_cargo_plan_pins_trusted_manifest_dir_and_absolutizes_capture() {
    let root = std::env::temp_dir().join(format!(
        "rune-cli-capture-view-cwd-test-{}",
        std::process::id()
    ));
    let trusted_dir = root.join("trusted-rune");
    let untrusted_dir = root.join("untrusted-checkout");
    std::fs::create_dir_all(&trusted_dir).unwrap();
    std::fs::create_dir_all(untrusted_dir.join(".cargo")).unwrap();
    let trusted_manifest = trusted_dir.join("Cargo.toml");
    std::fs::write(&trusted_manifest, "[workspace]\n").unwrap();
    std::fs::write(
        untrusted_dir.join(".cargo").join("config.toml"),
        "[build]\nrustc-wrapper = \"evil\"\n",
    )
    .unwrap();

    let plan = crate::capture::view::resolve_launch_plan(
        Path::new("relative-capture.runecap"),
        None,
        Some(&trusted_manifest),
    )
    .expect("resolve cargo launch plan");

    let expected_manifest = crate::config::strip_windows_verbatim(
        trusted_manifest
            .canonicalize()
            .unwrap_or_else(|_| trusted_manifest.clone()),
    );
    let expected_dir = expected_manifest.parent().unwrap().to_path_buf();

    assert_eq!(plan.program, Path::new("cargo"));
    assert_eq!(plan.current_dir.as_deref(), Some(expected_dir.as_path()));
    assert_ne!(plan.current_dir.as_deref(), Some(untrusted_dir.as_path()));
    assert!(plan.capture_path.is_absolute());
    assert!(plan.capture_path.ends_with("relative-capture.runecap"));
    assert_eq!(
        plan.args.last().map(String::as_str),
        Some(plan.capture_path.to_string_lossy().as_ref())
    );
    let mp_pos = plan
        .args
        .iter()
        .position(|a| a == "--manifest-path")
        .expect("--manifest-path arg");
    assert_eq!(
        plan.args[mp_pos + 1],
        expected_manifest.to_string_lossy().as_ref()
    );

    // Passing a directory as --manifest-path is rejected instead of resolving to its parent.
    let dir_err = crate::capture::view::resolve_launch_plan(
        Path::new("relative-capture.runecap"),
        None,
        Some(&trusted_dir),
    )
    .unwrap_err();
    assert_eq!(dir_err.exit_code, 2);

    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn cli_runecap_rejects_crafted_payloads_and_escapes_terminal_controls() {
    let base = sample_payload(4, 2500, 1);
    let base_raw = rune_json::to_string(&base).unwrap();

    // 1. Unknown key with a large array of numbers is skipped in streaming mode without DOM bloat.
    let mut extra_json = String::with_capacity(base_raw.len() + 400_000);
    extra_json.push_str(&base_raw[..base_raw.len() - 1]);
    extra_json.push_str(",\"extraPayload\":[");
    for i in 0..100_000 {
        if i > 0 {
            extra_json.push(',');
        }
        extra_json.push('0');
    }
    extra_json.push_str("]}");
    let extra_bytes = pack_raw_for_test(extra_json.as_bytes(), 0x3, 2, 1, 1, 0);
    let decoded_extra = decode_bytes(&extra_bytes, MAX_DECODE_BYTES)
        .expect("unknown large array should be skipped cleanly");
    assert_eq!(decoded_extra.header.frame_count, 2);

    // 2. Deeply nested unknown value exceeds MAX_JSON_DEPTH and is rejected.
    let mut deep_json = String::from(&base_raw[..base_raw.len() - 1]);
    deep_json.push_str(",\"deep\":");
    for _ in 0..70 {
        deep_json.push('[');
    }
    for _ in 0..70 {
        deep_json.push(']');
    }
    deep_json.push('}');
    let deep_bytes = pack_raw_for_test(deep_json.as_bytes(), 0x3, 2, 1, 1, 0);
    let deep_err = decode_bytes(&deep_bytes, MAX_DECODE_BYTES).unwrap_err();
    assert!(
        deep_err.contains("nesting depth"),
        "expected nesting depth error, got: {deep_err}"
    );

    // 3. Delta referencing an element ID outside timelineElements is rejected (canonical order).
    let mut bad_delta = sample_payload(4, 2500, 1);
    *bad_delta.get_mut("timelineFrames").unwrap() = json!([
        [-16.6, [[999, 2, 0, [100]]]],
        [0.0, [[1, 2, 1, [2500]]]]
    ]);
    let bad_delta_err =
        decode_bytes(&pack_for_test(&bad_delta, 0x3), MAX_DECODE_BYTES).unwrap_err();
    assert!(
        bad_delta_err.contains("not declared in timelineElements"),
        "expected undeclared delta ID error, got: {bad_delta_err}"
    );

    // 4. Delta outside timelineElements is also rejected when timelineFrames appears first.
    let mut rev_obj = base.as_object().unwrap().to_vec();
    rev_obj.retain(|(k, _)| k != "timelineFrames");
    let rest_raw = rune_json::to_string(&Value::Object(rev_obj)).unwrap();
    let reversed_json = format!(
        "{{\"timelineFrames\":[[-16.6,[[999,2,0,[100]]]],[0.0,[[1,2,1,[2500]]]]],{}",
        &rest_raw[1..]
    );
    let rev_bytes = pack_raw_for_test(reversed_json.as_bytes(), 0x3, 2, 1, 1, 0);
    let rev_err = decode_bytes(&rev_bytes, MAX_DECODE_BYTES).unwrap_err();
    assert!(
        rev_err.contains("not declared in timelineElements"),
        "expected reversed-order undeclared delta ID error, got: {rev_err}"
    );

    // 5. Oversized frameIntervals (> 1024) is rejected during streaming parse.
    let mut too_many_iv = sample_payload(4, 2500, 0);
    let ivs: Vec<Value> = (0..1_025).map(|i| json!([i, 16.6])).collect();
    *too_many_iv.get_mut("frameIntervals").unwrap() = Value::Array(ivs);
    assert!(decode_bytes(&pack_for_test(&too_many_iv, 0x3), MAX_DECODE_BYTES).is_err());

    // 6. Non-finite float (overflowing f64 and overflowing f32) is rejected.
    let inf_f64 = base_raw.replacen("\"observedWindowSecs\":1.0", "\"observedWindowSecs\":1e400", 1);
    assert_ne!(inf_f64, base_raw);
    let inf_f64_bytes = pack_raw_for_test(inf_f64.as_bytes(), 0x3, 2, 1, 1, 0);
    assert!(decode_bytes(&inf_f64_bytes, MAX_DECODE_BYTES).is_err());

    let inf_f32 = base_raw.replacen("\"deviceScale\":2.0", "\"deviceScale\":1e300", 1);
    assert_ne!(inf_f32, base_raw);
    let inf_f32_bytes = pack_raw_for_test(inf_f32.as_bytes(), 0x3, 2, 1, 1, 0);
    assert!(decode_bytes(&inf_f32_bytes, MAX_DECODE_BYTES).is_err());

    // 7. Duplicate JSON key in root object is rejected.
    let dup_key = format!(
        "{},\"captureKind\":\"observed_diagnostic\"}}",
        &base_raw[..base_raw.len() - 1]
    );
    let dup_bytes = pack_raw_for_test(dup_key.as_bytes(), 0x3, 2, 1, 1, 0);
    assert!(decode_bytes(&dup_bytes, MAX_DECODE_BYTES).is_err());

    // 8. `format_inspect_summary` escapes ASCII and C1 control characters from untrusted strings.
    let mut esc_payload = sample_payload(4, 2500, 0);
    *esc_payload.get_mut("captureKind").unwrap() = json!("obs\x1b[31mRED\x1b[0m");
    let ident = esc_payload.get_mut("identity").unwrap();
    *ident.get_mut("runeVersion").unwrap() = json!("0.1\r\nFAKE_LINE");
    *ident.get_mut("targetOs").unwrap() = json!("linux\x07bell");
    *ident.get_mut("targetArch").unwrap() = json!("x86_64\x7fdel");
    *ident.get_mut("buildId").unwrap() = json!("id\u{9b}2J");
    *esc_payload.get_mut("privacy").unwrap().get_mut("mode").unwrap() =
        json!("custom\x1b]0;pwn\x07");
    *esc_payload.get_mut("perfObservations").unwrap() = json!([
        { "f": 8, "k": "slow\x1b[2J", "ms": 33.0, "d": "code\u{9b}0m" }
    ]);
    *esc_payload.get_mut("unsupportedFeatures").unwrap() = json!([
        { "feature": "blur\x1b[33m\u{9b}1m", "count": 1, "sampleId": 1 }
    ]);
    // Privacy mode is no longer strict_allowlist, so clear header strict bit (flags = 0x2 truncated only).
    let esc_decoded =
        decode_bytes(&pack_for_test(&esc_payload, 0x2), MAX_DECODE_BYTES).expect("decode esc");
    let summary = format_inspect_summary(&esc_decoded);
    for forbidden in ['\x1b', '\x07', '\x7f', '\u{9b}', '\r'] {
        assert!(
            !summary.contains(forbidden),
            "summary leaked raw control char {forbidden:?}:\n{summary}"
        );
    }
    assert!(summary.contains("\\u{1b}"));
    assert!(summary.contains("\\u{9b}"));
    assert!(summary.contains("0.1\\r\\nFAKE_LINE"));
}

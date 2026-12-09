use std::path::PathBuf;

use serde_json::{Value, json};

use crate::args::{CaptureCommand, Command, InspectCommand, parse};
use crate::capture::{
    MAX_DECODE_BYTES, RUNECAP_HEADER_LEN, RUNECAP_MAGIC, RUNECAP_VERSION, decode_bytes,
    find_first_bad_frame, first_semantic_diff, format_inspect_summary, pack_for_test, parse_header,
};
use crate::inspect_mcp::{handle_mcp_request, map_mcp_tool_to_method};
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
            "windowLabel": "main",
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
            "observedIntervals": 1,
            "retainedIntervals": 1,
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
        "frameIntervalsMs": [16.6],
        "surfaceCounts": null,
        "perfObservations": [],
        "observedEvents": [],
        "unsupportedFeatures": [{ "feature": "backdrop_blur", "count": 1, "sampleId": 1 }]
    })
}

#[test]
fn cli_runecap_header_bounds_decode_summary_and_diff() {
    let bytes = pack_for_test(&sample_payload(4, 2500, 1), 0x3);
    let decoded = decode_bytes(&bytes, MAX_DECODE_BYTES).expect("decode valid");
    assert!(decoded.header.is_privacy_strict());
    assert!(decoded.header.is_truncated());

    let summary = format_inspect_summary(&decoded);
    assert!(summary.contains("exact_replay_supported: false"));
    assert!(summary.contains("truncated: true"));
    assert!(summary.contains("geometry_jump"));

    let bad = find_first_bad_frame(&decoded.payload).expect("jump");
    assert_eq!(bad["frameIndex"], 1);
    assert_eq!(bad["kind"], "geometry_jump");

    // Diff detects changed rect between revisions.
    let other = sample_payload(5, 4200, 0);
    let diff = first_semantic_diff(&decoded.payload["semantic"], &other["semantic"]).expect("diff");
    assert_eq!(diff.kind, "updated");
    assert_eq!(diff.changed_fields, vec!["rect"]);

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
fn cli_replay_rejects_missing_effects_and_pinpoints_first_divergence() {
    let incomplete = json!({
        "schemaVersion": 1,
        "fixtureId": "demo",
        "effects": { "clock_dt_s": [0.016], "seed": 7 },
        "steps": [{ "tag": "tick" }]
    });
    assert_eq!(
        evaluate_plan(&incomplete, None, None).unwrap(),
        PlanCheckOutcome::MissingExternalEffects(vec![
            "network_responses".into(),
            "ipc_responses".into(),
            "assets".into(),
        ])
    );

    let s1 = sample_payload(1, 100, 0)["semantic"].clone();
    let s2 = sample_payload(2, 200, 0)["semantic"].clone();
    let s2_bad = sample_payload(2, 999, 0)["semantic"].clone();
    let complete = json!({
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
        "expectedRevisions": [s1.clone(), s2],
        "actualRevisions": [s1, s2_bad]
    });
    match evaluate_plan(&complete, None, None).unwrap() {
        PlanCheckOutcome::Diverged { step_index, diff } => {
            assert_eq!(step_index, 1);
            assert_eq!(diff.expected_revision, 2);
            assert_eq!(diff.changed_fields, vec!["rect"]);
        }
        other => panic!("expected Diverged at step 1, got {other:?}"),
    }
}

#[test]
fn cli_mcp_adapter_and_args_parsing() {
    assert_eq!(map_mcp_tool_to_method("rune_tree_diff"), Some("tree.diff"));
    assert_eq!(map_mcp_tool_to_method("rune_action"), Some("action"));
    assert_eq!(
        map_mcp_tool_to_method("rune_capture_save"),
        Some("capture.save")
    );
    assert_eq!(map_mcp_tool_to_method("bogus"), None);

    let init = handle_mcp_request(
        &json!({"jsonrpc":"2.0","id":1,"method":"initialize"}),
        |_| unreachable!(),
    )
    .unwrap();
    assert_eq!(init["result"]["serverInfo"]["name"], "rune-inspect-mcp");

    assert!(
        handle_mcp_request(
            &json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            |_| unreachable!(),
        )
        .is_none()
    );

    let forwarded = handle_mcp_request(
        &json!({
            "jsonrpc":"2.0",
            "id":9,
            "method":"tools/call",
            "params": {
                "name": "rune_action",
                "arguments": { "revision": 1, "nodeId": 2, "action": "click" }
            }
        }),
        |rpc| {
            assert_eq!(rpc["method"], "action");
            assert_eq!(rpc["params"]["revision"], 1);
            Ok(json!({
                "jsonrpc": "2.0",
                "id": 1,
                "error": { "code": -32007, "message": "stale tree revision" }
            }))
        },
    )
    .unwrap();
    assert_eq!(forwarded["result"]["isError"], true);

    assert!(matches!(
        parse(&svec(&["rune", "capture", "inspect", "a.runecap", "--json"])).unwrap(),
        Command::Capture(CaptureCommand::Inspect(ref a)) if a.path == PathBuf::from("a.runecap") && a.json
    ));
    assert!(matches!(
        parse(&svec(&["rune", "replay", "plan.json", "--expected", "e.runecap", "--actual", "a.runecap"])).unwrap(),
        Command::Replay(ref r) if r.plan == PathBuf::from("plan.json")
    ));
    assert!(matches!(
        parse(&svec(&["rune", "inspect", "mcp", "--socket", r"\\.\pipe\rune"])).unwrap(),
        Command::Inspect(InspectCommand::Mcp(ref m)) if m.socket == PathBuf::from(r"\\.\pipe\rune")
    ));
}

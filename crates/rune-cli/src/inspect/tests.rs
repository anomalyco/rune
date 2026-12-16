use std::io::Cursor;
use std::path::PathBuf;
use std::time::Duration;

use rune_json::Value;

use crate::CliError;
use crate::args::{Command, help_text, parse};
use crate::inspect::{
    InspectActionTarget, InspectCommand, InspectJsonSource, build_rpc_call_with_reader,
    execute_rpc_command_with_reader, format_json_output,
};
use crate::inspect_mcp::{
    UNIX_SUN_PATH_MAX, forward_input_rpc, handle_mcp_request, map_mcp_tool_to_method,
    mcp_tool_catalog, normalize_windows_pipe_name, rpc_read_timeout,
    validate_unix_socket_path_bytes,
};
use crate::json::json;

fn svec(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

fn parse_inspect_cmd(args: &[&str]) -> InspectCommand {
    match parse(&svec(args)).expect("expected valid inspect command") {
        Command::Inspect(cmd) => cmd,
        other => panic!("expected Command::Inspect, got {other:?}"),
    }
}

#[test]
fn cli_args_parse_all_inspect_subcommands_and_pre_socket() {
    assert_eq!(
        parse(&svec(&["rune", "inspect"])).unwrap(),
        Command::Help(Some("inspect".into()))
    );
    assert_eq!(
        parse(&svec(&["rune", "inspect", "tree", "--help"])).unwrap(),
        Command::Help(Some("inspect".into()))
    );
    assert!(help_text(Some("inspect")).contains("capture-save"));
    assert!(help_text(Some("inspect")).contains("tree-diff"));

    // Pre-subcommand --socket and --compact
    match parse_inspect_cmd(&[
        "rune",
        "inspect",
        "--socket",
        "/tmp/rune.sock",
        "--compact",
        "hello",
    ]) {
        InspectCommand::Hello(a) => {
            assert_eq!(a.socket, PathBuf::from("/tmp/rune.sock"));
            assert!(a.compact);
        }
        other => panic!("unexpected {other:?}"),
    }

    match parse_inspect_cmd(&["rune", "inspect", "windows", "--socket=\\\\.\\pipe\\app"]) {
        InspectCommand::Windows(a) => {
            assert_eq!(a.socket, PathBuf::from(r"\\.\pipe\app"));
            assert!(!a.compact);
        }
        other => panic!("unexpected {other:?}"),
    }

    match parse_inspect_cmd(&[
        "rune",
        "inspect",
        "tree",
        "--socket",
        "/tmp/a.sock",
        "--window",
        "main",
    ]) {
        InspectCommand::Tree(a) => {
            assert_eq!(a.window.as_deref(), Some("main"));
        }
        other => panic!("unexpected {other:?}"),
    }

    match parse_inspect_cmd(&[
        "rune",
        "inspect",
        "tree-diff",
        "--socket",
        "/tmp/a.sock",
        "--since",
        "12",
        "--allow-key",
        "submit,cancel",
        "--allow-key",
        "search",
    ]) {
        InspectCommand::TreeDiff(a) => {
            assert_eq!(a.since_revision, Some(12));
            assert_eq!(a.allow_keys, svec(&["submit", "cancel", "search"]));
        }
        other => panic!("unexpected {other:?}"),
    }

    match parse_inspect_cmd(&[
        "rune",
        "inspect",
        "action",
        "--socket",
        "/tmp/a.sock",
        "--revision",
        "7",
        "--node-id",
        "4",
        "custom",
        "--custom-id",
        "archive",
        "--no-await-frame",
        "--timeout",
        "3.5",
    ]) {
        InspectCommand::Action(a) => {
            assert_eq!(a.revision, 7);
            assert_eq!(a.target, InspectActionTarget::NodeId(4));
            assert_eq!(a.action, "custom");
            assert_eq!(a.custom_id.as_deref(), Some("archive"));
            assert_eq!(a.await_frame, Some(false));
            assert_eq!(a.timeout, Some(3.5));
        }
        other => panic!("unexpected {other:?}"),
    }

    match parse_inspect_cmd(&[
        "rune",
        "inspect",
        "action",
        "--socket",
        "/tmp/a.sock",
        "--revision=2",
        "--key=btn",
        "--action=click",
        "--await-frame=true",
    ]) {
        InspectCommand::Action(a) => {
            assert_eq!(a.target, InspectActionTarget::Key("btn".into()));
            assert_eq!(a.action, "click");
            assert_eq!(a.await_frame, Some(true));
        }
        other => panic!("unexpected {other:?}"),
    }

    match parse_inspect_cmd(&[
        "rune",
        "inspect",
        "input",
        "--socket",
        "/tmp/a.sock",
        r#"[{"type":"click","x":10,"y":20}]"#,
        "--window",
        "canvas",
        "--no-await-frame",
        "--timeout",
        "5",
    ]) {
        InspectCommand::Input(a) => {
            assert_eq!(a.window.as_deref(), Some("canvas"));
            assert_eq!(
                a.source,
                InspectJsonSource::Inline(r#"[{"type":"click","x":10,"y":20}]"#.into())
            );
            assert_eq!(a.await_frame, Some(false));
            assert_eq!(a.timeout, Some(5.0));
        }
        other => panic!("unexpected {other:?}"),
    }

    match parse_inspect_cmd(&["rune", "inspect", "input", "--socket", "/tmp/a.sock", "-f", "-"]) {
        InspectCommand::Input(a) => assert_eq!(a.source, InspectJsonSource::Stdin),
        other => panic!("unexpected {other:?}"),
    }

    match parse_inspect_cmd(&[
        "rune",
        "inspect",
        "snap",
        "--socket",
        "/tmp/a.sock",
        "out.png",
        "--rect",
        "10,20,300,200",
    ]) {
        InspectCommand::Snap(a) => {
            assert_eq!(a.out, PathBuf::from("out.png"));
            assert_eq!(a.rect, Some([10.0, 20.0, 300.0, 200.0]));
        }
        other => panic!("unexpected {other:?}"),
    }

    match parse_inspect_cmd(&[
        "rune",
        "inspect",
        "capture-save",
        "--socket",
        "/tmp/a.sock",
        "--out",
        "trace.runecap",
        "--max-bytes",
        "65536",
        "--build-id",
        "dev-1",
        "--allow-key",
        "card",
    ]) {
        InspectCommand::CaptureSave(a) => {
            assert_eq!(a.out, PathBuf::from("trace.runecap"));
            assert_eq!(a.max_bytes, Some(65536));
            assert_eq!(a.build_id.as_deref(), Some("dev-1"));
            assert_eq!(a.allow_keys, svec(&["card"]));
        }
        other => panic!("unexpected {other:?}"),
    }

    match parse_inspect_cmd(&[
        "rune",
        "inspect",
        "wait",
        "--socket",
        "/tmp/a.sock",
        "--key",
        "modal",
        "--text",
        "Ready",
        "--idle",
        "--frame",
        "4",
        "--timeout",
        "15",
    ]) {
        InspectCommand::Wait(a) => {
            assert_eq!(a.key.as_deref(), Some("modal"));
            assert_eq!(a.text.as_deref(), Some("Ready"));
            assert!(a.idle);
            assert_eq!(a.frame, Some(4));
            assert_eq!(a.timeout, Some(15.0));
        }
        other => panic!("unexpected {other:?}"),
    }

    match parse_inspect_cmd(&[
        "rune",
        "inspect",
        "clock",
        "--socket",
        "/tmp/a.sock",
        "--mode",
        "virtual",
        "--advance",
        "0.016",
    ]) {
        InspectCommand::Clock(a) => {
            assert_eq!(a.mode.as_deref(), Some("virtual"));
            assert_eq!(a.advance, Some(0.016));
        }
        other => panic!("unexpected {other:?}"),
    }

    match parse_inspect_cmd(&[
        "rune",
        "inspect",
        "call",
        "--socket",
        "/tmp/a.sock",
        "tree.diff",
        r#"{"sinceRevision":3}"#,
    ]) {
        InspectCommand::Call(a) => {
            assert_eq!(a.method, "tree.diff");
            assert_eq!(
                a.params,
                Some(InspectJsonSource::Inline(r#"{"sinceRevision":3}"#.into()))
            );
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn cli_args_reject_invalid_inspect_combinations() {
    let invalid_cases: &[&[&str]] = &[
        &["rune", "inspect", "bogus", "--socket", "/tmp/a.sock"],
        &["rune", "inspect", "windows"],
        &["rune", "inspect", "--compact", "mcp", "--socket", "/tmp/a.sock"],
        &["rune", "inspect", "action", "--socket", "/tmp/a.sock", "--key", "a", "click"],
        &["rune", "inspect", "action", "--socket", "/tmp/a.sock", "--revision", "1", "click"],
        &["rune", "inspect", "action", "--socket", "/tmp/a.sock", "--revision", "1", "--node-id", "0", "click"],
        &["rune", "inspect", "action", "--socket", "/tmp/a.sock", "--revision", "1", "--node-id", "1", "--key", "a", "click"],
        &["rune", "inspect", "action", "--socket", "/tmp/a.sock", "--revision", "1", "--key", "a", "teleport"],
        &["rune", "inspect", "action", "--socket", "/tmp/a.sock", "--revision", "1", "--key", "a", "custom"],
        &["rune", "inspect", "input", "--socket", "/tmp/a.sock"],
        &["rune", "inspect", "input", "--socket", "/tmp/a.sock", "[]", "--stdin"],
        &["rune", "inspect", "snap", "--socket", "/tmp/a.sock"],
        &["rune", "inspect", "snap", "--socket", "/tmp/a.sock", "a.png", "--rect", "1,2,0,4"],
        &["rune", "inspect", "snap", "--socket", "/tmp/a.sock", "a.png", "--rect", "1,2,3"],
        &["rune", "inspect", "wait", "--socket", "/tmp/a.sock"],
        &["rune", "inspect", "wait", "--socket", "/tmp/a.sock", "--idle", "--timeout", "999"],
        &["rune", "inspect", "clock", "--socket", "/tmp/a.sock", "--mode", "wall", "--advance", "0.1"],
        &["rune", "inspect", "clock", "--socket", "/tmp/a.sock", "--mode", "turbo"],
        &["rune", "inspect", "clock", "--socket", "/tmp/a.sock", "--advance", "61"],
        &["rune", "inspect", "call", "--socket", "/tmp/a.sock"],
    ];
    for argv in invalid_cases {
        let err = parse(&svec(argv)).expect_err(&format!("expected error for {argv:?}"));
        assert_eq!(err.exit_code, 2, "expected usage exit code for {argv:?}");
    }
}

#[test]
fn mcp_catalog_advertises_rune_input_and_dispatches_single_and_paced_events() {
    assert_eq!(map_mcp_tool_to_method("rune_input"), Some("input"));

    let catalog = mcp_tool_catalog();
    let tools = catalog.get("tools").and_then(Value::as_array).expect("tools array");
    let input_tool = tools
        .iter()
        .find(|t| t.get("name").and_then(Value::as_str) == Some("rune_input"))
        .expect("rune_input advertised in mcp_tool_catalog");
    let props = input_tool.get("inputSchema").and_then(|s| s.get("properties")).unwrap();
    assert_eq!(props.get("window").and_then(|v| v.get("type")).and_then(Value::as_str), Some("string"));
    assert_eq!(props.get("events").and_then(|v| v.get("type")).and_then(Value::as_str), Some("array"));
    assert_eq!(props.get("awaitFrame").and_then(|v| v.get("type")).and_then(Value::as_str), Some("boolean"));
    assert_eq!(props.get("timeout").and_then(|v| v.get("type")).and_then(Value::as_str), Some("number"));
    let event_items = props.get("events").and_then(|e| e.get("items")).unwrap();
    assert!(
        event_items
            .get("properties")
            .and_then(|p| p.get("type"))
            .and_then(|t| t.get("enum"))
            .is_some_and(Value::is_array)
    );
    assert_eq!(event_items.get("additionalProperties").and_then(Value::as_bool), Some(true));

    // Single-step array without timestamps -> single atomic JSON-RPC call.
    let mut calls = Vec::new();
    let resp = handle_mcp_request(
        &json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": {
                "name": "rune_input",
                "arguments": {
                    "window": "main",
                    "events": [
                        { "type": "move", "x": 40, "y": 50 },
                        { "type": "click", "x": 40, "y": 50 }
                    ]
                }
            }
        }),
        |rpc| {
            calls.push(rpc.clone());
            Ok(json!({
                "jsonrpc": "2.0",
                "id": 1,
                "result": { "frame": 3, "window": "main", "dispatched": 4, "presented": true }
            }))
        },
    )
    .unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].get("method").and_then(Value::as_str), Some("input"));
    assert_eq!(
        calls[0].get("params").and_then(|p| p.get("window")).and_then(Value::as_str),
        Some("main")
    );
    assert_eq!(
        resp.get("result").and_then(|r| r.get("isError")).and_then(Value::as_bool),
        Some(false)
    );

    // Multi-step timestamped events -> paced across distinct frames in ascending `t` order.
    let mut paced_calls = Vec::new();
    let mut frame = 10u64;
    let paced_resp = handle_mcp_request(
        &json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": {
                "name": "rune_input",
                "arguments": {
                    "window": "canvas",
                    "events": [
                        { "t": 0.1, "type": "up", "x": 120, "y": 40 },
                        { "t": 0.0, "type": "down", "x": 20, "y": 40 },
                        { "t": 0.05, "type": "move", "x": 70, "y": 40 },
                        { "t": 0.05, "type": "move", "x": 120, "y": 40 }
                    ],
                    "timeout": 5.0
                }
            }
        }),
        |rpc| {
            paced_calls.push(rpc.clone());
            frame += 1;
            let count = rpc.get("params").and_then(|p| p.get("events")).and_then(Value::as_array).unwrap().len();
            Ok(json!({
                "jsonrpc": "2.0",
                "id": 1,
                "result": { "frame": frame, "window": "canvas", "dispatched": count, "presented": true }
            }))
        },
    )
    .unwrap();
    assert_eq!(paced_calls.len(), 3);
    assert_eq!(
        paced_calls[0]
            .get("params")
            .and_then(|p| p.get("events"))
            .and_then(|e| e.index(0))
            .and_then(|e| e.get("type"))
            .and_then(Value::as_str),
        Some("down")
    );
    assert_eq!(
        paced_calls[1].get("params").and_then(|p| p.get("events")).and_then(Value::as_array).unwrap().len(),
        2
    );
    assert_eq!(
        paced_calls[2]
            .get("params")
            .and_then(|p| p.get("events"))
            .and_then(|e| e.index(0))
            .and_then(|e| e.get("type"))
            .and_then(Value::as_str),
        Some("up")
    );
    assert!(paced_calls.iter().all(|c| {
        c.get("params").and_then(|p| p.get("awaitFrame")).and_then(Value::as_bool) == Some(true)
    }));
    assert_eq!(
        paced_resp.get("result").and_then(|r| r.get("isError")).and_then(Value::as_bool),
        Some(false)
    );
    let body_text = paced_resp
        .get("result")
        .and_then(|r| r.get("content"))
        .and_then(|c| c.index(0))
        .and_then(|c| c.get("text"))
        .and_then(Value::as_str)
        .unwrap();
    let body = rune_json::parse_owned(body_text).unwrap();
    assert_eq!(body.get("frame").and_then(Value::as_u64), Some(13));
    assert_eq!(body.get("dispatched").and_then(Value::as_u64), Some(4));
    assert_eq!(body.get("steps").and_then(Value::as_u64), Some(3));

    // `awaitFrame: false` disables splitting even when timestamps differ.
    let mut unpaced = 0usize;
    let _ = forward_input_rpc(
        &json!({
            "awaitFrame": false,
            "events": [
                { "t": 0.0, "type": "down", "x": 1, "y": 1 },
                { "t": 0.1, "type": "up", "x": 1, "y": 1 }
            ]
        }),
        |_| {
            unpaced += 1;
            Ok(json!({ "jsonrpc": "2.0", "id": 1, "result": { "dispatched": 2, "presented": false } }))
        },
    )
    .unwrap();
    assert_eq!(unpaced, 1);

    // Pacing stops immediately on the first JSON-RPC error.
    let mut err_calls = 0usize;
    let err_resp = forward_input_rpc(
        &json!({
            "events": [
                { "t": 0.0, "type": "down", "x": 1, "y": 1 },
                { "t": 0.1, "type": "up", "x": 1, "y": 1 }
            ]
        }),
        |_| {
            err_calls += 1;
            Ok(json!({
                "jsonrpc": "2.0",
                "id": 1,
                "error": { "code": -32002, "message": "element not shown" }
            }))
        },
    )
    .unwrap();
    assert_eq!(err_calls, 1);
    assert_eq!(
        err_resp.get("error").and_then(|e| e.get("code")).and_then(Value::as_i64),
        Some(-32002)
    );
}

#[test]
fn cli_a11y_audit_parses_builds_rpc_and_exposes_mcp_tool() {
    assert!(help_text(Some("inspect")).contains("a11y-audit"));

    let cmd = parse_inspect_cmd(&[
        "rune",
        "inspect",
        "a11y-audit",
        "--socket",
        "/tmp/a.sock",
        "--window",
        "main",
        "--contrast",
        "--min-target",
        "20",
        "--disable",
        "small-target,unnamed-image",
        "--allow-key",
        "legacy-icon",
    ]);
    match &cmd {
        InspectCommand::A11yAudit(a) => {
            assert_eq!(a.window.as_deref(), Some("main"));
            assert!(a.contrast);
            assert_eq!(a.min_target_size, Some(20.0));
            assert_eq!(a.disable, svec(&["small-target", "unnamed-image"]));
            assert_eq!(a.allow_keys, svec(&["legacy-icon"]));
        }
        other => panic!("unexpected {other:?}"),
    }

    let (method, params, compact) =
        build_rpc_call_with_reader(&cmd, Cursor::new(Vec::<u8>::new())).unwrap();
    assert_eq!(method, "a11y.audit");
    assert!(!compact);
    assert_eq!(params.get("window").and_then(Value::as_str), Some("main"));
    assert_eq!(params.get("contrast").and_then(Value::as_bool), Some(true));
    assert_eq!(params.get("minTargetSize"), Some(&json!(20.0)));
    assert_eq!(params.get("disable"), Some(&json!(["small-target", "unnamed-image"])));
    assert_eq!(params.get("allowKeys"), Some(&json!(["legacy-icon"])));

    // Invalid rule slug fails CLI parsing cleanly.
    assert!(
        parse(&svec(&[
            "rune",
            "inspect",
            "a11y-audit",
            "--socket",
            "/tmp/a.sock",
            "--disable",
            "bogus-rule",
        ]))
        .is_err()
    );

    // MCP catalog and method routing expose rune_a11y_audit -> a11y.audit.
    assert_eq!(map_mcp_tool_to_method("rune_a11y_audit"), Some("a11y.audit"));
    let catalog = mcp_tool_catalog();
    assert!(
        catalog
            .get("tools")
            .and_then(Value::as_array)
            .unwrap()
            .iter()
            .any(|t| t.get("name").and_then(Value::as_str) == Some("rune_a11y_audit")),
        "rune_a11y_audit must be advertised in mcp_tool_catalog"
    );

    let mcp_resp = handle_mcp_request(
        &json!({
            "jsonrpc": "2.0",
            "id": 99,
            "method": "tools/call",
            "params": {
                "name": "rune_a11y_audit",
                "arguments": { "window": "main", "contrast": true }
            }
        }),
        |rpc| {
            assert_eq!(rpc.get("method").and_then(Value::as_str), Some("a11y.audit"));
            assert_eq!(
                rpc.get("params").and_then(|p| p.get("contrast")).and_then(Value::as_bool),
                Some(true)
            );
            Ok(json!({
                "jsonrpc": "2.0",
                "id": 1,
                "result": { "frame": 1, "revision": 1, "window": "main", "idle": true, "count": 0, "issues": [] }
            }))
        },
    )
    .unwrap();
    assert_eq!(
        mcp_resp.get("result").and_then(|r| r.get("isError")).and_then(Value::as_bool),
        Some(false)
    );
}
#[path = "rpc_tests.rs"]
mod rpc;

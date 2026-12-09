use std::io::Cursor;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};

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
    let tools = catalog["tools"].as_array().expect("tools array");
    let input_tool = tools
        .iter()
        .find(|t| t["name"] == "rune_input")
        .expect("rune_input advertised in mcp_tool_catalog");
    let props = &input_tool["inputSchema"]["properties"];
    assert_eq!(props["window"]["type"], "string");
    assert_eq!(props["events"]["type"], "array");
    assert_eq!(props["awaitFrame"]["type"], "boolean");
    assert_eq!(props["timeout"]["type"], "number");
    assert!(props["events"]["items"]["properties"]["type"]["enum"].is_array());
    assert_eq!(props["events"]["items"]["additionalProperties"], true);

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
    assert_eq!(calls[0]["method"], "input");
    assert_eq!(calls[0]["params"]["window"], "main");
    assert_eq!(resp["result"]["isError"], false);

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
            let count = rpc["params"]["events"].as_array().unwrap().len();
            Ok(json!({
                "jsonrpc": "2.0",
                "id": 1,
                "result": { "frame": frame, "window": "canvas", "dispatched": count, "presented": true }
            }))
        },
    )
    .unwrap();
    assert_eq!(paced_calls.len(), 3);
    assert_eq!(paced_calls[0]["params"]["events"][0]["type"], "down");
    assert_eq!(paced_calls[1]["params"]["events"].as_array().unwrap().len(), 2);
    assert_eq!(paced_calls[2]["params"]["events"][0]["type"], "up");
    assert!(paced_calls.iter().all(|c| c["params"]["awaitFrame"] == true));
    assert_eq!(paced_resp["result"]["isError"], false);
    let body: Value =
        serde_json::from_str(paced_resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(body["frame"], 13);
    assert_eq!(body["dispatched"], 4);
    assert_eq!(body["steps"], 3);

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
    assert_eq!(err_resp["error"]["code"], -32002);
}

#[test]
fn rpc_command_builder_execution_and_error_handling() {
    // Single-event object in `rune inspect input` is wrapped into `events: [...]` with flag overrides.
    let cmd = parse_inspect_cmd(&[
        "rune",
        "inspect",
        "input",
        "--socket",
        "/tmp/s.sock",
        r#"{"type":"wheel","x":50,"y":60,"dy":-120}"#,
        "--window",
        "editor",
        "--timeout",
        "4",
    ]);
    let (method, params, compact) =
        build_rpc_call_with_reader(&cmd, Cursor::new(Vec::<u8>::new())).unwrap();
    assert_eq!(method, "input");
    assert!(!compact);
    assert_eq!(params["window"], "editor");
    assert_eq!(params["timeout"], 4.0);
    assert_eq!(params["events"][0]["type"], "wheel");

    // Stdin JSON payload for `rune inspect input --stdin`.
    let stdin_cmd = parse_inspect_cmd(&[
        "rune",
        "inspect",
        "--compact",
        "input",
        "--socket",
        "/tmp/s.sock",
        "--stdin",
    ]);
    let (res, is_compact) = execute_rpc_command_with_reader(
        &stdin_cmd,
        Cursor::new(br#"[{"type":"type","text":"hi"}]"#.as_slice()),
        |rpc| {
            assert_eq!(rpc["method"], "input");
            assert_eq!(rpc["params"]["events"][0]["text"], "hi");
            Ok(json!({ "jsonrpc": "2.0", "id": 1, "result": { "dispatched": 2, "frame": 8 } }))
        },
    )
    .unwrap();
    assert!(is_compact);
    assert_eq!(
        format_json_output(&res, true).unwrap(),
        r#"{"dispatched":2,"frame":8}"#
    );

    // `snap` resolves relative output paths and passes `rect`.
    let snap_cmd = parse_inspect_cmd(&[
        "rune",
        "inspect",
        "snap",
        "--socket",
        "/tmp/s.sock",
        "shot.png",
        "--rect",
        "1,2,30,40",
    ]);
    let (snap_method, snap_params, _) =
        build_rpc_call_with_reader(&snap_cmd, Cursor::new(Vec::<u8>::new())).unwrap();
    assert_eq!(snap_method, "snap");
    assert!(
        std::path::Path::new(snap_params["path"].as_str().unwrap()).is_absolute(),
        "snap path must be resolved to absolute path"
    );
    assert_eq!(snap_params["rect"], json!([1.0, 2.0, 30.0, 40.0]));

    // `capture-save` rejects non-.runecap extension.
    let bad_cap = parse_inspect_cmd(&[
        "rune",
        "inspect",
        "capture-save",
        "--socket",
        "/tmp/s.sock",
        "out.png",
    ]);
    assert!(build_rpc_call_with_reader(&bad_cap, Cursor::new(Vec::<u8>::new())).is_err());

    // JSON-RPC error reply exits non-zero with code, message, and data.
    let action_cmd = parse_inspect_cmd(&[
        "rune",
        "inspect",
        "action",
        "--socket",
        "/tmp/s.sock",
        "--revision",
        "3",
        "--key",
        "save",
        "click",
    ]);
    let err = execute_rpc_command_with_reader(
        &action_cmd,
        Cursor::new(Vec::<u8>::new()),
        |_| {
            Ok(json!({
                "jsonrpc": "2.0",
                "id": 1,
                "error": {
                    "code": -32007,
                    "message": "stale tree revision",
                    "data": { "currentRevision": 5 }
                }
            }))
        },
    )
    .unwrap_err();
    assert_eq!(err.exit_code, 1);
    assert!(err.message.contains("-32007"));
    assert!(err.message.contains("stale tree revision"));
    assert!(err.message.contains("currentRevision"));

    // Malformed reply missing both result and error returns an error.
    let win_cmd = parse_inspect_cmd(&["rune", "inspect", "windows", "--socket", "/tmp/s.sock"]);
    let malformed = execute_rpc_command_with_reader(
        &win_cmd,
        Cursor::new(Vec::<u8>::new()),
        |_| Ok(json!({ "jsonrpc": "2.0", "id": 1 })),
    )
    .unwrap_err();
    assert_eq!(malformed.exit_code, 1);

    // Transport error propagates cleanly.
    let transport_err = execute_rpc_command_with_reader(
        &win_cmd,
        Cursor::new(Vec::<u8>::new()),
        |_| Err(CliError::new("connection refused")),
    )
    .unwrap_err();
    assert_eq!(transport_err.message, "connection refused");

    // `call` rejects non-object params and accepts null -> {}.
    let call_null = parse_inspect_cmd(&[
        "rune",
        "inspect",
        "call",
        "--socket",
        "/tmp/s.sock",
        "windows",
        "null",
    ]);
    let (m, p, _) = build_rpc_call_with_reader(&call_null, Cursor::new(Vec::<u8>::new())).unwrap();
    assert_eq!(m, "windows");
    assert_eq!(p, json!({}));

    let call_arr = parse_inspect_cmd(&[
        "rune",
        "inspect",
        "call",
        "--socket",
        "/tmp/s.sock",
        "windows",
        "[1,2]",
    ]);
    assert!(build_rpc_call_with_reader(&call_arr, Cursor::new(Vec::<u8>::new())).is_err());
}

#[test]
fn transport_validators_and_timeout_budget() {
    assert!(validate_unix_socket_path_bytes(b"/tmp/rune.sock", UNIX_SUN_PATH_MAX).is_ok());
    assert!(validate_unix_socket_path_bytes(b"", UNIX_SUN_PATH_MAX).is_err());
    assert!(validate_unix_socket_path_bytes(b"/tmp/a\0b.sock", UNIX_SUN_PATH_MAX).is_err());
    let too_long = vec![b'a'; UNIX_SUN_PATH_MAX + 1];
    assert!(validate_unix_socket_path_bytes(&too_long, UNIX_SUN_PATH_MAX).is_err());

    assert_eq!(
        normalize_windows_pipe_name("//./pipe/rune-test").unwrap(),
        r"\\.\pipe\rune-test"
    );
    assert!(normalize_windows_pipe_name(r"\\other\pipe\rune").is_err());

    assert_eq!(
        rpc_read_timeout(&json!({ "method": "windows", "params": {} })),
        Duration::from_secs(30)
    );
    assert_eq!(
        rpc_read_timeout(&json!({ "method": "wait", "params": { "timeout": 120.0 } })),
        Duration::from_secs(125)
    );
    assert_eq!(
        rpc_read_timeout(&json!({ "method": "wait", "params": { "timeout": 9999.0 } })),
        Duration::from_secs(310)
    );
}

#[cfg(unix)]
#[test]
fn unix_socket_roundtrip_over_loopback_listener() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;

    let path = std::env::temp_dir().join(format!("rune-cli-insp-{}.sock", std::process::id()));
    std::fs::remove_file(&path).ok();
    let listener = UnixListener::bind(&path).expect("bind test unix socket");
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let mut line = String::new();
        BufReader::new(stream.try_clone().unwrap())
            .read_line(&mut line)
            .expect("read line");
        let req: Value = serde_json::from_str(&line).expect("parse req");
        let resp = json!({
            "jsonrpc": "2.0",
            "id": req["id"],
            "result": { "echoMethod": req["method"], "echoParams": req["params"] }
        });
        writeln!(stream, "{resp}").expect("write resp");
    });

    let cmd = parse_inspect_cmd(&[
        "rune",
        "inspect",
        "input",
        "--socket",
        path.to_str().unwrap(),
        r#"[{"type":"click","x":12,"y":34}]"#,
    ]);
    let (res, _) = execute_rpc_command_with_reader(
        &cmd,
        Cursor::new(Vec::<u8>::new()),
        |rpc| crate::inspect_mcp::send_inspect_rpc(&path, rpc),
    )
    .expect("roundtrip");
    assert_eq!(res["echoMethod"], "input");
    assert_eq!(res["echoParams"]["events"][0]["x"], 12);

    server.join().expect("server thread");
    std::fs::remove_file(&path).ok();
}
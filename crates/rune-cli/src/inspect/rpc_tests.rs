//! RPC command building and execution, transport validators, Unix socket paths and round trips,
//! Cargo git checkout revisions, and hello compatibility checks.

use super::*;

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
    assert_eq!(params.get("window").and_then(Value::as_str), Some("editor"));
    assert_eq!(params.get("timeout").and_then(Value::as_f64), Some(4.0));
    assert_eq!(
        params.get("events").and_then(|e| e.index(0)).and_then(|e| e.get("type")).and_then(Value::as_str),
        Some("wheel")
    );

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
            assert_eq!(rpc.get("method").and_then(Value::as_str), Some("input"));
            assert_eq!(
                rpc.get("params")
                    .and_then(|p| p.get("events"))
                    .and_then(|e| e.index(0))
                    .and_then(|e| e.get("text"))
                    .and_then(Value::as_str),
                Some("hi")
            );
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
        std::path::Path::new(snap_params.get("path").and_then(Value::as_str).unwrap()).is_absolute(),
        "snap path must be resolved to absolute path"
    );
    assert_eq!(snap_params.get("rect"), Some(&json!([1.0, 2.0, 30.0, 40.0])));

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
        let req: Value = rune_json::parse_owned(&line).expect("parse req");
        let resp = json!({
            "jsonrpc": "2.0",
            "id": req.get("id"),
            "result": { "echoMethod": req.get("method"), "echoParams": req.get("params") }
        });
        writeln!(stream, "{}", rune_json::to_string(&resp).unwrap()).expect("write resp");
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
    assert_eq!(res.get("echoMethod").and_then(Value::as_str), Some("input"));
    assert_eq!(
        res.get("echoParams")
            .and_then(|p| p.get("events"))
            .and_then(|e| e.index(0))
            .and_then(|e| e.get("x"))
            .and_then(Value::as_u64),
        Some(12)
    );

    server.join().expect("server thread");
    std::fs::remove_file(&path).ok();
}

#[test]
fn cargo_git_checkout_rev_extracts_valid_cargo_checkouts() {
    use crate::git_rev::cargo_git_checkout_rev;

    let base = std::env::temp_dir().join(format!(
        "rune-cli-cargo-rev-{}-{}",
        std::process::id(),
        line!()
    ));
    std::fs::remove_dir_all(&base).ok();

    let checkout_root = base
        .join("git")
        .join("checkouts")
        .join("rune-0123456789abcdef")
        .join("29f50f3");
    let manifest_dir = checkout_root.join("crates").join("rune-cli");
    std::fs::create_dir_all(&manifest_dir).unwrap();
    std::fs::write(checkout_root.join(".cargo-ok"), b"").unwrap();
    assert_eq!(
        cargo_git_checkout_rev(&manifest_dir).as_deref(),
        Some("29f50f3")
    );

    // Without `.cargo-ok`, returns None.
    std::fs::remove_file(checkout_root.join(".cargo-ok")).unwrap();
    assert_eq!(cargo_git_checkout_rev(&manifest_dir), None);

    // Outside `.../checkouts/<repo>/<rev>`, returns None even with `.cargo-ok`.
    let bogus = base.join("other").join("rune").join("29f50f3");
    std::fs::create_dir_all(&bogus).unwrap();
    std::fs::write(bogus.join(".cargo-ok"), b"").unwrap();
    assert_eq!(cargo_git_checkout_rev(&bogus), None);

    std::fs::remove_dir_all(&base).ok();
}

#[test]
fn unix_socket_path_input_accepts_long_paths_and_rejects_malformed() {
    use super::super::unix_socket::validate_unix_socket_path_input;

    let long_path = format!(
        "/tmp/{}/target/verify-workspace/scratch/runtime/inspect.sock",
        "segment-".repeat(12)
    );
    assert!(long_path.len() > 120);
    assert!(validate_unix_socket_path_input(long_path.as_bytes()).is_ok());

    assert!(validate_unix_socket_path_input(b"").is_err());
    assert!(validate_unix_socket_path_input(b"/tmp/a\0b.sock").is_err());
    assert!(validate_unix_socket_path_input(b"/tmp/dir/").is_err());
    assert!(validate_unix_socket_path_input(b"/tmp/dir/.").is_err());
    assert!(validate_unix_socket_path_input(b"/tmp/dir/..").is_err());
}

#[test]
fn hello_compatibility_reports_protocol_method_and_revision_mismatches() {
    use super::super::compat::{
        ClientVersionInfo, CompatSeverity, check_hello_compatibility, revs_match,
    };

    let client = ClientVersionInfo {
        protocol_version: 2,
        protocol_min_version: 1,
        rune_version: "0.0.1",
        rune_rev: "29f50f3db1234567890abcdef1234567890abcde",
    };

    // Matching full rev and 7-char Cargo checkout prefix both pass cleanly.
    assert!(revs_match(client.rune_rev, "29f50f3"));
    assert!(revs_match("29f50f3", client.rune_rev));
    assert!(!revs_match("29f50f3", "deadbee"));

    let aligned = json!({
        "protocol": "rune-inspect",
        "version": 2,
        "minVersion": 1,
        "runeVersion": "0.0.1",
        "runeRev": "29f50f3",
        "methods": ["hello", "windows", "tree", "tree.diff"]
    });
    assert_eq!(check_hello_compatibility(&aligned, &client, Some("tree")), None);

    // Diverging Rune rev on same protocol version emits an actionable warning.
    let diff_rev = json!({
        "protocol": "rune-inspect",
        "version": 2,
        "minVersion": 1,
        "runeVersion": "0.0.1",
        "runeRev": "deadbeef9876543210",
        "methods": ["hello", "windows"]
    });
    let diag = check_hello_compatibility(&diff_rev, &client, Some("windows")).unwrap();
    assert_eq!(diag.severity, CompatSeverity::Warning);
    assert!(diag.message.contains("29f50f3db"));
    assert!(diag.message.contains("deadbeef9"));
    assert!(diag.message.contains("protocol v2 is compatible"));

    // Protocol skew (overlapping range: server v1 vs client v2) warns.
    let skew_old = json!({
        "protocol": "rune-inspect",
        "version": 1,
        "minVersion": 1,
        "runeRev": "29f50f3",
        "methods": ["hello", "windows", "tree"]
    });
    let diag = check_hello_compatibility(&skew_old, &client, Some("windows")).unwrap();
    assert_eq!(diag.severity, CompatSeverity::Warning);
    assert!(diag.message.contains("protocol skew"));

    // Unsupported requested method emits Incompatible with supported methods list.
    let diag = check_hello_compatibility(&skew_old, &client, Some("tree.diff")).unwrap();
    assert_eq!(diag.severity, CompatSeverity::Incompatible);
    assert!(diag.message.contains("tree.diff"));
    assert!(diag.message.contains("windows"));

    // Incompatible protocol range (server minVersion 3 > client max 2).
    let too_new = json!({
        "protocol": "rune-inspect",
        "version": 4,
        "minVersion": 3,
        "runeRev": "abcdef1234"
    });
    let diag = check_hello_compatibility(&too_new, &client, None).unwrap();
    assert_eq!(diag.severity, CompatSeverity::Incompatible);
    assert!(diag.message.contains("v3..=v4"));
    assert!(diag.message.contains("v1..=v2"));

    // Unexpected protocol name.
    let wrong_proto = json!({ "protocol": "other-rpc", "version": 2 });
    let diag = check_hello_compatibility(&wrong_proto, &client, None).unwrap();
    assert_eq!(diag.severity, CompatSeverity::Incompatible);
    assert!(diag.message.contains("other-rpc"));

    // Package version mismatch when revisions are empty.
    let no_rev_client = ClientVersionInfo {
        protocol_version: 2,
        protocol_min_version: 1,
        rune_version: "0.0.1",
        rune_rev: "",
    };
    let diff_pkg = json!({
        "protocol": "rune-inspect",
        "version": 2,
        "minVersion": 1,
        "runeVersion": "0.2.0",
        "runeRev": null
    });
    let diag = check_hello_compatibility(&diff_pkg, &no_rev_client, None).unwrap();
    assert_eq!(diag.severity, CompatSeverity::Warning);
    assert!(diag.message.contains("0.2.0"));
}

#[test]
fn execute_rpc_command_checked_warns_and_enriches_errors() {
    use super::super::compat::ClientVersionInfo;
    use super::super::execute_rpc_command_checked;

    let client = ClientVersionInfo {
        protocol_version: 2,
        protocol_min_version: 1,
        rune_version: "0.0.1",
        rune_rev: "aaaaaaa1111111111",
    };

    // 1. `hello` makes a single call and warns on rev mismatch while returning clean JSON.
    let hello_cmd = parse_inspect_cmd(&["rune", "inspect", "hello", "--socket", "/tmp/s.sock"]);
    let mut calls = 0usize;
    let mut warnings = Vec::new();
    let (res, _) = execute_rpc_command_checked(
        &hello_cmd,
        Cursor::new(Vec::<u8>::new()),
        &client,
        |rpc| {
            calls += 1;
            assert_eq!(rpc.get("method").and_then(Value::as_str), Some("hello"));
            Ok(json!({
                "jsonrpc": "2.0",
                "id": 1,
                "result": {
                    "protocol": "rune-inspect",
                    "version": 2,
                    "minVersion": 1,
                    "runeVersion": "0.0.1",
                    "runeRev": "bbbbbbb2222222222",
                    "methods": ["hello", "windows"]
                }
            }))
        },
        |w| warnings.push(w.to_owned()),
    )
    .unwrap();
    assert_eq!(calls, 1);
    assert_eq!(res.get("runeRev").and_then(Value::as_str), Some("bbbbbbb2222222222"));
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].contains("bbbbbbb22"));

    // 2. Non-`hello` command returning `-32601` gets enriched with server version/method hint.
    let diff_cmd = parse_inspect_cmd(&["rune", "inspect", "tree-diff", "--socket", "/tmp/s.sock"]);
    let mut diff_warnings = Vec::new();
    let err = execute_rpc_command_checked(
        &diff_cmd,
        Cursor::new(Vec::<u8>::new()),
        &client,
        |rpc| {
            if rpc.get("method").and_then(Value::as_str) == Some("hello") {
                Ok(json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "result": {
                        "protocol": "rune-inspect",
                        "version": 1,
                        "minVersion": 1,
                        "runeRev": "ccccccc3333333333",
                        "methods": ["hello", "windows", "tree"]
                    }
                }))
            } else {
                Ok(json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "error": { "code": -32601, "message": "method not found" }
                }))
            }
        },
        |w| diff_warnings.push(w.to_owned()),
    )
    .unwrap_err();
    assert_eq!(diff_warnings.len(), 1);
    assert!(err.message.contains("tree.diff"));
    assert!(err.message.contains("hint:"));
    assert!(err.message.contains("ccccccc33"));
    assert!(err.message.contains("windows"));
}

#[cfg(unix)]
#[test]
fn unix_long_socket_path_roundtrip_preserves_cwd_and_relative_file_args() {
    use std::io::{BufRead, BufReader, Write};

    use super::super::compat::ClientVersionInfo;
    use super::super::execute_rpc_command_checked;
    use super::super::unix_socket::bind_unix_listener;

    let cwd_before = std::env::current_dir().expect("cwd");
    let root = std::env::temp_dir().join(format!(
        "rune-cli-long-sock-{}",
        std::process::id()
    ));
    let deep_dir = root
        .join("nested-checkout-dir-alpha")
        .join("workspace-deep-nesting-gamma")
        .join("target")
        .join("verify-long-unix-socket-path")
        .join("scratch")
        .join("runtime-subdir-beta");
    std::fs::create_dir_all(&deep_dir).expect("create deep dir");
    let long_sock = deep_dir.join("inspect.sock");
    assert!(
        long_sock.as_os_str().len() > 120,
        "expected >120-byte socket path, got {} bytes: {}",
        long_sock.as_os_str().len(),
        long_sock.display()
    );
    std::fs::remove_file(&long_sock).ok();

    let listener = bind_unix_listener(&long_sock).expect("bind >120-byte unix socket");
    let server = std::thread::spawn(move || {
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .expect("read");
            let req: Value = rune_json::parse_owned(&line).expect("parse");
            let resp = if req.get("method").and_then(Value::as_str) == Some("hello") {
                json!({
                    "jsonrpc": "2.0",
                    "id": req.get("id"),
                    "result": {
                        "protocol": "rune-inspect",
                        "version": 2,
                        "minVersion": 1,
                        "runeVersion": "0.0.1",
                        "runeRev": "feedface99999999",
                        "methods": ["hello", "snap"]
                    }
                })
            } else {
                json!({
                    "jsonrpc": "2.0",
                    "id": req.get("id"),
                    "result": { "receivedPath": req.get("params").and_then(|p| p.get("path")) }
                })
            };
            writeln!(stream, "{}", rune_json::to_string(&resp).unwrap()).expect("write");
        }
    });

    let cmd = parse_inspect_cmd(&[
        "rune",
        "inspect",
        "snap",
        "--socket",
        long_sock.to_str().unwrap(),
        "relative-shot.png",
    ]);
    let client = ClientVersionInfo {
        protocol_version: 2,
        protocol_min_version: 1,
        rune_version: "0.0.1",
        rune_rev: "1111111222222222",
    };
    let mut warnings = Vec::new();
    let (res, _) = execute_rpc_command_checked(
        &cmd,
        Cursor::new(Vec::<u8>::new()),
        &client,
        |rpc| crate::inspect_mcp::send_inspect_rpc(&long_sock, rpc),
        |w| warnings.push(w.to_owned()),
    )
    .expect("long-socket snap roundtrip");

    // Relative output path resolved against the caller's CWD, and CWD was never mutated.
    assert_eq!(
        res.get("receivedPath").and_then(Value::as_str),
        Some(cwd_before.join("relative-shot.png").to_string_lossy().as_ref())
    );
    assert_eq!(std::env::current_dir().expect("cwd after"), cwd_before);
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].contains("feedface9"));

    server.join().expect("server thread");
    std::fs::remove_dir_all(&root).ok();
}

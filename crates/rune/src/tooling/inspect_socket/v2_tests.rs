use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};

use super::protocol::{
    ActionTarget, ERR_INVALID_PARAMS, Method, ParseOutcome, SemanticAction, parse_line,
};
use super::semantic::{
    ActionDispatchError, MAX_HISTORY_SNAPSHOTS, SemanticTracker, check_revision_fence,
    dispatch_semantic_action,
};
use super::{PROTOCOL_MIN_VERSION, PROTOCOL_VERSION, normalize_windows_pipe_name};
use crate::el::El;
use crate::rewind::capture::{DEFAULT_CAPTURE_MAX_BYTES, PrivacyPolicy};
use crate::runtime::{Cx, Env, Runtime};

#[test]
fn parse_v2_methods_tree_diff_action_and_capture_save() {
    assert_eq!(PROTOCOL_MIN_VERSION, 1);
    assert_eq!(PROTOCOL_VERSION, 2);

    // tree.diff with sinceRevision and allowKeys
    let ParseOutcome::Request(req) = parse_line(
        r#"{"jsonrpc":"2.0","id":1,"method":"tree.diff","params":{"window":"main","sinceRevision":4,"allowKeys":["submit"]}}"#,
    ) else {
        panic!("expected tree.diff");
    };
    match req.method {
        Method::TreeDiff(m) => {
            assert_eq!(m.window.as_deref(), Some("main"));
            assert_eq!(m.since_revision, Some(4));
            assert_eq!(m.allow_keys, vec!["submit"]);
        }
        other => panic!("unexpected {other:?}"),
    }

    // action targeting capture nodeId with required revision
    let ParseOutcome::Request(req) = parse_line(
        r#"{"jsonrpc":"2.0","id":2,"method":"action","params":{"revision":7,"nodeId":3,"action":"click","awaitFrame":false}}"#,
    ) else {
        panic!("expected action");
    };
    match req.method {
        Method::Action(m) => {
            assert_eq!(m.revision, 7);
            assert_eq!(m.target, ActionTarget::NodeId(3));
            assert_eq!(m.action, SemanticAction::Click);
            assert!(!m.await_frame);
        }
        other => panic!("unexpected {other:?}"),
    }

    // custom action requires customId
    let ParseOutcome::Request(req) = parse_line(
        r#"{"jsonrpc":"2.0","id":3,"method":"action","params":{"revision":1,"key":"card","action":"custom","customId":"archive"}}"#,
    ) else {
        panic!("expected custom action");
    };
    match req.method {
        Method::Action(m) => {
            assert_eq!(m.target, ActionTarget::Key("card".into()));
            assert_eq!(m.action, SemanticAction::Custom);
            assert_eq!(m.custom_id.as_deref(), Some("archive"));
        }
        other => panic!("unexpected {other:?}"),
    }

    // Invalid action requests: missing revision, missing target, both targets, unknown action, missing customId.
    for bad in [
        r#"{"jsonrpc":"2.0","id":1,"method":"action","params":{"nodeId":1,"action":"click"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"action","params":{"revision":1,"action":"click"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"action","params":{"revision":1,"nodeId":1,"key":"btn","action":"click"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"action","params":{"revision":1,"nodeId":0,"action":"click"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"action","params":{"revision":1,"nodeId":1,"action":"teleport"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"action","params":{"revision":1,"nodeId":1,"action":"custom"}}"#,
    ] {
        let ParseOutcome::Error(Some(resp)) = parse_line(bad) else {
            panic!("expected invalid params for {bad}");
        };
        assert_eq!(resp["error"]["code"], ERR_INVALID_PARAMS, "bad={bad}");
    }

    // capture.save parsing and validation
    let ParseOutcome::Request(req) = parse_line(
        r#"{"jsonrpc":"2.0","id":4,"method":"capture.save","params":{"path":"out.runecap","buildId":"dev-1"}}"#,
    ) else {
        panic!("expected capture.save");
    };
    match req.method {
        Method::CaptureSave(m) => {
            assert_eq!(m.path, PathBuf::from("out.runecap"));
            assert_eq!(m.max_bytes, DEFAULT_CAPTURE_MAX_BYTES);
            assert_eq!(m.build_id.as_deref(), Some("dev-1"));
            assert!(m.allow_keys.is_empty());
        }
        other => panic!("unexpected {other:?}"),
    }

    for bad in [
        r#"{"jsonrpc":"2.0","id":1,"method":"capture.save","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"capture.save","params":{"path":"out.png"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"capture.save","params":{"path":"out"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"capture.save","params":{"path":"a\u0000b.runecap"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"capture.save","params":{"path":"a.runecap","maxBytes":10}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"capture.save","params":{"path":"a.runecap","allowKeys":[""]}}"#,
    ] {
        let ParseOutcome::Error(Some(resp)) = parse_line(bad) else {
            panic!("expected invalid params for {bad}");
        };
        assert_eq!(resp["error"]["code"], ERR_INVALID_PARAMS, "bad={bad}");
    }
}

#[test]
fn semantic_diff_and_stale_revision_action_rejection() {
    struct State {
        clicks: u32,
        show_extra: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = crate::col().trace_name("root").size(200.0, 120.0).child(
            crate::el()
                .key("submit-btn")
                .trace_name("submit")
                .size(80.0, 28.0)
                .on_press(|st: &mut State| st.clicks += 1),
        );
        if s.show_extra {
            root =
                root.child(crate::text("PRIVATE_TEXT_MUST_NOT_APPEAR").key("secret-dynamic-key"));
        }
        root
    }

    let mut rt = Runtime::new(
        State {
            clicks: 0,
            show_extra: false,
        },
        view,
        (200.0, 120.0),
        Env::new(false, 1.0),
    );
    rt.frame(1.0 / 60.0);

    let mut tracker = SemanticTracker::default();
    let policy = PrivacyPolicy::Strict;

    // Initial full snapshot via tree.diff with no base revision.
    let initial = tracker.diff_json(rt.core(), "main", 1, true, None, &policy);
    assert_eq!(initial["full"], true);
    assert_eq!(initial["reason"], "no_base_requested");
    let rev1 = initial["revision"].as_u64().expect("rev1");
    let submit_id = initial["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["name"] == "submit")
        .expect("submit node")["id"]
        .as_u64()
        .unwrap() as u32;

    // Mutate state and commit to advance semantic revision.
    rt.update(|s, _| s.show_extra = true);
    rt.frame(1.0 / 60.0);

    let diff = tracker.diff_json(rt.core(), "main", 2, true, Some(rev1), &policy);
    assert_eq!(diff["full"], false);
    assert_eq!(diff["baseRevision"], rev1);
    let rev2 = diff["revision"].as_u64().expect("rev2");
    assert!(rev2 > rev1);
    assert_eq!(diff["added"].as_array().unwrap().len(), 1);
    let serialized = diff.to_string();
    assert!(!serialized.contains("PRIVATE_TEXT_MUST_NOT_APPEAR"));
    assert!(!serialized.contains("secret-dynamic-key"));

    // Stale revision action MUST be rejected without mutating app state.
    assert_eq!(check_revision_fence(rev1, rev2), Err((rev1, rev2)));
    let stale = dispatch_semantic_action(
        rt.core_mut(),
        &tracker,
        rev1,
        &ActionTarget::NodeId(submit_id),
        SemanticAction::Click,
        None,
    );
    assert_eq!(
        stale,
        Err(ActionDispatchError::StaleRevision {
            requested: rev1,
            current: rev2
        })
    );
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.clicks, 0, "stale action must not fire handler");

    // Current revision action succeeds; a second back-to-back action before the next frame MUST be
    // rejected as stale because `rt.stale()` reports the queued action.
    let ok = dispatch_semantic_action(
        rt.core_mut(),
        &tracker,
        rev2,
        &ActionTarget::NodeId(submit_id),
        SemanticAction::Click,
        None,
    );
    assert_eq!(ok, Ok(()));
    let second = dispatch_semantic_action(
        rt.core_mut(),
        &tracker,
        rev2,
        &ActionTarget::NodeId(submit_id),
        SemanticAction::Click,
        None,
    );
    assert_eq!(
        second,
        Err(ActionDispatchError::StalePending { current: rev2 })
    );
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.clicks, 1);

    // Prior allowKeys query must never leak into strict `recent_deltas_for_policy`.
    let allow_policy = PrivacyPolicy::Allowlist {
        keys: vec!["secret-dynamic-key".into()],
    };
    tracker.observe(rt.core(), &allow_policy);
    rt.update(|s, tx| {
        s.show_extra = false;
        tx.settle();
    });
    rt.frame(1.0 / 60.0);
    tracker.observe(rt.core(), &allow_policy);
    rt.update(|s, _| s.show_extra = true);
    rt.frame(1.0 / 60.0);
    tracker.observe(rt.core(), &allow_policy);
    let allowed_deltas = tracker.recent_deltas_for_policy(&allow_policy);
    assert!(
        allowed_deltas.iter().any(|d| d
            .added
            .iter()
            .any(|n| n.static_name.as_deref() == Some("secret-dynamic-key"))),
        "allowlisted delta must capture allowlisted key before strict stripping"
    );
    let strict_deltas = tracker.recent_deltas_for_policy(&PrivacyPolicy::Strict);
    for d in &strict_deltas {
        for n in &d.added {
            assert_ne!(n.static_name.as_deref(), Some("secret-dynamic-key"));
        }
        for u in &d.updated {
            assert_ne!(u.node.static_name.as_deref(), Some("secret-dynamic-key"));
        }
    }

    // Bounded history eviction triggers explicit `full: true` with `base_evicted_or_unknown`.
    for i in 0..(MAX_HISTORY_SNAPSHOTS + 6) {
        rt.update(|s, _| s.show_extra = i % 2 == 0);
        rt.frame(1.0 / 60.0);
        tracker.observe(rt.core(), &policy);
    }
    assert!(tracker.history_len() <= MAX_HISTORY_SNAPSHOTS);
    let fallback = tracker.diff_json(rt.core(), "main", 99, true, Some(rev1), &policy);
    assert_eq!(fallback["full"], true);
    assert_eq!(fallback["reason"], "base_evicted_or_unknown");

    tracker.trim_idle();
    assert_eq!(tracker.history_len(), 1);
    assert!(tracker.recent_deltas_for_policy(&policy).is_empty());
}

#[test]
fn windows_pipe_name_validation_rejects_remote_and_malformed_paths() {
    assert_eq!(
        normalize_windows_pipe_name(r"\\.\pipe\rune-inspect-123").unwrap(),
        r"\\.\pipe\rune-inspect-123"
    );
    assert_eq!(
        normalize_windows_pipe_name("//./pipe/rune/app-1").unwrap(),
        r"\\.\pipe\rune\app-1"
    );
    for bad in [
        "",
        "C:\\temp\\rune.sock",
        "/tmp/rune.sock",
        r"\\remote-host\pipe\rune",
        r"\\.\pipe\",
        r"\\.\pipe\\double",
        r"\\.\pipe\trailing\",
        r"\\.\pipe\..\escape",
        "\\\\.\\pipe\\bad\0nul",
        "\\\\.\\pipe\\bad\nctrl",
    ] {
        assert!(
            normalize_windows_pipe_name(bad).is_err(),
            "expected error for pipe path {bad:?}"
        );
    }
    let too_long = format!(r"\\.\pipe\{}", "a".repeat(260));
    assert!(normalize_windows_pipe_name(&too_long).is_err());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn capture_writer_persists_runecap_bytes_off_ui_thread() {
    #[cfg(any(unix, windows))]
    {
        use super::transport::{CaptureWriteJob, InspectServer, ReplyHandle};
        use std::sync::Arc;

        let sock_path = {
            #[cfg(unix)]
            {
                PathBuf::from(format!("/tmp/rune-capw-{}.sock", std::process::id()))
            }
            #[cfg(windows)]
            {
                PathBuf::from(format!(r"\\.\pipe\rune-capw-{}", std::process::id()))
            }
        };
        let out_path =
            std::env::temp_dir().join(format!("rune-capw-{}.runecap", std::process::id()));
        std::fs::remove_file(&out_path).ok();
        let server = InspectServer::bind(&sock_path, true, Arc::new(|| {})).expect("bind");
        let writer = server.snap_writer().expect("writer");
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let reply = ReplyHandle::new(Some(json!(8)), tx);
        let mut rt = Runtime::new(
            (),
            |_: &(), _| crate::el().trace_name("w_root").size(64.0, 64.0),
            (64.0, 64.0),
            Env::new(false, 1.0),
        );
        rt.frame(1.0 / 60.0);
        let opts = crate::rewind::capture::CaptureOptions::default();
        let cap = crate::rewind::capture::prepare_runecap_core(
            rt.core(),
            None,
            None,
            None,
            None,
            None,
            4,
            &opts,
        );
        writer.submit_capture(CaptureWriteJob {
            window: "main".into(),
            frame: 4,
            revision: rt.core().commit.commits,
            path: out_path.clone(),
            max_bytes: DEFAULT_CAPTURE_MAX_BYTES,
            capture: Box::new(cap),
            reply,
        });
        let resp: Value = rx
            .recv_timeout(Duration::from_secs(3))
            .expect("capture reply");
        assert_eq!(resp["id"], 8);
        assert_eq!(resp["result"]["privacyMode"], "strict_allowlist");
        let saved = std::fs::read(&out_path).expect("saved runecap");
        assert_eq!(resp["result"]["bytes"], saved.len());
        let decoded =
            crate::rewind::capture::decode_runecap(&saved).expect("valid encoded .runecap");
        assert_eq!(decoded.identity.presented_frame, 4);
        assert_eq!(decoded.identity.window_label, None);
        std::fs::remove_file(&out_path).ok();
        drop(writer);
        drop(server);
        #[cfg(unix)]
        std::fs::remove_file(&sock_path).ok();
    }
}

#[cfg(any(unix, windows))]
#[test]
fn dropping_server_with_inflight_reply_does_not_deadlock() {
    use super::protocol::ERR_SHUTDOWN;
    use super::transport::InspectServer;
    use std::io::{BufRead, BufReader, Write};
    use std::sync::Arc;

    let path = {
        #[cfg(unix)]
        {
            PathBuf::from(format!("/tmp/rune-inflight-{}.sock", std::process::id()))
        }
        #[cfg(windows)]
        {
            PathBuf::from(format!(r"\\.\pipe\rune-inflight-{}", std::process::id()))
        }
    };
    let server = InspectServer::bind(&path, true, Arc::new(|| {})).expect("bind");
    let client_path = path.clone();
    let client_thread = std::thread::spawn(move || {
        #[cfg(unix)]
        let mut stream = std::os::unix::net::UnixStream::connect(&client_path).unwrap();
        #[cfg(windows)]
        let mut stream = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&client_path)
            .unwrap();
        stream
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":77,\"method\":\"tree\"}\n")
            .unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).ok();
        line
    });

    let deadline = crate::time::now() + Duration::from_secs(3);
    let inflight = loop {
        if let Some(req) = server.try_recv() {
            break req;
        }
        assert!(
            crate::time::now() < deadline,
            "timed out waiting for inflight request"
        );
        std::thread::sleep(Duration::from_millis(2));
    };

    // Drop the server WHILE `inflight.reply` is still held (simulating a parked frame capture
    // callback). Must return immediately without deadlocking on the client thread.
    drop(server);
    drop(inflight);

    let reply_line = client_thread.join().expect("client exited");
    if !reply_line.is_empty() {
        let v: Value = serde_json::from_str(&reply_line).unwrap();
        assert_eq!(v["id"], 77);
        assert_eq!(v["error"]["code"], ERR_SHUTDOWN);
    }
    #[cfg(unix)]
    std::fs::remove_file(&path).ok();
}

#[cfg(windows)]
mod windows_roundtrip {
    use std::fs::OpenOptions;
    use std::io::{BufRead, BufReader, Write};
    use std::os::windows::io::AsRawHandle;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use serde_json::{Value, json};

    use super::super::MAX_REQUEST_BYTES;
    use super::super::protocol::{ERR_INVALID_REQUEST, ERR_METHOD_NOT_FOUND, ERR_PARSE, Method};
    use super::super::transport::InspectServer;
    use super::super::windows::verify_owner_only_dacl;

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_pipe_path(tag: &str) -> PathBuf {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        PathBuf::from(format!(
            r"\\.\pipe\rune-insp-test-{tag}-{}-{n}",
            std::process::id()
        ))
    }

    fn wait_for_request(server: &InspectServer) -> super::super::transport::IncomingRequest {
        let deadline = crate::time::now() + Duration::from_secs(3);
        loop {
            if let Some(req) = server.try_recv() {
                return req;
            }
            assert!(
                crate::time::now() < deadline,
                "timed out waiting for pipe request"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn windows_named_pipe_dacl_roundtrip_hijack_and_bounds() {
        let pipe = temp_pipe_path("rt");
        let wakes = Arc::new(AtomicUsize::new(0));
        let wakes_bg = Arc::clone(&wakes);
        let server = InspectServer::bind(
            &pipe,
            true,
            Arc::new(move || {
                wakes_bg.fetch_add(1, Ordering::SeqCst);
            }),
        )
        .expect("bind windows inspect pipe");

        // Duplicate bind on the same live pipe name MUST fail (FILE_FLAG_FIRST_PIPE_INSTANCE).
        assert!(InspectServer::bind(&pipe, true, Arc::new(|| {})).is_err());

        // Non-pipe filesystem path MUST be rejected cleanly.
        assert!(
            InspectServer::bind(
                std::path::Path::new(r"C:\temp\not-a-pipe.sock"),
                true,
                Arc::new(|| {})
            )
            .is_err()
        );

        let mut client = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&pipe)
            .expect("open client pipe");

        // Verify kernel object DACL contains exactly one ACE for the current user SID.
        let (ace_count, owner_matches) =
            verify_owner_only_dacl(client.as_raw_handle()).expect("query pipe DACL");
        assert_eq!(ace_count, 1, "pipe DACL must contain exactly one ACE");
        assert!(
            owner_matches,
            "single ACE must grant access only to current user SID"
        );

        let mut reader = BufReader::new(client.try_clone().expect("clone pipe handle"));

        // 1. Malformed JSON -> -32700.
        client.write_all(b"{bad json\n").unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let err: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(err["error"]["code"], ERR_PARSE);

        // 2. Unknown method -> -32601.
        line.clear();
        client
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"nope\"}\n")
            .unwrap();
        reader.read_line(&mut line).unwrap();
        let err: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(err["id"], 2);
        assert_eq!(err["error"]["code"], ERR_METHOD_NOT_FOUND);

        // 3. Valid request wakes event loop and delivers reply.
        let pipe_clone = pipe.clone();
        let handle = std::thread::spawn(move || {
            let mut c = OpenOptions::new()
                .read(true)
                .write(true)
                .open(&pipe_clone)
                .unwrap();
            c.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":42,\"method\":\"tree\"}\n")
                .unwrap();
            let mut resp = String::new();
            BufReader::new(c).read_line(&mut resp).unwrap();
            serde_json::from_str::<Value>(&resp).unwrap()
        });
        let incoming = wait_for_request(&server);
        assert!(wakes.load(Ordering::SeqCst) >= 1);
        assert!(matches!(
            incoming.request.method,
            Method::Tree { window: None }
        ));
        incoming
            .reply
            .send_ok(json!({ "frame": 7, "revision": 3, "window": "main", "tree": {} }));
        let resp = handle.join().unwrap();
        assert_eq!(resp["id"], 42);
        assert_eq!(resp["result"]["frame"], 7);
        assert_eq!(resp["result"]["revision"], 3);

        // 4. Oversized request line -> -32600.
        let mut big = vec![b'a'; MAX_REQUEST_BYTES + 16];
        big.push(b'\n');
        client.write_all(&big).ok();
        line.clear();
        reader.read_line(&mut line).unwrap();
        let err: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(err["error"]["code"], ERR_INVALID_REQUEST);

        drop(reader);
        drop(client);
        drop(server);

        // After shutdown/drop, re-binding succeeds once detached client threads release handles.
        let rebind_deadline = crate::time::now() + Duration::from_secs(2);
        let rebound = loop {
            match InspectServer::bind(&pipe, true, Arc::new(|| {})) {
                Ok(s) => break s,
                Err(_) if crate::time::now() < rebind_deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(err) => panic!("rebind pipe failed: {err}"),
            }
        };
        drop(rebound);
    }
}

#[test]
fn hello_payload_advertises_rune_version_and_rev() {
    use super::protocol::hello_result;
    use super::{RUNE_BUILD_REV, RUNE_PKG_VERSION};

    let hello = hello_result(Some("main"), vec![], 1);
    assert_eq!(hello["runeVersion"], RUNE_PKG_VERSION);
    if RUNE_BUILD_REV.is_empty() {
        assert!(hello["runeRev"].is_null());
    } else {
        assert_eq!(hello["runeRev"], RUNE_BUILD_REV);
    }
}

#[cfg(unix)]
#[test]
fn unix_long_socket_path_bind_connect_stale_replace_and_cleanup() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::protocol::{Method, hello_result};
    use super::transport::InspectServer;
    use super::unix::{bind_unix_listener, connect_unix_stream};

    let root = std::env::temp_dir().join(format!(
        "rune-insp-long-{}",
        std::process::id()
    ));
    let deep_dir = root
        .join("nested-checkout-alpha")
        .join("workspace-deep-nesting-gamma")
        .join("target")
        .join("verify-long-unix-socket-server")
        .join("scratch")
        .join("runtime-beta");
    std::fs::create_dir_all(&deep_dir).expect("create deep dir");
    let long_sock = deep_dir.join("inspect.sock");
    assert!(
        long_sock.as_os_str().len() > 120,
        "expected >120-byte socket path, got {} bytes",
        long_sock.as_os_str().len()
    );
    std::fs::remove_file(&long_sock).ok();

    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_bg = Arc::clone(&wakes);
    let server = InspectServer::bind(
        &long_sock,
        true,
        Arc::new(move || {
            wakes_bg.fetch_add(1, Ordering::SeqCst);
        }),
    )
    .expect("bind >120-byte inspect socket");

    let mode = std::fs::symlink_metadata(&long_sock)
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600, "long-path socket must be owner-only 0600");

    // Duplicate live bind on the same long path must fail.
    assert!(InspectServer::bind(&long_sock, true, Arc::new(|| {})).is_err());

    // Roundtrip `hello` over the >120-byte socket path.
    let sock_clone = long_sock.clone();
    let client = std::thread::spawn(move || {
        let mut s = connect_unix_stream(&sock_clone).expect("connect >120-byte socket");
        s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        s.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"hello\"}\n")
            .unwrap();
        let mut resp = String::new();
        BufReader::new(s).read_line(&mut resp).unwrap();
        serde_json::from_str::<Value>(&resp).unwrap()
    });

    let deadline = crate::time::now() + Duration::from_secs(3);
    let incoming = loop {
        if let Some(req) = server.try_recv() {
            break req;
        }
        assert!(crate::time::now() < deadline, "timed out waiting for hello");
        std::thread::sleep(Duration::from_millis(2));
    };
    assert!(matches!(incoming.request.method, Method::Hello));
    incoming.reply.send_ok(hello_result(Some("main"), vec![], 1));

    let resp = client.join().unwrap();
    assert_eq!(resp["id"], 7);
    assert_eq!(resp["result"]["protocol"], super::PROTOCOL_NAME);
    assert_eq!(resp["result"]["runeVersion"], super::RUNE_PKG_VERSION);

    // Dropping server unblocks accept thread over the long path and unlinks the socket.
    drop(server);
    assert!(!long_sock.exists(), "long-path socket must be removed on drop");

    // Stale socket at a >120-byte path is detected and replaced cleanly.
    {
        let _stale = bind_unix_listener(&long_sock).expect("bind stale long socket");
    }
    assert!(long_sock.exists());
    let server2 = InspectServer::bind(&long_sock, true, Arc::new(|| {}))
        .expect("replace stale long-path socket");
    drop(server2);
    assert!(!long_sock.exists());

    // Regular file at a >120-byte path is refused.
    std::fs::write(&long_sock, b"keep").unwrap();
    assert!(InspectServer::bind(&long_sock, true, Arc::new(|| {})).is_err());
    assert_eq!(std::fs::read(&long_sock).unwrap(), b"keep");

    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn parse_and_eval_a11y_audit_roundtrip_and_strict_redaction() {
    use crate::a11y::A11yAuditRule;
    use super::query::eval_a11y_audit;

    let ParseOutcome::Request(req) = parse_line(
        r#"{"jsonrpc":"2.0","id":42,"method":"a11y.audit","params":{"window":"main","contrast":true,"minTargetSize":20.0,"disable":["duplicate-sibling-name"],"allowKeys":["legacy-icon"]}}"#,
    ) else {
        panic!("expected a11y.audit");
    };
    let options = match req.method {
        Method::A11yAudit(m) => {
            assert_eq!(m.window.as_deref(), Some("main"));
            assert!(m.options.is_enabled(A11yAuditRule::LowTextContrast));
            assert!(!m.options.is_enabled(A11yAuditRule::DuplicateSiblingName));
            m.options
        }
        other => panic!("unexpected {other:?}"),
    };

    // Unknown rule slug is rejected with ERR_INVALID_PARAMS.
    let ParseOutcome::Error(Some(err)) = parse_line(
        r#"{"jsonrpc":"2.0","id":43,"method":"a11y.audit","params":{"disable":["not-a-rule"]}}"#,
    ) else {
        panic!("expected invalid params error");
    };
    assert_eq!(err["error"]["code"], ERR_INVALID_PARAMS);

    // Evaluate against a headless runtime with an unnamed icon button, a 16x16 hit box, and a
    // secure unnamed text input.
    #[derive(Default)]
    struct AuditState {
        secret: crate::TextEdit,
    }
    fn view(s: &AuditState, _: &mut Cx<AuditState>) -> El {
        crate::col().w_full().gap(8.0)
            .child(
                crate::el()
                    .key("legacy-icon")
                    .role("button")
                    .size(32.0, 32.0)
                    .on_press(|_: &mut AuditState| {}),
            )
            .child(
                crate::el()
                    .key("tiny-hit")
                    .size(16.0, 16.0)
                    .on_background_press(|_: &mut AuditState| {}),
            )
            .child(
                crate::row()
                    .key("public-wrap")
                    .role("button")
                    .label("Action")
                    .size(80.0, 32.0)
                    .on_press(|_: &mut AuditState| {})
                    .child(
                        crate::el()
                            .key("secure-child-img")
                            .role("img")
                            .secure()
                            .label("SECRET_IMG_MUST_NOT_LEAK")
                            .size(16.0, 16.0),
                    ),
            )
            .child(
                crate::text_input(&s.secret, crate::tok::type_::BODY)
                    .key("secret-box")
                    .single_line()
                    .secure()
                    .size(120.0, 32.0)
                    .on_edit(|s: &mut AuditState| &mut s.secret),
            )
    }

    let mut rt = Runtime::new(
        AuditState { secret: crate::TextEdit::new("TOP_SECRET_VALUE").secure() },
        view,
        (320.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(1.0 / 60.0);

    let payload = eval_a11y_audit(rt.core(), &options, "main", 5, true);
    assert_eq!(payload["window"], "main");
    assert_eq!(payload["frame"], 5);
    assert_eq!(payload["idle"], true);
    // legacy-icon is allowed by allowKeys; tiny-hit (< 20pt) and secret-box (unnamed) remain.
    let issues = payload["issues"].as_array().expect("issues array");
    assert_eq!(payload["count"], 2);
    assert_eq!(issues.len(), 2);
    assert!(issues.iter().any(|i| i["key"] == "tiny-hit" && i["rule"] == "small-target"));
    let secret_issue = issues
        .iter()
        .find(|i| i["key"] == "secret-box" && i["rule"] == "unnamed-control")
        .expect("secret-box issue");
    assert!(
        secret_issue["detail"].as_str().unwrap_or("").contains("redacted"),
        "expected redacted detail on secure node, got: {secret_issue}"
    );
    let serialized = payload.to_string();
    assert!(!serialized.contains("TOP_SECRET_VALUE"));
    assert!(!serialized.contains("SECRET_IMG_MUST_NOT_LEAK"));
}

#[test]
fn dispatch_semantic_action_rejects_pending_clipboard_and_input() {
    #[derive(Default)]
    struct State {
        clicks: u32,
    }
    fn view(_: &State, _: &mut Cx<State>) -> El {
        crate::col().trace_name("root").size(200.0, 120.0).child(
            crate::el()
                .key("submit-btn")
                .trace_name("submit")
                .size(80.0, 28.0)
                .on_press(|st: &mut State| st.clicks += 1),
        )
    }

    let mut rt = Runtime::new(State::default(), view, (200.0, 120.0), Env::new(false, 1.0));
    rt.frame(1.0 / 60.0);

    let mut tracker = SemanticTracker::default();
    let initial = tracker.diff_json(rt.core(), "main", 1, true, None, &PrivacyPolicy::Strict);
    let rev = initial["revision"].as_u64().expect("revision");
    let submit_id = initial["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["name"] == "submit")
        .expect("submit node")["id"]
        .as_u64()
        .unwrap() as u32;

    assert!(!rt.core().stale());
    assert!(!rt.core().has_pending_input());
    assert!(!rt.core().has_pending_clipboard());

    // Pending clipboard work without `stale()` or `has_pending_input()` must still fence actions.
    rt.core_mut().queue_paste_request(None);
    assert!(!rt.core().stale());
    assert!(!rt.core().has_pending_input());
    assert!(rt.core().has_pending_clipboard());
    assert_eq!(
        dispatch_semantic_action(
            rt.core_mut(),
            &tracker,
            rev,
            &ActionTarget::NodeId(submit_id),
            SemanticAction::Click,
            None,
        ),
        Err(ActionDispatchError::StalePending { current: rev }),
    );

    // Clearing pending clipboard work allows queuing; pending input then fences a second action.
    rt.core_mut().cancel_pending_pastes();
    assert!(!rt.core().has_pending_clipboard());
    assert_eq!(
        dispatch_semantic_action(
            rt.core_mut(),
            &tracker,
            rev,
            &ActionTarget::NodeId(submit_id),
            SemanticAction::Click,
            None,
        ),
        Ok(()),
    );
    assert!(rt.core().has_pending_input());
    assert_eq!(
        dispatch_semantic_action(
            rt.core_mut(),
            &tracker,
            rev,
            &ActionTarget::NodeId(submit_id),
            SemanticAction::Click,
            None,
        ),
        Err(ActionDispatchError::StalePending { current: rev }),
    );
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.clicks, 1);
}

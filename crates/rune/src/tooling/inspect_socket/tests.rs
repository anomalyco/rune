use std::io::BufReader;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};

use super::protocol::{
    ClockMode, ERR_INVALID_PARAMS, ERR_INVALID_REQUEST, ERR_METHOD_NOT_FOUND, ERR_PARSE, Method,
    ParseOutcome, SUPPORTED_METHODS, WaitCondition, error_response, hello_result, ok_response,
    parse_line,
};
use super::transport::{LineRead, read_bounded_line};
use super::{
    DEFAULT_WAIT_TIMEOUT_S, MAX_CLOCK_ADVANCE_S, MAX_INPUT_EVENTS, MAX_WAIT_TIMEOUT_S,
    PROTOCOL_NAME, PROTOCOL_VERSION, TOOLING_DISABLED_ERROR,
    VirtualClock, check_launch_support,
};
use crate::el::El;
use crate::runtime::{Cx, Env, Runtime};

#[test]
fn parse_empty_and_whitespace_lines_ignored() {
    assert!(matches!(parse_line(""), ParseOutcome::Empty));
    assert!(matches!(parse_line("   \t\r\n  "), ParseOutcome::Empty));
}

#[test]
fn parse_malformed_json_and_invalid_envelopes_never_panic() {
    for raw in [
        "{",
        "not json at all",
        "\"unterminated",
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tree\"",
    ] {
        let ParseOutcome::Error(Some(resp)) = parse_line(raw) else {
            panic!("expected parse error for {raw:?}");
        };
        assert_eq!(resp["jsonrpc"], "2.0");
        assert_eq!(resp["id"], Value::Null);
        assert_eq!(resp["error"]["code"], ERR_PARSE);
    }

    for (raw, expected_id) in [
        ("42", Value::Null),
        ("\"hello\"", Value::Null),
        ("true", Value::Null),
        ("null", Value::Null),
        ("[{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"hello\"}]", Value::Null),
        ("{\"id\":7,\"method\":\"hello\"}", json!(7)),
        ("{\"jsonrpc\":\"1.0\",\"id\":\"a\",\"method\":\"hello\"}", json!("a")),
        ("{\"jsonrpc\":\"2.0\",\"id\":9}", json!(9)),
        ("{\"jsonrpc\":\"2.0\",\"id\":9,\"method\":123}", json!(9)),
        ("{\"jsonrpc\":\"2.0\",\"id\":[1,2],\"method\":\"hello\"}", Value::Null),
        ("{\"jsonrpc\":\"2.0\",\"id\":{\"a\":1},\"method\":\"hello\"}", Value::Null),
    ] {
        let ParseOutcome::Error(Some(resp)) = parse_line(raw) else {
            panic!("expected invalid request error for {raw:?}");
        };
        assert_eq!(resp["id"], expected_id, "raw={raw}");
        assert_eq!(resp["error"]["code"], ERR_INVALID_REQUEST, "raw={raw}");
    }
}

#[test]
fn parse_unknown_method_and_notification_semantics() {
    let ParseOutcome::Error(Some(resp)) =
        parse_line(r#"{"jsonrpc":"2.0","id":"req-1","method":"bogus"}"#)
    else {
        panic!("expected method not found");
    };
    assert_eq!(resp["id"], "req-1");
    assert_eq!(resp["error"]["code"], ERR_METHOD_NOT_FOUND);

    // Notifications (no `id` field) suppress method/param error replies per JSON-RPC 2.0.
    assert!(matches!(
        parse_line(r#"{"jsonrpc":"2.0","method":"bogus"}"#),
        ParseOutcome::Error(None)
    ));
    assert!(matches!(
        parse_line(r#"{"jsonrpc":"2.0","method":"snap","params":{}}"#),
        ParseOutcome::Error(None)
    ));

    // Valid notification produces `id: None`.
    let ParseOutcome::Request(req) = parse_line(r#"{"jsonrpc":"2.0","method":"hello"}"#) else {
        panic!("expected valid notification");
    };
    assert_eq!(req.id, None);
    assert!(matches!(req.method, Method::Hello));

    // Explicit `id: null` is still a call expecting a reply.
    let ParseOutcome::Request(req) =
        parse_line(r#"{"jsonrpc":"2.0","id":null,"method":"windows"}"#)
    else {
        panic!("expected valid request with null id");
    };
    assert_eq!(req.id, Some(Value::Null));
    assert!(matches!(req.method, Method::Windows));
}

#[test]
fn parse_params_must_be_object_or_null() {
    for raw in [
        r#"{"jsonrpc":"2.0","id":1,"method":"tree","params":[]}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"tree","params":"main"}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"tree","params":123}"#,
    ] {
        let ParseOutcome::Error(Some(resp)) = parse_line(raw) else {
            panic!("expected invalid params for {raw}");
        };
        assert_eq!(resp["error"]["code"], ERR_INVALID_PARAMS);
    }

    let ParseOutcome::Request(req) =
        parse_line(r#"{"jsonrpc":"2.0","id":1,"method":"tree","params":null}"#)
    else {
        panic!("expected tree with null params");
    };
    assert!(matches!(req.method, Method::Tree { window: None }));
}

#[test]
fn parse_tree_and_snap_validation() {
    let ParseOutcome::Request(req) =
        parse_line(r#"{"jsonrpc":"2.0","id":2,"method":"tree","params":{"window":"gallery"}}"#)
    else {
        panic!("expected tree");
    };
    assert!(matches!(req.method, Method::Tree { window: Some(ref w) } if w == "gallery"));

    // Empty window name rejected.
    let ParseOutcome::Error(Some(resp)) =
        parse_line(r#"{"jsonrpc":"2.0","id":2,"method":"tree","params":{"window":""}}"#)
    else {
        panic!("expected invalid params");
    };
    assert_eq!(resp["error"]["code"], ERR_INVALID_PARAMS);

    // Valid snap with rect.
    let ParseOutcome::Request(req) = parse_line(
        r#"{"jsonrpc":"2.0","id":3,"method":"snap","params":{"path":"/tmp/out.png","rect":[10,20,300,200],"window":"main"}}"#,
    ) else {
        panic!("expected snap");
    };
    match req.method {
        Method::Snap { window, path, rect } => {
            assert_eq!(window.as_deref(), Some("main"));
            assert_eq!(path, PathBuf::from("/tmp/out.png"));
            assert_eq!(rect, Some([10.0, 20.0, 300.0, 200.0]));
        }
        other => panic!("unexpected {other:?}"),
    }

    // Invalid snap paths and rects.
    for bad in [
        r#"{"jsonrpc":"2.0","id":1,"method":"snap","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"snap","params":{"path":""}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"snap","params":{"path":"a\u0000b.png"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"snap","params":{"path":"a.png","rect":[0,0,10]}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"snap","params":{"path":"a.png","rect":[0,0,0,10]}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"snap","params":{"path":"a.png","rect":[0,0,10,-5]}}"#,
    ] {
        let ParseOutcome::Error(Some(resp)) = parse_line(bad) else {
            panic!("expected snap error for {bad}");
        };
        assert_eq!(resp["error"]["code"], ERR_INVALID_PARAMS, "bad={bad}");
    }
}

#[test]
fn parse_input_inline_event_batch_and_bounds() {
    // Inline script event object (most ergonomic form).
    let ParseOutcome::Request(req) = parse_line(
        r#"{"jsonrpc":"2.0","id":10,"method":"input","params":{"type":"tap","key":"login","window":"auth"}}"#,
    ) else {
        panic!("expected inline input");
    };
    match req.method {
        Method::Input { window, events, await_frame, paced, timeout } => {
            assert_eq!(window.as_deref(), Some("auth"));
            assert_eq!(events.len(), 3, "tap expands to move + down + up");
            assert!(await_frame);
            assert!(!paced);
            assert_eq!(timeout, Duration::from_secs_f64(DEFAULT_WAIT_TIMEOUT_S));
        }
        other => panic!("unexpected {other:?}"),
    }

    // Wrapped single event with `awaitFrame: false`.
    let ParseOutcome::Request(req) = parse_line(
        r#"{"jsonrpc":"2.0","id":11,"method":"input","params":{"awaitFrame":false,"timeout":2.5,"event":{"type":"type","text":"hi"}}}"#,
    ) else {
        panic!("expected wrapped input");
    };
    match req.method {
        Method::Input { window, events, await_frame, paced, timeout } => {
            assert_eq!(window, None);
            assert_eq!(events.len(), 2);
            assert!(!await_frame);
            assert!(!paced);
            assert_eq!(timeout, Duration::from_secs_f64(2.5));
        }
        other => panic!("unexpected {other:?}"),
    }

    // Batch events array.
    let ParseOutcome::Request(req) = parse_line(
        r#"{"jsonrpc":"2.0","id":12,"method":"input","params":{"events":[{"type":"key","name":"Enter"},{"type":"move","x":10,"y":20}]}}"#,
    ) else {
        panic!("expected events array");
    };
    match req.method {
        Method::Input { events, .. } => assert_eq!(events.len(), 2),
        other => panic!("unexpected {other:?}"),
    }

    // Over-sized gesture expansion rejected (`dur: 60` => 7200 steps > MAX_INPUT_EVENTS).
    let ParseOutcome::Error(Some(resp)) = parse_line(
        r#"{"jsonrpc":"2.0","id":13,"method":"input","params":{"type":"drag","x":0,"y":0,"dx":100,"dy":0,"dur":60}}"#,
    ) else {
        panic!("expected expansion cap error");
    };
    assert_eq!(resp["error"]["code"], ERR_INVALID_PARAMS);
    assert!(
        resp["error"]["message"]
            .as_str()
            .unwrap()
            .contains(&MAX_INPUT_EVENTS.to_string())
    );

    // Invalid empty params / bad timeout.
    for bad in [
        r#"{"jsonrpc":"2.0","id":1,"method":"input","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"input","params":{"events":"nope"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"input","params":{"event":[]}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"input","params":{"type":"key","name":"Enter","timeout":1e300}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"input","params":{"type":"key","name":"Enter","timeout":-1}}"#,
    ] {
        let ParseOutcome::Error(Some(resp)) = parse_line(bad) else {
            panic!("expected invalid params for {bad}");
        };
        assert_eq!(resp["error"]["code"], ERR_INVALID_PARAMS, "bad={bad}");
    }
}

#[test]
fn parse_wait_and_clock_validation() {
    let ParseOutcome::Request(req) = parse_line(
        r#"{"jsonrpc":"2.0","id":20,"method":"wait","params":{"key":"gallery","text":"Ready","idle":true,"frame":5,"timeout":3.0}}"#,
    ) else {
        panic!("expected wait");
    };
    match req.method {
        Method::Wait { window, condition, timeout } => {
            assert_eq!(window, None);
            assert_eq!(condition.key.as_deref(), Some("gallery"));
            assert_eq!(condition.text.as_deref(), Some("Ready"));
            assert!(condition.idle);
            assert_eq!(condition.frame, Some(5));
            assert_eq!(timeout, Duration::from_secs(3));
        }
        other => panic!("unexpected {other:?}"),
    }

    for bad in [
        r#"{"jsonrpc":"2.0","id":1,"method":"wait","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"wait","params":{"idle":false}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"wait","params":{"key":""}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"wait","params":{"text":""}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"wait","params":{"frame":-1}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"wait","params":{"frame":1.5}}"#,
        &format!(r#"{{"jsonrpc":"2.0","id":1,"method":"wait","params":{{"idle":true,"timeout":{}}}}}"#, MAX_WAIT_TIMEOUT_S + 1.0),
    ] {
        let ParseOutcome::Error(Some(resp)) = parse_line(bad) else {
            panic!("expected wait error for {bad}");
        };
        assert_eq!(resp["error"]["code"], ERR_INVALID_PARAMS, "bad={bad}");
    }

    let ParseOutcome::Request(req) = parse_line(
        r#"{"jsonrpc":"2.0","id":21,"method":"clock","params":{"mode":"virtual","advance":0.016}}"#,
    ) else {
        panic!("expected clock");
    };
    match req.method {
        Method::Clock { mode, advance, await_frame, .. } => {
            assert_eq!(mode, Some(ClockMode::Virtual));
            assert_eq!(advance, Some(0.016));
            assert!(await_frame);
        }
        other => panic!("unexpected {other:?}"),
    }

    for bad in [
        r#"{"jsonrpc":"2.0","id":1,"method":"clock","params":{"mode":"manual"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"clock","params":{"mode":"wall","advance":0.016}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"clock","params":{"advance":-0.1}}"#,
        &format!(r#"{{"jsonrpc":"2.0","id":1,"method":"clock","params":{{"advance":{}}}}}"#, MAX_CLOCK_ADVANCE_S + 1.0),
    ] {
        let ParseOutcome::Error(Some(resp)) = parse_line(bad) else {
            panic!("expected clock error for {bad}");
        };
        assert_eq!(resp["error"]["code"], ERR_INVALID_PARAMS, "bad={bad}");
    }
}

#[test]
fn read_bounded_line_handles_lf_crlf_chunks_limits_and_utf8() {
    // Tiny capacity forces `\r` and `\n` to split across `fill_buf()` calls.
    let mut reader = BufReader::with_capacity(2, &b"abcd\r\nefgh\nlast"[..]);
    assert_eq!(read_bounded_line(&mut reader, 4).unwrap(), LineRead::Line("abcd".into()));
    assert_eq!(read_bounded_line(&mut reader, 4).unwrap(), LineRead::Line("efgh".into()));
    assert_eq!(read_bounded_line(&mut reader, 4).unwrap(), LineRead::Line("last".into()));
    assert_eq!(read_bounded_line(&mut reader, 4).unwrap(), LineRead::Eof);

    // Exact bound succeeds; 1 byte over returns `TooLarge`.
    let mut exact = BufReader::new(&b"12345\n"[..]);
    assert_eq!(read_bounded_line(&mut exact, 5).unwrap(), LineRead::Line("12345".into()));

    let mut over = BufReader::new(&b"123456\n"[..]);
    assert_eq!(read_bounded_line(&mut over, 5).unwrap(), LineRead::TooLarge);

    let mut over_no_nl = BufReader::with_capacity(4, &b"1234567890"[..]);
    assert_eq!(read_bounded_line(&mut over_no_nl, 5).unwrap(), LineRead::TooLarge);

    // Invalid UTF-8 does not panic.
    let mut bad_utf8 = BufReader::new(&[0xFF, 0xFE, b'\n'][..]);
    assert_eq!(read_bounded_line(&mut bad_utf8, 16).unwrap(), LineRead::InvalidUtf8);
}

#[test]
fn wait_condition_matches_live_tree_and_redacts_secure_fields() {
    struct State {
        ready: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = crate::col()
            .key("root")
            .size(200.0, 120.0)
            .child(crate::text("Welcome back").key("greeting"))
            .child(crate::el().key("action").label("Sign in").size(80.0, 24.0))
            .child(
                crate::text("hunter2-secret")
                    .key("password")
                    .label("hunter2-label")
                    .secure(),
            );
        if s.ready {
            root = root.child(crate::text("Gallery loaded").key("gallery"));
        }
        root
    }

    let mut rt = Runtime::new(
        State { ready: false },
        view,
        (200.0, 120.0),
        Env { scale: 1.0, system_dark: false },
    );
    rt.frame(1.0 / 60.0);

    let by_key = WaitCondition { key: Some("greeting".into()), ..Default::default() };
    assert!(!by_key.matches(rt.core(), 0, true), "must require at least 1 presented frame");
    assert!(by_key.matches(rt.core(), 1, false));

    let by_text = WaitCondition { text: Some("Welcome".into()), ..Default::default() };
    assert!(by_text.matches(rt.core(), 1, true));

    let by_label = WaitCondition { text: Some("Sign in".into()), ..Default::default() };
    assert!(by_label.matches(rt.core(), 1, true));

    // Secure field contents must never leak through `wait { text }`.
    let by_secret = WaitCondition { text: Some("hunter2".into()), ..Default::default() };
    assert!(!by_secret.matches(rt.core(), 1, true));

    // Combined AND condition waits for both key and idle.
    let combined = WaitCondition {
        key: Some("gallery".into()),
        text: Some("loaded".into()),
        idle: true,
        frame: Some(2),
    };
    assert!(!combined.matches(rt.core(), 2, true), "gallery not mounted yet");

    rt.update(|s, _| s.ready = true);
    rt.frame(1.0 / 60.0);
    assert!(!combined.matches(rt.core(), 1, true), "frame < 2");
    assert!(!combined.matches(rt.core(), 2, false), "not idle");
    assert!(combined.matches(rt.core(), 2, true));
}

#[test]
fn virtual_clock_state_machine() {
    let mut clk = VirtualClock::default();
    assert!(!clk.is_enabled());
    assert_eq!(clk.mode_str(), "wall");
    assert_eq!(clk.take_dt(), None);
    assert!(clk.queue_advance(0.016).is_err());

    clk.set_enabled(true);
    assert!(clk.is_enabled());
    assert_eq!(clk.mode_str(), "virtual");
    assert!(!clk.has_pending_dt());
    assert_eq!(clk.take_dt(), Some(0.0));

    assert!(clk.queue_advance(-0.01).is_err());
    assert!(clk.queue_advance(f64::NAN).is_err());
    assert!(clk.queue_advance(MAX_CLOCK_ADVANCE_S + 1.0).is_err());

    clk.queue_advance(0.016).unwrap();
    assert!(clk.has_pending_dt());
    assert_eq!(clk.take_dt(), Some(0.016));
    assert!(!clk.has_pending_dt());
    assert_eq!(clk.take_dt(), Some(0.0));

    // Disabling virtual mode drops any unconsumed queued dt.
    clk.queue_advance(0.05).unwrap();
    clk.set_enabled(false);
    assert!(!clk.has_pending_dt());
    assert_eq!(clk.take_dt(), None);
}

#[test]
fn response_builders_and_hello_payload() {
    let ok = ok_response(json!(4), json!({ "frame": 12, "window": "main" }));
    assert_eq!(ok["jsonrpc"], "2.0");
    assert_eq!(ok["id"], 4);
    assert_eq!(ok["result"]["frame"], 12);

    let err = error_response(json!("x"), -32004, "timed out", Some(json!({ "frame": 9 })));
    assert_eq!(err["error"]["code"], -32004);
    assert_eq!(err["error"]["data"]["frame"], 9);

    let hello = hello_result(Some("main"), vec![json!({ "key": "main", "frame": 3 })], 3);
    assert_eq!(hello["protocol"], PROTOCOL_NAME);
    assert_eq!(hello["version"], PROTOCOL_VERSION);
    assert_eq!(hello["frame"], 3);
    assert_eq!(hello["methods"].as_array().unwrap().len(), SUPPORTED_METHODS.len());
}

#[test]
fn launch_support_gating_respects_dev_tooling_and_platform() {
    assert_eq!(check_launch_support(false).unwrap_err(), TOOLING_DISABLED_ERROR);
    #[cfg(any(unix, windows))]
    assert!(check_launch_support(true).is_ok());
    #[cfg(not(any(unix, windows)))]
    assert_eq!(check_launch_support(true).unwrap_err(), super::UNSUPPORTED_PLATFORM_ERROR);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn reply_handle_sends_cancellation_on_drop_and_ignores_notifications() {
    use std::sync::mpsc;
    use super::protocol::ERR_SHUTDOWN;
    use super::transport::ReplyHandle;

    let (tx, rx) = mpsc::sync_channel(1);
    {
        let _handle = ReplyHandle::new(Some(json!(99)), tx);
    }
    let cancelled = rx.try_recv().expect("drop must send cancellation error");
    assert_eq!(cancelled["id"], 99);
    assert_eq!(cancelled["error"]["code"], ERR_SHUTDOWN);

    let (tx2, rx2) = mpsc::sync_channel(1);
    let notif = ReplyHandle::new(None, tx2);
    notif.send_ok(json!({ "frame": 1 }));
    assert!(rx2.try_recv().is_err(), "notifications must not emit replies");
}

#[cfg(all(not(unix), not(windows), not(target_arch = "wasm32")))]
#[test]
fn non_unix_bind_returns_clear_unsupported_error() {
    use std::sync::Arc;
    use super::transport::InspectServer;

    let err = InspectServer::bind(
        std::path::Path::new("C:/nonexistent/rune-inspect.sock"),
        true,
        Arc::new(|| {}),
    )
    .err()
    .expect("non-Unix bind must return Err");
    assert_eq!(err, super::UNSUPPORTED_PLATFORM_ERROR);

    let err_no_tooling = InspectServer::bind(
        std::path::Path::new("C:/nonexistent/rune-inspect.sock"),
        false,
        Arc::new(|| {}),
    )
    .err()
    .expect("bind without dev tooling must return Err");
    assert_eq!(err_no_tooling, TOOLING_DISABLED_ERROR);
}

fn parse_input_events(raw: &str) -> Vec<crate::tooling::Ev> {
    let ParseOutcome::Request(req) = parse_line(raw) else {
        panic!("expected valid input request for {raw}");
    };
    let Method::Input { events, .. } = req.method else {
        panic!("expected Method::Input for {raw}");
    };
    events
}

fn dispatch_raw<S: 'static>(
    rt: &mut Runtime<S>,
    raw: &str,
    fire_menu: impl FnMut(&str) -> Result<(), crate::MenuError>,
) -> (Result<usize, String>, Vec<crate::tooling::InspectDismiss>) {
    let events = parse_input_events(raw);
    let (mut last_down, mut drag_target, mut dismissed) = ((0.0, 0.0), None, Vec::new());
    let (core, mut app) = rt.split_mut();
    let res = crate::tooling::dispatch_inspect_events(
        core,
        &mut app,
        &events,
        "main",
        &mut last_down,
        &mut drag_target,
        fire_menu,
        |d| dismissed.push(d),
    );
    (res, dismissed)
}

#[test]
fn inspect_input_resolves_single_multi_and_cancel_file_dialogs() {
    use crate::file_dialog::FileDialogOptions;
    use crate::tooling::{InspectDismiss, tree_json_core};

    #[derive(Default)]
    struct State {
        single: Option<Option<PathBuf>>,
        many: Option<Option<Vec<PathBuf>>>,
        saved: Option<Option<PathBuf>>,
        folder: Option<Option<PathBuf>>,
    }
    fn view(_: &State, _: &mut Cx<State>) -> El { crate::el().key("root").size(200.0, 100.0) }

    let mut rt = Runtime::new(State::default(), view, (200.0, 100.0), Env { scale: 1.0, system_dark: false });
    rt.frame(1.0 / 60.0);
    let no_menu = |_: &str| Err(crate::MenuError::NotRunning);

    // No pending file dialog: path, paths, and cancel all return ERR_INPUT-style Err without dismissing.
    for raw in [
        r#"{"jsonrpc":"2.0","id":1,"method":"input","params":{"type":"file-dialog","path":"/tmp/a.txt"}}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"input","params":{"type":"file-dialog","paths":["/tmp/a.txt"]}}"#,
        r#"{"jsonrpc":"2.0","id":3,"method":"input","params":{"type":"file-dialog-cancel"}}"#,
    ] {
        let (res, dismissed) = dispatch_raw(&mut rt, raw, no_menu);
        let err = res.expect_err("must fail when no file dialog is open");
        assert!(err.contains("no file dialog is open"), "unexpected err: {err}");
        assert!(dismissed.is_empty());
    }

    // 1. Single-file open dialog (already transitioned to Showing, matching live native windows).
    rt.update(|_, tx| {
        let opts = FileDialogOptions { title: "Open Doc".into(), ..Default::default() };
        tx.open_file(opts, |s: &mut State, res, _| s.single = Some(res.unwrap()));
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.core_mut().take_file_dialog().is_some(), "transition Requested -> Showing");
    let tree = tree_json_core(rt.core(), rt.core().clock);
    assert_eq!(tree["fileDialog"]["kind"], "open");
    assert_eq!(tree["fileDialog"]["title"], "Open Doc");

    let (res, dismissed) = dispatch_raw(
        &mut rt,
        r#"{"jsonrpc":"2.0","id":4,"method":"input","params":{"type":"file-dialog","path":"/abs/doc.md"}}"#,
        no_menu,
    );
    assert_eq!(res.expect("resolve open_file"), 1);
    assert_eq!(dismissed, vec![InspectDismiss::FileDialog]);
    assert!(rt.has_pending_input());
    assert!(tree_json_core(rt.core(), rt.core().clock).get("fileDialog").is_none());
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.single, Some(Some(PathBuf::from("/abs/doc.md"))));

    // 2. Multi-file open dialog with `paths`.
    rt.update(|_, tx| {
        let opts = FileDialogOptions { title: "Import CSVs".into(), ..Default::default() };
        tx.open_files(opts, |s: &mut State, res, _| s.many = Some(res.unwrap()));
    });
    rt.frame(1.0 / 60.0);
    let tree = tree_json_core(rt.core(), rt.core().clock);
    assert_eq!(tree["fileDialog"]["kind"], "open");
    assert_eq!(tree["fileDialog"]["multiple"], true);

    let (res, dismissed) = dispatch_raw(
        &mut rt,
        r#"{"jsonrpc":"2.0","id":5,"method":"input","params":{"type":"file-dialog","paths":["/abs/a.csv","/abs/b.csv"]}}"#,
        no_menu,
    );
    assert_eq!(res.expect("resolve open_files"), 1);
    assert_eq!(dismissed, vec![InspectDismiss::FileDialog]);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.many, Some(Some(vec![PathBuf::from("/abs/a.csv"), PathBuf::from("/abs/b.csv")])));

    // 3. `file-dialog-cancel` cancels both single-file (`save_file`) and multi-file (`open_files`).
    let cancel = r#"{"jsonrpc":"2.0","id":6,"method":"input","params":{"type":"file-dialog-cancel"}}"#;
    rt.update(|_, tx| tx.save_file(FileDialogOptions::default(), |s: &mut State, res, _| s.saved = Some(res.unwrap())));
    rt.frame(1.0 / 60.0);
    assert_eq!(tree_json_core(rt.core(), rt.core().clock)["fileDialog"]["kind"], "save");
    let (res, dismissed) = dispatch_raw(&mut rt, cancel, no_menu);
    assert_eq!(res.expect("cancel save_file"), 1);
    assert_eq!(dismissed, vec![InspectDismiss::FileDialog]);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.saved, Some(None));

    rt.state.many = None;
    rt.update(|_, tx| tx.open_files(FileDialogOptions::default(), |s: &mut State, res, _| s.many = Some(res.unwrap())));
    rt.frame(1.0 / 60.0);
    let (res, dismissed) = dispatch_raw(&mut rt, cancel, no_menu);
    assert_eq!(res.expect("cancel open_files"), 1);
    assert_eq!(dismissed, vec![InspectDismiss::FileDialog]);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.many, Some(None));

    // 4. Folder dialog + partial-batch dismissal: event 0 dismisses even when event 1 errors.
    rt.update(|_, tx| tx.open_folder(FileDialogOptions::default(), |s: &mut State, res, _| s.folder = Some(res.unwrap())));
    rt.frame(1.0 / 60.0);
    assert_eq!(tree_json_core(rt.core(), rt.core().clock)["fileDialog"]["kind"], "folder");
    let (res, dismissed) = dispatch_raw(
        &mut rt,
        r#"{"jsonrpc":"2.0","id":7,"method":"input","params":{"events":[{"type":"file-dialog","path":"/abs/dir"},{"type":"file-dialog-cancel"}]}}"#,
        no_menu,
    );
    let err = res.expect_err("second event must fail after dialog closed");
    assert!(err.contains("event 1:") && err.contains("no file dialog is open"), "unexpected err: {err}");
    assert_eq!(dismissed, vec![InspectDismiss::FileDialog]);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.folder, Some(Some(PathBuf::from("/abs/dir"))));
}

#[test]
fn inspect_input_resolves_popup_menu_and_native_menu_events() {
    use crate::native_menu::MenuGuard;
    use crate::tooling::{InspectDismiss, tree_json_core};
    use crate::{App, AppSpec, MenuItem, PopupItem, PopupMenu, Tx};

    #[derive(Default)]
    struct State {
        picked: Vec<Option<String>>,
        menu_hits: usize,
    }
    fn view(_: &State, _: &mut Cx<State>) -> El { crate::el().key("anchor").size(120.0, 40.0) }

    let mut rt = Runtime::new(State::default(), view, (200.0, 100.0), Env { scale: 1.0, system_dark: false });
    rt.frame(1.0 / 60.0);
    let no_menu = |_: &str| Err(crate::MenuError::NotRunning);

    let pick_raw = r#"{"jsonrpc":"2.0","id":1,"method":"input","params":{"type":"menu-pick","id":"rename"}}"#;
    let (res, dismissed) = dispatch_raw(&mut rt, pick_raw, no_menu);
    assert!(res.expect_err("must fail with no pop-up open").contains("pop-up menu"));
    assert!(dismissed.is_empty());

    // Open a pop-up menu with enabled + disabled items.
    rt.update(|_, tx| {
        let menu = PopupMenu::new()
            .item(PopupItem::new("rename", "Rename"))
            .item(PopupItem::new("delete", "Delete").enabled(false));
        tx.popup_menu(menu, "anchor", |s: &mut State, picked, _| s.picked.push(picked.map(str::to_owned)));
    });
    rt.frame(1.0 / 60.0);
    assert!(tree_json_core(rt.core(), rt.core().clock).get("popupMenu").is_some());

    // Unknown and disabled items error while keeping the pop-up open.
    for raw in [
        r#"{"jsonrpc":"2.0","id":2,"method":"input","params":{"type":"menu-pick","id":"missing"}}"#,
        r#"{"jsonrpc":"2.0","id":3,"method":"input","params":{"type":"menu-pick","id":"delete"}}"#,
    ] {
        let (res, dismissed) = dispatch_raw(&mut rt, raw, no_menu);
        assert!(res.is_err());
        assert!(dismissed.is_empty());
    }
    assert!(rt.popup_menu().is_some(), "failed picks must leave pop-up open");

    let (res, dismissed) = dispatch_raw(&mut rt, pick_raw, no_menu);
    assert_eq!(res.expect("pick enabled item"), 1);
    assert_eq!(dismissed, vec![InspectDismiss::PopupMenu]);
    assert!(rt.core().stale());
    assert!(rt.popup_menu().is_none());
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.picked, vec![Some("rename".to_owned())]);

    // `menu-cancel` dismisses an open pop-up with `None`.
    rt.update(|_, tx| {
        let menu = PopupMenu::new().item(PopupItem::new("ok", "OK"));
        tx.popup_menu(menu, "anchor", |s: &mut State, picked, _| s.picked.push(picked.map(str::to_owned)));
    });
    rt.frame(1.0 / 60.0);
    let (res, dismissed) = dispatch_raw(
        &mut rt,
        r#"{"jsonrpc":"2.0","id":4,"method":"input","params":{"type":"menu-cancel"}}"#,
        no_menu,
    );
    assert_eq!(res.expect("cancel popup"), 1);
    assert_eq!(dismissed, vec![InspectDismiss::PopupMenu]);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.picked, vec![Some("rename".to_owned()), None]);

    // Native `{"menu": "..."}` fires through `MenuGuard::fire` and rejects disabled/unknown items.
    let app_spec = App::new(AppSpec::new("MenuTest", (200.0, 100.0), State::default, view))
        .menu_item(MenuItem::new("Save", |s: &mut State, _| s.menu_hits += 1).id("save"))
        .menu_item(MenuItem::new("Disabled", |_: &mut State, _| {}).id("off").enabled(false));
    let guard = MenuGuard::attach(&app_spec.shared, true);
    let (res, _) = dispatch_raw(
        &mut rt,
        r#"{"jsonrpc":"2.0","id":5,"method":"input","params":{"menu":"save"}}"#,
        |sel| guard.fire(sel),
    );
    assert_eq!(res.expect("fire menu"), 1);
    for update in app_spec.shared.take().updates {
        update(&mut rt.state, &mut Tx::default());
    }
    assert_eq!(rt.state.menu_hits, 1);

    for raw in [
        r#"{"jsonrpc":"2.0","id":6,"method":"input","params":{"menu":"off"}}"#,
        r#"{"jsonrpc":"2.0","id":7,"method":"input","params":{"menu":"missing"}}"#,
    ] {
        let (res, _) = dispatch_raw(&mut rt, raw, |sel| guard.fire(sel));
        let err = res.expect_err("disabled/unknown menu item must fail");
        assert!(err.contains("menu:"), "unexpected err: {err}");
    }
}

#[test]
fn inspect_window_batch_supports_pointer_leave_and_cross_window_app_drag_and_drag_out() {
    use crate::app_drag::{DragPayload, PayloadDragOutcome, reset_global_for_test};
    use crate::drag_out::{DragItem, DragOutcome};
    use crate::tooling::{
        InspectWindowSet, SyntheticDragOut, dispatch_inspect_one_event, dispatch_inspect_window_batch,
    };

    reset_global_for_test();
    struct ResetGuard;
    impl Drop for ResetGuard {
        fn drop(&mut self) { reset_global_for_test(); }
    }
    let _guard = ResetGuard;

    #[derive(Clone, Copy)]
    struct Card(u32);

    #[derive(Default)]
    struct State {
        hovered: bool,
        app_drops: Vec<u32>,
        app_ends: Vec<PayloadDragOutcome>,
        text_drops: Vec<String>,
        drag_out_ends: Vec<DragOutcome>,
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        crate::col().size(240.0, 160.0).children([
            crate::el().key("src").size(100.0, 40.0)
                .on_hover_change(|s: &mut State, over, _| s.hovered = over)
                .on_drag_payload(|_: &State| Some(DragPayload::new(Card(7))))
                .on_payload_drag_end(|s: &mut State, o, _| s.app_ends.push(o)),
            crate::el().key("tab").size(100.0, 40.0)
                .drag_out(|_: &State| Some(DragItem::new().text("tab-1")))
                .on_drag_end(|s: &mut State, o, _| s.drag_out_ends.push(o)),
            crate::el().key("dst").size(160.0, 60.0)
                .accepts_payload(|_: &State, p| p.is::<Card>())
                .on_payload_drop(|s: &mut State, p, _, _| {
                    if let Some(c) = p.downcast_ref::<Card>() { s.app_drops.push(c.0); }
                })
                .on_drop_text(|s: &mut State, t, _| s.text_drops.push(t.to_owned())),
        ])
    }

    struct Pair {
        wins: [(&'static str, Runtime<State>, (f32, f32), Option<(f32, f32)>); 2],
    }
    impl InspectWindowSet for Pair {
        fn find_window(&self, key: &str) -> Option<usize> {
            self.wins.iter().position(|(k, ..)| *k == key)
        }
        fn window_key(&self, idx: usize) -> &str { self.wins[idx].0 }
        fn available_keys(&self) -> Vec<String> { self.wins.iter().map(|(k, ..)| (*k).to_owned()).collect() }
        fn with_window_rt<R>(&mut self, idx: usize, f: impl FnOnce(&mut crate::runtime::RuntimeCore) -> R) -> R {
            f(self.wins[idx].1.core_mut())
        }
        fn dispatch_one(&mut self, idx: usize, event_idx: usize, ev: &crate::tooling::Ev, active_drag_out: &mut Option<SyntheticDragOut>) -> Result<(), String> {
            let (key, rt, last_down, drag_target) = &mut self.wins[idx];
            let (core, mut app) = rt.split_mut();
            dispatch_inspect_one_event(core, &mut app, event_idx, ev, key, last_down, drag_target, active_drag_out, |_| Err(crate::MenuError::NotRunning), |_| {})
        }
    }

    let env = Env { scale: 1.0, system_dark: false };
    let mut a = Runtime::new(State::default(), view, (240.0, 160.0), env);
    let mut b = Runtime::new(State::default(), view, (240.0, 160.0), env);
    a.frame(0.0);
    b.frame(0.0);
    let mut pair = Pair { wins: [("a", a, (0.0, 0.0), None), ("b", b, (0.0, 0.0), None)] };

    // 1. Move + pointer-leave clears hover on window "a".
    let leave_evs = parse_input_events(r#"{"jsonrpc":"2.0","id":1,"method":"input","params":{"events":[{"type":"move","key":"src"},{"type":"pointer-leave"}]}}"#);
    assert_eq!(dispatch_inspect_window_batch(&mut pair, 0, &leave_evs).unwrap().dispatched, 2);
    pair.wins[0].1.frame(1.0 / 60.0);
    assert!(!pair.wins[0].1.state.hovered && pair.wins[0].1.pointer().is_none());

    // 2. Cross-window AppDrag from "a" to "b" in one input batch.
    let app_drag_evs = parse_input_events(r#"{"jsonrpc":"2.0","id":2,"method":"input","params":{"events":[{"type":"down","key":"src"},{"type":"move","x":85,"y":20},{"window":"b","type":"move","key":"dst"},{"type":"up"}]}}"#);
    let out = dispatch_inspect_window_batch(&mut pair, 0, &app_drag_evs).unwrap();
    assert_eq!(out.final_key, "b");
    assert_eq!(out.touched, vec![0, 1]);
    pair.wins[1].1.frame(1.0 / 60.0);
    pair.wins[0].1.frame(1.0 / 60.0);
    assert_eq!(pair.wins[1].1.state.app_drops, vec![7]);
    assert_eq!(pair.wins[0].1.state.app_ends, vec![PayloadDragOutcome::Dropped]);

    // 3. Cross-window drag_out from "a" to "b" in one input batch.
    let drag_out_evs = parse_input_events(r#"{"jsonrpc":"2.0","id":3,"method":"input","params":{"events":[{"type":"down","key":"tab"},{"type":"move","x":85,"y":60},{"window":"b","type":"move","key":"dst"},{"type":"up"}]}}"#);
    let out = dispatch_inspect_window_batch(&mut pair, 0, &drag_out_evs).unwrap();
    assert_eq!(out.final_key, "b");
    pair.wins[1].1.frame(1.0 / 60.0);
    pair.wins[0].1.frame(1.0 / 60.0);
    assert_eq!(pair.wins[1].1.state.text_drops, vec!["tab-1".to_owned()]);
    assert_eq!(pair.wins[0].1.state.drag_out_ends, vec![DragOutcome::Copied]);
}

#[cfg(unix)]
mod unix_roundtrip {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    use serde_json::{Value, json};

    use super::super::MAX_REQUEST_BYTES;
    use super::super::protocol::{ERR_INVALID_REQUEST, ERR_METHOD_NOT_FOUND, ERR_PARSE, Method};
    use super::super::transport::{InspectServer, SnapWriteJob};
    use crate::frame::capture::FramePixels;

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_sock_path(tag: &str) -> PathBuf {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        // Keep path short so macOS's 103-byte `sun_path` limit is never exceeded.
        PathBuf::from(format!("/tmp/rune-insp-{tag}-{}-{n}.sock", std::process::id()))
    }

    struct CleanPath(PathBuf);
    impl Drop for CleanPath {
        fn drop(&mut self) {
            std::fs::remove_file(&self.0).ok();
        }
    }

    fn wait_for_request(server: &InspectServer) -> super::super::transport::IncomingRequest {
        let deadline = crate::time::now() + Duration::from_secs(3);
        loop {
            if let Some(req) = server.try_recv() {
                return req;
            }
            assert!(crate::time::now() < deadline, "timed out waiting for inspect request");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn unix_socket_permissions_roundtrip_errors_and_cleanup() {
        let path = temp_sock_path("rt");
        let _clean = CleanPath(path.clone());
        let wakes = Arc::new(AtomicUsize::new(0));
        let wakes_bg = Arc::clone(&wakes);
        let server = InspectServer::bind(&path, true, Arc::new(move || {
            wakes_bg.fetch_add(1, Ordering::SeqCst);
        }))
        .expect("bind unix inspect socket");

        let mode = std::fs::symlink_metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "socket must be owner-only 0600, got {mode:o}");

        // Live socket path cannot be hijacked by a second bind.
        assert!(InspectServer::bind(&path, true, Arc::new(|| {})).is_err());

        let mut client = UnixStream::connect(&path).expect("connect");
        client.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let mut reader = BufReader::new(client.try_clone().unwrap());

        // 1. Malformed JSON returns -32700 without touching UI queue.
        client.write_all(b"{bad json\n").unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let err: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(err["error"]["code"], ERR_PARSE);

        // 2. Unknown method returns -32601.
        line.clear();
        client.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"nope\"}\n").unwrap();
        reader.read_line(&mut line).unwrap();
        let err: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(err["id"], 2);
        assert_eq!(err["error"]["code"], ERR_METHOD_NOT_FOUND);

        // 3. Valid request wakes event loop and returns frame-tagged reply.
        let path_clone = path.clone();
        let client_handle = std::thread::spawn(move || {
            let mut c = UnixStream::connect(&path_clone).unwrap();
            c.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            c.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":42,\"method\":\"tree\"}\n").unwrap();
            let mut resp = String::new();
            BufReader::new(c).read_line(&mut resp).unwrap();
            serde_json::from_str::<Value>(&resp).unwrap()
        });
        let incoming = wait_for_request(&server);
        assert!(wakes.load(Ordering::SeqCst) >= 1);
        assert!(matches!(incoming.request.method, Method::Tree { window: None }));
        incoming.reply.send_ok(json!({ "frame": 7, "window": "main", "tree": {} }));
        let resp = client_handle.join().unwrap();
        assert_eq!(resp["id"], 42);
        assert_eq!(resp["result"]["frame"], 7);

        // 4. Oversized line returns -32600 without panicking.
        let mut big = vec![b'a'; MAX_REQUEST_BYTES + 16];
        big.push(b'\n');
        client.write_all(&big).ok();
        line.clear();
        reader.read_line(&mut line).unwrap();
        let err: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(err["error"]["code"], ERR_INVALID_REQUEST);

        // 5. Dropping `server` removes the socket file.
        drop(client);
        drop(reader);
        drop(server);
        assert!(!path.exists(), "socket file should be removed on drop");
    }

    #[test]
    fn unix_socket_refuses_regular_file_and_replaces_stale_socket() {
        let regular = temp_sock_path("reg");
        let _clean_reg = CleanPath(regular.clone());
        std::fs::write(&regular, b"keep-me").unwrap();
        let err = InspectServer::bind(&regular, true, Arc::new(|| {}))
            .err()
            .expect("must refuse regular file");
        assert!(err.contains("non-socket"), "unexpected err: {err}");
        assert_eq!(std::fs::read(&regular).unwrap(), b"keep-me");

        // Stale socket (listener dropped, file left behind) is cleanly replaced.
        let stale = temp_sock_path("stale");
        let _clean_stale = CleanPath(stale.clone());
        {
            let _l = UnixListener::bind(&stale).unwrap();
        }
        assert!(stale.exists());
        let server = InspectServer::bind(&stale, true, Arc::new(|| {}))
            .expect("should replace stale socket");
        drop(server);
        assert!(!stale.exists());
    }

    #[test]
    fn snap_writer_encodes_png_off_ui_thread() {
        let path = temp_sock_path("snap");
        let png_path = PathBuf::from(format!("/tmp/rune-insp-shot-{}.png", std::process::id()));
        let _clean_sock = CleanPath(path.clone());
        let _clean_png = CleanPath(png_path.clone());
        std::fs::remove_file(&png_path).ok();

        let server = InspectServer::bind(&path, true, Arc::new(|| {})).unwrap();
        let writer = server.snap_writer().expect("snap writer active");
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let reply = super::super::transport::ReplyHandle::new(Some(json!(5)), tx);
        let pixels = FramePixels {
            width: 2,
            height: 2,
            scale: 2.0,
            rgba: Arc::from([255u8; 16]),
        };
        writer.submit(SnapWriteJob {
            window: "main".into(),
            frame: 11,
            path: png_path.clone(),
            pixels,
            reply,
        });
        let resp = rx.recv_timeout(Duration::from_secs(3)).expect("snap reply");
        assert_eq!(resp["id"], 5);
        assert_eq!(resp["result"]["frame"], 11);
        assert_eq!(resp["result"]["width"], 2);
        assert_eq!(resp["result"]["height"], 2);
        let bytes = std::fs::read(&png_path).expect("png written");
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
    }
}
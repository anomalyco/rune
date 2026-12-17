use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use rune_json::json;

use super::protocol::{
    ERR_INVALID_PARAMS, Method, ParseOutcome, SUPPORTED_METHODS, WaitCondition,
    hello_result_with_meta, parse_line,
};
use super::query::{WindowAppearanceScheme, eval_find};
use super::recording::{
    DEFAULT_RECORD_FPS, DEFAULT_RECORD_MAX_BYTES, DEFAULT_RECORD_MAX_DURATION_S, MAX_RECORD_BYTES,
    MAX_RECORD_DURATION_S, MAX_RECORD_FPS, MAX_RECORD_FRAMES, MIN_RECORD_BYTES, RecordFormat,
    ffmpeg_args_for_recording, fit_rgba_frame, validate_recording_path,
};
use super::{
    HostInspectState, MAX_PACED_INPUT_SPAN_S, is_stdin_transport_path, transport_name_for,
};
use crate::el::{El, Tx};
use crate::runtime::{Cx, Env, Node, Runtime};
use super::super::args::{Args, apply_inspect_env, without_relaunch_drops};
use crate::windows::{LinuxWindowOptions, MacWindowOptions, ResizeEdges, TransientSpec, WindowOptions, WindowsWindowOptions};

#[test]
fn parse_new_methods_and_safety_guards() {
    // find
    let ParseOutcome::Request(req) = parse_line(
        r#"{"jsonrpc":"2.0","id":1,"method":"find","params":{"role":"Button","text":"Save","within":"toolbar","nth":0,"limit":5}}"#,
    ) else {
        panic!("expected find");
    };
    match req.method {
        Method::Find(m) => {
            assert_eq!(m.window, None);
            assert_eq!(m.query.role.as_deref(), Some("Button"));
            assert_eq!(m.query.text.as_deref(), Some("Save"));
            assert_eq!(m.query.within.as_deref(), Some("toolbar"));
            assert_eq!(m.query.nth, Some(0));
            assert_eq!(m.query.limit, 5);
        }
        other => panic!("unexpected {other:?}"),
    }
    for bad in [
        r#"{"jsonrpc":"2.0","id":1,"method":"find","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"find","params":{"role":""}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"find","params":{"role":"button","limit":0}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"find","params":{"role":"button","limit":500}}"#,
    ] {
        let ParseOutcome::Error(Some(resp)) = parse_line(bad) else {
            panic!("expected invalid params for {bad}");
        };
        assert_eq!(resp["error"]["code"], ERR_INVALID_PARAMS, "bad={bad}");
    }

    // window.resize
    let ParseOutcome::Request(req) = parse_line(
        r#"{"jsonrpc":"2.0","id":2,"method":"window.resize","params":{"window":"main","width":1024,"height":768,"awaitFrame":false}}"#,
    ) else {
        panic!("expected window.resize");
    };
    match req.method {
        Method::WindowResize(m) => {
            assert_eq!(m.window.as_deref(), Some("main"));
            assert_eq!((m.width, m.height), (1024.0, 768.0));
            assert!(!m.await_frame);
        }
        other => panic!("unexpected {other:?}"),
    }
    for bad in [
        r#"{"jsonrpc":"2.0","id":2,"method":"window.resize","params":{"width":0,"height":500}}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"window.resize","params":{"width":500,"height":99999}}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"window.resize","params":{"width":500}}"#,
    ] {
        let ParseOutcome::Error(Some(resp)) = parse_line(bad) else {
            panic!("expected invalid params for {bad}");
        };
        assert_eq!(resp["error"]["code"], ERR_INVALID_PARAMS, "bad={bad}");
    }

    // window.appearance
    let ParseOutcome::Request(req) = parse_line(
        r#"{"jsonrpc":"2.0","id":3,"method":"window.appearance","params":{"scheme":"dark","reduceMotion":true,"textScale":1.25}}"#,
    ) else {
        panic!("expected window.appearance");
    };
    match req.method {
        Method::WindowAppearance(m) => {
            assert_eq!(m.patch.scheme, Some(WindowAppearanceScheme::Dark));
            assert_eq!(m.patch.prefer.reduce_motion, Some(true));
            assert_eq!(m.patch.text_scale, Some(1.25));
            assert!(m.await_frame);
        }
        other => panic!("unexpected {other:?}"),
    }
    for bad in [
        r#"{"jsonrpc":"2.0","id":3,"method":"window.appearance","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":3,"method":"window.appearance","params":{"scheme":"sepia"}}"#,
        r#"{"jsonrpc":"2.0","id":3,"method":"window.appearance","params":{"textScale":10.0}}"#,
    ] {
        let ParseOutcome::Error(Some(resp)) = parse_line(bad) else {
            panic!("expected invalid params for {bad}");
        };
        assert_eq!(resp["error"]["code"], ERR_INVALID_PARAMS, "bad={bad}");
    }

    // window.foreground & quit default confirm = false
    let ParseOutcome::Request(req) = parse_line(
        r#"{"jsonrpc":"2.0","id":4,"method":"window.foreground","params":{}}"#,
    ) else {
        panic!("expected window.foreground");
    };
    assert!(matches!(req.method, Method::WindowForeground { window: None, confirm: false }));

    let ParseOutcome::Request(req) = parse_line(
        r#"{"jsonrpc":"2.0","id":5,"method":"window.foreground","params":{"confirm":true}}"#,
    ) else {
        panic!("expected window.foreground confirmed");
    };
    assert!(matches!(req.method, Method::WindowForeground { window: None, confirm: true }));

    let ParseOutcome::Request(req) = parse_line(r#"{"jsonrpc":"2.0","id":6,"method":"quit"}"#) else {
        panic!("expected quit");
    };
    assert!(matches!(req.method, Method::Quit { confirm: false }));

    let ParseOutcome::Request(req) = parse_line(
        r#"{"jsonrpc":"2.0","id":7,"method":"quit","params":{"confirm":true}}"#,
    ) else {
        panic!("expected quit confirmed");
    };
    assert!(matches!(req.method, Method::Quit { confirm: true }));
}

#[test]
fn parse_paced_input_and_span_limits() {
    let ParseOutcome::Request(req) = parse_line(
        r#"{"jsonrpc":"2.0","id":1,"method":"input","params":{"paced":true,"events":[{"t":0.0,"type":"move","x":10,"y":10},{"t":0.5,"type":"move","x":80,"y":10}]}}"#,
    ) else {
        panic!("expected paced input");
    };
    match req.method {
        Method::Input(m) => {
            assert!(m.paced);
            assert_eq!(m.events.len(), 2);
        }
        other => panic!("unexpected {other:?}"),
    }

    let over_span = format!(
        r#"{{"jsonrpc":"2.0","id":2,"method":"input","params":{{"paced":true,"events":[{{"t":0.0,"type":"move","x":1,"y":1}},{{"t":{},"type":"move","x":2,"y":2}}]}}}}"#,
        MAX_PACED_INPUT_SPAN_S + 5.0
    );
    let ParseOutcome::Error(Some(resp)) = parse_line(&over_span) else {
        panic!("expected paced span error");
    };
    assert_eq!(resp["error"]["code"], ERR_INVALID_PARAMS);
}

#[test]
fn recording_path_validation_rejects_traversal_and_enforces_caps() {
    for (raw, expected_fmt) in [
        ("demo.mp4", RecordFormat::Mp4),
        ("out/walkthrough.MOV", RecordFormat::Mov),
        ("clips/test.webm", RecordFormat::Webm),
        ("clips/anim.gif", RecordFormat::Gif),
    ] {
        let (p, fmt) = validate_recording_path(raw).unwrap_or_else(|e| panic!("{raw}: {e}"));
        assert_eq!(p, PathBuf::from(raw));
        assert_eq!(fmt, expected_fmt);
    }

    for bad in [
        "",
        "../escape.mp4",
        "dir/../../escape.mp4",
        "..\\escape.mp4",
        "dir\\..\\escape.mp4",
        "bad\0name.mp4",
        "bad\nname.mp4",
        "out/dir/",
        "out.exe",
        "out.png",
        "out",
        ".mp4",
    ] {
        assert!(
            validate_recording_path(bad).is_err(),
            "expected recording path rejection for {bad:?}"
        );
    }

    // record.start defaults & cap bounds
    let ParseOutcome::Request(req) = parse_line(
        r#"{"jsonrpc":"2.0","id":8,"method":"record.start","params":{"path":"out/clip.mp4"}}"#,
    ) else {
        panic!("expected record.start");
    };
    match req.method {
        Method::RecordStart(m) => {
            assert_eq!(m.config.fps, DEFAULT_RECORD_FPS);
            assert_eq!(m.config.max_duration_s, DEFAULT_RECORD_MAX_DURATION_S);
            assert_eq!(m.config.max_bytes, DEFAULT_RECORD_MAX_BYTES);
            assert_eq!(m.config.format, RecordFormat::Mp4);
        }
        other => panic!("unexpected {other:?}"),
    }

    for bad in [
        r#"{"jsonrpc":"2.0","id":1,"method":"record.start","params":{"path":"../evil.mp4"}}"#,
        &format!(r#"{{"jsonrpc":"2.0","id":1,"method":"record.start","params":{{"path":"a.mp4","fps":{}}}}}"#, MAX_RECORD_FPS + 1.0),
        &format!(r#"{{"jsonrpc":"2.0","id":1,"method":"record.start","params":{{"path":"a.mp4","maxDuration":{}}}}}"#, MAX_RECORD_DURATION_S + 1.0),
        &format!(r#"{{"jsonrpc":"2.0","id":1,"method":"record.start","params":{{"path":"a.mp4","maxFrames":{}}}}}"#, MAX_RECORD_FRAMES + 1),
        &format!(r#"{{"jsonrpc":"2.0","id":1,"method":"record.start","params":{{"path":"a.mp4","maxBytes":{}}}}}"#, MIN_RECORD_BYTES - 1),
        &format!(r#"{{"jsonrpc":"2.0","id":1,"method":"record.start","params":{{"path":"a.mp4","maxBytes":{}}}}}"#, MAX_RECORD_BYTES + 1),
    ] {
        let ParseOutcome::Error(Some(resp)) = parse_line(bad) else {
            panic!("expected invalid params for {bad}");
        };
        assert_eq!(resp["error"]["code"], ERR_INVALID_PARAMS, "bad={bad}");
    }

    // All recording formats pass -n (never -y) so ffmpeg never overwrites existing files.
    for (file, fmt) in [
        ("clip.mp4", RecordFormat::Mp4),
        ("clip.mov", RecordFormat::Mov),
        ("clip.webm", RecordFormat::Webm),
        ("-clip.gif", RecordFormat::Gif),
    ] {
        let args = ffmpeg_args_for_recording(Path::new(file), fmt, (320, 200), 15.0, false)
            .unwrap_or_else(|e| panic!("{file}: {e}"));
        assert!(args.iter().any(|a| a == "-n"), "{file}: expected -n in {args:?}");
        assert!(!args.iter().any(|a| a == "-y"), "{file}: unexpected -y in {args:?}");
        if fmt == RecordFormat::Gif {
            assert!(args.iter().any(|a| a.contains("palettegen")));
            assert_eq!(args.last().map(String::as_str), Some("./-clip.gif"));
        }
    }

    // RGBA frame fit handles resize without panicking.
    let src = vec![255u8; 4 * 4 * 4];
    assert_eq!(fit_rgba_frame(&src, (4, 4), (4, 4)).len(), 64);
    assert_eq!(fit_rgba_frame(&src, (4, 4), (6, 3)).len(), 6 * 3 * 4);
    assert_eq!(fit_rgba_frame(&src, (4, 4), (2, 2)).len(), 2 * 2 * 4);
}

#[test]
fn find_query_scoping_ambiguity_and_secure_redaction() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        crate::col()
            .key("root")
            .size(300.0, 200.0)
            .child(
                crate::row()
                    .key("toolbar")
                    .child(crate::text("Save").key("save-btn").test_id("btn-save"))
                    .child(crate::text("Save Copy").key("save-copy")),
            )
            .child(
                crate::text("TOP_SECRET_VALUE")
                    .key("secret-box")
                    .label("TOP_SECRET_LABEL")
                    .secure(),
            )
    }

    let mut rt = Runtime::new((), view, (300.0, 200.0), Env::new(false, 1.0));
    rt.frame(1.0 / 60.0);

    // Ambiguous match returns ambiguous: true and candidates.
    let ParseOutcome::Request(req) = parse_line(
        r#"{"jsonrpc":"2.0","id":1,"method":"find","params":{"text":"Save","within":"toolbar"}}"#,
    ) else {
        panic!("expected find");
    };
    let Method::Find(m) = req.method else { panic!("expected Find") };
    let res = eval_find(rt.core(), &m.query, "main", 3);
    assert_eq!(res["total"], 2);
    assert_eq!(res["matched"], false);
    assert_eq!(res["ambiguous"], true);
    assert_eq!(res["candidates"].as_array().unwrap().len(), 2);

    // testId disambiguates to one exact match.
    let ParseOutcome::Request(req2) = parse_line(
        r#"{"jsonrpc":"2.0","id":2,"method":"find","params":{"testId":"btn-save"}}"#,
    ) else {
        panic!("expected find by testId");
    };
    let Method::Find(m2) = req2.method else { panic!("expected Find") };
    let res2 = eval_find(rt.core(), &m2.query, "main", 3);
    assert_eq!(res2["matched"], true);
    assert_eq!(res2["ambiguous"], false);
    assert_eq!(res2["match"]["key"], "save-btn");

    // Secure elements never match text or label queries and never expose text/label.
    let ParseOutcome::Request(req3) = parse_line(
        r#"{"jsonrpc":"2.0","id":3,"method":"find","params":{"text":"TOP_SECRET"}}"#,
    ) else {
        panic!("expected secret text find");
    };
    let Method::Find(m3) = req3.method else { panic!("expected Find") };
    let res3 = eval_find(rt.core(), &m3.query, "main", 3);
    assert_eq!(res3["total"], 0);
    assert_eq!(res3["matched"], false);

    let ParseOutcome::Request(req4) = parse_line(
        r#"{"jsonrpc":"2.0","id":4,"method":"find","params":{"key":"secret-box"}}"#,
    ) else {
        panic!("expected key find");
    };
    let Method::Find(m4) = req4.method else { panic!("expected Find") };
    let res4 = eval_find(rt.core(), &m4.query, "main", 3);
    assert_eq!(res4["matched"], true);
    assert_eq!(res4["match"]["secure"], true);
    assert!(res4["match"].get("label").is_none());
    assert!(res4["match"].get("text").is_none());
}

#[test]
fn secure_node_and_container_descendants_redact_tree_find_wait_and_semantic() {
    use crate::rewind::capture::{CaptureIdTable, PrivacyPolicy, snapshot_semantic_core};
    use crate::tooling::tree_json_core;

    struct State {
        direct_edit: crate::TextEdit,
        vault_edit: crate::TextEdit,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let style = crate::TextStyle::new(14.0, 400.0);
        crate::col()
            .key("root")
            .size(320.0, 320.0)
            .child(
                crate::text("PUBLIC_TEXT_VALUE")
                    .key("public-text")
                    .label("PUBLIC_LABEL")
                    .help("PUBLIC_HELP")
                    .description("PUBLIC_DESCRIPTION"),
            )
            .child(
                crate::text("DIRECT_SECRET_VALUE")
                    .key("direct-secret")
                    .label("API_KEY_LABEL")
                    .help("API_KEY_HELP")
                    .description("API_KEY_DESCRIPTION")
                    .a11y_value("DIRECT_AUTH_VALUE")
                    .secure(),
            )
            .child(
                crate::text_input(&s.direct_edit, style)
                    .single_line()
                    .key("direct-input")
                    .label("DIRECT_INPUT_LABEL")
                    .help("DIRECT_INPUT_HELP")
                    .description("DIRECT_INPUT_DESC")
                    .placeholder("DIRECT_INPUT_PLACEHOLDER", crate::Color::WHITE)
                    .a11y_value("DIRECT_INPUT_AUTH_VALUE")
                    .secure()
                    .size(160.0, 28.0),
            )
            .child(
                crate::col()
                    .key("vault")
                    .label("VAULT_CONTAINER_LABEL")
                    .help("VAULT_CONTAINER_HELP")
                    .description("VAULT_CONTAINER_DESC")
                    .a11y_value("VAULT_AUTH_VALUE")
                    .secure()
                    .child(
                        crate::text("BOXED_SECRET_VALUE")
                            .key("vault-child")
                            .label("BOXED_CHILD_LABEL")
                            .help("BOXED_CHILD_HELP")
                            .help_delay(0.0)
                            .description("BOXED_CHILD_DESC")
                            .a11y_value("BOXED_AUTH_VALUE")
                            .size(160.0, 20.0),
                    )
                    .child(
                        crate::row().key("vault-nested").child(
                            crate::text("DEEP_SECRET_VALUE")
                                .key("vault-grandchild")
                                .label("DEEP_CHILD_LABEL")
                                .help("DEEP_CHILD_HELP")
                                .description("DEEP_CHILD_DESC"),
                        ),
                    )
                    .child(
                        crate::rich("LINK_SECRET_WORDS", vec![])
                            .key("vault-rich")
                            .link(
                                crate::Link::new(0..4, "https://secret.example")
                                    .label("SECRET_LINK_LABEL")
                                    .help("SECRET_LINK_HELP"),
                            ),
                    )
                    .child(
                        crate::text_input(&s.vault_edit, style)
                            .single_line()
                            .key("vault-input")
                            .label("VAULT_INPUT_LABEL")
                            .help("VAULT_INPUT_HELP")
                            .description("VAULT_INPUT_DESC")
                            .placeholder("VAULT_INPUT_PLACEHOLDER", crate::Color::WHITE)
                            .size(160.0, 28.0),
                    ),
            )
            .child(
                crate::row()
                    .key("public-ref-secret")
                    .role("button")
                    .focusable(true)
                    .labelled_by("vault-child")
                    .described_by("vault-grandchild")
                    .size(160.0, 20.0),
            )
    }

    let direct_edit = crate::TextEdit::new("DIRECT_INPUT_SECRET");
    let mut vault_edit = crate::TextEdit::new("INPUT_SECRET_VALUE");
    vault_edit.focused = true;
    let mut rt = Runtime::new(
        State { direct_edit, vault_edit },
        view,
        (320.0, 320.0),
        Env::new(false, 1.0),
    );
    rt.frame(1.0 / 60.0);

    // Hover a descendant of the `.secure()` container to open its tooltip (emitted as the
    // root's `TOOLTIP` child in AccessKit).
    let child_rect = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("vault-child"))
        .expect("vault-child")
        .rect;
    rt.pointer_move(child_rect[0] + child_rect[2] * 0.5, child_rect[1] + child_rect[3] * 0.5);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.help_tooltip().map(|(t, _)| t), Some("BOXED_CHILD_HELP"));
    assert!(rt.core().help_tooltip_is_secure());

    // Live OS screen-reader tree remains untouched (keeps labels, placeholders, and tooltip),
    // while public `labelled_by`/`described_by` targeting a secure container's descendant leaks nothing.
    let live_a11y = rt.accessibility_json().to_string();
    for live in ["API_KEY_LABEL", "DIRECT_INPUT_PLACEHOLDER", "DIRECT_INPUT_AUTH_VALUE", "BOXED_CHILD_HELP"] {
        assert!(live_a11y.contains(live), "live OS a11y must keep {live:?}: {live_a11y}");
    }
    for leaked in ["BOXED_CHILD_LABEL", "BOXED_SECRET_VALUE", "DEEP_CHILD_LABEL", "DEEP_SECRET_VALUE"] {
        assert!(!live_a11y.contains(leaked), "public relation to secure descendant leaked {leaked:?}: {live_a11y}");
    }

    let run_find = |params_json: &str| {
        let line = format!(r#"{{"jsonrpc":"2.0","id":1,"method":"find","params":{params_json}}}"#);
        let ParseOutcome::Request(req) = parse_line(&line) else { panic!("expected find: {line}") };
        let Method::Find(m) = req.method else { panic!("expected Find") };
        eval_find(rt.core(), &m.query, "main", 1)
    };

    const SECRETS: &[&str] = &[
        "DIRECT_SECRET_VALUE", "API_KEY_LABEL", "API_KEY_HELP", "API_KEY_DESCRIPTION",
        "DIRECT_AUTH_VALUE", "DIRECT_INPUT_SECRET", "DIRECT_INPUT_LABEL", "DIRECT_INPUT_HELP",
        "DIRECT_INPUT_DESC", "DIRECT_INPUT_PLACEHOLDER", "DIRECT_INPUT_AUTH_VALUE",
        "VAULT_CONTAINER_LABEL", "VAULT_CONTAINER_HELP", "VAULT_CONTAINER_DESC",
        "VAULT_AUTH_VALUE", "BOXED_SECRET_VALUE", "BOXED_CHILD_LABEL", "BOXED_CHILD_HELP",
        "BOXED_CHILD_DESC", "BOXED_AUTH_VALUE", "DEEP_SECRET_VALUE", "DEEP_CHILD_LABEL",
        "DEEP_CHILD_HELP", "DEEP_CHILD_DESC", "LINK_SECRET_WORDS", "SECRET_LINK_LABEL",
        "SECRET_LINK_HELP", "https://secret.example", "INPUT_SECRET_VALUE", "VAULT_INPUT_LABEL",
        "VAULT_INPUT_HELP", "VAULT_INPUT_DESC", "VAULT_INPUT_PLACEHOLDER",
    ];
    const SECURE_KEYS: &[&str] = &[
        "direct-secret", "direct-input", "vault", "vault-child", "vault-nested",
        "vault-grandchild", "vault-rich", "vault-input",
    ];

    // 1. `Runtime::elements()` leaks zero secret text, label, help, or description on direct
    //    `.secure()` nodes and descendants.
    let rt_els = rt.elements();
    for key in SECURE_KEYS {
        let el = rt_els.iter().find(|e| e.key.as_deref() == Some(*key)).unwrap_or_else(|| panic!("missing {key:?}"));
        assert!(
            el.label.is_none()
                && el.text.is_none()
                && el.help.is_none()
                && el.description.is_none()
                && el.selected.is_none()
                && el.text_size.is_none()
                && el.edit_range.is_none()
                && !el.text_cut,
            "Runtime::elements() leaked secret field on {key}: {el:?}"
        );
    }
    let rt_els_dbg = format!("{rt_els:?}");
    for secret in SECRETS {
        assert!(!rt_els_dbg.contains(secret), "Runtime::elements() leaked {secret:?}: {rt_els_dbg}");
    }

    // 2. `tree` omits text, value, label, help, description, selection, caret, text metrics,
    //    open secure tooltips, and secure `tree["accessibility"]` text across the entire JSON.
    let tree = rune_json::parse_owned(&tree_json_core(rt.core(), 0.0).to_string()).unwrap_or(rune_json::Value::Null);
    assert!(tree.get("tooltip").is_none(), "open tooltip on secure descendant must be omitted");
    let tree_els = tree["elements"].as_array().expect("tree elements array");
    let find_tree_el = |key: &str| {
        tree_els.iter().find(|e| e["key"].as_str() == Some(key)).unwrap_or_else(|| panic!("missing {key:?}"))
    };

    for key in SECURE_KEYS {
        let el = find_tree_el(key);
        assert!(rt.element_is_secure(el["path"].as_str().unwrap()), "{key} must be secure");
        assert_eq!(el["secure"], true, "{key} must set secure: true: {el}");
        for field in [
            "text", "value", "label", "help", "description", "selected", "textSize", "textCut",
            "baseline", "caret", "selection",
        ] {
            assert!(el.get(field).is_none(), "{key} leaked {field:?} in tree: {el}");
        }
    }
    assert!(
        tree_els.iter().all(|e| e["path"].as_str().is_none_or(|p| !p.contains("#link-"))),
        "links under a secure container must not emit synthetic #link- elements"
    );

    let full_tree_json = rune_json::to_string(&tree).expect("serialize full tree");
    for secret in SECRETS {
        assert!(!full_tree_json.contains(secret), "full tree leaked {secret:?}: {full_tree_json}");
    }

    // 3. `find` never matches text/label queries on secure nodes or secure-container descendants,
    //    and key lookups redact text/label while reporting `secure: true`.
    for needle in [
        "DIRECT_SECRET_VALUE", "API_KEY_LABEL", "BOXED_SECRET_VALUE", "BOXED_CHILD_LABEL",
        "DEEP_SECRET_VALUE", "DEEP_CHILD_LABEL", "LINK_SECRET_WORDS", "INPUT_SECRET_VALUE",
        "VAULT_INPUT_LABEL",
    ] {
        let by_text = run_find(&format!(r#"{{"text":"{needle}"}}"#));
        assert_eq!((&by_text["total"], &by_text["matched"]), (&json!(0), &json!(false)));
        let by_label = run_find(&format!(r#"{{"label":"{needle}"}}"#));
        assert_eq!((&by_label["total"], &by_label["matched"]), (&json!(0), &json!(false)));
    }
    for key in ["direct-secret", "vault", "vault-child", "vault-grandchild", "vault-input"] {
        let by_key = run_find(&format!(r#"{{"key":"{key}"}}"#));
        assert_eq!((&by_key["matched"], &by_key["match"]["secure"]), (&json!(true), &json!(true)));
        for field in ["text", "value", "label", "help", "description"] {
            assert!(by_key["match"].get(field).is_none(), "find {key} leaked {field:?}: {by_key}");
        }
    }

    // 4. `wait` never matches text or label on secure nodes or secure-container descendants.
    for needle in [
        "DIRECT_SECRET_VALUE", "API_KEY_LABEL", "VAULT_CONTAINER_LABEL", "BOXED_SECRET_VALUE",
        "BOXED_CHILD_LABEL", "DEEP_SECRET_VALUE", "DEEP_CHILD_LABEL", "LINK_SECRET_WORDS",
        "INPUT_SECRET_VALUE", "VAULT_INPUT_LABEL",
    ] {
        assert!(
            !WaitCondition { text: Some(needle.into()), ..Default::default() }.matches(rt.core(), 1, true),
            "wait must not match secure needle {needle:?}"
        );
    }

    // 5. Semantic snapshot (`tree.diff` / `capture.save`) marks descendants secure and drops names.
    let mut ids = CaptureIdTable::default();
    let policy = PrivacyPolicy::Allowlist {
        keys: ["direct-secret", "vault", "vault-child", "vault-grandchild", "public-text"]
            .into_iter()
            .map(str::to_owned)
            .collect(),
    };
    let (snap, _, _, secure_nodes) = snapshot_semantic_core(rt.core(), &mut ids, &policy);
    assert!(secure_nodes >= 7, "expected direct node and vault descendants secure, got {secure_nodes}");
    for key in ["direct-secret", "vault", "vault-child", "vault-grandchild"] {
        assert!(snap.nodes.iter().all(|n| n.static_name.as_deref() != Some(key)));
    }
    assert!(snap.nodes.iter().any(|n| n.static_name.as_deref() == Some("public-text") && !n.flags.secure));

    // 6. Non-secure sibling stays completely visible across `elements()`, `tree`, `find`, and `wait`.
    let public_info = rt_els.iter().find(|e| e.key.as_deref() == Some("public-text")).expect("public-text");
    assert_eq!(public_info.text.as_deref(), Some("PUBLIC_TEXT_VALUE"));
    assert_eq!(public_info.label.as_deref(), Some("PUBLIC_LABEL"));
    assert_eq!(public_info.help.as_deref(), Some("PUBLIC_HELP"));
    assert_eq!(public_info.description.as_deref(), Some("PUBLIC_DESCRIPTION"));
    let public_el = find_tree_el("public-text");
    assert!(!rt.element_is_secure(public_el["path"].as_str().unwrap()));
    assert!(public_el.get("secure").is_none());
    assert_eq!(public_el["text"], "PUBLIC_TEXT_VALUE");
    assert_eq!(public_el["label"], "PUBLIC_LABEL");
    assert_eq!(public_el["help"], "PUBLIC_HELP");
    assert_eq!(public_el["description"], "PUBLIC_DESCRIPTION");
    let a11y_json = rune_json::to_string(&tree["accessibility"]).expect("serialize a11y");
    assert!(a11y_json.contains("PUBLIC_LABEL") && a11y_json.contains("PUBLIC_DESCRIPTION"));
    assert!(a11y_json.contains("\"public-ref-secret\""));

    let by_text = run_find(r#"{"text":"PUBLIC_TEXT_VALUE"}"#);
    assert_eq!((&by_text["matched"], &by_text["match"]["secure"]), (&json!(true), &json!(false)));
    assert_eq!((&by_text["match"]["text"], &by_text["match"]["label"]), (&json!("PUBLIC_TEXT_VALUE"), &json!("PUBLIC_LABEL")));
    assert_eq!(run_find(r#"{"label":"PUBLIC_LABEL"}"#)["match"]["key"], "public-text");
    assert!(WaitCondition { text: Some("PUBLIC_TEXT_VALUE".into()), ..Default::default() }.matches(rt.core(), 1, true));
    assert!(WaitCondition { text: Some("PUBLIC_LABEL".into()), ..Default::default() }.matches(rt.core(), 1, true));
}

#[test]
fn window_options_inspect_deny_input_survives_apply_pending_extra_and_size_invariants() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160);
        assert_eq!(std::mem::size_of::<Node>(), 136);
        assert!(std::mem::size_of::<Tx>() <= 400);
        assert!(std::mem::size_of::<WindowOptions>() <= 64);
    }

    let default_opts = WindowOptions::default();
    assert!(!default_opts.is_inspect_input_denied());
    assert!(default_opts.extra.is_none());

    let mut denied = WindowOptions::default()
        .macos(|m| m.shadow(false))
        .inspect_deny_input(true);
    assert!(denied.is_inspect_input_denied());

    let mut mac = MacWindowOptions::default();
    let mut win = WindowsWindowOptions::default();
    let mut linux = LinuxWindowOptions::default();
    let mut edges = ResizeEdges::default();
    let mut tr = TransientSpec::default();
    denied.apply_pending_extra(&mut mac, &mut win, &mut linux, &mut edges, &mut tr);
    assert_eq!(mac.shadow, Some(false));
    assert!(
        denied.is_inspect_input_denied(),
        "inspect_deny_input must persist after apply_pending_extra"
    );
}

#[test]
fn inspect_background_cli_env_relaunch_and_macos_launch_policy() {
    // --inspect-background requires --inspect-socket
    assert!(Args::try_parse_from(vec!["--inspect-background".into()]).is_err());

    let (parsed, extra) = Args::try_parse_from(vec![
        "--inspect-socket".into(),
        "stdin".into(),
        "--inspect-background".into(),
        "--app-flag".into(),
    ])
    .expect("valid inspect background args");
    assert_eq!(parsed.inspect_socket, Some(PathBuf::from("stdin")));
    assert!(parsed.inspect_background);
    assert_eq!(extra, vec!["--app-flag".to_owned()]);

    // without_relaunch_drops removes --inspect-socket VALUE and --inspect-background without eating next arg.
    let kept = without_relaunch_drops(
        ["--inspect-socket", "/tmp/a.sock", "--inspect-background", "--keep", "val"]
            .into_iter()
            .map(Into::into)
            .collect(),
    );
    let kept_s: Vec<String> = kept.into_iter().map(|s| s.to_string_lossy().into_owned()).collect();
    assert_eq!(kept_s, vec!["--keep", "val"]);

    // RUNE_INSPECT_SOCKET / RUNE_INSPECT_BACKGROUND ignored when dev_tooling == false.
    let mut off = Args::defaults();
    apply_inspect_env(&mut off, false, Some(OsStr::new("stdin")), Some(OsStr::new("1"))).unwrap();
    assert!(off.inspect_socket.is_none());
    assert!(!off.inspect_background);

    // Applied when dev_tooling == true.
    let mut on = Args::defaults();
    apply_inspect_env(&mut on, true, Some(OsStr::new("stdin")), Some(OsStr::new("true"))).unwrap();
    assert_eq!(on.inspect_socket, Some(PathBuf::from("stdin")));
    assert!(on.inspect_background);

    // Stdin transport & hello metadata.
    assert!(is_stdin_transport_path(Path::new("stdin")));
    assert!(!is_stdin_transport_path(Path::new("/tmp/stdin")));
    assert_eq!(transport_name_for(true), "stdin");
    let hello = hello_result_with_meta(Some("main"), vec![], 1, true, true);
    assert_eq!(hello["transport"], "stdin");
    assert_eq!(hello["backgroundLocked"], true);
    assert_eq!(hello["methods"].as_array().unwrap().len(), SUPPORTED_METHODS.len());
    assert!(hello["methods"].as_array().unwrap().contains(&json!("record.start")));
    assert!(hello["methods"].as_array().unwrap().contains(&json!("find")));

    // Offscreen present counter.
    let state = HostInspectState::default();
    assert_eq!(state.offscreen_presents(), 0);
    assert_eq!(state.record_offscreen_present(), 1);
    assert_eq!(state.offscreen_presents(), 1);

    // macOS LaunchActivation background lock enters Prohibited policy.
    #[cfg(target_os = "macos")]
    use crate::platform::macos::launch_policy::LaunchActivation;
    #[cfg(not(target_os = "macos"))]
    use crate::platform::macos_launch_policy::LaunchActivation;
    let normal = LaunchActivation::resolve(false, false, false);
    assert!(!normal.prohibited_policy);
    let bg = normal.with_inspect_background(true);
    assert!(bg.inactive);
    assert!(bg.prohibited_policy);
    assert!(!bg.accessory_policy);
    assert!(!bg.takes_activation());
    assert!(!bg.activate_ignoring_other_apps());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn recording_output_target_rejects_existing_outside_and_symlinked_parents() {
    use super::recording::check_output_target;

    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            drop(std::fs::remove_dir_all(&self.0));
        }
    }

    let root = std::env::temp_dir().join(format!(
        "rune-inspect-rec-sec-{}",
        std::process::id()
    ));
    drop(std::fs::remove_dir_all(&root));
    std::fs::create_dir_all(&root).expect("create test temp root");
    let _cleanup = Cleanup(root.clone());

    // Fresh paths inside temp_dir (including missing nested subdirectories) are allowed.
    check_output_target(&root.join("fresh.mp4")).expect("fresh temp path allowed");
    check_output_target(&root.join("nested/sub/fresh.webm"))
        .expect("fresh nested temp path allowed");

    // Existing file must never be overwritten.
    let existing = root.join("existing.mp4");
    std::fs::write(&existing, b"keep").expect("write existing file");
    let err = check_output_target(&existing).expect_err("existing file must be rejected");
    assert!(
        err.contains("existing file"),
        "unexpected existing-file error: {err}"
    );

    // Existing directory must be rejected.
    let real_dir = root.join("real_dir");
    std::fs::create_dir_all(&real_dir).expect("create real_dir");
    assert!(
        check_output_target(&real_dir).is_err(),
        "directory target must be rejected"
    );

    // Paths outside both cwd and temp_dir must be rejected.
    #[cfg(unix)]
    let outside = Path::new("/usr/rune-inspect-outside-test.mp4");
    #[cfg(windows)]
    let outside = Path::new(r"C:\Windows\rune-inspect-outside-test.mp4");
    #[cfg(any(unix, windows))]
    {
        let err = check_output_target(outside).expect_err("outside cwd/temp path must be rejected");
        assert!(
            err.contains("current working directory or temp directory"),
            "unexpected outside-path error: {err}"
        );
    }

    // Any symlinked ancestor (direct parent or higher) must be rejected.
    let sym_dir = root.join("sym_dir");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&real_dir, &sym_dir).expect("create symlinked parent");
        let err = check_output_target(&sym_dir.join("clip.mp4"))
            .expect_err("direct symlinked parent must be rejected");
        assert!(err.contains("symlink"), "unexpected symlink error: {err}");
        let err2 = check_output_target(&sym_dir.join("missing_child/clip.mp4"))
            .expect_err("ancestor symlink above missing subdir must be rejected");
        assert!(err2.contains("symlink"), "unexpected ancestor symlink error: {err2}");

        let dangling_leaf = root.join("dangling.mp4");
        std::os::unix::fs::symlink(root.join("nonexistent.mp4"), &dangling_leaf)
            .expect("create dangling leaf symlink");
        let err3 = check_output_target(&dangling_leaf)
            .expect_err("dangling leaf symlink must be rejected");
        assert!(err3.contains("symlink"), "unexpected leaf symlink error: {err3}");
        drop(std::fs::remove_file(&dangling_leaf));
        drop(std::fs::remove_file(&sym_dir));
    }
    #[cfg(windows)]
    {
        let linked = std::os::windows::fs::symlink_dir(&real_dir, &sym_dir).is_ok()
            || std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&sym_dir)
                .arg(&real_dir)
                .status()
                .is_ok_and(|s| s.success());
        assert!(linked, "failed to create Windows symlink or directory junction for test");
        let err = check_output_target(&sym_dir.join("clip.mp4"))
            .expect_err("direct symlink/junction parent must be rejected");
        assert!(err.contains("symlink"), "unexpected symlink error: {err}");
        let err2 = check_output_target(&sym_dir.join("missing_child/clip.mp4"))
            .expect_err("ancestor symlink/junction above missing subdir must be rejected");
        assert!(err2.contains("symlink"), "unexpected ancestor symlink error: {err2}");
        drop(std::fs::remove_dir(&sym_dir));
    }
}
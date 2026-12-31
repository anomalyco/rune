#[test]
fn a_file_drop_hovers_then_drops_at_its_point() {
    let steps: Vec<_> = parse_script(json!([
        {"drag_files": {"paths": ["a.png"], "key": "zone"}},
        {"t": 0.5, "drop_files": {"paths": ["a.png", "b.png"], "at": [10, 20], "hover": 0.25}},
        {"t": 1.0, "drag_files": "leave"},
    ])).into_iter().map(|e| (e.t, format!("{:?}", e.kind), format!("{:?}", e.pos))).collect();
    let expected = [
        (0.0, r#"Files(Hover(["a.png"]))"#, r#"Key("zone")"#),
        (0.5, r#"Files(Hover(["a.png", "b.png"]))"#, "Xy(10.0, 20.0)"),
        (0.75, r#"Files(Drop(["a.png", "b.png"]))"#, "Xy(10.0, 20.0)"),
        (1.0, "Files(Leave)", "Rel(0.0, 0.0)"),
    ].map(|(t, k, p)| (t, k.to_owned(), p.to_owned()));
    assert_eq!(steps, expected);
}

#[test]
fn a_physical_chord_releases_its_modifiers_after_the_key() {
    use crate::PhysicalInput;
    let kinds: Vec<_> = parse_script(json!([{"physical": "alt+super+space"}, {"t": 0.1, "physical": "f5"}]))
        .into_iter().map(|e| match e.kind { Kind::Physical(event) => event, _ => panic!("physical parsed as another event") }).collect();
    let mods = "alt+super+space".parse::<crate::Shortcut>().unwrap().modifiers();
    let key = |key, mods, pressed| PhysicalInput::Key { key, mods, pressed, repeat: false, text: None, consumed_mods: Default::default() };
    use crate::PhysicalKeyCode::{F5, Space};
    let expected = [key(Space, mods, true), key(Space, mods, false), PhysicalInput::Modifiers(Mods::default()),
        key(F5, Mods::default(), true), key(F5, Mods::default(), false)];
    assert_eq!(format!("{kinds:?}"), format!("{expected:?}"));
}

#[test]
fn script_events_answer_a_file_dialog() {
    let kinds: Vec<_> = parse_script(json!([{"t": 0.1, "type": "file-dialog", "path": "/exports/a.json"}, {"t": 0.2, "type": "file-dialog-cancel"}]))
        .into_iter().map(|e| {
            let ScriptEvent::FileDialog(public) = e.public().event else { panic!("public event lost the dialog answer") };
            let Kind::FileDialog(path) = e.kind else { panic!("parsed as another event") };
            assert_eq!(public, path);
            path
        }).collect();
    assert_eq!(kinds, [Some("/exports/a.json".into()), None]);
}

#[test]
fn script_events_answer_a_multi_file_dialog() {
    let script = parse_script(json!([
        {"t": 0.1, "type": "file-dialog", "paths": ["/exports/a.csv", "/exports/b.csv"]},
        {"t": 0.2, "type": "file-dialog", "paths": []},
        {"t": 0.3, "type": "file-dialog-cancel"},
    ]));
    let ScriptEvent::FileDialogFiles(ref public_many) = script[0].public().event else { panic!("public event lost paths") };
    let Kind::FileDialogFiles(ref many) = script[0].kind else { panic!("parsed as another event") };
    assert_eq!(public_many, many);
    assert_eq!(many, &[std::path::PathBuf::from("/exports/a.csv"), std::path::PathBuf::from("/exports/b.csv")]);

    let ScriptEvent::FileDialogFiles(ref public_empty) = script[1].public().event else { panic!("public event lost empty paths") };
    assert!(public_empty.is_empty());

    assert!(matches!(script[2].public().event, ScriptEvent::FileDialog(None)));
    let with_checked = parse_script(json!([
        {"t": 0.1, "type": "file-dialog", "path": "/exports/out.csv", "checked": ["headers"]},
        {"t": 0.2, "type": "file-dialog", "paths": ["/a.csv", "/b.csv"], "checked": ["readonly", "hidden"]},
        {"t": 0.3, "type": "file-dialog", "path": "/exports/none.csv", "checked": []},
    ]));
    let ScriptEvent::FileDialogChoice(ref c0) = with_checked[0].public().event else {
        panic!("public event lost FileDialogChoice");
    };
    assert_eq!(c0.paths, vec![std::path::PathBuf::from("/exports/out.csv")]);
    assert_eq!(c0.checked, vec!["headers".to_owned()]);
    assert!(c0.is_checked("headers"));

    let ScriptEvent::FileDialogChoice(ref c1) = with_checked[1].public().event else {
        panic!("public event lost multi FileDialogChoice");
    };
    assert_eq!(c1.paths, vec![std::path::PathBuf::from("/a.csv"), std::path::PathBuf::from("/b.csv")]);
    assert_eq!(c1.checked, vec!["readonly".to_owned(), "hidden".to_owned()]);

    let ScriptEvent::FileDialogChoice(ref c2) = with_checked[2].public().event else {
        panic!("public event lost empty checked FileDialogChoice");
    };
    assert!(c2.checked.is_empty());

    assert!(try_parse_script(json!([{"t": 0.1, "type": "file-dialog", "path": "/a", "checked": "bad"}])).is_err());
    assert!(try_parse_script(json!([{"t": 0.1, "type": "file-dialog", "path": "/a", "checked": [123]}])).is_err());
}

#[test]
fn script_events_open_files_with_the_app() {
    let script = parse_script(json!([
        {"t": 0.1, "open_files": ["a.torrent", "dir/b.torrent"]},
        {"t": 0.25, "open_files": []},
    ]));
    assert_eq!(script.len(), 2);
    assert_eq!(script[0].t, 0.1);
    let ScriptEvent::OpenFiles(ref public_paths) = script[0].public().event else { panic!("public event lost open_files") };
    let Kind::OpenFiles(ref paths) = script[0].kind else { panic!("parsed as another event") };
    assert_eq!(public_paths, paths);
    assert_eq!(paths, &[std::path::PathBuf::from("a.torrent"), std::path::PathBuf::from("dir/b.torrent")]);

    let ScriptEvent::OpenFiles(ref public_empty) = script[1].public().event else { panic!("public event lost empty open_files") };
    assert!(public_empty.is_empty());

    let mut rt = Runtime::new((), |_: &(), _: &mut crate::Cx<()>| crate::el(), (100.0, 100.0), Env::default());
    let (core, mut app) = rt.split_mut();
    assert!(!script_input(core, &mut app, &script[0].kind, (0.0, 0.0)), "open_files is handled at the headless host, not script_input");
}

#[test]
fn script_events_service_parses_all_fields_and_rejects_malformed() {
    let script = parse_script(json!([
        {
            "t": 0.1,
            "service": {
                "message": "catchFromService",
                "text": "selected",
                "urls": ["https://rune.dev"],
                "files": ["/tmp/note.md"],
                "image": [1, 2, 255],
                "user_data": "tag"
            }
        },
        {"t": 0.2, "service": {"message": "minimal"}},
    ]));
    assert_eq!(script.len(), 2);
    let ScriptEvent::Service { ref message, ref input } = script[0].public().event else {
        panic!("public event lost service");
    };
    assert_eq!(message, "catchFromService");
    assert_eq!(input.text.as_deref(), Some("selected"));
    assert_eq!(input.urls, vec!["https://rune.dev"]);
    assert_eq!(input.files, vec![std::path::PathBuf::from("/tmp/note.md")]);
    assert_eq!(input.image.as_deref(), Some(&[1u8, 2, 255][..]));
    assert_eq!(input.user_data.as_deref(), Some("tag"));

    let ScriptEvent::Service { message: ref m2, input: ref i2 } = script[1].public().event else {
        panic!("public event lost minimal service");
    };
    assert_eq!(m2, "minimal");
    assert_eq!(*i2, crate::ServiceInput::default());

    let mut rt = Runtime::new((), |_: &(), _: &mut crate::Cx<()>| crate::el(), (100.0, 100.0), Env::default());
    let (core, mut app) = rt.split_mut();
    assert!(!script_input(core, &mut app, &script[0].kind, (0.0, 0.0)));

    for bad in [
        json!([{"t": 0.0, "service": "not-an-object"}]),
        json!([{"t": 0.0, "service": {"message": ""}}]),
        json!([{"t": 0.0, "service": {"text": "missing-message"}}]),
        json!([{"t": 0.0, "service": {"message": "ok", "urls": "not-array"}}]),
        json!([{"t": 0.0, "service": {"message": "ok", "image": [256]}}]),
    ] {
        assert!(try_parse_script(bad).is_err());
    }
}

#[test]
fn script_events_close_request_reaches_headless_host() {
    let script = parse_script(json!([
        {"t": 0.15, "close_request": true},
    ]));
    assert_eq!(script.len(), 1);
    assert_eq!(script[0].t, 0.15);
    assert!(matches!(script[0].public().event, ScriptEvent::CloseRequest));
    assert!(matches!(script[0].kind, Kind::CloseRequest));

    let mut rt = Runtime::new((), |_: &(), _: &mut crate::Cx<()>| crate::el(), (100.0, 100.0), Env::default());
    let (core, mut app) = rt.split_mut();
    assert!(!script_input(core, &mut app, &script[0].kind, (0.0, 0.0)), "close_request is handled at the headless host, not script_input");
}

#[test]
fn script_events_quit_request_reaches_headless_host() {
    let script = parse_script(json!([
        {"t": 0.25, "quit_request": true},
        {"t": 0.50, "quit_request": "user"},
        {"t": 0.75, "quit_request": "session_end"},
        {"t": 1.00, "quit_request": "session-end"},
        {"t": 1.25, "quit_request": "unknown"},
        {"t": 1.50, "quit_request": true, "reason": "session_end"},
    ]));
    assert_eq!(script.len(), 6);
    assert_eq!(script[0].t, 0.25);
    assert!(matches!(script[0].public().event, ScriptEvent::QuitRequest));
    assert!(matches!(script[0].kind, Kind::QuitRequest(None)));
    assert!(matches!(script[1].public().event, ScriptEvent::QuitRequestWithReason(crate::QuitReason::User)));
    assert!(matches!(script[2].public().event, ScriptEvent::QuitRequestWithReason(crate::QuitReason::SessionEnd)));
    assert!(matches!(script[3].public().event, ScriptEvent::QuitRequestWithReason(crate::QuitReason::SessionEnd)));
    assert!(matches!(script[4].public().event, ScriptEvent::QuitRequestWithReason(crate::QuitReason::Unknown)));
    assert!(matches!(script[5].public().event, ScriptEvent::QuitRequestWithReason(crate::QuitReason::SessionEnd)));

    let mut rt = Runtime::new((), |_: &(), _: &mut crate::Cx<()>| crate::el(), (100.0, 100.0), Env::default());
    let (core, mut app) = rt.split_mut();
    assert!(!script_input(core, &mut app, &script[0].kind, (0.0, 0.0)), "quit_request is handled at the headless host, not script_input");
    assert!(!script_input(core, &mut app, &script[2].kind, (0.0, 0.0)), "quit_request with reason is handled at the headless host");
}

#[test]
fn script_events_answer_a_pop_up_menu() {
    let kinds: Vec<_> = parse_script(json!([{"t": 0.2, "type": "menu-cancel"}, {"t": 0.1, "type": "menu-pick", "id": "dark"}]))
        .into_iter().map(|e| {
            let ScriptEvent::PopupMenu(public) = e.public().event else { panic!("public event lost the pop-up answer") };
            let Kind::PopupMenu(picked) = e.kind else { panic!("parsed as another event") };
            assert_eq!(public, picked);
            picked
        }).collect();
    assert_eq!(kinds, [Some("dark".to_owned()), None]);
}

#[test]
fn a_script_paste_can_carry_html_rtf_and_an_image() {
    let png = std::env::temp_dir().join(format!("rune-script-paste-{}.png", std::process::id()));
    std::fs::write(&png, crate::drag_out::encode_png(1, 2, &[9; 8]).unwrap()).unwrap();
    let script = parse_script(json!([
        {"type": "paste", "text": "plain"},
        {"paste": "short"},
        {"paste": {"text": "Hi", "html": "<b>Hi</b><img src=x onerror=y>", "rtf": "{\\rtf1 Hi}"}},
        {"paste": {"png": png.to_str().unwrap()}},
    ]));
    let public: Vec<_> = script.iter().map(|e| format!("{:?}", e.public().event)).collect();
    assert_eq!(public[..2], [r#"Paste("plain")"#, r#"Paste("short")"#]);
    assert!(public[2].starts_with("PasteContent("), "{}", public[2]);
    let mut rt = Runtime::new(Vec::new(), |_: &Vec<crate::ClipboardContent>, _: &mut crate::Cx<Vec<crate::ClipboardContent>>| {
        crate::el().on_paste_content(|s: &mut Vec<crate::ClipboardContent>, content, _| s.push(content.clone()))
    }, (100.0, 100.0), Env::default());
    rt.frame(0.0);
    for event in script {
        let Kind::Paste(content) = event.kind else { panic!("paste parsed as another event") };
        rt.paste_content(content);
    }
    rt.frame(0.0);
    std::fs::remove_file(&png).ok();
    let texts: Vec<_> = rt.state.iter().map(|c| (c.text(), c.html(), c.rtf(), c.image().map(crate::ClipboardImage::size))).collect();
    assert_eq!(texts, [
        ("plain", None, None, None), ("short", None, None, None),
        ("Hi", Some(r#"<b>Hi</b><img src="x">"#), Some("{\\rtf1 Hi}"), None), ("", None, None, Some((1, 2))),
    ]);
}

#[test]
fn a_script_key_with_a_code_reaches_handlers_with_its_physical_key() {
    let script = parse_script(json!([
        {"type": "key", "name": "&", "cmd": true, "shift": true, "code": "7"},
        {"t": 0.1, "type": "key", "name": "&", "cmd": true, "shift": true},
    ]));
    type Seen = Vec<(Key, Option<crate::PhysicalKeyCode>)>;
    let mut rt = Runtime::new(Seen::new(), |_: &Seen, _: &mut crate::Cx<Seen>| crate::el(), (100.0, 100.0), Env::default());
    rt.on_key = Some(|s, ev, tx| { s.push((ev.key.clone(), tx.physical_key())); true });
    for event in script {
        match event.kind {
            Kind::Key(k, _) => rt.key(k),
            Kind::Physical(input) => rt.physical_input(input),
            kind => {
                let (core, mut app) = rt.split_mut();
                assert!(canvas_input(core, &mut app, &kind, (0.0, 0.0)), "unexpected {kind:?}");
            }
        }
        rt.frame(0.0);
    }
    assert_eq!(rt.state, [(Key::Command('&'), Some(crate::PhysicalKeyCode::Digit7)), (Key::Command('&'), None)]);
}

#[test]
fn a_script_key_with_a_code_reaches_handlers_with_its_unmodified_character() {
    let script = parse_script(json!([
        {"type": "key", "name": "å", "alt": true, "code": "a", "base": "a"},
        {"t": 0.1, "type": "key", "name": "k", "cmd": true, "code": "k"},
        {"t": 0.2, "type": "key", "name": "&", "cmd": true, "shift": true, "code": "7"},
        {"t": 0.3, "type": "key", "name": "k", "cmd": true},
        {"t": 0.4, "type": "key-up", "name": "q", "code": "a"},
    ]));
    type Seen = Vec<(Key, Option<char>)>;
    let view = |_: &Seen, _: &mut crate::Cx<Seen>| crate::el()
        .on_key_up(|s: &mut Seen, ev, tx| { s.push((ev.key.clone(), tx.key_base())); true });
    let mut rt = Runtime::new(Seen::new(), view, (100.0, 100.0), Env::default());
    rt.on_key = Some(|s, ev, tx| { s.push((ev.key.clone(), tx.key_base())); true });
    for event in script {
        match event.kind {
            Kind::Key(k, _) => rt.key(k),
            Kind::Physical(input) => rt.physical_input(input),
            kind => {
                let (core, mut app) = rt.split_mut();
                assert!(canvas_input(core, &mut app, &kind, (0.0, 0.0)), "unexpected {kind:?}");
            }
        }
        rt.frame(0.0);
    }
    assert_eq!(rt.state, [
        (Key::Text("å".into()), Some('a')),
        (Key::Command('k'), Some('k')),
        (Key::Command('&'), None),
        (Key::Command('k'), None),
        (Key::Text("q".into()), Some('q')),
    ]);
}

#[test]
fn a_script_key_can_be_a_held_keys_repeat() {
    let script = parse_script(json!([
        {"type": "key", "name": "Enter"},
        {"t": 0.1, "type": "key", "name": "Enter", "repeat": true},
        {"t": 0.2, "physical": "f5", "repeat": true},
    ]));
    let mut rt = Runtime::new(Vec::new(), |_: &Vec<bool>, _: &mut crate::Cx<Vec<bool>>| crate::el(), (100.0, 100.0), Env::default());
    rt.on_key = Some(|s, _, tx| { s.push(tx.key_repeat()); true });
    let mut physical = Vec::new();
    for event in script {
        match event.kind {
            Kind::Key(k, false) => rt.key(k),
            Kind::Key(k, true) => rt.repeat_key(k),
            Kind::Physical(crate::PhysicalInput::Key { pressed, repeat, .. }) => physical.push((pressed, repeat)),
            other => panic!("unexpected {other:?}"),
        }
    }
    rt.frame(0.0);
    assert_eq!(rt.state, [false, true]);
    assert_eq!(physical, [(true, true), (false, false)], "the release that ends a hold is not a repeat");
}

#[test]
fn window_panel_headless_focus_steps_preserve_false_and_event_order() {
    let script = parse_script(rune_json::json!([{"focus":true}, {"t":0.1,"focus":false}, {"t":0.2,"focus":false}]));
    let mut rt = Runtime::new(Vec::new(), |_: &Vec<bool>, _: &mut crate::Cx<Vec<bool>>| crate::el(), (100.0, 100.0), Env::default());
    rt.hooks.on_focus = Some(|s, focused, _| s.push(focused));
    assert_eq!(script.len(), 3);
    for event in script {
        let Kind::Focus(focused) = event.kind else { panic!("focus parsed as pointer action") };
        rt.window_focus(focused);
    }
    assert_eq!(rt.state, [true, false]);
}

#[test]
fn scripts_drive_wheels_pinches_other_buttons_and_key_releases() {
    use crate::{GesturePhase, PointerButton};
    let script = parse_script(json!([
        {"type": "wheel", "x": 10, "y": 20, "dx": -4, "dy": 6, "cmd": true, "phase": "began"},
        {"t": 0.1, "type": "magnify", "delta": 0.2},
        {"t": 0.2, "type": "drag", "button": "middle", "key": "canvas", "dx": 30, "dur": 0.01},
        {"t": 0.3, "type": "key-up", "name": " "},
    ]));
    let kinds: Vec<_> = script.iter().map(|e| format!("{:?}", e.kind)).collect();
    assert!(matches!(script[0].kind, Kind::Move), "a wheel at a point moves the pointer there: {kinds:?}");
    let Kind::WheelEvent(w) = script[1].kind else { panic!("{kinds:?}") };
    assert_eq!((w.dx, w.dy, w.mods.cmd, w.phase, w.precise), (-4.0, 6.0, true, GesturePhase::Began, true));
    assert!(!w.momentum, "wheel momentum defaults to false when omitted");
    assert_eq!(w.time, None, "wheel time defaults to None when omitted");
    assert!(matches!(script[2].kind, Kind::Magnify(m) if m.delta == 0.2) && matches!(script[2].pos, Pos::Rel(..)));
    assert!(matches!(script[4].kind, Kind::ButtonDown(PointerButton::Middle)), "{kinds:?}");
    assert!(script.iter().any(|e| matches!(e.kind, Kind::ButtonUp(PointerButton::Middle))));
    let last = script.last().unwrap();
    assert!(matches!(&last.kind, Kind::KeyUp(k) if k.key == Key::Text(" ".into())));
    assert!(matches!(last.public().event, ScriptEvent::KeyUp(_)));
    assert!(matches!(script[1].public().event, ScriptEvent::Pointer { action: PointerAction::Wheel(_), .. }));
}

#[test]
fn keyed_events_with_wait_s_emit_await_key_before_the_event() {
    let script = parse_script(json!([
        {"t": 0.2, "type": "tap", "key": "submit", "wait_s": 3.5},
        {"t": 0.5, "type": "wheel", "key": "list", "dy": -40, "wait_s": 1},
        {"t": 0.8, "wait_s": 2, "drop_files": {"paths": ["a.png"], "key": "zone"}},
        {"t": 1.0, "type": "tap", "key": "no-wait"},
        {"t": 1.2, "type": "tap", "key": "zero-wait", "wait_s": 0},
        {"t": 1.4, "type": "tap", "x": 10, "y": 20, "wait_s": 5},
    ]));

    // t = 0.2: AwaitKey precedes Move, Down (and Up at 0.28).
    assert_eq!(script[0].t, 0.2);
    assert!(matches!(&script[0].kind, Kind::AwaitKey { key, wait_s } if key == "submit" && *wait_s == 3.5));
    assert!(matches!(script[0].pos, Pos::Rel(0.0, 0.0)));
    assert!(matches!(&script[0].public().event, ScriptEvent::AwaitKey { key, wait_s } if key == "submit" && *wait_s == 3.5));
    assert!(matches!(script[1].kind, Kind::Move) && matches!(&script[1].pos, Pos::Key(k) if k == "submit"));
    assert!(matches!(script[2].kind, Kind::Down) && matches!(&script[2].pos, Pos::Key(k) if k == "submit"));

    // t = 0.5: AwaitKey precedes wheel's Move and WheelEvent.
    let wheel_wait = script.iter().position(|e| matches!(&e.kind, Kind::AwaitKey { key, wait_s } if key == "list" && *wait_s == 1.0)).expect("wheel await");
    assert_eq!(script[wheel_wait].t, 0.5);
    assert!(matches!(script[wheel_wait + 1].kind, Kind::Move));
    assert!(matches!(script[wheel_wait + 2].kind, Kind::WheelEvent(_)));

    // t = 0.8: AwaitKey precedes drop_files Hover + Drop.
    let drop_wait = script.iter().position(|e| matches!(&e.kind, Kind::AwaitKey { key, wait_s } if key == "zone" && *wait_s == 2.0)).expect("drop_files await");
    assert_eq!(script[drop_wait].t, 0.8);
    assert!(matches!(script[drop_wait + 1].kind, Kind::Files(FileStep::Hover(_))));

    // Events without wait_s, with wait_s: 0, or without key emit no AwaitKey.
    let awaits: Vec<&str> = script.iter().filter_map(|e| match &e.kind {
        Kind::AwaitKey { key, .. } => Some(key.as_str()),
        _ => None,
    }).collect();
    assert_eq!(awaits, ["submit", "list", "zone"]);

    // script_input does not handle AwaitKey directly.
    let mut rt = Runtime::new((), |_: &(), _: &mut crate::Cx<()>| crate::el(), (100.0, 100.0), Env::default());
    let (core, mut app) = rt.split_mut();
    assert!(!script_input(core, &mut app, &script[0].kind, (0.0, 0.0)));
}

#[test]
fn wait_only_steps_emit_await_key_without_tapping() {
    // Explicit {"type": "wait", "key": K, "wait_s": N} emits only AwaitKey.
    let explicit = parse_script(json!([
        {"t": 0.5, "type": "wait", "key": "later", "wait_s": 5.0}
    ]));
    assert_eq!(explicit.len(), 1);
    assert_eq!(explicit[0].t, 0.5);
    assert!(matches!(&explicit[0].kind, Kind::AwaitKey { key, wait_s } if key == "later" && *wait_s == 5.0));

    // Composes with "window" just like other steps, without adding a tap.
    let with_window = parse_script(json!([
        {"t": 0.4, "window": "main", "type": "wait", "key": "ready", "wait_s": 1.5},
    ]));
    assert_eq!(with_window.len(), 2);
    assert!(matches!(&with_window[0].kind, Kind::SelectWindow(w) if w == "main"));
    assert!(matches!(&with_window[1].kind, Kind::AwaitKey { key, wait_s } if key == "ready" && *wait_s == 1.5));

    // Defaults that must not move: omitted "type" still defaults to "tap" (with or without wait_s).
    let shorthand_tap = parse_script(json!([{"t": 0.5, "key": "later", "wait_s": 5.0}]));
    assert_eq!(shorthand_tap.len(), 4);
    assert!(matches!(&shorthand_tap[0].kind, Kind::AwaitKey { key, wait_s } if key == "later" && *wait_s == 5.0));
    assert!(matches!(shorthand_tap[1].kind, Kind::Move) && matches!(&shorthand_tap[1].pos, Pos::Key(k) if k == "later"));
    assert!(matches!(shorthand_tap[2].kind, Kind::Down) && matches!(&shorthand_tap[2].pos, Pos::Key(k) if k == "later"));
    assert!(matches!(shorthand_tap[3].kind, Kind::Up));

    let plain_tap = parse_script(json!([{"t": 0.1, "key": "btn"}]));
    assert_eq!(plain_tap.len(), 3);
    assert!(matches!(plain_tap[0].kind, Kind::Move));
    assert!(matches!(plain_tap[1].kind, Kind::Down));
    assert!(matches!(plain_tap[2].kind, Kind::Up));

    let move_wait = parse_script(json!([{"t": 0.5, "key": "later", "wait_s": 5.0, "type": "move"}]));
    assert_eq!(move_wait.len(), 2);
    assert!(matches!(&move_wait[0].kind, Kind::AwaitKey { key, wait_s } if key == "later" && *wait_s == 5.0));
    assert!(matches!(move_wait[1].kind, Kind::Move));

    let focus_wait = parse_script(json!([{"t": 0.5, "focus_key": "later", "wait_s": 5.0}]));
    assert_eq!(focus_wait.len(), 2);
    assert!(matches!(&focus_wait[0].kind, Kind::AwaitKey { key, wait_s } if key == "later" && *wait_s == 5.0));
    assert!(matches!(&focus_wait[1].kind, Kind::FocusKey { key, ring: true } if key == "later"));

    // Invalid "type": "wait" steps fail cleanly.
    for bad in [
        json!([{"t": 0.1, "type": "wait", "wait_s": 1.0}]),
        json!([{"t": 0.1, "type": "wait", "key": "", "wait_s": 1.0}]),
        json!([{"t": 0.1, "type": "wait", "key": "later"}]),
        json!([{"t": 0.1, "type": "wait", "key": "later", "wait_s": 0}]),
    ] {
        assert!(try_parse_script(bad.clone()).is_err(), "expected wait step {bad} to fail");
    }
}

#[test]
fn a_script_wait_is_held_to_a_deadline_the_clock_can_reach() {
    let now = crate::time::now();
    assert_eq!(script::wait_until(now, 3.5), Ok(now + std::time::Duration::from_secs_f64(3.5)));
    assert!(script::wait_until(now, 1e300).is_err(), "a wait too long for a Duration reports");
    assert!(script::wait_until(now, f64::INFINITY).is_err(), "an infinite wait reports");
    assert!(script::wait_until(now, -5.0).is_ok(), "a negative wait becomes no wait");
}

#[test]
fn script_prefer_and_text_scale_events_parse_sanitize_and_reject_invalid() {
    let script = parse_script(json!([
        { "t": 1.2, "prefer": { "reduce_motion": true, "increase_contrast": false } },
        { "t": 2.0, "text_scale": 1.3 },
        { "t": 2.5, "prefer": { "reduce_transparency": true }, "text_scale": 10.0 },
        { "t": 3.0, "text_scale": 0.1 },
        { "t": 3.5, "prefer": {} }
    ]));
    assert_eq!(script.len(), 6);
    assert_eq!(script[0].t, 1.2);
    assert!(matches!(
        script[0].public().event,
        ScriptEvent::Prefer { reduce_motion: Some(true), reduce_transparency: None, increase_contrast: Some(false) }
    ));
    assert_eq!(script[1].t, 2.0);
    assert!(matches!(script[1].public().event, ScriptEvent::TextScale(s) if (s - 1.3).abs() < 1e-6));
    assert!(matches!(
        script[2].public().event,
        ScriptEvent::Prefer { reduce_motion: None, reduce_transparency: Some(true), increase_contrast: None }
    ));
    assert!(matches!(script[3].public().event, ScriptEvent::TextScale(s) if s == 5.0));
    assert!(matches!(script[4].public().event, ScriptEvent::TextScale(s) if s == 0.25));
    assert!(matches!(
        script[5].public().event,
        ScriptEvent::Prefer { reduce_motion: None, reduce_transparency: None, increase_contrast: None }
    ));

    for bad in [
        json!([{ "t": 0.1, "prefer": null }]),
        json!([{ "t": 0.1, "prefer": true }]),
        json!([{ "t": 0.1, "prefer": "reduce-motion" }]),
        json!([{ "t": 0.1, "prefer": [] }]),
        json!([{ "t": 0.1, "prefer": { "foo": true } }]),
        json!([{ "t": 0.1, "prefer": { "reduce-motion": true } }]),
        json!([{ "t": 0.1, "prefer": { "reduce_motion": "yes" } }]),
        json!([{ "t": 0.1, "prefer": { "reduce_motion": 1 } }]),
        json!([{ "t": 0.1, "prefer": { "reduce_motion": null } }]),
        json!([{ "t": 0.1, "prefer": { "reduce_motion": true }, "extra": 1 }]),
        json!([{ "t": 0.1, "text_scale": 0 }]),
        json!([{ "t": 0.1, "text_scale": -1.5 }]),
        json!([{ "t": 0.1, "text_scale": "1.3" }]),
        json!([{ "t": 0.1, "text_scale": null }]),
        json!([{ "t": 0.1, "text_scale": true }]),
        json!([{ "t": 0.1, "text_scale": 1e40 }]),
        json!([{ "t": 0.1, "text_scale": 1.2, "extra": true }]),
    ] {
        assert!(try_parse_script(bad.clone()).is_err(), "expected script {bad} to fail");
    }

    let mut rt = Runtime::new((), |_: &(), _: &mut crate::Cx<()>| crate::el(), (100.0, 100.0), Env::default());
    {
        let (core, mut app) = rt.split_mut();
        assert!(script_input(core, &mut app, &script[0].kind, (0.0, 0.0)));
        assert!(script_input(core, &mut app, &script[1].kind, (0.0, 0.0)));
    }
    assert!(rt.system_reduced_motion());
    assert!(!rt.system_reduced_transparency());
    assert!(!rt.system_increased_contrast());
    assert_eq!(rt.system_text_scale(), 1.3);
}

#[test]
fn wheel_step_parses_optional_momentum_and_time_and_rejects_invalid_values() {
    use crate::GesturePhase;

    let script = parse_script(json!([
        {"t": 0.1, "type": "wheel", "x": 10, "y": 20, "dy": -12, "phase": "began"},
        {"t": 0.12, "type": "wheel", "dy": -8, "phase": "moved", "momentum": null, "time": null},
        {"t": 0.14, "type": "wheel", "dy": 0, "phase": "ended", "momentum": false, "time": 0},
        {"t": 0.16, "type": "wheel", "dy": -6, "phase": "began", "momentum": true},
        {"t": 0.18, "type": "wheel", "dy": -3, "phase": "moved", "momentum": true, "time": 123_456.789},
        {"t": 0.20, "type": "wheel", "dy": 0, "phase": "ended", "momentum": true},
    ]));
    let wheels: Vec<_> = script.iter().filter_map(|e| match e.kind {
        Kind::WheelEvent(w) => Some((e.t, w)),
        _ => None,
    }).collect();
    assert_eq!(wheels.len(), 6);
    assert_eq!((wheels[0].1.phase, wheels[0].1.momentum, wheels[0].1.time), (GesturePhase::Began, false, None));
    assert_eq!((wheels[1].1.phase, wheels[1].1.momentum, wheels[1].1.time), (GesturePhase::Moved, false, None));
    assert_eq!((wheels[2].1.phase, wheels[2].1.momentum, wheels[2].1.time), (GesturePhase::Ended, false, Some(0.0)));
    assert_eq!((wheels[3].1.phase, wheels[3].1.momentum, wheels[3].1.time), (GesturePhase::Began, true, None));
    assert_eq!((wheels[4].1.phase, wheels[4].1.momentum, wheels[4].1.time), (GesturePhase::Moved, true, Some(123_456.789)));
    assert_eq!((wheels[5].1.phase, wheels[5].1.momentum, wheels[5].1.time), (GesturePhase::Ended, true, None));

    for bad in [
        json!([{"type": "wheel", "dy": -4, "momentum": "true"}]),
        json!([{"type": "wheel", "dy": -4, "momentum": 1}]),
        json!([{"type": "wheel", "dy": -4, "momentum": []}]),
        json!([{"type": "wheel", "dy": -4, "momentum": {}}]),
        json!([{"type": "wheel", "dy": -4, "time": -0.01}]),
        json!([{"type": "wheel", "dy": -4, "time": "0.1"}]),
        json!([{"type": "wheel", "dy": -4, "time": true}]),
        json!([{"type": "wheel", "dy": -4, "time": []}]),
        json!([{"type": "wheel", "dy": -4, "time": {}}]),
    ] {
        assert!(try_parse_script(bad.clone()).is_err(), "expected invalid wheel step {bad} to fail");
    }
}

#[test]
fn script_input_at_delivers_wheel_momentum_and_seeds_headless_timestamps() {
    use crate::{Cx, El, GesturePhase, WheelEvent, el};

    #[derive(Default)]
    struct Seen {
        wheels: Vec<(WheelEvent, Option<crate::time::Instant>)>,
    }

    fn view(_: &Seen, _: &mut Cx<Seen>) -> El {
        el().key("reader").size(200.0, 200.0).on_wheel(|s: &mut Seen, ev: WheelEvent, tx| {
            s.wheels.push((ev, tx.input_time()));
            true
        })
    }

    let mut rt = Runtime::new(Seen::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(1.0); // Virtual clock == 1.0 so seeded script times stand out clearly.

    // Direct `script_input` (without `t`) keeps falling back to the runtime virtual clock (1.0),
    // and eased `Kind::Wheel` receives its seeded script time when an `on_wheel` handler listens.
    // Send these before the phased trackpad sequence so `wheel_lock` stays `Unphased`.
    {
        let fallback = Kind::WheelEvent(WheelEvent::new(0.0, -10.0));
        let (core, mut app) = rt.split_mut();
        assert!(script_input(core, &mut app, &fallback, (50.0, 50.0)));
    }
    {
        let eased = Kind::Wheel(0.0, -15.0);
        let (core, mut app) = rt.split_mut();
        assert!(script_input_at(core, &mut app, &eased, (50.0, 50.0), Some(0.512)));
    }

    // Coalesce a mouse-wheel burst, an explicit `"time"` override, and a trackpad coast into one
    // headless frame: each keeps its own timestamp while `input_time` stays `None`.
    let script = parse_script(json!([
        {"t": 0.100, "type": "wheel", "x": 50, "y": 50, "dy": -40, "precise": false},
        {"t": 0.150, "type": "wheel", "dy": -40, "precise": false},
        {"t": 0.400, "type": "wheel", "dy": -40, "precise": false},
        {"t": 0.420, "type": "wheel", "dy": -12, "phase": "began", "momentum": true},
        {"t": 0.436, "type": "wheel", "dy": -6, "phase": "moved", "momentum": true, "time": 9.25},
        {"t": 0.452, "type": "wheel", "dy": 0, "phase": "ended", "momentum": true},
    ]));
    let mut drag_target = None;
    for ev in &script {
        let pt = script_point(rt.core(), ev, (0.0, 0.0), &mut drag_target).expect("point");
        let (core, mut app) = rt.split_mut();
        assert!(script_input_at(core, &mut app, &ev.kind, pt, Some(ev.t)));
    }
    rt.frame(1.0 / 60.0);

    let seen = &rt.state.wheels;
    assert_eq!(seen.len(), 8);
    assert!(seen.iter().all(|(_, it)| it.is_none()), "headless scripts keep Tx::input_time() == None");
    let expected = [
        (GesturePhase::Moved, false, 1.0),
        (GesturePhase::Moved, false, 0.512),
        (GesturePhase::Moved, false, 0.100),
        (GesturePhase::Moved, false, 0.150),
        (GesturePhase::Moved, false, 0.400),
        (GesturePhase::Began, true, 0.420),
        (GesturePhase::Moved, true, 9.25),
        (GesturePhase::Ended, true, 0.452),
    ];
    for (idx, (phase, momentum, time_s)) in expected.into_iter().enumerate() {
        let ev = seen[idx].0;
        assert_eq!(ev.phase, phase, "wheel {idx} phase");
        assert_eq!(ev.momentum, momentum, "wheel {idx} momentum");
        let got = ev.time.expect("dispatched wheel must carry time");
        assert!((got - time_s).abs() <= 1e-9, "wheel {idx}: expected {time_s}, got {got}");
    }
    // Verify 160 ms burst debounce math against seeded timestamps inside a single slow frame.
    let gap_within = seen[3].0.time.unwrap() - seen[2].0.time.unwrap();
    let gap_across = seen[4].0.time.unwrap() - seen[3].0.time.unwrap();
    assert!(gap_within < 0.160 && (gap_within - 0.050).abs() <= 1e-9, "gap_within={gap_within}");
    assert!(gap_across > 0.160 && (gap_across - 0.250).abs() <= 1e-9, "gap_across={gap_across}");
}

#[test]
fn pointer_leave_parses_stamps_time_and_oob_move_leaves_only_when_uncaptured() {
    #[derive(Default)]
    struct State {
        hovered: bool,
        hover_log: Vec<bool>,
        drag_xs: Vec<f32>,
    }
    fn view(_: &State, _: &mut Cx<State>) -> El {
        crate::el().key("canvas")
            .size(160.0, 100.0)
            .on_hover_change(|s: &mut State, over, _| {
                s.hovered = over;
                s.hover_log.push(over);
            })
            .on_drag(|s: &mut State, d, _| s.drag_xs.push(d.window[0]))
    }

    let script = parse_script(json!([
        {"t": 0.1, "type": "pointer-leave"},
        {"t": 0.2, "window": "secondary", "type": "pointer-leave"},
    ]));
    assert_eq!(script.len(), 3);
    assert!(matches!(script[0].kind, Kind::PointerLeave));
    assert!(script[0].kind.stamps_input_time());
    assert!(matches!(script[0].public().event, ScriptEvent::PointerLeave));
    assert!(matches!(&script[1].kind, Kind::SelectWindow(w) if w == "secondary"));
    assert!(matches!(script[2].kind, Kind::PointerLeave));

    let mut rt = Runtime::new(State::default(), view, (160.0, 100.0), Env::new(false, 1.0));
    rt.frame(0.0);

    // Move inside -> hovered.
    {
        let (core, mut app) = rt.split_mut();
        assert!(script_input(core, &mut app, &Kind::Move, (40.0, 40.0)));
    }
    rt.frame(1.0 / 60.0);
    assert!(rt.state.hovered && rt.pointer().is_some());

    // Explicit `Kind::PointerLeave` clears hover and pointer.
    {
        let (core, mut app) = rt.split_mut();
        assert!(script_input(core, &mut app, &Kind::PointerLeave, (0.0, 0.0)));
    }
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.hovered && rt.pointer().is_none());

    // Uncaptured out-of-bounds `Kind::Move` implicitly leaves.
    {
        let (core, mut app) = rt.split_mut();
        assert!(script_input(core, &mut app, &Kind::Move, (40.0, 40.0)));
    }
    rt.frame(1.0 / 60.0);
    assert!(rt.state.hovered);
    {
        let (core, mut app) = rt.split_mut();
        assert!(script_input(core, &mut app, &Kind::Move, (-10.0, 40.0)));
    }
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.hovered && rt.pointer().is_none());
    assert_eq!(rt.state.hover_log, vec![true, false, true, false]);

    // Captured drag moving out of bounds keeps delivering drag updates.
    {
        let (core, mut app) = rt.split_mut();
        assert!(script_input(core, &mut app, &Kind::Move, (40.0, 40.0)));
        assert!(script_input(core, &mut app, &Kind::Down, (40.0, 40.0)));
        assert!(script_input(core, &mut app, &Kind::Move, (-15.0, 40.0)));
        assert!(script_input(core, &mut app, &Kind::Up, (-15.0, 40.0)));
    }
    rt.frame(1.0 / 60.0);
    assert!(rt.state.drag_xs.iter().any(|&x| x < 0.0), "captured drag xs: {:?}", rt.state.drag_xs);
}

#[test]
fn test_script_helpers_panic_instead_of_exiting_on_invalid_script() {
    for result in [
        std::panic::catch_unwind(|| parse_script(json!([{"t": 0.0, "type": "key", "name": "down"}]))),
        std::panic::catch_unwind(|| load_script(&json!([{"t": 0.0, "type": "key", "name": "down"}]))),
    ] {
        let payload = result.expect_err("invalid test script must panic rather than exit(2)");
        let msg = payload
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| payload.downcast_ref::<&str>().copied())
            .unwrap_or("");
        assert!(msg.contains("unknown key down"), "unexpected panic message: {msg:?}");
    }
}

#[test]
fn clipboard_and_custom_paste_formats_parse_validate_and_seed() {
    let script = parse_script(json!([
        {"t": 0.0, "clipboard": "plain-copy"},
        {"t": 0.1, "clipboard": {
            "text": "fallback",
            "html": "<b>bold</b><script>evil()</script>",
            "formats": {
                "application/x-doc": "doc-utf8",
                "application/octet-stream": [1, 2, 255],
                "text/csv": {"text": "a,b"},
                "application/x-bin": {"bytes": [9, 10]}
            }
        }},
        {"t": 0.2, "type": "clipboard", "text": "typed", "formats": {"application/x-id": "42"}},
        {"t": 0.3, "paste": {"text": "p1", "formats": {"application/x-node": "n1"}}},
        {"t": 0.4, "type": "paste", "text": "p2", "formats": {"application/x-node": [7, 8]}}
    ]));
    assert_eq!(script.len(), 5);
    assert!(!script[0].kind.stamps_input_time());
    assert!(!script[1].kind.stamps_input_time());
    assert!(script[3].kind.stamps_input_time());

    let Kind::Clipboard(c0) = &script[0].kind else { panic!("expected Clipboard") };
    assert_eq!(c0.text(), "plain-copy");
    let ScriptEvent::Clipboard(pub0) = script[0].public().event else { panic!("expected ScriptEvent::Clipboard") };
    assert_eq!(pub0, *c0);

    let Kind::Clipboard(c1) = &script[1].kind else { panic!("expected Clipboard") };
    assert_eq!(c1.text(), "fallback");
    assert_eq!(c1.html(), Some("<b>bold</b><script>evil()</script>"));
    assert_eq!(c1.custom_type("application/x-doc"), Some(b"doc-utf8".as_slice()));
    assert_eq!(c1.custom_type("application/octet-stream"), Some(&[1u8, 2, 255][..]));
    assert_eq!(c1.custom_type("text/csv"), Some(b"a,b".as_slice()));
    assert_eq!(c1.custom_type("application/x-bin"), Some(&[9u8, 10][..]));

    let Kind::Clipboard(c2) = &script[2].kind else { panic!("expected typed Clipboard") };
    assert_eq!(c2.text(), "typed");
    assert_eq!(c2.custom_type("application/x-id"), Some(b"42".as_slice()));

    let Kind::Paste(p1) = &script[3].kind else { panic!("expected Paste") };
    assert!(p1.is_rich());
    assert_eq!(p1.custom_type("application/x-node"), Some(b"n1".as_slice()));
    let ScriptEvent::PasteContent(pub_p1) = script[3].public().event else { panic!("expected PasteContent") };
    assert_eq!(pub_p1, *p1);

    let Kind::Paste(p2) = &script[4].kind else { panic!("expected typed Paste") };
    assert_eq!(p2.custom_type("application/x-node"), Some(&[7u8, 8][..]));

    // Validation errors: invalid MIME, >255 / negative bytes, conflicting text+bytes, bad shapes.
    for bad in [
        json!([{"clipboard": 123}]),
        json!([{"paste": {"formats": "not-an-object"}}]),
        json!([{"paste": {"formats": {"bad mime": "v"}}}]),
        json!([{"paste": {"formats": {"": "v"}}}]),
        json!([{"paste": {"formats": {"application/x-a": [256]}}}]),
        json!([{"paste": {"formats": {"application/x-a": [-1]}}}]),
        json!([{"paste": {"formats": {"application/x-a": {"text": "a", "bytes": [1]}}}}]),
        json!([{"paste": {"formats": {"application/x-a": {"unknown": "x"}}}}]),
        json!([{"paste": {"formats": {"application/x-a": {}}}}]),
    ] {
        assert!(try_parse_script(bad.clone()).is_err(), "expected error for {bad}");
    }

    // `seed_script_clipboard` attaches lazily when absent, sanitizes HTML, and reuses existing board.
    let mut rt = Runtime::new((), |_: &(), _: &mut Cx<()>| crate::el(), (40.0, 40.0), Env::new(false, 1.0));
    assert!(!rt.core().has_memory_clipboard());
    seed_script_clipboard(rt.core_mut(), None, c1);
    assert!(rt.core().has_memory_clipboard());
    let board = rt.core().memory_clipboard().cloned().expect("attached clipboard");
    assert_eq!(board.read_format("application/x-doc"), Some(b"doc-utf8".to_vec()));
    assert_eq!(board.read_format("application/octet-stream"), Some(vec![1, 2, 255]));
    let seeded = board.content().expect("seeded content");
    assert!(seeded.html().is_some_and(|h| !h.contains("<script>")), "HTML must be sanitized: {:?}", seeded.html());

    let other = crate::clipboard::memory();
    seed_script_clipboard(rt.core_mut(), Some(&other), c0);
    assert_eq!(board.text().as_deref().map(String::as_str), Some("plain-copy"));
    assert!(other.content().is_none(), "must keep runtime's existing memory clipboard");
}

#[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
#[test]
fn cli_numeric_and_usize_flags_reject_invalid_values() {
    let parse = |argv: &[&str]| Args::try_parse_from(argv.iter().map(|s| (*s).to_owned()).collect());
    let (ok, _) = parse(&["--frames", "0", "--cols", "1", "--every", "1", "--cpu-boot-threads", "1"]).unwrap();
    assert_eq!((ok.frames, ok.cols, ok.every, ok.cpu_boot_threads), (Some(0), 1, 1, 1));
    assert!(parse(&["--fps", "abc"]).unwrap_err().message().contains("not a number"));
    assert!(parse(&["--fps", "0"]).unwrap_err().message().contains("--fps must be finite"));
    for ok_fps in ["0.0001", "100000"] {
        assert!(parse(&["--fps", ok_fps]).is_ok(), "--fps {ok_fps}");
    }
    for bad_fps in ["1e-308", "1e-30", "0.00005", "100001"] {
        assert!(parse(&["--fps", bad_fps]).is_err(), "--fps {bad_fps}");
    }
    for bad_f in ["NaN", "inf", "-inf", "Infinity"] {
        for flag in ["--fps", "--at", "--start", "--duration"] {
            assert!(parse(&[flag, bad_f]).is_err(), "{flag} {bad_f}");
        }
    }
    for bad_u in ["-1", "2.5", "NaN", "inf", "999999999999999999999999999999"] {
        assert!(parse(&["--frames", bad_u]).is_err(), "--frames {bad_u}");
    }
    for flag in ["--cols", "--every", "--cpu-boot-threads"] {
        for bad_u in ["0", "-1", "2.5", "NaN", "inf", "999999999999999999999999999999"] {
            assert!(parse(&[flag, bad_u]).is_err(), "{flag} {bad_u}");
        }
    }
    for bad in [&["--start", "-0.1"][..], &["--at", "-0.5"], &["--duration", "0"], &["--duration", "-2"]] {
        assert!(parse(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn timeline_validates_args_and_rejects_frame_overflow() {
    let bad_args = [
        Args { start: -1.0, ..Args::defaults() },
        Args { start: f64::NAN, ..Args::defaults() },
        Args { at: Some(-0.5), ..Args::defaults() },
        Args { at: Some(f64::INFINITY), ..Args::defaults() },
        Args { duration: Some(Length::Seconds(0.0)), ..Args::defaults() },
        Args { duration: Some(Length::Seconds(-1.0)), ..Args::defaults() },
        Args { duration: Some(Length::Seconds(1e12)), ..Args::defaults() },
        Args { fps: 0.0, ..Args::defaults() },
        Args { fps: 1e-320, ..Args::defaults() },
        Args { fps: 1e-308, ..Args::defaults() },
        Args { fps: 1e-30, ..Args::defaults() },
        Args { fps: 0.5e-4, ..Args::defaults() },
        Args { fps: 100_001.0, ..Args::defaults() },
        Args { at: Some(1e12), ..Args::defaults() },
        Args { start: 1e12, ..Args::defaults() },
        Args { max_duration: Some(1e12), ..Args::defaults() },
        Args { until_idle: Some(0.0), fps: 1e8, ..Args::defaults() },
        Args { frames: Some(usize::MAX), ..Args::defaults() },
        Args { frames: Some(usize::MAX), start: 1.0, ..Args::defaults() },
        Args { frames: Some(100_000_001), ..Args::defaults() },
        Args { start: 100_000_000.0, frames: Some(2), fps: 1.0, ..Args::defaults() },
        Args { tree: Some("t.json".into()), tree_at: vec![TreeTime::Seconds(1e12)], ..Args::defaults() },
        Args { tree: Some("t.json".into()), tree_at: vec![TreeTime::Seconds(-1.0)], ..Args::defaults() },
        Args { tree: Some("t.json".into()), tree_at: vec![TreeTime::Seconds(f64::NAN)], ..Args::defaults() },
    ];
    for args in bad_args {
        assert!(Timeline::of(&args, &[]).is_err(), "expected Err for {args:?}");
    }
    let zero = Timeline::of(&Args { frames: Some(0), ..Args::defaults() }, &[]).unwrap();
    assert_eq!(zero.frames, 0);
    let ok = Timeline::of(&Args { frames: Some(100), start: 1.0, fps: 10.0, ..Args::defaults() }, &[]).unwrap();
    assert_eq!((ok.start_frame, ok.frames, ok.last_frame), (10, 100, 109));
    assert!(Timeline::of(&Args { fps: 1e-4, ..Args::defaults() }, &[]).is_ok());
    assert!(Timeline::of(&Args { fps: 100_000.0, ..Args::defaults() }, &[]).is_ok());
}

#[test]
fn script_replays_pen_telemetry_and_coalesced_burst_without_view_rebuild() {
    use std::cell::Cell;
    use crate::{Drag, Phase, PointerKind};

    #[derive(Default)]
    struct State {
        views: Cell<usize>,
        samples: Vec<Drag>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        crate::el()
            .key("canvas")
            .size(200.0, 200.0)
            .on_drag(|s: &mut State, d, tx| {
                s.samples.push(*d);
                tx.live_only();
            })
    }

    let script = parse_script(json!([
        {
            "t": 0.0, "type": "down", "x": 20.0, "y": 30.0,
            "pointer": "pen", "pointer_id": 9,
            "pressure": 0.25, "tilt_x": 10.0, "tilt_y": -5.0,
            "twist": -45.0, "tangential_pressure": 0.5, "barrel": true
        },
        {
            "t": 0.01, "type": "move", "pointer": "pen", "pointer_id": 9,
            "tilt_x": 12.0, "tilt_y": -6.0, "twist": 90.0,
            "samples": [
                {"x": 24.0, "y": 32.0, "pressure": 0.4},
                {"x": 28.0, "y": 34.0, "pressure": 0.6, "dt": 0.002},
                {"x": 28.0, "y": 34.0, "pressure": 0.85, "dt": 0.004},
                {"x": 36.0, "y": 40.0, "pressure": 1.5, "twist": 405.0, "dt": 0.006}
            ]
        },
        {"t": 0.02, "type": "up", "x": 36.0, "y": 40.0, "pointer": "pen", "pointer_id": 9, "pressure": 0.0},
        {"t": 0.03, "type": "down", "x": 50.0, "y": 50.0, "pointer_id": 10, "pressure": 0.7, "eraser": true},
        {"t": 0.04, "type": "up", "x": 50.0, "y": 50.0, "pointer_id": 10, "pressure": 0.0, "eraser": true}
    ]));
    // down (move+down) + 4 burst samples + up + eraser down (move+down) + eraser up = 10.
    assert_eq!(script.len(), 10);
    assert!(script.iter().all(|e| e.kind.stamps_input_time()));
    assert!(matches!(script[0].public().event, ScriptEvent::Pointer { action: PointerAction::Move, .. }));
    assert!(matches!(script[1].public().event, ScriptEvent::Pointer { action: PointerAction::Down, .. }));

    // Plain mouse events keep emitting untagged `Kind` variants.
    let plain = parse_script(json!([{"t": 0.0, "type": "move", "x": 1.0, "y": 2.0}]));
    assert!(matches!(plain[0].kind, Kind::Move));

    // Invalid telemetry / samples payloads are rejected cleanly.
    assert!(try_parse_script(json!([{"type": "move", "x": 0, "y": 0, "pointer": "stylus"}])).is_err());
    assert!(try_parse_script(json!([{"type": "move", "x": 0, "y": 0, "pressure": "high"}])).is_err());
    assert!(try_parse_script(json!([{"type": "move", "x": 0, "y": 0, "eraser": 1}])).is_err());
    assert!(try_parse_script(json!([{"type": "move", "x": 0, "y": 0, "pointer_id": -1}])).is_err());
    assert!(try_parse_script(json!([{"type": "move", "x": 0, "y": 0, "samples": []}])).is_err());
    assert!(try_parse_script(json!([{"type": "move", "x": 0, "y": 0, "samples": [1]}])).is_err());
    assert!(crate::tooling::script::try_parse_script_bounded(
        json!([{"type": "move", "samples": [{"x": 1, "y": 1}, {"x": 2, "y": 2}, {"x": 3, "y": 3}]}]),
        Some(2),
        false,
    ).is_err());

    let mut rt = Runtime::new(State::default(), view, (200.0, 200.0), Env::new(false, 1.0));
    rt.frame(0.0);
    let views_after_init = rt.state.views.get();

    // Deliver the pen down + 4-sample burst within a single 16.6 ms display frame.
    let mut last_down = (0.0, 0.0);
    let mut drag_target = None;
    for ev in &script[..6] {
        let (core, mut app) = rt.split_mut();
        let at = crate::tooling::script_point(core, ev, last_down, &mut drag_target).unwrap();
        assert!(script_input_at(core, &mut app, &ev.kind, at, Some(ev.t)));
        if ev.kind.is_down() { last_down = at; }
    }
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.views.get(), views_after_init, "live_only pen burst must not rebuild view");

    let down = rt.state.samples[0];
    assert_eq!((down.phase, down.pointer_kind(), down.pointer_id(), down.touch()), (Phase::Down, PointerKind::Pen, 9, false));
    let dm = down.metrics().expect("down metrics");
    assert_eq!((dm.pressure, dm.tilt_x, dm.tilt_y, dm.twist, dm.tangential_pressure, dm.eraser, dm.barrel),
        (Some(0.25), 10.0, -5.0, 315.0, Some(0.5), false, true));

    let moves: Vec<_> = rt.state.samples.iter().filter(|d| d.phase == Phase::Move).collect();
    assert_eq!(moves.len(), 4, "all 4 coalesced burst samples must arrive in order");
    let pressures: Vec<_> = moves.iter().map(|d| d.metrics().and_then(|m| m.pressure)).collect();
    assert_eq!(pressures, vec![Some(0.4), Some(0.6), Some(0.85), Some(1.0)]);
    assert_eq!(moves[0].metrics().unwrap().tilt_x, 12.0);
    assert_eq!(moves[3].metrics().unwrap().twist, 45.0);

    // Finish the pen stroke and replay the eraser stroke.
    for ev in &script[6..] {
        let (core, mut app) = rt.split_mut();
        let at = crate::tooling::script_point(core, ev, last_down, &mut drag_target).unwrap();
        assert!(script_input_at(core, &mut app, &ev.kind, at, Some(ev.t)));
        if ev.kind.is_down() { last_down = at; }
    }
    rt.frame(1.0 / 60.0);
    let eraser_down = rt.state.samples.iter().find(|d| d.pointer_id() == 10 && d.phase == Phase::Down).expect("eraser down");
    assert_eq!(eraser_down.pointer_kind(), PointerKind::Pen);
    assert!(eraser_down.metrics().unwrap().eraser);
    assert_eq!(eraser_down.metrics().unwrap().pressure, Some(0.7));
}
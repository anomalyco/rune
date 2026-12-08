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
    let script = parse_script(serde_json::json!([{"focus":true}, {"t":0.1,"focus":false}, {"t":0.2,"focus":false}]));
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

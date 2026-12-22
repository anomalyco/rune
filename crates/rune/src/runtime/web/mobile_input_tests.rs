#[allow(unused_imports)]
use crate::runtime::web_ext::*;
use super::*;
use rune_json::json;

#[test]
fn enter_key_hint_variants_html_tokens_and_size_locks() {
    let cases = [
        (crate::EnterKeyHint::Enter, "enter"),
        (crate::EnterKeyHint::Done, "done"),
        (crate::EnterKeyHint::Go, "go"),
        (crate::EnterKeyHint::Next, "next"),
        (crate::EnterKeyHint::Previous, "previous"),
        (crate::EnterKeyHint::Search, "search"),
        (crate::EnterKeyHint::Send, "send"),
    ];
    let mut seen = HashSet::default();
    for (hint, html) in cases {
        assert_eq!(hint.as_html(), html);
        let copy: crate::EnterKeyHint = hint;
        assert_eq!(copy, hint);
        assert!(!format!("{hint:?}").is_empty());
        assert!(seen.insert(hint));
    }
    assert_eq!(seen.len(), 7);
    assert_eq!(
        crate::app::normalize_test_id_attribute("enterkeyhint"),
        None
    );
    assert_eq!(
        crate::app::normalize_test_id_attribute("EnterKeyHint"),
        None
    );
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160, "El must remain 160 bytes");
        assert!(std::mem::size_of::<Node>() <= 104,
            "Node must remain <= 104 bytes"
        );
    }
}

#[test]
fn enter_key_hint_syncs_to_web_mirror_and_detects_changes() {
    struct Form {
        plain: crate::TextEdit,
        composer: crate::TextEdit,
        search_default: crate::TextEdit,
        search_go: crate::TextEdit,
        pw: crate::TextEdit,
        dynamic_hint: Option<crate::EnterKeyHint>,
    }
    fn view(s: &Form, _: &mut Cx<Form>) -> El {
        let mut composer = crate::text_input(&s.composer, crate::tok::type_::BODY)
            .key("composer")
            .on_edit(|s: &mut Form| &mut s.composer);
        if let Some(hint) = s.dynamic_hint {
            composer = composer.enter_key_hint(hint);
        }
        crate::col()
            .child(
                crate::text_input(&s.plain, crate::tok::type_::BODY)
                    .key("plain")
                    .on_edit(|s: &mut Form| &mut s.plain),
            )
            .child(composer)
            .child(
                crate::text_input(&s.search_default, crate::tok::type_::BODY)
                    .key("search_default")
                    .single_line()
                    .input_mode(crate::InputMode::Search)
                    .on_edit(|s: &mut Form| &mut s.search_default),
            )
            .child(
                crate::text_input(&s.search_go, crate::tok::type_::BODY)
                    .key("search_go")
                    .single_line()
                    .input_mode(crate::InputMode::Search)
                    .enter_key_hint(crate::EnterKeyHint::Go)
                    .on_edit(|s: &mut Form| &mut s.search_go),
            )
            .child(
                crate::text_input(&s.pw, crate::tok::type_::BODY)
                    .key("pw")
                    .single_line()
                    .secure()
                    .enter_key_hint(crate::EnterKeyHint::Done)
                    .on_edit(|s: &mut Form| &mut s.pw),
            )
    }
    let mut rt = Runtime::new(
        Form {
            plain: crate::TextEdit::default(),
            composer: crate::TextEdit::default(),
            search_default: crate::TextEdit::default(),
            search_go: crate::TextEdit::default(),
            pw: crate::TextEdit::default().secure(),
            dynamic_hint: Some(crate::EnterKeyHint::Send),
        },
        view,
        (320.0, 200.0),
        Env::default(),
    );
    rt.frame(0.0);
    let path_of = |rt: &Runtime<Form>, k: &str| {
        rt.tree
            .walk_nodes()
            .map(|(_, n)| n)
            .find(|n| n.key.as_deref() == Some(k))
            .unwrap()
            .path
            .clone()
    };
    let mut mirror = Mirror::default();

    // Plain default: enter_key_hint is None.
    rt.set_focus(Some(path_of(&rt, "plain").to_string()), true);
    rt.frame(0.0);
    assert!(rt.web_context(&mut mirror));
    assert_eq!(mirror.enter_key_hint, None);
    assert!(!rt.web_context(&mut mirror));

    // Composer with EnterKeyHint::Send, then dynamically updated across all 7 variants.
    let composer_path = path_of(&rt, "composer").to_string();
    rt.set_focus(Some(composer_path.clone()), true);
    rt.frame(0.0);
    assert!(rt.web_context(&mut mirror));
    assert_eq!(mirror.enter_key_hint, Some(crate::EnterKeyHint::Send));
    assert!(!rt.web_context(&mut mirror));

    for hint in [
        crate::EnterKeyHint::Enter,
        crate::EnterKeyHint::Done,
        crate::EnterKeyHint::Go,
        crate::EnterKeyHint::Next,
        crate::EnterKeyHint::Previous,
        crate::EnterKeyHint::Search,
        crate::EnterKeyHint::Send,
    ] {
        rt.update(|s, _| s.dynamic_hint = Some(hint));
        rt.frame(0.0);
        assert!(
            rt.web_context(&mut mirror),
            "changing enter_key_hint to {hint:?} must resync mirror"
        );
        assert_eq!(mirror.enter_key_hint, Some(hint));
        assert!(!rt.web_context(&mut mirror));
    }

    // Live edit fast path keeps enter_key_hint intact.
    let edit_ev = json!({
        "kind": "edit", "key": composer_path.as_str(), "base": 0, "expected": "",
        "start": 0, "end": 0, "text": "hi", "anchor": 2, "focus": 2
    });
    rt.web_edit(&edit_ev, &mut mirror);
    assert_eq!(rt.web_edit_context(&mut mirror), Some(true));
    assert_eq!(mirror.enter_key_hint, Some(crate::EnterKeyHint::Send));

    // InputMode::Search without explicit hint keeps enter_key_hint == None (JS defaults to "search").
    rt.set_focus(Some(path_of(&rt, "search_default").to_string()), true);
    rt.frame(0.0);
    assert!(rt.web_context(&mut mirror));
    assert_eq!(mirror.input_mode, crate::InputMode::Search);
    assert_eq!(mirror.enter_key_hint, None);

    // InputMode::Search with explicit EnterKeyHint::Go carries Some(Go).
    rt.set_focus(Some(path_of(&rt, "search_go").to_string()), true);
    rt.frame(0.0);
    assert!(rt.web_context(&mut mirror));
    assert_eq!(mirror.input_mode, crate::InputMode::Search);
    assert_eq!(mirror.enter_key_hint, Some(crate::EnterKeyHint::Go));

    // Secure field preserves explicit EnterKeyHint::Done and clears on blur.
    rt.set_focus(Some(path_of(&rt, "pw").to_string()), true);
    rt.frame(0.0);
    assert!(rt.web_context(&mut mirror));
    assert!(mirror.secure);
    assert_eq!(mirror.enter_key_hint, Some(crate::EnterKeyHint::Done));

    rt.set_focus(None, false);
    rt.frame(0.0);
    assert!(rt.web_context(&mut mirror));
    assert_eq!(mirror.enter_key_hint, None);
}

#[test]
fn web_edit_handles_optimistic_burst_and_preserves_clamped_caret() {
    fn view(edit: &crate::TextEdit, _: &mut Cx<crate::TextEdit>) -> El {
        crate::text_input(edit, crate::tok::type_::BODY)
            .key("input")
            .on_edit(|s: &mut crate::TextEdit| s)
    }
    let mut rt = Runtime::new(
        crate::TextEdit::new("teh"),
        view,
        (300.0, 100.0),
        Env::default(),
    );
    rt.frame(0.0);
    let key = rt
        .tree
        .walk_nodes()
        .map(|(_, n)| n)
        .find(|n| n.key.as_deref() == Some("input"))
        .unwrap()
        .path
        .clone();
    rt.set_focus(Some(key.to_string()), true);
    rt.frame(0.0);
    let mut mirror = Mirror::default();
    assert!(rt.web_context(&mut mirror));

    // Three back-to-back optimistic edits arriving before any sync() apply cleanly in sequence.
    for ev in [
        json!({"kind":"edit", "key":key.as_str(), "base":0, "expected":"teh", "start":1, "end":3, "text":"he", "anchor":3, "focus":3}),
        json!({"kind":"edit", "key":key.as_str(), "base":0, "expected":"the", "start":3, "end":3, "text":" ", "anchor":4, "focus":4}),
        json!({"kind":"edit", "key":key.as_str(), "base":0, "expected":"the ", "start":4, "end":4, "text":"quick", "anchor":9, "focus":9}),
    ] {
        rt.web_edit(&ev, &mut mirror);
    }
    assert_eq!(rt.state.text, "the quick");
    assert_eq!((rt.state.anchor, rt.state.focus), (9, 9));
    assert_eq!(rt.web_edit_context(&mut mirror), Some(true));
    assert_eq!(
        (mirror.text.as_str(), mirror.anchor, mirror.focus),
        ("the quick", 9, 9)
    );
    rt.frame(0.0);
    assert!(!rt.web_context(&mut mirror));

    // Clamped max_len field keeps insert_user's exact caret and resyncs mirror back to Rust truth.
    fn capped_view(edit: &crate::TextEdit, _: &mut Cx<crate::TextEdit>) -> El {
        crate::text_input(edit, crate::tok::type_::BODY)
            .key("capped")
            .max_len(5)
            .on_edit(|s: &mut crate::TextEdit| s)
    }
    let mut rt = Runtime::new(
        crate::TextEdit::new("abcde"),
        capped_view,
        (300.0, 100.0),
        Env::default(),
    );
    rt.frame(0.0);
    let cap_key = rt
        .tree
        .walk_nodes()
        .map(|(_, n)| n)
        .find(|n| n.key.as_deref() == Some("capped"))
        .unwrap()
        .path
        .clone();
    rt.set_focus(Some(cap_key.to_string()), true);
    rt.frame(0.0);
    let mut cap_mirror = Mirror::default();
    assert!(rt.web_context(&mut cap_mirror));

    // Attempting to insert "XY" at offset 2 into full 5-char field must keep text AND caret at 2.
    let clamped = json!({
        "kind": "edit", "key": cap_key.as_str(), "base": 0, "expected": "abcde",
        "start": 2, "end": 2, "text": "XY", "anchor": 4, "focus": 4
    });
    rt.web_edit(&clamped, &mut cap_mirror);
    assert_eq!(rt.state.text, "abcde");
    assert_eq!(
        (rt.state.anchor, rt.state.focus),
        (2, 2),
        "rejected max_len edit must not jump caret forward to unclamped browser offset"
    );
    // Subsequent stale optimistic edit against "abXYcde" is safely rejected.
    let stale = json!({
        "kind": "edit", "key": cap_key.as_str(), "base": 0, "expected": "abXYcde",
        "start": 4, "end": 4, "text": "Z", "anchor": 5, "focus": 5
    });
    rt.web_edit(&stale, &mut cap_mirror);
    assert_eq!(rt.state.text, "abcde");
    rt.frame(0.0);
    assert!(
        rt.web_context(&mut cap_mirror),
        "stale mirror must resync after clamped edit"
    );
    assert_eq!(
        (
            cap_mirror.text.as_str(),
            cap_mirror.anchor,
            cap_mirror.focus
        ),
        ("abcde", 2, 2)
    );
}

#[test]
fn web_edit_preserves_selection_on_equal_utf8_byte_rejected_replacement() {
    fn view(edit: &crate::TextEdit, _: &mut Cx<crate::TextEdit>) -> El {
        crate::text_input(edit, crate::tok::type_::BODY)
            .key("capped")
            .max_len(2)
            .on_edit(|s: &mut crate::TextEdit| s)
    }
    // "界x" is 2 scalar values (4 UTF-8 bytes); replacing 3-byte "界" with 3-byte "e\u{0301}"
    // (2 scalar values in 1 grapheme) is rejected by max_len(2) while keeping the same byte length.
    let mut rt = Runtime::new(
        crate::TextEdit::new("界x"),
        view,
        (300.0, 100.0),
        Env::default(),
    );
    rt.frame(0.0);
    let key = rt
        .tree
        .walk_nodes()
        .map(|(_, n)| n)
        .find(|n| n.key.as_deref() == Some("capped"))
        .unwrap()
        .path
        .clone();
    rt.set_focus(Some(key.to_string()), true);
    rt.frame(0.0);
    let mut mirror = Mirror::default();
    assert!(rt.web_context(&mut mirror));

    let rejected = json!({
        "kind": "edit", "key": key.as_str(), "base": 0, "expected": "界x",
        "start": 0, "end": 1, "text": "e\u{0301}", "anchor": 2, "focus": 2
    });
    rt.web_edit(&rejected, &mut mirror);
    assert_eq!(rt.state.text, "界x");
    assert_eq!(
        (rt.state.anchor, rt.state.focus),
        (0, 3),
        "equal-UTF-8-byte rejected replacement must preserve selection rather than adopting unclamped caret"
    );
    rt.frame(0.0);
    assert!(rt.web_context(&mut mirror));
    assert_eq!(
        (mirror.text.as_str(), mirror.anchor, mirror.focus),
        ("界x", 0, 1)
    );
}

#[test]
fn web_key_drives_undo_and_redo_for_ios_and_non_mac_history_chords() {
    fn view(edit: &crate::TextEdit, _: &mut Cx<crate::TextEdit>) -> El {
        crate::text_input(edit, crate::tok::type_::BODY)
            .key("input")
            .on_edit(|s: &mut crate::TextEdit| s)
    }
    let mut rt = Runtime::new(
        crate::TextEdit::new("start"),
        view,
        (300.0, 100.0),
        Env::default(),
    );
    rt.frame(0.0);
    let key = rt
        .tree
        .walk_nodes()
        .map(|(_, n)| n)
        .find(|n| n.key.as_deref() == Some("input"))
        .unwrap()
        .path
        .clone();
    rt.set_focus(Some(key.to_string()), true);
    rt.frame(0.0);
    let mut mirror = Mirror::default();
    let edit_ev = json!({
        "kind": "edit", "key": key.as_str(), "base": 0, "expected": "start",
        "start": 5, "end": 5, "text": " more", "anchor": 10, "focus": 10
    });
    rt.web_edit(&edit_ev, &mut mirror);
    rt.frame(0.0);
    assert_eq!(rt.state.text, "start more");

    // Live Runtime::web_key evaluates KeyEvent::edit_command() against the host KeyPlatform.
    let mac = cfg!(target_os = "macos");
    rt.web_key(&json!({"kind":"key", "key":"z", "code":"KeyZ", "shift":false, "ctrl":!mac, "alt":false, "meta":mac, "repeat":false}));
    rt.frame(0.0);
    assert_eq!(rt.state.text, "start");

    rt.web_key(&json!({"kind":"key", "key":"z", "code":"KeyZ", "shift":true, "ctrl":!mac, "alt":false, "meta":mac, "repeat":false}));
    rt.frame(0.0);
    assert_eq!(rt.state.text, "start more");

    // Verify bridge.js's emitted Undo/Redo chords resolve cleanly on all three KeyPlatforms.
    // On native test builds, `held(mods, platform)` folds `Mods::cmd` into the host build's own
    // primary key (Super on macOS, Ctrl elsewhere) whereas on wasm32 it reads `(ctrl, logo)`
    // directly; mirror `window::keys_tests::check_chords` by clearing `cmd` for cross-platform
    // evaluation while asserting raw `web_mods` sets `cmd: true` and matches on the host platform.
    for (platform, ctrl, meta) in [
        (crate::KeyPlatform::Mac, false, true),
        (crate::KeyPlatform::Linux, true, false),
        (crate::KeyPlatform::Windows, true, false),
    ] {
        for shift in [false, true] {
            let raw_matching = crate::input::key_table::web_mods(shift, ctrl, false, meta);
            assert!(raw_matching.cmd);
            let matching = crate::KeyEvent {
                key: crate::Key::Command('z'),
                mods: crate::Mods { cmd: false, ..raw_matching },
            };
            assert_eq!(matching.edit_command_on(platform), Some('z'));
            assert_eq!(matching.mods.shift, shift);

            let raw_mismatched = crate::input::key_table::web_mods(shift, !ctrl, false, !meta);
            assert!(raw_mismatched.cmd);
            let mismatched = crate::KeyEvent {
                key: crate::Key::Command('z'),
                mods: crate::Mods { cmd: false, ..raw_mismatched },
            };
            assert_eq!(mismatched.edit_command_on(platform), None);

            if platform == crate::KeyPlatform::current() {
                let host_matching = crate::KeyEvent {
                    key: crate::Key::Command('z'),
                    mods: raw_matching,
                };
                assert_eq!(host_matching.edit_command_on(platform), Some('z'));
                let host_mismatched = crate::KeyEvent {
                    key: crate::Key::Command('z'),
                    mods: raw_mismatched,
                };
                assert_eq!(host_mismatched.edit_command_on(platform), None);
            }
        }
    }
}

#[test]
fn autocapitalize_and_autocorrect_tokens_and_web_mirror_sync() {
    let cases = [
        (crate::Autocapitalize::None, "none"),
        (crate::Autocapitalize::Words, "words"),
        (crate::Autocapitalize::Sentences, "sentences"),
        (crate::Autocapitalize::Characters, "characters"),
    ];
    let mut seen = HashSet::default();
    for (mode, html) in cases {
        assert_eq!(mode.as_html(), html);
        let copy: crate::Autocapitalize = mode;
        assert_eq!(copy, mode);
        assert!(!format!("{mode:?}").is_empty());
        assert!(seen.insert(mode));
    }
    assert_eq!(seen.len(), 4);
    assert_eq!(crate::app::normalize_test_id_attribute("autocapitalize"), None);
    assert_eq!(crate::app::normalize_test_id_attribute("autocorrect"), None);

    struct Form {
        field: crate::TextEdit,
        cap: Option<crate::Autocapitalize>,
        corr: Option<bool>,
    }
    fn view(s: &Form, _: &mut Cx<Form>) -> El {
        let mut f = crate::text_input(&s.field, crate::tok::type_::BODY)
            .key("field")
            .on_edit(|st: &mut Form| &mut st.field);
        if let Some(cap) = s.cap {
            f = f.autocapitalize(cap);
        }
        if let Some(corr) = s.corr {
            f = f.autocorrect(corr);
        }
        crate::col().child(f)
    }

    let mut rt = Runtime::new(
        Form { field: crate::TextEdit::default(), cap: None, corr: None },
        view,
        (320.0, 200.0),
        Env::default(),
    );
    rt.frame(0.0);
    let path = rt
        .tree
        .walk_nodes()
        .map(|(_, n)| n)
        .find(|n| n.key.as_deref() == Some("field"))
        .unwrap()
        .path
        .to_string();
    let mut mirror = Mirror::default();

    rt.set_focus(Some(path.clone()), true);
    rt.frame(0.0);
    assert!(rt.web_context(&mut mirror));
    assert_eq!(mirror.autocapitalize, None);
    assert_eq!(mirror.autocorrect, None);
    assert!(!rt.web_context(&mut mirror));

    for (cap, corr) in [
        (Some(crate::Autocapitalize::None), None),
        (Some(crate::Autocapitalize::Words), Some(false)),
        (Some(crate::Autocapitalize::Characters), Some(true)),
        (Some(crate::Autocapitalize::Sentences), Some(false)),
    ] {
        rt.update(|s, _| {
            s.cap = cap;
            s.corr = corr;
        });
        rt.frame(0.0);
        assert!(rt.web_context(&mut mirror));
        assert_eq!(mirror.autocapitalize, cap);
        assert_eq!(mirror.autocorrect, corr);
        assert!(!rt.web_context(&mut mirror));
    }

    let edit_ev = json!({
        "kind": "edit", "key": path.as_str(), "base": 0, "expected": "",
        "start": 0, "end": 0, "text": "ok", "anchor": 2, "focus": 2
    });
    rt.web_edit(&edit_ev, &mut mirror);
    assert_eq!(rt.web_edit_context(&mut mirror), Some(true));
    assert_eq!(mirror.autocapitalize, Some(crate::Autocapitalize::Sentences));
    assert_eq!(mirror.autocorrect, Some(false));

    rt.set_focus(None, false);
    rt.frame(0.0);
    assert!(rt.web_context(&mut mirror));
    assert_eq!(mirror.autocapitalize, None);
    assert_eq!(mirror.autocorrect, None);
}

#[test]
fn web_edit_rejects_stale_prefix_at_end_and_recovers_after_empty_preedit() {
    fn view(edit: &crate::TextEdit, _: &mut Cx<crate::TextEdit>) -> El {
        crate::text_input(edit, crate::tok::type_::BODY).key("input").on_edit(|s: &mut crate::TextEdit| s)
    }
    let mut rt = Runtime::new(crate::TextEdit::new(""), view, (300.0, 100.0), Env::default());
    rt.frame(0.0);
    let key = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("input")).unwrap().path.clone();
    rt.set_focus(Some(key.to_string()), true);
    rt.frame(0.0);
    let mut mirror = Mirror::default();
    assert!(rt.web_context(&mut mirror));

    // Commit "Anyt"; mirror tracks at_end == true so stale prefix edits cannot insert before it.
    let commit = json!({"kind": "edit", "key": key.as_str(), "base": 0, "expected": "", "start": 0, "end": 0, "text": "Anyt", "anchor": 4, "focus": 4});
    rt.web_edit(&commit, &mut mirror);
    assert_eq!(rt.state.text, "Anyt");
    assert_eq!(rt.web_edit_context(&mut mirror), Some(true));
    assert!(!mirror.stale);
    rt.frame(0.0);

    for stale in [
        commit.clone(),
        json!({"kind": "edit", "key": key.as_str(), "base": 0, "expected": "An", "start": 2, "end": 2, "text": "x", "anchor": 3, "focus": 3}),
        json!({"kind": "selection", "key": key.as_str(), "base": 0, "expected": "", "anchor": 0, "focus": 0}),
    ] {
        rt.web_edit(&stale, &mut mirror);
        assert_eq!(rt.state.text, "Anyt");
        assert_eq!((rt.state.anchor, rt.state.focus), (4, 4));
        assert!(mirror.stale, "rejected stale prefix must invalidate mirror for resync");
        assert_eq!(rt.web_edit_context(&mut mirror), Some(true));
        assert_eq!(mirror.text, "Anyt");
    }

    // Explicit at_end: true also rejects a strict prefix even on an unsynced Mirror::default().
    let mut fresh = Mirror::default();
    rt.web_edit(&json!({"kind": "edit", "key": key.as_str(), "base": 0, "expected": "Any", "at_end": true, "start": 3, "end": 3, "text": "!", "anchor": 4, "focus": 4}), &mut fresh);
    assert_eq!(rt.state.text, "Anyt");

    // Empty preedit on active composition followed by a newer replacement clears the soft reset.
    rt.update(|s, _| s.replace_text(""));
    rt.frame(0.0);
    assert!(rt.web_context(&mut mirror));
    rt.web_edit(&json!({"kind": "preedit", "key": key.as_str(), "base": 0, "expected": "", "start": 0, "end": 0, "text": "Anyt", "anchor": 4, "focus": 4}), &mut mirror);
    rt.web_edit(&json!({"kind": "preedit", "key": key.as_str(), "base": 0, "expected": "", "start": 0, "end": 0, "text": "", "anchor": 0, "focus": 0}), &mut mirror);
    assert!(rt.core().edit.ime_reset);
    rt.web_edit(&json!({"kind": "preedit", "key": key.as_str(), "base": 0, "expected": "", "start": 0, "end": 0, "text": "Anything ", "anchor": 9, "focus": 9}), &mut mirror);
    assert!(!rt.core().edit.ime_reset);
    rt.web_edit(&json!({"kind": "edit", "key": key.as_str(), "base": 0, "expected": "", "start": 0, "end": 0, "text": "Anything ", "anchor": 9, "focus": 9}), &mut mirror);
    assert_eq!(rt.state.text, "Anything ");
}

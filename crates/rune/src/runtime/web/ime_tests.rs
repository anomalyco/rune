use super::*;
use crate::input::host_events::WebActivate;
use serde_json::json;

#[test]
fn classify_web_ime_target_covers_all_focus_and_ime_combinations() {
    // Editable text_input always wins (plain or secure, with or without an El::ime_cursor).
    assert_eq!(classify_web_ime_target(true, true, true, false), WebImeTarget::Field);
    assert_eq!(classify_web_ime_target(true, true, false, true), WebImeTarget::Field);
    assert_eq!(classify_web_ime_target(true, true, true, true), WebImeTarget::Field);

    // Focused non-editable text_input (read-only, disabled, or unbound) blocks app IME even if
    // an El::ime_cursor exists elsewhere in the tree.
    assert_eq!(classify_web_ime_target(true, false, false, false), WebImeTarget::None);
    assert_eq!(classify_web_ime_target(true, false, true, false), WebImeTarget::None);
    assert_eq!(classify_web_ime_target(true, false, true, true), WebImeTarget::None);

    // Without a focused text_input, a drawn El::ime_cursor (ime_area) activates AppCursor unless
    // secure focus is somehow set.
    assert_eq!(classify_web_ime_target(false, false, true, false), WebImeTarget::AppCursor);
    assert_eq!(classify_web_ime_target(false, false, true, true), WebImeTarget::None);
    assert_eq!(classify_web_ime_target(false, false, false, false), WebImeTarget::None);
}

#[test]
fn parse_web_ime_event_converts_utf16_offsets_and_handles_edge_cases() {
    assert_eq!(parse_web_ime_event(&json!({ "phase": "enabled" })), Some(Ime::Enabled));
    assert_eq!(parse_web_ime_event(&json!({ "phase": "disabled" })), Some(Ime::Disabled));
    assert_eq!(parse_web_ime_event(&json!({ "phase": "unknown" })), None);
    assert_eq!(parse_web_ime_event(&json!({})), None);

    // Empty preedit clears composition with None cursor range.
    assert_eq!(
        parse_web_ime_event(&json!({ "phase": "preedit", "text": "" })),
        Some(Ime::Preedit(String::new(), None, Vec::new())),
    );
    // CJK preedit with explicit UTF-16 clause range -> UTF-8 byte offsets.
    assert_eq!(
        parse_web_ime_event(&json!({ "phase": "preedit", "text": "日本", "start": 0, "end": 1 })),
        Some(Ime::Preedit("日本".into(), Some((0, 3)), Vec::new())),
    );
    // Backward selection normalizes to (min, max).
    assert_eq!(
        parse_web_ime_event(&json!({ "phase": "preedit", "text": "日本", "start": 2, "end": 1 })),
        Some(Ime::Preedit("日本".into(), Some((3, 6)), Vec::new())),
    );
    // Astral emoji (2 UTF-16 units = 4 UTF-8 bytes).
    assert_eq!(
        parse_web_ime_event(&json!({ "phase": "preedit", "text": "a😀b", "start": 1, "end": 3 })),
        Some(Ime::Preedit("a😀b".into(), Some((1, 5)), Vec::new())),
    );
    // Mid-surrogate or out-of-range UTF-16 offset falls back cleanly to end of text.
    assert_eq!(
        parse_web_ime_event(&json!({ "phase": "preedit", "text": "a😀b", "start": 2, "end": 3 })),
        Some(Ime::Preedit("a😀b".into(), Some((6, 6)), Vec::new())),
    );
    assert_eq!(
        parse_web_ime_event(&json!({ "phase": "preedit", "text": "ab", "start": 0, "end": 99 })),
        Some(Ime::Preedit("ab".into(), Some((2, 2)), Vec::new())),
    );
    // Omitted range places caret at end of non-empty preedit.
    assert_eq!(
        parse_web_ime_event(&json!({ "phase": "preedit", "text": "か" })),
        Some(Ime::Preedit("か".into(), Some((3, 3)), Vec::new())),
    );
    // Empty commit is ignored; non-empty multi-codepoint commit passes through.
    assert_eq!(parse_web_ime_event(&json!({ "phase": "commit", "text": "" })), None);
    assert_eq!(
        parse_web_ime_event(&json!({ "phase": "commit", "text": "👨‍👩‍👧‍👦" })),
        Some(Ime::Commit("👨‍👩‍👧‍👦".into())),
    );
}

#[test]
fn should_accept_web_ime_gates_stale_events_while_finishing_open_composition() {
    let pre = Ime::Preedit("か".into(), Some((0, 3)), Vec::new());
    let clear = Ime::Preedit(String::new(), None, Vec::new());
    let commit = Ime::Commit("家".into());

    // AppCursor active: accepts enabled, disabled, preedit (empty/non-empty), commit; rejects Select.
    assert!(should_accept_web_ime(&Ime::Enabled, WebImeTarget::AppCursor, false));
    assert!(should_accept_web_ime(&Ime::Disabled, WebImeTarget::AppCursor, false));
    assert!(should_accept_web_ime(&pre, WebImeTarget::AppCursor, false));
    assert!(should_accept_web_ime(&clear, WebImeTarget::AppCursor, false));
    assert!(should_accept_web_ime(&commit, WebImeTarget::AppCursor, false));
    assert!(!should_accept_web_ime(&Ime::Select(0..1), WebImeTarget::AppCursor, false));

    // Built-in Field or None without open app composition: drops Enabled, preedit, and commit.
    for target in [WebImeTarget::Field, WebImeTarget::None] {
        assert!(!should_accept_web_ime(&Ime::Enabled, target, false));
        assert!(should_accept_web_ime(&Ime::Disabled, target, false));
        assert!(!should_accept_web_ime(&pre, target, false));
        assert!(!should_accept_web_ime(&clear, target, false));
        assert!(!should_accept_web_ime(&commit, target, false));
    }

    // Built-in Field or None WITH open app composition: allows closing clear/commit/disabled only.
    for target in [WebImeTarget::Field, WebImeTarget::None] {
        assert!(!should_accept_web_ime(&Ime::Enabled, target, true));
        assert!(!should_accept_web_ime(&pre, target, true));
        assert!(should_accept_web_ime(&clear, target, true));
        assert!(should_accept_web_ime(&commit, target, true));
        assert!(should_accept_web_ime(&Ime::Disabled, target, true));
    }
}

#[derive(Default)]
struct AppImeState {
    caret: bool,
    read_only: bool,
    aria_disabled: bool,
    field: crate::TextEdit,
    log: Vec<String>,
}

fn app_ime_view(s: &AppImeState, _: &mut Cx<AppImeState>) -> El {
    let mut input = crate::text_input(&s.field, crate::TextStyle::new(14.0, 400.0))
        .key("field")
        .size(200.0, 28.0)
        .on_edit(|st: &mut AppImeState| &mut st.field);
    if s.read_only {
        input = input.read_only(true);
    }
    if s.aria_disabled {
        input = input.aria_disabled(true);
    }
    crate::col().size(320.0, 200.0).children([
        input,
        crate::text("App-drawn editor document")
            .key("doc")
            .size(300.0, 60.0)
            .selectable(true)
            .caret_browsing(true),
        crate::el()
            .key("layer")
            .size(300.0, 40.0)
            .children(
                s.caret.then(|| {
                    crate::el()
                        .key("caret")
                        .absolute(42.0, 12.0)
                        .size(2.0, 18.0)
                        .ime_cursor()
                }),
            ),
    ])
}

#[test]
fn web_context_and_web_ime_route_app_drawn_editor_without_breaking_text_input() {
    let mut rt = Runtime::new(
        AppImeState { caret: false, ..Default::default() },
        app_ime_view,
        (320.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.hooks.on_ime = Some(|s, ev, _| {
        s.log.push(format!("{ev:?}"));
        true
    });
    rt.on_key = Some(|s, ev, _| {
        s.log.push(format!("key:{:?}", ev.key));
        true
    });
    rt.frame(0.0);

    let field_path = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("field")).unwrap().path.clone();
    let doc_path = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("doc")).unwrap().path.clone();
    let mut mirror = Mirror::default();

    // Plain caret_browsing(true) text WITHOUT El::ime_cursor keeps the hidden proxy parked.
    rt.set_focus(Some(doc_path.to_string()), true);
    rt.frame(0.0);
    assert!(!rt.core().web_has_app_ime());
    assert!(!rt.core().web_has_editable_focus());
    assert!(!should_activate_web(WebActivate::IfFieldFocused, rt.core()));
    assert!(!rt.web_context(&mut mirror));
    assert!(!mirror.app_ime && mirror.key.is_empty());
    assert!(!rt.web_ime(&json!({ "kind": "ime", "phase": "commit", "text": "drop" })));

    // Drawing El::ime_cursor activates app_ime mode on Mirror and enables IfFieldFocused activation.
    rt.update(|s, _| s.caret = true);
    rt.frame(0.0);
    assert!(rt.core().web_has_app_ime());
    assert!(!rt.core().web_has_editable_focus());
    assert!(rt.core().web_has_text_proxy_focus());
    assert!(should_activate_web(WebActivate::IfFieldFocused, rt.core()));
    assert!(rt.ime_area.is_some());
    assert!(rt.web_context(&mut mirror));
    assert!(mirror.app_ime && mirror.key.is_empty());
    assert!(!rt.web_context(&mut mirror), "unchanged app_ime frame must skip DOM sync");

    // Plain hardware key stays Key::Text via web_key without forcing redundant activate().
    assert!(!rt.web_key(&json!({ "kind": "key", "key": "a", "code": "KeyA" })));
    rt.frame(0.0);

    // Composition preedit + UTF-16 clause range + commit reach App::on_ime.
    assert!(rt.web_ime(&json!({ "kind": "ime", "phase": "enabled" })));
    assert!(rt.web_ime(&json!({ "kind": "ime", "phase": "preedit", "text": "日本", "start": 0, "end": 1 })));
    rt.frame(0.0);
    assert!(rt.web_ime(&json!({ "kind": "ime", "phase": "commit", "text": "日本" })));
    rt.frame(0.0);
    assert_eq!(
        rt.state.log,
        [
            "key:Text(\"a\")",
            "Enabled",
            "Preedit(\"日本\", Some((0, 3)), [])",
            "Commit(\"日本\")",
        ]
    );

    // Tab still requests activate() while app_ime is active.
    assert!(rt.web_key(&json!({ "kind": "key", "key": "Tab", "code": "Tab" })));
    rt.frame(0.0);
    rt.set_focus(Some(doc_path.to_string()), true);
    rt.frame(0.0);

    // Mid-composition switch to built-in text_input finishes app composition in App::on_ime
    // without leaking into the field, and hands Mirror over to field_path.
    rt.state.log.clear();
    assert!(rt.web_ime(&json!({ "kind": "ime", "phase": "preedit", "text": "か", "start": 1, "end": 1 })));
    rt.frame(0.0);
    rt.set_focus(Some(field_path.to_string()), true);
    rt.frame(0.0);
    assert!(rt.web_context(&mut mirror));
    assert_eq!(mirror.key, field_path);
    assert!(!mirror.app_ime);
    assert!(rt.web_ime(&json!({ "kind": "ime", "phase": "disabled" })));
    rt.frame(0.0);
    assert_eq!(
        rt.state.log,
        [
            "Preedit(\"か\", Some((3, 3)), [])",
            "Preedit(\"\", None, [])",
            "Disabled",
        ]
    );
    assert!(rt.state.field.text.is_empty());

    // Subsequent stale app-IME commit while text_input is focused is rejected.
    assert!(!rt.web_ime(&json!({ "kind": "ime", "phase": "commit", "text": "stale" })));

    // Read-only or disabled focused text_input suppresses app_ime even while El::ime_cursor is drawn.
    rt.update(|s, _| s.read_only = true);
    rt.frame(0.0);
    assert!(rt.web_context(&mut mirror));
    assert!(mirror.key.is_empty() && !mirror.app_ime);

    rt.update(|s, _| { s.read_only = false; s.aria_disabled = true; });
    rt.frame(0.0);
    assert!(!rt.core().web_has_app_ime());
    assert!(!rt.core().web_has_editable_focus());

    // Secure focused text_input takes Field mode (never AppCursor).
    rt.update(|s, _| {
        s.aria_disabled = false;
        s.field.set_secure(true);
    });
    rt.frame(0.0);
    assert_eq!(rt.core().web_ime_target(), WebImeTarget::Field);
    assert!(rt.web_context(&mut mirror));
    assert_eq!(mirror.key, field_path);
    assert!(mirror.secure && !mirror.app_ime);

    // Removing focus from text_input returns to AppCursor; hiding El::ime_cursor parks proxy.
    rt.set_focus(None, false);
    rt.frame(0.0);
    assert!(rt.web_context(&mut mirror));
    assert!(mirror.key.is_empty() && mirror.app_ime);

    rt.update(|s, _| s.caret = false);
    rt.frame(0.0);
    assert!(rt.web_context(&mut mirror));
    assert!(mirror.key.is_empty() && !mirror.app_ime);
}
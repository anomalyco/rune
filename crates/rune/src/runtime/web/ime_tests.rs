#[allow(unused_imports)]
use crate::runtime::web_ext::*;
use super::*;
use crate::input::host_events::WebActivate;
use rune_json::json;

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

    let field_path = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("field")).unwrap().path.clone();
    let doc_path = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("doc")).unwrap().path.clone();
    let mut mirror = Mirror::default();

    // Plain caret_browsing(true) text WITHOUT El::ime_cursor keeps the hidden proxy parked.
    rt.set_focus(Some(doc_path.to_string()), true);
    rt.frame(0.0);
    assert!(!rt.core().web_has_app_ime());
    assert!(!rt.core().web_has_editable_focus());
    assert!(!should_activate_web(WebActivate::IfFieldFocused, rt.core()));
    assert!(!rt.web_context(&mut mirror));
    assert!(!mirror.app_ime && mirror.key.is_empty());
    assert!(!rt.web_ime(&json!({ "kind": "ime", "phase": "commit", "text": "drop" }), &mut mirror));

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
    assert!(rt.web_ime(&json!({ "kind": "ime", "phase": "enabled" }), &mut mirror));
    assert!(rt.web_ime(&json!({ "kind": "ime", "phase": "preedit", "text": "日本", "start": 0, "end": 1 }), &mut mirror));
    rt.frame(0.0);
    assert!(rt.web_ime(&json!({ "kind": "ime", "phase": "commit", "text": "日本" }), &mut mirror));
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
    assert!(rt.web_ime(&json!({ "kind": "ime", "phase": "preedit", "text": "か", "start": 1, "end": 1 }), &mut mirror));
    rt.frame(0.0);
    rt.set_focus(Some(field_path.to_string()), true);
    rt.frame(0.0);
    assert!(rt.web_context(&mut mirror));
    assert_eq!(mirror.key, field_path);
    assert!(!mirror.app_ime);
    assert!(rt.web_ime(&json!({ "kind": "ime", "phase": "disabled" }), &mut mirror));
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
    assert!(!rt.web_ime(&json!({ "kind": "ime", "phase": "commit", "text": "stale" }), &mut mirror));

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
#[derive(Default)]
struct SimBridge {
    mirror: Mirror,
    key: String,
    app_ime: bool,
    value: String,
    dom: String,
    composing: bool,
    cancels: usize,
    syncs: usize,
}

impl SimBridge {
    fn cancel_ime(&mut self) {
        self.composing = false;
        self.cancels += 1;
        if self.app_ime && self.key.is_empty() {
            self.dom.clear();
        }
    }

    fn sync(&mut self) {
        self.syncs += 1;
        let want_app_ime = self.mirror.key.is_empty() && self.mirror.app_ime;
        if self.composing
            && ((!self.mirror.key.is_empty() && self.mirror.key == self.key)
                || (want_app_ime && self.app_ime))
        {
            return;
        }
        self.composing = false;
        self.key.clone_from(&self.mirror.key);
        self.app_ime = want_app_ime;
        self.value.clone_from(&self.mirror.text);
        self.dom = if !self.mirror.key.is_empty() && !self.mirror.secure {
            self.mirror.text.clone()
        } else {
            String::new()
        };
    }

    fn sync_input<S: 'static>(&mut self, rt: &mut Runtime<S>, focus: bool, dismiss_keyboard: bool) {
        let defer = rt.core().should_defer_web_mirror_sync(focus, dismiss_keyboard);
        let reset = if defer {
            drop(crate::input::host_events::ime_area_window(rt.core()));
            false
        } else {
            crate::input::host_events::ime_sync_state(rt.core_mut()).0
        };
        if dismiss_keyboard {
            self.cancel_ime();
            self.mirror = Mirror::default();
            self.sync();
        } else if !defer {
            let step = rt.core().web_context_step(&mut self.mirror, reset);
            if step.cancel_ime { self.cancel_ime(); }
            if step.sync_mirror { self.sync(); }
        }
    }

    fn sync_live_edit<S: 'static>(&mut self, rt: &mut Runtime<S>) -> bool {
        let Some(changed) = rt.web_edit_context(&mut self.mirror) else { return false };
        let reset = crate::input::host_events::ime_sync_state(rt.core_mut()).0;
        let step = WebSyncStep::finalize_live(changed, self.mirror.take_cancel_ime(), reset);
        if step.cancel_ime { self.cancel_ime(); }
        if step.sync_mirror { self.sync(); }
        true
    }
}

struct TwoFieldsState {
    a: crate::TextEdit,
    b: crate::TextEdit,
    show_a: bool,
    read_only_a: bool,
    clear_a_on_change: bool,
    no_focus_rescue: bool,
}

impl Default for TwoFieldsState {
    fn default() -> Self {
        Self {
            a: crate::TextEdit::default(),
            b: crate::TextEdit::default(),
            show_a: true,
            read_only_a: false,
            clear_a_on_change: false,
            no_focus_rescue: false,
        }
    }
}

fn two_fields_view(s: &TwoFieldsState, cx: &mut Cx<TwoFieldsState>) -> El {
    if s.no_focus_rescue {
        cx.no_focus_rescue();
    }
    let mut items = Vec::new();
    if s.show_a {
        let mut a = crate::text_input(&s.a, crate::TextStyle::new(14.0, 400.0))
            .key("a")
            .size(200.0, 28.0)
            .on_edit(|st: &mut TwoFieldsState| &mut st.a)
            .on_input_change(|st: &mut TwoFieldsState, _| {
                if st.clear_a_on_change {
                    st.a.clear();
                }
            });
        if s.read_only_a {
            a = a.read_only(true);
        }
        items.push(a);
    }
    items.push(
        crate::text_input(&s.b, crate::TextStyle::new(14.0, 400.0))
            .key("b")
            .size(200.0, 28.0)
            .on_edit(|st: &mut TwoFieldsState| &mut st.b),
    );
    crate::col().size(320.0, 200.0).children(items)
}

fn node_path<S: 'static>(rt: &Runtime<S>, key: &str) -> String {
    rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some(key)).unwrap().path.to_string()
}

fn preedit_ev(key: &str, expected: &str, start: usize, end: usize, text: &str) -> rune_json::Value {
    let caret = start + text.encode_utf16().count();
    json!({
        "kind": "preedit", "key": key, "base": 0, "expected": expected,
        "start": start, "end": end, "text": text, "anchor": caret, "focus": caret,
    })
}

fn edit_ev(key: &str, expected: &str, start: usize, end: usize, text: &str) -> rune_json::Value {
    let caret = start + text.encode_utf16().count();
    json!({
        "kind": "edit", "key": key, "base": 0, "expected": expected,
        "start": start, "end": end, "text": text, "anchor": caret, "focus": caret,
    })
}

fn two_fields_rt(initial_a: &str) -> (Runtime<TwoFieldsState>, SimBridge, String, String) {
    let state = TwoFieldsState { a: crate::TextEdit::new(initial_a), ..Default::default() };
    let mut rt = Runtime::new(state, two_fields_view, (320.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let a = node_path(&rt, "a");
    let b = node_path(&rt, "b");
    rt.set_focus(Some(a.clone()), true);
    rt.frame(0.0);
    let mut bridge = SimBridge::default();
    bridge.sync_input(&mut rt, false, false);
    assert_eq!((bridge.key.as_str(), bridge.dom.as_str()), (a.as_str(), initial_a));
    (rt, bridge, a, b)
}

#[test]
fn empty_and_stale_preedit_clear_stuck_composing_so_plain_typing_resumes() {
    let (mut rt, mut bridge, a, _) = two_fields_rt("hi");

    // Active non-empty preedit keeps DOM untouched during sync_input.
    bridge.composing = true;
    bridge.dom = "hiか".into();
    rt.web_edit(&preedit_ev(&a, "hi", 2, 2, "か"), &mut bridge.mirror);
    rt.frame(0.0);
    let (c0, s0) = (bridge.cancels, bridge.syncs);
    bridge.sync_input(&mut rt, false, false);
    assert_eq!((bridge.cancels, bridge.syncs), (c0, s0));
    assert!(bridge.composing && bridge.dom == "hiか");
    assert_eq!(rt.state.a.preedit().map(|(t, _)| t), Some("か"));

    // Empty no-op preedit without compositionend clears browser composing state.
    bridge.dom = "hi".into();
    rt.web_edit(&preedit_ev(&a, "hi", 2, 2, ""), &mut bridge.mirror);
    rt.frame(0.0);
    bridge.sync_input(&mut rt, false, false);
    assert_eq!(bridge.cancels, c0 + 1);
    assert!(!bridge.composing && bridge.dom == "hi");
    assert!(rt.state.a.preedit().is_none());

    // Empty preedit straight after compositionstart (no prior non-empty preedit) also resets.
    bridge.composing = true;
    let c1 = bridge.cancels;
    rt.web_edit(&preedit_ev(&a, "hi", 2, 2, ""), &mut bridge.mirror);
    rt.frame(0.0);
    bridge.sync_input(&mut rt, false, false);
    assert_eq!(bridge.cancels, c1 + 1);
    assert!(!bridge.composing);

    // Plain typing resumes immediately after recovery.
    rt.web_edit(&edit_ev(&a, "hi", 2, 2, "!"), &mut bridge.mirror);
    assert!(bridge.sync_live_edit(&mut rt));
    rt.frame(0.0);
    assert_eq!((rt.state.a.text.as_str(), bridge.dom.as_str()), ("hi!", "hi!"));

    // Stale expected snapshot, inverted range, and missing base/expected all cancel and reset.
    for bad in [
        preedit_ev(&a, "old", 0, 0, "に"),
        preedit_ev(&a, "hi!", 2, 1, "に"),
        json!({ "kind": "preedit", "key": a.as_str(), "text": "に" }),
        json!({ "kind": "preedit", "key": a.as_str(), "base": 0, "text": "に" }),
    ] {
        bridge.composing = true;
        bridge.dom = "hi!に".into();
        rt.web_edit(&preedit_ev(&a, "hi!", 3, 3, "に"), &mut bridge.mirror);
        rt.frame(0.0);
        rt.web_edit(&bad, &mut bridge.mirror);
        rt.frame(0.0);
        bridge.sync_input(&mut rt, false, false);
        assert!(!bridge.composing && bridge.dom == "hi!");
        assert_eq!(rt.state.a.text, "hi!");
        assert!(rt.state.a.preedit().is_none());
    }
}

#[test]
fn empty_recomposition_delete_preserves_dom_until_commit() {
    let (mut rt, mut bridge, a, _) = two_fields_rt("hello ");

    bridge.composing = true;
    bridge.dom = "h".into();
    rt.web_edit(&preedit_ev(&a, "hello ", 0, 6, "h"), &mut bridge.mirror);
    rt.frame(0.0);
    bridge.sync_input(&mut rt, false, false);

    // Deleting the entire recomposed word to empty must not force cancel_ime or restore "hello ".
    bridge.dom.clear();
    let c0 = bridge.cancels;
    rt.web_edit(&preedit_ev(&a, "hello ", 0, 6, ""), &mut bridge.mirror);
    rt.frame(0.0);
    bridge.sync_input(&mut rt, false, false);
    assert_eq!(bridge.cancels, c0);
    assert!(bridge.composing && bridge.dom.is_empty());
    assert!(rt.state.a.preedit().is_none());

    // compositionend then commits the deletion cleanly.
    rt.web_edit(&edit_ev(&a, "hello ", 0, 6, ""), &mut bridge.mirror);
    assert!(bridge.sync_live_edit(&mut rt));
    bridge.composing = false;
    bridge.mirror.invalidate();
    rt.frame(0.0);
    bridge.sync_input(&mut rt, false, false);
    assert_eq!((rt.state.a.text.as_str(), bridge.dom.as_str()), ("", ""));
}

#[test]
fn sync_live_edit_preserves_active_preedit_and_cancels_before_commit_or_click_sync() {
    let (mut rt, mut bridge, a, b) = two_fields_rt("hi");

    // Recomposition shifts target selection 0..2; sync_live_edit must preserve it, and a late
    // edit tagged with field `b` must not invalidate `a`'s active mirror.
    bridge.composing = true;
    bridge.dom = "か".into();
    rt.web_edit(&preedit_ev(&a, "hi", 0, 2, "か"), &mut bridge.mirror);
    rt.frame(0.0);
    rt.web_edit(&edit_ev(&b, "", 0, 0, "late"), &mut bridge.mirror);
    let (c0, s0) = (bridge.cancels, bridge.syncs);
    assert!(bridge.sync_live_edit(&mut rt));
    assert_eq!((bridge.cancels, bridge.syncs), (c0, s0));
    assert!(bridge.composing && bridge.dom == "か");
    assert_eq!(rt.state.a.preedit().map(|(t, _)| t), Some("か"));

    // Simulate compositionend firing "edit" while `bridge.composing` is still true.
    bridge.dom = "漢".into();
    rt.web_edit(&edit_ev(&a, "hi", 0, 2, "漢"), &mut bridge.mirror);
    assert!(bridge.sync_live_edit(&mut rt));
    assert_eq!(bridge.cancels, c0 + 1);
    assert!(!bridge.composing && bridge.dom == "漢");
    assert_eq!(rt.state.a.text, "漢");
    rt.frame(0.0);

    // Clicking the same composing field commits via web_focus_field and sets ime_reset;
    // sync_live_edit must cancel IME before syncing so bridge.js does not drop the update.
    bridge.composing = true;
    bridge.dom = "漢か".into();
    rt.web_edit(&preedit_ev(&a, "漢", 1, 1, "か"), &mut bridge.mirror);
    rt.frame(0.0);
    let (ax, ay) = rt.find("a").unwrap();
    rt.pointer_down(ax, ay);
    let focused = {
        let (core, mut app) = rt.split_mut();
        core.web_focus_field(&mut app)
    };
    assert!(focused);
    let c1 = bridge.cancels;
    assert!(bridge.sync_live_edit(&mut rt));
    assert_eq!(bridge.cancels, c1 + 1);
    assert!(!bridge.composing && bridge.dom == "漢か");
    assert_eq!(rt.state.a.text, "漢か");
    assert!(rt.state.a.preedit().is_none());
    rt.pointer_up(ax, ay);
    rt.frame(0.0);
    bridge.sync_input(&mut rt, false, false);

    // Clearing text in on_input_change during compositionend syncs "" immediately.
    rt.update(|s, _| s.clear_a_on_change = true);
    rt.frame(0.0);
    bridge.composing = true;
    bridge.dom = "漢かに".into();
    rt.web_edit(&preedit_ev(&a, "漢か", 2, 2, "に"), &mut bridge.mirror);
    rt.frame(0.0);
    rt.web_edit(&edit_ev(&a, "漢か", 2, 2, "に"), &mut bridge.mirror);
    assert!(bridge.sync_live_edit(&mut rt));
    assert!(!bridge.composing && bridge.dom.is_empty());
    assert!(rt.state.a.text.is_empty());
}

#[test]
fn touch_deferred_mirror_sync_latches_reset_and_blocks_zombie_preedit() {
    let (mut rt, mut bridge, a, _) = two_fields_rt("hi");

    // 1. Cancel composition while a finger is down (committed text stays "hi").
    bridge.composing = true;
    bridge.dom = "hiか".into();
    rt.web_edit(&preedit_ev(&a, "hi", 2, 2, "か"), &mut bridge.mirror);
    rt.frame(0.0);
    rt.touch(1, crate::TouchPhase::Started, 250.0, 150.0, 0.0);
    assert!(rt.touching());
    rt.update(|s, _| s.a.cancel_composition());
    rt.core_mut().edit.ime_reset = true;
    rt.frame(0.0);
    let (c0, s0) = (bridge.cancels, bridge.syncs);
    bridge.sync_input(&mut rt, false, false);
    assert_eq!((bridge.cancels, bridge.syncs), (c0, s0), "deferred while touching");
    assert!(rt.core().edit.ime_reset, "ime_reset must remain latched until sync flushes");

    // Lifting the finger flushes cancel_ime + sync_mirror and wipes the zombie "か".
    rt.touch(1, crate::TouchPhase::Ended, 250.0, 150.0, 0.05);
    assert!(!rt.touching());
    bridge.sync_input(&mut rt, true, false);
    assert_eq!(bridge.cancels, c0 + 1);
    assert!(!bridge.composing && bridge.dom == "hi");
    // Drain any tap blur queued by the empty-space release and keep `a` focused for part 2.
    rt.frame(0.0);
    rt.set_focus(Some(a.clone()), true);
    rt.frame(0.0);
    bridge.sync_input(&mut rt, false, false);

    // 2. Finished composition during touch drops stale preedit/edit arriving before flush.
    bridge.composing = true;
    bridge.dom = "hiか".into();
    rt.web_edit(&preedit_ev(&a, "hi", 2, 2, "か"), &mut bridge.mirror);
    rt.frame(0.0);
    rt.finish_composition();
    rt.frame(0.0);
    assert_eq!(rt.state.a.text, "hiか");
    rt.touch(2, crate::TouchPhase::Started, 250.0, 150.0, 0.10);
    bridge.sync_input(&mut rt, false, false);
    rt.web_edit(&preedit_ev(&a, "hi", 2, 2, "か"), &mut bridge.mirror);
    rt.web_edit(&edit_ev(&a, "hi", 2, 2, "か"), &mut bridge.mirror);
    assert_eq!(rt.state.a.text, "hiか", "stale preedit/edit must not duplicate committed text");
    assert!(rt.state.a.preedit().is_none());
    rt.touch(2, crate::TouchPhase::Ended, 250.0, 150.0, 0.15);
    bridge.sync_input(&mut rt, false, false);
    assert!(!bridge.composing && bridge.dom == "hiか");
    rt.frame(0.0);
    rt.set_focus(Some(a.clone()), true);
    rt.frame(0.0);
    bridge.sync_input(&mut rt, false, false);

    // 3. Stale events arriving while Action::FinishIme is still queued do not cancel the commit.
    bridge.composing = true;
    bridge.dom = "hiかほ".into();
    rt.web_edit(&preedit_ev(&a, "hiか", 3, 3, "ほ"), &mut bridge.mirror);
    rt.frame(0.0);
    rt.finish_composition();
    assert!(!bridge.sync_live_edit(&mut rt), "queued FinishIme must fall back to a full frame");
    rt.web_edit(&preedit_ev(&a, "hiか", 3, 3, "ほん"), &mut bridge.mirror);
    rt.web_edit(&edit_ev(&a, "hiか", 3, 3, "ほ"), &mut bridge.mirror);
    assert_eq!(rt.state.a.preedit().map(|(t, _)| t), Some("ほ"));
    rt.frame(0.0);
    bridge.sync_input(&mut rt, false, false);
    assert_eq!((rt.state.a.text.as_str(), bridge.dom.as_str()), ("hiかほ", "hiかほ"));

    // 4. Explicit keyboard dismiss bypasses touch deferral immediately.
    bridge.composing = true;
    rt.touch(3, crate::TouchPhase::Started, 250.0, 150.0, 0.20);
    bridge.sync_input(&mut rt, false, true);
    assert!(!bridge.composing && bridge.key.is_empty() && bridge.dom.is_empty());
    rt.touch(3, crate::TouchPhase::Cancelled, 250.0, 150.0, 0.25);
    // 5. Empty preedit during touch deferral must not drop a newer preedit/commit or plain edit.
    rt.frame(0.0);
    rt.set_focus(Some(a.clone()), true);
    rt.update(|s, _| s.a.replace_text("hi"));
    rt.frame(0.0);
    bridge.sync_input(&mut rt, false, false);
    bridge.composing = true;
    bridge.dom = "hiか".into();
    rt.web_edit(&preedit_ev(&a, "hi", 2, 2, "か"), &mut bridge.mirror);
    rt.frame(0.0);
    rt.touch(4, crate::TouchPhase::Started, 250.0, 150.0, 0.30);
    bridge.dom = "hi".into();
    rt.web_edit(&preedit_ev(&a, "hi", 2, 2, ""), &mut bridge.mirror);
    rt.frame(0.0);
    bridge.sync_input(&mut rt, false, false);
    assert!(rt.core().edit.ime_reset);
    // New composition and commit before touch ends both succeed (and lifting mid-composition keeps it).
    bridge.dom = "hiき".into();
    rt.web_edit(&preedit_ev(&a, "hi", 2, 2, "き"), &mut bridge.mirror);
    rt.frame(0.0);
    assert_eq!(rt.state.a.preedit().map(|(t, _)| t), Some("き"));
    rt.touch(4, crate::TouchPhase::Cancelled, 250.0, 150.0, 0.35);
    let c_mid = bridge.cancels;
    bridge.sync_input(&mut rt, false, false);
    assert_eq!(bridge.cancels, c_mid, "newer preedit clears empty-preedit reset");
    rt.web_edit(&edit_ev(&a, "hi", 2, 2, "き"), &mut bridge.mirror);
    assert!(bridge.sync_live_edit(&mut rt));
    assert_eq!((rt.state.a.text.as_str(), bridge.dom.as_str()), ("hiき", "hiき"));
    // Direct edit after an empty preedit during touch deferral also commits and clears composing.
    rt.frame(0.0);
    bridge.composing = true;
    bridge.dom = "hiきく".into();
    rt.web_edit(&preedit_ev(&a, "hiき", 3, 3, "く"), &mut bridge.mirror);
    rt.frame(0.0);
    rt.touch(5, crate::TouchPhase::Started, 250.0, 150.0, 0.40);
    bridge.dom = "hiき".into();
    rt.web_edit(&preedit_ev(&a, "hiき", 3, 3, ""), &mut bridge.mirror);
    rt.web_edit(&edit_ev(&a, "hiき", 3, 3, "!"), &mut bridge.mirror);
    assert_eq!(rt.state.a.text, "hiき!");
    rt.frame(0.0);
    rt.touch(5, crate::TouchPhase::Cancelled, 250.0, 150.0, 0.45);
    bridge.sync_input(&mut rt, false, false);
    assert!(!bridge.composing && bridge.dom == "hiき!");
}

#[test]
fn focus_switch_blur_unmount_and_programmatic_edit_never_leak_or_stick_composing() {
    let (mut rt, mut bridge, a, b) = two_fields_rt("hi");

    // Clicking field `b` while `a` is composing queues FinishIme ahead of Focus(b), so
    // web_focus_field declines the fast path and the full frame transitions cleanly.
    bridge.composing = true;
    bridge.dom = "hiか".into();
    rt.web_edit(&preedit_ev(&a, "hi", 2, 2, "か"), &mut bridge.mirror);
    rt.frame(0.0);
    let (bx, by) = rt.find("b").unwrap();
    rt.pointer_down(bx, by);
    let fast = {
        let (core, mut app) = rt.split_mut();
        core.web_focus_field(&mut app)
    };
    assert!(!fast);
    rt.frame(0.0);
    bridge.sync_input(&mut rt, true, false);
    rt.pointer_up(bx, by);
    rt.frame(0.0);
    assert!(!bridge.composing && bridge.key == b && bridge.dom.is_empty());
    assert_eq!(rt.state.a.text, "hiか");
    assert!(rt.state.b.text.is_empty() && rt.state.b.preedit().is_none());
    rt.web_edit(&preedit_ev(&a, "hi", 2, 2, "late"), &mut bridge.mirror);
    assert!(rt.state.b.preedit().is_none());

    // Blur without compositionend clears composing and parks the mirror.
    rt.set_focus(Some(a.clone()), true);
    rt.frame(0.0);
    bridge.sync_input(&mut rt, false, false);
    bridge.composing = true;
    bridge.dom = "hiかに".into();
    rt.web_edit(&preedit_ev(&a, "hiか", 3, 3, "に"), &mut bridge.mirror);
    rt.frame(0.0);
    assert!(rt.core_mut().web_field_blur_with_escape(&a, false));
    rt.frame(0.0);
    bridge.sync_input(&mut rt, false, false);
    assert!(!bridge.composing && bridge.key.is_empty());

    // Programmatic replace_text and cancel_composition (without ime_reset) clear h.composing.
    rt.set_focus(Some(a.clone()), true);
    rt.frame(0.0);
    bridge.sync_input(&mut rt, false, false);
    let cur = rt.state.a.text.clone();
    let cur_u16 = cur.encode_utf16().count();
    bridge.composing = true;
    bridge.dom = format!("{cur}は");
    rt.web_edit(&preedit_ev(&a, &cur, cur_u16, cur_u16, "は"), &mut bridge.mirror);
    rt.frame(0.0);
    rt.update(|s, _| s.a.replace_text("reset"));
    rt.frame(0.0);
    bridge.sync_input(&mut rt, false, false);
    assert!(!bridge.composing && bridge.dom == "reset");

    bridge.composing = true;
    bridge.dom = "resetほ".into();
    rt.web_edit(&preedit_ev(&a, "reset", 5, 5, "ほ"), &mut bridge.mirror);
    rt.frame(0.0);
    rt.update(|s, _| s.a.cancel_composition());
    rt.frame(0.0);
    bridge.sync_input(&mut rt, false, false);
    assert!(!bridge.composing && bridge.dom == "reset");

    // Direct text mutation while composing cancels stale preedit during sync_live_edit.
    bridge.composing = true;
    bridge.dom = "resetへ".into();
    rt.web_edit(&preedit_ev(&a, "reset", 5, 5, "へ"), &mut bridge.mirror);
    rt.frame(0.0);
    rt.update(|s, _| s.a.text = "other".into());
    assert!(bridge.sync_live_edit(&mut rt));
    assert!(!bridge.composing && bridge.dom == "other");
    assert!(rt.state.a.preedit().is_none());
    rt.frame(0.0);

    // Read-only transition rejects late preedit with ime_reset; secure transition cancels IME.
    bridge.composing = true;
    bridge.dom = "otherみ".into();
    rt.web_edit(&preedit_ev(&a, "other", 5, 5, "み"), &mut bridge.mirror);
    rt.update(|s, _| s.read_only_a = true);
    rt.frame(0.0);
    rt.web_edit(&preedit_ev(&a, "other", 5, 5, "み"), &mut bridge.mirror);
    assert!(rt.core().edit.ime_reset);
    bridge.sync_input(&mut rt, false, false);
    assert!(!bridge.composing && bridge.key.is_empty());

    rt.update(|s, _| { s.read_only_a = false; s.a.cancel_composition(); });
    rt.frame(0.0);
    bridge.sync_input(&mut rt, false, false);
    bridge.composing = true;
    bridge.dom = "otherむ".into();
    rt.web_edit(&preedit_ev(&a, "other", 5, 5, "む"), &mut bridge.mirror);
    rt.frame(0.0);
    rt.update(|s, _| s.a.set_secure(true));
    rt.frame(0.0);
    bridge.sync_input(&mut rt, false, false);
    assert!(!bridge.composing && bridge.mirror.secure && bridge.dom.is_empty());

    // Unmounting the active field while composing clears composing and parks the mirror.
    rt.update(|s, _| { s.a.set_secure(false); s.a.replace_text("other"); });
    rt.frame(0.0);
    bridge.sync_input(&mut rt, false, false);
    bridge.composing = true;
    bridge.dom = "otherま".into();
    rt.web_edit(&preedit_ev(&a, "other", 5, 5, "ま"), &mut bridge.mirror);
    rt.frame(0.0);
    // Opt out of focus rescue; otherwise `focus_fallback` moves focus to mounted sibling `b`.
    rt.update(|s, _| { s.no_focus_rescue = true; s.show_a = false; });
    rt.frame(0.0);
    bridge.sync_input(&mut rt, false, false);
    assert!(!bridge.composing && bridge.key.is_empty());
    let before_late = rt.state.a.text.clone();
    rt.web_edit(&preedit_ev(&a, "other", 5, 5, "late"), &mut bridge.mirror);
    assert_eq!(rt.state.a.text, before_late);
}

#[test]
fn app_ime_empty_preedit_and_queued_commit_dedup_without_breaking_commit_guard() {
    let mut rt = Runtime::new(
        AppImeState { caret: true, ..Default::default() },
        app_ime_view,
        (320.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.hooks.on_ime = Some(|s, ev, _| { s.log.push(format!("{ev:?}")); true });
    rt.frame(0.0);
    let field = node_path(&rt, "field");
    let doc = node_path(&rt, "doc");
    rt.set_focus(Some(doc.clone()), true);
    rt.frame(0.0);
    let mut bridge = SimBridge::default();
    bridge.sync_input(&mut rt, false, false);
    assert!(bridge.app_ime && bridge.key.is_empty());

    // Normal commit on AppCursor leaves ime_reset clear so bridge.js keeps appImeJustEnded.
    assert!(rt.web_ime(&json!({ "kind": "ime", "phase": "enabled" }), &mut bridge.mirror));
    assert!(rt.web_ime(&json!({ "kind": "ime", "phase": "preedit", "text": "か", "start": 1, "end": 1 }), &mut bridge.mirror));
    rt.frame(0.0);
    bridge.composing = false;
    let (c0, s0) = (bridge.cancels, bridge.syncs);
    assert!(rt.web_ime(&json!({ "kind": "ime", "phase": "commit", "text": "か" }), &mut bridge.mirror));
    assert!(!rt.core().edit.ime_reset);
    rt.frame(0.0);
    bridge.sync_input(&mut rt, false, false);
    assert_eq!((bridge.cancels, bridge.syncs), (c0, s0));

    // Empty preedit without compositionend on AppCursor sets ime_reset and clears h.composing.
    assert!(rt.web_ime(&json!({ "kind": "ime", "phase": "preedit", "text": "き", "start": 1, "end": 1 }), &mut bridge.mirror));
    rt.frame(0.0);
    bridge.composing = true;
    bridge.dom = "き".into();
    rt.state.log.clear();
    assert!(rt.web_ime(&json!({ "kind": "ime", "phase": "preedit", "text": "" }), &mut bridge.mirror));
    assert!(rt.core().edit.ime_reset);
    rt.frame(0.0);
    bridge.sync_input(&mut rt, false, false);
    assert_eq!(bridge.cancels, c0 + 1);
    assert!(!bridge.composing && bridge.dom.is_empty());
    assert_eq!(rt.state.log, ["Preedit(\"\", None, [])"]);

    // After switching to a built-in field, duplicate queued commits are dropped and a late
    // Disabled does not set ime_reset against the newly focused field.
    assert!(rt.web_ime(&json!({ "kind": "ime", "phase": "preedit", "text": "く", "start": 1, "end": 1 }), &mut bridge.mirror));
    rt.frame(0.0);
    rt.set_focus(Some(field.clone()), true);
    rt.frame(0.0);
    bridge.sync_input(&mut rt, false, false);
    assert_eq!(rt.core().web_ime_target(), WebImeTarget::Field);
    rt.state.log.clear();
    assert!(rt.web_ime(&json!({ "kind": "ime", "phase": "commit", "text": "く" }), &mut bridge.mirror));
    assert!(!rt.web_ime(&json!({ "kind": "ime", "phase": "commit", "text": "く" }), &mut bridge.mirror));
    assert!(rt.web_ime(&json!({ "kind": "ime", "phase": "disabled" }), &mut bridge.mirror));
    assert!(!rt.core().edit.ime_reset);
    rt.frame(0.0);
    assert_eq!(rt.state.log, ["Commit(\"く\")", "Disabled"]);
    assert!(rt.state.field.text.is_empty());

    // Disabled while still on AppCursor and composing clears both runtime and browser state.
    rt.set_focus(Some(doc.clone()), true);
    rt.frame(0.0);
    bridge.sync_input(&mut rt, false, false);
    assert!(rt.web_ime(&json!({ "kind": "ime", "phase": "preedit", "text": "け", "start": 1, "end": 1 }), &mut bridge.mirror));
    rt.frame(0.0);
    bridge.composing = true;
    bridge.dom = "け".into();
    rt.state.log.clear();
    let c1 = bridge.cancels;
    assert!(rt.web_ime(&json!({ "kind": "ime", "phase": "disabled" }), &mut bridge.mirror));
    assert!(rt.core().edit.ime_reset);
    rt.frame(0.0);
    bridge.sync_input(&mut rt, false, false);
    assert_eq!(bridge.cancels, c1 + 1);
    assert!(!bridge.composing && bridge.dom.is_empty());
    assert_eq!(rt.state.log, ["Preedit(\"\", None, [])", "Disabled"]);

    // Queued FinishIme blocks a duplicate closing commit after focus moves away.
    assert!(rt.web_ime(&json!({ "kind": "ime", "phase": "preedit", "text": "こ", "start": 1, "end": 1 }), &mut bridge.mirror));
    rt.frame(0.0);
    rt.set_focus(Some(field), true);
    rt.frame(0.0);
    bridge.sync_input(&mut rt, false, false);
    rt.finish_composition();
    assert!(!rt.web_ime(&json!({ "kind": "ime", "phase": "commit", "text": "こ" }), &mut bridge.mirror));
    rt.state.log.clear();
    rt.frame(0.0);
    bridge.sync_input(&mut rt, false, false);
    assert_eq!(rt.state.log, ["Commit(\"こ\")"]);

    // Empty preedit during touch deferral followed by a newer non-empty preedit (or commit)
    // clears the soft reset so touch release does not cancel the newer composition.
    rt.set_focus(Some(doc), true);
    rt.frame(0.0);
    bridge.sync_input(&mut rt, false, false);
    assert!(rt.web_ime(&json!({ "kind": "ime", "phase": "preedit", "text": "さ", "start": 1, "end": 1 }), &mut bridge.mirror));
    rt.frame(0.0);
    bridge.composing = true;
    bridge.dom = "さ".into();
    rt.touch(1, crate::TouchPhase::Started, 250.0, 150.0, 0.0);
    assert!(rt.web_ime(&json!({ "kind": "ime", "phase": "preedit", "text": "" }), &mut bridge.mirror));
    rt.frame(0.0);
    bridge.sync_input(&mut rt, false, false);
    assert!(rt.core().edit.ime_reset);
    bridge.dom = "し".into();
    assert!(rt.web_ime(&json!({ "kind": "ime", "phase": "preedit", "text": "し", "start": 1, "end": 1 }), &mut bridge.mirror));
    assert!(!rt.core().edit.ime_reset);
    rt.frame(0.0);
    rt.touch(1, crate::TouchPhase::Cancelled, 250.0, 150.0, 0.05);
    let c2 = bridge.cancels;
    bridge.sync_input(&mut rt, false, false);
    assert_eq!(bridge.cancels, c2, "newer app-IME preedit clears empty-preedit reset");
    assert!(bridge.composing && bridge.dom == "し");

    // Commit after an empty preedit during touch deferral also clears the soft reset.
    rt.touch(2, crate::TouchPhase::Started, 250.0, 150.0, 0.10);
    assert!(rt.web_ime(&json!({ "kind": "ime", "phase": "preedit", "text": "" }), &mut bridge.mirror));
    assert!(rt.core().edit.ime_reset);
    assert!(rt.web_ime(&json!({ "kind": "ime", "phase": "commit", "text": "す" }), &mut bridge.mirror));
    assert!(!rt.core().edit.ime_reset);
    rt.frame(0.0);
    rt.touch(2, crate::TouchPhase::Cancelled, 250.0, 150.0, 0.15);
    let c3 = bridge.cancels;
    bridge.sync_input(&mut rt, false, false);
    assert_eq!(bridge.cancels, c3);

    // A hard reset (finish_composition) is never cleared or downgraded by a later preedit.
    assert!(rt.web_ime(&json!({ "kind": "ime", "phase": "preedit", "text": "せ", "start": 1, "end": 1 }), &mut bridge.mirror));
    rt.frame(0.0);
    rt.finish_composition();
    rt.frame(0.0);
    rt.touch(3, crate::TouchPhase::Started, 250.0, 150.0, 0.20);
    bridge.sync_input(&mut rt, false, false);
    assert!(rt.core().edit.ime_reset);
    assert!(rt.web_ime(&json!({ "kind": "ime", "phase": "preedit", "text": "" }), &mut bridge.mirror));
    assert!(rt.web_ime(&json!({ "kind": "ime", "phase": "preedit", "text": "そ", "start": 1, "end": 1 }), &mut bridge.mirror));
    assert!(rt.core().edit.ime_reset, "hard reset must not be downgraded to soft reset");
    rt.touch(3, crate::TouchPhase::Cancelled, 250.0, 150.0, 0.25);
    let c4 = bridge.cancels;
    bridge.sync_input(&mut rt, false, false);
    assert_eq!(bridge.cancels, c4 + 1);
}

#[test]
fn empty_noop_preedit_preserves_mid_field_selection() {
    let (mut rt, mut bridge, a, _) = two_fields_rt("abcdefghij");
    rt.update(|s, _| s.a.set_selection(3, 3));
    rt.frame(0.0);
    bridge.sync_input(&mut rt, false, false);
    assert_eq!((bridge.mirror.anchor, bridge.mirror.focus), (3, 3));

    // Empty no-op preedit whose start..end points at EOF must keep anchor/focus (3, 3).
    bridge.composing = true;
    rt.web_edit(&json!({
        "kind": "preedit", "key": a.as_str(), "base": 0, "expected": "abcdefghij",
        "start": 10, "end": 10, "text": "", "anchor": 3, "focus": 3,
    }), &mut bridge.mirror);
    rt.frame(0.0);
    bridge.sync_input(&mut rt, false, false);
    assert!(!bridge.composing);
    assert_eq!((rt.state.a.anchor, rt.state.a.focus), (3, 3));
    assert_eq!((bridge.mirror.anchor, bridge.mirror.focus), (3, 3));

    // Non-collapsed backward selection (6, 3) is preserved, and omitted anchor/focus leaves it intact.
    rt.web_edit(&json!({
        "kind": "preedit", "key": a.as_str(), "base": 0, "expected": "abcdefghij",
        "start": 6, "end": 6, "text": "", "anchor": 6, "focus": 3,
    }), &mut bridge.mirror);
    rt.frame(0.0);
    bridge.sync_input(&mut rt, false, false);
    assert_eq!((rt.state.a.anchor, rt.state.a.focus), (6, 3));
    assert_eq!((bridge.mirror.anchor, bridge.mirror.focus), (6, 3));

    rt.web_edit(&json!({
        "kind": "preedit", "key": a.as_str(), "base": 0, "expected": "abcdefghij",
        "start": 10, "end": 10, "text": "",
    }), &mut bridge.mirror);
    assert_eq!((rt.state.a.anchor, rt.state.a.focus), (6, 3));
}
//! End-to-end runtime tests for `TextArea::return_inserts_newline(bool)` and
//! `headless::TextField::return_inserts_newline(bool)` (issue #3974).

use std::mem::size_of;

use rune::{
    Cx, El, EnterKeyHint, Env, Ime, Key, KeyEvent, Mods, Runtime, TextEdit, TextStyle, Tx, col,
};
use rune_kit::{Button, Kit, TextArea, TextInput, headless};

struct ComposeApp {
    body: TextEdit,
    default_area: TextEdit,
    model_opt_in: TextEdit,
    headless_area: TextEdit,
    disabled_area: TextEdit,
    readonly_area: TextEdit,
    body_flag: Option<bool>,
    model_override: Option<bool>,
    body_submits: usize,
    body_changes: usize,
    default_submits: usize,
    model_submits: usize,
    headless_submits: usize,
    disabled_submits: usize,
    readonly_submits: usize,
    default_button_presses: usize,
}

impl Default for ComposeApp {
    fn default() -> Self {
        Self {
            body: TextEdit::new("Hello"),
            default_area: TextEdit::new("Chat"),
            model_opt_in: TextEdit::new("Doc").with_return_inserts_newline(true),
            headless_area: TextEdit::new("Headless"),
            disabled_area: TextEdit::new("Disabled"),
            readonly_area: TextEdit::new("ReadOnly"),
            body_flag: Some(true),
            model_override: None,
            body_submits: 0,
            body_changes: 0,
            default_submits: 0,
            model_submits: 0,
            headless_submits: 0,
            disabled_submits: 0,
            readonly_submits: 0,
            default_button_presses: 0,
        }
    }
}

fn view(s: &ComposeApp, _: &mut Cx<ComposeApp>) -> El {
    let k = Kit::neutral(true);

    let mut body = TextArea::new(&s.body)
        .label("Compose body")
        .rows(4)
        .on_edit(|s: &mut ComposeApp| &mut s.body)
        .on_change(|s: &mut ComposeApp, _| s.body_changes += 1)
        .on_submit(|s: &mut ComposeApp, _| s.body_submits += 1);
    if let Some(on) = s.body_flag {
        body = body.return_inserts_newline(on);
    }

    let mut model_area = TextArea::new(&s.model_opt_in)
        .label("Model opt-in")
        .rows(2)
        .on_edit(|s: &mut ComposeApp| &mut s.model_opt_in)
        .on_submit(|s: &mut ComposeApp, _| s.model_submits += 1);
    if let Some(on) = s.model_override {
        model_area = model_area.return_inserts_newline(on);
    }

    let headless_el = headless::TextField::area(&s.headless_area, TextStyle::new(13.0, 400.0))
        .label("Headless area")
        .return_inserts_newline(true)
        .on_edit(|s: &mut ComposeApp| &mut s.headless_area)
        .on_submit(|s: &mut ComposeApp, _| s.headless_submits += 1)
        .build()
        .key("headless_area");

    col()
        .size(360.0, 520.0)
        .gap(8.0)
        .child(body.build(&k).key("body"))
        .child(
            TextArea::new(&s.default_area)
                .label("Chat composer")
                .rows(2)
                .on_edit(|s: &mut ComposeApp| &mut s.default_area)
                .on_submit(|s: &mut ComposeApp, _| s.default_submits += 1)
                .build(&k)
                .key("default_area"),
        )
        .child(model_area.build(&k).key("model_opt_in"))
        .child(headless_el)
        .child(
            TextArea::new(&s.disabled_area)
                .label("Disabled area")
                .return_inserts_newline(true)
                .disabled(true)
                .on_edit(|s: &mut ComposeApp| &mut s.disabled_area)
                .on_submit(|s: &mut ComposeApp, _| s.disabled_submits += 1)
                .build(&k)
                .key("disabled_area"),
        )
        .child(
            TextArea::new(&s.readonly_area)
                .label("Read-only area")
                .return_inserts_newline(true)
                .read_only(true)
                .on_edit(|s: &mut ComposeApp| &mut s.readonly_area)
                .on_submit(|s: &mut ComposeApp, _| s.readonly_submits += 1)
                .build(&k)
                .key("readonly_area"),
        )
        .child(
            Button::new("Send")
                .on_press(|s: &mut ComposeApp| s.default_button_presses += 1)
                .build(&k)
                .default_button()
                .key("send_btn"),
        )
}

fn primary_mods() -> Mods {
    if cfg!(any(target_os = "macos", target_os = "ios")) {
        Mods { cmd: true, logo: true, ..Mods::default() }
    } else {
        Mods { cmd: true, ctrl: true, ..Mods::default() }
    }
}

#[test]
fn element_and_tx_size_invariants_hold() {
    assert_eq!(size_of::<El>(), 160);
    assert!(size_of::<Tx>() <= 400);
}

#[test]
fn text_area_return_inserts_newline_and_primary_submits() {
    let mut app = ComposeApp::default();
    app.body.focused = true;
    let mut rt = Runtime::new(app, view, (360.0, 520.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // View override must not mutate the app-owned TextEdit flag.
    assert!(!rt.state.body.return_inserts_newline());

    // Plain Return inserts a newline, fires on_change, does NOT fire on_submit or default_button.
    rt.key(KeyEvent::from(Key::Enter));
    rt.frame(0.0);
    assert_eq!(rt.state.body.text, "Hello\n");
    assert_eq!(rt.state.body_changes, 1);
    assert_eq!(rt.state.body_submits, 0);
    assert_eq!(rt.state.default_button_presses, 0);

    // Held Return repeat inserts another newline without submitting.
    rt.repeat_key(KeyEvent::from(Key::Enter));
    rt.frame(0.0);
    assert_eq!(rt.state.body.text, "Hello\n\n");
    assert_eq!(rt.state.body_changes, 2);
    assert_eq!(rt.state.body_submits, 0);

    // Platform primary+Return submits once without modifying text or firing on_change.
    let submit_ev = KeyEvent { key: Key::Enter, mods: primary_mods() };
    rt.key(submit_ev.clone());
    rt.frame(0.0);
    assert_eq!(rt.state.body.text, "Hello\n\n");
    assert_eq!(rt.state.body_changes, 2);
    assert_eq!(rt.state.body_submits, 1);
    assert_eq!(rt.state.default_button_presses, 0);

    // Held primary+Return repeat does not re-submit.
    rt.repeat_key(submit_ev);
    rt.frame(0.0);
    assert_eq!(rt.state.body_submits, 1);

    // Bare synthetic cmd+Return also submits cross-platform.
    rt.key(KeyEvent { key: Key::Enter, mods: Mods { cmd: true, ..Mods::default() } });
    rt.frame(0.0);
    assert_eq!(rt.state.body_submits, 2);
    assert_eq!(rt.state.body.text, "Hello\n\n");
}

#[test]
fn text_area_return_inserts_newline_guards_ime_composition() {
    let mut app = ComposeApp::default();
    app.body.focused = true;
    let mut rt = Runtime::new(app, view, (360.0, 520.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.ime(Ime::Preedit("kanji".into(), Some((0, 5)), Vec::new()));
    rt.frame(0.0);
    assert!(rt.state.body.is_composing());

    // Neither plain Return nor primary+Return inserts a newline or submits mid-composition.
    rt.key(KeyEvent::from(Key::Enter));
    rt.key(KeyEvent { key: Key::Enter, mods: primary_mods() });
    rt.frame(0.0);
    assert_eq!(rt.state.body.text, "Hello");
    assert_eq!(rt.state.body_submits, 0);
    assert_eq!(rt.state.body_changes, 0);
    assert!(rt.state.body.is_composing());

    // After IME commits, plain Return resumes inserting newlines.
    rt.ime(Ime::Commit("漢字".into()));
    rt.frame(0.0);
    assert_eq!(rt.state.body.text, "Hello漢字");
    rt.key(KeyEvent::from(Key::Enter));
    rt.frame(0.0);
    assert_eq!(rt.state.body.text, "Hello漢字\n");
    assert_eq!(rt.state.body_submits, 0);
}

#[test]
fn text_area_default_mode_dynamic_override_model_opt_in_and_guards() {
    // Default TextArea without the option keeps chat-composer semantics (Return submits).
    let mut app = ComposeApp::default();
    app.default_area.focused = true;
    let mut rt = Runtime::new(app, view, (360.0, 520.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.key(KeyEvent::from(Key::Enter));
    rt.frame(0.0);
    assert_eq!(rt.state.default_area.text, "Chat");
    assert_eq!(rt.state.default_submits, 1);

    // Removing the view override dynamically reverts to default without leaking onto state.
    rt.update(|s, _| {
        s.default_area.focused = false;
        s.body.focused = true;
        s.body_flag = None;
    });
    rt.frame(0.0);
    assert!(!rt.state.body.return_inserts_newline());
    rt.key(KeyEvent::from(Key::Enter));
    rt.frame(0.0);
    assert_eq!(rt.state.body.text, "Hello");
    assert_eq!(rt.state.body_submits, 1);

    // Model-level TextEdit::with_return_inserts_newline(true) works when view omits the flag,
    // and view-level .return_inserts_newline(false) overrides it cleanly.
    rt.update(|s, _| {
        s.body.focused = false;
        s.model_opt_in.focused = true;
    });
    rt.frame(0.0);
    rt.key(KeyEvent::from(Key::Enter));
    rt.frame(0.0);
    assert_eq!(rt.state.model_opt_in.text, "Doc\n");
    assert_eq!(rt.state.model_submits, 0);

    rt.update(|s, _| s.model_override = Some(false));
    rt.frame(0.0);
    rt.key(KeyEvent::from(Key::Enter));
    rt.frame(0.0);
    assert_eq!(rt.state.model_opt_in.text, "Doc\n");
    assert_eq!(rt.state.model_submits, 1);
    assert!(rt.state.model_opt_in.return_inserts_newline(), "view override must not clobber model flag");

    // Headless TextField::return_inserts_newline(true) inserts newline on Return and submits on primary+Return.
    rt.update(|s, _| {
        s.model_opt_in.focused = false;
        s.headless_area.focused = true;
    });
    rt.frame(0.0);
    rt.key(KeyEvent::from(Key::Enter));
    rt.frame(0.0);
    assert_eq!(rt.state.headless_area.text, "Headless\n");
    assert_eq!(rt.state.headless_submits, 0);
    rt.key(KeyEvent { key: Key::Enter, mods: primary_mods() });
    rt.frame(0.0);
    assert_eq!(rt.state.headless_submits, 1);

    // Read-only TextArea with return_inserts_newline(true) refuses both newline and submit.
    rt.update(|s, _| {
        s.headless_area.focused = false;
        s.readonly_area.focused = true;
    });
    rt.frame(0.0);
    rt.key(KeyEvent::from(Key::Enter));
    rt.key(KeyEvent { key: Key::Enter, mods: primary_mods() });
    rt.frame(0.0);
    assert_eq!(rt.state.readonly_area.text, "ReadOnly");
    assert_eq!(rt.state.readonly_submits, 0);

    // Disabled TextArea with return_inserts_newline(true) refuses both newline and submit.
    rt.update(|s, _| {
        s.readonly_area.focused = false;
        s.disabled_area.focused = true;
    });
    rt.frame(0.0);
    rt.key(KeyEvent::from(Key::Enter));
    rt.key(KeyEvent { key: Key::Enter, mods: primary_mods() });
    rt.frame(0.0);
    assert_eq!(rt.state.disabled_area.text, "Disabled");
    assert_eq!(rt.state.disabled_submits, 0);
}

#[test]
fn text_area_and_text_input_expose_enter_key_hint() {
    struct HintApp {
        input: TextEdit,
        area: TextEdit,
        input_hint: Option<EnterKeyHint>,
        area_hint: Option<EnterKeyHint>,
        input_submits: usize,
        area_submits: usize,
        tick: u32,
    }

    fn hint_view(s: &HintApp, _: &mut Cx<HintApp>) -> El {
        let _ = s.tick;
        let k = Kit::neutral(true);
        let input_memo = rune::memo("query_memo", &s.input, || {
            let mut ti = TextInput::new(&s.input)
                .label("Query")
                .on_edit(|s: &mut HintApp| &mut s.input)
                .on_submit(|s: &mut HintApp, _| s.input_submits += 1);
            if let Some(hint) = s.input_hint {
                ti = ti.enter_key_hint(hint);
            }
            ti.build(&k).key("query")
        });
        let area_memo = rune::memo("reply_memo", &s.area, || {
            let mut ta = TextArea::new(&s.area)
                .label("Reply")
                .on_edit(|s: &mut HintApp| &mut s.area)
                .on_submit(|s: &mut HintApp, _| s.area_submits += 1);
            if let Some(hint) = s.area_hint {
                ta = ta.enter_key_hint(hint);
            }
            ta.build(&k).key("reply")
        });
        col()
            .size(320.0, 240.0)
            .gap(8.0)
            .child(input_memo)
            .child(area_memo)
    }

    let mut app = HintApp {
        input: TextEdit::new("rust"),
        area: TextEdit::new("hi"),
        input_hint: None,
        area_hint: None,
        input_submits: 0,
        area_submits: 0,
        tick: 0,
    };
    app.input.focused = true;
    let mut rt = Runtime::new(app, hint_view, (320.0, 240.0), Env::new(true, 1.0));
    rt.verify_memos(rune::memo::MemoVerifyMode::WARN);
    rt.frame(0.0);
    assert!(rt.stale_memo_reuses().is_empty());

    // Setting .enter_key_hint(EnterKeyHint::Send) on TextInput and
    // .enter_key_hint(EnterKeyHint::Done) on TextArea must propagate into each inner
    // text_input's InputSpec (detected structurally by memo verification on the inner /input).
    rt.update(|s, _| {
        s.input_hint = Some(EnterKeyHint::Send);
        s.area_hint = Some(EnterKeyHint::Done);
        s.tick += 1;
    });
    rt.frame(1.0 / 60.0);
    #[cfg(debug_assertions)]
    {
        let warnings = rt.stale_memo_reuses();
        assert!(
            warnings.iter().any(|w| w.contains("query_memo") && w.contains("input")),
            "TextInput::enter_key_hint(Send) must propagate to inner text_input: {warnings:?}",
        );
        assert!(
            warnings.iter().any(|w| w.contains("reply_memo") && w.contains("input")),
            "TextArea::enter_key_hint(Done) must propagate to inner text_input: {warnings:?}",
        );
    }

    // Revert both hints back to None (matching the cached memo): stale warnings must clear,
    // proving the mismatch above came strictly from enter_key_hint propagating into InputSpec.
    rt.clear_stale_memo_reuses();
    rt.update(|s, _| {
        s.input_hint = None;
        s.area_hint = None;
        s.tick += 1;
    });
    rt.frame(1.0 / 60.0);
    assert!(
        rt.stale_memo_reuses().is_empty(),
        "reverting enter_key_hint to cached None must clear stale warnings: {:?}",
        rt.stale_memo_reuses(),
    );

    // Disable memo verification before testing normal submit behavior.
    rt.verify_memos(rune::memo::MemoVerifyMode::OFF);
    rt.key(KeyEvent::from(Key::Enter));
    rt.frame(0.0);
    assert_eq!(rt.state.input_submits, 1);

    rt.update(|s, _| {
        s.input.focused = false;
        s.area.focused = true;
    });
    rt.frame(0.0);
    rt.key(KeyEvent::from(Key::Enter));
    rt.frame(0.0);
    assert_eq!(rt.state.area_submits, 1);
    assert_eq!(rt.state.area.text, "hi");
}

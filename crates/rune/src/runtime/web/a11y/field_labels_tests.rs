//! Tests for localizing the web bridge's hidden input fallback labels (`Label::TextInput` and
//! `Label::PasswordInput`) via `set_labels`, patch `"fl"` emission, and deferred-patch focus sync.

#[allow(unused_imports)]
use crate::runtime::web_ext::*;
use rune_json::{Value, json};

use crate::labels::{Label, set_labels, test_lock};
use crate::runtime::web_a11y::A11yMirror;
use crate::{Cx, El, Env, Runtime, TextEdit, col, el, row, text_input};

struct Form {
    plain: TextEdit,
    named: TextEdit,
    secret: TextEdit,
    combo: TextEdit,
}

fn form_view(s: &Form, _: &mut Cx<Form>) -> El {
    col()
        .role("main")
        .size(360.0, 320.0)
        .gap(6.0)
        .child(
            text_input(&s.plain, crate::tok::type_::BODY)
                .key("plain")
                .single_line()
                .size(220.0, 28.0)
                .on_edit(|s: &mut Form| &mut s.plain),
        )
        .child(
            text_input(&s.named, crate::tok::type_::BODY)
                .key("named")
                .single_line()
                .label("Suchfeld")
                .size(220.0, 28.0)
                .on_edit(|s: &mut Form| &mut s.named),
        )
        .child(
            text_input(&s.secret, crate::tok::type_::BODY)
                .key("secret")
                .single_line()
                .size(220.0, 28.0)
                .on_edit(|s: &mut Form| &mut s.secret),
        )
        .child(
            text_input(&s.combo, crate::tok::type_::BODY)
                .key("combo")
                .single_line()
                .active_descendant("opt-0")
                .size(220.0, 28.0)
                .on_edit(|s: &mut Form| &mut s.combo),
        )
        .child(
            col()
                .key("list")
                .role("listbox")
                .size(220.0, 40.0)
                .child(el().key("opt-0").role("option").label("Apfel").size(200.0, 24.0)),
        )
        .child(
            row()
                .key("save")
                .role("button")
                .label("Speichern")
                .focusable(true)
                .size(120.0, 28.0),
        )
}

fn new_form_runtime() -> Runtime<Form> {
    let form = Form {
        plain: TextEdit::new(""),
        named: TextEdit::new(""),
        secret: TextEdit::new("").secure(),
        combo: TextEdit::new(""),
    };
    let mut rt = Runtime::new(form, form_view, (360.0, 320.0), Env::new(false, 1.0));
    rt.frame(0.0);
    rt
}

fn focus_json(rt: &mut Runtime<Form>, mirror: &mut A11yMirror, key: &str) -> Value {
    let key = key.to_owned();
    rt.update(move |_, tx| tx.focus(key, true));
    rt.frame(0.0);
    rune_json::parse_owned(rt.core().web_a11y_focus(mirror).expect("focus json")).unwrap()
}

#[test]
fn web_hidden_input_field_labels_preserve_english_golden_and_sync_german_and_reset() {
    let _guard = test_lock();
    set_labels(|_| None);

    let mut rt = new_form_runtime();
    let mut mirror = A11yMirror::default();

    // 1. Default English emits NO "fl" key in either patch or focus payloads.
    let initial: Value = rune_json::parse_owned(
        rt.core().web_a11y_patch(&mut mirror).expect("initial patch"),
    )
    .unwrap();
    assert!(initial.get("fl").is_none(), "default English patch must omit fl: {initial}");
    assert!(rt.core().web_a11y_patch(&mut mirror).is_none());

    let f_plain = focus_json(&mut rt, &mut mirror, "plain");
    assert_eq!(f_plain["o"], "textbox");
    assert_eq!(f_plain["t"], "");
    assert!(f_plain.get("fl").is_none(), "default English focus must omit fl: {f_plain}");
    assert!(rt.core().web_a11y_focus(&mut mirror).is_none());
    let _ = rt.core().web_a11y_patch(&mut mirror);

    // 2. German set_labels marks both patch and focus dirty via labels::epoch() with zero commits.
    set_labels(|l| match l {
        Label::TextInput => Some("Texteingabe".into()),
        Label::PasswordInput => Some("Passworteingabe".into()),
        _ => None,
    });

    let de_patch: Value = rune_json::parse_owned(
        rt.core().web_a11y_patch(&mut mirror).expect("German set_labels emits patch"),
    )
    .unwrap();
    assert_eq!(de_patch["p"], 1);
    assert_eq!(de_patch["fl"], json!(["Texteingabe", "Passworteingabe"]));
    assert!(rt.core().web_a11y_patch(&mut mirror).is_none(), "idle frame emits no duplicate patch");

    let f_plain_de: Value = rune_json::parse_owned(
        rt.core().web_a11y_focus(&mut mirror).expect("German set_labels marks focus dirty"),
    )
    .unwrap();
    assert_eq!(f_plain_de["fl"], json!(["Texteingabe", "Passworteingabe"]));
    assert_eq!(f_plain_de["t"], "");

    // 3. Explicit .label("Suchfeld") stays untouched while carrying fl defaults.
    let f_named = focus_json(&mut rt, &mut mirror, "named");
    assert_eq!(f_named["t"], "Suchfeld");
    assert_eq!(f_named["fl"], json!(["Texteingabe", "Passworteingabe"]));

    // 4. Secure field and active_descendant editable field both carry fl; plain button omits fl.
    let f_secret = focus_json(&mut rt, &mut mirror, "secret");
    assert_eq!(f_secret["sec"], true);
    assert_eq!(f_secret["t"], "");
    assert_eq!(f_secret["fl"], json!(["Texteingabe", "Passworteingabe"]));

    let f_combo = focus_json(&mut rt, &mut mirror, "combo");
    assert_eq!(f_combo["te"], true);
    assert_eq!(f_combo["f"], "");
    assert_eq!(f_combo["fl"], json!(["Texteingabe", "Passworteingabe"]));

    let f_btn = focus_json(&mut rt, &mut mirror, "save");
    assert_eq!(f_btn["o"], "button");
    assert!(f_btn.get("fl").is_none(), "non-textbox focus must omit fl: {f_btn}");

    // 5. Resetting back to English emits ["Text input", "Password input"] in both patch and focus.
    let _ = rt.core().web_a11y_patch(&mut mirror);
    let _ = focus_json(&mut rt, &mut mirror, "plain");
    let _ = rt.core().web_a11y_patch(&mut mirror);

    set_labels(|_| None);

    let reset_patch: Value = rune_json::parse_owned(
        rt.core().web_a11y_patch(&mut mirror).expect("reset emits English fl patch"),
    )
    .unwrap();
    assert_eq!(reset_patch["fl"], json!(["Text input", "Password input"]));
    assert!(rt.core().web_a11y_patch(&mut mirror).is_none());

    let reset_focus: Value = rune_json::parse_owned(
        rt.core().web_a11y_focus(&mut mirror).expect("reset marks focus dirty"),
    )
    .unwrap();
    assert_eq!(reset_focus["fl"], json!(["Text input", "Password input"]));
    assert!(rt.core().web_a11y_focus(&mut mirror).is_none());
}

#[test]
fn web_focus_carries_field_labels_before_deferred_patch_flushes() {
    let _guard = test_lock();
    set_labels(|l| match l {
        Label::PasswordInput => Some("Passworteingabe".into()),
        _ => None,
    });

    let mut rt = new_form_runtime();
    let mut mirror = A11yMirror::default();

    // Focus runs before web_a11y_patch has ever flushed (deferred-patch race).
    let f_secret = focus_json(&mut rt, &mut mirror, "secret");
    assert_eq!(f_secret["sec"], true);
    assert_eq!(f_secret["fl"], json!(["Text input", "Passworteingabe"]));

    // Resetting back to English before any patch flushes must still send English fl in focus.
    set_labels(|_| None);
    let f_reset: Value = rune_json::parse_owned(
        rt.core().web_a11y_focus(&mut mirror).expect("deferred reset emits English fl in focus"),
    )
    .unwrap();
    assert_eq!(f_reset["fl"], json!(["Text input", "Password input"]));

    // Blur returns empty string, never JSON.
    rt.update(|_, tx| tx.blur());
    rt.frame(0.0);
    assert_eq!(rt.core().web_a11y_focus(&mut mirror), Some(""));
}

#[test]
fn deferred_patch_emits_english_reset_after_focus_german_then_blur_then_reset() {
    let _guard = test_lock();
    set_labels(|l| match l {
        Label::TextInput => Some("Texteingabe".into()),
        Label::PasswordInput => Some("Passworteingabe".into()),
        _ => None,
    });

    let mut rt = new_form_runtime();
    let mut mirror = A11yMirror::default();

    // 1. Focus delivers German fl to bridge before any web_a11y_patch has run.
    let f_de = focus_json(&mut rt, &mut mirror, "plain");
    assert_eq!(f_de["fl"], json!(["Texteingabe", "Passworteingabe"]));

    // 2. Blur emits "" while bridge still holds German fallback labels.
    rt.update(|_, tx| tx.blur());
    rt.frame(0.0);
    assert_eq!(rt.core().web_a11y_focus(&mut mirror), Some(""));

    // 3. Reset back to English while unfocused; the deferred first patch MUST emit English fl.
    set_labels(|_| None);
    let patch: Value = rune_json::parse_owned(
        rt.core()
            .web_a11y_patch(&mut mirror)
            .expect("deferred patch must reset bridge labels back to English"),
    )
    .unwrap();
    assert_eq!(patch["fl"], json!(["Text input", "Password input"]));
    assert!(rt.core().web_a11y_patch(&mut mirror).is_none());
}

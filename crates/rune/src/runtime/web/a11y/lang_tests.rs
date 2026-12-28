//! Headless web DOM accessibility mirror tests for `El::lang` and `El::span_lang`.

use rune_json::{Value, json};

use crate::{Cx, El, Env, Runtime, TextEdit, TextStyle, col, el, row, text, text_input};

fn items_json<S: 'static>(rt: &Runtime<S>) -> Vec<Value> {
    rune_json::parse_owned(&rt.a11y_json()).expect("valid a11y_json").into_array().expect("a11y_json array")
}

fn find_key<'a>(items: &'a [Value], key: &str) -> &'a Value {
    let suffix = format!("/{key}");
    items
        .iter()
        .find(|v| v["p"].as_str().is_some_and(|p| p.ends_with(&suffix)))
        .unwrap_or_else(|| panic!("missing item ending with {suffix}: {items:?}"))
}

#[test]
fn mirror_emits_lg_on_diff_resets_with_empty_and_omits_on_secure() {
    struct State {
        pw: TextEdit,
        pw_root: TextEdit,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .size(400.0, 300.0)
            .child(text("山田太郎").key("jp").lang("ja"))
            .child(
                text_input(&s.pw_root, TextStyle::new(14.0, 400.0))
                    .key("pw-root")
                    .single_line()
                    .secure()
                    .lang("fr")
                    .label("Root password")
                    .size(160.0, 24.0)
                    .on_edit(|s: &mut State| &mut s.pw_root),
            )
            .child(
                col()
                    .key("region-jp")
                    .role("region")
                    .label("JP")
                    .lang("ja")
                    .size(300.0, 120.0)
                    .child(text("継承").key("same"))
                    .child(text("Bonjour").key("fr").lang("fr"))
                    .child(el().lang("").child(text("Reset").key("reset")))
                    .child(
                        text_input(&s.pw, TextStyle::new(14.0, 400.0))
                            .key("pw")
                            .single_line()
                            .secure()
                            .label("Password")
                            .size(160.0, 24.0)
                            .on_edit(|s: &mut State| &mut s.pw),
                    ),
            )
    }

    let mut rt = Runtime::new(
        State { pw: TextEdit::default(), pw_root: TextEdit::default() },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let items = items_json(&rt);
    assert_eq!(find_key(&items, "jp")["lg"], "ja");
    assert_eq!(find_key(&items, "pw-root").get("lg"), None, "secure input omits scrubbed own lang");
    assert_eq!(find_key(&items, "region-jp")["lg"], "ja");
    assert_eq!(find_key(&items, "same").get("lg"), None, "inherited lang is omitted");
    assert_eq!(find_key(&items, "fr")["lg"], "fr");
    assert_eq!(find_key(&items, "reset")["lg"], "", "explicit clear resets container lang");
    assert_eq!(find_key(&items, "pw")["lg"], "", "secure input resets inherited container lang");
}

#[test]
fn mirror_blocks_inline_and_flow_merging_across_lang_and_splits_span_lang() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .size(400.0, 200.0)
            .child(
                row()
                    .size(300.0, 32.0)
                    .child(text("Hello ").key("inl-a").lang("en"))
                    .child(text("世界").key("inl-b").lang("ja")),
            )
            .child(
                row()
                    .key("flow-wrap")
                    .size(300.0, 32.0)
                    .child(text("one").key("flow-0").lang("en"))
                    .child(text("deux").key("flow-1").lang("fr")),
            )
            .child(
                text("Hello monde")
                    .key("span-txt")
                    .span_lang(6..11, "fr"),
            )
    }

    let mut rt = Runtime::new((), view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let items = items_json(&rt);
    assert_eq!(find_key(&items, "inl-a")["lg"], "en");
    assert_eq!(find_key(&items, "inl-b")["lg"], "ja");
    assert_eq!(find_key(&items, "flow-0")["lg"], "en");
    assert_eq!(find_key(&items, "flow-1")["lg"], "fr");
    assert_eq!(
        find_key(&items, "span-txt")["u"],
        json!([{ "t": "Hello " }, { "t": "monde", "lg": "fr" }])
    );
}

#[test]
fn web_mirror_exposes_mark_role_and_marked_text_highlight_runs() {
    use crate::{Color, TextHighlight};

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .size(400.0, 200.0)
            .child(col().key("mark-box").role("mark").child(text("boxed")))
            .child(text("leaf").key("mark-leaf").role("mark"))
            .child(
                text("Hello world!")
                    .key("marked")
                    .text_highlight(TextHighlight::new(6..11, Color::WHITE).mark(true)),
            )
            .child(
                text("Plain hit")
                    .key("unmarked")
                    .text_highlight(TextHighlight::new(0..5, Color::WHITE)),
            )
    }

    let mut rt = Runtime::new((), view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let items = items_json(&rt);
    assert_eq!(find_key(&items, "mark-box")["o"], "mark");
    assert_eq!(find_key(&items, "mark-leaf")["o"], "mark");
    assert_eq!(
        find_key(&items, "marked")["u"],
        json!([{ "t": "Hello " }, { "t": "world", "mk": true }, { "t": "!" }])
    );
    assert_eq!(find_key(&items, "unmarked")["t"], "Plain hit");
    assert_eq!(find_key(&items, "unmarked").get("u"), None);
}

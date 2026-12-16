//! Headless accessibility tests for `El::lang` and `El::span_lang` across AccessKit and
//! `accessibility_json()`.

use rune_a11y::Role;
use serde_json::Value;

use crate::{Cx, El, Env, Runtime, TextEdit, TextStyle, col, text, text_input};

fn find<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find(c, key))
}

#[test]
fn accessibility_exposes_inherited_language_and_omits_cleared_or_secure() {
    struct State {
        pw: TextEdit,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .size(400.0, 240.0)
            .child(text("山田太郎").key("jp").lang("ja"))
            .child(
                col()
                    .lang("fr")
                    .child(text("Bonjour").key("fr-child"))
                    .child(text("Default").key("cleared").lang(""))
                    .child(text("Hidden").key("sec").secure())
                    .child(
                        text_input(&s.pw, TextStyle::new(14.0, 400.0))
                            .key("pw")
                            .single_line()
                            .secure()
                            .size(160.0, 24.0)
                            .on_edit(|s: &mut State| &mut s.pw),
                    ),
            )
    }

    let mut rt = Runtime::new(State { pw: TextEdit::default() }, view, (400.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let json = rt.accessibility_json();
    assert_eq!(find(&json, "jp").unwrap()["language"], "ja");
    assert_eq!(find(&json, "fr-child").unwrap()["language"], "fr");
    assert_eq!(find(&json, "cleared").unwrap().get("language"), None);
    assert_eq!(find(&json, "pw").and_then(|v| v.get("language")), None);
    assert_eq!(find(&json, "sec").and_then(|v| v.get("language")), None);
}

#[test]
fn span_lang_splits_selectable_text_runs_with_language_attribute() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(400.0, 80.0).child(
            text("Hello monde ok")
                .key("mixed")
                .selectable(true)
                .span_lang(6..11, "fr"),
        )
    }

    let mut rt = Runtime::new((), view, (400.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let tree = rt.accessibility_tree();
    let runs: Vec<(&str, Option<&str>)> = tree
        .nodes
        .iter()
        .filter(|(_, n)| n.role() == Role::TextRun)
        .map(|(_, n)| (n.value().unwrap_or_default(), n.language()))
        .collect();
    assert_eq!(runs, vec![("Hello ", None), ("monde", Some("fr")), (" ok", None)]);
}

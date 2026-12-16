//! Headless accessibility tests for `El::lang` and `El::span_lang` across AccessKit and
//! `accessibility_json()`.

use rune_a11y::{A11yTree, NodeRef, NoopChangeHandler, Role};
use serde_json::Value;

use crate::{Cx, El, Env, Runtime, TextEdit, TextStyle, col, el, text, text_input};

fn find<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find(c, key))
}

fn find_ref<'a>(node: NodeRef<'a>, key: &str) -> Option<NodeRef<'a>> {
    if node.author_id() == Some(key) {
        return Some(node);
    }
    node.children().find_map(|c| find_ref(c, key))
}

#[test]
fn accessibility_exposes_inherited_language_and_omits_cleared_or_secure() {
    struct State {
        pw: TextEdit,
        fr: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut region = col()
            .key("fr-region")
            .role("region")
            .label("FR")
            .size(360.0, 200.0)
            .child(text("Bonjour").key("fr-child"))
            .child(text("Default").key("cleared").lang(""))
            .child(el().lang("").child(text("Nested").key("nested-cleared")))
            .child(text("Hidden").key("sec").secure())
            .child(
                text_input(&s.pw, TextStyle::new(14.0, 400.0))
                    .key("pw")
                    .single_line()
                    .secure()
                    .label("Password")
                    .size(160.0, 24.0)
                    .on_edit(|s: &mut State| &mut s.pw),
            );
        if s.fr {
            region = region.lang("fr");
        }
        col()
            .size(400.0, 240.0)
            .child(text("山田太郎").key("jp").lang("ja"))
            .child(region)
    }

    let mut rt = Runtime::new(
        State { pw: TextEdit::default(), fr: true },
        view,
        (400.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let json = rt.accessibility_json();
    assert_eq!(find(&json, "jp").unwrap()["language"], "ja");
    assert_eq!(find(&json, "fr-region").unwrap()["language"], "fr");
    assert_eq!(find(&json, "fr-child").unwrap()["language"], "fr");
    assert_eq!(find(&json, "cleared").unwrap().get("language"), None);
    assert_eq!(find(&json, "nested-cleared").unwrap().get("language"), None);
    assert_eq!(find(&json, "pw").and_then(|v| v.get("language")), None);
    assert_eq!(find(&json, "sec").and_then(|v| v.get("language")), None);

    // Resolved native NodeRef::language() must not inherit "fr" across .lang("") or .secure().
    rt.a11y_activate("Lang");
    let initial = rt.a11y_update().expect("initial a11y tree");
    let mut resolved = A11yTree::new(initial, true);
    let root = resolved.root();
    assert_eq!(find_ref(root, "fr-region").unwrap().language(), Some("fr"));
    assert_eq!(find_ref(root, "fr-child").unwrap().language(), Some("fr"));
    assert_eq!(find_ref(root, "cleared").unwrap().data().language(), Some(""));
    assert_eq!(find_ref(root, "cleared").unwrap().language(), None);
    assert_eq!(find_ref(root, "nested-cleared").unwrap().language(), None);
    assert_eq!(find_ref(root, "pw").unwrap().data().language(), Some(""));
    assert_eq!(find_ref(root, "pw").unwrap().language(), None);
    assert_eq!(find_ref(root, "sec").and_then(|n| n.language()), None);

    // Dropping the ancestor's lang removes the now-redundant "" reset markers incrementally.
    rt.update(|s, _| s.fr = false);
    rt.frame(1.0 / 60.0);
    let upd = rt.a11y_update().expect("dropping ancestor lang updates reset markers");
    resolved.apply_update(upd, &mut NoopChangeHandler);
    let root = resolved.root();
    assert_eq!(find_ref(root, "fr-region").unwrap().language(), None);
    assert_eq!(find_ref(root, "fr-child").unwrap().language(), None);
    assert_eq!(find_ref(root, "cleared").unwrap().data().language(), None);
    assert_eq!(find_ref(root, "cleared").unwrap().language(), None);
    assert_eq!(find_ref(root, "pw").unwrap().data().language(), None);
    assert_eq!(find_ref(root, "pw").unwrap().language(), None);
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

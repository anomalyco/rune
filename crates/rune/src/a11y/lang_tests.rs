//! Headless accessibility tests for `El::lang` and `El::span_lang` across AccessKit and
//! `accessibility_json()`.

use rune_a11y::{A11yTree, NodeRef, NoopChangeHandler, Role};
use rune_json::Value;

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

#[test]
fn mark_role_and_marked_text_highlights_split_runs_and_update_incrementally() {
    use crate::{Color, TextHighlight};

    fn view(range: &std::ops::Range<usize>, _: &mut Cx<std::ops::Range<usize>>) -> El {
        col()
            .size(400.0, 200.0)
            .child(el().key("mark-box").role("mark").child(text("boxed")))
            .child(text("leaf").key("mark-leaf").role("mark"))
            .child(
                text("Hello world ok")
                    .key("para")
                    .text_highlight(TextHighlight::new(range.clone(), Color::WHITE).mark(true))
                    .text_highlight(TextHighlight::caret(2, Color::WHITE).mark(true)),
            )
            .child(
                text("Paint only")
                    .key("paint")
                    .text_highlight(TextHighlight::new(0..5, Color::WHITE)),
            )
            .child(
                text("Secret hit")
                    .key("sec")
                    .secure()
                    .text_highlight(TextHighlight::new(0..6, Color::WHITE).mark(true)),
            )
    }

    let mut rt = Runtime::new(6..11, view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let json = rt.accessibility_json();
    assert_eq!(find(&json, "mark-box").unwrap()["role"], "mark");
    assert_eq!(find(&json, "mark-leaf").unwrap()["role"], "mark");

    rt.a11y_activate("Mark");
    let mut tree = A11yTree::new(rt.a11y_update().expect("initial a11y tree"), true);
    let para_runs = |t: &A11yTree| -> Vec<(String, bool)> {
        find_ref(t.root(), "para")
            .expect("para node")
            .children()
            .filter(|c| c.role() == Role::TextRun)
            .map(|c| (c.data().value().unwrap_or_default().to_owned(), c.data().is_highlighted()))
            .collect()
    };
    assert_eq!(find_ref(tree.root(), "mark-box").unwrap().role(), Role::Mark);
    assert_eq!(find_ref(tree.root(), "mark-leaf").unwrap().role(), Role::Mark);
    assert_eq!(
        para_runs(&tree),
        vec![("Hello ".into(), false), ("world".into(), true), (" ok".into(), false)]
    );
    assert!(
        find_ref(tree.root(), "paint").unwrap().children().all(|c| !c.data().is_highlighted()),
        "paint-only TextHighlight must not mark accessibility runs"
    );
    assert!(
        find_ref(tree.root(), "sec").is_none_or(|n| n.children().all(|c| !c.data().is_highlighted())),
        "secure text must never expose highlighted runs"
    );

    rt.update(|s, _| *s = 0..5);
    rt.frame(1.0 / 60.0);
    let update = rt.a11y_update().expect("moving marked highlight updates a11y tree");
    tree.apply_update(update, &mut NoopChangeHandler);
    assert_eq!(
        para_runs(&tree),
        vec![("Hello".into(), true), (" world ok".into(), false)]
    );
}

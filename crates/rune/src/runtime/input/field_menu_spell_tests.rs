//! Regression tests verifying `field_menu_pick` re-checks `.secure()`, `El::spellcheck_skip`,
//! and atomic `Mark::Pill` exclusions before executing cached spelling actions (`learn-spelling`
//! and `suggestion-*`) if the field changed while its context menu was open.

use std::ops::Range;

use super::FieldMenu;
use crate::{Cx, El, Env, Key, KeyEvent, Runtime, TextEdit, TextStyle, col, text_input};

fn style() -> TextStyle {
    TextStyle::new(14.0, 400.0).lh(20.0)
}

fn fake_checker(s: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(pos) = s[from..].find("wrnog") {
        let start = from + pos;
        let end = start + "wrnog".len();
        out.push((start, end));
        from = end;
    }
    out
}

struct State {
    edit: TextEdit,
    secure_field: bool,
    secure_parent: bool,
    skip: Vec<Range<usize>>,
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    let mut field = text_input(&s.edit, style())
        .key("field")
        .label("Field")
        .w(360.0)
        .h(60.0)
        .spellcheck(true)
        .spellcheck_skip(s.skip.clone())
        .on_edit(|s: &mut State| &mut s.edit);
    if s.secure_field {
        field = field.secure();
    }
    let mut root = col().size(400.0, 100.0);
    if s.secure_parent {
        root = root.secure();
    }
    root.child(field)
}

fn make_runtime() -> Runtime<State> {
    let mut edit = TextEdit::new("Hello wrnog world").rich();
    edit.focused = true;
    edit.set_selection(6, 11);
    let mut rt = Runtime::new(
        State {
            edit,
            secure_field: false,
            secure_parent: false,
            skip: Vec::new(),
        },
        view,
        (400.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt
}

fn field_path(rt: &Runtime<State>) -> String {
    rt.tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("field"))
        .expect("field node")
        .path
        .as_str()
        .to_owned()
}

fn pick_cached_suggestion(rt: &mut Runtime<State>, path: &str) {
    let cached = FieldMenu {
        path: path.into(),
        word: Some((6, 11, "wrnog".into())),
        suggestions: vec!["wrong".into()].into_boxed_slice(),
        toggle: None,
        languages: None,
        custom_pick: None,
    };
    let (core, mut app) = rt.split_mut();
    let mut tx = core.transaction(&app);
    core.field_menu_pick(&mut app, cached, "suggestion-0", &mut tx);
}

#[test]
fn field_menu_pick_rechecks_secure_and_skip_before_learn_spelling() {
    let _guard = crate::spell::with_test_misspelled(fake_checker);
    let mut rt = make_runtime();

    let open_and_check_rejected = |rt: &mut Runtime<State>, mutate: fn(&mut State), label: &str| {
        rt.state.secure_field = false;
        rt.state.secure_parent = false;
        rt.state.skip.clear();
        rt.state.edit = TextEdit::new("Hello wrnog world").rich();
        rt.state.edit.focused = true;
        rt.state.edit.set_selection(6, 11);
        rt.invalidate();
        rt.frame(1.0 / 60.0);

        rt.key(KeyEvent::from(Key::ContextMenu));
        rt.frame(1.0 / 60.0);
        assert!(
            rt.popup_menu().is_some_and(|m| m.find("learn-spelling").is_some()),
            "{label}: expected Learn Spelling before mutation"
        );

        mutate(&mut rt.state);
        rt.invalidate();
        rt.frame(1.0 / 60.0);

        let learns_before = crate::spell::thread_learn_count();
        rt.resolve_popup(Some("learn-spelling")).expect("resolve open field menu");
        assert_eq!(
            crate::spell::thread_learn_count(),
            learns_before,
            "{label}: Learn Spelling must not run after field changed while menu was open"
        );
    };

    open_and_check_rejected(&mut rt, |s| s.secure_parent = true, "ancestor secure");
    open_and_check_rejected(&mut rt, |s| s.secure_field = true, "field secure");
    open_and_check_rejected(&mut rt, |s| s.skip = vec![6..11], "spellcheck_skip");
    open_and_check_rejected(
        &mut rt,
        |s| {
            s.edit.replace_with_pill(6..11, "tag:wrnog", "wrnog");
        },
        "pill replacement",
    );

    // Positive control: unchanged, non-secure, un-excluded range executes Learn Spelling.
    rt.state.secure_field = false;
    rt.state.secure_parent = false;
    rt.state.skip.clear();
    rt.state.edit = TextEdit::new("Hello wrnog world").rich();
    rt.state.edit.focused = true;
    rt.state.edit.set_selection(6, 11);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent::from(Key::ContextMenu));
    rt.frame(1.0 / 60.0);
    let learns_before = crate::spell::thread_learn_count();
    rt.resolve_popup(Some("learn-spelling")).expect("resolve valid field menu");
    assert_eq!(
        crate::spell::thread_learn_count(),
        learns_before + 1,
        "valid un-excluded range must execute Learn Spelling"
    );
}

#[test]
fn field_menu_pick_rechecks_secure_and_skip_before_suggestion_replace() {
    let _guard = crate::spell::with_test_misspelled(fake_checker);
    let mut rt = make_runtime();
    let path = field_path(&rt);

    // 1. Ancestor becomes `.secure()` while menu is open -> suggestion rejected.
    rt.state.secure_parent = true;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    pick_cached_suggestion(&mut rt, &path);
    assert_eq!(rt.state.edit.text, "Hello wrnog world");

    // 2. Field becomes `.secure()` while menu is open -> suggestion rejected.
    rt.state.secure_parent = false;
    rt.state.secure_field = true;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    pick_cached_suggestion(&mut rt, &path);
    assert_eq!(rt.state.edit.text, "Hello wrnog world");

    // 3. Target range becomes excluded via `El::spellcheck_skip` -> suggestion rejected.
    rt.state.secure_field = false;
    rt.state.skip = vec![6..11];
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    pick_cached_suggestion(&mut rt, &path);
    assert_eq!(rt.state.edit.text, "Hello wrnog world");

    // 4. Target range becomes an atomic `Mark::Pill` -> suggestion rejected.
    rt.state.skip.clear();
    rt.state.edit.replace_with_pill(6..11, "tag:wrnog", "wrnog");
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    pick_cached_suggestion(&mut rt, &path);
    assert_eq!(rt.state.edit.text, "Hello wrnog world");

    // 5. Positive control: non-secure, un-excluded range accepts the cached suggestion.
    rt.state.edit = TextEdit::new("Hello wrnog world");
    rt.state.edit.focused = true;
    rt.state.edit.set_selection(6, 11);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    pick_cached_suggestion(&mut rt, &path);
    assert_eq!(rt.state.edit.text, "Hello wrong world");
}

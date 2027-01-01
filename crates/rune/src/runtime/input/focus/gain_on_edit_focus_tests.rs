//! Regression tests for keeping focus when a focused `text_input` gains `on_edit` (#13915).

use super::*;
use crate::{
    Cx, El, Env, Key, KeyEvent, Mods, TextEdit, TextStyle, Tracked, col, el, region_with,
    text_input,
};

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.core()
        .focused_index()
        .and_then(|i| rt.core().tree.node(i).key.as_deref().map(str::to_owned))
}

#[test]
fn focused_text_input_keeps_focus_and_accepts_typing_when_gaining_on_edit() {
    #[derive(Default)]
    struct S {
        ready: bool,
        edit: TextEdit,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let placeholder = TextEdit::default();
        let field = text_input(
            if s.ready { &s.edit } else { &placeholder },
            TextStyle::new(14.0, 400.0),
        )
        .key("field")
        .size(160.0, 28.0)
        .focusable(true);
        if s.ready {
            field.on_edit(|s: &mut S| &mut s.edit)
        } else {
            field
        }
    }

    for ring in [true, false] {
        let mut rt = Runtime::new(S::default(), view, (240.0, 80.0), Env::new(false, 1.0));
        rt.frame(0.0);

        rt.update(|_, tx| tx.focus("field", ring));
        rt.frame(0.0);
        assert_eq!(focused_key(&rt).as_deref(), Some("field"));
        assert!(rt.elements().iter().any(|e| e.focused && e.key.as_deref() == Some("field")));
        assert!(!rt.state.edit.focused);

        rt.update(|s, _| s.ready = true);
        rt.frame(0.0);
        assert_eq!(focused_key(&rt).as_deref(), Some("field"));
        assert!(rt.state.edit.focused, "newly bound TextEdit must be marked focused");
        assert!(rt.elements().iter().any(|e| e.focused && e.key.as_deref() == Some("field")));
        assert!(
            rt.core().focused_input().is_some_and(|i| i.edit.focused),
            "committed node InputSpec snapshot must be synced to focused",
        );
        assert_eq!(rt.core().kbd.focus.keyboard(), ring);

        rt.key(KeyEvent { key: Key::Text("hi".into()), mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.edit.text, "hi");
        assert!(rt.state.edit.focused);

        // Once bound, clearing `edit.focused` on a later commit still drops focus.
        rt.update(|s, _| s.edit.focused = false);
        rt.frame(1.0 / 60.0);
        assert!(!rt.state.edit.focused);
        assert_eq!(focused_key(&rt), None);
    }
}

#[test]
fn focused_text_input_gaining_on_edit_drops_when_ineligible_or_blurred() {
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum Case {
        Blur,
        Disable,
        Hide,
        Unmount,
        OptOut,
        DisableParent,
        HideParent,
    }

    struct S {
        ready: bool,
        case: Case,
        edit: TextEdit,
    }

    fn view(s: &S, cx: &mut Cx<S>) -> El {
        cx.no_focus_rescue();
        let placeholder = TextEdit::default();
        let unmounted = s.ready && s.case == Case::Unmount;
        col()
            .key("wrap")
            .size(240.0, 80.0)
            .disabled(s.ready && s.case == Case::DisableParent)
            .hidden(s.ready && s.case == Case::HideParent)
            .children((!unmounted).then(|| {
                let field = text_input(
                    if s.ready { &s.edit } else { &placeholder },
                    TextStyle::new(14.0, 400.0),
                )
                .key("field")
                .size(160.0, 28.0)
                .focusable(!(s.ready && s.case == Case::OptOut))
                .disabled(s.ready && s.case == Case::Disable)
                .hidden(s.ready && s.case == Case::Hide);
                if s.ready {
                    field.on_edit(|s: &mut S| &mut s.edit)
                } else {
                    field
                }
            }))
    }

    for case in [
        Case::Blur,
        Case::Disable,
        Case::Hide,
        Case::Unmount,
        Case::OptOut,
        Case::DisableParent,
        Case::HideParent,
    ] {
        let mut rt = Runtime::new(
            S { ready: false, case, edit: TextEdit::default() },
            view,
            (240.0, 80.0),
            Env::new(false, 1.0),
        );
        rt.frame(0.0);
        rt.update(|_, tx| tx.focus("field", true));
        rt.frame(0.0);
        assert_eq!(focused_key(&rt).as_deref(), Some("field"), "{case:?}");

        rt.update(|s, tx| {
            s.ready = true;
            if case == Case::Blur {
                tx.blur();
            }
        });
        rt.frame(0.0);
        assert_eq!(focused_key(&rt), None, "{case:?} must drop focus");
        assert!(rt.core().kbd.focus.path().is_none(), "{case:?}");
        assert!(!rt.state.edit.focused, "{case:?} must not mark TextEdit focused");
    }
}

#[test]
fn unfocused_text_input_gaining_on_edit_does_not_steal_focus() {
    #[derive(Default)]
    struct S {
        ready: bool,
        edit: TextEdit,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let placeholder = TextEdit::default();
        let field = text_input(
            if s.ready { &s.edit } else { &placeholder },
            TextStyle::new(14.0, 400.0),
        )
        .key("field")
        .size(160.0, 28.0)
        .focusable(true);
        let field = if s.ready { field.on_edit(|s: &mut S| &mut s.edit) } else { field };
        col().size(240.0, 80.0).children([
            field,
            el().key("other").size(80.0, 28.0).focusable(true),
        ])
    }

    // Nothing focused.
    let mut rt = Runtime::new(S::default(), view, (240.0, 80.0), Env::new(false, 1.0));
    rt.frame(0.0);
    rt.update(|s, _| s.ready = true);
    rt.frame(0.0);
    assert_eq!(focused_key(&rt), None);
    assert!(!rt.state.edit.focused);

    // Sibling focused.
    let mut rt = Runtime::new(S::default(), view, (240.0, 80.0), Env::new(false, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("other", true));
    rt.frame(0.0);
    rt.update(|s, _| s.ready = true);
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("other"));
    assert!(!rt.state.edit.focused);

    // Field focused, but an explicit focus request moves to the sibling in the same commit.
    let mut rt = Runtime::new(S::default(), view, (240.0, 80.0), Env::new(false, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("field", true));
    rt.frame(0.0);
    rt.update(|s, tx| {
        s.ready = true;
        tx.focus("other", true);
    });
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("other"));
    assert!(!rt.state.edit.focused);
}

#[test]
fn focused_text_input_in_region_keeps_focus_when_gaining_on_edit() {
    #[derive(Default)]
    struct S {
        ready: bool,
        edit: TextEdit,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        region_with("pane", s.ready, || {
            let placeholder = TextEdit::default();
            let field = text_input(
                if s.ready { &s.edit } else { &placeholder },
                TextStyle::new(14.0, 400.0),
            )
            .key("field")
            .size(160.0, 28.0)
            .focusable(true);
            let field = if s.ready { field.on_edit(|s: &mut S| &mut s.edit) } else { field };
            col().size(200.0, 40.0).child(field)
        })
    }

    let mut rt = Runtime::new(S::default(), view, (240.0, 80.0), Env::new(false, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("field", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("field"));

    rt.update(|s, _| s.ready = true);
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("field"));
    assert!(rt.state.edit.focused);
    assert!(rt.core().focused_input().is_some_and(|i| i.edit.focused));

    rt.key(KeyEvent { key: Key::Text("ok".into()), mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.edit.text, "ok");
}

#[test]
fn focused_tracked_text_input_gaining_on_edit_bumps_version_once() {
    struct S {
        ready: bool,
        edit: Tracked<TextEdit>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        region_with("pane", s.ready, || {
            let placeholder = TextEdit::default();
            let field = text_input(
                if s.ready { &s.edit } else { &placeholder },
                TextStyle::new(14.0, 400.0),
            )
            .key("field")
            .size(160.0, 28.0)
            .focusable(true);
            let field = if s.ready { field.on_edit(|s: &mut S| &mut *s.edit) } else { field };
            col().size(200.0, 40.0).child(field)
        })
    }

    let mut rt = Runtime::new(
        S { ready: false, edit: Tracked::new(TextEdit::new("draft")) },
        view,
        (240.0, 80.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("field", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("field"));

    let before = Tracked::version(&rt.state.edit);
    rt.update(|s, _| s.ready = true);
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("field"));
    assert!(rt.state.edit.focused);
    assert_eq!(
        Tracked::version(&rt.state.edit) - before,
        1,
        "gaining on_edit must mutably borrow Tracked<TextEdit> only once to sync focus",
    );
}

#[test]
fn focused_non_input_replaced_by_bound_text_input_does_not_keep_focus() {
    #[derive(Default)]
    struct S {
        ready: bool,
        edit: TextEdit,
    }

    fn view(s: &S, cx: &mut Cx<S>) -> El {
        cx.no_focus_rescue();
        if s.ready {
            text_input(&s.edit, TextStyle::new(14.0, 400.0))
                .key("field")
                .size(160.0, 28.0)
                .on_edit(|s: &mut S| &mut s.edit)
        } else {
            el().key("field").size(160.0, 28.0).focusable(true)
        }
    }

    let mut rt = Runtime::new(S::default(), view, (240.0, 80.0), Env::new(false, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("field", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("field"));

    rt.update(|s, _| s.ready = true);
    rt.frame(0.0);
    assert_eq!(focused_key(&rt), None);
    assert!(!rt.state.edit.focused);
}

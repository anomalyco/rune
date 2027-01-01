//! Regression tests for `Tx::focus` on a `text_input` inside a reused `region` / `region_with`
//! across `settle_reads_and_focus` re-measurement (#13885).

use super::*;
use crate::{
    Cx, El, Env, Key, KeyEvent, Mods, TextEdit, TextStyle, Tracked, col, el, region, region_with,
    text_input,
};

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.core()
        .focused_index()
        .and_then(|i| rt.core().tree.node(i).key.as_deref().map(str::to_owned))
}

#[test]
fn tx_focus_on_text_input_in_reused_region_keeps_focus_and_accepts_typing() {
    fn view(edit: &TextEdit, _: &mut Cx<TextEdit>) -> El {
        region("editor", || {
            text_input(edit, TextStyle::new(14.0, 400.0))
                .key("editor")
                .size(180.0, 28.0)
                .on_edit(|edit: &mut TextEdit| edit)
        })
    }

    let mut rt = Runtime::new(TextEdit::new("draft"), view, (240.0, 120.0), Env::new(false, 1.0));
    rt.frame(0.0);
    assert!(!rt.state.focused);

    rt.update(|_, tx| tx.focus("editor", true));
    rt.frame(0.0);
    assert!(rt.state.focused, "live TextEdit must stay focused after commit");
    assert_eq!(focused_key(&rt).as_deref(), Some("editor"));
    assert!(rt.elements().iter().any(|e| e.focused), "element snapshot must report focused");
    assert!(
        rt.core().focused_input().is_some_and(|i| i.edit.focused),
        "committed node InputSpec snapshot must be synced to focused",
    );

    // Subsequent unrelated commit and typing keep focus and edit the live model.
    rt.update(|_, _| {});
    rt.frame(1.0 / 60.0);
    assert!(rt.state.focused);
    assert_eq!(focused_key(&rt).as_deref(), Some("editor"));

    rt.key(KeyEvent { key: Key::Text("!".into()), mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.text, "draft!");
    assert!(rt.state.focused);
    // Clearing `focused` on a later commit still drops focus.
    rt.update(|edit, _| edit.focused = false);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.focused);
    assert_eq!(focused_key(&rt), None);
}

#[test]
fn tx_focus_on_nested_text_input_in_reused_region_keeps_focus_and_accepts_typing() {
    fn view(edit: &TextEdit, _: &mut Cx<TextEdit>) -> El {
        col().key("root").size(240.0, 120.0).child(region("pane", || {
            col().size(200.0, 40.0).child(
                text_input(edit, TextStyle::new(14.0, 400.0))
                    .key("editor")
                    .size(180.0, 28.0)
                    .on_edit(|edit: &mut TextEdit| edit),
            )
        }))
    }

    let mut rt = Runtime::new(TextEdit::new("draft"), view, (240.0, 120.0), Env::new(false, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("editor", true));
    rt.frame(0.0);
    assert!(rt.state.focused);
    assert_eq!(focused_key(&rt).as_deref(), Some("editor"));
    assert!(rt.elements().iter().any(|e| e.focused));

    rt.update(|_, _| {});
    rt.frame(1.0 / 60.0);
    assert!(rt.state.focused);
    assert_eq!(focused_key(&rt).as_deref(), Some("editor"));

    rt.key(KeyEvent { key: Key::Text("!".into()), mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.text, "draft!");
    assert!(rt.state.focused);
}

#[test]
fn tx_focus_in_reused_region_respects_callback_clearing_focused_or_blurring() {
    #[derive(Clone, Copy)]
    enum Action {
        ClearFlag,
        Blur,
    }
    struct S {
        edit: TextEdit,
        action: Action,
    }

    fn view(s: &S, cx: &mut Cx<S>) -> El {
        cx.no_focus_rescue();
        region("editor", || {
            text_input(&s.edit, TextStyle::new(14.0, 400.0))
                .key("editor")
                .size(180.0, 28.0)
                .on_edit(|s: &mut S| &mut s.edit)
                .on_focus_change(|s: &mut S, focused, tx| {
                    if focused {
                        match s.action {
                            Action::ClearFlag => s.edit.focused = false,
                            Action::Blur => tx.blur(),
                        }
                    }
                })
        })
    }

    for action in [Action::ClearFlag, Action::Blur] {
        let mut rt = Runtime::new(
            S { edit: TextEdit::new("draft"), action },
            view,
            (240.0, 120.0),
            Env::new(false, 1.0),
        );
        rt.frame(0.0);
        rt.update(|_, tx| tx.focus("editor", true));
        rt.frame(0.0);
        assert!(!rt.state.edit.focused, "callback must be able to reject focus in the same commit");
        assert_eq!(focused_key(&rt), None);
        assert!(rt.core().kbd.focus.path().is_none());
    }
}

#[test]
fn tx_focus_in_reused_region_drops_when_callback_disables_hides_or_unmounts() {
    #[derive(Clone, Copy, PartialEq, Eq, Hash)]
    enum Action {
        Disable,
        Hide,
        Unmount,
    }
    struct S {
        edit: TextEdit,
        action: Action,
        triggered: bool,
    }

    fn view(s: &S, cx: &mut Cx<S>) -> El {
        cx.no_focus_rescue();
        let disabled = s.triggered && s.action == Action::Disable;
        let hidden = s.triggered && s.action == Action::Hide;
        let unmounted = s.triggered && s.action == Action::Unmount;
        col().key("root").size(240.0, 120.0).children((!unmounted).then(|| {
            region_with("editor-pane", (disabled, hidden), || {
                col().size(200.0, 40.0).child(
                    text_input(&s.edit, TextStyle::new(14.0, 400.0))
                        .key("editor")
                        .size(180.0, 28.0)
                        .disabled(disabled)
                        .hidden(hidden)
                        .on_edit(|s: &mut S| &mut s.edit)
                        .on_focus_change(|s: &mut S, focused, _| {
                            if focused {
                                s.triggered = true;
                            }
                        }),
                )
            })
        }))
    }

    for action in [Action::Disable, Action::Hide, Action::Unmount] {
        let mut rt = Runtime::new(
            S { edit: TextEdit::new("draft"), action, triggered: false },
            view,
            (240.0, 120.0),
            Env::new(false, 1.0),
        );
        rt.frame(0.0);
        rt.update(|_, tx| tx.focus("editor", true));
        rt.frame(0.0);
        assert!(rt.state.triggered);
        assert_eq!(focused_key(&rt), None);
        assert!(rt.core().kbd.focus.path().is_none());
    }
}

#[test]
fn tx_focus_in_reused_region_drops_when_ancestor_becomes_disabled_or_hidden() {
    struct S {
        edit: TextEdit,
        disable_parent: bool,
        hide_parent: bool,
        mode_hide: bool,
    }

    fn view(s: &S, cx: &mut Cx<S>) -> El {
        cx.no_focus_rescue();
        el().key("wrap")
            .size(240.0, 120.0)
            .disabled(s.disable_parent)
            .hidden(s.hide_parent)
            .child(region("editor", || {
                text_input(&s.edit, TextStyle::new(14.0, 400.0))
                    .key("editor")
                    .size(180.0, 28.0)
                    .on_edit(|s: &mut S| &mut s.edit)
                    .on_focus_change(|s: &mut S, focused, _| {
                        if focused {
                            if s.mode_hide {
                                s.hide_parent = true;
                            } else {
                                s.disable_parent = true;
                            }
                        }
                    })
            }))
    }

    for mode_hide in [false, true] {
        let mut rt = Runtime::new(
            S { edit: TextEdit::new("draft"), disable_parent: false, hide_parent: false, mode_hide },
            view,
            (240.0, 120.0),
            Env::new(false, 1.0),
        );
        rt.frame(0.0);
        rt.update(|_, tx| tx.focus("editor", true));
        rt.frame(0.0);
        assert_eq!(focused_key(&rt), None);
        assert!(rt.core().kbd.focus.path().is_none());
        assert!(!rt.state.edit.focused);
    }
}

#[test]
fn tx_focus_on_tracked_text_input_in_region_does_not_double_bump_version() {
    struct S {
        edit: Tracked<TextEdit>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        region("tracked-editor", || {
            col().size(200.0, 40.0).child(
                text_input(&s.edit, TextStyle::new(14.0, 400.0))
                    .key("editor")
                    .size(180.0, 28.0)
                    .on_edit(|s: &mut S| &mut *s.edit),
            )
        })
    }

    let mut rt = Runtime::new(
        S { edit: Tracked::new(TextEdit::new("draft")) },
        view,
        (240.0, 120.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    let before = Tracked::version(&rt.state.edit);
    rt.update(|_, tx| tx.focus("editor", true));
    rt.frame(0.0);
    assert!(rt.state.edit.focused);
    assert_eq!(focused_key(&rt).as_deref(), Some("editor"));
    assert_eq!(
        Tracked::version(&rt.state.edit) - before,
        1,
        "revalidation must not mutably borrow a Tracked<TextEdit> whose snapshot is already focused",
    );
}

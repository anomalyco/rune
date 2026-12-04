//! Tests for [`Cx::no_focus_rescue`]: ending keyboard focus with the control that held it
//! instead of rescuing focus onto a surviving neighbour.

use crate::edit::TextEdit;
use crate::{
    App, AppSpec, Cx, El, Env, Key, KeyEvent, Mods, Runtime, SharedWindowSpec, TextStyle, Tx, col,
    el, memo, text_input,
};

fn button(key: &str) -> El {
    el().key(key).size(80.0, 30.0).role("button").focusable(true)
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn send_key<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    rt.frame(0.0);
}

#[test]
fn default_without_no_focus_rescue_still_rescues_to_neighbour() {
    struct State {
        panel: bool,
        disabled: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .size(160.0, 80.0)
            .children(s.panel.then(|| button("apply").disabled(s.disabled)))
            .child(button("status"))
    }

    let mut rt = Runtime::new(State { panel: true, disabled: false }, view, (160.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("apply", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("apply"));

    rt.update(|s, tx| {
        tx.instant();
        s.panel = false;
    });
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("status"), "default focus rescue moves to neighbour on removal");

    let mut rt = Runtime::new(State { panel: true, disabled: false }, view, (160.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("apply", true));
    rt.frame(0.0);
    rt.update(|s, _| s.disabled = true);
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("status"), "default focus rescue moves to neighbour on disabling");
}

#[test]
fn no_focus_rescue_ends_focus_on_removal_disabling_and_routes_keys_to_window() {
    #[derive(Default)]
    struct State {
        panel: bool,
        disabled: bool,
        ancestor_disabled: bool,
        status_presses: usize,
        window_keys: Vec<(String, Option<String>)>,
        focus_log: Vec<(&'static str, bool)>,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        cx.no_focus_rescue();
        col()
            .size(200.0, 120.0)
            .child(
                col()
                    .key("strip")
                    .size(200.0, 40.0)
                    .disabled(s.ancestor_disabled)
                    .on_focus_within_change(|st: &mut State, inside, _| st.focus_log.push(("strip", inside)))
                    .children(s.panel.then(|| {
                        button("apply")
                            .disabled(s.disabled)
                            .on_focus_change(|st: &mut State, f, _| st.focus_log.push(("apply", f)))
                    })),
            )
            .child(
                button("status")
                    .on_focus_change(|st: &mut State, f, _| st.focus_log.push(("status", f)))
                    .on_press(|st: &mut State| st.status_presses += 1),
            )
    }

    let make_rt = || {
        let mut spec = AppSpec::new(
            "cad",
            (200.0, 120.0),
            || State { panel: true, ..State::default() },
            view,
        );
        spec.on_key = Some(|s: &mut State, ev: &KeyEvent, tx: &mut Tx| {
            let label = match &ev.key {
                Key::Enter => "Enter".to_owned(),
                Key::Text(t) => t.clone(),
                _ => return false,
            };
            s.window_keys.push((label, tx.focused().map(str::to_owned)));
            true
        });
        let mut rt = App::new(spec)
            .tab_visits_controls(true)
            .headless_runtime((200.0, 120.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt
    };

    // 1. Removing the focused control ends focus cleanly and returns keys to the window.
    let mut rt = make_rt();
    rt.update(|_, tx| tx.focus("apply", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("apply"));
    rt.state.focus_log.clear();

    rt.update(|s, tx| {
        tx.instant();
        s.panel = false;
    });
    rt.frame(0.0);
    assert_eq!(focused_key(&rt), None, "removal must end focus instead of moving to status");
    assert!(!rt.has_focus());
    assert_eq!(
        rt.state.focus_log,
        [("apply", false), ("strip", false)],
        "leaving control and ancestor receive blur callbacks without focusing status",
    );

    send_key(&mut rt, Key::Text(" ".into()));
    send_key(&mut rt, Key::Enter);
    send_key(&mut rt, Key::Text("4".into()));
    assert_eq!(rt.state.status_presses, 0, "Space/Return must not activate unrelated status button");
    assert_eq!(
        rt.state.window_keys,
        [
            (" ".to_owned(), None),
            ("Enter".to_owned(), None),
            ("4".to_owned(), None),
        ],
        "window on_key receives keys unfocused after control leaves",
    );

    // Tab and Tx::focus still work normally after focus ended.
    send_key(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("status"), "Tab still enters surviving controls");
    rt.update(|_, tx| tx.blur());
    rt.frame(0.0);
    assert_eq!(focused_key(&rt), None);
    rt.update(|_, tx| tx.focus("status", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("status"), "Tx::focus still focuses controls");

    // 2. Disabling the focused control directly ends focus.
    let mut rt = make_rt();
    rt.update(|_, tx| tx.focus("apply", true));
    rt.frame(0.0);
    rt.update(|s, _| s.disabled = true);
    rt.frame(0.0);
    assert_eq!(focused_key(&rt), None, "disabling the focused control must end focus");
    assert!(!rt.has_focus());

    // 3. Disabling an ancestor of the focused control ends focus.
    let mut rt = make_rt();
    rt.update(|_, tx| tx.focus("apply", true));
    rt.frame(0.0);
    rt.update(|s, _| s.ancestor_disabled = true);
    rt.frame(0.0);
    assert_eq!(focused_key(&rt), None, "disabling an ancestor must end focus");
    assert!(!rt.has_focus());
}

#[test]
fn no_focus_rescue_ends_focus_for_text_field_removal_disabling_and_escape_blur() {
    struct State {
        show_field: bool,
        disabled: bool,
        field: TextEdit,
    }
    fn view(s: &State, cx: &mut Cx<State>) -> El {
        cx.no_focus_rescue();
        col()
            .size(200.0, 100.0)
            .children(s.show_field.then(|| {
                text_input(&s.field, TextStyle::new(14.0, 400.0))
                    .key("coord")
                    .size(160.0, 28.0)
                    .disabled(s.disabled)
                    .on_edit(|st: &mut State| &mut st.field)
            }))
            .child(button("status"))
    }

    // 1. Focused text field removed.
    let mut rt = Runtime::new(
        State { show_field: true, disabled: false, field: TextEdit::new("") },
        view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("coord", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("coord"));
    rt.update(|s, tx| {
        tx.instant();
        s.show_field = false;
    });
    rt.frame(0.0);
    assert_eq!(focused_key(&rt), None, "removing a focused text field ends focus");

    // 2. Focused text field disabled clears TextEdit::focused and ends focus.
    let mut rt = Runtime::new(
        State { show_field: true, disabled: false, field: TextEdit::new("") },
        view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("coord", true));
    rt.frame(0.0);
    assert!(rt.state.field.focused);
    rt.update(|s, _| s.disabled = true);
    rt.frame(0.0);
    assert_eq!(focused_key(&rt), None, "disabling a focused text field ends focus");
    assert!(!rt.state.field.focused, "disabled text field syncs focused = false");

    // 3. Escape blurs the field, then the field leaves on a later commit: no rescue hand-off.
    let mut rt = Runtime::new(
        State { show_field: true, disabled: false, field: TextEdit::new("") },
        view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("coord", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("coord"));
    send_key(&mut rt, Key::Escape);
    assert_eq!(focused_key(&rt), None, "Escape blurs text field");
    rt.update(|s, tx| {
        tx.instant();
        s.show_field = false;
    });
    rt.frame(0.0);
    assert_eq!(
        focused_key(&rt),
        None,
        "Escape-blurred field leaving later must not hand focus to status",
    );
}

#[test]
fn no_focus_rescue_covers_memoized_subtree_and_roving_group() {
    // 1. Control inside a memoized subtree (fallback_in_new path).
    struct MemoState {
        rev: u32,
        show: bool,
        disabled: bool,
    }
    fn memo_view(s: &MemoState, cx: &mut Cx<MemoState>) -> El {
        cx.no_focus_rescue();
        col()
            .size(200.0, 100.0)
            .child(memo("toolbar", (s.rev, s.show, s.disabled), || {
                col()
                    .size(200.0, 40.0)
                    .children(s.show.then(|| button("tool").disabled(s.disabled)))
                    .child(button("other"))
            }))
            .child(button("status"))
    }
    let mut rt = Runtime::new(
        MemoState { rev: 0, show: true, disabled: false },
        memo_view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("tool", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("tool"));
    // Commit with memo reused once so old tree holds moved stubs, then disable and remove.
    rt.update(|s, _| s.rev = 0);
    rt.frame(0.0);
    rt.update(|s, _| {
        s.rev = 1;
        s.disabled = true;
    });
    rt.frame(0.0);
    assert_eq!(focused_key(&rt), None, "disabled control inside memo must not rescue");

    rt.update(|s, tx| {
        s.rev = 2;
        s.disabled = false;
        tx.focus("tool", true);
    });
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("tool"));
    rt.update(|s, tx| {
        tx.instant();
        s.rev = 3;
        s.show = false;
    });
    rt.frame(0.0);
    assert_eq!(focused_key(&rt), None, "removed control inside memo must not rescue");

    // 2. Roving focus_group item removed.
    struct GroupState {
        keep_mid: bool,
    }
    fn group_view(s: &GroupState, cx: &mut Cx<GroupState>) -> El {
        cx.no_focus_rescue();
        col()
            .size(200.0, 120.0)
            .role("tablist")
            .focus_group()
            .child(el().key("t1").size(60.0, 28.0).role("tab").focusable(true))
            .children(s.keep_mid.then(|| {
                el().key("t2").size(60.0, 28.0).role("tab").focusable(true).focus_selected(true)
            }))
            .child(el().key("t3").size(60.0, 28.0).role("tab").focusable(true))
    }
    let mut rt = Runtime::new(GroupState { keep_mid: true }, group_view, (200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("t2", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("t2"));
    rt.update(|s, tx| {
        tx.instant();
        s.keep_mid = false;
    });
    rt.frame(0.0);
    assert_eq!(focused_key(&rt), None, "removed roving group item must not rescue to sibling");
}

#[test]
fn no_focus_rescue_toggle_applies_immediately_and_does_not_retroactively_rescue() {
    struct State {
        no_rescue: bool,
        show_a: bool,
        show_b: bool,
    }
    fn view(s: &State, cx: &mut Cx<State>) -> El {
        if s.no_rescue {
            cx.no_focus_rescue();
        }
        col()
            .size(200.0, 120.0)
            .children(s.show_a.then(|| button("a")))
            .children(s.show_b.then(|| button("b")))
            .child(button("status"))
    }

    let mut rt = Runtime::new(
        State { no_rescue: false, show_a: true, show_b: true },
        view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("a", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("a"));

    // Turn no_focus_rescue ON in the same commit that removes "a": takes effect immediately.
    rt.update(|s, tx| {
        tx.instant();
        s.no_rescue = true;
        s.show_a = false;
    });
    rt.frame(0.0);
    assert_eq!(focused_key(&rt), None, "enabling no_focus_rescue applies in the same commit");

    // Turn no_focus_rescue OFF on a later commit: does not retroactively rescue "a".
    rt.update(|s, _| s.no_rescue = false);
    rt.frame(0.0);
    assert_eq!(focused_key(&rt), None, "turning no_focus_rescue off later must not retroactively rescue");

    // Turn no_focus_rescue ON, focus "b", then turn it OFF in the same commit that removes "b":
    // default rescue is restored immediately on that commit.
    rt.update(|s, tx| {
        s.no_rescue = true;
        tx.focus("b", true);
    });
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("b"));

    rt.update(|s, tx| {
        tx.instant();
        s.no_rescue = false;
        s.show_b = false;
    });
    rt.frame(0.0);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("status"),
        "disabling no_focus_rescue restores default focus rescue in the same commit",
    );
}

#[test]
fn no_focus_rescue_preserves_modal_return_and_explicit_focus_return() {
    // 1. Closing a modal still returns focus to what held it before opening.
    struct ModalState {
        open: bool,
        opener_alive: bool,
    }
    fn modal_view(s: &ModalState, cx: &mut Cx<ModalState>) -> El {
        cx.no_focus_rescue();
        col()
            .size(300.0, 200.0)
            .children(s.opener_alive.then(|| button("opener")))
            .child(button("status"))
            .children(s.open.then(|| {
                col()
                    .key("dialog")
                    .absolute(40.0, 40.0)
                    .size(180.0, 100.0)
                    .modal(true, |st: &mut ModalState| st.open = false)
                    .child(button("confirm"))
            }))
    }

    let mut rt = Runtime::new(
        ModalState { open: false, opener_alive: true },
        modal_view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.set_tab_visits_controls(true);
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("opener", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("opener"));

    rt.update(|s, _| s.open = true);
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("confirm"));

    send_key(&mut rt, Key::Escape);
    assert!(!rt.state.open);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("opener"),
        "closing a modal still returns focus to its opener under no_focus_rescue",
    );

    // When nothing held focus before the modal opened, closing ends at None (not status).
    rt.update(|_, tx| tx.blur());
    rt.frame(0.0);
    rt.update(|s, _| s.open = true);
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("confirm"));
    send_key(&mut rt, Key::Escape);
    assert_eq!(focused_key(&rt), None, "closing a modal opened from unfocused state returns to None");

    // 2. Non-modal popover with explicit El::focus_return returns to a live trigger,
    //    or ends at None when the trigger is gone.
    struct PopoverState {
        open: bool,
        trigger_alive: bool,
    }
    fn popover_view(s: &PopoverState, cx: &mut Cx<PopoverState>) -> El {
        cx.no_focus_rescue();
        col()
            .size(300.0, 200.0)
            .children(s.trigger_alive.then(|| button("trigger")))
            .child(button("status"))
            .children(s.open.then(|| {
                col()
                    .key("popover")
                    .role("dialog")
                    .focus_return("trigger")
                    .size(140.0, 60.0)
                    .child(button("item"))
            }))
    }
    let mut rt = Runtime::new(
        PopoverState { open: true, trigger_alive: true },
        popover_view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("item", true));
    rt.frame(0.0);
    rt.update(|s, tx| {
        tx.instant();
        s.open = false;
    });
    rt.frame(0.0);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("trigger"),
        "explicit El::focus_return still restores focus to a live trigger",
    );

    rt.update(|s, tx| {
        s.open = true;
        tx.focus_when_shown("item", true);
    });
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("item"));
    rt.update(|s, tx| {
        tx.instant();
        s.open = false;
        s.trigger_alive = false;
    });
    rt.frame(0.0);
    assert_eq!(
        focused_key(&rt),
        None,
        "popover with gone focus_return trigger ends at None instead of rescuing to status",
    );
}

#[test]
fn no_focus_rescue_is_per_window_across_shared_windows() {
    struct State {
        show_apply: bool,
    }

    fn main_view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .size(200.0, 100.0)
            .children(s.show_apply.then(|| button("apply")))
            .child(button("status"))
    }

    fn canvas_view(s: &State, cx: &mut Cx<State>) -> El {
        cx.no_focus_rescue();
        col()
            .size(200.0, 100.0)
            .children(s.show_apply.then(|| button("apply")))
            .child(button("status"))
    }

    let mut app = App::new(AppSpec::new("main", (200.0, 100.0), || State { show_apply: true }, main_view));
    let _canvas = app.shared_window(SharedWindowSpec::new("canvas", "Canvas", (200.0, 100.0), canvas_view));
    let mut rt = app.headless_runtime((200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.with_window("canvas", |w| w.frame(0.0));

    rt.update(|_, tx| tx.focus("apply", true));
    rt.frame(0.0);
    let canvas_before = rt
        .with_window("canvas", |w| {
            w.update(|_, tx| tx.focus("apply", true));
            w.frame(0.0);
            w.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
        })
        .flatten();

    assert_eq!(focused_key(&rt).as_deref(), Some("apply"));
    assert_eq!(canvas_before.as_deref(), Some("apply"));

    rt.update(|s, tx| {
        tx.instant();
        s.show_apply = false;
    });
    rt.frame(0.0);
    let canvas_after = rt
        .with_window("canvas", |w| {
            w.frame(0.0);
            w.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
        })
        .flatten();

    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("status"),
        "primary window without no_focus_rescue keeps default focus rescue",
    );
    assert_eq!(
        canvas_after,
        None,
        "secondary window with Cx::no_focus_rescue ends focus without affecting primary window",
    );
}
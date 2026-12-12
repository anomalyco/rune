//! Tests for host-boundary Tab exit, directional re-entry, modal/key-layer trapping,
//! `caret_row_stops`, `tab_index(-1)`, hosted `NativeView` boundary exit, and
//! [`App::on_focus_exit`] under `preserve_host_focus(true)` (`#6516`).

use crate::native_view::focus::{FocusDir, PlatformFocusEvent, ResponderCommand};
use crate::{
    App, AppSpec, Color, Cx, El, Env, FocusExit, Key, KeyEvent, Mods, NativeView, Runtime,
    TextEdit, TextStyle, Tx, col, el, row, text, text_input,
};

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn btn(key: &'static str) -> El {
    el().key(key)
        .role("button")
        .label(key)
        .size(96.0, 28.0)
        .focusable(true)
}

fn send_tab<S: 'static>(rt: &mut Runtime<S>, shift: bool) -> (bool, Option<FocusExit>) {
    rt.core_mut().take_key_consumed();
    rt.core_mut().take_tab_exit();
    rt.key(KeyEvent {
        key: Key::Tab,
        mods: Mods { shift, ..Mods::default() },
    });
    rt.frame(0.0);
    (rt.core_mut().take_key_consumed(), rt.core_mut().take_tab_exit())
}

fn web_tab_enter<S: 'static>(rt: &mut Runtime<S>, backward: bool) -> bool {
    let entered = {
        let (core, mut app) = rt.split_mut();
        core.web_tab_enter(&mut app, backward)
    };
    if entered {
        rt.frame(0.0);
    }
    entered
}

#[test]
fn tab_wraps_by_default_and_exits_at_boundaries_under_preserve_host_focus() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(300.0, 200.0)
            .child(btn("one"))
            .child(btn("two"))
    }

    // Default (preserve_host_focus == false): Tab wraps modulo order.len().
    let mut default_rt = Runtime::new((), view, (300.0, 200.0), Env::new(true, 1.0));
    default_rt.frame(0.0);
    assert!(!default_rt.core().preserve_host_focus());
    let (used, exit) = send_tab(&mut default_rt, false);
    assert!(used && exit.is_none());
    assert_eq!(focused_key(&default_rt).as_deref(), Some("one"));
    let (used, exit) = send_tab(&mut default_rt, false);
    assert!(used && exit.is_none());
    assert_eq!(focused_key(&default_rt).as_deref(), Some("two"));
    let (used, exit) = send_tab(&mut default_rt, false);
    assert!(used && exit.is_none());
    assert_eq!(focused_key(&default_rt).as_deref(), Some("one"), "default mode wraps forward");
    let (used, exit) = send_tab(&mut default_rt, true);
    assert!(used && exit.is_none());
    assert_eq!(focused_key(&default_rt).as_deref(), Some("two"), "default mode wraps backward");

    // preserve_host_focus(true): Tab past last exits Forward; Shift+Tab before first exits Backward.
    let mut rt = Runtime::new((), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.core_mut().set_preserve_host_focus(true);
    rt.frame(0.0);

    assert!(web_tab_enter(&mut rt, false));
    assert_eq!(focused_key(&rt).as_deref(), Some("one"));

    let (used, exit) = send_tab(&mut rt, false);
    assert!(used && exit.is_none());
    assert_eq!(focused_key(&rt).as_deref(), Some("two"));

    // Tab at last stop blurs Rune, clears tab_start, leaves key unconsumed, and emits Forward.
    let (used, exit) = send_tab(&mut rt, false);
    assert!(!used, "boundary Tab must stay unconsumed so the browser advances focus");
    assert_eq!(exit, Some(FocusExit::Forward));
    assert_eq!(focused_key(&rt), None);
    assert_eq!(rt.core().kbd.focus.tab_start(), None);

    // Shift+Tab re-entry lands directly on the last stop ("two"), then steps to "one", then exits Backward.
    assert!(web_tab_enter(&mut rt, true));
    assert_eq!(focused_key(&rt).as_deref(), Some("two"));

    let (used, exit) = send_tab(&mut rt, true);
    assert!(used && exit.is_none());
    assert_eq!(focused_key(&rt).as_deref(), Some("one"));

    let (used, exit) = send_tab(&mut rt, true);
    assert!(!used, "boundary Shift+Tab must stay unconsumed");
    assert_eq!(exit, Some(FocusExit::Backward));
    assert_eq!(focused_key(&rt), None);
    assert_eq!(rt.core().kbd.focus.tab_start(), None);
}

#[test]
fn web_focus_clears_tab_start_on_exit_and_external_blur_for_clean_reentry() {
    fn view(_: &(), cx: &mut Cx<()>) -> El {
        cx.web_focus();
        col().size(300.0, 200.0)
            .child(btn("one"))
            .child(btn("two"))
    }

    let mut rt = Runtime::new((), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.core_mut().set_preserve_host_focus(true);
    rt.frame(0.0);

    // Enter forward, reach "two", exit forward: tab_start must be cleared.
    assert!(web_tab_enter(&mut rt, false));
    assert_eq!(focused_key(&rt).as_deref(), Some("one"));
    let _ = send_tab(&mut rt, false);
    assert_eq!(focused_key(&rt).as_deref(), Some("two"));
    let (used, exit) = send_tab(&mut rt, false);
    assert!(!used && exit == Some(FocusExit::Forward));
    assert_eq!(rt.core().kbd.focus.tab_start(), None);

    // Shift+Tab with cleared tab_start must land on "two" (not stale "one").
    let (used, exit) = send_tab(&mut rt, true);
    assert!(used && exit.is_none());
    assert_eq!(focused_key(&rt).as_deref(), Some("two"));

    // External canvas_blur also clears tab_start.
    assert!(rt.core_mut().web_canvas_blur());
    rt.frame(0.0);
    assert_eq!(focused_key(&rt), None);
    assert_eq!(rt.core().kbd.focus.tab_start(), None);
    let (used, exit) = send_tab(&mut rt, true);
    assert!(used && exit.is_none());
    assert_eq!(focused_key(&rt).as_deref(), Some("two"));

    // Empty tab order returns false on web_tab_enter without taking focus.
    let mut empty = Runtime::new((), |_, _| el().size(100.0, 100.0), (100.0, 100.0), Env::new(true, 1.0));
    empty.core_mut().set_preserve_host_focus(true);
    empty.frame(0.0);
    assert!(!web_tab_enter(&mut empty, false));
    assert!(!web_tab_enter(&mut empty, true));
    assert!(!empty.has_focus());
}

#[test]
fn open_modal_and_active_key_layer_keep_tab_trapped_under_preserve_host_focus() {
    #[derive(Default)]
    struct State {
        modal_open: bool,
        layer_open: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col().size(320.0, 220.0).child(btn("outside"));
        if s.modal_open {
            root = root.child(
                col().key("dialog")
                    .absolute(20.0, 20.0)
                    .size(200.0, 140.0)
                    .modal(true, |s: &mut State| s.modal_open = false)
                    .child(btn("m1"))
                    .child(btn("m2")),
            );
        }
        if s.layer_open {
            root = root.child(
                col().key("layer")
                    .absolute(20.0, 20.0)
                    .size(200.0, 140.0)
                    .key_layer(|_: &mut State, _, _| false)
                    .child(btn("l1"))
                    .child(btn("l2")),
            );
        }
        root
    }

    let mut rt = Runtime::new(State { modal_open: true, layer_open: false }, view, (320.0, 220.0), Env::new(true, 1.0));
    rt.core_mut().set_preserve_host_focus(true);
    rt.frame(0.0);

    // Modal traps Tab and Shift+Tab even when preserve_host_focus(true).
    let (used, exit) = send_tab(&mut rt, false);
    assert!(used && exit.is_none());
    assert_eq!(focused_key(&rt).as_deref(), Some("m1"));
    let (used, exit) = send_tab(&mut rt, false);
    assert!(used && exit.is_none());
    assert_eq!(focused_key(&rt).as_deref(), Some("m2"));
    let (used, exit) = send_tab(&mut rt, false);
    assert!(used && exit.is_none(), "modal must wrap instead of exiting host focus");
    assert_eq!(focused_key(&rt).as_deref(), Some("m1"));
    let (used, exit) = send_tab(&mut rt, true);
    assert!(used && exit.is_none(), "modal must wrap backward too");
    assert_eq!(focused_key(&rt).as_deref(), Some("m2"));

    // Active key_layer containing focus also traps Tab instead of exiting host focus.
    rt.update(|s, tx| {
        s.modal_open = false;
        s.layer_open = true;
        tx.focus("l1", true);
    });
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("l1"));
    let (used, exit) = send_tab(&mut rt, true);
    assert!(used && exit.is_none(), "key_layer must keep focus inside layer");
    assert_eq!(focused_key(&rt).as_deref(), Some("l2"));
    let (used, exit) = send_tab(&mut rt, false);
    assert!(used && exit.is_none());
    assert_eq!(focused_key(&rt).as_deref(), Some("l1"));
}

#[test]
fn tab_index_neg_one_anchor_exits_when_no_stop_exists_in_direction() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(300.0, 200.0)
            .child(btn("before-neg").tab_index(-1))
            .child(btn("a"))
            .child(btn("mid-neg").tab_index(-1))
            .child(btn("b"))
            .child(btn("after-neg").tab_index(-1))
    }

    let mut rt = Runtime::new((), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.core_mut().set_preserve_host_focus(true);
    rt.frame(0.0);

    // Focused tab_index(-1) after last stop: Tab exits Forward, Shift+Tab visits "b".
    rt.update(|_, tx| tx.focus("after-neg", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("after-neg"));
    let (used, exit) = send_tab(&mut rt, false);
    assert!(!used && exit == Some(FocusExit::Forward));
    assert_eq!(focused_key(&rt), None);

    // Focused tab_index(-1) before first stop: Shift+Tab exits Backward.
    rt.update(|_, tx| tx.focus("before-neg", true));
    rt.frame(0.0);
    let (used, exit) = send_tab(&mut rt, true);
    assert!(!used && exit == Some(FocusExit::Backward));
    assert_eq!(focused_key(&rt), None);

    // Focused tab_index(-1) between "a" and "b": Tab visits "b", Shift+Tab visits "a".
    rt.update(|_, tx| tx.focus("mid-neg", true));
    rt.frame(0.0);
    let (used, exit) = send_tab(&mut rt, false);
    assert!(used && exit.is_none());
    assert_eq!(focused_key(&rt).as_deref(), Some("b"));

    rt.update(|_, tx| tx.focus("mid-neg", true));
    rt.frame(0.0);
    let (used, exit) = send_tab(&mut rt, true);
    assert!(used && exit.is_none());
    assert_eq!(focused_key(&rt).as_deref(), Some("a"));
}

#[test]
fn caret_row_stops_exits_host_focus_at_boundaries_under_preserve_host_focus() {
    fn style() -> TextStyle { TextStyle::new(14.0, 400.0).lh(20.0) }
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(320.0, 200.0)
            .child(
                col().key("doc")
                    .size(300.0, 140.0)
                    .focusable(true)
                    .selection_group(true)
                    .caret_browsing(true)
                    .caret_row_stops(true)
                    .child(
                        row().key("r0").size(300.0, 28.0)
                            .child(text("Row zero").key("t0").font(style()).color(Color::WHITE).selectable(true))
                            .child(btn("b0")),
                    )
                    .child(
                        row().key("r1").size(300.0, 28.0)
                            .child(text("Row one").key("t1").font(style()).color(Color::WHITE).selectable(true)),
                    ),
            )
    }

    let mut rt = Runtime::new((), view, (320.0, 200.0), Env::new(true, 1.0));
    rt.core_mut().set_preserve_host_focus(true);
    rt.frame(0.0);

    // Enter forward: row 0 caret stop ("doc") -> row 0 button ("b0") -> row 1 caret stop ("doc") -> Forward exit!
    assert!(web_tab_enter(&mut rt, false));
    assert_eq!(focused_key(&rt).as_deref(), Some("doc"));

    let (used, exit) = send_tab(&mut rt, false);
    assert!(used && exit.is_none());
    assert_eq!(focused_key(&rt).as_deref(), Some("b0"));

    let (used, exit) = send_tab(&mut rt, false);
    assert!(used && exit.is_none());
    assert_eq!(focused_key(&rt).as_deref(), Some("doc"));

    let (used, exit) = send_tab(&mut rt, false);
    assert!(!used, "Tab past final caret_row_stops row must exit host focus");
    assert_eq!(exit, Some(FocusExit::Forward));
    assert_eq!(focused_key(&rt), None);

    // Enter backward: row 1 caret stop -> row 0 button ("b0") -> row 0 caret stop -> Backward exit!
    assert!(web_tab_enter(&mut rt, true));
    assert_eq!(focused_key(&rt).as_deref(), Some("doc"));
    let (used, exit) = send_tab(&mut rt, true);
    assert!(used && exit.is_none());
    assert_eq!(focused_key(&rt).as_deref(), Some("b0"));
    let (used, exit) = send_tab(&mut rt, true);
    assert!(used && exit.is_none());
    assert_eq!(focused_key(&rt).as_deref(), Some("doc"));
    let (used, exit) = send_tab(&mut rt, true);
    assert!(!used, "Shift+Tab before first caret_row_stops row must exit host focus");
    assert_eq!(exit, Some(FocusExit::Backward));
    assert_eq!(focused_key(&rt), None);
}

#[test]
fn native_view_tab_out_at_boundary_exits_host_focus_instead_of_wrapping() {
    let solo = NativeView::new();
    solo.set_test_occupied(true);
    let mut rt = Runtime::new(
        solo.clone(),
        |s, _| el().size(200.0, 200.0).child(el().key("solo").size(80.0, 40.0).native_view(s)),
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.core_mut().set_preserve_host_focus(true);
    rt.frame(0.0);

    assert!(web_tab_enter(&mut rt, false));
    assert_eq!(focused_key(&rt).as_deref(), Some("solo"));
    let _enter = rt.core_mut().take_native_view_focus_command();

    let changed = {
        let (core, mut app) = rt.split_mut();
        core.apply_native_view_focus_events(
            &mut app,
            vec![PlatformFocusEvent::TabbedOut { view: solo.id(), dir: FocusDir::Forward }],
        )
    };
    assert!(changed);
    assert_eq!(rt.core_mut().take_tab_exit(), Some(FocusExit::Forward));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt), None);
    assert!(matches!(
        rt.core_mut().take_native_view_focus_command(),
        Some(ResponderCommand::Reclaim { .. })
    ));
}

#[test]
fn on_focus_exit_observes_all_exit_causes_and_tx_focus_redirect_keeps_focus() {
    #[derive(Default)]
    struct State {
        field: TextEdit,
        exits: Vec<FocusExit>,
        redirect_forward: bool,
        redirect_on_blur_cb: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().size(320.0, 200.0)
            .child(
                btn("first").on_focus_change(|s: &mut State, focused, tx| {
                    if !focused && s.redirect_on_blur_cb {
                        tx.focus("first", true);
                    }
                }),
            )
            .child(
                text_input(&s.field, TextStyle::new(14.0, 400.0))
                    .key("editor")
                    .size(200.0, 32.0)
                    .on_edit(|s: &mut State| &mut s.field),
            )
    }

    let spec = AppSpec::new("exit-hook", (320.0, 200.0), State::default, view);
    let mut rt = App::new(spec)
        .on_focus_exit(|s: &mut State, exit, tx: &mut Tx| {
            s.exits.push(exit);
            if exit == FocusExit::Forward && s.redirect_forward {
                tx.focus("first", true);
            }
        })
        .headless_runtime((320.0, 200.0), Env::new(true, 1.0));
    rt.core_mut().set_preserve_host_focus(true);
    rt.frame(0.0);

    // 1. Backward exit fires FocusExit::Backward.
    assert!(web_tab_enter(&mut rt, false));
    assert_eq!(focused_key(&rt).as_deref(), Some("first"));
    let (used, exit) = send_tab(&mut rt, true);
    assert!(!used && exit == Some(FocusExit::Backward));
    assert_eq!(rt.state.exits, vec![FocusExit::Backward]);

    // 2. Forward exit from text_input fires FocusExit::Forward.
    assert!(web_tab_enter(&mut rt, true));
    assert_eq!(focused_key(&rt).as_deref(), Some("editor"));
    let (used, exit) = send_tab(&mut rt, false);
    assert!(!used && exit == Some(FocusExit::Forward));
    assert_eq!(rt.state.exits, vec![FocusExit::Backward, FocusExit::Forward]);
    assert!(!rt.state.field.focused);

    // 3. Unhandled Escape via web_canvas_blur_with_escape(true) fires FocusExit::Escape.
    assert!(web_tab_enter(&mut rt, false));
    assert!(rt.core_mut().web_canvas_blur_with_escape(true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt), None);
    assert_eq!(
        rt.state.exits,
        vec![FocusExit::Backward, FocusExit::Forward, FocusExit::Escape]
    );

    // 4. Escape inside text_input under preserve_host_focus(true) fires FocusExit::Escape and clears tab_start.
    assert!(web_tab_enter(&mut rt, true));
    assert_eq!(focused_key(&rt).as_deref(), Some("editor"));
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(focused_key(&rt), None);
    assert_eq!(rt.core().kbd.focus.tab_start(), None);
    assert_eq!(
        rt.state.exits,
        vec![FocusExit::Backward, FocusExit::Forward, FocusExit::Escape, FocusExit::Escape]
    );

    // 5. Redirecting via tx.focus(...) inside on_focus_exit keeps focus in Rune and consumes Tab.
    rt.update(|s, _| s.redirect_forward = true);
    rt.frame(0.0);
    assert!(web_tab_enter(&mut rt, true));
    assert_eq!(focused_key(&rt).as_deref(), Some("editor"));
    let (used, exit) = send_tab(&mut rt, false);
    assert!(used, "tx.focus redirect inside on_focus_exit must consume Tab");
    assert_eq!(exit, None, "redirected exit must not signal host Tab exit");
    assert_eq!(focused_key(&rt).as_deref(), Some("first"));

    // 6. Redirecting via tx.focus(...) inside an element's on_focus_change also keeps focus and consumes Tab.
    rt.update(|s, _| {
        s.redirect_forward = false;
        s.redirect_on_blur_cb = true;
    });
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("first"));
    let (used, exit) = send_tab(&mut rt, true);
    assert!(used, "tx.focus redirect inside on_focus_change must consume Tab");
    assert_eq!(exit, None);
    assert_eq!(focused_key(&rt).as_deref(), Some("first"));
}
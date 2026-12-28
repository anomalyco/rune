use super::*;
use crate::{col, el, memo, row, text_input, Env, KeyEvent, Mods, ScrollSpec, TextEdit, TextStyle};

fn press<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    rt.frame(0.016);
}

fn shift_tab<S: 'static>(rt: &mut Runtime<S>) {
    rt.key(KeyEvent { key: Key::Tab, mods: Mods { shift: true, ..Default::default() } });
    rt.frame(0.016);
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn focused_visible<S: 'static>(rt: &Runtime<S>) -> bool {
    rt.elements().into_iter().find(|e| e.focused).is_some_and(|e| e.focus_visible)
}

fn btn<S: 'static>(key: &str) -> El {
    el().key(key).size(100.0, 32.0).role("button").label(key).focusable(true).on_press(|_: &mut S| {})
}

#[test]
fn dialog_2x2_grid_directional_navigation_and_tab_order() {
    struct State;
    fn view(_: &State, _: &mut Cx<State>) -> El {
        let dlg = col().key("dlg").role("dialog").label("Dialog").size(300.0, 200.0).gap(12.0)
            .modal(true, |_: &mut State| {})
            .directional_focus()
            .child(row().gap(20.0).child(btn::<State>("top-left")).child(btn::<State>("top-right")))
            .child(row().gap(20.0).child(btn::<State>("bottom-left")).child(btn::<State>("bottom-right")));
        col().w_full().h_full().child(dlg)
    }

    let mut rt = Runtime::new(State, view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.016);
    assert_eq!(focused_key(&rt).as_deref(), Some("top-left"));

    // Tab and Shift+Tab visit every control in normal DOM order (not collapsed like focus_group).
    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("top-right"));
    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("bottom-left"));
    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("bottom-right"));
    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("top-left"));
    shift_tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("bottom-right"));

    // 2D geometric arrow movement across rows and columns.
    press(&mut rt, Key::Up);
    assert_eq!(focused_key(&rt).as_deref(), Some("top-right"));
    assert!(focused_visible(&rt), "arrow navigation shows keyboard focus ring");

    press(&mut rt, Key::Left);
    assert_eq!(focused_key(&rt).as_deref(), Some("top-left"));

    press(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("bottom-left"));

    press(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("bottom-right"));

    // No-candidate edges stay put without wrapping across rows or columns.
    press(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("bottom-right"));
    press(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("bottom-right"));

    press(&mut rt, Key::Left);
    assert_eq!(focused_key(&rt).as_deref(), Some("bottom-left"));
    press(&mut rt, Key::Left);
    assert_eq!(focused_key(&rt).as_deref(), Some("bottom-left"));
    press(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("bottom-left"));

    press(&mut rt, Key::Up);
    assert_eq!(focused_key(&rt).as_deref(), Some("top-left"));
    press(&mut rt, Key::Up);
    assert_eq!(focused_key(&rt).as_deref(), Some("top-left"));
    press(&mut rt, Key::Left);
    assert_eq!(focused_key(&rt).as_deref(), Some("top-left"));
}

#[test]
fn default_container_without_directional_focus_ignores_arrows() {
    struct State;
    fn view(_: &State, _: &mut Cx<State>) -> El {
        col().w_full().h_full().gap(12.0)
            .child(row().gap(20.0).child(btn::<State>("a")).child(btn::<State>("b")))
            .child(row().gap(20.0).child(btn::<State>("c")).child(btn::<State>("d")))
    }

    let mut rt = Runtime::new(State, view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.016);
    rt.update(|_, tx| tx.focus("a", true));
    rt.frame(0.016);
    press(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("a"));
    press(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("a"));
}

#[test]
fn text_input_slider_and_on_key_keep_their_arrow_keys() {
    struct State {
        field: TextEdit,
        slider: i32,
        custom_x: i32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().size(320.0, 240.0).gap(12.0).directional_focus()
            .child(row().gap(20.0)
                .child(text_input(&s.field, TextStyle::new(14.0, 400.0)).key("field").size(100.0, 32.0)
                    .on_edit(|s: &mut State| &mut s.field))
                .child(btn::<State>("beside-field")))
            .child(row().gap(20.0)
                .child(el().key("slider").size(100.0, 32.0).label("Volume")
                    .on_step(|s: &mut State, d, _| s.slider += d))
                .child(btn::<State>("beside-slider")))
            .child(row().gap(20.0)
                .child(el().key("custom").size(100.0, 32.0).focusable(true)
                    .on_key(|s: &mut State, ev, _| match ev.key {
                        Key::Left => { s.custom_x -= 1; true }
                        Key::Right => { s.custom_x += 1; true }
                        _ => false,
                    }))
                .child(btn::<State>("beside-custom")))
    }

    let mut rt = Runtime::new(
        State { field: TextEdit::new("hello"), slider: 5, custom_x: 0 },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.016);

    // Text input consumes Left/Right/Up/Down for caret editing without escaping.
    rt.update(|_, tx| tx.focus("field", true));
    rt.frame(0.016);
    assert_eq!(focused_key(&rt).as_deref(), Some("field"));
    let caret_end = rt.state.field.focus;
    press(&mut rt, Key::Left);
    assert_eq!(focused_key(&rt).as_deref(), Some("field"));
    assert_eq!(rt.state.field.focus, caret_end - 1);
    press(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("field"));
    assert_eq!(rt.state.field.focus, caret_end);
    press(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("field"));

    // Navigating *into* a text input from a neighbor via arrows works normally.
    rt.update(|_, tx| tx.focus("beside-field", true));
    rt.frame(0.016);
    press(&mut rt, Key::Left);
    assert_eq!(focused_key(&rt).as_deref(), Some("field"));

    // Slider consumes all arrows via on_step without escaping.
    rt.update(|_, tx| tx.focus("slider", true));
    rt.frame(0.016);
    press(&mut rt, Key::Right);
    press(&mut rt, Key::Up);
    assert_eq!(focused_key(&rt).as_deref(), Some("slider"));
    assert_eq!(rt.state.slider, 7);

    // Custom on_key consumes Left/Right and lets Up/Down fall through to directional focus.
    rt.update(|_, tx| tx.focus("custom", true));
    rt.frame(0.016);
    press(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("custom"));
    assert_eq!(rt.state.custom_x, 1);
    press(&mut rt, Key::Up);
    assert_eq!(focused_key(&rt).as_deref(), Some("slider"));
}

#[test]
fn skips_disabled_opt_out_hidden_and_zero_size_controls() {
    struct State;
    fn view(_: &State, _: &mut Cx<State>) -> El {
        col().size(360.0, 260.0).gap(12.0).directional_focus()
            .child(row().gap(12.0)
                .child(btn::<State>("start"))
                .child(btn::<State>("disabled").disabled(true))
                .child(btn::<State>("opt-out").focusable(false))
                .child(btn::<State>("far-right")))
            .child(row().gap(12.0)
                .child(btn::<State>("hidden").opacity(0.0))
                .child(el().key("zero").size(0.0, 0.0).focusable(true)))
            .child(col().disabled(true).child(btn::<State>("anc-disabled")))
            .child(row().gap(12.0).child(btn::<State>("bottom")))
    }

    let mut rt = Runtime::new(State, view, (500.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.016);
    rt.update(|_, tx| tx.focus("start", true));
    rt.frame(0.016);

    press(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("far-right"));

    press(&mut rt, Key::Left);
    assert_eq!(focused_key(&rt).as_deref(), Some("start"));

    press(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("bottom"));
}

#[test]
fn prefers_aligned_column_and_rejects_same_row_baseline_offset() {
    struct State;
    fn view(_: &State, _: &mut Cx<State>) -> El {
        col().size(300.0, 260.0).gap(12.0).directional_focus()
            // Row 0: left button and a slightly lower sibling (4pt vertical offset).
            .child(row().gap(20.0)
                .child(btn::<State>("r0-left"))
                .child(col().pt(4.0).child(btn::<State>("r0-right"))))
            // Row 1: empty left slot, right control only.
            .child(row().gap(20.0)
                .child(el().size(100.0, 32.0))
                .child(btn::<State>("r1-right")))
            // Row 2: aligned left control.
            .child(row().gap(20.0).child(btn::<State>("r2-left")))
    }

    let mut rt = Runtime::new(State, view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.016);
    rt.update(|_, tx| tx.focus("r0-left", true));
    rt.frame(0.016);

    // Pressing Down prefers the aligned column (r2-left) over the diagonal r1-right or r0-right.
    press(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("r2-left"));

    // Pressing Right from r0-left still reaches the slightly offset r0-right.
    rt.update(|_, tx| tx.focus("r0-left", true));
    rt.frame(0.016);
    press(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("r0-right"));

    // Diagonal fallback when no aligned candidate exists: r1-right + Down reaches r2-left,
    // and r2-left + Right reaches the nearest control to its right (r1-right, not r0-right),
    // while Left and Down from r2-left have no candidate in that half-plane and stay put.
    rt.update(|_, tx| tx.focus("r1-right", true));
    rt.frame(0.016);
    press(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("r2-left"));
    press(&mut rt, Key::Left);
    assert_eq!(focused_key(&rt).as_deref(), Some("r2-left"));
    press(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("r2-left"));
    press(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("r1-right"));
}

#[test]
fn single_row_with_vertical_offset_does_not_jump_sideways_on_down() {
    struct State;
    fn view(_: &State, _: &mut Cx<State>) -> El {
        row().size(300.0, 60.0).gap(20.0).directional_focus()
            .child(btn::<State>("left"))
            .child(col().pt(4.0).child(btn::<State>("right")))
    }

    let mut rt = Runtime::new(State, view, (400.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.016);
    rt.update(|_, tx| tx.focus("left", true));
    rt.frame(0.016);

    press(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("left"), "Down must not jump sideways to a baseline-offset sibling");
    press(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("right"));
}

#[test]
fn nested_directional_scopes_and_modal_isolation() {
    struct State { modal_open: bool }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col().key("outer").size(320.0, 260.0).gap(12.0).directional_focus()
            .child(btn::<State>("outer-top"))
            .child(col().key("inner").gap(12.0).directional_focus()
                .child(row().gap(20.0).child(btn::<State>("in-a")).child(btn::<State>("in-b"))));
        if s.modal_open {
            root = root.child(
                col().key("modal").absolute(0.0, 120.0).size(240.0, 120.0).gap(12.0)
                    .modal(true, |s: &mut State| s.modal_open = false)
                    .directional_focus()
                    .child(row().gap(20.0).child(btn::<State>("m-left")).child(btn::<State>("m-right"))),
            );
        }
        root
    }

    let mut rt = Runtime::new(State { modal_open: false }, view, (400.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.016);
    rt.update(|_, tx| tx.focus("in-a", true));
    rt.frame(0.016);

    // Moves inside inner directional scope first.
    press(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("in-b"));

    // At the top edge of inner, bubbles to enclosing directional scope symmetrically.
    press(&mut rt, Key::Up);
    assert_eq!(focused_key(&rt).as_deref(), Some("outer-top"));
    press(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("in-a"));

    // Opening a modal with directional_focus keeps arrows strictly inside the modal.
    rt.update(|s, _| s.modal_open = true);
    rt.frame(0.016);
    assert_eq!(focused_key(&rt).as_deref(), Some("m-left"));
    press(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("m-right"));
    press(&mut rt, Key::Up);
    assert_eq!(focused_key(&rt).as_deref(), Some("m-right"), "modal must never escape to background directional scope");
}

#[test]
fn standalone_directional_scope_does_not_escape_to_non_directional_outer() {
    struct State;
    fn view(_: &State, _: &mut Cx<State>) -> El {
        col().size(320.0, 240.0).gap(12.0)
            .child(btn::<State>("outside-above"))
            .child(col().key("panel").gap(12.0).directional_focus()
                .child(row().gap(20.0).child(btn::<State>("p1")).child(btn::<State>("p2"))))
    }

    let mut rt = Runtime::new(State, view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.016);
    rt.update(|_, tx| tx.focus("p1", true));
    rt.frame(0.016);

    press(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("p2"));
    press(&mut rt, Key::Up);
    assert_eq!(focused_key(&rt).as_deref(), Some("p2"), "must not escape non-directional parent");
}

#[test]
fn memo_reuse_preserves_directional_focus_and_children() {
    struct State { tick: usize }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let grid = memo("grid", 0usize, || {
            col().key("dlg").size(260.0, 120.0).gap(12.0).directional_focus()
                .child(row().gap(20.0)
                    .child(btn::<State>("tl"))
                    .child(btn::<State>("tr")))
                .child(row().gap(20.0)
                    .child(btn::<State>("bl"))
                    .child(btn::<State>("br")))
        });
        let child_grid = col().key("outer-grid").size(260.0, 120.0).gap(12.0).directional_focus()
            .child(memo("row0", 0usize, || {
                row().gap(20.0).child(btn::<State>("m-tl")).child(btn::<State>("m-tr"))
            }))
            .child(memo("row1", 0usize, || {
                row().gap(20.0).child(btn::<State>("m-bl")).child(btn::<State>("m-br"))
            }));
        col().w_full().h_full().gap(16.0)
            .child(el().key(format!("tick-{}", s.tick)).size(10.0, 10.0))
            .child(grid)
            .child(child_grid)
    }

    let mut rt = Runtime::new(State { tick: 0 }, view, (400.0, 360.0), Env::new(true, 1.0));
    rt.frame(0.016);
    // Force an unrelated commit so both memos hit the reuse fast path.
    rt.update(|s, _| s.tick = 1);
    rt.frame(0.016);

    rt.update(|_, tx| tx.focus("br", true));
    rt.frame(0.016);
    press(&mut rt, Key::Up);
    assert_eq!(focused_key(&rt).as_deref(), Some("tr"));
    press(&mut rt, Key::Left);
    assert_eq!(focused_key(&rt).as_deref(), Some("tl"));

    rt.update(|_, tx| tx.focus("m-tl", true));
    rt.frame(0.016);
    press(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("m-bl"));
    press(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("m-br"));
}

#[test]
fn vertical_focus_group_inside_directional_focus_allows_horizontal_escape() {
    struct State;
    fn view(_: &State, _: &mut Cx<State>) -> El {
        row().size(320.0, 160.0).gap(20.0).directional_focus()
            .child(col().key("list").role("listbox").gap(8.0).focus_group()
                .child(btn::<State>("item-0"))
                .child(btn::<State>("item-1")))
            .child(col().gap(8.0)
                .child(btn::<State>("action-0"))
                .child(btn::<State>("action-1")))
    }

    let mut rt = Runtime::new(State, view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.016);
    rt.update(|_, tx| tx.focus("item-0", true));
    rt.frame(0.016);

    // Vertical focus_group keeps Up/Down.
    press(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("item-1"));

    // Left/Right not consumed by vertical focus_group fall through to directional_focus.
    press(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("action-1"));
    press(&mut rt, Key::Up);
    assert_eq!(focused_key(&rt).as_deref(), Some("action-0"));
    press(&mut rt, Key::Left);
    assert_eq!(focused_key(&rt).as_deref(), Some("item-0"));
}

#[test]
fn self_focused_directional_container_enters_children() {
    struct State;
    fn view(_: &State, _: &mut Cx<State>) -> El {
        col().key("dlg").size(260.0, 120.0).gap(12.0).focusable(true).directional_focus()
            .child(row().gap(20.0).child(btn::<State>("tl")).child(btn::<State>("tr")))
            .child(row().gap(20.0).child(btn::<State>("bl")).child(btn::<State>("br")))
    }

    let mut rt = Runtime::new(State, view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.016);
    rt.update(|_, tx| tx.focus("dlg", true));
    rt.frame(0.016);
    assert_eq!(focused_key(&rt).as_deref(), Some("dlg"));

    press(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("tl"));

    rt.update(|_, tx| tx.focus("dlg", true));
    rt.frame(0.016);
    press(&mut rt, Key::Up);
    assert_eq!(focused_key(&rt).as_deref(), Some("br"));
}

#[test]
fn scrolled_directional_container_navigates_to_offscreen_row() {
    struct State;
    fn view(_: &State, _: &mut Cx<State>) -> El {
        col().key("scroller").size(240.0, 80.0).gap(12.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .directional_focus()
            .children((0..6).map(|i| btn::<State>(&format!("row-{i}"))))
    }

    let mut rt = Runtime::new(State, view, (300.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.016);
    rt.update(|_, tx| tx.focus("row-0", true));
    rt.frame(0.016);

    for i in 1..6 {
        press(&mut rt, Key::Down);
        assert_eq!(focused_key(&rt).as_deref(), Some(format!("row-{i}").as_str()));
    }
    // At the bottom edge, stays put.
    press(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("row-5"));
}

#[test]
fn unfocused_arrow_enters_directional_scope_and_respects_modifiers_and_autofocus() {
    struct State {
        use_autofocus: bool,
        app_intercepted: usize,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mid = if s.use_autofocus {
            btn::<State>("hero").autofocus()
        } else {
            btn::<State>("hero")
        };
        col().size(360.0, 220.0).gap(12.0).directional_focus()
            .child(btn::<State>("disabled-first").disabled(true))
            .child(btn::<State>("hidden-first").opacity(0.0))
            .child(col().inert().child(btn::<State>("inert-first")))
            .child(row().gap(12.0).child(btn::<State>("first")).child(mid).child(btn::<State>("last")))
    }

    let mut rt = Runtime::new(
        State { use_autofocus: false, app_intercepted: 0 },
        view,
        (400.0, 260.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.016);
    assert_eq!(focused_key(&rt), None);

    // Modified arrows do not enter directional focus from unfocused state.
    rt.key(KeyEvent { key: Key::Down, mods: Mods { shift: true, ..Default::default() } });
    rt.frame(0.016);
    assert_eq!(focused_key(&rt), None);
    rt.key(KeyEvent { key: Key::Right, mods: Mods { ctrl: true, ..Default::default() } });
    rt.frame(0.016);
    assert_eq!(focused_key(&rt), None);

    // Down / Right enter the first reachable focusable descendant with focus ring visible.
    press(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("first"));
    assert!(focused_visible(&rt), "cold-launch arrow entry shows keyboard focus ring");

    // Up / Left from unfocused enter the last reachable focusable descendant.
    rt.update(|_, tx| tx.blur());
    rt.frame(0.016);
    assert_eq!(focused_key(&rt), None);
    press(&mut rt, Key::Up);
    assert_eq!(focused_key(&rt).as_deref(), Some("last"));
    assert!(focused_visible(&rt));

    rt.update(|_, tx| tx.blur());
    rt.frame(0.016);
    press(&mut rt, Key::Left);
    assert_eq!(focused_key(&rt).as_deref(), Some("last"));

    // El::autofocus descendant wins initial entry regardless of arrow direction.
    rt.update(|s, tx| {
        s.use_autofocus = true;
        tx.blur();
    });
    rt.frame(0.016);
    assert_eq!(focused_key(&rt), None);
    press(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("hero"));

    // App-level on_key still gets first refusal when nothing is focused.
    rt.on_key = Some(|s, ev, _| {
        if ev.key == Key::Down {
            s.app_intercepted += 1;
            true
        } else {
            false
        }
    });
    rt.update(|_, tx| tx.blur());
    rt.frame(0.016);
    press(&mut rt, Key::Down);
    assert_eq!(rt.state.app_intercepted, 1);
    assert_eq!(focused_key(&rt), None, "consumed app on_key prevents unfocused directional entry");
    press(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("hero"), "unconsumed arrow falls through to directional entry");
}

#[test]
fn unfocused_arrow_without_directional_focus_stays_unfocused() {
    struct State;
    fn view(_: &State, _: &mut Cx<State>) -> El {
        col().w_full().h_full().gap(12.0)
            .child(btn::<State>("a"))
            .child(btn::<State>("b"))
    }
    let mut rt = Runtime::new(State, view, (320.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.016);
    for key in [Key::Up, Key::Down, Key::Left, Key::Right] {
        press(&mut rt, key);
        assert_eq!(focused_key(&rt), None);
    }
}

#[test]
fn unfocused_arrow_respects_active_modal_trap() {
    struct State { modal_directional: bool, scoped: bool }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut modal = col().key("modal").absolute(0.0, 80.0).size(260.0, 120.0).gap(8.0)
            .modal(true, |_: &mut State| {})
            .child(btn::<State>("m-first"))
            .child(btn::<State>("m-last"));
        if s.scoped {
            modal = modal.modal_scope("host");
        }
        if s.modal_directional {
            modal = modal.directional_focus();
        }
        col().key("host").size(320.0, 240.0).gap(12.0).directional_focus()
            .child(btn::<State>("bg-btn"))
            .child(modal)
    }

    // Scoped non-directional modal blurred: arrows must NOT escape into blocked host directional_focus
    // or inherit the host's directional_focus across the modal boundary.
    let mut rt = Runtime::new(State { modal_directional: false, scoped: true }, view, (360.0, 280.0), Env::new(true, 1.0));
    rt.frame(0.016);
    rt.update(|_, tx| tx.blur());
    rt.frame(0.016);
    assert_eq!(focused_key(&rt), None);
    press(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt), None, "must not enter background directional_focus while modal is open");

    // Scoped directional modal blurred: arrows enter inside the modal only.
    rt.update(|s, tx| {
        s.modal_directional = true;
        tx.blur();
    });
    rt.frame(0.016);
    assert_eq!(focused_key(&rt), None);
    press(&mut rt, Key::Up);
    assert_eq!(focused_key(&rt).as_deref(), Some("m-last"));

    // Window-wide (non-scoped) modal traps focus on blur and keeps arrows inside the modal.
    let mut rt_win = Runtime::new(State { modal_directional: false, scoped: false }, view, (360.0, 280.0), Env::new(true, 1.0));
    rt_win.frame(0.016);
    rt_win.update(|_, tx| tx.blur());
    rt_win.frame(0.016);
    assert_eq!(focused_key(&rt_win).as_deref(), Some("m-first"));
    press(&mut rt_win, Key::Down);
    assert_eq!(focused_key(&rt_win).as_deref(), Some("m-first"), "non-directional window modal must not escape to background");
}

#[test]
fn horizontal_scroll_shelf_navigates_and_reveals_offscreen_cards() {
    struct State { activated: Vec<String> }
    fn view(_: &State, cx: &mut Cx<State>) -> El {
        cx.press_on_return();
        row().key("shelf").size(240.0, 60.0).gap(12.0)
            .scroll_x()
            .directional_focus()
            .children((0..5).map(|i| {
                let name = format!("card-{i}");
                let hit = name.clone();
                el().key(name).size(100.0, 40.0).role("button").focusable(true)
                    .on_press(move |s: &mut State| s.activated.push(hit.clone()))
            }))
    }

    let mut rt = Runtime::new(State { activated: Vec::new() }, view, (300.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.016);

    // Cold-launch Right enters card-0 and steps across off-screen cards, scrolling the shelf.
    press(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("card-0"));
    for i in 1..5 {
        press(&mut rt, Key::Right);
        assert_eq!(focused_key(&rt).as_deref(), Some(format!("card-{i}").as_str()));
    }
    let shelf_idx = rt.tree.find_slot(|n| n.named("shelf")).expect("shelf node");
    let scroll_x = rt.scroll.scrolls.get(&rt.tree.node(shelf_idx).id).expect("shelf scroll").x.offset;
    assert!(scroll_x > 100.0, "expected horizontal scroll-into-view, got {scroll_x}");

    // Enter activates focused card via Cx::press_on_return().
    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.activated, ["card-4"]);
}

#[test]
fn tie_breaks_favor_better_centered_neighbor_at_equal_main_distance() {
    let origin = [100.0, 0.0, 200.0, 40.0];
    let centered = [100.0, 60.0, 200.0, 100.0];
    let shifted = [130.0, 60.0, 230.0, 100.0];
    let s_center = candidate_score(origin, centered, FocusDir::Down).expect("centered score");
    let s_shift = candidate_score(origin, shifted, FocusDir::Down).expect("shifted score");
    assert!(s_center.0 < s_shift.0, "centered {s_center:?} should beat shifted {s_shift:?}");
}

#[test]
fn directional_focus_wrap_wraps_at_edges_when_enabled() {
    fn view(wrap: &bool, _: &mut crate::Cx<bool>) -> crate::El {
        col().size(200.0, 200.0).child(
            col().key("grid")
                .directional_focus()
                .directional_focus_wrap(*wrap)
                .child(
                    row()
                        .child(el().key("a").size(50.0, 50.0).focusable(true))
                        .child(el().key("b").size(50.0, 50.0).focusable(true)),
                )
                .child(
                    row()
                        .child(el().key("c").size(50.0, 50.0).focusable(true))
                        .child(el().key("d").size(50.0, 50.0).focusable(true)),
                ),
        )
    }
    let mut rt = Runtime::new(true, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("b", true));
    rt.frame(0.016);
    press(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("a"));
    press(&mut rt, Key::Left);
    assert_eq!(focused_key(&rt).as_deref(), Some("b"));
    press(&mut rt, Key::Up);
    assert_eq!(focused_key(&rt).as_deref(), Some("d"));
    press(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("b"));
}

#[test]
fn mid_glide_horizontal_shelf_uses_rest_position_for_vertical_move() {
    struct State;
    fn view(_: &State, _: &mut Cx<State>) -> El {
        let shelf = |key: &'static str, prefix: &'static str| {
            row()
                .key(key)
                .size(360.0, 48.0)
                .gap(20.0)
                .scroll_x()
                .children((0..6).map(move |i| btn::<State>(&format!("{prefix}{i}"))))
        };
        col()
            .size(360.0, 140.0)
            .gap(12.0)
            .directional_focus()
            .child(shelf("top", "t"))
            .child(shelf("bot", "b"))
    }

    let mut rt = Runtime::new(State, view, (400.0, 180.0), Env::new(true, 1.0));
    rt.frame(0.016);
    rt.update(|_, tx| tx.focus("t2", true));
    rt.frame(0.016);
    assert_eq!(focused_key(&rt).as_deref(), Some("t2"));

    // Glide the top shelf so t2 (layout x = 240..340) is heading to x = 0..100, directly above b0.
    rt.update(|_, tx| tx.scroll_to("top", 240.0, 0.0));
    rt.frame(0.016);
    let top_id = rt.tree.node(rt.tree.find_slot(|n| n.named("top")).expect("top shelf")).id;
    let st = rt.scroll.scrolls.get(&top_id).expect("top scroll");
    assert!(st.x.offset < 120.0, "expected top shelf still mid-glide, got offset {}", st.x.offset);
    assert!((st.x.target() - 240.0).abs() < 1.0, "expected glide target 240, got {}", st.x.target());

    // Pressing Down mid-glide must aim from t2's resting position (above b0), not its drawn one.
    press(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("b0"));
}

#[test]
fn mid_glide_vertical_page_under_pinned_top_bar_picks_row_above() {
    struct State;
    fn view(_: &State, _: &mut Cx<State>) -> El {
        col()
            .size(240.0, 240.0)
            .directional_focus()
            .child(btn::<State>("top-bar").size(200.0, 40.0))
            .child(
                col()
                    .key("page")
                    .size(240.0, 200.0)
                    .gap(60.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .children((0..6).map(|i| btn::<State>(&format!("r{i}")).size(200.0, 40.0))),
            )
    }

    let mut rt = Runtime::new(State, view, (260.0, 260.0), Env::new(true, 1.0));
    rt.frame(0.016);
    // At y = 180, r1 (100..140) is drawn at window y = -40..0 (above top-bar 0..40) and
    // r2 (200..240) is drawn at window y = 60..100.
    rt.update(|_, tx| {
        tx.scroll_to_instant("page", 0.0, 180.0);
        tx.focus("r2", true);
    });
    rt.frame(0.016);
    assert_eq!(focused_key(&rt).as_deref(), Some("r2"));

    // Glide up to y = 80 so r1 rests at window y = 60..100, between top-bar (0..40) and r2 (160..200).
    rt.update(|_, tx| tx.scroll_to("page", 0.0, 80.0));
    rt.frame(0.016);
    let page_id = rt.tree.node(rt.tree.find_slot(|n| n.named("page")).expect("page")).id;
    let st = rt.scroll.scrolls.get(&page_id).expect("page scroll");
    assert!(st.offset > 140.0, "expected page still mid-glide, got offset {}", st.offset);
    assert!((st.target_y() - 80.0).abs() < 1.0, "expected glide target 80, got {}", st.target_y());

    press(&mut rt, Key::Up);
    assert_eq!(focused_key(&rt).as_deref(), Some("r1"));
}

#[test]
fn virtual_rows_mounts_unmounted_neighbors_before_leaving_list() {
    use std::borrow::Cow;
    struct State;
    fn view(_: &State, _: &mut Cx<State>) -> El {
        col()
            .size(240.0, 180.0)
            .directional_focus()
            .child(btn::<State>("top-bar").size(200.0, 32.0))
            .child(
                col()
                    .key("vp")
                    .size(240.0, 80.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        col()
                            .key("list")
                            .w_full()
                            .virtual_overscan(0.0, 0.0)
                            .virtual_rows(
                                30,
                                40.0,
                                |_: &State, i| Cow::Owned(format!("row-{i}")),
                                |_: &State, i| {
                                    if i == 3 {
                                        // Non-focusable section header must be skipped cleanly.
                                        el().w_full().h(40.0)
                                    } else {
                                        el().w_full().h(40.0).role("button").focusable(true)
                                    }
                                },
                            ),
                    ),
            )
            .child(btn::<State>("footer").size(200.0, 32.0))
    }

    let mut rt = Runtime::new(State, view, (260.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.016);
    rt.update(|_, tx| tx.focus("row-0", true));
    rt.frame(0.016);
    assert_eq!(focused_key(&rt).as_deref(), Some("row-0"));

    // Rapid Down burst outruns the 2-row mounted window (and skips non-focusable row-3)
    // without escaping to the footer button.
    for _ in 0..5 {
        rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
    }
    rt.frame(0.016);
    assert_eq!(focused_key(&rt).as_deref(), Some("row-6"));

    // Rapid Up burst climbs back across unmounted rows without escaping to top-bar.
    for _ in 0..5 {
        rt.key(KeyEvent { key: Key::Up, mods: Mods::default() });
    }
    rt.frame(0.016);
    assert_eq!(focused_key(&rt).as_deref(), Some("row-0"));

    // Once at the real first row, Up leaves the list to the top bar.
    press(&mut rt, Key::Up);
    assert_eq!(focused_key(&rt).as_deref(), Some("top-bar"));
}

#[test]
fn virtual_cols_mounts_unmounted_neighbors_before_leaving_shelf() {
    use std::borrow::Cow;
    struct State;
    fn view(_: &State, _: &mut Cx<State>) -> El {
        row()
            .size(360.0, 80.0)
            .directional_focus()
            .child(btn::<State>("left-btn").size(60.0, 40.0))
            .child(
                row()
                    .key("strip")
                    .size(200.0, 60.0)
                    .scroll_x()
                    .child(
                        row()
                            .key("cols")
                            .h_full()
                            .virtual_overscan(0.0, 0.0)
                            .virtual_cols(
                                20,
                                100.0,
                                |_: &State, i| Cow::Owned(format!("c{i}")),
                                |_: &State, _| el().size(100.0, 40.0).role("button").focusable(true),
                            ),
                    ),
            )
            .child(btn::<State>("right-btn").size(60.0, 40.0))
    }

    let mut rt = Runtime::new(State, view, (400.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.016);
    rt.update(|_, tx| tx.focus("c0", true));
    rt.frame(0.016);
    assert_eq!(focused_key(&rt).as_deref(), Some("c0"));

    // Rapid Right burst mounts and focuses unmounted columns instead of leaving to right-btn.
    for _ in 0..5 {
        rt.key(KeyEvent { key: Key::Right, mods: Mods::default() });
    }
    rt.frame(0.016);
    assert_eq!(focused_key(&rt).as_deref(), Some("c5"));

    // Rapid Left burst returns to c0, and one more Left leaves to left-btn.
    for _ in 0..5 {
        rt.key(KeyEvent { key: Key::Left, mods: Mods::default() });
    }
    rt.frame(0.016);
    assert_eq!(focused_key(&rt).as_deref(), Some("c0"));

    press(&mut rt, Key::Left);
    assert_eq!(focused_key(&rt).as_deref(), Some("left-btn"));
}

#[test]
fn virtual_rows_mounted_shelf_preserves_cross_axis_alignment() {
    use std::borrow::Cow;
    struct State;
    fn view(_: &State, _: &mut Cx<State>) -> El {
        col()
            .size(360.0, 80.0)
            .directional_focus()
            .child(
                col()
                    .key("vp")
                    .size(360.0, 40.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        col()
                            .key("shelves")
                            .w_full()
                            .virtual_overscan(0.0, 0.0)
                            .virtual_rows(
                                10,
                                40.0,
                                |_: &State, r| Cow::Owned(format!("shelf-{r}")),
                                |_: &State, r| {
                                    row()
                                        .w_full()
                                        .h(40.0)
                                        .gap(20.0)
                                        .children((0..3).map(move |c| btn::<State>(&format!("s{r}-c{c}"))))
                                },
                            ),
                    ),
            )
    }

    let mut rt = Runtime::new(State, view, (400.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.016);
    rt.update(|_, tx| tx.focus("s0-c1", true));
    rt.frame(0.016);
    assert_eq!(focused_key(&rt).as_deref(), Some("s0-c1"));

    // Stepping Down into unmounted shelf-1 lands on the aligned middle card s1-c1.
    press(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("s1-c1"));
}

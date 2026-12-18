//! Regression tests for `TabStrip` / `Tabs` parity, `sibling_close` Tab-stop independence,
//! `press_on_return(false)`, `aria_disabled`, `selected_opt(None)`, `TabClosePlacement::Leading`,
//! `on_drag_cancel`, `on_middle_press`, `help_when_truncated`, `TabDropOnto`, and `tear_out`
//! (`#8824`).

use rune::{Cx, El, Env, Key, KeyEvent, Mods, Orientation, PointerButton, Runtime, col, row, text};

use super::*;
use crate::{RovingAxis, TabActivation};

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"]
        .as_array()?
        .iter()
        .find_map(|c| find_a11y(c, key))
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| e.focused)
        .and_then(|e| e.key)
}

fn send_key<S: 'static>(rt: &mut Runtime<S>, key: Key, mods: Mods, t: &mut f64) {
    rt.key(KeyEvent { key, mods });
    *t += 0.016;
    rt.frame(*t);
}

#[test]
fn sibling_close_is_independent_tab_stop_and_not_roving_item() {
    fn view(selected: &usize, _: &mut Cx<usize>) -> El {
        let strip = TabStrip::new("sc")
            .selected(*selected)
            .on_select(|s: &mut usize, i, _| *s = i)
            .sibling_close(true)
            .close_tab_stop(true)
            .close_placement(TabClosePlacement::Leading)
            .tab(TabStripItem::new("a", "Alpha").closable(true))
            .tab(TabStripItem::new("b", "Beta").closable(true))
            .render_tab(|st| row().size(60.0, 24.0).child(text(st.label)))
            .render_close(|_| row().size(14.0, 14.0).child(text("x")))
            .build();
        col()
            .size(320.0, 80.0)
            .child(row().key("before").size(30.0, 20.0).focusable(true))
            .child(strip)
            .child(row().key("after").size(30.0, 20.0).focusable(true))
    }

    let mut rt = Runtime::new(0usize, view, (320.0, 80.0), Env::new(true, 1.0));
    let mut t = 0.0;
    rt.frame(t);

    // Leading placement puts close button to the left of its sibling tab.
    let elems = rt.elements();
    let tab0_x = elems
        .iter()
        .find(|e| e.key.as_deref() == Some("sc-tab-0"))
        .unwrap()
        .rect[0];
    let close0_x = elems
        .iter()
        .find(|e| e.key.as_deref() == Some("sc-close-0"))
        .unwrap()
        .rect[0];
    assert!(
        close0_x < tab0_x,
        "leading close must precede tab: close={close0_x} tab={tab0_x}"
    );

    // With TabClosePlacement::Leading, DOM order is sc-close-0, sc-tab-0, sc-close-1, sc-tab-1.
    // Right skips sc-close-1 and selects/focuses sc-tab-1; Tab advances to after, while Shift+Tab
    // steps back to sc-close-1 and Tab returns to sc-tab-1.
    send_key(&mut rt, Key::Tab, Mods::default(), &mut t);
    assert_eq!(focused_key(&rt).as_deref(), Some("before"));
    send_key(&mut rt, Key::Tab, Mods::default(), &mut t);
    assert_eq!(focused_key(&rt).as_deref(), Some("sc-close-0"));
    send_key(&mut rt, Key::Tab, Mods::default(), &mut t);
    assert_eq!(focused_key(&rt).as_deref(), Some("sc-tab-0"));
    send_key(&mut rt, Key::Right, Mods::default(), &mut t);
    assert_eq!(focused_key(&rt).as_deref(), Some("sc-tab-1"));
    assert_eq!(rt.state, 1);
    send_key(&mut rt, Key::Tab, Mods::default(), &mut t);
    assert_eq!(focused_key(&rt).as_deref(), Some("after"));
    let shift = Mods { shift: true, ..Mods::default() };
    send_key(&mut rt, Key::Tab, shift, &mut t);
    assert_eq!(focused_key(&rt).as_deref(), Some("sc-tab-1"));
    send_key(&mut rt, Key::Tab, shift, &mut t);
    assert_eq!(focused_key(&rt).as_deref(), Some("sc-close-1"));
    send_key(&mut rt, Key::Tab, Mods::default(), &mut t);
    assert_eq!(focused_key(&rt).as_deref(), Some("sc-tab-1"));
}

#[test]
fn tab_strip_preserves_explicit_label_unselected_opt_leading_nested_close_and_help() {
    let built = TabStrip::new("par")
        .selected_opt(None)
        .wrap(false)
        .axis(RovingAxis::Horizontal)
        .close_placement(TabClosePlacement::Leading)
        .help_when_truncated(true)
        .tab(TabStripItem::new("a", "Alpha").closable(true))
        .tab(TabStripItem::new("b", "Beta").help_target("title"))
        .tab(TabStripItem::new("c", "Gamma"))
        .render_tab(|st| {
            let base = row().size(80.0, 24.0).child(text(st.label).key("title"));
            match st.id {
                "a" => base.label("Custom Alpha"),
                "c" => base.help("Explicit tip"),
                _ => base,
            }
        })
        .render_close(|_| row().size(12.0, 12.0).child(text("x")))
        .build();

    let tab0 = &built.children[0];
    assert_eq!(tab0.label_ref(), Some("Custom Alpha"));
    assert_eq!(tab0.children[0].key_ref(), Some("par-close-0"));
    assert_eq!(tab0.cold.help.as_deref(), Some("Alpha"));
    assert!(tab0.cold.help_cut);

    let tab1 = &built.children[1];
    assert_eq!(tab1.cold.help.as_deref(), Some("Beta"));
    assert_eq!(tab1.cold.rare.help_cut_target.as_deref(), Some("title"));
    let tab2 = &built.children[2];
    assert_eq!(tab2.cold.help.as_deref(), Some("Explicit tip"));
    assert!(!tab2.cold.help_cut);

    fn view(_: &(), _: &mut Cx<()>) -> El {
        TabStrip::new("un")
            .selected_opt(None)
            .wrap(false)
            .tab(TabStripItem::new("a", "Alpha"))
            .tab(TabStripItem::new("b", "Beta"))
            .render_tab(|st| row().size(60.0, 24.0).child(text(st.label)))
            .build()
    }
    let mut rt = Runtime::new((), view, (200.0, 40.0), Env::new(true, 1.0));
    let mut t = 0.0;
    rt.frame(t);
    let tree = rt.accessibility_json();
    for k in ["un-tab-0", "un-tab-1"] {
        let node = find_a11y(&tree, k).unwrap();
        assert!(
            !node["states"]
                .as_array()
                .is_some_and(|s| s.iter().any(|v| v == "selected"))
        );
    }
    rt.update(|_, tx| tx.focus("un-tab-0", true));
    t += 0.016;
    rt.frame(t);
    send_key(&mut rt, Key::Left, Mods::default(), &mut t);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("un-tab-0"),
        "wrap(false) clamps left"
    );
    send_key(&mut rt, Key::Down, Mods::default(), &mut t);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("un-tab-0"),
        "horizontal axis ignores Down"
    );
    send_key(&mut rt, Key::Right, Mods::default(), &mut t);
    assert_eq!(focused_key(&rt).as_deref(), Some("un-tab-1"));
    send_key(&mut rt, Key::Right, Mods::default(), &mut t);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("un-tab-1"),
        "wrap(false) clamps right"
    );
}

#[test]
fn tab_strip_disabled_aria_disabled_press_on_return_and_middle_press() {
    #[derive(Default)]
    struct App {
        selected: Vec<usize>,
        middle: Vec<&'static str>,
        enter_fell_through: usize,
        reorders: usize,
    }

    fn view(_: &App, _: &mut Cx<App>) -> El {
        let strip = TabStrip::new("st")
            .activation(TabActivation::Manual)
            .selected(0)
            .tab(TabStripItem::new("a", "Alpha").press_on_return(false))
            .tab(TabStripItem::new("b", "Beta").aria_disabled(true))
            .tab(TabStripItem::new("c", "Gamma").disabled(true))
            .on_select(|s: &mut App, i, _| s.selected.push(i))
            .on_reorder(|s: &mut App, _, _| s.reorders += 1)
            .on_middle_press(|s: &mut App, _, _| s.middle.push("builder"))
            .render_tab(|st| {
                let mut r = row().size(60.0, 24.0).child(text(st.label));
                if st.id == "a" {
                    r = r.on_middle_press(|s: &mut App| s.middle.push("caller"));
                }
                r
            })
            .build();
        col()
            .size(240.0, 40.0)
            .on_key(|s: &mut App, ev, _| {
                if ev.key == Key::Enter {
                    s.enter_fell_through += 1;
                    true
                } else {
                    false
                }
            })
            .child(strip)
    }

    let mut rt = Runtime::new(App::default(), view, (240.0, 40.0), Env::new(true, 1.0));
    let mut t = 0.0;
    rt.frame(t);

    let elems = rt.elements();
    let tab1 = elems
        .iter()
        .find(|e| e.key.as_deref() == Some("st-tab-1"))
        .unwrap();
    let tab2 = elems
        .iter()
        .find(|e| e.key.as_deref() == Some("st-tab-2"))
        .unwrap();
    // ElementInfo::disabled reports true for both aria-disabled and disabled; distinguish them by
    // focusability (aria-disabled stays focusable while disabled is skipped/unfocusable).
    assert!(tab1.focusable);
    assert!(tab1.disabled);
    assert!(!tab2.focusable);
    assert!(tab2.disabled);

    rt.update(|_, tx| tx.focus("st-tab-0", true));
    t += 0.016;
    rt.frame(t);
    send_key(&mut rt, Key::Enter, Mods::default(), &mut t);
    assert_eq!(rt.state.enter_fell_through, 1);
    assert!(rt.state.selected.is_empty());
    send_key(&mut rt, Key::Text(" ".into()), Mods::default(), &mut t);
    assert_eq!(rt.state.selected, vec![0]);

    send_key(&mut rt, Key::Right, Mods::default(), &mut t);
    assert_eq!(focused_key(&rt).as_deref(), Some("st-tab-1"));
    send_key(&mut rt, Key::Text(" ".into()), Mods::default(), &mut t);
    send_key(&mut rt, Key::Enter, Mods::default(), &mut t);
    send_key(
        &mut rt,
        Key::Left,
        Mods {
            alt: true,
            ..Mods::default()
        },
        &mut t,
    );
    assert_eq!(rt.state.selected, vec![0]);
    assert_eq!(rt.state.reorders, 0);
    // Arrow-right from st-tab-1 skips disabled st-tab-2 and wraps back to st-tab-0 (wrap defaults to true).
    send_key(&mut rt, Key::Right, Mods::default(), &mut t);
    assert_eq!(focused_key(&rt).as_deref(), Some("st-tab-0"));

    let r0 = elems
        .iter()
        .find(|e| e.key.as_deref() == Some("st-tab-0"))
        .unwrap()
        .rect;
    let (x0, y0) = (r0[0] + 10.0, r0[1] + 10.0);
    rt.pointer_move(x0, y0);
    rt.button_down(x0, y0, PointerButton::Middle);
    rt.button_up(x0, y0, PointerButton::Middle);
    t += 0.016;
    rt.frame(t);
    assert_eq!(rt.state.middle, vec!["caller", "builder"]);

    let r2 = elems
        .iter()
        .find(|e| e.key.as_deref() == Some("st-tab-2"))
        .unwrap()
        .rect;
    let (x2, y2) = (r2[0] + 10.0, r2[1] + 10.0);
    rt.pointer_move(x2, y2);
    rt.button_down(x2, y2, PointerButton::Middle);
    rt.button_up(x2, y2, PointerButton::Middle);
    t += 0.016;
    rt.frame(t);
    assert_eq!(rt.state.middle, vec!["caller", "builder"]);
}

#[test]
fn tab_strip_drag_cancel_drop_onto_and_tear_out_hysteresis() {
    let pitches = [100.0, 100.0, 100.0];
    let allow = [true, true, false];
    assert_eq!(
        resolve_drop_onto_slot(&pitches, &allow, 0, 0, 3, 50.0, 74.0),
        None
    );
    assert_eq!(
        resolve_drop_onto_slot(&pitches, &allow, 0, 0, 3, 50.0, 75.0),
        Some(1)
    );
    assert_eq!(
        resolve_drop_onto_slot(&pitches, &allow, 0, 0, 3, 50.0, 124.0),
        Some(1)
    );
    assert_eq!(
        resolve_drop_onto_slot(&pitches, &allow, 0, 0, 3, 50.0, 125.0),
        None
    );
    assert_eq!(
        resolve_drop_onto_slot(&pitches, &allow, 0, 0, 3, 50.0, 200.0),
        None
    );
    // Reversed and empty partition bounds must return None without panicking.
    assert_eq!(resolve_drop_onto_slot(&pitches, &allow, 1, 3, 1, 50.0, 0.0), None);
    assert_eq!(resolve_drop_onto_slot(&pitches, &allow, 0, 2, 0, 50.0, 0.0), None);
    assert_eq!(resolve_drop_onto_slot(&pitches, &allow, 1, 2, 2, 50.0, 0.0), None);

    #[derive(Default)]
    struct App {
        drag: TabDragState,
        lone_tab: bool,
        allow_lone_tear: bool,
        use_tear: bool,
        tear_moves: Vec<bool>,
        tear_outs: Vec<String>,
        drop_ontos: Vec<TabDropOnto>,
        cancels: Vec<(usize, String)>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut strip = TabStrip::new("dg")
            .selected(0)
            .default_pitch(100.0)
            .drag_state(&s.drag, |a: &mut App| &mut a.drag)
            .allow_drop_onto(true)
            .on_tear_move(|a: &mut App, ev| a.tear_moves.push(ev.torn))
            .on_tear_out(|a: &mut App, ev| a.tear_outs.push(ev.id))
            .on_drop_onto(|a: &mut App, ev| a.drop_ontos.push(ev))
            .on_drag_cancel(|a: &mut App, i, id| a.cancels.push((i, id.to_owned())))
            .render_tab(|st| row().size(100.0, 24.0).child(text(st.label)))
            .tab(TabStripItem::new("a", "Alpha"));
        if !s.lone_tab {
            strip = strip
                .tab(TabStripItem::new("b", "Beta"))
                .tab(TabStripItem::new("c", "Gamma").allow_drop_onto(false));
        }
        strip = if s.use_tear {
            strip.tear_out(Some(TearOutSpec {
                detach_distance: 36.0,
                reattach_distance: 24.0,
                lone: s.allow_lone_tear,
            }))
        } else {
            strip.cancel_outside_cross(20.0)
        };
        col().size(320.0, 200.0).child(strip.build())
    }

    let mut rt = Runtime::new(
        App {
            use_tear: true,
            ..App::default()
        },
        view,
        (320.0, 200.0),
        Env::new(true, 1.0),
    );
    let mut t = 0.0;
    rt.frame(t);
    let step = |rt: &mut Runtime<App>, t: &mut f64| {
        *t += 0.016;
        rt.frame(*t);
    };

    // Drag down past detach (40 >= 36) -> torn; back into hysteresis (30 > 24) -> still torn;
    // back to 10 (<= 24) and over middle of tab 1 (x = 150) -> reattach + drop_onto(1).
    rt.pointer_move(50.0, 12.0);
    step(&mut rt, &mut t);
    rt.pointer_down(50.0, 12.0);
    step(&mut rt, &mut t);
    rt.pointer_move(50.0, 52.0);
    step(&mut rt, &mut t);
    assert!(rt.state.drag.is_torn_out());
    assert_eq!(rt.state.drag.drop_onto_target(), None);
    rt.pointer_move(50.0, 42.0);
    step(&mut rt, &mut t);
    assert!(rt.state.drag.is_torn_out());
    rt.pointer_move(150.0, 22.0);
    step(&mut rt, &mut t);
    assert!(!rt.state.drag.is_torn_out());
    assert_eq!(rt.state.drag.drop_onto_target(), Some(1));
    assert_eq!(rt.state.drag.target_index(), None);
    rt.pointer_up(150.0, 22.0);
    step(&mut rt, &mut t);
    assert_eq!(rt.state.tear_moves, vec![true, true, false]);
    assert_eq!(
        rt.state.drop_ontos,
        vec![TabDropOnto {
            id: "a".into(),
            index: 0,
            target_id: "b".into(),
            target_index: 1
        }]
    );

    // Lone tab with lone == false does not tear out; with lone == true it emits on_tear_out.
    rt.update(|s, _| s.lone_tab = true);
    step(&mut rt, &mut t);
    rt.pointer_move(50.0, 12.0);
    rt.pointer_down(50.0, 12.0);
    step(&mut rt, &mut t);
    rt.pointer_move(50.0, 92.0);
    step(&mut rt, &mut t);
    assert!(!rt.state.drag.is_torn_out());
    rt.pointer_up(50.0, 92.0);
    step(&mut rt, &mut t);
    assert!(rt.state.tear_outs.is_empty());

    rt.update(|s, _| s.allow_lone_tear = true);
    step(&mut rt, &mut t);
    rt.pointer_move(50.0, 12.0);
    rt.pointer_down(50.0, 12.0);
    step(&mut rt, &mut t);
    rt.pointer_move(50.0, 92.0);
    step(&mut rt, &mut t);
    assert!(rt.state.drag.is_torn_out());
    rt.pointer_up(50.0, 92.0);
    step(&mut rt, &mut t);
    assert_eq!(rt.state.tear_outs, vec!["a"]);

    // Without tear_out, releasing past cancel_outside_cross fires on_drag_cancel.
    rt.update(|s, _| {
        s.lone_tab = false;
        s.use_tear = false;
    });
    step(&mut rt, &mut t);
    rt.pointer_move(50.0, 12.0);
    rt.pointer_down(50.0, 12.0);
    step(&mut rt, &mut t);
    rt.pointer_move(50.0, 62.0);
    step(&mut rt, &mut t);
    rt.pointer_up(50.0, 62.0);
    step(&mut rt, &mut t);
    assert_eq!(rt.state.cancels, vec![(0, "a".to_owned())]);

    // Exhaustive Eq TabDragCommit and original TabStripItemState struct literal remain intact.
    fn assert_eq_trait<T: Eq>() {}
    assert_eq_trait::<TabDragCommit>();
    let _literal = TabStripItemState {
        index: 0,
        id: "a",
        label: "Alpha",
        selected: true,
        disabled: false,
        pinned: false,
        closable: false,
        dragging: false,
        drop_target: false,
        close_tab_stop: false,
    };
    let meta_log = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let meta_cb = std::rc::Rc::clone(&meta_log);
    let _built = TabStrip::new("meta")
        .tab(TabStripItem::new("a", "Alpha").aria_disabled(true))
        .render_tab_with_meta(move |_st, m| {
            meta_cb.borrow_mut().push((m.aria_disabled, m.drop_onto_target));
            row()
        })
        .build();
    assert_eq!(*meta_log.borrow(), vec![(true, false)]);
}

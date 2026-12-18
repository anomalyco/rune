use std::rc::Rc;

use rune::{Cx, Drag, El, Env, Key, KeyEvent, Mods, Orientation, Phase, Runtime, row, text};

use super::*;

fn find_a11y<'a>(v: &'a rune::rune_json::Value, k: &str) -> Option<&'a rune::rune_json::Value> {
    if v["key"] == k {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, k))
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn send_key<S: 'static>(rt: &mut Runtime<S>, key: Key, mods: Mods, t: &mut f64) {
    rt.key(KeyEvent { key, mods });
    *t += 0.016;
    rt.frame(*t);
}

#[test]
fn tab_drag_state_enforces_slop_partitions_cancel_and_swallow() {
    let mut drag = TabDragState::new();
    let pitches = vec![40.0, 100.0, 100.0, 100.0];
    // Tab 1 is unpinned; partition is 1..4.
    drag.begin_press(1, false, pitches.clone(), 1, 4);
    assert!(!drag.is_dragging());

    drag.update_drag(2.0, 1.0, Some(40.0));
    assert!(!drag.is_dragging(), "inside slop");

    // Drag right past tab 2 midpoint (50 pt) -> target slot 2.
    drag.update_drag(65.0, 0.0, Some(40.0));
    assert!(drag.is_dragging());
    assert_eq!(drag.dragged_index(), Some(1));
    assert_eq!(drag.target_index(), Some(2));

    // Drag left toward pinned slot 0 while inside the lane -> clamped to lo = 1.
    drag.update_drag(-80.0, 0.0, Some(40.0));
    assert_eq!(drag.target_index(), Some(1));

    // Drag past min_d - pitch (-100.0) exits the lane cleanly.
    drag.update_drag(-120.0, 0.0, Some(40.0));
    assert!(matches!(drag.phase(), TabDragPhase::Dragging { over_lane: false, .. }));
    assert_eq!(drag.target_index(), None);

    // Move back to slot 3 and release -> Reorder { 1 -> 3 }.
    drag.update_drag(180.0, 0.0, Some(40.0));
    assert_eq!(drag.finish_drag(false), TabDragCommit::Reorder { from: 1, to: 3 });
    assert!(!drag.is_dragging());
    assert!(drag.take_swallow_click());
    assert!(!drag.take_swallow_click());

    // Tear-out past cross-axis threshold cancels cleanly.
    drag.begin_press(1, false, pitches, 1, 4);
    drag.update_drag(80.0, 60.0, Some(40.0));
    assert_eq!(drag.target_index(), None);
    assert_eq!(drag.finish_drag(false), TabDragCommit::Cancelled { from: 1 });
}

#[test]
fn tab_partition_for_groups_respects_pinned_and_group_barriers() {
    assert_eq!(tab_partition_for_groups(0, 6, 2, true, &[2..4]), 0..2);
    assert_eq!(tab_partition_for_groups(2, 6, 2, false, &[2..4]), 2..4);
    assert_eq!(tab_partition_for_groups(4, 6, 2, false, &[2..4]), 4..6);
}

#[test]
fn tab_strip_builder_supports_close_tab_stop_and_keyboard_reorder() {
    #[derive(Default)]
    struct App {
        tabs: Vec<(&'static str, &'static str, bool)>,
        active: usize,
        closed: Vec<String>,
        drag: TabDragState,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut strip = TabStrip::new("docs")
            .label("Open documents")
            .orientation(Orientation::Horizontal)
            .selected(s.active)
            .close_tab_stop(true)
            .default_pitch(80.0)
            .drag_state(&s.drag, |a: &mut App| &mut a.drag)
            .on_select(|a: &mut App, idx, _| a.active = idx)
            .on_close(|a: &mut App, _, id| a.closed.push(id.to_owned()))
            .on_reorder(|a: &mut App, from, to| {
                if apply_tab_reorder(&mut a.tabs, from, to) {
                    a.active = to;
                }
            })
            .render_tab(|st| row().size(80.0, 28.0).child(text(st.label)))
            .render_close(|_| row().size(16.0, 16.0).child(text("x")));

        for &(id, lbl, pinned) in &s.tabs {
            strip = strip.tab(TabStripItem::new(id, lbl).pinned(pinned).closable(!pinned));
        }
        strip.build()
    }

    let init = App {
        tabs: vec![("pin", "Pinned", true), ("a", "Alpha", false), ("b", "Beta", false)],
        active: 1,
        closed: Vec::new(),
        drag: TabDragState::new(),
    };
    let mut rt = Runtime::new(init, view, (320.0, 48.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let a11y = rt.accessibility_json();
    let list = find_a11y(&a11y, "docs-tablist").expect("tablist");
    assert_eq!(list["role"], "tab-list");
    let close_a = find_a11y(&a11y, "docs-close-1").expect("close button");
    assert_eq!(close_a["role"], "button");
    assert_eq!(close_a["name"], "Close Alpha");
    assert!(
        close_a["actions"].as_array().is_some_and(|a| a.iter().any(|x| x == "focus")),
        "close_tab_stop(true) makes close button focusable"
    );

    // Focus Alpha (index 1, the selected tab in the focus group) via Tab and press Alt+Right -> swaps with Beta (index 2).
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(0.016);
    rt.key(KeyEvent { key: Key::Right, mods: Mods { alt: true, ..Mods::default() } });
    rt.frame(0.032);
    assert_eq!(rt.state.tabs.iter().map(|t| t.0).collect::<Vec<_>>(), vec!["pin", "b", "a"]);
    assert_eq!(rt.state.active, 2);

    // Alt+Left back to 1, then another Alt+Left must NOT cross into pinned slot 0.
    rt.key(KeyEvent { key: Key::Left, mods: Mods { alt: true, ..Mods::default() } });
    rt.frame(0.048);
    rt.key(KeyEvent { key: Key::Left, mods: Mods { alt: true, ..Mods::default() } });
    rt.frame(0.064);
    assert_eq!(rt.state.tabs.iter().map(|t| t.0).collect::<Vec<_>>(), vec!["pin", "a", "b"]);
}

#[test]
fn tab_strip_erased_mounts_without_generic_state_type() {
    struct StateA {
        sel: usize,
    }
    struct StateB {
        sel: usize,
    }

    fn build_strip(sel: usize, on_select: crate::ItemHandler) -> El {
        TabStrip::new("erased")
            .selected(sel)
            .close_tab_stop(false)
            .tab(TabStripItem::new("x", "X").closable(true))
            .tab(TabStripItem::new("y", "Y").closable(true))
            .render_tab(|st| row().size(60.0, 24.0).child(text(st.label)))
            .render_close(|_| row().size(12.0, 12.0).child(text("x")))
            .on_select_handler(on_select)
            .build()
    }

    let mut rta = Runtime::new(
        StateA { sel: 0 },
        |s, _| build_strip(s.sel, Rc::new(|st, i, _, _| st.downcast::<StateA>().sel = i)),
        (200.0, 40.0),
        Env::new(true, 1.0),
    );
    let mut rtb = Runtime::new(
        StateB { sel: 1 },
        |s, _| build_strip(s.sel, Rc::new(|st, i, _, _| st.downcast::<StateB>().sel = i)),
        (200.0, 40.0),
        Env::new(true, 1.0),
    );
    rta.frame(0.0);
    rtb.frame(0.0);

    let a11y_a = rta.accessibility_json();
    let close_x = find_a11y(&a11y_a, "erased-close-0").expect("close x");
    let has_focus = close_x["actions"]
        .as_array()
        .is_some_and(|a| a.iter().any(|x| x == "focus"));
    assert!(!has_focus, "close_tab_stop(false) keeps close button out of Tab order");
}

#[test]
fn tab_drag_state_default_and_custom_drag_threshold() {
    let def = TabDragState::default();
    assert_eq!(def.drag_threshold(), TAB_DRAG_SLOP);

    let mut custom = TabDragState::new().with_drag_threshold(10.0);
    assert_eq!(custom.drag_threshold(), 10.0);
    custom.begin_press(0, false, vec![80.0, 80.0], 0, 2);
    custom.update_drag(6.0, 0.0, None);
    assert!(!custom.is_dragging(), "6 pt < 10 pt custom threshold");
    custom.update_drag(12.0, 0.0, None);
    assert!(custom.is_dragging(), "12 pt >= 10 pt promotes to dragging");

    custom.set_drag_threshold(-5.0);
    assert_eq!(custom.drag_threshold(), 0.0);
}

#[test]
fn tab_strip_sibling_close_custom_labels_alt_shift_and_rtl() {
    struct App {
        tabs: Vec<(&'static str, &'static str)>,
        active: usize,
        dir: rune::Direction,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut strip = TabStrip::new("sib")
            .orientation(Orientation::Horizontal)
            .selected(s.active)
            .sibling_close(true)
            .drag_threshold(8.0)
            .on_reorder(|a: &mut App, from, to| {
                if apply_tab_reorder(&mut a.tabs, from, to) {
                    a.active = to;
                }
            })
            .render_tab(|st| row().size(60.0, 24.0).child(text(st.label)))
            .render_tab_wrapper(|st, tab, close| {
                row().key(format!("wrap-{}", st.id)).role("none").child(tab).children(close)
            })
            .render_close(|st| {
                let mut el = row().size(12.0, 12.0).child(text("x"));
                if st.id == "a" {
                    el = el.label("Dismiss Alpha explicit");
                }
                el
            });

        for &(id, lbl) in &s.tabs {
            let mut item = TabStripItem::new(id, lbl).closable(true);
            if id == "b" {
                item = item.close_label("Remove Beta");
            }
            strip = strip.tab(item);
        }
        rune::col().dir(s.dir).size(260.0, 40.0).child(strip.build())
    }

    let mut rt = Runtime::new(
        App { tabs: vec![("a", "Alpha"), ("b", "Beta")], active: 0, dir: rune::Direction::Ltr },
        view,
        (260.0, 40.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let a11y = rt.accessibility_json();
    let tab0 = find_a11y(&a11y, "sib-tab-0").expect("tab 0");
    let close0 = find_a11y(&a11y, "sib-close-0").expect("close 0");
    let close1 = find_a11y(&a11y, "sib-close-1").expect("close 1");
    assert_eq!(tab0["role"], "tab");
    assert!(find_a11y(tab0, "sib-close-0").is_none(), "sibling_close must never nest close inside role=tab");
    assert_eq!(close0["name"], "Dismiss Alpha explicit");
    assert_eq!(close1["name"], "Remove Beta");

    // Alt+Shift+Right reorders in LTR, and Alt+Shift+Right moves backward in RTL.
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(0.016);
    rt.key(KeyEvent { key: Key::Right, mods: Mods { alt: true, shift: true, ..Mods::default() } });
    rt.frame(0.032);
    assert_eq!(rt.state.tabs.iter().map(|t| t.0).collect::<Vec<_>>(), vec!["b", "a"]);

    rt.update(|s, _| s.dir = rune::Direction::Rtl);
    rt.frame(0.048);
    rt.key(KeyEvent { key: Key::Right, mods: Mods { alt: true, shift: true, ..Mods::default() } });
    rt.frame(0.064);
    assert_eq!(rt.state.tabs.iter().map(|t| t.0).collect::<Vec<_>>(), vec!["a", "b"]);
}

#[test]
fn tab_strip_render_tab_wrapper_never_nests_close_without_sibling_close_flag() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        TabStrip::new("wraponly")
            .tab(TabStripItem::new("a", "Alpha").closable(true))
            .render_tab(|st| row().size(60.0, 24.0).child(text(st.label)))
            .render_close(|_| row().size(12.0, 12.0).child(text("x")))
            .render_tab_wrapper(|st, tab, close| {
                assert!(close.is_some(), "closable tab must receive close button as 3rd argument");
                row().key(format!("only-wrap-{}", st.id)).role("none").child(tab).children(close)
            })
            .build()
    }

    let mut rt = Runtime::new((), view, (200.0, 40.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let a11y = rt.accessibility_json();
    let tab0 = find_a11y(&a11y, "wraponly-tab-0").expect("tab 0");
    assert!(
        find_a11y(tab0, "wraponly-close-0").is_none(),
        "render_tab_wrapper must never nest close inside role=tab even when sibling_close is false"
    );
    assert_eq!(find_a11y(&a11y, "wraponly-close-0").expect("sibling close")["role"], "button");
}

#[test]
fn tab_strip_zero_drag_threshold_stationary_click_still_selects() {
    #[derive(Default)]
    struct App {
        active: usize,
        drag: TabDragState,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        TabStrip::new("zero")
            .selected(s.active)
            .drag_threshold(0.0)
            .drag_state(&s.drag, |a: &mut App| &mut a.drag)
            .on_select(|a: &mut App, idx, _| a.active = idx)
            .on_reorder(|_: &mut App, _, _| {})
            .tab(TabStripItem::new("a", "Alpha"))
            .tab(TabStripItem::new("b", "Beta"))
            .render_tab(|st| row().size(80.0, 28.0).child(text(st.label)))
            .build()
    }

    let mut rt = Runtime::new(App::default(), view, (240.0, 40.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let r1 = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("zero-tab-1"))
        .expect("tab 1")
        .rect;
    let (cx, cy) = (r1[0] + r1[2] * 0.5, r1[1] + r1[3] * 0.5);
    rt.pointer_move(cx, cy);
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    rt.frame(0.016);
    assert_eq!(rt.state.active, 1, "stationary click with drag_threshold(0.0) must still select tab");
    assert!(!rt.state.drag.is_dragging());

    // Direct state check: 0-distance update stays Pressed, nonzero movement promotes immediately.
    let mut drag = TabDragState::new().with_drag_threshold(0.0);
    drag.begin_press(0, false, vec![80.0, 80.0], 0, 2);
    drag.update_drag(0.0, 0.0, None);
    assert!(!drag.is_dragging(), "0.0 travel must not promote to dragging");
    drag.update_drag(0.5, 0.0, None);
    assert!(drag.is_dragging(), "nonzero travel promotes immediately when slop == 0.0");
}

#[test]
fn tab_strip_reorder_and_width_guards_handle_empty_and_extreme_inputs() {
    // Empty pinned/unpinned partitions return `base_lo..base_lo` without inverting clamp bounds.
    assert_eq!(partition_bounds(0, 0, 0, true, &[]), 0..0);
    assert_eq!(partition_bounds(0, 0, 0, false, &[]), 0..0);
    assert_eq!(partition_bounds(0, 3, 0, true, &[]), 0..0);
    assert_eq!(partition_bounds(2, 3, 3, false, &[]), 3..3);
    assert_eq!(partition_bounds(10, 3, 5, false, &[]), 3..3);

    // Empty or short `barriers` slices bound both scans to `barriers.len()` instead of `count`.
    assert_eq!(partition_bounds(0, usize::MAX, 0, false, &[]), 0..usize::MAX);
    assert_eq!(partition_bounds(usize::MAX - 1, usize::MAX, 0, false, &[]), 0..usize::MAX);
    let barriers = [false, true, false];
    assert_eq!(partition_bounds(0, usize::MAX, 0, false, &barriers), 0..1);
    assert_eq!(partition_bounds(usize::MAX - 1, usize::MAX, 0, false, &barriers), 1..usize::MAX);
    assert_eq!(partition_bounds(10, usize::MAX, 10, false, &barriers), 10..usize::MAX);
    let trailing = [false, false, true];
    assert_eq!(partition_bounds(0, usize::MAX, 0, false, &trailing), 0..2);
    assert_eq!(partition_bounds(usize::MAX - 1, usize::MAX, 0, false, &trailing), 2..usize::MAX);

    // Negative and non-finite pitches are treated as 0.0; NaN travel stays at `(index, 0.0)`.
    let pitches = [-40.0, f32::NAN, 80.0, f32::INFINITY, 100.0, f32::NEG_INFINITY];
    assert_eq!(lane_delta_bounds(&pitches, 2, 0, pitches.len()), (0.0, 100.0));
    assert_eq!(lane_delta_bounds(&pitches, usize::MAX, 0, pitches.len()), (-180.0, 0.0));
    let (to_nan, delta_nan) = resolve_reorder_slot(&pitches, 2, 0, pitches.len(), f32::NAN);
    assert_eq!(to_nan, 2);
    assert_eq!(delta_nan, 0.0);
    assert_eq!(resolve_reorder_slot(&pitches, 2, 0, pitches.len(), 60.0), (4, 60.0));
    assert_eq!(resolve_reorder_slot(&pitches, 4, 0, pitches.len(), -50.0), (2, -50.0));
    assert_eq!(
        resolve_reorder_slot(&pitches, usize::MAX, 0, pitches.len(), 10.0),
        (usize::MAX, 0.0)
    );

    // Out-of-bounds indices or mismatched slice lengths keep `(range.start, group_index)`.
    let ranges = [0..1, 1..3, 3..4];
    let flags = [false, true];
    let g = 1..3;
    assert_eq!(group_reorder_destination(0, 2, 0, &g, &ranges, &flags), (1, 0));
    assert_eq!(group_reorder_destination(2, 0, 1, &g, &ranges, &flags), (1, 1));
    assert_eq!(group_reorder_destination(0, 0, 1, &g, &[], &[]), (1, 1));
    let full_flags = [false, true, true];
    assert_eq!(
        group_reorder_destination(0, 2, usize::MAX, &(0..1), &ranges, &full_flags),
        (3, usize::MAX)
    );

    // `shrink_tab_width` saturates `unpinned + pinned` and clamps cleanly.
    assert_eq!(shrink_tab_width(100.0, usize::MAX, usize::MAX, 10.0, 28.0, 200.0, 4.0), 28.0);
}

#[test]
fn tab_strip_manual_activation_focuses_unselected_tab_and_keeps_single_tab_stop() {
    #[derive(Default)]
    struct App {
        active: usize,
        close_tab_stop: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let strip = TabStrip::new("man")
            .activation(crate::TabActivation::Manual)
            .selected(s.active)
            .close_tab_stop(s.close_tab_stop)
            .tab(TabStripItem::new("a", "Alpha"))
            .tab(TabStripItem::new("b", "Beta").disabled(true))
            .tab(TabStripItem::new("c", "Gamma").closable(true))
            .tab(TabStripItem::new("d", "Delta"))
            .on_select(|a: &mut App, i, _| a.active = i)
            .render_tab(|st| row().size(60.0, 28.0).child(text(st.label)))
            .render_close(|_| row().size(16.0, 16.0).child(text("x")))
            .build();
        rune::col()
            .size(320.0, 100.0)
            .child(row().key("before").size(40.0, 20.0).focusable(true))
            .child(strip)
            .child(row().key("after").size(40.0, 20.0).focusable(true))
    }

    let mut rt = Runtime::new(App::default(), view, (320.0, 100.0), Env::new(true, 1.0));
    let mut t = 0.0;
    rt.frame(t);

    // Without close_tab_stop, focus_group() keeps the strip a single Tab stop.
    send_key(&mut rt, Key::Tab, Mods::default(), &mut t);
    assert_eq!(focused_key(&rt).as_deref(), Some("before"));
    send_key(&mut rt, Key::Tab, Mods::default(), &mut t);
    assert_eq!(focused_key(&rt).as_deref(), Some("man-tab-0"));
    send_key(&mut rt, Key::Tab, Mods::default(), &mut t);
    assert_eq!(focused_key(&rt).as_deref(), Some("after"));

    // With close_tab_stop enabled, manual arrow skips disabled tab and lands on tab 2 itself,
    // not its nested close button, without changing selection until Space/Enter.
    rt.update(|s, tx| {
        s.close_tab_stop = true;
        tx.focus("man-tab-0", true);
    });
    t += 0.016;
    rt.frame(t);
    assert_eq!(focused_key(&rt).as_deref(), Some("man-tab-0"));

    send_key(&mut rt, Key::Right, Mods::default(), &mut t);
    assert_eq!(focused_key(&rt).as_deref(), Some("man-tab-2"));
    assert_eq!(rt.state.active, 0);

    send_key(&mut rt, Key::Right, Mods::default(), &mut t);
    assert_eq!(focused_key(&rt).as_deref(), Some("man-tab-3"));
    assert_eq!(rt.state.active, 0);

    send_key(&mut rt, Key::Text(" ".into()), Mods::default(), &mut t);
    assert_eq!(rt.state.active, 3);

    send_key(&mut rt, Key::Home, Mods::default(), &mut t);
    assert_eq!(focused_key(&rt).as_deref(), Some("man-tab-0"));
    assert_eq!(rt.state.active, 3);

    send_key(&mut rt, Key::Enter, Mods::default(), &mut t);
    assert_eq!(rt.state.active, 0);
}

#[test]
fn tab_strip_keyboard_reorder_preserves_stable_key_and_caller_focus() {
    struct App {
        tabs: Vec<(&'static str, &'static str)>,
        active: usize,
        focus_override: Option<&'static str>,
        blur_on_reorder: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut strip = TabStrip::new("stable")
            .selected(s.active)
            .on_reorder_tx(|a: &mut App, from, to, tx| {
                if apply_tab_reorder(&mut a.tabs, from, to) {
                    a.active = to;
                }
                if a.blur_on_reorder {
                    tx.blur();
                } else if let Some(target) = a.focus_override {
                    tx.focus(target, true);
                }
            })
            .render_tab(|st| {
                row()
                    .key(format!("stable-tab-{}", st.id))
                    .size(80.0, 28.0)
                    .child(text(st.label))
            });
        for &(id, lbl) in &s.tabs {
            strip = strip.tab(TabStripItem::new(id, lbl));
        }
        rune::col()
            .size(320.0, 80.0)
            .child(strip.build())
            .child(row().key("outside").size(60.0, 24.0).focusable(true))
    }

    let init = App {
        tabs: vec![("a", "Alpha"), ("b", "Beta"), ("c", "Gamma")],
        active: 0,
        focus_override: None,
        blur_on_reorder: false,
    };
    let mut rt = Runtime::new(init, view, (320.0, 80.0), Env::new(true, 1.0));
    let mut t = 0.0;
    rt.frame(t);

    rt.update(|_, tx| tx.focus("stable-tab-a", true));
    t += 0.016;
    rt.frame(t);
    assert_eq!(focused_key(&rt).as_deref(), Some("stable-tab-a"));

    let alt = Mods { alt: true, ..Mods::default() };
    send_key(&mut rt, Key::Right, alt, &mut t);
    assert_eq!(rt.state.tabs.iter().map(|t| t.0).collect::<Vec<_>>(), vec!["b", "a", "c"]);
    assert_eq!(rt.state.active, 1);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("stable-tab-a"),
        "focus must stay on the moved tab instead of jumping to the displaced neighbour"
    );

    send_key(&mut rt, Key::Right, alt, &mut t);
    assert_eq!(rt.state.tabs.iter().map(|t| t.0).collect::<Vec<_>>(), vec!["b", "c", "a"]);
    assert_eq!(rt.state.active, 2);
    assert_eq!(focused_key(&rt).as_deref(), Some("stable-tab-a"));

    // Explicit caller tx.focus inside on_reorder_tx must not be clobbered.
    rt.update(|s, _| s.focus_override = Some("outside"));
    t += 0.016;
    rt.frame(t);
    send_key(&mut rt, Key::Left, alt, &mut t);
    assert_eq!(rt.state.tabs.iter().map(|t| t.0).collect::<Vec<_>>(), vec!["b", "a", "c"]);
    assert_eq!(rt.state.active, 1);
    assert_eq!(focused_key(&rt).as_deref(), Some("outside"));

    // Explicit caller tx.blur inside on_reorder_tx must not be clobbered.
    rt.update(|s, tx| {
        s.focus_override = None;
        s.blur_on_reorder = true;
        tx.focus("stable-tab-a", true);
    });
    t += 0.016;
    rt.frame(t);
    send_key(&mut rt, Key::Left, alt, &mut t);
    assert_eq!(rt.state.tabs.iter().map(|t| t.0).collect::<Vec<_>>(), vec!["a", "b", "c"]);
    assert_eq!(rt.state.active, 0);
    assert_eq!(focused_key(&rt), None);
}

#[test]
fn tab_strip_descendant_focus_is_not_hijacked_and_container_focus_falls_back() {
    #[derive(Default)]
    struct App {
        active: usize,
        selects: Vec<usize>,
        closed: Vec<String>,
        reorders: Vec<(usize, usize)>,
        bubbled: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let strip = TabStrip::new("desc")
            .selected(s.active)
            .close_tab_stop(true)
            .tablist(row().focusable(true))
            .tab(TabStripItem::new("a", "A").closable(true))
            .tab(TabStripItem::new("b", "B").closable(true))
            .on_select(|a: &mut App, i, _| {
                a.active = i;
                a.selects.push(i);
            })
            .on_close(|a: &mut App, _, id| a.closed.push(id.to_owned()))
            .on_reorder(|a: &mut App, from, to| a.reorders.push((from, to)))
            .render_tab(|st| row().size(100.0, 28.0).child(text(st.label)))
            .render_close(|_| row().size(16.0, 16.0).press_on_return().child(text("x")))
            .build();
        rune::col()
            .size(240.0, 60.0)
            .on_key(|a: &mut App, _, _| {
                a.bubbled += 1;
                false
            })
            .child(strip)
    }

    let mut rt = Runtime::new(App::default(), view, (240.0, 60.0), Env::new(true, 1.0));
    let mut t = 0.0;
    rt.frame(t);

    rt.update(|_, tx| tx.focus("desc-close-1", true));
    t += 0.016;
    rt.frame(t);
    assert_eq!(focused_key(&rt).as_deref(), Some("desc-close-1"));

    send_key(&mut rt, Key::Text(" ".into()), Mods::default(), &mut t);
    assert_eq!(rt.state.closed, vec!["b"]);
    assert!(rt.state.selects.is_empty());
    assert_eq!(rt.state.active, 0);
    assert_eq!(focused_key(&rt).as_deref(), Some("desc-close-1"));

    send_key(&mut rt, Key::Enter, Mods::default(), &mut t);
    assert_eq!(rt.state.closed, vec!["b", "b"]);
    assert!(rt.state.selects.is_empty());
    assert_eq!(rt.state.active, 0);
    assert_eq!(focused_key(&rt).as_deref(), Some("desc-close-1"));

    send_key(&mut rt, Key::Right, Mods::default(), &mut t);
    send_key(&mut rt, Key::Left, Mods::default(), &mut t);
    send_key(&mut rt, Key::Right, Mods { alt: true, ..Mods::default() }, &mut t);
    assert!(rt.state.selects.is_empty());
    assert!(rt.state.reorders.is_empty());
    assert_eq!(rt.state.active, 0);
    assert_eq!(focused_key(&rt).as_deref(), Some("desc-close-1"));
    assert_eq!(rt.state.bubbled, 5);

    // Focusing the tablist container itself still falls back to `selected` for roving keys.
    rt.update(|_, tx| tx.focus("desc-tablist", true));
    t += 0.016;
    rt.frame(t);
    assert_eq!(focused_key(&rt).as_deref(), Some("desc-tablist"));

    send_key(&mut rt, Key::Right, Mods::default(), &mut t);
    assert_eq!(focused_key(&rt).as_deref(), Some("desc-tab-1"));
    assert_eq!(rt.state.active, 1);
    assert_eq!(rt.state.selects, vec![1]);
    assert_eq!(rt.state.bubbled, 5);
}

#[test]
fn tab_strip_chains_caller_on_press_with_on_select() {
    #[derive(Default)]
    struct App {
        active: usize,
        events: Vec<(&'static str, usize)>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        TabStrip::new("chain")
            .selected(s.active)
            .tab(TabStripItem::new("a", "Alpha"))
            .tab(TabStripItem::new("b", "Beta"))
            .on_select(|a: &mut App, i, _| {
                a.active = i;
                a.events.push(("select", i));
            })
            .render_tab(|st| {
                let idx = st.index;
                row()
                    .size(80.0, 28.0)
                    .on_press(move |a: &mut App| a.events.push(("press", idx)))
                    .child(text(st.label))
            })
            .build()
    }

    let mut rt = Runtime::new(App::default(), view, (200.0, 40.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let r1 = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("chain-tab-1"))
        .expect("tab 1")
        .rect;
    let (cx, cy) = (r1[0] + r1[2] * 0.5, r1[1] + r1[3] * 0.5);
    rt.pointer_move(cx, cy);
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    rt.frame(0.016);
    assert_eq!(rt.state.active, 1);
    assert_eq!(
        rt.state.events,
        vec![("press", 1), ("select", 1)],
        "TabStrip must chain caller on_press before on_select instead of overwriting it"
    );
}

#[test]
fn tab_strip_chains_close_button_press_and_tablist_key() {
    #[derive(Default)]
    struct App {
        active: usize,
        events: Vec<(&'static str, usize)>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        TabStrip::new("chain")
            .selected(s.active)
            .sibling_close(true)
            .tablist(row().size(240.0, 32.0).on_key(|a: &mut App, ev, _| {
                if ev.key == Key::Right {
                    a.events.push(("caller-key", 0));
                }
                false
            }))
            .tab(TabStripItem::new("a", "Alpha").closable(true))
            .tab(TabStripItem::new("b", "Beta").closable(true))
            .render_tab(|st| row().size(80.0, 28.0).child(text(st.label)))
            .render_close(|st| {
                let idx = st.index;
                row()
                    .size(20.0, 20.0)
                    .on_press(move |a: &mut App| a.events.push(("caller-close", idx)))
                    .child(text("x"))
            })
            .on_select(|a: &mut App, i, _| {
                a.active = i;
                a.events.push(("select", i));
            })
            .on_close(|a: &mut App, i, _| a.events.push(("builder-close", i)))
            .build()
    }

    let mut rt = Runtime::new(App::default(), view, (260.0, 40.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let rc = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("chain-close-0"))
        .expect("close 0")
        .rect;
    let (cx, cy) = (rc[0] + rc[2] * 0.5, rc[1] + rc[3] * 0.5);
    rt.pointer_move(cx, cy);
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    rt.frame(0.016);
    assert_eq!(rt.state.events, [("caller-close", 0), ("builder-close", 0)]);

    rt.state.events.clear();
    rt.update(|_, tx| tx.focus("chain-tab-0", true));
    rt.frame(0.016);
    let mut t = 0.032;
    send_key(&mut rt, Key::Right, Mods::default(), &mut t);
    assert_eq!(rt.state.active, 1);
    assert_eq!(rt.state.events, [("caller-key", 0), ("select", 1)]);
}

#[test]
fn tab_strip_item_pitch_ignores_non_finite_and_disabled_close_button_is_disabled() {
    assert_eq!(TabStripItem::new("a", "A").pitch(80.0).pitch, Some(80.0));
    assert_eq!(TabStripItem::new("a", "A").pitch(0.0).pitch, Some(1.0));
    assert_eq!(TabStripItem::new("a", "A").pitch(-10.0).pitch, Some(1.0));
    for bad in [f32::INFINITY, f32::NEG_INFINITY, f32::NAN] {
        assert_eq!(TabStripItem::new("a", "A").pitch(bad).pitch, None);
        assert_eq!(TabStripItem::new("a", "A").pitch(80.0).pitch(bad).pitch, None);
    }

    #[derive(Default)]
    struct App {
        closes: usize,
    }

    fn view(_: &App, _: &mut Cx<App>) -> El {
        TabStrip::new("dis")
            .close_tab_stop(true)
            .tab(TabStripItem::new("a", "Alpha").closable(true).disabled(true))
            .tab(TabStripItem::new("b", "Beta").closable(true))
            .render_tab(|st| row().size(80.0, 28.0).child(text(st.label)))
            .render_close(|_| row().size(20.0, 20.0).child(text("x")))
            .on_close(|a: &mut App, _, _| a.closes += 1)
            .build()
    }

    let mut rt = Runtime::new(App::default(), view, (200.0, 40.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let close_0 = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("dis-close-0"))
        .expect("disabled close button");
    assert!(close_0.disabled);
    let close_1 = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("dis-close-1"))
        .expect("enabled close button");
    assert!(!close_1.disabled);

    let tree = rt.accessibility_json();
    let a11y_0 = find_a11y(&tree, "dis-close-0").expect("disabled close a11y");
    assert!(a11y_0["states"].as_array().is_some_and(|s| s.iter().any(|v| v == "disabled")));

    let r = close_0.rect;
    let (cx, cy) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.pointer_move(cx, cy);
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    rt.frame(0.016);
    assert_eq!(rt.state.closes, 0);
}

#[test]
fn tab_strip_chains_caller_on_drag_with_reorder() {
    #[derive(Default)]
    struct App {
        drag: TabDragState,
        events: Vec<&'static str>,
        reorders: Vec<(usize, usize)>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        TabStrip::new("drag")
            .selected(0)
            .default_pitch(80.0)
            .drag_state(&s.drag, |a: &mut App| &mut a.drag)
            .tab(TabStripItem::new("a", "Alpha"))
            .tab(TabStripItem::new("b", "Beta"))
            .render_tab(|st| {
                row()
                    .size(80.0, 28.0)
                    .on_drag(|a: &mut App, d: &mut Drag, _| {
                        let tag = match d.phase {
                            Phase::Down => "caller-down",
                            Phase::Move if !a.drag.is_dragging() => "caller-move-before-builder",
                            Phase::Move => "caller-move",
                            Phase::Up => "caller-up",
                        };
                        a.events.push(tag);
                    })
                    .child(text(st.label))
            })
            .on_reorder(|a: &mut App, from, to| {
                a.reorders.push((from, to));
                a.events.push("builder-reorder");
            })
            .build()
    }

    let mut rt = Runtime::new(App::default(), view, (240.0, 40.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let r0 = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("drag-tab-0"))
        .expect("tab 0")
        .rect;
    let (cx, cy) = (r0[0] + r0[2] * 0.5, r0[1] + r0[3] * 0.5);
    rt.pointer_move(cx, cy);
    rt.frame(0.016);
    rt.pointer_down(cx, cy);
    rt.frame(0.032);
    rt.pointer_move(cx + 60.0, cy);
    rt.frame(0.048);
    assert!(rt.state.drag.is_dragging());
    assert_eq!(rt.state.drag.target_index(), Some(1));
    rt.pointer_up(cx + 60.0, cy);
    rt.frame(0.064);
    assert_eq!(rt.state.reorders, [(0, 1)]);
    assert_eq!(
        rt.state.events,
        [
            "caller-down",
            "caller-move-before-builder",
            "caller-up",
            "builder-reorder"
        ]
    );
}

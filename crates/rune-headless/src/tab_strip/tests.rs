use std::rc::Rc;

use rune::{Cx, El, Env, Key, KeyEvent, Mods, Orientation, Runtime, row, text};

use super::*;

fn find_a11y<'a>(v: &'a serde_json::Value, k: &str) -> Option<&'a serde_json::Value> {
    if v["key"] == k {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, k))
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

    // Focus Alpha (index 1, the sole focusable selected tab) via Tab and press Alt+Right -> swaps with Beta (index 2).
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
            .render_tab_wrapper(|st| row().key(format!("wrap-{}", st.id)).role("none"))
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
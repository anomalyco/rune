use crate::runtime::types;
use crate::{Cx, Drag, El, Env, Phase, Runtime, Tx, col, el, memo, row};

#[derive(Default)]
struct S {
    boxed: bool,
    keyed: bool,
    downs: Vec<&'static str>,
}

fn down(name: &'static str) -> impl Fn(&mut S, &mut Drag, &mut Tx) + 'static {
    move |s: &mut S, d: &mut Drag, _: &mut Tx| {
        if d.phase == Phase::Down {
            s.downs.push(name);
        }
    }
}

// A tool button, then a mark at (100, 100) 80 x 60 and a handle at (250, 20). The tool inserts a
// knob at (300, 200) ahead of the mark. Nothing moves the mark.
fn view(s: &S, _: &mut Cx<S>) -> El {
    let k = |e: El, key: &str| if s.keyed { e.key(key) } else { e };
    let mut root = el().size(400.0, 300.0);
    root = root.child(k(el().absolute(0.0, 0.0).size(60.0, 30.0).on_press(|s: &mut S| s.boxed = true), "tool"));
    if s.boxed {
        root = root.child(k(el().absolute(300.0, 200.0).size(20.0, 20.0).on_drag(down("knob")), "knob"));
    }
    root = root.child(k(el().absolute(100.0, 100.0).size(80.0, 60.0).on_drag(down("mark")), "mark"));
    root.child(k(el().absolute(250.0, 20.0).size(20.0, 30.0).on_drag(down("handle")), "handle"))
}

/// Clicks the tool, runs `frames` frames, then presses the middle of the mark.
fn press_mark_after(keyed: bool, frames: usize) -> Vec<&'static str> {
    let mut rt = Runtime::new(S { keyed, ..S::default() }, view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(10.0, 10.0);
    rt.pointer_up(10.0, 10.0);
    for _ in 0..frames {
        rt.frame(1.0 / 60.0);
    }
    rt.pointer_down(140.0, 130.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(140.0, 130.0);
    rt.frame(1.0 / 60.0);
    std::mem::take(&mut rt.state.downs)
}

#[test]
fn a_press_on_an_unmoved_element_after_an_unkeyed_insert_reaches_it() {
    #[cfg(debug_assertions)]
    let _scope = super::scope();
    for frames in [1, 2, 3] {
        assert_eq!(press_mark_after(false, frames), ["mark"], "unkeyed, {frames} frames after the click");
    }
}

#[test]
fn keyed_siblings_take_the_press_where_they_are() {
    #[cfg(debug_assertions)]
    let _scope = super::scope();
    for frames in [1, 2, 3] {
        assert_eq!(press_mark_after(true, frames), ["mark"], "keyed, {frames} frames after the click");
    }
}

#[test]
fn unkeyed_remove_ahead_of_absolute_siblings_snaps_and_reaches_mark() {
    #[cfg(debug_assertions)]
    let _scope = super::scope();
    for frames in [1, 2, 3] {
        let mut rt = Runtime::new(
            S { boxed: true, keyed: false, downs: Vec::new() },
            view,
            (400.0, 300.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.update(|s, _| s.boxed = false);
        for _ in 0..frames {
            rt.frame(1.0 / 60.0);
        }
        rt.pointer_down(140.0, 130.0);
        rt.frame(1.0 / 60.0);
        rt.pointer_up(140.0, 130.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.downs, ["mark"], "unkeyed removal, {frames} frames after");
    }
}

#[test]
fn in_flow_unkeyed_siblings_still_spring_on_insert() {
    #[cfg(debug_assertions)]
    let _scope = super::scope();
    fn flex_view(show_top: &bool, _: &mut Cx<bool>) -> El {
        let mut root = col().size(200.0, 300.0);
        if *show_top {
            root = root.child(el().size(100.0, 60.0));
        }
        root = root.child(el().size(100.0, 40.0));
        root.child(el().size(100.0, 40.0))
    }
    let mut rt = Runtime::new(false, flex_view, (200.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| *s = true);
    // One 60 Hz frame after inserting a 60pt in-flow sibling ahead of the two 40pt siblings:
    // `#0/#1` reused old `#0/#1` (y: 40 -> 60), and must still spring rather than snap.
    rt.frame(1.0 / 60.0);
    let second = rt.elements().into_iter().find(|e| e.path == "#0/#1").unwrap();
    assert!(
        second.rect[1] > 40.0 && second.rect[1] < 60.0,
        "expected in-flow sibling y to spring between 40 and 60, got {}",
        second.rect[1],
    );
}

#[test]
fn key_warning_fires_once_per_parent_on_unkeyed_mid_list_insert() {
    #[cfg(debug_assertions)]
    let _scope = super::scope();
    let mut rt = Runtime::new(S { keyed: false, ..S::default() }, view, (400.0, 300.0), Env::new(true, 1.0));
    rt.commit.enable_key_warnings();
    rt.frame(0.0);
    assert!(rt.commit.key_warnings().unwrap().is_empty());

    rt.update(|s, _| s.boxed = true);
    rt.frame(1.0 / 60.0);
    let warnings = rt.commit.key_warnings().unwrap();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("\"#0\""), "expected parent path in warning: {}", warnings[0]);
    assert!(warnings[0].contains(".key("), "expected .key(...) hint in warning: {}", warnings[0]);
    #[cfg(debug_assertions)]
    {
        assert!(super::warned_at("#0"));
        assert_eq!(super::warn_count(), 1);
    }

    // Subsequent shifts under the same parent must not re-emit the debug stderr warning.
    rt.update(|s, _| s.boxed = false);
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| s.boxed = true);
    rt.frame(1.0 / 60.0);
    #[cfg(debug_assertions)]
    assert_eq!(super::warn_count(), 1, "debug warning fires only once per parent");
    // An unrelated commit with no unkeyed count change clears per-commit key_warnings.
    rt.update(|_, _| {});
    rt.frame(1.0 / 60.0);
    assert!(rt.commit.key_warnings().unwrap().is_empty());
}

#[test]
fn key_warning_does_not_fire_on_keyed_lists() {
    #[cfg(debug_assertions)]
    let _scope = super::scope();
    let mut rt = Runtime::new(S { keyed: true, ..S::default() }, view, (400.0, 300.0), Env::new(true, 1.0));
    rt.commit.enable_key_warnings();
    rt.frame(0.0);
    rt.update(|s, _| s.boxed = true);
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| s.boxed = false);
    rt.frame(1.0 / 60.0);
    assert!(rt.commit.key_warnings().unwrap().is_empty(), "{:?}", rt.commit.key_warnings());
    #[cfg(debug_assertions)]
    assert!(!super::warned_at("#0"));
}

#[test]
fn key_warning_does_not_fire_on_benign_trailing_append_or_removal() {
    #[cfg(debug_assertions)]
    let _scope = super::scope();
    fn bar_view(show_clear: &bool, _: &mut Cx<bool>) -> El {
        let mut bar = row().size(300.0, 40.0)
            .child(el().size(80.0, 30.0).on_press(|_: &mut bool| {}))
            .child(el().size(80.0, 30.0).on_press(|_: &mut bool| {}));
        if *show_clear {
            bar = bar.child(el().size(60.0, 30.0).on_press(|_: &mut bool| {}));
        }
        bar
    }
    let mut rt = Runtime::new(false, bar_view, (300.0, 40.0), Env::new(true, 1.0));
    rt.commit.enable_key_warnings();
    rt.frame(0.0);
    rt.update(|s, _| *s = true);
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| *s = false);
    rt.frame(1.0 / 60.0);
    assert!(rt.commit.key_warnings().unwrap().is_empty(), "{:?}", rt.commit.key_warnings());
    #[cfg(debug_assertions)]
    assert!(!super::warned_at("#0"));
}

#[test]
fn key_warning_fires_on_handler_or_role_change_even_without_rect_move() {
    #[cfg(debug_assertions)]
    let _scope = super::scope();
    fn stacked_view(inserted: &bool, _: &mut Cx<bool>) -> El {
        let mut root = el().size(200.0, 100.0);
        if *inserted {
            // Same box as the button it displaces, but no handler and role "group" instead of "button".
            root = root.child(el().absolute(10.0, 10.0).size(80.0, 30.0));
        }
        root.child(el().absolute(10.0, 10.0).size(80.0, 30.0).on_press(|_: &mut bool| {}))
    }
    let mut rt = Runtime::new(false, stacked_view, (200.0, 100.0), Env::new(true, 1.0));
    rt.commit.enable_key_warnings();
    rt.frame(0.0);
    rt.update(|s, _| *s = true);
    rt.frame(1.0 / 60.0);
    let warnings = rt.commit.key_warnings().unwrap();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("\"#0\""));
    #[cfg(debug_assertions)]
    assert!(super::warned_at("#0"));
}

#[test]
fn key_warning_does_not_fire_for_non_interactive_unkeyed_siblings() {
    #[cfg(debug_assertions)]
    let _scope = super::scope();
    fn decorative_view(inserted: &bool, _: &mut Cx<bool>) -> El {
        let mut root = el().size(300.0, 200.0);
        if *inserted {
            root = root.child(el().absolute(10.0, 10.0).size(20.0, 20.0));
        }
        root.child(el().absolute(100.0, 100.0).size(40.0, 40.0))
    }
    let mut rt = Runtime::new(false, decorative_view, (300.0, 200.0), Env::new(true, 1.0));
    rt.commit.enable_key_warnings();
    rt.frame(0.0);
    rt.update(|s, _| *s = true);
    rt.frame(1.0 / 60.0);
    assert!(rt.commit.key_warnings().unwrap().is_empty(), "{:?}", rt.commit.key_warnings());
    #[cfg(debug_assertions)]
    assert!(!super::warned_at("#0"));
}

#[test]
fn key_warning_handles_mixed_keyed_memo_and_unkeyed_siblings() {
    #[cfg(debug_assertions)]
    let _scope = super::scope();
    fn mixed_view(inserted: &bool, _: &mut Cx<bool>) -> El {
        let mut root = el().size(400.0, 300.0)
            .child(memo("header", 0u32, || el().absolute(0.0, 0.0).size(60.0, 30.0)));
        if *inserted {
            root = root.child(el().absolute(300.0, 200.0).size(20.0, 20.0).on_press(|_: &mut bool| {}));
        }
        root.child(el().absolute(100.0, 100.0).size(80.0, 60.0).on_press(|_: &mut bool| {}))
    }
    let mut rt = Runtime::new(false, mixed_view, (400.0, 300.0), Env::new(true, 1.0));
    rt.commit.enable_key_warnings();
    rt.frame(0.0);
    rt.update(|s, _| *s = true);
    rt.frame(1.0 / 60.0);
    let warnings = rt.commit.key_warnings().unwrap();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("\"#0\""));
    #[cfg(debug_assertions)]
    assert!(super::warned_at("#0"));
}

#[test]
fn unkeyed_shift_beside_deep_reused_memo_still_warns_and_snaps() {
    #[cfg(debug_assertions)]
    let _scope = super::scope();
    fn view(inserted: &bool, _: &mut Cx<bool>) -> El {
        let card = memo("card", 0u32, || {
            col().absolute(10.0, 10.0).size(80.0, 60.0).children([
                el().size(20.0, 10.0),
                row().children([
                    el().size(10.0, 10.0),
                    el().size(10.0, 10.0).on_press(|_: &mut bool| {}),
                ]),
            ])
        });
        let mut root = el().size(400.0, 300.0).child(card);
        if *inserted {
            root = root.child(el().absolute(300.0, 200.0).size(20.0, 20.0));
        }
        root.child(el().absolute(120.0, 100.0).size(60.0, 40.0).on_press(|_: &mut bool| {}))
    }

    let mut rt = Runtime::new(false, view, (400.0, 300.0), Env::new(true, 1.0));
    rt.commit.enable_key_warnings();
    rt.frame(0.0);
    rt.update(|s, _| *s = true);
    rt.frame(1.0 / 60.0);
    let warnings = rt.commit.key_warnings().unwrap();
    assert_eq!(warnings.len(), 1, "expected shift warning under #0: {warnings:?}");
    assert!(warnings[0].contains("\"#0\""));
}

#[test]
fn check_unkeyed_shifts_matches_full_scan_with_ordered_reordered_and_unkeyed_reused_spans() {
    fn view(swapped: &bool, _: &mut Cx<bool>) -> El {
        let a = memo("panel-a", 0u32, || {
            col().size(80.0, 60.0).children([
                el().size(10.0, 10.0),
                el().size(10.0, 10.0),
                el().size(10.0, 10.0).on_press(|_: &mut bool| {}),
            ])
        });
        let b = memo("panel-b", 0u32, || {
            col().size(80.0, 60.0).children([
                el().size(10.0, 10.0),
                el().size(10.0, 10.0),
            ])
        });
        let mut root = el().size(400.0, 300.0);
        if *swapped {
            root = root
                .child(b)
                .child(el().absolute(10.0, 10.0).size(15.0, 15.0))
                .child(a);
        } else {
            root = root.child(a).child(b);
        }
        // Unkeyed subtree whose root sits under #0 alongside shifted unkeyed siblings.
        let unkeyed_box = col().absolute(120.0, if *swapped { 70.0 } else { 40.0 }).size(50.0, 30.0).children([
            el().size(10.0, 10.0),
            el().size(10.0, 10.0).on_press(|_: &mut bool| {}),
        ]);
        root.child(unkeyed_box)
            .child(el().absolute(220.0, 80.0).size(50.0, 30.0).on_press(|_: &mut bool| {}))
    }

    let mut rt = Runtime::new(false, view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let old_root = rt.core().tree.root_slot().unwrap();
    let old_a = rt.core().tree.find_slot(|n| n.key.as_deref() == Some("panel-a")).unwrap();
    let old_b = rt.core().tree.find_slot(|n| n.key.as_deref() == Some("panel-b")).unwrap();

    rt.update(|s, _| *s = true);
    let tx = rt.transaction();
    let measured = rt.measure(&tx);
    {
        let core = rt.core();
        let new_root = core.tree.root_slot().unwrap();
        let new_a = core.tree.find_slot(|n| n.key.as_deref() == Some("panel-a")).unwrap();
        let new_b = core.tree.find_slot(|n| n.key.as_deref() == Some("panel-b")).unwrap();
        let mut old_scratch = types::OldTreeScratch::default();
        old_scratch.populate(core.tree.slot_cap(), &measured.undo, &measured.delta.inserted);
        let old = core.tree.old_tree_view(&old_scratch, &measured.undo);
        let old_pos_a = old.old_children(old_root).position(|s| s == old_a).unwrap();
        let old_pos_b = old.old_children(old_root).position(|s| s == old_b).unwrap();
        let new_pos_a = core.tree.children(new_root).position(|s| s == new_a).unwrap();
        let new_pos_b = core.tree.children(new_root).position(|s| s == new_b).unwrap();
        assert!(old_pos_a < old_pos_b && new_pos_b < new_pos_a, "memo panels must reorder");
        let old_geom = core.tree.prev_geom(&measured.layout);
        let new_geom = measured.geom(&core.tree);

        let run = || {
            #[cfg(debug_assertions)]
            let _scope = super::scope();
            let mut snap = Vec::new();
            let mut warnings = Some(Vec::new());
            super::check_unkeyed_shifts(
                &old,
                &core.tree,
                old_geom,
                new_geom,
                &measured.delta,
                &measured.layout,
                &mut warnings,
                &mut snap,
            );
            (snap, warnings.unwrap())
        };

        let expected = run();
        assert!(expected.0.iter().any(|&s| s), "expected at least one absolute unkeyed snap");
        assert_eq!(expected.1.len(), 1, "expected shift warning: {:?}", expected.1);

        let into = {
            #[cfg(debug_assertions)]
            let _scope = super::scope();
            let mut touched = Vec::new();
            let mut snap = Vec::new();
            let mut warnings = Some(Vec::new());
            super::check_unkeyed_shifts_into(
                &old,
                &core.tree,
                old_geom,
                new_geom,
                &measured.delta,
                &measured.layout,
                &mut warnings,
                &mut touched,
                &mut snap,
            );
            assert!(touched.is_empty());
            (snap, warnings.unwrap())
        };
        assert_eq!(into, expected);
        drop(old);
        old_scratch.reset(&measured.undo);
    }
    rt.core_mut().discard_measured(measured);

    // Unkeyed subtree whose root moved when an unkeyed sibling was appended after it:
    // the subtree root itself MUST still be counted, snapped, and scanned for interactivity.
    fn append_view(extra: &bool, _: &mut Cx<bool>) -> El {
        let mut root = el().size(400.0, 300.0).child(
            col().absolute(10.0, if *extra { 50.0 } else { 10.0 }).size(40.0, 20.0).children([
                el().size(10.0, 10.0),
                el().size(10.0, 10.0).on_press(|_: &mut bool| {}),
            ]),
        );
        if *extra {
            root = root.child(el().absolute(200.0, 10.0).size(20.0, 20.0));
        }
        root
    }
    let mut rt2 = Runtime::new(false, append_view, (400.0, 300.0), Env::new(true, 1.0));
    rt2.frame(0.0);
    rt2.update(|s, _| *s = true);
    let tx2 = rt2.transaction();
    let measured2 = rt2.measure(&tx2);
    {
        let c2 = rt2.core();
        let unkeyed_slot = c2.tree.first_present_child(c2.tree.root_slot().unwrap()).unwrap();
        let mut old_scratch = types::OldTreeScratch::default();
        old_scratch.populate(c2.tree.slot_cap(), &measured2.undo, &measured2.delta.inserted);
        let old2 = c2.tree.old_tree_view(&old_scratch, &measured2.undo);
        let old_geom2 = c2.tree.prev_geom(&measured2.layout);
        let new_geom2 = measured2.geom(&c2.tree);
        #[cfg(debug_assertions)]
        let _scope = super::scope();
        let mut snap = Vec::new();
        let mut warnings = Some(Vec::new());
        super::check_unkeyed_shifts(
            &old2,
            &c2.tree,
            old_geom2,
            new_geom2,
            &measured2.delta,
            &measured2.layout,
            &mut warnings,
            &mut snap,
        );
        assert_eq!(snap.get(unkeyed_slot).copied(), Some(true), "unkeyed subtree root must snap");
        assert_eq!(warnings.unwrap().len(), 1, "unkeyed subtree root with interactive child must warn");
        drop(old2);
        old_scratch.reset(&measured2.undo);
    }
    rt2.core_mut().discard_measured(measured2);
}

#[test]
fn release_fast_path_matches_debug_snap_and_short_circuits_without_absolute_children() {
    #[derive(Clone)]
    struct State {
        extra_flow: bool,
        shift_abs: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut flow_box = col().key("flow_box").size(200.0, 120.0);
        if s.extra_flow {
            flow_box = flow_box.child(el().size(40.0, 16.0));
        }
        flow_box = flow_box.child(el().size(40.0, 16.0)).child(el().size(40.0, 16.0));

        let mut abs_box = el().key("abs_box").size(200.0, 120.0);
        if s.shift_abs {
            abs_box = abs_box
                .child(el().absolute(0.0, 40.0).size(30.0, 20.0))
                .child(el().absolute(60.0, 40.0).size(30.0, 20.0));
        } else {
            abs_box = abs_box.child(el().absolute(0.0, 0.0).size(30.0, 20.0));
        }

        // Unchanged parent holding a `Position::Absolute` unkeyed child must not prevent
        // short-circuiting when only `flow_box` changes.
        let static_abs = el()
            .key("static_abs")
            .size(100.0, 60.0)
            .child(el().absolute(5.0, 5.0).size(10.0, 10.0));

        col().size(400.0, 320.0).child(flow_box).child(abs_box).child(static_abs)
    }

    let mut rt = Runtime::new(
        State { extra_flow: false, shift_abs: false },
        view,
        (400.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let mut old_scratch = types::OldTreeScratch::default();
    let (mut snap_dbg, mut snap_rel) = (Vec::new(), Vec::new());
    let mut warnings = None;

    // Step 1: Only `flow_box` appends an in-flow unkeyed child (`static_abs` is unchanged).
    rt.update(|s, _| s.extra_flow = true);
    let tx1 = rt.transaction();
    let measured1 = rt.measure(&tx1);
    {
        let c1 = rt.core();
        old_scratch.populate(c1.tree.slot_cap(), &measured1.undo, &measured1.delta.inserted);
        let old0 = c1.tree.old_tree_view(&old_scratch, &measured1.undo);
        let old_geom0 = c1.tree.prev_geom(&measured1.layout);
        let new_geom1 = measured1.geom(&c1.tree);
        super::check_unkeyed_shifts(
            &old0, &c1.tree, old_geom0, new_geom1, &measured1.delta, &measured1.layout,
            &mut warnings, &mut snap_dbg,
        );
        super::check_unkeyed_shifts_release(
            &old0, &c1.tree, old_geom0, new_geom1, &measured1.delta, &measured1.layout,
            &mut snap_rel,
        );
        assert!(snap_dbg.is_empty(), "in-flow unkeyed shift must not snap");
        assert_eq!(snap_rel, snap_dbg, "release fast path must match debug snap");
        drop(old0);
        old_scratch.reset(&measured1.undo);
    }
    rt.core_mut().discard_measured(measured1);
    rt.frame(1.0 / 60.0);

    // Step 2: `abs_box` changes unkeyed count and shifts its `Position::Absolute` sibling.
    rt.update(|s, _| s.shift_abs = true);
    let tx2 = rt.transaction();
    let measured2 = rt.measure(&tx2);
    {
        let c2 = rt.core();
        old_scratch.populate(c2.tree.slot_cap(), &measured2.undo, &measured2.delta.inserted);
        let old1 = c2.tree.old_tree_view(&old_scratch, &measured2.undo);
        let old_geom1 = c2.tree.prev_geom(&measured2.layout);
        let new_geom2 = measured2.geom(&c2.tree);
        super::check_unkeyed_shifts(
            &old1, &c2.tree, old_geom1, new_geom2, &measured2.delta, &measured2.layout,
            &mut warnings, &mut snap_dbg,
        );
        super::check_unkeyed_shifts_release(
            &old1, &c2.tree, old_geom1, new_geom2, &measured2.delta, &measured2.layout,
            &mut snap_rel,
        );
        assert!(snap_dbg.iter().any(|&s| s), "shifted Position::Absolute unkeyed child must snap");
        assert_eq!(snap_rel, snap_dbg, "release fast path must match debug snap for shifted absolute child");

        // Repeat call to verify thread-local scratch resets cleanly across commits.
        super::check_unkeyed_shifts_release(
            &old1, &c2.tree, old_geom1, new_geom2, &measured2.delta, &measured2.layout,
            &mut snap_rel,
        );
        assert_eq!(snap_rel, snap_dbg);
        drop(old1);
        old_scratch.reset(&measured2.undo);
    }
    rt.core_mut().discard_measured(measured2);
}

#[test]
fn tree_scan_summary_tracks_unkeyed_abs_across_memo_reuse_and_skips_in_release() {
    use crate::runtime::commit::apply::scan;

    // Tree with zero unkeyed `Position::Absolute` nodes (only in-flow unkeyed children + a keyed
    // absolute child + a hidden unkeyed `Display::None` child).
    fn no_unkeyed_abs_view(extra: &bool, _: &mut Cx<bool>) -> El {
        let mut list = col().key("list").size(200.0, 120.0);
        if *extra {
            list = list.child(el().size(40.0, 16.0));
        }
        list = list
            .child(el().size(40.0, 16.0))
            .child(el().key("keyed_abs").absolute(10.0, 10.0).size(20.0, 20.0))
            .child(el().hidden(true).size(10.0, 10.0));
        col().size(240.0, 160.0).child(list)
    }

    let mut rt = Runtime::new(false, no_unkeyed_abs_view, (240.0, 160.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|e, _| *e = true);
    let tx = rt.transaction();
    let measured = rt.measure(&tx);
    {
        let c = rt.core_mut();
        let mut summary = scan::TreeScanSummary::default();
        let empty_scratch = types::OldTreeScratch::default();
        let empty_undo = types::CommitUndo::default();
        let empty_delta = types::CommitDelta::default();
        scan::scan_new_tree(
            &mut c.tree,
            &empty_scratch,
            &empty_undo,
            &empty_delta,
            &c.scene,
            false,
            false,
            &mut summary,
        );
        // The hidden unkeyed child is `!in_flow()`, so it lands in `unkeyed_out_of_flow`, while
        // `has_unkeyed_abs` inspects only that sparse list and still reports `false`.
        assert!(!summary.unkeyed_out_of_flow.is_empty());
        assert!(!super::has_unkeyed_abs(&summary, &c.tree, &measured.layout));

        // With `has_unkeyed_abs == false`, the release fast path short-circuits in O(1).
        let mut old_scratch = types::OldTreeScratch::default();
        old_scratch.populate(c.tree.slot_cap(), &measured.undo, &measured.delta.inserted);
        let old0 = c.tree.old_tree_view(&old_scratch, &measured.undo);
        let old_geom0 = c.tree.prev_geom(&measured.layout);
        let new_geom = measured.geom(&c.tree);
        let mut snap = Vec::new();
        super::check_unkeyed_shifts_release_with_abs(
            &old0, &c.tree, old_geom0, new_geom, &measured.delta, &measured.layout,
            &mut snap, false,
        );
        assert!(snap.is_empty());
        drop(old0);
        old_scratch.reset(&measured.undo);
    }
    rt.core_mut().discard_measured(measured);

    // Updating `TreeScanSummary` incrementally via `CommitDelta` across a reused memo preserves `unkeyed_out_of_flow`.
    fn with_memo_abs_view(tick: &u32, _: &mut Cx<u32>) -> El {
        let m = crate::memo("abs-memo", 0u32, || {
            el().key("box")
                .size(120.0, 80.0)
                .child(el().absolute(4.0, 4.0).size(20.0, 20.0))
        });
        col().size(200.0, 120.0).child(el().key(format!("t{tick}")).size(10.0, 10.0)).child(m)
    }
    let mut mrt = Runtime::new(0u32, with_memo_abs_view, (200.0, 120.0), Env::new(true, 1.0));
    mrt.frame(0.0);
    let mut summary = scan::TreeScanSummary::default();
    let prev_oof = {
        let c0 = mrt.core_mut();
        let empty_scratch = types::OldTreeScratch::default();
        let empty_undo = types::CommitUndo::default();
        let empty_delta = types::CommitDelta::default();
        scan::scan_new_tree(
            &mut c0.tree,
            &empty_scratch,
            &empty_undo,
            &empty_delta,
            &c0.scene,
            false,
            false,
            &mut summary,
        );
        summary.mark_valid(
            c0.tree.nodes_gen(),
            c0.tree.present_count(),
            c0.tree.live_len(),
            c0.tree.slot_cap(),
            c0.tree.storage_ptr(),
        );
        assert!(super::has_unkeyed_abs(&summary, &c0.tree, &c0.commit.layout));
        summary.unkeyed_out_of_flow.clone()
    };

    mrt.update(|t, _| *t = 1);
    let tx_m = mrt.transaction();
    let measured_m = mrt.measure(&tx_m);
    {
        let c1 = mrt.core_mut();
        let mut old_scratch = types::OldTreeScratch::default();
        old_scratch.populate(c1.tree.slot_cap(), &measured_m.undo, &measured_m.delta.inserted);
        scan::scan_new_tree(
            &mut c1.tree,
            &old_scratch,
            &measured_m.undo,
            &measured_m.delta,
            &c1.scene,
            true,
            false,
            &mut summary,
        );
        old_scratch.reset(&measured_m.undo);
        assert_eq!(summary.unkeyed_out_of_flow, prev_oof);
        assert!(super::has_unkeyed_abs(&summary, &c1.tree, &measured_m.layout));
    }
    mrt.core_mut().discard_measured(measured_m);
}

#[test]
fn check_unkeyed_shifts_release_sparse_matches_full_release_scan() {
    use crate::runtime::commit::Measured;
    use crate::runtime::commit::apply::scan;

    struct State {
        prefix_parent: bool,
        shift_abs: bool,
        tick: u32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let reused_abs = crate::memo("reused-abs", 0u32, || {
            el().key("reused_box")
                .size(80.0, 60.0)
                .child(el().absolute(4.0, 4.0).size(12.0, 12.0))
        });
        let mut live_abs = el().key("live_abs").size(160.0, 80.0);
        if s.shift_abs {
            live_abs = live_abs
                .child(el().absolute(0.0, 32.0).size(20.0, 20.0))
                .child(el().absolute(40.0, 32.0).size(20.0, 20.0));
        } else {
            live_abs = live_abs.child(el().absolute(0.0, 0.0).size(20.0, 20.0));
        }
        let mut root = col().key("root").size(320.0, 240.0).child(reused_abs);
        if s.prefix_parent {
            root = root.child(el().key("spacer").size(10.0, 10.0));
        }
        root.child(live_abs).child(el().key(format!("t{}", s.tick)).size(8.0, 8.0))
    }

    let mut rt = Runtime::new(
        State { prefix_parent: false, shift_abs: false, tick: 0 },
        view,
        (320.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let run_pair = |rt: &mut Runtime<State>, measured: &Measured| -> (Vec<bool>, Vec<bool>) {
        let c = rt.core_mut();
        let mut sum = scan::TreeScanSummary::default();
        let empty_scratch = types::OldTreeScratch::default();
        let empty_undo = types::CommitUndo::default();
        let empty_delta = types::CommitDelta::default();
        scan::scan_new_tree(
            &mut c.tree,
            &empty_scratch,
            &empty_undo,
            &empty_delta,
            &c.scene,
            false,
            false,
            &mut sum,
        );
        let mut old_scratch = types::OldTreeScratch::default();
        old_scratch.populate(c.tree.slot_cap(), &measured.undo, &measured.delta.inserted);
        let old = c.tree.old_tree_view(&old_scratch, &measured.undo);
        let old_geom = c.tree.prev_geom(&measured.layout);
        let new_geom = measured.geom(&c.tree);
        let (mut snap_ref, mut snap_sp) = (Vec::new(), Vec::new());
        super::check_unkeyed_shifts_release(
            &old, &c.tree, old_geom, new_geom, &measured.delta, &measured.layout,
            &mut snap_ref,
        );
        super::check_unkeyed_shifts_release_sparse(
            &old, &c.tree, old_geom, new_geom, &measured.delta, &measured.layout,
            &mut snap_sp, &sum.unkeyed_out_of_flow,
        );
        drop(old);
        old_scratch.reset(&measured.undo);
        (snap_ref, snap_sp)
    };

    // 1. Both unkeyed absolute parents stay unchanged while `tick` swaps a sibling.
    rt.update(|s, _| s.tick = 1);
    let tx = rt.transaction();
    let measured = rt.measure(&tx);
    let (s_ref, s_sp) = run_pair(&mut rt, &measured);
    assert!(s_sp.is_empty() && s_ref.is_empty());
    rt.core_mut().discard_measured(measured);
    rt.frame(1.0 / 60.0);

    // 2. Steady rebuild with empty sibling delta: both return empty snap.
    rt.update(|_, _| {});
    let tx = rt.transaction();
    let measured = rt.measure(&tx);
    let (s_ref, s_sp) = run_pair(&mut rt, &measured);
    assert_eq!(s_sp, s_ref);
    assert!(s_sp.is_empty());
    rt.core_mut().discard_measured(measured);

    // 3. `live_abs` shifts unkeyed count in place: snaps match full release scan.
    rt.update(|s, _| s.shift_abs = true);
    let tx = rt.transaction();
    let measured = rt.measure(&tx);
    let (s_ref, s_sp) = run_pair(&mut rt, &measured);
    assert!(s_ref.iter().any(|&v| v));
    assert_eq!(s_sp, s_ref);
    rt.core_mut().discard_measured(measured);
    rt.frame(1.0 / 60.0);

    // 4. `prefix_parent` inserted ahead of `live_abs` while unkeyed count changes: matches full scan.
    rt.update(|s, _| {
        s.prefix_parent = true;
        s.shift_abs = false;
    });
    let tx = rt.transaction();
    let measured = rt.measure(&tx);
    let (s_ref, s_sp) = run_pair(&mut rt, &measured);
    assert_eq!(s_sp, s_ref);
    rt.core_mut().discard_measured(measured);
}

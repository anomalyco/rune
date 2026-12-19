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
    let old_nodes = rt.core().tree.nodes.clone();
    let old_layout = rt.core().commit.layout.clone();
    let old_a = old_nodes.iter().position(|n| n.key.as_deref() == Some("panel-a")).unwrap();
    let old_b = old_nodes.iter().position(|n| n.key.as_deref() == Some("panel-b")).unwrap();

    rt.update(|s, _| *s = true);
    rt.frame(1.0 / 60.0);
    let core = rt.core();
    let new_nodes = &core.tree.nodes[..core.commit.memo.present_len];
    let new_a = new_nodes.iter().position(|n| n.key.as_deref() == Some("panel-a")).unwrap();
    let new_b = new_nodes.iter().position(|n| n.key.as_deref() == Some("panel-b")).unwrap();
    assert!(new_b < new_a && old_a < old_b, "spans must be reordered in old_nodes");

    let run = |reused: &[crate::runtime::memo_reuse::ReusedSpan]| {
        #[cfg(debug_assertions)]
        let _scope = super::scope();
        let mut old_u = Vec::new();
        let mut new_u = Vec::new();
        let mut snap = Vec::new();
        let mut warnings = Some(Vec::new());
        super::check_unkeyed_shifts(
            &old_nodes,
            new_nodes,
            reused,
            &core.tree.node_index,
            &old_layout,
            &core.commit.layout,
            &mut warnings,
            &mut old_u,
            &mut new_u,
            &mut snap,
        );
        (snap, warnings.unwrap())
    };

    let expected = run(&[]);
    assert!(expected.0.iter().any(|&s| s), "expected at least one absolute unkeyed snap");
    assert_eq!(expected.1.len(), 1, "expected shift warning: {:?}", expected.1);

    // Reordered `old_start` (triggers `SkipRanges::Sorted`).
    let reordered = [
        crate::runtime::memo_reuse::ReusedSpan { new_start: new_b, old_start: old_b, len: 3, same_path: true, moved: false },
        crate::runtime::memo_reuse::ReusedSpan { new_start: new_a, old_start: old_a, len: 4, same_path: true, moved: false },
    ];
    assert_eq!(run(&reordered), expected);

    // Ordered spans including a non-`same_path` span (triggers `SkipRanges::Inline`).
    let ordered = [
        crate::runtime::memo_reuse::ReusedSpan { new_start: new_b, old_start: old_b, len: 3, same_path: false, moved: false },
        crate::runtime::memo_reuse::ReusedSpan { new_start: new_a, old_start: old_a, len: 4, same_path: true, moved: false },
    ];
    assert_eq!(run(&ordered), expected);

    // Unkeyed `same_path` span whose root moved when an unkeyed sibling was appended after it:
    // the span root itself MUST still be counted, snapped, and scanned via `subtree_takes_input`.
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
    let old2 = rt2.core().tree.nodes.clone();
    let old_layout2 = rt2.core().commit.layout.clone();
    rt2.update(|s, _| *s = true);
    rt2.frame(1.0 / 60.0);
    let c2 = rt2.core();
    let new2 = &c2.tree.nodes;
    let run2 = |reused: &[crate::runtime::memo_reuse::ReusedSpan]| {
        #[cfg(debug_assertions)]
        let _scope = super::scope();
        let mut old_u = Vec::new();
        let mut new_u = Vec::new();
        let mut snap = Vec::new();
        let mut warnings = Some(Vec::new());
        super::check_unkeyed_shifts(
            &old2,
            new2,
            reused,
            &c2.tree.node_index,
            &old_layout2,
            &c2.commit.layout,
            &mut warnings,
            &mut old_u,
            &mut new_u,
            &mut snap,
        );
        (snap, warnings.unwrap())
    };
    let unkeyed_span = [crate::runtime::memo_reuse::ReusedSpan {
        new_start: 1,
        old_start: 1,
        len: 3,
        same_path: true,
        moved: false,
    }];
    let exp2 = run2(&[]);
    assert_eq!(exp2.0.get(1).copied(), Some(true), "unkeyed span root must snap");
    assert_eq!(exp2.1.len(), 1, "unkeyed span root with interactive child must warn");
    assert_eq!(run2(&unkeyed_span), exp2);
}

#[test]
fn skip_ranges_handles_trailing_reordered_and_oob_spans_at_slice_end() {
    use crate::runtime::memo_reuse::ReusedSpan;
    let collect = |reused: &[ReusedSpan], old_len: usize, new_len: usize, use_old: bool| {
        let skip = super::SkipRanges::build(reused, old_len, new_len, use_old);
        let len = if use_old { old_len } else { new_len };
        let mut out = Vec::new();
        skip.for_each_index(len, |i| out.push(i));
        out
    };

    // Ordered trailing span ending exactly at `len` (`Inline` path) plus ignored OOB span.
    let inline = [
        ReusedSpan { new_start: 1, old_start: 1, len: 3, same_path: true, moved: false },
        ReusedSpan { new_start: 5, old_start: 5, len: 3, same_path: true, moved: false },
        ReusedSpan { new_start: 6, old_start: 6, len: 4, same_path: true, moved: false },
    ];
    assert_eq!(collect(&inline, 8, 8, true), vec![0, 1, 4, 5]);
    assert_eq!(collect(&inline, 8, 8, false), vec![0, 1, 4, 5]);

    // Reordered trailing spans ending exactly at `len` (`Sorted` path).
    let sorted = [
        ReusedSpan { new_start: 1, old_start: 5, len: 3, same_path: true, moved: false },
        ReusedSpan { new_start: 5, old_start: 1, len: 3, same_path: true, moved: false },
    ];
    assert_eq!(collect(&sorted, 8, 8, true), vec![0, 1, 4, 5]);
    assert_eq!(collect(&sorted, 8, 8, false), vec![0, 1, 4, 5]);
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
    let old0 = rt.core().tree.nodes.clone();
    let old_layout0 = rt.core().commit.layout.clone();

    // Step 1: Only `flow_box` appends an in-flow unkeyed child (`static_abs` is unchanged).
    rt.update(|s, _| s.extra_flow = true);
    rt.frame(1.0 / 60.0);
    let c1 = rt.core();
    let (mut ou, mut nu, mut snap_dbg, mut snap_rel) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut warnings = None;
    super::check_unkeyed_shifts(
        &old0, &c1.tree.nodes, &[], &c1.tree.node_index, &old_layout0, &c1.commit.layout,
        &mut warnings, &mut ou, &mut nu, &mut snap_dbg,
    );
    super::check_unkeyed_shifts_release(
        &old0, &c1.tree.nodes, &[], &c1.tree.node_index, &old_layout0, &c1.commit.layout,
        &mut ou, &mut nu, &mut snap_rel,
    );
    assert!(snap_dbg.is_empty(), "in-flow unkeyed shift must not snap");
    assert_eq!(snap_rel, snap_dbg, "release fast path must match debug snap");

    // Step 2: `abs_box` changes unkeyed count and shifts its `Position::Absolute` sibling.
    let old1 = rt.core().tree.nodes.clone();
    let old_layout1 = rt.core().commit.layout.clone();
    rt.update(|s, _| s.shift_abs = true);
    rt.frame(1.0 / 60.0);
    let c2 = rt.core();
    super::check_unkeyed_shifts(
        &old1, &c2.tree.nodes, &[], &c2.tree.node_index, &old_layout1, &c2.commit.layout,
        &mut warnings, &mut ou, &mut nu, &mut snap_dbg,
    );
    super::check_unkeyed_shifts_release(
        &old1, &c2.tree.nodes, &[], &c2.tree.node_index, &old_layout1, &c2.commit.layout,
        &mut ou, &mut nu, &mut snap_rel,
    );
    assert!(snap_dbg.iter().any(|&s| s), "shifted Position::Absolute unkeyed child must snap");
    assert_eq!(snap_rel, snap_dbg, "release fast path must match debug snap for shifted absolute child");

    // Repeat call to verify thread-local scratch resets cleanly across commits.
    super::check_unkeyed_shifts_release(
        &old1, &c2.tree.nodes, &[], &c2.tree.node_index, &old_layout1, &c2.commit.layout,
        &mut ou, &mut nu, &mut snap_rel,
    );
    assert_eq!(snap_rel, snap_dbg);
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
    let old0 = rt.core().tree.nodes.clone();
    let old_layout0 = rt.core().commit.layout.clone();
    rt.update(|e, _| *e = true);
    rt.frame(1.0 / 60.0);

    let c = rt.core();
    let mut summary = scan::TreeScanSummary::default();
    let mut nodes_copy = c.tree.nodes.clone();
    scan::scan_new_tree(&mut nodes_copy, &c.scene, &[], None, false, &mut summary);
    // The hidden unkeyed child is `!in_flow()`, so it lands in `unkeyed_out_of_flow`, while
    // `has_unkeyed_abs` inspects only that sparse list and still reports `false`.
    assert!(!summary.unkeyed_out_of_flow.is_empty());
    assert!(!super::has_unkeyed_abs(&summary, &nodes_copy, &c.commit.layout));

    // With `has_unkeyed_abs == false`, the release fast path short-circuits before even resizing
    // `old_unkeyed`/`new_unkeyed`.
    let (mut ou, mut nu, mut snap) = (Vec::new(), Vec::new(), Vec::new());
    super::check_unkeyed_shifts_release_with_abs(
        &old0, &c.tree.nodes, &[], &c.tree.node_index, &old_layout0, &c.commit.layout,
        &mut ou, &mut nu, &mut snap, false,
    );
    assert!(snap.is_empty());
    assert!(ou.is_empty() && nu.is_empty(), "O(1) skip must not allocate or touch count buffers");

    // Carrying `unkeyed_out_of_flow` across a `memo_reused` span preserves `has_unkeyed_abs == true`.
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
    let c0 = mrt.core();
    let mut prev_sum = scan::TreeScanSummary::default();
    let mut nodes0 = c0.tree.nodes.clone();
    scan::scan_new_tree(&mut nodes0, &c0.scene, &[], None, false, &mut prev_sum);
    prev_sum.mark_valid(c0.tree.nodes_gen(), nodes0.len(), nodes0.len(), nodes0.as_ptr() as usize);
    assert!(super::has_unkeyed_abs(&prev_sum, &nodes0, &c0.commit.layout));

    // Reusing the whole subtree as one span carries `unkeyed_out_of_flow` via `carry_range`.
    let span = [crate::runtime::memo_reuse::ReusedSpan {
        new_start: 0,
        old_start: 0,
        len: nodes0.len(),
        same_path: true,
        moved: false,
    }];
    let mut next_sum = scan::TreeScanSummary::default();
    scan::scan_new_tree(&mut nodes0, &c0.scene, &span, Some(&prev_sum), false, &mut next_sum);
    assert_eq!(next_sum.unkeyed_out_of_flow, prev_sum.unkeyed_out_of_flow);
    assert!(super::has_unkeyed_abs(&next_sum, &nodes0, &c0.commit.layout));
}

#[test]
fn check_unkeyed_shifts_release_sparse_matches_full_release_scan() {
    use crate::runtime::commit::apply::scan;
    use crate::runtime::memo_reuse::ReusedSpan;
    use crate::runtime::LayoutEngine;
    use crate::runtime::types::Node;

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

    let run_pair = |old: &[Node], old_layout: &LayoutEngine, rt: &Runtime<State>, reused: &[ReusedSpan]| {
        let c = rt.core();
        let mut nodes_copy = c.tree.nodes.clone();
        let mut sum = scan::TreeScanSummary::default();
        scan::scan_new_tree(&mut nodes_copy, &c.scene, &[], None, false, &mut sum);
        let (mut ou_ref, mut nu_ref, mut snap_ref) = (Vec::new(), Vec::new(), Vec::new());
        super::check_unkeyed_shifts_release(
            old, &c.tree.nodes, reused, &c.tree.node_index, old_layout, &c.commit.layout,
            &mut ou_ref, &mut nu_ref, &mut snap_ref,
        );
        let (mut ou_sp, mut nu_sp, mut snap_sp) = (Vec::new(), Vec::new(), Vec::new());
        super::check_unkeyed_shifts_release_sparse(
            old, &c.tree.nodes, reused, &c.tree.node_index, old_layout, &c.commit.layout,
            &mut ou_sp, &mut nu_sp, &mut snap_sp,
            &sum.unkeyed_out_of_flow, !sum.flags.has_non_preorder(), true,
        );
        (snap_ref, snap_sp, ou_sp, nu_sp)
    };

    // 1. Both unkeyed absolute parents sit inside `same_path` reused spans: sparse skips entirely.
    let old0 = rt.core().tree.nodes.clone();
    let old_layout0 = rt.core().commit.layout.clone();
    rt.update(|s, _| s.tick = 1);
    rt.frame(1.0 / 60.0);
    let reused_all = [ReusedSpan {
        new_start: 0,
        old_start: 0,
        len: old0.len() - 1,
        same_path: true,
        moved: false,
    }];
    let (s_ref, s_sp, ou_sp, nu_sp) = run_pair(&old0, &old_layout0, &rt, &reused_all);
    assert!(s_sp.is_empty() && s_ref.is_empty());
    assert!(ou_sp.is_empty() && nu_sp.is_empty(), "all-reused abs must skip count buffers");

    // 2. Unchanged `live_abs` outside span (in-place parent): empty snap, zero count buffers.
    let (s_ref, s_sp, ou_sp, nu_sp) = run_pair(&old0, &old_layout0, &rt, &[]);
    assert_eq!(s_sp, s_ref);
    assert!(s_sp.is_empty() && ou_sp.is_empty() && nu_sp.is_empty());

    // 3. `live_abs` shifts unkeyed count in place: snaps matching full release scan without buffers.
    let old1 = rt.core().tree.nodes.clone();
    let old_layout1 = rt.core().commit.layout.clone();
    rt.update(|s, _| s.shift_abs = true);
    rt.frame(1.0 / 60.0);
    let (s_ref, s_sp, ou_sp, nu_sp) = run_pair(&old1, &old_layout1, &rt, &[]);
    assert!(s_ref.iter().any(|&v| v));
    assert_eq!(s_sp, s_ref);
    assert!(ou_sp.is_empty() && nu_sp.is_empty());

    // 4. `live_abs` parent index shifts while unkeyed count changes: fallback matches full scan.
    let old2 = rt.core().tree.nodes.clone();
    let old_layout2 = rt.core().commit.layout.clone();
    rt.update(|s, _| {
        s.prefix_parent = true;
        s.shift_abs = false;
    });
    rt.frame(1.0 / 60.0);
    let (s_ref, s_sp, _, _) = run_pair(&old2, &old_layout2, &rt, &[]);
    assert_eq!(s_sp, s_ref);
}

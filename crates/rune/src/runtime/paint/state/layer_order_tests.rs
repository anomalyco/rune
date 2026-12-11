use crate::el::{Align, Side};
use crate::render::KIND_RECT;
use crate::runtime::types::Node;
use crate::{Color, Cx, El, Env, Runtime, Transition, col, el};
use rune_motion::Curve;

/// Distinct-width overlapping quads (`scale == 1.0`, `Transition::opacity()`) emitted in paint
/// order as `(width as u32)` so tests assert the exact GPU instance order directly.
fn quad_widths<S: 'static>(rt: &Runtime<S>) -> Vec<u32> {
    rt.core()
        .instances
        .iter()
        .filter(|i| i.params[1] == KIND_RECT)
        .map(|i| i.rect[2].round() as u32)
        .collect()
}

fn box_el(key: &'static str, w: f32) -> El {
    el().key(key)
        .absolute(0.0, 0.0)
        .size(w, 40.0)
        .fill(Color::WHITE)
        .transition(Transition::opacity())
        .transition_motion(Curve::linear(0.05), Curve::linear(0.5))
}

#[test]
fn exiting_first_and_middle_sibling_paints_before_later_siblings_and_after_parent() {
    #[derive(Clone, Copy)]
    struct S {
        a: bool,
        b: bool,
        c: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut group = col().key("group").size(100.0, 100.0);
        if s.a {
            group = group.child(box_el("a", 40.0));
        }
        if s.b {
            group = group.child(box_el("b", 41.0));
        }
        if s.c {
            group = group.child(box_el("c", 42.0));
        }
        col()
            .size(120.0, 120.0)
            .child(group)
            .child(box_el("after", 43.0))
    }

    // 1. Removing index 0 (`a`) keeps `a` painting before `b`, `c`, and `after`.
    let mut rt = Runtime::new(S { a: true, b: true, c: true }, view, (120.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(0.1);
    assert_eq!(quad_widths(&rt), vec![40, 41, 42, 43]);
    assert!(rt.core().paint.layer_paint_order().is_empty(), "steady state uses storage order");
    assert!(rt.core().tree.exit_slots.is_empty());

    rt.update(|s, _| s.a = false);
    rt.frame(0.0);
    rt.frame(0.05);
    assert_eq!(quad_widths(&rt), vec![40, 41, 42, 43], "exiting index 0 must stay under later siblings");
    assert_eq!(
        rt.element_at(10.0, 10.0).and_then(|p| p.key().map(str::to_owned)),
        Some("after".into()),
    );
    rt.frame(0.6);
    assert_eq!(quad_widths(&rt), vec![41, 42, 43]);
    assert!(rt.core().paint.layer_paint_order().is_empty(), "post-exit returns to storage order");
    assert!(rt.core().tree.exit_slots.is_empty());

    // 2. Removing middle sibling (`b`) keeps `b` between `a` and `c` (and before `after`).
    let mut rt2 = Runtime::new(S { a: true, b: true, c: true }, view, (120.0, 120.0), Env::new(true, 1.0));
    rt2.frame(0.0);
    rt2.frame(0.1);
    rt2.update(|s, _| s.b = false);
    rt2.frame(0.0);
    rt2.frame(0.05);
    assert_eq!(quad_widths(&rt2), vec![40, 41, 42, 43], "exiting middle sibling must stay between a and c");
    rt2.frame(0.6);
    assert_eq!(quad_widths(&rt2), vec![40, 42, 43]);
    assert!(rt2.core().paint.layer_paint_order().is_empty());
    assert!(rt2.core().tree.exit_slots.is_empty());
}

#[test]
fn exiting_last_sibling_paints_after_earlier_siblings_and_before_elements_after_parent() {
    struct S {
        c: bool,
        with_after: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut group = col()
            .key("group")
            .size(100.0, 100.0)
            .child(box_el("a", 40.0))
            .child(box_el("b", 41.0));
        if s.c {
            group = group.child(box_el("c", 42.0));
        }
        let mut root = col().size(120.0, 120.0).child(group);
        if s.with_after {
            root = root.child(box_el("after", 43.0));
        }
        root
    }

    // With `after` following `group`, exiting last child `c` paints after `a`/`b` and BEFORE `after`.
    let mut rt = Runtime::new(S { c: true, with_after: true }, view, (120.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(0.1);
    rt.update(|s, _| s.c = false);
    rt.frame(0.0);
    rt.frame(0.05);
    assert_eq!(quad_widths(&rt), vec![40, 41, 42, 43], "exiting last child must paint before sibling after parent");
    rt.frame(0.6);
    assert_eq!(quad_widths(&rt), vec![40, 41, 43]);
    assert!(rt.core().paint.layer_paint_order().is_empty());

    // Without anything after `group`, storage order already places `c` last: fast path stays active.
    let mut flat = Runtime::new(S { c: true, with_after: false }, view, (120.0, 120.0), Env::new(true, 1.0));
    flat.frame(0.0);
    flat.frame(0.1);
    flat.update(|s, _| s.c = false);
    flat.frame(0.0);
    flat.frame(0.05);
    assert_eq!(quad_widths(&flat), vec![40, 41, 42]);
    assert!(flat.core().paint.layer_paint_order().is_empty());
}

#[test]
fn consecutive_exiting_siblings_preserve_relative_order_small_and_bulk() {
    struct S {
        show_mid: bool,
        count: usize,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col().size(200.0, 200.0).child(box_el("first", 10.0));
        if s.show_mid {
            for k in 0..s.count {
                let key = format!("m{k}");
                root = root.child(
                    el().key(key)
                        .absolute(0.0, 0.0)
                        .size(20.0 + k as f32, 40.0)
                        .fill(Color::WHITE)
                        .transition(Transition::opacity())
                        .transition_motion(Curve::linear(0.05), Curve::linear(0.5)),
                );
            }
        }
        root.child(box_el("last", 99.0))
    }

    // Small consecutive batch (<= 8 -> inline `move_before` path) and bulk batch (> 8 -> O(1) `prev` path).
    for count in [3usize, 12usize] {
        let mut rt = Runtime::new(S { show_mid: true, count }, view, (200.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(0.1);
        let mut expected = vec![10u32];
        expected.extend((0..count).map(|k| 20 + k as u32));
        expected.push(99);
        assert_eq!(quad_widths(&rt), expected);

        rt.update(|s, _| s.show_mid = false);
        rt.frame(0.0);
        rt.frame(0.05);
        assert_eq!(quad_widths(&rt), expected, "count={count}: consecutive exiting siblings lost order");

        rt.frame(0.6);
        assert_eq!(quad_widths(&rt), vec![10, 99]);
        assert!(rt.core().paint.layer_paint_order().is_empty());
        assert!(rt.core().tree.exit_slots.is_empty());
    }
}

#[test]
fn chained_removal_of_anchor_sibling_keeps_earlier_exit_before_next_survivor() {
    struct S {
        b: bool,
        c: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col().size(120.0, 120.0).child(box_el("a", 40.0));
        if s.b {
            root = root.child(
                el().key("b")
                    .absolute(0.0, 0.0)
                    .size(41.0, 40.0)
                    .fill(Color::WHITE)
                    .transition(Transition::opacity())
                    .transition_motion(Curve::linear(0.05), Curve::linear(0.8)),
            );
        }
        if s.c {
            root = root.child(
                el().key("c")
                    .absolute(0.0, 0.0)
                    .size(42.0, 40.0)
                    .fill(Color::WHITE)
                    .transition(Transition::opacity())
                    .transition_motion(Curve::linear(0.05), Curve::linear(0.12)),
            );
        }
        root.child(box_el("d", 43.0))
    }

    let mut rt = Runtime::new(S { b: true, c: true }, view, (120.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(0.1);
    assert_eq!(quad_widths(&rt), vec![40, 41, 42, 43]);

    // Commit 1: `b` exits (anchored before `c`).
    rt.update(|s, _| s.b = false);
    rt.frame(0.0);
    rt.frame(0.05);
    assert_eq!(quad_widths(&rt), vec![40, 41, 42, 43]);

    // Commit 2: anchor `c` also exits (anchored before `d`), while `b` is still exiting.
    rt.update(|s, _| s.c = false);
    rt.frame(0.0);
    rt.frame(0.04);
    assert_eq!(quad_widths(&rt), vec![40, 41, 42, 43], "b must remain before c and both before d");

    // Step past `c`'s shorter exit so `c` prunes while `b` is still exiting: `b` forwards to `d`.
    rt.frame(0.15);
    assert_eq!(quad_widths(&rt), vec![40, 41, 43], "after anchor c prunes, b must still paint before d");

    // Step past `b`'s exit: everything settles back to storage order.
    rt.frame(0.8);
    assert_eq!(quad_widths(&rt), vec![40, 43]);
    assert!(rt.core().paint.layer_paint_order().is_empty());
    assert!(rt.core().tree.exit_slots.is_empty());
}

#[test]
fn ranks_raised_sticky_anchored_and_isolated_layers_composite_cleanly() {
    // 1. Explicit `paint_order`: `c.paint_order(-1)` stays under both `a` and exiting `b`, while
    //    `b` still anchors before `d` (rank 0).
    struct RankState {
        b: bool,
    }
    fn rank_view(s: &RankState, _: &mut Cx<RankState>) -> El {
        let mut root = col().size(120.0, 120.0).child(box_el("a", 40.0));
        if s.b {
            root = root.child(box_el("b", 41.0));
        }
        root.child(box_el("c", 42.0).paint_order(-1))
            .child(box_el("d", 43.0))
    }
    let mut rt = Runtime::new(RankState { b: true }, rank_view, (120.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(0.1);
    assert_eq!(quad_widths(&rt), vec![42, 40, 41, 43]);
    rt.update(|s, _| s.b = false);
    rt.frame(0.0);
    rt.frame(0.05);
    assert_eq!(quad_widths(&rt), vec![42, 40, 41, 43], "paint_order(-1) stays under and b stays before d");

    // 2. Sticky header, `.raise()`, and anchored overlay all paint above exiting `b`, while `b`
    //    stays before normal sibling `d`.
    fn layer_view(s: &RankState, _: &mut Cx<RankState>) -> El {
        let mut root = col().size(120.0, 120.0).child(box_el("a", 40.0));
        if s.b {
            root = root.child(box_el("b", 41.0));
        }
        root.child(box_el("sticky", 42.0).sticky_top(0.0))
            .child(box_el("d", 43.0))
            .child(
                el().key("tip")
                    .size(44.0, 40.0)
                    .fill(Color::WHITE)
                    .anchored("a", Side::Bottom, Align::Start, 0.0),
            )
            .child(box_el("raised", 45.0).raise())
    }
    let mut rt2 = Runtime::new(RankState { b: true }, layer_view, (120.0, 120.0), Env::new(true, 1.0));
    rt2.frame(0.0);
    rt2.frame(0.1);
    let before = quad_widths(&rt2);
    assert_eq!(before, vec![40, 41, 43, 42, 44, 45]);
    rt2.update(|s, _| s.b = false);
    rt2.frame(0.0);
    rt2.frame(0.05);
    assert_eq!(quad_widths(&rt2), before, "exiting sibling must respect sticky, overlay, and raise passes");

    // 3. Isolated layer parent (`clip_rounded` + `opacity`) keeps exiting child in slot and passes
    //    strict `PaintKeep` parity across exit and unmount.
    fn isolated_view(s: &RankState, _: &mut Cx<RankState>) -> El {
        let mut group = col()
            .key("iso")
            .size(100.0, 100.0)
            .clip_rounded(8.0)
            .opacity(0.8)
            .child(box_el("a", 40.0));
        if s.b {
            group = group.child(box_el("b", 41.0));
        }
        group = group.child(box_el("c", 42.0));
        col().size(120.0, 120.0).child(group).child(box_el("after", 43.0))
    }
    let mut rt3 = Runtime::new(RankState { b: true }, isolated_view, (120.0, 120.0), Env::new(true, 1.0));
    rt3.set_paint_keep_strict(true);
    rt3.frame(0.0);
    rt3.frame(0.1);
    rt3.update(|s, _| s.b = false);
    rt3.frame(0.0);
    for f in 0..45 {
        rt3.frame(1.0 / 60.0);
        if f < 25 {
            assert_eq!(quad_widths(&rt3), vec![40, 41, 42, 43], "frame {f}: isolated layer order");
        }
        assert_eq!(rt3.paint_keep_mismatches(), 0, "frame {f}: PaintKeep mismatch");
    }
    assert_eq!(quad_widths(&rt3), vec![40, 42, 43]);
    assert!(rt3.core().paint.layer_paint_order().is_empty());
}

#[test]
fn exit_order_preserves_struct_size_budgets() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160);
        assert_eq!(std::mem::size_of::<Node>(), 144);
    }
    assert!(std::mem::size_of::<crate::Tx>() <= 400);
}
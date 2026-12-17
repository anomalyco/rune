//! Regression tests for per-child vertical margins in growth stacks (`#6834`).
use super::*;
use crate::{ElementInfo, TextEdit, TextStyle, text, text_input};
use rune_layout::prelude::{CompactStyle, auto, percent};

fn find_el<'a>(els: &'a [ElementInfo], key: &str) -> &'a ElementInfo {
    els.iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("missing live element `{key}`"))
}

fn el_by_key<S: 'static>(rt: &Runtime<S>, key: &str) -> ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("missing live element `{key}`"))
}

fn node_idx<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node `{key}`"))
}

fn settle<S: 'static>(rt: &mut Runtime<S>, max_frames: usize) {
    rt.frame(0.0);
    for _ in 0..max_frames {
        rt.frame(1.0 / 60.0);
        if !rt.animating {
            break;
        }
    }
    assert!(!rt.animating, "runtime failed to settle within {max_frames} frames");
}

fn with_pct_margin_top(mut e: El, pct: f32) -> El {
    let mut s = e.style.to_style();
    s.margin.top = percent(pct);
    e.style = CompactStyle::from_style(s);
    e
}

fn with_auto_margin_top(mut e: El) -> El {
    let mut s = e.style.to_style();
    s.margin.top = auto();
    e.style = CompactStyle::from_style(s);
    e
}

fn with_auto_margin_bottom(mut e: El) -> El {
    let mut s = e.style.to_style();
    s.margin.bottom = auto();
    e.style = CompactStyle::from_style(s);
    e
}

#[test]
fn static_growth_child_margins_match_plain_column_across_dpi() {
    #[derive(Clone, Copy)]
    struct Case {
        name: &'static str,
        gap: f32,
        pt: f32,
        pb: f32,
        a_mt: f32,
        a_mb: f32,
        b_mt: f32,
        b_mb: f32,
        b_pct_mt: Option<f32>,
    }

    let cases = [
        Case { name: "repro-mt", gap: 0.0, pt: 0.0, pb: 0.0, a_mt: 0.0, a_mb: 0.0, b_mt: 12.0, b_mb: 0.0, b_pct_mt: None },
        Case { name: "mb-only", gap: 0.0, pt: 0.0, pb: 0.0, a_mt: 0.0, a_mb: 8.0, b_mt: 0.0, b_mb: 0.0, b_pct_mt: None },
        Case { name: "asymmetric", gap: 0.0, pt: 0.0, pb: 0.0, a_mt: 5.0, a_mb: 9.0, b_mt: 14.0, b_mb: 7.0, b_pct_mt: None },
        Case { name: "negative-mt", gap: 0.0, pt: 0.0, pb: 0.0, a_mt: 0.0, a_mb: 0.0, b_mt: -6.0, b_mb: 4.0, b_pct_mt: None },
        Case { name: "percent-mt", gap: 0.0, pt: 4.0, pb: 6.0, a_mt: 0.0, a_mb: 0.0, b_mt: 0.0, b_mb: 0.0, b_pct_mt: Some(0.1) },
        Case { name: "gap-pad-margins", gap: 6.0, pt: 10.0, pb: 14.0, a_mt: 4.0, a_mb: 8.0, b_mt: 12.0, b_mb: 5.0, b_pct_mt: None },
    ];

    for scale in [1.0_f32, 1.25, 1.5, 2.0] {
        for c in cases {
            let build = |growth: bool| {
                let mut rt = Runtime::new(
                    (growth, c),
                    |&(growth, c), _| {
                        let mut stack = col().key("stack").w(240.0).gap(c.gap).pt(c.pt).pb(c.pb);
                        if growth {
                            stack = stack.growth(GrowthSpec::default());
                        }
                        let a = text("A").key("a").h(32.0).mt(c.a_mt).mb(c.a_mb);
                        let mut b = text("B").key("b").h(32.0).mb(c.b_mb);
                        b = if let Some(pct) = c.b_pct_mt {
                            with_pct_margin_top(b, pct)
                        } else {
                            b.mt(c.b_mt)
                        };
                        stack.child(a).child(b)
                    },
                    (240.0, 200.0),
                    Env::new(false, scale),
                );
                settle(&mut rt, 60);
                rt
            };

            let plain = build(false);
            let grown = build(true);

            let plain_els = plain.elements();
            let grown_els = grown.elements();
            for key in ["a", "b"] {
                let pe = find_el(&plain_els, key);
                let ge = find_el(&grown_els, key);
                assert!(
                    (ge.rect[1] - pe.rect[1]).abs() < 1e-3,
                    "case={} scale={scale} key={key}: presented y {} != plain {}",
                    c.name, ge.rect[1], pe.rect[1]
                );
                assert!(
                    (ge.rect[1] - ge.target[1]).abs() < 1e-3,
                    "case={} scale={scale} key={key}: presented y {} != target y {}",
                    c.name, ge.rect[1], ge.target[1]
                );
                let idx = node_idx(&grown, key);
                assert!(
                    grown.paint.row_dy_at(idx).abs() < 1e-4,
                    "case={} scale={scale} key={key}: row_dy={} must be 0 at rest",
                    c.name,
                    grown.paint.row_dy_at(idx)
                );
            }

            let stack_idx = node_idx(&grown, "stack");
            let stack_id = grown.tree.nodes[stack_idx].id;
            let stack = &grown.motion.stacks[&stack_id];
            let presented_h = tracks::MotionState::stack_presented_h(stack, &stack.order, &grown.motion.grows);
            let target_h = f64::from(grown.tree.nodes[stack_idx].target[3] - grown.tree.nodes[stack_idx].target[1]);
            assert!(
                (presented_h - target_h).abs() < 1e-3,
                "case={} scale={scale}: stack_presented_h={presented_h} != target_h={target_h}",
                c.name
            );
        }
    }
}

#[test]
fn zero_margin_growth_stack_allocates_no_margin_map_and_skips_out_of_flow() {
    let mut rt = Runtime::new(
        true,
        |&show_badge, _| {
            let mut stack = col()
                .key("stack")
                .w(240.0)
                .pt(8.0)
                .pb(10.0)
                .gap(6.0)
                .growth(GrowthSpec::default())
                .child(el().key("a").w_full().h(32.0))
                .child(el().key("b").w_full().h(32.0));
            if show_badge {
                stack = stack.child(el().key("badge").absolute(4.0, 4.0).size(16.0, 16.0));
            }
            stack
        },
        (240.0, 200.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt, 60);

    let stack_id = rt.tree.nodes[node_idx(&rt, "stack")].id;
    let badge_id = rt.tree.nodes[node_idx(&rt, "badge")].id;
    let stack = &rt.motion.stacks[&stack_id];
    assert!(stack.margins.is_empty(), "zero-margin stack must keep margins empty");
    assert_eq!(stack.margins.capacity(), 0, "zero-margin stack must allocate 0 capacity");
    assert!(!stack.order.contains(&badge_id), "out-of-flow child must not enter stack.order");
    assert!(!stack.closing.contains_key(&badge_id), "out-of-flow child must not enter stack.closing");

    // Removing the out-of-flow child must not introduce closing space or margins.
    rt.update(|show, _| *show = false);
    rt.frame(1.0 / 60.0);
    let stack = &rt.motion.stacks[&stack_id];
    assert!(stack.closing.is_empty(), "removing out-of-flow child must not add closing row");
    assert_eq!(stack.margins.capacity(), 0);
}

#[test]
fn justify_end_between_and_auto_margins_reconcile_presented_positions() {
    #[derive(Clone, Copy)]
    enum Mode {
        JustifyEnd,
        JustifyBetween,
        AutoBetween,
    }

    for mode in [Mode::JustifyEnd, Mode::JustifyBetween, Mode::AutoBetween] {
        let build = |growth: bool| {
            let mut rt = Runtime::new(
                (growth, mode),
                |&(growth, mode), _| {
                    let mut stack = col().key("stack").size(240.0, 220.0).pt(10.0).pb(12.0);
                    if growth {
                        stack = stack.growth(GrowthSpec::default());
                    }
                    match mode {
                        Mode::JustifyEnd => {
                            stack = stack
                                .justify_end()
                                .child(el().key("a").w_full().h(32.0).mt(6.0))
                                .child(el().key("b").w_full().h(32.0).mt(12.0).mb(8.0));
                        }
                        Mode::JustifyBetween => {
                            stack = stack
                                .justify_between()
                                .child(el().key("a").w_full().h(32.0))
                                .child(el().key("b").w_full().h(32.0).mt(10.0))
                                .child(el().key("c").w_full().h(32.0));
                        }
                        Mode::AutoBetween => {
                            stack = stack
                                .child(with_auto_margin_bottom(el().key("a").w_full().h(32.0)))
                                .child(el().key("b").w_full().h(32.0).mt(4.0))
                                .child(with_auto_margin_top(el().key("c").w_full().h(32.0)));
                        }
                    }
                    stack
                },
                (240.0, 240.0),
                Env::new(true, 1.0),
            );
            settle(&mut rt, 60);
            rt
        };

        let plain = build(false);
        let grown = build(true);
        let plain_els = plain.elements();
        let grown_els = grown.elements();
        let keys: &[&str] = match mode {
            Mode::JustifyEnd => &["a", "b"],
            Mode::JustifyBetween | Mode::AutoBetween => &["a", "b", "c"],
        };
        for &key in keys {
            let pe = find_el(&plain_els, key);
            let ge = find_el(&grown_els, key);
            assert!(
                (ge.rect[1] - pe.rect[1]).abs() < 1e-2,
                "key={key}: grown y={} != plain y={}",
                ge.rect[1], pe.rect[1]
            );
            assert!(
                grown.paint.row_dy_at(node_idx(&grown, key)).abs() < 1e-3,
                "key={key}: row_dy must settle to 0"
            );
        }
        let s_idx = node_idx(&grown, "stack");
        let s_id = grown.tree.nodes[s_idx].id;
        let stack = &grown.motion.stacks[&s_id];
        let presented_h = tracks::MotionState::stack_presented_h(stack, &stack.order, &grown.motion.grows);
        let target_h = f64::from(grown.tree.nodes[s_idx].target[3] - grown.tree.nodes[s_idx].target[1]);
        assert!((presented_h - target_h).abs() < 1e-2, "presented_h={presented_h} != target_h={target_h}");
    }
}

#[test]
fn stick_bottom_scroll_into_view_and_caret_respect_growth_child_margins() {
    // 1. Pinned bottom (`stick_bottom`) stays flush with last row's bottom margin + container pb.
    let mut rt = Runtime::new(
        8usize,
        |&count, _| {
            let mut stack = col()
                .key("stack")
                .w_full()
                .pt(8.0)
                .pb(12.0)
                .growth(GrowthSpec::default());
            for i in 0..count {
                stack = stack.child(
                    el().key(format!("r{i}"))
                        .w_full()
                        .h(40.0)
                        .mt(if i == 0 { 0.0 } else { 14.0 })
                        .mb(6.0),
                );
            }
            col()
                .key("scroll")
                .size(240.0, 200.0)
                .scroll(ScrollSpec { stick_bottom: true })
                .child(stack)
        },
        (240.0, 200.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt, 60);
    let r7 = el_by_key(&rt, "r7");
    // Bottom of r7 + mb(6) + pb(12) == viewport bottom (200).
    assert!(
        ((r7.rect[1] + r7.rect[3]) - (200.0 - 18.0)).abs() < 0.25,
        "pinned bottom r7 rect={:?}",
        r7.rect
    );

    // Append a new margined row and verify stick_bottom settles flush at the bottom.
    rt.update(|n, _| *n = 9);
    settle(&mut rt, 180);
    let r8 = el_by_key(&rt, "r8");
    assert!(
        ((r8.rect[1] + r8.rect[3]) - (200.0 - 18.0)).abs() < 0.25,
        "after append r8 rect={:?}",
        r8.rect
    );

    // 2. `scroll_into_view` reveals an off-screen margined row cleanly into the viewport.
    rt.update(|_, tx| tx.scroll_into_view("r1"));
    settle(&mut rt, 60);
    let r1 = el_by_key(&rt, "r1");
    assert!(
        r1.rect[1] >= -0.5 && r1.rect[1] + r1.rect[3] <= 200.5,
        "scroll_into_view r1 rect={:?} must sit inside [0, 200]",
        r1.rect
    );

    // 3. Focused text_input caret inside a margined growth stack aligns with its presented rect.
    let mut edit = TextEdit::new("hello");
    edit.focused = true;
    let mut caret_rt = Runtime::new(
        edit,
        |edit, _| {
            let st = TextStyle::new(14.0, 400.0).lh(20.0);
            col()
                .key("stack")
                .w(240.0)
                .growth(GrowthSpec::default())
                .child(el().key("head").w_full().h(32.0).mb(10.0))
                .child(
                    text_input(edit, st)
                        .key("field")
                        .w_full()
                        .h(28.0)
                        .mt(16.0)
                        .on_edit(|e: &mut TextEdit| e),
                )
        },
        (240.0, 160.0),
        Env::new(true, 1.0),
    );
    settle(&mut caret_rt, 60);
    let field_idx = node_idx(&caret_rt, "field");
    assert!(
        caret_rt.core().stack_row_dy(&caret_rt.tree.nodes, field_idx).abs() < 1e-4,
        "stack_row_dy must be 0 at rest"
    );
    let field_el = el_by_key(&caret_rt, "field");
    let caret = field_el.caret.expect("focused field must report caret");
    assert!(
        caret[1] >= field_el.rect[1] - 1.0
            && caret[1] + caret[3] <= field_el.rect[1] + field_el.rect[3] + 1.0,
        "caret {caret:?} must sit inside presented field rect {:?}",
        field_el.rect
    );
}

#[test]
fn row_reorder_accounts_for_per_row_margins() {
    // Unit check on `Reorder::measure` with distinct old/new margins.
    let (a, b) = (NodeId(1), NodeId(2));
    let mut r = row_reorder::Reorder::default();
    r.measure(
        true,
        &[a, b],
        &[b, a],
        4.0,
        |id| Some(if id == a { 30.0 } else { 50.0 }),
        |id| if id == a { (0.0, 6.0) } else { (12.0, 0.0) },
        |id| if id == b { (0.0, 6.0) } else { (12.0, 0.0) },
    );
    // Before: a @ 0, b @ 30 + 6 + 4 + 12 = 52.
    // After:  b @ 0, a @ 50 + 6 + 4 + 12 = 72.
    assert!((r.jump(a) - (0.0 - 72.0)).abs() < 1e-3, "jump(a)={}", r.jump(a));
    assert!((r.jump(b) - (52.0 - 0.0)).abs() < 1e-3, "jump(b)={}", r.jump(b));

    // Runtime check: swapping two differently-margined rows slides from old presented tops to new.
    let mut rt = Runtime::new(
        vec![("a", 30.0_f32, 4.0_f32, 6.0_f32), ("b", 50.0_f32, 12.0_f32, 2.0_f32)],
        |rows, _| {
            let mut stack = col()
                .key("stack")
                .w(240.0)
                .pt(10.0)
                .gap(4.0)
                .growth(GrowthSpec::default());
            for &(k, h, mt, mb) in rows {
                stack = stack.child(el().key(k).w_full().h(h).mt(mt).mb(mb).fill(Color::WHITE));
            }
            stack
        },
        (240.0, 200.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt, 60);
    let a0 = find_el(&rt.elements(), "a").rect[1];
    let b0 = find_el(&rt.elements(), "b").rect[1];
    assert!((a0 - 14.0).abs() < 1e-3);
    assert!((b0 - (14.0 + 30.0 + 6.0 + 4.0 + 12.0)).abs() < 1e-3);

    rt.update(|rows, _| rows.swap(0, 1));
    rt.frame(1.0 / 120.0);
    let a_mid = find_el(&rt.elements(), "a").rect[1];
    let b_mid = find_el(&rt.elements(), "b").rect[1];
    assert!(a_mid > a0 && a_mid < 78.0, "a slides smoothly from {a0}: {a_mid}");
    assert!(b_mid < b0 && b_mid > 22.0, "b slides smoothly from {b0}: {b_mid}");

    settle(&mut rt, 240);
    let a1 = find_el(&rt.elements(), "a").rect[1];
    let b1 = find_el(&rt.elements(), "b").rect[1];
    // After swap: b @ 10 + 12 = 22, a @ 22 + 50 + 2 + 4 + 4 = 82.
    assert!((b1 - 22.0).abs() < 1e-2, "b1={b1}");
    assert!((a1 - 82.0).abs() < 1e-2, "a1={a1}");
}

#[test]
fn opening_resizing_closing_and_resurrecting_row_margin_lifecycle() {
    #[derive(Clone)]
    struct RowSpec {
        key: &'static str,
        h: f32,
        mt: f32,
        mb: f32,
    }

    let mut rt = Runtime::new(
        vec![
            RowSpec { key: "a", h: 32.0, mt: 0.0, mb: 0.0 },
            RowSpec { key: "c", h: 32.0, mt: 0.0, mb: 0.0 },
        ],
        |rows, _| {
            let mut stack = col().key("stack").w(240.0).growth(GrowthSpec::default());
            for r in rows {
                stack = stack.child(
                    el().key(r.key)
                        .w_full()
                        .h(r.h)
                        .mt(r.mt)
                        .mb(r.mb)
                        .fill(Color::WHITE),
                );
            }
            stack
        },
        (240.0, 400.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt, 60);
    let stack_id = rt.tree.nodes[node_idx(&rt, "stack")].id;

    // 1. Insert row "b" (h=32, mt=12, mb=8) between "a" and "c": opens smoothly from 0.
    rt.update(|rows, _| {
        rows.insert(1, RowSpec { key: "b", h: 32.0, mt: 12.0, mb: 8.0 });
    });
    rt.frame(0.0);
    let b_id = rt.tree.nodes[node_idx(&rt, "b")].id;
    {
        let stack = &rt.motion.stacks[&stack_id];
        let m = stack.margins[&b_id];
        assert!((m.scale_ref_h - 32.0).abs() < 1e-3, "new row sets scale_ref_h={}", m.scale_ref_h);
        let (mt0, mb0) = stack.row_margin(&b_id, rt.motion.grows[&b_id].h);
        assert!(mt0.abs() < 1e-3 && mb0.abs() < 1e-3, "at h=0 margin starts at 0: ({mt0}, {mb0})");
    }
    let c_at_zero = find_el(&rt.elements(), "c").rect[1];
    assert!((c_at_zero - 32.0).abs() < 0.1, "c must not jump on insert frame: {c_at_zero}");

    // Advance partway and verify linear margin scaling.
    let mut saw_mid = false;
    for _ in 0..40 {
        rt.frame(1.0 / 60.0);
        let g_h = rt.motion.grows[&b_id].h;
        if g_h > 4.0 && g_h < 28.0 {
            saw_mid = true;
            let (mt, mb) = rt.motion.stacks[&stack_id].row_margin(&b_id, g_h);
            let k = g_h / 32.0;
            assert!((mt - 12.0 * k).abs() < 1e-2 && (mb - 8.0 * k).abs() < 1e-2);
            break;
        }
    }
    assert!(saw_mid, "must observe opening row mid-climb");

    settle(&mut rt, 180);
    assert_eq!(rt.motion.stacks[&stack_id].margins[&b_id].scale_ref_h, 0.0, "scale_ref_h clears on settle");
    assert!((find_el(&rt.elements(), "b").rect[1] - 44.0).abs() < 1e-2);
    assert!((find_el(&rt.elements(), "c").rect[1] - 84.0).abs() < 1e-2);

    // 2. Existing non-zero resize (32 -> 200 -> 32): full margins stay steady (`scale_ref_h == 0.0`).
    for next_h in [200.0_f32, 32.0_f32] {
        rt.update(|rows, _| rows[1].h = next_h);
        for _ in 0..8 {
            rt.frame(1.0 / 60.0);
            let stack = &rt.motion.stacks[&stack_id];
            assert_eq!(stack.margins[&b_id].scale_ref_h, 0.0, "resize must hold scale_ref_h at 0");
            assert_eq!(stack.row_margin(&b_id, rt.motion.grows[&b_id].h), (12.0, 8.0));
        }
        settle(&mut rt, 180);
    }

    // 3. Remove row "b": holds full margins during 0.15 s fade hold, then collapses linearly.
    rt.update(|rows, _| {
        rows.remove(1);
    });
    rt.frame(0.0);
    assert!(rt.motion.stacks[&stack_id].closing.contains_key(&b_id));
    // During fade hold (< 0.15 s), c must stay at 84.0 with full (12, 8) margins held.
    for _ in 0..6 {
        rt.frame(1.0 / 60.0);
        let c_y = find_el(&rt.elements(), "c").rect[1];
        assert!((c_y - 84.0).abs() < 0.1, "c must hold at 84 during fade hold: {c_y}");
    }
    // Step past the 0.15 s fade hold until "b" is mid-collapse, then resurrect "b"!
    let mut mid_collapse_margin = None;
    let mut mid_collapse_c_y = None;
    for _ in 0..40 {
        rt.frame(1.0 / 60.0);
        if let Some(g) = rt.motion.grows.get(&b_id)
            && g.h > 4.0
            && g.h < 26.0
        {
            mid_collapse_margin = Some(rt.motion.stacks[&stack_id].row_margin(&b_id, g.h));
            mid_collapse_c_y = Some(find_el(&rt.elements(), "c").rect[1]);
            break;
        }
    }
    let (mt_before, mb_before) = mid_collapse_margin.expect("must observe closing row mid-collapse");
    let c_before = mid_collapse_c_y.expect("must observe c y mid-collapse");
    assert!(mt_before > 0.5 && mt_before < 11.5 && mb_before > 0.3 && mb_before < 7.7);

    // 4. Resurrect "b" mid-collapse: margin stays continuous with zero jump, then reopens to full.
    rt.update(|rows, _| {
        rows.insert(1, RowSpec { key: "b", h: 32.0, mt: 12.0, mb: 8.0 });
    });
    rt.frame(0.0);
    let (mt_after, mb_after) = rt.motion.stacks[&stack_id].row_margin(&b_id, rt.motion.grows[&b_id].h);
    let c_after = find_el(&rt.elements(), "c").rect[1];
    assert!(
        (mt_after - mt_before).abs() < 0.25 && (mb_after - mb_before).abs() < 0.25,
        "resurrection margin jump: ({mt_before}, {mb_before}) -> ({mt_after}, {mb_after})"
    );
    assert!(
        (c_after - c_before).abs() < 0.25,
        "resurrection c_y jump: {c_before} -> {c_after}"
    );
    settle(&mut rt, 180);
    assert_eq!(rt.motion.stacks[&stack_id].margins[&b_id].scale_ref_h, 0.0);
    assert!((find_el(&rt.elements(), "c").rect[1] - 84.0).abs() < 1e-2);

    // 5. Remove "b" to full completion: margins collapse to 0 and entry is pruned from `stack.margins`.
    rt.update(|rows, _| {
        rows.remove(1);
    });
    settle(&mut rt, 240);
    let stack = &rt.motion.stacks[&stack_id];
    assert!(!stack.margins.contains_key(&b_id), "pruned closing row must leave stack.margins");
    assert!(!stack.order.contains(&b_id), "pruned closing row must leave stack.order");
    assert!((find_el(&rt.elements(), "c").rect[1] - 32.0).abs() < 1e-2);
}

#[test]
fn half_collapsed_resurrection_to_larger_target_never_jumps_margin_backward() {
    #[derive(Clone)]
    struct RowSpec {
        key: &'static str,
        h: f32,
        mt: f32,
        mb: f32,
    }

    let mut rt = Runtime::new(
        vec![
            RowSpec { key: "a", h: 32.0, mt: 0.0, mb: 0.0 },
            RowSpec { key: "b", h: 32.0, mt: 12.0, mb: 8.0 },
            RowSpec { key: "c", h: 32.0, mt: 0.0, mb: 0.0 },
        ],
        |rows, _| {
            let mut stack = col().key("stack").w(240.0).growth(GrowthSpec::default());
            for r in rows {
                stack = stack.child(
                    el().key(r.key)
                        .w_full()
                        .h(r.h)
                        .mt(r.mt)
                        .mb(r.mb)
                        .fill(Color::WHITE),
                );
            }
            stack
        },
        (240.0, 400.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt, 60);
    let stack_id = rt.tree.nodes[node_idx(&rt, "stack")].id;
    let b_id = rt.tree.nodes[node_idx(&rt, "b")].id;

    // Remove "b" and step past the 0.15 s hold until it is roughly half-collapsed (~16 pt).
    rt.update(|rows, _| {
        rows.remove(1);
    });
    rt.frame(0.0);
    let mut mid_state = None;
    for _ in 0..45 {
        rt.frame(1.0 / 60.0);
        if let Some(g) = rt.motion.grows.get(&b_id)
            && g.h > 8.0
            && g.h < 20.0
        {
            let (mt, mb) = rt.motion.stacks[&stack_id].row_margin(&b_id, g.h);
            mid_state = Some((g.h, mt, mb));
            break;
        }
    }
    let (h_before, mt_before, mb_before) = mid_state.expect("must observe b mid-collapse");
    assert!(mt_before > 2.5 && mt_before < 8.5, "mt_before={mt_before} at h={h_before}");

    // Resurrect "b" to a LARGER target (64 pt, double its original 32 pt height): its effective
    // margin must NOT drop backward (e.g. from ~6 pt to ~3 pt) and must climb monotonically to
    // (12.0, 8.0).
    rt.update(|rows, _| {
        rows.insert(1, RowSpec { key: "b", h: 64.0, mt: 12.0, mb: 8.0 });
    });
    rt.frame(0.0);
    let (mut prev_mt, mut prev_mb) =
        rt.motion.stacks[&stack_id].row_margin(&b_id, rt.motion.grows[&b_id].h);
    assert!(
        (prev_mt - mt_before).abs() < 1e-3 && (prev_mb - mb_before).abs() < 1e-3,
        "resurrection to larger target jumped margin: ({mt_before}, {mb_before}) -> ({prev_mt}, {prev_mb})"
    );

    for frame in 0..180 {
        rt.frame(1.0 / 60.0);
        let (mt, mb) = rt.motion.stacks[&stack_id].row_margin(&b_id, rt.motion.grows[&b_id].h);
        assert!(
            mt >= prev_mt - 1e-4 && mb >= prev_mb - 1e-4,
            "frame {frame}: margin moved backward ({prev_mt}, {prev_mb}) -> ({mt}, {mb})"
        );
        prev_mt = mt;
        prev_mb = mb;
        if !rt.animating {
            break;
        }
    }
    assert!(!rt.animating);
    assert!((prev_mt - 12.0).abs() < 1e-3 && (prev_mb - 8.0).abs() < 1e-3);
    assert_eq!(rt.motion.stacks[&stack_id].margins[&b_id].scale_ref_h, 0.0);
}

#[test]
fn negative_margin_slack_and_out_of_flow_child_dy() {
    // 1. Opening a 32 pt row with -8 pt top margin consumes 24 pt of stack.grown, not 32 pt.
    let mut rt = Runtime::new(
        false,
        |&show_neg, _| {
            let mut stack = col()
                .key("stack")
                .w(240.0)
                .growth(GrowthSpec::default())
                .child(el().key("a").w_full().h(32.0))
                .child(el().key("overlay").absolute(4.0, 4.0).size(16.0, 16.0));
            if show_neg {
                stack = stack.child(el().key("neg").w_full().h(32.0).mt(-8.0));
            }
            stack
        },
        (240.0, 200.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt, 60);
    let stack_id = rt.tree.nodes[node_idx(&rt, "stack")].id;

    rt.update(|show, _| *show = true);
    rt.frame(0.0);
    // While the stack is actively animating, an out-of-flow child absent from `stack.tops` must
    // never inherit preceding growth deltas in `stack_row_dy`.
    let overlay_idx = node_idx(&rt, "overlay");
    assert_eq!(
        rt.core().stack_row_dy(&rt.tree.nodes, overlay_idx),
        0.0,
        "out-of-flow child must report zero stack_row_dy"
    );

    let mut total_grown = 0.0f32;
    let mut still_moving = true;
    for _ in 0..180 {
        still_moving = rt.core_mut().step_growth(1.0 / 60.0);
        if let Some(st) = rt.motion.stacks.get_mut(&stack_id) {
            total_grown += std::mem::take(&mut st.grown);
        }
        if !still_moving {
            break;
        }
    }
    assert!(!still_moving, "growth track must settle");
    assert!(
        (total_grown - 24.0).abs() < 0.25,
        "32 pt row with -8 pt margin must consume ~24 pt slack, got {total_grown}"
    );
}
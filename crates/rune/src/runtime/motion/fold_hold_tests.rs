use super::*;
use crate::el::{GrowthSpec, ScrollSpec, col, el};

fn fold_span(nodes: &[Node], key: &str) -> (usize, usize) {
    let j = nodes.iter().position(|n| n.key.as_deref() == Some(key)).expect("fold row");
    let mut end = j + 1;
    while end < nodes.len() && nodes[end].parent().is_some_and(|p| p >= j) {
        end += 1;
    }
    (j, end)
}

#[test]
fn fold_leading_top_header_rejects_clipped_intermediate_ancestors() {
    #[derive(Clone, Copy)]
    enum ClipKind {
        None,
        Soft,
        Rounded,
        Corners,
    }

    fn view(s: &(bool, ClipKind), _: &mut Cx<(bool, ClipKind)>) -> El {
        let mut group = col()
            .key("group")
            .w_full()
            .pt(12.0)
            .child(el().key("hdr").w_full().h(28.0).fill(Color::WHITE).sticky_top(0.0));
        group = match s.1 {
            ClipKind::None => group,
            ClipKind::Soft => group.clip_soft(0.0),
            ClipKind::Rounded => group.clip_rounded(6.0),
            ClipKind::Corners => group.clip_corners([4.0; 4]),
        };
        if s.0 {
            group = group.child(
                col()
                    .key("steps")
                    .w_full()
                    .children((0..40).map(|k| el().key(format!("step-{k}")).w_full().h(28.0))),
            );
        }
        let stack = col().key("stack").w_full().growth(GrowthSpec::default()).children([
            el().key("before").w_full().h(620.0),
            col().key("turn").w_full().fold_glide(rune_motion::Spring::new(0.20, 0.0)).child(group),
            el().key("after").w_full().h(40.0),
        ]);
        col().key("scroll").size(300.0, 600.0).scroll(ScrollSpec { stick_bottom: true }).child(stack)
    }

    let mut plain = Runtime::new((true, ClipKind::None), view, (300.0, 600.0), Env::new(true, 1.0));
    plain.frame(0.0);
    let (j, end) = fold_span(&plain.tree.nodes, "turn");
    assert!(fold_leading_top_header(&plain.tree.nodes, &plain.tree.tables, j, end).is_some(), "unclipped group qualifies");

    for kind in [ClipKind::Soft, ClipKind::Rounded, ClipKind::Corners] {
        let mut rt = Runtime::new((false, kind), view, (300.0, 600.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.update(|s, _| s.0 = true);
        rt.frame(1.0 / 120.0);
        let (j, end) = fold_span(&rt.tree.nodes, "turn");
        assert_eq!(
            fold_leading_top_header(&rt.tree.nodes, &rt.tree.tables, j, end),
            None,
            "clipped intermediate ancestor must not qualify as fold header container"
        );
        let turn_id = rt.tree.nodes[j].id;
        assert!(
            !rt.motion.fold_headers.contains_key(&turn_id),
            "pinned open must not counter-shift header outside clipped ancestor"
        );
    }
}

#[test]
fn fold_leading_top_header_rejects_partial_height_intermediate_ancestor() {
    fn partial_view(open: &bool, _: &mut Cx<bool>) -> El {
        let header_box = col()
            .key("header_box")
            .w_full()
            .pt(8.0)
            .child(el().key("hdr").w_full().h(28.0).fill(Color::WHITE).sticky_top(0.0));
        let mut turn = col()
            .key("turn")
            .w_full()
            .pb(16.0)
            .fold_glide(rune_motion::Spring::new(0.20, 0.0))
            .child(header_box);
        if *open {
            turn = turn.child(
                col()
                    .key("steps")
                    .w_full()
                    .children((0..40).map(|k| el().key(format!("step-{k}")).w_full().h(28.0))),
            );
        }
        let stack = col().key("stack").w_full().growth(GrowthSpec::default()).children([
            el().key("before").w_full().h(620.0),
            turn,
            el().key("after").w_full().h(40.0),
        ]);
        col().key("scroll").size(300.0, 600.0).scroll(ScrollSpec { stick_bottom: true }).child(stack)
    }

    fn full_padded_view(open: &bool, _: &mut Cx<bool>) -> El {
        let mut group = col()
            .key("group")
            .w_full()
            .pt(8.0)
            .child(el().key("hdr").w_full().h(28.0).fill(Color::WHITE).sticky_top(0.0));
        if *open {
            group = group.child(
                col()
                    .key("steps")
                    .w_full()
                    .children((0..40).map(|k| el().key(format!("step-{k}")).w_full().h(28.0))),
            );
        }
        let turn = col()
            .key("turn")
            .w_full()
            .pb(16.0)
            .fold_glide(rune_motion::Spring::new(0.20, 0.0))
            .child(group);
        let stack = col().key("stack").w_full().growth(GrowthSpec::default()).children([
            el().key("before").w_full().h(620.0),
            turn,
            el().key("after").w_full().h(40.0),
        ]);
        col().key("scroll").size(300.0, 600.0).scroll(ScrollSpec { stick_bottom: true }).child(stack)
    }

    // Partial-height wrapper (`header_box` stops above `steps`) does not reach `turn`'s content bottom.
    let mut rt = Runtime::new(false, partial_view, (300.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|open, _| *open = true);
    rt.frame(1.0 / 120.0);
    let (j, end) = fold_span(&rt.tree.nodes, "turn");
    assert_eq!(fold_leading_top_header(&rt.tree.nodes, &rt.tree.tables, j, end), None);
    assert!(!rt.motion.fold_headers.contains_key(&rt.tree.nodes[j].id));

    // Full-height wrapper inside a bottom-padded fold (`turn.pb(16.0)`) reaches `target[3] - inset[3]` and qualifies.
    let mut full = Runtime::new(true, full_padded_view, (300.0, 600.0), Env::new(true, 1.0));
    full.frame(0.0);
    let (fj, fend) = fold_span(&full.tree.nodes, "turn");
    let hdr_idx = full.tree.nodes.iter().position(|n| n.key.as_deref() == Some("hdr")).unwrap();
    assert_eq!(fold_leading_top_header(&full.tree.nodes, &full.tree.tables, fj, fend), Some((hdr_idx, 0.0)));
}

#[test]
fn fold_leading_top_header_computes_sticky_top_showing_tail_inset_and_glides_cleanly() {
    fn view(open: &bool, _: &mut Cx<bool>) -> El {
        let mut group = col()
            .key("group")
            .w_full()
            .pt(26.0)
            .child(el().key("hdr").w_full().h(48.0).fill(Color::WHITE).sticky_top_showing(20.0));
        if *open {
            group = group.child(
                col()
                    .key("steps")
                    .w_full()
                    .children((0..40).map(|k| el().key(format!("step-{k}")).w_full().h(28.0))),
            );
        }
        let stack = col().key("stack").w_full().growth(GrowthSpec::default()).children([
            el().key("before").w_full().h(620.0),
            col().key("turn").w_full().fold_glide(rune_motion::Spring::new(0.20, 0.0)).child(group),
            el().key("after").w_full().h(40.0),
        ]);
        col().key("scroll").size(300.0, 600.0).scroll(ScrollSpec { stick_bottom: true }).child(stack)
    }

    let mut run = crate::motion_gate::Run::new(
        Runtime::new(false, view, (300.0, 600.0), Env::new(true, 1.0)),
        120.0,
    );
    run.idle(0.1);
    run.step();
    let (j, end) = fold_span(&run.rt.tree.nodes, "turn");
    let hdr_idx = run.rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("hdr")).unwrap();
    assert_eq!(
        fold_leading_top_header(&run.rt.tree.nodes, &run.rt.tree.tables, j, end),
        Some((hdr_idx, -28.0)),
        "sticky_top_showing(20.0) on a 48 pt header has effective top inset 20 - 48 = -28 pt"
    );

    let mut prev_y = run.rt.elements().into_iter().find(|e| e.key.as_deref() == Some("hdr")).unwrap().rect[1];
    run.act("open", |rt| rt.update(|open, _| *open = true));
    for f in 0..180 {
        run.step();
        let hdr = run.rt.elements().into_iter().find(|e| e.key.as_deref() == Some("hdr")).unwrap();
        let tail_visible = hdr.visible[3] >= 20.0 - 0.5 - 1e-3;
        run.assert_invariant("group/hdr", tail_visible, "sticky_top_showing tail stays visible");
        assert!(tail_visible, "frame {f}: hdr tail clipped: {:?}", hdr.visible);
        assert!(hdr.rect[1] <= prev_y + 0.5, "frame {f}: hdr reversed {prev_y} -> {}", hdr.rect[1]);
        prev_y = hdr.rect[1];
    }
    assert!(!run.rt.animating, "fold settled");
    assert!((prev_y + 28.0).abs() < 0.5, "settled at effective tail top -28 pt: {prev_y}");
    let bad: Vec<_> = run
        .finish()
        .into_iter()
        .filter(|f| ["jump", "reversal", "overshoot", "step-snap", "invariant"].contains(&f.kind))
        .collect();
    assert!(bad.is_empty(), "{bad:#?}");
}

#[test]
fn restore_above_shifts_active_glide_destination_with_offset() {
    use crate::runtime::scroll::mode::Hand;

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let stack = col()
            .key("stack")
            .w_full()
            .growth(GrowthSpec::default())
            .child(el().key("fold").w_full().h(200.0))
            .child(el().key("tail").w_full().h(800.0));
        col().key("scroll").size(300.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).child(stack)
    }

    let mut rt = Runtime::new((), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let scroll_idx = rt.core().scroll_viewport("scroll").unwrap();
    let scroll_id = rt.tree.nodes[scroll_idx].id;
    let stack_idx = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("stack")).unwrap();
    let fold_id = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("fold")).unwrap().id;

    {
        let st = rt.scroll.scrolls.get_mut(&scroll_id).unwrap();
        st.offset = 120.0;
        st.max = 800.0;
        st.mode = ScrollMode::Glide {
            v: 150.0,
            to: GlideTo::Offset(300.0),
            direct: false,
            hand: Hand::default(),
        };
    }

    rt.core_mut().restore_above(stack_idx, fold_id, 95.0);

    let st = &rt.scroll.scrolls[&scroll_id];
    assert!((st.offset - 215.0).abs() < 1e-6, "offset shifted by +95 pt: {}", st.offset);
    match st.mode {
        ScrollMode::Glide { to: GlideTo::Offset(to), .. } => {
            assert!((to - 395.0).abs() < 1e-6, "Glide destination shifted by +95 pt: {to}");
        }
        other => panic!("expected shifted GlideMode, got {other:?}"),
    }
}

use super::{snap, snap_with};
use crate::runtime::scroll::drawn::SnapEvent;
use crate::{Color, Cx, El, Env, Runtime, ScrollSpec, col, el};

fn fills<S: 'static>(rt: &Runtime<S>) -> Vec<[f32; 4]> {
    rt.core()
        .instances
        .iter()
        .filter(|i| i.kind() == Some(crate::render::Kind::Rect) && i.fill[3] > 0.0)
        .map(|i| i.rect)
        .collect()
}

fn node_idx<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key:?}"))
}

#[test]
fn out_of_flow_thin_bars_stay_one_px_while_in_flow_siblings_tile_gaplessly() {
    // Direct `snap_with(..., cap_thin = true)` sweep: out-of-flow 1.0 pt (and 0.99 pt) thin bars
    // stay 1 px thick across fractional y offsets at 1.0x, 1.1x, 1.25x, and 1.5x instead of
    // doubling to 2 px.
    for scale in [1.0f32, 1.1, 1.25, 1.5] {
        for h_pt in [1.0f32, 0.99] {
            for k in 0..200 {
                let y = 10.0 + k as f32 * 0.013;
                let r = snap_with(
                    [0.0, y * scale, 100.0, (y + h_pt) * scale],
                    [0.0; 4],
                    [0.0; 2],
                    None,
                    true,
                    |_, c| c,
                )
                .0;
                assert_eq!(r[1].fract(), 0.0, "scale={scale} h={h_pt} y={y}: y0 not whole: {r:?}");
                assert_eq!(r[3].fract(), 0.0, "scale={scale} h={h_pt} y={y}: y1 not whole: {r:?}");
                assert_eq!(
                    r[3] - r[1],
                    1.0,
                    "scale={scale} h={h_pt} y={y}: thin bar doubled to {} px: {r:?}",
                    r[3] - r[1]
                );
            }
        }
    }

    // In-flow (`snap`, `cap_thin = false`) thin boxes keep shared rounded edges so flush siblings
    // (`0.375..1.625` beside `1.625..10.0`) meet with zero gap, while an out-of-flow (`cap_thin =
    // true`) bar over the same `0.375..1.625` span stays a crisp 1 px.
    let in_flow_a = snap([0.0, 0.375, 40.0, 1.625], [0.0; 4], [0.0; 2], None, |_, c| c).0;
    let in_flow_b = snap([0.0, 1.625, 40.0, 10.0], [0.0; 4], [0.0; 2], None, |_, c| c).0;
    assert_eq!(in_flow_a, [0.0, 0.0, 40.0, 2.0]);
    assert_eq!(in_flow_b, [0.0, 2.0, 40.0, 10.0]);
    assert_eq!(in_flow_a[3], in_flow_b[1], "in-flow thin sibling must not leave a 1 px gap");

    let pinned_bar =
        snap_with([0.0, 0.375, 40.0, 1.625], [0.0; 4], [0.0; 2], None, true, |_, c| c).0;
    assert_eq!(pinned_bar, [0.0, 0.0, 40.0, 1.0]);

    // Normal layout boxes (> 1.5 px) still share rounded edges without seams, and sub-0.5 px
    // boxes keep exact edges under both modes.
    let a = snap([0.0, 10.3, 50.0, 30.5], [0.0; 4], [0.0; 2], None, |_, c| c).0;
    let b = snap([0.0, 30.5, 50.0, 52.7], [0.0; 4], [0.0; 2], None, |_, c| c).0;
    assert_eq!(a[3], b[1]);
    let sub_in = snap([0.0, 4.6, 9.0, 4.9], [0.0; 4], [0.0; 2], None, |_, c| c).0;
    let sub_out = snap_with([0.0, 4.6, 9.0, 4.9], [0.0; 4], [0.0; 2], None, true, |_, c| c).0;
    assert_eq!((sub_in[1], sub_in[3]), (4.6, 4.9));
    assert_eq!((sub_out[1], sub_out[3]), (4.6, 4.9));

    // End-to-end Runtime check: in-flow flex siblings spanning `0.375..1.625` and `1.625..10.0` px
    // at 1.25x (`pt(0.3)`, `h(1.0)` + `h(6.7)`) tile with zero gap.
    fn in_flow_siblings_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .size(120.0, 40.0)
            .pt(0.3)
            .child(el().w(40.0).h(1.0).fill(Color::WHITE))
            .child(el().w(40.0).h(6.7).fill(Color::WHITE))
    }
    let mut in_flow_rt =
        Runtime::new((), in_flow_siblings_view, (120.0, 40.0), Env::new(true, 1.25));
    in_flow_rt.frame(0.0);
    let sib_rects = fills(&in_flow_rt);
    assert_eq!(sib_rects.len(), 2);
    assert_eq!(sib_rects[0], [0.0, 0.0, 50.0, 2.0]);
    assert_eq!(sib_rects[1], [0.0, 2.0, 50.0, 8.0]);
    assert_eq!(
        sib_rects[0][1] + sib_rects[0][3],
        sib_rects[1][1],
        "in-flow flex siblings must tile gaplessly: {sib_rects:?}"
    );

    // End-to-end Runtime check: pinned 1.0 pt underline (`El::pin(0, None, 0, 1).h(1.0)`, like
    // `help-underline`) stays 1 px at 1x/1.1x/1.25x/1.5x and 2 px at 2x across fractional offsets.
    fn pinned_underline_view(pad_top: &f32, _: &mut Cx<f32>) -> El {
        col().size(120.0, 140.0).pt(*pad_top).child(
            el().w(100.0).h(49.0).child(
                el().key("help-underline")
                    .pin(Some(0.0), None, Some(0.0), Some(1.0))
                    .h(1.0)
                    .fill(Color::WHITE),
            ),
        )
    }
    for (scale, want_h) in [(1.0f32, 1.0f32), (1.1, 1.0), (1.25, 1.0), (1.5, 1.0), (2.0, 2.0)] {
        for k in 0..32 {
            let pad_top = 60.0 + k as f32 / 32.0;
            let mut rt =
                Runtime::new(pad_top, pinned_underline_view, (120.0, 140.0), Env::new(true, scale));
            rt.frame(0.0);
            let rects = fills(&rt);
            assert_eq!(rects.len(), 1, "scale={scale} pad_top={pad_top}: expected 1 fill rect");
            assert_eq!(
                rects[0][1].fract(),
                0.0,
                "scale={scale} pad_top={pad_top}: y0 not whole: {:?}",
                rects[0]
            );
            assert_eq!(
                rects[0][3], want_h,
                "scale={scale} pad_top={pad_top}: pinned 1 pt underline thickness {} != {want_h}: {:?}",
                rects[0][3], rects[0]
            );
        }
    }

    // End-to-end Runtime sweep of an `absolute` 1.0 pt horizontal bar across fractional y offsets.
    fn bar_view(y: &f32, _: &mut Cx<f32>) -> El {
        el().size(120.0, 140.0)
            .child(el().size(100.0, 1.0).absolute(0.0, *y).fill(Color::WHITE))
    }
    for scale in [1.0f32, 1.1, 1.25, 1.5] {
        for k in 0..64 {
            let y = 108.0 + k as f32 / 32.0;
            let mut rt = Runtime::new(y, bar_view, (120.0, 140.0), Env::new(true, scale));
            rt.frame(0.0);
            let rects = fills(&rt);
            assert_eq!(rects.len(), 1, "scale={scale} y={y}: expected 1 fill rect");
            assert_eq!(rects[0][1].fract(), 0.0, "scale={scale} y={y}: y0 not whole: {:?}", rects[0]);
            assert_eq!(
                rects[0][3], 1.0,
                "scale={scale} y={y}: 1 pt horizontal bar doubled to {} px: {:?}",
                rects[0][3], rects[0]
            );
        }
    }
}

#[test]
fn sticky_top_header_underline_stays_identical_and_one_px_across_scroll_offsets() {
    fn view(_bump: &u32, _: &mut Cx<u32>) -> El {
        let header = el()
            .key("sticky-hdr")
            .w_full()
            .h(49.0)
            .sticky_top(0.0)
            .child(
                el().key("help-underline")
                    .pin(Some(0.0), None, Some(0.0), Some(1.0))
                    .h(1.0)
                    .fill(Color::WHITE),
            );
        let mut body = col().key("content").w_full().child(header);
        for i in 0..24 {
            body = body.child(el().key(format!("row-{i}")).w_full().h(24.0));
        }
        col().w_full().h_full().pt(60.99).child(
            col()
                .key("scroll")
                .w_full()
                .grow(1.0)
                .shrink()
                .scroll(ScrollSpec { stick_bottom: false })
                .child(body),
        )
    }

    for scale in [1.0f32, 1.1, 1.25, 1.5] {
        for with_phase in [false, true] {
            let mut rt = Runtime::new(0u32, view, (320.0, 300.0), Env::new(true, scale));
            rt.frame(0.0);
            if with_phase {
                let sc_id = rt.core().tree.nodes[node_idx(&rt, "scroll")].id;
                let prev_phase = rt
                    .core_mut()
                    .scroll
                    .scrolls
                    .get_mut(&sc_id)
                    .expect("scroll state")
                    .snap_phase
                    .step(SnapEvent::AnchorShift(0.37));
                assert_eq!(prev_phase, 0.0);
                rt.update(|s, tx| {
                    tx.instant();
                    *s += 1;
                });
                rt.frame(1.0 / 60.0);
                let sc_idx = node_idx(&rt, "scroll");
                let sc_cold = rt.core().paint.inh_cold_of(&rt.core().paint.inh_scratch[sc_idx]);
                assert!(
                    sc_cold.in_scroll && sc_cold.snap_phase != 0.0,
                    "scale={scale}: expected non-zero viewport snap_phase"
                );
            }

            let check_header_cleared = |rt: &Runtime<u32>, scroll_y: f32| {
                let hdr_idx = node_idx(rt, "sticky-hdr");
                let hdr_inh = rt.core().paint.inh_scratch[hdr_idx];
                let hdr_cold = rt.core().paint.inh_cold_of(&hdr_inh);
                assert!(
                    !hdr_cold.in_scroll
                        && hdr_cold.snap_phase == 0.0
                        && hdr_cold.snap_phase_exact == 0.0
                        && hdr_inh.rigid[1] == 0.0,
                    "scale={scale} with_phase={with_phase} scroll={scroll_y}: flush sticky header kept scroll snap (in_scroll={}, snap_phase={}, snap_phase_exact={}, rigid_y={})",
                    hdr_cold.in_scroll,
                    hdr_cold.snap_phase,
                    hdr_cold.snap_phase_exact,
                    hdr_inh.rigid[1]
                );
            };

            check_header_cleared(&rt, 0.0);
            let rects0 = fills(&rt);
            assert_eq!(rects0.len(), 1);
            let base = rects0[0];
            assert_eq!(base[1].fract(), 0.0, "scale={scale}: y0 not whole: {base:?}");
            assert_eq!(base[3], 1.0, "scale={scale}: underline not 1 px at scroll=0: {base:?}");

            for scroll_y in [0.5f32, 1.08, 40.0, 0.0] {
                rt.update(move |_, tx| tx.scroll_to_instant("scroll", 0.0, scroll_y));
                rt.frame(1.0 / 60.0);
                check_header_cleared(&rt, scroll_y);
                let rects = fills(&rt);
                assert_eq!(rects.len(), 1);
                let cur = rects[0];
                assert_eq!(
                    cur[1], base[1],
                    "scale={scale} with_phase={with_phase} scroll={scroll_y}: underline y0 shifted ({} -> {})",
                    base[1], cur[1]
                );
                assert_eq!(
                    cur[3], 1.0,
                    "scale={scale} with_phase={with_phase} scroll={scroll_y}: underline thickness changed to {} px: {cur:?}",
                    cur[3]
                );
            }
        }
    }
}

#[test]
fn non_flush_sticky_header_pins_monotonically_with_nonzero_snap_phase() {
    // Regression for header layout Y = 110.625, sticky edge = 10.375, and viewport snap_phase =
    // 0.375: scrolling 100.21875 -> 100.25 must stay monotonically at painted Y = round(10.375) =
    // 10 px instead of jumping backward 10 -> 11 px from `round(110.625) + round(-100.25)`.
    fn view(_bump: &u32, _: &mut Cx<u32>) -> El {
        let header = el()
            .key("sticky-hdr")
            .w_full()
            .h(40.0)
            .fill(Color::WHITE)
            .sticky_top(0.0);
        let mut body = col()
            .key("content")
            .w_full()
            .child(el().key("lead").w_full().h(100.25))
            .child(header);
        for i in 0..24 {
            body = body.child(el().key(format!("row-{i}")).w_full().h(24.0));
        }
        col().w_full().h_full().pt(10.375).child(
            col()
                .key("scroll")
                .w_full()
                .grow(1.0)
                .shrink()
                .scroll(ScrollSpec { stick_bottom: false })
                .child(body),
        )
    }

    let mut rt = Runtime::new(0u32, view, (320.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let sc_idx = node_idx(&rt, "scroll");
    let hdr_idx = node_idx(&rt, "sticky-hdr");
    assert_eq!(rt.core().node_target(sc_idx)[1], 10.375);
    assert_eq!(rt.core().node_target(hdr_idx)[1], 110.625);

    let sc_id = rt.core().tree.nodes[sc_idx].id;
    let prev_phase = rt
        .core_mut()
        .scroll
        .scrolls
        .get_mut(&sc_id)
        .expect("scroll state")
        .snap_phase
        .step(SnapEvent::AnchorShift(0.375));
    assert_eq!(prev_phase, 0.0);
    rt.update(|s, tx| {
        tx.instant();
        *s += 1;
    });
    rt.frame(1.0 / 60.0);

    let sc_idx = node_idx(&rt, "scroll");
    let sc_cold = rt.core().paint.inh_cold_of(&rt.core().paint.inh_scratch[sc_idx]);
    assert!(sc_cold.in_scroll);
    assert_eq!(sc_cold.snap_phase, 0.375);

    let mut prev_y = f32::INFINITY;
    for scroll_y in [
        98.0f32, 99.5, 100.0, 100.15625, 100.1875, 100.21875, 100.25, 100.28125, 100.5, 120.0,
    ] {
        rt.update(move |_, tx| tx.scroll_to_instant("scroll", 0.0, scroll_y));
        rt.frame(1.0 / 60.0);
        let hdr_idx = node_idx(&rt, "sticky-hdr");
        let hdr_inh = rt.core().paint.inh_scratch[hdr_idx];
        let hdr_cold = rt.core().paint.inh_cold_of(&hdr_inh);
        let rects = fills(&rt);
        assert_eq!(rects.len(), 1, "scroll={scroll_y}: expected 1 header rect");
        let y = rects[0][1];
        assert!(
            y <= prev_y,
            "scroll={scroll_y}: sticky header jumped backward ({prev_y} -> {y})"
        );
        if scroll_y < 100.25 {
            assert!(hdr_cold.in_scroll, "scroll={scroll_y}: unpinned header should keep in_scroll");
            if scroll_y == 100.21875 {
                assert_eq!(y, 10.0, "scroll=100.21875: expected painted y = 10 px before pinning");
            }
        } else {
            assert!(
                !hdr_cold.in_scroll && hdr_cold.snap_phase == 0.0 && hdr_inh.rigid[1] == 0.0,
                "scroll={scroll_y}: pinned header should rebase rigid_y and clear scroll snap (in_scroll={}, phase={}, rigid_y={})",
                hdr_cold.in_scroll,
                hdr_cold.snap_phase,
                hdr_inh.rigid[1]
            );
            assert_eq!(
                y, 10.0,
                "scroll={scroll_y}: pinned header must land at round(10.375) = 10 px, got {y}"
            );
        }
        prev_y = y;
    }
}

#[test]
fn non_flush_sticky_header_keeps_scroll_snap_until_reaching_edge() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let header = el()
            .key("sticky-hdr")
            .w_full()
            .h(40.0)
            .sticky_top(0.0)
            .child(
                el().key("help-underline")
                    .pin(Some(0.0), None, Some(0.0), Some(1.0))
                    .h(1.0)
                    .fill(Color::WHITE),
            );
        let mut body = col()
            .key("content")
            .w_full()
            .child(el().key("lead").w_full().h(100.0))
            .child(header);
        for i in 0..24 {
            body = body.child(el().key(format!("row-{i}")).w_full().h(24.0));
        }
        col().w_full().h_full().pt(40.0).child(
            col()
                .key("scroll")
                .w_full()
                .grow(1.0)
                .shrink()
                .scroll(ScrollSpec { stick_bottom: false })
                .child(body),
        )
    }

    let mut rt = Runtime::new((), view, (320.0, 300.0), Env::new(true, 1.1));
    rt.frame(0.0);
    // Still 100 pt below viewport top: scrolling with content keeps `in_scroll`.
    for scroll_y in [0.0f32, 10.0] {
        if scroll_y > 0.0 {
            rt.update(move |_, tx| tx.scroll_to_instant("scroll", 0.0, scroll_y));
            rt.frame(1.0 / 60.0);
        }
        let hdr_idx = node_idx(&rt, "sticky-hdr");
        let hdr_cold = rt.core().paint.inh_cold_of(&rt.core().paint.inh_scratch[hdr_idx]);
        assert!(hdr_cold.in_scroll, "scroll={scroll_y}: unpinned sticky header should keep in_scroll");
    }

    // Once flush at 100.0 and scrolled further past it, scroll snap stays cleared, rigid_y is
    // rebased to the viewport, and the underline stays pinned at identical y0 and 1 px thickness.
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 100.0));
    rt.frame(1.0 / 60.0);
    let stuck_base = fills(&rt)[0];
    assert_eq!(stuck_base[3], 1.0);
    for scroll_y in [100.0f32, 101.08, 140.0] {
        rt.update(move |_, tx| tx.scroll_to_instant("scroll", 0.0, scroll_y));
        rt.frame(1.0 / 60.0);
        let hdr_idx = node_idx(&rt, "sticky-hdr");
        let hdr_inh = rt.core().paint.inh_scratch[hdr_idx];
        let hdr_cold = rt.core().paint.inh_cold_of(&hdr_inh);
        assert!(
            !hdr_cold.in_scroll && hdr_inh.rigid[1] == 0.0,
            "scroll={scroll_y}: pinned sticky header should clear in_scroll and rebase rigid_y"
        );
        let cur = fills(&rt)[0];
        assert_eq!(cur[1], stuck_base[1], "scroll={scroll_y}: stuck underline y0 shifted");
        assert_eq!(cur[3], 1.0, "scroll={scroll_y}: stuck underline thickness changed");
    }
}

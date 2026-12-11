use super::snap;
use crate::render::KIND_RECT;
use crate::runtime::scroll::drawn::SnapEvent;
use crate::{Color, Cx, El, Env, Runtime, ScrollSpec, col, el};

fn fills<S: 'static>(rt: &Runtime<S>) -> Vec<[f32; 4]> {
    rt.core()
        .instances
        .iter()
        .filter(|i| i.params[1] == KIND_RECT && i.fill[3] > 0.0)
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
fn thin_horizontal_bar_stays_one_px_across_fractional_y_offsets() {
    // Direct `pixel_snap::snap` sweep: 1.0 pt (and 0.99 pt) thin bars stay 1 px thick across
    // fractional y offsets at 1.1x, 1.25x, and 1.5x instead of doubling to 2 px.
    for scale in [1.1f32, 1.25, 1.5] {
        for h_pt in [1.0f32, 0.99] {
            for k in 0..200 {
                let y = 10.0 + k as f32 * 0.013;
                let r = snap(
                    [0.0, y * scale, 100.0, (y + h_pt) * scale],
                    [0.0; 4],
                    [0.0; 2],
                    None,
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

    // Normal layout boxes (> 1.5 px) still share rounded edges without seams, and sub-0.5 px
    // boxes keep exact edges.
    let a = snap([0.0, 10.3, 50.0, 30.5], [0.0; 4], [0.0; 2], None, |_, c| c).0;
    let b = snap([0.0, 30.5, 50.0, 52.7], [0.0; 4], [0.0; 2], None, |_, c| c).0;
    assert_eq!(a[3], b[1]);
    let sub = snap([0.0, 4.6, 9.0, 4.9], [0.0; 4], [0.0; 2], None, |_, c| c).0;
    assert_eq!((sub[1], sub[3]), (4.6, 4.9));

    // End-to-end Runtime sweep of a 1.0 pt horizontal bar across fractional y offsets.
    fn bar_view(y: &f32, _: &mut Cx<f32>) -> El {
        el().size(120.0, 140.0)
            .child(el().size(100.0, 1.0).absolute(0.0, *y).fill(Color::WHITE))
    }
    for scale in [1.1f32, 1.25, 1.5] {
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
    fn view(bump: &u32, _: &mut Cx<u32>) -> El {
        let _ = *bump;
        let header = el()
            .key("sticky-hdr")
            .w_full()
            .h(49.0)
            .sticky_top(0.0)
            .child(
                el().key("help-underline")
                    .size(100.0, 1.0)
                    .absolute(16.0, 48.0)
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

    for scale in [1.1f32, 1.25, 1.5] {
        for with_phase in [false, true] {
            let mut rt = Runtime::new(0u32, view, (320.0, 300.0), Env::new(true, scale));
            rt.frame(0.0);
            if with_phase {
                let sc_id = rt.core().tree.nodes[node_idx(&rt, "scroll")].id;
                let _ = rt
                    .core_mut()
                    .scroll
                    .scrolls
                    .get_mut(&sc_id)
                    .expect("scroll state")
                    .snap_phase
                    .step(SnapEvent::AnchorShift(0.37));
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
                let hdr_cold = rt.core().paint.inh_cold_of(&rt.core().paint.inh_scratch[hdr_idx]);
                assert!(
                    !hdr_cold.in_scroll
                        && hdr_cold.snap_phase == 0.0
                        && hdr_cold.snap_phase_exact == 0.0,
                    "scale={scale} with_phase={with_phase} scroll={scroll_y}: flush sticky header kept scroll snap (in_scroll={}, snap_phase={}, snap_phase_exact={})",
                    hdr_cold.in_scroll,
                    hdr_cold.snap_phase,
                    hdr_cold.snap_phase_exact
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
fn non_flush_sticky_header_keeps_scroll_snap_until_reaching_edge() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let header = el()
            .key("sticky-hdr")
            .w_full()
            .h(40.0)
            .sticky_top(0.0)
            .child(
                el().key("help-underline")
                    .size(100.0, 1.0)
                    .absolute(16.0, 39.0)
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

    // Once flush at 100.0 and scrolled further past it, scroll snap stays cleared and underline
    // stays pinned at identical y0 and 1 px thickness.
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 100.0));
    rt.frame(1.0 / 60.0);
    let stuck_base = fills(&rt)[0];
    assert_eq!(stuck_base[3], 1.0);
    for scroll_y in [100.0f32, 101.08, 140.0] {
        rt.update(move |_, tx| tx.scroll_to_instant("scroll", 0.0, scroll_y));
        rt.frame(1.0 / 60.0);
        let hdr_idx = node_idx(&rt, "sticky-hdr");
        let hdr_cold = rt.core().paint.inh_cold_of(&rt.core().paint.inh_scratch[hdr_idx]);
        assert!(!hdr_cold.in_scroll, "scroll={scroll_y}: pinned sticky header should clear in_scroll");
        let cur = fills(&rt)[0];
        assert_eq!(cur[1], stuck_base[1], "scroll={scroll_y}: stuck underline y0 shifted");
        assert_eq!(cur[3], 1.0, "scroll={scroll_y}: stuck underline thickness changed");
    }
}
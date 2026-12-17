#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
use super::*;
use crate::{ScrollFade, col, el};

fn sticky_sections_view(_: &(), _: &mut Cx<()>) -> El {
    let hdr_a = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
    let row_a = Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 };
    let hdr_b = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };
    let row_b = Color { r: 1.0, g: 1.0, b: 0.0, a: 1.0 };
    let make_section = |sec_key: &str, hdr_key: &str, hdr_fill: Color, row_prefix: &str, row_fill: Color| {
        let mut sec = col()
            .key(sec_key)
            .w_full()
            .child(el().key(hdr_key).w_full().h(28.0).fill(hdr_fill).sticky_top(0.0));
        for i in 0..10 {
            sec = sec.child(el().key(format!("{row_prefix}-{i}")).w_full().h(28.0).fill(row_fill));
        }
        sec
    };
    col()
        .key("scroll")
        .size(200.0, 200.0)
        .scroll(ScrollSpec { stick_bottom: false })
        .scroll_fade(ScrollFade::strength(28.0).below_sticky().with_end(ScrollFade::strength(16.0)))
        .child(
            col()
                .key("list")
                .w_full()
                .child(make_section("sec-a", "hdr-a", hdr_a, "a", row_a))
                .child(make_section("sec-b", "hdr-b", hdr_b, "b", row_b)),
        )
}

#[test]
fn fade_below_header_keeps_clipping_rows_during_push_off_without_clipping_incoming_header() {
    for scale in [1.0_f32, 2.0] {
        let mut rt = Runtime::new((), sticky_sections_view, (200.0, 200.0), Env::new(true, scale));
        rt.frame(0.0);
        let el_rect = |rt: &Runtime<()>, key: &str| {
            rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap().rect
        };
        let is_red = |i: &Instance| i.fill[0] > 0.9 && i.fill[1] == 0.0 && i.fill[2] == 0.0;
        let is_green = |i: &Instance| i.fill[0] == 0.0 && i.fill[1] > 0.9 && i.fill[2] == 0.0;
        let is_blue = |i: &Instance| i.fill[0] == 0.0 && i.fill[1] == 0.0 && i.fill[2] > 0.9;

        // At rest: no sticky band active.
        assert!(rt.core().scroll.sticky_bands.is_empty());
        assert_eq!(el_rect(&rt, "hdr-a"), [0.0, 0.0, 200.0, 28.0]);

        // Scrolled into section A (11 * 28 = 308 pt tall): hdr-a pins at 0..28, green rows clip
        // at 28 * scale and carry a top fade ramp below the pinned header.
        rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 140.0));
        rt.frame(0.0);
        assert_eq!(el_rect(&rt, "hdr-a"), [0.0, 0.0, 200.0, 28.0]);
        let hdr_a_inst = rt.core().instances.iter().find(|i| is_red(i)).expect("hdr-a fill");
        assert_eq!(hdr_a_inst.clip[1], 0.0, "scale {scale}: pinned header keeps viewport top clip");
        assert_eq!(crate::render::unpack_fade(hdr_a_inst.fade).0[1], 0.0, "scale {scale}: pinned header is unfaded");
        let green_stuck: Vec<&Instance> = rt.core().instances.iter().filter(|i| is_green(i)).collect();
        assert!(!green_stuck.is_empty(), "scale {scale}: visible section-a rows exist");
        for g in &green_stuck {
            assert!((g.clip[1] - 28.0 * scale).abs() <= 0.5, "scale {scale}: row clipped at header bottom: {:?}", g.clip);
            assert!(crate::render::unpack_fade(g.fade).0[1] > 0.0, "scale {scale}: row fades below pinned header");
        }

        // Push-off handoff (`next_top - band < height`): sec-b starts at y = 308.0, so at
        // scroll y = 294.0, hdr-b sits at 14..42 and pushes hdr-a up to -14..14.
        for scroll_y in [284.0_f32, 294.0, 304.0] {
            let expected_bottom = 308.0 - scroll_y;
            rt.update(move |_, tx| tx.scroll_to_instant("scroll", 0.0, scroll_y));
            rt.frame(0.0);

            let ra = el_rect(&rt, "hdr-a");
            let rb = el_rect(&rt, "hdr-b");
            assert!((ra[1] - (expected_bottom - 28.0)).abs() < 0.5, "scale {scale} y={scroll_y}: hdr-a rect {ra:?}");
            assert!((rb[1] - expected_bottom).abs() < 0.5, "scale {scale} y={scroll_y}: hdr-b rect {rb:?}");

            // Section A's inherited paint state must clip at hdr-a's bottom with no fade ramp.
            let sec_a_idx = rt.core().tree.nodes.iter().position(|n| n.key.as_deref() == Some("sec-a")).unwrap();
            let sec_a_inh = rt.core().paint.inh_scratch[sec_a_idx];
            let sec_a_pclip = rt.core().paint.inh_paint_clip_of(&sec_a_inh);
            let sec_a_cold = rt.core().paint.inh_cold_of(&sec_a_inh);
            assert!(
                (sec_a_pclip[1] - expected_bottom * scale).abs() <= 0.5,
                "scale {scale} y={scroll_y}: sec-a paint_clip[1]={} expected {}",
                sec_a_pclip[1],
                expected_bottom * scale,
            );
            assert_eq!(sec_a_cold.paint_fade[1], 0.0, "scale {scale} y={scroll_y}: no fade ramp during push-off");

            // Every section-A row sits above hdr-a's bottom edge during push-off. A boundary
            // row inside the 2px cull margin may still emit, so assert exact integer-snapped
            // clipping with zero visible overlap below `expected_bottom * scale`.
            for g in rt.core().instances.iter().filter(|i| is_green(i)) {
                assert_eq!(
                    g.clip[1],
                    expected_bottom * scale,
                    "scale {scale} y={scroll_y}: section-a row clip must match pushed header bottom: rect={:?} clip={:?}",
                    g.rect,
                    g.clip,
                );
                assert!(
                    g.rect[1] + g.rect[3] <= g.clip[1],
                    "scale {scale} y={scroll_y}: section-a row bled behind pushed header bottom {}: rect={:?} clip={:?}",
                    expected_bottom * scale,
                    g.rect,
                    g.clip,
                );
            }

            // Both the pushed-off header (in [0, expected_bottom]) and the incoming header
            // (in [expected_bottom, expected_bottom + 28]) stay unclipped at viewport top 0
            // and exempt from the viewport's top fade.
            let hdr_a_inst = rt.core().instances.iter().find(|i| is_red(i)).expect("pushed hdr-a fill");
            assert_eq!(hdr_a_inst.clip[1], 0.0, "scale {scale} y={scroll_y}: pushed hdr-a keeps viewport clip");
            assert_eq!(crate::render::unpack_fade(hdr_a_inst.fade).0[1], 0.0);

            let hdr_b_inst = rt.core().instances.iter().find(|i| is_blue(i)).expect("incoming hdr-b fill");
            assert_eq!(hdr_b_inst.clip[1], 0.0, "scale {scale} y={scroll_y}: incoming hdr-b stays unclipped");
            assert_eq!(crate::render::unpack_fade(hdr_b_inst.fade).0[1], 0.0, "scale {scale} y={scroll_y}: incoming hdr-b stays unfaded");
            assert!((hdr_b_inst.rect[1] - expected_bottom * scale).abs() <= 0.5);
            assert!((hdr_b_inst.rect[3] - 28.0 * scale).abs() <= 0.5);
        }

        // Once section A is completely above the viewport, it drops out of `sticky_bands` and
        // section B takes over pinning at the top.
        rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 360.0));
        rt.frame(0.0);
        let sec_a_idx = rt.core().tree.nodes.iter().position(|n| n.key.as_deref() == Some("sec-a")).unwrap();
        let sec_b_idx = rt.core().tree.nodes.iter().position(|n| n.key.as_deref() == Some("sec-b")).unwrap();
        assert!(!rt.core().scroll.sticky_bands.iter().any(|b| b.parent == sec_a_idx), "offscreen sec-a leaves sticky_bands");
        assert!(rt.core().scroll.sticky_bands.iter().any(|b| b.parent == sec_b_idx), "pinned sec-b enters sticky_bands");
        assert_eq!(el_rect(&rt, "hdr-b"), [0.0, 0.0, 200.0, 28.0]);
    }
}

#[test]
fn fade_below_header_push_off_paint_keep_matches_full_paint() {
    let mut rt_copy = Runtime::new((), sticky_sections_view, (200.0, 200.0), Env::new(true, 1.0));
    let mut rt_fresh = Runtime::new((), sticky_sections_view, (200.0, 200.0), Env::new(true, 1.0));
    rt_copy.core_mut().paint.keep_mut().force_copy = true;
    rt_copy.frame(0.0);
    rt_fresh.core_mut().paint.keep_mut().off_once = true;
    rt_fresh.frame(0.0);

    for (step, sy) in [0.0_f32, 100.0, 276.0, 284.0, 294.0, 304.0, 308.0, 350.0, 294.0, 100.0]
        .into_iter()
        .enumerate()
    {
        rt_copy.update(move |_, tx| tx.scroll_to_instant("scroll", 0.0, sy));
        rt_fresh.update(move |_, tx| tx.scroll_to_instant("scroll", 0.0, sy));
        rt_copy.frame(1.0 / 60.0);
        rt_fresh.core_mut().paint.keep_mut().off_once = true;
        rt_fresh.frame(1.0 / 60.0);

        let a = bytemuck::cast_slice::<Instance, u8>(&rt_copy.core().instances);
        let b = bytemuck::cast_slice::<Instance, u8>(&rt_fresh.core().instances);
        assert_eq!(a, b, "step={step} sy={sy}: PaintKeep instances differ from full paint");
    }
}

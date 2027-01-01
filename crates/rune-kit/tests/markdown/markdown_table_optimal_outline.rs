//! Offscreen GPU regression test for #13982: with `TableShrink::Optimal`, the sticky first
//! column's opaque fill must not paint over the `table_frame` ring or `table_body` shadows.

#![cfg(not(target_arch = "wasm32"))]

use rune::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer};
use rune::runtime::ElementInfo;
use rune::{Color, Cx, El, Env, Runtime, Shadow, col};
use rune_kit::{Kit, Markdown, MarkdownStyle, TableShrink};

const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };

const WIDE_TABLE: &str = concat!(
    "| Zone | Component | Team | Ingress | Egress |\n",
    "|---|---|---|---|---|\n",
    "| ap-south-1 | auth-proxy | Identity | 123,456.78 MB | 234,567.89 MB |\n",
    "| eu-north-1 | index-node | Storage | 345,678.90 MB | 456,789.01 MB |\n",
);

fn table_view(style: &MarkdownStyle, _: &mut Cx<MarkdownStyle>) -> El {
    let md = Markdown::new(WIDE_TABLE).scroll_wide(true).render(style).key("md");
    col().w_full().h_full().fill(Color::WHITE).padding(20.0).child(col().w(420.0).child(md))
}

fn find_suffix<S>(rt: &Runtime<S>, suffix: &str) -> ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| !e.exiting && e.path.ends_with(suffix))
        .unwrap_or_else(|| panic!("missing element ending with {suffix:?}"))
}

fn table_rect<S>(rt: &Runtime<S>) -> [f32; 4] {
    rt.elements().into_iter().find(|e| !e.exiting && e.role == "table").expect("missing role=table").rect
}

#[test]
fn sticky_first_column_preserves_rendered_frame_and_card_outlines() {
    let Some(gpu) = Gpu::test_headless() else { return };
    const W: u32 = 920;
    const H: u32 = 440;
    const SCALE: f32 = 2.0;
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let target = Offscreen::new(&gpu.device, W, H);
    let mut draw = |style: MarkdownStyle, dark: bool, dx: f32| -> (Runtime<MarkdownStyle>, Vec<u8>) {
        let mut rt = Runtime::new(style.text_width(420.0), table_view, (460.0, 220.0), Env::new(dark, SCALE));
        rt.set_wheel_glide(false);
        rt.frame(0.0);
        if dx > 0.0 {
            let vp = find_suffix(&rt, "/scroll").rect;
            rt.wheel_xy(vp[0] + vp[2] * 0.5, vp[1] + vp[3] * 0.5, -dx, 0.0);
            rt.frame(1.0 / 60.0);
            rt.settle_all();
            rt.frame(1.0);
        }
        renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
        let px = target.read(&gpu.device);
        (rt, px)
    };
    let rgb = |px: &[u8], x: usize, y: usize| -> [u8; 3] {
        let off = (y * W as usize + x) * 4;
        [px[off], px[off + 1], px[off + 2]]
    };
    let close = |a: [u8; 3], b: [u8; 3], tol: u8| -> bool {
        (0..3).all(|c| a[c].abs_diff(b[c]) <= tol)
    };
    let px_i = |pt: f32| (pt * SCALE).round() as usize;

    // 1. `table_frame` keeps its 0.5 pt inset ring on the sticky edge at rest and when scrolled.
    for pad in [2.0, 0.0] {
        for dx in [0.0, 80.0] {
            let style = MarkdownStyle::neutral(false)
                .table_frame(Color::WHITE, RED, pad)
                .table_shrink(TableShrink::Optimal);
            let (rt, px) = draw(style, false, dx);
            let decor = table_rect(&rt);
            let th_c0 = find_suffix(&rt, "/th/c0").rect;
            let r0_c0 = find_suffix(&rt, "/r0/c0");
            if dx > 0.0 {
                assert!(r0_c0.stuck_xy[0] > 1.0, "pad={pad}: col 0 must be stuck");
            }
            let x_left = px_i(decor[0]);
            let y_th = px_i(th_c0[1] + th_c0[3] * 0.5);
            let y_r0 = px_i(r0_c0.rect[1] + r0_c0.rect[3] * 0.5);
            assert_eq!(rgb(&px, x_left, y_th), [255, 0, 0], "pad={pad} dx={dx}: header left ring");
            assert_eq!(rgb(&px, x_left, y_r0), [255, 0, 0], "pad={pad} dx={dx}: body left ring");
            if pad == 0.0 {
                let x_c0 = px_i(th_c0[0] + th_c0[2] * 0.5);
                assert_eq!(rgb(&px, x_c0, px_i(decor[1])), [255, 0, 0], "pad=0 dx={dx}: top ring");
                assert_eq!(rgb(&px, x_c0, px_i(decor[1] + decor[3]) - 1), [255, 0, 0], "pad=0 dx={dx}: bottom ring");
            }
        }
    }

    // 2. `table_card` keeps the outer line between header and body card above column 0 without
    //    darkening the body card's interior.
    for dark in [false, true] {
        let k = Kit::neutral(dark);
        let ref_style = MarkdownStyle::from_kit(&k).table_card(&k).table_shrink(TableShrink::WidestFirst);
        let (rt_ref, px_ref) = draw(ref_style, dark, 0.0);
        let tb_ref = find_suffix(&rt_ref, "/tb").rect;
        let ref_interior = rgb(&px_ref, px_i(tb_ref[0] + tb_ref[2] * 0.5), px_i(tb_ref[1]) + 6);

        for dx in [0.0, 80.0] {
            let style = MarkdownStyle::from_kit(&k).table_card(&k).table_shrink(TableShrink::Optimal);
            let (rt, px) = draw(style, dark, dx);
            let tb = find_suffix(&rt, "/tb").rect;
            let th_c0 = find_suffix(&rt, "/th/c0").rect;
            let x_c0 = px_i(th_c0[0] + th_c0[2] * 0.5);
            let x_mid = px_i(tb[0] + tb[2] * 0.65);
            let y_line = px_i(tb[1]) - 1;
            let c0_line = rgb(&px, x_c0, y_line);
            let mid_line = rgb(&px, x_mid, y_line);
            let head_bg = rgb(&px, x_c0, y_line - 6);
            assert!(
                close(c0_line, mid_line, 2),
                "dark={dark} dx={dx}: card top line above col 0 {c0_line:?} != col mid {mid_line:?}",
            );
            assert!(
                !close(c0_line, head_bg, 4),
                "dark={dark} dx={dx}: card top line {c0_line:?} must stand out from header bg {head_bg:?}",
            );
            let c0_in = rgb(&px, x_c0, px_i(tb[1]) + 6);
            let mid_in = rgb(&px, x_mid, px_i(tb[1]) + 6);
            assert!(
                close(c0_in, ref_interior, 2) && close(mid_in, ref_interior, 2),
                "dark={dark} dx={dx}: body interior darkened: c0={c0_in:?} mid={mid_in:?} ref={ref_interior:?}",
            );
        }
    }

    // 3. `table_body` with an inset shadow keeps its top, left, and bottom outline on column 0.
    let inset_ring = Shadow { spread: 0.5, color: RED, inset: true, ..Shadow::default() };
    for dx in [0.0, 80.0] {
        let style = MarkdownStyle::neutral(false)
            .table_frame(Color::WHITE, Color::TRANSPARENT, 2.0)
            .table_body(Color::WHITE, 4.0, &[inset_ring])
            .table_shrink(TableShrink::Optimal);
        let (rt, px) = draw(style, false, dx);
        let tb = find_suffix(&rt, "/tb").rect;
        let r0_c0 = find_suffix(&rt, "/r0/c0").rect;
        let r1_c0 = find_suffix(&rt, "/r1/c0").rect;
        let x_c0 = px_i(r0_c0[0] + r0_c0[2] * 0.5);
        let x_mid = px_i(tb[0] + tb[2] * 0.65);
        let y_top = px_i(tb[1]);
        let y_bot = px_i(tb[1] + tb[3]) - 1;
        let x_left = px_i(tb[0]);
        assert_eq!(rgb(&px, x_c0, y_top), [255, 0, 0], "dx={dx}: inset top above col 0");
        assert_eq!(rgb(&px, x_mid, y_top), [255, 0, 0], "dx={dx}: inset top above col mid");
        assert_eq!(rgb(&px, x_c0, y_bot), [255, 0, 0], "dx={dx}: inset bottom below col 0");
        assert_eq!(rgb(&px, x_mid, y_bot), [255, 0, 0], "dx={dx}: inset bottom below col mid");
        assert_eq!(rgb(&px, x_left, px_i(r0_c0[1] + r0_c0[3] * 0.5)), [255, 0, 0], "dx={dx}: inset left r0");
        assert_eq!(rgb(&px, x_left, px_i(r1_c0[1] + r1_c0[3] * 0.5)), [255, 0, 0], "dx={dx}: inset left r1");
    }
}

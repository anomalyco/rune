#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use crate::el::{El, ScrollSpec, col, el};
use crate::render::{Instance, NO_CLIP, STOP_FADE_BIAS, unpack_fade};
use crate::runtime::{Env, Runtime};
use crate::{Color, Cx, RendererKind, ScrollFade};

struct StackSample {
    alpha: f32,
    depth: usize,
    layer_clip: Option<[f32; 4]>,
    layer_widths: Option<[f32; 4]>,
}

fn eval_ramp(d: f32, fade: f32) -> f32 {
    if fade == 0.0 {
        return (d + 0.5).clamp(0.0, 1.0);
    }
    let x = (d / fade.abs()).clamp(0.0, 1.0);
    if fade < 0.0 { x } else { x * x * (3.0 - 2.0 * x) }
}

fn eval_clip_alpha_2d(px: f32, py: f32, clip: [f32; 4], packed: [u32; 4]) -> f32 {
    if !(clip[2] > clip[0] && clip[3] > clip[1]) {
        return 0.0;
    }
    let (widths, offsets) = unpack_fade(packed);
    let hard = [px - clip[0], py - clip[1], clip[2] - px, clip[3] - py];
    let mut alpha = 1.0_f32;
    for edge in 0..4 {
        let off_u = (packed[2] >> (edge * 8)) & 0x7f;
        let a = if off_u >= 127 {
            eval_ramp(hard[edge], 0.0)
        } else if off_u > 0 {
            let shifted = hard[edge] + offsets[edge] * widths[edge].abs();
            eval_ramp(hard[edge], 0.0).min(eval_ramp(shifted, widths[edge]))
        } else {
            eval_ramp(hard[edge], widths[edge])
        };
        alpha *= a;
    }
    alpha
}

fn eval_white_rect_stack(instances: &[Instance], px: f32, py: f32) -> StackSample {
    let mut stack: Vec<&Instance> = Vec::new();
    for inst in instances {
        if inst.kind() == Some(crate::render::Kind::Layer) {
            stack.push(inst);
        } else if inst.kind() == Some(crate::render::Kind::LayerEnd) {
            stack.pop();
        } else if inst.kind() == Some(crate::render::Kind::Rect) && inst.fill[3] > 0.99 {
            let mut alpha = eval_clip_alpha_2d(px, py, inst.clip, inst.fade);
            for layer in &stack {
                alpha *= eval_clip_alpha_2d(px, py, layer.clip, layer.fade);
            }
            return StackSample {
                alpha,
                depth: stack.len(),
                layer_clip: stack.last().map(|l| l.clip),
                layer_widths: stack.last().map(|l| unpack_fade(l.fade).0),
            };
        }
    }
    panic!("expected white KIND_RECT instance");
}

#[test]
fn mixed_left_edge_isolation_does_not_double_apply_coincident_same_curve_top_fade() {
    // Regression test for multi-edge isolation: when only the left edge has a mixed-curve
    // overlap (20 px linear outer left + 20 px smoothstep inner left, and reverse) while the
    // top edge shares a coincident same-curve 20 px fade, isolating the left edge onto a
    // `KIND_LAYER` must carry ONLY the conflicting left fade on the layer. Moving all four outer
    // fades onto the layer would apply the top fade twice (`0.15625^2 ~= 0.0244`) while
    // `d_out < 20.0` and jump back to `0.15625` once `d_out` crosses `19.99 -> 20.00 -> 20.01`.
    #[derive(Clone, Copy)]
    struct Case {
        outer_left_linear: bool,
        d_out: f32,
    }

    fn view(c: &Case, _: &mut Cx<Case>) -> El {
        let inner_base = el()
            .absolute(0.0, 0.0)
            .offset(c.d_out, 0.0)
            .size(140.0, 200.0)
            .child(el().w_full().h_full().fill(Color::WHITE));
        let inner = if c.outer_left_linear {
            inner_base.clip_fade(20.0, 20.0, 0.0, 0.0)
        } else {
            inner_base.clip_fade_linear(20.0, 20.0, 0.0, 0.0)
        };
        let outer_left = if c.outer_left_linear {
            el().size(200.0, 200.0).clip_fade_x_linear(20.0, 0.0).child(inner)
        } else {
            el().size(200.0, 200.0).clip_fade_x_edges(20.0, 0.0).child(inner)
        };
        let outer = el().pixel_snap(false).size(200.0, 200.0).child(outer_left);
        if c.outer_left_linear {
            outer.clip_fade(0.0, 20.0, 0.0, 0.0)
        } else {
            outer.clip_fade_linear(0.0, 20.0, 0.0, 0.0)
        }
    }

    const DOUT_SWEEP: [f32; 7] = [0.0, 5.0, 10.0, 19.99, 20.0, 20.01, 21.0];

    for outer_left_linear in [true, false] {
        let w_out_left = if outer_left_linear { -20.0_f32 } else { 20.0_f32 };
        let w_in_left = -w_out_left;
        let w_top = if outer_left_linear { 20.0_f32 } else { -20.0_f32 };
        let want_top_quarter = if outer_left_linear { 0.15625_f32 } else { 0.25_f32 };
        let want_top_subpx = eval_ramp(0.005, w_top);

        let mut top_at_1999 = 0.0_f32;
        let mut top_at_2000 = 0.0_f32;
        let mut top_at_2001 = 0.0_f32;

        for d_out in DOUT_SWEEP {
            let case = Case { outer_left_linear, d_out };
            let mut rt = Runtime::new(case, view, (200.0, 200.0), Env::new(true, 1.0));
            rt.frame(0.0);

            let want_depth = usize::from(d_out < 20.0);

            // 1. Coincident same-curve top fade at quarter depth (`py = 5.0`): must stay exact
            //    (`0.15625` smoothstep / `0.25` linear) with zero double-application (`0.0244`).
            let top = eval_white_rect_stack(&rt.instances, 100.0, 5.0);
            assert_eq!(
                top.depth, want_depth,
                "outer_left_linear={outer_left_linear} d_out={d_out}: expected layer depth {want_depth}, got {}",
                top.depth
            );
            if let (Some(layer_clip), Some(layer_widths)) = (top.layer_clip, top.layer_widths) {
                assert!(
                    (layer_widths[0] - w_out_left).abs() < 1e-3,
                    "d_out={d_out}: layer must isolate conflicting left fade {w_out_left}, got {layer_widths:?}"
                );
                assert_eq!(
                    &layer_widths[1..],
                    &[0.0; 3],
                    "d_out={d_out}: layer must zero non-conflicting edges, got {layer_widths:?}"
                );
                assert_eq!(
                    layer_clip[1], NO_CLIP[1],
                    "d_out={d_out}: non-conflicting top edge must not add a hard layer clip, got {layer_clip:?}"
                );
            }
            assert!(
                (top.alpha - want_top_quarter).abs() < 1e-4,
                "outer_left_linear={outer_left_linear} d_out={d_out}: top quarter alpha got {}, want {want_top_quarter}",
                top.alpha
            );
            if (d_out - 19.99).abs() < 1e-6 { top_at_1999 = top.alpha; }
            if (d_out - 20.0).abs() < 1e-6 { top_at_2000 = top.alpha; }
            if (d_out - 20.01).abs() < 1e-6 { top_at_2001 = top.alpha; }

            // 2. Sub-half-pixel top sample (`py = 0.005`): no hard-clip AA attenuation from layer.
            let subpx = eval_white_rect_stack(&rt.instances, 100.0, 0.005);
            assert!(
                (subpx.alpha - want_top_subpx).abs() < 1e-5,
                "outer_left_linear={outer_left_linear} d_out={d_out}: top subpx alpha got {}, want {want_top_subpx}",
                subpx.alpha
            );

            // 3. Mixed left edge quarter depth (`px = d_out + 5.0, py = 100.0`): continuous product.
            let left = eval_white_rect_stack(&rt.instances, d_out + 5.0, 100.0);
            let want_left = eval_ramp(d_out + 5.0, w_out_left) * eval_ramp(5.0, w_in_left);
            assert!(
                (left.alpha - want_left).abs() < 1e-3,
                "outer_left_linear={outer_left_linear} d_out={d_out}: left alpha got {}, want {want_left}",
                left.alpha
            );

            // 4. Top-left corner (`px = d_out + 5.0, py = 5.0`): both edges compose cleanly once.
            let corner = eval_white_rect_stack(&rt.instances, d_out + 5.0, 5.0);
            let want_corner = want_left * want_top_quarter;
            assert!(
                (corner.alpha - want_corner).abs() < 1e-3,
                "outer_left_linear={outer_left_linear} d_out={d_out}: corner alpha got {}, want {want_corner}",
                corner.alpha
            );
        }

        assert!(
            (top_at_2000 - top_at_1999).abs() < 1e-5 && (top_at_2001 - top_at_2000).abs() < 1e-5,
            "outer_left_linear={outer_left_linear}: top alpha jumped across left d_out=20 ({top_at_1999} -> {top_at_2000} -> {top_at_2001})"
        );
    }

    // Direct per-edge bitmask checks for `mixed_fade_overlap_mask`.
    let clip = [20.0, 20.0, 180.0, 180.0];
    assert_eq!(mixed_fade_overlap_mask([-20.0, 20.0, 0.0, 0.0], clip, clip, clip, [20.0, 20.0, 0.0, 0.0]), 0b0001);
    assert_eq!(mixed_fade_overlap_mask([20.0, -20.0, 20.0, -20.0], clip, clip, clip, [20.0, 20.0, -20.0, -20.0]), 0b0110);
    assert_eq!(mixed_fade_overlap_mask([STOP_FADE_BIAS + 20.0, 20.0, -20.0, 20.0], clip, clip, clip, [20.0, 20.0, 20.0, -20.0]), 0b1101);
    assert_eq!(mixed_fade_overlap_mask([-20.0; 4], [f32::NAN; 4], clip, clip, [20.0; 4]), 0);
}

#[test]
fn scroll_mixed_fade_overlap_mask_skips_co_located_edges_and_keeps_inset_edges() {
    let clip = [0.0, 0.0, 300.0, 250.0];
    let outer_lin = [0.0, 0.0, 0.0, -20.0];
    let inner_stops = [0.0, 0.0, 0.0, STOP_FADE_BIAS + 25.0];

    // Co-located outer linear + inner stop-curve bottom fade (`d_out == 0.0`): plain mask reports
    // edge 3, while `scroll_mixed_fade_overlap_mask` skips it so scrollports stay at `depth = 0`.
    assert_eq!(mixed_fade_overlap_mask(outer_lin, clip, clip, clip, inner_stops), 0b1000);
    assert_eq!(scroll_mixed_fade_overlap_mask(outer_lin, clip, clip, clip, inner_stops), 0);

    // Half-pixel rounding tolerance (`d_out = 0.25` and `0.5`) also stays co-located.
    assert_eq!(scroll_mixed_fade_overlap_mask(outer_lin, [0.0, 0.0, 300.0, 250.25], clip, clip, inner_stops), 0);
    assert_eq!(scroll_mixed_fade_overlap_mask(outer_lin, [0.0, 0.0, 300.0, 250.5], clip, clip, inner_stops), 0);

    // Partial inner scroll fade (`d_out == 0.0`, `d_in > 0.0`) still stays un-isolated so no layer
    // pops in while scrolling near the bottom edge.
    let partial_rect = [0.0, 0.0, 300.0, 290.0];
    let partial_own = [0.0, 0.0, 0.0, STOP_FADE_BIAS + 65.0];
    assert_eq!(scroll_mixed_fade_overlap_mask(outer_lin, clip, clip, partial_rect, partial_own), 0);

    // Inset outer fade (`d_out = 6.0 > 0.5`) still isolates the inset edge.
    let inset_origin = [0.0, 0.0, 300.0, 256.0];
    assert_eq!(scroll_mixed_fade_overlap_mask(outer_lin, inset_origin, clip, clip, inner_stops), 0b1000);

    // Mixed multi-edge: co-located bottom edge clears bit 3 while inset top edge keeps bit 1.
    let multi_outer = [0.0, -20.0, 0.0, -20.0];
    let multi_origin = [0.0, -6.0, 300.0, 250.0];
    let multi_inner = [0.0, 20.0, 0.0, STOP_FADE_BIAS + 25.0];
    assert_eq!(scroll_mixed_fade_overlap_mask(multi_outer, multi_origin, clip, clip, multi_inner), 0b0010);
}

#[test]
fn co_located_mixed_bottom_fade_on_scrollport_stays_unisolated_and_preserves_fade_clip() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false); // EG1-PR8: eval_white_rect_stack inspects raw Instance::fade instead of SpatialNode::fade
    use crate::render::cpu_boot::{CpuPainter, Scene, Target};

    #[derive(Clone, Copy)]
    struct Case {
        outer_edge: f32,
        pad: f32,
    }

    fn view(c: &Case, _: &mut Cx<Case>) -> El {
        let bottom = ScrollFade::strength(20.0).stops(&[(0.25, 0.16), (0.5, 0.5), (0.75, 0.84)]);
        let fade = ScrollFade::strength(16.0).linear().full_at(0.01).with_end(bottom);
        col()
            .key("outer-fade")
            .size(240.0, 200.0)
            .padding(c.pad)
            .clip_fade_linear(0.0, 0.0, 0.0, c.outer_edge)
            .child(
                col()
                    .key("scroll")
                    .w_full()
                    .h_full()
                    .scroll(ScrollSpec { stick_bottom: false })
                    .scroll_fade(fade)
                    .child(el().key("content").w_full().h(500.0).fill(Color::WHITE)),
            )
    }

    let scale = 1.25_f32;
    let (w, h) = (300_u32, 250_u32);

    for kind in [RendererKind::Cpu, RendererKind::Gpu] {
        for outer_edge in [16.0_f32, 58.0_f32] {
            for scroll_offset in [80.0_f64, 295.0_f64] {
                let mut rt = Runtime::new(
                    Case { outer_edge, pad: 0.0 },
                    view,
                    (240.0, 200.0),
                    Env::new(true, scale),
                );
                rt.set_renderer_kind(kind);
                rt.frame(0.0);

                let scroll_id = rt.tree.iter_nodes().find(|n| n.named("scroll")).unwrap().id;
                rt.scroll.scrolls.get_mut(&scroll_id).unwrap().offset = scroll_offset;
                rt.frame(1.0 / 60.0);

                // Co-located mixed bottom fade must keep the scrollport at `depth = 0` (zero KIND_LAYER).
                assert!(
                    rt.instances.iter().all(|i| i.kind() != Some(crate::render::Kind::Layer)),
                    "{kind:?} outer={outer_edge} off={scroll_offset}: co-located scroll fade must not isolate scrollport"
                );

                // Interior stays 100% opaque at `depth = 0`, while bottom fade strip ramps smoothly to 0.
                let interior = eval_white_rect_stack(&rt.instances, 150.0, 125.0);
                assert_eq!(interior.depth, 0);
                assert!((interior.alpha - 1.0).abs() < 1e-4, "interior alpha got {}", interior.alpha);

                let want_bottom_w = outer_edge.max(20.0) * scale;
                let mid = eval_white_rect_stack(&rt.instances, 150.0, 250.0 - 0.5 * want_bottom_w);
                assert_eq!(mid.depth, 0);
                assert!(
                    (mid.alpha - 0.5).abs() < 0.02,
                    "{kind:?} outer={outer_edge} off={scroll_offset}: midpoint alpha got {}",
                    mid.alpha
                );

                let bottom_edge = eval_white_rect_stack(&rt.instances, 150.0, 250.0);
                assert_eq!(bottom_edge.depth, 0);
                assert!(
                    bottom_edge.alpha < 0.01,
                    "{kind:?} outer={outer_edge} off={scroll_offset}: bottom edge alpha got {}",
                    bottom_edge.alpha
                );

                if kind.is_cpu() {
                    let mut painter = CpuPainter::new(1);
                    let mut buf = vec![0u8; (w * h * 4) as usize];
                    let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (w, h), [0.0; 4])
                        .fade_stops(rt.fade_stops()).spatial_nodes(rt.spatial_nodes());
                    assert_eq!(scene.needs_gpu(), None);
                    painter.paint(&scene, &mut Target::new(&mut buf, w, h)).expect("CPU co-located scroll fade");
                    let alpha_at = |x: u32, y: u32| buf[((y * w + x) * 4 + 3) as usize];
                    assert_eq!(alpha_at(150, 125), 255, "CPU interior pixel must stay opaque");
                    let mid_y = h - (want_bottom_w * 0.5) as u32;
                    let mid_a = alpha_at(150, mid_y);
                    assert!(
                        (80..=180).contains(&mid_a),
                        "outer={outer_edge} off={scroll_offset}: CPU bottom fade midpoint alpha {mid_a}"
                    );
                    let edge_a = alpha_at(150, h - 1);
                    assert!(
                        edge_a < 25,
                        "outer={outer_edge} off={scroll_offset}: CPU bottom edge pixel alpha {edge_a}"
                    );
                }
            }
        }
    }

    // An inset scroll viewport (`pad = 6 pt`, `d_out = 7.5 px > 0.5`) inside a mixed-curve outer
    // fade still isolates cleanly onto a `KIND_LAYER` (`depth = 1`).
    let mut rt_inset = Runtime::new(
        Case { outer_edge: 20.0, pad: 6.0 },
        view,
        (240.0, 200.0),
        Env::new(true, scale),
    );
    rt_inset.frame(0.0);
    let scroll_id = rt_inset.tree.iter_nodes().find(|n| n.named("scroll")).unwrap().id;
    rt_inset.scroll.scrolls.get_mut(&scroll_id).unwrap().offset = 80.0;
    rt_inset.frame(1.0 / 60.0);
    let sample = eval_white_rect_stack(&rt_inset.instances, 150.0, 125.0);
    assert_eq!(sample.depth, 1, "inset mixed-curve scroll viewport must still isolate onto KIND_LAYER");
}

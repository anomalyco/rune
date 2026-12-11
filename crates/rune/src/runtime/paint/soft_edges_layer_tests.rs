#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use crate::el::{El, el};
use crate::render::{Instance, KIND_LAYER, KIND_LAYER_END, KIND_RECT, NO_CLIP, STOP_FADE_BIAS, unpack_fade};
use crate::runtime::{Env, Runtime};
use crate::{Color, Cx};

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
        if inst.params[1] == KIND_LAYER {
            stack.push(inst);
        } else if inst.params[1] == KIND_LAYER_END {
            stack.pop();
        } else if inst.params[1] == KIND_RECT && inst.fill[3] > 0.99 {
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

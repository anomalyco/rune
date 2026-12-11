#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use crate::el::{El, GrowthSpec, ScrollSpec, col, el, row, text};
use crate::render::{KIND_GLYPH, NO_CLIP, STOP_FADE_BIAS, pack_fade, unpack_fade};
use crate::runtime::{Env, Runtime};
use crate::{Color, Cx, Spring};

#[test]
fn inherit_fade_handles_clip_relative_ramps_across_all_four_edges() {
    // 1. Active clip past the outer ramp (`d_out >= w`): inner partial `scroll_edge_fade`
    // (whose virtual `rect` sits well outside `clip`) takes over on all 4 edges.
    let mut width = [20.0, 20.0, 20.0, 20.0];
    let mut origin = [0.0, 0.0, 200.0, 200.0];
    let clip = [30.0, 30.0, 170.0, 170.0];
    let partial_rect = [-96.0, -96.0, 296.0, 296.0];
    let partial_own = [150.0, 150.0, 150.0, 150.0];
    inherit_fade(&mut width, &mut origin, clip, partial_rect, partial_own);
    assert_eq!(width, partial_own);
    assert_eq!(origin, partial_rect);

    // 2. Active clip inside the outer ramp (`d_out = 10 < w = 20`):
    // - An inner partial scroll fade that starts darker (`d_in / o = 10 / 40 <= 10 / 20`) and
    //   reaches full opacity deeper inward (`inset + o = 0 + 40 >= 20`) takes over.
    let mut width = [20.0, 20.0, 20.0, 20.0];
    let mut origin = [0.0, 0.0, 200.0, 200.0];
    let clip = [10.0, 10.0, 190.0, 190.0];
    let darker_rect = [0.0, 0.0, 200.0, 200.0];
    let darker_own = [40.0, 40.0, 40.0, 40.0];
    inherit_fade(&mut width, &mut origin, clip, darker_rect, darker_own);
    assert_eq!(width, darker_own);
    assert_eq!(origin, darker_rect);

    // - A partial scroll fade inside the outer ramp that starts brighter at `clip`
    //   (`d_in / o = 30 / 40 = 0.75 > d_out / w = 10 / 20 = 0.5`) is rejected.
    let mut width = [20.0, 20.0, 20.0, 20.0];
    let mut origin = [0.0, 0.0, 200.0, 200.0];
    let brighter_rect = [-20.0, -20.0, 220.0, 220.0];
    inherit_fade(&mut width, &mut origin, clip, brighter_rect, [40.0; 4]);
    assert_eq!(width, [20.0; 4]);
    assert_eq!(origin, [0.0, 0.0, 200.0, 200.0]);

    // 3. Overflowing inner box (`d_out == 0`, `d_in = 7`):
    // - When its remaining fade depth (`o - d_in = 25 - 7 = 18`) exceeds `w = 10`, preserve the
    //   outer zero-alpha boundary at `clip` (`origin == clip`) while carrying the deeper
    //   remaining extent continuously (`-18.0`) instead of snapping back to `w = 10`.
    let mut width = [10.0, 10.0, 10.0, 10.0];
    let mut origin = [20.0, 20.0, 180.0, 180.0];
    let clip = [20.0, 20.0, 180.0, 180.0];
    let overflow_rect = [13.0, 13.0, 187.0, 187.0];
    inherit_fade(&mut width, &mut origin, clip, overflow_rect, [-25.0; 4]);
    assert_eq!(width, [-18.0; 4]);
    assert_eq!(origin, clip);

    // - When its remaining fade depth (`o - d_in = 15 - 7 = 8`) does not exceed `w = 10`, keep
    //   the outer ramp unchanged on all 4 edges.
    let mut width = [10.0, 10.0, 10.0, 10.0];
    let mut origin = [20.0, 20.0, 180.0, 180.0];
    inherit_fade(&mut width, &mut origin, clip, overflow_rect, [-15.0; 4]);
    assert_eq!(width, [10.0; 4]);
    assert_eq!(origin, clip);

    // 4. With no outer fade (`w == 0`), any non-zero inner fade initializes from `NO_CLIP`.
    let mut width = [0.0; 4];
    let mut origin = NO_CLIP;
    inherit_fade(&mut width, &mut origin, clip, clip, [8.0, -8.0, 8.0, -8.0]);
    assert_eq!(width, [8.0, -8.0, 8.0, -8.0]);
    assert_eq!(origin, clip);
}

#[test]
fn nested_scroll_edge_fade_keeps_partial_ramp_while_inner_wheel_mask_is_rejected() {
    const SCALE: f32 = 2.0;
    const INNER_FADE: f32 = 24.0;

    // Part A: A nested `scroll_edge_fade` inside an outer faded container keeps its partial
    // scroll fade at `0 < hidden < 15 pt` instead of snapping off (both when inset clear of the
    // outer ramp and when overlapping it with a darker/deeper ramp).
    fn nested_view(pad: &f32, _: &mut Cx<f32>) -> El {
        let mut content = col().w(400.0);
        for i in 0..20 {
            let fill = if i == 0 { Color::WHITE } else { Color::WHITE.alpha(0.999) };
            content = content.child(el().key(format!("r{i}")).size(400.0, 20.0).fill(fill));
        }
        col()
            .size(240.0, 240.0)
            .padding(*pad)
            .clip_fade(12.0, 12.0, 12.0, 12.0)
            .child(
                col()
                    .key("inner-scroll")
                    .w_full()
                    .h_full()
                    .scroll(ScrollSpec { stick_bottom: false })
                    .scroll_xy()
                    .scroll_edge_fade(INNER_FADE)
                    .child(content),
            )
    }
    for pad in [20.0_f32, 6.0_f32] {
        let mut rt = Runtime::new(pad, nested_view, (240.0, 240.0), Env::new(true, SCALE));
        rt.frame(0.0);

        // Scroll by partial hidden extent (`hidden = 3.0 pt` for pad=20, `hidden = 9.0 pt` for pad=6).
        let hidden = if pad >= 12.0 { 3.0 } else { 9.0 };
        let scroll_id = rt.tree.nodes.iter().find(|n| n.named("inner-scroll")).unwrap().id;
        {
            let st = rt.scroll.scrolls.get_mut(&scroll_id).unwrap();
            st.offset = hidden;
            st.x.offset = hidden;
        }
        rt.frame(1.0 / 60.0);

        let tile = rt.instances.iter().find(|i| i.fill[3] > 0.99).expect("inner scroll tile");
        let (w, o) = unpack_fade(tile.fade);
        for (edge, name) in [(0, "left"), (1, "top")] {
            assert!(
                o[edge] > 0.05 && o[edge] < 0.95,
                "pad {pad} {name}: partial scroll_edge_fade must stay partial, got w={w:?} o={o:?}"
            );
            assert!(
                ((1.0 - o[edge]) * w[edge] - INNER_FADE * SCALE).abs() < 1.0,
                "pad {pad} {name}: inner scroll_edge_fade must reach full opacity {INNER_FADE} pt in, got w={w:?} o={o:?}"
            );
        }
        for (edge, name) in [(2, "right"), (3, "bottom")] {
            assert!(
                (w[edge] - INNER_FADE * SCALE).abs() < 0.5 && o[edge] < 0.02,
                "pad {pad} {name}: far scroll edge keeps full inner fade, got w={w:?} o={o:?}"
            );
        }
    }

    // Part B: Inside a growing `fold_feather(10.0)` row, a narrow inner digit-wheel linear mask
    // (`1.5 pt`) is rejected both while overflowing the row's bottom clip and while overlapping
    // the row's active bottom feather, then takes over once the growth feather settles.
    fn growing_view(mounted: &bool, _: &mut Cx<bool>) -> El {
        let font = crate::TextStyle::new(14.0, 500.0);
        let wheel = el()
            .key("wheel")
            .h(20.0)
            .clip_fade_linear(0.0, 1.5, 0.0, 1.5)
            .child(text("1").font(font).color(Color::WHITE));
        let cmd = row()
            .key("cmd")
            .w_full()
            .h(30.0)
            .pt(5.0)
            .fold_glide(Spring::new(0.26, 0.0))
            .fold_feather(10.0)
            .child(wheel);
        let stack = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .child(el().key("head").w_full().h(40.0))
            .children(mounted.then_some(cmd));
        col().size(200.0, 160.0).scroll(ScrollSpec { stick_bottom: true }).child(stack)
    }

    let mut rt = Runtime::new(false, growing_view, (200.0, 160.0), Env::new(true, SCALE));
    rt.frame(0.0);
    rt.update(|s, tx| {
        *s = true;
        tx.grow_visible_tail("rows");
    });

    let (mut saw_overflow, mut saw_feather_overlap) = (false, false);
    for _ in 0..30 {
        rt.frame(1.0 / 120.0);
        let h = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("cmd")).map(|e| e.rect[3]).unwrap_or(0.0);
        let glyphs: Vec<f32> = rt
            .instances
            .iter()
            .filter(|i| i.params[1] == KIND_GLYPH)
            .map(|i| unpack_fade(i.fade).0[3])
            .collect();
        if (12.0..24.5).contains(&h) && !glyphs.is_empty() {
            saw_overflow = true;
            assert!(
                glyphs.iter().all(|&w| w > 3.0 * SCALE),
                "h={h}: overflowing inner wheel must not clobber outer smoothstep feather, got {glyphs:?}"
            );
        }
        if (25.1..27.0).contains(&h) && !glyphs.is_empty() {
            saw_feather_overlap = true;
            assert!(
                glyphs.iter().all(|&w| w > 3.0 * SCALE),
                "h={h}: inner 1.5 pt wheel inside 10 pt feather must not clobber outer feather, got {glyphs:?}"
            );
        }
    }
    assert!(saw_overflow, "expected frames where wheel overflows growing row bottom");
    assert!(saw_feather_overlap, "expected frames where growing row feather overlaps wheel bottom");
}

fn eval_packed_edge_alpha(
    edge: usize,
    inward_px: f32,
    width: [f32; 4],
    origin: [f32; 4],
    clip: [f32; 4],
) -> f32 {
    let packed = pack_fade(width, origin, clip);
    let (widths, offsets) = unpack_fade(packed);
    let w = widths[edge];
    let off_u = (packed[2] >> (edge * 8)) & 0x7f;
    let ramp = |d: f32, fade: f32| -> f32 {
        if fade == 0.0 {
            return (d + 0.5).clamp(0.0, 1.0);
        }
        let x = (d / fade.abs()).clamp(0.0, 1.0);
        if fade < 0.0 { x } else { x * x * (3.0 - 2.0 * x) }
    };
    if off_u >= 127 {
        ramp(inward_px, 0.0)
    } else if off_u > 0 {
        ramp(inward_px, 0.0).min(ramp(inward_px + offsets[edge] * w.abs(), w))
    } else {
        ramp(inward_px, w)
    }
}

#[test]
fn inherit_fade_is_continuous_and_monotonic_across_half_pixel_crossing() {
    // Reproduces a wide soft-faded child (`70 pt = 105 px`) sliding past a narrower soft-clipped
    // ancestor (`12 pt = 18 px`) across all four edges: sweeping `d_in` through `-2.0..105.0`
    // (including `0.49 -> 0.50 -> 0.51` and the `o - w = 87.0` handoff) must stay monotonic with
    // zero discontinuity while preserving the outer zero-alpha boundary at `clip`.
    const OUTER_CLIP: [f32; 4] = [20.0, 20.0, 200.0, 200.0];
    const OUTER_W: [f32; 4] = [18.0; 4];
    const INNER_W: [f32; 4] = [105.0; 4];
    const SWEEP: [f32; 12] = [-2.0, -0.5, 0.0, 0.49, 0.50, 0.51, 2.0, 20.0, 86.5, 87.0, 87.5, 105.0];

    for edge in 0..4 {
        // 1. Intersected-clip walk (real paint traversal as child slides past ancestor edge).
        for sample_inward in [9.0_f32, 18.0, 40.0] {
            let mut prev = -1.0_f32;
            let (mut a_49, mut a_51, mut a_865, mut a_875) = (0.0, 0.0, 0.0, 0.0);
            for delta in SWEEP {
                let mut rect = OUTER_CLIP;
                rect[edge] = if edge < 2 { OUTER_CLIP[edge] - delta } else { OUTER_CLIP[edge] + delta };
                let mut clip = OUTER_CLIP;
                clip[edge] = if edge < 2 { OUTER_CLIP[edge].max(rect[edge]) } else { OUTER_CLIP[edge].min(rect[edge]) };
                let (mut width, mut origin) = (OUTER_W, OUTER_CLIP);
                inherit_fade(&mut width, &mut origin, clip, rect, INNER_W);

                let edge_alpha = eval_packed_edge_alpha(edge, 0.0, width, origin, clip);
                assert_eq!(edge_alpha, 0.0, "edge {edge} delta {delta}: outer zero-alpha boundary must hold");

                let s_clip = sample_inward - (-delta).max(0.0);
                let alpha = eval_packed_edge_alpha(edge, s_clip, width, origin, clip);
                assert!(
                    alpha + 1e-4 >= prev,
                    "edge {edge} s={sample_inward} delta={delta}: non-monotonic alpha {alpha} < {prev}"
                );
                prev = alpha;
                if (delta - 0.49).abs() < 1e-6 { a_49 = alpha; }
                if (delta - 0.51).abs() < 1e-6 { a_51 = alpha; }
                if (delta - 86.5).abs() < 1e-6 { a_865 = alpha; }
                if (delta - 87.5).abs() < 1e-6 { a_875 = alpha; }
            }
            assert!(
                (a_51 - a_49).abs() < 0.005,
                "edge {edge} s={sample_inward}: discontinuous jump across 0.5 px ({a_49} -> {a_51})"
            );
            assert!(
                (a_875 - a_865).abs() < 0.03,
                "edge {edge} s={sample_inward}: discontinuous jump across o-w handoff ({a_865} -> {a_875})"
            );
        }

        // 2. Direct fixed-clip sweep of `d_in` from `-2.0` through `0.49, 0.50, 0.51, 2.0, 20.0`.
        for sample_inward in [9.0_f32, 18.0, 40.0] {
            let mut prev = -1.0_f32;
            let (mut a_49, mut a_51) = (0.0, 0.0);
            for d_in in SWEEP {
                let mut rect = OUTER_CLIP;
                rect[edge] = if edge < 2 { OUTER_CLIP[edge] - d_in } else { OUTER_CLIP[edge] + d_in };
                let (mut width, mut origin) = (OUTER_W, OUTER_CLIP);
                inherit_fade(&mut width, &mut origin, OUTER_CLIP, rect, INNER_W);

                let alpha = eval_packed_edge_alpha(edge, sample_inward, width, origin, OUTER_CLIP);
                assert!(
                    alpha + 1e-4 >= prev,
                    "fixed-clip edge {edge} s={sample_inward} d_in={d_in}: non-monotonic {alpha} < {prev}"
                );
                prev = alpha;
                if (d_in - 0.49).abs() < 1e-6 { a_49 = alpha; }
                if (d_in - 0.51).abs() < 1e-6 { a_51 = alpha; }
            }
            assert!(
                (a_51 - a_49).abs() < 0.005,
                "fixed-clip edge {edge} s={sample_inward}: jump across 0.5 px ({a_49} -> {a_51})"
            );
        }
    }
}

#[test]
fn inherit_fade_is_continuous_across_partial_outer_ramp_and_preserves_tags() {
    // Partial outer ramp (`d_out = 10`, `w = 20`, so `u_out = 0.5` and `r_out = 10`) overlapped by
    // a wider inner ramp (`o = 40`): sweeping `d_in` across both the `u_in == u_out` (`d_in = 20`)
    // and `r_in == r_out` (`d_in = 30`) handoffs must stay monotonic and continuous.
    const ORIGIN: [f32; 4] = [0.0, 0.0, 200.0, 200.0];
    const CLIP: [f32; 4] = [10.0, 10.0, 190.0, 190.0];
    const SWEEP: [f32; 10] = [0.0, 10.0, 19.9, 20.0, 20.1, 25.0, 29.9, 30.0, 30.1, 35.0];

    for edge in 0..4 {
        for sample_inward in [0.5_f32, 5.0, 10.0, 20.0] {
            let mut prev = -1.0_f32;
            let (mut a_199, mut a_201, mut a_299, mut a_301) = (0.0, 0.0, 0.0, 0.0);
            for d_in in SWEEP {
                let mut rect = CLIP;
                rect[edge] = if edge < 2 { CLIP[edge] - d_in } else { CLIP[edge] + d_in };
                let (mut width, mut origin) = ([20.0; 4], ORIGIN);
                inherit_fade(&mut width, &mut origin, CLIP, rect, [40.0; 4]);
                let alpha = eval_packed_edge_alpha(edge, sample_inward, width, origin, CLIP);
                assert!(
                    alpha + 1e-4 >= prev,
                    "partial edge {edge} s={sample_inward} d_in={d_in}: non-monotonic {alpha} < {prev}"
                );
                prev = alpha;
                if (d_in - 19.9).abs() < 1e-6 { a_199 = alpha; }
                if (d_in - 20.1).abs() < 1e-6 { a_201 = alpha; }
                if (d_in - 29.9).abs() < 1e-6 { a_299 = alpha; }
                if (d_in - 30.1).abs() < 1e-6 { a_301 = alpha; }
            }
            assert!(
                (a_201 - a_199).abs() < 0.02,
                "partial edge {edge} s={sample_inward}: jump across u_in==u_out ({a_199} -> {a_201})"
            );
            assert!(
                (a_301 - a_299).abs() < 0.01,
                "partial edge {edge} s={sample_inward}: jump across r_in==r_out ({a_299} -> {a_301})"
            );
        }
    }

    // Explicit-stop (`STOP_FADE_BIAS`) and linear (`< 0`) tags survive continuous composition.
    let mut width = [18.0; 4];
    let mut origin = CLIP;
    let rect = [CLIP[0] - 5.0, CLIP[1] - 5.0, CLIP[2] + 5.0, CLIP[3] + 5.0];
    let own = [STOP_FADE_BIAS + 50.0, -50.0, STOP_FADE_BIAS + 50.0, 50.0];
    inherit_fade(&mut width, &mut origin, CLIP, rect, own);
    assert_eq!(width, [STOP_FADE_BIAS + 45.0, -45.0, STOP_FADE_BIAS + 45.0, 45.0]);
    assert_eq!(origin, CLIP);
}
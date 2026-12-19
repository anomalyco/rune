#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use crate::el::{El, GrowthSpec, ScrollSpec, col, el, row, text};
use crate::render::{Instance, NO_CLIP, STOP_FADE_BIAS, pack_fade, unpack_fade};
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
    //   outer zero-alpha boundary at `clip` (`origin == clip`) and outer curve tag (`+18.0`)
    //   while carrying the deeper remaining extent continuously instead of snapping back to `10`.
    let mut width = [10.0, 10.0, 10.0, 10.0];
    let mut origin = [20.0, 20.0, 180.0, 180.0];
    let clip = [20.0, 20.0, 180.0, 180.0];
    let overflow_rect = [13.0, 13.0, 187.0, 187.0];
    inherit_fade(&mut width, &mut origin, clip, overflow_rect, [-25.0; 4]);
    assert_eq!(width, [18.0; 4]);
    assert_eq!(origin, clip);

    // - Same-kind linear outer (`-10.0`) composed with overflowing linear inner (`-25.0`)
    //   preserves the linear tag (`-18.0`).
    let mut width = [-10.0; 4];
    let mut origin = clip;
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
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false); // EG1-PR8: asserts raw Instance::fade moved onto SpatialNode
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
        // Track enclosing `KIND_LAYER` smoothstep bottom fades: when the inner linear wheel fade
        // overlaps the outer smoothstep growth feather, mixed-curve isolation moves the outer
        // smoothstep feather onto an enclosing layer so both ramps compose without clobbering.
        let mut layer_bottoms = Vec::new();
        let mut glyphs = Vec::new();
        for inst in &rt.instances {
            if inst.kind() == Some(crate::render::Kind::Layer) {
                layer_bottoms.push(unpack_fade(inst.fade).0[3]);
            } else if inst.kind() == Some(crate::render::Kind::LayerEnd) {
                layer_bottoms.pop();
            } else if inst.kind() == Some(crate::render::Kind::Glyph) {
                let own_b = unpack_fade(inst.fade).0[3];
                let outer_smooth = layer_bottoms.iter().copied().fold(own_b, f32::max);
                glyphs.push(outer_smooth);
            }
        }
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

fn eval_ramp(d: f32, fade: f32) -> f32 {
    if fade == 0.0 {
        return (d + 0.5).clamp(0.0, 1.0);
    }
    let x = (d / fade.abs()).clamp(0.0, 1.0);
    if fade < 0.0 { x } else { x * x * (3.0 - 2.0 * x) }
}

fn eval_ramp_stops(d: f32, fade: f32, ts: [f32; 4], ys: [f32; 4]) -> f32 {
    if fade == 0.0 {
        return (d + 0.5).clamp(0.0, 1.0);
    }
    let w = fade.abs();
    if d >= w {
        return 1.0;
    }
    if d <= 0.0 {
        return 0.0;
    }
    let x = d / w;
    let (mut px, mut py) = (0.0_f32, 0.0_f32);
    for (nx, ny) in ts.into_iter().zip(ys) {
        if x <= nx {
            let span = nx - px;
            return if span > 1e-6 { py + (ny - py) * ((x - px) / span) } else { ny };
        }
        px = nx;
        py = ny;
    }
    1.0
}

/// Mirrors `clip.wgsl`'s `clip_alpha_stops` for a single edge (including `pack_fade` f16/7-bit
/// quantization and explicit piecewise-linear `STOP_FADE_BIAS` stops).
fn eval_packed_edge_alpha_stops(
    edge: usize,
    inward_px: f32,
    width: [f32; 4],
    origin: [f32; 4],
    clip: [f32; 4],
    stops: ([f32; 4], [f32; 4]),
) -> f32 {
    let packed = pack_fade(width, origin, clip);
    let (widths, offsets) = unpack_fade(packed);
    let w = widths[edge];
    let raw_off = (packed[2] >> (edge * 8)) & 0xff;
    let is_stops = (raw_off & 0x80) != 0;
    let off_u = raw_off & 0x7f;
    if off_u >= 127 {
        eval_ramp(inward_px, 0.0)
    } else if off_u > 0 {
        let shifted = inward_px + offsets[edge] * w.abs();
        let r = if is_stops {
            eval_ramp_stops(shifted, w, stops.0, stops.1)
        } else {
            eval_ramp(shifted, w)
        };
        eval_ramp(inward_px, 0.0).min(r)
    } else if is_stops {
        eval_ramp_stops(inward_px, w, stops.0, stops.1)
    } else {
        eval_ramp(inward_px, w)
    }
}

fn eval_packed_edge_alpha(
    edge: usize,
    inward_px: f32,
    width: [f32; 4],
    origin: [f32; 4],
    clip: [f32; 4],
) -> f32 {
    eval_packed_edge_alpha_stops(edge, inward_px, width, origin, clip, ([0.0, 0.0, 0.0, 1.0], [0.0, 0.0, 0.0, 1.0]))
}

/// Unquantized `clip_alpha_stops` curve for a single edge (without 7-bit offset / f16 rounding).
fn eval_exact_edge_alpha(
    edge: usize,
    inward_px: f32,
    width: [f32; 4],
    origin: [f32; 4],
    clip: [f32; 4],
) -> f32 {
    let w_in = width[edge];
    let raw_w = if w_in > STOP_FADE_BIAS { w_in - STOP_FADE_BIAS } else { w_in };
    let abs_w = raw_w.abs();
    let dist = if edge < 2 { clip[edge] - origin[edge] } else { origin[edge] - clip[edge] };
    let off = if abs_w > 0.0 { (dist / abs_w).clamp(0.0, 1.0) } else { 0.0 };
    if off >= 1.0 {
        eval_ramp(inward_px, 0.0)
    } else if off > 0.0 {
        eval_ramp(inward_px, 0.0).min(eval_ramp(inward_px + off * abs_w, raw_w))
    } else {
        eval_ramp(inward_px, raw_w)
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

    // Same-kind explicit-stop (`STOP_FADE_BIAS`), linear (`< 0`), and smoothstep tags survive
    // continuous composition.
    let mut width = [STOP_FADE_BIAS + 18.0, -18.0, STOP_FADE_BIAS + 18.0, 18.0];
    let mut origin = CLIP;
    let rect = [CLIP[0] - 5.0, CLIP[1] - 5.0, CLIP[2] + 5.0, CLIP[3] + 5.0];
    let own = [STOP_FADE_BIAS + 50.0, -50.0, STOP_FADE_BIAS + 50.0, 50.0];
    inherit_fade(&mut width, &mut origin, CLIP, rect, own);
    assert_eq!(width, [STOP_FADE_BIAS + 45.0, -45.0, STOP_FADE_BIAS + 45.0, 45.0]);
    assert_eq!(origin, CLIP);
}

#[test]
fn inherit_fade_is_continuous_for_narrower_inner_ramp() {
    // Narrower inner ramp (`o = 10`) inside a partial wider outer ramp (`w = 20, d_out = 10.5`,
    // so `r_out = 9.5, u_out = 0.525`): sweeping `d_in` across `r_in == r_out` (`0.49 -> 0.50 ->
    // 0.51`) and `u_in == u_out` (`5.24 -> 5.25 -> 5.26`) must remain continuous and monotonic
    // across all four edges for both smoothstep and linear ramps.
    const CLIP: [f32; 4] = [20.0, 20.0, 200.0, 200.0];
    const ORIGIN: [f32; 4] = [9.5, 9.5, 210.5, 210.5];
    const SWEEP: [f32; 14] = [
        -2.0, -0.5, 0.0, 0.49, 0.50, 0.51, 1.0, 2.0, 5.24, 5.25, 5.26, 8.0, 10.0, 12.0,
    ];

    for (w_out, w_in) in [(20.0_f32, 10.0_f32), (-20.0_f32, -10.0_f32)] {
        for edge in 0..4 {
            for sample_inward in [0.5_f32, 2.0, 5.0, 9.5] {
                let (mut prev_exact, mut prev_packed) = (-1.0_f32, -1.0_f32);
                let (mut a_49, mut a_51, mut a_524, mut a_526) = (0.0, 0.0, 0.0, 0.0);
                for d_in in SWEEP {
                    let mut rect = CLIP;
                    rect[edge] = if edge < 2 { CLIP[edge] - d_in } else { CLIP[edge] + d_in };
                    let (mut width, mut origin) = ([w_out; 4], ORIGIN);
                    inherit_fade(&mut width, &mut origin, CLIP, rect, [w_in; 4]);

                    let exact = eval_exact_edge_alpha(edge, sample_inward, width, origin, CLIP);
                    assert!(
                        exact + 1e-5 >= prev_exact,
                        "narrow exact ({w_out},{w_in}) e={edge} s={sample_inward} d_in={d_in}: {exact} < {prev_exact}"
                    );
                    prev_exact = exact;

                    let packed = eval_packed_edge_alpha(edge, sample_inward, width, origin, CLIP);
                    assert!(
                        packed + 0.008 >= prev_packed,
                        "narrow packed ({w_out},{w_in}) e={edge} s={sample_inward} d_in={d_in}: {packed} < {prev_packed}"
                    );
                    prev_packed = packed;
                    if (d_in - 0.49).abs() < 1e-6 { a_49 = packed; }
                    if (d_in - 0.51).abs() < 1e-6 { a_51 = packed; }
                    if (d_in - 5.24).abs() < 1e-6 { a_524 = packed; }
                    if (d_in - 5.26).abs() < 1e-6 { a_526 = packed; }
                }
                assert!(
                    (a_51 - a_49).abs() < 0.005,
                    "narrow ({w_out},{w_in}) e={edge} s={sample_inward}: jump across 0.5 px ({a_49} -> {a_51})"
                );
                assert!(
                    (a_526 - a_524).abs() < 0.005,
                    "narrow ({w_out},{w_in}) e={edge} s={sample_inward}: jump across u_in==u_out ({a_524} -> {a_526})"
                );
            }
        }
    }

    // Sweeping `d_out` past a fixed narrower inner ramp (`o = 10, d_in = 2`, so `u_in = 0.2,
    // r_in = 8`) across `u_out == u_in` (`d_out = 4`), `r_out == r_in` (`d_out = 12`), and
    // `d_out == w` (`20`) stays strictly monotonic and continuous.
    const DOUT_SWEEP: [f32; 11] = [0.0, 3.99, 4.0, 4.01, 8.0, 11.99, 12.0, 12.01, 19.99, 20.0, 20.01];
    for edge in 0..4 {
        let mut rect = CLIP;
        rect[edge] = if edge < 2 { CLIP[edge] - 2.0 } else { CLIP[edge] + 2.0 };
        for sample_inward in [0.5_f32, 4.0, 8.0, 15.0] {
            let mut prev = -1.0_f32;
            let (mut a_399, mut a_401, mut a_1199, mut a_1201) = (0.0, 0.0, 0.0, 0.0);
            for d_out in DOUT_SWEEP {
                let mut origin = CLIP;
                origin[edge] = if edge < 2 { CLIP[edge] - d_out } else { CLIP[edge] + d_out };
                let mut width = [20.0; 4];
                inherit_fade(&mut width, &mut origin, CLIP, rect, [10.0; 4]);
                let exact = eval_exact_edge_alpha(edge, sample_inward, width, origin, CLIP);
                assert!(
                    exact + 1e-5 >= prev,
                    "narrow d_out e={edge} s={sample_inward} d_out={d_out}: {exact} < {prev}"
                );
                prev = exact;
                if (d_out - 3.99).abs() < 1e-6 { a_399 = exact; }
                if (d_out - 4.01).abs() < 1e-6 { a_401 = exact; }
                if (d_out - 11.99).abs() < 1e-6 { a_1199 = exact; }
                if (d_out - 12.01).abs() < 1e-6 { a_1201 = exact; }
            }
            assert!((a_401 - a_399).abs() < 0.005, "d_out u handoff: {a_399} -> {a_401}");
            assert!((a_1201 - a_1199).abs() < 0.005, "d_out r handoff: {a_1199} -> {a_1201}");
        }
    }
}

#[test]
fn inherit_fade_is_continuous_for_mixed_linear_and_smoothstep_curves() {
    // Mixed linear (`< 0`) and smoothstep (`> 0`) ramps overlapping at `clip`: sweeping `d_in`
    // across `r_in == r_out` (`d_in = 10` for `w = 20, o = 30`) must not switch curve type mid-fade
    // (which previously jumped alpha `0.25 -> 0.15625` at quarter depth `s = 5.0`).
    const CLIP: [f32; 4] = [20.0, 20.0, 200.0, 200.0];
    const WIDE_SWEEP: [f32; 8] = [-2.0, 0.0, 5.0, 9.9, 10.0, 10.1, 20.0, 30.0];

    for (w_out, w_in) in [(20.0_f32, -30.0_f32), (-20.0_f32, 30.0_f32)] {
        for edge in 0..4 {
            for sample_inward in [0.5_f32, 5.0, 10.0, 15.0] {
                let (mut prev_exact, mut prev_packed) = (-1.0_f32, -1.0_f32);
                let (mut a_99, mut a_101) = (0.0, 0.0);
                for d_in in WIDE_SWEEP {
                    let mut rect = CLIP;
                    rect[edge] = if edge < 2 { CLIP[edge] - d_in } else { CLIP[edge] + d_in };
                    let (mut width, mut origin) = ([w_out; 4], CLIP);
                    inherit_fade(&mut width, &mut origin, CLIP, rect, [w_in; 4]);
                    assert_eq!(
                        width[edge] < 0.0,
                        w_out < 0.0,
                        "mixed wide ({w_out},{w_in}) e={edge} d_in={d_in}: curve tag must not switch mid-fade, got {}",
                        width[edge]
                    );
                    let exact = eval_exact_edge_alpha(edge, sample_inward, width, origin, CLIP);
                    assert!(
                        exact + 1e-5 >= prev_exact,
                        "mixed wide exact ({w_out},{w_in}) e={edge} s={sample_inward} d_in={d_in}: {exact} < {prev_exact}"
                    );
                    prev_exact = exact;

                    let packed = eval_packed_edge_alpha(edge, sample_inward, width, origin, CLIP);
                    assert!(
                        packed + 1e-4 >= prev_packed,
                        "mixed wide packed ({w_out},{w_in}) e={edge} s={sample_inward} d_in={d_in}: {packed} < {prev_packed}"
                    );
                    prev_packed = packed;
                    if (d_in - 9.9).abs() < 1e-6 { a_99 = packed; }
                    if (d_in - 10.1).abs() < 1e-6 { a_101 = packed; }
                }
                assert!(
                    (a_101 - a_99).abs() < 0.005,
                    "mixed wide ({w_out},{w_in}) e={edge} s={sample_inward}: curve-switch jump ({a_99} -> {a_101})"
                );
            }
        }
    }

    // Narrower-inner mixed curves (`w = 20, d_out = 10.5, o = 10`): no jump at `0.49 -> 0.51` or
    // `5.24 -> 5.26`, and outer curve tag stays steady throughout overlap.
    const ORIGIN: [f32; 4] = [9.5, 9.5, 210.5, 210.5];
    const NARROW_SWEEP: [f32; 11] = [-2.0, 0.0, 0.49, 0.50, 0.51, 2.0, 5.24, 5.25, 5.26, 8.0, 10.0];
    for (w_out, w_in) in [(20.0_f32, -10.0_f32), (-20.0_f32, 10.0_f32)] {
        for edge in 0..4 {
            for sample_inward in [0.5_f32, 2.0, 5.0, 9.5] {
                let (mut prev_exact, mut prev_packed) = (-1.0_f32, -1.0_f32);
                let (mut a_49, mut a_51, mut a_524, mut a_526) = (0.0, 0.0, 0.0, 0.0);
                for d_in in NARROW_SWEEP {
                    let mut rect = CLIP;
                    rect[edge] = if edge < 2 { CLIP[edge] - d_in } else { CLIP[edge] + d_in };
                    let (mut width, mut origin) = ([w_out; 4], ORIGIN);
                    inherit_fade(&mut width, &mut origin, CLIP, rect, [w_in; 4]);
                    assert_eq!(width[edge] < 0.0, w_out < 0.0);
                    let exact = eval_exact_edge_alpha(edge, sample_inward, width, origin, CLIP);
                    assert!(exact + 1e-5 >= prev_exact);
                    prev_exact = exact;

                    let packed = eval_packed_edge_alpha(edge, sample_inward, width, origin, CLIP);
                    assert!(packed + 0.008 >= prev_packed);
                    prev_packed = packed;
                    if (d_in - 0.49).abs() < 1e-6 { a_49 = packed; }
                    if (d_in - 0.51).abs() < 1e-6 { a_51 = packed; }
                    if (d_in - 5.24).abs() < 1e-6 { a_524 = packed; }
                    if (d_in - 5.26).abs() < 1e-6 { a_526 = packed; }
                }
                assert!((a_51 - a_49).abs() < 0.005, "mixed narrow 0.5 px: {a_49} -> {a_51}");
                assert!((a_526 - a_524).abs() < 0.005, "mixed narrow u handoff: {a_524} -> {a_526}");
            }
        }
    }

    // Explicit piecewise-linear `STOP_FADE_BIAS` ramp keeps its stop curve without switching tags
    // while overlapping a linear or smoothstep inner ramp, and yields to the inner tag once
    // `clip` clears the outer ramp (`d_out >= w`).
    let stops = ([0.25, 0.5, 0.75, 1.0], [0.16, 0.5, 0.84, 1.0]);
    let mut width = [STOP_FADE_BIAS + 20.0; 4];
    let mut origin = CLIP;
    let rect = [CLIP[0] - 5.0, CLIP[1] - 5.0, CLIP[2] + 5.0, CLIP[3] + 5.0];
    inherit_fade(&mut width, &mut origin, CLIP, rect, [-30.0; 4]);
    assert_eq!(width, [STOP_FADE_BIAS + 25.0; 4]);
    let quarter = eval_packed_edge_alpha_stops(0, 6.25, width, origin, CLIP, stops);
    assert!((quarter - 0.16).abs() < 1e-4, "expected explicit stop alpha 0.16 at quarter depth, got {quarter}");

    let past_clip = [45.0, 45.0, 175.0, 175.0];
    let mut width = [STOP_FADE_BIAS + 20.0; 4];
    let mut origin = CLIP;
    inherit_fade(&mut width, &mut origin, past_clip, past_clip, [-30.0; 4]);
    assert_eq!(width, [-30.0; 4]);
    assert_eq!(origin, past_clip);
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

fn eval_white_rect_stack_alpha(instances: &[Instance], px: f32, py: f32) -> (f32, usize, [f32; 4]) {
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
            return (alpha, stack.len(), inst.clip);
        }
    }
    panic!("expected white KIND_RECT instance");
}

#[test]
fn mixed_curve_overlap_isolates_layer_and_stays_continuous_across_d_out_boundary() {
    // Sweeping a 20 px smoothstep inner fade across a 20 px linear outer fade (and vice versa)
    // from `d_out = 0.0` through `19.99 -> 20.00 -> 20.01..21.0` must isolate the outer fade onto
    // an enclosing `KIND_LAYER` while `d_out < 20.0` so both curves evaluate independently as
    // `alpha_outer(x) * alpha_inner(x)` with zero jump at `d_out == 20.0`, then drop back to
    // zero layers once `d_out >= 20.0`. Same-curve overlaps must remain zero-layer throughout.
    #[derive(Clone, Copy)]
    struct Case {
        outer_linear: bool,
        inner_linear: bool,
        edge: usize,
        d_out: f32,
    }

    fn view(c: &Case, _: &mut Cx<Case>) -> El {
        let mut inner = match c.edge {
            0 => el().absolute(0.0, 30.0).offset(c.d_out, 0.0),
            1 => el().absolute(30.0, 0.0).offset(0.0, c.d_out),
            2 => el().absolute(60.0, 30.0).offset(-c.d_out, 0.0),
            _ => el().absolute(30.0, 60.0).offset(0.0, -c.d_out),
        }
        .size(140.0, 140.0)
        .child(el().w_full().h_full().fill(Color::WHITE));
        inner = if c.inner_linear {
            inner.clip_fade_linear(20.0, 20.0, 20.0, 20.0)
        } else {
            inner.clip_fade(20.0, 20.0, 20.0, 20.0)
        };
        let outer = el().pixel_snap(false).size(200.0, 200.0).child(inner);
        if c.outer_linear {
            outer.clip_fade_linear(20.0, 20.0, 20.0, 20.0)
        } else {
            outer.clip_fade(20.0, 20.0, 20.0, 20.0)
        }
    }

    const DOUT_SWEEP: [f32; 11] = [0.0, 0.5, 5.0, 10.0, 15.0, 19.5, 19.99, 20.0, 20.01, 20.5, 21.0];
    const SAMPLES: [f32; 7] = [0.005, 0.5, 2.0, 5.0, 10.0, 15.0, 19.5];

    for (outer_linear, inner_linear) in [(true, false), (false, true)] {
        let w_out = if outer_linear { -20.0_f32 } else { 20.0_f32 };
        let w_in = if inner_linear { -20.0_f32 } else { 20.0_f32 };
        for edge in 0..4 {
            let mut prev = [-1.0_f32; SAMPLES.len()];
            let mut at_1999 = [0.0_f32; SAMPLES.len()];
            let mut at_2000 = [0.0_f32; SAMPLES.len()];
            let mut at_2001 = [0.0_f32; SAMPLES.len()];

            for d_out in DOUT_SWEEP {
                let case = Case { outer_linear, inner_linear, edge, d_out };
                let mut rt = Runtime::new(case, view, (200.0, 200.0), Env::new(true, 1.0));
                rt.frame(0.0);

                for (si, &s_in) in SAMPLES.iter().enumerate() {
                    let (px, py) = match edge {
                        0 => (d_out + s_in, 100.0),
                        1 => (100.0, d_out + s_in),
                        2 => (200.0 - d_out - s_in, 100.0),
                        _ => (100.0, 200.0 - d_out - s_in),
                    };
                    let (got, depth, inner_clip) = eval_white_rect_stack_alpha(&rt.instances, px, py);
                    let want_edge = if edge < 2 { d_out } else { 200.0 - d_out };
                    assert!(
                        (inner_clip[edge] - want_edge).abs() < 1e-3,
                        "edge {edge} d_out={d_out}: fractional inner clip must not snap, got {inner_clip:?}"
                    );
                    let want_depth = usize::from(d_out < 20.0);
                    assert_eq!(
                        depth, want_depth,
                        "({outer_linear},{inner_linear}) edge {edge} d_out={d_out}: expected layer depth {want_depth}, got {depth}"
                    );
                    let want = eval_ramp(d_out + s_in, w_out) * eval_ramp(s_in, w_in);
                    assert!(
                        (got - want).abs() < 1e-3,
                        "({outer_linear},{inner_linear}) edge {edge} d_out={d_out} s={s_in}: got {got}, want {want}"
                    );
                    assert!(
                        got + 1e-4 >= prev[si],
                        "({outer_linear},{inner_linear}) edge {edge} d_out={d_out} s={s_in}: non-monotonic {got} < {}",
                        prev[si]
                    );
                    prev[si] = got;
                    if (d_out - 19.99).abs() < 1e-6 { at_1999[si] = got; }
                    if (d_out - 20.0).abs() < 1e-6 { at_2000[si] = got; }
                    if (d_out - 20.01).abs() < 1e-6 { at_2001[si] = got; }
                }
            }

            for (si, &s_in) in SAMPLES.iter().enumerate() {
                assert!(
                    (at_2000[si] - at_1999[si]).abs() < 1e-4 && (at_2001[si] - at_2000[si]).abs() < 1e-4,
                    "({outer_linear},{inner_linear}) edge {edge} s={s_in}: jump across d_out=20 ({} -> {} -> {})",
                    at_1999[si], at_2000[si], at_2001[si]
                );
            }
            // Specifically verify the 5 px quarter-depth point stays at the inner curve's exact value
            // (`0.15625` for smoothstep inner, `0.25` for linear inner) across `19.99 -> 20.00`.
            let want_quarter = if inner_linear { 0.25_f32 } else { 0.15625_f32 };
            assert!(
                (at_1999[3] - want_quarter).abs() < 1e-4 && (at_2000[3] - want_quarter).abs() < 1e-4,
                "({outer_linear},{inner_linear}) edge {edge}: s=5 quarter-depth mismatch ({} -> {}, want {want_quarter})",
                at_1999[3], at_2000[3]
            );
        }
    }

    // Same-curve overlaps stay fast and zero-layer throughout.
    for (outer_linear, inner_linear) in [(true, true), (false, false)] {
        for d_out in [0.0_f32, 10.0, 19.99, 20.0] {
            let case = Case { outer_linear, inner_linear, edge: 0, d_out };
            let mut rt = Runtime::new(case, view, (200.0, 200.0), Env::new(true, 1.0));
            rt.frame(0.0);
            let (_, depth, _) = eval_white_rect_stack_alpha(&rt.instances, d_out + 5.0, 100.0);
            assert_eq!(depth, 0, "same-curve ({outer_linear},{inner_linear}) d_out={d_out} must stay zero-layer");
        }
    }

    // Direct predicate checks for explicit-stop, boundary, and non-finite inputs.
    let clip = [20.0, 20.0, 180.0, 180.0];
    assert!(mixed_fade_overlap([STOP_FADE_BIAS + 20.0; 4], clip, clip, clip, [-20.0; 4]));
    assert!(mixed_fade_overlap([STOP_FADE_BIAS + 20.0; 4], clip, clip, clip, [20.0; 4]));
    assert!(!mixed_fade_overlap([STOP_FADE_BIAS + 20.0; 4], clip, clip, clip, [STOP_FADE_BIAS + 10.0; 4]));
    assert!(!mixed_fade_overlap([-20.0; 4], [0.0, 0.0, 200.0, 200.0], clip, clip, [20.0; 4]));
    assert!(!mixed_fade_overlap([-20.0; 4], clip, clip, [0.0, 0.0, 200.0, 200.0], [20.0; 4]));
    assert!(!mixed_fade_overlap([f32::NAN; 4], clip, clip, clip, [20.0; 4]));
}

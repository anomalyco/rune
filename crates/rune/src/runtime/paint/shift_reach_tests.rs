#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use super::*;

fn quad(kind: f32, p0: f32, p2: f32) -> Instance {
    Instance { rect: [100.0, 100.0, 40.0, 20.0], params: [p0, kind, p2, 0.0], clip: [0.0, 0.0, 400.0, 600.0], ..bytemuck::Zeroable::zeroed() }
}

/// dev's per-instance pad in `note_painted`, transcribed.
fn dev_reach(q: &Instance) -> [f32; 4] {
    let pad = if q.kind() == Some(crate::render::Kind::Shadow) { q.params[2] * 3.0 + 2.0 } else { 2.0 };
    [q.rect[0] - pad, q.rect[1] - pad, q.rect[0] + q.rect[2] + pad, q.rect[1] + q.rect[3] + pad]
}

#[test]
fn reach_covers_softness_bleed_and_turned_glyphs_and_never_shrinks() {
    use crate::render::{KIND_EFFECT, KIND_GLYPH, KIND_IMAGE, KIND_RECT, KIND_SEGMENT, KIND_SHADOW};
    for q in [quad(KIND_RECT, 0.0, 0.0), quad(KIND_RECT, 1.0, 0.5), quad(KIND_SHADOW, 0.0, 6.0), quad(KIND_GLYPH, 0.0, 0.0),
        quad(KIND_SEGMENT, 1.5, 1.0), quad(KIND_IMAGE, 0.0, 1.0)] {
        assert_eq!(reach(&q), dev_reach(&q), "{:?}", q.params);
    }
    // A soft edge of 10 px reaches 1 + 2 * 10 past the rect, where dev stopped at 2.
    let soft = quad(KIND_RECT, 0.0, 10.0);
    assert_eq!(reach(&soft), [79.0, 79.0, 161.0, 141.0]);
    // An effect slot's bleed.
    let effect = quad(KIND_EFFECT, 0.0, 24.0);
    assert_eq!(reach(&effect), [75.0, 75.0, 165.0, 145.0]);
    // A glyph turned a quarter turn about its centre stands 40 tall.
    let turned = quad(KIND_GLYPH, std::f32::consts::FRAC_PI_2, 0.0);
    let r = reach(&turned);
    assert!(r[1] <= 90.0 + 1e-3 && r[3] >= 130.0 - 1e-3, "{r:?}");
    assert!(dev_reach(&turned)[1] > 90.0);
}

#[test]
fn a_shifted_copy_moves_every_point_and_only_inner_clips() {
    use crate::render::{KIND_GLYPH, KIND_IMAGE, KIND_RECT, KIND_SEGMENT};
    let plan = |flags: u16| ShiftPlan {
        mode: ShiftMode::Visible, ddx: 0.0, ddy: -24.0, ddy64: -24.0, ddx_px: 0.0, ddy_px: -24.0, shift_x: 0.0, shift_y: -24.0,
        old_dy: 0.0, new_dy: -24.0, old_rigid_y: 0.0, new_rigid_y: -24.0,
        old_scroll_dy_err: 0.0, new_scroll_dy_err: 0.0, old_scroll_rigid_err: 0.0, new_scroll_rigid_err: 0.0,
        has_scroll_err: false, recompute_drawn_y: false,
        old_outer_clip: [0.0, 0.0, 400.0, 600.0], old_outer_paint_clip: [0.0, 0.0, 400.0, 600.0],
        outer_clip: [0.0, 0.0, 400.0, 600.0], outer_paint_clip: [0.0, 0.0, 400.0, 600.0], clip_changed: false, outer_group_rect: [0.0; 4],
        group_rect_moved: false, outer_fade_origin: crate::render::NO_CLIP, outer_paint_fade_origin: crate::render::NO_CLIP, fade_origin_changed: false,
        inh_base: 0, inh_full: 0, flags, contain: 0, contain_x_shifted: false,
        outer_snap_steady_x: 0.0, outer_snap_contain_x: 0.0, snap_layer: 0, edge_clipped: false,
        origin_rebase_y: 0.0, snap_shift_int_delta: 0, outer_growth_bottom: None, growth_bottom_changed: false, growth_bottom_base_xor: 0,
    };
    let shifted = |q: Instance, flags: u16| { let mut q = q; layers::shift_instance_at_depth(&mut q, &plan(flags), &mut 0); q };
    let wrapped = Instance { border: [12.0, 34.0, 50.0, 60.0], params: [0.0, KIND_IMAGE, 1.0, 3.0], ..quad(KIND_IMAGE, 0.0, 1.0) };
    assert_eq!(shifted(wrapped, 0).border, [12.0, 10.0, 50.0, 60.0], "a wrapped image's placement moves with it");
    let outline = Instance { radii: [101.5, 116.0, 0.75, 1.5], ..quad(KIND_GLYPH, 0.0, 0.0) };
    assert_eq!(shifted(outline, 0).radii, [101.5, 92.0, 0.75, 1.5], "an outline glyph's pen moves with it");
    let segment = Instance { radii: [100.0, 104.0, 140.0, 118.0], ..quad(KIND_SEGMENT, 1.5, 1.0) };
    assert_eq!(shifted(segment, 0).radii, [100.0, 80.0, 140.0, 94.0]);
    // Must not change: the rect moves, the outer clip stays, an inner clip edge moves.
    let rect = quad(KIND_RECT, 0.0, 0.0);
    let moved = shifted(rect, 0);
    assert_eq!((moved.rect, moved.clip), ([100.0, 76.0, 40.0, 20.0], rect.clip));
    let inner = Instance { clip: [0.0, 50.0, 400.0, 600.0], ..rect };
    assert_eq!(shifted(inner, INNER_CLIP).clip, [0.0, 26.0, 400.0, 600.0]);
    assert_eq!(shifted(inner, 0).clip, inner.clip);
}

#[test]
fn near_rect_ulp_accepts_rounding_and_rejects_real_shifts() {
    let step_up = |mut v: f32, n: usize| {
        for _ in 0..n {
            v = v.next_up();
        }
        v
    };
    let step_down = |mut v: f32, n: usize| {
        for _ in 0..n {
            v = v.next_down();
        }
        v
    };

    // Power-of-two scales remain strictly exact (with -0.0 == 0.0).
    assert!(near_rect([-0.0, 1024.0, 0.0, -10_000.0], [0.0, 1024.0, -0.0, -10_000.0], [0.0; 4], true));
    for base in [1.0f32, 1024.0, 10_000.0, 1_000_000.0] {
        assert!(!near_rect([0.0, base, 100.0, base], [0.0, base.next_up(), 100.0, base], [0.0; 4], true));
    }

    // Near origin: keeps the 1e-4 pt floor and rejects small subpixel shifts.
    for base in [0.0f32, 10.0, 100.0, 250.0] {
        assert!(near_rect([base; 4], [base + 9e-5; 4], [base; 4], false), "base={base}");
        for shift in [2e-4f32, 1e-3, 0.01, 1.0 / 64.0] {
            assert!(
                !near_rect([0.0, base, 10.0, base + 20.0], [0.0, base + shift, 10.0, base + 20.0], [0.0; 4], false),
                "base={base} shift={shift}"
            );
        }
    }

    // Mid and large coordinates (positive and negative): 1..=4 ULPs pass, 5 ULPs fail.
    for base in [1024.0f32, 1400.0, 2048.0, 4096.0, 8192.0, 10_000.0, 16_384.0, 50_000.0, 100_000.0, 500_000.0, 1_000_000.0] {
        for u in 1..=4 {
            let up = step_up(base, u);
            assert!(near_rect([0.0, base, 400.0, base], [0.0, up, 400.0, base], [0.0; 4], false), "base={base} +{u} ulp");
            let dn = step_down(-base, u);
            assert!(near_rect([0.0, -base, 400.0, -base], [0.0, dn, 400.0, -base], [0.0; 4], false), "base=-{base} -{u} ulp");
        }
        let up5 = step_up(base, 5);
        assert!(!near_rect([0.0, base, 400.0, base], [0.0, up5, 400.0, base], [0.0; 4], false), "base={base} +5 ulp must fail");
        let dn5 = step_down(-base, 5);
        assert!(!near_rect([0.0, -base, 400.0, -base], [0.0, dn5, 400.0, -base], [0.0; 4], false), "base=-{base} -5 ulp must fail");
    }

    // Real subpixel shifts (>= 0.01 pt and >= 1/64 pt) are rejected across all coordinates where
    // f32 can distinguish them above 4 ULPs (up to 16_384 pt, well past shift::plan's 8_192 limit).
    for base in [1024.0f32, 1400.0, 4096.0, 8192.0, 10_000.0, 16_384.0] {
        for shift in [0.01f32, 1.0 / 64.0] {
            assert!(
                !near_rect([0.0, base, 400.0, base + 44.8], [0.0, base + shift, 400.0, base + 44.8], [0.0, base, 400.0, base + 44.8], false),
                "base={base} shift={shift} must fail"
            );
        }
    }

    // Jump scroll from a large pre-shift coordinate carries its ULP magnitude via ref_r without
    // hiding a real layout shift.
    let old = [0.0, 1358.4017_f32, 400.0, 1403.2017_f32];
    let shifted = [0.0, 58.401733_f32, 400.0, 103.20174_f32];
    let fresh = [0.0, 58.401855_f32, 400.0, 103.20186_f32];
    assert!(near_rect(fresh, shifted, old, false));
    assert!(!near_rect([0.0, 58.41173, 400.0, 103.20174], shifted, old, false));
    assert!(!near_rect([0.0, 58.401733 + 1.0 / 64.0, 400.0, 103.20174], shifted, old, false));

    // Non-finite ref_r cannot inflate tolerance; f32::MAX does not overflow ULP computation.
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert!(!near_rect([10.0; 4], [10.01; 4], [bad; 4], false));
    }
    assert!(near_rect([f32::MAX; 4], [f32::MAX; 4], [f32::MAX; 4], false));
    assert!(!near_rect([f32::MAX; 4], [-f32::MAX; 4], [f32::MAX; 4], false));
}

#[test]
fn near_rect_rejects_nan_and_inf() {
    for pow2 in [false, true] {
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            for lane in 0..4 {
                let mut a = [10.0, 20.0, 30.0, 40.0];
                let mut b = a;
                a[lane] = bad;
                assert!(!near_rect(a, b, [0.0; 4], pow2), "a[{lane}]={bad} pow2={pow2}");
                a[lane] = b[lane];
                b[lane] = bad;
                assert!(!near_rect(a, b, [0.0; 4], pow2), "b[{lane}]={bad} pow2={pow2}");
                a[lane] = bad;
                assert!(!near_rect(a, b, [0.0; 4], pow2), "both[{lane}]={bad} pow2={pow2}");
            }
        }
    }
}

#[test]
fn near_rect_fractional_scale_roundtrips_at_large_scroll_offsets() {
    for s in [1.1f32, 1.25, 1.5, 1.75, 2.25] {
        for base in [100.0f32, 1_024.0, 1_400.0, 8_000.0, 10_000.0, 100_000.0, 1_000_000.0] {
            for k in 0..40 {
                let y = base + k as f32 * 44.8;
                let old_dy = grid(-(k as f32 * 7.3), s);
                let new_dy = grid(old_dy - (3.0 + (k as f32 * 0.618_034).fract() * 40.0), s);
                let ddy = new_dy - old_dy;
                let old_hit = ((y + old_dy) * s) / s;
                let shifted_hit = old_hit + ddy;
                let fresh_hit = ((y + new_dy) * s) / s;
                assert!(
                    near_rect(
                        [0.0, fresh_hit, 400.0, fresh_hit],
                        [0.0, shifted_hit, 400.0, shifted_hit],
                        [0.0, old_hit, 400.0, old_hit],
                        false,
                    ),
                    "s={s} base={base} k={k}: fresh={fresh_hit} shifted={shifted_hit} diff={}",
                    (fresh_hit - shifted_hit).abs()
                );
            }
        }
    }
}

#[test]
fn scroll_paint_keep_fractional_scales_zero_mismatches() {
    use crate::{Cx, El, Env, Runtime, ScrollSpec, col, el};
    struct S;
    fn view(_: &S, _cx: &mut Cx<S>) -> El {
        let mut rows = col().w_full();
        for i in 0..200 {
            rows = rows.child(
                el().key(format!("r{i}"))
                    .w_full()
                    .h(44.8)
                    .on_press(|_: &mut S| {}),
            );
        }
        col()
            .key("t")
            .w_full()
            .h_full()
            .scroll(ScrollSpec { stick_bottom: false })
            .child(rows)
    }
    let mut results = Vec::new();
    for scale in [1.0f32, 1.1, 1.25, 1.5, 1.75, 2.0, 2.25] {
        let mut rt = Runtime::new(S, view, (400.0, 1400.0), Env::new(true, scale));
        rt.core_mut().paint.keep.or_insert().allow_check_mismatch = true;
        rt.set_paint_keep_strict(false);
        rt.frame(0.0);
        rt.frame(0.016);
        rt.pointer_move(200.0, 100.0);
        for step in 0..300 {
            rt.wheel(200.0, 100.0, -(3.0 + (step as f32 * 0.618_034).fract() * 40.0));
            for _ in 0..4 {
                rt.frame(0.016);
            }
        }
        results.push((scale, rt.paint_keep_mismatches()));
    }
    for (scale, mismatches) in &results {
        assert_eq!(*mismatches, 0, "scale={scale}: mismatches={mismatches} (all={results:?})");
    }
}

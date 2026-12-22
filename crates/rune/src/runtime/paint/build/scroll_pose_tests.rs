//! Tests for high-precision scroll-pose geometry and rigid-scroll pixel-snap policy.
use super::*;
use rune_motion::{Mount, NodeId, NodeSpec, Rect, Scene, Transition, Vec2};

#[test]
fn resolve_scroll_pose_y_single_slot_lookup_matches_override_and_custom_anchor() {
    let mut scene = Scene::new();
    scene.set_pixel_scale(1.5);
    let parent = NodeId(1);
    let child = NodeId(2);
    let custom_anchor = Vec2::new(0.25, 0.8);
    scene.insert(parent, NodeSpec::new(Rect::new(0.0, 10.5, 200.0, 200.0)), Mount::Initial);
    scene.insert(
        child,
        NodeSpec::new(Rect::new(4.0, 12.25, 80.0, 20.0))
            .parent(parent)
            .transition(Transition::asymmetric(
                Transition::scale_anchor(0.92, custom_anchor),
                Transition::scale_anchor(0.95, Vec2::new(0.5, 0.5)),
            )),
        Mount::Initial,
    );
    scene.frame_at(0.0);

    let (empty_tree, empty_layout) = (crate::runtime::types::TreeState::new(), rune_layout::LayoutEngine::with_capacity(0));
    let sctx = crate::runtime::motion::scene_access::SceneReadCtx::new(&empty_tree, &empty_layout, &scene);
    let exact = scene.exact_rect(child).unwrap();
    let pinh = Inh { dy: -16.5, rigid: [0.0, -16.5], ..Inh::default() };
    let pcold_scroll = InhCold { in_scroll: true, ..InhCold::DEFAULT };
    let r_exact = [6.0, 9.375, 126.0, 39.375];
    let raw_edges_px = r_exact;

    for snap_disabled in [false, true] {
        for origin in [None, Some([0.5, 0.25])] {
            let a = resolve_scroll_pose_y(
                sctx, child, None, r_exact, raw_edges_px, [0.0, -16.5], -1.0, origin,
                [None, None], [80.0, 20.0], [0.0, 0.0], &pinh, 1.0, &pcold_scroll, -24.75,
                None, 1.0, 1.0, true, snap_disabled, false, 1.5,
            );
            let b = resolve_scroll_pose_y(
                sctx, child, Some(exact), r_exact, raw_edges_px, [0.0, -16.5], -1.0, origin,
                [None, None], [80.0, 20.0], [0.0, 0.0], &pinh, 1.0, &pcold_scroll, -24.75,
                None, 1.0, 1.0, true, snap_disabled, false, 1.5,
            );
            assert_eq!(a.r_paint_exact.map(f32::to_bits), b.r_paint_exact.map(f32::to_bits));
            assert_eq!(a.unscaled_px.map(f32::to_bits), b.unscaled_px.map(f32::to_bits));
            assert_eq!(a.pivot_y_px.map(f32::to_bits), b.pivot_y_px.map(f32::to_bits));
            assert_eq!(a.exact_anchor_y.to_bits(), b.exact_anchor_y.to_bits());
            assert_eq!(a.exact_anchor_to_y.to_bits(), b.exact_anchor_to_y.to_bits());
            assert_eq!(a.has_exact_anchor, b.has_exact_anchor);
        }
    }

    // Verify custom scene anchor (y = 0.8) actually drives `pivot_y_px` when `origin` is None.
    let sp_custom = resolve_scroll_pose_y(
        sctx, child, None, r_exact, raw_edges_px, [0.0, -16.5], -1.0, None,
        [None, None], [80.0, 20.0], [0.0, 0.0], &pinh, 1.0, &pcold_scroll, -24.75,
        None, 1.0, 1.0, true, false, false, 1.5,
    );
    let sp_mid = resolve_scroll_pose_y(
        sctx, child, None, r_exact, raw_edges_px, [0.0, -16.5], -1.0, Some([0.5, 0.5]),
        [None, None], [80.0, 20.0], [0.0, 0.0], &pinh, 1.0, &pcold_scroll, -24.75,
        None, 1.0, 1.0, true, false, false, 1.5,
    );
    assert_ne!(sp_custom.pivot_y_px, sp_mid.pivot_y_px, "custom scene anchor_frac.y must be preserved");
}
struct ScopedScrollPixelSnap(Option<Option<bool>>);

impl ScopedScrollPixelSnap {
    fn set(val: Option<bool>) -> Self {
        let prev = TEST_SCROLL_PIXEL_SNAP.with(|c| c.replace(Some(val)));
        Self(prev)
    }
}

impl Drop for ScopedScrollPixelSnap {
    fn drop(&mut self) {
        TEST_SCROLL_PIXEL_SNAP.with(|c| c.set(self.0));
    }
}

#[test]
fn scroll_pixel_snap_policy_and_override_snap_rigid_scroll_to_integer_pixels() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    assert_eq!(SCROLL_PIXEL_SNAP_ENV, "RUNE_SCROLL_PIXEL_SNAP");
    for truthy in ["1", "true", "TRUE", "on", "yes", "  1 "] {
        assert_eq!(parse_scroll_pixel_snap_override(Some(truthy)), Some(true));
    }
    for falsy in ["0", "false", "FALSE", "off", "no", " 0 "] {
        assert_eq!(parse_scroll_pixel_snap_override(Some(falsy)), Some(false));
    }
    for ignored in [None, Some(""), Some("  "), Some("auto"), Some("2")] {
        assert_eq!(parse_scroll_pixel_snap_override(ignored), None);
    }

    // Fast desktop (`outline_gliding == true`) stays continuous; high-DPI Android (`scale >= 2.0`)
    // and low-tier adapters (`outline_gliding == false`) default to integer snap.
    assert!(!scroll_pixel_snap_for(1.0, false, true, None));
    assert!(!scroll_pixel_snap_for(2.0, false, true, None));
    assert!(!scroll_pixel_snap_for(3.0, false, true, None));
    assert!(!scroll_pixel_snap_for(1.0, true, true, None));
    assert!(!scroll_pixel_snap_for(1.5, true, true, None));
    assert!(scroll_pixel_snap_for(2.0, true, true, None));
    assert!(scroll_pixel_snap_for(2.625, true, true, None));
    assert!(scroll_pixel_snap_for(3.0, true, true, None));
    assert!(scroll_pixel_snap_for(1.0, false, false, None));
    assert!(scroll_pixel_snap_for(1.5, false, false, None));
    assert!(scroll_pixel_snap_for(2.0, false, false, None));
    assert!(scroll_pixel_snap_for(1.5, false, true, Some(true)));
    assert!(!scroll_pixel_snap_for(3.0, true, false, Some(false)));

    // End-to-end runtime check: with `RUNE_SCROLL_PIXEL_SNAP=1` at fractional high-DPI scale
    // (2.625x), fractional scroll deltas produce exact integer physical pixel translations
    // across every frame (ready for `ScrollBlit` and `PaintKeep`).
    use crate::{Color, Cx, El, Env, Runtime, ScrollSpec, col, el};

    fn grid_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(360.0, 640.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..24u32).map(|i| {
                el().key(format!("card-{i}"))
                    .size(320.0, 80.0)
                    .fill(Color { r: 0.2, g: 0.3, b: 0.4, a: 1.0 })
            }))
    }

    let _guard = ScopedScrollPixelSnap::set(Some(true));
    let mut rt = Runtime::new((), grid_view, (360.0, 640.0), Env::new(true, 2.625));
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);

    let card_ys = |rt: &Runtime<()>| -> Vec<f32> {
        rt.instances
            .iter()
            .filter(|q| q.kind() == Some(crate::render::Kind::Rect) && q.rect[2] > 500.0)
            .map(|q| q.rect[1])
            .collect()
    };

    let mut prev_ys = card_ys(&rt);
    assert!(prev_ys.len() >= 4, "expected visible card rects");
    let initial_y0 = prev_ys[0];
    for step in 1..=6 {
        rt.wheel(180.0, 320.0, -7.3);
        rt.frame(1.0 / 90.0);
        let ys = card_ys(&rt);
        assert!(ys.len() >= 4);
        for &y in &ys {
            assert_eq!(
                y.fract(),
                0.0,
                "step {step}: snapped scroll card y={y} must land on an integer physical pixel",
            );
        }
        let dy = ys[0] - prev_ys[0];
        assert_eq!(dy.fract(), 0.0, "step {step}: frame delta dy={dy} must be integer px");
        prev_ys = ys;
    }
    assert!(
        prev_ys[0] < initial_y0,
        "expected scroll to advance cards upward ({} -> {})",
        initial_y0,
        prev_ys[0],
    );
}

#[test]
fn pair_phase_quad_preserves_exact_residual_across_fractional_reflow_and_reversals() {
    use crate::runtime::scroll::drawn::pair_phase_quad;

    let scales = [1.25_f32, 1.5, 1.75, 1.8, 1.8125, 2.0];
    let expansions = [46.0_f64, 56.0, 83.0, 164.0];
    for scale in scales {
        let s64 = f64::from(scale);
        let prev_exact = 1128.0_f64;
        let prev_drawn = f64::from(((prev_exact * 64.0 * s64).round() as f32) / (64.0 * scale));
        let rigid_rest = quantize_rigid_y(
            -prev_drawn as f32,
            -prev_drawn - f64::from(-prev_drawn as f32),
            0.0,
            0.0,
            scale,
        );
        let from_corr = (rigid_rest + 0.5).floor() - rigid_rest;
        let u0_rest = quantize_px_f64(1632.0 * s64);
        let r1_rest = (u0_rest + 0.5).floor() + (rigid_rest + 0.5).floor();

        for dh in expansions {
            for step in 1..=200 {
                let cur_dh = (dh * (step as f64 / 201.0)) as f32;
                let exact = prev_exact + f64::from(cur_dh);
                let drawn = f64::from(((exact * 64.0 * s64).round() as f32) / (64.0 * scale));
                let row_dy = ((1632.0 + f64::from(cur_dh)) - (1632.0 + dh)) as f32;

                let dd = (drawn - f64::from(row_dy)) - prev_drawn;
                let phase_px = (dh * s64).rem_euclid(1.0);
                let quant_px = (dd - dh) * s64;
                let quad = pair_phase_quad(phase_px, quant_px, 0);

                let mut cold = InhCold { in_scroll: true, ..InhCold::DEFAULT };
                combine_phase_quad(&mut cold, quad);

                let mut pinh_rigid = -(drawn as f32);
                let mut rigid_err = -drawn - f64::from(pinh_rigid);
                add_f32_err(&mut pinh_rigid, &mut rigid_err, row_dy);

                let rigid_now =
                    quantize_rigid_y(pinh_rigid, rigid_err, cold.snap_phase, cold.snap_phase_err, scale);
                let eff_shift = rigid_now + from_corr;
                let u0 = quantize_px_f64((1632.0 + dh) * s64 - cold.snap_phase_exact);
                let r1_now = (u0 + 0.5).floor() + eff_shift;
                assert_eq!(
                    r1_now.to_bits(),
                    r1_rest.to_bits(),
                    "scale={scale} dh={dh} step={step}: stationary suffix drifted {r1_rest} -> {r1_now}"
                );
            }
        }
    }
}

#[test]
fn growth_row_snapped_bottom_matches_shared_sibling_top_edge() {
    let mut scene = Scene::new();
    scene.set_pixel_scale(1.0);
    let fold_id = NodeId(10);
    scene.insert(fold_id, NodeSpec::new(Rect::new(0.0, 1600.0, 400.0, 92.0)), Mount::Initial);
    scene.frame_at(0.0);

    // Frame 6 of 64 pt fold expand at 1x: fold top 423.453125 + row_h 80.546875 == 504.0,
    // matching the next sibling row's snapped top 504.0 (never 504.453125).
    #[allow(clippy::excessive_precision)]
    let scroll = -1176.546875_f32;
    let pinh = Inh { dy: scroll, rigid: [0.0, scroll], ..Inh::default() };
    let pcold = InhCold {
        in_scroll: true,
        rigid_gliding: [false, true],
        rigid_corr: [0.0, 0.0],
        ..InhCold::DEFAULT
    };
    let (empty_tree, empty_layout) = (crate::runtime::types::TreeState::new(), rune_layout::LayoutEngine::with_capacity(0));
    let sctx = crate::runtime::motion::scene_access::SceneReadCtx::new(&empty_tree, &empty_layout, &scene);
    let bottom = growth_row_snapped_bottom(
        sctx,
        fold_id,
        None,
        None,
        1600.0,
        504.0,
        80.546875,
        92.0,
        0.0,
        &pinh,
        &pcold,
        scroll,
        1.0,
    );
    assert_eq!(bottom, Some(504.0));
}

#[test]
fn causal_fold_phase_quad_cancels_stationary_suffix_across_fractional_scales() {
    use crate::runtime::scroll::drawn::grid_f64;

    let scales = [1.1_f32, 1.25, 1.3333334, 1.5, 1.75, 1.8, 1.8125, 1.98, 2.0, 2.25];
    let folds = [17.0_f64, 33.5, 56.0, 83.25, 164.0];
    for scale in scales {
        let s64 = f64::from(scale);
        let base_scroll = 1128.3_f64;
        let base_drawn = grid_f64(base_scroll, scale);
        let base_rigid = quantize_rigid_y(
            -(base_drawn as f32),
            -base_drawn - f64::from(-(base_drawn as f32)),
            0.0,
            0.0,
            scale,
        );
        let suffix_y0 = 1632.0_f64;
        let base_u0 = quantize_px_f64(suffix_y0 * s64);
        let base_r1 = (base_u0 + 0.5).floor() + (base_rigid + 0.5).floor();

        for dh in folds {
            for step in 0..=64 {
                let cur_dh = dh * (step as f64 / 64.0);
                let exact_now = base_scroll + cur_dh;
                let drawn_now = grid_f64(exact_now, scale);
                let rdy_exact = cur_dh - dh;
                let mut pinh_rigid = -(drawn_now as f32);
                let mut rigid_err = -drawn_now - f64::from(pinh_rigid);
                add_f64_err(&mut pinh_rigid, &mut rigid_err, rdy_exact);

                let quant_cancel = drawn_now - exact_now;
                let quad = wrap_phase_quad((dh + quant_cancel) * s64, dh * s64, 0);
                let mut cold = InhCold { in_scroll: true, ..InhCold::DEFAULT };
                combine_phase_quad(&mut cold, quad);

                let rigid_now = quantize_rigid_y(pinh_rigid, rigid_err, cold.snap_phase, cold.snap_phase_err, scale);
                let u0_now = quantize_px_f64((suffix_y0 + dh) * s64 - cold.snap_phase_exact);
                let r1_now = (u0_now + 0.5).floor() + (rigid_now + 0.5).floor();
                assert_eq!(
                    r1_now.to_bits(),
                    base_r1.to_bits(),
                    "scale={scale} dh={dh} step={step}: causal phase quad drifted {base_r1} -> {r1_now}"
                );
            }
        }
    }
}

#[test]
fn growth_row_snapped_bottom_uses_post_after_delta_corr_instead_of_stale_pre_corr() {
    let mut scene = Scene::new();
    scene.set_pixel_scale(1.0);
    let row_id = NodeId(42);
    scene.insert(row_id, NodeSpec::new(Rect::new(0.0, 100.0, 400.0, 500.4375)), Mount::Initial);
    scene.frame_at(0.0);

    // Pre-after_delta pcold carries stale rigid_corr[1] = -0.4375 px (from row top phase).
    // Post-after_delta tail target sits at exact integer grid (after_corr = Some(0.0)).
    let scroll = -180.0_f32;
    let pinh = Inh { dy: scroll, rigid: [0.0, scroll], ..Inh::default() };
    let pcold = InhCold {
        in_scroll: true,
        rigid_gliding: [false, true],
        rigid_corr: [0.0, -0.4375],
        ..InhCold::DEFAULT
    };
    let row_h = 500.0_f32;
    let rest_h = 500.4375_f32;
    let after_delta = 0.4375_f64;

    let (empty_tree, empty_layout) = (crate::runtime::types::TreeState::new(), rune_layout::LayoutEngine::with_capacity(0));
    let sctx = crate::runtime::motion::scene_access::SceneReadCtx::new(&empty_tree, &empty_layout, &scene);
    let without_after_corr = growth_row_snapped_bottom_with(
        sctx,
        row_id,
        None,
        None,
        100.0,
        420.0,
        row_h,
        rest_h,
        0.0,
        &pinh,
        &pcold,
        scroll,
        Some((after_delta, 0.0, false, None)),
        1.0,
    )
    .unwrap();
    let with_after_corr = growth_row_snapped_bottom_with(
        sctx,
        row_id,
        None,
        None,
        100.0,
        420.0,
        row_h,
        rest_h,
        0.0,
        &pinh,
        &pcold,
        scroll,
        Some((after_delta, 0.0, false, Some(0.0))),
        1.0,
    )
    .unwrap();

    assert!(
        (with_after_corr - without_after_corr - 0.4375).abs() <= 1e-4,
        "after_corr must eliminate the stale -0.4375 px pre-after_delta dip ({without_after_corr} -> {with_after_corr})"
    );
    assert_eq!(with_after_corr, 420.0, "post-after_delta bottom must land cleanly at 420.0");
}
